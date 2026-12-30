//! `PORT.md` names the places where a difference can matter, and `--notes` prints those of a file.

use std::collections::BTreeSet;
use std::fs;

use crate::import::{import, shibac, tree};

fn manifest(rest: &str) -> String {
    format!(
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{rest}"
    )
}

/// The functions of `main` that the note `text` names, of a program with `code` that has no error.
fn told(code: &str, text: &str) -> BTreeSet<String> {
    let deps = "serde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\n";
    let head = "#![allow(dead_code)]\nuse std::collections::{BTreeMap, HashMap};\n\
                use serde::{Deserialize, Serialize};\nuse serde_json::{json, Map, Value};\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest(deps)),
        ("rs/src/main.rs", &format!("{head}{code}\nfn main() {{}}\n")),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let lines: Vec<&str> = files["src/main.shiba"].lines().collect();
    let found = data["findings"].as_array().expect("findings");
    (found.iter())
        .filter(|one| one["text"].as_str().is_some_and(|one| one.contains(text)))
        .map(|one| {
            let line = one["shiba"]["line"].as_u64().expect("a line") as usize;
            let own = lines[..line].iter().rev().find_map(|line| {
                let (_, name) = line.split_once("fn ")?;
                name.split(['(', '<']).next()
            });
            own.unwrap_or("none").to_string()
        })
        .collect()
}

/// Each function that starts with `yes` is told of, and no other one.
fn check(code: &str, text: &str) {
    let wanted: BTreeSet<String> = (code.split("fn ").skip(1))
        .filter_map(|rest| rest.split(['(', '<']).next())
        .filter(|name| name.starts_with("yes"))
        .map(str::to_string)
        .collect();
    assert!(!wanted.is_empty());
    assert_eq!(told(code, text), wanted, "{text}");
}

#[test]
fn json_numbers_matter_where_values_are_compared() {
    check(
        "#[derive(PartialEq)]\nstruct Row { id: u8, extra: Option<Value> }\n\
         #[derive(PartialEq)]\nstruct Plain { id: u8 }\n\
         fn yes_values(a: &Value, b: &Value) -> bool { a == b }\n\
         fn yes_number(a: &Value) -> bool { a[\"n\"] == 1 }\n\
         fn yes_literal(a: Value) { assert_eq!(a, json!({\"n\": 1})); }\n\
         fn yes_rows(a: &Row, b: &Row) -> bool { a != b }\n\
         fn yes_list(a: &[Value], b: &Value) -> bool { a.contains(b) }\n\
         fn yes_any<T: PartialEq>(a: T, b: T) -> bool { a == b }\n\
         fn yes_objects(a: &Map<String, Value>, b: &Map<String, Value>) -> bool { a == b }\n\
         fn no_text(a: &Value) -> bool { a[\"kind\"] == \"x\" }\n\
         fn no_literal(a: Value) { assert_eq!(a, json!({\"kind\": [\"x\", null, true]})); }\n\
         fn no_made(n: u8) -> Value { json!({\"n\": n}) }\n\
         fn no_plain(a: &Plain, b: &Plain) -> bool { a == b }\n\
         fn no_inside(a: &Value) -> bool { a[\"n\"].as_i64() == Some(1) }\n\
         fn no_read(a: &Value) -> Option<&Value> { a.get(\"json\") }\n",
        "`1` and `1.0`",
    );
}

#[test]
fn a_float_matters_where_it_becomes_json() {
    check(
        "#[derive(Serialize)]\nstruct Size { of: f64 }\n#[derive(Serialize)]\nstruct Count { of: u8 }\n\
         fn yes_put(a: f64) -> Value { json!({\"a\": a}) }\n\
         fn yes_struct(a: &Size) -> Value { serde_json::to_value(a).unwrap() }\n\
         fn yes_from(a: f64) -> Value { Value::from(a / 2.0) }\n\
         fn yes_given(a: Vec<f64>) -> Vec<Value> { a.into_iter().map(Value::from).collect() }\n\
         fn no_whole(a: i64) -> Value { json!({\"a\": a, \"b\": a as f64, \"c\": 1.5}) }\n\
         fn no_struct(a: &Count) -> Value { serde_json::to_value(a).unwrap() }\n\
         fn no_text(a: &Size) -> String { serde_json::to_string(a).unwrap() }\n\
         fn no_name(a: &Value) -> bool { a.is_null() }\n",
        "NaN or infinity",
    );
}

#[test]
fn the_order_of_keys_matters_where_an_object_is_made() {
    check(
        "#[derive(Serialize)]\nstruct Own { b: u8, a: u8 }\n#[derive(Deserialize)]\nstruct Has { v: Value }\n\
         fn yes_keys() -> Value { json!({\"b\": 1, \"a\": 2}) }\n\
         fn yes_inner() -> Value { json!({\"a\": {\"y\": 1, \"x\": 2}}) }\n\
         fn yes_read(a: &str) -> Value { serde_json::from_str(a).unwrap() }\n\
         fn yes_field(a: &str) -> Has { serde_json::from_str(a).unwrap() }\n\
         fn yes_struct(a: &Own) -> Value { serde_json::to_value(a).unwrap() }\n\
         fn yes_insert(a: &mut Map<String, Value>) { a.insert(\"k\".to_string(), Value::Null); }\n\
         fn yes_index(a: &mut Value) { a[\"k\"] = Value::Null; }\n\
         fn no_sorted() -> Value { json!({\"a\": 1, \"b\": {\"x\": 1, \"y\": 2}}) }\n\
         fn no_one(a: u8) -> Value { json!({\"b\": a}) }\n\
         fn no_scalar(a: &str) -> Value { Value::from(a) }\n\
         fn no_get(a: &Value) -> Option<&Value> { a.get(\"k\") }\n\
         fn no_clone(a: &Value) -> Value { a.clone() }\n\
         fn no_place(a: &mut Vec<Value>) { a[0] = Value::Null; }\n\
         fn no_typed(a: &str) -> BTreeMap<String, u8> { serde_json::from_str(a).unwrap() }\n",
        "insertion order; serde_json",
    );
}

#[test]
fn an_error_matters_where_it_is_not_dropped() {
    check(
        "fn yes_given(a: &str) -> Result<u8, serde_json::Error> { serde_json::from_str(a) }\n\
         fn yes_named(a: &str) -> String { match serde_json::from_str::<u8>(a) { Ok(_) => String::new(), Err(e) => e.to_string() } }\n\
         fn yes_some(a: &str) -> u8 { serde_json::from_str(a).unwrap() }\n\
         fn no_dropped(a: &str) -> Option<u8> { serde_json::from_str(a).ok() }\n\
         fn no_let(a: &str) -> u8 { let Ok(a) = serde_json::from_str(a) else { return 0 }; a }\n\
         fn no_if(a: &str) -> u8 { if let Ok(a) = serde_json::from_str::<u8>(a) { a } else { 0 } }\n\
         fn no_wild(a: &str) -> u8 { match serde_json::from_str(a) { Ok(a) => a, Err(_) => 0 } }\n\
         fn no_other(a: &str) -> Result<u8, String> { serde_json::from_str(a).map_err(|_| \"bad\".to_string()) }\n\
         fn no_number(a: &str) -> Result<u8, std::num::ParseIntError> { a.parse() }\n\
         fn no_json() -> Value { json!({\"json\": \"from_str\"}) }\n",
        "texts of JSON errors",
    );
}

#[test]
fn a_sum_matters_where_it_is_of_integers() {
    check(
        "use std::time::Duration;\n\
         fn yes_sum(a: u8, b: u8) -> u8 { a + b }\n\
         fn yes_add(a: &mut usize) { *a += 1; }\n\
         fn yes_less(a: &[u8]) -> usize { a.len() - 1 }\n\
         fn yes_all(a: &[u8]) -> u8 { a.iter().sum() }\n\
         fn yes_any<T: std::ops::Add<Output = T>>(a: T, b: T) -> T { a + b }\n\
         fn no_float(a: f64, b: f64) -> f64 { a * b }\n\
         fn no_floats(a: &[f64]) -> f64 { a.iter().sum() }\n\
         fn no_time(a: Duration, b: Duration) -> Duration { a + b }\n\
         fn no_text(a: String, b: &str) -> String { a + b }\n\
         fn no_length(a: &[u8], b: &[u8]) -> usize { a.len() + b.len() + 1 }\n",
        "Integer overflow panics",
    );
}

#[test]
fn the_order_of_a_map_matters_where_it_is_gone_through() {
    check(
        "#[derive(Debug, Serialize)]\nstruct Has { by: HashMap<u8, u8> }\n\
         fn yes_for(a: &HashMap<u8, u8>) { for one in a { drop(one); } }\n\
         fn yes_keys(a: &HashMap<u8, u8>) -> Vec<u8> { a.keys().copied().collect() }\n\
         fn yes_text(a: &Has) -> String { serde_json::to_string(a).unwrap() }\n\
         fn yes_shown(a: &Has) -> String { format!(\"{a:?}\") }\n\
         fn yes_any<T: IntoIterator>(a: T) { for one in a { drop(one); } }\n\
         fn yes_chain<T: IntoIterator>(a: T) -> usize { a.into_iter().count() }\n\
         fn no_own(a: HashMap<u8, u8>) { yes_any(a) }\n\
         fn no_lock(a: &std::sync::Mutex<HashMap<u8, u8>>) -> usize { a.lock().unwrap().len() }\n\
         #[derive(PartialEq, Eq)]\nstruct Key { under: HashMap<Box<Key>, u8> }\n\
         impl std::hash::Hash for Key { fn hash<H: std::hash::Hasher>(&self, _: &mut H) {} }\n\
         fn no_nested(a: &Key) -> usize { a.under.len() }\n\
         fn no_get(a: &HashMap<u8, u8>) -> Option<&u8> { a.get(&1) }\n\
         fn no_put(a: &mut HashMap<u8, u8>) { a.insert(1, 2); }\n\
         fn no_made() -> HashMap<u8, u8> { HashMap::new() }\n\
         fn no_sorted(a: &BTreeMap<u8, u8>) -> Vec<u8> { a.keys().copied().collect() }\n",
        "iterate in the order",
    );
}

/// What the check does not know stays: here a function has an error.
#[test]
fn what_is_not_known_stays() {
    let code = "fn bad(a: &serde_json::Value) -> bool {\n    let b = missing(a);\n    b == *a\n}\n\
                fn main() {}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("serde_json = \"1\"\n")),
        ("rs/src/main.rs", code),
    ]);
    let (data, _) = import(&dir);
    assert_ne!(data["errors"], 0, "{data:#}");
    let found = data["findings"].as_array().expect("findings");
    assert!(
        found.iter().any(|one| {
            let text = one["text"].as_str().unwrap_or_default();
            text.contains("`1` and `1.0`") && one["shiba"]["line"] == 3
        }),
        "{data:#}"
    );
}

#[test]
fn the_notes_of_a_file_are_printed() {
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("serde_json = \"1\"\n")),
        (
            "rs/src/main.rs",
            "mod a;\nmod plain;\nfn main() {\n    println!(\"{}\", a::same(&serde_json::json!(1), 2) && plain::one());\n}\n",
        ),
        (
            "rs/src/a.rs",
            "use serde_json::Value;\n\npub fn same(a: &Value, b: i64) -> bool {\n    *a == b + 1\n}\n",
        ),
        ("rs/src/plain.rs", "pub fn one() -> bool {\n    true\n}\n"),
    ]);
    let (_, files) = import(&dir);
    assert!(files["PORT.md"].contains("shibac import --notes"));
    let out = dir.path().join("out");
    let notes = |of: &str| shibac(&out, &["import", "--notes", of]);
    let (code, _, text) = notes("src/a.shiba");
    assert_eq!(code, 0, "{text}");
    assert!(text.starts_with("src/a.shiba:\n  4: "), "{text}");
    assert!(text.contains("  4: `1` and `1.0` are equal"), "{text}");
    assert_eq!(text.lines().count(), 3, "{text}");
    // A folder has those of its files.
    let (_, _, whole) = notes("src");
    assert!(whole.contains(&text), "{whole}");
    let (code, _, none) = notes("src/plain.shiba");
    assert_eq!((code, none.contains("noted nothing")), (0, true), "{none}");
    // What is said is of the text that the import wrote.
    let file = out.join("src/a.shiba");
    let own = fs::read_to_string(&file).expect("a.shiba");
    fs::write(&file, format!("// New.\n{own}")).expect("a.shiba");
    let (_, _, text) = notes("src/a.shiba");
    assert!(text.contains("has changed since the import"), "{text}");
    assert!(text.contains("  4: "), "{text}");
    fs::remove_file(&file).expect("a.shiba");
    let (_, _, text) = notes("src/a.shiba");
    assert!(text.contains("is not there any more"), "{text}");
    assert_eq!(notes("src/none.shiba").0, 2);
    let (code, _, all) = shibac(dir.path(), &["import", "--notes", "rs"]);
    assert_eq!(code, 2, "{all}");
    let (_, data, _) = shibac(&out, &["import", "--notes", "src", "--json"]);
    assert_eq!(data["data"]["notes"][0]["line"], 4, "{data:#}");
}
