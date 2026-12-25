//! Manifest, lockfile, dependency graph and build plan (SPEC §12).
//!
//! [`Manifest::parse`] reads one `shiba.toml`, [`resolve`] walks its path
//! dependencies, [`Lockfile`] records the result and [`BuildPlan`] turns it
//! into the units a build compiles.

mod edit;
pub mod git;
mod lockfile;
mod manifest;
mod plan;
pub mod registry;
mod resolve;
pub mod semver;

pub use edit::{
    add_c_dependency, add_path_dependency, add_registry_dependency, add_rust_dependency,
    remove_dependency, Added,
};
pub use lockfile::{
    checksum, replace_file, sync as sync_lockfile, LockedPackage, Lockfile, LOCKFILE,
};
pub use manifest::{
    is_reserved_mount, is_valid_name, BinTarget, CDep, DepSpec, Dependency, FFIDep, Manifest,
    PackageMeta, ProfileSpec, RustDep, MANIFEST,
};
pub use plan::{BuildPlan, Profile, ProfileName, Unit, UnitKind};
pub use resolve::{
    enable_features, resolve, resolve_in, resolve_with, Locked, Package, Pinned, ResolveOptions,
    Source,
};
pub use semver::{Version, VersionReq};

#[cfg(test)]
mod tests;
