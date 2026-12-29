//! Choosing the versions of a graph (SPEC §12.3), without building it.
//!
//! What a walk over the graph turns on is known as it goes, so the requirements
//! of optional dependencies count like any other. In this order:
//!
//! 1. the versions `shiba.lock` pins, if they fulfil every requirement;
//! 2. the pinned or else the highest version for all the requirements of the
//!    graph that it gives;
//! 3. a search that goes back to older versions.
//!
//! A package that cannot be used is taken as one that needs nothing and defines
//! every feature. So it never is the reason for another version: a graph
//! without one is the graph that there would be if all were whole, whatever the
//! broken ones ask for. A graph with one is an error, for in it a requirement
//! chose the broken package ([`finish`]).

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;

use rustc_hash::FxHashMap;
use shiba_span::FileId;

use crate::manifest::{Dependency, Manifest, Turn};
use crate::registry::fit;
use crate::semver::{Version, VersionReq};

/// A package of a registry, by the registry's URL and its name.
pub(crate) type Key = (String, String);

/// Every registry requirement on a package.
pub(crate) type Wanted = FxHashMap<Key, Vec<VersionReq>>;

/// Where a package is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Place {
    /// The package being built, or one a `path` names.
    Path(PathBuf),
    Git(PathBuf),
    Release(Key, Version),
}

/// What an entry asks for.
pub(crate) enum Target {
    Place(Place),
    Registry(Key, VersionReq),
}

/// Where packages are read from. `Err` says why something cannot be used,
/// whatever the versions are.
pub(crate) trait Packages {
    fn manifest(&mut self, place: &Place) -> Result<Rc<Manifest>, Rc<str>>;
    fn target(&mut self, from: &Place, dependency: &Dependency) -> Result<Target, Rc<str>>;
    /// The versions that may be used, highest first.
    fn versions(&mut self, key: &Key) -> Result<Rc<[Version]>, Rc<str>>;
    /// The versions `shiba.lock` pins, highest first.
    fn pins(&self, key: &Key) -> Vec<Version>;
    /// Whether a `path` package was found that changes what entries mean.
    fn has_moved(&self) -> bool;
}

/// Why there is no graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unsolved {
    /// No versions fulfil every requirement.
    Conflict,
    /// The search took too many steps.
    Steps,
    /// The graph has a package that cannot be used.
    Unusable,
    /// There is no graph, and this could not be used on the way.
    Neither(Rc<str>),
    /// [`Packages::has_moved`].
    Moved,
}

/// The features of `target` that `manifest` asks for through `dependency`, in
/// its entry or in any feature's list, and that `target` does not define.
pub(crate) fn missing_features<'a>(
    manifest: &'a Manifest,
    dependency: &'a Dependency,
    target: &Manifest,
) -> BTreeSet<&'a str> {
    let listed =
        (manifest.feature_sets.values().flatten()).filter_map(|other| match Turn::of(other) {
            Turn::In { dep, feature, .. } if dep == dependency.name => Some(feature),
            _ => None,
        });
    (dependency.features().iter().map(String::as_str))
        .chain(listed)
        .filter(|feature| !target.feature_sets.contains_key(*feature))
        .collect()
}

/// One package and what is asked of it.
#[derive(Debug, Clone)]
struct Node {
    place: Place,
    manifest: Rc<Manifest>,
    features: Rc<BTreeSet<String>>,
    default: bool,
    /// Whether it cannot be used: the manifest is a [`blank`] one.
    is_broken: bool,
}

/// What a package asks of one of its dependencies.
struct Ask {
    /// Its place in `dependencies`.
    at: usize,
    features: Vec<String>,
    /// Whether features of the package have a part in it.
    by_feature: bool,
}

impl Node {
    fn new(place: Place, manifest: Rc<Manifest>) -> Node {
        Node {
            place,
            manifest,
            features: Rc::default(),
            default: false,
            is_broken: false,
        }
    }

    /// The package at `place`, and why it cannot be used if so. `None` for one
    /// whose name is not known then.
    fn read(packages: &mut dyn Packages, place: &Place) -> (Option<Node>, Option<Rc<str>>) {
        match (packages.manifest(place), place) {
            (Ok(manifest), _) => (Some(Node::new(place.clone(), manifest)), None),
            (Err(why), Place::Release(key, version)) => {
                let node = blank(&key.1, version).map(|manifest| Node {
                    is_broken: true,
                    ..Node::new(place.clone(), manifest)
                });
                (node, Some(why))
            }
            (Err(why), _) => (None, Some(why)),
        }
    }

    /// Whether it defines all that `dependency` of `manifest` asks for.
    fn has_features(&self, manifest: &Manifest, dependency: &Dependency) -> bool {
        self.is_broken || missing_features(manifest, dependency, &self.manifest).is_empty()
    }

    /// The package being built, with every feature on.
    fn root(place: Place, manifest: Rc<Manifest>) -> Node {
        Node {
            features: Rc::new(manifest.features.iter().cloned().collect()),
            default: true,
            ..Node::new(place, manifest)
        }
    }

    /// What its features ask for.
    fn asks(&self) -> Vec<Ask> {
        let features: Vec<String> = self.features.iter().cloned().collect();
        let Ok(found) = self.manifest.feature_closure(&features, !self.default) else {
            return Vec::new();
        };
        let mut asks: Vec<Ask> = Vec::new();
        for (at, dependency) in self.manifest.dependencies.iter().enumerate() {
            let name = dependency.name.as_str();
            if dependency.optional && !found.deps.contains(name) {
                continue;
            }
            let others = found.others.iter().filter(|(dep, _)| *dep == name);
            let mut features = dependency.features().to_vec();
            let own = features.len();
            features.extend(others.map(|(_, feature)| (*feature).to_string()));
            asks.push(Ask {
                at,
                by_feature: dependency.optional || features.len() > own,
                features,
            });
        }
        asks
    }

    /// Turn on what `features` and `dependency` ask for; whether that is new.
    fn turn_on(&mut self, features: &[String], dependency: &Dependency) -> bool {
        let mut is_new = dependency.default_features && !self.default;
        self.default |= is_new;
        for feature in features {
            if !self.features.contains(feature) {
                Rc::make_mut(&mut self.features).insert(feature.clone());
                is_new = true;
            }
        }
        is_new
    }
}

/// The manifest of a package that needs nothing.
fn blank(name: &str, version: &Version) -> Option<Rc<Manifest>> {
    let text = format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n");
    Manifest::parse(&text, FileId(0)).0.map(Rc::new)
}

/// The name and major that only one package of a graph has.
fn name(manifest: &Manifest) -> (String, u64) {
    (
        manifest.package.name.clone(),
        manifest.package.version.major,
    )
}

/// Some packages that depend on each other, each on the next and the last on
/// the first.
fn cycle(edges: &[BTreeSet<usize>]) -> Option<Vec<usize>> {
    let mut left = vec![0; edges.len()];
    for &to in edges.iter().flatten() {
        left[to] += 1;
    }
    let mut free: Vec<usize> = (0..edges.len()).filter(|&at| left[at] == 0).collect();
    while let Some(at) = free.pop() {
        for &to in &edges[at] {
            left[to] -= 1;
            if left[to] == 0 {
                free.push(to);
            }
        }
    }
    // Each that is left has another one that asks for it.
    let mut asker: FxHashMap<usize, usize> = FxHashMap::default();
    for from in (0..edges.len()).filter(|&at| left[at] > 0) {
        asker.extend(edges[from].iter().map(|&to| (to, from)));
    }
    let mut at = (0..edges.len()).find(|&at| left[at] > 0)?;
    let mut round = Vec::new();
    while !round.contains(&at) {
        round.push(at);
        at = asker[&at];
    }
    let start = round.iter().position(|&one| one == at)?;
    round.drain(..start);
    round.reverse();
    Some(round)
}

/// How a walk chooses a version.
enum Rule<'a> {
    /// The highest that `shiba.lock` pins.
    Pinned,
    /// The highest of these that the requirement allows.
    Held(&'a FxHashMap<Key, Vec<Version>>),
    /// The highest that these requirements allow.
    Fit(&'a Wanted),
}

/// The version chosen for each requirement.
pub(crate) type Picks = FxHashMap<Key, Vec<(VersionReq, Version)>>;

/// What a walk found.
#[derive(Debug, Default)]
pub(crate) struct Walk {
    nodes: Vec<Node>,
    pub picks: Picks,
    seen: Wanted,
    /// Whether every requirement is fulfilled.
    is_whole: bool,
    /// Why packages in it cannot be used.
    broken: Vec<Rc<str>>,
    /// How much it had to do.
    work: usize,
}

impl Walk {
    /// The optional dependencies that are on, by package.
    pub fn turned(&self) -> impl Iterator<Item = (&Place, BTreeSet<String>)> {
        self.nodes.iter().map(|node| {
            let asks = node.asks().into_iter();
            let names = asks.map(|ask| node.manifest.dependencies[ask.at].name.clone());
            (&node.place, names.collect())
        })
    }

    /// The registry versions in the graph.
    pub fn versions(&self) -> FxHashMap<Key, Vec<Version>> {
        let mut out: FxHashMap<Key, Vec<Version>> = FxHashMap::default();
        for node in &self.nodes {
            if let Place::Release(key, version) = &node.place {
                out.entry(key.clone()).or_default().push(version.clone());
            }
        }
        for versions in out.values_mut() {
            versions.sort();
        }
        out
    }
}

/// Walk the graph under `root`, past what is wrong.
fn walk(packages: &mut dyn Packages, root: &Place, rule: &Rule<'_>) -> Walk {
    let mut out = Walk::default();
    let manifest = match packages.manifest(root) {
        Ok(manifest) => manifest,
        Err(why) => {
            out.broken.push(why);
            return out;
        }
    };
    out.is_whole = true;
    let mut names = FxHashMap::from_iter([(name(&manifest), 0)]);
    let mut places = FxHashMap::from_iter([(root.clone(), 0)]);
    let mut edges: Vec<BTreeSet<usize>> = vec![BTreeSet::new()];
    out.nodes.push(Node::root(root.clone(), manifest));
    let mut stack = vec![(0, out.nodes[0].asks().into_iter())];
    // Those whose features grew after their turn.
    let mut again = BTreeSet::new();
    loop {
        let Some((from, asks)) = stack.last_mut() else {
            let Some(from) = again.pop_first() else { break };
            stack.push((from, out.nodes[from].asks().into_iter()));
            continue;
        };
        let from = *from;
        if let Some(ask) = asks.next() {
            out.work += 1;
            let Node {
                place, manifest, ..
            } = out.nodes[from].clone();
            let dependency = &manifest.dependencies[ask.at];
            let place = match packages.target(&place, dependency) {
                Ok(Target::Place(place)) => Ok(Some(place)),
                Ok(Target::Registry(key, req)) => pick(packages, &mut out, rule, &key, &req)
                    .map(|version| version.map(|version| Place::Release(key, version))),
                Err(why) => Err(why),
            };
            let place = match place {
                Ok(Some(place)) => place,
                Ok(None) => {
                    out.is_whole = false;
                    continue;
                }
                Err(why) => {
                    out.broken.push(why);
                    continue;
                }
            };
            let known = places.get(&place).copied();
            let to = if let Some(to) = known {
                to
            } else {
                let (found, why) = Node::read(packages, &place);
                out.broken.extend(why);
                let Some(found) = found else { continue };
                let to = out.nodes.len();
                // Two of one name are both followed, so that the order does not matter.
                out.is_whole &= names.insert(name(&found.manifest), to).is_none();
                places.insert(place, to);
                edges.push(BTreeSet::new());
                out.nodes.push(found);
                to
            };
            edges[from].insert(to);
            let node = &mut out.nodes[to];
            out.is_whole &= node.has_features(&manifest, dependency);
            let mut features = ask.features;
            features.retain(|feature| node.manifest.feature_sets.contains_key(feature));
            let grew = node.turn_on(&features, dependency);
            if known.is_none() {
                stack.push((to, node.asks().into_iter()));
            } else if grew {
                again.insert(to);
            }
        } else {
            stack.pop();
        }
    }
    out.is_whole &= cycle(&edges).is_none();
    out
}

/// The version `rule` gives `req`, kept in `out`.
fn pick(
    packages: &mut dyn Packages,
    out: &mut Walk,
    rule: &Rule<'_>,
    key: &Key,
    req: &VersionReq,
) -> Result<Option<Version>, Rc<str>> {
    let known = out.picks.get(key).into_iter().flatten();
    if let Some((_, version)) = known.into_iter().find(|(known, _)| known == req) {
        return Ok(Some(version.clone()));
    }
    let seen = out.seen.entry(key.clone()).or_default();
    if !seen.contains(req) {
        seen.push(req.clone());
    }
    let versions = packages.versions(key)?;
    let pins = packages.pins(key);
    let highest = |held: &[Version]| {
        (held.iter())
            .filter(|version| req.matches(version) && versions.contains(version))
            .max()
            .cloned()
    };
    let version = match rule {
        Rule::Pinned => highest(&pins),
        Rule::Held(held) => held.get(key).and_then(|held| highest(held)),
        Rule::Fit(wanted) => {
            let others = wanted.get(key).map_or(&[][..], Vec::as_slice);
            fit(&versions, req, others, &pins).cloned()
        }
    };
    if let Some(version) = &version {
        let picks = out.picks.entry(key.clone()).or_default();
        picks.push((req.clone(), version.clone()));
    }
    Ok(version)
}

/// The packages of `versions` that are needed when each requirement takes the
/// highest of them, if that fulfils every one.
fn held(
    packages: &mut dyn Packages,
    root: &Place,
    mut versions: FxHashMap<Key, Vec<Version>>,
) -> Option<Walk> {
    loop {
        let found = walk(packages, root, &Rule::Held(&versions));
        if !found.is_whole {
            return None;
        }
        let needed = found.versions();
        if needed == versions {
            return Some(found);
        }
        versions = needed;
    }
}

/// Whether `wanted` has every requirement of `some`.
fn has_all(wanted: &Wanted, some: &Wanted) -> bool {
    some.iter().all(|(key, reqs)| {
        let held = wanted.get(key);
        held.is_some_and(|held| reqs.iter().all(|req| held.contains(req)))
    })
}

/// What walks with every requirement found so far come to.
struct Settled {
    last: Walk,
    /// The requirements of the last walk, with those of versions that are gone.
    wanted: Wanted,
    /// Whether there is none of a version that is gone.
    is_exact: bool,
    /// The first graph that fulfils every requirement, when a version that is
    /// gone may have a part in it.
    loose: Option<Walk>,
}

/// Walk with all requirements until there is no new one, and from those of the
/// graph alone until there is none of a version that is gone. `None` when a
/// package was found that changes what the requirements mean.
fn settle(packages: &mut dyn Packages, root: &Place) -> Option<Settled> {
    let mut wanted = Wanted::default();
    let mut begun: Vec<Wanted> = Vec::new();
    let mut loose = None;
    let mut work = 0;
    loop {
        let found = walk(packages, root, &Rule::Fit(&wanted));
        work += found.work;
        if packages.has_moved() {
            return None;
        }
        let is_new = !has_all(&wanted, &found.seen);
        if is_new && work <= MOST_WORK {
            for (key, reqs) in found.seen {
                let held = wanted.entry(key).or_default();
                for req in reqs {
                    if !held.contains(&req) {
                        held.push(req);
                    }
                }
            }
            continue;
        }
        let is_exact = !is_new && has_all(&found.seen, &wanted);
        let is_known = |one: &Wanted| has_all(one, &found.seen) && has_all(&found.seen, one);
        if is_new || is_exact || work > MOST_WORK || begun.iter().any(is_known) {
            return Some(Settled {
                last: found,
                wanted,
                is_exact,
                loose,
            });
        }
        wanted.clone_from(&found.seen);
        begun.push(found.seen.clone());
        if loose.is_none() && found.is_whole {
            loose = Some(found);
        }
    }
}

/// How many entries [`settle`] and [`search`] each look at: a hundred times
/// those of a large graph.
const MOST_WORK: usize = 500_000;

/// `found`, unless a package in it cannot be used.
fn finish(found: Walk) -> (Walk, Result<(), (Unsolved, Wanted)>) {
    let done = if found.broken.is_empty() {
        Ok(())
    } else {
        Err((Unsolved::Unusable, Wanted::default()))
    };
    (found, done)
}

/// The graph under `root`, in at most `most` steps of the search. Without one
/// it is what the walks found, with every requirement on each package.
pub(crate) fn solve(
    packages: &mut dyn Packages,
    root: &Place,
    most: usize,
) -> (Walk, Result<(), (Unsolved, Wanted)>) {
    let pinned = walk(packages, root, &Rule::Pinned);
    if pinned.nodes.is_empty() {
        return finish(pinned);
    }
    if pinned.is_whole {
        if let Some(found) = held(packages, root, pinned.versions()) {
            return finish(found);
        }
    }
    let Some(settled) = settle(packages, root) else {
        return (Walk::default(), Err((Unsolved::Moved, Wanted::default())));
    };
    let (last, wanted) = (settled.last, settled.wanted);
    if settled.is_exact && last.is_whole {
        let versions = last.versions();
        let found = held(packages, root, versions.clone());
        if let Some(found) = found.filter(|found| found.versions() == versions) {
            return finish(found);
        }
    }
    let mut broken = last.broken.first().cloned();
    let why = match search(packages, root, most, &mut broken) {
        Ok(versions) => match held(packages, root, versions) {
            Some(found) => return finish(found),
            None => Unsolved::Conflict,
        },
        Err(why) => why,
    };
    let loose = settled.loose.filter(|_| why != Unsolved::Moved);
    let loose = loose.map(|loose| loose.versions());
    if let Some(found) = loose.and_then(|versions| held(packages, root, versions)) {
        return finish(found);
    }
    let why = match broken {
        Some(broken) if why != Unsolved::Moved => Unsolved::Neither(broken),
        _ => why,
    };
    (last, Err((why, wanted)))
}

/// Decisions of the search, by their place among them.
type Why = Rc<BTreeSet<usize>>;

fn join(into: &mut Why, more: &Why) {
    if !more.is_subset(into) {
        Rc::make_mut(into).extend(more.iter());
    }
}

/// An [`Ask`] that is still to be fulfilled.
#[derive(Clone)]
struct Open {
    from: usize,
    at: usize,
    features: Rc<[String]>,
    /// The decisions it is there for.
    why: Why,
}

/// A change that is more than an addition at the end.
enum Change {
    /// An edge that was not there.
    Edge(usize, usize),
    /// What a node had on, and why.
    Features(usize, Rc<BTreeSet<String>>, bool, Why),
}

/// How much there was of each part of a [`State`].
#[derive(Clone, Copy)]
struct Mark {
    nodes: usize,
    broken: usize,
    picks: usize,
    open: usize,
    next: usize,
    changes: usize,
}

/// A graph that is not finished.
#[derive(Default)]
struct State {
    nodes: Vec<Node>,
    /// For each node, the decisions it is there for.
    own: Vec<Why>,
    /// The same with those that turned its features on.
    why: Vec<Why>,
    /// The nodes each asks for, and the decisions behind it.
    edges: Vec<BTreeMap<usize, Why>>,
    places: FxHashMap<Place, usize>,
    names: BTreeMap<(String, u64), usize>,
    /// Why packages cannot be used.
    broken: Vec<Rc<str>>,
    /// The version each requirement took, and why.
    picks: Vec<(Key, VersionReq, Version, Why)>,
    /// Which of them are for each package.
    by_key: FxHashMap<Key, Vec<usize>>,
    /// All that was asked, of which those from `next` are still open.
    open: Vec<Open>,
    next: usize,
    /// What [`State::undo`] takes back.
    changes: Vec<Change>,
    /// How much was done, also what was taken back.
    work: usize,
}

/// A place where the search can take another version.
struct Choice {
    /// The state before, with `open` taken out.
    mark: Mark,
    open: Open,
    key: Key,
    req: VersionReq,
    left: VecDeque<Version>,
    /// The earlier decisions that ruled a version out.
    why: Why,
}

impl State {
    fn mark(&self) -> Mark {
        Mark {
            nodes: self.nodes.len(),
            broken: self.broken.len(),
            picks: self.picks.len(),
            open: self.open.len(),
            next: self.next,
            changes: self.changes.len(),
        }
    }

    /// Go back to `mark`.
    fn undo(&mut self, mark: Mark) {
        for change in self.changes.drain(mark.changes..).rev() {
            match change {
                Change::Edge(from, to) => _ = self.edges[from].remove(&to),
                Change::Features(at, features, default, why) => {
                    self.nodes[at].features = features;
                    self.nodes[at].default = default;
                    self.why[at] = why;
                }
            }
        }
        for node in self.nodes.drain(mark.nodes..) {
            self.places.remove(&node.place);
            self.names.remove(&name(&node.manifest));
        }
        self.own.truncate(mark.nodes);
        self.why.truncate(mark.nodes);
        self.edges.truncate(mark.nodes);
        for (key, ..) in self.picks.drain(mark.picks..) {
            self.by_key.get_mut(&key).and_then(Vec::pop);
        }
        self.broken.truncate(mark.broken);
        self.open.truncate(mark.open);
        self.next = mark.next;
    }

    /// Add `node`, which is there because of `own`.
    fn add(&mut self, node: Node, own: Why) -> usize {
        let at = self.nodes.len();
        self.names.insert(name(&node.manifest), at);
        self.places.insert(node.place.clone(), at);
        self.nodes.push(node);
        self.why.push(own.clone());
        self.own.push(own);
        self.edges.push(BTreeMap::new());
        at
    }

    /// Keep what `req` took.
    fn picked(&mut self, key: Key, req: VersionReq, version: Version, why: Why) {
        let picks = self.by_key.entry(key.clone()).or_default();
        picks.push(self.picks.len());
        self.picks.push((key, req, version, why));
    }

    fn ask(&mut self, from: usize) {
        let mut asks = self.nodes[from].asks();
        // As the manifest has them, so that the names do not matter.
        let manifest = self.nodes[from].manifest.clone();
        asks.sort_by_key(|ask| manifest.dependencies[ask.at].span.lo);
        self.work += asks.len();
        for ask in asks {
            let why = if ask.by_feature { &self.why } else { &self.own };
            self.open.push(Open {
                from,
                at: ask.at,
                features: ask.features.into(),
                why: why[from].clone(),
            });
        }
    }

    /// Fulfil `open` with the package at `place`, which is there because of
    /// `own`. `Err` has the decisions that are against it.
    fn take(
        &mut self,
        packages: &mut dyn Packages,
        open: &Open,
        place: Place,
        own: Why,
    ) -> Result<(), Why> {
        // Those behind asking for this very package.
        let mut why = own.clone();
        join(&mut why, &open.why);
        let (to, is_new) = if let Some(&to) = self.places.get(&place) {
            (to, false)
        } else {
            let (node, broken) = Node::read(packages, &place);
            self.broken.extend(broken);
            let Some(node) = node else { return Ok(()) };
            if let Some(&other) = self.names.get(&name(&node.manifest)) {
                join(&mut why, &self.own[other]);
                return Err(why);
            }
            (self.add(node, own), true)
        };
        if let Entry::Vacant(edge) = self.edges[open.from].entry(to) {
            edge.insert(why.clone());
            self.changes.push(Change::Edge(open.from, to));
        }
        let manifest = self.nodes[open.from].manifest.clone();
        let dependency = &manifest.dependencies[open.at];
        if !self.nodes[to].has_features(&manifest, dependency) {
            join(&mut why, &self.own[to]);
            return Err(why);
        }
        let node = &mut self.nodes[to];
        let (features, default) = (node.features.clone(), node.default);
        let grew = node.turn_on(&open.features, dependency);
        if grew {
            let old = self.why[to].clone();
            self.changes
                .push(Change::Features(to, features, default, old));
            join(&mut self.why[to], &why);
        }
        if grew || is_new {
            self.ask(to);
        }
        Ok(())
    }

    /// The versions `req` can take, and the decisions that rule others out. It
    /// takes the highest one of the graph that it allows, now and at the end,
    /// so that the lock says which.
    fn candidates(
        &mut self,
        versions: &[Version],
        pins: &[Version],
        key: &Key,
        req: &VersionReq,
    ) -> (VecDeque<Version>, Why) {
        let mut against = Why::default();
        self.work += versions.len() / 16;
        let picks = self.by_key.get(key).map_or(&[][..], Vec::as_slice);
        let is_pinned = |version: &&Version| pins.contains(version);
        let mut order: Vec<&Version> = versions.iter().filter(is_pinned).collect();
        order.extend(versions.iter().filter(|version| !is_pinned(version)));
        let there: Vec<(&Version, usize)> = (self.names)
            .range((key.1.clone(), 0)..=(key.1.clone(), u64::MAX))
            .filter_map(|(_, &at)| match &self.nodes[at].place {
                Place::Release(held, version) if held == key => Some((version, at)),
                _ => None,
            })
            .collect();
        let mut left = VecDeque::new();
        for version in order.into_iter().filter(|version| req.matches(version)) {
            let place = Place::Release(key.clone(), version.clone());
            let higher = (there.iter()).find(|(held, _)| *held > version && req.matches(held));
            if let Some(&(_, at)) = higher {
                join(&mut against, &self.own[at]);
            } else if self.places.contains_key(&place) {
                left.push_back(version.clone());
            } else if let Some(&at) = self.names.get(&(key.1.clone(), version.major)) {
                join(&mut against, &self.own[at]);
            } else if let Some((.., why)) = (picks.iter())
                .map(|&at| &self.picks[at])
                .find(|(_, req, took, _)| took < version && req.matches(version))
            {
                join(&mut against, why);
            } else {
                left.push_back(version.clone());
            }
        }
        (left, against)
    }

    /// The decisions behind some packages that depend on each other.
    fn cyclic(&self) -> Option<Why> {
        let edges: Vec<BTreeSet<usize>> = (self.edges.iter())
            .map(|to| to.keys().copied().collect())
            .collect();
        let round = cycle(&edges)?;
        let mut why = Why::default();
        for (at, from) in round.iter().enumerate() {
            let to = round[(at + 1) % round.len()];
            join(&mut why, &self.edges[*from][&to]);
        }
        Some(why)
    }
}

/// Versions that fulfil every requirement. A requirement tries the pinned
/// version and then the highest first. When nothing is left for one, the
/// search goes back to the last decision that has a part in it. `broken` gets
/// why the first package that cannot be used cannot.
fn search(
    packages: &mut dyn Packages,
    root: &Place,
    most: usize,
    broken: &mut Option<Rc<str>>,
) -> Result<FxHashMap<Key, Vec<Version>>, Unsolved> {
    let mut state = State::default();
    let mut choices: Vec<Choice> = Vec::new();
    let manifest = packages.manifest(root).map_err(Unsolved::Neither)?;
    let top = state.add(Node::root(root.clone(), manifest), Why::default());
    state.ask(top);
    let mut steps = 0;
    loop {
        let done = if let Some(open) = state.open.get(state.next).cloned() {
            state.next += 1;
            state.work += 1;
            step(packages, &mut state, &mut choices, open)
        } else if let Some(why) = state.cyclic() {
            Err(why)
        } else {
            let walk = Walk {
                nodes: state.nodes,
                ..Walk::default()
            };
            return Ok(walk.versions());
        };
        let mut failed = done.err();
        loop {
            if packages.has_moved() {
                return Err(Unsolved::Moved);
            }
            if broken.is_none() {
                *broken = state.broken.first().cloned();
            }
            let Some(mut against) = failed.take() else {
                break;
            };
            let last = *against.last().ok_or(Unsolved::Conflict)?;
            choices.truncate(last + 1);
            Rc::make_mut(&mut against).remove(&last);
            let choice = &mut choices[last];
            join(&mut choice.why, &against);
            steps += 1;
            if steps > most || state.work > MOST_WORK {
                return Err(Unsolved::Steps);
            }
            state.undo(choice.mark);
            let Some(version) = choice.left.pop_front() else {
                let mut against = choice.why.clone();
                join(&mut against, &choice.open.why);
                choices.pop();
                failed = Some(against);
                continue;
            };
            let open = choice.open.clone();
            let (key, req) = (choice.key.clone(), choice.req.clone());
            let own: Why = Rc::new([last].into());
            state.picked(key.clone(), req, version.clone(), own.clone());
            let place = Place::Release(key, version);
            failed = state.take(packages, &open, place, own).err();
        }
    }
}

/// Fulfil `open`, with a [`Choice`] if more than one version can.
fn step(
    packages: &mut dyn Packages,
    state: &mut State,
    choices: &mut Vec<Choice>,
    open: Open,
) -> Result<(), Why> {
    let node = &state.nodes[open.from];
    let dependency = &node.manifest.dependencies[open.at];
    let (key, req) = match packages.target(&node.place, dependency) {
        Ok(Target::Registry(key, req)) => (key, req),
        Ok(Target::Place(place)) => {
            let own = open.why.clone();
            return state.take(packages, &open, place, own);
        }
        Err(why) => {
            state.broken.push(why);
            return Ok(());
        }
    };
    let versions = match packages.versions(&key) {
        Ok(versions) => versions,
        Err(why) => {
            state.broken.push(why);
            return Ok(());
        }
    };
    let pins = packages.pins(&key);
    let (mut left, mut why) = state.candidates(&versions, &pins, &key, &req);
    let Some(version) = left.pop_front() else {
        join(&mut why, &open.why);
        return Err(why);
    };
    let place = Place::Release(key.clone(), version.clone());
    let own = if left.is_empty() {
        join(&mut why, &open.why);
        if let Some(&at) = state.places.get(&place) {
            join(&mut why, &state.own[at]);
        }
        why
    } else {
        choices.push(Choice {
            mark: state.mark(),
            open: open.clone(),
            key: key.clone(),
            req: req.clone(),
            left,
            why,
        });
        Rc::new([choices.len() - 1].into())
    };
    state.picked(key, req, version, own.clone());
    state.take(packages, &open, place, own)
}

#[cfg(test)]
#[path = "solve_tests.rs"]
mod tests;
