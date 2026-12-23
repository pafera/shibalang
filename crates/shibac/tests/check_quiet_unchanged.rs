//! A green `check` does not print the warnings of unchanged files again: on a
//! large package they fill 93 KB.
//!
//! The second check of an unchanged file reports what changed, then one line
//! naming how much it hid. `--all-warnings` and `--json` still print all, and
//! the `N warnings` line still counts every one of them.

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

/// A package whose two files each warn once (`as_truncating`).
fn package() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(dir.path().join("src/main.shiba"), ONE).expect("main");
    fs::write(dir.path().join("src/other.shiba"), OTHER).expect("other");
    dir
}

const ONE: &str = "mod other\n\nfn narrow(n: i64) -> i32 {\n    n as i32\n}\n\n\
                   fn main() {\n    println(\"{} {}\", narrow(4), other::wide(2))\n}\n";
const OTHER: &str = "pub fn wide(n: i64) -> i32 {\n    n as i32\n}\n";

/// `ONE` with a different narrowing, so the file still warns but changed.
const ONE_CHANGED: &str = "mod other\n\nfn narrow(n: i64) -> i16 {\n    n as i16\n}\n\n\
                             fn main() {\n    println(\"{} {}\", narrow(4), other::wide(2))\n}\n";

/// The warnings `check` printed, in the human form: one JSON line each.
fn warnings(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.contains("\"severity\":\"warning\""))
        .map(str::to_string)
        .collect()
}

#[test]
fn an_unchanged_file_s_warnings_are_one_line_on_the_second_check() {
    let dir = package();
    let (code, out, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(warnings(&out).len(), 2, "the first check prints all: {out}");

    let (code, out, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        warnings(&out).is_empty(),
        "nothing changed, so nothing is printed: {out}"
    );
    assert!(
        err.contains("2 warning(s) in 2 unchanged file(s)"),
        "the hidden ones are counted: {err}"
    );
    assert!(err.contains("--all-warnings"), "the way out: {err}");
    assert!(
        err.contains("2 warnings"),
        "the total still counts every warning: {err}"
    );
}

#[test]
fn a_changed_file_s_warnings_still_print() {
    let dir = package();
    let (code, _, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0, "{err}");
    fs::write(dir.path().join("src/main.shiba"), ONE_CHANGED).expect("main");
    let (code, out, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0, "{err}");
    let shown = warnings(&out);
    assert_eq!(shown.len(), 1, "the unchanged file is hidden: {out}");
    assert!(
        shown[0].contains("main.shiba"),
        "the one shown is the changed file's: {shown:?}"
    );
    assert!(err.contains("1 warning(s) in 1 unchanged file(s)"), "{err}");
}

#[test]
fn all_warnings_and_json_print_everything() {
    let dir = package();
    let (code, _, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0, "{err}");

    let (code, out, err) = shibac(dir.path(), &["check", "--all-warnings"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(warnings(&out).len(), 2, "{out}");
    assert!(!err.contains("unchanged file(s)"), "{err}");

    let (code, out, err) = shibac(dir.path(), &["check", "--json"]);
    assert_eq!(code, 0, "{err}");
    let value: serde_json::Value = serde_json::from_str(out.trim()).expect("one object");
    assert_eq!(
        value["diagnostics"].as_array().map(Vec::len),
        Some(2),
        "{out}"
    );
}

#[test]
fn canonical_prints_every_warning() {
    let dir = package();
    let (code, _, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0, "{err}");
    // `--canonical` is the flag whose job is to show what a default run hides.
    let (code, out, err) = shibac(dir.path(), &["check", "--canonical"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(warnings(&out).len(), 2, "{out}");
    assert!(!err.contains("unchanged file(s)"), "{err}");
}

#[test]
fn a_filtered_run_does_not_hide_what_it_never_showed() {
    let dir = package();
    // `--only` prints one file's warnings; the other was never read.
    let (code, out, err) = shibac(dir.path(), &["check", "--only", "src/main.shiba"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(warnings(&out).len(), 1, "{out}");
    // A filtered run leaves no record, so the next check is a first check: it
    // prints every warning rather than hiding one the reader never saw.
    let (code, out, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        warnings(&out).len(),
        2,
        "both are shown, the unread file's included: {out}"
    );
    assert!(!err.contains("unchanged file(s)"), "{err}");
}

#[test]
fn an_error_prints_everything() {
    let dir = package();
    let (code, _, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0, "{err}");
    fs::write(
        dir.path().join("src/main.shiba"),
        "mod other\n\nfn main() {\n    let x: i64 = \"text\"\n    println(\"{}\", other::wide(2))\n}\n",
    )
    .expect("main");
    let (code, out, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 1, "{err}");
    assert!(
        warnings(&out)
            .iter()
            .any(|line| line.contains("other.shiba")),
        "an unchanged file's warning shows when the check fails: {out}"
    );
}

#[test]
fn the_spelling_notes_are_one_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    // A `;` is a `W0006` Rust spelling: one in `main`, two in `other`.
    fs::write(
        dir.path().join("src/main.shiba"),
        "mod other\n\nfn main() {\n    let x = 1;\n    println(\"{} {}\", x, other::wide(2))\n}\n",
    )
    .expect("main");
    fs::write(
        dir.path().join("src/other.shiba"),
        "pub fn wide(n: i64) -> i64 {\n    let m = n + 1;\n    let k = m + 1;\n    k\n}\n",
    )
    .expect("other");
    let (code, _, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0, "{err}");
    let notes: Vec<&str> = err
        .lines()
        .filter(|l| l.contains("Rust spelling"))
        .collect();
    assert_eq!(notes.len(), 1, "one line, not one per file: {err}");
    assert!(
        notes[0].contains("Rust spelling(s) in 2 file(s), first at "),
        "the file count: {notes:?}"
    );
    // The total is every file's, so it is more than either file's own.
    let total: usize = notes[0]
        .split(' ')
        .nth(1)
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    assert!(total >= 5, "the total is every spelling: {notes:?}");
}
