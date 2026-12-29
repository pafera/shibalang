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

/// The script waits until the file is edited, so the edit is always one made
/// after the script read it and before the program is linked.
#[test]
fn a_file_edited_during_the_build_leaves_no_test_skipped() {
    let script = format!(
        r#"use std::{{env, fs, thread, time}}

fn main() {{
    {NAMES_ITSELF}
    println("shiba:rerun-if-changed=named.txt")
    let _ = fs::read_to_string("named.txt").unwrap()
    fs::write(format("{{}}/ready", env::var("OUT_DIR").unwrap()), "").unwrap()
    for _ in 0..12000 {{
        if fs::metadata("go.txt").is_ok() {{
            return
        }}
        thread::sleep(time::Duration::from_millis(10))
    }}
    panic("no edit was made")
}}
"#
    );
    for edited in ["named.txt", "build.shiba"] {
        let dir = package();
        let root = dir.path();
        fs::write(root.join("named.txt"), "one\n").expect("named");
        fs::write(root.join("build.shiba"), &script).expect("script");
        let ready = root.join("target/shiba/debug/tests/build/out/ready");
        let (code, ran, _) = std::thread::scope(|scope| {
            let build = scope.spawn(|| test(root, crate::build_script_flag()));
            while !ready.is_file() && !build.is_finished() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let text = fs::read_to_string(root.join(edited)).expect("read");
            fs::write(root.join(edited), text + "// An edit.\n").expect("edit");
            fs::write(root.join("go.txt"), "").expect("go");
            build.join().expect("the build")
        });
        assert_eq!((code, ran.len()), (0, 4), "{edited}");
        let (code, ran, skipped) = changed_with_script(root);
        assert_eq!((code, ran.len(), skipped), (0, 4, 0), "{edited}");
        assert_eq!(changed_with_script(root), (0, vec![], 4), "{edited}");
    }
}

/// What a script prints or writes may come from an input it does not name.
#[test]
fn a_build_script_that_runs_again_with_other_output_selects_everything() {
    let print = "println(\"shiba:link-search={}\", mode)";
    let write = "std::fs::write(format(\"{}/made.txt\", std::env::var(\"OUT_DIR\").unwrap()), mode).unwrap()";
    for output in [print, write] {
        let script = format!(
            "fn main() {{\n    {NAMES_ITSELF}\n    let mode = std::fs::read_to_string(\"mode.txt\").unwrap_or(String::from(\"one\"))\n    {output}\n}}\n"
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
        fs::write(dir.path().join("dep/mode.txt"), "two").expect("mode");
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

/// A script links a library it does not name: another one in its place is
/// linked, and every test runs with it.
#[test]
fn a_library_a_build_script_links_is_an_input_of_every_test() {
    let script = format!(
        "fn main() {{\n    {NAMES_ITSELF}\n    println(\"shiba:link-search=vendor\")\n    println(\"shiba:link-lib=one\")\n}}\n"
    );
    let dir = package_with_script("fn main() {}\n");
    let dep = dir.path().join("dep");
    let ((name, first), (_, second)) = (library(1), library(2));
    let vendor = |bytes: &[u8]| fs::write(dep.join("vendor").join(name), bytes).expect("vendor");
    fs::create_dir_all(dep.join("vendor")).expect("vendor");
    vendor(&first);
    fs::write(dep.join("build.shiba"), script).expect("script");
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
    let every = |failed: i32| {
        let (code, ran, skipped) = changed_with_script(dir.path());
        assert_eq!((code, ran.len(), skipped), (failed, 4, 0));
    };
    every(0);
    assert_eq!(changed_with_script(dir.path()), (0, vec![], 4));
    // With an edit that only `c` reaches, one that no test does, and none.
    vendor(&second);
    edit(dir.path(), "return 7", "return 3 + 4");
    every(1);
    vendor(&first);
    edit(dir.path(), "fn main() {", "// An edit.\nfn main() {");
    every(0);
    vendor(&second);
    every(1);
}
