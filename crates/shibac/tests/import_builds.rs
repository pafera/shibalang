//! R56: a build script becomes `build.shiba`, entries of the manifest, or a line in `PORT.md`.

use std::collections::BTreeMap;

use crate::import::{findings, has, import, shibac, tree};

const MAIN: (&str, &str) = ("rs/src/main.rs", "fn main() {\n    println!(\"hi\");\n}\n");

fn manifest(more: &str) -> String {
    format!("[package]\nname = \"app\"\nversion = \"1.2.3\"\nedition = \"2021\"\n{more}")
}

/// The files and findings of a program with this build script, `needs` and more files.
fn built(
    script: &str,
    needs: &str,
    more: &[(&str, &str)],
) -> (BTreeMap<String, String>, Vec<String>) {
    let manifest = manifest(&format!(
        "[features]\nfast-path = []\n[build-dependencies]\n{needs}"
    ));
    let own = [
        ("rs/Cargo.toml", manifest.as_str()),
        ("rs/build.rs", script),
        MAIN,
    ];
    let (data, files) = import(&tree(&[&own, more].concat()));
    assert_eq!(data["errors"], 0, "{data:#}");
    (files, findings(&data))
}

fn hasnt(found: &[String], part: &str) {
    assert!(!found.iter().any(|one| one.contains(part)), "{found:#?}");
}

/// What a script tells cargo, asks it and writes, up to a program that links its C file.
#[test]
fn a_build_script_becomes_shiba() {
    let script = r#"use std::env;
use std::path::Path;

fn is_known(os: &str) -> bool {
    ["macos", "linux", "windows"].contains(&os)
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=data/words.txt");
    println!("cargo::rustc-check-cfg=cfg(has_x)");
    cc::Build::new().file("csrc/add.c").include("csrc/inc").warnings(false).compile("add");
    let out = env::var("OUT_DIR").unwrap();
    let words = std::fs::read_to_string("data/words.txt").unwrap();
    std::fs::write(Path::new(&out).join("words.out"), words.trim()).unwrap();
    assert!(is_known(&env::var("CARGO_CFG_TARGET_OS").unwrap()));
    assert!(env::var_os("CARGO_FEATURE_FAST_PATH").is_none());
    assert!(env::var("CARGO_FEATURE_FAST_PATH").is_err());
    assert_eq!(env::var("CARGO_FEATURE_FAST_PATH").unwrap_or_default(), "");
    assert_eq!(env::var("CARGO_PKG_VERSION").unwrap(), "1.2.3");
    assert_eq!(env::var("PROFILE").unwrap(), "debug");
    assert!(Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("data").is_dir());
    println!("cargo:rustc-link-search=native={}", out);
    if words.is_empty() {
        println!("cargo::error=no words in {}", out);
    }
}
"#;
    let manifest = manifest("[features]\nfast-path = []\n[build-dependencies]\ncc = \"1\"\n");
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest),
        ("rs/build.rs", script),
        ("rs/data/words.txt", "one\n"),
        (
            "rs/csrc/add.c",
            "#include \"add.h\"\n#include <deep.h>\nint add_two(int a, int b) { return a + b + DEEP; }\n",
        ),
        ("rs/csrc/add.h", "int add_two(int a, int b);\n"),
        ("rs/csrc/inc/deep.h", "#define DEEP 0\n"),
        ("rs/csrc/unused.c", "int unused;\n"),
        (
            "rs/src/lib.rs",
            "#[link(name = \"add\", kind = \"static\")]\nextern \"C\" {\n    \
             fn add_two(a: i32, b: i32) -> i32;\n}\npub fn go() -> i32 {\n    \
             unsafe { add_two(1, 2) }\n}\n",
        ),
        ("rs/src/main.rs", "fn main() {\n    println!(\"{}\", app::go());\n}\n"),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let found = findings(&data);
    hasnt(&found, "build");
    hasnt(&found, "cargo:");
    let text = &files["app/build.shiba"];
    for part in [
        "\"shiba:rerun-if-changed=build.shiba\"",
        "\"shiba:rerun-if-changed=data/words.txt\"",
        "\"shiba:link-search={out}\"",
        "SHIBA_PKG_DIR",
    ] {
        assert!(text.contains(part), "no {part} in {text}");
    }
    assert!(!text.contains("cargo:") && !text.contains("cc::"), "{text}");
    let manifest = &files["app/shiba.toml"];
    assert!(
        manifest.contains(
            "[dependencies.c.add]\nheader = \"csrc/add.h\"\nsources = [\"csrc/add.c\"]\n\
             include = [\"csrc/inc\"]\n"
        ),
        "{manifest}"
    );
    assert!(files.contains_key("app/csrc/inc/deep.h"));
    assert!(!files.contains_key("app/csrc/unused.c"));
    assert!(!files.contains_key("app-bin/build.shiba"));
    let args = [&["run"], crate::build_script_flag()].concat();
    let (code, _, all) = shibac(&dir.path().join("out/app-bin"), &args);
    assert_eq!((code, all.lines().next()), (0, Some("3")), "{all}");
}

/// Nothing runs it in an import, and its errors are found without that.
#[test]
fn a_build_script_is_checked_and_not_run() {
    let script = "fn main() {\n    println!(\"cargo:rustc-link-lib=z\");\n    \
                  let text: String = 5;\n    panic!(\"it ran\");\n}\n";
    let own = manifest("");
    let dir = tree(&[("rs/Cargo.toml", &own), ("rs/build.rs", script), MAIN]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 1, "{data:#}");
    assert!(files["build.shiba"].contains("shiba:link-lib=z"));
    let port = &files["PORT.md"];
    assert!(
        port.contains("did not run the `build.shiba` of `app`"),
        "{port}"
    );
    assert!(port.contains("`build.shiba` 3"), "{port}");
}

/// A script with nothing left to do is not there.
#[test]
fn a_build_script_for_cargo_alone_goes() {
    let tauri = "tauri-build = \"2\"\n";
    let attributes = r#"fn main() {
    let mut attributes = tauri_build::Attributes::new();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is not set");
        let file = std::path::Path::new(&dir).join("app.xml");
        println!("cargo:rerun-if-changed={}", file.display());
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", file.display());
        attributes = attributes.windows_attributes(tauri_build::WindowsAttributes::new());
    }
    tauri_build::try_build(attributes).expect("tauri-build failed");
}
"#;
    for (script, needs) in [
        ("fn main() {}\n", ""),
        (
            "fn main() {\n    println!(\"cargo:rerun-if-changed=build.rs\");\n}\n",
            "",
        ),
        ("fn main() {\n    tauri_build::build()\n}\n", tauri),
        (attributes, tauri),
    ] {
        let (files, found) = built(script, needs, &[]);
        assert!(!files.contains_key("build.shiba"), "{files:#?}");
        hasnt(&found, "was left out");
        hasnt(&found, "MANIFEST_DIR");
        if needs.is_empty() {
            assert_eq!(found, Vec::<String>::new());
        } else {
            has(&found, "`tauri_build` is not needed");
        }
        if script == attributes {
            has(&found, "nor are the `WindowsAttributes` used");
            has(
                &found,
                "build.rs:7 `cargo:rustc-link-arg=/MANIFESTINPUT:{}`: it has no counterpart",
            );
        }
    }

    // What is not about it stays.
    let script =
        "use tauri_build::Attributes;\nfn main() -> Result<(), Box<dyn std::error::Error>> {\n    \
                  println!(\"cargo:rustc-link-lib=z\");\n    let a = Attributes::new();\n    \
                  tauri_build::try_build(a)?;\n    Ok(())\n}\n";
    let (files, _) = built(script, tauri, &[]);
    let text = &files["build.shiba"];
    assert!(
        text.contains("shiba:link-lib=z") && !text.contains("tauri"),
        "{text}"
    );
}

/// What cannot be a `build.shiba` is left out with the reason, not written wrong.
#[test]
fn a_build_script_that_needs_more_is_left() {
    let c = [("rs/c/a.c", "int a;\n"), ("rs/c/b.cpp", "int b;\n")];
    let cc = "cc = \"1\"\n";
    let main = |body: &str| format!("fn main() {{\n    {body}\n}}\n");
    let build = "cc::Build::new().file(\"c/a.c\")";
    for (script, needs, why) in [
        (
            "use vergen::EmitBuilder;\nfn main() {\n    EmitBuilder::builder().emit().unwrap();\n}\n"
                .to_string(),
            "vergen = \"8\"\n",
            "build.rs:1 build script, 4 lines, not converted: it uses `vergen`, and `build.shiba` sees no package",
        ),
        (main(&format!("{build}.define(\"X\", \"1\").compile(\"a\");")), cc, "cannot say `define`"),
        (main(&format!("{build}.flag(\"-O3\").compile(\"a\");")), cc, "no place for the flag `-O3`"),
        (main(&format!("if cfg!(windows) {{ {build}.compile(\"a\"); }}")), cc, "another way than plain"),
        (
            main(&format!("if cfg!(windows) {{ return; }}\n    {build}.compile(\"a\");")),
            cc,
            "build.rs:3 build script, 4 lines, not converted: `cc::Build` may not be reached",
        ),
        (main("cc::Build::new().file(\"c/b.cpp\").compile(\"a\");"), cc, "`c/b.cpp` is not C"),
        (main("cc::Build::new().file(\"c/no.c\").compile(\"a\");"), cc, "`c/no.c` is not in the project"),
        (main("let f = [\"c/a.c\"];\n    cc::Build::new().files(f).compile(\"a\");"), cc, "what is computed"),
        (main("std::fs::write(\"src/made.rs\", \"\").unwrap();"), "", "it writes `src/made.rs`"),
        (main("println!(\"{}\", include_str!(\"c/a.c\"));"), "", "it has `include_str!`, which reads something when it is compiled"),
        (
            "mod sub;\nfn main() {\n    sub::tell();\n}\n".to_string(),
            "",
            "its module `sub.rs` tells or asks cargo something",
        ),
    ] {
        let sub = ("rs/sub.rs", "pub fn tell() {\n    println!(\"cargo:rustc-link-lib=z\");\n}\n");
        let (files, found) = built(&script, needs, &[&c[..], &[sub]].concat());
        assert!(!files.contains_key("build.shiba"), "{script}");
        assert!(!files["shiba.toml"].contains("dependencies.c"), "{script}");
        has(&found, "not converted: ");
        has(&found, why);
    }
}

/// What a script says that shiba cannot, and what the code would have got from it.
#[test]
fn what_only_cargo_does_is_told() {
    let script = r#"fn get(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}
fn main() {
    println!("cargo:rustc-cfg=has_x");
    println!("cargo:rustc-env=STAMP={}", 5);
    println!("cargo:warning=take care");
    println!("cargo:rustc-link-lib=static=z");
    println!("cargo:rustc-link-lib=raw-dylib=y");
    println!("cargo:root=/x");
    println!("cargo:rerun-if-changed=data.txt");
    println!("cargo:rerun-if-env-changed=STAGE");
    eprintln!("{}{}", get("OPT_LEVEL"), std::env::var("HOST").is_ok());
    eprintln!("{}", std::env::var("STAGE").is_ok());
    println!("no cargo:rustc-cfg=here");
}
"#;
    let own = manifest("");
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        ("rs/build.rs", script),
        ("rs/data.txt", ""),
        (
            "rs/src/main.rs",
            "fn main() {\n    println!(\"{:?}\", option_env!(\"STAMP\"));\n    \
             println!(\"{:?}\", option_env!(\"CARGO\"));\n}\n",
        ),
    ]);
    let (data, files) = import(&dir);
    let found = findings(&data);
    for wanted in [
        "build.rs:5 `cargo:rustc-cfg=has_x`: a build script cannot set a `cfg`",
        "build.rs:6 `cargo:rustc-env=STAMP={}`: a build script cannot set a variable",
        "build.rs:7 `cargo:warning=take care`: shiba shows",
        "build.rs:8 `cargo:rustc-link-lib=static=z`: the linker takes a shared library",
        "build.rs:9 `cargo:rustc-link-lib=raw-dylib=y`: `shiba:link-lib=` takes only",
        "build.rs:10 `cargo:root=/x`: it is for the build scripts of packages",
        "build.rs:12 `build.shiba` runs in every build: the Rust script asks cargo to watch a variable",
        "build.rs:13 `OPT_LEVEL`: cargo sets it",
        "build.rs:13 `HOST`: cargo sets it",
        "src/main.rs:2 `option_env!(\"STAMP\")`: `build.rs` sets it when it runs",
    ] {
        has(&found, wanted);
    }
    hasnt(&found, "`STAGE`");
    hasnt(&found, "`no cargo");
    let text = &files["build.shiba"];
    assert!(text.contains("eprintln(\"warning: take care\")"), "{text}");
    assert!(text.contains("\"shiba:link-lib=z\""), "{text}");
    assert!(
        !text.contains("rerun-if") && !text.contains("has_x"),
        "{text}"
    );
}

/// Shiba watches files, so a directory or a made path makes the script run each time.
#[test]
fn a_script_runs_when_what_it_reads_changed() {
    let script = |watch: &str| {
        format!(
            "fn main() {{\n    println!(\"cargo:rustc-link-lib=z\");\n    println!({watch});\n}}\n"
        )
    };
    let data = [("rs/data/a.txt", ""), ("rs/src/more.txt", "")];
    for (watch, kept) in [
        ("\"cargo:rerun-if-changed=data/a.txt\"", true),
        ("\"cargo:rerun-if-changed=data\"", false),
        ("\"cargo:rerun-if-changed=src/main.rs\"", false),
        ("\"cargo:rerun-if-changed=gone.txt\"", false),
        ("\"cargo:rerun-if-changed={}\", \"data/a.txt\"", false),
    ] {
        let (files, found) = built(&script(watch), "", &data);
        let text = &files["build.shiba"];
        assert_eq!(
            text.contains("shiba:rerun-if-changed=data/a.txt"),
            kept,
            "{text}"
        );
        assert_eq!(text.contains("rerun-if"), kept, "{text}");
        assert_eq!(
            files.contains_key("data/a.txt"),
            watch.contains("=data/"),
            "{watch}"
        );
        if kept {
            hasnt(&found, "every build");
        } else {
            has(&found, "runs in every build");
        }
    }
}

/// R48: bytes that a script writes go into a file of the new project.
#[test]
fn bytes_that_a_script_writes_are_kept() {
    let script = "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                  std::fs::write(out.clone() + \"/raw.bin\", [0u8, 255, 7]).unwrap();\n    \
                  std::fs::write(out.clone() + \"/own.bin\", [&[255u8][..], out.as_bytes()].concat()).unwrap();\n    \
                  std::fs::write(out + \"/text.txt\", \"four\").unwrap();\n}\n";
    let own = manifest("");
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        ("rs/build.rs", script),
        (
            "rs/src/main.rs",
            "const RAW: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/raw.bin\"));\n\
             fn main() {\n    let text = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/text.txt\"));\n    \
             println!(\"{RAW:?} {}\", text.len());\n}\n",
        ),
        (
            "rs/src/bin/two.rs",
            "fn main() {\n    println!(\"{}\", include_bytes!(concat!(env!(\"OUT_DIR\"), \"/own.bin\")).len());\n}\n",
        ),
    ]);
    let (data, _) = import(&dir);
    has(
        &findings(&data),
        "`raw.bin` is written by `build.rs`: `shibac import --run-macros`",
    );
    let args = [
        "import",
        "--no-check",
        "--run-macros",
        "rs",
        "with",
        "--json",
    ];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let found = findings(&json["data"]);
    has(&found, "src/main.rs:1 this is what `build.rs` wrote");
    has(&found, "writes in `own.bin` the path of a directory");
    let bytes = std::fs::read(dir.path().join("with/generated/raw.bin")).expect("raw.bin");
    assert_eq!(bytes, [0, 255, 7]);
    let args = [&["run", "--bin", "app"], crate::build_script_flag()].concat();
    std::fs::remove_file(dir.path().join("with/src/bin/two.shiba")).expect("two.shiba");
    let toml = dir.path().join("with/shiba.toml");
    let text = std::fs::read_to_string(&toml).expect("shiba.toml");
    std::fs::write(&toml, text.replace("[[bin]]\nname = \"two\"\n", "")).expect("shiba.toml");
    let args: Vec<&str> = args
        .into_iter()
        .filter(|one| !["--bin", "app"].contains(one))
        .collect();
    let (code, _, all) = shibac(&dir.path().join("with"), &args);
    assert_eq!(
        (code, all.lines().next()),
        (0, Some("[0, 255, 7] 4")),
        "{all}"
    );
}

/// Without a library each program's package has the script and the C files.
#[test]
fn each_package_of_programs_has_the_script() {
    let call = "extern \"C\" {\n    fn one() -> i32;\n}\nfn main() {\n    \
                println!(\"{}\", unsafe { one() } + sub::zero());\n}\n";
    let first = format!("mod sub;\n{call}");
    let second = format!("#[path = \"../../../sub/other.rs\"]\nmod sub;\n{call}");
    let zero = "pub fn zero() -> i32 {\n    0\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
        (
            "rs/a/Cargo.toml",
            &manifest("[build-dependencies]\ncc = \"1\"\n"),
        ),
        (
            "rs/a/build.rs",
            "fn main() {\n    cc::Build::new().file(\"one.c\").compile(\"one\");\n    \
             println!(\"cargo:rustc-link-search=lib\");\n}\n",
        ),
        ("rs/a/one.c", "int one(void) { return 1; }\n"),
        ("rs/a/src/main.rs", &first),
        ("rs/a/src/sub.rs", zero),
        ("rs/a/src/bin/two/main.rs", &second),
        ("rs/a/sub/other.rs", zero),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    has(
        &findings(&data),
        "a/build.rs:3 `cargo:rustc-link-search=lib`: cargo takes this path from the workspace's directory",
    );
    let packages: Vec<&str> = (data["packages"].as_array().expect("packages").iter())
        .map(|one| one["path"].as_str().expect("path"))
        .collect();
    assert_eq!(packages.len(), 2, "{data:#}");
    for package in packages {
        let text = &files[&format!("{package}/build.shiba")];
        assert!(text.contains("shiba:link-search=lib"), "{text}");
        assert!(files.contains_key(&format!("{package}/one.c")));
        let args = [&["run"], crate::build_script_flag()].concat();
        let (code, _, all) = shibac(&dir.path().join("out").join(package), &args);
        assert_eq!(code, 0, "{all}");
        assert!(all.lines().any(|line| line == "1"), "{all}");
    }
}

/// R56: a `rustc-env` that is text in the script goes into the code; the others are named.
#[test]
fn the_variables_that_a_script_has_as_text_are_written() {
    let script = r#"fn main() {
    println!("cargo:rustc-env=PLAIN=a \"b\"");
    println!("cargo::rustc-env=KIND=slow");
    println!("cargo:rustc-env=COUNT={}", 7);
    if cfg!(windows) {
        println!("cargo:rustc-env=SYSTEM=windows");
    }
    println!("cargo:rustc-link-lib=z");
}
"#;
    let main = "const PLAIN: &str = env!(\"PLAIN\");\nfn main() {\n    \
                let kind = std::option_env!(\n        \"KIND\"\n    );\n    \
                println!(\"{PLAIN} {kind:?}\");\n    \
                show(option_env!(\"COUNT\"));\n    show(option_env!(\"SYSTEM\"));\n    \
                show(option_env!(\"OF_ANOTHER\"));\n    println!(\"env!(\\\"PLAIN\\\")\");\n}\n\
                fn show(value: Option<&str>) {\n    println!(\"{value:?}\");\n}\n";
    let own = manifest("");
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        ("rs/build.rs", script),
        ("rs/src/main.rs", main),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let found = findings(&data);
    for wanted in [
        "build.rs:4 `cargo:rustc-env=COUNT={}`: a build script cannot set a variable",
        "build.rs:6 `cargo:rustc-env=SYSTEM=..`: a build script cannot set a variable",
        "src/main.rs:1 `env!(\"PLAIN\")`: this is the text that `build.rs` had",
        "src/main.rs:3 `option_env!(\"KIND\")`: this is the text",
        "src/main.rs:7 `option_env!(\"COUNT\")`: `build.rs` sets it when it runs",
        "src/main.rs:8 `option_env!(\"SYSTEM\")`: `build.rs` sets it when it runs",
        "set `SYSTEM` where `shibac` is started, or it is `None`",
    ] {
        has(&found, wanted);
    }
    hasnt(&found, "OF_ANOTHER");
    hasnt(&found, "build.rs:2 ");
    let text = &files["src/main.shiba"];
    assert!(text.contains("option_env(\"COUNT\")"), "{text}");
    let args = [&["run"], crate::build_script_flag()].concat();
    let (code, _, all) = shibac(&dir.path().join("out"), &args);
    let lines: Vec<&str> = all.lines().collect();
    let wanted = [
        "a \"b\" Some(\"slow\")",
        "None",
        "None",
        "None",
        "env!(\"PLAIN\")",
    ];
    assert_eq!((code, lines), (0, wanted.to_vec()), "{all}");
}

const READS: &str = r#"fn main() {
    let a = FILE;
    let all: [Option<&str>; 3] = [option_env!("ONE"), option_env!("TWO"), option_env!("THREE")];
    println!("{a} {all:?}");
}
#[test]
fn one() {
    assert_eq!(1 + 1, 2);
}
"#;

/// The files below `dir` with one of `values` in them.
fn holders(dir: &std::path::Path, values: &[&str]) -> Vec<String> {
    let (mut found, mut count) = (Vec::new(), 0);
    let mut queue = vec![dir.to_path_buf()];
    while let Some(at) = queue.pop() {
        for entry in std::fs::read_dir(at).expect("read_dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                queue.push(path);
                continue;
            }
            count += 1;
            let bytes = std::fs::read(&path).expect("read");
            let has =
                |value: &&str| (bytes.windows(value.len())).any(|part| part == value.as_bytes());
            if values.iter().any(has) {
                let name = path.strip_prefix(dir).expect("below").to_string_lossy();
                found.push(name.replace('\\', "/"));
            }
        }
    }
    assert!(count > 2, "{count}");
    found.sort();
    found
}

fn out_has_script(dir: &std::path::Path, out: &str) -> bool {
    dir.join(out).join("build.shiba").exists()
}

/// What a script reads on this machine and prints is in no file of the new project, whether
/// it fails or not, and in no finding.
#[test]
fn nothing_that_a_script_prints_is_written() {
    let values = ["from-the-variable", "from-the-dot-env", "from-the-home"];
    let (exits, panics) = ("    std::process::exit(3);\n", "    panic!(\"{all}\");\n");
    let one = "include_str!(concat!(env!(\"OUT_DIR\"), \"/a.txt\"))";
    // One that reads what is not copied is left out.
    let vars = "std::env::var(\"SOME_NAME\").unwrap_or_default()";
    let cases = [("", one), (exits, one), (exits, "1"), (panics, "2")];
    for (is_left, (end, file)) in cases
        .map(|one| (false, one))
        .into_iter()
        .chain([(true, cases[0])])
    {
        let (two, three, print) = if is_left {
            let three = "read(std::env::var(\"SOME_HOME\").unwrap_or_default() + \"/.settings\")";
            ("read(\".env\".to_string())", three, "println")
        } else {
            (vars, vars, "eprintln")
        };
        let script = format!(
            r#"fn read(path: String) -> String {{
    std::fs::read_to_string(path).unwrap_or_default().trim().to_string()
}}
fn main() {{
    let one = std::env::var("SOME_NAME").unwrap_or_default();
    let two = {two};
    let three = {three};
    let all = format!("{{one}}` failed: {{two}}` failed on {{one}}` printed `{{three}}`, which {{two}}");
    println!("cargo:rustc-env=ONE={{one}}");
    println!("cargo:rustc-env=TWO={{two}}");
    println!("cargo:rustc-env=THREE={{three}}");
    println!("cargo:rustc-link-lib={{all}}");
    println!("cargo:warning={{all}}");
    {print}!("{{all}}");
    eprintln!("error: {{all}}");
    std::fs::write(std::env::var("OUT_DIR").unwrap() + "/a.txt", "plain").unwrap();
{end}}}
"#
        );
        let own = manifest("");
        let main = READS.replace("FILE", file);
        let dir = tree(&[
            ("rs/Cargo.toml", &own),
            ("rs/build.rs", &script),
            ("rs/src/main.rs", &main),
            ("rs/.env", values[1]),
            ("home/.settings", values[2]),
        ]);
        for (out, more) in [
            ("a", &["--run-macros", "--allow-unsandboxed-build"][..]),
            (
                "b",
                &["--run-macros", "--run-tests", "--allow-unsandboxed-build"],
            ),
        ] {
            let output = crate::shibac_cmd()
                .current_dir(dir.path())
                .args(["import", "rs", out, "--json"])
                .args(more)
                .env("SOME_NAME", values[0])
                .env("SOME_HOME", dir.path().join("home"))
                .output()
                .expect("run shibac");
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{text}");
            let json: serde_json::Value = serde_json::from_str(text.trim()).expect("json");
            let port = std::fs::read_to_string(dir.path().join(out).join("PORT.md"));
            let port = port.expect("PORT.md");
            let found = findings(&json["data"]);
            has(
                &found,
                "`option_env!(\"TWO\")`: `build.rs` sets it when it runs",
            );
            if end.is_empty() {
                has(&found, "this is what `build.rs` wrote");
            } else if file == one {
                has(&found, "`build.rs` was run in vain: it failed (exit");
                has(&found, "`cargo build -p app` in the project shows why");
            }
            // The check ran the new script, unless the code lacks the file.
            let why = "'shibac build' in the package's directory shows why";
            let has_file = end.is_empty() || file != one;
            let has_file = has_file && !is_left;
            assert_eq!(out_has_script(dir.path(), out), !is_left);
            assert_eq!(port.contains(why), has_file, "{port}");
            let found = holders(&dir.path().join(out), &values);
            assert_eq!(found, Vec::<String>::new(), "{port}");
            assert!(!values.iter().any(|value| text.contains(value)), "{text}");
        }
    }
}

/// What the linker says of a library that a script names stays out too.
#[test]
fn nothing_that_the_linker_prints_is_written() {
    let value = "zzfromthevariable";
    let own = manifest("");
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        (
            "rs/build.rs",
            "fn main() {\n    if let Ok(name) = std::env::var(\"SOME_NAME\") {\n        \
             // Cargo sets it, so only the new program does not link.\n        \
             if std::env::var(\"OPT_LEVEL\").is_err() {\n            \
             println!(\"cargo:rustc-link-lib={name}\");\n        }\n    }\n}\n",
        ),
        (
            "rs/src/main.rs",
            "fn main() {}\n#[test]\nfn one() {\n    assert_eq!(1 + 1, 2);\n}\n",
        ),
    ]);
    let args = ["--no-fix", "--run-tests", "--allow-unsandboxed-build"];
    let output = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(["import", "rs", "out", "--json"])
        .args(args)
        .env("SOME_NAME", value)
        .output()
        .expect("run shibac");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && !text.contains(value), "{text}");
    assert_eq!(
        holders(&dir.path().join("out"), &[value]),
        Vec::<String>::new()
    );
    assert!(text.contains("a build step failed"), "{text}");
    // A build shows it, as the user asks to see it there.
    let build = crate::shibac_cmd()
        .current_dir(dir.path().join("out"))
        .args(["build", "--json"])
        .args(crate::build_script_flag())
        .env("SOME_NAME", value)
        .output()
        .expect("run shibac");
    let text = String::from_utf8_lossy(&build.stdout);
    assert!(text.contains("E1010") && text.contains(value), "{text}");
    assert!(!text.contains("own_words"), "{text}");
}

/// A file that a script makes and the code includes has a line in `PORT.md`, which does not
/// quote it, not even for an error in it.
#[test]
fn a_file_that_a_script_made_is_told() {
    let values = ["from-the-variable", "from-the-dot-env"];
    let script = "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                  let one = std::env::var(\"SOME_NAME\").unwrap();\n    \
                  let all = one + &std::fs::read_to_string(\".env\").unwrap();\n    \
                  std::fs::write(out.clone() + \"/a.txt\", &all).unwrap();\n    \
                  std::fs::write(out.clone() + \"/raw.bin\", &all).unwrap();\n    \
                  std::fs::write(out + \"/b.rs\", format!(\"pub const B: i32 = {all:?};\")).unwrap();\n}\n";
    let own = manifest("");
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        ("rs/build.rs", script),
        ("rs/.env", values[1]),
        (
            "rs/src/main.rs",
            "mod b;\nfn main() {\n    \
             let raw = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/raw.bin\"));\n    \
             let a: i32 = include_str!(concat!(env!(\"OUT_DIR\"), \"/a.txt\"));\n    \
             println!(\"{} {a} {}\", raw.len(), b::B);\n}\n",
        ),
        (
            "rs/src/b.rs",
            "include!(concat!(env!(\"OUT_DIR\"), \"/b.rs\"));\n",
        ),
    ]);
    let import = |out: &str, more: &[&str]| {
        let output = crate::shibac_cmd()
            .current_dir(dir.path())
            .args(["import", "rs", out, "--json"])
            .args(more)
            .env("SOME_NAME", values[0])
            .output()
            .expect("run shibac");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success(), "{text}");
        assert!(!values.iter().any(|value| text.contains(value)), "{text}");
        let json: serde_json::Value = serde_json::from_str(text.trim()).expect("json");
        let port = std::fs::read_to_string(dir.path().join(out).join("PORT.md"));
        (json["data"].clone(), port.expect("PORT.md"))
    };
    let (data, port) = import("with", &["--run-macros"]);
    assert_ne!(data["errors"], 0, "{port}");
    let may = "it may hold values of this computer (its environment, a `.env` file, the home \
               folder), so read it before you share the project";
    for wanted in [
        "`build.rs` made `generated/raw.bin` on this computer during the import: ",
        "`build.rs` made `a.txt` on this computer during the import, and its text is in this file: ",
        "`build.rs` made `b.rs` on this computer during the import, and its text is in this file: ",
    ] {
        let line = format!("- {wanted}{may}: `src/");
        assert_eq!(port.matches(&line).count(), 1, "{line}\n{port}");
        has(&findings(&data), &format!("{wanted}{may}"));
    }
    let found = holders(&dir.path().join("with"), &values);
    assert_eq!(
        found,
        ["generated/raw.bin", "src/b.shiba", "src/main.shiba"],
        "{port}"
    );

    // Without the option none of it is there.
    let (_, port) = import("without", &[]);
    assert!(!port.contains("on this computer"), "{port}");
    let found = holders(&dir.path().join("without"), &values);
    assert_eq!(found, Vec::<String>::new());
}

/// Every note about what a script writes names the option that puts it in the code.
#[test]
fn a_file_that_a_script_writes_needs_the_option() {
    let script = "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                  std::fs::write(out + \"/a.rs\", \"1\").unwrap();\n}\n";
    let own = manifest("");
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        ("rs/build.rs", script),
        (
            "rs/src/main.rs",
            "fn main() {\n    let a = include!(concat!(env!(\"OUT_DIR\"), \"/a.rs\"));\n    \
             let b = include_str!(concat!(env!(\"OUT_DIR\"), \"/a.rs\"));\n    \
             let c = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/a.rs\"));\n    \
             let d = std::fs::read(concat!(env!(\"OUT_DIR\"), \"/a.rs\"));\n    \
             println!(\"{a} {b} {c:?} {d:?}\");\n}\n",
        ),
    ]);
    let (data, _) = import(&dir);
    let found = findings(&data);
    for line in 2..5 {
        has(
            &found,
            &format!(
                "src/main.rs:{line} `a.rs` is written by `build.rs`: `shibac import --run-macros`"
            ),
        );
    }
    has(
        &found,
        "src/main.rs:5 `env!(\"OUT_DIR\")`: what `build.rs` writes is found only by",
    );
    let of = |line: &str| found.iter().filter(|one| one.contains(line)).count();
    assert_eq!(of("`env!(\"OUT_DIR\")`"), 1, "{found:#?}");
}

const DESKTOP: &str = r#"#[cfg(desktop)]
const PLACE: &str = "desk";
#[cfg(any(mobile, not(desktop)))]
const PLACE: &str = "phone";

#[cfg_attr(mobile, no::such_attribute)]
#[cfg_attr(not(mobile), derive(Debug))]
struct Size(i32);

fn main() {
    println!("{PLACE} {:?} {}", Size(1), cfg!(all(mobile, unix)));
}
"#;

/// R57: `tauri-build` sets `desktop`, and a script without it does not.
#[test]
fn a_program_with_tauri_is_for_the_desktop() {
    let project = |needs: &str, script: &str| {
        let own = manifest(&format!("[build-dependencies]\n{needs}"));
        tree(&[
            ("rs/Cargo.toml", &own),
            ("rs/build.rs", script),
            ("rs/src/main.rs", DESKTOP),
        ])
    };
    let note = "`cfg(desktop)` holds and `cfg(mobile)` does not";
    let dir = project(
        "tauri-build = \"2\"\n",
        "fn main() {\n    tauri_build::build()\n}\n",
    );
    let (data, _) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let found = findings(&data);
    let notes = found.iter().filter(|one| one.contains(note)).count();
    assert_eq!(notes, 1, "{found:#?}");
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(
        (code, all.lines().next()),
        (0, Some("desk Size(1) false")),
        "{all}"
    );

    let dir = project("", "fn main() {}\n");
    let (data, files) = import(&dir);
    hasnt(&findings(&data), note);
    let text = &files["src/main.shiba"];
    assert!(text.contains("#[cfg(desktop)]"), "{text}");
    assert_ne!(data["errors"], 0, "{data:#}");
}

/// Without a sandbox the script is not run unless the user says so.
#[cfg(unix)]
#[test]
fn a_script_without_a_sandbox_needs_the_users_option() {
    use std::os::unix::fs::symlink;
    let own = manifest("");
    let script = "fn main() {\n    println!(\"cargo:rustc-link-lib=z\");\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        ("rs/build.rs", script),
        (
            "rs/src/main.rs",
            "fn main() {\n    println!(\"hi\");\n}\n#[test]\nfn two() {\n    assert_eq!(1 + 1, 2);\n}\n",
        ),
    ]);
    // Every program but the sandbox.
    let programs = dir.path().join("programs");
    std::fs::create_dir(&programs).expect("mkdir");
    let path = std::env::var_os("PATH").expect("PATH");
    for place in std::env::split_paths(&path) {
        for entry in std::fs::read_dir(place).into_iter().flatten().flatten() {
            let name = entry.file_name();
            if name != "sandbox-exec" && name != "bwrap" {
                // The first of a name counts.
                let _ = symlink(entry.path(), programs.join(name));
            }
        }
    }
    let import = |out: &str, more: &[&str]| {
        let output = crate::shibac_cmd()
            .current_dir(dir.path())
            .env("PATH", &programs)
            .args(["import", "rs", out, "--no-fix", "--run-tests"])
            .args(more)
            .output()
            .expect("run shibac");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success(), "{text}");
        let port = std::fs::read_to_string(dir.path().join(out).join("PORT.md"));
        (text, port.expect("PORT.md"))
    };
    let not_run = "the `build.shiba` of `app` was not run: it needs `--allow-unsandboxed-build`, \
                   as this machine has no sandbox";
    for (out, more) in [("a", &[][..]), ("b", &["--run-macros"])] {
        let (text, port) = import(out, more);
        assert!(text.contains(not_run), "{text}");
        assert!(text.contains("0 tests compared"), "{text}");
        assert!(
            port.contains("did not run the `build.shiba` of `app`"),
            "{port}"
        );
        assert!(
            port.contains("only with `--allow-unsandboxed-build`"),
            "{port}"
        );
        assert!(
            port.contains("`shibac test` did not run in `app`"),
            "{port}"
        );
        assert!(
            port.contains("compared (1): the `build.shiba` of `app` was not run"),
            "{port}"
        );
    }
    let (text, port) = import("c", &["--allow-unsandboxed-build"]);
    assert!(!text.contains("was not run"), "{text}");
    assert!(
        text.contains("1 test compared: 1 pass in both"),
        "{text}{port}"
    );
    assert!(!port.contains("allow-unsandboxed"), "{port}");
}

/// Each does something that a `build.shiba` cannot, or that the import does not know.
#[test]
fn a_script_that_cannot_be_followed_is_left() {
    let root = "    let root = std::env::var(\"CARGO_MANIFEST_DIR\").unwrap();\n    \
                let out = std::env::var(\"OUT_DIR\").unwrap();\n";
    for (body, why) in [
        (
            "std::fs::write(std::path::Path::new(&root).join(\"src\").join(\"words.rs\"), \"\").unwrap();",
            "it writes `src/words.rs`, and a `build.shiba` may write in `OUT_DIR` only",
        ),
        ("std::fs::write(out + \"/../a.rs\", \"\").unwrap();", "not known to be in `OUT_DIR`"),
        (
            "std::fs::write(std::env::var(\"PLACE\").unwrap_or(out), \"\").unwrap();",
            "not known to be in `OUT_DIR`",
        ),
        ("std::fs::File::create(\"made.txt\").unwrap();", "it writes `made.txt`"),
        (
            "std::process::Command::new(\"sh\").arg(\"-c\").status().unwrap();",
            "it uses `std::process::Command::new`",
        ),
        (
            "let a = std::fs::read_to_string(format!(\"{root}/assets/none.txt\")).unwrap();",
            "it reads `assets/none.txt`, which is not in the project",
        ),
        ("std::fs::read(\"src/main.rs\").unwrap();", "it reads `src/main.rs`, which is another file"),
        ("std::fs::read(\".hidden\").unwrap();", "it reads `.hidden`, which is hidden"),
        ("std::fs::read(\"../far.txt\").unwrap();", "it reads `../far.txt`, which is outside"),
        (
            "std::fs::read(std::env::var(\"SOME\").unwrap_or_default()).unwrap();",
            "it reads a path that is not known",
        ),
        ("std::fs::read_dir(\"assets\").unwrap();", "it uses `std::fs::read_dir`"),
        ("assert!(std::path::Path::new(\"empty\").is_dir());", "the directory `empty`, of which nothing"),
        ("std::env::var(\"HOST\").unwrap();", "it fails without the variable `HOST`"),
        ("let n: u32 = std::env::var(\"NUM_JOBS\").unwrap().parse().unwrap();", "without the variable `NUM_JOBS`"),
        (
            "let n: u32 = std::env::var(\"NUM_JOBS\").unwrap_or_default().parse().unwrap();",
            "without the variable `NUM_JOBS`",
        ),
        ("if std::env::var(\"HOST\").is_err() { panic!(\"no\"); }", "without the variable `HOST`"),
        ("let Ok(a) = std::env::var(\"HOST\") else { panic!(\"no\") };", "without the variable `HOST`"),
        ("for a in std::env::vars() { drop(a); }", "it uses `std::env::vars`"),
        ("include!(\"more.in\");", "it has `include!`"),
        ("println!(\"cargo:rustc-link-{}=x\", \"lib\");", "it prints what is made when it runs"),
        ("println!(\"{}\", std::env::var(\"SOME\").unwrap_or_default());", "it prints what is made"),
        ("print!(\"cargo:rustc-link-lib\"); println!(\"=z\");", "it prints a part of a line"),
        ("std::process::exit(0);", "it may end with `exit`"),
        ("twice!();", "it uses `twice!`"),
        ("unsafe { f() }", "code that the import does not follow"),
    ] {
        let script = format!("fn main() {{\n{root}    {body}\n    println!(\"cargo:rustc-link-lib=z\");\n}}\n");
        let more = [
            ("rs/assets/list.txt", "a\n"),
            ("rs/.hidden", ""),
            ("far.txt", ""),
            ("rs/more.in", "f();\n"),
            ("rs/empty/.keep", ""),
        ];
        let (files, found) = built(&script, "", &more);
        assert!(!files.contains_key("build.shiba"), "{script}");
        assert!(!files.contains_key("assets/list.txt"), "{script}");
        has(&found, "build.rs:4 build script, 6 lines, not converted: ");
        has(&found, why);
    }
    for (script, why) in [
        (
            "macro_rules! a { () => {} }\nfn main() { a!(); }\n",
            "it uses `macro_rules`",
        ),
        (
            "struct A;\nimpl Drop for A { fn drop(&mut self) {} }\nfn main() { A; }\n",
            "it uses `impl`",
        ),
        (
            "mod gone;\nfn main() {}\n",
            "its module `gone` is no file of the project",
        ),
        (
            "mod inner { pub fn a() {} }\nfn main() { inner::a(); }\n",
            "its module `inner`",
        ),
    ] {
        let (files, found) = built(script, "", &[]);
        assert!(!files.contains_key("build.shiba"), "{script}");
        has(&found, why);
    }
}

/// A generator of code from files and lists, with functions, loops and a module.
#[test]
fn a_script_that_writes_code_is_followed() {
    let script = r#"mod words;
use std::{env, fs, io::Write, path::{Path, PathBuf}};

const NAMES: [&str; 2] = ["one", "two"];

fn emit(out: &Path, name: &str, text: &str) -> std::io::Result<()> {
    let mut file = fs::File::create(out.join(format!("{name}.out")))?;
    writeln!(file, "{}", words::shout(text))?;
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let out = env::var_os("OUT_DIR").map(PathBuf::from).unwrap();
    for name in NAMES {
        let from = root.join("assets").join(format!("{name}.txt"));
        println!("cargo:rerun-if-changed={}", from.display());
        emit(&out, name, &fs::read_to_string(&from)?)?;
    }
    let mut all = String::new();
    for (at, line) in fs::read_to_string("assets/list.txt")?.lines().enumerate() {
        if !line.is_empty() {
            all.push_str(&format!("{at}: {line}\n"));
        }
    }
    fs::create_dir_all(out.join("sub"))?;
    fs::write(out.join("sub").join("all.txt"), all)?;
    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("none") => println!("cargo:rustc-link-lib=none"),
        _ => {}
    }
    let level = env::var("OPT_LEVEL").unwrap_or_else(|_| "0".to_string());
    if level == "3" {
        println!("cargo:rustc-link-lib=fast");
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    Ok(())
}
"#;
    let more = [
        (
            "rs/words.rs",
            "pub fn shout(text: &str) -> String {\n    text.to_uppercase()\n}\n",
        ),
        ("rs/assets/one.txt", "1\n"),
        ("rs/assets/two.txt", "2\n"),
        ("rs/assets/list.txt", "a\nb\n"),
        ("rs/assets/other.txt", ""),
    ];
    let own = manifest("");
    let dir = tree(
        &[
            &[
                ("rs/Cargo.toml", own.as_str()),
                ("rs/build.rs", script),
                MAIN,
            ][..],
            &more,
        ]
        .concat(),
    );
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let found = findings(&data);
    hasnt(&found, "not converted");
    has(&found, "build.rs:32 `OPT_LEVEL`: cargo sets it");
    for (name, is_there) in [
        ("one", true),
        ("two", true),
        ("list", true),
        ("other", false),
    ] {
        assert_eq!(
            files.contains_key(&format!("assets/{name}.txt")),
            is_there,
            "{name}"
        );
    }
    let args = [&["run"], crate::build_script_flag()].concat();
    let (code, _, all) = shibac(&dir.path().join("out"), &args);
    assert_eq!((code, all.lines().next()), (0, Some("hi")), "{all}");
}

/// Only text that no other line can replace is the value of a variable.
#[test]
fn a_variable_that_more_than_one_line_sets_is_not_written() {
    let line = "println!(\"cargo:rustc-env=KIND=first-text\");";
    for (more, needs) in [
        ("helper::emit();", "helper = { path = \"helper\" }\n"),
        ("include!(\"more.in\");", ""),
        (
            "print!(\"{}\", std::fs::read_to_string(\"vars.txt\").unwrap());",
            "",
        ),
        (
            "std::process::Command::new(\"sh\").arg(\"vars.sh\").status().unwrap();",
            "",
        ),
        ("other::end();", "other = \"1\"\n"),
        ("println!(\"cargo:rustc-env=KIND={}\", 1 + 1);", ""),
        ("if cfg!(windows) { return; }", ""),
        (
            "println!(\"cargo:rustc-link-lib={}\", std::env::var(\"SOME\").unwrap_or_default());",
            "",
        ),
    ] {
        let (first, second) = if more.contains("return") {
            (more, line)
        } else {
            (line, more)
        };
        let script = format!("fn main() {{\n    {first}\n    {second}\n}}\n");
        let own = manifest(&format!("[build-dependencies]\n{needs}"));
        let dir = tree(&[
            ("rs/Cargo.toml", &own),
            ("rs/build.rs", &script),
            ("rs/more.in", "println!(\"cargo:rustc-env=KIND=other\");\n"),
            ("rs/vars.txt", "cargo:rustc-env=KIND=other\n"),
            ("rs/vars.sh", "echo cargo:rustc-env=KIND=other\n"),
            (
                "rs/helper/Cargo.toml",
                "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "rs/helper/src/lib.rs",
                "pub fn emit() {\n    println!(\"cargo:rustc-env=KIND=other\");\n}\n",
            ),
            (
                "rs/src/main.rs",
                "fn main() {\n    println!(\"{}\", env!(\"KIND\"));\n}\n",
            ),
        ]);
        let (data, files) = import(&dir);
        has(
            &findings(&data),
            "src/main.rs:2 `env!(\"KIND\")`: `build.rs` sets it when it runs",
        );
        let text = &files["src/main.shiba"];
        assert!(!text.contains("first-text"), "{script}{text}");
    }
}

/// A file of two packages has no value of either.
#[test]
fn a_file_that_two_packages_have_gets_no_value() {
    let script =
        |kind: &str| format!("fn main() {{\n    println!(\"cargo:rustc-env=KIND={kind}\");\n}}\n");
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
    };
    let main = "#[path = \"../../shared/kind.rs\"]\nmod kind;\nfn main() {\n    \
                println!(\"{} {}\", kind::KIND, env!(\"KIND\"));\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
        ("rs/a/Cargo.toml", &package("a")),
        ("rs/a/build.rs", &script("of-a")),
        ("rs/a/src/main.rs", main),
        ("rs/b/Cargo.toml", &package("b")),
        ("rs/b/build.rs", &script("of-b")),
        ("rs/b/src/main.rs", main),
        (
            "rs/shared/kind.rs",
            "pub const KIND: &str = env!(\"KIND\");\n",
        ),
    ]);
    let (data, files) = import(&dir);
    let found = findings(&data);
    has(&found, "shared/kind.rs:1 `env!(\"KIND\")`: `a/build.rs` may set it, but other packages have this file too");
    assert!(files["a/src/main.shiba"].contains("\"of-a\""));
    assert!(files["b/src/main.shiba"].contains("\"of-b\""));
    for (name, text) in &files {
        let is_own = name.ends_with("main.shiba") || name.starts_with("PORT");
        assert!(
            is_own || !text.contains("of-a") && !text.contains("of-b"),
            "{name}: {text}"
        );
    }
}

/// A script that is not in the project is not read, nor is a file that a link leads to.
#[test]
fn a_script_outside_the_project_is_not_read() {
    let text = "fn main() {\n    println!(\"cargo:rustc-link-lib=from-outside\");\n}\n";
    let own = manifest("build = \"../other.rs\"\n");
    let dir = tree(&[("rs/Cargo.toml", &own), ("other.rs", text), MAIN]);
    let (data, files) = import(&dir);
    has(
        &findings(&data),
        "the build script `../other.rs` is outside the project; not read",
    );
    assert!(!files.contains_key("build.shiba"));
    assert!(!files.values().any(|text| text.contains("from-outside")));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let own = manifest("");
        let dir = tree(&[("rs/Cargo.toml", &own), ("other.rs", text), MAIN]);
        symlink(dir.path().join("other.rs"), dir.path().join("rs/build.rs")).expect("link");
        let (data, files) = import(&dir);
        has(
            &findings(&data),
            "the build script `build.rs` is outside the project; not read",
        );
        assert!(!files.values().any(|text| text.contains("from-outside")));

        let own = manifest("[build-dependencies]\ncc = \"1\"\n");
        for (script, why) in [
            ("fn main() {\n    println!(\"cargo:rerun-if-changed=a.txt\");\n    println!(\"cargo:rustc-link-lib=z\");\n}\n", "runs in every build"),
            ("fn main() {\n    std::fs::read(\"a.txt\").unwrap();\n}\n", "it reads `a.txt`, which is outside"),
            ("fn main() {\n    cc::Build::new().file(\"a.c\").compile(\"a\");\n}\n", "it compiles `a.c`, which is outside"),
        ] {
            let dir = tree(&[("rs/Cargo.toml", &own), ("rs/build.rs", script), ("other", "from-outside"), MAIN]);
            for name in ["a.txt", "a.c"] {
                symlink(dir.path().join("other"), dir.path().join("rs").join(name)).expect("link");
            }
            let (data, files) = import(&dir);
            has(&findings(&data), why);
            assert!(!files.values().any(|text| text.contains("from-outside")), "{script}");
        }
    }
}

/// Nothing goes with a line for cargo or a call of `tauri_build` but what is only for them.
#[test]
fn nothing_is_dropped_with_what_goes() {
    let tauri = "tauri-build = \"2\"\n";
    let make = "fn make() -> std::path::PathBuf {\n    \
                let out = std::path::PathBuf::from(std::env::var(\"OUT_DIR\").unwrap()).join(\"a.txt\");\n    \
                std::fs::write(&out, \"a\").unwrap();\n    out\n}\n";
    for body in [
        "println!(\"cargo:rerun-if-changed={}\", make().display());",
        "println!(\"cargo:rustc-env=A={}\", make().display());",
        "println!(\"cargo:rustc-cfg=a{}\", make().is_file());",
        "println!(\"cargo:rustc-cfg=a{b}\", b = make().is_file());",
        "match 1 { 1 => println!(\"cargo:rustc-cfg=a{}\", make().is_file()), _ => {} }",
    ] {
        let (files, _) = built(&format!("fn main() {{\n    {body}\n}}\n{make}"), "", &[]);
        let text = files
            .get("build.shiba")
            .unwrap_or_else(|| panic!("no script: {body}"));
        let main = text.split("fn make").next().expect("main");
        assert!(
            main.contains("make()") && !text.contains("cargo:"),
            "{text}"
        );
    }

    let script = "fn main() -> Result<(), String> {\n    if std::env::var(\"CARGO_CFG_WINDOWS\").is_ok() {\n        \
                  return Err(\"not here\".to_string());\n    }\n    Ok(())\n}\n";
    let (files, _) = built(script, "", &[]);
    assert!(files["build.shiba"].contains("not here"));

    let script = "fn main() {\n    #[cfg(windows)]\n    println!(\"cargo:rustc-cfg=a\");\n    \
                  println!(\"cargo:rustc-link-lib=z\");\n}\n";
    let (files, _) = built(script, "", &[]);
    assert!(
        !files["build.shiba"].contains("cfg"),
        "{}",
        files["build.shiba"]
    );

    let (files, found) = built(
        "fn main() {\n    println!(\"cargo:warning=old\");\n}\n",
        "",
        &[],
    );
    assert!(!files.contains_key("build.shiba"));
    has(&found, "build.rs:2 `cargo:warning=old`: shiba shows");

    for body in [
        "match tauri_build::try_build(a()) { Ok(()) => generate(), Err(e) => panic!(\"{e}\") }",
        "if tauri_build::try_build(a()).is_ok() { generate(); }",
        "let mut ok = false;\n    ok = tauri_build::try_build(a()).is_ok();\n    if ok { generate(); }",
        "match tauri_build::try_build(Default::default()) { Ok(()) => std::process::exit(0), _ => {} }",
    ] {
        let script = format!("fn main() {{\n    {body}\n}}\nfn generate() {{}}\n");
        let (files, found) = built(&script, tauri, &[]);
        assert!(!files.contains_key("build.shiba"), "{script}");
        has(&found, "not converted: it does something else in one statement with `tauri_build`");
    }
    let (files, found) = built(
        "fn main() {\n    if let Err(e) = tauri_build::try_build(Default::default()) {\n        \
         eprintln!(\"{e}\");\n        std::process::exit(1);\n    }\n}\n",
        tauri,
        &[],
    );
    assert!(!files.contains_key("build.shiba"));
    has(&found, "`tauri_build` is not needed");
}

/// Where a build script made some of the code, an error is told by its code and its place, in
/// every file.
#[test]
fn an_error_beside_made_code_quotes_nothing() {
    let script = "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                  let name = std::env::var(\"SOME_NAME\").unwrap_or_default();\n    \
                  std::fs::write(out + \"/b.rs\", format!(\"pub struct {name}; pub fn b() -> {name} {{{{ {name} }}}}\\n\\\n    \
                  #[test]\\nfn {name}_one() {{{{ assert_eq!(1, 2, \\\"{name}\\\"); }}}}\")).unwrap();\n}\n";
    let name = "Zzfromthevariable";
    let own = manifest("");
    let project = |rest: &str| {
        tree(&[
            ("rs/Cargo.toml", &own),
            ("rs/build.rs", script),
            (
                "rs/src/main.rs",
                &format!("mod b;\nfn main() {{\n    let _ = b::b();\n{rest}}}\n"),
            ),
            (
                "rs/src/b.rs",
                "include!(concat!(env!(\"OUT_DIR\"), \"/b.rs\"));\n",
            ),
        ])
    };
    let run = |dir: &std::path::Path, more: &[&str]| {
        let output = crate::shibac_cmd()
            .current_dir(dir)
            .args([
                "import",
                "rs",
                "out",
                "--json",
                "--no-fix",
                "--run-macros",
                "--allow-unsandboxed-build",
            ])
            .args(more)
            .env("SOME_NAME", name)
            .output()
            .expect("run shibac");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let port = std::fs::read_to_string(dir.join("out/PORT.md")).expect("PORT.md");
        (text, port)
    };
    let dir = project("    let x: i32 = b::b();\n");
    let (text, port) = run(dir.path(), &[]);
    assert!(!text.contains(name) && !port.contains(name), "{port}");
    assert!(port.contains("no error here quotes any"), "{port}");
    let title = shiba_diag::title(shiba_diag::explain("E0710").expect("a page"));
    assert!(
        port.contains(&format!(
            "`E0710` {}; `src/main.shiba` 3",
            title.trim_end_matches('.')
        )),
        "{port}"
    );

    let dir = project("");
    let (text, port) = run(dir.path(), &["--run-tests"]);
    assert!(text.contains("\"both_fail\":1"), "{text}");
    assert!(!text.contains(name) && !port.contains(name), "{port}");
    assert!(port.contains("`src/b.shiba:"), "{port}");
}

/// Text of a script or a manifest cannot end its line or its backquotes in `PORT.md`.
#[test]
fn text_of_a_script_stays_in_its_line() {
    let script = "fn main() {\n    println!(\"cargo:rustc-cfg=a`b\\u{1b}[1m\\r# head\");\n    \
                  std::fs::write(\"a`\\n# head\", \"\").unwrap();\n}\n";
    let plain = "fn main() {\n    println!(\"cargo:rustc-cfg=a`b\\u{1b}[1m\\r# head\");\n}\n";
    let dep = "[build-dependencies]\n\"a`b\" = { package = \"c`\\n# head\", version = \"1\" }\n";
    for (script, wanted) in [
        (script, "it writes `a'\\n# head`"),
        (
            plain,
            "`cargo:rustc-cfg=a'b\\u{1b}[1m\\r# head`: a build script",
        ),
        ("fn main() {}\n", "build dependency `a'b` was left out"),
    ] {
        let own = manifest(dep);
        let (_, files) = import(&tree(&[
            ("rs/Cargo.toml", &own),
            ("rs/build.rs", script),
            MAIN,
        ]));
        let port = &files["PORT.md"];
        assert!(port.contains(wanted), "{port}");
        assert!(!port.contains('\u{1b}') && !port.contains('\r'), "{port}");
        assert!(
            !port.lines().any(|line| line.starts_with("# head")),
            "{port}"
        );
    }
}

/// `!cfg!(..)` has parentheses where a method is called on it.
#[test]
fn a_question_that_a_method_follows_keeps_its_meaning() {
    let script = "fn main() {\n    \
                  std::env::var(\"CARGO_FEATURE_FAST_PATH\").is_err().then(|| println!(\"cargo:rustc-link-lib=a\"));\n    \
                  if std::env::var(\"CARGO_FEATURE_FAST_PATH\").is_err() {\n        println!(\"cargo:rustc-link-lib=b\");\n    }\n}\n";
    let (files, _) = built(script, "", &[]);
    let text = &files["build.shiba"];
    assert!(
        text.contains("(!cfg(feature = \"fast-path\")).then("),
        "{text}"
    );
    assert!(
        text.contains("if !cfg(feature = \"fast-path\") {"),
        "{text}"
    );
}

/// What git ignores is not copied, and a directory that only a script names neither.
#[test]
fn what_git_ignores_is_not_copied() {
    let own = manifest("");
    let link = "println!(\"cargo:rustc-link-lib=z\");";
    for (body, why) in [
        (
            "println!(\"cargo:rerun-if-changed=data\");",
            "runs in every build",
        ),
        (
            "println!(\"cargo:rerun-if-changed=data/own.txt\");",
            "runs in every build",
        ),
        (
            "std::fs::read(\"data/own.txt\").unwrap();",
            "it reads `data/own.txt`, which git ignores",
        ),
    ] {
        let script = format!("fn main() {{\n    {body}\n    {link}\n}}\n");
        let dir = tree(&[
            ("rs/Cargo.toml", &own),
            ("rs/build.rs", &script),
            ("rs/.gitignore", "own.txt\n"),
            ("rs/data/own.txt", "from-this-computer"),
            MAIN,
        ]);
        for has_git in [false, true] {
            if has_git {
                let done = std::process::Command::new("git")
                    .args(["init", "-q"])
                    .current_dir(dir.path().join("rs"))
                    .status();
                assert!(done.expect("git").success());
                std::fs::remove_dir_all(dir.path().join("out")).expect("remove");
            }
            let args = ["import", "rs", "out", "--no-fix", "--json"];
            let (code, json, all) = shibac(dir.path(), &args);
            assert_eq!(code, 0, "{all}");
            has(&findings(&json["data"]), why);
            let found = holders(&dir.path().join("out"), &["from-this-computer"]);
            assert_eq!(found, Vec::<String>::new());
        }
    }
}

/// A library that a script links only at times keeps its `#[link]`.
#[test]
fn a_library_under_a_condition_keeps_its_attribute() {
    let line = "println!(\"cargo:rustc-link-lib=z\");";
    let code = "#[link(name = \"z\")]\nextern \"C\" {\n    fn zlibVersion() -> *const u8;\n}\n\
                fn main() {\n    println!(\"{}\", unsafe { zlibVersion() }.is_null());\n}\n";
    let own = manifest("");
    for (body, is_kept) in [
        (line.to_string(), false),
        (format!("if cfg!(windows) {{ {line} }}"), true),
        (format!("if cfg!(windows) {{ return; }}\n    {line}"), true),
        (format!("for _ in 0..1 {{ {line} }}"), true),
    ] {
        let script = format!("fn main() {{\n    {body}\n}}\n");
        let dir = tree(&[
            ("rs/Cargo.toml", &own),
            ("rs/build.rs", &script),
            ("rs/src/main.rs", code),
        ]);
        let (data, files) = import(&dir);
        let text = &files["src/main.shiba"];
        let is_told = text.contains("link(name") || data["findings"].to_string().contains("#[link");
        assert_eq!(is_told, is_kept, "{body}: {data:#}{text}");
    }
}
