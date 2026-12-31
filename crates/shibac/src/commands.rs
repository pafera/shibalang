//! The commands that build, run and report on a package.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitStatus, Stdio};

use serde_json::{json, Value};
use shiba_driver::Emit;
use shiba_pkg::MANIFEST;

use crate::cli::Globals;
use crate::context::Context;
use crate::report::{Report, Status};
use crate::resources;

/// The hello world every new program starts as.
const MAIN: &str = "fn main() {\n    println(\"hello, world\")\n}\n";

/// The library every `new --lib` package starts as.
const LIB: &str = "pub fn answer() -> i32 {\n    42\n}\n";

const GITIGNORE: &str = "/target\n";

/// `shibac new`.
pub fn new(name: &str, lib: bool, agent_files: bool) -> Report {
    let dir = PathBuf::from(name);
    if dir.exists() {
        return Report::usage(format!("`{name}` already exists"));
    }
    let Some(package) = dir.file_name().and_then(|name| name.to_str()) else {
        return Report::usage(format!("`{name}` is not a directory name"));
    };
    match package_name(package) {
        Ok(found) => {
            let mut report = scaffold(&dir, &found, lib, agent_files);
            if found != package {
                if let Some(text) = &mut report.text {
                    text.push_str(&format!(
                        "the package is named `{found}`, not `{package}`\n"
                    ));
                }
            }
            report
        }
        Err(why) => Report::usage(why),
    }
}

/// `shibac init`.
pub fn init(agent_files: bool) -> Report {
    let Ok(cwd) = std::env::current_dir() else {
        return Report::internal("the working directory");
    };
    if cwd.join(MANIFEST).is_file() {
        return Report::usage(format!("`{}` already has a `{MANIFEST}`", cwd.display()));
    }
    let dir = cwd
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("app");
    match package_name(dir) {
        Ok(package) => scaffold(&cwd, &package, false, agent_files),
        Err(why) => Report::usage(why),
    }
}

/// `shibac build`.
/// `shibac build [--lib-type bin|lib|staticlib|cdylib]`.
pub fn build(ctx: &Context, lib_type: Option<&str>, bin: Option<&str>, sizes: bool) -> Report {
    let emit = match lib_type {
        None => ctx.globals.emit_or(Emit::Exe),
        Some(name) => match lib_type_of(name) {
            Some(emit) => emit,
            None => {
                return Report::usage(format!(
                    "`{name}` is not a library type: use `bin`, `lib`, `staticlib` or `cdylib`"
                ))
            }
        },
    };
    if let Err(report) = resources::check_windows(ctx) {
        return report;
    }
    // Every program the package has: its own, then each `[[bin]]`; `--bin`
    // names one. Anything but an executable is the package itself.
    let targets = if emit == Emit::Exe || bin.is_some() {
        match programs(ctx, bin) {
            Ok(targets) => targets,
            Err(report) => return report,
        }
    } else {
        vec![None]
    };
    // With no `src/main.shiba`, the package's own target is its
    // library, as `cargo build` builds a lib crate's rlib.
    let src = ctx.root.join("src");
    let lib_only = lib_type.is_none()
        && ctx.globals.emit.is_none()
        && ctx.script.is_none()
        && !src.join("main.shiba").is_file()
        && src.join("lib.shiba").is_file();
    let beside = if emit == Emit::Exe && !lib_only {
        match resources::plan(ctx) {
            Ok(plan) => plan,
            Err(report) => return report,
        }
    } else {
        Vec::new()
    };
    let _building = (emit != Emit::Check).then(|| crate::target_lock::hold(&ctx.out_dir));
    let reports = programs_in_parallel(ctx, targets, |ctx, last| {
        let emit = if lib_only && ctx.bin.borrow().is_none() {
            Emit::Object
        } else {
            emit
        };
        if last {
            build_one(ctx, emit)
        } else {
            build_one_of(ctx, emit)
        }
    });
    let mut built: Option<Report> = None;
    for report in reports {
        let failed = report.status != Status::Ok;
        built = Some(match built {
            None => report,
            Some(mut all) => {
                all.status = report.status;
                merge_diagnostics(&mut all, report.diagnostics, report.sources);
                all.artifacts.extend(report.artifacts);
                all.output = report.output;
                if let (Some(text), Some(more)) = (&mut all.text, &report.text) {
                    text.push_str(more);
                }
                if let Some(path) = report.data.get("path") {
                    let first = all.data["path"].clone();
                    let paths = all.data["paths"].as_array().cloned().unwrap_or(vec![first]);
                    all.data["paths"] = paths.into_iter().chain([path.clone()]).collect();
                }
                all
            }
        });
        if failed {
            break;
        }
    }
    let mut report = built.unwrap_or_else(|| Report::usage("the package has no program to build"));
    put_beside(ctx, &beside, &mut report);
    // Measured after the link, because the objects are what it reads and
    // a failed build has none worth measuring.
    if sizes && report.status == Status::Ok {
        report_sizes(ctx, &mut report);
    }
    report
}

/// Append the `--sizes` tables to a finished build's report.
///
/// Reads the codegen-unit objects the split backend wrote beside each artifact
/// — the linked binary is stripped on macOS, so the objects are the only
/// place a function's extent survives.
fn report_sizes(ctx: &Context, report: &mut Report) {
    // One measurement per object set, not per artifact: a package with several
    // programs writes several artifacts into the same directory, and counting
    // that directory once per artifact doubles every number.
    let mut sets: Vec<Vec<std::path::PathBuf>> = Vec::new();
    for artifact in &report.artifacts {
        let path = std::path::Path::new(artifact);
        let Some(dir) = path.parent() else { continue };
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let objects = crate::sizes::objects_for(dir, name);
        if objects.is_empty() || sets.contains(&objects) {
            continue;
        }
        sets.push(objects);
    }
    // A build that only relinked a warm cache reports no artifact — nothing was
    // written this run — but the objects are still there, so look where a build
    // of this profile puts them.
    if sets.is_empty() {
        let profile = if ctx.globals.release {
            "release"
        } else {
            "debug"
        };
        let dir = ctx.target_dir.join("shiba").join(profile);
        let objects = crate::sizes::objects_for(&dir, "");
        if !objects.is_empty() {
            sets.push(objects);
        }
    }
    if sets.is_empty() {
        report
            .note
            .push_str("build --sizes: no codegen-unit objects found beside the artifact\n");
        return;
    }
    let mut sizes = crate::sizes::measure_all(&sets);
    sizes
        .functions
        .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    sizes.functions.truncate(30);
    sizes
        .generics
        .sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    sizes.generics.truncate(30);
    report.data = crate::sizes::to_json(&sizes);
    report.text = Some(crate::sizes::render(&sizes));
}

/// Stack for a program's build thread, as the compiler's own.
pub(crate) const PROGRAM_STACK: usize = 256 << 20;

/// Run `work` for each program, in order for one and on a thread each
/// for several (`last` marks the final one). Reports come back in program
/// order up to and including the first that failed, as a sequential build
/// gives them; later programs' reports are dropped.
fn programs_in_parallel(
    ctx: &Context,
    targets: Vec<Option<shiba_pkg::BinTarget>>,
    work: impl Fn(&Context, bool) -> Report + Sync,
) -> Vec<Report> {
    let count = targets.len();
    if count < 2 {
        let mut reports = Vec::new();
        for target in targets {
            *ctx.bin.borrow_mut() = target;
            reports.push(work(ctx, true));
        }
        *ctx.bin.borrow_mut() = None;
        return reports;
    }
    // Once, before the threads: they find the lockfile current.
    if let Err(report) = ctx.sync_lock() {
        return vec![report];
    }
    // What a daemon kept is the package's own program's.
    let mut resident = ctx.resident.borrow_mut().take();
    let work = &work;
    let done: Vec<(Report, Option<shiba_driver::Resident>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = targets
            .into_iter()
            .enumerate()
            .map(|(index, target)| {
                let own = if target.is_none() {
                    resident.take()
                } else {
                    None
                };
                let fork = ctx.for_bin(target, own);
                std::thread::Builder::new()
                    .stack_size(PROGRAM_STACK)
                    .spawn_scoped(scope, move || {
                        let report = work(&fork, index + 1 == count);
                        let kept = fork.resident.borrow_mut().take();
                        (report, kept)
                    })
                    .expect("a program's build thread starts")
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    *ctx.resident.borrow_mut() = resident;
    let mut reports = Vec::new();
    let mut failed = false;
    for (report, kept) in done {
        if kept.is_some() {
            *ctx.resident.borrow_mut() = kept;
        }
        if !failed {
            failed = report.status != Status::Ok;
            reports.push(report);
        }
    }
    reports
}

/// Fold one more program's diagnostics into `all`, re-pointing the
/// earlier ones at its source map, and dropping a warning an earlier program
/// already reported at the same site (two bins share modules).
fn merge_diagnostics(
    all: &mut Report,
    diagnostics: Vec<shiba_diag::Diagnostic>,
    mut sources: shiba_span::SourceMap,
) {
    let mut ids: std::collections::HashMap<PathBuf, shiba_span::FileId> = sources
        .files()
        .iter()
        .enumerate()
        .map(|(id, file)| (file.path.clone(), shiba_span::FileId(id as u32)))
        .collect();
    let old = &all.sources;
    let mut remap = |span: &mut shiba_span::Span| {
        if span.is_dummy() || span.file.0 as usize >= old.files().len() {
            return;
        }
        let path = old.path(span.file).to_path_buf();
        span.file = *ids
            .entry(path.clone())
            .or_insert_with(|| sources.add_file(path, old.text(span.file).to_string()));
    };
    for diag in &mut all.diagnostics {
        diag.spans.iter_mut().for_each(|(span, _)| remap(span));
        diag.fixes.iter_mut().for_each(|fix| remap(&mut fix.span));
    }
    let site = |diag: &shiba_diag::Diagnostic| {
        let spans: Vec<_> = diag
            .spans
            .iter()
            .map(|(span, _)| (span.file, span.lo, span.hi))
            .collect();
        (diag.code.to_string(), diag.message.clone(), spans)
    };
    let seen: std::collections::HashSet<_> = all
        .diagnostics
        .iter()
        .filter(|diag| diag.severity == shiba_diag::Severity::Warning)
        .map(site)
        .collect();
    all.diagnostics
        .extend(diagnostics.into_iter().filter(|diag| {
            diag.severity != shiba_diag::Severity::Warning || !seen.contains(&site(diag))
        }));
    all.sources = sources;
}

/// Copy the root package's `[resources]` beside the programs that were built.
fn put_beside(ctx: &Context, beside: &[resources::Copy], report: &mut Report) {
    if report.status != Status::Ok {
        return;
    }
    if let Err(failed) = resources::copy(ctx, beside) {
        report.status = failed.status;
        // Not "built": the program lacks its files.
        report.text = None;
        merge_diagnostics(report, failed.diagnostics, failed.sources);
    }
}

/// Whether the package has a program of its own beside its `[[bin]]`s: a
/// `src/main.shiba`, a `src/lib.shiba`, a script, or no `[[bin]]` at all.
fn has_own_program(ctx: &Context) -> bool {
    ctx.script.is_some()
        || ctx.root_package().manifest.bins.is_empty()
        || ctx.root.join("src").join("main.shiba").is_file()
        || ctx.root.join("src").join("lib.shiba").is_file()
}

/// The programs `--bin` selects, or all of them: `None` is the package's own
/// (`src/main.shiba`, or a library), `Some` a `[[bin]]`.
#[allow(clippy::result_large_err)]
pub(crate) fn programs(
    ctx: &Context,
    bin: Option<&str>,
) -> Result<Vec<Option<shiba_pkg::BinTarget>>, Report> {
    let manifest = &ctx.root_package().manifest;
    let own = has_own_program(ctx);
    match bin {
        Some(name) if name == manifest.package.name && own => Ok(vec![None]),
        Some(name) => {
            if let Some(bin) = manifest.bins.iter().find(|bin| bin.name == name) {
                return Ok(vec![Some(bin.clone())]);
            }
            let names: Vec<&str> = manifest.bins.iter().map(|bin| bin.name.as_str()).collect();
            Err(Report::usage(format!(
                "`{name}` is not a `[[bin]]` of `{}`: it has {}",
                manifest.package.name,
                if names.is_empty() {
                    "none".to_string()
                } else {
                    names.join(", ")
                }
            )))
        }
        None => {
            let mut targets = Vec::new();
            if own {
                targets.push(None);
            }
            targets.extend(manifest.bins.iter().cloned().map(Some));
            Ok(targets)
        }
    }
}

/// [`build_one`] for a program that is not the command's last.
fn build_one_of(ctx: &Context, emit: Emit) -> Report {
    describe(ctx, ctx.compile(emit))
}

/// Build the program `ctx.bin` selects and say where it went.
fn build_one(ctx: &Context, emit: Emit) -> Report {
    describe(ctx, ctx.compile_last(emit))
}

fn describe(ctx: &Context, mut report: Report) -> Report {
    // `--emit ast|sir` already put the dump in `text`.
    if report.status == Status::Ok && report.text.is_none() {
        let package = &ctx.root_package().manifest.package;
        let profile = if ctx.globals.release {
            "release"
        } else {
            "debug"
        };
        // Where it went, relative to where the user stands: `find target/shiba`
        // once picked up a stale binary of the same name.
        let path = report.output.as_ref().map(|output| {
            let cwd = std::env::current_dir().unwrap_or_default();
            output
                .strip_prefix(&cwd)
                .unwrap_or(output)
                .display()
                .to_string()
        });
        let name = match ctx.bin.borrow().as_ref() {
            Some(bin) => bin.name.clone(),
            None => package.name.clone(),
        };
        let mut text = format!("built {name} v{} ({profile})", package.version);
        if let Some(path) = &path {
            text.push_str(&format!(" → {path}"));
        }
        text.push('\n');
        report.text = Some(text);
        report.data = json!({
            "package": package.name,
            "version": package.version.to_string(),
            "profile": profile,
            "path": path,
        });
    }
    report
}

/// `shibac check`.
pub fn check(ctx: &Context) -> Report {
    check_with(ctx, false)
}

/// Whether a file of the package under `root` holds test code (a
/// replay has no text to look at, so the record carries the answer).
///
/// The fallback for an older record reads the sources the report holds, which
/// a full check has and a replay has not — so a record without the field says
/// "no test code", which is the note's absence, never a wrong note.
fn has_test_code(report: &Report, root: &std::path::Path, recorded: Option<bool>) -> bool {
    if let Some(recorded) = recorded {
        return recorded;
    }
    report
        .sources
        .files()
        .iter()
        .any(|file| file.path.starts_with(root) && shiba_driver::holds_test_code(&file.text))
}

/// The shared parses, freed unless the process exits now.
fn drop_parses(ctx: &Context) {
    let parses = ctx.parses.borrow_mut().take();
    if ctx.exits_after() {
        std::mem::forget(parses);
    }
}

/// A `file` or `--only` prefix of `shibac check` that names no source file of
/// the package: a usage error rather than a silent clean check of nothing.
/// Matching is as [`only_under`] does it, from the working directory or the
/// package root; a file argument is a path, relative to the working directory.
pub fn missing_check_source(
    ctx: &Context,
    file: Option<&Path>,
    only: Option<&str>,
    cwd: &Path,
) -> Option<Report> {
    let (shown, _) = match (only, file) {
        (Some(only), _) => (only.to_string(), false),
        (None, Some(file)) => (file.display().to_string(), true),
        _ => return None,
    };
    if shown.is_empty() {
        return None;
    }
    // If the package's files cannot be listed, the check itself reports it.
    let source = ctx.root_files().ok()?;
    let slashed = |path: &Path| {
        if cfg!(windows) {
            path.to_string_lossy().replace('\\', "/")
        } else {
            path.to_string_lossy().into_owned()
        }
    };
    let prefix = slashed(Path::new(&shown));
    let prefix = prefix.trim_start_matches("./");
    let target = normalize(Path::new(&shown));
    let target = if target.is_absolute() {
        target
    } else {
        normalize(&cwd.join(&shown))
    };
    let matched = source.files.iter().any(|file| {
        let rel_cwd = file.path.strip_prefix(cwd).ok();
        let rel_root = file.path.strip_prefix(&ctx.root).ok();
        let named = [Some(file.path.as_path()), rel_cwd, rel_root]
            .into_iter()
            .flatten()
            .any(|path| slashed(path).starts_with(prefix));
        named || normalize(&file.path).starts_with(&target)
    });
    let name = &ctx.root_package().manifest.package.name;
    (!matched).then(|| {
        Report::usage(format!(
            "`{shown}` holds no source file of package `{name}`; run `shibac check` from its package"
        ))
    })
}

/// A `check` file argument that reaches the package at `root` only through a
/// symlink, as the package spells it; else as given.
pub fn unlinked(file: &Path, root: &Path, cwd: &Path) -> PathBuf {
    if !normalize(&cwd.join(file)).starts_with(root) {
        if let (Ok(real), Ok(real_root)) = (file.canonicalize(), root.canonicalize()) {
            if let Ok(inside) = real.strip_prefix(real_root) {
                return root.join(inside);
            }
        }
    }
    file.to_path_buf()
}

/// `path` with its `.` and `..` folded away, without touching the disk.
fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(part),
            },
            other => out.push(other),
        }
    }
    out
}

/// `shibac check`; `tests`: the test configuration too (the default; `--no-tests` skips).
pub fn check_with(ctx: &Context, tests: bool) -> Report {
    if let Err(report) = resources::check_windows(ctx) {
        return report;
    }
    // Each `[[bin]]` has a root file the package's own program never reads;
    // the package's own program, when it has one, is checked last (a
    // `[[bin]]`-only package has no root of its own, so checking it made every
    // module an orphan, E0403).
    let mut targets: Vec<_> = ctx
        .root_package()
        .manifest
        .bins
        .iter()
        .cloned()
        .map(Some)
        .collect();
    if has_own_program(ctx) {
        targets.push(None);
    }
    // The `cfg(test)` pass runs for *every* program, not only the last
    // — a `#[test]` in an earlier `[[bin]]` was never checked at all, so a
    // broken test in the first of two bins reported nothing. `targets` is
    // cloned here because the plain pass consumes it below.
    let test_targets: Vec<Option<shiba_pkg::BinTarget>> =
        if tests { targets.clone() } else { Vec::new() };
    // The parses the plain pass makes, for the `cfg(test)` pass to take
    // instead of making them again. It must exist *before* the plain pass, or
    // there is nothing in it to take. Only the tree is shared: `cfg(test)`
    // still filters, expands, resolves and globals its own program.
    let shared = tests.then(shiba_driver::ParseCache::new);
    ctx.parses.borrow_mut().clone_from(&shared);
    // With `--tests` the plain pass is NOT the last compile — the
    // `cfg(test)` pass follows it — so it must free its own session rather than
    // assume the process exits next. Peak was 5.7 GB with both passes' data
    // live; `--no-tests` alone peaks at 2.2 GB.
    let reports = programs_in_parallel(ctx, targets, |ctx, last| {
        if last && !tests {
            ctx.compile_last(Emit::Check)
        } else {
            ctx.compile(Emit::Check)
        }
    });
    // Every program is asked, not only the last one's sources, since a
    // `cfg(test)` item may sit in an earlier `[[bin]]`.
    let any_test_code = reports
        .iter()
        .any(|report| has_test_code(report, &ctx.root, report.test_code));
    // Whether the package has test code. The plain pass's sources hold every
    // file it read (a replay names the answer in `test_code` instead), but a
    // `*_tests.shiba` file is left out of that pass, so the package's file
    // list is asked for one. A pass that read nothing and named nothing (the
    // fast path) is not evidence of no test code, so the files are read here.
    let known = !reports.is_empty()
        && reports
            .iter()
            .all(|report| report.test_code.is_some() || !report.sources.files().is_empty());
    let holds_tests = |file: &shiba_driver::PackageFile| {
        file.is_test_only()
            || (!known
                && std::fs::read_to_string(&file.path)
                    .map_or(true, |text| shiba_driver::holds_test_code(&text)))
    };
    let runs_tests = any_test_code
        || ctx
            .root_files()
            .map_or(!known, |source| source.files.iter().any(holds_tests));
    let Some(mut report) = reports.into_iter().last() else {
        drop_parses(ctx);
        return Report::usage("the package has no program to check");
    };
    let mut with_tests = false;
    let mut untested = false;
    if report.status == Status::Ok {
        if tests {
            // A package with no test code has nothing for the `cfg(test)` pass
            // to check; skipping it skips a whole second compile.
            if runs_tests {
                let limit = ctx.globals.error_limit;
                let count = test_targets.len();
                for (at, target) in test_targets.into_iter().enumerate() {
                    // Only the final pass may leak its session, and only when the
                    // process exits next.
                    let last = ctx.exits_after() && at + 1 == count;
                    *ctx.bin.borrow_mut() = target;
                    let checked = ctx.check_tests(limit, last);
                    if checked.status != Status::Ok
                        || checked
                            .diagnostics
                            .iter()
                            .any(|diag| diag.severity == shiba_diag::Severity::Error)
                    {
                        *ctx.bin.borrow_mut() = None;
                        drop_parses(ctx);
                        return checked;
                    }
                    crate::context::merge_test_diagnostics(&mut report, checked);
                }
                *ctx.bin.borrow_mut() = None;
                with_tests = true;
            }
        } else {
            untested = has_test_code(&report, &ctx.root, report.test_code);
        }
        let package = &ctx.root_package().manifest.package;
        let note = if untested {
            " (test code skipped by `--no-tests`)"
        } else {
            ""
        };
        report.text = Some(format!(
            "checked {} v{}{note}\n",
            package.name, package.version
        ));
        report.data = json!({
            "package": package.name,
            "version": package.version.to_string(),
            "tests_checked": with_tests,
        });
    }
    drop_parses(ctx);
    report
}

/// `report`'s diagnostics in files whose path, from the package root
/// or absolute, starts with `prefix`; past `limit` errors (0: none), each
/// file's remaining count is noted instead.
pub fn only_under(
    mut report: Report,
    prefix: &str,
    limit: usize,
    cwd: Option<&std::path::Path>,
) -> Report {
    // Windows paths use `\`, and a prefix is typed with either slash.
    let slashed = |text: &str| {
        if cfg!(windows) {
            text.replace('\\', "/")
        } else {
            text.to_string()
        }
    };
    let prefix = slashed(prefix);
    let prefix = prefix.trim_start_matches("./");
    let under = |path: &std::path::Path| {
        let shown = cwd
            .and_then(|cwd| path.strip_prefix(cwd).ok())
            .unwrap_or(path);
        slashed(&shown.to_string_lossy()).starts_with(prefix)
            || slashed(&path.to_string_lossy()).starts_with(prefix)
    };
    let sources = &report.sources;
    let mut kept = Vec::new();
    let mut errors = 0;
    let mut outside = 0;
    let mut more: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    // A warning this run did not print was not read, so the next one
    // may not hide it behind the count.
    report.replayed.retain(|(span, _)| {
        !span.is_dummy()
            && (span.file.0 as usize) < sources.files().len()
            && under(sources.path(span.file))
    });
    for diag in std::mem::take(&mut report.diagnostics) {
        let error = diag.severity == shiba_diag::Severity::Error;
        let path = (diag.spans.first())
            .filter(|span| !span.0.is_dummy() && (span.0.file.0 as usize) < sources.files().len())
            .map(|span| sources.path(span.0.file).to_path_buf());
        // A diagnostic with no file (a manifest's) is always shown.
        if path.as_deref().is_some_and(|path| !under(path)) {
            outside += usize::from(error);
            continue;
        }
        if error {
            errors += 1;
            if limit != 0 && errors > limit {
                let name = path.map(|p| p.display().to_string()).unwrap_or_default();
                *more.entry(name).or_default() += 1;
                continue;
            }
        }
        kept.push(diag);
    }
    report.diagnostics = kept;
    let bases = report.bases();
    for (file, count) in more {
        let file = shiba_diag::relative(Path::new(&file), &bases).display();
        report
            .note
            .push_str(&format!("{count} more error(s) in {file}\n"));
    }
    if outside > 0 {
        report
            .note
            .push_str(&format!("{outside} error(s) outside `{prefix}`\n"));
    }
    report
}

/// Block until this process holds the exclusive lock beside `root`; it is
/// released when the file drops.
fn build_lock(root: &Path) -> Option<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    let file = options.open(root.with_extension("lock")).ok()?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: `file` is an open descriptor for the call's duration.
        (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0).then_some(file)
    }
    // `LockFileEx` under the hood: exclusive, released when the file drops.
    #[cfg(not(unix))]
    file.lock().ok().map(|()| file)
}

/// `shibac run`.
pub fn run(ctx: &Context, bin: Option<&str>, args: &[String]) -> Report {
    // The package's own program, the `--bin` named, or the only `[[bin]]`.
    let target = match programs(ctx, bin) {
        Ok(targets) => match targets.as_slice() {
            [only] => only.clone(),
            [None, ..] => None,
            many => {
                let names: Vec<&str> = many.iter().flatten().map(|bin| bin.name.as_str()).collect();
                return Report::usage(format!(
                    "the package has several programs; name one with `--bin`: {}",
                    names.join(", ")
                ));
            }
        },
        Err(report) => return report,
    };
    *ctx.bin.borrow_mut() = target;
    // Runs of one script share a build dir; build one at a time.
    let build = ctx.script.as_ref().and_then(|_| build_lock(&ctx.root));
    let beside = match resources::plan(ctx) {
        Ok(plan) => plan,
        Err(report) => return report,
    };
    if let Err(report) = resources::check_windows(ctx) {
        return report;
    }
    let mut report = ctx.compile(Emit::Exe);
    put_beside(ctx, &beside, &mut report);
    drop(build);
    *ctx.bin.borrow_mut() = None;
    if report.status != Status::Ok {
        return report;
    }
    let Some(output) = report.output.clone() else {
        return Report::internal("the build produced no executable");
    };
    let wasm = ctx.target.architecture == target_lexicon::Architecture::Wasm32;
    let mut child = if wasm {
        let dir = output.parent().unwrap_or(Path::new("."));
        match shiba_link::wasi_command(&output, dir) {
            Ok(child) => child,
            Err(why) => return Report::internal(why),
        }
    } else {
        Process::new(&output)
    };
    child.args(args);
    // Under `--json` stdout is the envelope alone, so the program's goes to stderr.
    if ctx.globals.json {
        child.stdout(Stdio::from(std::io::stderr()));
    }
    // Under `--json` stderr is watched for the panic record.
    let mut panic = None;
    if ctx.globals.json {
        child.stderr(Stdio::piped());
    }
    let run = child.spawn().and_then(|mut spawned| {
        if let Some(pipe) = spawned.stderr.take() {
            use std::io::{BufRead, Write};
            let mut lines = std::io::BufReader::new(pipe);
            let mut line = Vec::new();
            while lines.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                let _ = std::io::stderr().write_all(&line);
                if line.starts_with(b"{\"panic\":") {
                    panic = serde_json::from_slice::<Value>(&line)
                        .ok()
                        .and_then(|record| record.get("panic").cloned());
                }
                line.clear();
            }
        }
        spawned.wait()
    });
    let status = match run {
        Ok(status) => status,
        Err(why) if wasm && why.kind() == std::io::ErrorKind::NotFound => {
            return Report::internal(format!(
                "running `{}` needs node: install it or set SHIBA_NODE ({why})",
                output.display()
            ));
        }
        Err(why) => return Report::internal(format!("{}: {why}", output.display())),
    };
    let signal = death(&status);
    let code = match &signal {
        Some((signal, _)) => 128 + i32::from(*signal),
        None => status.code().unwrap_or(1),
    };
    report.exit = Some(u8::try_from(code).unwrap_or(1));
    report.text = None;
    report.data = json!({"exit": code});
    if let Some(panic) = panic {
        report.data["panic"] = panic;
    }
    if let Some((_, text)) = signal {
        eprintln!("shibac: the program {text}");
        report.data["message"] = json!(format!("the program {text}"));
    }
    report
}

/// The signal that ended a process and a sentence naming it, if one did.
#[cfg(unix)]
pub fn death(status: &ExitStatus) -> Option<(u8, String)> {
    use std::os::unix::process::ExitStatusExt;
    let signal = status.signal()?;
    let name = match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        5 => "SIGTRAP",
        6 => "SIGABRT",
        7 if cfg!(target_os = "macos") => "SIGEMT",
        7 => "SIGBUS",
        8 => "SIGFPE",
        9 => "SIGKILL",
        10 if cfg!(target_os = "macos") => "SIGBUS",
        10 => "SIGUSR1",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        _ => "an unnamed signal",
    };
    Some((
        u8::try_from(signal).unwrap_or(0),
        format!("was killed by signal {signal} ({name})"),
    ))
}

/// No signals off Unix.
#[cfg(not(unix))]
pub fn death(_status: &ExitStatus) -> Option<(u8, String)> {
    None
}

/// `shibac clean`.
pub fn clean(globals: &Globals) -> Report {
    // No dependency resolution, so an unresolvable dependency does not block it.
    let root = std::env::current_dir()
        .ok()
        .and_then(|cwd| crate::context::find_manifest(&cwd));
    let Some(root) = root else {
        return Report::usage(String::from(
            "no `shiba.toml` in the working directory or any parent; run `shibac new <name>`",
        ));
    };
    let dir = crate::context::target_base(globals, &root).join("shiba");
    let mut report = Report::new();
    match fs::remove_dir_all(&dir) {
        Ok(()) => {
            report.text = Some(format!("removed `{}`\n", dir.display()));
            report.data = json!({"removed": dir.display().to_string()});
        }
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => {
            report.text = Some(format!("`{}` is already clean\n", dir.display()));
        }
        Err(why) => return Report::internal(format!("{}: {why}", dir.display())),
    }
    report
}

/// `shibac clean --cache`: empty the shared C object cache.
pub fn clean_cache() -> Report {
    let mut report = Report::new();
    match shiba_driver::ccache::clear() {
        Ok(Some(dir)) => {
            report.text = Some(format!("removed `{}`\n", dir.display()));
            report.data = json!({"removed": dir.display().to_string()});
        }
        Ok(None) => report.text = Some(String::from("the C object cache is already empty\n")),
        Err(why) => return Report::internal(why),
    }
    report
}

/// `shibac publish [--registry <name>]`.
pub fn publish(ctx: &Context, registry: Option<&str>) -> Report {
    if let Err(report) = resources::check_windows(ctx) {
        return report;
    }
    let found = match shiba_pkg::registry::find(registry) {
        Ok(found) => found,
        Err(why) => return Report::usage(why),
    };
    if shiba_pkg::registry::takes_submissions(&found) {
        return submit(ctx, &found);
    }
    match shiba_pkg::registry::publish(&ctx.root, &found) {
        Ok(published) => {
            let mut report = Report::new();
            let mut text = format!(
                "published {} {} to {} ({})\n",
                published.name, published.version, found.name, published.checksum
            );
            let mut skipped = Vec::new();
            for dir in ["src", "tests"] {
                symlinks(&ctx.root.join(dir), &mut skipped);
            }
            for link in &skipped {
                text.push_str(&format!(
                    "warning: skipped symlink `{}`; publish ships no symlinks\n",
                    link.display()
                ));
            }
            report.text = Some(text);
            report.data = json!({
                "name": published.name,
                "version": published.version,
                "checksum": published.checksum,
                "path": published.path.display().to_string(),
            });
            report
        }
        Err(why) => Report::usage(why),
    }
}

/// Print the page that proposes this version to a registry on GitHub.
fn submit(ctx: &Context, registry: &shiba_pkg::registry::Registry) -> Report {
    match shiba_pkg::registry::submission(&ctx.root, registry) {
        Ok(found) => {
            let mut report = Report::new();
            report.text = Some(format!(
                "open this page and propose the file to submit {} {}:\n{}\n",
                found.name, found.version, found.url
            ));
            report.data = json!({
                "name": found.name,
                "version": found.version,
                "file": found.file,
                "contents": found.text,
                "url": found.url,
            });
            report
        }
        Err(why) => Report::usage(why),
    }
}

/// `shibac yank <name> <version> [--undo] [--registry <name>]`.
pub fn yank(name: &str, version: &str, undo: bool, registry: Option<&str>) -> Report {
    let found = match shiba_pkg::registry::find(registry) {
        Ok(found) => found,
        Err(why) => return Report::usage(why),
    };
    match shiba_pkg::registry::yank(&found, name, version, !undo) {
        Ok(page) => {
            let mut report = Report::new();
            report.text = Some(match &page {
                Some(url) => {
                    let change = if undo { "remove" } else { "add" };
                    format!("open this page and {change} the line `yanked = true`:\n{url}\n")
                }
                None if undo => format!("restored {name} {version}\n"),
                None => format!("yanked {name} {version}\n"),
            });
            report.data = json!({
                "name": name,
                "version": version,
                "yanked": !undo,
                "url": page,
            });
            report
        }
        Err(why) => Report::usage(why),
    }
}

/// Every symlink under `dir`.
fn symlinks(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            out.push(entry.path());
        } else if kind.is_dir() {
            symlinks(&entry.path(), out);
        }
    }
}

/// `shibac search <term> [--registry <name>]`.
pub fn search(term: &str, registry: Option<&str>) -> Report {
    let found = match shiba_pkg::registry::find(registry) {
        Ok(found) => found,
        Err(why) => return Report::usage(why),
    };
    match shiba_pkg::registry::search(term, &found) {
        Ok(entries) => {
            let mut text = String::new();
            let mut data = Vec::new();
            for entry in &entries {
                // The index is untrusted: a control byte in a name would
                // reach the terminal as an ANSI escape.
                text.push_str(&format!(
                    "{} {}  {}\n",
                    printable(&entry.name),
                    printable(&entry.latest),
                    printable(&entry.description),
                ));
                data.push(json!({
                    "name": entry.name,
                    "latest": entry.latest,
                    "description": entry.description,
                }));
            }
            if entries.is_empty() {
                text.push_str(&format!(
                    "no package in `{}` matches `{term}`\n",
                    found.name
                ));
            }
            let mut report = Report::new();
            report.text = Some(text);
            report.data = json!({"registry": found.name, "packages": data});
            report
        }
        Err(why) => Report::usage(why),
    }
}

/// `text` with every control character (ANSI escapes and the C1 range too)
/// and every other one that is not seen replaced by `?`, for text printed from an untrusted source.
pub(crate) fn printable(text: &str) -> String {
    shiba_rsimport::unseen(text)
        .map(|(ch, is_unseen)| if is_unseen { '?' } else { ch })
        .collect()
}

/// `shibac login <token> | --stdin [--registry <name>]`.
pub fn login(token: Option<&str>, stdin: bool, registry: Option<&str>) -> Report {
    if token.is_some() {
        eprintln!("warning: a token on the command line is visible in `ps` and shell history; use `shibac login --stdin`");
    }
    let mut line = String::new();
    let token = match token {
        Some(token) if !stdin => token,
        _ => {
            if let Err(why) = std::io::stdin().read_line(&mut line) {
                return Report::usage(format!("could not read the token from stdin: {why}"));
            }
            line.trim()
        }
    };
    let found = match shiba_pkg::registry::find(registry) {
        Ok(found) => found,
        Err(why) => return Report::usage(why),
    };
    match shiba_pkg::registry::login(&found, token) {
        Ok(path) => {
            let mut report = Report::new();
            // The token is never echoed.
            report.text = Some(format!(
                "logged in to {} (token stored in {})\n",
                found.name,
                path.display()
            ));
            report.data =
                json!({"registry": found.name, "credentials": path.display().to_string()});
            report
        }
        Err(why) => Report::usage(why),
    }
}

/// `shibac tree`.
pub fn tree(ctx: &Context) -> Report {
    let Some(root) = ctx.packages.len().checked_sub(1) else {
        return Report::internal("the package graph is empty");
    };
    let mut text = format!("{}\n", line(ctx, root));
    let mut seen = vec![root];
    let data = node(ctx, root, "", &mut seen, &mut text);
    let mut report = Report::new();
    report.text = Some(text);
    report.data = data;
    report
}

/// A `--path` of `add`: a relative path is the working directory's, as every
/// CLI path is, and what `shiba.toml` records is relative to the package root
/// (an absolute path is recorded as typed).
fn add_path(ctx: &Context, path: &Path) -> (PathBuf, String) {
    if path.is_absolute() || path.as_os_str().is_empty() {
        return (path.to_path_buf(), path.to_string_lossy().into_owned());
    }
    let Ok(cwd) = std::env::current_dir() else {
        return (ctx.root.join(path), path.to_string_lossy().into_owned());
    };
    let dir = normalize(&cwd.join(path));
    (dir.clone(), path_from_root(&ctx.root, &dir))
}

/// `dir` written relative to the package root `root`, with `/` separators;
/// the absolute path when the two share no root (another Windows drive).
fn path_from_root(root: &Path, dir: &Path) -> String {
    let root = normalize(root);
    let dir = normalize(dir);
    let roots = |path: &Path| {
        path.components()
            .next()
            .map(|part| part.as_os_str().to_owned())
    };
    if roots(&root) != roots(&dir) {
        return dir.to_string_lossy().into_owned();
    }
    let root_parts: Vec<_> = root.components().skip(1).collect();
    let dir_parts: Vec<_> = dir.components().skip(1).collect();
    let common = root_parts
        .iter()
        .zip(&dir_parts)
        .take_while(|(left, right)| left == right)
        .count();
    let mut parts: Vec<String> = Vec::new();
    for _ in common..root_parts.len() {
        parts.push("..".to_string());
    }
    for part in &dir_parts[common..] {
        parts.push(part.as_os_str().to_string_lossy().into_owned());
    }
    if parts.is_empty() {
        return ".".to_string();
    }
    parts.join("/")
}

/// `shibac add <name> --path <dir>`.
pub fn add(ctx: &Context, name: &str, path: &Path, optional: bool) -> Report {
    let (dir, shown) = add_path(ctx, path);
    let Some(found) = crate::tools::manifest_name(&dir) else {
        return Report::usage(format!(
            "`{}` holds no valid `{MANIFEST}`; a path dependency is a directory with one",
            path.display()
        ));
    };
    if found != name {
        return Report::usage(format!(
            "`{}` is the package `{found}`, not `{name}`; the dependency key must match",
            path.display()
        ));
    }
    edit_manifest(ctx, |text| {
        let (text, added) = shiba_pkg::add_path_dependency(text, name, &shown, optional)?;
        let verb = match added {
            shiba_pkg::Added::New => "added",
            shiba_pkg::Added::Replaced => "updated",
        };
        Ok((text, format!("{verb} `{name}` (path `{shown}`)\n")))
    })
    .map(|mut report| {
        report.data = json!({"name": name, "path": shown});
        report
    })
    .unwrap_or_else(|report| report)
}

/// The `packages/` directory of this install: beside `std/`, else `$SHIBA_HOME`.
pub fn bundled_dir(globals: &Globals) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let std = globals
        .std_path
        .clone()
        .or_else(crate::context::default_std);
    if let Some(parent) = std.as_deref().and_then(Path::parent) {
        dirs.push(parent.join("packages"));
    }
    dirs.push(shiba_pkg::git::home().join("packages"));
    dirs
}

/// `shibac add <name>` with no `--path`: a package the install bundles, else
/// a registry package at its latest version.
pub fn add_named(ctx: &Context, name: &str, optional: bool) -> Report {
    for dir in bundled_dir(&ctx.globals) {
        let path = dir.join(name);
        if path.join(MANIFEST).is_file() {
            return add(ctx, name, &path, optional);
        }
    }
    let found = match shiba_pkg::registry::find(None) {
        Ok(found) => found,
        Err(why) => {
            return Report::usage(format!("`{name}` is not bundled, and no registry: {why}"))
        }
    };
    let offline = ctx.globals.offline || crate::context::offline_env();
    let index = match shiba_pkg::registry::fetch_index(&found, name, offline) {
        Ok(index) => index,
        Err(why) => return Report::usage(format!("`{name}` is not bundled: {why}")),
    };
    let latest = index
        .versions
        .iter()
        .filter(|release| !release.yanked)
        .filter_map(|release| shiba_pkg::Version::parse(&release.version))
        .max();
    let Some(latest) = latest else {
        return Report::usage(format!(
            "`{name}` is not bundled and `{}` has no version of it; use `add {name} --path <dir>`",
            found.name
        ));
    };
    let req = latest.to_string();
    edit_manifest(ctx, |text| {
        let (text, added) = shiba_pkg::add_registry_dependency(text, name, &req, optional)?;
        let verb = match added {
            shiba_pkg::Added::New => "added",
            shiba_pkg::Added::Replaced => "updated",
        };
        Ok((
            text,
            format!("{verb} `{name}` ({req} from `{}`)\n", found.name),
        ))
    })
    .map(|mut report| {
        report.data = json!({"name": name, "version": req});
        report
    })
    .unwrap_or_else(|report| report)
}

/// `shibac add --c <name> --header <header>`.
pub fn add_c(
    ctx: &Context,
    name: &str,
    header: Option<&str>,
    link: &[String],
    include: &[PathBuf],
    sources: &[PathBuf],
) -> Report {
    let Some(header) = header else {
        return Report::usage("`add --c` needs `--header <header>`: the header `import c` names");
    };
    let shown = header.to_string();
    let link = link.to_vec();
    let include: Vec<String> = include
        .iter()
        .map(|dir| dir.to_string_lossy().into_owned())
        .collect();
    let sources: Vec<String> = sources
        .iter()
        .map(|file| file.to_string_lossy().into_owned())
        .collect();
    edit_manifest(ctx, |text| {
        let (text, added) =
            shiba_pkg::add_c_dependency(text, name, &shown, &link, &include, &sources)?;
        let verb = match added {
            shiba_pkg::Added::New => "added",
            shiba_pkg::Added::Replaced => "updated",
        };
        Ok((text, format!("{verb} `{name}` (C header `{shown}`)\n")))
    })
    .map(|mut report| {
        report.data = json!({"name": name, "header": shown});
        report
    })
    .unwrap_or_else(|report| report)
}

/// `shibac add <name> --rust --path <crate>`: write `[dependencies.rust]`.
pub fn add_rust(ctx: &Context, name: &str, path: &Path, header: Option<&str>) -> Report {
    let (_, shown) = add_path(ctx, path);
    let header = header.map(str::to_string);
    edit_manifest(ctx, |text| {
        let (text, added) = shiba_pkg::add_rust_dependency(text, name, &shown, header.as_deref())?;
        let verb = match added {
            shiba_pkg::Added::New => "added",
            shiba_pkg::Added::Replaced => "updated",
        };
        Ok((text, format!("{verb} `{name}` (Rust crate `{shown}`)\n")))
    })
    .map(|mut report| {
        report.data = json!({"name": name, "path": shown});
        report
    })
    .unwrap_or_else(|report| report)
}

/// `shibac remove <name>`.
pub fn remove(ctx: &Context, name: &str) -> Report {
    edit_manifest(ctx, |text| {
        match shiba_pkg::remove_dependency(text, name)? {
            Some(text) => Ok((text, format!("removed `{name}`\n"))),
            None => Err(format!("`{name}` is not a dependency of this package")),
        }
    })
    .map(|mut report| {
        report.data = json!({"name": name});
        report
    })
    .unwrap_or_else(|report| report)
}

#[allow(clippy::result_large_err)]
/// Rewrite the root manifest with `change`, reload the graph and update the
/// lockfile; if any of that fails the manifest is put back.
fn edit_manifest(
    ctx: &Context,
    change: impl FnOnce(&str) -> Result<(String, String), String>,
) -> Result<Report, Report> {
    let path = ctx.root.join(MANIFEST);
    let before = fs::read_to_string(&path)
        .map_err(|why| Report::internal(format!("{}: {why}", path.display())))?;
    let (after, message) = change(&before).map_err(Report::usage)?;
    shiba_pkg::replace_file(&path, after.as_bytes())
        .map_err(|why| Report::internal(format!("{}: {why}", path.display())))?;
    let reloaded = Context::load(ctx.globals.clone()).and_then(|next| next.sync_lock());
    if let Err(report) = reloaded {
        let _ = shiba_pkg::replace_file(&path, before.as_bytes());
        return Err(report);
    }
    let mut report = Report::new();
    report.text = Some(message);
    report.artifacts = vec![
        path.display().to_string(),
        ctx.root.join(shiba_pkg::LOCKFILE).display().to_string(),
    ];
    Ok(report)
}

/// `shibac explain`.
/// `shibac primer [--format text|json] [--std <dir>] [--print-claude-md]`.
pub fn primer(std_dir: Option<&Path>, format: Option<&str>, print_claude_md: bool) -> Report {
    if print_claude_md {
        let mut report = Report::new();
        report.text = Some(crate::primer::claude_md());
        return report;
    }
    let dir = std_dir
        .map(Path::to_path_buf)
        .or_else(crate::context::default_std);
    let Some(dir) = dir else {
        return Report::usage("`shibac primer` needs `--std <dir>`: no standard library was found");
    };
    let (text, surface) = match crate::primer::text(&dir) {
        Ok(pair) => pair,
        Err(why) => return Report::internal(why),
    };
    let bytes = text.len();
    let std_bytes = surface.len();
    let mut report = Report::new();
    if format == Some("json") {
        report.text = Some(format!(
            "{}\n",
            json!({
                "text": text,
                "std": surface,
                "bytes": bytes,
                "std_bytes": std_bytes,
            })
        ));
    } else if format.is_some_and(|name| name != "text") {
        return Report::usage(format!(
            "`{}` is not a format: use `text` or `json`",
            format.unwrap_or_default()
        ));
    } else {
        report.text = Some(text.clone());
    }
    // `--json` prints `data`, not `text`, so the primer itself lives there
    // too, beside the byte counts.
    report.data = json!({
        "text": text,
        "std": surface,
        "bytes": bytes,
        "std_bytes": std_bytes,
    });
    report
}

/// `shibac explain <CODE>` and `shibac explain --list`.
pub fn explain(code: Option<&str>, list: bool) -> Report {
    if list {
        let rows: Vec<(&str, String)> = shiba_diag::all_codes()
            .iter()
            .map(|(code, page)| (*code, shiba_diag::title(page)))
            .collect();
        let mut report = Report::new();
        report.text = Some(rows.iter().map(|(c, t)| format!("{c}  {t}\n")).collect());
        let codes: Vec<_> = rows
            .iter()
            .map(|(code, title)| json!({"code": code, "title": title}))
            .collect();
        report.data = json!({ "codes": codes });
        return report;
    }
    let Some(code) = code else {
        return Report::usage("`shibac explain` needs a code, or `--list`");
    };
    let code = code.trim().to_ascii_uppercase();
    // A bare number is an error code: `715` is `E0715`.
    let code = if !code.is_empty() && code.bytes().all(|b| b.is_ascii_digit()) {
        format!("E{code:0>4}")
    } else {
        code
    };
    let (shown, rust) = match (shiba_diag::explain(&code), shiba_diag::rust_alias(&code)) {
        (None, Some(shiba)) => (shiba.to_string(), Some(code.clone())),
        _ => (code.clone(), None),
    };
    let Some(page) = shiba_diag::explain(&shown) else {
        return Report::usage(format!(
            "`{code}` is not a diagnostic code; `shibac explain --list` lists them"
        ));
    };
    let mut report = Report::new();
    let lead = rust.as_ref().map_or(String::new(), |rust| {
        format!("{rust} is Rust's code; shibalang reports it as {shown}.\n\n")
    });
    // A Rust code that means something else here says what Rust means.
    let collision = shiba_diag::rust_collision(&shown);
    let tail = collision.map_or(String::new(), |(meaning, shiba)| {
        let reported = if shiba.is_empty() {
            "shibalang has no code for that".to_string()
        } else {
            format!("shibalang reports that as {shiba}")
        };
        format!("\nNot Rust's {shown}, which means: {meaning}. {reported}.\n")
    });
    report.text = Some(format!("{lead}{shown}: {page}\n{tail}"));
    report.data = json!({
        "code": shown,
        "explain": page,
        "rust_code": rust,
        "rust_meaning": collision.map(|(meaning, _)| meaning),
        "rust_meaning_code": collision.map(|(_, shiba)| shiba),
    });
    report
}

/// `shibac version`.
///
/// The commit is baked in by `build.rs`, which reruns when a watched
/// ref changes — and cargo decides that from file mtimes. A ref replaced by
/// rename with an older mtime, or a `target/` shared between worktrees, can
/// leave a binary printing a hash that is not `HEAD`. Printing a *wrong* hash
/// is worse than printing none: stale-binary checks
/// compare against it, so a stale hash reads as current. So the baked hash is
/// confirmed against the checkout this binary is running in, and a mismatch
/// prints `-dirty-unknown` instead.
pub fn version() -> Report {
    let commit = confirmed_commit();
    let mut report = Report::new();
    report.text = Some(format!("shibac {}\n", version_text()));
    report.data = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "commit": commit,
        "date": env!("SHIBAC_COMMIT_DATE"),
    });
    report
}

/// The commit this binary was built from, if it is still the checkout's
/// `HEAD`; `-dirty-unknown` when the two disagree or there is no checkout.
fn confirmed_commit() -> String {
    assert!(
        std::env::var_os("SHIBA_ICE_TEST").is_none_or(|mode| mode != "version"),
        "a deliberate panic in the version (SHIBA_ICE_TEST=version)"
    );
    let baked = env!("SHIBAC_COMMIT");
    let Some(root) =
        crate::context::default_std().and_then(|std| std.parent().map(Path::to_path_buf))
    else {
        return baked.to_string();
    };
    let output = std::process::Command::new("git")
        .current_dir(&root)
        .args(["rev-parse", "--short", "HEAD"])
        .output();
    let Ok(output) = output else {
        return baked.to_string();
    };
    if !output.status.success() {
        return baked.to_string();
    }
    let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if same_commit(&head, baked) {
        return baked.to_string();
    }
    "-dirty-unknown".to_string()
}

/// Whether two abbreviations name one commit: `--short` grows with the
/// repository, so the same commit may be 8 characters at build and 9 now.
fn same_commit(head: &str, baked: &str) -> bool {
    head.is_empty() || head.starts_with(baked) || baked.starts_with(head)
}

/// `<version> (<commit> <date>)`, computed once: clap's `--version` needs a
/// `&'static str`, and the commit is only known after asking the checkout.
pub fn version_text() -> &'static str {
    VERSION.get_or_init(|| {
        let commit = confirmed_commit();
        format!("{}{}", env!("CARGO_PKG_VERSION"), version_suffix(&commit))
    })
}

static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// [`version_text`] for the ICE hook: never runs `git`, so a panic inside
/// that computation cannot re-enter it; the baked commit when unset.
pub fn version_text_in_hook() -> String {
    VERSION.get().cloned().unwrap_or_else(|| {
        format!(
            "{}{}",
            env!("CARGO_PKG_VERSION"),
            version_suffix(env!("SHIBAC_COMMIT"))
        )
    })
}

/// ` (commit date)`; nothing when the build had no git.
fn version_suffix(commit: &str) -> String {
    // No git at build time (a source tarball): the version alone.
    if commit == "unknown" {
        return String::new();
    }
    if commit == "-dirty-unknown" {
        return format!(" ({commit})");
    }
    format!(" ({commit} {})", env!("SHIBAC_COMMIT_DATE"))
}

/// The manifest `new` and `init` write.
fn manifest(package: &str) -> String {
    format!("[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2026\"\n")
}

/// The package name for a directory called `dir`: `-` and `.` become `_`, and
/// the result must pass the manifest's own check.
fn package_name(dir: &str) -> Result<String, String> {
    let name = dir.replace(['-', '.'], "_");
    if shiba_pkg::is_valid_name(&name) {
        return Ok(name);
    }
    Err(format!(
        "`{dir}` cannot be a package name: use lower-case letters, digits, `_` and `-`, \
         starting with a letter"
    ))
}

/// Write a fresh package into `dir`.
fn scaffold(dir: &Path, package: &str, lib: bool, agent_files: bool) -> Report {
    let src = dir.join("src");
    if let Err(why) = fs::create_dir_all(&src) {
        return Report::internal(format!("{}: {why}", src.display()));
    }
    let entry = if lib { "lib.shiba" } else { "main.shiba" };
    let mut files = vec![
        (dir.join(MANIFEST), manifest(package)),
        (dir.join(".gitignore"), GITIGNORE.to_string()),
        (src.join(entry), if lib { LIB } else { MAIN }.to_string()),
    ];
    if agent_files {
        // A model opening the package finds the primer before the code.
        files.push((dir.join("CLAUDE.md"), crate::primer::claude_md()));
        files.push((dir.join("AGENTS.md"), crate::primer::claude_md()));
    }
    let mut artifacts = Vec::new();
    for (path, text) in files {
        if let Err(why) = fs::write(&path, text) {
            return Report::internal(format!("{}: {why}", path.display()));
        }
        artifacts.push(path.display().to_string());
    }
    let mut report = Report::new();
    report.text = Some(format!("created `{}`\n", dir.display()));
    report.data = json!({"package": package, "root": dir.display().to_string()});
    report.artifacts = artifacts;
    report
}

/// `name v1.2.3 (dir)`.
fn line(ctx: &Context, index: usize) -> String {
    let package = &ctx.packages[index];
    let meta = &package.manifest.package;
    format!(
        "{} v{} ({})",
        meta.name,
        meta.version,
        package.root.display()
    )
}

/// The name, version and path of one package, without its dependencies.
fn head(ctx: &Context, index: usize) -> Value {
    let package = &ctx.packages[index];
    let meta = &package.manifest.package;
    json!({
        "name": meta.name,
        "version": meta.version.to_string(),
        "path": package.root.display().to_string(),
    })
}

/// One package and everything below it, drawn under `prefix`.
fn node(
    ctx: &Context,
    index: usize,
    prefix: &str,
    seen: &mut Vec<usize>,
    text: &mut String,
) -> Value {
    let deps = ctx.packages[index].deps.clone();
    let mut children = Vec::new();
    for (position, dep) in deps.iter().enumerate() {
        let last = position + 1 == deps.len();
        text.push_str(prefix);
        text.push_str(if last { "└── " } else { "├── " });
        text.push_str(&line(ctx, *dep));
        if seen.contains(dep) {
            text.push_str(" (*)\n");
            children.push(head(ctx, *dep));
            continue;
        }
        text.push('\n');
        seen.push(*dep);
        let inner = format!("{prefix}{}", if last { "    " } else { "│   " });
        children.push(node(ctx, *dep, &inner, seen, text));
    }
    let mut head = head(ctx, index);
    head["dependencies"] = Value::Array(children);
    head
}

/// The emit mode `--lib-type` names.
fn lib_type_of(name: &str) -> Option<Emit> {
    match name {
        "bin" => Some(Emit::Exe),
        "lib" => Some(Emit::Object),
        "staticlib" => Some(Emit::Staticlib),
        "cdylib" => Some(Emit::Cdylib),
        _ => None,
    }
}

/// `shibac update`: re-resolve every dependency, ignoring the commits
/// `shiba.lock` records, and write the lockfile again.
pub fn update(globals: &crate::cli::Globals, name: Option<String>) -> Report {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(why) => return Report::internal(format!("the working directory: {why}")),
    };
    let Some(root) = crate::context::find_manifest(&cwd) else {
        return Report::usage(format!(
            "no `{MANIFEST}` in `{}` or any parent; run `shibac new <name>`",
            cwd.display()
        ));
    };
    let mut sink = shiba_diag::ErrorSink::new();
    let options = shiba_pkg::ResolveOptions {
        // Dropping the pin of `name` re-resolves it to the highest version the
        // manifest allows; every other dependency keeps the one it had.
        locked: shiba_pkg::Locked::read(&root).without(name.as_deref()),
        offline: globals.offline || std::env::var_os("SHIBA_OFFLINE").is_some_and(|v| v != "0"),
    };
    let Some(packages) = shiba_pkg::resolve_with(&root, &mut sink, &options) else {
        let mut report = Report::new();
        report.status = Status::Errors;
        report.diagnostics = sink.take();
        return report;
    };
    match shiba_pkg::sync_lockfile(&root, &packages, false, None) {
        Ok(written) => {
            let mut report = Report::new();
            let line = if written {
                "updated shiba.lock"
            } else {
                "shiba.lock is already up to date"
            };
            report.text = Some(format!("{line}\n"));
            report
        }
        Err(why) => Report::usage(why),
    }
}

#[cfg(test)]
mod version_tests {
    use super::{same_commit, version_suffix};

    #[test]
    fn abbreviations_of_one_commit_agree() {
        assert!(same_commit("72350e09a", "72350e09"));
        assert!(same_commit("72350e09", "72350e09a"));
        assert!(!same_commit("72350e09", "d657336f"));
    }

    #[test]
    fn a_build_without_git_prints_the_version_alone() {
        assert_eq!(version_suffix("unknown"), "");
    }
}
