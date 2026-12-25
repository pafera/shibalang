//! `shibac` plumbing: names, `--json`, signals, `$SHIBA_CC`, `fix`, the lockfile.

use std::fs;
use std::path::Path;

use serde_json::Value;
use tempfile::TempDir;

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn shibac_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Run {
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(args)
        .envs(env.iter().copied())
        .output()
        .expect("run shibac");
    Run {
        code: output.status.code().expect("shibac exited"),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn shibac(dir: &Path, args: &[&str]) -> Run {
    shibac_env(dir, args, &[])
}

fn envelope(run: &Run) -> Value {
    serde_json::from_str(run.stdout.trim())
        .unwrap_or_else(|why| panic!("one JSON object on stdout ({why}): {}", run.stdout))
}

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

fn package(main: &str) -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "shiba.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    );
    write(dir.path(), "src/main.shiba", main);
    dir
}

#[test]
fn new_maps_hyphens_and_rejects_bad_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    let made = shibac(dir.path(), &["new", "my-app"]);
    assert_eq!(made.code, 0, "{}{}", made.stdout, made.stderr);
    let root = dir.path().join("my-app");
    let manifest = fs::read_to_string(root.join("shiba.toml")).expect("manifest");
    assert!(manifest.contains("name = \"my_app\""), "{manifest}");
    let built = shibac(&root, &["build"]);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);

    for bad in ["_x", "My.App", "1st", "Upper"] {
        let run = shibac(dir.path(), &["new", bad]);
        assert_eq!(run.code, 2, "{bad}: {}{}", run.stdout, run.stderr);
        assert!(!dir.path().join(bad).exists(), "{bad} was created");
    }
}

#[test]
fn init_maps_dots_and_builds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("ok.app");
    fs::create_dir(&root).expect("mkdir");
    let init = shibac(&root, &["init"]);
    assert_eq!(init.code, 0, "{}{}", init.stdout, init.stderr);
    let built = shibac(&root, &["build"]);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
}

#[test]
fn run_json_keeps_stdout_for_the_envelope() {
    let dir = package("fn main() {\n    println(\"from the program\")\n}\n");
    let run = shibac(dir.path(), &["run", "--json"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let value = envelope(&run);
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"]["exit"], 0);
    assert!(run.stderr.contains("from the program"), "{}", run.stderr);
}

#[test]
fn a_panic_is_a_signal_exit() {
    let dir = package("fn main() {\n    assert(false, \"boom\")\n}\n");
    let run = shibac(dir.path(), &["run", "--json"]);
    // Unix: killed by SIGABRT (128 + 6). Windows has no signals: an abort
    // exits with 3, as Rust's MSVC programs do (docs/windows.md).
    let expected = if cfg!(windows) { 3 } else { 134 };
    assert_eq!(run.code, expected, "{}{}", run.stdout, run.stderr);
    if cfg!(unix) {
        assert!(run.stderr.contains("SIGABRT"), "{}", run.stderr);
    }
    let value = envelope(&run);
    assert_eq!(value["ok"], false);
    assert_eq!(value["data"]["exit"], expected);
    assert_eq!(value["data"]["panic"]["code"], "P0005");
    assert!(value["data"]["panic"]["message"]
        .as_str()
        .is_some_and(|m| m.contains("boom")));
}

#[test]
fn clap_errors_become_an_envelope_under_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = shibac(dir.path(), &["--json", "bogus"]);
    assert_eq!(run.code, 2, "{}{}", run.stdout, run.stderr);
    let value = envelope(&run);
    assert_eq!(value["ok"], false);
    let message = value["data"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("bogus"), "{message}");
    // Without --json clap keeps its own text.
    let plain = shibac(dir.path(), &["bogus"]);
    assert_eq!(plain.code, 2);
    assert!(plain.stdout.is_empty(), "{}", plain.stdout);
}

#[test]
fn a_missing_c_compiler_exits_three() {
    let dir = package("fn main() {}\n");
    let missing = [("SHIBA_CC", "no-such-cc")];
    let run = shibac_env(dir.path(), &["build", "--diag", "human"], &missing);
    assert_eq!(run.code, 3, "{}{}", run.stdout, run.stderr);
    assert!(run.stderr.contains("SHIBA_CC"), "{}", run.stderr);
    assert!(run.stderr.contains("no-such-cc"), "{}", run.stderr);
    let split = shibac_env(
        dir.path(),
        &["build"],
        &[("SHIBA_CC", if cfg!(windows) { "clang -w" } else { "cc -w" })],
    );
    assert_eq!(split.code, 0, "{}{}", split.stdout, split.stderr);
}

#[test]
fn a_test_filter_matching_nothing_fails() {
    let dir = package(concat!(
        "#[test]\nfn adds() {\n    assert(1 + 1 == 2, \"sum\")\n}\n\n",
        "fn main() {}\n"
    ));
    let run = shibac(dir.path(), &["test", "nomatch"]);
    assert_ne!(run.code, 0);
    assert!(run.stdout.contains("nomatch"), "{}", run.stdout);
    let ok = shibac(dir.path(), &["test", "adds"]);
    assert_eq!(ok.code, 0, "{}{}", ok.stdout, ok.stderr);
}

#[test]
fn explain_takes_numbers_lowercase_and_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    for form in ["715", "e0715", "E0715"] {
        let run = shibac(dir.path(), &["explain", form]);
        assert_eq!(run.code, 0, "{form}: {}{}", run.stdout, run.stderr);
        assert!(run.stdout.starts_with("E0715:"), "{}", run.stdout);
    }
    let run = shibac(dir.path(), &["explain", "E9999", "--json"]);
    assert_eq!(run.code, 2);
    assert_eq!(envelope(&run)["ok"], false);
}

/// `explain --list` names every code; a Rust code points at its shiba one.
#[test]
fn explain_lists_codes_and_maps_rust_codes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = shibac(dir.path(), &["explain", "--list"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout
            .contains("E0710  Two types that must be equal are not."),
        "{}",
        run.stdout
    );
    let run = shibac(dir.path(), &["explain", "--list", "--json"]);
    let codes = envelope(&run)["data"]["codes"].clone();
    assert!(codes.as_array().is_some_and(|rows| rows
        .iter()
        .any(|row| row["code"] == "E0710" && row["title"].is_string())));
    let run = shibac(dir.path(), &["explain", "E0308"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout
            .contains("E0308 is Rust's code; shibalang reports it as E0710"),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("E0710:"), "{}", run.stdout);
    let run = shibac(dir.path(), &["explain", "E0382", "--json"]);
    let data = envelope(&run)["data"].clone();
    assert_eq!(
        (data["code"].as_str(), data["rust_code"].as_str()),
        (Some("E0801"), Some("E0382"))
    );
    // A code both languages have stays shiba's.
    let run = shibac(dir.path(), &["explain", "E0004"]);
    assert!(run.stdout.starts_with("E0004:"), "{}", run.stdout);
}

/// `--list` is one short line per code; a code Rust uses for something
/// else says what Rust means and where shibalang reports that.
#[test]
fn explain_list_is_short_and_rust_collisions_are_named() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = shibac(dir.path(), &["explain", "--list"]);
    for line in run.stdout.lines() {
        assert!(line.chars().count() <= 90, "{line}");
    }
    assert!(
        run.stdout
            .contains("E0743  A trait is used as `dyn Trait` but is not object safe\n"),
        "{}",
        run.stdout
    );
    for (code, shiba) in [
        ("E0502", "E0802 or E0803"),
        ("E0505", "E0804"),
        ("E0506", "E0804"),
        ("E0507", "E0806"),
    ] {
        let run = shibac(dir.path(), &["explain", code]);
        assert!(
            run.stdout.starts_with(&format!("{code}:")),
            "{}",
            run.stdout
        );
        assert!(
            run.stdout
                .contains(&format!("Not Rust's {code}, which means: ")),
            "{}",
            run.stdout
        );
        assert!(
            run.stdout
                .contains(&format!("shibalang reports that as {shiba}.")),
            "{}",
            run.stdout
        );
    }
    // Every other shared number too; no shiba equivalent says so.
    let run = shibac(dir.path(), &["explain", "E0013"]);
    assert!(
        run.stdout.contains("Not Rust's E0013, which means: ")
            && run.stdout.contains("shibalang has no code for that."),
        "{}",
        run.stdout
    );
    let run = shibac(dir.path(), &["explain", "E0004"]);
    assert!(
        run.stdout.contains("shibalang reports that as E0330."),
        "{}",
        run.stdout
    );
    let run = shibac(dir.path(), &["explain", "E0330"]);
    assert!(!run.stdout.contains("Not Rust's"), "{}", run.stdout);
}

/// `app` depending on `left`, whose source is `left_src`.
fn with_dep(left_src: &str) -> TempDir {
    let dir = package("fn main() {}\n");
    write(
        dir.path(),
        "shiba.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = { path = \"left\" }\n",
    );
    write(
        dir.path(),
        "left/shiba.toml",
        "[package]\nname = \"left\"\nversion = \"0.1.0\"\n",
    );
    write(dir.path(), "left/src/lib.shiba", left_src);
    dir
}

/// A file argument reaching the package through a symlink is its file.
#[cfg(unix)]
#[test]
fn check_takes_a_file_through_a_symlink() {
    let dir = package("fn main() {\n    let x: i32 = true\n}\n");
    let links = tempfile::tempdir().expect("tempdir");
    let link = links.path().join("p");
    std::os::unix::fs::symlink(dir.path(), &link).expect("link");
    let main = link.join("src/main.shiba");
    let run = shibac(dir.path(), &["check", main.to_str().expect("utf8")]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("E0"), "{}{}", run.stdout, run.stderr);
}

/// A `check` file or `--only` prefix that names no source file of the package
/// is a usage error, not a clean check of nothing.
#[test]
fn check_rejects_a_file_or_prefix_that_names_no_source() {
    let dir = package("fn main() {}\n");
    for args in [
        &["check", "src/nope.shiba", "--json"][..],
        &["check", "--only", "src/nope", "--json"][..],
    ] {
        let run = shibac(dir.path(), args);
        assert_eq!(run.code, 2, "{args:?}: {}{}", run.stdout, run.stderr);
        let value = envelope(&run);
        assert_eq!(value["ok"], false, "{args:?}: {}", run.stdout);
        let message = value["data"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("holds no source file of package `app`"),
            "{args:?}: {message}"
        );
    }
    let plain = shibac(dir.path(), &["check", "src/nope.shiba"]);
    assert_eq!(plain.code, 2, "{}{}", plain.stdout, plain.stderr);
    // A prefix and a file that exist still check.
    let run = shibac(dir.path(), &["check", "--only", "src", "--json"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(envelope(&run)["ok"], true);
    let run = shibac(dir.path(), &["check", "src/main.shiba", "--json"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(envelope(&run)["ok"], true);
}

/// `--json` on a command line clap rejects names the subcommand the user
/// wrote, not the value of a global option before it.
#[test]
fn a_rejected_command_line_names_the_subcommand() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (args, want, bad) in [
        (
            &["--json", "--error-limit", "3", "build", "--nope"][..],
            "build",
            "--nope",
        ),
        (
            &["--json", "--diag", "json", "build", "--frobnicate"][..],
            "build",
            "--frobnicate",
        ),
        (
            &["--json", "--target-dir", "/tmp/x", "build", "--frobnicate"][..],
            "build",
            "--frobnicate",
        ),
        (&["--json", "bogus"][..], "", "bogus"),
    ] {
        let run = shibac(dir.path(), args);
        assert_eq!(run.code, 2, "{args:?}: {}{}", run.stdout, run.stderr);
        let value = envelope(&run);
        assert_eq!(value["ok"], false, "{args:?}: {}", run.stdout);
        assert_eq!(value["command"], want, "{args:?}: {}", run.stdout);
        let message = value["data"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(bad), "{args:?}: {message}");
    }
}

/// A `check` of a package with no test code skips the `cfg(test)` pass; one
/// with a test or a `*_tests.shiba` file still checks it.
#[test]
fn check_skips_the_test_pass_when_the_package_has_no_test_code() {
    let dir = package("fn main() {}\n");
    let teardowns = |root: &Path| -> usize {
        let output = crate::shibac_cmd()
            .current_dir(root)
            .args(["check", "--no-daemon"])
            .env("SHIBA_TIMINGS", "1")
            .env("SHIBA_INCREMENTAL", "0")
            .output()
            .expect("run shibac");
        String::from_utf8_lossy(&output.stderr)
            .lines()
            .filter(|line| *line == "teardown: skipped")
            .count()
    };
    assert_eq!(teardowns(dir.path()), 0);
    let run = shibac(dir.path(), &["check", "--json"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(envelope(&run)["data"]["tests_checked"], false);

    write(
        dir.path(),
        "src/main.shiba",
        "fn main() {}\n\n#[test]\nfn t() {\n    assert(1 == 1)\n}\n",
    );
    assert_eq!(teardowns(dir.path()), 1);
    let run = shibac(dir.path(), &["check", "--json"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(envelope(&run)["data"]["tests_checked"], true);

    // A `*_tests.shiba` file is test code too, and its error is reported.
    let dir = package("fn main() {}\n");
    write(
        dir.path(),
        "src/main_tests.shiba",
        "#[test]\nfn t() {\n    let x: i32 = \"no\"\n}\n",
    );
    assert_eq!(teardowns(dir.path()), 1);
    let run = shibac(dir.path(), &["check", "--json"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("main_tests.shiba"), "{}", run.stdout);
}

#[test]
fn fix_leaves_dependencies_alone() {
    let broken = "pub fn one() -> i32 {\n    true\n}\n";
    let dir = with_dep(broken);
    let run = shibac(dir.path(), &["fix"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    let after = fs::read_to_string(dir.path().join("left/src/lib.shiba")).expect("read");
    assert_eq!(after, broken);
}

#[test]
fn the_lockfile_is_written_and_locked_holds_it() {
    let dir = with_dep("pub fn one() -> i32 {\n    1\n}\n");
    let locked = shibac(dir.path(), &["check", "--locked"]);
    assert_eq!(locked.code, 1, "{}{}", locked.stdout, locked.stderr);
    assert!(locked.stdout.contains("E1013"), "{}", locked.stdout);
    assert!(!dir.path().join("shiba.lock").exists());

    let built = shibac(dir.path(), &["check"]);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let lock = fs::read_to_string(dir.path().join("shiba.lock")).expect("lockfile");
    assert!(lock.contains("name = \"left\""), "{lock}");
    let again = shibac(dir.path(), &["check", "--locked"]);
    assert_eq!(again.code, 0, "{}{}", again.stdout, again.stderr);

    let edited = "pub fn one() -> i32 {\n    2\n}\n";
    write(dir.path(), "left/src/lib.shiba", edited);
    let stale = shibac(dir.path(), &["check", "--locked"]);
    assert_eq!(stale.code, 1, "{}{}", stale.stdout, stale.stderr);
    let refreshed = shibac(dir.path(), &["check"]);
    assert_eq!(refreshed.code, 0);
    let new = fs::read_to_string(dir.path().join("shiba.lock")).expect("lock");
    assert_ne!(new, lock);
}

/// A local package's native file outside its root is in its lock checksum.
#[test]
fn locked_fails_when_a_native_file_outside_a_local_package_changes() {
    let dir = with_dep("pub fn one() -> i32 {\n    1\n}\n");
    write(
        dir.path(),
        "left/shiba.toml",
        "[package]\nname = \"left\"\nversion = \"0.1.0\"\n\n[dependencies.c]\nz = { header = \"z.h\", sources = [\"../shared.c\"] }\n",
    );
    write(dir.path(), "left/z.h", "int z(void);\n");
    write(dir.path(), "shared.c", "int z(void) { return 1; }\n");
    let built = shibac(dir.path(), &["check"]);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let held = shibac(dir.path(), &["check", "--locked"]);
    assert_eq!(held.code, 0, "{}{}", held.stdout, held.stderr);
    write(dir.path(), "shared.c", "int z(void) { return 2; }\n");
    let stale = shibac(dir.path(), &["check", "--locked"]);
    assert_eq!(stale.code, 1, "{}{}", stale.stdout, stale.stderr);
    assert!(stale.stdout.contains("E1013"), "{}", stale.stdout);
}

#[test]
fn manifest_errors_name_the_file_and_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "shiba.toml",
        "[package]\nname = \"App\"\nversion = \"0.1.0\"\n",
    );
    let run = shibac(dir.path(), &["check", "--json"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    let value = envelope(&run);
    let span = &value["diagnostics"][0]["spans"][0];
    let file = span["file"].as_str().unwrap_or_default();
    assert!(file.ends_with("shiba.toml"), "{span}");
    assert_eq!(span["line"], 2);
}

#[test]
fn a_dependency_key_must_match_and_std_is_reserved() {
    let dir = with_dep("pub fn one() -> i32 {\n    1\n}\n");
    let manifest = fs::read_to_string(dir.path().join("shiba.toml")).expect("manifest");
    write(
        dir.path(),
        "shiba.toml",
        &manifest.replace("left =", "other ="),
    );
    let run = shibac(dir.path(), &["check", "--json"]);
    assert_eq!(envelope(&run)["diagnostics"][0]["code"], "E1011");
    write(
        dir.path(),
        "shiba.toml",
        &manifest.replace("left =", "std ="),
    );
    let run = shibac(dir.path(), &["check", "--json"]);
    assert_eq!(envelope(&run)["diagnostics"][0]["code"], "E1012");
}

#[test]
fn a_compiler_panic_says_it_is_a_bug() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = shibac_env(dir.path(), &["version"], &[("SHIBA_ICE_TEST", "1")]);
    assert_eq!(run.code, 101, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stderr
            .starts_with("error: internal compiler error: a deliberate panic"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("shibac 0."), "{}", run.stderr);
    assert!(
        run.stderr
            .contains("please report this with the input that caused it"),
        "{}",
        run.stderr
    );
}

#[test]
fn a_panic_computing_the_version_is_reported_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = shibac_env(dir.path(), &["version"], &[("SHIBA_ICE_TEST", "version")]);
    assert_eq!(run.code, 101, "{}{}", run.stdout, run.stderr);
    assert_eq!(
        run.stderr.matches("internal compiler error").count(),
        1,
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("shibac 0."), "{}", run.stderr);
}

#[test]
fn a_compiler_panic_with_json_is_one_ice_object() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = shibac_env(
        dir.path(),
        &["version", "--json"],
        &[("SHIBA_ICE_TEST", "1")],
    );
    assert_eq!(run.code, 101, "{}{}", run.stdout, run.stderr);
    let json: serde_json::Value = serde_json::from_str(run.stdout.trim()).expect("one JSON object");
    assert!(
        json["ice"]["message"]
            .as_str()
            .is_some_and(|text| text.contains("a deliberate panic")),
        "{json}"
    );
    assert!(json["ice"]["version"]
        .as_str()
        .is_some_and(|text| text.starts_with("shibac 0.")));
}

#[test]
fn fix_keeps_an_import_while_an_unrelated_error_remains() {
    // The import removes `W0006`, not the type error, so the error count does
    // not drop: the fix is still the one `shibac fix` exists to apply.
    let source =
        "fn main() {\n    let r = Rc::new(1)\n    let x: i64 = true\n    println(\"{}\", *r)\n}\n";
    let dir = package(source);
    let run = shibac(dir.path(), &["fix", "--json"]);
    let value = envelope(&run);
    assert_eq!(
        value["data"]["reverted"], false,
        "{}{}",
        run.stdout, run.stderr
    );
    let after = fs::read_to_string(dir.path().join("src/main.shiba")).expect("read");
    assert!(after.starts_with("use std::rc::Rc\n"), "{after}");
}

#[test]
fn fix_reverts_when_errors_do_not_drop() {
    // The inserted `b: todo()` is itself a type error: 1 error before, 1 after.
    let source = "struct P {\n    a: i32\n    b: String\n}\n\nfn todo() -> i32 {\n    0\n}\n\nfn main() {\n    let p = P { a: 1 }\n}\n";
    let dir = package(source);
    let run = shibac(dir.path(), &["fix", "--json"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert_eq!(envelope(&run)["data"]["reverted"], true);
    let after = fs::read_to_string(dir.path().join("src/main.shiba")).expect("read");
    assert_eq!(after, source);
}

#[test]
fn a_link_failure_has_a_span() {
    let dir = package("fn main() {}\n");
    let run = shibac_env(dir.path(), &["build", "--json"], &[("SHIBA_CC", "false")]);
    let value = envelope(&run);
    let diag = &value["diagnostics"][0];
    assert_eq!(diag["code"], "E1010", "{}", run.stdout);
    assert_eq!(diag["spans"][0]["line"], 1, "{}", run.stdout);
}

#[test]
fn test_errors_point_at_the_users_file() {
    let dir = package(concat!(
        "fn main() {}\n\n",
        "#[test]\nfn bad() {\n    let x: bool = 1\n}\n"
    ));
    let run = shibac(dir.path(), &["test", "--json"]);
    let value = envelope(&run);
    let span = &value["diagnostics"][0]["spans"][0];
    let file = span["file"].as_str().unwrap_or("");
    assert!(
        Path::new(file).ends_with("src/main.shiba"),
        "{}",
        run.stdout
    );
    assert_eq!(span["line"], 5, "{}", run.stdout);
}

/// An empty `main.shiba` is "no `main`", not a linker error.
#[test]
fn a_package_without_main_says_so() {
    let dir = package("");
    for args in [&["build"][..], &["run"][..]] {
        let run = shibac(dir.path(), args);
        assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
        let text = format!("{}{}", run.stdout, run.stderr);
        assert!(
            text.contains("E1020") && text.contains("no `main`"),
            "{text}"
        );
        assert!(
            !text.contains("E1010") && !text.contains("link failed"),
            "{text}"
        );
    }
    let json = shibac(dir.path(), &["build", "--json"]);
    let diag = &envelope(&json)["diagnostics"][0];
    assert_eq!(diag["code"], "E1020", "{}", json.stdout);
    let file = diag["spans"][0]["file"].as_str().unwrap_or_default();
    assert!(
        Path::new(file).ends_with("src/main.shiba"),
        "{}",
        json.stdout
    );
    // A nested `main` is not the entry point; a real one builds.
    let nested = package("mod m {\n    pub fn main() {}\n}\n");
    assert_eq!(shibac(nested.path(), &["build"]).code, 1);
    let ok = package("fn main() {}\n");
    assert_eq!(shibac(ok.path(), &["build"]).code, 0);
}

/// Invalid UTF-8 is a diagnostic with the file and byte offset, in
/// human and `--json` form.
#[test]
fn invalid_utf8_source_is_a_diagnostic() {
    let dir = package("");
    fs::write(
        dir.path().join("src/main.shiba"),
        b"fn main() {\n    let s = \"\xff\"\n}\n",
    )
    .expect("write");
    let human = shibac(dir.path(), &["check"]);
    assert_eq!(human.code, 1, "{}{}", human.stdout, human.stderr);
    let text = format!("{}{}", human.stdout, human.stderr);
    assert!(
        text.contains("E0009") && text.contains("main.shiba"),
        "{text}"
    );
    assert!(text.contains("offset 25"), "{text}");
    let json = shibac(dir.path(), &["check", "--json"]);
    assert_eq!(json.code, 1, "{}{}", json.stdout, json.stderr);
    let value = envelope(&json);
    assert_eq!(value["ok"], false, "{}", json.stdout);
    let diag = &value["diagnostics"][0];
    assert_eq!(diag["code"], "E0009", "{}", json.stdout);
    let file = diag["spans"][0]["file"].as_str().unwrap_or_default();
    assert!(
        Path::new(file).ends_with("src/main.shiba"),
        "{}",
        json.stdout
    );
    assert_eq!(diag["spans"][0]["line"], 2, "{}", json.stdout);
    assert_eq!(diag["spans"][0]["start"], 25, "{}", json.stdout);
}

/// `fix` leaves every file in scope canonical, one it rewrote nothing in too.
#[test]
fn fix_formats_a_file_it_does_not_rewrite() {
    let dir = package("fn main() {\n    println(\"{}\", pkg::a::id(1))\n}\n");
    let loose = "pub fn id(x: i32) -> i32 {\n  x\n}\n";
    write(dir.path(), "src/a.shiba", loose);
    assert_eq!(shibac(dir.path(), &["fmt", "--check"]).code, 1);
    let run = shibac(dir.path(), &["fix", "--json"]);
    let value = envelope(&run);
    assert_eq!(value["data"]["fixes"], 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(value["data"]["files"], serde_json::json!([]));
    let only = value["data"]["formatted_only"].as_array().expect("list");
    assert!(
        only.len() == 1 && only[0].as_str().is_some_and(|p| p.ends_with("a.shiba")),
        "{}",
        run.stdout
    );
    let after = fs::read_to_string(dir.path().join("src/a.shiba")).expect("read");
    assert_ne!(after, loose);
    assert_eq!(shibac(dir.path(), &["fmt", "--check"]).code, 0);
    // A path argument keeps the scope to that file.
    write(dir.path(), "src/a.shiba", loose);
    shibac(dir.path(), &["fix", "src/main.shiba"]);
    assert_eq!(
        fs::read_to_string(dir.path().join("src/a.shiba")).expect("read"),
        loose
    );
}

/// Every command that reads sources reports a non-UTF-8 one as `check` does.
#[test]
fn invalid_utf8_source_is_e0009_in_every_reader() {
    let dir = package("");
    fs::write(dir.path().join("src/main.shiba"), b"fn main() {} // \xff\n").expect("write");
    for command in ["fmt", "api", "map", "doc", "test", "bench", "fix"] {
        let run = shibac(dir.path(), &[command]);
        let text = format!("{}{}", run.stdout, run.stderr);
        assert_eq!(run.code, 1, "{command}: {text}");
        assert!(text.contains("E0009"), "{command}: {text}");
        assert!(!text.contains("not formatted"), "{command}: {text}");
        let json = shibac(dir.path(), &[command, "--json"]);
        let diag = &envelope(&json)["diagnostics"][0];
        assert_eq!(diag["code"], "E0009", "{command}: {}", json.stdout);
        assert_eq!(diag["byte_offset"], 16, "{command}: {}", json.stdout);
    }
}

/// `check` visits the `drop` of a type with an elided lifetime twice in a library.
#[test]
fn check_takes_a_drop_with_an_elided_lifetime() {
    let dir = package("");
    fs::remove_file(dir.path().join("src/main.shiba")).expect("remove");
    let source = "struct Place<'a> {\n    n: &'a i64\n}\n\nimpl Drop for Place<'_> {\n    fn drop(&mut self) {\n        println(\"{}\", self.n)\n    }\n}\n\npub fn hold(n: &i64) {\n    let _place = Place { n }\n}\n\npub fn all<T, const N: usize>(items: Vec<T>) -> Option<[T; N]> {\n    items.try_into().ok()\n}\n";
    write(dir.path(), "src/lib.shiba", source);
    let run = shibac(dir.path(), &["check"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
}
