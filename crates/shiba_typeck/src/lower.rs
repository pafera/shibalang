//! Lowering `HirType` to `Ty`, with `E0701` to `E0703`.

use shiba_ast::Symbol;
use shiba_diag::{codes, Code, Diagnostic, ErrorSink, Fix};
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{
    DefId, DefKind, EnumDef, ExprKind, FieldDef as HirField, FloatTy, FnSig as HirSig, HirExpr,
    HirTraitRef, HirType, IntTy, ItemKind, PrimTy, Res, StructDef, TypeKind, UintTy, VariantKind,
    WhereBound,
};
use shiba_span::Span;
use shiba_types::{
    fold_ty, FloatTy as TyFloat, Folder, GenericArg, IntTy as TyInt, Region, Substs, TraitRef, Ty,
    TyCtxt, TyFlags, TyKind, UintTy as TyUint,
};

use crate::binding::Binding;
use crate::global::{AdtDef, AdtKind, FieldDef, FnSig, GlobalCtxt, OpaqueBounds, Repr, VariantDef};
use crate::probe;

/// The signed integer type a HIR type names.
/// The const parameter `expr` names.
fn const_param(ctxt: &GlobalCtxt<'_>, expr: &HirExpr) -> Option<Ty> {
    if let ExprKind::Res(Res::Def(id), None) = &expr.kind {
        let data = ctxt.pkg().def(*id);
        if data.kind == DefKind::ConstParam {
            let (_, index) = ctxt.param_owner(*id)?;
            return Some(ctxt.tcx().intern(TyKind::Param(index, data.name)));
        }
    }
    None
}

/// The type of the const parameter `expr` names.
fn const_expr_prim(ctxt: &GlobalCtxt<'_>, expr: &HirExpr) -> Option<PrimTy> {
    match &expr.kind {
        ExprKind::Res(Res::Def(id), None) => Some(const_param_prim(ctxt, *id)),
        _ => None,
    }
}

/// An array length: a const parameter, or a constant, of type `usize`.
pub(crate) fn array_len(ctxt: &GlobalCtxt<'_>, owner: DefId, expr: &HirExpr) -> Option<Ty> {
    let usize = PrimTy::Uint(UintTy::Usize);
    if let Some(param) = const_param(ctxt, expr) {
        return (const_expr_prim(ctxt, expr) == Some(usize)).then_some(param);
    }
    let bits = crate::len::const_bits(ctxt, owner, expr, usize)?;
    Some(ctxt.tcx().const_usize(bits))
}

/// The type of the const parameter `def`, as declared (`usize` if unknown).
pub(crate) fn const_param_prim(ctxt: &GlobalCtxt<'_>, def: DefId) -> PrimTy {
    ctxt.param_owner(def)
        .and_then(|(owner, _)| crate::global::hir_generics(ctxt.pkg(), owner))
        .and_then(|generics| generics.params.iter().find(|param| param.def_id == def))
        .and_then(|param| param.const_ty)
        .unwrap_or(PrimTy::Uint(UintTy::Usize))
}

/// [`const_param_prim`] as a type.
pub(crate) fn const_param_ty(ctxt: &GlobalCtxt<'_>, def: DefId) -> Ty {
    let tcx = ctxt.tcx();
    match const_param_prim(ctxt, def) {
        PrimTy::Int(int) => tcx.int(int_ty(int)),
        PrimTy::Uint(uint) => tcx.uint(uint_ty(uint)),
        PrimTy::Bool => tcx.bool(),
        PrimTy::Char => tcx.intern(TyKind::Char),
        _ => tcx.uint(TyUint::Usize),
    }
}

/// The way out, as Rust has it.
const COMPUTED_PARAM: &str = "a const parameter cannot be computed with in a type; \
     declare a second const parameter for the result (`fn f<const N: usize, const M: usize>`)";

/// The way out of what a length or const argument may not hold.
const NOT_PLAIN: &str =
    "an array length or const argument holds no statement, branch, loop, `&&`, `||` or \
     struct, tuple or array value; move it to a `const` item (`const N: usize = ..`) and name that";

/// Whether `expr` names a const parameter.
fn names_const_param(ctxt: &GlobalCtxt<'_>, expr: &HirExpr) -> bool {
    struct Finder<'a, 'pkg>(&'a GlobalCtxt<'pkg>, bool);
    impl<'h> shiba_hir::visit::Visitor<'h> for Finder<'_, '_> {
        fn walk_expr(&mut self, expr: &'h HirExpr) {
            self.1 |= const_param(self.0, expr).is_some();
            shiba_hir::visit::walk::expr(self, expr);
        }
    }
    let mut finder = Finder(ctxt, false);
    shiba_hir::visit::Visitor::walk_expr(&mut finder, expr);
    finder.1
}

/// `E1021`'s message where a length or const argument asks for the size
/// of a type that has none.
const TOO_BIG: &str =
    "this asks for the size of a type whose values are too big for the target architecture";

/// The error for the array length `expr`, written in `owner`, which has no value.
pub(crate) fn length_error(
    ctxt: &GlobalCtxt<'_>,
    owner: DefId,
    expr: &HirExpr,
) -> (Code, &'static str) {
    if crate::len::too_big(ctxt, owner, expr, PrimTy::Uint(UintTy::Usize)) {
        (codes::E1021, TOO_BIG)
    } else {
        (codes::E0703, length_message(ctxt, expr))
    }
}

/// `E0703`'s message for the array length `expr`.
fn length_message(ctxt: &GlobalCtxt<'_>, expr: &HirExpr) -> &'static str {
    if const_param(ctxt, expr).is_none() && names_const_param(ctxt, expr) {
        COMPUTED_PARAM
    } else if !crate::len::plain(expr) {
        NOT_PLAIN
    } else {
        crate::consts::ARRAY_LENGTH
    }
}

pub(crate) const CONST_ARGUMENT: &str =
    "a const argument is a literal, a const parameter or a constant expression, of the parameter's type";

pub(crate) fn int_ty(int: IntTy) -> TyInt {
    match int {
        IntTy::I8 => TyInt::I8,
        IntTy::I16 => TyInt::I16,
        IntTy::I32 => TyInt::I32,
        IntTy::I64 => TyInt::I64,
        IntTy::I128 => TyInt::I128,
        IntTy::Isize => TyInt::Isize,
    }
}

/// The unsigned integer type a HIR type names.
pub(crate) fn uint_ty(uint: UintTy) -> TyUint {
    match uint {
        UintTy::U8 => TyUint::U8,
        UintTy::U16 => TyUint::U16,
        UintTy::U32 => TyUint::U32,
        UintTy::U64 => TyUint::U64,
        UintTy::U128 => TyUint::U128,
        UintTy::Usize => TyUint::Usize,
    }
}

/// The floating-point type a HIR type names.
pub(crate) fn float_ty(float: FloatTy) -> TyFloat {
    match float {
        FloatTy::F32 => TyFloat::F32,
        FloatTy::F64 => TyFloat::F64,
    }
}

/// The `Self` a trait's own items see, as its last type parameter.
pub fn trait_self(ctxt: &GlobalCtxt<'_>, trait_: DefId) -> Ty {
    let index = ctxt.generics_of(trait_).params.len() as u32;
    ctxt.tcx()
        .intern(TyKind::Param(index, Symbol::intern("Self")))
}

/// Puts `self_ty` in place of the parameter `index` — a trait's `Self`
/// inside a default type argument (`trait Tr3<B = Self>`).
struct SelfParam {
    index: u32,
    self_ty: Ty,
    /// How many callable types the place is inside of.
    inside: u32,
}

impl Folder for SelfParam {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        if let TyKind::Param(index, _) = *tcx.kind_ref(ty) {
            if index == self.index {
                return shiba_types::put_in(tcx, self.self_ty, self.inside);
            }
        }
        let layer = u32::from(shiba_types::is_layer(tcx, ty));
        self.inside += layer;
        let ty = shiba_types::fold_ty(self, tcx, ty);
        self.inside -= layer;
        ty
    }
}

/// What a trait reference's `Self` is, for a default that names it.
#[derive(Clone, Copy)]
enum SelfFor {
    /// Not a trait reference.
    None,
    /// The type it is written for.
    Ty(Ty),
    /// A `dyn`: no type.
    Dyn,
}

/// Lowers the types of one definition at a time.
pub(crate) struct Lowerer<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    sink: &'a mut ErrorSink,
    /// The definitions being lowered, so a cycle is reported rather than
    /// recursing forever.
    stack: Vec<DefId>,
    /// What a `_` becomes: a body's inference variable. `None` in a
    /// signature, where a placeholder is an error.
    pub(crate) hole: Option<&'a dyn Fn(Span) -> Ty>,
    /// Whether an elided lifetime is `'static` here. Rust's rule: it is in a
    /// `static`/`const` item's type (there is no caller to elide from), and is
    /// erased in a function signature.
    pub(crate) elide_static: bool,
    /// Inside a `fn` type or a `dyn Fn(..)`, whose elided lifetimes are its own.
    in_fn: bool,
    /// The `impl Trait`s met so far in the return type of the function being
    /// lowered; `None` where one may not stand.
    slots: Option<Slots>,
    /// Inside `declared_bound`, whose own lookup would not end.
    declaring: bool,
}

/// The opaque types of one return type, in the order they are written.
struct Slots {
    owner: DefId,
    identity: Substs,
    found: Vec<(Ty, Vec<HirTraitRef>, Span)>,
}

/// The first index of an associated type's parameter. Substitutions never reach
/// it, so a method's own generics cannot collide with `Self::Item`.
const ASSOC_PARAM_BASE: u32 = 1 << 10;

/// The opaque parameter of each associated type of `trait_`, in declaration order.
pub fn assoc_params(ctxt: &GlobalCtxt<'_>, trait_: DefId) -> Vec<Ty> {
    let pkg = ctxt.pkg();
    pkg.children(trait_)
        .iter()
        .filter(|&&child| pkg.def(child).kind == DefKind::AssocType)
        .enumerate()
        .map(|(position, &child)| {
            ctxt.tcx().intern(TyKind::Param(
                ASSOC_PARAM_BASE + position as u32,
                pkg.def(child).name,
            ))
        })
        .collect()
}

impl<'a, 'pkg> Lowerer<'a, 'pkg> {
    pub(crate) fn new(ctxt: &'a GlobalCtxt<'pkg>, sink: &'a mut ErrorSink) -> Lowerer<'a, 'pkg> {
        Lowerer {
            ctxt,
            sink,
            stack: Vec::new(),
            hole: None,
            elide_static: false,
            in_fn: false,
            slots: None,
            declaring: false,
        }
    }

    // ---- types ------------------------------------------------------------

    /// Lower one type written inside `owner`.
    pub(crate) fn ty(&mut self, owner: DefId, ty: &HirType) -> Ty {
        match &ty.kind {
            TypeKind::Res(res, args) => self.res(owner, ty.span, *res, args),
            TypeKind::Ref(lifetime, mutability, inner) => {
                let region = self.region(owner, ty.span, *lifetime);
                let inner = match &inner.kind {
                    TypeKind::Dyn(refs, bound) => {
                        self.dyn_ty(owner, inner.span, refs, *bound, Some(region))
                    }
                    _ => self.ty(owner, inner),
                };
                self.ctxt
                    .tcx()
                    .intern(TyKind::Ref(region, *mutability, inner))
            }
            TypeKind::Ptr(mutability, inner) => {
                let inner = self.ty(owner, inner);
                self.ctxt.tcx().intern(TyKind::Ptr(*mutability, inner))
            }
            TypeKind::Array(inner, len) => {
                let inner = self.ty(owner, inner);
                if let Some(len) = array_len(self.ctxt, owner, len) {
                    self.ctxt.tcx().intern(TyKind::Array(inner, len))
                } else {
                    let (code, message) = length_error(self.ctxt, owner, len);
                    self.sink.emit(Diagnostic::error(code, len.span, message));
                    self.ctxt.tcx().error()
                }
            }
            TypeKind::ArrayInfer(inner) => {
                let inner = self.ty(owner, inner);
                let len = match self.hole {
                    Some(hole) => hole(ty.span),
                    None => self.error(
                        ty.span,
                        "an inferred array length `_` is only valid inside a function body",
                    ),
                };
                self.ctxt.tcx().intern(TyKind::Array(inner, len))
            }
            TypeKind::Slice(inner) => {
                let inner = self.ty(owner, inner);
                self.ctxt.tcx().intern(TyKind::Slice(inner))
            }
            TypeKind::Tuple(items) => {
                let mut lowered = Vec::with_capacity(items.len());
                for item in items {
                    lowered.push(self.ty(owner, item));
                }
                if lowered.is_empty() {
                    self.ctxt.tcx().unit()
                } else {
                    self.ctxt.tcx().intern(TyKind::Tuple(lowered))
                }
            }
            TypeKind::FnPtr(inputs, output) => {
                // A function pointer is higher-ranked whatever encloses
                // it, so its elided lifetimes are binders, not `'static` —
                // `static F: fn(&str) -> &'static str` is `for<'a> fn(&'a str)`.
                let enclosing = self.elide_static;
                self.elide_static = false;
                let in_fn = std::mem::replace(&mut self.in_fn, true);
                let slots = self.slots.take();
                let mut lowered = Vec::with_capacity(inputs.len());
                for input in inputs {
                    lowered.push(self.ty(owner, input));
                }
                let output = match output {
                    Some(output) => self.ty(owner, output),
                    None => self.ctxt.tcx().unit(),
                };
                self.elide_static = enclosing;
                self.in_fn = in_fn;
                self.slots = slots;
                let output = self.elided_result(owner, inputs, &lowered, output);
                self.ctxt.tcx().intern(TyKind::FnPtr(lowered, output))
            }
            TypeKind::Dyn(refs, bound) => {
                let slots = self.slots.take();
                let object = self.dyn_ty(owner, ty.span, refs, *bound, None);
                self.slots = slots;
                object
            }
            TypeKind::Impl(refs) if self.slots.as_ref().is_some_and(|s| s.owner == owner) => {
                let tcx = self.ctxt.tcx();
                match &mut self.slots {
                    Some(slots) => {
                        let index = slots.found.len() as u32;
                        let opaque =
                            tcx.intern(TyKind::Opaque(owner, index, slots.identity.clone()));
                        slots.found.push((opaque, refs.clone(), ty.span));
                        opaque
                    }
                    None => tcx.error(),
                }
            }
            TypeKind::Impl(_) => self.error(
                ty.span,
                "`impl Trait` is a function parameter's type or part of a function's return \
                 type; elsewhere add a type parameter bounded in a `where` clause (`fn f<F>(..) \
                 where F: Trait`) or use `Box<dyn Trait>`",
            ),
            TypeKind::Never => self.ctxt.tcx().never(),
            // Only valid after a path, where `instantiate` reads it.
            TypeKind::Lifetime(_) => self.error(ty.span, "a lifetime is not a type"),
            TypeKind::Infer => match self.hole {
                Some(hole) => hole(ty.span),
                None => self.error(
                    ty.span,
                    "a type placeholder `_` is only valid inside a function body",
                ),
            },
            TypeKind::Const(_) => self.const_error(ty.span, "expected a type, found a const"),
            TypeKind::Qualifier(inner) | TypeKind::QSelf(inner, _) => {
                let slots = self.slots.take();
                let ty = self.ty(owner, inner);
                self.slots = slots;
                ty
            }
            // Read by `ambiguous_const` only.
            TypeKind::Candidates(..) => self.error(ty.span, "a trait list is not a type"),
            TypeKind::QPath(inner, reference, assoc) => {
                let slots = self.slots.take();
                let self_ty = self.ty(owner, inner);
                let reference = self.trait_ref(owner, reference, self_ty);
                self.slots = slots;
                let mut args = vec![GenericArg::Ty(self_ty)];
                args.extend(reference.substs.0.iter().copied());
                args.extend(self.item_regions(owner, *assoc, &[], ty.span));
                self.ctxt.tcx().intern(TyKind::Projection {
                    trait_: reference.trait_,
                    substs: Substs::new(args),
                    name: self.ctxt.pkg().def(*assoc).name,
                })
            }
        }
    }

    /// One generic argument: a const where the parameter is `const`.
    pub(crate) fn generic_arg(&mut self, owner: DefId, arg: &HirType, param: Option<DefId>) -> Ty {
        match (&arg.kind, param) {
            (TypeKind::Infer, _) | (_, None) => self.ty(owner, arg),
            (TypeKind::Const(value), Some(id)) => {
                if let Some(param) = const_param(self.ctxt, value) {
                    if const_expr_prim(self.ctxt, value) != Some(const_param_prim(self.ctxt, id)) {
                        return self.const_error(value.span, CONST_ARGUMENT);
                    }
                    return param;
                }
                let want = const_param_prim(self.ctxt, id);
                match crate::len::const_bits(self.ctxt, owner, value, want) {
                    Some(bits) => self.ctxt.tcx().const_usize(bits),
                    None if names_const_param(self.ctxt, value) => {
                        self.const_error(value.span, COMPUTED_PARAM)
                    }
                    None if !crate::len::plain(value) => self.const_error(value.span, NOT_PLAIN),
                    None if crate::len::too_big(self.ctxt, owner, value, want) => {
                        let diag = Diagnostic::error(codes::E1021, value.span, TOO_BIG);
                        self.sink.emit(diag);
                        self.ctxt.tcx().error()
                    }
                    None => self.const_error(value.span, CONST_ARGUMENT),
                }
            }
            (_, Some(_)) => self.const_error(arg.span, "expected a const argument, found a type"),
        }
    }

    fn const_error(&mut self, span: Span, message: &str) -> Ty {
        self.sink
            .emit(Diagnostic::error(codes::E0202, span, message));
        self.ctxt.tcx().error()
    }

    /// A `dyn` of `refs` with its own region, Rust's default object lifetime
    /// when none is written: the reference's behind `&'r`, else `'static`
    /// (inferred in a body).
    /// `+ Static` is `+ 'static`.
    fn dyn_ty(
        &mut self,
        owner: DefId,
        span: Span,
        refs: &[HirTraitRef],
        bound: Option<Symbol>,
        behind: Option<Region>,
    ) -> Ty {
        let mut lowered = Vec::with_capacity(refs.len());
        let mut bindings = Vec::new();
        for reference in refs {
            let self_ty = self.trait_self(reference.trait_);
            // `dyn Fn(&str)` sugar introduces its own binder, so an
            // elided lifetime in the argument list is higher-ranked even in a
            // `static`'s type — `static F: Arc<dyn Fn(&str)>` is
            // `Arc<dyn for<'a> Fn(&'a str)>`, as in rustc.
            let enclosing = self.elide_static;
            let in_fn = self.in_fn;
            if matches!(
                self.ctxt.lang_name(reference.trait_),
                Some("Fn" | "FnMut" | "FnOnce")
            ) {
                self.elide_static = false;
                self.in_fn = true;
            }
            lowered.push(self.trait_ref_for(owner, reference, self_ty, true));
            self.elide_static = enclosing;
            for binding in &reference.bindings {
                bindings.push((binding.assoc, self.ty(owner, &binding.ty)));
            }
            self.in_fn = in_fn;
        }
        bindings.sort_by_key(|&(assoc, _)| assoc);
        let static_ = probe::named(self.ctxt, "Static", DefKind::Trait);
        let written = lowered.iter().any(|r| Some(r.trait_) == static_);
        lowered.retain(|r| Some(r.trait_) != static_);
        let region = match bound {
            _ if written => Region::Static,
            Some(name) => self.region(owner, span, Some(name)),
            // A trait that is `'static` itself decides: `&dyn Any` is `&(dyn Any + 'static)`.
            None if static_.is_some_and(|id| {
                (lowered.iter()).any(|r| has_supertrait(self.ctxt.pkg(), r.trait_, id, 0))
            }) =>
            {
                Region::Static
            }
            // In a body an unwritten one is inferred, as in Rust.
            None if self.hole.is_some() => behind.unwrap_or(if self.in_fn {
                Region::UNNAMED
            } else {
                Region::Erased
            }),
            None => behind.unwrap_or(Region::Static),
        };
        // `dyn Send + T` is `dyn T + Send`: the principal trait comes first. The order of the
        // others does not matter either.
        let auto = |trait_| {
            ["Send", "Sync"]
                .iter()
                .position(|name| self.ctxt.is_lang(trait_, name))
        };
        lowered.sort_by_key(|reference| auto(reference.trait_));
        self.ctxt
            .tcx()
            .intern(TyKind::Dyn(lowered, bindings, region))
    }

    fn res(&mut self, owner: DefId, span: Span, res: Res, args: &[HirType]) -> Ty {
        match res {
            Res::Prim(prim) => {
                self.no_args(owner, span, args);
                self.prim(prim)
            }
            Res::SelfTy => match self.self_ty(owner) {
                Some(ty) => ty,
                None => self.error(span, "`Self` is only valid inside an impl or a trait"),
            },
            Res::Def(id) => {
                let data = self.ctxt.pkg().def(id);
                let name = data.name;
                match data.kind {
                    DefKind::Struct | DefKind::Enum => {
                        let substs = self.instantiate(owner, span, id, args);
                        self.ctxt.tcx().intern(TyKind::Adt(id, substs))
                    }
                    DefKind::AssocType => {
                        // `J::It`'s `J`, from resolve.
                        let base = match args.first().map(|arg| &arg.kind) {
                            Some(TypeKind::Qualifier(_)) => Some(self.ty(owner, &args[0])),
                            _ => None,
                        };
                        self.projection(owner, id, args, span, base)
                    }
                    DefKind::TypeAlias => {
                        let substs = self.instantiate(owner, span, id, args);
                        self.alias(id, substs, span)
                    }
                    DefKind::TypeParam => {
                        self.no_args(owner, span, args);
                        match self.ctxt.param_owner(id) {
                            Some((_, index)) => self.ctxt.tcx().intern(TyKind::Param(index, name)),
                            None => self.error(span, format!("`{name}` has no parameter index")),
                        }
                    }
                    DefKind::Trait => {
                        let message = format!("`{name}` is a trait; write `dyn {name}`");
                        let diag = Diagnostic::error(codes::E0701, span, message);
                        // The keyed hasher is a struct of its own;
                        // a type written `Hasher` means `KeyedHasher`.
                        let diag = if self.ctxt.pkg().is_std_item(id, "hash", "Hasher") {
                            diag.with_extra(
                                "note",
                                "`Hasher` is a trait; the keyed hasher is `KeyedHasher`",
                            )
                            .with_fix(Fix::replace(span, "std::hash::KeyedHasher"))
                        } else {
                            let fix = Fix::insert(Span::new(span.file, span.lo, span.lo), "dyn ");
                            diag.with_fix(fix.likely())
                        };
                        self.sink.emit(diag);
                        self.ctxt.tcx().error()
                    }
                    _ => self.error(
                        span,
                        format!("`{name}` is a {}, not a type", data.kind.describe()),
                    ),
                }
            }
            Res::Local(_) => self.error(span, "a local variable is not a type"),
            Res::SelfValue => self.error(span, "`self` is not a type"),
            Res::Err => self.ctxt.tcx().error(),
        }
    }

    /// The lifetimes that `args` give the associated type `item`.
    fn item_regions(
        &mut self,
        owner: DefId,
        item: DefId,
        args: &[HirType],
        span: Span,
    ) -> Vec<GenericArg> {
        let count = self.ctxt.generics_of(item).lifetimes.len();
        let mut names = args.iter().filter_map(|arg| match arg.kind {
            TypeKind::Lifetime(name) => Some((arg.span, name)),
            _ => None,
        });
        (0..count)
            .map(|_| {
                let (span, name) = names.next().map_or((span, None), |(s, n)| (s, Some(n)));
                GenericArg::Region(self.region(owner, span, name))
            })
            .collect()
    }

    /// `<Self as Trait>::name` with the lifetimes `own`, in the impl that defines it as `id`.
    fn item_of_impl(&self, id: DefId, name: Symbol, own: &[GenericArg]) -> Option<Ty> {
        let reference = self.ctxt.impl_trait_ref(self.ctxt.pkg().def(id).parent?)?;
        let mut args = vec![GenericArg::Ty(reference.self_ty)];
        args.extend(reference.substs.0.iter().copied());
        args.extend_from_slice(own);
        Some(self.ctxt.tcx().intern(TyKind::Projection {
            trait_: reference.trait_,
            substs: Substs::new(args),
            name,
        }))
    }

    /// The type an associated type names in the impl that defines it.
    ///
    /// `Self::Output` inside `impl Add for X` is the `type Output = …` of that
    /// same impl; a trait's own body has no value to give, which is `E0701`.
    fn projection(
        &mut self,
        owner: DefId,
        id: DefId,
        args: &[HirType],
        span: Span,
        base: Option<Ty>,
    ) -> Ty {
        let data = self.ctxt.pkg().def(id);
        let name = data.name;
        let impl_owned = data
            .parent
            .is_some_and(|parent| self.ctxt.pkg().def(parent).kind == DefKind::Impl);
        if base.is_none() {
            if let Some(ty) = self.super_assoc(owner, id, args, span) {
                return ty;
            }
        }
        if impl_owned {
            if let Some(ItemKind::TypeAlias(alias)) = self.ctxt.pkg().item(id) {
                if let Some(ty) = alias.ty.clone() {
                    if self.stack.contains(&id) {
                        return self.error(span, format!("`{name}` is defined in terms of itself"));
                    }
                    self.stack.push(id);
                    let ty = self.ty(id, &ty);
                    self.stack.pop();
                    let mut own = OwnLifetimes {
                        above: self.ctxt.lifetimes_above(data.parent),
                        regions: self.item_regions(owner, id, args, span),
                    };
                    // One left out would be read as the callable's own in there.
                    if own.regions.contains(&GenericArg::Region(Region::Erased))
                        && own.inside_callable(self.ctxt, ty)
                    {
                        if let Some(item) = self.item_of_impl(id, name, &own.regions) {
                            return item;
                        }
                    }
                    return own.fold_ty(self.ctxt.tcx(), ty);
                }
            }
        }
        // An associated type reached through a type parameter or a trait: v0.1
        // has no projection type, so it is an opaque parameter, one per
        // definition, in an index range apart from the generics.
        let trait_ = data
            .parent
            .filter(|&parent| self.ctxt.pkg().def(parent).kind == DefKind::Trait);
        // A trait-owned associated type reached through a type parameter
        // (`I::Item` with `I: Iterator`) is a projection, which normalization
        // decides once `I` is known.
        if let Some(trait_) = trait_ {
            // `J::It` of a trait with no parameters needs no bound
            // lowered yet (a where-clause's `K: I<It = J::It>`).
            let generics = self.ctxt.generics_of(trait_);
            if let Some(base) =
                base.filter(|_| generics.params.is_empty() && generics.lifetimes.is_empty())
            {
                let mut substs = vec![GenericArg::Ty(base)];
                substs.extend(self.item_regions(owner, id, args, span));
                return self.ctxt.tcx().intern(TyKind::Projection {
                    trait_,
                    substs: Substs::new(substs),
                    name,
                });
            }
            let bound = (self.param_bound(owner, trait_, base))
                .or_else(|| self.declared_bound(owner, trait_, base?));
            if let Some(bound) = bound {
                let mut substs = vec![GenericArg::Ty(bound.self_ty)];
                substs.extend(bound.substs.0.iter().copied());
                substs.extend(self.item_regions(owner, id, args, span));
                return self.ctxt.tcx().intern(TyKind::Projection {
                    trait_,
                    substs: Substs::new(substs),
                    name,
                });
            }
            // `type IntoIter: Iterator<Item = Self::Item>`, lowered with the
            // trait as owner.
            if owner == trait_ {
                let tcx = self.ctxt.tcx();
                let mut substs = vec![GenericArg::Ty(self.trait_self(trait_))];
                substs.extend(self.ctxt.generics_of(trait_).identity(tcx).0);
                substs.extend(self.item_regions(owner, id, args, span));
                return tcx.intern(TyKind::Projection {
                    trait_,
                    substs: Substs::new(substs),
                    name,
                });
            }
        }
        let position = trait_.map_or(0, |trait_| {
            let mut position = 0;
            for child in self.ctxt.pkg().children(trait_) {
                if *child == id {
                    break;
                }
                if self.ctxt.pkg().def(*child).kind == DefKind::AssocType {
                    position += 1;
                }
            }
            position
        });
        self.ctxt
            .tcx()
            .intern(TyKind::Param(ASSOC_PARAM_BASE + position, name))
    }

    /// [`Self::param_bound`] read from the where-clauses as written, for one of them that is
    /// lowered before all are: `F: FnOnce(S::Response) -> T` beside `S: Service<R>`.
    fn declared_bound(&mut self, owner: DefId, trait_: DefId, base: Ty) -> Option<TraitRef> {
        if self.declaring {
            return None;
        }
        let pkg = self.ctxt.pkg();
        let mut found = None;
        let mut current = Some(owner);
        while let Some(id) = current {
            let where_: &[WhereBound] = match pkg.item(id) {
                Some(ItemKind::Fn(sig)) => &sig.where_,
                Some(ItemKind::Impl(def)) => &def.where_,
                Some(
                    ItemKind::Struct(StructDef { where_, .. })
                    | ItemKind::Enum(EnumDef { where_, .. }),
                ) => where_,
                _ => &[],
            };
            for bound in where_.iter().filter(|bound| bound.proj.is_none()) {
                for reference in bound.traits.iter().filter(|r| r.trait_ == trait_) {
                    // What is wrong in it is reported where it is lowered itself.
                    let mut unheard = ErrorSink::new();
                    let mut lower = Lowerer::new(self.ctxt, &mut unheard);
                    lower.declaring = true;
                    if lower.bound_self_ty(id, bound) != Some(base) {
                        continue;
                    }
                    if found.is_some() {
                        return None;
                    }
                    found = Some(lower.trait_ref(id, reference, base));
                }
            }
            current = pkg.scope_parent(id);
        }
        found
    }

    /// The trait of the impl `imp`, read from its header where that is not lowered yet.
    fn impl_trait(&mut self, imp: DefId) -> Option<TraitRef> {
        if let Some(own) = self.ctxt.impl_trait_ref(imp) {
            return Some(own.clone());
        }
        if let Some(own) = self.ctxt.headers().get(&imp) {
            return own.clone();
        }
        let Some(ItemKind::Impl(def)) = self.ctxt.pkg().item(imp) else {
            return None;
        };
        // `Self::Out` in the header itself.
        self.ctxt.headers().insert(imp, None);
        // The header's own errors are reported where it is lowered.
        let mut sink = ErrorSink::new();
        let mut lower = Lowerer::new(self.ctxt, &mut sink);
        let self_ty = lower.ty(imp, &def.self_ty);
        let own = (def.trait_ref.as_ref()).map(|of| lower.trait_ref(imp, of, self_ty));
        self.ctxt.headers().insert(imp, own.clone());
        own
    }

    /// `Self::Out` in an impl, where `Out` is a supertrait's: the type that the
    /// supertrait's impl for `Self` gives it, or `<Self as Super>::Out` where the headers
    /// alone do not say which impl that is.
    fn super_assoc(
        &mut self,
        owner: DefId,
        assoc: DefId,
        args: &[HirType],
        span: Span,
    ) -> Option<Ty> {
        let pkg = self.ctxt.pkg();
        let tcx = self.ctxt.tcx();
        let mut above = std::iter::successors(Some(owner), |&id| pkg.def(id).parent);
        let imp = above.find(|&id| pkg.def(id).kind == DefKind::Impl)?;
        let trait_ = pkg.def(assoc).parent?;
        if pkg.def(trait_).kind != DefKind::Trait {
            return None;
        }
        let name = pkg.def(assoc).name;
        let own = self.impl_trait(imp)?;
        let supers = crate::check::elaborate(self.ctxt, vec![own.clone()]);
        let mut found = supers.iter().filter(|bound| bound.trait_ == trait_);
        let bound = found.next()?;
        if found.next().is_some() {
            let message = format!(
                "`{name}` is ambiguous: `{}` is a supertrait of `{}` more than once; write \
                 `<Self as {}<..>>::{name}`",
                pkg.def(trait_).name,
                pkg.def(own.trait_).name,
                pkg.def(trait_).name,
            );
            self.sink
                .emit(Diagnostic::error(codes::E0724, span, message));
            return Some(tcx.error());
        }
        let own = self.item_regions(owner, assoc, args, span);
        if let Some(ty) = (self.assoc_of_impl(bound, name, &own))
            .or_else(|| self.assoc_of_where(imp, bound, assoc))
        {
            return Some(ty);
        }
        let mut args = vec![GenericArg::Ty(bound.self_ty)];
        args.extend(bound.substs.0.iter().copied());
        args.extend(own);
        Some(tcx.intern(TyKind::Projection {
            trait_,
            substs: Substs::new(args),
            name,
        }))
    }

    /// The associated type `name` in the one impl whose header fits `bound`, for the
    /// type of `bound`, with the lifetimes `own` for its own. `None` where several do, for their bounds to choose, or for the
    /// parameters: at `X<T>` an impl for `X<u8>` may be the one meant.
    fn assoc_of_impl(&mut self, bound: &TraitRef, name: Symbol, own: &[GenericArg]) -> Option<Ty> {
        /// Each parameter, and a `dyn` that holds one, as a type that matches any.
        struct Open(bool);
        impl Folder for Open {
            fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
                match tcx.kind_ref(ty) {
                    TyKind::Param(..) | TyKind::Projection { .. } => {
                        self.0 = true;
                        tcx.error()
                    }
                    TyKind::Dyn(..) => {
                        let outer = std::mem::replace(&mut self.0, false);
                        let folded = shiba_types::fold_ty(self, tcx, ty);
                        let holds = std::mem::replace(&mut self.0, outer);
                        self.0 |= holds;
                        if holds {
                            tcx.error()
                        } else {
                            folded
                        }
                    }
                    _ => shiba_types::fold_ty(self, tcx, ty),
                }
            }
        }
        let pkg = self.ctxt.pkg();
        let tcx = self.ctxt.tcx();
        let open = Open(false).fold_trait_ref(tcx, bound.clone());
        let head = match *tcx.kind_ref(bound.self_ty) {
            TyKind::Adt(adt, _) => Some(adt),
            _ => None,
        };
        let mut found = None;
        for &imp in self.ctxt.written_impls(bound.trait_) {
            let Some(ItemKind::Impl(def)) = pkg.item(imp) else {
                continue;
            };
            // Another struct's or enum's.
            if let (Some(head), TypeKind::Res(Res::Def(of), _)) = (head, &def.self_ty.kind) {
                if *of != head && matches!(pkg.def(*of).kind, DefKind::Struct | DefKind::Enum) {
                    continue;
                }
            }
            let header = self.impl_trait(imp)?;
            let fits = self.header_at(imp, &header, &open).is_some();
            if fits && found.replace((imp, header)).is_some() {
                return None;
            }
        }
        let (imp, header) = found?;
        let types = self.header_at(imp, &header, bound)?;
        let types: Vec<Ty> = types.into_iter().collect::<Option<_>>()?;
        let item = (pkg.children(imp).iter().copied())
            .find(|&item| pkg.def(item).kind == DefKind::AssocType && pkg.def(item).name == name)?;
        let Some(ItemKind::TypeAlias(alias)) = pkg.item(item) else {
            return None;
        };
        if self.stack.contains(&item) {
            return None;
        }
        self.stack.push(item);
        let ty = self.ty(item, alias.ty.as_ref()?);
        self.stack.pop();
        // The lifetimes of `type Out<'x>` are numbered after the impl's.
        let mut args = self.instance(imp, &header, bound, &types);
        args.0.extend(own);
        Some(args.subst(tcx, ty))
    }

    /// The type that a where-clause of the impl `imp` binds `assoc` to for `bound`:
    /// `where X<T>: Super<Out = u8>`.
    fn assoc_of_where(&mut self, imp: DefId, bound: &TraitRef, assoc: DefId) -> Option<Ty> {
        let Some(ItemKind::Impl(def)) = self.ctxt.pkg().item(imp) else {
            return None;
        };
        // `Self: Super<Out = Self::Out>` says nothing.
        if self.stack.contains(&imp) {
            return None;
        }
        for clause in &def.where_ {
            for of in clause.traits.iter().filter(|of| of.trait_ == bound.trait_) {
                let Some(binding) = of.bindings.iter().find(|binding| binding.assoc == assoc)
                else {
                    continue;
                };
                // The clause's own errors are reported where it is lowered.
                let mut sink = ErrorSink::new();
                let mut lower = Lowerer::new(self.ctxt, &mut sink);
                lower.stack.clone_from(&self.stack);
                lower.stack.push(imp);
                let subject = match &clause.proj {
                    Some(ty) => lower.ty(imp, ty),
                    None if clause.self_ty => bound.self_ty,
                    None => {
                        let param = TypeKind::Res(Res::Def(clause.param), Vec::new());
                        let ty = HirType {
                            kind: param,
                            ..binding.ty.clone()
                        };
                        lower.ty(imp, &ty)
                    }
                };
                if subject == bound.self_ty && lower.trait_ref(imp, of, subject) == *bound {
                    return Some(lower.ty(imp, &binding.ty));
                }
            }
        }
        None
    }

    /// The impl's type parameters where its `header` matches `at`.
    fn header_at(&self, imp: DefId, header: &TraitRef, at: &TraitRef) -> Option<Vec<Option<Ty>>> {
        let mut types = vec![None; self.ctxt.generics_of(imp).params.len()];
        let matches = probe::match_ty(self.ctxt, header.self_ty, at.self_ty, &mut types)
            && header.substs.tys().count() == at.substs.tys().count()
            && (header.substs.tys().zip(at.substs.tys()))
                .all(|(of, ty)| probe::match_ty(self.ctxt, of, ty, &mut types));
        matches.then_some(types)
    }

    /// The arguments of the impl `imp` at `bound`, which its `header` matches with `types`
    /// for its type parameters: its lifetimes are those at the same places in `bound`.
    fn instance(&self, imp: DefId, header: &TraitRef, bound: &TraitRef, types: &[Ty]) -> Substs {
        /// A type's lifetimes in order.
        #[derive(Default)]
        struct Regions(Vec<Region>);
        impl Folder for Regions {
            fn fold_region(&mut self, _: &TyCtxt, region: Region) -> Region {
                self.0.push(region);
                region
            }
        }
        let tcx = self.ctxt.tcx();
        let lifetimes = self.ctxt.generics_of(imp).lifetimes.len();
        let args = |regions: &mut dyn Iterator<Item = Region>,
                    types: &mut dyn Iterator<Item = Ty>| {
            let mut args: Vec<GenericArg> = regions.map(GenericArg::Region).collect();
            args.extend(types.map(GenericArg::Ty));
            Substs::new(args)
        };
        // The types' own lifetimes are not the header's.
        let plain = args(
            &mut (0..lifetimes as u32).map(Region::Param),
            &mut types.iter().map(|&ty| shiba_types::erase_regions(tcx, ty)),
        );
        let mut of = Regions::default();
        of.fold_ty(tcx, plain.subst(tcx, header.self_ty));
        for arg in &header.substs.0 {
            match *arg {
                GenericArg::Ty(ty) => {
                    of.fold_ty(tcx, plain.subst(tcx, ty));
                }
                GenericArg::Region(region) => of.0.push(region),
            }
        }
        let mut at = Regions::default();
        at.fold_trait_ref(tcx, bound.clone());
        let mut regions = vec![Region::Erased; lifetimes];
        for (of, at) in of.0.into_iter().zip(at.0) {
            if let Region::Param(index) = of {
                if let Some(slot) = regions.get_mut(index as usize) {
                    *slot = at;
                }
            }
        }
        args(&mut regions.into_iter(), &mut types.iter().copied())
    }

    /// The one bound on `owner`'s parameters that names `trait_`, if exactly
    /// one does: `fn first<I: Iterator>` gives `<I as Iterator>::Item` for
    /// `I::Item`, and a trait's own `Self: Trait` gives `<Self as Trait>::Item`
    /// inside its body — the same projection a caller forms. Two parameters
    /// bounded by one trait are ambiguous and keep the opaque parameter.
    /// `base` (the `J` of `J::It`) narrows it to `J`'s bounds.
    fn param_bound(&self, owner: DefId, trait_: DefId, base: Option<Ty>) -> Option<TraitRef> {
        let mut found = None;
        for bound in crate::check::param_env(self.ctxt, owner) {
            if bound.trait_ != trait_ || base.is_some_and(|base| base != bound.self_ty) {
                continue;
            }
            if !matches!(self.ctxt.tcx().kind_ref(bound.self_ty), TyKind::Param(..)) {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some(bound);
        }
        found
    }

    fn prim(&self, prim: PrimTy) -> Ty {
        let tcx = self.ctxt.tcx();
        match prim {
            PrimTy::Int(int) => tcx.int(int_ty(int)),
            PrimTy::Uint(uint) => tcx.uint(uint_ty(uint)),
            PrimTy::Float(float) => tcx.float(float_ty(float)),
            PrimTy::Bool => tcx.bool(),
            PrimTy::Char => tcx.intern(TyKind::Char),
            PrimTy::Str => tcx.str(),
            PrimTy::Unit => tcx.unit(),
            PrimTy::Never => tcx.never(),
        }
    }

    /// The lifetime named in a type, `Erased` when none was written.
    pub(crate) fn region(&mut self, owner: DefId, span: Span, lifetime: Option<Symbol>) -> Region {
        let Some(name) = lifetime else {
            // A `static`/`const` item's type has no caller to elide
            // from, so an unwritten lifetime there is `'static` (rustc's rule:
            // `static X: &str` is `&'static str`). A function signature keeps
            // `Erased`, which is what makes `fn f(x: &str)` higher-ranked.
            return if self.elide_static {
                Region::Static
            } else {
                Region::Erased
            };
        };
        if name.as_str() == "static" {
            return Region::Static;
        }
        // `'_` asks for elision, in a signature as in an impl's self type; in
        // a `static`/`const` type it is the same `'static` an omitted one is.
        if name.as_str() == "_" {
            return if self.elide_static {
                Region::Static
            } else {
                Region::Erased
            };
        }
        if let Some(index) = self.lifetime_index(owner, name) {
            Region::Param(index)
        } else {
            let diag = Diagnostic::error(
                codes::E0701,
                span,
                format!("the lifetime `'{name}` is not declared here"),
            );
            self.sink.emit(diag);
            Region::Erased
        }
    }

    fn lifetime_index(&self, owner: DefId, name: Symbol) -> Option<u32> {
        let mut current = Some(owner);
        while let Some(id) = current {
            let parent = self.ctxt.pkg().scope_parent(id);
            if let Some(index) = self.ctxt.generics_of(id).lifetime_index(name) {
                // After the enclosing items' lifetimes, so a method's
                // `'b` is not its impl's `'a`.
                return Some(index + self.ctxt.lifetimes_above(parent));
            }
            current = parent;
        }
        None
    }

    /// The `Self` of the nearest impl or trait above `owner`.
    fn self_ty(&mut self, owner: DefId) -> Option<Ty> {
        let mut current = Some(owner);
        while let Some(id) = current {
            match self.ctxt.pkg().item(id) {
                Some(ItemKind::Impl(def)) => {
                    if self.stack.contains(&id) {
                        return None;
                    }
                    self.stack.push(id);
                    let ty = self.ty(id, &def.self_ty);
                    self.stack.pop();
                    return Some(ty);
                }
                Some(ItemKind::Trait(_)) => return Some(self.trait_self(id)),
                _ => current = self.ctxt.pkg().def(id).parent,
            }
        }
        None
    }

    /// The `Self` a trait's own items see, as its last type parameter.
    fn trait_self(&self, trait_: DefId) -> Ty {
        trait_self(self.ctxt, trait_)
    }

    /// Whether `trait_`, written with `args`, leaves out a lone `Rhs` that has no default.
    fn rhs_defaults(&self, trait_: DefId, args: &[HirType]) -> bool {
        let generics = self.ctxt.generics_of(trait_);
        let has_default = || {
            (crate::global::hir_generics(self.ctxt.pkg(), trait_))
                .is_some_and(|all| all.params.iter().any(|param| param.default.is_some()))
        };
        generics.params.len() == 1
            && generics.params[0].name.as_str() == "Rhs"
            && !args
                .iter()
                .any(|arg| !matches!(arg.kind, TypeKind::Lifetime(_)))
            && !has_default()
    }

    /// The arguments of one application of `def`, with `E0702` on a mismatch.
    fn instantiate(&mut self, owner: DefId, span: Span, def: DefId, args: &[HirType]) -> Substs {
        self.instantiate_with(owner, span, def, args, false, SelfFor::None)
    }

    /// `instantiate`, where a trait reference may leave out a defaulted `Rhs`
    /// and a default may name the trait's own `Self` (`self_ty`).
    fn instantiate_with(
        &mut self,
        owner: DefId,
        span: Span,
        def: DefId,
        args: &[HirType],
        trait_ref: bool,
        self_for: SelfFor,
    ) -> Substs {
        let generics = self.ctxt.generics_of(def);
        let expected = generics.params.len();
        let lifetimes = generics.lifetimes.len();
        // A written lifetime argument (`It<'a>`) fills a region slot; the
        // others fill the type slots.
        let mut regions = Vec::with_capacity(lifetimes);
        let mut types = Vec::with_capacity(args.len());
        for arg in args {
            match &arg.kind {
                TypeKind::Lifetime(name) => {
                    let region = self.region(owner, arg.span, Some(*name));
                    regions.push(region);
                }
                _ => types.push(arg),
            }
        }
        // A trailing parameter with a default may be left out (`ControlFlow<B>`).
        let defaults: Vec<Option<HirType>> = match crate::global::hir_generics(self.ctxt.pkg(), def)
        {
            Some(hir) => hir
                .params
                .iter()
                .map(|param| param.default.clone())
                .collect(),
            None => Vec::new(),
        };
        let defaulted = types.len() < expected
            && (types.len()..expected).all(|at| defaults.get(at).is_some_and(Option::is_some));
        if types.len() != expected && !defaulted && !(trait_ref && self.rhs_defaults(def, args)) {
            let plural = if expected == 1 { "" } else { "s" };
            let diag = Diagnostic::error(
                codes::E0702,
                span,
                format!(
                    "expected {expected} generic argument{plural}, found {}",
                    types.len()
                ),
            );
            self.sink.emit(diag);
        }
        if trait_ref && !regions.is_empty() && regions.len() != lifetimes {
            let plural = if lifetimes == 1 { "" } else { "s" };
            let message = format!(
                "expected {lifetimes} lifetime argument{plural}, found {}",
                regions.len()
            );
            self.sink
                .emit(Diagnostic::error(codes::E0702, span, message));
        }
        let mut substs = Vec::with_capacity(lifetimes + expected);
        for index in 0..lifetimes {
            let region = regions.get(index).copied().unwrap_or(Region::Erased);
            substs.push(GenericArg::Region(region));
        }
        for index in 0..expected {
            let ty = match types.get(index) {
                Some(arg) => self.generic_arg(owner, arg, generics.params[index].const_id()),
                None if defaulted => match defaults.get(index).and_then(Option::as_ref) {
                    Some(default) => {
                        // The default is written in `def`'s own
                        // declaration, so its lifetime parameters are `def`'s,
                        // not the use site's. It may name the parameters before
                        // it (`struct Q<T, F = fn() -> T>`), so it is
                        // substituted with the arguments already chosen.
                        let raw = self.ty(def, default);
                        // `trait Tr3<B = Self>` — the default's `Self`
                        // is the type the reference is written for. It is
                        // parked on a parameter no declaration has while the
                        // earlier arguments go in, so neither side's
                        // parameters are read as the other's.
                        let tcx = self.ctxt.tcx();
                        let hole = tcx.intern(TyKind::Param(u32::MAX, Symbol::intern("Self")));
                        let mut park = SelfParam {
                            index: expected as u32,
                            self_ty: hole,
                            inside: 0,
                        };
                        let parked = park.fold_ty(tcx, raw);
                        let names_self = parked != raw;
                        let earlier = Substs::new(substs.clone());
                        let lowered = shiba_types::subst_alias(tcx, &earlier, parked);
                        match self_for {
                            SelfFor::Ty(self_ty) if names_self => {
                                let mut fill = SelfParam {
                                    index: u32::MAX,
                                    self_ty,
                                    inside: 0,
                                };
                                fill.fold_ty(tcx, lowered)
                            }
                            SelfFor::Dyn if names_self => {
                                let name = generics.params[index].name;
                                let message = format!(
                                    "the type parameter `{name}` must be explicitly \
                                     specified: its default names `Self`, which a `dyn` \
                                     does not have"
                                );
                                self.sink
                                    .emit(Diagnostic::error(codes::E0702, span, message));
                                tcx.error()
                            }
                            _ => lowered,
                        }
                    }
                    None => self.ctxt.tcx().error(),
                },
                None => self.ctxt.tcx().error(),
            };
            substs.push(GenericArg::Ty(ty));
        }
        for arg in types.iter().skip(expected) {
            self.ty(owner, arg);
        }
        Substs::new(substs)
    }

    fn no_args(&mut self, owner: DefId, span: Span, args: &[HirType]) {
        let args: Vec<&HirType> = args
            .iter()
            .filter(|arg| !matches!(arg.kind, TypeKind::Lifetime(_)))
            .collect();
        if args.is_empty() {
            return;
        }
        let diag = Diagnostic::error(codes::E0702, span, "this type takes no generic arguments");
        self.sink.emit(diag);
        for arg in args {
            self.ty(owner, arg);
        }
    }

    /// Expand a type alias: its body with the arguments substituted in.
    fn alias(&mut self, id: DefId, substs: Substs, span: Span) -> Ty {
        if self.stack.contains(&id) {
            let name = self.ctxt.pkg().def(id).name;
            return self.error(span, format!("the type alias `{name}` refers to itself"));
        }
        let Some(ItemKind::TypeAlias(alias)) = self.ctxt.pkg().item(id) else {
            return self.error(span, "this definition is not a type alias");
        };
        let Some(body) = &alias.ty else {
            return self.error(span, "this type alias has no definition");
        };
        self.stack.push(id);
        let body_ty = self.ty(id, body);
        self.stack.pop();
        shiba_types::subst_alias(self.ctxt.tcx(), &substs, body_ty)
    }

    // ---- items ------------------------------------------------------------

    /// A struct or enum, with every field type lowered.
    pub(crate) fn adt(&mut self, id: DefId) -> AdtDef {
        let pkg = self.ctxt.pkg();
        let repr = Repr::of(self.ctxt.tcx(), &pkg.def(id).attrs);
        let name = pkg.def(id).name;
        match pkg.item(id) {
            Some(ItemKind::Struct(def)) => {
                let mut fields = Vec::with_capacity(def.fields.len());
                let reported = self.sink.len();
                for field in &def.fields {
                    fields.push(self.field(id, field));
                }
                if crate::derives::made_by_soa(pkg, id) {
                    self.sink.drop_repeats(reported);
                }
                let kind = match def.kind {
                    shiba_hir::StructKind::Named => VariantKind::Struct,
                    shiba_hir::StructKind::Tuple => VariantKind::Tuple,
                    shiba_hir::StructKind::Unit => VariantKind::Unit,
                };
                AdtDef {
                    kind: AdtKind::Struct(def.kind),
                    variants: vec![VariantDef {
                        def_id: id,
                        name,
                        kind,
                        fields,
                        discr: None,
                    }],
                    repr,
                }
            }
            Some(ItemKind::Enum(def)) => {
                let mut variants = Vec::with_capacity(def.variants.len());
                for variant in &def.variants {
                    let mut fields = Vec::with_capacity(variant.fields.len());
                    for field in &variant.fields {
                        fields.push(self.field(id, field));
                    }
                    variants.push(VariantDef {
                        def_id: variant.def_id,
                        name: variant.name,
                        kind: variant.kind,
                        fields,
                        discr: variant.discr,
                    });
                }
                AdtDef {
                    kind: AdtKind::Enum,
                    variants,
                    repr,
                }
            }
            _ => AdtDef {
                kind: AdtKind::Enum,
                variants: Vec::new(),
                repr,
            },
        }
    }

    fn field(&mut self, owner: DefId, field: &HirField) -> FieldDef {
        FieldDef {
            def_id: field.def_id,
            name: field.name,
            ty: self.ty(owner, &field.ty),
            vis: field.vis,
        }
    }

    /// A function's signature, and the bounds of each `impl Trait` in its
    /// return type.
    pub(crate) fn sig(&mut self, id: DefId, sig: &HirSig) -> (FnSig, Vec<OpaqueBounds>) {
        let mut inputs = Vec::with_capacity(sig.inputs.len());
        for input in &sig.inputs {
            inputs.push(self.ty(id, input));
        }
        if self.returns_opaque(id, sig) {
            // Every parameter in scope: an impl's too.
            let own = self.ctxt.generics_of(id).identity(self.ctxt.tcx());
            let regions = own
                .0
                .into_iter()
                .filter(|arg| matches!(arg, GenericArg::Region(_)));
            let tys = crate::check::chain_identity(self.ctxt, id).into_iter();
            self.slots = Some(Slots {
                owner: id,
                identity: Substs::new(regions.chain(tys.map(GenericArg::Ty)).collect()),
                found: Vec::new(),
            });
        }
        let output = self.ty(id, &sig.output);
        let found = self.slots.take().map_or_else(Vec::new, |slots| slots.found);
        // `type Second<A, B> = B`: nothing would decide the first.
        for (opaque, _, span) in &found {
            let mut stack = vec![output];
            let mut held = output.has_error(self.ctxt.tcx());
            while let Some(ty) = stack.pop() {
                held |= ty == *opaque;
                stack.extend(ty.walk(self.ctxt.tcx()));
            }
            if !held {
                self.error(
                    *span,
                    "the return type leaves this `impl Trait` out, so no value decides it",
                );
            }
        }
        let bounds = found
            .iter()
            .map(|(opaque, refs, _)| self.opaque_bounds(id, refs, *opaque))
            .collect();
        let sig = FnSig {
            inputs,
            output,
            is_unsafe: sig.is_unsafe,
            abi: sig.abi,
            has_self: sig.has_self,
        };
        (sig, bounds)
    }

    /// Whether `id` may return `impl Trait`, whose hidden type its body
    /// decides. A trait's method may only as its whole return type.
    fn returns_opaque(&self, id: DefId, sig: &HirSig) -> bool {
        let pkg = self.ctxt.pkg();
        let in_trait = pkg
            .def(id)
            .parent
            .is_some_and(|parent| pkg.def(parent).kind == DefKind::Trait);
        matches!(pkg.item(id), Some(ItemKind::Fn(_)))
            && (!in_trait || matches!(sig.output.kind, TypeKind::Impl(_)))
    }

    /// The bounds `-> impl A + B<Name = T>` puts on `opaque`.
    fn opaque_bounds(&mut self, id: DefId, refs: &[HirTraitRef], opaque: Ty) -> OpaqueBounds {
        let mut out = OpaqueBounds::default();
        for reference in refs {
            let bound = self.trait_ref(id, reference, opaque);
            self.bindings(id, reference, &bound, &mut out.bindings);
            out.traits.push(bound);
        }
        out
    }

    /// A trait applied to a type.
    pub(crate) fn trait_ref(
        &mut self,
        owner: DefId,
        reference: &HirTraitRef,
        self_ty: Ty,
    ) -> TraitRef {
        self.trait_ref_for(owner, reference, self_ty, false)
    }

    /// `trait_ref`; `in_dyn` when `self_ty` is a `dyn`'s placeholder `Self`.
    fn trait_ref_for(
        &mut self,
        owner: DefId,
        reference: &HirTraitRef,
        self_ty: Ty,
        in_dyn: bool,
    ) -> TraitRef {
        let self_for = if in_dyn {
            SelfFor::Dyn
        } else {
            SelfFor::Ty(self_ty)
        };
        let mut substs = self.instantiate_with(
            owner,
            reference.span,
            reference.trait_,
            &reference.args,
            true,
            self_for,
        );
        // `impl Add for P` is `impl Add<P> for P`: an operator trait's `Rhs`
        // is `Self` when it is not written.
        if self.rhs_defaults(reference.trait_, &reference.args) {
            substs = Substs::new(
                substs
                    .0
                    .iter()
                    .map(|arg| match arg {
                        GenericArg::Ty(_) => GenericArg::Ty(self_ty),
                        other @ GenericArg::Region(_) => *other,
                    })
                    .collect(),
            );
        }
        // `Fn(&'a T) -> &U`.
        if let (
            Some("Fn" | "FnMut" | "FnOnce"),
            [input, _],
            [GenericArg::Ty(taken), GenericArg::Ty(given)],
        ) = (
            self.ctxt.lang_name(reference.trait_),
            &reference.args[..],
            &substs.0[..],
        ) {
            let given = self.elided_result(owner, std::slice::from_ref(input), &[*taken], *given);
            substs = Substs::new(vec![GenericArg::Ty(*taken), GenericArg::Ty(given)]);
        }
        TraitRef {
            trait_: reference.trait_,
            self_ty,
            substs,
        }
    }

    /// The result of a `fn` type or an `Fn` bound with a lifetime for each one left out, where
    /// no parameter leaves one out: the only one that the parameters write, or `'static`. Here,
    /// as `Self` and other types may bring lifetimes that were not written.
    fn elided_result(&mut self, owner: DefId, inputs: &[HirType], taken: &[Ty], output: Ty) -> Ty {
        struct Written(Vec<Symbol>);
        impl<'hir> Visitor<'hir> for Written {
            fn walk_type(&mut self, ty: &'hir HirType) {
                match &ty.kind {
                    TypeKind::FnPtr(..) => return,
                    TypeKind::Lifetime(name)
                    | TypeKind::Ref(Some(name), ..)
                    | TypeKind::Dyn(_, Some(name)) => self.0.push(*name),
                    _ => {}
                }
                walk::ty(self, ty);
            }
        }
        struct Fill<'a, 'pkg> {
            ctxt: &'a GlobalCtxt<'pkg>,
            region: Region,
            left_out: bool,
        }
        impl Folder for Fill<'_, '_> {
            fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
                match tcx.kind_ref(ty) {
                    _ if !tcx.flags(ty).intersects(TyFlags::ERASED) => ty,
                    TyKind::FnPtr(..) => ty,
                    TyKind::Dyn(refs, bindings, region)
                        if refs.iter().any(|bound| {
                            matches!(
                                self.ctxt.lang_name(bound.trait_),
                                Some("Fn" | "FnMut" | "FnOnce")
                            )
                        }) =>
                    {
                        let region = self.fold_region(tcx, *region);
                        tcx.intern(TyKind::Dyn(refs.clone(), bindings.clone(), region))
                    }
                    _ => fold_ty(self, tcx, ty),
                }
            }

            fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
                if region != Region::Erased {
                    return region;
                }
                self.left_out = true;
                self.region
            }
        }
        let tcx = self.ctxt.tcx();
        if !tcx.flags(output).intersects(TyFlags::ERASED) {
            return output;
        }
        let mut result = Fill {
            ctxt: self.ctxt,
            region: Region::Erased,
            left_out: false,
        };
        for &ty in taken {
            result.fold_ty(tcx, ty);
        }
        if result.left_out {
            return output;
        }
        let mut written = Written(Vec::new());
        for input in inputs {
            written.walk_type(input);
        }
        let regions: Vec<Region> = (written.0.into_iter())
            .map(|name| self.region(owner, inputs[0].span, Some(name)))
            .collect();
        result.region = match regions[..] {
            [one, ref rest @ ..] if rest.iter().all(|&other| other == one) => one,
            _ => Region::Static,
        };
        result.fold_ty(tcx, output)
    }

    /// The where-clauses of a definition, as trait obligations: those on
    /// parameters, or (`proj`) those on projections (`I::Item: Debug`).
    pub(crate) fn where_clauses(
        &mut self,
        owner: DefId,
        bounds: &[WhereBound],
        proj: bool,
    ) -> Vec<TraitRef> {
        let mut out = Vec::new();
        for bound in bounds.iter().filter(|b| b.proj.is_some() == proj) {
            let self_ty = match self.bound_self_ty(owner, bound) {
                Some(ty) => ty,
                None => continue,
            };
            for reference in &bound.traits {
                let reference = self.trait_ref(owner, reference, self_ty);
                out.push(reference);
            }
        }
        out
    }

    /// What a where-clause bounds: the parameter, or for `where Self: Trait`
    /// the enclosing impl's or trait's own type.
    pub(crate) fn bound_self_ty(&mut self, owner: DefId, bound: &WhereBound) -> Option<Ty> {
        if let Some(proj) = &bound.proj {
            return Some(self.ty(owner, proj));
        }
        if bound.self_ty {
            return self.self_ty(owner);
        }
        let (_, index) = self.ctxt.param_owner(bound.param)?;
        let name = self.ctxt.pkg().def(bound.param).name;
        Some(self.ctxt.tcx().intern(TyKind::Param(index, name)))
    }

    /// Adds what `reference`, lowered to `bound`, binds.
    fn bindings(
        &mut self,
        owner: DefId,
        reference: &HirTraitRef,
        bound: &TraitRef,
        out: &mut Vec<Binding>,
    ) {
        for binding in &reference.bindings {
            out.push(Binding {
                bound: bound.clone(),
                assoc: binding.assoc,
                value: self.ty(owner, &binding.ty),
            });
        }
    }

    /// The `Name = Type` bindings of a definition's where-clauses:
    /// `D: Deref<Target = String>` gives `Target` as `String`.
    pub(crate) fn where_bindings(
        &mut self,
        owner: DefId,
        bounds: &[WhereBound],
        proj: bool,
    ) -> Vec<Binding> {
        let mut out = Vec::new();
        for bound in bounds.iter().filter(|b| b.proj.is_some() == proj) {
            let self_ty = match self.bound_self_ty(owner, bound) {
                Some(ty) => ty,
                None => continue,
            };
            for reference in bound.traits.iter().filter(|of| !of.bindings.is_empty()) {
                // `where_clauses` reports its errors.
                let mut sink = ErrorSink::new();
                let mut quiet = Lowerer::new(self.ctxt, &mut sink);
                quiet.stack.clone_from(&self.stack);
                let of = quiet.trait_ref(owner, reference, self_ty);
                self.bindings(owner, reference, &of, &mut out);
            }
        }
        out
    }

    /// The bounds `type Name: A + B` in a trait puts on `<Self as Trait>::Name`,
    /// and the associated types they bind (`Iterator<Item = u32>`).
    pub(crate) fn assoc_bounds(
        &mut self,
        id: DefId,
        refs: &[HirTraitRef],
    ) -> (Vec<TraitRef>, Vec<Binding>) {
        let pkg = self.ctxt.pkg();
        let Some(trait_) = pkg
            .def(id)
            .parent
            .filter(|&parent| pkg.def(parent).kind == DefKind::Trait)
        else {
            return (Vec::new(), Vec::new());
        };
        let tcx = self.ctxt.tcx();
        let mut args = vec![GenericArg::Ty(self.trait_self(trait_))];
        args.extend(self.ctxt.generics_of(trait_).identity(tcx).0);
        let self_ty = (self.ctxt).projection(trait_, args, pkg.def(id).name);
        let bounds: Vec<TraitRef> = refs
            .iter()
            .map(|reference| self.trait_ref(trait_, reference, self_ty))
            .collect();
        let mut bindings = Vec::new();
        for (reference, bound) in refs.iter().zip(&bounds) {
            self.bindings(trait_, reference, bound, &mut bindings);
        }
        (bounds, bindings)
    }

    /// A trait's supertraits, each applied to the trait's own `Self`,
    /// and the associated types they bind (`trait Num: Add<Output = Self>`).
    pub(crate) fn supertraits(
        &mut self,
        owner: DefId,
        refs: &[HirTraitRef],
    ) -> (Vec<TraitRef>, Vec<Binding>) {
        let self_ty = self.trait_self(owner);
        let mut out = Vec::with_capacity(refs.len());
        let mut bindings = Vec::new();
        for reference in refs {
            let bound = self.trait_ref(owner, reference, self_ty);
            self.bindings(owner, reference, &bound, &mut bindings);
            out.push(bound);
        }
        (out, bindings)
    }

    fn error(&mut self, span: Span, message: impl Into<String>) -> Ty {
        let diag = Diagnostic::error(codes::E0701, span, message);
        self.sink.emit(diag);
        self.ctxt.tcx().error()
    }
}

/// Whether `trait_` has the supertrait `wanted`, its own or through another.
fn has_supertrait(pkg: &shiba_hir::Package, trait_: DefId, wanted: DefId, depth: usize) -> bool {
    let Some(ItemKind::Trait(def)) = pkg.item(trait_) else {
        return false;
    };
    // A cycle is an error of its own.
    depth < 64
        && (def.supertraits.iter())
            .any(|of| of.trait_ == wanted || has_supertrait(pkg, of.trait_, wanted, depth + 1))
}

/// Puts `regions` in place of the lifetimes an impl's `type Item<'x> = ..` declares.
pub(crate) struct OwnLifetimes {
    pub(crate) above: u32,
    pub(crate) regions: Vec<GenericArg>,
}

impl OwnLifetimes {
    /// Whether one of them is inside a `fn` type or an `Fn` bound of `ty`.
    fn inside_callable(&self, ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
        let tcx = ctxt.tcx();
        let mut stack = vec![(ty, false)];
        let mut seen = rustc_hash::FxHashSet::default();
        while let Some((ty, inside)) = stack.pop() {
            if !tcx.flags(ty).intersects(TyFlags::RE_PARAM) || !seen.insert((ty, inside)) {
                continue;
            }
            let own = |region: &Region| matches!(region, Region::Param(at) if *at >= self.above);
            let named = |substs: &Substs| {
                (substs.0.iter())
                    .any(|arg| matches!(arg, GenericArg::Region(region) if own(region)))
            };
            let here = match tcx.kind_ref(ty) {
                TyKind::Ref(region, ..) => own(region),
                TyKind::Dyn(refs, _, region) => {
                    own(region) || refs.iter().any(|bound| named(&bound.substs))
                }
                TyKind::Adt(_, substs) | TyKind::Projection { substs, .. } => named(substs),
                _ => false,
            };
            if inside && here {
                return true;
            }
            let binds = match tcx.kind_ref(ty) {
                TyKind::FnPtr(..) => true,
                TyKind::Dyn(refs, ..) => refs.iter().any(|bound| {
                    matches!(
                        ctxt.lang_name(bound.trait_),
                        Some("Fn" | "FnMut" | "FnOnce")
                    )
                }),
                _ => false,
            };
            stack.extend(ty.walk(tcx).map(|part| (part, inside || binds)));
        }
        false
    }
}

impl OwnLifetimes {
    /// `ty` with them put in. One left out is of where the associated type stands.
    pub(crate) fn put(&self, tcx: &TyCtxt, ty: Ty) -> Ty {
        let args = (0..self.above).map(|index| GenericArg::Region(Region::Param(index)));
        let substs = Substs::new(args.chain(self.regions.iter().copied()).collect());
        shiba_types::subst_alias(tcx, &substs, ty)
    }
}

impl Folder for OwnLifetimes {
    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        match region {
            Region::Param(index) if index >= self.above => {
                match self.regions.get((index - self.above) as usize) {
                    Some(GenericArg::Region(own)) => *own,
                    _ => Region::Erased,
                }
            }
            _ => region,
        }
    }
}
