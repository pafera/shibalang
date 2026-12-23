//! A `#[export]` function reaches C through a shared library.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use shiba_driver::{Emit, Options, PackageSource, Session};

#[test]
fn a_c_program_calls_an_exported_function() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(
        src.join("main.shiba"),
        concat!(
            "#[export(name = \"shiba_add\")]\n",
            "pub fn add(a: i32, b: i32) -> i32 {\n",
            "    return a + b\n",
            "}\n",
        ),
    )
    .expect("write the library");
    let library = build(dir.path());
    let caller = dir.path().join("caller.c");
    fs::write(
        &caller,
        concat!(
            "#include <stdio.h>\n",
            "int shiba_add(int a, int b);\n",
            "int main(void) {\n",
            "    printf(\"%d\\n\", shiba_add(2, 3));\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .expect("write the caller");
    let binary = dir.path().join("caller");
    let compiled = Command::new("cc")
        .arg(&caller)
        .arg(&library)
        .arg("-o")
        .arg(&binary)
        .output()
        .expect("run cc");
    assert!(
        compiled.status.success(),
        "cc failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let run = Command::new(&binary).output().expect("run the caller");
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    assert_eq!("5\n", stdout, "the C caller printed the sum");
}

/// Build the package at `root` as a shared library and return its path.
fn build(root: &Path) -> PathBuf {
    let mut package = PackageSource::load("fixture", root).expect("load the fixture");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let mut session = Session::new(Options {
        root: root.to_path_buf(),
        out_dir: root.join("out"),
        emit: Emit::Cdylib,
        ..Options::default()
    });
    let artifacts = session
        .compile_package(&package)
        .unwrap_or_else(|why| panic!("{why}\n{}", session.render_diagnostics()));
    artifacts.output.expect("the library was linked")
}
