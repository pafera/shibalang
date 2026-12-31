//! `E0727`: a struct or enum that holds itself by value has no finite size.

use rustc_hash::FxHashSet;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{DefId, DefKind, HirTraitRef, ItemKind, Package, WhereBound};
use shiba_span::Span;
use shiba_types::{GenericArg, Substs, Ty, TyKind};

use crate::binding::Binding;
use crate::global::{GlobalCtxt, Scope};

/// How many type nodes `ty` has, counting ADT arguments, tuple items and
/// array elements: a growing argument list means growing recursion.
pub fn type_size(tcx: &shiba_types::TyCtxt<'_>, ty: Ty) -> usize {
    1 + match tcx.kind(ty) {
        TyKind::Adt(_, substs) => substs.tys().map(|arg| type_size(tcx, arg)).sum(),
        TyKind::Tuple(items) => items.iter().map(|&item| type_size(tcx, item)).sum(),
        TyKind::Array(item, _) => type_size(tcx, item),
        _ => 0,
    }
}

/// Whether `def`, met with a type of `size`, recurses through growing arguments
/// (`W<T>` in `W<Vec<T>>`, or in `W<&T>`, whose size is the same). `path` holds the ADTs
/// around it. A few of one ADT are plain nesting: `Option<S>`, where `S` has an
/// `Option<Box<T>>`.
#[must_use]
pub fn grows(path: &[(DefId, usize)], def: DefId, size: usize, seen: usize) -> bool {
    // Two growing fields double the types at each step.
    size > 100_000
        || seen > 10_000
        || path.iter().filter(|&&(d, s)| d == def && s <= size).count() >= 32
}

/// Report every struct or enum that contains itself by value, once per cycle. Gives the fields
/// by which each one does, with a type that does not: the error type stands for what repeats.
pub(crate) fn check(
    ctxt: &GlobalCtxt<'_>,
    scope: Scope<'_>,
    sink: &mut ErrorSink,
) -> Vec<(DefId, DefId, Ty)> {
    let mut reported = FxHashSet::default();
    let mut endless = Vec::new();
    for (id, data) in scope.defs(ctxt.pkg()) {
        if !matches!(data.kind, DefKind::Struct | DefKind::Enum) {
            continue;
        }
        let Some(ty) = ctxt.type_of(id) else {
            continue;
        };
        let mut found = Search {
            ctxt,
            target: id,
            path: Vec::new(),
            sizes: Vec::new(),
            seen: FxHashSet::default(),
        };
        let known = reported.contains(&id);
        if !known && !found.adt_holds(ty) {
            continue;
        }
        let cycle = std::mem::take(&mut found.path);
        found.seen.clear();
        let fields = ctxt.adt_def(id).into_iter().flat_map(|adt| &adt.variants);
        for field in fields.flat_map(|variant| &variant.fields) {
            if found.reaches(field.ty) {
                endless.push((id, field.def_id, found.cut(field.ty)));
            }
        }
        if known {
            continue;
        }
        reported.extend(cycle);
        let name = data.name;
        sink.emit(Diagnostic::error(
            codes::E0727,
            data.span,
            format!(
                "recursive type `{name}` has infinite size; put the recursive field behind `Box`"
            ),
        ));
    }
    endless
}

struct Search<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    target: DefId,
    /// The ADTs entered so far; on success, the cycle back to `target`.
    path: Vec<DefId>,
    /// The ADTs of `path` with the size of the type entered.
    sizes: Vec<(DefId, usize)>,
    seen: FxHashSet<Ty>,
}

impl Search<'_, '_> {
    /// [`Self::holds`] from the start. What did not lead to `target` is not looked at again.
    fn reaches(&mut self, ty: Ty) -> bool {
        self.path.clear();
        self.sizes.clear();
        let before = self.seen.clone();
        let found = self.holds(ty);
        if found {
            self.seen = before;
        }
        found
    }

    /// `ty`, which holds `target`, with the error type for the smallest parts that do:
    /// `Option<{error}>` for `Option<S>`, so that the rest of a body is still checked.
    fn cut(&mut self, ty: Ty) -> Ty {
        let (tcx, target) = (self.ctxt.tcx(), self.target);
        let mut part = |ty: Ty| {
            if self.reaches(ty) {
                self.cut(ty)
            } else {
                ty
            }
        };
        match tcx.kind(ty) {
            TyKind::Tuple(items) => {
                let items = items.iter().map(|&item| part(item)).collect();
                tcx.intern(TyKind::Tuple(items))
            }
            TyKind::Array(item, len) => tcx.intern(TyKind::Array(part(item), len)),
            TyKind::Adt(def, substs) if def != target => {
                let mut any = false;
                let args = substs.0.iter().map(|arg| match arg {
                    GenericArg::Ty(ty) => {
                        let new = part(*ty);
                        any |= new != *ty;
                        GenericArg::Ty(new)
                    }
                    region @ GenericArg::Region(_) => *region,
                });
                let args = args.collect();
                if any {
                    tcx.intern(TyKind::Adt(def, Substs::new(args)))
                } else {
                    tcx.error()
                }
            }
            _ => tcx.error(),
        }
    }

    /// Whether `ty`, stored by value, contains `target`.
    fn holds(&mut self, ty: Ty) -> bool {
        let tcx = self.ctxt.tcx();
        match tcx.kind(ty) {
            TyKind::Tuple(items) => items.iter().any(|&item| self.holds(item)),
            TyKind::Array(item, _) => self.holds(item),
            TyKind::Adt(def, _) if def == self.target => true,
            TyKind::Adt(..) => self.adt_holds(ty),
            _ => false,
        }
    }

    /// As [`grows`], but a long way through types of one size is no growth yet: that of 40
    /// structs, each with an `Option` of the next.
    fn endless(&self, def: DefId, size: usize) -> bool {
        let met = |wanted: fn(&usize, &usize) -> bool| {
            let sizes = self.sizes.iter().filter(|(of, _)| *of == def);
            sizes.filter(|(_, met)| wanted(met, &size)).count()
        };
        size > 100_000 || self.seen.len() > 10_000 || met(usize::lt) >= 32 || met(usize::eq) >= 512
    }

    /// Whether a field of the ADT `ty` contains `target`.
    fn adt_holds(&mut self, ty: Ty) -> bool {
        let tcx = self.ctxt.tcx();
        let TyKind::Adt(def, substs) = tcx.kind(ty) else {
            return false;
        };
        // The infinite type is reported on its own, so this branch ends.
        let size = type_size(tcx, ty);
        if self.endless(def, size) || !self.seen.insert(ty) {
            return false;
        }
        let Some(adt) = self.ctxt.adt_def(def) else {
            return false;
        };
        self.path.push(def);
        self.sizes.push((def, size));
        for variant in &adt.variants {
            for field in &variant.fields {
                if self.holds(self.ctxt.field_ty(field, &substs)) {
                    return true;
                }
            }
        }
        self.path.pop();
        self.sizes.pop();
        false
    }
}

/// A type argument the language requires to be `Sized` is, as rustc's
/// implicit `T: Sized` on a type parameter does. This walks what no body owns:
/// every function's parameters and return type, and every struct or enum
/// field. A body's own types are checked where they are inferred
/// (`Checker::check_sized_args`).
pub(crate) fn sized_args(ctxt: &GlobalCtxt<'_>, scope: Scope<'_>, sink: &mut ErrorSink) {
    // Where a struct that `#[derive(SoA)]` made has said it: the others have the same types.
    let mut said = Vec::new();
    for (id, data) in scope.defs(ctxt.pkg()) {
        if let Some(sig) = ctxt.fn_sig(id) {
            for input in &sig.inputs {
                check_ty(ctxt, *input, data.span, sink);
            }
            check_ty(ctxt, sig.output, data.span, sink);
        }
        // A where-clause names types too: a bound's arguments
        // (`F: Fn(Vec<str>)`) and its `Name = Type` bindings (an
        // argument-position `x: impl Iterator<Item = Vec<str>>`, whose
        // anonymous parameter carries the bound).
        for reference in ctxt.predicates_of(id) {
            for arg in reference.substs.tys() {
                check_ty(ctxt, arg, data.span, sink);
            }
        }
        for binding in ctxt.own_bindings(id) {
            check_ty(ctxt, binding.value, data.span, sink);
            let mut written = trait_refs(ctxt.pkg(), id)
                .filter(|of| of.trait_ == binding.bound.trait_)
                .flat_map(|of| &of.bindings);
            let written = written.find(|written| written.assoc == binding.assoc);
            let span = written.map_or(data.span, |written| written.span);
            check_binding(ctxt, binding, span, sink);
        }
        // A `const`, `static` or associated const names a type too.
        if matches!(
            data.kind,
            DefKind::Const | DefKind::AssocConst | DefKind::Static
        ) {
            if let Some(ty) = ctxt.type_of(id) {
                check_ty(ctxt, ty, data.span, sink);
            }
        }
        let Some(adt) = ctxt.adt_def(id) else {
            continue;
        };
        let made = crate::derives::made_by_soa(ctxt.pkg(), id);
        if made && said.contains(&data.span) {
            continue;
        }
        let before = sink.len();
        for variant in &adt.variants {
            for field in &variant.fields {
                let span = ctxt.pkg().def(field.def_id).span;
                check_ty(ctxt, field.ty, span, sink);
            }
        }
        if made && sink.len() > before {
            said.push(data.span);
        }
    }
}

/// The bounds written in the where-clauses of `id`, and a trait's or associated type's own.
fn trait_refs(pkg: &Package, id: DefId) -> impl Iterator<Item = &HirTraitRef> {
    let (where_, own): (&[WhereBound], &[HirTraitRef]) = match pkg.item(id) {
        Some(ItemKind::Fn(sig) | ItemKind::ExternFn(sig)) => (&sig.where_, &[]),
        Some(ItemKind::Impl(def)) => (&def.where_, &[]),
        Some(ItemKind::Struct(def)) => (&def.where_, &[]),
        Some(ItemKind::Enum(def)) => (&def.where_, &[]),
        Some(ItemKind::Trait(def)) => (&def.where_, &def.supertraits),
        Some(ItemKind::TypeAlias(alias)) => (&[], &alias.bounds),
        _ => (&[], &[]),
    };
    where_.iter().flat_map(|bound| &bound.traits).chain(own)
}

/// A binding names one associated type. In `T: Mid<K, Out = u8>`, where `Mid<K>` has the
/// supertraits `Base<K>` and `Base<u8>`, it does not say whose `Out` is meant.
fn check_binding(ctxt: &GlobalCtxt<'_>, binding: &Binding, span: Span, sink: &mut ErrorSink) {
    if binding.reference(ctxt).is_some() {
        return;
    }
    let pkg = ctxt.pkg();
    let name = |id: DefId| pkg.def(id).name;
    let (assoc, trait_) = (name(binding.assoc), name(binding.bound.trait_));
    let Some(base) = pkg.def(binding.assoc).parent.map(name) else {
        return;
    };
    let message = format!(
        "associated type `{assoc}` is ambiguous in `{trait_}`: it has the supertrait `{base}` with different arguments; bind it in a bound of its own, `{base}<.., {assoc} = ..>`"
    );
    sink.emit(Diagnostic::error(codes::E0409, span, message));
}

/// [`sized_args`] for one type: every `Adt` in it whose head does not take
/// `T: ?Sized` needs its direct arguments to be `Sized`, and its arguments
/// are walked too (`Box<Vec<str>>` is legal only if the `Vec`'s is).
fn check_ty(ctxt: &GlobalCtxt<'_>, ty: Ty, span: shiba_span::Span, sink: &mut ErrorSink) {
    let tcx = ctxt.tcx();
    match tcx.kind(ty) {
        TyKind::Adt(def, substs) => {
            for (at, arg) in substs.tys().enumerate() {
                if unsized_ty(ctxt, arg) && !takes_unsized(ctxt, def, at, 0) {
                    sink.emit(Diagnostic::error(
                        codes::E0744,
                        span,
                        format!(
                            "`{}` does not implement `Sized`, so it cannot be the type argument of `{}`",
                            arg.display(tcx),
                            ty.display(tcx)
                        ),
                    ));
                    return;
                }
                check_ty(ctxt, arg, span, sink);
            }
        }
        TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) | TyKind::Slice(inner) => {
            check_ty(ctxt, inner, span, sink);
        }
        TyKind::Array(inner, _) => check_ty(ctxt, inner, span, sink),
        TyKind::Tuple(items) => {
            for &item in &items {
                check_ty(ctxt, item, span, sink);
            }
        }
        // `fn(Vec<str>)`: a `fn` pointer's signature is walked, but its own
        // arguments and result are not a `Sized` position — `fn(str)` and
        // `fn() -> str` are well-formed in rustc. Only what is inside them is
        // checked, so `fn(Vec<str>)` rejects for the `Vec<str>`.
        TyKind::FnPtr(inputs, output) => {
            for &input in inputs.iter().chain(std::iter::once(&output)) {
                check_ty(ctxt, input, span, sink);
            }
        }
        // `impl Iterator<Item = Vec<str>>`: an opaque type's type arguments are
        // walked, and the associated types its bounds bind too — a binding is a
        // `Sized` position, so `impl Iterator<Item = Vec<str>>` rejects where
        // `impl Iterator<Item = Box<str>>` accepts.
        TyKind::Opaque(def, index, substs) => {
            for arg in substs.tys() {
                check_ty(ctxt, arg, span, sink);
            }
            let bounds = ctxt.opaque_bounds(def, index, &substs);
            // `impl Fn() -> Vec<str>`: the result is the bound's own type
            // argument, not a `Name = Type` binding.
            for arg in bounds.args(tcx, ty) {
                check_ty(ctxt, arg, span, sink);
            }
            for binding in bounds.bindings {
                check_ty(ctxt, binding.value, span, sink);
                check_binding(ctxt, &binding, span, sink);
            }
        }
        // `dyn Iterator<Item = Vec<str>>`: the bounds' type arguments and the
        // associated types they bind are both walked — a binding is a `Sized`
        // position, so `dyn Tr<A = Vec<str>>` rejects.
        TyKind::Dyn(refs, bindings, _) => {
            for reference in refs {
                for arg in reference.substs.tys() {
                    check_ty(ctxt, arg, span, sink);
                }
            }
            for (_, value) in bindings {
                check_ty(ctxt, value, span, sink);
            }
        }
        _ => {}
    }
}

/// Whether `def`'s `at`th type argument may be unsized: a std pointer, or a
/// `?Sized` parameter that no field holds by value.
pub(crate) fn takes_unsized(ctxt: &GlobalCtxt<'_>, def: DefId, at: usize, depth: u8) -> bool {
    // `Weak` has no lang entry (as `lazy.rs` notes), so it is matched by name,
    // and only `std`'s.
    if crate::probe::is_unsize_ptr(ctxt, def)
        || ctxt.is_lang(def, "PhantomData")
        || (ctxt.tcx().def_name(def).as_str() == "Weak" && crate::export::in_std(ctxt, def))
    {
        return true;
    }
    let Some(adt) = ctxt.adt_def(def) else {
        return false;
    };
    let Some(param) = ctxt
        .generics_of(def)
        .params
        .iter()
        .filter(|p| !p.is_const)
        .nth(at)
    else {
        return false;
    };
    depth < 8
        && ctxt.relaxes_sized(param.def_id)
        && !adt
            .variants
            .iter()
            .flat_map(|variant| &variant.fields)
            .any(|field| by_value(ctxt, field.ty, param.name, depth + 1))
}

/// Whether `ty`'s own bytes hold the parameter `name`.
fn by_value(ctxt: &GlobalCtxt<'_>, ty: Ty, name: shiba_ast::Symbol, depth: u8) -> bool {
    match ctxt.tcx().kind(ty) {
        TyKind::Param(_, param) => param == name,
        TyKind::Tuple(items) => items.iter().any(|&item| by_value(ctxt, item, name, depth)),
        TyKind::Array(item, _) | TyKind::Slice(item) => by_value(ctxt, item, name, depth),
        TyKind::Adt(def, substs) => substs.tys().enumerate().any(|(at, arg)| {
            by_value(ctxt, arg, name, depth) && !takes_unsized(ctxt, def, at, depth)
        }),
        _ => false,
    }
}

/// Whether `ty` has no size known at compile time.
fn unsized_ty(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    matches!(
        ctxt.tcx().kind_ref(ty),
        TyKind::Str | TyKind::Slice(_) | TyKind::Dyn(..)
    )
}

/// Whether `ty` holds, in its own bytes, nothing a `&` may write: no
/// `std::cell` or `std::sync` type, and nothing whose fields are unknown.
#[must_use]
pub fn frozen(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    let tcx = ctxt.tcx();
    match tcx.kind_ref(ty) {
        TyKind::Int(_)
        | TyKind::Uint(_)
        | TyKind::Float(_)
        | TyKind::Bool
        | TyKind::Char
        | TyKind::Str
        | TyKind::Unit
        | TyKind::Never
        | TyKind::Ref(..)
        | TyKind::Ptr(..)
        | TyKind::FnPtr(..)
        | TyKind::FnDef(..) => true,
        TyKind::Tuple(tys) => tys.iter().all(|&ty| frozen(ctxt, ty)),
        TyKind::Array(ty, _) | TyKind::Slice(ty) => frozen(ctxt, *ty),
        // A closure is frozen when everything it captures is — a
        // capture-free one holds the empty environment, so `&fn() { 1 }` is a
        // promoted `'static` constant, as in Rust.
        TyKind::Closure(_, substs) => substs.ty(0).is_some_and(|env| frozen(ctxt, env)),
        TyKind::Adt(def, substs) => {
            let pkg = ctxt.pkg();
            let module = pkg
                .def(*def)
                .parent
                .map(|parent| pkg.def(parent).name.as_str());
            if matches!(module, Some("cell" | "sync" | "atomic")) {
                return false;
            }
            let Some(adt) = ctxt.adt_def(*def) else {
                return false;
            };
            adt.variants.iter().all(|variant| {
                variant
                    .fields
                    .iter()
                    .all(|field| frozen(ctxt, ctxt.field_ty(field, substs)))
            })
        }
        _ => false,
    }
}

/// Whether `ty` is clippy-frozen for W0010 even if it is not [`frozen`]:
/// clippy looks for an inline `UnsafeCell`, so a type whose interior
/// mutability lives behind a heap allocation (`Arc`/`Rc`/`Box`) is frozen —
/// a `const` holding one is still one value (the pointer is copied, the
/// allocation is shared), so no change through it is lost per use.
fn frozen_for_w0010(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    // A `cell`/`sync`/`atomic` ADT is never clippy-frozen, however it is
    // reached: check that before the structural walk, whose field walk
    // would otherwise find only the atomic's plain `usize` inside. The
    // heap pointers below are the exception (`Arc` lives in `std::sync`):
    // matched by lang-item identity first, never by name alone.
    if let TyKind::Adt(def, _) = ctxt.tcx().kind(ty) {
        let name = ctxt.tcx().def_name(def).as_str();
        if matches!(name, "Arc" | "Rc" | "Box") && ctxt.is_lang(def, name) {
            return true;
        }
        let pkg = ctxt.pkg();
        let module = pkg
            .def(def)
            .parent
            .map(|parent| pkg.def(parent).name.as_str());
        if matches!(module, Some("cell" | "sync" | "atomic")) {
            return false;
        }
    }
    if frozen(ctxt, ty) {
        return true;
    }
    match ctxt.tcx().kind(ty) {
        // Another error hides what it is.
        TyKind::Error => true,
        TyKind::Tuple(items) => items.iter().all(|&ty| frozen_for_w0010(ctxt, ty)),
        TyKind::Array(ty, _) | TyKind::Slice(ty) => frozen_for_w0010(ctxt, ty),
        TyKind::Adt(def, substs) => {
            let name = ctxt.tcx().def_name(def).as_str();
            // `Arc` lives in std::sync, so the module guard above must not
            // shadow it: matched by identity (lang item), never by name
            // alone, exactly as `probe::is_unsize_ptr` does.
            if matches!(name, "Arc" | "Rc" | "Box") && ctxt.is_lang(def, name) {
                return true;
            }
            let Some(adt) = ctxt.adt_def(def) else {
                return false;
            };
            adt.variants.iter().all(|variant| {
                variant
                    .fields
                    .iter()
                    .all(|field| frozen_for_w0010(ctxt, ctxt.field_ty(field, &substs)))
            })
        }
        _ => false,
    }
}

/// `W0010`: a `const` with interior mutability is a new copy at each
/// use, so a change through it is lost (clippy's
/// `declare_interior_mutable_const`).
pub(crate) fn interior_consts(ctxt: &GlobalCtxt<'_>, scope: Scope<'_>, sink: &mut ErrorSink) {
    for (id, _) in scope.defs(ctxt.pkg()) {
        interior_const(ctxt, id, sink);
    }
}

/// [`interior_consts`] for one definition.
pub(crate) fn interior_const(ctxt: &GlobalCtxt<'_>, id: DefId, sink: &mut ErrorSink) {
    let pkg = ctxt.pkg();
    let data = pkg.def(id);
    if !matches!(data.kind, DefKind::Const | DefKind::AssocConst)
        || data
            .parent
            .is_some_and(|parent| pkg.def(parent).kind == DefKind::Trait)
    {
        return;
    }
    let Some(ty) = ctxt.type_of(id) else {
        return;
    };
    if ty.has_params(ctxt.tcx()) || ty.has_error(ctxt.tcx()) || frozen_for_w0010(ctxt, ty) {
        return;
    }
    sink.emit(
        Diagnostic::warning(codes::W0010, data.span, "a `const` item should not be interior mutable")
            .with_extra(
                "note",
                "each use is a new copy, so a change through it is lost; make it a `static` to share one value",
            ),
    );
}
