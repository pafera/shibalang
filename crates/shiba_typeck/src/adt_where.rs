//! A struct's or enum's `where` clause holds wherever the type is
//! named outside a body, under that item's own bounds: rustc's
//! well-formedness check (E0277). A body's types are checked as they are
//! inferred (`Checker::register_adt_predicates`).

use rustc_hash::FxHashMap;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{DefId, DefKind};
use shiba_span::Span;
use shiba_types::{Folder, GenericArg, Substs, TraitRef, Ty, TyFlags, TyKind};

use crate::global::{GlobalCtxt, Scope};
use crate::impls::Erase;
use crate::infer::InferCtxt;
use crate::solve::{SelectionError, Solver};

pub(crate) fn check(ctxt: &GlobalCtxt<'_>, scope: Scope<'_>, sink: &mut ErrorSink) {
    let pkg = ctxt.pkg();
    for (id, data) in scope.defs(pkg) {
        let mut named: Vec<(Ty, Span)> = Vec::new();
        // A constructor's signature is its type's fields, checked below.
        let ctor = matches!(data.kind, DefKind::Struct | DefKind::Variant);
        if let Some(sig) = ctxt.fn_sig(id).filter(|_| !ctor) {
            named.extend(sig.inputs.iter().map(|&ty| (ty, data.span)));
            named.push((sig.output, data.span));
        }
        if data.kind == DefKind::Impl {
            named.extend(ctxt.type_of(id).map(|ty| (ty, data.span)));
            if let Some(reference) = ctxt.impl_trait_ref(id) {
                named.extend(reference.substs.tys().map(|ty| (ty, data.span)));
            }
        }
        // An impl's `type Item = Wrap<T>`.
        let in_impl = data
            .parent
            .is_some_and(|parent| pkg.def(parent).kind == DefKind::Impl);
        if matches!(
            data.kind,
            DefKind::Const | DefKind::Static | DefKind::AssocConst
        ) || (data.kind == DefKind::AssocType && in_impl)
        {
            named.extend(ctxt.type_of(id).map(|ty| (ty, data.span)));
        }
        // A field's `<I as Iterator>::Item` needs `I: Iterator`.
        let mut projected = Vec::new();
        if let Some(adt) = ctxt.adt_def(id) {
            for field in adt.variants.iter().flat_map(|variant| &variant.fields) {
                let span = pkg.def(field.def_id).span;
                named.push((field.ty, span));
                projections(ctxt, field.ty, span, &mut projected);
            }
        }
        // A bound names types too: `I: Iterator<Item = Wrap<T>>`,
        // `T: Into<Wrap<U>>`.
        for reference in ctxt.predicates_of(id) {
            named.push((reference.self_ty, data.span));
            named.extend(reference.substs.tys().map(|ty| (ty, data.span)));
        }
        named.extend((ctxt.own_bindings(id).iter()).map(|binding| (binding.value, data.span)));
        if named.is_empty() {
            continue;
        }
        let mut wanted = Vec::new();
        for (ty, span) in named {
            adt_bounds(ctxt, ty, span, &mut wanted);
        }
        if wanted.is_empty() && projected.is_empty() {
            continue;
        }
        let param_env = crate::check::param_env(ctxt, id);
        let infcx = InferCtxt::new(ctxt.tcx());
        let closures = FxHashMap::default();
        let bindings = crate::check::body_bindings(ctxt, id);
        let solver = Solver::new(ctxt, &infcx, &closures)
            .with_owner(id)
            .with_bindings(&bindings);
        for (adt, obligation, bindings, span) in wanted {
            if let Some(message) = unmet(
                ctxt,
                &solver,
                &infcx,
                adt,
                &obligation,
                &bindings,
                &param_env,
            ) {
                sink.emit(Diagnostic::error(codes::E0744, span, message));
            }
        }
        for (obligation, projection, span) in projected {
            if obligation.self_ty.has_error(ctxt.tcx()) {
                continue;
            }
            if matches!(
                solver.select(&obligation, &param_env),
                Err(SelectionError::NotImplemented)
            ) {
                let message = format!(
                    "`{}` does not implement `{}`, which the field's type `{}` requires",
                    obligation.self_ty.display(ctxt.tcx()),
                    obligation.display(ctxt.tcx()),
                    projection.display(ctxt.tcx()),
                );
                sink.emit(Diagnostic::error(codes::E0744, span, message));
            }
        }
    }
}

/// The trait each projection in `ty` needs its self type to implement.
fn projections(ctxt: &GlobalCtxt<'_>, ty: Ty, span: Span, out: &mut Vec<(TraitRef, Ty, Span)>) {
    let tcx = ctxt.tcx();
    if !tcx.flags(ty).intersects(TyFlags::PROJECTION) {
        return;
    }
    if let TyKind::Projection { trait_, substs, .. } = tcx.kind(ty) {
        if let Some(self_ty) = substs.ty(0) {
            out.push((
                TraitRef {
                    trait_,
                    self_ty,
                    substs: Substs::new(substs.0.iter().skip(1).copied().collect()),
                },
                ty,
                span,
            ));
        }
    }
    for child in ty.walk(tcx) {
        projections(ctxt, child, span, out);
    }
}

/// One `where` bound of an ADT at the arguments `ty` gives it: the ADT, the
/// obligation, the `Name = Type` bindings it carries, and where it is named.
type Wanted = (DefId, TraitRef, Vec<(DefId, Ty)>, Span);

/// Every ADT `ty` mentions, with its `where` clause at its arguments.
fn adt_bounds(ctxt: &GlobalCtxt<'_>, ty: Ty, span: Span, out: &mut Vec<Wanted>) {
    let tcx = ctxt.tcx();
    if let TyKind::Adt(def, substs) = tcx.kind(ty) {
        for (predicate, bindings) in instantiate(ctxt, def, &substs) {
            out.push((def, predicate, bindings, span));
        }
    }
    for child in ty.walk(tcx) {
        adt_bounds(ctxt, child, span, out);
    }
    // `impl Iterator<Item = Wrap<T>>`: what its bounds name.
    if let TyKind::Opaque(def, index, substs) = tcx.kind(ty) {
        let bounds = ctxt.opaque_bounds(def, index, &substs);
        for reference in &bounds.traits {
            for arg in reference.substs.tys() {
                adt_bounds(ctxt, arg, span, out);
            }
        }
        for binding in &bounds.bindings {
            adt_bounds(ctxt, binding.value, span, out);
        }
    }
}

/// `adt`'s predicates at `substs`, each with the bindings written on it.
pub(crate) fn instantiate(
    ctxt: &GlobalCtxt<'_>,
    adt: DefId,
    substs: &Substs,
) -> Vec<(TraitRef, Vec<(DefId, Ty)>)> {
    let predicates = ctxt.predicates_of(adt);
    if predicates.is_empty() {
        return Vec::new();
    }
    let tcx = ctxt.tcx();
    let bindings = ctxt.own_bindings(adt);
    let mut out = Vec::new();
    // A binding may be of a supertrait of the bound: `T: Sub<Key = u8>`.
    let declared: Vec<Option<TraitRef>> =
        (bindings.iter().map(|binding| binding.reference(ctxt))).collect();
    let mut predicates: Vec<&TraitRef> = predicates.iter().collect();
    for bound in declared.iter().flatten() {
        if !predicates.contains(&bound) {
            predicates.push(bound);
        }
    }
    for predicate in predicates {
        let reference = TraitRef {
            trait_: predicate.trait_,
            self_ty: substs.subst(tcx, predicate.self_ty),
            substs: Substs::new(
                (predicate.substs.tys())
                    .map(|ty| GenericArg::Ty(substs.subst(tcx, ty)))
                    .collect(),
            ),
        };
        let own = (bindings.iter().zip(&declared))
            .filter(|(_, bound)| bound.as_ref() == Some(predicate))
            .map(|(binding, _)| (binding.assoc, substs.subst(tcx, binding.value)))
            .collect();
        out.push((reference, own));
    }
    out
}

/// Why `obligation` (one of `adt`'s `where` bounds) fails under
/// `param_env`, or `None` when it holds or cannot be decided yet.
fn unmet(
    ctxt: &GlobalCtxt<'_>,
    solver: &Solver<'_, '_>,
    infcx: &InferCtxt<'_, '_>,
    adt: DefId,
    obligation: &TraitRef,
    bindings: &[(DefId, Ty)],
    param_env: &[TraitRef],
) -> Option<String> {
    let tcx = ctxt.tcx();
    if obligation.self_ty.has_error(tcx) {
        return None;
    }
    let name = ctxt.pkg().def(adt).name;
    let obligation = TraitRef {
        trait_: obligation.trait_,
        self_ty: solver.normalize(obligation.self_ty, param_env),
        substs: Substs::new(
            (obligation.substs.tys())
                .map(|ty| GenericArg::Ty(solver.normalize(ty, param_env)))
                .collect(),
        ),
    };
    if matches!(
        solver.select(&obligation, param_env),
        Err(SelectionError::NotImplemented)
    ) {
        return Some(format!(
            "`{}` does not implement `{}`, which `{name}`'s `where` clause requires",
            obligation.self_ty.display(tcx),
            obligation.display(tcx),
        ));
    }
    for &(assoc, value) in bindings {
        let assoc_name = ctxt.pkg().def(assoc).name;
        // A parameter's value is what its own bound binds, read by normalizing.
        let actual = solver
            .assoc_type_of(&obligation, assoc_name.as_str(), param_env)
            .unwrap_or_else(|| {
                let mut args = vec![GenericArg::Ty(obligation.self_ty)];
                args.extend(obligation.substs.0.iter().copied());
                ctxt.projection(obligation.trait_, args, assoc_name)
            });
        let actual = Erase.fold_ty(tcx, solver.normalize(actual, param_env));
        let value = Erase.fold_ty(tcx, solver.normalize(value, param_env));
        // Outside a body there is no later check to leave this to, so
        // a binding that still names a projection on either side is a
        // mismatch unless the two sides are the same projection (the bound
        // the item itself writes). `I: Iterator` with `I::Item` required to
        // be `&'a str` is rustc's E0271; the same `I::Item` on both sides
        // is the item's own where clause restated, and holds.
        let open = TyFlags::ERROR;
        let both_proj = tcx.flags(actual).intersects(TyFlags::PROJECTION)
            && tcx.flags(value).intersects(TyFlags::PROJECTION);
        let settled = !(tcx.flags(actual).intersects(open)
            || tcx.flags(value).intersects(open)
            || (both_proj && actual == value)
            || infcx.unify(actual, value));
        if settled {
            return Some(format!(
                "`{}` has `{assoc_name} = {}`, but `{name}`'s `where` clause requires `{}`",
                obligation.self_ty.display(tcx),
                actual.display(tcx),
                value.display(tcx),
            ));
        }
    }
    None
}
