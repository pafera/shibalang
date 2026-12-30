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
                  std::process::Command::new(\"touch\").arg(NAME).status().unwrap();\n    \
                  let text: String = 5;\n}\n";
    let mark = tempfile::tempdir().expect("tempdir");
    let mark = mark.path().join("ran");
    let script = script.replace("NAME", &format!("{:?}", mark.display().to_string()));
    let own = manifest("");
    let dir = tree(&[("rs/Cargo.toml", &own), ("rs/build.rs", &script), MAIN]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 1, "{data:#}");
    assert!(files["build.shiba"].contains("shiba:link-lib=z"));
    let port = &files["PORT.md"];
    assert!(
        port.contains("did not run the `build.shiba` of `app`"),
        "{port}"
    );
    assert!(port.contains("`build.shiba` 6"), "{port}");
    assert!(!mark.exists());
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
        (main("println!(\"{}\", include_str!(\"c/a.c\"));"), "", "it includes a file"),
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
    println!("cargo:rustc-link-{}=x", "lib");
    println!("cargo:rerun-if-changed=data.txt");
    println!("cargo:rerun-if-env-changed=STAGE");
    println!("{}{}", get("OPT_LEVEL"), std::env::var("HOST").is_ok());
    println!("{}", std::env::var("STAGE").is_ok());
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
        "build.rs:11 `cargo:rustc-link-{}=x`: what this tells cargo is put together",
        "build.rs:13 `build.shiba` runs in every build: the Rust script asks cargo to watch a variable",
        "build.rs:14 `OPT_LEVEL`: cargo sets it",
        "build.rs:14 `HOST`: cargo sets it",
        "src/main.rs:2 `option_env!(\"STAMP\")`: `build.rs` sets it",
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
            watch.contains("=data"),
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
