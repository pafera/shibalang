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

/// What a script tells cargo, asks it and writes, up to a program that runs.
#[cfg(unix)]
#[test]
fn a_build_script_becomes_shiba() {
    let script = r#"use std::env;
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=data/words.txt");
    println!("cargo::rustc-check-cfg=cfg(has_x)");
    let out = env::var("OUT_DIR").unwrap();
    let words = std::fs::read_to_string("data/words.txt").unwrap();
    std::fs::write(Path::new(&out).join("words.out"), words.trim()).unwrap();
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    if !(os == "macos" || os == "linux" || os == "windows") {
        panic!("the system is {os}");
    }
    if env::var_os("CARGO_FEATURE_FAST_PATH").is_some() || !env::var("CARGO_FEATURE_FAST_PATH").is_err() {
        panic!("the feature is on");
    }
    if env::var("CARGO_CFG_UNIX").is_ok() && env::var("CARGO_CFG_WINDOWS").is_ok() {
        panic!("one of them");
    }
    if env::var("CARGO_PKG_VERSION").unwrap() != "1.2.3" || env::var("PROFILE").as_deref() != Ok("debug") {
        panic!("the version or the profile");
    }
    let root = env::var("CARGO_MANIFEST_DIR").unwrap();
    std::fs::copy(Path::new(&root).join("data").join("words.txt"), Path::new(&out).join("copy")).unwrap();
    println!("cargo:rustc-link-lib=dylib=c");
    if env::var("TARGET").unwrap().is_empty() {
        println!("cargo::error=no target in {}", out);
    }
}
"#;
    let manifest = manifest("[features]\nfast-path = []\n");
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest),
        ("rs/build.rs", script),
        ("rs/data/words.txt", "one\n"),
        (
            "rs/src/lib.rs",
            "#[link(name = \"c\")]\nextern \"C\" {\n    fn abs(of: i32) -> i32;\n}\n\
             pub fn go() -> i32 {\n    unsafe { abs(-3) }\n}\n",
        ),
        (
            "rs/src/main.rs",
            "fn main() {\n    println!(\"{}\", app::go());\n}\n",
        ),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let found = findings(&data);
    has(
        &found,
        "build.rs:6 `data/words.txt` is copied for the build script: it may hold",
    );
    assert!(files["PORT.md"].contains("Read before you share"));
    hasnt(&found, "cargo:");
    let text = &files["app/build.shiba"];
    for part in [
        "\"shiba:rerun-if-changed=build.shiba\"",
        "\"shiba:rerun-if-changed=data/words.txt\"",
        "\"shiba:link-lib=c\"",
        "SHIBA_PKG_DIR",
    ] {
        assert!(text.contains(part), "no {part} in {text}");
    }
    assert!(!text.contains("cargo:"), "{text}");
    assert!(!files.contains_key("app-bin/build.shiba"));
    let args = [&["run"], crate::build_script_flag()].concat();
    let (code, _, all) = shibac(&dir.path().join("out/app-bin"), &args);
    assert_eq!((code, all.lines().next()), (0, Some("3")), "{all}");
}

/// Nothing runs it in an import, and its errors are found without that.
#[test]
fn a_build_script_is_checked_and_not_run() {
    let script = "fn main() {\n    println!(\"cargo:rustc-link-lib=z\");\n    \
                  let text = String::from(5);\n    panic!(\"it ran\");\n}\n";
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
                "build.rs:7 `cargo:rustc-link-arg=..`: it has no counterpart",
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
    let c = [
        (
            "rs/c/a.c",
            "#if __has_include(\"b.h\")\n#include \"b.h\"\n#endif\n",
        ),
        ("rs/c/b.h", "int a;\n"),
        ("rs/lib/libz.a", ""),
    ];
    let main = |body: &str| format!("fn main() {{\n    {body}\n}}\n");
    for (script, needs, why) in [
        (
            "use vergen::EmitBuilder;\nfn main() {\n    EmitBuilder::builder().emit().unwrap();\n}\n"
                .to_string(),
            "vergen = \"8\"\n",
            "build.rs:1 build script, 4 lines, not converted: it uses `vergen`, and `build.shiba` sees no package",
        ),
        (
            main("cc::Build::new().file(\"c/a.c\").compile(\"a\");"),
            "cc = \"1\"\n",
            "build.rs:2 build script, 3 lines, not converted: it uses `cc`, and `build.shiba` sees no package; name the C files",
        ),
        (
            main("cc::Build::new().file(\"c/a.c\").compile(\"a\");"),
            "cc = \"1\"\n",
            "Cargo.toml:0 build dependency `cc` was left out",
        ),
        (main("println!(\"cargo:rustc-link-search=lib\");"), "", "its `rustc-link-search` may not"),
        (main("println!(\"cargo:rustc-link-search=native={}\", std::env::var(\"OUT_DIR\").unwrap());"), "", "its `rustc-link-search` may not"),
        (main("println!(\"cargo:rustc-link-lib=static=z\");"), "", "its `rustc-link-lib` may not"),
        (main("println!(\"cargo:rustc-link-lib=raw-dylib=z\");"), "", "its `rustc-link-lib` may not"),
        (main("println!(\"cargo:rustc-link-lib={}\", \"z\");"), "", "its `rustc-link-lib` may not"),
        (main("std::fs::write(\"src/made.rs\", \"\").unwrap();"), "", "it writes to what is not known"),
        (main("println!(\"{}\", include_str!(\"c/a.c\"));"), "", "it has `include_str!`, which reads something when it is compiled"),
        (
            "mod sub;\nfn main() {\n    sub::tell();\n}\n".to_string(),
            "",
            "build.rs:1 build script, 4 lines, not converted: it has more than `use` and one `fn main`",
        ),
        (
            "fn main() {\n    tauri_build::build();\n    std::process::exit(0);\n}\n".to_string(),
            "tauri-build = \"2\"\n",
            "Cargo.toml:0 build dependency `tauri-build` was left out",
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
    let script = r#"fn main() {
    println!("cargo:rustc-cfg=has_x");
    println!("cargo:rustc-env=STAMP={}", 5);
    println!("cargo:warning=take care");
    println!("cargo:rustc-link-lib=z");
    println!("cargo:root=/x");
    println!("cargo:rerun-if-changed=data.txt");
    println!("cargo:rerun-if-env-changed=STAGE");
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
        "build.rs:2 `cargo:rustc-cfg=has_x`: a build script cannot set a `cfg`",
        "build.rs:3 `cargo:rustc-env=STAMP=..`: a build script cannot set a variable",
        "build.rs:4 `cargo:warning=..`: shiba shows",
        "build.rs:6 `cargo:root=..`: it is for the build scripts of packages",
        "build.rs:8 `build.shiba` runs in every build: the Rust script asks cargo to watch a variable",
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
                  let way = out.replace('\\\\', \"/\");\n    \
                  std::fs::write(out.clone() + \"/way.bin\", [&[255u8][..], way.as_bytes()].concat()).unwrap();\n    \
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
            "fn main() {\n    println!(\"{}\", include_bytes!(concat!(env!(\"OUT_DIR\"), \"/own.bin\")).len());\n    \
             println!(\"{}\", include_bytes!(concat!(env!(\"OUT_DIR\"), \"/way.bin\")).len());\n}\n",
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
    has(&found, "writes in `way.bin` the path of a directory");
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

/// Without a library each program's package has the script and its files.
#[test]
fn each_package_of_programs_has_the_script() {
    let call = "fn main() {\n    println!(\"{}\", 1 + sub::zero());\n}\n";
    let first = format!("mod sub;\n{call}");
    let second = format!("#[path = \"../../../sub/other.rs\"]\nmod sub;\n{call}");
    let zero = "pub fn zero() -> i32 {\n    0\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
        ("rs/a/Cargo.toml", &manifest("")),
        (
            "rs/a/build.rs",
            "fn main() {\n    std::fs::read(\"one.txt\").unwrap();\n}\n",
        ),
        ("rs/a/one.txt", ""),
        ("rs/a/src/main.rs", &first),
        ("rs/a/src/sub.rs", zero),
        ("rs/a/src/bin/two/main.rs", &second),
        ("rs/a/sub/other.rs", zero),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let packages: Vec<&str> = (data["packages"].as_array().expect("packages").iter())
        .map(|one| one["path"].as_str().expect("path"))
        .collect();
    assert_eq!(packages.len(), 2, "{data:#}");
    for package in packages {
        assert!(files.contains_key(&format!("{package}/build.shiba")));
        assert!(files.contains_key(&format!("{package}/one.txt")));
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
    let library = if cfg!(windows) { "user32" } else { "z" };
    let script = script.replace("lib=z", &format!("lib={library}"));
    let main = "const PLAIN: &str = env!(\"PLAIN\");\nfn main() {\n    \
                let kind = std::option_env!(\n        \"KIND\"\n    );\n    \
                println!(\"{PLAIN} {kind:?}\");\n    \
                show(option_env!(\"COUNT\"));\n    show(option_env!(\"SYSTEM\"));\n    \
                show(option_env!(\"OF_ANOTHER\"));\n    println!(\"env!(\\\"PLAIN\\\")\");\n}\n\
                fn show(value: Option<&str>) {\n    println!(\"{value:?}\");\n}\n";
    let own = manifest("");
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        ("rs/build.rs", &script),
        ("rs/src/main.rs", main),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let found = findings(&data);
    for wanted in [
        "build.rs:4 `cargo:rustc-env=COUNT=..`: a build script cannot set a variable",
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
    let made = format!("leak-{}", std::env::consts::ARCH);
    let values = [
        "from-the-variable",
        "from-the-dot-env",
        "from-the-home",
        &made,
    ];
    let one = "include_str!(concat!(env!(\"OUT_DIR\"), \"/a.txt\"))";
    let plain = |end: &str| {
        format!(
            r#"fn main() {{
    let one = std::env::var("TARGET").unwrap();
    let out = std::env::var("OUT_DIR").unwrap();
    if cfg!(any(unix, windows)) {{
        println!("cargo:rustc-env=TWO=2");
    }}
    eprintln!("error: leak-{{one}}` failed: leak-{{}}", one);
    std::fs::write(std::path::Path::new(&out).join("a.txt"), "plain").unwrap();
{end}}}
"#
        )
    };
    let left = r#"fn read(path: String) -> String {
    std::fs::read_to_string(path).unwrap_or_default().trim().to_string()
}
fn main() {
    let one = std::env::var("SOME_NAME").unwrap_or_default();
    let two = read(".env".to_string());
    let three = read(std::env::var("SOME_HOME").unwrap_or_default() + "/.settings");
    println!("cargo:rustc-env=ONE={one}");
    println!("cargo:rustc-env=TWO={two}");
    println!("cargo:rustc-env=THREE={three}");
    println!("cargo:warning={one}{two}{three}");
    println!("{one}{two}{three}");
    std::fs::write(std::env::var("OUT_DIR").unwrap() + "/a.txt", "plain").unwrap();
}
"#;
    let panics = "    panic!(\"leak-{one}\");\n";
    for (is_left, script, fails, file) in [
        (false, plain(""), false, one),
        (false, plain(panics), true, one),
        (false, plain(panics), true, "2"),
        (true, left.to_string(), false, one),
    ] {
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
            if !fails {
                has(&found, "this is what `build.rs` wrote");
            } else if file == one {
                has(&found, "`build.rs` was run in vain: it failed (exit");
                has(&found, "`cargo build -p app` in the project shows why");
            }
            // The check ran the new script, unless the code lacks the file.
            let why = "'shibac build' in the package's directory shows why";
            assert_eq!(out_has_script(dir.path(), out), !is_left);
            assert_eq!(port.contains(why), fails && file != one, "{port}");
            let found = holders(&dir.path().join(out), &values);
            assert_eq!(found, Vec::<String>::new(), "{port}");
            assert!(!values.iter().any(|value| text.contains(value)), "{text}");
        }
    }
}

/// What the linker says of a library that a script names stays out too.
/// Link.exe takes no empty library.
#[cfg(not(windows))]
#[test]
fn nothing_that_the_linker_prints_is_written() {
    let value = "zzonlyforcargo";
    let own = manifest("");
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        (
            "rs/build.rs",
            // Cargo finds the library by its configuration, so only the new program does not link.
            "fn main() {\n    println!(\"cargo:rustc-link-lib=zzonlyforcargo\");\n}\n",
        ),
        (
            "rs/src/main.rs",
            "fn main() {}\n#[test]\nfn one() {\n    assert_eq!(1 + 1, 2);\n}\n",
        ),
    ]);
    std::fs::create_dir(dir.path().join("rs/lib")).expect("mkdir");
    std::fs::create_dir(dir.path().join("rs/.cargo")).expect("mkdir");
    let config = "[build]\nrustflags = [\"-L\", \"native=lib\"]\n";
    std::fs::write(dir.path().join("rs/.cargo/config.toml"), config).expect("write");
    let library = dir.path().join("rs/lib/libzzonlyforcargo.a");
    std::fs::write(library, "!<arch>\n").expect("write");
    let args = ["--no-fix", "--run-tests", "--allow-unsandboxed-build"];
    let output = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(["import", "rs", "out", "--json"])
        .args(args)
        .output()
        .expect("run shibac");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && !text.contains(value), "{text}");
    let port = std::fs::read_to_string(dir.path().join("out/PORT.md")).expect("PORT.md");
    assert!(!port.contains(value), "{port}");
    assert!(text.contains("a build step failed"), "{text}");
    // A build shows it, as the user asks to see it there.
    let build = crate::shibac_cmd()
        .current_dir(dir.path().join("out"))
        .args(["build", "--json"])
        .args(crate::build_script_flag())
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
        assert!(text.contains("no test was compared"), "{text}");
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

/// Only plain statements of one `main` are converted.
#[test]
fn a_script_that_is_not_plain_is_left() {
    let root = "    let root = std::env::var(\"CARGO_MANIFEST_DIR\").unwrap();\n    \
                let out = std::env::var(\"OUT_DIR\").unwrap();\n";
    let writes = "it writes to what is not known to be a name in `OUT_DIR`";
    let other = "it has code of a kind that the import leaves";
    for (body, why) in [
        (
            "std::fs::write(std::path::Path::new(&root).join(\"a.rs\"), \"\").unwrap();",
            writes,
        ),
        ("std::fs::write(&out, \"\").unwrap();", writes),
        (
            "std::fs::write(std::path::Path::new(&out).join(\"../a.rs\"), \"\").unwrap();",
            "what may lead elsewhere",
        ),
        (
            "std::fs::write(out + \"/a.rs\", \"\").unwrap();",
            "it computes or compares",
        ),
        (
            "std::fs::write(std::env::var(\"PLACE\").unwrap(), \"\").unwrap();",
            "it reads `PLACE`, which cargo's configuration may set",
        ),
        (
            "std::process::Command::new(\"sh\").status().unwrap();",
            "it uses `std::process::Command::new`",
        ),
        (
            "std::fs::read(\"assets/none.txt\").unwrap();",
            "it reads `assets/none.txt`, which is not in the project",
        ),
        (
            "std::fs::read(\"src/main.rs\").unwrap();",
            "it reads `src/main.rs`, which is another file",
        ),
        (
            "std::fs::read(\".hidden\").unwrap();",
            "it reads `.hidden`, which is hidden",
        ),
        (
            "std::fs::read(\"../far.txt\").unwrap();",
            "it reads `../far.txt`, which may be outside",
        ),
        (
            "std::fs::read(\"tools/../words.txt\").unwrap();",
            "`tools/../words.txt`, which may be outside",
        ),
        (
            "std::fs::read(&out).unwrap();",
            "it reads a path that is not known",
        ),
        (
            "std::env::var(\"HOST\").unwrap();",
            "it reads `HOST`, which cargo sets",
        ),
        (
            "let fast = std::env::var(\"CARGO_FEATURE_FAST_PATH\");",
            "it keeps a variable",
        ),
        (
            "std::env::var(\"CARGO_FEATURE_FAST_PATH\").unwrap();",
            "it needs a variable",
        ),
        (
            "eprintln!(\"{:?}\", std::env::var(\"CARGO_FEATURE_FAST_PATH\"));",
            "it prints what goes",
        ),
        (
            "if std::env::var(\"SOME\").is_ok() { panic!(\"no\"); }",
            "it reads `SOME`, which cargo's configuration may set",
        ),
        ("include!(\"more.in\");", "it has `include!`"),
        (
            "print!(\"cargo:rustc-link-lib\"); println!(\"=z\");",
            "it uses `print!`",
        ),
        (
            "println!(\"cargo:rustc-link-{}=x\", \"lib\");",
            "it prints what is made when it runs",
        ),
        (
            "println!(\"cargo:rustc-link-lib={}\", std::env::var(\"SOME\").unwrap());",
            "it reads `SOME`, which",
        ),
        (
            "println!(\"cargo:rustc-link-lib={}\", \"a\\ncargo:x=y\");",
            "it prints what is made",
        ),
        (
            "println!(\"{}\", root);",
            "it prints what is made when it runs",
        ),
        (
            "println!(\"shiba:link-lib=x\");",
            "it prints what is made when it runs",
        ),
        ("#[cfg(windows)] return;", "it has the attribute `cfg`"),
        ("'a: { if cfg!(windows) { break 'a; } }", other),
        ("loop { break; }", other),
        (
            "let (mut p, n) = (1, 2); (p, _) = (n, 1);",
            "it has a `let` that is more",
        ),
        ("(_, _) = (1, 2);", other),
        (
            "let mut dir = Some(out); if let Some(d) = dir.as_mut() { d.push('a'); }",
            other,
        ),
        ("let a = 1 << 31;", "it computes or compares"),
        ("let mut a = \"b\"; a = \"c\";", "it assigns a value"),
        ("let root = \"b\";", "it gives the name `root` twice"),
        (
            "if cfg!(debug_assertions) { panic!(\"no\"); }",
            "it asks a `cfg!`",
        ),
        ("fn f() {}", "it has an item in `main`"),
        ("unsafe { f() }", other),
    ] {
        let script = format!(
            "fn main() {{\n{root}    {body}\n    println!(\"cargo:rustc-link-lib=z\");\n}}\n"
        );
        let more = [
            ("rs/words.txt", ""),
            ("rs/tools/a.txt", ""),
            ("rs/.hidden", ""),
            ("far.txt", ""),
            ("rs/more.in", "f();\n"),
        ];
        let (files, found) = built(&script, "", &more);
        assert!(!files.contains_key("build.shiba"), "{script}");
        assert!(!files.contains_key("words.txt"), "{script}");
        has(&found, "build.rs:4 build script, 6 lines, not converted: ");
        has(&found, why);
    }
    for (script, why) in [
        (
            "use std::env as fs;\nfn main() {}\n",
            "it has a `use` with `*`, `as`",
        ),
        (
            "use std::env::var;\nfn main() {\n    let var = \"a\";\n}\n",
            "it gives the name `var` twice",
        ),
        (
            "#[cfg(windows)]\nfn main() {}\n#[cfg(not(windows))]\nfn main() {\n    println!(\"cargo:rustc-link-lib=z\");\n}\n",
            "build.rs:1 build script, 6 lines, not converted: it has the attribute `cfg`",
        ),
        ("fn a() {}\nfn main() {\n    a();\n}\n", "it has more than `use`"),
    ] {
        let (files, found) = built(script, "", &[]);
        assert!(!files.contains_key("build.shiba"), "{script}");
        has(&found, why);
    }
}

/// Cargo may give a script any variable that it does not set itself: a configuration above the
/// project or of the user has them too.
#[test]
fn a_variable_of_the_user_leaves_the_script_out() {
    let script = "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                  let place = std::env::var(\"MY_PLACE\").unwrap();\n    \
                  std::fs::write(std::path::Path::new(&out).join(\"a.txt\"), place).unwrap();\n}\n";
    let config = "[env]\nMY_PLACE = \"here\"\n";
    for place in [
        "rs/.cargo/config.toml",
        ".cargo/config.toml",
        "home/config.toml",
    ] {
        let (files, found) = built(script, "", &[(place, config)]);
        assert!(!files.contains_key("build.shiba"), "{place}");
        has(
            &found,
            "build.rs:3 build script, 5 lines, not converted: it reads `MY_PLACE`, which cargo's configuration may set",
        );
    }
}

/// What follows a `+` is not of the version before a release.
#[test]
fn a_version_is_cut_as_cargo_does() {
    let script = "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                  let pre = std::env::var(\"CARGO_PKG_VERSION_PRE\").unwrap();\n    \
                  std::fs::write(std::path::Path::new(&out).join(\"a.txt\"), pre).unwrap();\n}\n";
    for (version, pre) in [("1.2.3+a-b", ""), ("1.2.3-b.1+a-c", "b.1")] {
        let own = manifest("").replace("1.2.3", version);
        let (_, files) = import(&tree(&[
            ("rs/Cargo.toml", &own),
            ("rs/build.rs", script),
            MAIN,
        ]));
        let text = &files["build.shiba"];
        assert!(text.contains(&format!("(\"{pre}\".to_string())")), "{text}");
    }
}

/// The import writes files of these names, and a copy is no program.
#[test]
fn a_file_that_would_be_another_leaves_the_script_out() {
    let script =
        |name: &str| format!("fn main() {{\n    std::fs::read(\"{name}\").unwrap();\n}}\n");
    for name in [
        "PORT.md",
        "port.MD",
        "shiba.toml",
        "Shiba.lock",
        "build.shiba",
        "Build.Shiba",
    ] {
        let place = format!("rs/{name}");
        let own = manifest("");
        let dir = tree(&[
            ("rs/Cargo.toml", &own),
            ("rs/build.rs", &script(name)),
            (&place, ""),
            MAIN,
        ]);
        let (data, files) = import(&dir);
        has(
            &findings(&data),
            &format!("it reads `{name}`, which is another file in the new project"),
        );
        assert!(!files.contains_key("build.shiba"), "{name}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let own = manifest("");
        let dir = tree(&[
            ("rs/Cargo.toml", &own),
            ("rs/build.rs", &script("tool.sh")),
            ("rs/tool.sh", ""),
            MAIN,
        ]);
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(dir.path().join("rs/tool.sh"), mode).expect("chmod");
        let (data, files) = import(&dir);
        has(
            &findings(&data),
            "it reads `tool.sh`, which is a program, and a copy would not be",
        );
        assert!(!files.contains_key("build.shiba") && !files.contains_key("tool.sh"));
    }
}

/// The blanks around a line for cargo are not of it.
#[test]
fn a_value_is_written_as_cargo_takes_it() {
    let line = |value: &str| format!("println!(\"  cargo:rustc-env=A={value}  \");");
    let read = "fn main() {\n    println!(\"{:?}\", option_env!(\"A\"));\n}\n";
    for (body, value) in [
        (line("first"), Some("first")),
        (
            format!(
                "{}\n    println!(\"cargo:rustc-env=A=second\");",
                line("first")
            ),
            None,
        ),
        (
            format!(
                "println!(\"cargo:rustc-env=A=first\");\n    {}",
                line("second")
            ),
            None,
        ),
        (
            format!(
                "{}\n    #[cfg(windows)] return;\n    {}",
                line("first"),
                line("second")
            ),
            None,
        ),
        (format!("if cfg!(unix) {{ {} }}", line("first")), None),
    ] {
        let own = manifest("");
        let script = format!("fn main() {{\n    {body}\n}}\n");
        let dir = tree(&[
            ("rs/Cargo.toml", &own),
            ("rs/build.rs", &script),
            ("rs/src/main.rs", read),
        ]);
        let (_, files) = import(&dir);
        let text = &files["src/main.shiba"];
        match value {
            Some(value) => assert!(text.contains(&format!("Some(\"{value}\")")), "{text}"),
            None => assert!(
                !text.contains("first") && !text.contains("second"),
                "{text}"
            ),
        }
    }
}

/// A file that cargo would build into the program, and the import does not run.
#[test]
fn a_plain_script_that_writes_is_converted() {
    let script = r#"use std::{env, fs, path::{Path, PathBuf}};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let out = env::var_os("OUT_DIR").unwrap();
    let from = root.join("assets").join("one.txt");
    println!("cargo:rerun-if-changed={}", from.display());
    fs::create_dir_all(Path::new(&out).join("sub"))?;
    fs::write(Path::new(&out).join("sub/all.txt"), fs::read_to_string(&from)?)?;
    if env::var("CARGO_CFG_TARGET_OS")? == "none" {
        println!("cargo:rustc-link-lib=none");
    }
    Ok(())
}
"#;
    let own = manifest("");
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        ("rs/build.rs", script),
        ("rs/assets/one.txt", "1\n"),
        ("rs/assets/other.txt", ""),
        MAIN,
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    hasnt(&findings(&data), "not converted");
    assert!(files.contains_key("assets/one.txt") && !files.contains_key("assets/other.txt"));
    let args = [&["run"], crate::build_script_flag()].concat();
    let (code, _, all) = shibac(&dir.path().join("out"), &args);
    assert_eq!((code, all.lines().next()), (0, Some("hi")), "{all}");
}

/// Only text that no other line can replace is the value of a variable.
#[test]
fn a_variable_that_more_than_one_line_sets_is_not_written() {
    let line = "println!(\"cargo:rustc-env=KIND=first-text\");";
    for (more, needs) in [
        ("return;", ""),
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

    // Cargo runs it if it may, as before.
    let text =
        "// from-outside\nfn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                std::fs::write(out + \"/a.rs\", \"pub fn a() -> i32 { 7 }\").unwrap();\n}\n";
    let main = "include!(concat!(env!(\"OUT_DIR\"), \"/a.rs\"));\nfn main() {\n    println!(\"{}\", a());\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        ("other.rs", text),
        ("rs/src/main.rs", main),
    ]);
    let args = ["import", "rs", "out", "--no-fix", "--run-macros"];
    let (code, _, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let out = dir.path().join("out");
    let code = std::fs::read_to_string(out.join("src/main.shiba")).expect("main.shiba");
    assert!(code.contains("pub fn a() -> i32"), "{code}");
    assert!(holders(&out, &["from-outside"]).is_empty());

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

        for (script, why) in [
            ("fn main() {\n    println!(\"cargo:rerun-if-changed=a.txt\");\n    println!(\"cargo:rustc-link-lib=z\");\n}\n", "runs in every build"),
            ("fn main() {\n    std::fs::read(\"a.txt\").unwrap();\n}\n", "it reads `a.txt`, which is or goes through a link"),
        ] {
            let dir = tree(&[("rs/Cargo.toml", &own), ("rs/build.rs", script), ("other", "from-outside"), MAIN]);
            symlink(dir.path().join("other"), dir.path().join("rs/a.txt")).expect("link");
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
    let write = "std::fs::write(\"a\", \"b\")";
    for (body, needs, why) in [
        (
            format!("println!(\"cargo:rustc-cfg=a{{}}\", {write}.is_ok());"),
            "",
            "it reads or writes a file in what goes",
        ),
        (
            format!("tauri_build::try_build({write}).unwrap();"),
            tauri,
            "it reads or writes a file in what goes",
        ),
        (
            "tauri_build::try_build(std::env::var(\"SOME\").unwrap()).unwrap();".to_string(),
            tauri,
            "it reads `SOME`, which",
        ),
        (
            "if tauri_build::try_build(a()).is_ok() { generate(); }".to_string(),
            tauri,
            "it calls",
        ),
        (
            "let a = tauri_build::Attributes::new();\n    eprintln!(\"{a:?}\");".to_string(),
            tauri,
            "it prints what goes",
        ),
        (
            "if let Err(e) = tauri_build::try_build(Default::default()) { panic!(\"{e}\"); }"
                .to_string(),
            tauri,
            "it has code of a kind",
        ),
    ] {
        let (files, found) = built(&format!("fn main() {{\n    {body}\n}}\n"), needs, &[]);
        assert!(!files.contains_key("build.shiba"), "{body}");
        has(&found, "not converted: ");
        if !why.contains("calls") {
            has(&found, why);
        }
        if needs == tauri {
            has(&found, "build dependency `tauri-build` was left out");
        }
    }

    let (files, found) = built(
        "fn main() {\n    println!(\"cargo:warning=old\");\n}\n",
        "",
        &[],
    );
    assert!(!files.contains_key("build.shiba"));
    has(&found, "build.rs:2 `cargo:warning=..`: shiba shows");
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

/// Each package gets a script from the Rust one, whatever else that file is.
#[test]
fn a_script_that_is_something_else_too_is_converted_each_time() {
    let member = |name: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"../build.rs\"\n"
        )
    };
    let script =
        "pub fn main() {\n    let name = std::env::var(\"CARGO_PKG_NAME\").unwrap();\n    \
                  let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                  std::fs::write(std::path::Path::new(&out).join(\"a.txt\"), name).unwrap();\n    \
                  println!(\"cargo:rustc-cfg=x\");\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
        ("rs/build.rs", script),
        ("rs/a/Cargo.toml", &member("a")),
        ("rs/a/src/main.rs", MAIN.1),
        ("rs/b/Cargo.toml", &member("b")),
        ("rs/b/src/main.rs", MAIN.1),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    for name in ["a", "b"] {
        let text = &files[&format!("{name}/build.shiba")];
        assert!(
            text.contains(&format!("(\"{name}\".to_string())")),
            "{text}"
        );
    }
    let found = findings(&data);
    for name in ["a", "b"] {
        has(
            &found,
            &format!("build.rs:5 for `{name}`: `cargo:rustc-cfg=x`: a build script"),
        );
    }
    assert!(!data.to_string().contains("build.rs#"), "{data:#}");
    assert!(!files["PORT.md"].contains("build.rs#"));

    let own = manifest("build = \"src/build.rs\"\n");
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        ("rs/src/build.rs", script),
        (
            "rs/src/main.rs",
            "mod build;\nfn main() {\n    println!(\"hi\");\n    if std::env::args().count() > 9 {\n        build::main();\n    }\n}\n",
        ),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let text = &files["src/build.shiba"];
    assert!(
        text.contains("CARGO_PKG_NAME") && text.contains("cargo:rustc-cfg=x"),
        "{text}"
    );
    let text = &files["build.shiba"];
    assert!(
        text.contains("(\"app\".to_string())") && !text.contains("cargo:"),
        "{text}"
    );
    assert!(!data.to_string().contains("build.rs#"), "{data:#}");
}

/// What is said of a script that several packages have names the package.
#[test]
fn the_findings_of_a_shared_script_name_the_package() {
    let member = |name: &str, more: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"../build.rs\"\n{more}"
        )
    };
    let fast = "[features]\nfast = []\n";
    let script = "fn main() {\n    std::fs::read(\"data/in.txt\").unwrap();\n    \
                  if std::env::var(\"CARGO_FEATURE_FAST\").is_ok() {\n        \
                  println!(\"cargo:rustc-link-lib=z\");\n    }\n}\n";
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n",
        ),
        ("rs/build.rs", script),
        ("rs/a/Cargo.toml", &member("a", fast)),
        ("rs/a/data/in.txt", "of a"),
        ("rs/a/src/main.rs", MAIN.1),
        ("rs/b/Cargo.toml", &member("b", fast)),
        ("rs/b/data/in.txt", "of b"),
        ("rs/b/src/main.rs", MAIN.1),
        ("rs/c/Cargo.toml", &member("c", "")),
        ("rs/c/data/in.txt", "of c"),
        ("rs/c/src/main.rs", MAIN.1),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let found = findings(&data);
    let port = &files["PORT.md"];
    for name in ["a", "b"] {
        assert_eq!(files[&format!("{name}/data/in.txt")], format!("of {name}"));
        assert!(files.contains_key(&format!("{name}/build.shiba")));
        let copied = format!("for `{name}`: `{name}/data/in.txt` is copied for the build script");
        has(&found, &format!("build.rs:2 {copied}"));
        assert!(port.contains(&copied), "{port}");
        has(
            &found,
            &format!("build.rs:3 for `{name}`: `CARGO_FEATURE_FAST`: `[env]`"),
        );
    }
    assert!(!files.contains_key("c/build.shiba") && !files.contains_key("c/data/in.txt"));
    let left = "build script, 6 lines, not converted for `c`: it reads `CARGO_FEATURE_FAST`";
    has(&found, &format!("build.rs:3 {left}"));
    let line = port.lines().find(|line| line.contains(left)).expect("c");
    assert!(
        line.contains("`build.rs:3` (Rust)") && !line.contains(".shiba:"),
        "{line}"
    );
    for one in data["findings"].as_array().expect("findings") {
        if one["file"] == "build.rs" {
            assert!(one["shiba"].is_null(), "{one}");
        }
    }
}

/// Cargo gives the variables of a script to the program it starts too.
#[test]
fn a_variable_that_is_read_at_run_time_is_told() {
    let script = "fn main() {\n    println!(\"cargo:rustc-env=KIND=slow\");\n}\n";
    let note =
        "build.rs:2 `cargo:rustc-env=KIND=..`: `cargo run` and `cargo test` also give `KIND`";
    for (body, is_told) in [
        ("println!(\"{}\", env!(\"KIND\"));", false),
        ("println!(\"{:?}\", std::env::var(\"KIND\"));", true),
        (
            "println!(\"{} {:?}\", env!(\"KIND\"), std::env::var_os(\"KIND\"));",
            true,
        ),
        (
            "let name = \"KIND\"; println!(\"{} {:?}\", env!(\"KIND\"), std::env::var(name));",
            true,
        ),
        (
            "println!(\"{} {}\", env!(\"KIND\"), std::env::vars().count());",
            true,
        ),
        ("println!(\"hi\");", true),
    ] {
        let main = format!("fn main() {{\n    {body}\n}}\n");
        let own = manifest("");
        let (data, _) = import(&tree(&[
            ("rs/Cargo.toml", &own),
            ("rs/build.rs", script),
            ("rs/src/main.rs", &main),
        ]));
        let found = findings(&data);
        assert_eq!(
            found.iter().any(|one| one.starts_with(note)),
            is_told,
            "{body}: {found:#?}"
        );
    }
}

/// `[env]` can set what cargo leaves unset.
#[test]
fn a_question_that_a_configuration_can_answer_is_told() {
    let script = "fn main() {\n    \
                  if std::env::var(\"CARGO_FEATURE_FAST_PATH\").is_ok() {\n        println!(\"cargo:rustc-link-lib=z\");\n    }\n    \
                  if std::env::var(\"CARGO_CFG_WINDOWS\").is_ok() {\n        println!(\"cargo:rustc-link-lib=z\");\n    }\n    \
                  if std::env::var(\"CARGO_CFG_TARGET_OS\").unwrap() == \"none\" {\n        println!(\"cargo:rustc-link-lib=z\");\n    }\n}\n";
    let (files, found) = built(script, "", &[]);
    assert!(files.contains_key("build.shiba"));
    for wanted in [
        "build.rs:2 `CARGO_FEATURE_FAST_PATH`: `[env]` of a cargo configuration can set it",
        "build.rs:5 `CARGO_CFG_WINDOWS`: `[env]` of a cargo configuration can set it",
    ] {
        has(&found, wanted);
    }
    hasnt(&found, "`CARGO_CFG_TARGET_OS`");
}

/// Only what a script reads is copied for it, and nothing says that it ran.
#[test]
fn a_file_that_a_script_only_mentions_is_not_copied() {
    let script = "fn main() {\n    eprintln!(\"secrets/prod.txt\");\n    \
                  let keys = std::path::Path::new(\"conf/keys\");\n    \
                  eprintln!(\"{}\", keys.display());\n    \
                  std::fs::read(\"data/a.txt\").unwrap();\n}\n";
    let (files, _) = built(
        script,
        "",
        &[
            ("rs/secrets/prod.txt", "x"),
            ("rs/conf/keys", "x"),
            ("rs/data/a.txt", ""),
        ],
    );
    assert!(files.contains_key("build.shiba") && files.contains_key("data/a.txt"));
    assert!(!files.contains_key("secrets/prod.txt") && !files.contains_key("conf/keys"));
    let port = &files["PORT.md"];
    assert!(port.contains("The import copied these files"), "{port}");
    assert!(!port.contains("A build script ran"), "{port}");
}

/// The value of a line for cargo is in no report.
#[test]
fn no_value_of_a_line_is_quoted() {
    let script = "fn main() {\n    let target = std::env::var(\"TARGET\").unwrap();\n    \
                  println!(\"cargo:rustc-env=A=zzsecret{target}\");\n    \
                  println!(\"cargo:token=zzsecret\");\n    \
                  println!(\"cargo:warning=zzsecret\");\n    \
                  println!(\"cargo:rustc-cfg=level = \\\"zzsecret\\\"\");\n    \
                  println!(\"cargo:rustc-env=B=zzsecret\");\n    LAST\n}\n";
    for last in ["", "println!(\"cargo:rustc-link-lib=static=zzsecret\");"] {
        let own = manifest("");
        let (data, files) = import(&tree(&[
            ("rs/Cargo.toml", &own),
            ("rs/build.rs", &script.replace("LAST", last)),
            MAIN,
        ]));
        assert!(!data.to_string().contains("zzsecret"), "{data:#}");
        assert!(
            !files["PORT.md"].contains("zzsecret"),
            "{}",
            files["PORT.md"]
        );
        if last.is_empty() {
            has(
                &findings(&data),
                "build.rs:6 `cargo:rustc-cfg=level = ..`: a",
            );
        }
    }
}

/// Text of a script or a manifest cannot end its line or its backquotes in `PORT.md`.
#[test]
fn text_of_a_script_stays_in_its_line() {
    let script = "fn main() {\n    println!(\"cargo:rustc-cfg=a`b\\u{1b}[1m\\r# head\");\n    \
                  std::fs::read(\"a`\\n# head\").unwrap();\n}\n";
    let plain = "fn main() {\n    println!(\"cargo:a`b\\u{1b}[1m\\r# head=x\");\n}\n";
    let dep = "[build-dependencies]\n\"a`b\" = { package = \"c`\\n# head\", version = \"1\" }\n";
    for (script, wanted) in [
        (script, "it reads `a'\\n# head`, which"),
        (plain, "`cargo:a'b\\u{1b}[1m\\r# head=..`: it is for"),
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

/// Each file that is copied is named, and nothing starts git.
#[cfg(unix)]
#[test]
fn each_copied_file_is_named() {
    use std::os::unix::fs::PermissionsExt;
    let own = manifest("");
    let script = "fn main() {\n    std::fs::read(\"data/own.txt\").unwrap();\n    \
                  std::fs::read(\"data/all.txt\").unwrap();\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        ("rs/build.rs", script),
        (".gitignore", "own.*\n"),
        ("rs/data/own.txt", ""),
        ("rs/data/all.txt", ""),
        (
            "programs/git",
            // `shibac` itself asks for the commit of the compiler, elsewhere.
            "#!/bin/sh\ntop=$(dirname \"$(dirname \"$0\")\")\n\
             case \"$PWD $*\" in *\"$(basename \"$top\")\"*) touch \"$top/started\" ;; esac\nexit 1\n",
        ),
        MAIN,
    ]);
    // A clone without all objects: git would ask this command for them.
    let place = |name: &str| dir.path().join(name);
    let git = |args: &[&str]| {
        let done = std::process::Command::new("git")
            .args(args)
            .current_dir(place("rs"))
            .output();
        assert!(done.expect("git").status.success());
    };
    git(&["init", "-q"]);
    git(&["config", "core.repositoryformatversion", "1"]);
    git(&["config", "extensions.partialClone", "origin"]);
    git(&["config", "remote.origin.url", "ssh://example.invalid/a"]);
    git(&["config", "remote.origin.promisor", "true"]);
    let command = format!("touch {}; false", place("asked").display());
    git(&["config", "core.sshCommand", &command]);
    std::fs::write(place("rs/.git/HEAD"), format!("{}\n", "1".repeat(40))).expect("HEAD");

    let programs = place("programs");
    let run = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(programs.join("git"), run).expect("chmod");
    let old = std::env::var_os("PATH").expect("PATH");
    let path = std::env::join_paths([programs].into_iter().chain(std::env::split_paths(&old)));
    let mark = path.expect("PATH");
    for out in ["plain", "first"] {
        let mut command = crate::shibac_cmd();
        command
            .current_dir(dir.path())
            .args(["import", "rs", out, "--no-fix"]);
        if out == "first" {
            command.env("PATH", &mark);
        }
        assert!(command.output().expect("run shibac").status.success());
        let port = std::fs::read_to_string(place(out).join("PORT.md")).expect("PORT.md");
        let share = port
            .split("Read before you share")
            .nth(1)
            .expect("the section");
        let share = share.split("\n## ").next().expect("text");
        for name in ["own", "all"] {
            assert!(
                share.contains(&format!("`data/{name}.txt` is copied")),
                "{port}"
            );
        }
        assert!(place(out).join("data/all.txt").is_file());
    }
    assert!(!place("asked").exists() && !place("started").exists());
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
        (format!("return;\n    {line}"), true),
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

/// A build script that a bench has as a module stays when the check takes the bench back, and so
/// does what is said of it.
#[test]
fn a_bench_that_is_taken_back_leaves_the_script() {
    let bench = "#![feature(test)]\nextern crate test;\n#[path = \"../build.rs\"]\nmod script;\n\n\
                 #[bench]\nfn one(b: &mut test::Bencher) {\n    \
                 b.iter(|| no_such_package::twice(1));\n}\n";
    let manifest = manifest("[dev-dependencies]\nno_such_package = \"1\"\n");
    for (script, is_converted) in [
        (
            "fn main() {\n    println!(\"cargo:rustc-link-lib=z\");\n    \
             println!(\"cargo:warning=note\");\n}\n",
            true,
        ),
        ("fn main() {\n    std::process::exit(0);\n}\n", false),
    ] {
        let (data, files) = import(&tree(&[
            ("rs/Cargo.toml", &manifest),
            ("rs/build.rs", script),
            ("rs/src/lib.rs", "pub fn one() {}\n"),
            ("rs/benches/b1.rs", bench),
        ]));
        assert_eq!(data["errors"], 0, "{data:#}");
        let names: Vec<&String> = files.keys().collect();
        assert!(
            !names.iter().any(|name| name.contains("_tests")),
            "{names:?}"
        );
        assert_eq!(files.contains_key("build.shiba"), is_converted, "{names:?}");
        let found = findings(&data);
        has(&found, "benches/b1.rs:0 a bench: in shiba, ");
        let said = if is_converted {
            "build.rs:3 `cargo:warning=..`"
        } else {
            "build.rs:2 build script, 3 lines, not converted"
        };
        has(&found, said);
        hasnt(&found, "is a module of");
    }
}

/// A module `build` is no build script: what is said of it stays when a bench that has it too is
/// taken back.
#[test]
fn a_module_named_build_is_no_script() {
    let bench =
        "#![feature(test)]\nextern crate test;\n#[path = \"../src/build.rs\"]\nmod build;\n\n\
                 #[bench]\nfn one(b: &mut test::Bencher) {\n    \
                 b.iter(|| no_such_package::twice(1));\n}\n";
    let manifest = manifest("[dev-dependencies]\nno_such_package = \"1\"\n");
    let module = "pub fn is_code(name: &str) -> bool {\n    \
                  name.ends_with(\".rs\")\n}\n";
    let (data, files) = import(&tree(&[
        ("rs/Cargo.toml", &manifest),
        ("rs/src/build.rs", module),
        ("rs/src/lib.rs", "pub mod build;\n"),
        ("rs/benches/b1.rs", bench),
    ]));
    let names: Vec<&String> = files.keys().collect();
    assert!(
        !names.iter().any(|name| name.contains("_tests")),
        "{names:?}"
    );
    let found = findings(&data);
    has(&found, "benches/b1.rs:0 a bench: in shiba, ");
    has(&found, "src/build.rs:2 ");
    hasnt(&found, "is a module of");
    assert!(files["PORT.md"].contains("src/build.shiba:2"));
}

/// Nothing is said of what a script made for a bench that stays behind.
#[test]
fn a_bench_that_stays_behind_holds_nothing_that_a_script_made() {
    let own = manifest("[[bench]]\nname = \"stay\"\nharness = false\n");
    let script = "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                  std::fs::write(out + \"/a.txt\", \"a\").unwrap();\n    \
                  std::process::exit(0);\n}\n";
    let bench = "fn main() {\n    \
                 println!(\"{}\", include_str!(concat!(env!(\"OUT_DIR\"), \"/a.txt\")));\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", &own),
        ("rs/build.rs", script),
        ("rs/src/lib.rs", "pub fn one() {}\n"),
        ("rs/benches/stay.rs", bench),
    ]);
    let args = ["import", "rs", "out", "--run-macros", "--json"];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let found = findings(&json["data"]);
    has(&found, "benches/stay.rs:0 a bench: ");
    hasnt(&found, "on this computer");
    let port = std::fs::read_to_string(dir.path().join("out/PORT.md")).expect("PORT.md");
    assert!(!port.contains("Read before you share"), "{port}");
}

/// Cargo links for the examples too if there is no library.
#[test]
fn an_example_of_a_program_has_the_script() {
    let script = "fn main() {\n    println!(\"cargo:rustc-link-lib=z\");\n}\n";
    let example = ("rs/examples/ex.rs", "fn main() {}\n");
    let (files, _) = built(script, "", &[example]);
    assert!(files["build.shiba"].contains("shiba:link-lib=z"));
    assert_eq!(files["app-examples/build.shiba"], files["build.shiba"]);
    let library = ("rs/src/lib.rs", "pub fn one() {}\n");
    let (files, _) = built(script, "", &[example, library]);
    let with = files.keys().filter(|name| name.ends_with("build.shiba"));
    assert_eq!(with.collect::<Vec<_>>(), ["app/build.shiba"]);
}

/// A script may be an example too.
#[test]
fn an_example_that_is_the_script_too_is_converted_each_time() {
    let manifest = manifest("build = \"examples/ex.rs\"\n");
    let script = "fn main() {\n    println!(\"cargo:rustc-link-lib=z\");\n}\n";
    let (data, files) = import(&tree(&[
        ("rs/Cargo.toml", &manifest),
        ("rs/examples/ex.rs", script),
        ("rs/src/lib.rs", "pub fn one() {}\n"),
    ]));
    assert_eq!(data["errors"], 0, "{data:#}");
    assert!(files["build.shiba"].contains("shiba:link-lib=z"));
    assert!(files["app-examples/src/bin/ex.shiba"].contains("cargo:rustc-link-lib=z"));
}

/// A character that is not seen is written out wherever a script's name or word is told.
#[cfg(unix)]
#[test]
fn unseen_characters_of_a_script_are_written_out() {
    let manifest = manifest("build = \"a\u{2800}b.rs\"\n");
    let left = "fn main() {\n    std::process::exit(0);\n}\n";
    let file = "fn main() {\n    println!(\"cargo:rerun-if-changed=x\u{3164}y.txt\");\n    \
                let text = std::fs::read_to_string(\"x\u{3164}y.txt\").unwrap();\n    \
                println!(\"cargo:rustc-env=N\u{34f}={}\", text);\n}\n";
    let code = "const A: Option<&str> = option_env!(\"N\u{34f}\");\n\
                const B: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/z\u{2800}.txt\"));\n\
                fn main() {\n    println!(\"{A:?} {B}\");\n}\n";
    for script in [left, file] {
        let (data, files) = import(&tree(&[
            ("rs/Cargo.toml", &manifest),
            ("rs/a\u{2800}b.rs", script),
            ("rs/x\u{3164}y.txt", ""),
            ("rs/src/main.rs", code),
        ]));
        let found = findings(&data);
        has(&found, "\\u{2800}");
        let port = &files["PORT.md"];
        for text in found
            .iter()
            .map(|one| one.split_once(' ').map_or("", |(_, text)| text))
        {
            assert!(
                !text.contains(['\u{2800}', '\u{3164}', '\u{34f}']),
                "{text:?}"
            );
        }
        assert!(
            !port.contains(['\u{2800}', '\u{3164}', '\u{34f}']),
            "{port:?}"
        );
    }
}

/// An error in code that a script made quotes nothing after the import made edits either.
#[cfg(unix)]
#[test]
fn an_edit_beside_made_code_quotes_nothing() {
    let script = "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                  std::fs::write(format!(\"{out}/made.rs\"), \"pub fn s3cret() -> i32 { let s3cret_name = missing_s3cret(); s3cret_name }\\n\").unwrap();\n}\n";
    let code = "include!(concat!(env!(\"OUT_DIR\"), \"/made.rs\"));\n\n\
                fn main() {\n    let n = -1;\n    println!(\"{:x} {}\", n, s3cret());\n}\n";
    let code = code.replace("s3cret()", "one()") + "fn one() -> i32 {\n    1\n}\n";
    let manifest = manifest("");
    let dir = tree(&[
        ("rs/Cargo.toml", &manifest),
        ("rs/build.rs", script),
        ("rs/src/main.rs", &code),
    ]);
    let (code, json, all) = shibac(
        dir.path(),
        &["import", "rs", "out", "--run-macros", "--json"],
    );
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 1, "{all}");
    let port = std::fs::read_to_string(dir.path().join("out/PORT.md")).expect("PORT.md");
    assert!(!all.contains("s3cret"), "{all}");
    assert!(!port.contains("s3cret"), "{port}");
}
