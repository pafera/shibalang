//! `shiba.toml`: what a package says about itself (SPEC §12).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::bundle::{self, Bundle};
use crate::resources::{self, Resource};
use crate::semver::{Version, VersionReq};
use crate::windows::{Windows, WindowsResources};
use serde::Deserialize;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_span::{FileId, Span};

/// The file a manifest lives in.
pub const MANIFEST: &str = "shiba.toml";

/// One package's manifest, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub package: PackageMeta,
    /// The dependencies, in the order the manifest lists them. `dev_dependencies`
    /// are merged in: v0.1 builds a test unit from the same graph.
    pub dependencies: Vec<Dependency>,
    /// The names of the features the package defines.
    pub features: Vec<String>,
    /// Each feature with the features it turns on; `default` is the set a
    /// build starts from. An optional dependency that no list names with
    /// `dep:` is a feature too, as in Cargo.
    pub feature_sets: BTreeMap<String, Vec<String>>,
    /// The names of the dependencies marked `optional = true`.
    pub optional: Vec<String>,
    /// The `[[bin]]` entries: the extra programs the package builds.
    pub bins: Vec<BinTarget>,
    /// The overrides a profile may carry.
    pub profiles: Vec<ProfileSpec>,
    /// `[lints]`: `idioms` and `spellings` are `allow` (the default), `warn` or `deny`.
    pub lints: BTreeMap<String, String>,
    /// The C libraries `[dependencies.c]` names (SPEC §8.1).
    pub c_deps: Vec<CDep>,
    /// The Go packages `[dependencies.go]` names (SPEC §8.5).
    pub go_deps: Vec<FFIDep>,
    /// The Zig sources `[dependencies.zig]` names (SPEC §8.5).
    pub zig_deps: Vec<FFIDep>,
    /// The Rust crates `[dependencies.rust]` names (SPEC §8.3).
    pub rust_deps: Vec<RustDep>,
    /// `[resources]`: what a build puts beside the program.
    pub resources: Vec<Resource>,
    /// `[bundle]`: what `shibac bundle` makes.
    pub bundle: Option<Bundle>,
    /// `[windows]`: what a program for Windows carries.
    pub windows: Option<Windows>,
}

/// The `[package]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageMeta {
    pub name: String,
    pub version: Version,
    pub version_span: Span,
    pub edition: String,
    pub description: Option<String>,
    pub license: Option<String>,
    /// `shibac = "<req>"`: the compilers the package builds with.
    pub shibac: Option<VersionReq>,
}

/// One entry of `[dependencies]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    /// The key: the name the depending package's paths use.
    pub name: String,
    /// `package = "…"`: the dependency's own name when the key renames it.
    pub package: Option<String>,
    pub spec: DepSpec,
    /// Whether this package asks for the dependency's `default` features:
    /// `default-features = false` does not.
    pub default_features: bool,
    /// Whether only a feature turns it on.
    pub optional: bool,
    /// The dependency's key in the manifest.
    pub span: Span,
}

/// One entry of a feature's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Turn<'a> {
    /// `name`: a feature of the package.
    Feature(&'a str),
    /// `dep:name`: an optional dependency.
    Dep(&'a str),
    /// `dep/feature`, or `dep?/feature` when `weak`: a dependency's feature.
    In {
        dep: &'a str,
        feature: &'a str,
        weak: bool,
    },
}

impl Turn<'_> {
    pub(crate) fn of(text: &str) -> Turn<'_> {
        match text.split_once('/') {
            Some((dep, feature)) => Turn::In {
                dep: dep.strip_suffix('?').unwrap_or(dep),
                feature,
                weak: dep.ends_with('?'),
            },
            None => (text.strip_prefix("dep:")).map_or(Turn::Feature(text), Turn::Dep),
        }
    }
}

/// What a set of features turns on in one package.
#[derive(Debug, Default)]
pub(crate) struct Closure<'a> {
    /// The features, with `default`.
    pub on: Vec<String>,
    /// The optional dependencies.
    pub deps: BTreeSet<&'a str>,
    /// Features of dependencies, as (dependency, feature).
    pub others: Vec<(&'a str, &'a str)>,
}

impl Dependency {
    /// The name its own manifest must declare: `package`, else the key.
    #[must_use]
    pub fn package_name(&self) -> &str {
        self.package.as_deref().unwrap_or(&self.name)
    }

    /// The features of the dependency its entry asks for.
    #[must_use]
    pub fn features(&self) -> &[String] {
        match &self.spec {
            DepSpec::Path { features, .. }
            | DepSpec::Git { features, .. }
            | DepSpec::Registry { features, .. } => features,
        }
    }
}

/// Where a dependency comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepSpec {
    /// A directory holding another `shiba.toml`, relative to the manifest.
    Path {
        path: PathBuf,
        features: Vec<String>,
    },
    /// A repository, at the revision one of `rev`, `tag` or `branch` names.
    Git {
        url: String,
        rev: Option<String>,
        tag: Option<String>,
        branch: Option<String>,
        features: Vec<String>,
    },
    /// A version a registry publishes (SPEC §12.3).
    Registry {
        version: VersionReq,
        /// The registry `[registries.<name>]` names; the default when absent.
        registry: Option<String>,
        features: Vec<String>,
    },
}

/// One `[[bin]]` entry: a program whose root module is `path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinTarget {
    /// The executable's name.
    pub name: String,
    /// Its root file, relative to the manifest; `src/bin/<name>.shiba` when
    /// the entry names none, until [`BinTarget::infer_path`] applies Cargo's rule.
    pub path: PathBuf,
    /// Whether the entry wrote no `path`.
    pub inferred: bool,
}

impl BinTarget {
    /// cargo's rule for an entry without `path`: `src/main.shiba` for
    /// the package's own name, then `src/bin/<name>.shiba`, then
    /// `src/bin/<name>/main.shiba`.
    pub fn infer_path(&mut self, root: &Path, package: &str) {
        if !self.inferred {
            return;
        }
        let candidates = [
            (self.name == package).then(|| PathBuf::from("src/main.shiba")),
            Some(PathBuf::from(format!("src/bin/{}.shiba", self.name))),
            Some(PathBuf::from(format!("src/bin/{}/main.shiba", self.name))),
        ];
        if let Some(found) = candidates
            .into_iter()
            .flatten()
            .find(|path| root.join(path).is_file())
        {
            self.path = found;
        }
    }
}

/// One `[dependencies.c]` entry: a C library the package links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CDep {
    /// The key in the table, which names the objects it compiles.
    pub name: String,
    /// The header `import c` names.
    pub header: String,
    /// C sources to compile with the C compiler, relative to the manifest.
    pub sources: Vec<PathBuf>,
    /// Directories added to the header search, relative to the manifest.
    pub include: Vec<PathBuf>,
    /// System libraries to link, as `-l` names.
    pub link: Vec<String>,
    /// Prebuilt static libraries to link, relative to the manifest.
    pub static_libs: Vec<PathBuf>,
    /// A `pkg-config` package whose flags are added.
    pub pkg_config: Option<String>,
    /// The feature that turns the library on; always built when absent.
    pub feature: Option<String>,
}

/// One `[dependencies.go]` or `[dependencies.zig]` entry: a package the
/// toolchain builds into a C archive and a header (SPEC §8.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FFIDep {
    /// The key in the table, which names the archive it produces.
    pub name: String,
    /// The Go package directory or the Zig source, relative to the manifest.
    pub path: PathBuf,
}

/// One `[dependencies.rust]` entry: a Rust crate built as a staticlib whose
/// C ABI the package calls (SPEC §8.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustDep {
    /// The key in the table, which names the module `import c` adopts.
    pub name: String,
    /// The crate directory, relative to the manifest.
    pub path: PathBuf,
    /// The header its C surface is declared in; `cbindgen` writes one when
    /// this is absent.
    pub header: Option<String>,
    /// cargo features to turn on.
    pub features: Vec<String>,
}

/// One `[profile.<name>]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSpec {
    pub name: String,
    pub opt: Option<u8>,
    /// `abort` (the default: destructors do not run) or `unwind`.
    pub panic: Option<String>,
    /// `llvm` (release default when compiled in) or `cranelift` (SPEC §12.2).
    pub backend: Option<String>,
    /// `thin`, `fat` or `off`; only meaningful for the LLVM backend.
    pub lto: Option<String>,
    /// Whether `+ - *` panic on overflow; the default. `overflow-checks =
    /// false` makes them wrap (SPEC §5.2).
    pub overflow_checks: Option<bool>,
    /// `native` or an LLVM CPU name; only the LLVM backend reads it (SPEC §12.2).
    pub target_cpu: Option<String>,
    /// What to strip from an executable: `none`, `debuginfo` or
    /// `symbols` (`true` is `symbols`, `false` is `none`), as Cargo's.
    pub strip: Option<String>,
    /// `[profile.<name>.deps] opt`, the `opt` of `std` and the
    /// dependencies while the package keeps its own (SPEC §12.2).
    pub deps_opt: Option<u8>,
}

impl Manifest {
    /// The features a build has on: `default` unless `no_default`, the ones
    /// `requested`, and every feature those turn on. `Err` names a requested
    /// feature the manifest does not define.
    pub fn enabled_features(
        &self,
        requested: &[String],
        no_default: bool,
    ) -> Result<Vec<String>, String> {
        let mut on = self.feature_closure(requested, no_default)?.on;
        on.sort();
        Ok(on)
    }

    /// [`Manifest::enabled_features`] with the optional
    /// dependencies they turn on and each `dep/feature`.
    pub(crate) fn feature_closure(
        &self,
        requested: &[String],
        no_default: bool,
    ) -> Result<Closure<'_>, String> {
        let mut pending: Vec<&str> = Vec::new();
        if !no_default && self.feature_sets.contains_key("default") {
            pending.push("default");
        }
        for name in requested {
            if !self.feature_sets.contains_key(name) {
                return Err(name.clone());
            }
            pending.push(name);
        }
        let mut found = Closure::default();
        while let Some(name) = pending.pop() {
            if found.on.iter().any(|known| known == name) {
                continue;
            }
            found.on.push(name.to_string());
            for implied in self.feature_sets.get(name).into_iter().flatten() {
                match Turn::of(implied) {
                    Turn::Feature(name) => pending.push(name),
                    Turn::Dep(dep) => {
                        found.deps.insert(dep);
                    }
                    Turn::In { dep, feature, weak } => {
                        found.others.push((dep, feature));
                        if !weak && self.is_optional(dep) {
                            found.deps.insert(dep);
                            // And the feature of its name, as in Cargo.
                            pending.extend(self.feature_sets.contains_key(dep).then_some(dep));
                        }
                    }
                }
            }
        }
        Ok(found)
    }

    /// What a program of this package carries on Windows, when it has a `[windows]` table.
    #[must_use]
    pub fn windows_resources(&self) -> Option<WindowsResources> {
        Some(WindowsResources {
            table: self.windows.clone()?,
            package: self.package.name.clone(),
            version: self.package.version.clone(),
        })
    }

    pub(crate) fn is_optional(&self, dep: &str) -> bool {
        self.optional.iter().any(|name| name == dep)
    }

    /// The features that turn the optional dependency `dep` on themselves.
    #[must_use]
    pub fn features_with(&self, dep: &str) -> Vec<&str> {
        let turns = |other: &String| match Turn::of(other) {
            Turn::Dep(name) => name == dep,
            Turn::In {
                dep: name, weak, ..
            } => name == dep && !weak,
            Turn::Feature(_) => false,
        };
        (self.feature_sets.iter())
            .filter(|(_, list)| list.iter().any(turns))
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// The C libraries a build with `features` on links.
    #[must_use]
    pub fn c_deps_for(&self, features: &[String]) -> Vec<CDep> {
        self.c_deps
            .iter()
            .filter(|dep| {
                dep.feature
                    .as_ref()
                    .is_none_or(|name| features.contains(name))
            })
            .cloned()
            .collect()
    }

    /// The `[profile.<name>]` overrides, if the manifest has that table.
    #[must_use]
    pub fn profile_spec(&self, name: &str) -> Option<ProfileSpec> {
        self.profiles.iter().find(|spec| spec.name == name).cloned()
    }

    /// Read and check the manifest in `text`.
    ///
    /// The sink comes back even when the manifest parses: a feature reference
    /// is a warning, and a caller has to report it.
    #[must_use]
    pub fn parse(text: &str, id: FileId) -> (Option<Manifest>, ErrorSink) {
        let mut sink = ErrorSink::new();
        let raw: RawManifest = match toml::from_str(text) {
            Ok(raw) => raw,
            Err(error) => {
                sink.emit(toml_diagnostic(&error, id));
                return (None, sink);
            }
        };
        let name = raw.package.name.clone();
        if !is_valid_name(&name) {
            sink.emit(Diagnostic::error(
                codes::E1004,
                find_quoted(text, id, &name),
                format!(
                    "`{name}` is not a valid package name: use lower-case letters, digits \
                     and `_`, starting with a letter"
                ),
            ));
        }
        let at = raw.package.version.span();
        let version_span = Span::new(id, at.start as u32, at.end as u32);
        let version = if let Some(version) = Version::parse(raw.package.version.get_ref()) {
            version
        } else {
            let version = raw.package.version.get_ref();
            sink.emit(Diagnostic::error(
                codes::E1005,
                version_span,
                format!("`{version}` is not a valid semver version"),
            ));
            Version::new(0, 0, 0)
        };
        let shibac = raw.package.shibac.as_ref().and_then(|req| {
            let parsed = VersionReq::parse(req);
            if parsed.is_none() {
                sink.emit(Diagnostic::error(
                    codes::E1005,
                    find_quoted(text, id, req),
                    format!("`shibac = \"{req}\"` is not a valid semver requirement"),
                ));
            }
            parsed
        });
        let mut dependencies = Vec::new();
        let mut c_deps = Vec::new();
        let mut go_deps = Vec::new();
        let mut zig_deps = Vec::new();
        let mut rust_deps = Vec::new();
        let entries = raw.dependencies.into_iter().map(|entry| (entry, false));
        let dev = raw.dev_dependencies.into_iter().map(|entry| (entry, true));
        let mut entries: Vec<((String, toml::Value), bool)> = entries.chain(dev).collect();
        entries.sort_by(|left, right| left.0 .0.cmp(&right.0 .0));
        for ((name, value), dev) in entries {
            // `[dependencies.c]`, `.go` and `.zig` are tables of foreign
            // libraries, not packages.
            if matches!(name.as_str(), "c" | "go" | "zig" | "rust") {
                match name.as_str() {
                    "c" => c_deps.extend(c_dependencies(value, text, id, &mut sink)),
                    "go" => go_deps.extend(ffi_dependencies(value, text, id, &mut sink, "go")),
                    "rust" => rust_deps.extend(rust_dependencies(value, text, id, &mut sink)),
                    _ => zig_deps.extend(ffi_dependencies(value, text, id, &mut sink, "zig")),
                }
                continue;
            }
            let span = find_dep_span(text, id, &name);
            if name == "std" {
                sink.emit(Diagnostic::error(
                    codes::E1012,
                    span,
                    "`std` is the standard library and is always available; \
                     a dependency cannot be called `std`",
                ));
                continue;
            }
            if name == "pkg" || STD_MODULES.contains(&name.as_str()) {
                sink.emit(Diagnostic::error(
                    codes::E1012,
                    span,
                    format!(
                        "a dependency cannot be called `{name}`: `pkg` and the names of \
                         `std`'s modules are reserved"
                    ),
                ));
                continue;
            }
            // The key becomes a cache path, so it must be a plain name.
            if !is_valid_name(&name) {
                sink.emit(Diagnostic::error(
                    codes::E1004,
                    span,
                    format!("dependency `{name}` is not a package name: use `[a-z][a-z0-9_]*`"),
                ));
                continue;
            }
            let raw_dep: RawDep = match value.try_into() {
                Ok(raw_dep) => raw_dep,
                Err(error) => {
                    sink.emit(toml_diagnostic(&error, id));
                    continue;
                }
            };
            let package = match &raw_dep {
                RawDep::Detailed(detail) => detail.package.clone(),
                RawDep::Version(_) => None,
            };
            let default_features = match &raw_dep {
                RawDep::Detailed(detail) => detail.default_features.unwrap_or(true),
                RawDep::Version(_) => true,
            };
            let optional =
                matches!(&raw_dep, RawDep::Detailed(detail) if detail.optional == Some(true));
            if optional && dev {
                sink.emit(Diagnostic::error(
                    codes::E1002,
                    span,
                    format!(
                        "the dev-dependency `{name}` cannot be optional; move it to \
                         `[dependencies]`, or remove `optional`"
                    ),
                ));
                continue;
            }
            if let Some(bad) = package.as_ref().filter(|package| !is_valid_name(package)) {
                sink.emit(Diagnostic::error(
                    codes::E1004,
                    span,
                    format!("`package = \"{bad}\"` is not a package name: use `[a-z][a-z0-9_]*`"),
                ));
                continue;
            }
            if let Some(spec) = dependency(&name, raw_dep, span, &mut sink) {
                dependencies.push(Dependency {
                    name,
                    package,
                    spec,
                    default_features,
                    optional,
                    span,
                });
            }
        }
        let mut lints = BTreeMap::new();
        for (group, level) in raw.lints {
            let span = find_span(text, id, &group);
            if group != "idioms" && group != "spellings" {
                let near = nearest(&group, &["idioms", "spellings"]).unwrap_or("idioms");
                sink.emit(Diagnostic::error(
                    codes::E1003,
                    span,
                    format!("unknown lint group `{group}`: `[lints]` has `idioms` and `spellings`; did you mean `{near}`?"),
                ));
            } else if !["allow", "warn", "deny"].contains(&level.as_str()) {
                sink.emit(Diagnostic::error(
                    codes::E1008,
                    span,
                    format!(
                        "`{group}` is `{level}`, but only `allow`, `warn` and `deny` are defined"
                    ),
                ));
            } else {
                lints.insert(group, level);
            }
        }
        let mut profiles = Vec::new();
        for (name, raw_profile) in raw.profile {
            let span = find_span(text, id, &name);
            // cargo's `dev` is `debug`; any other name is E1003.
            let name = if name == "dev" {
                "debug".to_string()
            } else {
                name
            };
            if crate::plan::ProfileName::parse(&name).is_none() {
                let near = match name.as_str() {
                    "test" => "debug",
                    "bench" => "release",
                    other => nearest(other, &["debug", "release"]).unwrap_or("debug"),
                };
                let mut diag = Diagnostic::error(
                    codes::E1003,
                    span,
                    format!(
                        "unknown profile `{name}`: the profiles are `debug` (or Cargo's `dev`) and `release`; did you mean `{near}`?"
                    ),
                );
                diag = diag.with_extra("accepted", serde_json::json!(["debug", "dev", "release"]));
                sink.emit(diag);
                continue;
            }
            if profiles.iter().any(|spec: &ProfileSpec| spec.name == name) {
                sink.emit(Diagnostic::error(
                    codes::E1008,
                    span,
                    "`[profile.dev]` and `[profile.debug]` are the same profile: keep one",
                ));
                continue;
            }
            if let Some(opt) = raw_profile.opt {
                if opt > 3 {
                    sink.emit(Diagnostic::error(
                        codes::E1008,
                        span,
                        format!("`opt` is `{opt}`, but only 0-3 are defined"),
                    ));
                }
            }
            if let Some(opt) = raw_profile.deps.as_ref().and_then(|deps| deps.opt) {
                if opt > 3 {
                    sink.emit(Diagnostic::error(
                        codes::E1008,
                        span,
                        format!("`deps` `opt` is `{opt}`, but only 0-3 are defined"),
                    ));
                }
            }
            if let Some(panic) = &raw_profile.panic {
                if panic != "abort" && panic != "unwind" {
                    sink.emit(Diagnostic::error(
                        codes::E1008,
                        span,
                        format!("`panic` is `{panic}`, but only `abort` and `unwind` are defined"),
                    ));
                }
            }
            if let Some(backend) = &raw_profile.backend {
                if backend != "cranelift" && backend != "llvm" {
                    sink.emit(Diagnostic::error(
                        codes::E1008,
                        span,
                        format!(
                            "`backend` is `{backend}`, but only `cranelift` and `llvm` are defined"
                        ),
                    ));
                }
            }
            let strip = match &raw_profile.strip {
                None => None,
                Some(RawStrip::Bool(on)) => Some(if *on { "symbols" } else { "none" }.to_string()),
                Some(RawStrip::Name(name)) => {
                    if !matches!(name.as_str(), "none" | "debuginfo" | "symbols") {
                        sink.emit(Diagnostic::error(
                            codes::E1008,
                            span,
                            format!(
                                "`strip` is `{name}`, but only `true`, `false`, `none`, \
                                 `debuginfo` and `symbols` are defined"
                            ),
                        ));
                    }
                    Some(name.clone())
                }
            };
            if let Some(lto) = &raw_profile.lto {
                if lto != "thin" && lto != "fat" && lto != "off" {
                    sink.emit(Diagnostic::error(
                        codes::E1008,
                        span,
                        format!("`lto` is `{lto}`, but only `thin`, `fat` and `off` are defined"),
                    ));
                }
            }
            profiles.push(ProfileSpec {
                name,
                opt: raw_profile.opt,
                panic: raw_profile.panic,
                backend: raw_profile.backend,
                lto: raw_profile.lto,
                overflow_checks: raw_profile.overflow_checks,
                target_cpu: raw_profile.target_cpu,
                strip,
                deps_opt: raw_profile.deps.and_then(|deps| deps.opt),
            });
        }
        profiles.sort_by(|left, right| left.name.cmp(&right.name));
        let optional: BTreeSet<String> = (dependencies.iter())
            .filter(|dep| dep.optional)
            .map(|dep| dep.name.clone())
            .collect();
        let feature_sets =
            feature_sets(raw.features, &dependencies, &optional, text, id, &mut sink);
        for dep in &c_deps {
            if let Some(feature) = &dep.feature {
                if !feature_sets.contains_key(feature) {
                    sink.emit(Diagnostic::error(
                        codes::E1004,
                        find_quoted(text, id, feature),
                        format!(
                            "`{}` is built with feature `{feature}`, which `[features]` does not define",
                            dep.name
                        ),
                    ));
                }
            }
        }
        let mut bins: Vec<BinTarget> = Vec::new();
        for bin in raw.bin {
            let span = find_quoted(text, id, &bin.name);
            let plain = !bin.name.is_empty()
                && bin
                    .name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
            if !plain {
                sink.emit(Diagnostic::error(
                    codes::E1004,
                    span,
                    format!(
                        "`{}` is not a program name: use letters, digits, `_` and `-`",
                        bin.name
                    ),
                ));
                continue;
            }
            if bins.iter().any(|known| known.name == bin.name) {
                sink.emit(Diagnostic::error(
                    codes::E1004,
                    span,
                    format!("two programs are called `{}`", bin.name),
                ));
                continue;
            }
            let inferred = bin.path.is_none();
            let path = bin.path.map_or_else(
                || PathBuf::from(format!("src/bin/{}.shiba", bin.name)),
                PathBuf::from,
            );
            bins.push(BinTarget {
                name: bin.name,
                path,
                inferred,
            });
        }
        let windows = raw.windows.as_ref();
        let of_windows = |value: Option<&toml::Spanned<String>>| {
            value.map(|value| bundle::Text {
                text: value.get_ref().clone(),
                span: find_quoted(text, id, value.get_ref()),
            })
        };
        let rest = bundle::Rest {
            package: &name,
            programs: (bins.iter().map(|bin| &*bin.name))
                .chain([&*name])
                .collect(),
            product_name: of_windows(windows.and_then(|table| table.product_name.as_ref())),
            company_name: of_windows(windows.and_then(|table| table.company_name.as_ref())),
            copyright: of_windows(windows.and_then(|table| table.copyright.as_ref())),
        };
        let bundle = raw.bundle.map(|raw| bundle::read(raw, rest, id, &mut sink));
        let windows = (raw.windows).map(|raw| windows_table(raw, id));
        let manifest = Manifest {
            package: PackageMeta {
                name,
                version,
                version_span,
                edition: raw.package.edition.unwrap_or_else(|| "2021".to_string()),
                description: raw.package.description,
                license: raw.package.license,
                shibac,
            },
            dependencies,
            features: feature_sets.keys().cloned().collect(),
            feature_sets,
            optional: optional.into_iter().collect(),
            bins,
            profiles,
            lints,
            c_deps,
            go_deps,
            zig_deps,
            rust_deps,
            resources: resources::read(raw.resources, id, &mut sink),
            bundle,
            windows,
        };
        if sink.has_errors() {
            return (None, sink);
        }
        (Some(manifest), sink)
    }
}

/// `[windows]`. What is wrong in it matters only to the package that is built:
/// [`WindowsResources::build`] checks it.
fn windows_table(raw: RawWindows, id: FileId) -> Windows {
    let words = |value: toml::Spanned<String>| {
        let range = value.span();
        let span = Span::new(id, range.start as u32, range.end as u32);
        (value.into_inner(), span)
    };
    let file = |value| {
        let (path, span) = words(value);
        (PathBuf::from(path), span)
    };
    Windows {
        icon: raw.icon.map(file),
        manifest: raw.manifest.map(file),
        product_name: raw.product_name.map(words),
        file_description: raw.file_description.map(words),
        company_name: raw.company_name.map(words),
        copyright: raw.copyright.map(words),
    }
}

/// `[features]`, checked, with a feature for each optional dependency that no
/// list names with `dep:`. Whether a dependency defines `dep/feature` is seen
/// in `resolve`.
fn feature_sets(
    raw: BTreeMap<String, Vec<String>>,
    dependencies: &[Dependency],
    optional: &BTreeSet<String>,
    text: &str,
    id: FileId,
    sink: &mut ErrorSink,
) -> BTreeMap<String, Vec<String>> {
    let named: BTreeSet<&str> = (raw.values().flatten())
        .filter_map(|other| match Turn::of(other) {
            Turn::Dep(dep) => Some(dep),
            _ => None,
        })
        .collect();
    let mut sets = raw.clone();
    for dep in optional {
        if !named.contains(dep.as_str()) && !raw.contains_key(dep) {
            sets.insert(dep.clone(), vec![format!("dep:{dep}")]);
        }
    }
    let mut refuse = |at: &str, message: String| {
        sink.emit(Diagnostic::error(
            codes::E1004,
            find_quoted(text, id, at),
            message,
        ));
    };
    for (name, implied) in &raw {
        if name.is_empty() || name.contains('/') {
            refuse(
                name,
                format!("`{name}` is not a feature name: it is empty or has a `/`"),
            );
        } else if name.starts_with("dep:") {
            refuse(
                name,
                format!("`{name}` is not a feature name: `dep:` names a dependency in a list"),
            );
        }
        for other in implied {
            let turns = format!("feature `{name}` turns on `{other}`");
            let known = |dep: &str| dependencies.iter().any(|known| known.name == dep);
            let why = match Turn::of(other) {
                Turn::Dep(dep) if !known(dep) => {
                    format!("{turns}, but `[dependencies]` has no `{dep}`")
                }
                Turn::Dep(dep) if !optional.contains(dep) => format!(
                    "{turns}, but the dependency `{dep}` is not optional: it is always on; \
                     remove the entry, or add `optional = true` to `{dep}`"
                ),
                Turn::Dep(_) => continue,
                Turn::In { dep, feature, .. } if dep.starts_with("dep:") => {
                    let dep = &dep["dep:".len()..];
                    format!(
                        "{turns}, which has both `dep:` and `/`: write `{dep}/{feature}`, or \
                         `dep:{dep}` and `{dep}/{feature}`"
                    )
                }
                Turn::In { dep, .. } if !known(dep) => {
                    format!("{turns}, but `[dependencies]` has no `{dep}`")
                }
                Turn::In { dep, feature, weak } if weak && !optional.contains(dep) => format!(
                    "{turns}, but the dependency `{dep}` is not optional: write `{dep}/{feature}`"
                ),
                Turn::In { .. } => continue,
                Turn::Feature(other) if sets.contains_key(other) => continue,
                Turn::Feature(other) if optional.contains(other) => format!(
                    "{turns}, which is no feature, since a list names `dep:{other}`: write `dep:{other}`"
                ),
                Turn::Feature(_) => format!("{turns}, which `[features]` does not define"),
            };
            refuse(other, why);
        }
    }
    for dep in optional {
        let turns = |other: &String| match Turn::of(other) {
            Turn::Dep(name) | Turn::In { dep: name, .. } => name == dep,
            Turn::Feature(_) => false,
        };
        if !sets.values().flatten().any(turns) {
            refuse(
                dep,
                format!(
                    "no feature turns on the optional dependency `{dep}`: the feature `{dep}` \
                     is another one; add `dep:{dep}` to a list in `[features]`"
                ),
            );
        }
    }
    sets
}

/// The top-level modules of `std`, which no dependency may be named.
pub(crate) const STD_MODULES: [&str; 83] = [
    "alloc",
    "any",
    "any_tests",
    "array",
    "ascii",
    "backtrace",
    "bench_tests",
    "borrow",
    "boxed",
    "cell",
    "char",
    "clone",
    "cmp",
    "collections",
    "convert",
    "default",
    "encoding",
    "env",
    "error",
    "f32",
    "f64",
    "ffi",
    "fmt",
    "fs",
    "glob",
    "hash",
    "hint",
    "i128",
    "i16",
    "i32",
    "i64",
    "i8",
    "impls",
    "include",
    "int128",
    "int_ext",
    "intrinsics",
    "io",
    "isize",
    "iter",
    "iter_ext",
    "json",
    "libc",
    "marker",
    "mem",
    "net",
    "normalize",
    "num",
    "ops",
    "ops_prim",
    "option",
    "os",
    "panic",
    "path",
    "prelude",
    "prim",
    "process",
    "process_lock",
    "ptr",
    "python",
    "random",
    "rc",
    "result",
    "signal",
    "slice",
    "str",
    "string",
    "sync",
    "test",
    "tests",
    "thread",
    "time",
    "tuple",
    "tuple_big",
    "u128",
    "u16",
    "u32",
    "u64",
    "u8",
    "unicode",
    "usize",
    "vec",
    "walk",
];

/// Whether a dependency mount may not be `name`: `std`, `pkg` or a `std` module.
#[must_use]
pub fn is_reserved_mount(name: &str) -> bool {
    name == "std" || name == "pkg" || STD_MODULES.contains(&name)
}

/// A package name is a lower-case letter, then lower-case letters, digits and
/// underscores.
#[must_use]
pub fn is_valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

/// One checked dependency.
fn dependency(name: &str, raw: RawDep, span: Span, sink: &mut ErrorSink) -> Option<DepSpec> {
    let detail = match raw {
        RawDep::Version(version) => {
            let Some(req) = VersionReq::parse(&version) else {
                sink.emit(Diagnostic::error(
                    codes::E1005,
                    span,
                    format!("`{version}` is not a valid version requirement"),
                ));
                return None;
            };
            return Some(DepSpec::Registry {
                version: req,
                registry: None,
                features: Vec::new(),
            });
        }
        RawDep::Detailed(detail) => detail,
    };
    let RawDepDetail {
        path,
        version,
        git,
        rev,
        tag,
        branch,
        registry,
        features,
        package: _,
        default_features: _,
        optional: _,
    } = detail;
    if git.is_some() && path.is_some() {
        sink.emit(Diagnostic::error(
            codes::E1002,
            span,
            format!("`{name}` has both `path` and `git`; a dependency has one source"),
        ));
        return None;
    }
    if let Some(url) = git {
        let named = [rev.as_ref(), tag.as_ref(), branch.as_ref()]
            .into_iter()
            .flatten()
            .count();
        if named > 1 {
            sink.emit(Diagnostic::error(
                codes::E1002,
                span,
                format!("`{name}` names more than one of `rev`, `tag` and `branch`; name one"),
            ));
            return None;
        }
        return Some(DepSpec::Git {
            url,
            rev,
            tag,
            branch,
            features,
        });
    }
    let Some(path) = path else {
        let Some(text) = version else {
            sink.emit(Diagnostic::error(
                codes::E1002,
                span,
                format!("`{name}` has no source; write `version`, `path` or `git`"),
            ));
            return None;
        };
        let Some(req) = VersionReq::parse(&text) else {
            sink.emit(Diagnostic::error(
                codes::E1005,
                span,
                format!("`{text}` is not a valid version requirement"),
            ));
            return None;
        };
        return Some(DepSpec::Registry {
            version: req,
            registry,
            features,
        });
    };
    if registry.is_some() {
        sink.emit(Diagnostic::error(
            codes::E1002,
            span,
            format!("`{name}` names both `path` and `registry`; a dependency has one source"),
        ));
        return None;
    }
    Some(DepSpec::Path {
        path: PathBuf::from(path),
        features,
    })
}

/// The `[dependencies.c]` table: one entry per C library.
fn c_dependencies(value: toml::Value, text: &str, id: FileId, sink: &mut ErrorSink) -> Vec<CDep> {
    let raw: BTreeMap<String, RawCDep> = match value.try_into() {
        Ok(raw) => raw,
        Err(error) => {
            sink.emit(toml_diagnostic(&error, id));
            return Vec::new();
        }
    };
    let mut deps = Vec::new();
    for (name, spec) in raw {
        let span = find_dep_span(text, id, &name);
        if spec.header.is_empty() {
            sink.emit(Diagnostic::error(
                codes::E1003,
                span,
                format!(
                    "`{name}` names no `header`; a C dependency needs the header `import c` names"
                ),
            ));
            continue;
        }
        deps.push(CDep {
            name,
            header: spec.header,
            sources: spec
                .sources
                .into_vec()
                .into_iter()
                .map(PathBuf::from)
                .collect(),
            include: spec
                .include
                .into_vec()
                .into_iter()
                .map(PathBuf::from)
                .collect(),
            link: spec.link.into_vec(),
            static_libs: spec
                .static_libs
                .into_vec()
                .into_iter()
                .map(PathBuf::from)
                .collect(),
            pkg_config: spec.pkg_config,
            feature: spec.feature,
        });
    }
    deps
}

/// A `[dependencies.go]` or `[dependencies.zig]` table: one entry per library.
fn ffi_dependencies(
    value: toml::Value,
    text: &str,
    id: FileId,
    sink: &mut ErrorSink,
    toolchain: &str,
) -> Vec<FFIDep> {
    let raw: BTreeMap<String, RawFFIDep> = match value.try_into() {
        Ok(raw) => raw,
        Err(error) => {
            sink.emit(toml_diagnostic(&error, id));
            return Vec::new();
        }
    };
    let mut deps = Vec::new();
    for (name, spec) in raw {
        let span = find_dep_span(text, id, &name);
        if spec.path.is_empty() {
            sink.emit(Diagnostic::error(
                codes::E1003,
                span,
                format!(
                    "`{name}` names no `path`; a {toolchain} dependency needs the package to build"
                ),
            ));
            continue;
        }
        deps.push(FFIDep {
            name,
            path: PathBuf::from(spec.path),
        });
    }
    deps
}

/// The `[dependencies.rust]` table: one entry per crate.
fn rust_dependencies(
    value: toml::Value,
    text: &str,
    id: FileId,
    sink: &mut ErrorSink,
) -> Vec<RustDep> {
    let raw: BTreeMap<String, RawRustDep> = match value.try_into() {
        Ok(raw) => raw,
        Err(error) => {
            sink.emit(toml_diagnostic(&error, id));
            return Vec::new();
        }
    };
    let mut deps = Vec::new();
    for (name, spec) in raw {
        let span = find_dep_span(text, id, &name);
        if spec.path.is_empty() {
            sink.emit(Diagnostic::error(
                codes::E1003,
                span,
                format!(
                    "`{name}` names no `path`; a rust dependency needs the crate `cargo build` builds"
                ),
            ));
            continue;
        }
        deps.push(RustDep {
            name,
            path: PathBuf::from(spec.path),
            header: spec.header,
            features: spec.features.into_vec(),
        });
    }
    deps
}

/// A TOML syntax error as a diagnostic: `E1003` for a key the schema does not
/// define, `E1001` for anything else.
fn toml_diagnostic(error: &toml::de::Error, id: FileId) -> Diagnostic {
    let text = error.to_string();
    let message = text.lines().next().unwrap_or("invalid TOML").to_string();
    let span = match error.span() {
        Some(range) => Span::new(id, range.start as u32, range.end as u32),
        None => Span::new(id, 0, 0),
    };
    if !text.contains("unknown field") {
        return Diagnostic::error(codes::E1001, span, message);
    }
    // `unknown field `k`, expected one of `a`, `b``: name the nearest valid key.
    let message = match unknown_key(error.message()) {
        Some((key, expected)) => {
            let list = expected
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ");
            match nearest(&key, &expected) {
                Some(near) => format!(
                    "unknown key `{key}` in `shiba.toml`: did you mean `{near}`? (valid here: {list})"
                ),
                None => format!("unknown key `{key}` in `shiba.toml` (valid here: {list})"),
            }
        }
        None => message,
    };
    let diag = Diagnostic::error(codes::E1003, span, message);
    match rust_key_pointer(error.message()) {
        Some(note) => diag.with_extra("note", note),
        None => diag,
    }
}

/// cargo keys shiba does not take, by the table that rejects them (`bin`
/// is only in the top level's expected list, `edition` only in
/// `[package]`'s), and what to write instead.
const RUST_KEYS: &[(&str, &str, &str)] = &[
    ("workspace", "`bin`", "there are no workspaces: each directory with a `shiba.toml` is a package, and a sibling is a path dependency `name = { path = \"../name\" }`"),
    ("lib", "`bin`", "a library is `src/lib.shiba`, with nothing to configure"),
    ("test", "`bin`", "tests are `#[test]` fns, in `src/` or in files under `tests/`, run by `shibac test`"),
    ("example", "`bin`", "an example program is a `[[bin]]` entry"),
    ("bench", "`bin`", "benchmarks are `#[bench]` fns, run by `shibac bench`"),
    ("build-dependencies", "`bin`", "there are no build dependencies: native libraries go in `[dependencies.c]`, Rust crates in `[dependencies.rust]`, anything else in `build.shiba`"),
    ("build", "`edition`", "a build script is always `build.shiba` beside `shiba.toml`; native libraries go in `[dependencies.c]`, Rust crates in `[dependencies.rust]`"),
    ("rust-version", "`edition`", "pin the compiler with `shibac = \"<req>\"` in `[package]`"),
    ("authors", "`edition`", "`[package]` has no `authors`; remove it (`description` and `license` remain)"),
];

/// The key and the valid keys of serde's `unknown field` message.
fn unknown_key(message: &str) -> Option<(String, Vec<&str>)> {
    let (_, rest) = message.split_once("unknown field `")?;
    let (key, rest) = rest.split_once('`')?;
    let expected: Vec<&str> = rest
        .split('`')
        .enumerate()
        .filter(|(at, _)| at % 2 == 1)
        .map(|(_, name)| name)
        .collect();
    Some((key.to_string(), expected))
}

/// The candidate closest to `key`, when it is close enough to be a typo.
fn nearest<'a>(key: &str, candidates: &[&'a str]) -> Option<&'a str> {
    if let Some(&name) = candidates
        .iter()
        .find(|name| key.starts_with(**name) || name.starts_with(key))
    {
        return Some(name);
    }
    let (best, distance) = candidates
        .iter()
        .map(|&name| (name, shiba_diag::edit_distance(key, name)))
        .min_by_key(|(_, distance)| *distance)?;
    (distance <= key.len().max(best.len()) / 2).then_some(best)
}

/// The shiba equivalent of the Cargo key an `unknown field` message names.
fn rust_key_pointer(message: &str) -> Option<&'static str> {
    let (_, rest) = message.split_once("unknown field `")?;
    let (key, expected) = rest.split_once('`')?;
    RUST_KEYS
        .iter()
        .find(|(name, table, _)| *name == key && expected.contains(table))
        .map(|&(_, _, note)| note)
}

/// The span of the dependency key `name`: the first line that starts with it
/// and then `=`, falling back to the first occurrence.
fn find_dep_span(text: &str, id: FileId, name: &str) -> Span {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let key = trimmed.trim_start_matches('"');
        if key.starts_with(name)
            && key[name.len()..]
                .trim_start_matches('"')
                .trim_start()
                .starts_with('=')
        {
            let lo = offset + (line.len() - trimmed.len()) + (trimmed.len() - key.len());
            return Span::new(id, lo as u32, (lo + name.len()) as u32);
        }
        offset += line.len();
    }
    find_span(text, id, name)
}

/// The span of the first `"needle"` in `text`, without the quotes.
fn find_quoted(text: &str, id: FileId, needle: &str) -> Span {
    match text.find(&format!("\"{needle}\"")) {
        Some(index) => Span::new(id, index as u32 + 1, (index + needle.len() + 1) as u32),
        None => find_span(text, id, needle),
    }
}

/// The span of the first `needle` in `text`.
fn find_span(text: &str, id: FileId, needle: &str) -> Span {
    match text.find(needle) {
        Some(index) => Span::new(id, index as u32, (index + needle.len()) as u32),
        None => Span::new(id, 0, 0),
    }
}

// ---- the schema -----------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    package: RawPackage,
    #[serde(default)]
    dependencies: BTreeMap<String, toml::Value>,
    /// cargo's spelling, which SPEC 07 documents; the underscore is
    /// the alias.
    #[serde(default, alias = "dev-dependencies")]
    dev_dependencies: BTreeMap<String, toml::Value>,
    #[serde(default)]
    features: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    profile: BTreeMap<String, RawProfile>,
    #[serde(default)]
    lints: BTreeMap<String, String>,
    #[serde(default)]
    bin: Vec<RawBin>,
    #[serde(default)]
    resources: resources::Raw,
    #[serde(default)]
    windows: Option<RawWindows>,
    #[serde(default)]
    bundle: Option<bundle::Raw>,
}

/// The `[windows]` table as the manifest writes it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawWindows {
    #[serde(default)]
    icon: Option<toml::Spanned<String>>,
    #[serde(default)]
    manifest: Option<toml::Spanned<String>>,
    #[serde(default)]
    product_name: Option<toml::Spanned<String>>,
    #[serde(default)]
    file_description: Option<toml::Spanned<String>>,
    #[serde(default)]
    company_name: Option<toml::Spanned<String>>,
    #[serde(default)]
    copyright: Option<toml::Spanned<String>>,
}

/// One `[[bin]]` entry as the manifest writes it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBin {
    name: String,
    #[serde(default)]
    path: Option<String>,
}

/// A field that may be written as one string or as a list of them.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl Default for OneOrMany {
    fn default() -> OneOrMany {
        OneOrMany::Many(Vec::new())
    }
}

impl OneOrMany {
    fn into_vec(self) -> Vec<String> {
        match self {
            OneOrMany::One(one) => vec![one],
            OneOrMany::Many(many) => many,
        }
    }
}

/// One `[dependencies.go]` entry as the manifest writes it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFFIDep {
    path: String,
}

/// One `[dependencies.rust]` entry as the manifest writes it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRustDep {
    path: String,
    #[serde(default)]
    header: Option<String>,
    #[serde(default)]
    features: OneOrMany,
}

/// One `[dependencies.c]` entry as the manifest writes it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCDep {
    header: String,
    #[serde(default)]
    sources: OneOrMany,
    #[serde(default)]
    include: OneOrMany,
    #[serde(default)]
    link: OneOrMany,
    #[serde(default, rename = "static")]
    static_libs: OneOrMany,
    #[serde(default, rename = "pkg-config")]
    pkg_config: Option<String>,
    #[serde(default)]
    feature: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPackage {
    name: String,
    version: toml::Spanned<String>,
    #[serde(default)]
    edition: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    shibac: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawDep {
    Version(String),
    Detailed(RawDepDetail),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDepDetail {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    git: Option<String>,
    #[serde(default)]
    rev: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    registry: Option<String>,
    #[serde(default)]
    features: Vec<String>,
    #[serde(default, rename = "default-features", alias = "default_features")]
    default_features: Option<bool>,
    #[serde(default)]
    optional: Option<bool>,
    #[serde(default)]
    package: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfile {
    #[serde(default)]
    opt: Option<u8>,
    #[serde(default)]
    panic: Option<String>,
    #[serde(default)]
    backend: Option<String>,
    #[serde(default)]
    lto: Option<String>,
    // TOML spells this `overflow-checks`; serde renames it to the field.
    #[serde(default, rename = "overflow-checks")]
    overflow_checks: Option<bool>,
    #[serde(default, rename = "target-cpu")]
    target_cpu: Option<String>,
    #[serde(default)]
    strip: Option<RawStrip>,
    #[serde(default)]
    deps: Option<RawProfileDeps>,
}

/// `[profile.dev.deps]`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfileDeps {
    #[serde(default)]
    opt: Option<u8>,
}

/// `strip = true` or `strip = "symbols"`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawStrip {
    Bool(bool),
    Name(String),
}
