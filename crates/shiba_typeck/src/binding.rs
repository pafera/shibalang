//! What a bound says an associated type of its trait is: `T: Tab<i32, Key = u8>`.

use shiba_hir::DefId;
use shiba_types::{GenericArg, Region, Substs, TraitRef, Ty, TyCtxt};

use crate::global::GlobalCtxt;

/// `assoc` is `value` where `bound` holds. The bound's arguments belong to it: the `Key` of
/// `T: Tab<i32, Key = u8>` is not that of `T: Tab<String>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub bound: TraitRef,
    pub assoc: DefId,
    pub value: Ty,
}

impl Binding {
    #[must_use]
    pub fn subst(&self, tcx: &TyCtxt, substs: &Substs) -> Binding {
        let args = (self.bound.substs.0.iter()).map(|arg| match *arg {
            GenericArg::Ty(ty) => GenericArg::Ty(substs.subst(tcx, ty)),
            GenericArg::Region(Region::Param(index)) => {
                GenericArg::Region(substs.region(index as usize).unwrap_or(Region::Erased))
            }
            region @ GenericArg::Region(_) => region,
        });
        Binding {
            bound: TraitRef {
                trait_: self.bound.trait_,
                self_ty: substs.subst(tcx, self.bound.self_ty),
                substs: Substs::new(args.collect()),
            },
            assoc: self.assoc,
            value: substs.subst(tcx, self.value),
        }
    }

    /// The same, said of the type `self_ty`.
    #[must_use]
    pub fn of(&self, self_ty: Ty) -> Binding {
        let mut binding = self.clone();
        binding.bound.self_ty = self_ty;
        binding
    }

    /// The bound on the trait that declares the type, which may be a supertrait of the one
    /// written. `None` where that is a supertrait with several arguments: which one is
    /// meant is not said.
    #[must_use]
    pub fn reference(&self, ctxt: &GlobalCtxt<'_>) -> Option<TraitRef> {
        let trait_ = ctxt.pkg().def(self.assoc).parent?;
        if self.bound.trait_ == trait_ {
            return Some(self.bound.clone());
        }
        let mut all = crate::check::elaborate(ctxt, vec![self.bound.clone()])
            .into_iter()
            // Not one on `Self::Item`, which a trait can ask for as well.
            .filter(|bound| bound.trait_ == trait_ && bound.self_ty == self.bound.self_ty);
        let found = all.next()?;
        all.next().is_none().then_some(found)
    }
}
