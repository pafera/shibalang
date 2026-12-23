//! The units a build compiles, dependencies first.

use std::path::{Path, PathBuf};

use crate::resolve::Package;

/// The two profiles v0.1 defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileName {
    Debug,
    Release,
}

impl ProfileName {
    /// The name the manifest and the command line use.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ProfileName::Debug => "debug",
            ProfileName::Release => "release",
        }
    }

    /// The profile a name selects.
    #[must_use]
    pub fn parse(name: &str) -> Option<ProfileName> {
        match name {
            "debug" => Some(ProfileName::Debug),
            "release" => Some(ProfileName::Release),
            _ => None,
        }
    }
}

/// The settings one build uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    pub name: ProfileName,
    /// `0`-`3`.
    pub opt: u8,
    pub debug_assertions: bool,
}

impl Profile {
    /// The profile called `name`, with the manifest's overrides applied.
    #[must_use]
    pub fn of(name: ProfileName, packages: &[Package]) -> Profile {
        let mut profile = Profile {
            name,
            opt: match name {
                ProfileName::Debug => 0,
                ProfileName::Release => 3,
            },
            debug_assertions: matches!(name, ProfileName::Debug),
        };
        for package in packages {
            for spec in &package.manifest.profiles {
                if spec.name != name.as_str() {
                    continue;
                }
                if let Some(opt) = spec.opt {
                    profile.opt = opt;
                }
            }
        }
        profile
    }
}

/// What one unit produces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnitKind {
    /// A package's `src/lib.shiba`.
    Lib,
    /// A program, under the name it is built as.
    Bin(String),
    /// A test target.
    Test(String),
}

/// One compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// The package the unit compiles.
    pub package: String,
    /// The package's root directory.
    pub root: PathBuf,
    pub kind: UnitKind,
    pub profile: Profile,
    /// The units this one links against, as indices into the plan.
    pub deps: Vec<usize>,
}

/// The units of one build, in the order they can be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildPlan {
    pub units: Vec<Unit>,
    pub profile: Profile,
}

impl BuildPlan {
    /// Plan `packages`, which [`crate::resolve`] left in dependency order.
    #[must_use]
    pub fn new(packages: &[Package], profile: Profile) -> BuildPlan {
        let mut units: Vec<Unit> = Vec::new();
        // The lib unit of each package, once it has one.
        let mut libs: Vec<Option<usize>> = vec![None; packages.len()];
        for (index, package) in packages.iter().enumerate() {
            let name = package.manifest.package.name.clone();
            let root = package.root.clone();
            let mut lib_deps: Vec<usize> =
                package.deps.iter().filter_map(|&dep| libs[dep]).collect();
            lib_deps.sort_unstable();
            lib_deps.dedup();
            let has_lib = root.join("src/lib.shiba").is_file();
            if has_lib {
                libs[index] = Some(units.len());
                units.push(Unit {
                    package: name.clone(),
                    root: root.clone(),
                    kind: UnitKind::Lib,
                    profile,
                    deps: lib_deps.clone(),
                });
            }
            let mut bins: Vec<String> = Vec::new();
            if root.join("src/main.shiba").is_file() {
                bins.push(name.clone());
            }
            let mut extra = sources(&root.join("src/bin"));
            extra.sort();
            bins.extend(extra);
            let mut targets: Vec<UnitKind> = Vec::new();
            for bin in &bins {
                targets.push(UnitKind::Bin(bin.clone()));
            }
            if has_lib {
                targets.push(UnitKind::Test("lib".to_string()));
            }
            for bin in &bins {
                targets.push(UnitKind::Test(bin.clone()));
            }
            let mut files = sources(&root.join("tests"));
            files.sort();
            for stem in files {
                targets.push(UnitKind::Test(stem));
            }
            for kind in targets {
                let mut deps = lib_deps.clone();
                if let Some(lib) = libs[index] {
                    deps.push(lib);
                }
                deps.sort_unstable();
                deps.dedup();
                units.push(Unit {
                    package: name.clone(),
                    root: root.clone(),
                    kind,
                    profile,
                    deps,
                });
            }
        }
        BuildPlan { units, profile }
    }
}

/// The file stems of the `*.shiba` files in `dir`.
fn sources(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "shiba") {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().to_string())
            } else {
                None
            }
        })
        .collect()
}
