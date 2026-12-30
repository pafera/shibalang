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

/// Without ONNX Runtime: what a program asks of the crate's table of models.
#[test]
fn a_program_with_embeddings_knows_the_same_models() {
    same(
        "anyhow = \"1\"\nfastembed = \"5\"\n",
        include_str!("import_fixtures/crates/embed.rs"),
        include_str!("import_fixtures/crates/embed.txt"),
    );
}
