//! `ci.sh affected`: changed files select the tests they can affect.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn filter(files: &[&str]) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut child = Command::new("sh")
        .args(["scripts/ci.sh", "affected", "--print-filter"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run ci.sh");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(files.join("\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().expect("wait");
    assert!(out.status.success(), "affected failed on {files:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn changed_files_select_what_they_can_affect() {
    if crate::pool::filtered() {
        return;
    }
    let llvm = filter(&["crates/shiba_codegen_llvm/src/emit.rs"]);
    assert!(
        llvm.contains("rdeps(shiba_codegen_llvm)") && llvm.contains("not ("),
        "{llvm}"
    );
    assert!(llvm.contains("ui::"), "ui must be excluded: {llvm}");
    let typeck = filter(&["crates/shiba_typeck/src/lib.rs"]);
    assert_eq!(typeck, "(rdeps(shiba_typeck))");
    assert!(filter(&["tests/ui/a.shiba"]).contains("^ui::"));
    assert!(!filter(&["tests/ui/a.shiba"]).contains("rdeps"));
    assert_eq!(
        filter(&["packages/regex/src/lib.shiba"]),
        "(test(/^packages::canonical_and_green::regex$/))"
    );
    assert_eq!(filter(&["docs/notes.md"]), "NONE");
    assert_eq!(filter(&[]), "NONE");
    // Two files union their selections.
    let both = filter(&["packages/toml/a.shiba", "crates/shiba_fmt/src/lib.rs"]);
    assert!(
        both.contains("toml") && both.contains("rdeps(shiba_fmt)"),
        "{both}"
    );
    // Everything-selecting and unknown paths.
    for f in [
        "std/src/lib.shiba",
        "runtime/shiba_rt/rt.c",
        "crates/shiba_driver/src/lib.rs",
        "Cargo.lock",
        "mystery/x",
    ] {
        assert_eq!(filter(&[f]), "ALL", "{f}");
    }
    // One unknown path among known ones still selects everything.
    assert_eq!(filter(&["tests/ui/a.shiba", "mystery/x"]), "ALL");
}

/// New or changed run fixtures that exist run under node.
#[test]
fn changed_run_fixtures_select_the_wasm_run() {
    if crate::pool::filtered() {
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let wasm = |files: &[&str]| {
        let mut child = Command::new("python3")
            .args(["scripts/affected.py", "--wasm"])
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("run affected.py");
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(files.join("\n").as_bytes()).unwrap();
        drop(stdin);
        let out = child.wait_with_output().expect("wait");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    assert_eq!(
        wasm(&[
            "tests/run/all_caps_type_names.shiba",
            "tests/run/alloc_huge_request.shiba"
        ]),
        "all_caps_type_names,alloc_huge_request"
    );
    // Not a run fixture, or deleted.
    assert_eq!(
        wasm(&["tests/ui/a.shiba", "docs/a.md", "tests/run/gone.shiba"]),
        ""
    );
    assert_eq!(wasm(&[]), "");
}
