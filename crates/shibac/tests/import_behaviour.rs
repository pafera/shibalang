//! What `shibac import` says may compile and behave differently: a fixture
//! for each row of docs/design/importer.md §7.

use crate::import::{every_finding, shibac, tree};

/// The findings of a program in `edition`, as `line text`.
fn check(edition: &str, deps: &str, text: &str) -> Vec<String> {
    let manifest = format!(
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"{edition}\"\n[dependencies]\n{deps}"
    );
    let dir = tree(&[("rs/Cargo.toml", &manifest), ("rs/src/main.rs", text)]);
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "out", "--no-check", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert!(json["data"]["errors"].is_null(), "{json:#}");
    every_finding(&json["data"])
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

/// The section of `PORT.md` that says what to check, or nothing if there is none.
fn first(edition: &str, more: &str, text: &str) -> String {
    let manifest =
        format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"{edition}\"\n{more}");
    let dir = tree(&[("rs/Cargo.toml", &manifest), ("rs/src/main.rs", text)]);
    let (_, files) = crate::import::import(&dir);
    let port = &files["PORT.md"];
    let Some(start) = port.find("## Check these first") else {
        return String::new();
    };
    let end = port[start + 3..].find("\n## ");
    port[start..end.map_or(port.len(), |end| start + 3 + end)].to_string()
}

#[test]
fn a_macro_of_a_later_edition_keeps_its_if_let() {
    let dir = tree(&[
        ("rs/Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
        (
            "rs/a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        ),
        (
            "rs/a/src/lib.rs",
            "#[macro_export]
macro_rules! first {
    ($m:expr) => {
        if let Some(x) = $m.lock().unwrap().pop() { x } else { $m.lock().unwrap().len() }
    };
}
",
        ),
        (
            "rs/b/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n
[dependencies]\na = { path = \"../a\" }\n",
        ),
        (
            "rs/b/src/main.rs",
            "fn main() {
    let m = std::sync::Mutex::new(Vec::<usize>::new());
    let n = a::first!(m);
    println!(\"{n}\");
}
",
        ),
    ]);
    let (_, files) = crate::import::import(&dir);
    let all: String = files.values().map(String::as_str).collect();
    assert!(all.contains("if let Some(x) = m.lock()"), "{all}");
}

#[test]
fn a_target_may_have_its_own_edition() {
    let text = "fn main() {
    let m = std::sync::Mutex::new(Vec::<usize>::new());
    let n = if let Some(x) = m.lock().unwrap().pop() { x } else { m.lock().unwrap().len() };
    println!(\"{n}\");
}
";
    let app = |edition: &str, own: &str| {
        let bin = format!("[[bin]]\nname = \"app\"\npath = \"src/main.rs\"\n{own}");
        let manifest = format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"{edition}\"\n{bin}"
        );
        let dir = tree(&[("rs/Cargo.toml", &manifest), ("rs/src/main.rs", text)]);
        let (_, files) = crate::import::import(&dir);
        files
    };
    let line = "A temporary value";
    let files = app("2021", "");
    assert!(files["src/main.shiba"].contains("match m.lock()"));
    let files = app("2024", "");
    assert!(!files["PORT.md"].contains(line), "{}", files["PORT.md"]);
    for (edition, own) in [("2021", "2024"), ("2024", "2021")] {
        let files = app(edition, &format!("edition = \"{own}\"\n"));
        let main = &files["src/main.shiba"];
        assert!(main.contains("if let Some(x) = m.lock()"), "{main}");
        assert!(files["PORT.md"].contains(line), "{}", files["PORT.md"]);
    }
}

/// Its crate is gone from the project once it was run.
#[test]
fn a_derive_of_another_edition_keeps_its_if_let() {
    let derive = "use proc_macro::TokenStream;
#[proc_macro_derive(First)]
pub fn first(_: TokenStream) -> TokenStream {
    \"impl Q { pub fn first(m: &std::sync::Mutex<Vec<usize>>) -> usize {
        let n = if let Some(x) = m.lock().unwrap().pop() { x } else { m.lock().unwrap().len() };
        n
    } }\".parse().unwrap()
}
";
    for (of_derive, of_app) in [("2024", "2021"), ("2021", "2024")] {
        let package = |name: &str, edition: &str, more: &str| {
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"{edition}\"\n{more}")
        };
        let dir = tree(&[
            (
                "rs/Cargo.toml",
                "[workspace]\nmembers = [\"p\", \"b\"]\nresolver = \"2\"\n",
            ),
            (
                "rs/p/Cargo.toml",
                &package("p", of_derive, "[lib]\nproc-macro = true\n"),
            ),
            ("rs/p/src/lib.rs", derive),
            (
                "rs/b/Cargo.toml",
                &package("b", of_app, "[dependencies]\np = { path = \"../p\" }\n"),
            ),
            (
                "rs/b/src/main.rs",
                "use p::First;
#[derive(First)]
struct Q {}
fn main() {
    let m = std::sync::Mutex::new(Vec::new());
    println!(\"{}\", Q::first(&m));
}
",
            ),
        ]);
        let args = ["import", "--no-check", "--run-macros", "rs", "out"];
        let (code, _, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{all}");
        let read = |file: &str| std::fs::read_to_string(dir.path().join("out").join(file));
        let main = read("b/src/main.shiba").or_else(|_| read("src/main.shiba"));
        let main = main.expect("read main.shiba");
        assert!(main.contains("if let Some(x) = m.lock()"), "{main}");
        let port = read("PORT.md").expect("read PORT.md");
        assert!(port.contains("A temporary value"), "{port}");
    }
}

#[test]
fn only_what_cargo_reads_for_all_packages_settles_the_profiles() {
    let text = "fn main() { let n = std::env::args().count(); println!(\"{}\", n + 1); }\n";
    let told = |more: &str| first("2021", more, text).contains("Integer overflow panics");
    let set = "[profile.release]\noverflow-checks = true\n";
    assert!(!told(set));
    let other = "[profile.release.package.\"*\"]\noverflow-checks = false\n";
    assert!(told(&format!("{set}{other}")));

    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"
[profile.dev]\npanic = \"abort\"\n[profile.release]\npanic = \"abort\"\noverflow-checks = true\n";
    let dir = tree(&[
        ("rs/Cargo.toml", manifest),
        (
            "rs/.cargo/config.toml",
            "[profile.release]\npanic = \"unwind\"\n",
        ),
        ("rs/src/main.rs", text),
    ]);
    let (_, files) = crate::import::import(&dir);
    let port = &files["PORT.md"];
    for line in ["Integer overflow panics", "the profiles here are not read"] {
        assert!(port.contains(line), "{port}");
    }
}

#[test]
fn what_is_true_of_all_code_is_told_with_its_places() {
    const LINES: [&str; 5] = [
        "Integer overflow panics",
        "is `i64`, not `i32`",
        "A shift by the type's width",
        "in the order of insertion",
        "A temporary value",
    ];
    let of = |port: &str| LINES.map(|line| port.contains(line));
    let port = first("2021", "", "fn main() {}\n");
    assert_eq!(of(&port), [false, false, false, false, false], "{port}");

    let text = "use std::collections::HashMap;
struct D;
impl Drop for D {
    fn drop(&mut self) {}
}
impl D {
    fn get(&self) -> &u8 { &1 }
}
fn made() -> D { D }
fn temporary() -> u8 {
    let a = D;
    *made().get()
}
fn main() {
    let a = (|| 1)();
    let n = std::env::args().count();
    let b = n + 1;
    println!(\"{a} {b} {}\", 1u64 << n);
    let c: i64 = 7;
    let m: HashMap<i64, u8> = HashMap::new();
    println!(\"{c} {} {}\", m.len(), temporary());
}
";
    let port = first("2021", "", text);
    assert_eq!(of(&port), [true; 5], "{port}");
    for place in [
        "`[profile.release]`: `src/main.shiba:27`\n",
        "is positive: `src/main.shiba:25`\n",
    ] {
        assert!(port.contains(place), "{place}: {port}");
    }
    let more = "[profile.release]\noverflow-checks = false\npanic = \"abort\"\n\
                [profile.dev]\npanic = \"abort\"\n";
    let port = first("2024", more, text);
    assert_eq!(of(&port), [false, true, true, true, false], "{port}");
}

#[test]
fn a_late_drop_in_json_is_told_where_it_may_show() {
    let line = "A value in a `json!` object";
    let json = "fn main() { println!(\"{}\", serde_json::json!({ \"a\": 1 })); }\n";
    let plain = "fn main() { println!(\"1\"); }\n";
    let dropped = "struct D;\nimpl Drop for D {\n    fn drop(&mut self) {}\n}\n";
    let counted = "fn n(a: &std::sync::Arc<u8>) -> usize { std::sync::Arc::strong_count(a) }\n";
    // Its receiver sees when it goes.
    let sent = "struct S {\n    to: std::sync::mpsc::Sender<u8>,\n}\n";
    let more = "[dependencies]\nserde_json = \"1\"\n";
    for edition in ["2021", "2024"] {
        let told = |text: &str| first(edition, more, text).contains(line);
        assert!(told(&format!("{dropped}{json}")));
        assert!(told(&format!("{counted}{json}")));
        assert!(told(&format!("{sent}{json}")));
        assert!(!told(json));
        assert!(!told(&format!("{dropped}{plain}")));
    }
}

/// Code with an error may have more of them.
#[test]
fn what_the_check_cannot_see_is_told_without_a_place() {
    // Not checked on this system.
    let other = if cfg!(windows) { "unix" } else { "windows" };
    for text in [
        "fn main() { missing(); }\n".to_string(),
        format!("#[cfg({other})]\nfn f() {{ let a = 1; }}\nfn main() {{}}\n"),
    ] {
        let port = first("2021", "", &text);
        assert!(port.contains("`1 << 31` is positive\n"), "{port}");
    }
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
    if let Some(x) = /* c */ m.lock().unwrap().first() {
        println!(\"{x}\");
    } else {
        println!(\"none\");
    }
}
fn main() {}
";
    let old = check("2021", "", text);
    assert_eq!(lines(&old, "the value a block ends with"), [4], "{old:#?}");
    // The first is a `match` now.
    assert_eq!(lines(&old, "before the `else`"), [23], "{old:#?}");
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
    let order = "iterate in the order of insertion";
    assert_eq!(lines(&found, order), [3, 4], "{found:#?}");
    assert_eq!(lines(&found, "made of NaN"), [3], "{found:#?}");
    for text in [
        "`remove` on a JSON",
        "`f32`",
        "is compact",
        "are equal as JSON",
        "there twice",
        "RawValue",
    ] {
        assert_eq!(count(&found, text), 0, "{found:#?}");
    }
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

/// Only where the last one still wins, not for each word `tag` or `with`.
#[test]
fn a_member_that_is_there_twice() {
    let found = check(
        "2021",
        "serde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\n",
        "use serde::Deserialize;
// with a tag, an alias
#[derive(Deserialize)]
#[serde(tag = \"t\")]
enum A { B { #[serde(alias = \"y\")] x: i64 } }
#[derive(Deserialize)]
struct C { #[serde(flatten)] a: A }
fn main() { let all: Vec<i64> = vec![vec![1]].into_iter().flatten().collect(); }
",
    );
    assert_eq!(lines(&found, "there twice"), [4, 5, 7], "{found:#?}");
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
        lines(
            &every_finding(&json["data"]),
            "if this is the project's `async`",
        )
    };
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "raw", "--no-check", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert!(!guessed(&json).is_empty(), "{json:#}");
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "out", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{json:#}");
    assert!(guessed(&json).is_empty(), "{json:#}");
}

/// An integer that gets a type has code checked again. What the check knew of a package that
/// did not change still counts.
#[test]
fn a_guess_stays_settled_when_another_package_changes() {
    let store = "pub struct Store;

impl Store {
    pub async fn len(&self) -> usize {
        0
    }
}

pub fn quiet(rows: &[i64]) -> usize {
    let all = rows.to_vec();
    all.len()
}
";
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
    };
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"low\", \"store\"]\n",
        ),
        ("rs/store/Cargo.toml", &package("store")),
        ("rs/store/src/lib.rs", store),
        ("rs/low/Cargo.toml", &package("low")),
        (
            "rs/low/src/lib.rs",
            "pub fn low() -> bool {\n    1 << 31 < 0\n}\n",
        ),
    ]);
    for more in [&[][..], &["--no-fix"]] {
        let out = format!("out{}", more.len());
        let args = [&["import", "rs", &out, "--json"], more].concat();
        let (code, json, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{all}");
        let new = std::fs::read_to_string(dir.path().join(&out).join("low/src/lib.shiba"));
        assert!(new.is_ok_and(|new| new.contains("1i32 << 31")), "{all}");
        let guess = "if this is the project's `async`";
        assert!(
            !json["data"]["findings"].to_string().contains(guess),
            "{json:#}"
        );
    }
    // It is one without the check.
    let args = ["import", "rs", "raw", "--no-check", "--json"];
    let (_, json, _) = shibac(dir.path(), &args);
    let found = json["data"]["findings"].to_string();
    assert!(
        found.contains("if this is the project's `async`"),
        "{json:#}"
    );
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
