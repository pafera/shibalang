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

/// Whether the parts of `ty` are inside a callable type: a `fn` pointer's or a `dyn Fn`'s.
#[must_use]
pub fn is_layer(tcx: &TyCtxt, ty: Ty) -> bool {
    match tcx.kind_ref(ty) {
        TyKind::FnPtr(..) => true,
        TyKind::Dyn(refs, ..) => (refs.iter())
            .any(|one| matches!(tcx.def_name(one.trait_).as_str(), "Fn" | "FnMut" | "FnOnce")),
        _ => false,
    }
}

/// `ty`, put inside `by` callable types, with each [`Region::here`] that is outside of it
/// still outside of those.
#[must_use]
pub fn deepen(tcx: &TyCtxt, ty: Ty, by: u32) -> Ty {
    struct Deepen {
        by: u32,
        inside: u32,
    }
    impl Folder for Deepen {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            if !tcx.flags(ty).intersects(TyFlags::NAMED) {
                return ty;
            }
            if !is_layer(tcx, ty) {
                return fold_ty(self, tcx, ty);
            }
            // How long a `dyn Fn` lasts is not inside it.
            let own = match *tcx.kind_ref(ty) {
                TyKind::Dyn(_, _, region) => Some(self.fold_region(tcx, region)),
                _ => None,
            };
            self.inside += 1;
            let out = fold_ty(self, tcx, ty);
            self.inside -= 1;
            with_own(tcx, out, own)
        }

        fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
            match region.here_level() {
                Some(level) if level > 0 && level >= self.inside => Region::here(level + self.by),
                _ => region,
            }
        }
    }
    if by == 0 {
        return ty;
    }
    Deepen { by, inside: 0 }.fold_ty(tcx, ty)
}

/// The `dyn` type `ty` with `own` for how long it lasts.
#[must_use]
pub fn with_own(tcx: &TyCtxt, ty: Ty, own: Option<Region>) -> Ty {
    match (own, tcx.kind_ref(ty)) {
        (Some(own), TyKind::Dyn(refs, bindings, region)) if own != *region => {
            tcx.intern(TyKind::Dyn(refs.clone(), bindings.clone(), own))
        }
        _ => ty,
    }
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

/// `ty` with one lifetime, `'static`, for all but those that a `fn` or `dyn` type takes any of.
/// An erased one inside such a type stands for any, so no other becomes that: `fn(&'a str)`
/// must not turn into `fn(&str)`.
pub fn fix_regions(tcx: &TyCtxt, ty: Ty) -> Ty {
    struct Fix {
        /// Inside a `fn` or `dyn` type.
        inside: bool,
    }
    impl Folder for Fix {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            let outside = !self.inside;
            let open = TyFlags::NAMED
                | if outside {
                    TyFlags::BARE
                } else {
                    TyFlags::EMPTY
                };
            if !tcx.flags(ty).intersects(open) {
                return ty;
            }
            let ty = match *tcx.kind_ref(ty) {
                // Its own lifetime is not inside it.
                TyKind::Dyn(ref refs, ref bindings, region) if outside => {
                    let region = self.fold_region(tcx, region);
                    tcx.intern(TyKind::Dyn(refs.clone(), bindings.clone(), region))
                }
                _ => ty,
            };
            self.inside |= matches!(tcx.kind_ref(ty), TyKind::FnPtr(..) | TyKind::Dyn(..));
            let folded = fold_ty(self, tcx, ty);
            self.inside &= !outside;
            folded
        }

        fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
            if self.inside && region == Region::Erased {
                region
            } else {
                Region::Static
            }
        }
    }
    Fix { inside: false }.fold_ty(tcx, ty)
}

/// [`fix_regions`] of each argument.
pub fn fix_args(tcx: &TyCtxt, mut substs: Substs) -> Substs {
    for arg in &mut substs.0 {
        *arg = match *arg {
            GenericArg::Ty(ty) => GenericArg::Ty(fix_regions(tcx, ty)),
            GenericArg::Region(_) => GenericArg::Region(Region::Static),
        };
    }
    substs
}

/// `ty`, a type alias's or a parameter's default, with the arguments put in. In
/// `fn(&str) -> Alias<T::O<'_>>` the lifetime is of that `fn` type, also when the alias has the
/// associated type in another.
#[must_use]
pub fn subst_alias(tcx: &TyCtxt, substs: &Substs, ty: Ty) -> Ty {
    let mut folder = SubstFolder::new(substs);
    folder.alias = true;
    folder.fold_ty(tcx, ty)
}

/// `ty`, as it is written outside, for a place inside of `by` callable types: a lifetime that an
/// associated type in it elides is out of them. One in a callable type of `ty` is of that one.
#[must_use]
pub fn put_in(tcx: &TyCtxt, ty: Ty, by: u32) -> Ty {
    struct Out {
        by: u32,
        in_item: bool,
    }
    impl Folder for Out {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            if (!self.in_item && !tcx.flags(ty).intersects(TyFlags::PROJECTION))
                || is_layer(tcx, ty)
            {
                return ty;
            }
            let outside = self.in_item;
            self.in_item |= matches!(tcx.kind_ref(ty), TyKind::Projection { .. });
            let out = fold_ty(self, tcx, ty);
            self.in_item = outside;
            out
        }

        fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
            if self.in_item && region == Region::Erased {
                Region::here(self.by)
            } else {
                region
            }
        }
    }
    if by == 0 {
        return ty;
    }
    let mut out = Out { by, in_item: false };
    out.fold_ty(tcx, deepen(tcx, ty, by))
}

/// Replaces each generic parameter with the argument written for it.
pub(crate) struct SubstFolder<'a> {
    substs: &'a Substs,
    /// How many callable types the place is inside of.
    inside: u32,
    /// Whether what an associated type elides in an argument is of where that is written.
    alias: bool,
    /// In an associated type's argument.
    in_item: bool,
}

impl<'a> SubstFolder<'a> {
    pub(crate) fn new(substs: &'a Substs) -> SubstFolder<'a> {
        SubstFolder {
            substs,
            inside: 0,
            alias: false,
            in_item: false,
        }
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
                return if self.alias {
                    put_in(tcx, argument, self.inside)
                } else {
                    deepen(tcx, argument, self.inside)
                };
            }
        }
        if !is_layer(tcx, ty) {
            let outside = self.in_item;
            self.in_item |= matches!(tcx.kind_ref(ty), TyKind::Projection { .. });
            let out = fold_ty(self, tcx, ty);
            self.in_item = outside;
            return out;
        }
        let own = match *tcx.kind_ref(ty) {
            TyKind::Dyn(_, _, region) => Some(self.fold_region(tcx, region)),
            _ => None,
        };
        self.inside += 1;
        let out = fold_ty(self, tcx, ty);
        self.inside -= 1;
        with_own(tcx, out, own)
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        if let Region::Param(index) = region {
            if let Some(argument) = self.substs.region(index as usize) {
                return match argument.here_level() {
                    Some(level) if level > 0 => Region::here(level + self.inside),
                    // `Alias<'_>`.
                    _ if argument == Region::Erased
                        && self.alias
                        && self.in_item
                        && self.inside > 0 =>
                    {
                        Region::here(self.inside)
                    }
                    _ => argument,
                };
            }
        }
        region
    }
}
