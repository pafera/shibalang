//! `scripts/markers.sh`: a bless may add a marker line, but may not lose or
//! move one silently.
//!
//! Line numbers shift on every bless, so the check compares each marker's `(code, named line's
//! text)` pair, not its position.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

/// A repo on branch `work` whose `tests/ui/a.shiba` is `before`; returns it.
fn repo(tmp: &Path, before: &str) -> PathBuf {
    let dir = tmp.join("repo");
    fs::create_dir_all(&dir).expect("mkdir");
    git(&dir, &["init", "--quiet", "-b", "main"]);
    fs::create_dir_all(dir.join("scripts")).expect("scripts");
    fs::copy(
        root().join("scripts/markers.sh"),
        dir.join("scripts/markers.sh"),
    )
    .expect("copy");
    write(&dir, "tests/ui/a.shiba", before);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);
    git(&dir, &["checkout", "--quiet", "-b", "work"]);
    dir
}

/// `markers.sh main` in `dir`: its exit code and combined output.
fn run(dir: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new("sh")
        .arg("scripts/markers.sh")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run markers.sh");
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().expect("exited"), text)
}

/// Write the fixture, commit, and run `markers.sh main`.
fn after(dir: &Path, text: &str, args: &[&str]) -> (i32, String) {
    write(dir, "tests/ui/a.shiba", text);
    git(dir, &["add", "."]);
    git(dir, &["commit", "--quiet", "-m", "bless"]);
    run(dir, args)
}

const ONE: &str = "fn a() {\n    let x = 1 //~ E0805\n}\n";

#[test]
fn a_gained_marker_passes() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = repo(tmp.path(), ONE);
    let two = "fn a() {\n    let x = 1 //~ E0805\n    let y = 2 //~ E0805\n}\n";
    let (code, text) = after(&dir, two, &["main"]);
    assert_eq!(code, 0, "{text}");
}

#[test]
fn a_renumbered_marker_passes() {
    // The marker moves with its diagnostic; the line it names is the same.
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = repo(tmp.path(), ONE);
    let moved = "// a new first line\nfn a() {\n    let x = 1 //~ E0805 3:5\n}\n";
    let (code, text) = after(&dir, moved, &["main"]);
    assert_eq!(code, 0, "{text}");
}

#[test]
fn a_lost_marker_fails_naming_it() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = repo(tmp.path(), ONE);
    let (code, text) = after(&dir, "fn a() {\n    let x = 1\n}\n", &["main"]);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("tests/ui/a.shiba"), "{text}");
    assert!(text.contains("E0805"), "{text}");
    assert!(
        text.contains("let x = 1"),
        "the named line is not named: {text}"
    );
}

#[test]
fn a_lost_marker_that_is_allowed_passes() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = repo(tmp.path(), ONE);
    write(
        &dir,
        "tests/ui/markers-allowed.txt",
        "# one line per loss, `<file stem> <code> <text>`\na E0805 let x = 1\n",
    );
    let (code, text) = after(&dir, "fn a() {\n    let x = 1\n}\n", &["main"]);
    assert_eq!(code, 0, "{text}");
}

#[test]
fn a_moved_marker_fails() {
    // Same code, but now it names another line's text: the marker moved.
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = repo(tmp.path(), ONE);
    let (code, text) = after(
        &dir,
        "fn a() {\n    let x = 1 //~ E0805\n    let y = 2 //~ E0805 5:5\n}\n",
        &["main"],
    );
    assert_eq!(code, 0, "{text}");
    // With the first marker gone, the second names a line the base did not.
    let (code, text) = after(
        &dir,
        "fn a() {\n    let x = 1\n    let y = 2 //~ E0805\n}\n",
        &["main"],
    );
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("let x = 1"), "{text}");
}

#[test]
fn a_marker_lost_inside_the_branch_fails() {
    // The fixture did not exist at `main`, so the base-vs-tree check
    // has nothing to compare; the loss is only visible commit by commit.
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = repo(tmp.path(), ONE);
    write(
        &dir,
        "tests/ui/b.shiba",
        "fn b() {\n    let x = 1 //~ E0805\n    let y = 2 //~ E0805\n}\n",
    );
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "add b"]);
    write(
        &dir,
        "tests/ui/b.shiba",
        "fn b() {\n    let x = 1\n    let y = 2\n}\n",
    );
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "bless"]);
    let (code, text) = run(&dir, &["main"]);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("tests/ui/b.shiba"), "{text}");
    assert!(text.contains("E0805"), "{text}");
    assert!(text.contains("let x = 1"), "{text}");
}

#[test]
fn a_marker_lost_then_restored_passes() {
    // Lost in one commit, put back by a later one: the tree has it.
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = repo(tmp.path(), ONE);
    write(
        &dir,
        "tests/ui/b.shiba",
        "fn b() {\n    let x = 1 //~ E0805\n}\n",
    );
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "add b"]);
    write(&dir, "tests/ui/b.shiba", "fn b() {\n    let x = 1\n}\n");
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "drop it"]);
    write(
        &dir,
        "tests/ui/b.shiba",
        "fn b() {\n    let x = 1 //~ E0805\n}\n",
    );
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "restore"]);
    let (code, text) = run(&dir, &["main"]);
    assert_eq!(code, 0, "{text}");
}
