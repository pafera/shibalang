//! Walking a manifest's dependencies: a directory, a repository or a registry.

use std::collections::hash_map::Entry;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_span::{FileId, SourceMap, Span};

use crate::git;
use crate::manifest::{DepSpec, Manifest, PackageMeta, MANIFEST};
use crate::registry;
use crate::semver::{Comparator, Op, Version, VersionReq};
use crate::solve::{self, Broken, Key, Packages, Place, Target, Unsolved, Wanted};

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
    /// The URL of that registry.
    pub registry: Option<String>,
    /// The URL of the repository, and `?` with the selectors that led to the
    /// commit; a lock of an older version has the URL alone.
    pub repository: Option<String>,
}

/// What a lockfile says of a `git` dependency.
enum Pin<'a> {
    /// Nothing: it is new, or asks for something else now.
    New,
    Commit(&'a str),
    /// One of these: an older lock does not say which, or for which tag, or a merge left both.
    OneOf(Vec<&'a str>),
}

/// What a lockfile pins: each package's name, version and place.
#[derive(Debug, Clone, Default)]
pub struct Locked {
    entries: Vec<(String, Version, Pinned)>,
    /// Whether there is a lock that cannot be read, or an entry of it.
    unread: bool,
}

impl Locked {
    #[must_use]
    pub fn new() -> Locked {
        Locked::default()
    }

    /// The pins of `root/shiba.lock`. One that cannot be read pins nothing, and
    /// is an error once a `git` or registry dependency is resolved.
    #[must_use]
    pub fn read(root: &Path) -> Locked {
        let unread = Locked {
            unread: true,
            ..Locked::default()
        };
        match crate::lockfile::read_regular(&root.join(crate::LOCKFILE)) {
            Ok(text) if text.trim().is_empty() => unread,
            Ok(text) => crate::Lockfile::parse(&text).map_or(unread, |found| Locked::of(&found)),
            Err(why) if why.kind() == std::io::ErrorKind::NotFound => Locked::new(),
            Err(_) => unread,
        }
    }

    /// The pins of `lockfile`.
    #[must_use]
    pub fn of(lockfile: &crate::Lockfile) -> Locked {
        let mut entries = Vec::new();
        let mut unread = false;
        for package in &lockfile.packages {
            let git = package.source.strip_prefix("git+");
            let place = git.and_then(|git| git.rsplit_once('#'));
            let version = Version::parse(&package.version);
            let fetched = git.is_some() || package.source.starts_with("registry+");
            unread |= git.is_some() && place.is_none() || fetched && version.is_none();
            let Some(version) = version else {
                continue;
            };
            let mut pinned = Pinned {
                version: Some(package.version.clone()),
                ..Pinned::default()
            };
            if let Some((repository, commit)) = place {
                pinned.commit = Some(commit.to_string());
                pinned.repository = Some(repository.to_string());
            }
            if let Some(url) = package.source.strip_prefix("registry+") {
                pinned.checksum = Some(package.checksum.clone());
                pinned.registry = Some(url.to_string());
            }
            entries.push((package.name.clone(), version, pinned));
        }
        Locked { entries, unread }
    }

    /// Whether the lock has a version of the package `key` from its registry.
    fn is_from(&self, (url, name): &Key) -> bool {
        (self.entries.iter())
            .any(|(held, _, pinned)| held == name && pinned.registry.as_ref() == Some(url))
    }

    /// The versions the lock names for the package `key`, highest first, with
    /// their checksums: those of its registry, or else those of any other, so
    /// that a new URL does not change a version silently.
    fn versions(&self, key: &Key) -> Vec<(Version, &str)> {
        let (url, name) = key;
        let is_from = self.is_from(key);
        let mut found: Vec<(Version, &str)> = (self.entries.iter())
            .filter(|(held, ..)| held == name)
            .filter(|(.., pinned)| !is_from || pinned.registry.as_ref() == Some(url))
            .filter_map(|(_, version, pinned)| Some((version.clone(), pinned.checksum.as_deref()?)))
            .collect();
        found.sort_by(|left, right| right.0.cmp(&left.0));
        found
    }

    /// The checksum the lock has for `version` of the package `key`, if it has only
    /// others than `checksum`, and those from other registries.
    fn other_bytes(&self, key: &Key, version: &Version, checksum: &str) -> Option<&str> {
        let (url, name) = key;
        let mut pinned = (self.entries.iter())
            .filter(|(held, own, _)| held == name && own == version)
            .filter_map(|(.., pinned)| {
                Some((pinned.registry.as_ref()?, pinned.checksum.as_deref()?))
            })
            .peekable();
        let first = pinned.peek()?.1;
        // One from this registry is compared when it is installed.
        (pinned.all(|(from, held)| from != url && held != checksum)).then_some(first)
    }

    /// The `path` packages that the lock names.
    fn local(&self) -> impl Iterator<Item = (String, u64)> + '_ {
        (self.entries.iter())
            .filter(|(.., pinned)| pinned.checksum.is_none() && pinned.commit.is_none())
            .map(|(name, version, _)| (name.clone(), version.major))
    }

    /// An error if the lock may pin something that is not known.
    fn is_read(&self) -> Result<(), String> {
        if self.unread {
            return Err(String::from("`shiba.lock` cannot be read, and may pin it; restore the file, or write a new one with `shibac update`"));
        }
        Ok(())
    }

    /// The commit of the package `name` that `selector` led to in `url`. The
    /// version is known only from the commit, so it takes no part.
    fn commit(&self, name: &str, url: &str, selector: git::Selector<'_>) -> Pin<'_> {
        let asked = selector.to_string();
        let (mut old, mut found) = (Vec::new(), BTreeSet::new());
        for (held, _, pinned) in &self.entries {
            let (Some(place), Some(commit)) = (&pinned.repository, &pinned.commit) else {
                continue;
            };
            // The commit that a `rev` names is not another one.
            if held != name || !selector.allows(commit) {
                continue;
            }
            // The URL may have a `?` too, and a selector has none.
            let named = place.rsplit_once('?').filter(|(at, _)| *at == url);
            if place == url {
                old.push(commit.as_str());
            } else if named.is_some_and(|(_, all)| all.split('&').any(|one| one == asked)) {
                found.insert(commit.as_str());
            }
        }
        match found.len() {
            0 => {}
            1 => return Pin::Commit(found.first().unwrap_or(&"")),
            // A merge left both.
            _ => return Pin::OneOf(found.into_iter().collect()),
        }
        match old[..] {
            [] => Pin::New,
            [commit] if !matches!(selector, git::Selector::Tag(_)) => Pin::Commit(commit),
            _ => Pin::OneOf(old),
        }
    }

    /// The same pins without `name`, which `shibac update <name>` re-resolves.
    #[must_use]
    pub fn without(&self, name: Option<&str>) -> Locked {
        // `None` drops every pin; `Some(name)` only that package's.
        let stays = |held: &String| name.is_some_and(|name| held != name);
        let entries = self.entries.iter().filter(|(held, ..)| stays(held));
        Locked {
            entries: entries.cloned().collect(),
            unread: self.unread && name.is_some(),
        }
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
    resolve_within(root, sink, sources, options, MOST_STEPS)
}

/// More steps than a graph that has an answer should take.
const MOST_STEPS: usize = 10_000;

/// [`resolve_in`] with at most `most` steps of the search for versions.
pub(crate) fn resolve_within(
    root: &Path,
    sink: &mut ErrorSink,
    sources: &mut SourceMap,
    options: &ResolveOptions,
    most: usize,
) -> Option<Vec<Package>> {
    let mut world = World::new(options);
    let place = Place::Path(normalize(root));
    world.find_local(&place);
    let (walk, solved) = solve::solve(&mut world, &place, most);
    // The registry's package does not replace one that is damaged or gone.
    let lost = match solved {
        Ok(()) => world.lost_from_lock(),
        Err(_) => world.missed.take(),
    };
    if let Some(near) = lost {
        read_manifest(&near, sources, sink);
        return None;
    }
    let turned = (walk.turned())
        .filter_map(|(place, on)| Some((world.root(place)?, on)))
        .collect();
    let (why, wanted) = match solved {
        Ok(()) => (None, Wanted::default()),
        Err((why, wanted)) => (Some(why), wanted),
    };
    let known = sink.diagnostics().len();
    // Errors of what is not broken do not count when something is.
    let mut aside = ErrorSink::new();
    let broken = matches!(why, Some(Unsolved::Unusable(_)));
    let walked = if broken { &mut aside } else { &mut *sink };
    let mut resolver = Resolver {
        sink: walked,
        sources,
        wanted: &wanted,
        picks: &walk.picks,
        turned: &turned,
        world: &mut world,
        packages: Vec::new(),
        done: FxHashMap::default(),
        stack: Vec::new(),
        names: FxHashMap::default(),
        ids: FxHashMap::default(),
    };
    let found = resolver.visit(root, Source::Root);
    let packages = std::mem::take(&mut resolver.packages);
    let has_errors = |sink: &ErrorSink| {
        (sink.diagnostics()[known..].iter()).any(|one| one.severity == shiba_diag::Severity::Error)
    };
    if found.is_some() && !has_errors(sink) {
        undefined_features(&packages, sink);
    }
    let shown = root.display();
    match why {
        Some(Unsolved::Unusable(broken)) => {
            let Broken { of, why } = &*broken;
            let found = aside.take();
            if found.iter().any(|one| one.message.contains(why)) {
                let others = [codes::E1006, codes::E1007];
                let found = found.into_iter();
                sink.extend(found.filter(|one| !others.contains(&one.code)));
            } else {
                let why = format!("a dependency of `{shown}` cannot be used: `{of}`: {why}");
                sink.emit(Diagnostic::error(codes::E1002, Span::dummy(), why));
            }
        }
        Some(Unsolved::Steps) => sink.emit(Diagnostic::error(
            codes::E1007,
            Span::dummy(),
            format!("no versions for the dependencies of `{shown}` were found within the limits of the search; narrower requirements in its `{MANIFEST}` make it shorter"),
        )),
        Some(_) if !has_errors(sink) => sink.emit(Diagnostic::error(
            codes::E1007,
            Span::dummy(),
            format!("no versions satisfy every requirement of the dependencies of `{shown}`"),
        )),
        _ => {}
    }
    (found.is_some() && !has_errors(sink)).then_some(packages)
}

/// Report each feature a package asks of a dependency that does not define it.
fn undefined_features(packages: &[Package], sink: &mut ErrorSink) {
    for package in packages {
        let by = &package.manifest.package.name;
        for (dependency, &index) in package.manifest.dependencies.iter().zip(&package.deps) {
            let target = &packages[index].manifest;
            let asked = solve::missing_features(&package.manifest, dependency, target);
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
        out.push(Active { features, deps });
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

/// The directory and version of each `path` package, by name and major.
type Local = FxHashMap<(String, u64), (PathBuf, Version)>;

/// What [`World::checkout`] is asked for: name, URL, selector, `local`.
type Asked = (String, String, String, bool);

/// The directory and the manifest of a package, or why it cannot be used.
type Read = Result<(PathBuf, Rc<Manifest>), Rc<Broken>>;

/// The packages on this machine and in the registries, each read once.
struct World<'a> {
    options: &'a ResolveOptions,
    /// The `path` packages, which stand in for the registry's.
    local: Local,
    has_new_local: bool,
    /// The directories of those that cannot be read, by the name asked for.
    lost: FxHashMap<String, PathBuf>,
    /// One of them that is needed.
    missed: Option<PathBuf>,
    cache: registry::Cache,
    registries: FxHashMap<String, registry::Registry>,
    manifests: FxHashMap<Place, Read>,
    versions: FxHashMap<Key, Result<Rc<[Version]>, Rc<Broken>>>,
    checkouts: FxHashMap<Asked, Result<git::Checkout, String>>,
}

impl<'a> World<'a> {
    fn new(options: &'a ResolveOptions) -> World<'a> {
        World {
            options,
            local: Local::default(),
            has_new_local: false,
            lost: FxHashMap::default(),
            missed: None,
            cache: registry::Cache::default(),
            registries: FxHashMap::default(),
            manifests: FxHashMap::default(),
            versions: FxHashMap::default(),
            checkouts: FxHashMap::default(),
        }
    }

    /// Find every `path` package under `root` before a registry is asked for
    /// anything, so that what stands in does not depend on the versions.
    fn find_local(&mut self, root: &Place) {
        // What is on comes first, which counts when two have one name.
        loop {
            self.has_new_local = false;
            solve::walk_local(self, root);
            if !self.has_new_local {
                break;
            }
        }
        // A registry package may turn on the rest.
        let mut open = vec![root.clone()];
        let mut seen = FxHashSet::default();
        while let Some(place) = open.pop() {
            let Ok(manifest) = self.manifest(&place) else {
                continue;
            };
            if !seen.insert(place.clone()) {
                continue;
            }
            for dependency in &manifest.dependencies {
                let (Place::Path(root), DepSpec::Path { path, .. }) = (&place, &dependency.spec)
                else {
                    continue;
                };
                if let Ok(Target::Place(near)) = self.target(&place, dependency) {
                    open.push(near);
                } else {
                    let name = dependency.package_name().to_string();
                    self.lost.insert(name, normalize(&root.join(path)));
                }
            }
        }
    }

    /// The directory of a `path` package that the lock has and that cannot be read.
    fn lost_from_lock(&self) -> Option<PathBuf> {
        let mut known = self.options.locked.local();
        let lost =
            known.find(|key| self.lost.contains_key(&key.0) && !self.local.contains_key(key));
        lost.map(|(name, _)| self.lost[&name].clone())
    }

    /// The directory of a package that was read.
    fn root(&self, place: &Place) -> Option<PathBuf> {
        let (root, _) = self.manifests.get(place)?.as_ref().ok()?;
        Some(root.clone())
    }

    /// Fetch what `dependency` names, or why not.
    fn checkout(
        &mut self,
        dependency: &crate::Dependency,
        local: bool,
    ) -> Result<git::Checkout, String> {
        let Some((url, selector)) = git::Selector::of(&dependency.spec) else {
            return Err(String::from("it is not a git dependency"));
        };
        let name = dependency.package_name();
        let ResolveOptions { locked, offline } = self.options;
        locked.is_read()?;
        let key = (
            name.to_string(),
            url.to_string(),
            selector.to_string(),
            local,
        );
        (self.checkouts.entry(key))
            .or_insert_with(|| match locked.commit(name, url, selector) {
                Pin::New => git::fetch(url, selector, None, local, *offline),
                Pin::Commit(commit) => {
                    git::fetch(url, selector, Some((name, commit)), local, *offline)
                }
                Pin::OneOf(commits) => {
                    let found = git::fetch(url, selector, None, local, *offline)?;
                    if commits.contains(&found.commit.as_str()) {
                        return Ok(found);
                    }
                    if let ([commit], git::Selector::Tag(tag)) = (&commits[..], selector) {
                        return Err(format!("the tag `{tag}` is at {}, but `shiba.lock`, which an older version wrote, pins {commit}; `shibac update {name}` takes the tag's, or `shibac update` when others are named too", found.commit));
                    }
                    Err(format!("`shiba.lock` pins {} commits of `{name}` and does not say which one is meant; `shibac update {name}` chooses anew, or `shibac update` when others are named too", commits.len()))
                }
            })
            .clone()
    }

    /// The `path` package that stands in for the registry's, for a requirement
    /// of the package in `root`.
    fn stand_in(&self, root: Option<&Path>, dependency: &crate::Dependency) -> Option<&PathBuf> {
        let DepSpec::Registry { version, .. } = &dependency.spec else {
            return None;
        };
        let (near, own) = self.local.get(&stand_in_key(dependency)?)?;
        (Some(near.as_path()) != root && version.matches(own)).then_some(near)
    }

    /// Install `version` of the package `key`.
    fn release(
        &mut self,
        key: &Key,
        version: &Version,
    ) -> Result<registry::Installed, registry::Refused> {
        let (url, name) = key;
        let registry = &self.registries[url];
        let offline = self.options.offline;
        let index = registry::index_of(registry, name, offline, &mut self.cache)?;
        let is_there =
            |one: &registry::Release| Version::parse(&one.version).as_ref() == Some(version);
        let pins = self.options.locked.versions(key);
        let release = index.versions.iter().find(|one| is_there(one));
        let Some(release) = release else {
            // Only the lock names it.
            let why = if offline && !url.starts_with("file://") {
                format!("`{name} {version}`, which `shiba.lock` pins, is not in the cache, and `--offline` forbids fetching it")
            } else {
                format!("`{name} {version}`, which `shiba.lock` pins, is not in `{url}`; `shibac update {name}` takes another version")
            };
            return Err(why.into());
        };
        let locked = &self.options.locked;
        if let Some(pinned) = locked.other_bytes(key, version, &release.checksum) {
            let why = format!("`{name} {version}` is {} in `{url}`, but `shiba.lock` pins {pinned} from another registry; `shibac update {name}` takes the new one, or `shibac update` when another package is pinned that asks for the old one", release.checksum);
            return Err(why.into());
        }
        let exact = Comparator {
            op: Op::Exact,
            version: version.clone(),
            given: 3,
        };
        let request = registry::Request {
            name,
            req: &VersionReq {
                comparators: vec![exact],
            },
            others: &[],
            pins: &pins,
            offline,
        };
        registry::install(registry, &request, &mut self.cache)
    }

    /// Read the manifest of the package at `place`, or why not.
    fn read(&mut self, place: &Place) -> Read {
        let (root, release) = match place {
            Place::Path(root) | Place::Git(root) => (root.clone(), None),
            Place::Release(key, version) => {
                let installed = self.release(key, version);
                let of = format!("{} {version}", key.1);
                let installed = installed.map_err(|refused| broken(&of, refused.why))?;
                (normalize(&installed.root), Some((&*key.1, version, of)))
            }
        };
        let path = root.join(MANIFEST);
        let of = (release.as_ref()).map_or_else(|| path.display().to_string(), |one| one.2.clone());
        let text = crate::lockfile::read_regular(&path)
            .map_err(|why| broken(&of, format!("cannot read `{}`: {why}", path.display())))?;
        let (manifest, mut sink) = Manifest::parse(&text, FileId(0));
        let first = sink.take().into_iter().find(is_error);
        let manifest = match (manifest, first) {
            (Some(manifest), None) => manifest,
            (_, Some(first)) => return Err(broken(&of, first.message)),
            (None, None) => return Err(broken(&of, String::from("it is not a manifest"))),
        };
        let other = release.and_then(|(name, version, _)| other_package(&manifest, name, version));
        match other {
            Some(why) => Err(broken(&of, why)),
            None => Ok((root, Rc::new(manifest))),
        }
    }
}

fn is_error(one: &Diagnostic) -> bool {
    one.severity == shiba_diag::Severity::Error
}

fn broken(of: &str, why: String) -> Rc<Broken> {
    let of = of.to_string();
    Rc::new(Broken { of, why })
}

/// What is wrong when the registry has `manifest` as `name` and `version`: the
/// lock is written from the manifest, and would not hold what was checked.
fn other_package(manifest: &Manifest, name: &str, version: &Version) -> Option<String> {
    let package = &manifest.package;
    (package.name != name || package.version != *version).then(|| {
        format!(
            "the registry has `{name} {version}`, whose own `{MANIFEST}` says that it is `{} {}`",
            package.name, package.version
        )
    })
}

/// What is wrong when `dependency` finds a package called `found`.
fn other_name(dependency: &crate::Dependency, found: &str) -> Option<String> {
    if found == dependency.package_name() {
        return None;
    }
    let what = match &dependency.package {
        Some(package) => format!("`package = \"{package}\"`"),
        None => format!("dependency key `{}`", dependency.name),
    };
    Some(format!("{what} is not the package's name `{found}`"))
}

/// The name and major of a `path` package that can stand in for the registry's.
fn stand_in_key(dependency: &crate::Dependency) -> Option<(String, u64)> {
    let DepSpec::Registry {
        version, registry, ..
    } = &dependency.spec
    else {
        return None;
    };
    // One that names its registry, or several majors, asks for the registry's.
    let major = version.major().filter(|_| registry.is_none())?;
    let has_more = version.matches(&Version::new(major + 1, 0, 0));
    (!has_more).then(|| (dependency.package_name().to_string(), major))
}

/// What is wrong with a `path` dependency `name` of a package `by` that is not local.
fn not_local(name: &str, by: &PackageMeta) -> String {
    let by = format!("{} {}", by.name, by.version);
    format!("`{name}` is a `path` dependency of `{by}`, which is not a path package; only a local package may use `path`")
}

impl Packages for World<'_> {
    fn manifest(&mut self, place: &Place) -> Result<Rc<Manifest>, Rc<Broken>> {
        let known = self.manifests.get(place).cloned();
        let found = known.unwrap_or_else(|| {
            let found = self.read(place);
            self.manifests.insert(place.clone(), found.clone());
            found
        });
        found.map(|(_, manifest)| manifest)
    }

    fn target(
        &mut self,
        from: &Place,
        dependency: &crate::Dependency,
    ) -> Result<Target, Rc<Broken>> {
        let of = &dependency.name;
        let local = matches!(from, Place::Path(_));
        let place = match &dependency.spec {
            DepSpec::Path { path, .. } => {
                let root = match from {
                    Place::Path(root) => root,
                    Place::Git(_) | Place::Release(..) => {
                        let by = &self.manifest(from)?.package;
                        let of_by = format!("{} {}", by.name, by.version);
                        return Err(broken(&of_by, not_local(of, by)));
                    }
                };
                let root = normalize(&root.join(path));
                let place = Place::Path(root.clone());
                let package = &self.manifest(&place)?.package;
                let key = (package.name.clone(), package.version.major);
                // The first place stays, so that this comes to an end.
                if let Entry::Vacant(near) = self.local.entry(key) {
                    near.insert((root, package.version.clone()));
                    self.has_new_local = true;
                }
                // It is in the graph whatever the versions are, where its name is checked.
                return Ok(Target::Place(place));
            }
            DepSpec::Git { .. } => {
                let found = self.checkout(dependency, local);
                let found = found.map_err(|why| broken(of, why))?;
                Place::Git(normalize(&found.root))
            }
            DepSpec::Registry {
                version, registry, ..
            } => {
                let root = self.root(from);
                if let Some(near) = self.stand_in(root.as_deref(), dependency) {
                    return Ok(Target::Place(Place::Path(near.clone())));
                }
                let key = stand_in_key(dependency).filter(|key| !self.local.contains_key(key));
                if let Some(near) = key.and_then(|(name, _)| self.lost.get(&name)) {
                    self.missed = Some(near.clone());
                    let why = format!("`{}` cannot be read", near.display());
                    return Err(broken(of, why));
                }
                let is_read = self.options.locked.is_read();
                let found = is_read.and_then(|()| registry::find(registry.as_deref()));
                let found = found.map_err(|why| broken(of, why))?;
                let key = (found.index.clone(), dependency.package_name().to_string());
                self.registries.entry(key.0.clone()).or_insert(found);
                return Ok(Target::Registry(key, version.clone()));
            }
        };
        match other_name(dependency, &self.manifest(&place)?.package.name) {
            Some(why) => Err(broken(of, why)),
            None => Ok(Target::Place(place)),
        }
    }

    fn versions(&mut self, key: &Key, req: &VersionReq) -> Result<Rc<[Version]>, Rc<Broken>> {
        let found = self.all_versions(key)?;
        // The registry may have one, and an older dependent may not stand in for it.
        let is_cache = self.options.offline && !key.0.starts_with("file://");
        if is_cache && !found.iter().any(|version| req.matches(version)) {
            let name = &key.1;
            return Err(broken(name, format!("no version of `{name}` that satisfies `{req}` is in the cache, and `--offline` forbids fetching one")));
        }
        Ok(found)
    }

    fn pins(&self, key: &Key) -> Vec<Version> {
        let pins = self.options.locked.versions(key).into_iter();
        pins.map(|(version, _)| version).collect()
    }
}

impl World<'_> {
    fn all_versions(&mut self, key: &Key) -> Result<Rc<[Version]>, Rc<Broken>> {
        if let Some(known) = self.versions.get(key).cloned() {
            return known;
        }
        let pins = self.pins(key);
        let offline = self.options.offline;
        let registry = &self.registries[&key.0];
        let index = registry::index_of(registry, &key.1, offline, &mut self.cache);
        let found = index.map(|index| {
            let mut found: Vec<Version> = (index.versions.iter())
                .filter(|release| !release.yanked)
                .filter_map(|release| Version::parse(&release.version))
                // Also one that is yanked, or gone, which is an error if it is chosen.
                .chain(pins)
                .collect();
            found.sort_by(|left, right| right.cmp(left));
            found.dedup();
            found.into()
        });
        let found = found.map_err(|refused| broken(&key.1, refused.why));
        self.versions.insert(key.clone(), found.clone());
        found
    }
}

/// The manifest in `root`, or `None` once a diagnostic says why not.
fn read_manifest(
    root: &Path,
    sources: &mut SourceMap,
    sink: &mut ErrorSink,
) -> Option<(FileId, Manifest)> {
    let path = root.join(MANIFEST);
    let text = match crate::lockfile::read_regular(&path) {
        Ok(text) => text,
        Err(why) => {
            sink.emit(Diagnostic::error(
                codes::E1001,
                Span::dummy(),
                format!("cannot read `{}`: {why}", path.display()),
            ));
            return None;
        }
    };
    let id = sources.add_file(&path, text.clone());
    let (manifest, mut found) = Manifest::parse(&text, id);
    sink.extend(found.take());
    Some((id, manifest?))
}

struct Resolver<'a, 'w> {
    sink: &'a mut ErrorSink,
    sources: &'a mut SourceMap,
    world: &'a mut World<'w>,
    /// Every requirement on each package, when there is no version for each.
    wanted: &'a Wanted,
    /// The version of each requirement.
    picks: &'a solve::Picks,
    /// The optional dependencies that are on. All of the root's are.
    turned: &'a Turned,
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

impl Resolver<'_, '_> {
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
        let (id, mut manifest) = read_manifest(&root, self.sources, self.sink)?;
        self.ids.insert(root.clone(), id);
        let name = manifest.package.name.clone();
        for bin in &mut manifest.bins {
            bin.infer_path(&root, &name);
        }
        // `[[bin]] name = "<package>"` is the package's own program.
        manifest
            .bins
            .retain(|bin| !(bin.inferred && bin.path == Path::new("src/main.shiba")));
        if let Source::Registry { version, .. } = &source {
            let version = Version::parse(version);
            if let Some(why) = version.and_then(|version| other_package(&manifest, &name, &version))
            {
                let at = Span::new(id, 0, 0);
                self.sink.emit(Diagnostic::error(codes::E1002, at, why));
                return None;
            }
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
        if !local && !self.world.cache.safe.contains(&root) {
            if !self.native_decls_are_safe(&root, &manifest, id) {
                return None;
            }
            self.world.cache.safe.insert(root.clone());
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
                let why = not_local(&dependency.name, &manifest.package);
                self.sink
                    .emit(Diagnostic::error(codes::E1002, dependency.span, why));
                continue;
            }
            let Some((dep_root, dep_source)) = self.dependency(&root, dependency, local) else {
                continue;
            };
            if let Some(index) = self.visit(&dep_root, dep_source) {
                let found = &self.packages[index].manifest.package.name;
                if let Some(why) = other_name(dependency, found) {
                    self.sink
                        .emit(Diagnostic::error(codes::E1011, dependency.span, why));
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
            DepSpec::Git { url, .. } => match self.world.checkout(dependency, local) {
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
            },
            DepSpec::Registry {
                version, registry, ..
            } => {
                if let Some(near) = self.world.stand_in(Some(root), dependency) {
                    return Some((near.clone(), Source::Path));
                }
                let is_read = self.world.options.locked.is_read();
                let found = match is_read.and_then(|()| registry::find(registry.as_deref())) {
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
                let key = (found.index.clone(), dependency.package_name().to_string());
                let picks = self.picks.get(&key).into_iter().flatten();
                let picked = picks.into_iter().find(|(req, _)| req == version);
                let installed = if let Some((_, picked)) = picked {
                    self.world.release(&key, picked)
                } else {
                    let options = self.world.options;
                    let pins = options.locked.versions(&key);
                    let request = registry::Request {
                        name: dependency.package_name(),
                        req: version,
                        others: self.wanted.get(&key).map_or(&[], Vec::as_slice),
                        pins: &pins,
                        offline: options.offline,
                    };
                    registry::install(&found, &request, &mut self.world.cache)
                };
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
