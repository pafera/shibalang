//! R36: hand-written `serde` code prints after import what it printed in
//! Rust. The `.txt` files are the output of the Rust programs with `serde` 1
//! and `serde_json` 1.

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
    let dir = tree(&[
        ("rs/Cargo.toml", SKIPS),
        (
            "rs/src/main.rs",
            include_str!("import_fixtures/skips/main.rs"),
        ),
    ]);
    let _ = import(&dir);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    let wanted = include_str!("import_fixtures/skips/main.txt");
    assert!(all.starts_with(wanted), "{all}");
}

const SKIPS: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
    [dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\n";

/// `skip_deserializing` stays and is reported where `write_only` would give another value.
#[test]
fn a_skipped_field_with_a_default_of_its_own_is_left() {
    let item = |on: &str, field: &str| {
        format!(
            "{on}struct S {{\n    a: bool,\n    #[serde({field})]\n    on: bool,\n}}\nfn yes() -> bool {{ true }}\nfn main() {{}}\n"
        )
    };
    let start = "use serde::Deserialize;\n#[derive(Deserialize)]\n";
    for (source, left) in [
        (item(&format!("{start}#[serde(default)]\n"), "skip_deserializing"), true),
        (item(&format!("{start}#[serde(default = \"made\")]\n"), "skip_deserializing"), true),
        (item(&format!("{start}#[cfg_attr(unix, serde(default))]\n"), "skip_deserializing"), true),
        (item(&format!("{start}#[serde(deny_unknown_fields)]\n"), "skip_deserializing"), true),
        (item(start, "skip_deserializing, default = \"yes\""), true),
        (
            format!("{start}enum E {{\n    V {{\n        #[serde(skip_deserializing)]\n        on: bool,\n    }},\n}}\nfn main() {{}}\n"),
            true,
        ),
        (
            format!("{start}struct S {{\n    #[serde(skip_deserializing)]\n    on: bool,\n    #[serde(flatten)]\n    rest: std::collections::HashMap<String, bool>,\n}}\nfn main() {{}}\n"),
            true,
        ),
        (item(start, "skip_deserializing"), false),
    ] {
        let dir = tree(&[("rs/Cargo.toml", SKIPS), ("rs/src/main.rs", &source)]);
        let (data, files) = import(&dir);
        let text = &files["src/main.shiba"];
        assert_eq!(text.contains("write_only"), !left, "{text}");
        let told = (findings(&data).iter()).any(|found| found.contains("skip_deserializing"));
        assert_eq!(told, left, "{text}");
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
