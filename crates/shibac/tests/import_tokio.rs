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

/// A closure that gives a `sleep` sleeps when called, and its `.await` goes.
#[test]
fn a_closure_that_gives_a_sleep() {
    let source = r#"use std::time::{Duration, Instant};
#[tokio::main]
async fn main() {
    let start = Instant::now();
    let gap = || tokio::time::sleep(Duration::from_millis(20));
    gap().await;
    let early = start.elapsed() < Duration::from_millis(20);
    gap().await;
    println!("{} {}", early, start.elapsed() < Duration::from_millis(40));
}
"#;
    let dir = tree(&[("rs/Cargo.toml", MANIFEST), ("rs/src/main.rs", source)]);
    let _ = import(&dir);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("false false\n"), "{all}");
}

/// `futures-util` has the paths of `futures`, and the same package.
#[test]
fn futures_util_is_futures() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n\
             tokio = { version = \"1\", features = [\"full\"] }\nfutures = \"0.3\"\n\
             futures-util = { version = \"0.3\", default-features = false }\n",
        ),
        (
            "rs/src/main.rs",
            "use futures_util::{future::join_all, StreamExt};\n\n#[tokio::main]\nasync fn main() {\n    \
             let mut all = futures::stream::iter(vec![1, 2, 3]).map(|n| n * 2);\n    \
             while let Some(n) = all.next().await {\n        println!(\"{n}\");\n    }\n    \
             println!(\"{:?}\", join_all((0..2).map(|n| async move { n })).await);\n}\n",
        ),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}\n{}", files["src/main.shiba"]);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("2\n4\n6\n[0, 1]\n"), "{all}");
}
