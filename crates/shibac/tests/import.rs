//! `shibac import` (docs/design/importer.md §3, §5.1-§5.3).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;
use tempfile::TempDir;

pub fn shibac(dir: &Path, args: &[&str]) -> (i32, Value, String) {
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run shibac");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let json = serde_json::from_str(text.trim()).unwrap_or(Value::Null);
    let all = text + &String::from_utf8_lossy(&output.stderr);
    (output.status.code().unwrap_or(-1), json, all)
}

/// A directory holding `files`, each a path and its text.
pub fn tree(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (path, text) in files {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }
    dir
}

/// Every file under `dir` with its bytes.
fn contents(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut queue = vec![dir.to_path_buf()];
    while let Some(at) = queue.pop() {
        for entry in fs::read_dir(at).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                queue.push(path);
            } else {
                let name = path.strip_prefix(dir).expect("under dir");
                let name = name.to_string_lossy().replace('\\', "/");
                out.insert(name, fs::read(&path).expect("read"));
            }
        }
    }
    out
}

/// Import `rs` into `out`; the source must not change.
pub fn import(dir: &TempDir) -> (Value, BTreeMap<String, String>) {
    import_with(dir, &[])
}

/// [`import`] of a project with Tauri, whose `build.shiba` the check runs.
pub fn import_tauri(dir: &TempDir) -> (Value, BTreeMap<String, String>) {
    import_with(dir, crate::build_script_flag())
}

fn import_with(dir: &TempDir, more: &[&str]) -> (Value, BTreeMap<String, String>) {
    let before = contents(&dir.path().join("rs"));
    // The importer's own text.
    let args = [&["import", "rs", "out", "--no-fix", "--json"], more].concat();
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    assert_eq!(before, contents(&dir.path().join("rs")), "the source moved");
    let files = contents(&dir.path().join("out"))
        .into_iter()
        .map(|(name, bytes)| (name, String::from_utf8(bytes).expect("UTF-8")))
        .collect();
    (json["data"].clone(), files)
}

/// Without those that say what is true of much code.
pub fn findings(data: &Value) -> Vec<String> {
    let mut found = every_finding(data);
    found.retain(|found| {
        let text = found.split_once(' ').map_or("", |(_, text)| text);
        !shiba_rsimport::is_general(text)
    });
    found
}

pub fn every_finding(data: &Value) -> Vec<String> {
    data["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .map(|f| {
            format!(
                "{}:{} {}",
                f["file"].as_str().expect("file"),
                f["line"],
                f["text"].as_str().expect("text")
            )
        })
        .collect()
}

#[track_caller]
pub fn has(findings: &[String], wanted: &str) {
    assert!(
        findings.iter().any(|found| found.contains(wanted)),
        "no `{wanted}` in {findings:#?}"
    );
}

const HELLO: (&str, &str) = ("rs/src/main.rs", "fn main() {\n    println!(\"hi\");\n}\n");
const APP: (&str, &str) = (
    "rs/Cargo.toml",
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
);

#[test]
fn import_refuses_what_it_cannot_write_or_read() {
    let dir = tree(&[APP, HELLO, ("full/x.txt", "keep"), ("bare/x.txt", "")]);
    fs::create_dir(dir.path().join("empty")).expect("mkdir");
    let before = contents(dir.path());
    for (args, why) in [
        (&["import", "rs", "full"][..], "is not empty"),
        (&["import", "rs", "full/x.txt"], "x.txt"),
        (&["import", "rs", "rs/out"], "inside the other"),
        (&["import", "rs", "empty/../rs/out"], "inside the other"),
        (&["import", "rs/src/..", "rs"], "is not empty"),
        (&["import", "rs", "no/such/out"], "no/such"),
        (&["import", "bare", "out"], "no `Cargo.toml`"),
        (&["import", "nowhere", "out"], "nowhere"),
        (
            &["import", "rs", "out", "--member", "other"],
            "no member is called `other`; there are: app",
        ),
    ] {
        let (code, _, all) = shibac(dir.path(), args);
        assert_eq!(code, 2, "{args:?}: {all}");
        assert!(all.contains(why), "{args:?}: {all}");
    }
    assert_eq!(before, contents(dir.path()), "a refusal wrote something");

    let (code, _, all) = shibac(dir.path(), &["import", "rs", "empty"]);
    assert_eq!(code, 0, "{all}");
    let names: Vec<String> = fs::read_dir(dir.path())
        .expect("read_dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("name")
        })
        .filter(|name| name.contains("import"))
        .collect();
    assert!(names.is_empty(), "left behind: {names:?}");
}

/// The source inside the destination, through a link and not.
#[cfg(unix)]
#[test]
fn import_refuses_a_destination_that_links_into_the_source() {
    let dir = tree(&[APP, HELLO, ("rs/empty/.keep", "")]);
    fs::remove_file(dir.path().join("rs/empty/.keep")).expect("rm");
    std::os::unix::fs::symlink("rs/empty", dir.path().join("link")).expect("link");
    std::os::unix::fs::symlink("gone", dir.path().join("dangling")).expect("link");
    let (code, _, all) = shibac(dir.path(), &["import", "rs", "link"]);
    assert_eq!(code, 2, "{all}");
    assert!(all.contains("inside the other"), "{all}");
    let (code, _, all) = shibac(dir.path(), &["import", "rs", "dangling"]);
    assert_eq!(code, 2, "{all}");
}

/// A library and programs become two packages, and the programs run.
#[test]
fn import_splits_a_library_from_its_programs() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/old\"]\n\
             [workspace.package]\nversion = \"1.2.3\"\n\
             [workspace.dependencies]\nbase-lib = { path = \"crates/base\" }\nserde = \"1\"\n\
             [profile.release]\nopt-level = 3\nlto = true\ncodegen-units = 1\n",
        ),
        (
            "rs/crates/app/Cargo.toml",
            "[package]\nname = \"my-app\"\nversion.workspace = true\n\
             description = \"an \\\"app\\\"\"\n[lib]\nname = \"app_core\"\n\
             [dependencies]\nbase-lib = { workspace = true, features = [\"loud\"] }\n\
             serde.workspace = true\n[target.'cfg(windows)'.dependencies]\nwinreg = \"1\"\n\
             [dev-dependencies]\ntempfile = \"3\"\n",
        ),
        ("rs/crates/app/src/lib.rs", "pub mod deep;\n"),
        ("rs/crates/app/src/deep/mod.rs", "pub mod er;\n"),
        (
            "rs/crates/app/src/deep/er.rs",
            "pub fn two() -> i32 {\n    base_lib::one() + 1\n}\n",
        ),
        (
            "rs/crates/app/src/main.rs",
            "fn main() {\n    println!(\"{}\", app_core::deep::er::two());\n}\n",
        ),
        (
            "rs/crates/app/src/bin/side-tool.rs",
            "fn main() {\n    println!(\"side {}\", base_lib::one());\n}\n",
        ),
        (
            "rs/crates/base/Cargo.toml",
            "[package]\nname = \"base-lib\"\nversion = \"0.1.0\"\n[features]\nloud = []\n",
        ),
        (
            "rs/crates/base/src/lib.rs",
            "pub fn one() -> i32 {\n    1\n}\n",
        ),
        ("rs/crates/old/Cargo.toml", "not toml"),
    ]);
    let (data, files) = import(&dir);
    let packages: Vec<(&str, &str)> = data["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .map(|p| {
            (
                p["name"].as_str().expect("name"),
                p["path"].as_str().expect("path"),
            )
        })
        .collect();
    assert_eq!(
        packages,
        [
            ("app_core", "crates/app"),
            ("base_lib", "crates/base"),
            ("my_app", "crates/app-bin"),
        ]
    );
    let names: Vec<&str> = files.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "PORT-notes.json",
            "PORT.md",
            "crates/app-bin/shiba.lock",
            "crates/app-bin/shiba.toml",
            "crates/app-bin/src/bin/my-app.shiba",
            "crates/app-bin/src/bin/side-tool.shiba",
            "crates/app/shiba.lock",
            "crates/app/shiba.toml",
            "crates/app/src/deep/er.shiba",
            "crates/app/src/deep/mod.shiba",
            "crates/app/src/lib.shiba",
            "crates/base/shiba.toml",
            "crates/base/src/lib.shiba",
        ]
    );
    let library = &files["crates/app/shiba.toml"];
    assert!(library.contains("version = \"1.2.3\""), "{library}");
    assert!(
        library.contains("base_lib = { path = \"../base\", features = [\"loud\"] }"),
        "{library}"
    );
    assert!(!library.contains("opt = "), "{library}");
    assert!(library.contains("panic = \"unwind\""), "{library}");
    let program = &files["crates/app-bin/shiba.toml"];
    assert!(
        program.contains("app_core = { path = \"../app\" }"),
        "{program}"
    );
    // Cargo unwinds unless told not to.
    assert_eq!(
        program.matches("panic = \"unwind\"").count(),
        2,
        "{program}"
    );
    assert!(program.contains("opt = 3\n"), "{program}");
    assert!(program.contains("lto = \"fat\""), "{program}");
    has(&findings(&data), "`codegen-units` of `[profile.release]`");
    let port = &files["PORT.md"];
    assert!(
        port.contains("not named in the code: `serde`, `tempfile`, `winreg`"),
        "{port}"
    );

    let bin = dir.path().join("out/crates/app-bin");
    for (name, wanted) in [("my-app", "2\n"), ("side-tool", "side 1\n")] {
        let (code, _, all) = shibac(&bin, &["run", "--bin", name]);
        assert_eq!(code, 0, "{all}");
        assert!(all.starts_with(wanted), "{all}");
    }

    let (code, json, all) = shibac(
        dir.path(),
        &["import", "rs", "one", "--member", "base-lib", "--json"],
    );
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["packages"].as_array().expect("list").len(), 1);
}

/// Only reachable files and named assets are copied, and the paths of those
/// assets still lead to them.
#[test]
fn import_copies_only_reachable_files() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nfar = { path = \"../far\" }\n",
        ),
        (
            "rs/src/lib.rs",
            "\u{feff}#[path = \"odd/place.rs\"]\npub mod named;\nmod gone;\nmod bad;\n\
             pub mod inner {\n    pub mod leaf;\n}\n\
             pub const A: &str = include_str!(\"../data/a.txt\");\n\
             pub const B: &str = include_str!(\"../../secret.txt\");\n\
             pub const C: &str = include_str!(concat!(\"a\", \"b\"));\n\
             pub const D: &str = include_str!(\"named.rs\");\n\
             pub const E: &str = \"include_str!(\\\"../data/b.txt\\\")\";\n\
             pub const F: &str = include_str!(\"inner/leaf.rs\");\n",
        ),
        ("rs/src/odd/place.rs", "pub fn f() -> i32 {\n    1\n}\n"),
        ("rs/src/inner/leaf.rs", "pub fn g() -> i32 {\n    2\n}\n"),
        ("rs/src/bad.rs", "fn broken( {\n"),
        ("rs/src/unused.rs", "fn u() {}\n"),
        ("rs/src/main.rs", "fn main() {\n    print!(\"{}{}\", app::A, app::named::f());\n}\n"),
        ("rs/data/a.txt", "asset\n"),
        ("rs/data/b.txt", "no"),
        ("rs/.env", "KEY=1"),
        ("rs/build.rs", "fn main() {}\n"),
        ("rs/examples/ex.rs", "fn main() {}\n"),
        ("rs/benches/speed.rs", "fn main() {}\n"),
        ("secret.txt", "no"),
        ("far/Cargo.toml", "[package]\nname = \"far\"\nversion = \"0.1.0\"\n"),
        ("far/src/lib.rs", ""),
    ]);
    let (data, files) = import(&dir);
    let names: Vec<&str> = files.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "PORT-notes.json",
            "PORT.md",
            "app-bin/shiba.lock",
            "app-bin/shiba.toml",
            "app-bin/src/bin/app.shiba",
            "app-examples/shiba.lock",
            "app-examples/shiba.toml",
            "app-examples/src/bin/ex.shiba",
            "app/shiba.toml",
            "app/src/bad.shiba",
            "app/src/lib.shiba",
            "app/src/named.shiba",
            "data/a.txt",
        ]
    );
    let library = &files["app/src/lib.shiba"];
    assert!(
        library.contains("A: &str = include_str(\"../../data/a.txt\")"),
        "{library}"
    );
    assert!(
        library.contains("F: &str = include_str(\"lib.shiba\")"),
        "{library}"
    );
    assert_eq!(files["app/src/bad.shiba"], "fn broken( {\n");
    let found = findings(&data);
    has(&found, "src/lib.rs:3 `mod gone;` names no file");
    has(&found, "src/bad.rs:1 does not parse as Rust");
    has(&found, "`../../secret.txt`, outside the project");
    has(&found, "does not name its file with one literal");
    has(&found, "`named.rs`, which is missing");
    has(&found, "`inner/leaf.rs`, now shiba source");
    has(&found, "`far` is at `../far`, outside the project");
    has(
        &found,
        "benches/speed.rs:0 a bench: it has no `#[bench]` function",
    );
}

/// What a test reads at run time goes where the new package looks for it.
#[test]
fn import_copies_what_a_string_names() {
    let dir = tree(&[
        ("rs/Cargo.toml", "[workspace]\nmembers = [\"app\"]\n"),
        ("rs/app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\n"),
        ("rs/app/src/main.rs", "fn main() {\n    println!(\"{}\", app::A);\n}\n"),
        (
            "rs/app/src/lib.rs",
            "pub const A: &str = include_str!(\"../data/a.txt\");\n\
             const Y: &str = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/tests/\", \"b/d.txt\",));\n\
             #[test]\nfn reads() {\n    assert_eq!(Y, \"d\");\n    let read = |name: &str| std::fs::read_to_string(name).unwrap();\n    \
             assert_eq!(read(\"data/a.txt\"), A);\n    \
             assert_eq!(read(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/tests/b/c.json\")), \"{}\");\n    \
             let up = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).parent().unwrap();\n    \
             assert_eq!(std::fs::read_to_string(up.join(\"web/x/y.css\")).unwrap(), \"y\");\n    \
             assert_eq!(read(&(\"../web/x\".to_string() + \"/y.css\")), \"y\");\n    \
             let all = [\"src/lib.rs\", \".env\", \"../..\", \"../../secret.txt\", \"/etc/hosts\", \"../big/\"];\n    \
             assert_eq!(all.len(), 6);\n}\n",
        ),
        ("rs/app/data/a.txt", "asset\n"),
        ("rs/app/tests/b/c.json", "{}"),
        ("rs/app/tests/b/d.txt", "d"),
        ("rs/app/.env", "KEY=1"),
        ("rs/web/x/y.css", "y"),
        ("rs/web/x/.key", "no"),
        ("rs/web/x/m.rs", ""),
        ("rs/web/x/tls.PEM", "k"),
        ("rs/web/x/shiba.toml", "no"),
        ("rs/big/a", &"a".repeat((32 << 20) + 1)),
        ("secret.txt", "no"),
    ]);
    let (data, files) = import(&dir);
    for name in ["app/data/a.txt", "app/tests/b/c.json", "web/x/y.css"] {
        assert!(files.contains_key(name), "{name}: {:?}", files.keys());
    }
    let extra = |name: &&String| {
        [
            ".env",
            ".key",
            "m.rs",
            "secret.txt",
            "hosts",
            "x/shiba.toml",
        ]
        .iter()
        .any(|end| name.ends_with(end))
    };
    assert_eq!(files.keys().find(extra), None);
    let found = findings(&data);
    has(&found, "`../big/` is too much to copy");
    // Not a copy: a link to it, where the system has them.
    let big = std::fs::symlink_metadata(dir.path().join("out/big"));
    assert_eq!(big.is_ok_and(|kind| kind.is_symlink()), cfg!(unix));
    assert_eq!(files.contains_key("big/a"), cfg!(unix));
    has(&found, "`web/x/tls.PEM` may hold a private key");
    let tested = shibac(&dir.path().join("out/app"), &["test"]);
    assert_eq!(tested.0, 0, "{tested:?}");
}

#[cfg(unix)]
#[test]
fn import_follows_no_link_out_of_the_project_or_into_a_hidden_directory() {
    let dir = tree(&[
        APP,
        (
            "rs/src/main.rs",
            "mod away;\nconst K: &str = include_str!(\"key.txt\");\nconst S: &str = \"lnk/a.txt\";\nfn main() {}\n",
        ),
        ("rs/.secrets/a.txt", "KEY"),
        ("away.rs", "fn x() {}\n"),
        ("key.txt", "KEY"),
    ]);
    std::os::unix::fs::symlink(".secrets", dir.path().join("rs/lnk")).expect("link");
    for name in ["away.rs", "key.txt"] {
        let link = dir.path().join("rs/src").join(name);
        std::os::unix::fs::symlink(dir.path().join(name), link).expect("link");
    }
    let (data, files) = import(&dir);
    let names: Vec<&str> = files.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        ["PORT-notes.json", "PORT.md", "shiba.toml", "src/main.shiba"]
    );
    let found = findings(&data);
    has(&found, "`mod away;` leads outside the project");
    has(&found, "`key.txt`, outside the project");
}

/// Only a program's main file keeps `windows_subsystem`, whatever else has a `main`.
#[test]
fn import_keeps_windows_subsystem_in_a_program_only() {
    let gui = "#![windows_subsystem = \"windows\"]\n";
    let rust = format!("{gui}pub fn main() {{}}\n");
    let toml = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\
                [[test]]\nname = \"it\"\nharness = false\n";
    let dir = tree(&[
        ("rs/Cargo.toml", toml),
        ("rs/src/lib.rs", &rust),
        ("rs/src/bin/tool.rs", &rust),
        ("rs/tests/it.rs", &rust),
    ]);
    let (data, files) = import(&dir);
    let kept: Vec<&str> = (files.iter())
        .filter(|(name, text)| !name.starts_with("PORT") && text.contains("windows_subsystem"))
        .map(|(name, _)| name.as_str())
        .collect();
    assert!(
        matches!(kept[..], [one] if one.ends_with("src/bin/tool.shiba")),
        "{kept:?}"
    );
    has(&findings(&data), "`windows_subsystem` was dropped");
}

/// An integration test is a crate in Rust and a module of the library here.
#[test]
fn import_moves_integration_tests_into_the_library() {
    let dir = tree(&[
        APP,
        ("rs/src/lib.rs", "pub fn one() -> i32 {\n    1\n}\n"),
        (
            "rs/tests/api.rs",
            "mod common;\nuse app::one;\n#[test]\nfn it_works() {\n    \
             assert_eq!(one() + app::one(), crate::common::two());\n    \
             assert_eq!(include_str!(\"data/x.txt\"), \"x\");\n}\n",
        ),
        (
            "rs/tests/common/mod.rs",
            "pub fn two() -> i32 {\n    2\n}\n",
        ),
        ("rs/tests/data/x.txt", "x"),
    ]);
    let (data, files) = import(&dir);
    let names: Vec<&str> = files.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "PORT-notes.json",
            "PORT.md",
            "shiba.toml",
            "src/api_tests.shiba",
            "src/api_tests/common/mod.shiba",
            "src/lib.shiba",
            "tests/data/x.txt",
        ]
    );
    assert_eq!(data["packages"][0]["tests"], 1);
    let (code, _, all) = shibac(&dir.path().join("out"), &["test"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.contains("1 passed"), "{all}");
}

/// A name from the manifest never leads the output elsewhere, and a file that
/// is its own module ends the walk.
#[test]
fn import_survives_hostile_projects() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"../../up\"\nversion = \"0.1.0\"\n",
        ),
        ("rs/src/lib.rs", ""),
        (
            "loop/Cargo.toml",
            "[package]\nname = \"looped\"\nversion = \"0.1.0\"\n\
             [[bin]]\nname = \"../x\"\npath = \"src/x.rs\"\n",
        ),
        ("loop/src/lib.rs", "#[path = \"lib.rs\"]\nmod again;\n"),
        ("loop/src/x.rs", "fn main() {}\n"),
    ]);
    let (code, _, all) = shibac(dir.path(), &["import", "rs", "out"]);
    assert_eq!(code, 2, "{all}");
    assert!(all.contains("is not a package name"), "{all}");

    let (code, json, all) = shibac(dir.path(), &["import", "loop", "out", "--json"]);
    assert_eq!(code, 0, "{all}");
    let found = findings(&json["data"]);
    has(&found, "`mod again;` leads back to a file that holds it");
    has(&found, "the program `../x` is called `___x`");
    assert!(dir
        .path()
        .join("out/looped-bin/src/bin/___x.shiba")
        .is_file());
}

/// `autotests = false` leaves only the listed test targets.
#[test]
fn import_moves_only_cargos_test_targets() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nautotests = false\n\
             autoexamples = false\n[[test]]\nname = \"real\"\n\
             [[test]]\nname = \"other\"\npath = \"tests/sub/o.rs\"\n",
        ),
        ("rs/src/lib.rs", ""),
        ("rs/tests/real.rs", "#[test]\nfn t() {}\n"),
        ("rs/tests/sub/o.rs", "#[test]\nfn t() {}\n"),
        ("rs/tests/helpers.rs", "pub fn h() {}\n"),
        ("rs/tests/scratch.rs", "not rust\n"),
        ("rs/examples/ex.rs", "fn main() {}\n"),
    ]);
    let (data, files) = import(&dir);
    let names: Vec<&str> = files.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "PORT-notes.json",
            "PORT.md",
            "shiba.toml",
            "src/lib.shiba",
            "src/other_tests.shiba",
            "src/real_tests.shiba",
        ]
    );
    assert!(findings(&data).is_empty(), "{data}");
}

/// `--member` keeps every finding of the members it imports and no other.
#[test]
fn import_member_keeps_its_own_findings() {
    let dir = tree(&[
        ("rs/Cargo.toml", "[workspace]\nmembers = [\"**\"]\n"),
        (
            "rs/a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\n",
        ),
        (
            "rs/a/src/lib.rs",
            "#[cfg_attr(windows, path = \"w.rs\")]\nmod sys;\n",
        ),
        ("rs/a/src/sys.rs", ""),
        (
            "rs/a/build.rs",
            "fn main() { std::fs::write(\"a.txt\", \"\").unwrap(); }\n",
        ),
        ("rs/a/examples/ex.rs", "fn main() {}\n"),
        (
            "rs/x/b/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\n",
        ),
        ("rs/x/b/src/lib.rs", ""),
        (
            "rs/x/b/build.rs",
            "fn main() { std::fs::write(\"b.txt\", \"\").unwrap(); }\n",
        ),
    ]);
    let (data, _) = import(&dir);
    has(&findings(&data), "x/b/build.rs:1 build script, 1 lines");
    let (code, json, all) = shibac(
        dir.path(),
        &["import", "rs", "one", "--member", "a", "--json"],
    );
    assert_eq!(code, 0, "{all}");
    let found = findings(&json["data"]);
    has(&found, "a/build.rs:1 build script, 1 lines");
    has(&found, "a/src/lib.rs:2 `mod sys;` has a `cfg_attr` path");
    assert_eq!(found.len(), 2, "{found:#?}");
}

/// An asset never shares a file with something the import writes.
#[test]
fn import_keeps_assets_apart_from_its_own_files() {
    let dir = tree(&[
        APP,
        (
            "rs/src/main.rs",
            "fn main() {\n    print!(\"{}{}{}\", include_str!(\"../PORT.md\"), \
             include_str!(\"../shiba.toml\"), include_str!(\"../PORT.md\"));\n}\n",
        ),
        ("rs/PORT.md", "port,"),
        ("rs/shiba.toml", "toml,"),
    ]);
    let (data, files) = import(&dir);
    assert_eq!(files["imported-PORT.md"], "port,");
    assert_eq!(files["imported-shiba.toml"], "toml,");
    assert!(files["PORT.md"].starts_with("# Port status"));
    has(&findings(&data), "now `imported-PORT.md`");
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("port,toml,port,"), "{all}");
}

/// `rs` needs `tool`, a member of the workspace `libs` beside it, which needs `base`.
const OUTSIDE: [(&str, &str); 15] = [
    (
        "rs/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
         [features]\ndefault = [\"extra\"]\nextra = [\"dep:tool\"]\n\
         [dependencies]\ntool = { path = \"../libs/crates/tool\", default-features = false, \
         features = [\"loud\"], optional = true }\n",
    ),
    (
        "rs/src/main.rs",
        "#[cfg(feature = \"extra\")]\nfn main() {\n    println!(\"{} {}\", tool::say(), tool::NOTE.trim());\n}\n\
         #[cfg(not(feature = \"extra\"))]\nfn main() {}\n",
    ),
    ("rs/libs/keep.txt", "the project's own"),
    (
        "libs/Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\n\
         [workspace.package]\nversion = \"2.3.4\"\nedition = \"2021\"\n\
         [workspace.dependencies]\nbase = { path = \"crates/base\", default-features = false }\n",
    ),
    (
        "libs/crates/tool/Cargo.toml",
        "[package]\nname = \"tool\"\nversion.workspace = true\nedition.workspace = true\n\
         [features]\ndefault = [\"quiet\"]\nquiet = []\nloud = [\"base/up\"]\n\
         [dependencies]\nbase.workspace = true\n",
    ),
    (
        "libs/crates/tool/src/lib.rs",
        "pub const NOTE: &str = include_str!(\"../../../notes/a.txt\");\n\
         pub fn say() -> String {\n    let _ = [\"data/b.txt\", \"../../.hid/x\", \"../../../secret.txt\", \"tls.key\"];\n    \
         let end = if cfg!(feature = \"quiet\") { \".\" } else { \"!\" };\n    \
         format!(\"{}{end}\", base::word())\n}\n",
    ),
    ("libs/crates/tool/data/b.txt", "b"),
    ("libs/crates/tool/tls.key", "k"),
    ("libs/crates/tool/.env", "KEY=1"),
    ("libs/.hid/x", "no"),
    ("libs/notes/a.txt", "note\n"),
    (
        "libs/crates/base/Cargo.toml",
        "[package]\nname = \"base\"\nversion = \"0.1.0\"\n[features]\nup = []\n",
    ),
    (
        "libs/crates/base/src/lib.rs",
        "pub fn word() -> &'static str {\n    if cfg!(feature = \"up\") { \"HEY\" } else { \"hey\" }\n}\n",
    ),
    ("libs/crates/unused/Cargo.toml", "[package]\nname = \"unused\"\n"),
    ("secret.txt", "no"),
];

#[test]
fn import_converts_the_directories_outside_that_it_is_given() {
    let dir = tree(&OUTSIDE);
    let real = dir.path().canonicalize().expect("real");
    // Without the flag, nothing of it: only how to get it.
    let (data, files) = import(&dir);
    assert!(files.values().all(|text| !text.contains("HEY")));
    let libs = real.join("libs");
    let flag = format!("--with {}", libs.display());
    if cfg!(unix) {
        has(&findings(&data), &flag);
        assert!(files["PORT.md"].contains(&flag), "{}", files["PORT.md"]);
        assert_eq!(data["outside"][0], libs.display().to_string());
    }
    has(
        &findings(&data),
        "the default feature `extra` is off: the crate `tool`",
    );
    let before = contents(&dir.path().join("libs"));
    let args = ["import", "rs", "new", "--with", "libs", "--json"];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{all}");
    assert_eq!(json["data"]["outside"], Value::Array(Vec::new()));
    assert_eq!(before, contents(&dir.path().join("libs")));
    let new = dir.path().join("new");
    let names: Vec<String> = contents(&new).into_keys().collect();
    let names: Vec<&str> = (names.iter().map(String::as_str))
        .filter(|name| !name.ends_with("shiba.lock"))
        .collect();
    assert_eq!(
        names,
        [
            "PORT-notes.json",
            "PORT.md",
            "libs-2/crates/base/shiba.toml",
            "libs-2/crates/base/src/lib.shiba",
            "libs-2/crates/tool/data/b.txt",
            "libs-2/crates/tool/shiba.toml",
            "libs-2/crates/tool/src/lib.shiba",
            "libs-2/crates/tool/tls.key",
            "libs-2/notes/a.txt",
            "shiba.toml",
            "src/main.shiba",
        ]
    );
    let found = findings(&json["data"]);
    has(
        &found,
        "`../libs/crates/tool/tls.key` may hold a private key",
    );
    assert!(
        !found.iter().any(|text| text.contains("is off")),
        "{found:#?}"
    );
    let text = fs::read_to_string(new.join("libs-2/crates/tool/shiba.toml")).expect("read");
    assert!(text.contains("version = \"2.3.4\""), "{text}");
    let (code, _, all) = shibac(&new, &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("HEY! note\n"), "{all}");
}

/// Two crates of one name, and a crate that leads back into the project.
#[test]
fn import_keeps_an_outside_crate_apart_from_a_member() {
    let package = |name: &str, deps: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{deps}"
        )
    };
    let app = package(
        "app",
        "util = { path = \"../util\" }\nfar = { path = \"../../x/util\", package = \"util\" }\n",
    );
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"util\", \"core\"]\n",
        ),
        ("rs/app/Cargo.toml", &app),
        (
            "rs/app/src/main.rs",
            "fn main() {\n    println!(\"{} {}\", util::name(), far::name());\n}\n",
        ),
        ("rs/util/Cargo.toml", &package("util", "")),
        (
            "rs/util/src/lib.rs",
            "pub fn name() -> &'static str {\n    \"near\"\n}\n",
        ),
        ("rs/core/Cargo.toml", &package("mid", "")),
        (
            "rs/core/src/lib.rs",
            "pub fn name() -> &'static str {\n    \"back\"\n}\n",
        ),
        (
            "x/util/Cargo.toml",
            &package("util", "mid = { path = \"../../rs/core\" }\n"),
        ),
        (
            "x/util/src/lib.rs",
            "pub fn name() -> String {\n    format!(\"far {}\", mid::name())\n}\n",
        ),
    ]);
    let args = ["import", "rs", "out", "--with", "x/util", "--json"];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{all}");
    let packages = json["data"]["packages"].as_array().expect("packages");
    let places: Vec<_> = (packages.iter())
        .map(|one| (one["name"].as_str(), one["path"].as_str()))
        .collect();
    let some = |name, path| (Some(name), Some(path));
    assert_eq!(
        places,
        [
            some("mid", "core"),
            some("util", "util"),
            some("util_lib", "util-2"),
            some("app", "app"),
        ]
    );
    let (code, _, all) = shibac(&dir.path().join("out/app"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("near far back\n"), "{all}");
}

#[test]
fn import_refuses_outside_directories_it_cannot_use() {
    let dir = tree(&OUTSIDE);
    let real = dir.path().canonicalize().expect("real");
    for (args, why) in [
        (&["import", "rs", "out", "--with", "none"][..], "none"),
        (
            &["import", "rs", "out", "--with", "secret.txt"],
            "not a directory",
        ),
        (
            &["import", "rs", "libs/out", "--with", "libs"],
            "inside the other",
        ),
        // Its workspace is above what may be read.
        (
            &["import", "rs", "out", "--with", "libs/crates/tool"],
            "inherits from a workspace above it: name that with `--with ",
        ),
    ] {
        let (code, _, all) = shibac(dir.path(), args);
        assert_eq!(code, 2, "{args:?}: {all}");
        assert!(all.contains(why), "{args:?}: {all}");
    }
    assert!(!real.join("out").exists());

    // One that nothing needs, and one that holds the project too.
    let more = tree(&[("more/a.txt", "")]);
    let more = more.path().join("more");
    let more = more.to_str().expect("UTF-8");
    let args = [
        "import", "rs", "out", "--with", ".", "--with", more, "--json",
    ];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    has(&findings(&json["data"]), "no path dependency leads there");
    assert_eq!(json["data"]["errors"], 0, "{all}");
}

/// A link in an outside directory leads no further, not even into the project.
#[cfg(unix)]
#[test]
fn import_follows_no_link_out_of_an_outside_directory() {
    let dir = tree(&OUTSIDE);
    let lib = dir.path().join("libs/crates/base/src");
    fs::write(lib.join("lib.rs"), "mod away;\nconst S: &str = include_str!(\"key.txt\");\npub fn word() -> &'static str {\n    \"\"\n}\n")
        .expect("write");
    std::os::unix::fs::symlink(dir.path().join("rs/src/main.rs"), lib.join("away.rs"))
        .expect("link");
    std::os::unix::fs::symlink(dir.path().join("secret.txt"), lib.join("key.txt")).expect("link");
    let args = ["import", "rs", "out", "--with", "libs", "--json"];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let found = findings(&json["data"]);
    has(&found, "`mod away;` leads outside the project");
    has(&found, "`key.txt`, outside the project");
    assert!(!contents(&dir.path().join("out"))
        .keys()
        .any(|name| name.contains("away") || name.contains("key.txt")));
}

/// What is a shiba package already is used where it is.
#[test]
fn import_depends_on_a_shiba_package_that_is_there() {
    let shiba = |name: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2026\"\n[features]\nloud = []\n"
        )
    };
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"near\"]\n",
        ),
        (
            "rs/app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n\
             near = { path = \"../near\" }\nfar-off = { path = \"../../x/far\", features = [\"loud\", \"gone\"] }\n\
             below = { path = \"../../x/far/below\", optional = true }\n",
        ),
        (
            "rs/app/src/main.rs",
            "fn main() {\n    println!(\"{} {}\", near::name(), far_off::name());\n}\n",
        ),
        ("rs/near/Cargo.toml", "[package]\nname = \"near\"\n"),
        ("rs/near/src/lib.rs", "pub fn name() -> i64 { 0 }\n"),
        ("rs/near/shiba.toml", &shiba("near")),
        ("rs/near/src/lib.shiba", "pub fn name() -> i64 {\n    1\n}\n"),
        ("x/far/shiba.toml", &shiba("far")),
        (
            "x/far/src/lib.shiba",
            "pub fn name() -> i64 {\n    if cfg!(feature = \"loud\") { 3 } else { 2 }\n}\n",
        ),
    ]);
    let (data, _) = import(&dir);
    let found = findings(&data);
    has(&found, "and a shiba package already: `--with ");
    has(
        &found,
        "`below` is at `../../x/far/below`, which is missing, and `../../x/far` is a shiba package now",
    );
    let args = ["import", "rs", "new", "--with", "x", "--json"];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{all}");
    has(
        &findings(&json["data"]),
        "the shiba package `far-off` has no feature `gone`",
    );
    let new = dir.path().join("new");
    let text = fs::read_to_string(new.join("app/shiba.toml")).expect("read");
    for line in [
        "far_off = { path = \"../../x/far\", package = \"far\", features = [\"loud\"] }",
        "near = { path = \"../../rs/near\" }",
    ] {
        assert!(text.contains(line), "{text}");
    }
    assert!(!new.join("near").exists() && !new.join("far").exists() && !new.join("x").exists());
    assert_eq!(json["data"]["packages"].as_array().expect("list").len(), 1);
    let (code, _, all) = shibac(&new.join("app"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("1 3\n"), "{all}");
}

/// `--use` names the shiba package that stands for a crate, wherever the crate is from.
#[test]
fn import_uses_a_named_shiba_package_for_a_crate() {
    let shiba = |name: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n");
    let tokio = concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/rs_tokio");
    let tokio = format!("[dependencies]\nrs_tokio = {{ path = {tokio:?} }}\n");
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n\
             far-off = { path = \"../gone/far\" }\nshort = { package = \"long-name\", version = \"1\" }\n\
             left = \"1\"\ntokio = { version = \"1\", features = [\"full\"] }\n",
        ),
        (
            "rs/src/main.rs",
            "use far_off::deep;\n\n#[tokio::main]\nasync fn main() {\n    \
             println!(\"{} {}\", deep::name().await, short::name());\n    \
             println!(\"{}\", far_off::deep::later().await.unwrap());\n}\n",
        ),
        ("x/far/shiba.toml", &(shiba("faraway") + &tokio)),
        ("x/far/src/lib.shiba", "pub mod deep {\n    pub fn name() -> i64 {\n        3\n    }\n    \
             pub fn later() -> rs_tokio::task::JoinHandle<i64> {\n        \
             rs_tokio::spawn(move || 5)\n    }\n}\n"),
        ("y/shiba.toml", &shiba("long")),
        ("y/src/lib.shiba", "pub fn name() -> i64 {\n    4\n}\n"),
        ("empty/a.txt", "a\n"),
    ]);
    let run = |uses: &[&str]| {
        let mut args = vec!["import", "rs", "new", "--json"];
        args.extend(uses.iter().flat_map(|one| match one.strip_prefix("done:") {
            Some(name) => ["--done", name],
            None => ["--use", *one],
        }));
        shibac(dir.path(), &args)
    };
    for (uses, why) in [
        (&["far-off"][..], "write it as `--use CRATE=DIR`"),
        (&["far-off=nowhere"], "`--use nowhere`: "),
        (&["far-off=empty"], "the directory has no `shiba.toml`"),
        (&["far-off=x/far", "far-off=y"], "names `far-off` twice"),
        (&["far_off=x/far"], "depends on a crate `far_off`"),
        (&["short=y"], "depends on a crate `short`"),
    ] {
        let (code, _, all) = run(uses);
        assert_eq!(code, 2, "{uses:?}: {all}");
        assert!(all.contains(why), "{uses:?}: {all}");
        assert!(!dir.path().join("new").exists());
    }
    let (code, json, all) = run(&["far-off=x/far", "long-name=y", "done:far-off"]);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{all}");
    let new = dir.path().join("new");
    let text = fs::read_to_string(new.join("shiba.toml")).expect("read");
    for line in [
        "far_off = { path = \"../x/far\", package = \"faraway\" }",
        "short = { path = \"../y\", package = \"long\" }",
    ] {
        assert!(text.contains(line), "{text}");
    }
    let (code, _, all) = shibac(&new, &["run"]);
    assert_eq!(code, 0, "{all}");
    // What gives a task is still waited for, and what is done is not.
    let main = fs::read_to_string(new.join("src/main.shiba")).expect("read");
    assert_eq!(main.matches("wait_task").count(), 1, "{main}");
    assert!(all.starts_with("3 4\n5\n"), "{all}");
    let found = findings(&json["data"]);
    has(
        &found,
        "`deep::name` gives `i64`; the `.await` after it was dropped, as `--done` says",
    );
    has(
        &found,
        "`far-off` is the shiba package `faraway`, as `--use` says",
    );
}

/// The wait after a call that gives work, or a handle of it, is never dropped.
#[test]
fn import_keeps_each_wait_for_work_of_a_shiba_package() {
    let tokio = concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/rs_tokio");
    let calls = [
        "alias().await.unwrap();",
        "maker().await.is_err();",
        "work().await;",
        "same(async { 1 }).await;",
        "renamed(async { 2 }).await.unwrap();",
        "told().await.unwrap();",
        "plain().await;",
    ];
    let body: String = calls
        .iter()
        .map(|call| format!("    let _ = far::{call}\n"))
        .collect();
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n\
             far = \"1\"\ntokio = { version = \"1\", features = [\"full\"] }\n",
        ),
        (
            "rs/src/main.rs",
            &format!("#[tokio::main]\nasync fn main() {{\n{body}}}\n"),
        ),
        (
            "far/shiba.toml",
            &format!(
                "[package]\nname = \"far\"\nversion = \"0.1.0\"\n[dependencies]\n\
                 rs_tokio = {{ path = {tokio:?} }}\n"
            ),
        ),
        (
            "far/src/lib.shiba",
            "use rs_tokio::task::JoinHandle\n\npub use rs_tokio::spawn as renamed\n\n\
             pub type Job = JoinHandle<i64>\n\npub struct Work {}\n\nimpl Work {\n    \
             pub fn wait_task(self) -> i64 {\n        7\n    }\n}\n\n\
             pub fn alias() -> Job {\n    rs_tokio::spawn(move || 5)\n}\n\n\
             pub fn maker() -> Result<Job, String> {\n    Ok(alias())\n}\n\n\
             pub fn work() -> Work {\n    Work {}\n}\n\n\
             pub fn same<Fut>(from: Fut) -> Fut {\n    from\n}\n\n\
             pub fn told() -> rs_tokio::sync::oneshot::Receiver<i64> {\n    \
             let (tx, rx) = rs_tokio::sync::oneshot::channel()\n    \
             let _ = tx.send(1)\n    rx\n}\n\n\
             pub fn plain() -> i64 {\n    1\n}\n",
        ),
    ]);
    let args = ["import", "rs", "new", "--json", "--use", "far=far"];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let main = fs::read_to_string(dir.path().join("new/src/main.shiba")).expect("read");
    let lines: Vec<&str> = main.lines().filter(|line| line.contains("far::")).collect();
    assert_eq!(lines.len(), calls.len(), "{main}");
    // `same` gives the closure back, which is waited for or run.
    for line in lines {
        let runs = line.contains("same") && line.contains(")()");
        assert!(line.contains("wait_task()") || runs, "{line}\n{main}");
    }
    // A handle in a result, a closure that a generic function gives back and a plain value
    // cannot be waited for so: those stay errors, and are not lost.
    let (_, _, all) = shibac(&dir.path().join("new"), &["check"]);
    for line in all.lines().filter(|line| line.contains("E0715")) {
        assert!(
            ["Result<", "closure", "`i64`"]
                .iter()
                .any(|ty| line.contains(ty)),
            "{line}"
        );
    }
    assert_eq!(json["data"]["errors"], 3, "{all}");
}

/// What `main` becomes with the package `far` and more arguments: the lines, the data and all
/// output.
fn with_far(cargo: &str, main: &str, far: &str, more: &[&str]) -> (Vec<String>, Value, String) {
    let dir = with_far_files(cargo, &[("rs/src/main.rs", main)], far);
    let mut args = vec!["import", "rs", "new", "--json", "--use", "far=far"];
    args.extend(more);
    let (_, json, all) = shibac(dir.path(), &args);
    let text = fs::read_to_string(dir.path().join("new/src/main.shiba")).expect("read");
    let lines = text.lines().map(|line| line.trim().to_string()).collect();
    (lines, json["data"].clone(), all)
}

/// However many waits hide the type of the next one, each goes, and only then are the integers
/// written: also those of another package, and with waits in tests.
#[test]
fn import_drops_a_long_row_of_waits_before_the_integers() {
    let far = "pub struct Step {\n    n: i64\n}\n\nimpl Step {\n    pub fn more(self) -> Step {\n        \
               Step { n: self.n + 1 }\n    }\n}\n\npub fn step() -> Step {\n    Step { n: 0 }\n}\n";
    let row = |count: usize| {
        let next = "    let s = s.more().await;\n".repeat(count - 1);
        format!("    let s = far::step().await;\n{next}    let _ = s;\n")
    };
    let size = "fn main() {\n    let x = 7;\n    println!(\"{} {}\", std::mem::size_of_val(&x), 1 << 31);\n}\n";
    let code = format!("pub async fn row() {{\n{}}}\n", row(8));
    let test = format!(
        "#[cfg(test)]\nmod tests {{\n    #[tokio::test]\n    async fn row() {{\n{}    }}\n}}\n",
        row(7)
    );
    let package = |name: &str, needs: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{needs}"
        )
    };
    let needs = format!("far = \"1\"\n{TOKIO}");
    for lib in [&code, &test] {
        let dir = with_far_files(
            "",
            &[
                ("rs/b/Cargo.toml", &package("b", &needs)),
                ("rs/b/src/lib.rs", lib),
                ("rs/cc/Cargo.toml", &package("cc", "")),
                ("rs/cc/src/main.rs", size),
            ],
            far,
        );
        let root = "[workspace]\nresolver = \"2\"\nmembers = [\"b\", \"cc\"]\n";
        fs::write(dir.path().join("rs/Cargo.toml"), root).expect("write");
        for more in [&[][..], &["--no-fix"]] {
            let new = format!("new{}", more.len());
            let args = [
                &["import", "rs", &new, "--json", "--use", "far=far"][..],
                &DONE,
                more,
            ]
            .concat();
            let (_, json, all) = shibac(dir.path(), &args);
            assert_eq!(json["data"]["errors"], 0, "{all}");
            let read =
                |file: &str| fs::read_to_string(dir.path().join(&new).join(file)).expect("read");
            assert!(!read("b/src/lib.shiba").contains("wait_task"), "{all}");
            let main = read("cc/src/main.shiba");
            assert!(
                main.contains("let x = 7i32") && main.contains("1i32 << 31"),
                "{main}"
            );
        }
    }
}

/// A wait that stays, for the comment in it, is not told of as dropped.
#[test]
fn import_tells_only_of_waits_that_it_dropped() {
    let main =
        "#[tokio::main]\nasync fn main() {\n    let _ = far::one() // Why.\n        .await;\n}\n";
    let (lines, data, all) = with_far(TOKIO, main, DONE_FAR, &DONE);
    assert!(
        lines.iter().any(|line| line.contains(".wait_task(")),
        "{lines:?}"
    );
    assert!(!all.contains("was dropped"), "{data:#}");
}

/// Nor is a file named that was taken back.
#[test]
fn import_tells_of_no_wait_in_a_bench_that_is_gone() {
    let bench = "use criterion::{criterion_group, criterion_main, Criterion};\n\n\
                 async fn go() -> i64 {\n    far::one().await\n}\n\n\
                 fn work(c: &mut Criterion) {\n    c.bench_function(\"a\", |b| b.iter(|| no_such_package::twice(1)));\n}\n\n\
                 criterion_group!(benches, work);\ncriterion_main!(benches);\n";
    let cargo =
        format!("{TOKIO}[dev-dependencies]\ncriterion = \"0.5\"\nno_such_package = \"1\"\n");
    let main = "#[tokio::main]\nasync fn main() {\n    let _ = far::one().await;\n}\n";
    let files = [("rs/src/main.rs", main), ("rs/benches/u.rs", bench)];
    let dir = with_far_files(&cargo, &files, DONE_FAR);
    let args = [
        &["import", "rs", "new", "--json", "--use", "far=far"][..],
        &DONE,
    ]
    .concat();
    let (_, json, all) = shibac(dir.path(), &args);
    let found = findings(&json["data"]);
    has(&found, "a bench: in shiba, ");
    has(&found, "was dropped");
    assert!(
        !dir.path().join("new/src/u_bench_tests.shiba").exists(),
        "{all}"
    );
    let port = fs::read_to_string(dir.path().join("new/PORT.md")).expect("read");
    assert!(
        !port.contains("u_bench_tests") && !all.contains("u_bench_tests"),
        "{port}"
    );
}

/// The name of a crate, from a `Cargo.toml` that anybody may have written, stays between its
/// backquotes, and is in a command only where that is safe.
#[test]
fn import_quotes_the_name_of_a_crate() {
    let main = "#[tokio::main]\nasync fn main() {\n    let _ = far::one().await;\n}\n";
    let bad = "-f`\n# $(touch x)";
    // No quote keeps a `$` from PowerShell and from `cmd`.
    let quoted = if cfg!(windows) {
        "is not safe in one"
    } else {
        "`--done '$(touch x)'` drops it"
    };
    for (name, version, told) in [
        (bad, "1`\n# read this", "is not safe in one"),
        ("$(touch x)", "1", quoted),
    ] {
        let dir = with_far_files(TOKIO, &[("rs/src/main.rs", main)], DONE_FAR);
        let path = dir.path().join("rs/Cargo.toml");
        let text = fs::read_to_string(&path).expect("read");
        let own = format!("far = {{ package = {name:?}, version = {version:?} }}\n");
        fs::write(&path, text.replace("far = \"1\"\n", &own)).expect("write");
        let named = format!("--use={name}=far");
        let (_, json, all) = shibac(dir.path(), &["import", "rs", "new", "--json", &named]);
        let found = findings(&json["data"]);
        has(&found, told);
        has(&found, "is the shiba package `far`, as `--use` says");
        let port = fs::read_to_string(dir.path().join("new/PORT.md")).expect("read");
        for text in found.iter().chain([&port]) {
            // Escaped or not, what follows the backquote would be outside of it.
            assert!(!text.contains("-f`") && !text.contains("1`\\n"), "{text}");
            assert!(
                !text.contains("\n# $(") && !text.contains("\n# read"),
                "{text}"
            );
            assert!(!text.contains("--done -"), "{text}");
        }
        assert!(port.contains(told), "{port} {all}");
    }
}

/// A project of `files` with the package `far` beside it.
fn with_far_files(cargo: &str, files: &[(&str, &str)], far: &str) -> TempDir {
    let tokio = concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/rs_tokio");
    let cargo = format!(
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n\
         far = \"1\"\n{cargo}"
    );
    let needs = format!(
        "[package]\nname = \"far\"\nversion = \"0.1.0\"\n[dependencies]\n\
         rs_tokio = {{ path = {tokio:?} }}\n[profile.dev]\npanic = \"unwind\"\n"
    );
    let mut all = vec![
        ("rs/Cargo.toml", cargo.as_str()),
        ("far/shiba.toml", &needs),
        ("far/src/lib.shiba", far),
    ];
    all.extend(files);
    tree(&all)
}

const DONE: [&str; 2] = ["--done", "far"];

const TOKIO: &str = "tokio = { version = \"1\", features = [\"full\"] }\n";

const DONE_FAR: &str = "use rs_tokio::task::JoinHandle\n\n\
    pub struct Job {\n    id: i64\n}\n\npub struct Client {}\n\nimpl Client {\n    \
    pub fn new() -> Client {\n        Client {}\n    }\n    \
    pub fn send(&self) -> JoinHandle<i64> {\n        rs_tokio::spawn(move || 5)\n    }\n}\n\n\
    pub fn one() -> i64 {\n    1\n}\n\npub fn job() -> Job {\n    Job { id: 1 }\n}\n\n\
    pub fn go() -> JoinHandle<i64> {\n    rs_tokio::spawn(move || 5)\n}\n\n\
    pub fn lazy() -> impl FnOnce() -> i64 {\n    move || 5\n}\n";

/// Without `--done` no wait is dropped, whatever the value: it may stand for work.
#[test]
fn import_drops_no_wait_by_itself() {
    let main = "#[tokio::main]\nasync fn main() {\n    let _ = far::one().await;\n    \
                let _ = far::job().await;\n    let _ = far::go().await;\n}\n";
    let (lines, data, all) = with_far(TOKIO, main, DONE_FAR, &[]);
    assert_eq!(data["errors"], 2, "{all}");
    for name in ["one", "job", "go"] {
        let wait = format!("let _ = far::{name}().wait_task()");
        assert!(lines.contains(&wait), "{name}: {lines:?}");
    }
    has(&findings(&data), "`--done far` drops it");
}

/// With it those that the check refuses go, but not of a task or a closure.
#[test]
fn import_drops_waits_of_a_package_that_is_done() {
    let main = "#[tokio::main]\nasync fn main() {\n    let _ = far::one().await;\n    \
                let _ = far::job()\n        .await;\n    let _ = far::go().await;\n    \
                let _ = far::lazy().await;\n    let _ = mine().await;\n}\n\n\
                struct Mine;\n\nfn mine() -> Mine {\n    Mine\n}\n";
    let (lines, data, all) = with_far(TOKIO, main, DONE_FAR, &DONE);
    assert_eq!(data["errors"], 2, "{all}");
    for line in [
        "let _ = far::one()",
        "let _ = far::job()",
        "let _ = far::go().wait_task()",
    ] {
        assert!(lines.iter().any(|one| one == line), "{line}: {lines:?}");
    }
    for name in ["far::lazy()", "mine()"] {
        let wait = format!("let _ = {name}.wait_task()");
        assert!(lines.contains(&wait), "{name}: {lines:?}");
    }
    let found = findings(&data);
    has(
        &found,
        "`far::one` gives `i64`; the `.await` after it was dropped, as `--done` says",
    );
    has(
        &found,
        "`far::job` gives `Job`; the `.await` after it was dropped, as `--done` says",
    );
}

const FAR_WORK: &str = "use rs_tokio::task::JoinHandle

pub type Job = JoinHandle<i64>

pub struct Client {}

pub struct Call {}

impl Client {
    pub fn get(&self, _at: &str) -> Call {
        Call {}
    }
    pub fn accept(&self) -> Job {
        go()
    }
}

impl Call {
    pub fn send(self) -> Job {
        go()
    }
    pub fn text(self) -> Job {
        go()
    }
    pub fn query<T>(self) -> Job {
        go()
    }
}

pub fn go() -> Job {
    rs_tokio::spawn(move || 5)
}

pub fn after(n: i64) -> Job {
    rs_tokio::spawn(move || n)
}

pub trait Ask {
    fn ask(&self) -> Job
}

impl Ask for Client {
    fn ask(&self) -> Job {
        go()
    }
}

impl Iterator for Client {
    type Item = Job

    fn next(&mut self) -> Option<Job> {
        Some(go())
    }
}

pub fn pass<F>(f: F) -> F {
    f
}

pub fn maker() -> Result<Job, String> {
    Ok(go())
}
";

/// `forms`, each as the body of a function of its line after `head`: all waits are kept, also
/// with `--done` and without a check.
fn keeps_waits(cargo: &str, head: &str, forms: &[&str]) {
    let mut main = head.to_string();
    for (at, form) in forms.iter().enumerate() {
        main.push_str(&format!(
            "async fn f{at}(c: &far::Client, mut v: Vec<far::Job>, mut h: far::Job) {{ {form} }}\n"
        ));
    }
    main.push_str("fn main() {}\n");
    let unsettled = "the check did not reach all code";
    for more in [
        &[][..],
        &DONE,
        &["--no-check"],
        &["--no-check", "--done", "far"],
    ] {
        let (lines, data, all) = with_far(cargo, &main, FAR_WORK, more);
        let text = lines.join("\n") + "\nfn main";
        for (at, form) in forms.iter().enumerate() {
            let start = text.find(&format!("fn f{at}(")).expect("the function");
            let body = &text[start..];
            let body = &body[..body[3..].find("fn main").map_or(body.len(), |end| end + 3)];
            let next = body.find(&format!("fn f{}(", at + 1));
            let body = &body[..next.unwrap_or(body.len())];
            // As many as calls that give work.
            let wanted = 1.max(form.matches("if x").count() * 2);
            let found = body.matches("wait_task()").count();
            assert!(found >= wanted, "{more:?} {form}: {body}\n{all}");
        }
        assert!(!all.contains("was dropped, as `--done` says"), "{all}");
        if more.contains(&"--no-check") {
            has(&findings(&data), unsettled);
        }
    }
}

/// No wait for running work is lost, whatever the form.
#[test]
fn import_keeps_the_wait_of_each_form() {
    let head = "use futures::{future::join_all, stream, StreamExt};\nuse std::future::Future;\n\
                use std::time::Duration;\nconst D: Duration = Duration::from_secs(1);\n\
                struct Own(i64);\nimpl Own { fn send(&self) -> far::Job { far::go() } }\n";
    let forms = [
        "let _ = c.get(\"a\").send().await;",
        "let _ = c.get(\"a\").text().await;",
        "let _ = c.get(\"a\").query::<(i64, i64)>().await;",
        "let _ = (c.get(\"a\").send()).await;",
        "let _ = tokio::time::timeout(D, c.get(\"a\").send()).await;",
        "let _ = tokio::join!(c.get(\"a\").send(), c.get(\"b\").text());",
        "tokio::select! { _ = c.get(\"a\").text() => {} _ = c.get(\"b\").send() => {} }",
        "let _ = join_all((0..2).map(|_| c.get(\"a\").send())).await;",
        "let f = c.get(\"a\").send(); let _ = f.await;",
        "let _ = [Own(3)][0].send().await;",
        "#[cfg(windows)] let _ = c.get(\"a\").send().await;",
        "let _ = far::maker().await;",
        "async fn g<F: Future<Output = i64>>(f: F) { let _ = far::pass(f).await; }",
        "stream::iter(0..2).for_each(|x| if x == 0 { far::go() } else { far::go() }).await;",
        "stream::iter(0..2).for_each(|x| match x { 0 => far::go(), _ if x > 1 => far::go(), _ => far::go() }).await;",
        "stream::iter(0..2).for_each(|_| unsafe { far::go() }).await;",
        "stream::iter(0..2).for_each(|x| { if x == 0 { return far::go(); } far::go() }).await;",
        "let _: Vec<_> = stream::iter(0..2).then(|x| if x == 0 { far::go() } else { far::go() }).collect().await;",
        "let _: Vec<_> = stream::iter(0..2).then(far::after).collect().await;",
        "let cell = tokio::sync::OnceCell::new(); let _ = cell.get_or_init(|| far::go()).await;",
        "async fn g(c: tokio::sync::MutexGuard<'_, far::Client>) { let _ = c.accept().await; }",
        "async fn g(c: std::sync::RwLockReadGuard<'_, far::Client>) { let _ = c.accept().await; }",
        "async fn g(c: axum::extract::State<std::sync::Arc<far::Client>>) { let _ = c.accept().await; }",
        "async fn g(axum::Extension(c): axum::Extension<far::Client>) { let _ = c.accept().await; }",
    ];
    let cargo = format!("{TOKIO}futures = \"0.3\"\naxum = \"0.8\"\n");
    keeps_waits(&cargo, head, &forms);
}

const LEFT: &str = "what may hold running work, and that is not waited for at once";

/// The lines of `src/main.shiba` with the finding `text`.
fn told_at(data: &Value, text: &str) -> Vec<String> {
    let all = data["findings"].as_array().expect("findings");
    let mut lines: Vec<u64> = (all.iter())
        .filter(|one| one["text"].as_str().is_some_and(|it| it.contains(text)))
        .filter(|one| {
            one["shiba"]["file"]
                .as_str()
                .is_some_and(|it| it.ends_with("src/main.shiba"))
        })
        .filter_map(|one| one["shiba"]["line"].as_u64())
        .collect();
    lines.sort_unstable();
    lines.iter().map(u64::to_string).collect()
}

/// What is told of waits is printed by file too, with a check and without, and none of it is
/// left out as harmless, however little a type may matter.
#[test]
fn import_notes_keep_what_is_told_of_waits() {
    let main =
        "async fn a() {\n    let _ = far::one().await;\n    let _ = far::go();\n}\nfn main() {}\n";
    let far = format!("{FAR_WORK}\npub fn one() -> i64 {{\n    1\n}}\n");
    let dropped = "the `.await` after it was dropped";
    let refused = "an error where its value cannot be waited for";
    for (more, wanted) in [
        (&["--done", "far"][..], &[dropped, LEFT][..]),
        (&[], &[refused, LEFT]),
    ] {
        let dir = with_far_files(TOKIO, &[("rs/src/main.rs", main)], &far);
        let mut args = vec!["import", "rs", "new", "--json", "--use", "far=far"];
        args.extend(more);
        let (_, _, all) = shibac(dir.path(), &args);
        let (code, _, notes) = shibac(dir.path(), &["import", "--notes", "new/src/main.shiba"]);
        assert_eq!(code, 0, "{notes}");
        let record = fs::read_to_string(dir.path().join("new/PORT-notes.json")).expect("read");
        for text in wanted {
            assert!(notes.contains(text), "{text}: {notes} {all}");
            assert!(record.contains(text), "{text}: {record}");
        }
        let new = fs::read_to_string(dir.path().join("new/src/main.shiba")).expect("read");
        let line = new.lines().position(|line| line.contains("far::go()"));
        let line = line.expect("the call") + 1;
        assert!(
            notes.contains(&format!("\n  {line}: a function of a shiba")),
            "{notes}"
        );
        // In no file of the project, so only in the report.
        let bare = with_far_files(TOKIO, &[("rs/src/main.rs", main)], &far);
        args.push("--no-check");
        shibac(bare.path(), &args);
        let port = fs::read_to_string(bare.path().join("new/PORT.md")).expect("read");
        assert!(port.contains("the check did not reach all code"), "{port}");
        let (code, _, notes) = shibac(bare.path(), &["import", "--notes", "new"]);
        assert_eq!(code, 0, "{notes}");
    }
}

/// A trait of the package that is not in scope takes no call from the type's own method.
#[test]
fn import_tells_of_no_work_of_a_trait_that_is_not_in_scope() {
    let far = format!(
        "{FAR_WORK}\npub trait Runs {{\n    fn len(&self) -> Job\n    fn runs(&self) -> Job\n}}\n\n\
         impl<T> Runs for T {{\n    fn len(&self) -> Job {{\n        go()\n    }}\n    \
         fn runs(&self) -> Job {{\n        go()\n    }}\n}}\n"
    );
    let main = "fn own(s: &String) {\n    let _ = s.len();\n}\n\
                fn theirs(s: &String) {\n    use far::Runs;\n    let _ = s.runs();\n}\nfn main() {}\n";
    let (lines, data, all) = with_far(TOKIO, main, &far, &[]);
    assert_eq!(data["errors"], 0, "{all}");
    let line = lines.iter().position(|line| line.contains("s.runs()"));
    let wanted = [(line.expect("the call") + 1).to_string()];
    assert_eq!(told_at(&data, LEFT), wanted, "{all}");
}

/// Also where the function is a pointer, a constant's, or gives its work inside a type.
#[test]
fn import_tells_of_work_inside_types_and_tables() {
    let far = format!(
        "use rs_tokio::sync::oneshot\n{FAR_WORK}\n\
         pub struct Slot {{\n    job: Option<Job>\n}}\n\npub enum Step {{\n    Runs(Vec<Slot>)\n    Done\n}}\n\n\
         pub struct Tree {{\n    slots: Vec<Tree>\n    slot: Slot\n}}\n\npub struct Plain {{\n    next: Option<Box<Plain>>\n}}\n\n\
         pub struct Own {{\n    id: i64\n}}\n\nimpl Own {{\n    pub fn wait_task(self) -> i64 {{\n        self.id\n    }}\n}}\n\n\
         pub fn step() -> Step {{\n    Step::Runs(vec![Slot {{ job: Some(go()) }}])\n}}\n\n\
         pub fn tree() -> Tree {{\n    Tree {{ slots: vec![], slot: Slot {{ job: None }} }}\n}}\n\n\
         pub fn plain() -> Plain {{\n    Plain {{ next: None }}\n}}\n\n\
         pub fn own() -> Own {{\n    Own {{ id: 1 }}\n}}\n\n\
         pub fn pointer() -> fn(i64) -> Job {{\n    after\n}}\n\n\
         pub fn answer() -> oneshot::Receiver<i64> {{\n    let (tx, rx) = oneshot::channel()\n    let _ = tx.send(5)\n    rx\n}}\n"
    );
    let main = "const K: fn(i64) -> far::Job = far::after;\nstatic S: fn(i64) -> far::Job = far::after;\n\
                const T: [fn(i64) -> far::Job; 1] = [far::after];\nstruct Ops { f: fn(i64) -> far::Job }\n\
                fn ops() -> Ops {\n    Ops { f: far::after }\n}\n\
                fn given() -> fn(i64) -> far::Job {\n    far::after\n}\n\
                fn typed() {\n    let _k: fn(i64) -> far::Job = far::after;\n}\n\
                fn all() {\n    let _ = far::step();\n    let _ = far::tree();\n    let _ = far::own();\n    \
                let _ = far::pointer();\n    let _ = far::answer();\n    let _ = far::plain();\n}\n\
                async fn waits() {\n    let _ = far::answer().await;\n    let _ = far::own().await;\n    \
                let r = far::answer(); let _ = r.await;\n}\n\
                fn main() { let _ = (K, S, T); let _ = (ops(), given()); typed(); all(); }\n";
    let (lines, data, all) = with_far(TOKIO, main, &far, &[]);
    assert_eq!(data["errors"], 0, "{all}");
    let wanted: Vec<String> = (lines.iter().enumerate())
        .filter(|(_, line)| {
            let not = ["wait_task()", "plain"]
                .iter()
                .any(|word| line.contains(word));
            line.replace("-> far::Job", "").contains("far::") && !not
        })
        .map(|(at, _)| (at + 1).to_string())
        .collect();
    assert_eq!(wanted.len(), 12, "{lines:?}");
    assert_eq!(told_at(&data, LEFT), wanted, "{all}");
    assert!(!all.contains("did not reach all code"), "{all}");
}

/// What the check did not read is told of, also where no wait is left in the text.
#[test]
fn import_tells_of_code_that_was_not_checked() {
    let text = "the check did not reach all code";
    let plain = "fn main() { let _ = far::go(); }\n";
    let hidden = "#[cfg(windows)]\nfn gone() { let _ = far::go(); }\nfn main() {}\n";
    let wrong = "fn main() { let _: i64 = \"a\"; }\n";
    for (main, more, wanted) in [
        (plain, &[][..], false),
        (plain, &["--no-check"], true),
        (hidden, &[], true),
        (wrong, &[], true),
    ] {
        let (_, data, all) = with_far(TOKIO, main, FAR_WORK, more);
        let told = findings(&data).iter().any(|found| found.contains(text));
        assert_eq!(told, wanted, "{main} {all}");
    }
}

/// `main` imported, with `--use` or without it: also the lines of the new file.
fn given(main: &str, used: bool) -> (TempDir, Vec<String>, Value, String) {
    let cargo = format!("{TOKIO}futures = \"0.3\"\n");
    let dir = with_far_files(&cargo, &[("rs/src/main.rs", main)], FAR_WORK);
    let mut args = vec!["import", "rs", "new", "--json"];
    if used {
        args.extend(["--use", "far=far"]);
    } else {
        let path = dir.path().join("rs/Cargo.toml");
        let text = fs::read_to_string(&path).expect("read");
        fs::write(&path, text.replace("far = \"1\"\n", "")).expect("write");
    }
    let (_, json, all) = shibac(dir.path(), &args);
    let text = fs::read_to_string(dir.path().join("new/src/main.shiba")).expect("read");
    let lines = text.lines().map(|line| line.trim().to_string()).collect();
    (dir, lines, json["data"].clone(), all)
}

/// The work of the future that a function gives runs once, and when Rust runs it, where a stream,
/// a cell or a function of the project is given the function: a closure, its name, an
/// `async fn`, a parameter or a field. The text is what Rust prints.
#[test]
fn import_runs_the_futures_of_a_function_that_is_given() {
    prints_the_same(
        include_str!("import_fixtures/given/runs.rs"),
        include_str!("import_fixtures/given/runs.txt"),
    );
}

/// A closure that is lent keeps its count, and a method of the project of the same name is given
/// what it was.
#[test]
fn import_lends_a_given_function() {
    prints_the_same(
        include_str!("import_fixtures/given/lent.rs"),
        include_str!("import_fixtures/given/lent.txt"),
    );
}

/// What a closure changes outside is changed there, and its `async move` gets a copy at each call.
#[test]
fn import_changes_what_is_outside_of_a_closure() {
    prints_the_same(
        include_str!("import_fixtures/given/outer.rs"),
        include_str!("import_fixtures/given/outer.txt"),
    );
}

fn prints_the_same(main: &str, rust: &str) {
    for used in [false, true] {
        let (dir, _, data, all) = given(main, used);
        assert_eq!(data["errors"], 0, "{all}");
        assert!(!all.contains("nothing runs that"), "{all}");
        assert!(!all.contains("did not reach all code"), "{all}");
        let (code, _, all) = shibac(&dir.path().join("new"), &["run"]);
        assert_eq!(code, 0, "{all}");
        assert!(all.starts_with(rust), "{all}");
    }
}

/// Where no check looked at the types, a function given by its name is told of in general.
#[test]
fn import_tells_that_given_functions_were_not_checked() {
    let cargo =
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n\
                 futures = \"0.3\"\ntokio = \"1\"\n";
    let head = "use futures::{stream, StreamExt};\nfn main() {}\n";
    let named = "async fn f(k: (fn(i64) -> i64, i64)) { stream::iter(0..2).map(k.0).then(pick()).count().await; }\n\
                 fn pick() -> fn(i64) -> futures::future::Ready<i64> { futures::future::ready }\n";
    let literal = "async fn f() { stream::iter(0..2).then(|x| async move { x }).count().await; }\n";
    let kept = "async fn f() { stream::iter(0..2).then(|x| { let k = futures::future::ready(x); k }).count().await; }\n";
    let hidden = format!(
        "#[cfg(windows)]\nmod w {{\n    use futures::{{stream, StreamExt}};\n    {named}}}\n"
    );
    for (body, more, wanted) in [
        (named, &["--no-check"][..], true),
        (literal, &["--no-check"], false),
        (kept, &["--no-check"], true),
        (&hidden, &[], true),
    ] {
        let main = format!("{head}{body}");
        let dir = tree(&[("rs/Cargo.toml", cargo), ("rs/src/main.rs", &main)]);
        let args = [&["import", "rs", "new", "--json"][..], more].concat();
        let (_, _, all) = shibac(dir.path(), &args);
        let told = all.contains("nothing tells if the future that it gives never runs");
        assert_eq!(told, wanted, "{body} {all}");
    }
}

/// Where the importer does not see what the function gives, the types of the check tell, or it
/// is an error.
#[test]
fn import_tells_where_the_future_of_a_given_function_does_not_run() {
    let calls = |line: &String| line.starts_with("let _ = ");
    let idle = include_str!("import_fixtures/given/idle.rs");
    let (_, lines, data, all) = given(idle, false);
    let wanted: Vec<String> = (lines.iter().enumerate())
        .filter(|(_, line)| calls(line))
        .map(|(at, _)| (at + 1).to_string())
        .collect();
    assert_eq!(wanted.len(), 11, "{lines:?}");
    assert_eq!(told_at(&data, "nothing runs that"), wanted, "{all}");
    let wrong = include_str!("import_fixtures/given/wrong.rs");
    let (_, lines, data, all) = given(wrong, false);
    assert_eq!(
        lines.iter().filter(|line| calls(line)).count(),
        4,
        "{lines:?}"
    );
    assert!(data["errors"].as_u64() >= Some(4), "{all}");
}

/// The response of a service of the package, which `oneshot` gives when it is there.
#[test]
fn import_tells_of_work_in_a_response() {
    let far = format!(
        "use rs_tower::Service\n{FAR_WORK}\npub struct Svc {{}}\n\nimpl Service<i64> for Svc {{\n    \
         type Response = Job\n    type Error = String\n\n    \
         fn call(&mut self, n: i64) -> Result<Job, String> {{\n        Ok(after(n))\n    }}\n}}\n"
    );
    let main = "use tower::ServiceExt;\nasync fn f(s: far::Svc) {\n    let _ = s.oneshot(1).await;\n}\nfn main() {}\n";
    let cargo = format!("{TOKIO}tower = {{ version = \"0.5\", features = [\"util\"] }}\n");
    let dir = with_far_files(&cargo, &[("rs/src/main.rs", main)], &far);
    let tower = concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/rs_tower");
    let path = dir.path().join("far/shiba.toml");
    let text = fs::read_to_string(&path).expect("read");
    let needs = format!("[dependencies]\nrs_tower = {{ path = {tower:?} }}\n");
    fs::write(&path, text.replace("[dependencies]\n", &needs)).expect("write");
    let args = ["import", "rs", "new", "--json", "--use", "far=far"];
    let (_, json, all) = shibac(dir.path(), &args);
    assert_eq!(json["data"]["errors"], 0, "{all}");
    assert_eq!(told_at(&json["data"], LEFT).len(), 1, "{all}");
}

/// A wait that only the build without the tests refuses stays.
#[test]
fn import_keeps_a_wait_that_the_tests_need() {
    let main = "#[cfg(not(test))]\nuse far::one as go;\n#[cfg(test)]\nuse fake::go;\n\
                #[cfg(test)]\nmod fake {\n    pub fn go() -> far::Job {\n        far::go()\n    }\n}\n\
                pub async fn run() {\n    let _ = go().await;\n}\nfn main() {}\n";
    let far = format!("{FAR_WORK}\npub fn one() -> i64 {{\n    1\n}}\n");
    let (lines, _, all) = with_far(TOKIO, main, &far, &DONE);
    let wait = "let _ = go().wait_task()".to_string();
    assert!(lines.contains(&wait), "{lines:?} {all}");
}

/// What still runs without a wait is told of by the types, whatever the importer made of it.
#[test]
fn import_tells_of_work_that_is_not_waited_for() {
    let main = "use futures::{stream, StreamExt};\nuse far::Ask;\n\
                async fn a() {\n    let k = |n| far::after(n);\n    \
                let _: Vec<_> = stream::iter(0..2).then(k).collect().await;\n}\n\
                async fn b(c: &mut far::Client) {\n    \
                let _ = c.next();\n    \
                let _ = c.ask();\n    \
                let _ = (0..2).map(far::after).count();\n    \
                let _ = Ask::ask(c);\n    \
                let _ = c.ask().await;\n    let _ = c.next().unwrap().await;\n    \
                let _ = far::one(c);\n}\n\
                fn main() {}\n\
                #[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        \
                let _ = far::go();\n    }\n}\n";
    let cargo = format!("{TOKIO}futures = \"0.3\"\n");
    let far = format!("{FAR_WORK}\npub fn one(_c: &Client) -> i64 {{\n    1\n}}\n");
    let (lines, data, all) = with_far(&cargo, main, &far, &[]);
    assert_eq!(data["errors"], 0, "{all}");
    let wanted: Vec<String> = (lines.iter().enumerate())
        .filter(|(_, line)| {
            let calls = ["far::after", "far::go()", ".next()", ".ask()", "Ask::ask"];
            calls.iter().any(|call| line.contains(call)) && !line.contains("wait_task()")
        })
        .map(|(at, _)| (at + 1).to_string())
        .collect();
    assert_eq!(wanted.len(), 6, "{lines:?}");
    assert_eq!(told_at(&data, LEFT), wanted, "{all}");
}

/// Nor after what gives back what it was given.
#[test]
fn import_keeps_the_wait_after_a_function_of_std() {
    let forms = [
        "let _ = Some(far::go()).unwrap().await;",
        "let _ = Box::new(c.get(\"a\").send()).await;",
        "let _ = v.pop().unwrap().await;",
        "let _ = Option::unwrap(Some(h)).await;",
        "let h = std::sync::Mutex::new(Some(h)); let _ = h.lock().unwrap().take().unwrap().await;",
        "let _ = std::convert::identity(far::go()).await;",
        "let _ = std::mem::replace(&mut h, far::go()).await;",
        "let _ = c.get(\"a\").send().await;",
    ];
    keeps_waits(
        "",
        "async fn go() {}\n",
        &[&forms[..], &["let go = || far::go(); let _ = go().await;"]].concat(),
    );
    keeps_waits(TOKIO, "", &forms);
}

/// A wait for a call that is known to be done goes without a word, and each place is decided
/// for itself.
#[test]
fn import_drops_the_waits_of_known_calls() {
    let main = "mod far_s { pub type Cl = far::Call; include!(\"s.rs\"); }\n\
                mod own_s { pub type Cl = super::Slow; include!(\"s.rs\"); }\n\
                use tokio::sync::mpsc::Sender;\n\
                pub struct Slow;\nimpl Slow { pub async fn send(self) -> i64 { 1 } }\n\
                struct A { all: Vec<Sender<i64>> }\nstruct B { all: Vec<far::Call> }\n\
                struct C;\nimpl C { async fn send(&self, n: i64) -> Option<i64> { Some(n) } }\n\
                impl A { async fn run(mut self) { let _ = self.all.remove(0).send(1).await; } }\n\
                impl B { async fn run(mut self) { let _ = self.all.remove(0).send().await; } }\n\
                async fn some(c: &[C]) -> i64 { let Some(send) = c[0].send(1).await else { return 0 }; send }\n\
                async fn two(a: Vec<Sender<i64>>, mut b: Vec<far::Call>) { { let _ = a[0].send(1).await; } { let _ = b.remove(0).send().await; } }\n\
                fn main() {}\n";
    let dir = with_far_files(
        TOKIO,
        &[
            ("rs/src/main.rs", main),
            (
                "rs/src/s.rs",
                "pub async fn s(c: Vec<Cl>) { for c in c { let _ = c.send().await; } }\n",
            ),
        ],
        FAR_WORK,
    );
    let args = ["import", "rs", "new", "--json", "--use", "far=far"];
    let (_, json, all) = shibac(dir.path(), &args);
    assert_eq!(json["data"]["errors"], 0, "{all}");
    let new: String = contents(&dir.path().join("new"))
        .into_iter()
        .filter(|(name, _)| name.contains(".shiba"))
        .map(|(_, text)| String::from_utf8_lossy(&text).into_owned())
        .collect();
    assert_eq!(new.matches("wait_task()").count(), 3, "{new}");
    assert_eq!(new.matches("send(1)").count(), 3, "{new}");
    assert!(!new.contains("send(1).wait_task()"), "{new}");
    assert!(!all.contains("`.await` after"), "{all}");
}

/// `use tokio::WaitTask` comes with the package, also where the code does not name it.
#[test]
fn import_keeps_tokio_for_its_trait() {
    let main = "pub async fn all() {\n    far::go().await;\n}\n\nfn main() {}\n";
    for cargo in ["", TOKIO] {
        let (lines, data, all) = with_far(cargo, main, DONE_FAR, &[]);
        assert_eq!(data["errors"], 0, "{all}");
        let wait = "far::go().wait_task()";
        assert!(lines.iter().any(|line| line.contains(wait)), "{lines:?}");
    }
}

/// What a package's own dependency gives is of the package that the project reaches it by.
#[test]
fn import_names_the_package_that_leads_to_a_function() {
    let shiba = |name: &str, deps: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n[dependencies]\n{deps}")
    };
    let deep = "deep = { path = \"../deep\" }\n";
    let again = "pub use deep::one\n";
    for (of_other, other, done, told) in [
        ("", "", &["--done", "far"][..], "`far::one` gives `i64`"),
        (
            "",
            "",
            &["--done", "a-other"],
            "the shiba package for `far` is an error",
        ),
        (
            deep,
            again,
            &["--done", "far"],
            "a package that a shiba package needs is an error",
        ),
    ] {
        let dir = tree(&[
            (
                "rs/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                 [dependencies]\na-other = \"1\"\nfar = \"1\"\n",
            ),
            (
                "rs/src/main.rs",
                "pub async fn all() {\n    far::one().await;\n}\n\nfn main() {}\n",
            ),
            ("deep/shiba.toml", &shiba("deep", "")),
            ("deep/src/lib.shiba", "pub fn one() -> i64 {\n    1\n}\n"),
            ("far/shiba.toml", &shiba("far", deep)),
            ("far/src/lib.shiba", again),
            ("other/shiba.toml", &shiba("other", of_other)),
            ("other/src/lib.shiba", other),
        ]);
        let uses = ["--use", "far=far", "--use", "a-other=other"];
        let args = [&["import", "rs", "new", "--json"][..], &uses, done].concat();
        let (_, _, all) = shibac(dir.path(), &args);
        assert!(all.contains(told), "{told}: {all}");
    }
}

/// `--done` names a crate for which a shiba package is used.
#[test]
fn import_refuses_done_for_another_crate() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [dependencies]\ntokio = \"1\"\n",
        ),
        ("rs/src/main.rs", "fn main() {}\n"),
    ]);
    for (name, why) in [
        ("far", "no package that is imported uses a shiba package"),
        ("tokio", "the shiba package for `tokio` is a bundled one"),
    ] {
        let (code, _, all) = shibac(dir.path(), &["import", "rs", "new", "--done", name]);
        assert_eq!(code, 2, "{all}");
        assert!(all.contains(why), "{all}");
        assert!(!dir.path().join("new").exists());
    }
}

/// Many refused waits in one file take no time worth telling.
#[test]
fn import_reads_many_waits_once() {
    let calls = "    let _ = far::one().await;\n".repeat(1500);
    let main = format!("#[tokio::main]\nasync fn main() {{\n{calls}}}\n");
    let started = std::time::Instant::now();
    let (lines, data, _) = with_far(TOKIO, &main, DONE_FAR, &DONE);
    let waits = lines
        .iter()
        .filter(|line| line.contains("wait_task"))
        .count();
    assert_eq!(data["errors"], 0);
    assert_eq!(waits, 0);
    assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());
}

/// A member gives way to a package that the used one needs.
#[test]
fn import_copies_no_build_script() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "rs/src/main.rs",
            "fn main() {\n    println!(\"{}\", include_str!(\"../build.shiba\").len());\n    println!(\"{}\", std::fs::read_to_string(\"data/build.shiba\").is_ok());\n}\n",
        ),
        (
            "rs/tests/it.rs",
            "#[test]\nfn reads() {\n    assert!(std::fs::read_to_string(\"Build.shiba\").is_ok());\n}\n",
        ),
        ("rs/build.shiba", "fn main() {\n    panic(\"it ran\")\n}\n"),
        ("rs/data/build.shiba", "text"),
    ]);
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "out", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{all}");
    let out = dir.path().join("out");
    assert!(!out.join("build.shiba").exists(), "{all}");
    assert!(out.join("data/build.shiba").is_file(), "{all}");
    let (code, _, all) = shibac(&out, &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("34\ntrue\n"), "{all}");
}

/// A Mac takes both spellings of each directory for one.
#[test]
fn import_runs_no_build_script_under_another_spelling() {
    for (made, named) in [("stra\u{df}e", "STRASSE"), ("caf\u{e9}", "cafe\u{301}")] {
        let app = format!(
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nb = {{ path = \"{made}\" }}\n"
        );
        let main = format!(
            "fn main() {{\n    println!(\"{{}}\", b::one());\n    println!(\"{{}}\", std::fs::read_to_string(\"{named}/build.shiba\").is_ok());\n}}\n"
        );
        let dir = tree(&[
            ("rs/Cargo.toml", &app),
            ("rs/src/main.rs", &main),
            (
                &format!("rs/{made}/Cargo.toml"),
                "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                &format!("rs/{made}/src/lib.rs"),
                "pub fn one() -> i64 { 1 }\n",
            ),
            (
                &format!("rs/{made}/build.shiba"),
                "fn main() {\n    panic(\"it ran\")\n}\n",
            ),
        ]);
        let (code, json, all) = shibac(dir.path(), &["import", "rs", "out", "--json"]);
        assert_eq!(code, 0, "{all}");
        assert_eq!(json["data"]["errors"], 0, "{all}");
        let port = fs::read_to_string(dir.path().join("out/PORT.md")).expect("read");
        assert!(!port.contains("it ran"), "{port}");
        let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
        assert_eq!(code, 0, "{all}");
        assert!(all.starts_with("1\n"), "{all}");
    }
}

/// The app's copied files are in another spelling of the package's directory.
#[test]
fn import_keeps_the_converted_file_under_another_spelling() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nb = { path = \"stra\u{df}e\" }\n",
        ),
        (
            "rs/src/main.rs",
            "fn main() {\n    println!(\"{}{}\", b::one(), include_str!(\"../STRASSE/data.txt\"));\n    println!(\"{}\", include_str!(\"../STRASSE/src/lib.shiba\").len());\n}\n",
        ),
        (
            "rs/stra\u{df}e/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "rs/stra\u{df}e/src/lib.rs",
            "pub fn one() -> String { format!(\"1{}\", include_str!(\"../data.txt\")) }\n",
        ),
        ("rs/stra\u{df}e/src/lib.shiba", "pub fn one() -> i64 { 99 }\n"),
        ("rs/stra\u{df}e/data.txt", "x"),
        // Elsewhere the file system has two directories.
        ("rs/STRASSE/src/lib.shiba", "pub fn one() -> i64 { 99 }\n"),
        ("rs/STRASSE/data.txt", "x"),
    ]);
    let (code, _, all) = shibac(dir.path(), &["import", "rs", "out"]);
    assert_eq!(code, 0, "{all}");
    let port = fs::read_to_string(dir.path().join("out/PORT.md")).expect("read");
    assert!(!port.contains("data.txt` was not copied"), "{port}");
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("1xx\n"), "{all}");
}

#[test]
fn import_copies_a_directory_with_the_name_of_a_build_script() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "rs/src/main.rs",
            "fn main() {\n    println!(\"{}\", include_str!(\"../build.shiba/data.txt\"));\n}\n",
        ),
        ("rs/build.shiba/data.txt", "hi"),
    ]);
    let (code, _, all) = shibac(dir.path(), &["import", "rs", "out"]);
    assert_eq!(code, 0, "{all}");
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("hi\n"), "{all}");
}

#[test]
fn import_sees_the_names_a_used_package_needs() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"util\", \"other\"]\n",
        ),
        (
            "rs/app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n\
             util = { path = \"../util\" }\nutil_lib = { path = \"../other\" }\nfar = { path = \"../../x/far\" }\n",
        ),
        (
            "rs/app/src/main.rs",
            "use util::one;\nfn main() {\n    println!(\"{} {} {} {}\", one(), util::one(), util_lib::five(), far::two());\n}\n",
        ),
        (
            "rs/util/Cargo.toml",
            "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("rs/util/src/lib.rs", "pub fn one() -> i64 { 1 }\n"),
        (
            "rs/other/Cargo.toml",
            "[package]\nname = \"util_lib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("rs/other/src/lib.rs", "pub fn five() -> i64 { 5 }\n"),
        (
            "x/far/shiba.toml",
            "[package]\nname = \"far\"\nversion = \"0.1.0\"\nedition = \"2026\"\n[dependencies]\n\
             util = { path = \"../util\" }\n",
        ),
        (
            "x/far/src/lib.shiba",
            "pub fn two() -> i64 {\n    util::two()\n}\n",
        ),
        (
            "x/util/shiba.toml",
            "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2026\"\n",
        ),
        ("x/util/src/lib.shiba", "pub fn two() -> i64 {\n    2\n}\n"),
    ]);
    let args = ["import", "rs", "out", "--with", "x", "--json"];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{all}");
    let (code, _, all) = shibac(&dir.path().join("out/app"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("1 1 5 2\n"), "{all}");
    // All of the crate itself, and of one with no such name: still the crate.
    let main = "use util::*;\nuse util_lib::*;\nfn main() {\n    println!(\"{} {} {}\", one(), util::one(), five());\n}\n";
    fs::write(dir.path().join("rs/app/src/main.rs"), main).expect("write");
    let args = ["import", "rs", "all", "--with", "x", "--json"];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{all}");
    let (code, _, all) = shibac(&dir.path().join("all/app"), &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("1 1 5\n"), "{all}");
    // A module of a third crate that the second passes on, by way of a file elsewhere too.
    fs::create_dir_all(dir.path().join("rs/third")).expect("create");
    let module = "pub mod util {\n    pub fn one() -> i64 { 77 }\n}\n";
    fs::write(dir.path().join("rs/third/kept.rs"), module).expect("write");
    let main = "use util_lib::third::*;\nfn main() {\n    println!(\"{}\", util::one());\n}\n";
    fs::write(dir.path().join("rs/app/src/main.rs"), main).expect("write");
    for (out, lib) in [
        ("passed", "pub use third;\n"),
        ("alias", "pub use third as t;\n"),
        (
            "outside",
            "#[path = \"../../third/kept.rs\"]\npub mod third;\n",
        ),
        ("nested", "pub mod a {\n    pub use third::*;\n}\n"),
    ] {
        fs::write(dir.path().join("rs/other/src/lib.rs"), lib).expect("write");
        let args = ["import", "rs", out, "--with", "x", "--json"];
        let (code, _, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{all}");
        let port = fs::read_to_string(dir.path().join(out).join("PORT.md")).expect("read");
        assert!(port.contains("would both be mounted"), "{out}: {port}");
    }
    // The same by a name that the second has for the third, and from files that it has in
    // other places.
    let other = dir.path().join("rs/other");
    fs::create_dir_all(other.join("src/target")).expect("create");
    let manifest = "[package]\nname = \"util_lib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    for (out, from, more, lib) in [
        ("self", "", "", "use third as t;\npub use self::t::*;\n"),
        ("crate", "", "", "use third;\npub use crate::third::*;\n"),
        (
            "super",
            "::a",
            "",
            "use third as t;\npub mod a {\n    pub use super::t::*;\n}\n",
        ),
        (
            "extern",
            "",
            "",
            "extern crate third as t;\npub use self::t::*;\n",
        ),
        (
            "again",
            "",
            "",
            "use third as t;\nuse self::t as u;\npub use self::u::*;\n",
        ),
        ("target", "::target", "", "pub mod target;\n"),
        ("elsewhere", "", "[lib]\npath = \"../third/kept.rs\"\n", ""),
        (
            "spaced",
            "::m",
            "",
            "#[ path = \"../../third/kept.rs\"]\npub mod m;\n",
        ),
    ] {
        let module = if out == "target" { module } else { "" };
        let main = format!(
            "use util_lib{from}::*;\nfn main() {{\n    println!(\"{{}}\", util::one());\n}}\n"
        );
        for (path, text) in [
            ("src/target/mod.rs", module),
            ("Cargo.toml", &format!("{manifest}{more}")),
            ("src/lib.rs", lib),
            ("../app/src/main.rs", &main),
        ] {
            fs::write(other.join(path), text).expect("write");
        }
        let args = ["import", "rs", out, "--with", "x", "--json"];
        let (code, _, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{all}");
        let port = fs::read_to_string(dir.path().join(out).join("PORT.md")).expect("read");
        assert!(port.contains("would both be mounted"), "{out}: {port}");
    }
    fs::write(other.join("Cargo.toml"), manifest).expect("write");
    // Neither a pipe nor a link is read.
    #[cfg(unix)]
    {
        fs::write(
            dir.path().join("rs/other/src/lib.rs"),
            "pub fn five() -> i64 { 5 }\n",
        )
        .expect("write");
        let pipe = dir.path().join("rs/other/pipe.rs");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.expect("mkfifo").success());
        let args = ["import", "rs", "pipe", "--with", "x", "--json"];
        let (code, _, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{all}");
        fs::remove_file(&pipe).expect("remove");
    }
    // A module that may be meant instead: nothing is renamed.
    fs::write(
        dir.path().join("rs/other/src/lib.rs"),
        "pub mod util {\n    pub fn one() -> i64 { 77 }\n}\n",
    )
    .expect("write");
    let call = "    pub fn h() -> i64 { util::one() }\n}\nfn main() {\n    println!(\"{} {}\", a::h(), util::one());\n}\n";
    for (out, module) in [
        (
            "two",
            "    pub mod util {\n        pub fn one() -> i64 { 77 }\n    }\n",
        ),
        ("three", "    use util_lib::*;\n"),
        ("four", "    use util_lib as pb;\n    use pb::*;\n"),
    ] {
        let main = format!("mod a {{\n{module}{call}");
        fs::write(dir.path().join("rs/app/src/main.rs"), main).expect("write");
        let args = ["import", "rs", out, "--with", "x", "--json"];
        let (code, _, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{all}");
        let new = dir.path().join(out);
        let text = fs::read_to_string(new.join("app/src/main.shiba")).expect("read");
        assert!(text.contains(", util::one()"), "{text}");
        let port = fs::read_to_string(new.join("PORT.md")).expect("read");
        assert!(port.contains("would both be mounted"), "{port}");
    }
}

/// What a used package needs is not read outside the directories that were named.
#[test]
fn import_follows_a_used_package_only_where_it_may() {
    let package = |name: &str, dep: &str| {
        let dep = match dep {
            "" => String::new(),
            dep => format!("[dependencies]\n{dep} = {{ path = \"../{dep}\" }}\n"),
        };
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2026\"\n{dep}")
    };
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"deep\"]\n",
        ),
        (
            "rs/app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n\
             deep = { path = \"../deep\" }\nfar = { path = \"../../x/far\" }\n",
        ),
        ("rs/app/src/main.rs", "fn main() {}\n"),
        (
            "rs/deep/Cargo.toml",
            "[package]\nname = \"deep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("rs/deep/src/lib.rs", "pub fn one() -> i64 { 1 }\n"),
        ("x/far/shiba.toml", &package("far", "util")),
        ("x/far/src/lib.shiba", "pub fn two() -> i64 {\n    2\n}\n"),
        ("x/util/shiba.toml", &package("util", "deep")),
        ("x/util/src/lib.shiba", "pub fn two() -> i64 {\n    2\n}\n"),
        ("x/deep/shiba.toml", &package("deep", "")),
        ("x/deep/src/lib.shiba", "pub fn two() -> i64 {\n    2\n}\n"),
    ]);
    let key = |with: &str| {
        let out = format!("out-{}", with.replace('/', "-"));
        let args = ["import", "rs", &out, "--with", with, "--no-check", "--json"];
        let (code, _, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{all}");
        let text = fs::read_to_string(dir.path().join(out).join("app/shiba.toml")).expect("read");
        text.contains("deep_lib = ")
    };
    assert!(key("x"));
    assert!(!key("x/far"));
}

/// The script of a package that was there before is not run unasked.
#[test]
fn import_runs_no_script_of_a_package_it_uses() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n\
             far = { path = \"../far\" }\n",
        ),
        (
            "rs/src/main.rs",
            "fn main() {\n    println!(\"{}\", far::one());\n}\n",
        ),
        (
            "far/shiba.toml",
            "[package]\nname = \"far\"\nversion = \"0.1.0\"\nedition = \"2026\"\n",
        ),
        ("far/src/lib.shiba", "pub fn one() -> i64 {\n    1\n}\n"),
        (
            "far/build.shiba",
            "fn main() {\n    panic!(\"it ran\");\n}\n",
        ),
    ]);
    let import = |out: &str, more: &[&str]| {
        let args = [&["import", "rs", out, "--with", "far", "--json"], more].concat();
        let (code, json, all) = shibac(dir.path(), &[&args, crate::build_script_flag()].concat());
        assert_eq!(code, 0, "{all}");
        assert!(json["ok"].as_bool().is_some(), "{all}");
        fs::read_to_string(dir.path().join(out).join("PORT.md")).expect("read")
    };
    for (out, more) in [("a", &[][..]), ("b", &["--no-fix"])] {
        let port = import(out, more);
        assert!(!port.contains("it ran"), "{port}");
        assert!(
            port.contains("did not run the `build.shiba` of `far`"),
            "{port}"
        );
    }
    let port = import("c", &["--run-macros"]);
    // What it printed is not repeated.
    let why = "the 'build.shiba' in 'far' failed (";
    assert!(port.contains(why) && !port.contains("it ran"), "{port}");
    let (code, _, all) = shibac(
        &dir.path().join("a"),
        &[&["check"], crate::build_script_flag()].concat(),
    );
    assert!(code != 0 && all.contains("it ran"), "{all}");
}

/// Import with `--run-tests`: the data, `PORT.md`, and all that was printed. The source
/// must not change.
fn compare(dir: &TempDir, more: &[&str], env: &[(&str, &str)]) -> (Value, String, String) {
    let before = contents(&dir.path().join("rs"));
    let args = [
        &["import", "rs", "out", "--no-fix", "--run-tests", "--json"],
        more,
    ]
    .concat();
    let output = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(args)
        .envs(env.iter().copied())
        .output()
        .expect("run shibac");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let all = format!("{text}{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.status.code(), Some(0), "{all}");
    assert_eq!(before, contents(&dir.path().join("rs")), "the source moved");
    let json: Value = serde_json::from_str(text.trim()).expect("JSON");
    let port = fs::read_to_string(dir.path().join("out/PORT.md")).expect("read");
    (json["data"]["tests"].clone(), port, all)
}

/// The numbers of `compared`, `same`, `differ`, `both_fail` and `ignored`.
fn counts(tests: &Value) -> [u64; 5] {
    ["compared", "same", "differ", "both_fail", "ignored"]
        .map(|key| tests[key].as_u64().unwrap_or(u64::MAX))
}

#[test]
fn import_runs_the_tests_of_a_workspace_on_both_sides() {
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[workspace]\nmembers = [\"one\", \"two\"]\nresolver = \"2\"\n",
        ),
        (
            "rs/one/Cargo.toml",
            "[package]\nname = \"one\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [features]\ndefault = [\"more\"]\nmore = []\nrest = []\n",
        ),
        (
            "rs/one/src/lib.rs",
            "mod deep;\n\npub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\n#[cfg(test)]\n\
             mod tests {\n    use super::*;\n\n    #[test]\n    fn adds() {\n        \
             assert_eq!(add(1, 2), 3);\n    }\n\n    #[cfg(feature = \"more\")]\n    #[test]\n    \
             fn more() {}\n\n    #[cfg(feature = \"rest\")]\n    #[test]\n    fn rest() {}\n}\n",
        ),
        (
            "rs/one/src/deep.rs",
            "#[test]\nfn here() {\n    std::fs::write(\"left.txt\", \"x\").unwrap();\n}\n",
        ),
        (
            "rs/one/tests/api.rs",
            "mod common;\n\n#[test]\nfn adds() {\n    assert_eq!(one::add(2, 2), \
             common::four());\n}\n",
        ),
        (
            "rs/one/tests/common/mod.rs",
            "pub fn four() -> i32 {\n    4\n}\n",
        ),
        (
            "rs/two/Cargo.toml",
            "[package]\nname = \"two\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [dependencies]\none = { path = \"../one\" }\n",
        ),
        (
            "rs/two/src/main.rs",
            "fn main() {\n    println!(\"{}\", one::add(1, 1));\n}\n\n#[test]\nfn runs() {\n    \
             assert_eq!(one::add(1, 1), 2);\n}\n",
        ),
    ]);
    let (tests, port, all) = compare(&dir, &[], &[]);
    assert_eq!(counts(&tests), [5, 5, 0, 0, 0], "{all}");
    assert_eq!(tests["only_shiba"], 0, "{all}");
    assert!(
        port.contains("5 tests compared: 5 pass in both, 0 only in Rust"),
        "{port}"
    );
    assert!(!port.contains("--run-tests"), "{port}");
}

#[test]
fn import_lists_the_tests_that_differ() {
    // The importer does not follow the integer out of the closure, so it is an `i64`.
    let source = r#"
#[cfg(test)]
mod tests {
    #[test]
    fn same() {}

    #[test]
    fn differs() {
        let big = (|| 1 << 31)();
        assert!(big < 0, "a `b`\u{1b}[31m | c\nsecond");
    }

    #[test]
    #[ignore]
    fn later() {
        panic!("not run");
    }

    #[test]
    fn wrong() {
        assert_eq!(1 + 1, 3);
    }

    #[test]
    fn hangs() {
        let big = (|| 1 << 31)();
        if big > 0 {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }

    #[test]
    fn hangs_in_both() {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}
"#;
    let dir = tree(&[APP, ("rs/src/lib.rs", source)]);
    let (tests, port, all) = compare(&dir, &[], &[("SHIBA_TEST_TIMEOUT_SECS", "5")]);
    assert_eq!(counts(&tests), [6, 1, 2, 2, 1], "{all}");
    let kinds: Vec<_> = (tests["differences"].as_array().expect("differences").iter())
        .map(|one| (one["rust"].as_str(), one["kind"].as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            (Some("tests::differs"), Some("fails")),
            (Some("tests::hangs"), Some("times out"))
        ],
        "{all}"
    );
    let line = port.lines().find(|line| line.contains("tests::differs"));
    let line = line.unwrap_or_else(|| panic!("{port}"));
    assert!(line.contains("fails, `src/lib.shiba:"), "{line}");
    assert!(
        line.contains("a 'b'[31m | c") && !line.contains("second"),
        "{line}"
    );
    assert!(!port.contains('\u{1b}'), "{port}");
    let both = "`tests::wrong` fails in both, in shiba with `assert_eq: left=2 right=3";
    assert!(port.contains(both), "{port}");
}

/// Each run of the test finds what the one before left.
#[test]
fn import_runs_a_failed_test_again_alone() {
    let source = r#"
#[test]
fn second_time() {
    let big = (|| 1 << 31)();
    let side = if big < 0 { "rs" } else { "shiba" };
    let mark = format!("{}/{side}", std::env::var("MARK_DIR").unwrap());
    let before = std::path::Path::new(&mark).exists();
    std::fs::write(&mark, "x").unwrap();
    assert!(before);
}
"#;
    let dir = tree(&[APP, ("rs/src/lib.rs", source), ("marks/x", "")]);
    let marks = dir.path().join("marks");
    let marks = marks.to_str().expect("UTF-8");
    let (tests, port, all) = compare(&dir, &[], &[("MARK_DIR", marks)]);
    assert_eq!(counts(&tests), [1, 1, 0, 0, 0], "{all}");
    assert!(port.contains("`app`: `second_time` passes alone"), "{port}");
}

/// A test may start its own program again by name: a panic there exits with 101.
/// `shibac test` runs in another folder, so relative places are made absolute.
#[test]
fn import_compares_a_test_that_starts_itself_again() {
    let source = r#"
#[cfg(test)]
mod tests {
    #[test]
    fn inner() {
        if std::env::var("INNER").is_ok() {
            panic!("inner");
        }
    }

    #[test]
    fn outer() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["tests::inner", "--exact"])
            .env("INNER", "1")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(101));
    }
}
"#;
    let dir = tree(&[APP, ("rs/src/lib.rs", source)]);
    let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    crate::cli::copy_tree(&std, &dir.path().join("std"));
    let more = ["--std-path", "std"];
    let (tests, port, all) = compare(&dir, &more, &[("SHIBA_HOME", "home")]);
    assert_eq!(counts(&tests), [2, 2, 0, 0, 0], "{all}{port}");
    assert!(!dir.path().join("out/home").exists(), "{all}");
}

/// What cannot be compared is a line, and the import still succeeds.
#[test]
fn import_says_why_the_tests_were_not_run() {
    let test = "#[test]\nfn one() {}\n";
    let broken = "#[cfg(not(any()))]\nconst _: () = assert!(!cfg!(test));\n#[test]\nfn one() {}\n";
    let errors = "pub fn f() -> u8 {\n    nowhere::f()\n}\n#[test]\nfn one() {}\n";
    for (source, path, why) in [
        (test, Some(""), "`cargo` is not installed"),
        (
            broken,
            None,
            "The Rust tests of `app` were not run: cargo failed (exit",
        ),
        (errors, None, "`app` has errors: its tests were not run (1)"),
    ] {
        let dir = tree(&[APP, ("rs/src/lib.rs", source)]);
        let env: Vec<_> = path.map(|path| ("PATH", path)).into_iter().collect();
        let (tests, port, all) = compare(&dir, &[], &env);
        assert_eq!(tests["compared"], 0, "{all}");
        assert!(port.contains(why), "{why}: {port}");
        assert!(port.contains("- no test was compared."), "{port}");
        assert!(!port.contains("0 pass in both"), "{port}");
    }
    let dir = tree(&[APP, ("rs/src/lib.rs", test)]);
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "out", "--json"]);
    assert!(code == 0 && json["data"]["tests"].is_null(), "{all}");
    let port = fs::read_to_string(dir.path().join("out/PORT.md")).expect("read");
    assert!(port.contains("--run-tests"), "{port}");
}

/// A library with programs, a crate outside the project, and a test whose
/// child process hangs.
#[test]
fn import_finds_each_test_where_it_went() {
    // Of this run: another may be beside it.
    let nap = format!("86.{}", std::process::id());
    let inner =
        "#[test]\nfn deep() {\n    let big = (|| 1 << 31)();\n    assert!(big < 0);\n}\n\n#[test]\n\
             fn child() {\n    std::process::Command::new(\"sleep\").arg(\"NAP\").status()\
             .unwrap();\n}\n"
            .replace("NAP", &nap);
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [dependencies]\nfar = { path = \"../x/far\" }\n",
        ),
        (
            "rs/src/lib.rs",
            "#[cfg(not(windows))]\nmod inner;\n\npub fn seven() -> i32 {\n    far::seven()\n}\n",
        ),
        ("rs/src/inner.rs", &inner),
        (
            "rs/src/main.rs",
            "mod part;\n\nfn main() {}\n\n#[test]\nfn in_main() {}\n",
        ),
        ("rs/src/part.rs", "#[test]\nfn in_part() {}\n"),
        (
            "rs/src/bin/my-tool.rs",
            "fn main() {}\n\n#[test]\nfn in_tool() {}\n",
        ),
        (
            "rs/tests/api.rs",
            "#[test]\nfn seven() {\n    assert_eq!(app::seven(), 7);\n}\n",
        ),
        (
            "x/far/Cargo.toml",
            "[package]\nname = \"far\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "x/far/src/lib.rs",
            "pub fn seven() -> i32 {\n    7\n}\n\n#[test]\nfn one() {}\n",
        ),
    ]);
    let env = [("SHIBA_TEST_TIMEOUT_SECS", "5")];
    let (tests, port, all) = compare(&dir, &["--with", "x"], &env);
    if cfg!(windows) {
        assert_eq!(counts(&tests), [4, 4, 0, 0, 0], "{all}");
        return;
    }
    assert_eq!(counts(&tests), [6, 4, 1, 1, 0], "{all}");
    let differs = &tests["differences"][0];
    assert_eq!(differs["shiba"], "app::inner::deep", "{all}");
    assert_eq!(differs["file"], "app/src/lib.shiba", "{all}");
    assert!(port.contains("`far` is not of the project"), "{port}");
    let left = std::process::Command::new("pgrep")
        .args(["-f", &format!("sleep {nap}")])
        .output()
        .expect("run pgrep");
    assert!(left.stdout.is_empty(), "a child still runs");
}

/// `rs` with this library, and more files.
fn library(text: &str, more: &[(&str, &str)]) -> TempDir {
    tree(&[&[APP, ("rs/src/lib.rs", text)], more].concat())
}

/// The kind of each difference by its Rust name.
fn differences(tests: &Value) -> Vec<(&str, &str)> {
    let all = tests["differences"].as_array().expect("differences").iter();
    all.map(|one| {
        let text = |key: &str| one[key].as_str().expect("text");
        (text("rust"), text("kind"))
    })
    .collect()
}

#[test]
fn import_tells_apart_tests_with_like_names() {
    let dir = library(
        "mod app;\nmod r#match;\n\n#[test]\nfn x() {\n    let big = (|| 1 << 31)();\n    \
         assert!(big < 0);\n}\n",
        &[
            ("rs/src/app.rs", "#[test]\nfn x() {}\n"),
            (
                "rs/src/match.rs",
                "#[test]\nfn r#type() {\n    let big = (|| 1 << 31)();\n    assert!(big < 0);\n}\n\n\
                 #[test]\nfn type_() {}\n",
            ),
        ],
    );
    let (tests, _, all) = compare(&dir, &[], &[]);
    assert_eq!(counts(&tests), [4, 2, 2, 0, 0], "{all}");
    let mut found = differences(&tests);
    found.sort_unstable();
    assert_eq!(
        found,
        [("r#match::r#type", "fails"), ("x", "fails")],
        "{all}"
    );
}

/// `cargo test` in the root would run the tests of `default-members`.
#[test]
fn import_runs_the_tests_of_a_root_beside_its_default_members() {
    let test =
        "#[test]\nfn here() {\n    assert!(std::path::Path::new(\"NAME.txt\").exists());\n}\n";
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [workspace]\nmembers = [\"m\"]\ndefault-members = [\"m\"]\n",
        ),
        ("rs/src/lib.rs", &test.replace("NAME", "./app")),
        ("rs/app.txt", ""),
        (
            "rs/m/Cargo.toml",
            "[package]\nname = \"m\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("rs/m/src/lib.rs", &test.replace("NAME", "./m")),
        ("rs/m/m.txt", ""),
    ]);
    let (tests, _, all) = compare(&dir, &[], &[]);
    assert_eq!(tests["compared"], 2, "{all}");
    assert_eq!(tests["both_fail"], 0, "{all}");
    assert_eq!(tests["only_rust_fails"], 0, "{all}");
}

/// The second run finds what the first left, so it may not take back a pass.
#[test]
fn import_keeps_a_difference_that_a_second_run_would_hide() {
    let dir = library(
        "#[test]\nfn once() {\n    std::fs::create_dir(\"made\").unwrap();\n    \
         let big = (|| 1 << 31)();\n    assert!(big < 0, \"differs\");\n}\n",
        &[],
    );
    let (tests, port, all) = compare(&dir, &[], &[]);
    assert_eq!(counts(&tests), [1, 0, 1, 0, 0], "{all}");
    assert!(port.contains("`differs at "), "{port}");
}

/// Cargo's variables, those of a configuration above the project, and `OUT_DIR`; a build
/// script of an outside crate writes into a copy.
#[test]
fn import_gives_the_tests_what_cargo_gives_them() {
    let dir = tree(&[
        (
            "up/rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"1.2.3\"\nedition = \"2021\"\n\
             [dependencies]\nfar = { path = \"../x/far\" }\n",
        ),
        (
            "up/rs/build.rs",
            "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
             std::fs::write(out + \"/made.txt\", \"made\").unwrap();\n}\n",
        ),
        (
            "up/rs/src/lib.rs",
            "pub use far::one;\n\n#[test]\nfn version() {\n    \
             assert_eq!(std::env::var(\"CARGO_PKG_VERSION\").unwrap(), \"1.2.3\");\n    \
             assert_eq!(std::env::var(\"CARGO_PKG_NAME\").unwrap(), \"app\");\n}\n\n\
             #[test]\nfn configured() {\n    \
             assert_eq!(std::env::var(\"FROM_ABOVE\").unwrap(), \"yes\");\n    \
             let file = std::env::var(\"FILE_ABOVE\").unwrap();\n    \
             assert_eq!(std::fs::read_to_string(file).unwrap(), \"above\");\n}\n\n\
             #[test]\nfn built() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
             let text = std::fs::read_to_string(format!(\"{out}/made.txt\")).unwrap();\n    \
             assert_eq!(text, \"made\");\n}\n",
        ),
        (
            ".cargo/config.toml",
            "[env]\nFROM_ABOVE = \"yes\"\nFILE_ABOVE = { value = \"above.txt\", relative = true }\n",
        ),
        ("above.txt", "above"),
        (
            "up/x/far/Cargo.toml",
            "[package]\nname = \"far\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "up/x/far/build.rs",
            "fn main() {\n    std::fs::write(\"written.txt\", \"x\").unwrap();\n}\n",
        ),
        ("up/x/far/src/lib.rs", "pub fn one() -> i32 {\n    1\n}\n"),
    ]);
    let before = contents(&dir.path().join("up"));
    let args = [
        "import",
        "up/rs",
        "out",
        "--with",
        "up/x",
        "--run-tests",
        "--json",
    ];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let tests = &json["data"]["tests"];
    // `shibac test` alone does not set them.
    assert_eq!(counts(tests), [3, 0, 3, 0, 0], "{all}");
    let mut needs: Vec<String> = (tests["differences"].as_array().expect("differences").iter())
        .map(|one| {
            assert_eq!(one["kind"], "needs variables", "{all}");
            format!("{}: {}", one["rust"], one["variables"])
        })
        .collect();
    needs.sort();
    assert_eq!(
        needs,
        [
            r#""built": ["OUT_DIR"]"#,
            r#""configured": ["FILE_ABOVE","FROM_ABOVE"]"#,
            r#""version": ["CARGO_PKG_NAME","CARGO_PKG_VERSION"]"#,
        ]
    );
    let port = fs::read_to_string(dir.path().join("out/PORT.md")).expect("read");
    assert!(port.contains("`built` fails in `shibac test`"), "{port}");
    assert!(
        port.contains("it needs `OUT_DIR`, which cargo sets"),
        "{port}"
    );
    assert_eq!(before, contents(&dir.path().join("up")), "the source moved");
}

/// A test that leaves a process, one that leaves a read-only directory, one that prints a
/// lot, and a test program without libtest.
#[cfg(unix)]
#[test]
fn import_clears_up_after_the_tests() {
    let nap = format!("97.{}", std::process::id());
    let text = "#[test]\nfn leaves() {\n    \
         std::process::Command::new(\"sleep\").arg(\"NAP\").spawn().unwrap();\n}\n\n\
         #[test]\nfn locks() {\n    use std::os::unix::fs::PermissionsExt;\n    \
         std::fs::create_dir(\"locked\").unwrap();\n    \
         std::fs::write(\"locked/file\", \"x\").unwrap();\n    \
         std::fs::set_permissions(\"locked\", std::fs::Permissions::from_mode(0o500)).unwrap();\n}\n\n\
         #[test]\nfn talks() {\n    print!(\"no newline\");\n}\n";
    let dir = library(
        &text.replace("NAP", &nap),
        &[
            (
                "rs/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                 [[test]]\nname = \"own\"\nharness = false\n",
            ),
            (
                "rs/tests/own.rs",
                "fn main() {\n    std::fs::write(\"ran.txt\", \"x\").unwrap();\n}\n",
            ),
            ("tmp/x", ""),
        ],
    );
    let tmp = dir.path().join("tmp");
    let start = std::time::Instant::now();
    let env = [("TMPDIR", tmp.to_str().expect("UTF-8"))];
    let (tests, port, all) = compare(&dir, &[], &env);
    assert!(start.elapsed().as_secs() < 80, "it waited for the child");
    assert_eq!(counts(&tests), [3, 3, 0, 0, 0], "{all}");
    let own = "`tests/own.rs` has a harness of its own";
    assert!(port.contains(own), "{port}");
    assert!(tests["notes"].to_string().contains(own), "{all}");
    assert_eq!(running(&nap), "");
    assert_eq!(kept(&tmp), Vec::<String>::new());
    // The one in the new project is the user's.
    let locked = dir.path().join("out/locked");
    let open = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    fs::set_permissions(locked, open).expect("chmod");
}

/// The processes whose command line has `text`.
#[cfg(unix)]
fn running(text: &str) -> String {
    let found = std::process::Command::new("pgrep")
        .args(["-fl", text])
        .output()
        .expect("run pgrep");
    String::from_utf8_lossy(&found.stdout).into_owned()
}

/// What `--run-tests` left in the directory for temporary files.
#[cfg(unix)]
fn kept(tmp: &Path) -> Vec<String> {
    let mut names = names(tmp);
    names.retain(|name| name.starts_with("shibac-tests-"));
    names
}

#[cfg(unix)]
fn names(dir: &Path) -> Vec<String> {
    let names = fs::read_dir(dir).expect("read_dir");
    let names = names.map(|entry| entry.expect("entry").file_name());
    names
        .map(|name| name.to_string_lossy().into_owned())
        .collect()
}

#[cfg(unix)]
#[test]
fn import_ends_its_tests_on_a_signal() {
    // In Rust and in shiba.
    for (at, (side, sign, signal)) in [
        ("rust", "<", libc::SIGTERM),
        ("shiba", ">", libc::SIGTERM),
        ("rust", "<", libc::SIGQUIT),
        ("shiba", ">", libc::SIGKILL),
    ]
    .into_iter()
    .enumerate()
    {
        let nap = format!("98.{}{at}", std::process::id());
        let text = format!(
            "#[test]\nfn hangs() {{\n    let big = (|| 1 << 31)();\n    if big {sign} 0 {{\n        \
             std::process::Command::new(\"sleep\").arg(\"{nap}\").status().unwrap();\n    }}\n}}\n"
        );
        let dir = library(&text, &[("tmp/x", "")]);
        let tmp = dir.path().join("tmp");
        let mut import = crate::shibac_cmd()
            .current_dir(dir.path())
            .args(["import", "rs", "out", "--no-fix", "--run-tests"])
            .env("TMPDIR", &tmp)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn");
        let start = std::time::Instant::now();
        while running(&format!("sleep {nap}")).is_empty() {
            assert!(start.elapsed().as_secs() < 300, "{side}: it never ran");
            assert!(
                import.try_wait().expect("wait").is_none(),
                "{side}: it ended"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // SAFETY: signals the process this test started.
        unsafe { libc::kill(import.id() as i32, signal) };
        // Another one does not stop the clean-up.
        std::thread::sleep(std::time::Duration::from_millis(20));
        // SAFETY: as above; it was not waited for.
        unsafe { libc::kill(import.id() as i32, signal) };
        let status = import.wait().expect("wait");
        let ended = std::os::unix::process::ExitStatusExt::signal(&status);
        assert_eq!(ended, Some(signal), "{side}");
        let start = std::time::Instant::now();
        while !running(&format!("sleep {nap}")).is_empty() {
            assert!(
                start.elapsed().as_secs() < 20,
                "{side}: the test still runs"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // After SIGKILL, it is the second process that does this.
        while signal == libc::SIGKILL && !kept(&tmp).is_empty() && start.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(kept(&tmp), Vec::<String>::new(), "{side}");
        assert!(dir.path().join("out/PORT.md").is_file(), "{side}");
    }
}

/// A stopped check leaves no folder, and a `PORT.md` that says what it does not know.
#[cfg(unix)]
#[test]
fn a_stopped_check_leaves_nothing_behind() {
    let body = "    let a = vec![1, 2].iter().map(|x| x + 1).max();\n".repeat(20);
    let many: String = (0..1500)
        .map(|at| format!("pub fn f{at}() {{\n{body}}}\n"))
        .collect();
    let dir = tree(&[APP, HELLO, ("rs/src/lib.rs", &many)]);
    let tmp = dir.path().join("tmp");
    fs::create_dir(&tmp).expect("mkdir");
    let mut import = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(["import", "rs", "out"])
        .env("TMPDIR", &tmp)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn");
    let port = dir.path().join("out/PORT.md");
    let start = std::time::Instant::now();
    while !port.is_file() {
        assert!(start.elapsed().as_secs() < 300, "it never got there");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Ctrl-Z, and on again.
    for signal in [libc::SIGTSTP, libc::SIGCONT, libc::SIGINT] {
        std::thread::sleep(std::time::Duration::from_millis(200));
        // SAFETY: signals the process this test started.
        unsafe { libc::kill(import.id() as i32, signal) };
    }
    let status = import.wait().expect("wait");
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    assert_eq!(signal, Some(libc::SIGINT));
    let left: Vec<_> = fs::read_dir(&tmp).expect("read_dir").collect();
    assert!(left.is_empty(), "{left:?}");
    let text = fs::read_to_string(&port).expect("PORT.md");
    assert!(text.contains("**This import was stopped"), "{text}");
}

/// Nor does an import that is stopped while it writes, or while it runs a macro.
#[cfg(unix)]
#[test]
fn a_stopped_import_leaves_nothing_behind() {
    let many: Vec<(String, String)> = (0..3000)
        .map(|at| (format!("rs/src/m{at}.rs"), "pub fn f() {}\n".to_string()))
        .collect();
    let mods: String = (0..3000).map(|at| format!("mod m{at};\n")).collect();
    let mut files: Vec<(&str, &str)> = vec![APP, HELLO, ("rs/src/lib.rs", &mods)];
    files.extend(many.iter().map(|(at, text)| (at.as_str(), text.as_str())));
    let is_stage = |name: &str| name.starts_with("out.import-");
    let writes = tree(&files);
    stopped(&writes, &["--no-check"], &|dir| {
        names(dir).iter().any(|name| is_stage(name))
    });

    let app = format!(
        "[workspace]\nmembers = [\"slow\"]\n{}[dependencies]\nslow = {{ path = \"slow\" }}\n",
        APP.1
    );
    let runs = tree(&[
        ("rs/Cargo.toml", &app),
        (
            "rs/src/main.rs",
            "#[derive(slow::Slow)]\nstruct A;\n\nfn main() {}\n",
        ),
        (
            "rs/slow/Cargo.toml",
            "[package]\nname = \"slow\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [lib]\nproc-macro = true\n",
        ),
        (
            "rs/slow/src/lib.rs",
            "use proc_macro::TokenStream;\n\n#[proc_macro_derive(Slow)]\n\
             pub fn slow(_: TokenStream) -> TokenStream {\n    \
             std::fs::write(std::env::var(\"RUNS\").unwrap(), \"\").unwrap();\n    \
             std::thread::sleep(std::time::Duration::from_secs(600));\n    TokenStream::new()\n}\n",
        ),
    ]);
    stopped(&runs, &["--no-check", "--run-macros"], &|dir| {
        dir.join("runs").is_file()
    });

    // A build script that cargo built, and a `build.shiba` in the check.
    let nap = "std::fs::write(format!(\"{}/runs\", std::env::var(\"OUT_DIR\").unwrap()), \"\")\
               .unwrap();\n    std::thread::sleep(std::time::Duration::from_secs(600));\n";
    let script = format!("fn main() {{\n    {nap}}}\n");
    let runs = tree(&[
        APP,
        ("rs/build.rs", &script),
        (
            "rs/src/main.rs",
            "include!(concat!(env!(\"OUT_DIR\"), \"/x.rs\"));\n\nfn main() {}\n",
        ),
    ]);
    stopped(&runs, &["--no-check", "--run-macros"], &|dir| {
        !started(dir).is_empty() && below(&dir.join("tmp"), "runs")
    });
    let app = format!("{}[dependencies]\nfar = {{ path = \"../far\" }}\n", APP.1);
    let runs = tree(&[
        ("rs/Cargo.toml", &app),
        HELLO,
        (
            "far/shiba.toml",
            "[package]\nname = \"far\"\nversion = \"0.1.0\"\nedition = \"2026\"\n",
        ),
        ("far/src/lib.shiba", "pub fn one() {}\n"),
        ("far/build.shiba", &script),
    ]);
    stopped(&runs, &["--run-macros", "--with", "far"], &|dir| {
        !started(dir).is_empty() && below(&dir.join("tmp"), "runs")
    });
}

/// What a build script starts gets an error if it asks for a password on the terminal.
#[cfg(unix)]
#[test]
fn an_import_in_a_terminal_ends_what_asks_there() {
    use std::io::Read as _;
    use std::os::fd::{FromRawFd as _, OwnedFd};
    use std::os::unix::process::CommandExt as _;

    let keys = tempfile::tempdir().expect("tempdir");
    let key = keys.path().join("key");
    let made = std::process::Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "a passphrase", "-f"])
        .arg(&key)
        .status();
    let Ok(made) = made else {
        eprintln!("skipped: there is no `ssh-keygen`");
        return;
    };
    assert!(made.success(), "{made}");
    let script = format!(
        "fn main() {{\n    let asked = std::process::Command::new(\"ssh-keygen\")\n        \
         .args([\"-y\", \"-f\", {key:?}]).status().unwrap();\n    \
         std::fs::write(std::env::var(\"OUT_DIR\").unwrap() + \"/x.rs\",\n        \
         format!(\"const SAID: bool = {{}};\", asked.success())).unwrap();\n}}\n"
    );
    let dir = tree(&[
        APP,
        ("rs/build.rs", &script),
        (
            "rs/src/main.rs",
            "include!(concat!(env!(\"OUT_DIR\"), \"/x.rs\"));\n\n\
             fn main() {\n    println!(\"{SAID}\");\n}\n",
        ),
    ]);
    let (mut own, mut other) = (0, 0);
    // SAFETY: both numbers are written to, and the rest may be null.
    let opened = unsafe {
        let null = std::ptr::null_mut();
        libc::openpty(&raw mut own, &raw mut other, null, null.cast(), null.cast())
    };
    assert_eq!(opened, 0, "{}", std::io::Error::last_os_error());
    // SAFETY: `openpty` made them, and nothing else owns them.
    let (own, other) = unsafe { (fs::File::from_raw_fd(own), OwnedFd::from_raw_fd(other)) };
    let copy = || other.try_clone().expect("clone");
    let mut command = crate::shibac_cmd();
    command
        .current_dir(dir.path())
        .args(["import", "rs", "out", "--run-macros"])
        .args(["--progress", "always"])
        .env_remove("SSH_ASKPASS")
        .env_remove("DISPLAY")
        .stdin(copy())
        .stdout(copy())
        .stderr(copy());
    // Its type differs by system.
    #[allow(clippy::cast_lossless)]
    // SAFETY: both calls are async-signal-safe. The terminal is that of the new session.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut import = command.spawn().expect("spawn");
    drop((command, other));
    // It ends with an error on Linux once nothing has the terminal.
    let said = std::thread::spawn(move || {
        let (mut own, mut all, mut part) = (own, Vec::new(), [0; 4096]);
        while let Ok(read @ 1..) = own.read(&mut part) {
            all.extend(&part[..read]);
        }
        String::from_utf8_lossy(&all).into_owned()
    });
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = import.try_wait().expect("wait") {
            break status;
        }
        if start.elapsed().as_secs() > 200 {
            let _ = import.kill();
            let _ = import.wait();
            panic!("it asks for ever: {}", said.join().expect("join"));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let said = said.join().expect("join");
    assert!(status.success(), "{status}: {said}");
    let text = fs::read_to_string(dir.path().join("out/src/main.shiba")).expect("main.shiba");
    assert!(text.contains("const SAID: bool = false"), "{text}{said}");
}

/// A shell that becomes the import leaves it its jobs: they go on.
#[cfg(unix)]
#[test]
fn a_stopped_import_leaves_the_jobs_of_the_shell() {
    let many: Vec<(String, String)> = (0..800)
        .map(|at| (format!("rs/src/m{at}.rs"), "pub fn f() {}\n".to_string()))
        .collect();
    let mods: String = (0..800).map(|at| format!("mod m{at};\n")).collect();
    let mut files: Vec<(&str, &str)> = vec![APP, HELLO, ("rs/src/lib.rs", &mods)];
    files.extend(many.iter().map(|(at, text)| (at.as_str(), text.as_str())));
    // `zsh` runs its last command in its own place.
    for (shell, exec) in [("sh", "exec "), ("zsh", "exec "), ("zsh", "")] {
        let has_shell = std::process::Command::new(shell).args(["-c", ":"]).output();
        if has_shell.is_err() {
            continue;
        }
        for args in [&["--no-check"][..], &[]] {
            let dir = tree(&files);
            let mut command = crate::shibac_cmd();
            let program = command.get_program().to_os_string();
            let envs: Vec<_> = command
                .get_envs()
                .filter_map(|(name, value)| Some((name.to_os_string(), value?.to_os_string())))
                .collect();
            command = std::process::Command::new(shell);
            let line = format!("sleep 312 & echo $! > job; {exec}\"$0\" import rs out \"$@\"");
            command.arg("-c").arg(line).arg(program).args(args);
            command.envs(envs);
            stopped_as(&mut command, &dir, args, &|dir| {
                let is_stage = |name: &String| name.starts_with("out.import-");
                match args {
                    [] => !names(&dir.join("tmp")).is_empty(),
                    _ => names(dir).iter().any(is_stage),
                }
            });
            let job = fs::read_to_string(dir.path().join("job")).expect("job");
            let state = std::process::Command::new("ps")
                .args(["-o", "stat=,command=", "-p", job.trim()])
                .output()
                .expect("ps");
            let state = String::from_utf8_lossy(&state.stdout).into_owned();
            let lives = state.contains("sleep 312") && !state.trim_start().starts_with('Z');
            assert!(lives, "{shell} {exec}{args:?}: {state}");
            // SAFETY: the job that this test started, which still is that one.
            unsafe { libc::kill(job.trim().parse().expect("number"), libc::SIGKILL) };
        }
    }
}

/// The processes whose command names the folder `tmp` of `dir`.
#[cfg(unix)]
fn started(dir: &Path) -> Vec<String> {
    let name = dir.file_name().expect("name").to_string_lossy();
    let part = format!("{name}/tmp/");
    let output = std::process::Command::new("ps")
        .args(["-Ao", "command="])
        .output()
        .expect("ps");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let lines = text.lines().filter(|line| line.contains(&part));
    lines.map(str::to_string).collect()
}

/// Whether a file `name` is anywhere below `dir`.
#[cfg(unix)]
fn below(dir: &Path, name: &str) -> bool {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries.into_iter().any(|entry| {
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        !is_dir && entry.file_name() == name || is_dir && below(&entry.path(), name)
    })
}

/// Stop the import of `dir` once `now`: it leaves no folder and no process.
#[cfg(unix)]
fn stopped(dir: &tempfile::TempDir, args: &[&str], now: &dyn Fn(&Path) -> bool) {
    let mut command = crate::shibac_cmd();
    command.args(["import", "rs", "out"]).args(args);
    stopped_as(&mut command, dir, args, now);
}

/// `command` is or becomes the import.
#[cfg(unix)]
fn stopped_as(
    command: &mut std::process::Command,
    dir: &tempfile::TempDir,
    args: &[&str],
    now: &dyn Fn(&Path) -> bool,
) {
    let tmp = dir.path().join("tmp");
    fs::create_dir(&tmp).expect("mkdir");
    let mut import = command
        .current_dir(dir.path())
        .env("TMPDIR", &tmp)
        .env("RUNS", dir.path().join("runs"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn");
    let start = std::time::Instant::now();
    while !now(dir.path()) {
        assert!(start.elapsed().as_secs() < 300, "it never got there");
        assert!(import.try_wait().expect("wait").is_none(), "it ended");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    // SAFETY: signals the process this test started.
    unsafe { libc::kill(import.id() as i32, libc::SIGINT) };
    let stop = std::time::Instant::now();
    let status = import.wait().expect("wait");
    assert!(stop.elapsed().as_secs() < 60, "{args:?}");
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    assert_eq!(signal, Some(libc::SIGINT), "{args:?}");
    let left: Vec<_> = fs::read_dir(&tmp).expect("read_dir").collect();
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(started(dir.path()), Vec::<String>::new());
    let left = names(dir.path());
    let known = ["rs", "tmp", "runs", "far", "job"];
    assert!(
        left.iter()
            .all(|name| known.contains(&name.as_str())
                || name == "out" && !args.contains(&"--no-check")),
        "{left:?}"
    );
}

/// The target that `rustc` builds for.
#[cfg(unix)]
fn host() -> String {
    let said = std::process::Command::new("rustc").arg("-vV").output();
    let said = String::from_utf8(said.expect("run rustc").stdout).expect("UTF-8");
    let host = said.lines().find_map(|line| line.strip_prefix("host: "));
    host.expect("host").to_string()
}

/// A runner of the project written as a string, and variables whose names start with `RUST`.
#[cfg(unix)]
#[test]
fn import_keeps_the_projects_runner_and_variables() {
    let host = host();
    let text = "#[test]\nfn both() {\n    \
         assert_eq!(std::env::var(\"FROM_RUNNER\").unwrap(), \"1\");\n    \
         assert_eq!(std::env::var(\"RUST_LOG_OF_APP\").unwrap(), \"debug\");\n}\n";
    let (line, list) = ("\"env FROM_RUNNER=1\"", "[\"env\", \"FROM_RUNNER=1\"]");
    // The last two are in cargo's own directory.
    for (runner, file) in [
        (line, "rs/.cargo/config.toml"),
        (list, "rs/.cargo/config.toml"),
        (line, "home/config.toml"),
        (list, "home/config.toml"),
    ] {
        let config =
            format!("[env]\nRUST_LOG_OF_APP = \"debug\"\n[target.{host}]\nrunner = {runner}\n");
        let dir = library(text, &[(file, &config), ("home/x", "")]);
        let home = dir.path().join("home");
        let env = [("CARGO_HOME", home.to_str().expect("UTF-8"))];
        let (tests, port, all) = compare(&dir, &[], &env);
        assert_eq!(counts(&tests), [1, 0, 1, 0, 0], "{all}");
        let differs = &tests["differences"][0];
        assert_eq!(differs["kind"], "needs variables", "{all}");
        let names = "it needs `FROM_RUNNER`, `RUST_LOG_OF_APP`, which cargo sets";
        assert!(port.contains(names), "{port}");
    }
}

/// Rust leaves out a test whose `required-features` are off; shiba runs it.
#[test]
fn import_names_the_failing_tests_that_only_shiba_runs() {
    let dir = library(
        "#[test]\nfn plain() {}\n",
        &[
            (
                "rs/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                 [features]\nextra = []\n\
                 [[test]]\nname = \"gated\"\nrequired-features = [\"extra\"]\n",
            ),
            (
                "rs/tests/gated.rs",
                "#[test]\nfn wrong() {\n    panic!(\"gated\");\n}\n\n#[test]\nfn right() {}\n",
            ),
        ],
    );
    let (tests, port, all) = compare(&dir, &[], &[]);
    assert_eq!(counts(&tests), [1, 1, 0, 0, 0], "{all}");
    assert_eq!(tests["only_shiba"], 2, "{all}");
    let failed = tests["only_shiba_failed"].as_array().expect("failed");
    assert_eq!(failed.len(), 1, "{all}");
    assert_eq!(failed[0]["shiba"], "app::gated_tests::wrong", "{all}");
    let line = "`app::gated_tests::wrong` fails, and Rust did not run it: `gated at ";
    assert!(port.contains(line), "{port}");
}

/// What a link out of the project leads to is copied, so nothing is written there.
#[cfg(unix)]
#[test]
fn import_writes_through_no_link() {
    use std::os::unix::fs::symlink;
    let config = format!("[target.{}]\nrunner = \"env A=1\"\n", host());
    let text = "#[test]\nfn writes() {\n    \
         assert_eq!(std::fs::read_to_string(\"data/file.txt\").unwrap(), \"data\");\n    \
         std::fs::write(\"data/file.txt\", \"new\").unwrap();\n    \
         std::fs::write(\"data/more.txt\", \"new\").unwrap();\n}\n";
    for whole in [false, true] {
        let dir = library(
            text,
            &[
                ("shared/config.toml", &config),
                ("data/file.txt", "data"),
                ("rs/x", ""),
            ],
        );
        let at = dir.path();
        if whole {
            symlink("../shared", at.join("rs/.cargo")).expect("link");
        } else {
            fs::create_dir(at.join("rs/.cargo")).expect("mkdir");
            symlink("../../shared/config.toml", at.join("rs/.cargo/config.toml")).expect("link");
        }
        symlink("../data", at.join("rs/data")).expect("link");
        // Leads back to where it is.
        symlink("..", at.join("data/up")).expect("link");
        let outside = || {
            ["shared/config.toml", "data/file.txt"]
                .map(|name| fs::read(at.join(name)).expect("read"))
        };
        let before = outside();
        let args = ["import", "rs", "out", "--no-fix", "--run-tests", "--json"];
        let (code, json, all) = shibac(at, &args);
        assert_eq!(code, 0, "{all}");
        let tests = &json["data"]["tests"];
        assert_eq!(tests["compared"], 1, "{all}");
        // Not `both_fail`: in the copy it finds the file.
        assert_eq!(tests["both_fail"], 0, "{all}");
        assert_eq!(before, outside(), "{whole}: {all}");
        assert!(!at.join("data/more.txt").exists(), "{whole}: {all}");
    }
}

/// Variables that the code does not read by a plain call, and the directory.
#[cfg(unix)]
#[test]
fn import_finds_each_use_of_cargos_variables() {
    let dir = library(
        "#[test]\nfn by_shell() {\n    \
         let done = std::process::Command::new(\"sh\").arg(\"-c\")\
         .arg(\"test \\\"$CARGO_PKG_VERSION\\\" = 0.1.0\").status().unwrap();\n    \
         assert!(done.success());\n}\n\n\
         #[test]\nfn by_name() {\n    \
         let mut all = [\"CARGO_PKG_VERSION\"].into_iter().map(std::env::var);\n    \
         assert_eq!(all.next().unwrap().unwrap(), \"0.1.0\");\n}\n\n\
         #[test]\nfn directory() {\n    let said = std::env::var(\"PWD\").unwrap();\n    \
         let said = std::path::Path::new(&said).canonicalize().unwrap();\n    \
         assert_eq!(said, std::env::current_dir().unwrap().canonicalize().unwrap());\n}\n",
        &[],
    );
    let (tests, port, all) = compare(&dir, &[], &[]);
    assert_eq!(counts(&tests), [3, 1, 2, 0, 0], "{all}");
    let mut found = differences(&tests);
    found.sort_unstable();
    let needs = "needs variables";
    assert_eq!(found, [("by_name", needs), ("by_shell", needs)], "{all}");
    let names = "it needs `CARGO_PKG_VERSION`, which cargo sets";
    assert_eq!(port.matches(names).count(), 2, "{port}");
}

/// The directory that the tests run in is open to no other user, whatever the umask is.
#[cfg(unix)]
#[test]
fn import_runs_its_tests_in_a_private_directory() {
    let text = "#[test]\nfn mode() {\n    \
         let done = std::process::Command::new(\"sh\").arg(\"-c\")\
         .arg(\"ls -ld ../.. >> \\\"$MODES\\\"\").status().unwrap();\n    \
         assert!(done.success());\n}\n";
    let dir = library(text, &[]);
    let modes = dir.path().join("modes");
    let own = crate::shibac_cmd();
    let output = std::process::Command::new("sh")
        .args(["-c", "umask 0; exec \"$0\" \"$@\""])
        .arg(own.get_program())
        .args(["import", "rs", "out", "--no-fix", "--run-tests", "--json"])
        .envs(
            own.get_envs()
                .filter_map(|(name, value)| Some((name, value?))),
        )
        .env("MODES", &modes)
        .current_dir(dir.path())
        .output()
        .expect("run sh");
    let all = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{all}");
    // Rust's test is the first.
    let modes = fs::read_to_string(&modes).expect("read");
    assert!(modes.starts_with("drwx------"), "{modes}{all}");
}

/// Tests that call git find no repository, by a `.git` file, a variable or a directory above.
#[cfg(unix)]
#[test]
fn import_hides_the_projects_repository_from_its_tests() {
    use std::os::unix::fs::symlink;
    let text = "#[test]\nfn no_repository() {\n    \
         let done = std::process::Command::new(\"sh\").arg(\"-c\")\
         .arg(\"for d in . linked $(test -e ../out || echo ../x); do (cd $d && git config --local hit.it yes); done; \
         ! git rev-parse --git-dir\").status().unwrap();\n    \
         assert!(done.success());\n}\n";
    let dir = library(
        text,
        &[
            ("rs/.git", "gitdir: ../.git\n"),
            ("work/.git", "gitdir: ../.git\n"),
            ("work/a.txt", ""),
            ("x/.git", "gitdir: ../.git\n"),
            ("x/far/Cargo.toml", FAR),
            ("x/far/src/lib.rs", ""),
            ("t/a.txt", ""),
        ],
    );
    let at = dir.path();
    let manifest = format!("{}[dependencies]\nfar = {{ path = \"../x/far\" }}\n", APP.1);
    fs::write(at.join("rs/Cargo.toml"), manifest).expect("write");
    let made = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(at)
        .status();
    assert!(made.expect("run git").success());
    symlink("../work", at.join("rs/linked")).expect("link");
    let before = fs::read(at.join(".git/config")).expect("read");
    let text = |name: &str| at.join(name).to_str().expect("UTF-8").to_string();
    let (repository, tree, temporary) = (text(".git"), text("rs"), text("t"));
    let env = [
        ("GIT_DIR", repository.as_str()),
        ("GIT_WORK_TREE", &tree),
        ("TMPDIR", &temporary),
    ];
    let (tests, _, all) = compare(&dir, &["--with", "x"], &env);
    assert_eq!(counts(&tests), [1, 1, 0, 0, 0], "{all}");
    let after = fs::read(at.join(".git/config")).expect("read");
    assert_eq!(before, after, "{all}");
}

#[cfg(unix)]
const FAR: &str = "[package]\nname = \"far\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

/// Links in directories of `--with` that lead to the project, one of them by another link,
/// and one such directory in another.
#[cfg(unix)]
#[test]
fn import_leads_links_back_to_the_copy() {
    use std::os::unix::fs::symlink;
    // From the new package `../x` is the original.
    let text = "#[test]\nfn writes() {\n    \
         if std::path::Path::new(\"../out\").exists() {\n        return;\n    }\n    \
         assert_eq!(std::fs::read_to_string(\"../x/plain/a.txt\").unwrap(), \"a\");\n    \
         for way in [\"../x/deep/back\", \"../x/up/rs\", \"../x/over/back\"] {\n        \
         std::fs::write(format!(\"{way}/file.txt\"), \"new\").unwrap();\n    }\n    \
         assert_eq!(std::fs::read_to_string(\"file.txt\").unwrap(), \"new\");\n}\n";
    let dir = library(
        text,
        &[
            ("rs/file.txt", "old"),
            ("x/deep/b.txt", "b"),
            ("x/plain/a.txt", "a"),
        ],
    );
    let at = dir.path();
    symlink("../../rs", at.join("x/deep/back")).expect("link");
    symlink("..", at.join("x/up")).expect("link");
    symlink("deep", at.join("x/over")).expect("link");
    // The project is as before: `compare` looks.
    let more = ["--with", "x/deep", "--with", "x", "--with", "x"];
    let (tests, _, all) = compare(&dir, &more, &[]);
    assert_eq!(counts(&tests), [1, 1, 0, 0, 0], "{all}");
}

/// A configuration that cannot be written, and the temporary directory in a linked one.
#[cfg(unix)]
#[test]
fn import_takes_a_read_only_configuration() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let config = format!("[target.{}]\nrunner = \"env FROM_RUNNER=1\"\n", host());
    let text = "#[test]\nfn both() {\n    \
         assert_eq!(std::env::var(\"FROM_RUNNER\").unwrap(), \"1\");\n    \
         assert_eq!(std::fs::read_to_string(\"data/a.txt\").unwrap(), \"a\");\n}\n";
    let more = [
        ("rs/.cargo/config.toml", config.as_str()),
        ("data/a.txt", "a"),
        ("data/t/b.txt", "b"),
    ];
    let dir = library(text, &more);
    let at = dir.path();
    let file = at.join("rs/.cargo/config.toml");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).expect("mode");
    symlink("../data", at.join("rs/data")).expect("link");
    let temporary = at.join("data/t");
    let env = [("TMPDIR", temporary.to_str().expect("UTF-8"))];
    let (tests, _, all) = compare(&dir, &[], &env);
    assert_eq!(tests["compared"], 1, "{all}");
    assert_eq!(tests["both_fail"], 0, "{all}");
}

/// A test that needs the repository fails in both, which may hide a difference.
#[test]
fn import_names_the_tests_that_fail_in_both() {
    let text = "#[test]\nfn head() {\n    \
         let done = std::process::Command::new(\"git\").args([\"rev-parse\", \"HEAD\"])\
         .output().unwrap();\n    \
         assert!(done.status.success(), \"no repository\");\n    \
         let big = (|| 1 << 31)();\n    assert!(big < 0);\n}\n";
    let dir = library(text, &[]);
    let git = |args: &[&str]| {
        let done = std::process::Command::new("git")
            .args(["-c", "user.name=a", "-c", "user.email=a@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", "maintenance.auto=false"])
            .args(args)
            .current_dir(dir.path().join("rs"))
            .status();
        assert!(done.expect("run git").success());
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    let (tests, port, all) = compare(&dir, &[], &[]);
    assert_eq!(counts(&tests), [1, 0, 0, 1, 0], "{all}");
    let one = &tests["both_failed"][0];
    assert_eq!(one["rust"], "head", "{all}");
    assert_eq!(
        one["text"]
            .as_str()
            .map(|text| text.contains("no repository")),
        Some(true),
        "{all}"
    );
    assert!(port.contains("`app`: `head` fails in both"), "{port}");
    let why = "has no `.git`, so those that need the repository fail for that reason";
    assert!(port.contains(why), "{port}");
    assert!(
        tests["notes"][0].as_str().expect("note").contains(why),
        "{all}"
    );
}

/// Too much beside a link back to the project, and a path that git's variable cannot hold.
#[cfg(unix)]
#[test]
fn import_says_what_it_cannot_copy_or_hide() {
    let dir = library("#[test]\nfn one() {}\n", &[("x/a.txt", "")]);
    let at = dir.path();
    fs::create_dir(at.join("a:b")).expect("mkdir");
    let run = |more: &[&str], out: &str| {
        let args = ["import", "rs", out, "--no-fix", "--run-tests", "--json"];
        let (code, json, all) = shibac(at, &[&args, more].concat());
        assert_eq!(code, 0, "{all}");
        (json["data"]["tests"].clone(), all)
    };
    let (tests, all) = run(&[], "a:b/out");
    assert_eq!(counts(&tests), [1, 1, 0, 0, 0], "{all}");
    let note = tests["notes"][0].as_str().expect("note");
    assert!(
        note.contains("`GIT_CEILING_DIRECTORIES` takes no such path"),
        "{all}"
    );

    std::os::unix::fs::symlink("../rs", at.join("x/back")).expect("link");
    let big = fs::File::create(at.join("x/big")).expect("create");
    // Takes no room on the disk.
    big.set_len(2 << 30).expect("set_len");
    let (tests, all) = run(&["--with", "x"], "out");
    let why = tests["failed"].as_str().expect("why");
    assert!(
        why.contains("too much to copy outside the project"),
        "{all}"
    );
}

/// `mod common;` of several tests is one module here, unless a copy would be another thing.
#[test]
fn import_puts_a_module_that_tests_share_in_once() {
    let common = "pub mod disk;\npub struct Case {\n    pub name: String,\n}\nimpl Case {\n    pub fn new(name: &str) -> Case {\n        Case { name: disk::clean(name) }\n    }\n}\npub fn two() -> i32 {\n    app::one() + 1\n}\n";
    let disk = "use super::two;\npub fn clean(name: &str) -> String {\n    format!(\"{name}{}\", two())\n}\n";
    let api = "//! The API.\n#![allow(dead_code)]\nmod common;\n#[path = \"inner/deep.rs\"]\nmod deep;\nuse common::{two, Case};\n#[test]\nfn makes() {\n    assert_eq!(Case::new(\"a\").name, \"a2\");\n    assert_eq!(two() + crate::common::two(), 4);\n    assert_eq!(deep::three(), 3);\n}\n";
    let deep = "pub fn three() -> i32 {\n    super::common::two() + crate::common::disk::clean(\"\").len() as i32\n}\n";
    let web = "mod common;\n#[test]\nfn makes() {\n    assert_eq!(common::disk::clean(\"b\"), \"b2\");\n}\n";
    // Each test counts from 1.
    let counts = "mod counter;\n#[test]\nfn first() {\n    assert_eq!(counter::next(), 1);\n}\n";
    let counter = "use std::sync::atomic::{AtomicUsize, Ordering};\nstatic LAST: AtomicUsize = AtomicUsize::new(0);\npub fn next() -> usize {\n    LAST.fetch_add(1, Ordering::SeqCst) + 1\n}\n";
    let own = "mod user;\nfn name() -> &'static str {\n    \"NAME\"\n}\n#[test]\nfn named() {\n    assert_eq!(user::hello(), \"hello NAME\");\n}\n";
    let dir = tree(&[
        APP,
        ("rs/src/lib.rs", "pub fn one() -> i32 {\n    1\n}\n"),
        ("rs/tests/api.rs", api),
        ("rs/tests/inner/deep.rs", deep),
        ("rs/tests/web.rs", web),
        ("rs/tests/x.rs", &own.replace("NAME", "x")),
        ("rs/tests/y.rs", &own.replace("NAME", "y")),
        (
            "rs/tests/user/mod.rs",
            "pub fn hello() -> String {\n    format!(\"hello {}\", super::name())\n}\n",
        ),
        ("rs/tests/common/mod.rs", common),
        ("rs/tests/common/disk.rs", disk),
        ("rs/tests/m.rs", counts),
        ("rs/tests/n.rs", counts),
        ("rs/tests/counter/mod.rs", counter),
    ]);
    let (data, files) = import(&dir);
    let names: Vec<&str> = (files.keys().map(String::as_str))
        .filter(|name| name.contains("common") || name.contains("user"))
        .collect();
    assert_eq!(
        names,
        [
            "src/common_tests/disk.shiba",
            "src/common_tests/mod.shiba",
            "src/x_tests/user/mod.shiba",
            "src/y_tests/user/mod.shiba",
        ]
    );
    let found = findings(&data);
    has(&found, "tests/user/mod.rs:0 is a module of 2 crates");
    has(&found, "tests/counter/mod.rs:0 is a module of 2 crates");
    assert!(
        !found.iter().any(|one| one.contains("common")),
        "{found:#?}"
    );
    let (code, _, all) = shibac(&dir.path().join("out"), &["test"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.contains("6 passed"), "{all}");
}

/// What is too large to copy is a link to the project, but none that leads out of it, and
/// nothing is written through one.
#[cfg(unix)]
#[test]
fn import_links_a_directory_that_is_too_large_to_copy() {
    let large = "a".repeat((32 << 20) + 1);
    let main = "use std::fs;\nconst CSS: &str = include_str!(\"../mixed/a.css\");\nfn main() {\n    for name in [\"public/\", \"mixed/\", \"leaves/\", \"src/data\"] {\n        println!(\"{name} {}\", fs::metadata(name).is_ok());\n    }\n    println!(\"{} {}\", CSS.len(), fs::read_to_string([\"public\", \"index.html\"].join(\"/\")).unwrap());\n}\n";
    let dir = tree(&[
        APP,
        ("rs/src/main.rs", main),
        ("rs/public/index.html", "hello"),
        ("rs/public/big", &large),
        ("rs/mixed/a.css", "a{}"),
        ("rs/mixed/big", &large),
        ("rs/leaves/big", &large),
        ("rs/src/data/big", &large),
        ("secret/key.txt", "KEY"),
    ]);
    let link = dir.path().join("rs/leaves/out");
    std::os::unix::fs::symlink(dir.path().join("secret"), link).expect("link");
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "out", "--json"]);
    assert_eq!(code, 0, "{all}");
    let found = findings(&json["data"]);
    has(
        &found,
        "`public/` is too much to copy, so `public` is a link to `public`",
    );
    has(
        &found,
        "Missing: 1 file, 33.6 MB. An import with `--copy-assets` copies them",
    );
    let whole = ": copy or link";
    for (name, how) in [
        ("mixed/", ", and only a part of it is there: copy the rest"),
        ("leaves/", whole),
        ("src/data", whole),
    ] {
        has(&found, &format!("`{name}` is too much to copy{how}"));
        let place = dir.path().join("out").join(name.trim_end_matches('/'));
        let kind = std::fs::symlink_metadata(place);
        assert!(!kind.is_ok_and(|kind| kind.is_symlink()), "{name}");
    }
    let to = std::fs::read_link(dir.path().join("out/public")).expect("a link");
    let own = dir.path().join("rs/public").canonicalize().expect("path");
    assert_eq!(to, own);
    let ran = shibac(&dir.path().join("out"), &["run"]);
    assert!(
        ran.2.contains("public/ true") && ran.2.contains("3 hello"),
        "{ran:?}"
    );
}

/// What a test writes through such a link does not reach the project while the import runs it.
#[cfg(unix)]
#[test]
fn import_runs_no_test_on_the_project_through_a_link() {
    let test = "use std::fs;\n#[test]\nfn cleans() {\n    let dir = \"data/\";\n    assert!(fs::metadata(format!(\"{dir}new\")).is_err());\n    assert_eq!(fs::read_to_string(format!(\"{dir}../Cargo.toml.txt\")).unwrap(), \"beside\");\n    fs::remove_file(format!(\"{dir}old\")).unwrap();\n    fs::write(format!(\"{dir}new\"), \"x\").unwrap();\n    fs::write(format!(\"{dir}old\"), \"y\").unwrap();\n}\n";
    // What is built is not in the copy, and so no link: the tests still run.
    let more = "\n#[test]\nfn built() {\n    let _ = std::path::Path::new(\"target/debug\");\n    let _ = \"cache/\";\n}\n#[test]\nfn replaces() {\n    let _ = fs::remove_file(\"other/\".trim_end_matches('/'));\n    let _ = fs::create_dir(\"other\");\n}\n";
    let files = [
        ("rs/data/old", "old"),
        ("rs/Cargo.toml.txt", "beside"),
        ("rs/target/debug/a", ""),
        ("rs/cache/CACHEDIR.TAG", ""),
        ("rs/other/a", ""),
    ];
    let dir = library(&format!("{test}{more}"), &files);
    for name in ["data", "target/debug", "cache", "other"] {
        let big = dir.path().join("rs").join(name).join("big");
        // Takes no room on the disk.
        let made = fs::File::create(big).and_then(|big| big.set_len(40 << 20));
        made.expect("create");
    }
    let args = ["import", "rs", "out", "--no-fix", "--run-tests", "--json"];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let tests = &json["data"]["tests"];
    assert_eq!(counts(tests), [3, 3, 0, 0, 0], "{all}");
    let notes = tests["notes"].to_string();
    assert!(notes.contains("without the link `cache`"), "{notes}");
    assert!(notes.contains("where the link `other` was"), "{notes}");
    assert!(!dir.path().join("out/target/debug").is_symlink());
    assert!(dir.path().join("rs/other/a").exists());
    let data = dir.path().join("rs/data");
    assert_eq!(fs::read_to_string(data.join("old")).expect("read"), "old");
    assert!(!data.join("new").exists());
    let to = fs::read_link(dir.path().join("out/data")).expect("a link");
    assert_eq!(to, data.canonicalize().expect("path"));
}

/// A module stays a copy for each test where one is, or may be, another thing in each.
#[test]
fn import_shares_no_module_that_a_test_changes() {
    let base = "pub struct Ctx(pub i32);\npub trait Named {\n    fn name(&self) -> i32;\n}\npub fn two() -> i32 {\n    2\n}\n";
    let drops = "mod drops;\nuse std::sync::atomic::{AtomicI32, Ordering};\nstatic LAST: AtomicI32 = AtomicI32::new(0);\nimpl Drop for drops::Ctx {\n    fn drop(&mut self) {\n        LAST.store(self.0, Ordering::SeqCst);\n    }\n}\n#[test]\nfn dropped() {\n    drop(drops::Ctx(3));\n    assert_eq!(LAST.load(Ordering::SeqCst), 3);\n}\n";
    let blanket = "mod blanket;\nuse blanket::Named;\nimpl<T: Into<i32> + Copy> Named for T {\n    fn name(&self) -> i32 {\n        (*self).into() + N\n    }\n}\n#[test]\nfn named() {\n    assert_eq!(1i32.name() + blanket::two(), 3 + N);\n}\n";
    let nested = "mod nested;\nfn helper() -> i32 {\n    N\n}\n#[test]\nfn helps() {\n    assert_eq!(nested::inner::get() + helper(), 2 * N);\n}\n";
    let twice = "mod twice;\nfn twice() -> i32 {\n    twice::two() * 2\n}\n#[test]\nfn four() {\n    assert_eq!(twice(), 4);\n}\n";
    let raw = "mod r#match;\n#[test]\nfn raw() {\n    assert_eq!(r#match::two(), 2);\n}\n";
    // Its own type is no reason, nor is an attribute with a bracket in a comment, and a name
    // that the library has is not taken.
    let shared = "//! A test.\n#![allow(\n    dead_code, // [0]]\n)]\nmod common;\nuse common::Named;\nstruct Mine;\nimpl Named for Mine {\n    fn name(&self) -> i32 {\n        N\n    }\n}\n#[test]\nfn mine() {\n    let common = common::two();\n    assert_eq!(Mine.name() + common + common::two(), 4 + N);\n    assert_eq!(app::common_tests(), 9);\n}\n";
    let mut files = vec![
        (
            "rs/Cargo.toml".to_string(),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n".to_string(),
        ),
        (
            "rs/src/lib.rs".to_string(),
            "pub fn helper() -> i32 {\n    9\n}\npub use crate::helper as common_tests;\n"
                .to_string(),
        ),
        (
            "rs/tests/nested/mod.rs".to_string(),
            "pub mod inner;\n".to_string(),
        ),
        (
            "rs/tests/nested/inner.rs".to_string(),
            "use super::{super::helper};\npub fn get() -> i32 {\n    helper()\n}\n".to_string(),
        ),
    ];
    for name in ["drops", "blanket", "twice", "match", "common"] {
        files.push((format!("rs/tests/{name}/mod.rs"), base.to_string()));
    }
    for (name, text) in [
        ("drops", drops),
        ("blanket", blanket),
        ("nested", nested),
        ("twice", twice),
        ("match", raw),
        ("common", shared),
    ] {
        for number in ["1", "2"] {
            let text = text
                .replace('N', number)
                .replace(&format!("{number}amed"), "Named");
            files.push((format!("rs/tests/{name}_{number}.rs"), text));
        }
    }
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(name, text)| (&**name, &**text))
        .collect();
    let dir = tree(&files);
    let (data, out) = import(&dir);
    let (_, _, all) = shibac(&dir.path().join("out"), &["test"]);
    assert!(all.contains("12 passed; 0 failed"), "{all}");
    let found = findings(&data);
    for name in ["drops", "blanket", "nested", "twice", "match"] {
        has(
            &found,
            &format!("tests/{name}/mod.rs:0 is a module of 2 crates"),
        );
    }
    assert!(
        !found.iter().any(|one| one.contains("tests/common/mod.rs")),
        "{found:#?}"
    );
    assert!(
        out.contains_key("src/shared_common_tests/mod.shiba"),
        "{:?}",
        out.keys()
    );
}

/// Two large directories whose names differ in case only: one link, as some disks have room for
/// one, and a line for the other, also where that is a link in the project.
#[cfg(unix)]
#[test]
fn import_links_one_of_two_names_that_differ_in_case() {
    let main = "fn main() {\n    for name in [\"assets/big/\", \"ASSETS/big/\"] {\n        println!(\"{}\", std::fs::metadata(name).is_ok());\n    }\n}\n";
    for linked in [false, true] {
        let dir = tree(&[APP, ("rs/src/main.rs", main), ("rs/assets/big/a", "")]);
        let rust = dir.path().join("rs");
        let large = |name: &str| {
            let big = rust.join(name).join("big");
            fs::create_dir_all(&big).expect("mkdir");
            let made = fs::File::create(big.join("large"));
            (made.and_then(|big| big.set_len(40 << 20))).expect("create");
        };
        large("assets");
        // Whether they are two directories here.
        let two = !rust.join("ASSETS").exists();
        if two && linked {
            std::os::unix::fs::symlink("assets", rust.join("ASSETS")).expect("link");
        } else if two {
            large("ASSETS");
        }
        let args = ["import", "rs", "out", "--no-check", "--json"];
        let (code, json, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{all}");
        let found = findings(&json["data"]);
        let lines = |what: &str| found.iter().filter(|one| one.contains(what)).count();
        assert_eq!(lines("is a link to"), if two { 1 } else { 2 }, "{found:#?}");
        assert_eq!(lines("copy or link"), usize::from(two), "{found:#?}");
    }
}

/// Threads convert the files of a large project: each result is the one of a small project,
/// and the findings have the order of the files.
#[test]
fn import_of_many_files_does_not_depend_on_threads() {
    let module = |at: usize| {
        format!(
            "use crate::m0::LIMIT;\n\npub fn f{at}(x: u32) -> u32 {{\n    let v = vec![x; {at}];\n    asm!(\"nop\");\n    v.len() as u32 + LIMIT\n}}\n"
        )
    };
    let project = |count: usize| {
        let mut files = vec![APP];
        let mut main: String = (0..count).map(|at| format!("mod m{at};\n")).collect();
        main.push_str("\nfn main() {}\n");
        let mut texts = vec![("rs/src/main.rs".to_string(), main)];
        for at in 0..count {
            let limit = if at == 0 {
                "pub const LIMIT: u32 = 7;\n\n"
            } else {
                ""
            };
            texts.push((
                format!("rs/src/m{at}.rs"),
                format!("{limit}{}", module(at)).replace(
                    if at == 0 {
                        "use crate::m0::LIMIT;\n\n"
                    } else {
                        "\0"
                    },
                    "",
                ),
            ));
        }
        files.extend(
            texts
                .iter()
                .map(|(path, text)| (path.as_str(), text.as_str())),
        );
        import(&tree(&files))
    };
    let (few, small) = project(20);
    let (many, large) = project(120);
    for at in 0..20 {
        let name = format!("src/m{at}.shiba");
        assert_eq!(small[&name], large[&name]);
    }
    for at in 0..120 {
        let text = &large[&format!("src/m{at}.shiba")];
        assert!(text.contains(&format!("pub fn f{at}(")), "{text}");
    }
    let of_few = |data: &Value| -> Vec<String> {
        (every_finding(data).into_iter())
            .filter(|found| (0..20).any(|at| found.starts_with(&format!("src/m{at}.rs:"))))
            .collect()
    };
    assert!(of_few(&few).len() >= 20, "{few}");
    assert_eq!(of_few(&few), of_few(&many));
    assert_eq!(every_finding(&many), every_finding(&project(120).0));
}
