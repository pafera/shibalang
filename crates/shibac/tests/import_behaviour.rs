//! What `shibac import` says may compile and behave differently: a fixture
//! for each row of docs/design/importer.md §7.

use crate::import::{findings, shibac, tree};

/// The findings of a program in `edition`, as `line text`.
fn check(edition: &str, deps: &str, text: &str) -> Vec<String> {
    let manifest = format!(
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"{edition}\"\n[dependencies]\n{deps}"
    );
    let dir = tree(&[("rs/Cargo.toml", &manifest), ("rs/src/main.rs", text)]);
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "out", "--no-check", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert!(json["data"]["errors"].is_null(), "{json:#}");
    findings(&json["data"])
}

/// The lines of `main.rs` a finding with `text` is on.
fn lines(findings: &[String], text: &str) -> Vec<usize> {
    (findings.iter())
        .filter(|found| found.contains(text))
        .map(|found| {
            let line = found.strip_prefix("src/main.rs:").expect("in main.rs");
            line.split(' ')
                .next()
                .and_then(|line| line.parse().ok())
                .expect("a line")
        })
        .collect()
}

#[test]
fn async_code_that_waits_elsewhere() {
    let found = check(
        "2021",
        "tokio = \"1\"\nfutures = \"0.3\"\n",
        "async fn work() -> i64 { 1 }
struct S;
impl S {
    async fn go(&self) {}
    async fn send(&self) {}
    async fn run_all(&self) {
        self.go();
        self.go().await;
        (self.go()).await;
    }
}
fn plain() {}
async fn main_loop(s: S, ready: tokio::sync::Notify) {
    let later = work();
    let live = || 1;
    later.await;
    work().await;
    s.run_all();
    S::go(&s);
    let (tx, _rx) = std::sync::mpsc::channel();
    tx.send(1).unwrap();
    plain();
    tokio::join!(work(), work());
    tokio::spawn(async { 1 }).await.unwrap();
    tokio::time::timeout(d, work()).await;
    futures::future::join_all(v).await;
    let set = futures::stream::FuturesUnordered::new();
    loop { tokio::select! { _ = ready.notified() => break } }
}
fn main() {}
",
    );
    // `later` and what `join!`, `timeout` and the like are given run when Rust runs them.
    assert_eq!(
        lines(&found, "called without `.await`"),
        [7, 18, 19],
        "{found:#?}"
    );
    for text in ["`.await` on a value", "ran things beside", "cut its work"] {
        assert!(lines(&found, text).is_empty(), "{found:#?}");
    }
}

#[test]
fn what_every_program_is_told_once() {
    let app = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";
    let dir = tree(&[("rs/Cargo.toml", app), ("rs/src/main.rs", "fn main() {}\n")]);
    let (_, files) = crate::import::import(&dir);
    for text in [
        "Integer overflow panics",
        "is `i64`, not `i32`",
        "A shift by the type's width",
        "exit code 134, not 101",
        "dropped as in Rust's 2024 edition",
    ] {
        assert_eq!(files["PORT.md"].matches(text).count(), 1, "{text}");
    }
    let app = format!("{app}edition = \"2024\"\n");
    let dir = tree(&[
        ("rs/Cargo.toml", app.as_str()),
        ("rs/src/main.rs", "fn main() {}\n"),
    ]);
    let (_, files) = crate::import::import(&dir);
    assert!(!files["PORT.md"].contains("2024 edition"));
}

#[test]
fn when_a_guard_is_let_go() {
    let text = "use std::sync::Mutex;
fn tail(m: &Mutex<Vec<i64>>) -> usize {
    let n = 1;
    m.lock().unwrap().len() + n
}
fn no_locals(m: &Mutex<Vec<i64>>) -> usize {
    m.lock().unwrap().len()
}
fn bound(m: &Mutex<Vec<i64>>) -> usize {
    let g = m.lock().unwrap();
    let f = || m.lock();
    g.len()
}
fn head(m: &Mutex<Vec<i64>>) {
    if let Some(x) = m.lock().unwrap().first() {
        println!(\"{x}\");
    } else {
        println!(\"none\");
    }
    if let Some(x) = m.lock().unwrap().first() {
        println!(\"{x}\");
    }
}
fn main() {}
";
    let old = check("2021", "", text);
    assert_eq!(lines(&old, "the value a block ends with"), [4], "{old:#?}");
    assert_eq!(lines(&old, "before the `else`"), [15], "{old:#?}");
    let new = check("2024", "", text);
    assert_eq!(
        lines(&new, "the value a block ends with"),
        [0; 0],
        "{new:#?}"
    );
    assert_eq!(lines(&new, "before the `else`"), [0; 0], "{new:#?}");
}

#[test]
fn a_method_std_has_too() {
    let found = check(
        "2021",
        "",
        "trait Extra { fn repeat(&self, n: usize) -> String; fn shout(&self) -> String; }
impl Extra for str {
    fn repeat(&self, n: usize) -> String { String::new() }
    fn shout(&self) -> String { String::new() }
}
trait First { fn first(&self) -> i64; }
impl First for Vec<i64> {
    fn first(&self) -> i64 { 1 }
}
impl First for [i64] {
    fn first(&self) -> i64 { 1 }
}
struct Own;
impl First for Own {
    fn first(&self) -> i64 { 1 }
}
fn main() {}
",
    );
    assert_eq!(lines(&found, "has its own"), [3, 8, 11], "{found:#?}");
    assert!(
        found.iter().any(|f| f.contains("`Extra::repeat` on `str`")),
        "{found:#?}"
    );
}

#[test]
fn what_std_does_otherwise() {
    let text = "use std::collections::{HashMap, HashSet};
fn main() {
    let v: HashMap<i64, serde_json::Value> = HashMap::new();
    let s: HashSet<i64> = HashSet::new();
    let r = std::panic::catch_unwind(|| 1);
    let t = include_str!(\"main.rs\");
}
";
    let found = check("2021", "serde_json = \"1\"\n", text);
    let count = |found: &[String], text: &str| found.iter().filter(|f| f.contains(text)).count();
    assert_eq!(
        count(&found, "iterate in the order of insertion"),
        1,
        "{found:#?}"
    );
    assert_eq!(count(&found, "JSON: `remove` keeps"), 1, "{found:#?}");
    assert_eq!(
        count(&found, "JSON objects keep insertion order"),
        1,
        "{found:#?}"
    );
    assert_eq!(lines(&found, "`catch_unwind`"), [5], "{found:#?}");
    assert_eq!(lines(&found, "now shiba source"), [6], "{found:#?}");

    let kept = "serde_json = { version = \"1\", features = [\"preserve_order\"] }\n";
    let found = check("2021", kept, text);
    assert_eq!(
        count(&found, "JSON objects keep insertion order"),
        0,
        "{found:#?}"
    );
}

/// A closure that gives a `sleep` starts it when called; in shiba the `.await` does.
#[test]
fn a_sleep_from_a_closure_that_is_kept() {
    let found = check(
        "2021",
        "tokio = \"1\"\n",
        "async fn late(n: tokio::time::Sleep) { n.await }
async fn main_loop(d: std::time::Duration) {
    let gap = || tokio::time::sleep(d);
    gap().await;
    tokio::time::timeout(d, gap()).await;
    tokio::join!(gap(), gap());
    let kept = gap();
    let kept = { gap() };
    let other = gap;
    let kept = tokio::time::timeout(d, gap());
    late(gap()).await;
}
fn main() {}
",
    );
    assert_eq!(
        lines(&found, "runs from the `.await`"),
        [7, 8, 9, 10, 11],
        "{found:#?}"
    );
}

#[test]
fn a_second_tls_provider() {
    let found = check(
        "2021",
        "rustls = \"0.23\"\n",
        "fn main() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
",
    );
    assert_eq!(lines(&found, "second `install_default`"), [2], "{found:#?}");
}

/// The check of the new code knows which calls are of an `async` function.
#[test]
fn a_guess_by_name_is_settled_by_the_check() {
    let app = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
               [dependencies]\ntokio = { version = \"1\", features = [\"full\"] }\n";
    let main = "use std::collections::HashMap;

mod store;

#[tokio::main]
async fn main() {
    let store = store::Store::new().await;
    println!(\"{}\", store.get(1).await);
}

fn quiet(rows: &HashMap<String, i64>) -> usize {
    let mut all = Vec::new();
    all.push(rows.get(\"a\").copied());
    all.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_is_waited_for() {
        let mut seen = Vec::new();
        seen.push(store::Store::new().await.len().await);
        assert_eq!(quiet(&HashMap::new()), seen.len());
    }
}
";
    let store = "pub struct Store;

impl Store {
    pub async fn new() -> Store {
        Store
    }
    pub async fn get(&self, at: i64) -> i64 {
        at
    }
    pub async fn len(&self) -> usize {
        0
    }
    pub async fn push(&self, _at: i64) {}
}
";
    let dir = tree(&[
        ("rs/Cargo.toml", app),
        ("rs/src/main.rs", main),
        ("rs/src/store.rs", store),
    ]);
    let guessed = |json: &serde_json::Value| {
        lines(&findings(&json["data"]), "if this is the project's `async`")
    };
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "raw", "--no-check", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert!(!guessed(&json).is_empty(), "{json:#}");
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "out", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{json:#}");
    assert!(guessed(&json).is_empty(), "{json:#}");
}

/// A call that runs early is reported, whatever else its line or function says.
#[test]
fn an_early_call_stays_reported() {
    let app = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let main = "pub mod store;
use store::Store;

fn comment(s: &Store) {
    // was: s.save(1).await;
    s.save(1);
}

async fn text(s: &Store) {
    let _ = (s.get(\"http://x\").await, s.save(2));
}

fn name(s: &Store, save: i64) {
    let _ = (save, s.save(3));
}

pub async fn all(s: &Store) {
    comment(s);
    text(s).await;
    name(s, 1);
    s.save(4).await;
}
";
    let store = "pub struct Store;

impl Store {
    pub async fn get(&self, _of: &str) -> i64 {
        1
    }
    pub async fn save(&self, at: i64) {
        println!(\"save {at}\");
    }
}
";
    let dir = tree(&[
        ("rs/Cargo.toml", app),
        ("rs/src/lib.rs", main),
        ("rs/src/store.rs", store),
    ]);
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "out", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{json:#}");
    let port = std::fs::read_to_string(dir.path().join("out/PORT.md")).expect("read");
    for line in [6, 10, 14] {
        assert!(port.contains(&format!("(Rust {line})")), "{line}: {port}");
    }
    assert!(!port.contains("(Rust 21)"), "{port}");
}

/// The doc comment of a `mod name;`, which shiba has not, goes to nothing else.
#[test]
fn a_comment_on_a_module_stays_a_comment() {
    let app = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let lib = "pub mod a;
/// The second.
pub mod b;
/** The third. */
pub mod c;
#[doc = \"The fourth.\"]
pub mod d;
#[doc(hidden)]
pub mod e;
#[doc = \"The fn.\"] pub fn g() {}

pub fn f() -> i64 {
    1
}
";
    let one = "pub fn one() -> i64 {\n    1\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", app),
        ("rs/src/lib.rs", lib),
        ("rs/src/a.rs", one),
        ("rs/src/b.rs", one),
        ("rs/src/c.rs", one),
        ("rs/src/d.rs", one),
        ("rs/src/e.rs", one),
    ]);
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "out", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{json:#}");
    let read = |name: &str| std::fs::read_to_string(dir.path().join("out").join(name));
    let new = read("src/lib.shiba").expect("read");
    assert!(
        ["// The second.", "The third.", "// The fourth."]
            .iter()
            .all(|text| new.contains(text)),
        "{new}"
    );
    assert!(new.contains("/// The fn.\npub fn g()"), "{new}");
    let new = new.replace("/// The fn.", "");
    assert!(
        !new.contains("///") && !new.contains("mod ") && !new.contains("doc"),
        "{new}"
    );
    let port = read("PORT.md").expect("read");
    assert!(!port.contains("not formatted"), "{port}");
}

/// A name that a closure or another `let` has too is not taken for the path.
#[test]
fn a_prefix_of_text_stays_text() {
    let main = "use std::path::Path;

fn shown(s: &str) -> String {
    let r = s.strip_prefix(\"/a\").unwrap_or(s);
    let r = Path::new(r);
    r.display().to_string()
}

fn count(s: &str, all: &[&Path]) -> usize {
    let r = s.strip_prefix(\"/a\").unwrap_or(s);
    all.iter().filter(|r| r.file_name().is_some()).count() + r.len()
}

fn below(p: &Path) -> String {
    let r = p.strip_prefix(\"/a\").unwrap_or(p);
    r.display().to_string()
}

fn above(p: &Path) -> String {
    let r = p.strip_prefix(\"/a\").unwrap_or(p);
    if let Some(r) = r.parent() {
        return r.display().to_string();
    }
    String::new()
}

struct Two(
    /** The first. */ i64,
    #[doc = \"The second.\"] i64,
);

fn main() {
    let two = Two(1, 2);
    println!(\"{} {}\", shown(\"/a/b\"), count(\"/a/b\", &[Path::new(\"x\")]));
    println!(\"{} {}\", below(Path::new(\"/a/b\")), two.0 + two.1);
    println!(\"{}\", above(Path::new(\"/a/b/c\")));
}
";
    let app = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let dir = tree(&[("rs/Cargo.toml", app), ("rs/src/main.rs", main)]);
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "out", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{json:#}");
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("/b 3\nb 3\nb\n"), "{all}");
}

/// An error that only test code has is found, and said to be there.
#[test]
fn test_code_is_checked_too() {
    let app = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let lib = "pub fn one() -> i64 {
    1
}

#[cfg(test)]
mod tests {
    #[test]
    fn t() {
        assert_eq!(super::one(), missing());
    }
}
";
    let dir = tree(&[("rs/Cargo.toml", app), ("rs/src/lib.rs", lib)]);
    let (_, files) = crate::import::import(&dir);
    let port = &files["PORT.md"];
    assert!(port.contains("1, all in test code"), "{port}");
}
