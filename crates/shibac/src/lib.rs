//! The `shibac` compiler driver, as a library: the binary's [`start`], and
//! [`run_in`] for a caller that runs commands in its own process.

#![deny(clippy::undocumented_unsafe_blocks)]

/// A stderr line erases the progress line first, and it is redrawn after.
macro_rules! eprintln {
    ($($arg:tt)*) => {
        shiba_diag::progress::eprint_line(&format!($($arg)*))
    };
}

mod baseline;
mod bench_costs;
mod bundle;
mod cli;
mod commands;
mod context;
#[cfg(unix)]
mod daemon;
#[cfg(windows)]
#[path = "daemon_windows.rs"]
mod daemon;
mod follow;
#[cfg(unix)]
mod fork_server;
mod harness;
mod import;
mod import_macros;
mod import_tests;
mod integers;
mod lsp;
mod notes;
mod port;
mod primer;
mod record;
mod report;
mod resources;
mod settle;
mod sizes;
mod stopped;
mod target_lock;
mod targets;
mod tools;
mod waits;
mod watchdog;

pub use cli::{run_in, start};
pub use report::{Rendered, Stream};

/// The line `shibac --version` prints, for an internal-error report; it runs
/// no `git`, so it is safe inside the panic hook.
#[must_use]
pub fn version_line() -> String {
    format!("shibac {}", commands::version_text_in_hook())
}
