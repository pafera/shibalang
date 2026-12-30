//! Expressions, blocks and statements.

use super::{
    pattern_bindings, AggKind, ByRef, CastKind, Const, ConstKind, DefKind, ExprKind, HirBlock,
    HirExpr, HirId, HirPat, HirStmt, Lit, Local, Lowerer, Mutability, Operand, PatKind, Place,
    Region, Res, Rvalue, Span, Stmt, StmtKind, Substs, Symbol, Ty, TyKind,
};
use shiba_hir::{HirType, TypeKind};

use shiba_hir::let_else_operand;

impl Lowerer<'_, '_> {
    /// Whether a `let`'s written type says what its lifetimes are. What is
    /// under a `_` is inferred: the `'static` that `v.contains(&"a")` puts
    /// there is nobody's demand.
    fn states_lifetimes(&self, ty: &HirType) -> bool {
        let (infer, named) = self.lifetimes_in(ty);
        named || !infer
    }

    /// Whether `ty` has a `_`, and whether it may name a lifetime.
    fn lifetimes_in(&self, ty: &HirType) -> (bool, bool) {
        let all = |types: &[HirType]| {
            types.iter().fold((false, false), |sum, ty| {
                let one = self.lifetimes_in(ty);
                (sum.0 || one.0, sum.1 || one.1)
            })
        };
        match &ty.kind {
            TypeKind::Infer => (true, false),
            TypeKind::Ref(None, _, inner)
            | TypeKind::Array(inner, _)
            | TypeKind::ArrayInfer(inner)
            | TypeKind::Slice(inner) => self.lifetimes_in(inner),
            TypeKind::Tuple(items) => all(items),
            TypeKind::Res(res, args) => {
                let (infer, named) = all(args);
                let plain = match res {
                    Res::Def(def) => matches!(
                        self.ctxt.pkg().def(*def).kind,
                        DefKind::Struct | DefKind::Enum
                    ),
                    res => matches!(res, Res::Prim(_)),
                };
                (infer, named || !plain)
            }
            TypeKind::Const(_) | TypeKind::Never => (false, false),
            _ => (false, true),
        }
    }

    // ---- expressions ------------------------------------------------------

    /// The type `expr` had before typeck coerced it to `Box<dyn Trait>`.
    pub(super) fn unsized_source(&self, expr: &HirExpr) -> Option<Ty> {
        if self.unsizing.contains_key(&expr.id) {
            return None;
        }
        let key = HirId::new(self.hir_owner, expr.id);
        self.results.unsized_from.get(&key).copied()
    }

    /// The item or closure type of `expr`, reified to a `fn` pointer,
    /// when it is neither a path to the item nor the closure itself.
    pub(super) fn reified_source(&self, expr: &HirExpr) -> Option<Ty> {
        let item = match &expr.kind {
            ExprKind::Res(Res::Def(def), _) => !matches!(
                self.ctxt.pkg().def(*def).kind,
                DefKind::Const | DefKind::AssocConst | DefKind::Static | DefKind::ExternStatic
            ),
            ExprKind::Closure(..) => true,
            _ => false,
        };
        if item || self.unsizing.contains_key(&expr.id) {
            return None;
        }
        let key = HirId::new(self.hir_owner, expr.id);
        self.results.reified_from.get(&key).copied()
    }

    /// The reference type `expr` had before typeck made it a `Path` view.
    pub(super) fn view_source(&self, expr: &HirExpr) -> Option<Ty> {
        if self.unsizing.contains_key(&expr.id) {
            return None;
        }
        let key = HirId::new(self.hir_owner, expr.id);
        self.results.view_from.get(&key).copied()
    }

    /// `expr`, a reference of type `source` to a `Path` or a `PathBuf`, as
    /// the view: a copy of the one, `as_path` of the other.
    pub(super) fn view_into(&mut self, expr: &HirExpr, source: Ty, dest: Place) {
        let target = self.ty_of(expr);
        let temp = self.temp(source);
        self.unsizing.insert(expr.id, source);
        self.expr_into(expr, Place::new(temp));
        self.unsizing.remove(&expr.id);
        let mut place = Place::new(temp);
        let mut ty = source;
        let mut referent = source;
        while let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
            referent = inner;
            if !matches!(self.tcx().kind_ref(inner), TyKind::Ref(..)) {
                break;
            }
            place = place.deref();
            ty = inner;
        }
        let (TyKind::Adt(view, _), TyKind::Adt(owner, _)) =
            (self.tcx().kind(target), self.tcx().kind(referent))
        else {
            return;
        };
        if view == owner {
            self.assign(dest, Rvalue::Use(Operand::Copy(place.deref())));
            return;
        }
        let method = if self.ctxt.is_lang(view, "Path") {
            "as_path"
        } else {
            "as_os_str"
        };
        let Some(def) = self.inherent_fn(owner, method) else {
            return;
        };
        let func = self.fn_item(def, &Substs::new(Vec::new()));
        self.call(func, vec![Operand::Copy(place)], dest);
    }

    /// The reference type `expr` had before typeck coerced it to another.
    pub(super) fn ref_source(&self, expr: &HirExpr) -> Option<Ty> {
        if self.unsizing.contains_key(&expr.id) {
            return None;
        }
        let key = HirId::new(self.hir_owner, expr.id);
        self.results.ref_coerced_from.get(&key).copied()
    }

    /// `expr`, of reference type `source`, coerced to its recorded type: a
    /// reborrow of the referent after any derefs, or an unsizing cast. A place
    /// is borrowed through rather than moved, so a `&mut` stays usable.
    pub(super) fn ref_coerce_into(&mut self, expr: &HirExpr, source: Ty, dest: Place) {
        let target = self.ty_of(expr);
        self.unsizing.insert(expr.id, source);
        // A `&mut` reborrow goes through `IndexMut`/`DerefMut` (`f(v[i])`).
        let mutable = matches!(
            self.tcx().kind_ref(target),
            TyKind::Ref(_, Mutability::Mut, _)
        );
        let outer = std::mem::replace(&mut self.mutable_place, mutable);
        // A closure may hold only the referent.
        let pointee = self.upvar_pointee(expr);
        let place = match pointee {
            Some(_) => None,
            None => self.place(expr),
        };
        self.mutable_place = outer;
        let base = match (&pointee, place) {
            (Some(pointee), _) => pointee.clone(),
            (None, Some(place)) => place.deref(),
            (None, None) => {
                let temp = self.temp(source);
                self.expr_into(expr, Place::new(temp));
                Place::new(temp).deref()
            }
        };
        self.unsizing.remove(&expr.id);
        let TyKind::Ref(_, mutability, referent) = self.tcx().kind(target) else {
            unreachable!("a reference is coerced to a reference")
        };
        if let Some(reached) = self.deref_chain(base.clone(), referent, mutability) {
            self.assign(dest, Rvalue::Ref(mutability, reached));
            return;
        }
        let source_referent = base.ty(&self.body, self.ctxt);
        let borrowed = self
            .tcx()
            .intern(TyKind::Ref(Region::Erased, mutability, source_referent));
        let temp = self.temp(borrowed);
        self.assign(temp, Rvalue::Ref(mutability, base));
        let cast = Rvalue::Cast(CastKind::Unsize, Operand::Move(Place::new(temp)), target);
        self.assign(dest, cast);
    }

    /// A string literal typeck coerced to `String`: `From::<&str>::from` of it.
    pub(super) fn string_literal(&mut self, expr: &HirExpr) -> Option<Operand> {
        let key = HirId::new(self.hir_owner, expr.id);
        if !self.results.string_literals.contains(&key) {
            return None;
        }
        let ExprKind::Lit(lit) = &expr.kind else {
            return None;
        };
        let tcx = self.tcx();
        let source = tcx.intern(TyKind::Ref(Region::Static, Mutability::Not, tcx.str()));
        let text = self.literal(lit, source);
        let target = self.ty_of(expr);
        Some(self.convert(text, source, target))
    }

    /// Lower `expr` as a value. What the caller emits next is attributed to
    /// the caller's own span again, not to its last operand.
    pub(super) fn expr(&mut self, expr: &HirExpr) -> Operand {
        let outer = std::mem::replace(&mut self.mutable_place, false);
        let span = self.span;
        let value = self.value(expr);
        self.mutable_place = outer;
        self.span = span;
        value
    }

    pub(super) fn value(&mut self, expr: &HirExpr) -> Operand {
        self.span = expr.span;
        if let Some(string) = self.string_literal(expr) {
            return string;
        }
        if self.unsized_source(expr).is_some()
            || self.ref_source(expr).is_some()
            || self.view_source(expr).is_some()
            || self.reified_source(expr).is_some()
        {
            let local = self.temp(self.ty_of(expr));
            self.expr_into(expr, Place::new(local));
            return Operand::Move(Place::new(local));
        }
        if let Some(place) = self.place(expr) {
            return self.take(place);
        }
        if let ExprKind::Lit(lit) = &expr.kind {
            return self.literal(lit, self.ty_of(expr));
        }
        // A `return`, `break` or `continue` leaves no value, so no temp.
        if matches!(
            expr.kind,
            ExprKind::Return(_) | ExprKind::Break(..) | ExprKind::Continue(_)
        ) {
            self.expr_into(expr, Place::new(Local::RETURN));
            return self.unit();
        }
        let ty = self.ty_of(expr);
        let local = self.temp(ty);
        self.expr_into(expr, Place::new(local));
        Operand::Move(Place::new(local))
    }

    /// A range pattern's bound: a literal or a constant.
    pub(super) fn range_bound(&self, bound: &HirPat, ty: Ty) -> Operand {
        match &bound.kind {
            PatKind::Lit(lit) => self.literal(lit, ty),
            PatKind::Res(res) => self.const_of(res, ty),
            // Reported by typeck already.
            _ => Operand::Const(Const {
                ty,
                kind: ConstKind::ZeroSized,
                written: None,
            }),
        }
    }

    pub(super) fn literal(&self, lit: &Lit, ty: Ty) -> Operand {
        let kind = match lit {
            Lit::Int { value, .. } => ConstKind::Int(*value),
            Lit::NegInt { value, .. } => {
                let bits = match self.int_min(ty) {
                    Some(min) => {
                        min.wrapping_shl(1).wrapping_sub(*value)
                            & min.wrapping_shl(1).wrapping_sub(1)
                    }
                    None => 0,
                };
                ConstKind::Int(bits)
            }
            Lit::Float { value, .. } => ConstKind::Float(value.to_bits()),
            // A long text (`include_str`) stays out of the interner, which
            // never frees.
            Lit::Str(text) | Lit::RawStr(text) if text.len() > shiba_typeck::LONG_STR => {
                ConstKind::Bytes(std::sync::Arc::from(text.as_bytes()))
            }
            Lit::Str(text) | Lit::RawStr(text) => ConstKind::Str(Symbol::intern(text)),
            Lit::ByteStr(bytes) => ConstKind::Bytes(bytes.clone()),
            Lit::Char(value) => ConstKind::Char(*value),
            Lit::Bool(value) => ConstKind::Bool(*value),
        };
        Operand::Const(Const {
            ty,
            kind,
            written: None,
        })
    }

    pub(super) fn expr_into(&mut self, expr: &HirExpr, dest: Place) {
        let outer = std::mem::replace(&mut self.mutable_place, false);
        let span = self.span;
        self.value_into(expr, dest);
        self.mutable_place = outer;
        self.span = span;
    }

    pub(super) fn value_into(&mut self, expr: &HirExpr, dest: Place) {
        self.span = expr.span;
        if let Some(string) = self.string_literal(expr) {
            self.assign(dest, Rvalue::Use(string));
            return;
        }
        if let Some(source) = self.unsized_source(expr) {
            let target = self.ty_of(expr);
            let temp = self.temp(source);
            self.unsizing.insert(expr.id, source);
            self.expr_into(expr, Place::new(temp));
            self.unsizing.remove(&expr.id);
            let operand = Operand::Move(Place::new(temp));
            self.assign(dest, Rvalue::Cast(CastKind::Unsize, operand, target));
            return;
        }
        if let Some(source) = self.view_source(expr) {
            self.view_into(expr, source, dest);
            return;
        }
        if let Some(source) = self.ref_source(expr) {
            self.ref_coerce_into(expr, source, dest);
            return;
        }
        if let Some(source) = self.reified_source(expr) {
            if let TyKind::FnDef(def, substs) | TyKind::Closure(def, substs) =
                self.tcx().kind(source)
            {
                let ty = self.ty_of(expr);
                let temp = self.temp(source);
                self.unsizing.insert(expr.id, source);
                self.expr_into(expr, Place::new(temp));
                self.unsizing.remove(&expr.id);
                let kind = ConstKind::FnItem(def, substs);
                self.assign(
                    dest,
                    Rvalue::Use(Operand::Const(Const {
                        ty,
                        kind,
                        written: None,
                    })),
                );
                return;
            }
        }
        if let Some(place) = self.place(expr) {
            let value = self.take(place);
            self.assign(dest, Rvalue::Use(value));
            return;
        }
        match &expr.kind {
            ExprKind::Lit(lit) => {
                let value = self.literal(lit, self.ty_of(expr));
                self.assign(dest, Rvalue::Use(value));
            }
            ExprKind::Res(res, _) => self.res_into(res, expr, dest),
            ExprKind::Unary(op, inner) => self.unary_into(expr, *op, inner, dest),
            ExprKind::Binary(op, lhs, rhs) => self.binary_into(expr, *op, lhs, rhs, dest),
            ExprKind::Assign(op, lhs, rhs) => self.assign_op_into(expr, *op, lhs, rhs, dest),
            ExprKind::Call(callee, args) => {
                let builtin = self.builtin_callee(callee);
                let callee = builtin.as_ref().unwrap_or(callee);
                if let ExprKind::Res(Res::Def(def), _) = &callee.kind {
                    if self.constructor_into(*def, args, expr, &dest) {
                        return;
                    }
                }
                // As at the end of Rust's `format!` and `println!`, the
                // arguments' temporaries die with the call.
                self.enter_temps();
                let formatted = self.format_into(expr, callee, args, &dest);
                self.exit_scope();
                if formatted {
                    return;
                }
                if self.assert_into(expr, callee, args, &dest) {
                    return;
                }
                let func = self.callee(expr, callee);
                let args: Vec<Operand> = args
                    .iter()
                    .enumerate()
                    .map(|(at, arg)| {
                        let operand = self.arg(arg);
                        let operand = self.settle(operand, &args[at + 1..]);
                        self.pin(operand)
                    })
                    .collect();
                if let Operand::Const(Const {
                    kind: ConstKind::FnItem(..),
                    ..
                }) = &func
                {
                    self.mark_user_fn(callee);
                }
                self.call(func, args, dest);
            }
            ExprKind::MethodCall(receiver, _, _, args) => {
                self.method_into(expr, receiver, args, dest);
            }
            ExprKind::Field(..) | ExprKind::TupleField(..) | ExprKind::Deref(_)
                if self.upvar_place(expr).is_some() =>
            {
                let place = self.upvar_place(expr).unwrap_or(Place::new(Local::RETURN));
                let value = self.take(place);
                self.assign(dest, Rvalue::Use(value));
            }
            ExprKind::Field(inner, name) => {
                let base = self.base_place(inner);
                let place = self.field_place(base, name.name);
                let value = self.read(place);
                self.assign(dest, Rvalue::Use(value));
            }
            ExprKind::TupleField(inner, index) => {
                let base = self.base_place(inner);
                let place = self.tuple_field_place(base, *index);
                let value = self.read(place);
                self.assign(dest, Rvalue::Use(value));
            }
            ExprKind::Index(base, index) => {
                let place = if let Some(resolution) = self.method_resolution(expr) {
                    self.overloaded_index(expr, base, index, &resolution)
                } else {
                    let base = self.base_place(base);
                    self.index_place(base, index)
                };
                let value = self.read(place);
                self.assign(dest, Rvalue::Use(value));
            }
            ExprKind::Deref(inner) => {
                let place = if self.overloaded(self.ty_of(inner)).is_some() {
                    self.base_place(expr)
                } else {
                    self.base_place(inner).deref()
                };
                let value = self.take(place);
                self.assign(dest, Rvalue::Use(value));
            }
            ExprKind::Try(inner) => self.try_into(inner, dest),
            ExprKind::Cast(inner, _) => self.cast_into(expr, inner, dest),
            ExprKind::Ref(mutability, inner) => self.ref_into(expr, *mutability, inner, dest),
            ExprKind::Tuple(items) => {
                let operands = self.pinned_all(items);
                self.assign(dest, Rvalue::Aggregate(AggKind::Tuple, operands));
            }
            ExprKind::Array(items) => {
                let operands = self.pinned_all(items);
                self.assign(dest, Rvalue::Aggregate(AggKind::Array, operands));
            }
            ExprKind::ArrayRepeat(value, _) => self.repeat_into(expr, value, dest),
            ExprKind::StructLit(res, _, fields, base) => {
                self.struct_into(expr, res, fields, base.as_deref(), dest);
            }
            ExprKind::Block(block) => {
                let value = self.block_value(block);
                // A block that diverged has no value to store.
                if self.current.is_some() {
                    self.assign_operand(dest, value);
                }
            }
            ExprKind::If(cond, then, otherwise) => {
                self.if_into(cond, then, otherwise.as_deref(), dest);
            }
            ExprKind::Match(scrutinee, arms) => self.match_into(scrutinee, arms, dest),
            ExprKind::Loop(label, body) => {
                self.loop_into(expr, label.as_ref().map(|label| label.name), body, dest);
            }
            ExprKind::While(label, cond, body) => {
                self.while_into(label.as_ref().map(|label| label.name), cond, body, dest);
            }
            ExprKind::IfChain(parts, then, otherwise) => {
                self.if_chain_into(parts, then, otherwise.as_deref(), dest);
            }
            ExprKind::WhileChain(label, parts, body) => {
                let label = label.as_ref().map(|label| label.name);
                self.while_chain_into(label, parts, body, dest);
            }
            ExprKind::For(label, pat, iter, body) => {
                self.for_into(
                    label.as_ref().map(|label| label.name),
                    pat,
                    iter,
                    body,
                    dest,
                );
            }
            ExprKind::Closure(moved, params, _, def) => {
                self.closure_into(expr, *moved, params, *def, dest);
            }
            ExprKind::Return(value) => self.return_into(value.as_deref()),
            ExprKind::Break(label, value) => {
                self.break_into(label.as_ref().map(|label| label.name), value.as_deref());
            }
            ExprKind::Continue(label) => {
                self.continue_into(label.as_ref().map(|label| label.name));
            }
            ExprKind::Unsafe(block) => {
                let value = self.block_value(block);
                if self.current.is_some() {
                    self.assign_operand(dest, value);
                }
            }
            ExprKind::Range(start, end, inclusive) => {
                self.range_into(expr, start.as_deref(), end.as_deref(), *inclusive, dest);
            }
        }
    }

    pub(super) fn block_value(&mut self, block: &HirBlock) -> Option<Operand> {
        self.enter_scope();
        for stmt in &block.stmts {
            self.stmt(stmt);
        }
        // `let P = e else { D }` where `P` binds nothing is a statement at the
        // end of a block too.
        let (tail, last) = match block.tail.as_deref() {
            Some(tail) if let_else_operand(tail).is_some() => (None, Some(tail)),
            tail => (tail, None),
        };
        if let Some(last) = last {
            self.span = last.span;
            self.let_stmt(let_else_operand(last), |this| {
                let _ = this.expr(last);
            });
        }
        // The tail's temporaries (a `MutexGuard`) die before the block's
        // locals (the `Mutex`), as in Rust 2024; its value is moved out of
        // them first, to a temporary of the enclosing scope.
        if let Some(scope) = self.scopes.last_mut() {
            scope.temps = false;
        }
        self.enter_temps();
        // A tail whose value typeck discarded is a statement: it runs,
        // and its value is dropped at the block's end.
        let discarded = tail.is_some_and(|tail| {
            self.results
                .discarded_tails
                .contains(&HirId::new(self.hir_owner, tail.id))
        });
        let value = if discarded {
            if let Some(tail) = tail {
                // A moved place (`x`) is moved into a temporary, so it
                // drops here, as Rust's `x;`.
                if let Operand::Move(place) = self.expr(tail) {
                    let owned = self
                        .scopes
                        .last()
                        .is_some_and(|scope| scope.locals.contains(&place.local));
                    if !owned || !place.proj.is_empty() {
                        let ty = place.ty(&self.body, self.ctxt);
                        let temp = self.temp(ty);
                        self.assign(Place::new(temp), Rvalue::Use(Operand::Move(place)));
                    }
                }
            }
            None
        } else {
            tail.map(|tail| self.expr(tail))
        };
        let value = match value {
            Some(value) if self.current.is_some() => Some(self.escape_temp(value)),
            value => value,
        };
        // A diverging tail (`return x`) already ended its temporaries.
        if self.current.is_some() {
            self.exit_scope();
        } else {
            self.pop_scope();
        }
        let value = match value {
            Some(value) if self.current.is_some() => Some(self.escape(value)),
            value => value,
        };
        // The block's locals die at its closing brace.
        let saved = self.span;
        if block.span.hi > block.span.lo {
            self.span = Span::new(block.span.file, block.span.hi - 1, block.span.hi);
        }
        self.exit_scope();
        self.span = saved;
        value
    }

    pub(super) fn stmt(&mut self, stmt: &HirStmt) {
        self.span = stmt.span;
        let init = match &stmt.kind {
            StmtKind::Let(_, _, Some(init)) => Some(let_else_operand(init).unwrap_or(init)),
            StmtKind::Expr(expr) => let_else_operand(expr),
            _ => None,
        };
        self.let_stmt(init, |this| this.stmt_kind(stmt));
    }

    /// Lower a statement by `run`. What `init`, the initializer of a `let`,
    /// borrows itself lives to the end of the block.
    fn let_stmt(&mut self, init: Option<&HirExpr>, run: impl FnOnce(&mut Self)) {
        self.enter_temps();
        let outer = self.let_scope;
        if let Some(init) = init {
            shiba_hir::extending(self.ctxt.pkg(), init, &mut |expr| {
                self.extended.insert(expr.id);
            });
            self.let_scope = Some(self.scopes.len() - 1);
        }
        run(self);
        self.let_scope = outer;
        self.exit_scope();
    }

    pub(super) fn stmt_kind(&mut self, stmt: &HirStmt) {
        match &stmt.kind {
            StmtKind::Let(pat, written, init) => {
                let written = written.as_ref().filter(|ty| self.states_lifetimes(ty));
                if let PatKind::Bind(ByRef::No, _, id, None) = &pat.kind {
                    let ty = self.local_ty(*id);
                    let data = self.hir.local(*id).clone();
                    let local = self.declare(ty, data.mutable, data.name, data.span);
                    if written.is_some() {
                        self.body.annotated.push(local);
                    }
                    self.scoped(local);
                    self.push(Stmt::StorageLive(local));
                    self.locals.insert(*id, local);
                    // No initializer leaves the local uninitialized; a
                    // later assignment initializes it, which movecheck tracks.
                    if let Some(init) = init {
                        let value = self.expr(init);
                        // A move into the binding happens at the initializer.
                        self.span = init.span;
                        self.assign(Place::new(local), Rvalue::Use(value));
                        self.scoped_last(local);
                    }
                    return;
                }
                // A place initializer is bound in place: unbound parts stay with the source.
                let Some(init) = init else {
                    // Each binding starts uninitialized, in pattern order.
                    let outer = self.enter_pattern(pat);
                    let mut ids = pattern_bindings(pat);
                    ids.sort_by_key(|id| self.hir.local(*id).span.lo);
                    for id in ids {
                        let local = self.binding_local(id);
                        if written.is_some() {
                            self.body.annotated.push(local);
                        }
                    }
                    self.enter_pattern_state(outer);
                    return;
                };
                // A mention of what this closure did not capture is
                // its creation's fake read.
                if pattern_bindings(pat).is_empty() && self.uncaptured(init) {
                    return;
                }
                // A pattern that binds nothing still enforces its
                // written type, on a temporary of that type.
                let place = if let Some(place) = self.matched_place(init, pat.has_ref_mut()) {
                    // A place is checked against the written type
                    // without being read, moved or copied.
                    if written.is_some() && pattern_bindings(pat).is_empty() {
                        let span = self.body.span;
                        let ty = self.pat_ty(pat);
                        let local = self.declare(ty, false, None, span);
                        self.body.annotated.push(local);
                        self.push(Stmt::Ascribe(local, place.clone()));
                    }
                    place
                } else {
                    let typed = written.is_some() && pattern_bindings(pat).is_empty();
                    let ty = if typed {
                        self.pat_ty(pat)
                    } else {
                        self.ty_of(init)
                    };
                    let local = self.temp(ty);
                    if typed {
                        self.body.annotated.push(local);
                    }
                    let place = Place::new(local);
                    self.expr_into(init, place.clone());
                    place
                };
                // A pattern that binds nothing still matches the place,
                // so the loans its value holds stay live to here (rustc's
                // `PlaceMention`). `let (_, _) = p` is such a pattern
                // too, not just a bare `_`.
                if pattern_bindings(pat).is_empty() {
                    self.push(Stmt::Mention(place.clone()));
                }
                self.bind_pattern(pat, &place);
                // A destructuring `let` with a written type annotates
                // every binding it makes, so a `'static` field of it enforces
                // its type as a simple `let` already does
                // (`let (x, n): (&'static str, i32) = (local.as_str(), 1)`).
                if written.is_some() {
                    for id in pattern_bindings(pat) {
                        if let Some(&local) = self.locals.get(&id) {
                            self.body.annotated.push(local);
                        }
                    }
                }
            }
            StmtKind::Expr(expr) => {
                let _ = self.expr(expr);
            }
            StmtKind::Item(_) => {}
        }
    }
}
