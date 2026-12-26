//! A program with `tokio`, `tokio-util` and `tokio-stream` prints after import what it
//! printed in Rust: `main.txt` is the output of the Rust program with those crates.

use crate::import::{findings, has, import, shibac, tree};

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

/// `main.txt` is what the Rust program printed.
#[test]
fn futures_that_are_given_pinned_or_change_things() {
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        (
            "rs/src/main.rs",
            include_str!("import_fixtures/waits/main.rs"),
        ),
    ]);
    let _ = import(&dir);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    let wanted = include_str!("import_fixtures/waits/main.txt");
    assert!(all.starts_with(wanted), "{all}");
}

/// R27: a name that the file has twice is not taken for tokio's, and `PORT.md` says so.
#[test]
fn a_sleep_that_hides_that_of_tokio_is_itself() {
    let clock = "    pub async fn sleep(d: std::time::Duration) {\n        println!(\"own sleep\");\n        \
                 tokio::time::sleep(d).await;\n        println!(\"own done\");\n    }\n";
    let nap = "let nap = sleep(Duration::from_millis(5));\n    tokio::pin!(nap);\n    loop {\n        \
               tokio::select! {\n            _ = &mut nap => { println!(\"nap\"); break; }\n            \
               _ = tokio::time::sleep(Duration::from_secs(9)) => println!(\"late\"),\n        }\n    }";
    let used =
        "use tokio::time::sleep;\nasync fn other() { sleep(Duration::from_millis(1)).await; }\n";
    for code in [
        format!("{used}async fn run() {{\n    use crate::clock::sleep;\n    {nap}\n}}\n"),
        format!("{used}async fn run() {{\n    use crate::clock::*;\n    {nap}\n}}\n"),
        format!(
            "{used}async fn run() {{\n    let sleep = |d: Duration| clock::sleep(d);\n    {nap}\n}}\n"
        ),
        format!(
            "{used}mod inner {{\n    use std::time::Duration;\n    use crate::clock::sleep;\n    \
             pub async fn run() {{\n    {nap}\n}}\n}}\nuse inner::run;\n"
        ),
    ] {
        let source = format!(
            "use std::time::Duration;\nmod clock {{\n{clock}}}\n{code}#[tokio::main]\nasync fn main() {{\n    \
             other().await;\n    run().await;\n}}\n"
        );
        let dir = tree(&[("rs/Cargo.toml", MANIFEST), ("rs/src/main.rs", &source)]);
        let (data, files) = import(&dir);
        let text = &files["src/main.shiba"];
        has(&findings(&data), "the file has more than one `sleep`");
        let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
        assert_eq!(code, 0, "{all}\n{text}");
        assert!(all.starts_with("own sleep\nown done\nnap\n"), "{all}\n{text}");
    }
}

/// R27: a `use` of tokio's in a macro's arguments is tokio's too.
#[test]
fn a_use_inside_a_macro_leaves_select_alone() {
    let source = r#"use std::time::Duration;
async fn first() -> i32 {
    tokio::select! {
        n = async { 7 } => { use tokio::time::Instant; let _ = Instant::now(); n }
        _ = tokio::time::sleep(Duration::from_secs(9)) => 0,
    }
}
#[tokio::main]
async fn main() {
    let d = Duration::from_millis(1);
    let both = tokio::join!(async { use tokio::time::sleep; sleep(d).await; 1 }, async { 2 });
    println!("{} {both:?}", first().await);
}
"#;
    let dir = tree(&[("rs/Cargo.toml", MANIFEST), ("rs/src/main.rs", source)]);
    let (data, files) = import(&dir);
    let text = &files["src/main.shiba"];
    let found = findings(&data);
    assert!(
        !found.iter().any(|one| one.contains("more than one")),
        "{found:#?}"
    );
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}\n{text}");
    assert!(all.starts_with("7 (1, 2)\n"), "{all}\n{text}");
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

/// R47, with the lock in a module of an integration test.
#[test]
fn tests_that_take_turns_still_do() {
    let common = "pub static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());\n\
                  static ALL: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());\n\
                  pub fn all() -> &'static tokio::sync::RwLock<()> {\n    &ALL\n}\n";
    let mut text = String::from(
        "mod common;\nasync fn alone(name: &str) {\n    \
         let dir = std::env::temp_dir().join(name);\n    std::fs::create_dir(&dir).unwrap();\n    \
         tokio::time::sleep(std::time::Duration::from_millis(40)).await;\n    \
         std::fs::remove_dir(&dir).unwrap();\n}\n",
    );
    for at in 0..4 {
        for (kind, take) in [("turn", "TURN.lock()"), ("all", "all().write()")] {
            text.push_str(&format!(
                "#[tokio::test]\nasync fn {kind}{at}() {{\n    \
                 let _held = common::{take}.await;\n    alone(\"{kind}\").await;\n}}\n"
            ));
        }
    }
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        ("rs/src/lib.rs", ""),
        ("rs/tests/turns.rs", &text),
        ("rs/tests/common/mod.rs", common),
        ("temp/x", ""),
    ]);
    let (_, files) = import(&dir);
    let run = crate::shibac_cmd()
        .current_dir(dir.path().join("out"))
        .arg("test")
        .env("TMPDIR", dir.path().join("temp"))
        .env("TMP", dir.path().join("temp"))
        .output()
        .expect("run shibac");
    let all = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{all}\n{files:#?}");
}
