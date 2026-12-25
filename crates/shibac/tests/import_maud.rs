//! R37: each `html!` prints after import what it printed in Rust. `main.txt` is the output
//! of the Rust program with `maud` 0.27, `axum` 0.8 and `tokio` 1.

use crate::import::{findings, has, import, shibac, tree};

const MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                        [dependencies]\nmaud = { version = \"0.27\", features = [\"axum\"] }\n";

macro_rules! fixture {
    ($($name:literal),*) => {
        [$((concat!("rs/src/", $name), include_str!(concat!("import_fixtures/maud/", $name)))),*]
    };
}

#[test]
fn templates_print_the_same() {
    let manifest =
        format!("{MANIFEST}axum = \"0.8\"\ntokio = {{ version = \"1\", features = [\"full\"] }}\n");
    let mut all = vec![("rs/Cargo.toml", manifest.as_str())];
    all.extend(fixture!(
        "main.rs",
        "asyncs.rs",
        "basic.rs",
        "control.rs",
        "macros.rs",
        "more.rs",
        "prelude.rs",
        "respond.rs",
        "splices.rs"
    ));
    let dir = tree(&all);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let left = files
        .iter()
        .find(|(name, text)| name.starts_with("src/") && text.contains("html!"));
    assert!(left.is_none(), "{left:?}");
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    let wanted = include_str!("import_fixtures/maud/main.txt");
    for (at, (got, wanted)) in all.split('\n').zip(wanted.split('\n')).enumerate() {
        if at + 1 < wanted.len() {
            assert_eq!(got, wanted, "line {}", at + 1);
        }
    }
    assert!(all.starts_with(wanted));
}

/// Also in files that `maud` is not named in, and with the lines of the Rust file.
#[test]
fn what_is_no_template_is_told() {
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        (
            "rs/src/main.rs",
            "mod html;\nuse maud::html;\nfn main() {\n    let a = html! {\n        p { \"a\" }\n    \
             };\n    let b = html! { p { 5 } };\n    let c = html! { p { (1) } };\n    \
             html::own(a, b, c);\n}\n",
        ),
        (
            "rs/src/html.rs",
            "use maud::{html, Markup};\npub fn own(a: Markup, b: Markup, c: Markup) {\n    \
             println!(\"{}\", html! { (a) (b) (c) }.into_string());\n}\n",
        ),
    ]);
    let (data, files) = import(&dir);
    let main = &files["src/main.shiba"];
    assert!(main.contains("let b = html!"), "{main}");
    assert!(main.contains("maud::splice(&1).put(&mut out)"), "{main}");
    assert!(files["src/html.shiba"].contains("use maud::{Markup}"));
    assert_ne!(data["errors"], 0);
    let found = findings(&data);
    has(
        &found,
        "src/main.rs:7 `html!` was not written out: this is not a string",
    );
}

#[test]
fn another_crates_macro_stays() {
    let source = "use yew::html;\nfn main() {\n    html! { p { \"a\" } };\n}\n";
    for manifest in [
        format!("{MANIFEST}yew = \"0.21\"\n"),
        MANIFEST.replace("maud", "yew"),
    ] {
        let dir = tree(&[("rs/Cargo.toml", &manifest), ("rs/src/main.rs", source)]);
        let (_, files) = import(&dir);
        let main = &files["src/main.shiba"];
        assert!(main.contains("html! { p { \"a\" } }"), "{main}");
        assert!(!files["shiba.toml"].contains("maud"));
    }
}
