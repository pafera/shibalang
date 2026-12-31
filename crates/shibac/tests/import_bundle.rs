//! `shibac import` of what `tauri-build` puts into and beside a program.

use std::fs;

use tempfile::TempDir;

use crate::import::{findings, has, import, shibac, tree};

const CARGO: &str = "[package]\nname = \"app\"\nversion = \"1.2.3\"\nedition = \"2021\"\n\n\
                     [build-dependencies]\ntauri-build = \"2\"\n";
const MAIN: &str = "fn main() {\n    println!(\"hi\");\n}\n";
const BUILD: &str = "fn main() {\n    tauri_build::build()\n}\n";

/// `.ico` files of one pixel, a black and a grey one.
const ICON: &str = "\0\0\x01\0\x01\0\x01\x01\x02\0\x01\0\x01\0\x38\0\0\0\x16\0\0\0\x28\0\0\0\
     \x01\0\0\0\x02\0\0\0\x01\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\
     \0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
const OWN: &str = "\0\0\x01\0\x01\0\x01\x01\x02\0\x01\0\x01\0\x38\0\0\0\x16\0\0\0\x28\0\0\0\
     \x01\0\0\0\x02\0\0\0\x01\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\
     \0\0\0\0\0\0\0\0\0\0\x60\x60\x60\0\0\0\0\0\0\0\0\0\0\0\0\0";

/// The least that is a manifest.
const XML: &str = "<assembly xmlns=\"urn:schemas-microsoft-com:asm.v1\" manifestVersion=\"1.0\"/>";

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
        ("rs/icons/icon.ico", ICON),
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
    let dir = project(BUILD, config, &[("rs/art/own.ico", OWN)]);
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let manifest = &files["shiba.toml"];
    assert_eq!(
        tables(manifest),
        "[windows]\nicon = \"art/own.ico\"\nproduct-name = 'My \"App\"'\n\
         file-description = 'My \"App\"'\ncompany-name = \"Me\"\ncopyright = \"(c) me\""
    );
    assert!(manifest.contains("shibac = \">=0.2.8\""), "{manifest}");
    assert_eq!(files["art/own.ico"], OWN);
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
            with(&format!("{new}.app_manifest(r#\"{XML}\"#)")),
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
        let (data, files) = import(&project(&script, "{}", &[("rs/app.xml", XML)]));
        let text = &files["shiba.toml"];
        let line = manifest.map(|name| format!("[windows]\nmanifest = \"{name}\"\n"));
        let is_there = tables(text).starts_with(line.as_deref().unwrap_or("[windows]\nicon"));
        assert!(is_there, "{script}{text}{:#?}", findings(&data));
        if let Some(name) = manifest {
            assert_eq!(files[name], XML, "{script}");
        }
        let found = findings(&data);
        if note.is_empty() {
            hasnt(&found, "build.rs");
        } else {
            has(&found, note);
        }
    }

    let icon = with(&format!("{new}.window_icon_path(\"own.ico\")"));
    let (_, files) = import(&project(&icon, "{}", &[("rs/own.ico", OWN)]));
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
            ("rs/app.xml", XML),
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
            if path.is_dir() && ![shiba_pkg::out::INCREMENTAL, shiba_pkg::out::C].contains(&&*name)
            {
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
  "identifier": "org.example.app",
  "plugins": { "updater": {}, "deep-link": { "desktop": { "schemes": ["one", "two"] } } },
  "mainBinaryName": "a/b",
  "build": { "frontendDist": ["a.html"], "beforeBundleCommand": "make more" },
  "bundle": {
    "active": true,
    "targets": ["nsis", "msi", "deb"],
    "macOS": { "signingIdentity": "-", "entitlements": null, "dmg": { "windowSize": 1 } },
    "fileAssociations": [{ "ext": ["x"] }],
    "linux": { "deb": { "depends": [] } }, "license": "MIT", "licenseFile": "a", "longDescription": "b",
    "shortDescription": "c", "vscode": "d",
    "windows": {
      "certificateThumbprint": "AB", "digestAlgorithm": "x", "timestampUrl": "y", "tsp": true,
      "signCommand": "s", "webviewInstallMode": { "type": "downloadBootstrapper", "silent": false },
      "nsis": { "template": "own.nsi", "headerImage": "h", "sidebarImage": "i", "compression": "none",
        "installMode": "all" }
    }
  }
}"#;
    let (data, files) = import(&project(BUILD, config, &[]));
    let found = findings(&data);
    let told: Vec<&String> = found
        .iter()
        .filter(|one| one.contains("without a counterpart"))
        .collect();
    assert_eq!(told.len(), 1, "{found:#?}");
    assert!(
        told[0].contains(
            "it does not make `msi`, `deb`, make the files of the updater, notarize or sign for \
             Windows; without a counterpart: "
        ),
        "{told:?}"
    );
    // Each of them, however many there are.
    for name in [
        "macOS.dmg.windowSize",
        "license",
        "licenseFile",
        "longDescription",
        "shortDescription",
        "vscode",
        "windows.certificateThumbprint",
        "windows.digestAlgorithm",
        "windows.timestampUrl",
        "windows.tsp",
        "windows.signCommand",
        "windows.nsis.template",
        "windows.nsis.headerImage",
        "windows.nsis.sidebarImage",
        "windows.nsis.compression",
    ] {
        assert!(told[0].contains(&format!("`{name}`")), "{name}: {told:?}");
    }
    for text in [
        "the links `one`, `two` are not given to the program",
        "its registry keys `Software\\Classes\\one`, `Software\\Classes\\two` stay",
        "`bundle.fileAssociations` is left out",
        "`mainBinaryName` is left out of `[bundle]`: `a/b` is no name for a program",
        "`build.frontendDist` is left out of `[bundle]`: it is a list of files",
        "`shibac bundle` does not run `make more` between the build and the bundle",
        "`all` is none of `currentUser`, `perMachine` and `both`",
        "WebView2 is always installed without its window",
    ] {
        has(&found, text);
    }
    assert!(files["shiba.toml"].contains("[bundle]"), "{data:#}");

    // Tauri makes none if it is not active.
    let config = r#"{ "identifier": "org.example.app", "bundle": { "targets": "all" } }"#;
    let (data, files) = import(&project(BUILD, config, &[]));
    hasnt(&findings(&data), "bundle");
    assert!(!files["shiba.toml"].contains("[bundle"));
}

#[test]
fn an_installer_is_that_of_the_configuration() {
    let config = r#"{
  "productName": "My App",
  "identifier": "org.example.app",
  "mainBinaryName": "my-program",
  "build": { "frontendDist": "../dist", "beforeBuildCommand": "npm run \"build\"" },
  "bundle": {
    "active": true,
    "targets": ["app", "dmg", "nsis", "msi"],
    "icon": ["icons/a.icns", "icons/icon.ico"],
    "category": "DeveloperTool",
    "homepage": "https://example.org",
    "macOS": {
      "minimumSystemVersion": "12.0", "signingIdentity": "-", "hardenedRuntime": false,
      "entitlements": "mac/app.entitlements"
    },
    "windows": {
      "allowDowngrades": false,
      "webviewInstallMode": { "type": "skip" },
      "nsis": {
        "installMode": "both", "installerHooks": "windows/hooks.nsh", "installerIcon": "icons/icon.ico",
        "startMenuFolder": "Example", "languages": ["German", "Klingon"],
        "minimumWebview2Version": "120.0"
      }
    }
  }
}"#;
    let dir = project(
        BUILD,
        "{}",
        &[
            ("rs/Cargo.toml", "[workspace]\nmembers = [\"app\"]\n"),
            ("rs/app/Cargo.toml", &CARGO.replace("\"app\"", "\"my-app\"")),
            ("rs/app/build.rs", BUILD),
            ("rs/app/src/main.rs", MAIN),
            ("rs/app/src/bin/my-tool.rs", MAIN),
            ("rs/app/tauri.conf.json", config),
            ("rs/app/icons/icon.ico", "icon"),
            ("rs/app/icons/a.icns", "icns"),
            ("rs/app/mac/app.entitlements", "rights"),
            ("rs/app/Info.plist", "keys"),
            ("rs/app/windows/hooks.nsh", "!include \"more.nsh\"\n"),
            ("rs/package.json", "{}"),
            ("rs/dist/index.html", "<p>"),
        ],
    );
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let text = tables(&files["app/shiba.toml"]);
    let from = text.find("[bundle]").unwrap_or_else(|| panic!("{data:#}"));
    let text = &text[from..];
    assert_eq!(
        text,
        r#"[bundle]
identifier = "org.example.app"
targets = ["app", "dmg", "nsis"]
homepage = "https://example.org"
category = "DeveloperTool"
icon = "icons/a.icns"
main = "my-app"

[bundle.programs]
"my-app" = "my-program"

[bundle.front-end]
dir = "../dist"
command = 'npm run "build"'
command-dir = ".."

[bundle.macos]
minimum-system-version = "12.0"
signing-identity = "-"
hardened-runtime = false
entitlements = "mac/app.entitlements"
info-plist = "Info.plist"

[bundle.nsis]
install-mode = "both"
installer-hooks = "windows/hooks.nsh"
installer-icon = "icons/icon.ico"
start-menu-folder = "Example"
languages = ["German"]
webview2 = "skip"
minimum-webview2-version = "120.0"
allow-downgrades = false"#
    );
    for (file, content) in [
        ("icons/a.icns", "icns"),
        ("mac/app.entitlements", "rights"),
        ("Info.plist", "keys"),
        ("windows/hooks.nsh", "!include \"more.nsh\"\n"),
    ] {
        assert_eq!(files[&format!("app/{file}")], content, "{file}");
    }
    let found = findings(&data);
    has(&found, "it does not make `msi`, notarize");
    has(&found, "NSIS has no language `Klingon`");
    has(
        &found,
        "`app/windows/hooks.nsh` may name files and plugins of its own",
    );
}

/// The new manifest can be read whatever a configuration has.
#[test]
fn an_installer_takes_no_value_that_shibac_refuses() {
    let config = r#"{
  "productName": "A/B: ${X}",
  "identifier": "org.example.app",
  "build": { "frontendDist": "../../../away" },
  "bundle": {
    "active": true, "publisher": "A\nB", "copyright": "5$", "homepage": "file:///x",
    "category": "None", "icon": ["../../away.icns"],
    "macOS": { "entitlements": "link", "minimumSystemVersion": "x" },
    "windows": { "nsis": {
        "installMode": "all", "installerHooks": "/etc/hosts", "startMenuFolder": "..\\x"
    } }
  }
}"#;
    let dir = project(BUILD, config, &[]);
    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc/hosts", dir.path().join("rs/link")).expect("link");
    let (data, files) = import(&dir);
    assert_eq!(data["errors"], 0, "{data:#}");
    let text = &files["shiba.toml"];
    let from = text.find("[bundle]").unwrap_or_else(|| panic!("{data:#}"));
    let text = &text[from..];
    let text = &text[..text.find("\n[profile").expect("a profile")];
    assert_eq!(
        text.trim_end(),
        "[bundle]\nidentifier = \"org.example.app\"\nproduct-name = \"A-B-  {X}\"\n\
         publisher = \"A B\"\ncopyright = \"5\""
    );
    let found = findings(&data);
    for name in [
        "`homepage`",
        "homepage",
        "category",
        "icon",
        "macOS.entitlements",
        "macOS.minimumSystemVersion",
        "nsis.installMode",
        "nsis.installerHooks",
        "nsis.startMenuFolder",
        "build.frontendDist",
    ] {
        has(&found, name.trim_matches('`'));
    }
    has(&found, "`product-name` of `[bundle]` is `A-B-  {X}`");

    for identifier in ["", "app", "../x"] {
        let config =
            format!("{{ \"identifier\": \"{identifier}\", \"bundle\": {{ \"active\": true }} }}");
        let (data, files) = import(&project(BUILD, &config, &[]));
        assert!(!files["shiba.toml"].contains("[bundle"), "{identifier}");
        has(&findings(&data), "`[bundle]` is not written");
    }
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

#[test]
fn a_place_that_a_build_refuses_is_not_written() {
    let config = r#"{ "bundle": { "resources": {
        "read.me": "app", "data/one.txt": "bin/app", "data/in/two.txt": ".c/x.o",
        "data/in/pic.png": "Same", "src/away.txt": "same", "data/": ".build"
    }, "externalBin": ["tools/app"] } }"#;
    let (lines, found, beside) =
        resources(config, &[("rs/tools/app-x86_64-pc-windows-msvc.exe", "x")]);
    // One of the two that differ in case.
    assert_eq!((lines.len(), beside.len()), (1, 1), "{lines:?} {beside:?}");
    for text in [
        "`read.me` of `bundle.resources` is not put beside the program: `app` would overwrite",
        "`bin/app` would overwrite the program `app`; choose another place, such as `files/app`",
        "`.c/x.o` is in the way of `.c`, a folder that builds make beside the program",
        "is in the way of `.build`, a folder that builds make beside the program",
        "would be in each other's place",
        "`tools/app` of `bundle.externalBin` is not put beside the program: `app` would overwrite",
    ] {
        has(&found, text);
    }
}

#[test]
fn usual_folders_come_along() {
    let config = r#"{ "bundle": { "resources": ["bin/*", "python/", "tests/a.txt", "build/b"] } }"#;
    let more = [
        ("rs/bin/tool", "tool"),
        ("rs/python/x.py", "x"),
        ("rs/tests/a.txt", "a"),
        ("rs/build/b", "b"),
    ];
    let (lines, found, beside) = resources(config, &more);
    assert_eq!(lines.len(), 4, "{lines:?}");
    hasnt(&found, "bundle.resources");
    assert_eq!(
        beside,
        ["bin/tool", "build/b", "python/x.py", "tests/a.txt"]
    );
}

/// What the import may read, but not take along.
#[test]
fn a_file_of_another_directory_has_the_true_reason() {
    let config = r#"{ "bundle": { "resources": ["../lib/data.txt"] } }"#;
    let dir = project(BUILD, config, &[("lib/data.txt", "data")]);
    let args = ["import", "rs", "out", "--with", "lib", "--json"];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let found = findings(&json["data"]);
    has(&found, "it is in a directory of `--with`");
    hasnt(&found, "it is hidden");
}

/// The usual project of Tauri, where only `src-tauri` is imported.
#[test]
fn a_front_end_beside_the_project_is_named_where_it_was_put() {
    let config = r#"{ "identifier": "org.example.app", "bundle": { "active": true },
        "build": { "frontendDist": "../dist", "beforeBuildCommand": "true" } }"#;
    let cargo = format!("{CARGO}\n[dependencies]\ntauri = \"2\"\n");
    let main = "fn main() {\n    tauri::Builder::default()\n        \
                .run(tauri::generate_context!())\n        .expect(\"run\");\n}\n";
    let library = ("rs/src/lib.rs", "pub fn one() -> i32 { 1 }\n");
    for (more, name) in [(None, "one package"), (Some(library), "with a library")] {
        let own = [
            ("rs/Cargo.toml", &*cargo),
            ("rs/src/main.rs", main),
            ("dist/index.html", "<p>"),
        ];
        let more: Vec<_> = own.into_iter().chain(more).collect();
        let dir = project(BUILD, config, &more);
        let args = [
            "import",
            "--no-check",
            "rs",
            "out",
            "--with",
            "dist",
            "--json",
        ];
        let (code, _, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{all}");
        let mut manifests: Vec<_> = walk(&dir.path().join("out"));
        manifests.retain(|path| {
            fs::read_to_string(path).is_ok_and(|text| text.contains("[bundle.front-end]"))
        });
        assert_eq!(manifests.len(), 1, "{name}: {manifests:?}");
        let text = fs::read_to_string(&manifests[0]).expect("manifest");
        let front = text.lines().find_map(|line| line.strip_prefix("dir = "));
        let front = front.expect("dir").trim_matches('"');
        let place = manifests[0].parent().expect("folder").join(front);
        // Not the folder that the project had.
        let copy = dir.path().join("out/dist").canonicalize().expect("a copy");
        assert_eq!(place.canonicalize().expect(front), copy, "{name}: {front}");
    }
}

/// Each `shiba.toml` below `dir`.
fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let (mut found, mut left) = (Vec::new(), vec![dir.to_path_buf()]);
    while let Some(at) = left.pop() {
        for entry in fs::read_dir(at).expect("read") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                left.push(path);
            } else if path.ends_with("shiba.toml") {
                found.push(path);
            }
        }
    }
    found
}

/// A workspace may be as large as a home folder.
#[test]
fn what_is_from_outside_the_package_is_told() {
    let config = r#"{ "bundle": {
        "icon": ["../art/own.ico"], "externalBin": ["../tools/helper"],
        "resources": { "../../Documents": "docs", "../note.txt": "", "../../*.txt": "top", "data.txt": "", "../x.txt": "app" }
    } }"#;
    let dir = tree(&[
        ("rs/Cargo.toml", "[workspace]\nmembers = [\"work/app\"]\n"),
        ("rs/work/app/Cargo.toml", CARGO),
        ("rs/work/app/build.rs", BUILD),
        ("rs/work/app/src/main.rs", MAIN),
        ("rs/work/app/tauri.conf.json", config),
        ("rs/work/app/data.txt", "data"),
        ("rs/work/art/own.ico", OWN),
        ("rs/work/note.txt", "note"),
        ("rs/work/x.txt", "x"),
        ("rs/top.txt", "top"),
        ("rs/work/tools/helper-x86_64-pc-windows-msvc.exe", "helper"),
        ("rs/Documents/a.txt", "a"),
        ("rs/Documents/b/c.txt", "c"),
    ]);
    let (data, _) = import(&dir);
    let found = findings(&data);
    for text in [
        "`bundle.icon` names `work/art/own.ico`, which is outside the folder of the package: a file",
        "`bundle.externalBin` names `work/tools/helper`",
        "`bundle.resources` names `Documents`, which is outside the folder of the package: 2 files",
        "`bundle.resources` names `work/note.txt`",
        "`bundle.resources` names the project's own folder, which is outside",
    ] {
        has(&found, text);
    }
    let told = found
        .iter()
        .filter(|one| one.contains("is outside the folder"));
    assert_eq!(told.count(), 5, "{found:#?}");
}

#[test]
fn what_cargo_builds_stays_behind() {
    let cargo = "[workspace]\nmembers = [\"app\"]\n";
    let dir = tree(&[
        ("rs/Cargo.toml", cargo),
        ("rs/app/Cargo.toml", CARGO),
        ("rs/app/build.rs", BUILD),
        ("rs/app/src/main.rs", MAIN),
        ("rs/app/icons/icon.ico", ICON),
        ("rs/target/release/helper", "built"),
        ("rs/other/.rustc_info.json", "{}"),
        ("rs/other/helper", "built"),
        ("rs/shared/a.txt", "a"),
        (
            "rs/app/tauri.conf.json",
            r#"{ "bundle": { "resources": { "../target/release/helper": "h", "../other": "o", "..": "all" } } }"#,
        ),
    ]);
    let (data, files) = import(&dir);
    let found = findings(&data);
    let built = found.iter().filter(|one| one.contains("a build makes it"));
    assert_eq!(built.count(), 2, "{found:#?}");
    has(&found, "not copied from `..` of `bundle.resources`");
    assert!(
        files.keys().any(|name| name.ends_with("_up_/shared/a.txt")),
        "{:?}",
        files.keys()
    );
    assert!(
        !files.keys().any(|name| name.ends_with("helper")),
        "{:?}",
        files.keys()
    );
}

#[test]
fn a_file_for_one_system_is_told() {
    let more = [(
        "rs/tauri.windows.conf.json",
        "{ \"productName\": \"Other\" }",
    )];
    let (data, files) = import(&project(BUILD, "{}", &more));
    assert!(tables(&files["shiba.toml"]).contains("product-name = \"app\""));
    has(
        &findings(&data),
        "tauri.windows.conf.json:0 `tauri.windows.conf.json` is not read",
    );
}

#[test]
fn a_windows_program_takes_no_larger_version() {
    let dir = project(BUILD, "{}", &[]);
    let cargo = CARGO.replace("1.2.3", "1.70000.3");
    fs::write(dir.path().join("rs/Cargo.toml"), cargo).expect("write");
    let (data, _) = import(&dir);
    has(
        &findings(&data),
        "Cargo.toml:0 a number in the version `1.70000.3` is above 65535",
    );
}

#[test]
fn a_manifest_becomes_utf_8() {
    let script = "fn main() {\n    println!(\"cargo:rustc-link-arg=/MANIFESTINPUT:app.xml\");\n    tauri_build::build()\n}\n";
    let text = "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n<assembly xmlns=\"urn:schemas-microsoft-com:asm.v1\" manifestVersion=\"1.0\">\u{e9}</assembly>";
    let little: Vec<u8> = std::iter::once(0xfeff)
        .chain(text.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    let big: Vec<u8> = little.chunks(2).flat_map(|two| [two[1], two[0]]).collect();
    for bytes in [little, big] {
        let dir = project(script, "{}", &[]);
        fs::write(dir.path().join("rs/app.xml"), bytes).expect("write");
        let (_, files) = import(&dir);
        assert_eq!(files["app.xml"], text.replace("UTF-16", "UTF-8"));
    }
    let dir = project(script, "{}", &[]);
    fs::write(dir.path().join("rs/app.xml"), b"<assembly>\xe9</assembly>").expect("write");
    let (data, files) = import(&dir);
    assert!(!files.contains_key("app.xml"));
    has(&findings(&data), "it is neither UTF-8 nor UTF-16");

    let no_mark: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    fs::write(dir.path().join("rs/app.xml"), no_mark).expect("write");
    fs::remove_dir_all(dir.path().join("out")).expect("remove");
    let (data, files) = import(&dir);
    assert!(!files["shiba.toml"].contains("manifest ="));
    has(&findings(&data), "is left out: it has a zero byte");
}

/// What the package names outside itself comes along, as `[windows]` takes no other place.
#[test]
fn an_icon_and_a_manifest_outside_the_package_are_copied_in() {
    let script = "fn main() {\n    let windows = tauri_build::WindowsAttributes::new()\n        \
                  .window_icon_path(\"../art/own.ico\")\n        .app_manifest(include_str!(\"../art/app.xml\"));\n    \
                  tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows)).unwrap();\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", "[workspace]\nmembers = [\"app\"]\n"),
        ("rs/app/Cargo.toml", CARGO),
        ("rs/app/build.rs", script),
        ("rs/app/src/main.rs", MAIN),
        ("rs/app/tauri.conf.json", "{}"),
        ("rs/art/own.ico", OWN),
        ("rs/art/app.xml", XML),
    ]);
    let (data, files) = import(&dir);
    let table = tables(&files["app/shiba.toml"]);
    assert!(
        table.contains("manifest = \"_up_/art/app.xml\"\nicon = \"_up_/art/own.ico\""),
        "{table} {:#?}",
        findings(&data)
    );
    assert_eq!(files["app/_up_/art/own.ico"], OWN);
    assert_eq!(files["app/_up_/art/app.xml"], XML);
}

#[cfg(unix)]
fn pipe(path: &std::path::Path) {
    let made = std::process::Command::new("mkfifo").arg(path).status();
    assert!(made.expect("mkfifo").success());
}

/// Nothing that a link leads to is copied or read.
#[cfg(unix)]
#[test]
fn links_are_not_followed() {
    use std::os::unix::fs::symlink;
    let config = r#"{ "bundle": { "resources": ["data", "link/secret.txt", "one.txt"] } }"#;
    let more = [("rs/data/a.txt", "a"), ("away/secret.txt", "secret")];
    let dir = project(BUILD, config, &more);
    let at = |path: &str| dir.path().join(path);
    // On the way, at the end, and in a folder that is copied; in the project and out of it.
    symlink(at("away"), at("rs/link")).expect("link");
    symlink(at("away/secret.txt"), at("rs/one.txt")).expect("link");
    symlink(at("away/secret.txt"), at("rs/data/b.txt")).expect("link");
    symlink(at("away"), at("rs/data/more")).expect("link");
    let (data, files) = import(&dir);
    assert!(
        !files.values().any(|text| text == "secret"),
        "{:?}",
        files.keys()
    );
    assert_eq!(files["data/a.txt"], "a");
    let found = findings(&data);
    let behind = found
        .iter()
        .filter(|one| one.contains("it is behind a link"));
    assert_eq!(behind.count(), 2, "{found:#?}");
    has(&found, "not copied from `data` of `bundle.resources`");

    // The configuration itself.
    let dir = project(
        BUILD,
        "{}",
        &[("away/tauri.conf.json", "{ \"productName\": \"Secret\" }")],
    );
    let own = dir.path().join("rs/tauri.conf.json");
    fs::remove_file(&own).expect("remove");
    symlink(dir.path().join("away/tauri.conf.json"), &own).expect("link");
    let (data, files) = import(&dir);
    assert!(!files["shiba.toml"].contains("Secret"));
    has(
        &findings(&data),
        "there is no `tauri.conf.json` of plain JSON",
    );
}

/// An import does not wait for what never ends.
#[cfg(unix)]
#[test]
fn a_pipe_is_no_file() {
    let config = r#"{ "bundle": { "resources": ["data", "pipe"] } }"#;
    let dir = project(BUILD, config, &[("rs/data/a.txt", "a")]);
    pipe(&dir.path().join("rs/pipe"));
    pipe(&dir.path().join("rs/data/pipe"));
    // Not by the helper, which reads all that is in the project.
    let run = |dir: &TempDir| shibac(dir.path(), &["import", "rs", "out", "--json"]);
    let (code, json, all) = run(&dir);
    assert_eq!(code, 0, "{all}");
    assert!(dir.path().join("out/data/a.txt").is_file());
    assert!(!dir.path().join("out/data/pipe").exists());
    let found = findings(&json["data"]);
    has(
        &found,
        "`pipe` of `bundle.resources` is not put beside the program: it is no regular file",
    );
    has(&found, "not copied from `data` of `bundle.resources`");

    for name in ["tauri.conf.json", "icons/icon.ico", "src/other.rs"] {
        let dir = project(BUILD, "{}", &[]);
        fs::write(
            dir.path().join("rs/src/main.rs"),
            format!("mod other;\n{MAIN}"),
        )
        .expect("write");
        fs::write(dir.path().join("rs/src/other.rs"), "").expect("write");
        fs::remove_file(dir.path().join("rs").join(name)).expect("remove");
        pipe(&dir.path().join("rs").join(name));
        let (code, json, all) = run(&dir);
        assert!(code >= 0 && !json.is_null(), "{name} {all}");
    }
    let dir = project(BUILD, "{}", &[]);
    fs::remove_file(dir.path().join("rs/Cargo.toml")).expect("remove");
    pipe(&dir.path().join("rs/Cargo.toml"));
    let (code, _, all) = run(&dir);
    assert!(code > 0, "{all}");
}

/// One that no build would take is told, and the rest is imported.
#[test]
fn a_damaged_icon_or_manifest_is_left_out() {
    let script = "fn main() {\n    println!(\"cargo:rustc-link-arg=/MANIFESTINPUT:app.xml\");\n    tauri_build::build()\n}\n";
    let whole = [("rs/icons/icon.ico", ICON), ("rs/app.xml", XML)];
    for (at, (name, bytes, key, why)) in [
        (
            "rs/icons/icon.ico",
            &ICON[..60],
            "icon = ",
            "a Windows program gets no icon, as `icons/icon.ico` is left out: it is damaged",
        ),
        (
            "rs/app.xml",
            "no",
            "manifest = ",
            "the manifest `app.xml` is left out: it is not whole XML: it has text outside its element",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let dir = project(script, "{}", &[whole[1 - at], (name, bytes)]);
        let (data, files) = import(&dir);
        has(&findings(&data), why);
        let table = tables(&files["shiba.toml"]);
        assert!(!table.contains(key), "{table}");
        assert!(table.contains("product-name"), "{table}");
        assert!(!files.contains_key(name.strip_prefix("rs/").expect("rs")));
    }
}

#[test]
fn a_text_that_no_program_can_have_is_left_out() {
    let config = r#"{ "productName": "a\tb", "bundle": { "copyright": "(c) me\nAll rights reserved", "publisher": "Me" } }"#;
    let (data, files) = import(&project(BUILD, config, &[]));
    let table = tables(&files["shiba.toml"]);
    assert!(table.contains("company-name = \"Me\""), "{table}");
    for key in ["product-name", "file-description", "copyright"] {
        assert!(!table.contains(key), "{table}");
        let text = format!("`{key}` of `[windows]` is left out: its text has a control character");
        has(&findings(&data), &text);
    }
}
