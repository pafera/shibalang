//! What an import removes when a signal stops it: its folders, once what it runs in them is
//! killed. On other systems than Unix nothing is.

use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Mutex, MutexGuard, PoisonError};

#[derive(Default)]
struct Left {
    dirs: Vec<PathBuf>,
    /// The groups of the processes.
    children: Vec<u32>,
}

static LEFT: Mutex<Left> = Mutex::new(Left {
    dirs: Vec::new(),
    children: Vec::new(),
});

/// While it is held, nothing is removed; once something is, this does not return.
fn hold() -> MutexGuard<'static, Left> {
    LEFT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Do `work` as a whole, or not at all.
pub fn whole<T>(work: impl FnOnce() -> T) -> T {
    let _held = hold();
    work()
}

/// The folder that `make` makes, to be removed.
pub fn folder(
    make: impl FnOnce() -> io::Result<tempfile::TempDir>,
) -> io::Result<tempfile::TempDir> {
    let mut left = hold();
    let made = make()?;
    left.dirs.push(made.path().to_path_buf());
    Ok(made)
}

/// `Command::output`.
pub fn output(command: &mut Command) -> io::Result<Output> {
    use std::process::Stdio;

    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    let mut left = hold();
    let child = command.spawn()?;
    let id = child.id();
    left.children.push(id);
    drop(left);
    let done = child.wait_with_output();
    hold().children.retain(|one| *one != id);
    done
}

/// While it is there, a signal that stops the process first removes the folders.
#[cfg(unix)]
pub struct Guard {
    before: Vec<(libc::c_int, libc::sigaction)>,
}

/// Where the number of the signal is written to.
#[cfg(unix)]
static TO: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

#[cfg(unix)]
extern "C" fn on_signal(signal: libc::c_int) {
    let byte = signal as u8;
    let to = TO.load(std::sync::atomic::Ordering::SeqCst);
    // SAFETY: `write` is async-signal-safe, and `byte` lives until it is done.
    unsafe { libc::write(to, std::ptr::from_ref(&byte).cast(), 1) };
}

/// Kill what this process started, and what that did.
#[cfg(unix)]
fn kill_all() {
    let started = Command::new("ps")
        .args(["-Ao", "pid=,ppid=,stat="])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn();
    let Ok(ps) = started else {
        return;
    };
    let mut known = vec![std::process::id()];
    let own = ps.id();
    let text = ps.wait_with_output().map(|done| done.stdout);
    let text = String::from_utf8_lossy(&text.unwrap_or_default()).into_owned();
    let all: Vec<(u32, u32)> = (text.lines())
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let (id, parent) = (words.next()?.parse().ok()?, words.next()?.parse().ok()?);
            let is_there = !words.next()?.starts_with('Z');
            (is_there && id != own).then_some((id, parent))
        })
        .collect();
    let mut at = 0;
    while let Some(&parent) = known.get(at) {
        let below = all
            .iter()
            .filter(|(id, of)| *of == parent && !known.contains(id));
        let below: Vec<u32> = below.map(|(id, _)| *id).collect();
        known.extend(below);
        at += 1;
    }
    for id in &known[1..] {
        // SAFETY: a process that was below this one a moment ago.
        unsafe { libc::kill(*id as i32, libc::SIGKILL) };
    }
}

/// Remove everything, and end by `signal`.
#[cfg(unix)]
fn stop(signal: libc::c_int) {
    // Kept to the end, so that no more is made.
    let left = hold();
    for child in &left.children {
        // SAFETY: a group that `output` started and has not seen end.
        unsafe { libc::kill(-(*child as i32), libc::SIGKILL) };
    }
    // The compiler starts some too: a `build.shiba`, a linker.
    for dir in &left.dirs {
        // The check may still write into it.
        for _ in 0..50 {
            kill_all();
            let _ = std::fs::remove_dir_all(dir);
            if !dir.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    kill_all();
    // SAFETY: the signal does what it does by default.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::kill(libc::getpid(), signal);
    }
}

#[cfg(unix)]
pub fn guard() -> Option<Guard> {
    use std::io::Read as _;
    use std::os::fd::IntoRawFd as _;

    let (mut from, to) = std::io::pipe().ok()?;
    let work = move || {
        let mut byte = [0];
        if from.read_exact(&mut byte).is_ok() {
            stop(libc::c_int::from(byte[0]));
        }
    };
    std::thread::Builder::new().spawn(work).ok()?;
    TO.store(to.into_raw_fd(), std::sync::atomic::Ordering::SeqCst);
    let mut before = Vec::new();
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: a zeroed sigaction is valid; `on_signal` only calls `write`.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            // One that is ignored (`nohup`) stays so.
            if libc::sigaction(signal, std::ptr::null(), &raw mut old) == 0
                && old.sa_sigaction != libc::SIG_IGN
            {
                libc::signal(signal, on_signal as *const () as libc::sighandler_t);
                before.push((signal, old));
            }
        }
    }
    Some(Guard { before })
}

#[cfg(unix)]
impl Drop for Guard {
    fn drop(&mut self) {
        // Waits for the end if a signal came.
        hold().dirs.clear();
        for (signal, old) in &self.before {
            // SAFETY: `old` is what was there.
            unsafe { libc::sigaction(*signal, old, std::ptr::null_mut()) };
        }
        let to = TO.swap(-1, std::sync::atomic::Ordering::SeqCst);
        // SAFETY: it is open, and this owns it. The thread ends with it.
        unsafe { libc::close(to) };
    }
}

#[cfg(not(unix))]
pub fn guard() {}
