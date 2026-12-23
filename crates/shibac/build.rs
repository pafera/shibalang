//! Records the commit `--version` prints, so a stale binary is recognizable.

use std::path::{Path, PathBuf};
use std::{env, process::Command};

fn main() {
    // Read at run time: `env!` is baked in when this script compiles, and a
    // `target/` shared between worktrees runs one compiled script for both.
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default()).join("../..");
    let head = git(&root, &["rev-parse", "--short", "HEAD"]);
    let date = git(&root, &["log", "-1", "--format=%cs"]);
    let suffix = match (&head, &date) {
        (Some(head), Some(date)) => format!(" ({head} {date})"),
        _ => String::new(),
    };
    println!("cargo:rustc-env=SHIBAC_VERSION_SUFFIX={suffix}");
    println!(
        "cargo:rustc-env=SHIBAC_COMMIT={}",
        head.as_deref().unwrap_or("unknown")
    );
    println!(
        "cargo:rustc-env=SHIBAC_COMMIT_DATE={}",
        date.as_deref().unwrap_or("unknown")
    );
    println!("cargo:rerun-if-changed=build.rs");
    watch_head(&root);
}

/// The trimmed stdout of one `git` call, or `None` when git or `.git` is absent.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Rebuild when the commit changes: the ref `HEAD` points at, this tree's
/// `HEAD` file, and every local branch in the common git dir.
///
/// `HEAD` is usually a *symref* (`ref: refs/heads/main`), and git rewrites the
/// branch's own file when a commit lands — never `HEAD` itself. Watching only
/// `HEAD` therefore misses every commit on a branch, and the
/// binary prints an old hash. `refs/heads` alone is not enough either: cargo compares a
/// *directory*'s mtime, which does not change when an existing ref file inside
/// it is replaced by rename.
///
/// Branch refs of a linked worktree live in the common dir, not its private
/// one, and a `target/` shared between trees keeps the last tree's watch list:
/// a merge in the main checkout must still rerun this after a worktree build. A path that does not
/// exist is never watched — cargo would rerun on every build.
fn watch_head(root: &Path) {
    let Some(dirs) = git(
        root,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
        ],
    ) else {
        return;
    };
    let mut lines = dirs.lines().map(PathBuf::from);
    let (Some(git_dir), Some(common)) = (lines.next(), lines.next()) else {
        return;
    };
    let mut watched = vec![
        git_dir.join("HEAD"),
        common.join("refs/heads"),
        common.join("packed-refs"),
    ];
    // The file `HEAD` names, which is the one a commit rewrites.
    if let Some(symref) = git(root, &["symbolic-ref", "-q", "HEAD"]) {
        watched.push(git_dir.join(&symref));
        watched.push(common.join(&symref));
    }
    for path in watched {
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}
