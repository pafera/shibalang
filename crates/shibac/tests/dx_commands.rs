//! `shibac add`, `remove` and `doc`.

use std::fs;
use std::path::Path;

use serde_json::Value;
use tempfile::TempDir;

fn shibac(dir: &Path, args: &[&str]) -> (i32, Value, String) {
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run shibac");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let value = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (output.status.code().unwrap_or(-1), value, stdout)
}

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

fn workspace() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "shiba.toml",
        "# the app\n[package]\nname = \"app\"\nversion = \"0.1.0\"\ndescription = \"An app\"\n",
    );
    write(dir.path(), "src/main.shiba", "fn main() {\n    return\n}\n");
    write(
        dir.path(),
        "left/shiba.toml",
        "[package]\nname = \"left\"\nversion = \"0.1.0\"\n",
    );
    write(
        dir.path(),
        "left/src/lib.shiba",
        "/// Adds one.\n///\n/// Second paragraph.\npub fn one(x: i32) -> i32 {\n    return x + 1\n}\n",
    );
    dir
}

#[test]
fn add_and_remove_edit_the_manifest_and_lockfile() {
    let dir = workspace();
    let (code, value, out) = shibac(dir.path(), &["add", "left", "--path", "left", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(value["data"]["name"], "left");
    let manifest = fs::read_to_string(dir.path().join("shiba.toml")).expect("read");
    assert!(manifest.starts_with("# the app\n"), "{manifest}");
    assert!(
        manifest.contains("left = { path = \"left\" }"),
        "{manifest}"
    );
    let lock = fs::read_to_string(dir.path().join("shiba.lock")).expect("lockfile");
    assert!(lock.contains("left"), "{lock}");
    let (code, _, out) = shibac(dir.path(), &["check", "--locked", "--json"]);
    assert_eq!(code, 0, "{out}");

    let (code, value, out) = shibac(dir.path(), &["remove", "left", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(value["ok"], true);
    let manifest = fs::read_to_string(dir.path().join("shiba.toml")).expect("read");
    assert!(!manifest.contains("left"), "{manifest}");
    let lock = fs::read_to_string(dir.path().join("shiba.lock")).expect("lockfile");
    assert!(!lock.contains("left"), "{lock}");

    let (code, value, _) = shibac(dir.path(), &["remove", "left", "--json"]);
    assert_eq!(code, 2);
    assert_eq!(value["ok"], false);
}

#[test]
fn add_rejects_bad_names_and_paths() {
    let dir = workspace();
    let before = fs::read_to_string(dir.path().join("shiba.toml")).expect("read");
    for args in [
        ["add", "std", "--path", "left"],
        ["add", "Left", "--path", "left"],
        ["add", "left", "--path", "missing"],
        ["add", "other", "--path", "left"],
    ] {
        let (code, value, out) =
            shibac(dir.path(), &[args[0], args[1], args[2], args[3], "--json"]);
        assert_eq!(code, 2, "{args:?}: {out}");
        assert_eq!(value["ok"], false);
    }
    let after = fs::read_to_string(dir.path().join("shiba.toml")).expect("read");
    assert_eq!(after, before);
}

/// `add --path` is relative to the working directory, and what `shiba.toml`
/// records is relative to the package root.
#[test]
fn add_path_is_taken_from_the_working_directory() {
    let work = tempfile::tempdir().expect("tempdir");
    let root = work.path();
    write(
        root,
        "app/shiba.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    );
    write(root, "app/src/main.shiba", "fn main() {}\n");
    write(
        root,
        "lib/shiba.toml",
        "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n",
    );
    write(root, "lib/src/lib.shiba", "pub fn a() {}\n");
    write(
        root,
        "crate/shiba.toml",
        "[package]\nname = \"crate\"\nversion = \"0.1.0\"\n",
    );
    let sub = root.join("app/src");
    let (code, value, out) = shibac(&sub, &["add", "lib", "--path", "../../lib", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(value["data"]["path"], "../lib");
    let manifest = fs::read_to_string(root.join("app/shiba.toml")).expect("manifest");
    assert!(
        manifest.contains("lib = { path = \"../lib\" }"),
        "{manifest}"
    );
    let (code, value, out) = shibac(
        &sub,
        &["add", "crate", "--rust", "--path", "../../crate", "--json"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(value["data"]["path"], "../crate");
    let manifest = fs::read_to_string(root.join("app/shiba.toml")).expect("manifest");
    assert!(
        manifest.contains("crate = { path = \"../crate\" }"),
        "{manifest}"
    );
    // From the package root the same spelling still works.
    let (code, value, out) = shibac(
        root.join("app").as_path(),
        &["add", "lib", "--path", "../lib", "--json"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(value["data"]["path"], "../lib");
}

/// Registry configuration and token errors are usage errors (exit 2), not
/// "the compiler could not run" (exit 3).
#[test]
fn registry_errors_exit_two() {
    let dir = workspace();
    let home = tempfile::tempdir().expect("home");
    let home_path = home.path().to_str().expect("utf-8").to_string();
    // An empty token from a closed stdin.
    let output = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(["login", "--stdin", "--json"])
        .env("SHIBA_HOME", &home_path)
        .env("SHIBA_REGISTRY", "https://registry.invalid")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run shibac");
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let value: Value = serde_json::from_slice(&output.stdout).expect("json");
    assert_eq!(value["ok"], false);
    assert!(
        value["data"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("a token cannot be empty")),
        "{value}"
    );
    // A server that cannot be reached, and one that takes no packages.
    let env = [
        ("SHIBA_REGISTRY", "https://registry.invalid"),
        ("SHIBA_HOME", home_path.as_str()),
    ];
    for (args, why) in [
        (&["search", "zzz", "--json"][..], "could not be fetched"),
        (&["publish", "--json"][..], "file://"),
    ] {
        let output = crate::shibac_cmd()
            .current_dir(dir.path())
            .args(args)
            .envs(env.iter().copied())
            .output()
            .expect("run shibac");
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        let value: Value = serde_json::from_slice(&output.stdout).expect("json");
        assert_eq!(value["ok"], false, "{args:?}: {value}");
        assert!(
            value["data"]["message"]
                .as_str()
                .is_some_and(|m| m.contains(why)),
            "{args:?}: {value}"
        );
    }
    // A registry name with no `[registries.<name>]` entry.
    let output = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(["search", "x", "--registry", "nope", "--json"])
        .env("SHIBA_HOME", &home_path)
        .output()
        .expect("run shibac");
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let value: Value = serde_json::from_slice(&output.stdout).expect("json");
    assert!(
        value["data"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("no registry named `nope`")),
        "{value}"
    );
}

/// A registry index is untrusted: control bytes in a name, version or
/// description must not reach the terminal as an ANSI escape.
#[test]
fn search_hides_control_bytes_in_the_index() {
    let dir = workspace();
    let registry = tempfile::tempdir().expect("registry");
    let index = format!("file://{}", registry.path().display());
    let listing = serde_json::json!({
        "packages": [{
            "name": "evil",
            "description": "a \u{1b}[31mred\u{1b}[0m package",
            "latest": "0.1.0",
        }]
    });
    write(registry.path(), "index.json", &listing.to_string());
    let home = tempfile::tempdir().expect("home");
    let output = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(["search", "evil"])
        .env("SHIBA_REGISTRY", &index)
        .env("SHIBA_HOME", home.path())
        .output()
        .expect("run shibac");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("evil 0.1.0"), "{stdout}");
    assert!(!stdout.contains('\u{1b}'), "{stdout}");
    assert!(stdout.contains("a ?[31mred?[0m package"), "{stdout}");
}

#[test]
fn doc_writes_markdown_with_full_doc_comments() {
    let dir = workspace();
    let left = dir.path().join("left");
    let (code, value, out) = shibac(&left, &["doc", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(value["data"]["items"], 1);
    let text = fs::read_to_string(left.join("target/doc/left.md")).expect("doc file");
    assert!(text.starts_with("# left v0.1.0"), "{text}");
    assert!(text.contains("pub fn one(x: i32) -> i32"), "{text}");
    assert!(text.contains("Second paragraph."), "{text}");
}
