//! `shibac fix --test <command>`: a pass that breaks the command is reverted.

use std::fs;
use std::path::Path;

fn shibac(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run shibac");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

const PROGRAM: &str =
    "fn main() {\n    let mut i = 0\n    while i < 3 {\n        i = i + 1\n    }\n    \
                       println(\"{}\", i)\n}\n";

fn package() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(dir.path().join("src/main.shiba"), PROGRAM).expect("main");
    dir
}

#[test]
fn a_failing_command_reverts_the_whole_pass() {
    let dir = package();
    let (code, out, err) = shibac(dir.path(), &["fix", "--test", "exit 1", "--json"]);
    assert_ne!(code, 0, "{out}{err}");
    let after = fs::read_to_string(dir.path().join("src/main.shiba")).expect("main");
    assert_eq!(after, PROGRAM, "every fix was reverted");
    let value: serde_json::Value = serde_json::from_str(out.trim()).expect("one object");
    assert_eq!(value["data"]["reverted"], true, "{out}");
}

#[test]
fn a_passing_command_keeps_the_fixes() {
    let dir = package();
    let (code, out, err) = shibac(dir.path(), &["fix", "--test", "true"]);
    assert_eq!(code, 0, "{out}{err}");
    let after = fs::read_to_string(dir.path().join("src/main.shiba")).expect("main");
    assert_ne!(after, PROGRAM, "the pass was applied");
    assert!(after.contains("i += 1"), "{after}");
}

const TRUNCATING: &str = "const UNSPECIFIED: &str = \"unspecified\"

struct AppError {
    code: &'static str
    message: String
}

impl AppError {
    fn new(code: &'static str, message: String) -> AppError {
        AppError { code: code, message: message }
    }
}

fn first(x: u64) -> Result<u32, AppError> {
    Ok(x as u32)
}

fn second(x: i64) -> Result<u8, AppError> {
    Ok(x as u8)
}

fn third(x: usize) -> Result<i32, AppError> {
    Ok(x as i32)
}

fn main() {
    println(\"{} {} {}\", first(1).is_ok(), second(2).is_ok(), third(3).is_ok())
}
";

/// `Err(e) => return Err(C(e))` is `.map_err(C)?` — the path itself,
/// with no closure around it. Pins the applied text, since the UI fixture's
/// empty `//~ fix:` only compares the first (empty) edit.
#[test]
fn map_err_shorthand_rewrites_the_arm_without_a_closure() {
    let dir = package();
    fs::write(dir.path().join("src/main.shiba"), MAP_ERR).expect("main");
    let (code, out, err) = shibac(dir.path(), &["fix"]);
    assert_eq!(code, 0, "{out}{err}");
    let after = fs::read_to_string(dir.path().join("src/main.shiba")).expect("main");
    assert!(after.contains("get().map_err(E::Network)?"), "{after}");
    assert!(!after.contains("map_err(fn("), "{after}");
    assert!(!after.contains("return Err"), "{after}");
    let (code, out, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0, "{out}{err}");
}

const MAP_ERR: &str = "enum E {
    Network(String)
}

fn get() -> Result<i32, String> {
    Ok(1)
}

fn go() -> Result<i32, E> {
    let r = match get() {
        Ok(v) => v
        Err(e) => return Err(E::Network(e))
    }
    Ok(r)
}

fn main() {
    println(\"{}\", go().is_ok())
}
";

/// Three sites get one inserted `From` impl, then three `try_from(x)?`.
#[test]
fn as_truncating_inserts_one_impl_then_rewrites_every_site() {
    let dir = package();
    let main = dir.path().join("src/main.shiba");
    fs::write(&main, TRUNCATING).expect("main");
    // Only when asked: the code may mean what `as` gives.
    let (code, out, err) = shibac(dir.path(), &["fix"]);
    assert_eq!(code, 0, "{out}{err}");
    let after = fs::read_to_string(&main).expect("main");
    assert_eq!(after.matches(" as ").count(), 3, "{after}");
    let (code, out, err) = shibac(dir.path(), &["fix", "--likely", "as_truncating"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        !out.contains("took back") && !err.contains("took back"),
        "{out}{err}"
    );
    let after = fs::read_to_string(dir.path().join("src/main.shiba")).expect("main");
    let header = "impl From<std::num::TryFromIntError> for AppError {";
    assert_eq!(after.matches(header).count(), 1, "{after}");
    assert!(
        after.contains("AppError::new(UNSPECIFIED, why.to_string())"),
        "{after}"
    );
    assert_eq!(after.matches("::try_from(x)?").count(), 3, "{after}");
    assert!(!after.contains(" as "), "{after}");
    let (code, out, err) = shibac(dir.path(), &["check"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(!format!("{out}{err}").contains("warning"), "{out}{err}");
}
