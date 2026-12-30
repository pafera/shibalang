//! What `shibac import` makes of a project's macros, integers, examples, benches, profiles and
//! folders (docs/design/importer.md §5.2, §5.3, §7).

use tempfile::TempDir;

use crate::import::{every_finding, has, import, shibac, tree};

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
    group.bench_function("the first", |b| {
        let n = start + 1;
        b.iter(|| twice(n))
    });
    group.bench_function("the second", |timer| timer.iter(|| twice(start)));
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
    let (code, _, all) = shibac(&dir.path().join("out"), &["bench"]);
    assert_eq!(code, 0, "{all}");
    holds(
        &all,
        &["::single ", "::grouped_the_first ", "::raw ", "4 passed"],
    );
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
fn a_folder_that_is_there_in_part_has_a_command() {
    let dir = with_assets();
    let (_, port) = screen(&dir, &["--no-check"]);
    holds(
        &port,
        &[
            "Missing: 3 files, 40.0 MB, with all of `img/`, `js/`; in the new project's \
             directory: `rsync -rt --ignore-existing ",
            "/rs/web'/ 'web'/`, or import with `--copy-assets`",
            "`web/img` is too much to copy",
            "the command for `web` copies it too",
        ],
    );
}

#[cfg(unix)]
#[test]
fn the_command_copies_what_the_option_does() {
    let dir = with_assets();
    let names = |out: &str| {
        let mut names = Vec::new();
        let mut queue = vec![dir.path().join(out).join("web")];
        while let Some(at) = queue.pop() {
            for entry in std::fs::read_dir(at).expect("read_dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    queue.push(path);
                } else {
                    names.push(
                        path.strip_prefix(dir.path().join(out))
                            .expect("below")
                            .to_owned(),
                    );
                }
            }
        }
        names.sort();
        names
    };
    let (_, port) = screen(&dir, &["--no-check"]);
    let start = port.find("`rsync").expect("a command") + 1;
    let command = &port[start..start + port[start..].find('`').expect("its end")];
    let ran = std::process::Command::new("sh")
        .args(["-c", command])
        .current_dir(dir.path().join("seen"))
        .status();
    if ran.is_ok_and(|ran| ran.success()) {
        let wanted = [
            "web/css/a.css",
            "web/img/a.png",
            "web/img/big.png",
            "web/js/x/b.js",
        ];
        assert_eq!(names("seen"), wanted.map(std::path::PathBuf::from));
    }

    let args = ["import", "rs", "all", "--no-check", "--copy-assets"];
    let (code, _, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let wanted = [
        "web/css/a.css",
        "web/img/a.png",
        "web/img/big.png",
        "web/js/x/b.js",
    ];
    assert_eq!(names("all"), wanted.map(std::path::PathBuf::from));
    let port = std::fs::read_to_string(dir.path().join("all/PORT.md")).expect("PORT.md");
    lacks(&port, &["too much to copy"]);
}
