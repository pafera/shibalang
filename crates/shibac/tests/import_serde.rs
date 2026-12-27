//! R36: hand-written `serde` code prints after import what it printed in
//! Rust. The `.txt` files are the output of the Rust programs with `serde` 1
//! and `serde_json` 1.

use std::collections::BTreeMap;

use crate::import::{findings, import, shibac, tree};

const MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                        [dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\n\
                        serde_json = { version = \"1\", features = [\"preserve_order\"] }\n";

/// Import a program of `files` and compare what it prints with `wanted`.
fn prints(files: &[(&str, &str)], wanted: &str) {
    let mut all = vec![("rs/Cargo.toml", MANIFEST)];
    all.extend(files);
    let dir = tree(&all);
    let (_, files) = import(&dir);
    assert!(files["shiba.toml"].contains("rs_serde"));
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    let got: Vec<&str> = all.lines().collect();
    for (at, wanted) in wanted.lines().enumerate() {
        assert_eq!(got.get(at), Some(&wanted), "line {}", at + 1);
    }
}

#[test]
fn hand_written_serde_forms() {
    prints(
        &[
            (
                "rs/src/main.rs",
                include_str!("import_fixtures/serde/main.rs"),
            ),
            (
                "rs/src/wires.rs",
                include_str!("import_fixtures/serde/wires.rs"),
            ),
        ],
        include_str!("import_fixtures/serde/main.txt"),
    );
}

#[test]
fn unusual_hand_written_serde() {
    prints(
        &[(
            "rs/src/main.rs",
            include_str!("import_fixtures/serde/edges.rs"),
        )],
        include_str!("import_fixtures/serde/edges.txt"),
    );
}

/// `std::json` is enough for derives, bounds and the plain functions.
#[test]
fn derives_alone_need_no_package() {
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        (
            "rs/src/main.rs",
            "use serde::{de::DeserializeOwned, Deserialize, Serialize};\n\
             #[derive(Serialize, Deserialize)]\nstruct A {\n    #[serde(default)]\n    n: i32,\n}\n\
             fn read<T: DeserializeOwned>(text: &str) -> Option<T> {\n    \
             serde_json::from_str(text).ok()\n}\n\
             fn main() {\n    let a: A = read(\"{}\").unwrap();\n    \
             println!(\"{}\", serde_json::to_string(&a).unwrap());\n}\n",
        ),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    assert!(!files["shiba.toml"].contains("rs_serde"));
}

/// `main.txt` is what the Rust program printed.
#[test]
fn skipped_fields_keep_their_defaults() {
    prints_the_same(
        include_str!("import_fixtures/skips/main.rs"),
        include_str!("import_fixtures/skips/main.txt"),
    );
}

/// `skip_deserializing` beside every default there is, in structs and in variants.
#[test]
fn a_field_that_is_not_read_has_the_default_that_serde_takes() {
    let files = prints_the_same(
        include_str!("import_fixtures/unread/main.rs"),
        include_str!("import_fixtures/unread/main.txt"),
    );
    let text = &files["src/main.shiba"];
    assert!(!text.contains("skip_deserializing"), "{text}");
}

fn prints_the_same(source: &str, wanted: &str) -> BTreeMap<String, String> {
    let dir = tree(&[("rs/Cargo.toml", SKIPS), ("rs/src/main.rs", source)]);
    let (_, files) = import(&dir);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with(wanted), "{all}");
    files
}

const SKIPS: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
    [dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\n";

/// `skip_deserializing` stays and is reported where `write_only` has no place.
#[test]
fn a_skipped_field_that_has_no_counterpart_is_reported() {
    let item = |on: &str, field: &str| {
        format!(
            "use serde::Deserialize;\n#[derive(Deserialize, Default)]\n{on}struct S {{\n    a: bool,\n    \
             #[serde({field})]\n    on: bool,\n}}\nfn yes() -> bool {{ true }}\nfn main() {{}}\n"
        )
    };
    let start = "use serde::Deserialize;\n#[derive(Deserialize)]\n";
    for (source, left) in [
        (item("#[cfg_attr(unix, serde(default))]\n", "skip_deserializing"), true),
        (item("", "skip_deserializing, serialize_with = \"shown\""), true),
        (item("", "skip_deserializing, flatten"), true),
        (format!("{start}struct S(bool, #[serde(skip_deserializing)] bool);\nfn main() {{}}\n"), true),
        (
            format!("{start}enum E {{\n    #[serde(skip_deserializing)]\n    A,\n    B,\n}}\nfn main() {{}}\n"),
            true,
        ),
        (
            format!("{start}#[serde(deny_unknown_fields)]\nenum E {{\n    V {{\n        #[serde(skip_deserializing)]\n        on: bool,\n    }},\n}}\nfn main() {{}}\n"),
            true,
        ),
        (
            format!("{start}struct S {{\n    #[serde(skip_deserializing)]\n    on: bool,\n    #[serde(flatten)]\n    rest: std::collections::HashMap<String, bool>,\n}}\nfn main() {{}}\n"),
            true,
        ),
        (
            format!("{start}struct S {{\n    /// Not flatten, not with = this.\n    #[serde(skip_deserializing)]\n    on: bool,\n}}\nfn main() {{}}\n"),
            false,
        ),
        (item("", "skip_deserializing, default = \"yes\""), false),
        (item("#[serde(default)]\n", "skip_deserializing"), false),
        (item("", "skip_deserializing"), false),
    ] {
        let dir = tree(&[("rs/Cargo.toml", SKIPS), ("rs/src/main.rs", &source)]);
        let (data, files) = import(&dir);
        let text = &files["src/main.shiba"];
        assert_eq!(text.contains("write_only"), !left, "{text}");
        let told = (findings(&data).iter()).any(|found| found.contains("skip_deserializing"));
        assert_eq!(told, left, "{text}");
    }
}

/// The default of a field that is not read is made in another order, and a member that two parts
/// of an object have is written once.
#[test]
fn skipped_and_flattened_fields_are_told() {
    let source = "use serde::{Deserialize, Serialize};
#[derive(Serialize, Deserialize)]
struct S {
    #[serde(
        default = \"seven\",
        skip
    )]
    a: u32,
    #[serde(skip_deserializing)]
    b: u32,
    #[serde(skip_serializing_if = \"Option::is_none\")]
    c: Option<u32>,
}
#[derive(Serialize, Deserialize)]
struct Outer {
    #[serde(flatten)]
    s: S,
    #[serde(flatten)]
    rest: std::collections::HashMap<String, u32>,
}
#[derive(Serialize)]
struct Shown {
    #[serde(skip)]
    a: u32,
}
fn seven() -> u32 { 7 }
fn some() -> usize { vec![Some(1), None].into_iter().flatten().count() }
fn show(outer: &Outer) -> String { serde_json::to_string(outer).unwrap() }
fn main() {}
";
    let dir = tree(&[("rs/Cargo.toml", SKIPS), ("rs/src/main.rs", source)]);
    let (data, files) = import(&dir);
    let found = findings(&data);
    let told = found
        .iter()
        .filter(|one| one.contains("a field that is not read"));
    let told: Vec<_> = told.collect();
    assert_eq!(told.len(), 2, "{found:?}");
    assert!(told[0].starts_with("src/main.rs:4 "), "{told:?}");
    assert!(told[1].starts_with("src/main.rs:9 "), "{told:?}");
    let flat = found
        .iter()
        .filter(|one| one.contains("has each member once"));
    assert_eq!(flat.count(), 2, "{found:?}");
    let port = &files["PORT.md"];
    let check = port
        .split("## ")
        .find(|part| part.starts_with("Check these first"));
    assert!(
        check.is_some_and(|check| check.contains("a field that is not read")),
        "{port}"
    );
}

/// Of an enum tagged from outside or inside, shiba takes members that serde refuses.
#[test]
fn an_enum_that_refuses_unknown_members_is_reported() {
    for (options, told) in [
        ("deny_unknown_fields", true),
        ("deny_unknown_fields, tag = \"t\"", true),
        ("deny_unknown_fields, tag = \"t\", content = \"c\"", false),
        ("deny_unknown_fields, untagged", false),
    ] {
        let source = format!("use serde::Deserialize;\n#[derive(Deserialize)]\n#[serde({options})]\nenum E {{\n    U,\n    V {{}},\n}}\nfn main() {{}}\n");
        let dir = tree(&[("rs/Cargo.toml", SKIPS), ("rs/src/main.rs", &source)]);
        let found = findings(&import(&dir).0);
        let found = found
            .iter()
            .any(|one| one.contains("`deny_unknown_fields` on an enum"));
        assert_eq!(found, told, "{options}");
    }
}

/// R49: `deserialize` of a type, of the trait and of a type as the trait, from a reader.
#[test]
fn values_are_read_from_a_json_reader() {
    let source = r#"use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;

#[derive(Debug, Deserialize)]
struct Point {
    x: i32,
}

fn whole(text: &str) -> Result<String, String> {
    let mut reader = serde_json::Deserializer::from_str(text);
    let value: Value = serde::Deserialize::deserialize(&mut reader)
        .map_err(|_| "bad".to_string())?;
    reader.end().map_err(|_| "more".to_string())?;
    Ok(value.to_string())
}

fn any<T: DeserializeOwned>(text: &str) -> Option<T> {
    let mut reader = serde_json::Deserializer::from_str(text);
    T::deserialize(&mut reader).ok()
}

fn main() {
    println!("{:?} {:?} {:?}", whole("[1]"), whole("[1"), whole("1 2"));
    let mut reader = serde_json::Deserializer::from_str("{\"x\":4} 5");
    let point = Point::deserialize(&mut reader).unwrap();
    let five = <i32 as Deserialize>::deserialize(&mut reader).unwrap();
    println!("{} {point:?} {five} {:?}", point.x, any::<Vec<u8>>("[7, 8]"));
}
"#;
    let dir = tree(&[("rs/Cargo.toml", SKIPS), ("rs/src/main.rs", source)]);
    let _ = import(&dir);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    let wanted = "Ok(\"[1]\") Err(\"bad\") Err(\"more\")\n4 Point { x: 4 } 5 Some([7, 8])\n";
    assert!(all.starts_with(wanted), "{all}");
}
