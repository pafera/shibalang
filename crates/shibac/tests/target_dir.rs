//! `--target-dir` / `SHIBA_TARGET_DIR`: where build output goes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

const MAIN: &str = "fn main() {\n    println(\"hi\")\n}\n\n#[test]\nfn a() {\n    assert_eq(1, 1)\n}\n\n#[test]\nfn b() {\n    assert_eq(2, 2)\n}\n";

fn package() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::write(dir.path().join("src/main.shiba"), MAIN).expect("main");
    dir
}

fn cmd(cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> Command {
    let mut command = crate::shibac_cmd();
    command
        .current_dir(cwd)
        .args(args)
        .env_remove("SHIBA_TARGET_DIR");
    for (key, value) in env {
        command.env(key, value);
    }
    command
}

fn shibac(cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    cmd(cwd, args, env).output().expect("run shibac")
}

fn ok(cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let out = shibac(cwd, args, env);
    assert!(
        out.status.success(),
        "{args:?}\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn exe(dir: &Path) -> PathBuf {
    dir.join("shiba/debug").join(crate::exe_name("app"))
}

#[test]
fn flag_sets_the_output_dir() {
    let pkg = package();
    let out = tempfile::tempdir().expect("out");
    let dir = out.path().to_str().expect("utf8");
    let json = ok(pkg.path(), &["--json", "build", "--target-dir", dir], &[]);
    assert!(exe(out.path()).is_file());
    assert!(!pkg.path().join("target").exists());
    let value: serde_json::Value = serde_json::from_str(&json).expect("json");
    let artifact = value["artifacts"][0].as_str().expect("artifact");
    assert!(artifact.starts_with(dir), "{artifact} not under {dir}");
    assert!(value["data"]["path"]
        .as_str()
        .expect("path")
        .starts_with(dir));
}

#[test]
fn env_sets_the_output_dir_and_the_flag_wins() {
    let pkg = package();
    let (env_dir, flag_dir) = (
        tempfile::tempdir().expect("a"),
        tempfile::tempdir().expect("b"),
    );
    let env_str = env_dir.path().to_str().expect("utf8");
    ok(pkg.path(), &["build"], &[("SHIBA_TARGET_DIR", env_str)]);
    assert!(exe(env_dir.path()).is_file());
    assert!(!pkg.path().join("target").exists());
    let flag_str = flag_dir.path().to_str().expect("utf8");
    let other = tempfile::tempdir().expect("c");
    ok(
        pkg.path(),
        &["build", "--target-dir", flag_str],
        &[("SHIBA_TARGET_DIR", other.path().to_str().expect("utf8"))],
    );
    assert!(exe(flag_dir.path()).is_file());
    assert!(!other.path().join("shiba").exists(), "env beat the flag");
    // An empty variable is unset.
    ok(pkg.path(), &["build"], &[("SHIBA_TARGET_DIR", "")]);
    assert!(exe(&pkg.path().join("target")).is_file());
}

#[test]
fn a_relative_path_is_taken_from_the_working_directory() {
    let pkg = package();
    let src = pkg.path().join("src");
    ok(&src, &["build", "--target-dir", "rel/../out"], &[]);
    assert!(exe(&src.join("out")).is_file());
    ok(&src, &["build"], &[("SHIBA_TARGET_DIR", "../envout")]);
    assert!(exe(&pkg.path().join("envout")).is_file());
    assert!(!pkg.path().join("target").exists());
}

#[test]
fn clean_removes_only_its_dir() {
    let pkg = package();
    let out = pkg.path().join("out");
    ok(pkg.path(), &["build"], &[]);
    ok(pkg.path(), &["build", "--target-dir", "out"], &[]);
    ok(pkg.path(), &["clean", "--target-dir", "out"], &[]);
    assert!(!out.join("shiba").exists());
    assert!(exe(&pkg.path().join("target")).is_file());
    ok(pkg.path(), &["build", "--target-dir", "out"], &[]);
    ok(pkg.path(), &["clean"], &[]);
    assert!(!pkg.path().join("target/shiba").exists());
    assert!(exe(&out).is_file());
    ok(pkg.path(), &["clean"], &[("SHIBA_TARGET_DIR", "out")]);
    assert!(!out.join("shiba").exists());
}

#[test]
fn doc_check_and_run_use_the_dir() {
    let pkg = package();
    let out = pkg.path().join("out");
    ok(pkg.path(), &["doc", "--target-dir", "out"], &[]);
    assert!(out.join("doc/app.md").is_file());
    ok(pkg.path(), &["check", "--target-dir", "out"], &[]);
    assert!(out.join("shiba/debug/.incremental").is_dir());
    let ran = ok(pkg.path(), &["run", "--target-dir", "out"], &[]);
    assert!(ran.contains("hi"), "{ran}");
    assert!(!pkg.path().join("target").exists());
}

#[test]
fn path_dependencies_build_into_the_dir() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (app, lib) = (tmp.path().join("app"), tmp.path().join("lib"));
    fs::create_dir_all(app.join("src")).expect("app");
    fs::create_dir_all(lib.join("src")).expect("lib");
    fs::write(
        lib.join("shiba.toml"),
        "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n",
    )
    .expect("lib manifest");
    fs::write(
        lib.join("src/lib.shiba"),
        "pub fn five() -> i32 {\n    return 5\n}\n",
    )
    .expect("lib src");
    fs::write(
        app.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nlib = { path = \"../lib\" }\n",
    )
    .expect("app manifest");
    fs::write(
        app.join("src/main.shiba"),
        "use lib::five\n\nfn main() {\n    println(\"{}\", five())\n}\n",
    )
    .expect("main");
    let ran = ok(&app, &["run", "--target-dir", "../out"], &[]);
    assert!(ran.contains('5'), "{ran}");
    assert!(exe(&tmp.path().join("out")).is_file());
    assert!(!app.join("target").exists());
    assert!(!lib.join("target").exists());
}

#[test]
fn concurrent_builds_into_two_dirs_are_independent() {
    let pkg = package();
    let spawn = |dir: &str| {
        cmd(pkg.path(), &["build", "--target-dir", dir], &[])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn")
    };
    let children: Vec<_> = ["one", "two", "three"].iter().map(|d| spawn(d)).collect();
    for child in children {
        let out = child.wait_with_output().expect("wait");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let mut bytes = Vec::new();
    for dir in ["one", "two", "three"] {
        let path = exe(&pkg.path().join(dir));
        assert!(Command::new(&path).output().expect("run").status.success());
        bytes.push(fs::read(path).expect("exe"));
    }
    assert!(bytes.iter().all(|b| *b == bytes[0]), "executables differ");
}

#[test]
fn the_test_binary_is_reused_per_dir() {
    let pkg = package();
    let (a, b) = (pkg.path().join("a"), pkg.path().join("b"));
    let binary = |dir: &Path| dir.join("shiba/debug/.tests").join(crate::exe_name("app"));
    ok(pkg.path(), &["test", "a", "--target-dir", "a"], &[]);
    let stamp = fs::metadata(binary(&a))
        .expect("bin")
        .modified()
        .expect("mtime");
    // A new filter reuses the binary: no rebuild.
    let again = ok(pkg.path(), &["test", "b", "--target-dir", "a"], &[]);
    assert!(again.contains("test app::b ... ok"), "{again}");
    assert_eq!(
        fs::metadata(binary(&a))
            .expect("bin")
            .modified()
            .expect("mtime"),
        stamp
    );
    // Another dir has no binary yet and builds its own; the first stays put.
    assert!(!binary(&b).exists());
    ok(pkg.path(), &["test", "b", "--target-dir", "b"], &[]);
    assert!(binary(&b).is_file());
    assert_eq!(
        fs::metadata(binary(&a))
            .expect("bin")
            .modified()
            .expect("mtime"),
        stamp
    );
}

#[cfg(unix)]
mod daemon {
    use super::*;

    struct Served {
        pkg: TempDir,
        runtime: TempDir,
    }

    impl Served {
        fn new() -> Served {
            Served {
                pkg: package(),
                runtime: tempfile::Builder::new()
                    .prefix("sd")
                    .tempdir_in("/tmp")
                    .expect("runtime"),
            }
        }

        fn run(&self, args: &[&str], daemon: &str, env: &[(&str, &str)]) -> Output {
            let mut command = Command::new(env!("CARGO_BIN_EXE_shibac"));
            command
                .current_dir(self.pkg.path())
                .args(args)
                .env("XDG_RUNTIME_DIR", self.runtime.path())
                .env("SHIBA_DAEMON_IDLE", "600")
                .env("SHIBA_SHARED_CACHE", "")
                .env("SHIBA_DAEMON", daemon)
                .env_remove("SHIBA_TARGET_DIR");
            for (key, value) in env {
                command.env(key, value);
            }
            command.output().expect("run")
        }

        fn builds(&self) -> u64 {
            let out = self.run(&["--json", "daemon", "status"], "0", &[]);
            let value: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
            value["data"]["all_builds"].as_u64().unwrap_or(0)
        }
    }

    impl Drop for Served {
        fn drop(&mut self) {
            let _ = self.run(&["daemon", "stop"], "0", &[]);
        }
    }

    #[test]
    fn the_daemon_builds_where_the_client_says() {
        let s = Served::new();
        let root = s.pkg.path();
        // Flag, then env, then another flag: each lands in its own dir, served.
        let before = s.builds();
        let flag = s.run(&["--json", "build", "--target-dir", "fa"], "1", &[]);
        assert!(flag.status.success());
        let envr = s.run(&["--json", "build"], "1", &[("SHIBA_TARGET_DIR", "eb")]);
        assert!(envr.status.success());
        let plain = s.run(&["--json", "build"], "1", &[]);
        assert!(plain.status.success());
        assert_eq!(s.builds(), before + 3, "not all served by the daemon");
        for dir in ["fa", "eb", "target"] {
            assert!(exe(&root.join(dir)).is_file(), "{dir}");
        }
        // The reported path follows the dir.
        let value: serde_json::Value = serde_json::from_slice(&flag.stdout).expect("json");
        assert!(value["artifacts"][0]
            .as_str()
            .is_some_and(|p| p.ends_with("/fa/shiba/debug/app")));
        // Parity with an in-process build into a fresh dir.
        let local = s.run(&["--json", "build", "--target-dir", "lo"], "0", &[]);
        assert!(local.status.success());
        assert_eq!(
            fs::read(exe(&root.join("fa"))).expect("a"),
            fs::read(exe(&root.join("lo"))).expect("b")
        );
        let strip = |out: &Output| {
            String::from_utf8_lossy(&out.stdout)
                .replace("/fa/", "/X/")
                .replace("/lo/", "/X/")
                .replace("fa/", "X/")
                .replace("lo/", "X/")
        };
        assert_eq!(strip(&flag), strip(&local));
    }

    #[test]
    fn daemon_residents_are_per_target_dir() {
        let s = Served::new();
        let root = s.pkg.path();
        let check = |dir: &str| s.run(&["check", "--target-dir", dir], "1", &[]);
        assert!(check("one").status.success());
        assert!(check("two").status.success());
        let status = s.run(&["--json", "daemon", "status"], "0", &[]);
        let value: serde_json::Value = serde_json::from_slice(&status.stdout).expect("json");
        let roots = value["data"]["roots"].as_array().expect("roots");
        assert_eq!(roots.len(), 2, "{value}");
        assert!(root.join("one/shiba/debug/.incremental").is_dir());
        assert!(root.join("two/shiba/debug/.incremental").is_dir());
        assert!(!root.join("target").exists());
    }

    #[test]
    fn concurrent_daemon_builds_into_two_dirs() {
        let s = Served::new();
        let before = s.builds();
        let spawn = |dir: &str| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_shibac"));
            command
                .current_dir(s.pkg.path())
                .args(["build", "--target-dir", dir])
                .env("XDG_RUNTIME_DIR", s.runtime.path())
                .env("SHIBA_DAEMON_IDLE", "600")
                .env("SHIBA_DAEMON", "1")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn")
        };
        let kids: Vec<_> = ["p", "q"].iter().map(|d| spawn(d)).collect();
        for kid in kids {
            assert!(kid.wait_with_output().expect("wait").status.success());
        }
        assert!(exe(&s.pkg.path().join("p")).is_file());
        assert!(exe(&s.pkg.path().join("q")).is_file());
        assert!(s.builds() >= before + 2);
    }
}
