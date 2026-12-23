//! `scripts/probes.sh` checks the region probes' row set, not two counts.
//!
//! A count cannot tell a fixed row from a new
//! hole. Each disagreeing row must be listed in `allowed.txt` with its
//! reason, and a listed row that starts to agree must be deleted.
//!
//! `PROBES_DIR` points the script at a fake probe directory whose `run.py`
//! prints a fixed table, so no shibac is built or run here.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

/// A probe directory whose `run.py` prints `table`, and the script's root.
struct Fixture {
    _tmp: tempfile::TempDir,
    probes: PathBuf,
    root: PathBuf,
}

/// `rows` is the `rows=` line; `table` is the TSV body `run.py` prints.
fn fixture(rows: u32, table: &str) -> Fixture {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let root = tmp.path().join("root");
    let probes = root.join("tests/probes/region");
    fs::create_dir_all(root.join("scripts")).expect("scripts");
    for script in ["scripts/probes.sh", "scripts/winhost.sh"] {
        fs::copy(root_of().join(script), root.join(script)).expect("copy");
    }
    write(
        &probes,
        "run.py",
        &format!("import sys\nsys.stdout.write({table:?})\n"),
    );
    write(&probes, "ratchet.txt", &format!("rows={rows}\n"));
    Fixture {
        _tmp: tmp,
        probes,
        root,
    }
}

/// The checkout's `scripts/probes.sh`; named apart from [`root`] the fn.
fn root_of() -> PathBuf {
    root()
}

fn allow(fix: &Fixture, text: &str) {
    write(&fix.probes, "allowed.txt", text);
}

/// `(exit code, stdout, stderr)` of one `sh scripts/probes.sh <args>`.
fn run(fix: &Fixture, args: &[&str]) -> (i32, String, String) {
    let out = Command::new("sh")
        .args(["scripts/probes.sh"])
        .args(args)
        .env("PROBES_DIR", &fix.probes)
        .env("SHIBAC", "/bin/true")
        .current_dir(&fix.root)
        .output()
        .expect("run probes.sh");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Two rows that agree with their labels and one sound row that does not.
const ONE_HOLE: &str = "program\tlabel\tcur\na:k1\tsound\tok\nb:k2\tsound\tok\nc:r3\tunsound\tok\nd:k4\tsound\tregion:E0805\n";

#[test]
fn every_disagreement_listed_passes() {
    let fix = fixture(
        4,
        "program\tlabel\tcur\na:k1\tsound\tok\nb:r2\tunsound\tok\nc:r3\tunsound\tok\nd:k4\tsound\tregion:E0805\n",
    );
    allow(
        &fix,
        "# reason\nb:r2\tunsound\tF1\nc:r3\tunsound\tF2\nd:k4\tsound\tpre-regions\n",
    );
    let (code, out, err) = run(&fix, &[]);
    assert_eq!(code, 0, "stdout {out} stderr {err}");
    assert!(out.contains("rows=4"), "stdout {out}");
}

#[test]
fn a_new_unsound_ok_fails_naming_it() {
    let fix = fixture(3, ONE_HOLE);
    allow(&fix, "d:k4\tsound\tpre-regions\n");
    let (code, _out, err) = run(&fix, &[]);
    assert_eq!(code, 1, "stderr {err}");
    assert!(err.contains("new c:r3 unsound ok"), "stderr {err}");
}

#[test]
fn a_listed_row_that_now_agrees_fails_with_fixed() {
    let fix = fixture(
        3,
        "program\tlabel\tcur\na:k1\tsound\tok\nb:r2\tunsound\tregion:E0805\nc:r3\tunsound\tok\n",
    );
    // `b:r2` is listed as a hole but now agrees.
    allow(&fix, "b:r2\tunsound\tF1\nc:r3\tunsound\tF2\n");
    let (code, _out, err) = run(&fix, &[]);
    assert_eq!(code, 1, "stderr {err}");
    assert!(
        err.contains("fixed b:r2; delete it from allowed.txt"),
        "stderr {err}"
    );
}

#[test]
fn bless_drops_the_fixed_row_and_leaves_the_rest() {
    let fix = fixture(
        3,
        "program\tlabel\tcur\na:k1\tsound\tok\nb:r2\tunsound\tregion:E0805\nc:r3\tunsound\tok\n",
    );
    allow(
        &fix,
        "# keep this comment\nb:r2\tunsound\tF1\nc:r3\tunsound\tF2\n",
    );
    let (code, _out, err) = run(&fix, &["--bless"]);
    assert_eq!(code, 0, "stderr {err}");
    assert!(err.contains("bless dropped b:r2"), "stderr {err}");
    let left = fs::read_to_string(fix.probes.join("allowed.txt")).expect("read");
    assert!(left.contains("# keep this comment"), "{left}");
    assert!(!left.contains("b:r2"), "{left}");
    assert!(left.contains("c:r3\tunsound\tF2"), "{left}");
}

/// `--bless` deletes the rows that now agree and never adds one, so a
/// new hole is still a failure: exiting 0 there would let a hole in unseen.
#[test]
fn bless_with_a_new_row_fails_and_leaves_the_list() {
    let fix = fixture(
        2,
        "program\tlabel\tcur\na:k1\tsound\tok\na:r1\tunsound\tok\n",
    );
    allow(&fix, "# reason\n");
    let (code, _out, err) = run(&fix, &["--bless"]);
    assert_ne!(code, 0, "bless exited 0 over a new hole: stderr {err}");
    assert!(err.contains("new a:r1"), "stderr {err}");
    assert_eq!(
        fs::read_to_string(fix.probes.join("allowed.txt")).expect("read"),
        "# reason\n"
    );
}

#[test]
fn a_crash_fails() {
    let fix = fixture(
        3,
        "program\tlabel\tcur\na:k1\tsound\tok\nb:r2\tunsound\tcrash\nc:r3\tunsound\tok\n",
    );
    allow(&fix, "b:r2\tunsound\tF1\nc:r3\tunsound\tF2\n");
    let (code, _out, err) = run(&fix, &[]);
    assert_eq!(code, 1, "stderr {err}");
    assert!(err.contains("1 crashed"), "stderr {err}");
}

#[test]
fn fewer_rows_than_the_ratchet_fails() {
    let fix = fixture(
        5,
        "program\tlabel\tcur\na:k1\tsound\tok\nb:r2\tunsound\tok\nc:r3\tunsound\tok\nd:k4\tsound\tregion:E0805\n",
    );
    allow(
        &fix,
        "b:r2\tunsound\tF1\nc:r3\tunsound\tF2\nd:k4\tsound\tpre-regions\n",
    );
    let (code, _out, err) = run(&fix, &[]);
    assert_eq!(code, 1, "stderr {err}");
    assert!(err.contains("fewer programs than 5"), "stderr {err}");
}
