//! `shiba-eval`: asks a model to solve small tasks in shiba and in Rust, then
//! compiles, fixes and runs the answers. Shells out to `shibac`, `rustc` and
//! the model command; depends on no compiler crate.

pub mod compare;
pub mod failures;
pub mod lang;
pub mod model;
pub mod prompt;
pub mod report;
pub mod run;
pub mod task;

use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use model::{CommandModel, Model, ModelError, Prompt, Reply, Usage, DEFAULT_MODEL_CMD};
pub use prompt::ContextKind;
pub use report::{Metrics, Report};
pub use run::{Attempt, Kind, TaskResult};
pub use task::{Lang, Task};

/// A split doc's text (SPEC.md): the parts its index links on `- [..](part)`
/// lines, joined in order; a file with no such lines is returned whole.
pub fn read_doc(index: &Path) -> io::Result<String> {
    let text = fs::read_to_string(index)?;
    let parts: Vec<&str> = text
        .lines()
        .filter_map(|l| {
            l.strip_prefix("- [")?
                .rsplit_once("](")?
                .1
                .strip_suffix(')')
        })
        .collect();
    if parts.is_empty() {
        return Ok(text);
    }
    let dir = index.parent().unwrap_or(Path::new(""));
    let mut out = String::new();
    for part in parts {
        let path = dir.join(part);
        let body = fs::read_to_string(&path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        out.push_str(&body);
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// One `shiba-eval run`.
#[derive(Debug, Clone)]
pub struct Config {
    pub tasks_dir: PathBuf,
    pub model_cmd: String,
    pub shibac: PathBuf,
    pub rustc: PathBuf,
    pub langs: Vec<Lang>,
    pub max_fixes: u32,
    /// How many times each (task, language) runs; 1 unless `--seeds` says more.
    pub seeds: usize,
    /// Bounds each compile and each program run.
    pub timeout: Duration,
    /// Bounds each model call.
    pub model_timeout: Duration,
    pub out_dir: PathBuf,
    /// Task ids; empty means all.
    pub only: Vec<String>,
    /// SPEC.md, sliced into the shiba prompt.
    pub spec: PathBuf,
    /// The std package, for `shibac api`.
    pub std_dir: PathBuf,
    /// Which shiba context prompts carry.
    pub context: ContextKind,
    /// Task runs in parallel; 0 or 1 is sequential.
    pub jobs: usize,
    /// Run programs unconfined when no sandbox tool exists.
    pub allow_unsandboxed: bool,
    /// See [`lang::Toolchain::allow_task_grants`].
    pub allow_task_grants: bool,
}

/// A finished run: `dir` holds `report.json`, `report.md` and `attempts/`.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub dir: PathBuf,
    pub report: Report,
}

/// Runs the eval with [`CommandModel`] over `config.model_cmd`.
pub fn run(config: &Config) -> Result<Outcome> {
    let model = CommandModel {
        cmd: config.model_cmd.clone(),
        timeout: config.model_timeout,
    };
    run_with(config, &model)
}

/// Runs the eval with any model.
pub fn run_with<M: Model + Sync>(config: &Config, model: &M) -> Result<Outcome> {
    let tasks = task::load_tasks(&config.tasks_dir, &config.only)?;
    if config.langs.is_empty() {
        return Err(Error("no languages".into()));
    }
    let sandbox = lang::Sandbox::detect();
    lang::sandbox_check(sandbox, config.allow_unsandboxed).map_err(Error)?;
    // Builds run with a scratch dir as cwd, so relative paths must go.
    let shibac = absolute_cmd(&config.shibac)?;
    let ctx = if config.langs.contains(&Lang::Shiba) {
        let spec =
            read_doc(&config.spec).map_err(|e| Error(format!("{}: {e}", config.spec.display())))?;
        prompt::Context::shiba(
            &shibac,
            &spec,
            &absolute(&config.std_dir)?,
            config.context,
            config.timeout,
        )?
    } else {
        prompt::Context::default()
    };
    let (run_id, dir) = run::create_run_dir(&config.out_dir)?;
    // The model runs elsewhere, so its context file path must be absolute.
    let dir = std::path::absolute(&dir).map_err(|e| Error(format!("{}: {e}", dir.display())))?;
    run::write_contexts(&ctx, &config.langs, &dir)?;
    let attempts_dir = dir.join("attempts");
    fs::create_dir(&attempts_dir).map_err(|e| Error(format!("{}: {e}", attempts_dir.display())))?;
    let env = run::Env {
        model,
        toolchain: lang::Toolchain {
            shibac,
            rustc: absolute_cmd(&config.rustc)?,
            timeout: config.timeout,
            sandbox,
            allow_unsandboxed: config.allow_unsandboxed,
            allow_task_grants: config.allow_task_grants,
        },
        ctx,
        max_fixes: config.max_fixes,
        attempts_dir,
        context_dir: dir.clone(),
    };
    let (results, aborted) = run::run_all(&env, &tasks, &config.langs, config.jobs, config.seeds);
    let report = Report {
        run_id,
        model_cmd: config.model_cmd.clone(),
        max_fixes: config.max_fixes,
        context: config.context,
        langs: config.langs.clone(),
        seeds: config.seeds.max(1),
        results,
        aborted: aborted.iter().map(|e| e.0.clone()).collect(),
    };
    let write = |name: &str, text: String| {
        let path = dir.join(name);
        fs::write(&path, text).map_err(|e| Error(format!("{}: {e}", path.display())))
    };
    let json = serde_json::to_string_pretty(&report.to_json()).unwrap_or_default();
    write("report.json", json + "\n")?;
    write("report.md", report.to_markdown())?;
    if !aborted.is_empty() {
        let why: Vec<&str> = aborted.iter().map(|e| e.0.as_str()).collect();
        return Err(Error(format!(
            "{}; report of the finished tasks: {}",
            why.join("; "),
            dir.join("report.md").display()
        )));
    }
    Ok(Outcome { dir, report })
}

fn absolute(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).map_err(|e| Error(format!("{}: {e}", path.display())))
}

/// A command with a `/` is a path and made absolute; a bare name stays for
/// `PATH` lookup.
fn absolute_cmd(cmd: &Path) -> Result<PathBuf> {
    if cmd.components().count() > 1 {
        absolute(cmd)
    } else {
        Ok(cmd.to_path_buf())
    }
}

/// A fresh empty directory under the system temp dir, removed on drop.
#[derive(Debug)]
pub struct ScratchDir(PathBuf);

impl ScratchDir {
    pub fn new(prefix: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            let path = base.join(format!("{prefix}-{}-{nanos}-{n}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Bytes kept per output stream; the rest is read and dropped.
pub const OUTPUT_CAP: usize = 1 << 20;

/// How long the drain threads get to finish after the child exits or is
/// killed; only a starved thread passes it, and the run then has no status.
/// 2 s failed two fixtures of a full suite run on 8 busy threads.
const DRAIN_GRACE: Duration = Duration::from_secs(20);

/// What a bounded child run produced.
#[derive(Debug)]
pub struct Finished {
    /// `None`: killed at the timeout, or its pipes outlived the grace period.
    pub status: Option<ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// A stream passed [`OUTPUT_CAP`] and was cut.
    pub truncated: bool,
    /// Killed for holding this many bytes, over the caller's limit.
    pub over_memory: Option<u64>,
    pub wall: Duration,
}

/// Runs `cmd` with `stdin` piped in, killing its process group at `timeout`
/// (`Child::try_wait` polling). The group is killed on
/// exit too, and what it wrote is read (stray holders of the pipes are ignored).
pub fn run_with_timeout(cmd: Command, stdin: &[u8], timeout: Duration) -> io::Result<Finished> {
    run_within(cmd, stdin, timeout, None)
}

/// The bytes process `pid` holds, compressed and swapped ones too on macOS; `None` when it cannot be read.
#[cfg(target_os = "macos")]
fn memory_of(pid: u32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // SAFETY: `info` is a zeroed V2 record, the flavor asked for.
    let rc = unsafe {
        libc::proc_pid_rusage(
            i32::try_from(pid).ok()?,
            libc::RUSAGE_INFO_V2,
            info.as_mut_ptr().cast(),
        )
    };
    // SAFETY: all-zero is a valid record, and the call filled it.
    (rc == 0).then(|| unsafe { info.assume_init() }.ri_phys_footprint)
}

#[cfg(target_os = "linux")]
fn memory_of(pid: u32) -> Option<u64> {
    // `spawn` can return just before `exec` swaps the memory: until then it is ours.
    let program = |pid: &str| std::fs::read_link(format!("/proc/{pid}/exe")).ok();
    if program(&pid.to_string())? == program("self")? {
        return None;
    }
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kib = |key: &str| -> Option<u64> {
        let line = status.lines().find_map(|line| line.strip_prefix(key))?;
        line.split_whitespace().next()?.parse().ok()
    };
    Some((kib("VmRSS:")? + kib("VmSwap:").unwrap_or(0)) * 1024)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn memory_of(_pid: u32) -> Option<u64> {
    None
}

/// [`run_with_timeout`], also killed once `cmd`'s own process holds more than `memory` bytes: a runaway
/// allocation in a few children at once takes the whole machine down.
pub fn run_within(
    mut cmd: Command,
    stdin: &[u8],
    timeout: Duration,
    memory: Option<u64>,
) -> io::Result<Finished> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let start = Instant::now();
    let mut child = cmd.spawn()?;
    // Detached: a grandchild holding stdin unread must not block us.
    if let Some(mut input) = child.stdin.take() {
        let data = stdin.to_vec();
        thread::spawn(move || {
            // EPIPE when the child ignores stdin is fine.
            let _ = input.write_all(&data);
        });
    }
    let (tx, rx) = mpsc::channel();
    let exited = Arc::new(AtomicBool::new(false));
    drain(child.stdout.take(), 0, tx.clone(), exited.clone());
    drain(child.stderr.take(), 1, tx, exited.clone());
    let mut over_memory = None;
    let mut status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if start.elapsed() >= timeout {
            break None;
        }
        if let Some(limit) = memory {
            // macOS may give a small negative number while a process ends.
            over_memory =
                memory_of(child.id()).filter(|&held| held > limit && i64::try_from(held).is_ok());
            if over_memory.is_some() {
                break None;
            }
        }
        thread::sleep(Duration::from_millis(10));
    };
    // Leftover group members would hold the pipes open.
    kill_group(&mut child);
    let _ = child.wait();
    exited.store(true, Ordering::Release);
    let wall = start.elapsed();
    let deadline = Instant::now() + DRAIN_GRACE;
    let mut outs: [(Vec<u8>, bool); 2] = Default::default();
    for _ in 0..2 {
        let Ok((i, buf, cut)) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        else {
            status = None;
            break;
        };
        outs[i] = (buf, cut);
    }
    let [(stdout, cut_out), (stderr, cut_err)] = outs;
    Ok(Finished {
        status,
        stdout,
        stderr,
        truncated: cut_out || cut_err,
        over_memory,
        wall,
    })
}

/// Reads `pipe` on a thread until EOF, or until it is empty once `exited` is
/// set, keeping the first [`OUTPUT_CAP`] bytes, and sends `(i, bytes, cut)`.
/// After the child and its group are gone everything they wrote is in the
/// pipe, so a stray holder of the write end (a sibling spawn stalled between
/// fork and exec) need not close it.
fn drain<R: Read + Pipe + Send + 'static>(
    pipe: Option<R>,
    i: usize,
    tx: Sender<(usize, Vec<u8>, bool)>,
    exited: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut cut = false;
        if let Some(mut p) = pipe {
            let mut chunk = [0u8; 8192];
            loop {
                if !p.readable(&exited) {
                    break;
                }
                match p.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let room = OUTPUT_CAP - buf.len();
                        buf.extend_from_slice(&chunk[..n.min(room)]);
                        cut |= n > room;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        }
        let _ = tx.send((i, buf, cut));
    });
}

/// A pipe's read end that can say whether a `read` would not block.
trait Pipe {
    /// True when data or EOF is waiting; false once `exited` is set and the
    /// pipe is empty. Waits otherwise.
    fn readable(&self, exited: &AtomicBool) -> bool;
}

#[cfg(unix)]
impl<T: std::os::fd::AsRawFd> Pipe for T {
    fn readable(&self, exited: &AtomicBool) -> bool {
        loop {
            let gone = exited.load(Ordering::Acquire);
            let mut fd = libc::pollfd {
                fd: self.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // Zero once the child is gone: only what is buffered counts.
            let wait = if gone { 0 } else { 20 };
            // SAFETY: one valid `pollfd` and a count of 1.
            let n = unsafe { libc::poll(&raw mut fd, 1, wait) };
            if n > 0 {
                return true;
            }
            if n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return true;
            }
            if gone && n == 0 {
                return false;
            }
        }
    }
}

#[cfg(windows)]
impl<T: std::os::windows::io::AsRawHandle> Pipe for T {
    fn readable(&self, exited: &AtomicBool) -> bool {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn PeekNamedPipe(
                pipe: *mut std::ffi::c_void,
                buffer: *mut std::ffi::c_void,
                size: u32,
                read: *mut u32,
                available: *mut u32,
                left: *mut u32,
            ) -> i32;
        }
        // No `poll` for pipes: peek, and wait a little while it is empty. A
        // sibling spawn that inherited the write end keeps EOF away, as on Unix.
        loop {
            let gone = exited.load(Ordering::Acquire);
            let mut available = 0u32;
            // SAFETY: a valid pipe handle, no buffer, one out-pointer.
            let ok = unsafe {
                PeekNamedPipe(
                    self.as_raw_handle(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &raw mut available,
                    std::ptr::null_mut(),
                )
            };
            // A failed peek is a broken pipe (EOF): the read says so.
            if ok == 0 || available > 0 {
                return true;
            }
            if gone {
                return false;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(not(any(unix, windows)))]
impl<T> Pipe for T {
    fn readable(&self, _: &AtomicBool) -> bool {
        true
    }
}

fn kill_group(child: &mut std::process::Child) {
    // `sh -c` children share the group; killing only `sh` would leave them
    // holding the pipes open.
    #[cfg(unix)]
    let _ = Command::new("kill")
        .arg("-KILL")
        .arg(format!("-{}", child.id()))
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_child_over_its_memory_limit_is_killed() {
        // awk doubles a string: past 64 MiB in well under a second, 2 GiB at the most.
        let grow = || {
            let mut cmd = Command::new("awk");
            cmd.arg("BEGIN { s = \"x\"; while (length(s) < 1000000000) s = s s; while (1) {} }");
            cmd
        };
        let limit = 64 << 20;
        let fin = run_within(grow(), b"", Duration::from_secs(30), Some(limit)).unwrap();
        assert!(fin.status.is_none());
        assert!(fin.over_memory.is_some_and(|held| held > limit), "{fin:?}");
        assert!(fin.wall < Duration::from_secs(20));
        let mut small = Command::new("sleep");
        small.arg("0.1");
        let fin = run_within(small, b"", Duration::from_secs(30), Some(limit)).unwrap();
        assert!(fin.status.is_some_and(|status| status.success()));
    }

    #[test]
    fn timeout_kills_the_whole_group() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("sleep 30 & sleep 30");
        let fin = run_with_timeout(cmd, b"", Duration::from_millis(200)).unwrap();
        assert!(fin.status.is_none());
        assert!(fin.wall < Duration::from_secs(10));
    }

    #[test]
    fn stdin_reaches_the_child() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("cat");
        let fin = run_with_timeout(cmd, b"hello", Duration::from_secs(10)).unwrap();
        assert!(fin.status.unwrap().success());
        assert_eq!(fin.stdout, b"hello");
    }

    #[test]
    fn output_is_capped() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("head -c 3000000 /dev/zero; echo e >&2");
        let fin = run_with_timeout(cmd, b"", Duration::from_secs(10)).unwrap();
        assert!(fin.status.unwrap().success());
        assert!(fin.truncated);
        assert_eq!(fin.stdout.len(), OUTPUT_CAP);
        assert_eq!(fin.stderr, b"e\n");
    }

    #[test]
    fn grandchild_holding_the_pipe_does_not_hang() {
        // In the group: killed on exit.
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("sleep 30 & echo hi");
        let fin = run_with_timeout(cmd, b"", Duration::from_secs(20)).unwrap();
        assert!(fin.status.unwrap().success());
        assert_eq!(fin.stdout, b"hi\n");
        assert!(fin.wall < Duration::from_secs(20));
        // Out of the group: it keeps the pipes, but all the group wrote is read.
        // The parent exits only once the child left the group (its `W` closes).
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(
            "perl -e 'pipe(R, W); if (fork) { close W; <R>; exit } \
             setpgrp(0, 0); close W; sleep 30'; echo hi",
        );
        let start = Instant::now();
        let fin = run_with_timeout(cmd, b"", Duration::from_secs(20)).unwrap();
        assert!(fin.status.unwrap().success());
        assert_eq!(fin.stdout, b"hi\n");
        // Well before the 30 s sleep would end.
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[test]
    fn a_sibling_spawn_stalled_before_exec_does_not_fail_the_run() {
        // A fork holds every pipe open until its exec. A run's pipes are
        // shared with a sibling's fork while its own spawn is in flight, and
        // an exec can be held up (load, an endpoint scanner) for longer than
        // `DRAIN_GRACE`. Here the run's own exec stalls 1 s.
        use std::os::unix::process::CommandExt;
        let stalled = thread::spawn(|| {
            thread::sleep(Duration::from_millis(300));
            let mut cmd = Command::new("true");
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // SAFETY: `sleep` is async-signal-safe.
            unsafe {
                cmd.pre_exec(|| {
                    libc::sleep(4);
                    Ok(())
                });
            }
            cmd.status().unwrap()
        });
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("echo hi");
        // SAFETY: `sleep` is async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                libc::sleep(1);
                Ok(())
            });
        }
        let fin = run_with_timeout(cmd, b"", Duration::from_secs(30)).unwrap();
        assert!(fin.status.is_some_and(|status| status.success()));
        assert_eq!(fin.stdout, b"hi\n");
        assert!(stalled.join().unwrap().success());
    }

    #[test]
    fn scratch_dir_is_empty_and_removed() {
        let path = {
            let d = ScratchDir::new("shiba-eval-test").unwrap();
            assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
            d.path().to_path_buf()
        };
        assert!(!path.exists());
    }
}
