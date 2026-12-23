//! `scripts/codeport.sh` type-checks the port, and says so when it cannot.
//!
//! The port is shibacode, a large shiba program. The check stops a language
//! change that it no longer compiles.
//!
//! Each case builds a throwaway port beside a temp root: a `shiba.toml`, a
//! `src/main.shiba` that either checks or does not, and `SHIBAC` pointed at the
//! compiler under test.

use std::fs;
use std::path::Path;
use std::process::Command;

/// The directory holding `scripts/codeport.sh`.
fn root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Run the check against `port`, returning its exit code and both streams.
fn check(port: &Path) -> (i32, String) {
    let output = Command::new("sh")
        .arg("scripts/codeport.sh")
        .arg(port)
        .current_dir(root())
        .env("SHIBAC", env!("CARGO_BIN_EXE_shibac"))
        // `check` starts a daemon; a test must not leave one.
        .env("SHIBA_DAEMON", "0")
        // A `GATE_PORT` in this session must not win over the argument.
        .env_remove("GATE_PORT")
        .output()
        .expect("run scripts/codeport.sh");
    (
        output.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

/// A port at `dir` whose `src/main.shiba` is `source`.
fn port(dir: &Path, source: &str) {
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"port\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::write(dir.join("src/main.shiba"), source).expect("main");
}

#[test]
fn a_port_that_does_not_type_check_fails_the_gate() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("port");
    // E0409: no `missing` in scope.
    port(&dir, "fn main() {\n    println(\"{}\", missing())\n}\n");
    let (code, text) = check(&dir);
    assert_eq!(code, 1, "a broken port passed:\n{text}");
    assert!(
        text.contains("E0409"),
        "the first diagnostics are not shown:\n{text}"
    );
    assert!(
        text.contains("the port does not type-check"),
        "no verdict line:\n{text}"
    );
}

#[test]
fn a_clean_port_passes_the_gate() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("port");
    port(&dir, "fn main() {\n    println(\"ok\")\n}\n");
    let (code, text) = check(&dir);
    assert_eq!(code, 0, "a clean port failed:\n{text}");
    assert!(text.is_empty(), "a clean port said:\n{text}");
}

/// `check` updates the lockfile, which must be the mirror's own copy:
/// a link is refused, and would write to the port.
#[test]
#[cfg(unix)]
fn the_ports_own_lockfile_is_never_written() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("port");
    port(&dir, "fn main() {\n    println(\"ok\")\n}\n");
    let lock = dir.join("shiba.lock");
    let stale = "# stale\n";
    fs::write(&lock, stale).expect("lock");
    for run in 1..=2 {
        let (code, text) = check(&dir);
        assert_eq!(code, 0, "run {run}: a stale lock failed:\n{text}");
        assert_eq!(fs::read_to_string(&lock).expect("lock"), stale);
    }
}

#[test]
fn no_port_is_a_skip_not_a_failure() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // A directory with no `shiba.toml`: not a port, so nothing to check.
    let dir = tmp.path().join("absent");
    fs::create_dir_all(&dir).expect("dir");
    let (code, text) = check(&dir);
    assert_eq!(code, 0, "a missing port failed:\n{text}");
    assert!(text.contains("port check skipped"), "no skip line:\n{text}");
}

/// A port that needs the next release must pass the gate, which tests
/// the compiler under test against it.
#[test]
fn a_port_requiring_a_newer_compiler_passes_the_gate() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("port");
    port(&dir, "fn main() {\n    println(\"ok\")\n}\n");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"port\"\nversion = \"0.1.0\"\nshibac = \">=99.0.0\"\n",
    )
    .expect("manifest");
    let (code, text) = check(&dir);
    assert_eq!(code, 0, "a newer pin failed the gate:\n{text}");
    assert!(!text.contains("E1019"), "{text}");
}

/// `../shibalang/packages` in the port's manifest is the tree under
/// test, not a sibling of the port.
#[test]
fn the_port_reads_the_packages_of_the_tree_under_test() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("port");
    port(
        &dir,
        "use dep::one\n\nfn main() {\n    println(\"{}\", one())\n}\n",
    );
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"port\"\nversion = \"0.1.0\"\n\n[dependencies]\ndep = { path = \"../shibalang/packages/dep\" }\n",
    )
    .expect("manifest");
    // The tree under test: a root with `packages/dep`, not beside the port.
    let tree = tmp.path().join("tree");
    let dep = tree.join("packages/dep");
    fs::create_dir_all(dep.join("src")).expect("dep");
    fs::write(
        dep.join("shiba.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
    )
    .expect("dep manifest");
    fs::write(
        dep.join("src/lib.shiba"),
        "pub fn one() -> i32 {\n    1\n}\n",
    )
    .expect("dep lib");
    let output = Command::new("sh")
        .arg(root().join("scripts/codeport.sh"))
        .arg(&dir)
        .current_dir(root())
        .env("SHIBAC", env!("CARGO_BIN_EXE_shibac"))
        // `check` starts a daemon; a test must not leave one.
        .env("SHIBA_DAEMON", "0")
        .env("CODEPORT_ROOT", &tree)
        .env("CARGO_TARGET_DIR", tmp.path().join("target"))
        .env_remove("GATE_PORT")
        .output()
        .expect("run scripts/codeport.sh");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(0), "{text}");
}

/// Windows has no build-script sandbox, so a package with a `build.shiba` was E1014 there and
/// the gate could never pass.
#[cfg(windows)]
#[test]
fn a_port_with_a_build_script_passes_on_windows() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("port");
    port(&dir, "fn main() {\n    println(\"ok\")\n}\n");
    fs::write(dir.join("build.shiba"), "fn main() {}\n").expect("build script");
    let (code, text) = check(&dir);
    assert_eq!(code, 0, "{text}");
}

/// The scratch copy is remade on every run: the port is left whole, a directory it dropped is
/// dropped here too, and an edit between two runs is seen.
#[cfg(windows)]
#[test]
fn a_second_run_copies_afresh_and_leaves_the_port_whole() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("port");
    port(&dir, "fn main() {\n    println(\"ok\")\n}\n");
    fs::create_dir_all(dir.join("gone")).expect("dir");
    fs::write(dir.join("gone/keep.txt"), "keep").expect("file");
    assert_eq!(check(&dir).0, 0);
    assert_eq!(
        fs::read_to_string(dir.join("gone/keep.txt")).expect("kept"),
        "keep"
    );
    fs::remove_dir_all(dir.join("gone")).expect("remove");
    let (code, text) = check(&dir);
    assert_eq!(
        code, 0,
        "a directory the port dropped broke the copy:\n{text}"
    );
    port(&dir, "fn main() {\n    println(\"{}\", missing())\n}\n");
    let (code, text) = check(&dir);
    assert_eq!(code, 1, "a stale copy was checked:\n{text}");
}

/// Sourced by `ci.sh`, the check leaves the caller's EXIT trap.
#[cfg(unix)]
#[test]
fn a_sourced_check_keeps_the_callers_exit_trap() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("port");
    port(&dir, "fn main() {}\n");
    for (shibac, code) in [("true", 0), ("false", 1)] {
        let output = Command::new("sh")
            .args([
                "-c",
                "trap 'echo freed' EXIT; . scripts/codeport.sh; codeport_check \"$1\"",
                "scripts/ci.sh",
            ])
            .arg(&dir)
            .current_dir(root())
            .env("SHIBAC", shibac)
            .env("CODEPORT_ROOT", root())
            .env("CARGO_TARGET_DIR", tmp.path().join("target"))
            .env("TMPDIR", tmp.path())
            .env_remove("GATE_PORT")
            .output()
            .expect("sh");
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "freed\n");
    }
    let left = fs::read_dir(tmp.path()).expect("tmp").flatten();
    let left: Vec<_> = left
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("codeport."))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}
