//! `shibac run` and `shibac test` keep the program's stdout to itself.
//!
//! SPEC §06 makes JSON the default diagnostic format when stdout is not a TTY,
//! which is right for `check`/`build` and wrong for `run`/`test`: their stdout
//! belongs to the program (cargo prints a build's warnings on stderr).

use std::fs;
use std::path::Path;
use std::process::Command;

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn shibac(dir: &Path, args: &[&str]) -> Run {
    let output = Command::new(env!("CARGO_BIN_EXE_shibac"))
        .env("SHIBA_DAEMON", "0")
        .env("SHIBA_DIAG", "json")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run shibac");
    Run {
        code: output.status.code().expect("shibac exited"),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

/// A package whose program truncates a `u8`: a `W0008` on every build.
fn package() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "shiba.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    );
    write(
        dir.path(),
        "src/main.shiba",
        "fn main() {\n    let x: i64 = 300\n    let b = x as u8\n    println(\"{b}\")\n}\n",
    );
    dir
}

#[test]
fn run_keeps_its_stdout_for_the_program() {
    let dir = package();
    let run = shibac(dir.path(), &["run"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.stdout, "44\n", "stdout is the program's alone");
    assert!(
        run.stderr.contains("W0008"),
        "the warning is on stderr: {}",
        run.stderr
    );
}

#[test]
fn a_second_run_also_keeps_its_stdout() {
    // The first run's warning is cached; the second must still not print it.
    let dir = package();
    let first = shibac(dir.path(), &["run"]);
    assert_eq!(first.code, 0, "{}{}", first.stdout, first.stderr);
    let second = shibac(dir.path(), &["run"]);
    assert_eq!(second.code, 0, "{}{}", second.stdout, second.stderr);
    assert_eq!(second.stdout, "44\n");
}

#[test]
fn test_keeps_its_stdout_for_the_harness() {
    // A program `test` really reports on: `assert(nope, ..)` is an unknown
    // name, so the compiler emits `E0409`. On main the JSON goes to stdout,
    // mixed with the harness's own output.
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "shiba.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    );
    write(
        dir.path(),
        "src/main.shiba",
        "fn main() {}\n\n#[test]\nfn ok() {\n    assert(nope, \"x\")\n}\n",
    );
    let run = shibac(dir.path(), &["test"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert!(
        !run.stdout.contains("\"code\":\"E0409\""),
        "no diagnostic object on stdout: {}",
        run.stdout
    );
    assert!(
        run.stderr.contains("E0409"),
        "the error is on stderr: {}",
        run.stderr
    );
}

#[test]
fn check_still_prints_json_on_stdout() {
    // `check`'s stdout is the compiler's, and JSON is its documented form there.
    let dir = package();
    let run = shibac(dir.path(), &["check"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains("W0008"),
        "check keeps its JSON on stdout: {}",
        run.stdout
    );
}
