//! Builds the C runtime archive every linked program carries.

use std::env;
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let source = manifest.join("../../runtime/shiba_rt/rt.c");
    let entry = manifest.join("../../runtime/shiba_rt/entry.c");
    let thread = manifest.join("../../runtime/shiba_rt/thread.c");
    let net = manifest.join("../../runtime/shiba_rt/net.c");
    let watch = manifest.join("../../runtime/shiba_rt/watch.c");
    let heap = manifest.join("../../runtime/shiba_rt/heap.c");
    let random = manifest.join("../../runtime/shiba_rt/random.c");
    let bench = manifest.join("../../runtime/shiba_rt/bench.c");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    // Package-relative, so a seeded `target/` reruns for this tree's sources.
    for name in [
        "rt.c", "entry.c", "thread.c", "net.c", "watch.c", "heap.c", "random.c", "bench.c",
    ] {
        println!("cargo:rerun-if-changed=../../runtime/shiba_rt/{name}");
    }
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows(
            &out,
            [
                &source, &entry, &thread, &net, &watch, &heap, &random, &bench,
            ],
        );
        return;
    }
    cc::Build::new()
        .file(&source)
        .file(&entry)
        .file(&thread)
        .file(&net)
        .file(&watch)
        .file(&heap)
        .file(&random)
        .file(&bench)
        .opt_level(2)
        // A panic walks the frame-pointer chain through these frames.
        .flag("-fno-omit-frame-pointer")
        .warnings(true)
        .compile("shiba_rt");
    // The `--sanitize` variant: same sources under ASan and UBSan.
    cc::Build::new()
        .file(&source)
        .file(&entry)
        .file(&thread)
        .file(&net)
        .file(&watch)
        .file(&heap)
        .file(&random)
        .file(&bench)
        .opt_level(1)
        .debug(true)
        .flag("-fsanitize=address,undefined")
        .flag("-fno-omit-frame-pointer")
        .warnings(true)
        .compile("shiba_rt_san");
    let archive = out.join("libshiba_rt.a");
    println!("cargo:rustc-env=SHIBA_RT_ARCHIVE={}", archive.display());
    // The same path under the profile dir, for a `target/` copied elsewhere.
    let profile = out.ancestors().nth(3).expect("profile dir");
    let rel = |p: &PathBuf| {
        p.strip_prefix(profile)
            .expect("under profile")
            .display()
            .to_string()
    };
    println!("cargo:rustc-env=SHIBA_RT_REL={}", rel(&archive));
    println!(
        "cargo:rustc-env=SHIBA_RT_SAN_REL={}",
        rel(&out.join("libshiba_rt_san.a"))
    );
    let san = out.join("libshiba_rt_san.a");
    println!("cargo:rustc-env=SHIBA_RT_SAN_ARCHIVE={}", san.display());
}

/// docs/windows.md: the runtime for `x86_64-pc-windows-msvc`, compiled
/// by clang (GNU C extensions, MSVC ABI) against the dynamic UCRT. There is
/// no sanitizer variant yet, so both archive variables name the one archive.
fn windows(out: &std::path::Path, sources: [&PathBuf; 8]) {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let win = manifest.join("../../runtime/shiba_rt/win");
    println!("cargo:rerun-if-changed=../../runtime/shiba_rt/win");
    // The stand-in POSIX headers (`win/include`) and their Win32 bodies.
    let mut shims: Vec<PathBuf> = std::fs::read_dir(&win)
        .expect("runtime/shiba_rt/win")
        .map(|entry| entry.expect("win entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "c"))
        .collect();
    shims.sort();
    for shim in &shims {
        println!("cargo:rerun-if-changed={}", shim.display());
    }
    let mut build = cc::Build::new();
    if env::var_os("CC").is_none() {
        // The LLVM installer does not put `clang` on PATH.
        let on_path = std::process::Command::new("clang")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success());
        let installed = env::var_os("ProgramFiles")
            .map(|dir| {
                PathBuf::from(dir)
                    .join("LLVM")
                    .join("bin")
                    .join("clang.exe")
            })
            .filter(|path| path.is_file());
        match installed.filter(|_| !on_path) {
            Some(path) => build.compiler(path),
            None => build.compiler("clang"),
        };
    }
    build
        .files(sources)
        .files(&shims)
        .include(win.join("include"))
        .opt_level(2)
        .warnings(true)
        .flag("-fms-runtime-lib=dll")
        .flag("-fno-omit-frame-pointer")
        // Before any header: the runtime's POSIX names become its own.
        .flag("-include")
        .flag("shiba_posix_names.h")
        // Not linked into shibac, which only ships the archive: built for
        // the UCRT DLL, it would bring a second CRT into a `crt-static`
        // shibac (its `snprintf`, `main`), and with it heap corruption.
        .cargo_metadata(false)
        .compile("shiba_rt");
    // The rest of shibac (and `dist/`) looks for `libshiba_rt.a`, which
    // lld-link and link.exe read too. `cc` writes it with a GNU-style
    // compiler, and `shiba_rt.lib` as a hard link to it; with `cl`-style
    // compilers only the `.lib`, which is then copied.
    let lib = out.join("shiba_rt.lib");
    let archive = out.join("libshiba_rt.a");
    if !archive.is_file() {
        std::fs::copy(&lib, &archive).expect("copy shiba_rt.lib to libshiba_rt.a");
    }
    let profile = out.ancestors().nth(3).expect("profile dir");
    let rel = archive
        .strip_prefix(profile)
        .expect("under profile")
        .display()
        .to_string();
    for name in ["SHIBA_RT_REL", "SHIBA_RT_SAN_REL"] {
        println!("cargo:rustc-env={name}={rel}");
    }
    for name in ["SHIBA_RT_ARCHIVE", "SHIBA_RT_SAN_ARCHIVE"] {
        println!("cargo:rustc-env={name}={}", archive.display());
    }
}
