//! Compiling an answer and running the program, per language.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use crate::model::tail;
use crate::task::{Lang, Needs, Task};
use crate::{run_with_timeout, Finished};

/// The compilers, as given on the command line.
#[derive(Debug, Clone)]
pub struct Toolchain {
    pub shibac: PathBuf,
    pub rustc: PathBuf,
    /// Bounds each compile and each program run.
    pub timeout: Duration,
    pub sandbox: Sandbox,
    /// Run programs with [`Sandbox::None`].
    pub allow_unsandboxed: bool,
    /// Honour `sandbox.txt` grants (fork+exec, host loopback) on macOS.
    pub allow_task_grants: bool,
}

/// What confines a program run (the `build.shiba` profile).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sandbox {
    SandboxExec,
    Bwrap,
    None,
}

impl Sandbox {
    #[must_use]
    pub fn detect() -> Self {
        if cfg!(target_os = "macos") && on_path("sandbox-exec") {
            Sandbox::SandboxExec
        } else if cfg!(target_os = "linux") && on_path("bwrap") {
            Sandbox::Bwrap
        } else {
            Sandbox::None
        }
    }

    /// The command prefix: deny by default; `sh`, then programs under `dir`,
    /// run with reads of system libraries and `dir`, and writes to `dir`.
    /// `needs` adds the task's listed tools and loopback TCP.
    fn prefix(self, dir: &Path, needs: &Needs) -> Vec<String> {
        let d = dir.display().to_string();
        match self {
            Sandbox::SandboxExec => vec!["sandbox-exec".into(), "-p".into(), sbpl(&d, needs)],
            Sandbox::Bwrap => bwrap_args(&d),
            Sandbox::None => Vec::new(),
        }
    }
}

/// The `sandbox-exec` profile. Each allow was found necessary empirically:
/// `/private/var/select/sh` and the shells for the `sh` (bash) `ulimit`
/// wrapper, `/` read-data and `hw.pagesize*` for dyld and Rust's std start-up.
fn sbpl(dir: &str, needs: &Needs) -> String {
    let d = dir.replace('\\', "\\\\").replace('"', "\\\"");
    let mut p = format!(
        "(version 1)\n\
         (deny default)\n\
         (allow process-exec (literal \"/bin/sh\") (literal \"/bin/bash\") \
         (literal \"/bin/dash\") (literal \"/bin/zsh\") (subpath \"{d}\"))\n\
         (allow file-read-data (literal \"/\"))\n\
         (allow file-read* (literal \"/private/var/select/sh\") (subpath \"/usr/lib\") \
         (subpath \"/System\") (subpath \"/private/var/db/dyld\") (literal \"/dev/null\") \
         (literal \"/dev/urandom\") (literal \"/dev/random\") (subpath \"{d}\"))\n\
         (deny file-read* (subpath \"/System/Volumes\"))\n\
         (allow file-write* (subpath \"{d}\") (literal \"/dev/null\"))\n\
         (allow sysctl-read (sysctl-name-prefix \"hw.pagesize\"))\n\
         (allow signal (target self))\n"
    );
    if !needs.exec.is_empty() {
        p += "(allow process-fork)\n";
    }
    for t in &needs.exec {
        p += &format!(
            "(allow process-exec (literal \"{t}\"))\n(allow file-read* (literal \"{t}\"))\n"
        );
    }
    if needs.loopback {
        p += "(allow network-bind (local tcp \"localhost:*\"))\n\
              (allow network-inbound (local tcp \"localhost:*\"))\n\
              (allow network-outbound (remote tcp \"localhost:*\"))\n";
    }
    p
}

/// The `bwrap` arguments: fresh namespaces, read-only system libraries. The
/// private network namespace has only its own loopback, and `/usr` and `/bin`
/// hold the system tools, so a task's `needs` add nothing here.
fn bwrap_args(d: &str) -> Vec<String> {
    let mut a: Vec<String> = [
        "bwrap",
        "--unshare-all",
        "--new-session",
        "--die-with-parent",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--ro-bind",
        "/usr",
        "/usr",
    ]
    .map(String::from)
    .to_vec();
    for p in ["/lib", "/lib64", "/bin", "/etc/ld.so.cache"] {
        a.extend(["--ro-bind-try", p, p].map(String::from));
    }
    a.extend(["--tmpfs", "/tmp", "--bind", d, d, "--chdir", d, "--"].map(String::from));
    a
}

/// Refuses [`Sandbox::None`] unless allowed.
pub fn sandbox_check(sandbox: Sandbox, allow_unsandboxed: bool) -> Result<(), String> {
    if sandbox == Sandbox::None && !allow_unsandboxed {
        return Err(
            "model programs need a sandbox and this machine has neither \
                    `sandbox-exec` nor `bwrap`; pass `--allow-unsandboxed` to run them anyway"
                .into(),
        );
    }
    Ok(())
}

fn on_path(program: &str) -> bool {
    env::var_os("PATH").is_some_and(|p| env::split_paths(&p).any(|d| d.join(program).is_file()))
}

/// What `shibac` reads from the environment.
pub(crate) const SHIBAC_ENV: &[&str] = &[
    "SHIBA_HOME",
    "SHIBA_RT_ARCHIVE",
    "SHIBA_RT_SAN_ARCHIVE",
    "SHIBA_SANITIZE",
    "SHIBA_CC",
    "SHIBA_THREADS",
    "SHIBA_STATIC_C",
    "PKG_CONFIG_PATH",
    "LIBCLANG_PATH",
    "DEVELOPER_DIR",
    "SDKROOT",
];

/// Clears `cmd`'s environment, then passes `PATH`, `LANG`, `keep`, and a
/// `HOME` and `TMPDIR` inside `dir`, for a compiler: on Windows it also gets
/// what its toolchain finds the linker by (the real user profile).
pub(crate) fn clean_env(cmd: &mut Command, dir: &Path, keep: &[&str]) -> io::Result<()> {
    base_env(cmd, dir, keep, true)?;
    if let Some(profile) = env::var_os("USERPROFILE").filter(|_| cfg!(windows)) {
        cmd.env("USERPROFILE", profile);
    }
    Ok(())
}

/// The same for a program the model wrote: no real profile or application
/// data directories, so on Windows the user profile and the temp directory
/// are inside `dir` too.
pub(crate) fn run_env(cmd: &mut Command, dir: &Path) -> io::Result<()> {
    base_env(cmd, dir, &[], false)
}

fn base_env(cmd: &mut Command, dir: &Path, keep: &[&str], toolchain: bool) -> io::Result<()> {
    let (home, tmp) = (dir.join(".home"), dir.join(".tmp"));
    fs::create_dir_all(&home)?;
    fs::create_dir_all(&tmp)?;
    cmd.env_clear().env("HOME", &home).env("TMPDIR", &tmp).env(
        "PATH",
        env::var_os("PATH").unwrap_or("/usr/bin:/bin".into()),
    );
    if cfg!(windows) {
        // Windows reads these, not `HOME` and `TMPDIR`.
        cmd.env("TMP", &tmp)
            .env("TEMP", &tmp)
            .env("USERPROFILE", &home);
    }
    let mut names: Vec<&str> = ["LANG"]
        .into_iter()
        .chain(WINDOWS_BASE.iter().copied())
        .collect();
    if toolchain {
        names.extend(WINDOWS_TOOLCHAIN);
    }
    for k in names.into_iter().chain(keep.iter().copied()) {
        if let Some(v) = env::var_os(k) {
            cmd.env(k, v);
        }
    }
    Ok(())
}

/// What every Windows process needs: `SystemRoot` and the shell's names.
/// Empty elsewhere.
#[cfg(windows)]
const WINDOWS_BASE: &[&str] = &["SystemRoot", "SystemDrive", "windir", "PATHEXT", "COMSPEC"];
#[cfg(not(windows))]
const WINDOWS_BASE: &[&str] = &[];

/// What a Windows compiler cannot start without: `rustc` finds the MSVC linker
/// through `ProgramData` and the real user profile. Never given to a program
/// run. Empty elsewhere.
#[cfg(windows)]
const WINDOWS_TOOLCHAIN: &[&str] = &[
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "LOCALAPPDATA",
    "APPDATA",
];
#[cfg(not(windows))]
const WINDOWS_TOOLCHAIN: &[&str] = &[];

/// The rustup proxy finds its toolchains through `RUSTUP_HOME`/`CARGO_HOME`,
/// which default to the real `HOME`.
fn rust_env(cmd: &mut Command) {
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    for (k, sub) in [("RUSTUP_HOME", ".rustup"), ("CARGO_HOME", ".cargo")] {
        let v = env::var_os(k)
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(sub)).filter(|p| p.is_dir()));
        if let Some(v) = v {
            cmd.env(k, v);
        }
    }
    for k in ["RUSTUP_TOOLCHAIN", "DEVELOPER_DIR", "SDKROOT"] {
        if let Some(v) = env::var_os(k) {
            cmd.env(k, v);
        }
    }
}

/// `ulimit -f` blocks (512 or 1024 bytes, by shell): 32-64 MiB per file.
const FSIZE_BLOCKS: u32 = 65_536;

#[derive(Debug)]
pub struct Compiled {
    /// The executable, or the feedback for the model.
    pub result: Result<PathBuf, String>,
    pub wall: Duration,
    /// The build hit its time limit: a host problem, not a verdict on the code.
    pub timed_out: bool,
}

/// The package name a shiba answer is built as.
pub const SHIBA_PACKAGE: &str = "main";

/// Writes a `shiba.toml` package with `main` as `src/main.shiba` into `dir`,
/// after the task's own files.
pub fn write_shiba_package(dir: &Path, main: &str, files: &[(PathBuf, String)]) -> io::Result<()> {
    fs::write(
        dir.join("shiba.toml"),
        format!("[package]\nname = \"{SHIBA_PACKAGE}\"\nversion = \"0.1.0\"\n"),
    )?;
    fs::create_dir_all(dir.join("src"))?;
    for (path, text) in files {
        let path = dir.join("src").join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, text)?;
    }
    fs::write(dir.join("src/main.shiba"), main)
}

/// Compiles `code` in `dir` (an empty scratch directory), beside the task's
/// own files.
pub fn compile(
    tc: &Toolchain,
    lang: Lang,
    task: &Task,
    code: &str,
    dir: &Path,
) -> io::Result<Compiled> {
    match lang {
        Lang::Shiba => {
            write_shiba_package(dir, code, &task.files)?;
            let mut cmd = Command::new(&tc.shibac);
            cmd.arg("--json").arg("build").current_dir(dir);
            clean_env(&mut cmd, dir, SHIBAC_ENV)?;
            let fin = run_with_timeout(cmd, b"", tc.timeout)?;
            let mut result = shiba_result(&fin, dir, tc.timeout);
            // What a model sees of `shibac build`: the short form, not the object above.
            if result.is_err() && fin.status.is_some() {
                let mut cmd = Command::new(&tc.shibac);
                cmd.args(["--diag", "short", "build"]).current_dir(dir);
                clean_env(&mut cmd, dir, SHIBAC_ENV)?;
                let short = run_with_timeout(cmd, b"", tc.timeout)?;
                let text = String::from_utf8_lossy(&short.stdout);
                if !text.trim().is_empty() {
                    result = Err(tail(&relativize(&text, dir), 8000));
                }
            }
            Ok(Compiled {
                result,
                wall: fin.wall,
                timed_out: fin.status.is_none(),
            })
        }
        Lang::Rust => {
            for (path, text) in &task.files {
                let path = dir.join(path);
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(path, text)?;
            }
            fs::write(dir.join("main.rs"), code)?;
            let mut cmd = Command::new(&tc.rustc);
            let exe = format!("main{}", env::consts::EXE_SUFFIX);
            cmd.args(["--edition", "2021", "-O", "main.rs", "-o", &exe])
                .current_dir(dir);
            clean_env(&mut cmd, dir, &[])?;
            rust_env(&mut cmd);
            let fin = run_with_timeout(cmd, b"", tc.timeout)?;
            let result = match fin.status {
                None => Err(timed_out("rustc", tc.timeout)),
                Some(s) if s.success() => Ok(dir.join(exe)),
                Some(_) => Err(tail(&String::from_utf8_lossy(&fin.stderr), 8000)),
            };
            Ok(Compiled {
                result,
                wall: fin.wall,
                timed_out: fin.status.is_none(),
            })
        }
    }
}

/// The executable is the last `artifacts` entry (a `.o` may precede it); the
/// feedback is the `diagnostics` array, paths made relative to the package.
fn shiba_result(fin: &Finished, dir: &Path, timeout: Duration) -> Result<PathBuf, String> {
    if fin.status.is_none() {
        return Err(timed_out("shibac build", timeout));
    }
    let stdout = String::from_utf8_lossy(&fin.stdout);
    let envelope = serde_json::from_str::<Value>(stdout.trim()).ok();
    let ok = envelope
        .as_ref()
        .and_then(|e| e.get("ok"))
        .and_then(Value::as_bool);
    let exe = envelope
        .as_ref()
        .and_then(|e| e.get("artifacts"))
        .and_then(Value::as_array)
        .and_then(|a| a.last())
        .and_then(Value::as_str);
    if let (Some(true), Some(exe)) = (ok, exe) {
        return Ok(PathBuf::from(exe));
    }
    let diagnostics = envelope
        .as_ref()
        .and_then(|e| e.get("diagnostics"))
        .and_then(Value::as_array)
        .filter(|d| !d.is_empty());
    let text = match diagnostics {
        Some(d) => serde_json::to_string_pretty(d).unwrap_or_default() + "\n",
        // No diagnostics: an internal error; show what there is.
        None => format!(
            "shibac build failed without diagnostics\nstdout:\n{}\nstderr:\n{}",
            tail(&stdout, 4000),
            tail(&String::from_utf8_lossy(&fin.stderr), 4000)
        ),
    };
    Err(tail(&relativize(&text, dir), 8000))
}

/// Strips the scratch directory from paths in `text`.
fn relativize(text: &str, dir: &Path) -> String {
    let mut text = text.to_string();
    // Canonical first: `/private/var/…` contains `/var/…`.
    let dirs = dir.canonicalize().into_iter().chain([dir.to_path_buf()]);
    for d in dirs {
        text = text.replace(&format!("{}/", d.display()), "");
    }
    text
}

fn timed_out(what: &str, timeout: Duration) -> String {
    format!("{what} timed out after {}s\n", timeout.as_secs())
}

/// Why this task cannot run under the configured sandbox, when it cannot.
///
/// `sandbox-exec` cannot contain a program that needs fork/exec or host
/// loopback, so the task fails on its own instead of ending the run.
#[must_use]
pub fn task_grant_refusal(tc: &Toolchain, task: &Task) -> Option<String> {
    (tc.sandbox == Sandbox::SandboxExec && !task.needs.is_empty() && !tc.allow_task_grants).then(
        || {
            String::from(
                "the task's sandbox.txt needs fork/exec or host loopback, which sandbox-exec \
                 cannot contain; pass `--allow-task-grants` to run it",
            )
        },
    )
}

/// Runs `exe` with the task's args and stdin, cwd `dir`: sandboxed, with a
/// clean environment and CPU-time and file-size limits.
pub fn execute(tc: &Toolchain, exe: &Path, task: &Task, dir: &Path) -> io::Result<Finished> {
    sandbox_check(tc.sandbox, tc.allow_unsandboxed).map_err(io::Error::other)?;
    if let Some(why) = task_grant_refusal(tc, task) {
        return Err(io::Error::other(why));
    }
    let dir = dir.canonicalize()?;
    // The profile matches canonical paths (`/private/var/…`).
    let exe = exe.canonicalize()?;
    let mut argv = tc.sandbox.prefix(&dir, &task.needs);
    let cpu = tc.timeout.as_secs() + 1;
    // No `ulimit` on Windows: the timeout alone bounds the run.
    if cfg!(windows) {
        argv.push(exe.display().to_string());
    } else {
        argv.extend([
            "sh".into(),
            "-c".into(),
            format!("ulimit -t {cpu} && ulimit -f {FSIZE_BLOCKS} && exec \"$0\" \"$@\""),
            exe.display().to_string(),
        ]);
    }
    argv.extend(task.args.iter().cloned());
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).current_dir(&dir);
    run_env(&mut cmd, &dir)?;
    run_with_timeout(
        cmd,
        task.stdin.as_deref().unwrap_or("").as_bytes(),
        tc.timeout,
    )
}

// The harness runs answers under `sandbox-exec` or `bwrap`, and these tests
// drive it with `#!/bin/sh` scripts: Unix only.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::ScratchDir;

    fn fin(stdout: &str) -> Finished {
        let status = Command::new("true").status().unwrap();
        Finished {
            status: Some(status),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
            truncated: false,
            over_memory: None,
            wall: Duration::ZERO,
        }
    }

    #[test]
    fn shiba_takes_the_last_artifact() {
        let f = fin(r#"{"artifacts":["/t/x.o","/t/x"],"diagnostics":[],"ok":true}"#);
        let r = shiba_result(&f, Path::new("/t"), Duration::from_secs(1));
        assert_eq!(r, Ok(PathBuf::from("/t/x")));
    }

    #[test]
    fn shiba_feedback_is_the_diagnostics() {
        let d = ScratchDir::new("shiba-eval-test").unwrap();
        let file = format!("{}/src/main.shiba", d.path().display());
        let f = fin(&format!(
            r#"{{"artifacts":[],"diagnostics":[{{"code":"E0010","spans":[{{"file":"{file}"}}]}}],"ok":false}}"#
        ));
        let r = shiba_result(&f, d.path(), Duration::from_secs(1)).unwrap_err();
        assert!(r.contains("\"code\": \"E0010\""), "{r}");
        assert!(r.contains("\"file\": \"src/main.shiba\""), "{r}");
    }

    #[test]
    fn shiba_without_json_shows_output() {
        let r = shiba_result(&fin("boom"), Path::new("/t"), Duration::from_secs(1)).unwrap_err();
        assert!(
            r.contains("without diagnostics") && r.contains("boom"),
            "{r}"
        );
    }

    fn toolchain(sandbox: Sandbox, allow_unsandboxed: bool) -> Toolchain {
        Toolchain {
            shibac: "shibac".into(),
            rustc: "rustc".into(),
            timeout: Duration::from_secs(10),
            sandbox,
            allow_unsandboxed,
            allow_task_grants: true,
        }
    }

    fn task(args: &[&str]) -> Task {
        Task {
            id: "t".into(),
            dir: PathBuf::new(),
            spec: String::new(),
            expected: String::new(),
            stdin: None,
            args: args.iter().map(ToString::to_string).collect(),
            kind: crate::task::Kind::Write,
            files: Vec::new(),
            needs: crate::task::Needs::default(),
        }
    }

    /// An executable shell script in a fresh scratch dir.
    fn script(body: &str) -> (ScratchDir, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let d = ScratchDir::new("shiba-eval-test").unwrap();
        let exe = d.path().join("prog");
        fs::write(&exe, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        (d, exe)
    }

    #[test]
    fn run_env_is_cleared() {
        // Cargo sets it for the test process.
        assert!(env::var_os("CARGO_MANIFEST_DIR").is_some());
        let (d, exe) = script("echo \"[$CARGO_MANIFEST_DIR] $1\"; test -d \"$HOME\" && echo home");
        let tc = toolchain(Sandbox::detect(), true);
        let fin = execute(&tc, &exe, &task(&["a"]), d.path()).unwrap();
        assert!(fin.status.unwrap().success(), "{fin:?}");
        assert_eq!(String::from_utf8_lossy(&fin.stdout), "[] a\nhome\n");
    }

    #[test]
    fn a_task_grant_refusal_names_the_flag() {
        let mut tc = toolchain(Sandbox::SandboxExec, true);
        tc.allow_task_grants = false;
        let mut t = task(&[]);
        assert_eq!(task_grant_refusal(&tc, &t), None);
        t.needs.exec = vec!["/usr/bin/true".into()];
        let why = task_grant_refusal(&tc, &t).expect("refused");
        assert!(why.contains("--allow-task-grants"), "{why}");
        tc.allow_task_grants = true;
        assert_eq!(task_grant_refusal(&tc, &t), None);
    }

    #[test]
    fn refuses_without_a_sandbox() {
        let (d, exe) = script("echo ran");
        let err =
            execute(&toolchain(Sandbox::None, false), &exe, &task(&[]), d.path()).unwrap_err();
        assert!(err.to_string().contains("--allow-unsandboxed"), "{err}");
        let fin = execute(&toolchain(Sandbox::None, true), &exe, &task(&[]), d.path()).unwrap();
        assert_eq!(fin.stdout, b"ran\n");
    }

    /// `Sandbox::detect()` when it is `sandbox-exec`.
    fn macos_sandbox() -> Option<Sandbox> {
        Some(Sandbox::detect()).filter(|s| *s == Sandbox::SandboxExec)
    }

    /// Runs `body` as a sandboxed script; its stdout and success.
    fn sandboxed(sandbox: Sandbox, body: &str) -> (String, bool) {
        let (d, exe) = script(body);
        let fin = execute(&toolchain(sandbox, false), &exe, &task(&[]), d.path()).unwrap();
        let ok = fin.status.is_some_and(|s| s.success());
        (String::from_utf8_lossy(&fin.stdout).into_owned(), ok)
    }

    /// Compiles `src` with rustc into a fresh scratch dir.
    fn rust_exe(src: &str) -> (ScratchDir, PathBuf) {
        let d = ScratchDir::new("shiba-eval-test").unwrap();
        fs::write(d.path().join("main.rs"), src).unwrap();
        let st = Command::new("rustc")
            .args(["--edition", "2021", "main.rs", "-o", "main"])
            .current_dir(d.path())
            .status()
            .unwrap();
        assert!(st.success());
        let exe = d.path().join("main");
        (d, exe)
    }

    #[test]
    fn sandbox_exec_only_listed_tools() {
        let Some(sandbox) = macos_sandbox() else {
            return;
        };
        let body = "/usr/bin/true && echo ok";
        let (_, ok) = sandboxed(sandbox, body);
        assert!(!ok, "exec should be denied by default");
        let (d, exe) = script(body);
        let mut t = task(&[]);
        t.needs.exec = vec!["/usr/bin/true".into()];
        let fin = execute(&toolchain(sandbox, false), &exe, &t, d.path()).unwrap();
        assert_eq!(fin.stdout, b"ok\n");
        let (d, exe) = script("/usr/bin/false; /usr/bin/id && echo bad");
        let fin = execute(&toolchain(sandbox, false), &exe, &t, d.path()).unwrap();
        assert!(!String::from_utf8_lossy(&fin.stdout).contains("bad"));
    }

    #[test]
    fn sandbox_denies_home_reads() {
        let Some(sandbox) = macos_sandbox() else {
            return;
        };
        let probe = PathBuf::from(env::var_os("HOME").unwrap()).join(".shiba_eval_probe");
        fs::write(&probe, "secret\n").unwrap();
        // Also through the data volume's alias of the home directory.
        let alias = PathBuf::from("/System/Volumes/Data").join(probe.strip_prefix("/").unwrap());
        for path in [&probe, &alias] {
            let (out, ok) = sandboxed(
                sandbox,
                &format!("read l < '{}' && echo \"$l\"", path.display()),
            );
            assert!(!ok && !out.contains("secret"), "{}: {out}", path.display());
        }
        let _ = fs::remove_file(&probe);
    }

    #[test]
    fn sandbox_denies_escapes() {
        let Some(sandbox) = macos_sandbox() else {
            return;
        };
        for cmd in ["exec osascript -e 'return 1'", "exec launchctl list"] {
            let (out, ok) = sandboxed(sandbox, cmd);
            assert!(!ok && out.is_empty(), "{cmd}: {out}");
        }
        // A mach-lookup from compiled code: BOOTSTRAP_NOT_PRIVILEGED (1100).
        let (d, exe) = rust_exe(
            r#"extern "C" {
                static bootstrap_port: u32;
                fn bootstrap_look_up(bp: u32, name: *const u8, sp: *mut u32) -> i32;
            }
            fn main() {
                let mut p = 0;
                let n = b"com.apple.coreservices.launchservicesd\0";
                println!("{}", unsafe { bootstrap_look_up(bootstrap_port, n.as_ptr(), &mut p) });
            }"#,
        );
        let fin = execute(&toolchain(sandbox, false), &exe, &task(&[]), d.path()).unwrap();
        assert_eq!(String::from_utf8_lossy(&fin.stdout), "1100\n", "{fin:?}");
    }

    #[test]
    fn sandbox_runs_rust_programs() {
        let Some(sandbox) = macos_sandbox() else {
            return;
        };
        let (d, exe) = rust_exe(
            r#"use std::io::Read;
            fn main() {
                let mut s = String::new();
                std::io::stdin().read_to_string(&mut s).unwrap();
                let mut m = std::collections::HashMap::new();
                for a in std::env::args().skip(1) {
                    *m.entry(a).or_insert(0) += 1;
                }
                println!("hello {} {}", s.trim(), m["a"]);
            }"#,
        );
        let mut t = task(&["a", "b", "a"]);
        t.stdin = Some("in\n".into());
        let fin = execute(&toolchain(sandbox, false), &exe, &t, d.path()).unwrap();
        assert!(fin.status.unwrap().success(), "{fin:?}");
        assert_eq!(String::from_utf8_lossy(&fin.stdout), "hello in 2\n");
    }

    #[test]
    fn bwrap_args_bind_only_system_dirs() {
        let a = Sandbox::Bwrap.prefix(Path::new("/s"), &Needs::default());
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        assert_eq!(
            a,
            [
                "bwrap",
                "--unshare-all",
                "--new-session",
                "--die-with-parent",
                "--proc",
                "/proc",
                "--dev",
                "/dev",
                "--ro-bind",
                "/usr",
                "/usr",
                "--ro-bind-try",
                "/lib",
                "/lib",
                "--ro-bind-try",
                "/lib64",
                "/lib64",
                "--ro-bind-try",
                "/bin",
                "/bin",
                "--ro-bind-try",
                "/etc/ld.so.cache",
                "/etc/ld.so.cache",
                "--tmpfs",
                "/tmp",
                "--bind",
                "/s",
                "/s",
                "--chdir",
                "/s",
                "--",
            ]
        );
    }

    #[test]
    fn sandbox_confines_writes() {
        let sandbox = Sandbox::detect();
        if sandbox == Sandbox::None {
            return;
        }
        let outside = ScratchDir::new("shiba-eval-test-outside").unwrap();
        let target = outside.path().join("x");
        let (d, exe) = script(&format!(
            "echo in > inside && echo out > {} ; true",
            target.display()
        ));
        let fin = execute(&toolchain(sandbox, false), &exe, &task(&[]), d.path()).unwrap();
        assert!(fin.status.unwrap().success(), "{fin:?}");
        assert!(d.path().join("inside").is_file());
        assert!(!target.exists());
    }
}

#[cfg(test)]
mod env_tests {
    use super::*;
    use crate::ScratchDir;
    use std::ffi::OsString;

    fn value(cmd: &Command, key: &str) -> Option<OsString> {
        cmd.get_envs()
            .find(|(name, _)| *name == key)
            .and_then(|(_, value)| value.map(OsString::from))
    }

    #[test]
    fn a_program_run_gets_no_real_profile_and_a_temp_dir_inside_its_own() {
        let scratch = ScratchDir::new("run-env").unwrap();
        let mut cmd = Command::new("prog");
        run_env(&mut cmd, scratch.path()).unwrap();
        let keys: &[&str] = if cfg!(windows) {
            &["HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR"]
        } else {
            &["HOME", "TMPDIR"]
        };
        for key in keys.iter().copied() {
            let at = PathBuf::from(value(&cmd, key).unwrap_or_else(|| panic!("{key} unset")));
            assert!(
                at.starts_with(scratch.path()),
                "{key} points outside the run's directory"
            );
        }
        for key in [
            "APPDATA",
            "LOCALAPPDATA",
            "ProgramData",
            "TMP",
            "TEMP",
            "USERPROFILE",
        ]
        .into_iter()
        .filter(|key| cfg!(not(windows)) || !keys.contains(key))
        {
            assert!(value(&cmd, key).is_none(), "{key} reached a program run");
        }
    }
}
