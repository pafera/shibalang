//! `shibac test`/`shibac bench`: collect `#[test]` or `#[bench]` functions,
//! generate an entry point, and run each in its own process.
//!
//! The generated entry point runs only the test whose index is its argument and
//! prints a mark after it passes; the driver runs each test in its own process,
//! so a panic, which ends the process, fails that test alone.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value};
use shiba_ast::{File, Item, ItemKind, TypeKind, Vis};
use shiba_diag::ErrorSink;
use shiba_driver::reaching::{Reach, Reaching, Wanted};
use shiba_driver::{Emit, PackageFile, PackageSource};
use shiba_hir::TEST_MAIN;
use shiba_lexer::tokenize;
use shiba_parser::parse_file;
use shiba_resolve::ModulePath;
use shiba_span::{SourceMap, Span};

use crate::bench_costs::{self, Cost};
use crate::commands::death;
use crate::context::{abort_status, ChildEnv, Context};
use crate::report::{Report, Status};

/// One `#[test]` function.
#[derive(Clone)]
struct Test {
    /// The path SPEC §13 names it by: `pkg::math::adds`.
    name: String,
    /// The call, written from the root module: `math::adds`.
    call: String,
    ignored: bool,
    /// `#[ignore = "why"]`'s reason.
    reason: Option<String>,
    /// `#[should_panic]` or a ```` ```shiba,should_panic ```` doc test: the run must abort.
    should_panic: bool,
    /// `#[should_panic(expected = "…")]`: text the panic message must contain.
    expected: Option<String>,
    /// Whether it returns a value, which may be an `Err`.
    returns: bool,
    /// The test binary of its program, and its index there.
    binary: PathBuf,
    index: usize,
    /// Whether it may start a program.
    starts: bool,
    /// Whether it reaches the function of `--reaches`, and whether its code starts a program.
    reach: Reach,
    spawns: bool,
}

/// The file the generated entry point is appended to.
#[derive(Clone)]
struct Root {
    path: PathBuf,
    text: String,
}

/// What a `shibac test` or `shibac bench` run collects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Test,
    Bench,
}

/// The record `shibac test` keeps under `<out>/.tests/`: per test, the key
/// of what it reached when it last ran and whether it passed.
const STATE: &str = "selection.json";
const STATE_FORMAT: u64 = 1;

/// What the last runs left: test name to (reach key, passed).
fn load_state(dir: &Path) -> BTreeMap<String, (String, bool)> {
    let read = || -> Option<BTreeMap<String, (String, bool)>> {
        let value: Value = serde_json::from_slice(&fs::read(dir.join(STATE)).ok()?).ok()?;
        if value.get("format")?.as_u64()? != STATE_FORMAT {
            return None;
        }
        serde_json::from_value(value.get("tests")?.clone()).ok()
    };
    read().unwrap_or_default()
}

fn store_state(dir: &Path, tests: &BTreeMap<String, (String, bool)>) {
    let value = serde_json::json!({ "format": STATE_FORMAT, "tests": tests });
    let temp = dir.join(format!("{STATE}.{}.tmp", std::process::id()));
    // A record that cannot be written only makes the next run select more.
    if fs::write(&temp, value.to_string()).is_ok() {
        let _ = fs::rename(&temp, dir.join(STATE));
    }
}

/// `shibac test`, or `shibac bench` when `mode` is [`Mode::Bench`]. With
/// `changed`, a test that passed last time and reaches the same code as
/// then is not run (SPEC §13).
/// How `shibac test` selects tests and what it prints.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options<'a> {
    /// Run only the tests that reach this function.
    pub reaches: Option<&'a str>,
    /// The filter names a whole test, not part of one.
    pub exact: bool,
    /// Print every test's stdout, not only a failing one's.
    pub show_output: bool,
    /// What `#[ignore]` means for this run.
    pub ignored: Ignored,
}

/// `--ignored` and `--include-ignored`, as libtest has them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Ignored {
    /// An ignored test is reported, not run.
    #[default]
    Skip,
    /// Only the ignored tests run.
    Only,
    /// Every test runs.
    Include,
}

impl Ignored {
    pub fn of(only: bool, include: bool) -> Ignored {
        match (only, include) {
            (true, _) => Ignored::Only,
            (_, true) => Ignored::Include,
            _ => Ignored::Skip,
        }
    }
}

pub fn run(
    ctx: &Context,
    filter: &[String],
    mode: Mode,
    changed: bool,
    options: Options<'_>,
) -> Report {
    run_measured(ctx, filter, mode, changed, options, &mut Benches::default())
}

/// `shibac bench`: run the benchmarks, then compare and save what they cost.
pub fn bench(ctx: &Context, filter: &[String], options: &bench_costs::Options) -> Report {
    if !options.limit.is_finite() || options.limit < 0.0 {
        return Report::usage("`--limit` is a percentage, 0 or more");
    }
    let mut old = None;
    if let Some(name) = &options.compare {
        match bench_costs::load(ctx, name, options.across_compilers) {
            Ok(baseline) => old = Some(baseline),
            Err(why) => return Report::usage(why),
        }
    }
    // A run of some of the benchmarks leaves the others of the baseline.
    let into = !filter.is_empty();
    let mut extended = None;
    if let Some(name) = &options.save {
        let found = if into {
            bench_costs::load_to_extend(ctx, name)
        } else {
            bench_costs::check_name(ctx, name).map(|()| None)
        };
        match found {
            Ok(found) => extended = found,
            Err(why) => return Report::usage(why),
        }
    }
    let mut seed = None;
    if options.save.is_some() || options.compare.is_some() {
        match bench_costs::seed(ctx, old.as_ref(), extended.as_ref()) {
            Ok(found) => seed = Some(found),
            Err(why) => return Report::usage(why),
        }
    }
    let mut benches = Benches {
        old: old.as_ref().map(|old| (old, options.limit)),
        saves: options.save.is_some(),
        seed: seed.clone(),
        costs: Vec::new(),
    };
    let mut report = run_measured(
        ctx,
        filter,
        Mode::Bench,
        false,
        Options::default(),
        &mut benches,
    );
    let costs = benches.costs;
    if report.status != Status::Ok || (options.save.is_some() && costs.is_empty()) {
        if let Some(name) = &options.save {
            let why = format!("nothing saved as `{name}`");
            if ctx.globals.json {
                report.data["saved"] = Value::Null;
            } else {
                (report.text.get_or_insert_with(String::new)).push_str(&format!("{why}\n"));
            }
            if report.status == Status::Ok {
                report.data["message"] = Value::from(why);
                report.status = Status::Errors;
            }
        }
        return report;
    }
    let mut said = String::new();
    if let Some(old) = old {
        let selects = |name: &str| {
            filter.is_empty() || filter.iter().any(|filter| name.contains(filter.as_str()))
        };
        let compared = old.compare(ctx, &costs, options.limit, selects);
        said.push_str(&compared.text);
        if ctx.globals.json {
            report.data["comparison"] = Value::from(compared.data);
            report.data["not_compared"] = Value::from(compared.missing.clone());
            report.data["notes"] = Value::from(compared.notes);
        }
        if compared.over != 0 || !compared.missing.is_empty() {
            report.status = Status::Errors;
        }
    }
    if let Some(name) = &options.save {
        // A slower run in place of the baseline it is compared with would pass next time. On
        // some systems a file has one name in capitals and not.
        let is_compared =
            (options.compare.as_ref()).is_some_and(|old| old.eq_ignore_ascii_case(name));
        let mut saved = None;
        if is_compared && report.status != Status::Ok {
            said.push_str(&format!(
                "not saved as `{name}`, which it is compared with\n"
            ));
        } else {
            match bench_costs::save(ctx, name, &costs, into, &seed.unwrap_or_default()) {
                Ok(path) => {
                    said.push_str(&format!("saved as `{name}` ({})\n", path.display()));
                    saved = Some(path.display().to_string());
                }
                Err(why) => {
                    said.push_str(&format!("{why}\n"));
                    report.data["message"] = Value::from(why);
                    report.status = Status::Errors;
                }
            }
        }
        if ctx.globals.json {
            report.data["saved"] = Value::from(saved);
        }
    }
    if !ctx.globals.json {
        report.text.get_or_insert_with(String::new).push_str(&said);
    }
    report
}

/// What `shibac bench` gives a run, and takes from it.
#[derive(Default)]
struct Benches<'a> {
    /// What the run is compared with, and how many percent more are an error.
    old: Option<(&'a bench_costs::Baseline, f64)>,
    /// The numbers are kept for later runs.
    saves: bool,
    /// What maps hash with, when it is not left to each process.
    seed: Option<String>,
    costs: Vec<(String, Cost)>,
}

fn run_measured(
    ctx: &Context,
    filter: &[String],
    mode: Mode,
    changed: bool,
    options: Options<'_>,
    benches: &mut Benches,
) -> Report {
    if let Err(report) = crate::resources::check_windows(ctx) {
        return report;
    }
    // The runner execs a native binary and reads its signals.
    if ctx.target.architecture == target_lexicon::Architecture::Wasm32 {
        return Report::usage("`shibac test` does not run wasm32 modules; drop `--target`");
    }
    if let Err(report) = ctx.sync_lock() {
        return report;
    }
    let package = ctx.root_package().manifest.package.name.clone();
    // Every program the package has: its own, then each `[[bin]]`.
    let targets = if package == "std" {
        vec![None]
    } else {
        match crate::commands::programs(ctx, None) {
            Ok(targets) => targets,
            Err(report) => return report,
        }
    };
    let mut tests = Vec::new();
    let mut keys = Vec::new();
    let build_started = std::time::Instant::now();
    let mut link_time = std::time::Duration::ZERO;
    let building = crate::target_lock::hold(&ctx.out_dir);
    // What each program has of the function of `--reaches`, and which of `tests` are its.
    let mut found: Vec<(Reaching, std::ops::Range<usize>)> = Vec::new();
    // The programs that were not built, so not searched for it.
    let mut unsearched: Vec<String> = Vec::new();
    let mut pending: Vec<(bool, bool, Option<shiba_pkg::BinTarget>)> = (targets.into_iter())
        .enumerate()
        .map(|(at, target)| (at == 0, false, target))
        .collect();
    while !pending.is_empty() {
        let mut unbuilt = Vec::new();
        for (first, always, target) in pending {
            let bin = target.as_ref().map(|bin| bin.name.clone());
            ctx.bin.borrow_mut().clone_from(&target);
            let built = build(ctx, filter, mode, (first, always), bin.as_deref(), options);
            *ctx.bin.borrow_mut() = None;
            match built {
                Ok(Some(built)) => {
                    link_time += built.link;
                    let reach = &built.keys;
                    let count = built.tests.len();
                    keys.extend((0..count).map(|index| reach.get(index).cloned().flatten()));
                    found.extend((built.reaching).map(|it| (it, tests.len()..tests.len() + count)));
                    tests.extend(built.tests);
                }
                Ok(None) => unbuilt.push((first, true, target)),
                Err(report) => return report,
            }
        }
        // A program without a selected test may still have the function.
        let missing = options.reaches.is_some()
            && (!tests.is_empty() || filter.is_empty())
            && found.iter().all(|(it, _)| it.functions.is_empty());
        pending = if missing {
            unbuilt
        } else {
            let label = |bin: Option<shiba_pkg::BinTarget>| bin.map(|bin| bin.name);
            unsearched
                .extend((unbuilt.into_iter()).map(|it| label(it.2).unwrap_or(package.clone())));
            Vec::new()
        };
    }
    shiba_driver::mark("test programs");
    let phases = Phases {
        build: build_started.elapsed(),
        link: link_time,
    };
    if tests.is_empty() && !filter.is_empty() {
        let noun = if filter.len() == 1 {
            "filter"
        } else {
            "filters"
        };
        let names = filter.join("`, `");
        return Report::usage(format!("no test matches the {noun} `{names}`"));
    }
    let reached = match options.reaches {
        Some(name) => match one_function(name, &found) {
            Ok((function, others, whole)) => {
                if whole {
                    unsearched.clear();
                }
                // The function is not in these programs.
                for test in others.into_iter().flatten() {
                    tests[test].reach = Reach::No;
                }
                Some(function)
            }
            Err(report) => return report,
        },
        None => None,
    };
    let out_dir = ctx.out_dir.join(shiba_pkg::out::TESTS);
    let mut programs = crate::target_lock::Programs::new(&out_dir);
    if let Some(programs) = &mut programs {
        let mut kept: Vec<(PathBuf, PathBuf)> = Vec::new();
        for test in &mut tests {
            let known = kept.iter().find(|(built, _)| *built == test.binary);
            let name = known.map(|(_, name)| name.clone()).unwrap_or_else(|| {
                let name = programs.keep(&test.binary);
                kept.push((test.binary.clone(), name.clone()));
                name
            });
            test.binary = name;
        }
    }
    // The tests may build this package themselves.
    drop(building);
    if mode == Mode::Bench {
        let started = std::time::Instant::now();
        let mut report = run_binary(ctx, &tests, mode, &[], options, benches).0;
        phases.note(&mut report, started.elapsed());
        return report;
    }
    // No key (no instance graph, or a test the graph does not name) is a
    // test that runs.
    let key_of = |index: usize| keys.get(index).cloned().flatten();
    let mut state = load_state(&out_dir);
    shiba_driver::mark("test state read");
    let before = state.clone();
    let skip: Vec<Skip> = tests
        .iter()
        .enumerate()
        .map(|(index, test)| {
            let unchanged = || {
                changed
                    && !test.ignored
                    && key_of(index).is_some_and(|key| state.get(&test.name) == Some(&(key, true)))
            };
            if reached.is_some() && test.reach == Reach::No {
                Skip::Unreached
            } else if unchanged() {
                Skip::Unchanged
            } else {
                Skip::No
            }
        })
        .collect();
    shiba_driver::mark("test state");
    let started = std::time::Instant::now();
    let (mut report, passed) = run_binary(ctx, &tests, mode, &skip, options, benches);
    if let Some(function) = &reached {
        let all = filter.is_empty() && options.ignored != Ignored::Only;
        note_reaches(&mut report, (function, &unsearched), &tests, &skip, all);
    }
    phases.note(&mut report, started.elapsed());
    shiba_driver::mark("test run");
    for (index, test) in tests.iter().enumerate() {
        if let Some(passed) = passed[index] {
            state.insert(
                test.name.clone(),
                (key_of(index).unwrap_or_default(), passed),
            );
        }
    }
    if filter.is_empty() {
        // Every test was listed, so a name not among them is gone.
        let live: std::collections::BTreeSet<&str> =
            tests.iter().map(|test| test.name.as_str()).collect();
        state.retain(|name, _| live.contains(name.as_str()));
    }
    // Nothing to write when no test ran or left.
    if state != before {
        store_state(&out_dir, &state);
    }
    report
}

/// Why a test that the filters select does not run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Skip {
    No,
    /// It does not reach the function of `--reaches`.
    Unreached,
    /// `--changed` found nothing new in what it reaches.
    Unchanged,
}

/// The one function `name` means in the programs `found` is of, the tests of those that do not
/// have it, and whether `name` is its whole path.
#[allow(clippy::result_large_err)]
fn one_function(
    name: &str,
    found: &[(Reaching, std::ops::Range<usize>)],
) -> Result<(String, Vec<std::ops::Range<usize>>, bool), Report> {
    let name = crate::commands::printable(name);
    let having = || (found.iter()).filter(|(it, _)| !it.functions.is_empty());
    let best = having().map(|(it, _)| it.rank).min();
    let functions: std::collections::BTreeSet<&String> = having()
        .filter(|(it, _)| Some(it.rank) == best)
        .flat_map(|(it, _)| &it.functions)
        .collect();
    let list = |paths: &mut dyn Iterator<Item = &String>| -> String {
        paths.map(|path| format!("\n  {path}")).collect()
    };
    let mut functions = functions.into_iter();
    let (function, more) = (functions.next().cloned(), functions.len());
    if let (Some(function), 1..) = (&function, more) {
        let all = list(&mut std::iter::once(function).chain(functions));
        return Err(Report::usage(format!(
            "`{name}` names {} functions; write the full path of one:{all}",
            more + 1
        )));
    }
    if let Some(function) = function {
        let others = (found.iter())
            .filter(|(it, _)| Some(it.rank) != best || !it.functions.contains(&function))
            .map(|(_, tests)| tests.clone())
            .collect();
        return Ok((function, others, best == Some(0)));
    }
    let methods: std::collections::BTreeSet<&String> =
        found.iter().flat_map(|(it, _)| &it.implemented).collect();
    if !methods.is_empty() {
        return Err(Report::usage(format!(
            "`{name}` is a trait method without a body; name an implementation:{}",
            list(&mut methods.into_iter())
        )));
    }
    let near: std::collections::BTreeSet<&(usize, String)> =
        found.iter().flat_map(|(it, _)| &it.near).collect();
    let mut text = format!(
        "no function `{name}` in the package, its dependencies or the modules of `std` that it uses"
    );
    if !near.is_empty() {
        text.push_str("; similar names:");
        text.push_str(&list(&mut near.into_iter().take(5).map(|(_, path)| path)));
    }
    Err(Report::usage(text))
}

/// Say which function the run is about, and what is not known of its tests.
fn note_reaches(
    report: &mut Report,
    (function, unsearched): (&str, &[String]),
    tests: &[Test],
    skip: &[Skip],
    all: bool,
) {
    let names = |keep: &dyn Fn(&Test, Skip) -> bool| -> Vec<&str> {
        (tests.iter().zip(skip))
            .filter(|(test, skip)| keep(test, **skip))
            .map(|(test, _)| test.name.as_str())
            .collect()
    };
    let reaching = names(&|test, _| test.reach == Reach::Yes).len();
    let unknown =
        names(&|test, skip| test.reach == Reach::Unknown && !test.ignored && skip == Skip::No);
    // A program they start may call the function.
    let spawning = names(&|test, skip| test.spawns && !test.ignored && skip == Skip::Unreached);
    if let Value::Object(data) = &mut report.data {
        data.insert(
            "reaches".into(),
            serde_json::json!({
                "function": function,
                "programs_not_searched": unsearched,
                "tests": reaching,
                "unknown": unknown,
                "skipped_starting_programs": spawning,
            }),
        );
    } else if let Some(text) = &mut report.text {
        let list = |names: &[&str]| {
            let mut text = names[..names.len().min(SLOW_SHOWN)].join(", ");
            if names.len() > SLOW_SHOWN {
                text.push_str(&format!(" and {} more", names.len() - SLOW_SHOWN));
            }
            text
        };
        let which = if all { "" } else { "selected " };
        let mut head = match reaching {
            0 if unknown.is_empty() => format!("no {which}test reaches `{function}`\n"),
            0 => format!("no {which}test is known to reach `{function}`\n"),
            _ => format!(
                "{reaching} of {} {which}tests reach `{function}`\n",
                tests.len()
            ),
        };
        if !unsearched.is_empty() {
            head.push_str(&format!(
                "programs without a selected test, not searched for the name: {}\n",
                unsearched.join(", ")
            ));
        }
        if !unknown.is_empty() {
            head.push_str(&format!(
                "run too, as what they reach is not known: {}\n",
                list(&unknown)
            ));
        }
        if !spawning.is_empty() {
            head.push_str(&format!(
                "skipped, but the programs they start may call it: {}\n",
                list(&spawning)
            ));
        }
        text.insert_str(0, &head);
    }
}

/// What one program gives a run.
struct Built {
    tests: Vec<Test>,
    /// The reach key of each.
    keys: Vec<Option<String>>,
    /// The link's wall time.
    link: std::time::Duration,
    reaching: Option<Reaching>,
}

/// Where a run's build time went, for the closing phase line.
struct Phases {
    build: std::time::Duration,
    link: std::time::Duration,
}

impl Phases {
    /// `built in X s (link Y s), ran in Z s` after the summary, and
    /// `data.phases` (seconds) under `--json`, so a link stall is visible.
    fn note(&self, report: &mut Report, ran: std::time::Duration) {
        let (build, link, ran) = (
            self.build.as_secs_f64(),
            self.link.as_secs_f64(),
            ran.as_secs_f64(),
        );
        if let Value::Object(data) = &mut report.data {
            data.insert(
                "phases".into(),
                serde_json::json!({ "build_s": build, "link_s": link, "run_s": ran }),
            );
        } else if let Some(text) = &mut report.text {
            text.push_str(&format!(
                "built in {build:.2} s (link {link:.2} s), ran in {ran:.2} s\n"
            ));
        }
    }
}

/// What discovery found, for `build` to filter, generate an entry point from
/// and compile.
#[derive(Clone)]
struct Found {
    tests: Vec<Test>,
    /// The doc-test functions each file gains, by path.
    added: Vec<(PathBuf, String)>,
    root: Option<Root>,
}

/// The key [`Found`] is kept under: the mode, the program, its place among
/// them, the dependencies mounted, and each own file's path and content hash.
fn discovery_key(
    mode: Mode,
    label: &str,
    first: bool,
    deps: &[String],
    own: &[(&PackageFile, [u8; 32])],
) -> String {
    let mut key = format!("{}|{label}|{first}|{}", mode as u8, deps.join(","));
    for (file, hash) in own {
        key.push('|');
        key.push_str(&file.path.display().to_string());
        key.push('=');
        key.push_str(&shiba_span::hex(hash));
    }
    key
}

/// A file's text as discovery read it: its content hash and the text.
type SourceText = std::result::Result<([u8; 32], Arc<str>), String>;

/// The tests of `own`, read and parsed afresh, or what the last served run
/// found when it read the same files.
///
/// The files are read and parsed on every core; the tests are named in
/// file order.
#[allow(clippy::result_large_err)]
fn discover(
    ctx: &Context,
    own: &[&PackageFile],
    deps: &[String],
    mode: Mode,
    label: &str,
    first: bool,
    self_named: bool,
) -> Result<Found, Report> {
    // A resident that already read a file gives its text and hash, so a served
    // run with no edit reads nothing; without one the files are read on every
    // core.
    let resident = ctx.resident.borrow();
    let texts: Vec<SourceText> = match resident.as_ref() {
        Some(resident) => (own.iter())
            .map(|file| {
                resident
                    .fresh(&file.path)
                    .ok_or_else(|| format!("{}: unreadable", file.path.display()))
            })
            .collect(),
        None => shiba_driver::map_parallel(own, |file| {
            let text = fs::read_to_string(&file.path)
                .map_err(|why| format!("{}: {why}", file.path.display()))?;
            // The incremental hash, so this path and the resident one
            // (`Resident::fresh`) build the same discovery key. With SHA-256
            // here, the key depended on whether a resident happened to be
            // running — two different keys for the same sources.
            let hash = shiba_driver::content_key(text.as_bytes()).0;
            Ok((hash, text.into()))
        }),
    };
    let mut keyed: Vec<(&PackageFile, [u8; 32])> = Vec::with_capacity(own.len());
    for (file, text) in own.iter().zip(&texts) {
        match text {
            Ok((hash, _)) => keyed.push((file, *hash)),
            Err(why) => return Err(crate::tools::unreadable(&file.path, why.clone())),
        }
    }
    let key = discovery_key(mode, label, first, deps, &keyed);
    if let Some(resident) = resident.as_ref() {
        resident.set_discovery_reused(false);
    }
    if let Some(found) = resident
        .as_ref()
        .and_then(|resident| resident.take_found::<Found>(&key))
    {
        // Handed back, so the run after this one reuses it too.
        if let Some(resident) = resident.as_ref() {
            resident.keep_found(key, found.clone());
        }
        return Ok(found);
    }
    drop(resident);
    let mut sources = SourceMap::new();
    let mut sink = ErrorSink::new();
    let mut ids = Vec::with_capacity(own.len());
    for (file, text) in own.iter().zip(texts) {
        match text {
            Ok((_, text)) => ids.push(sources.add_file(&file.path, text)),
            Err(why) => return Err(Report::internal(why)),
        }
    }
    let mut found = Found {
        tests: Vec::new(),
        added: Vec::new(),
        root: None,
    };
    let attribute = match mode {
        Mode::Test => "test",
        Mode::Bench => "bench",
    };
    let config = ctx.test_config();
    let parses = shiba_driver::map_parallel(&ids, |&id| {
        let mut sink = ErrorSink::new();
        let tokens = tokenize(id, sources.text(id), &mut sink);
        let mut parsed = parse_file(id, sources.text(id), &tokens, &mut sink);
        // Items `#[cfg]`d out are not tests.
        shiba_resolve::cfg::filter(&mut parsed, &config, &mut ErrorSink::new());
        (parsed, sink.take())
    });
    for ((file, &id), (parsed, diagnostics)) in own.iter().zip(&ids).zip(parses) {
        sink.extend(diagnostics);
        let mut marked = Vec::new();
        marked_fns(&parsed.items, attribute, "", &mut marked);
        for (item, inner) in marked {
            let call = call_path(&file.module, &inner);
            // `std` is in its own paths; another package's module may have its name.
            let name = if self_named {
                call.clone()
            } else {
                format!("{label}::{call}")
            };
            found.tests.push(Test {
                name,
                call,
                ignored: has_attr(item, "ignore"),
                reason: ignore_reason(item),
                should_panic: has_attr(item, "should_panic"),
                expected: panic_expected(item),
                returns: returns(item),
                binary: PathBuf::new(),
                index: 0,
                starts: false,
                reach: Reach::Yes,
                spawns: false,
            });
        }
        let display = file
            .path
            .strip_prefix(&ctx.root)
            .unwrap_or(file.path.as_path())
            .display()
            .to_string()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let appended = if mode == Mode::Test {
            collect_doc_tests(&parsed, file, &mut found.tests, &sources, &display)
        } else {
            String::new()
        };
        if !self_named && file.module.is_root() && found.root.is_none() {
            let mut text = sources.text(id).to_string();
            if !appended.is_empty() {
                text.push('\n');
                text.push_str(&appended);
            }
            found.root = Some(Root {
                path: file.path.clone(),
                text,
            });
        } else if !appended.is_empty() {
            found.added.push((
                file.path.clone(),
                format!("{}\n{appended}", sources.text(id)),
            ));
        }
    }
    if sink.has_errors() {
        return Err(failed(sink.take(), sources));
    }
    // Only a served run has a resident to keep it in; the next run with the
    // same key reuses it.
    if let Some(resident) = ctx.resident.borrow().as_ref() {
        resident.keep_found(key, found.clone());
    }
    Ok(found)
}

/// Collect the tests of the program `ctx.bin` selects and build its test
/// binary, with what each test reached. `first` is the package's first
/// program, which holds its modules' tests; a later one adds its root's.
/// Nothing is built for a later program, or under a filter, with no test, unless `always`.
#[allow(clippy::result_large_err)]
fn build(
    ctx: &Context,
    filter: &[String],
    mode: Mode,
    (first, always): (bool, bool),
    bin: Option<&str>,
    options: Options<'_>,
) -> Result<Option<Built>, Report> {
    let exact = options.exact;
    let package = ctx.root_package().manifest.package.name.clone();
    // A `[[bin]]`'s tests are named after it.
    let label = bin.unwrap_or(&package).to_string();
    // `std` names itself in its own `use` paths, so it is compiled as a
    // dependency of a root module that holds only the entry point. Every other
    // package is its own root.
    let self_named = package == "std";
    let mut source = PackageSource {
        name: package.clone(),
        files: Vec::new(),
        deps: Vec::new(),
        uses: Vec::new(),
        trees: Vec::new(),
    };
    if self_named {
        if let Err(why) = source.add_dependency(&package, &ctx.root) {
            return Err(Report::internal(format!("{}: {why}", ctx.root.display())));
        }
    } else {
        source = ctx.source()?;
    }
    shiba_driver::mark("test source list");
    let out_dir = match bin {
        Some(bin) => ctx
            .out_dir
            .join(shiba_pkg::out::TESTS)
            .join(shiba_pkg::out::BIN)
            .join(bin),
        None => ctx.out_dir.join(shiba_pkg::out::TESTS),
    };
    // The manifest is parsed while the tests are found.
    if ctx.resident.borrow().is_none() {
        shiba_driver::read_manifest_ahead(&out_dir);
    }
    // A dependency's files sit under its own name; only the root package's own
    // modules hold the tests of this run.
    let mut deps = Vec::new();
    if !self_named {
        deps.push(String::from("std"));
        // `source.trees` holds each dependency's tree name (`Context::source`).
        deps.extend(
            (source.trees.iter())
                .map(|(_, tree)| tree.clone())
                .filter(|tree| tree != "std"),
        );
    }
    let shadowed: Vec<&str> = (deps.iter())
        .filter_map(|dep| dep.strip_prefix("\u{1}dep "))
        .collect();
    // The root package's own files; a later program's modules were the
    // first one's.
    let own: Vec<&PackageFile> = (source.files.iter())
        .filter(|file| {
            !file
                .module
                .0
                .first()
                .is_some_and(|first| deps.iter().any(|dep| dep.as_str() == first.as_str()))
                && (first || file.module.is_root())
        })
        .collect();
    // A served run whose own files, dependencies and program are
    // unchanged reuses what the last one discovered; every other run
    // discovers afresh.
    let Found {
        tests: found,
        added,
        root,
    } = discover(ctx, &own, &deps, mode, &label, first, self_named)?;
    // The binary holds every test and the filter picks among them at run
    // time, so a new filter neither recompiles nor relinks.
    let mut tests = found;
    let selected: Vec<bool> = (tests.iter())
        .map(|test| {
            (filter.is_empty()
                || filter.iter().any(|filter| {
                    if exact {
                        test.name == *filter || test.call == *filter
                    } else {
                        test.name.contains(filter.as_str())
                    }
                }))
                && (options.ignored != Ignored::Only || test.ignored)
        })
        .collect();
    // An ignored test that runs is dispatched like any other.
    if options.ignored != Ignored::Skip {
        for test in &mut tests {
            test.ignored = false;
        }
    }
    shiba_driver::mark("test discovery");
    if !always && !selected.contains(&true) && (!filter.is_empty() || !first) {
        return Ok(None);
    }
    let root = if self_named {
        Root {
            path: PathBuf::new(),
            text: String::new(),
        }
    } else {
        let Some(root) = root else {
            return Err(Report::usage(format!(
                "`{package}` has no root source file to test"
            )));
        };
        root
    };

    if let Err(why) = fs::create_dir_all(&out_dir) {
        return Err(Report::internal(format!("{}: {why}", out_dir.display())));
    }
    // The entry point is compiled under the root file's own path, so
    // diagnostics and panic locations name the user's file.
    let entry = PackageFile {
        module: ModulePath(Vec::new()),
        path: if self_named {
            out_dir.join("__test.shiba")
        } else {
            root.path.clone()
        },
        text: Some(with_entry(root.text, &tests, mode, &shadowed)),
    };
    let mut files = vec![entry];
    for file in source
        .files
        .into_iter()
        .filter(|file| !file.module.is_root())
    {
        let text = added
            .iter()
            .find(|(path, _)| *path == file.path)
            .map(|(_, text)| text.clone());
        files.push(PackageFile { text, ..file });
    }
    source.files = files;

    let mut session = ctx.session_test(Emit::Exe, out_dir.clone());
    shiba_driver::mark("test session");
    if mode == Mode::Test {
        session.want_reach(tests.iter().map(|test| test.call.clone()).collect());
        if let Some(name) = options.reaches {
            let name = match name.strip_prefix("pkg::") {
                Some(rest) => format!("{package}::{rest}"),
                None => name.to_string(),
            };
            session.want_reaching(Wanted {
                name,
                root: label.clone(),
                package: package.clone(),
                std: self_named,
            });
        }
    }
    shiba_diag::progress::history(&out_dir);
    let compiled = session.compile_package(&source);
    shiba_diag::progress::pause();
    if let Err(error) = compiled {
        shiba_diag::progress::failed();
        let mut report = Report::new();
        report.status = abort_status(&error, session.diagnostics());
        if let shiba_driver::Aborted::Internal(why) = &error {
            report.text = Some(format!("{why}\n"));
        }
        report.diagnostics = session.diagnostics().to_vec();
        report.sources = session.sources().clone();
        report.base = Some(ctx.root_package().root.clone());
        crate::report::note_std_errors(&mut report, ctx.std_path.as_deref());
        if let Some(mut resident) = session.take_resident() {
            resident.flush_tail();
            resident.bury(session);
            *ctx.resident.borrow_mut() = Some(resident);
        }
        return Err(report);
    }

    let reach = session.reach().unwrap_or_default();
    let starters = session.starters().unwrap_or_default().to_vec();
    let link_time = session.link_time();
    let reaching = session.take_reaching();
    // A daemon keeps the test build's front end for the next one.
    if let Some(mut resident) = session.take_resident() {
        // Before the build directory is given back: it deletes objects.
        resident.flush_tail();
        resident.bury(session);
        *ctx.resident.borrow_mut() = Some(resident);
    }
    shiba_driver::mark("test build");
    let binary = out_dir.join(&package);
    // For a test the graph does not name.
    let any = std::cell::LazyCell::new(|| starts_programs(&binary, &[]));
    let more = std::cell::LazyCell::new(|| starts_programs(&binary, RUNTIME_STARTS));
    let mut picked = Vec::new();
    let mut keys = Vec::new();
    for (index, (mut test, selected)) in tests.into_iter().zip(selected).enumerate() {
        if selected {
            test.binary.clone_from(&binary);
            test.index = index;
            test.starts = cfg!(target_os = "macos")
                && (starters.get(index).copied().flatten()).unwrap_or_else(|| *any);
            if let Some(it) = &reaching {
                test.reach = it.roots.get(index).copied().unwrap_or(Reach::Unknown);
                // C code may start one too, if the binary has what it takes.
                let foreign = it.foreign.get(index).copied().unwrap_or_default();
                test.spawns =
                    starters.get(index).copied().flatten() == Some(true) || (foreign && *more);
            }
            picked.push(test);
            keys.push(reach.get(index).cloned().flatten());
        }
    }
    Ok(Some(Built {
        tests: picked,
        keys,
        link: link_time,
        reaching,
    }))
}

/// What the runtime imports to start programs, in every test binary. Only the linker of macOS
/// drops the parts that nothing reaches.
const RUNTIME_STARTS: &[&[u8]] = if cfg!(target_os = "macos") {
    &[b"execv"]
} else {
    &[b"execv", b"execve", b"posix_spawnp"]
};

/// Whether `binary` imports what starts a program, other than `except`: the linker drops what nothing reaches.
fn starts_programs(binary: &Path, except: &[&[u8]]) -> bool {
    use object::Object;
    let Ok(bytes) = fs::read(binary) else {
        return true;
    };
    let Ok(file) = object::File::parse(bytes.as_slice()) else {
        return true;
    };
    let Ok(imports) = file.imports() else {
        return true;
    };
    imports.flatten().any(|import| {
        let object::NameOrOrdinal::Name(name) = import.name() else {
            return false;
        };
        let name = name.strip_prefix(b"_").unwrap_or(name);
        !except.contains(&name)
            && (name.starts_with(b"exec")
                || matches!(
                    name,
                    b"posix_spawn" | b"posix_spawnp" | b"system" | b"popen"
                ))
    })
}

/// One test's outcome, what it printed, and its wall time in
/// milliseconds.
type OutcomeSlot = Mutex<Option<((Outcome, String), f64)>>;

/// Starts what a test's process prints once the test is done, before its index. Nothing
/// else prints this.
const DONE: &str = "\u{1}shiba-test-done-";
/// The same in source.
const SOURCE_DONE: &str = "\\u{1}shiba-test-done-";

/// How one test's process ended.
enum Outcome {
    Passed,
    /// A benchmark.
    Measured(Cost),
    Failed(String),
    /// Killed by a signal other than a panic's SIGABRT.
    Crashed(u8, String),
}

/// The process of test `index`, where a daemon's client would run it.
fn command(
    binary: &PathBuf,
    index: usize,
    child: Option<&ChildEnv>,
    mark: Option<&PathBuf>,
) -> Command {
    let mut command = Command::new(binary);
    command.arg(index.to_string());
    if let Some(mark) = mark {
        command.env("SHIBA_PANIC_MARK", mark);
    }
    if let Some(child) = child {
        child.apply(&mut command);
    }
    command
}

/// How one worker runs a test's process: through a fork server per test
/// binary, and spawned when that fails. The server ends its test when `shibac` is gone.
///
/// The server's child runs the binary again with `SHIBA_TEST_FORK=0`, and on macOS for a test
/// that may start a program, unless `SHIBA_TEST_FORK=1`: security software can hold the first
/// program of a process that never ran `exec` for 300 ms, and the tests beside it too.
struct Runner<'a> {
    child: Option<&'a ChildEnv>,
    /// Where a panicking test's runtime leaves its mark (Windows only).
    mark: Option<PathBuf>,
    /// The hard per-test limit.
    limit: Option<std::time::Duration>,
    /// Whether every test runs the binary again, or none does; else it is by test.
    #[cfg(unix)]
    exec: Option<bool>,
    #[cfg(unix)]
    servers: Vec<(PathBuf, Option<crate::fork_server::Server>)>,
}

impl Drop for Runner<'_> {
    fn drop(&mut self) {
        if let Some(mark) = &self.mark {
            let _ = std::fs::remove_file(mark);
        }
    }
}

impl<'a> Runner<'a> {
    fn new(child: Option<&'a ChildEnv>) -> Self {
        static WORKERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let worker = WORKERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Runner {
            child,
            // Windows has no signal to tell a panic's abort from an exit with
            // the same code: the runtime's abort handler creates this file.
            mark: cfg!(windows).then(|| {
                std::env::temp_dir()
                    .join(format!("shiba-panic-mark-{}-{worker}", std::process::id()))
            }),
            limit: crate::watchdog::hard_limit(),
            #[cfg(unix)]
            exec: std::env::var_os("SHIBA_TEST_FORK").and_then(|v| match v.to_str() {
                Some("0") => Some(true),
                Some("1") => Some(false),
                _ => None,
            }),
            #[cfg(unix)]
            servers: Vec::new(),
        }
    }

    /// The test's output, and whether the hard limit killed it.
    fn output(&mut self, test: &Test) -> std::io::Result<(Output, bool)> {
        #[cfg(unix)]
        {
            let (binary, index) = (&test.binary, test.index);
            let new = self.exec.unwrap_or(test.starts);
            let at = if let Some(at) = self.servers.iter().position(|(path, _)| path == binary) {
                at
            } else {
                let server = crate::fork_server::Server::start(binary, self.child);
                self.servers.push((binary.clone(), server));
                self.servers.len() - 1
            };
            if let Some(server) = self.servers[at].1.as_mut() {
                match server.output(index, new, self.limit) {
                    Ok((output, timed_out)) => {
                        if timed_out {
                            // The server died with the test: start a fresh one.
                            self.servers[at].1 =
                                crate::fork_server::Server::start(binary, self.child);
                        }
                        return Ok((output, timed_out));
                    }
                    Err(why) => {
                        let (ready, asked) = (server.ready, server.asked);
                        self.servers[at].1 = None;
                        if ready {
                            self.servers[at].1 =
                                crate::fork_server::Server::start(binary, self.child);
                        }
                        // The first copy of the test may still run.
                        if asked {
                            let why = format!("the server of this test ended: {why}");
                            return Err(std::io::Error::other(why));
                        }
                    }
                }
            }
        }
        self.spawn(test, |_| {})
    }

    /// As `output`, always in a process of its own, which `with` may change.
    fn spawn(
        &self,
        test: &Test,
        with: impl FnOnce(&mut Command),
    ) -> std::io::Result<(Output, bool)> {
        if let Some(mark) = &self.mark {
            let _ = std::fs::remove_file(mark);
        }
        let mut command = command(&test.binary, test.index, self.child, self.mark.as_ref());
        with(&mut command);
        spawn_output(command, self.limit, Ran::Test)
    }
}

/// Groups of the tests `spawn_output` runs, for the signal handler.
#[cfg(unix)]
mod groups {
    use std::process::{Child, Command};
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering::SeqCst};
    use std::sync::Once;

    static SLOTS: [AtomicI32; 256] = [const { AtomicI32::new(0) }; 256];
    static INSTALL: Once = Once::new();
    /// Spawns whose child may run and has no slot yet.
    static SPAWNING: AtomicI32 = AtomicI32::new(0);
    /// The signal to die of.
    static DYING: AtomicI32 = AtomicI32::new(0);
    /// Whether the process ends itself after a first signal.
    static HELD: AtomicBool = AtomicBool::new(false);
    /// When the first signal came, in seconds.
    static FIRST: AtomicI64 = AtomicI64::new(0);
    /// For how long after it another one changes nothing.
    const PATIENCE: i64 = 5;

    extern "C" fn on_signal(sig: libc::c_int) {
        DYING.store(sig, SeqCst);
        // SAFETY: time is async-signal-safe.
        let now = unsafe { libc::time(std::ptr::null_mut()) };
        let first = FIRST
            .compare_exchange(0, now, SeqCst, SeqCst)
            .unwrap_or_else(|at| at);
        if HELD.load(SeqCst) && (first == 0 || now - first < PATIENCE) {
            return;
        }
        // Else the last spawn to end does it.
        if SPAWNING.load(SeqCst) == 0 {
            die(sig);
        }
    }

    pub fn hold() {
        INSTALL.call_once(install);
        HELD.store(true, SeqCst);
    }

    pub fn release() {
        HELD.store(false, SeqCst);
        let sig = DYING.load(SeqCst);
        if sig != 0 {
            die(sig);
        }
    }

    pub fn dying() -> bool {
        DYING.load(SeqCst) != 0
    }

    /// Ends what runs, as a signal does. After [`hold`] the process then ends itself.
    pub fn end() {
        if HELD.load(SeqCst) {
            DYING.store(libc::SIGTERM, SeqCst);
            std::thread::sleep(std::time::Duration::from_secs(PATIENCE as u64));
        }
        kill_tests();
    }

    /// How often a group is killed: on macOS a fork during the kill adds a process that it
    /// misses, and a group with only a zombie left is an error. Linux ends such a fork.
    const KILLS: usize = if cfg!(target_vendor = "apple") {
        1000
    } else {
        1
    };

    /// Ends the group of `child`, which is not waited for yet: until then its number names no
    /// other group.
    pub fn end_group(child: &Child) {
        let pid = child.id() as libc::pid_t;
        // SAFETY: signals the group `spawn` made.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
        while matches!(ended(child), Ok(false)) {
            pause();
        }
        for _ in 0..KILLS {
            // SAFETY: as above.
            if unsafe { libc::kill(-pid, libc::SIGKILL) } != 0 {
                break;
            }
            pause();
        }
    }

    /// Whether `child` ended. It is not waited for. macOS reports a stopped one here too.
    pub fn ended(child: &Child) -> std::io::Result<bool> {
        let how = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        // SAFETY: a zeroed siginfo is valid, and its pid stays 0 while the child runs.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            if libc::waitid(libc::P_PID, child.id() as libc::id_t, &raw mut info, how) != 0 {
                let why = std::io::Error::last_os_error();
                return if why.kind() == std::io::ErrorKind::Interrupted {
                    Ok(false)
                } else {
                    Err(why)
                };
            }
            let ends = [libc::CLD_EXITED, libc::CLD_KILLED, libc::CLD_DUMPED];
            Ok(info.si_pid() != 0 && ends.contains(&info.si_code))
        }
    }

    /// A millisecond, async-signal-safe.
    fn pause() {
        // SAFETY: no descriptors.
        unsafe { libc::poll(std::ptr::null_mut(), 0, 1) };
    }

    /// Async-signal-safe.
    fn kill_tests() {
        for _ in 0..KILLS {
            let mut some = false;
            for slot in &SLOTS {
                let pid = slot.load(SeqCst);
                // SAFETY: kill is async-signal-safe.
                some |= pid > 0 && unsafe { libc::kill(-pid, libc::SIGKILL) } == 0;
            }
            if !some {
                break;
            }
            pause();
        }
    }

    /// Kills every test, then this process. Async-signal-safe.
    fn die(sig: libc::c_int) {
        kill_tests();
        // SAFETY: restoring the default and re-raising are async-signal-safe.
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
    }

    /// Ends a spawn, and the process if a signal came during it.
    fn spawned() {
        let last = SPAWNING.fetch_sub(1, SeqCst) == 1;
        let sig = DYING.load(SeqCst);
        if last && sig != 0 && !HELD.load(SeqCst) {
            die(sig);
        }
    }

    /// A test's slot until the guard drops; INT/TERM/HUP kill it first.
    pub struct Guard(Option<usize>);

    fn install() {
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: a zeroed sigaction is valid; `on_signal` only calls
            // async-signal-safe functions. An inherited SIG_IGN (`nohup`) stays.
            unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(sig, std::ptr::null(), &raw mut old) == 0
                    && old.sa_sigaction == libc::SIG_IGN
                {
                    continue;
                }
                libc::signal(sig, on_signal as *const () as libc::sighandler_t);
            }
        }
    }

    /// Starts `command`, which makes its own group.
    pub fn spawn(command: &mut Command) -> std::io::Result<(Child, Guard)> {
        INSTALL.call_once(install);
        SPAWNING.fetch_add(1, SeqCst);
        if DYING.load(SeqCst) != 0 {
            spawned();
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let child = command.spawn();
        let guard = Guard(child.as_ref().ok().and_then(|child| {
            let pid = child.id() as i32;
            SLOTS
                .iter()
                .position(|slot| slot.compare_exchange(0, pid, SeqCst, SeqCst).is_ok())
        }));
        spawned();
        Ok((child?, guard))
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(at) = self.0 {
                SLOTS[at].store(0, SeqCst);
            }
        }
    }
}

/// How long the output of what a test left running is waited for.
pub const KILL_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// How much is kept of the start and of the end of what a test prints.
const KEEP: usize = 1 << 20;

/// The output of a process: whole, or its start and its end.
#[derive(Default)]
pub struct Kept {
    whole: bool,
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    left_out: usize,
}

impl Kept {
    pub fn push(&mut self, bytes: &[u8]) {
        let room = if self.whole {
            bytes.len()
        } else {
            KEEP.saturating_sub(self.head.len()).min(bytes.len())
        };
        self.head.extend_from_slice(&bytes[..room]);
        self.tail.extend(&bytes[room..]);
        let over = self.tail.len().saturating_sub(KEEP);
        self.tail.drain(..over);
        self.left_out += over;
    }

    pub fn take(&mut self) -> Vec<u8> {
        let mut all = std::mem::take(&mut self.head);
        if self.left_out > 0 {
            all.extend(format!("\n[{} bytes left out]\n", self.left_out).into_bytes());
        }
        all.extend(std::mem::take(&mut self.tail));
        all
    }
}

/// What `spawn_output` runs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Ran {
    /// A test: its output is kept in part, and nothing of its group outlives it.
    Test,
    /// A tool with children of its own, which it stops on SIGTERM.
    Tool,
}

/// The output of a pipe, which a thread of its own reads.
struct Reader {
    kept: Arc<Mutex<Kept>>,
    /// Gets a word at the mark, and is hung up at the end of the pipe.
    ended: std::sync::mpsc::Receiver<()>,
}

impl Reader {
    fn start(mut pipe: impl std::io::Read + Send + 'static, mark: String, whole: bool) -> Reader {
        let kept = Arc::new(Mutex::new(Kept {
            whole,
            ..Kept::default()
        }));
        let (send, ended) = std::sync::mpsc::channel::<()>();
        let ours = kept.clone();
        std::thread::spawn(move || {
            let keep = |bytes: &[u8]| {
                ours.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(bytes);
            };
            let mut mark = Some(mark.into_bytes());
            // What may be the start of the mark.
            let mut held = Vec::new();
            let mut chunk = vec![0; 64 * 1024];
            loop {
                let count = match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(count) => count,
                    Err(why) if why.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                held.extend_from_slice(&chunk[..count]);
                if let Some(bytes) = &mark {
                    let found = held.windows(bytes.len()).position(|part| part == bytes);
                    let Some(at) = found else {
                        let sure = held.len().saturating_sub(bytes.len() - 1);
                        keep(&held[..sure]);
                        held.drain(..sure);
                        continue;
                    };
                    held.drain(at..at + bytes.len());
                    keep(&held);
                    mark = None;
                    let _ = send.send(());
                } else {
                    keep(&held);
                }
                held.clear();
            }
            keep(&held);
        });
        Reader { kept, ended }
    }

    fn take(&self) -> Vec<u8> {
        self.kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

/// Waits for all that a process which has ended wrote to the pipes of `readers`, however late
/// the readers run: `mark`, written now, comes after it. Then for `KILL_GRACE` at most for what
/// other processes write. Whether one of them still holds a pipe.
fn read_out(readers: &[Reader; 2], pipes: [std::io::PipeWriter; 2], mark: &str) -> bool {
    use std::io::Write;
    for mut pipe in pipes {
        // A child may have made the pipe non-blocking, and it may be full: Windows then writes
        // nothing.
        while pipe.write_all(mark.as_bytes()).is_err_and(|why| {
            matches!(
                why.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::WriteZero
            )
        }) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    for reader in readers {
        let _ = reader.ended.recv();
    }
    let end = std::time::Instant::now() + KILL_GRACE;
    readers.iter().fold(false, |open, reader| {
        let left = end.saturating_duration_since(std::time::Instant::now());
        let late = reader.ended.recv_timeout(left);
        late == Err(std::sync::mpsc::RecvTimeoutError::Timeout) || open
    })
}

/// Text that no process writes. Its last byte is nowhere else in it, so what comes before
/// cannot make one with its start.
fn new_mark() -> String {
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("\u{1}shibac {} read {count}\u{2}", std::process::id())
}

/// `Command::output` with a time limit: past it the process group is
/// killed, and what it printed is returned with `true`.
pub fn spawn_output(
    mut command: Command,
    limit: Option<std::time::Duration>,
    ran: Ran,
) -> std::io::Result<(Output, bool)> {
    let (out, out_w) = std::io::pipe()?;
    let (err, err_w) = std::io::pipe()?;
    command
        .stdin(std::process::Stdio::null())
        .stdout(out_w.try_clone()?)
        .stderr(err_w.try_clone()?);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(unix)]
    let (mut child, group) = groups::spawn(&mut command)?;
    #[cfg(not(unix))]
    let mut child = command.spawn()?;
    // Its copies would keep the pipes open.
    drop(command);
    let mark = new_mark();
    let readers = [
        Reader::start(out, mark.clone(), ran == Ran::Tool),
        Reader::start(err, mark.clone(), ran == Ran::Tool),
    ];
    let started = std::time::Instant::now();
    let mut timed_out = false;
    while !ended(&mut child)? {
        timed_out = limit.is_some_and(|limit| started.elapsed() >= limit);
        if timed_out || interrupted() {
            stop(&mut child, ran)?;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let open = read_out(&readers, [out_w, err_w], &mark);
    #[cfg(unix)]
    if open || ran == Ran::Test {
        groups::end_group(&child);
    }
    #[cfg(not(unix))]
    let _ = open;
    let status = child.wait()?;
    #[cfg(unix)]
    drop(group);
    if interrupted() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    Ok((
        Output {
            status,
            stdout: readers[0].take(),
            stderr: readers[1].take(),
        },
        timed_out,
    ))
}

/// Whether `child` ended. On Unix it is not waited for.
fn ended(child: &mut std::process::Child) -> std::io::Result<bool> {
    #[cfg(unix)]
    return groups::ended(child);
    #[cfg(not(unix))]
    Ok(child.try_wait()?.is_some())
}

/// Ends `child` and its group. A tool may end what it started itself first.
fn stop(child: &mut std::process::Child, ran: Ran) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        if ran == Ran::Tool {
            // SAFETY: signals the group `process_group(0)` made.
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGTERM) };
            let end = std::time::Instant::now() + 2 * KILL_GRACE;
            while std::time::Instant::now() < end {
                if ended(child)? {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        groups::end_group(child);
    }
    #[cfg(not(unix))]
    {
        let _ = ran;
        let _ = child.kill();
    }
    Ok(())
}

/// Ends the tests that run, for a process that is about to be killed.
#[cfg(unix)]
pub fn end_tests() {
    groups::end();
}

/// From here to [`outlive_signals_end`], INT, TERM and HUP end what runs, and this process
/// only then.
pub fn outlive_signals() {
    #[cfg(unix)]
    groups::hold();
}

/// Dies of the signal that came since [`outlive_signals`], if one did.
pub fn outlive_signals_end() {
    #[cfg(unix)]
    groups::release();
}

/// Whether such a signal came.
pub fn interrupted() -> bool {
    #[cfg(unix)]
    return groups::dying();
    #[cfg(not(unix))]
    false
}

/// Run test `index` in its own process: how it ended, and what it printed
/// (without the harness's own line).
fn run_one(runner: &mut Runner, test: &Test) -> (Outcome, String) {
    let (binary, index) = (&test.binary, test.index);
    let (output, timed_out) = match runner.output(test) {
        Ok(output) => output,
        Err(why) => {
            return (
                Outcome::Failed(format!("{}: {why}", binary.display())),
                String::new(),
            )
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mark = format!("{DONE}{index}\n");
    let printed = match stdout.rfind(&mark) {
        Some(at) => format!("{}{}", &stdout[..at], &stdout[at + mark.len()..]),
        None => stdout.to_string(),
    };
    if timed_out {
        return (Outcome::Failed(timeout_message(runner.limit)), printed);
    }
    // Windows: an abort left the mark; exit code 3 alone is any program's.
    let aborted = runner.mark.as_ref().is_some_and(|mark| mark.exists());
    (
        outcome_of(
            &output,
            &stdout,
            index,
            test.should_panic,
            test.expected.as_deref(),
            aborted,
        ),
        printed,
    )
}

fn timeout_message(limit: Option<std::time::Duration>) -> String {
    let secs = limit.map_or(0, |limit| limit.as_secs());
    format!("timed out after {secs} s (SHIBA_TEST_TIMEOUT_SECS)")
}

fn outcome_of(
    output: &std::process::Output,
    stdout: &str,
    index: usize,
    should_panic: bool,
    expected: Option<&str>,
    aborted: bool,
) -> Outcome {
    // The test may have printed no newline before it.
    let finished = stdout.contains(&format!("{DONE}{index}\n"));
    let death = death(&output.status);
    // SIGABRT, which on Windows is the exit code 3 a panic ends with
    // (docs/windows.md): there is no signal there.
    let panicked = death.as_ref().is_some_and(|(signal, _)| *signal == 6)
        || (cfg!(windows) && output.status.code() == Some(3) && aborted);
    let exited = output.status.code().filter(|_| !panicked);
    if should_panic {
        if panicked {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let (message, _) = panic_parts(&stderr);
            return match expected {
                Some(want) if !message.contains(want) => Outcome::Failed(format!(
                    "panic did not contain expected string\n      panic message: {message:?}\n \
                     expected substring: {want:?}"
                )),
                _ => Outcome::Passed,
            };
        }
        return Outcome::Failed(if finished {
            String::from("the test is marked `should_panic` but returned normally")
        } else {
            panic_message(&String::from_utf8_lossy(&output.stderr), exited)
        });
    }
    if output.status.success() && finished {
        return Outcome::Passed;
    }
    if let Some((signal, text)) = death.filter(|(signal, _)| *signal != 6) {
        return Outcome::Crashed(signal, text);
    }
    if output.status.success() {
        return Outcome::Failed(String::from("the test exited before it finished"));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    // It ended without a panic: one before its error was caught.
    let own = (stderr.rfind("\nError: ")).filter(|_| !panicked && !aborted);
    let said = own.map_or(&*stderr, |at| &stderr[at + 1..]);
    Outcome::Failed(panic_message(said, exited))
}

/// What the benchmark `index` printed last: nanoseconds, deviation, instructions and
/// allocations, each below 0 when it was not measured; 1 when it ran programs that are not
/// counted; 1 when the system stopped to count; 1 when it measured inside `iter`; and over how many iterations each call of `iter` counted. `None` when it printed
/// nothing or failed later.
fn measured(output: &Output, index: usize) -> Option<([Option<f64>; 7], Vec<u64>)> {
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let (_, rest) = stdout.rsplit_once(&format!("{DONE}{index} "))?;
    let (numbers, rounds) = rest.lines().next()?.split_once('[')?;
    let mut parts = numbers.split_whitespace();
    let numbers = std::array::from_fn(|_| {
        parts
            .next()
            .and_then(|text| text.parse().ok())
            .filter(|&count: &f64| count >= 0.0)
    });
    let rounds = (rounds.trim_end_matches(']').split(','))
        .filter_map(|round| round.trim().parse().ok())
        .collect();
    Some((numbers, rounds))
}

/// How often a benchmark is measured again.
const AGAIN: usize = 2;

/// Measure a benchmark. Other programs and the turns of threads change what a run counts, so
/// the lowest of a few runs is what it costs: always for a baseline, and for one that would
/// fail a comparison.
fn run_bench(
    runner: &Runner,
    test: &Test,
    old: Option<(&bench_costs::Baseline, f64)>,
    saves: bool,
    seed: Option<&str>,
) -> Outcome {
    let like = old.and_then(|(old, _)| old.cost(&test.name));
    let mut cost = match measure(runner, test, like, seed) {
        Ok(cost) => cost,
        Err(failed) => return failed,
    };
    // Runs over as many iterations as `cost`, and those that gave up before `like`'s.
    let (mut runs, mut gave_up) = (1, 0);
    for _ in 0..3 * AGAIN {
        let is_over = old.is_some_and(|(old, limit)| old.is_over(&test.name, &cost, limit));
        let is_whole = like.is_none_or(|like| like.has_rounds_of(&cost));
        gave_up += usize::from(!is_whole);
        let passes = is_whole && !is_over && !cost.lost_count;
        // The machine may have stood still once; twice, it is slower.
        if runs > AGAIN || (!saves && (passes || gave_up > 1)) {
            break;
        }
        let like = like.filter(|_| gave_up < 2).unwrap_or(&cost);
        let next = match measure(runner, test, Some(like), seed) {
            Ok(next) => next,
            Err(failed) => return failed,
        };
        if next.has_rounds_of(&cost) {
            cost = cost.lowest(next);
            runs += 1;
        } else if is_whole {
            runs += 1;
        } else {
            cost = next;
            runs = 1;
        }
    }
    Outcome::Measured(cost)
}

/// Run a benchmark twice and read the numbers it printed: for time and instructions, and for
/// allocations, as counting makes each of those slower. Both make as many iterations as `like`.
fn measure(
    runner: &Runner,
    test: &Test,
    like: Option<&Cost>,
    seed: Option<&str>,
) -> Result<Cost, Outcome> {
    let run = |set: &str, unset: &str, rounds: Option<&Vec<u64>>| {
        let rounds: Vec<String> = (rounds.into_iter().flatten()).map(u64::to_string).collect();
        let (output, timed_out) = runner
            .spawn(test, |command| {
                command.env(set, rounds.join(",")).env_remove(unset);
                if let Some(seed) = seed {
                    command.env("SHIBA_HASH_SEED", seed);
                }
            })
            .map_err(|why| Outcome::Failed(format!("{}: {why}", test.binary.display())))?;
        if timed_out {
            return Err(Outcome::Failed(timeout_message(runner.limit)));
        }
        if let Some(found) = measured(&output, test.index) {
            return Ok(found);
        }
        if let Some((signal, text)) = death(&output.status).filter(|(signal, _)| *signal != 6) {
            return Err(Outcome::Crashed(signal, text));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let why = panic_message(&stderr, output.status.code());
        Err(Outcome::Failed(why))
    };
    let (batches, counts) = ("SHIBA_BENCH_BATCHES", "SHIBA_BENCH_ALLOCATIONS");
    let ([ns, deviation, instructions, _, programs, lost, nested], batches) =
        run(batches, counts, like.map(|like| &like.batches))?;
    let ([.., allocations, _, _, _], counted) = run(
        counts,
        "SHIBA_BENCH_BATCHES",
        like.map(|like| &like.counted),
    )
    .map_err(|outcome| match outcome {
        Outcome::Failed(why) => Outcome::Failed(format!("the run that counts allocations: {why}")),
        other => other,
    })?;
    Ok(Cost {
        ns: ns.unwrap_or(0.0),
        deviation: deviation.unwrap_or(0.0),
        instructions,
        allocations,
        ran_programs: programs == Some(1.0),
        lost_count: lost == Some(1.0),
        nested: nested == Some(1.0),
        batches,
        counted,
    })
}

/// Ends a test's watch when its worker leaves the iteration.
struct Finish<'a>(&'a crate::watchdog::Watchdog, usize);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.finish(self.1);
    }
}

/// The order to run `tests` in: those that may start programs first. One of them is often on
/// a clock (a program must be up in 200 ms), and the many short tests beside it delay that.
fn run_order(tests: &[Test]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..tests.len()).collect();
    order.sort_by_key(|&index| !tests[index].starts);
    order
}

/// Run every test in its own process, in parallel, and report them in order,
/// but for those `skip` marks. Also whether each test that ran passed.
fn run_binary(
    ctx: &Context,
    tests: &[Test],
    mode: Mode,
    skip: &[Skip],
    options: Options<'_>,
    benches: &mut Benches,
) -> (Report, Vec<Option<bool>>) {
    let skipped = |index: usize| skip.get(index).is_some_and(|skip| *skip != Skip::No);
    let (old, saves, seed) = (benches.old, benches.saves, benches.seed.clone());
    let next = AtomicUsize::new(0);
    let order = run_order(tests);
    let outcomes: Vec<OutcomeSlot> = tests.iter().map(|_| Mutex::new(None)).collect();
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(tests.len().max(1));
    let child = ctx.child.as_ref();
    let watched = crate::watchdog::threshold().map(crate::watchdog::Watchdog::new);
    let dog = watched.as_ref();
    std::thread::scope(|scope| {
        if let Some(dog) = dog {
            scope.spawn(|| dog.watch());
        }
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut runner = Runner::new(child);
                    while let Some(&index) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let test = &tests[index];
                        let _guard = dog.map(|dog| {
                            dog.start(index, &test.name);
                            Finish(dog, index)
                        });
                        if !test.ignored && !skipped(index) {
                            // The test's own wall time, which the record reports.
                            let started = std::time::Instant::now();
                            let outcome = match mode {
                                Mode::Test => run_one(&mut runner, test),
                                Mode::Bench => (
                                    run_bench(&runner, test, old, saves, seed.as_deref()),
                                    String::new(),
                                ),
                            };
                            let spent = started.elapsed().as_secs_f64() * 1000.0;
                            *outcomes[index]
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner) = Some((outcome, spent));
                        }
                    }
                })
            })
            .collect();
        let panic = handles
            .into_iter()
            .map(std::thread::ScopedJoinHandle::join)
            .fold(None, |first, result| first.or(result.err()));
        if let Some(dog) = dog {
            dog.stop();
        }
        if let Some(panic) = panic {
            std::panic::resume_unwind(panic);
        }
    });
    let mut records = Records {
        lines: String::new(),
        events: Vec::new(),
        json: ctx.globals.json,
        slow: Vec::new(),
    };
    let mut passed = 0;
    let mut ignored = 0;
    let mut failures = Vec::new();
    let mut crash = None;
    // In the report, so a daemon's client prints it too.
    let mut lead = String::new();
    let mut results = vec![None; tests.len()];
    let selecting = !skip.is_empty();
    let count = |why: Skip| skip.iter().filter(|&&skip| skip == why).count();
    let (unreached, unchanged) = (count(Skip::Unreached), count(Skip::Unchanged));
    let unselected = unreached + unchanged;
    for (index, (test, outcome)) in tests.iter().zip(outcomes).enumerate() {
        let outcome = outcome.into_inner().unwrap_or_else(PoisonError::into_inner);
        if skipped(index) {
            continue;
        }
        let Some(((outcome, printed), spent)) = outcome else {
            ignored += 1;
            records.ignored(&test.name, test.reason.as_deref());
            continue;
        };
        // A failing test's stdout, and with `--show-output` every one's.
        let shown =
            (!printed.is_empty()).then(|| format!("---- {} stdout ----\n{printed}", test.name));
        if mode == Mode::Test {
            records.running(&test.name);
        }
        results[index] = Some(matches!(outcome, Outcome::Passed));
        match outcome {
            Outcome::Passed => {
                passed += 1;
                records.passed(&test.name, spent);
                if let Some(shown) = shown.filter(|_| options.show_output && !records.json) {
                    records.lines.push_str(&shown);
                }
            }
            Outcome::Measured(cost) => {
                passed += 1;
                records.bench(&test.name, &cost);
                benches.costs.push((test.name.clone(), cost));
            }
            Outcome::Failed(mut message) => {
                if let Some(shown) = shown {
                    message = format!("{message}\n{}", shown.trim_end());
                }
                records.failed(&test.name, &message, spent);
                failures.push((test.name.clone(), message));
            }
            Outcome::Crashed(signal, text) => {
                lead.push_str(&format!(
                    "shibac: the test binary {text} in {}\n",
                    test.name
                ));
                crash.get_or_insert(signal);
                records.failed(&test.name, &text, spent);
                failures.push((test.name.clone(), text));
            }
        }
    }
    let mut report = Report::new();
    report.lead = lead;
    if ctx.globals.json {
        report.data = serde_json::json!({
            "passed": passed,
            "failed": failures.len(),
            "ignored": ignored,
            "events": records.events,
        });
        if selecting {
            report.data["selected"] = Value::from(tests.len() - ignored - unselected);
            report.data["skipped"] = Value::from(unselected);
        }
        report.trace = records.lines;
    } else {
        records.summary(&failures, passed, ignored, (unreached, unchanged));
        report.raw = true;
        report.text = Some(records.lines);
    }
    if !failures.is_empty() {
        report.status = Status::Errors;
    }
    if let Some(signal) = crash {
        report.exit = Some(128 + signal);
    }
    (report, results)
}

/// A test that took this long is named in the human summary.
const SLOW_MS: f64 = 1000.0;
/// How many of them the summary names.
const SLOW_SHOWN: usize = 5;

/// The output lines of one run.
struct Records {
    lines: String,
    /// The same records, for the `--json` envelope.
    events: Vec<Value>,
    json: bool,
    /// The tests that took a second or more, with their milliseconds.
    slow: Vec<(f64, String)>,
}

impl Records {
    fn running(&mut self, name: &str) {
        if self.json {
            self.record(name, "running", None, 0.0);
        }
    }

    fn passed(&mut self, name: &str, ms: f64) {
        self.record(name, "pass", None, ms);
    }

    fn failed(&mut self, name: &str, message: &str, ms: f64) {
        self.record(name, "fail", Some(message), ms);
    }

    fn ignored(&mut self, name: &str, reason: Option<&str>) {
        self.record(name, "ignored", reason, 0.0);
    }

    /// One SPEC §13 benchmark record: the median nanoseconds per iteration and
    /// its deviation, or the human line.
    fn bench(&mut self, name: &str, cost: &Cost) {
        if !self.json {
            self.lines.push_str(&format!(
                "bench {name} ... {:.3} ns/iter (+/- {:.3})",
                cost.ns, cost.deviation
            ));
            for (count, what) in [
                (cost.instructions, "instructions"),
                (cost.allocations, "allocations"),
            ] {
                if let Some(count) = count {
                    self.lines.push_str(&format!(", {count:.1} {what}"));
                }
            }
            self.lines.push('\n');
            return;
        }
        let mut object = Map::new();
        object.insert("name".into(), Value::String(name.to_string()));
        object.insert("status".into(), Value::String(String::from("pass")));
        object.extend(cost.fields());
        self.events.push(Value::Object(object.clone()));
        self.lines.push_str(&Value::Object(object).to_string());
        self.lines.push('\n');
    }

    /// One SPEC §13 record, or its human line.
    fn record(&mut self, name: &str, status: &str, message: Option<&str>, ms: f64) {
        if self.json {
            let mut object = Map::new();
            object.insert("name".into(), Value::String(name.to_string()));
            object.insert("status".into(), Value::String(status.to_string()));
            if matches!(status, "pass" | "fail") {
                object.insert("duration_ms".into(), Value::from(ms));
            }
            if let Some(message) = message {
                object.insert("message".into(), Value::String(message.to_string()));
            }
            self.events.push(Value::Object(object.clone()));
            self.lines.push_str(&Value::Object(object).to_string());
            self.lines.push('\n');
            return;
        }
        let human = match status {
            "pass" => "ok",
            "fail" => "FAILED",
            "ignored" => "ignored",
            _ => return,
        };
        if ms >= SLOW_MS {
            self.slow.push((ms, name.to_string()));
        }
        match message.filter(|_| status == "ignored") {
            // libtest's `ignored, <reason>`.
            Some(reason) => (self.lines).push_str(&format!("test {name} ... {human}, {reason}\n")),
            None => self.lines.push_str(&format!("test {name} ... {human}\n")),
        }
    }

    fn summary(
        &mut self,
        failures: &[(String, String)],
        passed: usize,
        ignored: usize,
        (unreached, unchanged): (usize, usize),
    ) {
        if !failures.is_empty() {
            self.lines.push_str("\nfailures:\n");
            for (name, message) in failures {
                self.lines.push_str(&format!("    {name}: {message}\n"));
            }
        }
        let result = if failures.is_empty() { "ok" } else { "FAILED" };
        self.lines.push_str(&format!(
            "\ntest result: {result}. {passed} passed; {} failed; {ignored} ignored",
            failures.len()
        ));
        // The note belongs to the result line, which is the one it counts:
        // appending it to whatever line is last would hang it on `slowest:`.
        if unreached > 0 {
            self.lines
                .push_str(&format!("; {unreached} skipped (not reaching it)"));
        }
        if unchanged > 0 {
            self.lines
                .push_str(&format!("; {unchanged} skipped (unchanged)"));
        }
        self.lines.push('\n');
        // What a suite's time went to, slowest first.
        if self.slow.is_empty() {
            return;
        }
        self.slow
            .sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        self.slow.truncate(SLOW_SHOWN);
        let listed: Vec<String> = self
            .slow
            .iter()
            .map(|(ms, name)| format!("{name} {:.3} s", ms / 1000.0))
            .collect();
        self.lines
            .push_str(&format!("slowest: {}\n", listed.join(", ")));
    }
}

/// `text` followed by the generated entry point, which runs the test whose
/// index is its first argument. The package keeps its own `main`.
///
/// The tests are dispatched from a handful of group functions rather than one
/// chain of `if`s: a chain made the entry point a single body holding every
/// test's branch, which cost more to check than all the test bodies together
/// (2000 trivial tests: 1155 ms against 19 ms for the same functions
/// behind a small `main`). Each group still calls its tests **directly**, so
/// `--changed`'s reach analysis sees the same call graph it always did.
fn with_entry(mut text: String, tests: &[Test], mode: Mode, shadowed: &[&str]) -> String {
    // A root module a dependency's mount shadows is reached as `pkg::<name>`.
    let call_of = |test: &Test| {
        let first = test.call.split("::").next().unwrap_or_default();
        // A module may be named by a keyword: `r#import`.
        let names: Vec<_> = (test.call.split("::"))
            .map(shiba_lexer::source_name)
            .collect();
        let call = names.join("::");
        if shadowed.contains(&first) {
            format!("pkg::{call}")
        } else {
            call
        }
    };
    text.push_str(
        "\nfn __pick(index: &str, name: &str, call: &str, want: &str, filter: &str, exact: bool) -> bool {\n    if index == want {\n        return true\n    }\n    if filter.len() == 0 {\n        return false\n    }\n    if exact {\n        return filter == name || filter == call\n    }\n    name.contains(filter)\n}\n",
    );
    // `#[ignore]`d tests are never dispatched; their own index is what the
    // driver passes and what a run prints.
    let run: Vec<(usize, &Test)> = tests
        .iter()
        .enumerate()
        .filter(|(_, test)| !test.ignored)
        .collect();
    // One group function per `GROUP` tests, each holding that many branches.
    let groups: Vec<&[(usize, &Test)]> = run.chunks(GROUP).collect();
    for (group, chunk) in groups.iter().enumerate() {
        text.push_str(&format!(
            "\nfn __run{group}(__index: &str, __filter: &str, __exact: bool) -> bool {{\n    let mut __ran = false\n"
        ));
        for (index, test) in *chunk {
            text.push_str(&format!(
                "    if __pick(\"{index}\", \"{}\", \"{}\", __index, __filter, __exact) {{\n",
                test.name.replace('\\', "\\\\").replace('"', "\\\""),
                test.call
            ));
            match mode {
                Mode::Test => {
                    let call = call_of(test);
                    if test.returns && test.should_panic {
                        // Returning at all fails it.
                        text.push_str(&format!("        let _ = {call}()\n"));
                    } else if test.returns {
                        text.push_str(&format!("        std::process::test_returned({call}())\n"));
                    } else {
                        text.push_str(&format!("        {call}()\n"));
                    }
                    // A test may run itself again by its name, and pass on what that prints.
                    text.push_str(&format!("        if __index == \"{index}\" {{\n            println(\"{SOURCE_DONE}{index}\")\n        }}\n"));
                }
                Mode::Bench => {
                    text.push_str("        let mut __bench = std::test::Bencher::new()\n");
                    let call = format!("{}(&mut __bench)", call_of(test));
                    if test.returns {
                        text.push_str(&format!("        std::process::test_returned({call})\n"));
                    } else {
                        text.push_str(&format!("        {call}\n"));
                    }
                    text.push_str(&format!(
                        "        println(\"{SOURCE_DONE}{index} {{:.6}} {{:.6}} {{:.6}} {{:.6}} {{}} {{}} {{}} {{:?}}\", __bench.ns_per_iter(), __bench.deviation(), __bench.instructions_per_iter().unwrap_or(-1.0), __bench.allocations_per_iter().unwrap_or(-1.0), __bench.ran_programs() as i64, __bench.lost_count() as i64, __bench.is_nested() as i64, __bench.counted_iterations())\n"
                    ));
                }
            }
            text.push_str("        __ran = true\n    }\n");
        }
        text.push_str("    __ran\n}\n");
    }
    text.push_str(&format!("\nfn {TEST_MAIN}() {{\n"));
    // Only a test binary is a fork server.
    text.push_str("    std::test::fork_server()\n");
    text.push_str("    let __args = std::env::args()\n");
    text.push_str("    if __args.len() < 2 {\n        return\n    }\n");
    // A number is a test's index (how the driver runs one); any other word is
    // a name filter, with `--exact`, as Rust's test binary takes (a test may
    // respawn itself as `current_exe() <name> --exact --nocapture`).
    text.push_str("    let mut __index = String::new()\n");
    text.push_str("    let mut __filter = String::new()\n");
    text.push_str("    let mut __exact = false\n");
    text.push_str("    let mut __first = true\n");
    text.push_str("    for __arg in __args {\n");
    text.push_str(
        "        if __first {\n            __first = false\n            continue\n        }\n",
    );
    text.push_str("        if __arg == \"--exact\" {\n            __exact = true\n        } else if __arg.starts_with(\"-\") {\n        } else if __arg.parse::<usize>().is_ok() {\n            __index = __arg\n        } else {\n            __filter = __arg\n        }\n");
    text.push_str("    }\n");
    // Every group runs: a filter matches as many tests as it names, and each
    // matching one runs.
    text.push_str("    let mut __ran = false\n");
    for group in 0..groups.len() {
        text.push_str(&format!(
            "    if __run{group}(&__index, &__filter, __exact) {{\n        __ran = true\n    }}\n"
        ));
    }
    // A filter may match nothing, as in Rust. A number names one test.
    text.push_str("    if !__ran && __index.len() != 0 && __filter.len() == 0 {\n");
    text.push_str("        std::process::no_such_test(&__index)\n    }\n");
    text.push_str("}\n");
    text
}

/// How many tests one generated group function dispatches.
const GROUP: usize = 64;

/// The panic message a failed run left on stderr, or else the code it `exited` with.
fn panic_message(stderr: &str, exited: Option<i32>) -> String {
    if let Some(code) = exited.filter(|_| stderr.trim().is_empty()) {
        return format!("the test exited with code {code}");
    }
    let (message, place) = panic_parts(stderr);
    message + &place
}

/// The panic's message and its ` at file:line:col`, if the runtime said.
fn panic_parts(stderr: &str) -> (String, String) {
    // The runtime's record is JSON: report its message, not the record as text. A drop may
    // print after it.
    let record = (stderr.lines().rev())
        .filter(|line| line.trim_start().starts_with('{'))
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .find(|value| value.get("panic").is_some());
    if let Some(panic) = record.as_ref().and_then(|value| value.get("panic")) {
        let text = |key: &str| panic.get(key).and_then(Value::as_str).unwrap_or("");
        let mut place = String::new();
        if !text("file").is_empty() {
            let line = panic.get("line").and_then(Value::as_u64).unwrap_or(0);
            place.push_str(&format!(" at {}:{line}", text("file")));
            match panic.get("col").and_then(Value::as_u64) {
                Some(col) if col > 0 => place.push_str(&format!(":{col}")),
                _ => {}
            }
        }
        return (text("message").to_string(), place);
    }
    // What a test returned may take several lines.
    let lines: Vec<&str> = stderr.trim_end().lines().collect();
    let from = (lines.iter()).rposition(|line| line.starts_with("Error: "));
    if let Some(from) = from.filter(|from| lines.len() - from <= 50) {
        return (lines[from..].join("\n"), String::new());
    }
    let last = lines.last().map_or("the test aborted", |line| line.trim());
    (last.to_string(), String::new())
}

/// A report carrying the parse errors of the package.
fn failed(diagnostics: Vec<shiba_diag::Diagnostic>, sources: SourceMap) -> Report {
    let mut report = Report::new();
    report.status = Status::Errors;
    report.diagnostics = diagnostics;
    report.sources = sources;
    report
}

/// Whether `item` carries the attribute called `name`.
/// Every function under `items` carrying `attribute`, with its path below
/// the file's module: inline modules nest.
fn marked_fns<'a>(
    items: &'a [Item],
    attribute: &str,
    prefix: &str,
    out: &mut Vec<(&'a Item, String)>,
) {
    for item in items {
        match &item.kind {
            ItemKind::Fn(decl) if has_attr(item, attribute) => {
                out.push((item, format!("{prefix}{}", decl.name.name)));
            }
            ItemKind::Mod(decl) => {
                let prefix = format!("{prefix}{}::", decl.name.name);
                marked_fns(&decl.items, attribute, &prefix, out);
            }
            _ => {}
        }
    }
}

/// Whether the function `item` has a result to look at.
fn returns(item: &Item) -> bool {
    let ItemKind::Fn(decl) = &item.kind else {
        return false;
    };
    match decl.ret.as_ref().map(|ty| &ty.kind) {
        None | Some(TypeKind::Never) => false,
        Some(TypeKind::Tuple(parts)) => !parts.is_empty(),
        Some(_) => true,
    }
}

/// The reason of `#[ignore = "why"]` or `#[ignore(reason = "why")]`.
fn ignore_reason(item: &Item) -> Option<String> {
    let attr = item
        .attrs
        .iter()
        .find(|attr| attr.name.name.as_str() == "ignore")?;
    attr.args.iter().find_map(|arg| match &arg.value {
        Some(shiba_ast::Lit::Str(text)) => Some(text.clone()),
        _ => None,
    })
}

/// `expected` of `#[should_panic(expected = "…")]`.
fn panic_expected(item: &Item) -> Option<String> {
    let attr = item
        .attrs
        .iter()
        .find(|attr| attr.name.name.as_str() == "should_panic")?;
    let arg = attr
        .args
        .iter()
        .find(|arg| arg.name.name.as_str() == "expected")?;
    match &arg.value {
        Some(shiba_ast::Lit::Str(text)) => Some(text.clone()),
        _ => None,
    }
}

fn has_attr(item: &Item, name: &str) -> bool {
    item.attrs
        .iter()
        .any(|attr| attr.name.name.as_str() == name)
}

/// `module::name`, written from the root module.
fn call_path(module: &ModulePath, name: &str) -> String {
    let mut path = String::new();
    for segment in &module.0 {
        path.push_str(segment.as_str());
        path.push_str("::");
    }
    path.push_str(name);
    path
}

/// The doc tests of one file, as the source to append to it.
fn collect_doc_tests(
    parsed: &File,
    file: &PackageFile,
    tests: &mut Vec<Test>,
    sources: &SourceMap,
    display: &str,
) -> String {
    let mut appended = String::new();
    for (item, span, doc) in documented(parsed) {
        let Some(name) = item_name(item) else {
            continue;
        };
        for fence in fences(&doc) {
            let index = tests.len();
            let function = format!("__doc{index}");
            let (hoisted, ret, body) = wrap(&fence.code);
            appended.push_str(&hoisted);
            appended.push_str(&format!("pub fn {function}(){ret} {{\n{body}\n}}\n"));
            let line = sources.lookup(span).line + fence.offset;
            tests.push(Test {
                name: format!("doc {display}::{name} (line {line})"),
                call: call_path(&file.module, &function),
                ignored: fence.ignored,
                reason: None,
                should_panic: fence.should_panic,
                expected: None,
                returns: !ret.is_empty(),
                binary: PathBuf::new(),
                index: 0,
                starts: false,
                reach: Reach::Yes,
                spawns: false,
            });
        }
    }
    appended
}

/// Each doc-comment block of a file, with the public item it documents and
/// the span of its first line.
fn documented(file: &File) -> Vec<(&Item, Span, String)> {
    let mut out: Vec<(&Item, Span, String)> = Vec::new();
    let mut at = 0;
    for comment in &file.comments {
        if !comment.doc {
            continue;
        }
        while at < file.items.len() && file.items[at].span.lo < comment.span.hi {
            at += 1;
        }
        let Some(item) = file.items.get(at) else {
            break;
        };
        if item.vis != Vis::Public {
            continue;
        }
        match out.last_mut() {
            Some((last, _, text)) if std::ptr::eq(*last, item) => {
                text.push('\n');
                text.push_str(&comment.text);
            }
            _ => out.push((item, comment.span, comment.text.clone())),
        }
    }
    out
}

/// The name a doc comment's item is reported by.
fn item_name(item: &Item) -> Option<&str> {
    match &item.kind {
        ItemKind::Fn(decl) => Some(decl.name.name.as_str()),
        ItemKind::Struct(decl) => Some(decl.name.name.as_str()),
        ItemKind::Enum(decl) => Some(decl.name.name.as_str()),
        ItemKind::Trait(decl) => Some(decl.name.name.as_str()),
        ItemKind::Const(decl) => Some(decl.name.name.as_str()),
        ItemKind::Static(decl) => Some(decl.name.name.as_str()),
        ItemKind::TypeAlias(decl) => Some(decl.name.name.as_str()),
        ItemKind::Impl(_)
        | ItemKind::Use(_)
        | ItemKind::Import(_)
        | ItemKind::Extern(_)
        | ItemKind::Mod(_) => None,
    }
}

/// One ```` ```shiba ```` block of a doc comment.
struct Fence {
    /// Its line within the doc comment, counted from zero.
    offset: u32,
    code: String,
    ignored: bool,
    should_panic: bool,
}

/// A fence being read.
struct Open<'a> {
    offset: usize,
    /// Whether the info string names `shiba`: only those become tests.
    shiba: bool,
    ignored: bool,
    should_panic: bool,
    lines: Vec<&'a str>,
}

/// The ```` ```shiba ```` blocks of one doc comment, with their modifiers.
fn fences(doc: &str) -> Vec<Fence> {
    let mut out = Vec::new();
    let mut open: Option<Open<'_>> = None;
    for (index, line) in doc.lines().enumerate() {
        let trimmed = line.trim_start();
        let Some(info) = trimmed.strip_prefix("```") else {
            if let Some(open) = &mut open {
                open.lines.push(line);
            }
            continue;
        };
        if let Some(closed) = open.take() {
            if closed.shiba {
                out.push(Fence {
                    offset: closed.offset as u32,
                    code: closed.lines.join("\n"),
                    ignored: closed.ignored,
                    should_panic: closed.should_panic,
                });
            }
            continue;
        }
        let mut parts = info.trim().split(',');
        let shiba = parts.next().unwrap_or_default() == "shiba";
        let modifiers: Vec<&str> = parts.map(str::trim).collect();
        open = Some(Open {
            offset: index,
            shiba,
            ignored: modifiers.contains(&"ignore"),
            should_panic: modifiers.contains(&"should_panic"),
            lines: Vec::new(),
        });
    }
    out
}

/// The items a fence declares at file scope, and the return type (` -> T`, or
/// nothing) and body of its test.
///
/// A block that writes `fn main` runs that function's body, so a doc test can
/// be a whole program; anything else is used as written, since an item is a
/// statement in this language.
fn wrap(code: &str) -> (String, String, String) {
    let mut sources = SourceMap::new();
    let mut sink = ErrorSink::new();
    let id = sources.add_file("<doc test>", code);
    let tokens = tokenize(id, code, &mut sink);
    let parsed = parse_file(id, code, &tokens, &mut sink);
    if sink.has_errors() {
        return (String::new(), String::new(), code.to_string());
    }
    let mut hoisted = String::new();
    let mut ret = String::new();
    let mut body = None;
    for item in &parsed.items {
        let (lo, hi) = (item.span.lo as usize, item.span.hi as usize);
        match &item.kind {
            ItemKind::Fn(decl) if decl.name.name.as_str() == "main" => {
                if let Some(ty) = decl.ret.as_ref().filter(|_| returns(item)) {
                    let (lo, hi) = (ty.span.lo as usize, ty.span.hi as usize);
                    ret = format!(" -> {}", code.get(lo..hi).unwrap_or_default());
                }
                body = decl.body.as_ref().map(|block| {
                    let (lo, hi) = (block.span.lo as usize, block.span.hi as usize);
                    code.get(lo..hi).unwrap_or_default().to_string()
                });
            }
            _ => {
                hoisted.push_str(code.get(lo..hi).unwrap_or_default());
                hoisted.push('\n');
            }
        }
    }
    // Without a `main` the body has all the items: beside it they would be there twice, and a
    // plain name may be given once.
    match body {
        Some(body) => (hoisted, ret, body),
        None => (String::new(), ret, code.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `count` tests named `t0`…, as `collect` would build them.
    fn tests(count: usize) -> Vec<Test> {
        (0..count)
            .map(|index| Test {
                name: format!("p::t{index}"),
                call: format!("t{index}"),
                ignored: false,
                reason: None,
                should_panic: false,
                expected: None,
                returns: false,
                binary: PathBuf::new(),
                index,
                starts: false,
                reach: Reach::Yes,
                spawns: false,
            })
            .collect()
    }

    /// A process that stops itself has not ended.
    #[cfg(unix)]
    #[test]
    fn a_stopped_process_is_waited_for() {
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg("(sleep 0.4; kill -CONT $$) & kill -STOP $$; sleep 3; echo done");
        let limit = Some(std::time::Duration::from_mins(1));
        let (output, timed_out) = spawn_output(command, limit, Ran::Test).expect("run");
        assert!(output.status.success() && !timed_out, "{output:?}");
        assert_eq!(output.stdout, b"done\n");
    }

    #[test]
    fn tests_that_start_programs_run_first() {
        let mut tests = tests(5);
        tests[1].starts = true;
        tests[4].starts = true;
        assert_eq!(run_order(&tests), [1, 4, 0, 2, 3]);
    }

    /// The generated entry point dispatches its tests from group
    /// functions of `GROUP` branches each, so no single body holds every
    /// test. Every test is still called **directly**, which is what
    /// `--changed`'s reach analysis reads.
    #[test]
    fn long_output_keeps_its_start_and_its_end() {
        let mut kept = Kept::default();
        kept.push(b"start");
        for _ in 0..400 {
            kept.push(&[b'.'; 10_000]);
        }
        kept.push(b"end");
        let all = kept.take();
        assert!(all.len() < 2 * KEEP + 100, "{}", all.len());
        assert!(all.starts_with(b"start") && all.ends_with(b"end"));
        let text = String::from_utf8(all).expect("UTF-8");
        assert!(text.contains(&format!("[{} bytes left out]", 4_000_008 - 2 * KEEP)));
    }

    /// A pipe whose reader first runs after `wait`, and gets a byte at a time.
    struct Late(std::io::PipeReader, std::time::Duration);

    impl std::io::Read for Late {
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            std::thread::sleep(std::mem::take(&mut self.1));
            self.0.read(&mut bytes[..1])
        }
    }

    /// A busy machine may run the reader long after the test ended.
    #[test]
    fn a_late_reader_loses_nothing() {
        use std::io::Write;
        for left_open in [false, true] {
            let mark = new_mark();
            let (out, mut out_w) = std::io::pipe().expect("pipe");
            let (err, err_w) = std::io::pipe().expect("pipe");
            let other = left_open.then(|| out_w.try_clone().expect("clone"));
            // The start of a mark is no mark.
            let text = format!("said {}", &mark[..mark.len() - 1]);
            out_w.write_all(text.as_bytes()).expect("write");
            let wait = KILL_GRACE + std::time::Duration::from_secs(1);
            let readers = [
                Reader::start(Late(out, wait), mark.clone(), false),
                Reader::start(err, mark.clone(), false),
            ];
            assert_eq!(read_out(&readers, [out_w, err_w], &mark), left_open);
            assert_eq!(String::from_utf8_lossy(&readers[0].take()), text);
            assert!(readers[1].take().is_empty());
            drop(other);
        }
    }

    /// Past its limit a tool gets SIGTERM, so that it can end what it started.
    #[cfg(unix)]
    #[test]
    fn a_tool_is_asked_to_end() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "trap 'echo asked; exit' TERM; while :; do sleep 0.05; done",
        ]);
        let limit = Some(std::time::Duration::from_secs(2));
        let (output, late) = spawn_output(command, limit, Ran::Tool).expect("run sh");
        assert!(late);
        assert_eq!(output.stdout, b"asked\n");
    }

    #[test]
    fn the_entry_point_splits_its_tests_across_groups() {
        let count = GROUP * 3 + 5;
        let text = with_entry(String::new(), &tests(count), Mode::Test, &[]);
        let groups = text.matches("\nfn __run").count();
        assert_eq!(groups, 4, "{groups} groups for {count} tests");
        // Every test is dispatched, and by a direct call.
        for index in 0..count {
            assert!(
                text.contains(&format!("        t{index}()\n")),
                "t{index} is not called"
            );
        }
        // No one body carries more than a group's worth of branches.
        let biggest = text
            .split("\nfn __run")
            .map(|body| body.matches("if __pick(").count())
            .max()
            .unwrap_or_default();
        assert!(biggest <= GROUP, "a body holds {biggest} branches");
        assert!(text.contains("fn __shiba_test_main() {") && !text.contains("static __fns"));
    }

    /// A test marked `#[ignore]` is never dispatched, and a package whose
    /// tests are all ignored still generates an entry point that compiles.
    #[test]
    fn ignored_tests_are_left_out_of_every_group() {
        let mut list = tests(2);
        list[0].ignored = true;
        let text = with_entry(String::new(), &list, Mode::Test, &[]);
        assert!(
            !text.contains("        t0()\n"),
            "an ignored test is called"
        );
        assert!(text.contains("        t1()\n"));
        let all_ignored = with_entry(String::new(), &list[..1], Mode::Test, &[]);
        assert!(all_ignored.contains("fn __shiba_test_main() {"));
        assert_eq!(all_ignored.matches("\nfn __run").count(), 0);
    }
}
