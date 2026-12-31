//! What an import or a bundle that a signal stops leaves: nothing. It runs in a second `shibac` that
//! leads a process group of its own, and what it starts is in that group. The first waits for
//! it, passes signals on, and removes its folders once it is dead, so that none of its threads
//! still writes. No other process gets a signal: the shell's jobs, which may be children of the
//! first, are not in that group. On other systems than Unix there is no second process, and
//! nothing is removed.

use std::ffi::{OsStr, OsString};
use std::sync::OnceLock;

/// Ends the names of the folders of this import, but for what makes each unique.
static TOKEN: OnceLock<String> = OnceLock::new();

/// `prefix` for the name of a folder that goes with the import. It ends in `-`.
pub fn prefix(prefix: impl AsRef<OsStr>) -> OsString {
    let mut name = prefix.as_ref().to_os_string();
    name.push(TOKEN.get().map_or("", String::as_str));
    name
}

/// Lets go what other processes hold in a folder that is to be removed, by force or not: whether
/// nothing is left. A command that has one is asked to end before it is killed.
pub type Free<'a> = &'a dyn Fn(&std::path::Path, bool) -> bool;

#[cfg(unix)]
pub use unix::apart;

/// Run this command line, which makes folders in `dirs`, in a second process: its exit code.
/// `None` if it is to be run here.
#[cfg(not(unix))]
pub fn apart(_dirs: &[std::path::PathBuf], _free: Option<Free>) -> Option<u8> {
    None
}

#[cfg(unix)]
mod unix {
    use std::fs;
    use std::io::Read as _;
    use std::os::fd::{AsRawFd as _, IntoRawFd as _};
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering::SeqCst};
    use std::sync::{Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use super::{Free, TOKEN};

    /// How long a program that was asked to end may take.
    const PATIENCE: Duration = Duration::from_secs(8);

    /// The number of the first process, and the token.
    const VARIABLE: &str = "SHIBAC_IMPORT_OF";

    /// Where the number of a signal is written to.
    static TO: AtomicI32 = AtomicI32::new(-1);
    /// The last signal that ends the import.
    static CAME: AtomicI32 = AtomicI32::new(0);
    /// How many of them came.
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    /// The second process, until its number is free again.
    static SECOND: Mutex<Option<i32>> = Mutex::new(None);

    extern "C" fn on_signal(signal: libc::c_int) {
        if signal != libc::SIGTSTP {
            CAME.store(signal, SeqCst);
            COUNT.fetch_add(1, SeqCst);
        }
        let byte = signal as u8;
        // SAFETY: `write` is async-signal-safe, and `byte` lives until it is done.
        unsafe { libc::write(TO.load(SeqCst), (&raw const byte).cast(), 1) };
    }

    /// Send `signal` to the second process, or to its group.
    fn send(signal: libc::c_int, to_group: bool) {
        if let Some(id) = *SECOND.lock().unwrap_or_else(PoisonError::into_inner) {
            // SAFETY: this process started it and has not waited for it, so the number is its own.
            unsafe { libc::kill(if to_group { -id } else { id }, signal) };
        }
    }

    /// See the other one.
    pub fn apart(dirs: &[PathBuf], free: Option<Free>) -> Option<u8> {
        if is_second(free.is_some()) {
            return None;
        }
        let own = std::process::id();
        let now = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
        let token = format!("{own:x}{:05x}", now.subsec_nanos() >> 10);
        let (from, to) = std::io::pipe().ok()?;
        TO.store(to.into_raw_fd(), SeqCst);
        // Before the start, so that none is lost.
        let caught = catch();
        let second = std::env::current_exe().and_then(|exe| {
            Command::new(exe)
                .args(std::env::args_os().skip(1))
                .env(VARIABLE, format!("{own} {token}"))
                .stdin(Stdio::null())
                .process_group(0)
                .spawn()
        });
        let Ok(mut second) = second else {
            for signal in caught {
                // SAFETY: it did this before.
                unsafe { libc::signal(signal, libc::SIG_DFL) };
            }
            return None;
        };
        *SECOND.lock().unwrap_or_else(PoisonError::into_inner) = Some(second.id() as i32);
        std::thread::spawn(move || pass_on(from));
        Some(end(&mut second, &token, dirs, free))
    }

    /// Whether this is the second process. It ends with the first, but if it `is_patient`, what
    /// it started may end by itself, and its folders go.
    fn is_second(is_patient: bool) -> bool {
        // SAFETY: always succeeds.
        let parent = || unsafe { libc::getppid() };
        let Ok(given) = std::env::var(VARIABLE) else {
            return false;
        };
        // SAFETY: `main` waits for this thread, and there is no other yet.
        unsafe { std::env::remove_var(VARIABLE) };
        let Some((first, token)) = given.split_once(' ') else {
            return false;
        };
        // SAFETY: always succeeds.
        let leads = unsafe { libc::getpgrp() } == std::process::id() as i32;
        let first: i32 = first.parse().unwrap_or_default();
        if first != parent() || !leads {
            return false;
        }
        let _ = TOKEN.set(token.to_string());
        for signal in [libc::SIGTTIN, libc::SIGTTOU] {
            // SAFETY: this group is not the terminal's, and may still write its progress there.
            unsafe { libc::signal(signal, libc::SIG_IGN) };
        }
        // A program that asks for a password there would stop or ask for ever: it gets an error.
        // With `setsid`, the system would no longer end this group with the first process.
        let mut open = fs::OpenOptions::new();
        open.read(true).write(true).custom_flags(libc::O_NOCTTY);
        if let Ok(terminal) = open.open("/dev/tty") {
            // SAFETY: takes no argument, and the file is open.
            unsafe { libc::ioctl(terminal.as_raw_fd(), libc::TIOCNOTTY as _) };
        }
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            if parent() != first {
                crate::harness::end_tests();
                if is_patient {
                    // SAFETY: as below; this process does not end by it.
                    unsafe {
                        libc::signal(libc::SIGINT, libc::SIG_IGN);
                        libc::kill(0, libc::SIGINT);
                    }
                    std::thread::sleep(PATIENCE);
                }
                // SAFETY: signals the group that this process leads.
                unsafe { libc::kill(0, libc::SIGKILL) };
            }
        });
        true
    }

    /// Catch the signals that are not ignored (`nohup`), and return them.
    fn catch() -> Vec<libc::c_int> {
        // SAFETY: with any other, the second process could not be waited for.
        unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
        let ends = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];
        let mut all = [&ends[..], &[libc::SIGTSTP]].concat();
        all.retain(|signal| {
            // SAFETY: a zeroed sigaction is valid; `on_signal` is async-signal-safe.
            unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                let is_known = libc::sigaction(*signal, std::ptr::null(), &raw mut old) == 0;
                let is_wanted = is_known && old.sa_sigaction != libc::SIG_IGN;
                if is_wanted {
                    libc::signal(*signal, on_signal as *const () as libc::sighandler_t);
                }
                is_wanted
            }
        });
        all
    }

    fn pass_on(mut from: std::io::PipeReader) {
        let mut byte = [0];
        while from.read_exact(&mut byte).is_ok() {
            let signal = libc::c_int::from(byte[0]);
            if signal != libc::SIGTSTP {
                // What runs tests ends them on that one.
                let is_quit = signal == libc::SIGQUIT;
                send(if is_quit { libc::SIGTERM } else { signal }, false);
                continue;
            }
            send(libc::SIGSTOP, true);
            // SAFETY: stops this process until it is told to go on.
            unsafe {
                libc::signal(signal, libc::SIG_DFL);
                libc::raise(signal);
                libc::signal(signal, on_signal as *const () as libc::sighandler_t);
            }
            send(libc::SIGCONT, true);
        }
    }

    /// Wait for the second process: its exit code. If a signal ended it, leave nothing of it and
    /// end by that signal.
    fn end(second: &mut Child, token: &str, dirs: &[PathBuf], free: Option<Free>) -> u8 {
        let has_exited = loop {
            // SAFETY: a zeroed siginfo is valid, and lives until the call returns. The process
            // keeps its number, which is its group's too.
            let (done, code) = unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                let how = libc::WEXITED | libc::WNOWAIT;
                let id = second.id() as libc::id_t;
                let done = libc::waitid(libc::P_PID, id, &raw mut info, how);
                (done, info.si_code)
            };
            if done != 0 {
                if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                    break false;
                }
            } else if matches!(code, libc::CLD_EXITED | libc::CLD_KILLED | libc::CLD_DUMPED) {
                break code == libc::CLD_EXITED;
            } else {
                // macOS tells of one that is stopped too.
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let is_stopped = !has_exited || CAME.load(SeqCst) != 0;
        if is_stopped && !free.is_none_or(|free| ask(token, dirs, free, PATIENCE)) {
            // Whoever stops it does not want to wait: the next run removes the folders.
            send(libc::SIGKILL, true);
        } else if is_stopped {
            // One of the group may be in the middle of making a file.
            let mut empty = 0;
            for _ in 0..200 {
                send(libc::SIGKILL, true);
                empty = if remove(token, dirs, free) {
                    0
                } else {
                    empty + 1
                };
                if empty == 5 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        *SECOND.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let Ok(status) = second.wait() else {
            return 101;
        };
        let signal = match (CAME.load(SeqCst), status.code()) {
            (0, Some(code)) => return code as u8,
            (0, None) => status.signal().unwrap_or(libc::SIGKILL),
            (came, _) => came,
        };
        // SAFETY: the signal does what it does by default.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
        128 + signal as u8
    }

    /// Ask all that the second process, which is dead, started to end, and let its folders go
    /// without force. `false` if another signal came.
    fn ask(token: &str, dirs: &[PathBuf], free: Free, patience: Duration) -> bool {
        if own(token, dirs).is_empty() {
            return true;
        }
        let start = Instant::now();
        let mut seen = COUNT.load(SeqCst);
        // One Ctrl-C can come twice, from the terminal and from the program that started this.
        let mut is_again = move || {
            if start.elapsed() < Duration::from_millis(500) {
                seen = COUNT.load(SeqCst);
            }
            COUNT.load(SeqCst) > seen
        };
        send(libc::SIGINT, true);
        while start.elapsed() < patience && is_alive() {
            if is_again() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        for _ in 0..5 {
            let held = own(token, dirs)
                .iter()
                .filter(|dir| !free(dir, false))
                .count();
            if held == 0 {
                return true;
            }
            for _ in 0..20 {
                if is_again() {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        true
    }

    /// Whether the group has a process that runs: macOS does not count a dead one.
    fn is_alive() -> bool {
        let second = *SECOND.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: as in `send`; no signal is sent.
        second.is_some_and(|id| unsafe { libc::kill(-id, 0) } == 0)
    }

    /// Remove the folders of the import in `dirs`: whether there was one.
    fn remove(token: &str, dirs: &[PathBuf], free: Option<Free>) -> bool {
        let all = own(token, dirs);
        for dir in &all {
            if let Some(free) = free {
                free(dir, true);
            }
            let _ = fs::remove_dir_all(dir);
        }
        !all.is_empty()
    }

    fn own(token: &str, dirs: &[PathBuf]) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in dirs.iter().flat_map(fs::read_dir).flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let last = name.rsplit('-').next().unwrap_or_default();
            // What follows makes it unique.
            let is_own = last.len() > token.len() && last.starts_with(token);
            if is_own && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                found.push(entry.path());
            }
        }
        found
    }

    #[cfg(all(test, target_os = "macos"))]
    mod tests {
        use super::*;
        use std::os::unix::fs::PermissionsExt as _;
        use std::path::Path;

        /// What a stand-in for `hdiutil` was asked, and what was asked of its folder. No real
        /// image is stopped here: macOS tells the user of each.
        #[test]
        fn a_program_is_asked_before_it_is_killed() {
            for (on_signal, held, again, wanted) in [
                (
                    "echo INT >> log; sleep 0.2; exit 1",
                    0,
                    false,
                    "INT\nfree\n",
                ),
                // An image that is in use for a while.
                ("echo INT >> log; exit 1", 1, false, "INT\nfree\nfree\n"),
                // One that does not end.
                (
                    "echo INT >> log",
                    9,
                    false,
                    "INT\nfree\nfree\nfree\nfree\nfree\nforce\n",
                ),
                // Another signal: at once, and the folder is for the next run.
                ("echo INT >> log", 0, true, "INT\n"),
            ] {
                let dir = tempfile::tempdir().expect("tempdir");
                let stage = dir.path().join(".stage-tokenxyz");
                fs::create_dir(&stage).expect("mkdir");
                let file = dir.path().join("stand-in");
                let text = format!(
                    "#!/bin/sh\ntrap '{on_signal}' INT\n: > ready\nwhile :; do sleep 0.05; done\n"
                );
                fs::write(&file, text).expect("write");
                fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).expect("mode");
                // The second process, which the signal has ended.
                let mut second = Command::new("/bin/sh")
                    .args(["-c", "./stand-in; :"])
                    .current_dir(dir.path())
                    .process_group(0)
                    .spawn()
                    .expect("run");
                while !dir.path().join("ready").exists() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                *SECOND.lock().expect("lock") = Some(second.id() as i32);
                send(libc::SIGKILL, false);
                std::thread::sleep(Duration::from_millis(50));

                let log = dir.path().join("log");
                let note = |line: &str| {
                    let old = fs::read_to_string(&log).unwrap_or_default();
                    fs::write(&log, old + line + "\n").expect("write");
                };
                let calls = std::cell::Cell::new(0);
                let free = |folder: &Path, force: bool| {
                    assert_eq!(folder, stage);
                    note(if force { "force" } else { "free" });
                    calls.set(calls.get() + 1);
                    calls.get() > held
                };
                let dirs = [dir.path().to_path_buf()];
                if again {
                    std::thread::spawn(|| {
                        std::thread::sleep(Duration::from_millis(800));
                        COUNT.fetch_add(1, SeqCst);
                    });
                }
                let start = Instant::now();
                let patience = Duration::from_secs(if again { 60 } else { 2 });
                let done = ask("token", &dirs, &free, patience);
                assert_eq!(done, !again);
                if done && held == 9 {
                    remove("token", &dirs, Some(&free));
                    assert!(!stage.exists());
                }
                assert!(start.elapsed() < Duration::from_secs(20));
                assert_eq!(
                    fs::read_to_string(&log).expect("log"),
                    wanted,
                    "{on_signal}"
                );
                send(libc::SIGKILL, true);
                *SECOND.lock().expect("lock") = None;
                second.wait().expect("wait");
            }
        }
    }
}
