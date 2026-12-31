//! `shibac import` of what `tauri-build` puts into and beside a program.

use std::fs;

use tempfile::TempDir;

use crate::import::{findings, has, import, shibac, tree};

const CARGO: &str = "[package]\nname = \"app\"\nversion = \"1.2.3\"\nedition = \"2021\"\n\n\
                     [build-dependencies]\ntauri-build = \"2\"\n";
const MAIN: &str = "fn main() {\n    println!(\"hi\");\n}\n";
const BUILD: &str = "fn main() {\n    tauri_build::build()\n}\n";

/// The new `shiba.toml` from `[windows]` to the profiles.
fn tables(text: &str) -> &str {
    let from = text.find("\n[windows]").expect("[windows]");
    let end = text.find("\n[profile").expect("a profile");
    text[from..end].trim()
}

fn project(script: &str, config: &str, more: &[(&str, &str)]) -> TempDir {
    let files = [
        ("rs/Cargo.toml", CARGO),
        ("rs/build.rs", script),
        ("rs/src/main.rs", MAIN),
        ("rs/tauri.conf.json", config),
        ("rs/icons/icon.ico", "icon"),
    ];
    tree(&[&files[..], more].concat())
}

fn hasnt(found: &[String], text: &str) {
    assert!(!found.iter().any(|one| one.contains(text)), "{found:#?}");
}

#[test]
fn a_program_gets_the_icon_and_the_names_of_the_configuration() {
    let config = r#"{
  "productName": "My \"App\"",
  "version": "1.2.3",
  "identifier": "org.example.app",
  "bundle": { "icon": ["icons/a.png", "art/own.ico"], "copyright": "(c) me", "publisher": "Me" }
}"#;
    let dir = project(BUILD, config, &[("rs/art/own.ico", "own")]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let manifest = &files["shiba.toml"];
    assert_eq!(
        tables(manifest),
        "[windows]\nicon = \"art/own.ico\"\nproduct-name = 'My \"App\"'\n\
         file-description = 'My \"App\"'\ncompany-name = \"Me\"\ncopyright = \"(c) me\""
    );
    assert!(manifest.contains("shibac = \">=0.2.8\""), "{manifest}");
    assert_eq!(files["art/own.ico"], "own");
    let found = findings(&data);
    hasnt(&found, "tauri");
    hasnt(&found, "installer");

    // What is not said is what `tauri-build` takes then.
    let dir = project(
        BUILD,
        "{ \"identifier\": \"org.example.app\", \"version\": \"2.0.0\" }",
        &[],
    );
    let (data, files) = import(&dir);
    assert_eq!(
        tables(&files["shiba.toml"]),
        "[windows]\nicon = \"icons/icon.ico\"\nproduct-name = \"app\"\n\
         file-description = \"app\"\ncompany-name = \"example\""
    );
    has(
        &findings(&data),
        "is `1.2.3`, that of the package, not `2.0.0`",
    );

    let dir = project(BUILD, "{ \"bundle\": { \"icon\": [\"no.ico\"] } }", &[]);
    let (data, _) = import(&dir);
    has(
        &findings(&data),
        "tauri.conf.json:1 a Windows program gets no icon, as `no.ico`",
    );
}

#[test]
fn the_script_names_the_icon_and_the_manifest() {
    let with = |attributes: &str| {
        format!(
            "fn main() {{\n    let attributes = tauri_build::Attributes::new().windows_attributes(\n        \
             {attributes});\n    tauri_build::try_build(attributes).unwrap();\n}}\n"
        )
    };
    let linked = r#"fn main() {
    let mut attributes = tauri_build::Attributes::new();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        let file = std::path::Path::new(&dir).join("app.xml");
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", file.display());
        attributes = attributes
            .windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest());
    }
    tauri_build::try_build(attributes).unwrap();
}
"#;
    let new = "tauri_build::WindowsAttributes::new()";
    for (script, manifest, note) in [
        (linked.to_string(), Some("app.xml"), ""),
        (
            "fn main() {\n    println!(\"cargo:rustc-link-arg=/MANIFESTINPUT:app.xml\");\n    tauri_build::build()\n}\n"
                .to_string(),
            Some("app.xml"),
            "",
        ),
        (
            with(&format!("{new}.app_manifest(include_str!(\"app.xml\"))")),
            Some("app.xml"),
            "",
        ),
        (
            with(&format!("{new}.app_manifest(\"<xml/>\")")),
            Some("windows-app-manifest.xml"),
            "",
        ),
        (
            with("tauri_build::WindowsAttributes::new_without_app_manifest()"),
            None,
            "build.rs:3 `new_without_app_manifest`: a Windows program gets the default manifest",
        ),
        (
            with(&format!("{new}.app_manifest(include_str!(\"none.xml\"))")),
            None,
            "the manifest `none.xml` is left out",
        ),
        (
            with(&format!("{new}.append_rc_content(\"x\")")),
            None,
            "`append_rc_content`: this has no counterpart",
        ),
        (
            "fn main() {\n    println!(\"cargo:rustc-link-arg=/MANIFESTINPUT:../app.xml\");\n    tauri_build::build()\n}\n"
                .to_string(),
            None,
            "the manifest `../app.xml` is left out",
        ),
    ] {
        let (data, files) = import(&project(&script, "{}", &[("rs/app.xml", "<xml/>")]));
        let text = &files["shiba.toml"];
        let line = manifest.map(|name| format!("[windows]\nmanifest = \"{name}\"\n"));
        let is_there = tables(text).starts_with(line.as_deref().unwrap_or("[windows]\nicon"));
        assert!(is_there, "{script}{text}{:#?}", findings(&data));
        if let Some(name) = manifest {
            assert_eq!(files[name], "<xml/>", "{script}");
        }
        let found = findings(&data);
        if note.is_empty() {
            hasnt(&found, "build.rs");
        } else {
            has(&found, note);
        }
    }

    let icon = with(&format!("{new}.window_icon_path(\"own.ico\")"));
    let (_, files) = import(&project(&icon, "{}", &[("rs/own.ico", "own")]));
    assert!(tables(&files["shiba.toml"]).contains("icon = \"own.ico\"\n"));
}

/// The tests of a library are programs too, so it gets the manifest.
#[test]
fn a_library_gets_the_manifest_only() {
    let cargo = format!("{CARGO}\n[lib]\nname = \"app_lib\"\n");
    let script = "fn main() {\n    println!(\"cargo:rustc-link-arg=/MANIFESTINPUT:app.xml\");\n    tauri_build::build()\n}\n";
    let dir = project(
        script,
        "{ \"bundle\": { \"resources\": [\"data\"] } }",
        &[
            ("rs/src/lib.rs", "pub fn f() {}\n"),
            ("rs/app.xml", "<xml/>"),
            ("rs/data/a.txt", "a"),
        ],
    );
    fs::write(dir.path().join("rs/Cargo.toml"), cargo).expect("write");
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let names: Vec<&String> = files
        .keys()
        .filter(|name| name.ends_with("shiba.toml"))
        .collect();
    let (mut libraries, mut programs) = (0, 0);
    for name in names {
        let table = tables(&files[name]);
        let dir = name.trim_end_matches("shiba.toml");
        assert!(files.contains_key(&format!("{dir}app.xml")), "{files:#?}");
        if table.contains("[resources]") {
            programs += 1;
            assert!(
                files.contains_key(&format!("{dir}data/a.txt")),
                "{files:#?}"
            );
            assert!(table.contains("icon = "), "{table}");
        } else {
            libraries += 1;
            assert_eq!(
                table,
                "[windows] # for the test programs\nmanifest = \"app.xml\""
            );
            assert!(
                !files.contains_key(&format!("{dir}icons/icon.ico")),
                "{files:#?}"
            );
        }
    }
    assert_eq!((libraries, programs), (1, 1));
}

const DATA: &[(&str, &str)] = &[
    ("rs/data/one.txt", "one"),
    ("rs/data/in/two.txt", "two"),
    ("rs/data/in/pic.png", "pic"),
    ("rs/read.me", "read"),
    ("rs/src/away.txt", "away"),
];

/// Imports, builds, and gives the lines of `[resources]`, the findings and what is beside the
/// program.
fn resources(config: &str, more: &[(&str, &str)]) -> (Vec<String>, Vec<String>, Vec<String>) {
    let dir = project(BUILD, config, &[DATA, more].concat());
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let table = tables(&files["shiba.toml"]);
    let lines = table
        .split_once("[resources]\n")
        .map_or("", |(_, lines)| lines);
    let (code, _, all) = shibac(&dir.path().join("out"), &["build"]);
    assert_eq!(code, 0, "{all}");
    let out = dir.path().join("out/target/shiba/debug");
    let mut beside = Vec::new();
    let mut left = vec![out.clone()];
    while let Some(at) = left.pop() {
        for entry in fs::read_dir(at).expect("read").flatten() {
            let path = entry.path();
            let name = path
                .strip_prefix(&out)
                .expect("below")
                .display()
                .to_string();
            let name = name.replace('\\', "/");
            if path.is_dir() && name != "incremental" {
                left.push(path);
            } else if path.is_file()
                && ![
                    "app",
                    "app.exe",
                    "app.panic.o",
                    "app.pdb",
                    "lock-stamps.json",
                ]
                .contains(&&*name)
            {
                beside.push(name);
            }
        }
    }
    beside.sort();
    (
        lines.lines().map(str::to_string).collect(),
        findings(&data),
        beside,
    )
}

#[test]
fn resources_go_where_tauri_puts_them() {
    // The list keeps the paths.
    let list = r#"{ "bundle": { "resources": ["read.me", "./data/**/*.txt", "data/in"] } }"#;
    let (lines, found, beside) = resources(list, &[]);
    assert_eq!(
        lines,
        [
            "\"read.me\" = \"read.me\"",
            "\"data/**/*.txt\" = \"data/\"",
            "\"data/in\" = \"data/in\"",
        ]
    );
    hasnt(&found, "resources");
    assert_eq!(
        beside,
        [
            "data/in/pic.png",
            "data/in/two.txt",
            "data/one.txt",
            "read.me"
        ]
    );

    // The map gives them; a pattern puts all into one folder.
    let map = r#"{ "bundle": { "resources": {
        "data/": "all", "data/in/*": "flat/", "read.me": "../up/", "src/away.txt": "",
        "data/**/*.png": "pics"
    } } }"#;
    let (lines, found, beside) = resources(map, &[]);
    assert!(
        lines.contains(&"\"data/in/*\" = \"flat/\"".to_string()),
        "{lines:#?}"
    );
    has(
        &found,
        "`data/**/*.png` of `bundle.resources` puts files of several folders into one",
    );
    assert_eq!(
        beside,
        [
            "_up_/up",
            "all/in/pic.png",
            "all/in/two.txt",
            "all/one.txt",
            "away.txt",
            "flat/pic.png",
            "flat/two.txt",
            "pics/pic.png",
        ]
    );
}

/// The place that comes out counts, not the text it is made of.
#[test]
fn a_resource_that_cannot_be_named_is_told() {
    for (entry, why) in [
        (r#""none.txt": "x""#, "it is not in the project"),
        (r#""../../none.txt": "x""#, "is not put beside the program"),
        (r#""/etc/hosts": "x""#, "is not put beside the program"),
        (r#""data/*.gif": "x""#, "it matches no file"),
        (r#""data/**": "x""#, "it matches no file"),
        (r#""data/[a-z]*": "x""#, "has only `*`"),
        (r#"".env": "x""#, "it is hidden"),
        (r#""target/x": "x""#, "a build makes it"),
        (r#""read.me": ".{exe}./x""#, "keeps no name with braces"),
        (r#""read.me": "a/{target}""#, "keeps no name with braces"),
        (r#""read.me": "a./x""#, "is no name that every system has"),
        (
            r#""read.me": "a\\..\\..\\x""#,
            "is not put beside the program",
        ),
        (r#""{exe}": "x""#, "stands for others"),
    ] {
        let config = format!("{{ \"bundle\": {{ \"resources\": {{ {entry} }} }} }}");
        // On Windows `\` parts names, and nothing leads up from there.
        if cfg!(windows) && entry.contains('\\') {
            continue;
        }
        let more = [
            ("rs/.env", "secret"),
            ("rs/target/x", "x"),
            ("rs/{exe}", "x"),
        ];
        let (lines, found, beside) = resources(&config, &more);
        assert_eq!(
            (lines.len(), beside.len()),
            (0, 0),
            "{entry} {lines:?} {beside:?}"
        );
        assert!(
            found.iter().any(|one| one.contains(why)),
            "{entry} {found:#?}"
        );
    }
}

#[test]
fn a_helper_program_goes_beside_the_program() {
    let config = r#"{ "bundle": { "externalBin": ["bin/tool", "bin/none", "../tool"] } }"#;
    let triples = [
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
    ];
    let mut files: Vec<(String, String)> = (triples.iter())
        .map(|triple| {
            (
                format!("rs/bin/tool-{triple}"),
                "#!/bin/sh\necho hi\n".to_string(),
            )
        })
        .collect();
    files.push((
        "rs/bin/tool-x86_64-pc-windows-msvc.exe".to_string(),
        "x".to_string(),
    ));
    files.push(("rs/bin/tool-notes.txt".to_string(), "no".to_string()));
    let more: Vec<(&str, &str)> = (files.iter())
        .map(|(path, text)| (&**path, &**text))
        .collect();
    let dir = project(BUILD, config, &more);
    #[cfg(unix)]
    for (path, _) in &files {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.path().join(path);
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let (data, new) = import(&dir);
    let table = tables(&new["shiba.toml"]);
    assert!(
        table.ends_with("[resources]\n\"bin/tool-{target}{exe}\" = \"tool{exe}\""),
        "{table}"
    );
    assert!(!new.contains_key("bin/tool-notes.txt"));
    let found = findings(&data);
    has(&found, "`bin/none` of `bundle.externalBin` is not put beside the program: the project has no `bin/none-<target>`");
    has(&found, "`../tool` of `bundle.externalBin`");
    let (code, _, all) = shibac(&dir.path().join("out"), &["build"]);
    assert_eq!(code, 0, "{all}");
    let tool = dir
        .path()
        .join("out/target/shiba/debug")
        .join(crate::exe_name("tool"));
    assert!(tool.is_file());
    #[cfg(unix)]
    {
        let output = std::process::Command::new(tool).output().expect("run");
        assert_eq!(output.stdout, b"hi\n");
    }
}

#[test]
fn what_an_installer_needs_is_told_in_one_line() {
    let config = r#"{
  "bundle": {
    "active": true,
    "targets": ["nsis", "dmg"],
    "macOS": { "signingIdentity": "-", "entitlements": null },
    "windows": { "nsis": { "installerHooks": "hooks.nsh" } }
  }
}"#;
    let (data, _) = import(&project(BUILD, config, &[]));
    let found = findings(&data);
    let told: Vec<&String> = found
        .iter()
        .filter(|one| one.contains("installer"))
        .collect();
    assert_eq!(told.len(), 1, "{found:#?}");
    assert!(
        told[0].contains(
            "tauri.conf.json:2 no tool makes an installer or a package of the program from \
             `bundle.targets` (`nsis`, `dmg`); without a counterpart: `macOS.signingIdentity`, \
             `windows.nsis.installerHooks`"
        ),
        "{told:?}"
    );
}

#[test]
fn dev_is_a_debug_build() {
    let main = "fn main() {\n    #[cfg(dev)]\n    println!(\"dev\");\n    println!(\"{}\", cfg!(not(dev)));\n}\n";
    let dir = project(BUILD, "{}", &[]);
    fs::write(dir.path().join("rs/src/main.rs"), main).expect("write");
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let text = &files["src/main.shiba"];
    assert!(
        text.contains("#[cfg(debug_assertions)]") && !text.contains("(dev)"),
        "{text}"
    );
    let found = findings(&data);
    let told = found
        .iter()
        .filter(|one| one.contains("`cfg(dev)` is `cfg(debug_assertions)`"));
    assert_eq!(told.count(), 2, "{found:#?}");
    has(&found, "main.rs:2 `cfg(dev)`");
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!((code, all.starts_with("dev\nfalse\n")), (0, true), "{all}");
}
