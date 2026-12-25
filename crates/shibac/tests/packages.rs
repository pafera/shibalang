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













                .expect("a package name")
                .into_owned()
                .to_string_lossy()
                directives.push_str(&std::fs::read_to_string(record).expect("directives"));
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\n\n[dependencies]\ntls = {{ path = \"{}\" }}\n",
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\n\n[dependencies]\nusernotify = {{ path = \"{}\" }}\n",
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\n\n[dependencies]\nusernotify = {{ path = \"{}\" }}\n",
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\n\n[dependencies]\nwebview = {{ path = \"{}\" }}\n",
            "{want}: {notes:?}"
            copy_tree(&path, &target);
            crate::toml_path(&tls)
            crate::toml_path(&usernotify)
            crate::toml_path(&usernotify)
            crate::toml_path(&webview)
            dir.file_name()
            dir.join("shiba.toml"),
            if record.is_file() {
            let record = entry.path().join("directives.txt");
            notes.iter().any(|note| note.contains(want)),
            std::fs::copy(&path, &target).expect("copy");
            }
         #[cfg(test)]\nmod dep_tests {\n    use nothing_here::Missing\n}\n",
         #[test]\nfn dep_test_one() {}\n\n#[test]\nfn dep_test_two() {}\n\n\
         audio = { path = \"audio\" }\n",
         audio = { path = \"audio\" }\n",
         mod deeper {\n    mod nested {\n        #[test]\n        fn u() {}\n    }\n}\n\n\
         println!(\"{}\", pkg::audio::voice::vad())\n}\n",
         pub fn play() {}\n",
        !directives.contains("link-lib"),
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {}\n}\n\n\
        "#[test]\npub fn root_audio_test() {\n    let _t: audio::Thing = audio::make()\n}\n",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n\
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n\
        "[package]\nname = \"audio\"\nversion = \"0.1.0\"\n",
        "[package]\nname = \"audio\"\nversion = \"0.1.0\"\n",
        "`#[bench]`",
        "`#[test]`",
        "`[[bin]]`",
        "`shibac = \"<req>\"`",
        "`src/lib.shiba`",
        "aarch64-unknown-linux-gnu"
        "always `build.shiba`",
        "audio/shiba.toml",
        "audio/src/lib.shiba",
        "fn main() {\n    match usernotify::authorization_status() {\n        Ok(_) => println(\"authorized\"),\n        Err(error) => println(\"err: {error}\"),\n    }\n}\n",
        "fn main() {\n    match webview::App::new(\"consumer\") {\n        Ok(_) => println(\"app\"),\n        Err(error) => println(\"err: {error}\"),\n    }\n}\n",
        "fn main() {\n    println(tls::version())\n}\n",
        "gated dep printed for a linux target:\n{directives}"
        "no `authors`",
        "no build dependencies",
        "no workspaces",
        "pub fn play() -> String {\n    \"dep\".to_string()\n}\n",
        "pub fn vad() -> String {\n    \"root\".to_string()\n}\n",
        "pub struct Thing {}\n\npub fn make() -> Thing {\n    Thing {}\n}\n\n\
        "shiba.toml",
        "shiba.toml",
        "src/audio/voice.shiba",
        "src/sound/mod.shiba",
        "use audio::play\n\nfn main() {\n    println!(\"{}\", play())\n    \
        "x86_64-unknown-linux-gnu"
        "{text}"
        "{text}"
        ),
        ),
        ),
        ),
        )
        );
        .canonicalize()
        .canonicalize()
        .canonicalize()
        .canonicalize()
        .collect();
        .collect();
        .expect("manifest");
        .expect("packages/tls");
        .expect("packages/usernotify");
        .expect("packages/usernotify");
        .expect("packages/webview");
        .filter(|diag| diag["code"] == "E1003")
        .filter_map(|diag| diag["note"].as_str())
        .find(|line| line.starts_with('{'))
        .iter()
        .iter()
        .join("../../packages/tls")
        .join("../../packages/usernotify")
        .join("../../packages/usernotify")
        .join("../../packages/webview")
        .join("../../tests")
        .join("debug/build");
        .join("target/shiba")
        .join(fixture);
        .join(target)
        .lines()
        .map(|dir| {
        .path()
        .unwrap_or("{}");
        assert!(
        dep.join("shiba.toml"),
        dep.join("src/lib.shiba"),
        dir.path().join("shiba.toml"),
        dir.path().join("shiba.toml"),
        dir.path().join("shiba.toml"),
        dir.path().join("shiba.toml"),
        dir.path().join("src/main.shiba"),
        dir.path().join("src/main.shiba"),
        dir.path().join("src/main.shiba"),
        format!(
        format!(
        format!(
        format!(
        if entry.path().is_dir() {
        if path.is_dir() {
        let entry = entry.expect("entry");
        let path = dir.path().join(file);
        let path = entry.expect("entry").path();
        let path = root.join(path);
        let path = root.join(path);
        let target = to.join(path.file_name().expect("a name"));
        let text = std::fs::read_to_string(&path).expect("read");
        ok && (text.contains("app") || text.contains("err: ")),
        return;
        return;
        root.join("shiba.toml"),
        root.join("src/audio/voice.shiba"),
        root.join("src/main.shiba"),
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(
        std::fs::write(&path, text.replace("httppkg", "web")).expect("write");
        std::fs::write(path, text).expect("write");
        std::fs::write(path, text).expect("write");
        text.contains("2 passed") && text.contains("0 failed"),
        }
        }
        } else {
        })
    )
    )
    )
    )
    )
    )
    )
    )
    )
    )
    )
    )
    );
    );
    );
    );
    );
    );
    );
    );
    );
    .expect("dep lib");
    .expect("dep manifest");
    .expect("main");
    .expect("main");
    .expect("main");
    .expect("main");
    .expect("manifest");
    .expect("manifest");
    .expect("manifest");
    .expect("manifest");
    .expect("manifest");
    .expect("voice");
    // (E1012): the bare name is the dependency, `pkg::<name>` the root's
    // A top module named like a dependency's key is no clash
    // Each Cargo key: E1003 with its pointer.
    // Not the host: its output directory has no target in its path.
    // The bare spelling still names the dependency, and `pkg::` the root's
    // The dependency's `#[cfg(test)]` code stays out of `check --tests` too.
    // `shibac api` takes the key too.
    // `src/bin/tool.shiba` with `fn main`: a `[[bin]]` note, no fix.
    // dependency) checks cleanly instead of one E1012 on the key.
    // module `http` and a dependency keyed `http`, its bare use naming the
    // module, so the collision fixture checks cleanly.
    // own tree: no path resolves two ways. The collision fixture (a root
    ] {
    assert!(
    assert!(
    assert!(
    assert!(!text.contains("dep_test"), "{text}");
    assert!(found.is_empty(), "{found:?}");
    assert!(found.is_empty(), "{found:?}");
    assert!(found[0].get("fix").is_none(), "{found:?}");
    assert!(note.contains("[[bin]]\nname = \"tool\""), "{note}");
    assert!(ok, "{text}");
    assert!(ok, "{text}");
    assert!(ok, "{text}");
    assert!(ok, "{text}");
    assert!(ok, "{text}");
    assert!(ok && text.contains("1\n203\n200\n"), "{text}");
    assert!(ok && text.contains("1\n203\n200\n"), "{text}");
    assert!(ok && text.contains("3 5 7\n4 2\n3 9\n"), "{text}");
    assert!(ok && text.contains("OpenSSL"), "{text}");
    assert!(ok && text.contains("err: "), "{text}");
    assert!(ok && text.contains("fn get"), "{text}");
    assert!(text.contains("dep\nroot"), "{text}");
    assert!(text.contains("root_audio_test"), "{text}");
    assert_eq!(found, LISTED, "add the package to `every_package!`");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["code"], "E0403");
    assert_eq!(notes.len(), 9, "{found:?}");
    assert_eq!(relocked, lock);
    copy_tree(&fixture, dir.path());
    copy_tree(&fixture, dir.path());
    copy_tree(&from, dir.path());
    for entry in std::fs::read_dir(&build).expect("build dir") {
    for entry in std::fs::read_dir(from).expect("read_dir") {
    for file in ["shiba.toml", "src/main.shiba"] {
    for want in [
    if !cfg!(target_os = "macos") {
    if !cfg!(target_os = "macos") {
    let (_, text) = shibac(dir.path(), &["check", "--json"]);
    let (ok, text) = shibac(dir.path(), &["api", "httppkg"]);
    let (ok, text) = shibac(dir.path(), &["check", "--target", target]);
    let (ok, text) = shibac(dir.path(), &["run"]);
    let (ok, text) = shibac(dir.path(), &["run"]);
    let (ok, text) = shibac(dir.path(), &["run"]);
    let (ok, text) = shibac(dir.path(), &["run"]);
    let (ok, text) = shibac(dir.path(), &["run"]);
    let (ok, text) = shibac(dir.path(), &["run"]);
    let (ok, text) = shibac(root, &["check", "--tests"]);
    let (ok, text) = shibac(root, &["run"]);
    let (ok, text) = shibac(root, &["test"]);
    let (ok, text) = shibac(root, &["test"]);
    let build = dir
    let dep = root.join("audio");
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = tempfile::tempdir().expect("tempdir");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/dep_module_value");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/dep_rename");
    let found = diagnostics_of("pkg/dep_module_collision", |_| {});
    let found = diagnostics_of("pkg/dep_module_collision", |_| {});
    let found = diagnostics_of("ui/bin_without_manifest", |dir| {
    let found = diagnostics_of("ui/manifest_rust_keys", |_| {});
    let found: Vec<String> = packages()
    let from = Path::new(env!("CARGO_MANIFEST_DIR"))
    let line = text
    let lock = std::fs::read_to_string(dir.path().join("shiba.lock")).expect("lock");
    let mut directives = String::new();
    let note = found[0]["note"].as_str().unwrap_or_default();
    let notes: Vec<&str> = found
    let relocked = std::fs::read_to_string(dir.path().join("shiba.lock")).expect("lock");
    let root = dir.path();
    let root = dir.path();
    let root = dir.path();
    let target = if cfg!(target_arch = "x86_64") {
    let tls = Path::new(env!("CARGO_MANIFEST_DIR"))
    let usernotify = Path::new(env!("CARGO_MANIFEST_DIR"))
    let usernotify = Path::new(env!("CARGO_MANIFEST_DIR"))
    let value: serde_json::Value = serde_json::from_str(line).expect("json");
    let webview = Path::new(env!("CARGO_MANIFEST_DIR"))
    let write = |path: &str, text: &str| {
    let write = |path: &str, text: &str| {
    rs_percent_encoding,
    rs_pulldown_cmark,
    setup(dir.path());
    sherpa,
    sqlite,
    std::fs::create_dir(dir.path().join("src")).expect("src");
    std::fs::create_dir(dir.path().join("src")).expect("src");
    std::fs::create_dir(dir.path().join("src")).expect("src");
    std::fs::create_dir(dir.path().join("src")).expect("src");
    std::fs::create_dir_all(dep.join("src")).expect("dep src");
    std::fs::create_dir_all(root.join("src/audio")).expect("root audio src");
    std::fs::create_dir_all(to).expect("mkdir");
    std::fs::write(
    std::fs::write(
    std::fs::write(
    std::fs::write(
    std::fs::write(
    std::fs::write(
    std::fs::write(
    std::fs::write(
    std::fs::write(
    std::fs::write(
    std::fs::write(
    std::fs::write(
    std::fs::write(dir.path().join("src/main.shiba"), "fn main() {}\n").expect("main");
    std::fs::write(root.join("src/audio/mod.shiba"), "pub mod voice;\n").expect("audio mod");
    term,
    tls,
    toml,
    unicode_width,
    url,
    usernotify,
    uuid,
    value["diagnostics"].as_array().cloned().unwrap_or_default()
    vt,
    webp,
    webview,
    write(
    write(
    write(
    write(
    write(
    write(
    write("src/audio/mod.shiba", "pub mod voice\n");
    write("src/main.shiba", "fn main() {}\n");
    write("src/main.shiba", "fn main() {}\n");
    yaml,
    }
    }
    }
    }
    }
    }
    } else {
    });
    };
    };
    };
#[test]
#[test]
#[test]
#[test]
#[test]
#[test]
#[test]
#[test]
#[test]
#[test]
#[test]
);
/// A consumer of `usernotify` links the frameworks its `build.shiba`
/// A consumer of `webview` links Cocoa and `WebKit` from the dependency's own
/// A dep whose gated `build.shiba` prints nothing for a non-Apple target
/// A new package under `packages/` gets a test: [`every_package!`] lists it.
/// A package with a path dependency on `tls` links its `[dependencies.c]`
/// A root top module named like a dependency's key is no clash when the
/// Copy the tree at `from` to `to`.
/// Rust habits get the shiba equivalent as a note.
/// The diagnostics `shibac check --json` reports in a copy of `fixture`,
/// `#[test]` functions in a private `#[cfg(test)]` module run under
/// `<name>::` (E1012): `src/audio/mod.shiba` and a dependency
/// `build.shiba`, with no script of its own (webview has the same
/// `http` still names `codec`, and another key leaves `shiba.lock` alone.
/// `httppkg = { …, package = "http" }` frees the root's `src/http`;
/// `mod parse` beside `pub use parse::parse`: a value names the
/// `shibac test` runs only the root's tests when a dependency's key
/// `shibac test`: rustc's harness names no source path, so a private test
/// after `setup` edits the copy.
/// contributes no directives to a consumer built for that target:
/// empty `directives.txt` in its per-dep build dir. This runs on any host:
/// function, a path prefix the module, in the package and across it.
/// gap usernotify had, and shibaterm's helper worked around it by naming
/// its path from the crate root.
/// keyed `audio` coexist. The collision fixture still gets its one E1012.
/// link and no runtime for that target.
/// module is fine there, and the generated runner here calls every test by
/// names a root top module, and the dependency stays usable from root code.
/// prints, though only the dependency's directory holds the script.
/// root module is reached only as `pkg::<name>` and the dependency as
/// shim and OpenSSL, though only the dependency's manifest names them.
/// shipped dep scripts do, and a `--target …-linux-gnu` `check` records an
/// the frameworks itself).
/// the script checks `SHIBA_TARGET` itself, as both
/// the shipped scripts are no-ops off macOS, so a macOS-only consumer test
/// would leave the gating untested, but a cross-target `check` needs no
fn a_consumer_of_tls_links_its_c_shim() {
fn a_consumer_of_usernotify_links_its_frameworks() {
fn a_consumer_of_webview_links_its_frameworks() {
fn a_dependency_named_like_a_root_module_keeps_its_tests_out_of_the_run() {
fn a_gated_dep_build_script_contributes_nothing_off_target() {
fn a_module_and_its_reexported_function_share_a_name() {
fn a_renamed_dependency_mounts_under_its_key() {
fn a_root_module_named_like_a_dependency_is_no_clash() {
fn copy_tree(from: &Path, to: &Path) {
fn diagnostics_of(fixture: &str, setup: impl Fn(&Path)) -> Vec<serde_json::Value> {
fn every_package_has_a_test() {
fn rust_habits_point_at_the_shiba_equivalent() {
fn tests_in_a_private_cfg_test_module_run() {
}
}
}
}
}
}
}
}
}
}
}
}
}
