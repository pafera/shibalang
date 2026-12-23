//! `ci.sh affected` skips a tree it already passed, end to end with a fake `cargo`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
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
    assert!(out.status.success(), "git {args:?}");
}

struct Env {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    bin: PathBuf,
}

/// Repo on `main` with the scripts, a stub `affected.py`, and a fake `cargo`
/// that appends a line to `../cargo.log`, then runs `../cargo-hook` if present.
fn env() -> Env {
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = tmp.path().join("repo");
    fs::create_dir_all(dir.join("scripts")).expect("scripts");
    git(&dir, &["init", "--quiet", "-b", "main"]);
    for name in ["ci.sh", "markers.sh", "sccache.sh", "treekey.sh"] {
        fs::copy(
            root().join("scripts").join(name),
            dir.join("scripts").join(name),
        )
        .expect("copy");
    }
    fs::write(dir.join("scripts/affected.py"), "print('NONE')\n").expect("py");
    fs::write(dir.join("a.txt"), "a\n").expect("a");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);
    let bin = tmp.path().join("bin");
    fs::create_dir_all(&bin).expect("bin");
    let cargo = bin.join("cargo");
    fs::write(
        &cargo,
        "#!/bin/sh\necho \"$*\" >>\"$FAKE_LOG\"\n[ -f \"$FAKE_HOOK\" ] && . \"$FAKE_HOOK\"\nexit 0\n",
    )
    .expect("cargo");
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).expect("chmod");
    Env {
        _tmp: tmp,
        dir,
        bin,
    }
}

impl Env {
    fn log(&self) -> PathBuf {
        self.bin.join("cargo.log")
    }
    fn hook(&self) -> PathBuf {
        self.bin.join("hook")
    }
    fn calls(&self) -> usize {
        fs::read_to_string(self.log()).map_or(0, |t| t.lines().count())
    }
    fn stamps(&self) -> usize {
        fs::read_dir(self.dir.join(".git/affected-pass")).map_or(0, Iterator::count)
    }
    fn run(&self, rerun: bool) -> (i32, String) {
        let mut cmd = Command::new("sh");
        cmd.args(["scripts/ci.sh", "affected"])
            .current_dir(&self.dir)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.bin.display(),
                    std::env::var("PATH").expect("PATH")
                ),
            )
            .env("FAKE_LOG", self.log())
            .env("FAKE_HOOK", self.hook());
        if rerun {
            cmd.env("SHIBA_AFFECTED_RERUN", "1");
        }
        let out = cmd.output().expect("sh");
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        (out.status.code().expect("exit"), text)
    }
}

#[test]
fn a_second_run_on_an_unchanged_tree_runs_nothing() {
    let e = env();
    let (code, text) = e.run(false);
    assert_eq!(code, 0, "{text}");
    let first = e.calls();
    assert!(first > 0 && e.stamps() == 1, "{text}");
    let (code, text) = e.run(false);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("already green on this exact tree vs main"),
        "{text}"
    );
    assert_eq!(e.calls(), first);
}

#[test]
fn an_edit_or_a_new_file_reruns() {
    let e = env();
    e.run(false);
    let n = e.calls();
    fs::write(e.dir.join("a.txt"), "b\n").expect("edit");
    let (code, text) = e.run(false);
    assert_eq!(code, 0, "{text}");
    assert!(e.calls() > n && e.stamps() == 2, "{text}");
    let n = e.calls();
    fs::write(e.dir.join("new.txt"), "n\n").expect("new");
    e.run(false);
    assert!(e.calls() > n && e.stamps() == 3);
}

#[test]
fn rerun_env_forces_a_run() {
    let e = env();
    e.run(false);
    let n = e.calls();
    let (code, text) = e.run(true);
    assert_eq!(code, 0, "{text}");
    assert!(e.calls() > n, "{text}");
    assert!(!text.contains("already green"), "{text}");
}

#[test]
fn a_failing_step_leaves_no_stamp() {
    let e = env();
    fs::write(e.hook(), "exit 1\n").expect("hook");
    let (code, text) = e.run(false);
    assert_ne!(code, 0, "{text}");
    assert_eq!(e.stamps(), 0);
}

#[test]
fn a_tree_edited_mid_run_leaves_no_stamp() {
    let e = env();
    fs::write(
        e.hook(),
        format!("echo edited >>{}/a.txt\n", e.dir.display()),
    )
    .expect("hook");
    let (code, text) = e.run(false);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("the tree changed during affected; pass not recorded"),
        "{text}"
    );
    assert_eq!(e.stamps(), 0);
}
