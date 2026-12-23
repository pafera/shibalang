//! `scripts/checkspeed.sh`: when it waits, skips or fails.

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
    assert!(out.status.success(), "git {args:?}");
}

/// `scripts/checkspeed.sh` and the `winhost.sh` it sources, into a fixture's `dist/`.
fn copy_checkspeed(dir: &Path) {
    for script in ["scripts/checkspeed.sh", "scripts/winhost.sh"] {
        fs::copy(root().join(script), dir.join(script)).expect("copy");
    }
}

/// A repo on `main` with a `target/release`.
fn repo(tmp: &Path) -> PathBuf {
    let dir = tmp.join("repo");
    fs::create_dir_all(dir.join("scripts")).expect("scripts");
    git(&dir, &["init", "--quiet", "-b", "main"]);
    fs::create_dir_all(dir.join("target/release")).expect("target");
    fs::write(dir.join("target/release/shibac"), "bin\n").expect("bin");
    fs::write(dir.join(".gitignore"), "target/\n").expect("ignore");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "--quiet", "-m", "base"]);
    dir
}

/// The default port is beside the main checkout, not the worktree.
/// Run from `<repo>/.wt/<branch>`, where
/// `<worktree>/../shibacode` would be a stray directory.
#[test]
fn checkspeed_looks_for_the_port_beside_the_main_checkout() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = repo(tmp.path());
    copy_checkspeed(&dir);
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "--quiet", "-m", "speed"]);
    // A worktree inside the checkout, not beside it.
    let tree = dir.join(".wt/p");
    fs::create_dir_all(tree.parent().expect("parent")).expect("wt dir");
    git(
        &dir,
        &[
            "worktree",
            "add",
            "--quiet",
            tree.to_str().expect("utf8"),
            "-b",
            "p",
        ],
    );
    let out = Command::new("sh")
        .args(["scripts/checkspeed.sh"])
        .current_dir(&tree)
        .env_remove("GATE_PORT")
        .output()
        .expect("sh");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let want = tmp.path().canonicalize().expect("canon").join("shibacode");
    assert!(
        stderr.contains(&format!("no port at {}", want.display())),
        "{stderr}"
    );
}

/// Over budget, checkspeed waits for the load to fall to the CPU count and says so; within it, load or
/// not, it never waits.
#[test]
fn checkspeed_waits_for_a_loaded_machine_and_reports_the_load() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = repo(tmp.path());
    copy_checkspeed(&dir);
    let port = tmp.path().join("port");
    fs::create_dir_all(port.join("src/base")).expect("port");
    fs::write(port.join("shiba.toml"), "[package]\n").expect("toml");
    fs::write(
        port.join("src/base/dir_grant.shiba"),
        "pub fn within_root() {\n}\n",
    )
    .expect("probe");
    git(&port, &["init", "--quiet", "-b", "main"]);
    git(&port, &["add", "-A"]);
    git(&port, &["commit", "--quiet", "-m", "port"]);
    let shibac = tmp.path().join("shibac");
    fs::write(&shibac, "#!/bin/sh\nexit 0\n").expect("shibac");
    Command::new("chmod")
        .args(["+x", shibac.to_str().expect("utf8")])
        .status()
        .expect("chmod");
    fs::create_dir_all(dir.join("bench")).expect("bench");
    let run = |budget: &str, wait: &str| {
        let text = format!("noop={budget}\nedit={budget}\n");
        fs::write(dir.join("bench/check-budget.txt"), text).expect("budget");
        let out = Command::new("sh")
            .args(["scripts/checkspeed.sh", port.to_str().expect("utf8")])
            .current_dir(&dir)
            .env("SHIBAC", &shibac)
            .env("CHECKSPEED_LOADAVG", "echo { 999.0 1 1 }")
            .env("CHECKSPEED_WAIT", wait)
            .output()
            .expect("sh");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code(), text)
    };
    // No run costs less than -1.
    let (code, text) = run("-1", "1");
    assert_eq!(code, Some(3), "{text}");
    assert!(text.contains("CPUs; waiting"), "{text}");
    assert!(text.contains("CPU-s [load 999.0]"), "{text}");
    let (code, text) = run("99", "600");
    assert_eq!(code, Some(0), "{text}");
    assert!(!text.contains("waiting"), "{text}");
}

/// Without `sysctl` (Linux) the CPU count comes from `nproc` and the load check still runs.
#[test]
fn checkspeed_reads_the_cpu_count_from_nproc_without_sysctl() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = repo(tmp.path());
    copy_checkspeed(&dir);
    let port = tmp.path().join("port");
    fs::create_dir_all(port.join("src/base")).expect("port");
    fs::write(port.join("shiba.toml"), "[package]\n").expect("toml");
    fs::write(
        port.join("src/base/dir_grant.shiba"),
        "pub fn within_root() {\n}\n",
    )
    .expect("probe");
    git(&port, &["init", "--quiet", "-b", "main"]);
    git(&port, &["add", "-A"]);
    git(&port, &["commit", "--quiet", "-m", "port"]);
    fs::create_dir_all(dir.join("bench")).expect("bench");
    fs::write(dir.join("bench/check-budget.txt"), "noop=-1\nedit=-1\n").expect("budget");
    let bin = tmp.path().join("bin");
    fs::create_dir_all(&bin).expect("bin");
    for (name, body) in [
        ("sysctl", "#!/bin/sh\nexit 1\n"),
        ("nproc", "#!/bin/sh\necho 4\n"),
        ("shibac", "#!/bin/sh\nexit 0\n"),
    ] {
        fs::write(bin.join(name), body).expect("stub");
        Command::new("chmod")
            .args(["+x", bin.join(name).to_str().expect("utf8")])
            .status()
            .expect("chmod");
    }
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new("sh")
        .args(["scripts/checkspeed.sh", port.to_str().expect("utf8")])
        .current_dir(&dir)
        .env("PATH", path)
        .env("SHIBAC", bin.join("shibac"))
        .env("CHECKSPEED_LOADAVG", "echo 999.0 1 1")
        .env("CHECKSPEED_WAIT", "1")
        .output()
        .expect("sh");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("load 999.0 > 4 CPUs"), "{text}");
}

/// Over budget with the load above the CPU count after measuring, checkspeed settles and measures once more.
#[test]
fn checkspeed_remeasures_once_when_load_rose_during_the_run() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = repo(tmp.path());
    copy_checkspeed(&dir);
    fs::create_dir_all(dir.join("bench")).expect("bench");
    fs::write(dir.join("bench/check-budget.txt"), "noop=0.50\nedit=0.50\n").expect("budget");
    let port = tmp.path().join("port");
    fs::create_dir_all(port.join("src/base")).expect("port");
    fs::write(port.join("shiba.toml"), "[package]\n").expect("toml");
    fs::write(
        port.join("src/base/dir_grant.shiba"),
        "pub fn within_root() {\n}\n",
    )
    .expect("probe");
    git(&port, &["init", "--quiet", "-b", "main"]);
    git(&port, &["add", "-A"]);
    git(&port, &["commit", "--quiet", "-m", "port"]);
    // The first 7 calls (cold + 3 + 3) burn CPU; later ones are free.
    let shibac = tmp.path().join("shibac");
    let n = tmp.path().join("n");
    fs::write(
        &shibac,
        format!(
            "#!/bin/sh\necho x >>{n}\n[ $(wc -l <{n}) -le 7 ] && awk 'BEGIN {{ for (i = 0; i < 40000000; i++) ; }}'\nexit 0\n",
            n = n.display()
        ),
    )
    .expect("shibac");
    Command::new("chmod")
        .args(["+x", shibac.to_str().expect("utf8")])
        .status()
        .expect("chmod");
    let out = Command::new("sh")
        .args(["scripts/checkspeed.sh", port.to_str().expect("utf8")])
        .current_dir(&dir)
        .env("SHIBAC", &shibac)
        .env("CHECKSPEED_LOADAVG", "echo { 999.0 1 1 }")
        .env("CHECKSPEED_WAIT", "0")
        .output()
        .expect("sh");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("over budget at load 999.0 > "), "{stderr}");
    assert!(stderr.contains("measuring once more"), "{stderr}");
    assert!(out.status.success(), "{stderr}");
    assert_eq!(fs::read_to_string(&n).expect("n").lines().count(), 14);
}

/// A `check` that dies in any timed run fails; its missing number is not a cheap one.
#[test]
fn checkspeed_fails_when_a_timed_check_dies() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = repo(tmp.path());
    copy_checkspeed(&dir);
    fs::create_dir_all(dir.join("bench")).expect("bench");
    fs::write(
        dir.join("bench/check-budget.txt"),
        "noop=99\nedit=99\ndaemon_noop=99\ndaemon_edit=99\n",
    )
    .expect("budget");
    let port = tmp.path().join("port");
    fs::create_dir_all(port.join("src/base")).expect("port");
    fs::write(port.join("shiba.toml"), "[package]\n").expect("toml");
    fs::write(
        port.join("src/base/dir_grant.shiba"),
        "pub fn within_root() {\n}\n",
    )
    .expect("probe");
    git(&port, &["init", "--quiet", "-b", "main"]);
    git(&port, &["add", "-A"]);
    git(&port, &["commit", "--quiet", "-m", "port"]);
    let (shibac, n) = (tmp.path().join("shibac"), tmp.path().join("n"));
    // The stub's `check` fails from run `from` on; `daemon status` names a live pid, this test's.
    let run = |from: u32, daemon: bool, locale: &str| {
        let _ = fs::remove_file(&n);
        fs::write(
            &shibac,
            format!(
                "#!/bin/sh\n[ $1 != daemon ] || {{ echo \"serving (pid {pid})\"; exit 0; }}\n\
                 echo x >>{n}\n[ $(wc -l <{n}) -lt {from} ]\n",
                pid = std::process::id(),
                n = n.display()
            ),
        )
        .expect("shibac");
        Command::new("chmod")
            .args(["+x", shibac.to_str().expect("utf8")])
            .status()
            .expect("chmod");
        let out = Command::new("sh")
            .arg("scripts/checkspeed.sh")
            .args(daemon.then_some("--daemon"))
            .arg(&port)
            .current_dir(&dir)
            .env("SHIBAC", &shibac)
            .env("LC_ALL", locale)
            .env("CHECKSPEED_LOADAVG", "echo { 1.0 1 1 }")
            .output()
            .expect("sh");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.code(), stderr)
    };
    // `de_DE` writes `0,12`: a number still.
    for locale in ["C", "de_DE.UTF-8"] {
        for daemon in [false, true] {
            let (code, stderr) = run(99, daemon, locale);
            assert_eq!(code, Some(0), "{locale}, daemon {daemon}: {stderr}");
        }
    }
    assert_eq!(run(1, false, "C").0, Some(1), "cold");
    // In-process, run 1 is cold; the daemon has two warm-ups. Then three no-change runs and three edits.
    for (daemon, first) in [(false, 2), (true, 3)] {
        for (from, what) in [(0, "no change"), (2, "no change"), (3, "edit"), (5, "edit")] {
            let (code, stderr) = run(first + from, daemon, "C");
            let at = format!("daemon {daemon}, run {}: {stderr}", first + from);
            assert_eq!(code, Some(1), "{at}");
            assert!(
                stderr.contains(&format!("{what}: a `check` failed")),
                "{at}"
            );
        }
    }
}

/// Over budget at a load above `CHECKSPEED_MAX_LOAD` is inconclusive (exit 3), not failed; below it still fails.
#[test]
fn checkspeed_skips_an_over_budget_run_on_a_loaded_machine() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = repo(tmp.path());
    copy_checkspeed(&dir);
    fs::create_dir_all(dir.join("bench")).expect("bench");
    fs::write(dir.join("bench/check-budget.txt"), "noop=0.00\nedit=0.00\n").expect("budget");
    let port = tmp.path().join("port");
    fs::create_dir_all(port.join("src/base")).expect("port");
    fs::write(port.join("shiba.toml"), "[package]\n").expect("toml");
    fs::write(
        port.join("src/base/dir_grant.shiba"),
        "pub fn within_root() {\n}\n",
    )
    .expect("probe");
    git(&port, &["init", "--quiet", "-b", "main"]);
    git(&port, &["add", "-A"]);
    git(&port, &["commit", "--quiet", "-m", "port"]);
    let shibac = tmp.path().join("shibac");
    fs::write(
        &shibac,
        "#!/bin/sh\nawk 'BEGIN { for (i = 0; i < 2000000; i++) ; }'\nexit 0\n",
    )
    .expect("shibac");
    Command::new("chmod")
        .args(["+x", shibac.to_str().expect("utf8")])
        .status()
        .expect("chmod");
    let run = |max: Option<&str>| {
        let mut command = Command::new("sh");
        command
            .args(["scripts/checkspeed.sh", port.to_str().expect("utf8")])
            .current_dir(&dir)
            .env("SHIBAC", &shibac)
            .env("CHECKSPEED_LOADAVG", "echo { 8.0 1 1 }")
            .env("CHECKSPEED_WAIT", "0");
        if let Some(max) = max {
            command.env("CHECKSPEED_MAX_LOAD", max);
        }
        command.output().expect("sh")
    };
    let skipped = run(None);
    let text = String::from_utf8_lossy(&skipped.stdout).into_owned();
    assert_eq!(skipped.status.code(), Some(3), "{text}");
    assert!(text.contains("CPU-s [load 8.0]"), "{text}");
    assert!(text.contains("skipped (load 8.0 > 6)"), "{text}");
    let strict = run(Some("9"));
    assert!(!strict.status.success());
    assert!(String::from_utf8_lossy(&strict.stderr).contains("> budget"));
}
