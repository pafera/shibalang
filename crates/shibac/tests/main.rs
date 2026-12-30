#[cfg(unix)] // drives `scripts/ci.sh`
mod affected_cache;
mod affected_rust;
mod api_item;
mod api_members;
mod c_objects;
mod check_quiet_unchanged;
mod check_share;
#[cfg(unix)] // `scripts/checkspeed.sh`
mod checkspeed;
mod ci_codeport;
#[cfg(unix)] // `scripts/ci.sh`
mod ci_sccache;
mod cli;
mod cli_explain;
mod cli_plumbing;
mod cli_wasm;
#[cfg(windows)] // `scripts/cputime.py`
mod cputime;
#[cfg(unix)] // the daemon listens on a Unix socket
mod daemon;
#[cfg(unix)] // `scripts/differential.sh`
mod differential_path;
mod dx_commands;
mod dx_fixes;
mod errors_only;
#[cfg(unix)] // `eval/fake-model.sh` and the eval sandbox
mod eval;
mod eval_tasks;
mod fast_path;
mod fix_property;
mod fix_test;
#[cfg(unix)] // the fork server is Unix only
mod fork_server_orphan;
// `--sanitize` is not available on Windows (docs/windows.md): the runtime
// archive is not instrumented and clang's MSVC ASan thunk clashes with the
// UCRT's `_msize` and `calloc` at link time; `nm` is a Unix tool too.
#[cfg(unix)]
mod fz_sanitize;
mod import;
mod import_behaviour;
mod import_builds;
mod import_crates;
mod import_http;
mod import_integers;
mod import_maud;
mod import_port;
mod import_rules;
mod import_serde;
mod import_sources;
mod import_specta;
mod import_targets;
mod import_tauri;
#[cfg(unix)] // it runs `sh`
mod import_tokio;
mod lint;
mod lsp;
mod map;
mod markers;
#[cfg(unix)] // `scripts/openssl-static.sh`
mod openssl_static;
mod optional_deps;
mod packages;
mod pkg_safety;
mod plugin;
#[path = "../../shiba_driver/tests/par/pool.rs"]
mod pool;
mod primer;
mod probes;
mod progress;
mod run_diag_stderr;
mod rv_likely_fixes;
mod target_dir;
mod target_lock;
mod test_changed;
mod treekey;

/// `text` with the canonical package directory `dir` named `$DIR`, so two
/// runs in different directories compare equal. On Windows, where a path
/// prints without `canonicalize`'s `\\?\` prefix and JSON doubles each `\`,
/// the directory as given and both spellings are masked too; elsewhere
/// exactly the canonical path is (a `/var` that is `/private/var` shows).
fn mask_dir(text: &str, dir: &std::path::Path) -> String {
    let canonical = dir.canonicalize().expect("canonical dir");
    #[cfg(not(windows))]
    {
        text.replace(canonical.to_str().expect("utf-8"), "$DIR")
    }
    #[cfg(windows)]
    {
        let canonical = canonical.display().to_string();
        let canonical = canonical.strip_prefix(r"\\?\").unwrap_or(&canonical);
        let mut text = text.to_string();
        for name in [canonical.to_string(), dir.display().to_string()] {
            // The JSON form first: it holds the plain one only with `\` doubled.
            text = text.replace(&name.replace('\\', "\\\\"), "$DIR");
            text = text.replace(&name, "$DIR");
        }
        text
    }
}

/// The compiler under test, with the resident compiler off.
///
/// A plain `check` starts a daemon, and a test that leaves one behind
/// holds a build's memory for ten minutes and can serve the next test's build.
/// A test that wants one says so (`daemon.rs`'s `Ask`).
fn shibac_cmd() -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_shibac"));
    command.env("SHIBA_DAEMON", "0");
    // Most tests read the diagnostics as JSON.
    command.env("SHIBA_DIAG", "json");
    // No shared object store unless a test names one.
    command.env("SHIBA_SHARED_CACHE", "");
    command
}

/// A program's file name under the output directory: `app` is `app.exe` on Windows.
fn exe_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// The flag a `build.shiba` package needs where there is no build sandbox yet
/// (Windows); nothing elsewhere, so the sandbox is what runs.
fn build_script_flag() -> &'static [&'static str] {
    if cfg!(windows) {
        &["--allow-unsandboxed-build"]
    } else {
        &[]
    }
}

/// A binary tool: `name` itself, which Windows has only as LLVM's `llvm-<name>`
/// (beside `clang`, in `LIBCLANG_PATH`'s directory or on `PATH`).
fn binary_tool(name: &str) -> std::process::Command {
    if !cfg!(windows) {
        return std::process::Command::new(name);
    }
    let program = format!("llvm-{name}");
    let beside = std::env::var_os("LIBCLANG_PATH")
        .map(|dir| std::path::PathBuf::from(dir).join(format!("{program}.exe")))
        .filter(|path| path.is_file());
    std::process::Command::new(beside.unwrap_or_else(|| program.into()))
}

/// The symbol lister.
fn nm() -> std::process::Command {
    binary_tool("nm")
}

/// [`shibac_cmd`] for a run that may execute a `build.shiba`.
///
/// Windows has no build sandbox yet (`E1014`), so a script runs only when the
/// command passes `--allow-unsandboxed-build`; Unix hosts keep their sandbox.
fn shibac_build_cmd() -> std::process::Command {
    let mut command = shibac_cmd();
    command.args(build_script_flag());
    if cfg!(windows) {
        // The installed `shibac` finds `pkgconfig\openssl.pc` beside itself
        // (docs/windows.md); the one under test sits in `target`, so name the
        // installer's directory when it is there.
        if let Some(home) = std::env::var_os("USERPROFILE") {
            let installed = std::path::Path::new(&home).join("bin").join("pkgconfig");
            if installed.is_dir() {
                let mut search = std::ffi::OsString::from(&installed);
                if let Some(old) = std::env::var_os("PKG_CONFIG_PATH") {
                    search.push(";");
                    search.push(old);
                }
                command.env("PKG_CONFIG_PATH", search);
            }
        }
    }
    command
}

/// `path` as a TOML basic-string value: forward slashes, no `\\?\` prefix,
/// so a Windows path survives inside double quotes (`C:/Users/x`).
fn toml_path(path: &std::path::Path) -> String {
    let text = path.display().to_string();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    text.replace('\\', "/")
}

/// The exit code `shibac run` reports for a program that panics or aborts:
/// the shell's `128 + SIGABRT` on Unix, `3` on Windows (docs/windows.md), where
/// Rust's MSVC programs exit with 3 and there are no signals.
const ABORT_EXIT: i32 = if cfg!(windows) { 3 } else { 134 };

/// Copy an executable that is about to run. `cp` does it, because a child that
/// another test forks meanwhile would inherit this process's open file, and
/// Linux does not run a file that is open for writing (`ETXTBSY`).
#[cfg(unix)]
fn copy_executable(from: impl AsRef<std::path::Path>, to: impl AsRef<std::path::Path>) {
    let done = std::process::Command::new("cp")
        .args([from.as_ref(), to.as_ref()])
        .status()
        .expect("run cp");
    assert!(done.success(), "cp failed");
}
