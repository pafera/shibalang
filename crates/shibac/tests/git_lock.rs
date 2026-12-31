//! Every command keeps the commit that `shiba.lock` has, with and without the daemon.

use std::fs;
use std::path::Path;
use std::process::Command;

struct Fixture {
    dir: tempfile::TempDir,
    /// Short, as a socket's path must be.
    runtime: tempfile::TempDir,
    daemon: bool,
}

impl Fixture {
    fn new(daemon: bool) -> Fixture {
        let mut runtime = tempfile::Builder::new();
        runtime.prefix("sg");
        Fixture {
            dir: tempfile::tempdir().expect("tempdir"),
            runtime: if cfg!(unix) {
                runtime.tempdir_in("/tmp").expect("runtime dir")
            } else {
                runtime.tempdir().expect("runtime dir")
            },
            daemon,
        }
    }

    fn run(&self, args: &[&str]) -> (bool, String) {
        let output = crate::shibac_cmd()
            .current_dir(self.dir.path().join("app"))
            .env("SHIBA_HOME", self.dir.path().join("home"))
            .env("XDG_RUNTIME_DIR", self.runtime.path())
            .env("SHIBA_DAEMON", if self.daemon { "1" } else { "0" })
            .env("SHIBA_DAEMON_IDLE", "600")
            .args(args)
            .output()
            .expect("run shibac");
        let said = [output.stdout, output.stderr].concat();
        let said = String::from_utf8_lossy(&said).into_owned();
        (output.status.success(), said)
    }

    fn ok(&self, args: &[&str]) -> String {
        let (good, said) = self.run(args);
        assert!(good, "{args:?}: {said}");
        said
    }

    fn lock(&self) -> String {
        fs::read_to_string(self.dir.path().join("app/shiba.lock")).expect("a lock")
    }

    fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(self.dir.path().join("left"))
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "{args:?}");
    }

    /// A commit of `left` whose `on` gives `answer`.
    fn commit(&self, version: &str, answer: &str) {
        let head = format!("[package]\nname = \"left\"\nversion = \"{version}\"\n");
        write(self.dir.path(), "left/shiba.toml", &head);
        let code = format!("pub fn on() -> &'static str {{\n    \"{answer}\"\n}}\n");
        write(self.dir.path(), "left/src/lib.shiba", &code);
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", answer]);
    }

    fn depend(&self, rest: &str) {
        let path = crate::toml_path(&self.dir.path().join("left"));
        let url = format!("file:///{}", path.trim_start_matches('/'));
        let text = format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n\
             left = {{ git = \"{url}\"{rest} }}\n"
        );
        write(self.dir.path(), "app/shiba.toml", &text);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.daemon {
            let _ = self.run(&["daemon", "stop"]);
        }
    }
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
    fs::write(path, text).expect("a file");
}

fn commands_keep_the_commit(version: &str, daemon: bool) {
    let f = Fixture::new(daemon);
    write(f.dir.path(), "left/.gitignore", "target\n");
    f.git(&["init", "-q", "-b", "main"]);
    f.commit(version, "first");
    f.depend("");
    let main = "fn main() {\n    println(\"{}\", left::on())\n}\n\n\
                #[test]\nfn it_is() {\n    println(\"{}\", left::on())\n}\n";
    write(f.dir.path(), "app/src/main.shiba", main);
    write(
        f.dir.path(),
        "near/shiba.toml",
        "[package]\nname = \"near\"\nversion = \"0.1.0\"\n",
    );
    write(f.dir.path(), "near/src/lib.shiba", "pub fn a() {}\n");
    f.ok(&["check"]);
    assert!(f.ok(&["run"]).contains("first"));
    let first = f.lock();
    assert!(first.contains("?head#"), "{first}");
    f.commit(version, "second");
    for args in [
        &["check"][..],
        &["build"],
        &["test"],
        &["tree"],
        &["fix"],
        &["check", "--locked"],
        &["check", "--offline"],
        &["build", "--release"],
    ] {
        if args.contains(&"--release") && !cfg!(feature = "llvm") {
            continue;
        }
        f.ok(args);
        assert_eq!(f.lock(), first, "{args:?}");
    }
    assert!(f.ok(&["run"]).contains("first"));
    // Another dependency comes and goes.
    f.ok(&["add", "near", "--path", "../near"]);
    f.ok(&["remove", "near"]);
    assert_eq!(f.lock(), first);
    // The manifest asks for something else.
    f.depend(", branch = \"main\"");
    let (good, said) = f.run(&["check", "--locked"]);
    assert!(!good && said.contains("E1013"), "{said}");
    assert!(f.ok(&["run"]).contains("second"));
    let second = f.lock();
    assert!(second.contains("?branch=main#"), "{second}");
    f.commit(version, "third");
    assert!(f.ok(&["run"]).contains("second"));
    assert_eq!(f.lock(), second);
    f.ok(&["update", "left"]);
    assert_ne!(f.lock(), second);
    assert!(f.ok(&["run"]).contains("third"));
    // A lock that cannot be read is not replaced.
    let bad = format!("<<<<<<< ours\n{}", f.lock());
    write(f.dir.path(), "app/shiba.lock", &bad);
    let (good, said) = f.run(&["check"]);
    assert!(!good && said.contains("shibac update"), "{said}");
    assert_eq!(f.lock(), bad);
    if daemon {
        let said = f.ok(&["--json", "daemon", "status"]);
        assert!(said.contains("\"running\":true"), "{said}");
    }
}

#[test]
fn commands_keep_the_commit_of_0_x() {
    commands_keep_the_commit("0.1.0", false);
}

#[test]
fn commands_keep_the_commit_of_1_x() {
    commands_keep_the_commit("1.0.0", false);
}

#[cfg(unix)]
#[test]
fn the_daemon_keeps_the_commit_of_0_x() {
    commands_keep_the_commit("0.1.0", true);
}

#[cfg(unix)]
#[test]
fn the_daemon_keeps_the_commit_of_1_x() {
    commands_keep_the_commit("1.0.0", true);
}
