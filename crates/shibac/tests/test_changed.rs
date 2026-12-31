//! `shibac test --changed` (SPEC §13): only the tests an edit can reach.

use std::fs;
use std::path::Path;
use std::process::Command;

const MAIN: &str = r#"fn helper(x: i32) -> i32 {
    return x + 1
}

fn leaf_a(x: i32) -> i32 {
    return helper(x) * 2
}

fn leaf_b(x: i32) -> i32 {
    return helper(x) * 3
}

fn alone() -> i32 {
    return 7
}

fn spare(x: i32) -> i32 {
    return x
}

fn text() -> &'static str {
    return include_str("note.txt")
}

fn main() {
    println("{}", leaf_a(1) + leaf_b(1) + alone() + spare(0))
}

#[test]
fn a() {
    assert_eq(leaf_a(1), 4)
}

#[test]
fn b() {
    assert_eq(leaf_b(1), 6)
}

#[test]
fn c() {
    assert_eq(alone(), 7)
}

#[test]
fn reads() {
    assert(text().len() > 0, "empty")
}
"#;

/// A package with four tests, built and passed once.
fn package() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(dir.path().join("src/main.shiba"), MAIN).expect("main");
    fs::write(dir.path().join("src/note.txt"), "one\n").expect("note");
    let (code, ran, skipped) = test(dir.path(), &[]);
    assert_eq!((code, ran.len(), skipped), (0, 4, 0));
    dir
}

/// Run `shibac test --json`: the exit code, the tests that ran and the
/// skipped count.
fn test(dir: &Path, flags: &[&str]) -> (i32, Vec<String>, u64) {
    test_with(crate::shibac_cmd(), dir, flags)
}

/// [`test`] run by `command`.
fn test_with(mut command: Command, dir: &Path, flags: &[&str]) -> (i32, Vec<String>, u64) {
    let output = command
        .current_dir(dir)
        .args(["test", "--json", "--no-daemon"])
        .args(flags)
        .output()
        .expect("run shibac");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let value: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|why| panic!("{why}: {stdout}{}", String::from_utf8_lossy(&output.stderr)));
    let data = &value["data"];
    let ran: Vec<String> = data["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter(|event| event["status"] != "running")
        .map(|event| event["name"].as_str().expect("name").to_string())
        .collect();
    assert_eq!(
        data["selected"].as_u64(),
        Some(ran.len() as u64),
        "{stdout}"
    );
    let skipped = data["skipped"].as_u64().expect("skipped");
    (output.status.code().expect("exit"), ran, skipped)
}

fn edit(dir: &Path, from: &str, to: &str) {
    let path = dir.join("src/main.shiba");
    let text = fs::read_to_string(&path).expect("read");
    assert!(text.contains(from), "{from}");
    fs::write(path, text.replacen(from, to, 1)).expect("write");
}

#[test]
fn nothing_changed_selects_nothing_and_no_flag_runs_everything() {
    let dir = package();
    assert_eq!(test(dir.path(), &["--changed"]), (0, vec![], 4));
    let (code, ran, skipped) = test(dir.path(), &[]);
    assert_eq!((code, ran.len(), skipped), (0, 4, 0));
}

/// What a test reaches may have no key of its own: a trait and a static of std, and a constructor
/// that is passed as a function.
#[test]
fn what_has_no_body_selects_nothing() {
    let dir = package();
    let main = "use std::fmt::Display

enum Unit {
    Cm(i64)
}

fn unit() -> i64 {
    match Some(4i64).map(Unit::Cm) {
        Some(Unit::Cm(n)) => n
        None => 0
    }
}

fn main() {
    println(\"{}\", unit())
}

#[test]
fn shown() {
    let n: Box<dyn Display> = Box::new(4)
    assert_eq(n.to_string(), \"4\")
}

#[test]
fn made() {
    assert_eq(unit(), 4)
}
";
    fs::write(dir.path().join("src/main.shiba"), main).expect("main");
    let (code, ran, _) = test(dir.path(), &[]);
    assert_eq!((code, ran.len()), (0, 2), "{ran:?}");
    let mut again = crate::shibac_cmd();
    again.env("SHIBA_REPLAY", "0");
    let (code, ran, skipped) = test_with(again, dir.path(), &["--changed"]);
    assert_eq!((code, ran, skipped), (0, vec![], 2));
}

/// A symlink to the same `shibac`, with a timings variable, is the
/// same compiler: nothing is rebuilt or run again.
#[test]
#[cfg(unix)] // a symlink needs Developer Mode on Windows
fn a_symlinked_compiler_with_timings_selects_nothing() {
    let dir = package();
    let bin = tempfile::tempdir().expect("tempdir");
    let link = bin.path().join("shibac");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_shibac"), &link).expect("symlink");
    for var in ["SHIBA_TIMINGS", "SHIBA_TIME_PASSES", "SHIBA_POOL_TIMES"] {
        let mut command = Command::new(&link);
        command.env(var, "1");
        assert_eq!(
            test_with(command, dir.path(), &["--changed"]),
            (0, vec![], 4),
            "{var}"
        );
    }
}

/// A run with nothing changed replays the test build's record, what
/// each test reached included, instead of compiling.
#[test]
fn nothing_changed_replays_the_test_build() {
    let dir = package();
    let output = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(["test", "--changed", "--no-daemon"])
        .env("SHIBA_TIMINGS", "1")
        .output()
        .expect("run shibac");
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The line carries how many files the replay re-read and how
    // many it read only to render a diagnostic, so it is a prefix, not a word.
    assert!(
        stderr.lines().any(|line| line.starts_with("replay")),
        "{stderr}"
    );
    assert!(!stderr.contains("\nmono "), "{stderr}");
    assert_eq!(test(dir.path(), &["--changed"]), (0, vec![], 4));
    edit(dir.path(), "return 7", "return 3 + 4");
    let (code, ran, skipped) = test(dir.path(), &["--changed"]);
    assert_eq!((code, ran, skipped), (0, vec!["app::c".to_string()], 3));
}

#[test]
fn an_edit_one_test_reaches_selects_that_test() {
    let dir = package();
    edit(dir.path(), "return 7", "return 3 + 4");
    let (code, ran, skipped) = test(dir.path(), &["--changed"]);
    assert_eq!((code, ran, skipped), (0, vec!["app::c".to_string()], 3));
    // It passed, so the next run has nothing to do.
    assert_eq!(test(dir.path(), &["--changed"]), (0, vec![], 4));
}

#[test]
fn an_edit_to_a_shared_helper_selects_its_users() {
    let dir = package();
    edit(dir.path(), "return x + 1", "return x + 2 - 1");
    let (code, ran, skipped) = test(dir.path(), &["--changed"]);
    let users = vec!["app::a".to_string(), "app::b".to_string()];
    assert_eq!((code, ran, skipped), (0, users, 2));
}

#[test]
fn a_signature_change_selects_everything() {
    let dir = package();
    // No test reaches `spare`.
    edit(
        dir.path(),
        "fn spare(x: i32) -> i32",
        "fn spare(x: i64) -> i64",
    );
    edit(dir.path(), "spare(0)", "spare(0) as i32");
    let (code, ran, skipped) = test(dir.path(), &["--changed"]);
    assert_eq!((code, ran.len(), skipped), (0, 4, 0));
}

#[test]
fn a_failing_test_stays_selected_until_it_passes() {
    let dir = package();
    edit(dir.path(), "return 7", "return 8");
    let failed = (1, vec!["app::c".to_string()], 3);
    assert_eq!(test(dir.path(), &["--changed"]), failed);
    // Nothing changed, and it is run again.
    assert_eq!(test(dir.path(), &["--changed"]), failed);
    // An edit elsewhere does not drop it.
    edit(dir.path(), "return x + 1", "return x + 2 - 1");
    let (code, ran, skipped) = test(dir.path(), &["--changed"]);
    assert_eq!((code, ran.len(), skipped), (1, 3, 1));
    edit(dir.path(), "return 8", "return 7");
    assert_eq!(
        test(dir.path(), &["--changed"]),
        (0, vec!["app::c".to_string()], 3)
    );
    assert_eq!(test(dir.path(), &["--changed"]), (0, vec![], 4));
}

#[test]
fn an_included_file_selects_the_test_that_reads_it() {
    let dir = package();
    fs::write(dir.path().join("src/note.txt"), "two\n").expect("note");
    let (code, ran, skipped) = test(dir.path(), &["--changed"]);
    // `include_str` is keyed per file, so every body of the file is new.
    assert_eq!(code, 0);
    assert!(ran.contains(&"app::reads".to_string()), "{ran:?}");
    assert_eq!(ran.len() as u64 + skipped, 4);
}

#[test]
fn a_filtered_run_keeps_the_other_tests_records() {
    let dir = package();
    edit(dir.path(), "return x + 1", "return x + 2 - 1");
    let (code, ran, _) = test(dir.path(), &["--changed", "app::a"]);
    assert_eq!((code, ran), (0, vec!["app::a".to_string()]));
    // `b` was filtered out, not passed.
    let (code, ran, skipped) = test(dir.path(), &["--changed"]);
    assert_eq!((code, ran, skipped), (0, vec!["app::b".to_string()], 3));
}

/// The skipped note sits on the result line, not on `slowest:`.
#[test]
fn the_skipped_note_stays_on_the_result_line() {
    let dir = package();
    edit(
        dir.path(),
        "    assert_eq(leaf_a(1), 4)",
        "    std::thread::sleep(std::time::Duration::from_millis(1050))\n    assert_eq(leaf_a(1), 4)",
    );
    let output = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(["test", "--no-daemon", "--changed"])
        .output()
        .expect("run shibac");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let line = |prefix: &str| {
        stdout
            .lines()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("no {prefix}: {stdout}"))
            .to_string()
    };
    assert!(
        line("test result: ").ends_with("; 3 skipped (unchanged)"),
        "{stdout}"
    );
    assert!(!line("slowest: ").contains("skipped"), "{stdout}");
}

/// Tests are found under the `cfg` they are built with: a test build unwinds
/// in either profile.
#[test]
fn a_test_under_cfg_panic_is_found_as_it_is_built() {
    let dir = package();
    let main = "#[cfg(panic = \"abort\")]\n#[test]\nfn aborts() {}\n\n#[cfg(panic = \"unwind\")]\n#[test]\nfn unwinds() {}\n\nfn main() {}\n";
    fs::write(dir.path().join("src/main.shiba"), main).expect("main");
    let release = "\n[profile.release]\nbackend = \"cranelift\"\n";
    let manifest = dir.path().join("shiba.toml");
    let text = fs::read_to_string(&manifest).expect("manifest");
    fs::write(&manifest, text + release).expect("manifest");
    for flags in [&[][..], &["--release"]] {
        let (code, ran, _) = test(dir.path(), flags);
        assert_eq!(code, 0, "{flags:?}");
        assert!(ran.len() == 1 && ran[0].ends_with("unwinds"), "{ran:?}");
    }
}

/// `package` with a dependency that has the build script `script`.
fn package_with_script(script: &str) -> tempfile::TempDir {
    let dir = package();
    let dep = dir.path().join("dep");
    fs::create_dir_all(dep.join("src")).expect("dep");
    fs::write(
        dep.join("shiba.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
    )
    .expect("dep manifest");
    fs::write(
        dep.join("src/lib.shiba"),
        "pub fn one() -> i32 {\n    1\n}\n",
    )
    .expect("dep");
    fs::write(dep.join("build.shiba"), script).expect("script");
    fs::write(dep.join("named.txt"), "one\n").expect("named");
    let manifest = dir.path().join("shiba.toml");
    let text = fs::read_to_string(&manifest).expect("manifest");
    fs::write(
        &manifest,
        text + "\n[dependencies]\ndep = { path = \"dep\" }\n",
    )
    .expect("manifest");
    let (code, ran, _) = test(dir.path(), crate::build_script_flag());
    assert_eq!((code, ran.len()), (0, 4));
    dir
}

fn changed_with_script(dir: &Path) -> (i32, Vec<String>, u64) {
    let flags = [&["--changed"], crate::build_script_flag()].concat();
    test(dir, &flags)
}

/// A build script of a dependency is an input of every test, as are the files
/// it names; an edit elsewhere still selects only the tests that reach it.
#[test]
fn a_build_script_that_names_its_files_leaves_the_selection() {
    let script = "fn main() {\n    println(\"shiba:rerun-if-changed=build.shiba\")\n    println(\"shiba:rerun-if-changed=named.txt\")\n}\n";
    let dir = package_with_script(script);
    assert_eq!(changed_with_script(dir.path()), (0, vec![], 4));
    edit(dir.path(), "return 7", "return 3 + 4");
    let (code, ran, skipped) = changed_with_script(dir.path());
    assert_eq!((code, ran, skipped), (0, vec!["app::c".to_string()], 3));
    fs::write(dir.path().join("dep/named.txt"), "two\n").expect("named");
    let (code, ran, skipped) = changed_with_script(dir.path());
    assert_eq!((code, ran.len(), skipped), (0, 4, 0));
    assert_eq!(changed_with_script(dir.path()), (0, vec![], 4));
    let edited = script.replace("fn main() {\n", "fn main() {\n    // An edit.\n");
    fs::write(dir.path().join("dep/build.shiba"), edited).expect("script");
    let (code, ran, skipped) = changed_with_script(dir.path());
    assert_eq!((code, ran.len(), skipped), (0, 4, 0));
}

/// A script that names nothing, or a file that is not there, may have read
/// anything, so every test runs.
#[test]
fn a_build_script_that_names_no_file_selects_everything() {
    for script in [
        "fn main() {}\n",
        "fn main() {\n    println(\"shiba:rerun-if-changed=gone.txt\")\n}\n",
    ] {
        let dir = package_with_script(script);
        let (code, ran, skipped) = changed_with_script(dir.path());
        assert_eq!((code, ran.len(), skipped), (0, 4, 0), "{script}");
    }
}

/// Two system libraries that every program links anyway.
const SYSTEM: [&str; 2] = if cfg!(windows) {
    ["ws2_32", "bcrypt"]
} else {
    ["m", "pthread"]
};

const NAMES_ITSELF: &str = "println(\"shiba:rerun-if-changed=build.shiba\")";

/// Every test runs again, though the edit is one that `c` alone reaches.
#[track_caller]
fn selects_everything(dir: &Path) {
    edit(dir, "return 7", "return 3 + 4");
    let (code, ran, skipped) = changed_with_script(dir);
    assert_eq!((code, ran.len(), skipped), (0, 4, 0));
    edit(dir, "return 3 + 4", "return 7");
    let (code, ran, skipped) = changed_with_script(dir);
    assert_eq!((code, ran, skipped), (0, vec!["app::c".to_string()], 3));
}

#[test]
fn a_build_script_of_the_root_package_is_an_input_of_every_test() {
    let dir = package();
    let script = format!(
        "fn main() {{\n    {NAMES_ITSELF}\n    println(\"shiba:rerun-if-changed=named.txt\")\n}}\n"
    );
    fs::write(dir.path().join("named.txt"), "one\n").expect("named");
    for path in ["build.shiba", "named.txt"] {
        let text = if path == "named.txt" {
            "two\n"
        } else {
            &script
        };
        fs::write(dir.path().join(path), text).expect(path);
        selects_everything(dir.path());
        assert_eq!(changed_with_script(dir.path()), (0, vec![], 4));
    }
}

/// Build and pass the tests of `root` while its script, or that of its
/// dependency in `package`, waits: it runs until `edit` is done. It would wait
/// again without the directory this returns.
fn edit_during_the_build(
    root: &Path,
    package: &str,
    named: &str,
    edit: impl Fn(),
) -> tempfile::TempDir {
    // Outside the package, whose folders tell of a new file.
    let signals = tempfile::tempdir().expect("tempdir");
    let go = signals.path().join("go");
    let build = root.join("target/shiba/debug/.tests/.build");
    let script = format!(
        r#"use std::{{env, fs, thread, time}}

fn main() {{
    {NAMES_ITSELF}
    println("shiba:rerun-if-changed={named}")
    let _ = fs::read_to_string("{named}").unwrap()
    fs::write(format("{{}}/ready", env::var("OUT_DIR").unwrap()), "").unwrap()
    for _ in 0..12000 {{
        if fs::metadata("{}").is_ok() {{
            return
        }}
        thread::sleep(time::Duration::from_millis(10))
    }}
    panic("no edit was made")
}}
"#,
        crate::toml_path(&go)
    );
    fs::write(root.join(package).join("build.shiba"), script).expect("script");
    let waits = || {
        let below = fs::read_dir(&build).into_iter().flatten().flatten();
        let mut dirs = below.map(|entry| entry.path()).chain([build.clone()]);
        dirs.any(|dir| dir.join("out/ready").is_file())
    };
    let (code, ran, _) = std::thread::scope(|scope| {
        let done = scope.spawn(|| test(root, crate::build_script_flag()));
        while !waits() && !done.is_finished() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        edit();
        fs::write(&go, "").expect("go");
        done.join().expect("the build")
    });
    assert_eq!((code, ran.len()), (0, 4));
    signals
}

/// The edit is one made after the script read the file and before the program
/// is linked.
#[test]
fn a_file_edited_during_the_build_leaves_no_test_skipped() {
    // `data/in` is a folder that another one, made before the build, replaces.
    for edited in ["data/in/named.txt", "build.shiba", "data/in"] {
        let dir = package();
        let root = dir.path();
        for (dir, text) in [("data/in", "one\n"), ("data/other", "two\n")] {
            fs::create_dir_all(root.join(dir)).expect("mkdir");
            fs::write(root.join(dir).join("named.txt"), text).expect("named");
        }
        let _signals = edit_during_the_build(root, "", "data/in/named.txt", || {
            if edited == "data/in" {
                fs::rename(root.join("data/in"), root.join("data/old")).expect("rename");
                fs::rename(root.join("data/other"), root.join("data/in")).expect("rename");
            } else {
                let text = fs::read_to_string(root.join(edited)).expect("read");
                fs::write(root.join(edited), text + "// An edit.\n").expect("edit");
            }
        });
        let (code, ran, skipped) = changed_with_script(root);
        assert_eq!((code, ran.len(), skipped), (0, 4, 0), "{edited}");
        assert_eq!(changed_with_script(root), (0, vec![], 4), "{edited}");
    }
}

/// What a script prints or writes may come from an input it does not name.
#[test]
fn a_build_script_that_runs_again_with_other_output_selects_everything() {
    let print = "println(\"shiba:link-lib={}\", mode)";
    let write = "std::fs::write(format(\"{}/made.txt\", std::env::var(\"OUT_DIR\").unwrap()), mode).unwrap()";
    for output in [print, write] {
        let script = format!(
            "fn main() {{\n    {NAMES_ITSELF}\n    let mode = std::fs::read_to_string(\"mode.txt\").unwrap_or(String::from(\"{}\"))\n    {output}\n}}\n",
            SYSTEM[0]
        );
        let dir = package_with_script(&script);
        let again = || fs::write(dir.path().join("dep/build.shiba"), &script).expect("script");
        // The same output again.
        again();
        edit(dir.path(), "return 7", "return 3 + 4");
        let (code, ran, skipped) = changed_with_script(dir.path());
        assert_eq!((code, ran, skipped), (0, vec!["app::c".to_string()], 3));
        edit(dir.path(), "return 3 + 4", "return 7");
        changed_with_script(dir.path());
        again();
        fs::write(dir.path().join("dep/mode.txt"), SYSTEM[1]).expect("mode");
        selects_everything(dir.path());
    }
}

/// The name and bytes of a static library `one` whose function `one` returns `value`.
fn library(value: i32) -> (&'static str, Vec<u8>) {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"one\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::write(
        dir.path().join("src/lib.shiba"),
        format!("#[export(name = \"one\")]\npub extern \"c\" fn one() -> i32 {{\n    return {value}\n}}\n"),
    )
    .expect("source");
    let output = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(["build", "--lib-type", "staticlib", "--no-daemon"])
        .output()
        .expect("run shibac");
    assert!(output.status.success(), "{output:?}");
    let name = if cfg!(windows) { "one.lib" } else { "libone.a" };
    let made = dir.path().join("target/shiba/debug").join(name);
    (name, fs::read(made).expect("the library"))
}

/// Assert that a second run, with nothing changed, runs every test.
#[track_caller]
fn has_no_keys(dir: &Path, what: &str) {
    for _ in 0..2 {
        let (code, ran, skipped) = changed_with_script(dir);
        assert_eq!((code, ran.len(), skipped), (0, 4, 0), "{what}");
    }
}

/// `package_with_script` for a script that names itself and has `body` too.
fn package_with_body(body: &str) -> tempfile::TempDir {
    package_with_script(&format!(
        "fn main() {{\n    {NAMES_ITSELF}\n    {body}\n}}\n"
    ))
}

/// Add `entry` to `[dependencies.c]` of the package.
fn add_c_dependency(dir: &Path, entry: &str) {
    fs::write(dir.join("one.h"), "int one(void);\n").expect("header");
    let path = dir.join("shiba.toml");
    let text = fs::read_to_string(&path).expect("manifest");
    let entry = format!("one = {{ header = \"one.h\"{entry} }}");
    fs::write(&path, format!("{text}\n[dependencies.c]\n{entry}\n")).expect("manifest");
}

#[test]
fn a_system_library_leaves_the_selection() {
    let dir = package_with_body(&format!("println(\"shiba:link-lib={}\")", SYSTEM[0]));
    add_c_dependency(dir.path(), &format!(", link = [\"-l{}\"]", SYSTEM[1]));
    let (code, ran, _) = changed_with_script(dir.path());
    assert_eq!((code, ran.len()), (0, 4));
    assert_eq!(changed_with_script(dir.path()), (0, vec![], 4));
    edit(dir.path(), "return 7", "return 3 + 4");
    let (code, ran, skipped) = changed_with_script(dir.path());
    assert_eq!((code, ran, skipped), (0, vec!["app::c".to_string()], 3));
}

/// Whatever a script prints that may bring in another file.
#[test]
fn a_directive_that_may_bring_in_a_file_selects_everything() {
    for directive in ["link-search=vendor", "link-search=../..", "unknown=1"] {
        let dir = package_with_body(&format!("println(\"shiba:{directive}\")"));
        has_no_keys(dir.path(), directive);
    }
    let escapes = "println(\"shiba:rerun-if-changed={}/../../made.txt\", std::env::var(\"OUT_DIR\").unwrap())";
    let dir = package_with_body(escapes);
    let build = dir.path().join("target/shiba/debug/.tests/.build");
    fs::write(build.join("made.txt"), "").expect("made");
    has_no_keys(dir.path(), "a file outside OUT_DIR");
}

/// Beside a build script, a library of the manifest may come from anywhere.
#[test]
fn a_library_of_the_manifest_selects_everything_beside_a_script() {
    let (name, bytes) = library(1);
    let mut entries = vec![
        format!(", static = [\"{name}\"]"),
        ", link = [\"-L.\"]".to_string(),
        format!(", link = [\"-L. -l{}\"]", SYSTEM[0]),
    ];
    if Command::new("pkg-config")
        .args(["--exists", "zlib"])
        .status()
        .is_ok_and(|status| status.success())
    {
        entries.push(", pkg-config = \"zlib\"".to_string());
    }
    for entry in entries {
        let dir = package_with_body("");
        fs::write(dir.path().join(name), &bytes).expect("library");
        add_c_dependency(dir.path(), &entry);
        has_no_keys(dir.path(), &entry);
    }
}

/// `package` whose test `a` passes only with the function `one` that returns 1,
/// from `file` in a folder where the script links `lib`.
fn links_one(lib: &str, file: &str, bytes: &[u8]) -> tempfile::TempDir {
    let dir = package_with_script("fn main() {}\n");
    let dep = dir.path().join("dep");
    let script = format!(
        "fn main() {{\n    {NAMES_ITSELF}\n    println(\"shiba:link-search=vendor\")\n    println(\"shiba:link-lib={lib}\")\n}}\n"
    );
    fs::write(dep.join("build.shiba"), script).expect("script");
    fs::create_dir_all(dep.join("vendor")).expect("vendor");
    fs::write(dep.join("vendor").join(file), bytes).expect("library");
    fs::write(
        dep.join("src/lib.shiba"),
        "extern \"c\" {\n    fn one() -> i32\n}\n\npub fn linked() -> i32 {\n    return unsafe { one() }\n}\n",
    )
    .expect("dep");
    edit(
        dir.path(),
        "assert_eq(leaf_a(1), 4)",
        "assert_eq(leaf_a(dep::linked()), 4)",
    );
    dir
}

/// An edit that only `c` reaches runs `a` too, with the library in place then.
#[track_caller]
fn fails_after_an_edit(dir: &Path) {
    edit(dir, "return 7", "return 3 + 4");
    let (code, ran, skipped) = changed_with_script(dir);
    assert_eq!((code, ran.len(), skipped), (1, 4, 0));
}

#[test]
fn a_library_a_build_script_links_selects_everything() {
    let ((name, first), (_, second)) = (library(1), library(2));
    assert_eq!(first.len(), second.len());
    let dir = links_one("one", name, &first);
    has_no_keys(dir.path(), name);
    // Another one of the same size and time, as `cp -p` makes it.
    let path = dir.path().join("dep/vendor").join(name);
    let time = fs::metadata(&path).and_then(|meta| meta.modified());
    fs::write(&path, &second).expect("library");
    let file = fs::File::options().write(true).open(&path).expect("open");
    file.set_modified(time.expect("a time"))
        .expect("set the time");
    drop(file);
    fails_after_an_edit(dir.path());
}

/// An object by its exact name, and a shared library.
#[test]
#[cfg(target_os = "macos")]
fn an_object_or_a_shared_library_selects_everything() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let make = |value: i32, name: &str, flags: &[&str]| {
        let path = tmp.path().join("one.c");
        fs::write(&path, format!("int one(void) {{ return {value}; }}\n")).expect("source");
        let out = tmp.path().join(name);
        let install = format!("-Wl,-install_name,{}", out.display());
        let shared = flags.contains(&"-dynamiclib").then_some(install);
        let made = (Command::new("cc").args(flags).args(shared).arg(&path))
            .arg("-o")
            .arg(&out)
            .status();
        assert!(made.is_ok_and(|status| status.success()));
        fs::read(out).expect("the library")
    };
    for (lib, name, flags) in [
        ("one.o", "one.o", &["-c"]),
        ("one", "libone.dylib", &["-dynamiclib"]),
    ] {
        let dir = links_one(lib, name, &make(1, name, flags));
        has_no_keys(dir.path(), name);
        let other = make(2, name, flags);
        fs::write(dir.path().join("dep/vendor").join(name), other).expect("library");
        fails_after_an_edit(dir.path());
    }
}

/// What a link in `OUT_DIR` leads to is not followed.
#[test]
#[cfg(unix)]
fn a_link_in_out_dir_selects_everything() {
    let script = format!(
        r#"extern "c" {{
    fn symlink(to: *const u8, at: *const u8) -> i32
}}

fn main() {{
    {NAMES_ITSELF}
    let at = format("{{}}/link\0", std::env::var("OUT_DIR").unwrap())
    let _ = unsafe {{ symlink("named.txt\0".as_ptr(), at.as_ptr()) }}
}}
"#
    );
    let dir = package_with_script(&script);
    assert!(
        fs::read_dir(dir.path().join("target/shiba/debug/.tests/.build"))
            .expect("the build directory")
            .any(|entry| (entry.expect("an entry").path().join("out/link"))
                .symlink_metadata()
                .is_ok())
    );
    has_no_keys(dir.path(), "a link");
}

/// The C compiler runs after the scripts and before the link.
#[test]
#[cfg(unix)] // it is a shell script here
fn a_change_after_the_scripts_ran_leaves_no_test_skipped() {
    use std::os::unix::fs::PermissionsExt;
    for change in [
        "echo two > dep/named.txt",
        "for out in target/shiba/debug/.tests/.build/dep-*/out; do echo two > $out/made.txt; done",
    ] {
        let dir = package_with_body("println(\"shiba:rerun-if-changed=named.txt\")");
        let root = dir.path();
        let cc = root.join("cc.sh");
        let script = format!(
            "#!/bin/sh\n(cd '{}' && if [ -f go ]; then rm go; {change}; fi)\nexec cc \"$@\"\n",
            root.display()
        );
        fs::write(&cc, script).expect("cc");
        fs::set_permissions(&cc, fs::Permissions::from_mode(0o755)).expect("chmod");
        add_c_dependency(root, ", sources = [\"one.c\"]");
        let run = |value: i32| {
            // A text of its own, which no cache of objects has.
            let source = format!(
                "/* {} */ int one(void) {{ return {value}; }}\n",
                root.display()
            );
            fs::write(root.join("one.c"), source).expect("source");
            let mut command = crate::shibac_cmd();
            command.env("SHIBA_CC", &cc);
            let (code, ran, _) = test_with(command, root, &["--changed"]);
            (code, ran.len())
        };
        assert_eq!(run(1), (0, 4));
        assert_eq!(run(1), (0, 0), "{change}");
        fs::write(root.join("go"), "").expect("go");
        assert_eq!(run(2), (0, 4));
        assert!(!root.join("go").exists());
        assert_eq!(run(2), (0, 4), "{change}");
    }
}

/// Give the package `at` the C function `one`, which returns 1 with the header
/// in `p` and 2 with that in `q`, and make test `a` pass only with 1.
fn package_with_headers(at: &str) -> tempfile::TempDir {
    let dir = package_with_script(&format!("fn main() {{\n    {NAMES_ITSELF}\n}}\n"));
    let package = dir.path().join(at);
    for (dir, value) in [("p", 1), ("q", 2)] {
        fs::create_dir(package.join(dir)).expect("mkdir");
        let text = format!("#define V {value}\n");
        fs::write(package.join(dir).join("v.h"), text).expect("header");
    }
    fs::write(
        package.join("one.c"),
        "#include \"v.h\"\nint one(void) { return V; }\n",
    )
    .expect("source");
    add_c_dependency(
        &package,
        ", sources = [\"one.c\"], include = [\"p\", \"q\"]",
    );
    let main = dir.path().join("src/main.shiba");
    let text = fs::read_to_string(&main).expect("read");
    fs::write(
        &main,
        format!("extern \"c\" {{\n    fn one() -> i32\n}}\n\n{text}"),
    )
    .expect("write");
    edit(
        dir.path(),
        "assert_eq(leaf_a(1), 4)",
        "assert_eq(leaf_a(unsafe { one() }), 4)",
    );
    dir
}

/// Let the header in `q` come first.
fn swap_headers(package: &Path) {
    let path = package.join("shiba.toml");
    let text = fs::read_to_string(&path).expect("manifest");
    let swapped = text.replace("[\"p\", \"q\"]", "[\"q\", \"p\"]");
    assert_ne!(text, swapped);
    fs::write(&path, swapped).expect("manifest");
}

#[test]
fn a_manifest_edited_during_the_build_leaves_no_test_skipped() {
    for swap in [true, false] {
        let dir = package_with_headers("");
        let root = dir.path();
        let _signals = edit_during_the_build(root, "dep", "named.txt", || {
            if swap {
                return swap_headers(root);
            }
            let path = root.join("shiba.toml");
            let text = fs::read_to_string(&path).expect("manifest");
            fs::write(&path, text + "# An edit.\n").expect("manifest");
        });
        let (code, ran, skipped) = changed_with_script(root);
        assert_eq!((code, ran.len(), skipped), (i32::from(swap), 4, 0));
    }
}

#[test]
fn the_manifest_of_a_dependency_with_a_script_is_an_input_of_every_test() {
    let dir = package_with_headers("dep");
    let (code, ran, _) = changed_with_script(dir.path());
    assert_eq!((code, ran.len()), (0, 4));
    assert_eq!(changed_with_script(dir.path()), (0, vec![], 4));
    swap_headers(&dir.path().join("dep"));
    let (code, ran, skipped) = changed_with_script(dir.path());
    assert_eq!((code, ran.len(), skipped), (1, 4, 0));
}

/// The C compiler has read the file, and the program is not linked yet.
#[test]
#[cfg(unix)] // the compiler is a shell script
fn a_c_input_changed_after_it_was_compiled_leaves_no_test_skipped() {
    use std::os::unix::fs::PermissionsExt;
    let source = "echo 'int one(void) { return 2; }' > one.c";
    let header = "echo '#define V 2' > p/v.h";
    let (gone, folder) = ("rm p/v.h", "mv p old && mv q p");
    for (change, script) in [
        (source, true),
        (header, true),
        (gone, true),
        (folder, true),
        (source, false),
        (header, false),
    ] {
        let dir = package_with_headers("");
        let root = dir.path();
        if !script {
            fs::remove_file(root.join("dep/build.shiba")).expect("remove");
        }
        let signals = tempfile::tempdir().expect("tempdir");
        let (cc, go) = (signals.path().join("cc.sh"), signals.path().join("go"));
        let text = format!(
            "#!/bin/sh\ncc \"$@\" || exit\ncase \"$*\" in *one.c*) ;; *) exit ;; esac\nif [ -f '{0}' ]; then rm '{0}'; cd '{1}' && {change}; fi\n",
            go.display(),
            root.display()
        );
        fs::write(&cc, text).expect("cc");
        fs::set_permissions(&cc, fs::Permissions::from_mode(0o755)).expect("chmod");
        // A text of its own, which no cache of objects has.
        let one = format!(
            "/* {} */\n#include \"v.h\"\nint one(void) {{ return V; }}\n",
            root.display()
        );
        fs::write(root.join("one.c"), one).expect("source");
        fs::write(&go, "").expect("go");
        let run = || {
            let mut command = crate::shibac_cmd();
            command.env("SHIBA_CC", &cc);
            let (code, ran, _) = test_with(command, root, &["--changed"]);
            (code, ran.len())
        };
        assert_eq!(run(), (0, 4), "{change}");
        assert!(!go.exists());
        // An object is not compiled again for headers with their old dates.
        let failed = i32::from(change != folder);
        assert_eq!(run(), (failed, 4), "{change} {script}");
    }
}

/// Where the linker looks beside the system's directories.
#[test]
#[cfg(unix)]
fn a_library_from_the_environment_or_the_working_directory_selects_everything() {
    let dir = package_with_body(&format!("println(\"shiba:link-lib={}\")", SYSTEM[0]));
    let run = |path: Option<&Path>| {
        let mut command = crate::shibac_cmd();
        command.env_remove("LIBRARY_PATH");
        command.envs(path.map(|path| ("LIBRARY_PATH", path)));
        let (code, ran, _) = test_with(command, dir.path(), &["--changed"]);
        (code, ran.len())
    };
    assert_eq!(run(None), (0, 0));
    edit(dir.path(), "return 7", "return 3 + 4");
    for _ in 0..2 {
        assert_eq!(run(Some(dir.path())), (0, 4));
    }
    assert_eq!(run(None), (0, 4));
    assert_eq!(run(None), (0, 0));
    // `link.exe` takes it from there, and no other linker does.
    fs::write(dir.path().join(format!("{}.lib", SYSTEM[0])), "").expect("library");
    edit(dir.path(), "return 3 + 4", "return 7");
    for _ in 0..2 {
        assert_eq!(run(None), (0, 4));
    }
}

/// As for `rerun-if-changed` in a build: the date counts, not the content.
#[test]
fn a_touched_file_runs_the_script_again_for_a_plain_test() {
    let dir = package_with_body(
        "println(\"shiba:rerun-if-changed=named.txt\")\n    let made = format(\"{}/runs\", std::env::var(\"OUT_DIR\").unwrap())\n    let runs = std::fs::read_to_string(made.as_str()).unwrap_or(String::new())\n    std::fs::write(made.as_str(), format(\"{}x\", runs)).unwrap()",
    );
    let runs = || {
        let build = dir.path().join("target/shiba/debug/.tests/.build");
        (fs::read_dir(build).expect("the build directory"))
            .filter_map(|entry| fs::read(entry.expect("an entry").path().join("out/runs")).ok())
            .map(|runs| runs.len())
            .sum::<usize>()
    };
    let test = || test(dir.path(), crate::build_script_flag());
    test();
    let before = runs();
    test();
    assert_eq!(runs(), before);
    let named = dir.path().join("dep/named.txt");
    let text = fs::read(&named).expect("named");
    fs::write(&named, text).expect("named");
    test();
    assert_eq!(runs(), before + 1);
}

/// `package` whose test `a` passes only when the C function `one` returns 1,
/// built with a C compiler that is slower than the rest of the build.
#[cfg(unix)] // the compiler is a shell script
struct SlowC {
    dir: tempfile::TempDir,
    cc: tempfile::TempDir,
}

#[cfg(unix)]
impl SlowC {
    fn new(script: bool) -> SlowC {
        use std::os::unix::fs::PermissionsExt;
        let app = SlowC {
            dir: package_with_headers(""),
            cc: tempfile::tempdir().expect("tempdir"),
        };
        if !script {
            fs::remove_file(app.dir.path().join("dep/build.shiba")).expect("remove");
        }
        let cc = app.cc.path().join("cc");
        let text = "#!/bin/sh\ncase \"$*\" in *one.c*) sleep 2 ;; esac\nexec cc \"$@\"\n";
        fs::write(&cc, text).expect("cc");
        fs::set_permissions(&cc, fs::Permissions::from_mode(0o755)).expect("chmod");
        app
    }

    fn write(&self, name: &str, text: &str) {
        // A text of its own, which no cache of objects has.
        let text = format!("/* {} */\n{text}\n", self.dir.path().display());
        fs::write(self.dir.path().join(name), text).expect(name);
    }

    /// `one.c`, which takes its value from `header`.
    fn source(&self, header: &str) {
        let text = format!("#include \"{header}\"\nint one(void) {{ return V; }}");
        self.write("one.c", &text);
    }

    fn command(&self) -> Command {
        let mut command = crate::shibac_cmd();
        command.env("SHIBA_CC", self.cc.path().join("cc"));
        command
    }

    fn run(&self, flags: &[&str]) -> (i32, usize) {
        let (code, ran, _) = test_with(self.command(), self.dir.path(), flags);
        (code, ran.len())
    }
}

/// The list of headers is there only once the C compiler is done. A build that
/// failed leaves none.
#[test]
#[cfg(unix)]
fn a_header_is_an_input_though_the_last_build_failed() {
    for script in [true, false] {
        let app = SlowC::new(script);
        app.write("util.h", "#define V 1");
        app.source("util.h");
        assert_eq!(app.run(&[]), (0, 4));
        app.source("utli.h");
        let failed = app
            .command()
            .current_dir(app.dir.path())
            .args(["test", "--no-daemon"])
            .output()
            .expect("run shibac");
        assert!(!failed.status.success());
        app.write("util.h", "#define V 2");
        app.source("util.h");
        assert_eq!(app.run(&["--changed"]), (1, 4), "{script}");
    }
}

/// Before the C compiler is done, the list is that of the build before.
#[test]
#[cfg(unix)]
fn a_header_is_an_input_though_the_last_build_read_another() {
    for script in [true, false] {
        let app = SlowC::new(script);
        app.write("util.h", "#define V 1");
        app.write("other.h", "#define V 1");
        app.source("other.h");
        assert_eq!(app.run(&[]), (0, 4));
        app.source("util.h");
        assert_eq!(app.run(&[]), (0, 4));
        app.source("other.h");
        assert_eq!(app.run(&["app::c"]), (0, 1));
        app.write("util.h", "#define V 2");
        app.source("util.h");
        assert_eq!(app.run(&["--changed"]), (1, 4), "{script}");
    }
}

/// An argument of the C compiler may name a library's folder.
#[test]
#[cfg(unix)]
fn a_c_compiler_with_arguments_selects_everything_beside_a_script() {
    let dir = package_with_body(&format!("println(\"shiba:link-lib={}\")", SYSTEM[0]));
    let run = |cc: &str| {
        let mut command = crate::shibac_cmd();
        command.env("SHIBA_CC", cc);
        test_with(command, dir.path(), &["--changed"]).1.len()
    };
    run("cc");
    assert_eq!(run("cc"), 0);
    let vendor = format!("cc -L{}", dir.path().display());
    for _ in 0..2 {
        assert_eq!(run(&vendor), 4);
    }
}
