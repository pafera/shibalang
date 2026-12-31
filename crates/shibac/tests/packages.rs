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
/// Objective-C runtime (`pthread.h`, `objc/message.h`). They stay canonical on
/// every system, but their tests build only on Unix.
const NO_WINDOWS_BACKEND: &[&str] = &["fonts", "usernotify"];

/// The features a package's tests also run with.
const FEATURES: &[(&str, &str)] = &[
    ("rs_totp_rs", "otpauth"),
    ("rs_totp_rs", "gen_secret,steam"),
    ("rs_totp_rs", "otpauth,gen_secret,steam"),
];

/// `name` is canonical and its tests pass, with each set of its features.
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
    let sets = (FEATURES.iter()).filter(|(package, _)| *package == name);
    for features in std::iter::once("").chain(sets.map(|(_, set)| *set)) {
        let mut args = args.to_vec();
        if !features.is_empty() {
            args.extend(["--features", features]);
        }
        let (ok, text) = shibac(&dir, &args);
        assert!(ok, "{name} fails its tests with [{features}]:\n{text}");
        assert!(text.contains("0 failed"), "{name} [{features}]:\n{text}");
    }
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

/// Every package that has code of a system's own, or a C header, checks for `target`, which is
/// for `os`. Their own tests cover this machine's.
fn checks_for(target: &str, os: &str) {
    if os == std::env::consts::OS {
        return;
    }
    let own = |dir: &Path| {
        let mut dirs = vec![dir.join("src")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).expect("src") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                let text = std::fs::read(&path).expect("a file");
                let text = String::from_utf8_lossy(&text);
                let marks = ["target_os", "cfg(windows)", "cfg(unix)", "import c "];
                if marks.iter().any(|mark| text.contains(mark)) {
                    return true;
                }
            }
        }
        false
    };
    let packages: Vec<PathBuf> = packages().into_iter().filter(|dir| own(dir)).collect();
    assert!(packages.len() > 30, "{packages:?}");
    // On Windows a `build.shiba` has no sandbox.
    let args = [
        "check",
        "--errors-only",
        "--allow-unsandboxed-build",
        "--target",
        target,
    ];
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failed = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| loop {
                let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(dir) = packages.get(at) else { break };
                let (ok, text) = shibac(dir, &args);
                if !ok {
                    let text = format!("{}:\n{text}", dir.display());
                    failed.lock().expect("the list").push(text);
                }
            });
        }
    });
    let failed = failed.into_inner().expect("the list");
    assert!(failed.is_empty(), "{target}: {}", failed.join("\n"));
}

#[test]
fn packages_check_for_windows() {
    checks_for("x86_64-pc-windows-msvc", "windows");
}

#[test]
fn packages_check_for_linux() {
    checks_for("x86_64-unknown-linux-gnu", "linux");
}

#[test]
fn packages_check_for_macos() {
    checks_for("aarch64-apple-darwin", "macos");
}

/// The tests of `package` behind its features.
fn green_with(package: &str, features: &str) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages")
        .join(package);
    let (ok, text) = shibac(&dir, &["test", "--features", features]);
    assert!(ok, "{package} fails its tests:\n{text}");
}

#[test]
fn rs_reqwest_with_its_features_is_green() {
    green_with("rs_reqwest", "blocking,deflate,gzip,json,multipart,stream");
}

#[test]
fn rs_axum_test_with_web_sockets_is_green() {
    green_with("rs_axum_test", "ws");
}

#[test]
fn rs_cookie_with_percent_encoding_is_green() {
    green_with("rs_cookie", "percent-encode");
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
    rs_ammonia,
    rs_anyhow,
    rs_apple_native_keyring_store,
    rs_argon2,
    rs_axum,
    rs_axum_test,
    rs_base64,
    rs_bytes,
    rs_calamine,
    rs_chacha20poly1305,
    rs_chrono,
    rs_chrono_tz,
    rs_config,
    rs_cookie,
    rs_deadpool_redis,
    rs_directories,
    rs_dirs,
    rs_fancy_regex,
    rs_fastembed,
    rs_form_urlencoded,
    rs_futures,
    rs_getrandom,
    rs_hex,
    rs_hmac,
    rs_http,
    rs_ipnetwork,
    rs_keyring_core,
    rs_libc,
    rs_maud,
    rs_maxminddb,
    rs_md_5,
    rs_memchr,
    rs_miniserde,
    rs_mockito,
    rs_moka,
    rs_ndarray,
    rs_opentelemetry,
    rs_opentelemetry_otlp,
    rs_opentelemetry_sdk,
    rs_percent_encoding,
    rs_plist,
    rs_portable_pty,
    rs_pulldown_cmark,
    rs_qrcode,
    rs_rand,
    rs_redis,
    rs_regex,
    rs_reqwest,
    rs_ring,
    rs_rusqlite,
    rs_rust_decimal,
    rs_rustls,
    rs_scopeguard,
    rs_serde,
    rs_sha1,
    rs_sha2,
    rs_specta,
    rs_specta_typescript,
    rs_sqlparser,
    rs_sqlx,
    rs_stripe,
    rs_stripe_checkout,
    rs_stripe_client_core,
    rs_stripe_shared,
    rs_stripe_types,
    rs_stripe_webhook,
    rs_sysinfo,
    rs_tauri,
    rs_tauri_plugin_dialog,
    rs_tauri_plugin_notification,
    rs_tauri_plugin_opener,
    rs_tauri_plugin_process,
    rs_tauri_plugin_single_instance,
    rs_tauri_specta,
    rs_tempfile,
    rs_tokio,
    rs_tokio_postgres,
    rs_tokio_stream,
    rs_tokio_util,
    rs_toml,
    rs_totp_rs,
    rs_tower,
    rs_tower_http,
    rs_tracing,
    rs_tracing_log,
    rs_tracing_opentelemetry,
    rs_tracing_subscriber,
    rs_tungstenite,
    rs_unicode_width,
    rs_url,
    rs_uuid,
    rs_webauthn_rs,
    rs_webauthn_rs_core,
    rs_webauthn_rs_proto,
    rs_windows_native_keyring_store,
    rs_zeroize,
    rs_zip,
    sherpa,
    sqlite,
    term,
    tls,
    toml,
    unicode_width,
    url,
    usernotify,
    uuid,
    vt,
    webp,
    webview,
    yaml,
);

/// A new package under `packages/` gets a test: [`every_package!`] lists it.
#[test]
fn every_package_has_a_test() {
    let found: Vec<String> = packages()
        .iter()
        .map(|dir| {
            dir.file_name()
                .expect("a package name")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(found, LISTED, "add the package to `every_package!`");
}

/// A package with a path dependency on `tls` links its `[dependencies.c]`
/// shim and OpenSSL, though only the dependency's manifest names them.
#[test]
fn a_consumer_of_tls_links_its_c_shim() {
    let tls = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/tls")
        .canonicalize()
        .expect("packages/tls");
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("src")).expect("src");
    std::fs::write(
        dir.path().join("shiba.toml"),
        format!(
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\n\n[dependencies]\ntls = {{ path = \"{}\" }}\n",
            crate::toml_path(&tls)
        ),
    )
    .expect("manifest");
    std::fs::write(
        dir.path().join("src/main.shiba"),
        "fn main() {\n    println(tls::version())\n}\n",
    )
    .expect("main");
    let (ok, text) = shibac(dir.path(), &["run"]);
    assert!(ok && text.contains("OpenSSL"), "{text}");
}

/// A consumer of `usernotify` links the frameworks its `build.shiba`
/// prints, though only the dependency's directory holds the script.
#[test]
fn a_consumer_of_usernotify_links_its_frameworks() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let usernotify = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/usernotify")
        .canonicalize()
        .expect("packages/usernotify");
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("src")).expect("src");
    std::fs::write(
        dir.path().join("shiba.toml"),
        format!(
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\n\n[dependencies]\nusernotify = {{ path = \"{}\" }}\n",
            crate::toml_path(&usernotify)
        ),
    )
    .expect("manifest");
    std::fs::write(
        dir.path().join("src/main.shiba"),
        "fn main() {\n    match usernotify::authorization_status() {\n        Ok(_) => println(\"authorized\"),\n        Err(error) => println(\"err: {error}\"),\n    }\n}\n",
    )
    .expect("main");
    let (ok, text) = shibac(dir.path(), &["run"]);
    assert!(ok && text.contains("err: "), "{text}");
}

/// A consumer of `webview` links Cocoa and `WebKit` from the dependency's own
/// `build.shiba`, with no script of its own (webview has the same
/// gap usernotify had, and shibaterm's helper worked around it by naming
/// the frameworks itself).
#[test]
fn a_consumer_of_webview_links_its_frameworks() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let webview = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/webview")
        .canonicalize()
        .expect("packages/webview");
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("src")).expect("src");
    std::fs::write(
        dir.path().join("shiba.toml"),
        format!(
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\n\n[dependencies]\nwebview = {{ path = \"{}\" }}\n",
            crate::toml_path(&webview)
        ),
    )
    .expect("manifest");
    std::fs::write(
        dir.path().join("src/main.shiba"),
        "fn main() {\n    match webview::App::new(\"consumer\") {\n        Ok(_) => println(\"app\"),\n        Err(error) => println(\"err: {error}\"),\n    }\n}\n",
    )
    .expect("main");
    let (ok, text) = shibac(dir.path(), &["run"]);
    assert!(
        ok && (text.contains("app") || text.contains("err: ")),
        "{text}"
    );
}

/// A dep whose gated `build.shiba` prints nothing for a non-Apple target
/// contributes no directives to a consumer built for that target:
/// the script checks `SHIBA_TARGET` itself, as both
/// shipped dep scripts do, and a `--target …-linux-gnu` `check` records an
/// empty `directives.txt` in its per-dep build dir. This runs on any host:
/// the shipped scripts are no-ops off macOS, so a macOS-only consumer test
/// would leave the gating untested, but a cross-target `check` needs no
/// link and no runtime for that target.
#[test]
fn a_gated_dep_build_script_contributes_nothing_off_target() {
    let usernotify = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/usernotify")
        .canonicalize()
        .expect("packages/usernotify");
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("src")).expect("src");
    std::fs::write(
        dir.path().join("shiba.toml"),
        format!(
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\n\n[dependencies]\nusernotify = {{ path = \"{}\" }}\n",
            crate::toml_path(&usernotify)
        ),
    )
    .expect("manifest");
    std::fs::write(dir.path().join("src/main.shiba"), "fn main() {}\n").expect("main");
    // Not the host: its output directory has no target in its path.
    let target = if cfg!(target_arch = "x86_64") {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    };
    let (ok, text) = shibac(dir.path(), &["check", "--target", target]);
    assert!(ok, "{text}");
    let build = dir
        .path()
        .join("target/shiba")
        .join(target)
        .join("debug/.build");
    let mut directives = String::new();
    for entry in std::fs::read_dir(&build).expect("build dir") {
        let entry = entry.expect("entry");
        if entry.path().is_dir() {
            let record = entry.path().join("directives.txt");
            if record.is_file() {
                directives.push_str(&std::fs::read_to_string(record).expect("directives"));
            }
        }
    }
    assert!(
        !directives.contains("link-lib"),
        "gated dep printed for a linux target:\n{directives}"
    );
}

/// Copy the tree at `from` to `to`.
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for entry in std::fs::read_dir(from).expect("read_dir") {
        let path = entry.expect("entry").path();
        let target = to.join(path.file_name().expect("a name"));
        if path.is_dir() {
            copy_tree(&path, &target);
        } else {
            std::fs::copy(&path, &target).expect("copy");
        }
    }
}

/// `httppkg = { …, package = "http" }` frees the root's `src/http`;
/// `http` still names `codec`, and another key leaves `shiba.lock` alone.
#[test]
fn a_renamed_dependency_mounts_under_its_key() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/dep_rename");
    let dir = tempfile::tempdir().expect("tempdir");
    copy_tree(&fixture, dir.path());
    let (ok, text) = shibac(dir.path(), &["run"]);
    assert!(ok && text.contains("1\n203\n200\n"), "{text}");
    // `shibac api` takes the key too.
    let (ok, text) = shibac(dir.path(), &["api", "httppkg"]);
    assert!(ok && text.contains("fn get"), "{text}");
    let lock = std::fs::read_to_string(dir.path().join("shiba.lock")).expect("lock");
    for file in ["shiba.toml", "src/main.shiba"] {
        let path = dir.path().join(file);
        let text = std::fs::read_to_string(&path).expect("read");
        std::fs::write(&path, text.replace("httppkg", "web")).expect("write");
    }
    let (ok, text) = shibac(dir.path(), &["run"]);
    assert!(ok && text.contains("1\n203\n200\n"), "{text}");
    let relocked = std::fs::read_to_string(dir.path().join("shiba.lock")).expect("lock");
    assert_eq!(relocked, lock);
}

/// `pub use rs_bytes as bytes` in the root of a dependency names that
/// package's own dependency, which the program need not list.
#[test]
fn a_dependency_reexports_its_own_dependency() {
    let util = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/rs_tokio_util")
        .canonicalize()
        .expect("packages/rs_tokio_util");
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("src")).expect("src");
    std::fs::write(
        dir.path().join("shiba.toml"),
        format!(
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\n\n\
             [profile.dev]\npanic = \"unwind\"\n\n\
             [dependencies]\nrs_tokio_util = {{ path = \"{}\" }}\n",
            crate::toml_path(&util)
        ),
    )
    .expect("manifest");
    std::fs::write(
        dir.path().join("src/main.shiba"),
        "use rs_tokio_util::bytes::BytesMut\n\
         use rs_tokio_util::codec::Decoder\n\
         use rs_tokio_util::codec::LinesCodec\n\n\
         fn main() {\n    let mut text = BytesMut::from(\"one\\ntwo\")\n    \
         println(\"{:?} {}\", LinesCodec::new().decode(&mut text).unwrap(), text.len())\n}\n",
    )
    .expect("main");
    let (ok, text) = shibac(dir.path(), &["run"]);
    assert!(ok && text.contains("Some(\"one\") 3\n"), "{text}");
}

/// A guard of `rs_tokio`'s mutex gives `&T`, so threads share it only when they
/// may share a `T`.
#[test]
fn a_tokio_guard_of_a_cell_stays_on_its_thread() {
    let tokio = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/rs_tokio")
        .canonicalize()
        .expect("packages/rs_tokio");
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("src")).expect("src");
    std::fs::write(
        dir.path().join("shiba.toml"),
        format!(
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\n\n\
             [profile.dev]\npanic = \"unwind\"\n\n\
             [dependencies]\nrs_tokio = {{ path = \"{}\" }}\n",
            crate::toml_path(&tokio)
        ),
    )
    .expect("manifest");
    for (value, take, fits) in [
        ("Cell::new(0)", "lock.lock()", false),
        ("Cell::new(0)", "lock.clone().lock_owned()", false),
        ("1", "lock.lock()", true),
        ("1", "lock.clone().lock_owned()", true),
    ] {
        std::fs::write(
            dir.path().join("src/main.shiba"),
            format!(
                "use rs_tokio::sync::Mutex\nuse std::cell::Cell\nuse std::sync::Arc\n\
                 use std::thread\n\nfn main() {{\n    let _ = Cell::new(1)\n    \
                 let lock = Arc::new(Mutex::new({value}))\n    \
                 let guard = {take}\n    \
                 thread::scope(fn(s) {{\n        \
                 let _ = s.spawn(fn() {{ let _ = &*guard }})\n    }})\n}}\n"
            ),
        )
        .expect("main");
        let (ok, text) = shibac(dir.path(), &["check"]);
        assert_eq!(ok, fits, "{value} {take}: {text}");
        assert!(fits || text.contains("E0747"), "{value} {take}: {text}");
    }
}

/// A row is dropped once it is read, so what `rs_sqlx` makes of it keeps nothing of it.
#[test]
fn a_value_of_rs_sqlx_does_not_borrow_its_row() {
    let sqlx = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/rs_sqlx")
        .canonicalize()
        .expect("packages/rs_sqlx");
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("src")).expect("src");
    std::fs::write(
        dir.path().join("shiba.toml"),
        format!(
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\n\n\
             [profile.dev]\npanic = \"unwind\"\n\n\
             [dependencies]\nrs_sqlx = {{ path = \"{}\" }}\n",
            crate::toml_path(&sqlx)
        ),
    )
    .expect("manifest");
    let kept = "impl rs_sqlx::FromRow<'static, PgRow> for Kept {\n    \
                fn from_row(row: &'static PgRow) -> Result<Kept, Error> {\n        \
                Ok(Kept { text: row.try_get(\"t\")? })\n    }\n}\n";
    let owned = |given: &str| {
        format!(
            "impl rs_sqlx::FromRowOwned for Kept {{\n    \
             fn from_row(row: {given}) -> Result<Kept, Error> {{\n        \
             Ok(Kept {{ text: row.try_get(\"t\")? }})\n    }}\n}}\n"
        )
    };
    let query = |call: &str, ty: &str| {
        format!("fn f(pool: &PgPool) -> {ty} {{\n    rs_sqlx::{call}(\"SELECT 'a'\").fetch_one(pool).unwrap()\n}}\n")
    };
    for (code, wrong) in [
        (query("query_as", "(String, Option<i32>)"), None),
        (query("query_scalar", "Vec<Option<String>>"), None),
        (format!("{kept}{}", query("query_as", "Kept")), Some("E0744")),
        (query("query_scalar", "&'static str"), Some("E0744")),
        (query("query_as", "(Option<&'static str>, i32)"), Some("E0744")),
        (query("query_scalar", "Vec<&'static str>"), Some("E0744")),
        (owned("&PgRow"), Some("E0805")),
        (owned("&'static PgRow"), Some("E0805")),
        (
            format!("{kept}fn f(row: PgRow) -> Kept {{\n    <Kept as rs_sqlx::FromRow<PgRow>>::from_row(&row).unwrap()\n}}\n"),
            Some("E0805"),
        ),
    ] {
        std::fs::write(
            dir.path().join("src/main.shiba"),
            format!(
                "use rs_sqlx::Error\nuse rs_sqlx::PgPool\nuse rs_sqlx::postgres::PgRow\n\n\
                 struct Kept {{\n    text: &'static str\n}}\n\n{code}\nfn main() {{}}\n"
            ),
        )
        .expect("main");
        let (ok, text) = shibac(dir.path(), &["check", "--errors-only"]);
        assert_eq!(ok, wrong.is_none(), "{code}: {text}");
        assert!(wrong.is_none_or(|wrong| text.contains(wrong)), "{code}: {text}");
    }
}

/// What is `pub(package)` or in a private module of a dependency is refused, however it is
/// reached: a method, a field, a pattern, a re-export or a `use` through a module.
/// A name goes on through a glob, a `use` and a glob again, across three packages.
#[test]
fn a_name_passes_through_the_globs_of_dependencies() {
    let dir = tempfile::tempdir().expect("tempdir");
    let write = |path: &str, text: &str| {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(path, text).expect("write");
    };
    let manifest = |name: &str, needs: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n[dependencies]\n{needs}")
    };
    write("low/shiba.toml", &manifest("low", ""));
    write("low/src/lib.shiba", "pub use pkg::m::*\n");
    write("low/src/m.shiba", "pub enum E {\n    X\n}\n");
    write(
        "mid/shiba.toml",
        &manifest("mid", "low = { path = \"../low\" }\n"),
    );
    write("mid/src/lib.shiba", "pub use pkg::re::*\n");
    write("mid/src/re.shiba", "pub use low::E\n");
    write("shiba.toml", &manifest("app", "mid = { path = \"mid\" }\n"));
    for (head, name) in [
        ("", "mid::E"),
        ("use mid::E\n\n", "E"),
        ("use mid::*\n\n", "E"),
    ] {
        let text = format!("{head}fn main() {{\n    let _x = {name}::X\n}}\n");
        write("src/main.shiba", &text);
        let (ok, out) = shibac(dir.path(), &["check"]);
        assert!(ok, "{text}{out}");
    }
}

#[test]
fn a_dependency_keeps_its_package_items() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(path, text).expect("write");
    };
    write(
        "dep/shiba.toml",
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
    );
    write(
        "dep/src/lib.shiba",
        "mod inner {\n    pub fn shown() -> i32 {\n        1\n    }\n}\n\n\
         pub(package) use pkg::inner::shown\npub use pkg::inner::shown as given\n\n\
         pub struct P {\n    pub(package) x: i32\n}\n\n\
         impl P {\n    pub fn new() -> P {\n        P { x: shown() }\n    }\n    \
         pub(package) fn hidden(&self) -> i32 {\n        self.x\n    }\n}\n",
    );
    write(
        "shiba.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\ndep = { path = \"dep\" }\n",
    );
    let refused = |head: &str, body: &str| {
        write(
            "src/main.shiba",
            &format!("{head}\nfn main() {{\n    {body}\n}}\n"),
        );
        let (ok, text) = shibac(root, &["check"]);
        assert!(!ok && text.contains("E0407"), "{head} {body}: {text}");
    };
    refused("", "println(\"{}\", dep::P::new().hidden())");
    refused("", "println(\"{}\", dep::P::new().x)");
    refused("", "let dep::P { x } = dep::P::new()\n    println(\"{x}\")");
    refused("", "println(\"{}\", dep::shown())");
    refused("", "println(\"{}\", dep::inner::shown())");
    refused("use dep::shown\n", "println(\"{}\", shown())");
    refused("use dep::{shown}\n", "println(\"{}\", shown())");
    refused("use dep::inner::shown\n", "println(\"{}\", shown())");
    write(
        "src/main.shiba",
        "use dep::given\n\nfn main() {\n    println(\"{}\", given())\n}\n",
    );
    let (ok, text) = shibac(root, &["run"]);
    assert!(ok && text.contains('1'), "{text}");
}

/// `mod parse` beside `pub use parse::parse`: a value names the
/// function, a path prefix the module, in the package and across it.
#[test]
fn a_module_and_its_reexported_function_share_a_name() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/pkg/dep_module_value");
    let dir = tempfile::tempdir().expect("tempdir");
    copy_tree(&fixture, dir.path());
    let (ok, text) = shibac(dir.path(), &["run"]);
    assert!(ok && text.contains("3 5 7\n4 2\n3 9\n"), "{text}");
}

/// The diagnostics `shibac check --json` reports in a copy of `fixture`,
/// after `setup` edits the copy.
fn diagnostics_of(fixture: &str, setup: impl Fn(&Path)) -> Vec<serde_json::Value> {
    let from = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests")
        .join(fixture);
    let dir = tempfile::tempdir().expect("tempdir");
    copy_tree(&from, dir.path());
    setup(dir.path());
    let (_, text) = shibac(dir.path(), &["check", "--json"]);
    let line = text
        .lines()
        .find(|line| line.starts_with('{'))
        .unwrap_or("{}");
    let value: serde_json::Value = serde_json::from_str(line).expect("json");
    value["diagnostics"].as_array().cloned().unwrap_or_default()
}

/// A root top module named like a dependency's key is no clash when the
/// root module is reached only as `pkg::<name>` and the dependency as
/// `<name>::` (E1012): `src/audio/mod.shiba` and a dependency
/// keyed `audio` coexist. The collision fixture still gets its one E1012.
#[test]
fn a_root_module_named_like_a_dependency_is_no_clash() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let dep = root.join("audio");
    std::fs::create_dir_all(dep.join("src")).expect("dep src");
    std::fs::write(
        dep.join("shiba.toml"),
        "[package]\nname = \"audio\"\nversion = \"0.1.0\"\n",
    )
    .expect("dep manifest");
    std::fs::write(
        dep.join("src/lib.shiba"),
        "pub fn play() -> String {\n    \"dep\".to_string()\n}\n",
    )
    .expect("dep lib");
    std::fs::create_dir_all(root.join("src/audio")).expect("root audio src");
    std::fs::write(
        root.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n\
         audio = { path = \"audio\" }\n",
    )
    .expect("manifest");
    std::fs::write(root.join("src/audio/mod.shiba"), "pub mod voice;\n").expect("audio mod");
    std::fs::write(
        root.join("src/audio/voice.shiba"),
        "pub fn vad() -> String {\n    \"root\".to_string()\n}\n",
    )
    .expect("voice");
    std::fs::write(
        root.join("src/main.shiba"),
        "use audio::play\n\nfn main() {\n    println!(\"{}\", play())\n    \
         println!(\"{}\", pkg::audio::voice::vad())\n}\n",
    )
    .expect("main");
    let (ok, text) = shibac(root, &["run"]);
    assert!(ok, "{text}");
    assert!(text.contains("dep\nroot"), "{text}");
    // The bare spelling still names the dependency, and `pkg::` the root's
    // own tree: no path resolves two ways. The collision fixture (a root
    // module `http` and a dependency keyed `http`, its bare use naming the
    // dependency) checks cleanly instead of one E1012 on the key.
    let found = diagnostics_of("pkg/dep_module_collision", |_| {});
    assert!(found.is_empty(), "{found:?}");
}

/// `shibac test` runs only the root's tests when a dependency's key
/// names a root top module, and the dependency stays usable from root code.
#[test]
fn a_dependency_named_like_a_root_module_keeps_its_tests_out_of_the_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, text).expect("write");
    };
    write(
        "audio/shiba.toml",
        "[package]\nname = \"audio\"\nversion = \"0.1.0\"\n",
    );
    write(
        "audio/src/lib.shiba",
        "pub struct Thing {}\n\npub fn make() -> Thing {\n    Thing {}\n}\n\n\
         #[test]\nfn dep_test_one() {}\n\n#[test]\nfn dep_test_two() {}\n\n\
         #[cfg(test)]\nmod dep_tests {\n    use nothing_here::Missing\n}\n",
    );
    write(
        "shiba.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n\
         audio = { path = \"audio\" }\n",
    );
    write("src/audio/mod.shiba", "pub mod voice\n");
    write(
        "src/audio/voice.shiba",
        "#[test]\npub fn root_audio_test() {\n    let _t: audio::Thing = audio::make()\n}\n",
    );
    write("src/main.shiba", "fn main() {}\n");
    let (ok, text) = shibac(root, &["test"]);
    assert!(ok, "{text}");
    assert!(text.contains("root_audio_test"), "{text}");
    assert!(!text.contains("dep_test"), "{text}");
    // The dependency's `#[cfg(test)]` code stays out of `check --tests` too.
    let (ok, text) = shibac(root, &["check", "--tests"]);
    assert!(ok, "{text}");
}

/// `#[test]` functions in a private `#[cfg(test)]` module run under
/// `shibac test`: rustc's harness names no source path, so a private test
/// module is fine there, and the generated runner here calls every test by
/// its path from the crate root.
#[test]
fn tests_in_a_private_cfg_test_module_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, text).expect("write");
    };
    write(
        "shiba.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    );
    write("src/main.shiba", "fn main() {}\n");
    write(
        "src/sound/mod.shiba",
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {}\n}\n\n\
         mod deeper {\n    mod nested {\n        #[test]\n        fn u() {}\n    }\n}\n\n\
         pub fn play() {}\n",
    );
    let (ok, text) = shibac(root, &["test"]);
    assert!(ok, "{text}");
    assert!(
        text.contains("2 passed") && text.contains("0 failed"),
        "{text}"
    );
}

/// Rust habits get the shiba equivalent as a note.
#[test]
fn rust_habits_point_at_the_shiba_equivalent() {
    // A top module named like a dependency's key is no clash
    // (E1012): the bare name is the dependency, `pkg::<name>` the root's
    // module, so the collision fixture checks cleanly.
    let found = diagnostics_of("pkg/dep_module_collision", |_| {});
    assert!(found.is_empty(), "{found:?}");
    // `src/bin/tool.shiba` with `fn main`: a `[[bin]]` note, no fix.
    let found = diagnostics_of("ui/bin_without_manifest", |dir| {
        std::fs::write(
            dir.join("shiba.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .expect("manifest");
    });
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["code"], "E0403");
    assert!(found[0].get("fix").is_none(), "{found:?}");
    let note = found[0]["note"].as_str().unwrap_or_default();
    assert!(note.contains("[[bin]]\nname = \"tool\""), "{note}");
    // Each Cargo key: E1003 with its pointer.
    let found = diagnostics_of("ui/manifest_rust_keys", |_| {});
    let notes: Vec<&str> = found
        .iter()
        .filter(|diag| diag["code"] == "E1003")
        .filter_map(|diag| diag["note"].as_str())
        .collect();
    assert_eq!(notes.len(), 9, "{found:?}");
    for want in [
        "no workspaces",
        "`src/lib.shiba`",
        "`#[test]`",
        "`[[bin]]`",
        "`#[bench]`",
        "no build dependencies",
        "always `build.shiba`",
        "`shibac = \"<req>\"`",
        "no `authors`",
    ] {
        assert!(
            notes.iter().any(|note| note.contains(want)),
            "{want}: {notes:?}"
        );
    }
}

/// A package at `root` that lists `deps`, each beside it, with `text` as its only file.
fn small_package(root: &Path, name: &str, deps: &[&str], text: &str) {
    let listed: String = (deps.iter())
        .map(|dep| format!("{dep} = {{ path = \"../{dep}\" }}\n"))
        .collect();
    let dir = root.join(name);
    let file = if name == "app" { "main" } else { "lib" };
    std::fs::create_dir_all(dir.join("src")).expect("src");
    std::fs::write(
        dir.join("shiba.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n[dependencies]\n{listed}"),
    )
    .expect("manifest");
    std::fs::write(dir.join(format!("src/{file}.shiba")), text).expect("source");
}

/// The traits of a dependency change no call of `std`'s or of another package, and those of
/// its own dependencies give methods only where it exports them.
#[test]
fn the_traits_of_a_dependency_take_no_calls() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let trait_of = |name: &str, methods: &[&str], gives: &str| {
        let methods: String = (methods.iter())
            .map(|method| format!("    fn {method}(&self) -> i64 {{\n        {gives}\n    }}\n"))
            .collect();
        format!("pub trait {name} {{\n{methods}}}\n\nimpl<T> {name} for T where T: ?Sized {{}}\n\n")
    };
    let names = [
        "len",
        "is_empty",
        "as_ptr",
        "push",
        "to_string",
        "into_iter",
        "next",
        "as_slice",
        "eq",
        "clone",
        "cmp",
        "hash",
        "f",
    ];
    let base = trait_of("Every", &names, "9") + "pub fn seen() -> i64 {\n    1i32.len()\n}\n";
    let main =
        "fn main() {\n    let mut text = String::from(\"hello\")\n    text.truncate(2)\n    \
                let mut sum = 0\n    for x in [1, 2].to_vec() {\n        sum += x\n    }\n    \
                println(\"{text} {} {} {sum} {}\", text.len(), 1i32.to_string(), CALL)\n}\n";
    let run = |call: &str| {
        small_package(root, "app", &["middle"], &main.replace("CALL", call));
        shibac(&root.join("app"), &["run"])
    };
    small_package(root, "base", &[], &base);
    let calls = "pub fn seen() -> i64 {\n    1i32.len() + base::seen()\n}\n";
    small_package(root, "middle", &["base"], calls);
    let (ok, text) = run("middle::seen()");
    assert!(ok && text.contains("he 2 1 3 18\n"), "{text}");
    // `base` is not a dependency of `app`.
    let (ok, text) = run("1i32.f()");
    assert!(!ok && text.contains("E0715"), "{text}");
    // Now its trait has a name in one, and after that no more.
    let exports = format!("pub use base::Every\n\n{calls}");
    small_package(root, "middle", &["base"], &exports);
    let (ok, text) = run("1i32.f()");
    assert!(ok && text.contains("he 2 1 3 9\n"), "{text}");
    small_package(root, "middle", &["base"], calls);
    let (ok, text) = run("1i32.f()");
    assert!(!ok && text.contains("E0715"), "{text}");
    // Its own trait comes and goes.
    small_package(
        root,
        "middle",
        &["base"],
        &(trait_of("Own", &["f"], "4") + calls),
    );
    let (ok, text) = run("1i32.f()");
    assert!(ok && text.contains("he 2 1 3 4\n"), "{text}");
}

/// The call that an ambiguous one names compiles in its place.
#[test]
fn the_call_an_ambiguity_names_compiles() {
    let dir = tempfile::tempdir().expect("tempdir");
    let of = |name: &str| {
        format!(
            "    pub trait {name} {{\n        fn f(&self) -> i64 {{\n            1\n        }}\n        \
             fn put(&mut self, n: i64, _s: &str) -> i64 {{\n            n\n        }}\n        \
             fn take(self) -> i64 where Self: Sized {{\n            1\n        }}\n    }}\n\n    \
             impl {name} for i32 {{}}\n\n    impl {name} for [i32] {{}}\n\n"
        )
    };
    let traits = format!("mod m {{\n{}{}}}\n\n", of("A"), of("B"));
    let both = "use m::A\nuse m::B";
    for (uses, value, call, want) in [
        (both, "1i32", "x.f()", "A::f(&x)"),
        (both, "Box::new(1i32)", "x.f()", "A::f(&*x)"),
        (both, "Rc::new(1i32)", "x.f()", "A::f(&*x)"),
        (both, "&&1i32", "x.f()", "A::f(*x)"),
        (both, "&1i32", "x.f()", "A::f(x)"),
        (both, "&1i32", "x.take()", "A::take(*x)"),
        (both, "[1i32]", "x.f()", "A::f(&x[..])"),
        (both, "&[1i32]", "x.f()", "A::f(&(*x)[..])"),
        (both, "vec_of(1i32)", "x.f()", "A::f(&*x)"),
        (
            both,
            "1i32",
            "x.put(1 + 2, \"a\")",
            "A::put(&mut x, 1 + 2, \"a\")",
        ),
        ("use m::A as W\nuse m::B as _", "1i32", "x.f()", "W::f(&x)"),
        (
            "use m::A as _\nuse m::B as _",
            "1i32",
            "x.f()",
            "pkg::m::A::f(&x)",
        ),
    ] {
        let program = |call: &str| {
            format!(
                "use std::rc::Rc\n{uses}\n\n{traits}fn vec_of(n: i32) -> Vec<i32> {{\n    [n].to_vec()\n}}\n\n\
                 fn main() {{\n    let mut x = {value}\n    println(\"{{}}\", {call})\n    \
                 let _: Option<Rc<i32>> = None\n}}\n"
            )
        };
        // As the JSON output has it.
        let shown = format!("as in `{}`", want.replace('"', "\\\""));
        small_package(dir.path(), "app", &[], &program(call));
        let (ok, text) = shibac(&dir.path().join("app"), &["check"]);
        assert!(!ok && text.contains(&shown), "{call}: {text}");
        small_package(dir.path(), "app", &[], &program(want));
        let (ok, text) = shibac(&dir.path().join("app"), &["check"]);
        assert!(ok, "{want}: {text}");
    }
}
