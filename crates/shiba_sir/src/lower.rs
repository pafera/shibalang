//! Lowering typed HIR into SIR.
//!
//! Every value expression is evaluated into a temporary, and every control
//! flow decision becomes a terminator, so the result is a graph of basic
//! blocks that borrowck and codegen can read without looking at HIR again.

mod calls;
mod control;
mod convert;
mod exprs;
mod patterns;
mod places;
mod values;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::{AssignOp, BinOp as AstBinOp, ByRef, Lit, Mutability, Symbol, UnOp as AstUnOp};
use shiba_hir::{
    Body as HirBody, ClosureParam, CondPart, DefId, DefKind, ExprKind, HirArm, HirBlock, HirExpr,
    HirId, HirPat, HirStmt, LocalData, LocalId, Package, PatKind, Res, StmtKind,
};
use shiba_span::Span;
use shiba_typeck::{
    body_bindings, capture_path, copy_params, is_copy_cx, param_env, CapturePlace, CaptureProj,
    ClosureKind, ConstValue, CopyCx, Count, GlobalCtxt, InferCtxt, MethodResolution, Piece, Solver,
    Spec, TypeckResults,
};
use shiba_types::{
    Folder, GenericArg, IntTy, Region, Substs, TraitRef, Ty, TyCtxt, TyKind, UintTy,
};

use crate::body::{
    AggKind, BasicBlock, BinOp, BlockId, Body, CastKind, Const, ConstKind, Local, LocalDecl,
    Operand, Place, Proj, Promoted, Rvalue, Stmt, Terminator, UnOp,
};

/// The local holding a closure's captured environment.
const ENV: Local = Local(1);

/// A body lowered from typed HIR, with the bodies of the closures it holds.
#[derive(Debug)]
pub struct Lowered {
    pub body: Body,
    /// Each closure body, keyed by the definition the closure introduced.
    pub closures: Vec<(DefId, Body)>,
    /// A constant evaluated to its value, lowered only for the
    /// closures it coerces to `fn` pointers (and to check those): `body`
    /// is not run.
    pub valued: bool,
}

/// Lower the body of `def` to SIR, or `None` if it has none.
pub fn lower_body(ctxt: &GlobalCtxt<'_>, def: DefId, results: &TypeckResults) -> Option<Lowered> {
    let hir = ctxt.pkg().bodies.get(&def)?;
    // A constant with a value is evaluated, never run: its `&[..]` is static.
    let kind = ctxt.pkg().def(def).kind;
    let valued = matches!(kind, DefKind::Const | DefKind::AssocConst | DefKind::Static)
        && shiba_typeck::eval_const(ctxt, def).is_ok();
    if valued
        && !(ctxt.pkg().children(def).iter())
            .any(|&child| ctxt.pkg().def(child).kind == DefKind::Closure)
        // A `fn` item made a pointer is checked.
        && results.reified_from.is_empty()
        // What has locals is borrow-checked.
        && hir.locals.is_empty()
    {
        return None;
    }
    // A `const` or `static` has no signature: its body's value is the item's
    // own type, not `()` (the region check relates the two).
    let ret = ctxt.fn_sig(def).map_or_else(
        || ctxt.type_of(def).unwrap_or_else(|| ctxt.tcx().unit()),
        |sig| sig.output,
    );
    let span = ctxt.pkg().def(def).span;
    let mut lowerer = Lowerer::new(ctxt, results, hir, def, ret, span);
    lowerer.lower_fn(hir);
    lowerer.report_main(def, ret);
    Some(Lowered {
        body: lowerer.body,
        closures: lowerer.closures,
        valued,
    })
}

/// Where a `break` or `continue` goes, and where a `break` leaves its value.
#[derive(Debug, Clone, Copy)]
struct LoopTarget {
    label: Option<Symbol>,
    break_to: BlockId,
    continue_to: BlockId,
    value: Local,
    /// How many scopes were open outside the loop: a jump out of the body
    /// ends every scope above.
    depth: usize,
}

/// The locals that die together when a block or a statement ends.
#[derive(Debug)]
struct Scope {
    locals: Vec<Local>,
    /// A block's scope holds its `let` bindings; a statement's only holds
    /// temporaries.
    block: bool,
    /// Whether new temporaries land here, rather than in the scope below.
    temps: bool,
}

/// A pattern's local per name, and its HIR locals per name.
type PatState = (FxHashMap<Symbol, Local>, FxHashMap<Symbol, Vec<LocalId>>);

/// The bindings of a guarded arm's alternative, before its guard.
#[derive(Default)]
struct GuardBinds {
    /// By-value bindings, assigned once the guard passes: HIR and SIR
    /// locals, the value read (a copy or a move) and the pattern's span.
    values: Vec<(LocalId, Local, Operand, Span)>,
    /// `&mut` bindings, which the guard sees through a shared reference.
    ref_muts: Vec<(LocalId, Local, Place)>,
    /// A `match` guard, not the `&& cond` of `if let`/`while let` (an arm
    /// too), whose bindings are a let-chain's: bound once, used freely.
    strict: bool,
}

/// The state of one body's lowering.
struct Lowerer<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    results: &'a TypeckResults,
    /// The body being lowered, which owns every local's name.
    hir: &'a HirBody,
    /// The definition typeck recorded the body's expression types under, which
    /// is the function a closure body sits in.
    hir_owner: DefId,
    /// The types the owner's bounds make `Copy`.
    copies: Vec<Ty>,
    /// The owner's bounds whole, for an impl's `where` clauses.
    copy_env: Vec<TraitRef>,
    body: Body,
    /// Where each HIR local lives, once its scope has been lowered.
    locals: FxHashMap<LocalId, Local>,
    /// The fields of a closure's environment, in order: the outer place each
    /// holds, and whether the field is a reference to it.
    env: Vec<(CapturePlace, bool)>,
    /// While a guarded arm binds, what its bindings wait for the guard.
    guard_binds: Option<GuardBinds>,
    /// The place a guard reads a binding at.
    guard_places: FxHashMap<LocalId, Place>,
    /// The SIR local each name of the pattern being bound lives in, and
    /// the HIR locals of that name (one per or-pattern alternative).
    pat_locals: FxHashMap<Symbol, Local>,
    pat_groups: FxHashMap<Symbol, Vec<LocalId>>,
    /// While a guarded arm is tested, the places its tests read.
    tested: Option<Vec<Place>>,
    /// Whether this is an `FnMut` body, which takes `&mut` to its environment
    /// so that a write reaches the caller's closure.
    env_ref: bool,
    scopes: Vec<Scope>,
    /// When each local was first written, so temporaries die in the
    /// reverse of that order, as Rust's, not of their declaration (a call's
    /// result is declared before its arguments).
    inited: FxHashMap<Local, u32>,
    /// The `&` expressions of a `let` initializer whose operand lives to the
    /// end of the block (SPEC §4.4).
    extended: FxHashSet<shiba_ast::NodeId>,
    /// What a `&` being lowered borrows and is a part of, and the scope of the
    /// `let` that keeps it.
    lift: Option<(Vec<shiba_ast::NodeId>, usize)>,
    /// The scope of the `let` statement being lowered.
    let_scope: Option<usize>,
    loops: Vec<LoopTarget>,
    closures: Vec<(DefId, Body)>,
    current: Option<BlockId>,
    /// The span of the expression or statement being lowered, recorded on
    /// every statement and terminator so later passes can point at them.
    span: Span,
    /// Expressions being lowered at their type before a `Box` unsizing.
    unsizing: FxHashMap<shiba_ast::NodeId, Ty>,
    /// The temporaries holding a constant's read-only address.
    const_ptrs: FxHashSet<Local>,
    /// Whether the place being lowered is written or mutably borrowed, so an
    /// overloaded index calls `index_mut`.
    mutable_place: bool,
}

impl<'a, 'pkg> Lowerer<'a, 'pkg> {
    fn new(
        ctxt: &'a GlobalCtxt<'pkg>,
        results: &'a TypeckResults,
        hir: &'a HirBody,
        owner: DefId,
        ret: Ty,
        span: Span,
    ) -> Lowerer<'a, 'pkg> {
        let mut body = Body {
            locals: Vec::new(),
            blocks: vec![BasicBlock::new()],
            arg_count: 0,
            span,
            guard_views: Vec::new(),
            fake_borrows: Vec::new(),
            annotated: Vec::new(),
            unwind: Vec::new(),
            promoted: Vec::new(),
            user_fns: Box::default(),
        };
        body.locals.push(LocalDecl {
            ty: ret,
            mutable: true,
            name: None,
            span,
        });
        Lowerer {
            ctxt,
            results,
            hir,
            hir_owner: owner,
            copies: copy_params(ctxt, owner),
            copy_env: param_env(ctxt, owner),
            body,
            locals: FxHashMap::default(),
            env: Vec::new(),
            guard_binds: None,
            guard_places: FxHashMap::default(),
            pat_locals: FxHashMap::default(),
            pat_groups: FxHashMap::default(),
            tested: None,
            env_ref: false,
            scopes: Vec::new(),
            inited: FxHashMap::default(),
            extended: FxHashSet::default(),
            lift: None,
            let_scope: None,
            loops: Vec::new(),
            closures: Vec::new(),
            current: Some(BlockId::START),
            span,
            unsizing: FxHashMap::default(),
            const_ptrs: FxHashSet::default(),
            mutable_place: false,
        }
    }

    fn tcx(&self) -> &TyCtxt<'pkg> {
        self.ctxt.tcx()
    }

    fn error(&self) -> Ty {
        self.tcx().error()
    }

    fn unit(&self) -> Operand {
        Operand::Const(Const::unit(self.tcx().unit()))
    }

    fn bool_const(&self, value: bool) -> Operand {
        let ty = self.tcx().bool();
        Operand::Const(Const::bool(ty, value))
    }

    // ---- bodies -----------------------------------------------------------

    fn lower_fn(&mut self, hir: &HirBody) {
        for (index, (id, pat)) in hir.params.iter().enumerate() {
            let local = Local((index + 1) as u32);
            let data = hir.local(*id);
            self.body.locals.push(LocalDecl {
                ty: self.local_ty(*id),
                mutable: data.mutable,
                name: data.name,
                span: data.span,
            });
            match &pat.kind {
                PatKind::Bind(_, _, bound, None) => {
                    self.locals.insert(*bound, local);
                }
                _ => self.bind_pattern(pat, &Place::new(local)),
            }
        }
        self.body.arg_count = hir.params.len();
        let value = self.expr(&hir.value);
        // The result is written at the tail expression, where a
        // diagnostic about what it holds points.
        if let shiba_hir::ExprKind::Block(block) = &hir.value.kind {
            if let Some(tail) = &block.tail {
                self.span = tail.span;
            }
        }
        self.finish(Some(value));
    }

    fn finish(&mut self, value: Option<Operand>) {
        // A body that already diverged needs no tail block.
        if self.current.is_none() {
            return;
        }
        let ret = self.body.local(Local::RETURN).ty;
        if !matches!(self.tcx().kind(ret), TyKind::Never) {
            let value = value.unwrap_or_else(|| self.unit());
            self.assign(Place::new(Local::RETURN), Rvalue::Use(value));
        }
        self.terminate(Terminator::Return);
    }

    /// A program's `main` returning `Result<T, E>` with `E: Debug` prints its
    /// `Err` as `Error: {:?}` on the way out; the entry point then exits 1.
    fn report_main(&mut self, def: DefId, ret: Ty) {
        // A method named `main` is an ordinary function, not the entry.
        if !self.ctxt.pkg().is_program_main(def) || self.body.arg_count != 0 {
            return;
        }
        let TyKind::Adt(adt, substs) = self.tcx().kind(ret) else {
            return;
        };
        if Some(adt) != self.std_item(&["std", "result"], "Result") {
            return;
        }
        let (Some(report), Some(debug), Some(error)) = (
            self.std_item(&["std", "error"], "report_main"),
            self.std_item(&["std", "fmt"], "Debug"),
            substs.ty(1),
        ) else {
            return;
        };
        let obligation = TraitRef {
            trait_: debug,
            self_ty: error,
            substs: Substs::empty(),
        };
        let infcx = InferCtxt::new(self.tcx());
        let closures = FxHashMap::default();
        let env = param_env(self.ctxt, self.hir_owner);
        if Solver::new(self.ctxt, &infcx, &closures)
            .select(&obligation, &env)
            .is_err()
        {
            return;
        }
        let reference = self
            .tcx()
            .intern(TyKind::Ref(Region::Erased, Mutability::Not, ret));
        let unit = self.tcx().unit();
        let func = self.fn_item(report, &substs);
        self.span = self.body.span;
        for index in 0..self.body.blocks.len() {
            let block = BlockId(index as u32);
            if !matches!(self.body.block_mut(block).term, Terminator::Return) {
                continue;
            }
            self.start(block);
            let result = self.temp(reference);
            self.assign(
                result,
                Rvalue::Ref(Mutability::Not, Place::new(Local::RETURN)),
            );
            let sink = self.temp(unit);
            let args = vec![Operand::Move(Place::new(result))];
            self.call(func.clone(), args, Place::new(sink));
            self.terminate(Terminator::Return);
        }
    }

    /// Lower a closure body, which takes its environment as its first
    /// parameter, then the closure's own parameters.
    fn lower_closure(
        &mut self,
        def: DefId,
        params: &[ClosureParam],
        block: &HirBlock,
        upvars: &[(CapturePlace, bool)],
        upvar_tys: Vec<Ty>,
    ) -> Body {
        let ret = self
            .results
            .closure_sigs
            .get(&def)
            .map_or_else(|| self.tcx().unit(), |(_, ret)| *ret);
        let span = block.span;
        let mut inner = Lowerer::new(self.ctxt, self.results, self.hir, def, ret, span);
        inner.hir_owner = self.hir_owner;
        inner.copies.clone_from(&self.copies);
        inner.copy_env.clone_from(&self.copy_env);
        let kind = self
            .results
            .closure_kinds
            .get(&def)
            .copied()
            .unwrap_or(ClosureKind::FnOnce);
        let env_ty = if upvar_tys.is_empty() {
            self.tcx().unit()
        } else {
            self.tcx().intern(TyKind::Tuple(upvar_tys))
        };
        // The caller still owns the environment of an `Fn` or `FnMut` body,
        // which takes a reference to it: a copy would lose what the body writes
        // through a `Cell`. Upvar places deref it.
        let mutability = match kind {
            ClosureKind::Fn => Some(Mutability::Not),
            ClosureKind::FnMut => Some(Mutability::Mut),
            ClosureKind::FnOnce => None,
        }
        .filter(|_| env_ty != self.tcx().unit());
        let env_ty = match mutability {
            Some(mutability) => self
                .tcx()
                .intern(TyKind::Ref(Region::Erased, mutability, env_ty)),
            None => env_ty,
        };
        inner.env_ref = mutability.is_some();
        let env = inner.declare(env_ty, false, Some(Symbol::intern("env")), span);
        debug_assert_eq!(env, ENV);
        inner.env = upvars.to_vec();
        for (index, param) in params.iter().enumerate() {
            let local = Local((index + 2) as u32);
            let ty = match &param.pat.kind {
                PatKind::Bind(_, _, bound, _) => inner.local_ty(*bound),
                _ => inner.pat_ty(&param.pat),
            };
            let data = inner.pat_local(&param.pat).cloned();
            let (name, mutable) = match data {
                Some(data) => (data.name, data.mutable),
                None => (None, false),
            };
            inner.body.locals.push(LocalDecl {
                ty,
                mutable,
                name,
                span: param.span,
            });
            match &param.pat.kind {
                PatKind::Bind(_, _, bound, None) => {
                    inner.locals.insert(*bound, local);
                }
                _ => inner.bind_pattern(&param.pat, &Place::new(local)),
            }
        }
        inner.body.arg_count = 1 + params.len();
        let value = inner.block_value(block);
        inner.finish(value);
        let mut body = inner.body;
        body.span = span;
        self.closures.extend(inner.closures);
        body
    }

    // ---- blocks and statements --------------------------------------------

    /// The block statements are appended to, allocating a dead one after a
    /// terminator so that later code is never dropped.
    fn here(&mut self) -> BlockId {
        if let Some(block) = self.current {
            block
        } else {
            let block = self.new_block();
            self.current = Some(block);
            block
        }
    }

    fn new_block(&mut self) -> BlockId {
        let block = BlockId(self.body.blocks.len() as u32);
        self.body.blocks.push(BasicBlock::new());
        block
    }

    fn start(&mut self, block: BlockId) {
        self.current = Some(block);
    }

    fn push(&mut self, stmt: Stmt) {
        let block = self.here();
        let span = self.span;
        self.body.block_mut(block).push(stmt, span);
    }

    fn terminate(&mut self, term: Terminator) {
        if let Terminator::Call { dest, .. } = &term {
            self.inited_now(dest.local);
        }
        let block = self.here();
        let span = self.span;
        let block = self.body.block_mut(block);
        block.term = term;
        block.term_span = span;
        self.current = None;
    }

    fn goto(&mut self, block: BlockId) {
        self.terminate(Terminator::Goto(block));
    }

    /// The next statement, or the call ending this block, reads the
    /// fn item `expr` names as its path wrote it.
    fn mark_user_fn(&mut self, expr: &HirExpr) {
        let key = HirId::new(self.hir_owner, expr.id);
        if let Some(&user) = self.results.user_fns.get(&key) {
            let block = self.here();
            let at = self.body.block(block).stmts.len();
            let mut all = std::mem::take(&mut self.body.user_fns).into_vec();
            all.push((block, at, user));
            self.body.user_fns = all.into_boxed_slice();
        }
    }

    fn assign(&mut self, place: impl Into<Place>, rvalue: Rvalue) {
        let place = place.into();
        self.inited_now(place.local);
        self.push(Stmt::Assign(place, rvalue));
    }

    fn inited_now(&mut self, local: Local) {
        let next = self.inited.len() as u32;
        self.inited.entry(local).or_insert(next);
    }

    /// `locals` in the order they die: the reverse of declaration, with
    /// the temporaries among them in the reverse of when they were written.
    fn death_order(&self, locals: impl DoubleEndedIterator<Item = Local>) -> Vec<Local> {
        let mut out: Vec<Local> = locals.rev().collect();
        let slots: Vec<usize> = (0..out.len())
            .filter(|&at| self.body.local(out[at]).name.is_none())
            .collect();
        if slots.len() > 1 {
            let mut temps: Vec<Local> = slots.iter().map(|&at| out[at]).collect();
            temps.sort_by_key(|local| std::cmp::Reverse(self.inited.get(local).copied()));
            for (&at, local) in slots.iter().zip(temps) {
                out[at] = local;
            }
        }
        out
    }

    fn assign_operand(&mut self, place: Place, value: Option<Operand>) {
        let value = value.unwrap_or_else(|| self.unit());
        self.assign(place, Rvalue::Use(value));
    }

    fn enter_scope(&mut self) {
        self.scopes.push(Scope {
            locals: Vec::new(),
            block: true,
            temps: true,
        });
    }

    /// A scope for one statement's temporaries.
    fn enter_temps(&mut self) {
        self.scopes.push(Scope {
            locals: Vec::new(),
            block: false,
            temps: true,
        });
    }

    fn exit_scope(&mut self) {
        if let Some(scope) = self.scopes.pop() {
            for local in self.death_order(scope.locals.into_iter()) {
                self.push(Stmt::StorageDead(local));
            }
        }
    }

    /// End every scope above `depth` on a path that jumps out of them,
    /// leaving them open for the code that follows.
    fn unwind(&mut self, depth: usize) {
        let dead: Vec<Local> = self.scopes[depth.min(self.scopes.len())..]
            .iter()
            .rev()
            .flat_map(|scope| self.death_order(scope.locals.iter().copied()))
            .collect();
        for local in dead {
            self.push(Stmt::StorageDead(local));
        }
    }

    /// Move a tail's value out of its temporaries before they die: a whole
    /// temporary is handed to the enclosing scope rather than copied.
    fn escape_temp(&mut self, value: Operand) -> Operand {
        if let Operand::Move(place) | Operand::Copy(place) = &value {
            if place.ty(&self.body, self.ctxt) == self.tcx().unit() {
                return self.unit();
            }
        }
        if let Operand::Move(place) = &value {
            let below = self.scopes.len().saturating_sub(1);
            let (outer, last) = self.scopes.split_at_mut(below);
            if let (true, Some(scope)) = (place.proj.is_empty(), last.first_mut()) {
                if let Some(at) = scope.locals.iter().position(|&local| local == place.local) {
                    scope.locals.remove(at);
                    // With no enclosing scope it lives as long as the body.
                    if let Some(target) = outer.iter_mut().rev().find(|scope| scope.temps) {
                        target.locals.push(place.local);
                    }
                    return value;
                }
            }
        }
        self.escape(value)
    }

    /// Move a block's value out of the block's own locals before they die.
    fn escape(&mut self, value: Operand) -> Operand {
        let (Operand::Move(place) | Operand::Copy(place)) = &value else {
            return value;
        };
        let Some(scope) = self.scopes.last() else {
            return value;
        };
        let inside = |local: &Local| scope.locals.contains(local);
        let indexed = place
            .proj
            .iter()
            .any(|proj| matches!(proj, Proj::Index(local) if inside(local)));
        if !inside(&place.local) && !indexed {
            return value;
        }
        let ty = place.ty(&self.body, self.ctxt);
        let span = self.body.span;
        let local = self.declare(ty, true, None, span);
        let below = self.scopes.len() - 1;
        if let Some(scope) = self.scopes[..below].iter_mut().rev().find(|s| s.temps) {
            scope.locals.push(local);
        }
        self.push(Stmt::StorageLive(local));
        self.assign(Place::new(local), Rvalue::Use(value));
        self.read(Place::new(local))
    }

    fn declare(&mut self, ty: Ty, mutable: bool, name: Option<Symbol>, span: Span) -> Local {
        let local = Local(self.body.locals.len() as u32);
        self.body.locals.push(LocalDecl {
            ty,
            mutable,
            name,
            span,
        });
        local
    }

    /// A temporary that dies with the innermost scope that takes
    /// temporaries, or with the body when there is none.
    fn temp(&mut self, ty: Ty) -> Local {
        let span = self.body.span;
        let local = self.declare(ty, true, None, span);
        if let Some(scope) = self.scopes.iter_mut().rev().find(|scope| scope.temps) {
            scope.locals.push(local);
        }
        self.push(Stmt::StorageLive(local));
        local
    }

    /// A `let` binding, which dies with the innermost block.
    fn scoped(&mut self, local: Local) {
        if let Some(scope) = self.scopes.iter_mut().rev().find(|scope| scope.block) {
            scope.locals.push(local);
        }
    }

    /// Evaluate `operand` into a local, reusing a temporary it already is.
    fn store(&mut self, operand: Operand, ty: Ty) -> Local {
        if let Operand::Move(place) = &operand {
            if place.proj.is_empty() {
                return place.local;
            }
        }
        let local = self.temp(ty);
        self.assign(Place::new(local), Rvalue::Use(operand));
        local
    }

    /// A `Copy` place read as an argument is copied when its argument
    /// runs, not at the call: `f(b.area, &mut b)` reads `b.area` before the
    /// `&mut b` exists, and `b.set(b.w)` before the receiver activates.
    fn pin(&mut self, operand: Operand) -> Operand {
        match operand {
            Operand::Copy(place) => {
                let ty = place.ty(&self.body, self.ctxt);
                Operand::Move(Place::new(self.store(Operand::Copy(place), ty)))
            }
            other => other,
        }
    }

    fn pinned(&mut self, expr: &HirExpr) -> Operand {
        let operand = self.expr(expr);
        self.pin(operand)
    }

    fn is_copy(&self, ty: Ty) -> bool {
        let cx = CopyCx {
            copies: &self.copies,
            env: &self.copy_env,
            lit: None,
            pending: None,
        };
        is_copy_cx(self.ctxt, ty, &cx)
    }

    fn read(&self, place: Place) -> Operand {
        let ty = place.ty(&self.body, self.ctxt);
        // A constant's copy is never moved out of.
        if self.is_copy(ty) || self.const_ptrs.contains(&place.local) {
            Operand::Copy(place)
        } else {
            Operand::Move(place)
        }
    }

    /// Read a place as a value. A move out of `*boxed` is a move of
    /// that place, which borrowck tracks; only an unsized value, which only a
    /// call of a boxed `FnOnce` moves, takes `Box::into_inner`.
    fn take(&mut self, place: Place) -> Operand {
        let ty = place.ty(&self.body, self.ctxt);
        let Some((Proj::Deref, prefix)) = place.proj.split_last() else {
            return self.read(place);
        };
        let base = Place {
            local: place.local,
            proj: prefix.to_vec(),
        };
        let boxed = self.adt_of(base.ty(&self.body, self.ctxt));
        let into_inner = boxed.as_ref().and_then(|(adt, _)| {
            (self.tcx().def_name(*adt).as_str() == "Box")
                .then(|| self.inherent_fn(*adt, "into_inner"))
                .flatten()
        });
        let (Some(def), Some((_, substs))) = (into_inner, boxed) else {
            return self.read(place);
        };
        let unsized_ = matches!(
            self.tcx().kind(ty),
            TyKind::Dyn(..) | TyKind::Slice(_) | TyKind::Str
        );
        if self.is_copy(ty) || !unsized_ {
            return self.read(place);
        }
        let func = self.fn_item(def, &substs);
        let value = self.read(base);
        let local = self.temp(ty);
        self.call(func, vec![value], Place::new(local));
        Operand::Move(Place::new(local))
    }

    // ---- types ------------------------------------------------------------

    fn ty_of(&self, expr: &HirExpr) -> Ty {
        if let Some(&ty) = self.unsizing.get(&expr.id) {
            return ty;
        }
        self.results
            .expr(HirId::new(self.hir_owner, expr.id))
            .unwrap_or_else(|| self.error())
    }

    fn local_ty(&self, id: LocalId) -> Ty {
        self.results
            .local_ty
            .get(id.index())
            .copied()
            .unwrap_or_else(|| self.error())
    }

    /// The type a pattern matches, which a binding pattern may differ from.
    fn pat_ty(&self, pat: &HirPat) -> Ty {
        self.results
            .pat_ty
            .get(&HirId::new(self.hir_owner, pat.id))
            .copied()
            .unwrap_or_else(|| self.error())
    }

    fn pat_local(&self, pat: &HirPat) -> Option<&'a LocalData> {
        match &pat.kind {
            PatKind::Bind(_, _, id, _) => Some(self.hir.local(*id)),
            _ => None,
        }
    }

    fn adt_of(&self, ty: Ty) -> Option<(DefId, Substs)> {
        match self.tcx().kind(ty) {
            TyKind::Adt(id, substs) => Some((id, substs)),
            _ => None,
        }
    }

    fn method_resolution(&self, expr: &HirExpr) -> Option<MethodResolution> {
        self.results
            .method_resolutions
            .get(&HirId::new(self.hir_owner, expr.id))
            .cloned()
    }

    fn fn_item(&self, def: DefId, substs: &Substs) -> Operand {
        self.fn_item_written(def, substs, None)
    }

    /// `written`, when present, marks the last arguments of `substs`
    /// the caller wrote (a turbofish). The mask's length is the number of
    /// type-parameter positions it covers; borrowck aligns it from the end.
    fn fn_item_written(
        &self,
        def: DefId,
        substs: &Substs,
        written: Option<std::sync::Arc<[bool]>>,
    ) -> Operand {
        let ty = self.tcx().intern(TyKind::FnDef(def, substs.clone()));
        Operand::Const(Const {
            ty,
            kind: ConstKind::FnItem(def, substs.clone()),
            written,
        })
    }

    /// How many type arguments the method call at `expr` wrote.
    fn method_written(&self, expr: &HirExpr) -> Option<std::sync::Arc<[bool]>> {
        let ExprKind::MethodCall(_, _, turbofish, _) = &expr.kind else {
            return None;
        };
        turbofish
            .as_ref()
            .map(|args| std::sync::Arc::from(vec![true; args.len()].into_boxed_slice()))
    }

    /// For a path whose turbofish was written, which of its type
    /// arguments the caller wrote. The turbofish lists the fn's own type
    /// parameters (qualified paths name a def's, not an impl's); `None`
    /// when nothing was written or the path is not a turbofish.
    fn path_written(&self, expr: &HirExpr) -> Option<std::sync::Arc<[bool]>> {
        let ExprKind::Res(_, Some(args)) = &expr.kind else {
            return None;
        };
        // A resolver candidate list is not a written argument.
        if args.len() == 1 && matches!(args[0].kind, shiba_hir::TypeKind::Candidates(..)) {
            return None;
        }
        Some(std::sync::Arc::from(
            vec![true; args.len()].into_boxed_slice(),
        ))
    }

    fn fn_output(&self, def: DefId, substs: &Substs) -> Option<Ty> {
        let sig = self.ctxt.fn_sig(def)?;
        Some(substs.subst(self.tcx(), sig.output))
    }
}

/// `..` or `name @ ..` in a slice pattern.
fn is_rest_pat(pat: &HirPat) -> bool {
    match &pat.kind {
        PatKind::Rest => true,
        PatKind::Bind(_, _, _, Some(sub)) => matches!(sub.kind, PatKind::Rest),
        _ => false,
    }
}

/// Every `LocalId` a pattern binds, `Or` alternatives included.
fn pattern_bindings(pat: &HirPat) -> Vec<LocalId> {
    let mut out = Vec::new();
    let mut stack = vec![pat];
    while let Some(pat) = stack.pop() {
        match &pat.kind {
            PatKind::Bind(_, _, id, sub) => {
                out.push(*id);
                if let Some(sub) = sub {
                    stack.push(sub);
                }
            }
            PatKind::Tuple(pats) | PatKind::Slice(pats) | PatKind::Or(pats) => {
                stack.extend(pats.iter());
            }
            PatKind::TupleStruct(_, pats) => stack.extend(pats.iter()),
            PatKind::Struct(_, fields, _) => stack.extend(fields.iter().map(|(_, pat)| pat)),
            PatKind::Ref(_, inner) | PatKind::Range(inner, _, _) => stack.push(inner),
            PatKind::Wild | PatKind::Lit(_) | PatKind::Res(_) | PatKind::Rest => {}
        }
    }
    out
}

/// The expressions directly inside `expr`, for a walk that looks for one
/// kind of node.
fn push_children<'a>(expr: &'a HirExpr, out: &mut Vec<&'a HirExpr>) {
    match &expr.kind {
        ExprKind::Lit(_) | ExprKind::Res(..) | ExprKind::Continue(_) | ExprKind::Closure(..) => {}
        ExprKind::Unary(_, inner)
        | ExprKind::Deref(inner)
        | ExprKind::Try(inner)
        | ExprKind::Field(inner, _)
        | ExprKind::TupleField(inner, _)
        | ExprKind::Cast(inner, _)
        | ExprKind::Ref(_, inner) => out.push(inner),
        ExprKind::Binary(_, lhs, rhs)
        | ExprKind::Assign(_, lhs, rhs)
        | ExprKind::Index(lhs, rhs)
        | ExprKind::ArrayRepeat(lhs, rhs) => {
            out.push(lhs);
            out.push(rhs);
        }
        ExprKind::Call(callee, args) => {
            out.push(callee);
            out.extend(args.iter());
        }
        ExprKind::MethodCall(receiver, _, _, args) => {
            out.push(receiver);
            out.extend(args.iter());
        }
        ExprKind::Tuple(items) | ExprKind::Array(items) => out.extend(items.iter()),
        ExprKind::StructLit(_, _, fields, base) => {
            out.extend(fields.iter().map(|(_, value)| value));
            if let Some(base) = base {
                out.push(base);
            }
        }
        ExprKind::Block(block) | ExprKind::Unsafe(block) | ExprKind::Loop(_, block) => {
            push_block(block, out);
        }
        ExprKind::If(cond, then, otherwise) => {
            out.push(cond);
            push_block(then, out);
            if let Some(otherwise) = otherwise {
                out.push(otherwise);
            }
        }
        ExprKind::Match(scrutinee, arms) => {
            out.push(scrutinee);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    out.push(guard);
                }
                push_block(&arm.body, out);
            }
        }
        ExprKind::While(_, cond, block) => {
            out.push(cond);
            push_block(block, out);
        }
        ExprKind::IfChain(parts, then, otherwise) => {
            for part in parts {
                let (CondPart::Expr(value) | CondPart::Let(_, value)) = part;
                out.push(value);
            }
            push_block(then, out);
            if let Some(otherwise) = otherwise {
                out.push(otherwise);
            }
        }
        ExprKind::WhileChain(_, parts, block) => {
            for part in parts {
                let (CondPart::Expr(value) | CondPart::Let(_, value)) = part;
                out.push(value);
            }
            push_block(block, out);
        }
        ExprKind::For(_, _, iter, block) => {
            out.push(iter);
            push_block(block, out);
        }
        ExprKind::Return(value) | ExprKind::Break(_, value) => out.extend(value.as_deref()),
        ExprKind::Range(start, end, _) => {
            out.extend(start.as_deref());
            out.extend(end.as_deref());
        }
    }
}

fn push_block<'a>(block: &'a HirBlock, out: &mut Vec<&'a HirExpr>) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Let(_, _, init) => out.extend(init.as_ref()),
            StmtKind::Expr(expr) => out.push(expr),
            StmtKind::Item(_) => {}
        }
    }
    if let Some(tail) = &block.tail {
        out.push(tail);
    }
}

fn binop(op: AstBinOp) -> Option<BinOp> {
    Some(match op {
        AstBinOp::Add => BinOp::Add,
        AstBinOp::Sub => BinOp::Sub,
        AstBinOp::Mul => BinOp::Mul,
        AstBinOp::Div => BinOp::Div,
        AstBinOp::Rem => BinOp::Rem,
        AstBinOp::Eq => BinOp::Eq,
        AstBinOp::Ne => BinOp::Ne,
        AstBinOp::Lt => BinOp::Lt,
        AstBinOp::Le => BinOp::Le,
        AstBinOp::Gt => BinOp::Gt,
        AstBinOp::Ge => BinOp::Ge,
        AstBinOp::BitAnd => BinOp::BitAnd,
        AstBinOp::BitOr => BinOp::BitOr,
        AstBinOp::BitXor => BinOp::BitXor,
        AstBinOp::Shl => BinOp::Shl,
        AstBinOp::Shr => BinOp::Shr,
        AstBinOp::And | AstBinOp::Or => return None,
    })
}

fn assign_binop(op: AssignOp) -> Option<AstBinOp> {
    Some(match op {
        AssignOp::Assign => return None,
        AssignOp::AddAssign => AstBinOp::Add,
        AssignOp::SubAssign => AstBinOp::Sub,
        AssignOp::MulAssign => AstBinOp::Mul,
        AssignOp::DivAssign => AstBinOp::Div,
        AssignOp::RemAssign => AstBinOp::Rem,
        AssignOp::BitAndAssign => AstBinOp::BitAnd,
        AssignOp::BitOrAssign => AstBinOp::BitOr,
        AssignOp::BitXorAssign => AstBinOp::BitXor,
        AssignOp::ShlAssign => AstBinOp::Shl,
        AssignOp::ShrAssign => AstBinOp::Shr,
    })
}

fn collect_block_locals(pkg: &Package, block: &HirBlock, out: &mut Vec<LocalId>) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Let(_, _, init) => {
                if let Some(init) = init {
                    collect_expr_locals(pkg, init, out);
                }
            }
            StmtKind::Expr(expr) => collect_expr_locals(pkg, expr, out),
            StmtKind::Item(_) => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_expr_locals(pkg, tail, out);
    }
}

/// Collect every local an expression reads, including inside nested closures.
fn collect_expr_locals(pkg: &Package, expr: &HirExpr, out: &mut Vec<LocalId>) {
    match &expr.kind {
        ExprKind::Lit(_) | ExprKind::Continue(_) => {}
        ExprKind::Res(Res::Local(id), _) => out.push(*id),
        ExprKind::Res(..) => {}
        ExprKind::Unary(_, inner)
        | ExprKind::Deref(inner)
        | ExprKind::Try(inner)
        | ExprKind::Field(inner, _)
        | ExprKind::TupleField(inner, _)
        | ExprKind::Cast(inner, _)
        | ExprKind::Ref(_, inner) => collect_expr_locals(pkg, inner, out),
        ExprKind::Binary(_, lhs, rhs)
        | ExprKind::Assign(_, lhs, rhs)
        | ExprKind::Index(lhs, rhs)
        | ExprKind::ArrayRepeat(lhs, rhs) => {
            collect_expr_locals(pkg, lhs, out);
            collect_expr_locals(pkg, rhs, out);
        }
        ExprKind::Call(callee, args) => {
            collect_expr_locals(pkg, callee, out);
            for arg in args {
                collect_expr_locals(pkg, arg, out);
            }
        }
        ExprKind::MethodCall(receiver, _, _, args) => {
            collect_expr_locals(pkg, receiver, out);
            for arg in args {
                collect_expr_locals(pkg, arg, out);
            }
        }
        ExprKind::Tuple(items) | ExprKind::Array(items) => {
            for item in items {
                collect_expr_locals(pkg, item, out);
            }
        }
        ExprKind::StructLit(_, _, fields, base) => {
            for (_, value) in fields {
                collect_expr_locals(pkg, value, out);
            }
            if let Some(base) = base {
                collect_expr_locals(pkg, base, out);
            }
        }
        ExprKind::Block(block) | ExprKind::Unsafe(block) | ExprKind::Loop(_, block) => {
            collect_block_locals(pkg, block, out);
        }
        ExprKind::If(cond, then, otherwise) => {
            collect_expr_locals(pkg, cond, out);
            collect_block_locals(pkg, then, out);
            if let Some(otherwise) = otherwise {
                collect_expr_locals(pkg, otherwise, out);
            }
        }
        ExprKind::Match(scrutinee, arms) => {
            collect_expr_locals(pkg, scrutinee, out);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    collect_expr_locals(pkg, guard, out);
                }
                collect_block_locals(pkg, &arm.body, out);
            }
        }
        ExprKind::While(_, cond, block) => {
            collect_expr_locals(pkg, cond, out);
            collect_block_locals(pkg, block, out);
        }
        ExprKind::IfChain(parts, then, otherwise) => {
            for part in parts {
                let (CondPart::Expr(value) | CondPart::Let(_, value)) = part;
                collect_expr_locals(pkg, value, out);
            }
            collect_block_locals(pkg, then, out);
            if let Some(otherwise) = otherwise {
                collect_expr_locals(pkg, otherwise, out);
            }
        }
        ExprKind::WhileChain(_, parts, block) => {
            for part in parts {
                let (CondPart::Expr(value) | CondPart::Let(_, value)) = part;
                collect_expr_locals(pkg, value, out);
            }
            collect_block_locals(pkg, block, out);
        }
        ExprKind::For(_, _, iter, block) => {
            collect_expr_locals(pkg, iter, out);
            collect_block_locals(pkg, block, out);
        }
        ExprKind::Closure(_, _, _, def) => collect_block_locals(pkg, pkg.closure_block(*def), out),
        ExprKind::Return(value) | ExprKind::Break(_, value) => {
            if let Some(value) = value {
                collect_expr_locals(pkg, value, out);
            }
        }
        ExprKind::Range(start, end, _) => {
            if let Some(start) = start {
                collect_expr_locals(pkg, start, out);
            }
            if let Some(end) = end {
                collect_expr_locals(pkg, end, out);
            }
        }
    }
}

/// Collect the `&` expressions whose operand a `let` initializer extends to
/// the end of the enclosing block: `&` itself, and the operands of tuples,
/// arrays, struct literals, constructor arguments, casts and the tails of
/// blocks, `if` branches and `match` arms.
fn extending(pkg: &Package, expr: &HirExpr, out: &mut FxHashSet<shiba_ast::NodeId>) {
    match &expr.kind {
        ExprKind::Ref(_, inner) => {
            out.insert(expr.id);
            // `&(&make())[1..]` keeps `make()` too.
            match convert::parts(inner).last() {
                Some(root) if matches!(root.kind, ExprKind::Ref(..)) => extending(pkg, root, out),
                _ => extending(pkg, inner, out),
            }
        }
        // A real call's arguments are NOT extending positions. Rust
        // extends a temporary only through `&expr` itself, a tuple/array
        // element, a struct field, a constructor's arguments, a cast or a
        // block tail — so `let x: &String = id(&String::from("a"))` keeps the
        // temporary in the statement, and borrowing past it is E0716.
        // Recursing into every `Call` here lifted the argument's temporary to
        // the `let`, which accepted that program.
        //
        // A tuple struct or tuple variant constructor is the exception: its
        // arguments ARE extending, so `let x = Some(&make())` keeps `make()`'s
        // temporary alive. shiba lowers constructors as `Call`, so the
        // constructor's def has to be told apart from a function's.
        ExprKind::Call(callee, args) => {
            let constructor = match &callee.kind {
                ExprKind::Res(Res::Def(def), _) => {
                    matches!(pkg.def(*def).kind, DefKind::Struct | DefKind::Variant)
                }
                _ => false,
            };
            if constructor {
                for arg in args {
                    extending(pkg, arg, out);
                }
            }
        }
        ExprKind::Tuple(items) | ExprKind::Array(items) => {
            for item in items {
                extending(pkg, item, out);
            }
        }
        ExprKind::StructLit(_, _, fields, _) => {
            for (_, field) in fields {
                extending(pkg, field, out);
            }
        }
        ExprKind::Cast(inner, _) => extending(pkg, inner, out),
        ExprKind::Block(block) | ExprKind::Unsafe(block) => extending_tail(pkg, block, out),
        ExprKind::If(_, then, otherwise) | ExprKind::IfChain(_, then, otherwise) => {
            extending_tail(pkg, then, out);
            if let Some(otherwise) = otherwise {
                extending(pkg, otherwise, out);
            }
        }
        ExprKind::Match(_, arms) => {
            for arm in arms {
                extending_tail(pkg, &arm.body, out);
            }
        }
        _ => {}
    }
}

/// The `e` of a `let P = e else { D }`, which is a `match` whose last arm
/// diverges.
fn let_else_operand(expr: &HirExpr) -> Option<&HirExpr> {
    match &expr.kind {
        ExprKind::Match(operand, arms) if arms.last().is_some_and(|arm| arm.diverges) => {
            Some(operand)
        }
        _ => None,
    }
}

fn extending_tail(pkg: &Package, block: &HirBlock, out: &mut FxHashSet<shiba_ast::NodeId>) {
    if let Some(tail) = &block.tail {
        extending(pkg, tail, out);
    }
}

/// Whether `op` compares, and so takes both sides by reference.
fn is_comparison(op: AstBinOp) -> bool {
    matches!(
        op,
        AstBinOp::Eq | AstBinOp::Ne | AstBinOp::Lt | AstBinOp::Le | AstBinOp::Gt | AstBinOp::Ge
    )
}

/// The SIR constant of a scalar constant value; an array has none.
fn const_kind(value: &ConstValue) -> ConstKind {
    match *value {
        ConstValue::Int(bits) => ConstKind::Int(bits),
        ConstValue::Float(value) => ConstKind::Float(value.to_bits()),
        ConstValue::Bool(value) => ConstKind::Bool(value),
        ConstValue::Char(value) => ConstKind::Char(value),
        ConstValue::Str(text) => ConstKind::Str(text),
        ConstValue::Bytes(ref bytes) => ConstKind::Bytes(bytes.clone()),
        ConstValue::Fn(def) => ConstKind::FnItem(def, Substs::empty()),
        ConstValue::Array(_)
        | ConstValue::Repeat(..)
        | ConstValue::Adt(..)
        | ConstValue::Slice(_)
        | ConstValue::Dyn(..) => ConstKind::ZeroSized,
    }
}
