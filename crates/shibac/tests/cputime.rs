//! `scripts/cputime.py` counts a native program's CPU and its children's. Git Bash's `time` reads
//! about 0 for both, so a budget checked against it would always pass.

use std::path::Path;
use std::process::Command;

/// `python <code>` under `cputime.py`: the exit code and what it printed.
fn cputime(code: &str) -> (Option<i32>, String) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let output = Command::new("python")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/cputime.py"))
        .arg(tmp.path().join("out"))
        .arg(tmp.path().join("err"))
        .args(["python", "-c", code])
        .output()
        .expect("run cputime.py");
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.code(), text)
}

const BURN: &str = "import time\nwhile time.process_time() < 1.0: pass\n";

#[test]
fn a_child_and_its_child_are_both_counted() {
    let nested =
        format!("import subprocess, sys\nsubprocess.run([sys.executable, '-c', {BURN:?}])\n{BURN}");
    let (code, text) = cputime(&nested);
    assert_eq!(code, Some(0), "{text}");
    let spent: f64 = text.parse().expect("a number");
    assert!(
        (1.9..4.0).contains(&spent),
        "two seconds of work read {spent}"
    );
}

#[test]
fn the_commands_exit_code_is_kept() {
    assert_eq!(cputime("raise SystemExit(3)").0, Some(3));
}
