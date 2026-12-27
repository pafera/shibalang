//! The `tests/ui` runner: every fixture is checked, and the diagnostics it
//! produces must be exactly the ones its comments name.
//!
//! An expectation is a `//~` comment:
//!
//! ```text
//! //~ E0330 12:5   a diagnostic at line 12, column 5
//! //~ E0330        a diagnostic on the line the comment is on
//! //~^ E0330       a diagnostic on the line above
//! //~ fix: text    the certain fix of the expectation above it
//! //~ note: text   the `note` of the expectation above it contains `text`
//! //~ fix-ok      applying every certain fix leaves a program that checks
//! //~ strict      the fixture is checked in strict mode (`E0901`)
//! //~ likely      the fixture's likely fixes count as certain ones
//! ```
//!
//! A fixture may also be a directory, a whole package. With a `shiba.toml` the
//! manifest graph is resolved; without one the package is compiled. The
//! markers (`# //~ E1004` in a manifest) name codes, matched without positions.
//!
//! `SHIBA_FIXTURE=array_empty,vec_push` limits the run to the fixtures with
//! those stems (a name no fixture has selects every stem containing it); one that
//! matches nothing is an error, not a green 0 of 0. `SHIBA_BLESS=1` rewrites
//! each `//~ CODE line:col` marker from the diagnostics the compiler really
//! produced, printing every file it changed; CI never sets it.

use crate::pool;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use shiba_diag::{Confidence, ErrorSink, Fix, FixKind, Severity};
use shiba_driver::{Emit, Options, PackageSource, Session, StdCache};
use shiba_span::FileId;

/// One expected diagnostic.
#[derive(Debug, PartialEq, Eq)]
struct Expect {
    code: String,
    line: u32,
    col: Option<u32>,
    fix: Option<String>,
    /// Text its `note` must contain.
    note: Option<String>,
    /// Applying every certain fix must leave a program that checks clean.
    fix_ok: bool,
}

/// The fixtures to run, sorted.
fn fixtures() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/ui");
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|why| panic!("{}: {why}", dir.display()))
        .map(|entry| entry.expect("read the directory").path())
        .filter(|path| path.is_dir() || path.extension().is_some_and(|ext| ext == "shiba"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "{} holds no fixture", dir.display());
    pool::select_anywhere(paths, std::env::var("SHIBA_FIXTURE").ok().as_deref())
}

fn reports_expectations(shard: usize) {
    pool::for_each(&pool::shard(fixtures(), shard), |fixture| check(fixture));
}

pool::shards!(every_fixture_reports_its_expectations => reports_expectations);

/// Check one fixture and compare its diagnostics with its expectations.
fn check(fixture: &Path) {
    if fixture.is_dir() {
        return check_package(fixture);
    }
    let name = fixture.file_name().expect("a file name").to_string_lossy();
    let text = fs::read_to_string(fixture).expect("read the fixture");
    let expects = expectations(&text);
    let likely = text.lines().any(|line| line.trim() == "//~ likely");
    let taken = |fix: &Fix| {
        fix.confidence == Confidence::Certain || likely && fix.confidence == Confidence::Likely
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(src.join("main.shiba"), &text).expect("write the fixture");
    let mut package = PackageSource::load("fixture", dir.path()).expect("load the fixture");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let mut session = Session::new(Options {
        root: dir.path().to_path_buf(),
        out_dir: dir.path().join("out"),
        emit: Emit::Check,
        strict: text.lines().any(|line| line.contains("//~ strict")),
        ..Options::default()
    });
    session.share_std(StdCache::global());
    let _ = session.compile_package(&package);
    let mut found: Vec<(u32, u32, String, Option<String>)> = session
        .diagnostics()
        .iter()
        .filter_map(|diag| {
            let (span, _) = diag.spans.first()?;
            (span.file == shiba_span::FileId(0)).then(|| {
                let (line, col) = line_col(&text, span.lo);
                let fix = (diag.fixes.iter())
                    .find(|fix| taken(fix))
                    .filter(|_| diag.code.as_str() != "E0901")
                    .map(|fix| fix.text.split_whitespace().collect::<Vec<_>>().join(" "));
                (line, col, diag.code.as_str().to_string(), fix)
            })
        })
        .collect();
    found.sort();
    if std::env::var("SHIBA_BLESS").is_ok() {
        let rewritten = blessed(&text, &found);
        if rewritten != text {
            fs::write(fixture, &rewritten)
                .unwrap_or_else(|why| panic!("{}: {why}", fixture.display()));
            eprintln!("blessed {}", fixture.display());
        }
        return;
    }
    let mut want: Vec<(u32, Option<u32>, String, Option<String>)> = expects
        .iter()
        .map(|expect| {
            (
                expect.line,
                expect.col,
                expect.code.clone(),
                expect.fix.clone(),
            )
        })
        .collect();
    want.sort();
    assert_eq!(
        render_expect(&want),
        render(&found),
        "{name}: expectations and diagnostics differ"
    );
    for (want, found) in want.iter().zip(&found) {
        if let Some(col) = want.1 {
            assert_eq!(
                col, found.1,
                "{name}: column of {} on line {}",
                want.2, want.0
            );
        }
    }
    for expect in &expects {
        let Some(note) = &expect.note else {
            continue;
        };
        let noted = session.diagnostics().iter().any(|diag| {
            diag.code.as_str() == expect.code
                && diag.spans.first().is_some_and(|(span, _)| {
                    span.file == shiba_span::FileId(0) && line_col(&text, span.lo).0 == expect.line
                })
                && diag
                    .extra
                    .get("note")
                    .and_then(|value| value.as_str())
                    .is_some_and(|text| text.contains(note.as_str()))
        });
        assert!(
            noted,
            "{name}: no `{}` on line {} notes `{note}`",
            expect.code, expect.line
        );
    }
    // Every fixture whose diagnostics carry a fix is also a `fix-ok` fixture.
    // A `Certain` fix may leave the rest of a catalogue of errors behind — but
    // it may never *introduce* one: a fix that produces code the compiler
    // rejects is a bug in the emitter.
    if expects
        .iter()
        .any(|expect| expect.fix_ok || expect.fix.is_some())
    {
        // A diagnostic's certain fixes are one unit: the parser's `arm_expr`
        // spelling is `{ ` at the start and ` }` at the end, and taking one
        // alone splices an unbalanced brace into the file. This mirrors
        // `shibac::tools::certain_edits`, which `shibac fix` and the LSP's
        // `source.fixAll` both use. A fix in another file (std's own
        // diagnostics carry fixes too) cannot be spliced into this one.
        let mut fixes: Vec<Fix> = Vec::new();
        let mut units: Vec<Vec<Fix>> = Vec::new();
        for diag in session.diagnostics() {
            // `E0901`'s fix rewrites the whole file, and it runs the
            // formatter, which turns a fixture's `//~` markers into `// ~`.
            // It is not part of a `fix:` expectation either.
            if diag.code.as_str() == "E0901" {
                continue;
            }
            let unit: Vec<&Fix> = diag.fixes.iter().filter(|fix| taken(fix)).collect();
            let usable = unit
                .iter()
                .all(|fix| !fix.span.is_dummy() && fix.span.file == FileId(0));
            // A unit several diagnostics share (an inserted item) applies once.
            let unit: Vec<Fix> = unit.into_iter().cloned().collect();
            if !unit.is_empty() && usable && !units.contains(&unit) {
                fixes.extend(unit.iter().cloned());
                units.push(unit);
            }
        }
        let fixed = apply(&text, &fixes);
        assert_ne!(
            fixed, text,
            "{name}: a `//~ fix:` expectation but no certain fix was applied"
        );
        fs::write(src.join("main.shiba"), &fixed).expect("write the fixed fixture");
        let mut again = Session::new(Options {
            root: dir.path().to_path_buf(),
            out_dir: dir.path().join("out"),
            emit: Emit::Check,
            strict: text.lines().any(|line| line.contains("//~ strict")),
            ..Options::default()
        });
        again.share_std(StdCache::global());
        let _ = again.compile_package(&package);
        let before: BTreeSet<String> = session
            .diagnostics()
            .iter()
            .filter(|diag| diag.severity == Severity::Error)
            .map(|diag| diag.code.to_string())
            .collect();
        let left: Vec<String> = again
            .diagnostics()
            .iter()
            .filter(|diag| diag.severity == Severity::Error)
            .map(|diag| diag.code.to_string())
            .collect();
        let introduced: Vec<&String> = left.iter().filter(|code| !before.contains(*code)).collect();
        assert!(
            introduced.is_empty(),
            "{name}: applying every certain fix introduced {introduced:?}; {left:?} remain"
        );
        if expects.iter().any(|expect| expect.fix_ok) {
            assert!(
                left.is_empty(),
                "{name}: `//~ fix-ok` but after applying every certain fix, {left:?} remain"
            );
        }
    }
    // Each certain fix, applied alone, must remove what it fixes and introduce
    // nothing. A catalogue fixture holds unrelated errors, so the all-at-once
    // check above cannot say this about any single fix — and that check used to
    // be evidence for six fixtures of the thirty-one that carry a `fix:`.
    let codes_before: BTreeSet<String> = session
        .diagnostics()
        .iter()
        .map(|diag| diag.code.to_string())
        .collect();
    let mut alone: Vec<(String, Vec<Fix>)> = Vec::new();
    for diag in session.diagnostics() {
        // `E0901` rewrites the whole file through the formatter, which turns a
        // fixture's `//~` markers into `// ~`; it is not a `fix:` expectation.
        if diag.code.as_str() == "E0901" {
            continue;
        }
        let unit: Vec<Fix> = diag
            .fixes
            .iter()
            .filter(|fix| taken(fix))
            .filter(|fix| !fix.span.is_dummy() && fix.span.file == FileId(0))
            .cloned()
            .collect();
        if !unit.is_empty() {
            alone.push((kind(diag), unit));
        }
    }
    let count = |codes: &[String], code: &str| codes.iter().filter(|other| *other == code).count();
    for (code, unit) in alone {
        let fixed = apply(&text, &unit);
        if fixed == text {
            continue;
        }
        fs::write(src.join("main.shiba"), &fixed).expect("write the fixed fixture");
        let mut one = Session::new(Options {
            root: dir.path().to_path_buf(),
            out_dir: dir.path().join("out"),
            emit: Emit::Check,
            strict: text.lines().any(|line| line.contains("//~ strict")),
            ..Options::default()
        });
        one.share_std(StdCache::global());
        let _ = one.compile_package(&package);
        let after: Vec<String> = one.diagnostics().iter().map(kind).collect();
        let before: Vec<String> = session.diagnostics().iter().map(kind).collect();
        assert!(
            count(&after, &code) < count(&before, &code),
            "{name}: `{code}`'s certain fix left {} of them",
            count(&after, &code)
        );
        let introduced: Vec<String> = one
            .diagnostics()
            .iter()
            .map(|diag| diag.code.to_string())
            .filter(|other| !codes_before.contains(other))
            .collect();
        assert!(
            introduced.is_empty(),
            "{name}: `{code}`'s certain fix introduced {introduced:?}"
        );
    }
}

/// A type without an end once kept the check busy for ever: with a limit of its own, the test
/// says so before the runner stops it.
#[test]
fn a_type_without_an_end_is_reported_soon() {
    if crate::pool::filtered() {
        return;
    }
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/ui");
        check(&dir.join("supertrait_binding_doubled.shiba"));
        check(&dir.join("impl_type_without_end.shiba"));
        let _ = done.send(());
    });
    // It takes well under a second alone.
    match wait.recv_timeout(std::time::Duration::from_mins(1)) {
        Ok(()) => {}
        Err(why) => panic!("no answer: {why}"),
    }
}

/// A diagnostic's code and its idiom, if any: an inserted `From` impl fixes
/// its `try_from_impl` though the site stays a `W0008`.
fn kind(diag: &shiba_diag::Diagnostic) -> String {
    match diag.extra.get("idiom").and_then(|name| name.as_str()) {
        Some(name) => format!("{} {name}", diag.code),
        None => diag.code.to_string(),
    }
}

/// Check a package fixture by the codes it reports.
fn check_package(fixture: &Path) {
    let name = fixture.file_name().expect("a name").to_string_lossy();
    let mut want: Vec<String> = Vec::new();
    for path in files_below(fixture) {
        if let Ok(text) = fs::read_to_string(&path) {
            want.extend(expectations(&text).into_iter().map(|expect| expect.code));
        }
    }
    want.sort();
    let mut found: Vec<String> = if fixture.join("shiba.toml").is_file() {
        let mut sink = ErrorSink::new();
        let _ = shiba_pkg::resolve(fixture, &mut sink);
        sink.diagnostics()
            .iter()
            .map(|diag| diag.code.to_string())
            .collect()
    } else {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut package = PackageSource::load("fixture", fixture).expect("load the fixture");
        let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
        package.add_dependency("std", &std_path).expect("load std");
        let mut session = Session::new(Options {
            root: fixture.to_path_buf(),
            out_dir: dir.path().join("out"),
            emit: Emit::Check,
            ..Options::default()
        });
        session.share_std(StdCache::global());
        let _ = session.compile_package(&package);
        session
            .diagnostics()
            .iter()
            .map(|diag| diag.code.to_string())
            .collect()
    };
    found.sort();
    assert_eq!(want, found, "{name}: expectations and diagnostics differ");
}

/// Every file below `dir`.
fn files_below(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).expect("read the directory") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            out.extend(files_below(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// `text` with every fix applied, back to front so the spans stay valid.
///
/// Among fixes that start at the same offset the wider one goes first: the
/// `arm_expr` spelling inserts ` }` at the offset where the `arm_comma`
/// spelling replaces `,`, and applying the insert first puts it inside the
/// replaced range, which loses the closing brace.
fn apply(text: &str, fixes: &[Fix]) -> String {
    let mut ordered: Vec<&Fix> = fixes.iter().collect();
    ordered.sort_by_key(|fix| std::cmp::Reverse((fix.span.lo, fix.span.hi)));
    let mut out = text.to_string();
    for fix in ordered {
        let (lo, hi) = (fix.span.lo as usize, fix.span.hi as usize);
        match fix.kind {
            FixKind::Insert => out.insert_str(lo, &fix.text),
            FixKind::Replace => out.replace_range(lo..hi, &fix.text),
            FixKind::Delete => out.replace_range(lo..hi, ""),
            // A created file is not spliced into this one.
            FixKind::Create => {}
        }
    }
    out
}

/// Every expectation the fixture's comments declare.
fn expectations(text: &str) -> Vec<Expect> {
    let mut expects: Vec<Expect> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let number = index as u32 + 1;
        let Some((_, rest)) = line.split_once("//~") else {
            continue;
        };
        let rest = rest.trim();
        if let Some(fix) = rest.strip_prefix("fix:") {
            let last = expects
                .last_mut()
                .unwrap_or_else(|| panic!("line {number}: `//~ fix` follows no expectation"));
            last.fix = Some(fix.trim().to_string());
            continue;
        }
        if let Some(note) = rest.strip_prefix("note:") {
            let last = expects
                .last_mut()
                .unwrap_or_else(|| panic!("line {number}: `//~ note` follows no expectation"));
            last.note = Some(note.trim().to_string());
            continue;
        }
        if matches!(rest, "strict" | "likely") {
            continue;
        }
        if rest == "fix-ok" {
            let last = expects
                .last_mut()
                .unwrap_or_else(|| panic!("line {number}: `//~ fix-ok` follows no expectation"));
            last.fix_ok = true;
            continue;
        }
        let (mut at, rest) = match rest.strip_prefix('^') {
            Some(rest) => (number - 1, rest.trim()),
            None => (number, rest),
        };
        let mut parts = rest.split_whitespace();
        let code = parts
            .next()
            .unwrap_or_else(|| panic!("line {number}: `//~` names no code"))
            .to_string();
        let mut col = None;
        if let Some(position) = parts.next() {
            let (line_text, col_text) = position.split_once(':').unwrap_or_else(|| {
                panic!("line {number}: `{position}` is not a `line:col` position")
            });
            at = line_text
                .parse()
                .unwrap_or_else(|_| panic!("line {number}: `{line_text}` is not a line"));
            col = Some(
                col_text
                    .parse()
                    .unwrap_or_else(|_| panic!("line {number}: `{col_text}` is not a column")),
            );
        }
        expects.push(Expect {
            code,
            line: at,
            col,
            fix: None,
            note: None,
            fix_ok: false,
        });
    }
    expects
}

/// The one-based line and column of `offset` in `text`.
fn line_col(text: &str, offset: u32) -> (u32, u32) {
    let mut line = 1;
    let mut col = 1;
    for (index, ch) in text.char_indices() {
        if index as u32 >= offset {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

/// One `//~` marker line and the `fix:`/`note:`/`fix-ok` lines below it.
struct Mark {
    /// The line's index in the fixture.
    at: usize,
    /// The code the marker names.
    code: String,
    /// The `line:col` it names, when it names one.
    pos: Option<(u32, u32)>,
    /// The lines that belong to it.
    tail: Vec<usize>,
}

/// `text` with every `//~ CODE line:col` marker rewritten from `found` (each
/// diagnostic's line, column and code): a marker moves to its diagnostic, a
/// diagnostic with no marker gets one, and a marker whose diagnostic is gone
/// is dropped. `//~ note:` and `//~ fix-ok` go with their marker; its
/// `//~ fix:` line is written from the diagnostic's certain fix (added, updated
/// or dropped). Final line numbers count every line added or removed, so a
/// blessed file blesses to itself. `//~ strict` and `//~ likely` stay where they are.
fn blessed(text: &str, found: &[(u32, u32, String, Option<String>)]) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut marks: Vec<Mark> = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let Some((_, rest)) = line.split_once("//~") else {
            continue;
        };
        let rest = rest.trim();
        let rest = rest.strip_prefix('^').unwrap_or(rest).trim();
        let attached = rest.starts_with("fix:") || rest.starts_with("note:") || rest == "fix-ok";
        if attached {
            if let Some(last) = marks.last_mut() {
                last.tail.push(at);
            }
            continue;
        }
        if matches!(rest, "strict" | "likely" | "") {
            continue;
        }
        marks.push(Mark {
            at,
            code: rest
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string(),
            pos: rest.split_whitespace().nth(1).and_then(|p| {
                let (line, col) = p.split_once(':')?;
                Some((line.parse().ok()?, col.parse().unwrap_or(0)))
            }),
            tail: Vec::new(),
        });
    }
    // Closest (diagnostic, marker) pairs of one code first, across all of
    // them: in diagnostic order, a new diagnostic would steal its
    // neighbour's marker and shift every one after it.
    // Distance from the position a marker names, else from its own line:
    // a marker may sit lines below the code it names.
    let mut pairs: Vec<(u32, u32, usize, usize)> = Vec::new();
    for (index, (line, col, code, _)) in found.iter().enumerate() {
        for (at, mark) in marks.iter().enumerate() {
            if mark.code == *code {
                let (l, c) = mark.pos.unwrap_or((mark.at as u32 + 1, *col));
                pairs.push((l.abs_diff(*line), c.abs_diff(*col), index, at));
            }
        }
    }
    pairs.sort_unstable();
    let mut taken: Vec<Option<usize>> = vec![None; marks.len()];
    let mut placed = vec![false; found.len()];
    for (_, _, index, at) in pairs {
        if taken[at].is_none() && !placed[index] {
            taken[at] = Some(index);
            placed[index] = true;
        }
    }
    let extra: Vec<usize> = (0..found.len()).filter(|i| !placed[*i]).collect();
    // The lines to drop, and where each diagnostic's line lands afterwards.
    let mut dropped = vec![false; lines.len()];
    for (at, mark) in marks.iter().enumerate() {
        if taken[at].is_some() {
            continue;
        }
        dropped[mark.at] = true;
        for below in &mark.tail {
            dropped[*below] = true;
        }
    }
    let mut added: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for index in &extra {
        let at = found[*index].0.saturating_sub(1) as usize;
        if at < lines.len() {
            added.entry(at).or_default().push(*index);
        }
    }
    let is_fix = |at: usize| {
        lines[at]
            .split_once("//~")
            .is_some_and(|(_, r)| r.trim().trim_start_matches('^').trim().starts_with("fix:"))
    };
    // Per kept marker: its fix text, and whether a `fix:` line must be added.
    let mut fix_of: Vec<Option<&str>> = vec![None; marks.len()];
    let mut insert_fix = vec![false; lines.len()];
    for (at, mark) in marks.iter().enumerate() {
        let Some(index) = taken[at] else {
            continue;
        };
        fix_of[at] = found[index].3.as_deref();
        let has = mark.tail.iter().any(|t| is_fix(*t));
        match fix_of[at] {
            Some(_) if !has => insert_fix[mark.at] = true,
            None => {
                for t in mark.tail.iter().filter(|t| is_fix(**t)) {
                    dropped[*t] = true;
                }
            }
            _ => {}
        }
    }
    let mut final_of = vec![0u32; lines.len()];
    let mut at_out = 0u32;
    for (at, line) in lines.iter().enumerate() {
        if dropped[at] && prefix_of(line).trim().is_empty() {
            continue;
        }
        at_out += 1;
        final_of[at] = at_out;
        at_out += u32::from(insert_fix[at]);
        for index in added.get(&at).into_iter().flatten() {
            at_out += 1 + u32::from(found[*index].3.is_some());
        }
    }
    let mut rewritten: Vec<Option<String>> = vec![None; lines.len()];
    for (at, mark) in marks.iter().enumerate() {
        let Some(index) = taken[at] else {
            continue;
        };
        let (line, col, code, _) = &found[index];
        let target = final_of
            .get(line.saturating_sub(1) as usize)
            .copied()
            .unwrap_or(*line);
        let prefix = prefix_of(lines[mark.at]);
        for t in mark.tail.iter().filter(|t| is_fix(**t) && !dropped[**t]) {
            if let Some(fix) = fix_of[at] {
                rewritten[*t] = Some(format!("{}//~ fix: {fix}", prefix_of(lines[*t])));
            }
        }
        // A marker without a position cannot match a diagnostic, which always
        // has one (`render_expect` writes `line:?`), so every marker is
        // written with its position.
        rewritten[mark.at] = Some(format!("{prefix}//~ {code} {target}:{col}"));
    }
    let mut out: Vec<String> = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        if dropped[at] && prefix_of(line).trim().is_empty() {
            continue;
        }
        match &rewritten[at] {
            Some(text) => out.push(text.clone()),
            None if dropped[at] => out.push(prefix_of(line).trim_end().to_string()),
            None => out.push(line.to_string()),
        }
        if insert_fix[at] {
            let fix = marks
                .iter()
                .enumerate()
                .find(|(_, m)| m.at == at)
                .and_then(|(i, _)| fix_of[i]);
            out.push(format!("//~ fix: {}", fix.unwrap_or_default()));
        }
        if let Some(indices) = added.get(&at) {
            for index in indices {
                let (line, col, code, fix) = &found[*index];
                let target = final_of
                    .get(line.saturating_sub(1) as usize)
                    .copied()
                    .unwrap_or(*line);
                out.push(format!("//~ {code} {target}:{col}"));
                if let Some(fix) = fix {
                    out.push(format!("//~ fix: {fix}"));
                }
            }
        }
    }
    let mut text = out.join("\n");
    text.push('\n');
    text
}

/// The code before a `//~` marker on the same line.
fn prefix_of(line: &str) -> &str {
    line.split_once("//~")
        .map(|(prefix, _)| prefix)
        .unwrap_or_default()
}

#[test]
fn blessing_moves_adds_and_removes_markers() {
    if crate::pool::filtered() {
        return;
    }
    let before = concat!(
        "fn main() {\n",
        "    let a: i64 = \"no\" //~ E0710 2:1\n",
        "    let b: i64 = true\n",
        "    let c: i64 = 1 //~ E0999 4:2\n",
        "    return\n",
        "}\n",
    );
    let found = vec![
        (2u32, 18u32, "E0710".to_string(), None),
        (3u32, 18u32, "E0711".to_string(), None),
    ];
    let after = blessed(before, &found);
    assert_eq!(
        after,
        concat!(
            "fn main() {\n",
            "    let a: i64 = \"no\" //~ E0710 2:18\n",
            "    let b: i64 = true\n",
            "//~ E0711 3:18\n",
            "    let c: i64 = 1\n",
            "    return\n",
            "}\n",
        )
    );
    assert_eq!(
        blessed(&after, &found),
        after,
        "a second bless changes nothing"
    );
}

#[test]
fn blessing_an_added_diagnostic_keeps_the_old_markers() {
    if crate::pool::filtered() {
        return;
    }
    let before = concat!(
        "fn main() {\n",
        "    let a = 1\n",
        "    let b = 2 //~ E0805 3:9\n",
        "}\n",
    );
    let found = vec![
        (2u32, 9u32, "E0805".to_string(), None),
        (3u32, 9u32, "E0805".to_string(), None),
    ];
    assert_eq!(
        blessed(before, &found),
        concat!(
            "fn main() {\n",
            "    let a = 1\n",
            "//~ E0805 2:9\n",
            "    let b = 2 //~ E0805 4:9\n",
            "}\n",
        )
    );
}

#[test]
fn blessing_pairs_by_the_position_a_marker_names() {
    if crate::pool::filtered() {
        return;
    }
    let before = concat!(
        "fn main() {\n",
        "    let a = 1\n",
        "    let b = 2\n",
        "//~ E0805 2:9\n",
        "}\n",
    );
    let found = vec![
        (2u32, 9u32, "E0805".to_string(), None),
        (3u32, 9u32, "E0805".to_string(), None),
    ];
    let after = blessed(before, &found);
    assert!(after.contains("//~ E0805 2:9\n"), "{after}");
    assert!(after.contains("//~ E0805 3:9\n"), "{after}");
    assert_eq!(
        blessed(&after, &found),
        after,
        "a second bless changes nothing"
    );
}

#[test]
fn blessing_writes_the_certain_fix_and_is_a_fixed_point() {
    if crate::pool::filtered() {
        return;
    }
    let fix = |t: &str| Some(t.to_string());
    let before = concat!(
        "fn main() {\n",
        "    let a = 1\n",
        "    let b = 2 //~ E0805 3:9\n",
        "    let c = 3\n",
        "    let d = 4\n",
        "}\n",
    );
    // The diagnostics sit on source lines 2, 3 and 5.
    let found0 = vec![
        (2u32, 9u32, "E0805".to_string(), fix("one")),
        (3u32, 9u32, "E0805".to_string(), fix("two")),
        (5u32, 9u32, "E0806".to_string(), None),
    ];
    let after = blessed(before, &found0);
    assert!(after.contains("//~ fix: one\n"), "{after}");
    assert!(after.contains("//~ fix: two\n"), "{after}");
    // The checker reports the blessed file's own lines; re-derive them.
    let moved: Vec<(u32, u32, String, Option<String>)> = {
        let src: Vec<&str> = after.lines().collect();
        let line_of = |needle: &str| {
            src.iter()
                .position(|l| l.trim_start().starts_with(needle))
                .map_or(0, |i| i as u32 + 1)
        };
        vec![
            (line_of("let a"), 9, "E0805".to_string(), fix("one")),
            (line_of("let b"), 9, "E0805".to_string(), fix("two")),
            (line_of("let d"), 9, "E0806".to_string(), None),
        ]
    };
    assert_eq!(
        blessed(&after, &moved),
        after,
        "a second bless changes nothing"
    );
}

/// One expectation per line, for the failure message.
fn render_expect(want: &[(u32, Option<u32>, String, Option<String>)]) -> String {
    let lines: Vec<String> = want
        .iter()
        .map(|(line, col, code, fix)| {
            let at = match col {
                Some(col) => format!("{line}:{col}"),
                None => format!("{line}:?"),
            };
            match fix {
                Some(fix) => format!("{at} {code} fix: {fix}"),
                None => format!("{at} {code}"),
            }
        })
        .collect();
    if lines.is_empty() {
        return "(no diagnostics)".to_string();
    }
    lines.join("\n")
}

/// One diagnostic per line, for the failure message.
fn render(found: &[(u32, u32, String, Option<String>)]) -> String {
    let lines: Vec<String> = found
        .iter()
        .map(|(line, col, code, fix)| match fix {
            Some(fix) => format!("{line}:{col} {code} fix: {fix}"),
            None => format!("{line}:{col} {code}"),
        })
        .collect();
    if lines.is_empty() {
        return "(no diagnostics)".to_string();
    }
    lines.join("\n")
}
