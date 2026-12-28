//! Walking a manifest's dependencies: a directory, a repository or a registry.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use rustc_hash::FxHashMap;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_span::{FileId, SourceMap, Span};

use crate::git;
use crate::manifest::{DepSpec, Manifest, Turn, MANIFEST};
use crate::registry;
use crate::semver::{Version, VersionReq};

/// One package of the graph.
#[derive(Debug, Clone)]
pub struct Package {
    pub manifest: Manifest,
    /// The directory holding the package's `shiba.toml`.
    pub root: PathBuf,
    /// The packages it depends on, as indices into the graph, one for each of
    /// the manifest's `dependencies`.
    pub deps: Vec<usize>,
    /// The optional dependencies that are off, which `dependencies` lacks.
    pub off: Vec<String>,
    /// Where the package came from.
    pub source: Source,
    /// The features it has on, sorted; none before [`enable_features`].
    pub features: Vec<String>,
}

/// Where a package of the graph was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The package being built.
    Root,
    /// A directory a `path` dependency named.
    Path,
    /// A checkout of `url`, at `commit`.
    Git { url: String, commit: String },
    /// An unpacked tarball from the registry at `url` (SPEC §12.3).
    Registry {
        url: String,
        version: String,
        /// `sha256:<hex>` of the tarball the registry published.
        checksum: String,
    },
}

/// What `shiba.lock` pins for one package.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pinned {
    /// The commit a `git` dependency was resolved at.
    pub commit: Option<String>,
    /// The version a registry dependency was resolved at.
    pub version: Option<String>,
    /// The tarball's `sha256:<hex>`, as the registry indexed it.
    pub checksum: Option<String>,
}

/// What a lockfile pins, by package name and major version, so that two majors
/// of one package can both be held.
#[derive(Debug, Clone, Default)]
pub struct Locked {
    entries: HashMap<(String, u64), Pinned>,
}

impl Locked {
    #[must_use]
    pub fn new() -> Locked {
        Locked::default()
    }

    /// The pins of `root/shiba.lock`, when it has one that reads.
    #[must_use]
    pub fn read(root: &Path) -> Locked {
        let Ok(text) = crate::lockfile::read_regular(&root.join(crate::LOCKFILE)) else {
            return Locked::new();
        };
        let Ok(lockfile) = crate::Lockfile::parse(&text) else {
            return Locked::new();
        };
        Locked::of(&lockfile)
    }

    /// The pins of `lockfile`.
    #[must_use]
    pub fn of(lockfile: &crate::Lockfile) -> Locked {
        let mut entries = HashMap::new();
        for package in &lockfile.packages {
            let Some(version) = Version::parse(&package.version) else {
                continue;
            };
            let mut pinned = Pinned {
                version: Some(package.version.clone()),
                ..Pinned::default()
            };
            if let Some((_, commit)) = package.source.rsplit_once('#') {
                if package.source.starts_with("git+") {
                    pinned.commit = Some(commit.to_string());
                }
            }
            if package.source.starts_with("registry+") {
                pinned.checksum = Some(package.checksum.clone());
            }
            entries.insert((package.name.clone(), version.major), pinned);
        }
        Locked { entries }
    }

    /// What the lock pins for `name` at `major`.
    #[must_use]
    pub fn get(&self, name: &str, major: u64) -> Option<&Pinned> {
        self.entries.get(&(name.to_string(), major))
    }

    /// The same pins without `name`, which `shibac update <name>` re-resolves.
    #[must_use]
    pub fn without(&self, name: Option<&str>) -> Locked {
        let entries = self
            .entries
            .iter()
            // `None` drops every pin; `Some(name)` only that package's.
            .filter(|((held, _), _)| name.is_some_and(|name| held != name))
            .map(|(key, pinned)| (key.clone(), pinned.clone()))
            .collect();
        Locked { entries }
    }
}

/// How a resolve treats the lockfile and the network.
#[derive(Debug, Clone, Default)]
pub struct ResolveOptions {
    /// What `shiba.lock` pins.
    pub locked: Locked,
    /// Read only the cache and the lock: `--offline` or `SHIBA_OFFLINE=1`.
    pub offline: bool,
}

/// Resolve `root` and everything it depends on, dependencies first.
///
/// An optional dependency is in the graph if any features of the root turn it
/// on, so the graph does not depend on which are on ([`enable_features`]).
///
/// `None` means at least one diagnostic was emitted: a manifest that does not
/// parse, a cycle, or two packages with one name.
pub fn resolve(root: &Path, sink: &mut ErrorSink) -> Option<Vec<Package>> {
    resolve_in(
        root,
        sink,
        &mut SourceMap::new(),
        &ResolveOptions::default(),
    )
}

/// [`resolve`] under `options`, for a caller that does not keep the sources.
pub fn resolve_with(
    root: &Path,
    sink: &mut ErrorSink,
    options: &ResolveOptions,
) -> Option<Vec<Package>> {
    resolve_in(root, sink, &mut SourceMap::new(), options)
}

/// [`resolve`], registering each manifest in `sources` so that the
/// diagnostics' spans point into real files, honouring what `options.locked`
/// pins and refusing the network when `options.offline` is set.
pub fn resolve_in(
    root: &Path,
    sink: &mut ErrorSink,
    sources: &mut SourceMap,
    options: &ResolveOptions,
) -> Option<Vec<Package>> {
    resolve_within(root, sink, sources, options, MOST_WALKS)
}

/// More walks than any graph takes: each but the last finds something new.
const MOST_WALKS: usize = 10_000;

/// [`resolve_in`] with at most `most` walks.
pub(crate) fn resolve_within(
    root: &Path,
    sink: &mut ErrorSink,
    sources: &mut SourceMap,
    options: &ResolveOptions,
    most: usize,
) -> Option<Vec<Package>> {
    // A requirement found late (in a registry package, or deeper in the
    // graph) can change what an earlier one should pick, so the walk repeats
    // with every requirement seen so far until it finds no new one.
    let mut cache = registry::Cache::default();
    let mut wanted = Wanted::default();
    let mut local = Local::default();
    // The optional dependencies known to be on, which more walks find.
    let mut turned = Turned::default();
    // Whether some were found before the last new requirement, which may have
    // changed what turns them on.
    let mut carried = false;
    let mut exact = false;
    // What was asked for where a walk began again after an error.
    let mut tried: Vec<Wanted> = Vec::new();
    for _ in 0..most {
        let mut scratch = ErrorSink::new();
        let mut scratch_sources = sources.clone();
        let mut resolver = Resolver {
            sink: &mut scratch,
            sources: &mut scratch_sources,
            options,
            wanted: &wanted,
            local: &local,
            turned: &turned,
            seen: Wanted::default(),
            cache: &mut cache,
            packages: Vec::new(),
            done: FxHashMap::default(),
            stack: Vec::new(),
            names: FxHashMap::default(),
            ids: FxHashMap::default(),
            found_local: Local::default(),
        };
        let found = resolver.visit(root, Source::Root);
        let seen = std::mem::take(&mut resolver.seen);
        let packages = std::mem::take(&mut resolver.packages);
        let found_local = std::mem::take(&mut resolver.found_local);
        let known = local.len();
        for (key, found) in found_local {
            // The first place stays, so that the walks come to an end.
            local.entry(key).or_insert(found);
        }
        if local.len() > known {
            // What a package that is replaced now asked for does not count.
            wanted.clear();
            turned.clear();
            carried = false;
            continue;
        }
        let mut grew = false;
        for (key, reqs) in &seen {
            let held = wanted.entry(key.clone()).or_default();
            for req in reqs {
                if !held.contains(req) {
                    held.push(req.clone());
                    grew = true;
                }
            }
        }
        if grew {
            // Another version may turn on others.
            if exact {
                turned.clear();
            }
            carried = !turned.is_empty();
            continue;
        }
        if found.is_some() && !scratch.has_errors() {
            undefined_features(&packages, &mut scratch);
            if !scratch.has_errors() && turn_on(&packages, &mut turned) {
                continue;
            }
        }
        if found.is_none() || scratch.has_errors() {
            // A version that is gone may have asked for what is at fault, or
            // turned it on. Beginning the same way twice would not end.
            let is_gone = |(key, reqs): (&(String, String), &Vec<VersionReq>)| {
                let seen = seen.get(key);
                (reqs.iter()).any(|req| seen.is_none_or(|seen| !seen.contains(req)))
            };
            if (carried || wanted.iter().any(is_gone)) && !tried.contains(&seen) {
                exact |= carried;
                carried = false;
                turned.clear();
                wanted.clone_from(&seen);
                tried.push(seen);
                continue;
            }
        }
        *sources = scratch_sources;
        let failed = scratch.has_errors();
        sink.extend(scratch.take());
        if found.is_none() || failed {
            return None;
        }
        return Some(packages);
    }
    sink.emit(Diagnostic::error(
        codes::E1007,
        Span::dummy(),
        format!("the dependencies of `{}` do not settle: {most} walks over them each found another requirement", root.display()),
    ));
    None
}

/// Make `turned` the optional dependencies that all the root's features turn
/// on in `packages`; whether that changed it. New ones go in before any go out.
fn turn_on(packages: &[Package], turned: &mut Turned) -> bool {
    let Some(root) = packages.last() else {
        return false;
    };
    let Ok(active) = activate(packages, &root.manifest.features, false) else {
        return false;
    };
    let mut more = false;
    let mut on = Turned::default();
    for (package, active) in packages.iter().zip(active) {
        for name in active.optional {
            let is_new = package.off.contains(&name);
            more |= is_new;
            if is_new {
                (turned.entry(package.root.clone()).or_default()).insert(name.clone());
            }
            on.entry(package.root.clone()).or_default().insert(name);
        }
    }
    if more {
        return true;
    }
    // Those of packages that are gone do no harm.
    let is_stale = packages[..packages.len() - 1].iter().any(|package| {
        let on = on.get(&package.root);
        (turned.get(&package.root).into_iter().flatten()).any(|name| {
            package.manifest.is_optional(name) && on.is_none_or(|on| !on.contains(name))
        })
    });
    if is_stale {
        *turned = on;
    }
    is_stale
}

/// Report each feature a package asks of a dependency that does not define it.
fn undefined_features(packages: &[Package], sink: &mut ErrorSink) {
    for package in packages {
        let by = &package.manifest.package.name;
        for (dependency, &index) in package.manifest.dependencies.iter().zip(&package.deps) {
            let target = &packages[index].manifest;
            let mut asked: Vec<&str> = (dependency.features().iter().map(String::as_str))
                .chain(
                    (package.manifest.feature_sets.values().flatten())
                        .filter_map(|other| match Turn::of(other) {
                            Turn::In { dep, feature, .. } => Some((dep, feature)),
                            _ => None,
                        })
                        .filter(|(dep, _)| *dep == dependency.name)
                        .map(|(_, feature)| feature),
                )
                .filter(|feature| !target.feature_sets.contains_key(*feature))
                .collect();
            asked.sort_unstable();
            asked.dedup();
            for feature in asked {
                let defined = if target.features.is_empty() {
                    "none".to_string()
                } else {
                    target.features.join(", ")
                };
                sink.emit(Diagnostic::error(
                    codes::E1004,
                    dependency.span,
                    format!(
                        "`{by}` asks for feature `{feature}` of `{}`, whose `[features]` defines {defined}",
                        target.package.name
                    ),
                ));
            }
        }
    }
}

/// What is on in one package.
struct Active {
    features: Vec<String>,
    optional: BTreeSet<String>,
    /// Which of its `deps` are on.
    deps: Vec<bool>,
}

/// What is on in each package, as Cargo has it: the root's features are from
/// `requested` and `no_default`, any other's from what all its dependents ask
/// for, with its `default` unless each of them says `default-features = false`.
/// What an optional dependency that is off asks for does not count.
fn activate(
    packages: &[Package],
    requested: &[String],
    no_default: bool,
) -> Result<Vec<Active>, String> {
    let mut asked: Vec<Vec<String>> = vec![Vec::new(); packages.len()];
    let mut defaults = vec![false; packages.len()];
    let mut used = vec![false; packages.len()];
    if let Some(root) = packages.len().checked_sub(1) {
        asked[root] = requested.to_vec();
        defaults[root] = !no_default;
        used[root] = true;
    }
    let mut out = Vec::new();
    // A package comes after its dependencies, so all that depend on it have
    // had their turn before it.
    for at in (0..packages.len()).rev() {
        let package = &packages[at];
        let found = package
            .manifest
            .feature_closure(&asked[at], !defaults[at])?;
        let mut deps = Vec::new();
        for (dependency, &index) in package.manifest.dependencies.iter().zip(&package.deps) {
            let name = dependency.name.as_str();
            let on = used[at] && (!dependency.optional || found.deps.contains(name));
            deps.push(on);
            if !on {
                continue;
            }
            used[index] = true;
            defaults[index] |= dependency.default_features;
            asked[index].extend_from_slice(dependency.features());
            let turned_on = found.others.iter().filter(|(dep, _)| *dep == name);
            asked[index].extend(turned_on.map(|(_, feature)| (*feature).to_string()));
        }
        let mut features = found.on;
        features.sort();
        out.push(Active {
            features,
            optional: found.deps.iter().map(ToString::to_string).collect(),
            deps,
        });
    }
    out.reverse();
    Ok(out)
}

/// Set each package's features and take out the optional dependencies that are
/// off, with the packages that only they need.
///
/// `Err` names a requested feature the root does not define.
pub fn enable_features(
    packages: &mut Vec<Package>,
    requested: &[String],
    no_default: bool,
) -> Result<(), String> {
    let active = activate(packages, requested, no_default)?;
    let mut used = vec![false; packages.len()];
    if let Some(root) = used.last_mut() {
        *root = true;
    }
    for (at, active) in active.into_iter().enumerate().rev() {
        let package = &mut packages[at];
        package.features = active.features;
        let mut on = active.deps.iter().copied();
        let (mut kept, mut off) = (Vec::new(), Vec::new());
        for dependency in std::mem::take(&mut package.manifest.dependencies) {
            if on.next() == Some(true) {
                kept.push(dependency);
            } else {
                off.push(dependency.name);
            }
        }
        // A dev-dependency may have the same name.
        off.retain(|name| kept.iter().all(|kept| kept.name != *name));
        package.off.extend(off);
        package.manifest.dependencies = kept;
        let mut on = active.deps.into_iter();
        package.deps.retain(|_| on.next() == Some(true));
        if used[at] {
            for &dep in &package.deps {
                used[dep] = true;
            }
        }
    }
    // Where each package that stays goes.
    let places: Vec<usize> = (used.iter())
        .scan(0, |next, &used| {
            let place = *next;
            *next += usize::from(used);
            Some(place)
        })
        .collect();
    let mut used = used.into_iter();
    packages.retain(|_| used.next() == Some(true));
    for dep in packages.iter_mut().flat_map(|package| &mut package.deps) {
        *dep = places[*dep];
    }
    Ok(())
}

/// Why a dependency that is off is asked for.
fn if_off(dependency: &crate::Dependency) -> &'static str {
    if dependency.optional {
        "; it is optional, and is needed even when it is off, since `shiba.lock` lists every \
         dependency that a feature can turn on"
    } else {
        ""
    }
}

/// The optional dependencies that are on, by the directory of their package.
type Turned = FxHashMap<PathBuf, BTreeSet<String>>;

/// Every registry requirement on a package, by registry URL and name.
type Wanted = FxHashMap<(String, String), Vec<VersionReq>>;

/// The directory and version of each `path` package, by name and major.
type Local = FxHashMap<(String, u64), (PathBuf, Version)>;

struct Resolver<'a> {
    sink: &'a mut ErrorSink,
    sources: &'a mut SourceMap,
    options: &'a ResolveOptions,
    /// The requirements the previous walk found.
    wanted: &'a Wanted,
    /// The `path` packages the previous walks found: they stand in for the registry's.
    local: &'a Local,
    /// The optional dependencies the previous walks turned on. All of the root's are.
    turned: &'a Turned,
    /// The ones this walk finds.
    found_local: Local,
    /// The requirements this walk finds.
    seen: Wanted,
    cache: &'a mut registry::Cache,
    packages: Vec<Package>,
    /// The package each finished directory resolved to.
    done: FxHashMap<PathBuf, usize>,
    /// The directories being resolved, outermost first.
    stack: Vec<PathBuf>,
    /// The directory each `name@major` was first seen in.
    names: FxHashMap<(String, u64), PathBuf>,
    /// The file a manifest's spans belong to, one per directory.
    ids: FxHashMap<PathBuf, FileId>,
}

impl Resolver<'_> {
    fn visit(&mut self, root: &Path, source: Source) -> Option<usize> {
        let root = normalize(root);
        if let Some(&index) = self.done.get(&root) {
            return Some(index);
        }
        if let Some(position) = self.stack.iter().position(|entry| *entry == root) {
            let span = Span::new(self.ids.get(&root).copied().unwrap_or(FileId(0)), 0, 0);
            let mut chain: Vec<String> = self.stack[position..]
                .iter()
                .map(|entry| entry.display().to_string())
                .collect();
            chain.push(root.display().to_string());
            self.sink.emit(Diagnostic::error(
                codes::E1006,
                span,
                format!(
                    "these packages depend on each other: {}",
                    chain.join(" -> ")
                ),
            ));
            return None;
        }
        let path = root.join(MANIFEST);
        let text = match crate::lockfile::read_regular(&path) {
            Ok(text) => text,
            Err(why) => {
                self.sink.emit(Diagnostic::error(
                    codes::E1001,
                    Span::dummy(),
                    format!("cannot read `{}`: {why}", path.display()),
                ));
                return None;
            }
        };
        let id = self.sources.add_file(&path, text.clone());
        self.ids.insert(root.clone(), id);
        let (manifest, mut sink) = Manifest::parse(&text, id);
        self.sink.extend(sink.take());
        let mut manifest = manifest?;
        let name = manifest.package.name.clone();
        for bin in &mut manifest.bins {
            bin.infer_path(&root, &name);
        }
        // `[[bin]] name = "<package>"` is the package's own program.
        manifest
            .bins
            .retain(|bin| !(bin.inferred && bin.path == Path::new("src/main.shiba")));
        if source == Source::Path {
            let package = &manifest.package;
            (self.found_local)
                .entry((package.name.clone(), package.version.major))
                .or_insert_with(|| (root.clone(), package.version.clone()));
        }
        let major = manifest.package.version.major;
        match self.names.get(&(name.clone(), major)) {
            Some(first) if *first != root => {
                let first = first.display().to_string();
                self.sink.emit(Diagnostic::error(
                    codes::E1007,
                    Span::new(id, 0, 0),
                    format!(
                        "`{name} {major}` is declared in `{first}` and in `{}`",
                        root.display()
                    ),
                ));
                return None;
            }
            Some(_) => {}
            None => {
                self.names.insert((name, major), root.clone());
            }
        }
        let local = matches!(source, Source::Root | Source::Path);
        if !local && !self.cache.safe.contains(&root) {
            if !self.native_decls_are_safe(&root, &manifest, id) {
                return None;
            }
            self.cache.safe.insert(root.clone());
        }
        self.stack.push(root.clone());
        let mut off = Vec::new();
        if source != Source::Root {
            let on = self.turned.get(&root);
            manifest.dependencies.retain(|dependency| {
                let stays =
                    !dependency.optional || on.is_some_and(|on| on.contains(&dependency.name));
                if !stays {
                    off.push(dependency.name.clone());
                }
                stays
            });
        }
        let mut deps = Vec::new();
        for dependency in &manifest.dependencies {
            // Only a local package may name a directory.
            if !local && matches!(dependency.spec, DepSpec::Path { .. }) {
                self.sink.emit(Diagnostic::error(
                    codes::E1002,
                    dependency.span,
                    format!(
                        "`{}` is a `path` dependency of `{}`, which is not a path package; only a local package may use `path`",
                        dependency.name, manifest.package.name
                    ),
                ));
                continue;
            }
            let Some((dep_root, dep_source)) = self.dependency(&root, dependency, local) else {
                continue;
            };
            if let Some(index) = self.visit(&dep_root, dep_source) {
                let found = &self.packages[index].manifest.package.name;
                if found != dependency.package_name() {
                    let what = match &dependency.package {
                        Some(package) => format!("`package = \"{package}\"`"),
                        None => format!("dependency key `{}`", dependency.name),
                    };
                    self.sink.emit(Diagnostic::error(
                        codes::E1011,
                        dependency.span,
                        format!("{what} is not the package's name `{found}`"),
                    ));
                }
                deps.push(index);
            }
        }
        self.stack.pop();
        let index = self.packages.len();
        self.packages.push(Package {
            manifest,
            root: root.clone(),
            deps,
            off,
            source,
            features: Vec::new(),
        });
        self.done.insert(root, index);
        Some(index)
    }

    /// What a git or registry package declares for native code stays
    /// plain: paths under its own root, bare library names, plain names.
    fn native_decls_are_safe(&mut self, root: &Path, manifest: &Manifest, id: FileId) -> bool {
        let base = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let mut problem = None;
        let plain = |text: &str| {
            !text.is_empty()
                && !text.starts_with('-')
                && text
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '+' | '-'))
        };
        let names = manifest
            .c_deps
            .iter()
            .map(|dep| &dep.name)
            .chain(manifest.go_deps.iter().map(|dep| &dep.name))
            .chain(manifest.zig_deps.iter().map(|dep| &dep.name))
            .chain(manifest.rust_deps.iter().map(|dep| &dep.name));
        for name in names {
            if name.is_empty() || name.contains(['/', '\\']) || name.contains("..") {
                problem = Some(format!("dependency name `{name}` is not a plain name"));
            }
        }
        for dep in &manifest.c_deps {
            for lib in &dep.link {
                if !plain(lib) {
                    problem = Some(format!(
                        "link name `{lib}` of `{}` is not a bare library name",
                        dep.name
                    ));
                }
            }
            if let Some(module) = &dep.pkg_config {
                if !plain(module) {
                    problem = Some(format!(
                        "`pkg_config` value `{module}` of `{}` is not a plain module name",
                        dep.name
                    ));
                }
            }
        }
        for (path, _) in crate::lockfile::native_paths(manifest) {
            // On Windows `/etc` and `C:x` are not absolute, yet the one names
            // the current drive's root and the other a drive's current
            // directory: a root or a prefix leaves the package too.
            let escapes = path.is_absolute()
                || path.components().any(|part| {
                    matches!(
                        part,
                        std::path::Component::ParentDir
                            | std::path::Component::RootDir
                            | std::path::Component::Prefix(_)
                    )
                })
                || root
                    .join(&path)
                    .canonicalize()
                    .is_ok_and(|real| !real.starts_with(&base));
            if escapes {
                problem = Some(format!(
                    "native path `{}` is outside the package; a git or registry package may not reach outside its own directory",
                    path.display()
                ));
            }
        }
        if problem.is_none() {
            if let Some(link) = crate::lockfile::escaping_symlink(root, manifest) {
                problem = Some(format!(
                    "symlink `{}` points outside the package; a git or registry package may not contain one",
                    link.display()
                ));
            }
        }
        if let Some(why) = problem {
            self.sink
                .emit(Diagnostic::error(codes::E1002, Span::new(id, 0, 0), why));
            return false;
        }
        true
    }

    /// Where `dependency` comes from, or `None` once a diagnostic says why not.
    fn dependency(
        &mut self,
        root: &Path,
        dependency: &crate::Dependency,
        local: bool,
    ) -> Option<(PathBuf, Source)> {
        match &dependency.spec {
            DepSpec::Path { path, .. } => Some((root.join(path), Source::Path)),
            DepSpec::Git {
                url,
                rev,
                tag,
                branch,
                ..
            } => {
                let selector = match (rev.as_deref(), tag.as_deref(), branch.as_deref()) {
                    (Some(name), _, _) => git::Selector::Rev(name),
                    (None, Some(name), _) => git::Selector::Tag(name),
                    (None, None, Some(name)) => git::Selector::Branch(name),
                    (None, None, None) => git::Selector::Head,
                };
                let pinned = self.options.locked.get(dependency.package_name(), 0);
                let locked = pinned.and_then(|pinned| pinned.commit.as_deref());
                match git::fetch(url, selector, locked, local, self.options.offline) {
                    Ok(checkout) => Some((
                        checkout.root,
                        Source::Git {
                            url: url.clone(),
                            commit: checkout.commit,
                        },
                    )),
                    Err(why) => {
                        self.sink.emit(Diagnostic::error(
                            codes::E1002,
                            dependency.span,
                            format!(
                                "`{}` could not be fetched: {why}{}",
                                dependency.name,
                                if_off(dependency)
                            ),
                        ));
                        None
                    }
                }
            }
            DepSpec::Registry {
                version, registry, ..
            } => {
                // One that names its registry, or several majors, asks for the registry's.
                let next = |major| Version {
                    major: major + 1,
                    minor: 0,
                    patch: 0,
                    pre: Vec::new(),
                };
                let near = (version.major())
                    .filter(|major| registry.is_none() && !version.matches(&next(*major)))
                    .and_then(|major| {
                        let name = dependency.package_name().to_string();
                        self.local.get(&(name, major))
                    })
                    .filter(|(near, own)| near != root && version.matches(own));
                if let Some((near, _)) = near {
                    return Some((near.clone(), Source::Path));
                }
                let found = match registry::find(registry.as_deref()) {
                    Ok(found) => found,
                    Err(why) => {
                        self.sink.emit(Diagnostic::error(
                            codes::E1002,
                            dependency.span,
                            format!("`{}` could not be installed: {why}", dependency.name),
                        ));
                        return None;
                    }
                };
                let pinned = version
                    .major()
                    .and_then(|major| self.options.locked.get(dependency.package_name(), major));
                let key = (found.index.clone(), dependency.package_name().to_string());
                let seen = self.seen.entry(key.clone()).or_default();
                if !seen.contains(version) {
                    seen.push(version.clone());
                }
                let request = registry::Request {
                    name: dependency.package_name(),
                    req: version,
                    others: self.wanted.get(&key).map_or(&[], Vec::as_slice),
                    pinned_version: pinned.and_then(|pinned| pinned.version.as_deref()),
                    pinned_checksum: pinned.and_then(|pinned| pinned.checksum.as_deref()),
                    offline: self.options.offline,
                };
                let installed = registry::install(&found, &request, self.cache);
                match installed {
                    Ok(installed) => Some((
                        installed.root,
                        Source::Registry {
                            url: found.index,
                            version: installed.version.to_string(),
                            checksum: installed.checksum,
                        },
                    )),
                    Err(refused) => {
                        let code = if refused.conflict {
                            codes::E1007
                        } else {
                            codes::E1002
                        };
                        self.sink.emit(Diagnostic::error(
                            code,
                            dependency.span,
                            format!(
                                "`{}` could not be installed: {}{}",
                                dependency.name,
                                refused.why,
                                if_off(dependency)
                            ),
                        ));
                        None
                    }
                }
            }
        }
    }
}

/// `path` with `.` and `..` folded away, without touching the filesystem.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}
