//! Module tree, name resolution and AST-to-HIR lowering.

pub mod attrs;
mod blocks;
pub mod cfg;
mod collect;
mod derive;
mod header;
pub mod include;
mod layout;
mod resolve;
mod rust_names;

pub use blocks::{body_declares_types, declares_impl, declares_types};
pub use collect::{collect, collect_borrowed, collect_laid_out, ModulePath};
pub use derive::{expand, expand_types, SOA_TYPES};
pub use layout::StdLayout;
pub use resolve::{
    default_threads, in_prelude, machine_memory, machine_sizing, resolve, resolve_again,
    resolve_from_std, resolve_recorded, sized, std_item_names, std_modules, Bound, Relowered,
    Resolved, Roots, Sizing, StdSnapshot,
};

/// The name of the `const` a variant's discriminant is: no source
/// text spells it.
const DISCRIMINANT: &str = "{discriminant}";

#[cfg(test)]
mod tests;
