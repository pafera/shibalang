//! `scripts/treekey.sh` keys `ci.sh affected`'s pass cache by the exact tree.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn repo(tmp: &Path) -> PathBuf {
    let dir = tmp.join("repo");
    fs::create_dir_all(dir.join("scripts")).expect("scripts");
    git(&dir, &["init", "--quiet", "-b", "main"]);
    fs::copy(
        root().join("scripts/treekey.sh"),
        dir.join("scripts/treekey.sh"),
    )
    .expect("copy");
    fs::write(dir.join("a.txt"), "a\n").expect("a");
    fs::write(dir.join(".gitignore"), "ign/\n").expect("ignore");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);
    dir
}

fn key(dir: &Path) -> Output {
    Command::new("sh")
        .arg("scripts/treekey.sh")
        .current_dir(dir)
        .output()
        .expect("sh")
}

fn key_text(dir: &Path) -> String {
    let out = key(dir);
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn an_unchanged_tree_has_a_stable_key() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = repo(tmp.path());
    let first = key_text(&dir);
    assert_eq!(first.len(), 40, "{first}");
    assert_eq!(first, key_text(&dir));
}

#[test]
fn an_edit_or_new_untracked_file_changes_the_key_but_ignored_does_not() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = repo(tmp.path());
    let clean = key_text(&dir);
    fs::create_dir_all(dir.join("ign")).expect("ign");
    fs::write(dir.join("ign/x"), "x").expect("x");
    assert_eq!(clean, key_text(&dir));
    fs::write(dir.join("new.txt"), "n\n").expect("new");
    let with_new = key_text(&dir);
    assert_ne!(clean, with_new);
    fs::write(dir.join("a.txt"), "b\n").expect("edit");
    assert_ne!(with_new, key_text(&dir));
}

#[test]
fn the_real_index_is_untouched() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = repo(tmp.path());
    fs::write(dir.join("new.txt"), "n\n").expect("new");
    let before = fs::read(dir.join(".git/index")).expect("index");
    key_text(&dir);
    assert_eq!(before, fs::read(dir.join(".git/index")).expect("index"));
    assert!(git(&dir, &["status", "--short"]).contains("?? new.txt"));
}

#[test]
fn outside_a_repo_there_is_no_key() {
    let tmp = tempfile::tempdir().expect("tmp");
    let out = key(tmp.path());
    assert!(!out.status.success());
    assert!(out.stdout.is_empty(), "{out:?}");
}

#[test]
fn a_same_size_edit_in_the_index_second_changes_the_key() {
    // A copied index with a fresh mtime made git trust stale stat data.
    // At once: each mostly sleeps.
    std::thread::scope(|scope| {
        for _ in 0..10 {
            scope.spawn(|| {
                let tmp = tempfile::tempdir().expect("tmp");
                let dir = repo(tmp.path());
                fs::write(dir.join("a.txt"), "a\n").expect("a");
                git(&dir, &["add", "-A"]);
                git(&dir, &["commit", "--quiet", "--allow-empty", "-m", "b"]);
                let head = git(&dir, &["rev-parse", "HEAD^{tree}"]).trim().to_string();
                fs::write(dir.join("a.txt"), "b\n").expect("edit");
                std::thread::sleep(std::time::Duration::from_millis(1100));
                assert_ne!(head, key_text(&dir));
            });
        }
    });
}
