//! Likely suggestions reach `--diag json` as `fix` objects, and `shibac fix`
//! applies only certain ones.

use std::fs;
use std::path::Path;

use serde_json::Value;

const RESOLVE: &str = "use std::collections::Mapp

enum Shape {
    Circle
    Square
}

trait Area {
    fn area(&self) -> i32
}

fn take(s: Strng) -> i32 {
    1
}

fn show(a: &Area) -> i32 {
    1
}

fn main() {
    let counter = 1
    let x = countr + 1
    let s = Circle
}
";

const METHOD: &str = "struct P {
    a: i32
    b: i32
}

fn main() {
    let q = Some(3)
    let z = q.unwrp()
    let p = P {
        a: 1,
    }
}
";

const MISMATCH: &str = "fn want_ref(x: &i64) -> i64 { return *x }
fn want_string(s: String) -> i64 { return 0 }
fn want_int(x: i64) -> i64 { return x }

fn main() {
    let n: i64 = 1
    let a = want_ref(n)
    let s = \"hi\"
    let b = want_string(s)
    let c = want_int(1i32)
    let d: i64 = &n
}
";

const REEXPORT: &str = "use pkg::Inner

fn main() {
    let x = Inner { n: 1 }
}
";

fn package(dir: &Path, source: &str) {
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"fx\"\nversion = \"0.1.0\"\nedition = \"2026\"\n",
    )
    .expect("manifest");
    fs::write(dir.join("src/main.shiba"), source).expect("source");
}

fn shibac(dir: &Path, args: &[&str]) -> String {
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run shibac");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// `(code, fix)` for each diagnostic line of `check --diag json`.
const WRONG_MODULE: &str = "use std::env

fn main() {
    let fd = env::stderr_fd()
}
";

fn diagnostics(dir: &Path) -> Vec<(String, Value)> {
    shibac(dir, &["check", "--diag", "json", "--canonical"])
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .map(|diag| {
            (
                diag["code"].as_str().unwrap_or("").to_string(),
                diag["fix"].clone(),
            )
        })
        .collect()
}

fn has_likely(diags: &[(String, Value)], code: &str, kind: &str, text: &str) -> bool {
    diags.iter().any(|(found, fix)| {
        found == code
            && fix["confidence"] == "likely"
            && fix["kind"] == kind
            && fix["text"] == text
            && fix["at"].is_u64()
    })
}

#[test]
fn likely_suggestions_are_json_fixes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), RESOLVE);
    let diags = diagnostics(tmp.path());
    for (code, kind, text) in [
        ("E0405", "replace", "Map"),
        ("E0409", "replace", "String"),
        ("E0409", "replace", "counter"),
        ("E0409", "replace", "Shape::Circle"),
        ("E0701", "insert", "dyn "),
    ] {
        assert!(
            has_likely(&diags, code, kind, text),
            "{code} {text}: {diags:?}"
        );
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), METHOD);
    let diags = diagnostics(tmp.path());
    assert!(
        has_likely(&diags, "E0715", "replace", "unwrap"),
        "{diags:?}"
    );
    // Certain fixes stay certain.
    assert!(
        diags
            .iter()
            .any(|(code, fix)| code == "E0720" && fix["confidence"] == "certain"),
        "{diags:?}"
    );

    // A member of the wrong `std` module names the module that holds it.
    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), WRONG_MODULE);
    let diags = diagnostics(tmp.path());
    assert!(
        has_likely(&diags, "E0409", "replace", "std::io"),
        "{diags:?}"
    );

    // A type mismatch names the edit that fixes it.
    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), MISMATCH);
    let diags = diagnostics(tmp.path());
    // A shared `&` of the very type is certain.
    assert!(
        diags.iter().any(|(code, fix)| code == "E0710"
            && fix["text"] == "&"
            && fix["confidence"] == "certain"),
        "E0710 &: {diags:?}"
    );
    for (kind, text) in [
        ("insert", ".to_string()"),
        ("insert", ".into()"),
        ("insert", "*"),
    ] {
        assert!(
            has_likely(&diags, "E0710", kind, text),
            "E0710 {text}: {diags:?}"
        );
    }
}

#[test]
fn a_name_below_the_named_module_is_reached_through_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), REEXPORT);
    fs::write(
        tmp.path().join("src/inner.shiba"),
        "pub struct Inner {\n    pub n: i32\n}\n",
    )
    .expect("inner");
    let diags = diagnostics(tmp.path());
    assert!(
        has_likely(&diags, "E0405", "replace", "inner::Inner"),
        "{diags:?}"
    );
}

const FIELD_CALL: &str = "struct Span {
    start: usize
    end: usize
}

fn main() {
    let m = Span { start: 1, end: 4 }
    let n = m.end()
}
";

#[test]
fn a_field_called_as_a_method_drops_the_call() {
    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), FIELD_CALL);
    let diags = diagnostics(tmp.path());
    assert!(
        diags.iter().any(|(code, fix)| code == "E0715"
            && fix["confidence"] == "certain"
            && fix["kind"] == "delete"),
        "{diags:?}"
    );
    shibac(tmp.path(), &["fix"]);
    let after = fs::read_to_string(tmp.path().join("src/main.shiba")).expect("read");
    assert!(after.contains("let n = m.end\n"), "{after}");
}

#[test]
fn fix_leaves_likely_suggestions_unapplied() {
    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), RESOLVE);
    shibac(tmp.path(), &["fix"]);
    let after = fs::read_to_string(tmp.path().join("src/main.shiba")).expect("read");
    assert_eq!(after, RESOLVE, "only likely fixes, so nothing changes");

    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), METHOD);
    shibac(tmp.path(), &["fix"]);
    let after = fs::read_to_string(tmp.path().join("src/main.shiba")).expect("read");
    assert!(
        after.contains("b: todo()"),
        "the certain fix applies: {after}"
    );
    assert!(
        after.contains("q.unwrp()"),
        "the likely one does not: {after}"
    );
}

const LOOSE: &str = "fn main() {
    let a: u32 = 1
    let b: u32 = 2
    let x: u64 = a + b
    let y: u64 = (a + b)
    let z: u64 = a
    let c: u64 = a as u32
    let w: u8 = a * b
}
";

#[test]
fn a_mismatch_fix_parenthesizes_a_loose_expression() {
    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), LOOSE);
    let diags = diagnostics(tmp.path());
    for (kind, text) in [
        ("replace", "(a + b).into()"),
        ("insert", ".into()"),
        ("replace", "(a as u32).into()"),
        ("replace", "u8::try_from(a * b).unwrap()"),
    ] {
        assert!(
            has_likely(&diags, "E0710", kind, text),
            "E0710 {text}: {diags:?}"
        );
    }
}

const INTO_VALUE: &str = "use std::json::Value

#[derive(Serialize)]
struct P {
    a: i64
}

struct Q {
    a: i64
}

fn main() {
    let p = P { a: 1 }
    let v = Value::from(&p)
    let w = Value::from(p)
    let q = Q { a: 1 }
    let x = Value::from(&q)
}
";

#[test]
fn value_from_a_serialize_type_is_to_json() {
    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), INTO_VALUE);
    let diags = diagnostics(tmp.path());
    let fixes = diags.iter().filter(|(code, fix)| {
        code == "E0744"
            && fix["confidence"] == "likely"
            && fix["text"]
                .as_str()
                .is_some_and(|text| text.ends_with(".to_json()"))
    });
    assert_eq!(fixes.count(), 2, "{diags:?}");
    let plain = diags
        .iter()
        .filter(|(code, fix)| code == "E0744" && fix.is_null());
    assert_eq!(plain.count(), 1, "{diags:?}");
}

/// Only the build writing every field once gets the derive's fixes.
#[test]
fn an_object_built_from_every_field_is_derived() {
    let tmp = tempfile::tempdir().expect("tempdir");
    package(
        tmp.path(),
        include_str!("../../../tests/ui/idiom_json_derive_build.shiba"),
    );
    let diags = diagnostics(tmp.path());
    let hints: Vec<_> = diags.iter().filter(|(code, _)| code == "W0008").collect();
    // Six `json_derive` and five `json_literal`.
    assert_eq!(hints.len(), 11, "{diags:?}");
    assert!(
        has_likely(&diags, "W0008", "insert", "#[derive(Serialize)]\n"),
        "{diags:?}"
    );
    assert_eq!(hints.iter().filter(|(_, fix)| fix.is_null()).count(), 3);
}

const TRUNCATING: &str = "use std::num::TryFromIntError

fn checked(x: u64) -> Result<u32, TryFromIntError> {
    Ok(x as u32)
}

fn plain(x: u64) -> u32 {
    x as u32
}

fn main() {
    println(\"{:?} {}\", checked(1), plain(2))
}
";

#[test]
fn as_truncating_offers_try_from_only_where_question_mark_converts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), TRUNCATING);
    let diags = diagnostics(tmp.path());
    let fixes: Vec<&Value> = diags
        .iter()
        .filter(|(code, _)| code == "W0008")
        .map(|(_, fix)| fix)
        .collect();
    assert_eq!(fixes.len(), 2, "{diags:?}");
    // Certain where `?` converts.
    assert!(
        diags.iter().any(|(code, fix)| code == "W0008"
            && fix["confidence"] == "certain"
            && fix["text"] == "u32::try_from(x)?"),
        "{diags:?}"
    );
    // A likely clamp where `?` cannot convert.
    assert!(
        fixes
            .iter()
            .any(|fix| fix["confidence"] == "likely" && fix["text"] == "u32::saturating_from(x)"),
        "{diags:?}"
    );
}

/// A `&` or a doubled brace is certain only when it compiles.
#[test]
fn certain_fixes_are_only_the_ones_that_compile() {
    let tmp = tempfile::tempdir().expect("tempdir");
    package(
        tmp.path(),
        "fn take(s: &str) -> usize { s.len() }
fn sum(v: &[i64]) -> i64 { 0 }
fn mk() -> String { String::from(\"a\") }
fn main() {
    let a = String::from(\"x\")
    let v: Vec<i32> = vec![1]
    let w: Vec<i64> = vec![1]
    take(a)
    take(mk())
    sum(v)
    sum(w)
    println(\"{}}\", 1)
    println(\"}\", 1)
}
",
    );
    let at_line = |line: u64| -> String {
        diagnostics_with_lines(tmp.path())
            .into_iter()
            .find(|(at, _)| *at == line)
            .map(|(_, confidence)| confidence)
            .unwrap_or_default()
    };
    assert_eq!(at_line(8), "certain", "a local passed to a call");
    assert_eq!(at_line(9), "likely", "a temporary");
    assert_eq!(at_line(10), "likely", "Vec<i32> for &[i64]");
    assert_eq!(at_line(11), "certain", "Vec<i64> for &[i64]");
    assert_eq!(at_line(12), "certain", "holes match the arguments");
    assert_eq!(at_line(13), "likely", "fewer holes than arguments");
}

fn diagnostics_with_lines(dir: &Path) -> Vec<(u64, String)> {
    let out = crate::shibac_cmd()
        .current_dir(dir)
        .args(["check", "--json"])
        .output()
        .expect("run shibac");
    let value: Value = serde_json::from_slice(&out.stdout).expect("json");
    value["diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|diag| {
            Some((
                diag["spans"][0]["line"].as_u64()?,
                diag["fix"]["confidence"].as_str()?.to_string(),
            ))
        })
        .collect()
}

fn fixed(source: &str) -> String {
    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), source);
    crate::shibac_cmd()
        .current_dir(tmp.path())
        .args(["fix", "--no-daemon"])
        .output()
        .expect("run shibac");
    fs::read_to_string(tmp.path().join("src/main.shiba")).expect("source")
}

/// A renamed import keeps its name, a split `use` keeps its comments,
/// and `panic!("{{")` keeps meaning `{`.
#[test]
fn certain_rewrites_keep_names_comments_and_braces() {
    let text = fixed(
        "use std::collections::btree_map::Entry\nfn main() {\n    let mut b: std::collections::BTreeMap<i32, i32> = std::collections::BTreeMap::new()\n    let e = b.entry(1)\n}\n",
    );
    assert!(
        text.starts_with("use std::collections::BTreeEntry as Entry\n"),
        "{text}"
    );
    assert!(!text.contains("use std::collections::Entry"), "{text}");
    let text = fixed(
        "use std::collections::{\n    // keep me\n    HashMap as Map, // trailing\n    HashSet, // other\n}\nfn main() {\n    let m: Map<i32, i32> = Map::new()\n}\n",
    );
    for comment in ["// keep me", "// trailing", "// other"] {
        assert!(text.contains(comment), "{text}");
    }
    assert!(text.contains("use std::collections::HashSet"), "{text}");
    let text = fixed("fn main() {\n    panic!(\"{{x}}\")\n}\n");
    assert!(text.contains("format(\"{{x}}\")"), "{text}");
}

const FN_REF: &str = "fn apply(f: &fn(i32) -> i32, x: i32) -> i32 {
    f(x)
}

fn add1(x: i32) -> i32 {
    x + 1
}

fn by_value(f: fn(i32) -> i32, x: i32) -> i32 {
    f(x)
}

fn main() {
    let a = apply(fn(x) { x + 1 }, 2)
    let b = apply(add1, 2)
    let c = by_value(fn(x) { x + 1 }, 2)
    println(\"{a} {b} {c}\")
}
";

/// `&(fn(x) { x + 1 })` is not a `&fn(..)` — the coercion to a `fn`
/// pointer happens by value — so no `&` fix is offered, and a note names the
/// parameter type that takes the closure as it is.
#[test]
fn a_fn_item_is_not_borrowed_into_a_fn_pointer() {
    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), FN_REF);
    let diags: Vec<Value> = shibac(tmp.path(), &["check", "--diag", "json", "--canonical"])
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    // Only the two `&fn(..)` calls; `by_value(fn(x) { x + 1 }, 2)` compiles.
    assert_eq!(diags.len(), 2, "{diags:?}");
    for diag in &diags {
        assert_eq!(diag["code"], "E0710", "{diag:?}");
        assert!(
            diag["fix"].is_null(),
            "a `&` fix does not compile: {diag:?}"
        );
        assert!(
            diag["note"]
                .as_str()
                .is_some_and(|text| text.contains("`fn(..)` by value")),
            "{diag:?}"
        );
    }
}

/// `Value::null()` names the unit variant `Null`, and the fix drops the
/// call's own parentheses; `Value::string(x)` names the tuple variant and
/// keeps them.
const VARIANT_CALL: &str = "use std::json::Value

fn main() {
    let a = Value::null()
    let b = Value::string(\"x\")
}
";

#[test]
fn a_lowercase_constructor_names_the_variant() {
    let tmp = tempfile::tempdir().expect("tempdir");
    package(tmp.path(), VARIANT_CALL);
    let diags = diagnostics(tmp.path());
    assert!(
        has_likely(&diags, "E0409", "replace", "Null"),
        "a unit variant is named with no call: {diags:?}"
    );
    assert!(
        has_likely(&diags, "E0409", "replace", "String("),
        "a tuple variant keeps the call: {diags:?}"
    );
    // The unit variant's own `()` is deleted by a second likely fix at the
    // call's parentheses, so the two together read `Value::Null`.
    let deletes: Vec<&Value> = diags
        .iter()
        .filter(|(code, fix)| code == "E0409" && fix["confidence"] == "likely")
        .map(|(_, fix)| fix)
        .collect();
    assert!(deletes.len() >= 2, "{diags:?}");
}
