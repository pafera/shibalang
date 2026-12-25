//! `const fn` evaluation: an initializer that calls one, and the bodies it
//! calls, are interpreted over [`ConstValue`] from their typed HIR. Generic
//! functions run at the types the call instantiates; a step limit bounds
//! the work.

use std::sync::Arc;

use shiba_ast::{AssignOp, BinOp, ByRef, Lit, Mutability, Symbol, UnOp};
use shiba_diag::codes;
use shiba_hir::{
    Body, CondPart, DefId, DefKind, ExprKind, HirBlock, HirExpr, HirId, HirPat, HirType, ItemKind,
    LocalId, Package, PatKind, Res, StmtKind, TypeKind,
};
use shiba_span::Span;
use shiba_types::{FloatTy, GenericArg, Substs, TraitRef, Ty, TyKind, UintTy};

use crate::consts::{error, lazy, sext, ConstError, ConstValue, LONG_STR};
use crate::infer::{InferCtxt, MethodKind, TypeckResults};
use crate::solve::{ImplSource, Solver};
use crate::GlobalCtxt;

/// The most expressions and loop turns one constant may evaluate.
pub(crate) const STEP_LIMIT: u64 = 10_000_000;
/// The deepest chain of `const fn` calls.
const DEPTH_LIMIT: usize = 256;

/// Whether `def` is a `const fn`.
pub(crate) fn is_const_fn(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    matches!(ctxt.pkg().item(def), Some(ItemKind::Fn(sig)) if sig.is_const)
}

/// The `std::intrinsics` a `const fn` may call.
pub(crate) fn const_intrinsic(name: &str) -> bool {
    matches!(
        name,
        "int_bitand"
            | "int_bitor"
            | "int_bitxor"
            | "int_bitnot"
            | "int_shl"
            | "int_shr"
            | "int_wrapping_add"
            | "int_wrapping_sub"
            | "int_wrapping_mul"
            | "int_add_overflows"
            | "int_sub_overflows"
            | "int_mul_overflows"
            | "int_count_ones"
            | "int_leading_zeros"
            | "int_trailing_zeros"
            | "size_of"
            | "align_of"
    )
}

/// Whether `def` is `std::panic::panic` or `panic_with`, which a `const fn`
/// may call: evaluating one is an error.
pub(crate) fn is_panic(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    let pkg = ctxt.pkg();
    let data = pkg.def(def);
    let parent = data.parent.map(|parent| pkg.def(parent));
    matches!(data.name.as_str(), "panic" | "panic_with")
        && parent.is_some_and(|module| {
            module.name.as_str() == "panic"
                && module
                    .parent
                    .is_some_and(|std| pkg.def(std).name.as_str() == "std")
        })
}

/// The size and alignment of a type whose layout needs no definition:
/// `shiba_mono`'s `compute_layout` for primitives, pointers and arrays. The
/// size is `None` when it reaches the target's bound.
///
/// `is_sized` says whether what a parameter or projection stands for always is.
pub(crate) fn scalar_layout(
    ctxt: &GlobalCtxt<'_>,
    ty: Ty,
    is_sized: &dyn Fn(Ty) -> bool,
) -> Option<(Option<u64>, u64)> {
    let tcx = ctxt.tcx();
    let pointer = ctxt.pointer_size();
    let size = match tcx.kind(ty) {
        TyKind::Bool => 1,
        TyKind::Char => 4,
        TyKind::Float(FloatTy::F32) => 4,
        TyKind::Float(FloatTy::F64) => 8,
        TyKind::Unit => return Some((Some(0), 1)),
        TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => match tcx.kind(inner) {
            TyKind::Str | TyKind::Slice(_) | TyKind::Dyn(..) => {
                return Some((Some(2 * pointer), pointer))
            }
            TyKind::Error => return None,
            TyKind::Param(..) | TyKind::Projection { .. } if !is_sized(inner) => return None,
            _ => pointer,
        },
        TyKind::FnPtr(..) => pointer,
        TyKind::Array(inner, len) => {
            let (size, align) = scalar_layout(ctxt, inner, is_sized)?;
            let len = tcx.const_value(len)?;
            let size = size
                .and_then(|size| size.checked_mul(len))
                .filter(|&size| size < ctxt.size_bound());
            return Some((size, align));
        }
        kind => {
            let (min, max) = crate::check::int_bounds(kind, pointer)?;
            u64::from(max.count_ones() + u32::from(min < 0)) / 8
        }
    };
    Some((Some(size), size))
}

/// Whether `def` is std's inherent `len` of a slice or `str`.
fn sequence_len(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    std_method(ctxt, def, "len", |kind| {
        matches!(kind, TyKind::Slice(_) | TyKind::Str)
    })
}

/// Whether `def` is std's `str::as_bytes`.
fn str_as_bytes(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    std_method(ctxt, def, "as_bytes", |kind| matches!(kind, TyKind::Str))
}

/// Whether `def` is std's inherent method `name` of a type that is `of`.
fn std_method(ctxt: &GlobalCtxt<'_>, def: DefId, name: &str, of: impl Fn(TyKind) -> bool) -> bool {
    let pkg = ctxt.pkg();
    let data = pkg.def(def);
    data.name.as_str() == name
        && crate::solve::in_std(ctxt, def)
        && (data.parent).is_some_and(|parent| match pkg.item(parent) {
            Some(ItemKind::Impl(imp)) if imp.trait_ref.is_none() => {
                (ctxt.type_of(parent)).is_some_and(|ty| of(ctxt.tcx().kind(ty)))
            }
            _ => false,
        })
}

/// Whether `expr` holds a block with a `let`, a branch or a loop, which
/// only the interpreter evaluates.
pub(crate) fn has_block_statements(expr: &HirExpr) -> bool {
    struct Finder(bool);
    impl<'h> shiba_hir::visit::Visitor<'h> for Finder {
        fn walk_expr(&mut self, expr: &'h HirExpr) {
            self.0 |= match &expr.kind {
                ExprKind::Block(block) | ExprKind::Unsafe(block) => {
                    (block.stmts.iter()).any(|stmt| matches!(stmt.kind, StmtKind::Let(..)))
                }
                ExprKind::If(..)
                | ExprKind::IfChain(..)
                | ExprKind::Match(..)
                | ExprKind::Loop(..)
                | ExprKind::While(..)
                | ExprKind::WhileChain(..)
                | ExprKind::For(..)
                // So does a cast.
                | ExprKind::Cast(..) => true,
                _ => false,
            };
            if !self.0 {
                shiba_hir::visit::walk::expr(self, expr);
            }
        }
    }
    let mut finder = Finder(false);
    shiba_hir::visit::Visitor::walk_expr(&mut finder, expr);
    finder.0
}

/// The resolver listed traits for this `H::S`; typeck picked one.
fn picked(args: &[HirType]) -> bool {
    matches!(
        args.last().map(|arg| &arg.kind),
        Some(TypeKind::Candidates(..))
    )
}

/// Whether `expr` calls a function anywhere (a constructor is not a call),
/// or reads `H::S` whose impl typeck picks.
pub(crate) fn has_call(ctxt: &GlobalCtxt<'_>, expr: &HirExpr) -> bool {
    struct Finder<'a, 'pkg> {
        ctxt: &'a GlobalCtxt<'pkg>,
        found: bool,
    }
    impl<'h, 'pkg: 'h> shiba_hir::visit::Visitor<'h> for Finder<'_, 'pkg> {
        fn package(&self) -> Option<&'h shiba_hir::Package> {
            Some(self.ctxt.pkg())
        }

        fn walk_expr(&mut self, expr: &'h HirExpr) {
            match &expr.kind {
                ExprKind::MethodCall(..) => self.found = true,
                ExprKind::Res(_, Some(args)) if picked(args) => self.found = true,
                ExprKind::Call(callee, _) => {
                    let ctor = matches!(&callee.kind, ExprKind::Res(Res::Def(def), _)
                        if matches!(self.ctxt.pkg().def(*def).kind, DefKind::Variant | DefKind::Struct));
                    if !ctor {
                        self.found = true;
                    }
                }
                _ => {}
            }
            if !self.found {
                shiba_hir::visit::walk::expr(self, expr);
            }
        }
    }
    let mut finder = Finder { ctxt, found: false };
    shiba_hir::visit::Visitor::walk_expr(&mut finder, expr);
    finder.found
}

/// The value of the initializer of the `const` or `static` `def`, of type
/// `ty`, which calls a `const fn`.
pub(crate) fn eval_initializer(
    ctxt: &GlobalCtxt<'_>,
    def: DefId,
    ty: Ty,
) -> Result<ConstValue, ConstError> {
    let span = ctxt.pkg().def(def).span;
    let Some(body) = ctxt.pkg().bodies.get(&def) else {
        return Err(error(codes::E0729, span, "this constant has no value"));
    };
    let results = results_of(ctxt, def)?;
    let mut interp = Interp {
        ctxt,
        frames: vec![Frame {
            def,
            results,
            substs: Substs::empty(),
            body,
            locals: vec![None; body.locals.len()],
        }],
        steps: 0,
        origin: None,
    };
    let value = match interp.expr(&body.value) {
        Ok(value) | Err(Stop::Return(value)) => value,
        Err(Stop::Err(error)) => return Err(error),
        Err(_) => return Err(unsupported(body.value.span)),
    };
    let value = interp.value(value);
    let value = value.map_err(|stop| match stop {
        Stop::Err(error) => error,
        _ => unsupported(body.value.span),
    })?;
    interp.finish(value, ty, body.value.span)
}

/// `def`'s typeck results, checked once per context.
pub(crate) fn results_of(
    ctxt: &GlobalCtxt<'_>,
    def: DefId,
) -> Result<Arc<TypeckResults>, ConstError> {
    let cached = ctxt
        .consts
        .bodies
        .lock()
        .ok()
        .and_then(|map| map.get(&def).cloned());
    let results = if let Some(results) = cached {
        results
    } else {
        let results = crate::check::typeck_results(ctxt, def).map(Arc::new);
        if let Ok(mut map) = ctxt.consts.bodies.lock() {
            map.insert(def, results.clone());
        }
        results
    };
    // Its errors are reported where it is checked.
    results.ok_or_else(|| error(codes::E0729, ctxt.pkg().def(def).span, ""))
}

/// The item of the impl that applies at `substs`, for an item of a trait; else `item`.
fn impl_item(ctxt: &GlobalCtxt<'_>, item: DefId, substs: &Substs) -> DefId {
    let pkg = ctxt.pkg();
    let Some(trait_) = (pkg.def(item).parent).filter(|&at| pkg.def(at).kind == DefKind::Trait)
    else {
        return item;
    };
    let own = ctxt.generics_of(trait_).params.len();
    let tys: Vec<Ty> = substs.tys().collect();
    let Some(&self_ty) = tys.get(own) else {
        return item;
    };
    let reference = TraitRef {
        trait_,
        self_ty,
        substs: Substs::new(tys.iter().take(own).map(|&ty| GenericArg::Ty(ty)).collect()),
    };
    let infcx = InferCtxt::new(ctxt.tcx());
    let closures = rustc_hash::FxHashMap::default();
    let found = match Solver::new(ctxt, &infcx, &closures).select(&reference, &[]) {
        Ok(ImplSource::Impl(imp, _)) => pkg.children(imp).iter().copied().find(|&child| {
            let (data, wanted) = (pkg.def(child), pkg.def(item));
            data.kind == wanted.kind && data.name == wanted.name
        }),
        _ => None,
    };
    found.unwrap_or(item)
}

/// The fn that typeck chose for the path `key`, in a body run at `at`; the resolver took it
/// for `def`.
pub(crate) fn named_fn(
    ctxt: &GlobalCtxt<'_>,
    results: &TypeckResults,
    key: HirId,
    def: DefId,
    at: &Substs,
) -> DefId {
    let ty = (results.reified_from.get(&key).copied()).or_else(|| results.expr(key));
    match ty.map(|ty| ctxt.tcx().kind(at.subst(ctxt.tcx(), ty))) {
        Some(TyKind::FnDef(chosen, substs)) => impl_item(ctxt, chosen, &substs),
        _ => def,
    }
}

/// A local, or a field or element inside one, by index path.
#[derive(Debug, Clone)]
struct Place {
    frame: usize,
    local: LocalId,
    path: Vec<usize>,
}

/// A value in flight: a constant, or a `&mut` to a place (`&` is the value
/// itself).
#[derive(Debug, Clone)]
enum Val {
    C(ConstValue),
    Ref(Place),
}

/// Why evaluation left an expression early.
enum Stop {
    Err(ConstError),
    Return(Val),
    Break(Option<Symbol>, Val),
    Continue(Option<Symbol>),
}

impl From<ConstError> for Stop {
    fn from(error: ConstError) -> Stop {
        Stop::Err(error)
    }
}

type Eval<T> = Result<T, Stop>;

struct Frame<'pkg> {
    def: DefId,
    results: Arc<TypeckResults>,
    substs: Substs,
    body: &'pkg Body,
    locals: Vec<Option<Val>>,
}

struct Interp<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    frames: Vec<Frame<'pkg>>,
    steps: u64,
    /// The function an error arose in.
    origin: Option<DefId>,
}

fn unit() -> ConstValue {
    ConstValue::Adt(0, Vec::new())
}

fn unsupported(span: Span) -> ConstError {
    error(
        codes::E0729,
        span,
        "a `const fn` or constant cannot evaluate this expression",
    )
}

fn fail<T>(span: Span, message: impl Into<String>) -> Eval<T> {
    Err(Stop::Err(error(codes::E0729, span, message)))
}

/// The bits of an integer of `width` bits.
fn mask(width: u32) -> u128 {
    if width >= 128 {
        u128::MAX
    } else {
        (1u128 << width) - 1
    }
}

impl<'pkg> Interp<'_, 'pkg> {
    fn frame(&self) -> &Frame<'pkg> {
        self.frames.last().expect("a frame")
    }

    fn step(&mut self, span: Span) -> Eval<()> {
        self.steps += 1;
        if self.steps > STEP_LIMIT {
            return fail(
                span,
                format!("this constant takes more than {STEP_LIMIT} steps to evaluate"),
            );
        }
        Ok(())
    }

    /// The type of `expr` in the current frame, at the frame's arguments.
    fn ty(&self, expr: &HirExpr) -> Ty {
        let frame = self.frame();
        let tcx = self.ctxt.tcx();
        frame
            .results
            .expr(HirId::new(frame.def, expr.id))
            .map_or_else(|| tcx.error(), |ty| frame.substs.subst(tcx, ty))
    }

    fn pat_ty(&self, pat: &HirPat) -> Ty {
        let frame = self.frame();
        let tcx = self.ctxt.tcx();
        frame
            .results
            .pat_ty
            .get(&HirId::new(frame.def, pat.id))
            .map_or_else(|| tcx.error(), |&ty| frame.substs.subst(tcx, ty))
    }

    /// Whether the non-generic closure `expr` is coerced to a `fn`.
    fn reified(&self, expr: &HirExpr) -> bool {
        let frame = self.frame();
        frame.substs.is_empty()
            && frame
                .results
                .reified_from
                .contains_key(&HirId::new(frame.def, expr.id))
    }

    /// Whether the closure `def` depends on a generic parameter: a [`ConstValue::Fn`] has no
    /// arguments for one.
    fn uses_params(&self, def: DefId) -> bool {
        struct Search<'c, 'pkg> {
            ctxt: &'c GlobalCtxt<'pkg>,
            results: &'c TypeckResults,
            owner: DefId,
            found: bool,
        }
        impl Search<'_, '_> {
            fn ty(&self, ty: Ty) -> bool {
                let tcx = self.ctxt.tcx();
                let any = |tys: &[Ty]| tys.iter().any(|&ty| self.ty(ty));
                if !ty.has_params(tcx) {
                    return false;
                }
                match tcx.kind(ty) {
                    TyKind::Adt(_, args)
                    | TyKind::FnDef(_, args)
                    | TyKind::Closure(_, args)
                    | TyKind::Opaque(_, _, args)
                    | TyKind::Projection { substs: args, .. } => self.substs(&args),
                    TyKind::Tuple(items) => any(&items),
                    TyKind::Array(inner, len) => self.ty(inner) || self.ty(len),
                    TyKind::Slice(inner) | TyKind::Ptr(_, inner) | TyKind::Ref(_, _, inner) => {
                        self.ty(inner)
                    }
                    TyKind::FnPtr(inputs, output) => any(&inputs) || self.ty(output),
                    // Its own `Self` is a parameter too, but not one from outside.
                    TyKind::Dyn(refs, bindings, _) => {
                        refs.iter().any(|one| self.substs(&one.substs))
                            || bindings.iter().any(|&(_, ty)| self.ty(ty))
                    }
                    _ => true,
                }
            }
            fn signature(&self, def: DefId) -> bool {
                (self.results.closure_sigs.get(&def)).is_some_and(|(params, output)| {
                    params.iter().any(|&ty| self.ty(ty)) || self.ty(*output)
                })
            }
            fn substs(&self, substs: &Substs) -> bool {
                substs.0.iter().any(|arg| match arg {
                    GenericArg::Ty(ty) => self.ty(*ty),
                    GenericArg::Region(_) => false,
                })
            }
        }
        impl<'hir, 'pkg: 'hir> shiba_hir::visit::Visitor<'hir> for Search<'_, 'pkg> {
            fn package(&self) -> Option<&'hir Package> {
                Some(self.ctxt.pkg())
            }

            fn walk_expr(&mut self, expr: &'hir HirExpr) {
                let key = HirId::new(self.owner, expr.id);
                let results = self.results;
                self.found |= (results.expr_ty.get(&key)).is_some_and(|&ty| self.ty(ty))
                    || (results.reified_from.get(&key)).is_some_and(|&ty| self.ty(ty))
                    || (results.method_resolutions.get(&key))
                        .is_some_and(|method| self.substs(&method.substs))
                    || (results.trait_consts.get(&key))
                        .is_some_and(|(_, substs)| self.substs(substs));
                if let ExprKind::Res(Res::Def(def), _) = &expr.kind {
                    self.found |= self.ctxt.pkg().def(*def).kind == DefKind::ConstParam;
                }
                if let ExprKind::Closure(_, _, _, def) = &expr.kind {
                    self.found |= self.signature(*def);
                }
                if !self.found {
                    shiba_hir::visit::walk::expr(self, expr);
                }
            }

            fn walk_pat(&mut self, pat: &'hir HirPat) {
                let key = HirId::new(self.owner, pat.id);
                self.found |= (self.results.pat_ty.get(&key)).is_some_and(|&ty| self.ty(ty));
                if !self.found {
                    shiba_hir::visit::walk::pat(self, pat);
                }
            }
        }
        let frame = self.frame();
        let mut search = Search {
            ctxt: self.ctxt,
            results: &frame.results,
            owner: frame.def,
            found: false,
        };
        let body: &Body = self.ctxt.pkg().body(def);
        shiba_hir::visit::Visitor::walk_body(&mut search, body);
        search.found || search.signature(def)
    }

    fn overloaded(&self, expr: &HirExpr) -> bool {
        let frame = self.frame();
        frame
            .results
            .method_resolutions
            .contains_key(&HirId::new(frame.def, expr.id))
    }

    /// `substs` with the current frame's arguments put in.
    fn subst_substs(&self, substs: &Substs) -> Substs {
        let tcx = self.ctxt.tcx();
        let frame = self.frame();
        Substs::new(
            substs
                .0
                .iter()
                .map(|arg| match arg {
                    GenericArg::Ty(ty) => GenericArg::Ty(frame.substs.subst(tcx, *ty)),
                    GenericArg::Region(region) => GenericArg::Region(*region),
                })
                .collect(),
        )
    }

    /// Whether `ty` is an integer, and if so its signedness and width.
    fn int(&self, ty: Ty) -> Option<(bool, u32)> {
        let kind = self.ctxt.tcx().kind(ty);
        let signed = matches!(kind, TyKind::Int(_));
        let (min, max) = crate::check::int_bounds(kind, self.ctxt.pointer_size())?;
        let width = if min < 0 {
            max.count_ones() + 1
        } else {
            max.count_ones()
        };
        Some((signed, width))
    }

    // ---- places -----------------------------------------------------------

    fn local_val(&self, frame: usize, local: LocalId, span: Span) -> Eval<&Val> {
        match self.frames[frame].locals.get(local.index()) {
            Some(Some(value)) => Ok(value),
            _ => Err(Stop::Err(unsupported(span))),
        }
    }

    fn self_local(&self, span: Span) -> Eval<LocalId> {
        self.frame()
            .body
            .local_named(Symbol::intern("self"))
            .ok_or_else(|| Stop::Err(unsupported(span)))
    }

    /// The place `expr` names, following `&mut`s it projects through; `None`
    /// for a temporary.
    fn place(&mut self, expr: &HirExpr) -> Eval<Option<Place>> {
        let frame = self.frames.len() - 1;
        match &expr.kind {
            ExprKind::Res(Res::Local(local), _) => Ok(Some(Place {
                frame,
                local: *local,
                path: Vec::new(),
            })),
            ExprKind::Res(Res::SelfValue, _) => Ok(Some(Place {
                frame,
                local: self.self_local(expr.span)?,
                path: Vec::new(),
            })),
            ExprKind::Field(base, name) => {
                let Some(place) = self.place(base)? else {
                    return Ok(None);
                };
                let place = self.follow(place, base.span)?;
                let index = self.field_index(self.ty(base), name.name, expr.span)?;
                Ok(Some(push(place, index)))
            }
            ExprKind::TupleField(base, index) => {
                let Some(place) = self.place(base)? else {
                    return Ok(None);
                };
                let place = self.follow(place, base.span)?;
                Ok(Some(push(place, *index as usize)))
            }
            ExprKind::Index(base, index) if !self.overloaded(expr) => {
                let Some(place) = self.place(base)? else {
                    return Ok(None);
                };
                let index = self.expr(index)?;
                let index = self.usize(index, expr.span)?;
                let place = self.follow(place, base.span)?;
                let len = match self.read(&place, base.span)? {
                    ConstValue::Array(items) | ConstValue::Slice(items) => items.len(),
                    ConstValue::Bytes(bytes) => bytes.len(),
                    _ => return Err(Stop::Err(unsupported(expr.span))),
                };
                if index >= len {
                    return fail(
                        expr.span,
                        format!("this constant indexes past the end: the index is {index} but the length is {len}"),
                    );
                }
                Ok(Some(push(place, index)))
            }
            ExprKind::Deref(inner) => {
                let Some(place) = self.place(inner)? else {
                    return Ok(None);
                };
                Ok(Some(self.follow(place, inner.span)?))
            }
            _ => Ok(None),
        }
    }

    /// `place`, or what it refers to when it holds a `&mut`.
    fn follow(&self, place: Place, span: Span) -> Eval<Place> {
        if place.path.is_empty() {
            if let Val::Ref(target) = self.local_val(place.frame, place.local, span)? {
                return Ok(target.clone());
            }
        }
        Ok(place)
    }

    fn read(&self, place: &Place, span: Span) -> Eval<ConstValue> {
        let mut value = match self.local_val(place.frame, place.local, span)? {
            Val::C(value) => value,
            Val::Ref(target) => {
                let target = target.clone();
                if place.path.is_empty() {
                    return self.read(&target, span);
                }
                return Err(Stop::Err(unsupported(span)));
            }
        };
        for &index in &place.path {
            value = match value {
                ConstValue::Adt(_, items) | ConstValue::Array(items) | ConstValue::Slice(items) => {
                    match items.get(index) {
                        Some(item) => item,
                        None => return Err(Stop::Err(unsupported(span))),
                    }
                }
                ConstValue::Bytes(bytes) => {
                    return match bytes.get(index) {
                        Some(&byte) => Ok(ConstValue::Int(u128::from(byte))),
                        None => Err(Stop::Err(unsupported(span))),
                    };
                }
                _ => return Err(Stop::Err(unsupported(span))),
            };
        }
        Ok(value.clone())
    }

    fn write(&mut self, place: &Place, new: Val, span: Span) -> Eval<()> {
        let new = match new {
            Val::Ref(target) if place.path.is_empty() => Val::Ref(target),
            other => Val::C(self.value(other)?),
        };
        let Some(Some(slot)) = self.frames[place.frame].locals.get_mut(place.local.index()) else {
            // A `let` binds through `bind`; a write needs a bound local.
            return Err(Stop::Err(unsupported(span)));
        };
        if place.path.is_empty() {
            *slot = new;
            return Ok(());
        }
        let Val::C(value) = slot else {
            return Err(Stop::Err(unsupported(span)));
        };
        let mut value: &mut ConstValue = value;
        for &index in &place.path {
            if let ConstValue::Bytes(bytes) = &*value {
                let items = bytes
                    .iter()
                    .map(|&byte| ConstValue::Int(u128::from(byte)))
                    .collect();
                *value = ConstValue::Array(items);
            }
            value = match value {
                ConstValue::Adt(_, items) | ConstValue::Array(items) | ConstValue::Slice(items) => {
                    match items.get_mut(index) {
                        Some(item) => item,
                        None => return Err(Stop::Err(unsupported(span))),
                    }
                }
                _ => return Err(Stop::Err(unsupported(span))),
            };
        }
        let Val::C(new) = new else {
            return Err(Stop::Err(unsupported(span)));
        };
        *value = new;
        Ok(())
    }

    /// The constant `value` is or refers to.
    fn value(&self, value: Val) -> Eval<ConstValue> {
        match value {
            Val::C(value) => Ok(value),
            Val::Ref(place) => self.read(&place, Span::DUMMY),
        }
    }

    // ---- expressions --------------------------------------------------------

    fn expr(&mut self, expr: &HirExpr) -> Eval<Val> {
        self.step(expr.span)?;
        let span = expr.span;
        match &expr.kind {
            ExprKind::Lit(lit) => Ok(Val::C(self.lit(lit, self.ty(expr), span)?)),
            ExprKind::Res(Res::Local(local), _) => {
                let frame = self.frames.len() - 1;
                Ok(self.local_val(frame, *local, span)?.clone())
            }
            ExprKind::Res(Res::SelfValue, _) => {
                let local = self.self_local(span)?;
                let frame = self.frames.len() - 1;
                Ok(self.local_val(frame, local, span)?.clone())
            }
            ExprKind::Res(Res::Def(def), Some(args)) if picked(args) => {
                let def = self.picked_const(expr).unwrap_or(*def);
                self.named(def, expr)
            }
            ExprKind::Res(Res::Def(def), _) => self.named(*def, expr),
            ExprKind::Res(..) => Err(Stop::Err(unsupported(span))),
            ExprKind::Unary(op, inner) => {
                if self.overloaded(expr) {
                    return fail(span, "a `const fn` cannot use an overloaded operator");
                }
                let ty = self.ty(inner);
                if let (UnOp::Neg, ExprKind::Lit(Lit::Int { value, .. })) = (op, &inner.kind) {
                    let Some((_, width)) = self.int(ty) else {
                        return Err(Stop::Err(unsupported(span)));
                    };
                    return Ok(Val::C(ConstValue::Int(
                        (*value as i128).wrapping_neg() as u128 & mask(width),
                    )));
                }
                let value = self.expr(inner)?;
                let value = self.value(value)?;
                self.unary(*op, value, ty, span).map(Val::C)
            }
            ExprKind::Binary(op, lhs, rhs) => {
                if self.overloaded(expr) {
                    return fail(span, "a `const fn` cannot use an overloaded operator");
                }
                let a = self.expr(lhs)?;
                let a = self.value(a)?;
                match (op, &a) {
                    (BinOp::And, ConstValue::Bool(false)) => {
                        return Ok(Val::C(ConstValue::Bool(false)))
                    }
                    (BinOp::Or, ConstValue::Bool(true)) => {
                        return Ok(Val::C(ConstValue::Bool(true)))
                    }
                    _ => {}
                }
                let b = self.expr(rhs)?;
                let b = self.value(b)?;
                self.operate(*op, a, b, [self.ty(lhs), self.ty(rhs)], span)
                    .map(Val::C)
            }
            ExprKind::Assign(op, lhs, rhs) => {
                if self.overloaded(expr) {
                    return fail(span, "a `const fn` cannot use an overloaded operator");
                }
                let value = self.expr(rhs)?;
                let Some(place) = self.place(lhs)? else {
                    return fail(
                        span,
                        "a `const fn` assigns only to a local or a place in one",
                    );
                };
                let value = if *op == AssignOp::Assign {
                    value
                } else {
                    let old = self.read(&place, lhs.span)?;
                    let op = match op {
                        AssignOp::AddAssign => BinOp::Add,
                        AssignOp::SubAssign => BinOp::Sub,
                        AssignOp::MulAssign => BinOp::Mul,
                        AssignOp::DivAssign => BinOp::Div,
                        AssignOp::RemAssign => BinOp::Rem,
                        AssignOp::BitAndAssign => BinOp::BitAnd,
                        AssignOp::BitOrAssign => BinOp::BitOr,
                        AssignOp::BitXorAssign => BinOp::BitXor,
                        AssignOp::ShlAssign => BinOp::Shl,
                        AssignOp::ShrAssign => BinOp::Shr,
                        AssignOp::Assign => BinOp::Add,
                    };
                    let value = self.value(value)?;
                    Val::C(self.operate(op, old, value, [self.ty(lhs), self.ty(rhs)], span)?)
                };
                self.write(&place, value, span)?;
                Ok(Val::C(unit()))
            }
            ExprKind::Call(callee, args) => self.call_expr(expr, callee, args),
            ExprKind::MethodCall(receiver, _, _, args) => self.method_call(expr, receiver, args),
            ExprKind::Field(..) | ExprKind::TupleField(..) | ExprKind::Index(..) => {
                if let Some(place) = self.place(expr)? {
                    return self.read(&place, span).map(Val::C);
                }
                self.projection(expr)
            }
            ExprKind::Cast(inner, _) => {
                let from = self.ty(inner);
                let value = self.expr(inner)?;
                let value = self.value(value)?;
                self.cast(value, from, self.ty(expr), span).map(Val::C)
            }
            ExprKind::Ref(Mutability::Not, inner) => self.expr(inner),
            ExprKind::Ref(Mutability::Mut, inner) => match self.place(inner)? {
                Some(place) => Ok(Val::Ref(place)),
                None => fail(span, "a `const fn` takes `&mut` only of a local"),
            },
            ExprKind::Deref(inner) => {
                let ty = self.ty(inner);
                if !matches!(self.ctxt.tcx().kind(ty), TyKind::Ref(..)) {
                    return fail(span, "a `const fn` dereferences only a reference");
                }
                let value = self.expr(inner)?;
                self.value(value).map(Val::C)
            }
            ExprKind::Tuple(items) => {
                let mut fields = Vec::with_capacity(items.len());
                for item in items {
                    let item = self.expr(item)?;
                    fields.push(self.value(item)?);
                }
                Ok(Val::C(ConstValue::Adt(0, fields)))
            }
            ExprKind::Array(items) => {
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    let item = self.expr(item)?;
                    values.push(self.value(item)?);
                }
                Ok(Val::C(ConstValue::Array(values)))
            }
            ExprKind::ArrayRepeat(item, _) => {
                let TyKind::Array(_, len) = self.ctxt.tcx().kind(self.ty(expr)) else {
                    return Err(Stop::Err(unsupported(span)));
                };
                let item = self.expr(item)?;
                let item = self.value(item)?;
                let len = (self.ctxt.tcx().const_value(len))
                    .and_then(|len| usize::try_from(len).ok())
                    .ok_or_else(|| Stop::Err(unsupported(span)))?;
                self.steps += len as u64 / 16;
                self.step(span)?;
                let items = crate::consts::elements_of(item, len, span).map_err(Stop::Err)?;
                Ok(Val::C(ConstValue::Array(items)))
            }
            ExprKind::StructLit(res, _, fields, base) => {
                self.struct_lit(expr, *res, fields, base.as_deref())
            }
            ExprKind::Block(block) | ExprKind::Unsafe(block) => self.block(block),
            ExprKind::If(cond, then, otherwise) => {
                if self.condition(cond)? {
                    self.block(then)
                } else if let Some(otherwise) = otherwise {
                    self.expr(otherwise)
                } else {
                    Ok(Val::C(unit()))
                }
            }
            ExprKind::Match(scrutinee, arms) => {
                let value = self.expr(scrutinee)?;
                for arm in arms {
                    let Some(guard) = &arm.guard else {
                        if self.bind(&arm.pat, &value)? {
                            return self.block(&arm.body);
                        }
                        continue;
                    };
                    // A failing guard tries the next alternative.
                    for candidate in arm.pat.or_alternatives() {
                        if !self.bind(&candidate, &value)? {
                            continue;
                        }
                        self.share_bindings(&candidate, &arm.pat);
                        if self.condition(guard)? {
                            return self.block(&arm.body);
                        }
                    }
                }
                fail(span, "no arm of this `match` matches the value")
            }
            ExprKind::Loop(label, body) => loop {
                self.step(span)?;
                if let Err(stop) = self.block(body) {
                    if let Some(value) = self.loop_stop(stop, label.clone())? {
                        return Ok(value);
                    }
                }
            },
            ExprKind::While(label, cond, body) => {
                loop {
                    self.step(span)?;
                    if !self.condition(cond)? {
                        break;
                    }
                    if let Err(stop) = self.block(body) {
                        if self.loop_stop(stop, label.clone())?.is_some() {
                            break;
                        }
                    }
                }
                Ok(Val::C(unit()))
            }
            ExprKind::IfChain(parts, then, otherwise) => {
                if self.cond_parts(parts)? {
                    self.block(then)
                } else if let Some(otherwise) = otherwise {
                    self.expr(otherwise)
                } else {
                    Ok(Val::C(unit()))
                }
            }
            ExprKind::WhileChain(label, parts, body) => {
                loop {
                    self.step(span)?;
                    if !self.cond_parts(parts)? {
                        break;
                    }
                    if let Err(stop) = self.block(body) {
                        if self.loop_stop(stop, label.clone())?.is_some() {
                            break;
                        }
                    }
                }
                Ok(Val::C(unit()))
            }
            ExprKind::For(label, pat, iter, body) => {
                self.for_range(span, label.clone(), pat, iter, body)
            }
            ExprKind::Return(value) => {
                let value = match value {
                    Some(value) => self.expr(value)?,
                    None => Val::C(unit()),
                };
                Err(Stop::Return(value))
            }
            ExprKind::Break(label, value) => {
                let value = match value {
                    Some(value) => self.expr(value)?,
                    None => Val::C(unit()),
                };
                Err(Stop::Break(label.as_ref().map(|label| label.name), value))
            }
            ExprKind::Continue(label) => {
                Err(Stop::Continue(label.as_ref().map(|label| label.name)))
            }
            // A closure coerced to a `fn` pointer captures nothing: it
            // is a function item (`LazyLock::new(|| ..)` in a `static`).
            ExprKind::Closure(_, _, _, def) if self.reified(expr) => {
                if self.uses_params(*def) {
                    return fail(
                        span,
                        "a closure in a constant cannot use the type or const parameters around it",
                    );
                }
                Ok(Val::C(ConstValue::Fn(*def)))
            }
            ExprKind::Closure(..) => fail(span, "a `const fn` cannot make a closure"),
            ExprKind::Try(_) => fail(span, "a `const fn` cannot use `?`"),
            ExprKind::Range(..) => fail(span, "a `const fn` uses a range only in `for`"),
        }
    }

    /// What a loop does with `stop`: `Some` value to leave with, `None` to go
    /// on, or the stop passed out.
    fn loop_stop(&mut self, stop: Stop, label: Option<shiba_ast::Label>) -> Eval<Option<Val>> {
        let mine = |target: Option<Symbol>| {
            target.is_none() || target == label.as_ref().map(|label| label.name)
        };
        match stop {
            Stop::Break(target, value) if mine(target) => Ok(Some(value)),
            Stop::Continue(target) if mine(target) => Ok(None),
            other => Err(other),
        }
    }

    /// Whether every part of a let-chain head holds, binding as it goes.
    fn cond_parts(&mut self, parts: &[CondPart]) -> Eval<bool> {
        for part in parts {
            let holds = match part {
                CondPart::Expr(value) => self.condition(value)?,
                CondPart::Let(pat, value) => {
                    let value = self.expr(value)?;
                    self.bind(pat, &value)?
                }
            };
            if !holds {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn condition(&mut self, cond: &HirExpr) -> Eval<bool> {
        let value = self.expr(cond)?;
        match self.value(value)? {
            ConstValue::Bool(value) => Ok(value),
            _ => Err(Stop::Err(unsupported(cond.span))),
        }
    }

    fn block(&mut self, block: &HirBlock) -> Eval<Val> {
        for stmt in &block.stmts {
            match &stmt.kind {
                StmtKind::Let(pat, _, init) => {
                    // A deferred-initialization `let` has no value to
                    // bind, which a constant cannot express.
                    let Some(init) = init else {
                        return fail(stmt.span, "a constant cannot defer initialization");
                    };
                    let value = self.expr(init)?;
                    if !self.bind(pat, &value)? {
                        return fail(stmt.span, "this `let` pattern does not match");
                    }
                }
                StmtKind::Expr(expr) => {
                    self.expr(expr)?;
                }
                StmtKind::Item(_) => {}
            }
        }
        match &block.tail {
            Some(tail) => {
                let value = self.expr(tail)?;
                let frame = self.frame();
                if frame
                    .results
                    .discarded_tails
                    .contains(&HirId::new(frame.def, tail.id))
                {
                    return Ok(Val::C(unit()));
                }
                Ok(value)
            }
            None => Ok(Val::C(unit())),
        }
    }

    fn for_range(
        &mut self,
        span: Span,
        label: Option<shiba_ast::Label>,
        pat: &HirPat,
        iter: &HirExpr,
        body: &HirBlock,
    ) -> Eval<Val> {
        let ExprKind::Range(Some(start), Some(end), inclusive) = &iter.kind else {
            return fail(
                iter.span,
                "`for` in a `const fn` runs only over `a..b` or `a..=b`",
            );
        };
        let ty = self.ty(start);
        let Some((signed, width)) = self.int(ty) else {
            return Err(Stop::Err(unsupported(iter.span)));
        };
        let wide = |bits: u128| -> i128 {
            if signed {
                sext(bits, width)
            } else {
                bits as i128
            }
        };
        let (ConstValue::Int(lo), ConstValue::Int(hi)) = (
            {
                let value = self.expr(start)?;
                self.value(value)?
            },
            {
                let value = self.expr(end)?;
                self.value(value)?
            },
        ) else {
            return Err(Stop::Err(unsupported(iter.span)));
        };
        if !signed && width == 128 && (lo > i128::MAX as u128 || hi > i128::MAX as u128) {
            return Err(Stop::Err(unsupported(iter.span)));
        }
        let (lo, hi) = (wide(lo), wide(hi));
        let mut at = lo;
        loop {
            self.step(span)?;
            if at > hi || (at == hi && !inclusive) {
                break;
            }
            let item = Val::C(ConstValue::Int(at as u128 & mask(width)));
            if !self.bind(pat, &item)? {
                return Err(Stop::Err(unsupported(pat.span)));
            }
            if let Err(stop) = self.block(body) {
                if self.loop_stop(stop, label.clone())?.is_some() {
                    break;
                }
            }
            if at == hi {
                break;
            }
            at += 1;
        }
        Ok(Val::C(unit()))
    }

    /// The const of the impl that applies where typeck read `H::S`
    /// through a trait; mono's selection.
    fn picked_const(&self, expr: &HirExpr) -> Option<DefId> {
        let frame = self.frame();
        let (item, substs) = (frame.results.trait_consts).get(&HirId::new(frame.def, expr.id))?;
        Some(impl_item(self.ctxt, *item, &self.subst_substs(substs)))
    }

    /// A named constant, function, unit struct or unit variant.
    fn named(&mut self, def: DefId, expr: &HirExpr) -> Eval<Val> {
        let data = self.ctxt.pkg().def(def);
        match data.kind {
            DefKind::Const | DefKind::AssocConst => crate::consts::eval_const(self.ctxt, def)
                .and_then(|value| crate::consts::expand(value, expr.span))
                .map(Val::C)
                .map_err(|mut error| {
                    error.span = expr.span;
                    Stop::Err(error)
                }),
            // A const parameter of the `const fn` being run.
            DefKind::ConstParam => {
                let tcx = self.ctxt.tcx();
                let value = (self.ctxt.param_owner(def))
                    .and_then(|(_, index)| self.frame().substs.ty(index as usize))
                    .and_then(|ty| tcx.const_value(ty));
                let Some(value) = value else {
                    return Err(Stop::Err(unsupported(expr.span)));
                };
                let ty = crate::lower::const_param_ty(self.ctxt, def);
                Ok(Val::C(match tcx.kind(ty) {
                    TyKind::Bool => ConstValue::Bool(value != 0),
                    TyKind::Char => match u32::try_from(value).ok().and_then(char::from_u32) {
                        Some(value) => ConstValue::Char(value),
                        None => return Err(Stop::Err(unsupported(expr.span))),
                    },
                    _ => match self.int(ty) {
                        // Stored as the sign-extended low 64 bits.
                        Some((true, width)) => {
                            ConstValue::Int(i128::from(value as i64) as u128 & mask(width))
                        }
                        Some((false, _)) => ConstValue::Int(u128::from(value)),
                        None => return Err(Stop::Err(unsupported(expr.span))),
                    },
                }))
            }
            DefKind::Static | DefKind::ExternStatic => fail(
                expr.span,
                format!("a `const fn` cannot read the static `{}`", data.name),
            ),
            DefKind::Variant | DefKind::Struct => {
                let (_, index) = self.variant(def, expr.span)?;
                Ok(Val::C(ConstValue::Adt(index as u32, Vec::new())))
            }
            DefKind::Fn | DefKind::AssocFn => {
                let frame = self.frame();
                let key = HirId::new(frame.def, expr.id);
                let def = named_fn(self.ctxt, &frame.results, key, def, &frame.substs);
                let generics = self.ctxt.generics_of(def);
                if generics.offset != 0 || !generics.params.is_empty() {
                    return fail(
                        expr.span,
                        "a constant `fn` pointer names a function that is not generic",
                    );
                }
                Ok(Val::C(ConstValue::Fn(def)))
            }
            _ => Err(Stop::Err(unsupported(expr.span))),
        }
    }

    /// The struct or enum a constructor builds, and the variant's index.
    fn variant(&self, ctor: DefId, span: Span) -> Eval<(DefId, usize)> {
        let pkg = self.ctxt.pkg();
        let data = pkg.def(ctor);
        let adt = match data.kind {
            DefKind::Variant => data.parent,
            DefKind::Struct => Some(ctor),
            _ => None,
        };
        let found = adt.and_then(|adt| {
            let def = self.ctxt.adt_def(adt)?;
            let index = if adt == ctor {
                0
            } else {
                def.variants.iter().position(|v| v.def_id == ctor)?
            };
            Some((adt, index))
        });
        found.ok_or_else(|| Stop::Err(unsupported(span)))
    }

    /// The index of the field `name` of the struct `ty` (through references).
    fn field_index(&self, ty: Ty, name: Symbol, span: Span) -> Eval<usize> {
        let tcx = self.ctxt.tcx();
        let mut ty = ty;
        while let TyKind::Ref(_, _, inner) = tcx.kind(ty) {
            ty = inner;
        }
        let TyKind::Adt(adt, _) = tcx.kind(ty) else {
            return Err(Stop::Err(unsupported(span)));
        };
        self.ctxt
            .adt_def(adt)
            .and_then(|def| def.as_struct())
            .and_then(|variant| variant.fields.iter().position(|field| field.name == name))
            .ok_or_else(|| Stop::Err(unsupported(span)))
    }

    /// A field, tuple element or element of a temporary.
    fn projection(&mut self, expr: &HirExpr) -> Eval<Val> {
        let span = expr.span;
        let (base, index) = match &expr.kind {
            ExprKind::Field(base, name) => {
                let index = self.field_index(self.ty(base), name.name, span)?;
                (base, index)
            }
            ExprKind::TupleField(base, index) => (base, *index as usize),
            ExprKind::Index(base, index) => {
                if self.overloaded(expr) {
                    return fail(span, "a `const fn` indexes only an array or slice");
                }
                let index = self.expr(index)?;
                (base, self.usize(index, span)?)
            }
            _ => return Err(Stop::Err(unsupported(span))),
        };
        let value = self.expr(base)?;
        let value = self.value(value)?;
        let item = match value {
            ConstValue::Adt(_, items) | ConstValue::Array(items) | ConstValue::Slice(items) => {
                let len = items.len();
                match items.into_iter().nth(index) {
                    Some(item) => item,
                    None => {
                        return fail(
                            span,
                            format!("this constant indexes past the end: the index is {index} but the length is {len}"),
                        )
                    }
                }
            }
            ConstValue::Bytes(bytes) => match bytes.get(index) {
                Some(&byte) => ConstValue::Int(u128::from(byte)),
                None => {
                    return fail(
                        span,
                        format!("this constant indexes past the end: the index is {index} but the length is {}", bytes.len()),
                    )
                }
            },
            _ => return Err(Stop::Err(unsupported(span))),
        };
        Ok(Val::C(item))
    }

    fn usize(&self, value: Val, span: Span) -> Eval<usize> {
        match self.value(value)? {
            ConstValue::Int(bits) => {
                usize::try_from(bits).map_err(|_| Stop::Err(unsupported(span)))
            }
            _ => Err(Stop::Err(unsupported(span))),
        }
    }

    fn struct_lit(
        &mut self,
        expr: &HirExpr,
        res: Res,
        given: &[(shiba_ast::Ident, HirExpr)],
        base: Option<&HirExpr>,
    ) -> Eval<Val> {
        let span = expr.span;
        let Res::Def(ctor) = res else {
            return Err(Stop::Err(unsupported(span)));
        };
        let (adt, index) = self.variant(ctor, span)?;
        let names: Vec<Symbol> = match self
            .ctxt
            .adt_def(adt)
            .and_then(|def| def.variants.get(index))
        {
            Some(variant) => variant.fields.iter().map(|field| field.name).collect(),
            None => return Err(Stop::Err(unsupported(span))),
        };
        let mut fields: Vec<Option<ConstValue>> = vec![None; names.len()];
        for (name, value) in given {
            let Some(at) = names.iter().position(|field| *field == name.name) else {
                return Err(Stop::Err(unsupported(span)));
            };
            let value = self.expr(value)?;
            fields[at] = Some(self.value(value)?);
        }
        if let Some(base) = base {
            let value = self.expr(base)?;
            let ConstValue::Adt(_, rest) = self.value(value)? else {
                return Err(Stop::Err(unsupported(base.span)));
            };
            for (slot, value) in fields.iter_mut().zip(rest) {
                if slot.is_none() {
                    *slot = Some(value);
                }
            }
        }
        let fields: Option<Vec<ConstValue>> = fields.into_iter().collect();
        match fields {
            Some(fields) => Ok(Val::C(ConstValue::Adt(index as u32, fields))),
            None => Err(Stop::Err(unsupported(span))),
        }
    }

    // ---- calls --------------------------------------------------------------

    fn call_expr(&mut self, expr: &HirExpr, callee: &HirExpr, args: &[HirExpr]) -> Eval<Val> {
        let span = expr.span;
        if let ExprKind::Res(Res::Def(def), _) = &callee.kind {
            if matches!(
                self.ctxt.pkg().def(*def).kind,
                DefKind::Variant | DefKind::Struct
            ) {
                let (_, index) = self.variant(*def, span)?;
                let mut fields = Vec::with_capacity(args.len());
                for arg in args {
                    let arg = self.expr(arg)?;
                    fields.push(self.value(arg)?);
                }
                return Ok(Val::C(ConstValue::Adt(index as u32, fields)));
            }
        }
        // `ty` put the frame's arguments in; a second time would put `&&A` for `&A`.
        let TyKind::FnDef(def, substs) = self.ctxt.tcx().kind(self.ty(callee)) else {
            return fail(span, "a constant cannot call a `fn` pointer or a closure");
        };
        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            values.push(self.expr(arg)?);
        }
        self.call(def, substs, values, span)
    }

    fn method_call(&mut self, expr: &HirExpr, receiver: &HirExpr, args: &[HirExpr]) -> Eval<Val> {
        let span = expr.span;
        let resolution = {
            let frame = self.frame();
            frame
                .results
                .method_resolutions
                .get(&HirId::new(frame.def, expr.id))
                .cloned()
        };
        let Some(resolution) = resolution else {
            return Err(Stop::Err(unsupported(span)));
        };
        if matches!(resolution.kind, MethodKind::Trait) {
            let name = self.ctxt.pkg().def(resolution.def).name;
            return fail(
                span,
                format!(
                    "a constant cannot call the trait method `{name}`: only inherent `const fn`s"
                ),
            );
        }
        // The length is in the value.
        if sequence_len(self.ctxt, resolution.def) {
            let value = self.expr(receiver)?;
            let len = match self.value(value)? {
                ConstValue::Array(items) | ConstValue::Slice(items) => items.len(),
                ConstValue::Bytes(bytes) => bytes.len(),
                ConstValue::Str(text) => text.as_str().len(),
                _ => return Err(Stop::Err(unsupported(span))),
            };
            return Ok(Val::C(ConstValue::Int(len as u128)));
        }
        if str_as_bytes(self.ctxt, resolution.def) {
            let value = self.expr(receiver)?;
            return match self.value(value)? {
                ConstValue::Str(text) => Ok(Val::C(ConstValue::Bytes(Arc::from(
                    text.as_str().as_bytes(),
                )))),
                bytes @ ConstValue::Bytes(_) => Ok(Val::C(bytes)),
                _ => Err(Stop::Err(unsupported(span))),
            };
        }
        let substs = self.subst_substs(&resolution.substs);
        let tcx = self.ctxt.tcx();
        let by_mut = self
            .ctxt
            .fn_sig(resolution.def)
            .and_then(|sig| sig.inputs.first().copied())
            .is_some_and(|input| matches!(tcx.kind(input), TyKind::Ref(_, Mutability::Mut, _)));
        let receiver_ty = self.ty(receiver);
        let self_value = if by_mut && !matches!(tcx.kind(receiver_ty), TyKind::Ref(..)) {
            match self.place(receiver)? {
                Some(place) => Val::Ref(place),
                None => return fail(span, "a `const fn` takes `&mut` only of a local"),
            }
        } else {
            self.expr(receiver)?
        };
        let mut values = Vec::with_capacity(args.len() + 1);
        values.push(self_value);
        for arg in args {
            values.push(self.expr(arg)?);
        }
        self.call(resolution.def, substs, values, span)
    }

    fn call(&mut self, def: DefId, substs: Substs, args: Vec<Val>, span: Span) -> Eval<Val> {
        let ctxt = self.ctxt;
        let data = ctxt.pkg().def(def);
        let sig = ctxt.fn_sig(def);
        if sig
            .and_then(|sig| sig.abi)
            .is_some_and(|abi| abi.as_str() == "shiba-intrinsic")
        {
            let ty = substs.ty(0).unwrap_or_else(|| ctxt.tcx().error());
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(self.value(arg)?);
            }
            return self
                .intrinsic(data.name.as_str(), ty, &values, span)
                .map(Val::C);
        }
        if is_panic(ctxt, def) {
            let message = match args.last().cloned().map(|arg| self.value(arg)) {
                Some(Ok(ConstValue::Str(text))) => text.as_str().to_string(),
                _ => "explicit panic".to_string(),
            };
            return fail(span, format!("evaluating this constant panics: {message}"));
        }
        if !is_const_fn(ctxt, def) {
            let message = format!(
                "a constant calls only `const fn`s, and `{}` is not one; mark it `const fn` or compute the value at run time",
                data.name
            );
            return Err(Stop::Err(lazy(error(codes::E0729, span, message))));
        }
        if self.frames.len() > DEPTH_LIMIT {
            return fail(
                span,
                format!("this constant nests `const fn` calls deeper than {DEPTH_LIMIT}"),
            );
        }
        let Some(body) = ctxt.pkg().bodies.get(&def) else {
            return Err(Stop::Err(unsupported(span)));
        };
        let results = results_of(ctxt, def)?;
        self.frames.push(Frame {
            def,
            results,
            substs,
            body,
            locals: vec![None; body.locals.len()],
        });
        let result = self.run(body, args, span);
        self.frames.pop();
        match result {
            // An error inside a call is reported at the initializer's call,
            // naming the function it arose in.
            Err(Stop::Err(mut error)) => {
                let origin = *self.origin.get_or_insert(def);
                if self.frames.len() == 1 && !error.message.is_empty() {
                    let name = ctxt.pkg().def(origin).name;
                    error.message = format!("{} (in `{name}`)", error.message);
                    error.span = span;
                }
                Err(Stop::Err(error))
            }
            other => other,
        }
    }

    fn run(&mut self, body: &'pkg Body, args: Vec<Val>, span: Span) -> Eval<Val> {
        if args.len() != body.params.len() {
            return Err(Stop::Err(unsupported(span)));
        }
        for ((_, pat), arg) in body.params.iter().zip(args) {
            if !self.bind(pat, &arg)? {
                return Err(Stop::Err(unsupported(pat.span)));
            }
        }
        match self.expr(&body.value) {
            Ok(value) | Err(Stop::Return(value)) => {
                // A `&mut` into this frame cannot outlive it.
                if let Val::Ref(place) = &value {
                    if place.frame + 1 >= self.frames.len() {
                        return Err(Stop::Err(unsupported(span)));
                    }
                }
                Ok(value)
            }
            Err(Stop::Err(error)) => Err(Stop::Err(error)),
            Err(_) => Err(Stop::Err(unsupported(span))),
        }
    }

    // ---- patterns -----------------------------------------------------------

    /// What `bound` (an alternative of `all`) bound, in the other
    /// alternatives' bindings of each name too, which the arm may read.
    fn share_bindings(&mut self, bound: &HirPat, all: &HirPat) {
        let (mut ids, mut others) = (Vec::new(), Vec::new());
        bound.bindings(&mut ids);
        all.bindings(&mut others);
        let frame = self.frames.last_mut().expect("a frame");
        for id in ids {
            let name = frame.body.local(id).name;
            let held = frame.locals.get(id.index()).cloned().flatten();
            for other in &others {
                if *other != id && frame.body.local(*other).name == name {
                    if let Some(slot) = frame.locals.get_mut(other.index()) {
                        slot.clone_from(&held);
                    }
                }
            }
        }
    }

    /// Whether `value` matches `pat`, binding its locals.
    fn bind(&mut self, pat: &HirPat, value: &Val) -> Eval<bool> {
        let span = pat.span;
        match &pat.kind {
            PatKind::Wild | PatKind::Rest => Ok(true),
            // A `ref mut` would need a place; a shared `ref` is the value.
            PatKind::Bind(ByRef::Yes(Mutability::Mut), ..) => Err(Stop::Err(unsupported(span))),
            PatKind::Bind(_, _, local, sub) => {
                if let Some(sub) = sub {
                    if !self.bind(sub, value)? {
                        return Ok(false);
                    }
                }
                let frame = self.frames.last_mut().expect("a frame");
                match frame.locals.get_mut(local.index()) {
                    Some(slot) => *slot = Some(value.clone()),
                    None => return Err(Stop::Err(unsupported(span))),
                }
                Ok(true)
            }
            PatKind::Ref(_, inner) => self.bind(inner, value),
            PatKind::Lit(lit) => {
                let ty = self.pat_ty(pat);
                // A `String` matched by its text is not evaluated.
                if matches!(self.ctxt.tcx().kind(ty), TyKind::Adt(id, _) if self.ctxt.lang_name(id) == Some("String"))
                {
                    return Err(Stop::Err(unsupported(span)));
                }
                let want = self.pattern_lit(lit, ty, span)?;
                Ok(self.value(value.clone())? == want)
            }
            PatKind::Range(lo, hi, inclusive) => {
                let ty = self.pat_ty(pat);
                let open = |bound: &HirPat| matches!(bound.kind, PatKind::Wild);
                let found = self.value(value.clone())?;
                if !open(lo) {
                    let lo = self.pattern_bound(lo, ty)?;
                    if self.compare(&lo, &found, ty)? == std::cmp::Ordering::Greater {
                        return Ok(false);
                    }
                }
                if open(hi) {
                    return Ok(true);
                }
                let hi = self.pattern_bound(hi, ty)?;
                let order = self.compare(&found, &hi, ty)?;
                Ok(order == std::cmp::Ordering::Less
                    || (*inclusive && order == std::cmp::Ordering::Equal))
            }
            PatKind::Res(res) => {
                let Res::Def(def) = res else {
                    return Err(Stop::Err(unsupported(span)));
                };
                match self.ctxt.pkg().def(*def).kind {
                    DefKind::Variant | DefKind::Struct => {
                        let (_, index) = self.variant(*def, span)?;
                        Ok(
                            matches!(self.value(value.clone())?, ConstValue::Adt(at, _) if at as usize == index),
                        )
                    }
                    DefKind::Const | DefKind::AssocConst => {
                        let want = crate::consts::eval_const(self.ctxt, *def)?;
                        Ok(self.value(value.clone())? == want)
                    }
                    _ => Err(Stop::Err(unsupported(span))),
                }
            }
            PatKind::TupleStruct(res, pats) => {
                let Res::Def(def) = res else {
                    return Err(Stop::Err(unsupported(span)));
                };
                let (_, index) = self.variant(*def, span)?;
                let (at, len) = self.shape(value, span)?;
                if at as usize != index {
                    return Ok(false);
                }
                self.bind_list(pats, value, len)
            }
            PatKind::Tuple(pats) | PatKind::Slice(pats) => {
                let (_, len) = self.shape(value, span)?;
                if matches!(pat.kind, PatKind::Slice(_))
                    && !pats.iter().any(|p| matches!(p.kind, PatKind::Rest))
                    && pats.len() != len
                {
                    return Ok(false);
                }
                if pats
                    .iter()
                    .filter(|p| !matches!(p.kind, PatKind::Rest))
                    .count()
                    > len
                {
                    return Ok(false);
                }
                self.bind_list(pats, value, len)
            }
            PatKind::Struct(res, fields, _) => {
                let Res::Def(def) = res else {
                    return Err(Stop::Err(unsupported(span)));
                };
                let (adt, index) = self.variant(*def, span)?;
                let (at, _) = self.shape(value, span)?;
                if at as usize != index {
                    return Ok(false);
                }
                let names: Vec<Symbol> = match self
                    .ctxt
                    .adt_def(adt)
                    .and_then(|def| def.variants.get(index))
                {
                    Some(variant) => variant.fields.iter().map(|field| field.name).collect(),
                    None => return Err(Stop::Err(unsupported(span))),
                };
                for (name, sub) in fields {
                    let Some(field) = names.iter().position(|n| *n == name.name) else {
                        return Err(Stop::Err(unsupported(span)));
                    };
                    let item = self.item(value, field, span)?;
                    if !self.bind(sub, &item)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            PatKind::Or(pats) => {
                for alternative in pats {
                    if self.bind(alternative, value)? {
                        self.share_bindings(alternative, pat);
                        return Ok(true);
                    }
                }
                Ok(false)
            }
        }
    }

    /// The variant index and item count of an aggregate.
    fn shape(&self, value: &Val, span: Span) -> Eval<(u32, usize)> {
        let found = match value {
            Val::C(value) => value.clone(),
            Val::Ref(place) => self.read(place, span)?,
        };
        match found {
            ConstValue::Adt(at, items) => Ok((at, items.len())),
            ConstValue::Array(items) | ConstValue::Slice(items) => Ok((0, items.len())),
            ConstValue::Bytes(bytes) => Ok((0, bytes.len())),
            _ => Err(Stop::Err(unsupported(span))),
        }
    }

    /// Item `index` of an aggregate, as a place when it is behind a `&mut`.
    fn item(&self, value: &Val, index: usize, span: Span) -> Eval<Val> {
        match value {
            Val::Ref(place) => {
                let place = self.follow(place.clone(), span)?;
                Ok(Val::Ref(push(place, index)))
            }
            Val::C(
                ConstValue::Adt(_, items) | ConstValue::Array(items) | ConstValue::Slice(items),
            ) => items
                .get(index)
                .cloned()
                .map(Val::C)
                .ok_or_else(|| Stop::Err(unsupported(span))),
            Val::C(ConstValue::Bytes(bytes)) => bytes
                .get(index)
                .map(|&byte| Val::C(ConstValue::Int(u128::from(byte))))
                .ok_or_else(|| Stop::Err(unsupported(span))),
            Val::C(_) => Err(Stop::Err(unsupported(span))),
        }
    }

    /// Bind each of `pats` to its item, a `..` standing for the rest.
    fn bind_list(&mut self, pats: &[HirPat], value: &Val, len: usize) -> Eval<bool> {
        let rest = pats.iter().position(|p| matches!(p.kind, PatKind::Rest));
        for sub in pats {
            // `name @ ..` has no constant value here.
            if matches!(&sub.kind, PatKind::Bind(_, _, _, Some(inner)) if matches!(inner.kind, PatKind::Rest))
            {
                return Err(Stop::Err(unsupported(sub.span)));
            }
        }
        for (at, sub) in pats.iter().enumerate() {
            let index = match rest {
                Some(rest) if at > rest => len - (pats.len() - at),
                Some(rest) if at == rest => continue,
                _ => at,
            };
            let item = self.item(value, index, sub.span)?;
            if !self.bind(sub, &item)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn pattern_lit(&self, lit: &Lit, ty: Ty, span: Span) -> Eval<ConstValue> {
        match lit {
            Lit::NegInt { value, .. } => {
                let Some((_, width)) = self.int(ty) else {
                    return Err(Stop::Err(unsupported(span)));
                };
                Ok(ConstValue::Int(
                    (*value as i128).wrapping_neg() as u128 & mask(width),
                ))
            }
            _ => self.lit(lit, ty, span),
        }
    }

    fn pattern_bound(&self, pat: &HirPat, ty: Ty) -> Eval<ConstValue> {
        match &pat.kind {
            PatKind::Lit(lit) => self.pattern_lit(lit, ty, pat.span),
            PatKind::Res(Res::Def(def)) => Ok(crate::consts::eval_const(self.ctxt, *def)?),
            _ => Err(Stop::Err(unsupported(pat.span))),
        }
    }

    // ---- scalars ------------------------------------------------------------

    fn lit(&self, lit: &Lit, ty: Ty, span: Span) -> Eval<ConstValue> {
        let tcx = self.ctxt.tcx();
        Ok(match lit {
            Lit::Int { value, .. } | Lit::NegInt { value, .. } => {
                let Some((_, width)) = self.int(ty) else {
                    return Err(Stop::Err(unsupported(span)));
                };
                let bits = if matches!(lit, Lit::NegInt { .. }) {
                    (*value as i128).wrapping_neg() as u128
                } else {
                    *value
                };
                ConstValue::Int(bits & mask(width))
            }
            Lit::Float { value, .. } => match tcx.kind(ty) {
                TyKind::Float(FloatTy::F32) => ConstValue::Float(f64::from(*value as f32)),
                _ => ConstValue::Float(*value),
            },
            Lit::Bool(value) => ConstValue::Bool(*value),
            Lit::Char(value) => ConstValue::Char(*value),
            Lit::Str(text) | Lit::RawStr(text) if text.len() > LONG_STR => {
                ConstValue::Bytes(Arc::from(text.as_bytes()))
            }
            Lit::Str(text) | Lit::RawStr(text) => ConstValue::Str(Symbol::intern(text)),
            Lit::ByteStr(bytes) => ConstValue::Bytes(bytes.clone()),
        })
    }

    fn overflow(&self, ty: Ty, span: Span) -> Stop {
        Stop::Err(error(
            codes::E0729,
            span,
            crate::consts::overflow_message(ty, self.ctxt.tcx()),
        ))
    }

    /// An integer's value, when it fits an `i128` (all but a `u128` above it).
    fn wide(&self, bits: u128, ty: Ty) -> Option<i128> {
        let (signed, width) = self.int(ty)?;
        if signed {
            Some(sext(bits, width))
        } else {
            i128::try_from(bits).ok()
        }
    }

    /// `value` as `ty`'s bits, or an overflow.
    fn narrow(&self, value: i128, ty: Ty, span: Span) -> Eval<ConstValue> {
        let kind = self.ctxt.tcx().kind(ty);
        let Some((min, max)) = crate::check::int_bounds(kind, self.ctxt.pointer_size()) else {
            return Err(Stop::Err(unsupported(span)));
        };
        if value < min || (value >= 0 && value as u128 > max) {
            return Err(self.overflow(ty, span));
        }
        let (_, width) = self.int(ty).unwrap_or((false, 128));
        Ok(ConstValue::Int(value as u128 & mask(width)))
    }

    fn unary(&self, op: UnOp, value: ConstValue, ty: Ty, span: Span) -> Eval<ConstValue> {
        match (op, value) {
            (UnOp::Not, ConstValue::Bool(value)) => Ok(ConstValue::Bool(!value)),
            (UnOp::Not, ConstValue::Int(bits)) => {
                let (_, width) = self.int(ty).ok_or_else(|| Stop::Err(unsupported(span)))?;
                Ok(ConstValue::Int(!bits & mask(width)))
            }
            (UnOp::Neg, ConstValue::Float(value)) => Ok(ConstValue::Float(-value)),
            (UnOp::Neg, ConstValue::Int(bits)) => match self.wide(bits, ty) {
                Some(value) => match value.checked_neg() {
                    Some(value) => self.narrow(value, ty, span),
                    None => Err(self.overflow(ty, span)),
                },
                None => Err(self.overflow(ty, span)),
            },
            _ => Err(Stop::Err(unsupported(span))),
        }
    }

    fn compare(&self, a: &ConstValue, b: &ConstValue, ty: Ty) -> Eval<std::cmp::Ordering> {
        let order = match (a, b) {
            (ConstValue::Int(a), ConstValue::Int(b)) => match self.int(ty) {
                Some((true, width)) => sext(*a, width).cmp(&sext(*b, width)),
                _ => a.cmp(b),
            },
            (ConstValue::Float(a), ConstValue::Float(b)) => match a.partial_cmp(b) {
                Some(order) => order,
                None => return Err(Stop::Err(unsupported(Span::DUMMY))),
            },
            (ConstValue::Bool(a), ConstValue::Bool(b)) => a.cmp(b),
            (ConstValue::Char(a), ConstValue::Char(b)) => a.cmp(b),
            (ConstValue::Str(a), ConstValue::Str(b)) => a.as_str().cmp(b.as_str()),
            _ => return Err(Stop::Err(unsupported(Span::DUMMY))),
        };
        Ok(order)
    }

    /// `a op b` at the operands' types, which only a shift may have two of.
    fn operate(
        &self,
        op: BinOp,
        a: ConstValue,
        b: ConstValue,
        [ty, count_ty]: [Ty; 2],
        span: Span,
    ) -> Eval<ConstValue> {
        if !matches!(op, BinOp::Shl | BinOp::Shr) {
            return self.binary(op, a, b, ty, span);
        }
        let (ConstValue::Int(a), ConstValue::Int(b)) = (a, b) else {
            return Err(Stop::Err(unsupported(span)));
        };
        let (Some((signed, width)), Some((count_signed, count_width))) =
            (self.int(ty), self.int(count_ty))
        else {
            return Err(Stop::Err(unsupported(span)));
        };
        let count = if count_signed {
            u32::try_from(sext(b, count_width)).ok()
        } else {
            u32::try_from(b).ok()
        };
        crate::consts::shift(op, a, count, signed, width)
            .map(ConstValue::Int)
            .ok_or_else(|| self.overflow(ty, span))
    }

    fn binary(
        &self,
        op: BinOp,
        a: ConstValue,
        b: ConstValue,
        ty: Ty,
        span: Span,
    ) -> Eval<ConstValue> {
        use std::cmp::Ordering;
        match op {
            BinOp::And | BinOp::Or => {
                return match b {
                    ConstValue::Bool(b) => Ok(ConstValue::Bool(b)),
                    _ => Err(Stop::Err(unsupported(span))),
                }
            }
            BinOp::Eq | BinOp::Ne => {
                return Ok(ConstValue::Bool((a == b) == (op == BinOp::Eq)));
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                if let (ConstValue::Float(x), ConstValue::Float(y)) = (&a, &b) {
                    if x.is_nan() || y.is_nan() {
                        return Ok(ConstValue::Bool(false));
                    }
                }
                let order = self
                    .compare(&a, &b, ty)
                    .map_err(|_| Stop::Err(unsupported(span)))?;
                let result = match op {
                    BinOp::Lt => order == Ordering::Less,
                    BinOp::Le => order != Ordering::Greater,
                    BinOp::Gt => order == Ordering::Greater,
                    _ => order != Ordering::Less,
                };
                return Ok(ConstValue::Bool(result));
            }
            _ => {}
        }
        match (a, b) {
            (ConstValue::Float(x), ConstValue::Float(y)) => {
                let value = match op {
                    BinOp::Add => x + y,
                    BinOp::Sub => x - y,
                    BinOp::Mul => x * y,
                    BinOp::Div => x / y,
                    _ => x % y,
                };
                let value = match self.ctxt.tcx().kind(ty) {
                    TyKind::Float(FloatTy::F32) => f64::from(value as f32),
                    _ => value,
                };
                Ok(ConstValue::Float(crate::consts::one_nan(value)))
            }
            (ConstValue::Int(x), ConstValue::Int(y)) => {
                if matches!(op, BinOp::Div | BinOp::Rem) && y == 0 {
                    return fail(span, crate::consts::DIVIDE_BY_ZERO);
                }
                match (self.wide(x, ty), self.wide(y, ty)) {
                    (Some(x), Some(y)) => {
                        let value = match op {
                            BinOp::Add => x.checked_add(y),
                            BinOp::Sub => x.checked_sub(y),
                            BinOp::Mul => x.checked_mul(y),
                            BinOp::Div => x.checked_div(y),
                            BinOp::Rem => x.checked_rem(y),
                            BinOp::BitAnd => Some(x & y),
                            BinOp::BitOr => Some(x | y),
                            BinOp::BitXor => Some(x ^ y),
                            _ => return Err(Stop::Err(unsupported(span))),
                        };
                        match value {
                            Some(value) => self.narrow(value, ty, span),
                            None => Err(self.overflow(ty, span)),
                        }
                    }
                    _ if matches!(self.ctxt.tcx().kind(ty), TyKind::Uint(UintTy::U128)) => {
                        let value = match op {
                            BinOp::Add => x.checked_add(y),
                            BinOp::Sub => x.checked_sub(y),
                            BinOp::Mul => x.checked_mul(y),
                            BinOp::Div => x.checked_div(y),
                            BinOp::Rem => x.checked_rem(y),
                            BinOp::BitAnd => Some(x & y),
                            BinOp::BitOr => Some(x | y),
                            BinOp::BitXor => Some(x ^ y),
                            _ => return Err(Stop::Err(unsupported(span))),
                        };
                        value
                            .map(ConstValue::Int)
                            .ok_or_else(|| self.overflow(ty, span))
                    }
                    _ => Err(Stop::Err(unsupported(span))),
                }
            }
            _ => Err(Stop::Err(unsupported(span))),
        }
    }

    fn cast(&self, value: ConstValue, from: Ty, to: Ty, span: Span) -> Eval<ConstValue> {
        let tcx = self.ctxt.tcx();
        let to_kind = tcx.kind(to);
        // An integer's value, sign-extended into 128 bits.
        let int_bits = |bits: u128| match self.int(from) {
            Some((true, width)) => sext(bits, width) as u128,
            _ => bits,
        };
        match to_kind {
            TyKind::Int(_) | TyKind::Uint(_) => {
                let (signed, width) = self.int(to).ok_or_else(|| Stop::Err(unsupported(span)))?;
                let bits = match value {
                    ConstValue::Int(bits) => int_bits(bits),
                    ConstValue::Bool(value) => u128::from(value),
                    ConstValue::Char(value) => u128::from(u32::from(value)),
                    ConstValue::Adt(variant, _) => {
                        let TyKind::Adt(def, _) = tcx.kind(from) else {
                            return Err(Stop::Err(unsupported(span)));
                        };
                        let adt = self.ctxt.adt_def(def);
                        let adt = adt.ok_or_else(|| Stop::Err(unsupported(span)))?;
                        self.ctxt.discr(adt, variant as usize)? as u128
                    }
                    ConstValue::Float(value) => {
                        let (min, max) =
                            crate::check::int_bounds(to_kind, self.ctxt.pointer_size())
                                .ok_or_else(|| Stop::Err(unsupported(span)))?;
                        if value.is_nan() {
                            0
                        } else if signed {
                            let value = value.trunc();
                            if value <= min as f64 {
                                min as u128
                            } else if value >= max as f64 {
                                max
                            } else {
                                value as i128 as u128
                            }
                        } else if value <= 0.0 {
                            0
                        } else if value >= max as f64 {
                            max
                        } else {
                            value as u128
                        }
                    }
                    _ => return Err(Stop::Err(unsupported(span))),
                };
                Ok(ConstValue::Int(bits & mask(width)))
            }
            TyKind::Float(float) => {
                let value = match value {
                    ConstValue::Int(bits) => match self.int(from) {
                        Some((true, width)) => match float {
                            FloatTy::F32 => f64::from(sext(bits, width) as f32),
                            FloatTy::F64 => sext(bits, width) as f64,
                        },
                        _ => match float {
                            FloatTy::F32 => f64::from(bits as f32),
                            FloatTy::F64 => bits as f64,
                        },
                    },
                    ConstValue::Float(value) => match float {
                        FloatTy::F32 => f64::from(value as f32),
                        FloatTy::F64 => value,
                    },
                    _ => return Err(Stop::Err(unsupported(span))),
                };
                Ok(ConstValue::Float(value))
            }
            TyKind::Char => match value {
                ConstValue::Int(bits) => char::from_u32(bits as u32)
                    .filter(|_| bits <= 0xff)
                    .map(ConstValue::Char)
                    .ok_or_else(|| Stop::Err(unsupported(span))),
                ConstValue::Char(value) => Ok(ConstValue::Char(value)),
                _ => Err(Stop::Err(unsupported(span))),
            },
            TyKind::Bool => match value {
                ConstValue::Bool(value) => Ok(ConstValue::Bool(value)),
                _ => Err(Stop::Err(unsupported(span))),
            },
            TyKind::Ptr(..) => match value {
                ConstValue::Int(bits)
                    if matches!(
                        tcx.kind(from),
                        TyKind::Int(_) | TyKind::Uint(_) | TyKind::Ptr(..)
                    ) =>
                {
                    let width = self.ctxt.pointer_size() as u32 * 8;
                    Ok(ConstValue::Int(int_bits(bits) & mask(width)))
                }
                _ => fail(span, "a constant makes a raw pointer only from an integer"),
            },
            TyKind::FnPtr(..) => match value {
                ConstValue::Fn(def) => Ok(ConstValue::Fn(def)),
                _ => Err(Stop::Err(unsupported(span))),
            },
            _ => Err(Stop::Err(unsupported(span))),
        }
    }

    /// Whether a parameter of the constant's impl or trait is always `Sized`.
    fn is_sized(&self, ty: Ty) -> bool {
        let owner = self.frames[0].def;
        let infcx = InferCtxt::new(self.ctxt.tcx());
        let closures = rustc_hash::FxHashMap::default();
        !Solver::new(self.ctxt, &infcx, &closures)
            .with_owner(owner)
            .is_unsized(ty, &crate::check::param_env(self.ctxt, owner))
    }

    fn intrinsic(&self, name: &str, ty: Ty, args: &[ConstValue], span: Span) -> Eval<ConstValue> {
        if !const_intrinsic(name) {
            return fail(
                span,
                format!("a constant cannot call the intrinsic `{name}`"),
            );
        }
        if matches!(name, "size_of" | "align_of") {
            // A pointer has the same alignment whatever it points to.
            let is_sized = |ty| name == "align_of" || self.is_sized(ty);
            let Some((size, align)) = scalar_layout(self.ctxt, ty, &is_sized) else {
                let ty = ty.display(self.ctxt.tcx()).to_string();
                return fail(
                    span,
                    format!("a constant knows the size only of primitives, pointers and arrays of them, not of `{ty}`"),
                );
            };
            let Some(size) = size else {
                return Err(Stop::Err(crate::consts::too_big(self.ctxt, ty, span)));
            };
            let value = if name == "size_of" { size } else { align };
            return Ok(ConstValue::Int(u128::from(value)));
        }
        let Some((signed, width)) = self.int(ty) else {
            return Err(Stop::Err(unsupported(span)));
        };
        let bits = |at: usize| match args.get(at) {
            Some(ConstValue::Int(bits)) => Ok(*bits),
            _ => Err(Stop::Err(unsupported(span))),
        };
        let m = mask(width);
        let a = bits(0)?;
        let value = match name {
            "int_bitnot" => !a & m,
            "int_count_ones" => u128::from(a.count_ones()),
            "int_leading_zeros" => u128::from(a.leading_zeros() - (128 - width)),
            "int_trailing_zeros" => u128::from(a.trailing_zeros().min(width)),
            _ => {
                let b = bits(1)?;
                match name {
                    "int_bitand" => a & b,
                    "int_bitor" => a | b,
                    "int_bitxor" => a ^ b,
                    "int_shl" => {
                        if b >= u128::from(width) {
                            return Err(Stop::Err(unsupported(span)));
                        }
                        (a << b) & m
                    }
                    "int_shr" => {
                        if b >= u128::from(width) {
                            return Err(Stop::Err(unsupported(span)));
                        }
                        if signed {
                            (sext(a, width) >> b) as u128 & m
                        } else {
                            a >> b
                        }
                    }
                    "int_wrapping_add" => a.wrapping_add(b) & m,
                    "int_wrapping_sub" => a.wrapping_sub(b) & m,
                    "int_wrapping_mul" => a.wrapping_mul(b) & m,
                    _ => {
                        let op = match name {
                            "int_add_overflows" => BinOp::Add,
                            "int_sub_overflows" => BinOp::Sub,
                            _ => BinOp::Mul,
                        };
                        let result =
                            self.binary(op, ConstValue::Int(a), ConstValue::Int(b), ty, span);
                        return match result {
                            Ok(_) => Ok(ConstValue::Bool(false)),
                            Err(Stop::Err(error)) if error.message.contains("overflows") => {
                                Ok(ConstValue::Bool(true))
                            }
                            Err(stop) => Err(stop),
                        };
                    }
                }
            }
        };
        Ok(ConstValue::Int(value))
    }

    // ---- the result ---------------------------------------------------------

    /// `value` in the shape a constant of `ty` stores: `&[T]` as a slice,
    /// `&[u8]` as bytes; a reference to anything else has no value.
    fn finish(&self, value: ConstValue, ty: Ty, span: Span) -> Result<ConstValue, ConstError> {
        let tcx = self.ctxt.tcx();
        match (tcx.kind(ty), value) {
            (TyKind::Ref(_, _, inner), value) => match (tcx.kind(inner), value) {
                (TyKind::Str, value @ (ConstValue::Str(_) | ConstValue::Bytes(_))) => Ok(value),
                (TyKind::Slice(element), ConstValue::Bytes(bytes))
                    if matches!(tcx.kind(element), TyKind::Uint(UintTy::U8)) =>
                {
                    Ok(ConstValue::Bytes(bytes))
                }
                (TyKind::Slice(element), ConstValue::Array(items) | ConstValue::Slice(items)) => {
                    if matches!(tcx.kind(element), TyKind::Uint(UintTy::U8)) {
                        let mut out = Vec::with_capacity(items.len());
                        for item in items {
                            let ConstValue::Int(bits) = item else {
                                return Err(unsupported(span));
                            };
                            out.push(bits as u8);
                        }
                        return Ok(ConstValue::Bytes(Arc::from(out)));
                    }
                    let items = items
                        .into_iter()
                        .map(|item| self.finish(item, element, span))
                        .collect::<Result<_, _>>()?;
                    Ok(ConstValue::Slice(items))
                }
                _ => Err(error(
                    codes::E0729,
                    span,
                    format!(
                        "a constant of type `{}` has no value: a constant reference is a `&str` or `&[T]`",
                        ty.display(tcx)
                    ),
                )),
            },
            (TyKind::Array(element, _), ConstValue::Array(items)) => items
                .into_iter()
                .map(|item| self.finish(item, element, span))
                .collect::<Result<_, _>>()
                .map(ConstValue::Array),
            (TyKind::Array(_, _), ConstValue::Bytes(bytes)) => Ok(ConstValue::Array(
                bytes
                    .iter()
                    .map(|&byte| ConstValue::Int(u128::from(byte)))
                    .collect(),
            )),
            (TyKind::Tuple(tys), ConstValue::Adt(index, fields)) => tys
                .iter()
                .zip(fields)
                .map(|(&ty, field)| self.finish(field, ty, span))
                .collect::<Result<_, _>>()
                .map(|fields| ConstValue::Adt(index, fields)),
            (TyKind::Adt(adt, substs), ConstValue::Adt(index, fields)) => {
                let tys: Vec<Ty> = self
                    .ctxt
                    .adt_def(adt)
                    .and_then(|def| def.variants.get(index as usize))
                    .map(|variant| {
                        variant
                            .fields
                            .iter()
                            .map(|field| self.ctxt.field_ty(field, &substs))
                            .collect()
                    })
                    .unwrap_or_default();
                tys.into_iter()
                    .zip(fields)
                    .map(|(ty, field)| self.finish(field, ty, span))
                    .collect::<Result<_, _>>()
                    .map(|fields| ConstValue::Adt(index, fields))
            }
            (_, ConstValue::Fn(def)) if !crate::consts::has_plain_pointer(self.ctxt, def) => {
                Err(crate::consts::not_plain(span))
            }
            (_, value) => Ok(value),
        }
    }
}

fn push(mut place: Place, index: usize) -> Place {
    place.path.push(index);
    place
}

/// Report what the body of the `const fn` `def` does that a constant cannot
/// (`E0752`).
pub(crate) fn check_const_fn(
    ctxt: &GlobalCtxt<'_>,
    def: DefId,
    results: &TypeckResults,
    sink: &mut shiba_diag::ErrorSink,
) {
    let Some(body) = ctxt.pkg().bodies.get(&def) else {
        return;
    };
    let mut checker = BodyCheck {
        ctxt,
        def,
        results,
        found: Vec::new(),
    };
    shiba_hir::visit::Visitor::walk_expr(&mut checker, &body.value);
    for (span, message) in checker.found {
        sink.emit(shiba_diag::Diagnostic::error(codes::E0752, span, message));
    }
}

struct BodyCheck<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    def: DefId,
    results: &'a TypeckResults,
    found: Vec<(Span, String)>,
}

impl BodyCheck<'_, '_> {
    fn ty(&self, expr: &HirExpr) -> Option<Ty> {
        self.results.expr(HirId::new(self.def, expr.id))
    }

    fn reject(&mut self, span: Span, what: impl std::fmt::Display) {
        self.found
            .push((span, format!("a `const fn` cannot {what}")));
    }

    /// `Type::name`, or `name`.
    fn name(&self, def: DefId) -> String {
        let pkg = self.ctxt.pkg();
        let data = pkg.def(def);
        let owner = data
            .parent
            .filter(|&parent| pkg.def(parent).kind == DefKind::Impl)
            .and_then(|parent| match pkg.item(parent) {
                Some(ItemKind::Impl(imp)) => match &imp.self_ty.kind {
                    shiba_hir::TypeKind::Res(Res::Def(adt), _) => {
                        Some(pkg.def(*adt).name.to_string())
                    }
                    _ => None,
                },
                _ => None,
            });
        match owner {
            Some(owner) => format!("{owner}::{}", data.name),
            None => data.name.to_string(),
        }
    }

    fn callee(&mut self, def: DefId, call: &HirExpr) {
        let ctxt = self.ctxt;
        let data = ctxt.pkg().def(def);
        if matches!(data.kind, DefKind::Variant | DefKind::Struct)
            || is_const_fn(ctxt, def)
            || is_panic(ctxt, def)
            || sequence_len(ctxt, def)
            || str_as_bytes(ctxt, def)
        {
            return;
        }
        let abi = ctxt.fn_sig(def).and_then(|sig| sig.abi);
        let name = self.name(def);
        match abi.map(Symbol::as_str) {
            Some("shiba-intrinsic") if const_intrinsic(data.name.as_str()) => {}
            Some("shiba-intrinsic") => {
                self.reject(call.span, format_args!("call the intrinsic `{name}`"));
            }
            Some(_) => self.reject(
                call.span,
                format_args!("call the foreign function `{name}`"),
            ),
            None if data.kind == DefKind::ExternFn => self.reject(
                call.span,
                format_args!("call the foreign function `{name}`"),
            ),
            None if self.allocates(call) => self.reject(
                call.span,
                format_args!("call `{name}`, which allocates on the heap"),
            ),
            None => self.reject(
                call.span,
                format_args!("call `{name}`, which is not a `const fn`"),
            ),
        }
    }

    /// Whether `call` returns a heap type.
    fn allocates(&self, call: &HirExpr) -> bool {
        let Some(ty) = self.ty(call) else {
            return false;
        };
        let TyKind::Adt(adt, _) = self.ctxt.tcx().kind(ty) else {
            return false;
        };
        [
            "Box", "Vec", "String", "Rc", "Arc", "Map", "Set", "VecDeque",
        ]
        .iter()
        .any(|name| self.ctxt.is_lang(adt, name))
    }

    /// Whether `expr` is a local or a place inside one.
    fn local_place(expr: &HirExpr) -> bool {
        match &expr.kind {
            ExprKind::Res(Res::Local(_) | Res::SelfValue, _) => true,
            ExprKind::Field(base, _)
            | ExprKind::TupleField(base, _)
            | ExprKind::Index(base, _)
            | ExprKind::Deref(base) => Self::local_place(base),
            _ => false,
        }
    }
}

impl<'h> shiba_hir::visit::Visitor<'h> for BodyCheck<'_, '_> {
    fn walk_expr(&mut self, expr: &'h HirExpr) {
        let tcx = self.ctxt.tcx();
        let overloaded = self
            .results
            .method_resolutions
            .get(&HirId::new(self.def, expr.id))
            .cloned();
        match &expr.kind {
            ExprKind::Call(callee, _) => match self.ty(callee).map(|ty| tcx.kind(ty)) {
                Some(TyKind::FnDef(def, _)) => self.callee(def, expr),
                Some(TyKind::Adt(..) | TyKind::Error) | None => {}
                Some(_) => self.reject(expr.span, "call a `fn` pointer or a closure"),
            },
            ExprKind::MethodCall(receiver, name, ..) => match overloaded {
                Some(resolution) if matches!(resolution.kind, MethodKind::Trait) => {
                    let mut ty = self.ty(receiver).unwrap_or_else(|| tcx.error());
                    while let TyKind::Ref(_, _, inner) = tcx.kind(ty) {
                        ty = inner;
                    }
                    if matches!(tcx.kind(ty), TyKind::Dyn(..)) {
                        let what = format!("call `{}` through a trait object", name.name);
                        self.reject(expr.span, what);
                    } else {
                        let what = format!(
                            "call the trait method `{}`: only inherent `const fn`s",
                            self.name(resolution.def)
                        );
                        self.reject(expr.span, what);
                    }
                }
                Some(resolution) => self.callee(resolution.def, expr),
                None => {}
            },
            ExprKind::Unary(..)
            | ExprKind::Binary(..)
            | ExprKind::Assign(..)
            | ExprKind::Index(..)
                if overloaded.is_some() =>
            {
                let name = overloaded
                    .map(|resolution| self.name(resolution.def))
                    .unwrap_or_default();
                self.reject(
                    expr.span,
                    format_args!("use an overloaded operator (`{name}`)"),
                );
            }
            ExprKind::Ref(Mutability::Mut, inner) if !Self::local_place(inner) => {
                self.reject(expr.span, "take `&mut` of anything but a local");
            }
            ExprKind::Deref(inner) => match self.ty(inner).map(|ty| tcx.kind(ty)) {
                Some(TyKind::Ptr(..)) => self.reject(expr.span, "dereference a raw pointer"),
                Some(TyKind::Ref(..) | TyKind::Error) | None => {}
                Some(_) => self.reject(expr.span, "dereference through `Deref`"),
            },
            ExprKind::Cast(inner, _) => {
                let from = self.ty(inner).map(|ty| tcx.kind(ty));
                let to = self.ty(expr).map(|ty| tcx.kind(ty));
                let int = matches!(from, Some(TyKind::Int(_) | TyKind::Uint(_)));
                // `&x as *const T as usize` is reported once, at the inner cast.
                let inner_cast = matches!(inner.kind, ExprKind::Cast(..));
                if (matches!(from, Some(TyKind::Ptr(..))) && !inner_cast)
                    || (matches!(to, Some(TyKind::Ptr(..))) && !int)
                {
                    self.reject(expr.span, "make or read a raw pointer");
                }
            }
            ExprKind::Res(Res::Def(def), _)
                if matches!(
                    self.ctxt.pkg().def(*def).kind,
                    DefKind::Static | DefKind::ExternStatic
                ) =>
            {
                let name = self.ctxt.pkg().def(*def).name;
                self.reject(expr.span, format_args!("read the static `{name}`"));
            }
            // A closure coerced to a `fn` pointer is a function item.
            ExprKind::Closure(..)
                if self
                    .results
                    .reified_from
                    .contains_key(&HirId::new(self.def, expr.id)) =>
            {
                return;
            }
            ExprKind::Closure(..) => {
                self.reject(expr.span, "make a closure");
                return;
            }
            ExprKind::Try(_) => self.reject(expr.span, "use `?`"),
            ExprKind::Range(..) => self.reject(expr.span, "use a range outside `for`"),
            ExprKind::For(_, pat, iter, body) => {
                if let ExprKind::Range(Some(start), Some(end), _) = &iter.kind {
                    self.walk_expr(start);
                    self.walk_expr(end);
                } else {
                    self.reject(iter.span, "run `for` over anything but `a..b` or `a..=b`");
                    self.walk_expr(iter);
                }
                self.walk_pat(pat);
                self.walk_block(body);
                return;
            }
            _ => {}
        }
        shiba_hir::visit::walk::expr(self, expr);
    }
}
