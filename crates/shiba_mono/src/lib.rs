//! Monomorphization, instance collection and type layouts.

mod copies;
mod instance;
mod layout;
mod mangle;
mod unwind;

pub use copies::{equal_copies, Copies, Copy as EqualCopy};
pub use instance::{
    body_types, closure_body_substs, collect_instances, collect_instances_keeping,
    collect_instances_lazy, collect_instances_with, collect_recording, dyn_cast_slot,
    env_reference, field_types, fn_trait_of, glue_inlines, has_attr, inline_hint, inline_kind,
    is_fat_pointer, is_fn_trait, is_unsize_ptr, is_upcast, normalize, points_at_code, public_roots,
    roots, roots_with, subst_body, upcast_slot, upcast_vtable_refs, vtable_methods, Elaborated,
    Inline, Instance, Provided, Recorded, Use, VTABLE_ALIGN, VTABLE_DROP, VTABLE_FIRST_METHOD,
    VTABLE_SIZE, WIDE_CONST,
};
pub use layout::{
    align_of, const_bytes, const_data_hash, frozen, growth, growth_of, is_sized, layout_of,
    pointer_size, size_of, static_writable, too_big, unwrapped, Abi, ConstData, Layout, Reloc,
    ScalarTy, VariantLayout, Variants,
};
pub use mangle::{
    cannot_unwind, generated, is_mangled, path, symbol, symbol_hashed, type_key, PANIC_FLAGS,
};
pub use shiba_typeck::raw_name;
pub use unwind::{c_may_unwind, may_unwind, Unwinds};

#[cfg(test)]
mod tests;
