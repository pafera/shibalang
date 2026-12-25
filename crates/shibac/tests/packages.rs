//! Every `packages/<name>` library is a normal package: `shibac fmt --check`
//! and `shibac test` must pass in its directory, so `cargo test --workspace`
//! covers the first-party packages. `SHIBA_PACKAGES_RELEASE=1` tests them
//! optimized. `std`'s own tests run here too.

use std::path::{Path, PathBuf};

/// Every directory under `packages/` that holds a manifest, sorted.
fn packages() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&root).expect("packages/") {
        let path = entry.expect("entry").path();
        if path.join("shiba.toml").is_file() {
            found.push(path);
        }
    }
    found.sort();
    found
}

/// Run `shibac <args>` in `dir` and return its combined output.
fn shibac(dir: &Path, args: &[&str]) -> (bool, String) {
    let output = crate::shibac_build_cmd()
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run shibac");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

/// Packages with no Windows backend: `fonts` loads fontconfig and CoreText
/// through `dlfcn.h`, and `usernotify` is `UserNotifications` through the
/// Objective-C runtime (`pthread.h`, `objc/message.h`). They stay canonical
/// on every system, but their tests build C that only Unix compilers accept.
const NO_WINDOWS_BACKEND: &[&str] = &["fonts", "usernotify"];

/// `name` is canonical and its tests pass.
fn canonical_and_green(name: &str) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages")
        .join(name);
    let (ok, text) = shibac(&dir, &["fmt", "--check"]);
    assert!(ok, "{name} is not canonical:\n{text}");
    if cfg!(windows) && NO_WINDOWS_BACKEND.contains(&name) {
        return;
    }
    let release = std::env::var("SHIBA_PACKAGES_RELEASE").is_ok_and(|on| on == "1");
    let args: &[&str] = if release {
        &["test", "--release"]
    } else {
        &["test"]
    };
    let (ok, text) = shibac(&dir, args);
    assert!(ok, "{name} fails its tests:\n{text}");
    assert!(text.contains("0 failed"), "{name}:\n{text}");
    works_as_a_dependency(name, &dir);
}

/// A missing `use` is forgiven in the package that is built, not in one it uses.
fn works_as_a_dependency(name: &str, package: &Path) {
    let dir = tempfile::tempdir().expect("a folder");
    let path = package.canonicalize().expect("the package");
    // `rs_tokio` refuses a program without it.
    let own = std::fs::read_to_string(package.join("shiba.toml")).expect("its manifest");
    let profile = if own.contains("panic = \"unwind\"") {
        "\n[profile.dev]\npanic = \"unwind\"\n"
    } else {
        ""
    };
    let manifest = format!(
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n{name} = {{ path = {:?} }}\n{profile}",
        path.to_string_lossy()
    );
    std::fs::create_dir(dir.path().join("src")).expect("src");
    std::fs::write(dir.path().join("shiba.toml"), manifest).expect("shiba.toml");
    std::fs::write(dir.path().join("src/main.shiba"), "fn main() {}\n").expect("main.shiba");
    let (ok, text) = shibac(dir.path(), &["check", "--errors-only"]);
    assert!(ok, "{name} has errors as a dependency:\n{text}");
}

/// One test per package, so the runner spreads them over the cores.
macro_rules! every_package {
    ($($name:ident),* $(,)?) => {
        const LISTED: &[&str] = &[$(stringify!($name)),*];
        mod canonical_and_green {
            $(
                #[test]
                fn $name() {
                    super::canonical_and_green(stringify!($name));
                }
            )*
        }
    };
}

every_package!(
    aead,
    argon2,
    audio,
    brotli,
    cli,
    csv,
    diff,
    digest,
    exif,
    flate,
    fonts,
    html,
    html2text,
    http,
    image,
    keyring,
    log,
    mime,
    natsort,
    pdf,
    regex,
    rs_aho_corasick,
    rs_anyhow,
    rs_apple_native_keyring_store,
    rs_base64,
    rs_bytes,
    rs_calamine,
    rs_chacha20poly1305,
    rs_chrono,
    rs_chrono_tz,
    rs_dirs,
    rs_fancy_regex,
    rs_futures,
    rs_getrandom,
    rs_http,
    rs_keyring_core,
    rs_libc,
    rs_plist,
    rs_portable_pty,
    rs_rand,
    rs_regex,
    rs_rusqlite,
    rs_serde,
