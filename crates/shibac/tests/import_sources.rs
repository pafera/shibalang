//! Code that reads its project's own files (docs/design/importer.md, R46).

use crate::import::{findings, has, import, shibac, tree};

const PROJECT: [(&str, &str); 7] = [
    (
        "rs/Cargo.toml",
        r#"[workspace]
members = ["app", "tool"]
resolver = "2"
"#,
    ),
    (
        "rs/app/Cargo.toml",
        r#"[package]
name = "app"
version = "0.3.1"
edition = "2021"
"#,
    ),
    (
        "rs/tool/Cargo.toml",
        r#"[package]
name = "tool"
version = "0.1.0"
edition = "2021"
"#,
    ),
    (
        "rs/app/src/lib.rs",
        r"pub mod net;

pub fn one() -> i32 {
    1
}
",
    ),
    (
        "rs/app/src/net/mod.rs",
        r"pub fn port() -> u16 { 80 }
",
    ),
    (
        "rs/app/src/main.rs",
        r#"fn main() {
    println!("{}", app::one());
}
"#,
    ),
    (
        "rs/tool/src/lib.rs",
        r"pub fn two() -> i32 {
    2
}
",
    ),
];

/// All of these pass under Cargo.
const TESTS: &str = r#"use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

const TABLE: [&str; 2] = ["src/lib.rs", "src/net/mod.rs"];

fn read(name: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    fs::read_to_string(root.join(name)).unwrap()
}

fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk(&path, found);
        } else if path.extension() == Some(OsStr::new("rs")) {
            found.push(path);
        }
    }
}

#[test]
fn literal_path() {
    assert!(fs::read_to_string("src/lib.rs").unwrap().contains("one"));
}

#[test]
fn literal_of_another_member() {
    assert!(fs::read_to_string("../tool/src/lib.rs").unwrap().contains("two"));
}

#[test]
fn literal_behind_a_helper() {
    assert!(read("tool/src/lib.rs").contains("two"));
}

#[test]
fn table_of_literals() {
    for name in TABLE {
        assert!(Path::new(name).exists(), "{name}");
    }
}

#[test]
fn manifest_dir_joined() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("main.rs");
    assert!(path.is_file());
}

#[test]
fn walk_by_extension() {
    let mut found = Vec::new();
    walk(Path::new("src"), &mut found);
    assert!(found.len() >= 2, "{found:?}");
}

#[test]
fn walk_by_suffix() {
    let names = fs::read_dir("src").unwrap();
    let count = names
        .filter(|entry| entry.as_ref().unwrap().file_name().to_string_lossy().ends_with(".rs"))
        .count();
    assert!(count >= 1);
}

#[test]
fn extension_as_text() {
    let any = fs::read_dir("src").unwrap().any(|entry| {
        entry.unwrap().path().extension().and_then(|end| end.to_str()) == Some("rs")
    });
    assert!(any);
}

#[test]
fn manifest_is_read() {
    assert!(fs::read_to_string("Cargo.toml").unwrap().contains("version = \"0.3.1\""));
}

#[test]
fn rust_syntax_is_searched() {
    assert!(fs::read_to_string("src/lib.rs").unwrap().contains("pub mod net;"));
}

#[test]
fn only_data() {
    let message = format!("error in {} at line 3", "src/lib.rs");
    assert_eq!(message, "error in src/lib.rs at line 3");
    assert_eq!("https://example.com/src/lib.rs".len(), 30);
    assert_eq!("src/lib.rs".len(), 10);
}

#[test]
fn a_project_of_its_own_is_left() {
    let dir = std::env::temp_dir().join(format!("own-sources-{}", std::process::id()));
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "x").unwrap();
    assert!(dir.join("src/lib.rs").exists());
    assert_eq!(fs::read_dir(dir.join("src")).unwrap().count(), 1);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_name_given_to_a_format() {
    let path = format!("{}/src/net/mod.rs", env!("CARGO_MANIFEST_DIR"));
    assert!(Path::new(&path).exists());
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs");
    assert!(Path::new(path).exists());
}
"#;

fn count(found: &[String], wanted: &str) -> usize {
    found.iter().filter(|one| one.contains(wanted)).count()
}

#[test]
fn tests_that_read_source_files_pass_after_import() {
    let mut files = PROJECT.to_vec();
    files.push(("rs/app/tests/sources.rs", TESTS));
    let dir = tree(&files);
    let (data, out) = import(&dir);
    let text = &out["app/src/sources_tests.shiba"];
    let found = findings(&data);
    let (_, _, all) = shibac(&dir.path().join("out/app"), &["test"]);
    // The one that looks for `pub mod net;`, which shiba does not write.
    assert!(
        all.contains("rust_syntax_is_searched ... FAILED"),
        "{all}\n{text}"
    );
    assert!(all.contains("12 passed; 1 failed"), "{all}\n{text}");
    for kept in [
        "\"error in src/lib.rs at line 3\"",
        "\"https://example.com/src/lib.rs\"",
        "dir.join(\"src/lib.rs\")",
    ] {
        assert!(text.contains(kept), "{kept}: {text}");
    }
    has(&found, "searches a source file for Rust syntax");
    has(&found, "reads `shiba.toml` now");
    // `src/main.rs` is the program's package now.
    let split = "walks a directory that does not have the same files now";
    assert_eq!(count(&found, split), 3, "{found:#?}");
    // The message too: a test may compare it with what the program says of a file.
    assert_eq!(count(&found, "a string names a Rust file"), 5, "{found:#?}");
    let port = &out["PORT.md"];
    assert!(
        port.contains("## Searches for Rust in source files"),
        "{port}"
    );
}

/// A program that looks through any directory for Rust files still does only that.
#[test]
fn a_walk_that_may_leave_the_project_is_left() {
    let main =
        "use std::path::Path;\nfn main() {\n    let dir = std::env::args().nth(1).unwrap();\n    \
                for entry in std::fs::read_dir(Path::new(&dir)).unwrap() {\n        \
                let path = entry.unwrap().path();\n        \
                if path.extension().is_some_and(|end| end == \"rs\") {\n            \
                println!(\"{}\", path.display());\n        }\n    }\n}\n";
    let dir = tree(&[("rs/Cargo.toml", MANIFEST), ("rs/src/main.rs", main)]);
    let (data, out) = import(&dir);
    assert!(
        !out["src/main.shiba"].contains("\"shiba\""),
        "{}",
        out["src/main.shiba"]
    );
    has(
        &findings(&data),
        "src/main.rs:6 looks for files that end in `rs`",
    );
}

/// Each test for `rs` goes by the directories that its own function walks, whoever gives them.
#[test]
fn a_test_for_an_extension_goes_by_its_own_walk() {
    let walk = |name: &str| {
        format!("fn {name}(dir: &Path) -> usize {{\n    let mut count = 0;\n    for entry in fs::read_dir(dir).unwrap() {{\n        let path = entry.unwrap().path();\n        if path.extension() == Some(OsStr::new(\"rs\")) {{\n            count += 1;\n        }}\n    }}\n    count\n}}\n\n")
    };
    let mut text = String::from("use std::ffi::OsStr;\nuse std::fs;\nuse std::path::Path;\n\n");
    for name in ["own", "mixed", "pub shared"] {
        text += &walk(name).replace("fn pub ", "pub fn ");
    }
    text += "fn through(dir: &str) -> usize {\n    own(Path::new(dir))\n}\n\n#[test]\nfn of_the_project() {\n    assert_eq!(through(\"src\"), 2);\n}\n\n#[test]\nfn of_another() {\n    let dir = std::env::temp_dir().join(format!(\"own-walk-{}\", std::process::id()));\n    fs::create_dir_all(&dir).unwrap();\n    fs::write(dir.join(\"a.rs\"), \"\").unwrap();\n    fs::write(dir.join(\"b.shiba\"), \"\").unwrap();\n    assert_eq!(mixed(&dir), 1);\n    assert!(mixed(Path::new(\"src\")) < 9);\n    assert_eq!(shared(&dir), 1);\n    fs::remove_dir_all(&dir).unwrap();\n}\n";
    let mut files = PROJECT.to_vec();
    files.push(("rs/app/tests/walks.rs", &text));
    let dir = tree(&files);
    let (data, out) = import(&dir);
    let text = &out["app/src/walks_tests.shiba"];
    let (_, _, all) = shibac(&dir.path().join("out/app"), &["test"]);
    assert!(all.contains("2 passed"), "{all}\n{text}");
    assert_eq!(text.matches("end == \"shiba\"").count(), 1, "{text}");
    let found = findings(&data);
    let left = "looks for files that end in `rs`";
    assert_eq!(count(&found, left), 2, "{found:#?}");
}

const MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

/// A program does with other people's files what it did, also where its tests read its own.
#[test]
fn a_program_that_looks_for_rust_files_stays() {
    let main = r#"use std::path::{Path, PathBuf};
mod cli;

fn language(name: &str) -> &'static str {
    match Path::new(name).extension().and_then(|end| end.to_str()) {
        Some("rs") => "Rust",
        _ => "other",
    }
}

fn walk(dir: &Path) -> usize {
    let all = std::fs::read_dir(dir).unwrap();
    all.filter(|one| one.as_ref().unwrap().path().extension().is_some_and(|end| end == "rs")).count()
}

fn value(dir: PathBuf) -> usize {
    let all = std::fs::read_dir(dir).unwrap();
    all.filter(|one| one.as_ref().unwrap().path().extension().is_some_and(|end| end == "rs")).count()
}

trait Count {
    fn count(&self, dir: &Path) -> usize;
}

struct Files;

impl Count for Files {
    fn count(&self, dir: &Path) -> usize {
        let all = std::fs::read_dir(dir).unwrap();
        all.filter(|one| one.as_ref().unwrap().path().extension().is_some_and(|end| end == "rs")).count()
    }
}

fn main() {
    let sum: usize = std::env::args().skip(1).map(PathBuf::from).map(value).sum();
    println!("{} {} {}", sum, language("a.rs"), Path::new("Cargo.toml").exists());
    cli::run();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn own() {
        assert!(walk(Path::new("src")) + value(PathBuf::from("src")) < 9);
        assert!(Files.count(Path::new("src")) < 9);
    }
}
"#;
    let cli = "use std::path::Path;\npub fn run() {\n    let dir = std::env::args().nth(1).unwrap();\n    println!(\"{}\", super::walk(Path::new(&dir)));\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        ("rs/src/main.rs", main),
        ("rs/src/cli.rs", cli),
    ]);
    let (data, out) = import(&dir);
    let text = &out["src/main.shiba"];
    assert!(
        !text.contains("\"shiba\"") && text.contains("\"Cargo.toml\""),
        "{text}"
    );
    let found = findings(&data);
    assert_eq!(
        count(&found, "looks for files that end in `rs`"),
        4,
        "{found:#?}"
    );
}

/// Strings that are data stay, however close they are to a read; what is left is listed.
#[test]
fn data_beside_a_read_stays() {
    let test = r#"use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[test]
fn read_constant() {
    const FILE: &str = "src/lib.rs";
    assert!(fs::read_to_string(FILE).is_ok());
}

#[test]
fn shown_constant() {
    const FILE: &str = "src/net.rs";
    assert_eq!(format!("error in {FILE}").len(), 19);
}

#[test]
fn key_of_a_map() {
    let mut ages: HashMap<String, i32> = HashMap::new();
    ages.insert(String::from("src/") + "lib.rs", 3);
    assert_eq!(ages.get("src/lib.rs"), Some(&3));
}

fn late(mut name: &str) -> usize {
    let size = name.len();
    name = "src";
    assert!(Path::new(name).exists());
    size
}

#[test]
fn changed_later() {
    assert_eq!(late("src/lib.rs"), 10);
}

#[test]
fn each_part_is_edited() {
    let all: Vec<PathBuf> = fs::read_dir("src").unwrap().map(|one| one.unwrap().path()).collect();
    let first = all.iter().find(|one| one.display().to_string().ends_with(".rs"));
    assert!(first.and_then(|one| one.extension()) == Some(std::ffi::OsStr::new("rs")));
    assert_eq!(app::name().extension() == Some("rs".as_ref()), true);
}

#[test]
fn built_name() {
    let mut path = PathBuf::from("src");
    path.push("net.rs");
    let _ = (path, format!("src/{}.rs", "net"));
}
"#;
    let moved = "use std::fs;\n\n#[test]\nfn elsewhere() {\n    let dir = std::env::temp_dir().join(format!(\"own-moved-{}\", std::process::id()));\n    fs::create_dir_all(dir.join(\"src\")).unwrap();\n    std::env::set_current_dir(&dir).unwrap();\n    fs::write(\"src/lib.rs\", \"x\").unwrap();\n    assert_eq!(fs::read_to_string(\"src/lib.rs\").unwrap(), \"x\");\n}\n";
    let library = "pub mod net;\npub struct Repo;\nimpl Repo {\n    pub fn get(&self, name: &str) -> Option<String> {\n        std::fs::read_to_string(name).ok()\n    }\n}\npub fn name() -> &'static std::path::Path {\n    std::path::Path::new(\"a.rs\")\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        ("rs/src/lib.rs", library),
        ("rs/src/net.rs", "pub fn port() -> u16 {\n    80\n}\n"),
        ("rs/tests/data.rs", test),
        ("rs/tests/moved.rs", moved),
    ]);
    let (data, out) = import(&dir);
    let (_, _, all) = shibac(&dir.path().join("out"), &["test"]);
    let text = &out["src/data_tests.shiba"];
    assert!(all.contains("7 passed; 0 failed"), "{all}\n{text}");
    let found = findings(&data);
    for (file, line) in [
        ("data", 13),
        ("data", 21),
        ("data", 33),
        ("data", 47),
        ("data", 48),
        ("moved", 9),
    ] {
        has(
            &found,
            &format!("tests/{file}.rs:{line} a string names a Rust file"),
        );
    }
}

/// Functions of equal name, callers and changes of directory in other files.
#[test]
fn other_files_are_looked_at() {
    let common = r#"use std::path::{Path, PathBuf};
pub mod dirs;
pub struct Tree;
impl Tree {
    pub fn rust_files(&self, dir: &Path) -> usize {
        let all = std::fs::read_dir(dir).unwrap();
        all.filter(|one| one.as_ref().unwrap().path().extension().is_some_and(|end| end == "rs")).count()
    }
    pub fn own(&self) -> bool {
        self.rust_files(Path::new("src")) < 9
    }
}
pub fn sandbox() -> PathBuf {
    dirs::enter()
}
"#;
    let dirs = "pub fn enter() -> std::path::PathBuf {\n    let dir = std::env::temp_dir().join(format!(\"own-far-{}\", std::process::id()));\n    std::fs::create_dir_all(dir.join(\"src\")).unwrap();\n    std::env::set_current_dir(&dir).unwrap();\n    dir\n}\npub fn leave(dir: &std::path::Path) {\n    // Windows removes no current directory.\n    std::env::set_current_dir(std::env::temp_dir()).unwrap();\n    std::fs::remove_dir_all(dir).unwrap();\n}\n";
    let a = r#"mod common;
use std::fs;

#[test]
fn other_directory() {
    let dir = common::sandbox();
    fs::write("src/lib.rs", "x").unwrap();
    fs::write("src/lib.shiba", "x").unwrap();
    assert_eq!(fs::read_to_string("src/lib.rs").unwrap(), "x");
    assert_eq!(common::Tree.rust_files(&dir.join("src")), 1);
    common::dirs::leave(&dir);
}
"#;
    let b = r#"use std::fs;
use std::path::PathBuf;

fn size(name: &str) -> usize {
    fs::read_to_string(name).unwrap().len()
}

fn all() -> Vec<PathBuf> {
    let all = fs::read_dir("src").unwrap().map(|one| one.unwrap().path());
    all.filter(|one| one.is_file()).collect()
}

#[test]
fn own_function() {
    assert!(size("src/lib.rs") > 9);
}

#[test]
fn function_of_the_library() {
    assert_eq!(app::size("src/lib.rs"), 10);
}

#[test]
fn an_end_that_is_used_again() {
    for one in all() {
        let end = one.extension().map(|end| end.to_string_lossy().to_string());
        if end == Some("rs".to_string()) {
            assert!(end.unwrap().len() > 1);
        } else {
            panic!("{end:?}");
        }
        assert!(matches!(Some("rs"), Some(_)));
    }
}

#[test]
fn left() {
    let _ = "src/*.rs";
    let _ = "lib.rs\nnet.rs\n";
    let _ = b"a.rs";
    let _ = "src/gone.rs";
    let _ = "a.rsx https://docs.rs/app docs.rs/app";
}
"#;
    let library =
        "pub fn size(name: &str) -> usize {\n    name.len()\n}\n#[cfg(test)]\nmod checks;\n";
    let checks = "#[test]\nfn built() {\n    let name = \"net\";\n    assert_eq!(format!(\"{name}.rs\").len(), 6);\n    assert!(std::path::Path::new(\"src/lib.rs\").exists());\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        ("rs/src/lib.rs", library),
        ("rs/src/checks.rs", checks),
        ("rs/src/gone.rs", "pub fn gone() {}\n"),
        ("rs/tests/common/mod.rs", common),
        ("rs/tests/common/dirs.rs", dirs),
        ("rs/tests/a.rs", a),
        ("rs/tests/b.rs", b),
    ]);
    let (data, _) = import(&dir);
    let (_, _, all) = shibac(&dir.path().join("out"), &["test"]);
    assert!(all.contains("6 passed; 0 failed"), "{all}");
    let found = findings(&data);
    let string = "a string names a Rust file";
    for at in [
        "src/checks.rs:4",
        "tests/a.rs:7",
        "tests/a.rs:9",
        "tests/b.rs:20",
        "tests/b.rs:38",
        "tests/b.rs:39",
        "tests/b.rs:40",
        "tests/b.rs:41",
    ] {
        has(&found, &format!("{at} {string}"));
    }
    has(
        &found,
        "tests/common/mod.rs:7 looks for files that end in `rs`",
    );
    assert_eq!(count(&found, string), 8, "{found:#?}");
}

/// A program that looks at its own files may look at its user's with the same words.
#[test]
fn what_a_program_asks_of_its_arguments_stays() {
    let main = r#"use std::path::{Path, PathBuf};

fn own() -> Vec<PathBuf> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
    std::fs::read_dir(dir).unwrap().map(|one| one.unwrap().path()).collect()
}

fn kind(name: &str) -> &'static str {
    match Path::new(name).extension().and_then(|end| end.to_str()) {
        Some("rs") => "Rust",
        _ => "other",
    }
}

fn main() {
    println!("{}", own().len());
    for name in std::env::args().skip(1) {
        println!("{} {}", name.ends_with(".rs"), kind(&name));
    }
}
"#;
    let dir = tree(&[("rs/Cargo.toml", MANIFEST), ("rs/src/main.rs", main)]);
    let (data, out) = import(&dir);
    let text = &out["src/main.shiba"];
    assert!(
        !text.contains("\"shiba\"") && !text.contains(".shiba\""),
        "{text}"
    );
    let found = findings(&data);
    assert_eq!(
        count(&found, "looks for files that end in `rs`"),
        2,
        "{found:#?}"
    );
}

/// A comparison that is one line now moves no line after it.
#[test]
fn lines_stay_after_a_joined_comparison() {
    let main = r#"use std::ffi::OsStr;
use std::path::Path;

fn is(p: &Path) -> bool {
    p.extension()
        == Some(
            OsStr::new("rs"),
        )
}

fn main() {
    println!("{} line {}", is(Path::new("a.rs")), line!());
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    #[test]
    fn walks() {
        let mut found = 0;
        for entry in std::fs::read_dir("src").unwrap() {
            if entry.unwrap().path().extension()
                == Some(OsStr::new("rs"))
            {
                found += 1;
            }
        }
        assert_eq!((found, line!()), (1, 29));
    }
}
"#;
    let dir = tree(&[
        (
            "rs/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("rs/src/main.rs", main),
    ]);
    let (code, json, all) = shibac(dir.path(), &["import", "rs", "out", "--json"]);
    assert_eq!(code, 0, "{all}");
    assert_eq!(json["data"]["errors"], 0, "{all}");
    let out = dir.path().join("out");
    let (code, _, all) = shibac(&out, &["run"]);
    assert_eq!(code, 0, "{all}");
    assert!(all.starts_with("true line 12\n"), "{all}");
    let (code, _, all) = shibac(&out, &["test"]);
    assert_eq!(code, 0, "{all}");
    let port = std::fs::read_to_string(out.join("PORT.md")).expect("read");
    assert!(
        port.contains("(Rust 12)") || port.contains("main.rs:12"),
        "{port}"
    );
}

/// The place of a name in one file is not looked for in the text of another.
#[test]
fn files_of_any_size_are_read_together() {
    let main = "use std::ffi::OsStr;\nuse std::path::Path;\nmod a;\n\
                fn main() { println!(\"{}\", Path::new(\"x\").file_name() == Some(OsStr::new(\"x\"))); }\n";
    for more in 0..12 {
        let other = format!("pub fn f() {{}}\n//{}\n", "x".repeat(more));
        let dir = tree(&[
            (
                "rs/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("rs/src/main.rs", main),
            ("rs/src/a.rs", &other),
        ]);
        let args = ["import", "rs", "out", "--no-check", "--json"];
        let (code, _, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{more}: {all}");
    }
}

/// The same where a crate of the project has the name of a package that another one needs.
#[test]
fn files_of_any_size_are_read_beside_a_package_of_the_same_name() {
    let main = "use std::ffi::OsStr;\nuse std::path::Path;\nmod a;\n\
                fn main() { println!(\"{} {}\", base::hi() + kit::k(), Path::new(\"x\").file_name() == Some(OsStr::new(\"x\"))); }\n";
    let package = "version = \"0.1.0\"\nedition = \"2021\"\n";
    let app = format!("[package]\nname = \"app\"\n{package}[dependencies]\nbase = {{ path = \"../base\" }}\nkit = {{ path = \"../kit\" }}\n");
    let base = format!("[package]\nname = \"base\"\n{package}");
    for more in 0..12 {
        let other = format!("pub fn f() {{}}\n//{}\n", "x".repeat(more));
        let dir = tree(&[
            (
                "rs/Cargo.toml",
                "[workspace]\nmembers = [\"app\", \"base\"]\n",
            ),
            ("rs/app/Cargo.toml", &app),
            ("rs/app/src/main.rs", main),
            ("rs/app/src/a.rs", &other),
            ("rs/base/Cargo.toml", &base),
            ("rs/base/src/lib.rs", "pub fn hi() -> i32 { 1 }\n"),
            (
                "rs/kit/shiba.toml",
                "[package]\nname = \"kit\"\nversion = \"0.1.0\"\n[dependencies]\nbase = \"1\"\n",
            ),
            ("rs/kit/src/lib.shiba", "pub fn k() -> i32 {\n    1\n}\n"),
        ]);
        let args = ["import", "rs", "out", "--no-check", "--json"];
        let (code, _, all) = shibac(dir.path(), &args);
        assert_eq!(code, 0, "{more}: {all}");
        assert!(all.contains("base_lib"), "{more}: {all}");
    }
}

/// A `use` says which function a name is, and a type which `new` changes the directory.
#[test]
fn names_that_use_gives_are_followed() {
    let library = "pub mod names;\npub fn size(name: &str) -> usize {\n    name.len()\n}\n#[derive(PartialEq)]\npub struct Lang(String);\nimpl Lang {\n    pub fn new(name: &str) -> Lang {\n        Lang(name.to_string())\n    }\n}\npub struct Cwd;\nimpl Cwd {\n    pub fn new() -> Cwd {\n        std::env::set_current_dir(\"..\").unwrap();\n        Cwd\n    }\n}\n";
    let names = "pub fn length(name: &str) -> usize {\n    name.len()\n}\n";
    let common =
        "pub fn load(name: &str) -> usize {\n    std::fs::read_to_string(name).unwrap().len()\n}\n";
    let a = r#"mod common;
use app::Lang;
use common::load as read;
use std::path::Path;

fn size(name: &str) -> usize {
    std::fs::read_to_string(name).unwrap().len()
}

#[test]
fn reads() {
    assert!(size("src/lib.rs") > 99 && read("src/names.rs") > 9);
    assert!(Path::new("src/lib.rs").exists());
}

#[test]
fn only_names() {
    use app::names::length as load;
    use app::size;
    assert_eq!(load("src/lib.rs") + size("src/lib.rs"), 20);
}

#[test]
fn other_types() {
    let mut seen = 0;
    for one in std::fs::read_dir("src").unwrap() {
        let path = one.unwrap().path();
        let end = path.extension().and_then(|end| end.to_str());
        if end.is_some_and(|end| Lang::new(end) == Lang::new("rs")) {
            seen += 1;
        }
        seen += usize::from(matches!(end, Some(end) if Some(end) == Some("rs")));
    }
    assert!(seen < 9 && !Path::new("Cargo.lock.old").exists());
    let _ = "Cargo.lock";
}
"#;
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        ("rs/src/lib.rs", library),
        ("rs/src/names.rs", names),
        ("rs/tests/common/mod.rs", common),
        ("rs/tests/a.rs", a),
    ]);
    let (data, _) = import(&dir);
    let (_, _, all) = shibac(&dir.path().join("out"), &["test"]);
    assert!(all.contains("3 passed; 0 failed"), "{all}");
    let found = findings(&data);
    has(&found, "tests/a.rs:20 a string names a Rust file");
    has(&found, "tests/a.rs:35 names `Cargo.lock`");
}

/// The nearest thing of a name counts, and a type that changes the directory does by any name.
#[test]
fn a_nearer_name_hides_what_use_gives() {
    let common =
        "pub fn load(name: &str) -> usize {\n    std::fs::read_to_string(name).unwrap().len()\n}\n";
    let a = r#"mod common;
use common::load as read;

#[test]
fn closure() {
    let read = |name: &str| name.len();
    assert_eq!(read("src/lib.rs"), 10);
}

#[test]
fn parameter() {
    fn go(read: fn(&str) -> usize) -> usize {
        read("src/lib.rs")
    }
    assert_eq!(go(str::len), 10);
}

#[test]
fn local() {
    fn read(name: &str) -> usize {
        name.len()
    }
    assert_eq!(read("src/lib.rs"), 10);
}

#[test]
fn starred() {
    use app::names::*;
    assert_eq!(read("src/lib.rs"), 10);
}

mod inner {
    fn read(name: &str) -> usize {
        name.len()
    }
    #[test]
    fn own() {
        assert_eq!(read("src/lib.rs"), 10);
    }
}

mod outer {
    use super::*;
    #[test]
    fn real() {
        assert!(read("src/lib.rs") > 10);
    }
}

#[test]
fn real() {
    assert!(read("src/lib.rs") > 10);
}
"#;
    let guard = "pub struct Guard;\nimpl Guard {\n    pub fn new() -> Guard {\n        let dir = std::env::temp_dir().join(format!(\"names-{}\", std::process::id()));\n        std::fs::create_dir_all(dir.join(\"src\")).unwrap();\n        std::fs::write(dir.join([\"src\", \"lib.rs\"].join(\"/\")), \"x\").unwrap();\n        std::env::set_current_dir(&dir).unwrap();\n        Guard\n    }\n}\n";
    let setup = "type G = crate::guard::Guard;\npub fn setup() -> G {\n    G::new()\n}\n";
    let b = "mod guard;\nmod setup;\n#[test]\nfn moved() {\n    let _guard = setup::setup();\n    assert_eq!(std::fs::read_to_string(\"src/lib.rs\").unwrap(), \"x\");\n}\n";
    let tested = |name: &str, more: &[(&str, &str)], want: &str| {
        let mut files = vec![
            ("rs/Cargo.toml", MANIFEST),
            ("rs/src/lib.rs", "pub mod names {\n    pub fn read(name: &str) -> usize {\n        name.len()\n    }\n}\n"),
        ];
        files.extend(more);
        let dir = tree(&files);
        import(&dir);
        let (_, _, all) = shibac(&dir.path().join("out"), &["test"]);
        assert!(all.contains(want), "{name}: {all}");
    };
    let first = [("rs/tests/common/mod.rs", common), ("rs/tests/a.rs", a)];
    tested("names", &first, "7 passed; 0 failed");
    let second = [
        ("rs/tests/guard/mod.rs", guard),
        ("rs/tests/setup/mod.rs", setup),
        ("rs/tests/b.rs", b),
    ];
    tested("guard", &second, "1 passed; 0 failed");
}

/// A name that may be hidden changes nothing, and still says what may differ.
#[test]
fn an_unsure_name_still_gives_a_finding() {
    let common = "pub fn files(dir: &str) -> usize {\n    std::fs::read_dir(dir).unwrap().count()\n}\npub fn load(name: &str) -> usize {\n    std::fs::read_to_string(name).unwrap().len()\n}\n";
    let library = "pub mod names {\n    pub fn read(name: &str) -> usize {\n        name.len()\n    }\n}\npub enum Kind {\n    A,\n}\n";
    let a = r#"mod common;
use common::files;
use common::load as read;

#[test]
fn starred() {
    use app::Kind::*;
    let _ = A;
    assert!(files("src") > 0);
}

#[test]
fn held() {
    let files = common::files;
    assert!(files("src") > 0);
}

mod inner {
    use super::*;
    #[test]
    fn hidden() {
        use app::names::*;
        assert_eq!(read("src/lib.rs"), 10);
        assert!(files("src") > 0);
    }
}
"#;
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        ("rs/src/lib.rs", library),
        ("rs/tests/common/mod.rs", common),
        ("rs/tests/a.rs", a),
    ]);
    let (data, _) = import(&dir);
    let found = findings(&data);
    for line in [9, 15, 24] {
        has(
            &found,
            &format!("tests/a.rs:{line} walks a directory that does not have the same files"),
        );
    }
    has(&found, "tests/a.rs:23 a string names a Rust file");
    let (_, _, all) = shibac(&dir.path().join("out"), &["test"]);
    assert!(all.contains("3 passed; 0 failed"), "{all}");
    // Only the function knows that it is a file of the project.
    let main = "use std::path::Path;\nenum Kind {\n    A,\n}\nfn there(name: &str) -> bool {\n    Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"src\").join(name).exists()\n}\nfn main() {\n    use Kind::*;\n    let _ = A;\n    println!(\"{}\", there(\"main.rs\"));\n}\n";
    let dir = tree(&[("rs/Cargo.toml", MANIFEST), ("rs/src/main.rs", main)]);
    let found = findings(&import(&dir).0);
    has(&found, "src/main.rs:11 a string names a Rust file");
}

/// Each branch that may give the name is changed, and what is not followed is reported.
#[test]
fn a_name_that_is_chosen_is_changed_in_each_branch() {
    let main = r#"mod names;
use std::path::{Path, PathBuf};
const NAMES: &str = "names.rs";
fn src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}
fn there(name: &str) -> bool {
    src().join(name).exists()
}
fn first(name: &'static str) -> &'static str {
    name
}
fn number(n: usize) -> bool {
    there(match n {
        0 => "main.rs",
        1 => {
            let own = "names.rs";
            own
        }
        2 if n > 5 => "gone.rs",
        n => {
            if n == 2 {
                NAMES
            } else {
                "gone.rs"
            }
        }
    })
}
fn main() {
    let many = std::env::args().count();
    println!("{}", there(if many > 9 { "a" } else { "main.rs" }));
    println!("{}", there(if many > 9 { "a" } else if many > 8 { "b" } else { &NAMES }));
    println!("{} {} {} {}", number(0), number(1), number(2), number(3));
    let name = if many > 9 { "main.rs" } else { "names.rs" };
    println!("{}", src().join(name).is_file());
    println!("{}", std::fs::metadata(if many > 9 { src() } else { src().join("main.rs") }).is_ok());
    println!("{}", if many > 9 { "main.rs" } else { "names.rs" });
    println!("{}", there(first("main.rs")));
    println!("{}", there(if many > 9 { "a" } else { first("names.rs") }));
}
"#;
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        ("rs/src/main.rs", main),
        ("rs/src/names.rs", "pub fn x() {}\n"),
    ]);
    let (data, _) = import(&dir);
    let found = findings(&data);
    for line in [39, 40] {
        has(
            &found,
            &format!("src/main.rs:{line} a string names a Rust file"),
        );
    }
    let left = |line: &usize| {
        let one = format!("src/main.rs:{line} a string names a Rust file");
        found.iter().any(|found| found.contains(&one))
    };
    assert_eq!((1..=41).filter(left).collect::<Vec<_>>(), [39, 40]);
    let (code, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert_eq!(code, 0, "{all}");
    let want = "true\ntrue\ntrue true true false\ntrue\ntrue\nnames.rs\nfalse\nfalse\n";
    assert!(all.contains(want), "{all}");
}

/// Below a directory that may be another, a name stays, and each string that a value which is not
/// followed may be is reported.
#[test]
fn a_name_below_a_chosen_directory_stays() {
    let a = r#"use std::path::{Path, PathBuf};
fn own() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}
fn load(here: bool, other: &Path, name: &str) -> String {
    let dir = if here { own() } else { other.to_path_buf() };
    std::fs::read_to_string(dir.join(name)).unwrap()
}
fn root(other: Option<PathBuf>) -> usize {
    let root = match other {
        Some(dir) => dir,
        None => own(),
    };
    std::fs::read_to_string(root.join("lib.rs")).unwrap().len()
}
fn branch(here: bool, other: &Path, name: &str) -> String {
    let path = if here { own().join(name) } else { other.join(name) };
    std::fs::read_to_string(path).unwrap()
}
fn arm(other: Option<&Path>, name: &str) -> String {
    std::fs::read_to_string(match other {
        Some(dir) => dir.join(name),
        None => own().join(name),
    })
    .unwrap()
}
fn made(here: bool, name: &str) -> String {
    let dir = if here { own() } else { own().join("made") };
    std::fs::read_to_string(dir.join(name)).unwrap()
}
#[test]
fn both_ways() {
    let dir = std::env::temp_dir().join(format!("both-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lib.rs"), "abc").unwrap();
    assert_eq!(branch(false, &dir, "lib.rs"), "abc");
    assert_eq!(arm(Some(&dir), "lib.rs"), "abc");
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::create_dir_all(own().join("made")).unwrap();
    std::fs::write(own().join("made").join("lib.rs"), "abc").unwrap();
    assert_eq!(made(false, "lib.rs"), "abc");
    std::fs::remove_dir_all(own().join("made")).unwrap();
}
#[test]
fn one_of_the_usual() {
    let mut n = 0;
    for dir in ["src", "benches"] {
        if Path::new(dir).join("lib.rs").exists() {
            n += 1;
        }
    }
    assert_eq!(n, 1);
}
fn same(a: &Path, b: &Path) -> bool {
    std::fs::read(a).unwrap().len() == std::fs::read(b).unwrap().len()
}
#[test]
fn compared() {
    let dir = std::env::temp_dir().join(format!("same-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["lib.rs"] {
        std::fs::write(dir.join("x"), "").unwrap();
        std::fs::copy(own().join(name), dir.join("lib.shiba")).unwrap();
        assert!(same(&dir.join(name.replace(".rs", ".shiba")), &own().join(name)));
    }
    for (dir, name) in [(own(), "lib.rs"), (dir.clone(), "x")] {
        assert!(dir.join(name).exists());
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
#[test]
fn only_one_way() {
    let dir = match own().exists() {
        true => own(),
        false => panic!("none"),
    };
    assert!(dir.join("lib.rs").exists());
}
#[test]
fn elsewhere() {
    let dir = std::env::temp_dir().join(format!("chosen-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lib.rs"), "abc").unwrap();
    assert_eq!(load(false, &dir, "lib.rs"), "abc");
    assert_eq!(root(Some(dir.clone())), 3);
    std::fs::remove_dir_all(&dir).unwrap();
}
"#;
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        ("rs/src/lib.rs", "pub fn x() {}\n"),
        ("rs/tests/a.rs", a),
    ]);
    let (data, _) = import(&dir);
    let found = findings(&data);
    for line in [14, 36, 37, 41, 84] {
        has(
            &found,
            &format!("tests/a.rs:{line} a string names a Rust file"),
        );
    }
    let (_, _, all) = shibac(&dir.path().join("out"), &["test"]);
    assert!(all.contains("5 passed; 0 failed"), "{all}");

    let main = r#"use std::path::Path;
const LIST: [&str; 2] = ["a", "main.rs"];
struct S;
impl S {
    const N: &str = "main.rs";
}
struct T;
impl T {
    const N: &str = "x";
}
fn there(name: &str) -> bool {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name).exists()
}
fn id(name: &str) -> &str {
    name
}
fn main() {
    let c = std::env::args().count() > 5;
    let f = if c { "x" } else { "main.rs" };
    println!("{}", there(id(f)));
    println!("{} {}", there(LIST[1]), there(S::N));
    println!("{}", there(&format!("{}", "main.rs")));
    let (g, _) = ("main.rs", 1);
    let h;
    if c {
        h = "x";
    } else {
        h = "main.rs";
    }
    let mut i = "main.rs";
    if c {
        i = "x";
    }
    println!("{} {} {}", there(g), there(h), there(i));
}
"#;
    let dir = tree(&[("rs/Cargo.toml", MANIFEST), ("rs/src/main.rs", main)]);
    let found = findings(&import(&dir).0);
    for line in [2, 5, 19, 22, 23, 28, 30] {
        has(
            &found,
            &format!("src/main.rs:{line} a string names a Rust file"),
        );
    }

    // Each `let` has the one before many times.
    let mut deep = "use std::path::Path;\nfn main() {\n    let n = std::env::args().count();\n    let a0 = \"main.rs\";\n".to_string();
    for one in 1..=8 {
        let branch = format!("if n > 1 {{ a{} }} else ", one - 1).repeat(20);
        deep.push_str(&format!("    let a{one} = {branch}{{ a{} }};\n", one - 1));
    }
    deep.push_str("    println!(\"{}\", Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"src\").join(a8).exists());\n}\n");
    let dir = tree(&[("rs/Cargo.toml", MANIFEST), ("rs/src/main.rs", &deep)]);
    let args = ["import", "rs", "out", "--no-check", "--json"];
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    has(&findings(&json["data"]), "src/main.rs:4 ");
    // It takes a quarter of a second, or without its limits practically for ever.
    assert!(used() < 60, "{} s of processor time", used());

    let names: String = (0..2000).map(|n| format!("\"n{n}.rs\", ")).collect();
    let reads = "    seen += usize::from(there(TABLE[seen]));\n".repeat(150);
    let table = format!("use std::path::Path;\nstatic TABLE: [&str; 2001] = [{names}\"main.rs\"];\nfn there(name: &str) -> bool {{\n    Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"src\").join(name).exists()\n}}\nfn main() {{\n    let mut seen = 0;\n{reads}    println!(\"{{seen}}\");\n}}\n");
    let dir = tree(&[("rs/Cargo.toml", MANIFEST), ("rs/src/main.rs", &table)]);
    let (code, json, all) = shibac(dir.path(), &args);
    assert_eq!(code, 0, "{all}");
    let found = findings(&json["data"]);
    // That it stopped, on a machine of any speed.
    has(&found, "src/main.rs:1 has more strings and names than");
    assert!(used() < 60, "{} s of processor time", used());
}

/// The processor time of the programs that this test started, in seconds: a busy machine does not
/// change it. Each test is a process of its own.
#[cfg(unix)]
fn used() -> i64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: it is given room for one `rusage`, whose every byte may be zero.
    let usage = unsafe {
        assert_eq!(
            libc::getrusage(libc::RUSAGE_CHILDREN, usage.as_mut_ptr()),
            0
        );
        usage.assume_init()
    };
    usage.ru_utime.tv_sec + usage.ru_stime.tv_sec
}

#[cfg(not(unix))]
fn used() -> i64 {
    0
}

/// The tests of a program that reads each row of a table, and those rows in the output.
fn rows(count: usize, list: &str, name: impl Fn(&str) -> String) -> (Vec<String>, Vec<String>) {
    let rows: String = (0..count)
        .map(|row| match row % 4 {
            0 => ("src", "lib.rs"),
            1 => ("src/net", "mod.rs"),
            2 => ("fixtures", "lib.rs"),
            _ => ("other", "mod.rs"),
        })
        .map(|(dir, file)| format!("    (\"{dir}\", {}),\n", name(file)))
        .collect();
    let reads = "        seen += usize::from(root.join(dir).join(name).exists());\n".repeat(10);
    let list = list.replace("ROWS", &rows);
    let test = format!("use std::path::Path;\n#[test]\nfn all() {{\n    let root = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\n    let mut seen = 0;\n    let table = {list};\n    for (dir, name) in table.iter() {{\n{reads}    }}\n    assert!(seen > 0);\n}}\n");
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        ("rs/src/lib.rs", "pub mod net;\n"),
        ("rs/src/net/mod.rs", "pub fn port() -> u16 { 80 }\n"),
        ("rs/tests/all.rs", &test),
    ]);
    let (data, files) = import(&dir);
    let rows = files["src/all_tests.shiba"].lines();
    let rows = rows.filter(|line| line.trim_start().starts_with("(\""));
    (
        findings(&data),
        rows.map(|row| row.trim().to_string()).collect(),
    )
}

/// Every row of a long table is judged by itself, as those of a short one are.
#[test]
fn a_long_table_is_judged_by_its_rows() {
    let plain = |name: &str| format!("\"{name}\"");
    let either = |name: &str| format!("if cfg!(unix) {{ \"{name}\" }} else {{ \"none\" }}");
    let list = "[\nROWS]";
    for (list, counts) in [(list, &[512][..]), ("vec![\nROWS]", &[600])] {
        let (_, short) = rows(4, list, plain);
        assert_eq!(short.len(), 4, "{short:?}");
        assert!(short[0].contains("lib.shiba"), "{short:?}");
        assert!(
            short[2].contains("lib.rs") && short[3].contains("mod.rs"),
            "{short:?}"
        );
        for &count in counts {
            let (found, long) = rows(count, list, plain);
            assert_eq!(long.len(), count);
            for (at, row) in long.iter().enumerate() {
                assert_eq!(*row, short[at % 4], "row {at} of {count} in {list}");
            }
            // The third row, and the last like it.
            for row in [2, (count - 3) / 4 * 4 + 2] {
                has(&found, &format!("tests/all.rs:{} a string names", row + 7));
            }
        }
    }
    let (_, short) = rows(4, list, either);
    let (_, long) = rows(60, list, either);
    for (at, row) in long.iter().enumerate() {
        assert_eq!(*row, short[at % 4], "row {at}");
    }
}

/// `cfg!` in a function picks a value, not where it ends.
#[test]
fn a_function_that_asks_for_the_system_is_followed() {
    let source = r#"use std::path::PathBuf;
fn src() -> PathBuf {
    let _ = if cfg!(windows) { "b" } else { "a" };
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}
#[test]
fn reads() {
    assert!(src().join("lib.rs").exists());
}
"#;
    let dir = tree(&[("rs/Cargo.toml", MANIFEST), ("rs/src/lib.rs", source)]);
    let (_, files) = import(&dir);
    let text = &files["src/lib.shiba"];
    assert!(text.contains("\"lib.shiba\""), "{text}");
}

const PATHS: &str = r#"use std::path::{Path, PathBuf};
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}
pub fn src() -> PathBuf {
    root().join("src")
}
"#;

/// What a program reads of its own source by a way that is less direct: the new name, or a line
/// in `PORT.md`.
#[test]
fn a_program_that_reads_its_source_in_other_ways() {
    let main = r#"mod one;
mod paths;
use paths::root;
use std::path::Path;

fn here() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}
fn numbered() -> bool {
    let mut all = true;
    for (_, (dir, name)) in [("src", "one.rs"), ("src", "paths.rs")].iter().enumerate() {
        all &= Path::new(env!("CARGO_MANIFEST_DIR")).join(dir).join(name).exists();
    }
    all
}
fn mapped() -> bool {
    ["none.rs", "one.rs"].iter().map(|n| here().join(n)).any(|p| p.exists())
}
fn other_file() -> bool {
    paths::src().join("one.rs").exists()
}
fn assigned(first: &Path) -> bool {
    let (mut dir, mut name) = (first.to_path_buf(), "one.rs");
    let old = dir.join(name).exists();
    (dir, name) = (here(), "paths.rs");
    old | dir.join(name).exists()
}
fn built(name: &str) -> bool {
    root().join("src").join(format!("{name}.rs")).exists()
}
fn ended(name: &str) -> bool {
    root().join("src").join(name).with_extension("rs").exists()
}
fn split() -> bool {
    let parts = "src/one.rs,src/paths.rs".split(',');
    parts.map(|part| root().join(part)).all(|part| part.exists())
}
fn main() {
    println!("{}", numbered());
    println!("{} {} {}", mapped(), other_file(), assigned(Path::new("/none")));
    println!("{} {} {}", built("one"), ended("one"), split());
    println!("{}", "other.rs".len());
    println!("one.rs {}", if built("two") { "one.rs" } else { "paths.rs" });
}
"#;
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        ("rs/src/main.rs", main),
        ("rs/src/one.rs", "pub fn one() -> i32 { 1 }\n"),
        ("rs/src/paths.rs", PATHS),
    ]);
    let (data, files) = import(&dir);
    let found = findings(&data);
    let text = &files["src/main.shiba"];
    let new = "(\"src\", \"one.shiba\"), (\"src\", \"paths.shiba\")";
    assert!(text.contains(new), "{text}");
    for line in [17, 20, 23, 25, 29, 35] {
        has(
            &found,
            &format!("src/main.rs:{line} a string names a Rust file"),
        );
    }
    has(&found, "src/main.rs:32 looks for files that end in `rs`");
    // What is only printed.
    for line in [42, 43] {
        let one = format!("src/main.rs:{line} ");
        assert!(
            !found.iter().any(|found| found.starts_with(&one)),
            "{found:?}"
        );
    }
    let (_, _, all) = shibac(&dir.path().join("out"), &["run"]);
    assert!(all.starts_with("true\n"), "{all}");
}

/// A name below a directory of the user is left, whatever gives the directory.
#[test]
fn names_below_a_directory_that_may_be_another_stay() {
    let main = r#"mod env;
mod one;
use std::path::{Path, PathBuf};

const FILES: [&str; 2] = ["one.rs", "main.rs"];

fn early(out: &Path, fresh: bool) -> usize {
    let all = ["one.rs"].iter().map(|n| {
        if fresh {
            return out.join(n);
        }
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src").join(n)
    });
    all.filter(|p| p.exists()).count()
}
fn picked(wanted: &str) -> bool {
    FILES.iter().any(|n| *n == wanted && env::temp_dir().join(n).exists())
}
fn data() -> PathBuf {
    #[cfg(any(unix, windows))]
    {
        std::env::temp_dir()
    }
    #[cfg(not(any(unix, windows)))]
    {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
    }
}
fn main() {
    let _ = (early(Path::new("/none"), true), picked("one.rs"));
    println!("{}", data().join("one.rs").exists());
    println!("{}", std::env::temp_dir().join("one.rs").exists());
}
"#;
    let other = r#"pub fn temp_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}
"#;
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        ("rs/src/main.rs", main),
        ("rs/src/one.rs", "pub fn one() -> i32 { 1 }\n"),
        ("rs/src/env.rs", other),
    ]);
    let (data, files) = import(&dir);
    let text = &files["src/main.shiba"];
    assert!(!text.contains(".shiba\""), "{text}");
    let found = findings(&data);
    for line in [5, 8, 30, 31] {
        has(
            &found,
            &format!("src/main.rs:{line} a string names a Rust file"),
        );
    }
}

/// A directory in one file and a name in another, and an extension on a line of its own.
#[test]
fn names_apart_from_their_directory_are_listed_once() {
    let main = r#"mod io;
mod one;
fn main() {
    println!("{}", io::there("one.rs"));
    let ends = std::path::Path::new("one.txt")
        .extension()
        .and_then(|one| one.to_str())
        == Some("rs");
    println!("{ends}");
}
"#;
    let io = "pub fn there(name: &str) -> bool {\n    std::path::Path::new(\"src\").join(name).exists()\n}\n";
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        ("rs/src/main.rs", main),
        ("rs/src/one.rs", "pub fn one() -> i32 { 1 }\n"),
        ("rs/src/io.rs", io),
    ]);
    let found = findings(&import(&dir).0);
    has(&found, "src/main.rs:4 a string names a Rust file");
    let ends = found.iter().filter(|one| one.contains("end in `rs`"));
    assert_eq!(ends.count(), 1, "{found:?}");
}

/// The directory may be in the string with the hole.
#[test]
fn a_directory_before_a_hole_counts() {
    for (string, told) in [
        ("src/{name}.rs", true),
        ("./src/{name}.rs", true),
        ("src/{name}.txt", false),
        ("{name}.rs", false),
        ("other/{name}.rs", false),
    ] {
        let main = format!(
            "mod one;\nfn main() {{\n    let name = \"one\";\n    let path = format!(\"{string}\");\n    println!(\"{{}}\", std::path::Path::new(&path).exists());\n    println!(\"{{}}\", \"rs\");\n}}\n"
        );
        let dir = tree(&[
            ("rs/Cargo.toml", MANIFEST),
            ("rs/src/main.rs", &main),
            ("rs/src/one.rs", "pub fn one() -> i32 { 1 }\n"),
        ]);
        let found = findings(&import(&dir).0);
        let left: Vec<_> = found
            .iter()
            .filter(|one| one.contains("Rust file") || one.contains("end in `rs`"))
            .collect();
        assert_eq!(left.len(), usize::from(told), "{string}: {found:?}");
        assert!(left.iter().all(|one| one.starts_with("src/main.rs:4 ")));
    }
}

/// A program that never asks where its source is has such names as data.
#[test]
fn names_of_files_that_are_data_are_not_listed() {
    let main = r#"mod one;
fn kind(name: &str) -> &'static str {
    match name {
        "one.rs" | "main.rs" => "ours",
        _ if name.ends_with(".md") => "text",
        _ => "other",
    }
}
fn main() {
    let name = std::env::args().nth(1).unwrap_or("main.rs".to_string());
    println!("{} {}", kind(&name), format!("{name}.rs"));
    println!("{}", one::one());
}
"#;
    let dir = tree(&[
        ("rs/Cargo.toml", MANIFEST),
        ("rs/src/main.rs", main),
        ("rs/src/one.rs", "pub fn one() -> i32 { 1 }\n"),
    ]);
    let (data, files) = import(&dir);
    assert!(files["src/main.shiba"].contains("\"one.rs\" | \"main.rs\""));
    let found = findings(&data);
    let listed = found
        .iter()
        .find(|one| one.contains("Rust file") || one.contains("end in `rs`"));
    assert_eq!(listed, None, "{found:?}");
}
