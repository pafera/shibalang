//! `[resources]` in shiba.toml: files that `build` and `run` put beside the program.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tempfile::TempDir;

use crate::import::{shibac, tree};

/// Prints the file that its argument names, from beside the program.
const MAIN: &str = r#"fn main() {
    let program = std::env::current_exe().unwrap()
    let name = std::env::args().into_iter().nth(1).unwrap()
    let file = program.parent().unwrap().join(&name)
    println("{}", std::fs::read_to_string(&file).unwrap())
}
"#;

fn manifest(entries: &str) -> String {
    format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[resources]\n{entries}")
}

fn app(entries: &str) -> TempDir {
    let manifest = manifest(entries);
    tree(&[
        ("app/shiba.toml", &manifest),
        ("app/src/main.shiba", MAIN),
        ("app/data/one.txt", "one"),
        ("app/data/two.csv", "two"),
        ("app/data/in/three.txt", "three"),
        ("app/read.me", "read"),
        ("other/away.txt", "away"),
    ])
}

fn write(dir: &TempDir, path: &str, text: &str) {
    fs::write(dir.path().join(path), text).expect("write");
}

/// Everything under the output folder that no build makes by itself.
fn beside(dir: &TempDir) -> Vec<String> {
    let out = out(dir);
    let mut found = Vec::new();
    let mut left = vec![out.clone()];
    while let Some(at) = left.pop() {
        for entry in fs::read_dir(at).into_iter().flatten() {
            let path = entry.expect("entry").path();
            let name = path.strip_prefix(&out).expect("below").to_path_buf();
            let own = [
                "app",
                "app.exe",
                "app.panic.o",
                "app.pdb",
                "incremental",
                "lock-stamps.json",
            ];
            if own.iter().any(|own| name.starts_with(own)) {
                continue;
            }
            if path.is_dir() {
                left.push(path);
            } else {
                found.push(name.display().to_string().replace('\\', "/"));
            }
        }
    }
    found.sort();
    found
}

fn out(dir: &TempDir) -> PathBuf {
    dir.path().join("app/target/shiba/debug")
}

fn ok(dir: &TempDir, args: &[&str]) -> String {
    let (code, _, all) = shibac(&dir.path().join("app"), args);
    assert_eq!(code, 0, "{args:?}: {all}");
    all
}

fn refused(dir: &TempDir) -> String {
    let (code, json, all) = shibac(&dir.path().join("app"), &["build", "--json"]);
    assert_eq!(code, 1, "{all}");
    let first = &json["diagnostics"][0];
    assert_eq!(first["code"], "E1022", "{all}");
    let span = &first["spans"][0];
    assert!(
        span["file"]
            .as_str()
            .is_some_and(|file| file.ends_with("shiba.toml")),
        "{all}"
    );
    format!(
        "{}: {}",
        span["line"],
        first["message"].as_str().expect("message")
    )
}

#[test]
fn files_folders_and_patterns_go_beside_the_program() {
    let dir = app(concat!(
        "\"read.me\" = \"\"\n",
        "\"./data/one.txt\" = \"named-{target}{exe}\"\n",
        "\"data/two.csv\" = \"a/in-{target}-side/\"\n",
        "\"data\" = \"all\"\n",
        "\"data/*.txt\" = \"texts/\"\n",
        "\"data/**\" = \"./deep\"\n",
        "\"**/three.*\" = \"found\"\n",
    ));
    assert_eq!(
        ok(&dir, &["run", "--", "read.me"]).lines().next(),
        Some("read")
    );
    let host = beside(&dir);
    let named: Vec<&String> = host
        .iter()
        .filter(|name| name.starts_with("named-"))
        .collect();
    assert_eq!(named.len(), 1, "{host:?}");
    assert!(!named[0].contains('{') && named[0].ends_with(std::env::consts::EXE_SUFFIX));
    let triple = named[0]
        .trim_start_matches("named-")
        .trim_end_matches(std::env::consts::EXE_SUFFIX);
    let side = format!("a/in-{triple}-side/two.csv");
    assert!(host.contains(&side), "{host:?}");
    let rest: Vec<&str> = host
        .iter()
        .map(String::as_str)
        .filter(|name| name != named[0] && **name != side)
        .collect();
    assert_eq!(
        rest,
        [
            "all/in/three.txt",
            "all/one.txt",
            "all/two.csv",
            "deep/in/three.txt",
            "deep/one.txt",
            "deep/two.csv",
            "found/data/in/three.txt",
            "read.me",
            "texts/one.txt",
        ]
    );
}

#[test]
fn only_what_changed_is_copied_again() {
    let dir = app("\"data\" = \"data\"\n");
    ok(&dir, &["build"]);
    let time = |name: &str| {
        fs::metadata(out(&dir).join(name))
            .expect(name)
            .modified()
            .expect("time")
    };
    let source = |name: &str| dir.path().join("app").join(name);
    let of = |path: &Path| fs::metadata(path).expect("meta").modified().expect("time");
    assert_eq!(time("data/one.txt"), of(&source("data/one.txt")));

    // Another text of the same size and time shows that nothing is written.
    let there = out(&dir).join("data/one.txt");
    let was = of(&there);
    fs::write(&there, "ONE").expect("write");
    let file = fs::File::options().write(true).open(&there).expect("open");
    file.set_modified(was).expect("time");
    drop(file);
    ok(&dir, &["build"]);
    assert_eq!(fs::read_to_string(&there).expect("read"), "ONE");

    write(&dir, "app/data/one.txt", "new");
    let later = SystemTime::now() + Duration::from_secs(5);
    let file = fs::File::options()
        .write(true)
        .open(source("data/one.txt"))
        .expect("open");
    file.set_modified(later).expect("time");
    drop(file);
    write(&dir, "app/data/four.txt", "four");
    ok(&dir, &["build"]);
    assert_eq!(fs::read_to_string(&there).expect("read"), "new");
    assert_eq!(
        fs::read_to_string(out(&dir).join("data/four.txt")).expect("read"),
        "four"
    );
}

#[test]
fn an_entry_that_cannot_be_copied_is_an_error_in_the_manifest() {
    // On line 6 if the first entry is wrong.
    for (entries, why) in [
        (
            "\"none.txt\" = \"\"\n",
            "6: `none.txt` is not there: the package has no `none.txt`",
        ),
        ("\"tool-{target}\" = \"\"\n", "is not there"),
        ("\"data/*.png\" = \"\"\n", "6: `data/*.png` matches no file"),
        ("\"read.me/*\" = \"\"\n", "matches no file"),
        (
            "\"../other/away.txt\" = \"\"\n",
            "6: `../other/away.txt` leaves the package",
        ),
        ("\"/etc/hosts\" = \"\"\n", "leaves the package"),
        ("\"C:/x\" = \"\"\n", "without `\\` and `:`"),
        ("'data\\one.txt' = \"\"\n", "without `\\` and `:`"),
        ("\".\" = \"\"\n", "names no file or folder"),
        ("\"data/a**\" = \"\"\n", "`**` stands for folders"),
        ("\"{os}.txt\" = \"\"\n", "only `{target}` and `{exe}`"),
        (
            "\"read.me\" = \"../read.me\"\n",
            "6: `../read.me` leaves the folder of the program",
        ),
        (
            "\"read.me\" = \"a/../../b\"\n",
            "leaves the folder of the program",
        ),
        (
            "\"read.me\" = \"/tmp/read.me\"\n",
            "leaves the folder of the program",
        ),
        // What the names in braces leave counts, on every system alike.
        (
            "\"read.me\" = \".{exe}./x\"\n",
            "6: `.{exe}./x` leaves the folder of the program",
        ),
        (
            "\"read.me\" = \"{exe}/x\"\n",
            "6: `{exe}/x` leaves the folder of the program",
        ),
        (
            "\"read.me\" = \"a/.{exe}./../x\"\n",
            "leaves the folder of the program",
        ),
        (
            "\"read.me\" = \"a/{exe}/x\"\n",
            "is no name that every system has",
        ),
        (
            "\"read.me\" = \"{exe}\"\n",
            "leaves the folder of the program",
        ),
        (
            "\"read.me\" = \"a//x\"\n",
            "is no name that every system has",
        ),
        (
            "\"read.me\" = \"app.exe.\"\n",
            "is no name that every system has",
        ),
        ("\"read.me\" = \"C:x\"\n", "without `\\` and `:`"),
        (
            "\"read.me\" = \"{ex{target}e}\"\n",
            "only `{target}` and `{exe}`",
        ),
        (
            "\".{exe}./other/away.txt\" = \"\"\n",
            "6: `.{exe}./other/away.txt` leaves the package",
        ),
        ("\"{exe}/etc/hosts\" = \"\"\n", "leaves the package"),
        ("\"data/.{exe}./../other\" = \"\"\n", "leaves the package"),
        ("\"data/*{exe}*\" = \"\"\n", "`**` stands for folders"),
        ("\"read.me\" = \"*\"\n", "a place has no `*`"),
        ("\"read.me\" = \"app{exe}\"\n", "6: `app"),
        (
            "\"read.me\" = \"App.panic.o\"\n",
            "a name that the build itself uses",
        ),
        (
            "\"read.me\" = \"incremental/x\"\n",
            "a name that the build itself uses",
        ),
        (
            "\"read.me\" = \"Data\"\n\"data\" = \"data\"\n",
            "would be a folder and the file",
        ),
        (
            "\"data/one.txt\" = \"x\"\n\"read.me\" = \"X\"\n",
            "7: both `",
        ),
    ] {
        let found = refused(&app(entries));
        assert!(found.contains(why), "{entries}{found}");
    }
    // One file by two entries is one source.
    ok(
        &app("\"data/*\" = \"d\"\n\"data/one.txt\" = \"d/one.txt\"\n"),
        &["build"],
    );
}

#[test]
fn an_entry_of_the_wrong_kind_is_an_error() {
    let dir = app("\"read.me\" = 1\n");
    let (code, json, all) = shibac(&dir.path().join("app"), &["check", "--json"]);
    assert_eq!(
        (code, json["diagnostics"][0]["code"].as_str()),
        (1, Some("E1001")),
        "{all}"
    );
}

#[test]
fn a_dependency_copies_nothing() {
    let dir = app("");
    write(
        &dir,
        "app/shiba.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nlib = { path = \"../lib\" }\n",
    );
    fs::create_dir_all(dir.path().join("lib/src")).expect("mkdir");
    write(
        &dir,
        "lib/shiba.toml",
        &manifest("\"no.txt\" = \"\"\n").replace("app", "lib"),
    );
    write(&dir, "lib/src/lib.shiba", "pub fn f() {}\n");
    ok(&dir, &["build"]);
    assert_eq!(beside(&dir), Vec::<String>::new());
}

#[cfg(unix)]
#[test]
fn links_are_followed_in_the_package_only() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let dir = app("\"data\" = \"data\"\n");
    let at = |path: &str| dir.path().join(path);
    symlink(at("app/read.me"), at("app/data/link.txt")).expect("link");
    symlink("in", at("app/data/again")).expect("link");
    fs::set_permissions(at("app/data/one.txt"), fs::Permissions::from_mode(0o555)).expect("chmod");
    ok(&dir, &["build"]);
    let there = |name: &str| out(&dir).join("data").join(name);
    assert_eq!(fs::read_to_string(there("link.txt")).expect("read"), "read");
    assert!(!there("link.txt").is_symlink() && !there("again").is_symlink());
    assert_eq!(
        fs::read_to_string(there("again/three.txt")).expect("read"),
        "three"
    );
    let mode = fs::metadata(there("one.txt"))
        .expect("meta")
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111);
    // The time of the file is that of what the link leads to.
    write(&dir, "app/read.me", "read again");
    ok(&dir, &["build"]);
    assert_eq!(
        fs::read_to_string(there("link.txt")).expect("read"),
        "read again"
    );

    let away = at("app/data/away");
    for (to, why) in [
        (at("other/away.txt"), "leaves the package: a symbolic link"),
        (at("other"), "leaves the package: a symbolic link"),
        (at("app/data"), "has a link to a folder that it is in"),
        (at("gone"), "is not there"),
        (at("app/target/shiba/debug"), "a folder that a build makes"),
    ] {
        symlink(&to, &away).expect("link");
        let found = refused(&dir);
        assert!(found.contains(why), "{found}");
        fs::remove_file(&away).expect("remove");
    }

    // A folder of the output that leads elsewhere is not written to.
    fs::remove_dir_all(out(&dir).join("data")).expect("remove");
    symlink(at("app/data"), out(&dir).join("data")).expect("link");
    let found = refused(&dir);
    assert!(
        found.contains("is a symbolic link, which may leave"),
        "{found}"
    );
    // But a file there that is a link is replaced.
    fs::remove_file(out(&dir).join("data")).expect("remove");
    fs::create_dir(out(&dir).join("data")).expect("mkdir");
    symlink(at("other/away.txt"), there("two.csv")).expect("link");
    ok(&dir, &["build"]);
    assert_eq!(fs::read_to_string(there("two.csv")).expect("read"), "two");
    assert_eq!(
        fs::read_to_string(at("other/away.txt")).expect("read"),
        "away"
    );
}
