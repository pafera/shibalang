//! An artifact's name must not collide with a build directory: a package or
//! script named `c` links to `out_dir/c`, so the C objects must live elsewhere.

use std::fs;
use std::path::Path;
use std::process::Command;

use shiba_driver::{Emit, Options, PackageSource, Session};

#[test]
fn a_package_named_c_builds_and_runs() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(
        src.join("main.shiba"),
        "fn main() {\n    println(\"c\")\n    return\n}\n",
    )
    .expect("write");
    let mut package = PackageSource::load("c", dir.path()).expect("load the package");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let out = dir.path().join("out");
    let mut session = Session::new(Options {
        root: dir.path().to_path_buf(),
        out_dir: out.clone(),
        emit: Emit::Exe,
        ..Options::default()
    });
    let artifacts = session.compile_package(&package).expect("build");
    let exe = artifacts.output.expect("an executable");
    assert_eq!(exe, out.join(format!("c{}", std::env::consts::EXE_SUFFIX)));
    let run = Command::new(&exe).output().expect("run the program");
    assert_eq!(String::from_utf8_lossy(&run.stdout), "c\n");
}
