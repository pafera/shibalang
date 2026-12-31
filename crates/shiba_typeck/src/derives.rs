//! The checks a derived impl needs beyond its body: `Copy` requires every
//! field to be `Copy` (E0502), a type parameter by the impl's where-clause,
//! and `Clone`, its supertrait, implemented too (E0504). `SoA` refuses a `Drop` (E0505).

use shiba_diag::{codes, Diagnostic, ErrorSink, Fix};
use shiba_hir::{DefId, DefKind};
use shiba_span::Span;
use shiba_types::{TraitRef, Ty, TyKind};

use crate::global::GlobalCtxt;
use crate::solve::is_copy_in;

/// Report every `impl Copy` whose self type has a field that is not `Copy`.
pub(crate) fn check(ctxt: &GlobalCtxt<'_>, sink: &mut ErrorSink) {
    let Some(copy_trait) = ctxt.pkg().iter_defs().find_map(|(id, data)| {
        (data.kind == DefKind::Trait && data.name.as_str() == "Copy").then_some(id)
    }) else {
        return;
    };
    for &impl_ in ctxt.impls_of_trait(copy_trait) {
        let Some(trait_ref) = ctxt.impl_trait_ref(impl_) else {
            continue;
        };
        let tcx = ctxt.tcx();
        let TyKind::Adt(def, substs) = tcx.kind(trait_ref.self_ty) else {
            continue;
        };
        let Some(adt) = ctxt.adt_def(def) else {
            continue;
        };
        let name = ctxt.pkg().def(def).name.as_str().to_string();
        let clone = crate::probe::named(ctxt, "Clone", DefKind::Trait);
        if clone.is_some_and(|clone| ctxt.impls_of_trait_for(clone, def).is_empty()) {
            sink.emit(missing_clone(ctxt, impl_, def, &name));
        }
        // Rust's E0184: `Drop` runs once per value, which a copy would
        // duplicate.
        if let Some(drop) = ctxt
            .lang_item("Drop")
            .and_then(|drop| ctxt.impls_of_trait_for(drop, def).first().copied())
        {
            sink.emit(
                Diagnostic::error(
                    codes::E0502,
                    ctxt.pkg().def(impl_).span,
                    format!("the trait `Copy` cannot be implemented for `{name}`: it has a destructor"),
                )
                .with_span(ctxt.pkg().def(drop).span, "`Drop` is implemented here")
                .with_extra("note", "a copy would run `drop` once per copy; remove `Copy` (keep `Clone`), or the `Drop` impl"),
            );
            continue;
        }
        for variant in &adt.variants {
            for field in &variant.fields {
                let ty = ctxt.field_ty(field, &substs);
                if copy_under(ctxt, ty, ctxt.predicates_of(impl_), copy_trait) {
                    continue;
                }
                let field = field.name.as_str();
                sink.emit(Diagnostic::error(
                    codes::E0502,
                    ctxt.pkg().def(impl_).span,
                    format!(
                        "`{name}` cannot be `Copy`: `{field}` has type `{}`, which is not `Copy`",
                        ty.display(tcx)
                    ),
                ));
            }
        }
    }
}

/// Whether `#[derive(SoA)]` made the struct `id`: its fields have the place of their types.
/// Those are copied from a struct that has the errors of them already.
pub(crate) fn made_by_soa(pkg: &shiba_hir::Package, id: DefId) -> bool {
    let Some(shiba_hir::ItemKind::Struct(def)) = pkg.item(id) else {
        return false;
    };
    def.kind == shiba_hir::StructKind::Named
        && (def.fields.first()).is_some_and(|field| pkg.def(field.def_id).span == field.ty.span)
}

/// Where the struct `id` derives `SoA`.
pub(crate) fn derives_soa(pkg: &shiba_hir::Package, id: DefId) -> Option<Span> {
    (pkg.def(id).attrs.iter())
        .filter(|attr| attr.name.name.as_str() == "derive")
        .flat_map(|attr| &attr.args)
        .find(|arg| arg.name.name.as_str() == "SoA")
        .map(|arg| arg.span)
}

/// `E0505`: `Drop` for a struct with `#[derive(SoA)]`, whose fields are moved apart.
pub(crate) fn check_soa(ctxt: &GlobalCtxt<'_>, sink: &mut ErrorSink) {
    let Some(drop) = ctxt.lang_item("Drop") else {
        return;
    };
    for &impl_ in ctxt.impls_of_trait(drop) {
        let Some(trait_ref) = ctxt.impl_trait_ref(impl_) else {
            continue;
        };
        let TyKind::Adt(def, _) = ctxt.tcx().kind(trait_ref.self_ty) else {
            continue;
        };
        let data = ctxt.pkg().def(def);
        if let Some(place) = derives_soa(ctxt.pkg(), def) {
            let message = format!(
                "cannot derive `SoA` for `{}`: it implements `Drop`, so its fields cannot be moved \
                 apart",
                data.name.as_str()
            );
            sink.emit(
                Diagnostic::error(codes::E0505, place, message)
                    .with_span(ctxt.pkg().def(impl_).span, "`Drop` is implemented here"),
            );
        }
    }
}

/// `E0504`: `impl Copy` without `Clone`; a derived one gets `Clone` added to its list.
fn missing_clone(ctxt: &GlobalCtxt<'_>, impl_: DefId, def: DefId, name: &str) -> Diagnostic {
    let derived = ctxt
        .pkg()
        .def(def)
        .attrs
        .iter()
        .filter(|attr| attr.name.name.as_str() == "derive");
    let copy = derived
        .flat_map(|attr| &attr.args)
        .find(|arg| arg.name.name.as_str() == "Copy");
    let message = format!("`{name}` is `Copy` but not `Clone`, its supertrait");
    match copy {
        Some(arg) => {
            let at = Span {
                hi: arg.span.lo,
                ..arg.span
            };
            Diagnostic::error(
                codes::E0504,
                arg.span,
                format!("{message}; derive `Clone` too"),
            )
            .with_fix(Fix::insert(at, "Clone, "))
        }
        None => Diagnostic::error(
            codes::E0504,
            ctxt.pkg().def(impl_).span,
            format!("{message}; add `impl Clone for {name}`"),
        ),
    }
}

/// Whether `ty` is `Copy` where `bounds` hold: a type parameter is when the
/// impl's where-clause says so.
fn copy_under(ctxt: &GlobalCtxt<'_>, ty: Ty, bounds: &[TraitRef], copy_trait: DefId) -> bool {
    match ctxt.tcx().kind(ty) {
        TyKind::Param(..) => bounds
            .iter()
            .any(|bound| bound.trait_ == copy_trait && bound.self_ty == ty),
        TyKind::Tuple(items) => items
            .iter()
            .all(|&item| copy_under(ctxt, item, bounds, copy_trait)),
        TyKind::Array(item, _) => copy_under(ctxt, item, bounds, copy_trait),
        // `Option<I::Item>` under a derived `I::Item: Copy`.
        _ => {
            let copies: Vec<Ty> = (bounds.iter())
                .filter(|bound| bound.trait_ == copy_trait)
                .map(|bound| bound.self_ty)
                .collect();
            is_copy_in(ctxt, ty, &copies)
        }
    }
}
