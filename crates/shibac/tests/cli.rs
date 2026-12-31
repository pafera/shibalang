//! End-to-end tests of the `shibac` command line.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

/// What one `shibac` run did.
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

/// Run `shibac` in `dir`.
fn shibac(dir: &Path, args: &[&str]) -> Run {
    shibac_env(dir, args, &[])
}

/// Run `shibac` in `dir` with extra environment variables.
fn shibac_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Run {
    let mut command = crate::shibac_cmd();
    command.current_dir(dir).args(args);
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().expect("run shibac");
    Run {
        code: output.status.code().expect("shibac exited"),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// Run `shibac` in `dir` on a package with a `build.shiba`: Windows has no build
/// sandbox yet, so there the script runs only when the run says so.
fn shibac_script(dir: &Path, args: &[&str]) -> Run {
    let args: Vec<&str> = args
        .iter()
        .chain(crate::build_script_flag())
        .copied()
        .collect();
    shibac(dir, &args)
}

/// A path as `shibac` prints it: native separators, and `.exe` on a program.
fn shown(path: &str) -> String {
    path.replace('/', std::path::MAIN_SEPARATOR_STR)
}

/// The host triple, read from `rustc` the way `scripts/package.sh` reads it.
fn host_triple() -> Option<String> {
    let output = Command::new("rustc").arg("-vV").output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.lines()
        .find_map(|line| line.strip_prefix("host: ").map(str::to_string))
}

/// A triple that is never the machine running the test.
fn cross_triple() -> &'static str {
    match host_triple() {
        Some(host) if host.starts_with("aarch64") => "x86_64-apple-darwin",
        _ => "aarch64-apple-darwin",
    }
}

/// A package named `app` whose `src/main.shiba` is `main`.
fn package(main: &str) -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("src");
    fs::write(src.join("main.shiba"), main).expect("main");
    dir
}

/// A directory with no manifest anywhere above it, holding one script.
fn script(name: &str, text: &str) -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(name), text).expect("script");
    dir
}

/// The JSON object a `--json` run printed.
fn envelope(run: &Run) -> serde_json::Value {
    serde_json::from_str(run.stdout.trim()).expect("one JSON object on stdout")
}

/// A const that holds an environment variable is used from another file, whose text
/// does not say that the variable changed.
#[test]
fn a_changed_variable_rebuilds_what_reads_its_const() {
    let main =
        "fn main() {\n    println(\"{} {} {:?} {}\", data::V, data::S, data::O, data::one(1))\n}\n";
    let data = "pub const V: &str = env(\"SHIBA_TEST_VALUE\")\n\npub static S: &str = V\n\npub const O: Option<&str> = option_env(\"SHIBA_TEST_VALUE\")\n\npub fn one<T>(_t: T) -> usize {\n    V.len()\n}\n";
    let dir = package(main);
    fs::write(dir.path().join("src/data.shiba"), data).expect("data");
    for value in ["one", "three", "three", "four4"] {
        let run = shibac_env(dir.path(), &["run"], &[("SHIBA_TEST_VALUE", value)]);
        let want = format!("{value} {value} Some(\"{value}\") {}\n", value.len());
        assert_eq!(run.stdout, want, "{}", run.stderr);
    }
}

#[test]
fn an_assert_macro_panic_names_its_condition() {
    let dir = package("fn main() {\n    assert!(1 == 2)\n}\n");
    let run = shibac(dir.path(), &["run"]);
    assert_ne!(run.code, 0, "{}", run.stderr);
    assert!(
        run.stderr.contains("assertion failed: 1 == 2"),
        "{}",
        run.stderr
    );
}

/// `fmt` and `fix` keep an `assert!` condition with braces and quotes,
/// and its panic text.
#[test]
fn an_assert_macro_with_braces_survives_fmt_and_fix() {
    let good = "fn main() {\n    let t = \"a {name} {{ \\\" }\"\n    assert!(t.contains(\"{name}\"))\n    \
                assert!(t.contains(\"{{ \\\" }\"))\n    println(\"ok\")\n}\n";
    let bad = good.replace("{{ \\\" }\"))", "{x} {{ \\\"}}\"))");
    // As the panic's JSON line writes it.
    let text = r#"assertion failed: t.contains(\"{x} {{ \\\"}}\")"#;
    for pass in ["fmt", "fix"] {
        let dir = package(good);
        assert_eq!(shibac(dir.path(), &["run"]).stdout, "ok\n");
        assert_eq!(shibac(dir.path(), &[pass]).code, 0);
        let run = shibac(dir.path(), &["run"]);
        assert_eq!(run.stdout, "ok\n", "{pass}: {}", run.stderr);
        assert_eq!(shibac(dir.path(), &["fmt", "--check"]).code, 0, "{pass}");
        for bad in [
            bad.clone(),
            bad.replace(
                "{x} {{ \\\"}}\")",
                "{x}\") || [1].iter().any(|n| {\n        *n == 2 })",
            ),
        ] {
            let text = if bad.contains("|n|") {
                r#"assertion failed: t.contains(\"{x}\") || [1].iter().any(|n| {\n        *n == 2 })"#
            } else {
                text
            };
            let dir = package(&bad);
            let before = shibac(dir.path(), &["run"]);
            assert!(before.stderr.contains(text), "{}", before.stderr);
            assert_eq!(shibac(dir.path(), &[pass]).code, 0);
            let after = shibac(dir.path(), &["run"]);
            assert!(after.stderr.contains(text), "{pass}: {}", after.stderr);
            assert_eq!(shibac(dir.path(), &["fmt", "--check"]).code, 0, "{pass}");
        }
    }
}

/// An arm's `,` before a `&&` pattern and a block comment survive.
#[test]
fn a_ref_ref_arm_and_a_block_comment_survive_fix() {
    let arms =
        "fn f(r: &&i64) -> i64 {\n    match r { &&3 => 1, &&4 => { 3 }, &&5 => 4, // c\n        \
                &&_ => 2, }\n}\n\nfn main() {\n    println(\"{} {}\", f(&&3), f(&&9))\n}\n";
    let comments = "/** Doc. */\nfn g(a: i64) -> i64 { a }\n\nfn f(a: i64, b: i64) -> i64 {\n    \
                    g(a); /* one */ -b /* two\n    three */\n}\n\nfn main() {\n    \
                    println(\"{}\", f(/* four */ 10, 3))\n}\n";
    let nested = "fn main() {\n    let v = match 1 {\n        /* /* a */ b */ /** c */ 1 /* d */ => 7,\n        \
                  _ => 8,\n    }\n    println(\"{}\", v)\n}\n";
    // Rewrites whose spans hold the comments.
    let spans = "fn main() {\n    let k = |x: i64| /* one */\n        x + 1\n    println!(\"{}\", // two\n        \
                 k(1))\n}\n";
    for (source, stdout, kept) in [
        (arms, "1 2\n", &["&&3 => 1,\n", "&&5 => 4,  // c\n"][..]),
        (
            comments,
            "-3\n",
            &[
                "/// Doc.\n",
                "// one\n",
                "// two\n",
                "// three\n",
                "// four\n",
            ][..],
        ),
        (spans, "2\n", &["    // one\n", "  // two\n"][..]),
        (
            nested,
            "7\n",
            &["// /* a */ b\n        // c\n        // d\n"][..],
        ),
    ] {
        let dir = package(source);
        assert_eq!(shibac(dir.path(), &["fix"]).code, 0);
        let run = shibac(dir.path(), &["run"]);
        assert_eq!(run.stdout, stdout, "{}", run.stderr);
        let main = dir.path().join("src/main.shiba");
        let text = std::fs::read_to_string(&main).unwrap();
        for kept in kept {
            assert!(text.contains(kept), "{kept}: {text}");
        }
        assert_eq!(shibac(dir.path(), &["fmt", "--check"]).code, 0);
        assert_eq!(shibac(dir.path(), &["fix"]).code, 0);
        assert_eq!(std::fs::read_to_string(&main).unwrap(), text);
    }
}

/// `assert(cond)` names its own condition, as Rust's `assert!` does.
#[test]
fn an_assert_without_a_message_names_its_condition() {
    let dir = package("fn main() {\n    let n = 1\n    assert(n > 1)\n}\n");
    let checked = shibac(dir.path(), &["check"]);
    assert_eq!(checked.code, 0, "{}{}", checked.stdout, checked.stderr);
    let run = shibac(dir.path(), &["run"]);
    assert_ne!(run.code, 0, "{}", run.stderr);
    assert!(
        run.stderr.contains("assertion failed: n > 1"),
        "{}",
        run.stderr
    );
    let formatted = shibac(dir.path(), &["fmt", "--check"]);
    assert_eq!(
        formatted.code, 0,
        "{}{}",
        formatted.stdout, formatted.stderr
    );
}

#[test]
fn new_build_and_run_print_hello() {
    let dir = tempfile::tempdir().expect("tempdir");
    let created = shibac(dir.path(), &["new", "hello"]);
    assert_eq!(created.code, 0, "{}{}", created.stdout, created.stderr);
    let root = dir.path().join("hello");
    assert!(root.join("shiba.toml").is_file());
    assert!(root.join("src/main.shiba").is_file());
    assert!(root.join(".gitignore").is_file());

    let built = shibac(&root, &["build"]);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    // Which profile, and where: `find target/shiba` once picked up a stale
    // release binary of the same name.
    assert!(
        built.stdout.contains(&format!(
            "built hello v0.1.0 (debug) → {}",
            shown(&format!("target/shiba/debug/{}", crate::exe_name("hello")))
        )),
        "{}",
        built.stdout
    );
    let json = shibac(&root, &["build", "--json"]);
    assert_eq!(json.code, 0, "{}{}", json.stdout, json.stderr);
    let value = envelope(&json);
    assert_eq!(value["data"]["profile"], "debug");
    assert_eq!(
        value["data"]["path"],
        shown(&format!("target/shiba/debug/{}", crate::exe_name("hello")))
    );
    let ran = shibac(&root, &["run"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    assert_eq!(ran.stdout, "hello, world\n");
}

/// The `new` template is canonical, so its first `check` has no note.
#[test]
fn a_new_package_checks_without_a_spelling_note() {
    let dir = TempDir::new().expect("tmp");
    assert_eq!(shibac(dir.path(), &["new", "hello"]).code, 0);
    let run = shibac(&dir.path().join("hello"), &["check", "--no-daemon"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(!run.stderr.contains("Rust spelling"), "{}", run.stderr);
}

#[test]
fn check_json_is_one_object() {
    let dir = package("fn main() {}\n");
    let run = shibac(dir.path(), &["check", "--json"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let value = envelope(&run);
    assert_eq!(value["ok"], true);
    assert_eq!(value["command"], "check");
    assert_eq!(value["diagnostics"], serde_json::json!([]));
    assert_eq!(value["artifacts"], serde_json::json!([]));
    assert!(value["data"].is_object(), "{}", value["data"]);
}

#[test]
fn check_json_reports_an_error() {
    let dir = package("fn main() {\n    missing()\n}\n");
    let run = shibac(dir.path(), &["check", "--json"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    let value = envelope(&run);
    assert_eq!(value["ok"], false);
    let diagnostics = value["diagnostics"].as_array().expect("diagnostics");
    assert!(!diagnostics.is_empty());
    assert_eq!(diagnostics[0]["severity"], "error");
}

#[test]
fn fmt_check_lists_then_rewrites() {
    let dir = package("fn main()  {\n   println(\"hi\")\n}\n");
    let checked = shibac(dir.path(), &["fmt", "--check"]);
    assert_eq!(checked.code, 1, "{}{}", checked.stdout, checked.stderr);
    assert!(checked.stdout.contains("main.shiba"), "{}", checked.stdout);

    let formatted = shibac(dir.path(), &["fmt"]);
    assert_eq!(
        formatted.code, 0,
        "{}{}",
        formatted.stdout, formatted.stderr
    );
    assert_eq!(formatted.stdout, "", "fmt writes nothing on stdout");
    assert!(
        formatted.stderr.contains("formatted 1 file(s)"),
        "{}",
        formatted.stderr
    );
    let again = shibac(dir.path(), &["fmt", "--check"]);
    assert_eq!(again.code, 0, "{}{}", again.stdout, again.stderr);
}

#[test]
fn fmt_check_shows_the_first_hunk_and_counts_them() {
    let mut text = String::from("struct P {\n    x: i32\n    y: i32\n}\n\nfn main() {\n");
    text.push_str("    let p = P { x: 1,   y: 2 }\n");
    for i in 0..60 {
        text.push_str(&format!("    println(  \"{{}}\", p.x + {i})\n"));
    }
    text.push_str(
        "    let q = P {\n        x: 1,\n        y: 2,\n    }\n    println(\"{}\", q.y)\n}\n",
    );
    let dir = package(&text);
    let checked = shibac(dir.path(), &["fmt", "--check"]);
    assert_eq!(checked.code, 1, "{}{}", checked.stdout, checked.stderr);
    let out = &checked.stdout;
    assert!(out.contains("@@ -4,"), "{out}");
    assert!(out.contains("-    let p = P { x: 1,   y: 2 }\n"), "{out}");
    assert!(out.contains("more line(s)"), "{out}");
    assert!(out.contains("1 file(s) not canonical, 1 hunk(s)"), "{out}");
    let formatted = shibac(dir.path(), &["fmt"]);
    assert_eq!(
        formatted.code, 0,
        "{}{}",
        formatted.stdout, formatted.stderr
    );
    let written = fs::read_to_string(dir.path().join("src/main.shiba")).expect("main");
    // One written on one line stays there; one written across lines stays so.
    assert!(written.contains("let p = P { x: 1, y: 2 }\n"), "{written}");
    assert!(
        written.contains("let q = P {\n        x: 1,\n"),
        "{written}"
    );
}

#[test]
fn lib_beside_main_says_one_root_per_program() {
    let dir = package("fn main() {\n    println(\"own\")\n}\n");
    fs::write(dir.path().join("src/lib.shiba"), "pub fn x() {}\n").expect("lib");
    let checked = shibac(dir.path(), &["check"]);
    assert_ne!(checked.code, 0, "{}{}", checked.stdout, checked.stderr);
    let out = format!("{}{}", checked.stdout, checked.stderr);
    assert!(
        out.contains("E0402") && out.contains("one root per program"),
        "{out}"
    );
    assert!(out.contains("delete `src/lib.shiba`"), "{out}");
    let built = shibac(dir.path(), &["build"]);
    let out = format!("{}{}", built.stdout, built.stderr);
    assert!(built.code != 0 && out.contains("E0402"), "{out}");
}

/// `build` in a library-only package builds the library and links no
/// `main`; an error in it is still reported.
#[test]
fn build_of_a_library_only_package_links_no_program() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    fs::write(
        root.join("shiba.toml"),
        "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n\n[dependencies]\ndep = { path = \"dep\" }\n",
    )
    .expect("manifest");
    fs::create_dir_all(root.join("src")).expect("src");
    fs::create_dir_all(root.join("dep/src")).expect("dep");
    fs::write(
        root.join("dep/shiba.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
    )
    .expect("dep manifest");
    fs::write(
        root.join("dep/src/lib.shiba"),
        "pub fn one() -> i32 {\n    1\n}\n",
    )
    .expect("dep lib");
    let lib = root.join("src/lib.shiba");
    fs::write(&lib, "pub fn two() -> i32 {\n    dep::one() + 1\n}\n").expect("lib");
    let built = shibac(root, &["build"]);
    let out = format!("{}{}", built.stdout, built.stderr);
    assert_eq!(built.code, 0, "{out}");
    assert!(!out.contains("E1010"), "{out}");
    assert!(!root.join("target/shiba/debug/lib").exists(), "{out}");
    fs::write(&lib, "pub fn two() -> i32 {\n    missing()\n}\n").expect("lib");
    let broken = shibac(root, &["build"]);
    let out = format!("{}{}", broken.stdout, broken.stderr);
    assert!(broken.code != 0 && out.contains("missing"), "{out}");
}

/// The runs a panic is checked under: debug (Cranelift) and release (LLVM).
#[cfg(feature = "llvm")]
const DROP_RUNS: &[&[&str]] = &[&["run"], &["run", "--release"]];

/// Under `panic = "unwind"` a caught panic drops its frames' values in
/// Rust's order on both backends; a panic in one of those drops aborts.
#[cfg(feature = "llvm")]
#[test]
fn catch_unwind_drops_in_order_and_a_panic_in_drop_aborts() {
    let unwinding =
        "\n[profile.debug]\npanic = \"unwind\"\n\n[profile.release]\npanic = \"unwind\"\n";
    let dir = package(MAIN);
    let manifest = dir.path().join("shiba.toml");
    let text = fs::read_to_string(&manifest).expect("manifest") + unwinding;
    fs::write(&manifest, &text).expect("manifest");
    let expected = "drop inner\ntrue\ndrop inner\ndrop outer\ntrue [1]\ndrop inner\ninner caught true\ndrop inner\nouter caught true\ntrue true\ndone\n";
    for args in DROP_RUNS.iter().copied() {
        let ran = shibac(dir.path(), args);
        assert_eq!(ran.code, 0, "{args:?}: {}", ran.stderr);
        assert_eq!(ran.stdout, expected, "{args:?}");
    }
    // Drops exactly once (a counter), a guard released and its
    // lock poisoned, a panicking thread's `Sender` dropped so `recv` ends,
    // and a panic in a `thread::scope` body still joining its threads.
    let dir = package(DROPS);
    let manifest = dir.path().join("shiba.toml");
    let text = fs::read_to_string(&manifest).expect("manifest") + unwinding;
    fs::write(&manifest, &text).expect("manifest");
    let expected = "true 10\nSome(2) 12\ntrue true\nSome(1) true\ntrue\ntrue 3\n";
    for args in DROP_RUNS.iter().copied() {
        let ran = shibac(dir.path(), args);
        assert_eq!(ran.code, 0, "{args:?}: {}", ran.stderr);
        assert!(ran.stdout.starts_with(expected), "{args:?}: {}", ran.stdout);
    }
    // Under the default `panic = "abort"` there is no catch point: frames
    // register no drops, so the panic ends the program, as Rust's does.
    let abort = package(
        "fn main() {\n    println!(\"before\");\n    let r = std::panic::catch_unwind(|| {\n        if true {\n            panic!(\"boom\");\n        }\n        1\n    });\n    println!(\"after {}\", r.is_err());\n}\n",
    );
    for args in DROP_RUNS.iter().copied() {
        let ran = shibac(abort.path(), args);
        assert!(
            ran.stdout.contains("before") && !ran.stdout.contains("after"),
            "{args:?}: {}",
            ran.stdout
        );
        assert_ne!(ran.code, 0);
    }
    let twice = package(
        "struct Bad;\nimpl Drop for Bad {\n    fn drop(&mut self) {\n        panic!(\"in drop\");\n    }\n}\n\nfn main() {\n    let r = std::panic::catch_unwind(|| {\n        let _b = Bad;\n        if true {\n            panic!(\"first\");\n        }\n        1\n    });\n    println!(\"unreachable {}\", r.is_err());\n}\n",
    );
    let manifest = twice.path().join("shiba.toml");
    let text = fs::read_to_string(&manifest).expect("manifest") + unwinding;
    fs::write(&manifest, &text).expect("manifest");
    for args in DROP_RUNS.iter().copied() {
        let ran = shibac(twice.path(), args);
        assert!(
            !ran.stdout.contains("unreachable"),
            "{args:?}: {}",
            ran.stdout
        );
        assert!(ran.stderr.contains("in drop"), "{args:?}: {}", ran.stderr);
        assert_ne!(ran.code, 0);
    }
}

/// `(profile additions, args)` for both backends, debug and release.
#[cfg(feature = "llvm")]
const BACKENDS: [(&str, &[&str]); 4] = [
    ("", &["run"]),
    ("backend = \"llvm\"\n", &["run"]),
    ("", &["run", "--release"]),
    ("backend = \"cranelift\"\n", &["run", "--release"]),
];

/// How a program that aborts exits: Unix's `128 + SIGABRT`, and on Windows the
/// `3` Rust's MSVC target exits with (docs/windows.md).
#[cfg(feature = "llvm")]
const ABORT_CODE: i32 = if cfg!(windows) { 3 } else { 134 };

/// `main` built under `panic` on each backend, debug and release.
#[cfg(feature = "llvm")]
fn each_backend(main: &str, panic: &str, check: &dyn Fn(&str, &Run)) {
    for (extra, args) in BACKENDS {
        let dir = package(main);
        let manifest = dir.path().join("shiba.toml");
        let profile = if args.contains(&"--release") {
            "release"
        } else {
            "debug"
        };
        let text = fs::read_to_string(&manifest).expect("manifest")
            + &format!("\n[profile.{profile}]\npanic = \"{panic}\"\n{extra}");
        fs::write(&manifest, &text).expect("manifest");
        let ran = shibac(dir.path(), args);
        check(&format!("{panic} {args:?} {extra}"), &ran);
    }
}

/// `extern "c"` alone gives a function no plain name, and `#[unsafe_no_mangle]` none to a
/// generic one: each is a function of its own on every backend.
#[cfg(feature = "llvm")]
#[test]
fn functions_without_a_plain_name_stay_apart() {
    let main = "mod a {\n    pub extern \"c\" fn same() -> i32 {\n        1\n    }\n}\n\nmod b {\n    pub extern \"c\" fn same() -> i32 {\n        2\n    }\n}\n\n#[unsafe_no_mangle]\nfn size<T>(_x: T) -> usize {\n    std::mem::size_of::<T>()\n}\n\nfn main() {\n    println(\"{} {}\", a::same(), b::same())\n    println(\"{} {}\", size(1u8), size(1u64))\n}\n";
    each_backend(main, "abort", &|what, ran| {
        assert_eq!(ran.code, 0, "{what}: {}", ran.stderr);
        assert_eq!(ran.stdout, "1 2\n1 8\n", "{what}");
    });
}

/// A plain name is one for a program and its dependencies: a second item with it is refused,
/// also when an edit adds it, and one that `cfg` leaves out does not count.
#[test]
fn a_dependency_shares_the_plain_names() {
    let own = |name: &str| {
        format!("#[unsafe_no_mangle]\nstatic {name}: i32 = 1\n\nfn main() {{\n    println(\"{{}} {{}}\", {name}, dep::seven())\n}}\n")
    };
    let dir = package(&own("app_seven"));
    let manifest = dir.path().join("shiba.toml");
    let text = fs::read_to_string(&manifest).expect("manifest")
        + "\n[dependencies]\ndep = { path = \"dep\" }\n";
    fs::write(&manifest, text).expect("manifest");
    fs::create_dir_all(dir.path().join("dep/src")).expect("dep");
    fs::write(
        dir.path().join("dep/shiba.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
    )
    .expect("dep manifest");
    fs::write(
        dir.path().join("dep/src/lib.shiba"),
        "#[export(name = \"dep_seven\")]\npub extern \"c\" fn seven() -> i32 {\n    7\n}\n\n#[cfg(target_os = \"none\")]\n#[unsafe_no_mangle]\nfn app_seven() {\n}\n",
    )
    .expect("dep");
    let ran = shibac(dir.path(), &["run"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    assert_eq!(ran.stdout, "1 7\n");
    let release: &[&str] = if cfg!(feature = "llvm") {
        &["build", "--release"]
    } else {
        &["build"]
    };
    for command in [&["run"][..], &["check"], release] {
        fs::write(dir.path().join("src/main.shiba"), own("dep_seven")).expect("main");
        let refused = shibac(dir.path(), command);
        let said = format!("{}{}", refused.stdout, refused.stderr);
        assert_ne!(refused.code, 0, "{command:?}: {said}");
        assert!(
            said.contains("E0404") && said.contains("two items have the plain name `dep_seven`"),
            "{command:?}: {said}"
        );
    }
    fs::write(dir.path().join("src/main.shiba"), own("app_seven")).expect("main");
    let ran = shibac(dir.path(), &["run"]);
    assert_eq!(ran.stdout, "1 7\n", "{}", ran.stderr);
}

/// Under `abort` a panicking spawned thread unwinds and the process
/// keeps running; the main thread aborts without drops under `abort`, and
/// under `unwind` drops and exits with 101; a panic leaving a user `extern "c"` function,
/// a panic in a drop the unwind runs and `set_hook` inside the hook abort;
/// a `catch_unwind` in a drop the unwind runs catches.
#[cfg(feature = "llvm")]
#[test]
fn a_panicking_thread_unwinds_and_the_rest_aborts_as_rust() {
    let main_panics = "struct D(&'static str);\nimpl Drop for D {\n    fn drop(&mut self) {\n        println!(\"drop {}\", self.0);\n    }\n}\nfn main() {\n    let _a = D(\"main local\");\n    println!(\"before\");\n    if true {\n        panic!(\"main\");\n    }\n}\n";
    for (panic, code, expected) in [
        ("abort", ABORT_CODE, "before\n"),
        ("unwind", crate::PANIC_EXIT, "before\ndrop main local\n"),
    ] {
        each_backend(main_panics, panic, &|what, ran| {
            assert_eq!(ran.code, code, "{what}: {}", ran.stderr);
            assert_eq!(ran.stdout, expected, "{what}");
        });
    }
    let payload = "struct D(&'static str);\nimpl Drop for D {\n    fn drop(&mut self) {\n        println!(\"drop {}\", self.0);\n    }\n}\nfn main() {\n    let h = std::thread::spawn(|| {\n        let _d = D(\"local\");\n        if true {\n            panic!(\"worker {}\", 7);\n        }\n        1\n    });\n    match h.join() {\n        Ok(_) => println!(\"ok\"),\n        Err(p) => println!(\"err {}\", p.message()),\n    }\n}\n";
    each_backend(payload, "abort", &|what, ran| {
        assert_eq!(ran.code, 0, "{what}: {}", ran.stderr);
        assert_eq!(ran.stdout, "drop local\nerr worker 7\n", "{what}");
    });
    let callback = "extern \"C\" fn callback(x: i32) -> i32 {\n    if x > 1 {\n        panic!(\"in callback\");\n    }\n    x\n}\nfn main() {\n    let h = std::thread::spawn(|| callback(5));\n    println!(\"unreachable {}\", h.join().is_err());\n}\n";
    each_backend(callback, "abort", &|what, ran| {
        assert_eq!(ran.code, ABORT_CODE, "{what}: {}", ran.stdout);
        assert!(!ran.stdout.contains("unreachable"), "{what}");
        assert!(
            ran.stderr.contains("cannot unwind into its foreign caller"),
            "{what}: {}",
            ran.stderr
        );
    });
    let twice = "struct Bad;\nimpl Drop for Bad {\n    fn drop(&mut self) {\n        panic!(\"in drop\");\n    }\n}\nfn main() {\n    let h = std::thread::spawn(|| {\n        let _b = Bad;\n        if true {\n            panic!(\"first\");\n        }\n    });\n    println!(\"unreachable {}\", h.join().is_err());\n}\n";
    each_backend(twice, "abort", &|what, ran| {
        assert_eq!(ran.code, ABORT_CODE, "{what}: {}", ran.stdout);
        assert!(!ran.stdout.contains("unreachable"), "{what}");
        assert!(ran.stderr.contains("in drop"), "{what}: {}", ran.stderr);
    });
    let catch_in_drop = "use std::panic;\nstruct Careful;\nimpl Drop for Careful {\n    fn drop(&mut self) {\n        let r = panic::catch_unwind(|| {\n            if true {\n                panic!(\"inside drop\");\n            }\n        });\n        println!(\"inner caught {}\", r.is_err());\n    }\n}\nfn main() {\n    panic::set_hook(Box::new(|_| {}));\n    let r = panic::catch_unwind(|| {\n        let _c = Careful;\n        if true {\n            panic!(\"outer\");\n        }\n    });\n    println!(\"outer caught {}\", r.is_err());\n}\n";
    each_backend(catch_in_drop, "unwind", &|what, ran| {
        assert_eq!(ran.code, 0, "{what}: {}", ran.stderr);
        assert_eq!(
            ran.stdout, "inner caught true\nouter caught true\n",
            "{what}"
        );
    });
    each_backend(HOOKS, "abort", &|what, ran| {
        assert_eq!(ran.code, ABORT_CODE, "{what}: {}", ran.stderr);
        assert_eq!(ran.stdout, "calls true\n", "{what}");
        let message = "cannot modify the panic hook from a panicking thread";
        assert!(ran.stderr.contains(message), "{what}: {}", ran.stderr);
    });
}

/// `set_hook` racing panicking threads, then `set_hook` inside
/// the hook.
#[cfg(feature = "llvm")]
const HOOKS: &str = r#"use std::panic;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

static CALLS: AtomicUsize = AtomicUsize::new(0);

fn main() {
    let mut hs = Vec::new();
    for i in 0..8 {
        hs.push(thread::spawn(move || {
            for _ in 0..100 {
                if i % 2 == 0 {
                    panic::set_hook(Box::new(|_| {
                        CALLS.fetch_add(1, Ordering::SeqCst);
                    }));
                } else {
                    let h = thread::spawn(|| {
                        if true {
                            panic!("p");
                        }
                    });
                    let _ = h.join();
                }
            }
        }));
    }
    for h in hs {
        h.join().unwrap();
    }
    let _ = panic::take_hook();
    println!("calls {}", CALLS.load(Ordering::SeqCst) > 0);
    panic::set_hook(Box::new(|_| {
        panic::set_hook(Box::new(|_| {}));
    }));
    let h = thread::spawn(|| {
        if true {
            panic!("again");
        }
    });
    println!("unreachable {}", h.join().is_err());
}
"#;

#[cfg(feature = "llvm")]
const DROPS: &str = r#"use std::panic;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex};
use std::thread;

static DROPS: AtomicUsize = AtomicUsize::new(0);

struct Counted(u32);
impl Drop for Counted {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

fn fill(n: u32) -> usize {
    let mut items = Vec::new();
    for i in 0..n {
        items.push(Counted(i));
    }
    if n > 3 {
        panic!("too many");
    }
    items.len()
}

fn main() {
    panic::set_hook(Box::new(|_: &panic::PanicHookInfo| {}));
    let r = panic::catch_unwind(|| fill(10));
    println!("{} {}", r.is_err(), DROPS.load(Ordering::SeqCst));
    let ok = panic::catch_unwind(|| fill(2));
    println!("{:?} {}", ok.ok(), DROPS.load(Ordering::SeqCst));
    let m = Mutex::new(5);
    let g = panic::catch_unwind(panic::AssertUnwindSafe(|| {
        let _guard = m.lock().unwrap();
        fill(7)
    }));
    println!("{} {}", g.is_err(), m.is_poisoned());
    let (tx, rx) = mpsc::channel::<u32>();
    let worker = thread::spawn(move || {
        let held = tx;
        if held.send(1).is_ok() {
            panic!("worker");
        }
    });
    println!("{:?} {}", rx.recv().ok(), rx.recv().is_err());
    println!("{}", worker.join().is_err());
    let data = vec![1, 2, 3];
    let total = AtomicUsize::new(0);
    let s = panic::catch_unwind(panic::AssertUnwindSafe(|| {
        thread::scope(|scope| {
            scope.spawn(|| total.fetch_add(data.len(), Ordering::SeqCst));
            panic!("scope body");
        })
    }));
    println!("{} {}", s.is_err(), total.load(Ordering::SeqCst));
}
"#;

#[cfg(feature = "llvm")]
const MAIN: &str = r#"use std::panic::{self, AssertUnwindSafe};
use std::sync::Mutex;

struct Noisy(&'static str);
impl Drop for Noisy {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

fn inner(n: i32) -> i32 {
    let _a = Noisy("inner");
    if n > 2 {
        panic!("too big: {}", n);
    }
    n * 2
}

fn main() {
    panic::set_hook(Box::new(|_: &panic::PanicHookInfo| {}));
    let ok = panic::catch_unwind(|| inner(1));
    println!("{:?}", ok.is_ok());
    let mut log = Vec::new();
    let err = panic::catch_unwind(AssertUnwindSafe(|| {
        let _outer = Noisy("outer");
        log.push(1);
        inner(5)
    }));
    println!("{} {:?}", err.is_err(), log);
    let nested = panic::catch_unwind(|| {
        let first = panic::catch_unwind(|| inner(9));
        println!("inner caught {}", first.is_err());
        inner(10)
    });
    println!("outer caught {}", nested.is_err());
    let m = Mutex::new(0);
    let r = panic::catch_unwind(AssertUnwindSafe(|| {
        let _g = m.lock().unwrap();
        if m.is_poisoned() == false {
            panic!("holding");
        }
        0
    }));
    println!("{} {}", r.is_err(), m.is_poisoned());
    let _ = panic::take_hook();
    println!("done");
}
"#;

/// A pub enum's struct-variant fields are usable where the enum is;
/// a glob beside an explicit import is quiet; `check --only` reports one
/// prefix and counts the rest, and the error limit counts per file.
#[test]
fn check_only_reports_a_prefix_and_variant_fields_are_public() {
    let dir = package(
        "use pkg::m::*\nuse pkg::m::Shape\nuse std::collections::*\n\nfn main() {\n    let s = Shape::Rect { w: 2, h: 3 }\n    match s {\n        Shape::Rect { w, h } => println(\"{}\", w * h),\n    }\n    println(\"{}\", one())\n}\n",
    );
    fs::write(
        dir.path().join("src/m.shiba"),
        "pub enum Shape {\n    Rect { w: i32, h: i32 }\n}\n\npub fn one() -> i32 {\n    1\n}\n",
    )
    .expect("m");
    let ran = shibac(dir.path(), &["run"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    assert!(ran.stdout.contains('6'), "{}", ran.stdout);
    fs::write(
        dir.path().join("src/bad.shiba"),
        "pub fn a() -> i32 {\n    let x: i32 = \"a\"\n    let y: i32 = \"b\"\n    x\n}\n",
    )
    .expect("bad");
    fs::write(
        dir.path().join("src/worse.shiba"),
        "pub fn b() -> i32 {\n    \"q\"\n}\n",
    )
    .expect("worse");
    let only = shibac(
        dir.path(),
        &["check", "--only", "src/bad", "--error-limit", "1"],
    );
    let out = format!("{}{}", only.stdout, only.stderr);
    assert_ne!(only.code, 0);
    assert!(
        out.contains("1 more error(s) in") && out.contains("1 error(s) outside `src/bad`"),
        "{out}"
    );
}

/// A glob sees what its target *re-exports*, transitively.
///
/// `resolve_globs` only walked the target module's own children, so
/// `use pkg::re::*` found nothing when `re` re-exported the name rather than
/// defining it — E0409 "cannot find `helper` in this scope", where rustc
/// accepts. A chain (`mid` globbing `re`, which re-exports) failed the same
/// way. A *private* re-export must still not leak.
#[test]
fn a_glob_sees_what_its_target_reexports() {
    let dir = package(
        "use pkg::re::*\nuse pkg::mid::*\n\nfn main() {\n    println!(\"{}\", helper())\n}\n",
    );
    fs::write(
        dir.path().join("src/impl_mod.shiba"),
        "pub fn helper() -> i32 {\n    7\n}\n",
    )
    .expect("impl_mod");
    // One hop: `re` re-exports the name it does not define.
    fs::write(
        dir.path().join("src/re.shiba"),
        "pub use pkg::impl_mod::helper\n",
    )
    .expect("re");
    // Two hops: `mid` globs `re`.
    fs::write(dir.path().join("src/mid.shiba"), "pub use pkg::re::*\n").expect("mid");
    let ran = shibac(dir.path(), &["run"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    assert_eq!(ran.stdout.trim(), "7", "{}", ran.stderr);
    // A private `use` in the target is not a re-export: the name stays out of
    // scope, as in rustc.
    fs::write(
        dir.path().join("src/re.shiba"),
        "use pkg::impl_mod::helper\n",
    )
    .expect("re");
    fs::write(
        dir.path().join("src/main.shiba"),
        "use pkg::re::*\n\nfn main() {\n    println!(\"{}\", helper())\n}\n",
    )
    .expect("main");
    let hidden = shibac(dir.path(), &["check"]);
    assert_ne!(hidden.code, 0, "a private `use` is not a re-export");
    let shown = format!("{}{}", hidden.stdout, hidden.stderr);
    assert!(shown.contains("E0409"), "{shown}");
}

/// A glob of a module that itself globs a defining module, and an
/// explicit `use` that names a name only a glob re-exports.
///
/// The first is `children` of a *reached* module, not of the glob's own
/// target; the second is the converse direction, where an explicit import
/// resolves only once the globs have run. A `pub(package)` re-export is in
/// scope for a glob in the same package too.
#[test]
fn a_glob_reaches_a_glob_and_an_explicit_use_through_one() {
    // `mid` globs `impl_mod`, which defines the name: the glob's target is
    // `mid`, whose own `children` are empty, so the name comes from the module
    // `mid`'s glob reached.
    let dir = package("use pkg::mid::*\n\nfn main() {\n    println!(\"{}\", helper())\n}\n");
    fs::write(
        dir.path().join("src/impl_mod.shiba"),
        "pub fn helper() -> i32 {\n    7\n}\n",
    )
    .expect("impl_mod");
    fs::write(
        dir.path().join("src/mid.shiba"),
        "pub use pkg::impl_mod::*\n",
    )
    .expect("mid");
    let ran = shibac(dir.path(), &["run"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    assert_eq!(ran.stdout.trim(), "7", "{}", ran.stderr);
    // The converse: an explicit `use` naming a name that only a glob
    // re-exports. rustc resolves it; the import pass runs before the globs.
    fs::write(
        dir.path().join("src/main.shiba"),
        "use pkg::mid::helper\n\nfn main() {\n    println!(\"{}\", helper())\n}\n",
    )
    .expect("main");
    let through = shibac(dir.path(), &["run"]);
    assert_eq!(through.code, 0, "{}{}", through.stdout, through.stderr);
    assert_eq!(through.stdout.trim(), "7", "{}", through.stderr);
    // `pub(package) use` re-exports within the package, so a glob sees it.
    fs::write(
        dir.path().join("src/mid.shiba"),
        "pub(package) use pkg::impl_mod::helper\n",
    )
    .expect("mid");
    fs::write(
        dir.path().join("src/main.shiba"),
        "use pkg::mid::*\n\nfn main() {\n    println!(\"{}\", helper())\n}\n",
    )
    .expect("main");
    let packaged = shibac(dir.path(), &["run"]);
    assert_eq!(packaged.code, 0, "{}{}", packaged.stdout, packaged.stderr);
    assert_eq!(packaged.stdout.trim(), "7", "{}", packaged.stderr);
}

/// A `pub(package)` re-export does not cross a package
/// boundary.
///
/// `dep` re-exports `helper` with `pub(package) use` (and with a
/// `pub(package)` glob); a root that globs `dep::mid` must not see it — rustc
/// says E0603.
#[test]
fn a_package_visible_reexport_does_not_cross_packages() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let dep = root.join("dep");
    fs::create_dir_all(dep.join("src")).expect("dep src");
    fs::write(
        dep.join("shiba.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
    )
    .expect("dep manifest");
    fs::write(
        dep.join("src/impl_mod.shiba"),
        "pub fn helper() -> i32 {\n    7\n}\n",
    )
    .expect("impl_mod");
    // The dependency's root module, so its files are modules of it rather
    // than orphans.
    fs::write(
        dep.join("src/lib.shiba"),
        "pub mod impl_mod;\npub mod mid;\n",
    )
    .expect("lib");
    fs::create_dir_all(root.join("src")).expect("root src");
    fs::write(
        root.join("shiba.toml"),
        "[package]\nname = \"p\"\nversion = \"0.1.0\"\n\n[dependencies]\n\
         dep = { path = \"dep\" }\n",
    )
    .expect("manifest");
    fs::write(
        root.join("src/main.shiba"),
        "use dep::mid::*\n\nfn main() {\n    println!(\"{}\", helper())\n}\n",
    )
    .expect("main");
    // The glob shape: `mid` re-exports with a `pub(package)` glob.
    fs::write(
        dep.join("src/mid.shiba"),
        "pub(package) use pkg::impl_mod::*\n",
    )
    .expect("mid");
    let globbed = shibac(root, &["check"]);
    assert_ne!(
        globbed.code, 0,
        "a package-visible glob does not cross packages"
    );
    let shown = format!("{}{}", globbed.stdout, globbed.stderr);
    assert!(shown.contains("E0409"), "{shown}");
    // One diagnostic, not one per retry of the import.
    assert_eq!(shown.matches("\"code\":\"E0409\"").count(), 1, "{shown}");
    // The explicit shape: `pub(package) use pkg::impl_mod::helper`.
    fs::write(
        dep.join("src/mid.shiba"),
        "pub(package) use pkg::impl_mod::helper\n",
    )
    .expect("mid");
    let named = shibac(root, &["check"]);
    assert_ne!(
        named.code, 0,
        "a package-visible `use` does not cross packages"
    );
    let named_shown = format!("{}{}", named.stdout, named.stderr);
    assert!(named_shown.contains("E0409"), "{named_shown}");
    assert_eq!(
        named_shown.matches("\"code\":\"E0409\"").count(),
        1,
        "{named_shown}"
    );
    // The same package still sees it, so the gate is not simply off.
    fs::write(
        dep.join("src/use_it.shiba"),
        "use pkg::mid::*\n\npub fn seven() -> i32 {\n    helper()\n}\n",
    )
    .expect("use_it");
    fs::write(
        dep.join("src/lib.shiba"),
        "pub mod impl_mod;\npub mod mid;\npub mod use_it;\n",
    )
    .expect("lib");
    let inside = shibac(&dep, &["check"]);
    assert_eq!(inside.code, 0, "{}{}", inside.stdout, inside.stderr);
}

/// A mixed import list reports each private name exactly once.
///
/// `use pkg::mid::{helper, hidden}` where `helper` only a glob reaches and
/// `hidden` is private: the retry binds `helper`, so the import never reaches
/// the failure path — and a retry that skips the visibility check entirely
/// loses `hidden`'s E0603 altogether, which is worse than reporting it twice.
#[test]
fn a_retried_import_still_reports_its_private_name() {
    let dir = package(
        "use pkg::mid::{helper, hidden}\n\nfn main() {\n    println!(\"{}\", helper())\n}\n",
    );
    fs::write(
        dir.path().join("src/impl_mod.shiba"),
        "pub fn helper() -> i32 {\n    7\n}\n",
    )
    .expect("impl_mod");
    // `hidden` lives in `mid` itself, so the path reaches it and only its
    // visibility refuses it; `helper` arrives through `mid`'s glob.
    fs::write(
        dir.path().join("src/mid.shiba"),
        "pub use pkg::impl_mod::*\n\nfn hidden() -> i32 {\n    9\n}\n",
    )
    .expect("mid");
    let checked = shibac(dir.path(), &["check"]);
    assert_ne!(
        checked.code, 0,
        "`hidden` is private, as rustc's E0603 says"
    );
    let shown = format!("{}{}", checked.stdout, checked.stderr);
    assert!(shown.contains("E0407"), "{shown}");
    // Once, not once per pass.
    assert_eq!(shown.matches("\"code\":\"E0407\"").count(), 1, "{shown}");
    // Two private names are two errors, not four.
    fs::write(
        dir.path().join("src/mid.shiba"),
        "pub use pkg::impl_mod::*\n\nfn hidden() -> i32 {\n    9\n}\n\nfn also() -> i32 {\n    11\n}\n",
    )
    .expect("mid");
    fs::write(
        dir.path().join("src/main.shiba"),
        "use pkg::mid::{helper, hidden, also}\n\nfn main() {\n    println!(\"{}\", helper())\n}\n",
    )
    .expect("main");
    let two = shibac(dir.path(), &["check"]);
    assert_ne!(two.code, 0, "two private names are two errors");
    let two_shown = format!("{}{}", two.stdout, two.stderr);
    assert_eq!(
        two_shown.matches("\"code\":\"E0407\"").count(),
        2,
        "{two_shown}"
    );
    // One item named twice in one tree is two errors, as rustc's E0603 says:
    // every flattened import carries the item's span, so the bound name has to
    // be part of the dedupe key or the second is dropped.
    fs::write(
        dir.path().join("src/main.shiba"),
        "use pkg::mid::{helper, hidden, hidden as h}\n\nfn main() {\n    \
         println!(\"{}\", helper())\n}\n",
    )
    .expect("main");
    let aliased = shibac(dir.path(), &["check"]);
    assert_ne!(aliased.code, 0, "the same private item twice is two errors");
    let aliased_shown = format!("{}{}", aliased.stdout, aliased.stderr);
    assert_eq!(
        aliased_shown.matches("\"code\":\"E0407\"").count(),
        2,
        "{aliased_shown}"
    );
    // The same *bound* name twice is still two errors: the dedupe keys on the
    // name's own span, not on the name, because `also_use` gives every
    // flattened import the item's span.
    fs::write(
        dir.path().join("src/main.shiba"),
        "use pkg::mid::{helper, hidden, hidden}\n\nfn main() {\n    \
         println!(\"{}\", helper())\n}\n",
    )
    .expect("main");
    let twice = shibac(dir.path(), &["check"]);
    assert_ne!(twice.code, 0, "one private name twice is two errors");
    let twice_shown = format!("{}{}", twice.stdout, twice.stderr);
    assert_eq!(
        twice_shown.matches("\"code\":\"E0407\"").count(),
        2,
        "{twice_shown}"
    );
}

/// A `use` whose head a glob re-exports resolves.
///
/// `use pkg::mid::sub` lands only once `mid`'s `pub use pkg::impl_mod::*`
/// has run, so `use sub::inner` waits on a name no explicit import has bound
/// yet (`Reason::Waiting`); retrying only `Reason::Missing` after the globs
/// left it E0406, where rustc accepts the program.
#[test]
fn a_use_whose_head_a_glob_reexports_resolves() {
    let dir = package(
        "use pkg::mid::sub\nuse sub::inner\n\nfn main() {\n    println!(\"{}\", inner())\n}\n",
    );
    fs::create_dir_all(dir.path().join("src/impl_mod")).expect("impl_mod");
    fs::write(dir.path().join("src/impl_mod/mod.shiba"), "pub mod sub;\n").expect("impl_mod mod");
    fs::write(
        dir.path().join("src/impl_mod/sub.shiba"),
        "pub fn inner() -> i32 {\n    42\n}\n",
    )
    .expect("sub");
    fs::write(
        dir.path().join("src/mid.shiba"),
        "pub use pkg::impl_mod::*\n",
    )
    .expect("mid");
    let ran = shibac(dir.path(), &["run"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    assert_eq!(ran.stdout.trim(), "42", "{}", ran.stderr);
}

/// Two globs may bring one name in different namespaces.
///
/// A module `helper` from one glob and a function `helper` from another do
/// not collide (rustc accepts), but two functions of one name still are
/// E0404 (rustc's E0659).
#[test]
fn two_globs_may_bring_one_name_in_different_namespaces() {
    let dir = package(
        "use pkg::x::*\nuse pkg::y::*\n\nfn main() {\n    println!(\"{}\", helper())\n    \
         println!(\"{}\", helper::inner())\n}\n",
    );
    fs::create_dir_all(dir.path().join("src/x")).expect("x");
    fs::write(dir.path().join("src/x/mod.shiba"), "").expect("x mod");
    fs::write(
        dir.path().join("src/x/helper.shiba"),
        "pub fn inner() -> i32 {\n    1\n}\n",
    )
    .expect("x helper");
    fs::write(
        dir.path().join("src/y.shiba"),
        "pub fn helper() -> i32 {\n    2\n}\n",
    )
    .expect("y");
    let ran = shibac(dir.path(), &["run"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    assert_eq!(ran.stdout.trim(), "2\n1", "{}", ran.stderr);
    // The same namespace from two globs stays ambiguous. The function sits
    // in `x` itself (`src/x/mod.shiba`): a file `src/x/helper.shiba` would
    // be a module `helper` under `x`, not a function.
    fs::write(
        dir.path().join("src/x/mod.shiba"),
        "pub fn helper() -> i32 {\n    1\n}\n",
    )
    .expect("x mod");
    fs::remove_file(dir.path().join("src/x/helper.shiba")).expect("x helper");
    fs::write(
        dir.path().join("src/main.shiba"),
        "use pkg::x::*\nuse pkg::y::*\n\nfn main() {\n    println!(\"{}\", helper())\n}\n",
    )
    .expect("main");
    let checked = shibac(dir.path(), &["check"]);
    assert_ne!(
        checked.code, 0,
        "two functions named `helper` stay ambiguous"
    );
    let shown = format!("{}{}", checked.stdout, checked.stderr);
    assert!(shown.contains("E0404"), "{shown}");
}

/// `--exact` names one test; a failing test's stdout is shown,
/// and `--show-output` shows a passing one's.
#[test]
fn test_filters_exactly_and_shows_output() {
    let dir = package(
        "fn main() {}\n\n#[test]\nfn fails() {\n    println(\"said-fail\")\n    assert_eq(1, 2)\n}\n\n#[test]\nfn passes() {\n    println(\"said-pass\")\n}\n\n#[test]\nfn passes_too() {}\n",
    );
    let all = shibac(dir.path(), &["test"]);
    assert_ne!(all.code, 0);
    assert!(
        all.stdout.contains("said-fail") && !all.stdout.contains("said-pass"),
        "{}",
        all.stdout
    );
    let exact = shibac(
        dir.path(),
        &["test", "--exact", "--show-output", "app::passes"],
    );
    assert_eq!(exact.code, 0, "{}{}", exact.stdout, exact.stderr);
    assert!(
        exact.stdout.contains("1 passed") && exact.stdout.contains("said-pass"),
        "{}",
        exact.stdout
    );
}

/// Several filters run the tests matching any of them (libtest's
/// `cargo test -- a b`); `--exact` applies to each; none matching is usage.
#[test]
fn test_takes_several_filters() {
    let dir = package(
        "fn main() {}\n\n#[test]\nfn alpha() {}\n\n#[test]\nfn beta() {}\n\n#[test]\nfn gamma() {}\n",
    );
    let count = |args: &[&str]| {
        let run = shibac(dir.path(), args);
        (run.code, run.stdout.contains("2 passed"), run.stderr)
    };
    assert_eq!(count(&["test", "alph", "gam"]), (0, true, String::new()));
    assert_eq!(
        count(&["test", "--exact", "app::alpha", "app::beta"]),
        (0, true, String::new())
    );
    let none = shibac(dir.path(), &["test", "--exact", "alph", "bet"]);
    assert_ne!(none.code, 0);
    assert!(
        none.stdout
            .contains("no test matches the filters `alph`, `bet`")
            || none
                .stderr
                .contains("no test matches the filters `alph`, `bet`"),
        "{}{}",
        none.stdout,
        none.stderr
    );
    let one = shibac(dir.path(), &["test", "nope"]);
    assert!(
        one.stdout.contains("no test matches the filter `nope`")
            || one.stderr.contains("no test matches the filter `nope`"),
        "{}{}",
        one.stdout,
        one.stderr
    );
}

/// `check` checks test code, `--no-tests` skips it and says so,
/// `--tests` is a no-op alias;
/// `--nocapture` is `--show-output`; a test re-spawns itself by name.
#[test]
fn check_tests_flag_nocapture_and_child_by_name() {
    let dir = package(
        "use std::process::Command;\n\nfn main() {}\n\n#[test]\nfn parent() {\n    let me = std::env::current_exe().unwrap().display().to_string()\n    let out = Command::new(me.as_str()).arg(\"child\").arg(\"--exact\").output().unwrap()\n    assert(String::from_utf8_lossy(&out.stdout).contains(\"from-child\"), \"child ran\")\n}\n\n#[test]\nfn child() {\n    let x = 3\n    assert_eq(x, 3, \"x is {x}\")\n    println(\"from-child\")\n}\n\n#[cfg(test)]\nfn broken() -> i32 {\n    \"no\"\n}\n",
    );
    let skipped = shibac(dir.path(), &["check", "--no-tests"]);
    assert_eq!(skipped.code, 0, "{}{}", skipped.stdout, skipped.stderr);
    assert!(
        skipped.stdout.contains("test code skipped"),
        "{}",
        skipped.stdout
    );
    let plain = shibac(dir.path(), &["check"]);
    assert_ne!(plain.code, 0, "{}", plain.stdout);
    let tests = shibac(dir.path(), &["check", "--tests"]);
    assert_ne!(tests.code, 0, "{}", tests.stdout);
    let fixed = fs::read_to_string(dir.path().join("src/main.shiba"))
        .expect("read")
        .replace("\"no\"", "1");
    fs::write(dir.path().join("src/main.shiba"), fixed).expect("write");
    let tests = shibac(dir.path(), &["check"]);
    assert_eq!(tests.code, 0, "{}{}", tests.stdout, tests.stderr);
    assert_eq!(tests.stdout, "checked app v0.1.0\n");
    let run = shibac(dir.path(), &["test", "--nocapture"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("from-child"), "{}", run.stdout);
}

/// A test calls the program's own `main`, under any name, attribute or
/// backend, and gets its result; so does the test of a `[[bin]]`.
#[test]
fn a_test_calls_the_programs_own_main() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("src/bin")).expect("mkdir");
    fs::write(
        dir.path().join("src/main.shiba"),
        "use pkg::main as start\n\nfn main() -> Result<(), String> {\n    println(\"in main\")\n    Err(\"bad\".to_string())\n}\n\n#[test]\nfn direct() {\n    assert(main() == Err(\"bad\".to_string()))\n}\n\n#[test]\nfn by_path() {\n    assert(pkg::main().is_err())\n}\n\n#[test]\nfn alias() {\n    let f: fn() -> Result<(), String> = main\n    assert(start() == f())\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn from_super() {\n        assert(super::main().is_err())\n    }\n}\n",
    )
    .expect("main");
    // A plain-named `main` must not clash with the C runtime's.
    fs::write(
        dir.path().join("src/bin/tool.shiba"),
        "#[unsafe_no_mangle]\nfn main() {\n    println(\"in tool\")\n}\n\n#[test]\nfn runs() {\n    main()\n}\n",
    )
    .expect("tool");
    let backends: &[&str] = if cfg!(feature = "llvm") {
        &["cranelift", "llvm"]
    } else {
        &["cranelift"]
    };
    for backend in backends {
        fs::write(
            dir.path().join("shiba.toml"),
            format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[[bin]]\nname = \"tool\"\npath = \"src/bin/tool.shiba\"\n\n[profile.debug]\nbackend = \"{backend}\"\n\n[profile.release]\nbackend = \"{backend}\"\n"),
        )
        .expect("manifest");
        for args in [
            &["test", "--show-output"][..],
            &["test", "--show-output", "--release"],
        ] {
            let run = shibac(dir.path(), args);
            let out = format!("{backend} {args:?}\n{}{}", run.stdout, run.stderr);
            assert_eq!(run.code, 0, "{out}");
            assert_eq!(run.stdout.matches(" ... ok").count(), 5, "{out}");
            assert_eq!(run.stdout.matches("in main\n").count(), 5, "{out}");
            assert_eq!(run.stdout.matches("in tool\n").count(), 1, "{out}");
        }
    }
    // The program itself still starts at `main` and reports its `Err`.
    let run = shibac(dir.path(), &["run"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.stdout, "in main\n");
    assert!(run.stderr.contains("Error: \"bad\""), "{}", run.stderr);
}

/// A doc test's `fn main` may return a `Result`: `?` works in it and an
/// `Err` fails it. The program's own `main` is another function.
#[test]
fn a_doc_tests_main_returns_a_result() {
    let dir = package(
        "/// One.\n///\n/// ```shiba\n/// fn main() -> Result<(), String> {\n///     let n = pkg::one()?\n///     assert(n == 1)\n///     Ok(())\n/// }\n/// ```\n///\n/// ```shiba\n/// fn main() -> Result<(), String> {\n///     Err(\"wrong\".to_string())\n/// }\n/// ```\npub fn one() -> Result<i64, String> {\n    Ok(1)\n}\n\nfn main() {\n    println(\"own\")\n}\n",
    );
    let run = shibac(dir.path(), &["test"]);
    let out = format!("{}{}", run.stdout, run.stderr);
    assert_ne!(run.code, 0, "{out}");
    assert!(out.contains("1 passed; 1 failed"), "{out}");
    assert!(out.contains("(line 11): Error: \"wrong\""), "{out}");
}

/// Only **parsing** is shared between `check`'s plain pass and its
/// `cfg(test)` one, so the ways the two configurations differ must still be
/// told apart. The first three programs are ones the **plain** pass rejects,
/// so they prove pass 1 is unaffected; the last two are ones only the
/// **`cfg(test)`** pass rejects, so pass 2 runs on a parse it took from the
/// cache and still reports its own program.
#[test]
fn a_cfg_test_item_is_still_invisible_to_the_plain_pass() {
    let cases: [(&str, &str, &str); 5] = [
        (
            "a cfg(test) fn",
            "fn main() {\n    let n = helper()\n    println(\"{n}\")\n}\n\n#[cfg(test)]\nfn helper() -> i32 {\n    1\n}\n",
            "E0409 at 2:13",
        ),
        (
            "a cfg(test) impl",
            "struct S {}\n\n#[cfg(test)]\nimpl S {\n    fn get(&self) -> i32 { 1 }\n}\n\nfn main() {\n    let s = S {}\n    println(\"{}\", s.get())\n}\n",
            "E0715 at 10:21",
        ),
        (
            "broken code under cfg(not(test))",
            "fn main() {\n    println(\"ok\")\n}\n\n#[cfg(not(test))]\nfn broken() -> i32 {\n    \"no\"\n}\n",
            "E0710 at 7:5",
        ),
        (
            // The plain pass is clean, so pass 2 takes a parse the cache
            // made — and `cfg(test)` keeps this item, so it is an error.
            "broken code under cfg(test) alone",
            "fn main() {\n    println(\"ok\")\n}\n\n#[cfg(test)]\nfn only_test() -> i32 {\n    \"no\"\n}\n",
            "E0710 at 7:5",
        ),
        (
            // Same shape from the other side: `cfg(not(test))` removes the
            // broken item from pass 2, so only the plain pass reports it.
            "a cfg(not(test)) error with a test in the file",
            "fn main() {\n    println(\"ok\")\n}\n\n#[cfg(not(test))]\nfn only_plain() -> i32 {\n    \"no\"\n}\n\n#[test]\nfn t() {\n    assert(1 == 1)\n}\n",
            "E0710 at 7:5",
        ),
    ];
    for (what, body, want) in cases {
        let dir = package(body);
        let checked = shibac_env(
            dir.path(),
            &["check", "--diag", "human"],
            &[("SHIBA_DAEMON", "0")],
        );
        assert_ne!(
            checked.code, 0,
            "{what}: {}{}",
            checked.stdout, checked.stderr
        );
        // Paths print with the system's separator.
        let text =
            format!("{}{}", checked.stdout, checked.stderr).replace(std::path::MAIN_SEPARATOR, "/");
        let (code, place) = want.split_once(" at ").expect("want");
        assert!(text.contains(code), "{what}: no {code} in:\n{text}");
        assert!(
            text.contains(&format!("src/main.shiba:{place}")),
            "{what}: not at {place} in:\n{text}"
        );
        // And the same program checked through a daemon says the same thing,
        // byte for byte: the two residents must not hand each other a parse
        // the other's configuration would have made differently.
        let own = OwnDaemon::new();
        let served = shibac_env(
            dir.path(),
            &["check", "--diag", "human"],
            &[("SHIBA_DAEMON", "1"), own.var()],
        );
        assert_eq!(served.code, checked.code, "{what}: served exit code");
        assert_eq!(served.stderr, checked.stderr, "{what}: served stderr");
        assert_eq!(served.stdout, checked.stdout, "{what}: served stdout");
    }
}

/// `env!`/`option_env!` read the variable at build time and a changed
/// value rebuilds; raw strings and a `\` line continuation work.
#[test]
fn env_and_option_env_are_build_inputs() {
    let dir = package(
        "fn main() {\n    let d = env!(\"SHIBA_T_ENV\")\n    let o = option_env!(\"SHIBA_T_NOPE\").unwrap_or(\"none\")\n    let r = r#\"a\\b \"q\"\"#\n    let c = \"one \\\n        two\"\n    println(\"{d} {o} {r} {c}\")\n}\n",
    );
    for value in ["one", "two"] {
        let run = shibac_env(dir.path(), &["run"], &[("SHIBA_T_ENV", value)]);
        assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
        assert_eq!(
            run.stdout.trim(),
            format!("{value} none a\\b \"q\" one two"),
            "{}",
            run.stderr
        );
    }
    let unset = shibac(dir.path(), &["check"]);
    assert_ne!(unset.code, 0);
    assert!(unset.stdout.contains("SHIBA_T_ENV"), "{}", unset.stdout);
}

/// A `*_tests.shiba` file is a `#[cfg(test)]` module.
#[test]
fn a_tests_file_is_compiled_only_for_tests() {
    let dir = package("fn main() {\n    println!(\"{}\", pkg::foo::one())\n}\n");
    fs::write(
        dir.path().join("src/foo.shiba"),
        "pub fn one() -> i32 {\n    1\n}\n\n#[cfg(test)]\npub fn vectors() -> i32 {\n    2\n}\n",
    )
    .expect("foo");
    fs::write(
        dir.path().join("src/foo_tests.shiba"),
        "use pkg::foo::vectors\n\nfn helper() -> i32 {\n    vectors() + 1\n}\n\n#[test]\nfn uses_helper() {\n    assert_eq(helper(), 3)\n}\n",
    )
    .expect("tests");
    for args in [&["check"][..], &["build"][..], &["check"][..]] {
        let run = shibac(dir.path(), args);
        assert_eq!(run.code, 0, "{args:?}: {}{}", run.stdout, run.stderr);
    }
    let tested = shibac(dir.path(), &["test"]);
    assert_eq!(tested.code, 0, "{}{}", tested.stdout, tested.stderr);
    assert!(tested.stdout.contains("uses_helper"), "{}", tested.stdout);
}

/// The harness calls the tests of a module or a test named by a keyword.
#[test]
fn a_test_below_a_keyword_runs() {
    let dir = package(
        "mod r#match {\n    #[test]\n    fn r#import() {\n        assert(true)\n    }\n}\n\nfn main() {}\n",
    );
    fs::write(
        dir.path().join("src/import.shiba"),
        "#[test]\nfn of_a_file() {\n    assert(true)\n}\n",
    )
    .expect("import");
    let tested = shibac(dir.path(), &["test"]);
    assert_eq!(tested.code, 0, "{}{}", tested.stdout, tested.stderr);
    for name in ["match::import", "import::of_a_file", "2 passed"] {
        assert!(tested.stdout.contains(name), "{name}: {}", tested.stdout);
    }
    let one = shibac(dir.path(), &["test", "import::of"]);
    assert!(one.stdout.contains("1 passed"), "{}", one.stdout);
}

/// Importing a `cfg(test)` item is no error outside tests; using it is.
#[test]
fn an_import_of_a_cfg_test_item_is_quiet_outside_tests() {
    let dir = package("fn main() {\n    println(\"{}\", pkg::x::one())\n}\n");
    fs::write(
        dir.path().join("src/x.shiba"),
        "pub fn one() -> i32 {\n    1\n}\n\n#[cfg(test)]\npub fn fixture() -> i32 {\n    5\n}\n",
    )
    .expect("x");
    fs::write(
        dir.path().join("src/y_tests.shiba"),
        "use pkg::x::fixture\n\n#[test]\nfn uses_fixture() {\n    assert_eq(fixture(), 5)\n}\n",
    )
    .expect("y");
    let checked = shibac(dir.path(), &["check"]);
    assert_eq!(checked.code, 0, "{}{}", checked.stdout, checked.stderr);
    let tested = shibac(dir.path(), &["test"]);
    assert_eq!(tested.code, 0, "{}{}", tested.stdout, tested.stderr);
    fs::write(
        dir.path().join("src/z.shiba"),
        "use pkg::x::fixture\n\npub fn z() -> i32 {\n    fixture()\n}\n",
    )
    .expect("z");
    let used = shibac(dir.path(), &["check"]);
    assert!(
        used.stdout.contains("E0409") || used.stderr.contains("E0409"),
        "{}{}",
        used.stdout,
        used.stderr
    );
}

#[test]
fn a_bin_without_path_follows_cargo() {
    let dir = package("fn main() {\n    println(\"own\")\n}\n");
    let manifest = dir.path().join("shiba.toml");
    let mut toml = fs::read_to_string(&manifest).expect("manifest");
    toml.push_str("\n[[bin]]\nname = \"tool\"\n");
    fs::write(&manifest, toml).expect("manifest");
    fs::create_dir_all(dir.path().join("src/bin/tool")).expect("mkdir");
    fs::write(
        dir.path().join("src/bin/tool/main.shiba"),
        "fn main() {\n    println(\"tool\")\n}\n",
    )
    .expect("tool");
    let ran = shibac(dir.path(), &["run", "--bin", "tool"]);
    assert_eq!(ran.code, 0, "{}{}", ran.stdout, ran.stderr);
    assert!(ran.stdout.contains("tool"), "{}", ran.stdout);
}

#[test]
fn fix_borrows_an_argument_where_a_reference_is_expected() {
    let dir = package(concat!(
        "fn total(v: &Vec<i32>) -> i32 {\n    v.iter().sum()\n}\n\n",
        "fn main() {\n    let v = vec![1, 2, 3]\n    println(\"{}\", total(v))\n}\n",
    ));
    let fixed = shibac(dir.path(), &["fix"]);
    assert_eq!(fixed.code, 0, "{}{}", fixed.stdout, fixed.stderr);
    let written = fs::read_to_string(dir.path().join("src/main.shiba")).expect("main");
    assert!(written.contains("total(&v)"), "{written}");
}

/// `fix` reaches a `*_tests.shiba` file, and an unrelated error in
/// another file does not stop the fix of one path.
#[test]
fn fix_reaches_a_test_file_and_ignores_an_unrelated_error() {
    let dir = package("fn main() {\n    println!(\"hi\")\n}\n");
    fs::write(
        dir.path().join("src/a.shiba"),
        "pub fn total(v: &Vec<i32>) -> i32 {\n    v.iter().sum()\n}\n",
    )
    .expect("a");
    let tests =
        "#[test]\nfn sums() {\n    let v = vec![1, 2, 3]\n    assert_eq(pkg::a::total(v), 6)\n}\n";
    fs::write(dir.path().join("src/a_tests.shiba"), tests).expect("tests");
    let fixed = shibac(dir.path(), &["fix"]);
    assert_eq!(fixed.code, 0, "{}{}", fixed.stdout, fixed.stderr);
    let written = fs::read_to_string(dir.path().join("src/a_tests.shiba")).expect("tests");
    assert!(written.contains("total(&v)"), "{written}");
    fs::write(dir.path().join("src/a_tests.shiba"), tests).expect("tests");
    fs::write(
        dir.path().join("src/b.shiba"),
        "fn broken() {\n    let n: i32 = 1\n    n()\n}\n",
    )
    .expect("b");
    let path_fixed = shibac(dir.path(), &["fix", "src/a_tests.shiba"]);
    assert_ne!(
        path_fixed.code, 0,
        "{}{}",
        path_fixed.stdout, path_fixed.stderr
    );
    let written = fs::read_to_string(dir.path().join("src/a_tests.shiba")).expect("tests");
    assert!(written.contains("total(&v)"), "{written}");
    let broken = fs::read_to_string(dir.path().join("src/b.shiba")).expect("b");
    assert!(broken.contains("n()"), "{broken}");
}

#[test]
fn fmt_takes_paths_and_rejects_one_outside_the_package() {
    let dir = package("fn main()  {\n   println(\"hi\")\n}\n");
    fs::write(
        dir.path().join("src/other.shiba"),
        "fn other()  {\n  return\n}\n",
    )
    .expect("other");
    let one = shibac(dir.path(), &["fmt", "src/main.shiba"]);
    assert_eq!(one.code, 0, "{}{}", one.stdout, one.stderr);
    assert_eq!((one.stdout.as_str(), one.stderr.as_str()), ("", ""));
    let rest = shibac(dir.path(), &["fmt", "--check"]);
    assert!(
        rest.stdout.contains("other.shiba") && !rest.stdout.contains("main.shiba"),
        "{}",
        rest.stdout
    );
    // Not `/tmp`: on Linux the package is below it.
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let elsewhere = elsewhere.path().to_str().expect("utf-8");
    let outside = shibac(dir.path(), &["fmt", elsewhere]);
    assert_ne!(outside.code, 0, "{}{}", outside.stdout, outside.stderr);
    assert!(format!("{}{}", outside.stdout, outside.stderr).contains("no source file"));
}

#[test]
fn run_takes_a_script_file_outside_a_package() {
    let dir = script("hello.shiba", "fn main() {\n    println(\"hi\")\n}\n");
    let run = shibac(dir.path(), &["run", "hello.shiba"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.stdout.trim(), "hi");
    // The build happens in a cache directory, never beside the script.
    let beside: Vec<String> = fs::read_dir(dir.path())
        .expect("read the directory")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(beside, vec!["hello.shiba".to_string()]);
}

#[test]
fn concurrent_runs_of_one_script_all_succeed() {
    let dir = script("race.shiba", "fn main() {\n    println(\"ok\")\n}\n");
    let runs: Vec<Run> = std::thread::scope(|scope| {
        let all: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| shibac(dir.path(), &["run", "race.shiba"])))
            .collect();
        all.into_iter()
            .map(|run| run.join().expect("join"))
            .collect()
    });
    for run in runs {
        assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
        assert_eq!(run.stdout.trim(), "ok");
    }
}

#[test]
fn run_a_script_returns_its_exit_code_and_takes_the_arguments_after_it() {
    let dir = script(
        "code.shiba",
        concat!(
            "use std::env\n",
            "use std::process\n",
            "\n",
            "fn main() {\n",
            "    let args = env::args()\n",
            "    println(\"{}\", args[1])\n",
            "    process::exit(3)\n",
            "    return\n",
            "}\n",
        ),
    );
    let run = shibac(dir.path(), &["run", "code.shiba", "--", "a", "b"]);
    assert_eq!(run.code, 3, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.stdout.trim(), "a");
}

#[test]
fn check_reports_a_script_error_at_the_script_path() {
    let dir = script("bad.shiba", "fn main() {\n    let x: i64 = \"no\"\n}\n");
    let run = shibac(dir.path(), &["--diag", "human", "check", "bad.shiba"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert!(run.stderr.contains("bad.shiba"), "{}", run.stderr);
    assert!(run.stderr.contains("E0710"), "{}", run.stderr);
}

#[test]
fn fmt_takes_a_script_file_outside_a_package() {
    let dir = script("messy.shiba", "fn main()  {\n   println(\"hi\")\n}\n");
    let checked = shibac(dir.path(), &["fmt", "--check", "messy.shiba"]);
    assert_eq!(checked.code, 1, "{}{}", checked.stdout, checked.stderr);
    assert!(checked.stdout.contains("messy.shiba"), "{}", checked.stdout);

    let formatted = shibac(dir.path(), &["fmt", "messy.shiba"]);
    assert_eq!(
        formatted.code, 0,
        "{}{}",
        formatted.stdout, formatted.stderr
    );
    let text = fs::read_to_string(dir.path().join("messy.shiba")).expect("read the script");
    assert_eq!(text, "fn main() {\n    println(\"hi\")\n}\n");
}

#[test]
fn run_still_passes_every_argument_to_a_package() {
    let dir = package(concat!(
        "use std::env\n",
        "\n",
        "fn main() {\n",
        "    let args = env::args()\n",
        "    println(\"{}\", args[1])\n",
        "    return\n",
        "}\n",
    ));
    let run = shibac(dir.path(), &["run", "--", "a", "b"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.stdout.trim(), "a");
}

#[test]
fn fix_repairs_a_missing_return_and_a_missing_arm() {
    let dir = package(concat!(
        "enum Colour {\n",
        "    Red\n",
        "    Green\n",
        "    Blue\n",
        "}\n",
        "\n",
        "fn rank(colour: Colour) -> i32 {\n",
        "    match colour {\n",
        "        Colour::Red => { 0 }\n",
        "        Colour::Green => { 1 }\n",
        "    }\n",
        "}\n",
        "\n",
        "fn main() {\n",
        "    return\n",
        "}\n",
    ));
    let broken = shibac(dir.path(), &["check", "--json", "--canonical"]);
    assert_eq!(broken.code, 1, "{}{}", broken.stdout, broken.stderr);
    let codes: Vec<String> = envelope(&broken)["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|diag| diag["code"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(codes.contains(&"W0006".to_string()), "{codes:?}");
    assert!(codes.contains(&"E0330".to_string()), "{codes:?}");

    let fixed = shibac(dir.path(), &["fix"]);
    assert_eq!(fixed.code, 0, "{}{}", fixed.stdout, fixed.stderr);
    let after = shibac(dir.path(), &["check"]);
    assert_eq!(after.code, 0, "{}{}", after.stdout, after.stderr);
}

#[test]
fn api_prints_one_signature_per_line() {
    let dir = package(concat!(
        "pub struct Regex\n",
        "\n",
        "pub fn new(pattern: &str) -> i32 {\n",
        "    return 1\n",
        "}\n",
        "\n",
        "impl Regex {\n",
        "    pub fn is_match(&self, text: &str) -> i32 {\n",
        "        return 1\n",
        "    }\n",
        "}\n",
    ));
    let run = shibac(dir.path(), &["api"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let lines: Vec<&str> = run.stdout.lines().collect();
    assert_eq!(
        lines,
        vec![
            "pub struct Regex",
            "pub fn new(pattern: &str) -> i32",
            "pub fn Regex::is_match(&self, text: &str) -> i32",
        ]
    );
}

#[test]
fn api_answers_for_std_with_no_manifest() {
    // `std` ships with the toolchain, so its surface is readable from
    // anywhere; `std::<module>` prints that module and nothing else.
    let dir = tempfile::tempdir().expect("tempdir");
    let run = shibac(dir.path(), &["api", "std::fs"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains("pub fn read_to_string"),
        "{}",
        run.stdout
    );
    assert!(!run.stdout.contains("pub fn stdout"), "{}", run.stdout);
    let whole = shibac(dir.path(), &["api", "std"]);
    assert_eq!(whole.code, 0, "{}{}", whole.stdout, whole.stderr);
    assert!(
        whole.stdout.lines().count() > run.stdout.lines().count(),
        "`api std` is not wider than `api std::fs`"
    );
}

#[test]
fn fix_creates_the_missing_mod_file() {
    // E0403 carries a `create` fix, so a nested directory with no `mod.shiba`
    // is one `shibac fix` away from building.
    let dir = package("fn main() {\n    println(\"{}\", pkg::sys::fs::seven())\n}\n");
    let nested = dir.path().join("src").join("sys");
    fs::create_dir_all(&nested).expect("src/sys");
    fs::write(
        nested.join("fs.shiba"),
        "pub fn seven() -> i64 {\n    7\n}\n",
    )
    .expect("fs");
    let check = shibac(dir.path(), &["check"]);
    assert_ne!(check.code, 0, "{}{}", check.stdout, check.stderr);
    assert!(check.stdout.contains("E0403"), "{}", check.stdout);
    let fixed = shibac(dir.path(), &["fix"]);
    assert_eq!(fixed.code, 0, "{}{}", fixed.stdout, fixed.stderr);
    let created =
        fs::read_to_string(nested.join("mod.shiba")).expect("`fix` did not create mod.shiba");
    assert!(created.contains("pub use pkg::sys::fs"), "{created}");
    let run = shibac(dir.path(), &["run"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains('7'), "{}", run.stdout);
}

#[test]
fn explain_prints_the_page() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = shibac(dir.path(), &["explain", "E0330"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("E0330"), "{}", run.stdout);
    assert!(run.stdout.contains("match"), "{}", run.stdout);

    let unknown = shibac(dir.path(), &["explain", "E9999"]);
    assert_eq!(unknown.code, 2, "{}{}", unknown.stdout, unknown.stderr);
}

#[test]
fn test_reports_pass_and_ignore() {
    let dir = package(concat!(
        "#[test]\n",
        "fn adds() {\n",
        "    assert(2 + 2 == 4, \"adds\")\n",
        "}\n",
        "\n",
        "#[test]\n",
        "#[ignore(reason = \"not yet\")]\n",
        "fn skipped() {\n",
        "    assert(false, \"skipped\")\n",
        "}\n",
        "\n",
        "fn main() {\n",
        "    return\n",
        "}\n",
    ));
    let run = shibac(dir.path(), &["test", "--json"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let records = envelope(&run)["data"]["events"]
        .as_array()
        .expect("events")
        .clone();
    assert_eq!(records.len(), 3, "{}", run.stdout);
    // The same records stream on stderr.
    assert_eq!(run.stderr.lines().count(), 3, "{}", run.stderr);
    assert_eq!(records[0]["name"], "app::adds");
    assert_eq!(records[0]["status"], "running");
    assert_eq!(records[1]["name"], "app::adds");
    assert_eq!(records[1]["status"], "pass");
    assert_eq!(records[2]["name"], "app::skipped");
    assert_eq!(records[2]["status"], "ignored");

    let human = shibac(dir.path(), &["test"]);
    assert_eq!(human.code, 0, "{}{}", human.stdout, human.stderr);
    assert!(
        human.stdout.contains("test app::adds ... ok"),
        "{}",
        human.stdout
    );
    assert!(
        human.stdout.contains("1 passed; 0 failed; 1 ignored"),
        "{}",
        human.stdout
    );
}

/// `--ignored` runs only the ignored tests, `--include-ignored` all of
/// them, and an ignored test's reason is printed, as libtest does.
#[test]
fn test_runs_ignored_tests_on_request() {
    let dir = package(concat!(
        "#[test]\n",
        "fn plain() {}\n",
        "\n",
        "#[test]\n",
        "#[ignore = \"needs the network\"]\n",
        "fn eq_reason() {}\n",
        "\n",
        "#[test]\n",
        "#[ignore(reason = \"slow\")]\n",
        "fn arg_reason() {}\n",
        "\n",
        "fn main() {\n",
        "    return\n",
        "}\n",
    ));
    let run = shibac(dir.path(), &["test"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    for line in [
        "test app::eq_reason ... ignored, needs the network",
        "test app::arg_reason ... ignored, slow",
        "1 passed; 0 failed; 2 ignored",
    ] {
        assert!(run.stdout.contains(line), "{line}: {}", run.stdout);
    }
    let only = shibac(dir.path(), &["test", "--ignored"]);
    assert_eq!(only.code, 0, "{}{}", only.stdout, only.stderr);
    assert!(!only.stdout.contains("app::plain"), "{}", only.stdout);
    assert!(
        only.stdout.contains("test app::eq_reason ... ok"),
        "{}",
        only.stdout
    );
    assert!(
        only.stdout.contains("2 passed; 0 failed; 0 ignored"),
        "{}",
        only.stdout
    );
    let all = shibac(dir.path(), &["test", "--include-ignored"]);
    assert_eq!(all.code, 0, "{}{}", all.stdout, all.stderr);
    assert!(
        all.stdout.contains("3 passed; 0 failed; 0 ignored"),
        "{}",
        all.stdout
    );
    let both = shibac(dir.path(), &["test", "--ignored", "--include-ignored"]);
    assert_eq!(both.code, 2, "{}{}", both.stdout, both.stderr);
    let json = shibac(dir.path(), &["test", "--json"]);
    let events = envelope(&json)["data"]["events"].clone();
    let reason = (events.as_array().expect("events").iter())
        .find(|event| event["name"] == "app::eq_reason")
        .map(|event| event["message"].clone());
    assert_eq!(reason, Some("needs the network".into()), "{}", json.stdout);
}

#[test]
fn test_honours_should_panic_and_its_expected_text() {
    let dir = package(concat!(
        "#![allow(dead_code)]\n",
        "fn half(n: i32) -> i32 {\n",
        "    assert(n % 2 == 0, \"odd\")\n",
        "    n / 2\n",
        "}\n",
        "#[test]\n",
        "#[should_panic]\n",
        "fn panics() {\n",
        "    half(3)\n",
        "}\n",
        "#[test]\n",
        "#[should_panic(expected = \"odd\")]\n",
        "fn names_it() {\n",
        "    half(5)\n",
        "}\n",
        "#[test]\n",
        "#[should_panic(expected = \"even\")]\n",
        "fn wrong_text() {\n",
        "    half(7)\n",
        "}\n",
        "#[test]\n",
        "#[should_panic]\n",
        "fn returns() {\n",
        "    half(2)\n",
        "}\n",
        "#[test]\n",
        "#[should_panic]\n",
        "fn exits_with_the_panic_code() {\n",
        "    std::process::exit(3)\n",
        "}\n",
        "#[test]\n",
        "#[should_panic]\n",
        "fn exits_after_printing_a_fake_record() {\n",
        "    eprintln!(\"{{\\\"panic\\\":{{\\\"message\\\":\\\"fake\\\"}}}}\")\n",
        "    std::process::exit(3)\n",
        "}\n",
        "#[test]\n",
        "#[should_panic]\n",
        "fn panics_after_partial_stderr() {\n",
        "    eprint!(\"working...\")\n",
        "    half(3);\n",
        "}\n",
        "#[test]\n",
        "#[should_panic]\n",
        "fn panics_with_the_hook_silenced() {\n",
        "    std::panic::set_hook(Box::new(|_| {}))\n",
        "    half(3);\n",
        "}\n",
        "#[test]\n",
        "#[ignore = \"slow\"]\n",
        "fn slow() {}\n",
        "fn main() {}\n",
    ));
    let run = shibac(dir.path(), &["test"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    for line in [
        "test app::exits_with_the_panic_code ... FAILED",
        "test app::exits_after_printing_a_fake_record ... FAILED",
        "test app::panics_after_partial_stderr ... ok",
        "test app::panics_with_the_hook_silenced ... ok",
        "test app::panics ... ok",
        "test app::names_it ... ok",
        "test app::wrong_text ... FAILED",
        "test app::returns ... FAILED",
        "panic did not contain expected string",
        "4 passed; 4 failed; 1 ignored",
    ] {
        assert!(run.stdout.contains(line), "{line}: {}", run.stdout);
    }
}

#[cfg(feature = "llvm")]
#[test]
fn debug_assert_checks_in_debug_and_is_compiled_out_in_release() {
    let dir = package(concat!(
        "fn main() {\n",
        "    let n = 7\n",
        "    debug_assert!(n % 2 == 0, \"odd: {}\", n)\n",
        "    debug_assert_eq!(n, 8)\n",
        "    println(\"done\")\n",
        "}\n",
    ));
    let debug = shibac(dir.path(), &["run"]);
    assert_ne!(debug.code, 0, "{}{}", debug.stdout, debug.stderr);
    assert!(debug.stderr.contains("odd: 7"), "{}", debug.stderr);
    let release = shibac(dir.path(), &["run", "--release"]);
    assert_eq!(release.code, 0, "{}{}", release.stdout, release.stderr);
    assert!(release.stdout.contains("done"), "{}", release.stdout);
}

#[cfg(feature = "llvm")]
#[test]
fn bench_reports_one_record_per_benchmark() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/bench");
    let run = shibac(&root, &["bench", "--json"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let value = envelope(&run);
    assert_eq!(value["data"]["passed"], 2, "{}", run.stdout);
    let events = value["data"]["events"].as_array().expect("events").clone();
    // One record per benchmark, with no `running` line: the measurement is
    // the only thing worth reporting.
    assert_eq!(events.len(), 2, "{}", run.stdout);
    assert_eq!(events[0]["name"], "bench::adding");
    assert_eq!(events[0]["status"], "pass");
    assert_eq!(events[1]["name"], "bench::boxing");
    for event in &events {
        let ns = event["ns_per_iter"].as_f64().expect("ns_per_iter");
        assert!(ns > 0.0, "{event}");
        assert!(event["deviation"].as_f64().is_some(), "{event}");
    }

    let human = shibac(&root, &["bench"]);
    assert_eq!(human.code, 0, "{}{}", human.stdout, human.stderr);
    assert!(
        human.stdout.contains("bench bench::adding ... "),
        "{}",
        human.stdout
    );
    assert!(human.stdout.contains("ns/iter"), "{}", human.stdout);
}

#[test]
fn bench_compares_with_a_saved_run() {
    let bench = |push: &str| {
        format!(
            "#[bench]\nfn filling(b: &mut Bencher) {{\n    b.iter(fn() -> usize {{\n        \
             let mut list: Vec<u64> = Vec::new()\n        for i in 0..black_box({push}) {{\n\
             list.push(i)\n        }}\n        list.len()\n    }})\n}}\n\nfn main() {{\n}}\n"
        )
    };
    let dir = package(&bench("100"));
    let root = dir.path();
    let manifest = root.join("shiba.toml");
    let mut text = std::fs::read_to_string(&manifest).expect("the manifest");
    text.push_str("\n[profile.release]\nbackend = \"cranelift\"\n");
    std::fs::write(&manifest, text).expect("write");
    let main = root.join("src/main.shiba");

    let none = shibac(root, &["bench", "--compare", "old"]);
    assert_eq!(none.code, 2, "{}{}", none.stdout, none.stderr);
    let outside = shibac(root, &["bench", "--save", "../old"]);
    assert_eq!(outside.code, 2, "{}{}", outside.stdout, outside.stderr);

    let saved = shibac(root, &["bench", "--save", "old", "--json"]);
    assert_eq!(saved.code, 0, "{}{}", saved.stdout, saved.stderr);
    let event = envelope(&saved)["data"]["events"][0].clone();
    assert!(
        event["allocations_per_iter"].as_f64() >= Some(1.0),
        "{event}"
    );
    // Not every machine counts them.
    if let Some(count) = event["instructions_per_iter"].as_f64() {
        assert!(count > 100.0, "{event}");
    }

    // Time decides on Windows, so the limit is far off.
    let same = ["bench", "--compare", "old", "--limit", "900"];
    let again = shibac(root, &same);
    assert_eq!(again.code, 0, "{}{}", again.stdout, again.stderr);

    // Each run that is too slow fails, also one that is to become the baseline.
    std::fs::write(&main, bench("100000")).expect("write");
    for _ in 0..2 {
        let args = ["bench", "--compare", "old", "--save", "old", "--json"];
        let slower = shibac(root, &args);
        assert_eq!(slower.code, 1, "{}{}", slower.stdout, slower.stderr);
        let row = envelope(&slower)["data"]["comparison"][0].clone();
        assert_eq!(row["allocations"]["over"], true, "{row}");
        assert!(envelope(&slower)["data"]["saved"].is_null());
    }

    let kept = root.join("target/bench/app/old.json");
    let text = std::fs::read_to_string(&kept).expect("the baseline");
    let other = |from: &str, to: &str| {
        assert!(text.contains(from), "{text}");
        std::fs::write(&kept, text.replace(from, to)).expect("write");
    };
    other("\"shibac\": \"", "\"shibac\": \"9");
    let compiler = shibac(root, &["bench", "--compare", "old"]);
    assert_eq!(compiler.code, 2, "{}{}", compiler.stdout, compiler.stderr);
    let across = ["bench", "--compare", "old", "--across-compilers"];
    let allowed = shibac(root, &across);
    assert_eq!(allowed.code, 1, "{}{}", allowed.stdout, allowed.stderr);
    other("\"cpu\": \"", "\"cpu\": \"other ");
    let cpu = shibac(root, &across);
    assert_eq!(cpu.code, 2, "{}{}", cpu.stdout, cpu.stderr);
}

/// A comparison fails when it could not compare every benchmark, and says which.
#[test]
fn bench_says_what_it_could_not_compare() {
    let bench = |name: &str, body: &str| {
        format!("#[bench]\nfn {name}(b: &mut Bencher) {{\n    b.iter(fn() {{ {body} }})\n}}\n\n")
    };
    let one = bench("one", "black_box(1)");
    let dir = package(&format!(
        "{one}{}fn main() {{}}\n",
        bench("two", "black_box(2)")
    ));
    let root = dir.path();
    let manifest = root.join("shiba.toml");
    let mut text = std::fs::read_to_string(&manifest).expect("the manifest");
    text.push_str("\n[profile.release]\nbackend = \"cranelift\"\n");
    std::fs::write(&manifest, &text).expect("write");
    let main = root.join("src/main.shiba");
    let run = |args: &[&str], code: i32| {
        let run = shibac(root, args);
        assert_eq!(run.code, code, "{args:?}: {}{}", run.stdout, run.stderr);
        run
    };
    let same = ["bench", "--compare", "old", "--limit", "900"];
    run(&["bench", "--save", "old"], 0);
    run(&same, 0);

    // `two` has another name now.
    let renamed = bench("other", "black_box(2)");
    std::fs::write(&main, format!("{one}{renamed}fn main() {{}}\n")).expect("write");
    let found = run(&same, 1).stdout;
    assert!(found.contains("two: in the baseline"), "{found}");
    assert!(found.contains("other: not in the baseline"), "{found}");
    run(&["bench", "one", "--compare", "old", "--limit", "900"], 0);
    // A run of one benchmark is added to the baseline.
    run(&["bench", "other", "--save", "old"], 0);
    let found = run(&same, 1).stdout;
    assert!(!found.contains("other: not in"), "{found}");
    assert!(found.contains("two: in the baseline"), "{found}");
    run(&["bench", "nothing", "--save", "old"], 2);

    // Work that grows costs less for each iteration the more there are, in each `iter`.
    let grows = "#[bench]\nfn grows(b: &mut Bencher) {\n    let mut slow = Vec::new()\n    \
        b.iter(fn() { std::thread::sleep(Duration::from_millis(15)); slow.push(Box::new(1)) })\n    \
        let mut all = Vec::new()\n    \
        b.iter(fn() { all.push(1); all.iter().sum::<i64>() })\n}\n";
    std::fs::write(&main, format!("{grows}fn main() {{}}\n")).expect("write");
    let grown = root.join("target/bench/app/grown.json");
    run(&["bench", "--save", "grown"], 0);
    let before = std::fs::read_to_string(&grown).expect("the baseline");
    let saved: serde_json::Value = serde_json::from_str(&before).expect("json");
    let cost = &saved["benches"]["app::grows"];
    for key in ["batches", "counted"] {
        assert_eq!(cost[key].as_array().map(Vec::len), Some(2), "{cost}");
    }
    run(&["bench", "--compare", "grown"], 0);
    run(&["bench", "--compare", "grown", "--features", "none"], 2);

    // Nothing to save leaves the baseline.
    std::fs::write(&main, "fn main() {}\n").expect("write");
    let empty = run(&["bench", "--save", "grown"], 1);
    assert!(empty.stdout.contains("nothing saved"), "{}", empty.stdout);
    let kept = std::fs::read_to_string(&grown).expect("the baseline");
    assert_eq!(kept, before);

    // A run that fails only while it counts.
    let fails = "if std::env::var(\"SHIBA_BENCH_ALLOCATIONS\").is_ok() { panic(\"counting\") }";
    std::fs::write(&main, format!("{}fn main() {{}}\n", bench("one", fails))).expect("write");
    let found = run(&["bench", "one", "--compare", "old"], 1).stdout;
    assert!(found.contains("counts allocations"), "{found}");

    let other = text.replace("\"cranelift\"", "\"cranelift\"\noverflow-checks = false");
    std::fs::write(&manifest, other).expect("write");
    let found = run(&same, 2);
    let said = format!("{}{}", found.stdout, found.stderr);
    assert!(said.contains("overflow checks"), "{said}");
}

/// A saved run and those compared with it hash with one seed, count every `iter`, and are
/// measured again when the machine stood still.
#[test]
fn bench_measures_the_same_work_again() {
    let dir = package("fn main() {}\n");
    let root = dir.path();
    let manifest = root.join("shiba.toml");
    let mut text = std::fs::read_to_string(&manifest).expect("the manifest");
    text.push_str("\n[profile.release]\nbackend = \"cranelift\"\n");
    std::fs::write(&manifest, &text).expect("write");
    let write = |text: &str| {
        std::fs::write(
            root.join("src/main.shiba"),
            format!("{text}\nfn main() {{}}\n"),
        )
        .expect("write");
    };
    let bench = |args: &[&str], seed: &str, code: i32| {
        let args = [&["bench"], args].concat();
        let run = shibac_env(root, &args, &[("SHIBA_HASH_SEED", seed)]);
        assert_eq!(run.code, code, "{args:?}: {}{}", run.stdout, run.stderr);
        format!("{}{}", run.stdout, run.stderr)
    };
    let kept = |name: &str| root.join(format!("target/bench/app/{name}.json"));
    let seeded = |seed: &str| {
        format!(
            "#[bench]\nfn seeded(b: &mut Bencher) {{\n    \
             assert_eq(std::env::var(\"SHIBA_HASH_SEED\").unwrap(), \"{seed}\")\n    \
             b.iter(fn() {{ Box::new(1) }})\n}}\n"
        )
    };
    let twice = |first: usize| {
        format!(
            "#[bench]\nfn twice(b: &mut Bencher) {{\n    \
             b.iter(fn() {{ for i in 0..{first} {{ black_box(Box::new(i)) }} }})\n    \
             b.iter(fn() {{ Box::new(1) }})\n}}\n"
        )
    };
    // Only the first iterations allocate, so a run that gives up early allocates more often.
    let stalls = "#[bench]\nfn stalls(b: &mut Bencher) {\n    \
         let stall = std::env::var(\"SHIBA_BENCH_ALLOCATIONS\").is_ok() \
         && std::fs::remove_file(\"stall\").is_ok()\n    \
         let mut done = 0\n    \
         b.iter(fn() {\n        done += 1\n        \
         if done < 4 { for i in 0..100 { black_box(Box::new(i)) } }\n        \
         if stall && done == 6 { std::thread::sleep(Duration::from_secs(6)) }\n    })\n}\n";
    let nothing = "#[bench]\nfn nothing(b: &mut Bencher) {\n}\n";
    let runs = "#[cfg(unix)]\n#[bench]\nfn runs(b: &mut Bencher) {\n    \
         b.iter(fn() { std::process::Command::new(\"true\").status().unwrap() })\n}\n\n\
         #[cfg(unix)]\n#[bench]\nfn beside(b: &mut Bencher) {\n    \
         let mut other = std::process::Command::new(\"sleep\").arg(\"60\").spawn().unwrap()\n    \
         b.iter(fn() { Box::new(1) })\n    \
         other.kill().unwrap()\n    other.wait().unwrap()\n}\n";
    let inside = "#[bench]\nfn inside(b: &mut Bencher) {\n    \
         b.iter(fn() { std::test::bench(fn() { 1 }) })\n}\n";
    let rest = format!("{stalls}{nothing}{runs}{inside}{}", seeded("1"));

    write(&format!("{}{rest}", twice(1)));
    bench(&["--save", "old"], "", 0);
    write(&format!("{}{rest}", twice(5)));
    std::fs::write(root.join("stall"), "").expect("write");
    // Time decides on Windows, so the limit is far off.
    let args = ["bench", "--compare", "old", "--limit", "150", "--json"];
    let run = shibac_env(root, &args, &[("SHIBA_HASH_SEED", "")]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert!(!root.join("stall").exists());
    let data = envelope(&run)["data"].clone();
    let row = |name: &str| {
        let name = format!("app::{name}");
        (data["comparison"].as_array().expect("rows").iter())
            .find(|row| row["name"] == name.as_str())
            .cloned()
            .expect("a row")
    };
    let counts = serde_json::json!({ "old": 2.0, "new": 6.0, "over": true });
    assert_eq!(row("twice")["allocations"], counts);
    assert_eq!(row("stalls")["allocations"]["over"], false, "{data}");
    let missing = data["not_compared"].to_string();
    assert!(
        missing.contains("nothing: it never calls `iter`"),
        "{missing}"
    );
    assert!(
        missing.contains("inside: it measures inside `iter`"),
        "{missing}"
    );
    for whole in ["twice", "stalls", "seeded"] {
        assert!(!missing.contains(whole), "{missing}");
    }
    // A virtual machine may count nothing at all.
    let saved = std::fs::read_to_string(kept("old")).expect("the baseline");
    let is_uncounted = missing.contains("runs other programs");
    assert_eq!(is_uncounted, saved.contains("ran_programs"), "{missing}");
    for name in ["app::runs", "app::beside"] {
        assert_eq!(is_uncounted, missing.contains(name), "{missing}");
    }
    assert!(cfg!(target_os = "macos") || !is_uncounted, "{missing}");

    assert!(bench(&["--compare", "old"], "7", 2).contains("hash seed 1"));
    assert!(bench(&["--compare", "old"], "\u{1}", 2).contains("control character"));
    let lies = "#[bench]\nfn bad_lies(b: &mut Bencher) {\n    b.iter(fn() { 1 })\n    \
                println(\"\\u{1}shiba-test-done-1 1.0 1.0 1.0 1.0 0 0 0 [1]\")\n    panic(\"later\")\n}\n";
    let fails = "#[bench]\nfn bad_fails(b: &mut Bencher) -> Result<(), String> {\n    \
                 b.iter(fn() { 1 })\n    Err(String::from(\"not good\"))\n}\n";
    write(&format!("{}{lies}{fails}", seeded("7")));
    let failed = bench(&["bad_"], "", 1);
    assert!(failed.contains("later"), "{failed}");
    assert!(failed.contains("not good"), "{failed}");
    bench(&["seeded", "--save", "seven"], "7", 0);
    bench(&["seeded", "--compare", "seven", "--limit", "900"], "", 0);
    let both = bench(&["seeded", "--compare", "old", "--save", "seven"], "", 2);
    assert!(both.contains("hash seed 7"), "{both}");

    // Refused before anything is measured.
    assert!(bench(&["--compare", "old", "--limit", "inf"], "", 2).contains("percentage"));
    assert!(bench(&["--save", &"a".repeat(201)], "", 2).contains("200 characters"));
    let saved = std::fs::read_to_string(kept("old")).expect("the baseline");
    let shown = saved.replace("\"app::", "\"\\u001b[31mapp::");
    assert_ne!(saved, shown);
    std::fs::write(kept("shown"), shown).expect("write");
    assert!(bench(&["--compare", "shown"], "", 2).contains("not a baseline"));
    std::fs::create_dir(kept("folder")).expect("a folder");
    assert!(bench(&["--compare", "folder"], "", 2).contains("not a file"));
}

/// What a shared library exports. A PE library lists its exports in the
/// export table, which `nm` does not read.
fn shared_exports(shared: &Path) -> String {
    let symbols = if cfg!(windows) {
        crate::binary_tool("objdump").arg("-p").arg(shared).output()
    } else {
        crate::nm().arg("-gU").arg(shared).output()
    }
    .expect("nm");
    String::from_utf8_lossy(&symbols.stdout).into_owned()
}

/// A program that starts with a closed standard descriptor has `/dev/null` there: a file it
/// opens does not take the number, and what it prints does not go into that file.
#[cfg(unix)]
#[test]
fn a_closed_standard_descriptor_is_not_given_to_a_file() {
    let dir = package(concat!(
        "use std::fs::File\n",
        "use std::io::{Read, Write}\n",
        "use std::os::fd::AsRawFd\n\n",
        "fn main() {\n",
        "    let mut file = File::create(\"file.txt\").unwrap()\n",
        "    file.write_all(b\"file\").unwrap()\n",
        "    println(\"lost\")\n",
        "    eprintln(\"lost\")\n",
        "    let mut input = String::new()\n",
        "    std::io::stdin().read_to_string(&mut input).unwrap()\n",
        "    std::process::exit(if file.as_raw_fd() > 2 && input.is_empty() { 7 } else { 1 })\n",
        "}\n",
    ));
    for release in [&["build"][..], &["build", "--release"]] {
        // `--release` needs LLVM.
        if release.len() > 1 && !cfg!(feature = "llvm") {
            continue;
        }
        let built = shibac(dir.path(), release);
        assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
        let out = if release.len() > 1 {
            "release"
        } else {
            "debug"
        };
        for closed in ["<&- >&- 2>&-", "<&-", "</dev/null >&-", "</dev/null 2>&-"] {
            let run = format!("exec target/shiba/{out}/app {closed}");
            let ran = Command::new("sh")
                .args(["-c", &run])
                .current_dir(dir.path())
                .status()
                .expect("start it");
            assert_eq!(ran.code(), Some(7), "{run}");
            let file = fs::read_to_string(dir.path().join("file.txt")).expect("the file");
            assert_eq!(file, "file", "{run}");
        }
    }
}

/// A Windows DLL exports only what its link lists; an `#[unsafe_no_mangle]`
/// function (Rust's `#[no_mangle]`) must be there though nothing calls it.
#[test]
fn a_cdylib_exports_every_plain_named_function() {
    let dir = package(concat!(
        "#[export(name = \"app_add\")]\n",
        "pub extern \"c\" fn add(a: i32, b: i32) -> i32 {\n",
        "    return a + b\n",
        "}\n",
        "\n",
        "#[unsafe_no_mangle]\n",
        "pub extern \"c\" fn app_plain(a: i32) -> i32 {\n",
        "    #[unsafe_no_mangle]\n",
        "    static APP_TWO: i32 = 2\n",
        "    #[unsafe_no_mangle]\n",
        "    extern \"c\" fn app_inner() -> i32 {\n",
        "        APP_TWO\n",
        "    }\n",
        "    return a * app_inner()\n",
        "}\n",
        "\n",
        "fn main() {\n",
        "    return\n",
        "}\n",
    ));
    let built = shibac(dir.path(), &["build", "--lib-type", "cdylib"]);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let shared = dir
        .path()
        .join("target/shiba/debug")
        .join(if cfg!(windows) {
            "app.dll"
        } else if cfg!(target_os = "macos") {
            "libapp.dylib"
        } else {
            "libapp.so"
        });
    let text = shared_exports(&shared);
    assert!(text.contains("app_add"), "{text}");
    assert!(text.contains("app_plain"), "{text}");
    assert!(text.contains("app_inner"), "{text}");
    // `nm` lists a static too; a DLL's export table does not hold one yet.
    if cfg!(unix) {
        assert!(text.contains("APP_TWO"), "{text}");
    }
}

/// A shared library may take the address of a function with a plain name, its own or the one
/// `catch_unwind` passes to the runtime. It is the address the C program sees, also in one
/// that is not position independent.
#[cfg(unix)]
#[test]
fn a_cdylib_takes_the_address_of_a_plain_named_function() {
    let caught = r#"use std::panic

#[unsafe_no_mangle]
pub extern "c" fn app_check(_given: usize) -> i32 {
    panic::catch_unwind(fn() { println("ran") }).is_ok() as i32
}

#[unsafe_no_mangle]
pub extern "c" fn app_shown(x: i32) -> i32 {
    x + 2
}
"#;
    let own = r#"extern "c" fn helper(x: i32) -> i32 {
    x + 1
}

#[unsafe_no_mangle]
pub extern "c" fn app_shown(x: i32) -> i32 {
    x + 2
}

#[unsafe_no_mangle]
pub extern "c" fn app_check(given: usize) -> i32 {
    let hidden: fn(i32) -> i32 = helper
    let shown: fn(i32) -> i32 = app_shown
    (hidden(1) == 2 && shown(1) == 3 && shown as usize == given) as i32
}
"#;
    let c = "#include <stddef.h>\nint app_shown(int);\nint app_check(size_t);\nint main(void) {\n  return app_check((size_t)app_shown) == 1 ? 0 : 1;\n}\n";
    let library = if cfg!(target_os = "macos") {
        "libapp.dylib"
    } else {
        "libapp.so"
    };
    let programs: &[&[&str]] = if cfg!(target_os = "linux") {
        &[&["-fPIE", "-pie"], &["-fno-pie", "-no-pie"]]
    } else {
        &[&[]]
    };
    for source in [caught, own] {
        let dir = package("");
        fs::remove_file(dir.path().join("src/main.shiba")).expect("no main");
        fs::write(dir.path().join("src/lib.shiba"), source).expect("lib");
        fs::write(dir.path().join("main.c"), c).expect("c");
        let built = shibac(dir.path(), &["build", "--lib-type", "cdylib"]);
        assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
        let shared = dir.path().join("target/shiba/debug").join(library);
        for flags in programs {
            let linked = Command::new("cc")
                .current_dir(dir.path())
                .args(*flags)
                .arg("main.c")
                .arg(&shared)
                .args(["-o", "main.exe"])
                .output()
                .expect("a C compiler");
            let said = String::from_utf8_lossy(&linked.stderr);
            assert!(linked.status.success(), "{said}");
            let ran = Command::new(dir.path().join("main.exe"))
                .output()
                .expect("run");
            assert!(ran.status.success(), "{flags:?}: {ran:?}\n{source}");
        }
    }
}

/// A C program reads and writes a library's plain-named statics, and calls a function whose
/// exported name starts as a mangled one does. A static without a name of its own stays inside
/// a debug library.
#[cfg(unix)]
#[test]
fn a_library_exports_its_plain_named_statics() {
    let source = r#"mod inner

#[unsafe_no_mangle]
pub static APP_FIXED: i32 = 41

#[unsafe_no_mangle]
pub static mut APP_COUNT: i32 = 1

pub static OWN: i32 = 1000

#[export(name = "_Sodd")]
pub extern "c" fn odd() -> i32 {
    7
}

#[unsafe_no_mangle]
pub extern "c" fn app_sum() -> i32 {
    unsafe {
        APP_COUNT += 1
    }
    inner::count() + APP_FIXED + OWN
}
"#;
    let inner = "pub fn count() -> i32 {\n    unsafe {\n        super::APP_COUNT\n    }\n}\n";
    let c = "extern const int APP_FIXED;\nextern int APP_COUNT;\nint app_sum(void);\nint _Sodd(void);\nint main(void) {\n  APP_COUNT = 100;\n  int sum = app_sum();\n  return sum == 1142 && APP_COUNT == 101 && APP_FIXED == 41 && _Sodd() == 7 ? 0 : 1;\n}\n";
    let runtime = shiba_link::runtime_archive().expect("the runtime archive");
    let dir = package("");
    fs::remove_file(dir.path().join("src/main.shiba")).expect("no main");
    fs::write(dir.path().join("src/lib.shiba"), source).expect("lib");
    fs::write(dir.path().join("src/inner.shiba"), inner).expect("inner");
    fs::write(dir.path().join("main.c"), c).expect("c");
    let shared = if cfg!(target_os = "macos") {
        "libapp.dylib"
    } else {
        "libapp.so"
    };
    let programs: &[&[&str]] = if cfg!(target_os = "linux") {
        &[&["-fPIE", "-pie"], &["-fno-pie", "-no-pie"]]
    } else {
        &[&[]]
    };
    for (kind, library) in [("cdylib", shared), ("staticlib", "libapp.a")] {
        let built = shibac(dir.path(), &["build", "--lib-type", kind]);
        assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
        let library = dir.path().join("target/shiba/debug").join(library);
        if kind == "cdylib" {
            let text = shared_exports(&library);
            assert!(!text.contains("OWN"), "{text}");
        }
        for flags in programs {
            let linked = Command::new("cc")
                .current_dir(dir.path())
                .args(*flags)
                .arg("main.c")
                .arg(&library)
                .args((kind == "staticlib").then_some(&runtime))
                .args(["-lpthread", "-lm", "-o", "main.exe"])
                .output()
                .expect("a C compiler");
            let said = String::from_utf8_lossy(&linked.stderr);
            assert!(linked.status.success(), "{kind} {flags:?}: {said}");
            let ran = Command::new(dir.path().join("main.exe"))
                .output()
                .expect("run");
            assert!(ran.status.success(), "{kind} {flags:?}: {ran:?}");
        }
    }
}

/// `#[unsafe_no_mangle]` functions are roots of a library only, and never a
/// generic one: an executable builds without its unused ones (a `malloc` of
/// its own would break the link), and a library builds with a generic one.
#[test]
fn unsafe_no_mangle_functions_are_library_roots_and_never_generic_ones() {
    let source = concat!(
        "#[unsafe_no_mangle]\n",
        "pub extern \"c\" fn app_unused_plain(a: i32) -> i32 {\n",
        "    return a * 2\n",
        "}\n",
        "\n",
        "#[unsafe_no_mangle]\n",
        "pub fn app_generic<T>(x: T) -> T {\n",
        "    return x\n",
        "}\n",
        "\n",
        "fn main() {\n",
        "    return\n",
        "}\n",
    );
    let dir = package(source);
    let built = shibac(dir.path(), &["build"]);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let binary = dir
        .path()
        .join("target/shiba/debug")
        .join(crate::exe_name("app"));
    assert!(
        !symbol_listing(&binary).contains("app_unused_plain"),
        "an executable emitted a function nothing calls"
    );
    let library = package(source);
    let built = shibac(library.path(), &["build", "--lib-type", "cdylib"]);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let shared = library
        .path()
        .join("target/shiba/debug")
        .join(if cfg!(windows) {
            "app.dll"
        } else if cfg!(target_os = "macos") {
            "libapp.dylib"
        } else {
            "libapp.so"
        });
    let text = shared_exports(&shared);
    assert!(text.contains("app_unused_plain"), "{text}");
    assert!(!text.contains("app_generic"), "{text}");
}

/// A `.def` file reads `EXPORTS`, `DATA`, `PRIVATE` and the like as keywords,
/// and a comma in the output path must not split the link flag.
#[test]
fn a_cdylib_exports_keyword_names_and_builds_under_a_path_with_a_comma() {
    let names = [
        "EXPORTS", "DATA", "PRIVATE", "NONAME", "CONSTANT", "LIBRARY", "VERSION",
    ];
    let mut source = String::new();
    for name in names {
        let lower = name.to_lowercase();
        source.push_str(&format!(
            "#[export(name = \"{name}\")]\npub extern \"c\" fn f_{lower}(a: i32) -> i32 {{\n    return a\n}}\n\n"
        ));
    }
    source.push_str("fn main() {\n    return\n}\n");
    let dir = package(&source);
    let out = dir.path().join("out,dir");
    let built = shibac(
        dir.path(),
        &[
            "build",
            "--lib-type",
            "cdylib",
            "--target-dir",
            out.to_str().expect("utf8"),
        ],
    );
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let shared = out.join("shiba/debug").join(if cfg!(windows) {
        "app.dll"
    } else if cfg!(target_os = "macos") {
        "libapp.dylib"
    } else {
        "libapp.so"
    });
    let text = shared_exports(&shared);
    for name in names {
        assert!(
            text.lines().any(|line| line.trim_end().ends_with(name)),
            "{name} missing: {text}"
        );
    }
}

/// A name a Windows export list cannot carry is refused, not passed on to the
/// linker as an option (`x,/INCLUDE:nosuch`) or split in two (`a b`).
#[cfg(windows)]
#[test]
fn a_cdylib_export_name_the_linker_cannot_carry_is_refused() {
    for name in ["x,/INCLUDE:nosuch", "a b"] {
        let dir = package(&format!(
            "#[export(name = \"{name}\")]\npub extern \"c\" fn add(a: i32) -> i32 {{\n    return a\n}}\n\nfn main() {{\n    return\n}}\n"
        ));
        let built = shibac(dir.path(), &["build", "--lib-type", "cdylib"]);
        assert_ne!(built.code, 0, "{name}: {}{}", built.stdout, built.stderr);
        assert!(
            built
                .stdout
                .contains("cannot be the name of a Windows DLL export")
                || built
                    .stderr
                    .contains("cannot be the name of a Windows DLL export"),
            "{name}: {}{}",
            built.stdout,
            built.stderr
        );
    }
}

/// A function that an edit exports, which nothing calls, reaches the library.
#[test]
fn an_edit_that_exports_a_function_puts_it_in_the_library() {
    let late = "pub extern \"c\" fn exported_late(n: i32) -> i32 {\n    n + 1\n}\n";
    let first =
        "#[unsafe_no_mangle]\npub extern \"c\" fn exported_first(n: i32) -> i32 {\n    n + 2\n}\n";
    let dir = package("");
    fs::remove_file(dir.path().join("src/main.shiba")).expect("remove main");
    let library = dir.path().join("src/lib.shiba");
    let archive = (dir.path().join("target/shiba/debug")).join(if cfg!(windows) {
        "app.lib"
    } else {
        "libapp.a"
    });
    let has = |name: &str| {
        let bytes = fs::read(&archive).expect("an archive");
        (bytes.windows(name.len())).any(|part| part == name.as_bytes())
    };
    let build = || {
        let run = shibac_env(
            dir.path(),
            &["build", "--lib-type", "staticlib", "--no-daemon"],
            &[("SHIBA_SHARED_CACHE", "")],
        );
        assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    };
    fs::write(&library, format!("{late}{first}")).expect("write");
    build();
    assert!(has("exported_first") && !has("exported_late"));
    fs::write(&library, format!("#[unsafe_no_mangle]\n{late}{first}")).expect("write");
    build();
    assert!(has("exported_first") && has("exported_late"));
    // One inside a function too, and then two with that name.
    let around = |attr: &str, name: &str| {
        format!("{late}pub fn around() -> i32 {{\n    {attr}\n    fn {name}() -> i32 {{\n        5\n    }}\n    {name}()\n}}\n")
    };
    fs::write(&library, around("", "exported_inner")).expect("write");
    build();
    assert!(!has("exported_inner"));
    fs::write(&library, around("#[unsafe_no_mangle]", "exported_inner")).expect("write");
    build();
    assert!(has("exported_inner"));
    let twice = format!("{first}{}", around("#[unsafe_no_mangle]", "exported_first"));
    fs::write(&library, twice).expect("write");
    let run = shibac(dir.path(), &["build", "--lib-type", "staticlib"]);
    let said = format!("{}{}", run.stdout, run.stderr);
    assert!(run.code != 0 && said.contains("E0404"), "{said}");
}

#[test]
fn build_lib_type_names_the_output() {
    let dir = package(concat!(
        "#[export(name = \"app_add\")]\n",
        "pub extern \"c\" fn add(a: i32, b: i32) -> i32 {\n",
        "    return a + b\n",
        "}\n",
        "\n",
        "fn main() {\n",
        "    return\n",
        "}\n",
    ));
    let staticlib = shibac(dir.path(), &["build", "--lib-type", "staticlib"]);
    assert_eq!(
        staticlib.code, 0,
        "{}{}",
        staticlib.stdout, staticlib.stderr
    );
    let archive = dir
        .path()
        .join("target/shiba/debug")
        .join(if cfg!(windows) { "app.lib" } else { "libapp.a" });
    let bytes = fs::read(&archive).expect("an archive");
    assert!(bytes.starts_with(b"!<arch>\n"), "an ar archive's magic");
    let cdylib = shibac(dir.path(), &["build", "--lib-type", "cdylib"]);
    assert_eq!(cdylib.code, 0, "{}{}", cdylib.stdout, cdylib.stderr);
    let shared = if cfg!(windows) {
        dir.path().join("target/shiba/debug/app.dll")
    } else if cfg!(target_os = "macos") {
        dir.path().join("target/shiba/debug/libapp.dylib")
    } else {
        dir.path().join("target/shiba/debug/libapp.so")
    };
    assert!(shared.is_file(), "{}", shared.display());
    // The `#[unsafe_no_mangle]`/`#[export]` name survives into the library.
    let text = shared_exports(&shared);
    // Mach-O puts `_` before it; ELF does not.
    assert!(text.contains("app_add"), "{text}");
    let refused = shibac(dir.path(), &["build", "--lib-type", "bogus"]);
    assert_eq!(refused.code, 2, "{}{}", refused.stdout, refused.stderr);
}

/// The subsystem field of a PE file's optional header: 2 without a console, 3 with one.
#[cfg(windows)]
fn subsystem(program: &Path) -> u16 {
    let bytes = fs::read(program).expect("the program");
    let at = u32::from_le_bytes(bytes[0x3c..0x40].try_into().expect("four bytes")) as usize;
    u16::from_le_bytes([bytes[at + 92], bytes[at + 93]])
}

#[cfg(windows)]
#[test]
fn windows_subsystem_follows_the_profile_and_an_edit() {
    let gui = "windows_subsystem = \"windows\"";
    let release_only = format!("#![cfg_attr(not(debug_assertions), {gui})]\n");
    let always = format!("#![{gui}]\n");
    let dir = package("");
    for (head, debug, release) in [
        (&release_only, 3, 2),
        (&always, 2, 2),
        (&String::new(), 3, 3),
    ] {
        fs::write(
            dir.path().join("src/main.shiba"),
            format!("{head}fn main() {{\n    println(\"hi\")\n}}\n"),
        )
        .expect("write");
        for (args, profile, wanted) in [
            (&["build"][..], "debug", debug),
            (&["build", "--release"], "release", release),
        ] {
            // `--release` needs LLVM.
            if profile == "release" && !cfg!(feature = "llvm") {
                continue;
            }
            let built = shibac(dir.path(), args);
            assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
            let program = dir.path().join(format!("target/shiba/{profile}/app.exe"));
            assert_eq!(subsystem(&program), wanted, "{head:?} {profile}");
            // Its output still goes to a pipe.
            let ran = Command::new(&program).output().expect("run");
            let said = String::from_utf8_lossy(&ran.stdout).replace('\r', "");
            assert!(ran.status.success() && said == "hi\n", "{head:?}: {said}");
        }
    }
}

#[test]
fn windows_subsystem_is_checked_on_every_system_and_kept_by_fmt() {
    let gui = "#![cfg_attr(not(debug_assertions), windows_subsystem = \"windows\")]\n";
    let dir = package("");
    let main = dir.path().join("src/main.shiba");
    let text = format!("// Top.\n{gui}\n// The start.\nfn main() {{\n    return\n}}\n");
    fs::write(&main, &text).expect("write");
    for args in [&["fmt"][..], &["check"]] {
        let run = shibac(dir.path(), args);
        assert_eq!(run.code, 0, "{args:?}: {}{}", run.stdout, run.stderr);
    }
    assert_eq!(fs::read_to_string(&main).expect("read"), text);
    for bad in [
        "#![windows_subsystem = \"gui\"]",
        "#![windows_subsystem]",
        "#![cfg_attr(test, windows_subsystem = \"gui\")]",
        "#![cfg_attr(test, inline)]",
        "#![cfg_attr(test)]",
    ] {
        fs::write(&main, format!("{bad}\nfn main() {{}}\n")).expect("write");
        let run = shibac(dir.path(), &["check"]);
        assert_eq!(run.code, 1, "{bad}: {}{}", run.stdout, run.stderr);
        assert!(run.stdout.contains("E0501"), "{bad}: {}", run.stdout);
    }
    // `check` also looks at the test program, which has no `main` here.
    let tested = "#[cfg(not(test))]\nfn main() {}\n\n#[test]\nfn one() {}\n";
    fs::write(
        &main,
        format!("#![windows_subsystem = r\"windows\"]\n{tested}"),
    )
    .expect("write");
    for args in [&["check"][..], &["test"]] {
        let run = shibac(dir.path(), args);
        assert_eq!(run.code, 0, "{args:?}: {}{}", run.stdout, run.stderr);
    }
    fs::write(&main, "fn main() {}\n").expect("write");
    for name in ["other", "lib"] {
        let file = dir.path().join(format!("src/{name}.shiba"));
        fs::write(&file, format!("{gui}\npub fn a() {{}}\n")).expect("write");
        let run = shibac(dir.path(), &["check"]);
        let said = "for a program's main file";
        assert!(
            run.code == 1 && run.stdout.contains(said),
            "{name}: {}",
            run.stdout
        );
        // The library is a package of its own: it has one root.
        for old in [&file, &main] {
            let _ = fs::remove_file(old);
        }
    }
}

/// The DLL's import library and the static library are both `.lib` files, so each has its own
/// name: a build of one leaves the other, and C and Rust programs link with both.
#[cfg(windows)]
#[test]
fn a_dll_and_a_static_library_of_one_package_both_link() {
    let dir = package("");
    fs::remove_file(dir.path().join("src/main.shiba")).expect("no main");
    fs::write(
        dir.path().join("src/lib.shiba"),
        "#[export(name = \"app_twice\")]\npub extern \"c\" fn twice(a: i32) -> i32 {\n    a * 2\n}\n",
    )
    .expect("lib");
    let out = dir.path().join("target/shiba/debug");
    let build = |kind: &str| {
        let built = shibac(dir.path(), &["build", "--emit", kind]);
        assert_eq!(built.code, 0, "{kind}: {}{}", built.stdout, built.stderr);
    };
    let read = |name: &str| fs::read(out.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
    build("rust");
    assert!(
        !out.join("app.lib").exists(),
        "only a static library is `app.lib`"
    );
    build("staticlib");
    let archive = read("app.lib");
    build("cdylib");
    let import = read("app.dll.lib");
    assert!(
        read("app.lib") == archive,
        "the DLL's build changed `app.lib`"
    );
    build("staticlib");
    assert!(read("app.dll.lib") == import, "`app.dll.lib` changed");

    fs::write(
        out.join("c.c"),
        "int app_twice(int);\nint main(void) { return app_twice(21); }\n",
    )
    .expect("c.c");
    fs::write(
        out.join("r.rs"),
        "#[path = \"app-sys/src/lib.rs\"]\nmod app;\n\
         fn main() { std::process::exit(unsafe { app::app_twice(21) }) }\n",
    )
    .expect("r.rs");
    let runtime = shiba_link::runtime_archive().expect("the runtime archive");
    let runtime = runtime.to_str().expect("a path");
    let programs: [(&str, &str, &[&str]); 3] = [
        ("c_dll.exe", "clang", &["c.c", "app.dll.lib"]),
        (
            "c_static.exe",
            "clang",
            &[
                "c.c",
                // The runtime uses the C library's DLL; `-fms-runtime-lib` does not reach a link.
                "-Wl,-nodefaultlib:libcmt",
                "-Wl,-defaultlib:msvcrt",
                "app.lib",
                runtime,
                "-lntdll",
                "-lws2_32",
                "-lbcrypt",
                "-ladvapi32",
                "-luserenv",
                "-lshell32",
            ],
        ),
        ("r_dll.exe", "rustc", &["r.rs", "-L", "."]),
    ];
    for (program, compiler, args) in programs {
        let linked = Command::new(compiler)
            .current_dir(&out)
            .args(args)
            .args(["-o", program])
            .output()
            .expect(compiler);
        assert!(
            linked.status.success(),
            "{program}: {}{}",
            String::from_utf8_lossy(&linked.stdout),
            String::from_utf8_lossy(&linked.stderr)
        );
        let ran = Command::new(out.join(program)).status().expect(program);
        assert_eq!(ran.code(), Some(42), "{program}");
        let imports = shared_exports(&out.join(program)).contains("app.dll");
        assert_eq!(imports, program != "c_static.exe", "{program}");
    }
}

/// A program whose C code exports a function has an import library as well.
#[cfg(windows)]
#[test]
fn a_program_that_exports_leaves_the_static_library() {
    let dir = package("fn main() {}\n");
    let manifest = dir.path().join("shiba.toml");
    let text = fs::read_to_string(&manifest).expect("manifest")
        + "\n[dependencies.c]\nout = { header = \"out.h\", sources = [\"out.c\"] }\n";
    fs::write(&manifest, text).expect("manifest");
    fs::write(dir.path().join("out.h"), "int c_out(void);\n").expect("out.h");
    fs::write(
        dir.path().join("out.c"),
        "__declspec(dllexport) int c_out(void) { return 1; }\n",
    )
    .expect("out.c");
    let out = dir.path().join("target/shiba/debug");
    let built = shibac(dir.path(), &["build", "--lib-type", "staticlib"]);
    if built.stdout.contains("E1016") || built.stderr.contains("E1016") {
        eprintln!("skipping: no libclang: {}{}", built.stdout, built.stderr);
        return;
    }
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let archive = fs::read(out.join("app.lib")).expect("the static library");
    let built = shibac(dir.path(), &["build"]);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    assert!(out.join("app.exe.lib").is_file(), "no import library");
    let now = fs::read(out.join("app.lib")).expect("the static library");
    assert!(now == archive, "the program's build changed `app.lib`");
}

/// A program that starts without standard streams, as one without a console does on Windows,
/// reads nothing and loses what it writes, but goes on.
#[test]
fn a_program_without_standard_streams_goes_on() {
    let dir = package(concat!(
        "#![windows_subsystem = \"windows\"]\n\n",
        "use std::io::{self, Write}\n\n",
        "fn main() {\n",
        "    io::stdout().write_all(b\"lost\").unwrap()\n",
        "    io::stderr().write_all(b\"lost\").unwrap()\n",
        "    println(\"lost\")\n",
        "    let mut line = String::new()\n",
        "    let read = io::stdin().read_line(&mut line).unwrap()\n",
        "    std::fs::write(\"read.txt\", format!(\"read {read}\")).unwrap()\n",
        "}\n",
    ));
    let built = shibac(dir.path(), &["build"]);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let out = dir.path().join("target/shiba/debug");
    let mut command = if cfg!(windows) {
        // `start` hands no streams on, as Explorer does not. Its first quoted word is a title.
        // By its path: `NoDefaultCurrentDirectoryInExePath` keeps `cmd` from looking here.
        let mut command = Command::new("cmd");
        command.args(["/c", "start", "", "/wait"]);
        command.arg(out.join("app.exe"));
        command
    } else {
        let mut command = Command::new("sh");
        command.args(["-c", "exec ./app <&- >&- 2>&-"]);
        command
    };
    command.current_dir(&out).status().expect("start it");
    let said = fs::read_to_string(out.join("read.txt")).expect("it got to its end");
    assert_eq!(said, "read 0");
}

/// Only a missing stream is passed over: Windows refuses one that is open the other way, and
/// Rust says so too.
#[cfg(windows)]
#[test]
fn a_standard_stream_open_the_other_way_is_an_error() {
    let dir = package(concat!(
        "use std::io::{self, Write}\n\n",
        "fn main() {\n",
        "    let wrote = io::stdout().write(b\"lost\").is_err()\n",
        "    let mut line = String::new()\n",
        "    let read = io::stdin().read_line(&mut line).is_err()\n",
        "    std::process::exit(if wrote && read { 7 } else { 1 })\n",
        "}\n",
    ));
    let built = shibac(dir.path(), &["build"]);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let input = dir.path().join("input.txt");
    fs::write(&input, "text").expect("write");
    let ran = Command::new(dir.path().join("target/shiba/debug/app.exe"))
        .stdin(fs::File::create(dir.path().join("output.txt")).expect("create"))
        .stdout(fs::File::open(&input).expect("open"))
        .status()
        .expect("start it");
    assert_eq!(ran.code(), Some(7));
}

/// A library exports a plain-named static that nothing reads, with what its value points at, as
/// Rust does; also one that is private or in a generic function. An edit of its value builds it
/// again. An executable leaves it out.
#[cfg(all(unix, feature = "llvm"))]
#[test]
fn a_library_exports_a_static_that_nothing_reads() {
    let source = r#"trait Tell {
    fn tell(&self) -> i32
}

struct Dog {
    age: i32
}

impl Tell for Dog {
    fn tell(&self) -> i32 {
        self.age + 100
    }
}

fn five() -> i32 {
    5
}

fn six() -> i32 {
    6
}

static APP_EXTRA: i32 = 1

#[unsafe_no_mangle]
static APP_PRIVATE: i32 = 1

#[unsafe_no_mangle]
pub static mut APP_COUNT: i32 = 2

#[export(name = "app_named")]
pub static OTHER: i32 = 3

#[unsafe_no_mangle]
pub static APP_CALLS: [fn() -> i32; 1] = [five]

#[unsafe_no_mangle]
pub static APP_PET: &(dyn Tell + Sync) = &Dog { age: 7 }

pub fn generic<T>(x: T) -> T {
    #[unsafe_no_mangle]
    static APP_INNER: i32 = 4
    x
}
"#;
    let c = r"extern const int APP_PRIVATE, app_named, APP_INNER;
extern int APP_COUNT;
extern int (*const APP_CALLS[1])(void);
extern void *const APP_PET[2];
int main(void) {
  APP_COUNT += 10;
  return APP_PRIVATE * 100 + APP_COUNT + app_named + APP_INNER + APP_CALLS[0]() + (APP_PET[1] != 0);
}
";
    let shared = if cfg!(target_os = "macos") {
        "libapp.dylib"
    } else {
        "libapp.so"
    };
    let runtime = shiba_link::runtime_archive().expect("the runtime archive");
    for (extra, args) in BACKENDS {
        let release = args.contains(&"--release");
        let profile = if release { "release" } else { "debug" };
        let dir = package("");
        let manifest = dir.path().join("shiba.toml");
        let text = fs::read_to_string(&manifest).expect("manifest")
            + &format!("\n[profile.{profile}]\n{extra}");
        fs::write(&manifest, text).expect("manifest");
        fs::write(dir.path().join("main.c"), c).expect("c");
        let main = dir.path().join("src/main.shiba");
        let program = format!("{source}\nfn main() {{\n    println(\"hi\")\n}}\n");
        fs::write(&main, program).expect("main");
        let mut build = vec!["build"];
        build.extend(release.then_some("--release"));
        let built = shibac(dir.path(), &build);
        assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
        let binary = dir.path().join(format!("target/shiba/{profile}/app"));
        assert!(!symbol_listing(&binary).contains("APP_PRIVATE"));
        fs::remove_file(&main).expect("no main");
        for (kind, library) in [("cdylib", shared), ("staticlib", "libapp.a")] {
            let mut build = vec!["build", "--lib-type", kind];
            build.extend(release.then_some("--release"));
            // Each edit comes to the ones before: a value, the function that a static points at,
            // that function, and the attribute.
            let marked = "#[unsafe_no_mangle]\nstatic APP_EXTRA";
            let mut text = source.to_string();
            for (old, new, code) in [
                ("", "", 125),
                ("APP_PRIVATE: i32 = 1\n", "APP_PRIVATE: i32 = 2\n", 225),
                ("[five]", "[six]", 226),
                ("    6\n", "    16\n", 236),
                ("static APP_EXTRA", marked, 236),
                (marked, "static APP_EXTRA", 236),
            ] {
                text = text.replacen(old, new, 1);
                fs::write(dir.path().join("src/lib.shiba"), &text).expect("lib");
                let built = shibac(dir.path(), &build);
                assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
                let linked = Command::new("cc")
                    .current_dir(dir.path())
                    .arg("main.c")
                    .arg(dir.path().join(format!("target/shiba/{profile}/{library}")))
                    .args((kind == "staticlib").then_some(&runtime))
                    .args(["-lpthread", "-lm", "-o", "main.exe"])
                    .output()
                    .expect("a C compiler");
                let said = String::from_utf8_lossy(&linked.stderr);
                assert!(linked.status.success(), "{kind} {profile} {extra}: {said}");
                let library = dir.path().join(format!("target/shiba/{profile}/{library}"));
                // `nm` shows no symbols of a stripped library.
                let bytes = fs::read(&library).expect("library");
                let listed = bytes.windows(9).any(|name| name == b"APP_EXTRA");
                assert_eq!(listed, text.contains(marked), "{kind} {profile} {extra}");
                let ran = Command::new(dir.path().join("main.exe"))
                    .status()
                    .expect("run");
                assert_eq!(ran.code(), Some(code), "{kind} {profile} {extra}");
            }
        }
    }
}

/// A static library whose only way in is a table of functions says how a panic unwinds too.
#[cfg(all(unix, feature = "llvm"))]
#[test]
fn a_panic_behind_a_static_of_a_static_library_drops() {
    let source = r#"use std::panic

struct Loud(&'static str)

impl Drop for Loud {
    fn drop(&mut self) {
        println("dropped {}", self.0)
    }
}

fn caught() -> i32 {
    panic::catch_unwind(fn() {
        let _loud = Loud("one")
        if true {
            panic("stop")
        }
    }).is_err() as i32
}

#[unsafe_no_mangle]
pub static APP_CALLS: [fn() -> i32; 1] = [caught]
"#;
    let c =
        "extern int (*const APP_CALLS[1])(void);\nint main(void) {\n  return APP_CALLS[0]();\n}\n";
    let runtime = shiba_link::runtime_archive().expect("the runtime archive");
    for (extra, args) in BACKENDS {
        let release = args.contains(&"--release");
        let profile = if release { "release" } else { "debug" };
        let dir = package("");
        fs::remove_file(dir.path().join("src/main.shiba")).expect("no main");
        fs::write(dir.path().join("src/lib.shiba"), source).expect("lib");
        fs::write(dir.path().join("main.c"), c).expect("c");
        let manifest = dir.path().join("shiba.toml");
        let text = fs::read_to_string(&manifest).expect("manifest")
            + &format!("\n[profile.{profile}]\npanic = \"unwind\"\n{extra}");
        fs::write(&manifest, text).expect("manifest");
        let mut build = vec!["build", "--lib-type", "staticlib"];
        build.extend(release.then_some("--release"));
        let built = shibac(dir.path(), &build);
        assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
        let linked = Command::new("cc")
            .current_dir(dir.path())
            .args(["main.c", &format!("target/shiba/{profile}/libapp.a")])
            .arg(&runtime)
            .args(["-lpthread", "-lm", "-o", "main.exe"])
            .output()
            .expect("a C compiler");
        let said = String::from_utf8_lossy(&linked.stderr);
        assert!(linked.status.success(), "{profile} {extra}: {said}");
        let ran = Command::new(dir.path().join("main.exe"))
            .output()
            .expect("run");
        let text = String::from_utf8_lossy(&ran.stdout);
        assert_eq!(
            (ran.status.code(), &*text),
            (Some(1), "dropped one\n"),
            "{profile} {extra}"
        );
    }
}

/// A linker takes what a C program names from a static library, and what that names: also the
/// object that says how a panic unwinds. A panic in it drops, on the main thread too, and does
/// not leave an `extern "c"` function.
#[cfg(feature = "llvm")]
#[test]
fn a_panic_in_a_static_library_of_a_c_program_drops() {
    let source = r#"use std::panic

struct Loud(&'static str)

impl Drop for Loud {
    fn drop(&mut self) {
        println("dropped {}", self.0)
    }
}

fn fails() {
    let _loud = Loud("one")
    if true {
        panic("stop")
    }
}

#[unsafe_no_mangle]
pub extern "c" fn app_caught() -> i32 {
    panic::catch_unwind(fn() { fails() }).is_err() as i32
}

#[unsafe_no_mangle]
pub extern "c" fn app_leaves() -> i32 {
    let _own = Loud("two")
    fails()
    0
}

#[unsafe_no_mangle]
pub extern "c" fn app_nested() -> i32 {
    panic::catch_unwind(fn() { app_leaves() }).is_err() as i32
}
"#;
    let c = r#"#include <stdio.h>
int app_caught(void);
int app_leaves(void);
int app_nested(void);
int main(int n, char **v) {
  int r = n == 1 ? app_caught() : n == 2 ? app_nested() : app_leaves();
  printf("back %d\n", r);
  return 0;
}
"#;
    let (cc, library, system): (_, _, &[&str]) = if cfg!(windows) {
        let system = &[
            "-lntdll",
            "-lws2_32",
            "-lbcrypt",
            "-ladvapi32",
            "-luserenv",
            "-lshell32",
        ];
        ("clang", "app.lib", system)
    } else {
        ("cc", "libapp.a", &["-lpthread", "-lm"])
    };
    let runtime = shiba_link::runtime_archive().expect("the runtime archive");
    for (extra, args) in BACKENDS {
        let dir = package("");
        fs::remove_file(dir.path().join("src/main.shiba")).expect("no main");
        fs::write(dir.path().join("src/lib.shiba"), source).expect("lib");
        fs::write(dir.path().join("main.c"), c).expect("c");
        let release = args.contains(&"--release");
        let profile = if release { "release" } else { "debug" };
        let manifest = dir.path().join("shiba.toml");
        let text = fs::read_to_string(&manifest).expect("manifest")
            + &format!("\n[profile.{profile}]\npanic = \"unwind\"\n{extra}");
        fs::write(&manifest, text).expect("manifest");
        // After another build, whose objects do not serve a static library.
        for kind in ["cdylib", "staticlib"] {
            let mut build = vec!["build", "--lib-type", kind];
            build.extend(release.then_some("--release"));
            let built = shibac(dir.path(), &build);
            assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
        }
        let linked = Command::new(cc)
            .current_dir(dir.path())
            .args(["main.c", &format!("target/shiba/{profile}/{library}")])
            .arg(&runtime)
            .args(["-o", "main.exe"])
            .args(system)
            .output()
            .expect("a C compiler");
        let said = String::from_utf8_lossy(&linked.stderr);
        assert!(linked.status.success(), "{said}");
        let run = |args: &[&str]| {
            let mut command = Command::new(dir.path().join("main.exe"));
            let ran = command.args(args).output().expect("run");
            let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).replace('\r', "");
            (ran.status.success(), text(&ran.stdout), text(&ran.stderr))
        };
        let what = format!("{profile} {extra}");
        let (good, text, said) = run(&[]);
        assert!(
            good && text == "dropped one\nback 1\n",
            "{what}: {text}{said}"
        );
        // A panic that leaves the function, inside a catch and with none.
        for args in [&["x"][..], &["x", "y"]] {
            let (good, text, said) = run(args);
            assert!(
                !good && text == "dropped one\ndropped two\n",
                "{what} {args:?}: {text}{said}"
            );
            let why = "cannot unwind into its foreign caller";
            assert!(said.contains(why), "{what} {args:?}: {said}");
        }
    }
}

/// Code that needs nothing of the runtime links without it.
#[cfg(feature = "llvm")]
#[test]
fn a_static_library_links_without_the_runtime() {
    let source =
        "#[unsafe_no_mangle]\npub extern \"c\" fn app_low(n: u32) -> u32 {\n    n & 6\n}\n";
    let c = "unsigned app_low(unsigned);\nint main(void) { return app_low(15) != 6; }\n";
    let (cc, library) = if cfg!(windows) {
        ("clang", "app.lib")
    } else {
        ("cc", "libapp.a")
    };
    for (extra, args) in BACKENDS {
        for panic in ["abort", "unwind"] {
            let dir = package("");
            fs::remove_file(dir.path().join("src/main.shiba")).expect("no main");
            fs::write(dir.path().join("src/lib.shiba"), source).expect("lib");
            fs::write(dir.path().join("main.c"), c).expect("c");
            let release = args.contains(&"--release");
            let profile = if release { "release" } else { "debug" };
            let manifest = dir.path().join("shiba.toml");
            let text = fs::read_to_string(&manifest).expect("manifest")
                + &format!("\n[profile.{profile}]\npanic = \"{panic}\"\n{extra}");
            fs::write(&manifest, text).expect("manifest");
            let mut build = vec!["build", "--lib-type", "staticlib"];
            build.extend(release.then_some("--release"));
            let built = shibac(dir.path(), &build);
            assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
            let linked = Command::new(cc)
                .current_dir(dir.path())
                .args(["main.c", &format!("target/shiba/{profile}/{library}")])
                .args(["-o", "main.exe"])
                .output()
                .expect("a C compiler");
            let what = format!("{profile} {panic} {extra}");
            let said = String::from_utf8_lossy(&linked.stderr);
            assert!(linked.status.success(), "{what}: {said}");
            let ran = Command::new(dir.path().join("main.exe")).status();
            assert!(ran.expect("run").success(), "{what}");
        }
    }
}

#[test]
fn a_library_comes_with_its_header_and_other_bindings() {
    let dir = package(concat!(
        "#[repr(c)]\n",
        "pub struct Point {\n",
        "    pub x: i32\n",
        "    pub y: f64\n",
        "}\n",
        "\n",
        "#[export(name = \"app_point_norm\")]\n",
        "pub extern \"c\" fn point_norm(point: *const Point) -> f64 {\n",
        "    return unsafe { (*point).y }\n",
        "}\n",
        "\n",
        "#[export(name = \"app_add\")]\n",
        "pub extern \"c\" fn add(a: i32, b: i32) -> i32 {\n",
        "    return a + b\n",
        "}\n",
        "\n",
        "fn main() {\n",
        "    return\n",
        "}\n",
    ));
    let built = shibac(dir.path(), &["build", "--emit", "cdylib"]);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let out = dir.path().join("target/shiba/debug");
    let header = fs::read_to_string(out.join("app.h")).expect("the C header");
    for expected in [
        "typedef struct Point {",
        "    int32_t x;",
        "    double y;",
        "int32_t app_add(int32_t arg0, int32_t arg1);",
        "double app_point_norm(Point * arg0);",
    ] {
        assert!(header.contains(expected), "{expected} is not in:\n{header}");
    }

    let python = shibac(dir.path(), &["build", "--emit", "python"]);
    assert_eq!(python.code, 0, "{}{}", python.stdout, python.stderr);
    let module = fs::read_to_string(out.join("app.py")).expect("the Python module");
    for expected in [
        "import ctypes",
        "class Point(ctypes.Structure):",
        "_app_add.argtypes = [ctypes.c_int32, ctypes.c_int32]",
        "_app_add.restype = ctypes.c_int32",
        "def add(arg0, arg1):",
    ] {
        assert!(module.contains(expected), "{expected} is not in:\n{module}");
    }

    let rust = shibac(dir.path(), &["build", "--emit", "rust"]);
    assert_eq!(rust.code, 0, "{}{}", rust.stdout, rust.stderr);
    let crate_ = out.join("app-sys");
    let toml = fs::read_to_string(crate_.join("Cargo.toml")).expect("the crate's manifest");
    assert!(toml.contains("name = \"app-sys\""), "{toml}");
    let lib = fs::read_to_string(crate_.join("src/lib.rs")).expect("the crate's lib.rs");
    for expected in [
        "pub struct Point {",
        "    pub x: i32,",
        "    pub y: f64,",
        "pub fn app_add(arg0: i32, arg1: i32) -> i32;",
        "pub fn app_point_norm(arg0: *mut Point) -> f64;",
    ] {
        assert!(lib.contains(expected), "{expected} is not in:\n{lib}");
    }
}

#[test]
fn a_go_package_is_built_and_linked() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/go_import");
    let run = shibac(&root, &["run"]);
    // The archive needs `go build` and the bindings need libclang; a machine
    // without either says so rather than failing here.
    for code in ["E1014", "E1016"] {
        if run.stdout.contains(code) || run.stderr.contains(code) {
            eprintln!("skipping: {code}: {}{}", run.stdout, run.stderr);
            return;
        }
    }
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let lines: Vec<&str> = run.stdout.lines().take(2).collect();
    assert_eq!(lines, vec!["sum 5", "scaled 6"]);
}

#[test]
fn a_build_script_runs_in_a_sandbox() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/build_script");
    let _ = fs::remove_file(root.join("escape.txt"));
    let run = shibac_script(&root, &["run"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.stdout, "built\n");
    // The script wrote inside `$OUT_DIR`.
    let generated = root.join("target/shiba/debug/.build/out/generated.txt");
    assert_eq!(
        fs::read_to_string(&generated).expect("the script's output"),
        "generated\n"
    );
    let directives = fs::read_to_string(root.join("target/shiba/debug/.build/directives.txt"))
        .expect("the directives");
    // The script links `m`, or `kernel32` where Windows has no math library.
    let lib = if cfg!(windows) { "kernel32" } else { "m" };
    assert!(
        directives.contains(&format!("shiba:link-lib={lib}")),
        "{directives}"
    );
    // A write outside `$OUT_DIR` is what the sandbox refuses; a machine
    // without one records `wrote` instead, so the test says which happened.
    if directives.contains("shiba:escape=denied") {
        assert!(
            !root.join("escape.txt").exists(),
            "the sandbox allowed a write"
        );
    } else {
        eprintln!("skipping the sandbox check: no sandbox on this machine");
        let _ = fs::remove_file(root.join("escape.txt"));
    }
    // `rerun-if-changed` names a file nothing touched, so the second build
    // reuses the directives instead of running the script again.
    let again = shibac_script(&root, &["run"]);
    assert_eq!(again.code, 0, "{}{}", again.stdout, again.stderr);
    assert_eq!(again.stdout, "built\n");
}

#[test]
fn a_build_script_is_built_for_the_host_under_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir(dir.path().join("src")).expect("src");
    fs::write(dir.path().join("src/main.shiba"), "fn main() {}\n").expect("main");
    fs::write(
        dir.path().join("build.shiba"),
        "fn main() {\n    println(\"shiba:link-lib=m\")\n}\n",
    )
    .expect("script");
    // wasm32 forces LLVM; the script must still build and run natively.
    let run = shibac_script(dir.path(), &["check", "--target", "wasm32-wasip1"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let directives = dir
        .path()
        .join("target/shiba/wasm32-wasip1/debug/.build/directives.txt");
    let text = fs::read_to_string(&directives).expect("the directives");
    assert!(text.contains("shiba:link-lib=m"), "{text}");
}

#[test]
fn test_refuses_a_wasm32_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir(dir.path().join("src")).expect("src");
    fs::write(dir.path().join("src/main.shiba"), "fn main() {}\n").expect("main");
    let run = shibac(dir.path(), &["test", "--target", "wasm32-wasip1"]);
    assert_eq!(run.code, 2, "{}{}", run.stdout, run.stderr);
    let text = run.stdout + &run.stderr;
    assert!(text.contains("wasm32"), "{text}");
}

#[test]
fn a_feature_turns_on_a_cfg_item() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[features]\nextra = []\n",
    )
    .expect("manifest");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("src");
    fs::write(
        src.join("main.shiba"),
        "#[cfg(feature = \"extra\")]\nfn label() -> i64 {\n    2\n}\n\n\
         #[cfg(not(feature = \"extra\"))]\nfn label() -> i64 {\n    1\n}\n\n\
         fn main() {\n    println(\"{}\", label())\n}\n",
    )
    .expect("main");
    let off = shibac(dir.path(), &["run"]);
    assert_eq!(off.code, 0, "{}{}", off.stdout, off.stderr);
    assert_eq!(off.stdout.trim(), "1");
    let on = shibac(dir.path(), &["run", "--features", "extra"]);
    assert_eq!(on.code, 0, "{}{}", on.stdout, on.stderr);
    assert_eq!(on.stdout.trim(), "2");
}

/// `default`, a feature that turns on another, `--no-default-features`,
/// and a `[dependencies.c]` entry built only with its feature.
#[test]
fn default_features_and_a_feature_gated_c_dependency() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[features]\n\
         default = [\"fast\"]\nfast = [\"turbo\"]\nturbo = []\nnative = []\n\n\
         [dependencies.c]\nadder = { header = \"csrc/adder.h\", sources = [\"csrc/adder.c\"], \
         include = [\"csrc\"], feature = \"native\" }\n",
    )
    .expect("manifest");
    let csrc = dir.path().join("csrc");
    fs::create_dir_all(&csrc).expect("csrc");
    fs::write(csrc.join("adder.h"), "int adder_add(int a, int b);\n").expect("header");
    fs::write(
        csrc.join("adder.c"),
        "#include \"adder.h\"\nint adder_add(int a, int b) { return a + b; }\n",
    )
    .expect("c");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("src");
    fs::write(
        src.join("main.shiba"),
        "#[cfg(feature = \"native\")]\nimport c \"csrc/adder.h\"\n\n\
         #[cfg(feature = \"native\")]\nfn add(a: i32, b: i32) -> i32 {\n    \
         return unsafe { adder::adder_add(a, b) }\n}\n\n\
         #[cfg(not(feature = \"native\"))]\nfn add(a: i32, b: i32) -> i32 {\n    \
         return a + b + 1000\n}\n\n\
         #[cfg(feature = \"turbo\")]\nfn turbo() -> i32 {\n    1\n}\n\n\
         #[cfg(not(feature = \"turbo\"))]\nfn turbo() -> i32 {\n    0\n}\n\n\
         fn main() {\n    println(\"{} {}\", turbo(), add(1, 2))\n}\n",
    )
    .expect("main");
    let run = |args: &[&str]| {
        let run = shibac(dir.path(), args);
        assert_eq!(run.code, 0, "{args:?}: {}{}", run.stdout, run.stderr);
        run.stdout.trim().to_string()
    };
    assert_eq!(run(&["run"]), "1 1003");
    assert_eq!(run(&["run", "--no-default-features"]), "0 1003");
    assert_eq!(run(&["run", "--features", "native"]), "1 3");
    assert_eq!(
        run(&["run", "--no-default-features", "--features", "native"]),
        "0 3"
    );
    // Without the feature its header need not be there.
    fs::remove_file(csrc.join("adder.h")).expect("remove");
    assert_eq!(run(&["run"]), "1 1003");
    let unknown = shibac(dir.path(), &["run", "--features", "nope"]);
    assert_eq!(unknown.code, 2, "{}{}", unknown.stdout, unknown.stderr);
    assert!(
        (unknown.stdout + &unknown.stderr).contains("`nope` is not a feature"),
        "an unknown feature is named"
    );
}

/// A dependency's `cfg(feature)` sees what its dependents ask for: not the
/// root's feature of the same name, and anew when only a manifest changed.
#[test]
fn each_package_has_its_own_features() {
    let dir = tempfile::tempdir().expect("tempdir");
    let write = |path: &str, text: &str| {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    };
    let app = |left: &str| {
        write(
            "app/shiba.toml",
            &format!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[features]\nloud = []\n\n\
                 [dependencies]\nleft = {{ path = \"../left\"{left} }}\nleaf = {{ path = \"../leaf\" }}\n"
            ),
        );
    };
    let said = |feature: &str| {
        format!(
            "#[cfg(feature = \"{feature}\")]\npub fn {feature}() -> i32 {{\n    1\n}}\n\n\
             #[cfg(not(feature = \"{feature}\"))]\npub fn {feature}() -> i32 {{\n    0\n}}\n\n"
        )
    };
    app("");
    write(
        "app/src/main.shiba",
        &(said("loud")
            + "fn main() {\n    println(\"{} {} {}\", loud(), left::state(), leaf::state())\n}\n"),
    );
    write(
        "left/shiba.toml",
        "[package]\nname = \"left\"\nversion = \"0.1.0\"\n\n[features]\nloud = [\"leaf/fast\"]\n\n\
         [dependencies]\nleaf = { path = \"../leaf\", default-features = false }\n",
    );
    write(
        "left/src/lib.shiba",
        &(said("loud") + "pub fn state() -> String {\n    format(\"left={}\", loud())\n}\n"),
    );
    write(
        "leaf/shiba.toml",
        "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\n\n[features]\ndefault = [\"std\"]\n\
         std = []\nfast = []\nloud = []\nnative = []\n\n[dependencies.c]\n\
         three = { header = \"csrc/three.h\", sources = [\"csrc/three.c\"], include = [\"csrc\"], \
         feature = \"fast\" }\n",
    );
    write("leaf/csrc/three.h", "int three(void);\n");
    write(
        "leaf/csrc/three.c",
        "#include \"three.h\"\nint three(void) { return 3; }\n",
    );
    write(
        "leaf/src/lib.shiba",
        &(said("std")
            + &said("loud")
            + "#[cfg(feature = \"fast\")]\nimport c \"csrc/three.h\"\n\n\
               #[cfg(feature = \"fast\")]\nfn fast() -> i32 {\n    unsafe { three::three() }\n}\n\n\
               #[cfg(not(feature = \"fast\"))]\nfn fast() -> i32 {\n    0\n}\n\n\
               pub fn state() -> String {\n    format(\"leaf={}{}{}\", std(), loud(), fast())\n}\n"),
    );
    let run = |args: &[&str]| {
        let run = shibac(&dir.path().join("app"), args);
        assert_eq!(run.code, 0, "{args:?}: {}{}", run.stdout, run.stderr);
        run.stdout.trim().to_string()
    };
    for _ in 0..2 {
        assert_eq!(run(&["run"]), "0 left=0 leaf=100");
        assert_eq!(run(&["run", "--features", "loud"]), "1 left=0 leaf=100");
        // Only the manifest changes, to and fro.
        app(", features = [\"loud\"]");
        assert_eq!(run(&["run"]), "0 left=1 leaf=103");
        app("");
    }
    app(", features = [\"nope\"]");
    let unknown = shibac(&dir.path().join("app"), &["check"]);
    assert_eq!(unknown.code, 1, "{}{}", unknown.stdout, unknown.stderr);
    let text = unknown.stdout + &unknown.stderr;
    assert!(
        text.contains("`app` asks for feature `nope` of `left`"),
        "{text}"
    );
}

/// A `build.shiba` sees its own package's features, and runs again when they
/// change, though no file it names did.
#[test]
fn a_build_script_has_its_packages_features() {
    let dir = tempfile::tempdir().expect("tempdir");
    let write = |path: &str, text: &str| {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    };
    let script = "fn main() {\n    println(\"shiba:rerun-if-changed=build.shiba\")\n    \
         let (loud, soft) = (cfg!(feature = \"loud\"), cfg!(feature = \"soft\"))\n    \
         println(\"shiba:link-search=loud-{loud}-soft-{soft}\")\n}\n";
    let features = "\n[features]\nloud = []\nsoft = []\n";
    write(
        "app/shiba.toml",
        &format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n{features}\n[dependencies]\n\
             leaf = {{ path = \"../leaf\", features = [\"soft\"] }}\n"
        ),
    );
    write("app/src/main.shiba", "fn main() {}\n");
    write("app/build.shiba", script);
    write(
        "leaf/shiba.toml",
        &format!("[package]\nname = \"leaf\"\nversion = \"0.1.0\"\n{features}"),
    );
    write("leaf/src/lib.shiba", "pub fn leaf() {}\n");
    write("leaf/build.shiba", script);
    let build = dir.path().join("app/target/shiba/debug/.build");
    let printed = |args: &[&str]| {
        let run = shibac_script(&dir.path().join("app"), args);
        assert_eq!(run.code, 0, "{args:?}: {}{}", run.stdout, run.stderr);
        let leaf = (fs::read_dir(&build).expect("the build directory"))
            .map(|entry| entry.expect("an entry").path())
            .find(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("leaf-"))
            })
            .expect("the dependency's directory");
        [build.clone(), leaf].map(|dir| {
            let text = fs::read_to_string(dir.join("directives.txt")).expect("the directives");
            let (_, found) = text.split_once("link-search=").expect("a directive");
            found.trim().to_string()
        })
    };
    for _ in 0..2 {
        assert_eq!(
            printed(&["check"]),
            ["loud-false-soft-false", "loud-false-soft-true"]
        );
        assert_eq!(
            printed(&["check", "--features", "loud"]),
            ["loud-true-soft-false", "loud-false-soft-true"]
        );
    }
}

/// Each `[[bin]]` is its own executable, sharing the package's modules.
#[test]
fn bin_entries_build_and_run_as_their_own_programs() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[[bin]]\nname = \"tool\"\n\n\
         [[bin]]\nname = \"other-tool\"\npath = \"src/extra/other.shiba\"\n",
    )
    .expect("manifest");
    let src = dir.path().join("src");
    fs::create_dir_all(src.join("bin")).expect("bin");
    fs::create_dir_all(src.join("extra")).expect("extra");
    fs::write(
        src.join("shared.shiba"),
        "pub fn twice(x: i32) -> i32 {\n    x * 2\n}\n",
    )
    .expect("shared");
    fs::write(
        src.join("main.shiba"),
        "fn main() {\n    println(\"main {}\", pkg::shared::twice(1))\n}\n",
    )
    .expect("main");
    fs::write(
        src.join("bin/tool.shiba"),
        "use std::env\n\nfn main() {\n    let args: Vec<String> = env::args()\n    \
         println(\"tool {} {}\", pkg::shared::twice(2), args.len())\n}\n",
    )
    .expect("tool");
    fs::write(
        src.join("extra/other.shiba"),
        "fn main() {\n    println(\"other {}\", pkg::shared::twice(3))\n}\n",
    )
    .expect("other");
    let build = shibac(dir.path(), &["build"]);
    assert_eq!(build.code, 0, "{}{}", build.stdout, build.stderr);
    let out = dir.path().join("target/shiba/debug");
    for (name, expected) in [
        ("app", "main 2"),
        ("tool", "tool 4 1"),
        ("other-tool", "other 6"),
    ] {
        let output = Command::new(out.join(crate::exe_name(name)))
            .output()
            .expect(name);
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
    }
    let run = shibac(dir.path(), &["run"]);
    assert_eq!(run.stdout.trim(), "main 2", "{}", run.stderr);
    let run = shibac(dir.path(), &["run", "--bin", "tool", "--", "a", "b"]);
    assert_eq!(run.stdout.trim(), "tool 4 3", "{}", run.stderr);
    let run = shibac(dir.path(), &["run", "--bin", "other-tool"]);
    assert_eq!(run.stdout.trim(), "other 6", "{}", run.stderr);
    // A rebuilt bin is a new file, not the one that ran rewritten.
    #[cfg(unix)]
    {
        let inode = |name: &str| {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(out.join(name)).expect(name).ino()
        };
        let before = inode("tool");
        let run = shibac(dir.path(), &["run", "--bin", "tool"]);
        assert_eq!(run.stdout.trim(), "tool 4 1", "{}", run.stderr);
        assert_ne!(inode("tool"), before);
    }
    let unknown = shibac(dir.path(), &["run", "--bin", "nope"]);
    assert_eq!(unknown.code, 2, "{}{}", unknown.stdout, unknown.stderr);
    // An error in a `[[bin]]` file is one `check` reports.
    fs::write(
        src.join("bin/tool.shiba"),
        "fn main() {\n    let x: i32 = \"no\"\n}\n",
    )
    .expect("tool");
    let check = shibac(dir.path(), &["check"]);
    assert_ne!(check.code, 0);
    assert!((check.stdout + &check.stderr).contains("E0710"));
}

/// `--tests` checks the `#[test]` functions of **every** `[[bin]]`.
///
/// The `cfg(test)` pass must run for each target, not only the last, or a
/// broken test in the first of two bins is never compiled.
#[test]
fn check_tests_covers_every_bin_not_only_the_last() {
    let broken = "fn main() {\n    println(\"x\")\n}\n\n#[test]\nfn t() {\n    \
                  let x: u8 = 300\n    assert_eq(x, 0)\n}\n";
    let fine = "fn main() {\n    println!(\"y\")\n}\n\n#[test]\nfn ok() {\n    \
               assert_eq(1u8, 1u8)\n}\n";
    // `first` is the broken one, listed first; `second` is last and fine.
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[[bin]]\nname = \"first\"\n\
         path = \"src/bin/first.shiba\"\n\n[[bin]]\nname = \"second\"\n\
         path = \"src/bin/second.shiba\"\n",
    )
    .expect("manifest");
    let bin = dir.path().join("src/bin");
    fs::create_dir_all(&bin).expect("bin");
    fs::write(bin.join("first.shiba"), broken).expect("first");
    fs::write(bin.join("second.shiba"), fine).expect("second");
    let check = shibac(dir.path(), &["check", "--tests"]);
    assert_ne!(check.code, 0, "the first bin's test must be checked");
    let shown = format!("{}{}", check.stdout, check.stderr);
    assert!(shown.contains("E0101"), "{shown}");
    // Swapping the order must not change the answer.
    fs::write(bin.join("first.shiba"), fine).expect("first");
    fs::write(bin.join("second.shiba"), broken).expect("second");
    let swapped = shibac(dir.path(), &["check", "--tests"]);
    assert_ne!(swapped.code, 0, "the last bin's test is checked too");
    let swapped_shown = format!("{}{}", swapped.stdout, swapped.stderr);
    assert!(swapped_shown.contains("E0101"), "{swapped_shown}");
    // Both fine is still clean, so the pass did not start reporting noise.
    fs::write(bin.join("second.shiba"), fine).expect("second");
    let clean = shibac(dir.path(), &["check", "--tests"]);
    assert_eq!(clean.code, 0, "{}{}", clean.stdout, clean.stderr);
}

/// A dependency whose only program is a `[[bin]]` is a
/// library with no modules, not an error.
///
/// `src/bin/d.shiba` is a program, not `bin::d`: the root package's bins are
/// left out of its module tree, and a dependency's were not, so the dependent
/// got E0403 for a `src/bin` with no `mod.shiba`. rustc accepts this shape.
#[test]
fn a_bin_only_dependency_checks_clean() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let dep = root.join("dep");
    fs::create_dir_all(dep.join("src/bin")).expect("dep src");
    fs::write(
        dep.join("shiba.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n\n[[bin]]\nname = \"d\"\n\
         path = \"src/bin/d.shiba\"\n",
    )
    .expect("dep manifest");
    fs::write(dep.join("src/bin/d.shiba"), "fn main() {}\n").expect("dep bin");
    fs::create_dir_all(root.join("src")).expect("root src");
    fs::write(
        root.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n\
         dep = { path = \"dep\" }\n",
    )
    .expect("manifest");
    fs::write(root.join("src/main.shiba"), "fn main() {}\n").expect("main");
    let check = shibac(root, &["check"]);
    assert_eq!(check.code, 0, "{}{}", check.stdout, check.stderr);
    let shown = format!("{}{}", check.stdout, check.stderr);
    assert!(!shown.contains("E0403"), "{shown}");
    // The dependency's own program still checks, so the bin was not lost.
    let own = shibac(&dep, &["check"]);
    assert_eq!(own.code, 0, "{}{}", own.stdout, own.stderr);
    // And a `src/lib.shiba` beside it is still a module of the dependency.
    fs::write(
        dep.join("src/lib.shiba"),
        "pub fn helper() -> i32 {\n    7\n}\n",
    )
    .expect("lib");
    let with_lib = shibac(root, &["check"]);
    assert_eq!(with_lib.code, 0, "{}{}", with_lib.stdout, with_lib.stderr);
}

/// Bins build on threads; `built` lines, the `--json` object, the exit
/// code and the diagnostics (the first failing program's only) are those of a
/// sequential build.
#[test]
fn parallel_bins_report_as_a_sequential_build() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[[bin]]\nname = \"one\"\n\n\
         [[bin]]\nname = \"two\"\npath = \"src/extra/two.shiba\"\n\n[[bin]]\nname = \"three\"\n\
         path = \"src/extra/three.shiba\"\n",
    )
    .expect("manifest");
    let src = dir.path().join("src");
    fs::create_dir_all(src.join("bin")).expect("bin");
    fs::create_dir_all(src.join("extra")).expect("extra");
    fs::write(
        src.join("main.shiba"),
        "fn main() {\n    println(\"main\")\n}\n",
    )
    .expect("main");
    let program = |name: &str| format!("fn main() {{\n    println(\"{name}\")\n}}\n");
    fs::write(src.join("bin/one.shiba"), program("one")).expect("one");
    fs::write(src.join("extra/two.shiba"), program("two")).expect("two");
    fs::write(src.join("extra/three.shiba"), program("three")).expect("three");
    let build = shibac(dir.path(), &["build", "--no-daemon", "--json"]);
    assert_eq!(build.code, 0, "{}{}", build.stdout, build.stderr);
    let json: serde_json::Value = serde_json::from_str(&build.stdout).expect("json");
    let paths = json["data"]["paths"].as_array().expect("paths");
    let names: Vec<&str> = paths
        .iter()
        .map(|path| {
            let name = path
                .as_str()
                .expect("path")
                .rsplit(['/', '\\'])
                .next()
                .expect("name");
            name.strip_suffix(std::env::consts::EXE_SUFFIX)
                .unwrap_or(name)
        })
        .collect();
    assert_eq!(names, ["app", "one", "two", "three"], "{}", build.stdout);
    let text = shibac(dir.path(), &["build", "--no-daemon"]);
    let built: Vec<&str> = text
        .stdout
        .lines()
        .filter(|l| l.starts_with("built "))
        .collect();
    let starts: Vec<&str> = built
        .iter()
        .map(|l| l.split(' ').nth(1).expect("name"))
        .collect();
    assert_eq!(starts, ["app", "one", "two", "three"], "{}", text.stdout);
    let out = dir.path().join("target/shiba/debug");
    for name in ["one", "two", "three"] {
        let run = Command::new(out.join(crate::exe_name(name)))
            .output()
            .expect(name);
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), name);
    }
    // Two failing bins: the first one's errors only, as a sequential build.
    let bad = "fn main() {\n    let x: i32 = \"no\"\n}\n";
    fs::write(src.join("extra/two.shiba"), bad).expect("two");
    fs::write(src.join("extra/three.shiba"), bad.replace("i32", "u8")).expect("three");
    for command in ["build", "check"] {
        let run = shibac(dir.path(), &[command, "--no-daemon"]);
        assert_eq!(run.code, 1, "{command}: {}{}", run.stdout, run.stderr);
        let all = run.stdout + &run.stderr;
        assert!(all.contains("extra/two.shiba"), "{command}: {all}");
        assert!(!all.contains("three.shiba"), "{command}: {all}");
    }
}

/// `test` and `fix` reach every `[[bin]]` file.
#[test]
fn test_and_fix_reach_every_bin_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[[bin]]\nname = \"tool\"\n\n\
         [[bin]]\nname = \"other-tool\"\npath = \"src/extra/other.shiba\"\n",
    )
    .expect("manifest");
    let src = dir.join("src");
    fs::create_dir_all(src.join("bin")).expect("bin");
    fs::create_dir_all(src.join("extra")).expect("extra");
    fs::write(
        src.join("main.shiba"),
        "fn main() {\n    println(\"main\")\n}\n",
    )
    .expect("main");
    for (file, x) in [("bin/tool.shiba", 6), ("extra/other.shiba", 7)] {
        fs::write(
            src.join(file),
            format!(
                "fn get() -> i32 {{\n    let x: i32 = {x}\n    x.bit_and(3)\n}}\n\n\
                 fn main() {{\n    println(\"{{}}\", get())\n}}\n\n\
                 #[test]\nfn gets() {{\n    assert(get() < 4, \"masked\")\n}}\n"
            ),
        )
        .expect("bin");
    }
    let test = shibac(dir, &["test"]);
    assert_eq!(test.code, 0, "{}{}", test.stdout, test.stderr);
    for name in ["tool::gets", "other-tool::gets"] {
        assert!(
            test.stdout.contains(&format!("test {name} ... ok")),
            "{}",
            test.stdout
        );
    }
    assert!(test.stdout.contains("2 passed"), "{}", test.stdout);
    let fix = shibac(dir, &["fix"]);
    assert_eq!(fix.code, 0, "{}{}", fix.stdout, fix.stderr);
    for file in ["src/bin/tool.shiba", "src/extra/other.shiba"] {
        let fixed = fs::read_to_string(src.join("..").join(file)).expect("read");
        assert!(fixed.contains("    x & 3\n"), "{file}: {fixed}");
    }
    let test = shibac(dir, &["test", "other-tool"]);
    assert!(test.stdout.contains("1 passed"), "{}", test.stdout);
}

/// A `[[bin]]`-only package (no `src/main.shiba` or `src/lib.shiba`)
/// checks clean; its own program had no root, so every module and dependency
/// was an orphan (E0403).
#[test]
fn a_bin_only_package_checks_without_orphan_modules() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (app, dep) = (tmp.path().join("app"), tmp.path().join("dep"));
    fs::create_dir_all(app.join("src/bin")).expect("bin");
    fs::create_dir_all(app.join("src/m")).expect("m");
    fs::create_dir_all(dep.join("src")).expect("dep");
    fs::write(
        dep.join("shiba.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
    )
    .expect("dep manifest");
    fs::write(
        dep.join("src/lib.shiba"),
        "pub fn frame() -> Option<(i32, i32, u32, u32)> {\n    Some((1, 2, 3, 4))\n}\n",
    )
    .expect("dep lib");
    fs::write(
        app.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n\
         dep = { path = \"../dep\" }\n\n[[bin]]\nname = \"app-bin\"\n",
    )
    .expect("manifest");
    let module = |test: &str| {
        format!("pub fn g() -> i32 {{\n    1\n}}\n\n#[test]\nfn gets() {{\n    {test}\n}}\n")
    };
    fs::write(
        app.join("src/m/mod.shiba"),
        module("assert(g() == 1, \"one\")"),
    )
    .expect("m");
    fs::write(
        app.join("src/bin/app-bin.shiba"),
        "use pkg::m::g\n\nfn main() {\n    if let Some((x, y, w, h)) = dep::frame() {\n        \
         println(\"{} {} {} {} {}\", x, y, w, h, g())\n    }\n}\n",
    )
    .expect("bin");
    for args in [
        &["check", "--no-daemon"][..],
        &["check", "--no-daemon", "--no-tests"],
    ] {
        let check = shibac(&app, args);
        let all = check.stdout + &check.stderr;
        assert_eq!(check.code, 0, "{args:?}: {all}");
        assert!(!all.contains("E0403"), "{args:?}: {all}");
        assert!(all.contains("checked app v0.1.0"), "{args:?}: {all}");
    }
    // The `cfg(test)` pass still runs, on the bin's program.
    fs::write(app.join("src/m/mod.shiba"), module("let x: i32 = \"no\"")).expect("m");
    let check = shibac(&app, &["check", "--no-daemon"]);
    let all = check.stdout + &check.stderr;
    assert_eq!(check.code, 1, "{all}");
    assert!(all.contains("E0710") && !all.contains("E0403"), "{all}");
}

#[test]
fn a_package_outside_the_tree_installs_a_shipped_package_offline() {
    let registry = tempfile::tempdir().expect("registry");
    let home = tempfile::tempdir().expect("home");
    let index = format!("file://{}", registry.path().display());
    let home_path = home.path().to_str().expect("utf-8").to_string();
    let env = [
        ("SHIBA_REGISTRY", index.as_str()),
        ("SHIBA_HOME", home_path.as_str()),
    ];

    // Publish the real first-party package, from the tree it lives in.
    let natsort = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/natsort")
        .canonicalize()
        .expect("packages/natsort");
    let published = shibac_env(&natsort, &["publish"], &env);
    assert_eq!(
        published.code, 0,
        "{}{}",
        published.stdout, published.stderr
    );
    assert!(
        registry.path().join("index/natsort.json").is_file(),
        "the index entry"
    );

    // A package outside this tree names it by version only, and `--offline`
    // reads the `file://` index rather than refusing it.
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nnatsort = \"0.1\"\n",
    )
    .expect("manifest");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("src");
    fs::write(
        src.join("main.shiba"),
        "fn main() {\n    println(\"{:?}\", natsort::compare(\"z9\", \"z10\"))\n}\n",
    )
    .expect("main");

    let run = shibac_env(dir.path(), &["run", "--offline"], &env);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.stdout.trim(), "Less");
}

#[cfg(unix)]
#[test]
fn login_keeps_the_token_private() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    let home = tempfile::tempdir().expect("home");
    let shiba = home.path().join(".shiba");
    fs::create_dir(&shiba).expect("mkdir");
    fs::set_permissions(&shiba, fs::Permissions::from_mode(0o700)).expect("chmod");
    fs::write(shiba.join("credentials.toml"), "").expect("credentials");
    fs::set_permissions(
        shiba.join("credentials.toml"),
        fs::Permissions::from_mode(0o644),
    )
    .expect("chmod");
    let mode = |path: &Path| fs::metadata(path).expect("stat").permissions().mode() & 0o777;
    let dir = tempfile::tempdir().expect("dir");

    let mut child = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(["login", "--stdin"])
        .env("SHIBA_HOME", &shiba)
        .env("SHIBA_REGISTRY", "https://registry.invalid")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"piped-token\n")
        .expect("write");
    let out = child.wait_with_output().expect("wait");
    assert!(out.status.success(), "{out:?}");
    let credentials = fs::read_to_string(shiba.join("credentials.toml")).expect("read");
    assert!(credentials.contains("\"piped-token\""), "{credentials}");
    assert_eq!(mode(&shiba), 0o700);
    assert_eq!(mode(&shiba.join("credentials.toml")), 0o600);

    // A fresh home gets the same modes.
    let fresh = home.path().join("fresh");
    let run = shibac_env(
        dir.path(),
        &["login", "t"],
        &[
            ("SHIBA_HOME", fresh.to_str().expect("utf-8")),
            ("SHIBA_REGISTRY", "https://registry.invalid"),
        ],
    );
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(mode(&fresh), 0o700);
    assert_eq!(mode(&fresh.join("credentials.toml")), 0o600);

    // A parse error never quotes the file, which holds tokens.
    fs::write(
        shiba.join("credentials.toml"),
        "tokens = secret-token-xyz\n",
    )
    .expect("corrupt");
    let run = shibac_env(
        dir.path(),
        &["login", "t"],
        &[
            ("SHIBA_HOME", shiba.to_str().expect("utf-8")),
            ("SHIBA_REGISTRY", "https://registry.invalid"),
        ],
    );
    assert_ne!(run.code, 0);
    let all = format!("{}{}", run.stdout, run.stderr);
    assert!(all.contains("not valid TOML"), "{all}");
    assert!(!all.contains("secret-token-xyz"), "{all}");

    // An existing home others can write is refused, not tightened.
    let shared = home.path().join("shared");
    fs::create_dir(&shared).expect("mkdir");
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o775)).expect("chmod");
    let run = shibac_env(
        dir.path(),
        &["login", "t"],
        &[
            ("SHIBA_HOME", shared.to_str().expect("utf-8")),
            ("SHIBA_REGISTRY", "https://registry.invalid"),
        ],
    );
    assert_ne!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let all = format!("{}{}", run.stdout, run.stderr);
    assert!(all.contains("0775"), "{all}");
    assert_eq!(mode(&shared), 0o775, "the directory is left alone");
    assert!(!shared.join("credentials.toml").exists());
}

/// A `0700` tempdir for `SHIBA_HOME`.
fn private_tempdir() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("chmod");
    }
    dir
}

/// A stand-in `curl` that records its arguments and stdin, and a `PATH` with it first.
#[cfg(unix)]
fn fake_curl(bin: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let record = bin.join("record");
    let curl = bin.join("curl");
    fs::write(
        &curl,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{0}.args'\ncat > '{0}.stdin'\necho '{{\"name\":\"left\",\"versions\":[]}}'\n",
            record.display()
        ),
    )
    .expect("curl");
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o755)).expect("chmod");
    format!("{}:{}", bin.display(), std::env::var("PATH").expect("PATH"))
}

/// Log in at `login_at`, build an app against `build_at`; the recorded `curl` stdin and argv.
#[cfg(unix)]
fn token_request(login_at: &str, build_at: &str) -> (String, String) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/registry_dep");
    let home = private_tempdir();
    let bin = tempfile::tempdir().expect("bin");
    let path = fake_curl(bin.path());
    let home_path = home.path().to_str().expect("utf-8").to_string();
    let work = tempfile::tempdir().expect("work");
    let app = work.path().join("app");
    copy_tree(&root, &app);
    let run = |args: &[&str], registry: &str| {
        shibac_env(
            &app,
            args,
            &[
                ("SHIBA_REGISTRY", registry),
                ("SHIBA_HOME", home_path.as_str()),
                ("PATH", path.as_str()),
            ],
        )
    };
    let logged = run(&["login", "tok-123"], login_at);
    assert_eq!(logged.code, 0, "{}{}", logged.stdout, logged.stderr);
    // The build fails (the index lists nothing); only the request matters.
    let _ = run(&["build"], build_at);
    (
        fs::read_to_string(bin.path().join("record.stdin")).expect("curl ran"),
        fs::read_to_string(bin.path().join("record.args")).expect("args"),
    )
}

#[cfg(unix)]
#[test]
fn a_logged_in_token_is_sent_to_an_https_registry_over_stdin() {
    // The same origin, whatever the path or the default port.
    let (stdin, args) = token_request(
        "https://registry.invalid",
        "https://Registry.invalid:443/other/path",
    );
    assert!(stdin.contains("Authorization: Bearer tok-123"), "{stdin}");
    assert!(!args.contains("tok-123"), "token on argv: {args}");
}

#[cfg(unix)]
#[test]
fn a_registry_url_the_origin_check_and_curl_could_read_differently_is_refused() {
    for url in [
        "https://{registry.invalid,evil.invalid}/",
        "https://evil.invalid@registry.invalid/",
        "https://registry.invalid\\@evil.invalid/",
        "https://registry.invalid\\.evil.invalid/",
        "https://registry.invalid:44a/",
    ] {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/registry_dep");
        let home = private_tempdir();
        let bin = tempfile::tempdir().expect("bin");
        let path = fake_curl(bin.path());
        let home_path = home.path().to_str().expect("utf-8").to_string();
        let work = tempfile::tempdir().expect("work");
        let app = work.path().join("app");
        copy_tree(&root, &app);
        let run = |args: &[&str], registry: &str| {
            shibac_env(
                &app,
                args,
                &[
                    ("SHIBA_REGISTRY", registry),
                    ("SHIBA_HOME", home_path.as_str()),
                    ("PATH", path.as_str()),
                ],
            )
        };
        let logged = run(&["login", "tok-123"], "https://registry.invalid");
        assert_eq!(logged.code, 0, "{}{}", logged.stdout, logged.stderr);
        let built = run(&["build"], url);
        assert_ne!(built.code, 0, "{url}: {}{}", built.stdout, built.stderr);
        assert!(
            built.stdout.contains("not a plain `https://host[:port]/"),
            "{url}: {}",
            built.stdout
        );
        assert!(
            !bin.path().join("record.stdin").exists() && !bin.path().join("record.args").exists(),
            "{url}: curl ran"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_token_is_not_sent_to_another_origin() {
    let (stdin, args) = token_request("https://registry.invalid", "https://other.invalid");
    assert!(!stdin.contains("tok-123"), "token sent to B: {stdin}");
    assert!(!args.contains("tok-123"), "{args}");
}

#[cfg(unix)]
#[test]
fn a_token_with_no_stored_origin_is_never_sent() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/registry_dep");
    let home = private_tempdir();
    let bin = tempfile::tempdir().expect("bin");
    let path = fake_curl(bin.path());
    let home_path = home.path().to_str().expect("utf-8").to_string();
    // The registry's name is whatever `find` gives the default.
    let work = tempfile::tempdir().expect("work");
    let app = work.path().join("app");
    copy_tree(&root, &app);
    let env = [
        ("SHIBA_REGISTRY", "https://registry.invalid"),
        ("SHIBA_HOME", home_path.as_str()),
        ("PATH", path.as_str()),
    ];
    let logged = shibac_env(&app, &["login", "tok-123"], &env);
    assert_eq!(logged.code, 0, "{}{}", logged.stdout, logged.stderr);
    // What a pre-origin `login` wrote: the token, no origin.
    fs::write(
        home.path().join("credentials.toml"),
        "[tokens]\ndefault = \"tok-123\"\n",
    )
    .expect("legacy");
    let built = shibac_env(&app, &["build"], &env);
    let stdin = fs::read_to_string(bin.path().join("record.stdin")).expect("curl ran");
    assert!(!stdin.contains("tok-123"), "{stdin}");
    assert!(!built.stdout.contains("tok-123"), "{}", built.stdout);
}

#[test]
fn publish_search_and_login_use_a_file_registry() {
    let registry = tempfile::tempdir().expect("registry");
    let home = private_tempdir();
    let index = format!("file://{}", registry.path().display());
    let home_path = home.path().to_str().expect("utf-8").to_string();
    let env = [
        ("SHIBA_REGISTRY", index.as_str()),
        ("SHIBA_HOME", home_path.as_str()),
    ];

    let dir = package("fn main() {}\n");
    let published = shibac_env(dir.path(), &["publish", "--json"], &env);
    assert_eq!(
        published.code, 0,
        "{}{}",
        published.stdout, published.stderr
    );
    let value = envelope(&published);
    assert_eq!(value["data"]["name"], "app");
    assert_eq!(value["data"]["version"], "0.1.0");

    // The tarball is content-addressed: the index records its SHA-256, and the
    // archive holds the package's manifest and sources.
    let tarball = registry.path().join("packages/app/app-0.1.0.tar");
    let bytes = fs::read(&tarball).expect("the tarball");
    let checksum = shiba_pkg::registry::checksum_of(&bytes);
    assert_eq!(value["data"]["checksum"], checksum);
    assert_eq!(bytes.len() % 512, 0, "a tar is whole blocks");
    let text = String::from_utf8_lossy(&bytes[..512]).into_owned();
    assert!(text.contains("shiba.toml"), "{text}");
    let index_text =
        fs::read_to_string(registry.path().join("index/app.json")).expect("the package index");
    assert!(index_text.contains(&checksum), "{index_text}");

    let found = shibac_env(dir.path(), &["search", "app", "--json"], &env);
    assert_eq!(found.code, 0, "{}{}", found.stdout, found.stderr);
    let value = envelope(&found);
    assert_eq!(value["data"]["packages"][0]["name"], "app");
    assert_eq!(value["data"]["packages"][0]["latest"], "0.1.0");
    let missing = shibac_env(dir.path(), &["search", "nothing", "--json"], &env);
    assert_eq!(missing.code, 0, "{}{}", missing.stdout, missing.stderr);
    assert_eq!(
        envelope(&missing)["data"]["packages"],
        serde_json::json!([])
    );

    // Publishing the same version again is refused and leaves one entry.
    let again = shibac_env(dir.path(), &["publish"], &env);
    assert_ne!(again.code, 0, "{}{}", again.stdout, again.stderr);
    assert!(
        again.stdout.contains("already published"),
        "{}{}",
        again.stdout,
        again.stderr
    );
    let listing: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(registry.path().join("index.json")).expect("the listing"),
    )
    .expect("json");
    assert_eq!(listing["packages"].as_array().expect("packages").len(), 1);
    assert_eq!(
        fs::read(&tarball).expect("the tarball"),
        bytes,
        "the first tarball is untouched"
    );

    // `login` records the token and never prints it.
    let logged = shibac_env(dir.path(), &["login", "secret-token"], &env);
    assert_eq!(logged.code, 0, "{}{}", logged.stdout, logged.stderr);
    assert!(!logged.stdout.contains("secret-token"), "{}", logged.stdout);
    let credentials =
        fs::read_to_string(home.path().join("credentials.toml")).expect("credentials");
    assert!(credentials.contains("secret-token"), "{credentials}");

    // A server that names no repository for submissions is refused.
    let refused = shibac_env(
        dir.path(),
        &["publish"],
        &[
            ("SHIBA_REGISTRY", "https://example.invalid"),
            ("SHIBA_HOME", home_path.as_str()),
        ],
    );
    assert_eq!(refused.code, 2, "{}{}", refused.stdout, refused.stderr);
    assert!(refused.stdout.contains("file://"), "{}", refused.stdout);
}

/// `publish` to a registry on GitHub prints the page that proposes the pushed
/// commit, and `yank` the page to edit.
#[cfg(unix)]
#[test]
fn publish_to_a_github_registry_proposes_a_file() {
    let home = private_tempdir();
    fs::write(
        home.path().join("config.toml"),
        "[registries.pub]\nindex = \"https://registry.invalid\"\nsubmit = \"o/r\"\n",
    )
    .expect("config");
    let bin = tempfile::tempdir().expect("bin");
    let path = fake_curl(bin.path());
    let env = [
        ("SHIBA_HOME", home.path().to_str().expect("utf-8")),
        ("PATH", path.as_str()),
    ];
    let repo = tempfile::tempdir().expect("repo");
    let pkg = repo.path().join("sub dir");
    fs::create_dir_all(pkg.join("src")).expect("src");
    fs::write(
        pkg.join("src/lib.shiba"),
        "pub fn one() -> i64 {\n    1\n}\n",
    )
    .expect("lib");
    let manifest = |rest: &str| {
        let text = format!("[package]\nname = \"left\"\nversion = \"1.2.0\"\n{rest}");
        fs::write(pkg.join("shiba.toml"), text).expect("manifest");
    };
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let refused = |why: &str| {
        let run = shibac_env(&pkg, &["publish", "--registry", "pub"], &env);
        assert_eq!(run.code, 2, "{}{}", run.stdout, run.stderr);
        assert!(run.stdout.contains(why), "{why}: {}", run.stdout);
    };
    manifest("");
    refused("needs `description`");
    manifest("description = \"d\"\nlicense = \"MIT\"\n");
    git(&["init", "-q"]);
    git(&[
        "remote",
        "add",
        "origin",
        "https://user:secret@github.com/a/b.git",
    ]);
    refused("published from a git commit");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "one"]);
    refused("not pushed");
    let commit = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/remotes/origin/main", &commit]);
    fs::write(pkg.join("new.txt"), "x").expect("new");
    refused("not committed");
    fs::remove_file(pkg.join("new.txt")).expect("remove");

    let done = shibac_env(&pkg, &["publish", "--registry", "pub", "--json"], &env);
    assert_eq!(done.code, 0, "{}{}", done.stdout, done.stderr);
    assert!(!done.stdout.contains("secret"), "{}", done.stdout);
    let data = &envelope(&done)["data"];
    assert_eq!(data["file"], "packages/left/1.2.0.toml");
    assert_eq!(
        data["contents"],
        format!("source = \"https://github.com/a/b\"\ncommit = \"{commit}\"\npath = \"sub dir\"\n")
    );
    let url = data["url"].as_str().expect("url");
    assert!(
        url.starts_with("https://github.com/o/r/new/main?filename=packages/left/1.2.0.toml&value=source%20%3D%20%22"),
        "{url}"
    );

    let yanked = shibac_env(&pkg, &["yank", "left", "1.2.0", "--registry", "pub"], &env);
    assert_eq!(yanked.code, 0, "{}{}", yanked.stdout, yanked.stderr);
    assert!(
        (yanked.stdout).contains("https://github.com/o/r/edit/main/packages/left/1.2.0.toml"),
        "{}",
        yanked.stdout
    );
}

/// The packages shipped beside `shibac` answer when the public registry does
/// not, or holds only an older version, with and without the network.
#[cfg(unix)]
#[test]
fn shipped_packages_answer_for_what_the_public_registry_lacks() {
    let install = tempfile::tempdir().expect("install");
    let shibac = install.path().join("shibac");
    crate::copy_executable(env!("CARGO_BIN_EXE_shibac"), &shibac);
    let registry = format!("file://{}", install.path().join("registry").display());
    let left = package("");
    fs::remove_file(left.path().join("src/main.shiba")).expect("remove");
    fs::write(
        left.path().join("src/lib.shiba"),
        "pub fn one() -> i64 {\n    1\n}\n",
    )
    .expect("lib");
    let text = fs::read_to_string(left.path().join("shiba.toml")).expect("manifest");
    fs::write(
        left.path().join("shiba.toml"),
        text.replace("\"app\"", "\"left\""),
    )
    .expect("manifest");
    let home = private_tempdir();
    let home_path = home.path().to_str().expect("utf-8");
    let published = shibac_env(
        left.path(),
        &["publish"],
        &[
            ("SHIBA_REGISTRY", registry.as_str()),
            ("SHIBA_HOME", home_path),
        ],
    );
    assert_eq!(
        published.code, 0,
        "{}{}",
        published.stdout, published.stderr
    );

    let bin = tempfile::tempdir().expect("bin");
    let unreachable = "#!/bin/sh\nexit 6\n";
    let older = "#!/bin/sh\ncase \"$*\" in\n  */index/left.json*) echo '{\"name\":\"left\",\"versions\":[{\"version\":\"0.0.1\",\"checksum\":\"sha256:0\"}]}' ;;\n  *) exit 22 ;;\nesac\n";
    let path = format!(
        "{}:{}",
        bin.path().display(),
        std::env::var("PATH").expect("PATH")
    );
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    for (curl, args) in [
        (unreachable, &["check"][..]),
        (unreachable, &["check", "--offline"]),
        (unreachable, &["search", "left"]),
        (older, &["check"]),
    ] {
        fs::write(bin.path().join("curl"), curl).expect("curl");
        fs::set_permissions(
            bin.path().join("curl"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .expect("chmod");
        let app = package("use left\n\nfn main() {\n    println(\"{}\", left::one())\n}\n");
        let manifest = app.path().join("shiba.toml");
        let text = fs::read_to_string(&manifest).expect("manifest");
        fs::write(
            &manifest,
            format!("{text}\n[dependencies]\nleft = \"0.1\"\n"),
        )
        .expect("manifest");
        let home = private_tempdir();
        let out = Command::new(&shibac)
            .args(args)
            .current_dir(app.path())
            .env_remove("SHIBA_REGISTRY")
            .env("SHIBA_HOME", home.path())
            .env("SHIBA_STD", &std)
            .env("SHIBA_DAEMON", "0")
            .env("PATH", &path)
            .output()
            .expect("shibac");
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {text}");
        if args[0] == "search" {
            assert!(text.contains("left 0.1.0"), "{text}");
        }
    }
}

/// `shibac` reads `std` from disk at run time, so an error inside it means the
/// binary is older than the tree: say so, once.
#[test]
fn a_std_parse_error_says_the_binary_is_stale() {
    let dir = package("fn main() {\n    println(\"hi\")\n}\n");
    let std = dir.path().join("std");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::create_dir_all(&std).expect("std");
    fs::copy(repo.join("std/shiba.toml"), std.join("shiba.toml")).expect("manifest");
    copy_tree(&repo.join("std/src"), &std.join("src"));
    let file = std.join("src/str.shiba");
    let mut text = fs::read_to_string(&file).expect("read");
    text.push_str("\nfn broken( {\n");
    fs::write(&file, text).expect("write");

    let std = std.to_str().expect("utf-8").to_string();
    let run = shibac(
        dir.path(),
        &["check", "--diag", "human", "--std-path", &std],
    );
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert_eq!(
        run.stderr
            .matches("= note: this error is inside std")
            .count(),
        1,
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("cargo build --release -p shibac"),
        "{}",
        run.stderr
    );
}

#[test]
fn version_names_the_commit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = shibac(dir.path(), &["--version"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let version = run.stdout.trim().to_string();
    assert!(
        version.starts_with(&format!("shibac {}", env!("CARGO_PKG_VERSION"))),
        "{version}"
    );
    let json = shibac(dir.path(), &["version", "--json"]);
    assert_eq!(json.code, 0, "{}", json.stderr);
    assert!(json.stdout.contains("\"commit\":"), "{}", json.stdout);
    let head = Command::new("git")
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string());
    if let Some(head) = head {
        // How much of the hash git shortens it to grows with the repository, so it
        // may differ between the build and now.
        let named = (version.split_once('('))
            .and_then(|(_, rest)| rest.split([' ', ')', '-', '+']).next())
            .unwrap_or_default();
        assert!(
            named.len() >= 7 && head.starts_with(named),
            "`--version` does not name commit {head}: {version}"
        );
        assert!(json.stdout.contains(named), "{}", json.stdout);
    }
}

/// README's version is Cargo.toml's `[workspace.package]` version, in
/// the headline and in every unpacked-tree name, and it lists every command.
#[test]
fn readme_matches_the_workspace_version_and_commands() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cargo = fs::read_to_string(root.join("Cargo.toml")).expect("Cargo.toml");
    let section = cargo.split("[workspace.package]").nth(1).expect("section");
    let version = section
        .lines()
        .find_map(|l| l.strip_prefix("version = "))
        .expect("version")
        .trim_matches('"');
    let readme = fs::read_to_string(root.join("README.md")).expect("README.md");
    assert!(
        readme
            .replace('\n', " ")
            .contains(&format!("This is v{version} ")),
        "headline is not v{version}"
    );
    for part in readme
        .split("shibalang-")
        .skip(1)
        .filter(|p| !p.starts_with('<'))
    {
        let named = part.split('-').next().unwrap_or_default();
        assert_eq!(named, version, "README names `shibalang-{named}-...`");
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let help = shibac(dir.path(), &["--help"]).stdout;
    let commands = help
        .split("Commands:")
        .nth(1)
        .and_then(|t| t.split("Options:").next());
    for name in commands
        .expect("commands")
        .lines()
        .filter_map(|l| l.split_whitespace().next())
    {
        if name != "help" {
            assert!(
                readme.contains(&format!("shibac {name}")),
                "README lacks `shibac {name}`"
            );
        }
    }
}

/// A plain build never prints the stale-binary marker for its own commit.
#[test]
fn version_is_not_marked_dirty_for_a_current_build() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = shibac(dir.path(), &["--version"]);
    assert!(!run.stdout.contains("dirty"), "{}", run.stdout);
}

/// Copy the tree at `from` into `to`.
pub fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("mkdir");
    for entry in fs::read_dir(from).expect("read_dir") {
        let entry = entry.expect("entry");
        let path = entry.path();
        let target = to.join(entry.file_name());
        if path.is_dir() {
            copy_tree(&path, &target);
        } else {
            fs::copy(&path, &target).expect("copy");
        }
    }
}

/// `pkg::` inside a dependency is that dependency; failed with E0405
/// before.
#[test]
fn dependencies_import_their_own_modules() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let work = tempfile::tempdir().expect("work");
    let app = work.path().join("tests/pkg/dep_imports");
    copy_tree(&repo.join("tests/pkg/dep_imports"), &app);
    #[cfg(unix)]
    std::os::unix::fs::symlink(repo.join("packages"), work.path().join("packages"))
        .expect("link packages");
    // A symlink needs Developer Mode on Windows.
    #[cfg(not(unix))]
    copy_tree(&repo.join("packages"), &work.path().join("packages"));
    let run = shibac(&app, &["run"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let sum = "8f434346648f6b96df89dda901c5176b10a6d83961dd3c1ac88b59b2dc327aa4";
    let expected = format!(
        "6869\naGk=\naGk\n01fe\n3633523372\ntrue\n{sum}\n2\n{sum}\n{}\n",
        sum.to_uppercase()
    );
    assert_eq!(run.stdout, expected);
}

/// A dependency cannot name the consumer's top-level items; ran before.
#[test]
fn a_dependency_cannot_name_a_consumer_item() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let work = tempfile::tempdir().expect("work");
    let app = work.path().join("tests/pkg/dep_names_consumer");
    copy_tree(&repo.join("tests/pkg/dep_names_consumer"), &app);
    let run = shibac(&app, &["run"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    // A `run`'s diagnostics are on stderr, its stdout is the program's.
    assert!(run.stderr.contains("E0409"), "{}", run.stderr);
    assert!(run.stderr.contains("cannot find `util`"), "{}", run.stderr);
}

/// `app` uses `mid`, which uses `inner`; `app` runs `main`.
fn layered(main: &str) -> TempDir {
    let dir = package(main);
    let root = dir.path();
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nmid = { path = \"mid\" }\n";
    fs::write(root.join("shiba.toml"), manifest).expect("manifest");
    let util = "pub fn name() -> i32 {\n    100\n}\n";
    fs::write(root.join("src/util.shiba"), util).expect("util");
    for (name, toml, lib) in [
        (
            "mid",
            "[dependencies]\ninner = { path = \"../inner\" }\n",
            "pub fn name() -> i32 {\n    inner::name() + 10\n}\n",
        ),
        ("inner", "", "pub fn name() -> i32 {\n    1\n}\n"),
    ] {
        fs::create_dir_all(root.join(name).join("src")).expect("src");
        let head = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n{toml}");
        fs::write(root.join(name).join("shiba.toml"), head).expect("manifest");
        fs::write(root.join(name).join("src/lib.shiba"), lib).expect("lib");
    }
    dir
}

/// A `use` binding wins over a package of the same name; printed 12
/// before.
#[test]
fn a_use_binding_shadows_a_package_name() {
    let dir = layered(
        "use pkg::util as inner\n\nfn main() {\n    println(\"{}\", inner::name() + mid::name())\n}\n",
    );
    let run = shibac(dir.path(), &["run"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.stdout, "111\n");
}

/// A package names only the dependencies its manifest lists; ran
/// before.
#[test]
fn a_transitive_dependency_is_not_a_path_root() {
    let dir = layered("fn main() {\n    println(\"{}\", inner::name())\n}\n");
    let run = shibac(dir.path(), &["run"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    // A `run`'s diagnostics are on stderr, its stdout is the program's.
    assert!(run.stderr.contains("cannot find `inner`"), "{}", run.stderr);
    assert!(!run.stderr.contains("\"text\":\"inner\""), "{}", run.stderr);
}

#[test]
fn requirements_on_one_package_unify() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/registry_unify");
    let registry = tempfile::tempdir().expect("registry");
    let home = tempfile::tempdir().expect("home");
    let index = format!("file://{}", registry.path().display());
    let home_path = home.path().to_str().expect("utf-8").to_string();
    let env = [
        ("SHIBA_REGISTRY", index.as_str()),
        ("SHIBA_HOME", home_path.as_str()),
    ];
    for version in ["1.0.0", "1.1.0", "1.2.0"] {
        let run = shibac_env(&root.join(format!("left-{version}")), &["publish"], &env);
        assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    }
    let work = tempfile::tempdir().expect("work");
    let app = work.path().join("app");
    copy_tree(&root, &app);
    // `left = "1"` and mid's `left = "<1.2"` both take 1.1.0.
    let built = shibac_env(&app, &["build"], &env);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let lock = fs::read_to_string(app.join("shiba.lock")).expect("lockfile");
    assert!(lock.contains("version = \"1.1.0\""), "{lock}");
    assert_eq!(lock.matches("name = \"left\"").count(), 1, "{lock}");
}

#[test]
fn update_recovers_from_a_changed_registry_checksum() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/registry_dep");
    let registry = tempfile::tempdir().expect("registry");
    let home = tempfile::tempdir().expect("home");
    let index = format!("file://{}", registry.path().display());
    let home_path = home.path().to_str().expect("utf-8").to_string();
    let env = [
        ("SHIBA_REGISTRY", index.as_str()),
        ("SHIBA_HOME", home_path.as_str()),
    ];
    let work = tempfile::tempdir().expect("work");
    let left = work.path().join("left");
    copy_tree(&root.join("left-1.2.0"), &left);
    let run = shibac_env(&left, &["publish"], &env);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let app = work.path().join("app");
    copy_tree(&root, &app);
    let built = shibac_env(&app, &["build"], &env);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);

    // The registry now holds different bytes for the same version.
    fs::remove_dir_all(registry.path()).expect("reset registry");
    let mut lib = fs::read_to_string(left.join("src/lib.shiba")).expect("lib");
    lib.push_str("\n// changed\n");
    fs::write(left.join("src/lib.shiba"), lib).expect("edit");
    let run = shibac_env(&left, &["publish"], &env);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);

    let stale = shibac_env(&app, &["build"], &env);
    assert_ne!(stale.code, 0, "the old pin must not match");
    assert!(stale.stdout.contains("E1002"), "{}", stale.stdout);
    let updated = shibac_env(&app, &["update"], &env);
    assert_eq!(updated.code, 0, "{}{}", updated.stdout, updated.stderr);
    let rebuilt = shibac_env(&app, &["build"], &env);
    assert_eq!(rebuilt.code, 0, "{}{}", rebuilt.stdout, rebuilt.stderr);
}

#[test]
fn an_edited_registry_cache_is_unpacked_again() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/registry_dep");
    let registry = tempfile::tempdir().expect("registry");
    let home = tempfile::tempdir().expect("home");
    let index = format!("file://{}", registry.path().display());
    let home_path = home.path().to_str().expect("utf-8").to_string();
    let env = [
        ("SHIBA_REGISTRY", index.as_str()),
        ("SHIBA_HOME", home_path.as_str()),
    ];
    let run = shibac_env(&root.join("left-1.2.0"), &["publish"], &env);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let work = tempfile::tempdir().expect("work");
    let app = work.path().join("app");
    copy_tree(&root, &app);
    let built = shibac_env(&app, &["build"], &env);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);

    let cached: Vec<_> = fs::read_dir(home.path().join("registry"))
        .expect("cache")
        .map(|entry| {
            entry
                .expect("entry")
                .path()
                .join("src/left-1.2.0/src/lib.shiba")
        })
        .filter(|path| path.is_file())
        .collect();
    assert_eq!(cached.len(), 1, "{cached:#?}");
    let original = fs::read_to_string(&cached[0]).expect("lib");
    fs::write(&cached[0], "tampered !!\n").expect("edit the cache");

    let run = shibac_env(&app, &["run", "--locked"], &env);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(fs::read_to_string(&cached[0]).expect("lib"), original);
}

#[test]
fn a_registry_dependency_is_installed_and_locked() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/registry_dep");
    let registry = tempfile::tempdir().expect("registry");
    let home = tempfile::tempdir().expect("home");
    let index = format!("file://{}", registry.path().display());
    let home_path = home.path().to_str().expect("utf-8").to_string();
    let env = [
        ("SHIBA_REGISTRY", index.as_str()),
        ("SHIBA_HOME", home_path.as_str()),
    ];
    for version in ["1.0.0", "1.2.0"] {
        let run = shibac_env(&root.join(format!("left-{version}")), &["publish"], &env);
        assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    }

    // Build a copy, so the fixture stays clean and `target/` lands in the temp.
    let work = tempfile::tempdir().expect("work");
    let app = work.path().join("app");
    copy_tree(&root, &app);
    let built = shibac_env(&app, &["build"], &env);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let lock = fs::read_to_string(app.join("shiba.lock")).expect("lockfile");
    assert!(lock.contains("version = \"1.2.0\""), "{lock}");
    assert!(
        // A TOML string: a Windows path's backslashes are escaped in it.
        lock.contains(&format!(
            "source = \"registry+{}\"",
            index.replace('\\', "\\\\")
        )),
        "{lock}"
    );
    assert!(!lock.contains("1.0.0"), "the highest match wins: {lock}");

    // The tarball is unpacked under the cache, keyed by the registry's hash.
    let cache = home.path().join("registry");
    let cached: Vec<_> = fs::read_dir(&cache)
        .expect("cache")
        .map(|entry| {
            entry
                .expect("entry")
                .path()
                .join("src/left-1.2.0/shiba.toml")
        })
        .filter(|path| path.is_file())
        .collect();
    assert_eq!(cached.len(), 1, "{cached:#?}");

    let run = shibac_env(&app, &["run"], &env);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains("hello from the registry"),
        "{}",
        run.stdout
    );

    // A warm cache serves `--offline`; a cold one still reads a `file://`
    // index, because that is a directory and not the network.
    let offline = shibac_env(&app, &["build", "--offline"], &env);
    assert_eq!(offline.code, 0, "{}{}", offline.stdout, offline.stderr);
    let cold = tempfile::tempdir().expect("cold");
    let cold_home = cold.path().to_str().expect("utf-8").to_string();
    let cold_env = [
        ("SHIBA_REGISTRY", index.as_str()),
        ("SHIBA_HOME", cold_home.as_str()),
        ("SHIBA_OFFLINE", "1"),
    ];
    let cold_build = shibac_env(&app, &["build"], &cold_env);
    assert_eq!(
        cold_build.code, 0,
        "{}{}",
        cold_build.stdout, cold_build.stderr
    );
    // An index that needs the network is refused, and says why.
    let remote_env = [
        ("SHIBA_REGISTRY", "https://registry.invalid"),
        ("SHIBA_HOME", cold_home.as_str()),
        ("SHIBA_OFFLINE", "1"),
    ];
    let refused = shibac_env(&app, &["build"], &remote_env);
    assert_ne!(refused.code, 0, "{}{}", refused.stdout, refused.stderr);
    let text = refused.stdout + &refused.stderr;
    assert!(text.contains("--offline"), "{text}");

    // A plain build keeps the pinned version; `update` moves to the newest.
    let newer = work.path().join("left-1.3.0");
    fs::create_dir_all(newer.join("src")).expect("src");
    fs::write(
        newer.join("shiba.toml"),
        "[package]\nname = \"left\"\nversion = \"1.3.0\"\n",
    )
    .expect("manifest");
    fs::write(
        newer.join("src/lib.shiba"),
        "pub fn name() -> i64 {\n    11\n}\n",
    )
    .expect("lib");
    let published = shibac_env(&newer, &["publish"], &env);
    assert_eq!(
        published.code, 0,
        "{}{}",
        published.stdout, published.stderr
    );
    let built = shibac_env(&app, &["build"], &env);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let lock = fs::read_to_string(app.join("shiba.lock")).expect("lockfile");
    assert!(lock.contains("1.2.0"), "a build honours the lock: {lock}");
    let updated = shibac_env(&app, &["update"], &env);
    assert_eq!(updated.code, 0, "{}{}", updated.stdout, updated.stderr);
    let lock = fs::read_to_string(app.join("shiba.lock")).expect("lockfile");
    assert!(lock.contains("1.3.0"), "{lock}");
}

#[test]
fn a_cpp_header_is_bound_through_shims() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/cpp_import");
    let check = shibac(&root, &["check", "--json"]);
    // The bindings need libclang and the shims need `c++`; a machine without
    // either says so rather than failing here.
    for code in ["E1014", "E1016"] {
        if check.stdout.contains(code) || check.stderr.contains(code) {
            eprintln!("skipping: {code}: {}{}", check.stdout, check.stderr);
            return;
        }
    }
    assert_eq!(check.code, 0, "{}{}", check.stdout, check.stderr);
    let value = envelope(&check);
    let warning = value["diagnostics"][0]["message"]
        .as_str()
        .unwrap_or_default();
    // An overload set and a template have no single signature.
    assert!(warning.contains("twice"), "{warning}");
    assert!(warning.contains("identity"), "{warning}");
    let run = shibac(&root, &["run"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let lines: Vec<&str> = run.stdout.lines().take(7).collect();
    assert_eq!(
        lines,
        vec![
            "add 5",
            "scale 3",
            "kind 1",
            "twice 8",
            // A class is an opaque handle: `new`, a `&mut self` method, and
            // two `const` ones.
            "counter 15",
            "get 15",
            "doubled 30",
        ]
    );
}

#[test]
fn a_python_module_is_bound_and_called() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/python_import");
    let run = shibac(&root, &["run"]);
    // The bindings need `python3` and the link needs `python3-config`; a
    // machine without either says so rather than failing here.
    for code in ["E1014", "E1016"] {
        if run.stdout.contains(code) || run.stderr.contains(code) {
            eprintln!("skipping: {code}: {}{}", run.stdout, run.stderr);
            return;
        }
    }
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let lines: Vec<&str> = run.stdout.lines().take(8).collect();
    assert_eq!(
        lines,
        vec![
            "add 5",
            "scale 5",
            "label hi world",
            // A builtin with no annotations takes and returns a `PyObject`.
            "sqrt 4",
            // A raised exception is the `Err` the caller sees.
            "boom failed: boom",
            // A NUL inside a string is no panic.
            "length 3",
            // `as_string` keeps what follows a NUL.
            "echo 3",
            "nothing ok",
        ]
    );
    let generated = fs::read_dir(root.join("target/shiba/debug/.python"))
        .expect("the generated bindings")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "shiba"))
        .map(|path| fs::read_to_string(&path).expect("the generated source"))
        .collect::<Vec<_>>()
        .join("\n");
    for expected in [
        "pub fn add(gil: &python::Gil, a: i64, b: i64) -> python::PyResult<i64>",
        "args.push(python::new_int(gil, a))",
        "pub fn nothing(gil: &python::Gil) -> python::PyResult<()>",
        "pub fn sqrt(gil: &python::Gil, x: &python::PyObject) -> python::PyResult<python::PyObject>",
    ] {
        assert!(generated.contains(expected), "{expected} is not in:\n{generated}");
    }
}

#[test]
fn a_rust_crate_is_built_and_linked() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/rust_import");
    let run = shibac(&root, &["run"]);
    // The staticlib needs `cargo` and the bindings need libclang; a machine
    // without either says so rather than failing here.
    for code in ["E1014", "E1016"] {
        if run.stdout.contains(code) || run.stderr.contains(code) {
            eprintln!("skipping: {code}: {}{}", run.stdout, run.stderr);
            return;
        }
    }
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let lines: Vec<&str> = run.stdout.lines().take(3).collect();
    assert_eq!(lines, vec!["add 5", "pair 7 12", "scale 3"]);
}

#[test]
fn update_reports_the_lockfile_state() {
    let dir = package("fn main() {}\n");
    let run = shibac(dir.path(), &["update"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("shiba.lock"), "{}", run.stdout);
}

#[test]
fn a_c_header_becomes_a_module() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/c_import");
    let run = shibac(&root, &["check", "--json"]);
    let value = envelope(&run);
    let codes: Vec<String> = value["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|diag| diag["code"].as_str().unwrap_or_default().to_string())
        .collect();
    // A machine without libclang cannot generate bindings. The fixture then
    // reports `E1016` instead of checking, which is a property of the machine
    // rather than of the compiler, so the test says so and stops.
    if codes.iter().any(|code| code == "E1016") {
        eprintln!("skipping: no libclang: {}", run.stdout);
        return;
    }
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    // The header's variadic function is bound to nothing, and the import says so.
    assert_eq!(codes, vec![String::from("W0005")], "{}", run.stdout);
    let warning = &value["diagnostics"][0];
    let message = warning["message"].as_str().unwrap_or_default();
    assert!(message.contains("clib_sum"), "{message}");

    let generated = fs::read_dir(root.join("target/shiba/debug/.cimport"))
        .expect("the generated bindings")
        .map(|entry| entry.expect("an entry").path())
        .find(|path| path.extension().is_some_and(|ext| ext == "shiba"))
        .expect("a generated file");
    let text = fs::read_to_string(&generated).expect("the generated source");
    for expected in [
        "pub struct Point",
        "pub x: i32",
        "pub type Color = i32",
        "pub const GREEN: Color = 1",
        "fn point_norm(arg0: *const Point) -> i32",
        "fn point_apply(arg0: *mut Point, arg1: fn(*mut Point, *mut u8) -> i32, arg2: *mut u8)",
        "Skipped `clib_sum`",
    ] {
        assert!(text.contains(expected), "{expected} is not in:\n{text}");
    }
}

#[test]
fn add_writes_a_c_dependency() {
    let dir = package("fn main() {}\n");
    let added = shibac(
        dir.path(),
        &[
            "add",
            "clib",
            "--c",
            "--header",
            "clib.h",
            "--include",
            "include",
            "--sources",
            "src/clib.c",
        ],
    );
    assert_eq!(added.code, 0, "{}{}", added.stdout, added.stderr);
    let text = fs::read_to_string(dir.path().join("shiba.toml")).expect("the manifest");
    assert!(text.contains("[dependencies.c]"), "{text}");
    assert!(
        text.contains(
            "clib = { header = \"clib.h\", sources = [\"src/clib.c\"], include = [\"include\"] }"
        ),
        "{text}"
    );
    // The manifest still parses, and the entry is a C dependency.
    let (manifest, sink) = shiba_pkg::Manifest::parse(&text, shiba_span::FileId(0));
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let manifest = manifest.expect("a manifest");
    assert_eq!(manifest.c_deps.len(), 1);
    assert_eq!(manifest.c_deps[0].header, "clib.h");

    // Without `--path` or `--c`, `add` says what it needs.
    let bare = shibac(dir.path(), &["add", "left"]);
    assert_eq!(bare.code, 2, "{}{}", bare.stdout, bare.stderr);
}

#[test]
fn add_writes_a_rust_dependency() {
    let dir = package("fn main() {}\n");
    let added = shibac(
        dir.path(),
        &[
            "add",
            "rustlib",
            "--rust",
            "--path",
            "rustlib",
            "--header",
            "rustlib.h",
        ],
    );
    assert_eq!(added.code, 0, "{}{}", added.stdout, added.stderr);
    let text = fs::read_to_string(dir.path().join("shiba.toml")).expect("the manifest");
    assert!(text.contains("[dependencies.rust]"), "{text}");
    assert!(
        text.contains("rustlib = { path = \"rustlib\", header = \"rustlib.h\" }"),
        "{text}"
    );
    let (manifest, sink) = shiba_pkg::Manifest::parse(&text, shiba_span::FileId(0));
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let manifest = manifest.expect("a manifest");
    assert_eq!(manifest.rust_deps.len(), 1);
    assert_eq!(manifest.rust_deps[0].header.as_deref(), Some("rustlib.h"));

    // `--rust` needs the crate directory, and `--header` needs a language.
    let bare = shibac(dir.path(), &["add", "other", "--rust"]);
    assert_eq!(bare.code, 2, "{}{}", bare.stdout, bare.stderr);
    let header = shibac(dir.path(), &["add", "other", "--header", "x.h"]);
    assert_eq!(header.code, 2, "{}{}", header.stdout, header.stderr);
}

#[test]
fn a_c_library_is_compiled_and_linked() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/c_import");
    let run = shibac(&root, &["run"]);
    if run.stdout.contains("E1016") || run.stderr.contains("E1016") {
        eprintln!("skipping: no libclang: {}{}", run.stdout, run.stderr);
        return;
    }
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    // A struct by pointer, an enum, a `#define` and a callback function pointer.
    // The import's `W0005` for the variadic function follows the program's output.
    let lines: Vec<&str> = run.stdout.lines().take(6).collect();
    assert_eq!(
        lines,
        vec![
            "version 3",
            "define 3",
            "norm 9",
            "scale 8",
            "color 1",
            "x 6"
        ]
    );
}

#[test]
fn a_missing_c_header_is_e1016() {
    let dir = package("import c \"no_such_header.h\" as c\n\nfn main() {}\n");
    let run = shibac(dir.path(), &["check", "--json"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    let codes: Vec<String> = envelope(&run)["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|diag| diag["code"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(codes, vec![String::from("E1016")], "{}", run.stdout);
}

#[test]
fn cfg_out_test_fns_are_not_collected() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/cfg_test");
    let run = shibac(&root, &["test", "--json"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let value = envelope(&run);
    assert_eq!(value["data"]["passed"], 2, "{}", run.stdout);
    assert_eq!(value["data"]["failed"], 0, "{}", run.stdout);
}

/// A test's record carries its own wall time, not a zero, and the
/// human summary names the tests that took a second or more.
#[test]
fn a_test_record_carries_its_wall_time() {
    let dir = package(
        "use std::thread\nuse std::time::Duration\n\n\
         #[test]\nfn slow() {\n    thread::sleep(Duration::from_millis(1050))\n}\n\n\
         #[test]\nfn fast() {}\n\n\
         fn main() {}\n",
    );
    let run = shibac(dir.path(), &["test", "--json"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let value = envelope(&run);
    let events = value["data"]["events"].as_array().expect("events").clone();
    let ms = |wanted: &str| -> f64 {
        events
            .iter()
            .find(|event| {
                event["status"] == "pass"
                    && event["name"]
                        .as_str()
                        .is_some_and(|name| name.ends_with(wanted))
            })
            .and_then(|event| event["duration_ms"].as_f64())
            .unwrap_or_else(|| panic!("no record for {wanted}: {events:?}"))
    };
    let slow = ms("::slow");
    assert!(slow >= 1050.0, "a 1050 ms sleep recorded {slow} ms");
    assert!(
        slow > ms("::fast"),
        "a test that returns at once took {slow} ms"
    );
    let human = shibac(dir.path(), &["test"]);
    assert_eq!(human.code, 0, "{}{}", human.stdout, human.stderr);
    assert!(
        human.stdout.contains("slowest: ") && human.stdout.contains("::slow "),
        "{}",
        human.stdout
    );
}

#[test]
fn doc_tests_run_from_doc_comments() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/doctest");
    let run = shibac(&root, &["test", "--json"]);
    // One fence asserts a falsehood, so the run reports it and exits one.
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    let value = envelope(&run);
    assert_eq!(value["data"]["passed"], 4, "{}", run.stdout);
    assert_eq!(value["data"]["failed"], 1, "{}", run.stdout);
    assert_eq!(value["data"]["ignored"], 1, "{}", run.stdout);
    let events = value["data"]["events"].as_array().expect("events").clone();
    let names = |status: &str| -> Vec<String> {
        events
            .iter()
            .filter(|event| event["status"] == status)
            .map(|event| event["name"].as_str().unwrap_or_default().to_string())
            .collect()
    };
    // `(line N)` is the line of the opening fence in the doc comment.
    let text = fs::read_to_string(root.join("src/main.shiba")).expect("main.shiba");
    let fence = text
        .lines()
        .position(|line| line.contains("```shiba"))
        .expect("a fence")
        + 1;
    let passed = names("pass");
    for expected in [
        format!("doc src/main.shiba::add (line {fence})"),
        String::from("doc src/math.shiba::double (line 3)"),
        // A fence that writes its own `main` runs that function's body.
        String::from("doc src/math.shiba::triple (line 12)"),
        // `should_panic` passes only because the run aborts.
        String::from("doc src/math.shiba::boom (line 23)"),
    ] {
        assert!(passed.contains(&expected), "{passed:?}");
    }
    assert_eq!(
        names("ignored"),
        vec![String::from("doc src/main.shiba::later (line 21)")]
    );
    let failed: Vec<&serde_json::Value> = events
        .iter()
        .filter(|event| event["status"] == "fail")
        .collect();
    assert_eq!(failed.len(), 1, "{}", run.stdout);
    assert_eq!(failed[0]["name"], "doc src/main.shiba::zero (line 12)");
    assert!(
        failed[0]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("left=0"),
        "{}",
        failed[0]
    );
}

/// A doc test is compiled as written, so its items have their plain names: it may give the
/// library a function that this declares, and two may not define one name.
#[test]
fn doc_tests_have_plain_names() {
    let dir = package("fn main() {\n}\n");
    fs::remove_file(dir.path().join("src/main.shiba")).expect("remove");
    let test = |examples: &str| {
        let library = format!("mod raw {{\n    extern \"c\" {{\n        #[export(name = \"app_hook\")]\n        fn raw_hook() -> i32\n    }}\n    pub fn call() -> i32 {{\n        unsafe {{ raw_hook() }}\n    }}\n}}\n\n{examples}pub fn run() -> i32 {{\n    raw::call()\n}}\n");
        fs::write(dir.path().join("src/lib.shiba"), library).expect("write");
        let run = shibac(dir.path(), &["test"]);
        (run.code, format!("{}{}", run.stdout, run.stderr))
    };
    let example = |code: &str| format!("/// ```shiba\n{code}/// ```\n///\n");
    let hook = "/// #[export(name = \"app_hook\")]\n/// extern \"c\" fn hook() -> i32 {\n///     42\n/// }\n";
    let program = example(&format!(
        "{hook}/// fn main() {{\n///     assert_eq(pkg::run(), 42)\n/// }}\n"
    ));
    let body = example(&format!("{hook}/// assert_eq(pkg::run(), 42)\n"));
    // Items alone, which the hook's name then has once.
    let items = example(hook);
    let foreign = example("/// extern \"c\" {\n///     #[export(name = \"labs\")]\n///     fn toupper(x: i64) -> i64\n/// }\n/// assert_eq(unsafe { toupper(-97) }, 97)\n");
    for own in [&program, &body, &items] {
        let (code, said) = test(&format!("{own}{foreign}"));
        assert!(code == 0 && said.contains("2 passed"), "{own}: {said}");
    }
    let (code, said) = test(&format!("{program}{body}"));
    assert!(
        code != 0 && said.contains("two items have the plain name `app_hook`"),
        "{said}"
    );
    let (code, said) = test(&example(
        "/// #[export]\n/// fn c(x: &str) {\n/// }\n/// let v = 1\n",
    ));
    assert!(code != 0 && said.contains("E0601"), "{said}");
}

#[test]
fn test_failure_exits_one() {
    let dir = package(concat!(
        "#[test]\n",
        "fn breaks() {\n",
        "    assert(1 == 2, \"one is not two\")\n",
        "}\n",
        "\n",
        "fn main() {\n",
        "    return\n",
        "}\n",
    ));
    let run = shibac(dir.path(), &["test", "--json"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    let value = envelope(&run);
    assert_eq!(value["ok"], false);
    let last = value["data"]["events"]
        .as_array()
        .and_then(|events| events.last())
        .expect("a record");
    assert_eq!(last["name"], "app::breaks");
    assert_eq!(last["status"], "fail");
}

#[test]
fn rv_every_test_runs_past_failures() {
    let dir = package(concat!(
        "#[test]\n",
        "fn a() {\n",
        "    assert(1 + 1 == 2, \"sum\")\n",
        "}\n",
        "\n",
        "#[test]\n",
        "fn b() {\n",
        "    assert(1 == 2, \"one is not two\")\n",
        "}\n",
        "\n",
        "#[test]\n",
        "fn c() {\n",
        "    panic(\"boom\")\n",
        "}\n",
        "\n",
        "#[test]\n",
        "fn d() {\n",
        "    assert(true, \"ok\")\n",
        "}\n",
        "\n",
        "fn main() {\n",
        "    return\n",
        "}\n",
    ));
    let human = shibac(dir.path(), &["test"]);
    assert_eq!(human.code, 1, "{}{}", human.stdout, human.stderr);
    for line in [
        "test app::a ... ok",
        "test app::b ... FAILED",
        "test app::c ... FAILED",
        "test app::d ... ok",
        "app::b: one is not two at src/main.shiba:8:5",
        "app::c: boom at src/main.shiba:13:5",
        "2 passed; 2 failed; 0 ignored",
    ] {
        assert!(human.stdout.contains(line), "{line}\n{}", human.stdout);
    }

    let run = shibac(dir.path(), &["test", "--json"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    let value = envelope(&run);
    assert_eq!(value["data"]["passed"], 2, "{}", run.stdout);
    assert_eq!(value["data"]["failed"], 2, "{}", run.stdout);
    let done: Vec<_> = value["data"]["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter(|event| event["status"] != "running")
        .map(|event| {
            (
                event["name"].as_str().unwrap_or("").to_string(),
                event["status"].as_str().unwrap_or("").to_string(),
                event["message"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    assert_eq!(done.len(), 4, "{}", run.stdout);
    assert_eq!(done[0].1, "pass");
    assert_eq!(done[1].2, "one is not two at src/main.shiba:8:5");
    assert_eq!(done[2].2, "boom at src/main.shiba:13:5");
    assert_eq!(done[3].1, "pass");
}

/// The only test that runs std's own: they use fixed paths under `std/target`.
/// Every std body is type-checked too.
#[test]
fn std_tests_pass() {
    let std_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let run = shibac_env(&std_dir, &["test", "--json"], &[("SHIBA_CHECK_STD", "1")]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let passed = run
        .stderr
        .lines()
        .filter(|line| line.contains("\"status\":\"pass\""))
        .count();
    assert!(passed >= 40, "{passed} std tests passed");
}

/// `r"windows"` is a string as well: it was no answer, and the item stayed.
#[test]
fn a_cfg_value_may_be_a_raw_string() {
    let one =
        |when: &str, value: i32| format!("#[cfg({when})]\nfn one() -> i32 {{\n    {value}\n}}\n\n");
    let os = format!("target_os = r#\"{}\"#", std::env::consts::OS);
    let text = one(&os, 1)
        + &one(&format!("not({os})"), 2)
        + "fn main() {\n    println(\"{}\", one())\n}\n";
    let run = shibac(package(&text).path(), &["run"]);
    assert_eq!(run.stdout.trim(), "1", "{}", run.stderr);
}

/// `cfg(target_env)` is what rustc says, for each target and for this machine.
#[test]
fn cfg_target_env_follows_the_target() {
    let env = |name: &str| {
        format!(
            "#[cfg(target_env = \"{name}\")]\nfn env() -> &'static str {{\n    \"{name}\"\n}}\n\n"
        )
    };
    let names = ["gnu", "musl", "msvc", "p1", ""];
    let text: String = names.iter().map(|name| env(name)).collect();
    let main = "fn main() {\n    println(\"<{}> {}\", env(), cfg(target_env = \"sgx\"))\n}\n";
    let dir = package(&format!("{text}{main}"));
    let run = shibac(dir.path(), &["run"]);
    let host = if cfg!(target_env = "msvc") {
        "msvc"
    } else if cfg!(target_env = "gnu") {
        "gnu"
    } else if cfg!(target_env = "musl") {
        "musl"
    } else {
        ""
    };
    assert_eq!(
        run.stdout.trim(),
        format!("<{host}> false"),
        "{}",
        run.stderr
    );
    for (target, wanted) in [
        ("x86_64-pc-windows-msvc", "msvc"),
        ("aarch64-unknown-linux-gnu", "gnu"),
        ("armv7-unknown-linux-gnueabihf", "gnu"),
        ("x86_64-unknown-linux-musl", "musl"),
        ("aarch64-apple-darwin", ""),
        ("wasm32-wasip1", "p1"),
        ("wasm32-wasip2", "p2"),
        ("aarch64-apple-ios-sim", "sim"),
    ] {
        for (name, code) in [(wanted, 0), ("sgx", 1)] {
            let dir = package(&format!(
                "{}fn main() {{\n    println(\"{{}}\", env())\n}}\n",
                env(name)
            ));
            let run = shibac(dir.path(), &["check", "--target", target]);
            assert_eq!(
                run.code, code,
                "{target} {name}: {}{}",
                run.stdout, run.stderr
            );
        }
    }
}

/// A constant too wide for a 32-bit `usize`, or a mistake in another system's part, shows only
/// when all of std is checked.
#[test]
fn std_checks_for_every_target() {
    let dir = package("fn main() {}\n");
    for target in [
        "wasm32-wasip1",
        "x86_64-pc-windows-msvc",
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "aarch64-apple-darwin",
    ] {
        let args = ["check", "--target", target];
        let run = shibac_env(dir.path(), &args, &[("SHIBA_CHECK_STD", "1")]);
        assert_eq!(run.code, 0, "{target}: {}{}", run.stdout, run.stderr);
    }
}

/// A test's paused clock is its process's, so tests running beside it
/// (forked or spawned) keep the real clock.
#[test]
fn a_paused_clock_does_not_reach_parallel_tests() {
    let dir = package(concat!(
        "use std::time::Duration\n",
        "use std::time::Instant\n",
        "use std::time::SystemTime\n",
        "fn busy(span: Duration) {\n",
        "    let start = SystemTime::now()\n",
        "    while SystemTime::now().duration_since(start).unwrap_or(Duration::ZERO) < span {}\n",
        "}\n",
        "#[test]\n",
        "fn paused() {\n",
        "    let _paused = std::time::testing::pause()\n",
        "    let start = Instant::now()\n",
        "    std::thread::sleep(Duration::from_secs(3600))\n",
        "    busy(Duration::from_millis(400))\n",
        "    assert_eq(start.elapsed(), Duration::from_secs(3600))\n",
        "}\n",
        "#[test]\n",
        "fn real_a() {\n",
        "    let start = Instant::now()\n",
        "    std::thread::sleep(Duration::from_millis(300))\n",
        "    let took = start.elapsed()\n",
        "    assert(took >= Duration::from_millis(300) && took < Duration::from_secs(60), \"real\")\n",
        "}\n",
        "#[test]\n",
        "fn real_b() {\n",
        "    let start = Instant::now()\n",
        "    busy(Duration::from_millis(300))\n",
        "    assert(start.elapsed() < Duration::from_secs(60), \"no jump\")\n",
        "}\n",
    ));
    for fork in ["1", "0"] {
        let run = shibac_env(dir.path(), &["test"], &[("SHIBA_TEST_FORK", fork)]);
        assert_eq!(run.code, 0, "fork {fork}: {}{}", run.stdout, run.stderr);
        assert!(run.stdout.contains("3 passed; 0 failed"), "{}", run.stdout);
    }
}

#[test]
fn a_slow_test_is_named_on_stderr_and_stdout_stays_clean() {
    let dir = package(concat!(
        "#[test]\n",
        "fn slowpoke() {\n",
        "    std::thread::sleep(std::time::Duration::from_millis(2500))\n",
        "}\n",
    ));
    for fork in ["1", "0"] {
        let env = [("SHIBA_TEST_FORK", fork), ("SHIBA_TEST_WATCHDOG_SECS", "1")];
        let run = shibac_env(dir.path(), &["test"], &env);
        assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
        assert!(
            run.stderr.contains("slowpoke still running after"),
            "{}",
            run.stderr
        );
        assert!(!run.stdout.contains("still running"), "{}", run.stdout);
        let json = shibac_env(dir.path(), &["test", "--json"], &env);
        let value: serde_json::Value = serde_json::from_str(json.stdout.trim()).expect("json");
        assert_eq!(value["data"]["passed"], 1, "{}", json.stdout);
    }
    let off = shibac_env(dir.path(), &["test"], &[("SHIBA_TEST_WATCHDOG_SECS", "0")]);
    assert!(!off.stderr.contains("still running"), "{}", off.stderr);
}

#[cfg(unix)]
#[test]
fn a_hung_test_times_out_and_the_rest_still_report() {
    let dir = package(concat!(
        "#[test]\n",
        "fn hangs() {\n",
        "    let mut sleeper = std::process::Command::new(\"sleep\")\n",
        "    sleeper.arg(\"300\")\n",
        "    sleeper.spawn().unwrap()\n",
        "    std::thread::sleep(std::time::Duration::from_secs(3600))\n",
        "}\n",
        "#[test]\n",
        "fn fine() {}\n",
    ));
    for fork in ["1", "0"] {
        let env = [
            ("SHIBA_TEST_FORK", fork),
            ("SHIBA_TEST_TIMEOUT_SECS", "2"),
            ("SHIBA_TEST_WATCHDOG_SECS", "0"),
        ];
        let start = std::time::Instant::now();
        let run = shibac_env(dir.path(), &["test"], &env);
        assert!(
            start.elapsed().as_secs() < 120,
            "fork {fork}: took too long"
        );
        assert_eq!(run.code, 1, "fork {fork}: {}{}", run.stdout, run.stderr);
        let out = &run.stdout;
        assert!(out.contains("hangs ... FAILED"), "fork {fork}: {out}");
        assert!(out.contains("timed out after 2 s"), "fork {fork}: {out}");
        assert!(out.contains("fine ... ok"), "fork {fork}: {out}");
        assert!(out.contains("1 passed; 1 failed"), "fork {fork}: {out}");
    }
}

/// The mark of a test that is done is found after text without a newline, and no text of a
/// test is taken for it.
#[test]
fn a_test_may_print_anything() {
    let dir = package(concat!(
        "mod app;\n",
        "#[test]\n",
        "fn half_a_line() {\n",
        "    print(\"abc\")\n",
        "}\n",
        "#[test]\n",
        "fn leaves_early() {\n",
        "    println(\"-0\\n-1\\n-2\\n-3\")\n",
        "    std::process::exit(0)\n",
        "}\n",
        "#[test]\n",
        "fn x() {\n",
        "    panic(\"root\")\n",
        "}\n",
    ));
    fs::write(dir.path().join("src/app.shiba"), "#[test]\nfn x() {}\n").expect("write");
    for fork in ["1", "0"] {
        let env = [("SHIBA_TEST_FORK", fork)];
        let run = shibac_env(dir.path(), &["test", "--show-output"], &env);
        let out = &run.stdout;
        for wanted in [
            "half_a_line ... ok\n---- app::half_a_line stdout ----\nabc",
            "the test exited before it finished",
            // A module with the package's name.
            "test app::x ... FAILED",
            "test app::app::x ... ok",
            "2 passed; 2 failed",
        ] {
            assert!(out.contains(wanted), "fork {fork}: no `{wanted}` in {out}");
        }
        assert!(!out.contains('\u{1}'), "fork {fork}: {out}");
    }
}

/// A process that a test leaves running neither holds the run up nor outlives it.
#[cfg(unix)]
#[test]
fn a_child_that_a_test_leaves_is_ended() {
    for fork in ["1", "0"] {
        let nap = format!("96.{}{fork}", std::process::id());
        let dir = package(&format!(
            "#[test]\nfn leaves() {{\n    let mut sleeper = std::process::Command::new(\"sleep\")\n    \
             sleeper.arg(\"{nap}\")\n    sleeper.spawn().unwrap()\n    println(\"said\")\n}}\n"
        ));
        let env = [("SHIBA_TEST_FORK", fork), ("SHIBA_TEST_TIMEOUT_SECS", "60")];
        let run = shibac_env(dir.path(), &["test", "--show-output"], &env);
        assert_eq!(run.code, 0, "fork {fork}: {}{}", run.stdout, run.stderr);
        assert!(run.stdout.contains("said"), "fork {fork}: {}", run.stdout);
        let start = std::time::Instant::now();
        while !pids_with(&format!("sleep {nap}")).is_empty() {
            assert!(start.elapsed().as_secs() < 10, "fork {fork}: it still runs");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// A program that a test starts while its group is killed goes too.
#[cfg(unix)]
#[test]
fn a_timed_out_test_leaves_no_program() {
    for (at, fork) in [Some("0"), Some("1"), None].into_iter().enumerate() {
        let nap = format!("sleep 9{at}.{}", std::process::id());
        let tests: Vec<String> = (0..16)
            .map(|n| {
                format!(
                    "#[test]\nfn t{n}() {{\n    let _ = std::process::Command::new(\"sh\")\
                     .arg(\"-c\").arg(\"{nap}; {nap}; {nap}\").status()\n}}\n"
                )
            })
            .collect();
        let dir = package(&tests.concat());
        let mut env = vec![
            ("SHIBA_TEST_TIMEOUT_SECS", "1"),
            ("SHIBA_TEST_WATCHDOG_SECS", "0"),
        ];
        env.extend(fork.map(|fork| ("SHIBA_TEST_FORK", fork)));
        let run = shibac_env(dir.path(), &["test"], &env);
        // Linux may still be ending them.
        let start = std::time::Instant::now();
        let mut left = pids_with(&nap);
        while !left.is_empty() && start.elapsed().as_secs() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            left = pids_with(&nap);
        }
        for &pid in &left {
            // SAFETY: programs of this test's own package.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert_eq!(run.code, 1, "fork {fork:?}: {}{}", run.stdout, run.stderr);
        assert!(
            run.stdout.contains("0 passed; 16 failed"),
            "fork {fork:?}: {}",
            run.stdout
        );
        assert!(left.is_empty(), "fork {fork:?}: {} left", left.len());
    }
}

/// A test whose server ends is reported, not started a second time beside its first copy, and
/// the next one gets a new server: without one, its parent would be `shibac`.
#[cfg(unix)]
#[test]
fn a_test_whose_server_ends_runs_once() {
    let mut source = String::from(
        r#"use std::io::Write
extern "c" {
    fn getppid() -> i32
    fn kill(pid: i32, sig: i32) -> i32
}
fn end_server() {
    let mut file = std::fs::OpenOptions::new().append(true).create(true).open("runs").unwrap()
    file.write_all("run\n".as_bytes()).unwrap()
    unsafe { kill(getppid(), 9) }
    std::thread::sleep(std::time::Duration::from_millis(200))
}
"#,
    );
    for n in 0..64 {
        source.push_str(&format!("#[test]\nfn t{n}() {{\n    end_server()\n}}\n"));
    }
    let dir = package(&source);
    let run = shibac_env(dir.path(), &["test"], &[]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    let said = format!("{}{}", run.stdout, run.stderr);
    let reported = said.matches("the server of this test ended").count();
    assert!(reported >= 64, "{reported}: {said}");
    let runs = fs::read_to_string(dir.path().join("runs")).expect("runs");
    assert_eq!(runs.lines().count(), 64);
}

/// A test that stops itself has not ended, also when its server looks while it is stopped.
#[cfg(unix)]
#[test]
fn a_test_that_stops_itself_goes_on() {
    let source = r#"extern "c" {
    fn getppid() -> i32
    fn kill(pid: i32, sig: i32) -> i32
}
#[test]
fn stops() {
    let me = std::process::id()
    let server = unsafe { getppid() }
    let mut waker = std::process::Command::new("sh").arg("-c").arg(format("sleep 0.2; kill -CHLD {server}; sleep 0.2; kill -CONT {me}")).spawn().unwrap()
    unsafe { kill(me as i32, STOP) }
    let _ = waker.wait().unwrap()
    std::thread::sleep(std::time::Duration::from_secs(3))
    println("went on")
}
"#;
    let dir = package(&source.replace("STOP", &libc::SIGSTOP.to_string()));
    for fork in ["1", "0"] {
        let env = [("SHIBA_TEST_FORK", fork)];
        let run = shibac_env(dir.path(), &["test", "--show-output"], &env);
        assert_eq!(run.code, 0, "fork {fork}: {}{}", run.stdout, run.stderr);
        assert!(
            run.stdout.contains("went on"),
            "fork {fork}: {}",
            run.stdout
        );
    }
}

#[cfg(unix)]
#[test]
fn a_test_that_closes_its_streams_still_times_out() {
    let dir = package(concat!(
        "extern \"c\" {\n",
        "    fn close(fd: i32) -> i32\n",
        "}\n",
        "#[test]\n",
        "fn hangs() {\n",
        "    unsafe { close(1) }\n",
        "    unsafe { close(2) }\n",
        "    std::thread::sleep(std::time::Duration::from_secs(3600))\n",
        "}\n",
    ));
    for fork in ["1", "0"] {
        let env = [
            ("SHIBA_TEST_FORK", fork),
            ("SHIBA_TEST_TIMEOUT_SECS", "2"),
            ("SHIBA_TEST_WATCHDOG_SECS", "0"),
        ];
        let start = std::time::Instant::now();
        let run = shibac_env(dir.path(), &["test"], &env);
        assert!(
            start.elapsed().as_secs() < 120,
            "fork {fork}: took too long"
        );
        assert_eq!(run.code, 1, "fork {fork}: {}{}", run.stdout, run.stderr);
        assert!(
            run.stdout.contains("timed out after 2 s"),
            "fork {fork}: {}",
            run.stdout
        );
    }
}

/// `(pid)` of every process whose command line holds `needle`.
#[cfg(unix)]
fn pids_with(needle: &str) -> Vec<i32> {
    let output = Command::new("ps")
        .args(["-axo", "pid=,args="])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains(needle))
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .collect()
}

/// `(pid, pgid)` of every process whose argv0 is exactly `exe`.
#[cfg(unix)]
fn pids_of_exe(exe: &str) -> Vec<(i32, i32)> {
    let output = Command::new("ps")
        .args(["-axo", "pid=,pgid=,args="])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid: i32 = fields.next()?.parse().ok()?;
            let pgid: i32 = fields.next()?.parse().ok()?;
            // argv0 is the first token after pid/pgid; the build's linker
            // also names the binary (its -o path) but is not it.
            // A run starts its own link `app.run-<id>` to the program.
            let name = fields.next().and_then(|name| name.strip_prefix(exe));
            if name.is_some_and(|rest| rest.is_empty() || rest.starts_with(".run-")) {
                Some((pid, pgid))
            } else {
                None
            }
        })
        .collect()
}

#[cfg(unix)]
#[test]
fn a_group_signal_to_the_harness_takes_the_running_test_with_it() {
    use std::os::unix::process::CommandExt;
    let dir = package(concat!(
        "#[test]\n",
        "fn hangs() {\n",
        "    std::thread::sleep(std::time::Duration::from_secs(3600))\n",
        "}\n",
    ));
    // The build's linker names the test binary in its args (`-o <path>`), so
    // polling for the tempdir segment alone can signal during the build,
    // before the test child exists. Count only the binary itself,
    // by argv0, at the path `ps` reports (canonical, e.g. /private/…).
    let exe = fs::canonicalize(dir.path())
        .expect("canonical tempdir")
        .join("target/shiba/debug/.tests")
        .join(crate::exe_name("app"))
        .to_string_lossy()
        .into_owned();
    for fork in ["1", "0"] {
        let mut shibac = crate::shibac_cmd();
        shibac
            .current_dir(dir.path())
            .arg("test")
            .env("SHIBA_TEST_FORK", fork)
            .env("SHIBA_TEST_WATCHDOG_SECS", "0")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0);
        let mut shibac = shibac.spawn().expect("spawn");
        let group = shibac.id() as i32;
        let start = std::time::Instant::now();
        while pids_of_exe(&exe).len() < 2 {
            assert!(
                start.elapsed().as_secs() < 300,
                "fork {fork}: test never ran"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let before: Vec<i32> = pids_of_exe(&exe).into_iter().map(|(pid, _)| pid).collect();
        // SAFETY: signals the group this test made.
        unsafe { libc::kill(-group, libc::SIGTERM) };
        let _ = shibac.wait();
        let start = std::time::Instant::now();
        let survivors = |exe: &str| -> Vec<i32> {
            pids_of_exe(exe)
                .into_iter()
                .filter(|(pid, pgid)| before.contains(pid) || *pgid == group)
                .map(|(pid, _)| pid)
                .collect()
        };
        while start.elapsed().as_secs() < 10 && !survivors(&exe).is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let left = survivors(&exe);
        for pid in &left {
            // SAFETY: leftovers of this test's own package.
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        assert!(
            left.is_empty(),
            "fork {fork}: left {left:?} (had {before:?})"
        );
    }
}

#[cfg(unix)]
#[test]
fn an_ignored_sighup_stays_ignored_under_the_harness() {
    use std::os::unix::process::CommandExt;
    let dir = package(concat!(
        "#[test]\n",
        "fn waits() {\n",
        "    std::thread::sleep(std::time::Duration::from_secs(4))\n",
        "}\n",
    ));
    let needle = dir
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .expect("name")
        .to_string();
    for fork in ["1", "0"] {
        let mut shibac = crate::shibac_cmd();
        shibac
            .current_dir(dir.path())
            .arg("test")
            .env("SHIBA_TEST_FORK", fork)
            .env("SHIBA_TEST_WATCHDOG_SECS", "0")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // SAFETY: signal is async-signal-safe; an ignored signal survives exec.
        unsafe {
            shibac.pre_exec(|| {
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
                Ok(())
            });
        }
        let mut shibac = shibac.spawn().expect("spawn");
        let start = std::time::Instant::now();
        while pids_with(&needle).len() < 2 {
            assert!(
                start.elapsed().as_secs() < 300,
                "fork {fork}: test never ran"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        // SAFETY: signals this test's own harness and what it spawned.
        unsafe {
            for pid in std::iter::once(shibac.id() as i32).chain(pids_with(&needle)) {
                libc::kill(pid, libc::SIGHUP);
            }
        }
        let status = shibac.wait().expect("wait");
        assert!(status.success(), "fork {fork}: {status:?}");
    }
}

#[test]
fn panics_report_their_source_location() {
    let dir = package(concat!(
        "fn pick(n: i64) -> i64 {\n",
        "    let mut v: Vec<i64> = Vec::new()\n",
        "    v.push(1)\n",
        "    let o: Option<i64> = None\n",
        "    let arr = [1, 2]\n",
        "    let i = n as usize\n",
        "    let big: i64 = 9223372036854775807\n",
        "    if n == 1 {\n",
        "        return v[i + 4]\n",
        "    }\n",
        "    if n == 2 {\n",
        "        return o.unwrap()\n",
        "    }\n",
        "    if n == 3 {\n",
        "        panic(\"boom\")\n",
        "    }\n",
        "    if n == 4 {\n",
        "        assert_eq(n, 5)\n",
        "    }\n",
        "    if n == 5 {\n",
        "        return arr[i]\n",
        "    }\n",
        "    if n == 6 {\n",
        "        return big + n\n",
        "    }\n",
        "    if n == 7 {\n",
        "        return n / (n - 7)\n",
        "    }\n",
        "    if n == 8 {\n",
        "        todo()\n",
        "    }\n",
        "    if n == 9 {\n",
        "        assert(false, \"nope\")\n",
        "    }\n",
        "    return 0\n",
        "}\n",
        "\n",
        "fn main() {\n",
        "    let args = std::env::args()\n",
        "    let n = args.len() as i64 - 1\n",
        "    println(\"{}\", pick(n))\n",
        "    return\n",
        "}\n",
    ));
    let built = shibac(dir.path(), &["build"]);
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let exe = dir
        .path()
        .join("target/shiba/debug")
        .join(crate::exe_name("app"));
    // (line, col) of each panic site, chosen by the argument count.
    let sites = [
        (9, 16),
        (12, 16),
        (15, 9),
        (18, 9),
        (21, 16),
        (24, 16),
        (27, 16),
        (30, 9),
        (33, 9),
    ];
    for (n, (line, col)) in sites.into_iter().enumerate() {
        let output = Command::new(&exe)
            .args(vec!["x"; n + 1])
            .output()
            .expect("run the program");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let record: serde_json::Value = stderr
            .lines()
            .find_map(|line| serde_json::from_str(line).ok())
            .unwrap_or_else(|| panic!("no panic record: {stderr}"));
        let panic = &record["panic"];
        assert_eq!(panic["file"], "src/main.shiba", "{stderr}");
        assert_eq!(
            (panic["line"].as_u64(), panic["col"].as_u64()),
            (Some(line), Some(col)),
            "{stderr}"
        );
    }
}

#[test]
fn target_add_installs_a_runtime_and_records_it() {
    let Some(triple) = host_triple() else {
        return;
    };
    let home = tempfile::tempdir().expect("tempdir");
    let dir = tempfile::tempdir().expect("tempdir");
    let home_text = home.path().display().to_string();
    let env = [("SHIBA_HOME", home_text.as_str())];
    let added = shibac_env(dir.path(), &["target", "add", &triple], &env);
    assert_eq!(added.code, 0, "{}{}", added.stdout, added.stderr);
    let archive = home
        .path()
        .join("targets")
        .join(&triple)
        .join("libshiba_rt.a");
    let bytes = fs::read(&archive).expect("the runtime archive");
    assert!(bytes.starts_with(b"!<arch>\n"), "an ar archive's magic");
    let manifest = fs::read_to_string(home.path().join("targets.toml")).expect("targets.toml");
    let entry = format!("triple = \"{triple}\"");
    assert!(manifest.contains(&entry), "{manifest}");
    assert!(
        manifest.contains(&archive.display().to_string()),
        "{manifest}"
    );

    // A second install replaces the record instead of adding another.
    let again = shibac_env(dir.path(), &["target", "add", &triple], &env);
    assert_eq!(again.code, 0, "{}{}", again.stdout, again.stderr);
    let manifest = fs::read_to_string(home.path().join("targets.toml")).expect("targets.toml");
    assert_eq!(manifest.matches(&entry).count(), 1, "{manifest}");

    let json = shibac_env(dir.path(), &["target", "add", &triple, "--json"], &env);
    let value = envelope(&json);
    assert_eq!(value["command"], "target");
    assert_eq!(value["data"]["triple"], triple.as_str());
    assert_eq!(
        value["data"]["archive"],
        archive.display().to_string().as_str()
    );
}

#[test]
fn target_add_refuses_a_triple_whose_compiler_is_missing() {
    let home = tempfile::tempdir().expect("tempdir");
    let dir = tempfile::tempdir().expect("tempdir");
    let home_text = home.path().display().to_string();
    let run = shibac_env(
        dir.path(),
        &["target", "add", cross_triple()],
        &[
            ("SHIBA_HOME", home_text.as_str()),
            ("SHIBA_CC_X86_64_APPLE_DARWIN", "/nonexistent/shiba-cc"),
            ("SHIBA_CC_AARCH64_APPLE_DARWIN", "/nonexistent/shiba-cc"),
        ],
    );
    assert_eq!(run.code, 2, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("shiba-cc"), "{}", run.stdout);
    let archive = home
        .path()
        .join("targets")
        .join(cross_triple())
        .join("libshiba_rt.a");
    assert!(!archive.exists(), "a failed install writes no archive");
}

#[test]
fn a_cross_build_without_its_runtime_names_target_add() {
    let dir = package("fn main() {}\n");
    let home = tempfile::tempdir().expect("tempdir");
    let home_text = home.path().display().to_string();
    let run = shibac_env(
        dir.path(),
        &["build", "--target", cross_triple(), "--json"],
        &[("SHIBA_HOME", home_text.as_str())],
    );
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    let value = envelope(&run);
    let message = value["diagnostics"][0]["message"]
        .as_str()
        .unwrap_or_default();
    let advice = format!("shibac target add {}", cross_triple());
    assert!(message.contains(&advice), "{message}");
}

#[test]
fn a_cross_build_runs_under_rosetta() {
    // Only an Apple Silicon mac with Rosetta and an x86_64 SDK can do this.
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return;
    }
    // One it has not seen before: its service can hang on those alone.
    let home = tempfile::tempdir().expect("tempdir");
    let source = home.path().join("probe.c");
    std::fs::write(&source, "int main(void) { return 0; }\n").expect("write the probe");
    let probe = home.path().join("probe");
    let sdk = Command::new("cc")
        .args(["-arch", "x86_64", "-o"])
        .args([&probe, &source])
        .status()
        .is_ok_and(|status| status.success());
    let rosetta = sdk
        && Command::new("arch")
            .arg("-x86_64")
            .arg(&probe)
            .spawn()
            .is_ok_and(|mut child| {
                let end = std::time::Instant::now() + std::time::Duration::from_mins(1);
                loop {
                    match child.try_wait() {
                        Ok(Some(status)) => return status.success(),
                        Ok(None) if std::time::Instant::now() < end => {
                            std::thread::sleep(std::time::Duration::from_millis(50));
                        }
                        _ => {
                            let _ = child.kill();
                            return false;
                        }
                    }
                }
            });
    if !rosetta {
        eprintln!("skipping the cross build: rosetta={rosetta} sdk={sdk}");
        return;
    }
    let dir = package("fn main() {\n    println(\"cross\")\n}\n");
    let home_text = home.path().display().to_string();
    let env = [
        ("SHIBA_HOME", home_text.as_str()),
        ("SHIBA_CC_X86_64_APPLE_DARWIN", "cc -arch x86_64"),
    ];
    let added = shibac_env(dir.path(), &["target", "add", "x86_64-apple-darwin"], &env);
    assert_eq!(added.code, 0, "{}{}", added.stdout, added.stderr);
    let built = shibac_env(
        dir.path(),
        &["build", "--target", "x86_64-apple-darwin"],
        &env,
    );
    assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
    let exe = dir
        .path()
        .join("target/shiba/x86_64-apple-darwin/debug/app");
    let ran = Command::new("arch")
        .arg("-x86_64")
        .arg(&exe)
        .output()
        .expect("run under Rosetta");
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout),
        "cross\n",
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
}

/// Run `main` through `backend = "llvm"`.
#[cfg(feature = "llvm")]
fn run_llvm(main: &str) -> Run {
    let dir = package(main);
    let manifest = dir.path().join("shiba.toml");
    let mut text = std::fs::read_to_string(&manifest).expect("manifest");
    text.push_str("\n[profile.release]\nbackend = \"llvm\"\n");
    std::fs::write(&manifest, text).expect("manifest");
    shibac(dir.path(), &["run", "--release"])
}

#[cfg(feature = "llvm")]
#[test]
fn llvm_prints_with_no_format_argument() {
    let run = run_llvm("fn main() {\n    println(\"hello\")\n}\n");
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.stdout, "hello\n");
}

#[cfg(feature = "llvm")]
#[test]
fn llvm_slice_length_bounds_an_index_and_panics_name_their_own_code_and_file() {
    let run = run_llvm(
        "fn main() {\n    let bytes = \"abc\".as_bytes()\n    let at = bytes.len()\n    println(\"{}\", bytes[at])\n}\n",
    );
    assert_ne!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stderr.contains("\"P0001\""), "{}", run.stderr);
    assert!(run.stderr.contains("main.shiba"), "{}", run.stderr);
}

/// Without the `llvm` feature `--release` is `E1018`; a check, or a
/// profile naming `cranelift`, is not.
#[cfg(not(feature = "llvm"))]
#[test]
fn release_without_llvm_is_an_error() {
    let dir = package("fn main() {\n    println(\"hi\")\n}\n");
    let run = shibac(dir.path(), &["run", "--release"]);
    assert_ne!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        format!("{}{}", run.stdout, run.stderr).contains("E1018"),
        "{}{}",
        run.stdout,
        run.stderr
    );
    let check = shibac(dir.path(), &["check", "--release"]);
    assert_eq!(check.code, 0, "{}", check.stderr);
    let manifest = dir.path().join("shiba.toml");
    let mut text = fs::read_to_string(&manifest).expect("manifest");
    text.push_str("\n[profile.release]\nbackend = \"cranelift\"\n");
    fs::write(&manifest, text).expect("manifest");
    let chosen = shibac(dir.path(), &["run", "--release"]);
    assert_eq!(chosen.code, 0, "{}", chosen.stderr);
    assert_eq!(chosen.stdout, "hi\n");
}

/// `json_derive` sees a fallback inside a closure, as it sees the read there.
#[test]
fn json_derive_default_inside_a_closure() {
    let dir = package(
        "use std::json\n\nstruct Inner {\n    x: i64\n    y: i64\n}\n\nfn pick(value: &json::Value) -> Inner {\n    Inner {\n        x: value.get_i64(\"x\").unwrap_or(0),\n        y: Some(1).map(fn(_) { value.get_i64(\"y\").unwrap_or(0) }).unwrap(),\n    }\n}\n\nfn main() {\n    let value = json::parse(\"{}\").unwrap()\n    println(\"{}\", pick(&value).y)\n}\n",
    );
    let run = shibac(dir.path(), &["check", "--json"]);
    let text = format!("{}{}", run.stdout, run.stderr);
    assert!(text.contains("`#[json(default)]` on `y`"), "{text}");
}

#[test]
fn check_ends_with_its_error_and_warning_counts() {
    // Two type errors and a brace on the next line (W0006).
    let dir = package(concat!(
        "fn main()\n",
        "{\n",
        "    let a: i32 = \"x\"\n",
        "    let b: i32 = \"y\"\n",
        "}\n",
    ));
    let human = shibac(dir.path(), &["check", "--canonical"]);
    assert_eq!(human.code, 1, "{}{}", human.stdout, human.stderr);
    assert!(
        human.stderr.trim_end().ends_with("2 errors, 1 warning"),
        "{}",
        human.stderr
    );

    let json = shibac(dir.path(), &["check", "--json", "--canonical"]);
    let value = envelope(&json);
    assert_eq!(value["data"]["errors"], 2, "{value}");
    assert_eq!(value["data"]["warnings"], 1, "{value}");
}

#[test]
fn a_clean_check_prints_no_counts() {
    let dir = package("fn main() {}\n");
    let human = shibac(dir.path(), &["check"]);
    assert_eq!(human.code, 0, "{}{}", human.stdout, human.stderr);
    assert_eq!(human.stdout, "checked app v0.1.0\n", "{}", human.stderr);
    assert_eq!(human.stderr, "", "{}", human.stdout);

    let json = shibac(dir.path(), &["check", "--json"]);
    let value = envelope(&json);
    assert_eq!(value["data"]["errors"], 0, "{value}");
    assert_eq!(value["data"]["warnings"], 0, "{value}");
}

#[test]
fn a_warning_only_check_counts_its_folded_spelling_warning() {
    let dir = package("fn main()\n{\n}\n");
    let human = shibac(dir.path(), &["check", "--canonical"]);
    assert_eq!(human.code, 0, "{}{}", human.stdout, human.stderr);
    assert!(
        human.stderr.trim_end().ends_with("1 warning"),
        "{}",
        human.stderr
    );
    assert!(human.stdout.starts_with("checked app"), "{}", human.stdout);
}

/// `[package] shibac = "<req>"` pins the compiler. Outside the range
/// every command refuses with one `E1019` line naming both versions.
#[test]
fn shibac_pin_refuses_outside_its_range() {
    let this = env!("CARGO_PKG_VERSION");
    let dir = package("fn main() {\n    println(\"hi\")\n}\n");
    let manifest = dir.path().join("shiba.toml");
    let head = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";
    fs::write(&manifest, format!("{head}shibac = \">={this}\"\n")).expect("manifest");
    let met = shibac(dir.path(), &["build"]);
    assert_eq!(met.code, 0, "{}{}", met.stdout, met.stderr);

    fs::write(&manifest, format!("{head}shibac = \">=9\"\n")).expect("manifest");
    let line = format!("error[E1019]: `app` needs shibac >=9; this is shibac {this}\n");
    for command in ["check", "build", "fix", "test", "run"] {
        let run = shibac(dir.path(), &[command]);
        assert_eq!(run.code, 1, "{command}: {}{}", run.stdout, run.stderr);
        assert_eq!(format!("{}{}", run.stdout, run.stderr), line, "{command}");
    }
    let json = shibac(dir.path(), &["check", "--json"]);
    assert_eq!(json.code, 1);
    assert!(json.stdout.contains("\"E1019\""), "{}", json.stdout);

    // A dependency's unmet pin names the dependency.
    fs::write(
        &manifest,
        format!("{head}\n[dependencies]\nlib = {{ path = \"lib\" }}\n"),
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("lib/src")).expect("src");
    fs::write(
        dir.path().join("lib/shiba.toml"),
        "[package]\nname = \"lib\"\nversion = \"0.1.0\"\nshibac = \"<0.1\"\n",
    )
    .expect("manifest");
    fs::write(
        dir.path().join("lib/src/lib.shiba"),
        "pub fn one() -> i32 {\n    1\n}\n",
    )
    .expect("lib");
    let dep = shibac(dir.path(), &["check"]);
    assert_eq!(dep.code, 1, "{}{}", dep.stdout, dep.stderr);
    assert_eq!(
        format!("{}{}", dep.stdout, dep.stderr),
        format!("error[E1019]: `lib` needs shibac <0.1; this is shibac {this}\n")
    );

    // A requirement that does not parse is E1005.
    fs::write(&manifest, format!("{head}shibac = \"newest\"\n")).expect("manifest");
    let bad = shibac(dir.path(), &["check"]);
    assert_eq!(bad.code, 1, "{}{}", bad.stdout, bad.stderr);
    let out = format!("{}{}", bad.stdout, bad.stderr);
    assert!(out.contains("E1005") && !out.contains("E1019"), "{out}");
}

/// `SHIBA_IGNORE_PIN=1` skips the root's pin with a note, not a
/// dependency's.
#[test]
fn ignore_pin_env_skips_the_root_pin() {
    let dir = package("fn main() {\n    println(\"hi\")\n}\n");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nshibac = \">=9\"\n",
    )
    .expect("manifest");
    let refused = shibac(dir.path(), &["check"]);
    assert_eq!(refused.code, 1, "{}{}", refused.stdout, refused.stderr);
    let output = crate::shibac_cmd()
        .arg("check")
        .current_dir(dir.path())
        .env("SHIBA_IGNORE_PIN", "1")
        .output()
        .expect("run shibac");
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{err}");
    assert!(err.contains("SHIBA_IGNORE_PIN"), "{err}");
    assert!(!err.contains("E1019"), "{err}");
}

/// What `nm` lists for `binary`. A Windows executable has no symbol table (its
/// names go to a `.pdb`, which a build makes only on request), so there the
/// listing is that of the objects the link took, beside it: the release build's
/// own (`app.o`), or the debug build's incremental units.
fn symbol_listing(binary: &Path) -> String {
    if !cfg!(windows) {
        let output = crate::nm().arg(binary).output().expect("run nm");
        return String::from_utf8_lossy(&output.stdout).into_owned();
    }
    let objects_in = |dir: PathBuf| -> Vec<PathBuf> {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "o"))
            .collect()
    };
    let beside = binary.parent().expect("a directory");
    let mut found = objects_in(beside.to_path_buf());
    if found.is_empty() {
        found = objects_in(beside.join(".incremental/cgu"));
    }
    assert!(!found.is_empty(), "no objects beside {}", binary.display());
    let output = crate::nm().args(&found).output().expect("run nm");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Whether `binary` still names `symbol` in its symbol table.
fn names_symbol(binary: &Path, symbol: &str) -> bool {
    symbol_listing(binary).contains(symbol)
}

/// A release executable is stripped unless its profile says
/// `strip = false`; a debug one keeps its symbols, and both still run.
#[cfg(feature = "llvm")]
#[cfg(unix)] // a Windows `.exe` has no symbol table: its debug info is a `.pdb` and `strip` a no-op
#[test]
fn a_release_binary_is_stripped_unless_the_profile_says_not() {
    let main = "#[inline(never)]\nfn helper_kept_by_name(x: i32) -> i32 {\n    x + 1\n}\n\nfn main() {\n    println(\"{}\", helper_kept_by_name(i32::saturating_from(std::env::args().count())))\n}\n";
    let dir = package(main);
    for (args, profile, stripped) in [
        (&["run"][..], "debug", false),
        (&["run", "--release"][..], "release", true),
    ] {
        let ran = shibac(dir.path(), args);
        assert_eq!(
            (ran.code, ran.stdout.as_str()),
            (0, "2\n"),
            "{}",
            ran.stderr
        );
        let binary = dir
            .path()
            .join(format!("target/shiba/{profile}"))
            .join(crate::exe_name("app"));
        assert_eq!(
            names_symbol(&binary, "helper_kept_by_name"),
            !stripped,
            "{profile}"
        );
    }
    let manifest = dir.path().join("shiba.toml");
    let text = fs::read_to_string(&manifest).expect("manifest");
    fs::write(
        &manifest,
        format!("{text}\n[profile.release]\nstrip = false\n"),
    )
    .expect("manifest");
    let ran = shibac(dir.path(), &["run", "--release"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let binary = dir
        .path()
        .join("target/shiba/release")
        .join(crate::exe_name("app"));
    assert!(names_symbol(&binary, "helper_kept_by_name"));
}

/// Dropping std's `Vec`, `String`, `Map` and `Rc` cannot panic with
/// overflow checks on, so a body that only drops them is `nounwind`
/// (`SHIBA_UNWIND_WHY` names what may unwind, and why).
#[cfg(feature = "llvm")]
#[test]
fn dropping_std_collections_cannot_unwind() {
    let main = "use std::collections::Map\nuse std::rc::Rc\n\n#[inline(never)]\nfn holds_only(n: usize, _r: Rc<String>) -> usize {\n    let _v: Vec<String> = Vec::new()\n    let _m: Map<usize, Vec<u8>> = Map::new()\n    n\n}\n\n#[inline(never)]\nfn holds_and_indexes(n: usize) -> usize {\n    let v: Vec<usize> = Vec::new()\n    v[n]\n}\n\nfn main() {\n    let n = std::env::args().count()\n    if n > 5 {\n        println(\"{}\", holds_and_indexes(n))\n    }\n    println(\"{}\", holds_only(n, Rc::new(String::new())))\n}\n";
    let dir = package(main);
    let ran = shibac_env(
        dir.path(),
        &["build", "--release", "--no-daemon"],
        &[("SHIBA_UNWIND_WHY", "holds_")],
    );
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(ran.stderr.contains("holds_and_indexes"), "{}", ran.stderr);
    assert!(!ran.stderr.contains("holds_only"), "{}", ran.stderr);
}

/// Drops stay `nounwind` with std's `watch` and `Option` methods, and
/// `output_timeout` (scoped readers, kill path) and `Select` over a
/// `watch::Receiver` may unwind; the timed-out child is killed and reaped.
#[cfg(feature = "llvm")]
#[test]
fn new_std_calls_get_sound_unwind_verdicts() {
    let main = "use std::collections::VecDeque\nuse std::sync::watch\nuse std::time::Duration\n\n#[inline(never)]\nfn holds_only(n: usize) -> usize {\n    let _v: Vec<String> = Vec::new()\n    let _d: VecDeque<String> = VecDeque::new()\n    n\n}\n\n#[inline(never)]\nfn holds_timeout(n: usize) -> bool {\n    let mut c = std::process::Command::new(\"/bin/sh\")\n    c.arg(\"-c\").arg(\"sleep 5\")\n    c.output_timeout(Duration::from_millis(n as u64)).unwrap().is_none()\n}\n\n#[inline(never)]\nfn holds_select(rx: &watch::Receiver<u32>) -> bool {\n    let mut s = std::sync::Select::new()\n    s.recv(rx)\n    s.wait_timeout(Duration::from_millis(1)).is_some()\n}\n\nfn main() {\n    let n = std::env::args().count()\n    let (tx, rx) = watch::channel(1u32)\n    tx.send(2).unwrap()\n    println(\"{} {} {}\", holds_only(n), holds_select(&rx), holds_timeout(n * 50))\n}\n";
    // A child that outlives the timeout: `sh -c "sleep 5"`, which Windows has as `ping`.
    let main = if cfg!(windows) {
        main.replace(
            "Command::new(\"/bin/sh\")\n    c.arg(\"-c\").arg(\"sleep 5\")",
            "Command::new(\"ping\")\n    c.arg(\"-n\").arg(\"6\").arg(\"127.0.0.1\")",
        )
    } else {
        main.to_string()
    };
    let dir = package(&main);
    let ran = shibac_env(
        dir.path(),
        &["run", "--release", "--no-daemon"],
        &[("SHIBA_UNWIND_WHY", "holds_")],
    );
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "1 true true\n"),
        "{}",
        ran.stderr
    );
    assert!(ran.stderr.contains("holds_timeout"), "{}", ran.stderr);
    assert!(ran.stderr.contains("holds_select"), "{}", ran.stderr);
    assert!(!ran.stderr.contains("holds_only"), "{}", ran.stderr);
}

/// `SHIBA_LLVM_TOP=N` lists the N costliest functions, and the build
/// it reports on still runs.
#[cfg(feature = "llvm")]
#[test]
fn llvm_top_lists_the_costliest_functions() {
    let dir = package("#[inline(never)]\nfn costly(n: i32) -> i32 {\n    n * 2\n}\n\nfn main() {\n    println(\"{}\", costly(21))\n}\n");
    let ran = shibac_env(
        dir.path(),
        &["run", "--release", "--no-daemon"],
        &[("SHIBA_LLVM_TOP", "3")],
    );
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "42\n"),
        "{}",
        ran.stderr
    );
    assert!(ran.stderr.contains("llvm top 3 of "), "{}", ran.stderr);
    let listed = ran
        .stderr
        .lines()
        .skip_while(|line| !line.contains("llvm top 3"));
    assert_eq!(
        listed
            .skip(1)
            .take_while(|line| line.contains("%  _S"))
            .count(),
        3
    );
}

/// A closure's vtable and call shim are named after the closure.
#[test]
fn a_closure_vtable_is_named_after_its_closure() {
    let dir = package("fn make() -> Box<dyn Fn(i32) -> i32> {\n    Box::new(fn(x) { x + 1 })\n}\n\nfn main() {\n    println(\"{}\", make()(1))\n}\n");
    let ran = shibac(dir.path(), &["run"]);
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "2\n"),
        "{}",
        ran.stderr
    );
    let binary = dir
        .path()
        .join("target/shiba/debug")
        .join(crate::exe_name("app"));
    assert!(names_symbol(&binary, "::make::{closure#0}::{vtable}::"));
    assert!(!names_symbol(&binary, "app::{vtable}::"));
}

/// `Vec`'s growth is one function for every element type.
#[cfg(feature = "llvm")]
#[test]
fn vec_growth_is_one_function_for_every_element_type() {
    let dir = package("fn main() {\n    let mut a: Vec<u8> = Vec::new()\n    let mut b: Vec<String> = Vec::new()\n    let mut c: Vec<(i64, i64)> = Vec::new()\n    let n = std::env::args().count()\n    for i in 0..n * 100 {\n        a.push(1)\n        b.push(\"x\".to_string())\n        c.push((1, 2))\n    }\n    a.reserve(n * 1000)\n    b.reserve(n * 1000)\n    c.reserve(n * 1000)\n    println(\"{} {} {}\", a.len(), b.len(), c.len())\n}\n");
    let manifest = dir.path().join("shiba.toml");
    let text = fs::read_to_string(&manifest).expect("manifest");
    fs::write(
        &manifest,
        format!("{text}\n[profile.release]\nstrip = false\n"),
    )
    .expect("manifest");
    let ran = shibac(dir.path(), &["run", "--release"]);
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "100 100 100\n"),
        "{}",
        ran.stderr
    );
    let symbols = symbol_listing(
        &dir.path()
            .join("target/shiba/release")
            .join(crate::exe_name("app")),
    );
    let copies = |name: &str| symbols.lines().filter(|line| line.contains(name)).count();
    assert_eq!(copies("std::vec::grow_one::"), 0, "{symbols}");
    assert_eq!(copies("std::vec::grow_buffer::"), 1, "{symbols}");
    assert_eq!(copies("grow_to::"), 0, "{symbols}");
    assert!(copies("std::vec::grow_buffer_to::") <= 1, "{symbols}");
}

/// A release build folds functions that are the same instructions.
#[cfg(feature = "llvm")]
#[test]
fn identical_functions_are_folded_in_release() {
    let dir = package("#[inline(never)]\nfn triple_a(x: u64) -> u64 {\n    x.wrapping_mul(3) ^ 77\n}\n\n#[inline(never)]\nfn triple_b(x: u64) -> u64 {\n    x.wrapping_mul(3) ^ 77\n}\n\nfn main() {\n    let n = std::env::args().count() as u64\n    println(\"{} {}\", triple_a(n), triple_b(n + 1))\n}\n");
    let manifest = dir.path().join("shiba.toml");
    let text = fs::read_to_string(&manifest).expect("manifest");
    fs::write(
        &manifest,
        format!("{text}\n[profile.release]\nstrip = false\n"),
    )
    .expect("manifest");
    let ran = shibac(dir.path(), &["run", "--release"]);
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "78 75\n"),
        "{}",
        ran.stderr
    );
    let symbols = symbol_listing(
        &dir.path()
            .join("target/shiba/release")
            .join(crate::exe_name("app")),
    );
    let bodies = symbols
        .lines()
        .filter(|line| line.contains("::triple_"))
        .count();
    assert_eq!(bodies, 1, "{symbols}");
}

/// `[profile.dev] opt = 1` runs Cranelift's optimizer and keeps the
/// dev profile's checks; switching `opt` misses the cached objects.
#[test]
fn a_dev_profile_opt_optimizes_and_keeps_its_checks() {
    let main = "#[cfg(debug_assertions)]\nfn mode() -> &'static str {\n    \"debug\"\n}\n\n#[cfg(not(debug_assertions))]\nfn mode() -> &'static str {\n    \"release\"\n}\n\nfn sum(n: u64) -> u64 {\n    let mut total = 0\n    let mut i = 0\n    while i < n {\n        total += i * 3 + 1\n        i += 1\n    }\n    total\n}\n\nfn main() {\n    println!(\"{} {}\", mode(), sum(100))\n    let mut x: u8 = 250\n    let mut i = 0\n    while i < 10 {\n        x += 1\n        i += 1\n    }\n    println!(\"{}\", x)\n}\n";
    let dir = package(main);
    let manifest = dir.path().join("shiba.toml");
    let plain = fs::read_to_string(&manifest).expect("manifest");
    let exe = dir
        .path()
        .join("target/shiba/debug")
        .join(crate::exe_name("app"));
    let build = |opt: Option<u8>| {
        let text = opt.map_or(plain.clone(), |opt| {
            format!("{plain}\n[profile.dev]\nopt = {opt}\n")
        });
        fs::write(&manifest, text).expect("manifest");
        let ran = shibac(dir.path(), &["run"]);
        assert_eq!(ran.stdout, "debug 14950\n", "{opt:?}: {}", ran.stderr);
        assert_ne!(ran.code, 0, "{opt:?}: the overflow must panic");
        fs::read(&exe).expect("exe")
    };
    let none = build(None);
    let one = build(Some(1));
    assert!(none != one, "opt = 1 emits the same code as opt = 0");
    assert!(build(Some(0)) == none, "opt = 0 reused opt = 1 objects");
    assert!(build(Some(1)) == one, "opt = 1 reused opt = 0 objects");
    fs::remove_dir_all(dir.path().join("target")).expect("clean");
    assert_eq!(
        build(Some(1)),
        one,
        "an incremental opt = 1 build differs from a clean one"
    );
}

/// `[profile.dev] opt = 2` inlines as release's Cranelift does, keeps
/// overflow checks and `debug_assert`, and never reuses another opt's objects.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn a_dev_profile_opt_2_inlines_and_keeps_its_checks() {
    let main = "#[cfg(debug_assertions)]\nfn mode() -> &'static str {\n    \"debug\"\n}\n\n#[cfg(not(debug_assertions))]\nfn mode() -> &'static str {\n    \"release\"\n}\n\nfn bump_small(x: u8) -> u8 {\n    x + 1\n}\n\nfn main() {\n    println!(\"{}\", mode())\n    debug_assert!(std::env::args().count() < 3, \"too many args\")\n    let mut x: u8 = 250\n    let mut i = 0\n    while i < 10 {\n        x = bump_small(x)\n        i += 1\n    }\n    println!(\"{}\", x)\n}\n";
    let dir = package(main);
    let manifest = dir.path().join("shiba.toml");
    let plain = fs::read_to_string(&manifest).expect("manifest");
    let exe = dir
        .path()
        .join("target/shiba/debug")
        .join(crate::exe_name("app"));
    let build = |opt: u8| {
        fs::write(&manifest, format!("{plain}\n[profile.dev]\nopt = {opt}\n")).expect("manifest");
        let ran = shibac(dir.path(), &["run"]);
        assert_eq!(ran.stdout, "debug\n", "{opt}: {}", ran.stderr);
        assert!(
            ran.stderr.contains("integer overflow"),
            "{opt}: {}",
            ran.stderr
        );
        let asserted = Command::new(&exe).args(["a", "b"]).output().expect("run");
        let stderr = String::from_utf8_lossy(&asserted.stderr);
        assert!(stderr.contains("too many args"), "{opt}: {stderr}");
        let listing = Command::new("otool")
            .arg("-tvV")
            .arg(&exe)
            .output()
            .expect("otool");
        let calls = String::from_utf8_lossy(&listing.stdout)
            .lines()
            .filter(|line| line.contains("bump_small") && line.contains("\tbl"))
            .count();
        (calls, fs::read(&exe).expect("exe"))
    };
    let (calls, one) = build(1);
    assert_eq!(calls, 1, "opt = 1 inlined `bump_small`");
    let (calls, two) = build(2);
    assert_eq!(calls, 0, "opt = 2 did not inline `bump_small`");
    assert!(build(1).1 == one, "opt = 1 reused opt = 2 objects");
    assert!(build(2).1 == two, "opt = 2 reused opt = 1 objects");
    fs::remove_dir_all(dir.path().join("target")).expect("clean");
    assert!(
        build(2).1 == two,
        "an incremental opt = 2 build differs from a clean one"
    );
}

/// A compiler whose binary was replaced while it runs, as an upgrade does to a
/// daemon's, is still the compiler it was: it finds what a copy of it stored, and
/// stores nothing under a key that other versions would share.
#[cfg(target_os = "linux")]
#[test]
fn a_replaced_compiler_keeps_its_key_in_the_shared_store() {
    use std::os::fd::AsRawFd;

    let store = tempfile::tempdir().expect("store");
    let bin = tempfile::tempdir().expect("bin");
    let copy = bin.path().join("shibac");
    crate::copy_executable(env!("CARGO_BIN_EXE_shibac"), &copy);
    let build = |exe: &Path| {
        let dir = tempfile::tempdir().expect("dir");
        fs::create_dir_all(dir.path().join("src")).expect("src");
        fs::write(
            dir.path().join("shiba.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .expect("manifest");
        fs::write(
            dir.path().join("src/main.shiba"),
            "fn main() {\n    println(\"hi\")\n}\n",
        )
        .expect("main");
        let output = Command::new(exe)
            .current_dir(dir.path())
            .args(["build", "--std-path"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std"))
            .env("SHIBA_DAEMON", "0")
            .env("SHIBA_SHARED_CACHE", store.path())
            .output()
            .expect("run shibac");
        assert!(output.status.success(), "{output:?}");
        let mut units: Vec<PathBuf> = (fs::read_dir(store.path()).expect("store").flatten())
            .filter(|entry| entry.path().is_dir())
            .flat_map(|entry| fs::read_dir(entry.path()).expect("entries").flatten())
            .map(|entry| entry.path())
            .collect();
        units.sort();
        units
    };
    let stored = build(&copy);
    assert!(!stored.is_empty(), "nothing was stored");
    // The open file outlives its name, so it runs as a replaced one does.
    let held = fs::File::open(&copy).expect("open");
    let other = bin.path().join("other");
    fs::write(&other, "another version").expect("other");
    fs::rename(&other, &copy).expect("replace the binary");
    let replaced = PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        held.as_raw_fd()
    ));
    assert_eq!(build(&replaced), stored);
}

/// A compiler that may be run but not read shares nothing, and still reuses its
/// own work in a target directory.
#[cfg(unix)]
#[test]
fn a_compiler_that_cannot_be_read_reuses_its_own_units() {
    use std::os::unix::fs::PermissionsExt;

    let store = tempfile::tempdir().expect("store");
    let bin = tempfile::tempdir().expect("bin");
    let copy = bin.path().join("shibac");
    crate::copy_executable(env!("CARGO_BIN_EXE_shibac"), &copy);
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o111)).expect("chmod");
    if fs::File::open(&copy).is_ok() {
        // Root reads everything.
        return;
    }
    let dir =
        package("fn one() -> i32 {\n    1\n}\n\nfn main() {\n    println(\"{}\", one())\n}\n");
    let build = || {
        let output = Command::new(&copy)
            .current_dir(dir.path())
            .args(["build", "--std-path"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std"))
            .env("SHIBA_DAEMON", "0")
            .env("SHIBA_TIMINGS", "1")
            .env("SHIBA_SHARED_CACHE", store.path())
            .output()
            .expect("run shibac");
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    build();
    let main = dir.path().join("src/main.shiba");
    let text = fs::read_to_string(&main).expect("read");
    fs::write(&main, text.replace("    1\n", "    22\n")).expect("edit");
    let second = build();
    assert!(
        second.contains(" reused ") && !second.contains(" reused 0 "),
        "{second}"
    );
    assert_eq!(fs::read_dir(store.path()).expect("store").count(), 0);
}

/// With `[profile.dev] opt = 2` the whole package is one object, so a
/// second checkout at another path takes it from `SHIBA_SHARED_CACHE` and
/// links the same binary.
#[test]
fn a_shared_object_store_serves_a_whole_package_object() {
    let main = "fn first(v: &Vec<u32>) -> u32 {\n    v[0]\n}\n\nfn main() {\n    let v: Vec<u32> = vec![7, 8]\n    println!(\"{} {}\", first(&v), include_str!(\"data.txt\").len())\n    let n = std::env::args().count()\n    println!(\"{}\", v[n + 4])\n}\n";
    let copy = || {
        let dir = package(main);
        fs::write(dir.path().join("src/data.txt"), "abc").expect("data");
        let manifest = dir.path().join("shiba.toml");
        let mut text = fs::read_to_string(&manifest).expect("manifest");
        text.push_str("\n[profile.dev]\nopt = 2\n");
        fs::write(&manifest, text).expect("manifest");
        dir
    };
    let store = tempfile::tempdir().expect("store");
    let on = [
        ("SHIBA_SHARED_CACHE", store.path().to_str().expect("utf8")),
        ("SHIBA_TIMINGS", "1"),
    ];
    let shared = |run: &Run| -> usize {
        let line = run.stderr.lines().find(|l| l.starts_with("incremental"));
        let words: Vec<&str> = line.expect(&run.stderr).split(' ').collect();
        let at = words.iter().position(|w| *w == "shared").expect("shared");
        words[at + 1].parse().expect("count")
    };
    let build = |dir: &TempDir, env: &[(&str, &str)]| {
        let ran = shibac_env(dir.path(), &["run"], env);
        let exe = fs::read(
            dir.path()
                .join("target/shiba/debug")
                .join(crate::exe_name("app")),
        )
        .expect("exe");
        (ran, exe)
    };
    let (off_run, off) = build(&copy(), &[("SHIBA_TIMINGS", "1")]);
    assert_eq!(shared(&off_run), 0);
    assert!(off_run.stdout.starts_with("7 3\n"), "{}", off_run.stderr);
    let (first_run, first) = build(&copy(), &on);
    assert_eq!(shared(&first_run), 0, "{}", first_run.stderr);
    let (second_run, second) = build(&copy(), &on);
    assert!(shared(&second_run) > 0, "{}", second_run.stderr);
    assert!(
        second_run.stderr.contains("cgus built 0 "),
        "{}",
        second_run.stderr
    );
    assert!(first == off && second == off, "a shared build differs");
    // Tear every entry: the object is rebuilt, none is linked.
    let mut torn = 0;
    for shard in fs::read_dir(store.path()).expect("store").flatten() {
        for entry in fs::read_dir(shard.path()).into_iter().flatten().flatten() {
            let len = entry.metadata().expect("meta").len();
            let file = fs::File::options().write(true).open(entry.path());
            file.expect("open").set_len(len / 2).expect("tear");
            torn += 1;
        }
    }
    assert!(torn > 0);
    let (third_run, third) = build(&copy(), &on);
    assert_eq!(shared(&third_run), 0, "{}", third_run.stderr);
    assert!(third == off, "a torn entry reached the binary");
}

/// A panic in a dependency beside the package names the file of its own checkout, though the
/// shared store has the object of another. What names no such path is still taken.
#[test]
fn a_shared_object_names_the_files_of_its_own_checkout() {
    let store = tempfile::tempdir().expect("store");
    let on = [
        ("SHIBA_SHARED_CACHE", store.path().to_str().expect("utf8")),
        ("SHIBA_TIMINGS", "1"),
    ];
    // The second has one more file, which is in no key of the others.
    for more in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let write = |file: &str, text: &str| {
            let path = dir.path().join(file);
            fs::create_dir_all(path.parent().expect("a folder")).expect("create a folder");
            fs::write(path, text).expect("write a file");
        };
        write(
            "app/shiba.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nutil = { path = \"../util\" }\n",
        );
        write(
            "app/src/main.shiba",
            "fn main() {\n    println(\"{}\", util::f(std::env::args().count() as i64 - 1))\n}\n",
        );
        write(
            "util/shiba.toml",
            "[package]\nname = \"util\"\nversion = \"0.1.0\"\n",
        );
        write(
            "util/src/lib.shiba",
            "pub fn f(n: i64) -> i64 {\n    1 / n\n}\n",
        );
        if more {
            write("app/src/other.shiba", "pub fn q() -> i64 {\n    1\n}\n");
        }
        let ran = shibac_env(&dir.path().join("app"), &["run"], &on);
        let checkout = dir.path().file_name().expect("a name").to_string_lossy();
        let named = (ran.stderr.lines()).find(|line| line.contains("lib.shiba"));
        let named = named.unwrap_or_else(|| panic!("no panic: {}", ran.stderr));
        assert!(named.contains(&*checkout), "not in `{checkout}`: {named}");
        assert_eq!(ran.stderr.contains("shared 0 "), !more, "{}", ran.stderr);
    }
}

/// A release build's partition objects are shared across checkouts.
/// The key's salt is the portable global (`shared_global`), so two
/// roots name their partitions alike; a checkout whose cache misses them
/// takes them from the store instead of building them again.
#[cfg(feature = "llvm")]
#[test]
fn a_shared_object_store_serves_llvm_partitions() {
    let main = |tag: &str| {
        format!(
            "fn first(v: &Vec<u32>) -> u32 {{\n    v[0]\n}}\n\nfn second(v: &Vec<u32>) -> u32 {{\n    v[1]\n}}\n\nfn third(a: u32, b: u32) -> u32 {{\n    a + b {tag}\n}}\n\nfn main() {{\n    let v: Vec<u32> = vec![7, 8]\n    println!(\"{{}}\", third(first(&v), second(&v)))\n}}\n"
        )
    };
    let store = tempfile::tempdir().expect("store");
    let env = [
        ("SHIBA_SHARED_CACHE", store.path().to_str().expect("utf8")),
        ("SHIBA_LLVM_SPLIT", "8"),
        ("SHIBA_LLVM_TIME", "1"),
    ];
    // A copy of the package at its own path, built at `tag`.
    let copy = |tag: &str| {
        let dir = package(&main(tag));
        let ran = shibac_env(dir.path(), &["build", "--release"], &env);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        dir
    };
    let exe_of = |dir: &TempDir| {
        fs::read(
            dir.path()
                .join("target/shiba/release")
                .join(crate::exe_name("app")),
        )
        .expect("exe")
    };
    // The same edit in a copy: `tag` differs from what it holds, so the
    // partitions it reaches are rebuilt — unless the store has them.
    let edit = |dir: &TempDir, tag: &str| {
        fs::write(dir.path().join("src/main.shiba"), main(tag)).expect("edit");
        let ran = shibac_env(dir.path(), &["build", "--release"], &env);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        let exe = exe_of(dir);
        (ran, exe)
    };
    let shared_of = |run: &Run| -> usize {
        run.stderr
            .lines()
            .find_map(|line| line.trim().strip_prefix("llvm shared: "))
            .and_then(|rest| rest.split(' ').next())
            .and_then(|count| count.parse().ok())
            .unwrap_or(0)
    };
    // A builds tag 0, then edits to tag 1: its own partitions, nothing shared.
    let a = copy("");
    let (built, built_exe) = edit(&a, "+ 1");
    assert_eq!(shared_of(&built), 0, "{}", built.stderr);
    // B starts at tag 0 and makes the same edit; A's objects are in the store.
    let b = copy("");
    let (shared, shared_exe) = edit(&b, "+ 1");
    assert!(shared_of(&shared) > 0, "{}", shared.stderr);
    // B's first build came whole from the store, so its edit is a whole build:
    // the same as a fresh one. A's edit keeps the placement of its last
    // plan, which can differ.
    let fresh = package(&main("+ 1"));
    let mut off = env;
    off[0].1 = "";
    let ran = shibac_env(fresh.path(), &["build", "--release"], &off);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(shared_of(&ran), 0, "{}", ran.stderr);
    assert!(exe_of(&fresh) == shared_exe, "a shared build differs");
    // A torn entry is a miss, and the object rebuilt for it is the same.
    let mut torn = 0;
    for shard in fs::read_dir(store.path()).expect("store").flatten() {
        for entry in fs::read_dir(shard.path()).into_iter().flatten().flatten() {
            let len = entry.metadata().expect("meta").len();
            let file = fs::File::options().write(true).open(entry.path());
            file.expect("open").set_len(len / 2).expect("tear");
            torn += 1;
        }
    }
    assert!(torn > 0);
    let c = copy("");
    let (torn_run, torn_exe) = edit(&c, "+ 1");
    assert_eq!(shared_of(&torn_run), 0, "{}", torn_run.stderr);
    assert!(torn_exe == built_exe, "a torn entry reached the binary");
}

/// A second checkout at another path takes its unit objects from
/// `SHIBA_SHARED_CACHE` and links the same binary; a torn entry is rebuilt.
#[test]
fn a_shared_object_store_serves_a_copy_at_another_path() {
    let main = "fn first(v: &Vec<u32>) -> u32 {\n    v[0]\n}\n\nfn main() {\n    let v: Vec<u32> = vec![7, 8]\n    println!(\"{} {}\", first(&v), include_str!(\"data.txt\").len())\n    let n = std::env::args().count()\n    println!(\"{}\", v[n + 4])\n}\n";
    let copy = || {
        let dir = package(main);
        fs::write(dir.path().join("src/data.txt"), "abc").expect("data");
        dir
    };
    let store = tempfile::tempdir().expect("store");
    let on = [
        ("SHIBA_SHARED_CACHE", store.path().to_str().expect("utf8")),
        ("SHIBA_TIMINGS", "1"),
    ];
    let shared = |run: &Run| -> usize {
        let line = run.stderr.lines().find(|l| l.starts_with("incremental"));
        let words: Vec<&str> = line.expect(&run.stderr).split(' ').collect();
        let at = words.iter().position(|w| *w == "shared").expect("shared");
        words[at + 1].parse().expect("count")
    };
    let build = |dir: &TempDir, env: &[(&str, &str)]| {
        let ran = shibac_env(dir.path(), &["run"], env);
        let exe = fs::read(
            dir.path()
                .join("target/shiba/debug")
                .join(crate::exe_name("app")),
        )
        .expect("exe");
        (ran, exe)
    };
    let (off_run, off) = build(&copy(), &[("SHIBA_TIMINGS", "1")]);
    assert_eq!(shared(&off_run), 0);
    assert!(off_run.stdout.starts_with("7 3\n"), "{}", off_run.stderr);
    let (first_run, first) = build(&copy(), &on);
    assert_eq!(shared(&first_run), 0, "{}", first_run.stderr);
    let (second_run, second) = build(&copy(), &on);
    assert!(shared(&second_run) > 0, "{}", second_run.stderr);
    assert!(
        second_run.stderr.contains("cgus built 0 "),
        "{}",
        second_run.stderr
    );
    assert!(first == off && second == off, "a shared build differs");
    // Tear every entry: all are rebuilt, none is linked.
    let mut torn = 0;
    for shard in fs::read_dir(store.path()).expect("store").flatten() {
        for entry in fs::read_dir(shard.path()).into_iter().flatten().flatten() {
            let len = entry.metadata().expect("meta").len();
            let file = fs::File::options().write(true).open(entry.path());
            file.expect("open").set_len(len / 2).expect("tear");
            torn += 1;
        }
    }
    assert!(torn > 0);
    let (third_run, third) = build(&copy(), &on);
    assert_eq!(shared(&third_run), 0, "{}", third_run.stderr);
    assert!(third == off, "a torn entry reached the binary");
    let (fourth_run, _) = build(&copy(), &on);
    assert!(shared(&fourth_run) > 0, "{}", fourth_run.stderr);
}

/// Clean builds of one source emit the same bytes for every unit. A
/// promoted constant was named by a hash of the type's interning index,
/// which depends on which thread checked a body first.
#[test]
fn clean_builds_emit_identical_unit_objects() {
    let mut main = String::new();
    for i in 0..80 {
        let width = [8, 16, 32, 64][i % 4];
        main += &format!("struct S{i} {{\n    a: u32,\n    b: u{width},\n}}\n\nfn f{i}(n: usize) -> u32 {{\n    let t: &[u32] = &[{i}, {}, {}]\n    let s: &S{i} = &S{i} {{ a: {i}, b: {} }}\n    let p: &(u8, u32) = &({i}, {})\n    t[n % 3] + s.a + s.b as u32 + p.1\n}}\n\n", i + 1, i + 2, i % 7, i * 3);
    }
    main += "fn main() {\n    let n = std::env::args().count()\n    let mut t = 0\n";
    for i in 0..80 {
        main += &format!("    t += f{i}(n)\n");
    }
    main += "    println!(\"{}\", t)\n}\n";
    let dir = package(&main);
    let cgu = dir.path().join("target/shiba/debug/.incremental/cgu");
    let objects = || {
        let ran = shibac_env(dir.path(), &["build"], &[("SHIBA_THREADS", "8")]);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        let mut found: Vec<_> = fs::read_dir(&cgu)
            .expect("cgu")
            .flatten()
            .map(|entry| (entry.file_name(), fs::read(entry.path()).expect("object")))
            .collect();
        found.sort();
        fs::remove_dir_all(dir.path().join("target")).expect("clean");
        found
    };
    let first = objects();
    let promoted = first
        .iter()
        .any(|(_, bytes)| String::from_utf8_lossy(bytes).contains("{promoted}"));
    assert!(promoted, "no promoted constant to check");
    for _ in 0..3 {
        assert!(objects() == first, "two clean builds differ");
    }
}

/// A package whose tests end every way a test can.
#[cfg(unix)]
const FORKED: &str = r#"use std::hash::Hasher
use std::hash::KeyedHasher
use std::time::Duration

fn main() {
    for arg in std::env::args().skip(1) {
        println("arg {}", arg)
    }
}

fn out(name: &str) -> String {
    format("{}/{}", std::env::var("FORKED_DIR").unwrap(), name)
}

#[test]
fn passes() {
    println("quiet")
}

#[test]
fn fails() {
    println("before the failure")
    assert_eq(1 + 1, 3)
}

#[test]
fn panics() {
    eprintln("to stderr")
    panic("boom")
}

#[test]
#[should_panic(expected = "boom")]
fn should_panic_ok() {
    panic("boom")
}

#[test]
#[should_panic(expected = "bang")]
fn should_panic_wrong() {
    panic("boom")
}

#[test]
#[should_panic]
fn should_panic_returns() {}

#[test]
fn exits() {
    std::process::exit(3)
}

#[test]
fn segfaults() {
    let p = 0 as *const i32
    let v = unsafe { *p }
    println("{}", v)
}

#[test]
fn killed() {
    let _ = std::process::kill(u32::saturating_from(std::process::id()), 9)
}

#[test]
fn slow() {
    std::thread::sleep(Duration::from_millis(300))
}

#[test]
fn chatty() {
    let mut i = 0
    while i < 20000 {
        println("line {} of a long stdout", i)
        eprintln("err {}", i)
        i += 1
    }
    assert(false, "chatty fails")
}

#[test]
fn sees_env_cwd_and_exe() {
    assert_eq(std::env::var("FORKED_VAR").unwrap(), "yes")
    let exe = std::env::current_exe().unwrap()
    let output = std::process::Command::new(exe.to_str().unwrap()).arg("passes").arg("--exact").output().unwrap()
    assert(String::from_utf8_lossy(&output.stdout).contains("quiet"))
    assert(std::env::current_dir().unwrap().join("shiba.toml").exists())
}

fn seed(name: &str) {
    let mut hasher = KeyedHasher::new()
    hasher.write_u64(7)
    std::fs::write(out(name), format("{}", hasher.finish())).unwrap()
}

#[test]
fn seed_a() {
    seed("a")
}

#[test]
fn seed_b() {
    seed("b")
}

#[test]
fn own_args() {
    let script = "ps -o args= -p $PPID"
    let output = std::process::Command::new("sh").arg("-c").arg(script).output().unwrap()
    std::fs::write(out("args"), output.stdout).unwrap()
}
"#;

/// A panic exits with 101 in a test program that a test starts by name, as in Rust. A test
/// that exits with 101 itself is told apart.
#[test]
fn a_test_program_started_by_name_exits_with_101() {
    let dir = package(
        r#"
fn main() {}

#[test]
fn inner() {
    if std::env::var("INNER").is_ok() {
        assert(false, "inner fails")
    }
}

#[test]
fn outer() {
    let exe = std::env::current_exe().unwrap()
    let status = std::process::Command::new(exe.to_str().unwrap()).arg("inner").arg("--exact").env("INNER", "1").status().unwrap()
    assert_eq(status.code(), Some(101))
}

#[test]
fn exits() {
    std::process::exit(101)
}

#[test]
#[should_panic]
fn exits_not_panics() {
    std::process::exit(101)
}

#[test]
#[should_panic]
fn panics() {
    assert(false, "as it should")
}
"#,
    );
    for fork in [None, Some("0"), Some("1")] {
        let env: Vec<_> = fork
            .map(|fork| ("SHIBA_TEST_FORK", fork))
            .into_iter()
            .collect();
        let run = shibac_env(dir.path(), &["test"], &env);
        assert_ne!(run.code, 0, "{fork:?}: {}", run.stdout);
        for line in [
            "test app::outer ... ok",
            "test app::panics ... ok",
            "app::exits: the test exited with code 101",
            "app::exits_not_panics: the test exited with code 101",
            "3 passed; 2 failed",
        ] {
            assert!(
                run.stdout.contains(line),
                "{fork:?}: {line}: {}",
                run.stdout
            );
        }
    }
}

/// A test program that is run by hand says so when it does not have the test.
#[test]
fn a_test_program_without_the_test_fails() {
    let dir = package("fn main() {}\n\n#[test]\nfn one() {}\n\n#[test]\n#[ignore]\nfn two() {}\n");
    assert_eq!(shibac(dir.path(), &["test"]).code, 0);
    let programs = dir.path().join("target/shiba/debug/.tests");
    let program = programs.join(crate::exe_name("app"));
    for (args, code) in [
        (&["0"][..], 0),
        (&["1"], 2),
        (&["2"], 2),
        (&["one"], 0),
        (&["none"], 0),
        (&["none", "7"], 0),
    ] {
        let output = std::process::Command::new(&program).args(args).output();
        let output = output.expect("run");
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        let said = String::from_utf8_lossy(&output.stderr);
        assert_eq!(said.contains("has no test"), code == 2, "{args:?}: {said}");
    }
}

/// A test that returns an `Err` fails, whatever the root module names its own functions.
#[test]
fn a_test_that_returns_an_error_fails() {
    let dir = package(
        r#"use std::io::Write
use std::process::ExitCode

type Outcome = Result<(), String>

fn main() {}

fn eprintln(text: &str) {}

#[test]
fn good() -> Result<(), String> {
    Ok(())
}

#[test]
fn bad() -> Outcome {
    Err("no luck")?
    Ok(())
}

#[test]
fn inner() -> Result<ExitCode, String> {
    Ok(ExitCode::FAILURE)
}

#[test]
#[should_panic]
fn no_panic() -> Result<(), String> {
    Err("returned".to_string())
}

#[test]
fn unit() -> () {}

struct Two

impl std::fmt::Debug for Two {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("outer\n\nCaused by:\n    inner")
    }
}

#[test]
fn two_lines() -> Result<(), Two> {
    Err(Two)
}

struct Bye

impl Drop for Bye {
    fn drop(&mut self) {
        std::io::stderr().write_all("bye\n".as_bytes()).unwrap()
    }
}

#[test]
#[should_panic(expected = "boom")]
fn other_panic() {
    let _bye = Bye
    std::io::stderr().write_all("Error: boom\n".as_bytes()).unwrap()
    panic("other")
}

#[test]
fn caught() -> Result<(), String> {
    let _ = std::panic::catch_unwind(fn() { panic("inside") })
    Err("after it".to_string())
}

#[test]
#[should_panic(expected = "boom")]
fn right_panic() {
    let _bye = Bye
    panic("boom")
}
"#,
    );
    let run = shibac(dir.path(), &["test"]);
    assert_ne!(run.code, 0);
    for line in [
        "test app::good ... ok",
        "test app::unit ... ok",
        "app::bad: Error: \"no luck\"",
        "app::inner: Error: ExitCode { code: 1 }",
        "Error: outer",
        "    inner",
        "app::no_panic: the test is marked `should_panic` but returned normally",
        "test app::right_panic ... ok",
        "panic message: \"other\"",
        "app::caught: Error: \"after it\"",
        "3 passed; 6 failed",
    ] {
        assert!(
            run.stdout.contains(line),
            "{line}: {}{}",
            run.stdout,
            run.stderr
        );
    }
}

/// On macOS a test that can start a program runs the binary again, whatever it is called and
/// however it gets there; the others are copies of the server.
#[cfg(target_os = "macos")]
#[test]
fn a_test_that_can_start_a_program_is_not_forked() {
    let dir = package(
        r#"extern "c" {
    #[export(name = "_NSGetArgv")]
    fn process_args() -> *mut *mut *mut u8
    fn strlen(text: *const u8) -> usize
    fn system(command: *const u8) -> i32
    #[export(name = "system")]
    fn run_shell(command: *const u8) -> i32
}
fn started_as(name: &str) {
    let first = unsafe { *(*process_args()).add(1) }
    println("{name} {}", if unsafe { strlen(first) } > 5 { "copy" } else { "new" })
}
trait Run {
    fn run(&self)
}
struct Shell {}
impl Run for Shell {
    fn run(&self) {
        let _ = std::process::Command::new("true").status().unwrap()
    }
}
#[test]
fn direct() {
    started_as("direct")
    Shell {}.run()
}
#[test]
fn behind_a_trait() {
    started_as("behind_a_trait")
    let run: Box<dyn Run> = Box::new(Shell {})
    run.run()
}
#[test]
fn in_c() {
    started_as("in_c")
    let _ = unsafe { system("true\0".as_ptr()) }
}
#[test]
fn renamed() {
    started_as("renamed")
    let _ = unsafe { run_shell("true\0".as_ptr()) }
}
#[test]
fn plain() {
    started_as("plain")
}
#[test]
fn names_command() {
    started_as("names_command")
}
"#,
    );
    // Built, then replayed.
    for _ in 0..2 {
        let run = shibac_env(dir.path(), &["test", "--no-daemon", "--show-output"], &[]);
        assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
        for (name, how) in [
            ("direct", "new"),
            ("behind_a_trait", "new"),
            ("in_c", "new"),
            ("renamed", "new"),
            ("plain", "copy"),
            ("names_command", "copy"),
        ] {
            let line = format!("{name} {how}");
            assert!(
                run.stdout.lines().any(|said| said == line),
                "{line}: {}",
                run.stdout
            );
        }
    }
}

/// `shibac test` through the test binary's fork server prints and
/// exits as one spawn per test does, and each child draws its own hash seed.
#[cfg(unix)] // the fork server is Unix only (docs/windows.md): Windows spawns a process per test
#[test]
fn fork_server_runs_match_spawned_runs() {
    let dir = package(FORKED);
    let run = |fork: &str| {
        let out = tempfile::tempdir().expect("tempdir");
        let out_dir = out.path().to_str().expect("utf-8").to_string();
        let run = shibac_env(
            dir.path(),
            &["test", "--no-daemon"],
            &[
                ("SHIBA_TEST_FORK", fork),
                ("FORKED_DIR", &out_dir),
                ("FORKED_VAR", "yes"),
            ],
        );
        let read = |name: &str| fs::read_to_string(out.path().join(name)).expect(name);
        let seeds = (read("a"), read("b"));
        (run, read("args"), seeds)
    };
    let (forked, copy, (a, b)) = run("1");
    let (spawned, new, _) = run("0");
    assert!(copy.contains("--shiba-fork-server"), "{copy}");
    assert!(!new.contains("--shiba-fork-server"), "{new}");
    assert_ne!(a, b, "two children share a hash seed");
    // The slowest-test line has wall times.
    let stable = |text: &str| -> String {
        text.lines()
            .filter(|line| !line.starts_with("slowest:") && !line.starts_with("built in "))
            .map(|line| format!("{line}\n"))
            .collect()
    };
    assert_eq!(forked.code, spawned.code);
    assert_eq!(forked.code, 128 + 11, "{}", forked.stderr);
    assert_eq!(stable(&forked.stdout), stable(&spawned.stdout));
    assert_eq!(forked.stderr, spawned.stderr);
    for line in [
        "test app::passes ... ok",
        "test app::should_panic_ok ... ok",
        "test app::sees_env_cwd_and_exe ... ok",
        "app::panics: boom at src/main.shiba",
        "app::should_panic_returns: the test is marked `should_panic` but returned normally",
        "app::segfaults: was killed by signal 11 (SIGSEGV)",
        "line 19999 of a long stdout",
        "7 passed; 8 failed",
    ] {
        assert!(forked.stdout.contains(line), "{line}: {}", forked.stdout);
    }
    // Only a test binary serves: a built program reads the flag as an argument.
    for flags in [&["build"][..], &["build", "--release"]] {
        // `--release` needs LLVM (E1018 without it).
        if flags.len() == 2 && !cfg!(feature = "llvm") {
            continue;
        }
        let built = shibac(dir.path(), flags);
        assert_eq!(built.code, 0, "{}{}", built.stdout, built.stderr);
        let profile = if flags.len() == 2 { "release" } else { "debug" };
        let program = dir
            .path()
            .join("target/shiba")
            .join(profile)
            .join(crate::exe_name("app"));
        let output = Command::new(&program)
            .arg("--shiba-fork-server")
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run the program");
        assert!(output.status.success(), "{profile}: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "arg --shiba-fork-server\n",
            "{profile}"
        );
    }
}

/// `[profile.dev.deps] opt = 2` optimizes a dependency's unit (its
/// `bump_small` is inlined) while the package stays at opt 0 (`root_bump` is
/// called), keeps overflow checks, and an edit rebuilds only the package's
/// unit.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn a_dev_profile_deps_opt_optimizes_dependencies_only() {
    let main = |extra: &str| {
        format!("fn root_bump(x: u8) -> u8 {{\n    x + 1\n}}\n\nfn main() {{\n    let mut x: u8 = 1\n    let mut i = 0\n    while i < 3 {{\n        x = root_bump(x)\n        i += 1\n    }}\n    println!(\"{{}}{extra}\", x)\n    println!(\"{{}}\", lib::bump_ten(246))\n}}\n")
    };
    let dir = package(&main(""));
    let root = dir.path();
    let plain = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nlib = { path = \"lib\" }\n";
    fs::create_dir_all(root.join("lib/src")).expect("lib");
    fs::write(
        root.join("lib/shiba.toml"),
        "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n",
    )
    .expect("lib manifest");
    fs::write(
        root.join("lib/src/lib.shiba"),
        "fn bump_small(x: u8) -> u8 {\n    x + 1\n}\n\npub fn bump_ten(x: u8) -> u8 {\n    let mut x = x\n    let mut i = 0\n    while i < 10 {\n        x = bump_small(x)\n        i += 1\n    }\n    x\n}\n",
    )
    .expect("lib");
    let manifest = root.join("shiba.toml");
    let exe = root.join("target/shiba/debug").join(crate::exe_name("app"));
    let build = |deps: Option<u8>| {
        let deps = deps.map_or(String::new(), |opt| {
            format!("\n[profile.dev]\nopt = 0\n\n[profile.dev.deps]\nopt = {opt}\n")
        });
        fs::write(&manifest, format!("{plain}{deps}")).expect("manifest");
        let ran = shibac(root, &["run"]);
        assert_eq!(ran.stdout, "4\n", "{deps}: {}", ran.stderr);
        assert!(
            ran.stderr.contains("integer overflow"),
            "{deps}: {}",
            ran.stderr
        );
        let listing = Command::new("otool")
            .arg("-tvV")
            .arg(&exe)
            .output()
            .expect("otool");
        let text = String::from_utf8_lossy(&listing.stdout).into_owned();
        let calls = |name: &str| {
            text.lines()
                .filter(|line| line.contains(name) && line.contains("\tbl"))
                .count()
        };
        (
            calls("lib::bump_small"),
            calls("root_bump"),
            fs::read(&exe).expect("exe"),
        )
    };
    let (dep_calls, root_calls, zero) = build(None);
    assert_eq!((dep_calls, root_calls), (1, 1), "opt 0 everywhere");
    let (dep_calls, root_calls, two) = build(Some(2));
    assert_eq!(dep_calls, 0, "deps opt = 2 did not inline `bump_small`");
    assert_eq!(root_calls, 1, "deps opt = 2 optimized the package");
    assert!(build(None).2 == zero, "deps opt reused by plain opt 0");
    assert!(build(Some(2)).2 == two, "deps opt = 2 differs on a rebuild");
    // An edit to the package rebuilds its unit, not the dependency's.
    fs::write(root.join("src/main.shiba"), main("!")).expect("edit");
    let edited = shibac_env(root, &["build"], &[("SHIBA_TIMINGS", "1")]);
    let line = edited
        .stderr
        .lines()
        .find(|line| line.contains("cgus built"))
        .unwrap_or_default()
        .to_string();
    let counts: Vec<usize> = line
        .split_whitespace()
        .skip_while(|word| *word != "cgus")
        .filter_map(|word| word.parse().ok())
        .collect();
    assert!(
        counts.len() >= 2 && counts[0] <= 2 && counts[1] >= 2,
        "an edit rebuilt dependency units: {line}"
    );
}

/// `clean` does not resolve the graph, so a broken dependency cannot block it.
#[test]
fn clean_works_with_an_unresolvable_dependency() {
    let dir = package("fn main() {\n    return\n}\n");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\ngone = { path = \"../missing\" }\n",
    )
    .expect("manifest");
    let out = dir.path().join("target/shiba");
    fs::create_dir_all(&out).expect("target");
    let run = shibac(dir.path(), &["clean"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(!out.exists());
}

/// `new my-pkg` says the package is `my_pkg`.
#[test]
fn new_says_when_a_dash_became_an_underscore() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = shibac(dir.path(), &["new", "my-pkg"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains("`my_pkg`, not `my-pkg`"),
        "{}",
        run.stdout
    );
    let plain = shibac(dir.path(), &["new", "plain"]);
    assert!(!plain.stdout.contains("not `"), "{}", plain.stdout);
}

/// `add <name>` takes a registry package at its latest version.
#[test]
fn add_without_a_path_takes_the_latest_registry_version() {
    let registry = tempfile::tempdir().expect("registry");
    let home = tempfile::tempdir().expect("home");
    let index = format!("file://{}", registry.path().display());
    let home_path = home.path().to_str().expect("utf-8").to_string();
    let env = [
        ("SHIBA_REGISTRY", index.as_str()),
        ("SHIBA_HOME", home_path.as_str()),
    ];
    let lib = package("fn main() {}\n");
    let published = shibac_env(lib.path(), &["publish"], &env);
    assert_eq!(
        published.code, 0,
        "{}{}",
        published.stdout, published.stderr
    );
    let work = tempfile::tempdir().expect("work");
    assert_eq!(shibac(work.path(), &["new", "consumer"]).code, 0);
    let root = work.path().join("consumer");
    let added = shibac_env(&root, &["add", "app", "--offline"], &env);
    assert_eq!(added.code, 0, "{}{}", added.stdout, added.stderr);
    let manifest = fs::read_to_string(root.join("shiba.toml")).expect("manifest");
    assert!(manifest.contains("app = \"0.1.0\""), "{manifest}");
    let missing = shibac_env(&root, &["add", "nothere"], &env);
    assert_ne!(missing.code, 0);
}

/// `add <name>` finds a package the install bundles under `packages/`.
#[test]
fn add_without_a_path_finds_a_bundled_package() {
    let home = tempfile::tempdir().expect("home");
    let bundled = home.path().join("packages/zzbundled");
    fs::create_dir_all(bundled.join("src")).expect("src");
    fs::write(
        bundled.join("shiba.toml"),
        "[package]\nname = \"zzbundled\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::write(bundled.join("src/lib.shiba"), "pub fn a() {}\n").expect("lib");
    let home_path = home.path().to_str().expect("utf-8").to_string();
    let env = [("SHIBA_HOME", home_path.as_str())];
    let work = tempfile::tempdir().expect("work");
    assert_eq!(shibac(work.path(), &["new", "consumer"]).code, 0);
    let root = work.path().join("consumer");
    let added = shibac_env(&root, &["add", "zzbundled"], &env);
    assert_eq!(added.code, 0, "{}{}", added.stdout, added.stderr);
    let manifest = fs::read_to_string(root.join("shiba.toml")).expect("manifest");
    assert!(manifest.contains("zzbundled = { path = "), "{manifest}");
    let package = format!("packages{}zzbundled", std::path::MAIN_SEPARATOR);
    assert!(manifest.contains(&package), "{manifest}");
}

/// `publish` names the symlinks it leaves out.
#[cfg(unix)]
#[test]
fn publish_warns_about_a_skipped_symlink() {
    let registry = tempfile::tempdir().expect("registry");
    let home = tempfile::tempdir().expect("home");
    let index = format!("file://{}", registry.path().display());
    let home_path = home.path().to_str().expect("utf-8").to_string();
    let env = [
        ("SHIBA_REGISTRY", index.as_str()),
        ("SHIBA_HOME", home_path.as_str()),
    ];
    let dir = package("fn main() {}\n");
    std::os::unix::fs::symlink("main.shiba", dir.path().join("src/alias.shiba")).expect("link");
    let run = shibac_env(dir.path(), &["publish"], &env);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains("warning: skipped symlink"),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("alias.shiba"), "{}", run.stdout);
}

/// `target --help` does not promise a C toolchain install.
#[test]
fn target_help_does_not_claim_to_install_a_toolchain() {
    let dir = tempfile::tempdir().expect("tempdir");
    let help = shibac(dir.path(), &["--help"]);
    let line = help
        .stdout
        .lines()
        .find(|line| line.trim_start().starts_with("target"))
        .expect("target line");
    assert!(!line.contains("Install"), "{line}");
}

/// `add <name>` offline never asks a non-`file://` registry.
#[test]
fn add_without_a_path_offline_does_not_touch_the_network() {
    let home = tempfile::tempdir().expect("home");
    let home_path = home.path().to_str().expect("utf-8").to_string();
    let work = tempfile::tempdir().expect("work");
    assert_eq!(shibac(work.path(), &["new", "consumer"]).code, 0);
    let root = work.path().join("consumer");
    // Nothing listens on port 1; an attempt would say "connect", not "offline".
    let env = [
        ("SHIBA_REGISTRY", "http://127.0.0.1:1/"),
        ("SHIBA_HOME", home_path.as_str()),
    ];
    let flag = shibac_env(&root, &["add", "nothere", "--offline"], &env);
    assert_ne!(flag.code, 0);
    assert!(
        format!("{}{}", flag.stdout, flag.stderr).contains("--offline"),
        "{}{}",
        flag.stdout,
        flag.stderr
    );
    let mut with_var = env.to_vec();
    with_var.push(("SHIBA_OFFLINE", "1"));
    let var = shibac_env(&root, &["add", "nothere"], &with_var);
    assert_ne!(var.code, 0);
    assert!(
        format!("{}{}", var.stdout, var.stderr).contains("--offline"),
        "{}{}",
        var.stdout,
        var.stderr
    );
}

/// `build --sizes` reports a generic used at three types as one entry
/// with three instances, and the plain `build` prints none of it.
#[test]
fn build_sizes_groups_a_generic_over_its_instantiations() {
    let dir = package(
        "fn pick<T>(value: T) -> T {\n    value\n}\n\nfn main() {\n    let a = pick(1i64)\n    let b = pick(2i32)\n    let c = pick(3u8)\n    println(\"{a} {b} {c}\")\n}\n",
    );
    let plain = shibac(dir.path(), &["build"]);
    assert_eq!(plain.code, 0, "{}{}", plain.stdout, plain.stderr);
    assert!(
        !plain.stdout.contains("largest functions"),
        "a plain build reports no sizes: {}",
        plain.stdout
    );
    let run = shibac(dir.path(), &["build", "--sizes"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("largest functions"), "{}", run.stdout);
    assert!(
        run.stdout
            .contains("largest generics, summed over instantiations"),
        "{}",
        run.stdout
    );
    // Every generic row carries an instance count. A tiny package inlines its
    // own generics away, so the grouping claim itself is asserted by
    // `sizes::tests::a_generic_at_three_types_is_one_row_of_three_instances`;
    // what this run proves is that the table is produced from a real build.
    let row = run
        .stdout
        .lines()
        .skip_while(|line| !line.contains("largest generics"))
        .skip(1)
        .find(|line| line.contains('x'))
        .unwrap_or_else(|| panic!("no generic row in:\n{}", run.stdout));
    assert!(
        row.split_whitespace().any(|word| word
            .strip_suffix('x')
            .and_then(|n| n.parse::<usize>().ok())
            .is_some()),
        "a generic row carries an instance count: {row}"
    );
    // The JSON form carries the same two tables.
    let json = shibac(dir.path(), &["build", "--sizes", "--json"]);
    assert_eq!(json.code, 0, "{}{}", json.stdout, json.stderr);
    let data = &envelope(&json)["data"];
    assert!(data["symbols"].as_u64().unwrap_or(0) > 0, "{data}");
    assert!(!data["functions"].as_array().unwrap().is_empty(), "{data}");
    let generics = data["generics"].as_array().unwrap();
    assert!(!generics.is_empty(), "{data}");
    assert!(
        generics
            .iter()
            .all(|row| row["instances"].as_u64().unwrap_or(0) >= 1),
        "every generic row has at least one instance: {generics:?}"
    );
}

/// A second `--sizes` run reports the same tables. The second build
/// writes no artifact — it relinks from the warm cache — so the object set has
/// to be found from the profile directory rather than from what this run
/// produced.
#[test]
fn build_sizes_reports_on_a_warm_rerun_too() {
    let dir = package("fn main() {\n    println(\"hi\")\n}\n");
    let cold = shibac(dir.path(), &["build", "--sizes"]);
    assert_eq!(cold.code, 0, "{}{}", cold.stdout, cold.stderr);
    assert!(cold.stdout.contains("largest functions"), "{}", cold.stdout);
    let warm = shibac(dir.path(), &["build", "--sizes"]);
    assert_eq!(warm.code, 0, "{}{}", warm.stdout, warm.stderr);
    assert!(
        warm.stdout.contains("largest functions"),
        "a warm rerun still measures the objects: {}",
        warm.stdout
    );
    // The same objects, so the same top function.
    let first = cold
        .stdout
        .lines()
        .skip_while(|line| !line.contains("largest functions"))
        .nth(1)
        .expect("a function row");
    let again = warm
        .stdout
        .lines()
        .skip_while(|line| !line.contains("largest functions"))
        .nth(1)
        .expect("a function row");
    assert_eq!(first, again, "the same objects give the same answer");
}

/// Where a test's daemon listens, apart from the user's; stopped at the end.
struct OwnDaemon(tempfile::TempDir);

impl OwnDaemon {
    fn new() -> OwnDaemon {
        // A socket's path must be short.
        let mut dir = tempfile::Builder::new();
        dir.prefix("sd");
        OwnDaemon(
            if cfg!(unix) {
                dir.tempdir_in("/tmp")
            } else {
                dir.tempdir()
            }
            .expect("a directory"),
        )
    }

    fn var(&self) -> (&str, &str) {
        ("XDG_RUNTIME_DIR", self.0.path().to_str().expect("UTF-8"))
    }
}

impl Drop for OwnDaemon {
    fn drop(&mut self) {
        let _ = shibac_env(self.0.path(), &["daemon", "stop"], &[self.var()]);
    }
}

/// The timing variables force an in-process check, so a
/// measurement labelled "warm daemon" would be wrong. The client says so.
#[cfg(unix)] // there is no daemon on Windows, so a check is never a surprise in-process
#[test]
fn a_timing_variable_says_the_check_runs_in_process() {
    let dir = package("fn main() {}\n");
    let note = "note: SHIBA_TIMINGS/SHIBA_TIME_PASSES run check in-process, not through the daemon";
    for var in ["SHIBA_TIMINGS", "SHIBA_TIME_PASSES"] {
        let run = shibac_env(
            dir.path(),
            &["check"],
            &[(var, "1"), ("SHIBA_DAEMON", "auto")],
        );
        assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
        assert!(
            run.stderr.contains(note),
            "{var} must say the check is in-process: {}",
            run.stderr
        );
    }
    // Without either variable the note is absent.
    let own = OwnDaemon::new();
    let plain = shibac_env(
        dir.path(),
        &["check"],
        &[("SHIBA_DAEMON", "auto"), own.var()],
    );
    assert!(!plain.stderr.contains(note), "{}", plain.stderr);
    // And so it is under `--no-daemon`, which is in-process for its own reason:
    // the note explains a *surprise*, and there is none when the user asked for
    // in-process. Both variables set, so this fails if the note is hoisted above
    // the `Mode::Never` return.
    for var in ["SHIBA_TIMINGS", "SHIBA_TIME_PASSES"] {
        let no_daemon = shibac_env(dir.path(), &["check", "--no-daemon"], &[(var, "1")]);
        assert_eq!(
            no_daemon.code, 0,
            "{}{}",
            no_daemon.stdout, no_daemon.stderr
        );
        assert!(
            !no_daemon.stderr.contains(note),
            "--no-daemon already says in-process, so {var} must not add the note: {}",
            no_daemon.stderr
        );
    }
}

/// Under `SHIBA_TIME_PASSES` a tiny program still prints a
/// non-zero estimate per structure, so the split is readable on any input.
#[test]
fn the_memory_estimate_names_its_structures() {
    let dir = package("fn helper(x: i32) -> i32 {\n    return x + 1\n}\n\nfn main() {\n    println(\"{}\", helper(1))\n}\n");
    let run = shibac_env(dir.path(), &["check"], &[("SHIBA_TIME_PASSES", "1")]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stderr.contains("mem after bodies (estimate, not RSS)"),
        "the header names the pass and disclaims RSS: {}",
        run.stderr
    );
    // Every structure the pass holds must be counted, and each must be > 0:
    // a zero would mean the walk missed the structure entirely.
    for label in ["types", "bodies", "items", "sources"] {
        // An estimate row is `    <label>  <mb> MB (<bytes> B)  <detail>`;
        // other lines also start with these words (`bodies: 0 verdicts reused`).
        let line = run
            .stderr
            .lines()
            .find(|line| line.trim_start().starts_with(label) && line.contains(" B)  "))
            .unwrap_or_else(|| panic!("no {label} row in: {}", run.stderr));
        // The exact byte count, not the MB: a tiny program's structures round
        // to 0.0 MB, which cannot be told from a structure the walk missed.
        let bytes: usize = line
            .split_once('(')
            .and_then(|(_, rest)| rest.split_once(" B)"))
            .and_then(|(n, _)| n.trim().parse().ok())
            .unwrap_or_else(|| panic!("no byte count in {line:?}"));
        assert!(bytes > 0, "{label} is {bytes} B: {}", run.stderr);
    }
}

/// Without the variable nothing is printed, so a normal run's
/// stderr is unchanged.
#[test]
fn the_memory_estimate_is_silent_without_the_variable() {
    let dir = package("fn main() {}\n");
    // Both variables ask for the split, and `shibac_cmd` does not clear the
    // parent's environment: a developer running the suite with either set would
    // otherwise see this fail on a build that is behaving correctly.
    let mut command = crate::shibac_cmd();
    command
        .current_dir(dir.path())
        .args(["check"])
        .env_remove("SHIBA_TIME_PASSES")
        .env_remove("SHIBA_TIMINGS");
    let output = command.output().expect("run shibac");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(!stderr.contains("mem after"), "{stderr}");
}

/// The allocator settings a small machine relaunches shibac with
/// stop at shibac: the program it runs does not see them.
#[test]
fn a_small_memory_relaunch_does_not_leak_allocator_settings() {
    let main = "fn main() {\n    for name in [\"MallocMaxMagazines\", \"MALLOC_ARENA_MAX\", \"SHIBA_ALLOC_RELAUNCHED\"] {\n        println!(\"{} {}\", name, std::env::var(name).is_ok())\n    }\n}\n";
    let dir = package(main);
    let ran = shibac_env(
        dir.path(),
        &["run"],
        &[("SHIBA_MEMORY_MB", "8192"), ("SHIBA_DAEMON", "0")],
    );
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        "MallocMaxMagazines false\nMALLOC_ARENA_MAX false\nSHIBA_ALLOC_RELAUNCHED false\n"
    );
}

/// A package in `root` whose `build.shiba` is `script`.
#[cfg(unix)]
fn script_package(root: &Path, script: &str) {
    fs::create_dir_all(root.join("src")).expect("src");
    fs::write(
        root.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::write(root.join("src/main.shiba"), "fn main() {}\n").expect("main");
    fs::write(root.join("build.shiba"), script).expect("script");
}

/// A script writes `OUT_DIR` and its own `TMPDIR`, nothing else, and a
/// C compiler it starts still works.
#[cfg(unix)]
#[test]
fn a_build_script_writes_only_out_dir_and_tmpdir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let victim = dir.path().join("victim");
    let script = format!(
        r#"use std::env
use std::fs
use std::process::Command

fn main() {{
    let out = env::var("OUT_DIR").unwrap()
    let tmp = env::var("TMPDIR").unwrap()
    fs::write(format("{{tmp}}/scratch"), "x").unwrap()
    fs::write(format("{{out}}/a.c"), "int f(void) {{ return 0; }}\n").unwrap()
    let done = Command::new("cc").arg("-c").arg(format("{{out}}/a.c").as_str()).arg("-o").arg(format("{{out}}/a.o").as_str()).status().unwrap()
    assert(done.success(), "cc")
    let wrote = fs::write("{victim}", "no").is_ok()
    fs::write(format("{{out}}/report"), format("{{wrote}} {{tmp}}")).unwrap()
}}
"#,
        victim = victim.display()
    );
    let root = dir.path().join("app");
    script_package(&root, &script);
    let run = shibac(&root, &["check"]);
    if run.stdout.contains("needs a sandbox") || run.stderr.contains("needs a sandbox") {
        eprintln!("skipping: no sandbox on this machine");
        return;
    }
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let report =
        fs::read_to_string(root.join("target/shiba/debug/.build/out/report")).expect("the report");
    let (wrote, tmp) = report.split_once(' ').expect("two words");
    assert_eq!(wrote, "false", "{report}");
    assert!(!victim.exists(), "the sandbox allowed a write");
    assert!(!Path::new(tmp).exists(), "TMPDIR `{tmp}` outlived the run");
}

/// A directory name cannot add rules to the sandbox profile.
#[cfg(unix)]
#[test]
fn a_quote_in_the_path_does_not_open_the_sandbox() {
    let outside = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let victim = outside.path().join("victim");
    let script = format!(
        "use std::fs\n\nfn main() {{\n    let _ = fs::write(\"{}\", \"no\")\n}}\n",
        victim.display()
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("a\")) (allow file-write*) ;");
    script_package(&root, &script);
    let run = shibac(&root, &["check"]);
    if run.stdout.contains("needs a sandbox") || run.stderr.contains("needs a sandbox") {
        eprintln!("skipping: no sandbox on this machine");
        return;
    }
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(!victim.exists(), "the sandbox allowed a write");
}

/// A directive that is no library name or path is refused by name,
/// before the linker sees it.
#[cfg(unix)]
#[test]
fn a_bad_link_directive_is_an_error() {
    for bad in [
        "link-lib=-Wl,--totally-bogus-flag",
        "link-lib=-framework Cocoa -Wl,-x",
        "link-lib=",
        "link-search= -Wl,-x",
        "link-search=",
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        script_package(
            dir.path(),
            &format!("fn main() {{\n    println(\"shiba:{bad}\")\n}}\n"),
        );
        let run = shibac(dir.path(), &["build", "--allow-unsandboxed-build"]);
        let text = run.stdout + &run.stderr;
        assert_eq!(run.code, 3, "{bad}: {text}");
        assert!(
            text.contains("E1014") && text.contains(&format!("shiba:{bad}")),
            "{bad}: {text}"
        );
        assert!(!text.contains("ld: "), "{bad}: {text}");
    }
}

/// A script outside the package root panics at its absolute path, the
/// same in debug and release.
#[cfg(unix)]
#[test]
fn a_script_panic_names_its_file_absolutely() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    let script = base.join("x.shiba");
    fs::write(&script, "fn main() {\n    panic(\"boom\")\n}\n").expect("script");
    let want = format!("{}\"", script.display());
    for args in [
        &["run", "x.shiba"][..],
        &["run", "--release", "x.shiba"][..],
    ] {
        // `--release` is the LLVM backend's.
        if args.contains(&"--release") && !cfg!(feature = "llvm") {
            continue;
        }
        let run = shibac(&base, args);
        let text = run.stdout + &run.stderr;
        assert!(
            text.contains(&want) && !text.contains("../"),
            "{args:?}: {text}"
        );
    }
    // A package's own file stays root-relative.
    let root = base.join("app");
    script_package(&root, "fn main() {}\n");
    fs::remove_file(root.join("build.shiba")).expect("no script");
    fs::write(
        root.join("src/main.shiba"),
        "fn main() {\n    panic(\"boom\")\n}\n",
    )
    .expect("main");
    for args in [&["run"][..], &["run", "--release"][..]] {
        if args.contains(&"--release") && !cfg!(feature = "llvm") {
            continue;
        }
        let run = shibac(&root, args);
        let text = run.stdout + &run.stderr;
        assert!(text.contains("src/main.shiba"), "{args:?}: {text}");
        assert!(!text.contains("app/src/main.shiba"), "{args:?}: {text}");
    }
}

/// A search path is one argument, whatever it holds: never re-split.
#[cfg(unix)]
#[test]
fn a_link_search_path_is_never_split_into_flags() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("a -Wl,--totally-bogus-flag");
    script_package(
        &root,
        "fn main() {\n    println(\"shiba:link-search=b -Wl,--also-bogus\")\n}\n",
    );
    let run = shibac(&root, &["build", "--allow-unsandboxed-build"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
}

/// An `OUT_DIR` left as a symlink does not widen the sandbox to its
/// target.
#[cfg(unix)]
#[test]
fn a_symlinked_out_dir_does_not_open_the_sandbox() {
    let outside = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let dir = tempfile::tempdir().expect("tempdir");
    script_package(
        dir.path(),
        "use std::env\nuse std::fs\n\nfn main() {\n    let out = env::var(\"OUT_DIR\").unwrap()\n    let _ = fs::write(format(\"{out}/victim\"), \"no\")\n}\n",
    );
    let out = dir.path().join("target/shiba/debug/.build/out");
    fs::create_dir_all(out.parent().expect("parent")).expect("build dir");
    std::os::unix::fs::symlink(outside.path(), &out).expect("symlink");
    let run = shibac(dir.path(), &["check"]);
    if run.stdout.contains("needs a sandbox") || run.stderr.contains("needs a sandbox") {
        eprintln!("skipping: no sandbox on this machine");
        return;
    }
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        !outside.path().join("victim").exists(),
        "wrote through the link"
    );
    assert!(out.join("victim").exists() && !out.is_symlink());
}
