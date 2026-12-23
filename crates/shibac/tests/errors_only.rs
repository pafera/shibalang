//! `--errors-only` prints errors alone; the counts still say how many
//! warnings there were.

use std::fs;
use std::path::Path;

fn shibac(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run shibac");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// One warning (`as_truncating`) and one error (a `String` for an `i32`).
fn package() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(
        dir.path().join("src/main.shiba"),
        "fn narrow(n: i64) -> i32 {\n    n as i32\n}\n\n\
         fn bad() -> i32 {\n    \"x\"\n}\n\n\
         fn main() {\n    println(\"{} {}\", narrow(4), bad())\n}\n",
    )
    .expect("main");
    dir
}

fn lines(text: &str, severity: &str) -> usize {
    text.lines()
        .filter(|line| line.contains(&format!("\"severity\":\"{severity}\"")))
        .count()
}

#[test]
fn the_default_prints_the_warning_and_the_error() {
    let dir = package();
    let (code, out, err) = shibac(dir.path(), &["check", "--diag", "json"]);
    assert_eq!(code, 1, "{err}");
    assert_eq!(
        (lines(&out, "error"), lines(&out, "warning")),
        (1, 1),
        "{out}"
    );
}

#[test]
fn errors_only_drops_the_warning_in_the_diag_form_and_keeps_the_counts() {
    let dir = package();
    let (code, out, err) = shibac(dir.path(), &["check", "--errors-only", "--diag", "json"]);
    assert_eq!(code, 1, "the exit code is the unfiltered report's: {err}");
    assert_eq!(
        (lines(&out, "error"), lines(&out, "warning")),
        (1, 0),
        "{out}"
    );
    assert!(
        err.contains("1 error, 1 warning"),
        "the counts are true: {err}"
    );
}

#[test]
fn errors_only_filters_the_json_object_and_data_keeps_the_count() {
    let dir = package();
    let (code, out, err) = shibac(dir.path(), &["check", "--errors-only", "--json"]);
    assert_eq!(code, 1, "{err}");
    let value: serde_json::Value = serde_json::from_str(out.trim()).expect("one json object");
    let severities: Vec<&str> = value["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .filter_map(|diag| diag["severity"].as_str())
        .collect();
    assert_eq!(severities, ["error"], "{out}");
    assert_eq!(value["data"]["warnings"], 1, "{out}");
}

#[test]
fn errors_only_in_the_human_form_prints_no_warning() {
    let dir = package();
    let (code, _, err) = shibac(dir.path(), &["check", "--errors-only", "--diag", "human"]);
    assert_eq!(code, 1);
    assert!(err.contains("error"), "{err}");
    assert!(
        !err.contains("warning[") && !err.contains("warning:"),
        "{err}"
    );
}

/// A withheld warning is not a printed one, so the next default check must
/// print it rather than count it as hidden: whichever command withheld it.
#[test]
fn a_warning_errors_only_withheld_prints_on_the_next_default_check() {
    for first in [&["check"][..], &["build"], &["fix"]] {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(
            dir.path().join("shiba.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .expect("manifest");
        fs::create_dir_all(dir.path().join("src")).expect("src");
        fs::write(
            dir.path().join("src/main.shiba"),
            "fn narrow(n: i64) -> i32 {\n    n as i32\n}\n\nfn main() {\n    println(\"{}\", narrow(4))\n}\n",
        )
        .expect("main");
        let mut args = first.to_vec();
        args.extend(["--errors-only", "--diag", "json"]);
        let (code, out, err) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{first:?}: {err}");
        assert_eq!(lines(&out, "warning"), 0, "{first:?}: {out}");
        let (code, out, err) = shibac(dir.path(), &["check", "--diag", "json"]);
        assert_eq!(code, 0, "{err}");
        assert_eq!(
            lines(&out, "warning"),
            1,
            "{first:?} withheld the warning, so it was never shown: {out}{err}"
        );
    }
}

/// `--errors-only` keeps the daemon's incremental cache, so a second
/// flagged run reuses the first's verdicts instead of checking every body
/// again (6.3 s cold vs 0.1 s warm).
#[test]
fn errors_only_reuses_the_last_runs_verdicts() {
    // No error: an error dirties every body, and a dirty body is re-checked
    // whatever the flag says. The warning alone leaves the keys clean.
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(
        dir.path().join("src/main.shiba"),
        "fn narrow(n: i64) -> i32 {\n    n as i32\n}\n\nfn main() {\n    println(\"{}\", narrow(4))\n}\n",
    )
    .expect("main");
    let warm = |args: &[&str]| {
        let output = crate::shibac_cmd()
            .current_dir(dir.path())
            .env("SHIBA_TIMINGS", "1")
            .args(args)
            .output()
            .expect("run shibac");
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    // The first run checks everything; the second must read the record the
    // first left rather than check a body again. `check` runs two passes
    // (plain, then `cfg(test)`), and each leaves its own record.
    let cold = warm(&["check", "--tests", "--errors-only"]);
    let again = warm(&["check", "--tests", "--errors-only"]);
    assert!(
        !cold.contains("replay:"),
        "the first run had no record to replay: {cold}"
    );
    assert!(
        again.contains("replay:"),
        "the flag left and read the cache: {again}"
    );
    assert!(
        !again.contains("\"severity\":\"warning\""),
        "the flag still withholds warnings: {again}"
    );
}

/// The cache an `--errors-only` run leaves must not claim the reader saw
/// its warnings, so the plain check after it prints them instead of counting
/// them as hidden — and the plain check after *that* may fold them.
#[test]
fn errors_only_keeps_the_cache_without_hiding_the_warnings() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(
        dir.path().join("src/main.shiba"),
        "fn narrow(n: i64) -> i32 {\n    n as i32\n}\n\nfn main() {\n    println(\"{}\", narrow(4))\n}\n",
    )
    .expect("main");
    let run = |args: &[&str]| {
        let output = crate::shibac_cmd()
            .current_dir(dir.path())
            .args(args)
            .output()
            .expect("run shibac");
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let (code, out, err) = run(&["check", "--tests", "--errors-only", "--diag", "json"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(lines(&out, "warning"), 0, "{out}");
    // The first plain check prints the warning the flag withheld.
    let (code, out, err) = run(&["check", "--tests", "--diag", "json"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        lines(&out, "warning"),
        1,
        "the flag withheld it, so the reader never saw it: {out}{err}"
    );
    // The second may fold it: now the reader has.
    let (_, out, _) = run(&["check", "--tests", "--diag", "json"]);
    assert_eq!(
        lines(&out, "warning"),
        0,
        "the reader has seen it, so a count may stand for it: {out}"
    );
}

/// With an error, the flag keeps the cache and still prints the error on
/// every run — the cache may not swallow a diagnostic.
#[test]
fn errors_only_prints_the_error_on_every_run() {
    let dir = package();
    for _ in 0..2 {
        let (code, out, err) = shibac(
            dir.path(),
            &["check", "--tests", "--errors-only", "--diag", "json"],
        );
        assert_eq!(code, 1, "{err}");
        assert_eq!(lines(&out, "error"), 1, "{out}");
        assert_eq!(lines(&out, "warning"), 0, "{out}");
    }
}
