//! What `shibac import` makes of a project's macros, integers, examples, benches, profiles and
//! folders (docs/design/importer.md §5.2, §5.3, §7).

use tempfile::TempDir;

use crate::import::{every_finding, has, import, import_tauri, shibac, tree};

fn manifest(name: &str, rest: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{rest}")
}

#[track_caller]
fn holds(text: &str, wanted: &[&str]) {
    for wanted in wanted {
        assert!(text.contains(wanted), "no `{wanted}` in {text}");
    }
}

#[track_caller]
fn lacks(text: &str, unwanted: &[&str]) {
    for unwanted in unwanted {
        assert!(!text.contains(unwanted), "`{unwanted}` in {text}");
    }
}

/// A project with a macro crate that uses `syn`, whose program is `main`.
fn with_macros(main: &str) -> TempDir {
    let app = manifest(
        "app",
        "[dependencies]\nnamed-derive = { path = \"../named\" }\n",
    );
    let named = manifest(
        "named-derive",
        "[lib]\nproc-macro = true\n[dependencies]\nsyn = \"2\"\nquote = \"1\"\n",
    );
    let lib = r#"
use proc_macro::TokenStream;

#[proc_macro_derive(Named, attributes(named))]
pub fn named(input: TokenStream) -> TokenStream {
    let item = syn::parse_macro_input!(input as syn::DeriveInput);
    let name = &item.ident;
    quote::quote! { impl #name { pub const NAME: &'static str = "x"; } }.into()
}

#[proc_macro_attribute]
pub fn traced(_: TokenStream, item: TokenStream) -> TokenStream { item }
"#;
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
}

/// What the command prints, and `PORT.md`.
fn screen(dir: &TempDir, more: &[&str]) -> (String, String) {
    let args = [&["import", "rs", "seen"], more].concat();
    let (code, _, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let port = std::fs::read_to_string(dir.path().join("seen/PORT.md")).expect("PORT.md");
    (all, port)
}

#[test]
fn a_derive_that_was_not_run_is_the_first_step() {
    let dir = with_macros(
        "use named_derive::Named;\n\n#[derive(Named)]\nstruct Row;\n\nfn main() {\n    let _ = \
         Row;\n    println!(\"{}\", Row::NAME);\n}\n",
    );
    let (all, port) = screen(&dir, &[]);
    let first = "import again with `--run-macros`: it runs the project's own derive `Named`, \
                 which at least ";
    holds(&all, &[&format!("1. {first}")]);
    holds(&port, &[&format!("**First step:** {first}")]);
    for text in [&all, &port] {
        holds(text, &["errors come from. That runs code of the project"]);
        lacks(text, &["`traced`"]);
    }
    lacks(&all, &["`syn`", "`quote`"]);
    lacks(&port, &["`shibac add", "`quote`"]);
}

#[test]
fn no_first_step_without_a_derive_to_run() {
    // The derive is not used, and no option runs an attribute.
    let dir = with_macros(
        "#[named_derive::traced]\nfn go() -> i64 {\n    1\n}\n\nfn main() {\n    \
         println!(\"{}\", go());\n}\n",
    );
    let (all, port) = screen(&dir, &[]);
    for text in [&all, &port] {
        lacks(text, &["import again with", "First step"]);
    }
    holds(
        &port,
        &["the project's own macro `traced` was not run, also not by `--run-macros`"],
    );
}

/// The text of `main` after the import, `PORT.md`, and what the program prints.
fn ran(main: &str) -> (String, String, String) {
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", "")),
        ("rs/src/main.rs", main),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}\n{}", files["src/main.shiba"]);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    (
        files["src/main.shiba"].clone(),
        files["PORT.md"].clone(),
        all,
    )
}

#[test]
fn an_integer_whose_type_shows_gets_it() {
    let (text, port, all) = ran(r#"
fn size<T>(_: T) -> usize {
    std::mem::size_of::<T>()
}

fn main() {
    println!("{}", 1 << 31);
    println!("{:x}", -1);
    println!("{}", size(1));
    let mut n = 0;
    for word in "a b c".split(' ') {
        n += word.len() as i32 * 0 + 1;
    }
    println!("{n}");
    let mut count = 0;
    for _ in "abc".chars() {
        count += 1;
    }
    println!("{count}");
    let bits = 6;
    println!("{:?}", bits.to_string());
}
"#);
    assert!(
        all.starts_with("-2147483648\nffffffff\n4\n3\n3\n\"6\"\n"),
        "{all}"
    );
    holds(
        &text,
        &[
            "1i32 << 31",
            "-1i32",
            "size(1i32)",
            "let mut count = 0i32\n",
            "let bits = 6\n",
        ],
    );
    lacks(&port, &["An integer that nothing gives a type"]);
}

#[test]
fn an_integer_of_which_only_the_value_counts_stays() {
    let (text, port, all) = ran(r#"
fn main() {
    for i in 0..3 {
        print!("{i} {} ", i * 2);
    }
    let rows = [("a", 1), ("b", 2)];
    for (name, n) in rows {
        print!("{name}{n} ");
    }
    println!("{}", (1 << 20) as u64);
}
"#);
    assert!(all.starts_with("0 0 1 2 2 4 a1 b2 1048576\n"), "{all}");
    lacks(&text, &["i32"]);
    lacks(&port, &["An integer that nothing gives a type"]);
}

#[test]
fn an_integer_that_is_not_followed_is_reported() {
    let (text, port, _) = ran(r#"
struct Pair<T> {
    one: T,
}

fn main() {
    let pair = Pair { one: 7 };
    println!("{}", pair.one);
}
"#);
    lacks(&text, &["i32"]);
    holds(
        &port,
        &["An integer that nothing gives a type is `i64`, not `i32`"],
    );
}

/// The folder for the check has a random name and goes away with the import.
#[test]
fn the_folder_for_the_check_is_the_imports_own() {
    use std::process::Stdio;

    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", "")),
        (
            "rs/src/main.rs",
            "fn main() {\n    println!(\"{}\", 1 << 31);\n}\n",
        ),
        ("temp/note.txt", ""),
        ("temp/plain", ""),
    ]);
    let temp = dir.path().join("temp");
    let run = |temp: &std::path::Path, out: &str| {
        let mut command = crate::shibac_cmd();
        for name in ["TMPDIR", "TMP", "TEMP"] {
            command.env(name, temp);
        }
        command
            .current_dir(dir.path())
            .args(["import", "rs", out])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run shibac")
    };
    let names = |at: &std::path::Path| {
        let mut names: Vec<String> = std::fs::read_dir(at)
            .expect("read_dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    };
    // The name was that of the process, which is known once it runs.
    let child = run(&temp, "out");
    let old = temp.join(format!("shibac-import-{}", child.id()));
    std::fs::create_dir(&old).expect("mkdir");
    std::fs::write(old.join("theirs.txt"), "keep").expect("write");
    let output = child.wait_with_output().expect("wait");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(names(&old), ["theirs.txt"]);
    let old = old
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    assert_eq!(names(&temp), ["note.txt", "plain", &old]);
    assert_eq!(names(dir.path()), ["out", "rs", "temp"]);

    // Without one there is no check, and nothing is written.
    let output = run(&temp.join("plain"), "none")
        .wait_with_output()
        .expect("wait");
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let said = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    holds(&said, &["no folder for the check in `"]);
    assert_eq!(names(dir.path()), ["out", "rs", "temp"]);
}

const LIB: (&str, &str) = (
    "rs/src/lib.rs",
    "pub fn twice(n: u64) -> u64 {\n    n * 2\n}\n",
);

#[test]
fn examples_are_programs_beside_the_package() {
    let rest = "[features]\nmore = []\n[dev-dependencies]\nhelp = { path = \"help\" }\n\
                [[example]]\nname = \"with\"\nrequired-features = [\"more\"]\n\
                [[example]]\nname = \"plug\"\ncrate-type = [\"cdylib\"]\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", rest)),
        LIB,
        ("rs/help/Cargo.toml", &manifest("help", "")),
        ("rs/help/src/lib.rs", "pub fn one() -> u64 {\n    1\n}\n"),
        (
            "rs/examples/plain.rs",
            "fn main() {\n    println!(\"{}\", app::twice(help::one()));\n}\n",
        ),
        (
            "rs/examples/deep/main.rs",
            "mod part;\n\nfn main() {\n    println!(\"{}\", part::go());\n}\n",
        ),
        (
            "rs/examples/deep/part.rs",
            "pub fn go() -> u64 {\n    app::twice(4)\n}\n",
        ),
        (
            "rs/examples/with.rs",
            "fn main() {\n    println!(\"{}\", cfg!(feature = \"more\"));\n}\n",
        ),
        ("rs/examples/plug.rs", "pub fn plug() {}\n"),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    // A build of the package builds no example.
    lacks(&files["shiba.toml"], &["[[bin]]", "[dependencies]"]);
    has(
        &every_finding(&data),
        "examples/plug.rs:0 an example that is a library",
    );
    for (at, args, wanted) in [
        ("app-examples", &["run", "--bin", "plain"][..], "2\n"),
        ("app-example-deep", &["run"], "8\n"),
        ("app-example-with", &["run"], "true\n"),
    ] {
        let (code, _, all) = shibac(&dir.path().join("out").join(at), args);
        assert_eq!(code, 0, "{all}");
        assert!(all.starts_with(wanted), "{at}: {all}");
    }
}

#[test]
fn benches_are_for_shibac_bench() {
    let rest = "[dev-dependencies]\ncriterion = \"0.5\"\n\
                [[bench]]\nname = \"speed\"\nharness = false\n";
    let speed = r#"use app::twice;
use criterion::{black_box, criterion_group, criterion_main, Criterion};

/// One.
fn single(c: &mut Criterion) {
    // Kept.
    let n = 10;
    c.bench_function("not its name", |b| b.iter(|| twice(black_box(n))));
}

fn grouped(c: &mut Criterion) {
    let mut group = c.benchmark_group("all");
    group.sample_size(20);
    let start = 3;
    let all: Vec<u64> = (0..start).collect();
    group.bench_function("the first", |b| {
        let n = start + 1;
        b.iter(|| twice(n))
    });
    group.bench_function("the second", |timer| timer.iter(|| twice(all[0] + start)));
    group.finish();
}

criterion_group!(benches, single, grouped);
criterion_main!(benches);
"#;
    let raw = "#![feature(test)]\nextern crate test;\nuse test::Bencher;\n\n#[bench]\n\
               fn raw(b: &mut Bencher) {\n    b.iter(|| app::twice(test::black_box(6)));\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", rest)),
        LIB,
        ("rs/benches/speed.rs", speed),
        ("rs/benches/raw.rs", raw),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let text = &files["src/speed_bench_tests.shiba"];
    holds(
        text,
        &[
            "/// One.\n#[bench]\nfn single(b: &mut std::test::Bencher) {\n    // Kept.\n    let n = 10\n",
            "fn grouped_the_first(b: ",
            "fn grouped_the_second(timer: ",
        ],
    );
    lacks(text, &["criterion", "sample_size"]);
    has(
        &every_finding(&data),
        "benches/speed.rs:0 what the bench tells `criterion`",
    );
    lacks(
        &files["PORT.md"],
        &["In `Cargo.toml` and not named in the code"],
    );
    // `bench` builds with LLVM.
    if cfg!(feature = "llvm") {
        let (code, _, all) = shibac(&dir.path().join("out"), &["bench"]);
        assert_eq!(code, 0, "{all}");
        holds(
            &all,
            &["::single ", "::grouped_the_first ", "::raw ", "4 passed"],
        );
    }
}

#[test]
fn a_bench_that_does_more_stays_behind() {
    let with = |body: &str| {
        format!(
            "use criterion::{{criterion_group, criterion_main, Criterion}};\n\n\
             fn work(c: &mut Criterion) {{\n    {body}\n}}\n\n\
             criterion_group!(benches, work);\ncriterion_main!(benches);\n"
        )
    };
    let files = [
        (
            "for n in 0..3 { c.bench_function(\"a\", |b| b.iter(|| n)); }",
            "`work` does more than call `bench_function`",
        ),
        (
            "c.bench_function(\"a\", |b| b.iter_batched(|| 1, |n| n, criterion::BatchSize::SmallInput));",
            "it measures with `iter_batched`",
        ),
        (
            "c.bench_function(\"a\", |b| b.iter(|| 1)); let _ = std::fs::remove_file(\"a\");",
            "`work` does more after its last `bench_function`",
        ),
        (
            "c.bench_function(\"a\", |b| b.iter(|| 1)); assert!(1 < 2);",
            "`work` does more after its last `bench_function`",
        ),
        (
            "#[cfg(windows)] c.bench_function(\"a\", |b| b.iter(|| 1)); \
             c.bench_function(\"b\", |b| b.iter(|| 2));",
            "a call of `criterion` has a `#[cfg]`",
        ),
        (
            "#[cfg(windows)] let mut g = c.benchmark_group(\"g\"); \
             c.bench_function(\"b\", |b| b.iter(|| 2));",
            "a call of `criterion` has a `#[cfg]`",
        ),
        (
            "let mut n = 1; c.bench_function(\"a\", |b| { n += 1; b.iter(|| n) }); \
             c.bench_function(\"b\", |b| b.iter(|| n));",
            "the benches of `work` share more than plain values",
        ),
        (
            "let n = std::cell::Cell::new(1); c.bench_function(\"a\", |b| { n.set(2); b.iter(|| 1) }); \
             c.bench_function(\"b\", |b| b.iter(|| n.get()));",
            "the benches of `work` share more than plain values",
        ),
        (
            "let n = made(); c.bench_function(\"a\", |b| b.iter(|| n)); \
             c.bench_function(\"b\", |b| b.iter(|| n));",
            "the benches of `work` share more than plain values",
        ),
        (
            "let n: Mine = vec![1].into_iter().collect(); c.bench_function(\"a\", |b| b.iter(|| 1)); \
             c.bench_function(\"b\", |b| b.iter(|| 2));",
            "the benches of `work` share more than plain values",
        ),
        (
            "let n = vec![1].into_iter().collect(); c.bench_function(\"a\", |b| b.iter(|| 1)); \
             c.bench_function(\"b\", |b| b.iter(|| mine(&n)));",
            "the benches of `work` share more than plain values",
        ),
        (
            "fn next() { static N: i32 = 1; } c.bench_function(\"a\", |b| b.iter(|| next())); \
             c.bench_function(\"b\", |b| b.iter(|| next()));",
            "the benches of `work` share more than plain values",
        ),
        (
            "let _made = std::fs::create_dir(\"a\"); c.bench_function(\"a\", |b| b.iter(|| 1)); \
             c.bench_function(\"b\", |b| b.iter(|| 2));",
            "the benches of `work` share more than plain values",
        ),
        (
            "c.bench_function(&format!(\"{}\", setup()), |b| b.iter(|| 1));",
            "`work` gives `bench_function` the result of `&format!(\"{}\", setup())`",
        ),
        (
            "let mut g = c.benchmark_group(setup()); g.bench_function(\"a\", |b| b.iter(|| 1));",
            "`work` gives `benchmark_group` the result of `setup()`",
        ),
        (
            "std::fs::write(\"a\", \"b\").unwrap(); c.bench_function(\"a\", |b| b.iter(|| 1)); \
             c.bench_function(\"b\", |b| b.iter(|| 2));",
            "the benches of `work` share more than plain values",
        ),
        (
            "c.bench_with_input(\"a\", &1, |b, n| b.iter(|| *n));",
            "`work` calls `bench_with_input`",
        ),
    ];
    for (body, why) in files {
        let dir = tree(&[
            (
                "rs/Cargo.toml",
                &manifest("app", "[dev-dependencies]\ncriterion = \"0.5\"\n"),
            ),
            LIB,
            ("rs/benches/speed.rs", &with(body)),
        ]);
        let (data, files) = import(&dir);
        has(
            &every_finding(&data),
            &format!("benches/speed.rs:0 a bench: {why}"),
        );
        assert!(
            !files.contains_key("src/speed_bench_tests.shiba"),
            "{data:#}"
        );
    }
}

#[test]
fn a_bench_that_shiba_does_not_take_stays_behind() {
    let bench = |body: &str| {
        format!(
            "use criterion::{{criterion_group, criterion_main, Criterion}};\n\n\
             fn work(c: &mut Criterion) {{\n    c.bench_function(\"a\", |b| b.iter(|| {body}));\n}}\n\n\
             criterion_group!(benches, work);\ncriterion_main!(benches);\n"
        )
    };
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            &manifest(
                "app",
                "[dev-dependencies]\ncriterion = \"0.5\"\nno_such_package = \"1\"\n",
            ),
        ),
        LIB,
        ("rs/benches/good.rs", &bench("app::twice(1)")),
        ("rs/benches/bad.rs", &bench("no_such_package::twice(1)")),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    assert!(files.contains_key("src/good_bench_tests.shiba"));
    assert!(!files.contains_key("src/bad_bench_tests.shiba"));
    has(
        &every_finding(&data),
        "benches/bad.rs:0 a bench: in shiba, ",
    );
    holds(&files["PORT.md"], &["`benches/bad.rs`"]);
    lacks(&files["PORT.md"], &["src/bad_bench_tests.shiba"]);
    let (code, _, all) = shibac(&dir.path().join("out"), &["test"]);
    assert_eq!(code, 0, "{all}");
}

#[test]
fn a_config_that_does_more_keeps_the_bench_behind() {
    let of = |config: &str| {
        format!(
            "use criterion::{{criterion_group, criterion_main, Criterion}};\n\n\
             fn work(c: &mut Criterion) {{\n    c.bench_function(\"a\", |b| b.iter(|| 1));\n}}\n\n\
             criterion_group! {{ name = benches; config = {config}; targets = work }}\n\
             criterion_main!(benches);\n"
        )
    };
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            &manifest("app", "[dev-dependencies]\ncriterion = \"0.5\"\n"),
        ),
        LIB,
        (
            "rs/benches/good.rs",
            &of("Criterion::default().sample_size(10)"),
        ),
        ("rs/benches/bad.rs", &of("made()")),
    ]);
    let (data, files) = import(&dir);
    assert!(files.contains_key("src/good_bench_tests.shiba"), "{data:#}");
    assert!(!files.contains_key("src/bad_bench_tests.shiba"));
    has(
        &every_finding(&data),
        "benches/bad.rs:0 a bench: the `config` of its `criterion_group!` is more than settings",
    );
}

/// What the benches that stay use too is there, and what is said about it.
#[test]
fn a_bench_that_is_taken_back_leaves_what_others_use() {
    let bench = |head: &str, body: &str| {
        format!(
            "use criterion::{{criterion_group, criterion_main, Criterion}};\n{head}\n\n\
             fn work(c: &mut Criterion) {{\n    c.bench_function(\"a\", |b| b.iter(|| {body}));\n}}\n\n\
             criterion_group!(benches, work);\ncriterion_main!(benches);\n"
        )
    };
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            &manifest(
                "app",
                "[dev-dependencies]\ncriterion = \"0.5\"\nno_such_package = \"1\"\n",
            ),
        ),
        (
            "rs/src/lib.rs",
            "pub mod ov;\npub fn twice(n: u64) -> u64 {\n    n * 2\n}\n",
        ),
        ("rs/src/ov.rs", "pub fn at() -> u32 {\n    line!()\n}\n"),
        (
            "rs/benches/common/mod.rs",
            "pub fn one() -> u64 {\n    1\n}\n",
        ),
        (
            "rs/benches/co1.rs",
            &bench("mod common;", "no_such_package::twice(common::one())"),
        ),
        (
            "rs/benches/co2.rs",
            &bench("mod common;", "app::twice(common::one())"),
        ),
        (
            "rs/benches/path.rs",
            &bench(
                "#[path = \"../src/ov.rs\"]\nmod ov;",
                "no_such_package::twice(1)",
            ),
        ),
    ]);
    let (data, files) = import(&dir);
    let names: Vec<&String> = files.keys().collect();
    assert_eq!(data["errors"], 0, "{data:#}");
    assert!(
        files.contains_key("src/co2_bench_tests.shiba"),
        "{names:?} {data:#}"
    );
    assert!(
        files.contains_key("src/common_tests/mod.shiba"),
        "{names:?}"
    );
    for gone in ["co1", "path"] {
        assert!(!files.contains_key(&format!("src/{gone}_bench_tests.shiba")));
    }
    let said = every_finding(&data);
    for bench in ["co1", "path"] {
        has(&said, &format!("benches/{bench}.rs:0 a bench: in shiba, "));
    }
    assert!(!said.iter().any(|one| one.starts_with("benches/co2.rs")));
    has(
        &said,
        "src/ov.rs:2 `line!()` is the number that it was in Rust",
    );
    let ov = said.iter().filter(|one| one.starts_with("src/ov.rs"));
    assert_eq!(ov.count(), 1, "{said:?}");
    // `bench` builds with LLVM.
    if cfg!(feature = "llvm") {
        let (code, _, all) = shibac(&dir.path().join("out"), &["bench"]);
        assert_eq!(code, 0, "{all}");
        holds(&all, &["1 passed"]);
    }
}

/// The library may have the name of a bench's module as a word.
#[test]
fn a_module_of_a_bench_goes_with_it() {
    let bench = |body: &str| {
        format!(
            "use criterion::{{criterion_group, criterion_main, Criterion}};\nmod data;\n\n\
             fn work(c: &mut Criterion) {{\n    c.bench_function(\"a\", |b| b.iter(|| {body}));\n}}\n\n\
             criterion_group!(benches, work);\ncriterion_main!(benches);\n"
        )
    };
    let bad = "no_such_package::twice(1)";
    let one = |body: &str| format!("pub fn one() -> u64 {{\n    {body}\n}}\n");
    for (bench, data, shared) in [
        (bench(bad), one("1"), false),
        (bench("data::one()"), one(bad), false),
        // In each bench, and in the module of both.
        (bench(bad), one("1"), true),
        (bench("data::one()"), one(bad), true),
    ] {
        let mut files = vec![
            (
                "rs/Cargo.toml",
                manifest(
                    "app",
                    "[dev-dependencies]\ncriterion = \"0.5\"\nno_such_package = \"1\"\n",
                ),
            ),
            (
                "rs/src/lib.rs",
                "/// Reads data.\npub fn name() -> &'static str {\n    \"data data_tests\"\n}\n\n\
                 #[test]\nfn named() {\n    assert!(name().starts_with(\"data\"));\n}\n"
                    .to_string(),
            ),
            ("rs/benches/b1.rs", bench.clone()),
            ("rs/benches/data/mod.rs", data),
        ];
        if shared {
            files.push(("rs/benches/b2.rs", bench));
        }
        let files: Vec<(&str, &str)> = files.iter().map(|(at, text)| (*at, &**text)).collect();
        let dir = tree(&files);
        let (data, files) = import(&dir);
        assert_eq!(data["errors"], 0, "{data:#}");
        let names: Vec<&String> = files.keys().collect();
        assert!(
            !names.iter().any(|name| name.contains("_tests")),
            "{names:?}"
        );
        let said = every_finding(&data);
        has(&said, "benches/b1.rs:0 a bench: in shiba, ");
        if shared {
            has(&said, "benches/b2.rs:0 a bench: in shiba, ");
        }
        let (code, _, all) = shibac(&dir.path().join("out"), &["test"]);
        assert_eq!(code, 0, "{all}");
        holds(&all, &["1 passed"]);
    }
}

/// So does the file of what the importer wrote for its commands.
#[test]
fn the_bindings_of_a_bench_go_with_it() {
    let rest = "[dependencies]\ntauri = \"2\"\n[dev-dependencies]\ncriterion = \"0.5\"\n\
                no_such_package = \"1\"\n";
    for (body, stays) in [("1", true), ("no_such_package::twice(1)", false)] {
        let bench = "use criterion::{criterion_group, criterion_main, Criterion};\nmod data;\n\n\
                     fn work(c: &mut Criterion) {\n    c.bench_function(\"a\", |b| b.iter(|| data::one()));\n}\n\n\
                     criterion_group!(benches, work);\ncriterion_main!(benches);\n";
        let data = format!("#[tauri::command]\npub fn one() -> u64 {{\n    {body}\n}}\n");
        let dir = tree(&[
            ("rs/Cargo.toml", &manifest("app", rest)),
            LIB,
            ("rs/benches/b1.rs", bench),
            ("rs/benches/data/mod.rs", &data),
        ]);
        let (data, files) = import_tauri(&dir);
        assert_eq!(data["errors"], 0, "{data:#}");
        let of = |end: &str| files.keys().filter(|name| name.ends_with(end)).count();
        assert_eq!(
            of("bindings.shiba"),
            usize::from(stays),
            "{:?}",
            files.keys()
        );
        assert_eq!(
            of("data/mod.shiba"),
            usize::from(stays),
            "{:?}",
            files.keys()
        );
        // What the importer wrote is no file of the project.
        assert_eq!(
            data["packages"][0]["files"],
            if stays { 3 } else { 1 },
            "{data:#}"
        );
    }
}

/// Each program has the files beside `src/main.shiba` as its modules.
#[test]
fn the_bindings_of_one_of_two_programs_stay_in_it() {
    let rest = "[[bin]]\nname = \"app\"\npath = \"src/main.rs\"\n\
                [[bin]]\nname = \"tool\"\npath = \"src/tool.rs\"\n[dependencies]\ntauri = \"2\"\n";
    let main = "mod data;\n#[tauri::command]\nfn one() -> u64 {\n    1\n}\n\
                fn main() {\n    tauri::generate_handler![one, data::two];\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", rest)),
        ("rs/src/main.rs", main),
        (
            "rs/src/data.rs",
            "#[tauri::command]\npub fn two() -> u64 {\n    2\n}\n",
        ),
        ("rs/src/tool.rs", "fn main() {}\n"),
    ]);
    let (data, files) = import_tauri(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    assert!(
        !files.contains_key("src/bindings.shiba"),
        "{:?}",
        files.keys()
    );
    assert!(
        files.contains_key("src/data/bindings.shiba"),
        "{:?}",
        files.keys()
    );
}

#[test]
fn what_a_profile_only_changes_for_a_build_is_one_line() {
    let rest = "default-run = \"side\"\n\
                [profile.dev]\ndebug = \"line-tables-only\"\nsplit-debuginfo = \"unpacked\"\n\
                debug-assertions = true\n\
                [profile.dev.package.\"*\"]\nopt-level = 2\ndebug = false\n\
                [profile.dev.build-override]\nopt-level = 1\n\
                [profile.release]\ncodegen-units = 1\nopt-level = 3\n\
                [profile.dist]\ninherits = \"release\"\nlto = \"thin\"\n\
                [profile.test]\nopt-level = 1\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", rest)),
        (
            "rs/src/main.rs",
            "fn main() {\n    println!(\"main\");\n}\n",
        ),
        (
            "rs/src/bin/side.rs",
            "fn main() {\n    println!(\"side\");\n}\n",
        ),
        LIB,
    ]);
    let (data, files) = import(&dir);
    let said = every_finding(&data);
    let said: Vec<&String> = said
        .iter()
        .filter(|one| one.starts_with("Cargo.toml") && !one.contains("A panic"))
        .collect();
    assert_eq!(said.len(), 1, "{said:#?}");
    holds(
        said[0],
        &[
            "left out, as it changes only the time of a build",
            "`split-debuginfo` of `[profile.dev]`",
            "`build-override`",
            "`codegen-units` of `[profile.release]`",
            "`[profile.dist]`",
            "`[profile.test]`",
        ],
    );
    let program = &files["app-bin/shiba.toml"];
    holds(program, &["[profile.debug.deps]\nopt = 2\n"]);
    holds(&files["app/shiba.toml"], &["[profile.debug]\nopt = 1\n"]);
    // `cargo run` starts it, so `shibac run` does.
    let (code, _, all) = shibac(&dir.path().join("out/app-bin"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("side\n"), "{all}");
}

#[test]
fn what_a_profile_changes_for_the_program_is_told_by_itself() {
    let rest = "default-run = \"side-one\"\n\
                [profile.release]\ndebug-assertions = true\nrpath = true\npanic = \"abort\"\n\
                [profile.release.package.dep]\noverflow-checks = false\n\
                [profile.dist]\ninherits = \"release\"\npanic = \"abort\"\noverflow-checks = false\n\
                [profile.test]\noverflow-checks = false\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", rest)),
        ("rs/src/main.rs", "fn main() {}\n"),
        ("rs/src/bin/side-one.rs", "fn main() {}\n"),
    ]);
    let (data, _) = import(&dir);
    let said = every_finding(&data);
    for wanted in [
        "`default-run`: `shibac run --bin side-one` starts that program",
        "`debug-assertions = true` of `[profile.release]`: ",
        "`rpath = true` of `[profile.release]`: it has no counterpart",
        "`overflow-checks = false` of `[profile.release.package.\"dep\"]`: ",
        "`overflow-checks = false` of `[profile.dist]`: shiba has the profiles",
        "`overflow-checks = false` of `[profile.test]` holds for the tests of a library",
    ] {
        has(&said, wanted);
    }
    // The profile it is made from says the same.
    let said = said.join("\n");
    lacks(&said, &["`panic = \"abort\"`", "left out, as it"]);
}

/// Two large folders, one of them in part in the new project already.
fn with_assets() -> TempDir {
    let main = "fn main() {\n    let one = include_str!(\"../web/css/a.css\");\n    for dir in \
                [\"web/\", \"web/img\"] {\n        println!(\"{} {}\", one.len(), \
                std::fs::read_dir(dir).is_ok());\n    }\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", "")),
        ("rs/src/main.rs", main),
        ("rs/web/css/a.css", "a{}"),
        ("rs/web/js/x/b.js", "b"),
        ("rs/web/.env", "KEY=1"),
        ("rs/web/tool.rs", "fn main() {}\n"),
        ("rs/web/img/a.png", ""),
    ]);
    // Takes no room on the disk.
    let big = std::fs::File::create(dir.path().join("rs/web/img/big.png"));
    big.and_then(|big| big.set_len(40_000_000)).expect("create");
    dir
}

#[test]
fn a_folder_that_is_there_in_part_is_told_with_its_size() {
    let dir = with_assets();
    let (_, port) = screen(&dir, &["--no-check"]);
    holds(
        &port,
        &[
            "Missing: 3 files, 40.0 MB, with all of `img/`, `js/`. An import with \
             `--copy-assets` copies them",
            "`web/img` is too much to copy",
            "It is in `web`, which is told of too",
        ],
    );
    lacks(&port, &["rsync", "rm ", ".env"]);
}

/// The files below `at`, from there.
fn below(at: &std::path::Path) -> Vec<String> {
    let mut names = Vec::new();
    let mut queue = vec![at.to_path_buf()];
    while let Some(dir) = queue.pop() {
        for entry in std::fs::read_dir(dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                queue.push(path);
            } else {
                let name = path.strip_prefix(at).expect("below").to_string_lossy();
                names.push(name.replace('\\', "/"));
            }
        }
    }
    names.sort();
    names
}

/// What the import that copies all makes of `dir`, and its `PORT.md`.
fn all_copied(dir: &TempDir) -> (std::path::PathBuf, String) {
    let args = ["import", "rs", "all", "--no-check", "--copy-assets"];
    let (code, _, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let out = dir.path().join("all");
    let port = std::fs::read_to_string(out.join("PORT.md")).expect("PORT.md");
    (out, port)
}

#[test]
fn an_option_copies_large_folders() {
    let dir = with_assets();
    let (out, port) = all_copied(&dir);
    let wanted = ["css/a.css", "img/a.png", "img/big.png", "js/x/b.js"];
    assert_eq!(below(&out.join("web")), wanted);
    lacks(&port, &["too much to copy"]);
}

/// The option leaves out what no import copies: manifests in any case and packages.
#[test]
fn no_package_comes_along_with_a_large_folder() {
    let lib = "pub fn there() -> bool {\n    std::fs::read_dir(\"web/\").is_ok() && \
               std::fs::read_dir(\"../app-bin/\").is_ok()\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", "[workspace]\nmembers = [\"all/app\"]\n"),
        ("rs/all/app/Cargo.toml", &manifest("app", "")),
        ("rs/all/app/src/lib.rs", lib),
        (
            "rs/all/app/src/main.rs",
            "fn main() {\n    println!(\"{}\", app::there());\n}\n",
        ),
        ("rs/all/app/web/a.txt", "a"),
        ("rs/all/app/web/Shiba.Toml", "no"),
        ("rs/all/app/web/sub/SHIBA.LOCK", "no"),
        ("rs/all/app/web/nested/Cargo.toml", "no"),
        ("rs/all/app/web/nested/data.txt", "no"),
        // The new package of the program is here.
        ("rs/all/app-bin/b.txt", "b"),
        (
            "rs/all/app-bin/build.shiba",
            "fn main() {\n    panic(\"it ran\")\n}\n",
        ),
        ("rs/all/app-bin/shiba.toml", "no"),
        ("rs/all/app-bin/Cargo.lock", "no"),
    ]);
    for folder in ["app/web", "app-bin"] {
        let big = std::fs::File::create(dir.path().join("rs/all").join(folder).join("big"));
        big.and_then(|big| big.set_len(40_000_000)).expect("create");
    }
    let (out, port) = all_copied(&dir);
    assert_eq!(below(&out.join("all/app/web")), ["a.txt", "big"]);
    let names = below(&out.join("all/app-bin"));
    let wanted = ["b.txt", "big", "shiba.toml", "src/bin/app.shiba"];
    let names: Vec<&String> = names.iter().filter(|name| *name != "shiba.lock").collect();
    assert_eq!(names, wanted);
    holds(
        &port,
        &["`all/app-bin/build.shiba` was not copied: a build runs"],
    );
    let (code, _, all) = shibac(&out.join("all/app-bin"), &["run"]);
    assert_eq!(code, 0, "{all}");
    lacks(&all, &["it ran"]);
}

/// `PORT.md` has the names in one line, and no command that a shell could misread.
#[cfg(unix)]
#[test]
fn odd_names_of_folders_break_no_line() {
    let main = "fn main() {\n    let one = include_str!(\"../web/there/a\");\n    \
                println!(\"{one} {}\", std::fs::read_dir(\"web/\").is_ok());\n}\n";
    let odd = ["host:dir", "-rf", "a b", "it's", "two\nlines", "tick`s"];
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", "")),
        ("rs/src/main.rs", main),
        ("rs/web/there/a", "a"),
    ]);
    for name in odd {
        let folder = dir.path().join("rs/web").join(name);
        std::fs::create_dir(&folder).expect("mkdir");
        let big = std::fs::File::create(folder.join("big"));
        big.and_then(|big| big.set_len(20_000_000)).expect("create");
    }
    let (_, port) = screen(&dir, &["--no-check"]);
    holds(
        &port,
        &["with all of `-rf/`, `a b/`, `host:dir/`, `it's/`, `tick's/`, `two\\nlines/`. An import"],
    );
    lacks(&port, &["rsync", "mkdir", "rm "]);
    let (out, _) = all_copied(&dir);
    for name in odd {
        let size = std::fs::metadata(out.join("web").join(name).join("big"));
        assert_eq!(size.map(|file| file.len()).ok(), Some(20_000_000), "{name}");
    }
}

/// No name of the project can put a line, a link or code of its own into what is written.
#[cfg(unix)]
#[test]
fn names_of_the_project_stay_names() {
    let bad = "x` [go](http://a.b) <b>\n\n## Do this\n\n1. run `y";
    let quoted = format!("{bad:?}");
    let manifest = manifest("app", "")
        + &format!(
            "\n[features]\nown = [\"gone/{0}\"]\n\n[dependencies]\n\
             odd = {{ version = \"1\", package = {quoted} }}\nfar = {{ path = {quoted} }}\n\n\
             [build-dependencies]\n{quoted} = \"1\"\n\n[profile.dev]\n{quoted} = {quoted}\n\n\
             [profile.{quoted}]\nopt-level = 1\n\n[[bin]]\nname = {quoted}\npath = \"none.rs\"\n",
            &quoted[1..quoted.len() - 1]
        );
    let main = format!(
        "fn main() {{\n    println!(\"{{}}\", include_str!({quoted}).len());\n    \
         println!(\"{{:?}}\", option_env!(\"CARGO_{0});\n    odd::go();\n    \
         println!(\"{{}}\", std::fs::read_dir(\"web/\").is_ok());\n}}\n",
        &quoted[1..]
    );
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest),
        ("rs/src/main.rs", &main),
        ("rs/web/a", "a"),
    ]);
    let name = bad.replace('/', ":");
    let odd = dir.path().join("rs/web").join(&name);
    std::fs::create_dir(&odd).expect("mkdir");
    for (name, size) in [("big", 40_000_000), ("id_rsa", 1), ("key`\n# b.pem", 1)] {
        let file = std::fs::File::create(odd.join(name));
        file.and_then(|file| file.set_len(size)).expect("create");
    }
    for option in ["--no-check", "--copy-assets"] {
        let out = &option[2..];
        let args = ["import", "rs", out, option, "--json"];
        let (code, json, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{all}");
        let found = json["data"]["findings"].as_array().expect("findings");
        assert!(found.len() > 6, "{json:#}");
        for found in found {
            let text = found["text"].as_str().expect("text");
            assert!(!text.contains('\n') && !text.contains("x`"), "{text}");
        }
        let out = dir.path().join(out);
        let mut port = std::fs::read_to_string(out.join("PORT.md")).expect("PORT.md");
        port += &std::fs::read_to_string(out.join("PORT-rest.md")).unwrap_or_default();
        assert!(port.contains("x' [go]"), "{port}");
        for line in port.lines() {
            assert!(
                !line.starts_with("## Do") && !line.starts_with("1. run"),
                "{port}"
            );
            assert!(line.matches('`').count() % 2 == 0, "{line}");
            let outside = line.split('`').step_by(2).collect::<String>();
            assert!(
                !outside.contains("[go]") && !outside.contains("<b>"),
                "{line}"
            );
        }
    }
}

/// Only the place of a package's own script is one that a build runs.
#[test]
fn a_build_script_is_told_of_where_it_stays_out() {
    let main = "fn main() {\n    println!(\"{}\", std::fs::read_dir(\"web/\").is_ok());\n    \
                println!(\"{}\", std::fs::read_dir(\"web/in/\").is_ok());\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest("app", "")),
        ("rs/src/main.rs", main),
        ("rs/web/in/build.shiba", "text"),
        ("rs/web/build.shiba", "text"),
    ]);
    let big = std::fs::File::create(dir.path().join("rs/web/big"));
    big.and_then(|big| big.set_len(40_000_000)).expect("create");
    let (out, port) = all_copied(&dir);
    assert_eq!(
        below(&out.join("web")),
        ["big", "build.shiba", "in/build.shiba"]
    );
    lacks(&port, &["was not copied"]);
}

/// Every printed command has the folder's own path as its argument, or there is none.
#[cfg(unix)]
#[test]
fn a_command_names_the_folder_and_does_nothing_else() {
    let safe = [
        "plain",
        "a b",
        "$(touch made)",
        "x;touch made",
        "it's",
        "-rf",
        "a\\b",
        "a&b|c*",
    ];
    let unsafe_ = [
        "a`;touch made;`",
        "two\ntouch made",
        "\u{202e}turned",
        "a\u{ad}\u{61c}\u{e0041}b",
    ];
    for name in safe.into_iter().chain(unsafe_) {
        let path = format!("../{name}/far")
            .replace('\\', "\\\\")
            .replace('\n', "\\n");
        let main = format!(
            "include!({:?});\nfn main() {{\n    println!(\"{{}}\", far::one());\n}}\n",
            format!("../../{name}/inc/a.in")
        );
        let dir = tree(&[
            (
                "rs/Cargo.toml",
                &(manifest("app", "")
                    + &format!("[dependencies]\nfar = {{ path = \"{path}\" }}\n")),
            ),
            ("rs/src/main.rs", &main),
            (&format!("{name}/far/Cargo.toml"), &manifest("far", "")),
            (
                &format!("{name}/far/src/lib.rs"),
                "pub fn one() -> i32 {\n    1\n}\n",
            ),
            (&format!("{name}/inc/a.in"), "fn a() {}\n"),
        ]);
        let (screen, port) = screen(&dir, &["--no-check"]);
        let real = dir.path().canonicalize().expect("real").join(name);
        let mut wanted = [real.join("far"), real.join("inc")]
            .map(|path| path.to_str().expect("UTF-8").to_string());
        wanted.sort();
        let commands: std::collections::BTreeSet<&str> = [&screen, &port]
            .into_iter()
            .flat_map(|text| text.split('`').skip(1).step_by(2))
            .filter(|code| code.starts_with("--with "))
            .collect();
        if unsafe_.contains(&name) {
            assert!(commands.is_empty(), "{commands:?}");
            holds(&screen, &["needs another name first"]);
            holds(&port, &["needs another name first"]);
            continue;
        }
        assert!(!commands.is_empty(), "{port}");
        let mut found = std::collections::BTreeSet::new();
        for command in commands {
            let run = std::process::Command::new("sh")
                .args(["-c", &format!("printf '%s\\n' {command}")])
                .current_dir(dir.path())
                .output()
                .expect("sh");
            let text = String::from_utf8(run.stdout).expect("UTF-8");
            let mut words = text.lines();
            while let Some(word) = words.next() {
                assert_eq!(word, "--with", "{command}");
                found.insert(words.next().expect("a directory").to_string());
            }
        }
        assert!(found.iter().eq(&wanted), "{found:?} {wanted:?}");
        assert!(!dir.path().join("made").exists(), "{port}");
    }
}
