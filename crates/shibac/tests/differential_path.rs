//! `scripts/differential.sh` resolves a relative `SHIBAC`.
//!
//! `scripts/ci.sh affected` passes `SHIBAC=target/debug/shibac`, but the script
//! runs the compiler after `cd` into a package, so the relative path named a
//! file that was not there and every run fixture reported a false failure.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

fn executable(dir: &Path, name: &str, text: &str) {
    write(dir, name, text);
    let path = dir.join(name);
    let mut mode = fs::metadata(&path).expect("stat").permissions();
    mode.set_mode(0o755);
    fs::set_permissions(&path, mode).expect("chmod");
}

/// A tree with the script, a stand-in compiler under `target/debug/`, and one
/// Rust program; returns its directory.
fn tree(tmp: &Path) -> PathBuf {
    let dir = tmp.join("repo");
    fs::create_dir_all(dir.join("scripts")).expect("scripts");
    fs::copy(
        root().join("scripts/differential.sh"),
        dir.join("scripts/differential.sh"),
    )
    .expect("copy");
    // The stand-in compiler prints what the oracle prints.
    executable(&dir, "target/debug/shibac", "#!/bin/sh\nprintf 'hi\\n'\n");
    write(
        &dir,
        "tests/rust_habits/x.rs",
        "fn main() {\n    println!(\"hi\");\n}\n",
    );
    dir
}

fn run(dir: &Path, shibac: &str) -> (i32, String) {
    let work = dir.join("work");
    let out = Command::new("sh")
        .arg("scripts/differential.sh")
        .arg(dir.join("tests/rust_habits/x.rs"))
        .current_dir(dir)
        .env("SHIBAC", shibac)
        .env("DIFF_WORK", &work)
        .env("JOBS", "1")
        .output()
        .expect("run differential.sh");
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().expect("exited"), text)
}

#[test]
fn a_relative_shibac_still_finds_the_compiler() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = tree(tmp.path());
    let (code, text) = run(&dir, "target/debug/shibac");
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("0 differ"), "{text}");
}

#[test]
fn an_absolute_shibac_still_works() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = tree(tmp.path());
    let absolute = dir.join("target/debug/shibac").display().to_string();
    let (code, text) = run(&dir, &absolute);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("0 differ"), "{text}");
}

#[test]
fn a_compiler_that_is_not_there_still_fails() {
    // The fix resolves the path; it does not invent a compiler.
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = tree(tmp.path());
    let (code, text) = run(&dir, "target/debug/nothing-here");
    assert_ne!(code, 0, "{text}");
}
