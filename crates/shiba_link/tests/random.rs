//! The random generator of a thread, `runtime/shiba_rt/random.c`: `random.c` here is a program
//! that includes it, to look into its state and to make the system's source fail.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

#[test]
fn the_generator_of_a_thread_keeps_its_promises() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/random.c");
    let dir = tempfile::tempdir().expect("a directory");
    for flags in [&[][..], &["-DWITHOUT_APPLE"][..]] {
        let program = dir.path().join("random");
        let made = Command::new("cc")
            .args([
                "-std=gnu11",
                "-O2",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-pthread",
            ])
            .args(flags)
            .arg(&source)
            .arg("-o")
            .arg(&program)
            .status()
            .expect("run cc");
        assert!(made.success(), "{flags:?}");
        let ran = Command::new(&program).output().expect("run it");
        let told = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "{flags:?}: {} {told}", ran.status);
    }
}
