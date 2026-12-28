//! Choosing the versions of a graph (SPEC §12.3), without building it.
//!
//! What a walk over the graph turns on is known as it goes, so the requirements
//! of optional dependencies count like any other. In this order:
//!
//! 1. the versions `shiba.lock` pins, if they fulfil every requirement;
//! 2. the highest version for all the requirements that walks find;
//! 3. a search that goes back to older versions.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;

use rustc_hash::FxHashMap;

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

/// Where packages are read from.
pub(crate) trait Packages {
    /// `None` when it cannot be read.
    fn manifest(&mut self, place: &Place) -> Option<Rc<Manifest>>;
    /// `None` when the entry is wrong or cannot be fetched.
    fn target(&mut self, from: &Place, dependency: &Dependency) -> Option<Target>;
    /// The versions that may be used, highest first.
    fn versions(&mut self, key: &Key) -> Rc<[Version]>;
    /// The versions `shiba.lock` pins, highest first.
    fn pins(&self, key: &Key) -> Vec<Version>;
    /// Whether something was found that makes going on pointless.
    fn is_stopped(&self) -> bool;
}

/// Why there is no graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unsolved {
    /// No versions fulfil every requirement.
    Conflict,
    /// The search took too many steps.
    Steps,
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
        }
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

/// Whether some packages depend on each other.
fn is_cyclic(edges: &[BTreeSet<usize>]) -> bool {
    let mut left = vec![0; edges.len()];
    for &to in edges.iter().flatten() {
        left[to] += 1;
    }
    let mut free: Vec<usize> = (0..edges.len()).filter(|&at| left[at] == 0).collect();
    let mut gone = 0;
    while let Some(at) = free.pop() {
        gone += 1;
        for &to in &edges[at] {
            left[to] -= 1;
            if left[to] == 0 {
                free.push(to);
            }
        }
    }
    gone < edges.len()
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
    let Some(manifest) = packages.manifest(root) else {
        return out;
    };
    let name = |manifest: &Manifest| {
        let package = &manifest.package;
        (package.name.clone(), package.version.major)
    };
    out.is_whole = true;
    let mut names = FxHashMap::from_iter([(name(&manifest), 0)]);
    let mut places = FxHashMap::from_iter([(root.clone(), 0)]);
    let mut edges: Vec<BTreeSet<usize>> = vec![BTreeSet::new()];
    out.nodes.push(Node::root(root.clone(), manifest));
    // Depth first, since what is found first counts where two are in conflict.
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
            let Node {
                place, manifest, ..
            } = out.nodes[from].clone();
            let dependency = &manifest.dependencies[ask.at];
            let place = match packages.target(&place, dependency) {
                Some(Target::Place(place)) => Some(place),
                Some(Target::Registry(key, req)) => {
                    let version = pick(packages, &mut out, rule, &key, &req);
                    version.map(|version| Place::Release(key, version))
                }
                None => None,
            };
            let Some(place) = place else {
                out.is_whole = false;
                continue;
            };
            let known = places.get(&place).copied();
            let to = if let Some(to) = known {
                to
            } else {
                let found = packages.manifest(&place);
                let found = found.filter(|found| !names.contains_key(&name(found)));
                let Some(found) = found else {
                    out.is_whole = false;
                    continue;
                };
                let to = out.nodes.len();
                names.insert(name(&found), to);
                places.insert(place.clone(), to);
                edges.push(BTreeSet::new());
                out.nodes.push(Node::new(place, found));
                to
            };
            edges[from].insert(to);
            let node = &mut out.nodes[to];
            if !missing_features(&manifest, dependency, &node.manifest).is_empty() {
                out.is_whole = false;
            }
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
    out.is_whole &= !is_cyclic(&edges);
    out
}

/// The version `rule` gives `req`, kept in `out`.
fn pick(
    packages: &mut dyn Packages,
    out: &mut Walk,
    rule: &Rule<'_>,
    key: &Key,
    req: &VersionReq,
) -> Option<Version> {
    let known = out.picks.get(key).into_iter().flatten();
    if let Some((_, version)) = known.into_iter().find(|(known, _)| known == req) {
        return Some(version.clone());
    }
    let seen = out.seen.entry(key.clone()).or_default();
    if !seen.contains(req) {
        seen.push(req.clone());
    }
    let versions = packages.versions(key);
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
    }?;
    let picks = out.picks.entry(key.clone()).or_default();
    picks.push((req.clone(), version.clone()));
    Some(version)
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

/// The graph under `root`, in at most `most` steps of the search. Without one
/// it is what the walks found, with every requirement on each package.
pub(crate) fn solve(
    packages: &mut dyn Packages,
    root: &Place,
    most: usize,
) -> (Walk, Result<(), (Unsolved, Wanted)>) {
    let pinned = walk(packages, root, &Rule::Pinned);
    if pinned.is_whole {
        if let Some(found) = held(packages, root, pinned.versions()) {
            return (found, Ok(()));
        }
    }
    let mut wanted = Wanted::default();
    let last = loop {
        let found = walk(packages, root, &Rule::Fit(&wanted));
        let mut grew = false;
        for (key, reqs) in &found.seen {
            let held = wanted.entry(key.clone()).or_default();
            for req in reqs {
                if !held.contains(req) {
                    held.push(req.clone());
                    grew = true;
                }
            }
        }
        if !grew || packages.is_stopped() {
            break found;
        }
    };
    if last.is_whole {
        if let Some(found) = held(packages, root, last.versions()) {
            return (found, Ok(()));
        }
    }
    if last.nodes.is_empty() || packages.is_stopped() {
        return (last, Err((Unsolved::Conflict, wanted)));
    }
    match search(packages, root, most) {
        Ok(versions) => match held(packages, root, versions) {
            Some(found) => (found, Ok(())),
            None => (last, Err((Unsolved::Conflict, wanted))),
        },
        Err(why) => (last, Err((why, wanted))),
    }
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

/// A graph that is not finished.
#[derive(Clone, Default)]
struct State {
    nodes: Vec<Node>,
    /// For each node, the decisions it is there for.
    own: Vec<Why>,
    /// The same with those that turned its features on.
    why: Vec<Why>,
    edges: Vec<BTreeSet<usize>>,
    places: FxHashMap<Place, usize>,
    names: BTreeMap<(String, u64), usize>,
    /// The version each requirement took, and why.
    picks: Vec<(Key, VersionReq, Version, Why)>,
    open: VecDeque<Open>,
}

/// A place where the search can take another version.
struct Choice {
    /// The state before, with `open` taken out.
    state: State,
    open: Open,
    key: Key,
    req: VersionReq,
    left: VecDeque<Version>,
    /// The earlier decisions that ruled a version out.
    why: Why,
}

impl State {
    /// Add `node`, and what it asks for.
    fn add(&mut self, node: Node, own: Why) -> usize {
        let at = self.nodes.len();
        let package = &node.manifest.package;
        (self.names).insert((package.name.clone(), package.version.major), at);
        self.places.insert(node.place.clone(), at);
        self.nodes.push(node);
        self.why.push(own.clone());
        self.own.push(own);
        self.edges.push(BTreeSet::new());
        at
    }

    fn ask(&mut self, from: usize) {
        for ask in self.nodes[from].asks() {
            let why = if ask.by_feature { &self.why } else { &self.own };
            self.open.push_back(Open {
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
            let Some(manifest) = packages.manifest(&place) else {
                return Err(why);
            };
            let package = &manifest.package;
            if let Some(&other) = (self.names).get(&(package.name.clone(), package.version.major)) {
                join(&mut why, &self.own[other]);
                return Err(why);
            }
            (self.add(Node::new(place, manifest), own), true)
        };
        self.edges[open.from].insert(to);
        let manifest = self.nodes[open.from].manifest.clone();
        let dependency = &manifest.dependencies[open.at];
        if !missing_features(&manifest, dependency, &self.nodes[to].manifest).is_empty() {
            join(&mut why, &self.own[to]);
            return Err(why);
        }
        let grew = self.nodes[to].turn_on(&open.features, dependency);
        if grew {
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
        &self,
        packages: &mut dyn Packages,
        key: &Key,
        req: &VersionReq,
    ) -> (VecDeque<Version>, Why) {
        let mut against = Why::default();
        let versions = packages.versions(key);
        let pins = packages.pins(key);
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
            } else if let Some((.., why)) = (self.picks.iter())
                .find(|(held, req, took, _)| held == key && took < version && req.matches(version))
            {
                join(&mut against, why);
            } else {
                left.push_back(version.clone());
            }
        }
        (left, against)
    }
}

/// Versions that fulfil every requirement. A requirement tries the pinned
/// version and then the highest first. When nothing is left for one, the
/// search goes back to the last decision that has a part in it.
fn search(
    packages: &mut dyn Packages,
    root: &Place,
    most: usize,
) -> Result<FxHashMap<Key, Vec<Version>>, Unsolved> {
    let mut state = State::default();
    let mut choices: Vec<Choice> = Vec::new();
    let manifest = packages.manifest(root).ok_or(Unsolved::Conflict)?;
    let top = state.add(Node::root(root.clone(), manifest), Why::default());
    state.ask(top);
    let mut steps = 0;
    loop {
        steps += 1;
        if packages.is_stopped() {
            return Err(Unsolved::Conflict);
        }
        let done = if let Some(open) = state.open.pop_front() {
            step(packages, &mut state, &mut choices, open)
        } else if is_cyclic(&state.edges) {
            Err(Rc::new((0..choices.len()).collect()))
        } else {
            let walk = Walk {
                nodes: state.nodes,
                ..Walk::default()
            };
            return Ok(walk.versions());
        };
        let mut failed = done.err();
        while let Some(mut against) = failed.take() {
            let last = *against.last().ok_or(Unsolved::Conflict)?;
            choices.truncate(last + 1);
            Rc::make_mut(&mut against).remove(&last);
            let choice = &mut choices[last];
            join(&mut choice.why, &against);
            steps += 1;
            if steps > most {
                return Err(Unsolved::Steps);
            }
            let Some(version) = choice.left.pop_front() else {
                let mut against = choice.why.clone();
                join(&mut against, &choice.open.why);
                choices.pop();
                failed = Some(against);
                continue;
            };
            state = choice.state.clone();
            let open = choice.open.clone();
            let (key, req) = (choice.key.clone(), choice.req.clone());
            let own: Why = Rc::new([last].into());
            (state.picks).push((key.clone(), req, version.clone(), own.clone()));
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
        Some(Target::Registry(key, req)) => (key, req),
        Some(Target::Place(place)) => {
            let own = open.why.clone();
            return state.take(packages, &open, place, own);
        }
        None => return Err(open.why),
    };
    let (mut left, mut why) = state.candidates(packages, &key, &req);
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
            state: state.clone(),
            open: open.clone(),
            key: key.clone(),
            req: req.clone(),
            left,
            why,
        });
        Rc::new([choices.len() - 1].into())
    };
    (state.picks).push((key, req, version, own.clone()));
    state.take(packages, &open, place, own)
}

#[cfg(test)]
#[path = "solve_tests.rs"]
mod tests;
