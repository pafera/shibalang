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
    assert!(count > 3, "{count}");
    found.sort();
    found
}

/// What a script reads on this machine and prints is in no file of the new project, whether
/// it fails or not, and in no finding.
#[test]
fn nothing_that_a_script_prints_is_written() {
    let values = ["from-the-variable", "from-the-dot-env", "from-the-home"];
    let (exits, panics) = ("    std::process::exit(3);\n", "    panic!(\"{all}\");\n");
    let one = "include_str!(concat!(env!(\"OUT_DIR\"), \"/a.txt\"))";
    for (end, file) in [("", one), (exits, one), (exits, "1"), (panics, "2")] {
        let script = format!(
            r#"fn read(path: String) -> String {{
    std::fs::read_to_string(path).unwrap_or_default().trim().to_string()
}}
fn main() {{
    let one = std::env::var("SOME_NAME").unwrap_or_default();
    let two = read(".env".to_string());
    let three = read(std::env::var("SOME_HOME").unwrap_or_default() + "/.settings");
    let all = format!("{{one}}` failed: {{two}}` failed on {{one}}` printed `{{three}}`, which {{two}}");
    println!("cargo:rustc-env=ONE={{one}}");
    println!("cargo:rustc-env=TWO={{two}}");
    println!("cargo:rustc-env=THREE={{three}}");
    println!("cargo:rustc-link-lib={{all}}");
    println!("cargo:warning={{all}}");
    println!("{{all}}");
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
