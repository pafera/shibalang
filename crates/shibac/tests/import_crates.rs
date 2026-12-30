//! A program with an outside crate prints after import what it printed in Rust: each `.txt`
//! is the output of the Rust program beside it.

use crate::import::{import, shibac, tree};

#[track_caller]
fn same(crates: &str, source: &str, wanted: &str) {
    let manifest = format!(
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{crates}"
    );
    let dir = tree(&[("rs/Cargo.toml", &manifest), ("rs/src/main.rs", source)]);
    let _ = import(&dir);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with(wanted), "{all}\n{wanted}");
}

/// `rand` 0.10.4 made the numbers.
#[test]
fn a_seeded_generator_gives_the_same_numbers() {
    same(
        "rand = \"0.10\"\n",
        include_str!("import_fixtures/crates/random.rs"),
        include_str!("import_fixtures/crates/random.txt"),
    );
}

#[test]
fn a_cipher_gives_the_same_bytes() {
    same(
        "chacha20poly1305 = \"0.10\"\n",
        include_str!("import_fixtures/crates/cipher.rs"),
        include_str!("import_fixtures/crates/cipher.txt"),
    );
}

#[test]
fn layers_on_a_registry_write_the_same_lines() {
    same(
        "tracing = \"0.1\"\n\
         tracing-subscriber = { version = \"0.3\", features = [\"env-filter\"] }\n",
        include_str!("import_fixtures/crates/layers.rs"),
        include_str!("import_fixtures/crates/layers.txt"),
    );
}

/// `rustls` 0.23 made the lines.
#[test]
fn a_crypto_provider_is_installed_once() {
    same(
        "rustls = { version = \"0.23\", default-features = false, features = [\"ring\", \"std\"] }\n",
        include_str!("import_fixtures/crates/provider.rs"),
        include_str!("import_fixtures/crates/provider.txt"),
    );
}

/// Whoever asked for FIPS must read that nothing here gives it.
#[test]
fn a_crypto_provider_is_said_to_do_nothing() {
    let manifest =
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n\
                    rustls = { version = \"0.23\", features = [\"fips\"] }\n";
    let source = "fn main() {\n    rustls::crypto::aws_lc_rs::default_provider().install_default().unwrap();\n}\n";
    let dir = tree(&[("rs/Cargo.toml", manifest), ("rs/src/main.rs", source)]);
    let _ = import(&dir);
    let port = std::fs::read_to_string(dir.path().join("out/PORT.md")).unwrap();
    assert!(
        port.contains("provider that is installed has no effect"),
        "{port}"
    );
}

/// `sha2` 0.10 made the lines.
#[test]
fn every_hash_of_sha2_is_the_same() {
    same(
        "sha2 = \"0.10\"\n",
        include_str!("import_fixtures/crates/hashes.rs"),
        include_str!("import_fixtures/crates/hashes.txt"),
    );
}

/// `rust_decimal` 1.43 with `rust_decimal_macros` 1.40 made the lines.
#[test]
fn a_decimal_literal_is_the_same_number() {
    same(
        "rust_decimal = { version = \"1.43\", features = [\"macros\"] }\nrust_decimal_macros = \"1.40\"\n",
        include_str!("import_fixtures/crates/decimals.rs"),
        include_str!("import_fixtures/crates/decimals.txt"),
    );
}

/// Where `dec!` comes from, and one of the project's own, which is not that of the crate.
#[test]
fn a_decimal_literal_by_every_way_in() {
    let crates = "rust_decimal = { version = \"1.43\", features = [\"macros\"] }\n\
                  rust_decimal_macros = \"1.40\"\n";
    for way in [
        "use rust_decimal::prelude::*;",
        "use rust_decimal::*;",
        "use rust_decimal::*;\nuse rust_decimal_macros::dec;",
        "use rust_decimal_macros::*;",
        "pub use rust_decimal::dec;",
    ] {
        let source = format!("{way}\nfn main() {{\n    println!(\"{{}}\", dec!(1.50));\n}}\n");
        same(crates, &source, "1.50\n");
    }
    let source =
        "mod money {\n    macro_rules! dec {\n        ($x:expr) => { $x * 2 };\n    }\n    \
                  pub fn twice() -> i32 { dec!(21) }\n}\nfn main() {\n    \
                  println!(\"{} {}\", money::twice(), rust_decimal::dec!(2.5));\n}\n";
    same(crates, source, "42 2.5\n");
}

/// `use crate::money::dec` may be any macro: its calls stay, and are errors.
#[test]
fn a_decimal_literal_by_the_projects_own_path_stays() {
    let manifest =
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n\
                    rust_decimal_macros = \"1.40\"\nrust_decimal = \"1.43\"\n";
    let source = "mod money {\n    pub use rust_decimal_macros::dec;\n}\nmod user {\n    \
                  use crate::money::dec;\n    pub fn show() { println!(\"{}\", dec!(1.5)); }\n}\n\
                  fn main() { user::show(); }\n";
    let dir = tree(&[("rs/Cargo.toml", manifest), ("rs/src/main.rs", source)]);
    let _ = import(&dir);
    let (code, _, all) = shibac(&dir.path().join("out"), &["check"]);
    assert!(code != 0 && all.contains("E0013"), "{all}");
}

/// Without ONNX Runtime: what a program asks of the crate's table of models.
#[test]
fn a_program_with_embeddings_knows_the_same_models() {
    same(
        "anyhow = \"1\"\nfastembed = \"5\"\n",
        include_str!("import_fixtures/crates/embed.rs"),
        include_str!("import_fixtures/crates/embed.txt"),
    );
}
