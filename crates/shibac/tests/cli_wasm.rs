//! `shibac build|run --target wasm32-wasip1`, end to end. Needs `--features
//! llvm`; a test that needs wasi-sdk or `node` prints "skipped" and passes
//! without them.
#![cfg(feature = "llvm")]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

/// A package named `app` whose `src/main.shiba` is `main`.
fn package(main: &str) -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir(dir.path().join("src")).expect("src");
    fs::write(dir.path().join("src/main.shiba"), main).expect("main");
    dir
}

/// Run `shibac` in `dir` with extra environment variables.
fn shibac(dir: &Path, args: &[&str], env: &[(&str, &Path)]) -> Output {
    let mut command = crate::shibac_cmd();
    command.current_dir(dir).args(args);
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().expect("run shibac")
}

/// Whether wasi-sdk and `node` are both here; prints "skipped" when not.
fn toolchain() -> bool {
    if shiba_link::wasi_sdk().is_none() {
        eprintln!("skipped: no wasi-sdk (scripts/fetch-wasi-sdk.sh)");
        return false;
    }
    let node = std::env::var_os("SHIBA_NODE").unwrap_or_else(|| "node".into());
    let found = Command::new(node)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    if !found {
        eprintln!("skipped: no node");
    }
    found
}

#[test]
fn build_writes_a_wasm_module() {
    if !toolchain() {
        return;
    }
    let dir = package("fn main() {\n    println(\"hi\")\n    return\n}\n");
    let out = shibac(dir.path(), &["build", "--target", "wasm32-wasip1"], &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let wasm = dir.path().join("target/shiba/wasm32-wasip1/debug/app.wasm");
    let bytes = fs::read(&wasm).unwrap_or_else(|why| panic!("{}: {why}", wasm.display()));
    assert!(bytes.starts_with(b"\0asm"), "not a wasm module");
}

#[test]
fn run_passes_args_and_reports_the_exit_code() {
    if !toolchain() {
        return;
    }
    let dir = package(
        "use std::env\nuse std::process\n\nfn main() {\n    let args = env::args()\n    \
         println(\"{} {}\", args.len(), args[1])\n    process::exit(3)\n}\n",
    );
    let out = shibac(
        dir.path(),
        &["run", "--target", "wasm32-wasip1", "--", "hello"],
        &[],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "2 hello\n",
        "{stderr}"
    );
}

#[test]
fn a_thread_spawn_is_a_clean_p0007() {
    if !toolchain() {
        return;
    }
    let dir = package(
        "use std::thread\n\nfn main() {\n    let handle = thread::spawn(move fn() -> i32 { return 1 })\n    \
         println(\"{}\", handle.join().unwrap())\n    return\n}\n",
    );
    let out = shibac(dir.path(), &["run", "--target", "wasm32-wasip1"], &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(134), "{stderr}");
    assert!(stderr.contains("P0007"), "{stderr}");
    assert!(stderr.contains("not supported"), "{stderr}");
}

#[test]
fn a_missing_wasi_sdk_names_the_fetch_script() {
    let dir = package("fn main() {\n    return\n}\n");
    let home = tempfile::tempdir().expect("tempdir");
    let out = shibac(
        dir.path(),
        &["build", "--target", "wasm32-wasip1"],
        &[
            ("WASI_SDK_PATH", Path::new("/nonexistent")),
            ("HOME", home.path()),
            ("SHIBA_HOME", home.path()),
        ],
    );
    // Diagnostics go to stdout as JSON when it is not a terminal.
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{text}");
    assert!(text.contains("scripts/fetch-wasi-sdk.sh"), "{text}");
}
