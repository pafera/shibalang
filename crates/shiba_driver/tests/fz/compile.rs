//! Compile and run helpers shared by the fuzzers.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use shiba_driver::{Emit, Options, PackageSource, Session, StdCache};

pub enum Outcome {
    /// Compiled; the output path when the mode produces one.
    Ok(Option<PathBuf>),
    /// Rejected with diagnostics.
    Rejected(String),
    /// The compiler panicked.
    Panic(String),
    /// The compiler took too long.
    Timeout,
}

/// Compile `src` as a package in `dir` in a thread with the CLI's 256 MiB stack.
pub fn compile(src: &str, emit: Emit, dir: &Path) -> Outcome {
    let src_dir = dir.join("src");
    fs::create_dir_all(&src_dir).expect("create src");
    fs::write(src_dir.join("main.shiba"), src).expect("write the program");
    let dir = dir.to_path_buf();
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            let mut package = PackageSource::load("fuzz", &dir).expect("load the package");
            let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
            package.add_dependency("std", &std_path).expect("load std");
            let mut session = Session::new(Options {
                root: dir.clone(),
                out_dir: dir.join("out"),
                emit,
                ..Options::default()
            });
            session.share_std(StdCache::global());
            let result = match session.compile_package(&package) {
                Ok(artifacts) => Outcome::Ok(artifacts.output),
                Err(why) => Outcome::Rejected(format!("{why}\n{}", session.render_diagnostics())),
            };
            let _ = tx.send(result);
        })
        .expect("spawn");
    match rx.recv_timeout(Duration::from_mins(2)) {
        Ok(outcome) => {
            let _ = handle.join();
            outcome
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            let why = match handle.join() {
                Err(payload) => payload
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| {
                        payload
                            .downcast_ref::<&str>()
                            .map(std::string::ToString::to_string)
                    })
                    .unwrap_or_default(),
                Ok(()) => String::new(),
            };
            Outcome::Panic(why)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => Outcome::Timeout,
    }
}

pub struct Ran {
    pub stdout: String,
    pub stderr: String,
    /// `Err(signal)` when killed by a signal; `Err(-1)` on timeout.
    pub exit: Result<i32, i32>,
}

/// Run a binary with a time limit.
pub fn run(exe: &Path) -> Ran {
    let mut child = Command::new(exe)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run the program");
    let start = Instant::now();
    let mut timed_out = false;
    loop {
        if child.try_wait().expect("wait").is_some() {
            break;
        }
        if start.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let output = child.wait_with_output().expect("collect output");
    let exit = if timed_out {
        Err(-1)
    } else {
        crate::ended(&output.status)
    };
    Ran {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        exit,
    }
}

/// The base seed and iteration count from the environment.
pub fn config(default_iters: u64) -> (u64, u64) {
    let get = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
    (
        get("SHIBA_FUZZ_SEED").unwrap_or(1),
        get("SHIBA_FUZZ_ITERS").unwrap_or(default_iters),
    )
}

/// Save a failing case under `$SHIBA_FUZZ_OUT` when it is set.
pub fn save(name: &str, text: &str) {
    if let Some(dir) = std::env::var_os("SHIBA_FUZZ_OUT") {
        let dir = PathBuf::from(dir);
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(dir.join(name), text);
    }
}
