//! `scripts/ci.sh affected` runs rustc on the Rust programs a diff adds or
//! edits: a `tests/rust_habits/*.shiba` must be valid Rust, and only rustc can
//! tell.
//!
//! `affected` itself runs fmt, clippy and nextest, so the tests here use its
//! `--print-differential` mode, which prints exactly the files it would hand to
//! `scripts/differential.sh`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.email=t@example.com", "-c", "user.name=T"])
        .args(["-C", &dir.display().to_string()])
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

/// A repo on `main` holding `ci.sh` and `affected.py`; returns its directory.
fn repo(tmp: &Path) -> PathBuf {
    let dir = tmp.join("repo");
    fs::create_dir_all(dir.join("scripts")).expect("scripts");
    git(&dir, &["init", "--quiet", "-b", "main"]);
    fs::copy(root().join("scripts/ci.sh"), dir.join("scripts/ci.sh")).expect("copy ci.sh");
    // Ci.sh sources it.
    fs::copy(
        root().join("scripts/sccache.sh"),
        dir.join("scripts/sccache.sh"),
    )
    .expect("copy sccache.sh");
    fs::copy(
        root().join("scripts/affected.py"),
        dir.join("scripts/affected.py"),
    )
    .expect("copy py");
    write(&dir, "src.txt", "a\n");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);
    dir
}

/// The files `affected` would hand to `scripts/differential.sh` on `branch`.
fn selected(dir: &Path) -> String {
    let out = Command::new("sh")
        .args(["scripts/ci.sh", "affected", "main", "--print-differential"])
        .current_dir(dir)
        .output()
        .expect("run ci.sh");
    assert!(
        out.status.success(),
        "ci.sh affected --print-differential: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn branch(dir: &Path, files: &[(&str, &str)]) {
    git(dir, &["checkout", "--quiet", "-b", "work"]);
    for (name, text) in files {
        write(dir, name, text);
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "--quiet", "-m", "work"]);
}

#[test]
fn a_new_rust_habit_program_is_selected() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let dir = repo(tmp.path());
    branch(
        &dir,
        &[("tests/rust_habits/x.shiba", "fn main() { let x = ; }\n")],
    );
    assert_eq!(selected(&dir), "tests/rust_habits/x.shiba");
}

#[test]
fn a_new_differential_program_is_selected() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let dir = repo(tmp.path());
    branch(&dir, &[("tests/differential/y.rs", "fn main() {}\n")]);
    assert_eq!(selected(&dir), "tests/differential/y.rs");
}

#[test]
fn a_rust_program_the_diff_deletes_is_not_selected() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let dir = repo(tmp.path());
    write(&dir, "tests/rust_habits/gone.shiba", "fn main() {}\n");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "--quiet", "-m", "base program"]);
    git(&dir, &["checkout", "--quiet", "-b", "work"]);
    fs::remove_file(dir.join("tests/rust_habits/gone.shiba")).expect("rm");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "--quiet", "-m", "gone"]);
    assert_eq!(selected(&dir), "");
}

#[test]
fn a_change_to_something_else_selects_no_rust_program() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let dir = repo(tmp.path());
    branch(&dir, &[("src.txt", "b\n")]);
    assert_eq!(selected(&dir), "");
}

#[test]
fn a_new_support_file_beside_the_programs_is_not_selected() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let dir = repo(tmp.path());
    branch(
        &dir,
        &[
            ("tests/rust_habits/x.shiba", "fn main() {}\n"),
            ("tests/rust_habits/notes.txt", "not a program\n"),
            ("tests/differential/external.txt", "elsewhere.rs\n"),
        ],
    );
    assert_eq!(selected(&dir), "tests/rust_habits/x.shiba");
}
