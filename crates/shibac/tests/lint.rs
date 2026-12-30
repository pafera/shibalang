//! `shiba.lint`: accepted warnings stay accepted, and the file goes stale
//! when the code it records changes.

use std::fs;
use std::path::Path;

fn shibac(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run shibac");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// A package with two `as_truncating` warnings.
fn package(body: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(dir.path().join("src/main.shiba"), body).expect("main");
    dir
}

const TWO: &str = "fn widen(n: usize) -> i64 {\n    n as i64\n}\n\n\
                   fn narrow(n: i64) -> i32 {\n    n as i32\n}\n\n\
                   fn main() {\n    println(\"{} {}\", widen(3), narrow(4))\n}\n";

const ONE: &str = "fn widen(n: usize) -> i64 {\n    n as i64\n}\n\n\
                   fn main() {\n    println(\"{}\", widen(3))\n}\n";

#[test]
fn an_accepted_warning_is_not_reported_again() {
    let dir = package(TWO);
    let (code, out, _) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0);
    assert_eq!(
        out.matches("\"idiom\":\"as_truncating\"").count(),
        2,
        "{out}"
    );

    let (code, _, err) = shibac(dir.path(), &["check", "--update-lint"]);
    assert_eq!(code, 0, "{err}");
    let written = fs::read_to_string(dir.path().join("shiba.lint")).expect("baseline");
    assert!(
        written.contains("W0008 as_truncating src/main.shiba 2"),
        "{written}"
    );

    let (code, out, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0);
    assert!(!out.contains("as_truncating"), "still reported: {out}");
    assert!(err.contains("2 warning(s) accepted"), "{err}");
}

#[test]
fn a_new_warning_still_shows_and_an_old_entry_goes_stale() {
    let dir = package(TWO);
    let (code, _, err) = shibac(dir.path(), &["check", "--update-lint"]);
    assert_eq!(code, 0, "{err}");

    // One of the two sites is gone: the entry records one more than it finds.
    fs::write(dir.path().join("src/main.shiba"), ONE).expect("main");
    let (code, out, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0);
    assert!(
        !out.contains("as_truncating"),
        "the surviving site is accepted: {out}"
    );
    assert!(
        err.contains("no longer matches"),
        "the stale entry is named: {err}"
    );
}

#[test]
fn json_counts_leave_the_accepted_ones_out() {
    let dir = package(TWO);
    let (code, _, err) = shibac(dir.path(), &["check", "--update-lint"]);
    assert_eq!(code, 0, "{err}");
    let (code, out, _) = shibac(dir.path(), &["check", "--json"]);
    assert_eq!(code, 0);
    let value: serde_json::Value = serde_json::from_str(out.trim()).expect("one object");
    assert_eq!(
        value["diagnostics"].as_array().map(Vec::len),
        Some(0),
        "{out}"
    );
    assert_eq!(value["data"]["warnings"].as_u64(), Some(0), "{out}");
}

/// Three accepted spellings and idioms (`W0006` `macro`, `assign_op`,
/// `question_mark`) and one reported idiom (`as_truncating`).
const ACCEPTED: &str = "fn half(n: i64) -> Option<i64> {\n    let v = match Some(n) {\n        \
                        Some(v) => v\n        None => { return None }\n    }\n    Some(v / 2)\n}\n\n\
                        fn main() {\n    println!(\"x\");\n    let mut x = 1\n    x = x + 1\n    \
                        let n: i64 = 300\n    let b = n as u8\n    println(\"{x} {b} {:?}\", half(4))\n}\n";

fn diagnostics(out: &str) -> (Vec<String>, serde_json::Value) {
    let value: serde_json::Value = serde_json::from_str(out.trim()).expect("one object");
    let names = value["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|diag| {
            let name = diag["idiom"].as_str().or(diag["spelling"].as_str());
            format!(
                "{} {}",
                diag["code"].as_str().unwrap_or(""),
                name.unwrap_or("-")
            )
        })
        .collect();
    (names, value["data"].clone())
}

#[test]
fn accepted_spellings_are_silent_unless_canonical() {
    let dir = package(ACCEPTED);
    let (code, out, _) = shibac(dir.path(), &["check", "--json", "--no-daemon"]);
    assert_eq!(code, 0, "{out}");
    let (names, data) = diagnostics(&out);
    assert_eq!(names, ["W0008 as_truncating"], "{out}");
    assert!(data["accepted"].as_u64().unwrap_or(0) >= 3, "{out}");

    let (code, out, _) = shibac(
        dir.path(),
        &["check", "--json", "--canonical", "--no-daemon"],
    );
    assert_eq!(code, 0, "{out}");
    let (names, data) = diagnostics(&out);
    for want in [
        "W0006 macro",
        "W0008 assign_op",
        "W0008 question_mark",
        "W0008 as_truncating",
    ] {
        assert!(names.iter().any(|name| name == want), "{want}: {out}");
    }
    assert_eq!(data["accepted"].as_u64(), Some(0), "{out}");

    // Human output: no fold line unless asked.
    let (_, _, err) = shibac(dir.path(), &["check", "--diag", "human", "--no-daemon"]);
    assert!(!err.contains("spelling warning"), "{err}");
    let (_, _, err) = shibac(
        dir.path(),
        &["check", "--diag", "human", "--canonical", "--no-daemon"],
    );
    assert!(err.contains("spelling warning(s) (W0006)"), "{err}");

    // `--strict` still rejects.
    let (code, out, _) = shibac(dir.path(), &["check", "--json", "--strict", "--no-daemon"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("\"E0901\""), "{out}");

    // The build left the source alone; `fix` still rewrites it.
    let main = dir.path().join("src/main.shiba");
    assert_eq!(fs::read_to_string(&main).expect("main"), ACCEPTED);
    let (code, _, err) = shibac(dir.path(), &["fix", "--no-daemon"]);
    assert_eq!(code, 0, "{err}");
    let fixed = fs::read_to_string(&main).expect("main");
    assert!(fixed.contains("x += 1"), "{fixed}");
    assert!(fixed.contains("let v = Some(n)?"), "{fixed}");
    assert!(fixed.contains("println(\"x\")\n"), "{fixed}");
    assert!(fixed.contains("n as u8"), "{fixed}");
}

#[test]
fn an_accepted_idiom_in_the_baseline_is_not_stale() {
    let dir = package(ACCEPTED);
    fs::write(
        dir.path().join("shiba.lint"),
        "W0008 assign_op src/main.shiba 3\nW0006 macro src/main.shiba 2\n",
    )
    .expect("baseline");
    let (code, _, err) = shibac(dir.path(), &["check", "--no-daemon"]);
    assert_eq!(code, 0, "{err}");
    assert!(!err.contains("no longer matches"), "{err}");

    let (code, _, err) = shibac(dir.path(), &["check", "--update-lint", "--canonical"]);
    assert_eq!(code, 0, "{err}");
    let written = fs::read_to_string(dir.path().join("shiba.lint")).expect("baseline");
    assert!(written.contains("W0008 as_truncating"), "{written}");
    assert!(!written.contains("assign_op"), "{written}");
    assert!(!written.contains("W0006"), "{written}");
}

/// `fmt` lints nothing, so the baseline is neither applied nor stale.
#[test]
fn fmt_does_not_report_the_baseline_stale() {
    let dir = package(TWO);
    let (code, _, err) = shibac(dir.path(), &["check", "--update-lint"]);
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = shibac(dir.path(), &["fmt", "--check", "--no-daemon"]);
    assert_eq!(code, 0, "{err}");
    assert!(!err.contains("no longer matches"), "{err}");
    assert!(!err.contains("shiba.lint"), "{err}");
}

/// A `[[bin]]` sharing the package's modules reports their warnings
/// once, and the baseline accepts them for every program built.
#[test]
fn every_bin_is_covered_by_the_baseline() {
    let dir = package("use shared\n\nfn main() {\n    println(\"{}\", shared::narrow(4))\n}\n");
    let root = dir.path();
    fs::write(
        root.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[[bin]]\nname = \"two\"\n",
    )
    .expect("manifest");
    fs::write(
        root.join("src/shared.shiba"),
        "pub fn narrow(n: i64) -> i32 {\n    n as i32\n}\n",
    )
    .expect("shared");
    fs::create_dir_all(root.join("src/bin")).expect("bin");
    fs::write(
        root.join("src/bin/two.shiba"),
        "fn main() {\n    println(\"{}\", pkg::shared::narrow(5))\n}\n",
    )
    .expect("two");
    let (code, out, err) = shibac(root, &["build", "--no-daemon"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out.matches("as_truncating").count() + err.matches("as_truncating").count(),
        1,
        "{out}{err}"
    );

    let (code, _, err) = shibac(root, &["check", "--update-lint"]);
    assert_eq!(code, 0, "{err}");
    let (code, out, err) = shibac(root, &["build", "--no-daemon"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        !out.contains("as_truncating") && !err.contains("as_truncating"),
        "{out}{err}"
    );
    assert!(
        out.contains("built two") || err.contains("built two"),
        "{out}{err}"
    );
    assert!(!err.contains("no longer matches"), "{err}");
}

/// `--update-lint` keeps the `#` lines above an entry that survives and
/// drops those of one that goes.
#[test]
fn update_lint_keeps_comments_of_surviving_entries() {
    let dir = package(TWO);
    let (code, _, err) = shibac(dir.path(), &["check", "--update-lint"]);
    assert_eq!(code, 0, "{err}");
    let path = dir.path().join("shiba.lint");
    let written = fs::read_to_string(&path).expect("baseline");
    let header: String = written
        .lines()
        .take(3)
        .map(|line| format!("{line}\n"))
        .collect();
    fs::write(
        &path,
        format!(
            "{header}# Why we keep it.\n# Second line.\nW0008 as_truncating src/main.shiba 2\n\
             # Gone with its entry.\nW0008 sleep_poll src/main.shiba 1\n# Trailing.\n"
        ),
    )
    .expect("baseline");
    let (code, _, err) = shibac(dir.path(), &["check", "--update-lint"]);
    assert_eq!(code, 0, "{err}");
    let written = fs::read_to_string(&path).expect("baseline");
    assert_eq!(
        written,
        format!(
            "{header}# Why we keep it.\n# Second line.\nW0008 as_truncating src/main.shiba 2\n# Trailing.\n"
        )
    );
}

/// A listing's closures, typed where their callee already says so.
const LISTING: &str = "use std::json\n\nstruct Row {\n    name: String\n    size: i64\n}\n\n\
                       fn names(rows: &Vec<Row>) -> Vec<json::Value> {\n    \
                       rows.iter().map(fn(row: &Row) -> json::Value { json::Value::text(&row.name) }).collect()\n}\n\n\
                       fn sorted(mut rows: Vec<Row>) -> Vec<Row> {\n    \
                       rows.sort_by(fn(a: &Row, b: &Row) -> std::cmp::Ordering { a.name.cmp(&b.name) })\n    \
                       rows.retain(fn(row: &Row) -> bool { row.size > 0 })\n    rows\n}\n\n\
                       fn main() {\n    let pick = fn(row: &Row) -> i64 { row.size }\n    \
                       let rows = sorted(vec![Row { name: \"b\".to_string(), size: 2 }, Row { name: \"a\".to_string(), size: 1 }])\n    \
                       let total: i64 = rows.iter().map(pick).sum()\n    \
                       println(\"{total} {:?}\", names(&rows))\n}\n";

#[test]
fn closure_annotations_are_accepted_and_fix_reaches_a_fixpoint() {
    let dir = package(LISTING);
    let (code, out, _) = shibac(dir.path(), &["check", "--json", "--no-daemon"]);
    assert_eq!(code, 0, "{out}");
    let (names, data) = diagnostics(&out);
    assert!(names.is_empty(), "{out}");
    assert_eq!(data["accepted"].as_u64(), Some(3), "{out}");
    let (_, out, _) = shibac(
        dir.path(),
        &["check", "--json", "--canonical", "--no-daemon"],
    );
    let (names, _) = diagnostics(&out);
    assert_eq!(names, ["W0008 closure_annotation"; 3], "{out}");

    let main = dir.path().join("src/main.shiba");
    let (code, _, err) = shibac(dir.path(), &["fix", "--no-daemon"]);
    assert_eq!(code, 0, "{err}");
    let fixed = fs::read_to_string(&main).expect("main");
    assert!(fixed.contains("map(fn(row) -> json::Value {"), "{fixed}");
    assert!(fixed.contains("sort_by(fn(a, b) {"), "{fixed}");
    assert!(fixed.contains("retain(fn(row) {"), "{fixed}");
    assert!(
        fixed.contains("let pick = fn(row: &Row) -> i64 {"),
        "{fixed}"
    );
    let (code, _, err) = shibac(dir.path(), &["fix", "--no-daemon"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(fs::read_to_string(&main).expect("main"), fixed);
    let (code, out, err) = shibac(dir.path(), &["run", "--no-daemon"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("3 ["), "{out}");
}

/// An annotation that only elides the expected lifetime is redundant, and
/// taking it out does not count as a change of meaning.
#[test]
fn fix_takes_out_an_annotation_with_an_elided_lifetime() {
    let dir = package(
        "fn many<T, F>(x: T, f: F) -> T where F: Fn(T) -> T { f(x) }\n\n\
         fn main() {\n    println(\"{}\", many(\"a\", fn(s: &str) -> &str { s }))\n}\n",
    );
    let (code, _, err) = shibac(dir.path(), &["fix", "--no-daemon"]);
    assert_eq!(code, 0, "{err}");
    let fixed = fs::read_to_string(dir.path().join("src/main.shiba")).expect("main");
    assert!(fixed.contains("many(\"a\", fn(s) { s })"), "{fixed}");
}

/// The `,` after the only argument goes with it.
#[test]
fn fix_takes_out_an_ordering_on_a_line_of_its_own() {
    let dir = package(
        "use std::sync::atomic::{AtomicI64, Ordering}\n\nfn main() {\n    \
         let n = AtomicI64::new(3)\n    println(\"{}\", n.load(\n        Ordering::Relaxed,\n    ))\n    \
         let _ = (n.load(Ordering::Relaxed)) as f64\n    \
         let _ = ((n.load(Ordering::Relaxed))).max(1)\n    \
         let _ = -(n.load(Ordering::Relaxed))\n    \
         println(\"{}\", (n.load(Ordering::Relaxed,)))\n}\n",
    );
    let (code, _, err) = shibac(dir.path(), &["fix", "--no-daemon"]);
    assert_eq!(code, 0, "{err}");
    let fixed = fs::read_to_string(dir.path().join("src/main.shiba")).expect("main");
    assert_eq!(fixed.matches("n.load()").count(), 5, "{fixed}");
    assert!(!fixed.contains("Ordering::"), "{fixed}");
    let (code, _, err) = shibac(dir.path(), &["check", "--no-daemon"]);
    assert_eq!(code, 0, "{fixed} {err}");
}

const IDIOMS: &str = "fn main() {\n    let s = \"a\".to_string()\n    let t = String::from(s.as_str())\n    println(\"{} {}\", s, t)\n}\n";

/// Hidden idioms are counted in one line, `[lints]` turns them on, and
/// `fix --idioms` is accepted.
#[test]
fn hidden_idioms_are_summarised_and_lints_turn_them_on() {
    let dir = package(IDIOMS);
    let (code, _, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("1 idiom note(s) hidden"), "{err}");
    assert!(err.contains("`shibac fix` applies 1"), "{err}");
    let (_, out, _) = shibac(dir.path(), &["check", "--json"]);
    assert!(out.contains("\"accepted_idioms\":1"), "{out}");

    let manifest = dir.path().join("shiba.toml");
    let base = fs::read_to_string(&manifest).expect("manifest");
    fs::write(&manifest, format!("{base}\n[lints]\nidioms = \"warn\"\n")).expect("lints");
    let (code, out, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("\"idiom\":\"clone\""), "{out}");
    assert!(!err.contains("idiom note(s) hidden"), "{err}");

    fs::write(&manifest, format!("{base}\n[lints]\nidioms = \"deny\"\n")).expect("lints");
    let (code, _, _) = shibac(dir.path(), &["check"]);
    assert_ne!(code, 0);

    fs::write(&manifest, format!("{base}\n[lints]\nidiom = \"deny\"\n")).expect("lints");
    let (_, out, _) = shibac(dir.path(), &["check"]);
    assert!(out.contains("did you mean `idioms`"), "{out}");

    fs::write(&manifest, base).expect("manifest");
    let (code, _, err) = shibac(dir.path(), &["fix", "--idioms"]);
    assert_eq!(code, 0, "{err}");
    let fixed = fs::read_to_string(dir.path().join("src/main.shiba")).expect("main");
    assert!(fixed.contains("s.clone()"), "{fixed}");
}

/// A `*_tests.shiba` file is only in the `cfg(test)` check, so its
/// diagnostics' file numbers are the test check's; `check` must rehome
/// them, or they name another file (std's `lib.shiba`, or `<unknown>`) and the
/// package's own warnings are reported twice.
/// A default human `check` names each file's hidden Rust spellings in one
/// line, with the first location; `--canonical` lists them instead.
#[test]
fn hidden_spellings_are_one_note_per_file() {
    let dir = package(ACCEPTED);
    let (code, _, err) = shibac(dir.path(), &["check", "--no-daemon"]);
    assert_eq!(code, 0, "{err}");
    let notes: Vec<&str> = err
        .lines()
        .filter(|l| l.contains("Rust spelling(s)"))
        .collect();
    assert_eq!(notes.len(), 1, "{err}");
    assert!(
        notes[0].contains("2 Rust spelling(s) in 1 file(s), first at "),
        "{err}"
    );
    assert!(notes[0].contains("`shibac fix` will rewrite them"), "{err}");
    let (_, out, _) = shibac(dir.path(), &["check", "--json", "--no-daemon"]);
    let value: serde_json::Value = serde_json::from_str(out.trim()).expect("json");
    assert_eq!(value["data"]["spelling_files"][0]["count"], 2, "{out}");
    let (_, _, err) = shibac(dir.path(), &["check", "--canonical", "--no-daemon"]);
    assert!(!err.contains("Rust spelling(s)"), "{err}");
    // The command the note names removes the note.
    shibac(dir.path(), &["fix", "--no-daemon"]);
    let (_, _, err) = shibac(dir.path(), &["check", "--no-daemon"]);
    assert!(!err.contains("Rust spelling(s)"), "fix kept it: {err}");
}

#[test]
fn a_test_only_files_warning_names_its_own_file() {
    let dir = package("fn widen(n: usize) -> i64 {\n    n as i64\n}\n\nfn main() {\n    println!(\"{}\", widen(3))\n}\n");
    fs::write(
        dir.path().join("src/narrow_tests.shiba"),
        "#[test]\nfn narrows(n: i64) -> i32 {\n    let k = n + 1\n    k as i32\n}\n\n#[test]\nfn it_works() {\n    println!(\"{}\", narrows(4))\n}\n",
    )
    .expect("tests");
    let (code, out, err) = shibac(dir.path(), &["check", "--json", "--no-daemon"]);
    assert_eq!(code, 0, "{out}{err}");
    let value: serde_json::Value = serde_json::from_str(out.trim()).expect("one object");
    let mut spans: Vec<(String, u64)> = value["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|diag| {
            assert_eq!(diag["code"], "W0008", "{out}");
            let span = &diag["spans"][0];
            let file = span["file"].as_str().unwrap_or("<none>");
            let file = file.rsplit(['/', '\\']).next().unwrap_or(file).to_string();
            (file, span["line"].as_u64().unwrap_or(0))
        })
        .collect();
    spans.sort();
    assert_eq!(
        spans,
        [
            ("main.shiba".to_string(), 2),
            ("narrow_tests.shiba".to_string(), 4)
        ],
        "{out}"
    );
}

/// `src/digest.shiba` is the package's own, also beside a dependency of that name.
#[test]
fn a_module_named_like_a_dependency_has_its_warnings() {
    let dir = package("mod digest\n\nfn main() {\n    println(\"{}\", digest::low(300))\n}\n");
    let write = |path: &str, text: &str| {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    };
    let low = "pub fn low(n: i64) -> u8 {\n    n as u8\n}\n";
    write("src/digest.shiba", low);
    write("dep/src/lib.shiba", low);
    write(
        "dep/shiba.toml",
        "[package]\nname = \"digest\"\nversion = \"0.1.0\"\n",
    );
    write(
        "shiba.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\ndigest = { path = \"dep\" }\n",
    );
    let (code, out, _) = shibac(dir.path(), &["check", "--json", "--no-daemon"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(diagnostics(&out).0, ["W0008 as_truncating"], "{out}");
    // Windows separates with a backslash, which JSON doubles.
    let out = out.replace(r"\\", "/");
    assert!(out.contains("src/digest.shiba"), "{out}");
    assert!(!out.contains("dep/src/lib.shiba"), "{out}");
}

#[test]
fn a_fix_still_reports_what_only_the_sizes_show() {
    for (body, code) in [
        (
            "fn big() -> usize {\n    let n: usize = std::mem::size_of::<[u64; 2305843009213693952]>();\n    n\n}\n\nfn main() {\n    println!(\"{}\", big());\n}\n",
            "E1021",
        ),
        (
            "struct A<const N: usize>\n\nimpl<const N: usize> A<N> {\n    const C: usize = 10 / N\n}\n\nfn main() {\n    println!(\"{}\", A::<0>::C);\n}\n",
            "E0729",
        ),
    ] {
        let dir = package(body);
        let (exit, out, err) = shibac(dir.path(), &["fix", "--json", "--no-daemon"]);
        assert_eq!(exit, 1, "{out}{err}");
        assert!(out.contains(code), "{out}");
    }
}
