//! The resident compiler on Windows: not available yet (docs/windows.md).
//!
//! The Unix daemon listens on a Unix socket and checks its peer's uid; a
//! Windows one needs a named pipe and the pipe's client token instead. Until
//! then every command compiles in-process, which is what the Unix client
//! already does on any error talking to a daemon.

use crate::cli::{Cli, DaemonCommand, Globals};
use crate::report::Report;

const UNAVAILABLE: &str = "the resident compiler is not available on Windows yet; \
                           every command compiles in-process";

/// No daemon to forward to: the caller runs the command itself.
pub fn forward(_cli: &Cli) -> Option<u8> {
    None
}

/// `shibac daemon start|stop|status`.
pub fn manage(command: DaemonCommand) -> Report {
    match command {
        DaemonCommand::Status | DaemonCommand::Stop => Report::new(),
        DaemonCommand::Start | DaemonCommand::Run => Report::usage(UNAVAILABLE),
    }
}

/// `shibac daemon run`.
pub fn run(globals: &Globals) -> u8 {
    Report::usage(UNAVAILABLE).print("daemon", globals)
}
