//! Rebuilding a type bottom-up, one part at a time.

use crate::{GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

/// Rewrites a type bottom-up. Every method has a default that recurses, so an
/// override can intercept one node and still descend through the rest.
pub trait Folder {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        fold_ty(self, tcx, ty)
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        region
    }

    fn fold_substs(&mut self, tcx: &TyCtxt, substs: Substs) -> Substs {
        fold_substs(self, tcx, substs)
    }

    fn fold_trait_ref(&mut self, tcx: &TyCtxt, reference: TraitRef) -> TraitRef {
        fold_trait_ref(self, tcx, reference)
    }
}

/// Rebuild `ty` with each part folded by `folder`.
pub fn fold_ty<F: Folder + ?Sized>(folder: &mut F, tcx: &TyCtxt, ty: Ty) -> Ty {
    let kind = match tcx.kind_ref(ty) {
        TyKind::Adt(id, substs) => TyKind::Adt(*id, folder.fold_substs(tcx, substs.clone())),
        TyKind::Tuple(items) => TyKind::Tuple(fold_tys(folder, tcx, items)),
        TyKind::Array(inner, len) => {
            TyKind::Array(folder.fold_ty(tcx, *inner), folder.fold_ty(tcx, *len))
        }
        TyKind::Slice(inner) => TyKind::Slice(folder.fold_ty(tcx, *inner)),
        TyKind::Ref(region, mutability, inner) => TyKind::Ref(
            folder.fold_region(tcx, *region),
            *mutability,
            folder.fold_ty(tcx, *inner),
        ),
        TyKind::Ptr(mutability, inner) => TyKind::Ptr(*mutability, folder.fold_ty(tcx, *inner)),
        TyKind::FnPtr(inputs, output) => {
            TyKind::FnPtr(fold_tys(folder, tcx, inputs), folder.fold_ty(tcx, *output))
        }
        TyKind::FnDef(id, substs) => TyKind::FnDef(*id, folder.fold_substs(tcx, substs.clone())),
        TyKind::Closure(id, substs) => {
            TyKind::Closure(*id, folder.fold_substs(tcx, substs.clone()))
        }
        TyKind::Opaque(id, index, substs) => {
            TyKind::Opaque(*id, *index, folder.fold_substs(tcx, substs.clone()))
        }
        TyKind::Projection {
            trait_,
            substs,
            name,
        } => TyKind::Projection {
            trait_: *trait_,
            substs: folder.fold_substs(tcx, substs.clone()),
            name: *name,
        },
        // A `dyn`'s self type is its trait's `Self` placeholder, which would
        // otherwise be replaced by the `Self` of a trait being substituted.
        TyKind::Dyn(refs, bindings, region) => TyKind::Dyn(
            refs.iter()
                .map(|reference| TraitRef {
                    trait_: reference.trait_,
                    self_ty: reference.self_ty,
                    substs: folder.fold_substs(tcx, reference.substs.clone()),
                })
                .collect(),
            bindings
                .iter()
                .map(|&(assoc, value)| (assoc, folder.fold_ty(tcx, value)))
                .collect(),
            folder.fold_region(tcx, *region),
        ),
        _ => return ty,
    };
    tcx.intern(kind)
}

/// Rebuild a substitution list with each argument folded.
pub fn fold_substs<F: Folder + ?Sized>(folder: &mut F, tcx: &TyCtxt, substs: Substs) -> Substs {
    Substs(
        substs
            .0
            .into_iter()
            .map(|arg| match arg {
                GenericArg::Ty(ty) => GenericArg::Ty(folder.fold_ty(tcx, ty)),
                GenericArg::Region(region) => GenericArg::Region(folder.fold_region(tcx, region)),
            })
            .collect(),
    )
}

/// Rebuild a trait reference with its self type and arguments folded.
pub fn fold_trait_ref<F: Folder + ?Sized>(
    folder: &mut F,
    tcx: &TyCtxt,
    reference: TraitRef,
) -> TraitRef {
    TraitRef {
        trait_: reference.trait_,
        self_ty: folder.fold_ty(tcx, reference.self_ty),
        substs: folder.fold_substs(tcx, reference.substs),
    }
}

fn fold_tys<F: Folder + ?Sized>(folder: &mut F, tcx: &TyCtxt, tys: &[Ty]) -> Vec<Ty> {
    tys.iter().map(|&ty| folder.fold_ty(tcx, ty)).collect()
}

/// `ty` with every lifetime erased.
pub fn erase_regions(tcx: &TyCtxt, ty: Ty) -> Ty {
    struct Erase;
    impl Folder for Erase {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            // Nothing to erase: a type that has a part many times is long to look through.
            if tcx.flags(ty).intersects(TyFlags::REGION) {
                fold_ty(self, tcx, ty)
            } else {
                ty
            }
        }

        fn fold_region(&mut self, _tcx: &TyCtxt, _region: Region) -> Region {
            Region::Erased
        }
    }
    Erase.fold_ty(tcx, ty)
}

/// Replaces each generic parameter with the argument written for it.
pub(crate) struct SubstFolder<'a> {
    substs: &'a Substs,
}

impl<'a> SubstFolder<'a> {
    pub(crate) fn new(substs: &'a Substs) -> SubstFolder<'a> {
        SubstFolder { substs }
    }
}

impl Folder for SubstFolder<'_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        // Nothing to replace: the type comes back as it is.
        if !tcx.flags(ty).intersects(TyFlags::PARAM | TyFlags::RE_PARAM) {
            return ty;
        }
        if let TyKind::Param(index, _) = *tcx.kind_ref(ty) {
            if let Some(argument) = self.substs.ty(index as usize) {
                return argument;
            }
        }
        fold_ty(self, tcx, ty)
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        if let Region::Param(index) = region {
            if let Some(argument) = self.substs.region(index as usize) {
                return argument;
            }
        }
        region
    }
}
