//! Incremental rebuilds (docs/architecture.md, Incremental builds): each rebuild must report and run
//! exactly as a clean build of the same text in a fresh directory.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use shiba_driver::{
    DigestCache, Emit, IncrementalStats, Options, PackageSource, Profile, Resident, ResidentStats,
    Session,
};

const BASE: &str = "\
fn helper(x: i32) -> i32 {
    x + 1
}

fn twice<F>(f: F, x: i32) -> i32 where F: Fn(i32) -> i32 {
    f(f(x))
}

fn spare(x: i32) -> i32 {
    let add = fn(y: i32) -> i32 { y + x }
    twice(add, 10)
}

fn main() {
    let base = helper(1)
    let add = fn(y: i32) -> i32 { y + base }
    println(\"{}\", twice(add, 3))
    println(\"{}\", helper(41))
}
";

/// What one build reported and, when it linked, what the program did.
#[derive(Debug, PartialEq)]
struct Outcome {
    diagnostics: String,
    /// Stdout, stderr (the panic record) and the exit code.
    run: Option<(String, String, Option<i32>)>,
}

fn build(dir: &Path, text: &str) -> (Outcome, IncrementalStats) {
    build_with(dir, &[("main", text)], true)
}

/// Make `path` `secs` seconds old: past the stamp's two-second racy window,
/// and apart from any other age.
fn set_age(path: &Path, secs: u64) {
    let when = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
    // Linux refuses to open a program that still runs for writing.
    fs::File::options()
        .read(true)
        .write(cfg!(windows))
        .open(path)
        .and_then(|file| file.set_modified(when))
        .expect("set the mtime");
}

/// `set_age` for every file under `dir`, but `target`, and a wait until the
/// change times, which that moves to now, are past the racy window too.
fn age_tree(dir: &Path, secs: u64) {
    age_files(dir, secs);
    std::thread::sleep(std::time::Duration::from_millis(2100));
}

fn age_files(dir: &Path, secs: u64) {
    for entry in fs::read_dir(dir).expect("read dir").flatten() {
        let path = entry.path();
        if !path.is_dir() {
            set_age(&path, secs);
        } else if entry.file_name() != "target" {
            age_files(&path, secs);
        }
    }
}

/// `files` (module name, text) written under `src`, built with this
/// `debug_assertions`.
fn build_with(
    dir: &Path,
    files: &[(&str, &str)],
    debug_assertions: bool,
) -> (Outcome, IncrementalStats) {
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    build_in(
        dir,
        files,
        debug_assertions,
        &std_path,
        false,
        Profile::Debug,
    )
}

/// `text` built in `dir` as a release build.
fn build_release(dir: &Path, text: &str) -> (Outcome, IncrementalStats) {
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    build_in(
        dir,
        &[("main", text)],
        true,
        &std_path,
        false,
        Profile::Release,
    )
}

/// [`build_with`] against the std at `std_path`, checking all of it when
/// `check_std`.
fn build_in(
    dir: &Path,
    files: &[(&str, &str)],
    debug_assertions: bool,
    std_path: &Path,
    check_std: bool,
    profile: Profile,
) -> (Outcome, IncrementalStats) {
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("create src");
    for (module, text) in files {
        let path = src.join(format!("{module}.shiba"));
        fs::create_dir_all(path.parent().expect("a folder")).expect("create a folder");
        fs::write(path, text).expect("write a file");
    }
    build_at(dir, debug_assertions, std_path, check_std, profile)
}

/// [`build_in`] without writing the files, so their mtimes stay put.
fn build_at(
    dir: &Path,
    debug_assertions: bool,
    std_path: &Path,
    check_std: bool,
    profile: Profile,
) -> (Outcome, IncrementalStats) {
    build_at_partial(dir, debug_assertions, std_path, check_std, profile, None)
}

/// [`build_at`], with `SHIBA_LLVM_PARTIAL`'s partial mono on or off when
/// `partial` says.
fn build_at_partial(
    dir: &Path,
    debug_assertions: bool,
    std_path: &Path,
    check_std: bool,
    profile: Profile,
    partial: Option<bool>,
) -> (Outcome, IncrementalStats) {
    build_verified(
        dir,
        debug_assertions,
        std_path,
        check_std,
        profile,
        partial,
        true,
    )
}

/// [`build_at_partial`], with `SHIBA_MONO_VERIFY`'s checks only when `verify`
/// (they emit whole where a reuse would link the cache's objects).
fn build_verified(
    dir: &Path,
    debug_assertions: bool,
    std_path: &Path,
    check_std: bool,
    profile: Profile,
    partial: Option<bool>,
    verify: bool,
) -> (Outcome, IncrementalStats) {
    let mut options = Options::default();
    options.config.debug_assertions = debug_assertions;
    let mut package = PackageSource::load("app", dir).expect("load the package");
    package.add_dependency("std", std_path).expect("load std");
    let mut session = Session::new(Options {
        root: dir.to_path_buf(),
        out_dir: dir.join("out"),
        emit: Emit::Exe,
        profile,
        profile_spec: (profile == Profile::Release)
            .then(|| crate::release_spec(None))
            .flatten(),
        incremental: true,
        std_path: Some(std_path.to_path_buf()),
        allow_unsandboxed_build: true,
        ..options
    });
    if check_std {
        session.check_std();
    }
    // Each partial mono must equal the whole one.
    if verify {
        session.verify_mono();
    }
    if let Some(on) = partial {
        session.llvm_partial(on);
    }
    let result = session.compile_package(&package);
    let diagnostics = session
        .render_diagnostics()
        .replace(&dir.display().to_string(), "<dir>");
    let run = result
        .ok()
        .and_then(|artifacts| artifacts.output)
        .map(|exe| {
            let output = Command::new(exe).output().expect("run the program");
            (
                String::from_utf8_lossy(&output.stdout).to_string(),
                String::from_utf8_lossy(&output.stderr).to_string(),
                output.status.code(),
            )
        });
    (Outcome { diagnostics, run }, session.incremental_stats())
}

/// `text` built in a fresh directory.
fn clean(text: &str) -> Outcome {
    let dir = tempfile::tempdir().expect("tempdir");
    build(dir.path(), text).0
}

/// `text` built in a fresh directory as a release build.
fn clean_release(text: &str) -> Outcome {
    let dir = tempfile::tempdir().expect("tempdir");
    build_release(dir.path(), text).0
}

/// `files` built in a fresh directory.
fn clean_with(files: &[(&str, &str)], debug_assertions: bool) -> Outcome {
    let dir = tempfile::tempdir().expect("tempdir");
    build_with(dir.path(), files, debug_assertions).0
}

/// How many body keys the last build in `dir` reached.
fn reachable(dir: &Path) -> usize {
    let text = fs::read(dir.join("out/.incremental/manifest.json")).expect("a manifest");
    let manifest: serde_json::Value = serde_json::from_slice(&text).expect("json");
    // Instances, not keys: two bodies can share a key (a closure and its
    // owner already do) and a key set would undercount them.
    manifest["reachable_count"]
        .as_u64()
        .expect("reachable_count") as usize
}

#[test]
fn a_body_edit_checks_only_it_and_what_is_reachable() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, stats) = build(dir.path(), BASE);
    assert_eq!(first, clean(BASE));
    assert_eq!(stats.skipped, 0);
    let all = stats.checked;
    let reach = reachable(dir.path());

    let (again, stats) = build(dir.path(), BASE);
    assert_eq!(again, first);
    assert!(stats.checked <= reach, "{stats:?}, {reach} reachable");
    assert!(stats.skipped > 0, "{stats:?}");

    // `spare` was clean and unreachable; now mono lowers it on demand.
    let edits = [
        BASE.replace("x + 1", "x + 2"),
        BASE.replace("helper(41))", "spare(5))"),
    ];
    for text in edits {
        let (outcome, stats) = build(dir.path(), &text);
        assert_eq!(outcome, clean(&text), "{text}");
        assert!(outcome.run.is_some(), "{}", outcome.diagnostics);
        let reach = reachable(dir.path());
        assert!(stats.checked <= 1 + reach, "{stats:?}, {reach} reachable");
        // A clean build checks only what mono reaches, so no fewer.
        assert!(stats.checked <= all + 1, "{stats:?}");
    }
}

#[test]
fn a_body_edit_rebuilds_one_unit_and_no_change_none() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, stats) = build(dir.path(), BASE);
    assert!(stats.cgus_built > 1, "{stats:?}");
    let (_, stats) = build(dir.path(), BASE);
    assert_eq!((stats.cgus_built, stats.linked), (0, false), "{stats:?}");
    let text = BASE.replace("x + 1", "x + 2");
    let (outcome, stats) = build(dir.path(), &text);
    assert_eq!(stats.cgus_built, 1, "{stats:?}");
    assert!(stats.cgus_reused > 0, "{stats:?}");
    assert_eq!(outcome, clean(&text));
    let objects = fs::read_dir(dir.path().join("out/.incremental/cgu"))
        .expect("the cgu dir")
        .count();
    assert_eq!(
        objects,
        stats.cgus_built + stats.cgus_reused,
        "stale objects are deleted"
    );
}

#[test]
fn a_signature_edit_reports_the_caller_mismatch() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    build(dir.path(), BASE);
    let text = BASE.replace(
        "fn helper(x: i32) -> i32 {\n    x + 1",
        "fn helper(x: i32) -> i64 {\n    1",
    );
    let (outcome, _) = build(dir.path(), &text);
    assert!(outcome.run.is_none());
    assert!(
        outcome.diagnostics.contains("E0710"),
        "{}",
        outcome.diagnostics
    );
    assert_eq!(outcome, clean(&text));
}

/// A `use` of a `#[not_prelude]` trait binds the trait's name, not the
/// method's, so the body's key must change with it.
#[test]
fn removing_a_trait_use_rechecks_the_method_call() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let with = "use std::borrow::Borrow\n\nstruct P {\n    x: i32\n}\n\nfn main() {\n    let p = P { x: 3 }\n    let r: &P = p.borrow()\n    println(\"{}\", r.x)\n}\n";
    let (outcome, _) = build(dir.path(), with);
    assert_eq!(
        outcome.run.as_ref().map(|run| run.0.as_str()),
        Some("3\n"),
        "{outcome:?}"
    );
    let without = with.replacen("use std::borrow::Borrow\n\n", "", 1);
    let (outcome, _) = build(dir.path(), &without);
    assert!(
        outcome.diagnostics.contains("E0715"),
        "{}",
        outcome.diagnostics
    );
    assert_eq!(outcome, clean(&without));
    let (outcome, _) = build(dir.path(), with);
    assert_eq!(outcome, clean(with));
}

/// The call's text stays the same while the traits in scope change: by an own one, by one
/// in the module of the glob or in the module between, and by its name.
#[test]
fn a_change_of_the_traits_in_scope_rechecks_the_method_call() {
    if crate::pool::filtered() {
        return;
    }
    let of = |name: &str, gives: &str| {
        format!(
            "pub trait {name} {{\n    fn f(&self) -> i64\n}}\n\nimpl {name} for i32 {{\n    fn f(&self) -> i64 {{\n        {gives}\n    }}\n}}\n"
        )
    };
    let (one, two, three) = (of("T", "1"), of("T", "2"), of("T", "3"));
    let through = "pub use pkg::m::*\n";
    let main = |own: &str| {
        format!("use pkg::mid::*\n\n{own}\nfn main() {{\n    println(\"{{}}\", 7i32.f())\n}}\n")
    };
    let steps = [
        (one.clone(), String::new(), main(""), "1\n"),
        (one.clone(), String::new(), main(&two), "2\n"),
        (one.clone(), String::new(), main(""), "1\n"),
        (one.clone(), three.clone(), main(""), "3\n"),
        (one.clone(), String::new(), main(""), "1\n"),
        (one.clone(), String::new(), main(&two), "2\n"),
        // The glob's trait has another name now, so both are in scope.
        (of("U", "1"), String::new(), main(&two), ""),
        (one.clone(), String::new(), main(&two), "2\n"),
        (
            format!("{one}\n{}", of("U", "4")),
            String::new(),
            main(""),
            "",
        ),
        (one, String::new(), main(""), "1\n"),
    ];
    for daemon in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut kept = daemon.then(Resident::new);
        for (step, (m, mid, main, prints)) in steps.iter().enumerate() {
            let mid = format!("{through}\n{mid}");
            let files = [("m", m.as_str()), ("mid", &mid), ("main", main)];
            let outcome = if daemon {
                build_kept(dir.path(), &files, &mut kept).0
            } else {
                build_with(dir.path(), &files, true).0
            };
            if prints.is_empty() {
                assert!(
                    outcome.diagnostics.contains("E0714"),
                    "step {step}: {outcome:?}"
                );
            } else {
                assert_eq!(printed(&outcome), *prints, "step {step}: {outcome:?}");
            }
            assert_eq!(outcome, clean_with(&files, true), "step {step}");
        }
    }
}

/// Two modules have a trait of one name, and only a `use` in a third says which is meant.
#[test]
fn a_use_of_another_trait_of_the_same_name_rechecks_the_method_call() {
    if crate::pool::filtered() {
        return;
    }
    let of = |gives: &str| {
        format!(
            "pub trait T {{\n    fn f(&self) -> i64\n}}\n\nimpl T for i32 {{\n    fn f(&self) -> i64 {{\n        {gives}\n    }}\n}}\n"
        )
    };
    let (a, b) = (of("1"), of("2"));
    let main = "use pkg::mid::*\n\nfn main() {\n    println(\"{}\", 7i32.f())\n}\n";
    for (daemon, glob) in [(false, "T"), (true, "T"), (false, "*"), (true, "*")] {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut kept = daemon.then(Resident::new);
        for (from, prints) in [("a", "1\n"), ("b", "2\n"), ("a", "1\n")] {
            let mid = format!("pub use pkg::{from}::{glob}\n");
            let files = [("a", a.as_str()), ("b", &b), ("mid", &mid), ("main", main)];
            let outcome = if daemon {
                build_kept(dir.path(), &files, &mut kept).0
            } else {
                build_with(dir.path(), &files, true).0
            };
            assert_eq!(printed(&outcome), prints, "{from}: {outcome:?}");
            assert_eq!(outcome, clean_with(&files, true), "{from}");
        }
    }
}

#[test]
fn a_warning_reappears_on_every_rebuild() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let text = BASE.replace(
        "    println(\"{}\", helper(41))\n",
        "    println(\"{}\", helper(41))\n    let flag: bool = true\n    match flag {\n        _ => {\n            return\n        }\n        true => {\n            return\n        }\n    }\n",
    );
    let expected = clean(&text);
    assert!(
        expected.diagnostics.contains("W0001"),
        "{}",
        expected.diagnostics
    );
    for _ in 0..3 {
        assert_eq!(build(dir.path(), &text).0, expected);
    }
}

fn mtime(path: &Path) -> std::time::SystemTime {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .expect("the output's mtime")
}

#[test]
fn a_rebuild_relinks_only_when_what_the_link_reads_changed() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let output = dir
        .path()
        .join(format!("out/app{}", std::env::consts::EXE_SUFFIX));
    let (first, stats) = build(dir.path(), BASE);
    assert!(stats.linked, "{stats:?}");
    let linked_at = mtime(&output);

    let (again, stats) = build(dir.path(), BASE);
    assert!(!stats.linked, "{stats:?}");
    assert_eq!(again, first);
    assert_eq!(mtime(&output), linked_at);

    // Same length, so no other body moves; `spare` is unreachable.
    let text = BASE.replace("y + x", "y - x");
    let (outcome, stats) = build(dir.path(), &text);
    assert_eq!((stats.cgus_built, stats.linked), (0, false), "{stats:?}");
    assert_eq!(outcome, clean(&text));

    fs::remove_file(&output).expect("delete the output");
    let (outcome, stats) = build(dir.path(), &text);
    assert!(stats.linked, "{stats:?}");
    assert_eq!(outcome, first);
}

#[test]
fn a_build_script_that_ran_again_relinks() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("build.shiba"),
        "fn main() {\n    println(\"shiba:rerun-if-changed=input.txt\")\n}\n",
    )
    .expect("script");
    let input = dir.path().join("input.txt");
    fs::write(&input, "").expect("input");
    // A build slower than the touch below (loaded host) must not hide it.
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(30);
    fs::File::options()
        .write(true)
        .open(&input)
        .and_then(|file| file.set_modified(old))
        .expect("age the input");
    let (first, _) = build(dir.path(), BASE);
    assert_eq!(first, clean(BASE));
    let (_, stats) = build(dir.path(), BASE);
    assert!(!stats.linked, "{stats:?}");
    // The rerun may have rewritten a library it links.
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
    fs::File::options()
        .write(true)
        .open(&input)
        .and_then(|file| file.set_modified(later))
        .expect("touch the input");
    let (_, stats) = build(dir.path(), BASE);
    assert!(stats.linked, "{stats:?}");
}

/// A Windows copy keeps the dates of its source.
#[test]
fn a_build_script_runs_again_for_an_older_input() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let script = "fn main() {\n    println(\"shiba:rerun-if-changed=input.txt\")\n}\n";
    fs::write(dir.path().join("build.shiba"), script).expect("script");
    let older = dir.path().join("older.txt");
    fs::write(&older, "older").expect("older");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(30);
    let file = fs::File::options().write(true).open(&older);
    file.and_then(|file| file.set_modified(old)).expect("age");
    let input = dir.path().join("input.txt");
    fs::write(&input, "input").expect("input");
    let (first, _) = build(dir.path(), BASE);
    assert_eq!(first, clean(BASE));
    let (_, stats) = build(dir.path(), BASE);
    assert!(!stats.linked, "{stats:?}");
    fs::copy(&older, &input).expect("replace");
    let (_, stats) = build(dir.path(), BASE);
    assert!(stats.linked, "{stats:?}");
}

/// Runs [`archive_child`] in a child process with `SHIBA_RT_ARCHIVE` at a
/// copy, so no other test sees the variable.
#[test]
fn touching_the_runtime_archive_relinks() {
    if crate::pool::filtered() {
        return;
    }
    let archive = shiba_link::runtime_archive().expect("the runtime archive");
    let dir = tempfile::tempdir().expect("tempdir");
    let copy = dir.path().join("libshiba_rt.a");
    fs::copy(&archive, &copy).expect("copy the archive");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "incremental::archive_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("SHIBA_RT_ARCHIVE", &copy)
        .env("SHIBA_ARCHIVE_CHILD", dir.path())
        .output()
        .expect("run the child");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("1 passed"), "{text}");
}

#[test]
#[ignore = "run by touching_the_runtime_archive_relinks"]
fn archive_child() {
    if crate::pool::filtered() {
        return;
    }
    let Some(dir) = std::env::var_os("SHIBA_ARCHIVE_CHILD") else {
        return;
    };
    let dir = Path::new(&dir).join("pkg");
    let copy = std::env::var_os("SHIBA_RT_ARCHIVE").expect("the archive copy");
    build(&dir, BASE);
    let (_, stats) = build(&dir, BASE);
    assert!(!stats.linked, "{stats:?}");
    let later = mtime(Path::new(&copy)) + std::time::Duration::from_secs(10);
    fs::File::options()
        .write(true)
        .open(&copy)
        .and_then(|file| file.set_modified(later))
        .expect("touch the archive");
    let (outcome, stats) = build(&dir, BASE);
    assert!(stats.linked, "{stats:?}");
    assert!(outcome.run.is_some(), "{}", outcome.diagnostics);
}

const PANICS: &str = "\
fn helper(x: i32) -> i32 {
    x + 1
}

fn boom(v: i32) -> i32 {
    if v > 0 {
        panic(\"boom\")
    }
    v
}

fn main() {
    println(\"{}\", helper(1))
    let r = boom(1)
    println(\"{}\", r)
}
";

#[test]
fn a_length_changing_edit_above_a_panic_keeps_its_line() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, _) = build(dir.path(), PANICS);
    assert!(
        first
            .run
            .as_ref()
            .is_some_and(|run| run.1.contains("\"line\":7,")),
        "{first:?}"
    );
    // A body-only edit: the interface is unchanged, `boom` moves down two lines.
    let text = PANICS.replace("x + 1", "let y = x\n    let z = y\n    z + 1");
    let (outcome, stats) = build(dir.path(), &text);
    assert!(stats.cgus_reused > 0, "{stats:?}");
    assert!(
        outcome
            .run
            .as_ref()
            .is_some_and(|run| run.1.contains("\"line\":9,")),
        "{outcome:?}"
    );
    assert_eq!(outcome, clean(&text));
}

#[test]
fn a_length_changing_edit_above_three_functions_rechecks_only_it() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, stats) = build(dir.path(), BASE);
    assert_eq!(stats.skipped, 0);
    // `helper` grows by a line, so `twice`, `spare` and `main` all move down.
    // Their own text does not change, so their verdicts still hold: only the
    // edited body is checked again. With a key that held the byte range, all
    // four were invalidated.
    let text = BASE.replace("x + 1", "let z = x\n    z + 1");
    let (outcome, stats) = build(dir.path(), &text);
    assert_eq!(outcome, clean(&text));
    assert_eq!(stats.invalidated, 1, "{stats:?}");
    assert!(stats.cgus_built > 0, "{stats:?}");
}

#[test]
fn adding_and_removing_a_module_file() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, _) = build(dir.path(), BASE);
    let util = "pub fn twice(x: i32) -> i32 {\n    x * 2\n}\n";
    let main = BASE.replace("helper(41))", "util::twice(20))");
    let files = [("main", main.as_str()), ("util", util)];
    let (outcome, _) = build_with(dir.path(), &files, true);
    assert_eq!(outcome, clean_with(&files, true));
    assert_ne!(outcome, first);

    fs::remove_file(dir.path().join("src/util.shiba")).expect("remove the module");
    let (outcome, _) = build(dir.path(), BASE);
    assert_eq!(outcome, first);
    // A removed module's call is an error again, as in a clean build.
    let (outcome, _) = build(dir.path(), &main);
    assert!(outcome.run.is_none(), "{outcome:?}");
    assert_eq!(outcome, clean(&main));
}

#[test]
fn a_const_initializer_edit_changes_the_output() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let text = BASE.replace(
        "fn main() {",
        "const N: i32 = 3\n\nfn main() {\n    println(\"{}\", N)",
    );
    let (first, _) = build(dir.path(), &text);
    let text = text.replace("N: i32 = 3", "N: i32 = 4");
    let (outcome, _) = build(dir.path(), &text);
    assert_ne!(outcome, first);
    assert_eq!(outcome, clean(&text));
}

/// An array length reads the const of the impl for its type: another impl can take over.
#[test]
fn an_impl_edit_changes_a_length() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let main = "use kinds::*\n\nfn main() {\n    \
                println(\"{} {}\", [0u8; G::<A>::S].len(), [0u8; G::<B>::S].len())\n}\n";
    let kinds = "pub struct A\n\npub struct B\n\npub struct G<T> {\n    pub v: Option<T>\n}\n\n\
                 pub trait Mark {}\n\nimpl Mark for A {}\n\npub trait Size {\n    \
                 const S: usize\n}\n\nimpl<T> Size for G<T> {\n    const S: usize = 3\n}\n\n\
                 impl<T: Mark> G<T> {\n    pub const S: usize = 1\n}\n";
    let check = |kinds: &str, want: &str| {
        let files = [("main", main), ("kinds", kinds)];
        let (outcome, _) = build_with(dir.path(), &files, true);
        assert_eq!(outcome.run.as_ref().map(|run| run.0.as_str()), Some(want));
        assert_eq!(outcome, clean_with(&files, true));
    };
    check(kinds, "1 3\n");
    check(&kinds.replace("S: usize = 1", "S: usize = 2"), "2 3\n");
    check(&kinds.replace("Mark for A", "Mark for B"), "3 1\n");
    check(&kinds.replace("impl<T: Mark>", "impl<T>"), "1 1\n");
    check(kinds, "1 3\n");
}

/// A caller's unit holds the type behind a `-> impl Trait`, which only the
/// callee's body names: the unit is rebuilt when that body changes it.
#[test]
fn a_hidden_type_edit_rebuilds_the_caller() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let main = "fn main() {\n    let total: i32 = gen::squares(4).sum()\n    \
                println(\"{}\", total)\n}\n";
    let lazy = "pub fn squares(n: i32) -> impl Iterator<Item = i32> {\n    \
                (0..n).map(move fn(x) { x * x })\n}\n";
    let eager = "pub fn squares(n: i32) -> impl Iterator<Item = i32> {\n    \
                 let mut v: Vec<i32> = Vec::new()\n    for x in 0..n {\n        \
                 v.push(x * x + 1)\n    }\n    v.into_iter()\n}\n";
    let (first, _) = build_with(dir.path(), &[("main", main), ("gen", lazy)], true);
    assert_eq!(first.run.as_ref().map(|run| run.0.as_str()), Some("14\n"));
    let files = [("main", main), ("gen", eager)];
    let (outcome, _) = build_with(dir.path(), &files, true);
    assert_eq!(outcome.run.as_ref().map(|run| run.0.as_str()), Some("18\n"));
    assert_eq!(outcome, clean_with(&files, true));
    // The closure a `-> impl Trait` returns is part of that type too.
    let scaled = lazy.replace("x * x", "x * x * 2");
    let files = [("main", main), ("gen", scaled.as_str())];
    let _ = build_with(dir.path(), &[("main", main), ("gen", lazy)], true);
    let (outcome, _) = build_with(dir.path(), &files, true);
    assert_eq!(outcome.run.as_ref().map(|run| run.0.as_str()), Some("28\n"));
}

/// The same for an `impl Trait` inside the return type, in either position.
#[test]
fn a_nested_hidden_type_edit_rebuilds_the_caller() {
    if crate::pool::filtered() {
        return;
    }
    let main = "fn main() {\n    if let Some((f, g)) = gen::pair(4) {\n        \
                println(\"{} {}\", f(), g())\n    }\n}\n";
    let base = "pub fn pair(n: i32) -> Option<(impl Fn() -> i32, impl Fn() -> i32)> {\n    \
                let wide = [n as i64, 7, 8]\n    \
                Some((move fn() { n + 1 }, move fn() { n + 2 }))\n}\n";
    let edits = [
        ("n + 1", "wide[1] as i32", "7 6\n"),
        ("n + 2", "wide[2] as i32", "5 8\n"),
        ("n + 2", "n * 9", "5 36\n"),
    ];
    for (from, to, want) in edits {
        let dir = tempfile::tempdir().expect("tempdir");
        let (first, _) = build_with(dir.path(), &[("main", main), ("gen", base)], true);
        assert_eq!(printed(&first), "5 6\n");
        let edited = base.replace(from, to);
        let files = [("main", main), ("gen", edited.as_str())];
        let (outcome, _) = build_with(dir.path(), &files, true);
        assert_eq!(printed(&outcome), want);
        assert_eq!(outcome, clean_with(&files, true));
    }
}

/// And a caller's `Send` verdict on one.
#[test]
fn a_nested_hidden_type_edit_rechecks_the_callers_send() {
    if crate::pool::filtered() {
        return;
    }
    let main = "fn main() {\n    let h = std::thread::spawn(gen::mk(5).1)\n    \
                h.join().unwrap()\n}\n";
    let send = "pub fn mk(r: i64) -> (i32, impl Fn()) {\n    let q = std::rc::Rc::new(r)\n    \
                (1, move fn() { println(\"{r}\") })\n}\n";
    let rc = send.replace("{r}", "{q}");
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, _) = build_with(dir.path(), &[("main", main), ("gen", send)], true);
    assert_eq!(printed(&first), "5\n");
    let bad = [("main", main), ("gen", rc.as_str())];
    let (outcome, _) = build_with(dir.path(), &bad, true);
    assert!(
        outcome.run.is_none() && outcome.diagnostics.contains("E0747"),
        "{outcome:?}"
    );
    assert_eq!(outcome, clean_with(&bad, true));
}

/// A caller's `Send` verdict on a `-> impl Trait` reads the callee's
/// body, so a body edit that makes it not `Send` is an error on
/// build, check and in a daemon.
#[test]
fn a_hidden_type_edit_rechecks_the_callers_send() {
    if crate::pool::filtered() {
        return;
    }
    let main = "fn main() {\n    let h = std::thread::spawn(gen::mk(5))\n    \
                h.join().unwrap()\n}\n";
    // Both name `Rc`, so the std files loaded stay the same.
    let send = "pub fn mk(r: i64) -> impl Fn() {\n    let q = std::rc::Rc::new(r)\n    \
                move fn() { println(\"{r}\") }\n}\n";
    let rc = send.replace("{r}", "{q}");
    let rc = rc.as_str();
    let ok = [("main", main), ("gen", send)];
    let bad = [("main", main), ("gen", rc)];
    let not_send =
        |outcome: &Outcome| outcome.run.is_none() && outcome.diagnostics.contains("E0747");
    let dir = tempfile::tempdir().expect("tempdir");
    assert_eq!(printed(&build_with(dir.path(), &ok, true).0), "5\n");
    let (outcome, _) = build_with(dir.path(), &bad, true);
    assert!(not_send(&outcome), "{outcome:?}");
    assert_eq!(outcome, clean_with(&bad, true));
    // `check`, through its replay record.
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(src.join("main.shiba"), main).expect("write");
    fs::write(src.join("gen.shiba"), send).expect("write");
    let (first, _) = build_replaying(dir.path(), Emit::Check);
    assert!(
        !first.diagnostics.contains("error"),
        "{}",
        first.diagnostics
    );
    fs::write(src.join("gen.shiba"), rc).expect("write");
    let (outcome, _) = build_replaying(dir.path(), Emit::Check);
    assert!(
        outcome.diagnostics.contains("E0747"),
        "{}",
        outcome.diagnostics
    );
    // A daemon's kept front end.
    let dir = tempfile::tempdir().expect("tempdir");
    let mut resident = Some(Resident::new());
    assert_eq!(
        printed(&build_kept(dir.path(), &ok, &mut resident).0),
        "5\n"
    );
    let (outcome, _) = build_kept(dir.path(), &bad, &mut resident);
    assert!(not_send(&outcome), "{outcome:?}");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut resident = Some(Resident::new());
    let (first, ..) = build_kept_as(dir.path(), &ok, &mut resident, Emit::Check);
    assert!(
        !first.diagnostics.contains("error"),
        "{}",
        first.diagnostics
    );
    let (outcome, ..) = build_kept_as(dir.path(), &bad, &mut resident, Emit::Check);
    assert!(
        outcome.diagnostics.contains("E0747"),
        "{}",
        outcome.diagnostics
    );
}

#[test]
fn a_field_order_edit_changes_the_layout() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let text = BASE.replace(
        "fn main() {",
        "#[repr(c)]\nstruct P {\n    a: u8\n    b: i64\n    c: u8\n}\n\n\
         fn main() {\n    println(\"{}\", std::mem::size_of::<P>())",
    );
    let (first, _) = build(dir.path(), &text);
    let text = text.replace("b: i64\n    c: u8", "c: u8\n    b: i64");
    let (outcome, _) = build(dir.path(), &text);
    assert_ne!(outcome, first);
    assert_eq!(outcome, clean(&text));
}

#[test]
fn a_truncated_manifest_rebuilds_clean() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, stats) = build(dir.path(), BASE);
    let built = stats.cgus_built;
    let manifest = dir.path().join("out/.incremental/manifest.json");
    let text = fs::read(&manifest).expect("a manifest");
    fs::write(&manifest, &text[..text.len() / 2]).expect("truncate the manifest");
    let (outcome, stats) = build(dir.path(), BASE);
    assert_eq!(outcome, first);
    assert_eq!(
        (
            stats.skipped,
            stats.cgus_built,
            stats.cgus_reused,
            stats.linked
        ),
        (0, built, 0, true),
        "{stats:?}"
    );
}

#[test]
fn a_different_config_misses_the_cache() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let text = BASE.replace(
        "fn main() {",
        "#[cfg(debug_assertions)]\nfn profile() -> i32 {\n    1\n}\n\n\
         #[cfg(not(debug_assertions))]\nfn profile() -> i32 {\n    2\n}\n\n\
         fn main() {\n    println(\"{}\", profile())",
    );
    let files = [("main", text.as_str())];
    let (first, stats) = build_with(dir.path(), &files, true);
    let built = stats.cgus_built;
    let (outcome, stats) = build_with(dir.path(), &files, false);
    assert_ne!(outcome, first);
    assert_eq!(outcome, clean_with(&files, false));
    assert_eq!(
        (
            stats.skipped,
            stats.cgus_built,
            stats.cgus_reused,
            stats.linked
        ),
        (0, built, 0, true),
        "{stats:?}"
    );
}

/// std's sources copied to `dir`, so a test may edit them.
fn copy_std(dir: &Path) {
    fn copy(from: &Path, to: &Path) {
        fs::create_dir_all(to).expect("create a dir");
        for entry in fs::read_dir(from).expect("read a dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                copy(&path, &to.join(entry.file_name()));
            } else {
                fs::copy(&path, to.join(entry.file_name())).expect("copy a file");
            }
        }
    }
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    copy(&std.join("src"), &dir.join("src"));
    fs::copy(std.join("shiba.toml"), dir.join("shiba.toml")).expect("copy the manifest");
}

/// Replaces `from` by `to` in the std copy's `prim.shiba`, once.
fn edit_prim(std: &Path, from: &str, to: &str) {
    let path = std.join("src/prim.shiba");
    let text = fs::read_to_string(&path).expect("read prim");
    assert_eq!(text.matches(from).count(), 1, "{from}");
    fs::write(&path, text.replace(from, to)).expect("write prim");
}

const MIN: &str = "\
fn main() {
    let a: i32 = 3
    println(\"{}\", a.min(5))
}
";

const I32_MIN: &str = "pub const fn min(self, other: i32) -> i32 {\n        if other < self {";

#[test]
fn a_std_body_edit_rebuilds_and_a_reached_std_error_is_reported() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (std, app) = (dir.path().join("std"), dir.path().join("app"));
    copy_std(&std);
    let files = [("main", MIN)];
    let (first, _) = build_in(&app, &files, true, &std, false, Profile::Debug);
    assert_eq!(first.run.as_ref().map(|run| run.0.as_str()), Some("3\n"));

    // The edited std body is reached, so the rebuild lowers it again.
    edit_prim(&std, I32_MIN, &I32_MIN.replace('<', ">"));
    let (outcome, _) = build_in(&app, &files, true, &std, false, Profile::Debug);
    assert_eq!(outcome.run.as_ref().map(|run| run.0.as_str()), Some("5\n"));
    let fresh = tempfile::tempdir().expect("tempdir");
    assert_eq!(
        outcome,
        build_in(fresh.path(), &files, true, &std, false, Profile::Debug).0
    );

    // A reached std body is still checked, and its error reported.
    edit_prim(&std, "if other > self {\n            return other\n        }\n        self\n    }\n    /// The larger of the two.\n    pub const fn max(self, other: i32)", "return true\n    }\n    /// The larger of the two.\n    pub const fn max(self, other: i32)");
    let (outcome, _) = build_in(&app, &files, true, &std, false, Profile::Debug);
    assert!(outcome.run.is_none(), "{outcome:?}");
    assert!(
        outcome.diagnostics.contains("prim.shiba"),
        "{}",
        outcome.diagnostics
    );
}

#[test]
fn every_std_body_type_checks_when_asked() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (outcome, stats) = build_in(
        dir.path(),
        &[("main", MIN)],
        true,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std"),
        true,
        Profile::Debug,
    );
    assert_eq!(outcome.diagnostics, "");
    assert_eq!(stats.lazy, 0, "{stats:?}");
    assert!(stats.checked > 1000, "{stats:?}");
}

#[test]
fn an_unreached_std_error_shows_only_when_all_of_std_is_checked() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let std = dir.path().join("std");
    copy_std(&std);
    let broken = "pub const fn min(self, other: i8) -> i8 {\n        if other < self {";
    edit_prim(&std, broken, "pub const fn min(self, other: i8) -> i8 {\n        if true {\n            return false\n        }\n        if other < self {");
    let files = [("main", MIN)];
    let (lazy, stats) = build_in(
        &dir.path().join("lazy"),
        &files,
        true,
        &std,
        false,
        Profile::Debug,
    );
    assert_eq!(lazy.diagnostics, "");
    assert!(stats.lazy > 1000, "{stats:?}");
    let (all, _) = build_in(
        &dir.path().join("all"),
        &files,
        true,
        &std,
        true,
        Profile::Debug,
    );
    assert!(all.run.is_none(), "{all:?}");
    assert!(
        all.diagnostics.contains("prim.shiba"),
        "{}",
        all.diagnostics
    );
}

const SHAPES: &str = "\
trait Shape {
    fn area(&self) -> i32
}

struct Sq {
    side: i32,
}

impl Shape for Sq {
    fn area(&self) -> i32 {
        self.side * self.side
    }
}

fn pick<T>(a: T, b: T, first: bool) -> T {
    if first {
        a
    }
    b
}

fn helper(x: i32) -> i32 {
    x + 1
}

fn unused(x: i32) -> i32 {
    x * 100
}

fn main() {
    let base = helper(1)
    let add = fn(y: i32) -> i32 { y + base }
    println(\"{}\", add(pick(1, 2, true)))
    println(\"{}\", helper(41))
}
";

/// After each edit mono collects only what the changed bodies reach,
/// or the whole program when the graph cannot answer; either way the build
/// reports and runs as a clean one. A generic instance and the glue unit's
/// types come back from the arguments the graph wrote down.
#[test]
fn mono_follows_each_edit_from_the_last_builds_instances() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, stats) = build(dir.path(), SHAPES);
    assert_eq!(first, clean(SHAPES));
    assert!(!stats.mono_partial, "{stats:?}");
    let mut text = SHAPES.to_string();
    // (what the edit is, from, to, whether the graph can answer)
    let edits = [
        ("a plain body", "x + 1", "x + 2", true),
        (
            "a line above every body",
            "trait Shape {",
            "// shapes\ntrait Shape {",
            true,
        ),
        (
            "a call to a function nothing reached",
            "println(\"{}\", helper(41))",
            "println(\"{}\", helper(41))\n    println(\"{}\", unused(2))",
            true,
        ),
        (
            "the last call to it removed",
            "\n    println(\"{}\", unused(2))",
            "",
            true,
        ),
        ("a closure's body", "y + base }", "y + base + 1 }", true),
        (
            "a generic instantiated at a new type",
            "println(\"{}\", helper(41))",
            "println(\"{}\", helper(41))\n    println(\"{}\", pick(\"a\", \"b\", false))",
            true,
        ),
        ("a generic body", "b\n", "let other = b\n    other\n", true),
        (
            "a new vtable",
            "println(\"{}\", helper(41))",
            "let shape: Box<dyn Shape> = Box::new(Sq { side: 3 })\n    \
             println(\"{}\", shape.area())\n    println(\"{}\", helper(41))",
            true,
        ),
        ("a plain body, after the others", "x + 2", "x + 3", true),
    ];
    for (what, from, to, partial) in edits {
        assert!(text.contains(from), "{what}");
        text = text.replacen(from, to, 1);
        let (outcome, stats) = build(dir.path(), &text);
        assert_eq!(outcome, clean(&text), "{what}");
        assert!(outcome.run.is_some(), "{what}: {}", outcome.diagnostics);
        assert_eq!(stats.mono_partial, partial, "{what}: {stats:?}");
    }
    // A plain edit builds its unit alone, and checks its bodies and no other
    // that mono reaches.
    let text = text.replacen("x + 3", "x + 4", 1);
    let (outcome, stats) = build(dir.path(), &text);
    assert_eq!(outcome, clean(&text));
    assert!(stats.mono_partial, "{stats:?}");
    assert_eq!(stats.cgus_built, 1, "{stats:?}");
    assert!(stats.checked < stats.skipped + stats.lazy, "{stats:?}");
}

/// A const-generic instance comes back from the length the graph wrote
/// down: a body edit, a new length and a new const-generic type each build
/// and run as a clean build does.
#[test]
fn a_const_generic_instance_follows_each_edit() {
    if crate::pool::filtered() {
        return;
    }
    let start = "\
struct Buf<const N: usize> {
    data: [u8; N],
}

impl<const N: usize> Buf<N> {
    fn new() -> Buf<N> {
        Buf { data: [1u8; N] }
    }
}

fn sum<const N: usize>(a: [i32; N]) -> i32 {
    let mut total = 0
    for i in 0..N {
        total += a[i]
    }
    total
}

fn helper(x: i32) -> i32 {
    x + 1
}

fn main() {
    let small = Buf::<2>::new()
    println(\"{} {}\", small.data.len(), sum([1, 2, 3]))
    println(\"{}\", helper(1))
}
";
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, stats) = build(dir.path(), start);
    assert_eq!(first, clean(start));
    assert!(!stats.mono_partial, "{stats:?}");
    let mut text = start.to_string();
    let edits = [
        ("a plain body", "x + 1", "x + 2"),
        (
            "a const-generic body",
            "total += a[i]\n",
            "total += a[i] * N as i32\n",
        ),
        (
            "a new length",
            "println(\"{}\", helper(1))",
            "println(\"{}\", helper(1))\n    println(\"{}\", sum([4, 5, 6, 7]))",
        ),
        (
            "a new const-generic type",
            "println(\"{}\", helper(1))",
            "println(\"{}\", helper(1))\n    println(\"{:?}\", Buf::<40>::new().data.len())",
        ),
        (
            "a const-generic method's body",
            "data: [1u8; N] }",
            "data: [2u8; N] }",
        ),
        ("a plain body, after the others", "x + 2", "x + 3"),
    ];
    for (what, from, to) in edits {
        assert!(text.contains(from), "{what}");
        text = text.replacen(from, to, 1);
        let (outcome, stats) = build(dir.path(), &text);
        assert_eq!(outcome, clean(&text), "{what}");
        assert!(outcome.run.is_some(), "{what}: {}", outcome.diagnostics);
        assert!(stats.mono_partial, "{what}: {stats:?}");
    }
}

/// The glue unit is rebuilt from the types the graph wrote down, and
/// a generic body's instances from their arguments, with no closure near.
#[test]
fn new_glue_and_generic_bodies_collect_only_what_they_reach() {
    if crate::pool::filtered() {
        return;
    }
    let start = "\
struct Loud {
    id: i32,
}

impl Drop for Loud {
    fn drop(&mut self) {
        println(\"drop {}\", self.id)
    }
}

struct Pair<T> {
    left: T,
    right: T,
}

fn pick<T>(a: T, b: T, first: bool) -> T {
    if first {
        a
    }
    b
}

fn main() {
    let pair = Pair { left: 1, right: 2 }
    println(\"{}\", pick(pair.left, pair.right, true))
    println(\"{}\", pick(\"a\", \"b\", false))
}
";
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, _) = build(dir.path(), start);
    assert_eq!(first, clean(start));
    let mut text = start.to_string();
    let edits = [
        (
            "a type with a destructor, so new drop glue",
            "let pair = Pair",
            "let loud = Loud { id: 7 }\n    println(\"{}\", loud.id)\n    let pair = Pair",
        ),
        (
            "a generic at that type, and at a generic struct of it",
            "println(\"{}\", loud.id)",
            "let both = Pair { left: loud, right: Loud { id: 8 } }\n    \
             println(\"{}\", pick(both.left, both.right, false).id)",
        ),
        (
            "the generic body, with three instances",
            "b\n",
            "let other = b\n    other\n",
        ),
        (
            "the destructor",
            "println(\"drop {}\", self.id)",
            "println(\"dropped {}\", self.id)",
        ),
    ];
    for (what, from, to) in edits {
        assert!(text.contains(from), "{what}");
        text = text.replacen(from, to, 1);
        let (outcome, stats) = build(dir.path(), &text);
        assert_eq!(outcome, clean(&text), "{what}");
        assert!(outcome.run.is_some(), "{what}: {}", outcome.diagnostics);
        assert!(stats.mono_partial, "{what}: {stats:?}");
    }
}

/// The glue unit holds the vtables of boxed closures. When an edit to a
/// body that holds a closure rebuilds it, each vtable's shim needs the
/// closure body's signature: the bodies are collected again from the
/// vtables' own types. They were left out (`E1009`, "has no body for its
/// vtable", and under `SHIBA_MONO_VERIFY` a `{glue}` unit that differed).
/// An edit to one static rebuilds the glue unit, which defines every
/// static; one whose value is a closure its unchanged owner made still has
/// that closure's signature.
#[test]
fn a_rebuilt_glue_unit_signs_a_closure_in_an_unchanged_static() {
    if crate::pool::filtered() {
        return;
    }
    let main =
        "fn main() {\n    println(\"{} {} {}\", a::warn(\"x\"), a::warn(\"x\"), b::cuts())\n}\n";
    let a = "use std::sync::{LazyLock, Mutex}\n\n\
             static SEEN: LazyLock<Mutex<Vec<String>>> = LazyLock::new(fn() { Mutex::new(Vec::new()) })\n\n\
             pub fn warn(dir: &str) -> bool {\n    SEEN.with_mut(fn(seen) {\n        \
             if seen.contains(&dir.to_string()) {\n            false\n        } else {\n            \
             seen.push(dir.to_string())\n            true\n        }\n    })\n}\n";
    let b = |ty: &str| {
        format!(
            "static CUTS: std::sync::LazyLock<{ty}> = std::sync::LazyLock::new(new_cuts)\n\n\
             fn new_cuts() -> std::sync::Mutex<Vec<u64>> {{\n    std::sync::Mutex::new(Vec::new())\n}}\n\n\
             pub fn cuts() -> usize {{\n    CUTS.force().with(fn(v) {{ v.len() }})\n}}\n"
        )
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    // Unverified: `verify_mono` hid it.
    let build = |ty: &str| {
        let src = dir.path().join("src");
        fs::create_dir_all(&src).expect("create src");
        for (module, text) in [
            ("main", main.to_string()),
            ("a", a.to_string()),
            ("b", b(ty)),
        ] {
            fs::write(src.join(format!("{module}.shiba")), text).expect("write a file");
        }
        build_verified(dir.path(), true, &std, false, Profile::Debug, None, false)
    };
    let (first, _) = build("std::sync::Mutex<Vec<u64>>");
    assert!(first.run.is_some(), "{}", first.diagnostics);
    // The same type, written over lines as `shibac fmt` wraps a long one.
    let (edited, _) = build("\n    std::sync::Mutex<Vec<u64>>,\n");
    assert_eq!(edited.run, first.run, "{}", edited.diagnostics);
}

#[test]
fn a_rebuilt_glue_unit_finds_the_bodies_its_closure_vtables_call() {
    if crate::pool::filtered() {
        return;
    }
    // The boxed closures sit in a unit of their own that no edit rebuilds.
    let api = "\
pub fn handler(which: i32) -> Box<dyn Fn(i32) -> i32> {
    if which == 0 {
        return Box::new(fn(x: i32) -> i32 { x + 1 })
    }
    Box::new(fn(x: i32) -> i32 { x * 2 })
}
";
    let start = "\
struct Loud {
    id: i32,
}

impl Drop for Loud {
    fn drop(&mut self) {
        println(\"drop {}\", self.id)
    }
}

fn stream(n: i32) -> i32 {
    let loud = Loud { id: n }
    let add = move fn(x: i32) -> i32 { x + loud.id }
    add(1)
}

fn main() {
    let first = api::handler(0)
    let second = api::handler(1)
    println(\"{} {} {}\", first(1), second(2), stream(3))
}
";
    let dir = tempfile::tempdir().expect("tempdir");
    let files = [("main", start), ("api", api)];
    let (first, _) = build_with(dir.path(), &files, true);
    assert_eq!(first, clean_with(&files, true));
    let mut text = start.to_string();
    let edits = [
        (
            "the body that holds a closure",
            "let loud = Loud { id: n }",
            "let probe = 1\n    let _ = probe\n    let loud = Loud { id: n }",
        ),
        (
            "what the closure captures",
            "let loud = Loud { id: n }",
            "let loud = Loud { id: n + 1 }",
        ),
    ];
    for (what, from, to) in edits {
        assert!(text.contains(from), "{what}");
        text = text.replacen(from, to, 1);
        let files = [("main", text.as_str()), ("api", api)];
        let (outcome, stats) = build_with(dir.path(), &files, true);
        assert_eq!(outcome, clean_with(&files, true), "{what}");
        assert!(outcome.run.is_some(), "{what}: {}", outcome.diagnostics);
        assert!(stats.mono_partial, "{what}: {stats:?}");
    }
}

/// The port's two `{glue}` failures under `SHIBA_MONO_VERIFY` (a `let`
/// added to `shell.shiba`'s `runshellcommand` and `zipstream.shiba`'s
/// `stream_zip`), reduced. Each edited body boxes a closure, so the glue unit
/// is rebuilt; `api`'s boxed closures are in it, and no edit reaches them.
#[test]
fn a_body_that_boxes_a_closure_rebuilds_the_glue_its_vtables_need() {
    if crate::pool::filtered() {
        return;
    }
    let api = "\
pub fn handler(which: i32) -> Box<dyn Fn(i32) -> i32> {
    if which == 0 {
        return Box::new(fn(x: i32) -> i32 { x + 1 })
    }
    Box::new(fn(x: i32) -> i32 { x * 2 })
}
";
    // `runshellcommand`: its own closure, boxed as `dyn FnOnce + Send`.
    let shell = "\
fn stream(work: Box<dyn FnOnce(i32) + Send>) {
    work(7)
}

fn command(name: String) {
    let work = move fn(x: i32) {
        println(\"{} {}\", name, x)
    }
    stream(Box::new(work))
}

fn main() {
    println(\"{}\", api::handler(0)(1))
    command(\"ls\".to_string())
}
";
    // `stream_zip`: a closure `thread::spawn` boxes.
    let zip = "\
use std::thread

fn archive(name: String) {
    let handle = thread::spawn(
        move fn() -> () {
            println(\"{}\", name)
        },
    )
    let _ = handle.join()
}

fn main() {
    println(\"{}\", api::handler(0)(1))
    archive(\"a.zip\".to_string())
}
";
    for (what, start, body) in [
        ("shell", shell, "fn command(name: String) {\n"),
        ("zipstream", zip, "fn archive(name: String) {\n"),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let files = [("main", start), ("api", api)];
        let (first, _) = build_with(dir.path(), &files, true);
        assert_eq!(first, clean_with(&files, true), "{what}");
        let text = start.replacen(body, &format!("{body}    let _edit = 1\n"), 1);
        let files = [("main", text.as_str()), ("api", api)];
        let (outcome, stats) = build_with(dir.path(), &files, true);
        assert_eq!(outcome, clean_with(&files, true), "{what}");
        assert!(outcome.run.is_some(), "{what}: {}", outcome.diagnostics);
        assert!(stats.mono_partial, "{what}: {stats:?}");
    }
}

/// `before` built, then `after`, which must be a partial build with a clean one's outcome.
fn stays_partial(before: &str, after: &str) -> IncrementalStats {
    assert_ne!(before, after);
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, _) = build(dir.path(), before);
    assert_eq!(first, clean(before));
    let (outcome, stats) = build(dir.path(), after);
    assert_eq!(outcome, clean(after));
    assert!(outcome.run.is_some(), "{}", outcome.diagnostics);
    assert!(stats.mono_partial, "{stats:?}");
    stats
}

/// A closure's type cannot be written into the graph, but a generic function that holds one
/// comes back with those that call it.
#[test]
fn a_generic_body_that_holds_a_closure_rebuilds_partially() {
    if crate::pool::filtered() {
        return;
    }
    let before = "\
fn apply<T>(x: T) -> T {
    let same = fn(y: T) -> T { y }
    same(x)
}

fn main() {
    println(\"{} {}\", apply(5), apply(\"a\"))
}
";
    let after = before.replacen("same(x)", "let out = same(x)\n    out", 1);
    stays_partial(before, &after);
}

/// So does one that is called with closures, from several functions and through another one.
#[test]
fn a_function_called_with_closures_rebuilds_partially() {
    if crate::pool::filtered() {
        return;
    }
    let before = "\
fn each<F>(n: i64, f: F) -> i64 where F: Fn(i64) -> i64 {
    f(n) + 1
}

fn twice<F>(n: i64, f: F) -> i64 where F: Fn(i64) -> i64 {
    each(each(n, fn(x) { f(x) }), fn(x) { f(x) * 2 })
}

fn first(k: i64) -> i64 {
    each(k, fn(x) { x + k })
}

fn main() {
    let k = 3
    println(\"{} {} {}\", first(k), each(k, fn(x) { x * k }), twice(k, fn(x) { x - k }))
}
";
    let edited = before.replacen("f(n) + 1", "f(n) + 100", 1);
    stays_partial(before, &edited);
    let edited = before.replacen("f(x) * 2", "f(x) * 5", 1);
    stays_partial(before, &edited);
}

/// What the edits of [`added_and_removed_items_rebuild_partially`] change, between items that
/// stay: each edit moves the ones below it.
const ITEMS: &str = r#"// top
trait Shape {
    fn area(&self) -> i64
}
struct Square {
    side: i64
}
impl Shape for Square {
    fn area(&self) -> i64 {
        self.side * self.side
    }
}
// middle
struct Pair<T> {
    a: T
    b: T
}
impl<T> Pair<T> {
    fn swap(self) -> Pair<T> {
        Pair { a: self.b, b: self.a }
    }
}
static LIMIT: i64 = 40
fn boxed(n: i64) -> Box<dyn Shape> {
    // boxed
    Box::new(Square { side: n })
}
fn each<F>(n: i64, f: F) -> i64 where F: Fn(i64) -> i64 {
    f(n) + LIMIT
}
// So much that no edit changes a large part of the program.
fn others() -> usize {
    let mut m = std::collections::HashMap::new()
    m.insert("a".to_string(), vec![1u8, 2])
    let mut words: Vec<String> = m.keys().map(fn(k) { k.to_uppercase() }).collect()
    words.sort()
    words.join("-").len()
}
fn main() {
    println("{}", others())
    let p = Pair { a: Square { side: 1 }, b: Square { side: 2 } }.swap()
    println("{} {}", p.a.area(), boxed(3).area())
    println("{}", each(4, fn(x) { x + 1 }))
    // end
}
"#;

#[test]
fn added_and_removed_items_rebuild_partially() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, _) = build(dir.path(), ITEMS);
    assert_eq!(first, clean(ITEMS));
    // Each edit is made on the program as it was, so every other step takes one back.
    let edits: &[(&str, &[(&str, &str)])] = &[
        ("a function", &[("// top", "fn spare(n: i64) -> i64 { n }")]),
        (
            "a called function",
            &[
                ("// top", "fn more(n: i64) -> i64 { n + 7 }"),
                ("// end", "println(\"{}\", more(1))"),
            ],
        ),
        (
            "a type with a `Drop`",
            &[
                (
                    "// middle",
                    "struct Loud { n: i64 }\nimpl Drop for Loud {\n    fn drop(&mut self) { \
                     println(\"drop {}\", self.n) }\n}",
                ),
                ("// end", "let l = vec![Loud { n: 5 }]\n    println(\"{}\", l.len())"),
            ],
        ),
        (
            "a `Drop` of a type that has none",
            &[(
                "// middle",
                "impl Drop for Square {\n    fn drop(&mut self) { println(\"gone {}\", self.side) }\n}",
            )],
        ),
        (
            "an impl of a trait",
            &[
                (
                    "// middle",
                    "struct Dot { n: i64 }\nimpl Shape for Dot {\n    \
                     fn area(&self) -> i64 { self.n }\n}",
                ),
                ("Box::new(Square { side: n })", "Box::new(Dot { n })"),
            ],
        ),
        (
            "a method above another",
            &[
                ("impl<T> Pair<T> {", "impl<T> Pair<T> {\n    fn first(self) -> T { self.a }"),
                ("// end", "println(\"{}\", Pair { a: 8, b: 9 }.first())"),
            ],
        ),
        (
            "a static",
            &[
                ("// top", "static FIRST: i64 = 9"),
                ("// end", "println(\"{}\", FIRST)"),
            ],
        ),
        ("a module", &[("// top", "mod inner {\n    pub fn main() {}\n    pub struct Square {}\n}")]),
        ("a closure", &[("// boxed", "let n = (fn(k: i64) { k + 1 })(n)")]),
        (
            "a closure above another",
            &[("println(\"{} {}\"", "println(\"{}\", each(9, fn(x) { x * 2 }))\n    println(\"{} {}\"")],
        ),
        (
            "a renamed type",
            &[
                ("struct Square", "struct Tile"),
                ("for Square", "for Tile"),
                ("Square {", "Tile {"),
            ],
        ),
        (
            "a renamed function",
            &[("fn boxed(", "fn packed("), ("boxed(3)", "packed(3)")],
        ),
    ];
    for (what, changes) in edits {
        let mut text = ITEMS.to_string();
        for (from, to) in *changes {
            assert!(text.contains(from), "{what}: {from}");
            text = text.replace(from, to);
        }
        for (how, text) in [("added", text.as_str()), ("taken back", ITEMS)] {
            let (outcome, stats) = build(dir.path(), text);
            assert_eq!(outcome, clean(text), "{what}, {how}");
            assert!(
                matches!(outcome.run, Some((_, _, Some(0)))),
                "{what}, {how}: {outcome:?}"
            );
            // A new module is in every key. The new `Vec` is in units of many functions.
            let whole = what.starts_with("a module") || what.starts_with("a type with");
            assert!(whole || stats.mono_partial, "{what}, {how}: {stats:?}");
        }
    }
}

/// A field's name ties nothing to its struct: a new struct with a field `x` checks no body again
/// that names another `x`.
#[test]
fn a_new_field_name_rechecks_no_namesakes() {
    if crate::pool::filtered() {
        return;
    }
    let before = ITEMS
        .replace("fn(x) { x + 1 }", "fn(side) { side + 1 }")
        .replace(
            "// middle",
            "impl Shape for i64 {\n    fn area(&self) -> i64 { let a = *self; a }\n}",
        );
    let dir = tempfile::tempdir().expect("tempdir");
    build(dir.path(), &before);
    let after = before.replace("// top", "struct New {\n    side: i64\n    a: u8\n}");
    let (outcome, stats) = build(dir.path(), &after);
    assert_eq!(outcome, clean(&after));
    assert!(stats.mono_partial, "{stats:?}");
    assert_eq!(stats.invalidated, 0, "{stats:?}");
}

/// Each function here reads a field of `Held` and names no type, and nothing calls it: only its
/// key says that it must be checked again.
#[test]
fn a_field_edit_reaches_readers_that_name_no_type() {
    if crate::pool::filtered() {
        return;
    }
    let files = |field: &str, value: &str| {
        let types = format!(
            "#[derive(SoA, Clone)]\npub struct Held {{\n    pub len: {field}\n}}\n\
             pub fn made() -> Held {{ Held {{ len: {value} }} }}\n"
        );
        [
            ("types", types),
            ("paths", PATHS.to_string()),
            ("main", READERS.to_string()),
        ]
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let steps = [
        ("u8", "1"),
        ("String", "\"a\".to_string()"),
        ("u8", "1"),
        ("u16", "1"),
    ];
    for (step, (field, value)) in steps.into_iter().enumerate() {
        let texts = files(field, value);
        let texts: Vec<(&str, &str)> = texts.iter().map(|(at, text)| (*at, &**text)).collect();
        let (outcome, stats) = build_with(dir.path(), &texts, true);
        assert_eq!(outcome, clean_with(&texts, true), "{field}: {stats:?}");
        assert_eq!(outcome.run.is_some(), field == "u8", "{outcome:?}");
        // Every reader wants a `u8`.
        let errors = outcome.diagnostics.matches("error[E0710]").count();
        assert_eq!(
            errors,
            if field == "u8" { 0 } else { 8 },
            "step {step}: {outcome:?}"
        );
        // Not because everything is checked again, as an impl for a type of `std` would have it.
        assert_eq!(stats.skipped > 0, step > 0, "step {step}: {stats:?}");
    }
}

/// `derive(SoA)` declares types whose names no text holds: an edit of the struct reaches a body
/// that uses one and names neither the struct nor a field. Nothing runs `unused`, so only its
/// check finds the error.
#[test]
fn an_edit_of_a_struct_reaches_users_of_its_soa_types() {
    if crate::pool::filtered() {
        return;
    }
    let edits = [
        (
            "v.clone().len()",
            ("SoA, Clone", "u8"),
            ("SoA", "u8"),
            "E0715",
        ),
        (
            "format(\"{v:?}\").len()",
            ("SoA, Debug", "u8"),
            ("SoA", "u8"),
            "E0732",
        ),
        ("sent(&v)", ("SoA", "u8"), ("SoA", "*const u8"), "E0747"),
    ];
    for (body, before, after, code) in edits {
        let user = format!(
            "use types::*\nfn sent<T>(t: &T) -> usize where T: Send {{ 1 }}\n\
             pub fn unused() -> usize {{\n    let v = NamedVec::new()\n    {body}\n}}\n"
        );
        let types = |(derives, field): (&str, &str)| {
            format!("#[derive({derives})]\npub struct Named {{\n    a: i64\n    b: {field}\n}}\n")
        };
        let main = "fn other() -> i64 { 4 }\nfn main() { println(\"{}\", other()) }\n";
        let dir = tempfile::tempdir().expect("tempdir");
        for edit in [before, after, before] {
            let types = types(edit);
            let files = [("types", &*types), ("user", &*user), ("main", main)];
            let (outcome, stats) = build_with(dir.path(), &files, true);
            assert_eq!(outcome, clean_with(&files, true), "{body}: {stats:?}");
            let failed = outcome.diagnostics.contains(code);
            assert_eq!(failed, edit == after, "{body}: {outcome:?}");
            assert_eq!(outcome.run.is_none(), failed, "{body}: {outcome:?}");
        }
    }
}

/// An impl in another file than its type is in the structure with what it names, also under
/// another name: what a body reads of that is held by a key, or the verified build fails.
#[test]
fn an_impl_elsewhere_holds_what_it_names_by_a_rename() {
    if crate::pool::filtered() {
        return;
    }
    let far = "use types::Held as Zed\nuse types::made as mm\nuse glue::Num as Nn\n\
               impl std::ops::Neg for Nn {\n    type Output = Zed\n    \
               fn neg(self) -> Zed { mm() }\n}\n";
    let glue = "pub struct Num { v: u8 }\npub fn num() -> Num { Num { v: 1 } }\n";
    let main = "use glue::*\nfn read() -> i64 {\n    let n = (-num()).len\n    n as i64\n}\n\
                fn main() { println(\"{}\", read()) }\n";
    let dir = tempfile::tempdir().expect("tempdir");
    for (field, value, want) in [("u8", "7", "7\n"), ("u16", "900", "900\n")] {
        let types = format!(
            "pub struct Held {{ pub len: {field} }}\n\
             pub fn made() -> Held {{ Held {{ len: {value} }} }}\n"
        );
        let files = [
            ("types", &*types),
            ("glue", glue),
            ("far", far),
            ("main", main),
        ];
        let (outcome, stats) = build_with(dir.path(), &files, true);
        let ran = outcome.run.as_ref().map(|run| run.0.as_str());
        assert_eq!(ran, Some(want), "{outcome:?} {stats:?}");
    }
}

/// After an error that leaves a type without a known size, only the build with it takes every
/// type as maybe too big: the edits after it collect no instance to look for one, and mono starts
/// from the last build.
#[test]
fn an_error_once_fixed_collects_nothing_more() {
    if crate::pool::filtered() {
        return;
    }
    let text = |at: i64, more: &str| {
        format!(
            "struct Pair<T> {{ a: T, b: T }}\n\
             fn edited() -> i64 {{\n    {at}\n}}\n{more}\n\
             fn main() {{\n    let pair = Pair {{ a: edited(), b: 2 }}\n    \
             println(\"{{}}\", pair.a + pair.b)\n}}\n"
        )
    };
    let errors = [
        ("E0744", "fn needs<T>(t: T) where T: std::fmt::Debug {}\nstruct Bad(i64)\nfn bad() { needs(Bad(1)) }"),
        ("E0805", "fn bad(s: &str) -> &'static str { s }"),
        ("E0409", "struct Bad { a: NoSuch }"),
        ("E0744", "trait Has { type Out }\nstruct Held<T> where T: Has { out: T::Out }\n\
                   fn bad() { let v: Vec<Held<u8>> = Vec::new() }"),
    ];
    for (code, error) in errors {
        let dir = tempfile::tempdir().expect("tempdir");
        for (step, more) in ["", "", error, "", ""].into_iter().enumerate() {
            let text = text(step as i64, more);
            let (outcome, stats) = build(dir.path(), &text);
            assert_eq!(outcome, clean(&text), "{code} {step}: {stats:?}");
            assert_eq!(
                outcome.run.is_none(),
                step == 2,
                "{code} {step}: {outcome:?}"
            );
            assert_eq!(outcome.diagnostics.contains(code), step == 2, "{outcome:?}");
            assert_eq!(stats.sized, 0, "{code} {step}: {stats:?}");
            assert_eq!(
                stats.mono_partial,
                step % 2 == 1 || step == 4,
                "{code} {step}: {stats:?}"
            );
        }
    }
}

/// What a build with an error found of the bodies it records clean, the next ones keep: here that
/// `large`, which they skip, has a type so large that one made of it may be too big.
#[test]
fn a_large_type_is_known_after_an_error() {
    if crate::pool::filtered() {
        return;
    }
    let text = |at: i64, more: &str| {
        format!(
            "fn large() -> usize {{ size_of::<[[[u8; 65536]; 4096]; 4096]>() }}\n\
             fn edited() -> i64 {{\n    {at}\n}}\n{more}\n\
             fn main() {{\n    println(\"{{}}\", edited())\n}}\n"
        )
    };
    let error = "fn needs<T>(t: T) where T: std::fmt::Debug {}\nstruct Bad(i64)\n\
                 fn bad() { needs(Bad(1)) }";
    let dir = tempfile::tempdir().expect("tempdir");
    for (step, more) in [error, "", "", error, ""].into_iter().enumerate() {
        let text = text(step as i64, more);
        let (outcome, stats) = build(dir.path(), &text);
        assert_eq!(outcome, clean(&text), "{step}: {stats:?}");
        assert_eq!(
            stats.sized > 0,
            more.is_empty(),
            "{step}: {stats:?} {outcome:?}"
        );
        assert_eq!(stats.skipped > 0, step > 0, "{step}: {stats:?}");
    }
}

/// The report of a `check` of `text` in `dir`.
fn checked(dir: &Path, text: &str) -> (String, IncrementalStats) {
    fs::create_dir_all(dir.join("src")).expect("create src");
    fs::write(dir.join("src/main.shiba"), text).expect("write the program");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let mut package = PackageSource::load("app", dir).expect("load the package");
    package.add_dependency("std", &std_path).expect("load std");
    let mut session = Session::new(Options {
        root: dir.to_path_buf(),
        out_dir: dir.join("out"),
        emit: Emit::Check,
        incremental: true,
        std_path: Some(std_path),
        ..Options::default()
    });
    let _ = session.compile_package(&package);
    let report = session.render_diagnostics();
    let report = report.replace(&dir.display().to_string(), "<dir>");
    (report, session.incremental_stats())
}

/// How large an array is whose lengths are const parameters is for the callers to say, and either
/// may be the one that a build skips. By `check`: a program's mono finds it too.
#[test]
fn a_length_given_to_a_skipped_body_is_found_too_big() {
    if crate::pool::filtered() {
        return;
    }
    let text = |array: &str, len: u64, more: &str| {
        format!(
            "fn cube<const N: usize>() -> usize {{ size_of::<{array}>() }}\n\
             fn call() -> usize {{ cube::<{len}>() }}\n{more}\n\
             fn main() {{ println(\"{{}}\", call()) }}\n"
        )
    };
    let (square, cube) = ("[[u8; N]; N]", "[[[u64; N]; N]; N]");
    let error = "fn needs<T>(t: T) where T: std::fmt::Debug {}\nstruct Bad(i64)\n\
                 fn bad() { needs(Bad(1)) }";
    let big = text(cube, 700_000, "");
    let short = |more| text(cube, 3, more);
    let flat = |more| text(square, 700_000, more);
    for steps in [
        vec![short(""), big.clone()],
        vec![short(error), big.clone()],
        vec![short(""), short(error), big.clone()],
        vec![flat(""), big.clone()],
        vec![flat(""), flat(error), big.clone()],
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        for (step, text) in steps.iter().enumerate() {
            let (found, stats) = checked(dir.path(), text);
            let fresh = tempfile::tempdir().expect("tempdir");
            let (want, _) = checked(fresh.path(), text);
            assert_eq!(found, want, "{step}: {stats:?}\n{text}");
            let is_last = step + 1 == steps.len();
            assert_eq!(found.contains("E1021"), is_last, "{step}: {found}");
            assert_eq!(stats.skipped > 0, step > 0, "{step}: {stats:?}");
        }
    }
}

/// A resident keeps the items' types, so a build that checks every body again must still look at
/// an array that only an impl's associated type names.
#[test]
fn a_resident_finds_an_associated_type_too_big() {
    if crate::pool::filtered() {
        return;
    }
    let text = |given: &str, len: u64| {
        format!(
            "trait Holds {{ type A }}\n\
             struct W<const N: usize> {{ k: u8 }}\n\
             impl<const N: usize> Holds for W<N> {{ type A = {given} }}\n\
             fn size<T>() -> usize where T: Holds {{ size_of::<(T::A, T::A)>() }}\n\
             fn main() {{ println(\"{{}}\", size::<W<{len}>>()) }}\n"
        )
    };
    let cube = "[[[u64; N]; N]; N]";
    for given in [
        cube.to_string(),
        format!("({cube}, u8)"),
        format!("[Option<{cube}>; 2]"),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut resident = Some(Resident::new());
        for len in [3, 4, 700_000] {
            let text = text(&given, len);
            // Another `size` too, so that no body is skipped.
            let text = text.replace("T::A)>() }", &format!("T::A)>() + {len} }}"));
            let files = [("main", text.as_str())];
            let (outcome, _, stats) = build_kept_as(dir.path(), &files, &mut resident, Emit::Check);
            let found = outcome.diagnostics;
            assert_eq!(stats.skipped, 0, "{given} {len}: {stats:?}");
            assert_eq!(
                found.contains("E1021"),
                len == 700_000,
                "{given} {len}: {found}"
            );
        }
    }
}

/// Two arrays that are small, one with more lengths not known and one with more elements, make
/// no large one between them.
#[test]
fn small_open_arrays_collect_nothing() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let text =
        "fn grid<const R: usize, const C: usize>() -> usize { size_of::<[[f64; C]; R]>() }\n\
                fn table<const N: usize>() -> usize { size_of::<[[u32; 512]; N]>() }\n\
                fn main() {\n    let buffer = [0u8; 65536]\n    \
                println(\"{} {} {}\", grid::<3, 4>(), table::<2>(), buffer.len())\n}\n";
    let (found, stats) = checked(dir.path(), text);
    assert!(!found.contains("error"), "{found}");
    assert_eq!(stats.sized, 0, "{stats:?}");
}

type Files<'a> = &'a [(&'a str, &'a str)];

/// [`build_with`] of these `files` alone: those of the last build are gone.
fn build_only(dir: &Path, files: Files) -> (Outcome, IncrementalStats) {
    let src = dir.join("src");
    if src.exists() {
        fs::remove_dir_all(&src).expect("remove src");
    }
    build_with(dir, files, true)
}

/// An impl on a type that a `cfg` removes is on the one that a glob gives, whose users name
/// nothing of it.
#[test]
fn an_impl_on_a_type_that_a_cfg_removes_reaches_the_other() {
    if crate::pool::filtered() {
        return;
    }
    let x = "pub struct T {}\npub fn mk() -> T { T {} }\n";
    let b = "pub use x::T as S\n";
    let t = "pub trait Go { fn go(&self) -> i64 { 1 } }\n";
    let main = "use t::Go\nfn main() { let t = x::mk()\n println(\"end\") }\n";
    let goes = "use t::Go\nfn main() { println(\"{}\", x::mk().go()) }\n";
    for gone in ["cfg(test)", "test", "bench"] {
        let a = &format!("use t::Go\nuse b::*\n#[{gone}] struct S {{}}\n");
        let drops =
            format!("{a}impl Drop for S {{ fn drop(&mut self) {{ println(\"drop\") }} }}\n");
        let does = format!("{a}impl Go for S {{}}\n");
        for (main, one) in [(main, drops.as_str()), (goes, &does)] {
            let dir = tempfile::tempdir().expect("tempdir");
            for a in [one, a.as_str(), one] {
                let files = [("main", main), ("a", a), ("b", b), ("t", t), ("x", x)];
                let (outcome, _) = build_only(dir.path(), &files);
                assert!(outcome.run.is_some() || a != one, "{outcome:?}");
                assert_eq!(outcome, clean_with(&files, true), "{a}");
            }
        }
    }
}

/// A file with items is in the keys of what names them: one more, or one less, checks no body
/// of another file again.
#[test]
fn a_new_file_checks_no_other_body() {
    if crate::pool::filtered() {
        return;
    }
    let main = "fn main() { println(\"{}\", a::f()) }\n";
    // Its text is in the structure for the type in it, and its `c` is no module.
    let a = "pub fn f() -> i64 { struct S { x: i64 }\n let c = S { x: 1 }\n c.x }\n";
    let b = "pub struct T { pub x: i64 }\nimpl T { pub fn new() -> T { T { x: 6 } } }\n\
             impl Clone for T { fn clone(&self) -> T { T { x: self.x } } }\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let two = [("main", main), ("a", a)];
    let more = [
        ("main", main),
        ("a", a),
        ("b", b),
        ("c/mod", "pub fn g() -> i64 { 1 }\n"),
    ];
    let (first, _) = build_only(dir.path(), &two);
    assert!(first.run.is_some(), "{first:?}");
    // The bodies of the new files, then none.
    for (files, checked) in [(&more[..], 3), (&two, 0), (&more, 3)] {
        let (outcome, stats) = build_only(dir.path(), files);
        assert_eq!(outcome, clean_with(files, true));
        assert!(outcome.run.is_some(), "{outcome:?}");
        assert_eq!(stats.dropped, None, "{stats:?}");
        assert_eq!((stats.checked, stats.skipped), (checked, 2), "{stats:?}");
    }
    // As an editor makes one: empty first.
    for (text, checked) in [("", 0), ("pub fn g() -> i64 { 1 }\n", 1), ("", 0)] {
        let files = [("main", main), ("a", a), ("d", text)];
        let (outcome, stats) = build_only(dir.path(), &files);
        assert_eq!(outcome, clean_with(&files, true));
        assert_eq!((stats.checked, stats.skipped), (checked, 2), "{stats:?}");
    }
}

/// So is an inline module, as one with tests, which has the names around it: it grows and goes,
/// and no other body is checked again, also in a file with an impl on another's type.
#[test]
fn an_inline_module_checks_no_other_body() {
    if crate::pool::filtered() {
        return;
    }
    let main = "use a::v\nfn main() { println(\"{}\", a::f(&v())) }\n";
    let a = "use b::T\npub trait Go { fn go(&self) -> i64 }\n\
             impl Go for T { fn go(&self) -> i64 { self.x } }\n\
             pub fn v() -> T { T { x: 1 } }\npub fn f(t: &T) -> i64 { t.go() }\n";
    let b = "pub struct T { pub x: i64 }\n";
    let with = |more: &str| {
        format!(
            "{a}mod tests {{ use super::*\n struct S {{ x: i64 }}\n\
             impl Clone for S {{ fn clone(&self) -> S {{ S {{ x: 2 }} }} }}\n\
             fn v() -> i64 {{ 4 }}\n{more} }}\n"
        )
    };
    let one = with("fn one() -> i64 { S { x: 1 }.x }");
    let two = with("fn one() -> i64 { S { x: 1 }.x }\n fn two() -> i64 { 2 }");
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, _) = build_only(dir.path(), &[("main", main), ("a", a), ("b", b)]);
    assert!(first.run.is_some(), "{first:?}");
    // Its first `v` has the name of another, which `main` calls: a test more changes neither.
    let root = format!("{main}mod t {{ use super::*\n fn three() -> i64 {{ 3 }} }}\n");
    let steps = [
        (main, one.as_str(), (4, 3)),
        (main, &two, (1, 7)),
        (main, &one, (0, 7)),
        (main, a, (1, 3)),
        (&root, a, (1, 4)),
        (main, a, (0, 4)),
    ];
    for (main, a, checked) in steps {
        let files = [("main", main), ("a", a), ("b", b)];
        let (outcome, stats) = build_only(dir.path(), &files);
        assert_eq!(outcome, clean_with(&files, true));
        assert!(outcome.run.is_some(), "{outcome:?}");
        assert_eq!(stats.dropped, None, "{stats:?}");
        assert_eq!((stats.checked, stats.skipped), checked, "{stats:?}");
    }
}

/// What an edit of an inline module does to others: each step is as a clean build.
#[test]
fn an_edit_of_an_inline_module_reaches_what_it_changes() {
    if crate::pool::filtered() {
        return;
    }
    let main = "use a::Area\nfn main() { println(\"{}\", a::mk().twice()) }\n";
    let area = "pub trait Area { fn area(&self) -> i64\n\
                fn twice(&self) -> i64 { self.area() * 2 } }\n";
    let on = |module: &str| format!("{area}{module}\npub fn mk() -> m::S {{ m::S {{ x: 1 }} }}\n");
    let own = |extra: &str| {
        on(&format!(
            "pub mod m {{ use super::Area\n pub struct S {{ pub x: i64 }}\n\
             impl Area for S {{ fn area(&self) -> i64 {{ self.x }}\n{extra} }} }}"
        ))
    };
    let far = |extra: &str| {
        format!(
            "{area}pub struct S {{ pub x: i64 }}\npub fn mk() -> S {{ S {{ x: 1 }} }}\n\
             mod m {{ use super::*\n impl Area for S {{ fn area(&self) -> i64 {{ self.x }}\n{extra} }} }}\n"
        )
    };
    let drops = |text: &str| {
        format!(
            "pub struct S {{ pub x: i64 }}\npub fn mk() -> S {{ S {{ x: 1 }} }}\n\
             mod m {{ use super::S\n impl Drop for S {{ fn drop(&mut self) {{ {text} }} }} }}\n"
        )
    };
    let dropped = drops("println(\"drop\")");
    let kept = "pub struct S { pub x: i64 }\npub fn mk() -> S { S { x: 1 } }\n";
    let end = "fn main() { let s = a::m::mk()\n println(\"end\") }\n";
    let holds = "pub mod m { use x::*\n pub struct S { pub t: T }\n pub fn mk() -> S { S { t: new() } } }\n";
    let named = |name: &str| {
        format!(
            "pub use {name}::k\nmod {name} {{ pub struct S {{ x: i64 }}\n\
             pub fn k() -> i64 {{ println(\"{{}}\", std::any::type_name::<S>())\n S {{ x: 1 }}.x }} }}\n"
        )
    };
    let renames = "pub mod m { use x::T as Q\n use x::new\n pub struct S { pub t: Q }\n\
                   pub fn mk() -> S { S { t: new() } } }\n";
    let tries = "use std::num::ParseIntError\n#[derive(Debug, Clone)] struct D { v: Vec<i64> }\n\
                 fn f() -> Result<i64, ParseIntError> { let x: i64 = \"3\".parse()?\n Ok(x) }\n\
                 fn main() { for x in (D { v: vec![1] }).clone().v { println(\"{:?} {}\", f(), x) } }\n";
    let quiet = "pub struct T { pub v: i64 }\npub fn new() -> T { T { v: 1 } }\n";
    let loud = format!("{quiet}impl Drop for T {{ fn drop(&mut self) {{ println(\"drop\") }} }}\n");
    let seven = "fn twice(&self) -> i64 { 7 }";
    let field = "fn main() { let s = a::mk()\n println(\"{}\", s.x) }\n";
    let small = on("pub mod m { pub struct S { pub x: u8 } }");
    let wide = on("pub mod m { pub struct S { pub x: i64 } }");
    let length = "use a::m::N\nfn main() { println(\"{}\", [0u8; N].len()) }\n";
    let long = |n: i64| format!("pub mod m {{ pub const N: usize = {n} }}\n");
    let alias = "fn main() { println(\"{}\", a::m::f()) }\n";
    let aliased =
        |ty: &str| format!("pub mod m {{ type A = {ty}\n pub fn f() -> A {{ -1 as A }} }}\n");
    let hidden = "fn main() { println(\"{}\", a::k()) }\n";
    let call = "pub fn k() -> i64 { b::f() }\n";
    let hides = format!("{call}mod b {{ pub fn f() -> i64 {{ 1 }} }}\n");
    let glob = "use a::*\nfn main() { println(\"{}\", v()) }\n";
    let from = |name: &str| format!("pub use m::*\nmod m {{ pub use {name}::f as v }}\n");
    let two = "pub fn f() -> i64 { 2 }\n";
    let three = "pub fn f() -> i64 { 3 }\n";
    let not_std = "mod std { pub mod cmp { pub fn max(a: i64, b: i64) -> i64 { 9 } } }\n";
    let max = "pub fn k() -> i64 { std::cmp::max(1, 2) }\n";
    let other_max = format!("{max}{not_std}");
    let size = "fn main() { let s = a::S { x: 1, y: 2 }\n\
                println(\"{}\", size_of_val(&(&s).clone())) }\n";
    let clones = "pub trait Clone { fn clone(&self) -> Self }\n";
    let derives = "#[derive(Clone)] pub struct S { pub x: i64, pub y: i64 }\n";
    let inner_std = format!("{derives}mod std {{ pub mod clone {{ pub use q::* }} }}\n");
    let real_std = format!("{derives}mod std {{ pub mod clone {{ pub use r::* }} }}\n");
    let field_of = "fn main() { let s = x::mk()\n println(\"{}\", s.x) }\n";
    let under = |more: &str| {
        format!("pub use x::S\nmod m {{ use super::*\n #[cfg(test)] struct S {{}}\n{more} }}\n")
    };
    let under_drop = under("impl Drop for S { fn drop(&mut self) { println(\"drop\") } }");
    let under_none = under("");
    let (plain, over) = (own(""), own(seven));
    let (far_plain, far_over) = (far(""), far(seven));
    let (four, five) = (long(4), long(5));
    let (wide_alias, narrow_alias) = (aliased("i64"), aliased("i32"));
    let (from_b, from_c) = (from("b"), from("c"));
    let pair = |one: &str, other: &str| {
        format!("pub mod {one} {{ pub const K: i64 = 1 }}\npub mod {other} {{ pub const K: i64 = 2 }}\n")
    };
    let (in_order, swapped) = (pair("m", "w"), pair("w", "m"));
    let reads = "fn main() { println(\"{} {}\", a::m::K, a::w::K) }\n";
    let viewed = "fn main() { println(\"{}\", size_of_val(&a::S { x: 1 }.to_json_brief())) }\n";
    let view = "#[derive(Serialize)] #[json(view(brief(x)))] pub struct S { pub x: i64 }\n\
                mod std { pub mod json { pub use v::{Value, Object}\n pub use v::Ser as Serialize }\n\
                pub mod string { pub use r::String } }\n";
    let value = |pad: &str| {
        format!(
            "pub trait Ser {{ fn to_json(&self) -> Value }}\n\
             impl Ser for i64 {{ fn to_json(&self) -> Value {{ Value::Null }} }}\n\
             pub enum Value {{ Null, Object(Object) }}\npub struct Object {{ pad: {pad} }}\n\
             impl Object {{ pub fn new() -> Object {{ Object {{ pad: 0 }} }}\n\
             pub fn insert(&mut self, k: String, v: Value) {{}} }}\n"
        )
    };
    let (narrow, broad) = (value("u8"), value("i64"));
    let string = "pub use std::string::String\n";
    let steps: [(&str, Files, Files); 19] = [
        (
            "a type that only a derive names, through such a `std`",
            &[("main", viewed), ("a", view), ("v", &narrow), ("r", string)],
            &[("main", viewed), ("a", view), ("v", &broad), ("r", string)],
        ),
        (
            "a `std` that a derive goes through",
            &[("main", size), ("a", derives), ("q", clones)],
            &[("main", size), ("a", &inner_std), ("q", clones)],
        ),
        (
            "where such a `std` leads",
            &[
                ("main", size),
                ("a", &inner_std),
                ("q", clones),
                ("r", "pub use std::clone::Clone\n"),
            ],
            &[
                ("main", size),
                ("a", &real_std),
                ("q", clones),
                ("r", "pub use std::clone::Clone\n"),
            ],
        ),
        (
            "such a `std` in a file",
            &[("main", size), ("a/mod", derives), ("q", clones)],
            &[
                ("main", size),
                ("a/mod", derives),
                ("a/std", "pub mod clone { pub use q::* }\n"),
                ("q", clones),
            ],
        ),
        (
            "an impl on a type that a `cfg` removes",
            &[("main", field_of), ("a", &under_none), ("x", kept)],
            &[("main", field_of), ("a", &under_drop), ("x", kept)],
        ),
        (
            "two change their names",
            &[("main", reads), ("a", &in_order)],
            &[("main", reads), ("a", &swapped)],
        ),
        (
            "an impl on its own type",
            &[("main", main), ("a", &plain)],
            &[("main", main), ("a", &over)],
        ),
        (
            "an impl on another type",
            &[("main", main), ("a", &far_plain)],
            &[("main", main), ("a", &far_over)],
        ),
        (
            "a `Drop` for another type",
            &[("main", field), ("a", kept)],
            &[("main", field), ("a", &dropped)],
        ),
        (
            "what another file gives to a glob in it",
            &[
                ("main", end),
                ("a", holds),
                ("b", quiet),
                ("c", &loud),
                ("x", "pub use b::{T, new}\n"),
            ],
            &[
                ("main", end),
                ("a", holds),
                ("b", quiet),
                ("c", &loud),
                ("x", "pub use c::{T, new}\n"),
            ],
        ),
        (
            "the type of a field",
            &[("main", field), ("a", &wide)],
            &[("main", field), ("a", &small)],
        ),
        (
            "a constant in a length",
            &[("main", length), ("a", &four)],
            &[("main", length), ("a", &five)],
        ),
        (
            "an alias",
            &[("main", alias), ("a", &wide_alias)],
            &[("main", alias), ("a", &narrow_alias)],
        ),
        (
            "it hides a file",
            &[("main", hidden), ("a", call), ("b", two)],
            &[("main", hidden), ("a", &hides), ("b", two)],
        ),
        (
            "a `use` in it, through a glob",
            &[("main", glob), ("a", &from_b), ("b", two), ("c", three)],
            &[("main", glob), ("a", &from_c), ("b", two), ("c", three)],
        ),
        (
            "a `use` in it has another name",
            &[
                ("main", end),
                ("a", renames),
                ("b", quiet),
                ("c", &loud),
                ("x", "pub use b::{T, new}\n"),
            ],
            &[
                ("main", end),
                ("a", renames),
                ("b", quiet),
                ("c", &loud),
                ("x", "pub use c::{T, new}\n"),
            ],
        ),
        (
            "it is called `std`, and is of another file",
            &[("main", tries), ("a", "")],
            &[("main", tries), ("a", not_std)],
        ),
        (
            "it has another name, and its items the same text",
            &[("main", hidden), ("a", &named("m"))],
            &[("main", hidden), ("a", &named("n"))],
        ),
        (
            "it is called `std`",
            &[("main", hidden), ("a", max)],
            &[("main", hidden), ("a", &other_max)],
        ),
    ];
    for (what, before, after) in steps {
        let dir = tempfile::tempdir().expect("tempdir");
        let (first, second) = (clean_with(before, true), clean_with(after, true));
        assert!(first.run.is_some(), "{what}: {first:?}");
        assert!(second.run.is_some(), "{what}: {second:?}");
        for (files, clean) in [(before, &first), (after, &second), (before, &first)] {
            let (outcome, stats) = build_only(dir.path(), files);
            assert_eq!(&outcome, clean, "{what}: {stats:?}");
        }
    }
}

/// What a file that comes, goes or moves does to the others: each step is as a clean build.
#[test]
fn a_file_edit_reaches_what_it_changes() {
    if crate::pool::filtered() {
        return;
    }
    let of = |name: &str, value: i64| format!("pub fn {name}() -> i64 {{ {value} }}\n");
    let main = |uses: &str, value: &str| {
        format!("{uses}fn help() -> i64 {{ {value} }}\nfn main() {{ println(\"{{}}\", help()) }}\n")
    };
    let globs = main("use a::*\nuse b::*\n", "f()");
    let nested = main("use a::*\n", "c::f()");
    let inner = "pub fn h() -> i64 { b::f() }\n";
    let outer = main("", "x::h()");
    let get =
        |ty: &str| format!("impl crate::Get<{ty}> for i64 {{ fn get(&self) -> {ty} {{ 2 }} }}\n");
    let gets = main(
        "trait Get<T> { fn get(&self) -> T }\n",
        "let v = 7i64.get()\n v as i64",
    );
    let (one, two) = (of("f", 1), of("f", 2));
    let (other, small, byte) = (of("k", 3), get("i32"), get("u8"));
    let used = main("", "a::f()");
    let bounded = main("", "a::g(&a::I { i: 1 })");
    let bound = "pub struct I { pub i: i64 }\nimpl b::Tr for I {}\n\
                 pub fn g<X: b::Tr>(x: &X) -> i64 { x.tr() }\n";
    let typed = "pub struct I { pub i: i64 }\nimpl b::Tr for I {}\n\
                 pub fn g(x: &dyn b::Tr) -> i64 { x.tr() }\n";
    let wide = "pub struct T { pub x: i64 }\n";
    let narrow = "pub struct T { pub x: u8 }\n";
    let in_block = "pub fn f() -> i64 { struct S(b::T)\n\
                    impl S { fn v(&self) -> i64 { (self.0.x as u8) as i64 } }\n\
                    S(b::T { x: 1 }).v() }\n";
    let by_block = "pub fn f() -> i64 { struct S { t: u8 }\n\
                    (size_of::<S>() + size_of::<b::T>()) as i64 }\n";
    let impl_block = "pub fn f() -> i64 { struct S { t: u8 }\n\
                      impl b::Tr for S { fn tr(&self) -> i64 { 2 } }\n\
                      fn g<X: b::Tr>(x: X) -> i64 { x.tr() }\n g(S { t: 1 }) }\n";
    let held = of("h", 1);
    let empty = "pub fn k() {}\n";
    let nests = "pub mod im { pub mod b { pub fn h() -> i64 { 1 } } }\n\
                 pub fn f() -> i64 { im::b::h() }\n";
    let by_root = "pub fn f() -> i64 { b::h() }\n";
    let in_root = "pub fn f() -> i64 { struct S { n: i64 }\n S { n: b::h() }.n }\n";
    let cloned =
        "fn main() { println(\"{}\", g(1)) }\npub fn g<X: Clone>(x: X) -> X { x.clone() }\n";
    let sized = "pub struct W { pub i: i64 }\nfn main() { println(\"{}\", g(&W { i: 1 })) }\n\
                 pub fn g(w: &W) -> u8 { w.i as u8 }\n";
    let of_b = "pub trait Tr { fn tr(&self) -> i64 { 1 } }\n";
    let divides = "pub fn f() -> i64 { let n = std::env::args().count() as i64\n n / (n - 1) }\n";
    let moved = main("", "b::f()");
    let cases: &[(&str, Files, Files)] = &[
        (
            "a glob binds one more",
            &[("main", &globs), ("a", &one), ("b", &other)],
            &[("main", &globs), ("a", &one), ("b", &two)],
        ),
        (
            "a module hides a glob's",
            &[("main", &nested), ("a/mod", &other), ("a/c", &one)],
            &[
                ("main", &nested),
                ("a/mod", &other),
                ("a/c", &one),
                ("c", &other),
            ],
        ),
        (
            "a child hides the root's",
            &[("main", &outer), ("x/mod", inner), ("b", &one)],
            &[
                ("main", &outer),
                ("x/mod", inner),
                ("b", &one),
                ("x/b", &other),
            ],
        ),
        (
            "a child hides the root's in a signature",
            &[("main", &bounded), ("a/mod", bound), ("b", of_b)],
            &[
                ("main", &bounded),
                ("a/mod", bound),
                ("b", of_b),
                ("a/b", &other),
            ],
        ),
        (
            "a child hides the root's in a block's type",
            &[("main", &used), ("a/mod", in_block), ("b", wide)],
            &[
                ("main", &used),
                ("a/mod", in_block),
                ("b", wide),
                ("a/b", &other),
            ],
        ),
        (
            "a child hides the root's beside a block's type",
            &[("main", &used), ("a/mod", by_block), ("b", wide)],
            &[
                ("main", &used),
                ("a/mod", by_block),
                ("b", wide),
                ("a/b", narrow),
            ],
        ),
        (
            "a child hides the root's in a block's impl",
            &[("main", &used), ("a/mod", impl_block), ("b", of_b)],
            &[
                ("main", &used),
                ("a/mod", impl_block),
                ("b", of_b),
                ("a/b", &other),
            ],
        ),
        (
            "a module without a parent takes the place of the root's",
            &[("main", &used), ("a/mod", by_root), ("b", &held)],
            &[
                ("main", &used),
                ("a/mod", by_root),
                ("b", &held),
                ("c/b", empty),
            ],
        ),
        (
            "a module without a parent takes it from a block's",
            &[("main", &used), ("a/mod", in_root), ("b", &held)],
            &[
                ("main", &used),
                ("a/mod", in_root),
                ("b", &held),
                ("c/b", empty),
            ],
        ),
        (
            "a file has the path of a nested inline module",
            &[("main", &used), ("a/mod", nests)],
            &[("main", &used), ("a/mod", nests), ("a/im/b", empty)],
        ),
        (
            "a second file has the path of a module",
            &[("main", &moved), ("b/mod", &one)],
            &[("main", &moved), ("b/mod", &one), ("b", &other)],
        ),
        (
            "a module hides a trait of the prelude",
            &[("main", cloned)],
            &[("main", cloned), ("Clone", &other)],
        ),
        (
            "a module hides a type beside it",
            &[("main", sized)],
            &[("main", sized), ("W", &other)],
        ),
        (
            "a child hides the root's in a type",
            &[("main", &bounded), ("a/mod", typed), ("b", of_b)],
            &[
                ("main", &bounded),
                ("a/mod", typed),
                ("b", of_b),
                ("a/b", &other),
            ],
        ),
        (
            "an impl makes a call ambiguous",
            &[("main", &gets), ("a", &small)],
            &[("main", &gets), ("a", &small), ("b", &byte)],
        ),
        (
            "a file is gone",
            &[("main", &used), ("a", &one)],
            &[("main", &used), ("b", &one)],
        ),
        (
            "a panic names the new file",
            &[("main", &used), ("a", divides)],
            &[("main", &moved), ("b", divides)],
        ),
    ];
    for (name, before, after) in cases {
        let dir = tempfile::tempdir().expect("tempdir");
        for files in [before, after, before] {
            let (outcome, stats) = build_only(dir.path(), files);
            assert_eq!(outcome, clean_with(files, true), "{name}: {stats:?}");
        }
        assert_ne!(clean_with(before, true), clean_with(after, true), "{name}");
        assert!(clean_with(before, true).run.is_some(), "{name}");
    }
}

/// How a value of `Held` gets to those of [`READERS`].
const PATHS: &str = r#"use types::*
pub struct Outer { pub inner: Held }
pub struct Ptr { held: Held }
impl std::ops::Deref for Ptr {
    type Target = Held
    fn deref(&self) -> &Held { &self.held }
}
pub struct Walk { left: i64 }
impl Iterator for Walk {
    type Item = Held
    fn next(&mut self) -> Option<Held> { None }
}
impl std::ops::Add for Walk {
    type Output = Held
    fn add(self, other: Walk) -> Held { made() }
}
pub trait Give {
    type Out
    fn give(&self) -> Self::Out
}
impl Give for Walk {
    type Out = Held
    fn give(&self) -> Held { made() }
}
pub fn text() -> String { "a".to_string() }
pub fn outer() -> Outer { Outer { inner: made() } }
pub fn ptr() -> Ptr { Ptr { held: made() } }
pub fn walk() -> Walk { Walk { left: 0 } }
pub fn hidden() -> impl Iterator<Item = Held> { walk() }
pub fn with<R, F>(f: F) -> R where F: Fn(&Held) -> R { f(&made()) }
pub fn given<G>(g: G) -> G::Out where G: Give { g.give() }
"#;

const READERS: &str = r#"use paths::*
use types::*
fn nested() { let n: u8 = outer().inner.len }
fn through() { let n: u8 = ptr().len }
fn item() { for i in walk() { let n: u8 = i.len } }
fn opaque() { for i in hidden() { let n: u8 = i.len } }
fn operator() { let n: u8 = (walk() + walk()).len }
fn projected() { let n: u8 = given(walk()).len }
fn called() { let n: u8 = with(fn(h) { h.len }) }
fn column() { let mut v = HeldVec::new(); let n: u8 = v.len.pop().unwrap() }
fn apart() -> i64 { 1 }
fn main() { println("ran") }
"#;

/// The methods of two impls in one module, for types of one name, share a path: once the indices
/// move, nothing says which one an entry of the last graph was.
#[test]
fn moved_methods_of_one_path_are_not_guessed() {
    if crate::pool::filtered() {
        return;
    }
    let text = |top: &str, add: i64| {
        format!(
            r#"{top}
mod a {{
    pub struct E {{ pub n: u8 }}
}}
mod b {{
    pub struct E {{ pub n: i64 }}
}}
trait Size {{
    fn size(&self) -> i64
}}
impl Size for a::E {{
    fn size(&self) -> i64 {{ self.n as i64 }}
}}
impl Size for b::E {{
    fn size(&self) -> i64 {{ self.n as i64 }}
}}
fn main() {{
    println("{{}} {{}}", a::E {{ n: 1 }}.size() + {add}, b::E {{ n: 1000 }}.size())
}}
"#
        )
    };
    let dir = tempfile::tempdir().expect("tempdir");
    build(dir.path(), &text("", 0));
    let above = "fn unused(n: i64) -> i64 { n }";
    let steps = [
        ("", 1, true),
        (above, 1, false),
        (above, 2, true),
        ("", 3, false),
    ];
    for (top, add, partial) in steps {
        let (outcome, stats) = build(dir.path(), &text(top, add));
        assert_eq!(outcome, clean(&text(top, add)), "{top} {add}: {stats:?}");
        assert_eq!(printed(&outcome), format!("{} 1000\n", 1 + add));
        assert_eq!(stats.mono_partial, partial, "{top} {add}: {stats:?}");
    }
}

/// A lifetime in a type's arguments is no part of its instance's name: the second build knows
/// the function by its erased one.
#[test]
fn an_instance_named_with_a_lifetime_rebuilds_partially() {
    if crate::pool::filtered() {
        return;
    }
    let before = "\
use std::collections::HashMap

struct Table { all: HashMap<i64, String> }

struct Clear<'a>(&'a mut Table)

impl Drop for Clear<'_> {
    fn drop(&mut self) {
        for (_, text) in self.0.all.drain() {
            println(\"{text}\")
        }
    }
}

fn edited() -> i64 { 1 }

fn main() {
    let mut table = Table { all: HashMap::new() }
    table.all.insert(edited(), \"a\".to_string())
    let _clear = Clear(&mut table)
}
";
    let after = before.replacen("i64 { 1 }", "i64 { 2 }", 1);
    stays_partial(before, &after);
}

/// An edit that adds code leaves the later functions of the file alone, also those that call
/// a method of a trait in scope.
#[test]
fn an_edit_leaves_later_users_of_a_trait_clean() {
    if crate::pool::filtered() {
        return;
    }
    let before = "\
mod shapes {
    pub trait Area {
        fn area(&self) -> i64
    }
    impl Area for i64 {
        fn area(&self) -> i64 { *self * *self }
    }
}

use shapes::Area

fn number() -> i64 { 1 }

fn square(side: i64) -> i64 { side.area() }

fn main() {
    println(\"{} {}\", number(), square(3) + 4i64.area())
}
";
    let after = before.replacen("{ 1 }", "{ let one = 1; one }", 1);
    let stats = stays_partial(before, &after);
    assert_eq!(stats.invalidated, 1, "{stats:?}");
}

/// Whether a call by value drops its closure after is known also for one that another function
/// returns, which this build may not have lowered yet.
#[test]
fn a_returned_closure_called_once_rebuilds_partially() {
    if crate::pool::filtered() {
        return;
    }
    let before = "\
struct Noisy { id: i64 }

impl Drop for Noisy {
    fn drop(&mut self) { println(\"drop {}\", self.id) }
}

fn once<F>(f: F) -> i64 where F: FnOnce(i64) -> i64 {
    f(1)
}

fn make(noisy: Noisy) -> impl Fn(i64) -> i64 {
    move fn(x) { x + noisy.id }
}

fn main() {
    println(\"{}\", once(make(Noisy { id: 7 })))
}
";
    stays_partial(before, &before.replacen("f(1)", "f(2)", 1));
}

/// Two functions of one name in a file have their line in their keys. When an edit above moves
/// them, their closures still are what the last check found.
#[test]
fn closures_of_functions_with_one_name_keep_their_keys_when_moved() {
    if crate::pool::filtered() {
        return;
    }
    let before = "\
struct Left<V> { value: Option<V> }

struct Right<V> { value: Option<V> }

fn number() -> i64 { 1 }

impl<V> Left<V> {
    fn or(self, other: V) -> V {
        self.value.unwrap_or_else(fn() { other })
    }
    fn names(&self, all: &Vec<i64>) -> Vec<String> {
        all.iter().map(fn(one) { one.to_string() }).collect()
    }
}

impl<V> Right<V> {
    fn or(self, other: V) -> V {
        self.value.unwrap_or_else(fn() { other })
    }
    fn names(&self, all: &Vec<i64>) -> Vec<String> {
        all.iter().map(fn(one) { format(\"{one}!\") }).collect()
    }
}

fn main() {
    let left = Left { value: None }
    let right = Right { value: Some(3) }
    println(\"{:?} {:?} {}\", left.names(&vec![1]), right.names(&vec![2]), number())
    println(\"{} {}\", left.or(\"a\".to_string()), right.or(4))
}
";
    let after = before.replacen("{ 1 }", "{\n    let one = 1\n    one\n}", 1);
    stays_partial(before, &after);
}

/// A body with warnings and no error is not checked again: a front-end
/// warning is reported by every build anyway, and a body's own is kept
/// with its key and reported from there, wherever the body has moved to.
#[test]
fn a_warning_does_not_keep_its_body_dirty() {
    if crate::pool::filtered() {
        return;
    }
    let text = "\
fn spelled(x: i32) -> i32 {
    let y = x + 1;
    y
}

fn tailed(x: i32) -> i32 {
    fn inner(y: i32) {
        println(\"{}\", y & 3)
        return
    }
    inner(x)
    return x & 3
}

fn plain(x: i32) -> i32 {
    x + 10
}

fn main() {
    println(\"{} {} {}\", spelled(1), tailed(7), plain(2))
}
";
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, _) = build(dir.path(), text);
    assert_eq!(first, clean(text));
    assert_eq!(
        first.diagnostics.matches("warning[W0006]").count(),
        3,
        "{}",
        first.diagnostics
    );
    let mut edited = text.to_string();
    for (from, to) in [
        ("x + 10", "x + 20"),
        ("fn spelled", "// a line above both\nfn spelled"),
        ("x + 20", "x + 30"),
    ] {
        edited = edited.replacen(from, to, 1);
        let (outcome, stats) = build(dir.path(), &edited);
        assert_eq!(outcome, clean(&edited), "{to}");
        assert!(stats.invalidated <= 1, "{to}: {stats:?}");
    }
    // Fixed, the warning is gone from the next build too.
    let fixed = edited.replacen("        return\n    }\n", "    }\n", 1);
    let (outcome, _) = build(dir.path(), &fixed);
    assert_eq!(outcome, clean(&fixed));
    assert_eq!(outcome.diagnostics.matches("warning[W0006]").count(), 2);
}

/// Each codegen unit's key in the last build's manifest.
fn units(dir: &Path) -> std::collections::BTreeMap<String, String> {
    let text = fs::read(dir.join("out/.incremental/manifest.json")).expect("a manifest");
    let manifest: serde_json::Value = serde_json::from_slice(&text).expect("json");
    manifest["cgus"]
        .as_object()
        .expect("cgus")
        .iter()
        .map(|(name, unit)| (name.clone(), unit[0].as_str().expect("key").to_string()))
        .collect()
}

const UNRELATED: &str = "pub fn run() {\n    println(\"{}\", 9)\n}\n";
const MAIN: &str = "fn main() {\n    b::run()\n    c::run()\n}\n";

/// Builds `a` and `b` (with [`UNRELATED`] as `c` and [`MAIN`]), then each
/// `(a, b)` edit in turn in the same directory: every build reports and
/// runs as a clean one. Returns each rebuild's stats and the units whose
/// keys it kept.
fn edits(a: &str, b: &str, then: &[(&str, &str)]) -> Vec<(IncrementalStats, Vec<String>)> {
    let dir = tempfile::tempdir().expect("tempdir");
    let files = [("a", a), ("b", b), ("c", UNRELATED), ("main", MAIN)];
    let (first, _) = build_with(dir.path(), &files, true);
    assert_eq!(first, clean_with(&files, true));
    let mut out = Vec::new();
    for (a, b) in then {
        let before = units(dir.path());
        let files = [("a", *a), ("b", *b), ("c", UNRELATED), ("main", MAIN)];
        let (outcome, stats) = build_with(dir.path(), &files, true);
        assert_eq!(outcome, clean_with(&files, true), "{a}\n{b}");
        let after = units(dir.path());
        let kept = after
            .iter()
            .filter(|(name, key)| before.get(*name) == Some(*key))
            .map(|(name, _)| name.clone())
            .collect();
        out.push((stats, kept));
    }
    out
}

/// Whether `unit` (`main` for the root module) is among `kept`.
fn kept(kept: &[String], unit: &str) -> bool {
    let name = if unit == "main" {
        "pkg".to_string()
    } else {
        format!("pkg::{unit}")
    };
    kept.contains(&name)
}

/// What the clauses of an impl's method are compared with is in other files than the impl:
/// the trait's clause, a struct's bound, its variance, what another impl gives. Each edit
/// there is refused as in a clean build, and accepted again when it is taken back.
#[test]
fn the_clauses_of_an_impls_method_are_compared_again_when_what_they_ask_changes() {
    if crate::pool::filtered() {
        return;
    }
    let cases = [
        (
            "E0756",
            "pub trait M {\n    fn m<I>(&self, i: I) where I: Iterator<Item = u8>\n}\n",
            "pub trait M {\n    fn m<I>(&self, i: I) where I: Iterator\n}\n",
            "impl a::M for K {\n    fn m<I>(&self, i: I) where I: Iterator, I::Item: Copy {}\n",
        ),
        (
            "E0756",
            "pub struct H<'c, T> where T: 'c {\n    pub x: T\n    pub n: &'c u8\n}\n\n\
             pub trait M<'c> {\n    fn m<T>(&self, h: H<'c, T>)\n}\n",
            "pub struct H<'c, T> {\n    pub x: T\n    pub n: &'c u8\n}\n\n\
             pub trait M<'c> {\n    fn m<T>(&self, h: H<'c, T>)\n}\n",
            "impl<'c> a::M<'c> for K {\n    fn m<T>(&self, h: a::H<'c, T>) where T: 'c {}\n",
        ),
        (
            "E0805",
            "pub struct W<'a> {\n    pub x: Option<&'a str>\n}\n\n\
             pub trait M {\n    fn m<'b, F>(&self, f: F, x: &'b str) where F: Fn(W<'b>)\n}\n",
            "pub struct W<'a> {\n    pub x: Option<std::cell::Cell<&'a str>>\n}\n\n\
             pub trait M {\n    fn m<'b, F>(&self, f: F, x: &'b str) where F: Fn(W<'b>)\n}\n",
            "impl a::M for K {\n    fn m<'b, F>(&self, f: F, x: &'b str) where F: Fn(a::W<'static>) {}\n",
        ),
        (
            "E0756",
            "pub trait Conv<X> {}\n\npub trait Tr {\n    type Out\n}\n\nimpl Tr for u8 {\n    type Out = u8\n}\n\n\
             pub trait M {\n    fn m<T>(&self, t: T) where T: Conv<u8>\n}\n",
            "pub trait Conv<X> {}\n\npub trait Tr {\n    type Out\n}\n\nimpl Tr for u8 {\n    type Out = u16\n}\n\n\
             pub trait M {\n    fn m<T>(&self, t: T) where T: Conv<u8>\n}\n",
            "impl a::M for K {\n    fn m<T>(&self, t: T) where T: a::Conv<<u8 as a::Tr>::Out> {}\n",
        ),
    ];
    for (code, good, bad, method) in cases {
        let b = format!(
            "struct K {{}}\n\n{method}}}\n\n\
             pub fn run() {{\n    let _ = K {{}}\n    println(\"{{}}\", 7)\n}}\n"
        );
        let dir = tempfile::tempdir().expect("tempdir");
        for (step, a) in [good, bad, good, bad].into_iter().enumerate() {
            let files = [("a", a), ("b", &b), ("c", UNRELATED), ("main", MAIN)];
            let (outcome, _) = build_with(dir.path(), &files, true);
            assert_eq!(outcome, clean_with(&files, true), "step {step}: {a}\n{b}");
            let refused = outcome.diagnostics.contains(code);
            assert_eq!(
                refused,
                a == bad,
                "step {step}: {a}\n{b}\n{}",
                outcome.diagnostics
            );
            assert_eq!(outcome.run.is_some(), a == good, "step {step}: {a}\n{b}");
        }
    }
}

#[test]
fn a_signature_edit_rechecks_its_users_only() {
    if crate::pool::filtered() {
        return;
    }
    let a = "pub fn f(x: i32) -> i32 {\n    x + 1\n}\n\npub fn g() -> i32 {\n    7\n}\n";
    let b = "pub fn run() {\n    println(\"{} {}\", a::f(3), a::g())\n}\n";
    let edited = a.replace("fn f(x: i32) -> i32", "fn f(x: i64) -> i64");
    let runs = edits(a, b, &[(&edited, b)]);
    let (stats, units) = &runs[0];
    // `f` (its signature) and `b::run` (it names `f`).
    assert_eq!(stats.invalidated, 2, "{stats:?}");
    assert!(kept(units, "c") && kept(units, "main"), "{units:?}");
    assert!(!kept(units, "a") && !kept(units, "b"), "{units:?}");
}

#[test]
fn a_field_type_edit_rebuilds_every_user_of_the_layout() {
    if crate::pool::filtered() {
        return;
    }
    // `b` never names `S` or `W`: it reaches `W` through `make`.
    let a =
        "pub struct S {\n    pub v: i32\n}\n\npub struct W {\n    pub s: S\n    pub k: i32\n}\n\n\
             pub fn make() -> W {\n    W { s: S { v: 1 }, k: 2 }\n}\n";
    let b = "pub fn run() {\n    let w = a::make()\n    println(\"{}\", w.k)\n}\n";
    let edited = a.replace("pub v: i32", "pub v: i64");
    let runs = edits(a, b, &[(&edited, b), (a, b)]);
    for (stats, units) in &runs {
        assert!(stats.invalidated >= 2, "{stats:?}");
        assert!(kept(units, "c") && kept(units, "main"), "{units:?}");
        assert!(!kept(units, "b"), "{units:?}");
    }
}

#[test]
fn a_generic_instance_follows_its_type_arguments_layout() {
    if crate::pool::filtered() {
        return;
    }
    // `a::get::<b::P>` is built in `a`'s unit, whose bodies never change.
    let a = "pub fn get<T>(x: T) -> T {\n    x\n}\n";
    let b = "struct P {\n    v: i32\n    w: i32\n}\n\n\
             pub fn run() {\n    let p = a::get(P { v: 1, w: 2 })\n    println(\"{} {}\", p.v, p.w)\n}\n";
    let edited = b.replace("v: i32", "v: i64");
    let runs = edits(a, b, &[(a, &edited)]);
    let (stats, units) = &runs[0];
    assert!(!kept(units, "a"), "{units:?}");
    assert!(kept(units, "c"), "{units:?} {stats:?}");
}

#[test]
fn adding_changing_and_removing_impls_is_picked_up() {
    if crate::pool::filtered() {
        return;
    }
    let a = "pub struct D {\n    pub n: i32\n}\n\npub fn make() -> D {\n    D { n: 5 }\n}\n\n\
             pub trait Named {\n    fn name(&self) -> i32 {\n        1\n    }\n}\n";
    let b = "use pkg::a::Named\n\npub fn run() {\n    let d = a::make()\n    println(\"{} {}\", d.n, d.name())\n}\n";
    let named = format!("{a}\nimpl Named for D {{}}\n");
    let dropped = format!("{named}\nimpl Drop for D {{\n    fn drop(&mut self) {{\n        println(\"bye\")\n    }}\n}}\n");
    let renamed = dropped.replace(
        "impl Named for D {}",
        "impl Named for D {\n    fn name(&self) -> i32 {\n        2\n    }\n}",
    );
    // Without the impl, `b` does not compile; each step must match a clean build.
    let runs = edits(
        &named,
        b,
        &[(&dropped, b), (&renamed, b), (a, b), (&named, b)],
    );
    for (stats, units) in &runs {
        assert!(kept(units, "c"), "{units:?} {stats:?}");
    }
}

/// An alias moves the impl written on it to another type.
#[test]
fn an_alias_edit_moves_its_impls() {
    if crate::pool::filtered() {
        return;
    }
    let a = "pub struct P {}\n\npub struct R {}\n\npub type Q = P\n\n\
             pub trait Tag {\n    fn tag() -> i32 {\n        1\n    }\n}\n\n\
             impl Tag for P {}\n\nimpl Tag for R {}\n\n\
             impl Q {\n    pub fn tag() -> i32 {\n        2\n    }\n}\n";
    let b = "use pkg::a::{P, R, Tag}\n\n\
             pub fn run() {\n    println(\"{} {}\", P::tag(), R::tag())\n}\n";
    let moved = a.replace("Q = P", "Q = R");
    edits(a, b, &[(&moved, b), (a, b)]);
}

#[test]
fn a_const_edit_rebuilds_its_users() {
    if crate::pool::filtered() {
        return;
    }
    let a = "pub const N: i32 = 3\n";
    let b = "pub fn run() {\n    println(\"{}\", a::N)\n}\n";
    let runs = edits(a, b, &[(&a.replace("= 3", "= 4"), b)]);
    let (stats, units) = &runs[0];
    // `N`'s initializer and `b::run`.
    assert_eq!(stats.invalidated, 2, "{stats:?}");
    assert!(kept(units, "c") && !kept(units, "b"), "{units:?}");
}

#[test]
fn a_use_edit_rebinds_the_name() {
    if crate::pool::filtered() {
        return;
    }
    let a = "pub fn pick() -> i32 {\n    1\n}\n\npub fn other() -> i32 {\n    2\n}\n";
    let b = "use pkg::a::pick\n\npub fn run() {\n    println(\"{}\", pick())\n}\n";
    let swapped = b.replace("use pkg::a::pick", "use pkg::a::other as pick");
    let runs = edits(a, b, &[(a, &swapped), (a, b)]);
    for (stats, units) in &runs {
        assert!(kept(units, "c") && !kept(units, "b"), "{units:?} {stats:?}");
    }
}

#[test]
fn a_generic_signature_edit_reaches_its_callers() {
    if crate::pool::filtered() {
        return;
    }
    let a = "pub fn first<T>(x: T, y: T) -> T {\n    x\n}\n";
    let b = "pub fn run() {\n    println(\"{}\", a::first(1, 2))\n}\n";
    let swapped = a.replace("(x: T, y: T)", "(y: T, x: T)");
    // One parameter fewer: an error in `b`, which no cached verdict may hide.
    let fewer = a.replace("x: T, y: T", "x: T");
    let runs = edits(a, b, &[(&swapped, b), (&fewer, b), (a, b)]);
    assert!(kept(&runs[0].1, "c"), "{:?}", runs[0]);
}

#[test]
fn reordering_items_builds_as_clean() {
    if crate::pool::filtered() {
        return;
    }
    let a = "pub struct S {\n    pub v: i32\n}\n\npub fn f() -> S {\n    S { v: 4 }\n}\n\n\
             pub fn g(s: S) -> i32 {\n    s.v * 2\n}\n";
    let b = "pub fn run() {\n    println(\"{}\", a::g(a::f()))\n}\n";
    let reordered =
        "pub fn g(s: S) -> i32 {\n    s.v * 2\n}\n\npub fn f() -> S {\n    S { v: 4 }\n}\n\n\
                     pub struct S {\n    pub v: i32\n}\n";
    let runs = edits(a, b, &[(reordered, b), (a, b)]);
    for (stats, units) in &runs {
        assert!(kept(units, "c") && kept(units, "b"), "{units:?} {stats:?}");
    }
}

/// [`build_with`] through `resident`, as a daemon builds.
fn build_kept(
    dir: &Path,
    files: &[(&str, &str)],
    resident: &mut Option<Resident>,
) -> (Outcome, ResidentStats) {
    let (outcome, stats, _) = build_kept_counted(dir, files, resident);
    (outcome, stats)
}

/// [`build_kept`], with what the build reused.
fn build_kept_counted(
    dir: &Path,
    files: &[(&str, &str)],
    resident: &mut Option<Resident>,
) -> (Outcome, ResidentStats, IncrementalStats) {
    build_kept_as(dir, files, resident, Emit::Exe)
}

/// [`build_kept_counted`] emitting `emit`.
fn build_kept_as(
    dir: &Path,
    files: &[(&str, &str)],
    resident: &mut Option<Resident>,
    emit: Emit,
) -> (Outcome, ResidentStats, IncrementalStats) {
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("create src");
    for (module, text) in files {
        fs::write(src.join(format!("{module}.shiba")), text).expect("write a file");
    }
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let mut package = PackageSource::load("app", dir).expect("load the package");
    package.add_dependency("std", &std_path).expect("load std");
    let options = Options {
        root: dir.to_path_buf(),
        out_dir: dir.join("out"),
        emit,
        profile: Profile::Debug,
        incremental: true,
        std_path: Some(std_path.clone()),
        allow_unsandboxed_build: true,
        ..Options::default()
    };
    let mut session = Session::with_resident(options, resident.take());
    session.verify_mono();
    let result = session.compile_package(&package);
    let diagnostics = session
        .render_diagnostics()
        .replace(&dir.display().to_string(), "<dir>");
    let run = result
        .ok()
        .and_then(|artifacts| artifacts.output)
        .map(|exe| {
            let output = Command::new(exe).output().expect("run the program");
            (
                String::from_utf8_lossy(&output.stdout).to_string(),
                String::from_utf8_lossy(&output.stderr).to_string(),
                output.status.code(),
            )
        });
    let counted = session.incremental_stats();
    *resident = session.take_resident();
    drop(session);
    let kept = resident.as_ref().expect("the resident state");
    drop(kept.take_graves());
    (Outcome { diagnostics, run }, kept.stats(), counted)
}

/// In a daemon, a kept package and global context do not stop mono
/// starting from the last build's instances, and a file the session kept
/// does not look edited the first time it is not parsed.
#[test]
fn a_resident_build_collects_only_what_an_edit_reaches() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let mut resident = Some(Resident::new());
    let mut helper = "x + 1".to_string();
    for step in 0..5 {
        let a = KEPT_A.replace("FIRST", "v + 1");
        let b = KEPT_B.replace("HELPER", &helper);
        let files = [
            ("a", a.as_str()),
            ("b", &b),
            ("c", UNRELATED),
            ("main", KEPT_MAIN),
        ];
        let (outcome, kept, stats) = build_kept_counted(dir.path(), &files, &mut resident);
        assert_eq!(outcome, clean_with(&files, true), "step {step}");
        // From the second build on: a kept file's bodies have the keys they
        // had when it was parsed.
        assert_eq!(stats.mono_partial, step > 0, "step {step}: {stats:?}");
        assert_eq!(kept.resolve_reused, step > 0, "step {step}: {kept:?}");
        // Longer each time, so what follows it moves.
        helper = format!("let y{step} = x\n    {helper}");
    }
}

const KEPT_A: &str = "\
pub fn apply<F>(f: F, v: i32) -> i32 where F: Fn(i32) -> i32 {
    f(v)
}

pub fn first(v: i32) -> i32 {
    FIRST
}

pub fn later(v: i32) -> i32 {
    let add = fn(y: i32) -> i32 { y + v }
    apply(add, 1)
}
";

const KEPT_B: &str = "\
pub fn helper(x: i32) -> i32 {
    HELPER
}

pub fn boom(v: i32) -> i32 {
    if v > 4 {
        panic(\"boom\")
    }
    v
}
";

const KEPT_MAIN: &str = "\
fn main() {
    println(\"{} {}\", a::first(1), a::later(2))
    c::run()
    println(\"{}\", b::boom(b::helper(4)))
}
";

#[test]
fn a_resident_build_after_body_edits_matches_a_clean_one() {
    if crate::pool::filtered() {
        return;
    }
    let first = "v + 1";
    let helper = "x + 1";
    // (a's `first`, b's `helper`, c, whether the package was reused)
    let steps = [
        (first, helper, UNRELATED, false),
        // Longer bodies in two files: what follows them moves, and so does
        // the panic's line.
        (
            "let w = v\n    w + 1",
            "let y = x\n    let z = y\n    z + 1",
            UNRELATED,
            true,
        ),
        // A closure added in `a`, and `c` edited: every later body is
        // lowered again.
        (
            "apply(fn(y: i32) -> i32 { y * 2 }, v)",
            helper,
            "pub fn run() {\n    println(\"{}\", 10)\n}\n",
            true,
        ),
        // The closure removed, and a type error inside a body.
        (first, "let s: i32 = \"x\"\n    x", UNRELATED, true),
        (first, "x - 1", UNRELATED, true),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let mut resident = Some(Resident::new());
    for (index, (first, helper, c, reused)) in steps.into_iter().enumerate() {
        let a = KEPT_A.replace("FIRST", first);
        let b = KEPT_B.replace("HELPER", helper);
        let files = [("a", a.as_str()), ("b", &b), ("c", c), ("main", KEPT_MAIN)];
        let (outcome, stats) = build_kept(dir.path(), &files, &mut resident);
        assert_eq!(outcome, clean_with(&files, true), "step {index}");
        assert_eq!(stats.resolve_reused, reused, "step {index}: {stats:?}");
    }
}

/// A file `include_str` read is an input, so editing it alone rebuilds
/// what read it — through the cache and through the daemon alike.
#[test]
fn an_edit_to_an_included_file_rebuilds() {
    if crate::pool::filtered() {
        return;
    }
    const MAIN: &str = "fn main() {\n    println(\"{}\", include_str(\"data.txt\"))\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(src.join("data.txt"), "one").expect("write the data");
    let (first, _) = build(dir.path(), MAIN);
    assert_eq!(printed(&first), "one\n", "{}", first.diagnostics);
    fs::write(src.join("data.txt"), "two").expect("write the data");
    let (second, _) = build(dir.path(), MAIN);
    assert_eq!(printed(&second), "two\n", "{}", second.diagnostics);
}

/// The same edit with the daemon on: the kept AST must be dropped when the
/// file its includes read changed.
#[test]
fn an_edit_to_an_included_file_rebuilds_with_a_resident() {
    if crate::pool::filtered() {
        return;
    }
    const MAIN: &str = "fn main() {\n    println(\"{}\", include_str(\"data.txt\"))\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    let mut resident = Some(Resident::new());
    fs::write(src.join("data.txt"), "one").expect("write the data");
    let (first, _) = build_kept(dir.path(), &[("main", MAIN)], &mut resident);
    assert_eq!(printed(&first), "one\n", "{}", first.diagnostics);
    fs::write(src.join("data.txt"), "two").expect("write the data");
    let (second, _) = build_kept(dir.path(), &[("main", MAIN)], &mut resident);
    assert_eq!(printed(&second), "two\n", "{}", second.diagnostics);
}

/// A const or static that holds what an include read is used from another file, or is
/// an object of its own: neither text says that the file changed.
#[test]
fn an_edit_to_an_included_file_rebuilds_what_reads_its_const() {
    if crate::pool::filtered() {
        return;
    }
    let read = "include_str(\"data.txt\")";
    let shapes = [
        ("a const", format!("pub const A: &str = {read}"), "data::A"),
        ("a static", format!("pub static A: &str = {read}"), "data::A"),
        ("a const of a const", format!("const B: &str = {read}\n\npub const A: &str = B"), "data::A"),
        ("a const fn", format!("pub const fn a() -> &'static str {{\n    {read}\n}}"), "data::a()"),
        ("an associated const", format!("pub struct S\n\nimpl S {{\n    pub const A: &str = {read}\n}}"), "data::S::A"),
        ("a trait's const", format!("pub trait T {{\n    const A: &str = {read}\n}}\n\nimpl T for u8 {{}}\n\npub fn a<X>(_x: X) -> &'static str where X: T {{\n    X::A\n}}"), "data::a(1u8)"),
        ("a length", format!("const N: usize = {read}.len()\n\npub fn a() -> [u8; N] {{\n    [0; N]\n}}"), "data::a().len()"),
        ("an impl of another file's trait", format!("use tr::T\n\nimpl T for u8 {{\n    const A: &str = {read}\n}}"), "<u8 as tr::T>::A"),
        ("an impl on another file's type", format!("use tr::S\n\nimpl S {{\n    pub const A: &str = {read}\n}}"), "tr::S::A"),
        ("two consts", format!("pub const A: &str = {read}\n\npub const Z: i64 = 1"), "format(\"{}{}\", data::A, data::Z)"),
    ];
    for (shape, data, value) in &shapes {
        let main = format!("fn main() {{\n    println(\"{{}}\", {value})\n}}\n");
        let tr = "pub trait T {\n    const A: &str\n}\n\npub struct S\n";
        let files = [("main", main.as_str()), ("data", data.as_str()), ("tr", tr)];
        let put = |dir: &Path, text: &str| {
            fs::create_dir_all(dir.join("src")).expect("create src");
            fs::write(dir.join("src/data.txt"), text).expect("write the data");
        };
        let texts = ["one", "three"];
        let clean = texts.map(|text| {
            let dir = tempfile::tempdir().expect("tempdir");
            put(dir.path(), text);
            let clean = build_with(dir.path(), &files, true).0;
            assert_ne!(printed(&clean), "", "{shape}: {}", clean.diagnostics);
            clean
        });
        for resident in [false, true] {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut kept = resident.then(Resident::new);
            for (text, clean) in texts.iter().zip(&clean) {
                put(dir.path(), text);
                let outcome = if resident {
                    build_kept(dir.path(), &files, &mut kept).0
                } else {
                    build_with(dir.path(), &files, true).0
                };
                assert_eq!(outcome, *clean, "{shape}, resident {resident}, {text}");
            }
        }
    }
}

/// An impl on a type of another file is no item of its own: what uses it follows what
/// the impl names.
#[test]
fn an_impl_on_another_files_type_follows_what_it_names() {
    if crate::pool::filtered() {
        return;
    }
    let shapes = [
        ("a const", "use tr::T\n\nimpl T for u8 {\n    type Out = i64\n    const A: i64 = z::Z\n    fn o(&self) -> i64 {\n        1\n    }\n}\n", "<u8 as tr::T>::A"),
        ("an impl in a module", "pub mod m {\n    use tr::T\n\n    impl T for u8 {\n        type Out = z::X\n        const A: i64 = 1\n        fn o(&self) -> z::X {\n            z::mk()\n        }\n    }\n}\n", "size(&1u8.o())"),
        ("a result's layout", "use tr::T\n\nimpl T for u8 {\n    type Out = z::X\n    const A: i64 = 1\n    fn o(&self) -> z::X {\n        z::mk()\n    }\n}\n", "size(&tr::T::o(&1u8))"),
    ];
    let zs = [
        "pub const Z: i64 = 1\n\npub struct X {\n    pub a: u8\n}\n\npub fn mk() -> X {\n    X { a: 1 }\n}\n",
        "pub const Z: i64 = 2\n\npub struct X {\n    pub a: [u8; 9]\n}\n\npub fn mk() -> X {\n    X { a: [1; 9] }\n}\n",
    ];
    let tr = "pub trait T {\n    type Out\n    const A: i64\n    fn o(&self) -> Self::Out\n}\n";
    for (shape, data, value) in shapes {
        let main = format!("use tr::T\n\nfn size<X>(_t: &X) -> usize {{\n    std::mem::size_of::<X>()\n}}\n\nfn main() {{\n    println(\"{{}} {{}}\", {value}, size(&1))\n}}\n");
        for resident in [false, true] {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut kept = resident.then(Resident::new);
            for z in zs {
                let files = [
                    ("main", main.as_str()),
                    ("data", data),
                    ("tr", tr),
                    ("z", z),
                ];
                let outcome = if resident {
                    build_kept(dir.path(), &files, &mut kept).0
                } else {
                    build_with(dir.path(), &files, true).0
                };
                let clean = clean_with(&files, true);
                assert_ne!(printed(&clean), "", "{shape}: {}", clean.diagnostics);
                assert_eq!(outcome, clean, "{shape}, resident {resident}");
            }
        }
    }
}

/// A trait, its impl and a reader of the constant are in three files: an edit of either of
/// the first two reports a type that is no longer the trait's, and the next one takes it back.
#[test]
fn an_edit_of_an_impls_const_type_compares_it_again() {
    if crate::pool::filtered() {
        return;
    }
    const MAIN: &str = "fn main() {\n    println(\"{}\", user::get::<data::P>())\n}\n";
    let trait_of = |ty: &str| format!("pub trait K {{\n    const C: {ty}\n}}\n");
    let data_of = |given: &str| {
        format!("use tr::K\n\npub struct P {{}}\n\nimpl K for P {{\n    const C: {given}\n}}\n")
    };
    let user_of =
        |ty: &str| format!("use tr::K\n\npub fn get<T>() -> {ty} where T: K {{\n    T::C\n}}\n");
    // The trait's type, the impl's and the reader's.
    let steps = [
        ("i32", "i32 = 1", "i32", "1\n"),
        ("i32", "&'static str = \"abc\"", "i32", ""),
        ("i32", "i32 = 2", "i32", "2\n"),
        ("i64", "i32 = 2", "i64", ""),
        ("i64", "i64 = 3", "i64", "3\n"),
        ("&'static str", "i64 = 3", "&'static str", ""),
        (
            "&'static str",
            "&'static str = \"abc\"",
            "&'static str",
            "abc\n",
        ),
    ];
    for resident in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut kept = resident.then(Resident::new);
        for (index, (ty, given, read, expected)) in steps.into_iter().enumerate() {
            let (tr, data, user) = (trait_of(ty), data_of(given), user_of(read));
            let files = [
                ("main", MAIN),
                ("data", data.as_str()),
                ("tr", &tr),
                ("user", &user),
            ];
            let outcome = if resident {
                build_kept(dir.path(), &files, &mut kept).0
            } else {
                build_with(dir.path(), &files, true).0
            };
            assert_eq!(
                outcome,
                clean_with(&files, true),
                "step {index}, resident {resident}"
            );
            assert_eq!(
                printed(&outcome),
                expected,
                "step {index}: {}",
                outcome.diagnostics
            );
            let refused = outcome.diagnostics.matches("error[E0742]").count();
            assert_eq!(
                refused,
                usize::from(expected.is_empty()),
                "{}",
                outcome.diagnostics
            );
        }
    }
}

/// The tree stamp covers the files the includes read, so
/// an edit to one of them is never answered from the cache.
#[test]
fn an_edit_to_an_included_file_leaves_no_fast_path() {
    if crate::pool::filtered() {
        return;
    }
    const MAIN: &str = "fn main() {\n    println(\"{}\", include_str(\"data.txt\"))\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(src.join("data.txt"), "one").expect("write the data");
    fs::write(src.join("main.shiba"), MAIN).expect("write");
    // A stamp taken this soon after a write cannot tell a later one apart.
    age_tree(dir.path(), 10);
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let (first, _) = build_at(dir.path(), true, &std, false, Profile::Debug);
    assert_eq!(printed(&first), "one\n", "{}", first.diagnostics);
    fs::write(src.join("data.txt"), "two").expect("write the data");
    set_age(&src.join("data.txt"), 5);
    let (second, stats) = build_at(dir.path(), true, &std, false, Profile::Debug);
    assert!(!stats.fast_path, "{stats:?}");
    assert_eq!(printed(&second), "two\n", "{}", second.diagnostics);
}

/// What the last build's program printed, when it ran.
fn printed(outcome: &Outcome) -> &str {
    outcome
        .run
        .as_ref()
        .map_or("", |(stdout, _, _)| stdout.as_str())
}

/// A build whose tree is unchanged returns the cached artifacts; a
/// touched file, an edited file and a build with a warning never do.
#[test]
fn an_unchanged_tree_takes_the_fast_path() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    // The stamp is skipped when a file changed in the last two seconds, so
    // the first build records nothing and the second records the stamp.
    let (first, _) = build_with(dir.path(), &[("main", MIN)], true);
    age_tree(dir.path(), 10);
    let _ = build_at(dir.path(), true, &std, false, Profile::Debug);
    let (second, stats) = build_at(dir.path(), true, &std, false, Profile::Debug);
    // Off Unix no stamp is trusted.
    assert_eq!(stats.fast_path, cfg!(unix), "{stats:?}");
    assert_eq!(second, first, "the fast path must report what a build does");
    assert!(second.run.is_some());

    // Touching a file changes its mtime, so the stamp no longer matches.
    let path = dir.path().join("src/main.shiba");
    let text = fs::read_to_string(&path).expect("read");
    fs::write(&path, &text).expect("touch");
    let (_, stats) = build_at(dir.path(), true, &std, false, Profile::Debug);
    assert!(!stats.fast_path, "{stats:?}");

    // An edit rebuilds, and reports the edited program.
    age_tree(&dir.path().join("src"), 10);
    let edited = MIN.replace("let a: i32 = 3", "let a: i32 = 4");
    let (out, stats) = build_with(dir.path(), &[("main", edited.as_str())], true);
    assert!(!stats.fast_path, "{stats:?}");
    assert_eq!(out, clean_with(&[("main", edited.as_str())], true));
}

/// One build with `Options::replay` on.
fn build_replaying(dir: &Path, emit: Emit) -> (Outcome, IncrementalStats) {
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let mut package = PackageSource::load("app", dir).expect("load the package");
    package.add_dependency("std", &std).expect("load std");
    let mut session = Session::new(Options {
        root: dir.to_path_buf(),
        out_dir: dir.join("out"),
        emit,
        incremental: true,
        replay: true,
        std_path: Some(std),
        ..Options::default()
    });
    let result = session.compile_package(&package);
    let diagnostics = session
        .render_diagnostics()
        .replace(&dir.display().to_string(), "<dir>");
    let run = result
        .ok()
        .and_then(|artifacts| artifacts.output)
        .map(|exe| {
            let output = Command::new(exe).output().expect("run the program");
            (
                String::from_utf8_lossy(&output.stdout).to_string(),
                String::from_utf8_lossy(&output.stderr).to_string(),
                output.status.code(),
            )
        });
    (Outcome { diagnostics, run }, session.incremental_stats())
}

/// A build that reads the bytes the last one read replays its report,
/// warnings included, and does no other work; a touch is not a change, an
/// edit and a missing output are.
#[test]
fn a_build_of_the_same_bytes_replays_the_last_one() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("src");
    // An unreachable arm: a warning, so the tree stamp records nothing.
    let text = BASE.replace(
        "    println(\"{}\", helper(41))\n",
        "    println(\"{}\", helper(41))\n    let flag: bool = true\n    match flag {\n        _ => {\n            return\n        }\n        true => {\n            return\n        }\n    }\n",
    );
    let path = src.join("main.shiba");
    fs::write(&path, &text).expect("write");
    let (first, stats) = build_replaying(dir.path(), Emit::Exe);
    assert!(!stats.replayed && stats.linked, "{stats:?}");
    assert!(first.diagnostics.contains("W0001"), "{}", first.diagnostics);
    assert!(first.run.is_some());

    let (second, stats) = build_replaying(dir.path(), Emit::Exe);
    assert!(stats.replayed && !stats.linked, "{stats:?}");
    assert_eq!(stats.checked, 0, "{stats:?}");
    assert_eq!(second, first, "a replay must report what the build did");

    // The same bytes with a new mtime are still the same bytes.
    fs::write(&path, &text).expect("touch");
    let (touched, stats) = build_replaying(dir.path(), Emit::Exe);
    assert!(stats.replayed, "{stats:?}");
    assert_eq!(touched, first);

    // `check` keeps a record of its own, beside the build's.
    let (checked, stats) = build_replaying(dir.path(), Emit::Check);
    assert!(!stats.replayed, "{stats:?}");
    let (again, stats) = build_replaying(dir.path(), Emit::Check);
    assert!(stats.replayed, "{stats:?}");
    assert_eq!(again.diagnostics, checked.diagnostics);
    assert!(build_replaying(dir.path(), Emit::Exe).1.replayed);

    // A missing output is built again.
    fs::remove_file(
        dir.path()
            .join(format!("out/app{}", std::env::consts::EXE_SUFFIX)),
    )
    .expect("remove the output");
    let (rebuilt, stats) = build_replaying(dir.path(), Emit::Exe);
    assert!(!stats.replayed && stats.linked, "{stats:?}");
    assert_eq!(rebuilt, first);

    // An edit is compiled, and its error is not replayed once it is fixed.
    fs::write(&path, text.replace("helper(41)", "helper(true)")).expect("edit");
    let (broken, stats) = build_replaying(dir.path(), Emit::Exe);
    assert!(!stats.replayed && broken.run.is_none(), "{stats:?}");
    let (still, stats) = build_replaying(dir.path(), Emit::Exe);
    assert!(!stats.replayed && still.run.is_none(), "{stats:?}");
    fs::write(&path, &text).expect("restore");
    let (restored, stats) = build_replaying(dir.path(), Emit::Exe);
    assert!(!stats.replayed, "{stats:?}");
    assert_eq!(restored, first);
}

/// A build that warned never leaves a quiet manifest, so the next build
/// cannot hide the warning.
#[test]
fn a_release_rebuild_takes_the_fast_path() {
    if crate::pool::filtered() {
        return;
    }
    // Release keeps the front end's cache, so an unchanged tree needs no
    // work at all — and still reports what a build reports.
    let dir = tempfile::tempdir().expect("tempdir");
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let (first, _) = build_release(dir.path(), BASE);
    assert!(first.run.is_some(), "{first:?}");
    // A stamp taken this soon after a write cannot tell a later one apart.
    age_tree(dir.path(), 10);
    let _ = build_at(dir.path(), true, &std, false, Profile::Release);
    let (again, stats) = build_at(dir.path(), true, &std, false, Profile::Release);
    // Off Unix no stamp is trusted.
    assert_eq!(stats.fast_path, cfg!(unix), "{stats:?}");
    assert_eq!(again, first, "the fast path must report what a build does");
}

#[test]
fn a_release_body_edit_reports_and_runs_as_a_clean_release_build() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, _) = build_release(dir.path(), BASE);
    let text = BASE.replace("x + 1", "x + 2");
    let (outcome, stats) = build_release(dir.path(), &text);
    assert!(!stats.fast_path, "{stats:?}");
    assert_eq!(outcome, clean_release(&text));
    // SPEC §11.6.3: a program this small is one module, which changes on
    // any edit — but the front end's verdicts are reused, and the locations
    // unit.
    assert_eq!((stats.cgus_built, stats.cgus_reused), (1, 1), "{stats:?}");
    assert!(stats.skipped > 0, "{stats:?}");
}

#[test]
fn a_release_edit_keeps_the_graph_and_collects_partially_behind_the_flag() {
    if crate::pool::filtered() {
        return;
    }
    // Release keeps the mono graph; `SHIBA_LLVM_PARTIAL` starts from it.
    let dir = tempfile::tempdir().expect("tempdir");
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let (_, stats) = build_release(dir.path(), BASE);
    assert!(!stats.mono_partial, "{stats:?}");
    assert!(dir.path().join("out/.incremental/mono.bin").is_file());
    let main = dir.path().join("src/main.shiba");
    let text = BASE.replace("x + 1", "x + 2");
    fs::write(&main, &text).expect("edit");
    let (outcome, stats) =
        build_at_partial(dir.path(), true, &std, false, Profile::Release, Some(true));
    assert!(stats.mono_partial, "{stats:?}");
    assert_eq!(outcome, clean_release(&text));
    // Without the flag, the whole collection as before; LLVM plans
    // from an unsplit module's last instances too, then collects whole.
    let text = BASE.replace("x + 1", "x + 3");
    fs::write(&main, &text).expect("edit");
    let (outcome, stats) = build_at(dir.path(), true, &std, false, Profile::Release);
    assert_eq!(stats.mono_partial, cfg!(feature = "llvm"), "{stats:?}");
    assert_eq!(outcome, clean_release(&text));
}

/// Runs [`method_main_child`] in a child process with `SHIBA_LLVM_SPLIT`
/// set, so no other test sees the variable.
#[cfg(feature = "llvm")]
#[test]
fn a_release_edit_with_a_method_named_main_does_not_retry() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "incremental::method_main_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("SHIBA_LLVM_SPLIT", "8")
        .env("SHIBA_LLVM_TIME", "1")
        .env("SHIBA_METHOD_MAIN_CHILD", dir.path())
        .output()
        .expect("run the child");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}{errors}");
    assert!(text.contains("1 passed"), "{text}");
    // A method named `main` is not a second claimant of the entry, so
    // an edit's partial module names no entry LLVM had to renumber.
    assert!(!errors.contains("retried whole"), "{errors}");
    assert!(errors.contains("of 8 partitions"), "{errors}");
}

#[cfg(feature = "llvm")]
#[test]
#[ignore = "run by a_release_edit_with_a_method_named_main_does_not_retry"]
fn method_main_child() {
    if crate::pool::filtered() {
        return;
    }
    let Some(dir) = std::env::var_os("SHIBA_METHOD_MAIN_CHILD") else {
        return;
    };
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    // `pkg::m` holds an associated function named `main`, which is not the
    // program entry point. `T` is a ZST, so the entry wrapper `define_entry`
    // makes for a value-returning `main` is not what keeps the two apart.
    let m = "pub struct T {}\n\nimpl T {\n    pub fn main() -> T {\n        T {}\n    }\n\n    pub fn value(&self) -> i32 {\n        41\n    }\n}\n";
    // Beside it, a helper in a module of its own, too big to be copied into
    // its callers' partitions; the edit changes its body.
    let helper = |seed: i32| {
        let mut text = String::from("pub fn helper(n: i32) -> i32 {\n    let mut total = n\n");
        for step in 0..60 {
            text.push_str(&format!(
                "    if total % {} == {step} {{\n        total = total * 3 + {seed}\n    }}\n",
                step + 2
            ));
        }
        text.push_str("    total\n}\n");
        text
    };
    let main = "fn main() {\n    let t = pkg::m::T::main()\n    println!(\"{} {}\", t.value(), pkg::h::helper(1))\n}\n";
    let build = |dir: &Path, seed: i32| {
        let h = helper(seed);
        build_in(
            dir,
            &[("main", main), ("m", m), ("h", &h)],
            true,
            &std,
            false,
            Profile::Release,
        )
    };
    let dir = Path::new(&dir).join("app");
    let (first, stats) = build(&dir, 1);
    // The program's own `main` runs; the method is not the entry.
    assert!(
        first
            .run
            .as_ref()
            .is_some_and(|(out, ..)| out.starts_with("41 ")),
        "{first:?}"
    );
    assert!(stats.cgus_built >= 4, "{stats:?}");
    // The edit changes the helper's body alone: not the whole build.
    let (edited, stats) = build(&dir, 7);
    assert!(stats.cgus_built < stats.cgus_reused, "{stats:?}");
    let fresh = tempfile::tempdir().expect("tempdir");
    assert_eq!(edited, build(fresh.path(), 7).0);
    assert_ne!(edited.run, first.run);
    // The cache keeps the clean build's partitions, so the way back
    // builds none and links them again.
    let (back, stats) = build(&dir, 1);
    assert_eq!(stats.cgus_built, 0, "{stats:?}");
    assert_eq!(back.run, first.run);
}

/// Runs [`split_child`] in a child process with `SHIBA_LLVM_SPLIT` set, so
/// no other test sees the variable.
#[cfg(feature = "llvm")]
#[test]
fn a_release_body_edit_rebuilds_only_its_partition() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "incremental::split_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("SHIBA_LLVM_SPLIT", "8")
        .env("SHIBA_LLVM_TIME", "1")
        .env("SHIBA_SPLIT_CHILD", dir.path())
        .output()
        .expect("run the child");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}{errors}");
    assert!(text.contains("1 passed"), "{text}");
    // No edit's partial module missed what it needed.
    assert!(!errors.contains("retried whole"), "{errors}");
    assert!(errors.contains("on demand"), "{errors}");
}

#[cfg(feature = "llvm")]
#[test]
fn a_release_edit_splits_its_threads_by_weight() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "incremental::weight_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("SHIBA_LLVM_SPLIT", "8")
        .env("SHIBA_LLVM_PIECE", "100")
        .env("SHIBA_LLVM_TIME", "1")
        .env("SHIBA_WEIGHT_CHILD", dir.path())
        .output()
        .expect("run the child");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}{errors}");
    assert!(text.contains("1 passed"), "{text}");
    // The edit's threads follow the partitions' weights, so the
    // heaviest one is built in more pieces than the lightest.
    let mut parts: Vec<(u64, usize)> = Vec::new();
    for line in errors.lines() {
        let Some(rest) = line.trim().strip_prefix("llvm edit: part[") else {
            continue;
        };
        let mut fields = rest.split([' ', ']']).filter(|field| !field.is_empty());
        fields.next().expect("a partition index");
        assert_eq!(fields.next(), Some("load"), "{line}");
        let load: u64 = fields.next().expect("a load").parse().expect("a load");
        assert_eq!(fields.next(), Some("pieces"), "{line}");
        let pieces: usize = fields
            .next()
            .expect("a piece count")
            .parse()
            .expect("a count");
        parts.push((load, pieces));
    }
    assert!(parts.len() >= 2, "no per-partition line in {errors}");
    let heavy = parts
        .iter()
        .max_by_key(|(load, _)| *load)
        .expect("a heavy part");
    let light = parts
        .iter()
        .min_by_key(|(load, _)| *load)
        .expect("a light part");
    assert!(heavy.0 >= 3 * light.0, "{parts:?}");
    assert!(heavy.1 > light.1, "{parts:?}");
    // A partition built in pieces is not cloned first; each piece
    // settles its own module.
    let mut pieced: Vec<String> = Vec::new();
    for line in errors.lines().map(str::trim) {
        if line.starts_with("llvm declare:") {
            pieced.clear();
        } else if let Some(rest) = line.strip_prefix("llvm edit: part[") {
            let (index, rest) = rest.split_once(']').expect("an index");
            if !rest.ends_with(" pieces 1") {
                pieced.push(index.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("llvm part[") {
            let (index, rest) = rest.split_once(']').expect("an index");
            assert!(
                !(rest.starts_with(" clone:") && pieced.iter().any(|at| at == index)),
                "{line}"
            );
        }
    }
}

#[cfg(feature = "llvm")]
#[test]
#[ignore = "run by a_release_edit_splits_its_threads_by_weight"]
fn weight_child() {
    if crate::pool::filtered() {
        return;
    }
    let Some(dir) = std::env::var_os("SHIBA_WEIGHT_CHILD") else {
        return;
    };
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    // `tiny` is small enough to be copied into each caller's partition, so
    // editing it dirties all of them; they differ in weight by 6x.
    let tiny = |seed: i32| format!("pub fn tiny(n: i32) -> i32 {{\n    n % 1000 + {seed}\n}}\n");
    let work = |seed: i32, steps: usize| {
        let mut text = String::from("pub fn work(n: i32) -> i32 {\n    let mut total = n\n");
        for step in 0..steps {
            text.push_str(&format!(
                "    if total % {} == {step} {{\n        total = total * 3 + {}\n    }}\n",
                step % 60 + 2,
                (step % 7) as i32 + seed
            ));
        }
        // A second user keeps `work` in a partition of its own rather than
        // in its caller's.
        text.push_str(
            "    pkg::d::tiny(total)\n}\n\npub fn again(n: i32) -> i32 {\n    work(n) + 1\n}\n",
        );
        text
    };
    // Two users per body: the module's `again` and `main`, so `work` keeps a
    // partition of its own instead of following its caller to `main`'s.
    let main = "fn main() {\n    println!(\"{} {}\", pkg::a::work(1) + pkg::b::work(2) + pkg::c::work(3) + pkg::a::again(4) + pkg::b::again(5) + pkg::c::again(6), pkg::d::tiny(7))\n}\n";
    let build = |dir: &Path, seed: i32| {
        let (a, b, c) = (work(1, 300), work(2, 120), work(3, 120));
        let d = tiny(seed);
        build_in(
            dir,
            &[("main", main), ("a", &a), ("b", &b), ("c", &c), ("d", &d)],
            true,
            &std,
            false,
            Profile::Release,
        )
    };
    let dir = Path::new(&dir).join("app");
    let (first, stats) = build(&dir, 1);
    assert!(first.run.is_some(), "{first:?}");
    assert!(stats.cgus_built >= 4, "{stats:?}");
    // The edit reaches every partition that copies `tiny`, each built in the
    // pieces its weight is worth.
    let (edited, stats) = build(&dir, 7);
    assert!(stats.cgus_built >= 3, "{stats:?}");
    let fresh = tempfile::tempdir().expect("tempdir");
    assert_eq!(edited, build(fresh.path(), 7).0);
    assert_ne!(edited.run, first.run);
    // The cache keeps the clean build's objects, so the way back
    // builds none.
    let (back, stats) = build(&dir, 1);
    assert_eq!(stats.cgus_built, 0, "{stats:?}");
    assert_eq!(back.run, first.run);
}

#[cfg(feature = "llvm")]
#[test]
#[ignore = "run by a_release_body_edit_rebuilds_only_its_partition"]
fn split_child() {
    if crate::pool::filtered() {
        return;
    }
    let Some(dir) = std::env::var_os("SHIBA_SPLIT_CHILD") else {
        return;
    };
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    // A body too big to be copied into its callers' partitions; `dynamic`
    // also calls through a `dyn` its partition did not name before.
    let work = |seed: i32, dynamic: bool| {
        let mut text = String::from("pub fn work(n: i32) -> i32 {\n    let mut total = n\n");
        for step in 0..60 {
            text.push_str(&format!(
                "    if total % {} == {step} {{\n        total = total * 3 + {seed}\n    }}\n",
                step + 2
            ));
        }
        if dynamic {
            text.push_str("    total = total + pkg::d::via(&total)\n");
        }
        text.push_str("    pkg::d::tiny(total)\n}\n");
        text
    };
    let main = "fn main() {\n    println(\"{}\", pkg::a::work(1) + pkg::b::work(2) + pkg::c::work(3) + pkg::e::work(4) + pkg::e::again(5))\n}\n";
    // `tiny` is small enough to be copied into each caller's partition.
    let build = |dir: &Path, seed: i32, bump: i32| {
        let (a, b, c) = (work(seed, seed == 9), work(2, false), work(3, false));
        // Two callers keep `e::work` in a partition of its own, the one that
        // names the vtable before the edit.
        let e = work(4, true) + "\npub fn again(n: i32) -> i32 {\n    work(n) + 1\n}\n";
        let d = format!(
            "pub fn tiny(n: i32) -> i32 {{\n    n % 1000 + {bump}\n}}\n\n\
             pub trait Show {{\n    fn show(&self) -> i32\n}}\n\n\
             impl Show for i32 {{\n    fn show(&self) -> i32 {{\n        *self % 7\n    }}\n}}\n\n\
             pub fn via(value: &dyn Show) -> i32 {{\n    value.show()\n}}\n"
        );
        let files = [
            ("main", main),
            ("a", a.as_str()),
            ("b", &b),
            ("c", &c),
            ("d", &d),
            ("e", &e),
        ];
        build_in(dir, &files, true, &std, false, Profile::Release)
    };
    let dir = Path::new(&dir).join("pkg");
    let (first, stats) = build(&dir, 1, 0);
    assert!(first.run.is_some(), "{first:?}");
    // Two partitions that hold nothing are one object; plus the locations
    // unit.
    assert_eq!(stats.cgus_built + stats.cgus_reused, 9, "{stats:?}");
    assert!(stats.cgus_built >= 4, "{stats:?}");
    let exe = |dir: &Path| {
        fs::read(dir.join(format!("out/app{}", std::env::consts::EXE_SUFFIX)))
            .expect("the executable")
    };
    let clean = exe(&dir);
    // Only the partition that defines `a::work` is optimized again.
    let (edited, stats) = build(&dir, 7, 0);
    assert_eq!((stats.cgus_built, stats.cgus_reused), (1, 8), "{stats:?}");
    let fresh = tempfile::tempdir().expect("tempdir");
    assert_eq!(edited, build(fresh.path(), 7, 0).0);
    assert_ne!(edited.run, first.run);
    // The cache keeps the clean build's partitions, so the way back
    // builds none.
    let (back, stats) = build(&dir, 1, 0);
    assert_eq!((stats.cgus_built, stats.cgus_reused), (0, 9), "{stats:?}");
    assert_eq!(back.run, first.run);
    // Emitted from the edited partition alone, byte for byte the clean one.
    assert!(
        exe(&dir) == clean,
        "the edit and its revert changed the executable"
    );
    // An edit that reaches a vtable its partition did not is emitted
    // with it on demand, and its revert is still the clean build.
    let (dynamic, stats) = build(&dir, 9, 0);
    assert_eq!((stats.cgus_built, stats.cgus_reused), (1, 8), "{stats:?}");
    let fresh = tempfile::tempdir().expect("tempdir");
    assert_eq!(dynamic, build(fresh.path(), 9, 0).0);
    assert_ne!(dynamic.run, back.run);
    let (back, _) = build(&dir, 1, 0);
    assert_eq!(back.run, first.run);
    assert!(
        exe(&dir) == clean,
        "the dynamic edit and its revert changed the executable"
    );
    // Editing `tiny` rebuilds every partition that holds a copy of it.
    let (bumped, stats) = build(&dir, 1, 5);
    assert!(stats.cgus_built >= 2, "{stats:?}");
    let fresh = tempfile::tempdir().expect("tempdir");
    assert_eq!(bumped, build(fresh.path(), 1, 5).0);
    assert_ne!(bumped.run, back.run);

    // A body that is a small share of its partition moves to an edit
    // partition, so editing it again rebuilds only that, and its revert is
    // the clean build.
    let small = |dir: &Path, seed: i32| {
        let mut g = String::new();
        // Only `edited` reads `seed`.
        for (name, steps, add) in [("bulk", 400, 1), ("edited", 12, seed)] {
            g.push_str(&format!(
                "pub fn {name}(n: i32) -> i32 {{\n    let mut total = n\n"
            ));
            for step in 0..steps {
                g.push_str(&format!(
                    "    if total % {} == {} {{\n        total = (total * 3 + {add}) % 100003\n    }}\n",
                    step % 60 + 2,
                    step % 60
                ));
            }
            // `bulk` alone calls `edited`, so they are one unit (the split keeps
            // a light member with its caller).
            let tail = if name == "bulk" {
                "edited(total)".to_string()
            } else {
                format!("total + {add}")
            };
            g.push_str(&format!("    {tail}\n}}\n\n"));
        }
        // Two callers make `bulk` the end of `edited`'s chain.
        g.push_str("pub fn twice(n: i32) -> i32 {\n    bulk(n) + 1\n}\n");
        let main = "fn main() {\n    println(\"{}\", pkg::g::bulk(1) + pkg::g::twice(2))\n}\n";
        build_in(
            dir,
            &[("main", main), ("g", &g)],
            true,
            &std,
            false,
            Profile::Release,
        )
    };
    let dir = dir.with_file_name("small");
    let (first, _) = small(&dir, 1);
    assert!(first.run.is_some(), "{first:?}");
    let clean = exe(&dir);
    // The first edit builds the edit partition and its home without it, in
    // three pieces.
    let (edited, stats) = small(&dir, 7);
    assert_eq!(stats.cgus_built, 4, "{stats:?}");
    let fresh = tempfile::tempdir().expect("tempdir");
    assert_eq!(edited, small(fresh.path(), 7).0);
    // The next edit of it, only the edit partition.
    let (again, stats) = small(&dir, 8);
    assert_eq!(stats.cgus_built, 1, "{stats:?}");
    let fresh = tempfile::tempdir().expect("tempdir");
    assert_eq!(again, small(fresh.path(), 8).0);
    assert_ne!(again.run, edited.run);
    // Back home: the clean build's partition again, kept.
    let (back, stats) = small(&dir, 1);
    assert_eq!((stats.cgus_built, stats.cgus_reused), (0, 9), "{stats:?}");
    assert_eq!(back.run, first.run);
    assert!(
        exe(&dir) == clean,
        "the moved body's revert changed the executable"
    );

    // An edit that changes bodies' keys but not their IR (a renamed
    // local in `tiny`, which three partitions copy) builds nothing after a
    // clean build: a partition keys the same from the whole module as from
    // an edit's partial one, which only declares the other partitions' bodies.
    let renamed = |dir: &Path, local: &str| {
        let d = format!(
            "pub fn tiny(n: i32) -> i32 {{\n    let {local} = n % 1000\n    {local}\n}}\n\n\
             pub trait Show {{\n    fn show(&self) -> i32\n}}\n\n\
             impl Show for i32 {{\n    fn show(&self) -> i32 {{\n        *self % 7\n    }}\n}}\n\n\
             pub fn via(value: &dyn Show) -> i32 {{\n    value.show()\n}}\n"
        );
        let e = work(4, true) + "\npub fn again(n: i32) -> i32 {\n    work(n) + 1\n}\n";
        let (a, b, c) = (work(1, false), work(2, false), work(3, false));
        let files = [
            ("main", main),
            ("a", a.as_str()),
            ("b", &b),
            ("c", &c),
            ("d", &d),
            ("e", &e),
        ];
        build_in(dir, &files, true, &std, false, Profile::Release)
    };
    let dir = dir.with_file_name("renamed");
    let (first, _) = renamed(&dir, "kept");
    assert!(first.run.is_some(), "{first:?}");
    let clean = exe(&dir);
    let (edited, stats) = renamed(&dir, "held");
    assert_eq!(stats.cgus_built, 0, "{stats:?}");
    assert_eq!(edited.run, first.run);
    assert!(exe(&dir) == clean, "a renamed local changed the executable");

    // A new written `static` is defined by the partition owning its name,
    // whose key covers it even when none of its bodies names it.
    let statics = |dir: &Path, on: bool| {
        let mut d = String::from("pub fn tiny(n: i32) -> i32 {\n    n % 1000\n}\n");
        let mut a = work(1, false);
        let mut main = String::from("fn main() {\n    println(\"{}\", pkg::a::work(1) + pkg::b::work(2) + pkg::c::work(3))\n}\n");
        if on {
            for at in 0..4 {
                d.push_str(&format!("\npub static HITS{at}: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new({at})\n"));
            }
            a.push_str("\npub fn hits() -> i64 {\n    pkg::d::HITS0.fetch_add(1) + pkg::d::HITS1.load() + pkg::d::HITS2.load() + pkg::d::HITS3.load()\n}\n");
            main = main
                .replace("pkg::c::work(3))", "pkg::c::work(3), pkg::a::hits())")
                .replace("\"{}\"", "\"{} {}\"");
        }
        let (b, c) = (work(2, false), work(3, false));
        let files = [
            ("main", main.as_str()),
            ("a", &a),
            ("b", &b),
            ("c", &c),
            ("d", &d),
        ];
        build_in(dir, &files, true, &std, false, Profile::Release)
    };
    let dir = dir.with_file_name("statics");
    let (first, _) = statics(&dir, false);
    assert!(first.run.is_some(), "{first:?}");
    let (added, _) = statics(&dir, true);
    let fresh = tempfile::tempdir().expect("tempdir");
    assert_eq!(added, statics(fresh.path(), true).0);
    assert!(added.run.is_some(), "{added:?}");

    // An edit dirties the partition owning `l::USED` (by its name's
    // hash), where nothing names it; its initializer names `make`, an import
    // from clean `l`, which the edit must copy rather than retry whole.
    let lazy = |dir: &Path, seed: i32| {
        let l = "use std::sync::LazyLock\nuse std::sync::Mutex\n\nfn make() -> Mutex<i64> {\n    Mutex::new(1)\n}\n\nstatic USED: LazyLock<Mutex<i64>> = LazyLock::new(make)\n\npub fn used() -> i64 {\n    *USED.lock()\n}\n";
        // Too big to import, too light to leave `e`'s group; two callers keep
        // it there.
        let mut e = String::from("pub fn step(n: i32) -> i32 {\n    let mut total = n\n");
        for at in 0..8 {
            e.push_str(&format!(
                "    if total % {} == {at} {{\n        total = total * 3 + {seed}\n    }}\n",
                at + 2
            ));
        }
        e.push_str("    total\n}\n\npub fn again(n: i32) -> i32 {\n    step(n) + 1\n}\n");
        let main = "fn main() {\n    println(\"{} {}\", pkg::a::work(1) + pkg::e::step(4) + pkg::e::again(5), pkg::l::used())\n}\n";
        let a = work(1, false);
        let d = "pub fn tiny(n: i32) -> i32 {\n    n % 1000\n}\n";
        let files = [("main", main), ("a", &a), ("d", d), ("e", &e), ("l", l)];
        build_in(dir, &files, true, &std, false, Profile::Release)
    };
    let dir = dir.with_file_name("lazy");
    let (first, _) = lazy(&dir, 1);
    assert!(first.run.is_some(), "{first:?}");
    let (edited, _) = lazy(&dir, 7);
    let fresh = tempfile::tempdir().expect("tempdir");
    assert_eq!(edited, lazy(fresh.path(), 7).0);
    assert_ne!(edited.run, first.run);
}

/// Runs [`sparse_child`] in a child process with `SHIBA_LLVM_SPLIT` set.
#[cfg(feature = "llvm")]
#[test]
fn a_release_edit_emits_only_what_its_partitions_need() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "incremental::sparse_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("SHIBA_LLVM_SPLIT", "8")
        .env("SHIBA_LLVM_PIECE", "100")
        .env("SHIBA_LLVM_TIME", "1")
        .env("SHIBA_TIMINGS", "1")
        .env("SHIBA_SPARSE_CHILD", dir.path())
        .output()
        .expect("run the child");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}{errors}");
    assert!(text.contains("1 passed"), "{text}");
    // Each edit was emitted from the instances it needed.
    assert!(errors.contains("instances needed"), "{errors}");
    assert!(!errors.contains("retried whole"), "{errors}");
    assert!(!errors.contains("needs every instance"), "{errors}");
    // An edit's dirty partition is built in pieces at once.
    assert!(errors.contains("] pieces: "), "{errors}");
}

#[cfg(feature = "llvm")]
#[test]
#[ignore = "run by a_release_edit_emits_only_what_its_partitions_need"]
fn sparse_child() {
    if crate::pool::filtered() {
        return;
    }
    let Some(dir) = std::env::var_os("SHIBA_SPARSE_CHILD") else {
        return;
    };
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    // Bodies too big to be copied into their callers' partitions.
    let work = |seed: i32| {
        let mut text = String::from("pub fn work(n: i32) -> i32 {\n    let mut total = n\n");
        for step in 0..60 {
            text.push_str(&format!(
                "    if total % {} == {step} {{\n        total = total * 3 + {seed}\n    }}\n",
                step + 2
            ));
        }
        // A promoted temporary, so a plan holds a `V` line for a
        // global no partition reached.
        text.push_str(
            "    let table: &'static [i32; 3] = &[1, 2, 3]\n    total = total + table[0]\n",
        );
        text.push_str("    pkg::d::tiny(total)\n}\n");
        text
    };
    // Thirty more modules, so an edit's partitions are a small share.
    let others: Vec<(String, String)> = (0..30)
        .map(|at| {
            let more = work(at + 40).replace("fn work", "fn more");
            (format!("m{at}"), work(at + 10) + "\n" + &more)
        })
        .collect();
    let mut main = String::from("fn main() {\n    let mut total = pkg::a::work(1)\n");
    for (name, _) in &others {
        main.push_str(&format!(
            "    total = total + pkg::{name}::work(2) + pkg::{name}::more(3)\n"
        ));
    }
    main.push_str("    println(\"{}\", total)\n}\n");
    let build = |dir: &Path, seed: i32, partial: Option<bool>| {
        let a = work(seed);
        let d = "pub fn tiny(n: i32) -> i32 {\n    n % 1000\n}\n";
        let mut files = vec![("main", main.as_str()), ("a", a.as_str()), ("d", d)];
        files.extend(
            others
                .iter()
                .map(|(name, text)| (name.as_str(), text.as_str())),
        );
        let src = dir.join("src");
        fs::create_dir_all(&src).expect("create src");
        for (module, text) in files {
            fs::write(src.join(format!("{module}.shiba")), text).expect("write a file");
        }
        build_at_partial(dir, true, &std, false, Profile::Release, partial)
    };
    let exe = |dir: &Path| {
        fs::read(dir.join(format!("out/app{}", std::env::consts::EXE_SUFFIX)))
            .expect("the executable")
    };
    let dir = Path::new(&dir);
    let (sparse, whole) = (dir.join("sparse"), dir.join("whole"));
    let (first, _) = build(&sparse, 1, None);
    assert!(first.run.is_some(), "{first:?}");
    build(&whole, 1, Some(false));
    let clean = exe(&sparse);
    for seed in [7, 8, 1] {
        let (edited, stats) = build(&sparse, seed, None);
        let (other, all) = build(&whole, seed, Some(false));
        assert!(!all.mono_partial, "{all:?}");
        // Every one of the three edits is sparse — a plan a sparse
        // build wrote must load again.
        assert!(stats.mono_partial, "seed {seed}: {stats:?}");
        // The second edit of `a::work` rebuilds only the edit
        // partition, so it checks fewer bodies than the whole collection.
        if seed == 8 {
            assert!(stats.checked < all.checked, "{stats:?} {all:?}");
        }
        assert_eq!(edited, other);
        let fresh = tempfile::tempdir().expect("tempdir");
        assert_eq!(edited, build(fresh.path(), seed, None).0);
        // Byte for byte what the whole list emits.
        assert!(
            exe(&sparse) == exe(&whole),
            "seed {seed}: the sparse executable differs"
        );
    }
    assert!(exe(&sparse) == clean, "the revert changed the executable");
}

/// Runs [`closure_child`] in a child process with `SHIBA_LLVM_SPLIT` set.
#[cfg(feature = "llvm")]
#[test]
fn a_release_edit_of_a_closure_owner_leaves_its_closures_instances() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "incremental::closure_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("SHIBA_LLVM_SPLIT", "8")
        .env("SHIBA_LLVM_TIME", "1")
        .env("SHIBA_CLOSURE_CHILD", dir.path())
        .output()
        .expect("run the child");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}{errors}");
    assert!(text.contains("1 passed"), "{text}");
    assert!(!errors.contains("retried whole"), "{errors}");
    // The second edit outside the closures rebuilds only the edit
    // partition: neither the closures' bodies nor the generic instances
    // over them (`Box::new`, the vtable, `Map::next`, drop glue) changed.
    let second = errors
        .split("diag sparse 1\n")
        .nth(1)
        .and_then(|rest| rest.split("diag whole 1\n").next())
        .expect("the second edit");
    assert!(second.contains("llvm partial: 1 of "), "{second}");
}

#[cfg(feature = "llvm")]
#[test]
#[ignore = "run by a_release_edit_of_a_closure_owner_leaves_its_closures_instances"]
fn closure_child() {
    if crate::pool::filtered() {
        return;
    }
    let Some(dir) = std::env::var_os("SHIBA_CLOSURE_CHILD") else {
        return;
    };
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    // Bodies too big to be copied into their callers' partitions.
    let work = |name: &str, seed: i32| {
        let mut text = format!("pub fn {name}(n: i32) -> i32 {{\n    let mut total = n\n");
        for step in 0..60 {
            text.push_str(&format!(
                "    if total % {} == {step} {{\n        total = total * 3 + {seed}\n    }}\n",
                step + 2
            ));
        }
        text.push_str("    total % 1000\n}\n");
        text
    };
    let others: Vec<(String, String)> = (0..30)
        .map(|at| {
            (
                format!("m{at}"),
                work("work", at + 10) + "\n" + &work("more", at + 40),
            )
        })
        .collect();
    let mut main =
        String::from("fn main() {\n    let mut total = pkg::a::owner(1) + pkg::a::heavy(2)\n");
    for (name, _) in &others {
        main.push_str(&format!(
            "    total = total + pkg::{name}::work(2) + pkg::{name}::more(3)\n"
        ));
    }
    main.push_str("    println(\"{}\", total)\n}\n");
    // `seed` is outside every closure; `wide` changes a capture's type and
    // `narrow` a closure's signature, neither in the closure's own text.
    let owner = |seed: i32, wide: bool, narrow: bool| {
        let base = if wide { "(n + 1) as i64" } else { "n + 1" };
        let x = if narrow { "i32" } else { "i64" };
        format!(
            "pub fn owner(n: i32) -> i32 {{\n    \
             let base = {base}\n    \
             let add = move fn(y: i32) -> i32 {{ y * 3 + base as i32 }}\n    \
             let boxed: Box<dyn Fn(i32) -> i32> = Box::new(add)\n    \
             let x: {x} = 5\n    \
             let scale = fn(v) {{ v * 2 + 1 }}\n    \
             let total: i32 = vec![1, 2, 3].iter().map(fn(v) {{ *v + n }}).sum()\n    \
             boxed(total) + scale(x) as i32 + {seed}\n}}\n\n{}",
            work("heavy", 5) + "\n" + &work("heavier", 6).replace("pub fn", "fn")
        )
    };
    let build = |dir: &Path, a: &str, partial: Option<bool>| {
        let mut files = vec![("main", main.as_str()), ("a", a)];
        files.extend(
            others
                .iter()
                .map(|(name, text)| (name.as_str(), text.as_str())),
        );
        let src = dir.join("src");
        fs::create_dir_all(&src).expect("create src");
        for (module, text) in files {
            fs::write(src.join(format!("{module}.shiba")), text).expect("write a file");
        }
        build_at_partial(dir, true, &std, false, Profile::Release, partial)
    };
    let exe = |dir: &Path| {
        fs::read(dir.join(format!("out/app{}", std::env::consts::EXE_SUFFIX)))
            .expect("the executable")
    };
    let dir = Path::new(&dir);
    let (sparse, whole) = (dir.join("sparse"), dir.join("whole"));
    let first = owner(1, false, false);
    let (clean, _) = build(&sparse, &first, None);
    assert!(clean.run.is_some(), "{clean:?}");
    build(&whole, &first, Some(false));
    let clean = exe(&sparse);
    let edits = [
        (2, false, false),
        (3, false, false),
        (3, true, false),
        (3, true, true),
        (1, false, false),
    ];
    for (at, (seed, wide, narrow)) in edits.into_iter().enumerate() {
        let a = owner(seed, wide, narrow);
        eprintln!("diag sparse {at}");
        let (edited, stats) = build(&sparse, &a, None);
        eprintln!("diag whole {at}");
        let (other, _) = build(&whole, &a, Some(false));
        assert!(edited.run.is_some(), "{edited:?}");
        if at == 1 {
            assert!(stats.mono_partial, "{stats:?}");
        }
        assert_eq!(edited, other);
        let fresh = tempfile::tempdir().expect("tempdir");
        assert_eq!(edited, build(fresh.path(), &a, None).0);
        assert!(
            exe(&sparse) == exe(&whole),
            "edit {at}: the sparse executable differs"
        );
    }
    assert!(exe(&sparse) == clean, "the revert changed the executable");
}

/// A package with two programs, as `shibac` builds a `[[bin]]`: its
/// root file in place of `src/main.shiba`, in a directory of its own.
#[cfg(feature = "llvm")]
#[test]
fn an_edit_another_bin_does_not_reach_reuses_its_object() {
    if crate::pool::filtered() {
        return;
    }
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let program = |dir: &Path, bin: bool| {
        let mut package = PackageSource::load("app", dir).expect("load the package");
        let tool = dir.join("src/bin/tool.shiba");
        package.files.retain(|file| file.path != tool);
        if bin {
            package
                .files
                .retain(|file| !file.path.ends_with("main.shiba"));
            package.files.insert(
                0,
                shiba_driver::PackageFile {
                    module: shiba_resolve::ModulePath::root(),
                    path: tool,
                    text: None,
                },
            );
        }
        package.add_dependency("std", &std).expect("load std");
        let out = if bin { "out/bin/tool" } else { "out" };
        let mut session = Session::new(Options {
            root: dir.to_path_buf(),
            out_dir: dir.join(out),
            emit: Emit::Exe,
            profile: Profile::Release,
            profile_spec: crate::release_spec(None),
            incremental: true,
            std_path: Some(std.clone()),
            allow_unsandboxed_build: true,
            ..Options::default()
        });
        session.verify_mono();
        let exe = session
            .compile_package(&package)
            .ok()
            .and_then(|a| a.output);
        let run = exe.map(|exe| {
            let output = Command::new(exe).output().expect("run the program");
            String::from_utf8_lossy(&output.stdout).to_string()
        });
        (run, session.incremental_stats())
    };
    let write = |dir: &Path, a: i32, b: i32| {
        fs::create_dir_all(dir.join("src/bin")).expect("create src/bin");
        let files = [
            (
                "main",
                "fn main() {\n    println(\"{}\", pkg::a::f(1) + pkg::b::g(2))\n}\n".to_string(),
            ),
            (
                "bin/tool",
                "fn main() {\n    println(\"{}\", pkg::b::g(3))\n}\n".to_string(),
            ),
            (
                "a",
                format!("pub fn f(n: i32) -> i32 {{\n    n * {a}\n}}\n"),
            ),
            (
                "b",
                format!("pub fn g(n: i32) -> i32 {{\n    n + {b}\n}}\n"),
            ),
        ];
        for (module, text) in files {
            fs::write(dir.join(format!("src/{module}.shiba")), text).expect("write a file");
        }
    };
    let both = |dir: &Path, a: i32, b: i32| {
        write(dir, a, b);
        let (main, _) = program(dir, false);
        let (tool, stats) = program(dir, true);
        (main, tool, stats)
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let (main, tool, _) = both(dir.path(), 2, 10);
    assert_eq!(
        (main.as_deref(), tool.as_deref()),
        (Some("14\n"), Some("13\n"))
    );
    // `a` is the main program's only: the tool's object (and locations
    // unit) are the last ones.
    let (main, tool, stats) = both(dir.path(), 5, 10);
    assert_eq!(
        (main.as_deref(), tool.as_deref()),
        (Some("17\n"), Some("13\n"))
    );
    assert_eq!((stats.cgus_built, stats.cgus_reused), (0, 2), "{stats:?}");
    // `b` is the tool's too: rebuilt, as a clean build.
    let (main, tool, stats) = both(dir.path(), 5, 20);
    assert_eq!(
        (main.as_deref(), tool.as_deref()),
        (Some("27\n"), Some("23\n"))
    );
    assert_eq!((stats.cgus_built, stats.cgus_reused), (1, 1), "{stats:?}");
}

#[test]
fn a_warning_reappears_on_every_release_build() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    // A `;` is a Rust spelling: accepted, and a `W0006` warning.
    let warned = "struct Point {\n    x: i32\n}\n\nfn main() {\n    let x = 1;\n    let p = Point { x }\n    println(\"{}\", p.x)\n}\n";
    let (first, _) = build_release(dir.path(), warned);
    assert!(first.diagnostics.contains("W0006"), "{}", first.diagnostics);
    age_tree(dir.path(), 10);
    let (_, _) = build_at(dir.path(), true, &std, false, Profile::Release);
    let (again, stats) = build_at(dir.path(), true, &std, false, Profile::Release);
    assert!(!stats.fast_path, "{stats:?}");
    assert!(again.diagnostics.contains("W0006"), "{}", again.diagnostics);
}

#[test]
fn a_build_with_a_warning_never_fast_paths() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    // A `;` is a Rust spelling: accepted, and a `W0006` warning.
    let warned = "struct Point {\n    x: i32\n}\n\nfn main() {\n    let x = 1;\n    let p = Point { x }\n    println(\"{}\", p.x)\n}\n";
    let (out, _) = build_with(dir.path(), &[("main", warned)], true);
    assert!(out.diagnostics.contains("W0006"), "{}", out.diagnostics);
    age_tree(dir.path(), 10);
    let (again, _) = build_at(dir.path(), true, &std, false, Profile::Debug);
    let (_, stats) = build_at(dir.path(), true, &std, false, Profile::Debug);
    assert!(!stats.fast_path, "{stats:?}");
    assert!(again.diagnostics.contains("W0006"), "{}", again.diagnostics);
}

/// A generic body reads `T::N` from the impl, so editing the impl's
/// const, or dropping it for the trait's default, rebuilds what reads it.
#[test]
fn an_edited_impl_const_reaches_a_generic_body_that_reads_it() {
    if crate::pool::filtered() {
        return;
    }
    let api = "\
pub trait Sized2 {
    const N: i64 = 5
}
pub struct A
impl Sized2 for A {
    const N: i64 = 1
}
";
    let main = "\
use api::Sized2

fn show<T>() -> i64 where T: Sized2 {
    T::N * 10
}

fn main() {
    println(\"{}\", show::<api::A>())
}
";
    let dir = tempfile::tempdir().expect("tempdir");
    let files = [("main", main), ("api", api)];
    let (first, _) = build_with(dir.path(), &files, true);
    assert_eq!(first, clean_with(&files, true));
    for (edit, want) in [
        (api.replace("N: i64 = 1", "N: i64 = 2"), "20\n"),
        (api.replace("    const N: i64 = 1\n", ""), "50\n"),
    ] {
        let files = [("main", main), ("api", edit.as_str())];
        let (outcome, _) = build_with(dir.path(), &files, true);
        assert_eq!(outcome, clean_with(&files, true));
        let run = outcome.run.as_ref().expect(&outcome.diagnostics);
        assert_eq!(run.0, want);
    }
}

/// A struct's last field decides whether an impl for `Sized` types fits, and with it
/// what `Self::K` is in an unedited file whose impl header names the struct.
#[test]
fn an_edited_last_field_reaches_the_impls_whose_header_names_the_struct() {
    if crate::pool::filtered() {
        return;
    }
    let api = "\
pub struct D {
    pub n: u8
    pub s: u8
}
pub struct G<T: ?Sized>(pub Box<T>)
impl<T> G<T> {
    pub const K: usize = 1
}
";
    let user = "\
pub trait Tr {
    const K: usize
    fn f(x: usize) -> usize
}
impl Tr for pkg::api::G<pkg::api::D> {
    const K: usize = 2
    fn f(x: usize) -> usize {
        match x {
            Self::K => 10,
            _ => 20,
        }
    }
}
";
    let main = "\
fn main() {
    println(\"{}\", <pkg::api::G<pkg::api::D> as pkg::user::Tr>::f(2))
}
";
    let dir = tempfile::tempdir().expect("tempdir");
    let edited = api.replace("s: u8", "s: [u8]");
    for (api, want) in [(api, "20\n"), (&edited, "10\n"), (api, "20\n")] {
        let files = [("main", main), ("api", api), ("user", user)];
        let (outcome, _) = build_with(dir.path(), &files, true);
        assert_eq!(outcome, clean_with(&files, true));
        let run = outcome.run.as_ref().expect(&outcome.diagnostics);
        assert_eq!(run.0, want);
    }
}

/// `mutex_atomic` at a static reads every body, so a `with` use added
/// in another file drops the warning a cached verdict would replay, and
/// taking it out brings it back.
#[test]
fn a_use_of_a_static_in_another_file_rechecks_its_idiom() {
    if crate::pool::filtered() {
        return;
    }
    let a = "use std::sync::Mutex\n\npub(package) static COUNT: Mutex<i32> = Mutex::new(0)\n\n\
             pub fn bump() {\n    *COUNT.lock() = 1\n}\n";
    let b = "pub fn run() {\n    a::bump()\n    println(\"{}\", *a::COUNT.lock())\n}\n";
    let with = b.replace("*a::COUNT.lock()", "a::COUNT.with(fn(n) -> i32 { *n })");
    let dir = tempfile::tempdir().expect("tempdir");
    let warned = |b: &str| {
        let files = [("a", a), ("b", b), ("c", UNRELATED), ("main", MAIN)];
        let (outcome, _) = build_with(dir.path(), &files, true);
        assert_eq!(outcome, clean_with(&files, true), "{b}");
        outcome.diagnostics.matches("warning[W0008]").count()
    };
    assert_eq!(warned(b), 1);
    assert_eq!(warned(&with), 0);
    assert_eq!(warned(b), 1);
}

/// `json_derive` names the texts of an enum's `as_str`, which it reads in that body.
#[test]
fn an_edit_to_as_str_rechecks_the_derive_hint_of_its_caller() {
    if crate::pool::filtered() {
        return;
    }
    let a = "pub enum Kind {\n    Old\n    New\n}\n\nimpl Kind {\n    \
             pub fn as_str(&self) -> &'static str {\n        match self {\n            \
             Kind::Old => \"old\"\n            Kind::New => \"new\"\n        }\n    }\n}\n";
    let b = "use std::json\n\nstruct Record {\n    name: String\n    size: i64\n    kind: a::Kind\n}\n\n\
             pub fn run() {\n    let record = Record { name: \"n\".to_string(), size: 1, kind: a::Kind::Old }\n    \
             println(\"{}\", json::to_string(&full(&record)))\n}\n\n\
             fn full(record: &Record) -> json::Value {\n    \
             json!({\"name\": record.name, \"size\": record.size, \"kind\": record.kind.as_str()})\n}\n";
    let edited = a.replace("\"old\"", "\"ancient\"");
    let dir = tempfile::tempdir().expect("tempdir");
    let hint = |a: &str| {
        let files = [("a", a), ("b", b), ("c", UNRELATED), ("main", MAIN)];
        let (outcome, _) = build_with(dir.path(), &files, true);
        assert_eq!(outcome, clean_with(&files, true));
        outcome.diagnostics
    };
    let first = hint(a);
    assert!(first.contains("warning[W0008]"), "{first}");
    assert_ne!(first, hint(&edited));
}

/// The clause also names what the parse function beside `as_str` reads any other text as, which
/// the caller does not name; and `try_from_impl` how an error is made, by the error type's `new`
/// and the one `&str` const beside it.
#[test]
fn an_edit_to_what_only_a_hint_reads_rechecks_its_body() {
    if crate::pool::filtered() {
        return;
    }
    let kind = "pub enum Kind {\n    Old\n    New\n}\n\nimpl Kind {\n    \
                pub fn as_str(&self) -> &'static str {\n        match self {\n            \
                Kind::Old => \"old\"\n            Kind::New => \"new\"\n        }\n    }\n    \
                pub fn parse(text: &str) -> Kind {\n        match text {\n            \
                \"new\" => Kind::New\n            _ => Kind::Old\n        }\n    }\n}\n";
    let record = "use std::json\n\nstruct Record {\n    name: String\n    size: i64\n    kind: a::Kind\n}\n\n\
                  pub fn run() {\n    let record = Record { name: \"n\".to_string(), size: 1, kind: a::Kind::Old }\n    \
                  println(\"{}\", json::to_string(&full(&record)))\n}\n\n\
                  fn full(record: &Record) -> json::Value {\n    \
                  json!({\"name\": record.name, \"size\": record.size, \"kind\": record.kind.as_str()})\n}\n";
    let error = "pub const OTHER: &str = \"other\"\n\npub struct E {\n    pub code: &'static str\n    \
                 pub why: String\n}\n\nimpl E {\n    pub fn new(code: &'static str, why: String) -> E {\n        \
                 E { code: code, why: why }\n    }\n}\n";
    let narrow = "pub fn run() {\n    println(\"{}\", narrow(3).is_ok())\n}\n\n\
                  fn narrow(x: i64) -> Result<i32, a::E> {\n    Ok(x as i32)\n}\n";
    let swapped = kind
        .replace("\"new\" => Kind::New", "\"old\" => Kind::Old")
        .replace("_ => Kind::Old", "_ => Kind::New");
    for (a, edited, b) in [
        (kind, swapped, record),
        (error, error.replace("OTHER", "UNKNOWN"), narrow),
        (error, error.replace("fn new", "fn make"), narrow),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let hint = |a: &str| {
            let files = [("a", a), ("b", b), ("c", UNRELATED), ("main", MAIN)];
            let (outcome, _) = build_with(dir.path(), &files, true);
            assert_eq!(outcome, clean_with(&files, true));
            outcome.diagnostics
        };
        let first = hint(a);
        assert!(first.contains("warning[W0008]"), "{first}");
        assert_ne!(first, hint(&edited));
    }
}

/// `Shape::new()` is the one type with a `Shape`, which the body does not name, nor its methods: another impl
/// makes the choice an error, and a moved one makes it another type. An edit that leaves the impls
/// alone checks the body no more than before.
#[test]
fn an_impl_elsewhere_that_decides_a_type_rechecks_its_body() {
    if crate::pool::filtered() {
        return;
    }
    let shape = "pub trait Shape<A>: Default {\n    fn new(a: A) -> Self {\n        Self::default()\n    }\n    \
                 fn corners(&self) -> i64\n    fn area(&self) -> i64 {\n        self.corners()\n    }\n}\n";
    let of = |name: &str, arg: &str, id: i64| {
        format!(
            "use a::*\n\n#[derive(Default)]\npub struct {name} {{\n    pub side: i64\n}}\n\n\
             impl Shape<{arg}> for {name} {{\n    fn corners(&self) -> i64 {{\n        {id}\n    }}\n}}\n"
        )
    };
    let main = "mod a\nmod b\nmod c\nmod d\n\nfn main() {\n    b::run()\n}\n";
    let body = "    let s = Shape::new(1u8)\n    println(\"{}\", s.area())\n";
    // The same where the body names one of the types, and in a closure of a generic function.
    let bodies = [
        format!("use a::*\n\npub fn run() {{\n{body}}}\n"),
        format!("use a::*\n\npub fn run() {{\n{body}    println(\"{{}}\", c::Sq::default().side)\n}}\n"),
        format!(
            "use a::*\n\npub fn run() {{\n    at(1)\n}}\n\nfn at<T>(t: T) {{\n    let f = || {{\n{body}    }}\n    f()\n}}\n"
        ),
    ];
    let (square, circle) = (of("Sq", "u8", 1), of("Ci", "u8", 2));
    let plain = square.split("impl").next().unwrap_or_default();
    for b in &bodies {
        let dir = tempfile::tempdir().expect("tempdir");
        let build = |c: &str, d: &str| {
            let files = [("a", shape), ("b", b), ("c", c), ("d", d), ("main", main)];
            let (outcome, stats) = build_with(dir.path(), &files, true);
            assert_eq!(outcome, clean_with(&files, true));
            let out = outcome
                .run
                .map(|run| run.0.lines().next().map(str::to_string));
            (out.flatten(), stats)
        };
        let runs = |id: &str| Some(id.to_string());
        assert_eq!(build(&square, "").0, runs("1"), "{b}");
        assert_eq!(build(&square, &circle).0, None, "{b}");
        assert_eq!(build(plain, &circle).0, runs("2"), "{b}");
        assert_eq!(build(&square, "").0, runs("1"), "{b}");
        let (out, stats) = build(&square, "pub fn spare() -> i64 {\n    3\n}\n");
        assert_eq!(out, runs("1"), "{b}");
        assert_eq!(stats.invalidated, 1, "{stats:?}");
    }
}

/// The same behind `-> impl Trait`: whether the caller may send it is what that type is made of.
#[test]
fn an_impl_elsewhere_that_decides_a_hidden_type_rechecks_the_callers() {
    if crate::pool::filtered() {
        return;
    }
    let a =
        "pub trait Shape: Default {\n    fn new() -> Self {\n        Self::default()\n    }\n    \
             fn area(&self) -> i64 {\n        1\n    }\n}\n\n\
             pub fn hidden() -> impl Shape {\n    let s = Shape::new()\n    s.area()\n    s\n}\n\n\
             pub fn through() -> impl Shape {\n    hidden()\n}\n\n\
             pub trait Holds {\n    fn held(&self) -> impl Shape\n}\n\n\
             pub struct Q {}\n\nimpl Holds for Q {\n    fn held(&self) -> impl Shape {\n        hidden()\n    }\n}\n\n\
             pub fn generic<T: Holds>(t: &T) -> impl Shape {\n    t.held()\n}\n";
    // Nothing calls `sends`, so only its own key can have it checked again.
    let b = "use a::Q\n\nfn need<T: Send>(t: T) {}\n\npub fn sends() {\n    CALL\n}\n\n\
             pub fn run() {\n    println(\"ran\")\n}\n";
    let main = "fn main() {\n    b::run()\n}\n";
    let of = |side: &str| {
        format!("#[derive(Default)]\npub struct Sq {{\n    pub side: {side}\n}}\n\nimpl a::Shape for Sq {{}}\n")
    };
    let (plain, shared) = (of("i64"), of("Option<std::rc::Rc<i64>>"));
    // The last is known only at the type the generic function is called with.
    for call in ["a::through()", "a::generic(&Q {})"] {
        let b = b.replace("CALL", &format!("need({call})"));
        let dir = tempfile::tempdir().expect("tempdir");
        let build = |c: &str| {
            let files = [("a", a), ("b", &b), ("c", c), ("main", main)];
            let (outcome, _) = build_with(dir.path(), &files, true);
            assert_eq!(outcome, clean_with(&files, true));
            outcome
        };
        assert!(build(&plain).run.is_some());
        let refused = build(&shared).diagnostics;
        assert!(refused.contains("error[E0747]"), "{refused}");
        assert!(build(&plain).run.is_some());
    }
}

/// A body whose `W0008` fix lands outside it (`try_from_impl` inserts at
/// the error type) and a `mutex_atomic` static are stored with the key: a
/// rebuild after an edit elsewhere checks none of them, a one-fn edit one.
#[test]
fn warned_bodies_and_statics_settle_after_a_rebuild() {
    if crate::pool::filtered() {
        return;
    }
    let a = "use std::sync::Mutex\n\npub struct E {\n    msg: String\n}\n\n\
             impl E {\n    pub fn new(msg: String) -> E {\n        E { msg: msg }\n    }\n}\n\n\
             pub(package) static COUNT: Mutex<i32> = Mutex::new(0)\n\n\
             pub fn narrow(x: i64) -> Result<i32, E> {\n    Ok(x as i32)\n}\n\n\
             pub fn bump() {\n    *COUNT.lock() = 1\n}\n";
    let b = "pub fn run() {\n    a::bump()\n    println(\"{}\", *a::COUNT.lock())\n    println(\"{}\", a::narrow(3).is_ok())\n}\n";
    let main = "fn main() {\n    b::run()\n    c::run()\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let build = |a: &str, c: &str| {
        let files = [("a", a), ("b", b), ("c", c), ("main", main)];
        let (outcome, stats) = build_with(dir.path(), &files, true);
        assert_eq!(outcome, clean_with(&files, true));
        (outcome, stats)
    };
    let (first, _) = build(a, UNRELATED);
    assert_eq!(
        first.diagnostics.matches("warning[W0008]").count(),
        2,
        "{}",
        first.diagnostics
    );
    // A comment above everything shifts every span below it.
    let shifted = format!("// top\n{a}");
    let (again, stats) = build(&shifted, UNRELATED);
    assert_eq!(again.diagnostics.matches("warning[W0008]").count(), 2);
    assert_eq!(stats.invalidated, 0, "{stats:?}");
    let edited = UNRELATED.replace('9', "8");
    let (_, stats) = build(&shifted, &edited);
    assert_eq!(stats.invalidated, 1, "{stats:?}");
}

/// A program that panics at `line` through `kind`: `panic` passes a
/// `#[track_caller]` location record, an index out of bounds a constant one.
fn shifted_panic(kind: &str, top: usize) -> (String, usize) {
    let fire = match kind {
        "panic" => "        panic(\"boom\")",
        _ => "        let v = [1, 2]\n        println(\"{}\", v[v.len() + 3])",
    };
    let text = format!(
        "{}fn helper(x: i32) -> i32 {{\n    x + 1\n}}\n\nfn boom(v: i32) -> i32 {{\n    if v > 0 {{\n{fire}\n    }}\n    v\n}}\n\nfn main() {{\n    println(\"{{}}\", helper(1))\n    println(\"{{}}\", boom(1))\n}}\n",
        "// top\n".repeat(top)
    );
    let line = top + if kind == "panic" { 7 } else { 8 };
    (text, line)
}

/// Lines added above a panicking fn rebuild only the locations unit,
/// the panic names the new line, and the executable is a clean build's.
fn a_line_shift_rebuilds_only_locations(profile: Profile) {
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let build =
        |dir: &Path, text: &str| build_in(dir, &[("main", text)], true, &std, false, profile);
    let exe = |dir: &Path| {
        fs::read(dir.join(format!("out/app{}", std::env::consts::EXE_SUFFIX)))
            .expect("the executable")
    };
    for kind in ["panic", "index"] {
        let dir = tempfile::tempdir().expect("tempdir");
        let (text, line) = shifted_panic(kind, 0);
        let (first, _) = build(dir.path(), &text);
        let at = |outcome: &Outcome, line: usize| {
            outcome
                .run
                .as_ref()
                .is_some_and(|run| run.1.contains(&format!("\"line\":{line},")))
        };
        assert!(at(&first, line), "{kind}: {first:?}");
        for top in [1, 3, 0] {
            let (text, line) = shifted_panic(kind, top);
            let (outcome, stats) = build(dir.path(), &text);
            assert!(at(&outcome, line), "{kind} {top}: {outcome:?}");
            assert_eq!(stats.invalidated, 0, "{kind} {top}: {stats:?}");
            assert_eq!(stats.cgus_built, 1, "{kind} {top}: {stats:?}");
            assert!(stats.cgus_reused > 0, "{kind} {top}: {stats:?}");
            let fresh = tempfile::tempdir().expect("tempdir");
            assert_eq!(outcome, build(fresh.path(), &text).0);
            assert!(exe(dir.path()) == exe(fresh.path()), "{kind} {top}: bytes");
        }
    }
}

#[test]
fn a_line_shift_rebuilds_only_the_locations_unit() {
    if crate::pool::filtered() {
        return;
    }
    a_line_shift_rebuilds_only_locations(Profile::Debug);
}

#[cfg(feature = "llvm")]
#[test]
fn a_release_line_shift_rebuilds_only_the_locations_unit() {
    if crate::pool::filtered() {
        return;
    }
    a_line_shift_rebuilds_only_locations(Profile::Release);
}

/// A use through a renaming re-export in another file names the static only
/// by its resolution, which keys its `mutex_atomic` verdict; so does a
/// static whose `Mutex` is renamed.
#[test]
fn a_use_through_a_renaming_reexport_rechecks_a_static_idiom() {
    if crate::pool::filtered() {
        return;
    }
    let a = "use std::sync::Mutex\n\npub static COUNT: Mutex<i32> = Mutex::new(0)\n\n\
             pub fn bump() {\n    *COUNT.lock() = 1\n}\n";
    let renamed = a
        .replace("Mutex\n", "Mutex as Lock\n")
        .replace("Mutex<", "Lock<")
        .replace("Mutex::", "Lock::");
    let r = "pub use a::COUNT as N\n\npub fn run() {\n    println(\"{}\", 9)\n}\n";
    let b = "pub fn run() {\n    a::bump()\n    println(\"{}\", *r::N.lock())\n}\n";
    let with = b.replace("*r::N.lock()", "r::N.with(fn(n) -> i32 { *n })");
    let main = "fn main() {\n    b::run()\n    r::run()\n}\n";
    for a in [a, renamed.as_str()] {
        let dir = tempfile::tempdir().expect("tempdir");
        let warned = |b: &str| {
            let files = [("a", a), ("b", b), ("r", r), ("main", main)];
            let (outcome, _) = build_with(dir.path(), &files, true);
            assert_eq!(outcome, clean_with(&files, true), "{b}");
            outcome.diagnostics.matches("warning[W0008]").count()
        };
        assert_eq!(warned(b), 1, "{a}");
        assert_eq!(warned(&with), 0, "{a}");
        assert_eq!(warned(b), 1, "{a}");
    }
}

/// `lazy_flag` reads every write of the flag's field, whether or not the
/// body names the static.
#[test]
fn a_flag_write_without_the_static_rechecks_lazy_flag() {
    if crate::pool::filtered() {
        return;
    }
    let a = "use std::sync::Mutex\n\npub(package) struct Cache {\n    pub loaded: bool\n}\n\n\
             static CACHE: Mutex<Cache> = Mutex::new(Cache { loaded: false })\n\n\
             pub fn ensure() {\n    let mut cache = CACHE.lock()\n    if cache.loaded {\n        return\n    }\n    cache.loaded = true\n}\n";
    let b = "pub fn run() {\n    a::ensure()\n}\n\npub fn reset(c: &mut a::Cache) {\n    println(\"{}\", 1)\n}\n";
    let with = b.replace("println(\"{}\", 1)", "c.loaded = false");
    let dir = tempfile::tempdir().expect("tempdir");
    let warned = |b: &str| {
        let files = [("a", a), ("b", b), ("c", UNRELATED), ("main", MAIN)];
        let (outcome, _) = build_with(dir.path(), &files, true);
        assert_eq!(outcome, clean_with(&files, true), "{b}");
        outcome.diagnostics.matches("warning[W0008]").count()
    };
    assert_eq!(warned(b), 1);
    assert_eq!(warned(&with), 0);
    assert_eq!(warned(b), 1);
}

/// The value of a static in a body is part of no item's interface, so a
/// rebuild kept the old object: the old value, or a crash once its type changed.
#[test]
fn an_edited_static_in_a_body_is_built_again() {
    if crate::pool::filtered() {
        return;
    }
    let main = "\n\nfn main() {\n    println(\"{}\", gen())\n}\n";
    let shapes = [
        ("a fn", "fn gen() -> i64 {\n    static S: i64 = @\n    S\n}"),
        ("a generic fn", "fn of<T>(_t: T) -> i64 {\n    static S: i64 = @\n    S\n}\n\nfn gen() -> i64 {\n    of(\"a\")\n}"),
        ("a closure", "fn gen() -> i64 {\n    let f = fn() -> i64 {\n        static S: i64 = @\n        S\n    }\n    f()\n}"),
        ("a nested fn", "fn gen() -> i64 {\n    fn k() -> i64 {\n        static S: i64 = @\n        S\n    }\n    k()\n}"),
        ("a method", "struct A\n\nimpl A {\n    fn m(&self) -> i64 {\n        static S: i64 = @\n        S\n    }\n}\n\nfn gen() -> i64 {\n    A.m()\n}"),
        ("a trait's default", "trait T {\n    fn m(&self) -> i64 {\n        static S: i64 = @\n        S\n    }\n}\n\nstruct A\n\nimpl T for A {}\n\nfn gen() -> i64 {\n    A.m()\n}"),
        ("a block's module", "fn gen() -> i64 {\n    mod q {\n        pub fn k() -> i64 {\n            static S: i64 = @\n            S\n        }\n    }\n    q::k()\n}"),
        ("an outer const", "const C: i64 = @\n\nfn gen() -> i64 {\n    static S: i64 = C\n    S\n}"),
        ("an outer const fn", "const fn c() -> i64 {\n    @\n}\n\nfn gen() -> i64 {\n    static S: i64 = c()\n    S\n}"),
        ("a const beside it", "fn gen() -> i64 {\n    const C: i64 = @\n    C\n}"),
    ];
    for (shape, text) in shapes {
        let dir = tempfile::tempdir().expect("tempdir");
        for value in ["5", "6"] {
            let text = format!("{}{main}", text.replace('@', value));
            let (outcome, _) = build(dir.path(), &text);
            let printed = outcome.run.map(|(stdout, _, _)| stdout);
            assert_eq!(printed, Some(format!("{value}\n")), "{shape}");
        }
    }
    // Another type under the same symbol.
    let dir = tempfile::tempdir().expect("tempdir");
    for (ty, value, read) in [("i64", "5", "S"), ("&[i64]", "&[6]", "S[0]")] {
        let text =
            format!("fn gen() -> i64 {{\n    static S: {ty} = {value}\n    {read}\n}}{main}");
        let (outcome, _) = build(dir.path(), &text);
        let files = [("main", text.as_str())];
        assert_eq!(outcome, clean_with(&files, true), "{ty}");
    }
}

/// `used` reaches `main`, `spare` nothing; `word` is `spare`'s text.
#[cfg(feature = "llvm")]
fn unreached_files(word: &str, add: i32) -> Vec<(String, String)> {
    let mut text = String::from("pub fn work(n: i32) -> i32 {\n    let mut total = n\n");
    for step in 0..60 {
        text.push_str(&format!(
            "    if total % {} == {step} {{\n        total = total * 3 + {add}\n    }}\n",
            step + 2
        ));
    }
    text.push_str("    total\n}\n");
    let spare = format!("pub fn spare() -> usize {{\n    \"{word}\".len()\n}}\n");
    let main = "fn main() {\n    println(\"{}\", pkg::a::work(1) + pkg::b::work(2))\n}\n";
    vec![
        ("main".to_string(), main.to_string()),
        ("a".to_string(), text.clone()),
        ("b".to_string(), text.replace("* 3", "* 5")),
        ("s".to_string(), spare),
    ]
}

/// A release edit no instance key sees emits nothing and keeps the
/// executable; one it sees still rebuilds. Unsplit here, split in the child.
#[cfg(feature = "llvm")]
#[test]
fn a_release_edit_nothing_reaches_emits_and_links_nothing() {
    if crate::pool::filtered() {
        return;
    }
    unreached_edits(None);
    let dir = tempfile::tempdir().expect("tempdir");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "incremental::unreached_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("SHIBA_LLVM_SPLIT", "4")
        .env("SHIBA_LLVM_TIME", "1")
        .env("SHIBA_UNREACHED_CHILD", dir.path())
        .output()
        .expect("run the child");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}{errors}");
    assert!(text.contains("1 passed"), "{text}");
    assert!(errors.contains("llvm partial: unchanged"), "{errors}");
}

#[cfg(feature = "llvm")]
#[test]
#[ignore = "run by a_release_edit_nothing_reaches_emits_and_links_nothing"]
fn unreached_child() {
    if crate::pool::filtered() {
        return;
    }
    if let Some(dir) = std::env::var_os("SHIBA_UNREACHED_CHILD") {
        unreached_edits(Some(Path::new(&dir)));
    }
}

/// An edit built in pieces, then one no instance key
/// sees: the relink takes every piece, not only each partition's first.
#[cfg(feature = "llvm")]
#[test]
fn a_reused_partition_built_in_pieces_links_every_piece() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "incremental::pieces_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("SHIBA_LLVM_SPLIT", "8")
        .env("SHIBA_LLVM_PIECE", "100")
        .env("SHIBA_LLVM_TIME", "1")
        .env("SHIBA_PIECES_CHILD", dir.path())
        .output()
        .expect("run the child");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}{errors}");
    assert!(text.contains("1 passed"), "{text}");
    assert!(errors.contains("llvm partial: unchanged"), "{errors}");
}

#[cfg(feature = "llvm")]
#[test]
#[ignore = "run by a_reused_partition_built_in_pieces_links_every_piece"]
fn pieces_child() {
    if crate::pool::filtered() {
        return;
    }
    let Some(dir) = std::env::var_os("SHIBA_PIECES_CHILD") else {
        return;
    };
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let dir = Path::new(&dir).join("app");
    let build = |add: i32, word: &str| {
        let src = dir.join("src");
        fs::create_dir_all(&src).expect("create src");
        for (module, text) in unreached_files(word, add) {
            fs::write(src.join(format!("{module}.shiba")), text).expect("write a file");
        }
        build_verified(&dir, true, &std, false, Profile::Release, None, false)
    };
    let pieces = || {
        fs::read_dir(dir.join("out/.incremental/llvm"))
            .expect("the partition cache")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".s"))
            .count()
    };
    let (first, _) = build(1, "a");
    assert!(first.run.is_some(), "{first:?}");
    // A body edit: its partition is built in pieces.
    let (edited, stats) = build(2, "a");
    assert!(stats.cgus_built >= 1, "{stats:?}");
    assert!(edited.run.is_some(), "{edited:?}");
    assert!(pieces() > 1, "no partition was built in pieces");
    // An edit no key sees: the relink takes the pieces from the cache.
    let (again, stats) = build(2, "b");
    assert_eq!(stats.cgus_built, 0, "{stats:?}");
    assert_eq!(again.run, edited.run, "{}", again.diagnostics);
}

#[cfg(feature = "llvm")]
fn unreached_edits(at: Option<&Path>) {
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = at.unwrap_or(temp.path()).join("pkg");
    let build = |dir: &Path, word: &str, add: i32, partial: Option<bool>| {
        let src = dir.join("src");
        fs::create_dir_all(&src).expect("create src");
        for (module, text) in unreached_files(word, add) {
            fs::write(src.join(format!("{module}.shiba")), text).expect("write a file");
        }
        build_at_partial(dir, true, &std, false, Profile::Release, partial)
    };
    let exe = |dir: &Path| {
        fs::read(dir.join(format!("out/app{}", std::env::consts::EXE_SUFFIX)))
            .expect("the executable")
    };
    let whole = dir.with_file_name("whole");
    let (first, _) = build(&dir, "a", 1, None);
    assert!(first.run.is_some(), "{first:?}");
    let clean = exe(&dir);
    for word in ["b", "c"] {
        let (edited, stats) = build(&dir, word, 1, None);
        assert!(stats.mono_partial, "{stats:?}");
        assert!(stats.checked <= 2, "{stats:?}");
        assert_eq!(stats.cgus_built, 0, "{stats:?}");
        assert!(!stats.linked, "{stats:?}");
        assert_eq!(edited.run, first.run);
        assert!(exe(&dir) == clean, "{word}: the executable changed");
        let (other, _) = build(&whole, word, 1, Some(false));
        assert_eq!(edited, other);
        assert!(exe(&whole) == clean, "{word}: differs from the whole build");
    }
    // A reached edit still rebuilds and relinks.
    let (edited, stats) = build(&dir, "c", 2, None);
    assert!(stats.cgus_built >= 1, "{stats:?}");
    assert!(stats.linked, "{stats:?}");
    assert_ne!(edited.run, first.run);
    let (other, _) = build(&whole, "c", 2, Some(false));
    assert_eq!(edited, other);
    assert!(exe(&dir) == exe(&whole), "the reached edit differs");
}

/// Closures over or-pattern bindings and inside guards
/// keep stable keys across edits (`SHIBA_MONO_VERIFY` checks the keys).
#[test]
fn closures_over_or_pattern_bindings_and_in_guards_follow_each_edit() {
    if crate::pool::filtered() {
        return;
    }
    let base = include_str!("../../../tests/run/closure_or_pattern_guard.shiba");
    let base = base
        .lines()
        .skip_while(|l| l.starts_with("//!"))
        .collect::<Vec<_>>()
        .join("\n");
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, _) = build(dir.path(), &base);
    assert_eq!(first, clean(&base));
    assert!(first.run.is_some(), "{}", first.diagnostics);
    let mut text = base;
    for (from, to) in [
        ("f(g(1)) +", "f(g(2)) +"),
        ("apply(|x| x + n, k) > 6", "apply(|x| x + n + 1, k) > 6"),
        ("fn main() {", "// top\nfn main() {"),
        ("x * k, 2)", "x * k + n, 2)"),
    ] {
        assert!(text.contains(from), "{from}");
        text = text.replacen(from, to, 1);
        let (outcome, _) = build(dir.path(), &text);
        assert_eq!(outcome, clean(&text), "{from}");
        assert!(outcome.run.is_some(), "{from}: {}", outcome.diagnostics);
        let (rel, _) = build_release(dir.path(), &text);
        assert_eq!(rel, clean_release(&text), "{from} (release)");
    }
}

/// A release edit that makes a callee panic, where it could not,
/// emits its caller again with an `invoke` (the caller's key holds what it
/// read of the unwind analysis), whether mono collects partially or not;
/// and the way back.
#[test]
fn a_callee_that_starts_to_panic_rebuilds_its_callers() {
    if crate::pool::filtered() {
        return;
    }
    // Seen through a drop during the panic, which LLVM code on Windows
    // skips (docs/windows.md, "Panics in release builds").
    if cfg!(all(windows, feature = "llvm")) {
        return;
    }
    let base = "struct Noisy {}\n\nimpl Drop for Noisy {\n    fn drop(&mut self) {\n        println(\"drop\")\n    }\n}\n\n#[inline(never)]\nfn helper(x: u8) -> u8 {\n    x\n}\n\nfn work() -> u8 {\n    let _n = Noisy {}\n    helper(255)\n}\n\nfn main() {\n    let h = std::thread::spawn(fn() -> u8 { work() })\n    println(\"err {}\", h.join().is_err())\n}\n";
    let panics = base.replace("    x\n}", "    x + 1\n}");
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    for partial in [Some(true), Some(false)] {
        let dir = tempfile::tempdir().expect("tempdir");
        let (first, _) = build_release(dir.path(), base);
        let stdout = |outcome: &Outcome| outcome.run.as_ref().map(|run| run.0.clone());
        assert_eq!(
            stdout(&first).as_deref(),
            Some("drop\nerr false\n"),
            "{first:?}"
        );
        let main = dir.path().join("src/main.shiba");
        for (text, expected) in [
            (&panics, "drop\nerr true\n"),
            (&base.to_string(), "drop\nerr false\n"),
        ] {
            fs::write(&main, text).expect("edit");
            let (edited, _) =
                build_at_partial(dir.path(), true, &std, false, Profile::Release, partial);
            assert_eq!(
                stdout(&edited).as_deref(),
                Some(expected),
                "{partial:?}: {edited:?}"
            );
            assert_eq!(edited, clean_release(text), "{partial:?}");
        }
    }
}

/// A release edit that adds a call without changing what may unwind
/// changes only the edited instance's unwind digest: its sparse list's key
/// takes the new digest, so mono does not collect whole a second time.
#[cfg(feature = "llvm")]
#[test]
fn a_new_callee_with_the_same_verdicts_keeps_the_sparse_list() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "incremental::sparse_digest_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("SHIBA_LLVM_SPLIT", "8")
        .env("SHIBA_SPLIT_CHILD", dir.path())
        .output()
        .expect("run the child");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}{errors}");
    assert!(text.contains("1 passed"), "{text}");
}

#[test]
#[ignore = "run by a_new_callee_with_the_same_verdicts_keeps_the_sparse_list"]
fn sparse_digest_child() {
    if crate::pool::filtered() {
        return;
    }
    let Some(dir) = std::env::var_os("SHIBA_SPLIT_CHILD") else {
        return;
    };
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let bulk = |name: &str| {
        let mut text = format!("pub fn {name}(n: i32) -> i32 {{\n    let mut total = n\n");
        for step in 0..60 {
            text.push_str(&format!(
                "    if total % {} == {step} {{\n        total = (total * 3 + 1) % 100003\n    }}\n",
                step + 2
            ));
        }
        text.push_str("    total\n}\n");
        text
    };
    let main = "fn main() {\n    println(\"{} {}\", pkg::a::mix(6, 3), pkg::a::bulk_a(1) + pkg::b::bulk_b(1) + pkg::c::bulk_c(1))\n}\n";
    let b =
        bulk("bulk_b") + "\n#[inline(never)]\npub fn step(h: u64, x: u64) -> u64 {\n    h ^ x\n}\n";
    let c = bulk("bulk_c");
    let base = bulk("bulk_a")
        + "\n#[inline(never)]\npub fn mix(a: u64, b: u64) -> u64 {\n    pkg::b::step(a, b)\n}\n";
    // Same line count, same verdicts: `mix`'s digest alone changes.
    let edited = base.replace("step(a, b)", "step(pkg::b::step(a, b), a)");
    let build = |dir: &Path, a: &str| {
        let files = [
            ("main", main),
            ("a", a),
            ("b", b.as_str()),
            ("c", c.as_str()),
        ];
        build_in(dir, &files, true, &std, false, Profile::Release)
    };
    let dir = Path::new(&dir).join("pkg");
    let (first, _) = build(&dir, &base);
    for text in [&edited, &base] {
        let (outcome, stats) = build(&dir, text);
        assert!(stats.mono_partial, "{stats:?}");
        assert!(!stats.mono_again, "{stats:?}");
        let fresh = tempfile::tempdir().expect("tempdir");
        assert_eq!(outcome, build(fresh.path(), text).0);
    }
    assert_eq!(build(&dir, &base).0, first);
}

/// [`a_callee_that_starts_to_panic_rebuilds_its_callers`] across
/// partitions: the caller's partition, whose source did not change, is
/// emitted again because its key holds the callee's unwind verdict.
#[cfg(feature = "llvm")]
#[test]
fn a_callee_that_starts_to_panic_rebuilds_its_callers_partition() {
    if crate::pool::filtered() {
        return;
    }
    // Seen through a drop during the panic, which LLVM code on Windows
    // skips (docs/windows.md, "Panics in release builds").
    if cfg!(all(windows, feature = "llvm")) {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "incremental::unwind_split_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("SHIBA_LLVM_SPLIT", "8")
        .env("SHIBA_SPLIT_CHILD", dir.path())
        .output()
        .expect("run the child");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}{errors}");
    assert!(text.contains("1 passed"), "{text}");
}

#[test]
#[ignore = "run by a_callee_that_starts_to_panic_rebuilds_its_callers_partition"]
fn unwind_split_child() {
    if crate::pool::filtered() {
        return;
    }
    let Some(dir) = std::env::var_os("SHIBA_SPLIT_CHILD") else {
        return;
    };
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    // A body large enough to give its module a partition of its own.
    let bulk = |name: &str| {
        let mut text = format!("pub fn {name}(n: i32) -> i32 {{\n    let mut total = n\n");
        for step in 0..60 {
            text.push_str(&format!(
                "    if total % {} == {step} {{\n        total = (total * 3 + 1) % 100003\n    }}\n",
                step + 2
            ));
        }
        text.push_str("    total\n}\n");
        text
    };
    let main = "fn main() {\n    let h = std::thread::spawn(fn() -> u8 { pkg::a::work() })\n    println(\"err {} {} {}\", h.join().is_err(), pkg::a::bulk_a(1) + pkg::b::bulk_b(1) + pkg::c::bulk_c(1), pkg::c::boom(1))\n}\n";
    // `boom`'s panic location is in both builds: the edit adds none, so it
    // is not built whole for a new line base.
    let c = bulk("bulk_c") + "\n#[inline(never)]\npub fn boom(x: u8) -> u8 {\n    x + 1\n}\n";
    // Each module heavy enough for a partition of its own.
    let a = bulk("bulk_a") + "\nstruct Noisy {}\n\nimpl Drop for Noisy {\n    fn drop(&mut self) {\n        println(\"drop\")\n    }\n}\n\npub fn work() -> u8 {\n    let _n = Noisy {}\n    pkg::b::helper(255)\n}\n";
    let quiet = bulk("bulk_b") + "\n#[inline(never)]\npub fn helper(x: u8) -> u8 {\n    x\n}\n";
    let loud = quiet.replace("    x\n}", "    pkg::c::boom(x)\n}");
    let build = |dir: &Path, b: &str| {
        let files = [
            ("main", main),
            ("a", a.as_str()),
            ("b", b),
            ("c", c.as_str()),
        ];
        build_in(dir, &files, true, &std, false, Profile::Release)
    };
    let dir = Path::new(&dir).join("pkg");
    let (first, _) = build(&dir, &quiet);
    let stdout = |outcome: &Outcome| outcome.run.as_ref().map(|run| run.0.clone());
    assert!(
        stdout(&first).is_some_and(|out| out.starts_with("drop\nerr false")),
        "{first:?}"
    );
    let (edited, stats) = build(&dir, &loud);
    assert!(
        stdout(&edited).is_some_and(|out| out.starts_with("drop\nerr true")),
        "{edited:?}"
    );
    // `b`'s partition and `a`'s, whose `call` became an `invoke`.
    assert!(stats.cgus_built >= 2, "{stats:?}");
    let fresh = tempfile::tempdir().expect("tempdir");
    assert_eq!(edited, build(fresh.path(), &loud).0);
    let (back, _) = build(&dir, &quiet);
    assert_eq!(back, first);
}

/// A callee two calls down that starts to panic rebuilds the
/// partitions of its callers, whose source did not change, through the
/// unwind digests in their keys alone: test-only
/// `SHIBA_TEST_UNWIND_DIGEST_ONLY` leaves `nounwind` out of the declaration
/// heads partitions are also compared by.
#[cfg(feature = "llvm")]
#[test]
fn the_unwind_digest_alone_rebuilds_callers_partitions() {
    if crate::pool::filtered() {
        return;
    }
    // Seen through a drop during the panic, which LLVM code on Windows
    // skips (docs/windows.md, "Panics in release builds").
    if cfg!(all(windows, feature = "llvm")) {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "incremental::unwind_digest_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("SHIBA_LLVM_SPLIT", "8")
        .env("SHIBA_SPLIT_CHILD", dir.path())
        .env("SHIBA_TEST_UNWIND_DIGEST_ONLY", "1")
        .output()
        .expect("run the child");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}{errors}");
    assert!(text.contains("1 passed"), "{text}");
}

#[test]
#[ignore = "run by the_unwind_digest_alone_rebuilds_callers_partitions"]
fn unwind_digest_child() {
    if crate::pool::filtered() {
        return;
    }
    let Some(dir) = std::env::var_os("SHIBA_SPLIT_CHILD") else {
        return;
    };
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let bulk = |name: &str| {
        let mut text = format!("pub fn {name}(n: i32) -> i32 {{\n    let mut total = n\n");
        for step in 0..60 {
            text.push_str(&format!(
                "    if total % {} == {step} {{\n        total = (total * 3 + 1) % 100003\n    }}\n",
                step + 2
            ));
        }
        text.push_str("    total\n}\n");
        text
    };
    let main = "fn main() {\n    let h = std::thread::spawn(fn() -> u8 { pkg::a::work() })\n    println(\"err {} {}\", h.join().is_err(), pkg::a::bulk_a(1) + pkg::b::bulk_b(1) + pkg::c::bulk_c(1) + i32::from(pkg::c::calm(1) + pkg::c::boom(1) + pkg::a::both(1)))\n}\n";
    let a = bulk("bulk_a") + "\nstruct Noisy {}\n\nimpl Drop for Noisy {\n    fn drop(&mut self) {\n        println(\"drop\")\n    }\n}\n\npub fn work() -> u8 {\n    let _n = Noisy {}\n    pkg::b::helper(255)\n}\n\n#[inline(never)]\npub fn both(x: u8) -> u8 {\n    pkg::c::calm(x) + pkg::c::boom(x)\n}\n";
    // Only `c` changes: `helper` and `work` keep their source.
    let b = bulk("bulk_b")
        + "\n#[inline(never)]\npub fn helper(x: u8) -> u8 {\n    pkg::c::deep(x)\n}\n";
    // `deep` calls `calm` or `boom`, each called from two modules in both
    // builds: the edit adds no instance, no line base and no local callee,
    // so the build is not retried whole.
    let quiet = bulk("bulk_c")
        + "\n#[inline(never)]\npub fn calm(x: u8) -> u8 {\n    x\n}\n\n#[inline(never)]\npub fn boom(x: u8) -> u8 {\n    let a = [x, 2u8, 7u8]\n    a[(x / 64) as usize]\n}\n\n#[inline(never)]\npub fn deep(x: u8) -> u8 {\n    calm(x)\n}\n";
    let loud = quiet.replace("    calm(x)\n}", "    boom(x)\n}");
    let build = |dir: &Path, c: &str| {
        let files = [
            ("main", main),
            ("a", a.as_str()),
            ("b", b.as_str()),
            ("c", c),
        ];
        build_in(dir, &files, true, &std, false, Profile::Release)
    };
    let dir = Path::new(&dir).join("pkg");
    let (first, _) = build(&dir, &quiet);
    let stdout = |outcome: &Outcome| outcome.run.as_ref().map(|run| run.0.clone());
    assert!(
        stdout(&first).is_some_and(|out| out.starts_with("drop\nerr false")),
        "{first:?}"
    );
    let (edited, stats) = build(&dir, &loud);
    assert!(
        stdout(&edited).is_some_and(|out| out.starts_with("drop\nerr true")),
        "{edited:?}"
    );
    // `helper` turned from `nounwind` to may-unwind, so `helper`'s and
    // `work`'s keys changed by their digests and their partitions are
    // built with `deep`'s (2 without the digest); the rest are kept.
    assert!(stats.cgus_built >= 3 && stats.cgus_reused > 0, "{stats:?}");
    let fresh = tempfile::tempdir().expect("tempdir");
    assert_eq!(edited, build(fresh.path(), &loud).0);
}

/// An edit to a mid-sized body that callers in many partitions call
/// rebuilds only its own partition: no other keeps a copy of it.
#[cfg(feature = "llvm")]
#[test]
fn a_hub_edit_rebuilds_one_partition() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "incremental::hub_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("SHIBA_LLVM_SPLIT", "8")
        .env("SHIBA_LLVM_TIME", "1")
        .env("SHIBA_SPLIT_CHILD", dir.path())
        .output()
        .expect("run the child");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}{errors}");
    assert!(text.contains("1 passed"), "{text}");
    assert!(!errors.contains("retried whole"), "{errors}");
    assert!(errors.contains("llvm import: 1 wide"), "{errors}");
}

#[test]
#[ignore = "run by a_hub_edit_rebuilds_one_partition"]
fn hub_child() {
    if crate::pool::filtered() {
        return;
    }
    let Some(dir) = std::env::var_os("SHIBA_SPLIT_CHILD") else {
        return;
    };
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let names: Vec<String> = (0..8).map(|at| format!("m{at}")).collect();
    let caller = |name: &str| {
        let mut text =
            format!("pub fn {name}(n: i32) -> i32 {{\n    let mut total = pkg::hub::hub(n)\n");
        for step in 0..60 {
            text.push_str(&format!(
                "    if total % {} == {step} {{\n        total = (total * 3 + 1) % 100003\n    }}\n",
                step + 2
            ));
        }
        text.push_str("    total\n}\n");
        text
    };
    let hub = |k: i32| {
        format!(
            "pub fn hub(x: i32) -> i32 {{\n    let mut t = x ^ {k}\n    if (t & 1) == 1 {{\n        t = t ^ 85\n    }}\n    if (t & 2) == 2 {{\n        t = t | 256\n    }}\n    if (t & 4) == 4 {{\n        t = t ^ 1365\n    }}\n    t & 1023\n}}\n"
        )
    };
    let sum: Vec<String> = names.iter().map(|m| format!("pkg::{m}::{m}(4)")).collect();
    let main = format!(
        "fn main() {{\n    println(\"{{}}\", {})\n}}\n",
        sum.join(" + ")
    );
    let texts: Vec<String> = names.iter().map(|m| caller(m)).collect();
    let build = |dir: &Path, k: i32| {
        let hub = hub(k);
        let mut files = vec![("main", main.as_str()), ("hub", hub.as_str())];
        files.extend(
            names
                .iter()
                .map(String::as_str)
                .zip(texts.iter().map(String::as_str)),
        );
        build_in(dir, &files, true, &std, false, Profile::Release)
    };
    let dir = Path::new(&dir).join("pkg");
    let (first, _) = build(&dir, 1);
    let (edited, stats) = build(&dir, 2);
    assert_ne!(edited.run, first.run, "{edited:?}");
    // `hub`'s partition and the edit partition; with a copy of `hub` in
    // each caller's, every caller's too.
    assert_eq!(stats.cgus_built, 2, "{stats:?}");
    let fresh = tempfile::tempdir().expect("tempdir");
    assert_eq!(edited, build(fresh.path(), 2).0);
}

/// A build that cannot use the stored manifest says why, so a changed
/// std file set is not mistaken for a body edit.
#[test]
fn a_dropped_manifest_names_its_cause() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let one = "fn main() {\n    println(\"{}\", 1)\n}\n";
    let (_, stats) = build_with(dir.path(), &[("main", one)], true);
    assert_eq!(stats.dropped, None, "{stats:?}");
    let two = "fn main() {\n    println(\"{}\", 2)\n}\n";
    let (_, stats) = build_with(dir.path(), &[("main", two)], true);
    assert_eq!(stats.dropped, None, "{stats:?}");
    // Naming `Rc` loads another std file.
    let rc = "use std::rc::Rc\n\nfn main() {\n    let r = Rc::new(2)\n    println(\"{}\", *r)\n}\n";
    let (_, stats) = build_with(dir.path(), &[("main", rc)], true);
    assert_eq!(stats.dropped, Some("global"), "{stats:?}");
}

/// A two-package check. `a` sits at `dir/a`, `b` at `dir/b` and names it.
/// Each call checks `b` against `a`'s current text, reusing `resident`, so the
/// second call has to notice the edit without the cache being cleared.
fn check_ab(
    dir: &Path,
    [a, b]: [&str; 2],
    resident: Option<Resident>,
) -> (String, Option<Resident>) {
    for (name, text) in [("a", a), ("b", b)] {
        let src = dir.join(name).join("src");
        fs::create_dir_all(&src).expect("create src");
        let path = src.join("main.shiba");
        if fs::read_to_string(&path).ok().as_deref() != Some(text) {
            fs::write(&path, text).expect("write a source");
        }
    }
    let a_dir = dir.join("a");
    let b_dir = dir.join("b");
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let mut package = PackageSource::load("b", &b_dir).expect("load b");
    package.add_dependency("a", &a_dir).expect("load a");
    package.add_dependency("std", &std).expect("load std");
    let mut session = Session::with_resident(
        Options {
            root: b_dir.clone(),
            out_dir: b_dir.join("out"),
            emit: Emit::Check,
            incremental: true,
            std_path: Some(std),
            ..Options::default()
        },
        resident,
    );
    let _ = session.compile_package(&package);
    let diagnostics = session
        .render_diagnostics()
        .replace(&dir.display().to_string(), "<dir>");
    let resident = session.take_resident();
    drop(session);
    if let Some(resident) = &resident {
        drop(resident.take_graves());
    }
    (diagnostics, resident)
}

/// `a::S`'s field changes from `&'a str` to `Cell<&'a str>`, so `S`
/// stops being covariant and `b`'s use of that covariance must be reported.
#[test]
fn a_std_cell_field_makes_a_covariant_struct_invariant() {
    if crate::pool::filtered() {
        return;
    }
    let before = "pub struct S<'a> { text: &'a str }\n\npub fn make<'a>(text: &'a str) -> S<'a> {\n    S { text: text }\n}\n";
    let after = "use std::cell::Cell\n\npub struct S<'a> { text: Cell<&'a str> }\n\npub fn make<'a>(text: &'a str) -> S<'a> {\n    S { text: Cell::new(text) }\n}\n";
    let b = "use a::S\n\nfn shorten<'a>(s: S<'static>) -> S<'a> {\n    s\n}\n\nfn main() {\n    let s = a::make(\"x\")\n    let _ = shorten(s)\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, resident) = check_ab(dir.path(), [before, b], None);
    assert!(
        !first.contains("E0805"),
        "the first check should be clean: {first}"
    );
    let (second, _) = check_ab(dir.path(), [after, b], resident);
    assert!(
        second.contains("E0805"),
        "the second check is stale: `S` became invariant and `b` still coerces it: {second}"
    );
}

/// `a`'s impl changes from `impl<'a> Len for W<'a>` to
/// `impl Len for W<'static>`, so `b`'s non-`'static` `W` no longer has `Len`.
#[test]
fn an_impl_narrowed_to_static_stops_covering_a_borrowed_type() {
    if crate::pool::filtered() {
        return;
    }
    let before = "pub trait Len { fn len(self) -> usize }\n\npub struct W<'a> { pub text: &'a str }\n\nimpl<'a> Len for W<'a> {\n    fn len(self) -> usize {\n        self.text.len()\n    }\n}\n";
    let after = "pub trait Len { fn len(self) -> usize }\n\npub struct W<'a> { pub text: &'a str }\n\nimpl Len for W<'static> {\n    fn len(self) -> usize {\n        self.text.len()\n    }\n}\n";
    let b = "use a::Len\nuse a::W\n\nfn measure<T: Len>(t: T) -> usize {\n    t.len()\n}\n\nfn run<'a>(text: &'a str) -> usize {\n    measure(W { text: text })\n}\n\nfn main() {\n    println(\"{}\", run(\"x\"))\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, resident) = check_ab(dir.path(), [before, b], None);
    assert!(
        !first.contains("E08"),
        "the first check should be clean: {first}"
    );
    let (second, _) = check_ab(dir.path(), [after, b], resident);
    assert!(
        second.contains("E08"),
        "the second check is stale: the impl no longer covers `W<'a>`: {second}"
    );
}

/// `a::f`'s where-clause gains `'a: 'static`, so `b`'s call with a
/// shorter lifetime must be reported.
#[test]
fn a_where_clause_gaining_static_is_seen_by_the_caller() {
    if crate::pool::filtered() {
        return;
    }
    let before = "pub fn f<'a>(x: &'a str) -> usize {\n    x.len()\n}\n";
    let after = "pub fn f<'a>(x: &'a str) -> usize where 'a: 'static {\n    x.len()\n}\n";
    let b = "fn run<'a>(x: &'a str) -> usize {\n    a::f(x)\n}\n\nfn main() {\n    println(\"{}\", run(\"x\"))\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, resident) = check_ab(dir.path(), [before, b], None);
    assert!(
        !first.contains("E08"),
        "the first check should be clean: {first}"
    );
    let (second, _) = check_ab(dir.path(), [after, b], resident);
    assert!(
        second.contains("E08"),
        "the second check is stale: the where-clause now needs `'a: 'static`: {second}"
    );
}

/// The impl's where-clause gains `'b: 'static`, so a call from another file with a shorter
/// lifetime must be reported as a clean build does.
#[test]
fn an_impls_where_clause_gaining_static_is_seen_by_another_file() {
    if crate::pool::filtered() {
        return;
    }
    let of = |bound: &str, value: &str| {
        format!("pub struct Of<'b> {{ pub v: &'b u8 }}\n\nimpl<'b> Of<'b>{bound} {{\n    pub fn o(s: &'b str) -> &'static str {{\n        {value}\n    }}\n}}\n")
    };
    let user =
        "use crate::h::Of\n\npub fn go<'a>(s: &'a str) -> usize {\n    Of::<'a>::o(s).len()\n}\n";
    let main = "mod h\nmod u\n\nfn main() {\n    println(\"{}\", u::go(\"x\"))\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let build = |h: &str| build_with(dir.path(), &[("main", main), ("h", h), ("u", user)], true).0;
    let first = build(&of("", "\"st\""));
    assert!(first.run.is_some(), "{first:?}");
    let second = build(&of(" where 'b: 'static", "s"));
    assert!(second.diagnostics.contains("E0805"), "{second:?}");
}

/// A function that calls an impl's constant, a closure, with a wrong lifetime is refused
/// each time, also when it alone is checked again.
#[test]
fn a_wrong_lifetime_through_a_constant_closure_is_reported_again() {
    if crate::pool::filtered() {
        return;
    }
    let text = |body: &str| {
        format!("struct Of<T>(T)\n\nimpl<'a, 'b> Of<&'a &'b str> {{\n    const O: fn(&'b str) -> &'a str = fn(x) {{ x }}\n}}\n\nfn f<'x>(x: &'x str) -> &'static str {{\n    {body}(Of::<&'static &'x str>::O)(x)\n}}\n\nfn main() {{\n    println(\"{{}}\", f(\"x\"))\n}}\n")
    };
    let dir = tempfile::tempdir().expect("tempdir");
    for body in ["", "", "let _y = 1\n    ", "let _y = 2\n    "] {
        let (outcome, _) = build_with(dir.path(), &[("main", &text(body))], true);
        assert!(outcome.diagnostics.contains("E0805"), "{outcome:?}");
    }
}

/// `a::opaque()` returns `impl Fn() -> &'a str + '_`, and the body
/// changes which lifetime the closure returns, which `b` relies on.
#[test]
fn an_opaque_returning_closure_is_rechecked_when_its_body_changes() {
    if crate::pool::filtered() {
        return;
    }
    let before = "pub fn opaque<'a>(text: &'a str) -> impl Fn() -> &'a str + '_ {\n    move fn() -> &'a str { text }\n}\n";
    let after = "pub fn opaque<'a>(text: &'a str) -> impl Fn() -> &'a str + '_ {\n    move fn() -> &'a str { \"x\" }\n}\n";
    let b = "fn run<'a>(text: &'a str) -> &'a str {\n    let f = a::opaque(text)\n    f()\n}\n\nfn main() {\n    println(\"{}\", run(\"x\"))\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, resident) = check_ab(dir.path(), [before, b], None);
    assert!(
        !first.contains("E08"),
        "the first check should be clean: {first}"
    );
    let (_, resident) = check_ab(dir.path(), [after, b], resident);
    // The verdict may stay clean — the returned lifetime is unchanged — but the
    // second check must not be served from a key that still says `text`.
    let (third, _) = check_ab(dir.path(), [before, b], resident);
    assert!(
        !third.contains("E08"),
        "the third check disagrees with the first: {third}"
    );
}

/// A closure body changes so the summary it contributes does. The
/// signature is untouched; the body stops moving its capture in, so the closure
/// borrows `text` instead of owning it and the recheck must report it.
#[test]
fn a_closure_body_edit_is_rechecked() {
    if crate::pool::filtered() {
        return;
    }
    let before = "pub fn make<'a>(text: &'a str) -> impl Fn() -> &'a str + '_ {\n    move fn() -> &'a str { text }\n}\n";
    let after = "pub fn make<'a>(text: &'a str) -> impl Fn() -> &'a str + '_ {\n    fn() -> &'a str { text }\n}\n";
    let b = "fn run<'a>(text: &'a str) -> &'a str {\n    let f = a::make(text)\n    f()\n}\n\nfn main() {\n    println(\"{}\", run(\"x\"))\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, resident) = check_ab(dir.path(), [before, b], None);
    assert!(
        !first.contains("E08"),
        "the first check should be clean: {first}"
    );
    let (second, _) = check_ab(dir.path(), [after, b], resident);
    assert!(
        second.contains("E0805"),
        "the second check is stale: the closure now borrows its capture: {second}"
    );
}

/// An edit that adds or drops a std instance rebuilds std's unit,
/// which must not push the build back to a whole collection.
#[test]
fn an_edit_that_changes_a_std_instance_stays_partial() {
    if crate::pool::filtered() {
        return;
    }
    let start = "\
use std::collections::HashMap

fn probe(v: &Vec<u8>) -> bool {
    v.is_empty()
}

fn main() {
    let v: Vec<u8> = Vec::new()
    println(\"{}\", probe(&v))
    // std instances in bulk: the unit they share outweighs the user's.
    let mut map: HashMap<String, Vec<i64>> = HashMap::new()
    map.insert(format(\"{}\", 1), vec![3, 1, 2])
    let mut all: Vec<i64> = map.values().flatten().copied().collect()
    all.sort()
    let names: Vec<String> = all.iter().map(fn(n: &i64) -> String { format(\"n{}\", n) }).collect()
    println(\"{} {:?}\", names.join(\",\"), map.get(\"1\"))
}
";
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, stats) = build(dir.path(), start);
    assert_eq!(first, clean(start));
    assert!(first.run.is_some(), "{}", first.diagnostics);
    assert!(!stats.mono_partial, "{stats:?}");
    let mut text = start.to_string();
    for (from, to) in [
        ("v.is_empty()", "v.len() == 0"),
        ("v.len() == 0", "v.is_empty()"),
    ] {
        text = text.replacen(from, to, 1);
        let (outcome, stats) = build(dir.path(), &text);
        assert_eq!(outcome, clean(&text), "{from}");
        assert!(stats.mono_partial, "{from}: {stats:?}");
    }
}

/// `main` prints `a::b::go()` and what `more` says; `a` is each of
/// `parents` in turn, built with and without a resident as a clean build.
/// Returns what each build invalidated.
fn rebinds(parents: &[&str], child: &str, more: &str) -> Vec<usize> {
    let p = "pub const N: i64 = 1\npub struct S {\n    pub v: i64\n}\npub trait T {\n    fn m(&self) -> i64 {\n        1\n    }\n    fn k() -> i64 {\n        1\n    }\n}\nimpl T for i64 {}\npub enum E {\n    A\n    B\n}\npub fn f() -> i64 {\n    1\n}\npub fn g() -> i64 {\n    10\n}\n";
    let q = p
        .replace("= 1", "= 2")
        .replace("        1\n", "        2\n")
        .replace("    1\n", "    2\n")
        .replace("    A\n    B\n", "    B\n    A\n")
        .replace("v: i64", "v: i32")
        .replace("10", "20");
    let main = format!("use pkg::a\n\nfn main() {{\n    println(\"{{}}\", a::b::go())\n{more}}}\n");
    let of = |a| {
        [
            ("p", p),
            ("q", q.as_str()),
            ("a", a),
            ("a/b", child),
            ("c", UNRELATED),
            ("main", main.as_str()),
        ]
    };
    let (cold, warm) = (
        tempfile::tempdir().expect("tempdir"),
        tempfile::tempdir().expect("tempdir"),
    );
    for dir in [&cold, &warm] {
        fs::create_dir_all(dir.path().join("src/a")).expect("create src/a");
    }
    let mut resident = Some(Resident::new());
    let mut out = Vec::new();
    for a in parents {
        let files = of(a);
        let fresh = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(fresh.path().join("src/a")).expect("create src/a");
        let (want, _) = build_with(fresh.path(), &files, true);
        let (got, stats) = build_with(cold.path(), &files, true);
        assert_eq!(got, want, "{a}\n{child}");
        let (got, _) = build_kept(warm.path(), &files, &mut resident);
        assert_eq!(got, want, "resident: {a}\n{child}");
        out.push(stats.invalidated);
    }
    out
}

/// A `use` of the parent binds a name for the child's glob.
#[test]
fn a_use_edit_in_a_parent_rebinds_its_childs_names() {
    if crate::pool::filtered() {
        return;
    }
    let glob = "use pkg::a::*\n\npub fn go() -> i64 {\n    f()\n}\n";
    let calls_h = "    println(\"{}\", a::h())\n";
    for used in ["*", "f", "g as f"] {
        for vis in ["", "pub "] {
            let a = |m: &str| {
                format!(
                    "pub mod b\n\n{vis}use pkg::{m}::{used}\n\npub fn h() -> i64 {{\n    f()\n}}\n"
                )
            };
            let (p, q) = (a("p"), a("q"));
            let more = if vis.is_empty() {
                calls_h.to_string()
            } else {
                format!("{calls_h}    println(\"{{}}\", a::f())\n")
            };
            rebinds(&[&p, &q, &p], glob, &more);
        }
    }
}

/// The names a type, a trait's method, a variant, a field's type, a
/// nested block and an inline module read are bound by the parent too.
#[test]
fn a_use_edit_in_a_parent_reaches_every_kind_of_name() {
    if crate::pool::filtered() {
        return;
    }
    let children = [
        "use pkg::a::*\n\npub fn go() -> i64 {\n    N\n}\n",
        "use pkg::a::*\n\npub struct W {\n    pub s: S\n}\n\nfn size<X>(_x: &X) -> i64 {\n    size_of::<X>() as i64\n}\n\nfn mk() -> W {\n    W { s: S { v: 3 } }\n}\n\npub fn go() -> i64 {\n    let w = mk()\n    size(&w)\n}\n",
        "use pkg::a::*\n\npub fn go() -> i64 {\n    let e = E::A\n    e as i64\n}\n",
        "use pkg::a::*\n\nfn of<X: T>() -> i64 {\n    X::k()\n}\n\npub fn go() -> i64 {\n    of::<i64>()\n}\n",
        "pub fn go() -> i64 {\n    use pkg::a::*\n    f()\n}\n",
        "pub mod c {\n    use pkg::a::*\n\n    pub fn go() -> i64 {\n        f() + N\n    }\n}\n\npub fn go() -> i64 {\n    c::go()\n}\n",
        "use pkg::a::*\n\npub fn go() -> i64 {\n    let g = fn() -> i64 { f() }\n    g()\n}\n",
        "use pkg::a::*\n\nconst M: i64 = N + 1\n\npub fn go() -> i64 {\n    M\n}\n",
    ];
    let a = |m: &str| format!("pub mod b\n\nuse pkg::{m}::*\n");
    let (p, q) = (a("p"), a("q"));
    for child in children {
        rebinds(&[&p, &q], child, "");
    }
}

/// A `use` that rebinds nothing leaves the other bodies' keys.
#[test]
fn a_use_edit_that_rebinds_nothing_rechecks_nothing_else() {
    if crate::pool::filtered() {
        return;
    }
    let child = "use pkg::a::*\n\npub fn go() -> i64 {\n    f()\n}\n";
    let a = "pub mod b\n\nuse pkg::p::f\n\npub fn h() -> i64 {\n    f()\n}\n";
    let more = a.replace(
        "use pkg::p::f\n",
        "use pkg::p::f\nuse pkg::q::g\nuse std::rc::Rc\n",
    );
    let glob = a.replace("pkg::p::f", "pkg::p::*");
    let more = more.replace("use std::rc::Rc\n", "");
    let counts = rebinds(&[a, &more, &glob], child, "");
    assert_eq!(counts[1], 0, "{counts:?}");
    // `h`: its own file's `use` reads otherwise.
    assert!(counts[2] <= 1, "{counts:?}");
}

/// A path through a module, a head from the root's `use`, a renamed
/// item's signature and an inline module's field follow their edits.
#[test]
fn an_edit_behind_a_path_or_a_rename_reaches_its_users() {
    if crate::pool::filtered() {
        return;
    }
    let p = "pub fn f() -> i64 {\n    1\n}\n\npub struct T {\n    pub v: i32\n}\n";
    let q = p.replace("    1\n", "    2\n").replace("v: i32", "v: i64");
    let print = |uses: &str, value: &str| {
        format!("{uses}\n\nfn main() {{\n    println(\"{{}}\", {value})\n}}\n")
    };
    let inline =
        "pub mod n {\n    use pkg::p::T\n\n    pub struct S {\n        pub t: T\n    }\n}\n";
    let sized = "size_of::<pkg::a::n::S>()";
    // Inline modules without a `use`; the outer one's own `m` is not theirs.
    let bare = ["f()", "m::f()", "size_of::<T>() as i64"].map(|value| {
        let text = "mod o {\n    pub mod n {\n        pub fn go() -> i64 {\n            V\n        }\n    }\n}\n\npub fn go() -> i64 {\n    o::n::go()\n}\n";
        let uses = "use pkg::p as m\nuse pkg::p::f\nuse pkg::p::T";
        (
            [
                String::new(),
                format!("use pkg::a as m\n\n{}", text.replace('V', value)),
                print(uses, "c::go()"),
            ],
            ("pkg::p", "pkg::q"),
        )
    });
    let cases = [
        // (a, c, main), and what the edit replaces in each file.
        (
            [
                "pub use pkg::p::f\n".to_string(),
                String::new(),
                print("", "a::f()"),
            ],
            ("::p::", "::q::"),
        ),
        (
            [
                String::new(),
                "pub fn go() -> i64 {\n    r::f()\n}\n".to_string(),
                print("use pkg::p as r", "c::go()"),
            ],
            ("::p ", "::q "),
        ),
        (
            [
                String::new(),
                "pub fn go() -> i64 {\n    k() + size_of::<U>() as i64\n}\n".to_string(),
                print("use pkg::p::f as k\nuse pkg::p::T as U", "c::go()"),
            ],
            ("::p::", "::q::"),
        ),
        (
            [
                "use pkg::p::f as g\n\npub fn go() -> i64 {\n    g()\n}\n".to_string(),
                String::new(),
                print("", "a::go()"),
            ],
            ("f() -> i64", "f() -> i32"),
        ),
        (
            [inline.to_string(), String::new(), print("", sized)],
            ("v: i32", "v: i64"),
        ),
    ];
    let cases = cases.into_iter().chain(bare);
    for ([a, c, main], (from, to)) in &cases.collect::<Vec<_>>() {
        let files = [
            ("p", p),
            ("q", q.as_str()),
            ("a", a),
            ("c", c),
            ("main", main),
        ];
        let edited: Vec<(&str, String)> = (files.iter())
            .map(|(name, text)| (*name, text.replace(from, to)))
            .collect();
        let edited: Vec<(&str, &str)> = (edited.iter()).map(|(n, t)| (*n, t.as_str())).collect();
        let (cold, warm) = (
            tempfile::tempdir().expect("tempdir"),
            tempfile::tempdir().expect("tempdir"),
        );
        let mut resident = Some(Resident::new());
        for files in [&files[..], &edited[..]] {
            let want = clean_with(files, true);
            assert_eq!(build_with(cold.path(), files, true).0, want, "{main}");
            assert_eq!(
                build_kept(warm.path(), files, &mut resident).0,
                want,
                "resident: {main}"
            );
        }
    }
}

/// A tag is a discriminant, which another file's constant may give.
#[test]
fn a_discriminant_edit_reaches_the_other_files() {
    if crate::pool::filtered() {
        return;
    }
    let keys = "pub const KEY: isize = 4\n\npub const fn up(x: isize) -> isize {\n    x + 1\n}\n";
    let kinds = "use pkg::keys::KEY\nuse pkg::keys::up\n\npub enum E {\n    A = KEY\n    B = up(9)\n}\n\n\
                 pub fn make(first: bool) -> E {\n    if first {\n        E::A\n    } else {\n        E::B\n    }\n}\n";
    let main = "mod keys\nmod kinds\n\nuse pkg::kinds::E\nuse pkg::kinds::make\n\nfn name(e: &E) -> i32 {\n    \
                match e {\n        E::A => 1\n        E::B => 2\n    }\n}\n\nfn main() {\n    \
                for first in [true, false] {\n        let e = make(first)\n        \
                println(\"{} {}\", name(&e), e as i32)\n    }\n}\n";
    let edits = [
        (keys.to_string(), "1 4\n2 10\n"),
        (keys.replace("= 4", "= -300"), "1 -300\n2 10\n"),
        (keys.replace("x + 1", "x + 70000"), "1 4\n2 70009\n"),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let kept = tempfile::tempdir().expect("tempdir");
    let mut resident = Some(Resident::new());
    for (keys, want) in &edits {
        let files = [("main", main), ("keys", keys), ("kinds", kinds)];
        assert_eq!(printed(&build_with(dir.path(), &files, true).0), *want);
        let (outcome, _) = build_kept(kept.path(), &files, &mut resident);
        assert_eq!(printed(&outcome), *want);
    }
    let twice = keys.replace("= 4", "= 10");
    let files = [("main", main), ("keys", &*twice), ("kinds", kinds)];
    let (outcome, _) = build_kept(kept.path(), &files, &mut resident);
    assert!(outcome.diagnostics.contains("E0738"), "{outcome:?}");
}

/// `files` only checked: what was reported, the facts of the bodies when a `cache` shares
/// them, and the counts.
fn check_with(
    dir: &Path,
    files: &[(&str, &str)],
    cache: Option<&Arc<DigestCache>>,
) -> (String, Vec<(String, Vec<String>)>, IncrementalStats) {
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("create src");
    for (module, text) in files {
        fs::write(src.join(format!("{module}.shiba")), text).expect("write a file");
    }
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let mut package = PackageSource::load("app", dir).expect("load the package");
    package.add_dependency("std", &std_path).expect("load std");
    let mut session = Session::new(Options {
        root: dir.to_path_buf(),
        out_dir: dir.join("out"),
        emit: Emit::Check,
        incremental: true,
        std_path: Some(std_path),
        ..Options::default()
    });
    if let Some(cache) = cache {
        session.want_digests(Some(cache.clone()));
    }
    let _ = session.compile_package(&package);
    let shown = session.render_diagnostics();
    let facts = (session.take_digests().into_iter())
        .map(|one| (format!("{}@{}..{}", one.name, one.lo, one.hi), one.facts))
        .collect();
    let shown = shown.replace(&dir.display().to_string(), "<dir>");
    (shown, facts, session.incremental_stats())
}

/// A length large enough to look for types that are too big does not stop the
/// reuse of clean bodies, and an edit that makes such a type is still found.
#[test]
fn a_large_length_keeps_clean_bodies_and_finds_a_big_type() {
    if crate::pool::filtered() {
        return;
    }
    let text = |ty: &str| {
        format!(
            "use std::mem::size_of\n\nfn size<T>() -> usize {{\n    size_of::<[T; 288230376151711744]>()\n}}\n\n\
             fn other(x: i64) -> i64 {{\n    x + 1\n}}\n\n\
             fn main() {{\n    println(\"{{}} {{}}\", size::<{ty}>(), other(1))\n}}\n"
        )
    };
    let (small, large) = (text("u8"), text("u64"));
    let dir = tempfile::tempdir().expect("tempdir");
    let (shown, _, first) = check_with(dir.path(), &[("main", &small)], None);
    assert_eq!(shown, "");
    assert_eq!(first.skipped, 0, "{first:?}");
    let (shown, _, again) = check_with(dir.path(), &[("main", &small)], None);
    assert_eq!(shown, "");
    // `size` makes a type larger than its parameter, so it is always checked.
    assert!(again.skipped >= 2, "{again:?}");

    let fresh = tempfile::tempdir().expect("tempdir");
    let (want, _, _) = check_with(fresh.path(), &[("main", &large)], None);
    assert!(want.contains("E1021"), "{want}");
    for _ in 0..2 {
        let (shown, _, _) = check_with(dir.path(), &[("main", &large)], None);
        assert_eq!(shown, want);
    }
    let (shown, _, _) = check_with(dir.path(), &[("main", &small)], None);
    assert_eq!(shown, "");
}

/// Only an edit outside the bodies of an inline module is one of the interface.
#[test]
fn an_edit_in_an_inline_modules_body_checks_only_it() {
    if crate::pool::filtered() {
        return;
    }
    let text = "mod m {\n    pub fn f() -> i64 {\n        1\n    }\n\n    pub fn g() -> i64 {\n        2\n    }\n}\n\n\
                fn far() -> i64 {\n    m::g()\n}\n\nfn main() {\n    println(\"{} {}\", m::f(), far())\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    check_with(dir.path(), &[("main", text)], None);
    let body = text.replace("        1\n", "        1 + 40\n");
    let (shown, _, stats) = check_with(dir.path(), &[("main", &body)], None);
    assert_eq!(shown, "");
    assert_eq!(stats.dropped, None, "{stats:?}");
    assert!(stats.invalidated <= 1, "{stats:?}");
    for edit in [
        body.replace(
            "pub fn g() -> i64 {\n        2",
            "pub fn g() -> i32 {\n        2",
        ),
        body.replace("pub fn g()", "pub fn h()"),
        body.replace("pub fn f()", "fn f()"),
    ] {
        let fresh = tempfile::tempdir().expect("tempdir");
        let (want, _, _) = check_with(fresh.path(), &[("main", &edit)], None);
        assert_ne!(want, "", "{edit}");
        let (shown, _, _) = check_with(dir.path(), &[("main", &edit)], None);
        assert_eq!(shown, want, "{edit}");
        check_with(dir.path(), &[("main", &body)], None);
    }
}

/// The checks of one `fix` share the facts of bodies: a clean one is not checked
/// again, and has the facts that a check of it gives, at its new place.
#[test]
fn shared_facts_are_those_of_a_check() {
    if crate::pool::filtered() {
        return;
    }
    let text = "fn half(x: i64) -> i64 {\n    x / 2\n}\n\nfn twice(x: i64) -> i64 {\n    let f = fn(y: i64) -> i64 { y + x }\n    f(half(x))\n}\n\n\
                fn main() {\n    println(\"{}\", twice(4))\n}\n";
    let edits = [
        text.to_string(),
        text.to_string(),
        text.replace("x / 2", "x * 2 + 1"),
        text.replace("fn half(x: i64)", "fn first() {}\n\nfn half(x: i64)"),
        text.replace(
            "half(x: i64) -> i64 {\n    x / 2",
            "half(x: i64) -> i64 {\n    (x as i32 / 2) as i64",
        ),
        text.to_string(),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = Arc::default();
    for (at, edit) in edits.iter().enumerate() {
        let fresh = tempfile::tempdir().expect("tempdir");
        let files = [("main", edit.as_str())];
        let (want, facts, _) = check_with(fresh.path(), &files, Some(&Arc::default()));
        let (shown, found, stats) = check_with(dir.path(), &files, Some(&cache));
        assert_eq!((&shown, &found), (&want, &facts), "{edit}");
        assert!(found.len() >= 3, "{found:?}");
        assert!(at != 1 || stats.skipped >= 3, "{stats:?}");
    }
}

/// What a check without sizes, or without the bodies of dependencies, found
/// is no answer for a whole one, however old the files are.
#[test]
fn a_whole_check_takes_no_result_of_a_partial_one() {
    if crate::pool::filtered() {
        return;
    }
    let big =
        "fn main() {\n    println(\"{}\", std::mem::size_of::<[u64; 2305843009213693952]>())\n}\n";
    let calls = "fn main() {\n    println(\"{}\", dep::f())\n}\n";
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    for (main, dep, code) in [
        (big, "pub fn f() -> i32 {\n    1\n}\n", "E1021"),
        (calls, "pub fn f() -> i32 {\n    \"x\"\n}\n", "E0710"),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let other = tempfile::tempdir().expect("tempdir");
        for (root, name, text) in [(&dir, "main", main), (&other, "lib", dep)] {
            fs::create_dir_all(root.path().join("src")).expect("create src");
            let file = root.path().join(format!("src/{name}.shiba"));
            fs::write(file, text).expect("write a file");
            age_tree(root.path(), 60);
        }
        let check = |part: bool| {
            let mut package = PackageSource::load("app", dir.path()).expect("load the package");
            package.add_dependency("std", &std_path).expect("load std");
            package
                .add_dependency("dep", other.path())
                .expect("load dep");
            let mut session = Session::new(Options {
                root: dir.path().to_path_buf(),
                out_dir: dir.path().join("out"),
                emit: Emit::Check,
                incremental: true,
                std_path: Some(std_path.clone()),
                ..Options::default()
            });
            if part {
                session.skip_sizes();
                session.trust_deps();
            }
            let _ = session.compile_package(&package);
            session.render_diagnostics()
        };
        let shown = check(true);
        assert!(!shown.contains("error"), "{shown}");
        let shown = check(false);
        assert!(shown.contains(code), "{code}: {shown}");
    }
}

/// Builds each pair of texts in turn, as modules `types` and `uses` of one package. The program
/// also has a module `still` with a generic `last` and many functions no edit touches: with much
/// to collect again the whole program is, which hides what a part would miss. Returns what each
/// build printed and whether its mono was partial.
fn builds_of(steps: &[(&str, &str)]) -> Vec<(String, bool)> {
    use std::fmt::Write as _;
    let mut still = String::new();
    let mut sum = "pub fn all() -> i64 {\n    let mut sum = 0\n".to_string();
    for at in 0..300 {
        let _ = write!(still, "fn still{at}() -> i64 {{\n    {at}\n}}\n\n");
        let _ = writeln!(sum, "    sum += still{at}()");
    }
    let last =
        "\npub fn last<I: Iterator>(items: I) -> Option<I::Item> {\n    let mut last = None\n    \
                for item in items {\n        last = Some(item)\n    }\n    last\n}\n";
    let still = still.replace("fn still", "pub fn still") + &sum + "    sum\n}\n" + last;
    let main = "mod still\nmod types\nmod uses\n\nfn main() {\n    uses::go()\n    \
                println(\"{}\", still::all())\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(src.join("main.shiba"), main).expect("write main");
    fs::write(src.join("still.shiba"), still).expect("write still");
    (steps.iter())
        .map(|(types, uses)| {
            fs::write(src.join("types.shiba"), types).expect("write types");
            fs::write(src.join("uses.shiba"), uses).expect("write uses");
            let (outcome, stats) =
                build_verified(dir.path(), true, &std, false, Profile::Debug, None, false);
            let (stdout, _, code) = outcome.run.expect(&outcome.diagnostics);
            assert_eq!(code, Some(0), "{}", outcome.diagnostics);
            let printed = stdout.trim_end().trim_end_matches("44850");
            (printed.trim_end().replace('\n', " "), stats.mono_partial)
        })
        .collect()
}

/// Two items that swap what they have leave a sum of their keys as it was.
#[test]
fn a_swap_of_two_values_is_an_edit() {
    if crate::pool::filtered() {
        return;
    }
    let types = |left: i64, right: i64| {
        format!(
            "pub struct Left {{\n    pub n: i64\n}}\n\npub struct Right {{\n    pub n: i64\n}}\n\n\
             impl Left {{\n    pub const WORTH: i64 = {left}\n}}\n\n\
             impl Right {{\n    pub const WORTH: i64 = {right}\n}}\n"
        )
    };
    let uses =
        "use types::*\n\npub fn go() {\n    println(\"{} {}\", Left::WORTH, Right::WORTH)\n}\n";
    let built = builds_of(&[(&types(3, 4), uses), (&types(4, 3), uses)]);
    assert_eq!(built[0].0, "3 4");
    assert_eq!(built[1].0, "4 3");
}

/// A swap of what two `use`s give their names, in the one body that has both.
#[test]
fn a_swap_of_two_renames_is_an_edit() {
    if crate::pool::filtered() {
        return;
    }
    let types = |port: &str, starboard: &str| {
        format!(
            "pub use still::still{port} as port\npub use still::still{starboard} as starboard\n"
        )
    };
    let uses = "use types::*\n\npub fn go() {\n    println(\"{} {}\", port(), starboard())\n}\n";
    let built = builds_of(&[(&types("1", "2"), uses), (&types("2", "1"), uses)]);
    assert_eq!(built[0].0, "1 2");
    assert_eq!(built[1].0, "2 1");
}

/// `json!`, `write!`, `+%`, a `for` and `with = "m"` call what the text does not name, and the `W` of
/// `{:0W$}` stands behind a digit.
#[test]
fn an_edit_reaches_what_the_code_names_and_the_text_does_not() {
    if crate::pool::filtered() {
        return;
    }
    let tide = |next: &str| {
        format!(
            "pub struct Tide {{\n    pub left: i64\n}}\n\nimpl Iterator for Tide {{\n    type Item = i64\n    \
             fn next(&mut self) -> Option<i64> {{\n        None\n    }}\n}}\n\nimpl Tide {{\n    \
             pub fn {next}(&mut self) -> Option<i64> {{\n        self.left -= 1\n        \
             if self.left < 0 {{ None }} else {{ Some(2) }}\n    }}\n}}\n"
        )
    };
    let core = |to_json: &str| {
        format!(
            "use std::json::*\n\n#[derive(Serialize)]\npub struct Core {{\n    pub n: i64\n}}\n\n\
             impl Core {{\n    pub fn {to_json}(&self) -> Value {{\n        Value::from(9)\n    }}\n}}\n"
        )
    };
    let coder = |one: &str| {
        format!(
            "use std::json::*\n\npub fn one(n: &i64) -> Value {{\n    Value::from(*n)\n}}\n\n\
             pub fn two(n: &i64) -> Value {{\n    Value::from(*n + 1)\n}}\n\n\
             pub use types::{one} as to_json\n"
        )
    };
    let format = |name: &str| {
        format!("pub fn {name}(_: &str, _: i64) -> String {{\n    \"ours\".to_string()\n}}\n")
    };
    let body =
        |body: &str| format!("use std::json::*\nuse types::*\n\npub fn go() {{\n{body}\n}}\n");
    let coded = "use std::json::*\n\n#[derive(Serialize)]\npub struct Coded {\n    \
                 #[json(with = \"types\")]\n    pub n: i64\n}\n\npub fn go() {\n    \
                 println(\"{}\", Coded { n: 1 }.to_json().to_string())\n}\n";
    let sum = |worth: i64| {
        format!(
            "pub struct Sum {{\n    pub n: i64\n}}\n\nimpl Sum {{\n    \
             pub const fn wrapping_add(self, _: Sum) -> Sum {{\n        Sum {{ n: {worth} }}\n    }}\n}}\n"
        )
    };
    let summed =
        "use types::*\n\nconst fn both() -> i64 {\n    (Sum { n: 1 } +% Sum { n: 2 }).n\n}\n\n\
                  const BOTH: i64 = both()\n\npub fn go() {\n    println(\"{}\", BOTH)\n}\n";
    for (before, after, uses, printed) in [
        (sum(3), sum(4), summed.to_string(), ["3", "4"]),
        (
            tide("nearly"),
            tide("next"),
            body("    for at in (Tide { left: 1 }) {\n        println(\"{at}\")\n    }"),
            ["", "2"],
        ),
        (
            core("nearly"),
            core("to_json"),
            body("    println(\"{}\", json!([Core { n: 1 }]).to_string())"),
            ["[{\"n\":1}]", "[9]"],
        ),
        (
            "pub const WIDE: usize = 2\n".to_string(),
            "pub const WIDE: usize = 4\n".to_string(),
            body("    println(\"{:0WIDE$}\", 7)"),
            ["07", "0007"],
        ),
        (
            format("nearly"),
            format("format"),
            body("    let mut text = String::new()\n    write!(text, \"v{}\", 1).unwrap()\n    println(text)"),
            ["v1", "ours"],
        ),
        (
            coder("one"),
            coder("two"),
            coded.to_string(),
            ["{\"n\":1}", "{\"n\":2}"],
        ),
    ] {
        let built = builds_of(&[(&before, &uses), (&after, &uses)]);
        assert_eq!([built[0].0.as_str(), &built[1].0], printed, "{uses}");
    }
}

/// The field of `struct Shell(Thing)` has no name in the file: its place is its type's.
#[test]
fn an_edit_to_a_type_reaches_a_newtype_of_it() {
    if crate::pool::filtered() {
        return;
    }
    let types = |first: &str| format!("pub struct Thing {{\n    pub first: {first}\n}}\n");
    let uses = "use types::Thing\n\npub struct Shell(Thing)\n\npub fn go() {\n    \
                println(\"{}\", std::mem::size_of::<Shell>())\n}\n";
    let built = builds_of(&[(&types("i64"), uses), (&types("[i64; 9]"), uses)]);
    assert_eq!(built[0].0, "8");
    assert_eq!(built[1].0, "72");
}

/// The glue of `Vec<Hub>` names what the types in `Hub` need dropped. No body of the program
/// says so, and the glue was kept as it was: the link failed until a clean build.
#[test]
fn an_edit_to_a_type_reaches_the_glue_of_what_holds_it() {
    if crate::pool::filtered() {
        return;
    }
    let types = |leaf: &str, field: &str| {
        format!(
            "pub struct Leaf {{\n    pub it: {leaf}\n}}\n\npub struct Row {{\n    pub it: {field}\n}}\n\n\
             pub struct Hub {{\n    pub row: Row\n    pub n: i64\n}}\n"
        )
    };
    let uses = "use types::Hub\n\npub fn go() {\n    let hubs: Vec<Hub> = Vec::new()\n    \
                println(\"{} {}\", hubs.len(), std::mem::needs_drop::<Hub>())\n}\n";
    let built = builds_of(&[
        (&types("i64", "Vec<Leaf>"), uses),
        (&types("i64", "Option<Box<Leaf>>"), uses),
        (&types("String", "Option<Box<Leaf>>"), uses),
        (&types("i64", "Leaf"), uses),
        (&types("String", "Leaf"), uses),
    ]);
    let printed: Vec<&str> = built.iter().map(|(printed, _)| printed.as_str()).collect();
    assert_eq!(printed, ["0 true", "0 true", "0 true", "0 false", "0 true"]);
    assert!(built[1..].iter().all(|(_, partial)| *partial), "{built:?}");
}

/// A `Drop` added to a type runs in the next build, also behind a `dyn` and in a closure, and
/// a field that moved is read where it now is. Each was code the last build made.
#[test]
fn an_edit_to_a_type_reaches_what_drops_and_reads_it() {
    if crate::pool::filtered() {
        return;
    }
    // Another trait's impl stands in for `Drop`, so the number of items stays.
    let types = |drops: &str, fields: &str| {
        format!(
            "pub trait Quiet {{\n    fn drop(&mut self)\n}}\n\n#[derive(Clone, Debug, PartialEq)]\n\
             pub struct Leaf {{\n{fields}}}\n\nimpl {drops} for Leaf {{\n    fn drop(&mut self) {{\n        \
             println(\"drop\")\n    }}\n}}\n\npub struct Hub {{\n    pub leaves: Vec<Leaf>\n}}\n\n\
             pub fn leaf() -> Leaf {{\n    Leaf {{ name: \"a\".to_string(), small: 1, big: 2 }}\n}}\n"
        )
    };
    let small_first = "    pub name: String\n    pub small: u8\n    pub big: i64\n";
    let big_first = "    pub big: i64\n    pub small: u8\n    pub name: String\n";
    let shown = "\n    let shown: Box<dyn Debug> = Box::new(leaf())\n    println(\"{shown:?}\")";
    let uses = |shown: &str| {
        format!(
            "use std::fmt::Debug\nuse types::*\n\npub fn go() {{\n    \
             let hub = Hub {{ leaves: vec![leaf()] }}\n    let held = fn() -> i64 {{ hub.leaves[0].big }}\n    \
             println(\"{{}}\", held()){shown}\n}}\n"
        )
    };
    // The `String` gives `Leaf` glue before it has a `Drop`.
    for (uses, expected) in [
        (uses(""), ["2", "2 drop", "2 drop"]),
        (
            uses(shown),
            [
                "2 Leaf { name: \"a\", small: 1, big: 2 }",
                "2 Leaf { name: \"a\", small: 1, big: 2 } drop drop",
                "2 Leaf { big: 2, small: 1, name: \"a\" } drop drop",
            ],
        ),
    ] {
        let built = builds_of(&[
            (&types("Quiet", small_first), &uses),
            (&types("Drop", small_first), &uses),
            (&types("Drop", big_first), &uses),
        ]);
        let printed: Vec<&str> = built.iter().map(|(printed, _)| printed.as_str()).collect();
        assert_eq!(printed, expected);
        assert!(built[1..].iter().all(|(_, partial)| *partial), "{built:?}");
    }
}

/// `size::<Leaf>` has no meaning once `Leaf` is no `Family`. Nothing calls it then, but it was
/// collected again as `Leaf` changed: an internal error at `<Leaf as Family>::Out`.
#[test]
fn an_instance_an_edit_dropped_is_not_collected_again() {
    if crate::pool::filtered() {
        return;
    }
    let types = |family: &str| {
        format!(
            "pub trait Family {{\n    type Out\n}}\n\npub trait Other {{\n    type Out\n}}\n\n\
             pub struct Leaf {{\n    pub it: i64\n}}\n\nimpl {family} for Leaf {{\n    type Out = u8\n}}\n\n\
             pub fn size<T: Family>(_: &T) -> usize {{\n    std::mem::size_of::<T::Out>()\n}}\n"
        )
    };
    let with = "use types::*\n\npub fn go() {\n    println(\"{}\", size(&Leaf { it: 5 }))\n}\n";
    let without = "use types::*\n\npub fn go() {\n    println(\"{}\", Leaf { it: 5 }.it)\n}\n";
    let built = builds_of(&[
        (&types("Family"), with),
        (&types("Other"), without),
        (&types("Family"), with),
    ]);
    let printed: Vec<&str> = built.iter().map(|(printed, _)| printed.as_str()).collect();
    assert_eq!(printed, ["1", "5", "1"]);
    assert!(built[1].1, "{built:?}");
}

/// `last` and `none` know the type an iterator gives only from what a closure or a function
/// returns. Their old objects were linked to the new ones, and read a field where it was before,
/// or the link failed.
#[test]
fn an_edit_to_a_type_reaches_what_a_closure_gives() {
    if crate::pool::filtered() {
        return;
    }
    let types = |first: &str, value: &str| {
        format!(
            "pub struct Thing {{\n    pub first: {first}\n    pub second: i64\n}}\n\n\
             pub fn make(second: i64) -> Thing {{\n    Thing {{ first: {value}, second: second }}\n}}\n"
        )
    };
    let uses = |make: &str| {
        format!(
            "use types::make\n\npub fn go() {{\n    println(\"{{}}\", last((1..4).map({make})).unwrap().second)\n    \
             let kept = (1..4).map({make}).filter(|it| it.second > 1).count()\n    println(\"{{}}\", kept)\n}}\n\n\
             fn last<I: Iterator>(items: I) -> Option<I::Item> {{\n    let mut last = None\n    \
             for item in items {{\n        last = Some(item)\n    }}\n    last\n}}\n"
        )
    };
    for make in ["|n| make(n)", "make"] {
        let uses = uses(make);
        let built = builds_of(&[
            (&types("i64", "1"), &uses),
            (&types("[i64; 9]", "[4; 9]"), &uses),
            (&types("[i32; 3]", "[4; 3]"), &uses),
        ]);
        let printed: Vec<&str> = built.iter().map(|(printed, _)| printed.as_str()).collect();
        assert_eq!(printed, ["3 2"; 3], "{make}");
        assert!(built[1..].iter().all(|(_, partial)| *partial), "{built:?}");
    }
    let none = |item: &str, other: &str| {
        format!(
            "pub fn go() {{\n    println(\"{{}}\", types::none((1..4).map(|x| {item})))\n    {other}\n}}\n"
        )
    };
    let types = "pub fn none<I: Iterator>(_items: I) -> usize {\n    \
                 let none: Vec<I::Item> = Vec::new()\n    none.len()\n}\n";
    let boxes = "let boxes: Vec<Box<i64>> = Vec::new()\n    println(\"{}\", boxes.len())";
    let built = builds_of(&[
        (types, &none("x + 1", boxes)),
        (types, &none("Box::new(x + 1)", "println(\"0\")")),
    ]);
    let printed: Vec<&str> = built.iter().map(|(printed, _)| printed.as_str()).collect();
    assert_eq!(printed, ["0 0", "0 0"]);
}

/// `last` gets the type from a function written in a body, whose own item has no key, and from
/// what an `impl Trait` hides: its type arguments name neither.
#[test]
fn an_edit_to_a_type_reaches_what_a_nested_fn_and_an_opaque_type_give() {
    if crate::pool::filtered() {
        return;
    }
    let types = |first: &str, value: &str| {
        format!(
            "use std::fmt::Debug\n\n#[derive(Debug)]\npub struct Thing {{\n    pub first: {first}\n    pub second: i64\n}}\n\n\
             pub fn make(second: i64) -> Thing {{\n    Thing {{ first: {value}, second: second }}\n}}\n\n\
             #[derive(Debug)]\nstruct Hidden {{\n    thing: Thing\n}}\n\n\
             pub fn veil(n: i64) -> impl Debug {{\n    Hidden {{ thing: make(n) }}\n}}\n"
        )
    };
    let nested = "use still::last\nuse types::{Thing, make}\n\npub fn go() {\n    fn step(n: i64) -> Thing {\n        make(n)\n    }\n    \
                  println(\"{}\", last((1..4).map(step)).unwrap().second)\n}\n\n";
    let hidden = |give: &str| {
        format!("use still::last\nuse types::veil\n\npub fn go() {{\n    println(\"{{:?}}\", last((1..4).map({give})).unwrap())\n}}\n\n")
    };
    let row = "[7, 7, 7, 7, 7, 7, 7, 7, 7]";
    for (uses, narrow, wide) in [
        (nested.to_string(), "3".to_string(), "3".to_string()),
        (
            hidden("|n| veil(n)"),
            "Hidden { thing: Thing { first: 7, second: 3 } }".to_string(),
            format!("Hidden {{ thing: Thing {{ first: {row}, second: 3 }} }}"),
        ),
        (
            hidden("veil"),
            "Hidden { thing: Thing { first: 7, second: 3 } }".to_string(),
            format!("Hidden {{ thing: Thing {{ first: {row}, second: 3 }} }}"),
        ),
    ] {
        let built = builds_of(&[
            (&types("i64", "7"), &uses),
            (&types("[i64; 9]", "[7; 9]"), &uses),
        ]);
        let printed: Vec<&str> = built.iter().map(|(printed, _)| printed.as_str()).collect();
        assert_eq!(printed, [narrow, wide], "{uses}");
    }
}

/// A dependency that gains a trait checks the bodies again that call a method of that name, and
/// one that no longer does too.
#[test]
fn a_trait_a_dependency_gains_rechecks_the_calls_of_its_methods() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let other = tempfile::tempdir().expect("tempdir");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let mut main = "struct S\n\nimpl std::ops::Deref for S {\n    type Target = dep::In\n    fn deref(&self) -> &dep::In {\n        &dep::In\n    }\n}\n\n\
                    fn calls() {\n    println(\"{}\", S.near())\n}\n\nfn main() {\n    calls()\n}\n"
        .to_string();
    for at in 0..20 {
        main.push_str(&format!(
            "\nfn still{at}() -> usize {{\n    \"a\".len() + {at}\n}}\n"
        ));
    }
    let of = |name: &str, for_: &str| {
        format!("pub trait {name} {{\n    fn near(&self) -> i64 {{\n        1\n    }}\n}}\n\nimpl {name} for {for_} {{}}\n\n")
    };
    for (root, name, text) in [(&dir, "main", main.as_str()), (&other, "lib", "")] {
        fs::create_dir_all(root.path().join("src")).expect("create src");
        fs::write(root.path().join(format!("src/{name}.shiba")), text).expect("write a file");
    }
    let still = "pub struct In\n\npub fn other() -> i64 {\n    1\n}\n";
    for (step, (dep, code)) in [
        (still.to_string(), "E0715"),
        (of("A", "In") + still, ""),
        (of("A", "In") + &of("B", "In") + still, "E0714"),
        (of("A", "In") + still, ""),
        (still.to_string(), "E0715"),
    ]
    .into_iter()
    .enumerate()
    {
        fs::write(other.path().join("src/lib.shiba"), dep).expect("write dep");
        let mut package = PackageSource::load("app", dir.path()).expect("load the package");
        package.add_dependency("std", &std_path).expect("load std");
        package
            .add_dependency("dep", other.path())
            .expect("load dep");
        let mut session = Session::new(Options {
            root: dir.path().to_path_buf(),
            out_dir: dir.path().join("out"),
            emit: Emit::Check,
            incremental: true,
            std_path: Some(std_path.clone()),
            ..Options::default()
        });
        let _ = session.compile_package(&package);
        let shown = session.render_diagnostics();
        let stats = session.incremental_stats();
        if code.is_empty() {
            assert!(!shown.contains("error"), "step {step}: {shown}");
        } else {
            assert!(shown.contains(code), "step {step}: {shown}");
        }
        assert!(step == 0 || stats.skipped >= 20, "step {step}: {stats:?}");
    }
}

/// A dependency as (mount, text, the packages it lists as (name, mount)).
type Dep<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

/// What a check of `app` at `root` says, or what a build of it prints. Each dependency's files stay
/// at `root/<directory>`, whatever its mount is.
fn with_deps(
    root: &Path,
    app: (&str, &[(&str, &str)]),
    deps: &[(&str, Dep)],
    emit: Emit,
    kept: Option<&mut Option<Resident>>,
) -> String {
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let write = |dir: &Path, file: &str, text: &str| {
        let path = dir.join("src").join(file);
        // A file no step changes keeps its stamp.
        if fs::read_to_string(&path).is_ok_and(|old| old == text) {
            return;
        }
        fs::create_dir_all(dir.join("src")).expect("create src");
        fs::write(path, text).expect("write a file");
    };
    let dir = root.join("app");
    write(&dir, "main.shiba", app.0);
    let mut package = PackageSource::load("app", &dir).expect("load the package");
    package.add_dependency("std", &std_path).expect("load std");
    let list = |uses: &[(&str, &str)]| {
        (uses.iter())
            .map(|(name, mount)| ((*name).to_string(), (*mount).to_string()))
            .collect()
    };
    for (at, (mount, text, uses)) in deps {
        write(&root.join(at), "lib.shiba", text);
        package
            .add_dependency(mount, &root.join(at))
            .expect("load a dependency");
        package.uses.push(((*mount).to_string(), list(uses)));
    }
    package.uses.push(("app".to_string(), list(app.1)));
    let options = Options {
        root: dir.clone(),
        out_dir: dir.join("out"),
        emit,
        incremental: true,
        replay: true,
        std_path: Some(std_path),
        allow_unsandboxed_build: true,
        ..Options::default()
    };
    let (mut session, kept) = match kept {
        Some(kept) => (Session::with_resident(options, kept.take()), Some(kept)),
        None => (Session::new(options), None),
    };
    let result = session.compile_package(&package);
    let mut shown = session.render_diagnostics();
    if let Some(exe) = result.ok().and_then(|artifacts| artifacts.output) {
        let output = Command::new(exe).output().expect("run the program");
        shown.push_str(&String::from_utf8_lossy(&output.stdout));
    }
    if let Some(kept) = kept {
        *kept = session.take_resident();
    }
    shown
}

/// What `app`, its dependencies and the result are: what the build prints, or its error.
type Step<'a> = (
    (&'a str, &'a [(&'a str, &'a str)]),
    Vec<(&'a str, Dep<'a>)>,
    &'a str,
);

/// Each step is an edit of the one before, in one place, with a resident and without.
fn takes_no_stale_result(steps: &[Step]) {
    for emit in [Emit::Check, Emit::Exe] {
        for daemon in [false, true] {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut kept = Some(Resident::new());
            for (step, (app, deps, want)) in steps.iter().enumerate() {
                let kept = daemon.then_some(&mut kept);
                let shown = with_deps(dir.path(), *app, deps, emit, kept);
                let at = format!("step {step}, {emit:?}, daemon {daemon}");
                if want.starts_with('E') {
                    assert!(shown.contains(want), "{at}: {shown}");
                } else if emit == Emit::Exe {
                    assert_eq!(shown, *want, "{at}");
                } else {
                    assert!(!shown.contains("error"), "{at}: {shown}");
                }
            }
        }
    }
}

/// A trait `T` whose `f` gives `n`, for `of`.
fn trait_t(n: i64, of: &str) -> String {
    format!("pub trait T {{\n    fn f(&self) -> i64 {{\n        {n}\n    }}\n}}\n\nimpl T for {of} {{}}\n\n")
}

/// A dependency that exports another trait of the same name, from another module, gives the
/// calls another method, or none.
#[test]
fn an_export_of_another_trait_of_the_same_name_rechecks_the_method_call() {
    if crate::pool::filtered() {
        return;
    }
    let main = "fn main() {\n    println(\"{}\", 1i32.f())\n}\n";
    let app = (main, &[("mid", "mid")][..]);
    for (of, second) in [("i32", "2\n"), ("u8", "E0715")] {
        let dep = format!(
            "pub mod a {{\n{}}}\n\npub mod b {{\n{}}}\n",
            trait_t(1, "i32"),
            trait_t(2, of)
        );
        for tail in ["::T", "::*"] {
            let (a, b) = (
                format!("pub use dep::a{tail}\n"),
                format!("pub use dep::b{tail}\n"),
            );
            let step = |mid, want| {
                let mid: Dep = ("mid", mid, &[("dep", "dep")]);
                (
                    app,
                    vec![("dep", ("dep", dep.as_str(), &[][..])), ("mid", mid)],
                    want,
                )
            };
            takes_no_stale_result(&[step(&a, "1\n"), step(&b, second), step(&a, "1\n")]);
            takes_no_stale_result(&[step(&b, second), step(&a, "1\n"), step(&b, second)]);
        }
    }
}

/// The name of a dependency goes to another package, by an edit of a manifest alone.
#[test]
fn a_dependency_name_given_to_another_package_rechecks_what_uses_it() {
    if crate::pool::filtered() {
        return;
    }
    let go = |n: &str, ty: &str| format!("pub fn go() -> {ty} {{\n    {n}\n}}\n");
    let one = trait_t(1, "i32") + &go("1", "i64");
    let same = trait_t(2, "i32") + &go("2", "i64");
    let other = trait_t(2, "u8") + &go("\"2\"", "&'static str");
    for (two, method, path) in [(&same, "2\n", "2\n"), (&other, "E0715", "E0710")] {
        // The root's own `x`, a method and a path through it.
        for (text, want) in [
            (
                "fn main() {\n    let n: i64 = 1i32.f()\n    println(\"{n}\")\n}\n",
                method,
            ),
            (
                "use x::T\n\nfn main() {\n    let n: i64 = 1i32.f()\n    println(\"{n}\")\n}\n",
                method,
            ),
            (
                "fn main() {\n    let n: i64 = x::go()\n    println(\"{n}\")\n}\n",
                path,
            ),
        ] {
            let app = (text, &[("x", "x"), ("mid", "mid")][..]);
            let first = vec![
                ("p1", ("x", one.as_str(), &[][..])),
                ("p2", ("p2", two.as_str(), &[][..])),
                ("mid", ("mid", "", &[("p1", "x"), ("p2", "p2")][..])),
            ];
            let second = vec![
                ("p1", ("p1", one.as_str(), &[][..])),
                ("p2", ("x", two.as_str(), &[][..])),
                ("mid", ("mid", "", &[("p1", "p1"), ("p2", "x")][..])),
            ];
            takes_no_stale_result(&[
                (app, first.clone(), "1\n"),
                (app, second, want),
                (app, first, "1\n"),
            ]);
        }
        // The `q` of a dependency, which it exports.
        for (mid, text, want) in [
            (
                "pub use q\n",
                "fn main() {\n    let n: i64 = 1i32.f()\n    println(\"{n}\")\n}\n",
                method,
            ),
            (
                "pub fn go() -> i64 {\n    q::go()\n}\n",
                "fn main() {\n    println(\"{}\", mid::go())\n}\n",
                path,
            ),
        ] {
            let app = (text, &[("mid", "mid")][..]);
            let step = |uses, want| {
                let deps = vec![
                    ("p1", ("p1", one.as_str(), &[][..])),
                    ("p2", ("p2", two.as_str(), &[][..])),
                    ("mid", ("mid", mid, uses)),
                ];
                (app, deps, want)
            };
            let (a, b): (&[_], &[_]) = (&[("q", "p1"), ("r", "p2")], &[("q", "p2"), ("r", "p1")]);
            takes_no_stale_result(&[step(a, "1\n"), step(b, want), step(a, "1\n")]);
        }
    }
}

/// The same edit where no file has a new stamp.
#[test]
fn an_edit_of_a_manifest_alone_is_not_taken_for_no_edit() {
    if crate::pool::filtered() {
        return;
    }
    let (one, two) = (trait_t(1, "i32"), trait_t(2, "i32"));
    let app = (
        "fn main() {\n    println(\"{}\", 1i32.f())\n}\n",
        &[("mid", "mid")][..],
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let build = |uses: &[(&str, &str)], emit| {
        let deps = [
            ("p1", ("p1", one.as_str(), &[][..])),
            ("p2", ("p2", two.as_str(), &[][..])),
            ("mid", ("mid", "pub use q\n", uses)),
        ];
        with_deps(dir.path(), app, &deps, emit, None)
    };
    let (a, b) = ([("q", "p1"), ("r", "p2")], [("q", "p2"), ("r", "p1")]);
    build(&a, Emit::Check);
    age_tree(dir.path(), 60);
    for (uses, want) in [(&a, "1\n"), (&b, "2\n"), (&a, "1\n"), (&a, "1\n")] {
        assert_eq!(build(uses, Emit::Exe), want);
    }
}
