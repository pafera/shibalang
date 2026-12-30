//! `fmt`, `fix` and `api`: the commands that edit or read source directly.

use std::collections::{btree_map::Entry, BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use shiba_ast::{File, ItemKind, Vis};
use shiba_diag::{Confidence, Diagnostic, ErrorSink, Fix, FixKind, Severity};
use shiba_driver::{Emit, PackageSource};
use shiba_fmt::{api_signatures, format_file, is_canonical, type_decls};
use shiba_lexer::{tokenize, TokenKind};
use shiba_parser::parse_file;
use shiba_span::{FileId, SourceMap};

use crate::context::Context;
use crate::report::{Report, Status};

/// A source's text; one that is not UTF-8 is `E0009`, as `check` says it.
#[allow(clippy::result_large_err)]
fn read_source(path: &Path) -> Result<String, Report> {
    fs::read_to_string(path).map_err(|why| unreadable(path, format!("{}: {why}", path.display())))
}

/// The report for a source that could not be read: `E0009`, else `why`.
pub(crate) fn unreadable(path: &Path, why: String) -> Report {
    let mut report = Report::new();
    let Some(diag) = shiba_driver::not_utf8(&mut report.sources, path) else {
        return Report::internal(why);
    };
    report.diagnostics.push(diag);
    report.status = Status::Errors;
    report
}

/// `shibac fmt`.
pub fn fmt(ctx: &Context, check: bool, stdout: bool, only: &[PathBuf]) -> Report {
    if stdout && only.len() != 1 {
        return Report::usage("--stdout formats exactly one file");
    }
    let name = ctx.root_package().manifest.package.name.clone();
    let source = match ctx.root_files() {
        Ok(source) => source,
        Err(report) => return report,
    };
    let wanted = wanted(only);
    if let Some(miss) = missing(&wanted, &source, &name, "fmt") {
        return miss;
    }
    let mut sources = SourceMap::new();
    let mut sink = ErrorSink::new();
    let mut stale: Vec<(PathBuf, String)> = Vec::new();
    let mut unchanged: Vec<(PathBuf, String)> = Vec::new();
    for file in source.files.iter().filter(|f| picked(&wanted, &f.path)) {
        let text = match read_source(&file.path) {
            Ok(text) => text,
            Err(report) => return report,
        };
        let id = sources.add_file(&file.path, text.clone());
        let tokens = tokenize(id, sources.text(id), &mut sink);
        let parsed = parse_file(id, sources.text(id), &tokens, &mut sink);
        if is_canonical(&parsed, &sources, &text) {
            unchanged.push((file.path.clone(), text));
            continue;
        }
        stale.push((file.path.clone(), format_file(&parsed, &sources)));
    }
    let mut report = Report::new();
    // `--stdout` owns stdout: diagnostics go to stderr, so the formatted
    // source is the only thing on it.
    report.diag_stderr = stdout;
    report.diagnostics = sink.take();
    report.sources = sources;
    if report.has_errors() {
        report.status = Status::Errors;
        return report;
    }
    if stdout {
        let Some((path, text)) = stale.pop().or_else(|| unchanged.pop()) else {
            return Report::usage("--stdout formats exactly one file");
        };
        report.text = Some(text.clone());
        report.data = json!({"file": path.display().to_string(), "source": text});
        return report;
    }
    if check {
        if stale.is_empty() {
            report.text = Some(format!("{name}: every file is canonical\n"));
            report.data = json!({"canonical": true, "files": []});
        } else {
            let paths: Vec<String> = stale
                .iter()
                .map(|(path, _)| path.display().to_string())
                .collect();
            let (first, hunks) = first_hunk(&stale);
            report.text = Some(format!(
                "{}\n{first}{} file(s) not canonical, {hunks} hunk(s); `shibac fmt` rewrites them\n",
                paths.join("\n"),
                paths.len()
            ));
            report.data =
                json!({"canonical": false, "files": paths, "hunks": hunks, "first_hunk": first});
            report.status = Status::Errors;
        }
        return report;
    }
    for (path, text) in stale {
        if let Err(why) = fs::write(&path, text) {
            return Report::internal(format!("{}: {why}", path.display()));
        }
        report.artifacts.push(path.display().to_string());
    }
    let count = report.artifacts.len();
    // Like rustfmt: nothing on stdout; the status line only for a whole package.
    if only.is_empty() {
        report.note = format!("formatted {count} file(s) of {name}\n");
    }
    report.data = json!({"formatted": report.artifacts.clone()});
    report
}

/// The first stale file's first hunk as a unified diff, at most 40
/// lines, and the hunk count over every stale file.
fn first_hunk(stale: &[(PathBuf, String)]) -> (String, usize) {
    const CAP: usize = 40;
    let mut first = String::new();
    let mut hunks = 0;
    for (path, formatted) in stale {
        let Ok(old) = fs::read_to_string(path) else {
            continue;
        };
        let diff = similar::TextDiff::from_lines(&old, formatted);
        let mut unified = diff.unified_diff();
        let shown = path.display().to_string();
        let unified = unified.context_radius(3).header(&shown, &shown);
        for hunk in unified.iter_hunks() {
            if hunks == 0 {
                first = format!("--- {shown}\n+++ {shown}\n");
                let text = hunk.to_string();
                let lines: Vec<&str> = text.lines().collect();
                for line in lines.iter().take(CAP) {
                    first.push_str(line);
                    first.push('\n');
                }
                if lines.len() > CAP {
                    first.push_str(&format!("... {} more line(s)\n", lines.len() - CAP));
                }
            }
            hunks += 1;
        }
    }
    (first, hunks)
}

/// `shibac fix [PATHS]`.
///
/// Only certain fixes in the root package's own files are applied, and only in
/// the files `only` names when it names any. The `cfg(test)` configuration's
/// diagnostics are in `report` too, so a `*_tests.shiba` file is fixed
/// as `check` shows it, whatever the rest of the package reports. The
/// edits are undone unless they
/// removed a diagnostic and added none: an error count that stays put is a fix
/// that did nothing, while `W0006`'s import removes a warning in a file whose
/// unrelated error remains. A file whose fixes added an error is restored on
/// its own, so one bad rewrite cannot undo the whole package.
///
/// Every program of the package is fixed in turn: its own, then each
/// `[[bin]]`.
/// `shibac fix [--test <command>]`.
///
/// With `--test`, the command runs in the package root after the pass; a
/// non-zero exit restores every source file the pass could have touched and
/// reports the whole pass as reverted. One command is a coarse oracle, but it
/// is the only thing that can say a rewrite kept the program's behaviour, and
/// a reverted pass is always safe.
/// `likely` names the idioms whose likely fixes apply too.
pub fn fix(ctx: &Context, only: &[PathBuf], test: Option<&str>, likely: &[String]) -> Report {
    let snapshot = test.map(|_| snapshot_sources(ctx)).unwrap_or_default();
    let report = fix_all(ctx, only, likely, false, &mut |_, _| ());
    let Some(command) = test else {
        return report;
    };
    match run_command(&ctx.root, command) {
        Ok(()) => report,
        Err(why) => {
            restore_sources(&snapshot);
            let files: Vec<String> = snapshot
                .iter()
                .map(|(path, _)| path.display().to_string())
                .collect();
            let mut out = report;
            out.status = Status::Errors;
            out.text = Some(format!("{why}\nreverted every fix\n"));
            out.data = json!({
                "fixes": 0,
                "iterations": 0,
                "files": [],
                "reverted": true,
                "reverted_files": files,
                "format_errors": [],
                "formatted_only": [],
            });
            out
        }
    }
}

/// Every source file's text, so a failed `--test` can put it back.
fn snapshot_sources(ctx: &Context) -> Vec<(PathBuf, String)> {
    let Ok(source) = ctx.root_files() else {
        return Vec::new();
    };
    source
        .files
        .iter()
        .filter_map(|file| {
            fs::read_to_string(&file.path)
                .ok()
                .map(|text| (file.path.clone(), text))
        })
        .collect()
}

fn restore_sources(snapshot: &[(PathBuf, String)]) {
    for (path, text) in snapshot {
        let _ = fs::write(path, text);
    }
}

/// Run `command` through the shell in `root`; `Err` says why it is not a pass.
fn run_command(root: &Path, command: &str) -> Result<(), String> {
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(root)
        .output()
        .map_err(|why| format!("`{command}` could not run: {why}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let tail: String = stderr.lines().rev().take(5).collect::<Vec<_>>().join("\n");
    Err(format!(
        "`{command}` failed ({}); {}",
        output
            .status
            .code()
            .map_or_else(|| "a signal".to_string(), |code| format!("exit {code}")),
        tail.trim()
    ))
}

/// [`fix`] in one pass, with only the idioms that keep behaviour: `x as i64` stays.
pub fn fix_import(ctx: &Context, seen: &mut dyn FnMut(&Report, Option<&Report>)) -> Report {
    fix_all(ctx, &[], &[], true, seen)
}

/// `seen` gets the last check of each program, and that of its tests if it was another.
fn fix_all(
    ctx: &Context,
    only: &[PathBuf],
    likely: &[String],
    import: bool,
    seen: &mut dyn FnMut(&Report, Option<&Report>),
) -> Report {
    let name = ctx.root_package().manifest.package.name.clone();
    let source = match ctx.root_files() {
        Ok(source) => source,
        Err(report) => return report,
    };
    let wanted = wanted(only);
    if let Some(miss) = missing(&wanted, &source, &name, "fix") {
        return miss;
    }
    let targets = match crate::commands::programs(ctx, None) {
        Ok(targets) => targets,
        Err(report) => return report,
    };
    let mut all: Option<Report> = None;
    for target in targets {
        *ctx.bin.borrow_mut() = target;
        let (report, tests) = fix_program(ctx, &wanted, likely, import);
        seen(&report, tests.as_ref());
        all = Some(match all {
            None => report,
            Some(all) => merge_fixes(all, report),
        });
    }
    *ctx.bin.borrow_mut() = None;
    all.unwrap_or_else(Report::new)
}

/// Two programs' `fix` reports as one: summed counts, both programs'
/// diagnostics once each.
fn merge_fixes(mut all: Report, report: Report) -> Report {
    let sum =
        |key: &str| all.data[key].as_u64().unwrap_or(0) + report.data[key].as_u64().unwrap_or(0);
    let fixes = sum("fixes");
    let iterations = all.data["iterations"]
        .as_u64()
        .max(report.data["iterations"].as_u64());
    let list = |key: &str| -> Vec<serde_json::Value> {
        let mut list = all.data[key].as_array().cloned().unwrap_or_default();
        for value in report.data[key].as_array().into_iter().flatten() {
            if !list.contains(value) {
                list.push(value.clone());
            }
        }
        list
    };
    let data = json!({
        "fixes": fixes,
        "iterations": iterations,
        "files": list("files"),
        "reverted": all.data["reverted"] == json!(true) || report.data["reverted"] == json!(true),
        "reverted_files": list("reverted_files"),
        "format_errors": list("format_errors"),
        "formatted_only": list("formatted_only"),
    });
    let applied = |text: &Option<String>| {
        text.as_deref()
            .is_none_or(|text| text.starts_with("applied ") && text.lines().count() == 1)
    };
    all.text = if applied(&all.text) && applied(&report.text) && report.status == Status::Ok {
        Some(format!(
            "applied {fixes} fix(es) in {} iteration(s)\n",
            iterations.unwrap_or(0)
        ))
    } else {
        Some(all.text.unwrap_or_default() + report.text.as_deref().unwrap_or(""))
    };
    if all.status == Status::Ok {
        all.status = report.status;
    }
    absorb(&mut all, &report);
    all.data = data;
    all
}

/// Add `other`'s diagnostics to `report`, each once, renumbering its files.
fn absorb(report: &mut Report, other: &Report) {
    let key = |sources: &SourceMap, diag: &Diagnostic| {
        let span = diag.primary_span();
        let path = (!span.is_dummy() && (span.file.0 as usize) < sources.files().len())
            .then(|| sources.path(span.file).to_path_buf());
        (
            diag.code.to_string(),
            diag.message.clone(),
            path,
            span.lo,
            span.hi,
        )
    };
    let seen: std::collections::HashSet<_> = report
        .diagnostics
        .iter()
        .map(|diag| key(&report.sources, diag))
        .collect();
    for diag in &other.diagnostics {
        if seen.contains(&key(&other.sources, diag)) {
            continue;
        }
        let mut diag = diag.clone();
        let mut rehome = |span: &mut shiba_span::Span| {
            if span.is_dummy() || (span.file.0 as usize) >= other.sources.files().len() {
                return;
            }
            let path = other.sources.path(span.file);
            span.file = (0..report.sources.files().len() as u32)
                .map(FileId)
                .find(|&id| report.sources.path(id) == path)
                .unwrap_or_else(|| {
                    report
                        .sources
                        .add_file(path, other.sources.text(span.file).to_string())
                });
        };
        for (span, _) in &mut diag.spans {
            rehome(span);
        }
        for fix in &mut diag.fixes {
            rehome(&mut fix.span);
        }
        report.diagnostics.push(diag);
    }
}

/// Whether `text` may have code that is not there in tests: a `not(..)` with `test` in it.
pub fn lacks_code(text: &str) -> bool {
    text.split("not(").skip(1).any(|rest| {
        let mut depth = 1;
        let end = rest.find(|ch| {
            depth += i32::from(ch == '(') - i32::from(ch == ')');
            depth == 0
        });
        rest[..end.unwrap_or(rest.len())].contains("test")
    })
}

/// [`fix`] for the program `ctx.bin` selects.
fn fix_program(
    ctx: &Context,
    wanted: &[PathBuf],
    likely: &[String],
    import: bool,
) -> (Report, Option<Report>) {
    let once = import
        && ctx.root_files().is_ok_and(|source| {
            let read = |file: &Path| std::fs::read_to_string(file);
            (source.files.iter()).all(|file| read(&file.path).is_ok_and(|text| !lacks_code(&text)))
        });
    let tests = std::cell::RefCell::new(None);
    let check = |ctx: &Context| {
        if once {
            return ctx.check_all_code();
        }
        let mut report = ctx.compile_limited(Emit::Check, usize::MAX);
        *tests.borrow_mut() = ctx.add_test_diagnostics(&mut report);
        report
    };
    // Each check also digests every body, so a rewrite that changes what
    // its body means is taken back.
    ctx.digests.set(true);
    let mut report = check(ctx);
    let before = counts(&report);
    let before_by_file = errors_by_file(&report);
    let mut applied = 0;
    let mut iterations = 0;
    let mut touched: Vec<String> = Vec::new();
    let mut per_file: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let mut originals: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
    let mut verdicts = Verdicts::default();
    // Spliced fix text keeps its source indentation.
    let mut reformatted = false;
    let mut format_errors: Vec<String> = Vec::new();
    let scope: Vec<PathBuf> = ctx
        .root_files()
        .map(|source| {
            source
                .files
                .iter()
                .filter(|f| picked(wanted, &f.path))
                .map(|f| f.path.clone())
                .collect()
        })
        .unwrap_or_default();
    // Every file in scope ends at an fmt fixed point, fixed or not.
    let mut formatted_only: Vec<String> = Vec::new();
    let mut settle = |touched: &[String], reformatted: &mut bool, errors: &mut Vec<String>| {
        for path in &scope {
            let name = path.display().to_string();
            match format_in_place(path) {
                Ok(true) => {
                    *reformatted = true;
                    if !touched.contains(&name) && !formatted_only.contains(&name) {
                        formatted_only.push(name);
                    }
                }
                Ok(false) => {}
                Err(why) => {
                    if !errors.contains(&why) {
                        errors.push(why);
                    }
                }
            }
        }
    };
    while iterations < if import { 1 } else { 40 } {
        iterations += 1;
        let mut units = units_of(ctx, &report, wanted, likely, import);
        inject(&mut units);
        let units = verdicts.choose(&report, units);
        if units.is_empty() {
            break;
        }
        let edits: Vec<Edit> = units.iter().flat_map(|unit| unit.edits.clone()).collect();
        let mut written = match apply(&report.sources, edits, &mut originals) {
            Ok(written) => written,
            Err(why) => return (Report::internal(why), None),
        };
        // An import has one pass, so no later one needs the places of this check: it reads the
        // files in their last form.
        if import {
            settle(&[], &mut reformatted, &mut format_errors);
        }
        let mut after = check(ctx);
        let bad = verdicts.judge(&report, &after, &units);
        if !bad.is_empty() {
            // Take back the bad units alone: each file again from its text
            // before this pass, with the good units only.
            let good: Vec<Edit> = units
                .iter()
                .enumerate()
                .filter(|(at, _)| !bad.contains(at))
                .flat_map(|(_, unit)| unit.edits.clone())
                .collect();
            written = match rewrite(&report.sources, &units, &bad, good, &mut originals) {
                Ok(written) => written,
                Err(why) => return (Report::internal(why), None),
            };
            if bad.len() == units.len() {
                // Every file is as `report` has it.
                continue;
            }
            if import {
                settle(&[], &mut reformatted, &mut format_errors);
            }
            after = check(ctx);
        }
        reformatted = false;
        report = after;
        for (path, count) in written {
            applied += count;
            *per_file.entry(path.clone()).or_default() += count;
            let path = path.display().to_string();
            if count > 0 && !touched.contains(&path) {
                touched.push(path);
            }
        }
    }
    ctx.digests.set(false);
    format_errors.clear();
    settle(&touched, &mut reformatted, &mut format_errors);
    if reformatted {
        report = check(ctx);
    }
    let after = counts(&report);
    let mut reverted = false;
    let mut reverted_files: Vec<String> = Vec::new();
    if applied > 0 && !progressed(before, after) {
        // One bad rewrite must not undo the whole package. Restore only the
        // files whose fixes added an error, and keep the rest if that earns
        // its edits.
        let offenders = offenders(&originals, &before_by_file, &errors_by_file(&report));
        let locations = error_locations(&report);
        let undone = applied;
        let mut kept_edits = false;
        if !offenders.is_empty() {
            if let Err(why) = restore(&originals, &offenders) {
                return (Report::internal(why), None);
            }
            report = check(ctx);
            let kept: usize = per_file
                .iter()
                .filter(|(path, _)| !offenders.contains(path))
                .map(|(_, count)| count)
                .sum();
            if kept > 0 && progressed(before, counts(&report)) {
                for path in &offenders {
                    per_file.remove(path);
                    touched.retain(|touched| Path::new(touched) != path.as_path());
                }
                reverted_files = offenders
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect();
                applied = kept;
                report.text = Some(format!(
                    "applied {kept} fix(es); reverted {} file(s) whose fixes added errors: {}\n",
                    reverted_files.len(),
                    reverted_files.join(", ")
                ));
                kept_edits = true;
            }
        }
        if !kept_edits {
            let all: Vec<PathBuf> = originals.keys().cloned().collect();
            if let Err(why) = restore(&originals, &all) {
                return (Report::internal(why), None);
            }
            reverted = true;
            report = check(ctx);
            let at = if locations.is_empty() {
                String::new()
            } else {
                format!(" (at {})", locations.join(", "))
            };
            report.text = Some(format!(
                "reverted {undone} fix(es): {} error(s) and {} warning(s) became {} and {}{at}\n",
                before.0, before.1, after.0, after.1
            ));
            applied = 0;
            touched.clear();
            reverted_files.clear();
        }
    } else if report.status == Status::Ok {
        report.text = Some(format!(
            "applied {applied} fix(es) in {iterations} iteration(s)\n"
        ));
    }
    // A revert put non-canonical text back.
    let mut resettled = false;
    settle(&touched, &mut resettled, &mut format_errors);
    if resettled {
        let text = report.text.take();
        report = check(ctx);
        report.text = text;
    }
    if !verdicts.taken_back.is_empty() {
        let note = format!(
            "took back {} fix(es) that changed what their code means: {}\n",
            verdicts.taken_back.len(),
            verdicts.taken_back.join("; ")
        );
        report.text = Some(report.text.take().unwrap_or_default() + &note);
    }
    // A file that would not format keeps fix's own rewrite.
    if !format_errors.is_empty() {
        let note = format!("not formatted: {}\n", format_errors.join("; "));
        report.text = Some(report.text.take().unwrap_or_default() + &note);
    }
    report.data = json!({
        "fixes": applied,
        "iterations": iterations,
        "files": touched,
        "reverted": reverted,
        "reverted_files": reverted_files,
        "taken_back": verdicts.taken_back,
        "format_errors": format_errors,
        "formatted_only": formatted_only,
    });
    (report, tests.into_inner())
}

/// What `fix` learned of each rewrite it tried: those it took back
/// for good, and those it applies one per body after their body changed
/// with others.
#[derive(Default)]
struct Verdicts {
    refused: BTreeSet<String>,
    solo: BTreeSet<String>,
    /// `path:line: name`, for the report.
    taken_back: Vec<String>,
}

impl Verdicts {
    /// The units of this pass: none refused, and one per body that holds a
    /// unit applied alone.
    fn choose(&self, report: &Report, units: Vec<Unit>) -> Vec<Unit> {
        let mut alone: BTreeSet<usize> = BTreeSet::new();
        for unit in &units {
            if self.solo.contains(&signature(&report.sources, unit)) {
                alone.extend(bodies_of(report, unit));
            }
        }
        let mut taken: BTreeSet<usize> = BTreeSet::new();
        let mut chosen = Vec::new();
        for unit in units {
            if self.refused.contains(&signature(&report.sources, &unit)) {
                continue;
            }
            let bodies = bodies_of(report, &unit);
            if bodies.iter().any(|body| alone.contains(body)) {
                if bodies.iter().any(|body| taken.contains(body)) {
                    continue;
                }
                taken.extend(bodies);
            }
            chosen.push(unit);
        }
        chosen
    }

    /// The indices of `units` to take back: a rewrite that does not parse to
    /// its idiom's node, or whose body's digest changed beyond the deltas of
    /// the units in it.
    fn judge(&mut self, before: &Report, after: &Report, units: &[Unit]) -> BTreeSet<usize> {
        let mut bad = BTreeSet::new();
        let mut parsed: BTreeMap<u32, Option<Vec<Node>>> = BTreeMap::new();
        let mut bodies: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (at, unit) in units.iter().enumerate() {
            if !unit.verify {
                continue;
            }
            let contract = unit.name.as_deref().and_then(shiba_driver::idiom_contract);
            if let Some(contract) = contract.filter(|contract| !contract.nodes.is_empty()) {
                if !parses_as(&before.sources, units, at, &contract, &mut parsed) {
                    if std::env::var_os("SHIBA_FIX_DEBUG").is_some() {
                        eprintln!("PARSE {:?}", unit.name);
                    }
                    bad.insert(at);
                    self.refuse(before, unit);
                    continue;
                }
            }
            for body in bodies_of(before, unit) {
                bodies.entry(body).or_default().push(at);
            }
        }
        let lost = !before.digests.is_empty() && after.digests.is_empty();
        let old_keys = keys(&before.digests);
        let new_at: std::collections::HashMap<_, usize> = keys(&after.digests)
            .into_iter()
            .enumerate()
            .map(|(at, key)| (key, at))
            .collect();
        for (body, members) in bodies {
            let delta: BTreeSet<&str> = members
                .iter()
                .filter_map(|&at| units[at].name.as_deref())
                .filter_map(shiba_driver::idiom_contract)
                .flat_map(|contract| contract.delta.iter().copied())
                .collect();
            let old = &before.digests[body];
            let new = new_at.get(&old_keys[body]).copied();
            let same =
                new.is_some_and(|new| same_meaning(&old.facts, &after.digests[new].facts, &delta));
            if same {
                continue;
            }
            if std::env::var_os("SHIBA_FIX_DEBUG").is_some() {
                let names: Vec<_> = members.iter().map(|&at| units[at].name.clone()).collect();
                eprintln!(
                    "DIGEST {} {names:?}\n  before {:?}\n  after {:?}",
                    old.name,
                    old.facts,
                    new.map(|new| &after.digests[new].facts)
                );
            }
            // A body with no digest after and no error of its own lost it to
            // another body's error (a `cfg(test)` body's digest needs an
            // error-free build): its unit is tried again.
            let blamed = new.is_some() || erred_in(before, after, units, old);
            bad.extend(members.iter().copied());
            for &at in &members {
                // Alone in its body, the unit is the cause; with others, each
                // is tried alone.
                let again = !blamed && !self.solo.contains(&signature(&before.sources, &units[at]));
                // Every digest lost to this pass's one unit is its doing: tried
                // again it would lose them again, for all 40 passes.
                if units.len() == 1 || (members.len() == 1 && !lost && !again) {
                    self.refuse(before, &units[at]);
                } else {
                    self.solo.insert(signature(&before.sources, &units[at]));
                }
            }
        }
        bad
    }

    fn refuse(&mut self, report: &Report, unit: &Unit) {
        self.refused.insert(signature(&report.sources, unit));
        let (lo, _) = extent(&unit.edits);
        let file = unit.edits[0].file;
        let line = report.sources.text(file)[..lo as usize]
            .matches('\n')
            .count()
            + 1;
        self.taken_back.push(format!(
            "{}:{line}: {}",
            report.sources.path(file).display(),
            unit.name.as_deref().unwrap_or("fix")
        ));
        if std::env::var_os("SHIBA_FIX_DEBUG").is_some() {
            let text = report.sources.text(file);
            for edit in &unit.edits {
                let old = text.get(edit.lo as usize..edit.hi as usize).unwrap_or("");
                eprintln!(
                    "TAKEN {}\n  old {old:?}\n  new {:?}",
                    self.taken_back.last().expect("pushed"),
                    edit.text
                );
            }
        }
    }
}

/// A unit by what it rewrites, not where: its file, name, each edit's old
/// and new text, and the line it starts on.
fn signature(sources: &SourceMap, unit: &Unit) -> String {
    let file = unit.edits[0].file;
    if (file.0 as usize) >= sources.files().len() {
        let made = unit
            .edits
            .iter()
            .map(|edit| format!("{:?}{}", edit.path, edit.text));
        return made.collect();
    }
    let text = sources.text(file);
    let (lo, _) = extent(&unit.edits);
    let start = text[..lo as usize].rfind('\n').map_or(0, |at| at + 1);
    let end = text[lo as usize..]
        .find('\n')
        .map_or(text.len(), |at| lo as usize + at);
    let mut sign = format!(
        "{}\u{0}{}\u{0}{}",
        sources.path(file).display(),
        unit.name.as_deref().unwrap_or(""),
        &text[start..end]
    );
    for edit in &unit.edits {
        let old = text.get(edit.lo as usize..edit.hi as usize).unwrap_or("");
        sign.push_str(&format!("\u{0}{old}\u{0}{}", edit.text));
    }
    sign
}

/// The innermost digested body that holds `unit`, by index; for a unit
/// across bodies (`mutex_atomic`), that of each edit.
fn bodies_of(report: &Report, unit: &Unit) -> Vec<usize> {
    let within = |edits: &[Edit]| {
        let edit = edits.first()?;
        if (edit.file.0 as usize) >= report.sources.files().len() {
            return None;
        }
        let path = report.sources.path(edit.file);
        let (lo, hi) = extent(edits);
        report
            .digests
            .iter()
            .enumerate()
            .filter(|(_, body)| body.path == path && body.lo <= lo && hi <= body.hi)
            .min_by_key(|(_, body)| body.hi - body.lo)
            .map(|(at, _)| at)
    };
    let one = unit
        .edits
        .iter()
        .all(|edit| edit.file == unit.edits[0].file);
    if let Some(body) = within(&unit.edits).filter(|_| one) {
        return vec![body];
    }
    let mut found: Vec<usize> = unit
        .edits
        .iter()
        .filter_map(|edit| within(std::slice::from_ref(edit)))
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// Each body's place among the digests: its file, name and how many bodies
/// of that name the file has before it.
fn keys(digests: &[shiba_driver::BodyDigest]) -> Vec<(PathBuf, String, usize)> {
    let mut order: Vec<usize> = (0..digests.len()).collect();
    order.sort_by(|&a, &b| {
        let (a, b) = (&digests[a], &digests[b]);
        (&a.path, &a.name, a.lo).cmp(&(&b.path, &b.name, b.lo))
    });
    let mut keys = vec![(PathBuf::new(), String::new(), 0); digests.len()];
    let mut previous: Option<usize> = None;
    for at in order {
        let body = &digests[at];
        let rank = match previous {
            Some(last) if digests[last].path == body.path && digests[last].name == body.name => {
                keys[last].2 + 1
            }
            _ => 0,
        };
        keys[at] = (body.path.clone(), body.name.clone(), rank);
        previous = Some(at);
    }
    keys
}

/// Whether `after` has an error inside `body`, moved by the pass's edits.
fn erred_in(
    before: &Report,
    after: &Report,
    units: &[Unit],
    body: &shiba_driver::BodyDigest,
) -> bool {
    let moved = |at: u32| {
        let shift: i64 = units
            .iter()
            .flat_map(|unit| &unit.edits)
            .filter(|edit| {
                edit.path.is_none()
                    && (edit.file.0 as usize) < before.sources.files().len()
                    && before.sources.path(edit.file) == body.path
                    && edit.hi <= at
            })
            .map(|edit| edit.text.len() as i64 - i64::from(edit.hi - edit.lo))
            .sum();
        (i64::from(at) + shift) as u32
    };
    let (lo, hi) = (moved(body.lo), moved(body.hi));
    after.diagnostics.iter().any(|diag| {
        let span = diag.primary_span();
        diag.severity == Severity::Error
            && !span.is_dummy()
            && (span.file.0 as usize) < after.sources.files().len()
            && after.sources.path(span.file) == body.path
            && lo <= span.lo
            && span.lo < hi
    })
}

/// Whether two digests agree on every fact whose kind `delta` does not name.
/// A `callable` delta lets a generic argument go from `{closure}` to `fn f`.
fn same_meaning(before: &[String], after: &[String], delta: &BTreeSet<&str>) -> bool {
    let kept = |fact: &&String| !delta.contains(fact.split(' ').next().unwrap_or(""));
    if !delta.contains("callable") {
        return before.iter().filter(kept).eq(after.iter().filter(kept));
    }
    let norm = |list: &[String]| {
        let mut out: Vec<String> = list
            .iter()
            .filter(kept)
            .map(|f| erase_callables(f))
            .collect();
        out.sort();
        out
    };
    norm(before) == norm(after)
}

/// `fact` with each top-level item of a `[..]` generic list that is a
/// closure or fn item written `{callable}`.
fn erase_callables(fact: &str) -> String {
    let mut out = String::with_capacity(fact.len());
    let mut depth = 0usize;
    let mut item = String::new();
    let flush = |item: &mut String, out: &mut String| {
        let lead = item.len() - item.trim_start().len();
        let body = item.trim_start();
        out.push_str(&item[..lead]);
        if body == "{closure}" || body.starts_with("fn ") {
            out.push_str("{callable}");
        } else {
            out.push_str(body);
        }
        item.clear();
    };
    let mut nest = 0usize;
    let mut prev = ' ';
    for ch in fact.chars() {
        let arrow = ch == '>' && prev == '-';
        prev = ch;
        if arrow {
            item.push(ch);
            continue;
        }
        if depth == 0 {
            out.push(ch);
            if ch == '[' {
                depth = 1;
            }
            continue;
        }
        match ch {
            '[' | '<' | '(' => nest += 1,
            ']' | '>' | ')' if nest > 0 => nest -= 1,
            ']' => {
                flush(&mut item, &mut out);
                out.push(ch);
                depth = 0;
                continue;
            }
            ',' if nest == 0 => {
                flush(&mut item, &mut out);
                out.push(ch);
                continue;
            }
            _ => {}
        }
        item.push(ch);
    }
    out.push_str(&item);
    out
}

/// An AST node of a rewritten file: its span and kind.
struct Node {
    lo: u32,
    hi: u32,
    kind: &'static str,
}

/// Whether unit `at` of `units`, spliced into its file with every other
/// unit of the pass, parses to a node its contract names.
fn parses_as(
    sources: &SourceMap,
    units: &[Unit],
    at: usize,
    contract: &shiba_driver::IdiomContract,
    parsed: &mut BTreeMap<u32, Option<Vec<Node>>>,
) -> bool {
    let unit = &units[at];
    let file = unit.edits[0].file;
    // The unit's first and last edits carry marks, found after the splice.
    let (lo, hi) = extent(&unit.edits);
    let mut edits: Vec<Edit> = units
        .iter()
        .flat_map(|unit| unit.edits.iter())
        .filter(|edit| edit.file == file && edit.path.is_none())
        .cloned()
        .collect();
    let first = edits.iter().position(|edit| {
        unit.edits
            .iter()
            .any(|own| own.lo == edit.lo && own.hi == edit.hi && own.text == edit.text)
            && edit.lo == lo
    });
    let last = edits.iter().rposition(|edit| {
        unit.edits
            .iter()
            .any(|own| own.lo == edit.lo && own.hi == edit.hi && own.text == edit.text)
            && edit.hi == hi
    });
    let (Some(first), Some(last)) = (first, last) else {
        return false;
    };
    edits[first].text.insert(0, '\u{2}');
    edits[last].text.push('\u{3}');
    let marked = splice(sources.text(file), edits).0;
    let (Some(start), Some(end)) = (marked.find('\u{2}'), marked.find('\u{3}')) else {
        return false;
    };
    let text: String = marked
        .chars()
        .filter(|&c| c != '\u{2}' && c != '\u{3}')
        .collect();
    let end = end - 1;
    let Some(nodes) = parsed
        .entry(file.0)
        .or_insert_with(|| nodes_of(&text))
        .as_ref()
    else {
        return false;
    };
    let mut spans = vec![(start, end)];
    // Outer whitespace and parentheses aside.
    loop {
        let (mut lo, mut hi) = *spans.last().expect("one span");
        while lo < hi && text.as_bytes()[lo].is_ascii_whitespace() {
            lo += 1;
        }
        while hi > lo && text.as_bytes()[hi - 1].is_ascii_whitespace() {
            hi -= 1;
        }
        spans.push((lo, hi));
        if hi - lo >= 2 && text.as_bytes()[lo] == b'(' && text.as_bytes()[hi - 1] == b')' {
            spans.push((lo + 1, hi - 1));
        } else {
            break;
        }
    }
    nodes
        .iter()
        .filter(|node| contract.nodes.contains(&node.kind))
        .any(|node| {
            let (lo, mut hi) = (node.lo as usize, node.hi as usize);
            // A `let` statement's span takes its newline.
            while hi > lo && text.as_bytes()[hi - 1].is_ascii_whitespace() {
                hi -= 1;
            }
            spans.iter().any(|&(start, end)| {
                if contract.exact {
                    (lo, hi) == (start, end)
                } else {
                    (lo <= start && end <= hi) || (start <= lo && hi <= end)
                }
            })
        })
}

/// Every expression, `let` and `impl` of `text`, or `None` when it does not parse.
fn nodes_of(text: &str) -> Option<Vec<Node>> {
    struct Nodes(Vec<Node>);
    impl<'ast> shiba_ast::visit::Visitor<'ast> for Nodes {
        fn walk_expr(&mut self, expr: &'ast shiba_ast::Expr) {
            use shiba_ast::ExprKind as E;
            let kind = match &expr.kind {
                E::Lit(_) => "lit",
                E::Path(..) => "path",
                E::Unary(..) => "unary",
                E::Binary(..) => "binary",
                E::Assign(..) => "assign",
                E::Call(..) => "call",
                E::MethodCall(..) => "method_call",
                E::Field(..) | E::TupleField(..) => "field",
                E::Index(..) => "index",
                E::Try(_) => "try",
                E::Cast(..) => "cast",
                E::Ref(..) => "ref",
                E::Deref(_) => "deref",
                E::Tuple(_) | E::Array(_) | E::ArrayRepeat(..) => "tuple",
                E::StructLit(..) => "struct_lit",
                E::Block(_) | E::Unsafe(_) => "block",
                E::If(..) | E::IfChain(..) => "if",
                E::Match(..) => "match",
                E::Loop(..) => "loop",
                E::While(..) | E::WhileChain(..) => "while",
                E::For(..) => "for",
                E::Closure(..) => "closure",
                E::Return(_) | E::Break(..) | E::Continue(_) => "jump",
                E::Range(..) => "range",
                E::Underscore => "underscore",
            };
            self.0.push(Node {
                lo: expr.span.lo,
                hi: expr.span.hi,
                kind,
            });
            shiba_ast::visit::walk::expr(self, expr);
        }

        fn walk_item(&mut self, item: &'ast shiba_ast::Item) {
            if let shiba_ast::ItemKind::Impl(_) = item.kind {
                self.0.push(Node {
                    lo: item.span.lo,
                    hi: item.span.hi,
                    kind: "impl",
                });
            }
            shiba_ast::visit::walk::item(self, item);
        }

        fn walk_pattern(&mut self, pat: &'ast shiba_ast::Pattern) {
            use shiba_ast::PatKind as P;
            match &pat.kind {
                P::Lit(_) => self.0.push(Node {
                    lo: pat.span.lo,
                    hi: pat.span.hi,
                    kind: "lit",
                }),
                P::Range(lo, hi, _) => {
                    self.walk_pattern(lo);
                    self.walk_pattern(hi);
                }
                P::Bind(_, _, _, Some(sub)) | P::Ref(_, sub) => self.walk_pattern(sub),
                P::TupleStruct(_, pats) | P::Tuple(pats) | P::Slice(pats) | P::Or(pats) => {
                    for pat in pats {
                        self.walk_pattern(pat);
                    }
                }
                P::Struct(_, fields, _) => {
                    for (_, pat) in fields {
                        self.walk_pattern(pat);
                    }
                }
                _ => {}
            }
        }

        fn walk_stmt(&mut self, stmt: &'ast shiba_ast::Stmt) {
            if let shiba_ast::StmtKind::Let(..) = stmt.kind {
                self.0.push(Node {
                    lo: stmt.span.lo,
                    hi: stmt.span.hi,
                    kind: "let",
                });
            }
            match &stmt.kind {
                shiba_ast::StmtKind::Let(_, _, value) => {
                    if let Some(value) = value {
                        self.walk_expr(value);
                    }
                }
                shiba_ast::StmtKind::Expr(expr) => self.walk_expr(expr),
                shiba_ast::StmtKind::Item(item) => self.walk_item(item),
            }
        }
    }
    let mut sources = SourceMap::new();
    let mut sink = ErrorSink::new();
    let id = sources.add_file("fix.shiba", text.to_string());
    let tokens = tokenize(id, sources.text(id), &mut sink);
    let parsed = parse_file(id, sources.text(id), &tokens, &mut sink);
    if sink
        .take()
        .iter()
        .any(|diag| diag.severity == Severity::Error)
    {
        return None;
    }
    let mut nodes = Nodes(Vec::new());
    shiba_ast::visit::Visitor::walk_file(&mut nodes, &parsed);
    Some(nodes.0)
}

/// A test-only hook (`SHIBA_FIX_INJECT=unparen`): bit-operator rewrites lose
/// their parentheses, so a test can see one taken back.
fn inject(units: &mut [Unit]) {
    if std::env::var("SHIBA_FIX_INJECT").as_deref() != Ok("unparen") {
        return;
    }
    for unit in units {
        if unit.name.as_deref() != Some("bit_operator") {
            continue;
        }
        for edit in &mut unit.edits {
            edit.text = match edit.text.as_str() {
                "(" | "))" => String::new(),
                "(!" => "!".to_string(),
                ")" => String::new(),
                text => text.trim_end_matches('(').to_string(),
            };
        }
    }
}

/// The files the bad units of a pass touched, written again from their text
/// before it with `good` alone.
fn rewrite(
    sources: &SourceMap,
    units: &[Unit],
    bad: &BTreeSet<usize>,
    good: Vec<Edit>,
    originals: &mut BTreeMap<PathBuf, Option<String>>,
) -> Result<Vec<(PathBuf, usize)>, String> {
    let files: BTreeSet<u32> = units
        .iter()
        .flat_map(|unit| unit.edits.iter())
        .filter(|edit| edit.path.is_none() && (edit.file.0 as usize) < sources.files().len())
        .map(|edit| edit.file.0)
        .collect();
    let redo: BTreeSet<u32> = bad
        .iter()
        .flat_map(|&at| units[at].edits.iter().map(|edit| edit.file.0))
        .collect();
    let mut written: Vec<(PathBuf, usize)> = good
        .iter()
        .filter_map(|edit| edit.path.as_ref().filter(|_| edit.kind == FixKind::Create))
        .map(|path| (PathBuf::from(path), 1))
        .collect();
    for file in files {
        let edits: Vec<Edit> = good
            .iter()
            .filter(|edit| edit.file.0 == file)
            .cloned()
            .collect();
        let path = sources.path(FileId(file)).to_path_buf();
        if !redo.contains(&file) {
            let count = edits.len();
            written.push((path, count));
            continue;
        }
        let (text, count) = splice(sources.text(FileId(file)), edits);
        originals
            .entry(path.clone())
            .or_insert_with(|| Some(sources.text(FileId(file)).to_string()));
        fs::write(&path, text).map_err(|why| format!("{}: {why}", path.display()))?;
        written.push((path, count));
    }
    Ok(written)
}

/// `text` with `edits` applied in descending byte order, skipping one that
/// overlaps an edit already applied; and how many applied.
fn splice(text: &str, mut edits: Vec<Edit>) -> (String, usize) {
    let mut text = text.to_string();
    let len = text.len() as u32;
    edits.sort_by_key(|item| std::cmp::Reverse((item.lo, item.hi)));
    let mut boundary = len;
    let mut count = 0;
    for edit in edits {
        let (lo, hi) = match edit.kind {
            FixKind::Insert => (edit.lo, edit.lo),
            FixKind::Replace | FixKind::Delete | FixKind::Create => (edit.lo, edit.hi),
        };
        if hi > boundary || hi > len || lo > hi {
            continue;
        }
        text.replace_range(lo as usize..hi as usize, &edit.text);
        boundary = lo;
        count += 1;
    }
    (text, count)
}

/// Rewrite `path` in canonical format when it parses cleanly. True if changed.
fn format_in_place(path: &Path) -> Result<bool, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        // Not UTF-8: the check has reported it (`E0009`).
        Err(why) if why.kind() == std::io::ErrorKind::InvalidData => return Ok(false),
        Err(why) => return Err(format!("{}: {why}", path.display())),
    };
    let mut sources = SourceMap::new();
    let mut sink = ErrorSink::new();
    let id = sources.add_file(path, text.clone());
    let tokens = tokenize(id, sources.text(id), &mut sink);
    let parsed = parse_file(id, sources.text(id), &tokens, &mut sink);
    let failed = sink
        .take()
        .iter()
        .any(|diag| diag.severity == Severity::Error);
    if failed || is_canonical(&parsed, &sources, &text) {
        return Ok(false);
    }
    let formatted = format_file(&parsed, &sources);
    fs::write(path, formatted).map_err(|why| format!("{}: {why}", path.display()))?;
    Ok(true)
}

/// A path as the filesystem spells it, so two spellings of one file compare
/// equal.
fn canon(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The files `only` names, canonicalised; empty means the whole package.
fn wanted(only: &[PathBuf]) -> Vec<PathBuf> {
    only.iter().map(|path| canon(path)).collect()
}

/// Whether `path` is below one of the files `wanted` names, or `wanted` is
/// empty.
fn picked(wanted: &[PathBuf], path: &Path) -> bool {
    wanted.is_empty() || wanted.iter().any(|w| canon(path).starts_with(w))
}

/// A usage error when one of `wanted` names no source file of the package.
fn missing(
    wanted: &[PathBuf],
    source: &PackageSource,
    name: &str,
    command: &str,
) -> Option<Report> {
    let miss = wanted.iter().find(|w| {
        !source
            .files
            .iter()
            .any(|f| canon(&f.path).starts_with(w.as_path()))
    })?;
    Some(Report::usage(format!(
        "`{}` holds no source file of package `{name}`; run `shibac {command}` from its package",
        miss.display()
    )))
}

/// The errors and warnings a compilation reported.
fn counts(report: &Report) -> (usize, usize) {
    let of = |severity| {
        report
            .diagnostics
            .iter()
            .filter(|diag| diag.severity == severity)
            .count()
    };
    (of(Severity::Error), of(Severity::Warning))
}

/// How many errors each file's primary span reports.
fn errors_by_file(report: &Report) -> BTreeMap<PathBuf, usize> {
    let mut counts: BTreeMap<PathBuf, usize> = BTreeMap::new();
    for diag in &report.diagnostics {
        if diag.severity != Severity::Error {
            continue;
        }
        let span = diag.primary_span();
        if span.is_dummy() || span.file.0 as usize >= report.sources.files().len() {
            continue;
        }
        *counts
            .entry(report.sources.path(span.file).to_path_buf())
            .or_default() += 1;
    }
    counts
}

/// The files whose fixes added an error, given each file's error count before
/// and after.
fn offenders(
    originals: &BTreeMap<PathBuf, Option<String>>,
    before: &BTreeMap<PathBuf, usize>,
    after: &BTreeMap<PathBuf, usize>,
) -> Vec<PathBuf> {
    originals
        .keys()
        .filter(|path| {
            after.get(*path).copied().unwrap_or(0) > before.get(*path).copied().unwrap_or(0)
        })
        .cloned()
        .collect()
}

/// Up to three of the report's errors: `file:line: code message`.
fn error_locations(report: &Report) -> Vec<String> {
    report
        .diagnostics
        .iter()
        .filter(|diag| diag.severity == Severity::Error)
        .filter_map(|diag| {
            let span = diag.primary_span();
            if span.is_dummy() || span.file.0 as usize >= report.sources.files().len() {
                return None;
            }
            let loc = report.sources.lookup(span);
            Some(format!(
                "{}:{}: {} {}",
                report.sources.path_str(span.file),
                loc.line,
                diag.code,
                diag.message
            ))
        })
        .take(3)
        .collect()
}

/// Put back the text `originals` recorded for `paths`; a file a fix created is
/// deleted again.
fn restore(originals: &BTreeMap<PathBuf, Option<String>>, paths: &[PathBuf]) -> Result<(), String> {
    for path in paths {
        let Some(text) = originals.get(path) else {
            continue;
        };
        let result = match text {
            Some(text) => fs::write(path, text),
            None => match fs::remove_file(path) {
                Err(why) if why.kind() != std::io::ErrorKind::NotFound => Err(why),
                _ => Ok(()),
            },
        };
        if let Err(why) = result {
            return Err(format!("{}: {why}", path.display()));
        }
    }
    Ok(())
}

/// Whether a fix run earned its edits: it removed a diagnostic and added none.
///
/// A warning counts, because `W0006`'s import is the fix `shibac fix` exists to
/// apply and it never changes the error count of a file that has an error.
/// Fewer errors is progress whatever the warnings do: an error stops the
/// passes that report them, so the last one fixed uncovers every warning.
fn progressed(before: (usize, usize), after: (usize, usize)) -> bool {
    after.0 < before.0 || (after.0 == before.0 && after.1 < before.1)
}

/// `shibac api`.
pub fn api(ctx: &Context, package: Option<&str>, docs: bool, item: Option<&str>) -> Report {
    let (wanted, module) = split_module(package);
    let (name, root) = match wanted {
        None => (
            ctx.root_package().manifest.package.name.clone(),
            ctx.root.clone(),
        ),
        // `std` ships with the toolchain, so it is never in the graph.
        Some("std") => match &ctx.std_path {
            Some(std) => {
                let dependency = |name: &str| {
                    ctx.mounts().iter().any(|mount| mount == name)
                        || (ctx.packages.iter())
                            .any(|package| package.manifest.package.name == name)
                };
                if let Some(report) = not_std(std, &module, &dependency) {
                    return report;
                }
                ("std".to_string(), std.clone())
            }
            None => return Report::usage("`std` is not installed next to this `shibac`"),
        },
        Some(wanted) if ctx.is_off(wanted).is_some() => {
            return Report::usage(ctx.is_off(wanted).unwrap_or_default());
        }
        // The root's mount (a renamed dependency's key) first, then the name.
        Some(wanted) => match (ctx.mounts().iter().position(|mount| mount == wanted))
            .or_else(|| {
                (ctx.packages.iter()).position(|package| package.manifest.package.name == wanted)
            })
            .map(|index| &ctx.packages[index])
        {
            Some(package) => (package.manifest.package.name.clone(), package.root.clone()),
            None if Path::new(wanted).is_dir() => {
                let root = PathBuf::from(wanted);
                let name = manifest_name(&root).unwrap_or_else(|| wanted.to_string());
                (name, root)
            }
            None if bundled_package(ctx.std_path.as_deref(), wanted).is_some() => {
                let root = bundled_package(ctx.std_path.as_deref(), wanted).unwrap_or_default();
                (wanted.to_string(), root)
            }
            None => {
                return Report::usage(format!("`{wanted}` is not a dependency or a directory"));
            }
        },
    };
    api_of(&name, &root, &module, docs, item)
}

/// The most matches `shibac api --search` prints.
const SEARCH_MAX: usize = 100;

/// `shibac api --search WORD`: the items of `std` and every package of the
/// graph whose path or doc comment holds `word`, ignoring case.
pub fn search(ctx: &Context, word: &str) -> Report {
    let mut roots: Vec<(String, PathBuf)> = Vec::new();
    if let Some(std) = &ctx.std_path {
        roots.push(("std".to_string(), std.clone()));
    }
    for package in &ctx.packages {
        roots.push((package.manifest.package.name.clone(), package.root.clone()));
    }
    search_in(&roots, word)
}

/// [`search`] with no package: `std` alone.
pub fn search_std(std_path: Option<PathBuf>, word: &str) -> Report {
    match std_path {
        Some(std) => search_in(&[("std".to_string(), std)], word),
        None => Report::usage("`std` is not installed next to this `shibac`"),
    }
}

fn search_in(roots: &[(String, PathBuf)], word: &str) -> Report {
    let needle = word.to_lowercase();
    let mut lines: Vec<(String, String)> = Vec::new();
    let mut sources = SourceMap::new();
    let mut sink = ErrorSink::new();
    for (name, root) in roots {
        let source = match load(name, root) {
            Ok(source) => source,
            Err(report) => return report,
        };
        let hidden = hidden_in(&source);
        for file in &source.files {
            let Ok(source_text) = fs::read_to_string(&file.path) else {
                continue;
            };
            let id = sources.add_file(&file.path, source_text);
            let tokens = tokenize(id, sources.text(id), &mut sink);
            let mut parsed = parse_file(id, sources.text(id), &tokens, &mut sink);
            shiba_resolve::expand(&mut parsed, id, &mut ErrorSink::new());
            let mut module = vec![name.clone()];
            module.extend(
                file.module
                    .0
                    .iter()
                    .map(|segment| segment.as_str().to_string()),
            );
            let module = module.join("::");
            for signature in api_signatures(
                &parsed,
                &sources,
                hidden.get(&file.path).map_or(&[][..], Vec::as_slice),
            ) {
                let path = format!("{module}::{}", signature.path);
                let found = path.to_lowercase().contains(&needle)
                    || (signature.full_doc.as_deref())
                        .is_some_and(|doc| doc.to_lowercase().contains(&needle));
                if found {
                    lines.push((path, signature.text));
                }
            }
        }
    }
    let total = lines.len();
    lines.truncate(SEARCH_MAX);
    let mut text = String::new();
    for (path, signature) in &lines {
        text.push_str(&format!("{path}: {signature}\n"));
    }
    if total == 0 {
        text = format!("no item matches `{word}`\n");
    } else if total > lines.len() {
        text.push_str(&format!(
            "… {} more; a longer word narrows it\n",
            total - lines.len()
        ));
    }
    let mut report = Report::new();
    report.text = Some(text);
    report.data = json!({
        "search": word,
        "matches": lines.iter().map(|(path, signature)| json!({"path": path, "signature": signature})).collect::<Vec<_>>(),
        "total": total,
    });
    report
}

/// `shibac api std[::module]` with no manifest above the working directory:
/// `std` ships with the toolchain, so it answers without a package.
pub fn api_std(std_path: Option<PathBuf>, package: &str, docs: bool, item: Option<&str>) -> Report {
    let (_, module) = split_module(Some(package));
    let Some(std) = std_path else {
        return Report::usage("`std` is not installed next to this `shibac`");
    };
    if let Some(report) = not_std(&std, &module, &|_| false) {
        return report;
    }
    api_of("std", &std, &module, docs, item)
}

/// `shibac api <package>[::module]` outside any package, for a package the
/// toolchain ships beside `std`.
pub fn api_bundled(
    std_path: Option<PathBuf>,
    package: &str,
    docs: bool,
    item: Option<&str>,
) -> Option<Report> {
    let (Some(name), module) = split_module(Some(package)) else {
        return None;
    };
    let root = bundled_package(std_path.as_deref(), name)?;
    Some(api_of(name, &root, &module, docs, item))
}

/// The package `name` the toolchain ships beside `std`: `<std>/../packages/<name>`.
fn bundled_package(std: Option<&Path>, name: &str) -> Option<PathBuf> {
    let dir = std?.parent()?.join("packages").join(name);
    let dir = dir.join(shiba_pkg::MANIFEST).is_file().then_some(dir)?;
    Some(fs::canonicalize(&dir).unwrap_or(dir))
}

/// `std::http::v2` where `http` is a package, not a module of `std`:
/// the path to ask instead. `dependency` says whether the current package
/// depends on it.
fn not_std(std: &Path, module: &[&str], dependency: &dyn Fn(&str) -> bool) -> Option<Report> {
    let first = *module.first()?;
    let src = std.join("src");
    if src.join(format!("{first}.shiba")).is_file() || src.join(first).is_dir() {
        return None;
    }
    let bundled = bundled_package(Some(std), first);
    if bundled.is_none() && !dependency(first) {
        return None;
    }
    let asked = module.join("::");
    let mut message =
        format!("`{first}` is a package, not a module of `std`: run `shibac api {asked}`");
    if let (false, Some(dir)) = (dependency(first), bundled) {
        message.push_str(&format!(
            " (to use it, `shibac add {first} --path {}`)",
            dir.display()
        ));
    }
    Some(Report::usage(message))
}

/// The package a `shibac api` argument names, and the module below it.
fn split_module(package: Option<&str>) -> (Option<&str>, Vec<&str>) {
    let Some(package) = package else {
        return (None, Vec::new());
    };
    let mut parts = package.split("::");
    (parts.next(), parts.collect())
}

/// Print one package's public API, or the part of it in `module`.
fn api_of(name: &str, root: &Path, module: &[&str], docs: bool, flag: Option<&str>) -> Report {
    let source = match load(name, root) {
        Ok(source) => source,
        Err(report) => return report,
    };
    let src = root.join("src");
    // An item path (`std::json::Object`) names no module, so its last segment
    // is an item of the module above it. The leading segments name files; the
    // rest descend through inline `mod`s.
    let asked = module.to_vec();
    let at_file = (0..=asked.len())
        .rev()
        .find(|&n| {
            n == 0
                || source
                    .files
                    .iter()
                    .any(|file| module_matches(&file.path, &src, &asked[..n]))
        })
        .unwrap_or(0);
    let rest = &asked[at_file..];
    let mut sources = SourceMap::new();
    let mut sink = ErrorSink::new();
    // Every module file, parsed once: the signatures and the aliases both read
    // from these. A `pub use m::*` adds the file of `m`.
    let mut parsed_files = Vec::new();
    let mut parsed_paths = Vec::new();
    let mut queue: Vec<PathBuf> = source
        .files
        .iter()
        .filter(|file| module_matches(&file.path, &src, &asked[..at_file]))
        .map(|file| file.path.clone())
        .collect();
    let mut seen = queue.clone();
    let mut next = 0;
    while next < queue.len() {
        let path = queue[next].clone();
        next += 1;
        let source_text = match read_source(&path) {
            Ok(text) => text,
            Err(report) => return report,
        };
        let id = sources.add_file(&path, source_text);
        let tokens = tokenize(id, sources.text(id), &mut sink);
        let mut parsed = parse_file(id, sources.text(id), &tokens, &mut sink);
        // Derived `to_json_<name>` views are API too.
        shiba_resolve::expand(&mut parsed, id, &mut ErrorSink::new());
        if !asked[..at_file].is_empty() {
            for item in &parsed.items {
                let ItemKind::Use(decl) = &item.kind else {
                    continue;
                };
                if item.vis != Vis::Public || !decl.glob {
                    continue;
                }
                let names: Vec<&str> = decl
                    .path
                    .segments
                    .iter()
                    .map(|id| id.name.as_str())
                    .collect();
                let names = names.strip_prefix(&["crate"]).unwrap_or(&names);
                for file in &source.files {
                    if !seen.contains(&file.path) && module_is(&file.path, &src, names) {
                        seen.push(file.path.clone());
                        queue.push(file.path.clone());
                    }
                }
            }
        }
        parsed_files.push(parsed);
        parsed_paths.push(path);
    }
    // Descend into inline modules: a file keeps the items of the deepest one
    // `rest` names; the leftover segments are an item and optionally one of
    // its members (`Type::member`).
    let mut item: Option<String> = None;
    let mut module = asked[..at_file].to_vec();
    let mut found_inline = rest.is_empty();
    if !rest.is_empty() {
        let depth = |file: &File| {
            let mut items = &file.items;
            let mut at = 0;
            while at < rest.len() {
                let Some(inner) = items.iter().find_map(|entry| match &entry.kind {
                    ItemKind::Mod(decl)
                        if entry.vis == Vis::Public && decl.name.name.as_str() == rest[at] =>
                    {
                        Some(&decl.items)
                    }
                    _ => None,
                }) else {
                    break;
                };
                items = inner;
                at += 1;
            }
            at
        };
        let deepest = parsed_files.iter().map(depth).max().unwrap_or(0);
        if rest.len() <= deepest + 2 {
            found_inline = true;
            let mut keep = Vec::new();
            for (mut parsed, path) in std::mem::take(&mut parsed_files)
                .into_iter()
                .zip(std::mem::take(&mut parsed_paths))
            {
                if depth(&parsed) != deepest {
                    continue;
                }
                for name in &rest[..deepest] {
                    let inner = parsed.items.iter().find_map(|entry| match &entry.kind {
                        ItemKind::Mod(decl) if decl.name.name.as_str() == *name => {
                            Some(decl.items.clone())
                        }
                        _ => None,
                    });
                    parsed.items = inner.unwrap_or_default();
                }
                keep.push((parsed, path));
            }
            (parsed_files, parsed_paths) = keep.into_iter().unzip();
            module.extend_from_slice(&rest[..deepest]);
            match &rest[deepest..] {
                [] => {}
                [one] => item = Some((*one).to_string()),
                [owner, member] => item = Some(format!("{owner}::{member}")),
                _ => {}
            }
        }
    }
    // `--item` names an item anywhere in the module (or the package); with a
    // type path (`api std::sync::Mutex --item new`) it names a member of it.
    let flag_item = flag.map(str::to_string);
    let mut candidates: Vec<String> = match (item, flag_item) {
        (Some(path), Some(flag)) => {
            let member = if path == flag || path.ends_with(&format!("::{flag}")) {
                path.clone()
            } else if flag.starts_with(&format!("{path}::")) {
                flag.clone()
            } else {
                format!("{path}::{flag}")
            };
            vec![member]
        }
        (Some(path), None) => vec![path],
        (None, Some(flag)) => vec![flag],
        (None, None) => Vec::new(),
    };
    let found =
        (module.is_empty() && rest.is_empty()) || (found_inline && !parsed_files.is_empty());
    // `pub use std::collections::Map as HashMap` makes `HashMap` an item
    // of the module, so the name an alias stands for answers too.
    let mut aliases: BTreeMap<String, String> = BTreeMap::new();
    for parsed in &parsed_files {
        for entry in &parsed.items {
            let ItemKind::Use(decl) = &entry.kind else {
                continue;
            };
            if entry.vis != Vis::Public || decl.list.is_some() || decl.glob {
                continue;
            }
            if let (Some(alias), Some(last)) = (decl.alias.as_ref(), decl.path.last()) {
                aliases.insert(
                    alias.name.as_str().to_string(),
                    last.name.as_str().to_string(),
                );
            }
        }
    }
    if let Some(asked) = candidates.first().cloned() {
        let (head, member) = match asked.split_once("::") {
            Some((head, member)) => (head, Some(member)),
            None => (asked.as_str(), None),
        };
        if let Some(target) = aliases.get(head).cloned() {
            let renamed = match member {
                Some(member) => format!("{target}::{member}"),
                None => target,
            };
            candidates[0] = renamed;
        }
    }
    let mut items = Vec::new();
    let mut text = String::new();
    let mut names: Vec<String> = Vec::new();
    let hidden = hidden_in(&source);
    for (parsed, path) in parsed_files.iter().zip(&parsed_paths) {
        for signature in api_signatures(
            parsed,
            &sources,
            hidden.get(path).map_or(&[][..], Vec::as_slice),
        ) {
            if let Some(declared) = type_name(&signature.text) {
                names.push(declared);
            }
            if !candidates.is_empty()
                && !candidates
                    .iter()
                    .any(|item| about_item(&signature.text, item))
            {
                continue;
            }
            if docs {
                if let Some(doc) = &signature.full_doc {
                    for line in doc.lines() {
                        text.push_str(&line_doc(line));
                    }
                }
            }
            text.push_str(&signature.text);
            text.push('\n');
            items.push(signature.text);
        }
    }
    if !found {
        return Report::usage(format!("`{name}` has no module `{}`", asked.join("::")));
    }
    if let Some(item) = candidates.first() {
        if items.is_empty() {
            names.sort();
            names.dedup();
            names.truncate(30);
            let path = if module.is_empty() {
                name.to_string()
            } else {
                format!("{name}::{}", module.join("::"))
            };
            let listed = if names.is_empty() {
                "it has no public items".to_string()
            } else {
                format!("items: {}", names.join(", "))
            };
            return Report::usage(format!("`{path}` has no item `{item}`; {listed}"));
        }
    }
    let mut report = Report::new();
    report.diagnostics = sink.take();
    report.sources = sources;
    if report.has_errors() {
        report.status = Status::Errors;
        return report;
    }
    report.text = Some(text);
    report.data = json!({"package": name, "items": items});
    report
}

/// One line of a doc comment, as `///` prints it.
fn line_doc(line: &str) -> String {
    format!("///{}{line}\n", if line.is_empty() { "" } else { " " })
}

/// The name a signature declares: a type, free function, constant or static,
/// and `None` for a method or member (its owner names it already).
fn type_name(text: &str) -> Option<String> {
    let rest = text.strip_prefix("pub ").unwrap_or(text);
    if let Some(body) = fn_rest(rest) {
        let name: String = body
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let after = &body[name.len()..];
        if name.is_empty() {
            return None;
        }
        if let Some(member_rest) = after.strip_prefix("::") {
            // An inline module's free function lists as `mod::f`; a method
            // lists as its owner type.
            let member: String = member_rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            return if member.is_empty() {
                Some(name)
            } else {
                Some(format!("{name}::{member}"))
            };
        }
        if after.starts_with('<')
            && generics_end(after).is_some_and(|end| after[end..].starts_with("::"))
        {
            return Some(name);
        }
        return Some(name);
    }
    for keyword in ["struct ", "enum ", "trait ", "type ", "const ", "static "] {
        let Some(body) = rest.strip_prefix(keyword) else {
            continue;
        };
        let body = body.strip_prefix("mut ").unwrap_or(body);
        let name: String = body
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let after = &body[name.len()..];
        if name.is_empty() {
            return None;
        }
        if let Some(member_rest) = after.strip_prefix("::") {
            let member: String = member_rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            return if member.is_empty() {
                Some(name)
            } else {
                Some(format!("{name}::{member}"))
            };
        }
        return Some(name);
    }
    None
}

/// The part of `text` after the `fn ` of a function, with `const`, `unsafe`
/// and `async` qualifiers before it skipped.
fn fn_rest(mut rest: &str) -> Option<&str> {
    loop {
        if let Some(body) = rest.strip_prefix("fn ") {
            return Some(body);
        }
        let inner = ["const ", "unsafe ", "async "]
            .iter()
            .find_map(|qualifier| rest.strip_prefix(qualifier))?;
        rest = inner;
    }
}

/// The byte just past the generic list opening at `rest[0] == '<'`.
fn generics_end(rest: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (at, byte) in rest.bytes().enumerate() {
        match byte {
            b'<' => depth += 1,
            b'>' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// Whether a signature is about `item`: `struct Item`, `trait Item`, a free
/// function or constant, or a member of `Item` (`fn Item::m`, `field
/// Item::x`). `item` may be the owner (`Item`, `Item<T>`), the member's own
/// name (`m`, `x`), or a qualified path (`Item::m`). A generic declaration
/// (`pub struct Rev<I>`) is about `Rev` too, so `<` alone does not decide
/// it.
fn about_item(text: &str, item: &str) -> bool {
    let rest = text.strip_prefix("pub ").unwrap_or(text);
    let (is_decl, body) = if let Some(body) = fn_rest(rest) {
        (false, body)
    } else if let Some(body) = ["struct ", "enum ", "trait ", "type "]
        .iter()
        .find_map(|keyword| rest.strip_prefix(keyword))
    {
        (true, body)
    } else if let Some(body) = ["field ", "variant ", "const ", "static "]
        .iter()
        .find_map(|keyword| rest.strip_prefix(keyword))
    {
        (false, body.strip_prefix("mut ").unwrap_or(body))
    } else {
        return false;
    };
    let head: String = body
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    if head.is_empty() {
        return false;
    }
    let after = &body[head.len()..];
    let generics = if after.starts_with('<') {
        generics_end(after).unwrap_or(0)
    } else {
        0
    };
    let qual_head = &body[..head.len() + generics];
    let after_qual = &body[head.len() + generics..];
    if let Some(member_rest) = after_qual.strip_prefix("::") {
        let member: String = member_rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if member.is_empty() {
            return item == head || item == qual_head;
        }
        return item == head
            || item == qual_head
            || item == member
            || item == format!("{head}::{member}")
            || item == format!("{qual_head}::{member}");
    }
    if item != head && item != qual_head {
        return false;
    }
    // A type's own declaration, generics and all.
    if is_decl {
        return matches!(after.chars().next(), Some('<' | ':' | '{' | ' ') | None);
    }
    // A free function or constant: its name, generics, then `(` or `:`.
    match after.chars().next() {
        Some('<') => generics_end(after).is_some_and(|end| {
            let tail = &after[end..];
            tail.starts_with('(') || tail.starts_with("::") || tail.starts_with(' ')
        }),
        Some('(' | ':' | ' ') | None => true,
        Some(_) => false,
    }
}

/// Whether a source file is exactly the module `names`.
fn module_is(path: &Path, src: &Path, names: &[&str]) -> bool {
    module_parts(path, src) == names
}

/// The module a source file is: its directories, then its stem unless that is
/// `mod`, `lib` or `main`.
fn module_parts<'a>(path: &'a Path, src: &Path) -> Vec<&'a str> {
    let rel = path.strip_prefix(src).unwrap_or(path);
    let mut parts: Vec<&str> = Vec::new();
    if let Some(dir) = rel.parent() {
        parts.extend(
            dir.components()
                .filter_map(|part| part.as_os_str().to_str()),
        );
    }
    let stem = rel.file_stem().and_then(|stem| stem.to_str()).unwrap_or("");
    if !matches!(stem, "mod" | "lib" | "main") {
        parts.push(stem);
    }
    parts
}

/// Whether a source file belongs to `module` or a module below it.
fn module_matches(path: &Path, src: &Path, module: &[&str]) -> bool {
    module.is_empty() || module_parts(path, src).starts_with(module)
}

/// `shibac doc`: the package's public API with its full doc comments, as
/// Markdown in `target/doc/<package>.md`.
/// The most signatures one module's `map` entry lists.
const MAP_ITEMS: usize = 40;

/// The most bytes `shibac map` prints.
const MAP_BYTES: usize = 16_384;

/// `shibac map`: a bounded index of the package — every module with its
/// public signatures and its test count — for a first look.
/// `--all` lifts the byte bound; a pattern keeps only the modules whose
/// path or items hold it, before the bound applies.
pub fn map(ctx: &Context, all: bool, pattern: Option<&str>) -> Report {
    let package = &ctx.root_package().manifest.package;
    let source = match ctx.root_files() {
        Ok(source) => source,
        Err(report) => return report,
    };
    let src = ctx.root.join("src");
    let mut sources = SourceMap::new();
    let mut sink = ErrorSink::new();
    let mut text = format!("{} {}\n", package.name, package.version);
    let mut modules = Vec::new();
    let mut truncated = false;
    let hidden = hidden_in(&source);
    for file in &source.files {
        if !all && text.len() > MAP_BYTES {
            truncated = true;
            break;
        }
        let source_text = match read_source(&file.path) {
            Ok(text) => text,
            Err(report) => return report,
        };
        let module = module_of(&file.path, &src);
        let tests = source_text.matches("#[test]").count();
        let lines = source_text.lines().count();
        let id = sources.add_file(&file.path, source_text);
        let tokens = tokenize(id, sources.text(id), &mut sink);
        let parsed = parse_file(id, sources.text(id), &tokens, &mut sink);
        let mut items: Vec<String> = api_signatures(
            &parsed,
            &sources,
            hidden.get(&file.path).map_or(&[][..], Vec::as_slice),
        )
        .into_iter()
        .map(|signature| signature.text)
        .collect();
        let total = items.len();
        let unmatched = pattern.is_some_and(|pattern| {
            let pattern = pattern.to_lowercase();
            !module.to_lowercase().contains(&pattern)
                && !items
                    .iter()
                    .any(|item| item.to_lowercase().contains(&pattern))
        });
        if unmatched {
            continue;
        }
        items.truncate(MAP_ITEMS);
        text.push_str(&format!(
            "\n{module}  ({lines} lines, {total} public items, {tests} tests)\n"
        ));
        for item in &items {
            text.push_str("  ");
            text.push_str(item);
            text.push('\n');
        }
        if total > items.len() {
            text.push_str(&format!("  … {} more\n", total - items.len()));
        }
        modules.push(json!({
            "module": module,
            "lines": lines,
            "tests": tests,
            "item_count": total,
            "items": items,
        }));
    }
    if truncated {
        text.push_str("\n(truncated; `shibac api <module>` lists one module)\n");
    }
    let mut report = Report::new();
    report.text = Some(text);
    report.data = json!({
        "package": package.name,
        "version": package.version.to_string(),
        "modules": modules,
        "truncated": truncated,
    });
    report
}

/// `src/foo/bar.shiba` is module `foo::bar`; `src/foo/mod.shiba` is `foo`.
fn module_of(path: &Path, src: &Path) -> String {
    let rel = path.strip_prefix(src).unwrap_or(path);
    let mut parts: Vec<String> = rel
        .components()
        .filter_map(|part| part.as_os_str().to_str().map(str::to_string))
        .collect();
    if let Some(last) = parts.pop() {
        let stem = last.trim_end_matches(".shiba").to_string();
        if stem != "mod" && stem != "main" && stem != "lib" {
            parts.push(stem);
        }
    }
    if parts.is_empty() {
        "crate".to_string()
    } else {
        parts.join("::")
    }
}

pub fn doc(ctx: &Context) -> Report {
    let package = ctx.root_package();
    let meta = &package.manifest.package;
    let source = match load(&meta.name, &ctx.root) {
        Ok(source) => source,
        Err(report) => return report,
    };
    let mut sources = SourceMap::new();
    let mut sink = ErrorSink::new();
    let mut text = format!("# {} v{}\n\n", meta.name, meta.version);
    if let Some(description) = &meta.description {
        text.push_str(&format!("{description}\n\n"));
    }
    let mut items = 0;
    let hidden = hidden_in(&source);
    for file in &source.files {
        let source_text = match read_source(&file.path) {
            Ok(text) => text,
            Err(report) => return report,
        };
        let id = sources.add_file(&file.path, source_text);
        let tokens = tokenize(id, sources.text(id), &mut sink);
        let mut parsed = parse_file(id, sources.text(id), &tokens, &mut sink);
        shiba_resolve::expand_types(&mut parsed, id);
        let module = file
            .module
            .0
            .iter()
            .map(|segment| segment.as_str())
            .collect::<Vec<_>>()
            .join("::");
        let mut heading = false;
        for signature in api_signatures(
            &parsed,
            &sources,
            hidden.get(&file.path).map_or(&[][..], Vec::as_slice),
        ) {
            if !heading && !module.is_empty() {
                text.push_str(&format!("## module `{module}`\n\n"));
                heading = true;
            }
            text.push_str(&format!("### `{}`\n\n", signature.text));
            if let Some(full) = &signature.full_doc {
                text.push_str(&format!("{full}\n\n"));
            }
            items += 1;
        }
    }
    let mut report = Report::new();
    report.diagnostics = sink.take();
    report.sources = sources;
    if report.has_errors() {
        report.status = Status::Errors;
        return report;
    }
    let dir = ctx.target_dir.join("doc");
    let out = dir.join(format!("{}.md", meta.name));
    if let Err(why) = fs::create_dir_all(&dir).and_then(|()| fs::write(&out, text)) {
        return Report::internal(format!("{}: {why}", out.display()));
    }
    report.text = Some(format!("wrote `{}` ({items} item(s))\n", out.display()));
    report.data = json!({"package": meta.name, "file": out.display().to_string(), "items": items});
    report.artifacts = vec![out.display().to_string()];
    report
}

/// One mechanical edit, ready to apply.
/// One mechanical edit of a certain fix.
#[derive(Clone)]
pub struct Edit {
    pub file: FileId,
    pub lo: u32,
    pub hi: u32,
    pub kind: FixKind,
    pub text: String,
    /// The file a `Create` edit writes, relative to the package root.
    pub path: Option<String>,
}

/// Every certain fix the diagnostics offer, for the files `owns` accepts.
///
/// The certain fixes of one diagnostic form a unit: a diagnostic whose fixes
/// are not all usable contributes none of them. `shibac fix` and the LSP's
/// `source.fixAll` both build their edits here.
pub fn certain_edits(
    diagnostics: &[Diagnostic],
    sources: &SourceMap,
    owns: &dyn Fn(&Path) -> bool,
) -> Vec<Edit> {
    certain_units(diagnostics, sources, owns, &[])
        .into_iter()
        .flat_map(|unit| unit.edits)
        .collect()
}

/// One diagnostic's certain fixes, applied whole or not at all.
pub struct Unit {
    pub edits: Vec<Edit>,
    /// The `W0008` idiom or `W0006` spelling it rewrites.
    name: Option<String>,
    /// A warning's rewrite, which must keep its body's meaning.
    verify: bool,
    block_comment: bool,
}

/// The `//` comments `unit` would delete, put above its first line.
fn kept_comments(unit: &[&Fix], sources: &SourceMap) -> Option<Edit> {
    let holds = |fix: &&&Fix| {
        fix.path.is_none()
            && fix.kind != FixKind::Insert
            && sources.snippet(fix.span).contains("//")
    };
    let first = unit.iter().filter(holds).min_by_key(|fix| fix.span.lo)?;
    let file = first.span.file;
    let text = sources.text(file);
    let tokens = tokenize(file, text, &mut ErrorSink::new());
    let line_at = |at: u32| {
        text[..at as usize]
            .rfind('\n')
            .map_or(0, |at| at as u32 + 1)
    };
    let mut line = line_at(first.span.lo);
    while let Some(token) = (tokens.iter()).find(|token| {
        token.span.lo < line && line < token.span.hi && token.kind != TokenKind::Newline
    }) {
        line = line_at(token.span.lo);
    }
    let indent: String = (text[line as usize..].chars())
        .take_while(|c| *c == ' ')
        .collect();
    let lost: String = (tokens.iter())
        .filter(|token| matches!(token.kind, TokenKind::Comment | TokenKind::DocComment))
        .filter(|token| {
            let covers = |fix: &&&Fix| {
                holds(fix) && fix.span.lo <= token.span.lo && token.span.hi <= fix.span.hi
            };
            unit.iter().any(|fix| covers(&fix))
        })
        .map(|token| sources.snippet(token.span).trim_end())
        .filter(|comment| !unit.iter().any(|fix| fix.text.contains(comment)))
        .map(|comment| format!("{indent}{comment}\n"))
        .collect();
    (!lost.is_empty()).then_some(Edit {
        file,
        lo: line,
        hi: line,
        kind: FixKind::Insert,
        text: lost,
        path: None,
    })
}

/// [`certain_edits`] by unit, none overlapping another; the likely fixes
/// of the idioms `likely` names count as certain.
fn certain_units(
    diagnostics: &[Diagnostic],
    sources: &SourceMap,
    owns: &dyn Fn(&Path) -> bool,
    likely: &[String],
) -> Vec<Unit> {
    let mut chosen: Vec<Unit> = Vec::new();
    let mut units: Vec<Unit> = Vec::new();
    for diag in diagnostics {
        let idiom = diag.extra.get("idiom").and_then(|name| name.as_str());
        let wanted = diag.code == shiba_diag::codes::W0008
            && idiom.is_some_and(|idiom| likely.iter().any(|name| name == idiom || name == "*"));
        let unit: Vec<&Fix> = diag
            .fixes
            .iter()
            .filter(|fix| fix.confidence == Confidence::Certain || wanted)
            .collect();
        let usable = |fix: &Fix| match &fix.path {
            Some(path) => owns(Path::new(path)),
            None => {
                !fix.span.is_dummy()
                    && (fix.span.file.0 as usize) < sources.files().len()
                    && owns(sources.path(fix.span.file))
            }
        };
        if unit.is_empty() || !unit.iter().all(|fix| usable(fix)) {
            continue;
        }
        // An idiom rewrite replaces whole arms: not over a comment. `let …
        // else` carries the comments between its arms into the `else`.
        let carries = diag.extra.get("idiom").and_then(|name| name.as_str()) == Some("let_else");
        let drops_comment = diag.code == shiba_diag::codes::W0008
            && unit.iter().enumerate().any(|(at, fix)| {
                fix.path.is_none()
                    && !(carries && at > 0)
                    && sources.snippet(fix.span).contains("//")
            });
        if drops_comment {
            continue;
        }
        let kept = kept_comments(&unit, sources);
        let name = ["idiom", "spelling"]
            .iter()
            .find_map(|key| diag.extra.get(*key).and_then(|name| name.as_str()))
            .map(String::from);
        let verify =
            diag.severity == Severity::Warning && unit.iter().all(|fix| fix.path.is_none());
        units.push(Unit {
            name,
            verify,
            block_comment: diag.code == shiba_diag::codes::E0004,
            edits: unit
                .into_iter()
                .map(|fix| Edit {
                    file: fix.span.file,
                    lo: fix.span.lo,
                    hi: if fix.kind == FixKind::Insert {
                        fix.span.lo
                    } else {
                        fix.span.hi
                    },
                    kind: fix.kind,
                    text: fix.text.clone(),
                    path: fix.path.clone(),
                })
                .chain(kept)
                .collect(),
        });
    }
    // A block comment moves before any rewrite whose span holds it.
    let commented: BTreeSet<u32> = (diagnostics.iter())
        .filter(|diag| diag.code == shiba_diag::codes::E0004 && !diag.fixes.is_empty())
        .map(shiba_diag::Diagnostic::primary_span)
        .filter(|span| !span.is_dummy())
        .map(|span| span.file.0)
        .collect();
    if !commented.is_empty() {
        units.retain(|unit| {
            unit.block_comment
                || !unit
                    .edits
                    .iter()
                    .any(|edit| commented.contains(&edit.file.0))
        });
        // The lines one line's comments put above it are one insert, in order.
        let mut above: BTreeMap<(u32, u32), usize> = BTreeMap::new();
        for at in 0..units.len() {
            let Some(edit) = units[at].edits.first() else {
                continue;
            };
            if edit.kind != FixKind::Insert || !units[at].block_comment {
                continue;
            }
            match above.entry((edit.file.0, edit.lo)) {
                Entry::Vacant(slot) => {
                    slot.insert(at);
                }
                Entry::Occupied(first) => {
                    let text = units[at].edits.remove(0).text;
                    units[*first.get()].edits[0].text.push_str(&text);
                }
            }
        }
    }
    // Several diagnostics may carry one unit (an inserted item): keep the first,
    // whichever idiom emitted it, as the ui runner does. Zero-width inserts
    // never clash, so it would otherwise apply twice.
    let mut seen = Vec::new();
    units.retain(|unit| {
        let key = unit
            .edits
            .iter()
            .map(|e| (e.file, e.lo, e.hi, e.kind, e.text.clone(), e.path.clone()))
            .collect::<Vec<_>>();
        let new = !seen.contains(&key);
        if new {
            seen.push(key);
        }
        new
    });
    // A unit applies whole or not at all: one that overlaps a narrower unit
    // waits for the next pass, when the narrower rewrite is in the text.
    units.sort_by_key(|unit| {
        let (lo, hi) = extent(&unit.edits);
        hi - lo
    });
    for unit in units {
        let clash = unit.edits.iter().any(|new| {
            new.path.is_none()
                && chosen
                    .iter()
                    .flat_map(|unit| &unit.edits)
                    .any(|old: &Edit| {
                        old.path.is_none()
                            && old.file == new.file
                            && new.lo < old.hi
                            && old.lo < new.hi
                    })
        });
        if !clash {
            chosen.push(unit);
        }
    }
    chosen
}

/// The bytes `edits` cover, first to last.
fn extent(edits: &[Edit]) -> (u32, u32) {
    // Offsets of the first edit's file only.
    let file = edits.first().map(|edit| edit.file);
    let edits = edits.iter().filter(|edit| Some(edit.file) == file);
    let (lo, hi) = edits.fold((u32::MAX, 0), |(lo, hi), edit| {
        (lo.min(edit.lo), hi.max(edit.hi))
    });
    (lo.min(hi), hi)
}

/// Every certain fix the diagnostics offer, in the root package's own files
/// that `wanted` names.
/// With `import`, of the idioms only those that keep behaviour.
fn units_of(
    ctx: &Context,
    report: &Report,
    wanted: &[PathBuf],
    likely: &[String],
    import: bool,
) -> Vec<Unit> {
    let owns = |path: &Path| {
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            ctx.root.join(path)
        };
        ctx.owns(&path) && picked(wanted, &path)
    };
    if !import {
        return certain_units(&report.diagnostics, &report.sources, &owns, likely);
    }
    let kept: Vec<Diagnostic> = (report.diagnostics.iter())
        .filter(|diag| diag.code != shiba_diag::codes::W0008 || shiba_diag::is_accepted(diag))
        .cloned()
        .collect();
    certain_units(&kept, &report.sources, &owns, likely)
}

/// Apply the edits of each file in descending byte order, and write it back.
/// `originals` keeps the first text seen of every file written.
fn apply(
    sources: &SourceMap,
    edits: Vec<Edit>,
    originals: &mut BTreeMap<PathBuf, Option<String>>,
) -> Result<Vec<(PathBuf, usize)>, String> {
    let mut by_file: BTreeMap<u32, Vec<Edit>> = BTreeMap::new();
    let mut created: Vec<(PathBuf, String)> = Vec::new();
    for edit in edits {
        match &edit.path {
            Some(path) if edit.kind == FixKind::Create => {
                created.push((PathBuf::from(path), edit.text.clone()));
            }
            _ => by_file.entry(edit.file.0).or_default().push(edit),
        }
    }
    let mut written: Vec<(PathBuf, usize)> = Vec::new();
    // A created file has no original text, so reverting deletes it again.
    for (path, text) in created {
        originals.entry(path.clone()).or_insert(None);
        fs::write(&path, text).map_err(|why| format!("{}: {why}", path.display()))?;
        written.push((path, 1));
    }
    for (id, list) in by_file {
        let id = FileId(id);
        if id.0 as usize >= sources.files().len() {
            continue;
        }
        let path = sources.path(id).to_path_buf();
        originals
            .entry(path.clone())
            .or_insert_with(|| Some(sources.text(id).to_string()));
        let (text, count) = splice(sources.text(id), list);
        fs::write(&path, text).map_err(|why| format!("{}: {why}", path.display()))?;
        written.push((path, count));
    }
    Ok(written)
}

/// Per file, the type names its impls mean that are not `pub`: a name
/// resolves to the file's own declaration, else through its `use` (`super`,
/// `self`, or a path from the package root) to the declaring module's; one
/// that resolves nowhere is shown.
fn hidden_in(source: &PackageSource) -> std::collections::HashMap<PathBuf, Vec<String>> {
    let mut parsed = Vec::new();
    // (module, name) -> is pub
    let mut declared: BTreeMap<(Vec<String>, String), bool> = BTreeMap::new();
    for file in &source.files {
        let Ok(text) = fs::read_to_string(&file.path) else {
            continue;
        };
        let mut sink = ErrorSink::new();
        let tokens = tokenize(FileId(0), &text, &mut sink);
        let mut ast = parse_file(FileId(0), &text, &tokens, &mut sink);
        // For the types that `#[derive(SoA)]` makes.
        shiba_resolve::expand_types(&mut ast, FileId(0));
        let module: Vec<String> = file
            .module
            .0
            .iter()
            .map(|s| s.as_str().to_string())
            .collect();
        for (name, public) in type_decls(&ast) {
            declared.insert((module.clone(), name), public);
        }
        parsed.push((file.path.clone(), module, ast));
    }
    let mut out = std::collections::HashMap::new();
    for (path, module, ast) in parsed {
        let mut hidden = Vec::new();
        let mut note = |name: &str, at: Option<&(Vec<String>, String)>| {
            if at.and_then(|at| declared.get(at)) == Some(&false) {
                hidden.push(name.to_string());
            }
        };
        for (owner, name) in declared.keys() {
            if *owner == module {
                note(name, Some(&(owner.clone(), name.clone())));
            }
        }
        for item in &ast.items {
            let ItemKind::Use(decl) = &item.kind else {
                continue;
            };
            let mut base = module.clone();
            let mut prefix: Vec<&str> =
                decl.path.segments.iter().map(|s| s.name.as_str()).collect();
            let imported: Vec<(String, String)> = if let Some(list) = &decl.list {
                list.iter()
                    .map(|one| (one.name.as_str().to_string(), one.name.as_str().to_string()))
                    .collect()
            } else if let Some(last) = prefix.pop() {
                let shown = decl
                    .alias
                    .as_ref()
                    .map_or(last, |alias| alias.name.as_str());
                vec![(shown.to_string(), last.to_string())]
            } else {
                continue;
            };
            for (at, segment) in prefix.into_iter().enumerate() {
                match segment {
                    "crate" | "pkg" => base.clear(),
                    "self" => {}
                    "super" => {
                        base.pop();
                    }
                    other => {
                        // A plain first segment names a module from the root.
                        if at == 0 {
                            base.clear();
                        }
                        base.push(other.to_string());
                    }
                }
            }
            for (shown, real) in imported {
                note(&shown, Some(&(base.clone(), real)));
            }
        }
        out.insert(path, hidden);
    }
    out
}

/// The files of the package at `root`.
#[allow(clippy::result_large_err)]
fn load(name: &str, root: &Path) -> Result<PackageSource, Report> {
    PackageSource::load(name, root)
        .map_err(|why| Report::internal(format!("{}: {why}", root.display())))
}

/// The `package.name` of the manifest at `root`, if it parses.
pub fn manifest_name(root: &Path) -> Option<String> {
    let text = fs::read_to_string(root.join(shiba_pkg::MANIFEST)).ok()?;
    let (manifest, _) = shiba_pkg::Manifest::parse(&text, FileId(0));
    manifest.map(|manifest| manifest.package.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fixing the last error uncovers the warnings it hid; that is progress.
    #[test]
    fn fewer_errors_is_progress_whatever_the_warnings() {
        assert!(progressed((44, 0), (0, 24)));
        assert!(progressed((0, 3), (0, 2)));
        assert!(!progressed((0, 2), (0, 2)));
        assert!(!progressed((1, 0), (2, 0)));
        assert!(!progressed((1, 5), (1, 6)));
    }

    /// A report over `files`, with one error at each of `errors`'
    /// `(file index, offset)`.
    fn report_of(files: &[(&Path, &str)], errors: &[(usize, u32)]) -> Report {
        let mut report = Report::new();
        for (path, text) in files {
            report.sources.add_file(*path, *text);
        }
        for (index, lo) in errors {
            report.diagnostics.push(Diagnostic::error(
                shiba_diag::Code("E0001"),
                shiba_span::Span::new(FileId(*index as u32), *lo, *lo + 1),
                "boom",
            ));
        }
        report
    }

    /// One bad fix must not revert every fix in the package. Only the
    /// file whose fixes added an error is restored.
    #[test]
    fn a_bad_fix_reverts_only_its_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let main = tmp.path().join("main.shiba");
        let b = tmp.path().join("b.shiba");
        // What the fixes found, and what they left behind: `main.shiba`'s
        // spelling was rewritten, `b.shiba`'s rewrite does not compile.
        let originals: BTreeMap<PathBuf, Option<String>> = [
            (main.clone(), Some("fn main() {\n    return;\n}\n".into())),
            (b.clone(), Some("fn b() {\n    return;\n}\n".into())),
        ]
        .into_iter()
        .collect();
        fs::write(&main, "fn main() {\n    return\n}\n").expect("main");
        fs::write(&b, "fn b() {\n    return\n}\n").expect("b");
        let after = report_of(&[(&main, "a"), (&b, "b")], &[(1, 0)]);
        let errors = errors_by_file(&after);
        assert_eq!(errors.get(&b), Some(&1), "the error is b.shiba's");
        assert_eq!(errors.get(&main), None);
        let offenders = offenders(&originals, &BTreeMap::new(), &errors);
        assert_eq!(offenders, vec![b.clone()]);
        restore(&originals, &offenders).expect("restore");
        assert_eq!(
            fs::read_to_string(&main).expect("read main"),
            "fn main() {\n    return\n}\n",
            "main.shiba keeps its fix"
        );
        assert_eq!(
            fs::read_to_string(&b).expect("read b"),
            "fn b() {\n    return;\n}\n",
            "b.shiba is restored byte-for-byte"
        );
    }

    const IMPL: &str =
        "\nimpl From<i32> for E {\n    fn from(n: i32) -> E {\n        E { n }\n    }\n}\n";

    /// A source of `struct E` and two `W0008`s inserting `text` after it.
    fn shared_insert(text: &str) -> (SourceMap, Vec<Diagnostic>) {
        let mut sources = SourceMap::new();
        let src = "struct E {\n    n: i32,\n}\n\nfn main() {}\n";
        let id = sources.add_file("main.shiba", src);
        let at = shiba_span::Span::new(id, 24, 24);
        let diag = |lo| {
            Diagnostic::warning(
                shiba_diag::codes::W0008,
                shiba_span::Span::new(id, lo, lo + 1),
                "w",
            )
            .with_extra("idiom", "try_from_impl")
            .with_fix(Fix::insert(at, text))
        };
        (sources, vec![diag(27), diag(30)])
    }

    /// Two sites sharing one inserted item insert it once.
    #[test]
    fn a_shared_unit_applies_once() {
        let (sources, diags) = shared_insert(IMPL);
        let units = certain_units(&diags, &sources, &|_| true, &[]);
        assert_eq!(units.len(), 1);
        let edits = certain_edits(&diags, &sources, &|_| true);
        assert_eq!(edits.len(), 1, "source.fixAll dedupes too");
        assert_eq!(edits[0].text, IMPL);
    }

    /// A `mutex_atomic` unit across bodies is judged in each body it
    /// edits, whose facts may change only by its contract's kinds.
    #[test]
    fn a_unit_across_bodies_is_judged_in_each() {
        let main = Path::new("main.shiba");
        let state = Path::new("state.shiba");
        let mut report = report_of(
            &[(main, "fn main() {}\nfn f() {}\n"), (state, "static X")],
            &[],
        );
        let digest = |path: &Path, name: &str, lo, hi| shiba_driver::BodyDigest {
            path: path.to_path_buf(),
            name: name.to_string(),
            lo,
            hi,
            facts: Vec::new(),
        };
        report.digests = vec![
            digest(main, "main", 0, 12),
            digest(main, "f", 13, 22),
            digest(state, "X", 0, 8),
        ];
        let edit = |file, lo| Edit {
            file: FileId(file),
            lo,
            hi: lo + 1,
            kind: FixKind::Replace,
            text: String::new(),
            path: None,
        };
        let unit = |edits| Unit {
            edits,
            name: Some("mutex_atomic".to_string()),
            block_comment: false,
            verify: true,
        };
        assert_eq!(
            bodies_of(&report, &unit(vec![edit(1, 2), edit(0, 3), edit(0, 15)])),
            [0, 1, 2]
        );
        assert_eq!(bodies_of(&report, &unit(vec![edit(0, 3), edit(0, 5)])), [0]);
        let contract = shiba_driver::idiom_contract("mutex_atomic").expect("contract");
        let delta: BTreeSet<&str> = contract.delta.iter().copied().collect();
        let facts = |list: &[&str]| {
            list.iter()
                .map(|fact| (*fact).to_string())
                .collect::<Vec<_>>()
        };
        let before = facts(&["method lock", "op Deref", "bind n: i64"]);
        assert!(same_meaning(
            &before,
            &facts(&["method load", "bind n: i64"]),
            &delta
        ));
        assert!(!same_meaning(
            &before,
            &facts(&["method load", "bind n: u64"]),
            &delta
        ));
        assert!(shiba_driver::idiom_contract("lazy_flag").is_some_and(|c| c.delta.is_empty()));
        // `forward_fn` into a generic method: `{closure}` becomes `fn detect`.
        let contract = shiba_driver::idiom_contract("forward_fn").expect("contract");
        let delta: BTreeSet<&str> = contract.delta.iter().copied().collect();
        let before = facts(&[
            "call fn detect",
            "capture closure Fn",
            "method get_or_init[Backend, {closure}] on OnceLock<Backend>",
        ]);
        assert!(same_meaning(
            &before,
            &facts(&["method get_or_init[Backend, fn detect] on OnceLock<Backend>"]),
            &delta
        ));
        assert!(!same_meaning(
            &before,
            &facts(&["method get_or_init[Probe, fn detect] on OnceLock<Backend>"]),
            &delta
        ));
        assert_eq!(
            erase_callables("method m[Vec<(u8, [u8])>, fn a::b, {closure}] on X"),
            "method m[Vec<(u8, [u8])>, {callable}, {callable}] on X"
        );
    }

    /// An inserted `impl` meets the `try_from_impl` contract; a
    /// non-item text does not.
    #[test]
    fn an_inserted_impl_parses_as_its_contract() {
        let contract = shiba_driver::idiom_contract("try_from_impl").expect("contract");
        for (text, ok) in [(IMPL, true), ("\nlet x = 1;\n", false)] {
            let (sources, diags) = shared_insert(text);
            let units = certain_units(&diags, &sources, &|_| true, &[]);
            let mut parsed = BTreeMap::new();
            assert_eq!(
                parses_as(&sources, &units, 0, &contract, &mut parsed),
                ok,
                "{text}"
            );
        }
    }
}
