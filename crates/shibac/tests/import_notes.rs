//! `PORT.md` names the places where a difference can matter, and `--notes` prints those of a file.

use std::collections::BTreeSet;
use std::fs;

use serde_json::Value;

use crate::import::{import, shibac, tree};

fn manifest(rest: &str) -> String {
    format!(
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{rest}"
    )
}

/// The functions of `main` that the note `text` names, of a program with `code` that has no error.
fn told(more: &str, code: &str, text: &str) -> BTreeSet<String> {
    let deps = "serde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\n";
    let head = "#![allow(dead_code)]\nuse std::collections::{BTreeMap, HashMap, HashSet};\n\
                use serde::{Deserialize, Serialize};\nuse serde_json::{json, Map, Value};\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest(&format!("{deps}{more}"))),
        ("rs/src/main.rs", &format!("{head}{code}\nfn main() {{}}\n")),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    told_in(&data, &files["src/main.shiba"], text)
}

fn told_in(data: &Value, new: &str, text: &str) -> BTreeSet<String> {
    let lines: Vec<&str> = new.lines().collect();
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

fn wanted_of(code: &str) -> BTreeSet<String> {
    (code.split("fn ").skip(1))
        .filter_map(|rest| rest.split(['(', '<']).next())
        .filter(|name| name.starts_with("yes"))
        .map(str::to_string)
        .collect()
}

/// Each function that starts with `yes` is told of, and no other one.
fn check(code: &str, text: &str) {
    check_with("", code, text);
}

fn check_with(more: &str, code: &str, text: &str) {
    let wanted = wanted_of(code);
    assert!(!wanted.is_empty());
    assert_eq!(told(more, code, text), wanted, "{text}");
}

#[test]
fn a_variant_matters_where_a_value_is_read_as_one() {
    check(
        "use serde_json::from_value as fv;\n\
         #[derive(Deserialize)]\nenum Kind { One { a: u8 }, Two(u8) }\n\
         #[derive(Deserialize)]\nenum Plain { One(u8), Two }\n\
         #[derive(Deserialize)]\nstruct Has { kinds: Vec<Option<Kind>> }\n\
         #[derive(Deserialize)]\nstruct Flat { a: u8, plain: Plain }\n\
         fn yes_enum(a: Value) -> Kind { serde_json::from_value(a).unwrap() }\n\
         fn yes_inside(a: Value) -> Option<Has> { serde_json::from_value::<Has>(a).ok() }\n\
         fn yes_any<T: serde::de::DeserializeOwned>(a: Value) -> T { serde_json::from_value(a).unwrap() }\n\
         fn yes_named(a: Value) -> Kind { fv(a).unwrap() }\n\
         fn no_struct(a: Value) -> Flat { serde_json::from_value(a).unwrap() }\n\
         fn no_plain(a: Value) -> Vec<Plain> { serde_json::from_value(a).unwrap() }\n\
         fn no_text(a: &str) -> Kind { serde_json::from_str(a).unwrap() }\n",
        "struct variant of an enum",
    );
}

#[test]
fn a_float_matters_where_it_becomes_json() {
    check(
        "use serde_json::to_value as tv;\n#[derive(Serialize)]\nstruct Size { of: f64 }\n#[derive(Serialize)]\nstruct Count { of: u8 }\n\
         fn yes_put(a: f64) -> Value { json!({\"a\": a}) }\n\
         fn yes_struct(a: &Size) -> Value { serde_json::to_value(a).unwrap() }\n\
         fn yes_from(a: f64) -> Value { Value::from(a / 2.0) }\n\
         fn yes_given(a: Vec<f64>) -> Vec<Value> { a.into_iter().map(Value::from).collect() }\n\
         fn yes_named(a: f64) -> Value { tv(a).unwrap() }\n\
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
        "use serde_json::to_value as tv;\n#[derive(Serialize)]\nstruct Own { b: u8, a: u8 }\n#[derive(Deserialize)]\nstruct Has { v: Value }\n\
         fn yes_keys() -> Value { json!({\"b\": 1, \"a\": 2}) }\n\
         fn yes_inner() -> Value { json!({\"a\": {\"y\": 1, \"x\": 2}}) }\n\
         fn yes_read(a: &str) -> Value { serde_json::from_str(a).unwrap() }\n\
         fn yes_field(a: &str) -> Has { serde_json::from_str(a).unwrap() }\n\
         fn yes_struct(a: &Own) -> Value { serde_json::to_value(a).unwrap() }\n\
         fn yes_insert(a: &mut Map<String, Value>) { a.insert(\"k\".to_string(), Value::Null); }\n\
         fn yes_index(a: &mut Value) { a[\"k\"] = Value::Null; }\n\
         fn yes_pairs(a: Vec<(String, Value)>) -> Map<String, Value> { a.into_iter().collect() }\n\
         fn yes_result(a: Vec<Result<(String, Value), u8>>) -> Result<Map<String, Value>, u8> { a.into_iter().collect() }\n\
         fn yes_from_iter(a: Vec<(String, Value)>) -> Map<String, Value> { Map::from_iter(a) }\n\
         fn yes_array(a: Value) -> Map<String, Value> { [(\"b\".to_string(), a)].into_iter().collect() }\n\
         fn yes_zip(a: Vec<String>, b: Vec<Value>) -> Map<String, Value> { a.into_iter().zip(b).collect() }\n\
         fn yes_extend(a: &mut Map<String, Value>, b: Vec<(String, Value)>) { a.extend(b); }\n\
         fn yes_ports(a: &BTreeMap<u16, String>) -> Value { json!({\"ports\": a}) }\n\
         fn yes_numbers(a: &BTreeMap<u32, u8>) -> Value { serde_json::to_value(a).unwrap() }\n\
         fn yes_maps(a: &[BTreeMap<i32, u8>]) -> Value { serde_json::to_value(a).unwrap() }\n\
         fn yes_named(a: &Own) -> Value { tv(a).unwrap() }\n\
         fn yes_entry(a: &[&str]) -> Map<String, Value> { let mut m = Map::new(); for w in a { m.entry(*w).or_insert(json!(0)); } m }\n\
         fn yes_entry_with(a: &mut Map<String, Value>, k: u8) { a.entry(k.to_string()).or_insert_with(|| json!([])); }\n\
         fn yes_entry_locked(a: &std::sync::Mutex<Map<String, Value>>) { a.lock().unwrap().entry(\"a\").or_insert(Value::Null); }\n\
         fn yes_entry_of(a: &mut Value) { a.as_object_mut().unwrap().entry(\"aa\").or_insert(Value::Null); }\n\
         fn yes_append(a: &mut Map<String, Value>, b: &mut Map<String, Value>) { for (k, v) in std::mem::take(b) { a.insert(k, v); } }\n\
         fn yes_each(a: Vec<Vec<(String, Value)>>) -> Vec<Map<String, Value>> { a.into_iter().map(FromIterator::from_iter).collect() }\n\
         fn yes_extend_by(a: &mut Map<String, Value>, b: Vec<(String, Value)>) { Extend::extend(a, b); }\n\
         fn no_vecs(a: Vec<Vec<Value>>) -> Vec<Vec<Value>> { a.into_iter().map(Vec::from_iter).collect() }\n\
         fn yes_whole(a: Vec<BTreeMap<u8, u8>>) -> Vec<Value> { a.into_iter().map(|a| json!(a)).collect() }\n\
         fn no_names(a: &BTreeMap<String, u8>) -> Value { json!({\"names\": a}) }\n\
         fn no_list(a: Vec<Value>) -> Vec<Value> { a.into_iter().filter(|a| a.is_null()).collect() }\n\
         fn no_texts(a: &[String]) -> Value { serde_json::to_value(a).unwrap() }\n\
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
         fn yes_result(a: &[Result<u32, u8>]) -> Result<u32, u8> { a.iter().copied().sum() }\n\
         fn yes_option(a: &[Option<u8>]) -> Option<u8> { a.iter().copied().sum::<Option<u8>>() }\n\
         fn yes_product(a: &[Option<u32>]) -> Option<u32> { a.iter().copied().product() }\n\
         fn yes_range(n: usize) -> usize { (0..n).len() + 1 }\n\
         fn yes_void(a: &[()], b: &[()]) -> usize { a.len() + b.len() }\n\
         fn yes_fold(a: &[u8]) -> u8 { a.iter().copied().fold(0, std::ops::Add::add) }\n\
         fn no_wrapping(a: std::num::Wrapping<u8>) -> std::num::Wrapping<u8> { a + a }\n\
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
         static SOME: std::sync::LazyLock<HashMap<u8, u8>> = std::sync::LazyLock::new(HashMap::new);\n\
         struct New(HashMap<u8, u8>);\n\
         impl std::ops::Deref for New { type Target = HashMap<u8, u8>; fn deref(&self) -> &HashMap<u8, u8> { &self.0 } }\n\
         fn yes_cell(a: &std::cell::RefCell<HashMap<u8, u8>>) -> Vec<u8> { a.borrow().keys().copied().collect() }\n\
         fn yes_guard(a: &std::sync::RwLock<HashMap<u8, u8>>) -> Vec<u8> { a.read().unwrap().values().copied().collect() }\n\
         fn yes_lazy() -> Vec<u8> { SOME.keys().copied().collect() }\n\
         fn yes_deref(a: &New) -> usize { a.iter().count() }\n\
         fn yes_flat(a: &[u8]) -> Vec<(u8, u8)> { a.iter().flat_map(|a| HashMap::from([(*a, 1)])).collect() }\n\
         fn yes_chain_on(a: Vec<(u8, u8)>, b: HashMap<u8, u8>) -> usize { a.into_iter().chain(b).count() }\n\
         fn yes_written(a: &HashMap<u8, u8>) -> String { let mut to = String::new(); use std::fmt::Write; write!(to, \"{a:?}\").unwrap(); to }\n\
         fn yes_both(a: &HashSet<u8>, b: &HashSet<u8>) -> HashSet<u8> { a & b }\n\
         fn no_among(a: &[HashMap<u8, u8>]) -> usize { let mut n = 0; for one in a { n = one.len(); } n }\n\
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
    let code = "use serde_json::json;\nfn bad(a: &serde_json::Value) -> bool {\n    let b = missing(a);\n    b == json!({\"b\": a, \"a\": b})\n}\n\
                fn main() {}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("serde_json = \"1\"\n")),
        ("rs/src/main.rs", code),
    ]);
    let (data, files) = import(&dir);
    assert_ne!(data["errors"], 0, "{data:#}");
    let bad = files["src/main.shiba"]
        .lines()
        .position(|line| line.contains("b == "));
    let bad = bad.expect("it is there") + 1;
    let found = data["findings"].as_array().expect("findings");
    assert!(
        found.iter().any(|one| {
            let text = one["text"].as_str().unwrap_or_default();
            text.contains("insertion order; serde_json") && one["shiba"]["line"] == bad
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
            "use serde_json::Value;\n\npub fn same(a: &Value, b: i64) -> bool {\n    *a == serde_json::json!({\"b\": b + 1, \"a\": 2})\n}\n",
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
    assert!(
        text.contains("  4: JSON objects keep insertion order"),
        "{text}"
    );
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

/// What only the importer finds is noted too, and each path is written with `/`.
#[test]
fn a_note_of_the_importer_is_kept() {
    let deep = "pub fn cut(a: &mut Vec<u8>) {\n    let _ = a.splice(..1, [2]);\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("")),
        (
            "rs/src/main.rs",
            "mod inner;\nfn main() {\n    inner::deep::cut(&mut vec![1]);\n}\n",
        ),
        ("rs/src/inner/mod.rs", "pub mod deep;\n"),
        ("rs/src/inner/deep.rs", deep),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let record = &files["PORT-notes.json"];
    assert!(record.contains("\"src/inner/deep.shiba\""), "{record}");
    let out = dir.path().join("out");
    let (code, _, text) = shibac(&out, &["import", "--notes", "src/inner"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.starts_with("src/inner/deep.shiba:\n  2: "), "{text}");
    assert!(text.contains("`Vec::splice`"), "{text}");
}

/// A method of a trait counts only where the trait is in scope.
#[test]
fn a_trait_that_is_not_in_scope_changes_no_note() {
    check(
        "mod far {\n    use std::collections::HashMap;\n    \
         pub trait Quiet { fn keys(self) -> u8; fn quiet(self) -> u8; }\n    \
         impl Quiet for &HashMap<u8, u8> { fn keys(self) -> u8 { 0 } fn quiet(self) -> u8 { 1 } }\n    \
         impl Quiet for &&HashMap<u8, u8> { fn keys(self) -> u8 { 0 } fn quiet(self) -> u8 { 1 } }\n}\n\
         fn yes_std(a: &HashMap<u8, u8>) -> usize { a.keys().count() }\n\
         fn no_own(a: &HashMap<u8, u8>) -> u8 { use far::Quiet; a.quiet() }\n",
        "iterate in the order",
    );
}

/// What a package calls, and what the check does not read.
#[test]
fn a_handler_is_told_of() {
    let code = "use axum::{routing::post, Json, Router};\nuse serde_json::{json, Value};\n\
                type Body<T> = Json<T>;\n\
                async fn named(b: Body<Value>) -> String {\n    b.0.to_string()\n}\n\
                #[cfg(target_os = \"none\")]\n\
                async fn away(Json(b): Json<Value>) -> String {\n    b.to_string()\n}\n\
                #[cfg(target_os = \"none\")]\n\
                static AWAY: std::sync::LazyLock<Value> =\n    \
                std::sync::LazyLock::new(|| json!({\"b\": 1, \"a\": 2}));\n\
                fn made() -> Router {\n    \
                Router::new()\n        \
                .route(\"/a\", post(|Json(b): Json<Value>| async move { b.to_string() }))\n        \
                .route(\"/b\", post(named))\n}\n\
                fn hook() -> Box<dyn Fn(Value) -> String> {\n    Box::new(|kept: Value| kept.to_string())\n}\n\
                async fn locked(a: &tokio::sync::RwLock<std::collections::HashMap<u8, u8>>) -> Vec<u8> {\n    \
                a.read().await.keys().copied().collect()\n}\n\
                fn main() {}\n";
    let deps =
        "axum = \"0.7\"\nserde_json = \"1\"\ntokio = { version = \"1\", features = [\"full\"] }\n";
    let dir = tree(&[("rs/Cargo.toml", &manifest(deps)), ("rs/src/main.rs", code)]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let lines: Vec<&str> = files["src/main.shiba"].lines().collect();
    let line = |text: &str| {
        let at = lines.iter().position(|line| line.contains(text));
        at.unwrap_or_else(|| panic!("{text}: {lines:#?}")) as u64 + 1
    };
    let rust = |text: &str| {
        let at = code.lines().position(|line| line.contains(text));
        at.expect("it is there") as u64 + 1
    };
    let found = data["findings"].as_array().expect("findings");
    let is_told = |text: &str, at: u64, from: u64| {
        (found.iter()).any(|one| {
            one["text"].as_str().is_some_and(|one| one.contains(text))
                && (one["shiba"]["line"] == at || one["line"] == from)
        })
    };
    for (text, wanted, from) in [
        ("insertion order; serde_json", "fn named", "fn named"),
        ("insertion order; serde_json", "fn(item: Json", "?"),
        ("insertion order; serde_json", "fn away", "fn away"),
        (
            "insertion order; serde_json",
            "static AWAY",
            "LazyLock::new",
        ),
        ("insertion order; serde_json", "fn(kept: Value", "?"),
        ("texts of JSON errors", "fn named", "fn named"),
        ("texts of JSON errors", "fn(item: Json", "?"),
        ("iterate in the order", "a.read()", "?"),
    ] {
        let from = if from == "?" { 0 } else { rust(from) };
        assert!(is_told(text, line(wanted), from), "{wanted}: {data:#}");
    }
}

/// TOML has a NaN, and JSON has none.
#[test]
fn a_text_that_can_hold_a_nan_is_told_of() {
    let code = "fn yes_toml(a: &str) -> Value { toml::from_str(a).unwrap() }\n\
                fn yes_each(a: &[&str]) -> Vec<Value> { a.iter().copied().map(toml::from_str::<Value>).map(Result::unwrap).collect() }\n\
                fn yes_table(a: toml::Value) -> Value { a.try_into().unwrap() }\n\
                fn no_private(a: &str) -> reqwest::RequestBuilder { reqwest::Client::new().post(a) }\n\
                fn no_json(a: &str) -> Value { serde_json::from_str(a).unwrap() }\n\
                fn no_plain(a: &str) -> std::collections::BTreeMap<String, u8> { toml::from_str(a).unwrap() }\n";
    let deps = "toml = \"0.8\"\nreqwest = \"0.12\"\n";
    check_with(deps, code, "NaN or infinity");
}

/// What a package that is not bundled hides may come out in any way.
#[test]
fn a_package_that_is_not_bundled_is_not_trusted() {
    let far = "use std::json::Value\nuse std::ops::Deref\n\n\
               #[derive(Clone, Serialize)]\npub struct Doc {\n    v: Value\n}\n\n\
               impl Deref for Doc {\n    type Target = Value\n\n    fn deref(&self) -> &Value {\n        &self.v\n    }\n}\n\n\
               impl Doc {\n    pub fn new() -> Doc {\n        load(\"NaN\")\n    }\n    \
               pub fn into_inner(self) -> Value {\n        self.v\n    }\n    \
               pub fn read(&self) -> Value {\n        self.v.clone()\n    }\n    \
               pub fn try_get(&self, _at: &str) -> Value {\n        self.v.clone()\n    }\n    \
               pub fn json(&self) -> Value {\n        self.v.clone()\n    }\n    \
               pub fn len(&self) -> i64 {\n        1\n    }\n}\n\n\
               impl From<Doc> for Value {\n    fn from(d: Doc) -> Value {\n        d.v\n    }\n}\n\n\
               pub fn load(_text: &str) -> Doc {\n    Doc { v: Value::from(std::f64::NAN) }\n}\n\n\
               pub struct Text {\n    t: String\n}\n\n\
               impl From<Text> for Value {\n    fn from(_t: Text) -> Value {\n        Value::from(std::f64::NAN)\n    }\n}\n";
    let code = "use far::{load, Doc, Text};\nuse serde_json::{json, Value};\n\
                fn yes_index(s: &str) -> Value { load(s)[\"a\"].clone() }\n\
                fn yes_deref(s: &str) -> Value { let d = load(s); (*d).clone() }\n\
                fn yes_get(s: &str) -> Option<Value> { load(s).get(\"a\").cloned() }\n\
                fn yes_new() -> Value { Doc::new().into_inner() }\n\
                fn yes_inner(d: Doc) -> Value { d.into_inner() }\n\
                fn yes_read(d: &Doc) -> Value { d.read() }\n\
                fn yes_try(d: &Doc) -> Value { d.try_get(\"a\") }\n\
                fn yes_json(d: &Doc) -> Value { d.json() }\n\
                fn yes_into(d: Doc) -> Value { d.into() }\n\
                fn yes_text(t: Text) -> Value { t.into() }\n\
                fn yes_to_value(s: &str) -> Value { serde_json::to_value(load(s)).unwrap() }\n\
                fn yes_made(s: &str) -> Value { json!({\"d\": load(s)}) }\n\
                fn yes_given(s: Vec<&str>) -> Vec<Doc> { s.into_iter().map(load).collect() }\n\
                fn no_length(d: &Doc) -> i64 { d.len() }\n\
                fn no_own(a: &Value) -> bool { a.is_null() }\n";
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            &manifest("serde_json = \"1\"\nfar = \"1\"\n"),
        ),
        ("rs/src/main.rs", &format!("{code}\nfn main() {{}}\n")),
        (
            "far/shiba.toml",
            "[package]\nname = \"far\"\nversion = \"0.1.0\"\nedition = \"2026\"\n",
        ),
        ("far/src/lib.shiba", far),
    ]);
    let args = ["import", "rs", "out", "--json", "--use", "far=far"];
    let (_, json, all) = shibac(dir.path(), &args);
    let data = &json["data"];
    assert_eq!(data["errors"], 0, "{all}");
    let new = fs::read_to_string(dir.path().join("out/src/main.shiba")).expect("main.shiba");
    assert_eq!(told_in(data, &new, "NaN or infinity"), wanted_of(code));
}

/// A record that something else wrote reaches neither the terminal nor what is beside the project.
#[test]
fn a_record_is_not_trusted() {
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("serde_json = \"1\"\n")),
        (
            "rs/src/main.rs",
            "fn main() {\n    println!(\"{}\", serde_json::json!({\"b\": 1, \"a\": 2}));\n}\n",
        ),
    ]);
    import(&dir);
    let out = dir.path().join("out");
    let record = out.join("PORT-notes.json");
    let show = |text: &str| {
        fs::write(&record, text).expect("PORT-notes.json");
        shibac(&out, &["import", "--notes", "."])
    };
    let one = |file: &str, notes: &str| {
        format!(
            r#"{{"format":1,"texts":["a note"],"files":{{"{file}":{{"hash":"","notes":[{notes}]}}}}}}"#
        )
    };
    let (code, _, text) = show(&one(
        "src/main.shiba",
        r#"[7,0,""],[0,0,"src/a.rs:3"],[0,0,"src/a.rs:4"]"#,
    ));
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("  7; Rust src/a.rs:3, 4: a note"), "{text}");
    let (_, _, text) = show(&one(
        "src/main.shiba",
        r#"[0,0,"a:1"],[0,0,"a:\u001b[31m"]"#,
    ));
    assert!(!text.contains('\u{1b}'), "{text:?}");
    for file in ["../rs/src/main.rs", "/etc/hosts", "src/../../x"] {
        let (code, _, text) = show(&one(file, r#"[1,0,""]"#));
        assert_eq!((code, text.contains("outside")), (2, true), "{text}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/hosts", out.join("far")).expect("link");
        let made = std::process::Command::new("mkfifo")
            .arg(out.join("pipe"))
            .status();
        assert!(made.expect("mkfifo").success());
        for file in ["far", "pipe"] {
            let (_, _, text) = show(&one(file, r#"[1,0,""]"#));
            assert!(text.contains("no plain file"), "{text}");
        }
    }
    fs::remove_file(&record).expect("PORT-notes.json");
    let (code, _, text) = shibac(&out, &["import", "--notes", "."]);
    assert_eq!((code, text.contains("there is none")), (2, true), "{text}");
}
