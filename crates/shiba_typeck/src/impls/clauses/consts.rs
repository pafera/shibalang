//! The type of an impl's `const` against the trait's: `T::C` is read at the trait's.

use rustc_hash::FxHashMap;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{DefId, ItemKind};
use shiba_types::{Folder, GenericArg, Region, TraitRef, TyFlags};

use super::put::{Named, ToImpl};
use super::signature::{Own, Relation};
use super::Erase;
use crate::global::GlobalCtxt;
use crate::infer::InferCtxt;
use crate::solve::Solver;

/// `E0742` unless `item`, a const of the impl `id` for `reference`, has the type that the
/// trait's `wanted` has there, and `E0805` when it may not live as long.
pub(in crate::impls) fn check(
    ctxt: &GlobalCtxt<'_>,
    (id, wanted, item): (DefId, DefId, DefId),
    reference: &TraitRef,
    sink: &mut ErrorSink,
) {
    let tcx = ctxt.tcx();
    let (Some(want), Some(have)) = (ctxt.type_of(wanted), ctxt.type_of(item)) else {
        return;
    };
    // The trait's and the impl's parameters have the same numbers.
    let open = TyFlags::PARAM | TyFlags::RE_PARAM | TyFlags::PROJECTION | TyFlags::ERASED;
    if want == have && !tcx.flags(want).intersects(open) {
        return;
    }

    let env = crate::check::param_env(ctxt, id);
    let bindings = crate::check::body_bindings(ctxt, id);
    let mut to_impl = ToImpl {
        ctxt,
        reference,
        impl_id: id,
        impl_env: &env,
        impl_bindings: bindings.clone(),
        trait_own: ctxt.generics_of(reference.trait_).params.len() as u32,
        want_own: Vec::new(),
        own: Vec::new(),
    };
    // `impl<'a> L<'a> for X` is `L`'s `'a` in the impl.
    let of_trait = reference.substs.0.iter().filter_map(|arg| match arg {
        GenericArg::Region(region) => Some(*region),
        GenericArg::Ty(_) => None,
    });
    let want = to_impl.fold_ty(tcx, Own(of_trait.collect()).put(tcx, want));
    let infcx = InferCtxt::new(tcx);
    let closures = FxHashMap::default();
    let solver = Solver::new(ctxt, &infcx, &closures).with_bindings(&bindings);
    // `impl<I> Tr<I::Item> for S<I> where I: Iterator<Item = u8>`.
    let want = Named::put(ctxt, &solver, &env, want);
    let known = Named::put(ctxt, &solver, &env, have);
    if want == known || want.has_error(tcx) || known.has_error(tcx) {
        return;
    }

    let name = ctxt.pkg().def(item).name;
    let of_trait = ctxt.pkg().def(reference.trait_).name;
    let span = match ctxt.pkg().item(item) {
        Some(ItemKind::Const(constant)) => constant.ty.span,
        _ => ctxt.pkg().def(item).span,
    };
    if Erase.fold_ty(tcx, want) != Erase.fold_ty(tcx, known) {
        let message = format!(
            "`{name}` is `{}`, but the trait `{of_trait}` declares `{}`",
            have.display(tcx),
            want.display(tcx)
        );
        sink.emit(Diagnostic::error(codes::E0742, span, message));
        return;
    }

    let mut relation = Relation::new(ctxt);
    let own = (0..ctxt.lifetimes_above(Some(item))).map(Region::Param);
    relation.declare(item, item, &Own(own.collect()));
    let header = reference.substs.tys().chain([reference.self_ty]);
    relation.know(header.collect(), reference, &env);
    relation.gives(known, want);
    if !relation.holds() {
        let message = format!(
            "`{name}` is `{}`, which may not live as long as the trait `{of_trait}` promises",
            have.display(tcx),
        );
        sink.emit(
            Diagnostic::error(codes::E0805, span, message)
                .with_span(ctxt.pkg().def(wanted).span, "the trait declares it here"),
        );
    }
}
