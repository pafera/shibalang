//! A lock is not freed while a panic still releases a leaked guard of it: `lock_free.c`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The C compiler, with what `build.rs` tells it on Windows.
fn compiler(runtime: &Path) -> Command {
    if !cfg!(windows) {
        let mut cc = Command::new("cc");
        cc.arg("-pthread");
        return cc;
    }
    let installed = std::env::var_os("ProgramFiles")
        .map(|dir| {
            PathBuf::from(dir)
                .join("LLVM")
                .join("bin")
                .join("clang.exe")
        })
        .filter(|path| path.is_file());
    let mut clang = installed.map_or_else(|| Command::new("clang"), Command::new);
    let win = runtime.join("win");
    clang.arg("-I").arg(win.join("include")).args([
        "-fms-runtime-lib=dll",
        "-include",
        "shiba_posix_names.h",
    ]);
    for entry in std::fs::read_dir(&win).expect("runtime/shiba_rt/win") {
        let path = entry.expect("an entry").path();
        if path.extension().is_some_and(|ext| ext == "c") {
            clang.arg(path);
        }
    }
    clang.args(shiba_link::WINDOWS_LIBS);
    // As in a real link: clang asks for the static CRT whatever the flag above says, and
    // `link.exe` cannot meet the runtime's imports with that.
    clang.args(["-Wl,-nodefaultlib:libcmt", "-Wl,-defaultlib:msvcrt"]);
    clang
}

#[test]
fn a_lock_is_not_freed_while_a_panic_releases_it() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let runtime = here.join("../../runtime/shiba_rt");
    let dir = tempfile::tempdir().expect("a directory");
    let program = dir.path().join("lock_free.exe");
    let made = compiler(&runtime)
        .args(["-std=gnu11", "-O2"])
        .arg(here.join("tests/lock_free.c"))
        .args(["rt.c", "heap.c", "watch.c", "net.c"].map(|name| runtime.join(name)))
        .arg("-o")
        .arg(&program)
        .status()
        .expect("run the C compiler");
    assert!(made.success());
    let ran = Command::new(&program).output().expect("run it");
    let told = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{} {told}", ran.status);
}
