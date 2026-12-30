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
