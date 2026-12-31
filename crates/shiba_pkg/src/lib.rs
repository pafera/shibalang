//! Manifest, lockfile, dependency graph and build plan (SPEC §12).
//!
//! [`Manifest::parse`] reads one `shiba.toml`, [`resolve`] walks its path
//! dependencies, [`Lockfile`] records the result and [`BuildPlan`] turns it
//! into the units a build compiles.

pub mod bundle;
mod edit;
pub mod files;
pub mod git;
mod lockfile;
mod manifest;
pub mod out;
mod plan;
pub mod registry;
mod resolve;
mod resources;
pub mod semver;
mod solve;
mod windows;
mod windows_xml;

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
pub use resources::Resource;
pub use semver::{Version, VersionReq};
pub use windows::{
    check_icon, check_manifest, check_text, Fault, Windows, WindowsResources, ICON_ID,
};

#[cfg(test)]
mod git_lock_tests;
#[cfg(test)]
mod lock_tests;
#[cfg(test)]
mod tests;

/// `path` made physical, as a process's working directory is: symlinks
/// resolved, and on Windows without the `\\?\` prefix `canonicalize` adds
/// to a drive path (a diagnostic names `C:\x`, not `\\?\C:\x`).
pub fn physical(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let path = path.canonicalize()?;
    #[cfg(windows)]
    if let Some(plain) = path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        let drive = plain.as_bytes();
        if drive.len() >= 3 && drive[0].is_ascii_alphabetic() && &drive[1..3] == b":\\" {
            return Ok(std::path::PathBuf::from(plain));
        }
    }
    Ok(path)
}
