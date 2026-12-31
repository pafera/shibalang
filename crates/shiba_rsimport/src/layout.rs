//! Which shiba packages a Cargo package becomes, and what each file turns into
//! (docs/design/importer.md §5.2, §5.3).

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use quote::ToTokens;
use shiba_diag::progress;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use crate::bundle::{self, Bundle};
use crate::cargo::{CargoPackage, Dep, Project, Target, Turn, Unmapped};
use crate::consts::{Items, Outcome};
use crate::decimals;
use crate::edits::Edits;
use crate::manifest::{self, DepOut, ManifestOut};
use crate::maud;
use crate::names::Crate;
use crate::oracle::{self, Unformatted};
use crate::paths::Argument;
use crate::pool::Pool;
use crate::scopes::Here;
use crate::tree::{self, Module, Root};
use crate::writes::OPERATORS;
use crate::{
    apart, behaviour, bindings, builds, deps, elses, errors, expand, foreign, paths, rules,
    scripts, shared, shown, soa, sources, specta, sums, tauri, turns, Error, Extension, Finding,
    Imported, Kind, Options, OutFile, Package, Source, Within,
};

/// Crates none of whose values does anything but free memory when it is dropped.
const PLAIN: [&str; 15] = [
    "base64",
    "bitflags",
    "cfg-if",
    "hex",
    "itoa",
    "memchr",
    "proc-macro2",
    "quote",
    "regex",
    "ryu",
    "serde",
    "serde_derive",
    "serde_json",
    // Its vectors drop what is in them.
    "soa_derive",
    "syn",
];

/// Whether `text` may have a type whose drop does something: one of its own, or what these
/// names of `std` lead to.
fn drops(text: &str) -> bool {
    const ACTING: [&str; 22] = [
        "Arc",
        "BinaryHeap",
        "BufWriter",
        "Drop",
        "LineWriter",
        "ManuallyDrop",
        "Rc",
        "Weak",
        "cell",
        "drain",
        "extern",
        "fs",
        "io",
        "libc",
        "net",
        "os",
        "peek_mut",
        "process",
        "rc",
        "sync",
        "thread",
        "windows",
    ];
    has(text, &ACTING)
}

/// Types that are no `Arc`, with functions of the same names.
const OTHERS: [&str; 10] = [
    "BTreeMap",
    "Cell",
    "Cursor",
    "HashMap",
    "Mutex",
    "OnceCell",
    "OnceLock",
    "PoisonError",
    "RefCell",
    "RwLock",
];

/// Whether `text` gives something the name of one of them.
fn renames(text: &str) -> bool {
    let is_name = |ch: char| ch.is_alphanumeric() || ch == '_';
    ["type ", " as "].iter().any(|word| {
        text.match_indices(word).any(|(at, _)| {
            let rest = text[at + word.len()..].trim_start();
            OTHERS.contains(&&rest[..rest.find(|ch| !is_name(ch)).unwrap_or(rest.len())])
        })
    })
}

/// Whether `text` may read how many owners an `Arc` has. Any name but those in `others` may be
/// one of `Arc`.
fn counts(text: &str, others: &[&str]) -> bool {
    const COUNTS: [&str; 7] = [
        "Weak",
        "downgrade",
        "make_mut",
        "strong_count",
        "try_unwrap",
        "unwrap_or_clone",
        "weak_count",
    ];
    let takes = |name: &str| {
        text.match_indices(name).any(|(at, _)| {
            let Some(before) = text[..at].trim_end().strip_suffix("::") else {
                return false;
            };
            let before = before.trim_end();
            let is_name = |ch: char| ch.is_alphanumeric() || ch == '_';
            !others.contains(&&before[before.trim_end_matches(is_name).len()..])
        })
    };
    has(text, &COUNTS) || takes("get_mut") || takes("into_inner")
}

/// Crates with a map whose `get` gives a lock.
const LOCKING: [&str; 5] = ["dashmap", "flurry", "leapfrog", "papaya", "scc"];

/// Whether one of `words` is in `text`.
fn has(text: &str, words: &[&str]) -> bool {
    text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .any(|word| words.contains(&word))
}

/// One shiba package being laid out.
struct Plan {
    /// Index into the project's packages.
    cargo: usize,
    name: String,
    dir: PathBuf,
    library: bool,
    /// Its programs are examples, which may use the dev-dependencies.
    examples: bool,
    /// The names of its `src/bin/` programs.
    bins: Vec<String>,
    modules: Vec<Placed>,
    deps: Vec<DepOut>,
    /// The plans of the packages whose build script this is.
    script_of: Vec<usize>,
}

impl Plan {
    fn is_script(&self) -> bool {
        !self.script_of.is_empty()
    }
}

/// The package's directory `dir` from inside it, through the project's: `../a`.
fn home(dir: &Path) -> String {
    let names: Vec<_> = (dir.components())
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy()),
            _ => None,
        })
        .collect();
    match names.len() {
        0 => ".".to_string(),
        deep => format!("{}{}", "../".repeat(deep), names.join("/")),
    }
}

/// The package `plan` of programs, for `[bundle]`.
fn installed<'a>(plan: &'a Plan, package: &CargoPackage) -> bundle::Home<'a> {
    let cargo = |name: &str, is_it: &dyn Fn(&Target) -> bool| {
        let bin = package.bins.iter().find(|bin| is_it(bin));
        bin.map_or(name, |bin| &bin.name).to_string()
    };
    let own = (plan.modules.iter()).find(|placed| {
        placed.module.path.is_empty() && placed.module.out.ends_with("src/main.shiba")
    });
    let mut programs: Vec<(String, String)> = (plan.bins.iter())
        .map(|name| {
            let of = cargo(name, &|bin| program_name(&bin.name) == *name);
            (name.clone(), of)
        })
        .collect();
    // The one that `cargo run` starts is before the others.
    let first = package.default_run.as_ref().unwrap_or(&package.name);
    programs.sort_by_key(|(_, name)| name != first);
    if let Some(own) = own {
        let name = cargo(&plan.name, &|bin| bin.path == own.module.rust);
        programs.insert(0, (plan.name.clone(), name));
    }
    bundle::Home {
        dir: &plan.dir,
        name: &plan.name,
        is_own: own.is_some(),
        programs,
    }
}

/// A module and the integration test it belongs to.
struct Placed {
    module: Module,
    /// The test's module name in the package.
    test: Option<String>,
    /// Where in the plan's modules its crate root is.
    walk: usize,
}

/// Give each package the source of the crates that only declare things.
fn declared(
    source: &Path,
    options: &Options,
    all: &mut [Crate],
    plans: &[Plan],
    packages: &[CargoPackage],
    findings: &mut Vec<Finding>,
) -> Vec<Arc<bindings::Library>> {
    let mut cache = bindings::Cache::new(source, options.cargo_home.as_deref());
    for (crates, plan) in all.iter_mut().zip(plans) {
        let package = &packages[plan.cargo];
        for dep in
            (package.deps.iter()).filter(|dep| dep.is_crate() && dep.package == bindings::CRATE)
        {
            let head = head(dep);
            // Nothing is told of a crate that this part does not use.
            if !crates.words.contains(&head) {
                continue;
            }
            match cache.library(&package.name, dep.version.as_deref()) {
                Ok(library) => {
                    crates.standing.insert(dep.package.clone());
                    crates.bindings.insert(head, library);
                }
                Err(why) => {
                    let place = package.dir.join("Cargo.toml");
                    let found = Finding::new(
                        Kind::Manifest,
                        &place,
                        0,
                        format!("`{}` was not converted: {why}", bindings::CRATE),
                    );
                    if !findings.contains(&found) {
                        findings.push(found);
                    }
                }
            }
        }
    }
    let taken = plans.iter().flat_map(|plan| {
        let first = plan.dir.components().next();
        let first = first.map(|part| part.as_os_str().to_string_lossy().into_owned());
        first.into_iter().chain([plan.name.clone()])
    });
    let libraries = cache.name(&taken.collect());
    if !libraries.is_empty() {
        others(all, plans, packages);
    }
    for library in &libraries {
        for crates in all.iter() {
            library.avoid(crates);
        }
    }
    libraries
}

/// Give each package those it uses that have such a crate, or use one that has.
fn others(all: &mut [Crate], plans: &[Plan], packages: &[CargoPackage]) {
    type Uses = Vec<Vec<(String, usize)>>;
    fn give(
        at: usize,
        all: &[Crate],
        uses: &Uses,
        above: &mut Vec<usize>,
        done: &mut BTreeMap<usize, Option<Arc<Crate>>>,
    ) -> Option<Arc<Crate>> {
        if let Some(known) = done.get(&at) {
            return known.clone();
        }
        // Tests may use a package that uses this one.
        if above.contains(&at) {
            return None;
        }
        above.push(at);
        let others: BTreeMap<String, Arc<Crate>> = (uses[at].iter())
            .filter_map(|(head, of)| Some((head.clone(), give(*of, all, uses, above, done)?)))
            .collect();
        above.pop();
        let has = !all[at].bindings.is_empty() || !others.is_empty();
        let one = has.then(|| {
            Arc::new(Crate {
                others: others.into(),
                ..all[at].clone()
            })
        });
        done.insert(at, one.clone());
        one
    }
    let uses: Uses = (plans.iter().enumerate())
        .map(|(at, plan)| {
            let user = &packages[plan.cargo];
            let others = plans.iter().enumerate();
            let others = others.filter(|(of, other)| *of != at && other.library);
            let named = others.filter_map(|(of, other)| {
                let target = &packages[other.cargo];
                let head = if other.cargo == plan.cargo {
                    target.lib.as_ref()?.name.replace('-', "_")
                } else {
                    let mut deps = user.deps.iter();
                    let dep = deps.find(|dep| dep.path.as_ref() == Some(&target.dir))?;
                    called(dep, target)
                };
                Some((head, of))
            });
            named.collect()
        })
        .collect();
    let mut done = BTreeMap::new();
    for at in 0..all.len() {
        give(at, all, &uses, &mut Vec::new(), &mut done);
    }
    for (at, crates) in all.iter_mut().enumerate() {
        if let Some(Some(one)) = done.get(&at) {
            crates.others.clone_from(&one.others);
        }
    }
}

/// Tell each package when its types are described: when it writes TypeScript, or one that uses
/// it does. Where none does, nothing stands in for `specta`.
fn described(source: &Path, all: &mut [Crate], plans: &[Plan], packages: &[CargoPackage]) {
    let mut outside: BTreeMap<String, Option<String>> = BTreeMap::new();
    for (head, package) in all.iter().flat_map(|crates| crates.crates.iter()) {
        let known = outside.entry(head.clone()).or_insert(Some(package.clone()));
        if known.as_ref() != Some(package) {
            *known = None;
        }
    }
    let outside: BTreeMap<String, String> = (outside.into_iter())
        .filter_map(|(head, package)| Some((head, package?)))
        .collect();
    let ordered = packages.iter().any(|package| {
        let asked =
            |dep: &crate::cargo::Dep| dep.features.iter().any(|one| one == "preserve_order");
        let mut deps = package.deps.iter();
        deps.any(|dep| dep.package == "serde_json" && asked(dep))
    });
    for crates in &mut *all {
        crates.outside = outside.clone().into();
        crates.ordered = ordered;
    }
    let own: Vec<specta::When> = (plans.iter().zip(all.iter()))
        .map(|(plan, crates)| writes(source, plan, crates))
        .collect();
    for (user, when) in own.iter().enumerate().filter(|(_, when)| !when.is_never()) {
        let mut dirs = vec![&packages[plans[user].cargo].dir];
        let mut at = 0;
        while let Some(dir) = dirs.get(at).copied() {
            at += 1;
            let deps = packages.iter().filter(|one| one.dir == *dir);
            for path in deps
                .flat_map(|one| &one.deps)
                .filter_map(|dep| dep.path.as_ref())
            {
                if !dirs.contains(&path) {
                    dirs.push(path);
                }
            }
        }
        for (at, plan) in plans.iter().enumerate() {
            if at == user {
                all[at].described.add(when.clone());
            } else if plan.library && dirs.contains(&&packages[plan.cargo].dir) {
                all[at].described.add(when.below());
            }
        }
    }
    for crates in all {
        if !crates.standing.contains(specta::CRATE) {
            crates.described = specta::When::default();
        } else if crates.described.is_never() {
            crates.standing.remove(specta::CRATE);
        }
    }
}

/// When the code of a package writes TypeScript.
fn writes(source: &Path, plan: &Plan, crates: &Crate) -> specta::When {
    let mut found = specta::When::default();
    let mut names = crates.crates.values();
    if !names.any(|name| name.contains(specta::CRATE)) {
        return found;
    }
    let mut gates = BTreeMap::new();
    let mut files = Vec::new();
    // One file at a time: its places are lost once others are parsed.
    for placed in &plan.modules {
        let Ok(text) = tree::read(source, &placed.module.rust) else {
            continue;
        };
        let Ok(file) = tree::parse(&text, syn::parse_file) else {
            continue;
        };
        for (path, cfg) in specta::gates(&text, &file, &placed.module.path) {
            gates.insert((placed.walk, path), cfg);
        }
        files.push((placed, specta::when(&text, &file, crates)));
    }
    for (placed, when) in files {
        let path = &placed.module.path;
        let outer = if placed.test.is_some() || turns::trial(placed.walk, path, crates) {
            Some("test")
        } else {
            let mut ends = 0..=path.len();
            ends.find_map(|end| gates.get(&(placed.walk, path[..end].to_vec())))
                .map(String::as_str)
        };
        found.add(match outer {
            Some(cfg) => when.under(cfg),
            None => when,
        });
    }
    found
}

/// Give each package the new names of the foreign functions of those it uses.
fn foreign_names(
    all: &mut [Crate],
    plans: &[Plan],
    packages: &[CargoPackage],
    findings: &mut Vec<Finding>,
) {
    let own: Vec<BTreeSet<String>> = all.iter().map(foreign::renamed).collect();
    for (at, crates) in all.iter_mut().enumerate() {
        let user = &packages[plans[at].cargo];
        for (names, plan) in own
            .iter()
            .zip(plans)
            .enumerate()
            .filter_map(|(of, pair)| (of != at).then_some(pair))
        {
            let used = packages[plan.cargo].dir == user.dir
                || (user.deps.iter())
                    .any(|dep| dep.path.as_ref() == Some(&packages[plan.cargo].dir));
            if !plan.library || !used {
                continue;
            }
            let named: Vec<&String> = names.intersection(&crates.words).collect();
            let theirs: Vec<String> = (named.iter())
                .filter(|name| !crates.foreign.contains(**name))
                .map(ToString::to_string)
                .collect();
            crates.foreign.extend(theirs);
            let done = foreign::renamed(crates);
            for name in named.into_iter().filter(|name| !done.contains(*name)) {
                findings.push(Finding::new(
                    Kind::NotConverted,
                    &user.dir.join("Cargo.toml"),
                    0,
                    format!(
                        "`{}` of `{}` has a new name, `{}`: this package may use the old one",
                        shown(name),
                        plan.name,
                        foreign::snake(name)
                    ),
                ));
            }
        }
    }
}

pub fn build(
    source: &Path,
    project: &Project,
    options: &Options,
    mut findings: Vec<Finding>,
) -> Result<Imported, Error> {
    let mut layout = Layout {
        source,
        findings: &mut findings,
        // No two packages of one build may have a name.
        names: (project.packages.iter().flat_map(|package| &package.deps))
            .filter_map(|dep| dep.shiba.as_ref())
            .flat_map(|shiba| std::iter::once(&shiba.name).chain(&shiba.uses).cloned())
            .collect(),
        dirs: project
            .packages
            .iter()
            .map(|package| paths::placed(&package.dir))
            .chain((project.packages.iter()).map(|one| paths::placed(&paths::root(&one.dir))))
            .filter(|dir| *dir != Path::new(""))
            .map(|dir| lower(&dir))
            .collect(),
        plans: Vec::new(),
    };
    // Libraries first: programs give way to them on a name.
    let parts: Vec<Parts> = (project.packages.iter())
        .map(|package| layout.parts(package, &package.bins))
        .collect();
    for (index, (package, parts)) in project.packages.iter().zip(&parts).enumerate() {
        layout.library(index, package, parts);
    }
    for (index, (package, parts)) in project.packages.iter().zip(parts).enumerate() {
        if package.is_script {
            continue;
        }
        layout.programs(index, package, parts);
        layout.tests(index, package);
    }
    // Last, so that they give way to the others' names.
    for (index, package) in project.packages.iter().enumerate() {
        layout.examples(index, package);
    }
    // After all others: these are no packages of the new project, and the numbers of those count.
    for (index, package) in project.packages.iter().enumerate() {
        if package.is_script {
            layout.script(index, package, &project.packages);
        }
    }
    layout.dependencies(&project.packages);
    layout.links(&project.packages, &options.dest);
    let plans = layout.plans;
    if plans.is_empty() {
        return Err(Error::Project(
            "the project has no library and no program".to_string(),
        ));
    }

    let modules: usize = plans.iter().map(|plan| plan.modules.len()).sum();
    let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let threads = if modules < FEW {
        0
    } else {
        threads.min(MOST_THREADS)
    };
    let (overlay, roots) = (expand::overlay(), paths::roots());
    let make = || {
        // What is read of a file must be the same on every thread.
        expand::overlay_thread(overlay.clone());
        paths::open_thread(roots.clone());
        items(source, &project.packages, &plans).0
    };
    std::thread::scope(|scope| {
        let pool = Pool::new(scope, threads, make);
        convert(source, project, options, findings, &plans, &pool)
    })
}

/// Fewer files than this are converted one after the other.
const FEW: usize = 48;
/// Each thread reads the whole project's items.
const MOST_THREADS: usize = 8;

fn convert<'env>(
    source: &Path,
    project: &'env Project,
    options: &Options,
    mut findings: Vec<Finding>,
    plans: &'env [Plan],
    pool: &Pool<'env, Items>,
) -> Result<Imported, Error> {
    let profiles = manifest::profiles(&project.profiles, &mut findings);
    let tests = manifest::library_profiles(&project.profiles);
    let mut bundles: Vec<Option<Bundle>> = (project.packages.iter())
        .map(|package| bundle::read(source, package, &mut findings))
        .collect();
    let mut out = Imported::default();
    let mut files = Files::new(
        source,
        &project.packages,
        plans,
        &project.made,
        &mut findings,
    );
    let mut seen = BTreeSet::new();
    files.words = (plans.iter().flat_map(|plan| &plan.modules))
        .filter_map(|placed| tree::read(source, &placed.module.rust).ok())
        .collect();
    let configured = files.configured();
    files.checked =
        !configured && manifest::is_set(&project.profiles, "release", "overflow-checks");
    files.pastes = project.editions.1;
    files.copies_all = options.copy_assets;
    let (items, roots) = items(source, &project.packages, plans);
    files.readers(&project.packages, plans);
    let mut all: Vec<Crate> = (plans.iter())
        .map(|plan| {
            let package = &project.packages[plan.cargo];
            files.names(plan, package, &project.packages, &options.bundled)
        })
        .collect();
    let declared = declared(
        source,
        options,
        &mut all,
        plans,
        &project.packages,
        files.findings,
    );
    foreign_names(&mut all, plans, &project.packages, files.findings);
    described(source, &mut all, plans, &project.packages);
    let mut soas = soa::Soas::default();
    files
        .words
        .iter()
        .for_each(|text| soa::made(text, &mut soas));
    if !soas.is_empty() {
        files.words.iter().for_each(|text| soas.learn(text));
    }
    let modules = plans.iter().map(|plan| plan.modules.len()).sum();
    progress::step(crate::CONVERTING, "files", modules, modules);
    for ((at, plan), mut crates) in plans.iter().enumerate().zip(all) {
        let package = &project.packages[plan.cargo];
        let mut summary = Package {
            name: plan.name.clone(),
            dir: plan.dir.clone(),
            cargo: package.name.clone(),
            macros: package.macros,
            rust: package.dir.clone(),
            defaults: package.defaults.clone(),
            edition: package.edition,
            files: plan.modules.len(),
            lines: 0,
            tests: 0,
            unmapped: Vec::new(),
            provided: BTreeMap::new(),
            rules: BTreeMap::new(),
            compared: 0,
            skipped: 0,
            formatted: 0,
            crates: BTreeMap::new(),
            externs: BTreeMap::new(),
            sources: Vec::new(),
            names_future: false,
        };
        if !plan.is_script() && seen.insert(plan.cargo) {
            summary.unmapped = unmapped(&package.deps);
        }
        crates.asyncs = items.asyncs.clone().into();
        let any = |wanted: &dyn Fn(&str) -> bool| files.words.iter().any(|text| wanted(text));
        let deps = || project.packages.iter().flat_map(|one| &one.deps);
        // Code of the user's that is not read.
        let unread = deps().any(|dep| {
            (dep.path.as_ref())
                .is_some_and(|path| !project.packages.iter().any(|one| one.dir == *path))
        });
        crates.drops = unread
            || any(&drops)
            || deps().any(|dep| dep.path.is_none() && !PLAIN.contains(&dep.package.as_str()));
        let others: &[&str] = if any(&renames) { &[] } else { &OTHERS };
        let counted = any(&|text| counts(text, others));
        // One of the project's own, or one whose owners are counted.
        crates.owns = unread || counted || any(&|text| has(text, &["Drop"]));
        // `serde` writes an `Arc` with this feature.
        let is_rc = |dep: &Dep| dep.features.iter().any(|on| on == "rc");
        let turns_on =
            |one: &CargoPackage| (one.features.values().flatten()).any(|on| on.ends_with("/rc"));
        let shares = deps().any(is_rc) || project.packages.iter().any(turns_on);
        crates.writes = unread || counted && shares || crates.asyncs.writes_acting(counted);
        crates.sums = unread || crates.asyncs.operates_acting();
        crates.operates = unread || any(&|text| has(text, &OPERATORS));
        crates.compares = unread || any(&|text| text.contains("PartialEq<"));
        let in_json = crates.drops && any(&|text| text.contains("json!"));
        crates.lends = deps().any(|dep| LOCKING.contains(&dep.package.as_str()));
        crates.wires = items.wires.clone().into();
        crates.owned = !soas.is_empty() && any(&|text| text.contains("to_owned"));
        crates.soas = soas.clone().into();
        summary.externs = (crates.crates.iter())
            .filter(|(head, _)| crates.package(head).is_some())
            .map(|(head, package)| (head.clone(), package.clone()))
            .collect();
        let names = Names {
            crates: Arc::new(crates),
            items: &items,
            roots: &roots[at],
            library: (plan.modules.first())
                .filter(|_| plan.library)
                .and_then(|first| roots[at].get(&first.walk).copied()),
        };
        let before = files.findings.len();
        files.modules((plan, package), &names, pool, &mut summary);
        if plan.is_script() {
            files.differences(package, &summary);
            files.scripts(plan, plans);
            let user = &mut out.packages[plan.script_of[0]];
            user.files += summary.files;
            user.lines += summary.lines;
            user.compared += summary.compared;
            user.skipped += summary.skipped;
            user.formatted += summary.formatted;
            user.sources.append(&mut summary.sources);
            for (rule, times) in summary.rules {
                *user.rules.entry(rule).or_default() += times;
            }
            *user.rules.entry(scripts::RULE).or_default() += 1;
            continue;
        }
        if plan.library || package.lib.is_none() {
            files.needed(plan, package);
        }
        // Names do not tell all that a drop may do, so this is never left out by them.
        if names.crates.drops
            && project.editions.0
            && !files.findings[before..]
                .iter()
                .any(|one| one.text == behaviour::TEMPORARIES)
        {
            files.finding_of(package, behaviour::TEMPORARIES);
        }
        if in_json {
            files.finding_of(package, behaviour::IN_JSON);
        }
        let used: Vec<(String, String)> = (names.crates.bindings.iter())
            .filter(|(_, library)| library.touched())
            .map(|(head, library)| (head.clone(), library.name().to_string()))
            .collect();
        let mut deps = plan.deps.clone();
        for (name, new) in &names.crates.given {
            for dep in deps.iter_mut().filter(|dep| dep.key == mount(name)) {
                let old = std::mem::replace(&mut dep.key, new.clone());
                dep.package = Some(dep.package.take().unwrap_or(old)).filter(|name| name != new);
            }
        }
        for (name, stand_in, dep) in stand_ins(package, &summary, &names.crates, &options.bundled) {
            summary.provided.insert(name, stand_in);
            deps.push(dep);
        }
        for (head, name) in used {
            let from = options.dest.join(&plan.dir);
            let dep = (package.deps.iter())
                .find(|dep| dep.package == bindings::CRATE && self::head(dep) == head);
            let cargo = dep.map_or_else(|| head.clone(), |dep| dep.key.clone());
            let mut same = (package.deps.iter())
                .filter(|dep| dep.package == bindings::CRATE && self::head(dep) == head);
            let optional = dep.is_some() && same.all(|dep| dep.optional);
            summary
                .provided
                .insert(bindings::CRATE.to_string(), name.clone());
            deps.push(DepOut {
                path: paths::reference(&from, &options.dest.join(&name)),
                package: Some(name).filter(|name| *name != head),
                key: head,
                features: Vec::new(),
                defaults: true,
                optional,
                dev: false,
                cargo: Some(cargo),
                stands: false,
                known: BTreeSet::new(),
            });
        }
        files.differences(package, &summary);
        // What its programs need is on in their package.
        let needed: Vec<(&str, &String)> = (package.bins.iter().chain(&package.examples))
            .filter(|bin| !plan.library && plan.modules.iter().any(|it| it.module.rust == bin.path))
            .flat_map(|bin| bin.requires.iter().map(|on| (bin.name.as_str(), on)))
            .collect();
        for text in always(package, &deps) {
            let manifest = package.dir.join("Cargo.toml");
            (files.findings).push(Finding::new(Kind::Manifest, &manifest, 0, text));
        }
        if plan.examples {
            for mut dep in std::mem::take(&mut deps) {
                dep.dev = false;
                put(&mut deps, dep);
            }
        }
        let features = features(package, &deps, &needed, files.findings);
        let bundle = match &mut bundles[plan.cargo] {
            Some(bundle) => files.bundle(plan, package, bundle),
            None => String::new(),
        };
        let text = manifest::write(&ManifestOut {
            name: &plan.name,
            version: &package.version,
            description: package.description.as_deref(),
            license: package.license.as_deref(),
            shibac: &options.shibac,
            deps,
            features,
            bins: plan.bins.clone(),
            bundle,
            profiles: if plan.library { &tests } else { &profiles },
        })
        .map_err(Error::Internal)?;
        files.add(plan.dir.join(shiba_pkg::MANIFEST), text.into_bytes());
        out.packages.push(summary);
    }
    for library in declared.iter().filter(|library| library.is_used()) {
        for (path, text) in library.files(&options.shibac) {
            files.add(Path::new(library.name()).join(path), text.into_bytes());
        }
    }
    // Nothing is left to do for a crate that only derived.
    let mut derived = std::mem::take(&mut files.derived);
    derived.retain(|(cargo, name)| *name != soa::CRATE || !files.underived.contains(cargo));
    for package in &out.packages {
        derived
            .retain(|(cargo, name)| *cargo != package.cargo || !package.crates.contains_key(*name));
    }
    let provided: BTreeSet<(String, String)> = (out.packages.iter())
        .flat_map(|package| {
            let names = package.provided.keys().cloned();
            names.map(|name| (package.cargo.clone(), name))
        })
        .collect();
    for package in &mut out.packages {
        let cargo = package.cargo.clone();
        (package.unmapped).retain(|dep| {
            !(provided.contains(&(cargo.clone(), dep.name.clone()))
                || (derived.iter()).any(|(of, name)| *of == cargo && dep.name == *name))
        });
    }
    out.hangs = files.stuck;
    files.copies();
    out.links = files.links();
    out.copies = std::mem::take(&mut files.copies);
    let extensions = files.extensions;
    out.files = files
        .out
        .into_iter()
        .map(|(path, contents)| OutFile {
            copied: files.copied.contains(&path),
            path,
            contents,
        })
        .collect();
    let (types, mut said): (Vec<_>, Vec<_>) = (extensions.into_iter())
        .map(|other| ((other.ty, other.method), other.finding))
        .unzip();
    within(source, &mut findings);
    within(source, &mut said);
    out.extensions = (types.into_iter().zip(said))
        .map(|((ty, method), finding)| Extension {
            ty,
            method,
            finding,
        })
        .collect();
    out.findings = findings;
    Ok(out)
}

/// The record of the file `place`, with what the importer wrote for the module in `out`.
fn generated(sources: &[Source], out: &Path, place: PathBuf) -> Option<Source> {
    let own = sources.iter().find(|one| one.out == out && !one.inlined)?;
    let name = place.file_stem()?.to_string_lossy().into_owned();
    Some(Source {
        rust: own.rust.clone(),
        out: place,
        inlined: false,
        generated: true,
        root: own.root.clone(),
        roots: own.roots.clone(),
        path: own.path.iter().cloned().chain([name]).collect(),
        names: own.names.clone(),
        uses: own
            .uses
            .iter()
            .cloned()
            .chain([out.to_path_buf()])
            .collect(),
    })
}

/// The words of a line, which formatting keeps.
pub fn words(line: &str) -> BTreeSet<String> {
    line.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// The names of the calls that `text`, of Rust, waits for: `f` of `f::<T>(x).await`.
#[must_use]
pub fn awaited(text: &str) -> Vec<String> {
    let text = &crate::comments::code_only(text);
    // The start of the pair that ends `text`.
    let opening = |text: &str, open: char, close: char| {
        let mut depth = 0;
        text.char_indices().rev().find_map(|(at, ch)| {
            depth += i32::from(ch == close) - i32::from(ch == open);
            (depth == 0).then_some(at)
        })
    };
    let is_name = |ch: char| ch.is_alphanumeric() || ch == '_';
    let name = |before: &str| {
        let before = before.trim_end();
        if !before.ends_with(')') {
            return None;
        }
        let mut head = &before[..opening(before, '(', ')')?];
        if head.ends_with('>') {
            head = head[..opening(head, '<', '>')?].strip_suffix("::")?;
        }
        let name = &head[head.trim_end_matches(is_name).len()..];
        (!name.is_empty()).then(|| name.to_string())
    };
    (text.match_indices(".await"))
        .filter(|(at, word)| !text[at + word.len()..].starts_with(is_name))
        .filter_map(|(at, _)| name(&text[..at]))
        .collect()
}

/// Note the function each finding is in.
fn within(source: &Path, findings: &mut [Finding]) {
    struct Functions(Vec<(String, std::ops::RangeInclusive<usize>)>);
    impl Functions {
        fn add(&mut self, name: &syn::Ident, item: &impl Spanned) {
            let lines = name.span().start().line..=item.span().end().line;
            self.0.push((name.to_string(), lines));
        }
    }
    impl<'ast> Visit<'ast> for Functions {
        fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
            self.add(&item.sig.ident, item);
            visit::visit_item_fn(self, item);
        }
        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            self.add(&item.sig.ident, item);
            visit::visit_impl_item_fn(self, item);
        }
        fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
            self.add(&item.sig.ident, item);
            visit::visit_trait_item_fn(self, item);
        }
    }
    let mut files: HashMap<PathBuf, (Vec<String>, Functions)> = HashMap::new();
    // By function, the names it waits for, and how many lines before each say the same.
    let mut facts: HashMap<(PathBuf, usize), (Vec<String>, Vec<usize>)> = HashMap::new();
    for found in findings.iter_mut().filter(|found| found.line > 0) {
        let (lines, functions) = files.entry(found.file.clone()).or_insert_with(|| {
            let mut functions = Functions(Vec::new());
            let text = tree::read(source, &found.file).unwrap_or_default();
            if let Ok(file) = tree::parse(&text, syn::parse_file) {
                functions.visit_file(&file);
            }
            (text.lines().map(str::to_string).collect(), functions)
        });
        let around = (functions.0.iter()).rposition(|(_, lines)| lines.contains(&found.line));
        found.within = around.map(|at| {
            let name = &functions.0[at].0;
            let code = |line: usize| lines.get(line - 1).map_or("", |line| line.trim());
            let (start, end) = functions.0[at].1.clone().into_inner();
            let (awaited, same) = facts.entry((found.file.clone(), at)).or_insert_with(|| {
                let rows = lines[(start - 1).min(lines.len())..end.min(lines.len())].join("\n");
                let mut seen: HashMap<BTreeSet<String>, usize> = HashMap::new();
                let same = (start..=end).map(|line| {
                    let count = seen.entry(words(code(line))).or_default();
                    *count += 1;
                    *count - 1
                });
                (awaited(&rows), same.collect())
            });
            Within {
                name: name.clone(),
                awaited: awaited.clone(),
                same: same[found.line - start],
                nth: functions.0[..at]
                    .iter()
                    .filter(|(other, _)| other == name)
                    .count(),
                code: code(found.line).to_string(),
            }
        });
    }
}

/// What a package's rules know of names.
struct Names<'a> {
    crates: Arc<Crate>,
    items: &'a Items,
    /// By walk, the number of its crate root.
    roots: &'a HashMap<usize, usize>,
    /// The library's crate root.
    library: Option<usize>,
}

/// The constants of the whole project, and each plan's crate roots by walk.
fn items(
    source: &Path,
    packages: &[CargoPackage],
    plans: &[Plan],
) -> (Items, Vec<HashMap<usize, usize>>) {
    let mut items = Items::default();
    let mut roots: Vec<HashMap<usize, usize>> = Vec::new();
    let mut count = 0;
    for plan in plans {
        let mut own = HashMap::new();
        for placed in &plan.modules {
            let root = *own.entry(placed.walk).or_insert_with(|| {
                count += 1;
                count
            });
            if let Ok(text) = tree::read(source, &placed.module.rust) {
                let place = (root, placed.module.path.clone());
                items.add(&placed.module.rust, &text, &place);
                items.put(place, plan.dir.join(&placed.module.out));
            }
        }
        roots.push(own);
    }
    // A library's own root is its first walk.
    let library: HashMap<&Path, usize> = plans
        .iter()
        .zip(&roots)
        .filter(|(plan, _)| plan.library)
        .filter_map(|(plan, own)| {
            let root = own.get(&plan.modules.first()?.walk)?;
            Some((packages[plan.cargo].dir.as_path(), *root))
        })
        .collect();
    for (plan, own) in plans.iter().zip(&roots) {
        let package = &packages[plan.cargo];
        let names = package.deps.iter().filter(|dep| dep.path.is_none());
        items.functions.outer(names.map(|dep| match &dep.shiba {
            Some(shiba) => shiba.library.clone(),
            None => head(dep),
        }));
        let mut links: Vec<(String, usize)> = Vec::new();
        if let (Some(lib), Some(root)) = (&package.lib, library.get(package.dir.as_path())) {
            links.push((lib.name.clone(), *root));
        }
        for dep in &package.deps {
            let Some(path) = &dep.path else {
                continue;
            };
            let Some(root) = library.get(path.as_path()) else {
                continue;
            };
            let lib = packages.iter().find(|package| package.dir == *path);
            let name = lib.map_or(dep.key.replace('-', "_"), |lib| called(dep, lib));
            links.push((name, *root));
        }
        for from in own.values() {
            for (name, to) in links.iter().filter(|(_, to)| to != from) {
                items.link(*from, name, *to);
            }
        }
    }
    items.choose();
    (items, roots)
}

/// What the code calls the project's crate: the key when it renames, else the library's name.
fn called(dep: &Dep, target: &CargoPackage) -> String {
    match &target.lib {
        Some(lib) if !dep.renamed => lib.name.clone(),
        _ => dep.key.replace('-', "_"),
    }
}

/// What the shiba packages that were there before need.
fn uses(packages: &[CargoPackage]) -> BTreeSet<&str> {
    (packages.iter().flat_map(|package| &package.deps))
        .filter_map(|dep| dep.shiba.as_ref())
        .flat_map(|shiba| shiba.uses.iter().map(String::as_str))
        .collect()
}

/// The names in `crates`, and those that a `use` gives something of one of them.
fn from_crates<'a>(
    files: impl Iterator<Item = &'a syn::File> + Clone,
    crates: Vec<String>,
) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = crates.into_iter().collect();
    loop {
        let count = names.len();
        for file in files.clone() {
            for (of, alias, _) in deps::extern_crates(file) {
                if names.contains(&of) {
                    names.extend(alias);
                }
            }
            for leaf in crate::names::used(file) {
                if !leaf.glob && leaf.path.iter().any(|part| names.contains(part)) {
                    names.insert(leaf.local().to_string());
                }
            }
        }
        if names.len() == count {
            return names;
        }
    }
}

/// Whether `file` gives `name` to something of its own, or takes all of a module of one of
/// `crates`, which may have it: `name::` may then not be the crate. If a module of that crate
/// itself had another, Rust would refuse the name.
fn binds(file: &syn::File, name: &str, crates: &BTreeSet<String>) -> bool {
    struct Items<'a>(&'a str, bool);
    impl<'ast> Visit<'ast> for Items<'_> {
        fn visit_item(&mut self, item: &'ast syn::Item) {
            let ident = match item {
                syn::Item::Mod(item) => Some(&item.ident),
                syn::Item::Enum(item) => Some(&item.ident),
                syn::Item::Struct(item) => Some(&item.ident),
                syn::Item::Trait(item) => Some(&item.ident),
                syn::Item::Type(item) => Some(&item.ident),
                syn::Item::Union(item) => Some(&item.ident),
                _ => None,
            };
            self.1 |= ident.is_some_and(|ident| ident == self.0);
            visit::visit_item(self, item);
        }
    }
    let mut items = Items(name, false);
    items.visit_file(file);
    let mut leaves = crate::names::used(file).into_iter();
    items.1
        || leaves.any(|leaf| {
            if leaf.glob {
                leaf.path == ["std"]
                    || leaf.path.first().is_some_and(|head| head != name)
                        && leaf.path.iter().any(|part| crates.contains(part))
            } else {
                leaf.local() == name && leaf.path != [name]
            }
        })
        || deps::extern_crates(file)
            .iter()
            .any(|(of, alias, _)| of != name && alias.as_deref() == Some(name))
}

/// Whether the crate in `dir` may give the name `name`: a Rust file of it has the word, or
/// it passes on something from outside, or cannot be read. Links are not followed.
fn mentions(dir: &Path, name: &str) -> bool {
    let mut passed = Passed::default();
    passed.dir(dir, name, true).is_none() || passed.on()
}

/// What the `use`s of a crate bring in.
#[derive(Default)]
struct Passed {
    /// Names for something of another crate.
    taken: BTreeSet<String>,
    /// Those that start in the crate itself, and whether others may see what they bring.
    own: Vec<(crate::names::Leaf, bool)>,
}

/// What to do about a file that is in the output `times` times.
#[must_use]
pub fn copied(times: usize) -> String {
    format!("is a module of {times} crates, so it was copied into each: keep them the same")
}

impl Passed {
    /// `None` when the crate may give `name`, whatever else it has.
    fn dir(&mut self, dir: &Path, name: &str, root: bool) -> Option<()> {
        for entry in std::fs::read_dir(dir).ok()? {
            let entry = entry.ok()?;
            let (path, kind) = (entry.path(), entry.file_type().ok()?);
            if kind.is_dir() {
                if !root || entry.file_name() != "target" {
                    self.dir(&path, name, false)?;
                }
            } else if kind.is_symlink() {
                return None;
            } else if path.extension().is_some_and(|end| end == "rs") {
                let text = (kind.is_file())
                    .then(|| shiba_pkg::files::read_to_string(&path).ok())
                    .flatten()?;
                let word = |c: char| c == '_' || c.is_alphanumeric();
                // `include!` brings in a file from elsewhere.
                if (text.split(|c| !word(c))).any(|one| one == name || one == "include") {
                    return None;
                }
                // Not `tree::parse`: the spans of the files parsed before are still used.
                self.items(&syn::parse_file(&text).ok()?.items)?;
            }
        }
        Some(())
    }

    fn items(&mut self, items: &[syn::Item]) -> Option<()> {
        let own = |head: &String| {
            ["crate", "self", "super"].contains(&head.as_str())
                || (items.iter())
                    .any(|item| matches!(item, syn::Item::Mod(one) if one.ident == *head))
        };
        let shown = |vis: &syn::Visibility| !matches!(vis, syn::Visibility::Inherited);
        for item in items {
            match item {
                syn::Item::ExternCrate(item) => {
                    if shown(&item.vis) {
                        return None;
                    }
                    let name = item.rename.as_ref().map_or(&item.ident, |(_, name)| name);
                    self.taken.insert(name.to_string());
                }
                syn::Item::Use(item) => {
                    for leaf in crate::names::leaves(&item.tree) {
                        let seen = leaf.glob || shown(&item.vis);
                        if item.leading_colon.is_none() && leaf.path.first().is_some_and(own) {
                            self.own.push((leaf, seen));
                        } else if seen {
                            return None;
                        } else {
                            self.taken.insert(leaf.local().to_string());
                        }
                    }
                }
                syn::Item::Mod(item) => {
                    // A file from elsewhere.
                    if item.attrs.iter().any(|attr| {
                        attr.path().is_ident("path")
                            || attr.path().is_ident("cfg_attr")
                                && attr.to_token_stream().to_string().contains("path")
                    }) {
                        return None;
                    }
                    if let Some((_, items)) = &item.content {
                        self.items(items)?;
                    }
                }
                // What it makes is not known.
                syn::Item::Macro(item) if item.ident.is_none() => return None,
                _ => {}
            }
        }
        Some(())
    }

    /// Whether something of another crate is passed on by a name the crate has for it.
    fn on(mut self) -> bool {
        loop {
            let before = self.taken.len();
            for (leaf, seen) in &self.own {
                if leaf.path.iter().any(|part| self.taken.contains(part)) {
                    if *seen {
                        return true;
                    }
                    self.taken.insert(leaf.local().to_string());
                }
            }
            if self.taken.len() == before {
                return false;
            }
        }
    }
}

/// A shiba package name: lower case, `_` for anything else.
/// The name of a program is a file name too, and shiba allows only these characters.
fn program_name(name: &str) -> String {
    let allowed = |ch: char| ch == '-' || ch == '_' || ch.is_ascii_alphanumeric();
    name.replace(|ch| !allowed(ch), "_")
}

fn package_name(name: &str) -> String {
    let mut out: String = name
        .to_lowercase()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect();
    if !out.starts_with(|ch: char| ch.is_ascii_lowercase()) {
        out.insert(0, 'p');
    }
    if shiba_pkg::is_reserved_mount(&out) {
        out.push('_');
    }
    out
}

fn unmapped(deps: &[Dep]) -> Vec<Unmapped> {
    let mut found: Vec<Unmapped> = Vec::new();
    for dep in deps.iter().filter(|dep| dep.is_crate()) {
        let new = Unmapped {
            name: dep.package.clone(),
            dev: dep.dev,
            target: dep.target.clone(),
        };
        if !found.contains(&new) {
            found.push(new);
        }
    }
    found.sort_by(|a, b| (a.dev, &a.name).cmp(&(b.dev, &b.name)));
    found
}

/// The programs of one Cargo package, by the shiba package each goes to.
struct Parts {
    /// The program at the root of the program package.
    primary: Option<Target>,
    /// Programs of one file, beside it in `src/bin/`.
    beside: Vec<Target>,
    /// Programs with modules of their own: a package each, since the files of
    /// one shiba package share one module tree.
    apart: Vec<Target>,
}

impl Parts {
    fn packages(&self) -> usize {
        usize::from(self.primary.is_some() || !self.beside.is_empty()) + self.apart.len()
    }
}

struct Layout<'a> {
    source: &'a Path,
    findings: &'a mut Vec<Finding>,
    names: BTreeSet<String>,
    /// In lower case, as `Files::taken`.
    dirs: BTreeSet<String>,
    plans: Vec<Plan>,
}

impl Layout<'_> {
    fn parts(&mut self, package: &CargoPackage, bins: &[Target]) -> Parts {
        let mut parts = Parts {
            primary: None,
            beside: Vec::new(),
            apart: Vec::new(),
        };
        let on = package.defaults_on().0;
        // What `shibac run` starts.
        let first = package.default_run.as_ref().unwrap_or(&package.name);
        for bin in bins {
            if !self.source.join(&bin.path).is_file() || !paths::inside(self.source, &bin.path) {
                self.findings.push(Finding::new(
                    Kind::NotConverted,
                    &bin.path,
                    0,
                    format!(
                        "the program `{}` has no such file in the project",
                        shown(&bin.name)
                    ),
                ));
                continue;
            }
            // Only whether it has modules matters here; the real walk reports.
            let root = Root {
                rust: bin.path.clone(),
                out: PathBuf::from("root"),
                children: PathBuf::new(),
            };
            let alone = tree::walk(self.source, &root, &mut Vec::new()).len() == 1;
            // Its package has other features on by default than that of the others.
            let more = bins.len() > 1 && !bin.requires.iter().all(|name| on.contains(name));
            if more {
                parts.apart.push(bin.clone());
            } else if bin.name == *first || (!alone && parts.primary.is_none()) {
                if let Some(other) = parts.primary.replace(bin.clone()) {
                    parts.apart.push(other);
                }
            } else if alone {
                parts.beside.push(bin.clone());
            } else {
                parts.apart.push(bin.clone());
            }
        }
        parts
    }

    fn library(&mut self, cargo: usize, package: &CargoPackage, parts: &Parts) {
        let Some(lib) = &package.lib else {
            return;
        };
        let dir = if package.dir == Path::new("") && parts.packages() > 0 {
            self.directory(PathBuf::from(&package.name))
        } else {
            paths::placed(&package.dir)
        };
        let name = self.name(&package_name(&lib.name), "_lib");
        if name != lib.name {
            self.findings.push(Finding::new(
                Kind::Manifest,
                &package.dir.join("Cargo.toml"),
                0,
                format!("the library `{}` is the package `{name}`; paths that start with its name change", shown(&lib.name)),
            ));
        }
        let root = Root {
            rust: lib.path.clone(),
            out: PathBuf::from("src/lib.shiba"),
            children: PathBuf::from("src"),
        };
        let modules = self.walk(&root, None, 0);
        self.plans.push(Plan {
            cargo,
            name,
            dir,
            library: true,
            examples: false,
            bins: Vec::new(),
            modules,
            deps: Vec::new(),
            script_of: Vec::new(),
        });
    }

    fn programs(&mut self, cargo: usize, package: &CargoPackage, parts: Parts) {
        let several = package.lib.is_some() || parts.packages() > 1;
        let stem = if package.dir == Path::new("") {
            package.name.clone()
        } else {
            paths::slashed(&paths::placed(&package.dir))
        };
        if parts.primary.is_some() || !parts.beside.is_empty() {
            let dir = if package.lib.is_some() {
                self.directory(PathBuf::from(format!("{stem}-bin")))
            } else if package.dir == Path::new("") && several {
                self.directory(PathBuf::from(&stem))
            } else {
                paths::placed(&package.dir)
            };
            self.program(cargo, package, dir, parts.primary.as_ref(), &parts.beside);
        }
        for bin in &parts.apart {
            let dir = self.directory(PathBuf::from(format!(
                "{stem}-bin-{}",
                package_name(&bin.name)
            )));
            self.program(cargo, package, dir, Some(bin), &[]);
        }
        let first = package.default_run.as_ref();
        let started = first.and_then(|first| package.bins.iter().find(|bin| bin.name == *first));
        let asked = started.filter(|started| {
            self.plans.iter().any(|plan| {
                let roots = || (plan.modules.iter()).filter(|placed| placed.module.path.is_empty());
                let mut own = roots().filter(|placed| placed.module.rust == started.path);
                roots().count() > 1 && own.any(|placed| !placed.module.out.ends_with("main.shiba"))
            })
        });
        if let Some(bin) = asked {
            self.findings.push(Finding::new(
                Kind::Manifest,
                &package.dir.join("Cargo.toml"),
                0,
                match Argument::new(&program_name(&bin.name)) {
                    Some(name) => {
                        format!("`default-run`: `shibac run --bin {name}` starts that program")
                    }
                    None => format!("`default-run` is the program `{}`", shown(&bin.name)),
                },
            ));
        }
        if package.lib.is_none() && parts.packages() == 0 {
            self.findings.push(Finding::new(
                Kind::NotConverted,
                &package.dir.join("Cargo.toml"),
                0,
                format!("`{}` has no library and no program", shown(&package.name)),
            ));
        }
    }

    /// A package of programs. `main` keeps its exact name: as `src/main.shiba`
    /// when the package has that name, else as a `[[bin]]`.
    fn program(
        &mut self,
        cargo: usize,
        package: &CargoPackage,
        dir: PathBuf,
        main: Option<&Target>,
        beside: &[Target],
    ) {
        let wanted = main.map_or(&package.name, |main| &main.name);
        self.named_program(cargo, package, dir, wanted, main, beside);
    }

    /// The same, of a package that shall be called `wanted`.
    fn named_program(
        &mut self,
        cargo: usize,
        package: &CargoPackage,
        dir: PathBuf,
        wanted: &str,
        main: Option<&Target>,
        beside: &[Target],
    ) {
        let name = self.name(&package_name(wanted), "_bin");
        let roots: Vec<&PathBuf> = (main.iter().copied().chain(beside))
            .map(|one| &one.path)
            .collect();
        let mut bins = Vec::new();
        let mut modules = Vec::new();
        for bin in main.into_iter().chain(beside) {
            let own = main.is_some_and(|main| main.path == bin.path) && bin.name == name;
            let plain = program_name(&bin.name);
            if plain != bin.name {
                self.findings.push(Finding::new(
                    Kind::Manifest,
                    &package.dir.join("Cargo.toml"),
                    0,
                    format!("the program `{}` is called `{plain}`", shown(&bin.name)),
                ));
            }
            let out = if own {
                PathBuf::from("src/main.shiba")
            } else {
                let path = PathBuf::from(format!("src/bin/{plain}.shiba"));
                bins.push(plain);
                path
            };
            let root = Root {
                rust: bin.path.clone(),
                out,
                children: PathBuf::from("src"),
            };
            let walk = modules.len();
            modules.extend(self.walk(&root, None, walk));
        }
        self.plans.push(Plan {
            cargo,
            name,
            dir,
            library: false,
            examples: package
                .examples
                .iter()
                .any(|one| roots.contains(&&one.path)),
            bins,
            modules,
            deps: Vec::new(),
            script_of: Vec::new(),
        });
    }

    /// The build script of the package's library, or else of each of its programs: what it
    /// asks the linker for reaches those that use the library.
    fn script(&mut self, cargo: usize, package: &CargoPackage, packages: &[CargoPackage]) {
        let Some(script) = &package.script else {
            return;
        };
        let own: Vec<usize> = (self.plans.iter().enumerate())
            .filter(|(_, plan)| packages[plan.cargo].dir == package.dir)
            .map(|(at, _)| at)
            .collect();
        let library = own.iter().find(|at| self.plans[**at].library);
        let users = library.map_or(own.clone(), |at| vec![*at]);
        let Some(first) = users.first() else {
            return;
        };
        let root = Root {
            rust: script.clone(),
            out: PathBuf::from(BUILD_SCRIPT),
            children: PathBuf::new(),
        };
        let modules = self.walk(&root, None, 0);
        self.plans.push(Plan {
            cargo,
            name: self.plans[*first].name.clone(),
            dir: self.plans[*first].dir.clone(),
            library: false,
            examples: false,
            bins: Vec::new(),
            modules,
            deps: Vec::new(),
            script_of: users,
        });
    }

    /// The examples, in packages of their own beside that of what they show: a build of that
    /// does not build them.
    fn examples(&mut self, cargo: usize, package: &CargoPackage) {
        let mut parts = self.parts(package, &package.examples);
        parts.apart.extend(parts.primary.take());
        let stem = if package.dir == Path::new("") {
            package.name.clone()
        } else {
            paths::slashed(&paths::placed(&package.dir))
        };
        if !parts.beside.is_empty() {
            let dir = self.directory(PathBuf::from(format!("{stem}-examples")));
            let name = format!("{}_examples", package_name(&package.name));
            self.named_program(cargo, package, dir, &name, None, &parts.beside);
        }
        for example in &parts.apart {
            let own = package_name(&example.name);
            let dir = self.directory(PathBuf::from(format!("{stem}-example-{own}")));
            self.program(cargo, package, dir, Some(example), &[]);
        }
    }

    /// Integration tests become `#[cfg(test)]` modules, by their `_tests`
    /// name, of the library or else the first program.
    fn tests(&mut self, cargo: usize, package: &CargoPackage) {
        let Some(at) = self.plans.iter().position(|plan| plan.cargo == cargo) else {
            return;
        };
        for test in &package.tests {
            if !paths::inside(self.source, &test.path) {
                self.findings.push(Finding::new(
                    Kind::NotConverted,
                    &test.path,
                    0,
                    "an integration test outside the project",
                ));
                continue;
            }
            let mut name: String = test
                .name
                .to_lowercase()
                .chars()
                .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
                .collect();
            if !name.starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_') {
                name.insert_str(0, "t_");
            }
            if !name.ends_with("_tests") {
                name.push_str("_tests");
            }
            let children = |name: &str| Path::new("src").join(name);
            let taken = |name: &str| {
                self.plans[at].modules.iter().any(|placed| {
                    placed.module.out == children(name).with_extension("shiba")
                        || placed.module.out.starts_with(children(name))
                })
            };
            while taken(&name) {
                name.insert_str(0, "it_");
            }
            let root = Root {
                rust: test.path.clone(),
                out: children(&name).with_extension("shiba"),
                children: children(&name),
            };
            let walk = self.plans[at].modules.len();
            let modules = self.walk(&root, Some(&name), walk);
            self.plans[at].modules.extend(modules);
        }
    }

    fn walk(&mut self, root: &Root, test: Option<&str>, walk: usize) -> Vec<Placed> {
        tree::walk(self.source, root, self.findings)
            .into_iter()
            .map(|module| Placed {
                module,
                test: test.map(str::to_string),
                walk,
            })
            .collect()
    }

    /// `name`, or with `suffix` and then a number when it is taken.
    fn name(&mut self, name: &str, suffix: &str) -> String {
        let mut found = name.to_string();
        let mut count = 1;
        while !self.names.insert(found.clone()) {
            found = if count == 1 {
                format!("{name}{suffix}")
            } else {
                format!("{name}{suffix}{count}")
            };
            count += 1;
        }
        found
    }

    fn directory(&mut self, dir: PathBuf) -> PathBuf {
        let mut found = dir.clone();
        let mut count = 2;
        while !self.dirs.insert(lower(&found)) {
            found = PathBuf::from(format!("{}-{count}", dir.display()));
            count += 1;
        }
        found
    }

    /// Path dependencies between the plans.
    fn dependencies(&mut self, packages: &[CargoPackage]) {
        let library: HashMap<&Path, usize> = self
            .plans
            .iter()
            .enumerate()
            .filter(|(_, plan)| plan.library)
            .map(|(at, plan)| (packages[plan.cargo].dir.as_path(), at))
            .collect();
        // Which plan depends on which, to keep the graph free of cycles.
        let mut edges: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); self.plans.len()];
        let mut found: Vec<(usize, usize, &Dep)> = Vec::new();
        for (at, plan) in self.plans.iter().enumerate() {
            let package = &packages[plan.cargo];
            if plan.is_script() {
                continue;
            }
            if let Some(own) = library.get(package.dir.as_path()).filter(|own| **own != at) {
                edges[at].insert(*own);
            }
            for dep in &package.deps {
                let Some(path) = &dep.path else {
                    continue;
                };
                match library.get(path.as_path()) {
                    // Cargo lets a crate dev-depend on itself.
                    Some(to) if *to != at => found.push((at, *to, dep)),
                    Some(_) => {}
                    None => self.findings.push(Finding::new(
                        Kind::Manifest,
                        &package.dir.join("Cargo.toml"),
                        0,
                        format!("`{}` has no library to depend on", shown(&dep.key)),
                    )),
                }
            }
        }
        for (at, to, _) in found.iter().filter(|(_, _, dep)| !dep.dev) {
            edges[*at].insert(*to);
        }
        // Normal dependencies first, so a dev one never displaces one.
        found.sort_by_key(|(at, _, dep)| (*at, dep.dev));
        for at in 0..self.plans.len() {
            if self.plans[at].is_script() {
                continue;
            }
            let package = &packages[self.plans[at].cargo];
            let own = library.get(package.dir.as_path()).filter(|own| **own != at);
            if let (Some(own), Some(lib)) = (own, &package.lib) {
                // Its features turn on the library's.
                let dep = DepOut {
                    defaults: false,
                    known: package.features.keys().cloned().collect(),
                    ..self.link(at, *own, &lib.name, Vec::new(), false)
                };
                self.reserved(&package.dir.join("Cargo.toml"), &lib.name);
                self.plans[at].deps.push(dep);
            }
        }
        for (at, to, dep) in found {
            let package = &packages[self.plans[at].cargo];
            let target = &packages[self.plans[to].cargo];
            let place = package.dir.join("Cargo.toml");
            if dep.dev && !edges[at].contains(&to) {
                if reaches(&edges, to, at) {
                    self.findings.push(Finding::new(
                        Kind::Manifest,
                        &place,
                        0,
                        format!(
                            "the dev-dependency `{}` depends on this package, which shiba does \
                             not allow; left out",
                            shown(&dep.key)
                        ),
                    ));
                    continue;
                }
                edges[at].insert(to);
            }
            let name = called(dep, target);
            self.reserved(&place, &name);
            let (known, lost): (Vec<String>, Vec<String>) = dep
                .features
                .iter()
                .cloned()
                .partition(|feature| target.features.contains_key(feature));
            for feature in lost {
                self.findings.push(Finding::new(
                    Kind::Manifest,
                    &place,
                    0,
                    format!(
                        "`{}` has no feature `{}` here",
                        shown(&dep.key),
                        shown(&feature)
                    ),
                ));
            }
            let link = DepOut {
                defaults: dep.defaults,
                optional: dep.optional,
                cargo: Some(dep.key.clone()),
                known: target.features.keys().cloned().collect(),
                ..self.link(at, to, &name, known, dep.dev)
            };
            put(&mut self.plans[at].deps, link);
        }
    }

    /// Dependencies on what is a shiba package already.
    fn links(&mut self, packages: &[CargoPackage], dest: &Path) {
        for at in 0..self.plans.len() {
            let package = &packages[self.plans[at].cargo];
            let place = package.dir.join("Cargo.toml");
            let from = dest.join(&self.plans[at].dir);
            // Normal dependencies first, as in `dependencies`.
            let mut deps: Vec<&Dep> = package.deps.iter().collect();
            deps.sort_by_key(|dep| dep.dev);
            for dep in deps {
                let Some(shiba) = &dep.shiba else {
                    continue;
                };
                self.reserved(&place, &shiba.library);
                let (features, lost): (Vec<String>, Vec<String>) = (dep.features.iter().cloned())
                    .partition(|feature| shiba.features.contains(feature));
                let mut found: Vec<String> = (lost.iter())
                    .map(|feature| {
                        format!(
                            "the shiba package `{}` has no feature `{}`",
                            shown(&dep.key),
                            shown(feature)
                        )
                    })
                    .collect();
                let real = paths::whole(&shiba.dir);
                if !real.join("src/lib.shiba").is_file() {
                    found.push(format!(
                        "the shiba package `{}` has no `src/lib.shiba`: what it offers is in its \
                         program",
                        shown(&dep.key)
                    ));
                }
                for text in found {
                    let found = Finding::new(Kind::Manifest, &place, 0, text);
                    if !self.findings.contains(&found) {
                        self.findings.push(found);
                    }
                }
                let key = mount(&shiba.library);
                let link = DepOut {
                    package: (shiba.name != key).then(|| shiba.name.clone()),
                    key,
                    path: paths::reference(&from, &real),
                    features,
                    defaults: dep.defaults,
                    optional: dep.optional,
                    dev: dep.dev,
                    cargo: Some(dep.key.clone()),
                    stands: false,
                    known: shiba.features.clone(),
                };
                put(&mut self.plans[at].deps, link);
            }
        }
    }

    fn reserved(&mut self, manifest: &Path, name: &str) {
        if TABLES.contains(&name) {
            let text = format!("shiba.toml keeps the name `{name}` for itself: the library is `{name}_lib` here, so write `{name}_lib::` for `{name}::`");
            self.findings
                .push(Finding::new(Kind::Manifest, manifest, 0, text));
        }
    }

    fn link(&self, at: usize, to: usize, name: &str, features: Vec<String>, dev: bool) -> DepOut {
        let key = mount(name);
        let target = &self.plans[to];
        DepOut {
            package: (target.name != key).then(|| target.name.clone()),
            path: paths::relative(&self.plans[at].dir, &target.dir),
            key,
            features,
            defaults: true,
            optional: false,
            dev,
            cargo: None,
            stands: false,
            known: BTreeSet::new(),
        }
    }
}

/// The key in shiba.toml for a library called `name`.
fn mount(name: &str) -> String {
    let mut key = package_name(name);
    if TABLES.contains(&key.as_str()) {
        key.push_str("_lib");
    }
    key
}

/// Add `link` to `deps`, or to the one of its key. A dev-dependency beside an optional
/// one is its own entry.
fn put(deps: &mut Vec<DepOut>, link: DepOut) {
    let is_same = |other: &&mut DepOut| {
        let normal = if other.dev { &link } else { &**other };
        other.key == link.key && (other.dev == link.dev || !normal.optional)
    };
    let Some(other) = deps.iter_mut().find(is_same) else {
        return deps.push(link);
    };
    other.dev &= link.dev;
    other.defaults |= link.defaults;
    // One that is always there wins.
    other.optional &= link.optional;
    for feature in link.features {
        if !other.features.contains(&feature) {
            other.features.push(feature);
        }
    }
}

/// Say which optional dependencies of `package` are always there in `deps`.
fn always(package: &CargoPackage, deps: &[DepOut]) -> Vec<String> {
    let mut said = Vec::new();
    for dep in package.deps.iter().filter(|dep| dep.optional) {
        let mut here = deps.iter().filter(|to| to.cargo.as_ref() == Some(&dep.key));
        let Some(to) = here.find(|to| !to.optional) else {
            continue;
        };
        let why = if to.dev {
            "it is a dev-dependency too, which shiba has in every build, with the features that asks for"
        } else {
            "another entry of `Cargo.toml` for it is not optional, and shiba has one entry for all systems"
        };
        let text = format!(
            "the optional dependency `{}` is always on: {why}",
            shown(dep.name())
        );
        if !said.contains(&text) {
            said.push(text);
        }
    }
    said
}

/// `[features]`, with each dependency under the name it has here. A program beside its
/// package's library passes its features on, and has those that it is `needed` with, by
/// default. A dependency that is not here, or always, needs no feature.
fn features(
    package: &CargoPackage,
    deps: &[DepOut],
    needed: &[(&str, &String)],
    findings: &mut Vec<Finding>,
) -> Vec<(String, Vec<String>)> {
    let manifest = package.dir.join("Cargo.toml");
    let mut find = |text: String| {
        let found = Finding::new(Kind::Manifest, &manifest, 0, text);
        if !findings.contains(&found) {
            findings.push(found);
        }
    };
    let own = deps.iter().find(|dep| dep.cargo.is_none());
    // An entry's name for a dependency is its key in Cargo.toml.
    let named = |name: &str| package.deps.iter().find(|dep| dep.name() == name);
    let to = |name: &str| {
        let key = named(name).map_or(name, |dep| &dep.key);
        let all = deps.iter().filter(|to| to.cargo.as_deref() == Some(key));
        all.min_by_key(|to| !to.optional)
    };
    let is_bindings = |name: &str| {
        let mut all = package.deps.iter();
        all.any(|dep| dep.name() == name && dep.package == bindings::CRATE)
    };
    let mut lists = package.features.clone();
    let on = package.defaults_on().0;
    for (program, feature) in needed {
        if on.contains(*feature) {
            continue;
        }
        let list = lists.entry("default".to_string()).or_default();
        if !list.contains(feature) {
            list.push((*feature).clone());
        }
        find(format!(
            "the program `{program}` needs the feature `{feature}`, which is on by default in its \
             package here",
            program = shown(program),
            feature = shown(feature)
        ));
    }
    let mut out = Vec::new();
    for (name, on) in &lists {
        let mut new: Vec<String> = Vec::new();
        for other in on {
            let (dep, feature, weak) = match Turn::of(other) {
                Turn::Feature(_) => {
                    new.push(other.clone());
                    continue;
                }
                Turn::Dep(dep) => {
                    let to = to(dep).filter(|to| to.optional);
                    new.extend(to.map(|to| format!("dep:{}", to.key)));
                    continue;
                }
                Turn::In { dep, feature, weak } => (dep, feature, weak),
            };
            let to = to(dep);
            let is_optional = to.is_some_and(|to| to.optional);
            let has = to.is_some_and(|to| to.known.contains(feature));
            if let Some(to) = to.filter(|_| has) {
                let mark = if weak && is_optional { "?" } else { "" };
                new.push(format!("{}{mark}/{feature}", to.key));
            // A crate that a package stands in for has all it has, and of
            // `windows-sys` there is what is used.
            } else if to.is_none_or(|to| !to.stands) && !is_bindings(dep) {
                find(format!(
                    "feature `{name}` no longer turns on `{other}`",
                    name = shown(name),
                    other = shown(other)
                ));
            }
            // It turns on the dependency too, and the feature of its name.
            if weak || package.optional(dep).is_none() {
                continue;
            }
            let is_feature = package.features.contains_key(dep);
            let has_entry = (package.features.get(dep).into_iter().flatten())
                .any(|on| Turn::of(on) == Turn::Dep(dep));
            if is_feature && !(has && is_optional && to.is_some_and(|to| to.key == dep)) {
                new.push(dep.to_string());
                let to = to.filter(|to| is_optional && has && !has_entry && to.key != dep);
                new.extend(to.map(|to| format!("dep:{}", to.key)));
            // Else `p_2` would be a feature too, for a crate `p-2`.
            } else if let Some(to) = to.filter(|to| is_optional && (!has || to.key != dep)) {
                new.push(format!("dep:{}", to.key));
            }
        }
        let own = own.filter(|own| own.known.contains(name));
        new.extend(own.map(|own| format!("{}/{name}", own.key)));
        let mut seen = BTreeSet::new();
        new.retain(|on| on != name && seen.insert(on.clone()));
        // The package manager knows it by itself.
        let is_same = package.implicit.contains(name) && new == [format!("dep:{name}")];
        if !is_same {
            out.push((name.clone(), new));
        }
    }
    out
}

/// The most that a string's directory may hold to be copied.
pub const MOST_BYTES: u64 = 32 << 20;
const MOST_FILES: usize = 4000;
/// The most that one it is linked to may hold.
const MOST_SEEN: usize = 1_000_000;

/// Whether a file's name is one that private keys have.
fn is_key(file: &Path) -> bool {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let name = name.to_lowercase();
    let ends = [".key", ".pem", ".p12", ".pfx", ".jks", ".ppk"];
    ends.iter().any(|end| name.ends_with(end)) || (name.starts_with("id_") && !name.contains('.'))
}

fn gone(path: &Path) -> String {
    let path = shown(&paths::slashed(path));
    format!("`{path}` was not copied: it is no longer in the project")
}

const TABLES: [&str; 4] = ["c", "go", "zig", "rust"];

/// What `module_path!()` gives in Rust.
fn module_path(plan: &Plan, placed: &Placed, package: &CargoPackage) -> String {
    let root = plan.modules.get(placed.walk).map(|root| &root.module.rust);
    let targets = package
        .lib
        .iter()
        .chain(&package.bins)
        .chain(&package.tests)
        .chain(&package.examples);
    let name = (targets.into_iter())
        .find(|target| Some(&target.path) == root)
        .map_or(&package.name, |target| &target.name);
    std::iter::once(&name.replace('-', "_"))
        .chain(&placed.module.path)
        .cloned()
        .collect::<Vec<_>>()
        .join("::")
}

/// Whether shiba.toml takes a dependency called `key`, which it writes as is.
fn mounts(key: &str) -> bool {
    shiba_pkg::is_valid_name(key) && !shiba_pkg::is_reserved_mount(key) && !TABLES.contains(&key)
}

/// The bundled package with the API of the Cargo package `name`, and its place.
pub fn stand_in(name: &str, bundled: &[PathBuf]) -> Option<(String, PathBuf)> {
    if deps::table().get(name).is_some_and(|e| e.to.is_some()) {
        return None;
    }
    let entry = deps::table().get(name);
    let lib = entry.and_then(|e| e.lib.as_deref()).unwrap_or(name);
    let own = (entry.and_then(|e| e.stands.clone()))
        .unwrap_or_else(|| format!("rs_{}", lib.to_lowercase().replace('-', "_")));
    if !shiba_pkg::is_valid_name(&own) {
        return None;
    }
    let dir = (bundled.iter())
        .map(|dir| dir.join(&own))
        .find(|dir| dir.join(shiba_pkg::MANIFEST).is_file())?;
    Some((own, dir))
}

/// The name the code calls `dep` by.
fn head(dep: &Dep) -> String {
    let lib = deps::table()
        .get(&dep.package)
        .and_then(|e| e.lib.as_deref());
    match lib {
        Some(lib) if !dep.renamed => lib.to_string(),
        _ => dep.key.replace('-', "_"),
    }
}

/// The bundled package beside `std` for the Cargo package `name`, and its place.
fn beside(name: &str, bundled: &[PathBuf]) -> Option<(String, PathBuf)> {
    let own = deps::table().get(name)?.beside.clone()?;
    let dir = (bundled.iter())
        .map(|dir| dir.join(&own))
        .find(|dir| dir.join(shiba_pkg::MANIFEST).is_file())?;
    Some((own, dir))
}

/// The features of the bundled package in `dir`.
fn offered(dir: &Path) -> BTreeSet<String> {
    let text = shiba_pkg::files::read_to_string(dir.join(shiba_pkg::MANIFEST)).unwrap_or_default();
    let table: toml::Table = text.parse().unwrap_or_default();
    let features = table.get("features").and_then(toml::Value::as_table);
    features
        .map(|table| table.keys().cloned().collect())
        .unwrap_or_default()
}

/// The crates the package names that a bundled one stands in for: the Cargo
/// package, the bundled one, the dependency.
fn stand_ins(
    package: &CargoPackage,
    summary: &Package,
    crates: &Crate,
    bundled: &[PathBuf],
) -> Vec<(String, String, DepOut)> {
    let mut found = Vec::new();
    let mut names: BTreeSet<&str> = (summary.crates.iter())
        .filter(|(_, used)| !used.items.is_empty())
        .map(|(name, _)| name.as_str())
        .collect();
    // `dec!` of the one is written as a constant of the other.
    let [decimal, macros] = decimals::PACKAGES;
    if names.contains(macros) {
        names.insert(decimal);
    }
    for name in names {
        // Its derives are dropped.
        if name == specta::CRATE && crates.described.is_never() {
            continue;
        }
        let items = deps::table().get(name).map(|entry| &entry.items);
        let more = |item: &String| items.is_none_or(|items| !items.contains_key(item));
        let used = summary.crates.get(name);
        let aside = || {
            beside(name, bundled).filter(|_| used.is_some_and(|used| used.items.keys().any(more)))
        };
        let Some((own, dir)) = stand_in(name, bundled).or_else(aside) else {
            continue;
        };
        let known = offered(&dir);
        // By the name the code uses.
        let mut deps = Vec::new();
        for dep in (package.deps.iter()).filter(|dep| dep.is_crate() && dep.package == name) {
            let key = head(dep);
            let key = crates.renamed.get(&key).cloned().unwrap_or(key);
            if !mounts(&key) {
                continue;
            }
            let order = "preserve_order";
            let ordered = crates.ordered && name.starts_with("tauri") && known.contains(order);
            let mut features: Vec<String> =
                ordered.then(|| order.to_string()).into_iter().collect();
            for feature in dep.features.iter().filter(|one| known.contains(*one)) {
                if !features.contains(feature) {
                    features.push(feature.clone());
                }
            }
            let link = DepOut {
                key,
                package: Some(own.clone()),
                path: dir.to_string_lossy().into_owned(),
                features,
                defaults: dep.defaults,
                optional: dep.optional,
                dev: dep.dev,
                cargo: Some(dep.key.clone()),
                stands: true,
                known: known.clone(),
            };
            put(&mut deps, link);
        }
        for dep in deps {
            found.push((name.to_string(), own.clone(), dep));
        }
    }
    found
}

/// Whether `from` leads to `to`.
fn reaches(edges: &[BTreeSet<usize>], from: usize, to: usize) -> bool {
    let mut seen = BTreeSet::new();
    let mut queue = vec![from];
    while let Some(at) = queue.pop() {
        if at == to {
            return true;
        }
        if seen.insert(at) {
            queue.extend(&edges[at]);
        }
    }
    false
}

/// What a build of a package runs: no file of the project may take its place.
const BUILD_SCRIPT: &str = scripts::OUT;

pub fn lower(path: &Path) -> String {
    // A Mac's file system takes `ſ` for an `s` too.
    let name = path.to_string_lossy().to_lowercase().replace('ſ', "s");
    if cfg!(windows) {
        return name.replace('\\', "/");
    }
    name
}

/// Whether `path` is `dir` or below it where a file system ignores case.
fn below_any_case(path: &Path, dir: &Path) -> bool {
    Path::new(&lower(path)).starts_with(lower(dir))
}

/// Whether each name in `path` is there in `root` as it is spelled.
fn listed(root: &Path, path: &Path) -> bool {
    path.ancestors().all(|path| {
        path.file_name().is_none_or(|name| {
            let dir = root.join(path.parent().unwrap_or(Path::new("")));
            let mut all = std::fs::read_dir(dir).into_iter().flatten().flatten();
            all.any(|entry| entry.file_name() == name)
        })
    })
}

/// The files of the output, and what is where.
struct Files<'a> {
    source: &'a Path,
    findings: &'a mut Vec<Finding>,
    out: BTreeMap<PathBuf, Vec<u8>>,
    extensions: Vec<Extension>,
    /// The Rust text of every file of the project.
    words: Vec<String>,
    /// Whether a package is of the 2024 edition: nothing tells what its macros wrote in an
    /// older one from the code around it.
    pastes: bool,
    /// The project says whether an overflow panics in a release build.
    checked: bool,
    /// The Cargo packages with rewritten derives, and whose they were.
    derived: BTreeSet<(String, &'static str)>,
    /// Those with a file that names the derive of `soa_derive` and keeps it: it may have it
    /// from another module.
    underived: BTreeSet<String>,
    /// Each converted file's places, with the package's index.
    converted: HashMap<PathBuf, Vec<(PathBuf, PathBuf)>>,
    /// Source directories whose contents move, longest first.
    moved: Vec<(PathBuf, PathBuf)>,
    /// The places of files that are the project's own, unchanged.
    copied: BTreeSet<PathBuf>,
    /// Where each asset went.
    assets: HashMap<PathBuf, PathBuf>,
    /// What strings name, by the package they are in: it is copied.
    named: BTreeSet<(PathBuf, PathBuf)>,
    /// What build scripts wrote.
    made: &'a builds::Made,
    /// Each Cargo package's `shiba.toml`, by its `Cargo.toml`; the library's before a program's.
    manifests: BTreeMap<PathBuf, PathBuf>,
    /// What [`Files::kept`] found.
    below: RefCell<HashMap<(PathBuf, PathBuf), (usize, bool)>>,
    /// The directories they are below.
    dirs: OnceCell<BTreeSet<PathBuf>>,
    /// The functions that read the files they are given.
    readers: sources::Readers,
    /// Lower-case paths in use, since some file systems ignore case.
    taken: BTreeSet<String>,
    /// Of those, the places of build scripts.
    scripts: BTreeSet<String>,
    /// The directories that are too large to copy.
    large: Vec<Large>,
    /// Copy those too, by the caller: from where to where.
    copies_all: bool,
    copies: Vec<(PathBuf, PathBuf)>,
    /// A parser thread is stuck: parse nothing more, or each would hold a core.
    stuck: bool,
}

/// A directory that code names, with more in it than is copied.
struct Large {
    path: PathBuf,
    /// Where the new package looks for it.
    place: PathBuf,
    /// That is among the package's sources.
    src: bool,
    rust: PathBuf,
    line: usize,
    value: String,
}

/// The files in `whole` that an import may copy, in order, and their size: none that is hidden,
/// Rust, a manifest, built or a link. The last is false if there is more than `bytes` or `count`.
fn assets(whole: &Path, bytes: u64, count: usize) -> (Vec<PathBuf>, u64, bool) {
    let mut files = Vec::new();
    let mut size = 0;
    let mut pending = vec![whole.to_path_buf()];
    let mut all = true;
    // Some file systems take these in any case.
    let manifests = [
        "cargo.toml",
        "cargo.lock",
        shiba_pkg::MANIFEST,
        shiba_pkg::LOCKFILE,
    ];
    while let Some(at) = pending.pop() {
        let Ok(kind) = std::fs::symlink_metadata(&at) else {
            continue;
        };
        let name = at.file_name().unwrap_or_default().to_string_lossy();
        if kind.is_dir() {
            if at.join("Cargo.toml").exists() || name == "target" || name == "node_modules" {
                continue;
            }
            let entries = std::fs::read_dir(&at).into_iter().flatten().flatten();
            pending.extend(entries.map(|entry| entry.path()));
        } else if kind.is_file()
            && !name.starts_with('.')
            && !name.ends_with(".rs")
            && !name.starts_with("Cargo.")
            && !manifests.contains(&lower(Path::new(&*name)).as_str())
        {
            size += kind.len();
            files.push(at);
        }
        if size > bytes || files.len() + pending.len() > count {
            all = false;
            break;
        }
    }
    files.sort();
    (files, size, all)
}

/// Whether nothing in the directory `whole`, itself included, is a link that leaves `root`.
fn stays(whole: &Path, root: &Path) -> bool {
    let inside = |path: &Path| shiba_pkg::physical(path).is_ok_and(|real| real.starts_with(root));
    let mut pending = vec![whole.to_path_buf()];
    let mut seen = 0;
    while let Some(dir) = pending.pop() {
        if !inside(&dir) {
            return false;
        }
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            seen += 1;
            let Ok(kind) = entry.file_type() else {
                return false;
            };
            if kind.is_symlink() && !inside(&entry.path()) || seen > MOST_SEEN {
                return false;
            }
            if kind.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    true
}

/// What converting a file needs that threads share.
#[derive(Clone)]
struct Look<'a> {
    source: PathBuf,
    pastes: bool,
    checked: bool,
    plan: &'a Plan,
    package: &'a CargoPackage,
    crates: Arc<Crate>,
    /// As in [`Names`].
    roots: HashMap<usize, usize>,
    library: Option<usize>,
}

/// A file after the rules that need nothing of the new project.
struct First {
    text: String,
    lines: usize,
    counts: rules::Counts,
    findings: Vec<Finding>,
    /// The crates that only derived, once their derives were rewritten.
    replaced: Vec<&'static str>,
    /// The crate and the name of each use of one.
    sites: Vec<(String, String)>,
    extensions: Vec<Extension>,
    source: Source,
    /// `None` if the text does not lex.
    words: Option<tree::Names>,
    /// The crates as the module sees them, if it hides some.
    seen: Option<Crate>,
}

/// A file whose names of files and crates are those of the new project.
struct Edited {
    text: String,
    /// The line that each one was.
    lines: Option<Vec<usize>>,
    lexes: bool,
}

/// What the rules made of a file.
struct Last {
    text: String,
    lines: Option<Vec<usize>>,
    new: Option<Result<rules::Rewritten, &'static str>>,
}

impl Look<'_> {
    fn expanded(&self, rust: &Path) -> Option<Arc<expand::Expanded>> {
        expand::overlaid(&self.source.join(rust))
    }

    /// `None` when the file cannot be read.
    fn first(&self, placed: &Placed, items: &Items) -> Option<First> {
        items.forget();
        let rust = &placed.module.rust;
        let (plan, package) = (self.plan, self.package);
        let mut counts = rules::Counts::new();
        let mut findings = Vec::new();
        let text = tree::read(&self.source, rust).ok()?;
        let lines = text.lines().count();
        let html = self.expanded(rust).map_or(0, |file| file.html);
        rules::count(&mut counts, maud::RULE, html);
        let (seen, unsure) = (tree::parse(&text, syn::parse_file).ok())
            .filter(|_| package.edition >= 2018)
            .map_or((None, Vec::new()), |file| {
                (self.crates).seen_from(placed.walk, &placed.module.path, &file)
            });
        for written in crate::names::paths(text.parse().unwrap_or_default(), &[]) {
            let head = &written.parts[0].0;
            if unsure.contains(head) && written.parts.len() > 1 {
                let what = format!("`{head}::` is taken for the module `{head}` of the project: if it is the crate, give the module another name in the Rust code");
                findings.push(Finding::new(Kind::Check, rust, written.line, what));
            }
        }
        let crates = seen.as_ref().unwrap_or(&self.crates);
        let replaced = errors::replaced(&text, crates);
        let sites = (deps::sites(&text, crates).into_iter())
            .filter(|(package, ..)| !replaced.contains(&package.as_str()))
            .map(|(package, item, _)| (package, item))
            .collect();
        let held = (!self.pastes)
            .then(|| elses::held(&text, crates, package.edition, &mut counts))
            .flatten();
        let text = held.unwrap_or(text);
        let place = (self.roots[&placed.walk], placed.module.path.clone());
        let (differ, extended) = behaviour::find(
            &text,
            crates,
            Here::new(&items.functions, place.clone()),
            package.edition,
        );
        let mut sums = Vec::new();
        if let Ok(file) = tree::parse(&text, syn::parse_file) {
            sums = sums::find(&file, crates, self.checked);
        }
        for (line, what) in differ.into_iter().chain(sums) {
            findings.push(Finding::new(Kind::Check, rust, line, what));
        }
        let mut extensions = Vec::new();
        for (ty, method, own, line) in extended {
            let text = format!("`{own}::{method}` on `{ty}`: `{ty}` has its own `{method}`, which a call by name takes");
            extensions.push(Extension {
                ty,
                method,
                finding: Finding::new(Kind::Check, rust, line, text),
            });
        }
        let own = plan.dir.join(&placed.module.out);
        let (names, mut uses) = items.links(&text, &place, crates);
        uses.remove(&own);
        let root = &plan.modules[placed.walk].module.rust;
        let source = Source {
            rust: rust.clone(),
            out: own,
            inlined: placed.module.inline.is_some(),
            generated: false,
            root: root.clone(),
            roots: BTreeSet::from([root.clone()]),
            path: placed
                .test
                .iter()
                .chain(&placed.module.path)
                .cloned()
                .collect(),
            names,
            uses,
        };
        let text = if package.edition < 2021 {
            rules::plain_messages(&text).unwrap_or(text)
        } else {
            text
        };
        let context = tauri::context(&text, crates, &self.source, &package.dir, rust);
        let text = context.map_or(text, |new| {
            for (line, what) in new.findings {
                findings.push(Finding::new(Kind::NotConverted, rust, line, what));
            }
            for (line, what) in new.differ {
                findings.push(Finding::new(Kind::Check, rust, line, what));
            }
            new.text
        });
        let mut done = Outcome::default();
        let text = items.rewrite(&text, &place, &mut done).unwrap_or(text);
        for (rule, times) in done.counts {
            *counts.entry(rule).or_default() += times;
        }
        for (line, what) in done.findings {
            findings.push(Finding::new(Kind::NotConverted, rust, line, what));
        }
        Some(First {
            words: tree::names(&text),
            text,
            lines,
            counts,
            findings,
            replaced,
            sites,
            extensions,
            source,
            seen,
        })
    }

    fn last(&self, placed: &Placed, edited: Edited, seen: Option<Crate>, items: &Items) -> Last {
        let Edited { text, lines, lexes } = edited;
        if !lexes {
            return Last {
                text,
                lines,
                new: None,
            };
        }
        let crates = seen.as_ref().unwrap_or(&self.crates);
        let place = (self.roots[&placed.walk], placed.module.path.clone());
        let mut here = Here::new(&items.functions, place);
        here.program &= placed.test.is_none() && !placed.module.out.ends_with("src/lib.shiba");
        here.test = placed.test.clone().zip(self.library);
        here.apart = placed.test.is_some();
        here.file = placed.module.out.display().to_string();
        here.rust = placed.module.rust.to_string_lossy().replace('\\', "/");
        here.lines =
            (self.expanded(&placed.module.rust)).map_or_else(Vec::new, |file| file.lines.clone());
        if let Some(lines) = &lines {
            let first = |line: usize| here.lines.get(line - 1).copied().unwrap_or(line);
            here.lines = lines.iter().map(|line| first(*line)).collect();
        }
        here.trial = here.apart || turns::trial(placed.walk, &placed.module.path, crates);
        let path = module_path(self.plan, placed, self.package);
        let new = rules::rewrite_in(&text, crates, &here, &path);
        Last { text, lines, new }
    }
}

impl<'a> Files<'a> {
    fn new(
        source: &'a Path,
        packages: &[CargoPackage],
        plans: &[Plan],
        made: &'a builds::Made,
        findings: &'a mut Vec<Finding>,
    ) -> Files<'a> {
        let mut converted: HashMap<PathBuf, Vec<(PathBuf, PathBuf)>> = HashMap::new();
        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut manifests = BTreeMap::new();
        for plan in plans {
            let own = packages[plan.cargo].dir.join("Cargo.toml");
            let new = plan.dir.join(shiba_pkg::MANIFEST);
            manifests.entry(own).or_insert(new);
        }
        let mut taken = BTreeSet::from(["port.md".to_string(), "port-rest.md".to_string()]);
        let script = |plan: &Plan| lower(&plan.dir.join(BUILD_SCRIPT));
        let scripts: BTreeSet<String> = plans.iter().map(script).collect();
        for plan in plans {
            for name in [shiba_pkg::MANIFEST, shiba_pkg::LOCKFILE, BUILD_SCRIPT] {
                taken.insert(lower(&plan.dir.join(name)));
            }
            let src = packages[plan.cargo].dir.join("src");
            if !moved.iter().any(|(from, _)| *from == src) {
                moved.push((src, plan.dir.join("src")));
            }
            for placed in &plan.modules {
                taken.insert(lower(&plan.dir.join(&placed.module.out)));
                let places = converted.entry(placed.module.rust.clone()).or_default();
                places.push((plan.dir.clone(), plan.dir.join(&placed.module.out)));
            }
        }
        moved.sort_by_key(|(from, _)| std::cmp::Reverse(from.components().count()));
        Files {
            source,
            findings,
            out: BTreeMap::new(),
            extensions: Vec::new(),
            words: Vec::new(),
            pastes: false,
            checked: false,
            derived: BTreeSet::new(),
            underived: BTreeSet::new(),
            converted,
            moved,
            copied: BTreeSet::new(),
            assets: HashMap::new(),
            named: BTreeSet::new(),
            made,
            manifests,
            below: RefCell::default(),
            dirs: OnceCell::new(),
            readers: sources::Readers::default(),
            taken,
            scripts,
            large: Vec::new(),
            copies_all: false,
            copies: Vec::new(),
            stuck: false,
        }
    }

    fn add(&mut self, path: PathBuf, contents: Vec<u8>) {
        self.out.insert(path, contents);
    }

    fn copy(&mut self, path: PathBuf, contents: Vec<u8>) {
        self.copied.insert(path.clone());
        self.add(path, contents);
    }

    /// What the source's file or directory `path` is now, for code of the package in `dir`.
    fn target(&self, dir: &Path, path: &Path) -> Option<sources::Target> {
        if let Some(places) = self.converted.get(path) {
            let own = places.iter().find(|(package, _)| package == dir);
            let (_, new) = own.or_else(|| places.first())?;
            return Some(sources::Target::File(new.clone()));
        }
        if let Some(new) = self.manifests.get(path) {
            return Some(sources::Target::Manifest(new.clone()));
        }
        if path.ends_with("Cargo.toml") && self.source.join(path).is_file() {
            return Some(sources::Target::NoManifest);
        }
        let dirs = self.dirs.get_or_init(|| {
            let dirs = self
                .converted
                .keys()
                .flat_map(|file| file.ancestors().skip(1));
            dirs.map(Path::to_path_buf).collect()
        });
        (dirs.contains(path)).then_some(sources::Target::Directory)
    }

    /// How many converted files are still below `dir` in the output, and whether some went or
    /// others came.
    fn kept(&self, dir: &sources::Dir) -> (usize, bool) {
        let key = (dir.old.clone(), dir.new.clone());
        *(self.below.borrow_mut().entry(key)).or_insert_with(|| {
            let mut kept = (0, false);
            for (old, places) in &self.converted {
                let was = old.starts_with(&dir.old);
                let is = places.iter().any(|(_, new)| new.starts_with(&dir.new));
                kept.0 += usize::from(was && is);
                kept.1 |= was != is;
            }
            kept
        })
    }

    /// Find the functions that read the files they are given.
    fn readers(&mut self, packages: &[CargoPackage], plans: &[Plan]) {
        let mut readers = sources::Readers::default();
        for lib in packages.iter().filter_map(|package| package.lib.as_ref()) {
            readers.library(lib.name.replace('-', "_"), lib.path.clone());
        }
        // The second time, those that call one of the first.
        for again in [false, true] {
            if again && readers.is_empty() {
                break;
            }
            // No other code calls a function of a build script.
            for plan in plans.iter().filter(|plan| !plan.is_script()) {
                let find = |path: &Path| self.target(&plan.dir, path);
                for placed in &plan.modules {
                    let rust = &placed.module.rust;
                    let Ok(text) = tree::read(self.source, rust) else {
                        continue;
                    };
                    let home = sources::Home {
                        dir: sources::Dir {
                            old: packages[plan.cargo].dir.clone(),
                            new: plan.dir.clone(),
                        },
                        find: &find,
                        kept: &|dir| self.kept(dir),

                        rust,
                        test: placed.test.is_some(),
                    };
                    if let Ok(file) = tree::parse(&text, syn::parse_file) {
                        readers.add(&text, &file, &home);
                    }
                }
            }
            readers.settle();
        }
        self.readers = readers;
    }

    /// R46 on `text`; `reads` if it includes a converted file.
    fn sources(
        &mut self,
        plan: &Plan,
        package: &CargoPackage,
        (rust, placed): (&Path, &Placed),
        text: &str,
        reads: bool,
        (edits, summary): (&mut Edits, &mut Package),
    ) {
        let Ok(file) = tree::parse(text, syn::parse_file) else {
            return;
        };
        let find = |path: &Path| self.target(&plan.dir, path);
        let home = sources::Home {
            dir: sources::Dir {
                old: package.dir.clone(),
                new: plan.dir.clone(),
            },
            find: &find,
            kept: &|dir| self.kept(dir),

            rust,
            test: placed.test.is_some(),
        };
        let found = sources::rewrite(text, &file, &home, &self.readers, reads, edits);
        rules::count(&mut summary.rules, sources::RULE, found.names);
        rules::count(&mut summary.rules, sources::ENDS, found.ends);
        let check = found.check.into_iter().map(|one| (Kind::Check, one));
        let searches = found.searches.into_iter().map(|one| (Kind::Search, one));
        for (kind, (line, what)) in check.chain(searches) {
            self.findings.push(Finding::new(kind, rust, line, what));
        }
    }

    /// Whether a file of cargo's settings has profiles, which are then those that count.
    fn configured(&mut self) -> bool {
        let named = [".cargo/config.toml", ".cargo/config"].map(PathBuf::from);
        let found = named.into_iter().find(|file| {
            let text = shiba_pkg::files::read_to_string(self.source.join(file)).unwrap_or_default();
            text.contains("profile")
        });
        if let Some(file) = &found {
            let text = "the profiles here are not read: put them in `shiba.toml`".to_string();
            self.findings
                .push(Finding::new(Kind::Manifest, file, 0, text));
        }
        found.is_some()
    }

    /// Something to check of the whole of `package`.
    fn finding_of(&mut self, package: &CargoPackage, text: &str) {
        let file = package.dir.join("Cargo.toml");
        self.findings
            .push(Finding::new(Kind::Check, &file, 0, text.to_string()));
    }

    /// What a crate's stand-in does otherwise, once for each package.
    fn differences(&mut self, package: &CargoPackage, summary: &Package) {
        for name in summary.crates.keys() {
            let provided = summary.provided.contains_key(name);
            let entry = deps::table().get(name);
            let Some(entry) = entry.filter(|entry| entry.to.is_some() || provided) else {
                continue;
            };
            // With `beside`, that is of the package.
            let differs = entry.differs.as_ref();
            let differs = differs.filter(|_| provided || entry.beside.is_none());
            let has = |feature: &String| {
                (package.deps.iter())
                    .any(|dep| dep.package == *name && dep.features.contains(feature))
            };
            let whole = package.dir.join("Cargo.toml");
            let mut found: Vec<Finding> = (differs.iter())
                .map(|text| Finding::new(Kind::Check, &whole, 0, (*text).clone()))
                .collect();
            let differ = |note: &&deps::Note| !note.without.as_ref().is_some_and(&has);
            let files = summary.crates[name]
                .files
                .iter()
                .filter(|_| !entry.notes.is_empty());
            let texts: Vec<(&PathBuf, String)> = files
                .filter_map(|file| Some((file, tree::read(self.source, file).ok()?)))
                .collect();
            for note in entry.notes.iter().filter(differ) {
                let of = |file: &PathBuf, text: &str| {
                    let lines = note.lines(text).into_iter();
                    lines.map(|at| (file.clone(), at)).collect::<Vec<_>>()
                };
                let mut places: Vec<(PathBuf, usize)> = texts
                    .iter()
                    .flat_map(|(file, text)| of(file, text))
                    .collect();
                // It may still meet a value of code that has one.
                if places.is_empty() && (self.words.iter()).any(|text| !note.lines(text).is_empty())
                {
                    places.push((whole.clone(), 0));
                }
                for (file, at) in places {
                    found.push(Finding::new(Kind::Check, &file, at, note.text.clone()));
                }
            }
            // There may be thousands.
            let key = |found: &Finding| (found.file.clone(), found.line, found.text.clone());
            let mut known: HashSet<_> = (self.findings.iter())
                .filter(|one| one.kind == Kind::Check && one.within.is_none())
                .map(key)
                .collect();
            found.retain(|one| known.insert(key(one)));
            self.findings.extend(found);
        }
    }

    /// What the names of the crate `plan` holds stand for.
    fn names(
        &self,
        plan: &Plan,
        package: &CargoPackage,
        packages: &[CargoPackage],
        bundled: &[PathBuf],
    ) -> Crate {
        let mut crates = Crate {
            name: package.name.clone(),
            version: package.version.clone(),
            home: home(&plan.dir),
            ..Crate::default()
        };
        let mut files = Vec::new();
        for placed in &plan.modules {
            if let Ok(text) = tree::read(self.source, &placed.module.rust) {
                let file = tree::parse(&text, syn::parse_file).ok();
                files.push((placed, text, file));
            }
        }
        let words: BTreeSet<&str> = (files.iter())
            .flat_map(|(_, text, _)| text.split(|c: char| c != '_' && !c.is_alphanumeric()))
            .collect();
        // Those the root holds as `mod name { .. }`.
        let held: BTreeSet<String> = (files.iter())
            .filter(|(placed, ..)| placed.module.path.is_empty())
            .flat_map(|(_, _, file)| file.iter().flat_map(|file| &file.items))
            .filter_map(|item| match item {
                syn::Item::Mod(item) => Some(item.ident.to_string()),
                _ => None,
            })
            .collect();
        // The name the code uses for each of the project's crates.
        let own: Vec<String> = (package.deps.iter())
            .filter_map(|dep| {
                let path = dep.path.as_ref()?;
                let target = packages.iter().find(|package| package.dir == *path)?;
                Some(called(dep, target))
            })
            .collect();
        let uses = uses(packages);
        let free = |new: &String| {
            let taken = |new: &String| {
                (package.deps.iter()).any(|dep| self::head(dep) == *new)
                    || own.contains(new)
                    || uses.contains(new.as_str())
                    || (plan.modules.iter()).any(|placed| placed.module.path.contains(new))
                    || words.contains(new.as_str())
            };
            let (mut free, mut count) = (new.clone(), 1);
            while taken(&free) {
                count += 1;
                free = format!("{new}{count}");
            }
            free
        };
        let heads: Vec<String> = (package.deps.iter().map(self::head))
            .chain(own.iter().cloned())
            .collect();
        // The project's crates that have no such name anywhere give none either.
        let gives = |head: &String, name: &str| {
            let dep = package.deps.iter().find_map(|dep| {
                let target = (packages.iter()).find(|one| Some(&one.dir) == dep.path.as_ref())?;
                (called(dep, target) == *head).then_some(target)
            });
            dep.is_none_or(|dep| {
                let inside = |lib: &Target| {
                    lib.path.starts_with(&dep.dir)
                        && lib.path.extension().is_some_and(|end| end == "rs")
                };
                !dep.lib.as_ref().is_some_and(inside) || mentions(&self.source.join(&dep.dir), name)
            })
        };
        // A build mounts what a used package needs too. Where the name may mean something
        // else in the code, the check reports the clash.
        for name in own.iter().filter(|name| uses.contains(&*mount(name))) {
            let parsed = files.iter().filter_map(|(.., file)| file.as_ref());
            let giving = heads
                .iter()
                .filter(|head| *head == name || gives(head, name));
            let heads = from_crates(parsed, giving.cloned().collect());
            let bound = (plan.modules.iter()).any(|placed| placed.module.path.contains(name))
                || (files.iter())
                    .any(|(.., file)| file.as_ref().is_none_or(|f| binds(f, name, &heads)));
            if !bound {
                let new = free(&format!("{}_lib", mount(name)));
                crates.given.insert(name.clone(), new);
            }
        }
        for dep in package.deps.iter().filter(|dep| dep.shiba.is_some()) {
            crates.there.insert(head(dep));
        }
        for dep in package.deps.iter().filter(|dep| dep.is_crate()) {
            let head = head(dep);
            let stands = stand_in(&dep.package, bundled).is_some();
            if stands {
                crates.standing.insert(dep.package.clone());
            }
            if beside(&dep.package, bundled).is_some() && mounts(&head) {
                crates.beside.insert(dep.package.clone());
            }
            // shiba's own package of that name may come in by way of another.
            let own = uses.contains(head.as_str())
                || (bundled.iter()).any(|dir| dir.join(&head).join(shiba_pkg::MANIFEST).is_file());
            // As may a module of the project at its root.
            let module = held.contains(&head)
                || (plan.modules.iter()).any(|placed| *placed.module.path == [head.clone()]);
            if stands && (own || module || !mounts(&head)) {
                let new = format!("{}_crate", head.to_lowercase());
                let free = free(&new);
                if mounts(&free) {
                    crates.renamed.insert(head.clone(), free);
                }
            }
            crates.crates.insert(head, dep.package.clone());
        }
        // Each again: no span is left of the ones before the last.
        let parsed = |text: &str, file: &Option<syn::File>| {
            file.as_ref()
                .and_then(|_| tree::parse(text, syn::parse_file).ok())
        };
        for (placed, text, file) in &files {
            if let Some(file) = &parsed(text, file) {
                crates.note(placed.walk, &placed.module.path, file);
                // One in the root is seen in every file.
                let root = placed.module.path.is_empty();
                for (name, alias, _) in deps::extern_crates(file).into_iter().filter(|_| root) {
                    if let (Some(alias), Some(package)) = (alias, crates.crates.get(&name).cloned())
                    {
                        crates.crates.insert(alias, package);
                    }
                }
                crates.add(file, text.parse().unwrap_or_default());
            }
        }
        for (placed, text, file) in &files {
            if let Some(file) = &parsed(text, file) {
                let trial = placed.test.is_some()
                    || turns::trial(placed.walk, &placed.module.path, &crates);
                let found = turns::homes(file, &crates, trial);
                crates.turns.extend(found);
            }
        }
        crates
    }

    /// Convert the modules of `plan`, putting inlined ones into their parents.
    fn modules<'env>(
        &mut self,
        (plan, package): (&'env Plan, &'env CargoPackage),
        names: &Names<'_>,
        pool: &Pool<'env, Items>,
        summary: &mut Package,
    ) {
        let mut inlined: HashMap<usize, Vec<(usize, String)>> = HashMap::new();
        let mut texts = BTreeMap::new();
        // A child comes after its parent, so it is ready first this way.
        let all = self.converted(plan, package, names, pool, summary);
        for ((at, placed), text) in plan.modules.iter().enumerate().rev().zip(all) {
            let rust = &placed.module.rust;
            let Some(mut text) = text else {
                continue;
            };
            if let Some(children) = inlined.remove(&at) {
                match tree::inline(&text, &children) {
                    Some(new) => {
                        *summary
                            .rules
                            .entry("R6 modules put into their parent")
                            .or_default() += children.len();
                        text = new;
                    }
                    None => self.finding(
                        rust,
                        0,
                        "importer bug: its modules were not put into it".to_string(),
                    ),
                }
            }
            if let Some(place) = placed.module.inline {
                // The parent's index is within its own walk.
                let parent = placed.walk + place.parent;
                inlined.entry(parent).or_default().push((place.nth, text));
                continue;
            }
            texts.insert(at, text);
        }
        let shared = self.share(plan, package, &mut texts, summary);
        let mut names = (["bindings", "generated_bindings"]
            .map(str::to_string)
            .into_iter())
        .chain((2..).map(|at| format!("generated_bindings{at}")));
        let name = names.find(|name| apart::is_free(name, texts.values()));
        let name = name.unwrap_or_default();
        for (at, mut text) in texts.into_iter().rev() {
            let module = &plan.modules[at].module;
            let out = shared.moved.get(&at).map_or(&module.out, |(out, _)| out);
            let parts = apart::split(&text, &name, &module.rust);
            let place = parts.as_ref().and_then(|_| self.child(plan, out, &name));
            if let Some(((own, new), place)) = parts.zip(place) {
                text = own;
                self.taken.insert(lower(&place));
                rules::count(&mut summary.rules, apart::RULE, 1);
                let new = self.finish(&module.rust, new, summary);
                self.add(place.clone(), new.into_bytes());
                summary
                    .sources
                    .extend(generated(&summary.sources, &plan.dir.join(out), place));
            }
            let text = self.finish(&module.rust, apart::plain(text), summary);
            self.add(plan.dir.join(out), text.into_bytes());
        }
    }

    /// The place of the child `name` of the module in `out`, if it can have one.
    fn child(&self, plan: &Plan, out: &Path, name: &str) -> Option<PathBuf> {
        // Every other program has what is beside `src/main.shiba` as a module of its own.
        let is_shared = || {
            let mut outs = plan.modules.iter().map(|one| &one.module.out);
            outs.any(|one| one.starts_with("src/bin") || one == Path::new("src/lib.shiba"))
        };
        let dir = match out.file_name()?.to_str()? {
            "main.shiba" if out.parent()? == Path::new("src") && is_shared() => return None,
            "mod.shiba" => out.parent()?.to_path_buf(),
            "lib.shiba" | "main.shiba" if out.parent()? == Path::new("src") => PathBuf::from("src"),
            // The children of a program there are not beside it.
            _ if out.parent()?.ends_with("src/bin") => return None,
            _ => out.with_extension(""),
        };
        let place = plan.dir.join(dir).join(name).with_extension("shiba");
        let below = lower(&place.with_extension(""));
        (!self.taken.iter().any(|path| path.starts_with(&below))).then_some(place)
    }

    /// Modules that several tests have, in the texts of `plan`, by the number of their module.
    fn share(
        &mut self,
        plan: &Plan,
        package: &CargoPackage,
        texts: &mut BTreeMap<usize, String>,
        summary: &mut Package,
    ) -> shared::Shared {
        let all = (plan.modules.iter().enumerate()).filter_map(|(at, placed)| {
            let one = shared::One {
                rust: &placed.module.rust,
                out: &placed.module.out,
                test: placed.test.as_deref()?,
                path: &placed.module.path,
                inlined: placed.module.inline.is_some(),
            };
            Some((at, one))
        });
        // Any other thing of that name is left alone, whatever it is.
        let mut words: BTreeSet<String> = (package.deps.iter())
            .flat_map(|dep| [&dep.key, &dep.package])
            .map(|name| name.replace('-', "_"))
            .collect();
        for text in texts.values() {
            let all = text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'));
            words.extend(
                all.filter(|word| word.ends_with("_tests"))
                    .map(String::from),
            );
        }
        let known = |name: &str| {
            let out = Path::new("src").join(name);
            words.contains(name)
                || (plan.modules.iter()).any(|placed| {
                    let module = &placed.module;
                    module.out == out.with_extension("shiba")
                        || module.out.starts_with(&out)
                        || module.path.iter().any(|part| part == name)
                })
        };
        // As it is on the disk: an expanded one is the same for every test.
        let macros = |rust: &Path| {
            let text = shiba_pkg::files::read(self.source.join(rust)).unwrap_or_default();
            let text = String::from_utf8_lossy(&text);
            (["macro_rules", "macro_use", "#![cfg"].iter()).any(|word| text.contains(word))
        };
        let shared = shared::find(&all.collect(), texts, &known, &macros);
        if shared.count == 0 {
            return shared;
        }
        *summary.rules.entry(shared::RULE).or_default() += shared.count;
        summary.files -= shared.gone.len();
        let place = |out: &Path| -> Option<PathBuf> {
            let new = shared.instead.get(out.strip_prefix(&plan.dir).ok()?)?;
            Some(plan.dir.join(new))
        };
        let mut roots: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
        for source in &summary.sources {
            if let Some(new) = place(&source.out) {
                roots.entry(new).or_default().insert(source.root.clone());
            }
        }
        for at in &shared.gone {
            let module = &plan.modules[*at].module;
            let lines =
                tree::read(self.source, &module.rust).map_or(0, |text| text.lines().count());
            summary.lines -= lines.min(summary.lines);
            let out = plan.dir.join(&module.out);
            summary.sources.retain(|source| source.out != out);
        }
        for (at, (_, path)) in &shared.moved {
            let out = plan.dir.join(&plan.modules[*at].module.out);
            for source in (summary.sources.iter_mut()).filter(|source| source.out == out) {
                source.path.clone_from(path);
            }
        }
        for source in &mut summary.sources {
            if let Some(new) = place(&source.out) {
                source
                    .roots
                    .extend(roots.get(&new).into_iter().flatten().cloned());
                source.out = new;
            }
            let uses = std::mem::take(&mut source.uses);
            source.uses = (uses.into_iter())
                .map(|out| place(&out).unwrap_or(out))
                .filter(|out| *out != source.out)
                .collect();
        }
        for places in self.converted.values_mut() {
            for (_, out) in places.iter_mut() {
                if let Some(new) = place(out) {
                    *out = new;
                }
            }
            places.dedup();
        }
        // What each copy gave is one finding now.
        let files: BTreeSet<&PathBuf> = (shared.moved.keys())
            .map(|at| &plan.modules[*at].module.rust)
            .collect();
        let mut seen: Vec<Finding> = Vec::new();
        self.findings.retain(|found| {
            let again = files.contains(&found.file) && seen.contains(found);
            if files.contains(&found.file) && !again {
                seen.push(found.clone());
            }
            !again
        });
        shared
    }

    /// Copy the files that the build script of `package` names.
    fn needed(&mut self, plan: &Plan, package: &CargoPackage) {
        let Some(script) = &package.script else {
            return;
        };
        for (line, file) in &package.left {
            self.named(plan, package, script, *line, file);
        }
    }

    /// Copy what `bundle` names into the package, and give the tables that name it there.
    fn bundle(&mut self, plan: &Plan, package: &CargoPackage, bundle: &mut Bundle) -> String {
        let is_main = !plan.library && !plan.examples;
        if is_main {
            let bins = plan.bins.iter().map(String::as_str);
            let programs: Vec<&str> = std::iter::once(plan.name.as_str()).chain(bins).collect();
            for finding in bundle.settle(&programs) {
                self.findings.push(finding);
            }
        }
        let own = (bundle.files.iter().chain(bundle.brought())).filter(|_| is_main);
        for file in bundle.shared.iter().chain(own) {
            let place = plan.dir.join(&file.place);
            let (by, line) = &file.by;
            // What code names may be there already.
            let is_there = self.copied.contains(&place)
                || matches!(&file.content, bundle::Content::Copy(from)
                    if self.copies.iter().any(|(old, to)| *to == place
                        && self.real(from).as_ref() == Some(old)));
            if is_there {
                continue;
            }
            if !self.taken.insert(lower(&place)) || self.out.contains_key(&place) {
                let text = format!(
                    "`{}` was not copied: another file of the new project has that name",
                    shown(&paths::slashed(&file.place))
                );
                self.finding(by, *line, text);
                continue;
            }
            match &file.content {
                bundle::Content::Text(text) => self.add(place, text.clone().into_bytes()),
                bundle::Content::Copy(from) => {
                    if is_key(from) {
                        let text = format!(
                            "`{}` may hold a private key: it was copied as the program is to \
                             have it",
                            shown(&paths::slashed(from))
                        );
                        self.finding(by, *line, text);
                    }
                    match self.real(from) {
                        Some(real) => self.copies.push((real, place)),
                        None => self.finding(by, *line, gone(from)),
                    }
                }
            }
        }
        let home = is_main.then(|| installed(plan, package));
        // An installer has one package of programs: that of the one that a user starts.
        let first = package.default_run.as_ref().unwrap_or(&package.name);
        let is_first = |home: &bundle::Home| {
            let main = home.programs.first();
            main.is_some_and(|(_, name)| name == first) || package.bins.len() == 1
        };
        bundle.is_apart = !home.as_ref().is_some_and(is_first);
        if let Some(home) = home
            .as_ref()
            .filter(|_| !bundle.is_apart && bundle.has_installer())
        {
            let is_in = |bin: &&Target| home.programs.iter().any(|(_, name)| *name == bin.name);
            for bin in package.bins.iter().filter(|bin| !is_in(bin)) {
                let text = format!(
                    "the program `{}` is a package of its own: `[bundle]` does not install it",
                    shown(&bin.name)
                );
                self.finding(&bin.path, 0, text);
            }
        }
        bundle.tables(home.as_ref(), self.findings)
    }

    /// Give a script to the other programs of its package that have no library to have it for
    /// them.
    fn scripts(&mut self, plan: &Plan, plans: &[Plan]) {
        let Some(text) = self.out.get(&plan.dir.join(BUILD_SCRIPT)).cloned() else {
            return;
        };
        for at in plan.script_of.iter().skip(1) {
            self.add(plans[*at].dir.join(BUILD_SCRIPT), text.clone());
        }
    }

    /// Report the files that are in the output more than once.
    fn copies(&mut self) {
        let mut twice: Vec<(&PathBuf, usize)> = (self.converted.iter())
            .filter(|(_, places)| places.len() > 1)
            .map(|(rust, places)| (rust, places.len()))
            .collect();
        twice.sort();
        for (rust, times) in twice {
            (self.findings).push(Finding::new(Kind::Check, rust, 0, copied(times)));
        }
    }

    /// Say so if `file` stays out since its place is that of a package's build script.
    fn no_script(&mut self, rust: &Path, line: usize, file: &Path, place: &Path) {
        if self.scripts.contains(&lower(place)) && !self.assets.contains_key(file) {
            let text = format!(
                "`{}` was not copied: a build runs a file of that name",
                shown(&paths::slashed(file))
            );
            self.finding(rust, line, text);
        }
    }

    /// The physical path of the project's file `path`, for a copy that follows no link later.
    fn real(&self, path: &Path) -> Option<PathBuf> {
        let root = shiba_pkg::physical(&paths::real_root(self.source, path)).ok()?;
        let real = shiba_pkg::physical(&self.source.join(path)).ok()?;
        real.starts_with(root).then_some(real)
    }

    /// Copy what is in a directory that is large, however much; whether that can be done.
    fn copy_large(&mut self, large: &Large) -> bool {
        let whole = self.source.join(&large.path);
        let (files, _, all) = assets(&whole, u64::MAX, MOST_SEEN);
        for file in files.iter().filter(|_| all) {
            let Ok(below) = file.strip_prefix(&whole) else {
                continue;
            };
            let place = large.place.join(below);
            let hidden = |part: Component| part.as_os_str().to_string_lossy().starts_with('.');
            if below.components().any(hidden) {
                continue;
            }
            let path = large.path.join(below);
            if !self.taken.insert(lower(&place)) {
                self.no_script(&large.rust, large.line, &path, &place);
                continue;
            }
            if is_key(file) {
                let text = format!(
                    "`{}` may hold a private key: it was copied because `{}` names it",
                    shown(&paths::slashed(&path)),
                    shown(&large.value)
                );
                self.finding(&large.rust, large.line, text);
            }
            match self.real(&path) {
                Some(real) => self.copies.push((real, place)),
                None => self.finding(&large.rust, large.line, gone(&path)),
            }
        }
        all
    }

    /// What of the directory `path` is not at `place`. An import with the option copies it: a
    /// command for that would have to leave out what [`assets`] does.
    fn missing(&self, path: &Path, place: &Path, linked: bool) -> String {
        use std::fmt::Write as _;
        const MOST: usize = 8;
        let whole = self.source.join(path);
        let (files, ..) = assets(&whole, u64::MAX, MOST_SEEN);
        let (mut count, mut size) = (0, 0);
        let mut keys = Vec::new();
        // By folder in it, whether something of that is there.
        let mut folders: BTreeMap<String, bool> = BTreeMap::new();
        for file in &files {
            let Ok(below) = file.strip_prefix(&whole) else {
                continue;
            };
            let parts: Vec<_> = below.components().map(Component::as_os_str).collect();
            if parts
                .iter()
                .any(|part| part.to_string_lossy().starts_with('.'))
            {
                continue;
            }
            let is_there = self.taken.contains(&lower(&place.join(below)));
            if !is_there {
                count += 1;
                size += std::fs::metadata(file).map_or(0, |file| file.len());
                if is_key(file) {
                    keys.push(format!("`{}`", shown(&paths::slashed(below))));
                }
            }
            if let [folder, _, ..] = parts.as_slice() {
                *folders
                    .entry(folder.to_string_lossy().into_owned())
                    .or_default() |= is_there;
            }
        }
        let gone: Vec<String> = (folders.iter().filter(|(_, there)| !**there))
            .map(|(folder, _)| format!("`{}/`", shown(folder)))
            .collect();
        #[allow(clippy::cast_precision_loss)]
        let megabytes = size as f64 / 1_000_000.0;
        let mut text = format!(
            "Missing: {count} file{}, {megabytes:.1} MB",
            if count == 1 { "" } else { "s" }
        );
        if !gone.is_empty() && !linked {
            let _ = write!(
                text,
                ", with all of {}",
                gone[..gone.len().min(MOST)].join(", ")
            );
            if gone.len() > MOST {
                let _ = write!(text, " and {} more folders", gone.len() - MOST);
            }
        }
        text.push_str(". An import with `--copy-assets` copies them");
        if !keys.is_empty() {
            let _ = write!(text, ". A private key may be in {}", keys.join(", "));
        }
        text
    }

    /// Put a link where a directory is too large to copy, or say that one is needed.
    fn links(&mut self) -> Vec<(PathBuf, PathBuf)> {
        let mut made: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut told: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut all = std::mem::take(&mut self.large);
        if self.copies_all {
            all.retain(|large| !self.copy_large(large));
        }
        // What holds another first.
        all.sort_by_key(|large| large.path.components().count());
        for large in all {
            let Large {
                path,
                place,
                rust,
                line,
                value,
                src,
            } = large;
            let whole = self.source.join(&path);
            let near =
                |other: &Path| below_any_case(other, &place) || below_any_case(&place, other);
            let below =
                |other: &Path| below_any_case(other, &place) && !below_any_case(&place, other);
            // Another spelling of its name, where the file system takes any.
            let other = !listed(self.source, &path);
            let done = made.iter().any(|(there, _)| {
                *there == place || other && below_any_case(there, &place) && !below(there)
            });
            // What is built there is no asset, and no copy of the project has it.
            let built = (path.components()).any(|part| {
                ["target", "node_modules"]
                    .iter()
                    .any(|name| part.as_os_str() == *name)
            });
            let fits = cfg!(unix)
                && !built
                && paths::root(&path) == Path::new("")
                && !src
                && whole.is_dir()
                && !self.out.keys().any(|out| near(out))
                && !made.iter().any(|(there, _)| near(there))
                && !self
                    .converted
                    .keys()
                    .any(|file| below_any_case(file, &path))
                && stays(&whole, &paths::real_root(self.source, &path));
            let part = |there: &Path| below(there) && (other || there.starts_with(&place));
            let part =
                self.out.keys().any(|out| part(out)) || made.iter().any(|(there, _)| part(there));
            // Those in it are told of with it.
            let around = told.iter().find(|(from, to): &&(PathBuf, PathBuf)| {
                path.strip_prefix(from).ok() == place.strip_prefix(to).ok()
                    && path.starts_with(from)
            });
            let missing = match around {
                Some((from, _)) => {
                    format!(
                        "It is in `{}`, which is told of too",
                        shown(&paths::slashed(from))
                    )
                }
                None => self.missing(&path, &place, done || fits),
            };
            told.push((path.clone(), place.clone()));
            let [value, path, place_] =
                [value, paths::slashed(&path), paths::slashed(&place)].map(|name| shown(&name));
            let text = if done || fits {
                format!(
                    "`{value}` is too much to copy, so `{place_}` is a link to `{path}` in the \
                     Rust project, its hidden files too: what a program or a test writes there \
                     changes that project, and a copy of the new one needs the files. {missing}"
                )
            } else if part {
                format!("`{value}` is too much to copy, and only a part of it is there: copy the rest of `{path}` to `{place_}` if the program reads it there. {missing}")
            } else {
                format!("`{value}` is too much to copy: copy or link `{path}` to `{place_}` if the program reads it there. {missing}")
            };
            (self.findings).push(Finding::new(Kind::Check, &rust, line, text));
            if fits && !done {
                made.push((place, whole));
            }
        }
        made
    }

    /// Compare how both languages read `text`, then format it.
    fn finish(&mut self, rust: &Path, text: String, summary: &mut Package) -> String {
        let Ok(file) = tree::parse(&text, syn::parse_file) else {
            return text;
        };
        if self.stuck {
            self.finding(
                rust,
                0,
                "not compared or formatted, since shiba's parser got stuck on an earlier file"
                    .to_string(),
            );
            return text;
        }
        let Some(parsed) = oracle::parse_within_limit(&text) else {
            self.stuck = true;
            self.finding(
                rust,
                0,
                "shiba's parser does not finish on this file, so `shibac check` hangs: look for \
                 a closure parameter like `|&mut S { .. }|` over several lines"
                    .to_string(),
            );
            return text;
        };
        let verdict = oracle::compare(&file, &parsed);
        summary.compared += verdict.compared;
        summary.skipped += verdict.skipped;
        for name in verdict.differ {
            self.findings.push(Finding::new(
                Kind::Check,
                rust,
                0,
                format!("`fn {name}`: shiba reads its statements differently from Rust; compare it line by line"),
            ));
        }
        match oracle::format(&parsed) {
            Ok(text) => {
                summary.formatted += 1;
                text
            }
            Err(Unformatted::Errors) => text,
            Err(Unformatted::Endless) => {
                self.stuck = true;
                self.finding(
                    rust,
                    0,
                    "not formatted: shiba's parser does not finish on the result".to_string(),
                );
                text
            }
            Err(Unformatted::Changed) => {
                self.finding(
                    rust,
                    0,
                    "not formatted: `shibac fmt` rewrites more than its layout".to_string(),
                );
                text
            }
        }
    }

    /// The texts of the modules of `plan`, the last first; `None` for one that cannot be read.
    /// Threads do what needs nothing but the file; what they find is put in the files' order.
    fn converted<'env>(
        &mut self,
        plan: &'env Plan,
        package: &'env CargoPackage,
        known: &Names<'_>,
        pool: &Pool<'env, Items>,
        summary: &mut Package,
    ) -> Vec<Option<String>> {
        // What is read of such a crate is limited, and told by the order of its uses.
        let alone = !(known.crates.bindings.is_empty() && known.crates.others.is_empty());
        let look = Look {
            source: self.source.to_path_buf(),
            pastes: self.pastes,
            checked: self.checked,
            plan,
            package,
            crates: Arc::clone(&known.crates),
            roots: known.roots.clone(),
            library: known.library,
        };
        let one = look.clone();
        let placed: Vec<&'env Placed> = plan.modules.iter().rev().collect();
        let firsts = pool.map(placed, known.items, false, move |placed, items| {
            one.first(placed, items)
        });
        let mut parts = Vec::new();
        for (placed, first) in plan.modules.iter().rev().zip(firsts) {
            let before = self.findings.len();
            let part = if let Some(mut first) = first {
                let seen = first.seen.take();
                let edited = self.edited((plan, package), placed, first, summary);
                Some((edited, seen))
            } else {
                // Already reported by the walk.
                let rust = self.source.join(&placed.module.rust);
                let bytes = shiba_pkg::files::read(rust).unwrap_or_default();
                self.add(plan.dir.join(&placed.module.out), bytes);
                None
            };
            parts.push((placed, part, self.findings.split_off(before)));
        }
        let lasts = pool.map(
            parts,
            known.items,
            alone,
            move |(placed, part, found), items| {
                let _item = progress::item(placed.module.rust.display(), 1);
                let last = part.map(|(edited, seen)| look.last(placed, edited, seen, items));
                (placed, last, found)
            },
        );
        (lasts.into_iter())
            .map(|(placed, last, found)| {
                self.findings.extend(found);
                Some(self.merge(&placed.module.rust, last?, summary))
            })
            .collect()
    }

    /// Take over what the rules did to `rust`.
    fn merge(&mut self, rust: &Path, last: Last, summary: &mut Package) -> String {
        let Last { text, lines, new } = last;
        // Where a line was before the edits.
        let old = |line: usize| {
            let known = line.checked_sub(1).zip(lines.as_ref());
            known
                .and_then(|(at, lines)| lines.get(at))
                .copied()
                .unwrap_or(line)
        };
        match new {
            None => text,
            Some(Err(why)) => {
                let why = format!("importer bug: left as it was, since {why}");
                self.finding(rust, 0, why);
                text
            }
            Some(Ok(new)) => {
                summary.names_future |= new.names_future;
                for (rule, times) in new.counts {
                    *summary.rules.entry(rule).or_default() += times;
                }
                for ((package, name), times) in new.dropped {
                    let used = summary.crates.entry(package).or_default();
                    *used.dropped.entry(name).or_default() += times;
                    used.files.insert(rust.to_path_buf());
                }
                for (package, name) in new.needs {
                    let used = summary.crates.entry(package.to_string()).or_default();
                    used.items.entry(name.to_string()).or_insert(1);
                    used.files.insert(rust.to_path_buf());
                }
                for (line, what) in new.findings {
                    self.finding(rust, old(line), what);
                }
                for (line, what) in new.differ {
                    self.findings
                        .push(Finding::new(Kind::Check, rust, old(line), what));
                }
                new.text
            }
        }
    }

    /// The text of a module with its files and crates renamed.
    fn edited(
        &mut self,
        (plan, package): (&Plan, &CargoPackage),
        placed: &Placed,
        first: First,
        summary: &mut Package,
    ) -> Edited {
        let rust = &placed.module.rust;
        let out = plan.dir.join(&placed.module.out);
        summary.lines += first.lines;
        for (rule, times) in first.counts {
            *summary.rules.entry(rule).or_default() += times;
        }
        if !first.replaced.contains(&soa::CRATE) && soa::names_it(&first.text) {
            self.underived.insert(package.name.clone());
        }
        for name in first.replaced {
            self.derived.insert((package.name.clone(), name));
        }
        for (package, item) in first.sites {
            let used = summary.crates.entry(package).or_default();
            *used.items.entry(item).or_default() += 1;
            used.files.insert(rust.clone());
        }
        self.findings.extend(first.findings);
        self.extensions.extend(first.extensions);
        summary.sources.push(first.source);
        let text = first.text;
        let Some(names) = first.words else {
            return Edited {
                text,
                lines: None,
                lexes: false,
            };
        };
        summary.tests += names.tests;
        // What a script needs is known, and each of it told.
        for (value, line) in names.paths.iter().filter(|_| !plan.is_script()) {
            self.named(plan, package, rust, *line, value);
        }
        let mut edits = Edits::default();
        let below = rust.parent().unwrap_or(Path::new(""));
        let reads = names.includes.iter().any(|include| {
            let dir = if include.below_package {
                &package.dir
            } else {
                below
            };
            let value = include.literal.as_ref().map(|(value, _)| dir.join(value));
            (value.and_then(|path| paths::normalize(&path)))
                .is_some_and(|path| self.converted.contains_key(&path))
        });
        for include in names.includes {
            let what = format!("`{}!`", include.name);
            if include.name == "include" {
                let hint = (include.literal)
                    .and_then(|(value, _)| self.outside(rust, &value))
                    .unwrap_or_default();
                self.finding(
                    rust,
                    include.line,
                    format!("{what} pastes code, which shiba cannot{hint}"),
                );
                continue;
            }
            let Some((value, range)) = include.literal else {
                self.finding(
                    rust,
                    include.line,
                    format!(
                        "{what} does not name its file with one literal; the file was not copied"
                    ),
                );
                continue;
            };
            if let Some(name) = value.strip_prefix(builds::WRITTEN) {
                if let Some(path) = self.written(plan, package, &out, name, (rust, include.line)) {
                    edits.replace(range, format!("{path:?}"));
                }
                continue;
            }
            let value = if include.below_package {
                let dir = rust.parent().unwrap_or(Path::new(""));
                paths::relative(dir, &package.dir.join(value))
            } else {
                value
            };
            let Some(target) = self.included(plan, rust, include.line, &what, &value) else {
                continue;
            };
            let from = out.parent().unwrap_or(Path::new(""));
            let path = paths::relative(from, &target);
            if path != value || include.below_package {
                edits.replace(range, format!("{path:?}"));
            }
        }
        if let Some(test) = &placed.test {
            let lib = package.lib.as_ref().map(|lib| lib.name.as_str());
            for (name, line) in names.whole {
                if Some(name.as_str()) == lib {
                    self.finding(
                        rust,
                        line,
                        format!("`{name}` is this package now: drop the line and write its paths from `crate`"),
                    );
                }
            }
            for (name, range) in names.heads {
                // The test was a crate of its own, using the library by name.
                if Some(name.as_str()) == lib {
                    edits.replace(range, "crate");
                } else if name == "crate" {
                    edits.replace(range, format!("crate::{test}"));
                }
            }
        }
        // Last, as it leaves what another edit changes.
        self.sources(
            plan,
            package,
            (rust, placed),
            &text,
            reads,
            (&mut edits, summary),
        );
        let mut lines = edits.lines(&text);
        let text = edits.apply(&text).unwrap_or_else(|| {
            let why = "importer bug: two edits overlap, so names of files and crates are left";
            self.finding(rust, 0, why.to_string());
            lines = None;
            text
        });
        Edited {
            text,
            lines,
            lexes: true,
        }
    }

    /// The name in `out` of a file that the build script wrote, which goes to `generated`.
    fn written(
        &mut self,
        plan: &Plan,
        package: &CargoPackage,
        out: &Path,
        name: &str,
        (rust, line): (&Path, usize),
    ) -> Option<String> {
        let key = (package.dir.clone(), name.to_string());
        let bytes = self.made.get(&key)?.clone();
        let place = paths::normalize(&plan.dir.join("generated").join(name))?;
        if self.out.get(&place).is_none_or(|there| *there != bytes) {
            if !self.taken.insert(lower(&place)) {
                return None;
            }
            self.add(place.clone(), bytes);
            let script = package.script.as_deref().unwrap_or(Path::new("build.rs"));
            let text = format!(
                "`{}` made `{}` on this computer during the import: {}",
                shown(&paths::slashed(script)),
                shown(&paths::slashed(&place)),
                builds::MAY_HOLD
            );
            self.findings
                .push(Finding::new(Kind::Check, rust, line, text));
        }
        Some(paths::relative(
            out.parent().unwrap_or(Path::new("")),
            &place,
        ))
    }

    /// What to name for a file outside the project that `rust` includes.
    fn outside(&self, rust: &Path, value: &str) -> Option<String> {
        let file = rust.parent()?.join(value);
        let real = shiba_pkg::physical(&self.source.join(&file)).ok()?;
        let known = paths::known(&file).is_some_and(|file| paths::inside(self.source, &file));
        (!known).then(|| {
            format!(
                "; it is outside the project: {}",
                paths::advice(real.parent().unwrap_or(&real), |dir| {
                    format!("`--with {dir}` lets it be read")
                })
            )
        })
    }

    /// Where the file `value` names from `rust` is in the output, copied there
    /// unless it is a converted module.
    fn included(
        &mut self,
        plan: &Plan,
        rust: &Path,
        line: usize,
        what: &str,
        value: &str,
    ) -> Option<PathBuf> {
        let file =
            paths::known(&rust.parent().unwrap_or(Path::new("")).join(value)).filter(|file| {
                // A missing file is not an escape.
                !self.source.join(file).exists() || paths::inside(self.source, file)
            });
        let Some(file) = file else {
            self.finding(
                rust,
                line,
                format!(
                    "{what} reads `{}`, outside the project; not copied",
                    shown(value)
                ),
            );
            return None;
        };
        if let Some(places) = self.converted.get(&file) {
            let own = places.iter().find(|(dir, _)| *dir == plan.dir);
            let place = own.or(places.first()).map(|(_, out)| out.clone());
            self.findings.push(Finding::new(
                Kind::Check,
                rust,
                line,
                format!(
                    "{what} reads `{}`, now shiba source: what searches its text may change",
                    shown(value)
                ),
            ));
            return place;
        }
        if let Some(place) = self.assets.get(&file) {
            return Some(place.clone());
        }
        let Ok(contents) = shiba_pkg::files::read(self.source.join(&file)) else {
            self.finding(
                rust,
                line,
                format!("{what} reads `{}`, which is missing", shown(value)),
            );
            return None;
        };
        let mut place = self
            .moved
            .iter()
            .find_map(|(from, to)| file.strip_prefix(from).ok().map(|rest| to.join(rest)))
            .unwrap_or_else(|| paths::placed(&file));
        let wanted = place.clone();
        while !self.taken.insert(lower(&place)) {
            let name = place.file_name().unwrap_or_default().to_string_lossy();
            let name = format!("imported-{name}");
            place.set_file_name(name);
        }
        if place != wanted {
            self.findings.push(Finding::new(
                Kind::Check,
                rust,
                line,
                format!(
                    "{what} reads `{}`, now `{}`: the import writes that name itself",
                    shown(value),
                    shown(&paths::slashed(&place))
                ),
            ));
        }
        self.assets.insert(file, place.clone());
        self.copy(place.clone(), contents);
        Some(place)
    }

    /// Copy what the string `value` names below or beside the package's directory, where
    /// its tests run, or else in the project's: a file, or a directory without its Rust files.
    fn named(
        &mut self,
        plan: &Plan,
        package: &CargoPackage,
        rust: &Path,
        line: usize,
        value: &str,
    ) {
        // `concat!(env!("CARGO_MANIFEST_DIR"), "/tests/a.json")`
        let below = Path::new(value.trim_start_matches('/'));
        let hidden = |path: &Path| {
            path.components().any(|part| {
                matches!(part, Component::Normal(name) if name.to_string_lossy().starts_with('.'))
            })
        };
        let root = paths::root(&package.dir);
        let top = paths::real_root(self.source, &package.dir);
        let find = |dir: &Path| {
            paths::known(&dir.join(below)).filter(|path| {
                // Where a link on the way leads.
                let real = shiba_pkg::physical(&self.source.join(path)).ok();
                let real = (real.as_deref()).and_then(|real| real.strip_prefix(&top).ok());
                !package.dir.starts_with(path)
                    && paths::root(path) == root
                    && !path.strip_prefix(&root).is_ok_and(hidden)
                    && real.is_some_and(|real| !hidden(real))
            })
        };
        let Some(path) = find(&package.dir).or_else(|| find(&root)) else {
            return;
        };
        if !self.named.insert((plan.dir.clone(), path.clone())) {
            return;
        }
        // The program is started in the new package's directory.
        let place = |file: &Path| {
            let from = paths::relative(&package.dir, file);
            paths::normalize(&plan.dir.join(from))
        };
        let whole = self.source.join(&path);
        let (files, _, all) = assets(&whole, MOST_BYTES, MOST_FILES);
        if !all {
            if let Some(place) = place(&path) {
                self.large.push(Large {
                    src: place.starts_with(plan.dir.join("src")),
                    path,
                    place,
                    rust: rust.to_path_buf(),
                    line,
                    value: value.to_string(),
                });
            }
            return;
        }
        for file in files {
            let Ok(file) = file.strip_prefix(self.source).map(Path::to_path_buf) else {
                continue;
            };
            let Some(place) = place(&file).filter(|place| !hidden(place)) else {
                continue;
            };
            // An `include_str!` may have put it there.
            if !self.taken.insert(lower(&place)) {
                self.no_script(rust, line, &file, &place);
                continue;
            }
            if let Ok(contents) = shiba_pkg::files::read(self.source.join(&file)) {
                if is_key(&file) {
                    let text = format!(
                        "`{}` may hold a private key: it was copied because `{}` names it",
                        shown(&paths::slashed(&file)),
                        shown(value)
                    );
                    let found = Finding::new(Kind::Check, rust, line, text);
                    self.findings.push(found);
                }
                self.assets.entry(file).or_insert_with(|| place.clone());
                self.copy(place, contents);
            }
        }
    }

    fn finding(&mut self, file: &Path, line: usize, text: String) {
        self.findings
            .push(Finding::new(Kind::NotConverted, file, line, text));
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{awaited, below_any_case, package_name};

    #[test]
    fn names_that_differ_in_case_are_one_place() {
        let is = |path: &str, dir: &str| below_any_case(Path::new(path), Path::new(dir));
        assert!(
            is("ASSETS/BIG/deep", "assets/big/deep") && is("assets/big/deep", "ASSETS/BIG/deep")
        );
        assert!(is("assets/Big/deep/a.txt", "Assets/big") && is("a\u{17f}sets/x", "assets"));
        assert!(!is("assets/bigger", "assets/big") && !is("assets", "ASSETS/big"));
    }

    #[test]
    fn calls_that_are_awaited() {
        let text = "f(a(1), b()).await?.len() + x.g::<Vec<u8>>(c)\n    .await + d.await";
        assert_eq!(awaited(text), ["f", "g"]);
        let text = "// f(1).await\n/* f(2).await */ f(\"f(3).await\", ')').awaited()";
        assert!(awaited(text).is_empty());
        assert_eq!(awaited("f(\"(\") // )\n.await"), ["f"]);
    }

    #[test]
    fn package_names_are_ones_the_manifest_accepts() {
        assert_eq!(package_name("My-App.x"), "my_app_x");
        assert_eq!(package_name("7zip"), "p7zip");
        assert_eq!(package_name("time"), "time_");
    }
}
