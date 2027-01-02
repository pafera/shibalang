//! Interned types, substitutions and trait references.

mod ctxt;
mod display;
mod fold;
mod ty;

pub use ctxt::{type_bytes, Memo, TyCtxt, TyStore};
pub use display::{DisplayRegion, DisplaySubsts, DisplayTraitRef, DisplayTy};
pub use fold::{
    deepen, erase_regions, fix_args, fix_regions, fold_substs, fold_ty, is_layer, put_in,
    subst_alias, with_own, Folder,
};
pub use ty::{
    ConstKind, FloatTy, GenericArg, InferVar, IntTy, Layers, Region, RegionVar, Substs, TraitRef,
    Ty, TyFlags, TyKind, UintTy,
};

#[cfg(test)]
mod tests;
