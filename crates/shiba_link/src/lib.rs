//! Linker driver and the C runtime archive.

use std::ffi::OsString;
use std::fmt;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use shiba_diag::{codes, Diagnostic};
use shiba_span::Span;
use target_lexicon::{Architecture, BinaryFormat, OperatingSystem, Triple};

/// Whether `target` is a Windows target (`*-pc-windows-msvc`, docs/windows.md).
#[must_use]
pub fn is_windows(target: &Triple) -> bool {
    target.operating_system == OperatingSystem::Windows
}

/// The system libraries every Windows program links: the runtime's Win32,
/// Winsock and CNG calls (docs/windows.md).
const WINDOWS_LIBS: [&str; 7] = [
    "-lkernel32",
    "-lntdll",
    "-lws2_32",
    "-lbcrypt",
    "-ladvapi32",
    "-luserenv",
    "-lshell32",
];

/// The archive `runtime/shiba_rt/rt.c` is compiled into, which every linked
/// program carries: it holds the C `main`, the panic entry point, the argument
/// accessors and the allocator.
///
/// A packaged compiler ships the archive beside its binary, so it is looked up
/// when the link runs; the path it was built at is the fallback for a tree.
#[must_use]
pub fn runtime_archive() -> Option<PathBuf> {
    if sanitize() {
        return sanitized_archive();
    }
    if let Some(path) = std::env::var_os("SHIBA_RT_ARCHIVE") {
        return Some(PathBuf::from(path));
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        let beside = dir.join("libshiba_rt.a");
        if beside.is_file() {
            return Some(beside);
        }
    }
    built_archive(env!("SHIBA_RT_REL"), env!("SHIBA_RT_ARCHIVE"))
}

/// Whether links use `ASan` and `UBSan` (`shibac --sanitize`, `SHIBA_SANITIZE=1`).
#[must_use]
pub fn sanitize() -> bool {
    std::env::var_os("SHIBA_SANITIZE").is_some_and(|v| !v.is_empty() && v != "0")
}

/// `libshiba_rt_san.a`, looked up like [`runtime_archive`].
fn sanitized_archive() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("SHIBA_RT_SAN_ARCHIVE") {
        return Some(PathBuf::from(path));
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        let beside = dir.join("libshiba_rt_san.a");
        if beside.is_file() {
            return Some(beside);
        }
    }
    built_archive(env!("SHIBA_RT_SAN_REL"), env!("SHIBA_RT_SAN_ARCHIVE"))
}

/// The archive cargo built: under the running binary's own profile dir first
/// (`target/release` or its `deps`), so a `target/` copied from another tree
/// links this one's runtime; else the absolute build path.
fn built_archive(rel: &str, abs: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    from_profile(exe.parent()?, rel).or_else(|| {
        let abs = PathBuf::from(abs);
        abs.is_file().then_some(abs)
    })
}

fn from_profile(dir: &Path, rel: &str) -> Option<PathBuf> {
    [Some(dir), dir.parent()]
        .into_iter()
        .flatten()
        .map(|d| d.join(rel))
        .find(|p| p.is_file())
}

/// The directory a cross target is installed into: `$SHIBA_HOME/targets`, else
/// `~/.shiba/targets` (the home `shiba_pkg` fetches git dependencies into).
#[must_use]
pub fn targets_dir() -> PathBuf {
    if let Some(explicit) = std::env::var_os("SHIBA_HOME") {
        return PathBuf::from(explicit).join("targets");
    }
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(".shiba").join("targets"),
        None => PathBuf::from(".shiba").join("targets"),
    }
}

/// The record of what `shibac target add` installed, beside [`targets_dir`].
#[must_use]
pub fn targets_manifest() -> PathBuf {
    targets_dir().with_file_name("targets.toml")
}

/// Whether `target` is the machine this compiler runs on.
#[must_use]
pub fn is_host(target: &Triple) -> bool {
    target.to_string() == host_triple().to_string()
}

/// The runtime archive `shibac target add <triple>` built, when it is there
/// and was built from this compiler's runtime sources (see [`runtime_hash`]).
#[must_use]
pub fn cross_archive(target: &Triple) -> Option<PathBuf> {
    current_archive(&targets_dir().join(target.to_string()))
}

/// `<dir>/libshiba_rt.a` when `<dir>/runtime.hash` matches [`runtime_hash`].
fn current_archive(dir: &Path) -> Option<PathBuf> {
    let path = dir.join("libshiba_rt.a");
    let fresh = std::fs::read_to_string(dir.join("runtime.hash"))
        .is_ok_and(|hash| hash.trim() == runtime_hash());
    (fresh && path.is_file()).then_some(path)
}

/// The `node:wasi` script that runs a wasm32-wasip1 module.
pub const WASI_RUNNER: &str = include_str!("wasi_run.mjs");

/// A command running `wasm` under node (`$SHIBA_NODE`, else `node`), with
/// [`WASI_RUNNER`] written to `runner_dir`. Append the program's arguments.
///
/// # Errors
/// The runner could not be written.
pub fn wasi_command(wasm: &Path, runner_dir: &Path) -> Result<Command, String> {
    let runner = runner_dir.join("wasi_run.mjs");
    if std::fs::read_to_string(&runner).ok().as_deref() != Some(WASI_RUNNER) {
        std::fs::write(&runner, WASI_RUNNER)
            .map_err(|why| format!("{}: {why}", runner.display()))?;
    }
    let node = std::env::var_os("SHIBA_NODE")
        .filter(|node| !node.is_empty())
        .unwrap_or_else(|| OsString::from("node"));
    let mut command = Command::new(node);
    command.arg("--no-warnings").arg(&runner).arg(wasm);
    Ok(command)
}

/// The wasi-sdk install: `$WASI_SDK_PATH`, else `$SHIBA_HOME/wasi-sdk`, else
/// `~/.shiba/wasi-sdk` (`scripts/fetch-wasi-sdk.sh` installs there).
#[must_use]
pub fn wasi_sdk() -> Option<PathBuf> {
    wasi_sdk_from(
        std::env::var_os("WASI_SDK_PATH"),
        std::env::var_os("SHIBA_HOME"),
        std::env::var_os("HOME"),
    )
}

/// [`wasi_sdk`] from the given variables: the first one set decides, and it
/// counts only when it holds `bin/clang`.
fn wasi_sdk_from(
    env: Option<OsString>,
    shiba_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let set = |value: Option<OsString>| value.filter(|value| !value.is_empty()).map(PathBuf::from);
    let sdk = set(env)
        .or_else(|| set(shiba_home).map(|dir| dir.join("wasi-sdk")))
        .or_else(|| set(home).map(|dir| dir.join(".shiba").join("wasi-sdk")))?;
    sdk.join("bin").join("clang").is_file().then_some(sdk)
}

/// The wasi-sdk `clang` and its wasm32-wasip1 arguments.
fn wasi_cc(sdk: &Path) -> (String, Vec<String>) {
    (
        sdk.join("bin").join("clang").display().to_string(),
        vec![
            String::from("--target=wasm32-wasip1"),
            format!(
                "--sysroot={}",
                sdk.join("share").join("wasi-sysroot").display()
            ),
        ],
    )
}

/// The variable that names the C compiler for `target`:
/// `SHIBA_CC_X86_64_APPLE_DARWIN` for `x86_64-apple-darwin`.
#[must_use]
pub fn target_cc_env(target: &Triple) -> String {
    let mut name = String::from("SHIBA_CC_");
    for ch in target.to_string().chars() {
        name.push(if ch.is_ascii_alphanumeric() {
            ch.to_ascii_uppercase()
        } else {
            '_'
        });
    }
    name
}

/// The C compiler for `target`: `$SHIBA_CC_<TRIPLE>` first (program and
/// arguments, split on whitespace), then wasi-sdk's `clang` for wasm32, then
/// `<triple>-cc` when it is on `PATH`.
#[must_use]
pub fn target_cc(target: &Triple) -> Option<(String, Vec<String>)> {
    if let Some(text) = std::env::var(target_cc_env(target))
        .ok()
        .filter(|text| !text.trim().is_empty())
    {
        let mut words = text.split_whitespace().map(str::to_string);
        if let Some(program) = words.next() {
            return Some((program, words.collect()));
        }
    }
    if target.architecture == Architecture::Wasm32 {
        return wasi_sdk().map(|sdk| wasi_cc(&sdk));
    }
    let name = format!("{target}-cc");
    runs(&name).then(|| (name, Vec::new()))
}

/// What clang needs to read a header as `target` does: its triple, and the directories that
/// `$SHIBA_CC_<TRIPLE>` or wasi-sdk names. Nothing for this machine. It runs no compiler.
#[must_use]
pub fn header_args(target: &Triple) -> Vec<String> {
    if is_host(target) {
        return Vec::new();
    }
    let words = match std::env::var(target_cc_env(target)) {
        Ok(text) if !text.trim().is_empty() => (text.split_whitespace().skip(1))
            .map(str::to_string)
            .collect(),
        _ if target.architecture == Architecture::Wasm32 => {
            wasi_sdk().map_or_else(Vec::new, |sdk| wasi_cc(&sdk).1)
        }
        _ => Vec::new(),
    };
    header_args_from(target, &host_triple(), &words)
}

/// [`header_args`] on `host`, where the C compiler has the arguments `words`.
fn header_args_from(target: &Triple, host: &Triple, words: &[String]) -> Vec<String> {
    let mac = |triple: &Triple| {
        matches!(
            triple.operating_system,
            OperatingSystem::Darwin(_) | OperatingSystem::MacOSX(_)
        )
    };
    if mac(target) && mac(host) {
        // The SDK is the same, and clang finds it for its own triple.
        let arch = match target.architecture {
            Architecture::Aarch64(_) => String::from("arm64"),
            other => other.to_string(),
        };
        let mut args = vec![String::from("-arch"), arch];
        args.extend(header_dirs(words));
        return args;
    }
    // clang does not know Rust's name for it.
    let triple = target.to_string().replace("riscv64gc-", "riscv64-");
    let mut args = vec![format!("--target={triple}")];
    let dirs = header_dirs(words);
    let rooted = |arg: &String| arg.starts_with("--sysroot") || arg.starts_with("-isysroot");
    if !dirs.iter().any(rooted) {
        // Else `/usr/include` of this machine answers for another system or processor.
        args.push(String::from("-nostdlibinc"));
    }
    args.extend(dirs);
    args
}

/// [`header_args`] for a build, which runs the target's compiler anyway: that one says where
/// its headers are, unless its arguments do.
#[must_use]
pub fn build_header_args(target: &Triple) -> Vec<String> {
    let mut args = header_args(target);
    let named = |arg: &String| {
        ["--sysroot", "-isysroot", "-arch"]
            .iter()
            .any(|name| arg.starts_with(name))
    };
    if args.is_empty() || args.iter().any(named) {
        return args;
    }
    let dirs = compiler_header_dirs(target);
    for dir in dirs {
        args.extend([String::from("-idirafter"), dir]);
    }
    args
}

/// Where the C compiler of `target` looks for system headers.
fn compiler_header_dirs(target: &Triple) -> Vec<String> {
    let Some((program, args)) = target_cc(target) else {
        return Vec::new();
    };
    let output = std::process::Command::new(program)
        .args(args)
        .args(["-E", "-v", "-x", "c", "-"])
        // Else gcc speaks the user's language.
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    let mut dirs = listed_header_dirs(&String::from_utf8_lossy(&output.stderr), target);
    dirs.retain(|dir| !is_compilers_own(Path::new(dir)));
    dirs
}

/// The system of `triple`, which compilers spell in more than one way.
fn system(triple: &Triple) -> String {
    match triple.operating_system {
        OperatingSystem::Darwin(_) | OperatingSystem::MacOSX(_) => String::from("macos"),
        OperatingSystem::Wasi | OperatingSystem::WasiP1 => String::from("wasi"),
        // Without its version.
        other => (other.to_string())
            .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
            .to_string(),
    }
}

/// The directories that `cc -v` lists; none if it compiles for another system than `target`.
fn listed_header_dirs(text: &str, target: &Triple) -> Vec<String> {
    let its = text
        .lines()
        .find_map(|line| line.strip_prefix("Target: ")?.trim().parse().ok());
    let other = |its: Triple| system(&its) != system(target);
    if its.is_some_and(other) {
        return Vec::new();
    }
    (text.lines())
        .skip_while(|line| !line.starts_with("#include <...>"))
        .skip(1)
        .take_while(|line| line.starts_with(' '))
        .filter(|line| !line.ends_with("(framework directory)"))
        .map(|line| line.trim().to_string())
        .collect()
}

/// Whether `dir` has the headers of a compiler, not of a C library. clang has its own, and
/// gcc's `<limits.h>` after them would hide the library's.
fn is_compilers_own(dir: &Path) -> bool {
    let has = |name: &str| dir.join(name).is_file();
    (has("stddef.h") || has("limits.h")) && !has("stdio.h")
}

/// The arguments among a C compiler's that say where headers are.
fn header_dirs(words: &[String]) -> Vec<String> {
    const TWO: [&str; 10] = [
        "--sysroot",
        "-isysroot",
        "-isystem",
        "-isystem-after",
        "-idirafter",
        "-iframework",
        "-iframeworkwithsysroot",
        "-iquote",
        "-I",
        "-F",
    ];
    let mut dirs = Vec::new();
    let mut words = words.iter().filter(|word| *word != "-Xclang");
    while let Some(word) = words.next() {
        if TWO.contains(&word.as_str()) {
            if let Some(dir) = words.next() {
                dirs.extend([word.clone(), dir.clone()]);
            }
        } else if TWO.iter().any(|name| word.starts_with(name)) {
            dirs.push(word.clone());
        }
    }
    dirs
}

/// The C++ compiler of this machine. On Windows a `c++` on `PATH` is MinGW's,
/// whose objects need its own runtime, so `clang++` it is.
#[must_use]
pub fn cxx_compiler() -> String {
    if cfg!(windows) {
        windows_llvm_tool("clang++")
    } else {
        String::from("c++")
    }
}

/// The C compiler a link of `target` runs, or `None` when it has none: a
/// cross target needs its own, the host falls back to `$SHIBA_CC`/`cc`.
#[must_use]
pub fn toolchain(target: &Triple) -> Option<(String, Vec<String>)> {
    target_cc(target).or_else(|| is_host(target).then(c_compiler))
}

/// The archiver for `target`: wasi-sdk's `llvm-ar` for wasm32 (macOS `ar`
/// writes no wasm symbol index), `<triple>-ar` when it is on `PATH`, else `ar`.
#[must_use]
pub fn archiver(target: &Triple) -> String {
    if target.architecture == Architecture::Wasm32 {
        if let Some(sdk) = wasi_sdk() {
            return sdk.join("bin").join("llvm-ar").display().to_string();
        }
    }
    let name = format!("{target}-ar");
    if runs(&name) {
        name
    } else if is_windows(target) {
        windows_llvm_tool("llvm-ar")
    } else {
        String::from("ar")
    }
}

/// An LLVM tool on Windows: `name` when it is on `PATH`, else the one the
/// LLVM installer puts in `%ProgramFiles%\LLVM\bin`, which it does not add to
/// `PATH` (docs/windows.md).
/// Probed once per process: a probe runs the tool.
fn windows_llvm_tool(name: &'static str) -> String {
    static FOUND: std::sync::Mutex<Vec<(&str, String)>> = std::sync::Mutex::new(Vec::new());
    let mut found = FOUND
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, path)) = found.iter().find(|(tool, _)| *tool == name) {
        return path.clone();
    }
    let path = if runs(name) {
        name.to_string()
    } else {
        std::env::var_os("ProgramFiles")
            .map(|dir| {
                PathBuf::from(dir)
                    .join("LLVM")
                    .join("bin")
                    .join(format!("{name}.exe"))
            })
            .filter(|path| path.is_file())
            .map_or_else(|| name.to_string(), |path| path.display().to_string())
    };
    found.push((name, path.clone()));
    path
}

/// compiler-rt's builtins for a Windows link: the `i128` division and
/// float conversions (`__udivti3`, `__fixdfti`, …) code calls, which MSVC's
/// CRT lacks. Asked of the linking clang once per process; nothing when it
/// cannot say (another driver), and the link then names what is missing.
fn windows_builtins(program: &str, leading: &[String]) -> Option<String> {
    static FOUND: std::sync::Mutex<Option<(String, Option<String>)>> = std::sync::Mutex::new(None);
    let mut found = FOUND
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, path)) = found.as_ref().filter(|(held, _)| held == program) {
        return path.clone();
    }
    // `--target=…` and the like among the leading arguments pick the library.
    let target_args = leading.iter().filter(|arg| arg.starts_with("--target"));
    let path = Command::new(program)
        .args(target_args)
        .args(["-print-libgcc-file-name", "--rtlib=compiler-rt"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|path| Path::new(path).is_file());
    *found = Some((program.to_string(), path.clone()));
    path
}

/// Whether `program` can be run at all.
fn runs(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// The C sources of the runtime, embedded so `shibac target add` works from a
/// packaged compiler that ships no `runtime/` directory.
#[must_use]
pub fn runtime_sources() -> [(&'static str, &'static str); 6] {
    [
        ("rt.c", include_str!("../../../runtime/shiba_rt/rt.c")),
        ("entry.c", include_str!("../../../runtime/shiba_rt/entry.c")),
        (
            "thread.c",
            include_str!("../../../runtime/shiba_rt/thread.c"),
        ),
        ("net.c", include_str!("../../../runtime/shiba_rt/net.c")),
        ("watch.c", include_str!("../../../runtime/shiba_rt/watch.c")),
        ("heap.c", include_str!("../../../runtime/shiba_rt/heap.c")),
    ]
}

/// Embeds files of `runtime/shiba_rt/win`, by path under it.
macro_rules! windows_files {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_str!(concat!("../../../runtime/shiba_rt/win/", $name)))),*]
    };
}

/// The Windows runtime beside [`runtime_sources`]: the Win32 bodies (`.c`, built
/// into the archive) and the stand-in POSIX headers they and the runtime
/// include, by path under `runtime/shiba_rt/win`. `crates/shiba_link/build.rs`
/// builds the same files from the directory.
const WINDOWS_RUNTIME: &[(&str, &str)] = windows_files!(
    "common.c",
    "fd.c",
    "fs.c",
    "net.c",
    "proc.c",
    "pthread.c",
    "pty.c",
    "pty_internal.h",
    "rmtree.c",
    "sys.c",
    "include/dirent.h",
    "include/fcntl.h",
    "include/grp.h",
    "include/limits.h",
    "include/poll.h",
    "include/pthread.h",
    "include/pwd.h",
    "include/sched.h",
    "include/shiba_posix_names.h",
    "include/shiba_win.h",
    "include/signal.h",
    "include/spawn.h",
    "include/stdlib.h",
    "include/strings.h",
    "include/termios.h",
    "include/time.h",
    "include/unistd.h",
    "include/sys/file.h",
    "include/sys/ioctl.h",
    "include/sys/mman.h",
    "include/sys/random.h",
    "include/sys/resource.h",
    "include/sys/stat.h",
    "include/sys/statvfs.h",
    "include/sys/wait.h",
);

/// A hex FNV-1a 64 hash of [`runtime_sources`] and the Windows files, recorded
/// beside an installed archive so a compiler with a different runtime rebuilds it.
#[must_use]
pub fn runtime_hash() -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (name, text) in runtime_sources()
        .into_iter()
        .chain(WINDOWS_RUNTIME.iter().copied())
    {
        for byte in name.bytes().chain([0]).chain(text.bytes()).chain([0]) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

/// A target `shibac target add` installed.
#[derive(Debug, Clone)]
pub struct Installed {
    /// The runtime archive the target links with.
    pub archive: PathBuf,
    /// The C compiler, rendered as a command line.
    pub cc: String,
}

/// Build `libshiba_rt.a` for `target` into `targets_dir()/<triple>/` with the
/// target's own C compiler.
pub fn install_target(target: &Triple) -> Result<Installed, String> {
    let Some((program, leading)) = toolchain(target) else {
        return Err(format!(
            "no C compiler for `{target}`: put `{target}-cc` on PATH or set {}",
            target_cc_env(target)
        ));
    };
    install_into(
        target,
        &targets_dir().join(target.to_string()),
        &program,
        &leading,
    )
}

/// A unique staging directory removed on drop (never followed through a symlink).
struct Staging(PathBuf);

impl Staging {
    fn new(dir: &Path) -> Result<Self, String> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let parent = dir.parent().unwrap_or_else(|| Path::new("."));
        shiba_span::create_dir_all(parent).map_err(|why| format!("{}: {why}", parent.display()))?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = dir
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let stage = parent.join(format!(
            ".{name}.stage-{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&stage).map_err(|why| format!("{}: {why}", stage.display()))?;
        Ok(Self(stage))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        // `remove_dir_all` unlinks a symlink instead of following it.
        if std::fs::symlink_metadata(&self.0).is_ok() {
            retry_remove(|| std::fs::remove_dir_all(&self.0));
        }
    }
}

/// Run `remove` until it succeeds, at most 8 times: a scanner writing into a
/// tree mid-delete makes `remove_dir_all` fail with ENOTEMPTY and leak it.
fn retry_remove(mut remove: impl FnMut() -> std::io::Result<()>) -> bool {
    for attempt in 0..8u64 {
        if remove().is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10 * (attempt + 1)));
    }
    false
}

/// Build into a private staging dir, then rename archive and hash (hash last)
/// into `dir`; concurrent installers produce identical files, last rename wins.
fn install_into(
    target: &Triple,
    dir: &Path,
    program: &str,
    leading: &[String],
) -> Result<Installed, String> {
    let stage = Staging::new(dir)?;
    let build = stage.0.join("build");
    std::fs::create_dir(&build).map_err(|why| format!("{}: {why}", build.display()))?;
    let windows = is_windows(target);
    // `(source, object)`: the Windows runtime also builds its Win32 bodies.
    let mut units = Vec::new();
    for (name, text) in runtime_sources() {
        let source = build.join(name);
        std::fs::write(&source, text).map_err(|why| format!("{}: {why}", source.display()))?;
        units.push((source, build.join(format!("{name}.o"))));
    }
    if windows {
        for (name, text) in WINDOWS_RUNTIME {
            let source = build.join("win").join(name);
            let parent = source.parent().unwrap_or(&build);
            std::fs::create_dir_all(parent)
                .map_err(|why| format!("{}: {why}", parent.display()))?;
            std::fs::write(&source, text).map_err(|why| format!("{}: {why}", source.display()))?;
            if Path::new(name).extension().is_some_and(|ext| ext == "c") {
                units.push((source, build.join(format!("win_{name}.o"))));
            }
        }
    }
    let mut objects = Vec::new();
    for (source, object) in units {
        let mut args = leading.to_vec();
        args.push(String::from("-O2"));
        if windows {
            // As `build.rs` builds it: the stand-in POSIX headers, their names
            // renamed into the runtime's own, and the UCRT DLL.
            args.push(String::from("-I"));
            args.push(build.join("win/include").display().to_string());
            args.extend(
                ["-include", "shiba_posix_names.h", "-fms-runtime-lib=dll"].map(String::from),
            );
            args.push(String::from("-fno-omit-frame-pointer"));
        } else if target.architecture != Architecture::Wasm32 {
            args.push(String::from("-pthread"));
            // A panic in Cranelift code walks the frame-pointer chain
            // through the runtime's frames; LLVM code unwinds through them.
            args.push(String::from("-fno-omit-frame-pointer"));
            args.push(String::from("-funwind-tables"));
        }
        for flag in ["-c", "-o"] {
            args.push(flag.to_string());
        }
        args.push(object.display().to_string());
        args.push(source.display().to_string());
        run(program, args).map_err(reason)?;
        objects.push(object);
    }
    let built = stage.0.join("libshiba_rt.a");
    let mut args = vec![String::from("rcs"), built.display().to_string()];
    args.extend(objects.iter().map(|object| object.display().to_string()));
    run(&archiver(target), args).map_err(reason)?;
    let staged_hash = stage.0.join("runtime.hash");
    std::fs::write(&staged_hash, runtime_hash())
        .map_err(|why| format!("{}: {why}", staged_hash.display()))?;
    std::fs::create_dir_all(dir).map_err(|why| format!("{}: {why}", dir.display()))?;
    let archive = dir.join("libshiba_rt.a");
    for (from, to) in [
        (&built, &archive),
        (&staged_hash, &dir.join("runtime.hash")),
    ] {
        std::fs::rename(from, to)
            .map_err(|why| format!("{} -> {}: {why}", from.display(), to.display()))?;
    }
    let cc = if leading.is_empty() {
        program.to_string()
    } else {
        format!("{program} {}", leading.join(" "))
    };
    Ok(Installed { archive, cc })
}

/// A failed tool run, as one message.
fn reason(error: LinkError) -> String {
    let output = error.output.trim();
    if output.is_empty() {
        error.command
    } else {
        format!("{}\n{output}", error.command)
    }
}

/// What a link produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputKind {
    /// A runnable program; the runtime archive supplies its `main`.
    Exe,
    /// A shared library.
    Cdylib,
    /// An archive of the objects alone: a consumer links the runtime itself,
    /// so that its `main` cannot collide with the runtime's.
    Staticlib,
}

/// A link that did not succeed.
#[derive(Debug, Clone)]
pub struct LinkError {
    /// The command line, rendered into the diagnostic's message.
    pub command: String,
    /// The linker's stderr, or why it could not be run at all.
    pub output: String,
    /// The tool could not be started (`E1014`), as opposed to failing.
    pub unavailable: bool,
}

impl LinkError {
    /// The `E1010` diagnostic, with the linker's output as a note.
    #[must_use]
    pub fn diagnostic(&self) -> Diagnostic {
        if self.unavailable {
            Diagnostic::error(
                codes::E1014,
                Span::dummy(),
                format!(
                    "cannot run the C compiler `{}` ({}); install `cc` or set SHIBA_CC to one",
                    self.command, self.output
                ),
            )
        } else {
            // The linker's own words, not the command line: the command is
            // three kilobytes and the error is in the last line of its output.
            // Errors ahead of warnings, which may fill the first lines.
            let (warnings, errors): (Vec<&str>, Vec<&str>) = self
                .output
                .trim_end()
                .lines()
                .partition(|line| line.contains("warning:"));
            let detail = errors
                .into_iter()
                .chain(warnings)
                .take(20)
                .collect::<Vec<_>>()
                .join("\n");
            let message = if detail.is_empty() {
                // No linker output: `command` carries the advice itself, as in
                // "run `shibac target add <triple>`".
                format!("link failed: {}", self.command)
            } else {
                format!("link failed: {detail}")
            };
            let mut diag = Diagnostic::error(codes::E1010, Span::dummy(), message);
            if !detail.is_empty() {
                diag = diag.with_extra("output", self.command.clone());
            }
            diag
        }
    }
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "link failed: {}", self.command)
    }
}

impl std::error::Error for LinkError {}

/// The host target triple.
#[must_use]
pub fn host_triple() -> Triple {
    Triple::host()
}

/// The C compiler used to link: `$SHIBA_CC` when set, otherwise `cc` (on
/// Windows `clang`, which targets `x86_64-pc-windows-msvc` and links with the
/// MSVC tools), split on whitespace into the program and its leading arguments.
pub fn c_compiler() -> (String, Vec<String>) {
    let text = std::env::var("SHIBA_CC").unwrap_or_default();
    let mut words = text.split_whitespace().map(str::to_string);
    match words.next() {
        Some(program) => (program, words.collect()),
        None if cfg!(windows) => (windows_llvm_tool("clang"), Vec::new()),
        None => ("cc".to_string(), Vec::new()),
    }
}

/// Strip `exe` as `mode` says: `debuginfo` (debug sections) or
/// `symbols` (everything a run does not need). `none`, a wasm target, or a
/// missing `strip` tool keeps it as linked. `SHIBA_STRIP` names the tool.
pub fn strip(exe: &Path, mode: &str, target: &Triple) {
    // Windows keeps debug info in a `.pdb` beside the `.exe`: nothing to strip.
    if mode == "none" || target.architecture == Architecture::Wasm32 || is_windows(target) {
        return;
    }
    let apple = target.vendor == target_lexicon::Vendor::Apple;
    let flag = match (mode, apple) {
        ("debuginfo", true) => Some("-S"),
        ("debuginfo", false) => Some("--strip-debug"),
        (_, true) => None,
        (_, false) => Some("--strip-all"),
    };
    let tool = std::env::var_os("SHIBA_STRIP").unwrap_or_else(|| "strip".into());
    let mut command = Command::new(tool);
    command.args(flag).arg(exe);
    let _ = command.output();
}

/// Link `objects` into `out`, against the runtime archive and `libs`.
pub fn link(
    objects: &[PathBuf],
    out: &Path,
    kind: OutputKind,
    libs: &[String],
    target: &Triple,
) -> Result<(), LinkError> {
    let paths = |items: &[PathBuf]| -> Vec<String> {
        items
            .iter()
            .map(|item| item.display().to_string())
            .collect()
    };
    match kind {
        OutputKind::Staticlib => {
            // `ar r` keeps members a fresh list no longer names.
            let _ = std::fs::remove_file(out);
            let mut args = vec!["rcs".to_string(), out.display().to_string()];
            args.extend(paths(objects));
            run(&archiver(target), args)
        }
        OutputKind::Exe | OutputKind::Cdylib => {
            if target.architecture == Architecture::Wasm32 && toolchain(target).is_none() {
                return Err(LinkError {
                    command: format!("wasi-sdk for `{target}`"),
                    output: String::from(
                        "wasi-sdk not found: run `scripts/fetch-wasi-sdk.sh` or set WASI_SDK_PATH",
                    ),
                    unavailable: false,
                });
            }
            let archive = archive_for(target)?;
            if let (OutputKind::Exe, Some(flags)) = (kind, ld_libs(libs)) {
                if let Some(mut direct) = direct_ld(target) {
                    // Where `cc` puts them: after `-lm -lpthread`.
                    direct.tail.splice(2..2, flags);
                    let mut args = direct.args;
                    args.extend(ld_args(objects, &archive, out, &direct.tail));
                    match run(&direct.program, args) {
                        Err(error) if error.unavailable => {}
                        done => return done,
                    }
                }
            }
            let Some((program, mut full)) = toolchain(target) else {
                return Err(LinkError {
                    command: format!("cc for `{target}`"),
                    output: format!(
                        "no C compiler for `{target}`: put `{target}-cc` on PATH or set {}",
                        target_cc_env(target)
                    ),
                    unavailable: false,
                });
            };
            full.extend(link_args(
                objects,
                &archive,
                out,
                kind,
                libs,
                target,
                sanitize(),
            ));
            if is_windows(target) {
                full.extend(windows_builtins(&program, &full));
            }
            run(&program, full)
        }
    }
}

/// Direct `ld` invocation pieces for the host (macOS).
struct DirectLd {
    program: String,
    /// Arguments before the objects.
    args: Vec<String>,
    /// Arguments after the archive: `-lm -lpthread -lSystem` and the runtime.
    tail: Vec<String>,
}

/// The `libs` entry that makes a Windows program one without a console.
pub const NO_CONSOLE: &str = "-Wl,/SUBSYSTEM:WINDOWS";

/// A `libs` entry starting so is one `-L` argument, never split. The
/// NUL keeps any manifest or `pkg-config` string from spelling it.
pub const SEARCH_DIR: &str = "-L\0";

/// The flags in one `libs` entry: `shiba.toml` may give several in one string
/// (`-framework Foo`), and `pkg-config` gives one whose path has a space
/// (`-LC:/Program Files/...`), so a break is whitespace before a `-` only.
fn lib_words(lib: &str) -> Vec<String> {
    if let Some(path) = lib.strip_prefix(SEARCH_DIR) {
        return vec![format!("-L{path}")];
    }
    // The driver's own `.def` file: its path may hold a comma, which
    // `-Wl,` could not carry, or a space. Any other `-Xlinker` is split.
    if let Some(path) = lib.strip_prefix("-Xlinker /DEF:") {
        return vec!["-Xlinker".to_string(), format!("/DEF:{path}")];
    }
    let mut words: Vec<String> = Vec::new();
    for word in lib.split_whitespace() {
        match words.last_mut() {
            Some(last)
                if !word.starts_with('-') && last.starts_with('-') && word_continues(last) =>
            {
                last.push(' ');
                last.push_str(word);
            }
            _ => words.push(word.to_string()),
        }
    }
    words
}

/// The flags of one `libs` entry, a bare name included.
fn lib_flags(lib: &str) -> Vec<String> {
    if lib.starts_with('-') || lib.contains(char::is_whitespace) {
        lib_words(lib)
    } else {
        vec![format!("-l{lib}")]
    }
}

/// The directories `libs` tells the linker to look in.
#[must_use]
pub fn library_dirs(libs: &[String]) -> Vec<PathBuf> {
    (libs.iter().flat_map(|lib| lib_flags(lib)))
        .filter_map(|flag| flag.strip_prefix("-L").map(PathBuf::from))
        .collect()
}

/// Every file in the directories `libs` names that one of its `-l` names could
/// mean, the exact name included: `ld` on macOS takes `-lone.o` so, and `clang`
/// on Windows `-lone.lib`. The linker's own directories are not looked in.
#[must_use]
pub fn library_files(libs: &[String]) -> Vec<PathBuf> {
    let flags: Vec<String> = libs.iter().flat_map(|lib| lib_flags(lib)).collect();
    let mut files = Vec::new();
    for dir in library_dirs(libs) {
        for name in flags.iter().filter_map(|flag| flag.strip_prefix("-l")) {
            // GNU `ld` takes `-l:<file>` as it is.
            let name = name.strip_prefix(':').unwrap_or(name);
            let unix = ["a", "so", "dylib", "tbd", "dll.a"].map(|end| format!("lib{name}.{end}"));
            let windows = ["lib", "dll"].map(|end| format!("{name}.{end}"));
            let names = (unix.iter().chain(&windows)).map(String::as_str);
            let paths = names.chain([name]).map(|file| dir.join(file));
            files.extend(paths.filter(|path| path.is_file()));
        }
    }
    files.sort();
    files.dedup();
    files
}

/// Whether a word after `flag` is still its path: `-L` and `-I` take a path,
/// which may hold spaces; other flags (`-framework Foo`) take a separate word.
fn word_continues(flag: &str) -> bool {
    (flag.starts_with("-L") || flag.starts_with("-I")) && flag.len() > 2
}

/// `libs` as `ld` flags, when each is a bare name, `-l<name>` or `-L<dir>`:
/// anything else (`-framework`, `-Wl,…`, `-pthread`) is the `cc` driver's.
fn ld_libs(libs: &[String]) -> Option<Vec<String>> {
    let mut flags = Vec::new();
    for lib in libs {
        if lib.starts_with('-') || lib.contains(char::is_whitespace) {
            for flag in lib_words(lib) {
                let plain = flag.len() > 2 && (flag.starts_with("-l") || flag.starts_with("-L"));
                if !plain {
                    return None;
                }
                flags.push(flag);
            }
        } else {
            flags.push(format!("-l{lib}"));
        }
    }
    Some(flags)
}

fn ld_args(objects: &[PathBuf], archive: &Path, out: &Path, tail: &[String]) -> Vec<String> {
    let mut args = vec!["-o".to_string(), out.display().to_string()];
    args.extend(objects.iter().map(|item| item.display().to_string()));
    args.push(archive.display().to_string());
    args.extend(tail.iter().cloned());
    args
}

/// Link an executable with `ld` itself, skipping the `cc` driver (about 15 ms).
/// `None` keeps the `cc` path: not the macOS host, `SHIBA_LINK_DRIVER=cc`, a
/// sanitizer, a `SHIBA_CC` override, or a toolchain that could not be probed.
fn direct_ld(target: &Triple) -> Option<DirectLd> {
    if !cfg!(target_os = "macos")
        || !is_host(target)
        || sanitize()
        || std::env::var_os("SHIBA_LINK_DRIVER").is_some_and(|v| v == "cc")
        || std::env::var_os("SHIBA_CC").is_some_and(|v| !v.is_empty())
        || target_cc(target).is_some()
    {
        return None;
    }
    let arch = match target.architecture {
        Architecture::Aarch64(_) => "arm64",
        Architecture::X86_64 => "x86_64",
        _ => return None,
    };
    let [ld, sdk, sdk_version, min, rt] = apple_toolchain()?;
    let args: Vec<String> = [
        "-demangle",
        "-dynamic",
        "-arch",
        arch,
        "-platform_version",
        "macos",
        &min,
        &sdk_version,
        "-syslibroot",
        &sdk,
        "-L/usr/local/lib",
        "-dead_strip",
    ]
    .map(String::from)
    .into();
    let mut tail: Vec<String> = ["-lm", "-lpthread", "-lSystem"].map(String::from).into();
    if !rt.is_empty() {
        tail.push(rt);
    }
    Some(DirectLd {
        program: ld,
        args,
        tail,
    })
}

/// `[ld, sdk path, sdk version, minimum macOS, libclang_rt.osx.a or ""]`,
/// probed with `xcrun`/`sw_vers` (about 25 ms) and cached in
/// `~/Library/Caches/shiba` (owner-only) under a key naming the developer dir,
/// and in memory for a resident compiler's later links.
/// No Apple toolchain off Unix: the `cc` path links.
#[cfg(not(unix))]
fn apple_toolchain() -> Option<[String; 5]> {
    None
}

#[cfg(unix)]
fn apple_toolchain() -> Option<[String; 5]> {
    static HELD: std::sync::Mutex<Option<(String, [String; 5])>> = std::sync::Mutex::new(None);
    let key = format!(
        "{:?}|{:?}|{:?}",
        std::env::var_os("DEVELOPER_DIR"),
        std::env::var_os("MACOSX_DEPLOYMENT_TARGET"),
        std::fs::read_link("/var/db/xcode_select_link").ok()
    );
    let mut held = HELD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, found)) = held.as_ref().filter(|(held, _)| *held == key) {
        return Some(found.clone());
    }
    let found = probe_apple_toolchain(&key)?;
    *held = Some((key, found.clone()));
    Some(found)
}

/// [`apple_toolchain`] without the memory.
#[cfg(unix)]
fn probe_apple_toolchain(key: &str) -> Option<[String; 5]> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let owner = std::fs::metadata(&home).ok()?.uid();
    let dir = home.join("Library/Caches/shiba");
    let cache = dir.join("ld.cache");
    let dev = developer_dir();
    if let Some(v) = read_cache(&cache, key, owner, &dev) {
        return v.try_into().ok();
    }
    let probe = |program: &str, args: &[&str]| -> Option<String> {
        let out = Command::new(program).args(args).output().ok()?;
        let text = String::from_utf8(out.stdout).ok()?.trim().to_string();
        (out.status.success() && !text.is_empty()).then_some(text)
    };
    let ld = probe("xcrun", &["-f", "ld"])?;
    let sdk = probe("xcrun", &["--show-sdk-path"])?;
    let sdk_version = probe("xcrun", &["--show-sdk-version"])?;
    let min = std::env::var("MACOSX_DEPLOYMENT_TARGET")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| probe("sw_vers", &["-productVersion"]))?;
    let rt = Path::new(&ld)
        .parent()
        .and_then(Path::parent)
        .map(|usr| usr.join("lib/clang"))
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join("lib/darwin/libclang_rt.osx.a"))
        .find(|path| path.is_file())
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let all = [ld, sdk, sdk_version, min, rt];
    if all.iter().all(|v| !v.contains('\n')) {
        let _ = write_cache(&dir, &cache, &format!("{key}\n{}\n", all.join("\n")), owner);
    }
    Some(all)
}

/// What `xcode-select -p` prints, without running it.
#[cfg(unix)]
fn developer_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("DEVELOPER_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    std::fs::read_link("/var/db/xcode_select_link")
        .unwrap_or_else(|_| PathBuf::from("/Library/Developer/CommandLineTools"))
}

/// A regular file (not a link) owned by `owner` that no one else can write.
#[cfg(unix)]
fn trusted(path: &Path, owner: u32) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_file() && m.uid() == owner && m.mode() & 0o022 == 0)
}

/// The cached probe, or `None` on any doubt: an untrusted file or directory, a
/// different key, an `ld` that is not an executable under `dev`, `/usr/bin`, `CommandLineTools` or `Xcode.app`.
#[cfg(unix)]
fn read_cache(cache: &Path, key: &str, owner: u32, dev: &Path) -> Option<Vec<String>> {
    let dir_ok = cache
        .parent()
        .and_then(|d| std::fs::symlink_metadata(d).ok())
        .is_some_and(|m| m.is_dir() && m.uid() == owner && m.mode() & 0o022 == 0);
    if !dir_ok || !trusted(cache, owner) {
        return None;
    }
    let text = std::fs::read_to_string(cache).ok()?;
    let mut lines = text.lines();
    if lines.next() != Some(key) {
        return None;
    }
    let v: Vec<String> = lines.map(String::from).collect();
    let ld = Path::new(v.first()?);
    let allowed = ld.is_absolute()
        && ld
            .components()
            .all(|c| !matches!(c, std::path::Component::ParentDir))
        && (ld.starts_with(dev)
            || ld.starts_with("/usr/bin")
            || ld.starts_with("/Library/Developer/CommandLineTools")
            || ld.starts_with("/Applications/Xcode.app/Contents/Developer"));
    let exec = std::fs::metadata(ld).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0);
    (v.len() == 5 && allowed && exec && Path::new(&v[1]).is_dir()).then_some(v)
}

/// Write the cache through a new `0o600` temp file in a `0o700` directory.
#[cfg(unix)]
fn write_cache(dir: &Path, cache: &Path, text: &str, owner: u32) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let m = std::fs::symlink_metadata(dir)?;
    if !m.is_dir() || m.uid() != owner || m.mode() & 0o022 != 0 {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    let tmp = dir.join(format!("ld.{}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(text.as_bytes())?;
    std::fs::rename(&tmp, cache).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// The C compiler's arguments for an `Exe` or `Cdylib` link, after its own.
#[must_use]
pub fn link_args(
    objects: &[PathBuf],
    archive: &Path,
    out: &Path,
    kind: OutputKind,
    libs: &[String],
    target: &Triple,
    sanitize: bool,
) -> Vec<String> {
    let wasm = target.architecture == Architecture::Wasm32;
    let mut args = Vec::new();
    if kind == OutputKind::Cdylib {
        args.push(shared_flag(target).to_string());
    }
    if sanitize {
        args.push("-fsanitize=address,undefined".to_string());
    }
    // A partitioned release object keeps bodies every caller inlined.
    if kind == OutputKind::Exe && target.vendor == target_lexicon::Vendor::Apple {
        args.push("-Wl,-dead_strip".to_string());
    }
    if wasm {
        // `main(argc, argv)` is `__main_argc_argv` on wasm and crt1 refers to it
        // only weakly, so nothing else pulls `entry.o` out of the archive.
        args.push("-Wl,--undefined=__main_argc_argv".to_string());
        args.push("-Wl,-z,stack-size=8388608".to_string());
        // A signature mismatch is only a warning, and the call then traps.
        args.push("-Wl,--fatal-warnings".to_string());
    }
    args.extend(objects.iter().map(|item| item.display().to_string()));
    args.push(archive.display().to_string());
    if is_windows(target) {
        args.extend(WINDOWS_LIBS.map(String::from));
        // The runtime is built against the DLL CRT (`-fms-runtime-lib=dll`,
        // build.rs), but a clang link asks for the static one
        // (`-defaultlib:libcmt`) whatever that flag says, and `lld-link`, clang
        // 23's default linker, then cannot meet the runtime's
        // `__declspec(dllimport)` references. Name the DLL CRT instead.
        args.push("-Wl,-nodefaultlib:libcmt".to_string());
        args.push("-Wl,-defaultlib:msvcrt".to_string());
        // No link timestamp in the PE header: the same inputs give the same
        // bytes, as incremental builds (and their tests) expect.
        args.push("-Wl,/Brepro".to_string());
        // The main thread's stack: 8 MiB as on Linux and macOS (and as every
        // spawned thread gets), not Windows' 1 MiB default.
        if kind == OutputKind::Exe {
            args.push("-Wl,/STACK:8388608".to_string());
            if !libs.iter().any(|lib| lib == NO_CONSOLE) {
                args.push("-Wl,/SUBSYSTEM:CONSOLE".to_string());
            }
            // `main` is in the archive, where `link.exe` does not look for it
            // to choose an entry point; without a console it wants `WinMain`.
            args.push("-Wl,/ENTRY:mainCRTStartup".to_string());
        }
        // The import library, by default `<name>.lib`, which is the static library's name. A
        // program has one too when its C code exports something.
        // `-Xlinker`, not `-Wl,`: the path may hold a comma.
        args.push("-Xlinker".to_string());
        args.push(format!("/IMPLIB:{}.lib", out.display()));
    } else {
        args.push("-lm".to_string());
        if !wasm {
            args.push("-lpthread".to_string());
        }
    }
    args.extend(libs.iter().flat_map(|lib| lib_flags(lib)));
    args.push("-o".to_string());
    args.push(out.display().to_string());
    args
}

/// The runtime archive a link of `target` carries: the host's own, or the one
/// `shibac target add` built for a cross target.
fn archive_for(target: &Triple) -> Result<PathBuf, LinkError> {
    if is_host(target) {
        return runtime_archive().ok_or_else(|| LinkError {
            command: String::from("cc (no runtime archive)"),
            output: String::from(
                "`libshiba_rt.a` is not beside the compiler, not at its build path, \
                 and `SHIBA_RT_ARCHIVE` is unset",
            ),
            unavailable: false,
        });
    }
    if let Some(archive) = cross_archive(target) {
        return Ok(archive);
    }
    // wasm32 needs only wasi-sdk, so a missing or stale archive is built here.
    if target.architecture == Architecture::Wasm32 && wasi_sdk().is_some() {
        return install_target(target)
            .map(|installed| installed.archive)
            .map_err(|output| LinkError {
                command: format!("shibac target add {target}"),
                output,
                unavailable: false,
            });
    }
    Err(LinkError {
        command: format!("no runtime archive for `{target}`; run `shibac target add {target}`"),
        output: String::new(),
        unavailable: false,
    })
}

/// The flag that asks a C compiler for a shared library.
/// The file name a link of `kind` writes for the package `package`.
#[must_use]
pub fn output_name(package: &str, kind: OutputKind, target: &Triple) -> String {
    match kind {
        // target-lexicon gives `wasm32-wasip1` an ELF binary format.
        OutputKind::Exe if target.architecture == Architecture::Wasm32 => {
            format!("{package}.wasm")
        }
        OutputKind::Exe if is_windows(target) => format!("{package}.exe"),
        OutputKind::Exe => package.to_string(),
        OutputKind::Staticlib if is_windows(target) => format!("{package}.lib"),
        OutputKind::Staticlib => format!("lib{package}.a"),
        OutputKind::Cdylib if is_windows(target) => format!("{package}.dll"),
        OutputKind::Cdylib if target.binary_format == BinaryFormat::Macho => {
            format!("lib{package}.dylib")
        }
        OutputKind::Cdylib => format!("lib{package}.so"),
    }
}

fn shared_flag(target: &Triple) -> &'static str {
    if target.binary_format == BinaryFormat::Macho {
        "-dynamiclib"
    } else {
        "-shared"
    }
}

/// Run one tool, turning a non-zero exit or a missing tool into `LinkError`.
fn run(program: &str, args: Vec<String>) -> Result<(), LinkError> {
    let command = if args.is_empty() {
        program.to_string()
    } else {
        format!("{program} {}", args.join(" "))
    };
    let error = |output: String, unavailable: bool| LinkError {
        command: command.clone(),
        output,
        unavailable,
    };
    match Command::new(program).args(&args).output() {
        Ok(output) if output.status.success() => Ok(()),
        // `link.exe` names what is missing on stdout.
        Ok(output) => Err(error(
            [&output.stdout, &output.stderr]
                .map(|text| String::from_utf8_lossy(text))
                .concat(),
            false,
        )),
        Err(why) => Err(LinkError {
            command: program.to_string(),
            output: why.to_string(),
            unavailable: true,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Every file under `dir`, as a path relative to `root` with `/`.
    fn files_under(root: &Path, dir: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(dir).expect("read_dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                files_under(root, &path, found);
            } else {
                let relative = path.strip_prefix(root).expect("under root");
                found.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }

    #[test]
    fn a_library_is_found_by_its_names_and_by_the_exact_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in ["libone.a", "one.lib", "one.o", "libtwo.a"] {
            std::fs::write(dir.path().join(name), "").expect("write");
        }
        let found = |lib: &str| -> Vec<String> {
            let search = format!("{SEARCH_DIR}{}", dir.path().display());
            (library_files(&[search, lib.to_string()]).iter())
                .map(|path| path.file_name().expect("a name").display().to_string())
                .collect()
        };
        assert_eq!(found("one"), ["libone.a", "one.lib"]);
        assert_eq!(found("-lone.o"), ["one.o"]);
        assert_eq!(found("one.lib"), ["one.lib"]);
        assert_eq!(found("-l:libtwo.a"), ["libtwo.a"]);
        assert_eq!(found("-framework one"), [""; 0]);
    }

    #[test]
    fn the_embedded_windows_runtime_is_every_file_in_the_win_directory() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/shiba_rt/win");
        let mut on_disk = Vec::new();
        files_under(&root, &root, &mut on_disk);
        on_disk.sort();
        let mut embedded: Vec<String> = WINDOWS_RUNTIME
            .iter()
            .map(|(name, _)| (*name).to_string())
            .collect();
        embedded.sort();
        assert_eq!(embedded, on_disk);
    }

    #[test]
    fn a_def_file_is_one_argument_and_other_xlinker_flags_are_split() {
        assert_eq!(
            lib_words("-Xlinker /DEF:C:/a,b c/x.def"),
            ["-Xlinker", "/DEF:C:/a,b c/x.def"]
        );
        // A build script's own `-Xlinker` may be followed by more flags.
        assert_eq!(
            lib_words("-Xlinker /OPT:REF -luser32"),
            ["-Xlinker", "/OPT:REF", "-luser32"]
        );
    }

    #[test]
    fn a_library_path_with_a_space_stays_one_flag() {
        assert_eq!(
            lib_words("-LC:/Program Files/OpenSSL-Win64/lib"),
            ["-LC:/Program Files/OpenSSL-Win64/lib"]
        );
        assert_eq!(lib_words("-framework Security"), ["-framework", "Security"]);
        let dir = format!("{SEARCH_DIR}/a -Wl,-x");
        assert_eq!(lib_words(&dir), ["-L/a -Wl,-x"]);
        assert_eq!(lib_words("-L/opt/lib -lssl"), ["-L/opt/lib", "-lssl"]);
    }

    #[test]
    fn built_archive_resolves_under_the_binarys_profile_dir() {
        let root = std::env::temp_dir().join(format!("shiba-link-{}", std::process::id()));
        let out = root.join("release/build/shiba_link-h/out");
        fs::create_dir_all(&out).unwrap();
        fs::create_dir_all(root.join("release/deps")).unwrap();
        fs::write(out.join("libshiba_rt.a"), "").unwrap();
        let rel = "build/shiba_link-h/out/libshiba_rt.a";
        for exe_dir in ["release", "release/deps"] {
            let got = from_profile(&root.join(exe_dir), rel);
            assert_eq!(got, Some(out.join("libshiba_rt.a")), "{exe_dir}");
        }
        assert_eq!(from_profile(&root.join("other"), rel), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_link_error_comes_before_the_warnings() {
        let mut output: String = (0..30)
            .map(|at| format!("ld: warning: no platform load command found in 'app.{at}.o'\n"))
            .collect();
        output
            .push_str("Undefined symbols for architecture arm64:\n  \"STOP\", referenced from:\n");
        let error = LinkError {
            command: "cc".to_string(),
            output,
            unavailable: false,
        };
        let message = error.diagnostic().message;
        assert!(
            message.starts_with("link failed: Undefined symbols"),
            "{message}"
        );
        assert!(message.contains("\"STOP\""), "{message}");
    }

    #[test]
    fn ld_takes_names_and_search_paths_only() {
        let libs =
            |items: &[&str]| -> Vec<String> { items.iter().map(|s| (*s).to_string()).collect() };
        assert_eq!(ld_libs(&[]), Some(vec![]));
        assert_eq!(
            ld_libs(&libs(&["z", "-L/opt/lib -lssl", "-lcrypto"])),
            Some(libs(&["-lz", "-L/opt/lib", "-lssl", "-lcrypto"]))
        );
        assert_eq!(ld_libs(&libs(&["-framework Security"])), None);
        assert_eq!(ld_libs(&libs(&["-Wl,-rpath,/x"])), None);
        assert_eq!(ld_libs(&libs(&["-pthread"])), None);
    }

    #[test]
    fn output_name_is_decided_by_the_target() {
        let wasm: Triple = "wasm32-wasip1".parse().unwrap();
        let linux: Triple = "x86_64-unknown-linux-gnu".parse().unwrap();
        assert_eq!(output_name("hello", OutputKind::Exe, &wasm), "hello.wasm");
        assert_eq!(output_name("hello", OutputKind::Exe, &linux), "hello");
        assert_eq!(
            output_name("hello", OutputKind::Cdylib, &linux),
            "libhello.so"
        );
        assert_eq!(
            output_name("hello", OutputKind::Staticlib, &wasm),
            "libhello.a"
        );
    }

    #[test]
    fn link_args_for_wasm32() {
        let wasm: Triple = "wasm32-wasip1".parse().unwrap();
        let args = link_args(
            &[PathBuf::from("hello.o")],
            Path::new("rt.a"),
            Path::new("hello.wasm"),
            OutputKind::Exe,
            &[],
            &wasm,
            false,
        );
        assert_eq!(
            args,
            [
                "-Wl,--undefined=__main_argc_argv",
                "-Wl,-z,stack-size=8388608",
                "-Wl,--fatal-warnings",
                "hello.o",
                "rt.a",
                "-lm",
                "-o",
                "hello.wasm",
            ]
        );
        let linux: Triple = "x86_64-unknown-linux-gnu".parse().unwrap();
        let args = link_args(
            &[PathBuf::from("hello.o")],
            Path::new("rt.a"),
            Path::new("hello"),
            OutputKind::Exe,
            &[String::from("z")],
            &linux,
            false,
        );
        assert_eq!(
            args,
            ["hello.o", "rt.a", "-lm", "-lpthread", "-lz", "-o", "hello"]
        );
    }

    #[test]
    fn wasi_sdk_is_looked_up_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for sdk in [
            root.join("env"),
            root.join("shiba").join("wasi-sdk"),
            root.join("home").join(".shiba").join("wasi-sdk"),
        ] {
            fs::create_dir_all(sdk.join("bin")).unwrap();
            fs::write(sdk.join("bin").join("clang"), "").unwrap();
        }
        let os = |name: &str| Some(root.join(name).into_os_string());
        assert_eq!(
            wasi_sdk_from(os("env"), os("shiba"), os("home")),
            Some(root.join("env"))
        );
        assert_eq!(
            wasi_sdk_from(None, os("shiba"), os("home")),
            Some(root.join("shiba").join("wasi-sdk"))
        );
        assert_eq!(
            wasi_sdk_from(Some(OsString::new()), None, os("home")),
            Some(root.join("home").join(".shiba").join("wasi-sdk"))
        );
        assert_eq!(wasi_sdk_from(os("missing"), os("shiba"), os("home")), None);
        assert_eq!(wasi_sdk_from(None, None, None), None);
    }

    #[test]
    fn staging_removal_retries_a_transient_failure() {
        let mut calls = 0;
        let done = retry_remove(|| {
            calls += 1;
            if calls < 3 {
                Err(std::io::ErrorKind::DirectoryNotEmpty.into())
            } else {
                Ok(())
            }
        });
        assert!(done && calls == 3);
        assert!(!retry_remove(|| Err(
            std::io::ErrorKind::PermissionDenied.into()
        )));
    }

    #[test]
    fn concurrent_installs_leave_a_valid_archive() {
        let Some(sdk) = wasi_sdk() else { return };
        let target: Triple = "wasm32-wasip1".parse().unwrap();
        let (program, leading) = toolchain(&target).expect("wasi cc");
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("targets").join("wasm32-wasip1");
        std::thread::scope(|scope| {
            let jobs: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| install_into(&target, &dir, &program, &leading)))
                .collect();
            for job in jobs {
                job.join().unwrap().expect("install");
            }
        });
        let archive = current_archive(&dir).expect("fresh archive");
        let prefix = std::env::var_os("LLVM_SYS_231_PREFIX").map(PathBuf::from);
        let nm = [
            Some(sdk.clone()),
            prefix,
            Some("/opt/homebrew/opt/llvm".into()),
        ]
        .into_iter()
        .flatten()
        .map(|root| root.join("bin").join("llvm-nm"))
        .find(|path| path.is_file());
        if let Some(nm) = nm {
            let out = Command::new(nm).arg(&archive).output().expect("llvm-nm");
            assert!(String::from_utf8_lossy(&out.stdout).contains("shiba_rt_panic"));
        }
        let left: Vec<_> = fs::read_dir(root.path().join("targets")).unwrap().collect();
        assert_eq!(left.len(), 1, "staging dirs cleaned: {left:?}");
    }

    #[test]
    fn wasm32_compiles_with_the_wasi_sdk_clang() {
        let sdk = Path::new("/sdk");
        let (program, args) = wasi_cc(sdk);
        assert_eq!(program, sdk.join("bin").join("clang").display().to_string());
        assert_eq!(
            args,
            [
                String::from("--target=wasm32-wasip1"),
                format!(
                    "--sysroot={}",
                    sdk.join("share").join("wasi-sysroot").display()
                ),
            ]
        );
    }

    #[test]
    fn an_archive_with_a_stale_hash_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("libshiba_rt.a"), "").unwrap();
        assert_eq!(current_archive(root), None, "no hash file");
        fs::write(root.join("runtime.hash"), "0000000000000000\n").unwrap();
        assert_eq!(current_archive(root), None, "a stale hash");
        fs::write(root.join("runtime.hash"), runtime_hash()).unwrap();
        assert_eq!(current_archive(root), Some(root.join("libshiba_rt.a")));
        assert_eq!(runtime_hash().len(), 16);
    }

    /// Whether a tool is on `PATH`, so a test that needs it can skip.
    fn available(program: &str) -> bool {
        Command::new(program)
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
    }

    /// Compile `source` into `name.o`, or `None` when there is no C compiler.
    fn object(dir: &Path, source: &str) -> Option<PathBuf> {
        if !available("cc") {
            return None;
        }
        let input = dir.join("input.c");
        fs::write(&input, source).expect("write the C source");
        let object = dir.join("input.o");
        let status = Command::new("cc")
            .arg("-c")
            .arg(&input)
            .arg("-o")
            .arg(&object)
            .status()
            .expect("run cc");
        assert!(status.success(), "cc -c failed");
        Some(object)
    }

    #[test]
    fn an_executable_runs_against_the_runtime() {
        let dir = tempfile::tempdir().expect("tempdir");
        let Some(object) = object(dir.path(), "void _S_shiba_main(void) {}\n") else {
            return;
        };
        let out = dir.path().join("program");
        link(&[object], &out, OutputKind::Exe, &[], &Triple::host()).expect("link the executable");
        let status = Command::new(&out).status().expect("run the program");
        assert!(status.success(), "the runtime's main must return 0");
    }

    #[test]
    fn a_staticlib_holds_the_objects_without_the_runtime() {
        let dir = tempfile::tempdir().expect("tempdir");
        let Some(object) = object(dir.path(), "int answer(void) { return 42; }\n") else {
            return;
        };
        let out = dir.path().join("libanswer.a");
        link(&[object], &out, OutputKind::Staticlib, &[], &Triple::host())
            .expect("build the archive");
        let bytes = fs::read(&out).expect("read the archive");
        assert!(bytes.starts_with(b"!<arch>\n"), "an ar archive's magic");
        assert!(
            !bytes.windows(6).any(|window| window == b"shiba_"),
            "a staticlib must not pull in the runtime"
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn the_host_links_with_ld_directly_unless_forced_to_cc() {
        if std::env::var_os("SHIBA_CC").is_none() && std::env::var_os("SHIBA_LINK_DRIVER").is_none()
        {
            let direct = direct_ld(&Triple::host()).expect("ld is probed on a mac");
            assert!(direct.program.ends_with("/ld"), "{}", direct.program);
            assert!(direct.tail.contains(&"-lSystem".to_string()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_ld_cache_is_trusted_only_when_private_and_in_the_toolchain() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("c");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let owner = fs::metadata(&dir).unwrap().uid();
        let cache = dir.join("ld.cache");
        let dev = Path::new("/nonexistent/dev");
        let sdk = tmp.path().display();
        let write = |ld: &str, mode: u32| {
            let _ = fs::remove_file(&cache);
            fs::write(&cache, format!("k\n{ld}\n{sdk}\n1\n1\n\n")).unwrap();
            fs::set_permissions(&cache, fs::Permissions::from_mode(mode)).unwrap();
        };
        write("/usr/bin/true", 0o600);
        let found = if Path::new("/usr/bin/true").is_file() {
            Some(5)
        } else {
            None
        };
        assert_eq!(read_cache(&cache, "k", owner, dev).map(|v| v.len()), found);
        write("/usr/bin/true", 0o666);
        assert!(
            read_cache(&cache, "k", owner, dev).is_none(),
            "world-writable"
        );
        write("/bin/echo", 0o600);
        assert!(
            read_cache(&cache, "k", owner, dev).is_none(),
            "ld outside the toolchain"
        );
        write("/usr/bin/../bin/true", 0o600);
        assert!(
            read_cache(&cache, "k", owner, dev).is_none(),
            "dot-dot path"
        );
        write("/usr/bin/true", 0o600);
        assert!(
            read_cache(&cache, "other", owner, dev).is_none(),
            "key mismatch"
        );
        assert!(
            read_cache(&cache, "k", owner + 1, dev).is_none(),
            "foreign owner"
        );
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            read_cache(&cache, "k", owner, dev).is_none(),
            "open directory"
        );
    }

    /// Only what says where headers are is taken from the C compiler's arguments.
    #[test]
    fn a_header_is_read_with_the_targets_arguments() {
        let args = |target: &str, host: &str, cc: &str| {
            let words: Vec<String> = cc.split_whitespace().map(str::to_string).collect();
            let triple = |text: &str| text.parse().expect("a triple");
            header_args_from(&triple(target), &triple(host), &words).join(" ")
        };
        let (msvc, linux) = ("x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu");
        let (arm, mac) = ("aarch64-unknown-linux-gnu", "aarch64-apple-darwin");
        for (target, host, cc, wanted) in [
            (
                msvc,
                linux,
                "",
                "--target=x86_64-pc-windows-msvc -nostdlibinc",
            ),
            (
                msvc,
                mac,
                "-isystem /a -O3 -I/b -o x -fuse-ld=lld -DX",
                "--target=x86_64-pc-windows-msvc -nostdlibinc -isystem /a -I/b",
            ),
            (
                linux,
                mac,
                "--sysroot=/s -lfoo",
                "--target=x86_64-unknown-linux-gnu --sysroot=/s",
            ),
            (
                mac,
                linux,
                "-isysroot /sdk",
                "--target=aarch64-apple-darwin -isysroot /sdk",
            ),
            // A flag without its directory says nothing.
            (
                linux,
                mac,
                "-Xclang -isystem -Xclang /a -iquote /q -isystem",
                "--target=x86_64-unknown-linux-gnu -nostdlibinc -isystem /a -iquote /q",
            ),
            // Another processor, the same system.
            (
                arm,
                linux,
                "",
                "--target=aarch64-unknown-linux-gnu -nostdlibinc",
            ),
            (
                "riscv64gc-unknown-linux-gnu",
                linux,
                "",
                "--target=riscv64-unknown-linux-gnu -nostdlibinc",
            ),
            ("x86_64-apple-darwin", mac, "-arch x86_64", "-arch x86_64"),
            (mac, "x86_64-apple-darwin", "", "-arch arm64"),
        ] {
            assert_eq!(args(target, host, cc), wanted, "{target} on {host}");
        }
        assert!(header_args(&Triple::host()).is_empty());
        let said = "Target: x86_64-linux-gnu\nx\n#include \"...\" search starts here:\n#include <...> search starts here:\n \
                    /a b/include\n /S/Frameworks (framework directory)\nEnd of search list.\n# 1\n";
        let listed =
            |text: &str, target: &str| listed_header_dirs(text, &target.parse().expect("a triple"));
        assert_eq!(listed(said, linux), ["/a b/include"]);
        assert_eq!(listed(said, arm), ["/a b/include"]);
        // This machine's compiler, named without a `--target`.
        assert!(listed(said, msvc).is_empty());
        for (its, target) in [
            ("wasm32-unknown-wasi", "wasm32-wasip1"),
            ("arm64-apple-macosx11.0.0", mac),
            ("arm64-apple-darwin25.0.0", mac),
            ("arm64-apple-ios17.0", "aarch64-apple-ios"),
        ] {
            let said = said.replace("x86_64-linux-gnu", its);
            assert_eq!(listed(&said, target), ["/a b/include"], "{its}");
        }
        // The end is in the user's language where `LC_ALL` does nothing.
        let german = said.replace("End of search list", "Ende der Suchliste");
        assert_eq!(listed(&german, linux), ["/a b/include"]);
        assert!(listed("no such option", linux).is_empty());
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("limits.h"), "").expect("limits.h");
        assert!(is_compilers_own(dir.path()));
        std::fs::write(dir.path().join("stdio.h"), "").expect("stdio.h");
        assert!(!is_compilers_own(dir.path()));
    }

    #[test]
    fn a_failed_link_reports_the_linker_output() {
        let dir = tempfile::tempdir().expect("tempdir");
        let out = dir.path().join("program");
        let missing = dir.path().join("missing.o");
        let error = link(&[missing], &out, OutputKind::Exe, &[], &Triple::host())
            .expect_err("a missing object must fail the link");
        let diag = error.diagnostic();
        assert_eq!(diag.code.as_str(), "E1010");
        assert!(
            !error.output.is_empty(),
            "the linker's stderr must be captured"
        );
        assert!(!out.exists(), "a failed link writes no output");
    }
}
