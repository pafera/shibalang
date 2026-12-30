//! What `shibac import` left to do: the checks of the new packages, and
//! `PORT.md` (docs/design/importer.md §5.5, §5.6).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Instant;

use shiba_diag::{codes, progress, Severity};
use shiba_driver::Emit;
use shiba_rsimport::{
    rename, shown, visible, Argument, CrateUse, Finding, Imported, Kind, Package, Source,
};
use shiba_span::FileId;

use crate::cli::Globals;
use crate::context::Context;
use crate::follow;
use crate::import_tests::Results;
use crate::integers;
use crate::notes;
use crate::report::Report;
use crate::settle::{self, Calls};
use crate::waits;
use crate::{commands, tools};

/// `PORT.md` is read whole by a model before it starts.
const CAP: usize = 24 * 1024;

/// One error of a package's own files.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Problem {
    /// Relative to the new project.
    pub file: PathBuf,
    pub line: u32,
    pub col: u32,
    pub code: String,
    pub message: String,
    pub note: String,
    /// The macro `E0013` is about.
    makro: String,
    /// The word it points at.
    word: String,
    /// The line it points at.
    source: String,
}

#[cfg(test)]
impl Problem {
    pub fn new(code: &str, message: &str) -> Problem {
        Problem {
            file: PathBuf::new(),
            line: 1,
            col: 1,
            code: code.to_string(),
            message: message.to_string(),
            note: String::new(),
            makro: String::new(),
            word: String::new(),
            source: String::new(),
        }
    }
}

/// The option that runs a `build.shiba` here, and why it is needed.
const NO_SANDBOX: &str = "`--allow-unsandboxed-build`, as this machine has no sandbox for it \
                          (`sandbox-exec` or `bwrap`)";

/// Whether a `build.shiba` cannot run here, and the user did not allow it without a sandbox.
pub fn no_sandbox(globals: &Globals) -> bool {
    !globals.allow_unsandboxed_build && shiba_driver::sandbox().is_none()
}

/// The `build.shiba` that did not run for want of a sandbox.
pub fn not_run(checked: &[Checked]) -> Option<String> {
    let left = checked.iter().filter(|one| one.unsafe_here);
    let names: BTreeSet<&String> = left.flat_map(|one| &one.scripts).collect();
    let names: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    (!names.is_empty()).then(|| {
        format!(
            "the `build.shiba` of {} was not run: it needs {NO_SANDBOX}",
            names.join(", ")
        )
    })
}

/// What `shibac check` says of one package.
#[derive(Debug, Clone, Default)]
pub struct Checked {
    pub errors: Vec<Problem>,
    /// Errors by program, when there are several.
    pub programs: Vec<(String, Result<usize, String>)>,
    pub fixes: u64,
    /// Why there is no answer.
    pub failed: Option<String>,
    /// How many of the errors are in test code, if it was checked too.
    pub in_tests: Option<usize>,
    pub calls: Calls,
    pub integers: integers::Known,
    pub notes: notes::Known,
    /// The lines of the new files with an integer that is `i64` for want of a type, where that
    /// may matter.
    pub defaulted: BTreeSet<(PathBuf, usize)>,
    /// Where `into_inner` is called, and whether that is of a lock.
    pub inner: settle::Inner,
    /// Calls of shiba packages that were there before.
    pub waits: waits::Waits,
    pub left: waits::Left,
    /// Where nothing runs the futures of a function that is given.
    pub idle: waits::Left,
    /// Packages it uses whose `build.shiba` was not run.
    pub scripts: Vec<String>,
    /// Whether the errors are those of all its code.
    pub whole: bool,
    /// The texts that this is about.
    pub read: follow::Read,
    /// Whether that is so because there is no sandbox to run them in.
    pub unsafe_here: bool,
}

/// The steps of [`check`], as the progress line names them.
pub const FIXING: &str = "rewriting in shiba's idioms";
pub const CHECKING: &str = "checking";

/// The settings of `globals` for the check of imported code.
fn settings(globals: &Globals) -> Globals {
    let mut own = globals.clone();
    own.stdout_tty = Some(false);
    own.in_process = true;
    own.offline = true;
    own.error_limit = 0;
    own.strict = false;
    own.features = Vec::new();
    own.no_default_features = false;
    own
}

/// The same for the package `at`, with a folder in `private` of its own: two threads may not
/// build one dependency's script.
fn settings_of(globals: &Globals, private: &Path, at: usize) -> Globals {
    let mut own = settings(globals);
    own.target_dir = Some(private.join("check").join(at.to_string()));
    own
}

/// What `work` says, with no error that may quote what a build script made.
fn guarded(imported: &Imported, work: impl Fn() -> Checked) -> Checked {
    let mut checked =
        catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| failed("the compiler crashed"));
    if imported.made {
        checked.errors.iter_mut().for_each(hide);
    }
    checked
}

fn step(imported: &Imported, only: &BTreeSet<usize>, label: &str, again: bool) {
    let label = if again { "checking again" } else { label };
    let lines = only.iter().map(|at| imported.packages[*at].lines).sum();
    progress::step(label, "packages", only.len(), lines);
}

/// `shibac fix` the packages `only`. What each one's last check there says: another one's fix may
/// have changed a file since.
pub fn fix(
    dest: &Path,
    private: &Path,
    imported: &Imported,
    globals: &Globals,
    only: &BTreeSet<usize>,
    needs: &Needs,
    again: bool,
) -> BTreeMap<usize, Checked> {
    if imported.hangs {
        return BTreeMap::new();
    }
    let started = Instant::now();
    step(imported, only, FIXING, again);
    let done: Mutex<BTreeMap<usize, Checked>> = Mutex::default();
    let mut order = order(&imported.packages);
    order.retain(|at| only.contains(at));
    let within: Vec<BTreeSet<usize>> = (needs.all.iter())
        .map(|needs| needs.intersection(only).copied().collect())
        .collect();
    after_needs(&order, &within, |at| {
        let package = &imported.packages[at];
        let _item = progress::item(format_args!("`{}`", package.name), package.lines);
        // The check of it later then reads this one's cache.
        let own = settings_of(globals, private, at);
        let checked = guarded(imported, || fixed(dest, imported, package, &own));
        done.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(at, checked);
    });
    timing("fix", only, started);
    done.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// Print how long a round took, if `SHIBA_TIMINGS` is set.
fn timing(what: &str, only: &BTreeSet<usize>, started: Instant) {
    if std::env::var_os("SHIBA_TIMINGS").is_some() {
        let (secs, count) = (started.elapsed().as_secs_f64(), only.len());
        eprintln!("import: {what}, {count} packages, {secs:.1} s");
    }
}

/// Check the packages `only` where they now are, with `tests` their test code too. Works in a new folder in `private`, but for what
/// [`fix`] left: a check that finds its like's results there says less of the code.
pub fn check(
    dest: &Path,
    private: &Path,
    imported: &Imported,
    globals: &Globals,
    only: &BTreeSet<usize>,
    again: bool,
    tests: bool,
) -> BTreeMap<usize, Checked> {
    let started = Instant::now();
    if imported.hangs {
        let why = "`shibac check` would not end";
        return only.iter().map(|at| (*at, failed(why))).collect();
    }
    step(imported, only, CHECKING, again);
    let left = Mutex::new(only.clone());
    let done: Mutex<BTreeMap<usize, Checked>> = Mutex::default();
    std::thread::scope(|scope| {
        for _ in 0..only.len().min(3) {
            let work = || loop {
                let next = (left.lock().unwrap_or_else(PoisonError::into_inner)).pop_first();
                let Some(at) = next else {
                    return;
                };
                let package = &imported.packages[at];
                let _item = progress::item(format_args!("`{}`", package.name), package.lines);
                let own = settings_of(globals, private, at);
                let checked = guarded(imported, || {
                    check_one(dest, imported, package, &own, tests, false)
                });
                done.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(at, checked);
            };
            // As deep as the main thread's.
            let thread = std::thread::Builder::new().stack_size(commands::PROGRAM_STACK);
            if thread.spawn_scoped(scope, work).is_err() {
                break;
            }
        }
    });
    let _ = std::fs::remove_dir_all(private.join("check"));
    let mut done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    for at in only {
        done.entry(*at)
            .or_insert_with(|| failed("no thread to check it"));
    }
    timing(if tests { "all" } else { "without tests" }, only, started);
    done
}

/// Leaves of an error only its code, what that means and its place: any may show a part of
/// what a build script made.
fn hide(error: &mut Problem) {
    error.message = meaning(&error.code);
    for part in [
        &mut error.note,
        &mut error.makro,
        &mut error.word,
        &mut error.source,
    ] {
        part.clear();
    }
}

/// What `shibac explain` has as the title of `code`.
pub fn meaning(code: &str) -> String {
    let page = shiba_diag::explain(code);
    let title = page.map_or_else(|| "an error".to_string(), shiba_diag::title);
    title.trim_end_matches('.').to_string()
}

/// No package's errors are known.
pub fn unchecked(imported: &Imported, why: &str) -> Vec<Checked> {
    imported.packages.iter().map(|_| failed(why)).collect()
}

fn failed(why: &str) -> Checked {
    Checked {
        failed: Some(why.to_string()),
        ..Checked::default()
    }
}

/// The first thing `report` says is wrong.
fn first_message(report: Report, made: bool) -> Checked {
    let found = report.diagnostics.into_iter().next();
    failed(&found.map_or_else(
        || report.text.unwrap_or_default().trim().to_string(),
        |diag| reason(&diag, made),
    ))
}

/// What a report says of an error of the build, unless the compiler has own words for it.
pub const STEP: &str = "a build step failed";
const SEE: &str = "`shibac build` in the package's directory shows why";

/// Whether an error with this code may hold what a tool or a `build.shiba` printed.
pub fn is_of_build(code: &str) -> bool {
    ["E1002", "E1010", "E1014", "E1016"].contains(&code)
}

/// The message of an error for a file that others may read: what a tool or a `build.shiba`
/// printed may have a value of the machine in it, and so may code that a build script `made`.
fn reason(diag: &shiba_diag::Diagnostic, made: bool) -> String {
    let code = diag.code.as_str();
    if !is_of_build(code) {
        return if made {
            format!("{code}: {}", meaning(code))
        } else {
            diag.message.clone()
        };
    }
    build_error(diag.own_words.as_deref().unwrap_or(STEP))
}

pub fn build_error(what: &str) -> String {
    format!("{what}: {SEE}")
}

fn fixed(dest: &Path, imported: &Imported, package: &Package, globals: &Globals) -> Checked {
    let ctx = match Context::load_at(globals.clone(), dest.join(&package.dir)) {
        Ok(ctx) => ctx,
        Err(report) => return first_message(report, imported.made),
    };
    // The step after it checks them.
    ctx.trusts.set(true);
    ctx.unsized_.set(true);
    *ctx.names.borrow_mut() = Some(places_known(dest, imported, &ctx));
    let mut out = Checked::default();
    let mut all = BTreeSet::new();
    let mut known = Vec::new();
    let report = tools::fix_import(&ctx, &mut |report, tests| {
        for report in std::iter::once(report).chain(tests) {
            learn(dest, imported, &ctx, report, &mut out);
        }
        all.extend(problems(dest, &ctx, report));
        // A check that failed or was not made has none.
        known.push(!report.names.is_empty());
    });
    out.whole = !known.is_empty() && !known.contains(&false);
    out.fixes = report.data["fixes"].as_u64().unwrap_or(0);
    // As the check after it, so that nothing there is new.
    add_script(dest, imported, package, globals, &mut all, &mut out);
    out.errors = all.into_iter().collect();
    out
}

/// The new project, and the folders of the packages that behave as they say.
fn places_known(dest: &Path, imported: &Imported, ctx: &Context) -> (PathBuf, Vec<PathBuf>) {
    let known = imported.bundled.iter().chain(&ctx.std_path);
    (dest.to_path_buf(), known.cloned().collect())
}

/// Add to `out` what `report` knows of the places in the new files.
fn learn(dest: &Path, imported: &Imported, ctx: &Context, report: &Report, out: &mut Checked) {
    let std = ctx.std_path.as_deref();
    settle::calls(dest, std, imported, report, &mut out.calls);
    settle::values(dest, std, report, out);
    waits::read(dest, std, imported, &ctx.packages, report, out);
    notes::facts(dest, std, &imported.bundled, report, &mut out.notes);
    follow::read(dest, report, &mut out.read);
}

/// `tests`: check the test code too. `sizes`: look for types that are too big in the check without
/// the tests too, which else leaves that to the one with them.
fn check_one(
    dest: &Path,
    imported: &Imported,
    package: &Package,
    globals: &Globals,
    tests: bool,
    sizes: bool,
) -> Checked {
    let ctx = match Context::load_at(globals.clone(), dest.join(&package.dir)) {
        Ok(ctx) => ctx,
        Err(report) => return first_message(report, imported.made),
    };
    let programs = match commands::programs(&ctx, None) {
        Ok(programs) => programs,
        Err(report) => return first_message(report, imported.made),
    };
    *ctx.names.borrow_mut() = Some(places_known(dest, imported, &ctx));
    let mut out = Checked {
        scripts: ctx.scripts_left_out(),
        unsafe_here: no_sandbox(globals),
        ..Checked::default()
    };
    let mut all = BTreeSet::new();
    let several = programs.len() > 1;
    let (mut has_tests, mut lacks, mut differs) = (false, false, false);
    for source in &package.sources {
        let text = std::fs::read_to_string(dest.join(&source.out)).unwrap_or_default();
        // A file of benches is test code by its name.
        has_tests |= shiba_driver::holds_test_code(&text) || text.contains("#[bench]");
        lacks |= tools::lacks_code(&text);
        differs |= !tests && waits::differs(&text);
    }
    *ctx.parses.borrow_mut() = has_tests.then(shiba_driver::ParseCache::new);
    let later = has_tests && !lacks && !sizes;
    ctx.unsized_.set(later);
    for program in programs.iter().cloned() {
        let name = program.as_ref().map_or_else(
            || ctx.root_package().manifest.package.name.clone(),
            |bin| bin.name.clone(),
        );
        *ctx.bin.borrow_mut() = program;
        let report = ctx.compile(Emit::Check);
        learn(dest, imported, &ctx, &report, &mut out);
        let found = problems(dest, &ctx, &report);
        let mut count = Ok(found.len());
        if found.is_empty() && report.has_errors() {
            // In no file of the package: a dependency's, or the build's own.
            let elsewhere = (report.diagnostics.iter())
                .find(|diag| diag.severity == Severity::Error)
                .map(|diag| {
                    let span = diag.spans.first().map(|(span, _)| *span);
                    let file = span.filter(|span| !span.is_dummy());
                    if file.is_some_and(|span| report.sources.path(span.file).starts_with(dest)) {
                        "the packages it uses have errors".to_string()
                    } else {
                        reason(diag, imported.made)
                    }
                });
            count = Err(elsewhere.unwrap_or_else(|| "the check failed".to_string()));
        }
        out.programs.push((name, count));
        all.extend(found);
        // The next program has the same dependencies. Whether a type is too big is said by the
        // bodies of all.
        if !report.has_errors() && !ctx.wide.get() {
            ctx.trusts.set(true);
        }
    }
    if out.programs.iter().all(|(_, count)| count.is_err()) {
        out.failed = (out.programs.first()).and_then(|(_, count)| count.clone().err());
    }
    let clean = all.is_empty() && out.programs.iter().all(|(_, count)| count.is_ok());
    if !several {
        out.programs.clear();
    }
    ctx.unsized_.set(false);
    let mut big = false;
    // A wait goes only if the tests let it, too, and each that is lost is told of.
    if has_tests && (tests || differs) && (clean || !imported.there.is_empty()) {
        out.calls.clear();
        let mut known = true;
        for program in programs {
            *ctx.bin.borrow_mut() = program;
            let report = ctx.check_tests(0, false);
            // It has every call the check before has.
            learn(dest, imported, &ctx, &report, &mut out);
            let found = problems(dest, &ctx, &report);
            known &= !found.is_empty() || !report.has_errors();
            big |= (report.diagnostics.iter())
                .any(|diag| diag.code == codes::E1021 || diag.code == codes::E0729);
            all.extend(found);
        }
        if clean && later && big {
            // They may be of more than the tests.
            return check_one(dest, imported, package, globals, tests, true);
        }
        out.in_tests = (clean && known).then_some(all.len());
    } else if clean {
        out.in_tests = Some(0);
    }
    *ctx.parses.borrow_mut() = None;
    add_script(dest, imported, package, globals, &mut all, &mut out);
    out.whole = out.failed.is_none();
    out.errors = all.into_iter().collect();
    out
}

/// Whether `source` of `package` is its build script.
pub fn is_script(package: &Package, source: &Source) -> bool {
    source.out == package.dir.join(shiba_driver::BUILD_SCRIPT)
}

/// Add what is wrong in the `build.shiba` of `package`, if the import wrote one.
fn add_script(
    dest: &Path,
    imported: &Imported,
    package: &Package,
    globals: &Globals,
    all: &mut BTreeSet<Problem>,
    out: &mut Checked,
) {
    let own = package.dir.join(shiba_driver::BUILD_SCRIPT);
    if !(package.sources.iter()).any(|source| is_script(package, source)) {
        return;
    }
    match script(&dest.join(&own), globals, imported.made) {
        Ok(found) if found.is_empty() => {}
        Ok(found) => {
            out.in_tests = None;
            let found = found.into_iter().map(|problem| Problem {
                file: own.clone(),
                ..problem
            });
            all.extend(found);
        }
        Err(why) => out.failed = out.failed.take().or(Some(why)),
    }
}

/// What is wrong in a `build.shiba`. It is a package of its own, as in a build, and is not run.
/// It has no integer whose type shows: `plain.rs` leaves a script that computes.
fn script(path: &Path, globals: &Globals, made: bool) -> Result<BTreeSet<Problem>, String> {
    let show = |why: std::io::Error| format!("`{}`: {why}", path.display());
    let text = std::fs::read(path).map_err(show)?;
    let above = globals
        .target_dir
        .clone()
        .unwrap_or_else(std::env::temp_dir);
    let dir = above.join("build_script");
    std::fs::create_dir_all(dir.join("src")).map_err(show)?;
    let manifest = "[package]\nname = \"build_script\"\nversion = \"0.0.0\"\n";
    std::fs::write(dir.join("shiba.toml"), manifest).map_err(show)?;
    std::fs::write(dir.join("src/main.shiba"), text).map_err(show)?;
    let mut own = globals.clone();
    own.target_dir = Some(dir.join("target"));
    let failed = |report: Report| first_message(report, made).failed.unwrap_or_default();
    let ctx = Context::load_at(own, dir.clone()).map_err(failed)?;
    let report = ctx.compile(Emit::Check);
    let found = problems(&dir, &ctx, &report);
    if found.is_empty() && report.has_errors() {
        return Err(failed(report));
    }
    Ok(found)
}

/// The path before the `!` at or after `at`, whichever part of it `at` is in.
fn makro(text: &str, at: usize) -> String {
    let part = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | ':');
    let (Some(before), Some(after)) = (text.get(..at), text.get(at..)) else {
        return String::new();
    };
    let start = before.trim_end_matches('!').trim_end_matches(part).len();
    let end = at + after.len() - after.trim_start_matches(part).len();
    text[start..end].trim_end_matches('!').to_string()
}

fn problems(dest: &Path, ctx: &Context, report: &Report) -> BTreeSet<Problem> {
    let mut found = BTreeSet::new();
    let mut owned: HashMap<PathBuf, bool> = HashMap::new();
    for diag in &report.diagnostics {
        if diag.severity != Severity::Error {
            continue;
        }
        let Some((span, _)) = diag.spans.first().filter(|(span, _)| !span.is_dummy()) else {
            continue;
        };
        let path = report.sources.path(span.file);
        if !*owned
            .entry(path.to_path_buf())
            .or_insert_with(|| ctx.owns(path))
        {
            continue;
        }
        let place = report.sources.lookup(*span);
        let file = path.strip_prefix(dest).unwrap_or(path).to_path_buf();
        found.insert(Problem {
            file,
            line: place.line,
            col: place.col,
            code: diag.code.to_string(),
            message: reason(diag, false),
            note: diag
                .extra
                .get("note")
                .and_then(|note| note.as_str())
                .filter(|_| !is_of_build(diag.code.as_str()))
                .unwrap_or("")
                .to_string(),
            makro: if diag.code.to_string() == "E0013" {
                makro(report.sources.text(span.file), span.lo as usize)
            } else {
                String::new()
            },
            word: (report.sources.text(span.file).get(span.lo as usize..))
                .unwrap_or("")
                .chars()
                .take_while(|ch| ch.is_alphanumeric() || *ch == '_')
                .collect(),
            source: report
                .sources
                .line_text(span.file, place.line)
                .trim()
                .to_string(),
        });
    }
    found
}

/// The packages, each after what it depends on.
fn order(packages: &[Package]) -> Vec<usize> {
    let owner = owners(packages);
    let edges: Vec<BTreeSet<usize>> = (packages.iter().enumerate())
        .map(|(at, package)| {
            let uses = package.sources.iter().flat_map(|source| &source.uses);
            uses.filter_map(|file| owner.get(file.as_path()).copied())
                .filter(|to| *to != at)
                .collect()
        })
        .collect();
    leaves_first(&edges).into_iter().flatten().collect()
}

/// Which packages of the project a changed file reaches.
pub struct Needs {
    all: Vec<BTreeSet<usize>>,
    /// By shiba file, its package.
    owners: HashMap<PathBuf, usize>,
    /// Those that may read any file: with an `include_str!`, or by a script of another package.
    any: BTreeSet<usize>,
}

impl Needs {
    pub fn new(dest: &Path, imported: &Imported) -> Needs {
        let includes = |package: &Package| {
            package.sources.iter().any(|source| {
                let text = std::fs::read_to_string(dest.join(&source.out)).unwrap_or_default();
                text.contains("include_") && text.contains(".shiba\"")
            })
        };
        let packages = &imported.packages;
        Needs {
            all: needs(dest, packages),
            owners: (owners(packages).into_iter())
                .map(|(file, at)| (file.to_path_buf(), at))
                .collect(),
            any: (packages.iter().enumerate())
                .filter(|(_, package)| imported.linked || includes(package))
                .map(|(at, _)| at)
                .collect(),
        }
    }

    pub fn owners(&self, files: &BTreeSet<PathBuf>) -> BTreeSet<usize> {
        let owners: Option<_> = (files.iter())
            .map(|file| self.owners.get(file).copied())
            .collect();
        // One of a file that is no package's may be any.
        owners.unwrap_or_else(|| (0..self.all.len()).collect())
    }

    /// The packages of which a check may say something else once `files` have changed.
    pub fn reached(&self, files: &BTreeSet<PathBuf>) -> BTreeSet<usize> {
        let mut reached = self.owners(files);
        if files.is_empty() {
            return reached;
        }
        let uses = (self.all.iter().enumerate())
            .filter(|(_, needs)| !needs.is_disjoint(&reached))
            .map(|(at, _)| at);
        let uses: Vec<usize> = uses.collect();
        reached.extend(uses);
        reached.extend(&self.any);
        reached
    }
}

/// The packages of the project that each one's build reads.
fn needs(dest: &Path, packages: &[Package]) -> Vec<BTreeSet<usize>> {
    let real = |dir: PathBuf| dir.canonicalize().unwrap_or(dir);
    let dirs: HashMap<PathBuf, usize> = (packages.iter().enumerate())
        .map(|(at, package)| (real(dest.join(&package.dir)), at))
        .collect();
    let roots: Vec<PathBuf> = (packages.iter())
        .map(|package| dest.join(&package.dir))
        .collect();
    (roots.iter().enumerate())
        .map(|(at, root)| {
            let mut found = BTreeSet::new();
            let mut seen = BTreeSet::from([real(root.clone())]);
            let mut open = vec![root.clone()];
            while let Some(dir) = open.pop() {
                let text = std::fs::read_to_string(dir.join(shiba_pkg::MANIFEST));
                let manifest = text
                    .ok()
                    .and_then(|text| shiba_pkg::Manifest::parse(&text, FileId(0)).0);
                for dep in manifest.iter().flat_map(|manifest| &manifest.dependencies) {
                    let shiba_pkg::DepSpec::Path { path, .. } = &dep.spec else {
                        continue;
                    };
                    let to = real(dir.join(path));
                    found.extend(dirs.get(&to).filter(|to| **to != at));
                    if seen.insert(to.clone()) {
                        open.push(to);
                    }
                }
            }
            found
        })
        .collect()
}

/// Do `work` for each package of `order`, up to three at once, each after those it needs.
fn after_needs(order: &[usize], needs: &[BTreeSet<usize>], work: impl Fn(usize) + Sync) {
    struct State {
        left: Vec<usize>,
        running: usize,
        done: BTreeSet<usize>,
    }
    let state = Mutex::new(State {
        left: order.to_vec(),
        running: 0,
        done: BTreeSet::new(),
    });
    let changed = Condvar::new();
    let run = || {
        let mut now = state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let ready = (now.left.iter()).position(|at| needs[*at].is_subset(&now.done));
            // Packages that need each other go one by one.
            let next = ready.or((now.running == 0 && !now.left.is_empty()).then_some(0));
            if let Some(next) = next {
                let at = now.left.remove(next);
                now.running += 1;
                drop(now);
                work(at);
                now = state.lock().unwrap_or_else(PoisonError::into_inner);
                now.running -= 1;
                now.done.insert(at);
                changed.notify_all();
            } else if now.left.is_empty() {
                return;
            } else {
                now = changed.wait(now).unwrap_or_else(PoisonError::into_inner);
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..order.len().min(3) {
            // As deep as the main thread's.
            let thread = std::thread::Builder::new().stack_size(commands::PROGRAM_STACK);
            if thread.spawn_scoped(scope, run).is_err() {
                break;
            }
        }
        run();
    });
}

fn owners(packages: &[Package]) -> HashMap<&Path, usize> {
    let mut owner = HashMap::new();
    for (at, package) in packages.iter().enumerate() {
        for source in &package.sources {
            owner.insert(source.out.as_path(), at);
        }
    }
    owner
}

/// Tarjan's algorithm: groups that lead to each other, each after the groups
/// it leads to.
fn leaves_first(edges: &[BTreeSet<usize>]) -> Vec<Vec<usize>> {
    let mut index = vec![usize::MAX; edges.len()];
    let mut low = vec![0; edges.len()];
    let mut open = vec![false; edges.len()];
    let (mut stack, mut groups, mut count) = (Vec::new(), Vec::new(), 0);
    for start in 0..edges.len() {
        if index[start] != usize::MAX {
            continue;
        }
        let mut work = vec![(start, edges[start].iter())];
        (index[start], low[start], open[start]) = (count, count, true);
        count += 1;
        stack.push(start);
        while let Some((at, next)) = work.last_mut() {
            let at = *at;
            if let Some(&to) = next.next() {
                if index[to] == usize::MAX {
                    (index[to], low[to], open[to]) = (count, count, true);
                    count += 1;
                    stack.push(to);
                    work.push((to, edges[to].iter()));
                } else if open[to] {
                    low[at] = low[at].min(index[to]);
                }
                continue;
            }
            work.pop();
            if let Some((parent, _)) = work.last() {
                low[*parent] = low[*parent].min(low[at]);
            }
            if low[at] == index[at] {
                let from = stack.iter().rposition(|other| *other == at).unwrap_or(0);
                let mut group = stack.split_off(from);
                for member in &group {
                    open[*member] = false;
                }
                group.sort_unstable();
                groups.push(group);
            }
        }
    }
    groups
}

/// Files that lead to each other, the ones that need fewest others first.
fn untangled(group: &[usize], edges: &[BTreeSet<usize>]) -> Vec<usize> {
    let mut left: BTreeSet<usize> = group.iter().copied().collect();
    let mut out = Vec::new();
    while let Some(next) = left
        .iter()
        .copied()
        .min_by_key(|at| edges[*at].intersection(&left).count())
    {
        left.remove(&next);
        out.push(next);
    }
    out
}

/// Turn the extension methods that a method of `std`'s type hides into findings.
pub fn hidden(imported: &mut Imported, std: Option<&Path>) {
    if imported.extensions.is_empty() {
        return;
    }
    let mut known: BTreeSet<(String, String)> = BTreeSet::new();
    for module in [
        "string",
        "str",
        "vec",
        "slice",
        "option",
        "result",
        "prim",
        "f64",
        "f32",
        "num",
        "char",
        "collections",
        "time",
        "path",
        "json",
    ] {
        let report = tools::api_std(
            std.map(Path::to_path_buf),
            &format!("std::{module}"),
            false,
            None,
        );
        for line in report.text.unwrap_or_default().lines() {
            let Some((_, name)) = line.split_once("fn ") else {
                continue;
            };
            let head = name.split('(').next().unwrap_or(name);
            let Some((ty, method)) = head.split_once("::") else {
                continue;
            };
            // `Vec<T>::len`, `Option<T>::map<U, F>`.
            let ty = ty.split('<').next().unwrap_or(ty);
            let method = method.split('<').next().unwrap_or(method);
            known.insert((ty.to_string(), method.to_string()));
        }
    }
    for extension in std::mem::take(&mut imported.extensions) {
        let ty = match extension.ty.as_str() {
            "HashMap" => "Map",
            "HashSet" => "Set",
            other => other,
        };
        if known.contains(&(ty.to_string(), extension.method)) {
            imported.findings.push(extension.finding);
        }
    }
}

pub const LITERAL: &str = "An integer that nothing gives a type is `i64`, not `i32`: `1 << 31` is \
     positive";

/// Why an error is there.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cause {
    /// A name of an outside crate, by Cargo package.
    Crate(String),
    /// A type unknown because of another error.
    Follows,
    /// The code, and the message without its names.
    Other(String, String),
}

/// The parts of `text` in backquotes.
fn quoted(text: &str) -> impl Iterator<Item = &str> {
    text.split('`').skip(1).step_by(2)
}

fn blank(text: &str) -> String {
    let mut out = String::new();
    for (at, part) in text.split('`').enumerate() {
        if at % 2 == 0 {
            // `17 methods named` and `4 methods named` are one cause.
            let mut digits = false;
            for ch in part.chars() {
                if !ch.is_ascii_digit() {
                    out.push(ch);
                } else if !digits {
                    out.push('N');
                }
                digits = ch.is_ascii_digit();
            }
        } else {
            out.push_str("`…`");
        }
    }
    out
}

/// Whether a type in `text` is `_`, alone or as an argument.
fn unknown_type(text: &str) -> bool {
    quoted(text).any(|name| {
        name.split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '\''))
            .any(|word| word == "_")
    })
}

fn cause(problem: &Problem, package: &Package, sources: &[&Source]) -> Cause {
    let message = problem.message.as_str();
    let named =
        if message.starts_with("cannot find `") || message.starts_with("unresolved import `") {
            quoted(message).next()
        } else if problem.code == "E0702" {
            // `Result<i64>`, whose `Result` is a crate's.
            Some(problem.word.as_str())
        } else if problem.code == "E0013" {
            Some(problem.makro.as_str())
        } else {
            None
        };
    if let Some(head) = named.and_then(|name| name.split("::").next()) {
        let head = head.trim();
        let from = (sources.iter().find_map(|source| source.names.get(head)))
            .or_else(|| package.externs.get(head));
        if let Some(from) = from {
            return Cause::Crate(from.clone());
        }
    }
    let inferred = match problem.code.as_str() {
        "E0714" | "E0715" | "E0716" => {
            unknown_type(message) || message.contains("receiver is not known")
        }
        "E0722" => unknown_type(message) || message.contains("never constrained"),
        _ => false,
    };
    if inferred {
        return Cause::Follows;
    }
    // Which macro is what tells these apart.
    let text = match named {
        Some(name) if problem.code == "E0013" && !name.is_empty() && name.len() < 40 => {
            format!("{message}: `{}!`", name.trim())
        }
        _ => blank(message),
    };
    Cause::Other(problem.code.clone(), text)
}

/// Every error by cause, the largest first.
pub fn causes<'a>(imported: &Imported, checked: &'a [Checked]) -> Vec<(Cause, Vec<&'a Problem>)> {
    let mut found: BTreeMap<Cause, Vec<&Problem>> = BTreeMap::new();
    for (package, checked) in imported.packages.iter().zip(checked) {
        for problem in &checked.errors {
            // An inlined module's names are in its parent's file.
            let sources: Vec<&Source> = (package.sources.iter())
                .filter(|source| source.out == problem.file)
                .collect();
            found
                .entry(cause(problem, package, &sources))
                .or_default()
                .push(problem);
        }
    }
    let mut found: Vec<_> = found.into_iter().collect();
    found.sort_by_key(|(_, problems)| std::cmp::Reverse(problems.len()));
    found
}

pub fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// `path` for between backquotes.
fn place_of(path: &Path) -> String {
    shown(&slashed(path))
}

pub fn dir_name(package: &Package) -> String {
    if package.dir == Path::new("") {
        ".".to_string()
    } else {
        slashed(&package.dir)
    }
}

/// `text` on one line of at most `most` characters, safe inside backquotes.
pub fn code(text: &str, most: usize) -> String {
    let line = shown(&text.split_whitespace().collect::<Vec<_>>().join(" "));
    if line.chars().count() <= most {
        return line;
    }
    line.chars().take(most).chain(['…']).collect()
}

/// A line of `PORT.md` with nothing in it but text and code: no text of the project that got
/// between its backquotes can end the line or make a link.
fn plain_line(line: &str) -> String {
    let line = visible(line);
    // Its pairs are not those that were written.
    let (line, broken) = if line.contains("``") || !line.matches('`').count().is_multiple_of(2) {
        (line.replace('`', "'"), true)
    } else {
        (line, false)
    };
    if broken || line.contains(['[', '<', '\\']) || line.contains("://") || line.contains("www.") {
        let parts = line.split('`').enumerate().map(|(at, part)| {
            if at % 2 == 1 {
                return part.to_string();
            }
            // `\|` is in a table, where the bar is of the text.
            let part = part.replace('\\', "\\\\").replace("\\\\|", "\\|");
            (part.replace('[', "\\[").replace('<', "\\<"))
                .replace("://", ":\\//")
                .replace("www.", "www\\.")
        });
        return parts.collect::<Vec<_>>().join("`");
    }
    line
}

/// The message of a check. As one piece of code if its backquotes may be the project's.
fn message(problem: &Problem) -> String {
    let text = &problem.message;
    if problem.source.contains('`') || plain_line(text) != *text {
        return format!("`{}`", code(text, 300));
    }
    text.clone()
}

/// The commonest of `names`, each with its count.
fn ranked<'a>(names: impl Iterator<Item = (&'a str, usize)>, most: usize) -> String {
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for (name, times) in names {
        *count.entry(name).or_default() += times;
    }
    let total = count.len();
    let mut names: Vec<_> = count.into_iter().collect();
    names.sort_by_key(|(_, times)| std::cmp::Reverse(*times));
    let mut out: Vec<String> = (names.iter().take(most))
        .map(|(name, times)| format!("`{}` {times}", code(name, 60)))
        .collect();
    if total > most {
        out.push(format!("{} more", total - most));
    }
    out.join(", ")
}

/// The first five places, the file named once.
fn sites(problems: &[&Problem]) -> String {
    let mut out = String::new();
    let mut last = None;
    for problem in problems.iter().take(5) {
        if last == Some(&problem.file) {
            let _ = write!(out, ", {}", problem.line);
        } else {
            let comma = if last.is_some() { ", " } else { "" };
            let _ = write!(out, "{comma}`{}` {}", place_of(&problem.file), problem.line);
        }
        last = Some(&problem.file);
    }
    out
}

#[derive(Default)]
struct Section {
    title: &'static str,
    intro: String,
    lines: Vec<String>,
    /// Bytes its lines may take.
    limit: usize,
    ordered: bool,
    /// What each line stands for, when a line is not one thing.
    weights: Vec<usize>,
    /// Lines that name only some of their places, whole.
    whole: Vec<String>,
    /// Where the lines left out are, when not in the second file.
    rest: Option<&'static str>,
    /// Its lines hold lines, and what is in them was made plain before.
    nested: bool,
}

/// `PORT.md`, and what did not fit in it.
pub struct Written {
    pub port: String,
    pub rest: Option<String>,
}

pub const REST: &str = "PORT-rest.md";

pub const NOTES: &str = "`shibac import --notes <file or folder>` prints what the import noted of \
                         a file, by line, so work on one needs no other list";

/// `checked` is `None` while the packages are being checked.
pub fn write(
    dest: &Path,
    imported: &Imported,
    checked: Option<&[Checked]>,
    std: Option<&Path>,
    ran: Option<&Results>,
) -> Written {
    let mut sections = vec![state(imported, checked)];
    if let Some(ran) = ran {
        sections.push(compared(ran));
    }
    let mut first = Vec::new();
    let mut not = Vec::new();
    let mut searches = Vec::new();
    let mut general = Vec::new();
    let mut made = Vec::new();
    for finding in &imported.findings {
        match finding.kind {
            Kind::Check if finding.text.ends_with(shiba_rsimport::MAY_HOLD) => made.push(finding),
            Kind::Check if shiba_rsimport::is_general(&finding.text) => general.push(finding),
            Kind::Check => first.push(finding),
            Kind::Search => searches.push(finding),
            Kind::NotConverted | Kind::Manifest => not.push(finding),
        }
    }
    // The places of tests come last.
    let in_tests = |file: &Path| (file.iter()).any(|part| part == "tests" || part == "benches");
    general.sort_by_key(|finding| in_tests(&finding.file));
    let places = Places::new(dest, imported);
    let literals = literals(dest, imported, checked);
    if !made.is_empty() {
        sections.push(Section {
            title: "Read before you share the project",
            intro: if imported.made {
                "A build script ran on this computer (`--run-macros`), and what it made is in the \
                 new project. Files that a script needs were copied."
            } else {
                "The import copied these files, as a build script needs them."
            }
            .to_string(),
            lines: places.lines(&made, PLACES),
            whole: places.cut(&made, PLACES),
            limit: 2048,
            ..Section::default()
        });
    }
    let whole = (places.cut(&general, FEW).into_iter())
        .chain(literals.iter().filter_map(|(_, whole)| whole.clone()))
        .chain(places.cut(&first, PLACES));
    sections.push(Section {
        title: "Check these first",
        intro: "This code may compile and behave differently from the Rust.".to_string(),
        whole: whole.collect(),
        lines: (places.lines(&general, FEW).into_iter())
            .chain(literals.map(|(line, _)| line))
            .chain(places.lines(&first, PLACES))
            .collect(),
        limit: 4096,
        ..Section::default()
    });
    let causes = checked
        .map(|checked| self::causes(imported, checked))
        .unwrap_or_default();
    sections.push(decisions(imported, checked.map(|_| &causes[..]), std));
    if let Some(checked) = checked {
        sections.push(work(imported, checked));
        sections.push(errors(&causes, imported.made));
    }
    sections.push(changed(imported, checked.unwrap_or(&[])));
    if let Some(checked) = checked {
        sections.push(gaps(checked));
    }
    sections.push(Section {
        title: "Not converted",
        intro: String::new(),
        lines: places.lines(&not, PLACES),
        whole: places.cut(&not, PLACES),
        limit: 2048,
        ..Section::default()
    });
    sections.push(Section {
        title: "Searches for Rust in source files",
        intro: "The files these read are shiba now, so the text they look for may not be there. \
                Each needs a person: change the text, or drop the test."
            .to_string(),
        lines: places.lines(&searches, PLACES),
        whole: places.cut(&searches, PLACES),
        limit: 1024,
        ..Section::default()
    });
    sections.push(tests(imported, ran.is_some()));
    for section in sections.iter_mut().filter(|section| !section.nested) {
        for line in section.lines.iter_mut().chain(&mut section.whole) {
            *line = plain_line(line);
        }
    }
    render(sections)
}

fn render(sections: Vec<Section>) -> Written {
    let mut rest = String::new();
    let mut shown: Vec<String> = Vec::new();
    // The errors get what the others leave, so they are laid out last.
    let mut late = None;
    let mut used = 256 + NOTES.len();
    let mut lay = |section: &Section, limit: usize| {
        let mut text = format!("\n## {}\n\n", section.title);
        if !section.intro.is_empty() {
            let _ = writeln!(text, "{}\n", section.intro);
        }
        let mut size = 0;
        let mut full = false;
        let mut left = Vec::new();
        for (at, line) in section.lines.iter().enumerate() {
            // Where the order counts, none is shown after one that is not.
            full = full && (section.ordered || section.rest.is_some())
                || size + line.len() + 1 > limit;
            if full {
                left.push(at);
            } else {
                size += line.len() + 1;
                let _ = writeln!(text, "{line}");
            }
        }
        if !left.is_empty() {
            let place = section.rest.map_or_else(
                || {
                    let _ = writeln!(rest, "\n## {}\n", section.title);
                    if section.lines[0].starts_with("| ") {
                        let _ = writeln!(rest, "{}\n{}", section.lines[0], section.lines[1]);
                    }
                    // The package that lines cut away from it are of.
                    let own = section.lines[..left[0]]
                        .iter()
                        .rfind(|line| line.starts_with("- "));
                    if let Some(own) = own.filter(|_| section.lines[left[0]].starts_with("  ")) {
                        let _ = writeln!(rest, "{own}");
                    }
                    for at in &left {
                        let _ = writeln!(rest, "{}", section.lines[*at]);
                    }
                    format!("in `{REST}`")
                },
                ToString::to_string,
            );
            let weight: usize = left.iter().filter_map(|at| section.weights.get(*at)).sum();
            let left = left.len();
            let _ = if weight > 0 {
                writeln!(text, "- {left} more causes, {weight} errors: {place}")
            } else {
                writeln!(text, "- {left} more: {place}")
            };
        }
        if !section.whole.is_empty() {
            let _ = writeln!(rest, "\n## {}: every place\n", section.title);
            for line in &section.whole {
                let _ = writeln!(rest, "{}", by_file(line));
            }
        }
        text
    };
    for (at, section) in sections.iter().enumerate() {
        if section.lines.is_empty() {
            shown.push(String::new());
        } else if section.limit == usize::MAX {
            late = Some(at);
            shown.push(String::new());
        } else {
            let text = lay(section, section.limit);
            used += text.len();
            shown.push(text);
        }
    }
    if let Some(at) = late {
        let frame = sections[at].intro.len() + 200;
        shown[at] = lay(&sections[at], CAP.saturating_sub(used + frame));
    }
    Written {
        port: format!(
            "# Port status\n\nWritten by `shibac import`, once: it is not kept up to date. {NOTES}.\n{}",
            shown.concat()
        ),
        rest: (!rest.is_empty()).then(|| format!("# What did not fit in `PORT.md`\n{rest}")),
    }
}

/// `text` for a cell of a table.
fn cell(text: &str) -> String {
    code(text, 200).replace('|', "\\|")
}

fn state(imported: &Imported, checked: Option<&[Checked]>) -> Section {
    let mut lines = vec![
        "| package | directory | from | files | lines | tests | errors |".to_string(),
        "|---|---|---|---:|---:|---:|---|".to_string(),
    ];
    for (at, package) in imported.packages.iter().enumerate() {
        let errors = match checked.map(|checked| &checked[at]) {
            None => "not checked".to_string(),
            Some(checked) => {
                let mut text = checked.errors.len().to_string();
                if !checked.programs.is_empty() {
                    let each = checked.programs.iter().map(|(name, count)| match count {
                        Ok(count) => format!("`{}` {count}", cell(name)),
                        Err(why) => {
                            let why = cell(why);
                            format!("`{}` not known: {why}", cell(name))
                        }
                    });
                    let _ = write!(text, " ({})", each.collect::<Vec<_>>().join(", "));
                }
                if checked.in_tests.is_some_and(|some| some > 0) {
                    text.push_str(", all in test code");
                }
                if let Some(why) = &checked.failed {
                    text = format!("not known: {}", cell(why));
                }
                text
            }
        };
        lines.push(format!(
            "| `{}` | `{}` | `{}` | {} | {} | {} | {errors} |",
            package.name,
            cell(&dir_name(package)),
            cell(&package.cargo),
            package.files,
            package.lines,
            package.tests
        ));
    }
    let mut intro =
        "`shibac check --error-limit 0` in a package's directory shows its errors; with \
                     several programs it stops at the first that fails. Test code is checked once \
                     the other code has no errors."
            .to_string();
    if let Some(again) = again(imported) {
        let _ = write!(
            intro,
            "\n\nCrates outside the project were left out, which may cause many of the errors. \
             To do: {again}."
        );
    }
    if let Some(step) = macros(imported, checked.unwrap_or(&[])) {
        let _ = write!(intro, "\n\n**First step:** {step}.");
    }
    let scripts: BTreeSet<&str> = (checked.iter().flat_map(|checked| *checked))
        .flat_map(|checked| checked.scripts.iter().map(String::as_str))
        .collect();
    if !scripts.is_empty() {
        let names: Vec<_> = scripts
            .iter()
            .map(|name| format!("`{}`", shown(name)))
            .collect();
        let _ = write!(
            intro,
            "\n\nThe check did not run the `build.shiba` of {}, so what it would write may be \
             missing. `shibac check` and `shibac build` run it, and so does an import with \
             `--run-macros`.",
            names.join(", ")
        );
        if checked.is_some_and(|all| all.iter().any(|one| one.unsafe_here)) {
            let _ = write!(intro, " Here they do so only with {NO_SANDBOX}.");
        }
    }
    Section {
        title: "State",
        intro,
        lines,
        limit: 2560,
        ..Section::default()
    }
}

/// The `--with` of an import that also uses the crates left out here, and the directories that
/// no command can name.
pub fn flags(imported: &Imported) -> (Option<String>, Vec<&PathBuf>) {
    let mut each = Vec::new();
    let mut odd = Vec::new();
    for dir in &imported.outside {
        match Argument::of(dir) {
            Some(dir) => each.push(format!("--with {dir}")),
            None => odd.push(dir),
        }
    }
    ((!each.is_empty()).then(|| each.join(" ")), odd)
}

/// How to import the crates left out here too.
pub fn again(imported: &Imported) -> Option<String> {
    let (flags, odd) = flags(imported);
    let flags = flags.map(|flags| format!("import again with `{flags}` to use them too"));
    let all: Vec<String> = (flags.into_iter())
        .chain(odd.into_iter().map(|dir| rename(dir)))
        .collect();
    (!all.is_empty()).then(|| all.join("; "))
}

/// What to do first about the project's own derives, if they were not run.
pub fn macros(imported: &Imported, checked: &[Checked]) -> Option<String> {
    let own = &imported.own_macros;
    if own.derives.is_empty() {
        return None;
    }
    let names: Vec<String> = (own.derives.iter().take(6))
        .map(|name| format!("`{name}`"))
        .collect();
    let more = own.derives.len() - names.len();
    let more = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    let from: usize = (imported.packages.iter().zip(checked))
        .map(|(package, checked)| {
            if own.dirs.contains(&package.rust) {
                return checked.errors.len();
            }
            let ours = checked.errors.iter().filter(|error| of_macro(own, error));
            ours.count()
        })
        .sum();
    let all: usize = checked.iter().map(|checked| checked.errors.len()).sum();
    let errors = match (all, from) {
        (0, _) | (_, 0) => String::new(),
        _ => format!(", which at least {from} of the {all} errors come from"),
    };
    let end = if own.derives.len() == 1 { "" } else { "s" };
    Some(format!(
        "import again with `--run-macros`: it runs the project's own derive{end} {}{more}\
         {errors}. That runs code of the project",
        names.join(", ")
    ))
}

/// Whether `error` is there because a derive of the project did not run.
fn of_macro(own: &shiba_rsimport::OwnMacros, error: &Problem) -> bool {
    let has = |name: &str| own.derives.contains(name) || own.helpers.contains(name);
    let lacks = ["no associated ", "no method ", "no field "];
    has(&error.word)
        || quoted(&error.message).any(has)
        || lacks.iter().any(|start| error.message.starts_with(start))
            && quoted(&error.message).skip(1).any(|ty| {
                let ty = ty.trim_start_matches(['&', '*']);
                let ty = ty.split('<').next().unwrap_or(ty);
                own.types.contains(ty.rsplit("::").next().unwrap_or(ty))
            })
}

/// Where findings are in the new files.
pub struct Places<'a> {
    /// By Rust file, its first shiba file.
    files: HashMap<&'a Path, &'a Source>,
    /// By shiba file.
    outs: HashMap<&'a Path, &'a Source>,
    /// By shiba file, its lines and whether it holds other modules.
    texts: HashMap<&'a Path, (Vec<String>, bool)>,
    /// By shiba file and name, the lines its functions start in, from 0.
    starts: HashMap<&'a Path, HashMap<String, Vec<usize>>>,
    /// By shiba file and first line, the functions asked for.
    bodies: RefCell<HashMap<(&'a Path, usize), Body>>,
}

/// The words of a function's lines, each counted from its first.
#[derive(Default)]
struct Body {
    /// How many words each line has.
    sizes: Vec<usize>,
    /// By word, the lines that have it.
    lines: HashMap<String, Vec<usize>>,
    /// By line of Rust, the lines that are most like it.
    alike: HashMap<String, Vec<usize>>,
}

impl Body {
    fn new(lines: &[String]) -> Body {
        let mut body = Body::default();
        for (at, line) in lines.iter().enumerate() {
            let words = shiba_rsimport::words(line);
            body.sizes.push(words.len());
            for word in words {
                body.lines.entry(word).or_default().push(at);
            }
        }
        body
    }

    /// The lines with most of the words of `code`, then fewest others.
    fn alike(&mut self, code: &str) -> &[usize] {
        if !self.alike.contains_key(code) {
            let wanted = shiba_rsimport::words(code);
            let mut shared = vec![0; self.sizes.len()];
            for at in wanted
                .iter()
                .filter_map(|word| self.lines.get(word))
                .flatten()
            {
                shared[*at] += 1;
            }
            let score = |at: usize| (shared[at], std::cmp::Reverse(self.sizes[at] - shared[at]));
            let all = 0..self.sizes.len();
            let best = (all.clone().map(score).max())
                .filter(|best| best.0 * 2 >= wanted.len() && best.0 > 0);
            let same = all.filter(|at| Some(score(*at)) == best).collect();
            self.alike.insert(code.to_string(), same);
        }
        &self.alike[code]
    }
}

impl<'a> Places<'a> {
    pub fn new(dest: &Path, imported: &'a Imported) -> Places<'a> {
        let wanted: BTreeSet<&Path> = (imported.findings.iter())
            .map(|found| found.file.as_path())
            .collect();
        let mut files = HashMap::new();
        let mut texts: HashMap<&Path, (Vec<String>, bool)> = HashMap::new();
        let sources = || {
            (imported.packages.iter())
                .flat_map(|package| package.sources.iter().map(move |source| (package, source)))
        };
        // A file that is a build script too is told of as the other.
        let (scripts, others): (Vec<_>, Vec<_>) = sources()
            .filter(|(_, source)| !source.generated && wanted.contains(source.rust.as_path()))
            .partition(|(package, source)| is_script(package, source));
        for (_, source) in others.into_iter().chain(scripts) {
            files.entry(source.rust.as_path()).or_insert(source);
            texts.entry(source.out.as_path()).or_insert_with(|| {
                let text = std::fs::read_to_string(dest.join(&source.out)).unwrap_or_default();
                (text.lines().map(str::to_string).collect(), false)
            });
        }
        for (_, source) in sources().filter(|(_, source)| source.inlined) {
            if let Some((_, holds)) = texts.get_mut(source.out.as_path()) {
                *holds = true;
            }
        }
        let mut starts: HashMap<&Path, HashMap<String, Vec<usize>>> = HashMap::new();
        for (out, (lines, _)) in &texts {
            let names = starts.entry(*out).or_default();
            for (at, line) in lines.iter().enumerate() {
                let Some((before, name)) = line.split_once("fn ") else {
                    continue;
                };
                let name = name.strip_prefix("r#").unwrap_or(name);
                if let Some(end) = name.find(['(', '<']).filter(|_| !before.contains("//")) {
                    names.entry(name[..end].to_string()).or_default().push(at);
                }
            }
        }
        let outs = sources().filter(|(_, source)| !source.inlined);
        Places {
            outs: outs.map(|(_, one)| (one.out.as_path(), one)).collect(),
            files,
            texts,
            starts,
            bodies: RefCell::default(),
        }
    }

    /// The shiba file of `found`, and the line when it is known: in the
    /// function of that name, the line that has its words.
    pub fn line(&self, found: &Finding) -> Option<(&'a Source, Option<usize>)> {
        if found.is_apart {
            return None;
        }
        if let Some((out, line)) = &found.at {
            return Some((*self.outs.get(out.as_path())?, Some(*line)));
        }
        let source = *self.files.get(found.file.as_path())?;
        Some((source, self.place(source, found)))
    }

    /// The lines of the function `found` is in, from 0.
    fn range(&self, source: &Source, found: &Finding) -> Option<std::ops::Range<usize>> {
        let within = found.within.as_ref()?;
        let (lines, holds) = self.texts.get(source.out.as_path())?;
        let names = self.starts.get(source.out.as_path())?;
        let mut starts = names.get(within.name.trim_start_matches("r#"))?.clone();
        if *holds {
            // Functions of other files are among them, so only a name that is
            // there once is sure.
            starts.truncate(usize::from(starts.len() == 1));
        } else {
            starts = starts.get(within.nth).copied().into_iter().collect();
        }
        let start = *starts.first()?;
        let indent = |line: &str| line.len() - line.trim_start().len();
        let depth = indent(&lines[start]);
        let end = (lines[start + 1..].iter())
            .position(|line| line.trim_start().starts_with('}') && indent(line) <= depth)
            .map_or(lines.len(), |rows| start + 1 + rows);
        Some(start..end)
    }

    /// The lines of the function `found` is in, and how many come before.
    pub fn function(&self, source: &Source, found: &Finding) -> Option<(&[String], usize)> {
        let lines = self.range(source, found)?;
        let (texts, _) = self.texts.get(source.out.as_path())?;
        Some((&texts[lines.clone()], lines.start))
    }

    fn place(&self, source: &'a Source, found: &Finding) -> Option<usize> {
        let within = found.within.as_ref()?;
        let (lines, start) = self.function(source, found)?;
        let mut bodies = self.bodies.borrow_mut();
        let body =
            (bodies.entry((source.out.as_path(), start))).or_insert_with(|| Body::new(lines));
        let at = body.alike(&within.code).get(within.same)?;
        Some(start + at + 1)
    }

    /// One line for each different text, with its places.
    fn lines(&self, found: &[&Finding], most: usize) -> Vec<String> {
        let mut texts: Vec<(&str, Vec<String>)> = Vec::new();
        // Of these there are many, so the new place says enough.
        let brief = |finding: &Finding| shiba_rsimport::is_general(&finding.text);
        let mut index: HashMap<&str, usize> = HashMap::new();
        for finding in found {
            let rust = place_of(&finding.file);
            let line = finding.line;
            let place = match self.line(finding) {
                _ if rust.is_empty() => String::new(),
                Some((source, at)) => {
                    let out = place_of(&source.out);
                    // An inlined module's lines are another file's.
                    let from = if source.inlined {
                        format!("`{rust}` {line}")
                    } else {
                        line.to_string()
                    };
                    match at {
                        _ if line == 0 && finding.at.is_none() => format!("`{out}`"),
                        Some(at) if line == 0 || brief(finding) => format!("`{out}:{at}`"),
                        Some(at) => format!("`{out}:{at}` (Rust {from})"),
                        None => format!("`{out}` (Rust {from})"),
                    }
                }
                None if line == 0 => match &finding.at {
                    Some((out, at)) => format!("`{}:{at}`", place_of(out)),
                    None => format!("`{rust}` (Rust)"),
                },
                None => format!("`{rust}:{line}` (Rust)"),
            };
            let at = *index.entry(&finding.text).or_insert_with(|| {
                texts.push((&finding.text, Vec::new()));
                texts.len() - 1
            });
            texts[at].1.push(place);
        }
        texts
            .into_iter()
            .map(|(text, places)| {
                let more = places.len().saturating_sub(most);
                if places.iter().all(String::is_empty) {
                    return format!("- {text}");
                }
                let mut line = format!("- {text}: {}", places[..places.len() - more].join(", "));
                if more > 0 {
                    let _ = write!(line, " and {more} more, in `{REST}`");
                }
                line
            })
            .collect()
    }

    /// The lines that name only some of their places, whole.
    fn cut(&self, found: &[&Finding], most: usize) -> Vec<String> {
        let short = self.lines(found, most);
        let whole = self.lines(found, usize::MAX);
        (short.iter().zip(whole))
            .filter(|(short, whole)| *short != whole)
            .map(|(_, whole)| whole)
            .collect()
    }
}

/// How many places a line of `PORT.md` names.
const PLACES: usize = 8;

/// The same for what may be true of much of the code.
const FEW: usize = 3;

/// `line` with each file named once for the places in it that follow each other:
/// `` `a.shiba:3`, 7 ``.
fn by_file(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut last = "";
    for (at, piece) in line.split(", ").enumerate() {
        let place = piece.rsplit(' ').next().and_then(|one| {
            let (file, line) = one.strip_prefix('`')?.strip_suffix('`')?.rsplit_once(':')?;
            line.parse::<usize>().ok().map(|_| (file, line))
        });
        if at > 0 {
            out.push_str(", ");
        }
        match place {
            Some((file, line)) if file == last && piece.starts_with('`') => out.push_str(line),
            _ => out.push_str(piece),
        }
        last = place.map_or("", |(file, _)| file);
    }
    out
}

/// The line on integers that nothing gives a type, and the same with every place if that has
/// more. `None` when the check knows that there is none.
fn literals(
    dest: &Path,
    imported: &Imported,
    checked: Option<&[Checked]>,
) -> Option<(String, Option<String>)> {
    let found: BTreeSet<&(PathBuf, usize)> = (checked.iter().flat_map(|checked| *checked))
        .flat_map(|checked| &checked.defaulted)
        .collect();
    let mut unsure = (imported.packages.iter().enumerate()).filter(|(at, _)| {
        // What the check did not reach.
        let whole = checked.map(|checked| &checked[*at]).is_some_and(|checked| {
            checked.errors.is_empty()
                && checked.failed.is_none()
                && checked.programs.iter().all(|(_, count)| count.is_ok())
                && checked.in_tests.is_some()
        });
        !whole
    });
    let sources = || {
        imported
            .packages
            .iter()
            .flat_map(|package| &package.sources)
    };
    let unseen = || {
        sources().any(|source| {
            let text = std::fs::read_to_string(dest.join(&source.out)).unwrap_or_default();
            text.contains("cfg(") && text.replace("cfg(test)", "").contains("cfg(")
        })
    };
    if found.is_empty() {
        let any = unsure.next().is_some() || unseen();
        return any.then(|| (format!("- {LITERAL}"), None));
    }
    let rest = if unsure.next().is_some() || unseen() {
        "; there may be more in what the check did not reach"
    } else {
        ""
    };
    let place = |(file, line): &&(PathBuf, usize)| format!("`{}:{line}`", place_of(file));
    let all = |most: usize| {
        let places: Vec<String> = found.iter().take(most).map(place).collect();
        format!("- {LITERAL}: {}", places.join(", "))
    };
    if found.len() <= FEW {
        return Some((all(FEW) + rest, None));
    }
    let short = format!(
        "{} and {} more, in `{REST}`{rest}",
        all(FEW),
        found.len() - FEW
    );
    Some((short, Some(all(usize::MAX))))
}

/// The outside crates with their errors, how they are used and whether only tests do, the ones
/// with most errors first.
fn outside<'a>(
    imported: &'a Imported,
    causes: Option<&[(Cause, Vec<&Problem>)]>,
) -> Vec<(usize, &'a str, (CrateUse, bool))> {
    let mut used: BTreeMap<&str, (CrateUse, bool)> = BTreeMap::new();
    // Shiba has no macros, so what a crate of macros uses has nothing to be replaced by.
    for package in imported.packages.iter().filter(|package| !package.macros) {
        for dep in &package.unmapped {
            let (_, dev) = used
                .entry(&dep.name)
                .or_insert_with(|| (CrateUse::default(), true));
            *dev &= dep.dev;
        }
        for (name, new) in &package.crates {
            let (all, _) = used.entry(name).or_default();
            for (item, times) in &new.items {
                *all.items.entry(item.clone()).or_default() += times;
            }
            for (item, times) in &new.dropped {
                *all.dropped.entry(item.clone()).or_default() += times;
            }
            all.files.extend(new.files.iter().cloned());
        }
    }
    let failing = |name: &str| {
        let wanted = Cause::Crate(name.to_string());
        (causes.iter().copied().flatten())
            .find(|(cause, _)| *cause == wanted)
            .map_or(0, |(_, all)| all.len())
    };
    let mut used: Vec<_> = used
        .into_iter()
        .map(|(name, data)| (failing(name), name, data))
        .collect();
    // A dropped attribute is work too, and no error shows it.
    used.sort_by_key(|(errors, _, (used, _))| {
        let sum = |counts: &BTreeMap<String, usize>| counts.values().sum::<usize>();
        std::cmp::Reverse((errors + sum(&used.dropped), sum(&used.items)))
    });
    used
}

/// Whether nothing is left to do for a crate once what was used of it is dropped.
fn is_dropped(name: &str, used: &CrateUse) -> bool {
    let drops = |entry: &shiba_rsimport::Entry| {
        let mut all = used.items.keys().chain(used.dropped.keys());
        entry.package.is_none()
            && entry.advice.is_none()
            && !used.dropped.is_empty()
            && all.all(|item| entry.drop.contains(item))
    };
    shiba_rsimport::table().get(name).is_some_and(drops)
}

/// The outside crates that the code uses and nothing here replaces, or not all of it.
pub fn undecided<'a>(imported: &'a Imported, causes: &[(Cause, Vec<&Problem>)]) -> Vec<&'a str> {
    let provided = |name: &str| {
        let mut all = imported.packages.iter();
        all.any(|package| package.provided.contains_key(name))
    };
    (outside(imported, Some(causes)).into_iter())
        .filter(|(errors, name, (used, _))| {
            let entry = shiba_rsimport::table().get(*name);
            let replaced = provided(name) || entry.is_some_and(|entry| entry.to.is_some());
            let is_used = !used.items.is_empty() || !used.dropped.is_empty();
            *errors > 0 || !replaced && is_used && !is_dropped(name, used)
        })
        .map(|(_, name, _)| name)
        .collect()
}

fn decisions(
    imported: &Imported,
    causes: Option<&[(Cause, Vec<&Problem>)]>,
    std: Option<&Path>,
) -> Section {
    let provided: BTreeMap<&String, &String> = (imported.packages.iter())
        .flat_map(|package| &package.provided)
        .collect();
    let mut lines = Vec::new();
    let mut unused = Vec::new();
    for (errors, name, (used, dev)) in outside(imported, causes) {
        let entry = shiba_rsimport::table().get(name);
        let stand_in = provided.get(&name.to_string());
        if errors == 0 && (stand_in.is_some() || is_dropped(name, &used)) {
            continue;
        }
        if errors == 0 && used.items.is_empty() && used.dropped.is_empty() {
            unused.push(format!("`{}`", shown(name)));
            continue;
        }
        let times: usize = used.items.values().sum();
        let mut line = format!("- **`{}`**", shown(name));
        if dev {
            line.push_str(" (tests)");
        }
        let files = used.files.len();
        line.push_str(": ");
        if causes.is_some() {
            let _ = write!(line, "{errors} errors, ");
        }
        let _ = write!(line, "{times} uses in {files} files");
        if errors > 0 || entry.is_none_or(|entry| entry.to.is_none()) {
            let items = used
                .items
                .iter()
                .map(|(item, times)| (item.as_str(), *times));
            let items = ranked(items, 8);
            if !items.is_empty() {
                let _ = write!(line, ": {items}");
            }
        }
        line.push('.');
        if !used.dropped.is_empty() {
            let dropped = used
                .dropped
                .iter()
                .map(|(item, times)| (item.as_str(), *times));
            let _ = write!(
                line,
                " Attributes and derives dropped: {}.",
                ranked(dropped, 5)
            );
        }
        if let Some(stand_in) = stand_in {
            let _ = write!(
                line,
                " The package `{stand_in}` stands in for it; what it lacks is an error: `shibac api {stand_in}`."
            );
            lines.push(line);
            continue;
        }
        match entry {
            None => line.push_str(
                " No replacement is known: `shibac api --search <word>`, or write what is used.",
            ),
            Some(entry) => {
                if let Some(package) = &entry.package {
                    let _ = write!(line, " Use the package `{package}`: `shibac add {package}`, `shibac api {package}`.");
                }
                if let Some(advice) = &entry.advice {
                    let mut chars = advice.chars();
                    let first = chars.next().map(|ch| ch.to_ascii_uppercase());
                    let _ = write!(line, " {}{}.", first.unwrap_or_default(), chars.as_str());
                }
                for (item, change) in &entry.changed {
                    if let Some(times) = used.items.get(item) {
                        let _ = write!(line, " `{item}` ({times} uses) {}.", change.text);
                    }
                }
                for item in &entry.api {
                    let report = tools::api_std(std.map(Path::to_path_buf), item, false, None);
                    let text = report.text.unwrap_or_default();
                    let functions = text.lines().filter(|line| !line.starts_with("pub field"));
                    for signature in functions.take(8) {
                        let _ = write!(line, "\n  - `{signature}`");
                    }
                }
            }
        }
        lines.push(line);
    }
    if !unused.is_empty() {
        lines.push(format!(
            "- In `Cargo.toml` and not named in the code: {}.",
            unused.join(", ")
        ));
    }
    Section {
        title: "Decisions",
        intro: if causes.is_some() {
            "Outside crates. Settle these before the errors: many errors go with them."
        } else {
            "Outside crates."
        }
        .to_string(),
        lines,
        limit: 5632,
        ordered: true,
        nested: true,
        ..Section::default()
    }
}

/// The files with errors, those that use no other first.
fn work(imported: &Imported, checked: &[Checked]) -> Section {
    let mut lines = Vec::new();
    for at in order(&imported.packages) {
        let package = &imported.packages[at];
        let mut counts: BTreeMap<&Path, usize> = BTreeMap::new();
        for problem in &checked[at].errors {
            *counts.entry(&problem.file).or_default() += 1;
        }
        if counts.is_empty() {
            continue;
        }
        let mut files: Vec<&Path> = package
            .sources
            .iter()
            .map(|source| source.out.as_path())
            .collect();
        files.sort_unstable();
        files.dedup();
        let index: HashMap<&Path, usize> = files
            .iter()
            .enumerate()
            .map(|(at, file)| (*file, at))
            .collect();
        let mut edges = vec![BTreeSet::new(); files.len()];
        for source in &package.sources {
            let uses = source
                .uses
                .iter()
                .filter_map(|file| index.get(file.as_path()));
            edges[index[source.out.as_path()]].extend(uses);
        }
        lines.push(format!("- `{}`:", code(&dir_name(package), 200)));
        let show = |file: &Path| {
            let own = file.strip_prefix(&package.dir).unwrap_or(file);
            counts
                .get(file)
                .map(|count| format!("`{}` {count}", place_of(own)))
        };
        let mut plain: Vec<String> = Vec::new();
        for group in leaves_first(&edges) {
            let group = untangled(&group, &edges);
            let shown: Vec<String> = group.iter().filter_map(|at| show(files[*at])).collect();
            if shown.len() < 2 {
                plain.extend(shown);
                continue;
            }
            if !plain.is_empty() {
                lines.extend(
                    plain
                        .chunks(8)
                        .map(|some| format!("  - {}", some.join(", "))),
                );
                plain.clear();
            }
            for (at, some) in shown.chunks(8).enumerate() {
                let title = if at == 0 {
                    "these use each other: "
                } else {
                    "and with those: "
                };
                lines.push(format!("  - {title}{}", some.join(", ")));
            }
        }
        lines.extend(
            plain
                .chunks(8)
                .map(|some| format!("  - {}", some.join(", "))),
        );
    }
    Section {
        title: "Order of work",
        intro: "Files with errors and how many, what the others use first. `shibac check \
                --error-limit 0 --only src/<file>` shows one file's; those of a package's \
                second program show once the first has none."
            .to_string(),
        lines,
        limit: 2560,
        ordered: true,
        ..Section::default()
    }
}

const NOT_QUOTED: &str = " A build script made some of the code on this computer, so no error \
                          here quotes any: `shibac check` shows the rest of each.";

fn errors(causes: &[(Cause, Vec<&Problem>)], made: bool) -> Section {
    let mut lines = Vec::new();
    for (cause, problems) in causes {
        let count = problems.len();
        let mut line = match cause {
            Cause::Crate(name) => format!("- **{count}** from the crate `{}`", shown(name)),
            Cause::Follows => format!(
                "- **{count}** where a type is not known, mostly because of another error: fix the others first."
            ),
            Cause::Other(code, text) if text.contains('…') && !text.starts_with("cannot find") => {
                format!("- **{count}** `{code}` like: {}", message(problems[0]))
            }
            Cause::Other(code, text) => {
                // All have the same text, or it names nothing.
                let same = problems.iter().find(|problem| problem.message == *text);
                let text = same.map_or_else(|| plain_line(text), |problem| message(problem));
                format!("- **{count}** `{code}` {text}")
            }
        };
        if *cause != Cause::Follows {
            let first = problems[0];
            if matches!(cause, Cause::Crate(_)) || first.message.starts_with("cannot find `") {
                let names = problems.iter().filter_map(|problem| {
                    if problem.code == "E0013" {
                        Some(problem.makro.as_str())
                    } else {
                        quoted(&problem.message).next()
                    }
                });
                let _ = write!(line, ": {}", ranked(names.map(|name| (name, 1)), 8));
            } else if !made {
                let _ = write!(line, ", as in `{}`", code(&first.source, 90));
            }
            let _ = write!(line, "; {}", sites(problems));
        }
        lines.push(line);
    }
    Section {
        title: "Causes",
        intro: format!(
            "Errors by cause. `shibac explain E0715` explains a code; `shibac check \
             --error-limit 0 --diag json | grep E0715` shows the rest of them.{}",
            if made { NOT_QUOTED } else { "" }
        ),
        lines,
        limit: usize::MAX,
        weights: causes.iter().map(|(_, problems)| problems.len()).collect(),
        rest: Some("`shibac check` shows them"),
        ..Section::default()
    }
}

fn changed(imported: &Imported, checked: &[Checked]) -> Section {
    let mut lines = Vec::new();
    for (at, package) in imported.packages.iter().enumerate() {
        let mut rules: Vec<String> = (package.rules.iter())
            .map(|(rule, times)| {
                // `R4` and the like are the rule names of docs/design/importer.md §5.4.
                let name = rule.split_once(' ').map_or(*rule, |(_, name)| name);
                format!("{name} {times}")
            })
            .collect();
        if let Some(fixes) = checked
            .get(at)
            .map(|checked| checked.fixes)
            .filter(|fixes| *fixes > 0)
        {
            rules.push(format!("`shibac fix` {fixes}"));
        }
        lines.push(format!(
            "- `{}`: {}; functions compared {}, skipped {}; files formatted {}",
            package.name,
            if rules.is_empty() {
                "nothing".to_string()
            } else {
                rules.join(", ")
            },
            package.compared,
            package.skipped,
            package.formatted
        ));
        for (name, stand_in) in &package.provided {
            lines.push(match shiba_rsimport::table().get(name) {
                Some(entry) if entry.beside.is_some() => {
                    let std = entry.to.as_deref().unwrap_or("std");
                    format!("  - `{name}` is now `{std}`, and the bundled package `{stand_in}` has what that lacks")
                }
                _ => format!(
                    "  - `{name}` is now the bundled package `{stand_in}`, with the same paths"
                ),
            });
        }
    }
    Section {
        title: "What the importer changed",
        intro: "Each function was then read by Rust's parser and by shiba's, and compared; one \
                with a syntax error was skipped."
            .to_string(),
        lines,
        limit: 2048,
        ..Section::default()
    }
}

/// What shiba lacks, as far as its own errors tell.
fn gaps(checked: &[Checked]) -> Section {
    let mut std: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut compiler: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut lines = Vec::new();
    for checked in checked {
        if let Some(why) = checked
            .failed
            .as_ref()
            .filter(|why| why.contains("crashed"))
        {
            lines.push(format!("- {why}; `shibac check` shows where"));
        }
        for problem in &checked.errors {
            let lists =
                quoted(&problem.note).find_map(|text| text.strip_prefix("shibac api std::"));
            // A method of what an `Arc` holds says nothing of `Arc`.
            let lists =
                lists.filter(|owner| !matches!(*owner, "sync::Arc" | "rc::Rc" | "boxed::Box"));
            if let (Some(owner), true) = (lists, problem.message.starts_with("no method `")) {
                std.entry(owner)
                    .or_default()
                    .extend(quoted(&problem.message).next());
            } else if problem.note.contains("gap in the compiler") {
                let site = format!("`{}:{}`", place_of(&problem.file), problem.line);
                compiler.entry(message(problem)).or_default().push(site);
            }
        }
    }
    for (message, sites) in compiler {
        let more = sites.len().saturating_sub(5);
        let mut line = format!("- {message}: {}", sites[..sites.len() - more].join(", "));
        if more > 0 {
            let _ = write!(line, " and {more} more");
        }
        lines.push(line);
    }
    let mut std: Vec<_> = std.into_iter().collect();
    std.sort_by_key(|(_, names)| std::cmp::Reverse(names.len()));
    for (owner, names) in std {
        let names = ranked(names.into_iter().map(|name| (name, 1)), 8);
        lines.push(format!("- `std::{owner}` has no {names}"));
    }
    Section {
        title: "Compiler and std gaps",
        intro: "Not faults of the program, unless a method was called on the wrong type."
            .to_string(),
        lines,
        limit: 2048,
        ..Section::default()
    }
}

/// How to compare the tests, where that was not asked for.
pub const RUN_TESTS: &str = "`shibac import --run-tests` also runs the tests in Rust and in shiba \
     and lists the differences; it runs code of the project";

fn compared(ran: &Results) -> Section {
    Section {
        title: "Tests in Rust and in shiba",
        intro: "What the Rust tests do is right. A test that failed was run again alone \
                there."
            .to_string(),
        lines: ran.lines.clone(),
        limit: 3072,
        ..Section::default()
    }
}

fn tests(imported: &Imported, ran: bool) -> Section {
    let with: Vec<String> = (imported.packages.iter())
        .filter(|package| package.tests > 0)
        .map(|package| format!("`{}` {}", shown(&dir_name(package)), package.tests))
        .collect();
    let first = "- When no package has an error: `shibac test`.".to_string();
    let counts = with.chunks(6).enumerate().map(|(at, some)| {
        let title = if at == 0 { "Tests: " } else { "" };
        format!("- {title}{}", some.join(", "))
    });
    let how = (!ran && !with.is_empty()).then(|| format!("- {RUN_TESTS}."));
    let lines = (std::iter::once(first).chain(counts).chain(how)).collect();
    Section {
        title: "Last step: tests",
        intro: String::new(),
        lines,
        limit: 512,
        ..Section::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_name_a_file_once() {
        for (line, wanted) in [
            (
                "- a, `b`: `a.shiba:1`, `a.shiba:22`, `b.shiba:3`, `b.shiba:4`",
                "- a, `b`: `a.shiba:1`, 22, `b.shiba:3`, 4",
            ),
            (
                "- a: `a.shiba:1`, `a.shiba:2` (Rust 9), `a.shiba:3`, `a.shiba`",
                "- a: `a.shiba:1`, `a.shiba:2` (Rust 9), `a.shiba:3`, `a.shiba`",
            ),
        ] {
            assert_eq!(super::by_file(line), wanted);
        }
    }

    #[test]
    fn a_file_reaches_what_uses_its_package() {
        let file = |name: &str| BTreeSet::from([PathBuf::from(name)]);
        let mut needs = Needs {
            all: vec![BTreeSet::new(), BTreeSet::from([0]), BTreeSet::new()],
            owners: HashMap::from(
                [("a", 0), ("b", 1), ("c", 2)].map(|(file, at)| (file.into(), at)),
            ),
            any: BTreeSet::new(),
        };
        assert_eq!(needs.reached(&file("a")), BTreeSet::from([0, 1]));
        assert_eq!(needs.reached(&file("b")), BTreeSet::from([1]));
        assert_eq!(needs.reached(&file("other")), BTreeSet::from([0, 1, 2]));
        needs.any.insert(2);
        assert_eq!(needs.reached(&file("b")), BTreeSet::from([1, 2]));
        assert!(needs.reached(&BTreeSet::new()).is_empty());
    }
}
