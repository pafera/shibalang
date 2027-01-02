//! Type-level facts about a package, and the lifetime rules of SPEC §4.2.
//!
//! [`GlobalCtxt::build`] lowers every signature, field and where-clause of a
//! resolved [`shiba_hir::Package`] to [`shiba_types::Ty`] once; the queries on
//! [`GlobalCtxt`] answer from those tables. Inference and body checking build
//! on it, and [`Solver`] decides trait obligations from the impl list.

mod adt_where;
mod binding;
mod check;
mod const_cells;
mod consts;
mod derives;
mod discr;
mod exhaust;
mod export;
mod format;
mod global;
mod impl_outlives;
mod impls;
mod infer;
mod interp;
mod json_move;
mod len;
mod lifetime;
mod lower;
mod method_regions;
mod overlap;
mod probe;
mod sized;
mod solve;
mod unused;
mod variances;

pub use binding::Binding;
pub use check::{
    bindings_under, body_bindings, bound_substs, capture_path, closure_info_checked, complete_env,
    deep_env, elaborate, idiom_contract, late_bound, param_env, trait_where, typeck_body,
    upcast_refs, IdiomContract,
};
pub use consts::{
    eval_const, eval_const_at, eval_declared, eval_expr, has_value, is_open, is_scalar,
    may_fail_at, too_big_message, ConstError, ConstValue, LONG_STR,
};
pub use export::{body_digest, in_std, plain_items, raw_name};
pub use format::{parse_template, Align, Count, Format, Kind, Piece, Spec};
pub use global::{
    AdtDef, AdtKind, Detached, FieldDef, FnSig, GenericParam, Generics, GlobalCtxt, OpaqueBounds,
    Repr, StdGlobal, VariantDef,
};
pub use impls::{item_sources, lent_types, sources_in};
pub use infer::{
    CapturePlace, CaptureProj, ClosureKind, InferCtxt, MethodKind, MethodResolution, TypeckResults,
};
pub use lower::{assoc_params, trait_self};
pub use method_regions::{
    has_here, invariant as invariant_std, strengthens, unknown_region, INVARIANT_BY_NAME,
    OWNS_POINTEE,
};
pub use probe::match_ty;
pub use shiba_hir::{reading, Read, Reader, Reading};
pub use sized::{frozen, grows, type_size};
pub use solve::{
    copy_env_tys, copy_params, copy_static_regions, is_copy, is_copy_cx, is_copy_in, may_equal,
    no_end_message, object_methods, parts, same_trait, BuiltinImpl, CopyCx, ImplSource,
    SelectionError, Solver, DEPTH_LIMIT,
};
pub use variances::{Guess, Var, Variances};

#[cfg(test)]
mod tests;
