//! Every saved fuzz finding states what it does now, and then does it.
//!
//! `check_implies_build` asserts only that a program `check` accepts also
//! builds, so a finding whose diagnostic changed — or whose wrong answer
//! became a different wrong answer — still passed. Each file here names its
//! outcome, and a program that checks clean is built and run.

use crate::pool;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use shiba_driver::{Emit, Options, PackageSource, Session, StdCache};

/// What each saved finding does now. `None`: it checks clean, then builds,
/// runs, prints nothing and exits 0.
const EXPECTED: &[(&str, Option<&[&str]>)] = &[
    ("fz_bodyless_fn_codegen_panic.shiba", Some(&["E0010"])),
    ("fz_endless_type_in_call.shiba", Some(&["E0409", "E0723"])),
    ("fz_endless_type_layout.shiba", Some(&["E0409", "E0723"])),
    ("fz_growing_dyn_type.shiba", Some(&["E0409", "E0723"])),
    (
        "fz_impl_type_without_value.shiba",
        Some(&["E0010", "E0740"]),
    ),
    ("fz_impl_without_const.shiba", Some(&["E0010", "E0740"])),
    ("fz_impl_without_method.shiba", Some(&["E0010", "E0740"])),
    (
        "fz_impl_without_opaque_method.shiba",
        Some(&["E0010", "E0740"]),
    ),
    (
        "fz_impl_without_type.shiba",
        Some(&["E0010", "E0741", "E0740"]),
    ),
    (
        "fz_impl_without_type_unresolved.shiba",
        Some(&["E0409", "E0741", "E0740"]),
    ),
    (
        "fz_projection_field_layout.shiba",
        Some(&["E0010", "E0744"]),
    ),
    ("fz_two_phase_in_loop.shiba", None),
    // One for each operand; `W0006` fixes that lead to the next one keep it out of tests/ui.
    ("late_operand_with_a_ref.shiba", Some(&["E0710"; 9])),
];

fn fixtures() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fuzz_found");
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|why| panic!("{}: {why}", dir.display()))
        .map(|entry| entry.expect("read the directory").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "shiba"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "{} holds no fixture", dir.display());
    paths
}

#[test]
fn every_saved_finding_still_does_what_it_was_saved_for() {
    if crate::pool::filtered() {
        return;
    }
    // A new finding has to say what it does, so it cannot be dropped in
    // without anyone looking at the outcome.
    for path in fixtures() {
        let name = path.file_name().expect("a name").to_string_lossy();
        assert!(
            EXPECTED.iter().any(|(known, _)| *known == name),
            "{name}: no entry in EXPECTED"
        );
    }
    pool::for_each(&fixtures(), |fixture| check(fixture));
}

/// Compile `text` in a one-file package; the codes it reports.
fn codes(text: &str, emit: Emit, dir: &Path) -> (Vec<String>, Option<PathBuf>) {
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(src.join("main.shiba"), text).expect("write the fixture");
    let mut package = PackageSource::load("fixture", dir).expect("load the fixture");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let mut session = Session::new(Options {
        root: dir.to_path_buf(),
        out_dir: dir.join("out"),
        emit,
        ..Options::default()
    });
    session.share_std(StdCache::global());
    let artifacts = session.compile_package(&package).ok();
    let codes = session
        .diagnostics()
        .iter()
        .filter(|diag| diag.severity == shiba_diag::Severity::Error)
        .map(|diag| diag.code.to_string())
        .collect();
    (codes, artifacts.and_then(|artifacts| artifacts.output))
}

fn check(fixture: &Path) {
    let name = fixture.file_name().expect("a name").to_string_lossy();
    let want = EXPECTED
        .iter()
        .find(|(known, _)| *known == name)
        .unwrap_or_else(|| panic!("{name}: no entry in EXPECTED"))
        .1;
    let text = fs::read_to_string(fixture).expect("read the fixture");
    let dir = tempfile::tempdir().expect("tempdir");
    let (found, _) = codes(&text, Emit::Check, dir.path());
    let Some(want) = want else {
        assert!(
            found.is_empty(),
            "{name}: it checks clean no more: {found:?}"
        );
        let (_, binary) = codes(&text, Emit::Exe, dir.path());
        let binary = binary.unwrap_or_else(|| panic!("{name}: no program was linked"));
        let child = Command::new(&binary)
            .output()
            .unwrap_or_else(|why| panic!("{name}: {why}"));
        assert_eq!(
            (
                String::from_utf8_lossy(&child.stdout).as_ref(),
                child.status.code()
            ),
            ("", Some(0)),
            "{name}: the program does not run the way it was saved to"
        );
        return;
    };
    assert_eq!(
        want,
        found.as_slice(),
        "{name}: the finding no longer reports the codes it was saved for"
    );
    let (_, binary) = codes(&text, Emit::Exe, dir.path());
    assert!(binary.is_none(), "{name}: a refused program was built");
}
