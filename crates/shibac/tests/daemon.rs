//! The resident compiler (docs/architecture.md, Resident compiler): a build served by `shibac daemon`
//! prints, exits and writes exactly what an in-process build does.

use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use tempfile::TempDir;

/// What one `shibac` run did, byte for byte.
#[derive(Debug, PartialEq, Eq)]
struct Run {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Run {
    fn text(&self) -> String {
        format!(
            "exit {}\n{}{}",
            self.code,
            String::from_utf8_lossy(&self.stdout),
            String::from_utf8_lossy(&self.stderr)
        )
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.stdout).expect("one JSON object on stdout")
    }
}

/// The fixture daemon's idle timeout, in seconds. Far above any test, so
/// a gate under load (84-185 s tests) never finds the daemon idled out between
/// two requests; `Drop` stops it.
const IDLE: &str = "600";

/// What a run asks of the resident compiler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    /// No flag and no variable: a daemon that answers serves it.
    Default,
    /// `SHIBA_DAEMON=1`: start one if none answers, then use it.
    Always,
    /// `SHIBA_DAEMON=0`: compile in-process.
    Never,
}

/// A package and a private runtime directory for its daemon.
struct Fixture {
    package: TempDir,
    /// Shared by [`Fixture::beside`]'s packages: one daemon serves them all.
    runtime: Rc<TempDir>,
}

impl Fixture {
    fn new(main: &str) -> Fixture {
        let package = tempfile::tempdir().expect("tempdir");
        fs::write(
            package.path().join("shiba.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .expect("manifest");
        let src = package.path().join("src");
        fs::create_dir_all(&src).expect("src");
        fs::write(src.join("main.shiba"), main).expect("main");
        fs::write(src.join("util.shiba"), UTIL).expect("util");
        // Short, so the socket path fits `sun_path`.
        let runtime = tempfile::Builder::new()
            .prefix("sd")
            .tempdir_in("/tmp")
            .expect("runtime dir");
        Fixture {
            package,
            runtime: Rc::new(runtime),
        }
    }

    /// Another package whose `main` is `main`, served by this one's daemon
    /// (one daemon per user, not per root).
    fn beside(&self, main: &str) -> Fixture {
        let other = Fixture::new(main);
        Fixture {
            package: other.package_moved(),
            runtime: Rc::clone(&self.runtime),
        }
    }

    /// The package, leaving this fixture with an empty one to drop.
    fn package_moved(mut self) -> TempDir {
        std::mem::replace(&mut self.package, tempfile::tempdir().expect("tempdir"))
    }

    /// A library package whose whole source is `body`, and a private runtime
    /// directory for its daemon.
    fn library(body: &str) -> Fixture {
        let package = tempfile::tempdir().expect("tempdir");
        fs::write(
            package.path().join("shiba.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .expect("manifest");
        let src = package.path().join("src");
        fs::create_dir_all(&src).expect("src");
        fs::write(src.join("lib.shiba"), body).expect("lib");
        let runtime = tempfile::Builder::new()
            .prefix("sd")
            .tempdir_in("/tmp")
            .expect("runtime dir");
        Fixture {
            package,
            runtime: Rc::new(runtime),
        }
    }

    fn root(&self) -> &Path {
        self.package.path()
    }

    fn command(&self, args: &[&str], ask: Ask) -> Command {
        self.command_with(Path::new(env!("CARGO_BIN_EXE_shibac")), args, ask)
    }

    /// [`Fixture::command`] run by the compiler at `exe`.
    fn command_with(&self, exe: &Path, args: &[&str], ask: Ask) -> Command {
        let mut command = Command::new(exe);
        command
            .current_dir(self.root())
            .args(args)
            .env("XDG_RUNTIME_DIR", self.runtime.path())
            .env("SHIBA_DAEMON_IDLE", IDLE)
            .env_remove("SHIBA_TIMINGS")
            .env_remove("SHIBA_DAEMON");
        match ask {
            Ask::Default => {}
            Ask::Always => {
                command.env("SHIBA_DAEMON", "1");
            }
            Ask::Never => {
                command.env("SHIBA_DAEMON", "0");
            }
        }
        command
    }

    fn run(&self, args: &[&str], ask: Ask) -> Run {
        let output = self.command(args, ask).output().expect("run shibac");
        Run {
            code: output.status.code().expect("shibac exited"),
            stdout: output.stdout,
            stderr: output.stderr,
        }
    }

    /// `shibac daemon status --json`'s data, which is the `status` op: the
    /// residents' `held` sizes included.
    fn status(&self) -> serde_json::Value {
        let run = self.run(&["--json", "daemon", "status"], Ask::Never);
        assert_eq!(run.code, 0, "{}", run.text());
        run.json()["data"].clone()
    }

    /// The `ping` answer, through `daemon start` on a daemon that already
    /// serves: it reports what `ping` said, which is what a build's client
    /// reads, so a test can assert what a client pays for.
    fn ping(&self) -> serde_json::Value {
        let run = self.run(&["--json", "daemon", "start"], Ask::Never);
        assert_eq!(run.code, 0, "{}", run.text());
        run.json()["data"].clone()
    }

    /// A daemon that is still busy answers without `builds`.
    fn builds(&self) -> u64 {
        for _ in 0..60 {
            let status = self.status();
            assert_eq!(status["running"], true, "{status}");
            if let Some(builds) = status["builds"].as_u64() {
                return builds;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        panic!("the daemon stayed busy")
    }

    fn start(&self) {
        let run = self.run(&["--json", "daemon", "start"], Ask::Never);
        assert_eq!(run.code, 0, "{}", run.text());
        assert_eq!(run.json()["data"]["running"], true, "{}", run.text());
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.root().join("src").join(name), text).expect("write source");
    }

    fn exe(&self) -> PathBuf {
        self.root().join("target/shiba/debug/app")
    }

    /// Run `args` through the daemon and in-process from the same `target`
    /// state, and check the two agree on every byte, the executable included.
    ///
    /// A `test` report's `slowest:` line is the exception: it names the tests
    /// that took a second, which under load one run reaches and the other does
    /// not, so it is dropped from both before comparing.
    fn same(&self, args: &[&str]) -> Run {
        let target = self.root().join("target");
        let saved = self.runtime.path().join("saved-target");
        let _ = fs::remove_dir_all(&saved);
        if target.exists() {
            copy_dir(&target, &saved);
        }
        let before = self.builds();
        let served = self.run(args, Ask::Always);
        assert_eq!(self.builds(), before + 1, "not served: {}", served.text());
        let served_exe = fs::read(self.exe()).ok();
        let _ = fs::remove_dir_all(&target);
        if saved.exists() {
            copy_dir(&saved, &target);
        }
        let local = self.run(args, Ask::Never);
        let strip = |run: &Run| Run {
            code: run.code,
            stdout: without_slowest(&run.stdout),
            stderr: run.stderr.clone(),
        };
        assert_eq!(
            strip(&served),
            strip(&local),
            "served:\n{}\nlocal:\n{}",
            served.text(),
            local.text()
        );
        assert_eq!(
            served_exe,
            fs::read(self.exe()).ok(),
            "the executables differ"
        );
        local
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.run(&["daemon", "stop"], Ask::Never);
    }
}

/// `stdout` without its `slowest:` line.
fn without_slowest(stdout: &[u8]) -> Vec<u8> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter(|line| !line.starts_with("slowest: ") && !line.starts_with("built in "))
        .map(|line| format!("{line}\n"))
        .collect::<String>()
        .into_bytes()
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create dir");
    for entry in fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let path = entry.path();
        let dest = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&path, &dest);
        } else {
            fs::copy(&path, &dest).expect("copy");
        }
    }
}

const MAIN: &str =
    "use util::double\n\nfn main() {\n    println(\"{}\", double(21))\n    return\n}\n";

const UTIL: &str = "pub fn double(x: i32) -> i32 {\n    return x * 2\n}\n";

/// One daemon serves every package root of the user; `status` lists
/// the roots it holds and what each costs.
#[test]
fn two_roots_share_one_daemon() {
    let first = Fixture::new(MAIN);
    let second = first.beside(&MAIN.replace("21", "4"));
    first.start();
    first.same(&["--json", "check"]);
    second.same(&["--json", "build"]);
    let (a, b) = (first.status(), second.status());
    assert_eq!(a["pid"], b["pid"], "two daemons: {a}\n{b}");
    assert_eq!(a["builds"], 1, "builds are counted per root: {a}");
    let roots = b["roots"].as_array().expect("roots");
    assert_eq!(roots.len(), 2, "{b}");
    for root in roots {
        assert!(root["live_bytes"].as_u64().is_some(), "{root}");
    }
    assert!(b["footprint_bytes"].as_u64().unwrap_or(0) > 0, "{b}");
    first.same(&["--json", "check"]);
}

/// Clients of several roots at once wait their turn; each gets what
/// an in-process build prints, and no one falls back to compiling itself.
#[test]
fn concurrent_clients_of_two_roots_are_served_in_turn() {
    let first = Fixture::new(MAIN);
    let second = first.beside(&MAIN.replace("21", "4"));
    first.start();
    let expected: Vec<Run> = [&first, &second]
        .iter()
        .map(|fixture| fixture.run(&["--json", "check"], Ask::Never))
        .collect();
    let mut children = Vec::new();
    for round in 0..3 {
        for (index, fixture) in [&first, &second].into_iter().enumerate() {
            let child = fixture
                .command(&["--json", "check"], Ask::Always)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("spawn a client");
            children.push((round, index, child));
        }
    }
    for (round, index, child) in children {
        let output = child.wait_with_output().expect("client");
        // On a busy machine a client says that it waits.
        let stderr = String::from_utf8(output.stderr).expect("UTF-8");
        let stderr: String = (stderr.split_inclusive('\n'))
            .filter(|line| !line.starts_with("shibac: waiting for the daemon ("))
            .collect();
        let run = Run {
            code: output.status.code().expect("exited"),
            stdout: output.stdout,
            stderr: stderr.into_bytes(),
        };
        assert_eq!(run, expected[index], "round {round}: {}", run.text());
    }
    assert_eq!(
        first.builds() + second.builds(),
        6,
        "a client compiled in-process"
    );
    assert_eq!(first.status()["pid"], second.status()["pid"], "two daemons");
}

/// Over `SHIBA_DAEMON_MAX_MB` the least recently used root is dropped,
/// the latest is always kept, and the dropped one still builds correctly.
#[test]
fn the_least_recently_used_root_is_evicted_over_the_budget() {
    let first = Fixture::new(MAIN);
    let second = first.beside(&MAIN.replace("21", "4"));
    let mut started = first.command(&["--json", "daemon", "start"], Ask::Never);
    let started = started
        .env("SHIBA_DAEMON_MAX_MB", "1")
        .output()
        .expect("start");
    assert!(started.status.success());
    first.same(&["--json", "check"]);
    second.same(&["--json", "check"]);
    let status = second.status();
    let roots: Vec<&str> = (status["roots"].as_array().expect("roots").iter())
        .filter_map(|root| root["root"].as_str())
        .collect();
    assert_eq!(roots.len(), 1, "{status}");
    assert!(
        second.root().canonicalize().unwrap().to_str() == Some(roots[0]),
        "{status}"
    );
    assert!(status["evictions"].as_u64().unwrap_or(0) >= 1, "{status}");
    first.same(&["--json", "check"]);
}

#[test]
fn served_builds_match_in_process_ones() {
    let fixture = Fixture::new(MAIN);
    fixture.start();
    let first = fixture.same(&["--json", "build"]);
    assert_eq!(first.code, 0, "{}", first.text());
    fixture.same(&["build"]);
    fixture.same(&["--json", "check"]);
    fixture.same(&["--diag", "human", "check"]);

    // A body edit: one file is read and parsed again.
    fixture.write(
        "util.shiba",
        "pub fn double(x: i32) -> i32 {\n    return x + x\n}\n",
    );
    fixture.same(&["--json", "build"]);
    let last = &fixture.status()["last"];
    assert_eq!(last["read"], 1, "{last}");
    assert_eq!(last["parsed"], 1, "{last}");
    fixture.same(&["build"]);

    // Errors, in every format.
    fixture.write(
        "util.shiba",
        "pub fn double(x: i32) -> i32 {\n    return x * \"2\"\n}\n",
    );
    let broken = fixture.same(&["--json", "build"]);
    assert_eq!(broken.code, 1, "{}", broken.text());
    assert!(!broken.json()["diagnostics"].as_array().unwrap().is_empty());
    fixture.same(&["build"]);
    fixture.same(&["--diag", "human", "check"]);
    fixture.same(&["--diag", "json", "check"]);
    fixture.write("util.shiba", "pub fn double(x: i32) -> i32 {\n    x *\n");
    fixture.same(&["--diag", "human", "build"]);
    fixture.same(&["--json", "check"]);

    // A new file and a removed one.
    fixture.write("util.shiba", UTIL);
    fixture.write("extra.shiba", "pub fn one() -> i32 {\n    return 1\n}\n");
    fixture.same(&["--json", "build"]);
    fs::remove_file(fixture.root().join("src/extra.shiba")).expect("remove");
    let back = fixture.same(&["--json", "build"]);
    assert_eq!(back.code, 0, "{}", back.text());
    let output = Command::new(fixture.exe()).output().expect("run app");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "42\n");
}

const SHAPES: &str = "\
pub fn apply<F>(f: F, v: i32) -> i32 where F: Fn(i32) -> i32 {
    return f(v)
}

pub fn first(v: i32) -> i32 {
    FIRST
}

pub fn later(v: i32) -> i32 {
    let add = fn(y: i32) -> i32 { return y + v }
    return apply(add, 1)
}
";

#[test]
fn body_edits_reuse_the_front_end_and_match_in_process_builds() {
    let main = "use util::double\n\nfn main() {\n    println(\"{} {}\", double(21), shapes::first(1))\n    println(\"{}\", shapes::later(2))\n    return\n}\n";
    let fixture = Fixture::new(main);
    fixture.write("shapes.shiba", &SHAPES.replace("FIRST", "return v + 1"));
    fixture.start();
    fixture.same(&["--json", "build"]);
    let reused = |resolve: bool| {
        let last = fixture.status()["last"].clone();
        assert_eq!(last["resolve_reused"], resolve, "{last}");
        last
    };
    // Bodies in two files, each longer: later items move.
    fixture.write(
        "util.shiba",
        "pub fn double(x: i32) -> i32 {\n    let y = x\n    return y + y\n}\n",
    );
    fixture.write(
        "shapes.shiba",
        &SHAPES.replace("FIRST", "let w = v * 10\n    return w + 1"),
    );
    fixture.same(&["--json", "build"]);
    let last = reused(true);
    assert_eq!(last["global_reused"], true, "{last}");
    // A closure added, then removed.
    fixture.write(
        "shapes.shiba",
        &SHAPES.replace(
            "FIRST",
            "return apply(fn(y: i32) -> i32 { return y * 3 }, v)",
        ),
    );
    fixture.same(&["build"]);
    reused(true);
    fixture.write("shapes.shiba", &SHAPES.replace("FIRST", "return v + 2"));
    fixture.same(&["--json", "build"]);
    reused(true);
    // A type error inside a body, in every format, then fixed.
    fixture.write(
        "shapes.shiba",
        &SHAPES.replace("FIRST", "let s: i32 = \"x\"\n    return v"),
    );
    let broken = fixture.same(&["--json", "build"]);
    assert_eq!(broken.code, 1, "{}", broken.text());
    reused(true);
    fixture.same(&["--diag", "human", "check"]);
    fixture.write("shapes.shiba", &SHAPES.replace("FIRST", "return v - 1"));
    let fixed = fixture.same(&["build"]);
    assert_eq!(fixed.code, 0, "{}", fixed.text());
    reused(true);
    let output = Command::new(fixture.exe()).output().expect("run app");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "42 0\n3\n");
    // A signature edit is not a body edit.
    fixture.write(
        "util.shiba",
        "pub fn double(x: i64) -> i64 {\n    return x * 2\n}\n",
    );
    fixture.same(&["--json", "check"]);
    reused(false);
}

#[test]
fn a_dependency_resolves_its_own_pkg_paths() {
    let fixture =
        Fixture::new("fn main() {\n    println(\"{}\", dep::shout::twice(21))\n    return\n}\n");
    let dep = fixture.root().join("dep");
    fs::create_dir_all(dep.join("src")).expect("dep src");
    fs::write(
        dep.join("shiba.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
    )
    .expect("dep manifest");
    let lib = "pub fn double(x: i32) -> i32 {\n    return x * 2\n}\n";
    fs::write(dep.join("src/lib.shiba"), lib).expect("dep lib");
    let shout = "use pkg::double\n\npub fn twice(x: i32) -> i32 {\n    return double(x)\n}\n";
    fs::write(dep.join("src/shout.shiba"), shout).expect("dep module");
    let manifest = fixture.root().join("shiba.toml");
    let mut text = fs::read_to_string(&manifest).expect("manifest");
    text.push_str("\n[dependencies]\ndep = { path = \"dep\" }\n");
    fs::write(&manifest, text).expect("manifest");
    fixture.start();
    let built = fixture.same(&["--json", "build"]);
    assert_eq!(built.code, 0, "{}", built.text());
    // A body edit inside the dependency.
    fs::write(dep.join("src/lib.shiba"), lib.replace("x * 2", "x + x")).expect("edit");
    let again = fixture.same(&["--json", "build"]);
    assert_eq!(again.code, 0, "{}", again.text());
    let output = Command::new(fixture.exe()).output().expect("run app");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "42\n");
}

const TESTED: &str = "use util::double\n\nfn main() {\n    println(\"{}\", double(21))\n}\n\n#[test]\nfn doubles() {\n    assert_eq(double(2), 4)\n}\n\n#[test]\nfn alone() {\n    assert_eq(1 + 1, 2)\n}\n";

/// `test --changed` is served from a resident of its own, and prints
/// what an in-process run does after body edits, a failure included.
#[test]
fn a_served_test_changed_matches_an_in_process_one() {
    let fixture = Fixture::new(TESTED);
    fixture.start();
    let born = fixture.status();
    let all = fixture.same(&["test", "--changed"]);
    assert_eq!(all.code, 0, "{}", all.text());
    assert!(all.text().contains("2 passed"), "{}", all.text());
    let none = fixture.same(&["test", "--changed"]);
    assert!(none.text().contains("2 skipped"), "{}", none.text());
    // A body edit: only the test that reaches it, on the reused front end.
    fixture.write(
        "util.shiba",
        "pub fn double(x: i32) -> i32 {\n    return x + x\n}\n",
    );
    let one = fixture.same(&["test", "--changed"]);
    assert!(
        one.text().contains("test app::doubles ... ok"),
        "{}",
        one.text()
    );
    assert!(one.text().contains("1 skipped"), "{}", one.text());
    let now = fixture.status();
    assert_eq!(
        (&born["pid"], &born["compiler"]),
        (&now["pid"], &now["compiler"]),
        "the daemon restarted: before {born}, after {now}"
    );
    assert!(
        now["uptime_ms"].as_u64() >= born["uptime_ms"].as_u64(),
        "the daemon restarted: before {born}, after {now}"
    );
    assert_eq!(
        now["last"]["resolve_reused"], true,
        "before {born}, after {now}"
    );
    fixture.write(
        "util.shiba",
        "pub fn double(x: i32) -> i32 {\n    return x * 3\n}\n",
    );
    let failed = fixture.same(&["test", "--changed"]);
    assert_eq!(failed.code, 1, "{}", failed.text());
    // A `check` between keeps both residents apart.
    fixture.same(&["check"]);
    fixture.write("util.shiba", UTIL);
    let fixed = fixture.same(&["test", "--changed"]);
    assert_eq!(fixed.code, 0, "{}", fixed.text());
    assert!(fixed.text().contains("1 passed"), "{}", fixed.text());
}

/// `test --reaches` answers alike with the daemon, after an edit and with nothing changed.
#[test]
fn a_served_test_reaches_matches_an_in_process_one() {
    let fixture = Fixture::new(TESTED);
    fixture.start();
    let says = |args: &[&str], code: i32, words: &str| {
        let run = fixture.same(args);
        assert_eq!(run.code, code, "{}", run.text());
        assert!(run.text().contains(words), "{args:?}: {}", run.text());
    };
    let one = "1 of 2 tests reach `app::util::double`";
    says(&["test", "--reaches", "double"], 0, one);
    says(&["test", "--reaches", "double"], 0, one);
    says(
        &["test", "--reaches", "duoble"],
        2,
        "\n  app::util::double\n",
    );
    fixture.write(
        "util.shiba",
        "pub fn double(x: i32) -> i32 {\n    return twice(x)\n}\n\nfn twice(x: i32) -> i32 {\n    return x + x\n}\n",
    );
    says(
        &["test", "--reaches", "twice"],
        0,
        "1 of 2 tests reach `app::util::twice`",
    );
    // `alone` never ran, and `doubles` ran with this code.
    says(&["test", "--changed"], 0, "test app::alone ... ok");
    says(
        &["test", "--changed", "--reaches", "twice"],
        0,
        "1 skipped (not reaching it); 1 skipped (unchanged)",
    );
    // A run without the flag is not affected by the one before.
    says(&["test"], 0, "2 passed");
}

/// A served `test` run with no edit reuses what the last one found,
/// and one after an edit finds the tests that edit added.
#[test]
fn a_served_test_run_reuses_its_discovery() {
    let fixture = Fixture::new(TESTED);
    fixture.start();
    // Not `same()`: it compares the served and in-process reports byte for
    // byte, and the `slowest:` line appears only when a test took a second,
    // which under load one of the two runs may not reach. What this fixture
    // asserts is the discovery, which both runs share.
    let first = fixture.run(&["--json", "test", "--changed"], Ask::Always);
    assert_eq!(first.code, 0, "{}", first.text());
    assert_eq!(fixture.status()["last"]["discovery_reused"], false);
    assert_eq!(first.json()["data"]["passed"], 2, "{}", first.text());
    // Nothing changed: the second run finds the same tests without parsing
    // any file.
    let again = fixture.run(&["--json", "test", "--changed"], Ask::Always);
    assert_eq!(again.code, 0, "{}", again.text());
    assert_eq!(fixture.status()["last"]["discovery_reused"], true);
    assert_eq!(again.json()["data"]["skipped"], 2, "{}", again.text());
    // A `#[test]` added to a file is found by the next run.
    fixture.write(
        "util.shiba",
        "pub fn double(x: i32) -> i32 {\n    return x * 2\n}\n\n#[test]\nfn triples() {\n    assert_eq(3 * 3, 9)\n}\n",
    );
    let found = fixture.run(&["--json", "test", "--changed"], Ask::Always);
    assert_eq!(found.code, 0, "{}", found.text());
    assert_eq!(fixture.status()["last"]["discovery_reused"], false);
    assert!(
        found.text().contains("app::util::triples"),
        "{}",
        found.text()
    );
}

const CRASHING: &str = "fn main() {\n}\n\n#[test]\nfn shown() {\n    println(\"hello from a test\")\n}\n\n#[test]\nfn killed() {\n    let _ = std::process::kill(std::process::id() as u32, 9)\n}\n";

/// A served test run's crash line and `--show-output` text reach the
/// client as an in-process run prints them.
#[test]
fn a_served_test_crash_and_shown_output_match_in_process() {
    let fixture = Fixture::new(CRASHING);
    fixture.start();
    let crash = "shibac: the test binary was killed by signal 9 (SIGKILL) in app::killed\n";
    let shown = fixture.same(&["test", "--show-output"]);
    assert_eq!(shown.code, 128 + 9, "{}", shown.text());
    assert!(
        shown.text().contains("hello from a test"),
        "{}",
        shown.text()
    );
    assert!(
        shown.stderr.starts_with(crash.as_bytes()),
        "{}",
        shown.text()
    );
    // Timings differ, so `--json` only checks the crash line reaches stderr.
    let before = fixture.builds();
    let json = fixture.run(&["--json", "test"], Ask::Always);
    assert_eq!(fixture.builds(), before + 1, "not served: {}", json.text());
    assert!(json.stderr.starts_with(crash.as_bytes()), "{}", json.text());
}

#[test]
fn an_edit_reuses_every_other_expansion() {
    // A cache that is never hit costs memory and buys nothing, so the
    // count is in `ping` and this asserts a hit. On a large package a no-change build
    // replays and expands nothing; a small package does not, so both
    // halves are asserted here.
    let fixture = Fixture::new(MAIN);
    fixture.start();
    fixture.same(&["--json", "build"]);
    let cold = fixture.status()["last"].clone();
    let files = cold["files"].as_u64().expect("a count");
    assert_eq!(cold["expansions_reused"], 0, "{cold}");
    assert_eq!(cold["expansions_made"], files, "{cold}");
    // A no-change build reuses every expansion.
    fixture.same(&["--json", "build"]);
    let quiet = fixture.status()["last"].clone();
    if quiet["expansions_made"].as_u64().unwrap_or(0) > 0 {
        // The replay path skipped the front end entirely; nothing to assert.
        assert_eq!(quiet["expansions_reused"], files, "{quiet}");
    }
    // A body edit re-expands the one file it changed, and no other.
    fixture.write(
        "util.shiba",
        "pub fn double(x: i32) -> i32 {\n    return x + x\n}\n",
    );
    fixture.same(&["--json", "build"]);
    let last = fixture.status()["last"].clone();
    assert_eq!(last["expansions_made"], 1, "{last}");
    assert_eq!(last["expansions_reused"], files - 1, "{last}");
}

/// An `include_str` target is an input of the expansion, so editing it
/// alone must re-expand its reader — through a daemon exactly as in-process.
#[test]
fn an_include_target_edit_matches_in_process() {
    // The reader prints what it includes, so the executable says whether the
    // edit reached the build. `Fixture::new` gives `src/main.shiba` the root.
    let fixture = Fixture::new("use util::read\n\nfn main() {\n    println(\"{}\", read())\n}\n");
    fixture.write(
        "util.shiba",
        "pub fn read() -> String {\n    return include_str(\"data.txt\").trim().to_string()\n}\n",
    );
    fs::write(fixture.root().join("src/data.txt"), "one\n").expect("data");
    fixture.start();
    let first = fixture.same(&["build"]);
    assert_eq!(first.code, 0, "{}", first.text());
    // The included file changes; the source that reads it does not.
    fs::write(fixture.root().join("src/data.txt"), "two\n").expect("edit");
    let second = fixture.same(&["build"]);
    assert_eq!(second.code, 0, "{}", second.text());
    let output = Command::new(fixture.exe()).output().expect("run app");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "two\n",
        "the edited include did not reach the build"
    );
}

#[test]
fn an_included_file_may_come_back() {
    let fixture =
        Fixture::new("fn main() {\n    println(\"{}\", include_str(\"data.txt\").trim())\n}\n");
    let data = fixture.root().join("src/data.txt");
    fixture.start();
    for round in ["one\n", "two\n"] {
        for command in ["check", "build"] {
            let gone = fixture.same(&[command]);
            assert_ne!(gone.code, 0, "{}", gone.text());
            assert!(gone.text().contains("E0750"), "{}", gone.text());
        }
        fs::write(&data, round).expect("data");
        for command in ["check", "build"] {
            let back = fixture.same(&[command]);
            assert_eq!(back.code, 0, "{}", back.text());
        }
        let output = Command::new(fixture.exe()).output().expect("run app");
        assert_eq!(String::from_utf8_lossy(&output.stdout), round);
        fs::remove_file(&data).expect("remove");
    }
}

#[test]
fn an_environment_variable_is_the_clients() {
    let fixture = Fixture::new(
        "fn main() {\n    println(\"{}\", option_env(\"OF_CLIENT\").unwrap_or(\"unset\"))\n}\n",
    );
    fixture.start();
    for value in [None, Some("one"), Some("two"), None] {
        for ask in [Ask::Always, Ask::Never] {
            let before = fixture.builds();
            let served = matches!(ask, Ask::Always);
            let mut command = fixture.command(&["build"], ask);
            if let Some(value) = value {
                command.env("OF_CLIENT", value);
            }
            let output = command.output().expect("run shibac");
            assert!(output.status.success(), "{output:?}");
            assert_eq!(fixture.builds(), before + u64::from(served));
            let output = Command::new(fixture.exe()).output().expect("run app");
            let printed = String::from_utf8_lossy(&output.stdout).into_owned();
            assert_eq!(printed.trim(), value.unwrap_or("unset"));
        }
    }
}

#[test]
fn an_unchanged_rebuild_reads_and_parses_nothing() {
    let fixture = Fixture::new(MAIN);
    fixture.start();
    fixture.same(&["--json", "build"]);
    fixture.same(&["--json", "build"]);
    let last = fixture.status()["last"].clone();
    assert!(last["files"].as_u64().unwrap() > 2, "{last}");
    assert_eq!(last["read"], 0, "{last}");
    assert_eq!(last["parsed"], 0, "{last}");
    // A touched file is hashed, and still not parsed.
    let util = fixture.root().join("src/util.shiba");
    let file = fs::File::options().append(true).open(&util).expect("open");
    file.set_modified(std::time::SystemTime::now())
        .expect("touch");
    fixture.same(&["--json", "check"]);
    assert_eq!(fixture.status()["last"]["parsed"], 0);
}

/// What each resident holds, in `daemon status`'s `held` object, so the
/// RSS can be explained by the caches instead of guessed at.
///
/// `ping` answers `"held": null`: the walk is 3.8 M AST nodes on a large package and a
/// build client's probe budget is 20 ms, so only a `status` — a human asking —
/// pays for it. The last assertion below is that `ping` does not.
#[test]
fn status_says_what_each_resident_holds() {
    let fixture = Fixture::new(MAIN);
    fixture.start();
    fixture.same(&["--json", "check"]);
    let held = fixture.status()["held"].clone();
    let plain = &held["plain"];
    // The package's two files and std's: the resident holds what the build
    // loaded, not only what the package declares.
    let files = plain["files"].as_u64().expect("files");
    assert!(files > 2, "the package's two files and std: {held}");
    let text = plain["text_bytes"].as_u64().expect("text bytes");
    assert!(
        text >= (MAIN.len() + UTIL.len()) as u64,
        "the text bytes cover the two files: {held}"
    );
    // The nodes are counted and the bytes are theirs: 262 each, so trees of
    // `n` nodes are exactly `n * 262` and cannot be an unrelated number.
    let nodes = plain["nodes"].as_u64().expect("nodes");
    let parsed = plain["parsed_bytes"].as_u64().expect("parsed");
    let expanded = plain["expanded_bytes"].as_u64().expect("expanded");
    assert!(nodes > 0, "no nodes counted: {held}");
    assert_eq!(
        parsed + expanded,
        nodes * 262,
        "trees are nodes x 262: {held}"
    );
    // Between builds a file's expansion is held and its raw parse is not.
    assert!(
        expanded > text && parsed < expanded / 10,
        "one AST per file, its expansion: {held}"
    );
    assert_eq!(plain["overlay_bytes"], 0, "no editor buffer: {held}");
    assert_eq!(
        plain["total_bytes"].as_u64().expect("total"),
        text + parsed
            + expanded
            + plain["interface_bytes"].as_u64().expect("interface")
            + plain["overlay_bytes"].as_u64().expect("overlay")
            + plain["restored_bytes"].as_u64().expect("restored"),
        "total is the sum of the parts: {held}"
    );
    // A package with no test code skips the `cfg(test)` pass, so its
    // resident holds nothing; a test makes the pass run and be measured the
    // same way as the plain resident.
    let check = &held["check"];
    assert_eq!(check["files"], 0, "no test code means no test pass: {held}");
    fixture.write(
        "main.shiba",
        &format!("{MAIN}\n#[test]\nfn t() {{\n    assert(double(1) == 2)\n}}\n"),
    );
    fixture.same(&["--json", "check"]);
    let held = fixture.status()["held"].clone();
    let plain = &held["plain"];
    let files = plain["files"].as_u64().expect("files");
    let check = &held["check"];
    assert!(
        check["files"].as_u64().expect("files") >= files,
        "the test pass holds at least the plain pass's files: {held}"
    );
    assert_eq!(
        check["parsed_bytes"].as_u64().expect("parsed")
            + check["expanded_bytes"].as_u64().expect("expanded"),
        check["nodes"].as_u64().expect("nodes") * 262,
        "the same formula for the test resident: {held}"
    );
    // A resident that has never built holds nothing.
    let empty = held["test"].clone();
    assert_eq!(empty["files"], 0, "{empty}");
    assert_eq!(empty["text_bytes"], 0, "{empty}");
    assert_eq!(empty["nodes"], 0, "{empty}");
    assert_eq!(empty["total_bytes"], 0, "{empty}");
    // And a build's `ping` pays for none of it: the walk is 3.8 M nodes on the
    // port and a client's probe budget is 20 ms.
    let pinged = fixture.ping();
    assert!(
        pinged["held"].is_null(),
        "ping must not walk every cached AST: {pinged}"
    );
}

/// The build's manifest and replay record are written after the reply,
/// and a daemon that stops right after still leaves them.
#[test]
fn a_stopped_daemon_leaves_its_builds_manifest_and_replay_record() {
    let fixture = Fixture::new(MAIN);
    fixture.start();
    let served = fixture.run(&["--json", "build"], Ask::Always);
    assert_eq!(served.code, 0, "{}", served.text());
    let stopped = fixture.run(&["daemon", "stop"], Ask::Never);
    assert_eq!(stopped.code, 0, "{}", stopped.text());
    let dir = fixture.root().join("target/shiba/debug/.incremental");
    assert!(dir.join("manifest.json").is_file(), "no manifest");
    assert!(dir.join("replay-exe.json").is_file(), "no replay record");
    // An in-process build then replays instead of running the front end.
    let local = fixture.run(&["--json", "build"], Ask::Never);
    assert_eq!(local.code, 0, "{}", local.text());
}

#[test]
fn the_socket_and_its_directory_are_private() {
    let fixture = Fixture::new(MAIN);
    fixture.start();
    let status = fixture.status();
    let socket = PathBuf::from(status["socket"].as_str().expect("socket"));
    let dir = socket.parent().expect("dir");
    assert_eq!(dir, fixture.runtime.path().join("shiba"));
    let uid = fs::metadata(fixture.root()).expect("root").uid();
    let dir_meta = fs::symlink_metadata(dir).expect("dir");
    assert_eq!(dir_meta.mode() & 0o777, 0o700);
    assert_eq!(dir_meta.uid(), uid);
    let socket_meta = fs::symlink_metadata(&socket).expect("socket");
    assert_eq!(socket_meta.mode() & 0o777, 0o600);
    assert_eq!(socket_meta.uid(), uid);
}

#[test]
fn an_open_runtime_directory_is_refused() {
    let fixture = Fixture::new(MAIN);
    let dir = fixture.runtime.path().join("shiba");
    fs::create_dir(&dir).expect("dir");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).expect("chmod");
    let started = fixture.run(&["daemon", "start"], Ask::Never);
    assert_ne!(started.code, 0, "{}", started.text());
    // A client compiles in-process instead, with the same result.
    let served = fixture.run(&["--json", "build"], Ask::Always);
    let local = fixture.run(&["--json", "build"], Ask::Never);
    assert_eq!(served, local);
    assert_eq!(served.code, 0, "{}", served.text());
    assert!(fs::read_dir(&dir).expect("dir").next().is_none());
}

#[test]
fn a_killed_daemon_falls_back_to_in_process() {
    let fixture = Fixture::new(MAIN);
    fixture.start();
    fixture.same(&["--json", "build"]);
    let pid = fixture.status()["pid"].as_u64().expect("pid");
    let killed = Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .expect("kill");
    assert!(killed.success());
    std::thread::sleep(std::time::Duration::from_millis(100));
    fixture.write(
        "util.shiba",
        "pub fn double(x: i32) -> i32 {\n    return x + x\n}\n",
    );
    let served = fixture.run(&["--json", "build"], Ask::Always);
    let local = fixture.run(&["--json", "build"], Ask::Never);
    assert_eq!(served, local, "{}\n{}", served.text(), local.text());
    assert_eq!(served.code, 0, "{}", served.text());
}

#[test]
fn start_status_and_stop() {
    let fixture = Fixture::new(MAIN);
    assert_eq!(fixture.status()["running"], false);
    fixture.start();
    let status = fixture.status();
    assert_eq!(status["running"], true);
    assert_eq!(status["builds"], 0);
    // A second start finds the first.
    fixture.start();
    assert_eq!(fixture.status()["pid"], status["pid"]);
    let stopped = fixture.run(&["--json", "daemon", "stop"], Ask::Never);
    assert_eq!(stopped.code, 0, "{}", stopped.text());
    assert_eq!(fixture.status()["running"], false);
    let socket = PathBuf::from(status["socket"].as_str().expect("socket"));
    assert!(!socket.exists());
}

#[test]
fn another_compiler_binary_is_not_served() {
    let fixture = Fixture::new(MAIN);
    // A copy of the binary is another compiler as far as the daemon knows.
    let copy = fixture.runtime.path().join("shibac-copy");
    crate::copy_executable(env!("CARGO_BIN_EXE_shibac"), &copy);
    let started = Command::new(&copy)
        .current_dir(fixture.root())
        .args(["daemon", "start"])
        .env("XDG_RUNTIME_DIR", fixture.runtime.path())
        .env("SHIBA_DAEMON_IDLE", IDLE)
        .env_remove("SHIBA_TIMINGS")
        .output()
        .expect("start the copy");
    assert!(started.status.success());
    let served = fixture.run(&["--json", "check"], Ask::Always);
    let local = fixture.run(&["--json", "check"], Ask::Never);
    assert_eq!(served, local);
    // Each binary has its own daemon, so the copy's is neither asked
    // nor stopped, and this binary's served the check.
    let status = fixture.status();
    assert_eq!(status["builds"], 1, "{status}");
    assert!(
        !status["compiler"]
            .as_str()
            .unwrap_or("")
            .contains("shibac-copy"),
        "{status}"
    );
    let copy_status = |args: &[&str]| {
        Command::new(&copy)
            .current_dir(fixture.root())
            .args(args)
            .env("XDG_RUNTIME_DIR", fixture.runtime.path())
            .output()
            .expect("run the copy")
    };
    let theirs = copy_status(&["--json", "daemon", "status"]);
    let theirs: serde_json::Value = serde_json::from_slice(&theirs.stdout).expect("json");
    assert_eq!(
        theirs["data"]["running"], true,
        "the copy's daemon was stopped"
    );
    assert_ne!(theirs["data"]["pid"], status["pid"]);
    assert!(copy_status(&["daemon", "stop"]).status.success());
}

#[test]
fn a_daemon_is_started_on_request_and_serves_that_build() {
    let fixture = Fixture::new(MAIN);
    assert_eq!(fixture.status()["running"], false);
    let first = fixture.run(&["--json", "check"], Ask::Always);
    assert_eq!(first.code, 0, "{}", first.text());
    assert_eq!(fixture.status()["running"], true, "no daemon started");
    assert_eq!(
        fixture.builds(),
        1,
        "the build that started it was not served"
    );
    fixture.same(&["--json", "check"]);
}

#[test]
fn a_running_daemon_serves_by_default() {
    let fixture = Fixture::new(MAIN);
    fixture.start();
    let plain = fixture.run(&["--json", "check"], Ask::Default);
    assert_eq!(plain.code, 0, "{}", plain.text());
    assert_eq!(fixture.builds(), 1, "not served: {}", plain.text());
    let bypassed = fixture.run(&["--json", "check"], Ask::Never);
    assert_eq!(bypassed, plain);
    assert_eq!(fixture.builds(), 1, "`SHIBA_DAEMON=0` was served");
    // A plain `check` starts one when none answers, so the second
    // half of this test is a `build`, which still starts nothing.
    let stopped = fixture.run(&["daemon", "stop"], Ask::Never);
    assert_eq!(stopped.code, 0, "{}", stopped.text());
    let alone = fixture.run(&["--json", "build"], Ask::Default);
    assert_eq!(alone.code, 0, "{}", alone.text());
    assert_eq!(
        fixture.status()["running"],
        false,
        "a plain build started one"
    );
}

#[test]
fn a_dependency_idiom_stays_quiet_when_served() {
    // `W0008` is advice for the package being built.
    let cast = "pub fn narrow(x: i64) -> u8 {\n    return x as u8\n}\n";
    let fixture = Fixture::new(&format!(
        "{cast}\nfn main() {{\n    println(\"{{}}\", dep::narrow(narrow(7) as i64))\n    return\n}}\n"
    ));
    let dep = fixture.root().join("dep");
    fs::create_dir_all(dep.join("src")).expect("dep src");
    fs::write(
        dep.join("shiba.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
    )
    .expect("dep manifest");
    fs::write(dep.join("src/lib.shiba"), cast).expect("dep lib");
    let manifest = fixture.root().join("shiba.toml");
    let mut text = fs::read_to_string(&manifest).expect("manifest");
    text.push_str("\n[dependencies]\ndep = { path = \"dep\" }\n");
    fs::write(&manifest, text).expect("manifest");
    fixture.start();
    let built = fixture.same(&["build", "--diag", "json"]);
    assert_eq!(built.code, 0, "{}", built.text());
    let out = String::from_utf8_lossy(&built.stdout);
    assert!(out.contains("as_truncating"), "{}", built.text());
    assert!(!out.contains("/dep/src/"), "{}", built.text());
}

#[test]
fn a_served_check_drops_accepted_spellings() {
    // `W0006` and `assign_op` are silent; `as_truncating` is not.
    let fixture = Fixture::new(
        "fn main() {\n    println!(\"x\");\n    let mut x = 1\n    x = x + 1\n    \
         let n: i64 = 300\n    println(\"{x} {}\", n as u8)\n}\n",
    );
    fixture.start();
    let checked = fixture.same(&["--json", "check"]);
    let json = checked.json();
    let codes: Vec<&str> = json["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .filter_map(|diag| diag["idiom"].as_str().or(diag["spelling"].as_str()))
        .collect();
    assert_eq!(codes, ["as_truncating"], "{}", checked.text());
    assert!(json["data"]["accepted"].as_u64().unwrap_or(0) >= 2);
    let shown = fixture.same(&["--json", "--canonical", "check"]);
    let shown = String::from_utf8_lossy(&shown.stdout).into_owned();
    assert!(shown.contains("\"assign_op\""), "{shown}");
    assert!(shown.contains("\"W0006\""), "{shown}");
}

#[test]
fn a_served_check_honours_only() {
    // Errors outside `--only` are not reported.
    let fixture = Fixture::new("fn main() {\n    let a: i32 = \"a\"\n}\n");
    fixture.write("util.shiba", "pub fn bad() {\n    let b: i32 = \"b\"\n}\n");
    fixture.start();
    let checked = fixture.same(&["--json", "check", "--only", "src/util"]);
    let text = String::from_utf8_lossy(&checked.stdout).into_owned();
    assert!(text.contains("util.shiba"), "{text}");
    assert!(!text.contains("main.shiba"), "{text}");
}

#[test]
fn a_served_check_keeps_its_test_pass() {
    // `check` runs the program's pass and then the test pass; a daemon
    // keeps one resident for each, so neither loses the other's and a
    // test-only error is found, and fixed, without a restart.
    let body = |ret: &str| {
        format!(
            "pub fn f() -> i32 {{\n    {ret}\n}}\n\n#[test]\nfn t() {{\n    let x: i32 = f()\n    assert(x > 0, \"x\")\n}}\n"
        )
    };
    let fixture = Fixture::library(&body("1"));
    fixture.start();
    let pid = fixture.status()["pid"].clone();
    let cold = fixture.same(&["check"]);
    assert_eq!(cold.code, 0, "{}", cold.text());

    // (a) An error only the test pass sees.
    fixture.write("lib.shiba", &body("1").replace("x: i32", "x: String"));
    let broken = fixture.same(&["check"]);
    assert_ne!(broken.code, 0, "{}", broken.text());
    assert!(broken.text().contains("String"), "{}", broken.text());

    // (b) Fixed, it is clean.
    fixture.write("lib.shiba", &body("1"));
    let fixed = fixture.same(&["check"]);
    assert_eq!(fixed.code, 0, "{}", fixed.text());

    // (c) A signature edit that breaks only the test.
    fixture.write(
        "lib.shiba",
        &body("1").replace("pub fn f() -> i32", "pub fn f() -> String"),
    );
    let changed = fixture.same(&["check"]);
    assert_ne!(changed.code, 0, "{}", changed.text());

    assert_eq!(fixture.status()["pid"], pid, "the daemon restarted");
}

#[test]
fn a_served_check_of_a_script_file_checks_the_script() {
    // A script outside the package is not a file of the package.
    let fixture = Fixture::new("fn main() {}\n");
    let other = tempfile::tempdir().expect("tempdir");
    let script = other.path().join("s.shiba");
    fs::write(&script, "fn main() {\n    let a: i32 = \"a\"\n}\n").expect("script");
    fixture.start();
    let path = script.display().to_string();
    let served = fixture.run(&["--json", "check", &path], Ask::Always);
    let local = fixture.run(&["--json", "check", &path], Ask::Never);
    assert_eq!(served.code, local.code, "{}", served.text());
    assert_ne!(served.code, 0, "{}", served.text());
    assert!(served.text().contains("s.shiba"), "{}", served.text());
}

/// Case 1 through the daemon. `a::S`'s field changes from `&'a str`
/// to `Cell<&'a str>`, so `S` stops being covariant, and the served second
/// check must report `b`'s use of that covariance rather than reuse the first
/// check's verdict.
#[test]
fn a_served_check_sees_a_dependency_edit_that_makes_a_type_invariant() {
    let main = "use a::S\n\nfn shorten<'x>(s: S<'static>) -> S<'x> {\n    s\n}\n\nfn main() {\n    let s = a::make(\"x\")\n    let t = shorten(s)\n    println(\"{}\", t.text.len())\n}\n";
    let fixture = Fixture::new(main);
    let dep = fixture.root().join("a");
    fs::create_dir_all(dep.join("src")).expect("dep src");
    fs::write(
        dep.join("shiba.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n",
    )
    .expect("dep manifest");
    let covariant = "pub struct S<'a> { pub text: &'a str }\n\npub fn make<'a>(text: &'a str) -> S<'a> {\n    S { text: text }\n}\n";
    fs::write(dep.join("src/lib.shiba"), covariant).expect("dep lib");
    let manifest = fixture.root().join("shiba.toml");
    let mut text = fs::read_to_string(&manifest).expect("manifest");
    text.push_str("\n[dependencies]\na = { path = \"a\" }\n");
    fs::write(&manifest, text).expect("manifest");

    fixture.start();
    let first = fixture.run(&["--json", "check"], Ask::Always);
    assert_eq!(
        first.code,
        0,
        "the first check should be clean: {}",
        first.text()
    );

    let invariant = "use std::cell::Cell\n\npub struct S<'a> { pub text: Cell<&'a str> }\n\npub fn make<'a>(text: &'a str) -> S<'a> {\n    S { text: Cell::new(text) }\n}\n";
    fs::write(dep.join("src/lib.shiba"), invariant).expect("edit dep");
    let second = fixture.run(&["--json", "check"], Ask::Always);
    assert_ne!(
        second.code,
        0,
        "the served check is stale: `S` became invariant: {}",
        second.text()
    );
    assert!(
        second.text().contains("E0805"),
        "the served check did not report the coercion: {}",
        second.text()
    );
}
/// A plain `check` with no daemon running starts one, and the
/// daemon serves it.
#[test]
fn a_plain_check_starts_a_daemon() {
    let fixture = Fixture::new(MAIN);
    assert_eq!(fixture.status()["running"], false, "a daemon already ran");
    let plain = fixture.run(&["--json", "check"], Ask::Default);
    assert_eq!(plain.code, 0, "{}", plain.text());
    assert_eq!(
        fixture.status()["running"],
        true,
        "a plain `check` started no daemon"
    );
    assert_eq!(
        fixture.builds(),
        1,
        "the check was not served: {}",
        plain.text()
    );
}

/// A plain `build` still starts none. The default loop is
/// `check`'s; a `build` waits for one that answers.
#[test]
fn a_plain_build_starts_no_daemon() {
    let fixture = Fixture::new(MAIN);
    let built = fixture.run(&["--json", "build"], Ask::Default);
    assert_eq!(built.code, 0, "{}", built.text());
    assert_eq!(
        fixture.status()["running"],
        false,
        "a plain `build` started one"
    );
}

/// `SHIBA_DAEMON=0` and `--no-daemon` still compile in-process and
/// start none, and the flag alone beats `check`'s new default.
#[test]
fn no_daemon_still_compiles_in_process_and_starts_none() {
    let fixture = Fixture::new(MAIN);
    // `SHIBA_DAEMON=0`, with and without the flag.
    for args in [
        &["--json", "check"][..],
        &["--json", "check", "--no-daemon"],
    ] {
        let run = fixture.run(args, Ask::Never);
        assert_eq!(run.code, 0, "{args:?}: {}", run.text());
        assert_eq!(
            fixture.status()["running"],
            false,
            "{args:?} started a daemon"
        );
    }
    // The flag alone, with no variable at all: `check`'s default is `Start`,
    // so this is the case that would start one if the flag did not win.
    let flagged = fixture.run(&["--json", "check", "--no-daemon"], Ask::Default);
    assert_eq!(flagged.code, 0, "{}", flagged.text());
    assert_eq!(
        fixture.status()["running"],
        false,
        "`--no-daemon` did not beat `check`'s default"
    );
}

/// Every fallback the README lists still compiles in-process and
/// starts nothing, even though `check`'s default is `Mode::Start`.
#[test]
fn a_check_that_cannot_be_served_starts_no_daemon() {
    let fixture = Fixture::new(MAIN);
    // `SHIBA_TIMINGS` would print the daemon's stderr, not the client's.
    let mut timed = fixture.command(&["--json", "check"], Ask::Default);
    let timed = timed
        .env("SHIBA_TIMINGS", "1")
        .output()
        .expect("run shibac");
    assert_eq!(
        timed.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&timed.stderr)
    );
    assert_eq!(
        fixture.status()["running"],
        false,
        "`SHIBA_TIMINGS` started a daemon"
    );
    // `--sanitize` sets process environment, which a daemon cannot reproduce.
    let sanitized = fixture.run(&["--json", "check", "--sanitize"], Ask::Default);
    assert_eq!(sanitized.code, 0, "{}", sanitized.text());
    assert_eq!(
        fixture.status()["running"],
        false,
        "`--sanitize` started a daemon"
    );
    // A relative `--std-path` names a directory the daemon would resolve from
    // its own cwd. Whether std is found there is not the point — a daemon must
    // not be started — so the exit code is not asserted.
    let _ = fixture.run(&["--json", "check", "--std-path", "."], Ask::Default);
    assert_eq!(
        fixture.status()["running"],
        false,
        "a relative `--std-path` started a daemon"
    );
    // `--target` builds another platform's code, which the daemon's caches and
    // `target/` layout are not keyed on.
    let targeted = fixture.run(
        &["--json", "check", "--target", "x86_64-unknown-linux-gnu"],
        Ask::Default,
    );
    assert_eq!(
        fixture.status()["running"],
        false,
        "`--target` started a daemon: {}",
        targeted.text()
    );
    // A `SHIBA_*` variable a *running* daemon does not share: it refuses, and
    // the client compiles in-process rather than failing. The daemon was
    // started without the variable, and this client is `Ask::Default` so
    // `forward` really runs — a `SHIBA_DAEMON=0` here would short-circuit it
    // before the environments are ever compared.
    let started = fixture.run(&["--json", "daemon", "start"], Ask::Never);
    assert_eq!(started.code, 0, "{}", started.text());
    let mut differing = fixture.command(&["--json", "check"], Ask::Default);
    let differing = differing
        .env("SHIBA_CHECK_STD", "1")
        .output()
        .expect("run shibac");
    assert_eq!(
        differing.status.code(),
        Some(0),
        "a differing environment did not fall back in-process: {}",
        String::from_utf8_lossy(&differing.stderr)
    );
    // Refused, so it was not served — and the daemon was not this call's to
    // stop, so it still runs.
    assert_eq!(fixture.builds(), 0, "the differing client was served");
    assert_eq!(fixture.status()["running"], true, "the daemon was stopped");
    let stopped = fixture.run(&["daemon", "stop"], Ask::Never);
    assert_eq!(stopped.code, 0, "{}", stopped.text());
}

/// The idle timeout is 600 s by default and `SHIBA_DAEMON_IDLE`
/// overrides it; a daemon set to one second exits inside three.
#[test]
fn the_idle_timeout_is_ten_minutes_and_a_variable_overrides_it() {
    let fixture = Fixture::new(MAIN);
    // The default: a daemon started with `SHIBA_DAEMON_IDLE` unset.
    let mut started = fixture.command(&["--json", "daemon", "start"], Ask::Never);
    let started = started
        .env_remove("SHIBA_DAEMON_IDLE")
        .output()
        .expect("run");
    assert_eq!(
        started.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&started.stdout)
    );
    let mut plain = fixture.command(&["--json", "daemon", "status"], Ask::Never);
    let plain = plain.env_remove("SHIBA_DAEMON_IDLE").output().expect("run");
    let data: serde_json::Value = serde_json::from_slice(&plain.stdout).expect("json");
    assert_eq!(
        data["data"]["idle_timeout_s"].as_f64(),
        Some(600.0),
        "the default idle timeout is not ten minutes: {}",
        String::from_utf8_lossy(&plain.stdout)
    );
    let stopped = fixture.run(&["daemon", "stop"], Ask::Never);
    assert_eq!(stopped.code, 0, "{}", stopped.text());
    // One second: gone within three.
    let mut quick = fixture.command(&["--json", "daemon", "start"], Ask::Never);
    let quick = quick
        .env("SHIBA_DAEMON_IDLE", "1")
        .output()
        .expect("run shibac");
    assert_eq!(
        quick.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&quick.stdout)
    );
    // The pid the start answer named: asking `daemon status` here would reset
    // the one-second idle timer the test is waiting to see expire.
    let answer: serde_json::Value = serde_json::from_slice(&quick.stdout).expect("json");
    let pid = answer["data"]["pid"]
        .as_u64()
        .expect("`daemon start` names its pid");
    let began = std::time::Instant::now();
    while began.elapsed() < std::time::Duration::from_secs(3) {
        let alive = Command::new("ps")
            .args(["-p", &pid.to_string()])
            .output()
            .expect("ps");
        if !alive.status.success() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("a daemon with a one-second idle timeout was still running after 3 s");
}

/// A package whose one test runs until the file `DRAIN_GO` names
/// exists (60 s at most), so a test decides when its request ends.
const WAITING: &str = "use std::time::Duration\n\nfn main() {\n}\n\n#[test]\nfn waits() {\n    let go = std::env::var(\"DRAIN_GO\").unwrap_or_else(|_| \"\".into())\n    let mut n = 0\n    while !std::fs::exists(go.as_str()) && n < 600 {\n        std::thread::sleep(Duration::from_millis(100))\n        n += 1\n    }\n}\n";

impl Fixture {
    /// The `go` file [`WAITING`]'s test waits for.
    fn go(&self) -> PathBuf {
        self.runtime.path().join("go")
    }

    /// `args` through the daemon of the compiler at `exe`, in the background,
    /// with the client's timings on: its stderr says `exchange` only when the
    /// daemon served it.
    fn client(&self, exe: &Path, args: &[&str]) -> std::process::Child {
        self.command_with(exe, args, Ask::Always)
            .env("DRAIN_GO", self.go())
            .env("SHIBA_CLIENT_TIMINGS", "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn a client")
    }

    /// `daemon status --json` of the compiler at `exe`, once `until` holds
    /// for it (60 s at most); a status waits for the build in progress
    /// unless the daemon drains.
    fn status_until(
        &self,
        exe: &Path,
        until: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        self.answer_until(exe, "status", until)
    }

    /// The `ping` answer (through `daemon start`) of the compiler at `exe`,
    /// once `until` holds for it; a ping never waits for a build.
    fn ping_until(
        &self,
        exe: &Path,
        until: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        self.answer_until(exe, "start", until)
    }

    fn answer_until(
        &self,
        exe: &Path,
        op: &str,
        until: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let began = std::time::Instant::now();
        loop {
            let output = self
                .command_with(exe, &["--json", "daemon", op], Ask::Never)
                .output()
                .expect("daemon status");
            let data = serde_json::from_slice::<serde_json::Value>(&output.stdout)
                .map(|answer| answer["data"].clone())
                .unwrap_or_default();
            if until(&data) {
                return data;
            }
            assert!(
                began.elapsed() < std::time::Duration::from_mins(1),
                "status never matched: {data}"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

/// The `ping` answer of the daemon at `socket`, read off the socket, once
/// `until` holds for it: a client of a replaced binary cannot ask through
/// `daemon start`, which would replace the daemon.
fn ping_until(socket: &Path, until: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
    use std::io::{Read, Write};
    let began = std::time::Instant::now();
    loop {
        let mut stream = std::os::unix::net::UnixStream::connect(socket).expect("connect");
        stream
            .write_all(b"{\"protocol\": 2, \"op\": \"ping\"}\n")
            .expect("ask");
        let mut frame = Vec::new();
        stream.read_to_end(&mut frame).expect("answer");
        assert_eq!(frame.first(), Some(&b'j'), "{frame:?}");
        let ping: serde_json::Value = serde_json::from_slice(&frame[5..]).expect("json");
        if until(&ping) {
            return ping;
        }
        assert!(
            began.elapsed() < std::time::Duration::from_mins(1),
            "ping never matched: {ping}"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A background client's run.
fn finished(child: std::process::Child) -> Run {
    let output = child.wait_with_output().expect("client");
    Run {
        code: output.status.code().expect("exited"),
        stdout: output.stdout,
        stderr: output.stderr,
    }
}

/// Whether the daemon answered the run (`SHIBA_CLIENT_TIMINGS`'s `exchange`).
fn served(run: &Run) -> bool {
    String::from_utf8_lossy(&run.stderr)
        .lines()
        .any(|line| line.starts_with("exchange"))
}

fn shibac() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_shibac"))
}

/// A `daemon stop` from one root while another root's request runs
/// lets that request finish and says what it waits for. One that
/// arrives while draining never queues on it; it compiles in-process.
#[test]
fn a_stop_while_another_root_builds_lets_that_build_finish() {
    let first = Fixture::new(WAITING);
    let second = first.beside(MAIN);
    first.start();
    let running = first.client(shibac(), &["test"]);
    let socket = first.ping_until(shibac(), |status| status["busy"] == true)["socket"].clone();
    let socket = PathBuf::from(socket.as_str().expect("socket"));
    let stop = second
        .command(&["daemon", "stop"], Ask::Never)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("daemon stop");
    let draining = ping_until(&socket, |ping| ping["draining"].is_string());
    assert_eq!(draining["pending"], 1, "{draining}");
    // A drain shows in `daemon status`, which answers at once while it lasts.
    let status = first.status_until(shibac(), |status| status["draining"] == "stopped");
    assert_eq!(status["busy"], true, "{status}");
    let late = finished(second.client(shibac(), &["--json", "check"]));
    assert_eq!(late.code, 0, "{}", late.text());
    assert!(!served(&late), "a draining daemon served: {}", late.text());
    assert!(
        late.text().contains("is stopping; running without it"),
        "{}",
        late.text()
    );
    // A start waits out the drain, then starts another daemon.
    let start = second
        .command(&["--json", "daemon", "start"], Ask::Never)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("daemon start");
    fs::write(first.go(), "").expect("go");
    let run = finished(running);
    assert_eq!(run.code, 0, "{}", run.text());
    assert!(served(&run), "not served: {}", run.text());
    let stop = finished(stop);
    assert_eq!(stop.code, 0, "{}", stop.text());
    assert!(
        stop.text()
            .contains("stopping after its running request (0 queued refused)"),
        "{}",
        stop.text()
    );
    let start = finished(start);
    assert_eq!(start.code, 0, "{}", start.text());
    let started = &start.json()["data"];
    assert_eq!(started["running"], true, "{}", start.text());
    assert_eq!(
        started["draining"],
        serde_json::Value::Null,
        "{}",
        start.text()
    );
    assert_ne!(started["pid"], draining["pid"], "{}", start.text());
}

/// A daemon on its way out holds the lock for a moment after its socket stops
/// answering: a start then waits for the lock, not for that daemon.
#[test]
fn a_start_outlives_a_daemon_that_is_exiting() {
    let fixture = Fixture::new(MAIN);
    fixture.start();
    let running = fixture.ping_until(shibac(), |status| status["pid"].is_number());
    let socket = PathBuf::from(running["socket"].as_str().expect("socket"));
    let stop = fixture
        .command(&["daemon", "stop"], Ask::Never)
        .output()
        .expect("daemon stop");
    assert!(stop.status.success(), "{stop:?}");
    let held = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(socket.with_extension("lock"))
        .expect("lock file");
    let began = std::time::Instant::now();
    // SAFETY: `held` is an open descriptor for the call's duration.
    while unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        assert!(began.elapsed().as_secs() < 60, "the daemon kept its lock");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let start = fixture
        .command(&["--json", "daemon", "start"], Ask::Never)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("daemon start");
    std::thread::sleep(std::time::Duration::from_secs(1));
    drop(held);
    let start = finished(start);
    assert_eq!(start.code, 0, "{}", start.text());
    assert_eq!(start.json()["data"]["running"], true, "{}", start.text());
}

/// A stop refuses the requests of two roots queued behind a running
/// one at once (their clients compile in-process); the running one finishes,
/// served, and the daemon exits after it.
#[test]
fn a_stop_refuses_the_queued_requests_and_lets_the_running_one_finish() {
    let first = Fixture::new(WAITING);
    let second = first.beside(MAIN);
    first.start();
    let mut clients = vec![first.client(shibac(), &["test"])];
    let socket = first.ping_until(shibac(), |status| status["busy"] == true)["socket"].clone();
    let socket = PathBuf::from(socket.as_str().expect("socket"));
    clients.push(second.client(shibac(), &["--json", "check"]));
    first.ping_until(shibac(), |status| status["pending"] == 2);
    clients.push(first.client(shibac(), &["--json", "check"]));
    first.ping_until(shibac(), |status| status["pending"] == 3);
    let stop = second
        .command(&["daemon", "stop"], Ask::Never)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("daemon stop");
    ping_until(&socket, |ping| ping["draining"].is_string());
    let running = clients.remove(0);
    // Before `go`: the queued do not wait for the running request.
    for client in clients {
        let run = finished(client);
        assert_eq!(run.code, 0, "{}", run.text());
        assert!(!served(&run), "a draining daemon served: {}", run.text());
    }
    assert_eq!(ping_until(&socket, |_| true)["pending"], 1);
    fs::write(first.go(), "").expect("go");
    let run = finished(running);
    assert_eq!(run.code, 0, "{}", run.text());
    assert!(served(&run), "not served: {}", run.text());
    let stop = finished(stop);
    assert_eq!(stop.code, 0, "{}", stop.text());
    assert!(
        stop.text()
            .contains("stopping after its running request (2 queued refused)"),
        "{}",
        stop.text()
    );
    assert_eq!(first.status()["running"], false);
}

/// A request that works for longer than the stall limit without a word is
/// still served: the daemon has said that it began.
#[test]
fn a_long_silent_request_is_not_taken_for_a_stall() {
    let fixture = Fixture::new(WAITING);
    let client = fixture
        .command_with(shibac(), &["test"], Ask::Always)
        .env("DRAIN_GO", fixture.go())
        .env("SHIBA_CLIENT_TIMINGS", "1")
        .env("SHIBA_DAEMON_STALL_S", "3")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn a client");
    fixture.ping_until(shibac(), |status| status["busy"] == true);
    std::thread::sleep(std::time::Duration::from_secs(4));
    fs::write(fixture.go(), "").expect("go");
    let run = finished(client);
    assert_eq!(run.code, 0, "{}", run.text());
    assert!(served(&run), "not served: {}", run.text());
}

/// The compiler binary replaced mid-request (as
/// `scripts/install.sh` does, by a rename): the running request finishes, served;
/// the queued one is refused and compiles in-process; the new binary's
/// requests go to a daemon of its own; the old daemon exits after the running
/// request.
#[test]
fn a_binary_swap_mid_request_refuses_the_queue_and_starts_a_new_daemon() {
    let first = Fixture::new(WAITING);
    let second = first.beside(MAIN);
    let copy = first.runtime.path().join("shibac-copy");
    crate::copy_executable(shibac(), &copy);
    let running = first.client(&copy, &["test"]);
    let old = first.ping_until(&copy, |status| status["busy"] == true);
    let queued = second.client(&copy, &["--json", "check"]);
    first.ping_until(&copy, |status| status["pending"] == 2);
    let new = first.runtime.path().join("shibac-new");
    crate::copy_executable(shibac(), &new);
    fs::rename(&new, &copy).expect("swap the binary");
    let socket = PathBuf::from(old["socket"].as_str().expect("socket"));
    let draining = ping_until(&socket, |ping| ping["draining"].is_string());
    assert_eq!(draining["pid"], old["pid"], "{draining}");
    let queued = finished(queued);
    assert_eq!(queued.code, 0, "{}", queued.text());
    assert!(!served(&queued), "a stale daemon served: {}", queued.text());
    let fresh = finished(second.client(&copy, &["--json", "check"]));
    assert_eq!(fresh.code, 0, "{}", fresh.text());
    assert!(served(&fresh), "not served: {}", fresh.text());
    let status = first.status_until(&copy, |status| status["running"] == true);
    assert_ne!(status["pid"], old["pid"], "{status}");
    assert_ne!(status["socket"], old["socket"], "{status}");
    fs::write(first.go(), "").expect("go");
    let run = finished(running);
    assert_eq!(run.code, 0, "{}", run.text());
    assert!(served(&run), "not served: {}", run.text());
    let began = std::time::Instant::now();
    while socket.exists() {
        assert!(
            began.elapsed() < std::time::Duration::from_mins(1),
            "the old daemon never exited"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let _ = first
        .command_with(&copy, &["daemon", "stop"], Ask::Never)
        .output();
}

/// A drain is bounded: past `SHIBA_DAEMON_DRAIN_S` the daemon exits
/// with its request still running, and that request's client compiles
/// in-process instead of waiting on it.
#[test]
fn a_drain_exits_at_its_deadline_with_a_request_still_running() {
    let fixture = Fixture::new(WAITING);
    let started = fixture
        .command(&["--json", "daemon", "start"], Ask::Never)
        .env("SHIBA_DAEMON_DRAIN_S", "2")
        .output()
        .expect("daemon start");
    assert!(started.status.success());
    let running = fixture.client(shibac(), &["test"]);
    let busy = fixture.ping_until(shibac(), |status| status["busy"] == true);
    let socket = PathBuf::from(busy["socket"].as_str().expect("socket"));
    let began = std::time::Instant::now();
    let stop = fixture.run(&["daemon", "stop"], Ask::Never);
    assert_eq!(stop.code, 0, "{}", stop.text());
    assert!(
        stop.text().contains("stopped the daemon"),
        "{}",
        stop.text()
    );
    assert!(
        began.elapsed() < std::time::Duration::from_secs(30),
        "{:?}",
        began.elapsed()
    );
    // The client that lost its daemon may have started the next one by now.
    if socket.exists() {
        let next = fixture.ping_until(shibac(), |status| status["pid"].is_number());
        assert_ne!(next["pid"], busy["pid"], "{next}");
    }
    fs::write(fixture.go(), "").expect("go");
    let run = finished(running);
    assert_eq!(run.code, 0, "{}", run.text());
    assert!(!served(&run), "{}", run.text());
}

/// A starting daemon removes the lock files of daemons gone (each
/// build leaves one), never one held by another process or one beside a
/// socket that answers.
#[test]
fn a_starting_daemon_sweeps_dead_lock_files() {
    let fixture = Fixture::new(MAIN);
    let dir = fixture.runtime.path().join("shiba");
    fs::create_dir(&dir).expect("runtime dir");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod");
    let lock = |name: &str| dir.join(format!("daemon-{name}.lock"));
    for name in ["dead1", "dead2", "held", "live"] {
        fs::write(lock(name), "").expect("lock file");
    }
    // An old-style lock, named by its root's hash alone.
    let old = dir.join("00089824db2ddd0e.lock");
    fs::write(&old, "").expect("old lock");
    fs::write(dir.join("other.lock"), "").expect("other file");
    let held = fs::File::open(lock("held")).expect("open");
    // SAFETY: an open descriptor, for the call's duration.
    assert_eq!(
        unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let _live = std::os::unix::net::UnixListener::bind(dir.join("daemon-live.sock")).expect("bind");
    fixture.start();
    assert!(!lock("dead1").exists() && !lock("dead2").exists());
    assert!(!old.exists(), "an old-style lock stayed");
    assert!(lock("held").exists(), "a held lock was removed");
    assert!(lock("live").exists(), "a live socket's lock was removed");
    assert!(dir.join("other.lock").exists());
    let own = PathBuf::from(fixture.status()["socket"].as_str().expect("socket"));
    assert!(own.with_extension("lock").exists());
    drop(held);
}

/// `status` and `stop` give up on a wedged daemon soon, naming it.
#[test]
fn status_and_stop_name_a_wedged_daemon() {
    let fixture = Fixture::new(MAIN);
    fixture.start();
    let pid = i32::try_from(fixture.status()["pid"].as_u64().expect("pid")).expect("pid");
    // SAFETY: the daemon this test started.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
    let runs: Vec<(Run, std::time::Duration)> = ["status", "stop"]
        .iter()
        .map(|op| {
            let start = std::time::Instant::now();
            let run = fixture.run(&["daemon", op], Ask::Never);
            (run, start.elapsed())
        })
        .collect();
    // SAFETY: as above.
    unsafe { libc::kill(pid, libc::SIGCONT) };
    for (run, took) in runs {
        assert!(took.as_secs() < 30, "{took:?}: {}", run.text());
        assert_ne!(run.code, 0, "{}", run.text());
        assert!(run.text().contains(&format!("pid {pid}")), "{}", run.text());
    }
}

/// Features that turn an optional dependency on and off, by the command line and by the
/// manifest, are seen by a daemon that keeps the last build.
#[test]
fn a_daemon_follows_optional_dependencies() {
    let main = |line: &str| format!("fn main() {{\n    {line}\n    println(\"end\")\n}}\n");
    let fixture = Fixture::new(&main("#[cfg(feature = \"extra\")]\n    extra::say()"));
    let extra = fixture.root().join("extra");
    fs::create_dir_all(extra.join("src")).expect("mkdir");
    fs::write(
        extra.join("shiba.toml"),
        "[package]\nname = \"extra\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::write(
        extra.join("src/lib.shiba"),
        "pub fn say() {\n    println(\"extra\")\n}\n",
    )
    .expect("lib");
    let app = |more: &str| {
        let text = format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n\
             extra = {{ path = \"extra\", optional = true }}\n{more}"
        );
        fs::write(fixture.root().join("shiba.toml"), text).expect("manifest");
    };
    let says = |args: &[&str], wanted: &str| {
        let run = fixture.same(args);
        assert_eq!(run.code, 0, "{}", run.text());
        let out = Command::new(fixture.exe())
            .output()
            .expect("run the program");
        assert_eq!(String::from_utf8_lossy(&out.stdout), wanted, "{args:?}");
    };
    app("");
    fixture.start();
    for _ in 0..2 {
        says(&["build"], "end\n");
        says(&["build", "--features", "extra"], "extra\nend\n");
        says(&["build"], "end\n");
        app("\n[features]\ndefault = [\"extra\"]\n");
        says(&["build"], "extra\nend\n");
        app("");
    }
    says(&["build"], "end\n");
    fixture.write("main.shiba", &main("extra::say()"));
    let run = fixture.same(&["check"]);
    assert_eq!(run.code, 1, "{}", run.text());
    let wanted = "the feature `extra` turns it on";
    assert!(run.text().contains(wanted), "{}", run.text());
    let run = fixture.same(&["check", "--features", "extra"]);
    assert_eq!(run.code, 0, "{}", run.text());
}
