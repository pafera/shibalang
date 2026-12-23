//! With `SHIBA_FIXTURE` set, a test that does not run the named fixtures
//! must return at once. Every `#[test]` in `tests/*.rs` starts with
//! `crate::pool::filtered()`, except the fixture loops themselves.

use std::path::Path;

/// Tests that apply `SHIBA_FIXTURE` themselves (`select_anywhere`).
const FIXTURE_LOOPS: [&str; 2] = [
    "rust_habits_check_without_errors",
    "rust_habits_with_stdout_run_and_match",
];

#[test]
fn every_test_but_the_fixture_loops_skips_under_a_fixture_filter() {
    if crate::pool::filtered() {
        return;
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut bad = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("read tests/") {
        let path = entry.expect("entry").path();
        if path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read a test file");
        let lines: Vec<&str> = text.lines().collect();
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        // A sharded loop outside `run`/`ui` has to guard its runner too.
        for line in lines.iter().filter(|l| l.starts_with("pool::shards!(")) {
            let runner = line
                .rsplit("=> ")
                .next()
                .unwrap_or("")
                .trim_end_matches(");");
            let at = lines
                .iter()
                .position(|l| l.starts_with(&format!("fn {runner}(")));
            let guarded = at
                .and_then(|at| lines.get(at + 1))
                .is_some_and(|l| l.contains("filtered()"));
            if !guarded && !matches!(file.as_str(), "run.rs" | "ui.rs") {
                bad.push(format!("{file}: {runner}"));
            }
        }
        for (at, line) in lines.iter().enumerate() {
            if line.trim() != "#[test]" {
                continue;
            }
            let Some(sig) = lines[at..].iter().position(|l| l.starts_with("fn ")) else {
                continue;
            };
            let name = lines[at + sig].trim_start_matches("fn ");
            let name = name.split('(').next().unwrap_or(name);
            let guarded = lines
                .get(at + sig + 1)
                .is_some_and(|l| l.contains("crate::pool::filtered()"));
            if !guarded && !FIXTURE_LOOPS.contains(&name) {
                bad.push(format!(
                    "{}: {name}",
                    path.file_name().unwrap().to_string_lossy()
                ));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "no SHIBA_FIXTURE guard:\n{}",
        bad.join("\n")
    );
}
