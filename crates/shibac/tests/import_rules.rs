//! An imported program must print what `rustc`'s build of it prints
//! (docs/design/importer.md §8, behaviour fixtures).

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use crate::import::{every_finding, findings, has, import, shibac, tree};

const MANIFEST: (&str, &str) = (
    "rs/Cargo.toml",
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
);

/// Build `source` both ways and compare what they print.
#[track_caller]
fn same(source: &str) {
    same_but(source, &[]);
}

/// The same, with these findings.
#[track_caller]
fn same_but(source: &str, said: &[&str]) {
    same_files(&[("rs/src/main.rs", source)], said);
}

/// The same, of a program in these files.
#[track_caller]
fn same_files(files: &[(&str, &str)], said: &[&str]) {
    let dir = tree(&[&[MANIFEST], files].concat());
    let exe = dir.path().join(crate::exe_name("rust"));
    let built = Command::new("rustc")
        .args(["--edition=2021", "-Awarnings", "-o"])
        .arg(&exe)
        .arg(dir.path().join("rs/src/main.rs"))
        .output()
        .expect("run rustc");
    let errors = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{errors}");
    let rust = Command::new(&exe).output().expect("run the Rust build");
    let rust = String::from_utf8_lossy(&rust.stdout).into_owned();
    assert!(!rust.is_empty());

    let (data, files) = import(&dir);
    let text = &files["src/main.shiba"];
    assert_eq!(data["packages"][0]["skipped"], 0, "{text}");
    let found = findings(&data);
    assert_eq!(found.len(), said.len(), "{found:#?}");
    for said in said {
        has(&found, said);
    }
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}\n{text}");
    let shiba = all.get(..rust.len()).unwrap_or(&all);
    assert_eq!(rust, shiba, "{text}");
}

#[test]
fn a_statement_split_over_lines_means_the_same() {
    same(
        r#"
fn tail(a: i32, b: i32) -> i32 {
    a
        - b
}
fn noted(a: i32, b: i32) -> i32 {
    a // the first
        // and the second
        - b
}
fn mask(a: i32, b: i32) -> i32 {
    a
        & b
}
fn at(v: &[i32]) -> i32 {
    let r = v
        [1];
    r
}
fn main() {
    println!("{} {} {}", tail(10, 3), noted(10, 3), mask(6, 3));
    let r = 10
        - 3
        * 2;
    println!("{r} {}", at(&[1, 2]));
    println!("{}", 10
        - 3);
    let v: Vec<i32> = vec![5, 6]
        .into_iter()
        .map(|x| {
            x
                - 3
        })
        .collect();
    println!("{v:?}");
    assert!({
        let q = 3;
        q
            - 3
    } == 0);
    assert_eq!(1
        - 1, 0);
    for i in 1
        ..3 {
        print!("{i} ");
    }
    let wide = 300i32
        as u8;
    let mut n = 1;
    n +=
        2;
    n
        *= 3;
    println!("{wide} {n}");
    let Some(last) = v.last() // there is one
    else {
        return;
    };
    let text = "a
        - b";
    println!("{last} {text}");
}
"#,
    );
}

/// A brace that fills does not end its hole.
#[test]
fn a_brace_may_fill_the_place_of_a_value() {
    same(
        r#"
const WIDE: usize = 6;

fn main() {
    let (v, w) = (7, 9);
    println!("{v:}>WIDE$}");
    println!("{v:}>5}|{:}<4}|{0:}^+5}|{:}^w$}|{v:{>4}|{{{v:}<3}}}", 1, 2);
    println!("{:}>.*}|{v:}>5?}|{}", 2, 1.5, "x");
    let text = format!("{v:}>5}|{}", "}");
    eprintln!("{text:}<9}");
    println!("{text:}<9}|{v:}|{{{v:}}}|{{{v}>5}}|{{{v:}>5}}}");
}
"#,
    );
}

#[test]
fn a_discarded_value_stays_discarded() {
    same(
        r#"
fn bump(x: i32) -> i32 {
    x + 1
}
fn never() -> ! {
    std::process::exit(3)
}
fn main() {
    println!("{:?}", Some(5).map(|x| { bump(x); }));
    println!("{:?}", { bump(1); });
    let a = if bump(1) > 1 { bump(2); } else { bump(3); };
    let b = match 3 {
        3 => { bump(1); }
        _ => { bump(2); }
    };
    println!("{a:?} {b:?}");
    let mut total = 0;
    let c = Some(4).map(|x| { total += x; });
    println!("{c:?} {total}");
    let d: Option<i32> = None.map(|_: i32| { panic!("no"); });
    let e: Option<i32> = None.map(|_: i32| { never(); });
    println!("{d:?} {e:?}");
}
"#,
    );
}

#[test]
fn mixed_operators_group_as_in_rust() {
    same(
        r#"
fn main() {
    let (a, b, c) = (3, 5, 6);
    println!("{} {} {}", a & 1 != 0, a | b & c, a ^ b | c);
    println!("{} {}", a << 2 | a >> 1, a & b == 1 && c > 2 || b == 0);
    println!("{} {}", a << 2 > 1, 1 << a - 1);
    println!("{}", -a as u8 & 7 == 5);
}
"#,
    );
}

#[test]
fn comments_attributes_and_locks_convert() {
    same(
        r##"#![allow(dead_code)]
#![recursion_limit = "256"]
/*! The program.
 *  Two lines.
 */
use std::sync::{Mutex, RwLock};

/** A point. */
#[non_exhaustive]
#[derive(Debug)]
pub struct Point {
    x: i32, /* across */
    /* up */ y: i32,
}
#[doc(hidden)]
#[inline]
fn add(a: i32 /* left */, b: i32) -> i32 {
    /* one
       two */
    a + /* and */ b
}
fn main() {
    let lock = Mutex::new(1);
    *lock.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    let wide = RwLock::new(3);
    let sum = *wide
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        + *lock.lock().unwrap_or_else(|bad| { bad.into_inner() });
    println!("{sum} {} {:?}", add(1, /* two */ 2), Point { x: 1, y: 2 });
    let braces = "a{name}b";
    assert!(braces.contains("{name}"));
    println!("{}", r#"/* "kept" */"#);
}
"##,
    );
}

/// R6: `mod x;` is dropped by shiba, and a `#[cfg]` on it with it.
#[test]
fn a_module_under_cfg_moves_into_its_parent() {
    // A platform this is not.
    let other = if cfg!(windows) { "unix" } else { "windows" };
    let sources = [
        MANIFEST,
        (
            "rs/src/main.rs",
            "mod part;\n#[cfg(windows)]\nmod sys;\n#[cfg(not(windows))]\n#[path = \"other.rs\"]\n\
             mod sys;\n#[cfg(test)]\nmod tests;\nfn main() {\n    \
             print!(\"{} {}\", sys::name(), part::two());\n}\n",
        ),
        ("rs/src/sys.rs", "pub fn name() -> i32 {\n    broken()\n}\n"),
        (
            "rs/src/other.rs",
            "//! Not Windows.\n#![allow(dead_code)]\n#[path = \"deep/er.rs\"]\nmod deep;\n\
             pub fn name() -> &'static str {\n    deep::TEXT\n}\n",
        ),
        (
            "rs/src/deep/er.rs",
            "pub const TEXT: &str = include_str!(\"x.txt\");\n",
        ),
        ("rs/src/deep/x.txt", "unix"),
        (
            "rs/src/part.rs",
            "mod only;\npub fn two() -> i32 {\n    2\n}\n",
        ),
        (
            "rs/src/part/only.rs",
            "#![cfg(windows)]\nfn no() {\n    broken()\n}\n",
        ),
        (
            "rs/src/tests.rs",
            "use super::*;\n#[test]\nfn t() {\n    assert_eq!(part::two(), 2);\n}\n",
        ),
    ]
    .map(|(path, text)| (path, text.replace("(windows)", &format!("({other})"))));
    let dir = tree(
        &sources
            .each_ref()
            .map(|(path, text)| (*path, text.as_str())),
    );
    let (data, files) = import(&dir);
    let names: Vec<&str> = files.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "PORT-notes.json",
            "PORT.md",
            "shiba.toml",
            "src/deep/x.txt",
            "src/main.shiba",
            "src/part.shiba",
        ]
    );
    assert_eq!(findings(&data), Vec::<String>::new());
    let text = &files["src/main.shiba"];
    assert!(text.contains("include_str(\"deep/x.txt\")"), "{text}");
    let out = dir.path().join("out");
    let (code, _, all) = shibac(&out, &["run"]);
    assert_eq!(code, 0, "{all}\n{text}");
    assert!(!text.contains("#[path"), "{text}");
    assert!(all.starts_with("unix 2"), "{all}");
    let (code, _, all) = shibac(&out, &["test"]);
    assert_eq!(code, 0, "{all}\n{text}");
    assert!(all.contains("1 passed"), "{all}");
}

/// A test that named the library in a way with no counterpart is reported.
#[test]
fn a_moved_test_reports_the_names_it_cannot_keep() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"../far\"]\n",
        ),
        (
            "rs/app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        ),
        ("rs/app/src/lib.rs", "pub fn one() -> i32 {\n    1\n}\n"),
        (
            "rs/app/tests/t.rs",
            "extern crate app;\nuse app as lib;\n#[test]\nfn t() {\n    \
             assert_eq!(::app::one(), lib::one());\n    #[path = \"x.rs\"]\n    mod inner;\n}\n",
        ),
        (
            "far/Cargo.toml",
            "[package]\nname = \"far\"\nversion = \"0.1.0\"\n",
        ),
    ]);
    let (data, files) = import(&dir);
    let text = &files["app/src/t_tests.shiba"];
    assert!(
        text.contains("crate::one()") || text.contains("pkg::one()"),
        "{text}"
    );
    let found = findings(&data);
    has(&found, "app/tests/t.rs:1 `app` is this package now");
    has(&found, "app/tests/t.rs:2 `app` is this package now");
    has(&found, "app/tests/t.rs:7 `mod inner;` is inside a function");
    has(
        &found,
        "the member `../far` is at `../far`, outside the project",
    );
}

/// The `#![cfg(..)]` of a crate's root is for the modules in other files too.
#[test]
fn a_condition_on_a_root_is_on_its_modules() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[features]\nslow = []\n",
        ),
        (
            "rs/src/lib.rs",
            "#[cfg(not(miri))]\nuse std::io::Result;\npub fn one() -> Result<i32> {\n    Ok(1)\n}\n",
        ),
        (
            "rs/tests/it.rs",
            "#![cfg(feature = \"slow\")]\n#[path = \"it/cases.rs\"]\nmod cases;\n#[test]\nfn top() {}\n",
        ),
        ("rs/tests/it/cases.rs", "#[test]\nfn inner() {\n    panic!()\n}\n"),
    ]);
    let (data, _) = import(&dir);
    assert_eq!(data["errors"], 0, "{data}");
    let found = findings(&data);
    assert!(
        !found.iter().any(|one| one.contains("importer bug")),
        "{found:?}"
    );
    let (code, _, all) = shibac(&dir.path().join("out"), &["test"]);
    assert_eq!(code, 0, "{all}");
    let (code, _, all) = shibac(&dir.path().join("out"), &["test", "--features", "slow"]);
    assert!(code != 0 && all.contains("inner"), "{all}");
}

/// A package calls the foreign functions of another by their new names.
#[test]
fn a_foreign_function_has_its_new_name_in_every_package() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"sys\", \"app\"]\nresolver = \"2\"\n",
        ),
        ("rs/sys/Cargo.toml", "[package]\nname = \"sys\"\nversion = \"0.1.0\"\n"),
        (
            "rs/sys/src/lib.rs",
            "pub mod of {\n    extern \"C\" {\n        pub fn GetIt(a: i32) -> i32;\n        \
             pub fn TakeIt(a: i32) -> i32;\n    }\n}\n",
        ),
        (
            "rs/app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nsys = { path = \"../sys\" }\n",
        ),
        (
            "rs/app/src/lib.rs",
            "use sys::of::GetIt;\npub fn a() -> i32 {\n    unsafe { GetIt(1) + sys::of::GetIt(2) }\n}\n\
             pub fn take_it() -> i32 {\n    unsafe { sys::of::TakeIt(3) }\n}\n",
        ),
    ]);
    let (data, files) = import(&dir);
    let text = &files["app/src/lib.shiba"];
    assert!(
        !text.contains("GetIt") && text.contains("sys::of::get_it(2)"),
        "{text}"
    );
    has(
        &findings(&data),
        "`TakeIt` of `sys` has a new name, `take_it`: this package may use the old one",
    );
}

#[test]
fn odd_layouts_and_operators_mean_the_same() {
    same(
        r#"
use std::fmt::Debug;
fn g() -> i32 {
    5
}
fn tail() -> impl Debug {
    g();
}
fn main() {
    let a: i64 = 3;
    println!("{:?} {} {}", tail(), a >> 1 << 4, a << 40 >> 38);
}
"#,
    );
}

/// Rust reads `\r\n` as `\n`, inside a string too.
#[test]
fn windows_line_ends_mean_the_same() {
    same(
        "fn main() {\r\n    let r = \"a\r\nb\";\r\n    let n = 5 /* x\r\n y */\r\n        - 1;\r\n    \
         println!(\"{} {}\", r.len(), n);\r\n}\r\n",
    );
}

/// The import ends even where shiba's parser does not, and one stuck
/// file is the last one parsed.
#[test]
fn a_file_the_parser_loops_on_is_reported() {
    let dir = tree(&[
        MANIFEST,
        (
            "rs/src/main.rs",
            "mod a;\nmod b;\nstruct B { a: i32 }\nfn main() {\n    let mut v = vec![B { a: 1 }];\n    \
             for x in v.iter_mut().map(|&mut B {\n a\n }| {\n a\n }) { println!(\"{}\", x); }\n}\n",
        ),
        ("rs/src/a.rs", LOOPS),
        ("rs/src/b.rs", LOOPS),
    ]);
    let (data, files) = import(&dir);
    assert!(files["src/main.shiba"].contains("&mut B"));
    let found = findings(&data);
    // Nothing to report once the parser finishes on this input.
    if !found.is_empty() {
        has(&found, "shiba's parser does not finish");
        let stuck = |what: &str| found.iter().filter(|text| text.contains(what)).count();
        assert_eq!(stuck("parser does not finish"), 1, "{found:?}");
        assert_eq!(stuck("not compared or formatted"), 2, "{found:?}");
    }
}

const LOOPS: &str = "fn f() {\n    g(|&mut B {\n        a\n    }| a)\n}\n";

/// R4: a constant is renamed wherever a scope says a name is it, and nothing
/// else of that name is.
#[test]
fn constants_get_upper_case_names() {
    same(
        r#"
#![allow(non_upper_case_globals, dead_code)]
mod signals {
    pub const actp_name: &str = "P";
    pub const Droop: f64 = 5.0;
    pub const port: u16 = 7;
    pub const NominalPowerPVKey: &str = "PV";
    pub static hits: [i64; 2] = [1, 2];
    pub mod inner {
        pub const port: u16 = 9;
        pub fn up() -> u16 {
            super::port + port
        }
    }
}
mod other {
    pub use crate::signals::port as door;
    pub const PORT: u16 = 1;
    pub const low: i64 = 3;
    pub const len: usize = 2;
}
use other::*;
use signals::{self as sn, actp_name, inner};

#[derive(Debug, Clone, Copy)]
struct P {
    low: i64,
    port: u16,
}

fn local(port: u16) -> u16 {
    let droop = port + 1;
    droop
}

fn kind(value: i64) -> &'static str {
    match value {
        low => "low",
        other if other > low => "high",
        _ => "under",
    }
}

fn blocks() -> i64 {
    const tiny: i64 = 1;
    use signals::hits;
    let sum: i64 = hits.iter().sum();
    {
        use crate::signals::inner::port;
        return sum + tiny + i64::from(port);
    }
}

fn main() {
    let p = P { low, port: sn::port };
    let P { low: x, port } = p;
    println!("{} {actp_name:>3} {low} {{low}} {}", sn::Droop, crate::signals::inner::port);
    println!("{x} {port} {} {}", p.low, p.port);
    println!("{} {} {}", kind(3), kind(4), kind(1));
    println!("{} {} {}", local(1), inner::up(), blocks());
    println!("{:?} {}", [0u8; len], sn::NominalPowerPVKey);
    println!("{} {}", PORT + 1, vec![low, 1][0]);
}
"#,
    );
}

/// R14: `import` is a name like any other in Rust.
#[test]
fn a_word_only_shiba_reserves_is_still_a_name() {
    same(
        "mod m {\n    pub fn import(import: i64) -> i64 {\n        import + 1\n    }\n}\n\
         use m::import;\nfn main() {\n    let import = import(1);\n    \
         println!(\"{import} {}\", m::import(import));\n}\n",
    );
}

/// R32: a macro of one's own is written out where it is called.
#[test]
fn macros_are_expanded_as_rust_does() {
    same(
        r#"
macro_rules! double { ($x:expr) => { $x * 2 }; }
macro_rules! or_zero {
    ($e:expr) => { match $e { Ok(v) => v, Err(r) => { println!("no: {r}"); return 0 } } };
}
macro_rules! codes {
    ($(#[$m:meta])* $vis:vis enum $name:ident { $($(#[$vm:meta])* $v:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])* #[derive(Clone, Copy)]
        $vis enum $name { $($(#[$vm])* $v),+ }
        impl $name {
            const ALL: [$name; [$(stringify!($v)),+].len()] = [$($name::$v),+];
            fn code(self) -> &'static str { match self { $($name::$v => $s),+ } }
            fn parse(code: &str) -> Option<$name> { match code { $($s => Some($name::$v),)+ _ => None } }
        }
    };
}
macro_rules! part { ($p:literal) => { concat!("x = ", $p) }; }
macro_rules! whole { () => { concat!("where ", part!("$1"), " and ", part!("$2")) }; }
macro_rules! largest {
    ($x:expr) => { $x };
    ($x:expr, $($r:expr),+ $(,)?) => {{ let a = $x; let b = largest!($($r),+); if a > b { a } else { b } }};
}
macro_rules! getter {
    ($name:ident -> $t:ty = $value:expr) => { fn $name() -> $t { $value } };
}
macro_rules! map {
    ($($k:expr => $v:expr),* $(,)?) => {{
        let mut m = std::collections::BTreeMap::new();
        $(m.insert($k, $v);)*
        m
    }};
}
macro_rules! show { ($($t:tt)*) => { println!("{}", stringify!($($t)*)) }; }
macro_rules! declare { ($n:ident) => { let $n = 5; let hidden = 7; println!("{}", $n + hidden); }; }

codes! {
    /// The kinds.
    pub enum Kind {
        /// First.
        First => "first",
        Second => "second",
    }
}

getter!(limit -> Vec<i64> = vec![double!(1 + 2), 10 - double!(1 + 2)]);

fn parse(text: &str) -> i64 {
    let r = 1;
    let n: i64 = or_zero!(text.parse::<i64>().map_err(|v| v.to_string()));
    n + r
}

mod inner {
    pub fn f(a: i32, b: i32) -> i32 { largest!(a, b, a + b - 1) }
}

fn main() {
    println!("{:?} {} {}", limit(), parse("41"), parse("x"));
    for kind in Kind::ALL { print!("{} {} ", kind.code(), Kind::parse(kind.code()).is_some()); }
    println!("{} {}", Kind::parse("third").is_none(), whole!());
    let (a, b) = (3, 4);
    println!("{} {}", largest!(b, a, a * b, 2), inner::f(5, 1));
    let m = 2;
    println!("{:?}", map! { "k" => m, "j" => m + 1, });
    show!(word);
    let hidden = 100;
    declare!(shown);
    println!("{shown} {hidden}");
    macro_rules! local { () => { hidden + 1 }; }
    println!("{}", local!());
    if double!(m) == 4 { println!("four") }
}
"#,
    );
}

/// R10: a macro that cannot be expanded goes, and every use of it is named.
#[test]
fn a_macro_is_commented_out_and_its_uses_listed() {
    let dir = tree(&[
        MANIFEST,
        (
            "rs/src/main.rs",
            "mod a;\n/// Twice.\nmacro_rules! twice {\n    ($e:stmt) => {\n        $e * 2 /* x */\n    };\n}\n\
             fn main() {\n    println!(\"{}\", twice!(4));\n    a::f();\n}\n",
        ),
        ("rs/src/a.rs", "pub fn f() {\n    twice!(1);\n}\n"),
    ]);
    let (data, files) = import(&dir);
    let text = &files["src/main.shiba"];
    assert!(text.contains("// macro_rules! twice {\n// "), "{text}");
    assert!(!text.contains("\nmacro_rules"), "{text}");
    let found = findings(&data);
    has(&found, "the macro `twice!` is commented out");
    has(&found, "used in the Rust at src/a.rs:2; src/main.rs:9");
}

mod shapes {
    #![allow(dead_code, clippy::uninlined_format_args)]
    include!("import_fixtures/shapes.rs");
}

/// R5 and R7: types derived with serde read and write what they did.
#[test]
fn json_reads_and_writes_what_serde_did() {
    const TEXT: &str = include_str!("import_fixtures/shapes.rs");
    let wanted = shapes::lines();
    let main = "mod shapes;\nfn main() {\n    for line in shapes::lines() {\n        \
                println!(\"{}\", line);\n    }\n}\n";
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                    [dependencies]\nserde = \"1\"\nserde_json = \"1\"\n";
    let dir = tree(&[
        ("rs/Cargo.toml", manifest),
        ("rs/src/main.rs", main),
        ("rs/src/shapes.rs", TEXT),
    ]);
    let (data, files) = import(&dir);
    let text = &files["src/shapes.shiba"];
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}\n{text}");
    let got: Vec<&str> = all.lines().take(wanted.len()).collect();
    assert_eq!(got, wanted, "{text}");
    has(&every_finding(&data), "JSON objects keep insertion order");
}

/// What stands in a `json!` is formatted too, and prints what it did.
#[test]
fn json_values_of_every_form_are_formatted() {
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                    [dependencies]\nserde_json = \"1\"\n";
    let main = r##"use serde_json::{json, Value};
fn list(v: &[i32]) -> Value { json!({"a": v.iter().map(|x| x + 1).collect::<Vec<_>>()}) }
fn whole(v: &[i32]) -> Value { json!(v.iter().map(|x| x + 1).collect::<Vec<_>>()) }
fn nested(v: &[i32]) -> Value { json!({"a": json!({"b": [1, v.len()]}), "c": json!([v[0], null])}) }
fn texts(v: &[i32]) -> Value { json!({"a": format!("{}-{:>4}", v.len(), v[0]), "b": vec![1, 2], "c": vec![json!(1), json!({"z": 2})]}) }
fn choices(v: &[i32]) -> Value { json!({"a": if v.len() > 1 { 1 } else { 2 }, "b": match v.len() { 0 => "none", 1 | 2 => "few", _ => { "many" } }}) }
fn block(v: &[i32]) -> Value { json!({"a": ({ let x = v.len(); x + 1 }), "b": ([1, 2].len()), "c": ([1, 2])}) }
fn closures(v: &[i32]) -> Value { json!({"a": v.iter().map(|x| { if *x > 1 { return json!([x]); } json!({"x": x}) }).collect::<Vec<_>>()}) }
fn strings() -> Value { json!({"a": "one
two", "b": "one \
    two", "c": r#"raw "q" text"#}) }
fn comments() -> Value {
    json!({
        // first
        "a": 1, // one
        "b": [
            1, // x
            2,
        ],
        // last
    })
}
fn long(v: &[i32]) -> Value { json!({"aaaaaaaaaaaaaaaa": v.iter().filter(|x| **x > 1).map(|x| x * 2).take(10).collect::<Vec<i32>>(), "bbbbbbbbbbbbbbbb": v.iter().copied().sum::<i32>(), "c": [v.len(), v.len()]}) }
fn main() {
    let v = [1, 2];
    println!("{} {} {}", list(&v), whole(&v), nested(&v));
    println!("{} {} {}", texts(&v), choices(&v), block(&v));
    println!("{} {} {} {}", closures(&v), strings(), comments(), long(&v));
}
"##;
    let dir = tree(&[("rs/Cargo.toml", manifest), ("rs/src/main.rs", main)]);
    let (data, files) = import(&dir);
    let text = &files["src/main.shiba"];
    let found = findings(&data);
    assert!(
        !found.iter().any(|one| one.contains("not formatted")),
        "{found:#?}"
    );
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}\n{text}");
    let wanted = concat!(
        "{\"a\":[2,3]} [2,3] {\"a\":{\"b\":[1,2]},\"c\":[1,null]}\n",
        "{\"a\":\"2-   1\",\"b\":[1,2],\"c\":[1,{\"z\":2}]} {\"a\":1,\"b\":\"few\"} ",
        "{\"a\":3,\"b\":2,\"c\":[1,2]}\n",
        "{\"a\":[{\"x\":1},[2]]} {\"a\":\"one\\ntwo\",\"b\":\"one two\",\"c\":\"raw \\\"q\\\" text\"} ",
        "{\"a\":1,\"b\":[1,2]} {\"aaaaaaaaaaaaaaaa\":[4],\"bbbbbbbbbbbbbbbb\":3,\"c\":[2,2]}\n",
    );
    assert_eq!(all.get(..wanted.len()), Some(wanted), "{all}\n{text}");
}

/// A value in a `json!` has a block of its own only where dropping it, or what it leaves,
/// can be seen.
#[test]
fn json_values_are_put_in_a_block_where_a_drop_shows() {
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                    [dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\n\
                    serde_json = \"1\"\n";
    let quiet = r#"use serde_json::{json, Map, Value};
use std::sync::Mutex;
struct Guard(u8);
impl Drop for Guard { fn drop(&mut self) { println!("let go of {}", self.0); } }
#[derive(serde::Serialize, Clone)]
struct Row { n: u8, all: Vec<String> }
fn row(n: u8) -> Row { let _held = Guard(n); Row { n, all: Vec::new() } }
fn name(v: &Value) -> Option<&str> { v.get("a").and_then(|a| a.as_str()) }
fn main() {
    let lock = Mutex::new(vec![1, 2]);
    let (i, text, map) = (4, "a,b", Map::new());
    let has = json!({"a": "x"});
    let v = json!({
        "row": row(1), "again": row(2).clone(), "map": Value::Object(map.clone()), "n": i * 2,
        "less": -i, "name": name(&has), "list": text.split(',').collect::<Vec<_>>(),
        "len": lock.lock().unwrap().len(), "sum": lock.lock().unwrap().iter().sum::<i32>(),
    });
    println!("{v}");
}
"#;
    let loud = r#"use serde_json::json;
#[derive(serde::Serialize)]
struct Loud(u8);
impl Drop for Loud { fn drop(&mut self) { println!("let go of {}", self.0); } }
fn made(n: u8) -> Loud { println!("made {n}"); Loud(n) }
fn main() {
    let v = json!({"a": made(1), "b": made(2)});
    println!("{v}");
}
"#;
    // Its count is read, and a feature lets `serde` write it.
    let shared = r#"use serde_json::json;
use std::sync::Arc;
#[derive(serde::Serialize)]
struct Row { n: u8 }
fn main() {
    let row = Arc::new(Row { n: 1 });
    println!("{}", json!({"a": row.clone(), "n": Arc::strong_count(&row)}));
}
"#;
    // The same by another name of `Arc`, in a type that does not write it.
    let alias = r#"use serde_json::json;
use std::sync::Arc;
type Shared = Arc<u8>;
#[derive(serde::Serialize)]
struct Lease { n: u8, #[serde(skip)] of: Option<Shared> }
fn lease(s: &Shared) -> Lease {
    let l = Lease { n: 1, of: Some(s.clone()) };
    let _ = l.of.is_some();
    l
}
fn main() {
    let mut s: Shared = Arc::new(1);
    println!("{}", json!({"a": lease(&s), "b": Shared::get_mut(&mut s).is_some()}));
}
"#;
    let named = alias.replace("Shared::get_mut", "Arc:: get_mut");
    let hiding = alias.replace("Shared", "Cell");
    let more = format!("{manifest}[features]\ndefault = [\"shared\"]\nshared = [\"serde/rc\"]\n");
    for (manifest, main, blocks, wanted) in [
        (&more[..], shared, 1, "{\"a\":{\"n\":1},\"n\":1}\n"),
        (manifest, alias, 2, "{\"a\":{\"n\":1},\"b\":true}\n"),
        (manifest, &named, 2, "{\"a\":{\"n\":1},\"b\":true}\n"),
        (manifest, &hiding, 2, "{\"a\":{\"n\":1},\"b\":true}\n"),
        (
            manifest,
            quiet,
            2,
            "let go of 1\nlet go of 2\n{\"row\":{\"n\":1,\"all\":[]},\"again\":{\"n\":2,\"all\":[]},\
             \"map\":{},\"n\":8,\"less\":-4,\"name\":\"x\",\"list\":[\"a\",\"b\"],\"len\":2,\"sum\":3}\n",
        ),
        (
            manifest,
            loud,
            2,
            "made 1\nlet go of 1\nmade 2\nlet go of 2\n{\"a\":1,\"b\":2}\n",
        ),
    ] {
        let dir = tree(&[("rs/Cargo.toml", manifest), ("rs/src/main.rs", main)]);
        let (_, files) = import(&dir);
        let text = &files["src/main.shiba"];
        assert_eq!(text.matches("let made = json").count(), blocks, "{text}");
        let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
        assert_eq!(code, 0, "{all}\n{text}");
        assert_eq!(all.get(..wanted.len()), Some(wanted), "{all}\n{text}");
    }
}

/// Statements that share a line, a macro in braces and a check in a block.
#[test]
fn statements_that_only_rust_ends_run_as_they_did() {
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let main = r#"const fn three() -> usize { 3 }
fn array() -> [Option<u8>; 2] { [const { None }; { const { 1 + 1 } }] }
fn comment(a: bool) -> i32 {
    if a { println!("a"); } /* two
    lines */ 6
}
fn check() -> i32 { const { assert!(three() == 3) } let k = const { if three() == 3 { 5 } else { 6 } }; k }
fn value() -> usize { const { three() } }
fn arm(a: usize) -> usize { match a { 1 => const { three() } 2 => const { 1 + 1 } _ => 0 } }
fn braces(a: i32) {
    println! { "x {a}" } println! { "y {}", a } print! { "z\n" };
    let s = format! { "s{a}" }; println!["{s}"];
    let v = vec! { 1, 2 }; assert_eq! { v.len(), 2 } if a > 1 { println! { "in {}", vec!(1, 2).len() } }
}
fn main() {
    println!("{:?} {} {} {} {}", array(), comment(true), check(), value(), arm(1) + arm(2));
    braces(2);
}
"#;
    let dir = tree(&[("rs/Cargo.toml", manifest), ("rs/src/main.rs", main)]);
    let (data, files) = import(&dir);
    let text = &files["src/main.shiba"];
    let found = findings(&data);
    let wrong = |one: &String| one.contains("not formatted") || one.contains("not rewritten");
    assert!(!found.iter().any(wrong), "{found:#?}");
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}\n{text}");
    let wanted = "a\n[None, None] 6 5 3 5\nx 2\ny 2\nz\ns2\nin 2\n";
    assert_eq!(all.get(..wanted.len()), Some(wanted), "{all}\n{text}");
}

/// R7 beside names it must not touch, and R9.
#[test]
fn paths_of_core_and_of_mapped_crates_move() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app2\"\nversion = \"1.2.3\"\n[dependencies]\n\
             serde_json = \"1\"\nspecta = \"2\"\ntokio = \"1\"\n",
        ),
        (
            "rs/src/main.rs",
            "extern crate alloc;\nmod b;\nuse alloc::vec::Vec as List;\nuse core::{cmp::max, mem};\n\
             use serde_json::{json, to_string, Map, Value};\nuse specta::Type;\n\
             use tokio::sync::Notify;\n\
             #[derive(Debug, Type)]\nstruct A;\n#[derive(specta::Type)]\nstruct Object;\n\
             #[specta::specta]\nfn f(map: &Map<String, Value>) -> List<i64> {\n    \
             let _ = (map.len(), mem::size_of::<u8>(), max(1, 2));\n    List::new()\n}\n\
             fn main() {\n    let text = to_string(&json!({\"a\": 1}));\n    \
             println!(\"{} {}\", env!(\"CARGO_PKG_VERSION\"), env!(\"CARGO_PKG_NAME\"));\n    \
             println!(\"{} {}\", text, env!(\"CARGO_MANIFEST_DIR\"));\n    \
             f(&Map::new());\n    b::g(&serde_json::Map::new());\n}\n",
        ),
        (
            "rs/src/b.rs",
            "use super::*;\npub fn g(map: &Map<String, serde_json::Value>) {}\n",
        ),
    ]);
    let (data, files) = import(&dir);
    let text = &files["src/main.shiba"];
    for wanted in [
        // `Object` is taken here, so the old name stays.
        "Object as Map",
        "use std::vec::Vec as List",
        "\"1.2.3\"",
        "\"app2\"",
        "f(map: &Map)",
        "use tokio::sync::Notify",
        "#[derive(Debug)]\nstruct A",
    ] {
        assert!(text.contains(wanted), "no {wanted} in {text}");
    }
    for gone in ["extern crate", "core::", "specta", "serde_json", "json,"] {
        assert!(!text.contains(gone), "{gone} in {text}");
    }
    let other = &files["src/b.shiba"];
    assert!(other.contains("map: &Map)"), "{other}");
    has(&findings(&data), "`CARGO_MANIFEST_DIR` is `.` now");
}

/// R47: shiba runs each test in a process of its own, where a `static` keeps none apart.
#[test]
fn tests_that_take_turns_still_do() {
    let mut text = String::from(
        "#[cfg(test)]\nmod tests {\n    use std::sync::{Mutex, MutexGuard};\n    \
         static TURN: Mutex<()> = Mutex::new(());\n    \
         fn turn() -> MutexGuard<'static, ()> {\n        \
         TURN.lock().unwrap_or_else(|e| e.into_inner())\n    }\n    \
         fn alone() {\n        let dir = std::env::temp_dir().join(\"taken\");\n        \
         std::fs::create_dir(&dir).unwrap();\n        \
         std::thread::sleep(std::time::Duration::from_millis(40));\n        \
         std::fs::remove_dir(&dir).unwrap();\n    }\n",
    );
    for (at, take) in [
        "turn()",
        "TURN.lock().unwrap()",
        "TURN.lock().expect(\"free\")",
        "TURN.lock()",
        "turn()",
        "turn()",
    ]
    .iter()
    .enumerate()
    {
        writeln!(
            text,
            "    #[test]\n    fn t{at}() {{\n        let _held = {take};\n        alone();\n    }}"
        )
        .expect("text");
    }
    text.push_str("}\nfn main() {}\n");
    let dir = tree(&[MANIFEST, ("rs/src/main.rs", &text)]);
    let (data, files) = import(&dir);
    let text = &files["src/main.shiba"];
    assert_eq!(findings(&data).len(), 0, "{:#?}", findings(&data));
    let temp = dir.path().join("temp");
    std::fs::create_dir(&temp).expect("temp");
    let run = crate::shibac_cmd()
        .current_dir(dir.path().join("out"))
        .arg("test")
        .env("TMPDIR", &temp)
        .env("TMP", &temp)
        .output()
        .expect("run shibac");
    let all = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{all}\n{text}");
}

/// Tests of two files that share a module, and locks of two methods in one test.
#[test]
fn tests_of_two_files_take_turns() {
    let common = "use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock};\n\
        pub static TURN: Mutex<()> = Mutex::new(());\n\
        static LAZY: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));\n\
        fn once() -> &'static Mutex<()> {\n    static ONCE: OnceLock<Mutex<()>> = OnceLock::new();\n    ONCE.get_or_init(|| Mutex::new(()))\n}\n\
        pub struct Db;\nimpl Db {\n    pub fn turn() -> MutexGuard<'static, ()> {\n        static L: Mutex<()> = Mutex::new(());\n        L.lock().unwrap()\n    }\n}\n\
        pub struct Port;\nimpl Port {\n    pub fn turn() -> MutexGuard<'static, ()> {\n        static L: Mutex<()> = Mutex::new(());\n        L.lock().unwrap()\n    }\n}\n\
        fn alone(name: &str) {\n    let dir = std::env::temp_dir().join(name);\n    std::fs::create_dir(&dir).unwrap();\n    \
        std::thread::sleep(std::time::Duration::from_millis(40));\n    std::fs::remove_dir(&dir).unwrap();\n}\n\
        pub fn all() {\n    {\n        let _turn = TURN.lock().unwrap();\n        alone(\"turn\");\n    }\n    \
        {\n        let _turn = LAZY.lock().unwrap();\n        alone(\"lazy\");\n    }\n    \
        let _turn = once().lock().unwrap();\n    alone(\"once\");\n}\n";
    let test = "#[cfg(test)]\nmod common;\nuse std::sync::MutexGuard;\nfn db() -> MutexGuard<'static, ()> { common::Db::turn() }\n\
        #[test]\nfn one() {\n    let _db = db();\n    let _port = common::Port::turn();\n    common::all();\n}\n\
        #[test]\nfn two() {\n    common::all();\n}\n#[test]\nfn three() {\n    common::all();\n}\n";
    let dir = tree(&[
        MANIFEST,
        ("rs/src/lib.rs", "pub mod common;\n"),
        (
            "rs/src/common.rs",
            "pub static LIST: std::sync::Mutex<()> = std::sync::Mutex::new(());\n",
        ),
        ("rs/tests/common/mod.rs", common),
        ("rs/tests/a.rs", test),
        ("rs/tests/b.rs", test),
    ]);
    let (data, files) = import(&dir);
    let found = findings(&data);
    assert_eq!(found.len(), 1, "{found:#?}");
    has(&found, "was copied into each");
    let text = &files["src/common.shiba"];
    assert!(text.contains("LIST: std::sync::Mutex<()>"), "{text}");
    let temp = dir.path().join("temp");
    std::fs::create_dir(&temp).expect("temp");
    let run = crate::shibac_cmd()
        .current_dir(dir.path().join("out"))
        .arg("test")
        .env("TMPDIR", &temp)
        .env("TMP", &temp)
        .output()
        .expect("run shibac");
    let all = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{all}\n{files:#?}");
}

/// What `shibac fix` changes by default prints the same.
#[test]
fn a_fixed_import_prints_the_same() {
    let source = r#"
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard};
struct Queue { jobs: RefCell<Vec<u32>> }
impl Queue {
    fn len(&self) -> usize { self.jobs.borrow().len() }
    fn job(&self, i: usize) -> u32 { self.jobs.borrow()[i] }
    fn push(&self, n: u32) { self.jobs.borrow_mut().push(n); }
}
struct Unlink(&'static str);
impl Unlink { fn read(&self, some: bool) -> Option<i32> { if some { Some(1) } else { None } } }
impl Drop for Unlink { fn drop(&mut self) { println!("removed {}", self.0); } }
fn value(some: bool) -> i32 {
    let v = match Unlink("tmp").read(some) {
        Some(v) => v,
        None => { println!("reading failed"); return 1; }
    };
    v + 1
}
struct Loud;
impl Drop for Loud { fn drop(&mut self) { println!("loud"); } }
fn result(ok: bool) -> Result<i32, Loud> { if ok { Ok(5) } else { Err(Loud) } }
fn both(ok: bool) -> i32 {
    let v = match result(ok) { Ok(v) => v, Err(_) => { println!("failed"); return 2; } };
    v
}
fn quiet(o: Option<i32>) -> i32 {
    let v = match o { Some(v) => v, None => return 3 };
    v
}
fn arm(some: bool) -> i32 {
    let v = match Unlink("value").read(some) { Some(v) => v, None => { let _x = Unlink("arm"); return 1; } };
    v
}
struct State { n: i32 }
struct Held(Mutex<State>);
impl Held {
    fn g(&self) -> MutexGuard<'_, State> { self.0.lock().unwrap() }
    fn both(&self) {
        match self.g().n > 3 { true => println!("more"), false => println!("free {}", self.0.try_lock().is_ok()) }
        match self.0.lock().unwrap().n == 1 { true => println!("free {}", self.0.try_lock().is_ok()), _ => {} }
    }
}
fn plain(on: bool) -> i32 { match on { true => 1, false => 2 } }
fn sizes(a: Box<[i32]>, b: Rc<Vec<i32>>) -> i32 {
    let mut sum = 0;
    let mut i = 0;
    while i < a.len() { sum += a[i]; i += 1; }
    let mut k = 0;
    while k < b.len() { sum += b[k]; k += 1; }
    sum
}
fn main() {
    let q = Rc::new(Queue { jobs: RefCell::new(vec![2]) });
    let same = Rc::clone(&q);
    let mut i = 0;
    while i < q.len() {
        let n = same.job(i);
        println!("job {n}");
        if n > 0 { same.push(n - 1); }
        i += 1;
    }
    println!("{} {} {} {} {} {}", value(true), value(false), both(true), both(false), quiet(None), quiet(Some(1)));
    println!("{} {}", arm(false), arm(true));
    Held(Mutex::new(State { n: 1 })).both();
    println!("{} {}", plain(true), sizes(vec![1, 2].into_boxed_slice(), Rc::new(vec![3])));
}
"#;
    let dir = tree(&[MANIFEST, ("rs/src/main.rs", source)]);
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "out", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{all}");
    let text = std::fs::read_to_string(dir.path().join("out/src/main.shiba")).expect("read");
    assert!(text.contains("let Some(v) = o else {"), "{text}");
    assert!(
        text.contains("if on {") && !text.contains("i < a.len()"),
        "{text}"
    );
    assert!(!text.contains("k < b.len()"), "{text}");
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    let wanted = "job 2\njob 1\njob 0\nremoved tmp\nreading failed\nremoved tmp\nfailed\nloud\n2 1 5 2 3 1\n\
                  removed arm\nremoved value\nremoved value\n1 1\nfree false\nfree false\n1 6\n";
    assert!(all.starts_with(wanted), "{all}\n{text}");
}

/// An allocator that is only faster goes; one of the project's own stays.
#[test]
fn a_faster_allocator_is_dropped() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nmimalloc = \"0.1\"\n\
             tikv-jemallocator = \"0.6\"\n",
        ),
        (
            "rs/src/main.rs",
            "mod own;\nmod sys;\n#[cfg(not(target_env = \"msvc\"))]\nuse tikv_jemallocator::Jemalloc;\n\
             /// Faster.\n#[cfg(windows)]\n#[global_allocator]\n\
             static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;\n\
             #[cfg(not(target_env = \"msvc\"))]\n#[global_allocator]\nstatic JE: Jemalloc = Jemalloc;\n\
             fn main() {}\n",
        ),
        (
            "rs/src/sys.rs",
            "use std::alloc::System;\n#[global_allocator]\nstatic A: System = System;\n",
        ),
        (
            "rs/src/own.rs",
            "struct Counting;\n#[global_allocator]\nstatic A: Counting = Counting;\n",
        ),
    ]);
    let (data, files) = import(&dir);
    for file in ["src/main.shiba", "src/sys.shiba"] {
        let text = &files[file];
        for gone in ["alloc", "cfg", "Faster"] {
            assert!(!text.contains(gone), "{gone} in {text}");
        }
    }
    assert!(files["src/own.shiba"].contains("#[global_allocator]"));
    has(&findings(&data), "`#[global_allocator]` was dropped");
}

/// `>=` is one token in shiba.
#[test]
fn a_type_before_an_equals_sign_gets_a_space() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        ),
        (
            "rs/src/main.rs",
            "type L<T>=Vec<T>;\nconst N: Option<i32>=Some(2);\nfn main() {\n    \
             let x: L<i32>=vec![3];\n    \
             println!(\"{} {}\", x[0], N.unwrap_or(0));\n}\n",
        ),
    ]);
    let (_, files) = import(&dir);
    let text = &files["src/main.shiba"];
    assert_eq!(text.matches("> =").count(), 3, "{text}");
}

/// Every place the crate table leads to exists.
#[test]
fn the_crate_table_names_what_std_has() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut known: std::collections::BTreeMap<&str, String> = std::collections::BTreeMap::new();
    for (name, entry) in shiba_rsimport::table() {
        let changed = entry.changed.values().map(|changed| &changed.to);
        for item in entry.items.values().chain(changed) {
            let Some(module) = entry.to.as_deref() else {
                panic!("{name} has items and no module");
            };
            if item.ends_with('!') {
                continue;
            }
            let api = known
                .entry(module)
                .or_insert_with(|| shibac(dir.path(), &["api", module]).2);
            let found = ["struct", "enum", "trait", "fn"].iter().any(|kind| {
                api.lines().any(|line| {
                    line.strip_prefix(&format!("pub {kind} {item}"))
                        .is_some_and(|rest| {
                            !rest.starts_with(|ch: char| ch.is_alphanumeric() || ch == '_')
                        })
                })
            });
            assert!(found, "{name}: {module}::{item}");
        }
        if let Some(package) = &entry.package {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages");
            assert!(root.join(package).is_dir(), "{name}: {package}");
        }
    }
}

/// Importing each of these must not change what the program does.
#[test]
fn a_name_that_only_looks_like_a_constant_stays() {
    same(
        r#"
#![allow(non_upper_case_globals)]
const low: i32 = 1;
const high: i32 = 9;
const width: usize = 6;
const max: fn(i32, i32) -> i32 = my_max;
fn my_max(a: i32, _b: i32) -> i32 {
    a
}
fn main() {
    println!("{}", "{low}");
    assert_eq!(format!("{}", "{high}"), "{high}");
    let w = format!("{x}", x = "{low}");
    println!("{w} {low} {high:>4} {{low}}");
    println!("{:>width$}|{low:>width$}|", high);
    println!("{:?}", vec![format!("{low}"), format!("{}", "{low}")]);
    println!("{}", max(1, 2));
    {
        use std::cmp::max;
        println!("{}", max(1, 2));
    }
    {
        use std::cmp::*;
        println!("{}", max(1, 2));
    }
    let env = "e";
    let t = (env, ("CARGO_PKG_NAME"));
    println!("{:?}", t);
}
"#,
    );
}

#[test]
fn another_files_alias_is_not_the_mapped_type() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nserde_json = \"1\"\n",
        ),
        (
            "rs/src/main.rs",
            "mod other;\nuse serde_json::{Map, Value};\nfn main() {\n    let m: Map<String, Value> = Map::new();\n    println!(\"{}\", m.len());\n    other::show();\n}\n",
        ),
        (
            "rs/src/other.rs",
            "use std::collections::BTreeMap as Map;\npub fn show() {\n    let mut m: Map<String, String> = Map::new();\n    m.insert(\"z\".into(), \"1\".into());\n    m.insert(\"a\".into(), \"2\".into());\n    for k in m.keys() {\n        println!(\"{k}\");\n    }\n    println!(\"{:?}\", m.get(\"z\"));\n}\n",
        ),
    ]);
    let (_, files) = import(&dir);
    let other = &files["src/other.shiba"];
    assert!(!other.contains("Object"), "{other}");
    assert!(other.contains("Map<String, String>"), "{other}");
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}\n{other}\n{}", files["src/main.shiba"]);
    assert!(all.starts_with("0\na\nz\nSome(\"1\")\n"), "{all}");
}

#[test]
fn a_comma_in_generics_ends_no_argument() {
    same(
        r#"
#![allow(non_upper_case_globals)]
const low: &str = "CONST";
fn f<A, B>() -> String {
    String::from("{low}")
}
mod m {
    pub const import: i32 = 3;
}
fn main() {
    assert_eq!(f::<u8, u8>(), "{low}");
    assert_eq!((|a: i32, b: i32| a + b)(1, 2), 3, "{low}");
    assert!(1 < 2, "{low}");
    println!("{} {low}", m::import);
}
"#,
    );
}

#[test]
fn a_crate_macro_is_not_the_projects() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nlog = \"0.4\"\n",
        ),
        ("rs/src/lib.rs", "#[macro_use]\nmod mac;\nfn go() {\n    log::info!(\"a\");\n}\n"),
        ("rs/src/mac.rs", "macro_rules! info {\n    ($s:stmt) => {};\n}\nfn own() {\n    info!(1);\n}\n"),
    ]);
    let (data, _) = import(&dir);
    let found = findings(&data);
    let line = found.iter().find(|line| line.contains("is commented out"));
    let line = line.expect("no finding");
    assert!(line.ends_with("used in the Rust at src/mac.rs:5"), "{line}");
}

#[test]
fn a_library_may_have_a_name_the_manifest_keeps() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"c\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("rs/src/lib.rs", "pub fn go() -> i64 {\n    1\n}\n"),
        (
            "rs/src/main.rs",
            "fn main() {\n    println!(\"{}\", c::go());\n}\n",
        ),
    ]);
    let (data, _) = import(&dir);
    has(&findings(&data), "the library is `c_lib` here");
}

#[test]
fn a_name_in_a_string_is_taken_and_a_quoted_one_stays() {
    same(
        r#"
#![allow(non_upper_case_globals)]
use std::f64::consts::*;
const pi: f64 = 3.0;
fn main() {
    println!("{PI} {pi}");
    println!("{} {}", stringify!(import), stringify!(pi));
}
"#,
    );
}

#[test]
fn an_old_edition_does_not_format_a_lone_message() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        ),
        (
            "rs/src/main.rs",
            "extern crate app;\nconst low: i32 = 1;\nfn main() {\n    assert!(low > 0, \"{low}\");\n    let x = std::panic::catch_unwind(|| 1);\n    println!(\"{low} {}\", x.is_ok());\n    panic!(\"{low} \\u{41}\");\n}\n",
        ),
        ("rs/src/lib.rs", ""),
    ]);
    let (_, files) = import(&dir);
    let text = &files["app-bin/src/bin/app.shiba"];
    assert!(!text.contains("extern"), "{text}");
    assert!(text.contains("println(\"{LOW}"), "{text}");
    let (_, _, all) = shibac(&dir.path().join("out/app-bin"), &["run"]);
    assert!(all.contains("{low} A"), "{all}\n{text}");
}

#[test]
fn a_renamed_extern_crate_is_the_crate() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n[dependencies]\nserde_json = \"1\"\nlog = \"0.4\"\nser = { package = \"serde\", version = \"1\" }\n",
        ),
        (
            "rs/src/main.rs",
            "#[macro_use]\nextern crate log;\nextern crate serde_json as sj;\nmod sub;\nuse sj::Value;\nuse ser::Serialize;\n#[derive(Serialize)]\nstruct Id(u64);\nfn main() {\n    println!(\"{}\", sj::to_string(&1).unwrap());\n    if false {\n        info!(\"x\");\n    }\n    println!(\"{}\", sub::go() == Value::Null);\n    panic!(\"\\u{7b}low\\u{7d}\");\n}\n",
        ),
        ("rs/src/sub.rs", "pub fn go() -> crate::sj::Value {\n    crate::sj::Value::Null\n}\n"),
    ]);
    let (_, files) = import(&dir);
    let text = &files["src/main.shiba"];
    assert!(text.contains("std::json::to_string"), "{text}");
    assert!(text.contains("{{low}}"), "{text}");
    assert!(
        !files["PORT.md"].contains("not named in the code"),
        "{}",
        files["PORT.md"]
    );
}

#[test]
fn an_old_unreachable_keeps_its_message() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n",
        ),
        (
            "rs/src/main.rs",
            "fn main() {\n    let x = 3;\n    if x == 3 {\n        unreachable!(\"bad {x}\")\n    }\n}\n",
        ),
    ]);
    import(&dir);
    let (_, _, all) = shibac(&dir.path().join("out"), &["run"]);
    let wanted = "internal error: entered unreachable code: bad {x}";
    assert!(all.contains(wanted), "{all}");
}

#[test]
fn a_files_own_import_is_not_the_crate() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n[dependencies]\nserde_json = \"1\"\n",
        ),
        (
            "rs/src/main.rs",
            "extern crate serde_json as json;\nmod other;\nmod helpers {\n    pub fn to_string(_: &i32) -> String {\n        \"HELPER\".to_string()\n    }\n}\nfn main() {\n    other::run();\n}\n",
        ),
        (
            "rs/src/other.rs",
            "use crate::helpers as json;\nmod inner {\n    use crate::helpers as serde_json;\n    pub fn go() {\n        println!(\"{}\", serde_json::to_string(&3));\n    }\n}\npub fn run() {\n    println!(\"{}\", json::to_string(&2));\n    inner::go();\n}\n",
        ),
    ]);
    let (_, files) = import(&dir);
    let other = &files["src/other.shiba"];
    assert!(
        !other.contains("std::json"),
        "{other}\n{}",
        files["src/main.shiba"]
    );
}

#[test]
fn a_lock_is_let_go_before_the_else_of_a_let() {
    same(
        r#"
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Mutex;
fn load(m: &Mutex<BTreeMap<String, i32>>, k: &str) -> i32 {
    let Some(v) = m.lock().unwrap().get(k).copied() else {
        m.lock().unwrap().insert(k.to_string(), 7);
        return 1;
    };
    v
}
fn pair(c: &RefCell<Vec<i32>>) -> i32 {
    let (Some(a), b) = (c.borrow_mut().pop(), 2) else {
        c.borrow_mut().push(5);
        return 0;
    };
    a + b
}
struct Lease<'a>(&'a RefCell<i32>);
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        *self.0.borrow_mut() -= 1;
    }
}
fn lease(n: &RefCell<i32>, ok: bool) -> Result<Lease<'_>, Lease<'_>> {
    *n.borrow_mut() += 1;
    if ok {
        Ok(Lease(n))
    } else {
        Err(Lease(n))
    }
}
fn held(n: &RefCell<i32>, ok: bool) -> i32 {
    let Ok(_lease) = lease(n, ok) else {
        return *n.borrow() - 10;
    };
    let now = *n.borrow();
    now
}
fn in_a_macro(m: &Mutex<BTreeMap<String, i32>>) {
    assert!({
        let Some(1) = m.lock().unwrap().insert(String::from("a"), 1) else {
            m.lock().unwrap().clear();
            println!("cleared");
            return;
        };
        true
    });
}
fn main() {
    let n = RefCell::new(0);
    println!("{} {}", held(&n, true), held(&n, false));
    let m = Mutex::new(BTreeMap::new());
    in_a_macro(&m);
    println!("{} {}", load(&m, "a"), load(&m, "a"));
    let c = RefCell::new(vec![]);
    println!("{} {}", pair(&c), pair(&c));
}
"#,
    );
}

#[test]
fn a_lock_in_a_condition_or_a_format_is_let_go_there() {
    same(
        r#"
use std::sync::Mutex;
struct Names {
    list: Mutex<Vec<String>>,
}
impl Names {
    fn add(&self, name: &str) -> bool {
        self.list.lock().unwrap().push(name.to_string());
        true
    }
    fn next(&self) -> bool {
        self.add(&format!("item-{}", self.list.lock().unwrap().len()))
    }
    fn ready(&self) -> bool {
        !self.list.lock().unwrap().is_empty() || self.add("first")
    }
    fn number(&self) -> usize {
        let Ok(n) = format!("{}x", self.list.lock().unwrap().len()).parse::<usize>() else {
            return self.list.lock().unwrap().len() * 10;
        };
        n
    }
    fn reset(&self) -> usize {
        let Ok(names) = self.list.lock() else {
            return self.list.lock().unwrap().len();
        };
        names.len() + 100
    }
}
fn main() {
    let names = Names {
        list: Mutex::new(vec![]),
    };
    println!("{} {}", names.ready(), names.ready());
    if names.list.lock().unwrap().len() == 1 && names.next() && names.next() {
        println!("{}", names.list.lock().unwrap().join(" "));
    }
    println!("{} {}", names.number(), names.reset());
    let copy = &names.list.lock().unwrap().clone();
    println!("{} {}", copy.len(), names.next());
}
"#,
    );
}

#[test]
fn a_lock_of_the_projects_own_gives_its_result() {
    same(
        r#"
use std::sync::{LockResult, Mutex, MutexGuard};
type Held<'a, T> = LockResult<MutexGuard<'a, Vec<T>>>;
struct Kept<T>(Mutex<Vec<T>>);
impl<T> Kept<T> {
    fn lock(&self) -> Held<'_, T> {
        self.0.lock()
    }
}
static KEPT: Kept<i32> = Kept(Mutex::new(Vec::new()));
fn main() {
    KEPT.lock().unwrap_or_else(|e| e.into_inner()).push(2);
    let _ = std::thread::spawn(|| {
        let _held = KEPT.lock();
        panic!("on purpose");
    })
    .join();
    println!("{}", KEPT.lock().is_err());
    println!("{:?}", KEPT.lock().unwrap_or_else(|e| e.into_inner()));
}
"#,
    );
}

#[test]
fn an_io_error_of_another_error_has_its_text() {
    same_but(
        r#"
use std::io;
fn number(text: &str) -> io::Result<i32> {
    text.parse::<i32>().map_err(io::Error::other)
}
fn small(text: &str) -> Result<u8, io::Error> {
    match text.parse::<u8>() {
        Ok(n) => Ok(n),
        Err(e) => Err(std::io::Error::new(io::ErrorKind::InvalidData, e)),
    }
}
fn main() {
    println!("{:?} {}", number("4").ok(), number("x").unwrap_err());
    let e = small("300").unwrap_err();
    println!("{e} {}", e.kind() == io::ErrorKind::InvalidData);
    println!("{}", io::Error::other(format!("a{}", 1)));
    println!("{}", io::Error::other("b"));
}
"#,
        &["keeps its text only", "keeps its text only"],
    );
}

#[test]
fn a_lock_used_as_a_result_still_locks() {
    same(
        r#"
use std::sync::{Arc, Mutex, RwLock};
struct Shared {
    list: Mutex<Vec<i32>>,
    table: RwLock<i32>,
}
fn count(shared: &Shared) -> Option<usize> {
    let list = shared.list.lock().ok()?;
    Some(list.len())
}
fn main() {
    let shared = Arc::new(Shared { list: Mutex::new(vec![1, 2]), table: RwLock::new(4) });
    if let Ok(mut list) = shared.list.lock() {
        list.push(3);
    }
    let last = shared.list.lock().ok().and_then(|mut list| list.pop());
    let empty = shared
        .list
        .lock()
        .map(|list| list.is_empty())
        .unwrap_or(true);
    let Ok(table) = shared.table.read() else {
        return;
    };
    println!("{last:?} {empty} {:?} {}", count(&shared), *table);
    match shared.list.lock() {
        Ok(list) => println!("{}", list.len()),
        Err(_) => println!("poisoned"),
    };
    let other = Arc::clone(&shared);
    let _ = std::thread::spawn(move || {
        let _guard = other.list.lock().unwrap();
        panic!("on purpose");
    })
    .join();
    match shared.list.lock() {
        Ok(_) => println!("fine"),
        Err(e) => println!("poisoned {}", e.into_inner().len()),
    };
}
"#,
    );
}

#[test]
fn json_calls_give_what_serde_json_gives() {
    let source = r#"
use serde_json::{json, Map, Value};

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        _ => v.as_f64(),
    }
}
fn text(v: &Value) -> Result<String, serde_json::Error> {
    let s = serde_json::to_string(v)?;
    Ok(s)
}
fn first(list: &[Value]) -> Option<&Value> {
    list.get(0)
}
fn main() {
    let two: Value = json!([7, 8]);
    println!("{:?} {:?}", two.get(0).and_then(|v| v.as_i64()), two.get(2).is_none());
    println!("{}", first(two.as_array().unwrap()).is_some());
    let key = String::from("k");
    let v = json!({"a": {&key: [1, 2.5], "b": null}, "c": 3});
    println!("{v}");
    println!("{} {}", text(&v).unwrap(), serde_json::to_string_pretty(&v["a"]).unwrap());
    println!("{:?} {:?}", number(&v["c"]), number(&v["a"]));
    println!("{}", serde_json::to_vec(&v).map(|b| b.len()).unwrap_or(0));
    if let Ok(copy) = serde_json::to_value(vec![1, 2]) {
        let back: Vec<i64> = serde_json::from_value(copy).unwrap();
        println!("{back:?}");
    }
    let whole: Map<String, Value> = serde_json::from_value(v).unwrap();
    println!("{}", whole.len());
    let of = |x: f64| serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number);
    println!("{} {}", of(2.5), of(f64::NAN));
}
"#;
    let cargo = manifest_with("serde_json = \"1\"\n");
    let dir = tree(&[("rs/Cargo.toml", &cargo), ("rs/src/main.rs", source)]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}\n{}", files["src/main.shiba"]);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    // What serde_json 1 with `preserve_order` prints.
    let wanted = "Some(7) true\ntrue\n{\"a\":{\"k\":[1,2.5],\"b\":null},\"c\":3}\n\
                  {\"a\":{\"k\":[1,2.5],\"b\":null},\"c\":3} {\n  \"k\": [\n    1,\n    2.5\n  ],\n  \"b\": null\n}\n\
                  Some(3.0) None\n34\n[1, 2]\n2\n2.5 null\n";
    assert_eq!(all.get(..wanted.len()), Some(wanted), "{all}");
}

fn manifest_with(dependencies: &str) -> String {
    format!("{}[dependencies]\n{dependencies}", MANIFEST.1)
}

#[test]
fn std_forms_that_shiba_names_otherwise() {
    same(
        r#"
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::process;
fn found(name: &str) -> Option<PathBuf> {
    (!name.is_empty()).then(|| PathBuf::from(name))
}
fn long(p: Option<&Path>) -> usize {
    p.map_or(0, |p| p.to_str().unwrap().len())
}
struct Log {
    dir: Option<PathBuf>,
}
impl Log {
    fn dir(&self) -> usize {
        long(self.dir.as_deref())
    }
}
struct Shown {
    dir: String,
}
fn run(words: &[&str]) -> String {
    let out = process::Command::new("echo").args(["-n", "x"]).args(words).output();
    String::from_utf8_lossy(&out.unwrap().stdout).into_owned()
}
#[inline]
/// The first.
#[must_use]
/// Of all.
fn size(r: &RangeInclusive<i32>) -> i32 {
    *r.end() - *r.start() + 1
}
fn main() {
    let words: Vec<String> = "a b".split(' ').map(str::to_string).collect();
    let same: u32 = process::id();
    println!("{} {}", same == std::process::id(), process::id() < 1);
    println!("{} {}", long(found("a/b").as_deref()), long(found("").as_deref()));
    let near = found("near/it");
    let here = (words.len() > 1).then(|| PathBuf::from("a/bcd")).filter(|p| !p.is_absolute());
    let made = (words.len() > 1).then(|| found("ab").unwrap());
    let shown = Shown { dir: "d".into() };
    println!("{} {} {}", long(near.as_deref()), long(here.as_deref()), shown.dir);
    println!("{} {}", long(made.as_deref()), Log { dir: near.clone() }.dir());
    println!("{}", run(&["y", "z"]));
    println!("{words:?} {:?} {}", Some("x").map(str::to_string), size(&(2..=5)));
}
"#,
    );
}

#[test]
fn thread_locals_and_fetch_update() {
    same_but(
        r#"
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicUsize, Ordering};
thread_local! {
    /// Calls on this thread.
    static CALLS: Cell<u32> = const { Cell::new(1) };
    static WORDS: RefCell<Vec<String>> = RefCell::new(vec!["a".to_string()])
}
struct Loud;
impl Drop for Loud {
    fn drop(&mut self) {
        println!("dropped");
    }
}
fn hold() {
    thread_local!(static LOUD: Loud = Loud);
    LOUD.with(|_| println!("held"));
}
fn add(word: &str) -> usize {
    CALLS.with(|c| c.set(c.get() + 1));
    WORDS.with(|w| {
        w.borrow_mut().push(word.to_string());
        w.borrow().len()
    })
}
fn main() {
    println!("{} {}", add("b"), add("c"));
    let other = std::thread::spawn(|| {
        hold();
        (add("d"), CALLS.get())
    });
    println!("{:?} {}", other.join().unwrap(), CALLS.get());
    let n = AtomicUsize::new(1);
    let mut step = || {
        n.fetch_update(Ordering::SeqCst, Ordering::Relaxed, |v| {
            (v < 2).then_some(v + 1)
        })
    };
    println!("{:?} {:?}", step(), step());
}
"#,
        &["src/main.rs:16 a `thread_local!` value of the main thread is not dropped"],
    );
}

#[test]
#[cfg(unix)]
fn foreign_functions_keep_their_symbols() {
    same(
        r#"
extern "C" {
    #[link_name = "getpid"]
    fn MyPid() -> i32;
    #[link_name = "abs"]
    fn plus(n: i32) -> i32;
    fn qsort(
        base: *mut i32,
        count: usize,
        size: usize,
        order: extern "C" fn(*const i32, *const i32) -> i32,
    );
}
extern "C" fn down(a: *const i32, b: *const i32) -> i32 {
    unsafe { *b - *a }
}
fn twice(f: extern "C" fn(*const i32, *const i32) -> i32) -> i32 {
    f(&1, &4) * 2
}
fn main() {
    println!("{} {}", unsafe { MyPid() } > 0, unsafe { plus(-3) });
    let mut list = [2, 9, 4];
    unsafe { qsort(list.as_mut_ptr(), 3, 4, down) };
    println!("{list:?} {}", twice(down));
    println!("{}", down as *const () as usize != 0);
}
"#,
    );
}

#[test]
fn a_private_foreign_function_hides_nothing() {
    same(
        r#"
mod m {
    extern "C" {
        /// Public.
        pub fn abs(x: i32) -> i32;
        // Of its own.
        fn labs(x: isize) -> isize;
        pub(crate) fn atoi(s: *const u8) -> i32;
    }
    pub fn own() -> isize {
        unsafe { labs(-5) }
    }
}
fn main() {
    let labs = |x: i64| x;
    {
        use m::*;
        println!("{} {}", labs(-4), own());
        unsafe { println!("{} {}", abs(-3), atoi(b"12\0".as_ptr())) };
    }
}
"#,
    );
}

#[test]
fn a_soa_derive_does_what_the_crate_does() {
    let source = r#"
mod particle {
    use soa_derive::StructOfArray;

    #[derive(Debug, Clone, PartialEq, StructOfArray)]
    #[soa_derive(Debug, PartialEq)]
    pub struct Particle {
        pub mass: f64,
        pub name: String,
    }
}
use particle::{Particle, ParticleRef, ParticleVec};

fn heavy(one: ParticleRef<'_>) -> bool {
    *one.mass > 2.0
}

fn main() {
    let mut all = ParticleVec::new();
    for (mass, name) in [(1.0, "H"), (16.0, "O"), (4.0, "He")] {
        all.push(Particle { mass, name: name.to_string() });
    }
    for mass in &mut all.mass {
        *mass *= 0.5;
    }
    for one in all.iter_mut() {
        one.name.push('.');
    }
    println!("{:?}", all.iter().filter(|one| heavy(*one)).map(|one| one.name.as_str()).collect::<Vec<_>>());
    println!("{:?} {:?}", all.swap_remove(0), all);
    println!("{:?}", all.get(1));
}
"#;
    let cargo = manifest_with("soa_derive = \"0.14\"\n");
    let dir = tree(&[("rs/Cargo.toml", &cargo), ("rs/src/main.rs", source)]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}\n{}", files["src/main.shiba"]);
    assert_eq!(data["packages"][0]["unmapped"], serde_json::json!([]));
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    // What soa_derive 0.14 prints.
    let wanted = r#"["O."]
Particle { mass: 0.5, name: "H." } ParticleVec { mass: [2.0, 8.0], name: ["He.", "O."] }
Some(ParticleRef { mass: 8.0, name: "O." })
"#;
    assert!(all.starts_with(wanted), "{all}");

    // A module that has the derive from its parent keeps it, and the crate is still to do.
    let dir = tree(&[
        ("rs/Cargo.toml", &cargo),
        (
            "rs/src/main.rs",
            "use soa_derive::StructOfArray;\nmod d;\nfn main() {}\n#[derive(StructOfArray)]\nstruct Q {\n    x: f32,\n}\n",
        ),
        (
            "rs/src/d.rs",
            "use super::*;\n#[derive(StructOfArray)]\npub struct P {\n    pub x: f32,\n}\n",
        ),
    ]);
    let (data, _) = import(&dir);
    assert_eq!(
        data["packages"][0]["unmapped"][0]["name"], "soa_derive",
        "{data:#}"
    );

    // What has no counterpart is said, and is an error.
    let zip = source.replace("    println!(\"{:?}\", all.get(1));", "    for (mass, _) in soa_derive::soa_zip!(&all, [mass, name]) {\n        println!(\"{mass}\");\n    }");
    let dir = tree(&[("rs/Cargo.toml", &cargo), ("rs/src/main.rs", &zip)]);
    let (data, _) = import(&dir);
    has(&findings(&data), "`soa_zip!` has no counterpart");
    assert_ne!(data["errors"], 0, "{data:#}");
}

/// What the crate does otherwise is written as it does it, or said.
#[test]
fn a_soa_vector_is_borrowed_by_into_iter() {
    let source = r#"
mod shapes;
use shapes::{P, PVec};
use shapes::PVec as All;

trait Room {
    fn capacity(&self) -> usize;
}

impl Room for All {
    fn capacity(&self) -> usize {
        self.n.len()
    }
}

struct Store {
    all: PVec,
}

impl Store {
    fn sum(self) -> i32 {
        self.all.into_iter().map(|p| *p.n).sum()
    }
}

fn fill() -> PVec {
    let mut all = PVec::new();
    for n in 0..4 {
        all.push(P { n });
    }
    all
}

fn main() {
    let all = fill();
    for p in all.into_iter() {
        print!("{} ", p.n);
    }
    println!("of {}", all.len());
    println!("{} {}", fill().into_iter().count(), Store { all }.sum());
    let both = vec![fill(), fill()];
    println!("{}", both.into_iter().map(|one| one.into_iter().map(|p| *p.n).sum::<i32>()).sum::<i32>());
    println!("{:?}", true.then(|| fill()).unwrap().into_iter().next().map(|p| *p.n));
}
"#;
    let shapes = r#"
use soa_derive::StructOfArray;

#[derive(StructOfArray)]
pub struct P {
    pub n: i32,
}

#[derive(Clone)]
pub struct Loud(pub i32);

impl Drop for Loud {
    fn drop(&mut self) {}
}

#[derive(Clone, StructOfArray)]
pub struct Name {
    pub text: String,
}

impl AsRef<str> for Name {
    fn as_ref(&self) -> &str {
        &self.text
    }
}

#[derive(StructOfArray)]
pub struct Row {
    pub loud: Loud,
}

pub fn copy(row: RowRef<'_>) -> usize {
    let _ = row.to_owned();
    vec![1, 2].into_iter().count()
}

pub fn perhaps(all: Vec<NameVec>) {
    for one in all {
        for name in one.into_iter() {
            println!("{}", name.text);
        }
    }
}
"#;
    let cargo = manifest_with("soa_derive = \"0.14\"\n");
    let dir = tree(&[
        ("rs/Cargo.toml", &cargo),
        ("rs/src/main.rs", source),
        ("rs/src/shapes.rs", shapes),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}\n{}", files["src/main.shiba"]);
    let said = findings(&data);
    has(&said, "`Row` does not derive `Clone`");
    has(&said, "a `RowVec` that is dropped");
    has(&said, "`PVec` a method of its own for each of `capacity()`");
    has(
        &said,
        "`soa_derive` gives `Name` a method of its own for each of `as_ref()`",
    );
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    // What soa_derive 0.14 prints.
    assert!(all.starts_with("0 1 2 3 of 4\n4 6\n12\nSome(0)\n"), "{all}");
}

#[test]
fn a_thiserror_derive_does_what_the_crate_does() {
    let source = r#"
use std::error::Error as _;
use thiserror::Error;

/// Why it failed.
#[derive(Debug, Error)]
enum Fail {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// Two fields.
    #[error("bad {code:>4} {why:?} {{}} {}", .why.len())]
    Bad { code: i32, why: String },
    #[error("{n}-{}\\u{{41}} \u{41}", .1, n = .0 + 1)]
    Pair(i32, String),
    #[error("{0}, {0:?}")]
    Twice(String),
    #[error("unit")]
    Unit,
    #[error(transparent)]
    Inner(#[from] Inner),
    #[error("boxed, {}", if *.deep { "deep" } else { "flat" })]
    Boxed {
        #[source]
        why: Box<Inner>,
        deep: bool,
    },
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("inner {code}")]
struct Inner {
    code: i32,
    hidden: bool,
}

#[derive(Debug, Error)]
#[error("outer")]
struct Outer {
    source: Inner,
}

#[derive(Debug, Error)]
#[error("at {}, {:?}", .0, .1)]
struct At<'a>(&'a str, Option<u8>);

fn read(path: &str) -> Result<String, Fail> {
    Ok(std::fs::read_to_string(path)?)
}

fn inner(hidden: bool) -> Result<(), Fail> {
    Err(Inner { code: 7, hidden })?;
    Ok(())
}

fn main() {
    let e = read("/no/such/file").unwrap_err();
    println!("{} {}", e.to_string().starts_with("io: "), e.source().is_some());
    let boxed = Box::new(Inner { code: 8, hidden: true });
    for e in [
        Fail::Bad { code: 3, why: "x".into() },
        Fail::Pair(1, "b".into()),
        Fail::Unit,
        Fail::Twice("t".into()),
        inner(false).unwrap_err(),
        Fail::Boxed { why: boxed, deep: true },
    ] {
        println!("{e} | {}", e.source().map_or(String::new(), |e| e.to_string()));
    }
    let outer = Outer { source: Inner { code: 9, hidden: false } };
    println!("{outer} | {}", outer.source().unwrap());
    println!("{}", At("here", Some(1)));
}
"#;
    let cargo = manifest_with("thiserror = \"2\"\n");
    let dir = tree(&[("rs/Cargo.toml", &cargo), ("rs/src/main.rs", source)]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}\n{}", files["src/main.shiba"]);
    assert_eq!(data["packages"][0]["unmapped"], serde_json::json!([]));
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    // What thiserror 2 prints.
    let wanted = r#"true true
bad    3 "x" {} 1 | 
2-b\u{41} A | 
unit | 
t, "t" | 
inner 7 | 
boxed, deep | inner 8
outer | inner 9
at here, Some(1)
"#;
    assert_eq!(all.get(..wanted.len()), Some(wanted), "{all}");
}

/// The lock is found through a local, a tuple field and an arm with an `if`.
#[test]
fn locks_behind_locals_are_results() {
    same(
        r#"
use std::sync::{Arc, Mutex, RwLock};
#[derive(Clone, Default)]
struct Cell(Arc<Mutex<Option<u8>>>);
trait OrErr<T> { fn or_err(self, m: &str) -> Result<T, String>; }
impl<T> OrErr<T> for Option<T> { fn or_err(self, m: &str) -> Result<T, String> { self.ok_or(m.to_string()) } }
struct S { idx: Arc<RwLock<Option<Vec<u8>>>>, e: Arc<Mutex<u8>> }
impl S { fn emb(&self) -> Option<Arc<Mutex<u8>>> { Some(self.e.clone()) } }
fn m(s: &S) -> Vec<u8> {
    match s.idx.read() {
        Ok(g) if g.as_ref().is_some_and(|i| !i.is_empty()) => {}
        _ => return Vec::new(),
    }
    let index = Arc::clone(&s.idx);
    let g = index.read().map_err(|_| "x".to_string()).unwrap();
    g.clone().unwrap_or_default()
}
fn n(s: &S) -> Result<u8, String> {
    let emb = s.emb().or_err("none")?;
    let g = emb.lock().map_err(|_| "x".to_string())?;
    Ok(*g)
}
fn main() {
    let cell = Cell::default();
    *cell.0.lock().unwrap() = Some(3);
    let w = cell.0.lock().ok().and_then(|g| g.clone());
    let index = 3;
    let s = S { idx: Arc::new(RwLock::new(Some(vec![1]))), e: Arc::new(Mutex::new(4)) };
    println!("{:?} {:?} {:?} {}", w, m(&s), n(&s), index);
}
"#,
    );
}

#[test]
fn ranges_in_get_and_the_number_of_cores() {
    same(
        r#"
use std::sync::RwLock;
struct S { idx: RwLock<Option<u8>>, n: u8 }
fn b(s: &S) -> u8 { match s.idx.read() { Ok(g) if g.is_some() => 2, _ => 1 } }
fn main() {
    let s = S { idx: RwLock::new(Some(3)), n: 1 };
    println!("{} {}", b(&s), s.n);
    let v = vec![1, 2, 3, 4];
    println!("{:?} {:?} {:?} {:?}", v.get(1..3), v.get(2..), v.get(3..9), v.get(..=1).map(|h| h.iter().sum::<i32>()));
    let mut w = [1u8, 2, 3];
    if let Some(x) = w.get_mut(1..) { x[0] = 9; }
    println!("{:?} {:?} {:?}", w, "héllo".get(1..3), "héllo".get(2..3));
    println!("{}", std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2) > 0);
    let mut t = "abc".to_string();
    if let Some(c) = t.get_mut(0..1) { c.make_ascii_uppercase(); }
    println!("{t} {:?}", v.get(1).copied());
    println!("{:?}", v.get(9..).unwrap_or_default().to_vec());
}
"#,
    );
}

#[test]
fn file_times_are_results() {
    same(
        r#"
use std::time::{Duration, SystemTime, UNIX_EPOCH};
fn age(path: &str) -> std::io::Result<Duration> {
    let m = std::fs::metadata(path)?;
    let when = m.modified()?;
    if let Ok(age) = when.elapsed() {
        return Ok(age);
    }
    Ok(Duration::ZERO)
}
fn main() {
    let exe = std::env::current_exe().unwrap();
    let exe = exe.to_str().unwrap();
    println!("{}", age(exe).unwrap().as_secs() < 86_400 * 365);
    println!("{}", age("/no/such/file").is_err());
    let m = std::fs::metadata(exe).unwrap();
    let old = m.modified().unwrap().elapsed().ok().map(|d| d.as_secs() < 1 << 40);
    println!("{old:?} {}", m.accessed().is_ok());
    println!("{}", m.created().is_ok() || m.created().is_err());
    let later = SystemTime::now() + Duration::from_secs(60);
    println!("{} {}", later.elapsed().is_err(), UNIX_EPOCH.duration_since(later).is_err());
    match later.duration_since(UNIX_EPOCH) {
        Ok(d) => println!("{}", d.as_secs() > 1_000_000),
        Err(_) => println!("before"),
    }
}
"#,
    );
}

#[test]
fn syntax_that_shiba_lacks_is_written_another_way() {
    same(
        r##"
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, Weak};
struct Node {
    parent: Mutex<Weak<Self>>,
    n: i32,
    #[cfg(not(windows))]
    u: i32,
}
enum Shape {
    Square { side: i32 },
    Point,
}
const RAW: &str = concat!(r"(a\d+)", "|b", r#"q"q"#, 3);
fn pair((a, b): (i32, i32), arg: i32) -> i32 {
    a + b + arg
}
fn later(f: impl Fn() -> i32 + Send + 'static) -> i32 {
    std::thread::spawn(move || f()).join().unwrap()
}
fn hello(out: &mut (impl Write + ?Sized)) {
    out.write_all(b"hi\n").unwrap();
}
fn grown(shape: Shape) -> i32 {
    match shape {
        Shape::Square { mut side } => {
            side += 1;
            side
        }
        Shape::Point => 0,
    }
}
#[cfg(windows)]
fn more(_: &Node) -> i32 {
    5
}
#[cfg(not(windows))]
fn more(node: &Node) -> i32 {
    node.u
}
fn main() {
    let node = Node {
        parent: Mutex::new(Weak::new()),
        n: 1,
        #[cfg(not(windows))]
        u: 5,
    };
    println!("{} {}", node.n + more(&node), node.parent.lock().unwrap().upgrade().is_none());
    println!("{RAW} {} {}", pair((1, 2), 3), grown(Shape::Square { side: 1 }) + grown(Shape::Point));
    println!("{}", later(|| 7));
    hello(&mut std::io::stdout());
    let out: &mut dyn Write = &mut std::io::stdout();
    hello(out);
    if let Ok(rest) = Path::new("/a/b").strip_prefix("/a") {
        println!("{}", rest.display());
    }
    let texts: Vec<String> = [1u16, 2].iter().map(u16::to_string).collect();
    println!("{texts:?}");
}
"##,
    );
}

/// Several crates at once: `rs_regex` uses shiba's own `regex`, whose name the
/// code gives the crate.
#[test]
#[cfg(unix)]
fn bundled_packages_do_what_their_crates_do() {
    let source = r#"
use anyhow::{anyhow, bail, ensure, Context, Result};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use std::io::Write;
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);
impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn small(n: i64) -> Result<i64> {
    ensure!(n != 3, "three: {n}");
    if n > 5 {
        bail!("{} is too much", n);
    }
    Ok(n)
}

fn stored(db: &Connection, name: &str) -> Result<Option<i64>> {
    let found = db
        .query_row("SELECT n FROM t WHERE name = ?1", params![name], |r| r.get(0))
        .optional()
        .context("reading")?;
    Ok(found)
}

fn main() -> Result<()> {
    let sink = Sink::default();
    let out = sink.clone();
    tracing_subscriber::fmt()
        .with_writer(move || out.clone())
        .with_ansi(false)
        .without_time()
        .init();
    println!("{:?} {}", small(2).ok(), small(3).unwrap_err());
    println!("{:#}", small(9).context("asked").unwrap_err());
    println!("{}", anyhow!("own {}", 1));

    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE t(name TEXT, n INTEGER)")?;
    for (name, n) in [("a", 1), ("b", 2)] {
        db.execute("INSERT INTO t VALUES (?1, ?2)", params![name, n])?;
    }
    println!("{:?} {:?}", stored(&db, "b")?, stored(&db, "c")?);

    let word = Regex::new(r"(\w+)=(\d+)")?;
    let all: Vec<String> = word
        .captures_iter("x=1, yy=22")
        .map(|c| format!("{}:{}", &c[2], &c[1]))
        .collect();
    println!("{all:?} {}", word.replace_all("x=1", "$2"));
    let ahead = fancy_regex::Regex::new(r"\d+(?=px)").unwrap();
    println!("{:?}", ahead.find("3em 14px").unwrap().map(|m| m.as_str()));
    let table: toml::Table = toml::from_str("[a]\nb = 4")?;
    println!("{}", table["a"]["b"]);
    println!("{}", unsafe { libc::getpid() } as u32 == std::process::id());

    let id = 7;
    info!(id, name = %"n", "started {}", 1);
    warn!(what = ?Some(1), "careful");
    print!("{}", String::from_utf8_lossy(&sink.0.lock().unwrap()));
    Ok(())
}
"#;
    let cargo = manifest_with(
        "anyhow = \"1\"\nfancy-regex = \"0.19\"\nlibc = \"0.2\"\nregex = \"1\"\nrusqlite = \"0.44\"\n\
         toml = \"1\"\ntracing = \"0.1\"\ntracing-subscriber = \"0.3\"\n",
    );
    let dir = tree(&[("rs/Cargo.toml", &cargo), ("rs/src/main.rs", source)]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}\n{}", files["src/main.shiba"]);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    // What the crates print.
    let wanted = r#"Some(2) three: 3
asked: 9 is too much
own 1
Some(2) None
["1:x", "22:yy"] 1
Some("14")
4
true
 INFO app: started 1 id=7 name=n
 WARN app: careful what=Some(1)
"#;
    assert_eq!(all.get(..wanted.len()), Some(wanted), "{all}");
}

/// `rs_*` packages stand in for crates without an entry in `deps.toml`.
#[test]
fn text_packages_do_what_their_crates_do() {
    let source = r#"
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, CONTROLS, NON_ALPHANUMERIC};
use pulldown_cmark::{html, Options, Parser};

const PATH: &AsciiSet = &CONTROLS.add(b' ').add(b'/').add(b'%');

fn main() {
    println!("{}", utf8_percent_encode("a b/ü%", PATH));
    let all: String = utf8_percent_encode("a-b", NON_ALPHANUMERIC).collect();
    println!("{all} {:?}", percent_decode_str("a%20b").decode_utf8().unwrap());
    println!("{}", percent_decode_str("%ff").decode_utf8().is_err());
    let mut out = String::new();
    let parser = Parser::new_ext("T\n=\n\n~~a~~ *b*", Options::ENABLE_STRIKETHROUGH);
    html::push_html(&mut out, parser);
    print!("{out}");
}
"#;
    let cargo = manifest_with("percent-encoding = \"2\"\npulldown-cmark = \"0.12\"\n");
    let dir = tree(&[("rs/Cargo.toml", &cargo), ("rs/src/main.rs", source)]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}\n{}", files["src/main.shiba"]);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    let wanted =
        "a%20b%2F%C3%BC%25\na%2Db \"a b\"\ntrue\n<h1>T</h1>\n<p><del>a</del> <em>b</em></p>\n";
    assert_eq!(all.get(..wanted.len()), Some(wanted), "{all}");
}

/// R34: a derive of the project's own is run only when asked for.
#[test]
fn derives_of_the_project_are_run_when_asked() {
    let package = |name: &str, rest: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{rest}")
    };
    let app = package(
        "app",
        "[dependencies]\nnamed-derive = { path = \"../named\" }\n",
    );
    let named = package("named-derive", "[lib]\nproc-macro = true\n");
    let main = r#"
use named_derive::Named;

/// A row.
#[derive(Debug, Named)]
#[named(table = "rows")]
struct Row {
    #[named(skip)]
    id: i64,
    title: String,
}

#[derive(Named)]
struct Tag { word: String }

mod old {
    #[derive(Default, named_derive::Named)]
    pub struct Broken { pub fails: i64 }
}

fn main() {
    let row = Row { id: 1, title: "a".to_string() };
    println!("{row:?} {} {} {}", row.id, Row::NAME, Tag::NAME);
    println!("{}", Tag { word: "w".to_string() }.word);
    println!("{}", old::Broken::default().fails);
}
"#;
    let lib = r#"
use proc_macro::{TokenStream, TokenTree};

#[proc_macro_derive(Named, attributes(named))]
pub fn named(input: TokenStream) -> TokenStream {
    let text = input.to_string();
    if text.contains("fails") { panic!("no name for this"); }
    let mut trees = input.into_iter();
    while let Some(tree) = trees.next() {
        if matches!(&tree, TokenTree::Ident(word) if word.to_string() == "struct") { break; }
    }
    let name = trees.next().unwrap().to_string();
    let helped = text.matches("named").count();
    format!("impl {name} {{ pub const NAME: &'static str = \"{name} {helped}\"; }}").parse().unwrap()
}
"#;
    let build = |main: &str| {
        tree(&[
            (
                "rs/Cargo.toml",
                "[workspace]\nmembers = [\"app\", \"named\"]\n",
            ),
            ("rs/app/Cargo.toml", &app),
            ("rs/app/src/main.rs", main),
            ("rs/named/Cargo.toml", &named),
            ("rs/named/src/lib.rs", lib),
        ])
    };
    let dir = build(main);
    let port = |args: &[&str], out: &str| {
        let args = [&["import", "--no-check"], args, &["rs", out]].concat();
        let (code, _, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{all}");
        std::fs::read_to_string(dir.path().join(out).join("PORT.md")).expect("read PORT.md")
    };
    let text = port(&[], "plain");
    assert!(text.contains("derive `Named` was not run"), "{text}");
    let text = port(&["--run-macros"], "partly");
    assert!(
        text.contains("it panicked: `cargo build`") && !text.contains("no name for this"),
        "{text}"
    );
    assert!(!dir.path().join("rs/target").exists());

    let dir = build(&main.replace(", named_derive::Named)", ")"));
    let (code, _, all) = shibac(dir.path(), &["import", "--run-macros", "rs", "out"]);
    assert_eq!(code, 0, "{all}");
    let text = std::fs::read_to_string(dir.path().join("out/PORT.md")).expect("read PORT.md");
    assert!(!text.contains("macro"), "{text}");
    let at = ["out", "out/app"].map(|at| dir.path().join(at));
    let at = at
        .iter()
        .find(|at| at.join("shiba.toml").exists())
        .expect("a package");
    let (code, _, all) = shibac(at, &["run"]);
    assert_eq!(code, 0, "{all}");
    let rust = "Row { id: 1, title: \"a\" } 1 Row 2 Tag 0\nw\n0\n";
    assert_eq!(all.get(..rust.len()), Some(rust), "{all}");
}

/// R48: `include!` of the project's own code, and of what its build script writes.
#[test]
fn included_code_is_pasted() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"1.2.3\"\nedition = \"2021\"\n\
             [features]\ndefault = [\"extra-one\"]\nextra-one = []\n",
        ),
        ("rs/words.txt", "one\ntwo\n"),
        (
            "rs/build.rs",
            r#"use std::{env, fs, path::Path};
fn main() {
    let out = env::var("OUT_DIR").unwrap();
    let words = fs::read_to_string("words.txt").unwrap();
    let mut text = String::from("/// Made.\npub static WORDS: &[&str] = &[\n");
    for word in words.lines() { text.push_str(&format!("    {word:?},\n")); }
    text.push_str("];\n");
    fs::write(Path::new(&out).join("words.rs"), text).unwrap();
    let on = env::var("CARGO_FEATURE_EXTRA_ONE").is_ok();
    let version = env::var("CARGO_PKG_VERSION_MINOR").unwrap();
    fs::write(Path::new(&out).join("value.rs"), format!("({on}, {version}) // end")).unwrap();
    fs::write(Path::new(&out).join("note.txt"), "a \"note\"\n").unwrap();
    fs::write("stray.txt", "").unwrap();
    fs::write(Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("src/stray.txt"), "").unwrap();
    println!("cargo:rerun-if-changed=words.txt");
}
"#,
        ),
        ("rs/src/more.in", "pub fn twice(n: i32) -> i32 { n * 2 }\n"),
        (
            "rs/src/main.rs",
            r#"mod made { include!(concat!(env!("OUT_DIR"), "/words.rs")); }
include!("more.in");
const NOTE: &str = include_str!(concat!(env!("OUT_DIR"), "/note.txt"));
fn main() {
    let value: (bool, i32) = include!(concat!(env!("OUT_DIR"), "/value.rs"));
    println!("{:?} {value:?} {} {NOTE:?}", made::WORDS, twice(4));
}
"#,
        ),
    ]);
    let port = |args: &[&str], out: &str| {
        let args = [&["import"], args, &["rs", out]].concat();
        let (code, _, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{all}");
        std::fs::read_to_string(dir.path().join(out).join("PORT.md")).expect("read PORT.md")
    };
    let text = port(&["--no-check"], "plain");
    assert!(
        text.contains("`words.rs` is written by `build.rs`"),
        "{text}"
    );
    let text = port(&["--run-macros"], "out");
    assert!(text.contains("this is what `build.rs` wrote"), "{text}");
    for stray in ["rs/stray.txt", "rs/src/stray.txt"] {
        assert!(!dir.path().join(stray).exists(), "{stray}");
    }
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}\n{text}");
    let rust = "[\"one\", \"two\"] (true, 2) 8 \"a \\\"note\\\"\\n\"\n";
    assert_eq!(all.get(..rust.len()), Some(rust), "{all}");
}

/// R48: the attributes of an `include!`, the paths in what it includes, and lines after it.
#[test]
fn included_code_means_the_same_here() {
    let main = r#"struct Plain;
#[cfg(target_os = "none")]
include!("other.in");
include!("gen/more.in");
fn main() {
    println!("{}", line!());
    drop(Plain);
    println!("{TEXT} {} {} {} {}", deep::name(), low::name(), side(), here());
    println!("{}", include!("gen/value.in"));
}
"#;
    same_files(
        &[
            ("rs/src/main.rs", main),
            (
                "rs/src/other.in",
                "fn extra() {}\nimpl Drop for Plain {\n    fn drop(&mut self) { println!(\"gone\"); }\n}\n",
            ),
            (
                "rs/src/gen/more.in",
                "const TEXT: &str = include_str!(\"x.txt\");\nmod deep;\n#[path = \"far/low.rs\"]\nmod low;\ninclude!(\"far/again.in\");\n\nfn here() -> u32 { line!() }\n",
            ),
            ("rs/src/gen/value.in", "include_str!(\"x.txt\").len()"),
            ("rs/src/gen/x.txt", "right"),
            ("rs/src/x.txt", "wrong!"),
            ("rs/src/gen/deep.rs", "pub fn name() -> &'static str { \"deep\" }\n"),
            ("rs/src/gen/far/low.rs", "pub fn name() -> &'static str { \"low\" }\n"),
            (
                "rs/src/gen/far/again.in",
                "fn side() -> &'static str { include_str!(\"../x.txt\") }\n",
            ),
        ],
        &["main.rs:6 `line!()` is the number that it was in Rust"],
    );
}

/// R48: a file's modules are beside it in Rust, and not where a `#[path]` would look.
#[test]
fn an_included_module_with_modules_of_its_own_is_left() {
    let dir = tree(&[
        MANIFEST,
        (
            "rs/src/main.rs",
            "include!(\"gen/more.in\");\nfn main() { x::y::f(); }\n",
        ),
        ("rs/src/gen/more.in", "mod x;\n"),
        ("rs/src/gen/x.rs", "pub mod y;\n"),
        ("rs/src/gen/x/y.rs", "pub fn f() { println!(\"right\"); }\n"),
        ("rs/src/gen/y.rs", "pub fn f() { println!(\"wrong\"); }\n"),
    ]);
    let (data, files) = import(&dir);
    has(
        &findings(&data),
        "main.rs:1 what this includes has a module whose own modules",
    );
    assert!(!files["src/main.shiba"].contains("mod x"));
}

/// R48: files that include themselves, or each other very often, end.
#[test]
fn includes_without_end_are_left() {
    let mut wide = vec![
        MANIFEST,
        (
            "rs/src/main.rs",
            "include!(\"0.in\");\ninclude!(\"wide0.in\");\nfn main() {}\n",
        ),
        (
            "rs/src/0.in",
            "include!(\"0.in\");\ninclude!(\"0.in\");\nfn zero() {}\n",
        ),
    ];
    let names: Vec<(String, String)> = (0..14)
        .map(|n| {
            let next = format!("include!(\"wide{}.in\");\n", n + 1);
            (format!("rs/src/wide{n}.in"), next.repeat(2))
        })
        .collect();
    wide.extend(
        names
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str())),
    );
    wide.push(("rs/src/wide14.in", "struct Many;\n"));
    let dir = tree(&wide);
    let (code, _, all) = shibac(dir.path(), &["import", "--no-check", "rs", "out"]);
    assert_eq!(code, 0, "{all}");
    let read = |name: &str| std::fs::read_to_string(dir.path().join("out").join(name)).expect(name);
    let (text, port) = (read("src/main.shiba"), read("PORT.md"));
    assert_eq!(text.matches("fn zero").count(), 1);
    assert!(text.lines().count() < 3000, "{}", text.lines().count());
    assert!(port.contains("is a file that this is in"), "{port}");
    assert!(port.contains("too much code is included here"), "{port}");
}

/// R48: a build script runs in a copy; what it writes names the project itself, or is left.
#[test]
fn a_build_script_in_a_copy_names_the_project() {
    let script = r#"use std::{env, fs, path::Path};
fn main() {
    let out = env::var("OUT_DIR").unwrap();
    let own = env::var("CARGO_MANIFEST_DIR").unwrap();
    let real = fs::canonicalize(&own).unwrap();
    let text = format!("pub const A: &str = {:?};\npub const B: &str = {:?};\n", own + "/assets", real);
    fs::write(Path::new(&out).join("paths.rs"), text).unwrap();
    fs::write(Path::new(&out).join("gone.rs"), format!("pub const C: &str = {out:?};\n")).unwrap();
}
"#;
    let dir = tree(&[
        MANIFEST,
        ("rs/.git/HEAD", "ref: refs/heads/main\n"),
        ("rs/build.rs", script),
        (
            "rs/src/main.rs",
            "include!(concat!(env!(\"OUT_DIR\"), \"/paths.rs\"));\n\
             include!(concat!(env!(\"OUT_DIR\"), \"/gone.rs\"));\nfn main() { println!(\"{A} {B}\"); }\n",
        ),
    ]);
    let port = |out: &str| {
        let (code, _, all) = shibac(
            dir.path(),
            &["import", "--no-check", "--run-macros", "rs", out],
        );
        assert_eq!(code, 0, "{all}");
        let read =
            |name: &str| std::fs::read_to_string(dir.path().join(out).join(name)).expect(name);
        (read("src/main.shiba"), read("PORT.md"))
    };
    let (text, said) = port("out");
    // What the script's own `canonicalize` gives, on Windows with `\\?\`.
    let whole = dir.path().join("rs").canonicalize().expect("rs");
    let whole = whole.to_string_lossy();
    let real = whole.replace(r"\\?\", "");
    assert!(
        text.contains(&format!("{:?}", format!("{real}/assets"))),
        "{text}"
    );
    assert!(text.contains(&format!("{whole:?}")), "{text}");
    assert!(!text.contains("shibac-build-"), "{text}");
    assert!(
        said.contains("writes in `gone.rs` the path of a directory"),
        "{said}"
    );
    assert!(said.contains("without `.git`, `target`"), "{said}");

    // Too big to copy; the file takes no room.
    let big = std::fs::File::create(dir.path().join("rs/big.bin")).expect("big.bin");
    big.set_len((4 << 30) + 1).expect("set_len");
    let (_, said) = port("big");
    assert!(said.contains("the project is too big to copy"), "{said}");
}

/// R48: code outside the project is not pasted, and the report says what would.
#[test]
fn an_include_outside_the_project_is_named() {
    let dir = tree(&[
        MANIFEST,
        (
            "rs/src/main.rs",
            "include!(\"../../far away/a.in\");\nfn main() {}\n",
        ),
        ("far away/a.in", "fn a() {}\n"),
    ]);
    let found = findings(&import(&dir).0);
    let far = dir.path().join("far away").canonicalize().expect("far");
    let far = far.display().to_string().replace(r"\\?\", "");
    let quoted = shiba_rsimport::Argument::new(&far).expect("argument");
    has(&found, &format!("`--with {quoted}` lets it be read"));
    let args = ["import", "--no-check", "--with", &far, "rs", "with"];
    let (code, _, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let text = std::fs::read_to_string(dir.path().join("with/src/main.shiba")).expect("read");
    assert!(text.contains("fn a()"), "{text}");
}

/// R49: the new name of `r#async` is a free one.
#[test]
fn a_variable_called_async_gets_a_free_name() {
    same(
        r#"
fn main() {
    let async_ = 1;
    let r#async = 2;
    println!("{} {}", async_, r#async);
    println!("{async_}");
    println!("{async} {{async}} {async:>3} {}", "{async}");
    assert!(r#async == 2, "{async}");
    assert_eq!(r#async, 2, "{async}");
}
"#,
    );
}

/// R49.
#[test]
fn lists_with_a_cfg_and_guards_with_a_let_mean_the_same() {
    same(
        r#"
const NAMES: &[(&str, i32)] = &[
    ("a", 1),
    #[cfg(target_os = "none")]
    ("b", 2),
    ("c", 3),
];
struct Loud(i32);
impl Drop for Loud { fn drop(&mut self) { print!("drop {} ", self.0); } }
fn look(n: i32) -> Option<String> { if n > 2 { Some(format!("<{n}>")) } else { None } }
fn loud(n: i32) -> Result<Loud, Loud> { if n % 2 == 0 { Ok(Loud(n)) } else { Err(Loud(-n)) } }
fn name(n: i32) -> String {
    match n {
        1 => "one".to_string(),
        m if let Some(text) = look(m) => text,
        2 => "two".to_string(),
        _ => "none".to_string(),
    }
}
fn main() {
    let list = vec![1, #[cfg(not(target_os = "none"))] 2, 3];
    let r#async = NAMES.len();
    println!("{list:?} {:?} {}", NAMES, r#async);
    for n in
        0..4
    {
        println!("{}", name(n));
        match
            n {
            1 => {}
            m if let Ok(it) = loud(m) => println!("ok {}", it.0),
            _ => println!("other"),
        }
    }
    let at = std::env::temp_dir().join("at");
    println!("{}", at.ends_with("at"));
}
"#,
    );
}

/// R50.
#[test]
fn views_of_paths_and_names_mean_the_same() {
    same(
        r#"
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
fn root_of(p: &Path) -> Option<PathBuf> { p.parent().map(Path::to_path_buf) }
fn known(map: &BTreeMap<PathBuf, i32>, set: &BTreeSet<PathBuf>, p: &Path) -> (Option<i32>, bool) {
    (map.get(p).copied(), set.contains(p))
}
fn same_root(a: &Path, b: &Path) -> bool {
    let Some(home) = root_of(a) else { return false };
    root_of(b).as_deref() == Some(&*home)
}
fn joined(home: &Option<OsString>) -> Option<PathBuf> {
    match home {
        Some(h) if !h.is_empty() => Some(Path::new(h).join("x")),
        _ => None,
    }
}
fn name_of(program: &OsStr) -> bool {
    let p = Path::new(program);
    p.is_absolute() && p.starts_with("/usr")
}
fn below(p: &Path, a: &Path, b: &Path) -> String {
    let rest = p.strip_prefix(a).or_else(|_| p.strip_prefix(b));
    rest.map(|r| r.display().to_string()).unwrap_or_else(|_| "none".to_string())
}
fn lens(all: &[&OsStr]) -> usize { all.iter().map(|one| one.len()).sum() }
fn bump(mut n: Option<&mut Vec<i32>>) -> usize {
    if let Some(all) = n.as_deref_mut() { all.push(1); }
    n.map(|all| all.len()).unwrap_or(0)
}
fn main() {
    let mut map = BTreeMap::new();
    map.insert(PathBuf::from("/a/b"), 7);
    let set: BTreeSet<PathBuf> = map.keys().cloned().collect();
    println!("{:?} {:?}", known(&map, &set, Path::new("/a/b")), known(&map, &set, Path::new("c")));
    println!("{}", same_root(Path::new("/a/b"), Path::new("/a/c")));
    println!("{:?} {:?}", joined(&Some(OsString::from("h"))), joined(&None));
    println!("{}", name_of(OsStr::new("/usr/bin/env")));
    println!("{}", below(Path::new("/a/b/c"), Path::new("/z"), Path::new("/a")));
    println!("{}", below(Path::new("/a/b/c"), Path::new("/z"), Path::new("/y")));
    let p = PathBuf::from("dir/file");
    println!("{}", lens(&["-v".as_ref(), "error".as_ref(), p.as_os_str()]));
    let texts = vec!["a".to_string(), "bc".to_string()];
    let paths: Vec<&Path> = texts.iter().map(Path::new).collect();
    let names: Vec<&OsStr> = ["x", "yz"].iter().map(OsStr::new).collect();
    println!("{} {}", paths.len(), lens(&names));
    let canon = Path::new("/").canonicalize();
    let shown = canon.as_deref().unwrap_or(Path::new("no")).display().to_string();
    // On Windows it names the drive that the program was started on.
    println!("{}", shown.ends_with("/") || shown.ends_with("\\"));
    let mut list = vec![0];
    println!("{} {list:?}", bump(Some(&mut list)));
}
"#,
    );
}

/// R49 and R50: values thrown away at the end of a block, names inference needs, lengths, a
/// panic's payload, and names of files as text.
#[test]
fn what_inference_needs_told_means_the_same() {
    same_but(
        r#"
use std::any::Any;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
#[derive(Debug, Clone, Copy)]
enum Pass { Keys, Commas, Quotes }
impl Pass { const ALL: [Pass; 3] = [Pass::Keys, Pass::Commas, Pass::Quotes]; }
struct Counts { all: [u32; Pass::ALL.len()] }
fn total(all: [u32; Pass::ALL.len()]) -> u32 { all.iter().sum() }
const LETTERS: &[u8; 4] = b"abcd";
fn drop_two(v: &mut Vec<i32>) {
    let mut cut = |all: &mut Vec<i32>| {
        if let Some(at) = all.iter().rposition(|n| *n == 2) {
            all.remove(at);
        }
    };
    cut(v);
}
fn trim(log: &Mutex<Vec<i32>>) {
    {
        let mut log = log.lock().unwrap();
        log.push(9);
        let over = log.len().saturating_sub(2);
        log.drain(..over);
    }
}
fn lines(text: &str, crlf: bool) -> Cow<'_, str> {
    let new = if crlf { Cow::Owned(text.replace("\n", "\r\n")) } else { Cow::Borrowed(text) };
    new
}
fn note(on: bool) -> Option<Cow<'static, str>> { on.then(|| Cow::Owned(format!("on {}", 1))) }
fn shout(why: Option<&str>, end: &str) -> Option<String> {
    let louder = |text: &str| format!("{text}{end}");
    let made = why.map(louder);
    made.as_deref().map(str::to_uppercase)
}
fn text_of(payload: &Box<dyn Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&'static str>() { return text.to_string(); }
    if let Some(text) = payload.downcast_ref::<String>() { return text.clone(); }
    "?".to_string()
}
fn in_deps(p: &Path) -> bool { p.parent().map(|d| d.file_name() == Some(OsStr::new("deps"))).unwrap_or(false) }
fn parts(p: &Path) -> Vec<OsString> {
    let mut all: Vec<&OsStr> = Vec::new();
    for part in p.components() {
        match part {
            Component::Normal(name) => all.push(name),
            _ => {}
        }
    }
    all.iter().map(|name| name.to_os_string()).collect()
}
fn wide(name: impl AsRef<OsStr>) -> usize { name.as_ref().len() }
fn seen(last: &Mutex<Option<(u8, BTreeSet<PathBuf>)>>, p: &Path) -> bool {
    let last = last.lock().unwrap();
    matches!(&*last, Some((n, all)) if *n == 1 && all.contains(p))
}
fn below(home: Option<PathBuf>, p: &Path, a: &Path) -> PathBuf {
    match (p.strip_prefix(a), home) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => p.to_path_buf(),
    }
}
fn cached(all: &BTreeMap<PathBuf, i32>, p: &Path) -> Option<i32> {
    let start = if p.ends_with("x") { p.parent()? } else { p };
    all.get(start).copied()
}
fn main() {
    let mut v = vec![1, 2, 3];
    drop_two(&mut v);
    let log = Mutex::new(v);
    trim(&log);
    println!("{:?}", log.lock().unwrap());
    let counts = Counts { all: [1; Pass::ALL.len()] };
    println!("{} {}", total(counts.all), LETTERS.len());
    println!("{:?} {:?} {:?}", lines("a\nb", true), lines("a\nb", false), note(true));
    println!("{:?}", shout(Some("a"), "!"));
    let caught = std::panic::catch_unwind(|| { let v: Vec<i32> = Vec::new(); if v.is_empty() { panic!("no {}", 1) } });
    if let Err(payload) = caught { println!("{}", text_of(&payload)); }
    println!("{} {}", in_deps(Path::new("/a/deps/b")), in_deps(Path::new("/a/b")));
    println!("{:?} {} {}", parts(Path::new("/a/b")), wide("abc"), wide(OsString::from("ab")));
    let last = Mutex::new(Some((1, BTreeSet::from([PathBuf::from("/a")]))));
    println!("{} {}", seen(&last, Path::new("/a")), seen(&last, Path::new("/b")));
    println!("{}", below(Some("/h".into()), Path::new("/a/b"), Path::new("/a")).display());
    let all = BTreeMap::from([(PathBuf::from("/a"), 5)]);
    println!("{:?} {:?}", cached(&all, Path::new("/a/x")), cached(&all, Path::new("/c")));
    std::env::set_var("SOME_DIR_OF_MINE", "/tmp/of");
    let mine = std::env::var_os("SOME_DIR_OF_MINE").map(|dir| Path::new(&dir).join("x"));
    println!("{mine:?}");
}
"#,
        &["`catch_unwind` catches only with"],
    );
}

/// R33: labelled blocks and what else has another spelling.
#[test]
fn forms_with_another_spelling_mean_the_same() {
    same(
        r#"
mod a { pub fn one() -> i32 { 1 } pub mod b { pub fn two() -> i32 { 2 } } }
use {a::one, a::b::two};
struct Loud(i32);
impl Drop for Loud { fn drop(&mut self) { print!("drop {} ", self.0); } }
fn early(n: i32) -> i32 {
    let _outer = Loud(n);
    let got = 'found: {
        let _inner = Loud(-n);
        if n == 1 { break 'found 10; }
        if n == 2 { return 20; }
        n * 100
    };
    got + 1
}
fn rounds() {
    let mut seen = 0;
    'all: for i in 0..6 {
        'step: {
            if i == 1 { continue 'all; }
            if i == 4 { break 'all; }
            for j in 0..3 { if j == 1 { break; } if i == 3 { break 'step; } }
            seen += i;
        }
        seen += 100;
    }
    println!("{seen}");
}
fn main() {
    println!("{} {} {}", early(1), early(2), early(3));
    rounds();
    let parts: Vec<Vec<i32>> = [1, 2, 3].chunks(2).map(<[_]>::to_vec).collect();
    println!("{parts:?} {} {}", one(), two());
    if one() == 1 { println!("a") } println!("b");
}
"#,
    );
}

/// R35.
#[test]
fn bounds_without_for_and_unpin_mean_the_same() {
    same(
        r#"
struct Holder<'a> { text: &'a str }
fn call<F>(f: F) -> usize where F: for<'a> Fn(&'a str) -> &'a str { f("abc").len() }
fn boxed(f: Box<dyn for<'a> Fn(&'a str) -> &'a str + Unpin>) -> usize { f("abc").len() }
fn given(f: impl for<'a> Fn(&'a str) -> &'a str) -> usize { f("abc").len() }
fn before<F>(f: F) -> usize where for<'a> F: Fn(Holder<'a>) -> usize + Unpin { f(Holder { text: "abcd" }) }
fn pointer(f: for<'a> fn(&'a str, &str) -> &'a str) -> usize { f("abc", "").len() }
fn own<T: Unpin>(t: T) -> T { t }
fn first<'a>(s: &'a str, _: &str) -> &'a str { &s[1..] }
fn main() {
    println!("{} {}", call(|s| &s[1..]), boxed(Box::new(|s| &s[1..])));
    println!("{} {}", given(|s| &s[2..]), before(|h| h.text.len()));
    println!("{} {}", pointer(first), own(3));
}
"#,
    );
}

/// `md-5` is `md5` in the code, `uuid` gets another name, and macros and derives are
/// written out.
#[test]
fn hashes_ids_and_guards_do_what_their_crates_do() {
    let source = r#"
use md5::{Digest, Md5};
use scopeguard::{defer, guard, ScopeGuard};
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

#[derive(serde::Serialize, serde::Deserialize, Debug)]
struct Row {
    id: Uuid,
    #[serde(with = "hex")]
    key: Vec<u8>,
    #[serde(with = "uuid::serde::simple")]
    short: Uuid,
}

#[derive(Clone, Debug, Zeroize, ZeroizeOnDrop)]
struct Secret {
    key: [u8; 4],
    text: String,
    #[zeroize(skip)]
    name: &'static str,
}

#[derive(Debug, Zeroize)]
enum Kind {
    A(u32, #[zeroize(skip)] u32),
    B { x: u8 },
}

fn main() {
    defer! {
        println!("last");
    }
    defer!(println!("before it"));
    let kept = guard(5, |_| println!("never"));
    println!("{}", ScopeGuard::into_inner(kept));
    println!("{}", hex::encode(Md5::digest(b"abc")));
    let id = Uuid::new_v5(&Uuid::NAMESPACE_URL, b"a");
    let text = serde_json::to_string(&Row { id, key: vec![1, 255], short: id }).unwrap();
    println!("{} {:?}", text, serde_json::from_str::<Row>(&text).unwrap());
    let mut secret = Secret { key: [1; 4], text: "abc".to_string(), name: "n" };
    secret.zeroize();
    println!("{:?}", secret);
    let mut kinds = [Kind::A(4, 5), Kind::B { x: 3 }];
    for kind in kinds.iter_mut() {
        kind.zeroize();
    }
    println!("{:?} {:?}", kinds, Zeroizing::new(vec![1u8]));
}
"#;
    let cargo = manifest_with(
        "hex = { version = \"0.4\", features = [\"serde\"] }\nmd-5 = \"0.10\"\nscopeguard = \"1\"\n\
         serde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\n\
         uuid = { version = \"1\", features = [\"serde\", \"v5\"] }\n\
         zeroize = { version = \"1\", features = [\"derive\"] }\n",
    );
    let dir = tree(&[("rs/Cargo.toml", &cargo), ("rs/src/main.rs", source)]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}\n{}", files["src/main.shiba"]);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    // What the crates print.
    let wanted = r#"5
900150983cd24fb0d6963f7d28e17f72
{"id":"e1407479-3136-56c0-9908-bb02fb0339e2","key":"01ff","short":"e1407479313656c09908bb02fb0339e2"} Row { id: e1407479-3136-56c0-9908-bb02fb0339e2, key: [1, 255], short: e1407479-3136-56c0-9908-bb02fb0339e2 }
Secret { key: [0, 0, 0, 0], text: "", name: "n" }
[A(0, 5), B { x: 0 }] Zeroizing { .. }
before it
last
"#;
    assert_eq!(all.get(..wanted.len()), Some(wanted), "{all}");
}

/// `md-5` as an optional dependency, `hex` in an attribute only, a `_guard` of the program's own,
/// and a field that only wipes itself.
#[test]
fn small_crates_in_less_usual_forms() {
    let source = r#"
#[macro_use]
extern crate scopeguard;
use zeroize::*;

const ID: uuid::Uuid = uuid::Uuid::from_u128(0x67e5504410b1426f9247bb680e5fe0c8);

#[derive(serde::Serialize)]
struct Row {
    #[serde(with = "hex::serde")]
    key: Vec<u8>,
}

struct Lock(&'static str);

impl Drop for Lock {
    fn drop(&mut self) {
        println!("unlock {}", self.0);
    }
}

#[derive(ZeroizeOnDrop)]
struct Inner {
    key: Box<[u8]>,
}

#[derive(ZeroizeOnDrop)]
struct Outer {
    inner: Inner,
    n: u32,
}

#[cfg(feature = "md-5")]
fn sum() -> usize {
    use md5::Digest;
    md5::Md5::digest(b"abc").len()
}

#[cfg(not(feature = "md-5"))]
fn sum() -> usize {
    0
}

fn main() {
    let _guard = Lock("a");
    defer! {
        println!("deferred");
    }
    drop(_guard);
    println!("{} {}", sum(), ID);
    println!("{}", serde_json::to_string(&Row { key: vec![1, 255] }).unwrap());
    let outer = Outer { inner: Inner { key: vec![1].into() }, n: 1 };
    println!("{} {}", outer.inner.key.len(), outer.n);
}
"#;
    let cargo = manifest_with(
        "hex = { version = \"0.4\", features = [\"serde\"] }\n\
         md-5 = { version = \"0.10\", optional = true }\nscopeguard = \"1\"\n\
         serde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\nuuid = \"1\"\n\
         zeroize = { version = \"1\", features = [\"derive\"] }\n\
         [features]\ndefault = [\"sums\"]\nsums = [\"md-5\"]\n",
    );
    let dir = tree(&[("rs/Cargo.toml", &cargo), ("rs/src/main.rs", source)]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}\n{}", files["src/main.shiba"]);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    let wanted =
        "unlock a\n16 67e55044-10b1-426f-9247-bb680e5fe0c8\n{\"key\":\"01ff\"}\n1 1\ndeferred\n";
    assert_eq!(all.get(..wanted.len()), Some(wanted), "{all}");
}

/// Zones have other names in shiba, and `with` names a module of the package.
#[test]
#[cfg(unix)]
fn dates_zones_and_decimals_do_what_their_crates_do() {
    let source = r#"
use chrono::{DateTime, TimeZone, Utc};
use chrono_tz::America::New_York;
use chrono_tz::Europe;
use chrono_tz::{Tz, UTC};

const HOME: Tz = chrono_tz::Asia::Tokyo;

fn name(tz: Tz) -> &'static str {
    match tz {
        Tz::Europe__Berlin => "berlin",
        chrono_tz::US::Pacific => "pacific",
        _ => tz.name(),
    }
}

mod inner {
    use chrono_tz::{America, Tz};
    pub fn zones() -> Vec<Tz> {
        vec![America::Argentina::Buenos_Aires, America::New_York, Tz::America__PortauPrince, Tz::EST5EDT, chrono_tz::GBEire]
    }
    pub fn read(name: &str) -> Option<Tz> {
        use std::str::FromStr;
        Tz::from_str(name).ok()
    }
}

#[derive(serde::Serialize, serde::Deserialize, Debug)]
struct Row {
    #[serde(with = "chrono::serde::ts_seconds")]
    at: DateTime<Utc>,
    #[serde(default, with = "chrono::serde::ts_milliseconds_option")]
    end: Option<DateTime<Utc>>,
    #[serde(with = "rust_decimal::serde::str")]
    price: rust_decimal::Decimal,
    zone: Tz,
}

/// `Tz` is a type of any zone here, and that of `chrono-tz` elsewhere.
fn day<Tz: TimeZone>(t: &DateTime<Tz>) -> String {
    t.date_naive().to_string()
}

/// Named as the zones that `main` has.
#[derive(serde::Serialize, serde::Deserialize, Debug)]
enum City {
    London,
    Rome,
}

fn main() {
    use chrono_tz::Europe::London;
    let cities: Vec<City> = serde_json::from_str("[\"London\",\"Rome\"]").unwrap();
    println!("{} {:?} {}", serde_json::to_string(&cities).unwrap(), City::London, London);
    println!("{:?} {:?}", inner::zones(), inner::read("Asia/Tokyo"));
    let row = Row { at: Utc.timestamp_opt(5, 0).unwrap(), end: None, price: rust_decimal::Decimal::new(150, 2), zone: Europe::Berlin };
    let text = serde_json::to_string(&row).unwrap();
    println!("{} {:?}", text, serde_json::from_str::<Row>(&text).unwrap());
    let t = Utc.with_ymd_and_hms(2024, 7, 1, 12, 0, 0).unwrap();
    let b: DateTime<Tz> = t.with_timezone(&New_York);
    println!("{} {}", b, t.with_timezone(&Europe::Berlin));
    println!("{} {} {}", name(Europe::Berlin), name(HOME), name(UTC));
    println!("{}", t.with_timezone(&chrono_tz::Etc::GMTPlus5));
    println!("{}", t.with_timezone(&Tz::Asia__Kolkata));
    println!("{}", day(&t.with_timezone(&Tz::Pacific__Auckland)));
}
"#;
    let cargo = manifest_with(
        "chrono = { version = \"0.4\", features = [\"serde\"] }\n\
         chrono-tz = { version = \"0.10\", features = [\"serde\"] }\n\
         rust_decimal = { version = \"1\", features = [\"serde-with-str\"] }\n\
         serde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\n",
    );
    let dir = tree(&[("rs/Cargo.toml", &cargo), ("rs/src/main.rs", source)]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}\n{}", files["src/main.shiba"]);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    // What the crates print.
    let wanted = r#"["London","Rome"] London Europe/London
[America/Argentina/Buenos_Aires, America/New_York, America/Port-au-Prince, EST5EDT, GB-Eire] Some(Asia/Tokyo)
{"at":5,"end":null,"price":"1.50","zone":"Europe/Berlin"} Row { at: 1970-01-01T00:00:05Z, end: None, price: 1.50, zone: Europe/Berlin }
2024-07-01 08:00:00 EDT 2024-07-01 14:00:00 CEST
berlin Asia/Tokyo UTC
2024-07-01 07:00:00 -05
2024-07-01 17:30:00 IST
2024-07-02
"#;
    assert_eq!(all.get(..wanted.len()), Some(wanted), "{all}");
}

/// What Cargo gives for the same two runs.
#[test]
fn features_reach_the_packages_they_name() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            r#"[workspace]
members = ["app", "low", "mid-lib"]
resolver = "2"
"#,
        ),
        (
            "rs/low/Cargo.toml",
            r#"[package]
name = "low"
version = "0.1.0"
edition = "2021"
[features]
default = ["loud"]
loud = []
blue = []
red = []
"#,
        ),
        (
            "rs/low/src/lib.rs",
            r#"pub fn says() -> String {
    let mut out = String::new();
    #[cfg(feature = "loud")]
    out.push_str("loud ");
    #[cfg(feature = "blue")]
    out.push_str("blue ");
    #[cfg(feature = "red")]
    out.push_str("red ");
    out
}
"#,
        ),
        (
            "rs/mid-lib/Cargo.toml",
            r#"[package]
name = "mid-lib"
version = "0.1.0"
edition = "2021"
[dependencies]
low = { path = "../low", default-features = false, optional = true }
[features]
default = ["low", "low/blue"]
crimson = ["low?/red"]
"#,
        ),
        (
            "rs/mid-lib/src/lib.rs",
            r#"pub fn says() -> String { format!("mid {}", low::says()) }
"#,
        ),
        (
            "rs/app/Cargo.toml",
            r#"[package]
name = "app"
version = "0.1.0"
edition = "2021"
[dependencies]
mid-lib = { path = "../mid-lib" }
[features]
default = ["warm"]
warm = ["mid-lib/crimson"]
cold = []
"#,
        ),
        (
            "rs/app/src/lib.rs",
            r#"pub fn warm() -> bool { cfg!(feature = "warm") }
"#,
        ),
        (
            "rs/app/src/main.rs",
            r#"fn main() { println!("{} {} {}", mid_lib::says(), app::warm(), cfg!(feature = "cold")); }
"#,
        ),
    ]);
    import(&dir);
    let app = dir.path().join("out/app-bin");
    for (args, wanted) in [
        (&["run"][..], "mid blue red  true false\n"),
        (
            &["run", "--no-default-features", "--features", "cold"],
            "mid blue  false true\n",
        ),
    ] {
        let (code, _, all) = shibac(&app, args);
        assert_eq!(code, 0, "{all}");
        assert!(all.starts_with(wanted), "{all}");
    }
}

/// Optional dependencies stay optional: a member, a crate with a bundled package, one with
/// none, a program and a test that need one. What Cargo gives for the same runs.
#[test]
fn optional_dependencies_stay_features() {
    let head = "version = \"0.1.0\"\nedition = \"2021\"\n";
    let app = format!(
        r#"[package]
name = "app"
{head}[dependencies]
tool = {{ path = "../tool", optional = true }}
net-lib = {{ path = "../net-lib", optional = true }}
hex = {{ version = "0.4", optional = true }}
nobody-has-this = {{ version = "1", optional = true }}
[features]
default = ["hexes"]
hexes = ["dep:hex"]
loud = ["tool/loud"]
soft = ["tool?/loud"]
model = ["dep:nobody-has-this", "tool"]
[[bin]]
name = "cli"
required-features = ["tool"]
[[test]]
name = "gated"
required-features = ["net-lib"]
"#
    );
    let tool = format!("[package]\nname = \"tool\"\n{head}[features]\nloud = []\n");
    let net = format!("[package]\nname = \"net-lib\"\n{head}");
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"tool\", \"net-lib\"]\nresolver = \"2\"\n",
        ),
        ("rs/tool/Cargo.toml", &tool),
        (
            "rs/tool/src/lib.rs",
            "pub fn say() -> &'static str { if cfg!(feature = \"loud\") { \"LOUD\" } else { \"tool\" } }\n",
        ),
        ("rs/net-lib/Cargo.toml", &net),
        ("rs/net-lib/src/lib.rs", "pub fn port() -> u16 { 80 }\n"),
        ("rs/app/Cargo.toml", &app),
        (
            "rs/app/src/lib.rs",
            r#"#[cfg(feature = "model")]
pub fn model() -> String { nobody_has_this::find() }
pub fn all() -> String {
    let mut out = String::new();
    #[cfg(feature = "hexes")]
    out.push_str(&hex::encode([1u8, 255]));
    #[cfg(feature = "tool")]
    out.push_str(tool::say());
    #[cfg(feature = "net-lib")]
    { out.push_str(&net_lib::port().to_string()); }
    out
}
"#,
        ),
        (
            "rs/app/src/main.rs",
            "fn main() { println!(\"[{}] {}\", app::all(), cfg!(feature = \"soft\")); }\n",
        ),
        (
            "rs/app/src/bin/cli.rs",
            "fn main() { println!(\"cli {} {}\", tool::say(), app::all()); }\n",
        ),
        (
            "rs/app/tests/gated.rs",
            "#[test]\nfn port() { assert_eq!(net_lib::port(), 80); }\n",
        ),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let manifest = &files["app/shiba.toml"];
    for line in [
        "tool = { path = \"../tool\", optional = true }",
        "net_lib = { path = \"../net-lib\", optional = true }",
        "package = \"rs_hex\", optional = true }",
        "\"default\" = [\"hexes\"]",
        "\"hexes\" = [\"dep:hex\"]",
        "\"loud\" = [\"tool/loud\"]",
        "\"soft\" = [\"tool?/loud\"]",
        "\"model\" = [\"tool\"]",
        "\"net-lib\" = [\"dep:net_lib\"]",
    ] {
        assert!(manifest.contains(line), "no `{line}` in {manifest}");
    }
    // The package manager gives `tool` its feature.
    assert!(!manifest.contains("\"tool\" = ["), "{manifest}");
    let port = &files["PORT.md"];
    assert!(!port.contains("always on"), "{port}");
    has(
        &findings(&data),
        "the program `cli` needs the feature `tool`, which is on by default in its package here",
    );
    let out = dir.path().join("out");
    for (args, wanted) in [
        (&["run"][..], "[01ff] false\n"),
        (&["run", "--features", "tool"], "[01fftool] false\n"),
        (&["run", "--features", "loud"], "[01ffLOUD] false\n"),
        (&["run", "--features", "soft"], "[01ff] true\n"),
        (&["run", "--features", "soft,tool"], "[01ffLOUD] true\n"),
        (&["run", "--features", "net-lib"], "[01ff80] false\n"),
        (&["run", "--no-default-features"], "[] false\n"),
    ] {
        let (code, _, all) = shibac(&out.join("app-bin"), args);
        assert_eq!(code, 0, "{all}");
        assert!(all.starts_with(wanted), "{args:?}: {all}");
    }
    let (code, _, all) = shibac(&out.join("app-bin-cli"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("cli tool 01fftool\n"), "{all}");
    // Cargo leaves the test out without its feature.
    for (args, wanted) in [
        (&["test"][..], "0 passed"),
        (&["test", "--features", "net-lib"], "1 passed"),
    ] {
        let (code, _, all) = shibac(&out.join("app"), args);
        assert_eq!(code, 0, "{all}");
        assert!(all.contains(wanted), "{all}");
    }
    let (code, _, all) = shibac(&out.join("app"), &["check", "--features", "model"]);
    assert_eq!(code, 1, "{all}");
    assert!(all.contains("cannot find `nobody_has_this`"), "{all}");
}

/// A default feature is off if a dependency it turns on asks for a feature that needs a
/// missing crate, but not for a `?` feature of one that is off.
#[test]
fn a_missing_crate_behind_an_optional_member() {
    let head = "version = \"0.1.0\"\nedition = \"2021\"\n";
    let app = format!(
        "[package]\nname = \"app\"\n{head}[dependencies]\n\
         b = {{ path = \"../b\", optional = true, features = [\"fast\"] }}\n\
         c = {{ path = \"../b\", package = \"b\", optional = true }}\n\
         [features]\ndefault = [\"quick\", \"calm\"]\nquick = [\"dep:b\"]\n\
         calm = [\"c?/fast\"]\n"
    );
    let b = format!(
        "[package]\nname = \"b\"\n{head}[features]\nfast = [\"dep:nobody-has-this\"]\n\
         [dependencies]\nnobody-has-this = {{ version = \"1\", optional = true }}\n"
    );
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"b\"]\n",
        ),
        ("rs/app/Cargo.toml", &app),
        (
            "rs/app/src/main.rs",
            "fn main() { println!(\"{} {}\", cfg!(feature = \"quick\"), cfg!(feature = \"calm\")); }\n",
        ),
        ("rs/b/Cargo.toml", &b),
        (
            "rs/b/src/lib.rs",
            "#[cfg(feature = \"fast\")]\npub fn f() { nobody_has_this::f(); }\n",
        ),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let (code, _, all) = shibac(&dir.path().join("out/app"), &["run"]);
    assert_eq!(code, 0, "{all}\n{}", files["app/shiba.toml"]);
    assert!(all.starts_with("false true\n"), "{all}");
    let found = findings(&data);
    has(&found, "the default feature `quick` is off");
    assert!(!found.iter().any(|one| one.contains("`calm`")), "{found:?}");
}

/// What `cargo` and shiba print for the program of `dir`, with each of `features`.
fn as_cargo(rust: &Path, out: &Path, features: &[&[&str]]) {
    for more in features {
        let said = Command::new("cargo")
            .current_dir(rust)
            .args(["run", "--quiet", "--offline"])
            .args(*more)
            .output()
            .expect("run cargo");
        assert!(said.status.success(), "{more:?}: {said:?}");
        let mut args = vec!["run"];
        args.extend(*more);
        let (code, _, all) = shibac(out, &args);
        assert_eq!(code, 0, "{more:?}: {all}");
        let said = String::from_utf8_lossy(&said.stdout);
        assert!(all.starts_with(&*said), "{more:?}\n{said}\n{all}");
    }
}

/// `serde` stands in for itself in a build with no network.
const SERDE: [(&str, &str); 4] = [
    (
        "rs/serde/Cargo.toml",
        "[package]\nname = \"serde\"\nversion = \"1.0.0\"\nedition = \"2021\"\n[features]\n\
         derive = []\n[dependencies]\nserde_derive = { path = \"../serde_derive\" }\n",
    ),
    (
        "rs/serde/src/lib.rs",
        "pub use serde_derive::{Deserialize, Serialize};\n",
    ),
    (
        "rs/serde_derive/Cargo.toml",
        "[package]\nname = \"serde_derive\"\nversion = \"1.0.0\"\nedition = \"2021\"\n[lib]\n\
         proc-macro = true\n",
    ),
    (
        "rs/serde_derive/src/lib.rs",
        "use proc_macro::TokenStream;\n\
         #[proc_macro_derive(Serialize, attributes(serde))]\n\
         pub fn serialize(_: TokenStream) -> TokenStream { TokenStream::new() }\n\
         #[proc_macro_derive(Deserialize, attributes(serde))]\n\
         pub fn deserialize(_: TokenStream) -> TokenStream { TokenStream::new() }\n",
    ),
];

/// `cfg_attr` on items: the derives of `serde` that need no condition have none, and
/// everything else is there for each case.
#[test]
fn an_item_with_a_cfg_attr_is_written_for_each_case() {
    let main = r#"use std::fmt::Debug;

/// A row.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase", deny_unknown_fields))]
pub struct Row {
    pub row_id: u32,
    #[cfg_attr(feature = "serde", serde(rename = "n", default))]
    pub name: Option<String>,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(tag = "t"))]
pub enum Kind { Small, #[cfg_attr(feature = "serde", serde(rename = "L"))] Large { size: u64 } }

// Its impl is there only with the feature.
pub struct Hand(u8);

/// Not simple: a part has the traits only with the feature.
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Outer {
    #[cfg_attr(feature = "serde", serde(skip))]
    pub hand: Later,
    pub n: u8,
}

pub struct Later(pub u8);
impl Default for Later { fn default() -> Later { Later(9) } }

#[cfg_attr(feature = "ord", derive(PartialEq, PartialOrd))]
#[cfg_attr(not(feature = "loud"), derive(Debug))]
pub struct Level(pub u8);

#[cfg(feature = "loud")]
impl Debug for Level {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("LEVEL") }
}

#[cfg_attr(feature = "loud", derive(Default))]
pub struct Volume { pub at: u8 }

impl Volume {
    #[cfg_attr(feature = "loud", must_use, inline)]
    pub fn at(&self) -> u8 { self.at }
}

#[cfg(feature = "ord")]
fn less(a: &Level, b: &Level) -> bool { a < b }
#[cfg(not(feature = "ord"))]
fn less(a: &Level, b: &Level) -> bool { a.0 > b.0 }

#[cfg(feature = "loud")]
fn volume() -> Volume { Volume::default() }
#[cfg(not(feature = "loud"))]
fn volume() -> Volume { Volume { at: 3 } }

fn main() {
    let row = Row { row_id: 1, name: None, kind: Kind::Large { size: 2 } };
    println!("{:?} {}", row, row == row.clone());
    println!("{:?} {}", Level(1), less(&Level(1), &Level(2)));
    let outer = Outer { hand: Later::default(), n: 4 };
    println!("{} {} {}", volume().at(), outer.hand.0, outer.n);
    println!("{}", Hand(5).0);
}
"#;
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                    [dependencies]\nserde = { path = \"../serde\", optional = true }\n\
                    [features]\nord = []\nloud = []\n";
    let mut files = vec![
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"serde\", \"serde_derive\"]\nresolver = \"2\"\n",
        ),
        ("rs/app/Cargo.toml", manifest),
        ("rs/app/src/main.rs", main),
    ];
    files.extend(SERDE);
    let rust = tree(&files);
    // The importer knows `serde` as the crate that it is.
    let real = manifest.replace("path = \"../serde\"", "version = \"1\"");
    let dir = tree(&[("rs/Cargo.toml", &real), ("rs/src/main.rs", main)]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let code = &files["src/main.shiba"];
    assert!(!code.contains("cfg_attr"), "{code}");
    // Once, without the condition.
    assert_eq!(code.matches("pub struct Row").count(), 1, "{code}");
    assert_eq!(code.matches("pub enum Kind").count(), 1, "{code}");
    assert_eq!(code.matches("pub struct Outer").count(), 2, "{code}");
    assert_eq!(code.matches("pub struct Level").count(), 4, "{code}");
    let found = findings(&data);
    has(&found, "the `serde` derives of 2 types are always there");
    has(
        &found,
        "items with a `cfg_attr`: there is a copy for each case",
    );
    let features: [&[&str]; 5] = [
        &[],
        &["--features", "serde"],
        &["--features", "ord"],
        &["--features", "loud"],
        &["--features", "serde,ord,loud"],
    ];
    as_cargo(
        &rust.path().join("rs/app"),
        &dir.path().join("out"),
        &features,
    );
}

/// Not more than four copies of an item, with those of what it is in.
#[test]
fn copies_for_a_cfg_attr_do_not_multiply() {
    let deep = |a: &str, b: &str| {
        format!("#[cfg_attr({a}, cfg_attr({b}, cfg_attr({a}, cfg_attr({b}, cfg_attr(not({a}), inline), inline))), must_use)]")
    };
    let (a, b) = ("feature = \"a\"", "feature = \"b\"");
    // A hint of its own is dropped, one in another `cfg_attr` is not.
    let main = format!(
        "{}\n{}\nfn deep() -> u8 {{ 1 }}\n\
         #[cfg_attr({a}, derive(Clone))]\nstruct Own(u8);\n\
         #[cfg_attr({a}, cfg_attr({a}, must_use))]\nfn outer() -> u8 {{\n    \
         #[cfg_attr({b}, derive(Clone))]\n    struct Inner(u8);\n    Inner(2).0\n}}\n\
         fn main() {{ println!(\"{{}}\", deep() + outer() + Own(3).0); }}\n",
        deep(a, b),
        deep(b, a),
    );
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                    [features]\na = []\nb = []\n";
    let dir = tree(&[("rs/Cargo.toml", manifest), ("rs/src/main.rs", &main)]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let code = &files["src/main.shiba"];
    assert_eq!(code.matches("fn deep").count(), 4, "{code}");
    assert_eq!(code.matches("struct Inner").count(), 4, "{code}");
    as_cargo(
        &dir.path().join("rs"),
        &dir.path().join("out"),
        &[&[], &["--features", "a"], &["--features", "a,b"]],
    );

    let main = format!(
        "struct Own(u8);\n#[cfg_attr({a}, cfg_attr({a}, must_use))]\n#[cfg_attr({b}, cfg_attr({b}, must_use))]\n\
         fn outer(own: &Own) -> u8 {{\n    \
         #[cfg_attr({a}, derive(Clone))]\n    struct Inner(u8);\n    Inner(own.0).0\n}}\n\
         fn main() {{ println!(\"{{}}\", outer(&Own(1))); }}\n"
    );
    let dir = tree(&[("rs/Cargo.toml", manifest), ("rs/src/main.rs", &main)]);
    let (data, files) = import(&dir);
    let code = &files["src/main.shiba"];
    assert_eq!(code.matches("struct Inner").count(), 4, "{code}");
    assert_eq!(code.matches("cfg_attr").count(), 4, "{code}");
    has(&findings(&data), "more than four copies of it");
}

/// `Copy` and `Eq` beside a `Clone` and `PartialEq` by hand keep the condition.
#[test]
fn a_conditional_copy_is_not_there_without_its_feature() {
    let main = r#"#[cfg_attr(feature = "a", derive(Copy))]
struct B(u8);
impl Clone for B { fn clone(&self) -> B { B(self.0) } }

trait Is { fn is(&self) -> bool; }
#[cfg(feature = "a")]
impl<T: Copy> Is for T { fn is(&self) -> bool { true } }
#[cfg(not(feature = "a"))]
impl Is for B { fn is(&self) -> bool { false } }

fn main() { println!("{} {}", B(1).is(), B(2).clone().0); }
"#;
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                    [features]\na = []\n";
    let dir = tree(&[("rs/Cargo.toml", manifest), ("rs/src/main.rs", main)]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let code = &files["src/main.shiba"];
    assert!(
        code.contains("#[cfg(feature = \"a\")]\nimpl Copy for B {}"),
        "{code}"
    );
    as_cargo(
        &dir.path().join("rs"),
        &dir.path().join("out"),
        &[&[], &["--features", "a"]],
    );
}

/// JSON of such types, with the feature that has it.
#[test]
fn conditional_serde_types_write_and_read_json() {
    let main = r#"#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug)]
struct Row { #[cfg_attr(feature = "json", serde(rename = "n"))] name: String, all: Vec<Part> }
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug)]
struct Part { at: u8 }
#[cfg_attr(feature = "json", derive(serde::Serialize))]
struct Pair(u8, u8);
#[cfg_attr(feature = "json", derive(serde::Serialize))]
#[cfg_attr(feature = "eq", derive(Clone, PartialEq))]
struct Both { of: u8 }

#[cfg(feature = "json")]
fn show(row: &Row) {
    let text = serde_json::to_string(row).unwrap();
    let back: Row = serde_json::from_str(&text).unwrap();
    println!("{text} {back:?} {}", serde_json::to_string(&Pair(1, 2)).unwrap());
}
#[cfg(not(feature = "json"))]
fn show(row: &Row) { println!("{row:?} {}", Pair(1, 2).0); }

fn main() { show(&Row { name: "a".to_string(), all: vec![Part { at: 7 }] }); }
"#;
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n\
             serde = { version = \"1\", features = [\"derive\"], optional = true }\n\
             serde_json = { version = \"1\", optional = true }\n\
             [features]\neq = []\njson = [\"dep:serde\", \"dep:serde_json\"]\n",
        ),
        ("rs/src/main.rs", main),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let code = &files["src/main.shiba"];
    // Only the other derives need the condition.
    let both = "#[cfg(not(feature = \"eq\"))]\n#[derive(Serialize)]\nstruct Both";
    assert!(code.contains(both), "{code}");
    let out = dir.path().join("out");
    let (code, _, all) = shibac(&out, &["run"]);
    assert_eq!(code, 0, "{all}\n{}", files["src/main.shiba"]);
    let off = "Row { name: \"a\", all: [Part { at: 7 }] } 1\n";
    assert!(all.starts_with(off), "{all}");
    let (code, _, all) = shibac(&out, &["run", "--features", "json"]);
    assert_eq!(code, 0, "{all}\n{}", files["src/main.shiba"]);
    // What cargo prints with the real crates.
    let on =
        "{\"n\":\"a\",\"all\":[{\"at\":7}]} Row { name: \"a\", all: [Part { at: 7 }] } [1,2]\n";
    assert!(all.starts_with(on), "{all}");
}

/// Types whose derives need the condition: a `Default` that is there only with it, and a
/// field whose type is another crate's, also where the project has one of its name.
#[test]
fn a_serde_type_that_needs_its_condition_keeps_it() {
    let head = "version = \"0.1.0\"\nedition = \"2021\"\n";
    let serde = "serde = { version = \"1\", features = [\"derive\"], optional = true }\n";
    let app = format!(
        "[package]\nname = \"app\"\n{head}[dependencies]\nmodel = {{ path = \"../model\" }}\n\
         {serde}serde_json = {{ version = \"1\", optional = true }}\n\
         [features]\njson = [\"dep:serde\", \"dep:serde_json\", \"model/json\"]\n"
    );
    let model = format!(
        "[package]\nname = \"model\"\n{head}[dependencies]\n{serde}[features]\njson = [\"dep:serde\"]\n"
    );
    let main = r#"mod view;
mod part;
use model::State;

#[derive(Debug)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize), serde(default))]
struct Row { a: u8, b: u8 }
#[cfg(feature = "json")]
impl Default for Row { fn default() -> Row { Row { a: 1, b: 2 } } }

#[derive(Debug, Default)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize), serde(default))]
struct Always { a: u8, part: view::Part }

#[derive(Debug)]
#[cfg_attr(feature = "json", derive(serde::Serialize))]
struct Page { state: State }

#[cfg(feature = "json")]
fn show(page: &Page, always: &Always) {
    let row: Row = serde_json::from_str("{\"a\":7}").unwrap();
    println!("{row:?} {}", serde_json::to_string(page).unwrap());
    println!("{}", serde_json::to_string(always).unwrap());
}
#[cfg(not(feature = "json"))]
fn show(page: &Page, always: &Always) { println!("{:?} {page:?} {always:?}", Row { a: 3, b: 4 }); }

fn main() {
    show(&Page { state: State { on: true } }, &Always::default());
    println!("{:?}", view::view());
}
"#;
    let view = r#"pub use crate::part::Part;
#[derive(Debug)]
#[cfg_attr(feature = "json", derive(serde::Serialize))]
pub struct State { pub at: u8 }
#[derive(Debug)]
#[cfg_attr(feature = "json", derive(serde::Serialize))]
pub struct View { pub state: State, pub part: Part }
pub fn view() -> View { View { state: State { at: 5 }, part: Part { n: 6 } } }
"#;
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"model\"]\n",
        ),
        ("rs/app/Cargo.toml", &app),
        ("rs/app/src/main.rs", main),
        ("rs/app/src/view.rs", view),
        (
            "rs/app/src/part.rs",
            "#[derive(Debug, Default)]\n\
             #[cfg_attr(feature = \"json\", derive(serde::Serialize, serde::Deserialize), \
             serde(default))]\n\
             pub struct Part { pub n: u8 }\n",
        ),
        ("rs/model/Cargo.toml", &model),
        (
            "rs/model/src/lib.rs",
            "#[derive(Debug)]\n#[cfg_attr(feature = \"json\", derive(serde::Serialize))]\n\
             #[cfg_attr(feature = \"json\", serde(rename_all = \"camelCase\"))]\n\
             pub struct State { #[cfg(feature = \"json\")] pub on: bool, \
             #[cfg(not(feature = \"json\"))] pub on: bool }\n\
             #[cfg_attr(feature = \"json\", derive(serde::Serialize))]\n\
             pub struct Pair(pub u8, pub u8);\n",
        ),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let code = &files["app/src/main.shiba"];
    for (name, copies) in [("Row", 2), ("Always", 2), ("Page", 2)] {
        assert_eq!(
            code.matches(&format!("struct {name} ")).count(),
            copies,
            "{code}"
        );
    }
    let view = &files["app/src/view.shiba"];
    for name in ["State", "View"] {
        assert_eq!(
            view.matches(&format!("struct {name} ")).count(),
            1,
            "{view}"
        );
    }
    let out = dir.path().join("out/app");
    let end = "View { state: State { at: 5 }, part: Part { n: 6 } }\n";
    for (more, wanted) in [
        (
            &["run"][..],
            "Row { a: 3, b: 4 } Page { state: State { on: true } } \
             Always { a: 0, part: Part { n: 0 } }\n",
        ),
        (
            &["run", "--features", "json"],
            "Row { a: 7, b: 2 } {\"state\":{\"on\":true}}\n{\"a\":0,\"part\":{\"n\":0}}\n",
        ),
    ] {
        let (code, _, all) = shibac(&out, more);
        assert_eq!(code, 0, "{more:?}: {all}\n{}", files["app/src/main.shiba"]);
        assert!(
            all.starts_with(&format!("{wanted}{end}")),
            "{more:?}: {all}"
        );
    }
}

/// A dependency that is optional in one table and not in another.
#[test]
fn an_optional_dependency_with_another_entry() {
    let head = "version = \"0.1.0\"\nedition = \"2021\"\n";
    let app = format!(
        "[package]\nname = \"app\"\n{head}[dependencies]\n\
         b = {{ path = \"../b\", optional = true }}\n\
         hex = {{ version = \"0.4\", optional = true }}\n\
         [target.'cfg(unix)'.dependencies]\nlow = {{ path = \"../low\", optional = true }}\n\
         [target.'cfg(not(unix))'.dependencies]\nlow = {{ path = \"../low\" }}\n\
         [dev-dependencies]\nb = {{ path = \"../b\", features = [\"loud\"] }}\nhex = \"0.4\"\n"
    );
    let b = format!("[package]\nname = \"b\"\n{head}[features]\nloud = []\n");
    let c = format!("[package]\nname = \"low\"\n{head}");
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"b\", \"low\"]\n",
        ),
        ("rs/app/Cargo.toml", &app),
        (
            "rs/app/src/lib.rs",
            "#[cfg(feature = \"hex\")]\npub fn text() -> String { hex::encode([1u8]) }\n\
             #[cfg(feature = \"b\")]\npub fn b() -> bool { b::on() }\n\
             pub fn is_b() -> bool { cfg!(feature = \"b\") }\n\
             #[test]\nfn there() { assert!(b::on()); assert!(!is_b()); \
             assert_eq!(hex::encode([2u8]), \"02\"); }\n",
        ),
        ("rs/b/Cargo.toml", &b),
        (
            "rs/b/src/lib.rs",
            "pub fn on() -> bool { cfg!(feature = \"loud\") }\n",
        ),
        ("rs/low/Cargo.toml", &c),
        ("rs/low/src/lib.rs", "pub fn c() {}\n"),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let manifest = &files["app/shiba.toml"];
    for line in [
        "\nb = { path = \"../b\", optional = true }",
        "\nb = { path = \"../b\", features = [\"loud\"] }",
        "\nlow = { path = \"../low\" }",
    ] {
        assert!(manifest.contains(line), "no `{line}` in {manifest}");
    }
    assert_eq!(manifest.matches("\nhex = ").count(), 2, "{manifest}");
    assert_eq!(manifest.matches("optional = true").count(), 2, "{manifest}");
    let found = findings(&data);
    for name in ["b", "hex"] {
        has(
            &found,
            &format!("the optional dependency `{name}` is always on: it is a dev-dependency too"),
        );
    }
    has(
        &found,
        "the optional dependency `low` is always on: another entry of `Cargo.toml` for it is not",
    );
    for more in [&["test"][..], &["check", "--features", "b,low,hex"]] {
        let (code, _, all) = shibac(&dir.path().join("out/app"), more);
        assert_eq!(code, 0, "{more:?}: {all}\n{manifest}");
    }
}

/// `required-features` with a dependency's feature, and a `dep:` in `default` of a crate
/// that has no shiba package.
#[test]
fn required_and_default_features_of_a_dependency() {
    let head = "version = \"0.1.0\"\nedition = \"2021\"\n";
    let app = format!(
        "[package]\nname = \"app\"\n{head}[dependencies]\n\
         nett = {{ path = \"../nett\", optional = true }}\n\
         nobody = {{ version = \"1\", optional = true }}\n\
         [features]\ndefault = [\"dep:nobody\", \"x\"]\nx = []\nquick = [\"nett/fast\"]\n\
         [[test]]\nname = \"listed\"\nrequired-features = [\"nett/fast\"]\n\
         [[test]]\nname = \"alone\"\nrequired-features = [\"nett/slow\"]\n"
    );
    let nett = format!("[package]\nname = \"nett\"\n{head}[features]\nfast = []\nslow = []\n");
    let test = "#[test]\nfn there() { nett::go(); }\n";
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"nett\"]\n",
        ),
        ("rs/app/Cargo.toml", &app),
        (
            "rs/app/src/lib.rs",
            "#[test]\nfn x() { assert!(cfg!(feature = \"x\")); }\n",
        ),
        ("rs/app/tests/listed.rs", test),
        ("rs/app/tests/alone.rs", test),
        ("rs/nett/Cargo.toml", &nett),
        ("rs/nett/src/lib.rs", "pub fn go() {}\n"),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let listed = &files["app/src/listed_tests.shiba"];
    assert!(listed.contains("feature = \"quick\""), "{listed}");
    let found = findings(&data);
    has(&found, "the test `alone` needs `nett/slow`");
    has(&found, "`default` no longer turns on `dep:nobody`");
    for (more, wanted) in [
        (&["test"][..], "1 passed"),
        (&["test", "--features", "nett"], "2 passed"),
        (&["test", "--features", "quick"], "3 passed"),
    ] {
        let (code, _, all) = shibac(&dir.path().join("out/app"), more);
        assert_eq!(code, 0, "{more:?}: {all}");
        assert!(all.contains(wanted), "{more:?}: {all}");
    }
}

/// Fields of a struct value under several conditions, two of them opposite.
#[test]
fn fields_under_more_than_one_condition() {
    let source = r#"struct Size {
    #[cfg(windows)]
    wide: i32,
    #[cfg(not(windows))]
    unit: i32,
    #[cfg(debug_assertions)]
    checks: i32,
    all: i32,
}
fn main() {
    let size = Size {
        #[cfg(windows)]
        wide: 1,
        #[cfg(not(windows))]
        unit: 2,
        #[cfg(debug_assertions)]
        checks: 3,
        all: 4,
    };
    #[cfg(windows)]
    println!("{}", size.wide);
    #[cfg(not(windows))]
    println!("{}", size.unit);
    #[cfg(debug_assertions)]
    println!("{}", size.checks);
    println!("{}", size.all);
}
"#;
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest_with("")),
        ("rs/src/main.rs", source),
    ]);
    import(&dir);
    let first = if cfg!(windows) { 1 } else { 2 };
    let mut runs = vec![(&["run"][..], "3\n")];
    if cfg!(feature = "llvm") {
        runs.push((&["run", "--release"], ""));
    }
    for (args, checks) in runs {
        let (code, _, all) = shibac(&dir.path().join("out"), args);
        assert_eq!(code, 0, "{all}");
        assert!(all.starts_with(&format!("{first}\n{checks}4\n")), "{all}");
    }
}

/// A default feature is off when it needs a crate with no package, also through another
/// package of the project; what it turns on beside that stays.
#[test]
fn default_features_without_their_crate_are_off() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"finder\", \"app\"]\n",
        ),
        (
            "rs/finder/Cargo.toml",
            r#"[package]
name = "finder"
version = "0.1.0"
edition = "2021"
[dependencies]
nobody-has-this = { version = "1", optional = true }
[features]
default = []
model = ["dep:nobody-has-this"]
"#,
        ),
        (
            "rs/finder/src/lib.rs",
            r#"#[cfg(feature = "model")]
pub fn find() -> String { nobody_has_this::find() }
#[cfg(not(feature = "model"))]
pub fn find() -> String { "no model".to_string() }
"#,
        ),
        (
            "rs/app/Cargo.toml",
            r#"[package]
name = "app"
version = "0.1.0"
edition = "2021"
[dependencies]
finder = { path = "../finder" }
other-missing = { path = "../../elsewhere/other", optional = true }
[features]
default = ["search", "full"]
search = ["finder/model"]
full = ["coder", "plain"]
coder = ["other-missing"]
plain = []
"#,
        ),
        (
            "rs/app/src/main.rs",
            r#"#[cfg(feature = "coder")]
use other_missing::code;
fn main() {
    #[cfg(feature = "coder")]
    code();
    println!("{} {} {}", finder::find(), cfg!(feature = "search"), cfg!(feature = "plain"));
}
"#,
        ),
    ]);
    import(&dir);
    let (code, _, all) = shibac(&dir.path().join("out/app"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("no model false true\n"), "{all}");
    let port = std::fs::read_to_string(dir.path().join("out/PORT.md")).expect("PORT.md");
    for text in [
        "the default feature `search` is off: the crate `nobody-has-this` has no shiba package",
        "the default feature `coder` is off: the crate `other-missing` has no shiba package",
    ] {
        assert!(port.contains(text), "{port}");
    }
}

/// The crate brought in whole, and an import that also names a function or a module.
#[test]
fn templates_are_found_through_the_project() {
    let source = r#"
pub use maud;
mod p { pub use maud; }
mod v { use crate::maud::{html, Markup}; pub fn f() -> Markup { html! { "f" } } }
mod w { use crate::p::maud::{html, Markup}; pub fn f() -> Markup { html! { "w" } } }
mod q {
    pub use maud::html;
    pub fn html(x: u8) -> u8 { x }
    pub mod d { pub mod html { pub fn u() -> u8 { 2 } } pub use maud::html; }
}
mod x { use crate::q::html; pub fn f() -> String { html! { (html(3)) }.0 } }
mod y { use crate::q::d::html; pub fn f() -> String { html! { (html::u()) }.0 } }
fn main() {
    println!("{}{}{}{}{}", v::f().0, w::f().0, x::f(), y::f(), crate::maud::html! { "c" }.0);
}
"#;
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest_with("maud = \"0.27\"\n")),
        ("rs/src/main.rs", source),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}\n{}", files["src/main.shiba"]);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("fw32c\n"), "{all}");
}

/// R5: `miniserde`'s derives are `std::json`'s, and its `Value` is too.
#[test]
fn miniserde_reads_and_writes_as_std() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nminiserde = \"0.1\"\nserde = \"1\"\n",
        ),
        (
            "rs/src/main.rs",
            r###"use miniserde::{json, json::Value, Deserialize, Serialize};
#[derive(serde::Serialize, miniserde::Serialize)]
struct Both {
    x: u32,
}
#[derive(Serialize, Deserialize)]
struct Item {
    #[serde(rename = "type")]
    kind: String,
    raw: Value,
}
fn main() {
    let item: Item = json::from_str(r##"{"type":"a","raw":{"b":1,"a":"x"}}"##).unwrap();
    if let Value::Object(members) = &item.raw {
        if let Some(Value::String(text)) = members.get("a") {
            println!("{} {}", item.kind, text);
        }
    }
    println!("{}", json::to_string(&item));
    println!("{}", json::to_string(&Both { x: 1 }));
}
"###,
        ),
    ]);
    import(&dir);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    let want = "a x\n{\"type\":\"a\",\"raw\":{\"a\":\"x\",\"b\":1}}\n{\"x\":1}\n";
    assert!(all.starts_with(want), "{all}");
}

/// What only holds or was made with a lock keeps its own `into_inner`, and a type with a
/// `lock` of its own keeps that.
#[test]
fn what_is_near_a_lock_is_not_the_lock() {
    same(
        r#"
use std::cell::Cell;
use std::ops::Deref;
use std::sync::{LockResult, Mutex, MutexGuard};
struct Own(Mutex<i32>);
impl Deref for Own { type Target = Mutex<i32>; fn deref(&self) -> &Mutex<i32> { &self.0 } }
impl Own { fn lock(&self) -> LockResult<MutexGuard<'_, i32>> { println!("own"); self.0.lock() } }
struct Row(Vec<i32>);
impl Deref for Row { type Target = Vec<i32>; fn deref(&self) -> &Vec<i32> { &self.0 } }
impl Row { fn get(&self, at: std::ops::Range<usize>) -> Option<usize> { Some(at.len() * 10) } }
fn total(m: &Mutex<i32>) -> Option<i32> { Some(*m.lock().unwrap()) }
fn main() {
    let c = Cell::new(total(&Mutex::new(5)));
    println!("{:?}", c.into_inner().unwrap());
    let o = Own(Mutex::new(4));
    println!("{}", o.lock().is_ok());
    let r = Row(vec![1, 2, 3]);
    println!("{:?}", r.get(0..2));
    let m = Mutex::new(6);
    println!("{}", m.into_inner().unwrap());
}
"#,
    );
}

/// A struct with fields under a `cfg` in another, with other rewrites inside.
#[test]
fn a_struct_with_conditional_fields_holds_another() {
    let source = r#"
use std::path::PathBuf;
struct Noisy(&'static str);
impl Drop for Noisy { fn drop(&mut self) { println!("drop {}", self.0); } }
impl Noisy { fn n(&self) -> i32 { 7 } }
struct In { #[cfg(unix)] p: i32, #[cfg(windows)] p: i32, q: i32 }
struct S<'a> { #[cfg(not(test))] x: i32, i: In, #[cfg(test)] z: i32, d: Option<&'a std::path::Path> }
fn main() {
    let dir: Option<PathBuf> = Some(PathBuf::from("a"));
    let s = S { #[cfg(not(test))] x: 1, i: In { #[cfg(unix)] p: 2, #[cfg(windows)] p: 2, q: 3 }, #[cfg(test)] z: 4, d: dir.as_deref() };
    println!("{} {} {} {:?}", s.x, s.i.p, s.i.q, s.d);
}
"#;
    same(source);
    let early = source.replace("x: 1,", "x: Noisy(\"t\").n(),");
    let dir = tree(&[MANIFEST, ("rs/src/main.rs", &early)]);
    let (data, _) = import(&dir);
    has(&findings(&data), "may be dropped before it is used");
}

/// A feature of another member that needs a missing crate leaves its others on.
#[test]
fn the_rest_of_a_feature_of_another_member_stays_on() {
    let head = "version = \"0.1.0\"\nedition = \"2021\"\n";
    let a = format!(
        "[package]\nname = \"a\"\n{head}[features]\ndefault = [\"b/full\"]\n[dependencies]\n\
         b = {{ path = \"../b\", features = [\"asked\"] }}\n"
    );
    let b = format!(
        "[package]\nname = \"b\"\n{head}[features]\ndefault = [\"asked\"]\nfull = [\"fast\", \"nice\"]\n\
         fast = [\"dep:nobody-has-this\"]\nasked = [\"dep:nobody-has-this\"]\nnice = []\n\
         [dependencies]\nnobody-has-this = {{ version = \"1\", optional = true }}\n"
    );
    let dir = tree(&[
        ("rs/Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
        ("rs/a/Cargo.toml", &a),
        ("rs/a/src/main.rs", "fn main() { println!(\"{}\", b::say()); }\n"),
        ("rs/b/Cargo.toml", &b),
        (
            "rs/b/src/lib.rs",
            "pub fn say() -> String { format!(\"{} {}\", cfg!(feature = \"fast\"), cfg!(feature = \"nice\")) }\n",
        ),
    ]);
    import(&dir);
    let (code, _, all) = shibac(&dir.path().join("out/a"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("false true\n"), "{all}");
    let port = std::fs::read_to_string(dir.path().join("out/PORT.md")).expect("PORT.md");
    for text in [
        "the default feature `b/full` is off",
        "the feature `asked` is on, since `a` asks for it",
    ] {
        assert!(port.contains(text), "{port}");
    }
}

/// `into_inner` of a lock is a `Result` however the lock is reached, whatever it holds, and
/// beside a type with a `lock` of its own.
#[test]
fn a_lock_is_taken_apart_as_in_rust() {
    same(
        r#"
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::sync::{Arc, LockResult, Mutex, MutexGuard, RwLock};
struct Own(Mutex<i32>);
impl Deref for Own { type Target = Mutex<i32>; fn deref(&self) -> &Mutex<i32> { &self.0 } }
impl Own { fn lock(&self) -> LockResult<MutexGuard<'_, i32>> { println!("own"); self.0.lock() } }
struct W { b: i32 }
impl W { fn into_inner(self) -> i32 { self.b } }
struct S { a: Mutex<Option<i32>>, c: Mutex<RefCell<i32>>, w: Mutex<W>, j: Arc<Mutex<Result<i32, String>>> }
struct P(Mutex<Option<i32>>, Cell<Option<i32>>);
struct Q { kept: Option<W> }
impl Q { fn take(&mut self) -> W { self.kept.take().unwrap() } }
fn taken(m: RwLock<Option<i32>>) -> Option<i32> { m.into_inner().unwrap() }
fn main() {
    let s = S { a: Mutex::new(None), c: Mutex::new(RefCell::new(3)), w: Mutex::new(W { b: 4 }), j: Arc::new(Mutex::new(Err("x".into()))) };
    println!("{}", Q { kept: Some(W { b: 6 }) }.take().b);
    let mut t = P(Mutex::new(Some(8)), Cell::new(None));
    let k = std::mem::take(&mut t.0);
    println!("{:?}", k.into_inner().unwrap());
    let r = &s.j;
    println!("{}", r.lock().is_ok());
    let q = s.j.clone();
    println!("{}", q.lock().is_err());
    let l = s.a;
    println!("{:?}", l.into_inner().unwrap());
    println!("{} {}", s.c.into_inner().unwrap().into_inner(), s.w.into_inner().unwrap().into_inner());
    let m = if taken(RwLock::new(Some(2))).is_some() { Mutex::new(Some(1)) } else { Mutex::new(None) };
    { let m = Cell::new(Some(7)); println!("{:?}", m.into_inner().unwrap()); }
    println!("{:?}", m.into_inner().unwrap());
    let p = P(Mutex::new(Some(1)), Cell::new(Some(2)));
    println!("{:?} {:?}", p.0.into_inner().unwrap(), p.1.into_inner().unwrap());
    println!("{:?}", Arc::try_unwrap(Arc::new(Mutex::new(Some(5)))).unwrap().into_inner().unwrap());
    println!("{}", Own(Mutex::new(1)).lock().unwrap_or_else(|e| e.into_inner()));
}
"#,
    );
}

/// What names a lock without being one, beside tokio's locks, and a type with a `get` or `lock`
/// of its own under a `cfg`.
#[test]
fn what_only_names_a_lock_is_left() {
    same(
        r#"
use std::cell::Cell;
use std::ops::{Deref, Range};
use std::sync::{LockResult, Mutex, MutexGuard};
struct Pool { b: i32 }
impl Pool {
    fn into_inner(self) -> i32 { self.b }
    fn slot() -> Mutex<Option<i32>> { Mutex::new(Some(1)) }
}
struct Kv(Vec<(String, i32)>);
impl Deref for Kv { type Target = Vec<(String, i32)>; fn deref(&self) -> &Self::Target { &self.0 } }
impl Kv {
    pub fn get(&self, key: &str) -> Option<&i32> { self.0.iter().find(|p| p.0 == key).map(|p| &p.1) }
    pub fn get_range(&self, a: &str, b: &str) -> usize { a.len() + b.len() }
}
type Held<'a> = LockResult<MutexGuard<'a, i32>>;
struct Own(Mutex<i32>);
impl Deref for Own { type Target = Mutex<i32>; fn deref(&self) -> &Mutex<i32> { &self.0 } }
impl Own {
    #[cfg(not(any()))]
    fn lock(&self) -> Held<'_> { println!("own"); self.0.lock() }
    #[cfg(any())]
    fn lock(&self) -> Held<'_> { self.0.lock() }
}
struct Row(Vec<i32>);
impl Deref for Row { type Target = Vec<i32>; fn deref(&self) -> &Vec<i32> { &self.0 } }
impl Row { fn get(&self, r: Range<usize>) -> Option<usize> { Some(r.len() * 10) } }
fn made(m: &Mutex<i32>) -> Cell<i32> { Cell::new(*m.lock().unwrap()) }
fn first(e: &Mutex<i32>) -> i32 { *e.lock().unwrap() }
fn second(m: &Mutex<i32>) -> i32 { match m.lock() { Ok(g) => *g, Err(e) => *e.into_inner() } }
fn main() {
    let m = Pool::slot();
    println!("{:?} {}", m.into_inner().unwrap(), Pool { b: 2 }.into_inner());
    let k = Kv(vec![("a".into(), 1)]);
    println!("{:?} {}", k.get("a"), k.get_range("a", "b"));
    let c = made(&Mutex::new(4));
    println!("{} {} {}", c.into_inner(), first(&Mutex::new(5)), second(&Mutex::new(6)));
    let o = Own(Mutex::new(7));
    println!("{} {}", o.lock().is_ok(), Row(vec![1]).get(0..2).unwrap());
    if let Ok(g) = o.lock() { println!("{g}"); };
}
"#,
    );
}

/// A method of a trait cannot have a second name, and a value from a loop is not known.
#[test]
fn a_lock_that_may_be_missed_is_reported() {
    let dir = tree(&[
        MANIFEST,
        (
            "rs/src/main.rs",
            r#"use std::{ops::Deref, sync::{LockResult, Mutex, MutexGuard}};
struct Own(Mutex<i32>);
impl Deref for Own { type Target = Mutex<i32>; fn deref(&self) -> &Mutex<i32> { &self.0 } }
trait Lk { fn lock(&self) -> LockResult<MutexGuard<'_, i32>>; }
impl Lk for Own { fn lock(&self) -> LockResult<MutexGuard<'_, i32>> { self.0.lock() } }
fn main() {
    println!("{}", Own(Mutex::new(1)).lock().is_ok());
    for m in [Mutex::new(Some(1))] { println!("{:?}", m.into_inner().unwrap()); }
    match Mutex::new(5).lock() {
        Ok(g) => {
            let Err(m) = Err::<i32, _>(Mutex::new(Some(*g))) else { return };
            println!("{:?}", m.into_inner().unwrap());
        }
        Err(_) => {}
    };
}
"#,
        ),
    ]);
    let (data, files) = import(&dir);
    let found = findings(&data);
    has(
        &found,
        "src/main.rs:5 a call written as `lock_result` goes past this `lock`",
    );
    // The check knows these.
    let unknown = |found: &&String| found.contains("if this is of a lock");
    assert_eq!(found.iter().find(unknown), None);
    let text = &files["src/main.shiba"];
    let calls = text.matches("m.into_inner_result().unwrap()").count();
    assert_eq!(calls, 2, "{text}");
}

/// The check also knows what is no lock, and an `else` runs with the lock held.
#[test]
fn what_the_check_knows_of_a_lock_is_not_asked() {
    same(
        r#"
use std::cell::Cell;
use std::sync::Mutex;
struct Loud(&'static str);
impl Drop for Loud { fn drop(&mut self) { println!("drop {}", self.0); } }
impl Loud { fn get(&self, b: bool) -> Option<i32> { b.then_some(1) } }
fn loud(name: &'static str) -> Loud { Loud(name) }
fn held(m: &Mutex<Vec<i32>>) -> bool {
    if let Some(a) = m.lock().unwrap().pop() { println!("{a}"); m.try_lock().is_err() } else { m.try_lock().is_err() }
}
fn main() {
    for c in [Cell::new(Some(1))] { println!("{:?}", c.into_inner().unwrap()); }
    for m in [Mutex::new(Some(2))] { println!("{:?}", m.into_inner().unwrap()); }
    for (a, b) in [(Mutex::new(Some(2)), Mutex::new(Some(3)))] { println!("{:?} {:?}", a.into_inner().unwrap(), b.into_inner().unwrap()); }
    let m = Mutex::new(vec![1]);
    println!("{} {}", held(&m), held(&m));
    for b in [true, false] {
        let n = if let Some(n) = loud("a").get(b) { println!("then"); n } else { println!("else"); 0 };
        println!("{n}");
        if let Some(n) = loud("a").get(!b) { println!("{n}"); } else if let Some(1) = loud("b").get(b) { println!("b"); } else { println!("c"); }
    }
}
"#,
    );
}

/// A lock through a module of the project, or an `Err` that is not of a lock, is not known; one
/// through `use super::*` is what the project imports.
#[test]
fn a_lock_through_a_module_is_known_or_reported() {
    let run = |main: &str, module: &str| {
        let manifest = format!("{}[dependencies]\ntokio = \"1\"\n", MANIFEST.1);
        let dir = tree(&[
            (MANIFEST.0, &manifest),
            ("rs/src/main.rs", main),
            ("rs/src/other.rs", module),
        ]);
        let (data, _) = import(&dir);
        let (_, _, all) = shibac(&dir.path().join("out"), &["run"]);
        (findings(&data), all)
    };
    let (found, all) = run(
        "mod other;
use other::Mutex;
fn main() {
    println!(\"{:?}\", Mutex::new(Some(1)).into_inner().unwrap());
    println!(\"{:?}\", Err::<i32, _>(Mutex::new(Some(2))).map_err(|m| m.into_inner().unwrap()));
}
",
        "pub use std::sync::Mutex;\n",
    );
    // The check knows both.
    assert_eq!(found, [""; 0]);
    assert!(all.starts_with("Some(1)\nErr(Some(2))\n"), "{all}");
    let (_, all) = run(
        "use tokio::sync::*;\nmod other;\nfn main() { println!(\"{}\", other::six()); }\n",
        "use super::*;\npub fn six() -> i32 { let m = Mutex::new(6); m.into_inner() }\n",
    );
    assert!(all.starts_with("6\n"), "{all}");
    for from in ["std", "tokio"] {
        let unwrap = if from == "std" { ".unwrap()" } else { "" };
        let (found, all) = run(
            &format!(
                "use std::sync;
use {from}::sync::Mutex;
mod other;
struct S;
impl S {{ fn new() -> sync::Mutex<Option<i32>> {{ sync::Mutex::new(Some(1)) }} fn into_inner(self) -> i32 {{ 9 }} }}
fn check() -> Result<(), String> {{ Err(\"no\".into()) }}
fn main() {{
    let _ = S.into_inner();
    let m = S::new();
    if let Err(m) = check() {{ println!(\"{{m}}\"); }}
    println!(\"{{:?}} {{}}\", m.into_inner().unwrap(), other::six());
}}
"
            ),
            &format!(
                "use super::*;\npub fn six() -> i32 {{ let m = Mutex::new(6); m.into_inner(){unwrap} }}\n"
            ),
        );
        assert!(all.starts_with("no\nSome(1) 6\n"), "{from}: {all}");
        assert_eq!(found, [""; 0]);
    }
}

/// `mod config` of the project hides the crate `config` only where it is declared or imported.
#[test]
fn a_module_named_like_a_crate_hides_it_only_there() {
    let manifest = format!("{}[dependencies]\nconfig = \"0.15\"\n", MANIFEST.1);
    let of_crate = "pub fn len() -> usize { config::Config::builder().build().map_or(9, |_| 1) }
#[cfg(test)]
mod tests { use super::*; #[test] fn one() { assert_eq!(len(), 1); let _ = config::Config::builder(); } }
";
    let dir = tree(&[
        (MANIFEST.0, &manifest),
        (
            "rs/src/main.rs",
            "mod config;\nmod other;\nfn main() { println!(\"{} {}\", config::len(), other::len()); }\n",
        ),
        ("rs/src/config.rs", of_crate),
        (
            "rs/src/other.rs",
            "use crate::config;\npub fn len() -> usize { config::len() + 1 }\n",
        ),
    ]);
    let _ = import(&dir);
    let (_, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert!(all.starts_with("1 2\n"), "{all}");
}

/// `log_enabled!` of `tracing_log::log` is a call.
#[test]
fn log_enabled_is_a_call() {
    let manifest = format!("{}[dependencies]\ntracing-log = \"0.2\"\n", MANIFEST.1);
    let dir = tree(&[
        (MANIFEST.0, &manifest),
        (
            "rs/src/main.rs",
            "fn main() {
    let on = tracing_log::log::log_enabled!(target: \"db\", tracing_log::log::Level::Debug);
    println!(\"{on} {}\", tracing_log::log::log_enabled!(tracing_log::log::Level::Error));
    if tracing_log::log::log_enabled!(tracing_log::log::Level::Error,) { println!(\"no\"); }
}
",
        ),
    ]);
    let _ = import(&dir);
    let (_, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert!(all.starts_with("false false\n"), "{all}");
}

/// The new name of a crate is no module's; a name that may be the crate is reported.
#[test]
fn a_renamed_crate_takes_no_name() {
    let manifest = format!("{}[dependencies]\nconfig = \"0.15\"\n", MANIFEST.1);
    let dir = tree(&[
        (MANIFEST.0, &manifest),
        (
            "rs/src/main.rs",
            "mod config;\nmod config_crate;\nmod other;\nmod part;\nfn main() { println!(\"{} {} {}\", config_crate::Config::builder(), other::two(), part::own() + part::two()); }\n",
        ),
        (
            "rs/src/config.rs",
            "use Kind::*;\nuse super::other::*;\nmod inner { pub mod config_crate2 {} }\nenum Kind { A }\npub fn len() -> usize { let _ = A; config::Config::builder().build().map_or(9, |_| 1) }\n",
        ),
        (
            "rs/src/config_crate.rs",
            "pub struct Config;\nimpl Config { pub fn builder() -> i32 { 7 } }\n",
        ),
        (
            "rs/src/other.rs",
            "use super::*;\npub fn two() -> usize { config::len() + 1 }\n",
        ),
        (
            "rs/src/part.rs",
            "pub fn own() -> usize { use crate::config; config::len() }\npub fn two() -> usize { config::len() }\n",
        ),
    ]);
    let (data, _) = import(&dir);
    let found = findings(&data);
    let sure = !found.iter().any(|text| text.starts_with("src/other.rs"));
    assert!(sure, "`use super::*` brings in the module: {found:?}");
    has(
        &found,
        "src/part.rs:2 `config::` is taken for the module `config` of the project",
    );
    let (_, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert!(all.starts_with("7 2 2\n"), "{all}");
}

#[test]
fn a_lock_imported_by_another_name_is_a_lock() {
    let dir = tree(&[
        MANIFEST,
        (
            "rs/src/main.rs",
            "use std::sync::{Mutex as StdMutex, MutexGuard};\nstruct Door(u8);\nimpl Door { fn lock(&self) -> u8 { self.0 } }\nfn lock<T>(m: &StdMutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }\nfn main() { println!(\"{} {}\", lock(&StdMutex::new(3)), Door(4).lock()); }\n",
        ),
    ]);
    import(&dir);
    let (_, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert!(all.starts_with("3 4\n"), "{all}");
}

#[test]
fn a_glob_brings_in_only_what_its_file_sees() {
    const CONFIG: &str = "pub fn len() -> usize { 9 }\n";
    const ASKS: &str =
        "use crate::a::*;\npub fn go() -> bool { config::Config::builder().build().is_ok() }\n";
    let manifest = format!("{}[dependencies]\nconfig = \"0.15\"\n", MANIFEST.1);
    let main = "mod config;\nmod a;\nmod z;\nfn main() { println!(\"{}\", z::go()); }\n";
    let crates = [
        "mod i { pub(super) use crate::config; }\npub use i::*;\npub struct K;\n",
        "pub(in crate::a) use crate::config;\npub struct K;\n",
        "use crate::config;\npub fn k() -> usize { config::len() }\n",
    ];
    for a in crates {
        let dir = tree(&[
            (MANIFEST.0, &manifest),
            ("rs/src/main.rs", main),
            ("rs/src/config.rs", CONFIG),
            ("rs/src/a.rs", a),
            ("rs/src/z.rs", ASKS),
        ]);
        let (data, _) = import(&dir);
        let found = findings(&data);
        assert!(
            !found.iter().any(|text| text.contains("is taken for")),
            "{a}: {found:?}"
        );
        let (_, _, all) = shibac(&dir.path().join("out"), &["run"]);
        assert!(all.starts_with("true\n"), "{a}: {all}");
    }
    // Private to `b`, and asked for in `b`, by way of `a` too.
    let dir = tree(&[
        (MANIFEST.0, &manifest),
        (
            "rs/src/main.rs",
            "mod config;\nmod a;\nmod b { use crate::config; pub fn k() -> usize { config::len() } pub mod y; }\nfn main() { println!(\"{} {}\", b::y::go(), b::k()); }\n",
        ),
        ("rs/src/config.rs", CONFIG),
        ("rs/src/a.rs", "pub use crate::b::*;\n"),
        (
            "rs/src/b/y.rs",
            "use crate::a::*;\nuse super::*;\npub fn go() -> usize { config::len() }\n",
        ),
    ]);
    import(&dir);
    let (_, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert!(all.starts_with("9 9\n"), "{all}");
    // Under a `cfg` it is not decided here.
    for (a, z) in [
        (
            "#[cfg(any())]\npub use crate::config;\npub struct K;\n",
            "use crate::a::*;\n",
        ),
        ("pub struct K;\n", "#[cfg(test)]\nuse crate::config;\n"),
        (
            "#[cfg(not(windows))]\nmod imp { pub(crate) use crate::config; }\n#[cfg(windows)]\nmod imp { pub struct K; }\npub(crate) use imp::*;\n",
            "use crate::a::*;\n",
        ),
    ] {
        let z = format!("{z}pub fn go() -> usize {{ config::len() }}\n");
        let dir = tree(&[
            (MANIFEST.0, &manifest),
            ("rs/src/main.rs", main),
            ("rs/src/config.rs", CONFIG),
            ("rs/src/a.rs", a),
            ("rs/src/z.rs", &z),
        ]);
        let (data, _) = import(&dir);
        has(
            &findings(&data),
            "`config::` is taken for the module `config` of the project",
        );
    }
}

#[test]
fn std_items_are_found() {
    same_but(
        r#"
use std::alloc::{alloc, dealloc, Layout};
use std::collections::btree_map::Entry;
use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, DefaultHasher};
use std::io::{self, BufRead, Read, Result, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4};
use std::num::{NonZero, NonZeroU8, Wrapping};
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone, Eq)]
struct Name(String);
impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}
impl std::fmt::Display for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("N").field("is", &format_args!("<{}>", self.0)).finish()
    }
}
impl std::error::Error for Name {}
fn told(text: std::fmt::Arguments<'_>) {
    io::stdout().write_fmt(text).unwrap();
}
type Random = HashMap<u8, u8, RandomState>;
type Own = HashMap<u8, u8, BuildHasherDefault<DefaultHasher>>;

fn text(mut from: impl Read) -> Result<String> {
    let mut all = String::new();
    from.by_ref().take(3).read_to_string(&mut all)?;
    all.push('|');
    from.read_to_string(&mut all)?;
    Ok(all)
}
#[cfg(target_endian = "little")]
fn order() -> &'static str {
    "little"
}
#[cfg(target_endian = "big")]
fn order() -> &'static str {
    "big"
}
fn since(old: SystemTime, new: SystemTime) -> std::result::Result<Duration, Box<dyn std::error::Error>> {
    Ok(new.duration_since(old)?)
}

fn main() -> ExitCode {
    let port: u16 = 80;
    println!("{}", SocketAddr::from(([127, 0, 0, 1], port)));
    println!("{}", SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)));
    println!("{}", IpAddr::V6(Ipv6Addr::new(1, 0, 0, 0, 0, 0, 0, 2)));
    println!("{} {}", Name("a".into()) == Name("A".into()), order());
    println!("{:?}", text(&b"abcdef"[..]).unwrap());
    let mut m = BTreeMap::new();
    for word in ["a", "b", "a"] {
        match m.entry(word) {
            Entry::Vacant(slot) => { slot.insert(1); }
            Entry::Occupied(mut slot) => *slot.get_mut() += 1,
        }
    }
    println!("{m:?} {} {}", Random::default().len(), Own::default().len());
    println!("{:?} {:?}", NonZero::<u32>::new(0), NonZero::new(port).map(NonZero::get));
    println!("{:?}", NonZeroU8::new(200).and_then(|n| n.checked_add(100)));
    println!("{}", (Wrapping(250u8) + Wrapping(10)).0);
    let layout = Layout::array::<u32>(4).unwrap();
    unsafe {
        let p = alloc(layout) as *mut u32;
        p.add(3).write(7);
        println!("{} {} {}", *p.add(3), layout.size(), size_of_val(&layout.size()));
        dealloc(p as *mut u8, layout);
    }
    let now = SystemTime::UNIX_EPOCH;
    let later = now + Duration::from_millis(1500);
    println!("{:?} {}", since(now, later).unwrap(), since(later, now).is_err());
    let lines: Vec<String> = io::Cursor::new("x\ny\r\nz").lines().map(|l| l.unwrap()).collect();
    println!("{lines:?} {:?}", <[u8; 2]>::try_from(&[1u8, 2][..]).unwrap());
    let e = io::Error::new(io::ErrorKind::NotFound, Name("b".into()));
    told(format_args!("{e} {:?}\n", e.kind()));
    println!("{:?}", e.get_ref().and_then(|e| e.downcast_ref::<Name>()));
    io::stdout().write_all(b"done\n").unwrap();
    ExitCode::SUCCESS
}
"#,
        &["a map or set here has a hasher of its own"],
    );
}

/// Tuple fields with attributes, `use<..>`, and paths taken relative to another.
#[test]
fn fields_captures_and_relative_paths_mean_the_same() {
    same(
        r#"
use std::path::{Path, PathBuf};

struct Held(#[allow(dead_code)] Option<i32>, i32);

struct Pair(
    /// The first.
    #[allow(unused)]
    i32,
    /// The second.
    pub i32,
);

fn up_to(end: &i32) -> impl Iterator<Item = i32> + use<> {
    0..*end
}

fn both<'a>(end: &'a i32) -> impl use<'a> + Iterator<Item = i32> {
    0..*end
}

struct Config { path: Option<PathBuf> }

impl Config {
    fn map(&self) -> PathBuf { self.path.clone().unwrap_or_default() }
}

fn word(text: &str) -> Option<String> {
    Some(text).map(str::to_string)
}

fn main() {
    let held = Held(None, 2);
    let pair = Pair(3, 4);
    println!("{} {}", held.1, pair.0 + pair.1);
    println!("{} {}", up_to(&3).sum::<i32>(), both(&4).sum::<i32>());
    let all = vec![PathBuf::from("/a/b/c.txt"), PathBuf::from("d/e")];
    let root = Path::new("/a");
    for path in &all {
        let rest = path.strip_prefix(root).unwrap_or(path);
        println!("{} {}", rest.display(), path.is_relative());
        if !path.is_relative() && rest.is_relative() { println!("under"); }
    }
    let text = "a-b";
    let rest = text.strip_prefix("a-").unwrap_or(text);
    println!("{rest}");
    let found = Some("list").map(str::to_string);
    match found.as_deref() {
        Some("list") => println!("list"),
        _ => println!("other"),
    }
    println!("{:?} {}", word("w"), Config { path: None }.map().display());
}
"#,
    );
}
