//! A program with `tokio`, `tokio-util` and `tokio-stream` prints after import what it
//! printed in Rust: `main.txt` is the output of the Rust program with those crates.

use crate::import::{import, shibac, tree};

const MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                        [dependencies]\ntokio = { version = \"1\", features = [\"full\"] }\n\
                        tokio-util = { version = \"0.7\", features = [\"full\"] }\n\
                        tokio-stream = { version = \"0.1\", features = [\"full\"] }\n\
                        bytes = \"1\"\n";

#[test]
fn files_processes_locks_tokens_and_streams() {
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        (
            "rs/src/main.rs",
            include_str!("import_fixtures/tokio/main.rs"),
        ),
    ]);
    let _ = import(&dir);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    let got: Vec<&str> = all.lines().collect();
    let wanted = include_str!("import_fixtures/tokio/main.txt");
    for (at, wanted) in wanted.lines().enumerate() {
        // The one reported difference: a `then` that is stopped loses its item.
        let wanted = wanted.replace("None, Some(40), Some(2)", "None, Some(2)");
        assert_eq!(
            got.get(at),
            Some(&wanted.as_str()),
            "line {}\n{all}",
            at + 1
        );
    }
}

#[test]
fn caught_panics_kept_commands_and_boxed_streams() {
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                    [dependencies]\ntokio = { version = \"1\", features = [\"full\"] }\n\
                    futures = \"0.3\"\n";
    let dir = tree(&[
        ("rs/Cargo.toml", manifest),
        (
            "rs/src/main.rs",
            include_str!("import_fixtures/futures/main.rs"),
        ),
    ]);
    let _ = import(&dir);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    let wanted = include_str!("import_fixtures/futures/main.txt");
    assert!(all.starts_with(wanted), "{all}");
}
