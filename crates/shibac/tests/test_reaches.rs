//! `shibac test --reaches <function>` (SPEC §13): only the tests that reach it.

use std::fs;
use std::path::Path;
use std::process::Output;

use serde_json::Value;

/// A package `app` of the files `src/<name>`, and more `manifest` lines.
fn package(manifest: &str, files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let manifest = format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\n{manifest}");
    fs::write(dir.path().join("shiba.toml"), manifest).expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    for (name, text) in files {
        fs::write(dir.path().join("src").join(name), text).expect("source");
    }
    dir
}

fn run_with(dir: &Path, flags: &[&str], env: &[(&str, &str)]) -> Output {
    crate::shibac_cmd()
        .current_dir(dir)
        .args(["test", "--no-daemon"])
        .args(flags)
        .envs(env.iter().copied())
        .output()
        .expect("run shibac")
}

/// The exit code and what is printed.
fn text(dir: &Path, flags: &[&str]) -> (i32, String) {
    let output = run_with(dir, flags, &[]);
    let all = [output.stdout, output.stderr].concat();
    let code = output.status.code().expect("exit");
    (code, String::from_utf8_lossy(&all).into_owned())
}

fn json(dir: &Path, flags: &[&str]) -> Value {
    let output = run_with(dir, &[&["--json"], flags].concat(), &[]);
    let value: Value = serde_json::from_slice(&output.stdout).expect("json");
    assert_eq!(value["ok"], true, "{flags:?}: {value}");
    value["data"].clone()
}

/// The tests with a result, without their package.
fn ran(data: &Value) -> Vec<String> {
    (data["events"].as_array().expect("events").iter())
        .filter(|event| event["status"] != "running")
        .map(|event| event["name"].as_str().expect("name"))
        .map(|name| name.split_once("::").map_or(name, |(_, name)| name).into())
        .collect()
}

/// The tests that run for `function`, whose reach must be known.
fn reaching(dir: &Path, function: &str) -> Vec<String> {
    let data = json(dir, &["--reaches", function]);
    assert_eq!(data["reaches"]["unknown"], serde_json::json!([]), "{data}");
    ran(&data)
}

const SHAPES: &str = r"pub trait Shape {
    fn area(&self) -> i64
    fn sides(&self) -> i64 {
        4
    }
}

pub struct Circle {
    pub r: i64
}

pub struct Square {
    pub s: i64
}

impl Circle {
    pub fn new(r: i64) -> Circle {
        Circle { r: r }
    }
}

impl Square {
    pub fn new(s: i64) -> Square {
        Square { s: s }
    }
}

impl Shape for Circle {
    fn area(&self) -> i64 {
        self.r * 3
    }
}

impl Shape for Square {
    fn area(&self) -> i64 {
        self.s * self.s
    }
}

pub struct Pair<T> {
    pub t: T
}

impl Pair<i32> {
    pub fn go(&self) -> i64 {
        1
    }
}

impl Pair<i64> {
    pub fn go(&self) -> i64 {
        2
    }
}
";

const MAIN: &str = r#"use shapes::{Circle, Pair, Shape, Square}

fn helper(x: i64) -> i64 {
    x + 1
}

fn alone() -> i64 {
    7
}

fn nobody() -> i64 {
    9
}

fn main() {
    println("{}", nobody())
}

#[test]
fn square() {
    assert_eq(Square::new(2).area(), 4)
}

#[test]
fn circle() {
    let shape: Box<dyn Shape> = Box::new(Circle::new(1))
    assert_eq(shape.area(), 3)
}

#[test]
fn pairs() {
    assert_eq(Pair { t: 1i32 }.go(), 1)
}

#[test]
fn a() {
    assert_eq(helper(1), 2)
}

#[test]
fn ab() {
    assert_eq(helper(2) + dep::one(), 4)
}

#[test]
fn c() {
    assert_eq(alone(), 7)
}

#[test]
#[ignore]
fn slow() {
    assert_eq(helper(3), 4)
}

#[test]
#[ignore]
fn slow_alone() {
    assert_eq(alone(), 7)
}
"#;

fn shapes() -> tempfile::TempDir {
    let dir = package(
        "\n[dependencies]\ndep = { path = \"dep\" }\n",
        &[("main.shiba", MAIN), ("shapes.shiba", SHAPES)],
    );
    let dep = dir.path().join("dep");
    fs::create_dir_all(dep.join("src")).expect("dep");
    let manifest = "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n";
    fs::write(dep.join("shiba.toml"), manifest).expect("dep manifest");
    let lib = "pub fn one() -> i64 {\n    1\n}\n\npub fn idle() -> i64 {\n    2\n}\n";
    fs::write(dep.join("src/lib.shiba"), lib).expect("dep");
    dir
}

#[test]
fn a_function_is_named_by_its_path_or_its_end() {
    let dir = shapes();
    let dir = dir.path();
    for (name, function, tests) in [
        ("helper", "app::helper", &["a", "ab", "slow"][..]),
        ("app::helper", "app::helper", &["a", "ab", "slow"]),
        ("pkg::helper", "app::helper", &["a", "ab", "slow"]),
        ("Circle::new", "app::shapes::Circle::new", &["circle"]),
        (
            "shapes::Circle::new",
            "app::shapes::Circle::new",
            &["circle"],
        ),
        (
            "Circle::area",
            "app::shapes::<Circle as Shape>::area",
            &["circle"],
        ),
        (
            "<Square as Shape>::area",
            "app::shapes::<Square as Shape>::area",
            &["square"],
        ),
        // In a vtable, though nothing calls it.
        ("Shape::sides", "app::shapes::Shape::sides", &["circle"]),
        (
            "app::shapes::Pair<i32>::go",
            "app::shapes::Pair<i32>::go",
            &["pairs"],
        ),
        ("one", "dep::one", &["ab"]),
        ("dep::one", "dep::one", &["ab"]),
        ("idle", "dep::idle", &[]),
    ] {
        let data = json(dir, &["--reaches", name]);
        assert_eq!(data["reaches"]["function"], function, "{name}");
        assert_eq!(ran(&data), tests, "{name}");
        assert_eq!(data["reaches"]["tests"], tests.len(), "{name}");
    }
}

#[test]
fn a_name_of_none_or_of_several_is_an_error() {
    let dir = shapes();
    let dir = dir.path();
    let has = |name: &str, words: &[&str]| {
        let (code, text) = text(dir, &["--reaches", name]);
        assert_eq!(code, 2, "{name}: {text}");
        for word in words {
            assert!(text.contains(word), "{name}: no {word:?} in {text}");
        }
        assert!(!text.contains("test result"), "{name}: {text}");
    };
    has(
        "helpr",
        &["no function `helpr`", "similar names:\n  app::helper\n"],
    );
    has("shapes::helper", &["no function", "\n  app::helper\n"]);
    has(
        "dep::missing",
        &["no function `dep::missing` in the package, its dependencies"],
    );
    has("", &["no function ``"]);
    // Not a function, and not the end of a path.
    has("Circle", &["no function"]);
    has("elper", &["no function"]);
    has(
        "new",
        &[
            "`new` names 2 functions",
            "\n  app::shapes::Circle::new\n",
            "\n  app::shapes::Square::new\n",
        ],
    );
    has(
        "Pair::go",
        &[
            "\n  app::shapes::Pair<i32>::go\n",
            "\n  app::shapes::Pair<i64>::go\n",
        ],
    );
    has(
        "Shape::area",
        &[
            "a trait method without a body",
            "\n  app::shapes::<Circle as Shape>::area\n",
        ],
    );
}

#[test]
fn it_combines_with_the_other_selections() {
    let dir = shapes();
    let dir = dir.path();
    let runs = |flags: &[&str]| ran(&json(dir, &[&["--reaches", "helper"], flags].concat()));
    // `slow` is reported as ignored; what does not reach the function is not reported.
    assert_eq!(runs(&[]), ["a", "ab", "slow"]);
    assert_eq!(runs(&["app::a"]), ["a", "ab"]);
    assert_eq!(runs(&["app::a", "--exact"]), ["a"]);
    assert_eq!(runs(&["app::c"]), [""; 0]);
    assert_eq!(runs(&["--ignored"]), ["slow"]);
    assert_eq!(runs(&["--include-ignored"]), ["a", "ab", "slow"]);
    if cfg!(feature = "llvm") {
        assert_eq!(runs(&["--release"]), ["a", "ab", "slow"]);
    }
    let data = json(dir, &["--reaches", "helper", "--include-ignored"]);
    assert_eq!(
        (&data["passed"], &data["skipped"]),
        (&3.into(), &5.into()),
        "{data}"
    );
}

#[test]
fn a_function_no_test_reaches_is_said_and_is_no_error() {
    let dir = shapes();
    let (code, all) = text(dir.path(), &["--reaches", "nobody"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("no test reaches `app::nobody`\n"), "{all}");
    assert!(all.contains("0 passed"), "{all}");
    assert!(all.contains("; 8 skipped (not reaching it)\n"), "{all}");
    let (code, all) = text(dir.path(), &["--reaches", "helper", "app::c"]);
    assert_eq!(code, 0, "{all}");
    assert!(
        all.starts_with("no selected test reaches `app::helper`\n"),
        "{all}"
    );
    let (_, all) = text(dir.path(), &["--reaches", "helper"]);
    assert!(
        all.starts_with("3 of 8 tests reach `app::helper`\n"),
        "{all}"
    );
    // A filter that matches nothing is an error with the flag too.
    let (code, all) = text(dir.path(), &["--reaches", "helper", "zzz"]);
    assert_eq!(code, 2, "{all}");
    assert!(all.contains("no test matches the filter `zzz`"), "{all}");
}

fn edit(dir: &Path, from: &str, to: &str) {
    let path = dir.join("src/main.shiba");
    let text = fs::read_to_string(&path).expect("read");
    assert!(text.contains(from), "{from}");
    fs::write(path, text.replacen(from, to, 1)).expect("write");
}

/// The answer is of the edited program, and the tests left out stay as `--changed` knew them.
#[test]
fn it_follows_edits_and_leaves_what_changed_remembers() {
    let dir = shapes();
    let dir = dir.path();
    json(dir, &[]);
    edit(dir, "    7\n", "    3 + 4\n");
    edit(dir, "    x + 1\n", "    x + 2 - 1\n");
    // The first run after the edit marks only the tests that it ran.
    assert_eq!(reaching(dir, "alone"), ["c", "slow_alone"]);
    let data = json(dir, &["--changed", "--reaches", "one"]);
    assert_eq!(ran(&data), ["ab"]);
    let data = json(dir, &["--changed", "--reaches", "helper"]);
    assert_eq!(ran(&data), ["a", "slow"]);
    // Those three passed with this code.
    let left = ran(&json(dir, &["--changed"]));
    assert!(
        !left
            .iter()
            .any(|name| ["a", "ab", "c"].contains(&name.as_str())),
        "{left:?}"
    );
    // Reached, but not changed.
    let (code, all) = text(dir, &["--changed", "--reaches", "helper"]);
    assert_eq!(code, 0, "{all}");
    assert!(
        all.starts_with("3 of 8 tests reach `app::helper`\n"),
        "{all}"
    );
    assert!(
        all.contains("; 5 skipped (not reaching it); 2 skipped (unchanged)\n"),
        "{all}"
    );
    // New calls and a call that is gone.
    edit(dir, "    3 + 4\n", "    helper(6)\n");
    edit(dir, "assert_eq(helper(1), 2)", "assert_eq(1 + 1, 2)");
    assert_eq!(reaching(dir, "helper"), ["ab", "c", "slow", "slow_alone"]);
    // Nothing changed since: the same answer.
    assert_eq!(reaching(dir, "helper"), ["ab", "c", "slow", "slow_alone"]);
    // A failure is remembered.
    edit(dir, "assert_eq(alone(), 7)", "assert_eq(alone(), 8)");
    for flags in [&["--reaches", "alone"][..], &["--changed", "app::c"]] {
        let (code, all) = text(dir, flags);
        assert_eq!(code, 1, "{all}");
        assert!(all.contains("test app::c ... FAILED"), "{all}");
    }
}

/// Every way to a function but a plain call: test `x<n>` reaches `f<n>`.
const WAYS: &str = r#"use std::collections::HashMap
use std::ops::Add

fn main() {}

struct Handlers {
    run: fn() -> i64
    more: Option<fn() -> i64>
}

fn f1() -> i64 { 1 }
fn f2() -> i64 { 2 }
static HANDLERS: Handlers = Handlers { run: f1, more: Some(f2) }

#[test]
fn x1() {
    assert_eq((HANDLERS.run)(), 1)
}

#[test]
fn x2() {
    assert_eq((HANDLERS.more.unwrap())(), 2)
}

const fn f3() -> usize { 3 }
trait Sized3 {
    const N: usize
}
struct Three
impl Sized3 for Three {
    const N: usize = f3()
}
fn size_of3<T>() -> usize where T: Sized3 {
    T::N
}

#[test]
fn x3() {
    assert_eq(size_of3::<Three>(), 3)
}

struct K {
    v: usize
}
impl K {
    const fn f4(&self) -> usize { self.v }
}
const KK: K = K { v: 4 }

#[test]
fn x4() {
    let r = &KK.f4()
    assert_eq(*r, 4)
}

const fn f5() -> usize { 5 }
struct W<const N: usize> {
    d: [u8; N]
}
impl<const N: usize> W<N> {
    fn len(&self) -> usize { N }
}

#[test]
fn x5() {
    let w = W::<{ f5() }> { d: [0; 5] }
    assert_eq(w.len(), 5)
}

const fn f6() -> i64 { 6 }
const SIX: i64 = f6()
fn pick(x: i64) -> bool {
    match x {
        SIX => true
        _ => false
    }
}

#[test]
fn x6() {
    assert(pick(6))
}

const fn f7() -> isize { 7 }
enum E7 {
    A = f7()
    B
}

#[test]
fn x7() {
    assert_eq(E7::B as i64, 8)
}

const fn f8() -> usize { 8 }
type Eight = [u8; f8()]
fn eight(x: &Eight) -> usize { x.len() }

#[test]
fn x8() {
    assert_eq(eight(&[1; 8]), 8)
}

struct V {
    a: i64
}
impl Add for V {
    type Output = V
    fn add(self, o: V) -> V { V { a: self.a + o.a } }
}

#[test]
fn x9() {
    assert_eq((V { a: 1 } + V { a: 2 }).a, 3)
}

impl std::fmt::Display for V {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { write!(f, "{}", self.a) }
}
impl std::fmt::Debug for V {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { write!(f, "d{}", self.a) }
}

#[test]
fn x10() {
    assert_eq(format("{}", V { a: 3 }), "3")
}

#[test]
fn x10b() {
    assert_eq(format("{:?}", V { a: 3 }), "d3")
}

fn f11() -> i64 {
    fn inner() -> i64 { 11 }
    let f = fn() { inner() }
    f()
}

#[test]
fn x11() {
    let h = std::thread::spawn(fn() { f11() })
    assert_eq(h.join().unwrap(), 11)
}

fn f12(x: &i64) -> i64 { *x }

#[test]
fn x12() {
    let mut m: HashMap<i64, Box<dyn Fn(&i64) -> i64>> = HashMap::new()
    m.insert(1, Box::new(f12))
    assert_eq(m[&1](&12), 12)
}

struct Multi<T> {
    t: T
}
impl Multi<i32> {
    fn go(&self) -> i64 { 1 }
}
impl Multi<i64> {
    fn go(&self) -> i64 { 2 }
}

#[test]
fn x13() {
    assert_eq(Multi { t: 1i32 }.go(), 1)
}

#[test]
fn x14() {
    assert_eq(Multi { t: 1i64 }.go(), 2)
}

const TABLE: [fn() -> i64; 2] = [f15, f15]
fn f15() -> i64 { 15 }

#[test]
fn x15() {
    let mut n = 0
    for f in TABLE.iter() {
        n += f()
    }
    assert_eq(n, 30)
}

const fn f16() -> i64 { 16 }
static S16: i64 = f16()
fn reads16() -> i64 { S16 }

#[test]
fn x16() {
    assert_eq(reads16(), 16)
}

/// Adds.
///
/// ```shiba
/// assert_eq(f17(), 17)
/// ```
pub fn f17() -> i64 { 17 }

const fn f18() -> i64 { 18 }
const EIGHTEEN: i64 = f18()
struct D18 {
    x: i64
}
impl Default for D18 {
    fn default() -> D18 { D18 { x: EIGHTEEN } }
}
#[test]
fn x18() {
    let d: D18 = Default::default()
    assert_eq(d.x, 18)
}
"#;

#[test]
fn every_way_to_a_function_counts() {
    let dir = package("", &[("main.shiba", WAYS)]);
    let dir = dir.path();
    let check = |flags: &[&str]| {
        for (function, tests) in [
            // Pointers in one static are not told apart.
            ("f1", &["x1", "x2"][..]),
            ("f2", &["x1", "x2"]),
            // Computed while compiling: a trait's constant, a constant's method, a const
            // argument, a pattern, a discriminant, a length in an alias, a static.
            ("f3", &["x3"]),
            ("f4", &["x4"]),
            ("f5", &["x5"]),
            ("f6", &["x6"]),
            ("f7", &["x7"]),
            ("f8", &["x8"]),
            ("f16", &["x16"]),
            ("f18", &["x18"]),
            ("V::add", &["x9"]),
            ("<V as Display>::fmt", &["x10"]),
            ("<V as Debug>::fmt", &["x10b"]),
            // A closure in a closure on another thread.
            ("f11", &["x11"]),
            ("f11::inner", &["x11"]),
            ("f12", &["x12"]),
            ("app::Multi<i32>::go", &["x13"]),
            ("app::Multi<i64>::go", &["x14"]),
            ("f15", &["x15"]),
            ("W::len", &["x5"]),
        ] {
            let data = json(dir, &[&["--reaches", function], flags].concat());
            assert_eq!(ran(&data), tests, "{function} {flags:?}");
        }
        // A doc test.
        let data = json(dir, &[&["--reaches", "f17"], flags].concat());
        assert_eq!(data["passed"], 1, "{data}");
    };
    check(&[]);
    if cfg!(feature = "llvm") {
        check(&["--release"]);
    }
}

/// A program of the package has functions of its own, with tests or without.
#[test]
fn a_function_of_a_bin_is_found() {
    let bins = "\n[[bin]]\nname = \"tool\"\npath = \"src/tool.shiba\"\n\n[[bin]]\nname = \"plain\"\npath = \"src/plain.shiba\"\n";
    let main = "use util::shared\n\nfn own() -> i64 {\n    shared()\n}\n\nfn main() {}\n\n#[test]\nfn a() {\n    assert_eq(own(), 1)\n}\n";
    let tool = "use util::shared\n\nfn own() -> i64 {\n    shared()\n}\n\nfn main() {}\n\n#[test]\nfn b() {\n    assert_eq(own(), 1)\n}\n";
    let plain = "fn hidden() -> i64 {\n    1\n}\n\nfn main() {\n    println(\"{}\", hidden())\n}\n";
    let dir = package(
        bins,
        &[
            ("main.shiba", main),
            ("tool.shiba", tool),
            ("plain.shiba", plain),
            ("util.shiba", "pub fn shared() -> i64 {\n    1\n}\n"),
        ],
    );
    let dir = dir.path();
    assert_eq!(reaching(dir, "util::shared"), ["a", "b"]);
    assert_eq!(reaching(dir, "app::own"), ["a"]);
    assert_eq!(reaching(dir, "tool::own"), ["b"]);
    let (code, all) = text(dir, &["--reaches", "own"]);
    assert_eq!(code, 2, "{all}");
    assert!(all.contains("\n  app::own\n  tool::own\n"), "{all}");
    let (code, all) = text(dir, &["--reaches", "hidden"]);
    assert_eq!(code, 0, "{all}");
    assert!(
        all.starts_with("no test reaches `plain::hidden`\n"),
        "{all}"
    );
    // Nor has any program a test.
    for (name, code) in [("main", main), ("tool", tool)] {
        let code = code.split("#[test]").next().expect("text");
        fs::write(dir.join(format!("src/{name}.shiba")), code).expect("source");
    }
    let (code, all) = text(dir, &["--reaches", "hidden"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.contains("no test reaches `plain::hidden`"), "{all}");
}

/// A test whose reach is not known runs, and the output names it.
#[test]
fn a_test_whose_reach_is_not_known_runs() {
    let main = "import c \"low.h\" as low\n\nfn helper(x: i64) -> i64 {\n    x * 2\n}\n\n#[export]\nfn high(x: i64) -> i64 {\n    helper(x)\n}\n\nfn other() -> i64 {\n    1\n}\n\nfn main() {}\n\n#[test]\nfn through_c() {\n    assert_eq(unsafe { low::low_calls(2) }, 5)\n}\n\n#[test]\nfn direct() {\n    assert_eq(helper(1) + other(), 3)\n}\n\n#[test]\nfn alone() {\n    assert_eq(1 + 1, 2)\n}\n";
    let dir = package(
        "\n[dependencies.c]\nlow = { header = \"low.h\", sources = [\"low.c\"] }\n",
        &[("main.shiba", main)],
    );
    let dir = dir.path();
    fs::write(dir.join("low.h"), "long long low_calls(long long x);\n").expect("header");
    let code = "#include \"low.h\"\nextern long long high(long long x);\nlong long low_calls(long long x) { return high(x) + 1; }\n";
    fs::write(dir.join("low.c"), code).expect("source");
    let data = json(dir, &["--reaches", "helper"]);
    assert_eq!(ran(&data), ["through_c", "direct"]);
    assert_eq!(data["reaches"]["tests"], 1, "{data}");
    assert_eq!(data["reaches"]["unknown"][0], "app::through_c", "{data}");
    let (_, all) = text(dir, &["--reaches", "helper"]);
    let note = "run too, as what they reach is not known: app::through_c\n";
    assert!(all.contains(note), "{all}");
    // C calls only what is exported.
    assert_eq!(reaching(dir, "other"), ["direct"]);
    // Without the record of what uses what, every test runs.
    let output = run_with(dir, &["--reaches", "other"], &[("SHIBA_INCREMENTAL", "0")]);
    let all = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{all}");
    assert!(
        all.starts_with("no test is known to reach `app::other`\n"),
        "{all}"
    );
    assert!(
        all.contains("app::through_c, app::direct, app::alone\n"),
        "{all}"
    );
    assert!(all.contains("3 passed"), "{all}");
}

/// What a started program calls is not seen, so such a test is named when it is left out.
#[test]
fn a_skipped_test_that_starts_a_program_is_named() {
    let main = "fn f() -> i64 {\n    1\n}\n\nfn main() {}\n\n#[test]\nfn a() {\n    assert_eq(f(), 1)\n}\n\n#[test]\nfn starts() {\n    assert(std::process::Command::new(\"no-such-program\").status().is_err())\n}\n";
    let dir = package("", &[("main.shiba", main)]);
    let (code, all) = text(dir.path(), &["--reaches", "f"]);
    assert_eq!(code, 0, "{all}");
    let note = "skipped, but the programs they start may call it: app::starts\n";
    assert!(all.contains(note), "{all}");
    assert!(all.contains("1 passed"), "{all}");
}

/// `std` functions that the compiler expands in place are found by the code that names them, or
/// the tests that may use them run as not known.
#[test]
fn a_function_the_compiler_expands_is_not_missed() {
    let main = "fn main() {}\n\n#[test]\nfn prints() {\n    println(\"a {}\", 1)\n}\n\n#[test]\nfn eprints() {\n    eprint(\"a\")\n}\n\n#[test]\nfn formats() {\n    let _ = format(\"{}\", 2)\n}\n\n#[test]\nfn ranges() {\n    let mut n = 0\n    for i in 0..3 {\n        n += i\n    }\n    if n != 3 {\n        std::process::exit(1)\n    }\n}\n\n#[test]\nfn walks() {\n    let v: Vec<i64> = vec![1, 2]\n    for (_, _) in v.iter().enumerate() {}\n}\n\n#[test]\nfn nothing() {}\n";
    let dir = package("", &[("main.shiba", main)]);
    let dir = dir.path();
    for (function, test) in [
        ("println", "prints"),
        ("eprint", "eprints"),
        ("fmt::format", "formats"),
    ] {
        let tests = reaching(dir, function);
        assert!(tests.contains(&test.to_string()), "{function}: {tests:?}");
        assert!(
            !tests.contains(&"nothing".to_string()),
            "{function}: {tests:?}"
        );
    }
    assert_eq!(reaching(dir, "println"), ["prints"]);
    for (function, test) in [
        ("<Range as Iterator>::next", "app::ranges"),
        ("[T]::iter", "app::walks"),
        ("IterExt::enumerate", "app::walks"),
    ] {
        let data = json(dir, &["--reaches", function]);
        let unknown = data["reaches"]["unknown"].as_array().expect("unknown");
        assert!(unknown.contains(&test.into()), "{function}: {data}");
        assert!(
            !unknown.contains(&"app::nothing".into()),
            "{function}: {data}"
        );
    }
}

/// The printed name, passed back, selects the same function.
#[test]
fn a_printed_name_can_be_passed_back() {
    let main = "struct X\n\ntrait Tr<T> {\n    fn go(&self, t: T) -> i64\n}\n\nimpl Tr<i32> for X {\n    fn go(&self, t: i32) -> i64 {\n        1\n    }\n}\n\nimpl Tr<i64> for X {\n    fn go(&self, t: i64) -> i64 {\n        2\n    }\n}\n\nfn main() {}\n\n#[test]\nfn a() {\n    assert_eq(X.go(1i32), 1)\n}\n\n#[test]\nfn b() {\n    assert_eq(X.go(1i64), 2)\n}\n";
    let dir = package("", &[("main.shiba", main)]);
    let dir = dir.path();
    for name in ["<X as Tr<i32>>::go", "app::<X as Tr<i32>>::go"] {
        let data = json(dir, &["--reaches", name]);
        assert_eq!(data["reaches"]["function"], "app::<X as Tr<i32>>::go");
        assert_eq!(ran(&data), ["a"]);
        let (_, all) = text(dir, &["--reaches", name]);
        assert!(all.contains("reach `app::<X as Tr<i32>>::go`\n"), "{all}");
    }
    for name in ["go", "<X as Tr>::go", "Tr::go"] {
        let (code, all) = text(dir, &["--reaches", name]);
        assert_eq!(code, 2, "{all}");
        let list = "\n  app::<X as Tr<i32>>::go\n  app::<X as Tr<i64>>::go\n";
        assert!(all.contains(list), "{all}");
    }
}

/// With a filter the main program may not be built, and the output says so.
#[test]
fn a_program_that_was_not_searched_is_named() {
    let dir = package(
        "\n[dependencies]\ndep = { path = \"dep\" }\n\n[[bin]]\nname = \"tool\"\npath = \"src/tool.shiba\"\n",
        &[
            ("main.shiba", "fn calc() -> i64 {\n    1\n}\n\nfn main() {}\n\n#[test]\nfn a() {\n    assert_eq(calc(), 1)\n}\n"),
            ("tool.shiba", "fn main() {}\n\n#[test]\nfn b() {\n    assert_eq(dep::calc(), 2)\n}\n"),
        ],
    );
    let dir = dir.path();
    fs::create_dir_all(dir.join("dep/src")).expect("dep");
    let manifest = "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n";
    fs::write(dir.join("dep/shiba.toml"), manifest).expect("dep manifest");
    let lib = "pub fn calc() -> i64 {\n    2\n}\n";
    fs::write(dir.join("dep/src/lib.shiba"), lib).expect("dep");
    let note = "programs without a selected test, not searched for the name: app\n";
    let (_, all) = text(dir, &["--reaches", "calc", "tool"]);
    assert!(all.contains("reach `dep::calc`\n"), "{all}");
    assert!(all.contains(note), "{all}");
    let data = json(dir, &["--reaches", "calc", "tool"]);
    assert_eq!(data["reaches"]["programs_not_searched"][0], "app", "{data}");
    // All programs are searched, or the whole path leaves no doubt.
    let (_, all) = text(dir, &["--reaches", "calc"]);
    assert!(all.contains("reach `app::calc`\n"), "{all}");
    assert!(!all.contains("not searched"), "{all}");
    let (_, all) = text(dir, &["--reaches", "dep::calc", "tool"]);
    assert!(!all.contains("not searched"), "{all}");
}

/// C code may start a program, if the binary imports what does.
#[test]
#[cfg(unix)] // `system` is not an import of its own on Windows
fn a_skipped_test_whose_c_code_may_start_a_program_is_named() {
    let main = "import c \"low.h\" as low\n\nfn f() -> i64 {\n    1\n}\n\nfn main() {}\n\n#[test]\nfn a() {\n    assert_eq(f(), 1)\n}\n\n#[test]\nfn in_c() {\n    let _ = unsafe { low::low() }\n}\n\nstatic CALLS: fn() = fn() {\n    let _ = unsafe { low::low() }\n}\n\n#[test]\nfn in_static() {\n    CALLS()\n}\n\n#[test]\nfn plain() {}\n";
    let dir = package(
        "\n[dependencies.c]\nlow = { header = \"low.h\", sources = [\"low.c\"] }\n",
        &[("main.shiba", main)],
    );
    let dir = dir.path();
    let skipped = |code: &str| {
        fs::write(dir.join("low.h"), "int low(void);\n").expect("header");
        fs::write(dir.join("low.c"), code).expect("source");
        json(dir, &["--reaches", "f"])["reaches"]["skipped_starting_programs"].clone()
    };
    let starts =
        "#include <stdlib.h>\n#include \"low.h\"\nint low(void) { return system(\"true\"); }\n";
    assert_eq!(
        skipped(starts),
        serde_json::json!(["app::in_c", "app::in_static"])
    );
    let quiet = "#include \"low.h\"\nint low(void) { return 1; }\n";
    assert_eq!(skipped(quiet), serde_json::json!([]));
}

#[test]
fn control_characters_of_the_name_are_not_printed() {
    let dir = package(
        "",
        &[("main.shiba", "fn main() {}\n\n#[test]\nfn a() {}\n")],
    );
    let (code, all) = text(dir.path(), &["--reaches", "no\u{1b}[31mpe"]);
    assert_eq!(code, 2, "{all}");
    assert!(all.contains("no function `no?[31mpe`"), "{all}");
    assert!(!all.contains('\u{1b}'), "{all}");
}

/// A function that a constant or a static holds has no word in the body that uses it.
const HELD: &str = r#"use std::sync::LazyLock

struct It {
    n: i64
}

impl Iterator for It {
    type Item = i64

    fn next(&mut self) -> Option<i64> {
        None
    }
}

#[derive(PartialEq)]
struct Log {
    n: i64
}

struct Table {
    step: fn(&mut It) -> Option<i64>
}

static TABLE: Table = Table { step: It::next }
static PLAIN: fn(&mut It) -> Option<i64> = It::next
const NX: fn(&mut It) -> Option<i64> = It::next
const AGAIN: Table = Table { step: NX }
const SAME: fn(&Log, &Log) -> bool = Log::eq

const fn pick() -> fn(&mut It) -> Option<i64> {
    It::next
}

const PICKED: fn(&mut It) -> Option<i64> = pick()

trait Step {
    const STEP: fn(&mut It) -> Option<i64>
}

impl Step for It {
    const STEP: fn(&mut It) -> Option<i64> = It::next
}

impl It {
    const OWN: fn(&mut It) -> Option<i64> = It::next
}

static LAZY: LazyLock<i64> = LazyLock::new(fn() {
    let mut it = It { n: 0 }
    let mut n = 0
    for i in 0..3 {
        n += i
        let _ = NX(&mut it)
    }
    n
})
const CF: fn() = fn() {
    let mut it = It { n: 0 }
    for _ in 0..3 {
        let _ = NX(&mut it)
    }
}
static SF: fn() = fn() {
    let mut it = It { n: 0 }
    for _ in 0..3 {
        let _ = NX(&mut it)
    }
}

impl Log {
    const AF: fn() = fn() {
        let mut it = It { n: 0 }
        for _ in 0..3 {
            let _ = NX(&mut it)
        }
    }
    const EQ: fn(i64) -> bool = fn(a: i64) -> bool {
        let l = Log { n: 1 }
        SAME(&l, &l) && a == a
    }
}

static PRINTS: fn() = fn() {
    eprint("a")
}

fn main() {}

#[test]
fn by_table() {
    let mut it = It { n: 0 }
    for _ in 0..3 {
        let _ = (TABLE.step)(&mut it)
    }
}

#[test]
fn by_static() {
    let mut it = It { n: 0 }
    for _ in 0..3 {
        let _ = PLAIN(&mut it)
    }
}

#[test]
fn by_const() {
    let mut it = It { n: 0 }
    for _ in 0..3 {
        let _ = NX(&mut it)
    }
}

#[test]
fn by_const_of_const() {
    let mut it = It { n: 0 }
    for _ in 0..3 {
        let _ = (AGAIN.step)(&mut it)
    }
}

#[test]
fn by_const_fn() {
    let mut it = It { n: 0 }
    for _ in 0..3 {
        let _ = PICKED(&mut it)
    }
}

#[test]
fn by_own_const() {
    let mut it = It { n: 0 }
    for _ in 0..3 {
        let _ = (It::OWN)(&mut it)
    }
}

#[test]
fn by_impl_const() {
    let mut it = It { n: 0 }
    for _ in 0..3 {
        let _ = (It::STEP)(&mut it)
    }
}

#[test]
fn in_closure() {
    let mut it = It { n: 0 }
    let mut f = || {
        for _ in 0..3 {
            let _ = NX(&mut it)
        }
    }
    f()
}

#[test]
fn by_operator() {
    let l = Log { n: 1 }
    let a = 1
    if !SAME(&l, &l) || !(a == a) {
        std::process::exit(1)
    }
}

#[test]
fn by_lazy_closure() {
    let _ = *LAZY
}

#[test]
fn by_const_closure() {
    CF()
}

#[test]
fn by_static_closure() {
    SF()
}

#[test]
fn by_own_const_closure() {
    (Log::AF)()
}

#[test]
fn by_operator_in_closure() {
    let _ = (Log::EQ)(1)
}

#[test]
fn by_printing_closure() {
    PRINTS()
}

#[test]
fn no_word() {
    let mut it = It { n: 0 }
    let _ = NX(&mut it)
}

#[test]
fn nothing() {}
"#;

#[test]
fn a_function_held_by_a_constant_hides_no_expanded_one() {
    let dir = package("", &[("main.shiba", HELD)]);
    let held = [
        "app::by_table",
        "app::by_static",
        "app::by_const",
        "app::by_const_of_const",
        "app::by_const_fn",
        "app::by_own_const",
        "app::by_impl_const",
        "app::in_closure",
        "app::by_lazy_closure",
        "app::by_const_closure",
        "app::by_static_closure",
        "app::by_own_const_closure",
    ];
    let profiles = [&[][..], &["--release"]];
    for release in profiles
        .into_iter()
        .take(1 + usize::from(cfg!(feature = "llvm")))
    {
        let run = |name| json(dir.path(), &[&["--reaches", name], release].concat());
        let unknown = |name| run(name)["reaches"]["unknown"].clone();
        let next = unknown("<Range as Iterator>::next");
        assert_eq!(next, serde_json::json!(held));
        let eq = unknown("std::cmp::<i64 as PartialEq>::eq");
        let eq = eq.as_array().expect("unknown");
        // `std`'s own code compares too, so others may be there.
        for test in ["app::by_operator", "app::by_operator_in_closure"] {
            assert!(eq.contains(&test.into()), "{eq:?}");
        }
        assert!(!eq.contains(&"app::by_const_closure".into()), "{eq:?}");
        assert_eq!(ran(&run("eprint")), ["by_printing_closure"]);
    }
}
