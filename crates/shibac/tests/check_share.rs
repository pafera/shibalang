//! `check`'s `cfg(test)` pass takes the plain pass's disk texts and
//! scans, and, for a file that never says `test`, its filtered and expanded
//! tree. Each share prints its hit count under `SHIBA_TIMINGS=1`; an edit between runs
//! must still be what the next run reports.

use std::fs;
use std::path::Path;

struct Run {
    code: i32,
    out: String,
    err: String,
}

fn check(dir: &Path) -> Run {
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(["check", "--diag", "human"])
        .env("SHIBA_TIMINGS", "1")
        .output()
        .expect("run shibac");
    Run {
        code: output.status.code().expect("shibac exited"),
        out: String::from_utf8_lossy(&output.stdout).into_owned(),
        err: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// The first number after `prefix` on the last line that has it.
fn count(err: &str, prefix: &str) -> usize {
    let line = (err.lines().rev())
        .find_map(|line| line.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("no `{prefix}` in:\n{err}"));
    let word = line.split_whitespace().next().expect("a count");
    word.parse().expect("a number")
}

const MAIN: &str = "fn main() {\n    println(\"{}\", pkg::util::one())\n}\n";
const UTIL: &str =
    "#[derive(Clone)]\npub struct P {\n    x: i32\n}\n\npub fn one() -> i32 {\n    1\n}\n";
const TESTS: &str = "use pkg::util::one\n\n#[test]\nfn t() {\n    assert_eq(one(), 1)\n}\n";

fn write(dir: &Path, name: &str, text: &str) {
    fs::write(dir.join("src").join(name), text).expect("write");
}

#[test]
fn the_test_pass_shares_texts_and_expansion_and_sees_each_edit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    fs::write(
        root.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(root.join("src")).expect("src");
    write(root, "main.shiba", MAIN);
    write(root, "util.shiba", UTIL);
    write(root, "util_tests.shiba", TESTS);
    let first = check(root);
    assert_eq!(first.code, 0, "{}{}", first.out, first.err);
    // Every share hits: `main` and `util` never say `test`.
    assert!(count(&first.err, "texts: ") >= 2, "{}", first.err);
    assert!(count(&first.err, "scan: ") >= 2, "{}", first.err);
    assert!(count(&first.err, "expanded: ") >= 2, "{}", first.err);
    // Edits between runs; each run must report its own text, once.
    let edits: [(&str, String, &str); 4] = [
        // An error in a file both passes took expanded from the plain one.
        (
            "util.shiba",
            UTIL.replace("    1\n", "    \"no\"\n"),
            "util.shiba:7:5",
        ),
        // A `cfg(test)` item added to a file that was shared expanded.
        (
            "util.shiba",
            format!("{UTIL}\n#[cfg(test)]\nfn only() -> i32 {{\n    \"no\"\n}}\n"),
            "util.shiba:12:5",
        ),
        // A `cfg(not(test))` one: the plain pass alone reports it.
        (
            "util.shiba",
            format!("{UTIL}\n#[cfg(not(test))]\nfn plain() -> i32 {{\n    \"no\"\n}}\n"),
            "util.shiba:12:5",
        ),
        // A test file's own error.
        (
            "util_tests.shiba",
            TESTS.replace("one(), 1", "one(), \"no\""),
            "util_tests.shiba:5:",
        ),
    ];
    for (name, text, place) in edits {
        write(root, "util.shiba", UTIL);
        write(root, "util_tests.shiba", TESTS);
        write(root, name, &text);
        let run = check(root);
        let shown = format!("{}{}", run.out, run.err);
        assert_ne!(run.code, 0, "{name}: {shown}");
        assert_eq!(shown.matches(place).count(), 1, "{place} once in:\n{shown}");
    }
    write(root, "util.shiba", UTIL);
    write(root, "util_tests.shiba", TESTS);
    let clean = check(root);
    assert_eq!(clean.code, 0, "{}{}", clean.out, clean.err);
}

/// `cfg(test)` is on for the package under test only, as rustc sets
/// it for the crate under test alone: a dependency's `#[cfg(test)]` items and
/// `*_tests.shiba` files are never checked, its `#[cfg(not(test))]` ones are
/// there for the test pass too, and its files are shared expanded even when
/// they say `test`.
#[test]
fn a_dependency_is_checked_without_cfg_test() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (app, dep) = (dir.path().join("app"), dir.path().join("dep"));
    for root in [&app, &dep] {
        fs::create_dir_all(root.join("src")).expect("src");
    }
    fs::write(
        app.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\ndep = { path = \"../dep\" }\n",
    )
    .expect("manifest");
    fs::write(
        dep.join("shiba.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    // The app holds test code, so the `cfg(test)` pass runs; `dep`'s does not
    // reach it even though its file says `test`.
    write(
        &app,
        "main.shiba",
        "fn main() {\n    println(\"{}\", dep::mode())\n}\n\n#[test]\nfn app_test() {\n    assert(dep::mode() == 1)\n}\n",
    );
    write(
        &dep,
        "lib.shiba",
        "#[cfg(not(test))]\npub fn mode() -> i32 {\n    1\n}\n\n#[cfg(test)]\nfn broken() -> i32 {\n    \"no\"\n}\n",
    );
    write(
        &dep,
        "lib_tests.shiba",
        "#[test]\nfn t() {\n    let x: i32 = \"no\"\n}\n",
    );
    let run = check(&app);
    assert_eq!(run.code, 0, "{}{}", run.out, run.err);
    // `dep`'s file says `test`, yet the test pass takes it expanded.
    assert!(count(&run.err, "expanded: ") >= 2, "{}", run.err);
    // The app's own `cfg(test)` code is still checked.
    write(
        &app,
        "main_tests.shiba",
        "#[test]\nfn t() {\n    let x: i32 = \"no\"\n}\n",
    );
    let run = check(&app);
    let shown = format!("{}{}", run.out, run.err);
    assert_ne!(run.code, 0, "{shown}");
    assert_eq!(shown.matches("main_tests.shiba:3:").count(), 1, "{shown}");
    assert!(
        !shown.contains("lib_tests") && !shown.contains("lib.shiba"),
        "{shown}"
    );
}

/// With `--tests` the plain pass is not the last compile, so
/// it frees its session; only the `cfg(test)` pass leaks it. `--no-tests` leaks
/// its one pass.
#[test]
fn check_tests_frees_the_plain_pass_and_only_the_last_skips_teardown() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    fs::write(
        root.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(root.join("src")).expect("src");
    write(root, "main.shiba", MAIN);
    write(root, "util.shiba", UTIL);
    write(root, "util_tests.shiba", TESTS);
    let lines = |flag: &str, what: &str| {
        let out = crate::shibac_cmd()
            .current_dir(root)
            .args(["check", "--no-daemon", flag])
            .env("SHIBA_TIMINGS", "1")
            .env("SHIBA_INCREMENTAL", "0")
            .output()
            .expect("run shibac");
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{err}");
        err.lines()
            .filter(|l| *l == format!("teardown: {what}"))
            .count()
    };
    assert_eq!(lines("--tests", "freed"), 1);
    assert_eq!(lines("--tests", "skipped"), 1);
    assert_eq!(lines("--no-tests", "freed"), 0);
    assert_eq!(lines("--no-tests", "skipped"), 1);
}
