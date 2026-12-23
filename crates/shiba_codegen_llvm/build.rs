//! With the `llvm` feature, names the fix when no LLVM 23.1 is installed
//! (`llvm-sys`'s own message does not).

use std::path::Path;
use std::{env, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=LLVM_SYS_231_PREFIX");
    if env::var_os("CARGO_FEATURE_LLVM").is_none() || has_llvm() {
        return;
    }
    panic!(
        "\n\nshibac needs LLVM 23.1 to build (release builds use LLVM).\n\
         Install it: `brew install llvm@23` or `apt install llvm-23-dev`, and set \
         LLVM_SYS_231_PREFIX to its prefix if `llvm-config` is not on PATH.\n\
         Without LLVM: `cargo build --release -p shibac --no-default-features` \
         (`--release` then needs `backend = \"cranelift\"` in the profile).\n"
    );
}

fn has_llvm() -> bool {
    if let Some(prefix) = env::var_os("LLVM_SYS_231_PREFIX") {
        return Path::new(&prefix)
            .join(format!("bin/llvm-config{}", env::consts::EXE_SUFFIX))
            .exists();
    }
    let on_path = ["llvm-config-23", "llvm-config23", "llvm-config"]
        .iter()
        .any(|name| Command::new(name).arg("--version").output().is_ok());
    on_path
        || ["llvm@23", "llvm"].iter().any(|name| {
            Command::new("brew")
                .args(["--prefix", name])
                .output()
                .is_ok_and(|out| {
                    out.status.success()
                        && Path::new(String::from_utf8_lossy(&out.stdout).trim())
                            .join("bin/llvm-config")
                            .exists()
                })
        })
        || Path::new("/usr/lib/llvm-23/bin/llvm-config").exists()
}
