//! The no-change fast path must not skip inputs its stamp cannot see.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

fn run(dir: &Path) -> String {
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(["run", "--no-daemon"])
        .output()
        .expect("run shibac");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Set every file under `dir` to 10 s old, and wait until its change time, which
/// that moves to now, is old enough for `Stamp::settled`.
fn age_tree(dir: &Path) {
    age_files(dir);
    age_change_times();
}

/// A change time ages only by itself: past the racy window of what was written.
fn age_change_times() {
    std::thread::sleep(Duration::from_millis(2100));
}

fn age_files(dir: &Path) {
    let when = SystemTime::now() - Duration::from_secs(10);
    for entry in fs::read_dir(dir).expect("read dir").flatten() {
        let path = entry.path();
        if path.is_dir() {
            age_files(&path);
        } else {
            fs::File::options()
                .write(true)
                .open(&path)
                .and_then(|file| file.set_modified(when))
                .expect("set the mtime");
        }
    }
}

/// An edit to a `[dependencies.c]` source rebuilds the program.
#[test]
fn a_c_source_edit_is_not_fast_pathed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::create_dir_all(dir.join("c")).expect("c");
    fs::write(dir.join("c/v.h"), "long cval(void);\n").expect("header");
    fs::write(dir.join("c/v.c"), "long cval(void) { return 1; }\n").expect("source");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies.c]\nv = { header = \"c/v.h\", sources = [\"c/v.c\"] }\n",
    )
    .expect("manifest");
    fs::write(
        dir.join("src/main.shiba"),
        "import c \"v.h\" as v\n\nfn main() {\n    println(\"{}\", unsafe { v::cval() })\n}\n",
    )
    .expect("main");
    // Past the two-second racy window, so a stamp could be recorded.
    age_tree(dir);
    assert_eq!(run(dir).trim(), "1");
    assert_eq!(run(dir).trim(), "1");
    fs::write(dir.join("c/v.c"), "long cval(void) { return 2; }\n").expect("edit");
    assert_eq!(run(dir).trim(), "2");
    #[cfg(unix)]
    {
        edit_unseen(&dir.join("c/v.c"), "return 2", "return 3");
        assert_eq!(run(dir).trim(), "3");
    }
}

/// A C source or header saved while a build runs, after the compiler read it, is
/// compiled by the next build: neither the object, the cache of objects nor the
/// replay record hides it.
#[cfg(unix)]
#[test]
fn a_c_file_saved_during_the_build_is_compiled_by_the_next() {
    saved_during_the_build("c/v.c", Some("long cval(void) { return N; }"));
    saved_during_the_build("c/n.h", Some("#define N 2"));
}

/// A header deleted while a build runs, after the compiler read it, fails the next.
#[cfg(unix)]
#[test]
fn a_header_deleted_during_the_build_fails_the_next() {
    saved_during_the_build("c/n.h", None);
}

/// Builds, runs and builds again a program whose C answers 1, where `saved` gets
/// `text` as soon as it was compiled, which makes it answer 2. Without a text it is
/// moved away, and the next build must fail.
#[cfg(unix)]
fn saved_during_the_build(saved: &str, text: Option<&str>) {
    use std::os::unix::fs::PermissionsExt;

    let text = text.unwrap_or_default().replace("return N", "return 2");
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::create_dir_all(dir.join("c")).expect("c");
    fs::write(dir.join("c/v.h"), "long cval(void);\n").expect("header");
    fs::write(
        dir.join("c/v.c"),
        "#include \"n.h\"\nlong cval(void) { return N; }\n",
    )
    .expect("source");
    fs::write(dir.join("c/n.h"), "#define N 1\n").expect("other header");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies.c]\nv = { header = \"c/v.h\", sources = [\"c/v.c\"] }\n",
    )
    .expect("manifest");
    fs::write(
        dir.join("src/main.shiba"),
        "import c \"v.h\" as v\n\nfn main() {\n    println(\"{}\", unsafe { v::cval() })\n}\n",
    )
    .expect("main");
    // Compiles, then saves the source once, as an editor might.
    let cc = dir.join("cc.sh");
    fs::write(
        &cc,
        "#!/bin/sh\ncc \"$@\" || exit\ncase \" $* \" in *v.c*)\n  if [ ! -e \"$SAVED\" ]; then\n    if [ \"$TEXT\" ]; then echo \"$TEXT\" > \"$SOURCE\"; else mv \"$SOURCE\" \"$SOURCE.gone\"; fi\n    : > \"$SAVED\"\n  fi\nesac\n",
    )
    .expect("wrapper");
    fs::set_permissions(&cc, fs::Permissions::from_mode(0o755)).expect("chmod");
    age_tree(dir);
    let run = || {
        let output = crate::shibac_cmd()
            .current_dir(dir)
            .args(["run", "--no-daemon"])
            .env("SHIBA_CC", &cc)
            .env("SHIBA_HOME", dir.join("home"))
            .env("SAVED", dir.join("saved"))
            .env("SOURCE", dir.join(saved))
            .env("TEXT", &text)
            .output()
            .expect("run shibac");
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        (
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
            stderr,
        )
    };
    let first = run();
    assert_eq!(first.0, "1", "{}", first.1);
    assert!(dir.join("saved").exists(), "the wrapper saved nothing");
    let second = run();
    if text.is_empty() {
        assert_eq!(second.0, "", "a program ran without its header");
        assert!(second.1.contains("n.h"), "{}", second.1);
        return;
    }
    assert_eq!(second.0, "2", "{}", second.1);
    let third = run();
    assert_eq!(third.0, "2", "{}", third.1);
}

/// An edit to a header that only another C file includes is compiled.
#[test]
fn an_edit_to_a_nested_c_header_rebuilds() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    for (file, text) in [
        (
            "shiba.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies.c]\nv = { header = \"c/v.h\", sources = [\"c/v.c\"] }\n",
        ),
        ("c/v.h", "#include \"size.h\"\nenum { SIZE = SIZE_OF_IT };\nlong cval(void);\n"),
        ("c/size.h", "#define SIZE_OF_IT 1\n"),
        ("c/n.h", "#define N 1\n"),
        ("c/v.c", "#include \"n.h\"\nlong cval(void) { return N; }\n"),
        (
            "src/main.shiba",
            "import c \"v.h\" as v\n\nfn main() {\n    println(\"{} {}\", unsafe { v::cval() }, v::SIZE)\n}\n",
        ),
    ] {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }
    assert_eq!(run(dir).trim(), "1 1");
    assert_eq!(run(dir).trim(), "1 1");
    fs::write(dir.join("c/n.h"), "#define N 2\n").expect("edit");
    assert_eq!(run(dir).trim(), "2 1");
    fs::write(dir.join("c/size.h"), "#define SIZE_OF_IT 2\n").expect("edit");
    assert_eq!(run(dir).trim(), "2 2");
    // `check` compiles no C, so a header only an older object read does not count.
    fs::write(dir.join("c/v.c"), "long cval(void) { return 3; }\n").expect("edit");
    fs::remove_file(dir.join("c/n.h")).expect("remove");
    let check = || {
        let output = crate::shibac_cmd()
            .current_dir(dir)
            .args(["check", "--no-daemon"])
            .env("SHIBA_TIMINGS", "1")
            .output()
            .expect("run shibac");
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    check();
    let again = check();
    assert!(
        again.contains("replay:") || again.contains("fast-path"),
        "{again}"
    );
}

/// A build script that names a file it writes itself runs once.
#[test]
fn a_build_script_that_names_what_it_writes_runs_once() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    for (file, text) in [
        ("shiba.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\n"),
        ("src/main.shiba", "fn main() {\n    println(\"hi\")\n}\n"),
        ("seed.txt", "a"),
        (
            "build.shiba",
            "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap()\n    let path = format(\"{out}/made.txt\")\n    let old = std::fs::read_to_string(path.as_str()).unwrap_or(String::new())\n    std::fs::write(path.as_str(), format(\"{old}x\")).unwrap()\n    println(\"shiba:rerun-if-changed={path}\")\n    println(\"shiba:rerun-if-changed=seed.txt\")\n}\n",
        ),
    ] {
        fs::write(dir.join(file), text).expect("write");
    }
    let runs = || {
        let output = crate::shibac_build_cmd()
            .current_dir(dir)
            .args(["build", "--no-daemon"])
            .output()
            .expect("run shibac");
        assert!(output.status.success(), "{output:?}");
        let made = dir.join("target/shiba/debug/.build/out/made.txt");
        fs::read_to_string(made).expect("made").len()
    };
    assert_eq!(runs(), 1);
    assert_eq!(runs(), 1, "nothing changed");
    assert_eq!(runs(), 1, "nothing changed again");
    fs::write(dir.join("seed.txt"), "b").expect("edit");
    assert_eq!(runs(), 2, "after an edit");
}

/// Replace `from` by `to`, of the same length, in `path` and put its mtime back.
fn edit_unseen(path: &Path, from: &str, to: &str) {
    assert_eq!(from.len(), to.len());
    let when = (fs::metadata(path).and_then(|meta| meta.modified())).expect("mtime");
    let text = fs::read_to_string(path).expect("read");
    assert!(text.contains(from));
    fs::write(path, text.replace(from, to)).expect("edit");
    (fs::File::options().write(true).open(path))
        .and_then(|file| file.set_modified(when))
        .expect("put the mtime back");
}

/// An edit that keeps the length and the mtime still moves the change time.
#[test]
fn an_edit_that_puts_the_mtime_back_rebuilds() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let main = dir.join("src/main.shiba");
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::write(&main, "fn main() {\n    println(\"AAAA\")\n}\n").expect("main");
    age_tree(dir);
    assert_eq!(run(dir).trim(), "AAAA");
    assert_eq!(run(dir).trim(), "AAAA");
    edit_unseen(&main, "AAAA", "BBBB");
    assert_eq!(run(dir).trim(), "BBBB");
}

/// A library `app` using the library `dep`; `body` is `app`'s `src/lib.shiba`.
fn lib_package(dir: &Path, body: &str) {
    for name in ["app", "dep", "dep2"] {
        fs::create_dir_all(dir.join(name).join("src")).expect("src");
        fs::write(
            dir.join(name).join("shiba.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
        )
        .expect("manifest");
    }
    use_dep(dir, "dep");
    fs::write(dir.join("app/src/lib.shiba"), body).expect("lib");
    fs::write(
        dir.join("dep/src/lib.shiba"),
        "pub fn one() -> i32 {\n    1\n}\n",
    )
    .expect("dep");
    fs::write(
        dir.join("dep2/src/lib.shiba"),
        "pub fn two() -> i32 {\n    2\n}\n",
    )
    .expect("dep2");
}

/// `app`'s manifest depends on `dep` (a directory beside it).
fn use_dep(dir: &Path, dep: &str) {
    fs::write(
        dir.join("app/shiba.toml"),
        format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\ndep = {{ path = \"../{dep}\" }}\n"
        ),
    )
    .expect("manifest");
}

/// `shibac build` in `app`: its exit code and the path it took (`fast-path`,
/// `replay` or `built`).
fn build_lib(dir: &Path) -> (i32, &'static str) {
    let output = crate::shibac_cmd()
        .current_dir(dir.join("app"))
        .args(["build", "--no-daemon"])
        .env("SHIBA_TIMINGS", "1")
        .output()
        .expect("run shibac");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let path = ["fast-path", "replay"]
        .into_iter()
        .find(|name| stderr.lines().any(|line| line.starts_with(name)))
        .unwrap_or("built");
    (output.status.code().expect("exit code"), path)
}

/// A no-change `build` of a library takes the fast path (or, with a
/// warning, the replay), and an edit to a dependency or the manifest misses it.
#[test]
fn a_no_change_lib_build_skips_the_front_end_until_an_input_changes() {
    // Off Unix no stamp is trusted, so the contents are compared.
    let quiet = if cfg!(unix) { "fast-path" } else { "replay" };
    for (body, expect) in [
        ("pub fn f() -> i32 {\n    dep::one() + 1\n}\n", quiet),
        // A truncating cast warns, which rules the fast path out but not the replay.
        (
            "pub fn f(n: i64) -> i32 {\n    n as i32 + dep::one()\n}\n",
            "replay",
        ),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        lib_package(dir, body);
        // Past the two-second racy window, so a stamp could be recorded.
        std::thread::sleep(Duration::from_millis(2100));
        assert_eq!(build_lib(dir), (0, "built"), "{expect}");
        assert_eq!(build_lib(dir), (0, expect), "{expect}: no change");
        assert_eq!(build_lib(dir), (0, expect), "{expect}: no change again");

        // One line in a dependency: `one` now returns text.
        fs::write(
            dir.join("dep/src/lib.shiba"),
            "pub fn one() -> String {\n    String::new()\n}\n",
        )
        .expect("edit dep");
        let (code, path) = build_lib(dir);
        assert!(
            code != 0 && path == "built",
            "{expect}: dep edit: {code} {path}"
        );
        fs::write(
            dir.join("dep/src/lib.shiba"),
            "pub fn one() -> i32 {\n    1\n}\n",
        )
        .expect("undo");
        std::thread::sleep(Duration::from_millis(2100));
        assert_eq!(build_lib(dir), (0, "built"), "{expect}: dep undone");
        assert_eq!(
            build_lib(dir),
            (0, expect),
            "{expect}: no change after undo"
        );

        // The manifest names another dependency, which has no `one`.
        use_dep(dir, "dep2");
        let (code, path) = build_lib(dir);
        assert!(
            code != 0 && path == "built",
            "{expect}: manifest edit: {code} {path}"
        );
    }
}

/// `shibac test [filter]` in `app`: its exit code and whether the build was
/// replayed.
fn test_lib(dir: &Path, filter: &str) -> (i32, bool) {
    let output = crate::shibac_cmd()
        .current_dir(dir.join("app"))
        .args(["test", "--no-daemon", filter])
        .env("SHIBA_TIMINGS", "1")
        .output()
        .expect("run shibac");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let replayed = stderr.lines().any(|line| line.starts_with("replay"));
    (output.status.code().expect("exit code"), replayed)
}

/// `opt = 2` for debug builds, as `packages/pdf` has: no unit is reused, so
/// the build takes the whole-module path.
fn optimize(dir: &Path) {
    let path = dir.join("app/shiba.toml");
    let mut text = fs::read_to_string(&path).expect("manifest");
    text.push_str("\n[profile.dev]\nopt = 2\n");
    fs::write(&path, text).expect("manifest");
}

/// A no-change `test <filter>` of a library replays the test build, and
/// an edit to a dependency, a test file or the manifest misses.
#[test]
fn a_no_change_lib_test_run_replays_until_an_input_changes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let body = "pub fn f() -> i32 {\n    dep::one() + 1\n}\n\n#[test]\nfn adds() {\n    assert_eq(f(), 2)\n}\n";
    lib_package(dir, body);
    optimize(dir);
    let tests = dir.join("app/src/more_tests.shiba");
    let write = |text: &str| fs::write(&tests, text).expect("test file");
    write("#[test]\nfn more() {\n    assert_eq(f(), 2)\n}\n");
    assert_eq!(test_lib(dir, "adds"), (0, false));
    assert_eq!(test_lib(dir, "adds"), (0, true), "no change");
    assert_eq!(test_lib(dir, "adds"), (0, true), "no change again");

    // One line in a test file, which the filter does not run.
    write("#[test]\nfn more() {\n    assert_eq(f(), 3)\n}\n");
    assert_eq!(test_lib(dir, "adds"), (0, false), "test file edit");
    assert_eq!(test_lib(dir, "adds"), (0, true), "after the test file edit");

    // One line in a dependency: `f` now yields 2 + 1.
    fs::write(
        dir.join("dep/src/lib.shiba"),
        "pub fn one() -> i32 {\n    2\n}\n",
    )
    .expect("dep");
    assert_eq!(test_lib(dir, "adds"), (1, false), "dependency edit");

    // The manifest names a dependency that has no `one`.
    fs::write(
        dir.join("dep/src/lib.shiba"),
        "pub fn one() -> i32 {\n    1\n}\n",
    )
    .expect("undo");
    assert_eq!(test_lib(dir, "adds"), (0, false), "dependency undone");
    assert_eq!(test_lib(dir, "adds"), (0, true), "no change after undo");
    use_dep(dir, "dep2");
    optimize(dir);
    let (code, replayed) = test_lib(dir, "adds");
    assert!(code != 0 && !replayed, "manifest edit: {code} {replayed}");
}

/// `shibac check` in `app`: its exit code, how many of its two passes (the
/// program, then its tests) were skipped and built, and what the replay read.
fn check_passes(dir: &Path) -> (i32, usize, usize) {
    let (code, replayed, built, _) = check_full(dir);
    (code, replayed, built)
}

/// What a `check` did with its replay records: how many passes replayed, how
/// many files were re-read to *verify* a record (stamps
/// make it zero), and how many were read only to render a diagnostic's line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Reads {
    verify: usize,
    /// The inputs the records held (`M` of `N of M files read`).
    files: usize,
    render: usize,
}

/// What a no-change replay promises about reads. Unix, whose stamps carry an
/// inode and a kernel-set change time: no file is read to verify. Windows
/// gives no stamp (`Stamp::of`: a copy keeps the file index and brings the
/// source's times), so each input is hashed once: `verify` is the number of
/// inputs, and nothing is rendered unless `renders`.
fn assert_replay_reads(reads: Reads, renders: bool, what: &str) {
    if cfg!(windows) {
        assert!(reads.files > 0, "{what}: no input counted: {reads:?}");
        assert_eq!(reads.verify, reads.files, "{what}: {reads:?}");
        if !renders {
            assert_eq!(reads.render, 0, "{what}: {reads:?}");
        }
    } else {
        assert_eq!(reads.verify, 0, "{what}: {reads:?}");
    }
}

/// [`check_passes`], with the replay's read counts, summed over both passes.
fn check_full(dir: &Path) -> (i32, usize, usize, Reads) {
    let output = crate::shibac_cmd()
        .current_dir(dir.join("app"))
        .args(["check", "--no-daemon"])
        .env("SHIBA_TIMINGS", "1")
        .output()
        .expect("run shibac");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let count = |names: &[&str]| {
        stderr
            .lines()
            .filter(|line| names.iter().any(|name| line.starts_with(name)))
            .count()
    };
    let built = (stderr.lines())
        .filter(|line| line.starts_with("incremental checked"))
        .count();
    let mut reads = Reads::default();
    for rest in stderr
        .lines()
        .filter_map(|line| line.strip_prefix("replay: "))
    {
        // `N of M files read`, then `, K read to render` when K is not zero.
        let (verified, tail) = rest.split_once(" of ").unwrap_or(("0", rest));
        reads.verify += verified.parse::<usize>().unwrap_or(0);
        reads.files += (tail.split_whitespace().next()).map_or(0, |n| n.parse().unwrap_or(0));
        if let Some((_, render)) = tail.split_once(", ") {
            reads.render += (render)
                .trim_end_matches(" read to render")
                .parse::<usize>()
                .unwrap_or(0);
        }
    }
    let code = output.status.code().expect("exit code");
    (code, count(&["fast-path", "replay"]), built, reads)
}

/// A no-change check trusts the stamps its record holds, so the
/// replay re-reads no file to verify it; a `touch` moves every stamp and it
/// falls back to hashing; a content edit whose mtime is put back is a miss.
#[test]
fn a_no_change_replay_reads_no_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    // A warning, so the record exists and the fast path does not answer
    // first: it wants a quiet tree.
    let body =
        "pub fn f() -> i32 {\n    let n: i64 = 300\n    return dep::one() + n as u8 as i32\n}\n";
    lib_package(dir, body);
    age_tree(dir);
    let (code, _, built, _) = check_full(dir);
    assert_eq!(code, 0);
    // One pass: the package has no test code, so `cfg(test)` is skipped.
    assert_eq!(built, 1, "cold");
    // (a) no change: no file is re-read to verify the record. The one file a
    // replayed warning names is read once per pass so a render can print its
    // line, and that is counted apart: it is a render's need, not a check's.
    let (code, replayed, built, reads) = check_full(dir);
    assert_eq!(code, 0);
    assert_eq!(built, 0, "the front end ran");
    assert!(replayed > 0, "no pass replayed");
    assert_replay_reads(reads, true, "a no-change replay");
    // (c) a `touch` moves the stamps, so the replay hashes instead.
    for name in [
        "app/src/lib.shiba",
        "dep/src/lib.shiba",
        "dep2/src/lib.shiba",
    ] {
        fs::File::options()
            .write(true)
            .open(dir.join(name))
            .and_then(|file| file.set_modified(SystemTime::now()))
            .expect("touch");
    }
    let (code, replayed, built, reads) = check_full(dir);
    assert_eq!(code, 0);
    assert_eq!(built, 0, "the front end ran after a touch");
    assert!(replayed > 0, "no pass replayed after a touch");
    assert!(
        reads.verify > 0,
        "a touched tree was trusted from its stamps"
    );
}

/// A replay's stdout and stderr are the
/// ones a full check gives, `--no-tests`'s note included. That note is read
/// from the package's source text, and a replay reads only the files a stored
/// diagnostic names — so the record carries the answer.
#[test]
fn a_replay_prints_what_a_full_check_prints() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    // The warning is in `lib.shiba`, so the replay reads that one; the test
    // code is in `t.shiba`, which nothing names, so it is not read.
    lib_package(
        dir,
        "pub fn f() -> i32 {\n    let n: i64 = 300\n    return dep::one() + n as u8 as i32\n}\n",
    );
    fs::write(
        dir.join("app/src/t.shiba"),
        "#[test]\nfn t() {\n    assert(f() > 0)\n}\n",
    )
    .expect("test file");
    age_tree(dir);
    let run = |env: &[(&str, &str)]| {
        let mut command = crate::shibac_cmd();
        command
            .current_dir(dir.join("app"))
            .args(["check", "--no-daemon", "--no-tests"]);
        for (key, value) in env {
            command.env(key, value);
        }
        let output = command.output().expect("run shibac");
        (
            output.status.code().expect("exit code"),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let cold = run(&[]);
    assert!(cold.1.contains("test code skipped"), "{}", cold.1);
    // The second run replays; the third is the same build with the replay off.
    let replayed = run(&[("SHIBA_TIMINGS", "1")]);
    assert!(
        replayed.2.lines().any(|line| line.starts_with("replay:")),
        "no replay: {}",
        replayed.2
    );
    // The compact warning needs no source text, so the replay reads nothing at
    // all: `t.shiba` is never read.
    // Windows has no stamp: every input is hashed once, `N of N`.
    let reads_nothing = |line: &str| {
        let Some(rest) = line.strip_prefix("replay: ") else {
            return false;
        };
        let (verified, tail) = rest.split_once(" of ").unwrap_or(("", ""));
        let files = tail.split_whitespace().next().unwrap_or("");
        if cfg!(windows) {
            !files.is_empty() && verified == files
        } else {
            verified == "0"
        }
    };
    assert!(
        replayed.2.lines().any(reads_nothing),
        "the replay read a file: {}",
        replayed.2
    );
    assert!(
        replayed.1.contains("test code skipped"),
        "a replay lost the `--no-tests` note: {}",
        replayed.1
    );
    let full = run(&[("SHIBA_REPLAY", "0")]);
    assert_eq!(replayed.0, full.0, "exit code");
    assert_eq!(replayed.1, full.1, "stdout");
    // The `SHIBA_TIMINGS` lines are the replayed run's own, and they name
    // phases rather than a verdict: `replay:`, `lock:` and
    // `sizing:` (printed where a session starts).
    let without_timings = |text: &str| -> String {
        text.lines()
            .filter(|line| {
                !line.starts_with("replay:")
                    && !line.starts_with("lock:")
                    && !line.starts_with("  sizing:")
            })
            .map(|line| format!("{line}\n"))
            .collect()
    };
    assert_eq!(
        without_timings(&replayed.2),
        without_timings(&full.2),
        "stderr"
    );
}

/// A content edit with its mtime put back still misses,
/// because the stamp covers the ctime and the inode as well as the mtime, and
/// the check reports the new diagnostics rather than the replayed ones.
#[test]
fn a_rewrite_with_its_mtime_restored_is_not_trusted() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    lib_package(dir, "pub fn f() -> i32 {\n    return dep::one() + 1\n}\n");
    age_tree(dir);
    assert_eq!(check_full(dir).0, 0, "cold");
    assert_replay_reads(check_full(dir).3, false, "no change");
    // The same length, the old mtime: the ctime and inode still say written.
    // `two` is `dep2`'s, so this is an error the replayed record never held.
    let lib = dir.join("app/src/lib.shiba");
    let old = fs::metadata(&lib).expect("stat").modified().expect("mtime");
    let text = fs::read_to_string(&lib).expect("read");
    let same_length = text.replace("dep::one", "dep::two");
    assert_eq!(same_length.len(), text.len());
    assert_ne!(same_length, text);
    fs::write(&lib, &same_length).expect("write");
    fs::File::options()
        .write(true)
        .open(&lib)
        .expect("open")
        .set_modified(old)
        .expect("restore the mtime");
    let (code, _, built, reads) = check_full(dir);
    assert_ne!(code, 0, "a rewritten file replayed a clean record");
    assert!(built > 0, "a rewritten file replayed");
    // The replay hashed it, found a different key and gave up: a miss prints
    // no `replay:` line, and the front end runs.
    assert_eq!(
        reads,
        Reads::default(),
        "a missed replay reported a read count"
    );
    // And the error is the new one, named from the file as it is now.
    let output = crate::shibac_cmd()
        .current_dir(dir.join("app"))
        .args(["check", "--no-daemon", "--diag", "human"])
        .output()
        .expect("run shibac");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("`two`"), "{text}");
    assert!(text.contains("lib.shiba:2:"), "{text}");
}

/// A file written within `RACY` of its build has no stamp,
/// so the next replay hashes it. That is a full `stamps` vec holding `None`,
/// not the missing field (f) covers.
///
/// A **future** mtime is how the window is entered without depending on the
/// clock: `settled` compares the build's start against the mtime, and a
/// saturated subtraction is zero however long the run takes. A freshly written
/// file is only inside the window if the run's own start-up is under 2 s, which
/// under load it is not — that made this test flaky.
#[test]
fn a_file_written_within_the_racy_window_is_hashed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    lib_package(dir, "pub fn f() -> i32 {\n    return dep::one() + 1\n}\n");
    let ahead = SystemTime::now() + Duration::from_hours(1);
    for name in ["app/src/lib.shiba", "dep/src/lib.shiba"] {
        fs::File::options()
            .write(true)
            .open(dir.join(name))
            .and_then(|file| file.set_modified(ahead))
            .expect("set the mtime");
    }
    assert_eq!(check_full(dir).0, 0, "cold");
    let (code, replayed, built, reads) = check_full(dir);
    assert_eq!(code, 0);
    assert_eq!(built, 0, "a fresh record did not replay");
    assert!(replayed > 0, "no pass replayed");
    assert!(
        reads.verify > 0,
        "a racy file was trusted from its stamp: {reads:?}"
    );
    // An edit with the tree aged records stamps, and then nothing is read.
    fs::write(
        dir.join("app/src/lib.shiba"),
        "pub fn f() -> i32 {\n    return dep::one() + 2\n}\n",
    )
    .expect("edit");
    age_tree(dir);
    assert_eq!(check_full(dir).0, 0, "the edit");
    let (code, _, built, reads) = check_full(dir);
    assert_eq!(code, 0);
    assert_eq!(built, 0, "an aged record did not replay");
    assert_replay_reads(reads, false, "an aged record");
}

/// Give `later` the change time of `earlier`, as two files written in one
/// clock tick have it. Windows only: elsewhere the kernel sets the ctime.
#[cfg(windows)]
fn share_change_time(earlier: &Path, later: &Path) {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    #[derive(Default)]
    struct BasicInfo {
        creation: i64,
        access: i64,
        write: i64,
        change: i64,
        attributes: u32,
    }
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            file: *mut std::ffi::c_void,
            class: i32,
            info: *mut std::ffi::c_void,
            size: u32,
        ) -> i32;
        fn SetFileInformationByHandle(
            file: *mut std::ffi::c_void,
            class: i32,
            info: *mut std::ffi::c_void,
            size: u32,
        ) -> i32;
    }
    let size = u32::try_from(std::mem::size_of::<BasicInfo>()).expect("size");
    let source = fs::File::open(earlier).expect("open");
    let mut info = BasicInfo::default();
    // SAFETY: `BasicInfo` is `FILE_BASIC_INFO`; the handles are open.
    unsafe {
        assert_ne!(
            GetFileInformationByHandleEx(source.as_raw_handle(), 0, (&raw mut info).cast(), size),
            0
        );
    }
    // A zero field is left as it is; only the change time is set.
    let mut set = BasicInfo {
        change: info.change,
        ..BasicInfo::default()
    };
    let target = fs::File::options()
        .write(true)
        .open(later)
        .expect("open for write");
    // SAFETY: as above.
    unsafe {
        assert_ne!(
            SetFileInformationByHandle(target.as_raw_handle(), 0, (&raw mut set).cast(), size),
            0
        );
    }
}

#[cfg(not(windows))]
fn share_change_time(_earlier: &Path, _later: &Path) {}

/// Two sources of one length with one mtime (and, where it can be forged,
/// one change time), copied in turn over the same library file with
/// `fs::copy` (`CopyFileEx` on Windows, which keeps the file index and brings
/// the source's times). The second copy is not what the first was: the check
/// reports its error rather than replaying the clean record.
fn copied_over_is_not_trusted(forge_equal_change_times: bool) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let good = "pub fn f() -> i32 {\n    return dep::one() + 1\n}\n";
    let evil = good.replace("dep::one", "dep::two");
    lib_package(dir, good);
    let stash = dir.join("stash");
    fs::create_dir_all(&stash).expect("stash");
    let (good_file, evil_file) = (stash.join("good.shiba"), stash.join("evil.shiba"));
    fs::write(&good_file, good).expect("good");
    fs::write(&evil_file, &evil).expect("evil");
    age_tree(dir);
    let when = SystemTime::now() - Duration::from_secs(30);
    for file in [&good_file, &evil_file] {
        fs::File::options()
            .write(true)
            .open(file)
            .and_then(|file| file.set_modified(when))
            .expect("set the mtime");
    }
    if forge_equal_change_times {
        share_change_time(&good_file, &evil_file);
    }
    let lib = dir.join("app/src/lib.shiba");
    // `fs::copy` on Linux gives the copy the current time.
    let copy = |from: &Path| {
        fs::copy(from, &lib).expect("copy");
        if cfg!(target_os = "linux") {
            let file = fs::File::options().write(true).open(&lib).expect("open");
            file.set_modified(when).expect("set the mtime");
        }
    };
    copy(&good_file);
    age_change_times();
    assert_eq!(check_full(dir).0, 0, "cold");
    assert_replay_reads(check_full(dir).3, false, "no change");
    copy(&evil_file);
    let (code, _, built, _) = check_full(dir);
    assert_ne!(code, 0, "a copied-over file replayed a clean record");
    assert!(built > 0, "a copied-over file replayed");
}

/// Same length, same mtime and the same change time: only the file's own
/// journal record tells the two copies apart.
#[test]
fn a_copy_with_the_same_times_over_a_file_is_not_trusted() {
    copied_over_is_not_trusted(true);
}

/// The same with the change times the files really have.
#[test]
fn an_old_file_copied_over_another_is_not_trusted() {
    copied_over_is_not_trusted(false);
}

/// A warning in a file nobody touched keeps its line and
/// column, and its source line in human mode.
///
/// A second check hides an unchanged file's warnings behind a count, so
/// the render being compared here is `--all-warnings`'s — the one that still
/// prints every warning.
#[test]
fn a_replayed_warning_keeps_its_line_and_column() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    // `n as u8` on a `300` warns; the file is not the one the edit touches.
    lib_package(
        dir,
        "pub fn f() -> i32 {\n    let n: i64 = 300\n    return dep::one() + n as u8 as i32\n}\n",
    );
    age_tree(dir);
    let human = |dir: &Path| {
        let output = crate::shibac_cmd()
            .current_dir(dir.join("app"))
            .args(["check", "--no-daemon", "--diag", "human", "--all-warnings"])
            .output()
            .expect("run shibac");
        // A warning is rendered on stderr; the source line and the caret come
        // with it.
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    };
    let first = human(dir);
    assert!(first.contains("as_truncating"), "{first}");
    // No change: the warning is replayed, and still names its line. The
    // assertion that this ran the replay at all is what makes it a test of the
    // replay rather than of a full check.
    let again = human(dir);
    assert_eq!(again, first, "a replayed warning differs");
    let (code, replayed, built, reads) = check_full(dir);
    assert_eq!(code, 0);
    assert_eq!(built, 0, "the front end ran");
    assert!(replayed > 0, "no pass replayed");
    assert_replay_reads(reads, true, "the record");
    // Windows hashed the file already, so no separate read is counted.
    assert!(
        cfg!(windows) || reads.render > 0,
        "the replayed warning's file was not read to print its line: {reads:?}"
    );
    assert!(
        first
            .lines()
            .any(|line| line.contains("return dep::one() + n as u8 as i32")),
        "no source line in the render: {first}"
    );
    assert!(
        first.contains("lib.shiba:3:25"),
        "the replayed warning lost its line and column: {first}"
    );
}

/// A record written before `stamps` existed is never a wrong
/// answer. It has no stamps, so the replay hashes, exactly as it used to.
#[test]
fn an_old_replay_record_replays_by_hashing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    lib_package(dir, "pub fn f() -> i32 {\n    return dep::one() + 1\n}\n");
    age_tree(dir);
    assert_eq!(check_full(dir).0, 0, "cold");
    // Strip the stamps from every record, as an older `shibac` left it.
    let cache = dir.join("app/target/shiba/debug/.incremental");
    let mut stripped = 0;
    for entry in fs::read_dir(&cache).expect("cache").flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if !text.contains("\"stamps\"") {
            continue;
        }
        let mut value: serde_json::Value = serde_json::from_str(&text).expect("json");
        let object = value.as_object_mut().expect("an object");
        object.remove("stamps");
        fs::write(&path, serde_json::to_string(&value).expect("json")).expect("write");
        stripped += 1;
    }
    assert!(stripped > 0, "no record to strip");
    // Still the right answer: the record replays, by hashing.
    let (code, replayed, built, reads) = check_full(dir);
    assert_eq!(code, 0);
    assert_eq!(built, 0, "an old record did not replay");
    assert!(replayed > 0, "no pass replayed an old record");
    assert!(
        reads.verify > 0,
        "an old record's files were trusted: {reads:?}"
    );
}

/// `check`'s test pass keeps its own cache, so neither pass drops the
/// other's.
#[test]
fn a_no_change_check_skips_both_passes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let body = |ret: &str| {
        format!(
            "pub fn f() -> i32 {{\n    dep::one() + {ret}\n}}\n\n#[test]\nfn t() {{\n    let x: i32 = f()\n    assert(x > 0, \"x\")\n}}\n"
        )
    };
    lib_package(dir, &body("1"));
    age_tree(dir);
    assert_eq!(check_passes(dir), (0, 0, 2), "cold");
    assert_eq!(check_passes(dir), (0, 2, 0), "no change");
    assert_eq!(check_passes(dir), (0, 2, 0), "no change again");
    // An error only the test pass sees is still reported.
    let bad = body("1").replace("x: i32", "x: String");
    fs::write(dir.join("app/src/lib.shiba"), bad).expect("edit");
    assert_ne!(check_passes(dir).0, 0, "a test's error");
    fs::write(dir.join("app/src/lib.shiba"), body("2")).expect("edit");
    assert_eq!(check_passes(dir).0, 0, "fixed");
    assert_eq!(check_passes(dir), (0, 2, 0), "no change after the fix");
}

/// A dependency's type takes no inherent impl, here or through an alias.
#[test]
fn an_inherent_impl_of_a_dependencys_type_is_e0725() {
    for head in [
        "impl dep::D",
        "type A = dep::D\n\nimpl A",
        "impl dyn dep::Tr",
        "impl dyn Send + dep::Tr",
        "type A = dyn dep::Tr\n\ntype B = A\n\nimpl B",
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        lib_package(
            dir,
            &format!("{head} {{\n    fn z(&self) -> i32 {{\n        1\n    }}\n}}\n"),
        );
        fs::write(
            dir.join("dep/src/lib.shiba"),
            "pub trait Tr {\n    fn a(&self)\n}\n\npub struct D {\n    pub t: i32\n}\n\nimpl D {\n    pub fn own(&self) -> i32 {\n        self.t\n    }\n}\n",
        )
        .expect("dep");
        let output = crate::shibac_cmd()
            .current_dir(dir.join("app"))
            .args(["check", "--no-daemon", "--json"])
            .output()
            .expect("run shibac");
        let text = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            text.matches("\"code\":\"E0725\"").count(),
            1,
            "{head}: {text}"
        );
    }
}

/// `shibac <args>` in `app`, with the build-script flag where the host has
/// no build sandbox (Windows), as every other build-script test passes it:
/// its exit code and whether the build skipped the front end (a `replay:`
/// line).
///
/// The build also compiles `build.shiba` as a package of its own, which
/// prints its own `replay:` line: a run that replays the outer build prints
/// only its own, because the script never runs.
fn path_of(dir: &Path, args: &[&str]) -> (i32, &'static str) {
    let output = crate::shibac_build_cmd()
        .current_dir(dir.join("app"))
        .args(args)
        .env("SHIBA_TIMINGS", "1")
        .output()
        .expect("run shibac");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let path = if stderr.lines().any(|line| line.starts_with("replay:")) {
        "replay"
    } else {
        "built"
    };
    (output.status.code().expect("exit code"), path)
}

/// A triple that is never the machine running the test, so a cross-target
/// build never takes the host's out dir (and its own record).
fn cross_triple() -> &'static str {
    let host = std::process::Command::new("rustc")
        .arg("-vV")
        .output()
        .ok()
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .find_map(|line| line.strip_prefix("host: ").map(str::to_string))
        });
    match host.as_deref() {
        Some(h) if h.starts_with("aarch64") => "x86_64-apple-darwin",
        Some(h) if h.starts_with("x86_64") => "aarch64-apple-darwin",
        _ => "aarch64-apple-darwin",
    }
}

/// `package_root/build.shiba` naming `input.txt` and counting its own
/// runs in `$OUT_DIR/runs.txt`, one `#` per run.
fn script_counting_runs(package_root: &Path) {
    fs::write(
        package_root.join("build.shiba"),
        "use std::env\nuse std::fs\n\nfn main() {\n    let out = env::var(\"OUT_DIR\").unwrap()\n    let path = format(\"{out}/runs.txt\")\n    let prior = match fs::read_to_string(&path) {\n        Ok(text) => text\n        Err(_) => String::from(\"\")\n    }\n    fs::write(&path, format(\"{prior}#\")).unwrap()\n    println(\"shiba:rerun-if-changed=input.txt\")\n    println(\"shiba:note=counted\")\n}\n",
    )
    .expect("script");
    fs::write(package_root.join("input.txt"), "").expect("input");
}

/// How many times the root package's script has run: the `#` it wrote per run.
/// `target_sub` is the out dir's target part: empty for the host, else the
/// triple a cross-target build nests under.
fn script_runs(dir: &Path) -> usize {
    script_runs_under(dir, "")
}

fn script_runs_under(dir: &Path, target_sub: &str) -> usize {
    let path = dir
        .join("app/target/shiba")
        .join(target_sub)
        .join("debug/.build/out/runs.txt");
    fs::read_to_string(path)
        .unwrap_or_default()
        .matches('#')
        .count()
}

/// How many times the package `name`'s own script has run (its out dir sits
/// beside the root's, under `.build/`).
fn script_runs_in(dir: &Path, name: &str) -> usize {
    let build = dir.join("app/target/shiba/debug/.build");
    let mut out = 0;
    if let Ok(entries) = fs::read_dir(&build) {
        for entry in entries.flatten() {
            let path = entry.path().join("out/runs.txt");
            if entry.file_name().to_string_lossy().starts_with(name) {
                out += fs::read_to_string(path)
                    .unwrap_or_default()
                    .matches('#')
                    .count();
            }
        }
    }
    out
}

/// The root package's script run counter in one profile's out dir.
fn script_runs_profile(dir: &Path, profile: &str) -> usize {
    let path = dir
        .join("app/target/shiba")
        .join(profile)
        .join(".build/out/runs.txt");
    fs::read_to_string(path)
        .unwrap_or_default()
        .matches('#')
        .count()
}

/// Give `path` an mtime 10 s in the future, so a rebuild of the same second
/// still sees it newer than its stamp and its own rerun is not missed.
fn touch_later(path: &Path) {
    let later = SystemTime::now() + Duration::from_secs(10);
    fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(later))
        .expect("touch");
}

/// A `build.shiba` that names its files is an input of the replay
/// record. No change replays without running the script; an edit to a file it
/// named or to the script itself rebuilds and reruns it.
#[test]
fn a_build_script_that_names_its_files_is_an_input_of_the_replay_record() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    lib_package(dir, "pub fn f() -> i32 {\n    dep::one() + 1\n}\n");
    script_counting_runs(&dir.join("app"));

    assert_eq!(path_of(dir, &["build", "--no-daemon"]).0, 0);
    assert_eq!(script_runs(dir), 1, "the script ran once");
    // No change: the record answers and the script is not run again.
    assert_eq!(path_of(dir, &["build", "--no-daemon"]), (0, "replay"));
    assert_eq!(script_runs(dir), 1, "a replay ran the script");
    assert_eq!(path_of(dir, &["build", "--no-daemon"]), (0, "replay"));
    assert_eq!(script_runs(dir), 1, "a second replay ran the script");

    // A file the script named: the record misses and the script runs again.
    fs::write(dir.join("app/input.txt"), "new\n").expect("edit the input");
    touch_later(&dir.join("app/input.txt"));
    assert_eq!(path_of(dir, &["build", "--no-daemon"]).0, 0);
    assert_eq!(script_runs(dir), 2, "the named file's edit did not rerun");
    assert_eq!(path_of(dir, &["build", "--no-daemon"]), (0, "replay"));
    assert_eq!(
        script_runs(dir),
        2,
        "the replay after the edit ran the script"
    );

    // The script's own text: the record misses too.
    let script = dir.join("app/build.shiba");
    let text = fs::read_to_string(&script).expect("read the script");
    fs::write(&script, text.replace("counted", "counted again")).expect("edit the script");
    touch_later(&script);
    assert_eq!(path_of(dir, &["build", "--no-daemon"]).0, 0);
    assert_eq!(script_runs(dir), 3, "the script's edit did not rerun");
    assert_eq!(path_of(dir, &["build", "--no-daemon"]), (0, "replay"));
    assert_eq!(
        script_runs(dir),
        3,
        "the replay after the script edit ran it"
    );

    // Another target: its record is its own, never the host's.
    let other = cross_triple();
    let cross = ["check", "--no-daemon", "--target", other];
    assert_eq!(path_of(dir, &cross).0, 0);
    assert_eq!(
        script_runs_under(dir, other),
        1,
        "the other target's build did not run the script"
    );
    assert_eq!(path_of(dir, &cross), (0, "replay"));
    assert_eq!(
        script_runs_under(dir, other),
        1,
        "the other target's replay ran the script"
    );
    // The host's record is untouched by the cross build.
    assert_eq!(path_of(dir, &["build", "--no-daemon"]), (0, "replay"));
    assert_eq!(
        script_runs(dir),
        3,
        "the cross build disturbed the host record"
    );
}

/// A script that names no file could read anything, so it still costs
/// the replay record: every build runs it.
#[test]
fn a_build_script_that_names_no_file_turns_the_record_off() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    lib_package(dir, "pub fn f() -> i32 {\n    dep::one() + 1\n}\n");
    // The same counter, but the script names nothing.
    fs::write(
        dir.join("app/build.shiba"),
        "use std::env\nuse std::fs\n\nfn main() {\n    let out = env::var(\"OUT_DIR\").unwrap()\n    let path = format!(\"{out}/runs.txt\")\n    let prior = match fs::read_to_string(&path) {\n        Ok(text) => text\n        Err(_) => String::from(\"\")\n    }\n    fs::write(&path, format!(\"{prior}#\")).unwrap()\n    println(\"shiba:note=unnamed\")\n}\n",
    )
    .expect("script");
    assert_eq!(path_of(dir, &["build", "--no-daemon"]).0, 0);
    assert_eq!(script_runs(dir), 1, "the script ran once");
    assert_eq!(path_of(dir, &["build", "--no-daemon"]).0, 0);
    assert_eq!(script_runs(dir), 2, "a script naming nothing was not rerun");
    assert_eq!(path_of(dir, &["build", "--no-daemon"]).0, 0);
    assert_eq!(
        script_runs(dir),
        3,
        "a script naming nothing was not rerun twice"
    );
}

/// A dependency's script is an input of the consumer's record, through
/// a dependency of a dependency.
#[test]
fn a_dep_build_scripts_inputs_decide_the_replay_record() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    lib_package(dir, "pub fn f() -> i32 {\n    dep::one() + 1\n}\n");
    fs::write(
        dir.join("dep/shiba.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n\n[dependencies]\ndep2 = { path = \"../dep2\" }\n",
    )
    .expect("dep manifest");
    fs::write(
        dir.join("dep/src/lib.shiba"),
        "pub fn one() -> i32 {\n    dep2::two()\n}\n",
    )
    .expect("dep");
    script_counting_runs(&dir.join("dep2"));

    assert_eq!(path_of(dir, &["build", "--no-daemon"]).0, 0);
    assert_eq!(script_runs_in(dir, "dep2"), 1, "dep2's script ran once");
    assert_eq!(path_of(dir, &["build", "--no-daemon"]), (0, "replay"));
    assert_eq!(
        script_runs_in(dir, "dep2"),
        1,
        "dep2's replay ran its script"
    );

    // The dependency's named file changed: the record misses and the script
    // runs again.
    fs::write(dir.join("dep2/input.txt"), "new\n").expect("edit the input");
    touch_later(&dir.join("dep2/input.txt"));
    assert_eq!(path_of(dir, &["build", "--no-daemon"]).0, 0);
    assert_eq!(
        script_runs_in(dir, "dep2"),
        2,
        "dep2's named-file edit did not rerun its script"
    );
    assert_eq!(path_of(dir, &["build", "--no-daemon"]), (0, "replay"));
    assert_eq!(
        script_runs_in(dir, "dep2"),
        2,
        "dep2's replay after the edit ran its script"
    );
}

/// `SHIBA_PROFILE` is part of what a build script is given, so each
/// profile has its own record: a release check never replays the debug one,
/// and the script runs once per profile.
#[test]
fn a_build_scripts_record_is_per_profile() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    lib_package(dir, "pub fn f() -> i32 {\n    dep::one() + 1\n}\n");
    script_counting_runs(&dir.join("app"));
    // Cranelift, so a build without LLVM has a release profile too.
    let manifest = dir.join("app/shiba.toml");
    let text = fs::read_to_string(&manifest).expect("manifest");
    fs::write(
        &manifest,
        text + "\n[profile.release]\nbackend = \"cranelift\"\n",
    )
    .expect("manifest");

    let debug = ["check", "--no-daemon"];
    let release = ["check", "--no-daemon", "--release"];
    assert_eq!(path_of(dir, &debug).0, 0);
    assert_eq!(path_of(dir, &debug), (0, "replay"));
    assert_eq!(path_of(dir, &release).0, 0);
    assert_eq!(path_of(dir, &release), (0, "replay"));
    // Each profile ran the script at least once, and its own record answered
    // the replay: no profile's record replays the other's.
    let debug_runs = script_runs_profile(dir, "debug");
    let release_runs = script_runs_profile(dir, "release");
    assert!(debug_runs >= 1, "the debug profile never ran the script");
    assert!(
        release_runs >= 1,
        "the release profile never ran the script"
    );
    assert_eq!(path_of(dir, &debug), (0, "replay"));
    assert_eq!(
        script_runs_profile(dir, "debug"),
        debug_runs,
        "the debug replay after the release build ran the script"
    );
    assert_eq!(
        script_runs_profile(dir, "release"),
        release_runs,
        "a release replay ran the script"
    );
}

/// A script that fails is never replayed — the record is gone, and the
/// next build runs the script again.
#[test]
fn a_failing_build_script_is_never_replayed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    lib_package(dir, "pub fn f() -> i32 {\n    dep::one() + 1\n}\n");
    script_counting_runs(&dir.join("app"));
    assert_eq!(path_of(dir, &["build", "--no-daemon"]).0, 0);
    assert_eq!(path_of(dir, &["build", "--no-daemon"]), (0, "replay"));
    // A script that does not compile fails the build and leaves no record.
    fs::write(
        dir.join("app/build.shiba"),
        "fn main() {\n    missing()\n}\n",
    )
    .expect("broken script");
    touch_later(&dir.join("app/build.shiba"));
    let (code, path) = path_of(dir, &["build", "--no-daemon"]);
    assert!(code != 0, "a broken script built: {code} {path}");
    assert_eq!(script_runs(dir), 1, "the broken script ran");
    // Still broken: nothing is replayed from before the break.
    let (code, path) = path_of(dir, &["build", "--no-daemon"]);
    assert!(code != 0, "a broken script built: {code} {path}");
    assert_eq!(script_runs(dir), 1, "the broken script ran again");
}
