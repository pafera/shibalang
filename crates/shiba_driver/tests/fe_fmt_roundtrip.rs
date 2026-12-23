//! `shibac fmt` must keep a program valid: the output of every `tests/run`
//! and `tests/fmt` file parses, formats to itself, and checks exactly as the
//! input did.

use crate::pool;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use shiba_diag::{ErrorSink, Severity};
use shiba_driver::{Emit, Options, PackageSource, Session, StdCache};

fn files() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
    let mut paths = Vec::new();
    for dir in ["run", "fmt"] {
        for entry in fs::read_dir(root.join(dir)).expect("read the directory") {
            let path = entry.expect("entry").path();
            let ext = path.extension().and_then(|ext| ext.to_str());
            if matches!(ext, Some("shiba" | "expected")) {
                paths.push(path);
            }
        }
    }
    paths.sort();
    paths
}

/// Format `text`, or `None` when it does not parse.
fn format(text: &str) -> Option<String> {
    let mut sm = shiba_span::SourceMap::new();
    let id = sm.add_file("<fmt>", text);
    let mut sink = ErrorSink::new();
    let tokens = shiba_lexer::tokenize(id, text, &mut sink);
    let file = shiba_parser::parse_file(id, text, &tokens, &mut sink);
    (!sink.has_errors()).then(|| shiba_fmt::format_file(&file, &sm))
}

/// The sorted error codes `shibac check` reports for `text`.
fn error_codes(text: &str) -> Vec<String> {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(src.join("main.shiba"), text).expect("write");
    crate::run::stage_data(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/run")
            .as_path(),
        &src,
    );
    let mut package = PackageSource::load("fixture", dir.path()).expect("load");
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
    let mut codes: Vec<String> = session
        .diagnostics()
        .iter()
        .filter(|diag| diag.severity == Severity::Error)
        .map(|diag| diag.code.to_string())
        .collect();
    codes.sort();
    codes
}

#[test]
fn fe_formatted_fixtures_still_parse_and_check() {
    if crate::pool::filtered() {
        return;
    }
    let seen = AtomicUsize::new(0);
    pool::for_each(&files(), |path| {
        let text = fs::read_to_string(path).expect("read");
        let Some(formatted) = format(&text) else {
            return;
        };
        let name = path.display();
        let again = format(&formatted).unwrap_or_else(|| panic!("{name}: output does not parse"));
        assert_eq!(again, formatted, "{name}: formatting is not idempotent");
        if formatted != text {
            assert_eq!(
                error_codes(&formatted),
                error_codes(&text),
                "{name}: formatting changed the diagnostics"
            );
        }
        seen.fetch_add(1, Ordering::Relaxed);
    });
    let seen = seen.into_inner();
    assert!(seen > 50, "only {seen} files were exercised");
}
