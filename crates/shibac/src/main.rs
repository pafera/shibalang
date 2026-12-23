//! The `shibac` command line: one subcommand per SPEC §11.3.

#![deny(clippy::undocumented_unsafe_blocks)]

use std::process::ExitCode;

/// Stack for the compiler thread: deep but legal inputs recurse deeply.
const STACK_BYTES: usize = 256 << 20;

fn main() -> ExitCode {
    relaunch_for_small_memory();
    shiba_driver::mark("start");
    install_panic_hook();
    // A deliberate panic, so the hook's wiring and wording have a test.
    assert!(
        std::env::var_os("SHIBA_ICE_TEST").is_none_or(|mode| mode != "1"),
        "a deliberate panic (SHIBA_ICE_TEST)"
    );
    let worker = std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(shibac::start);
    let joined = worker.map(std::thread::JoinHandle::join);
    shiba_driver::mark("exit");
    match joined {
        Ok(Ok(code)) => ExitCode::from(code),
        _ => ExitCode::from(101),
    }
}

/// On a machine whose memory limits the build, malloc's per-CPU free
/// lists keep ~0.7 GiB of freed pages resident (port peak 5.4-5.7 GiB against
/// 4.8-4.9 with one list). libmalloc and glibc read these at start-up, so
/// relaunch once with them set, then drop them again so no program or tool
/// shibac starts inherits them. Not a check: only the allocator's layout.
#[cfg(unix)]
fn relaunch_for_small_memory() {
    use std::os::unix::process::CommandExt;
    const MARK: &str = "SHIBA_ALLOC_RELAUNCHED";
    const SETTINGS: [&str; 2] = ["MallocMaxMagazines", "MALLOC_ARENA_MAX"];
    if std::env::var_os(MARK).is_some() {
        // SAFETY: first thing in `main`, before any thread exists.
        unsafe {
            std::env::remove_var(MARK);
            for name in SETTINGS {
                std::env::remove_var(name);
            }
        }
        return;
    }
    if SETTINGS.iter().any(|name| std::env::var_os(name).is_some())
        || !shiba_driver::memory_is_tight()
    {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .env(MARK, "1")
            .env(SETTINGS[0], "1")
            .env(SETTINGS[1], "1")
            .exec();
    }
}

#[cfg(not(unix))]
fn relaunch_for_small_memory() {}

/// A panic is a bug in the compiler: report it once, as text or as `--json`'s
/// `{"ice":{..}}`, and keep the default hook's backtrace behind `SHIBA_BACKTRACE`.
fn install_panic_hook() {
    let default = std::panic::take_hook();
    let json = std::env::args().any(|arg| arg == "--json");
    std::panic::set_hook(Box::new(move |info| {
        let message = if let Some(text) = info.payload().downcast_ref::<&str>() {
            (*text).to_string()
        } else if let Some(text) = info.payload().downcast_ref::<String>() {
            text.clone()
        } else {
            "a panic with no message".to_string()
        };
        let location = info
            .location()
            .map_or_else(String::new, std::string::ToString::to_string);
        let version = shibac::version_line();
        // Not `end`: this thread may be the one holding stderr.
        shiba_diag::progress::try_end();
        if json {
            println!("{}", ice_json(&message, &location, &version));
        } else {
            eprint!("{}", ice_text(&message, &location, &version));
        }
        if std::env::var_os("SHIBA_BACKTRACE").is_some() {
            default(info);
        }
    }));
}

const REPORT: &str = "please report this with the input that caused it";

/// The text of an internal compiler error.
fn ice_text(message: &str, location: &str, version: &str) -> String {
    format!("error: internal compiler error: {message}\n  at {location}\n{version}\n{REPORT}\n")
}

/// The `--json` form of [`ice_text`].
fn ice_json(message: &str, location: &str, version: &str) -> String {
    serde_json::json!({"ice": {
        "message": message,
        "location": location,
        "version": version,
        "report": REPORT,
    }})
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::{ice_json, ice_text};

    #[test]
    fn ice_text_names_the_error_location_version_and_report() {
        let text = ice_text("boom", "src/x.rs:1:2", "shibac 0.1.40 (abc 2026-11-24)");
        assert_eq!(
            text,
            "error: internal compiler error: boom\n  at src/x.rs:1:2\n\
             shibac 0.1.40 (abc 2026-11-24)\n\
             please report this with the input that caused it\n"
        );
    }

    #[test]
    fn ice_json_is_one_object_under_ice() {
        let json: serde_json::Value =
            serde_json::from_str(&ice_json("boom", "src/x.rs:1:2", "shibac 0.1.40")).expect("json");
        assert_eq!(json["ice"]["message"], "boom");
        assert_eq!(json["ice"]["location"], "src/x.rs:1:2");
        assert_eq!(json["ice"]["version"], "shibac 0.1.40");
        assert_eq!(json.as_object().map(serde_json::Map::len), Some(1));
    }
}
