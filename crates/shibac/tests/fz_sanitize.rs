//! `--sanitize` links `ASan` and `UBSan`; a known-good fixture runs cleanly.

use std::fs;
use std::path::Path;
use std::process::Command;

fn fixture(name: &str) -> (String, String) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/run")
        .join(name);
    let text = fs::read_to_string(path).expect("read the fixture");
    let want: String = text
        .lines()
        .skip_while(|l| *l != "//! stdout:")
        .skip(1)
        .take_while(|l| l.starts_with("//!") && !l.starts_with("//! exit:"))
        .map(|l| format!("{}\n", l.strip_prefix("//! ").unwrap_or("")))
        .collect();
    (text, want)
}

fn package(main: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("write");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir");
    fs::write(dir.path().join("src/main.shiba"), main).expect("write");
    dir
}

fn run_sanitized(name: &str) {
    let (text, want) = fixture(name);
    let dir = package(&text);
    let out = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(["--sanitize", "run"])
        .output()
        .expect("run shibac");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{name}: {stderr}{:?}", out.stdout);
    assert!(
        !stderr.contains("Sanitizer") && !stderr.contains("runtime error"),
        "{stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{name}");
}

#[test]
fn a_sanitized_build_runs_known_good_fixtures_cleanly() {
    run_sanitized("box_drop.shiba");
    run_sanitized("vec_grow.shiba");
}

#[test]
fn the_sanitized_binary_is_linked_with_asan() {
    let dir = package("fn main() {}\n");
    let status = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(["--sanitize", "build"])
        .status()
        .expect("run shibac");
    assert!(status.success());
    let exe = dir.path().join("target/shiba/debug/app");
    let syms = Command::new("nm").arg(&exe).output().expect("nm");
    assert!(String::from_utf8_lossy(&syms.stdout).contains("__asan_init"));
}
