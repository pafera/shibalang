//! Inference variables, unification and what checking a body learned.

use std::cell::{Cell, RefCell};

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::Mutability;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{DefId, HirId, LocalId};
use shiba_span::Span;
use shiba_types::{FloatTy, InferVar, IntTy, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

/// What an inference variable may become.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    /// Any type.
    General,
    /// An integer literal; defaults to `i64` when nothing constrains it.
    Int,
    /// A floating-point literal; defaults to `f64`.
    Float,
    /// The result of a call through a generic callable; defaults to `()`.
    Unit,
}

#[derive(Debug, Clone, Copy)]
enum VarState {
    Unbound(VarKind),
    Value(Ty),
}

/// The inference variables of one body.
pub struct InferCtxt<'a, 'pkg> {
    tcx: &'a TyCtxt<'pkg>,
    vars: RefCell<Vec<VarState>>,
    spans: RefCell<FxHashMap<u32, Span>>,
    /// Those of integer literals, in the order they are read.
    literals: RefCell<Vec<u32>>,
    /// Those that became `i64` for want of anything that says what they are.
    defaulted: RefCell<FxHashSet<u32>>,
    /// The traits whose impls were looked through for a type not known yet: another impl may
    /// change what they decide.
    pub(crate) searched: RefCell<FxHashSet<DefId>>,
    /// Those that met an error: where nothing else decides one, that error says so.
    erred: RefCell<Vec<InferVar>>,
    /// How many callable types the part that [`Self::resolve`] looks at is inside of.
    inside: Cell<u32>,
}

impl<'a, 'pkg> InferCtxt<'a, 'pkg> {
    pub fn new(tcx: &'a TyCtxt<'pkg>) -> InferCtxt<'a, 'pkg> {
        InferCtxt {
            tcx,
            vars: RefCell::new(Vec::new()),
            spans: RefCell::new(FxHashMap::default()),
            literals: RefCell::new(Vec::new()),
            defaulted: RefCell::new(FxHashSet::default()),
            searched: RefCell::default(),
            erred: RefCell::new(Vec::new()),
            inside: Cell::new(0),
        }
    }

    /// The type of an integer literal without a suffix.
    pub fn int_literal(&self, span: Span) -> Ty {
        let ty = self.var_at(VarKind::Int, span);
        if let TyKind::Infer(var) = self.tcx.kind(ty) {
            self.literals.borrow_mut().push(var.0);
        }
        ty
    }

    /// Give the open integer variable `ty` its default, `i64`.
    pub fn default_int(&self, ty: Ty) -> bool {
        let ty = self.shallow(ty);
        if let TyKind::Infer(var) = self.tcx.kind(ty) {
            self.defaulted.borrow_mut().insert(var.0);
        }
        self.unify(ty, self.tcx.int(IntTy::I64))
    }

    /// The integer literals that took the default: rustc makes each an `i32`.
    pub fn defaulted(&self) -> Vec<Span> {
        let (vars, spans) = (self.vars.borrow(), self.spans.borrow());
        let defaulted = self.defaulted.borrow();
        let is_default = |mut var: u32| loop {
            if defaulted.contains(&var) {
                return true;
            }
            match vars[var as usize] {
                VarState::Value(ty) => match self.tcx.kind(ty) {
                    TyKind::Infer(next) => var = next.0,
                    _ => return false,
                },
                VarState::Unbound(_) => return false,
            }
        };
        (self.literals.borrow().iter())
            .filter(|&&var| is_default(var))
            .filter_map(|var| spans.get(var).copied())
            .collect()
    }

    /// A fresh variable that remembers where it came from.
    pub fn var_at(&self, kind: VarKind, span: Span) -> Ty {
        self.new_var(kind, span)
    }

    fn new_var(&self, kind: VarKind, span: Span) -> Ty {
        let mut vars = self.vars.borrow_mut();
        let index = vars.len() as u32;
        vars.push(VarState::Unbound(kind));
        if !span.is_dummy() {
            self.spans.borrow_mut().insert(index, span);
        }
        self.tcx.intern(TyKind::Infer(InferVar(index)))
    }

    fn var_kind(&self, var: InferVar) -> Option<VarKind> {
        match self.vars.borrow()[var.0 as usize] {
            VarState::Unbound(kind) => Some(kind),
            VarState::Value(_) => None,
        }
    }

    /// What the unbound variable `ty` may become, if it is one.
    pub fn var_kind_of(&self, ty: Ty) -> Option<VarKind> {
        match self.tcx.kind(self.shallow(ty)) {
            TyKind::Infer(var) => self.var_kind(var),
            _ => None,
        }
    }

    /// Follow a chain of variables to the type it stands for, if any.
    pub fn shallow(&self, ty: Ty) -> Ty {
        let mut ty = ty;
        loop {
            let TyKind::Infer(var) = *self.tcx.kind_ref(ty) else {
                return ty;
            };
            match self.vars.borrow()[var.0 as usize] {
                VarState::Value(next) => ty = next,
                VarState::Unbound(_) => return ty,
            }
        }
    }

    /// The type with every variable replaced by what it stands for.
    pub fn resolve(&self, ty: Ty) -> Ty {
        let tcx = self.tcx;
        let inside = self.inside.get();
        if inside > 0 && matches!(tcx.kind_ref(ty), TyKind::Infer(_)) {
            self.inside.set(0);
            let found = self.resolve(ty);
            self.inside.set(inside);
            return shiba_types::deepen(tcx, found, inside);
        }
        let ty = self.shallow(ty);
        // No variable inside: the type is already resolved.
        if !tcx.flags(ty).intersects(TyFlags::INFER) {
            return ty;
        }
        self.inside
            .set(inside + u32::from(shiba_types::is_layer(tcx, ty)));
        let out = self.resolve_parts(ty);
        self.inside.set(inside);
        out
    }

    fn resolve_parts(&self, ty: Ty) -> Ty {
        let tcx = self.tcx;
        match tcx.kind(ty) {
            TyKind::Adt(id, substs) => tcx.intern(TyKind::Adt(id, self.resolve_substs(&substs))),
            TyKind::Tuple(items) => tcx.intern(TyKind::Tuple(self.resolve_tys(&items))),
            TyKind::Array(inner, len) => {
                tcx.intern(TyKind::Array(self.resolve(inner), self.resolve(len)))
            }
            TyKind::Slice(inner) => tcx.intern(TyKind::Slice(self.resolve(inner))),
            TyKind::Ref(region, mutability, inner) => {
                tcx.intern(TyKind::Ref(region, mutability, self.resolve(inner)))
            }
            TyKind::Ptr(mutability, inner) => {
                tcx.intern(TyKind::Ptr(mutability, self.resolve(inner)))
            }
            TyKind::FnPtr(inputs, output) => tcx.intern(TyKind::FnPtr(
                self.resolve_tys(&inputs),
                self.resolve(output),
            )),
            TyKind::FnDef(id, substs) => {
                tcx.intern(TyKind::FnDef(id, self.resolve_substs(&substs)))
            }
            TyKind::Closure(id, substs) => {
                tcx.intern(TyKind::Closure(id, self.resolve_substs(&substs)))
            }
            TyKind::Opaque(id, index, substs) => {
                tcx.intern(TyKind::Opaque(id, index, self.resolve_substs(&substs)))
            }
            TyKind::Dyn(bounds, bindings, region) => {
                // Resolve, never substitute a bound into itself: that
                // read `Fn<(T,), T>`'s own `T` as its `Args` and re-wrapped it.
                let bounds = bounds
                    .iter()
                    .map(|b| TraitRef {
                        trait_: b.trait_,
                        self_ty: b.self_ty,
                        substs: self.resolve_substs(&b.substs),
                    })
                    .collect();
                let bindings = bindings
                    .iter()
                    .map(|&(assoc, value)| (assoc, self.resolve(value)))
                    .collect();
                tcx.intern(TyKind::Dyn(bounds, bindings, region))
            }
            // `<_ as TryFrom<T>>::Error`: the self type is decided later.
            TyKind::Projection {
                trait_,
                substs,
                name,
            } => tcx.intern(TyKind::Projection {
                trait_,
                substs: self.resolve_substs(&substs),
                name,
            }),
            _ => ty,
        }
    }

    pub(crate) fn resolve_tys(&self, tys: &[Ty]) -> Vec<Ty> {
        tys.iter().map(|&ty| self.resolve(ty)).collect()
    }

    pub(crate) fn resolve_substs(&self, substs: &Substs) -> Substs {
        let args = substs
            .0
            .iter()
            .map(|arg| match arg {
                shiba_types::GenericArg::Ty(ty) => shiba_types::GenericArg::Ty(self.resolve(*ty)),
                shiba_types::GenericArg::Region(region) => shiba_types::GenericArg::Region(*region),
            })
            .collect();
        Substs::new(args)
    }

    // ---- unification ------------------------------------------------------

    /// Whether a value of type `actual` goes where `expected` is wanted. An expression that never
    /// gives a value is of any type, so its `!` goes everywhere; to where `!` is wanted goes
    /// nothing else, and one inside another type (`fn() -> !`) is only itself.
    pub fn accepts(&self, expected: Ty, actual: Ty) -> bool {
        matches!(self.tcx.kind_ref(self.shallow(actual)), TyKind::Never)
            || self.unify(expected, actual)
    }

    /// Unify two types, returning `false` on a mismatch.
    pub fn unify(&self, a: Ty, b: Ty) -> bool {
        let a = self.shallow(a);
        let b = self.shallow(b);
        if a == b {
            return true;
        }
        match (self.tcx.kind(a), self.tcx.kind(b)) {
            // The error was reported. The variable stays open, for the other uses to decide.
            (TyKind::Infer(var), TyKind::Error) | (TyKind::Error, TyKind::Infer(var)) => {
                self.erred.borrow_mut().push(var);
                true
            }
            (TyKind::Error, _) | (_, TyKind::Error) => true,
            // A literal's variable keeps its kind: the general one points at it.
            (TyKind::Infer(literal), TyKind::Infer(general))
                if self.var_kind(general) == Some(VarKind::General)
                    && self.var_kind(literal) != Some(VarKind::General) =>
            {
                self.bind(general, a)
            }
            // Point the newer variable at the older one, so a chain of
            // literals unified one after another stays one step deep.
            (TyKind::Infer(older), TyKind::Infer(newer))
                if older.0 < newer.0 && self.var_kind(older) != Some(VarKind::General) =>
            {
                self.bind(newer, a)
            }
            (TyKind::Infer(var), _) => self.bind(var, b),
            (_, TyKind::Infer(var)) => self.bind(var, a),
            (TyKind::Adt(ida, sa), TyKind::Adt(idb, sb)) => {
                ida == idb && self.unify_substs(&sa, &sb)
            }
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) => self.unify_tys(&xs, &ys),
            (TyKind::Array(x, n), TyKind::Array(y, m)) => self.unify(n, m) && self.unify(x, y),
            (TyKind::Slice(x), TyKind::Slice(y)) => self.unify(x, y),
            (TyKind::Ref(_, ma, x), TyKind::Ref(_, mb, y)) => ma == mb && self.unify(x, y),
            (TyKind::Ptr(ma, x), TyKind::Ptr(mb, y)) => ma == mb && self.unify(x, y),
            (TyKind::FnPtr(ins_a, out_a), TyKind::FnPtr(ins_b, out_b)) => {
                self.unify_tys(&ins_a, &ins_b) && self.unify(out_a, out_b)
            }
            (TyKind::FnDef(ida, sa), TyKind::FnDef(idb, sb)) => {
                ida == idb && self.unify_substs(&sa, &sb)
            }
            (TyKind::Closure(ida, sa), TyKind::Closure(idb, sb)) => {
                ida == idb && self.unify_substs(&sa, &sb)
            }
            (TyKind::Opaque(ida, ia, sa), TyKind::Opaque(idb, ib, sb)) => {
                (ida, ia) == (idb, ib) && self.unify_substs(&sa, &sb)
            }
            (TyKind::Dyn(xs, bx, ..), TyKind::Dyn(ys, by, ..)) => {
                xs.len() == ys.len()
                    && bx.len() == by.len()
                    && xs.iter().zip(&ys).all(|(x, y)| {
                        x.trait_ == y.trait_
                            && self.unify(x.self_ty, y.self_ty)
                            && self.unify_substs(&x.substs, &y.substs)
                    })
                    && bx
                        .iter()
                        .zip(&by)
                        .all(|(&(a, x), &(b, y))| a == b && self.unify(x, y))
            }
            // One projection against the same one of the same trait: the self
            // type may still be a variable (`U::try_from(x)` instantiates the
            // trait method before `U` is known to be `Self`).
            (
                TyKind::Projection {
                    trait_: ta,
                    substs: sa,
                    name: na,
                },
                TyKind::Projection {
                    trait_: tb,
                    substs: sb,
                    name: nb,
                },
            ) => ta == tb && na == nb && self.unify_substs(&sa, &sb),
            _ => false,
        }
    }

    fn unify_tys(&self, xs: &[Ty], ys: &[Ty]) -> bool {
        xs.len() == ys.len() && xs.iter().zip(ys).all(|(&x, &y)| self.unify(x, y))
    }

    fn unify_substs(&self, a: &Substs, b: &Substs) -> bool {
        let (xs, ys) = (a.tys().collect::<Vec<_>>(), b.tys().collect::<Vec<_>>());
        self.unify_tys(&xs, &ys)
    }

    /// Make `var` stand for `ty`, if the kinds agree and `ty` does not
    /// contain `var`.
    /// Unify two types, binding a variable even to `!`; [`InferCtxt::unify`]
    /// treats `!` as coercing to anything and so leaves the variable free.
    pub fn force(&self, a: Ty, b: Ty) -> bool {
        match (
            self.tcx.kind(self.shallow(a)),
            self.tcx.kind(self.shallow(b)),
        ) {
            (TyKind::Infer(InferVar(index)), _) => self.bind(InferVar(index), b),
            (_, TyKind::Infer(InferVar(index))) => self.bind(InferVar(index), a),
            _ => self.unify(a, b),
        }
    }

    fn bind(&self, var: InferVar, ty: Ty) -> bool {
        let ty = self.shallow(ty);
        if self.tcx.kind(ty) == TyKind::Infer(var) {
            return true;
        }
        let Some(kind) = self.var_kind(var) else {
            return self.unify(self.shallow(self.tcx.intern(TyKind::Infer(var))), ty);
        };
        if !self.kind_matches(kind, ty) || self.occurs(var, ty) {
            return false;
        }
        self.vars.borrow_mut()[var.0 as usize] = VarState::Value(ty);
        true
    }

    /// Settle the open variable `ty` as an error already reported.
    pub fn bind_error(&self, ty: Ty) {
        if let TyKind::Infer(var) = self.tcx.kind(self.shallow(ty)) {
            self.bind(var, self.tcx.error());
        }
    }

    fn kind_matches(&self, kind: VarKind, ty: Ty) -> bool {
        // A callable's result is unconstrained by its (unknown) signature, so
        // it unifies with anything and only defaults to `()` when nothing does.
        let kind = match kind {
            VarKind::Unit => VarKind::General,
            kind => kind,
        };
        match self.tcx.kind(self.shallow(ty)) {
            TyKind::Infer(other) => match self.var_kind(other) {
                Some(other) => {
                    kind == VarKind::General || other == VarKind::General || kind == other
                }
                None => true,
            },
            TyKind::Int(_) | TyKind::Uint(_) => kind != VarKind::Float,
            TyKind::Float(_) => kind != VarKind::Int,
            _ => kind == VarKind::General,
        }
    }

    fn occurs(&self, var: InferVar, ty: Ty) -> bool {
        let ty = self.shallow(ty);
        match self.tcx.kind(ty) {
            TyKind::Infer(other) => other == var,
            TyKind::Adt(_, substs) => substs.tys().any(|arg| self.occurs(var, arg)),
            TyKind::Tuple(items) => items.iter().any(|&item| self.occurs(var, item)),
            TyKind::Array(inner, len) => self.occurs(var, inner) || self.occurs(var, len),
            TyKind::Slice(inner) | TyKind::Ref(_, _, inner) => self.occurs(var, inner),
            TyKind::Ptr(_, inner) => self.occurs(var, inner),
            TyKind::FnPtr(inputs, output) => {
                inputs.iter().any(|&input| self.occurs(var, input)) || self.occurs(var, output)
            }
            TyKind::FnDef(_, substs)
            | TyKind::Closure(_, substs)
            | TyKind::Opaque(_, _, substs) => substs.tys().any(|arg| self.occurs(var, arg)),
            TyKind::Dyn(bounds, bindings, ..) => {
                bounds.iter().any(|b| self.occurs(var, b.self_ty))
                    || bindings.iter().any(|&(_, value)| self.occurs(var, value))
            }
            _ => false,
        }
    }

    // ---- finalisation -----------------------------------------------------

    /// Give every unbound integer and float literal variable its default.
    /// Whether any took one.
    pub fn default_literals(&self) -> bool {
        let mut any = false;
        let count = self.vars.borrow().len();
        for index in 0..count {
            let state = self.vars.borrow()[index];
            let ty = match state {
                VarState::Unbound(VarKind::Int) => {
                    self.defaulted.borrow_mut().insert(index as u32);
                    self.tcx.int(IntTy::I64)
                }
                VarState::Unbound(VarKind::Float) => self.tcx.float(FloatTy::F64),
                _ => continue,
            };
            self.vars.borrow_mut()[index] = VarState::Value(ty);
            any = true;
        }
        any
    }

    /// Give every unbound literal variable its default, and report the rest.
    /// A variable whose span lies inside one of `quiet` is not reported.
    pub fn finalize(&self, sink: &mut ErrorSink, quiet: &[Span]) {
        let count = self.vars.borrow().len();
        // What else could decide them has.
        for var in self.erred.take() {
            let open = self.shallow(self.tcx.intern(TyKind::Infer(var)));
            if let TyKind::Infer(var) = *self.tcx.kind_ref(open) {
                if self.var_kind(var) == Some(VarKind::General) {
                    self.vars.borrow_mut()[var.0 as usize] = VarState::Value(self.tcx.error());
                }
            }
        }
        for index in 0..count {
            let state = self.vars.borrow()[index];
            let VarState::Unbound(kind) = state else {
                continue;
            };
            let default = match kind {
                VarKind::Int => {
                    self.defaulted.borrow_mut().insert(index as u32);
                    Some(self.tcx.int(IntTy::I64))
                }
                VarKind::Float => Some(self.tcx.float(FloatTy::F64)),
                VarKind::Unit => Some(self.tcx.unit()),
                VarKind::General => None,
            };
            if let Some(ty) = default {
                self.vars.borrow_mut()[index] = VarState::Value(ty);
            } else {
                let span = self
                    .spans
                    .borrow()
                    .get(&(index as u32))
                    .copied()
                    .unwrap_or(Span::DUMMY);
                if quiet
                    .iter()
                    .any(|at| at.file == span.file && at.lo <= span.lo && span.hi <= at.hi)
                {
                    continue;
                }
                let diag = Diagnostic::error(
                    codes::E0722,
                    span,
                    "this type is never constrained; annotate it or use turbofish",
                );
                sink.emit(diag);
            }
        }
    }
}

/// How a closure captures its environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosureKind {
    Fn,
    FnMut,
    FnOnce,
}

/// A projection of a captured place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureProj {
    /// Through a reference or a `Box`.
    Deref,
    /// The field of a struct or tuple, by index.
    Field(u32),
}

/// A place a closure captures (Rust 2021): an outer local and the
/// projections into it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CapturePlace {
    pub local: LocalId,
    pub projs: Vec<CaptureProj>,
}

impl CapturePlace {
    /// Whether `self` is `other` or one of its ancestors.
    #[must_use]
    pub fn is_prefix_of(&self, other: &CapturePlace) -> bool {
        self.local == other.local && other.projs.starts_with(&self.projs)
    }
}

/// How a method call found its callee.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Inherent,
    Trait,
}

/// A method call resolved to one definition.
#[derive(Debug, Clone)]
pub struct MethodResolution {
    pub def: DefId,
    pub substs: Substs,
    pub kind: MethodKind,
}

/// What checking one body learned.
#[derive(Debug, Default)]
pub struct TypeckResults {
    /// The integer literals that are `i64` for want of a type.
    pub defaulted: Vec<Span>,
    /// See [`InferCtxt::searched`].
    pub(crate) searched: Vec<DefId>,
    pub expr_ty: FxHashMap<HirId, Ty>,
    pub pat_ty: FxHashMap<HirId, Ty>,
    /// The type of each local, indexed by [`LocalId`].
    pub local_ty: Vec<Ty>,
    pub method_resolutions: FxHashMap<HirId, MethodResolution>,
    /// The type the body returns for each `impl Trait` in its return type.
    pub hidden: Vec<Ty>,
    pub closure_kinds: FxHashMap<DefId, ClosureKind>,
    /// The closures written where only `FnOnce` is asked for: they are
    /// `FnOnce` if they write a capture, as in Rust.
    pub once_closures: FxHashSet<DefId>,
    /// A closure's parameter and return types, keyed by its definition.
    pub closure_sigs: FxHashMap<DefId, (Vec<Ty>, Ty)>,
    /// The parameter types that a closure writes where nothing says what its signature is:
    /// an erased lifetime in one is any that a call picks, and an unnamed one is inferred.
    pub closure_binds: FxHashMap<DefId, Vec<(u32, Ty)>>,
    /// The parsed template of each `std::fmt` call, keyed by the call.
    pub format_args: FxHashMap<HirId, Vec<crate::format::Piece>>,
    /// A block tail whose value is dropped instead of returned. SIR
    /// lowers it as a statement, and the block's value is `()`.
    pub discarded_tails: FxHashSet<HirId>,
    /// A `std::fmt` argument printed through references, by the argument:
    /// how many to look through to reach the type that implements the trait.
    pub format_derefs: FxHashMap<HirId, u32>,
    /// An argument passed by shared reference, as Rust's `assert_eq!`
    /// takes its operands: SIR borrows it instead of moving it.
    pub autoref_args: FxHashSet<HirId>,
    /// An expression coerced from `Box<T>` to `Box<dyn Trait>`: its type
    /// before the coercion (`expr_ty` holds the one after).
    pub unsized_from: FxHashMap<HirId, Ty>,
    /// A reference-typed expression, other than a `&` expression, coerced to
    /// another reference (deref, `&mut T` to `&T`, unsizing): its type before.
    pub ref_coerced_from: FxHashMap<HirId, Ty>,
    /// A `&PathBuf` or `&Path` where a `Path` view is expected (the same for
    /// `OsStr`): its type before the coercion (SPEC §2.1).
    pub view_from: FxHashMap<HirId, Ty>,
    /// A string literal where a `String` is expected: it is the `String`
    /// `From<&str>` makes of it (SPEC §5.8).
    pub string_literals: FxHashSet<HirId>,
    /// An operand of an arithmetic or comparison operator that is a
    /// reference to a primitive: the operator reads through it (SPEC §2.1).
    pub operator_derefs: FxHashSet<HirId>,
    /// `t.f(6)` on a fn-pointer field `f` with no method `f`: a call of the
    /// field, `(t.f)(6)` (SPEC §2.1).
    pub field_calls: FxHashSet<HirId>,
    /// A `Vec` receiver of an iterator method: the `into_iter` it goes
    /// through first (`env::args().skip(1)`, SPEC §2.1).
    pub vec_into_iter: FxHashMap<HirId, MethodResolution>,
    /// An `Ordering` argument of an atomic's method: it is not passed
    /// (SPEC §2.1).
    pub dropped_args: FxHashSet<HirId>,
    /// A function item coerced to a `fn` pointer: its `FnDef` type.
    pub reified_from: FxHashMap<HirId, Ty>,
    /// A trait's const read through a type (`T::N`, `Self::N`): the
    /// arguments it is read at, the trait's then `Self`. Mono picks the value.
    pub trait_consts: FxHashMap<HirId, (DefId, Substs)>,
    /// The places each closure captures by Rust 2021's rules, roots in
    /// first-use order, and the reference each is taken by (`None`: by
    /// value). The closure's environment is a tuple of them.
    pub closure_captures: FxHashMap<DefId, Vec<(CapturePlace, Option<Mutability>)>>,
    /// Places a closure only mentions (`let _ = p`), which it does
    /// not capture; its creation reads them (rustc's closure fake reads).
    pub closure_fake_reads: FxHashMap<DefId, Vec<CapturePlace>>,
    /// The places a closure's body assigns, each with the span of the
    /// assignment, so a `Fn`-only use can name them (rustc's E0594).
    pub closure_writes: FxHashMap<DefId, Vec<(CapturePlace, Span)>>,
    /// A call of a closure, `Fn`-bounded parameter or `dyn Fn` value, by the
    /// call expression: how the callee is called.
    pub call_kinds: FxHashMap<HirId, ClosureKind>,
    /// A callee that names a non-callable local and a builtin (`let
    /// format = "zip"; format("{}", 1)`), by the callee: the builtin called.
    pub builtin_callees: FxHashMap<HirId, DefId>,
    /// Each type a user `Deref` was applied to (`*guard`, a method receiver's
    /// autoderef): its `Target`, and whether it implements `DerefMut`.
    pub overloaded_derefs: Vec<(Ty, Ty, bool)>,
    /// A path naming a fn through types that write lifetimes
    /// (`<H<'static> as R>::r`): the fn item's type with those lifetimes and
    /// every other region erased, which borrowck holds the item to.
    pub user_fns: FxHashMap<HirId, Ty>,
}

impl TypeckResults {
    /// The type of one local.
    #[must_use]
    pub fn local(&self, id: LocalId) -> Ty {
        self.local_ty[id.index()]
    }

    /// The type recorded for an expression.
    #[must_use]
    pub fn expr(&self, id: HirId) -> Option<Ty> {
        self.expr_ty.get(&id).copied()
    }
}
