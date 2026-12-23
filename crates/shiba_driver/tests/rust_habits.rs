//! The `tests/rust_habits` gate: each fixture is Rust as a model writes it
//! with no context (rustfmt's layout, Rust's spellings), and must check with
//! no error: only `W0006` and other warnings.
//!
//! `KNOWN_FAILING` names the fixtures that do not pass yet. One of them
//! passing fails the test, so the list only shrinks.

use crate::fixture_header::{header, Expect};
use crate::pool;

use std::fs;
use std::path::{Path, PathBuf};

use shiba_diag::Severity;
use shiba_driver::{Emit, Options, PackageSource, Session, StdCache};

/// Fixtures (by file stem) that still report an error, with what stops them.
const KNOWN_FAILING: &[&str] = &[];

fn fixtures() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/rust_habits");
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|why| panic!("{}: {why}", dir.display()))
        .map(|entry| entry.expect("read the directory").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "shiba"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "{} holds no fixture", dir.display());
    pool::select_anywhere(paths, std::env::var("SHIBA_FIXTURE").ok().as_deref())
}

/// The errors checking `fixture` reports, as `CODE line: message`.
fn errors(fixture: &Path) -> Vec<String> {
    let text = fs::read_to_string(fixture).expect("read the fixture");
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
        ..Options::default()
    });
    session.share_std(StdCache::global());
    let _ = session.compile_package(&package);
    session
        .diagnostics()
        .iter()
        .filter(|diag| diag.severity == Severity::Error)
        .map(|diag| {
            let line = diag.spans.first().map_or(0, |(span, _)| {
                text[..(span.lo as usize).min(text.len())]
                    .matches('\n')
                    .count()
                    + 1
            });
            format!("{} {line}: {}", diag.code.as_str(), diag.message)
        })
        .collect()
}

#[test]
fn rust_habits_check_without_errors() {
    let fixtures = fixtures();
    let stems: Vec<String> = fixtures
        .iter()
        .map(|path| {
            path.file_stem()
                .expect("a stem")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    for known in KNOWN_FAILING {
        assert!(
            stems.iter().any(|stem| stem == known),
            "KNOWN_FAILING names `{known}`, which is no fixture"
        );
    }
    let problems = std::sync::Mutex::new(Vec::new());
    pool::for_each(&fixtures, |fixture| {
        let stem = fixture.file_stem().expect("a stem").to_string_lossy();
        let found = errors(fixture);
        let known = KNOWN_FAILING.contains(&stem.as_ref());
        let problem = match (found.is_empty(), known) {
            (true, true) => format!("{stem}: passes now; take it off KNOWN_FAILING"),
            (false, false) => format!("{stem}:\n    {}", found.join("\n    ")),
            _ => return,
        };
        problems.lock().expect("the list").push(problem);
    });
    let mut problems = problems.into_inner().expect("the list");
    problems.sort();
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// A habit fixture that declares `//! stdout:` is built, run, and compared:
/// the check above says a habit *compiles*, this says it *behaves*.
///
/// Only running a fixture catches a codegen bug in it. A fixture with no
/// `//! stdout:` block is skipped, so this adds coverage without rewriting the
/// fixtures that cannot be compared (time, addresses, hash-map order, threads
/// racing on stdout).
///
/// Debug profile only: `tests/run` already covers llvm, lto and wasm for the
/// behaviour of the features these exercise.
#[test]
fn rust_habits_with_stdout_run_and_match() {
    // `fixtures()` already applied `SHIBA_FIXTURE` (a filter naming a
    // `tests/run` stem selects nothing here, which is no error).
    let selected: Vec<PathBuf> = (fixtures().into_iter())
        .filter(|path| {
            let text = fs::read_to_string(path).unwrap_or_default();
            Expect::declares_stdout(&text)
        })
        .collect();
    if selected.is_empty() {
        // Nothing declares output yet, or the filter picked none of the ones
        // that do.
        return;
    }
    let problems = std::sync::Mutex::new(Vec::new());
    pool::for_each(&selected, |fixture| {
        if let Some(problem) = run_habit(fixture) {
            problems.lock().expect("the list").push(problem);
        }
    });
    let mut problems = problems.into_inner().expect("the list");
    problems.sort();
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// Build and run one habit fixture, or say what differed.
fn run_habit(fixture: &Path) -> Option<String> {
    let name = fixture.file_name()?.to_string_lossy().into_owned();
    let text = fs::read_to_string(fixture).expect("read the fixture");
    let expect = header(&text);
    if cfg!(windows) && expect.windows_skip.is_some() {
        return None;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(src.join("main.shiba"), &text).expect("write the fixture");
    let mut package = PackageSource::load("fixture", dir.path()).expect("load the fixture");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let options = Options {
        root: dir.path().to_path_buf(),
        out_dir: dir.path().join("out"),
        emit: Emit::Exe,
        ..Options::default()
    };
    let mut session = Session::new(options);
    session.share_std(StdCache::global());
    let artifacts = session.compile_package(&package).ok()?;
    let output = artifacts.output?;
    let mut command = std::process::Command::new(&output);
    command.current_dir(dir.path());
    command.args(&expect.args);
    for (key, value) in &expect.env {
        command.env(key, value);
    }
    let run = crate::run::run_bounded(&name, command, crate::run::fixture_timeout(), expect.memory);
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    let exit = crate::ended(&run.status).unwrap_or_else(|signal| 128 + signal);
    if stdout != expect.stdout {
        return Some(format!(
            "{name}: stdout differs\n  expected: {expect:?}\n  printed: {stdout:?}\n  stderr: {stderr}"
        ));
    }
    if exit != expect.exit {
        return Some(format!(
            "{name}: exit {exit}, expected {}; stderr: {stderr}",
            expect.exit
        ));
    }
    None
}
