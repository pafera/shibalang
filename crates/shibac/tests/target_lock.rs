//! Two commands in one build directory at once.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A package whose code and tests differ by the feature `extra`.
fn package(dir: &Path, tests: &str) {
    fs::create_dir_all(dir.join("src")).expect("src");
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[features]\nextra = []\n";
    fs::write(dir.join("shiba.toml"), manifest).expect("manifest");
    fs::write(dir.join("src/main.shiba"), "fn main() {}\n").expect("main");
    fs::write(dir.join("src/tests.shiba"), tests).expect("tests");
}

fn shibac(dir: &Path, args: &[&str]) -> Command {
    let mut command = crate::shibac_build_cmd();
    command
        .current_dir(dir)
        .args(args)
        .env("SHIBA_DAEMON", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn passes(child: Child, what: &str) -> String {
    let output = child.wait_with_output().expect("shibac ends");
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{what}: {text}");
    text
}

#[test]
fn two_builds_with_other_features_at_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    for round in 0..6 {
        let mut tests = String::new();
        for at in 0..40 {
            tests += &format!(
                "#[cfg(feature = \"extra\")]\nfn f{at}() -> i64 {{ {round} + {at} }}\n\
                 #[cfg(not(feature = \"extra\"))]\nfn f{at}() -> i64 {{ {at} - {round} }}\n\
                 #[test]\nfn t{at}() {{ assert(f{at}() >= {at} - {round}) }}\n"
            );
        }
        package(dir.path(), &tests);
        let plain = shibac(dir.path(), &["test"]).spawn().expect("plain");
        let extra = (shibac(dir.path(), &["test", "--features", "extra"]).spawn()).expect("extra");
        for (child, what) in [(plain, "plain"), (extra, "extra")] {
            let text = passes(child, what);
            assert!(text.contains("40 passed"), "{what}: {text}");
        }
    }
}

/// The running tests keep their program, and the build does not wait for them.
#[test]
fn a_build_while_the_tests_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    package(
        dir.path(),
        "use std::fs\n\n#[test]\nfn waits() {\n    fs::write(\"started\", \"\").unwrap()\n    \
         while !fs::exists(\"go\") {\n        \
         std::thread::sleep(std::time::Duration::from_millis(5))\n    }\n    \
         assert(!cfg(feature = \"extra\"))\n}\n\n\
         #[cfg(feature = \"extra\")]\n#[test]\nfn more() {}\n",
    );
    let first = shibac(dir.path(), &["test"]).spawn().expect("first");
    let start = Instant::now();
    while !dir.path().join("started").exists() {
        assert!(start.elapsed() < Duration::from_mins(2), "no test began");
        std::thread::sleep(Duration::from_millis(5));
    }
    let args = ["test", "--features", "extra", "more"];
    let text = passes(shibac(dir.path(), &args).spawn().expect("second"), "second");
    assert!(text.contains("1 passed"), "{text}");
    fs::write(dir.path().join("go"), "").expect("go");
    let text = passes(first, "first");
    assert!(text.contains("1 passed"), "{text}");
    let left: Vec<_> = fs::read_dir(dir.path().join("target/shiba/debug/.tests"))
        .expect("tests")
        .map(|entry| entry.expect("entry").file_name())
        .filter(|name| name.to_string_lossy().contains("run-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// `shibac` with `args` in `dir`, whose build directory another process holds, says
/// that it waits, and ends well once it may go on.
fn waits(dir: &Path, args: &[&str]) {
    let lock = held(dir);
    let mut child = shibac(dir, args).spawn().expect("shibac");
    let mut line = String::new();
    BufReader::new(child.stderr.take().expect("stderr"))
        .read_line(&mut line)
        .expect("a line");
    assert!(line.contains("waiting for another build in `"), "{line}");
    assert!(child.try_wait().expect("status").is_none(), "it went ahead");
    lock.unlock().expect("given back");
    passes(child, "after the wait");
}

fn held(dir: &Path) -> fs::File {
    fs::create_dir_all(dir.join("target/shiba")).expect("target");
    let lock = fs::File::create(dir.join("target/shiba/debug.lock")).expect("lock");
    lock.lock().expect("held");
    lock
}

#[test]
fn a_build_waits_for_another_and_says_so() {
    let dir = tempfile::tempdir().expect("tempdir");
    package(dir.path(), "");
    waits(dir.path(), &["build"]);
}

/// A check deletes nothing; but a script runs in one place.
#[test]
fn a_check_waits_only_where_a_script_runs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (app, dep) = (dir.path().join("app"), dir.path().join("dep"));
    package(&app, "");
    fs::create_dir_all(dep.join("src")).expect("dep");
    let manifest = "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n";
    fs::write(dep.join("shiba.toml"), manifest).expect("dep manifest");
    fs::write(
        dep.join("src/lib.shiba"),
        "pub fn one() -> i32 {\n    1\n}\n",
    )
    .expect("dep lib");
    let manifest = fs::read_to_string(app.join("shiba.toml")).expect("manifest")
        + "\n[dependencies]\ndep = { path = \"../dep\" }\n";
    fs::write(app.join("shiba.toml"), manifest).expect("manifest");
    let lock = held(&app);
    passes(shibac(&app, &["check"]).spawn().expect("check"), "check");
    drop(lock);
    fs::write(app.join("build.shiba"), "fn main() {}\n").expect("script");
    waits(&app, &["check"]);
}

/// Each program of a package has tests of its own, and stays in place in a build.
#[test]
fn programs_of_one_package() {
    let dir = tempfile::tempdir().expect("tempdir");
    package(dir.path(), "#[test]\nfn own() {}\n");
    let manifest = fs::read_to_string(dir.path().join("shiba.toml")).expect("manifest")
        + "\n[[bin]]\nname = \"two\"\npath = \"src/bin/two.shiba\"\n";
    fs::write(dir.path().join("shiba.toml"), manifest).expect("manifest");
    fs::create_dir_all(dir.path().join("src/bin")).expect("bin");
    let two = "fn main() {}\n\n#[test]\nfn second() {}\n";
    fs::write(dir.path().join("src/bin/two.shiba"), two).expect("two");
    let text = passes(shibac(dir.path(), &["test"]).spawn().expect("test"), "test");
    assert!(text.contains("2 passed"), "{text}");
    passes(
        shibac(dir.path(), &["build"]).spawn().expect("build"),
        "build",
    );
    let name = format!("target/shiba/debug/two{}", std::env::consts::EXE_SUFFIX);
    let program = dir.path().join(name);
    let mut again = shibac(dir.path(), &["build"]).spawn().expect("again");
    while again.try_wait().expect("status").is_none() {
        assert!(program.exists(), "a build took the program away");
    }
    passes(again, "again");
}
