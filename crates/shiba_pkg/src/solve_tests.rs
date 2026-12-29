//! Random graphs in memory, with fixed seeds.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

use rustc_hash::FxHashMap;
use shiba_span::FileId;

use super::{solve, Key, Packages, Place, Target, Unsolved, Walk};
use crate::manifest::{DepSpec, Dependency, Manifest};
use crate::semver::{Version, VersionReq};

/// As in [`crate::resolve`].
const MOST: usize = 10_000;

/// Numbers that only depend on the seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        usize::try_from((mixed ^ (mixed >> 31)) % sides as u64).expect("small")
    }

    fn one<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.roll(of.len())]
    }
}

#[derive(Debug, Clone)]
struct Dep {
    name: String,
    req: String,
    optional: bool,
    default: bool,
    features: Vec<String>,
}

/// A version of a package, or the app.
#[derive(Debug, Clone, Default)]
struct Entry {
    deps: Vec<Dep>,
    features: BTreeMap<String, Vec<String>>,
}

impl Entry {
    fn text(&self, name: &str, version: &str) -> String {
        let mut out = format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n");
        out.push_str("\n[dependencies]\n");
        for dep in &self.deps {
            out.push_str(&format!(
                "{} = {{ version = \"{}\", optional = {}, default-features = {}, features = {:?} }}\n",
                dep.name, dep.req, dep.optional, dep.default, dep.features
            ));
        }
        out.push_str("\n[features]\n");
        for (name, list) in &self.features {
            out.push_str(&format!("{name} = {list:?}\n"));
        }
        out
    }

    /// Every feature, with those of the optional dependencies no list names.
    fn defined(&self) -> BTreeMap<String, Vec<String>> {
        let mut out = self.features.clone();
        for dep in self.deps.iter().filter(|dep| dep.optional) {
            let named = format!("dep:{}", dep.name);
            if !self.features.values().flatten().any(|one| *one == named) {
                out.insert(dep.name.clone(), vec![named]);
            }
        }
        out
    }
}

type Registry = BTreeMap<String, BTreeMap<Version, Entry>>;

#[derive(Debug, Clone)]
struct Graph {
    app: Entry,
    registry: Registry,
    /// The versions that cannot be read.
    broken: Chosen,
}

const REQS: &[&str] = &[
    "1",
    "1",
    "1",
    "1.1",
    "1.2",
    "=1.0.0",
    "=1.1.0",
    "~1.0",
    "~1.1",
    "<1.2",
    ">=1, <1.2",
    "2",
    "=2.0.0",
    "~2.1",
    ">=1",
    "*",
];

fn entry(dice: &mut Dice, names: &[String], at: usize, optional: bool, most: usize) -> Entry {
    let mut out = Entry::default();
    for (to, name) in names.iter().enumerate() {
        // Some go back, which can be a cycle.
        let sides = if to > at { names.len() } else { 30 };
        if name == &names[at] || out.deps.len() == most || dice.roll(sides) > 1 {
            continue;
        }
        let mut features = Vec::new();
        if dice.roll(3) == 0 {
            features.push(dice.one(&["f", "g"]).to_string());
        }
        out.deps.push(Dep {
            name: name.clone(),
            req: dice.one(REQS).to_string(),
            optional: optional && dice.roll(2) == 0,
            default: dice.roll(4) > 0,
            features,
        });
    }
    for name in ["f", "g", "default"] {
        // Few versions lack one.
        if name != "default" && dice.roll(25) == 0 {
            continue;
        }
        let mut list = Vec::new();
        for dep in &out.deps {
            let name = &dep.name;
            match dice.roll(8) {
                0 | 1 if dep.optional => list.push(format!("dep:{name}")),
                2 => list.push(format!("{name}/{}", dice.one(&["f", "g"]))),
                3 if dep.optional => list.push(format!("{name}?/{}", dice.one(&["f", "g"]))),
                _ => {}
            }
        }
        if name == "g" && dice.roll(3) == 0 && out.features.contains_key("f") {
            list.push("f".to_string());
        }
        out.features.insert(name.to_string(), list);
    }
    out
}

fn graph(seed: u64, optional: bool) -> Graph {
    let mut dice = Dice(seed);
    let count = 5 + dice.roll(4);
    // The first is the app.
    let names: Vec<String> = (0..=count).map(|at| format!("p{at}")).collect();
    let mut registry = Registry::new();
    for (at, name) in names.iter().enumerate().skip(1) {
        let mut versions = BTreeMap::new();
        for text in ["1.0.0", "1.1.0", "1.2.0", "1.2.1", "2.0.0", "2.1.0"] {
            if dice.roll(5) < 3 {
                let version = Version::parse(text).expect("a version");
                versions.insert(version, entry(&mut dice, &names, at, optional, 3));
            }
        }
        registry.insert(name.clone(), versions);
    }
    Graph {
        app: entry(&mut dice, &names, 0, optional, 5),
        registry,
        broken: Chosen::new(),
    }
}

/// `graph` as the solver sees it.
struct Memory<'a> {
    graph: &'a Graph,
    pins: BTreeSet<(String, Version)>,
    read: FxHashMap<Place, Rc<Manifest>>,
}

impl Packages for Memory<'_> {
    fn manifest(&mut self, place: &Place) -> Result<Rc<Manifest>, Rc<str>> {
        if let Some(known) = self.read.get(place) {
            return Ok(known.clone());
        }
        let text = match place {
            Place::Release((_, name), version) => {
                if self.graph.broken.contains(&(name.clone(), version.clone())) {
                    return Err(format!("{name} {version}").into());
                }
                self.graph.registry[name][version].text(name, &version.to_string())
            }
            _ => self.graph.app.text("p0", "0.1.0"),
        };
        let (manifest, sink) = Manifest::parse(&text, FileId(0));
        assert!(!sink.has_errors(), "{text}\n{:?}", sink.diagnostics());
        let manifest = Rc::new(manifest.expect("a manifest"));
        self.read.insert(place.clone(), manifest.clone());
        Ok(manifest)
    }

    fn target(&mut self, _: &Place, dependency: &Dependency) -> Result<Target, Rc<str>> {
        let DepSpec::Registry { version, .. } = &dependency.spec else {
            return Err("not of a registry".into());
        };
        let key = (String::new(), dependency.name.clone());
        Ok(Target::Registry(key, version.clone()))
    }

    fn versions(&mut self, key: &Key) -> Result<Rc<[Version]>, Rc<str>> {
        let versions = self.graph.registry.get(&key.1);
        let versions = versions.into_iter().flat_map(|versions| versions.keys());
        Ok(versions.rev().cloned().collect())
    }

    fn pins(&self, key: &Key) -> Vec<Version> {
        let pins = self.pins.iter().rev().filter(|(name, _)| *name == key.1);
        pins.map(|(_, version)| version.clone()).collect()
    }

    fn has_moved(&self) -> bool {
        false
    }
}

type Chosen = BTreeSet<(String, Version)>;

/// The versions `graph` gets with `pins`, and the walk over them.
fn solved(graph: &Graph, pins: &Chosen, most: usize) -> Result<(Chosen, Walk), Unsolved> {
    let mut memory = Memory {
        graph,
        pins: pins.clone(),
        read: FxHashMap::default(),
    };
    let (walk, done) = solve(&mut memory, &Place::Path(PathBuf::from("app")), most);
    done.map_err(|(why, _)| why)?;
    let versions = walk.versions().into_iter();
    let chosen = versions
        .flat_map(|((_, name), versions)| versions.into_iter().map(move |one| (name.clone(), one)))
        .collect();
    Ok((chosen, walk))
}

/// What the graph of `chosen` is like, worked out apart from the solver.
#[derive(Debug, PartialEq)]
enum Checked {
    /// Nothing is missing, and these are all that is needed.
    Whole(Chosen),
    /// No version is there for this requirement.
    Open(String, String),
    Wrong,
}

fn check(graph: &Graph, chosen: &Chosen) -> Checked {
    let app = ("p0".to_string(), Version::new(0, 1, 0));
    let entry = |id: &(String, Version)| {
        if *id == app {
            &graph.app
        } else {
            &graph.registry[&id.0][&id.1]
        }
    };
    let mut on: BTreeMap<(String, Version), BTreeSet<String>> = BTreeMap::new();
    on.insert(app.clone(), graph.app.defined().into_keys().collect());
    let mut edges: BTreeSet<[(String, Version); 2]> = BTreeSet::new();
    loop {
        let before = (on.clone(), edges.len());
        for (id, features) in &before.0 {
            let (own, defined) = (entry(id), entry(id).defined());
            let lists = || {
                (features.iter())
                    .filter_map(|one| defined.get(one))
                    .flatten()
            };
            for one in lists() {
                let more = match one.split_once('/') {
                    None if one.starts_with("dep:") => continue,
                    None => one,
                    Some((dep, _)) => {
                        let optional = own.deps.iter().any(|own| own.name == dep && own.optional);
                        if !optional || !defined.contains_key(dep) {
                            continue;
                        }
                        &dep.to_string()
                    }
                };
                on.get_mut(id).expect("there").insert(more.clone());
            }
            for dep in &own.deps {
                let named = [format!("dep:{}", dep.name), format!("{}/", dep.name)];
                let is_on = |one: &String| *one == named[0] || one.starts_with(&named[1]);
                if dep.optional && !lists().any(is_on) {
                    continue;
                }
                let req = VersionReq::parse(&dep.req).expect("a requirement");
                let fits =
                    (chosen.iter()).filter(|(name, one)| *name == dep.name && req.matches(one));
                let Some(to) = fits.max() else {
                    return Checked::Open(dep.name.clone(), dep.req.clone());
                };
                let theirs = entry(to).defined();
                let asked = |one: &String| {
                    let (name, feature) = one.split_once('/')?;
                    (name.trim_end_matches('?') == dep.name).then(|| feature.to_string())
                };
                let mut all = dep.features.iter().cloned();
                let mut listed = defined.values().flatten().filter_map(asked);
                if !all.all(|one| theirs.contains_key(&one))
                    || !listed.all(|one| theirs.contains_key(&one))
                {
                    return Checked::Wrong;
                }
                let held = on.entry(to.clone()).or_default();
                held.extend(dep.features.iter().cloned());
                held.extend(lists().filter_map(asked));
                if dep.default && theirs.contains_key("default") {
                    held.insert("default".to_string());
                }
                edges.insert([id.clone(), to.clone()]);
            }
        }
        if before == (on.clone(), edges.len()) {
            break;
        }
    }
    // Take out what needs nothing that is left, until only a cycle is.
    while !edges.is_empty() {
        let from: BTreeSet<_> = edges.iter().map(|[from, _]| from.clone()).collect();
        let before = edges.len();
        edges.retain(|[_, to]| from.contains(to));
        if edges.len() == before {
            return Checked::Wrong;
        }
    }
    on.remove(&app);
    Checked::Whole(on.into_keys().collect())
}

/// Whether some versions fulfil every requirement, by trying all of them.
fn has_answer(graph: &Graph, chosen: &Chosen, tried: &mut BTreeSet<Chosen>) -> bool {
    if !tried.insert(chosen.clone()) {
        return false;
    }
    let is_whole = match check(graph, chosen) {
        Checked::Whole(needed) => needed == *chosen,
        _ => false,
    };
    is_whole
        || (graph.registry.iter()).any(|(name, versions)| {
            versions.keys().any(|version| {
                let taken =
                    |(held, one): &(String, Version)| held == name && one.major == version.major;
                // Only what something asks for.
                let is_asked = || {
                    let entries = (graph.registry.iter())
                        .flat_map(|(name, all)| {
                            all.iter().map(move |(one, entry)| (name, one, entry))
                        })
                        .filter(|(name, one, _)| {
                            chosen.contains(&((*name).clone(), (*one).clone()))
                        })
                        .map(|(.., entry)| entry);
                    entries
                        .chain([&graph.app])
                        .flat_map(|entry| &entry.deps)
                        .any(|dep| {
                            let req = VersionReq::parse(&dep.req).expect("a requirement");
                            dep.name == *name && req.matches(version)
                        })
                };
                if chosen.iter().any(taken) || !is_asked() {
                    return false;
                }
                let mut more = chosen.clone();
                more.insert((name.clone(), version.clone()));
                has_answer(graph, &more, tried)
            })
        })
}

/// Whether each package has the best version that the rest of the graph allows:
/// a pinned one before a higher one, and the highest of either.
fn is_best(graph: &Graph, pins: &Chosen, chosen: &Chosen) -> bool {
    chosen.iter().all(|own| {
        let rank = |version: &Version| {
            (
                pins.contains(&(own.0.clone(), version.clone())),
                version.clone(),
            )
        };
        let mut others = graph.registry[&own.0].keys();
        !others.any(|other| {
            let mut swapped = chosen.clone();
            swapped.remove(own);
            swapped.insert((own.0.clone(), other.clone()));
            other.major == own.1.major
                && rank(other) > rank(&own.1)
                && matches!(check(graph, &swapped), Checked::Whole(_))
        })
    })
}

/// `graph` with one dependency of the app added, removed or with a feature on or off.
fn changed(graph: &Graph, dice: &mut Dice) -> Graph {
    let mut out = graph.clone();
    let names: Vec<&String> = graph.registry.keys().collect();
    let name = names[dice.roll(names.len())].clone();
    let deps = &mut out.app.deps;
    let place = deps.iter().position(|dep| dep.name == name);
    match (dice.roll(3), place) {
        (_, None) => deps.push(Dep {
            name,
            req: dice.one(REQS).to_string(),
            optional: false,
            default: dice.roll(4) > 0,
            features: Vec::new(),
        }),
        (0, Some(at)) => {
            let gone = deps.remove(at).name;
            for list in out.app.features.values_mut() {
                let is_of = |one: &String| {
                    let dep = one.strip_prefix("dep:").or(one.split('/').next());
                    dep.is_some_and(|dep| dep.trim_end_matches('?') == gone)
                };
                list.retain(|one| !is_of(one));
            }
        }
        (_, Some(at)) => {
            let feature = dice.one(&["f", "g"]).to_string();
            let features = &mut deps[at].features;
            match features.iter().position(|one| *one == feature) {
                Some(at) => _ = features.remove(at),
                None => features.push(feature),
            }
        }
    }
    out
}

/// What `run` counts.
#[derive(Debug, Default)]
struct Counts {
    solved: usize,
    refused: usize,
    /// The same for graphs with the lock of another.
    kept: usize,
    ended: usize,
    /// The same for graphs with broken versions: those with none in the graph,
    /// those with one, and those without a graph.
    without: usize,
    stopped: usize,
    neither: usize,
}

/// What `graph` gets with the lock of another one.
fn with_pins(graph: &Graph, pins: &Chosen, seed: u64, counts: &mut Counts) {
    match solved(graph, pins, MOST) {
        Ok((chosen, _)) => {
            counts.kept += 1;
            assert_eq!(
                check(graph, &chosen),
                Checked::Whole(chosen.clone()),
                "{seed}"
            );
            assert!(is_best(graph, pins, &chosen), "{seed}: {pins:?} {chosen:?}");
            let (again, _) = solved(graph, &chosen, 0).expect("a lock that is taken");
            assert_eq!(again, chosen, "{seed}");
        }
        Err(why) => {
            counts.ended += 1;
            assert_eq!(why, Unsolved::Conflict, "{seed}");
            assert!(
                !has_answer(graph, &Chosen::new(), &mut BTreeSet::new()),
                "{seed}"
            );
        }
    }
}

/// The versions `graph` gets, or the kind of the error.
fn outcome(graph: &Graph) -> Result<Chosen, &'static str> {
    match solved(graph, &Chosen::new(), MOST) {
        Ok((chosen, _)) => Ok(chosen),
        Err(Unsolved::Unusable) => Err("broken"),
        Err(Unsolved::Conflict | Unsolved::Neither(_)) => Err("none"),
        Err(why) => panic!("{why:?}"),
    }
}

/// The names of the packages do not matter, only their places in the manifests.
fn same_by_other_names(graph: &Graph, dice: &mut Dice, seed: u64) {
    let mut left: Vec<String> = graph.registry.keys().cloned().collect();
    let mut names = BTreeMap::new();
    for name in graph.registry.keys() {
        let new = left.swap_remove(dice.roll(left.len()));
        names.insert(name.clone(), format!("q{new}"));
    }
    let feature = |one: &String| {
        let (start, rest) = one
            .strip_prefix("dep:")
            .map_or(("", &**one), |rest| ("dep:", rest));
        let end = rest.find(['?', '/']).unwrap_or(rest.len());
        let new = names.get(&rest[..end]).map_or(&rest[..end], String::as_str);
        format!("{start}{new}{}", &rest[end..])
    };
    let entry = |entry: &Entry| {
        let mut entry = entry.clone();
        for dep in &mut entry.deps {
            // The app stays what it is.
            dep.name = names.get(&dep.name).unwrap_or(&dep.name).clone();
        }
        for one in entry.features.values_mut().flatten() {
            *one = feature(one);
        }
        entry
    };
    let ids = |ids: &Chosen| -> Chosen {
        let ids = ids.iter();
        ids.map(|(name, version)| (names[name].clone(), version.clone()))
            .collect()
    };
    let versions = |held: &BTreeMap<Version, Entry>| {
        let held = held.iter();
        held.map(|(version, one)| (version.clone(), entry(one)))
            .collect()
    };
    let other = Graph {
        app: entry(&graph.app),
        registry: (graph.registry.iter())
            .map(|(name, held)| (names[name].clone(), versions(held)))
            .collect(),
        broken: ids(&graph.broken),
    };
    let wanted = outcome(graph).map(|chosen| ids(&chosen));
    assert_eq!(outcome(&other), wanted, "{seed}: {names:?}");
}

/// A graph is what it would be if the broken versions were whole and needed
/// nothing, and it is an error if one of them is in it.
fn with_broken(graph: &Graph, dice: &mut Dice, seed: u64, counts: &mut Counts) {
    let mut graph = graph.clone();
    let mut whole = graph.clone();
    for (name, held) in &mut whole.registry {
        for (version, entry) in held {
            if dice.roll(100) < 8 {
                graph.broken.insert((name.clone(), version.clone()));
                entry.deps.clear();
                let blank = ["f", "g", "default"].map(|name| (name.to_string(), Vec::new()));
                entry.features = blank.into();
            }
        }
    }
    same_by_other_names(&graph, dice, seed);
    match outcome(&graph) {
        Ok(chosen) => {
            counts.without += 1;
            assert!(chosen.is_disjoint(&graph.broken), "{seed}");
            assert_eq!(
                check(&graph, &chosen),
                Checked::Whole(chosen.clone()),
                "{seed}"
            );
            assert!(
                is_best(&whole, &Chosen::new(), &chosen),
                "{seed}: {chosen:?}"
            );
        }
        Err("broken") => {
            counts.stopped += 1;
            let chosen = outcome(&whole).expect("a graph");
            assert!(!chosen.is_disjoint(&graph.broken), "{seed}");
        }
        Err(_) => {
            counts.neither += 1;
            assert!(
                !has_answer(&whole, &Chosen::new(), &mut BTreeSet::new()),
                "{seed}"
            );
        }
    }
}

fn run(seeds: std::ops::Range<u64>) -> Counts {
    let mut counts = Counts::default();
    for seed in seeds {
        let graph = graph(seed, seed % 4 > 0);
        let none = Chosen::new();
        let found = solved(&graph, &none, MOST);
        let mut dice = Dice(!seed);
        same_by_other_names(&graph, &mut dice, seed);
        with_broken(&graph, &mut dice, seed, &mut counts);
        match found {
            Ok((chosen, walk)) => {
                counts.solved += 1;
                assert_eq!(
                    check(&graph, &chosen),
                    Checked::Whole(chosen.clone()),
                    "{seed}"
                );
                // The lock is taken as it is.
                let (again, same) = solved(&graph, &chosen, 0).expect("a lock that is taken");
                assert_eq!(again, chosen, "{seed}");
                assert!(walk.turned().eq(same.turned()), "{seed}");
                assert!(is_best(&graph, &none, &chosen), "{seed}: {chosen:?}");
                // One that lacks a package is still enough for a graph.
                for gone in &chosen {
                    let mut pins = chosen.clone();
                    pins.remove(gone);
                    with_pins(&graph, &pins, seed, &mut counts);
                }
                for _ in 0..4 {
                    with_pins(&changed(&graph, &mut dice), &chosen, seed, &mut counts);
                }
            }
            Err(why) => {
                counts.refused += 1;
                assert_eq!(why, Unsolved::Conflict, "{seed}");
                let tried = &mut BTreeSet::new();
                assert!(!has_answer(&graph, &none, tried), "{seed}: {graph:#?}");
            }
        }
    }
    counts
}

/// The result fulfils every requirement and is stable, and a graph without one has none.
#[test]
fn random_graphs_get_versions_that_stay() {
    let counts = run(0..60);
    assert!(counts.solved > 20 && counts.refused > 20, "{counts:?}");
    assert!(counts.without > 20 && counts.stopped > 0, "{counts:?}");
    // A pinned version that lacks a feature, which another one has.
    run(1597..1598);
    // The names made a difference where two versions of one package met in a walk.
    run(6743..6744);
    run(49769..49770);
}

/// Eleven packages that have no part in a cycle do not make the search longer.
#[test]
fn a_cycle_is_only_the_fault_of_those_on_it() {
    let version = |text: &str| Version::parse(text).expect("a version");
    let on = |names: &[&str]| Entry {
        deps: (names.iter())
            .map(|name| Dep {
                name: (*name).to_string(),
                req: String::from("1"),
                optional: false,
                default: true,
                features: Vec::new(),
            })
            .collect(),
        features: BTreeMap::new(),
    };
    let mut registry = Registry::new();
    let mut names = vec![String::from("za")];
    for at in 0..11 {
        names.push(format!("zz{at}"));
        let both = [(version("1.0.0"), on(&[])), (version("1.1.0"), on(&[]))];
        registry.insert(format!("zz{at}"), both.into());
    }
    let za = [(version("1.0.0"), on(&[])), (version("1.1.0"), on(&["zb"]))];
    registry.insert(String::from("za"), za.into());
    registry.insert(String::from("zb"), [(version("1.0.0"), on(&["za"]))].into());
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let graph = Graph {
        app: on(&names),
        registry,
        broken: Chosen::new(),
    };
    let (chosen, _) = solved(&graph, &Chosen::new(), 10).expect("a graph");
    assert!(chosen.contains(&(String::from("za"), version("1.0.0"))));
    assert!(chosen.contains(&(String::from("zz0"), version("1.1.0"))));
}

/// Pigeons that want a hole each, one fewer than they are, and many packages that are
/// found again for each try: the work has a limit, not only the steps.
#[test]
fn a_search_ends_after_some_work() {
    let on = |deps: Vec<(String, String)>| Entry {
        deps: (deps.into_iter())
            .map(|(name, req)| Dep {
                name,
                req,
                optional: false,
                default: true,
                features: Vec::new(),
            })
            .collect(),
        features: BTreeMap::new(),
    };
    let any = || String::from("1");
    let version = |minor| Version::new(1, minor, 0);
    let mut registry = Registry::new();
    for pigeon in 0..7 {
        // Of the packages of its holes one is 1.1.0, which wants the hole.
        let hole = |one: u64| {
            let deps = (0..6).map(|hole| {
                let req = format!("=1.{}.0", u8::from(hole == one));
                (format!("s{pigeon}x{hole}"), req)
            });
            deps.collect::<Vec<_>>()
        };
        let tail = ("t0".to_string(), any());
        let versions = (0..6).map(|one| {
            let mut deps = hole(one);
            deps.push(tail.clone());
            (version(one), on(deps))
        });
        registry.insert(format!("h{pigeon}"), versions.collect());
        for hole in 0..6 {
            let wants = vec![(format!("one{hole}"), format!("=1.{pigeon}.0"))];
            let versions = [(version(0), on(Vec::new())), (version(1), on(wants))];
            registry.insert(format!("s{pigeon}x{hole}"), versions.into());
        }
    }
    for hole in 0..6 {
        let versions = (0..7).map(|minor| (version(minor), on(Vec::new())));
        registry.insert(format!("one{hole}"), versions.collect());
    }
    for at in 0..400 {
        let next = (at < 399).then(|| (format!("t{}", at + 1), any()));
        let versions = [(version(0), on(next.into_iter().collect()))];
        registry.insert(format!("t{at}"), versions.into());
    }
    let graph = Graph {
        app: on((0..7).map(|at| (format!("h{at}"), any())).collect()),
        registry,
        broken: Chosen::new(),
    };
    let ended = solved(&graph, &Chosen::new(), usize::MAX).map(|(chosen, _)| chosen);
    assert_eq!(ended, Err(Unsolved::Steps));
}

/// `SHIBA_GRAPHS=60000 cargo test --release -p shiba_pkg -- --ignored many_random`
#[test]
#[ignore = "takes minutes"]
fn many_random_graphs_get_versions_that_stay() {
    let count = std::env::var("SHIBA_GRAPHS").map_or(50_000, |text| text.parse().expect("a count"));
    let from = std::env::var("SHIBA_FROM").map_or(0, |text| text.parse().expect("a seed"));
    println!("{:?}", run(from..from + count));
}
