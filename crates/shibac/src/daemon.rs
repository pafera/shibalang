//! The resident compiler (docs/architecture.md, Resident compiler). `shibac daemon run` serves every
//! package root of the user over one Unix socket, one request at a
//! time in arrival order, keeping each root's parsed files and incremental
//! manifest in memory until `SHIBA_DAEMON_MAX_MB` evicts the least recently
//! used; `--daemon` or `SHIBA_DAEMON=1` makes the CLI a client of it.
//!
//! Protocol: the client writes one JSON request line and reads frames until
//! the last: a tag byte, a little-endian `u32` length and that many bytes.
//! `o` and `e` are stdout and stderr bytes in order, `x` the exit code (one
//! byte, last), `r` a refusal with its reason (the client then compiles
//! in-process), `j` the JSON answer to `ping` or `stop`, and `p` a progress
//! snapshot for the client's display (when the request asks for one),
//! `w` how many requests are ahead of a queued one and `s` its turn.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

use clap::Parser;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use shiba_driver::Resident;

use crate::cli::{Cli, Command, DaemonCommand, Globals};
use crate::commands;
use crate::context::{find_manifest, Context};
use crate::report::{Rendered, Report, Stream, INTERNAL, USAGE};

/// Bumped when a request or a frame changes meaning.
const PROTOCOL: u64 = 2;
/// How long a daemon waits for a request before exiting. Ten minutes,
/// because `check` starts one and a shorter idle would have a human's
/// second `check` pay the cold build again.
const IDLE: Duration = Duration::from_mins(10);
/// How long a running daemon has to answer a ping before the client gives up
/// on it and compiles in-process.
const PROBE: Duration = Duration::from_millis(20);
/// How long a client waits for a daemon it started to answer, and what
/// `daemon stop` waits for too.
const START: Duration = Duration::from_secs(10);
/// How long `daemon start` waits for a daemon that is still running: on a busy
/// machine it can be slow to answer, and nothing else does the work.
const START_ASKED: Duration = Duration::from_mins(1);
const MAX_REQUEST: u64 = 1 << 20;
/// The default footprint budget, in MiB, over which the least recently
/// used roots are dropped. One port root after `check --tests`, `build` and
/// `test` is about 3.4-4.0 GB footprint, so this keeps one hot.
const MAX_MB: u64 = 4096;
/// The stack a served build runs on: the CLI main thread's (`main.rs`).
const STACK: usize = 256 << 20;
/// How long a served request's frame may wait for its client to read.
const WRITE: Duration = Duration::from_secs(30);
/// How long a queued client waits before saying so on stderr.
const NOTICE: Duration = Duration::from_secs(3);
/// How often a queued request re-sends `w`, well under `STALL`.
const HEARTBEAT: Duration = Duration::from_secs(10);
/// How long a client waits for its FIRST frame before deciding the
/// daemon is not going to answer. `SHIBA_DAEMON_STALL_S` overrides it (tests use
/// a small value). Only the first frame is bounded — once one arrives the daemon
/// is serving this request and may legitimately work for minutes.
const STALL: Duration = Duration::from_mins(1);
/// How long `ping`, `status` and `stop`, which wait for no build, wait.
const CONTROL: Duration = Duration::from_secs(5);
/// How long `daemon stop` waits for a draining daemon to exit; past it
/// the daemon drains on.
const DRAIN_WAIT: Duration = Duration::from_mins(1);
/// How long a draining daemon waits for its running request before it
/// exits anyway; `SHIBA_DAEMON_DRAIN_S` overrides it.
/// Above the 600 s per-test limit, so one slow test cannot trip it.
const DRAIN_LIMIT: Duration = Duration::from_mins(30);
const MAX_FRAME: usize = 1 << 30;

/// Variables besides `SHIBA_*` a build reads; a daemon serves only a client
/// whose values match its own.
const PASSED: [&str; 15] = [
    "HOME",
    "PATH",
    "TMPDIR",
    "DEVELOPER_DIR",
    "MACOSX_DEPLOYMENT_TARGET",
    "SDKROOT",
    "WASI_SDK_PATH",
    "LLVM_SYS_231_PREFIX",
    "CC",
    "CXX",
    "CFLAGS",
    "LDFLAGS",
    "PKG_CONFIG_PATH",
    "PYTHONPATH",
    "GOPATH",
];

/// Whether a daemon can produce exactly what this process would.
fn served(command: &Command, globals: &Globals) -> bool {
    matches!(
        command,
        Command::Build { .. } | Command::Check { .. } | Command::Test { .. }
    ) && !globals.sanitize
        && globals.target.is_none()
        && globals
            .std_path
            .as_ref()
            .is_none_or(|path| path.is_absolute())
}

/// What the command line asks of the resident compiler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// `--no-daemon` or `SHIBA_DAEMON=0`: compile in-process.
    Never,
    /// The default for a command that is not `check`: a daemon that answers
    /// now serves this build, and one is never started.
    Running,
    /// `--daemon`, `SHIBA_DAEMON=1` or `SHIBA_DAEMON=auto`: start one when
    /// none answers, then use it.
    Start,
}

/// Which of the three the flag and `SHIBA_DAEMON` ask for; the flag and an
/// explicit variable agree, and `SHIBA_DAEMON=0` beats everything.
///
/// With nothing asked, `check` starts a daemon and every other command
/// waits for one that answers. `check` is the loop a person runs over and over,
/// so it is the one that should pay the cold build once; a `build`, a `test` or
/// a `run` is not.
fn mode(command: &Command, globals: &Globals) -> Mode {
    let asked = match std::env::var("SHIBA_DAEMON") {
        Ok(value) => match value.trim() {
            "" => None,
            "0" | "false" | "off" => Some(Mode::Never),
            "1" | "true" | "yes" | "auto" => Some(Mode::Start),
            _ => None,
        },
        Err(_) => None,
    };
    match (globals.no_daemon, globals.daemon, asked) {
        (true, _, _) | (_, _, Some(Mode::Never)) => Mode::Never,
        (_, true, _) | (_, _, Some(Mode::Start)) => Mode::Start,
        _ if matches!(command, Command::Check { .. }) => Mode::Start,
        _ => Mode::Running,
    }
}

/// Run `cli` through the package's daemon when it can serve it; `None` means
/// compile in-process. A plain `check` starts one; every other command
/// waits for one that answers.
pub fn forward(cli: &Cli) -> Option<u8> {
    let mode = mode(&cli.command, &cli.globals);
    if mode == Mode::Never || !served(&cli.command, &cli.globals) {
        return None;
    }
    // Timings go to the daemon's stderr, not the client's. Say so, since a
    // measurement labelled "warm daemon" was in fact in-process.
    if std::env::var_os("SHIBA_TIMINGS").is_some()
        || std::env::var_os("SHIBA_TIME_PASSES").is_some()
    {
        eprintln!(
            "note: SHIBA_TIMINGS/SHIBA_TIME_PASSES run check in-process, not through the daemon"
        );
        return None;
    }
    let mut start = Instant::now();
    let cwd = std::env::current_dir().ok()?;
    let root = find_manifest(&cwd)?;
    tick("SHIBA_CLIENT_TIMINGS", "manifest", &mut start);
    // A daemon that answers now serves this build. `check` starts one by
    // default; every other command only uses one that answers.
    let mut spawned = false;
    let found = socket_path(false).ok().and_then(|socket| probe(&socket));
    // Never queue on a draining daemon; the socket is keyed by this
    // binary's identity, so another build's daemon is never found here.
    if let Some(info) = found.as_ref().filter(|info| !info["draining"].is_null()) {
        eprintln!(
            "shibac: the daemon (pid {}) is stopping; running without it",
            info["pid"]
        );
        return None;
    }
    if found.is_none() {
        if mode == Mode::Running {
            return None;
        }
        let Ok(mut child) = spawn() else {
            return None;
        };
        spawned = true;
        // Wait the full `START`, but stop waiting the moment the
        // daemon we started dies — a refused runtime directory or a lock held
        // by another daemon fails in milliseconds, and a one-second cap instead
        // would have a loaded machine compile in-process every time.
        //
        // Keep the answer seen, since a second probe can miss it again.
        let mut answered = false;
        let _ = wait_until(START, || {
            answered = socket_path(false).is_ok_and(|socket| answers(&socket));
            answered || dead(&mut child)
        });
        if !answered {
            // It never came up. Stop the process this call started — by its
            // pid, not by a `stop` request that could reach another daemon's
            // socket — so nothing idles for ten minutes holding nothing.
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    }
    tick("SHIBA_CLIENT_TIMINGS", "ping", &mut start);
    let socket = socket_path(false).ok()?;
    let argv: Option<Vec<String>> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string().ok())
        .collect();
    let mut request = json!({
        "protocol": PROTOCOL,
        "op": "run",
        "compiler": identity()?,
        "argv": argv?,
        "cwd": cwd.to_str()?,
        "root": root.to_str()?,
        "env": env_subset(),
        "target_dir": cli.globals.target_dir.as_ref().and_then(|dir| dir.to_str()),
        "diag": std::env::var("SHIBA_DIAG").unwrap_or_default(),
        "stdout_tty": std::io::IsTerminal::is_terminal(&std::io::stdout()),
    });
    // Tests run with the client's whole environment, and `env("N")` reads it.
    let strict = matches!(cli.command, Command::Test { .. });
    let mut vars = BTreeMap::new();
    for (key, value) in std::env::vars_os() {
        match (key.into_string(), value.into_string()) {
            (Ok(key), Ok(value)) => {
                vars.insert(key, value);
            }
            _ if strict => return None,
            // `env` takes one that is not UTF-8 for unset.
            _ => {}
        }
    }
    request["child_env"] = json!(vars);
    // The daemon sends its passes; this process draws them.
    if let Some(check) = crate::cli::progress_wanted(&cli.command, &cli.globals) {
        request["progress"] = json!(if check { "check" } else { "build" });
        shiba_diag::progress::begin(check, crate::cli::stderr_width());
    }
    tick("SHIBA_CLIENT_TIMINGS", "request", &mut start);
    match exchange(&socket, &request) {
        Ok(Reply::Done(rendered)) => {
            tick("SHIBA_CLIENT_TIMINGS", "exchange", &mut start);
            let code = rendered.write();
            tick("SHIBA_CLIENT_TIMINGS", "write", &mut start);
            Some(code)
        }
        Err(err) => {
            if std::env::var_os("SHIBA_CLIENT_TIMINGS").is_some() {
                eprintln!("fallback     error: {err:?}");
            }
            if !spawned {
                let _ = spawn();
            }
            None
        }
        // A draining daemon of this binary holds the lock a new one
        // needs; it exits within its drain limit.
        Ok(Reply::Refused(why)) if why == STOPPING => None,
        Ok(Reply::Refused(_) | Reply::Info(_)) => {
            // A stale daemon exits; leave one of ours behind. Never
            // `stop` one this call started: other roots' clients may be
            // queued on it by now, and a refused request left it nothing.
            if !spawned {
                let _ = spawn();
            }
            None
        }
    }
}

/// Print how long the step that just ended took, when `env` is set: a
/// daemon's `SHIBA_TIMINGS` (its stderr), or a client's
/// `SHIBA_CLIENT_TIMINGS`, since a client with `SHIBA_TIMINGS` compiles
/// in-process instead of forwarding.
fn tick(env: &str, label: &str, start: &mut Instant) {
    if std::env::var_os(env).is_some() {
        let now = Instant::now();
        let millis = now.duration_since(*start).as_secs_f64() * 1000.0;
        eprintln!("{label:<12} {millis:>9.2} ms");
        *start = now;
    }
}

/// Whether a daemon answers a ping within `PROBE`.
fn answers(socket: &Path) -> bool {
    probe(socket).is_some()
}

/// The ping answer of a daemon that answers within `PROBE`.
fn probe(socket: &Path) -> Option<Value> {
    // The probe's own limit, passed in: `exchange_on_with_stall` sets `STALL`
    // on the first frame, and a daemon that answers must not make a client
    // wait a minute to find that out.
    //
    // `quiet`: `wait_until` retries this every 10 ms, so a probe that misses its
    // 20 ms budget must not print the "running without it" line a thousand times.
    connect(socket)
        .and_then(|stream| {
            exchange_on_with_stall(
                stream,
                &json!({"protocol": PROTOCOL, "op": "ping"}),
                PROBE,
                true,
            )
        })
        .ok()
        .and_then(|reply| match reply {
            Reply::Info(info) => Some(info),
            _ => None,
        })
}

/// `shibac daemon start|stop|status`.
pub fn manage(command: DaemonCommand) -> Report {
    // One daemon serves every root; the one here, if any, is named in
    // the answers about it.
    let root = std::env::current_dir()
        .ok()
        .and_then(|cwd| find_manifest(&cwd));
    let root = root.as_deref();
    match command {
        DaemonCommand::Start => start(root),
        DaemonCommand::Stop => stop(root),
        DaemonCommand::Status => status(root),
        DaemonCommand::Run => Report::usage("`daemon run` serves in the foreground"),
    }
}

/// `shibac daemon run`: serve until stopped, idle or the binary changes.
pub fn run(globals: &Globals) -> u8 {
    match serve() {
        Ok(()) => 0,
        Err(report) => report.print("daemon", globals),
    }
}

fn start(root: Option<&Path>) -> Report {
    if let Some(info) = ping(root) {
        let draining = !info["draining"].is_null();
        if info["compiler"].as_str() == identity().as_deref() && !draining {
            return info_report(format!("a daemon is running (pid {})", info["pid"]), info);
        }
        // Another build of the compiler: replace it. A draining one
        // (or one stopped here) exits only when its requests are done.
        if !draining {
            let _ = request(root, "stop");
        }
        if !wait_until(DRAIN_WAIT, || gone_from(root, &info)) {
            return info_report(
                format!(
                    "the daemon (pid {}) is draining; it exits when its running request ends (30 min by default), and the next `daemon start` or `check` starts another",
                    info["pid"]
                ),
                info,
            );
        }
    }
    let mut child = match spawn() {
        Ok(child) => child,
        Err(why) => return Report::internal(format!("starting the daemon: {why}")),
    };
    let mut info = None;
    let _ = wait_until(START_ASKED, || {
        info = ping(root);
        info.is_some() || dead(&mut child)
    });
    match info {
        Some(info) => info_report(format!("started a daemon (pid {})", info["pid"]), info),
        None => {
            Report::internal("the daemon did not start; `shibac daemon run` says why".to_string())
        }
    }
}

fn stop(root: Option<&Path>) -> Report {
    match control(root, "stop") {
        Err(pid) => wedged(pid),
        Ok(Some(mut info)) => {
            // It drains: what runs, what is queued and what arrives
            // finish first.
            let pending = info["pending"].as_u64().unwrap_or(0);
            // The running request may finish; the queued are refused.
            if pending > 0 {
                eprintln!(
                    "shibac: the daemon is stopping after its running request ({} queued refused); waiting for it to exit",
                    pending - 1
                );
            }
            let gone = wait_until(DRAIN_WAIT, || gone_from(root, &info));
            info["stopped"] = json!(gone);
            let text = if gone {
                "stopped the daemon".to_string()
            } else {
                format!(
                    "the daemon (pid {}) is still draining; it exits when its running request ends (30 min by default)",
                    info["pid"]
                )
            };
            info_report(text, info)
        }
        Ok(None) => info_report(
            "no daemon is running".to_string(),
            json!({"running": false}),
        ),
    }
}

/// A daemon that takes a connection and says nothing.
fn wedged(pid: Option<i32>) -> Report {
    let limit = stall_limit().min(CONTROL).as_secs();
    Report::internal(match pid {
        Some(pid) => {
            format!("the daemon (pid {pid}) did not answer in {limit} s; `kill -9 {pid}` ends it")
        }
        None => format!("the daemon (unknown pid) did not answer in {limit} s"),
    })
}

/// Whether the daemon `info` describes has exited: none answers, or another
/// (one a `start` or `check` began since) does.
fn gone_from(root: Option<&Path>, info: &Value) -> bool {
    match control(root, "ping") {
        Ok(now) => now.is_none_or(|now| now["pid"] != info["pid"]),
        Err(_) => false,
    }
}

fn status(root: Option<&Path>) -> Report {
    // `status` waits its turn behind a build; `ping` still answers then.
    let answer = match ping_held(root) {
        Err(pid) => match ping(root) {
            Some(info) => Some(info),
            None => return wedged(pid),
        },
        Ok(info) => info,
    };
    match answer {
        Some(info) => {
            let mut text = format!(
                "a daemon is running (pid {}, footprint {} MB of {} MB)\n",
                info["pid"],
                info["footprint_bytes"].as_u64().unwrap_or(0) >> 20,
                info["budget_bytes"].as_u64().unwrap_or(0) >> 20,
            );
            if let Some(why) = info["draining"].as_str() {
                text.push_str(&format!(
                    "  draining ({why}): exits after {} request(s) running or queued\n",
                    info["pending"]
                ));
            }
            for held in info["roots"].as_array().into_iter().flatten() {
                text.push_str(&format!(
                    "  {} ({} builds, {} MB)\n",
                    held["root"].as_str().unwrap_or("?"),
                    held["builds"],
                    held["live_bytes"].as_u64().unwrap_or(0) >> 20,
                ));
            }
            text.pop();
            info_report(text, info)
        }
        None => info_report(
            "no daemon is running".to_string(),
            json!({"running": false}),
        ),
    }
}

/// What one resident holds, as JSON; an absent resident holds nothing.
fn held_json(resident: Option<&Resident>) -> Value {
    let held = resident.map(Resident::held).unwrap_or_default();
    json!({
        "files": held.files,
        "text_bytes": held.text_bytes,
        "parsed_bytes": held.parsed_bytes,
        "expanded_bytes": held.expanded_bytes,
        "interface_bytes": held.interface_bytes,
        "nodes": held.nodes,
        "overlay_bytes": held.overlay_bytes,
        "restored_bytes": held.restored_bytes,
        "total_bytes": held.total(),
    })
}

fn info_report(text: String, data: Value) -> Report {
    let mut report = Report::new();
    report.text = Some(format!("{text}\n"));
    report.data = data;
    report
}

/// Poll `done` for up to `within`, returning whether it held.
fn wait_until(within: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn ping(root: Option<&Path>) -> Option<Value> {
    request(root, "ping")
}

/// [`ping`] with the residents' `held` sizes, which walks every cached AST
/// and so is asked for only by `daemon status`.
fn ping_held(root: Option<&Path>) -> Result<Option<Value>, Option<i32>> {
    control(root, "status")
}

/// Send `op` to the daemon, if one answers; about `root`, when given.
fn request(root: Option<&Path>, op: &str) -> Option<Value> {
    control(root, op).ok().flatten()
}

/// [`request`], with the pid of a daemon that connected and did not answer.
fn control(root: Option<&Path>, op: &str) -> Result<Option<Value>, Option<i32>> {
    let Some(stream) = socket_path(false).ok().and_then(|path| connect(&path).ok()) else {
        return Ok(None);
    };
    let pid = peer_pid(&stream);
    let mut asked = json!({"protocol": PROTOCOL, "op": op});
    if let Some(root) = root.and_then(Path::to_str) {
        asked["root"] = json!(root);
    }
    match exchange_on_with_stall(stream, &asked, stall_limit().min(CONTROL), true) {
        Ok(Reply::Info(info)) => Ok(Some(info)),
        Err(err) if is_timeout(&err) => Err(pid),
        _ => Ok(None),
    }
}

/// Start `shibac daemon run`, detached from this process.
/// Whether the daemon started as `child` died. One that exits `USAGE` lost the
/// lock to another daemon. That one is coming up and will answer, or is on its
/// way out and never will: so another is started in its place.
fn dead(child: &mut std::process::Child) -> bool {
    match child.try_wait() {
        Ok(Some(status)) if status.code() == Some(USAGE.into()) => {
            std::thread::sleep(Duration::from_millis(100));
            spawn().map(|next| *child = next).is_err()
        }
        Ok(status) => status.is_some(),
        Err(_) => false,
    }
}

fn spawn() -> io::Result<std::process::Child> {
    Process::new(std::env::current_exe()?)
        .args(["daemon", "run"])
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
}

/// What a daemon answered.
enum Reply {
    Done(Rendered),
    Refused(String),
    Info(Value),
}

/// Send `request` over the socket at `path` and read the answer.
fn exchange(path: &Path, request: &Value) -> io::Result<Reply> {
    exchange_on(connect(path)?, request)
}

/// Connect to a daemon's socket, after the ownership checks on both ends.
fn connect(path: &Path) -> io::Result<UnixStream> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_socket() || meta.uid() != uid() {
        return Err(io::Error::other("not this user's socket"));
    }
    let stream = UnixStream::connect(path)?;
    if peer_uid(&stream) != Some(uid()) {
        return Err(io::Error::other("the daemon runs as another user"));
    }
    Ok(stream)
}

/// Send `request` over an open connection and read the answer.
fn exchange_on(stream: UnixStream, request: &Value) -> io::Result<Reply> {
    exchange_on_with_stall(stream, request, stall_limit(), false)
}

/// [`exchange_on`] with the stall given, so a test does not wait a minute.
fn exchange_on_with_stall(
    stream: UnixStream,
    request: &Value,
    stall: Duration,
    quiet: bool,
) -> io::Result<Reply> {
    let quiet = if quiet {
        QUIET_PROBE.store(true, std::sync::atomic::Ordering::SeqCst);
        true
    } else {
        false
    };
    let done = exchange_frames(stream, request, stall);
    if quiet {
        QUIET_PROBE.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    done
}

/// The frame loop of [`exchange_on_with_stall`].
fn exchange_frames(stream: UnixStream, request: &Value, stall: Duration) -> io::Result<Reply> {
    let mut stream = stream;
    let mut line = request.to_string();
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    let mut input = BufReader::new(stream);
    let mut rendered = Rendered::default();
    // A daemon that says nothing for STALL is stuck. `Err` here makes the caller fall
    // back to an in-process run, so a wedged daemon costs a message, not the session.
    // ONE deadline covers the whole wait until the daemon is actually
    // serving this request. A `w` frame says "still queued", not "serving you
    // now": `daemon stop` sets the daemon draining, it announces the queue and
    // then never serves it, and every request behind it would hang.
    // Once a non-`w` frame arrives the daemon is working on THIS request and may
    // legitimately run for minutes — a `test` sends nothing while it builds — so
    // the deadline stops applying there.
    //
    // `poll` rather than `SO_RCVTIMEO`: the socket's timeout cannot be cleared
    // once set on macOS (`setsockopt` answers EINVAL), which would leave every
    // frame after the first bounded by `stall` after all.
    // Each `w` restarts it; the daemon re-sends one every HEARTBEAT.
    let mut deadline = Instant::now() + stall;
    let mut queued = true;
    let mut noticed = false;
    loop {
        if queued && input.buffer().is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || !readable(input.get_ref(), left)? {
                return Err(no_answer(input.get_ref(), stall));
            }
        }
        let (tag, payload) = match read_frame(&mut input) {
            Ok(frame) => frame,
            Err(err) if is_timeout(&err) => return Err(no_answer(input.get_ref(), stall)),
            Err(err) => return Err(err),
        };
        if tag != b'w' {
            queued = false;
        }
        match tag {
            b'o' => rendered.chunks.push((Stream::Stdout, payload)),
            b'e' => rendered.chunks.push((Stream::Stderr, payload)),
            b'x' => {
                rendered.code = payload.first().copied().unwrap_or(INTERNAL);
                return Ok(Reply::Done(rendered));
            }
            b'p' => shiba_diag::progress::apply(&payload),
            // Queued behind `payload` requests; say so if the wait is long.
            b'w' => {
                deadline = Instant::now() + stall;
                let ahead = String::from_utf8_lossy(&payload).into_owned();
                // Say so only if the wait is long, and never past the deadline
                // this loop is already counting down.
                let left = deadline.saturating_duration_since(Instant::now());
                let notice = NOTICE.min(left);
                if !noticed
                    && input.buffer().is_empty()
                    && !notice.is_zero()
                    && !readable(input.get_ref(), notice).unwrap_or(false)
                {
                    eprintln!("shibac: waiting for the daemon ({ahead} ahead in its queue)");
                    noticed = true;
                }
            }
            b's' => {}
            b'r' => {
                return Ok(Reply::Refused(
                    String::from_utf8_lossy(&payload).into_owned(),
                ))
            }
            b'j' => {
                let info = serde_json::from_slice(&payload).map_err(io::Error::other)?;
                return Ok(Reply::Info(info));
            }
            _ => return Err(io::Error::from(io::ErrorKind::InvalidData)),
        }
    }
}

/// How long the client waits for a frame, `SHIBA_DAEMON_STALL_S` if set.
fn stall_limit() -> Duration {
    std::env::var("SHIBA_DAEMON_STALL_S")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|&seconds| seconds > 0)
        .map_or(STALL, Duration::from_secs)
}

/// Whether `err` is a read timeout rather than a real failure.
///
/// Nothing sets `SO_RCVTIMEO` any more (`readable` polls instead), so this is
/// defence in depth: a `read_frame` that one day does time out must be reported
/// as a stall, not as a broken daemon.
fn is_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// The daemon's pid, for the stall message. `None` when the platform will not say.
fn peer_pid(stream: &UnixStream) -> Option<i32> {
    #[cfg(target_os = "linux")]
    {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `cred` and `len` describe a writable `ucred`.
        let status = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut cred).cast(),
                &raw mut len,
            )
        };
        (status == 0).then_some(cred.pid)
    }
    #[cfg(target_os = "macos")]
    {
        let mut pid = 0;
        let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        // SAFETY: `pid` and `len` describe a writable `pid_t`.
        let status = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&raw mut pid).cast(),
                &raw mut len,
            )
        };
        (status == 0).then_some(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = stream;
        None
    }
}

/// The daemon said nothing for `stall`; say so and let the caller
/// compile in-process instead of waiting forever.
fn no_answer(stream: &UnixStream, stall: Duration) -> io::Error {
    if !QUIET_PROBE.load(std::sync::atomic::Ordering::SeqCst) {
        let pid = match peer_pid(stream) {
            Some(pid) => format!("pid {pid}"),
            None => String::from("unknown pid"),
        };
        eprintln!(
            "shibac: the daemon ({pid}) sent nothing for {} s; running without it",
            stall.as_secs()
        );
    }
    io::Error::from(io::ErrorKind::TimedOut)
}

/// Set while a probe runs: its misses are expected, not news.
static QUIET_PROBE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether `stream` has a byte to read within `within`.
fn readable(stream: &UnixStream, within: Duration) -> io::Result<bool> {
    let mut fd = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let millis = within.as_millis().min(i32::MAX as u128) as libc::c_int;
    loop {
        // SAFETY: one `pollfd`, on a descriptor open for the call.
        let ready = unsafe { libc::poll(&raw mut fd, 1, millis) };
        if ready == 0 {
            return Ok(false);
        }
        if ready > 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        // A signal (SIGWINCH on a resize) interrupts `poll`; the daemon is fine.
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Whether the client of `stream` hung up while it waited in the queue.
fn gone(stream: &UnixStream) -> bool {
    peek(stream, libc::MSG_DONTWAIT) == 0
}

/// `recv` of one byte with `MSG_PEEK` and `flags`: 1 for a byte waiting, 0 at
/// end of stream, -1 for none (yet) or an error.
fn peek(stream: &UnixStream, flags: libc::c_int) -> isize {
    let mut byte = 0u8;
    // SAFETY: one writable byte, on a descriptor open for the call.
    unsafe {
        libc::recv(
            stream.as_raw_fd(),
            (&raw mut byte).cast(),
            1,
            libc::MSG_PEEK | flags,
        )
    }
}

pub(crate) fn read_frame(input: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    input.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    let mut payload = vec![0; len];
    input.read_exact(&mut payload)?;
    Ok((head[0], payload))
}

pub(crate) fn write_frame(out: &mut impl Write, tag: u8, payload: &[u8]) -> io::Result<()> {
    let len = u32::try_from(payload.len()).map_err(io::Error::other)?;
    out.write_all(&[tag])?;
    out.write_all(&len.to_le_bytes())?;
    out.write_all(payload)
}

/// The frames that carry `rendered`.
pub(crate) fn write_rendered(out: &mut impl Write, rendered: &Rendered) -> io::Result<()> {
    for (stream, bytes) in &rendered.chunks {
        let tag = match stream {
            Stream::Stdout => b'o',
            Stream::Stderr => b'e',
        };
        write_frame(out, tag, bytes)?;
    }
    write_frame(out, b'x', &[rendered.code])
}

/// This binary: its version, path, size, modification time and inode. A
/// daemon serves only clients that are the binary it was started from.
fn identity() -> Option<String> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let meta = fs::metadata(&exe).ok()?;
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(format!(
        "{} {} {} {} {}",
        env!("CARGO_PKG_VERSION"),
        exe.display(),
        meta.len(),
        mtime.as_nanos(),
        meta.ino()
    ))
}

/// The environment a build reads, so a daemon can tell a client's apart.
fn env_subset() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(key, value)| {
            let key = key.into_string().ok()?;
            // A foreground daemon's own `SHIBA_TIMINGS` go to its stderr.
            let own = key.starts_with("SHIBA_DAEMON")
                || key == "SHIBA_TIMINGS"
                || key == "SHIBA_TARGET_DIR"
                || key == "SHIBA_TIME_PASSES"
                || key == "SHIBA_CLIENT_TIMINGS"
                // The client draws the progress line, not the daemon.
                || key == "SHIBA_PROGRESS"
                || key == "SHIBA_DIAG";
            let kept = (key.starts_with("SHIBA_") && !own) || PASSED.contains(&key.as_str());
            kept.then(|| (key, value.to_string_lossy().into_owned()))
        })
        .collect()
}

fn uid() -> u32 {
    // SAFETY: `getuid` has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// The user on the other end of `stream`.
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `cred` and `len` describe a writable `ucred`.
        let status = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut cred).cast(),
                &raw mut len,
            )
        };
        (status == 0).then_some(cred.uid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut uid = 0;
        let mut gid = 0;
        // SAFETY: both pointers are to writable locals.
        let status = unsafe { libc::getpeereid(stream.as_raw_fd(), &raw mut uid, &raw mut gid) };
        (status == 0).then_some(uid)
    }
}

/// `$XDG_RUNTIME_DIR/shiba`, else `~/.shiba/run`: created `0700` when
/// `create`, and refused unless it is a directory of this user no one else
/// can enter.
fn private_dir(create: bool) -> Result<PathBuf, String> {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()) {
        Some(base) => PathBuf::from(base).join("shiba"),
        None => match std::env::var_os("HOME").filter(|home| !home.is_empty()) {
            Some(home) => PathBuf::from(home).join(".shiba").join("run"),
            None => return Err("neither XDG_RUNTIME_DIR nor HOME is set".into()),
        },
    };
    if create {
        if let Some(parent) = dir.parent() {
            shiba_span::create_dir_all(parent)
                .map_err(|why| format!("{}: {why}", parent.display()))?;
        }
        match DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(why) if why.kind() == io::ErrorKind::AlreadyExists => {}
            Err(why) => return Err(format!("{}: {why}", dir.display())),
        }
    }
    let meta = fs::symlink_metadata(&dir).map_err(|why| format!("{}: {why}", dir.display()))?;
    if !meta.is_dir() || meta.uid() != uid() || meta.mode() & 0o077 != 0 {
        return Err(format!(
            "`{}` must be a directory of this user that only it can open (0700)",
            dir.display()
        ));
    }
    Ok(dir)
}

/// The socket of this user's daemon of this binary (one for every
/// package root). Keyed by the binary's [`identity`], so two binaries in use
/// (an installed one, a worktree's build) each keep theirs, and a
/// rebuild at the same path starts its own instead of queuing on the old one.
pub(crate) fn socket_path(create: bool) -> Result<PathBuf, String> {
    let identity = identity().ok_or("this binary's identity")?;
    socket_of(&identity, create)
}

/// [`socket_path`] of the binary with this `identity`.
fn socket_of(identity: &str, create: bool) -> Result<PathBuf, String> {
    let hash = Sha256::digest(identity.as_bytes());
    let key = shiba_span::hex(&hash[..8]);
    Ok(private_dir(create)?.join(format!("daemon-{key}.sock")))
}

/// The package root a client in `cwd` builds, canonical.
fn root_of(cwd: &Path) -> Option<PathBuf> {
    let root = find_manifest(cwd)?;
    Some(root.canonicalize().unwrap_or(root))
}

/// The process's memory footprint (macOS `phys_footprint`, what
/// Activity Monitor shows; anonymous RSS elsewhere), in bytes.
fn footprint() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: an all-zero `rusage_info_v2` is a valid out-buffer.
        let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a writable `rusage_info_v2`, the flavor's struct.
        let status = unsafe {
            libc::proc_pid_rusage(
                libc::getpid(),
                libc::RUSAGE_INFO_V2,
                (&raw mut info).cast::<libc::rusage_info_t>(),
            )
        };
        (status == 0).then_some(info.ri_phys_footprint)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let status = fs::read_to_string("/proc/self/status").ok()?;
        let kb = status
            .lines()
            .find_map(|line| line.strip_prefix("RssAnon:"))?
            .trim()
            .trim_end_matches("kB")
            .trim()
            .parse::<u64>()
            .ok()?;
        Some(kb << 10)
    }
}

/// The bytes malloc holds for live allocations.
fn in_use() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: an all-zero `malloc_statistics_t` is a valid out-buffer.
        let mut stats: libc::malloc_statistics_t = unsafe { std::mem::zeroed() };
        // SAFETY: a null zone asks for every zone's sum.
        unsafe { libc::malloc_zone_statistics(std::ptr::null_mut(), &raw mut stats) };
        Some(stats.size_in_use as u64)
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: `mallinfo2` has no preconditions.
        let info = unsafe { libc::mallinfo2() };
        Some((info.uordblks + info.hblkhd) as u64)
    }
    #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
    {
        None
    }
}

/// What a daemon keeps for one package root between its requests.
#[derive(Default)]
struct Root {
    resident: Option<Resident>,
    /// The `cfg(test)` build's, kept apart from `check`'s.
    test_resident: Option<Resident>,
    /// `check`'s test pass.
    check_tests: Option<Resident>,
    /// The last build was a `test`'s.
    tested: bool,
    builds: u64,
    /// When it was last served: the least recent is evicted first.
    used: Option<Instant>,
    /// The live bytes its residents hold, summed from malloc's
    /// in-use change across each of its requests.
    live: i64,
}

impl Root {
    fn residents(&mut self) -> impl Iterator<Item = &mut Resident> {
        [
            &mut self.resident,
            &mut self.test_resident,
            &mut self.check_tests,
        ]
        .into_iter()
        .flatten()
    }
}

/// A resident's key: the package root and its target dir (empty: the default),
/// so two output dirs never share state.
type Key = (PathBuf, PathBuf);

/// A daemon's state between requests.
struct State {
    roots: BTreeMap<Key, Root>,
    last: Instant,
    evictions: u64,
}

impl State {
    fn residents(&mut self) -> impl Iterator<Item = &mut Resident> {
        self.roots.values_mut().flat_map(Root::residents)
    }
}

/// Why the daemon drains, and the connections open on it.
#[derive(Default)]
struct Drain {
    why: Option<&'static str>,
    /// When it began; past `Server::drain_limit` the daemon exits.
    since: Option<Instant>,
    open: u64,
}

/// An open connection; the last to close on a draining daemon exits it.
struct Open<'a>(&'a Server);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        let mut drain = lock(&self.0.drain);
        drain.open -= 1;
        if drain.why.is_some() && drain.open == 0 {
            self.0.exit();
        }
    }
}

/// Tickets in arrival order; one request is served at a time.
#[derive(Default)]
struct Queue {
    next: u64,
    serving: u64,
    /// Tickets refused before their turn, skipped when it comes.
    skipped: BTreeSet<u64>,
}

struct Server {
    socket: PathBuf,
    /// The socket's inode: what this daemon may remove.
    inode: u64,
    identity: String,
    env: BTreeMap<String, String>,
    started: Instant,
    idle: Duration,
    /// The footprint over which the least recently used roots go.
    budget: u64,
    state: Mutex<State>,
    queue: Mutex<Queue>,
    turn: Condvar,
    drain: Mutex<Drain>,
    /// Set with `drain.why`; read under `queue` by the waiting tickets.
    stopping: AtomicBool,
    drain_limit: Duration,
}

/// A queue ticket's turn: it ends, waking the next, however the request ends.
struct Turn<'a>(&'a Server, u64);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut guard = lock(&self.0.queue);
        let queue = &mut *guard;
        if queue.serving == self.1 {
            queue.serving += 1;
            while queue.skipped.remove(&queue.serving) {
                queue.serving += 1;
            }
        } else {
            queue.skipped.insert(self.1);
        }
        self.0.turn.notify_all();
    }
}

/// Wait until `ticket` is served (`true`), or the daemon stops or the client
/// hangs up (`false`).
/// re-sends `w` every `beat` while queued, however often `turn` wakes.
fn await_turn(
    queue: &Mutex<Queue>,
    turn: &Condvar,
    stopping: &AtomicBool,
    ticket: u64,
    out: &mut impl Write,
    beat: Duration,
) -> bool {
    let mut last = Instant::now();
    let mut guard = lock(queue);
    loop {
        if stopping.load(Ordering::SeqCst) {
            return false;
        }
        if guard.serving == ticket {
            return true;
        }
        let left = beat.saturating_sub(last.elapsed());
        if left.is_zero() {
            let said = (ticket - guard.serving).to_string();
            drop(guard);
            // A client that hung up leaves the queue.
            if write_frame(out, b'w', said.as_bytes())
                .and_then(|()| out.flush())
                .is_err()
            {
                return false;
            }
            last = Instant::now();
            guard = lock(queue);
            continue;
        }
        guard = turn
            .wait_timeout(guard, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[allow(clippy::result_large_err)]
fn serve() -> Result<(), Report> {
    let own = identity().ok_or_else(|| Report::internal("this binary's identity"))?;
    let socket = socket_of(&own, true).map_err(Report::internal)?;
    // One daemon per user: the lock is held until the process exits.
    let lock = socket.with_extension("lock");
    let _lock =
        lock_file(&lock).map_err(|why| Report::usage(format!("a daemon already runs ({why})")))?;
    if let Some(dir) = socket.parent() {
        sweep_locks(dir, &lock);
    }
    // Before anything is served: off Linux, an upgrade later leaves only the new
    // binary to find. One that came just now may have been opened instead.
    shiba_driver::know_compiler();
    if identity().as_ref() != Some(&own) {
        return Err(Report::internal("this binary was replaced"));
    }
    match fs::symlink_metadata(&socket) {
        Ok(meta) if meta.file_type().is_socket() && meta.uid() == uid() => {
            fs::remove_file(&socket).map_err(|why| Report::internal(why.to_string()))?;
        }
        Ok(_) => {
            return Err(Report::internal(format!(
                "`{}` is in the way",
                socket.display()
            )))
        }
        Err(_) => {}
    }
    let listener = UnixListener::bind(&socket)
        .map_err(|why| Report::internal(format!("{}: {why}", socket.display())))?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))
        .map_err(|why| Report::internal(why.to_string()))?;
    let inode = fs::symlink_metadata(&socket)
        .map_err(|why| Report::internal(why.to_string()))?
        .ino();
    let idle = std::env::var("SHIBA_DAEMON_IDLE")
        .ok()
        .and_then(|secs| secs.parse().ok())
        .map_or(IDLE, Duration::from_secs_f64);
    let budget = std::env::var("SHIBA_DAEMON_MAX_MB")
        .ok()
        .and_then(|mb| mb.trim().parse::<u64>().ok())
        .unwrap_or(MAX_MB)
        << 20;
    let server = Arc::new(Server {
        socket,
        inode,
        identity: own,
        env: env_subset(),
        started: Instant::now(),
        idle,
        budget,
        state: Mutex::new(State {
            roots: BTreeMap::new(),
            last: Instant::now(),
            evictions: 0,
        }),
        queue: Mutex::default(),
        turn: Condvar::new(),
        drain: Mutex::default(),
        stopping: AtomicBool::new(false),
        drain_limit: std::env::var("SHIBA_DAEMON_DRAIN_S")
            .ok()
            .and_then(|secs| secs.trim().parse().ok())
            .map_or(DRAIN_LIMIT, Duration::from_secs_f64),
    });
    let watched = Arc::clone(&server);
    std::thread::spawn(move || watched.watch());
    for stream in listener.incoming().flatten() {
        // Counted before its thread runs, so a drain cannot end first.
        self::lock(&server.drain).open += 1;
        let served = Arc::clone(&server);
        // A build runs on this thread, with the main thread's stack.
        let spawned = std::thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || {
                let _open = Open(&served);
                served.handle(stream);
            });
        if spawned.is_err() {
            drop(Open(&server));
        }
    }
    Ok(())
}

/// Open and lock `path`, failing if another process holds it.
fn lock_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path)?;
    // SAFETY: `file` is an open descriptor for the call's duration.
    let status = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    // A sweep may have unlinked it between our open and our lock.
    if fs::metadata(path)?.ino() != file.metadata()?.ino() {
        return Err(io::Error::other("the lock file was removed"));
    }
    Ok(file)
}

/// Remove the `daemon-*.lock` (and older `<hash>.lock`)
/// files of daemons gone (each build of the compiler leaves one): those whose
/// lock is free and whose socket is dead.
fn sweep_locks(dir: &Path, own: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(stem) = name.strip_suffix(".lock") else {
            continue;
        };
        let old = stem.len() == 16 && stem.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !(old || stem.starts_with("daemon-")) || path == own {
            continue;
        }
        if UnixStream::connect(path.with_extension("sock")).is_ok() {
            continue;
        }
        // Removed while we hold it: one held elsewhere fails `lock_file`.
        if let Ok(_held) = lock_file(&path) {
            let _ = fs::remove_file(&path);
        }
    }
}

impl Server {
    fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Drain when the binary on disk is no longer this one (the
    /// running and queued requests finish first); exit when idle.
    fn watch(&self) {
        let tick = (self.idle / 4).clamp(Duration::from_millis(50), Duration::from_secs(1));
        loop {
            std::thread::sleep(tick);
            if lock(&self.drain)
                .since
                .is_some_and(|since| since.elapsed() >= self.drain_limit)
            {
                self.abandon();
            }
            if identity().as_ref() == Some(&self.identity) {
                // Idle only with nothing open, decided and
                // exited under the lock the accept loop counts under; never a
                // drain, which would end a client's ping-then-run exchange.
                let drain = lock(&self.drain);
                let idle = (self.state.try_lock())
                    .is_ok_and(|state| state.last.elapsed() >= self.idle)
                    && self.pending() == 0;
                if idle && drain.open == 0 {
                    self.exit();
                }
            } else {
                self.drain(STALE);
            }
        }
    }

    /// Exit once no connection is open, now if none is; until then
    /// every request is served as before.
    /// The queued and arriving requests are refused, and the running
    /// one has `drain_limit` to end.
    fn drain(&self, why: &'static str) {
        let mut drain = lock(&self.drain);
        drain.why.get_or_insert(why);
        drain.since.get_or_insert_with(Instant::now);
        self.stopping.store(true, Ordering::SeqCst);
        if drain.open == 0 {
            self.exit();
        }
        drop(drain);
        // Under `queue`, so no waiting ticket misses the wake-up.
        let _queue = lock(&self.queue);
        self.turn.notify_all();
    }

    /// Requests running or queued.
    fn pending(&self) -> u64 {
        let queue = lock(&self.queue);
        queue.next - queue.serving - queue.skipped.len() as u64
    }

    /// Remove the socket if it is still this daemon's.
    fn unlink(&self) {
        if fs::symlink_metadata(&self.socket).is_ok_and(|meta| meta.ino() == self.inode) {
            let _ = fs::remove_file(&self.socket);
        }
    }

    /// Remove the socket if it is still this daemon's, and exit.
    fn exit(&self) -> ! {
        self.unlink();
        std::process::exit(0)
    }

    /// The drain outlived `drain_limit`: exit with the request still
    /// running, killing the tests it started (they share our process group).
    /// A foreground `daemon run` shares its shell's group and kills none; only
    /// the fork servers' parent-death check takes their tests down.
    fn abandon(&self) -> ! {
        self.unlink();
        // SAFETY: plain syscalls; the group is this daemon's own.
        unsafe {
            if libc::getpgrp() == libc::getpid() {
                libc::kill(0, libc::SIGKILL);
            }
        }
        std::process::exit(0)
    }

    /// Answer one connection: `ping` and `stop` at once, `status` and `run`
    /// in their turn (`status` at once while draining).
    fn handle(&self, stream: UnixStream) {
        if peer_uid(&stream) != Some(uid()) {
            return;
        }
        let mut start = Instant::now();
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let mut line = String::new();
        let read = BufReader::new((&stream).take(MAX_REQUEST)).read_line(&mut line);
        let request: Value = match read.map(|_| serde_json::from_str(&line)) {
            Ok(Ok(request)) => request,
            _ => Value::Null,
        };
        let _ = stream.set_read_timeout(None);
        tick("SHIBA_TIMINGS", "request", &mut start);
        let root = request["root"].as_str().map(PathBuf::from);
        let mut out = BufWriter::new(&stream);
        let op = match request["protocol"].as_u64() {
            Some(PROTOCOL) => request["op"].as_str(),
            _ => None,
        };
        let reply = |out: &mut BufWriter<&UnixStream>, info: Value| {
            let _ = write_frame(out, b'j', info.to_string().as_bytes()).and_then(|()| out.flush());
        };
        match op {
            // A build's client probes for 20 ms, so a ping never waits for
            // the build in progress: it reads the state only when it is free.
            Some("ping") => {
                let info = match self.state.try_lock() {
                    Ok(mut state) => {
                        state.last = Instant::now();
                        self.info(&mut state, root.as_deref(), false)
                    }
                    Err(_) => self.busy(),
                };
                reply(&mut out, info);
            }
            Some("stop") => {
                let info = match self.state.try_lock() {
                    Ok(mut state) => self.info(&mut state, root.as_deref(), false),
                    Err(_) => self.busy(),
                };
                reply(&mut out, info);
                // What runs, what is queued and what arrives finish
                // first; the last connection to close exits.
                self.drain("stopped");
            }
            // While draining, a build in progress gets the `ping`
            // answer, so a status shows the drain while the build runs.
            Some("status") => {
                let state = if lock(&self.drain).why.is_some() {
                    self.state.try_lock().ok()
                } else {
                    Some(self.lock())
                };
                let info = match state {
                    Some(mut state) => {
                        state.last = Instant::now();
                        self.info(&mut state, root.as_deref(), true)
                    }
                    None => self.busy(),
                };
                reply(&mut out, info);
            }
            Some("run") => {
                drop(out);
                self.run(&request, stream, start);
            }
            _ => {
                let _ = write_frame(&mut out, b'r', b"unknown request").and_then(|()| out.flush());
            }
        }
    }

    /// A `run` request: refused at once when the daemon cannot serve it,
    /// else queued and served in its turn.
    fn run(&self, request: &Value, stream: UnixStream, mut start: Instant) {
        // A client that stops reading (suspended) must not hold every
        // root's queue; its frames are dropped after this long.
        let _ = stream.set_write_timeout(Some(WRITE));
        let mut out = BufWriter::new(&stream);
        if let Err(why) = self.servable(request) {
            let _ = write_frame(&mut out, b'r', why.as_bytes()).and_then(|()| out.flush());
            if why == STALE {
                self.drain(STALE);
            }
            return;
        }
        let refuse = |out: &mut BufWriter<&UnixStream>| {
            let _ = write_frame(out, b'r', STOPPING.as_bytes()).and_then(|()| out.flush());
        };
        if self.stopping.load(Ordering::SeqCst) {
            refuse(&mut out);
            return;
        }
        let ticket = {
            let mut queue = lock(&self.queue);
            queue.next += 1;
            queue.next - 1
        };
        let _turn = Turn(self, ticket);
        let ahead = ticket - lock(&self.queue).serving;
        if ahead > 0 {
            let said = ahead.to_string();
            let _ = write_frame(&mut out, b'w', said.as_bytes()).and_then(|()| out.flush());
        }
        // A drain refuses every request not yet running.
        if !await_turn(
            &self.queue,
            &self.turn,
            &self.stopping,
            ticket,
            &mut out,
            HEARTBEAT,
        ) {
            refuse(&mut out);
            return;
        }
        if gone(&stream) {
            return;
        }
        // Always: the work may say nothing for longer than the client's STALL.
        let _ = write_frame(&mut out, b's', b"").and_then(|()| out.flush());
        tick("SHIBA_TIMINGS", "queue", &mut start);
        let mut state = self.lock();
        state.last = Instant::now();
        let before = in_use();
        let cwd = request["cwd"].as_str().map(PathBuf::from);
        let root = cwd.as_deref().and_then(root_of);
        let asked = request["root"].as_str().map(PathBuf::from);
        let key: Option<Key> = root.clone().map(|root| {
            let dir = request["target_dir"].as_str().map(PathBuf::from);
            (root, dir.unwrap_or_default())
        });
        let served = match (&root, asked) {
            (None, _) => Err("no package".to_string()),
            (Some(root), Some(asked)) if asked.canonicalize().ok().as_ref() != Some(root) => {
                Err("another package".to_string())
            }
            (Some(root), _) => {
                let entry = state.roots.entry(key.clone().expect("a root")).or_default();
                self.progressed(request, &stream, entry, root)
            }
        };
        let mut graves = Vec::new();
        let written = match served {
            Ok(rendered) => {
                if let Some(entry) = key.as_ref().and_then(|key| state.roots.get_mut(key)) {
                    entry.used = Some(Instant::now());
                    for resident in entry.residents() {
                        graves.extend(resident.take_graves());
                    }
                }
                write_rendered(&mut out, &rendered)
            }
            Err(why) => write_frame(&mut out, b'r', why.as_bytes()),
        };
        let _ = written.and_then(|()| out.flush());
        tick("SHIBA_TIMINGS", "reply", &mut start);
        drop(out);
        drop(stream);
        // The build's manifest and replay writes, after the reply and
        // before the next request or the exit.
        for resident in state.residents() {
            resident.flush_tail();
        }
        tick("SHIBA_TIMINGS", "tail", &mut start);
        // The build's memory is freed after the reply, but before the next
        // build may start (a thread let two builds' peaks overlap), and
        // each resident then takes back what the build returned. Dropping a
        // build and settling both bury more, so this loops.
        while !graves.is_empty() {
            drop(graves);
            for resident in state.residents() {
                resident.settle();
            }
            graves = (state.residents())
                .flat_map(|resident| resident.take_graves())
                .collect();
        }
        tick("SHIBA_TIMINGS", "graves", &mut start);
        if let (Some(key), Some(before), Some(after)) = (&key, before, in_use()) {
            if let Some(entry) = state.roots.get_mut(key) {
                entry.live += after as i64 - before as i64;
            }
        }
        if let Some(key) = &key {
            self.evict(&mut state, key);
        }
        tick("SHIBA_TIMINGS", "evict", &mut start);
        state.last = Instant::now();
    }

    /// Why a request is refused before it is queued: another compiler,
    /// another environment.
    fn servable(&self, request: &Value) -> Result<(), String> {
        if request["compiler"].as_str() != Some(self.identity.as_str()) {
            return Err(STALE.into());
        }
        let env: Option<BTreeMap<String, String>> = request["env"].as_object().map(|env| {
            env.iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_string())))
                .collect()
        });
        if env.as_ref() != Some(&self.env) {
            return Err("the client's environment differs from the daemon's".into());
        }
        Ok(())
    }

    /// Drop the least recently used roots, never `keep`, while the
    /// footprint is over the budget; each is taken to free what it held.
    fn evict(&self, state: &mut State, keep: &Key) {
        let Some(mut footprint) = footprint() else {
            return;
        };
        while footprint > self.budget {
            let oldest = (state.roots.iter())
                .filter(|(path, _)| *path != keep)
                .min_by_key(|(_, root)| root.used)
                .map(|(path, _)| path.clone());
            let Some(path) = oldest else {
                break;
            };
            let Some(root) = state.roots.remove(&path) else {
                break;
            };
            footprint = footprint.saturating_sub(u64::try_from(root.live).unwrap_or(0));
            drop(root);
            state.evictions += 1;
        }
    }

    /// The `ping` answer while a build holds the state.
    fn busy(&self) -> Value {
        json!({
            "running": true,
            "busy": true,
            "pid": std::process::id(),
            "socket": self.socket.display().to_string(),
            "compiler": self.identity,
            "uptime_ms": self.started.elapsed().as_millis() as u64,
            "idle_timeout_s": self.idle.as_secs_f64(),
            "budget_bytes": self.budget,
            "footprint_bytes": footprint(),
            "draining": lock(&self.drain).why,
            "pending": self.pending(),
            "held": Value::Null,
        })
    }

    /// The answer to `ping`/`stop`/`status` from a client in `root`; `held`
    /// also walks every cached AST, which is 3.8 M nodes on a large package,
    /// so only a `status` — a human asking — pays for it, never the ping a
    /// build's client makes.
    fn info(&self, state: &mut State, root: Option<&Path>, held: bool) -> Value {
        let root = root.map(|root| root.canonicalize().unwrap_or_else(|_| root.to_path_buf()));
        let here = root.as_ref().and_then(|root| {
            (state.roots.iter())
                .filter(|(key, _)| &key.0 == root)
                .max_by_key(|(_, root)| root.used)
                .map(|(_, root)| root)
        });
        let last = here.and_then(|here| {
            if here.tested {
                here.test_resident.as_ref()
            } else {
                here.resident.as_ref()
            }
        });
        let stats = last.map(Resident::stats).unwrap_or_default();
        // What each resident holds, so the daemon's memory can be
        // explained by its caches instead of guessed at.
        let holding = if held {
            json!({
                "plain": held_json(here.and_then(|here| here.resident.as_ref())),
                "test": held_json(here.and_then(|here| here.test_resident.as_ref())),
                "check": held_json(here.and_then(|here| here.check_tests.as_ref())),
            })
        } else {
            Value::Null
        };
        let roots: Vec<Value> = (state.roots.iter())
            .map(|(path, root)| {
                json!({
                    "root": path.0.display().to_string(),
                    "target_dir": (!path.1.as_os_str().is_empty()).then(|| path.1.display().to_string()),
                    "builds": root.builds,
                    "live_bytes": u64::try_from(root.live).unwrap_or(0),
                    "idle_s": root.used.map_or(0.0, |used| used.elapsed().as_secs_f64()),
                })
            })
            .collect();
        json!({
            "running": true,
            "pid": std::process::id(),
            "root": root.map(|root| root.display().to_string()),
            "socket": self.socket.display().to_string(),
            "compiler": self.identity,
            "builds": here.map_or(0, |here| here.builds),
            "all_builds": state.roots.values().map(|root| root.builds).sum::<u64>(),
            "roots": roots,
            "evictions": state.evictions,
            "footprint_bytes": footprint(),
            "in_use_bytes": in_use(),
            "budget_bytes": self.budget,
            "draining": lock(&self.drain).why,
            "pending": self.pending(),
            "uptime_ms": self.started.elapsed().as_millis() as u64,
            "idle_timeout_s": self.idle.as_secs_f64(),
            "held": holding,
            "last": {
                "files": stats.files,
                "read": stats.read,
                "parsed": stats.parsed,
                "manifest_reused": stats.manifest_reused,
                "resolve_reused": stats.resolve_reused,
                "bodies_lowered": stats.bodies_lowered,
                "global_reused": stats.global_reused,
                "includes_hashed": stats.includes_hashed,
                "discovery_reused": stats.discovery_reused,
                "expansions_reused": stats.expansions_reused,
                "expansions_made": stats.expansions_made,
            },
        })
    }

    /// [`Server::build`], sending its progress as `p` frames when the
    /// client asked for them.
    fn progressed(
        &self,
        request: &Value,
        stream: &UnixStream,
        state: &mut Root,
        root: &Path,
    ) -> Result<Rendered, String> {
        let check = match request["progress"].as_str() {
            Some("check") => Some(true),
            Some("build") => Some(false),
            _ => None,
        };
        if let (Some(check), Ok(mut to)) = (check, stream.try_clone()) {
            shiba_diag::progress::begin_remote(
                check,
                Box::new(move |bytes| {
                    let _ = write_frame(&mut to, b'p', bytes);
                }),
            );
        }
        let built = self.build(request, state, root);
        shiba_diag::progress::end();
        built
    }

    /// Run a `build` or `check` request, or say why not.
    fn build(&self, request: &Value, state: &mut Root, root: &Path) -> Result<Rendered, String> {
        self.servable(request)?;
        let argv: Option<Vec<&str>> = request["argv"]
            .as_array()
            .and_then(|argv| argv.iter().map(Value::as_str).collect());
        let cwd = request["cwd"].as_str().map(PathBuf::from);
        let (Some(argv), Some(cwd)) = (argv, cwd) else {
            return Err("a malformed request".into());
        };
        let cli = Cli::try_parse_from(std::iter::once("shibac").chain(argv))
            .map_err(|_| "a command line clap rejects".to_string())?;
        let Cli {
            mut globals,
            command,
        } = cli;
        if !served(&command, &globals) {
            return Err("a command the daemon does not serve".into());
        }
        // A script file outside any package is checked on its own.
        if let Command::Check {
            file: Some(file), ..
        } = &command
        {
            if crate::cli::script_file(&cwd.join(file)).is_some() {
                return Err("a script file".into());
            }
        }
        // Paths render relative to the process's directory, which is
        // the client's while its request is the one being served.
        std::env::set_current_dir(&cwd).map_err(|why| format!("{}: {why}", cwd.display()))?;
        let found = find_manifest(&cwd).ok_or("no package")?;
        if found.canonicalize().ok().as_deref() != Some(root) {
            return Err("another package".into());
        }
        let root = found;
        globals.stdout_tty = request["stdout_tty"].as_bool();
        globals.diag_env = request["diag"].as_str().map(String::from);
        // The client's effective dir (flag, env, resolved); never the daemon's own env.
        globals.target_dir = request["target_dir"].as_str().map(PathBuf::from);
        // `check` reports what is under `--only` (or the file), past the
        // whole package's errors, as `cli::check_package` does.
        let limit = globals.error_limit;
        if matches!(command, Command::Check { .. }) {
            globals.error_limit = 0;
        }
        let vars: Option<BTreeMap<String, String>> =
            request["child_env"].as_object().and_then(|vars| {
                (vars.iter())
                    .map(|(key, value)| Some((key.clone(), value.as_str()?.to_string())))
                    .collect()
            });
        let vars = vars.ok_or("a malformed request")?;
        shiba_resolve::include::set_env(vars.clone());
        let mut start = Instant::now();
        let ctx = match Context::load_at(globals.clone(), root.clone()) {
            Ok(ctx) => ctx,
            Err(report) => {
                let report =
                    crate::cli::apply_accepted(report, &globals, name(&command), Some(&root));
                return Ok(report.render(name(&command), &globals));
            }
        };
        tick("SHIBA_TIMINGS", "load_at", &mut start);
        // The client waits by itself, and says so.
        let emit = if matches!(command, Command::Check { .. }) {
            shiba_driver::Emit::Check
        } else {
            shiba_driver::Emit::Exe
        };
        if ctx.builds_alone(emit) && crate::target_lock::busy(&ctx.out_dir) {
            return Err("another build in the same directory".into());
        }
        let test = matches!(command, Command::Test { .. });
        let client_cwd = cwd.clone();
        let mut ctx = ctx;
        if test {
            let vars = vars.into_iter().collect();
            ctx.child = Some(crate::context::ChildEnv { cwd, vars });
        }
        let kept = if test {
            &mut state.test_resident
        } else {
            &mut state.resident
        };
        let mut resident = kept.take().unwrap_or_default();
        resident.defer_tail(true);
        *ctx.resident.borrow_mut() = Some(resident);
        if matches!(command, Command::Check { .. }) {
            let mut resident = state.check_tests.take().unwrap_or_default();
            resident.defer_tail(true);
            *ctx.check_tests.borrow_mut() = Some(resident);
        }
        let report = catch_unwind(AssertUnwindSafe(|| match &command {
            Command::Build {
                lib_type,
                bin,
                sizes,
            } => commands::build(&ctx, lib_type.as_deref(), bin.as_deref(), *sizes),
            Command::Test {
                filter,
                changed,
                reaches,
                exact,
                show_output,
                ignored,
                include_ignored,
            } => {
                let options = crate::harness::Options {
                    reaches: reaches.as_deref(),
                    exact: *exact,
                    show_output: *show_output,
                    ignored: crate::harness::Ignored::of(*ignored, *include_ignored),
                };
                crate::harness::run(&ctx, filter, crate::harness::Mode::Test, *changed, options)
            }
            Command::Check {
                no_tests,
                file,
                only,
                ..
            } => {
                // A file or `--only` prefix that names no source file of the
                // package is a usage error, not a clean check of nothing.
                let cwd_now = std::env::current_dir().unwrap_or_else(|_| ctx.root.clone());
                let file =
                    (file.as_ref()).map(|file| commands::unlinked(file, &ctx.root, &cwd_now));
                let prefix = (only.clone())
                    .or_else(|| file.as_ref().map(|file| file.display().to_string()))
                    .unwrap_or_default();
                if let Some(report) =
                    commands::missing_check_source(&ctx, file.as_deref(), only.as_deref(), &cwd_now)
                {
                    return report;
                }
                // A filtered run prints only part of the package, so it
                // leaves no replay state. `cli::check_package` does the same
                // for the in-process path.
                ctx.filtered.set(!prefix.is_empty());
                let report = commands::check_with(&ctx, !*no_tests);
                commands::only_under(report, &prefix, limit, Some(&client_cwd))
            }
            _ => commands::check(&ctx),
        }))
        .map_err(|_| "the compiler panicked".to_string())?;
        tick("SHIBA_TIMINGS", "command", &mut start);
        let report = crate::cli::applied(report, &globals, name(&command), Some(&root));
        let rendered = report.render(name(&command), &globals);
        tick("SHIBA_TIMINGS", "render", &mut start);
        state.builds += 1;
        state.tested = test;
        let kept = if test {
            &mut state.test_resident
        } else {
            &mut state.resident
        };
        *kept = ctx.resident.borrow_mut().take();
        if let Some(resident) = ctx.check_tests.borrow_mut().take() {
            state.check_tests = Some(resident);
        }
        if let Some(resident) = kept {
            resident.bury(report);
            resident.bury(ctx);
        }
        Ok(rendered)
    }
}

/// The refusal that also drains the daemon: the client is another binary.
const STALE: &str = "the compiler binary changed";
/// The refusal of a request a draining daemon has not started.
const STOPPING: &str = "the daemon is stopping";

fn name(command: &Command) -> &'static str {
    match command {
        Command::Build { .. } => "build",
        Command::Test { .. } => "test",
        _ => "check",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn frames_round_trip() {
        let rendered = Rendered {
            chunks: vec![
                (Stream::Stderr, b"warning\n".to_vec()),
                (Stream::Stdout, vec![0, 255, b'\n']),
                (Stream::Stdout, Vec::new()),
            ],
            code: 1,
        };
        let mut bytes = Vec::new();
        write_rendered(&mut bytes, &rendered).unwrap();
        let mut input = bytes.as_slice();
        let mut back = Rendered::default();
        loop {
            let (tag, payload) = read_frame(&mut input).unwrap();
            match tag {
                b'o' => back.chunks.push((Stream::Stdout, payload)),
                b'e' => back.chunks.push((Stream::Stderr, payload)),
                b'x' => {
                    back.code = payload[0];
                    break;
                }
                other => panic!("tag {other}"),
            }
        }
        assert_eq!(back, rendered);
        assert!(input.is_empty());
    }

    #[test]
    fn truncated_and_oversized_frames_fail() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, b'o', b"hello").unwrap();
        bytes.pop();
        assert!(read_frame(&mut bytes.as_slice()).is_err());
        let mut huge = vec![b'o'];
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_frame(&mut huge.as_slice()).is_err());
    }

    #[test]
    fn only_build_check_and_test_are_served() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(std::iter::once("shibac").chain(args.iter().copied())).unwrap()
        };
        for (args, expected) in [
            (&["build"][..], true),
            (&["--json", "check"][..], true),
            (&["build", "--lib-type", "cdylib"][..], true),
            (&["run"][..], false),
            (&["test", "--changed"][..], true),
            (&["bench"][..], false),
            (&["--sanitize", "build"][..], false),
            (&["--std-path", "std", "check"][..], false),
            (&["--std-path", "/abs/std", "check"][..], true),
        ] {
            let cli = parse(args);
            assert_eq!(served(&cli.command, &cli.globals), expected, "{args:?}");
        }
    }

    /// A daemon that accepts and never answers must not hang the client. The read
    /// timeout is the whole fix — without it `read_frame` blocked forever.
    #[test]
    fn a_silent_daemon_times_out_instead_of_hanging() {
        let dir = std::env::temp_dir().join(format!("shibac-stall-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sock");
        let listener = UnixListener::bind(&path).unwrap();
        // Accept and then say nothing at all.
        let (done, answered) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = answered.recv_timeout(Duration::from_secs(10));
            drop(stream);
        });
        let started = Instant::now();
        let stream = UnixStream::connect(&path).unwrap();
        // 100 ms is the stall under test; the fake daemon holds on for 10 s.
        let answer = exchange_on_with_stall(
            stream,
            &json!({"argv": ["check"]}),
            Duration::from_millis(100),
            false,
        );
        assert!(answer.is_err(), "a silent daemon must answer with an error");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the client waited {:?}, which is not the stall it was given",
            started.elapsed()
        );
        drop(done);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    /// The queue NOTICE is not the answer. A daemon that says "3 ahead of
    /// you" and then never serves the queue is exactly the hang this fixes, so
    /// the stall must still cover the wait after the notice.
    #[test]
    fn a_queue_notice_does_not_end_the_stall() {
        let dir = std::env::temp_dir().join(format!("shibac-queued-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (done, answered) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // "3 ahead in its queue", then silence: a draining daemon.
            write_frame(&mut stream, b'w', b"3").unwrap();
            let _ = answered.recv_timeout(Duration::from_secs(10));
            drop(stream);
        });
        let started = Instant::now();
        let stream = UnixStream::connect(&path).unwrap();
        let answer = exchange_on_with_stall(
            stream,
            &json!({"argv": ["check"]}),
            Duration::from_millis(100),
            false,
        );
        assert!(
            answer.is_err(),
            "a daemon that only says 'queued' must not be waited on forever"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the client waited {:?}: the queue notice ended the stall",
            started.elapsed()
        );
        drop(done);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    /// A daemon that keeps re-sending `w` past the stall is waited on.
    #[test]
    fn a_heartbeating_queue_outlasts_the_stall() {
        let dir = std::env::temp_dir().join(format!("shibac-beat-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // 400 ms queued, a `w` every 60 ms, then served.
            for _ in 0..7 {
                write_frame(&mut stream, b'w', b"1").unwrap();
                std::thread::sleep(Duration::from_millis(60));
            }
            write_frame(&mut stream, b's', b"").unwrap();
            write_frame(&mut stream, b'x', &[0]).unwrap();
        });
        let stream = UnixStream::connect(&path).unwrap();
        let answer = exchange_on_with_stall(
            stream,
            &json!({"argv": ["check"]}),
            Duration::from_millis(300),
            false,
        );
        assert!(
            matches!(answer, Ok(Reply::Done(_))),
            "a heartbeating queue must not trip the stall"
        );
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    /// Wakeups more often than the beat (short builds ahead) must not
    /// starve the heartbeat.
    #[test]
    fn a_queued_ticket_beats_through_frequent_wakeups() {
        let queue = Arc::new(Mutex::new(Queue {
            next: 30,
            serving: 0,
            skipped: BTreeSet::new(),
        }));
        let turn = Arc::new(Condvar::new());
        let stopping = AtomicBool::new(false);
        let (q, t) = (Arc::clone(&queue), Arc::clone(&turn));
        // 25 builds of 20 ms ahead, each waking every waiter.
        let ahead = std::thread::spawn(move || {
            for _ in 0..25 {
                std::thread::sleep(Duration::from_millis(20));
                lock(&q).serving += 1;
                t.notify_all();
            }
        });
        let mut out = Vec::new();
        let served = await_turn(
            &queue,
            &turn,
            &stopping,
            25,
            &mut out,
            Duration::from_millis(100),
        );
        ahead.join().unwrap();
        assert!(served);
        let mut input = &out[..];
        let mut beats = 0;
        while !input.is_empty() {
            assert_eq!(read_frame(&mut input).unwrap().0, b'w');
            beats += 1;
        }
        // 500 ms queued at a 100 ms beat.
        assert!(beats >= 3, "{beats} heartbeats in 500 ms");
    }

    /// A queued client that hung up leaves the queue at the next beat.
    #[test]
    fn a_closed_queued_client_leaves_the_queue() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        let queue = Arc::new(Mutex::new(Queue {
            next: 2,
            serving: 0,
            skipped: BTreeSet::new(),
        }));
        let turn = Arc::new(Condvar::new());
        let (q, t) = (Arc::clone(&queue), Arc::clone(&turn));
        let ahead = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            lock(&q).serving = 1;
            t.notify_all();
        });
        let stopping = AtomicBool::new(false);
        let beat = Duration::from_millis(20);
        let served = await_turn(&queue, &turn, &stopping, 1, &mut Closed, beat);
        ahead.join().unwrap();
        assert!(!served);
    }

    /// A daemon that ANSWERS and then works for a long time is not killed. A `test`
    /// sends nothing while it runs, so the deadline must cover only the first frame.
    #[test]
    fn a_daemon_that_answers_then_works_is_not_killed() {
        let dir = std::env::temp_dir().join(format!("shibac-work-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // One frame at once, then a long silence, then the exit frame.
            write_frame(&mut stream, b'p', b"{}").unwrap();
            std::thread::sleep(Duration::from_millis(400));
            write_frame(&mut stream, b'x', &[0]).unwrap();
        });
        let stream = UnixStream::connect(&path).unwrap();
        let answer = exchange_on_with_stall(
            stream,
            &json!({"argv": ["check"]}),
            Duration::from_millis(100),
            false,
        );
        let reply = answer.expect("a daemon that answered must not be given up on");
        assert!(
            matches!(reply, Reply::Done(_)),
            "the exit frame is the answer"
        );
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn env_subset_skips_the_daemon_own_variables() {
        let env = env_subset();
        assert!(env.keys().all(|key| !key.starts_with("SHIBA_DAEMON")));
    }
}
