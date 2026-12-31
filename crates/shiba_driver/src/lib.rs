//! The compiler session: runs every pass over a package.

/// A stderr line erases the progress line first, and it is redrawn after.
macro_rules! eprintln {
    ($($arg:tt)*) => {
        shiba_diag::progress::eprint_line(&format!($($arg)*))
    };
}

pub mod ccache;
mod codegen;
mod export;
mod graph;
mod headers;
mod incremental;
mod index;
mod layout;
mod lazy;
mod memstats;
mod native;
mod parses;
mod partial;
mod python;
pub mod reaching;
mod replay;
mod resident;
mod shared;
mod source;
mod std_front;
mod store;

#[cfg(test)]
mod tests;

pub use incremental::{content_key, know_compiler, Key};
pub use index::{Holds, IndexEntry, Made, Shape};
pub use parses::ParseCache;
pub use resident::{Held, Resident, ResidentStats};
pub use shared::{StdCache, StdCacheStats};
pub use shiba_codegen_llvm::Gate;
pub use shiba_typeck::{idiom_contract, IdiomContract};
pub use source::{PackageFile, PackageSource};
pub use std_front::StdFront;

use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast as ast;
use shiba_borrowck::{check_body_full, elaborate, elaborate_keeping};
use shiba_codegen::{codegen_package, Options as CodegenOptions};
use shiba_diag::{codes, render_human, render_json, Diagnostic, ErrorSink, Fix, Severity};
use shiba_fmt::{format_file, is_canonical};
use shiba_hir::{DefId, DefKind, Package, PkgId};
use shiba_lexer::tokenize;
use shiba_link::{link, OutputKind};
use shiba_mono::{
    collect_instances_from, collect_instances_lazy, collect_recording, Elaborated, Provided,
    Recorded, Use,
};
use shiba_parser::parse_file;
use shiba_resolve::{
    collect_borrowed, collect_laid_out, resolve_again, resolve_from_std, resolve_recorded,
    ModulePath, Roots, StdLayout, StdSnapshot,
};
use shiba_sir::{lower_body, Body};
use shiba_span::{FileId, SourceMap, Span};
use shiba_typeck::{typeck_body, ClosureKind, GlobalCtxt};
use shiba_types::{TyFlags, TyKind};
use target_lexicon::{Architecture, OperatingSystem, Triple};

/// What a compilation should produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Emit {
    /// Stop after checking: no code is generated.
    Check,
    /// Write one object file per package.
    Object,
    /// Write an executable.
    Exe,
    /// Write a shared library.
    Cdylib,
    /// Write an archive of the objects alone.
    Staticlib,
    /// Write a shared library plus a Python `ctypes` module (SPEC §8.6).
    Python,
    /// Write a shared library plus a Rust `-sys` crate (SPEC §8.6).
    Rust,
    /// Print the parsed and formatted source.
    Ast,
    /// Print the SIR of every body.
    Sir,
}

/// How diagnostics are rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagFormat {
    /// The human form of SPEC §11.2.
    Human,
    /// One JSON object per diagnostic.
    Json,
    /// A line or two each, and those that say the same only once.
    Short,
}

/// The optimization profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Unoptimized, with checks.
    Debug,
    /// Optimized.
    Release,
}

/// What one compilation produced.
#[derive(Debug, Clone, Default)]
pub struct Artifacts {
    /// The object file, when the emit mode asks for one.
    pub object: Option<PathBuf>,
    /// The linked executable or library, when the emit mode asks for one.
    pub output: Option<PathBuf>,
    /// Text the emit mode prints instead of producing a file.
    pub text: Option<String>,
    /// Further files the emit mode wrote, such as a C header.
    pub extra: Vec<PathBuf>,
}

/// Why a compilation stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Aborted {
    /// The package had errors, which are in the session's diagnostics.
    Diagnostics(usize),
    /// The compiler could not run at all, such as a source file that cannot be
    /// read.
    Internal(String),
}

impl Aborted {
    /// How many diagnostics the failure stands for.
    #[must_use]
    pub fn errors(&self) -> usize {
        match self {
            Aborted::Diagnostics(count) => *count,
            Aborted::Internal(_) => 0,
        }
    }
}

impl fmt::Display for Aborted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Aborted::Diagnostics(1) => write!(f, "1 error"),
            Aborted::Diagnostics(count) => write!(f, "{count} errors"),
            Aborted::Internal(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for Aborted {}

/// Everything a session needs to know before it starts.
#[derive(Debug, Clone)]
pub struct Options {
    /// The package root: `src/` below it holds the sources.
    pub root: PathBuf,
    /// Where objects and binaries are written.
    pub out_dir: PathBuf,
    pub profile: Profile,
    /// The target to emit for.
    pub target: Triple,
    /// Where `std` lives, when it is compiled with the package.
    pub std_path: Option<PathBuf>,
    pub emit: Emit,
    pub diag_format: DiagFormat,
    /// Whether the CLI's JSON envelope is in use; diagnostics are still
    /// rendered by [`Options::diag_format`].
    pub json: bool,
    /// Reject source that is not in canonical form (`E0901`).
    pub strict: bool,
    /// What `#[cfg(...)]` asks about this compilation.
    pub config: shiba_resolve::cfg::Config,
    /// Keep going past errors that stop a normal compilation, so the editor's
    /// index still covers the parts of the package that are well formed.
    pub tolerant: bool,
    /// Stop reporting errors after this many.
    pub error_limit: usize,
    /// The C libraries `[dependencies.c]` names (SPEC §8.1).
    pub c_deps: Vec<shiba_pkg::CDep>,
    /// The Go packages `[dependencies.go]` names (SPEC §8.5).
    pub go_deps: Vec<shiba_pkg::FFIDep>,
    /// The Zig sources `[dependencies.zig]` names (SPEC §8.5).
    pub zig_deps: Vec<shiba_pkg::FFIDep>,
    /// The Rust crates `[dependencies.rust]` names (SPEC §8.3).
    pub rust_deps: Vec<shiba_pkg::RustDep>,
    /// The icon, version block and manifest `[windows]` gives a program (SPEC §12.2).
    pub windows: Option<shiba_pkg::WindowsResources>,
    /// Run `build.shiba` without a sandbox, which a machine without
    /// `sandbox-exec` or `bwrap` needs.
    pub allow_unsandboxed_build: bool,
    /// The `build.shiba` of every dependency package in the graph, root
    /// last excluded: each one's `shiba:link-lib`/`link-search`
    /// directives reach this build's link, as a dependency's
    /// `[dependencies.c]` does. The root package's own script is at
    /// `root`; a script here need not exist. With each, the features its
    /// package has on, which are the script's too.
    pub build_scripts: Vec<(PathBuf, Vec<String>)>,
    /// Whether the root package's own `build.shiba` runs.
    pub root_script: bool,
    /// The `[profile.<name>]` table for the profile in use, whose `backend`
    /// and `lto` say which code generator to run and how to optimize it.
    pub profile_spec: Option<shiba_pkg::ProfileSpec>,
    /// Keep the cache in `<out_dir>/.incremental` (docs/architecture.md, Incremental builds). Off by
    /// default, so a test with a relative `out_dir` never writes one.
    pub incremental: bool,
    /// With `incremental`, a build that reads the bytes the last one
    /// read replays its report and artifacts. Off by default, so a test that
    /// builds twice sees two builds.
    pub replay: bool,
    /// Whether the reader is shown this build's warnings. The next build folds a
    /// replayed warning into a count because the reader has seen it, so a
    /// build that withholds them (`--errors-only`) must not claim that. On by
    /// default: a caller that does not filter prints them.
    pub warnings_shown: bool,
    /// With `SHIBA_SHARED_CACHE` unset, share unit objects through the
    /// per-user default store. Off by default, so a library caller (a test)
    /// never reads or writes one; a set variable is honoured either way.
    pub shared_store: bool,
    /// Asked with the key of what the backend is given (LLVM's module
    /// before its passes, else the link inputs); a no stops the build there.
    pub gate: Option<Gate>,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            root: PathBuf::from("."),
            out_dir: PathBuf::from("target/shiba"),
            profile: Profile::Debug,
            target: Triple::host(),
            std_path: None,
            emit: Emit::Exe,
            diag_format: DiagFormat::Human,
            json: false,
            strict: false,
            config: shiba_resolve::cfg::Config::default(),
            tolerant: false,
            error_limit: 20,
            c_deps: Vec::new(),
            go_deps: Vec::new(),
            zig_deps: Vec::new(),
            rust_deps: Vec::new(),
            windows: None,
            allow_unsandboxed_build: false,
            build_scripts: Vec::new(),
            root_script: true,
            profile_spec: None,
            incremental: false,
            replay: false,
            warnings_shown: true,
            shared_store: false,
            gate: None,
        }
    }
}

impl Options {
    /// Whether the objects make a native static library.
    pub(crate) fn static_library(&self) -> bool {
        self.emit == Emit::Staticlib && self.target.architecture != Architecture::Wasm32
    }

    /// Options for the package rooted at `root`.
    pub fn for_program(root: impl Into<PathBuf>) -> Options {
        Options {
            root: root.into(),
            ..Options::default()
        }
    }

    /// Whether a `build.shiba` exists for the root package or any
    /// dependency: every such script's output reaches the link,
    /// so an edit to one must be as visible to the fast path, the replay
    /// record and the reach keys as an edit to the root's own script.
    #[must_use]
    pub fn has_build_script(&self) -> bool {
        self.root_script && self.root.join(BUILD_SCRIPT).is_file()
            || self
                .build_scripts
                .iter()
                .any(|(root, _)| root.join(BUILD_SCRIPT).is_file())
    }
}

/// A line base by file, start, end and line.
type Place = (String, u32, u32, u32);

/// What `pkg-config` answers: include flags, library flags and, for a
/// `SHIBA_STATIC_C` name, the archives that replace its `-l` flags.
type PkgConfig = Result<(Vec<String>, Vec<String>, Vec<PathBuf>), String>;

/// What [`c_build`] made: the objects and static libraries in link order,
/// the `SHIBA_STATIC_C` archives, the libraries to link, and the errors.
type CBuilt = (Vec<PathBuf>, Vec<PathBuf>, Vec<String>, Vec<Diagnostic>);

/// Compile every `[dependencies.c]` source, one per thread. `.c`
/// cannot collide with an artifact: a package or script named `c` links to
/// `out_dir/c`, which a directory there made fail.
fn c_build(root: &Path, out_dir: &Path, deps: &[shiba_pkg::CDep], target: &Triple) -> CBuilt {
    let dir = out_dir.join(shiba_pkg::out::C);
    let mut libs = Vec::new();
    let mut errors = Vec::new();
    let mut static_archives = Vec::new();
    let mut jobs: Vec<(PathBuf, PathBuf, Vec<String>)> = Vec::new();
    let mut archives: Vec<(usize, PathBuf)> = Vec::new();
    for dep in deps {
        let mut include: Vec<String> = Vec::new();
        for path in &dep.include {
            include.push(format!("-I{}", root.join(path).display()));
        }
        if let Some(name) = &dep.pkg_config {
            match pkg_config(name) {
                Ok((cflags, names, archives)) => {
                    include.extend(cflags);
                    libs.extend(names);
                    static_archives.extend(archives);
                }
                Err(why) => errors.push(Diagnostic::error(codes::E1014, Span::dummy(), why)),
            }
        }
        for source in &dep.sources {
            let object = c_object_path(&dir, &dep.name, source);
            jobs.push((root.join(source), object, include.clone()));
        }
        for lib in &dep.static_libs {
            archives.push((jobs.len(), root.join(lib)));
        }
        libs.extend(dep.link.clone());
    }
    if !jobs.is_empty() {
        let _ = fs::create_dir_all(&dir);
    }
    let threads = shiba_resolve::machine_sizing().c_jobs;
    let compiled = parallel_map(threads, &jobs, |(path, object, include)| {
        compile_c(target, path, object, include)
    });
    let mut objects = Vec::new();
    let mut archives = archives.into_iter().peekable();
    for (at, compiled) in compiled.into_iter().enumerate() {
        while let Some((_, lib)) = archives.next_if(|(before, _)| *before == at) {
            objects.push(lib);
        }
        match compiled {
            Ok(object) => objects.push(object),
            Err(why) => errors.push(Diagnostic::error(codes::E1014, Span::dummy(), why)),
        }
    }
    objects.extend(archives.map(|(_, lib)| lib));
    (objects, static_archives, libs, errors)
}

/// The include flags and library names `pkg-config` gives for `name`.
fn pkg_config(name: &str) -> PkgConfig {
    let wanted = std::env::var("SHIBA_STATIC_C").ok();
    pkg_config_in(
        name,
        pkg_config_path(),
        static_wanted(name, wanted.as_deref()),
    )
}

/// Whether `SHIBA_STATIC_C` (`names`: comma-separated, `*` for all) asks
/// for `name` to be linked from its static archives.
fn static_wanted(name: &str, names: Option<&str>) -> bool {
    names.is_some_and(|names| {
        names
            .split(',')
            .map(str::trim)
            .any(|one| one == "*" || one == name)
    })
}

/// [`pkg_config`] with `search` as `PKG_CONFIG_PATH`; `linked_static` asks
/// `--static` and swaps each `-l` with an archive in a `-L` dir for its path.
fn pkg_config_in(name: &str, search: Option<std::ffi::OsString>, linked_static: bool) -> PkgConfig {
    let run = |args: &[&str]| -> Result<String, String> {
        let mut command = std::process::Command::new(pkg_config_program());
        if let Some(search) = &search {
            command.env("PKG_CONFIG_PATH", search);
        }
        let output = command
            .args(args)
            .arg("--")
            .arg(name)
            .output()
            .map_err(|why| format!("`pkg-config` could not be run: {why}"))?;
        if !output.status.success() {
            return Err(format!(
                "`pkg-config {} {name}` failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let (cflags, libs) = run(&["--cflags"]).and_then(|cflags| Ok((cflags, run(&["--libs"])?)))?;
    let (include, libs) = parse_pkg_config(&cflags, &libs);
    if !linked_static {
        return Ok((include, libs, Vec::new()));
    }
    let (_, every) = parse_pkg_config("", &run(&["--static", "--libs"])?);
    // A system libdir (`/usr/lib/x86_64-linux-gnu`) is left out of `--libs`.
    let libdir = run(&["--variable=libdir"])?;
    let libdir = libdir.trim();
    let libdir = (!libdir.is_empty()).then(|| Path::new(libdir));
    let (kept, archives, missing) = static_archives(every, &libs, libdir);
    if !missing.is_empty() {
        return Err(format!(
            "`SHIBA_STATIC_C` names `{name}`, but no static archive was found for `-l{}`",
            missing.join("`, `-l")
        ));
    }
    Ok((include, kept, archives))
}

/// Libraries of the C runtime and toolchain, never swapped for an archive:
/// glibc before 2.34 has a real `libdl.a`, and a static one breaks `dlopen`.
const SYSTEM_LIBS: [&str; 9] = [
    "c", "m", "dl", "pthread", "rt", "util", "resolv", "gcc", "gcc_s",
];

/// `libs` (`--static --libs`) with each `-l<name>` that `primary` (plain
/// `--libs`) also names swapped for its `lib<name>.a` from a `-L` dir or
/// `libdir`: macOS's linker prefers a dylib in the same dir, so `-l` cannot
/// pick the archive. `Libs.private` extras and [`SYSTEM_LIBS`] stay `-l`.
/// Also the primary names no archive was found for.
fn static_archives(
    libs: Vec<String>,
    primary: &[String],
    libdir: Option<&Path>,
) -> (Vec<String>, Vec<PathBuf>, Vec<String>) {
    let mut dirs: Vec<PathBuf> = libs
        .iter()
        .chain(primary)
        .filter_map(|flag| flag.strip_prefix("-L"))
        .map(PathBuf::from)
        .collect();
    dirs.extend(libdir.map(Path::to_path_buf));
    let wanted: Vec<&str> = primary
        .iter()
        .filter_map(|flag| flag.strip_prefix("-l"))
        .filter(|name| !SYSTEM_LIBS.contains(name))
        .collect();
    let find = |name: &str| {
        dirs.iter()
            .map(|dir| dir.join(format!("lib{name}.a")))
            .find(|path| path.is_file())
    };
    let missing = wanted
        .iter()
        .filter(|name| find(name).is_none())
        .map(|name| (*name).to_string())
        .collect();
    let mut kept = Vec::new();
    let mut archives = Vec::new();
    for flag in libs {
        let found = flag
            .strip_prefix("-l")
            .filter(|name| wanted.contains(name))
            .and_then(find);
        match found {
            Some(archive) if !archives.contains(&archive) => archives.push(archive),
            Some(_) => {}
            None => kept.push(flag),
        }
    }
    (kept, archives, missing)
}

/// The `pkg-config` to run: on Windows, when none is on `PATH`, the one
/// winget's pkgconf installs as `%ProgramFiles%\pkgconf-<version>\pkg-config.exe`
/// (the last by name), which it does not add to `PATH`. Found once per process.
fn pkg_config_program() -> &'static std::ffi::OsStr {
    static FOUND: std::sync::OnceLock<std::ffi::OsString> = std::sync::OnceLock::new();
    FOUND.get_or_init(|| {
        let plain = std::ffi::OsString::from("pkg-config");
        if !cfg!(windows)
            || std::process::Command::new(&plain)
                .arg("--version")
                .output()
                .is_ok()
        {
            return plain;
        }
        let Some(programs) = std::env::var_os("ProgramFiles") else {
            return plain;
        };
        let Ok(entries) = std::fs::read_dir(programs) else {
            return plain;
        };
        let mut found: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("pkgconf"))
            .map(|entry| entry.path().join("pkg-config.exe"))
            .filter(|path| path.is_file())
            .collect();
        found.sort();
        found.pop().map_or(plain, PathBuf::into_os_string)
    })
}

/// `PKG_CONFIG_PATH` with the `pkgconfig` directory beside `shibac` added, on
/// Windows, where no system directory holds `.pc` files: the installer puts
/// the ones it writes (OpenSSL's) there. `None` leaves the variable alone.
fn pkg_config_path() -> Option<std::ffi::OsString> {
    if !cfg!(windows) {
        return None;
    }
    let beside = std::env::current_exe().ok()?.parent()?.join("pkgconfig");
    if !beside.is_dir() {
        return None;
    }
    let mut paths: Vec<PathBuf> = std::env::var_os("PKG_CONFIG_PATH")
        .map(|old| std::env::split_paths(&old).collect())
        .unwrap_or_default();
    paths.push(beside);
    std::env::join_paths(paths).ok()
}

/// Split what `pkg-config` printed into arguments as a shell would: pkgconf
/// escapes a space in a path (`C:/Program\ Files`) and may quote one.
fn split_flags(text: &str) -> Vec<String> {
    let mut flags = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quote) {
            ('\\', _)
                if chars.peek().is_some_and(|next| {
                    next.is_whitespace() || matches!(next, '"' | '\'' | '\\')
                }) =>
            {
                current.extend(chars.next());
                started = true;
            }
            ('"' | '\'', None) => {
                quote = Some(c);
                started = true;
            }
            (c, Some(open)) if c == open => quote = None,
            (c, None) if c.is_whitespace() => {
                if started {
                    flags.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            (c, _) => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        flags.push(current);
    }
    flags
}

/// The include flags and library flags in what `pkg-config` printed.
///
/// `-L` search paths are kept alongside `-l` names: a keg-only Homebrew
/// OpenSSL is not on the linker's default path, so its `-lssl` alone fails.
fn parse_pkg_config(cflags: &str, libs: &str) -> (Vec<String>, Vec<String>) {
    let include = split_flags(cflags)
        .into_iter()
        .filter(|flag| flag.starts_with("-I"))
        .collect();
    let libraries = split_flags(libs)
        .into_iter()
        .filter(|flag| flag.starts_with("-l") || flag.starts_with("-L"))
        .collect();
    (include, libraries)
}

/// The build script a package may ship (SPEC §12.4).
pub const BUILD_SCRIPT: &str = "build.shiba";

/// The `SHIBA_PROFILE` a build script is given.
fn profile_name(profile: Profile) -> &'static str {
    match profile {
        Profile::Release => "release",
        Profile::Debug => "debug",
    }
}

/// Whether `path` is a directory and no symlink to one.
fn real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// Whether `program` is on `PATH`.
/// Whether a C object can be kept: `stamp` holds what [`c_stamp`] gives now,
/// and it is newer than every file its depfile (`cc -MD`) lists.
fn c_object_is_fresh(object: &Path, deps: &Path, stamp: &Path, command: &str) -> bool {
    let Ok(kept) = fs::read_to_string(stamp) else {
        return false;
    };
    kept.starts_with(command) && kept == c_stamp(deps, command) && c_inputs_older(object, deps)
}

/// The command that made a C object, and the dates of the files its depfile lists.
fn c_stamp(deps: &Path, command: &str) -> String {
    let inputs = fs::read_to_string(deps).map_or_else(|_| Vec::new(), |text| depfile_inputs(&text));
    let dates = resident::dates(inputs.iter().map(PathBuf::as_path));
    format!("{command}{dates}")
}

/// Compile one C source; why not (an `E1014`) when there is no compiler or
/// it refuses.
fn compile_c(
    target: &Triple,
    source: &Path,
    object: &Path,
    include: &[String],
) -> Result<PathBuf, String> {
    let Some((program, mut args)) = shiba_link::toolchain(target) else {
        return Err(format!(
            "no C compiler for `{target}`: put `{target}-cc` on PATH or set SHIBA_CC"
        ));
    };
    args.extend(["-c", "-O2", "-o"].map(str::to_string));
    args.push(object.display().to_string());
    args.extend(include.iter().cloned());
    args.push(source.display().to_string());
    // An object newer than its source and every header the last
    // compile read, made by the same command, is kept. Rewriting it would
    // move its mtime and so relink a build that changed nothing.
    let deps = object.with_extension("d");
    let stamp = object.with_extension("stamp");
    // Apple's clang reads it.
    let oldest = std::env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_default();
    let command = format!("{program}\n{}\n{oldest}", args.join("\n"));
    if c_object_is_fresh(object, &deps, &stamp, &command) {
        return Ok(object.to_path_buf());
    }
    let _ = fs::remove_file(&stamp);
    // Just before any file saved from here on; Windows counts in 100 ns.
    let started = resident::write_time() - std::time::Duration::from_micros(1);
    // Else the shared cache's, else compiled and shared.
    let job = ccache::Job {
        program: &program,
        args: &args,
        source,
        object,
        deps: &deps,
        target: &format!("{target} {oldest}"),
    };
    match ccache::compile(&job) {
        Ok(()) => {
            // As old as what it was made of: an input saved meanwhile is newer.
            let dated = fs::File::options()
                .write(true)
                .open(object)
                .and_then(|file| file.set_modified(started));
            if dated.is_ok() {
                let _ = fs::write(&stamp, c_stamp(&deps, &command));
            }
            Ok(object.to_path_buf())
        }
        Err(ccache::Failed::Refused(text)) => Err(format!(
            "`{program}` failed on `{}`: {text}",
            source.display()
        )),
        Err(ccache::Failed::Run(why)) => Err(format!("`{program}` could not be run: {why}")),
    }
}

/// The object `[dependencies.c]` package `dep` compiles `source` to.
fn c_object_path(dir: &Path, dep: &str, source: &Path) -> PathBuf {
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| String::from("c"));
    dir.join(format!("{dep}-{stem}.o"))
}

/// Whether `object` is newer than every input its depfile `deps` lists.
fn c_inputs_older(object: &Path, deps: &Path) -> bool {
    let made = match fs::metadata(object).and_then(|meta| meta.modified()) {
        Ok(made) => made,
        Err(_) => return false,
    };
    let Ok(text) = fs::read_to_string(deps) else {
        return false;
    };
    let read = depfile_inputs(&text);
    !read.is_empty() && !(read.iter()).any(|input| resident::changed_since(input, made))
}

/// The files a Makefile-style depfile lists after its target: separated by
/// spaces, continued with `\`-newline, and in a name a space is written `\ `, a
/// `#` `\#` and a `$` `$$`.
fn depfile_inputs(text: &str) -> Vec<PathBuf> {
    let Some((_, list)) = text.split_once(": ") else {
        return Vec::new();
    };
    let mut inputs = Vec::new();
    let mut current = String::new();
    let mut chars = list.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if matches!(chars.peek(), Some(' ' | '#')) => {
                current.extend(chars.next());
            }
            '$' if chars.peek() == Some(&'$') => current.extend(chars.next()),
            '\\' if matches!(chars.peek(), Some('\n' | '\r')) => {}
            ' ' | '\n' | '\r' | '\t' => {
                if !current.is_empty() {
                    inputs.push(PathBuf::from(std::mem::take(&mut current)));
                }
            }
            ch => current.push(ch),
        }
    }
    if !current.is_empty() {
        inputs.push(PathBuf::from(current));
    }
    inputs
}

/// The program that runs a `build.shiba` in a sandbox here.
#[must_use]
pub fn sandbox() -> Option<&'static str> {
    let program = if cfg!(target_os = "macos") {
        "sandbox-exec"
    } else if cfg!(target_os = "linux") {
        "bwrap"
    } else {
        return None;
    };
    on_path(program).then_some(program)
}

fn on_path(program: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join(program).is_file())
}

/// The staticlib a `cargo build` artifact message names.
fn staticlib_of(messages: &str) -> Option<PathBuf> {
    let mut found = None;
    for line in messages.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value["reason"] != "compiler-artifact" {
            continue;
        }
        for name in value["filenames"].as_array().into_iter().flatten() {
            let Some(path) = name.as_str() else {
                continue;
            };
            if Path::new(path).extension().is_some_and(|ext| ext == "a") {
                found = Some(PathBuf::from(path));
            }
        }
    }
    found
}

/// The C++ runtime library a linked `import cpp` needs. On Windows the
/// object names its own.
fn cxx_runtime() -> Option<&'static str> {
    if cfg!(windows) {
        None
    } else if cfg!(target_os = "macos") {
        Some("c++")
    } else {
        Some("stdc++")
    }
}

/// A `shiba:link-lib=` value: a library name, `-l<name>` or `-framework <name>`.
fn is_link_lib(value: &str) -> bool {
    let name = (value.strip_prefix("-framework "))
        .or_else(|| value.strip_prefix("-l"))
        .unwrap_or(value);
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "_.+-".contains(ch))
}

/// A `shiba:link-search=` value: a path, spaces included (it is linked as one
/// argument).
fn is_link_search(value: &str) -> bool {
    let value = value.trim_start();
    !value.is_empty() && !value.starts_with('-')
}

/// Make `path` a directory of its own, removing a link a script left
/// there (never its target).
fn own_dir(path: &Path) -> std::io::Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|meta| !meta.is_dir()) {
        // A Windows directory link goes by `remove_dir`.
        fs::remove_file(path).or_else(|_| fs::remove_dir(path))?;
    }
    fs::create_dir_all(path)
}

/// The link flags `CPython`'s shared library needs.
fn python_flags() -> Result<Vec<String>, String> {
    let output = std::process::Command::new("python3-config")
        .args(["--ldflags", "--embed"])
        .output()
        .map_err(|why| {
            format!(
                "`python3-config` could not be run ({why}); put it on PATH to link a program \
                 that calls Python"
            )
        })?;
    if !output.status.success() {
        return Err(format!(
            "`python3-config --ldflags --embed` failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut flags = Vec::new();
    let mut tokens = text.split_whitespace();
    while let Some(token) = tokens.next() {
        // `-framework X` is two argv words, so it stays one entry `link` splits.
        if token == "-framework" {
            if let Some(name) = tokens.next() {
                flags.push(format!("-framework {name}"));
            }
            continue;
        }
        flags.push(token.strip_prefix("-l").unwrap_or(token).to_string());
    }
    Ok(flags)
}

/// The names every module sees: what `std::prelude` imports.
///
/// A `use` in `std::prelude` re-exports nothing — the name sits in that
/// module's own scope — so the driver walks the same path through the
/// package's module tree and hands the resolver what it lands on.
/// Each dependency's name and the module its files sit under. A
/// dependency whose mount names a top module of the root package sits
/// under a synthetic tree name (E1012); it is keyed by its mount.
fn dep_roots(package: &Package, pkg: &PackageSource) -> Vec<(ast::Symbol, DefId)> {
    let Some((root, _)) = package
        .iter_defs()
        .find(|(_, data)| data.kind == DefKind::Mod && data.parent.is_none())
    else {
        return Vec::new();
    };
    let trees: Vec<(ast::Symbol, ast::Symbol)> = (pkg.trees.iter())
        .map(|(mount, tree)| (ast::Symbol::intern(tree), ast::Symbol::intern(mount)))
        .collect();
    let plain: Vec<ast::Symbol> = (pkg.deps.iter())
        .filter(|name| !pkg.trees.iter().any(|(mount, _)| mount == *name))
        .map(|name| ast::Symbol::intern(name))
        .collect();
    let mut out: Vec<(ast::Symbol, DefId)> = Vec::new();
    for &id in package.children(root) {
        let data = package.def(id);
        if data.kind != DefKind::Mod {
            continue;
        }
        if plain.contains(&data.name) {
            out.push((data.name, id));
        } else if let Some(&(_, mount)) = trees.iter().find(|(tree, _)| *tree == data.name) {
            out.push((mount, id));
        }
    }
    out
}

/// The dependencies each package may name, by its top module: `std` and
/// those its manifest lists, each as (name, mount).
fn dep_uses(
    package: &Package,
    pkg: &PackageSource,
    deps: &[(ast::Symbol, DefId)],
) -> Vec<(DefId, Vec<(ast::Symbol, ast::Symbol)>)> {
    let std = ast::Symbol::intern("std");
    let names = |names: &[(String, String)]| {
        let names = names
            .iter()
            .map(|(name, mount)| (ast::Symbol::intern(name), ast::Symbol::intern(mount)));
        names.chain([(std, std)]).collect::<Vec<_>>()
    };
    let mut uses: Vec<_> = (deps.iter())
        .map(|&(mount, id)| {
            let listed = pkg.uses.iter().find(|(owner, _)| owner == mount.as_str());
            (
                id,
                listed.map_or_else(|| vec![(std, std)], |(_, listed)| names(listed)),
            )
        })
        .collect();
    if let Some((root, _)) = package
        .iter_defs()
        .find(|(_, data)| data.kind == DefKind::Mod && data.parent.is_none())
    {
        // The root comes last, after a dependency mounted under its name.
        let listed = pkg.uses.iter().rev().find(|(owner, _)| *owner == pkg.name);
        let all = || deps.iter().map(|&(mount, _)| (mount, mount)).collect();
        uses.push((root, listed.map_or_else(all, |(_, listed)| names(listed))));
    }
    uses
}

/// What turns on each optional dependency of a package that is off.
type OffDeps = std::collections::BTreeMap<String, String>;

/// The optional dependencies that are off, by the top module of their package.
fn dep_off(
    uses: &[(DefId, Vec<(ast::Symbol, ast::Symbol)>)],
    deps: &[(ast::Symbol, DefId)],
    off: &std::collections::BTreeMap<String, OffDeps>,
) -> Vec<(DefId, Vec<(ast::Symbol, String)>)> {
    let names = |names: &OffDeps| {
        let names = names.iter();
        (names.map(|(name, note)| (ast::Symbol::intern(name), note.clone()))).collect()
    };
    let mut found: Vec<_> = (deps.iter())
        .filter_map(|(mount, id)| Some((*id, names(off.get(mount.as_str())?))))
        .collect();
    // `uses` has the root last.
    let root = uses.last().map(|(root, _)| *root);
    found.extend(root.zip(off.get("").map(names)));
    found
}

fn prelude_roots(package: &Package, files: &[(ModulePath, ast::File)]) -> Vec<DefId> {
    let Some((root, _)) = package
        .iter_defs()
        .find(|(_, data)| data.kind == DefKind::Mod && data.parent.is_none())
    else {
        return Vec::new();
    };
    let Some((_, file)) = files.iter().find(|(module, _)| {
        module.0.len() == 2 && module.0[0].as_str() == "std" && module.0[1].as_str() == "prelude"
    }) else {
        return Vec::new();
    };
    let mut prelude = Vec::new();
    for item in &file.items {
        let ast::ItemKind::Use(decl) = &item.kind else {
            continue;
        };
        let Some((last, path)) = decl.path.segments.split_last() else {
            continue;
        };
        let Some(module) = descend(package, root, path) else {
            continue;
        };
        let names: Vec<ast::Symbol> = match &decl.list {
            Some(list) => list.iter().map(|ident| ident.name).collect(),
            None => vec![last.name],
        };
        for name in names {
            if let Some(id) = child_named(package, module, name) {
                prelude.push(id);
            }
        }
    }
    prelude
}

/// The child of `module` named `name`.
fn child_named(package: &Package, module: DefId, name: ast::Symbol) -> Option<DefId> {
    package
        .children(module)
        .iter()
        .copied()
        .find(|child| package.def(*child).name == name)
}

/// The module a `use` path names, walking from `root`.
fn descend(package: &Package, root: DefId, path: &[ast::Ident]) -> Option<DefId> {
    let mut module = root;
    for segment in path {
        module = child_named(package, module, segment.name)?;
    }
    Some(module)
}

/// A pass's output that a session skipping teardown never frees
/// ([`Session::skip_teardown`]).
struct Teardown<T> {
    value: Option<T>,
    skip: bool,
    /// What a resident session does with the value instead of dropping it.
    keep: Option<Box<dyn FnOnce(T) + Send + Sync>>,
}

impl<T> Teardown<T> {
    fn new(value: T, skip: bool) -> Teardown<T> {
        Teardown {
            value: Some(value),
            skip,
            keep: None,
        }
    }

    /// [`Teardown::new`], handing the value to `keep` instead of dropping it.
    fn kept(value: T, keep: impl FnOnce(T) + Send + Sync + 'static) -> Teardown<T> {
        Teardown {
            value: Some(value),
            skip: false,
            keep: Some(Box::new(keep)),
        }
    }
}

impl<T: Send + 'static> Teardown<T> {
    /// [`Teardown::new`], moving the value to `graveyard` when there is one.
    fn deferred(value: T, skip: bool, graveyard: Option<&resident::Graveyard>) -> Teardown<T> {
        match graveyard {
            Some(graveyard) if !skip => {
                let graveyard = graveyard.clone();
                Teardown::kept(value, move |value| {
                    graveyard
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(Box::new(value));
                })
            }
            _ => Teardown::new(value, skip),
        }
    }
}

impl<T: Send + 'static> Teardown<T> {
    /// Frees the value now, off this thread, unless a resident keeps it.
    fn free(mut self) {
        if self.keep.is_none() {
            if let Some(value) = self.value.take() {
                std::thread::spawn(move || drop(value));
            }
        }
    }
}

impl<T> std::ops::Deref for Teardown<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.value.as_ref().expect("taken only on drop")
    }
}

impl<T> std::ops::DerefMut for Teardown<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.value.as_mut().expect("taken only on drop")
    }
}

impl<T> Drop for Teardown<T> {
    fn drop(&mut self) {
        if self.skip {
            std::mem::forget(self.value.take());
        } else if let (Some(keep), Some(value)) = (self.keep.take(), self.value.take()) {
            keep(value);
        }
    }
}

/// One file as it was loaded: its module, its AST and its place in the map.
struct Loaded {
    module: ModulePath,
    file: ast::File,
    id: FileId,
    /// The file's items and structure, when incremental.
    interface: Arc<incremental::FileInterface>,
    /// For a resident session, the `cfg` and `expand` diagnostics of the
    /// file: given when `file` is already filtered and expanded.
    expanded: Option<(Vec<Diagnostic>, Vec<Diagnostic>)>,
}

/// A compilation: the options it runs with, the sources it read and the
/// diagnostics it produced.
pub struct Session {
    options: Options,
    sources: SourceMap,
    sink: ErrorSink,
    /// Errors dropped because the limit was reached.
    suppressed: usize,
    /// The bodies whose generic calls grow a type, and how far. Never
    /// recorded clean, so that each check sums them all.
    growing: FxHashMap<DefId, u32>,
    /// How many threads check bodies.
    threads: usize,
    /// Types and definitions by span, when asked for.
    index: Option<Vec<IndexEntry>>,
    /// With `index`: the integer literals that are `i64` for want of a type.
    defaulted: Vec<Span>,
    made: Vec<Made>,
    /// Whether the package imports a Python module, which decides the link.
    python: bool,
    /// The C++ shims compiled for an `import cpp`, and the libraries it names.
    cpp_objects: Vec<PathBuf>,
    cpp_libs: Vec<String>,
    /// The libraries `build.shiba` asked the link to carry.
    build_libs: Vec<String>,
    /// Every `build.shiba` this session ran, root first.
    build_scripts: Vec<PathBuf>,
    /// Each script this build ran, with the files it named and the
    /// directives it printed, for the replay record.
    scripts_run: Vec<incremental::BuildScript>,
    /// The package of each, and the directives it printed.
    script_prints: Vec<(PathBuf, Vec<String>)>,
    /// [`Session::mark_scripts`] once they ran, for [`Session::want_reach`].
    script_marks: Option<Vec<(PathBuf, String)>>,
    /// The `[dependencies.c]` objects, compiled from when the build
    /// began, while the front end and codegen run.
    c_ahead: Option<std::thread::JoinHandle<CBuilt>>,
    /// The last build's instance graph, read while the front end runs.
    graph_ahead: Option<std::thread::JoinHandle<Option<graph::Graph>>>,
    /// The previous incremental build's manifest, when there is one.
    manifest: Option<incremental::Manifest>,
    /// The keys this build computed, when incremental.
    keys: Option<incremental::Keys>,
    /// Bodies left unchecked because their key was clean.
    skipped: FxHashSet<DefId>,
    /// This build's generation and body places, for `record_clean`
    /// to hand the next build of this resident.
    verdict_places: Option<(u64, VerdictPlaces)>,
    /// Bodies checked this build with no diagnostic at all.
    quiet: FxHashSet<DefId>,
    /// The manifest written when the build ends.
    next: Option<incremental::Manifest>,
    /// The instance graph written with it.
    next_graph: Option<graph::Graph>,
    /// The functions [`Session::reach`] is asked about, by `::` path.
    reach_roots: Vec<String>,
    /// Per root, the key of what it reaches, when the build kept a graph.
    reach: Option<Vec<Option<incremental::Key>>>,
    /// The function [`Session::reaching`] is asked about, and what the build said of it.
    wanted: Option<reaching::Wanted>,
    reaching: Option<reaching::Reaching>,
    /// Per root, whether it reaches code that starts a program.
    starters: Option<Vec<Option<bool>>>,
    /// The bodies mono asked for and this build checked for it.
    provided: FxHashSet<DefId>,
    /// How many diagnostics the front end had reported when bodies began.
    early: usize,
    /// The bodies this build found, or replayed, warnings and no error in.
    warned: FxHashMap<DefId, Arc<Vec<incremental::StoredDiagnostic>>>,
    /// Those of `warned` whose warnings were replayed, not found.
    replayed: FxHashSet<DefId>,
    /// Each warning of `warned`, as reported: [`own_key`] of its span and
    /// message, so a replay does not clone a message to look one up.
    own: FxHashSet<u64>,
    /// Each warning this build replayed rather than found, as
    /// reported, so a second check can print one line for all of them.
    replayed_own: FxHashSet<(Span, String)>,
    /// Each instance's name and uses, from a whole collection.
    recorded: Option<(Vec<Use>, Vec<Vec<Use>>)>,
    stats: IncrementalStats,
    /// Wall time the last link took; zero when none ran.
    link_time: std::time::Duration,
    /// The program's main file asks for no console window on Windows.
    no_console: bool,
    /// Leave the ASTs, HIR, types and bodies allocated when a build ends.
    skip_teardown: bool,
    /// The build read an `import` declaration's foreign input.
    saw_import: bool,
    /// An `import` other than C's, whose inputs no record lists.
    foreign_import: bool,
    /// The headers `import c` read.
    import_headers: Vec<PathBuf>,
    /// The files an `import` generated, with the hash of each text, in
    /// build order. They are not `pkg.files`, so `edited` has no flag for
    /// them: the front end is reused only while these are unchanged.
    generated: Vec<(PathBuf, [u8; 32])>,
    /// Type-check every std body, not only those mono reaches.
    check_std: bool,
    /// [`Session::record_std_reach`]: the std modules mono reached, with
    /// all of std loaded; the build stops after mono.
    std_reach: Option<FxHashSet<String>>,
    /// Each own body's [`BodyDigest`], when asked for.
    digests: Option<Vec<BodyDigest>>,
    /// The facts of digested bodies, shared between the checks of one `fix`.
    digest_cache: Option<Arc<DigestCache>>,
    /// The index is wanted of the package's own files only.
    index_own: Option<(PathBuf, Vec<PathBuf>)>,
    /// Dependencies' bodies are not checked, as std's are not.
    trust_deps: bool,
    /// Sizes are not checked: a later check does.
    skip_sizes: bool,
    /// A check keeps its bodies, which the sizes then need no second check for.
    keep_bodies: bool,
    /// Whether this build looked for types that are too big ([`Session::found_wide`]).
    wide: bool,
    /// `SHIBA_MONO_VERIFY`: check a partial mono against the whole one.
    verify_mono: bool,
    /// `SHIBA_LLVM_PARTIAL`: whether a build that reuses no object
    /// collects partially; unset, an LLVM build that can resume.
    llvm_partial: Option<bool>,
    /// The files of `std`, whose bodies are checked only when reached.
    std_files: FxHashSet<FileId>,
    /// The files of std and of every dependency.
    foreign_files: FxHashSet<FileId>,
    /// The files `select_std` read, by path, for `load`.
    read_ahead: FxHashMap<PathBuf, String>,
    /// The content hash of each text in `read_ahead` the replay check made.
    read_keys: FxHashMap<PathBuf, incremental::Key>,
    /// The stamp each replay-read text in `read_ahead` was read under.
    read_stamps: FxHashMap<PathBuf, Option<resident::Stamp>>,
    /// When the build began, before any file was read, so a stamp taken
    /// from it cannot describe a write this build has not seen.
    build_started: SystemTime,
    /// The files `include_bytes`/`include_str` read, so the tree stamp sees
    /// an edit to one of them.
    included: Vec<PathBuf>,
    /// Per file, the hash of what its includes read, so a body that read a
    /// changed file is checked again.
    include_keys: FxHashMap<FileId, [u8; 32]>,
    /// std bodies left for mono to lower on demand.
    lazy: FxHashSet<DefId>,
    /// What a resident compiler keeps between builds.
    resident: Option<Resident>,
    /// The stamp of the manifest taken from `resident`.
    manifest_stamp: Option<resident::Stamp>,
    /// The last build's front end, taken from `resident`.
    front: Option<resident::Front>,
    /// Per file, whether only its bodies changed since the last build;
    /// `None` when another change rules reusing `front` out.
    edited: Option<Vec<bool>>,
    /// Whether an include read something else since the last build: a length in a
    /// signature may come from it.
    includes_edited: bool,
    /// The line bases codegen reads locations past.
    line_bases: Vec<(FileId, shiba_span::LineBase)>,
    /// std's parse and expansion shared with other sessions.
    shared_std: Option<Arc<StdCache>>,
    /// Parses shared with the `cfg(test)` pass of the same command.
    shared_parses: Option<Arc<ParseCache>>,
    /// Fixed ids for every std file, from the whole std.
    std_layout: Option<Arc<StdLayout>>,
    /// std's shared front for `std_layout`, when there is one.
    std_front: Option<Arc<StdFront>>,
    /// `SHIBA_STD_FRONT=0` turns `std_front` off.
    std_front_on: bool,
    /// `SHIBA_STD_FRONT_VERIFY`: also build without `std_front` and compare.
    verify_std_front: bool,
    /// The `lazy::std_key` `select_std` hashed, for `measure_std`.
    std_key: Option<u64>,
    /// The first module segments of packages not under test (deps,
    /// std), with their features: `cfg(test)` is off for their files, as rustc
    /// sets it only for the crate under test.
    dep_features: FxHashMap<ast::Symbol, Vec<String>>,
    /// The HIR and global context of the last build, for tests.
    #[cfg(test)]
    front_digest: Option<(String, String)>,
    /// Each definition's site and [`shiba_hir::DefPathHash`], for tests.
    #[cfg(test)]
    front_paths: Option<Vec<(String, shiba_hir::DefId, u128)>>,
    /// A resident build's graph and body keys, and a fresh computation's.
    #[cfg(test)]
    front_keys: Option<(String, String)>,
    /// When set, resolve's inputs: files, their ids, the collected
    /// package and the roots.
    #[cfg(test)]
    resolve_inputs: Option<Option<tests::ResolveInputs>>,
}

/// What the incremental cache saved in one build (docs/architecture.md, Incremental builds).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct IncrementalStats {
    /// Bodies type- and borrow-checked, on demand ones included.
    pub checked: usize,
    /// Bodies never checked.
    pub skipped: usize,
    /// std bodies never checked because nothing reached them.
    pub lazy: usize,
    /// Instances collected only to find types too big for the target.
    pub sized: usize,
    /// User bodies whose key the last build did not hold clean: every
    /// one without a usable manifest.
    pub invalidated: usize,
    /// Bodies whose verdict the last build of the resident gave.
    pub verdicts_reused: usize,
    /// Stored warnings whose restored diagnostics came from the
    /// resident's cache, and those restored again.
    pub restored_reused: usize,
    pub restored_made: usize,
    /// Why the last build's manifest was not used, when one was
    /// stored: `"global"` (options, compiler or the set of loaded files) or
    /// `"interface"`.
    pub dropped: Option<&'static str>,
    pub cgus_built: usize,
    pub cgus_reused: usize,
    /// Units taken from the shared object store, not in `cgus_built`.
    pub cgus_shared: usize,
    pub linked: bool,
    /// The build returned the manifest's artifacts without reading a
    /// source file.
    pub fast_path: bool,
    /// The build read the bytes the last one read, and replayed its
    /// report and artifacts.
    pub replayed: bool,
    /// Whether the root package holds test code, from a replay record
    /// that names it. `None` when the record does not say.
    pub test_code: Option<bool>,
    /// Mono collected only what the changed bodies reach.
    pub mono_partial: bool,
    /// A sparse LLVM list was refused and mono collected whole again.
    pub mono_again: bool,
    /// std files' resolve and global entries came from the shared std front.
    pub std_front_reused: bool,
}

/// Whether `text` holds test code: a `#[test]` or a `#[cfg(test)]` item.
#[must_use]
pub fn holds_test_code(text: &str) -> bool {
    text.contains("#[test]") || text.contains("cfg(test)")
}

/// Whether any file of the package under `root` holds test code (a
/// replay has no text to look at, so its record carries the answer).
#[must_use]
pub(crate) fn package_has_test_code(files: &[shiba_span::SourceFile], root: &Path) -> bool {
    files
        .iter()
        .any(|file| file.path.starts_with(root) && holds_test_code(&file.text))
}

/// Every definition, item, body and import of `package`, as text.
pub(crate) fn hir_digest(package: &Package) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for (id, data) in package.iter_defs() {
        let _ = writeln!(
            out,
            "{id:?} {data:?} {:?} {:?} {:?}",
            package.children(id),
            package.item(id),
            package.bodies.get(&id)
        );
    }
    let mut imports: Vec<_> = package.imports.iter().collect();
    imports.sort_by_key(|(module, _)| **module);
    let _ = writeln!(out, "{imports:?}");
    out
}

/// `SHIBA_STD_FRONT_VERIFY`: panics at the first line `got` differs
/// from `want`.
fn same_or_panic(what: &str, want: &str, got: &str) {
    if want == got {
        return;
    }
    let at = (want.lines().zip(got.lines()))
        .position(|(a, b)| a != b)
        .unwrap_or_else(|| want.lines().count().min(got.lines().count()));
    let line = |text: &str| text.lines().nth(at).unwrap_or("<end>").to_string();
    panic!(
        "SHIBA_STD_FRONT_VERIFY: the {what} differs at line {at}:\n  clean:  {}\n  shared: {}",
        line(want),
        line(got)
    );
}

/// The smallest item of `package` holding `span`, for a fix outside its body.
fn anchor_of(package: &Package, sources: &SourceMap, span: Span) -> Option<incremental::Anchor> {
    let data = package
        .defs()
        .filter(|data| {
            data.span.file == span.file && data.span.lo <= span.lo && span.hi <= data.span.hi
        })
        .min_by_key(|data| data.span.hi - data.span.lo)?;
    let path = sources.files().get(span.file.0 as usize)?.path.to_str()?;
    let mut names = vec![data.name.as_str().to_string()];
    let mut parent = data.parent;
    while let Some(id) = parent {
        names.push(package.def(id).name.as_str().to_string());
        parent = package.def(id).parent;
    }
    Some((path.to_string(), names, data.span))
}

/// [`incremental::VerdictMemo::bodies`].
type VerdictPlaces = FxHashMap<(u32, u32), (incremental::Key, AtomicU64)>;

/// An anchor's path and names, as [`anchor_of`] stores them.
type AnchorQuery<'a> = (&'a str, &'a [String]);

/// A reported warning's identity in `own`: its primary span and
/// message, hashed so a replay does not clone every message to look one up.
fn own_key(span: Span, message: &str) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    hasher.write_u32(span.file.0);
    hasher.write_u32(span.lo);
    hasher.write_u32(span.hi);
    hasher.write(message.as_bytes());
    hasher.finish()
}

/// For each of `wanted`, the one item of `package` [`anchor_of`]
/// named by it, `None` when none or several are; in one walk of the
/// package, not one per stored fix (each walk was ~100 us).
fn find_anchors<'a>(
    package: &Package,
    sources: &SourceMap,
    wanted: impl IntoIterator<Item = AnchorQuery<'a>>,
) -> FxHashMap<AnchorQuery<'a>, Option<Span>> {
    let mut found: FxHashMap<AnchorQuery<'a>, (usize, Option<Span>)> = FxHashMap::default();
    let mut by_name: FxHashMap<ast::Symbol, Vec<AnchorQuery<'a>>> = FxHashMap::default();
    for query in wanted {
        if found.insert(query, (0, None)).is_none() {
            let Some(name) = query.1.first() else {
                continue;
            };
            by_name
                .entry(ast::Symbol::intern(name))
                .or_default()
                .push(query);
        }
    }
    let files = sources.files();
    let mut missing = false;
    for data in package.defs() {
        let Some(file) = files.get(data.span.file.0 as usize) else {
            missing = true;
            continue;
        };
        let Some(queries) = by_name.get(&data.name) else {
            continue;
        };
        for &(path, names) in queries {
            if file.path.to_str() != Some(path) {
                continue;
            }
            let mut parent = data.parent;
            let mut rest = names[1..].iter();
            while let Some(id) = parent {
                if rest.next().map(String::as_str) != Some(package.def(id).name.as_str()) {
                    break;
                }
                parent = package.def(id).parent;
            }
            if parent.is_none() && rest.next().is_none() {
                let one = found.entry((path, names)).or_default();
                *one = (one.0 + 1, Some(data.span));
            }
        }
    }
    // A def with no file made the per-query walk answer `None` for all.
    (found.into_iter())
        .map(|(query, (count, span))| (query, span.filter(|_| count == 1 && !missing)))
        .collect()
}

/// Prints how long a pass took when `SHIBA_TIMINGS` or `SHIBA_TIME_PASSES`
/// is set.
struct Timing {
    label: &'static str,
    start: std::time::Instant,
}

/// Whether passes print their wall time.
/// The module right under `std` that `def` is in (`""` for an item of
/// `std` itself), as `lazy.rs` names modules; `None` outside std.
fn std_module_of(ctxt: &GlobalCtxt<'_>, mut def: DefId) -> Option<String> {
    let pkg = ctxt.pkg();
    loop {
        let data = pkg.def(def);
        let parent = data.parent?;
        let grand = pkg.def(parent);
        if grand
            .parent
            .is_some_and(|root| pkg.def(root).parent.is_none())
        {
            if grand.kind != DefKind::Mod || grand.name.as_str() != "std" {
                return None;
            }
            let module = data.kind == DefKind::Mod;
            return Some(if module {
                data.name.as_str().to_string()
            } else {
                String::new()
            });
        }
        def = parent;
    }
}

pub(crate) fn timing_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("SHIBA_TIMINGS").is_some()
            || std::env::var_os("SHIBA_TIME_PASSES").is_some()
    })
}

/// CPU nanoseconds the body checks spent in typeck, SIR lowering and
/// borrowck, summed over threads.
static BODY_NANOS: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

/// Adds the time since `start` to `BODY_NANOS[slot]` when timing.
fn body_time(slot: usize, start: Option<std::time::Instant>) {
    if let Some(start) = start {
        let nanos = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        BODY_NANOS[slot].fetch_add(nanos, Ordering::Relaxed);
    }
}

impl Timing {
    fn start(label: &'static str) -> Timing {
        shiba_diag::progress::stage(label);
        Timing {
            label,
            start: std::time::Instant::now(),
        }
    }
}

impl Drop for Timing {
    fn drop(&mut self) {
        shiba_diag::progress::leave(self.label);
        if timing_on() {
            let millis = self.start.elapsed().as_secs_f64() * 1000.0;
            eprintln!("{:<10} {millis:>9.1} ms", self.label);
            mark(self.label);
        }
    }
}

/// Take a program away before a new one is written, so that one which runs stays as it is.
/// Windows does not delete that one, so it gets another name until a later build.
pub fn make_way(output: &Path) {
    let aside = |n: u32| {
        let mut name = output.as_os_str().to_owned();
        name.push(format!(".old{n}"));
        PathBuf::from(name)
    };
    if cfg!(windows) {
        for n in 0..16 {
            let _ = fs::remove_file(aside(n));
        }
    }
    let there = || fs::symlink_metadata(output).is_ok_and(|meta| !meta.is_dir());
    if there() && fs::remove_file(output).is_err() && cfg!(windows) {
        if let Some(free) = (0..16).map(aside).find(|path| !path.exists()) {
            let _ = fs::rename(output, free);
        }
    }
}

/// Start reading the incremental manifest under `out_dir` on a thread, for
/// the session a build there makes next.
pub fn read_manifest_ahead(out_dir: &Path) {
    incremental::Manifest::read_ahead(&incremental::Manifest::dir(out_dir));
}

/// Under `SHIBA_TIMINGS=2`, prints the time since the first mark: what the
/// passes do not cover shows as the gaps.
pub fn mark(label: &str) {
    static START: std::sync::OnceLock<Option<std::time::Instant>> = std::sync::OnceLock::new();
    let start = START.get_or_init(|| {
        (std::env::var("SHIBA_TIMINGS").as_deref() == Ok("2")).then(std::time::Instant::now)
    });
    if let Some(start) = start {
        let millis = start.elapsed().as_secs_f64() * 1000.0;
        eprintln!("  @ {millis:>7.1} ms after {label}");
    }
}

/// The manifest's name for the locations unit.
const LINES_UNIT: &str = "{lines}";

/// [`cgu_group`]'s default, from relink and edit timings on a large package.
const CGU_GROUP: usize = 2;

impl Session {
    /// Whether the build uses the LLVM backend: `backend = "llvm"`, or a
    /// release build of a `shibac` built with LLVM whose profile does not say
    /// `backend = "cranelift"`. A wasm32 target always uses LLVM
    /// (docs/architecture.md, WebAssembly).
    fn uses_llvm(&self) -> bool {
        let backend = self
            .options
            .profile_spec
            .as_ref()
            .and_then(|spec| spec.backend.as_deref());
        self.options.target.architecture == Architecture::Wasm32
            || backend == Some("llvm")
            || (cfg!(feature = "llvm")
                && self.options.profile == Profile::Release
                && backend.is_none())
    }

    /// Whether a release build would take Cranelift only because this
    /// `shibac` lacks the `llvm` feature (its profile names no backend): E1018.
    fn release_lacks_llvm(&self) -> bool {
        !cfg!(feature = "llvm")
            && self.options.profile == Profile::Release
            && self.options.target.architecture != Architecture::Wasm32
            && self
                .options
                .profile_spec
                .as_ref()
                .and_then(|spec| spec.backend.as_deref())
                .is_none()
    }

    /// Whether a panic runs destructors: `panic = "unwind"` (SPEC §5.7).
    fn unwinds(&self) -> bool {
        self.options
            .profile_spec
            .as_ref()
            .and_then(|spec| spec.panic.as_deref())
            == Some("unwind")
    }

    /// Whether `+ - *` panic on overflow. On unless the profile says
    /// `overflow-checks = false` (SPEC §5.2); debug and release agree, which
    /// is what makes a wrapping release build a deliberate choice.
    fn overflow_checks(&self) -> bool {
        self.options
            .profile_spec
            .as_ref()
            .and_then(|spec| spec.overflow_checks)
            .unwrap_or(true)
    }

    /// What to strip from an executable: the profile's `strip`, else
    /// `symbols` for a release build and `none` for a debug one.
    fn strip_mode(&self, kind: OutputKind) -> &str {
        if kind != OutputKind::Exe {
            return "none";
        }
        let default = match self.options.profile {
            Profile::Release => "symbols",
            Profile::Debug => "none",
        };
        self.options
            .profile_spec
            .as_ref()
            .and_then(|spec| spec.strip.as_deref())
            .unwrap_or(default)
    }

    /// The profile's `target-cpu` (SPEC §12.2).
    fn target_cpu(&self) -> Option<String> {
        self.options
            .profile_spec
            .as_ref()
            .and_then(|spec| spec.target_cpu.clone())
    }

    /// Whether to run link-time optimization: the profile's `lto`, else on
    /// for an optimized build (SPEC §12.2).
    fn uses_lto(&self, optimize: bool) -> bool {
        self.options
            .profile_spec
            .as_ref()
            .and_then(|spec| spec.lto.as_deref())
            .map_or(optimize, |lto| lto != "off")
    }

    /// Whether the profile's `lto` is `value`.
    fn lto_is(&self, value: &str) -> bool {
        self.options
            .profile_spec
            .as_ref()
            .and_then(|spec| spec.lto.as_deref())
            == Some(value)
    }

    /// Where a release build keeps its partitions' objects (SPEC §11.6.3),
    /// keyed with the compiler and the options.
    fn partition_cache(&self) -> Option<shiba_codegen_llvm::Cache> {
        self.partition_cache_of(self.keys.as_ref()?)
    }

    /// [`Session::partition_cache`] under `keys`, which mono may hold.
    fn partition_cache_of(&self, keys: &incremental::Keys) -> Option<shiba_codegen_llvm::Cache> {
        if !self.incremental() {
            return None;
        }
        let dir = incremental::Manifest::dir(&self.options.out_dir).join("llvm");
        // With the store on, the salt is the portable key, so two
        // checkouts' partition names agree and one may fetch the other's.
        let shared = store::dir(self.options.shared_store);
        let salt = match &shared {
            Some(_) => keys.shared.unwrap_or(keys.global).0.to_vec(),
            None => keys.global.0.to_vec(),
        };
        Some(shiba_codegen_llvm::Cache {
            dir,
            salt,
            instances: None,
            statics: Vec::new(),
            sparse: None,
            shared,
        })
    }

    /// A session that has read nothing yet.
    #[must_use]
    pub fn new(options: Options) -> Session {
        Session::with_resident(options, None)
    }

    /// A session reusing, and then updating, what `resident` kept from the
    /// builds before it (docs/architecture.md, Resident compiler); [`Session::take_resident`] gives it back.
    #[must_use]
    pub fn with_resident(options: Options, resident: Option<Resident>) -> Session {
        let verify = std::env::var_os("SHIBA_MONO_VERIFY").is_some();
        if verify {
            incremental::trace();
        }
        if timing_on() {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                let size = shiba_resolve::machine_sizing();
                let memory = shiba_resolve::machine_memory()
                    .map_or_else(|| String::from("unknown"), |bytes| format!("{:.1} GiB", bytes as f64 / f64::from(1u32 << 30)));
                eprintln!(
                    "  sizing: memory {memory}, threads {} (codegen {}, c {}), partition budget {}%",
                    thread_count(),
                    codegen_threads(thread_count()),
                    size.c_jobs,
                    size.budget_percent,
                );
            });
        }
        let mut session = Session {
            options,
            sources: SourceMap::new(),
            sink: ErrorSink::new(),
            suppressed: 0,
            growing: FxHashMap::default(),
            threads: thread_count(),
            index: None,
            defaulted: Vec::new(),
            made: Vec::new(),
            python: false,
            cpp_objects: Vec::new(),
            cpp_libs: Vec::new(),
            build_libs: Vec::new(),
            build_scripts: Vec::new(),
            scripts_run: Vec::new(),
            script_prints: Vec::new(),
            script_marks: None,
            c_ahead: None,
            graph_ahead: None,
            manifest: None,
            keys: None,
            skipped: FxHashSet::default(),
            verdict_places: None,
            quiet: FxHashSet::default(),
            next: None,
            next_graph: None,
            reach_roots: Vec::new(),
            reach: None,
            wanted: None,
            reaching: None,
            starters: None,
            provided: FxHashSet::default(),
            early: 0,
            warned: FxHashMap::default(),
            replayed: FxHashSet::default(),
            own: FxHashSet::default(),
            replayed_own: FxHashSet::default(),
            recorded: None,
            stats: IncrementalStats::default(),
            link_time: std::time::Duration::ZERO,
            no_console: false,
            skip_teardown: false,
            saw_import: false,
            foreign_import: false,
            import_headers: Vec::new(),
            generated: Vec::new(),
            check_std: std::env::var_os("SHIBA_CHECK_STD").is_some(),
            std_reach: None,
            digests: None,
            digest_cache: None,
            index_own: None,
            trust_deps: false,
            skip_sizes: false,
            keep_bodies: false,
            wide: false,
            verify_mono: verify,
            llvm_partial: std::env::var_os("SHIBA_LLVM_PARTIAL").map(|flag| flag != "0"),
            std_files: FxHashSet::default(),
            foreign_files: FxHashSet::default(),
            read_ahead: FxHashMap::default(),
            read_stamps: FxHashMap::default(),
            read_keys: FxHashMap::default(),
            build_started: SystemTime::now(),
            included: Vec::new(),
            include_keys: FxHashMap::default(),
            lazy: FxHashSet::default(),
            resident,
            manifest_stamp: None,
            front: None,
            edited: None,
            includes_edited: false,
            line_bases: Vec::new(),
            shared_std: None,
            shared_parses: None,
            std_layout: None,
            std_front: None,
            std_front_on: std::env::var_os("SHIBA_STD_FRONT").is_none_or(|flag| flag != "0"),
            verify_std_front: std::env::var_os("SHIBA_STD_FRONT_VERIFY").is_some_and(|f| f != "0"),
            std_key: None,
            dep_features: FxHashMap::default(),
            #[cfg(test)]
            front_digest: None,
            #[cfg(test)]
            front_paths: None,
            #[cfg(test)]
            resolve_inputs: None,
            #[cfg(test)]
            front_keys: None,
        };
        let (root, std) = (&session.options.root, session.options.std_path.as_deref());
        session.sources.set_anchors(root, std);
        if session.incremental() {
            let dir = incremental::Manifest::dir(&session.options.out_dir);
            let held = session
                .resident
                .as_mut()
                .filter(|_| incremental::usable(&dir))
                .and_then(|resident| resident.take_manifest(&dir.join("manifest.json")));
            if let Some((stamp, manifest)) = held {
                session.manifest = Some(manifest);
                session.manifest_stamp = Some(stamp);
            } else {
                session.manifest = incremental::Manifest::load(&dir);
            }
        }
        if let Some(resident) = &mut session.resident {
            resident.stats = ResidentStats {
                manifest_reused: session.manifest_stamp.is_some(),
                ..ResidentStats::default()
            };
        }
        session
    }

    /// The state [`Session::with_resident`] was given, updated by the build.
    pub fn take_resident(&mut self) -> Option<Resident> {
        self.resident.take()
    }

    /// A build that writes no manifest gives the resident back the one
    /// it took, so the next build still has its verdicts.
    fn hand_back_manifest(&mut self) {
        let (Some(stamp), Some(resident)) = (self.manifest_stamp, &mut self.resident) else {
            return;
        };
        if let Some(manifest) = self.manifest.take() {
            let path = incremental::Manifest::dir(&self.options.out_dir).join("manifest.json");
            resident.manifest = Some((path, stamp, manifest));
        }
    }

    /// Whether this build keeps the incremental cache: an emit the cache
    /// covers, in either profile (docs/architecture.md, Incremental builds). Release reuses the
    /// front end's work but not objects — see [`Session::reuse_objects`].
    fn incremental(&self) -> bool {
        self.options.incremental
            && !self.options.tolerant
            && matches!(
                self.options.emit,
                Emit::Check | Emit::Object | Emit::Exe | Emit::Cdylib | Emit::Staticlib
            )
    }

    /// Whether the build keeps the mono graph for the next
    /// one: an incremental build that emits code, any backend or profile.
    fn keeps_graph(&self) -> bool {
        self.incremental() && self.options.emit != Emit::Check
    }

    /// Whether objects from the last build may be reused: debug and
    /// Cranelift only. A release build emits its whole module every time, so
    /// there is no unit to reuse; a unit key would also have to cover every
    /// body the optimizer may inline into it.
    fn reuse_objects(&self) -> bool {
        self.keeps_graph()
            && self.options.profile == Profile::Debug
            && !self.uses_llvm()
            && self.dev_opt() < 2
    }

    /// The profile's `opt`, if it names one.
    fn dev_opt(&self) -> u8 {
        self.options
            .profile_spec
            .as_ref()
            .and_then(|spec| spec.opt)
            .unwrap_or(0)
    }

    /// The profile's `deps` `opt`, where it applies: a debug profile
    /// whose own `opt` leaves units apart.
    fn deps_opt(&self) -> Option<u8> {
        if !self.reuse_objects() {
            return None;
        }
        self.options.profile_spec.as_ref()?.deps_opt
    }

    /// The top modules `deps_opt` covers: `std` and the dependencies.
    fn deps_roots(&self, pkg: &PackageSource) -> Vec<String> {
        if self.deps_opt().is_none() {
            return Vec::new();
        }
        let mut roots = pkg.deps.clone();
        if !roots.iter().any(|root| root == "std") {
            roots.push("std".to_string());
        }
        roots
    }

    /// Whether mono may start from the last build's graph: with object
    /// reuse, or for LLVM (`SHIBA_LLVM_PARTIAL` decides).
    fn partial_mono(&self) -> bool {
        self.reuse_objects()
            || (self.keeps_graph() && self.llvm_partial.unwrap_or_else(|| self.uses_llvm()))
    }

    /// Whether a partial collection hands LLVM only the instances an
    /// edit's partitions need.
    fn sparse_llvm(&self) -> bool {
        !self.reuse_objects()
            && self.uses_llvm()
            && self.partial_mono()
            && shiba_codegen_llvm::available()
    }

    /// The LLVM backend's options; `sources` only where code is emitted.
    fn llvm_options(
        &self,
        package: &str,
        is_program: bool,
        sources: bool,
    ) -> shiba_codegen_llvm::Options {
        let optimize = self.options.profile == Profile::Release;
        shiba_codegen_llvm::Options {
            package: package.to_string(),
            target: self.options.target.clone(),
            is_program,
            static_library: (self.options.static_library()).then(|| self.unwinds()),
            optimize,
            lto: self.uses_lto(optimize),
            sources: if sources {
                self.codegen_sources()
            } else {
                SourceMap::new()
            },
            kept_statics: Vec::new(),
            calling_statics: Vec::new(),
            overflow_checks: self.overflow_checks(),
            target_cpu: self.target_cpu(),
            unwinds: None,
            whole: self.lto_is("fat"),
            cache: self.partition_cache(),
            threads: codegen_threads(self.threads),
            budget_percent: shiba_resolve::machine_sizing().budget_percent,
            gate: None,
        }
    }

    /// The gate, its line bases renamed by place, and the bases.
    fn gate_renaming(&self) -> Option<(Gate, Vec<Place>)> {
        let mut gate = self.gate()?.clone();
        let mut bases: Vec<(String, u32, u32, u32, &str)> = self
            .line_bases
            .iter()
            .map(|(file, base)| {
                let path = self.sources.path(*file);
                let path = path.strip_prefix(&self.options.root).unwrap_or(path);
                let hex = base.symbol.rsplit("{line}").next().unwrap_or_default();
                let place = path.to_string_lossy().into_owned();
                (place, base.lo, base.hi, base.line, hex)
            })
            .collect();
        bases.sort_unstable();
        gate.rename = bases
            .iter()
            .enumerate()
            .map(|(index, (.., hex))| {
                let to = format!("{index:0width$}", width = hex.len());
                (hex.as_bytes().to_vec(), to.into_bytes())
            })
            .collect();
        let places = bases
            .into_iter()
            .map(|(place, lo, hi, line, _)| (place, lo, hi, line))
            .collect();
        Some((gate, places))
    }

    /// The gate, when the build has no input the key cannot see.
    fn gate(&self) -> Option<&Gate> {
        let options = &self.options;
        let plain = options.emit == Emit::Exe
            && options.c_deps.is_empty()
            && options.go_deps.is_empty()
            && options.zig_deps.is_empty()
            && options.rust_deps.is_empty()
            && self.resources().is_none()
            && !self.saw_import
            && !self.python
            && self.cpp_objects.is_empty()
            && self.build_libs.is_empty()
            && !options.has_build_script();
        options.gate.as_ref().filter(|_| plain)
    }

    /// The LLVM gate, salted with what the units after codegen hold.
    fn llvm_gate(&self) -> Option<Gate> {
        let (mut gate, bases) = self.gate_renaming()?;
        let strip = self.strip_mode(OutputKind::Exe);
        gate.salt = format!("{bases:?} {:?} {strip}", self.panic_flags()).into_bytes();
        Some(gate)
    }

    /// Take std files' parse, `#[cfg]` and expansion from `cache`,
    /// which other sessions share. A resident or `--strict` build ignores it.
    pub fn share_std(&mut self, cache: Arc<StdCache>) {
        self.shared_std = Some(cache);
    }

    /// Take a file's **parse** from `cache` and put this build's back
    /// in it, so `check`'s `cfg(test)` pass does not parse the plain pass's
    /// files again. Only the tree is shared: `filter`, `expand`, `resolve` and
    /// `global` stay per pass, because `cfg(test)` is a different program.
    pub fn share_parses(&mut self, cache: Arc<ParseCache>) {
        self.shared_parses = Some(cache);
    }

    /// Check bodies on `threads` threads instead of `SHIBA_THREADS` or one per core.
    pub fn set_threads(&mut self, threads: usize) {
        self.threads = threads.max(1);
    }

    /// Don't free a build's ASTs, HIR, types and bodies when it ends, which
    /// takes about 20 ms on the bench: for a process that exits after it.
    pub fn skip_teardown(&mut self) {
        self.skip_teardown = true;
    }

    /// Type-check every std body, as `SHIBA_CHECK_STD` does (docs/architecture.md, Standard library loading).
    pub fn check_std(&mut self) {
        self.check_std = true;
    }

    /// Load all of std (no lazy selection), stop after mono, and record
    /// the std modules mono reached ([`Session::std_reach`]): what lazy
    /// selection must have loaded. For `lazy.rs`'s guard test.
    #[doc(hidden)]
    pub fn record_std_reach(&mut self) {
        self.std_reach = Some(FxHashSet::default());
    }

    /// The std modules (`""` for `std` itself) the last build's mono reached,
    /// after [`Session::record_std_reach`].
    #[doc(hidden)]
    pub fn std_reach(&self) -> Option<&FxHashSet<String>> {
        self.std_reach.as_ref()
    }

    /// Record a [`BodyDigest`] of every body of the package's own files that
    /// type-checks. One is not checked again if the last build found it clean
    /// and `cache` has its facts.
    pub fn want_digests(&mut self, cache: Option<Arc<DigestCache>>) {
        self.digests = Some(Vec::new());
        self.digest_cache = cache;
    }

    /// The digests [`Session::want_digests`] asked for.
    pub fn take_digests(&mut self) -> Vec<BodyDigest> {
        self.digests.take().unwrap_or_default()
    }

    /// Check each partial mono against the whole one, and that what each body reads is in its key,
    /// as `SHIBA_MONO_VERIFY` does.
    pub fn verify_mono(&mut self) {
        self.verify_mono = true;
        incremental::trace();
    }

    /// Plan and collect partially where no object is reused, or not, as
    /// `SHIBA_LLVM_PARTIAL=1`/`0` does.
    pub fn llvm_partial(&mut self, on: bool) {
        self.llvm_partial = Some(on);
    }

    /// Whether std bodies are checked only when mono reaches them:
    /// std is trusted, so the bodies no program uses need no check.
    fn lazy_std(&self) -> bool {
        !self.check_std
            && !self.options.tolerant
            && !matches!(self.options.emit, Emit::Ast | Emit::Sir)
    }

    /// `pkg` less the std modules nothing in it reaches, when std is
    /// trusted as [`Session::lazy_std`] says and the package is not std.
    fn select_std(&mut self, pkg: &PackageSource) -> Option<PackageSource> {
        self.std_key = None;
        if !self.lazy_std() || pkg.name == "std" || self.std_reach.is_some() {
            return None;
        }
        let _timing = Timing::start("select");
        // A resident session probes its files instead of reading them.
        // What the replay check read is not read again.
        let mut read = std::mem::take(&mut self.read_ahead);
        // The replay check's texts go on to `load` with their stamps.
        let replayed: Vec<PathBuf> = read.keys().cloned().collect();
        // Stamps taken before `select` reads, for the files it will read.
        let mut before: Vec<(PathBuf, Option<resident::Stamp>)> = Vec::new();
        if let Some(resident) = &self.resident {
            // A resident holds every file's text already, so working out
            // what the program reaches costs a copy, not a read of the tree.
            // Only a text whose stamp still holds; an edited file is read.
            // Also with the replay check's texts, and the std files the
            // last build read but did not load.
            let wanted: Vec<&PackageFile> = (pkg.files.iter())
                .filter(|item| item.text.is_none() && !read.contains_key(&item.path))
                .collect();
            let held = parallel_map(self.threads, &wanted, |item| {
                match resident.held_text(&item.path) {
                    Some(text) => (Some(text.to_string()), None),
                    None => (None, resident::Stamp::of(&item.path)),
                }
            });
            for (item, (text, stamp)) in wanted.into_iter().zip(held) {
                match text {
                    Some(text) => {
                        read.insert(item.path.clone(), text);
                    }
                    None => before.push((item.path.clone(), stamp)),
                }
            }
            resident.reads.stamped(read.len() - replayed.len());
            resident.reads.read(before.len());
        }
        let shared = self.shared_std.as_deref();
        let key = &mut self.std_key;
        // Without a resident, the passes of one command share scans.
        let mut pass_scans = (self.shared_parses.as_ref())
            .filter(|_| self.resident.is_none())
            .map(|cache| lock(&cache.scans));
        let scans = match self.resident.as_mut() {
            Some(resident) => Some(&mut resident.scans),
            None => pass_scans.as_deref_mut(),
        };
        let selected = lazy::select(pkg, self.threads, &mut read, shared, key, scans);
        drop(pass_scans);
        if let Some(resident) = &mut self.resident {
            resident.stats.scans_reused = resident.scans.reused;
            resident.stats.scans_made = resident.scans.made;
        }
        match &mut self.resident {
            None => self.read_ahead = read,
            Some(resident) => {
                // A loaded file `select` read goes on to `load` with its stamp,
                // as the replay check's do; the rest are kept unloaded.
                let mut ahead: FxHashMap<PathBuf, String> = (replayed.into_iter())
                    .filter_map(|path| read.remove_entry(&path))
                    .collect();
                for (path, stamp) in before {
                    let Some(text) = read.remove(&path) else {
                        continue;
                    };
                    if resident.files.contains_key(&path) {
                        self.read_stamps.insert(path.clone(), stamp);
                        ahead.insert(path, text);
                    } else {
                        resident.keep_unloaded(&path, stamp, &text);
                    }
                }
                self.read_ahead = ahead;
            }
        }
        selected
    }

    /// The layout of all of `pkg`'s std, built once per process per
    /// std and config; `None` for std itself or a package without std.
    fn measure_std(&mut self, pkg: &PackageSource) -> Option<Arc<StdLayout>> {
        let hashed = self.std_key.take();
        self.std_front = None;
        let std: Vec<usize> = (0..pkg.files.len())
            .filter(|&at| in_std(&pkg.files[at].module))
            .collect();
        if pkg.name == "std" || std.is_empty() {
            return None;
        }
        // Borrowed where held; the rest read on the threads.
        let ahead = &self.read_ahead;
        let mut texts: Vec<Option<Cow<str>>> = (pkg.files.iter())
            .map(|item| {
                if !in_std(&item.module) {
                    return Some(Cow::Borrowed(""));
                }
                (item.text.as_ref().or_else(|| ahead.get(&item.path)))
                    .map(|text| Cow::Borrowed(text.as_str()))
            })
            .collect();
        let missing: Vec<usize> = (0..texts.len()).filter(|&at| texts[at].is_none()).collect();
        // `select_std`'s key is of the texts it read, all held here; one read
        // again may differ, and a key must match the texts its front was made of.
        let hashed = hashed.filter(|_| missing.is_empty());
        if !missing.is_empty() {
            let resident = self.resident.as_ref();
            let read = parallel_map(self.threads, &missing, |&at| {
                let item = &pkg.files[at];
                // A loaded or unloaded text a stamp vouches for.
                let held = resident.and_then(|resident| resident.held_text(&item.path));
                if let Some(resident) = resident {
                    if held.is_some() {
                        resident.reads.stamped(1);
                    } else {
                        resident.reads.read(1);
                    }
                }
                match held {
                    Some(text) => Some(Cow::Borrowed(&**text)),
                    None => fs::read_to_string(&item.path).ok().map(Cow::Owned),
                }
            });
            for (at, text) in missing.into_iter().zip(read) {
                texts[at] = text;
            }
        }
        // An unreadable file is `load`'s to report.
        let texts: Vec<Cow<str>> = texts.into_iter().collect::<Option<_>>()?;
        let config = self.cfg_of(&pkg.files[std[0]].module);
        let hashed = hashed.unwrap_or_else(|| lazy::std_key(pkg, &texts));
        let key = (hashed, format!("{config:?}"));
        let shared = self.shared_std.as_ref().filter(|_| !self.options.strict);
        let (anchors, incremental) = (self.sources.anchors(), self.incremental());
        let disk = self
            .incremental()
            .then(|| incremental::Manifest::dir(&self.options.out_dir));
        // Each std file as `id` names it, and whether nothing was reported.
        let parse = |id: &(dyn Fn(&ModulePath) -> FileId + Sync)| {
            parallel_map_largest_first(
                self.threads,
                &std,
                |&at| texts[at].len(),
                |&at| {
                    let (item, text) = (&pkg.files[at], texts[at].as_ref());
                    let (portable, id) = (anchors.portable(&item.path), id(&item.module));
                    let cached = shared.and_then(|cache| {
                        cache.get(&item.path, &portable, text, &config, incremental, id)
                    });
                    let (file, clean) = if let Some((file, _)) = cached {
                        (file, true)
                    } else {
                        let mut sink = ErrorSink::new();
                        let tokens = tokenize(id, text, &mut sink);
                        let mut file = parse_file(id, text, &tokens, &mut sink);
                        shiba_resolve::cfg::filter(&mut file, &config, &mut sink);
                        shiba_resolve::expand(&mut file, id, &mut sink);
                        let imports = (file.items.iter())
                            .any(|item| matches!(item.kind, ast::ItemKind::Import(_)));
                        (file, sink.is_empty() && !imports)
                    };
                    (item.module.clone(), file, clean)
                },
            )
        };
        let layout = StdCache::global().std_layout(key.clone(), || {
            if let Some(held) = disk.as_deref().and_then(|dir| layout::load(dir, &key)) {
                return held;
            }
            let _timing = Timing::start("layout");
            // Spans are never read: any id will do.
            let files: Vec<_> = (parse(&|_| FileId(u32::MAX - 2)).into_iter())
                .map(|(path, file, _)| (path, file))
                .collect();
            let measured = StdLayout::measure(&files);
            if let Some(dir) = &disk {
                layout::store(dir, &key, &measured);
            }
            measured
        });
        // std's front, for this session and later ones.
        // A resident session never takes it.
        if let Some(cache) = shared.filter(|_| self.std_front_on && self.resident.is_none()) {
            self.std_front = cache.std_front(key, || {
                let _timing = Timing::start("std front");
                let slot = |path: &ModulePath| layout.module_slot(path).unwrap_or(0);
                let parsed = parse(&|path| std_front::home(slot(path)));
                let clean = parsed.iter().all(|(_, _, clean)| *clean);
                let files = (parsed.into_iter())
                    .map(|(path, file, _)| (path, file))
                    .collect();
                clean
                    .then(|| std_front::build(files, layout.clone()))
                    .flatten()
            });
        }
        Some(layout)
    }

    /// Ask the next build what each of `roots` reaches: functions with no
    /// type parameter, named by their `::` path from the root module.
    pub fn want_reach(&mut self, roots: Vec<String>) {
        self.reach_roots = roots;
    }

    /// Per root of [`Session::want_reach`], a key that changes when the
    /// body of anything the root reaches does, when a file one of those
    /// bodies includes does, or when any signature does; `None` for a root
    /// the program has no instance of. `None` altogether when the build kept
    /// no instance graph (a failed, release or non-incremental build).
    #[must_use]
    pub fn reach(&self) -> Option<Vec<Option<String>>> {
        let keys = self.reach.as_ref()?;
        Some(keys.iter().map(|key| key.map(String::from)).collect())
    }

    /// Per root of [`Session::want_reach`], whether it reaches code that starts a program
    /// (what C code does by itself is not seen). `None` when the build kept no instance graph.
    #[must_use]
    pub fn starters(&self) -> Option<&[Option<bool>]> {
        self.starters.as_deref()
    }

    /// Ask the next build which roots of [`Session::want_reach`] reach the function `wanted`.
    /// It then compiles, though nothing changed: a replay does not know the program's functions.
    pub fn want_reaching(&mut self, wanted: reaching::Wanted) {
        self.wanted = Some(wanted);
    }

    /// What the build said of [`Session::want_reaching`].
    pub fn take_reaching(&mut self) -> Option<reaching::Reaching> {
        self.reaching.take()
    }

    /// Whether a build script names no file, or one that is not there: it
    /// could have read anything.
    pub(crate) fn unnamed_script(&self) -> bool {
        self.scripts_run.iter().any(|script| {
            script.named.is_empty() || script.named.iter().any(|path| !path.is_file())
        })
    }

    /// Answer [`Session::want_reach`] from the graph this build keeps.
    fn note_reach(&mut self, ctxt: &GlobalCtxt<'_>, package: &Package) {
        self.reach = None;
        self.reaching = (self.wanted.as_ref()).map(|wanted| {
            reaching::find(ctxt, self.next_graph.as_ref(), &self.reach_roots, wanted)
        });
        self.starters = (self.next_graph.as_ref())
            .filter(|_| !self.reach_roots.is_empty())
            .map(|graph| partial::starters(graph, &self.reach_roots));
        let options = &self.options;
        // Inputs no key covers, as for a replay record.
        let unlisted = self.foreign_import
            || self.python
            || !options.go_deps.is_empty()
            || !options.zig_deps.is_empty()
            || !options.rust_deps.is_empty()
            || (options.has_build_script() && self.script_marks.is_none());
        if self.reach_roots.is_empty() || unlisted {
            return;
        }
        if let (Some(graph), Some(keys)) = (&self.next_graph, &self.keys) {
            let roots = &self.reach_roots;
            let threads = self.threads;
            self.reach = Some(partial::reach_keys(graph, keys, package, roots, threads));
        }
    }

    /// Add [`Session::reach_world`] to the keys of [`Session::note_reach`], or
    /// drop them. After the link: until then the C compiler may still run.
    fn settle_reach(&mut self) {
        let Some(keys) = self.reach.take() else {
            return;
        };
        self.reach = self.reach_world().map(|world| {
            let with = |key| incremental::set_key(&[key, world], std::iter::empty());
            keys.into_iter().map(|key| key.map(with)).collect()
        });
    }

    /// One key of what no edge says who uses: the C side, the build scripts,
    /// what they depend on and what they made. `None` when some of it changed
    /// since the build began: the program may not be made from it.
    fn reach_world(&self) -> Option<incremental::Key> {
        let options = &self.options;
        let dir = options.out_dir.join(shiba_pkg::out::C);
        let told = |dep: &shiba_pkg::CDep, source: &PathBuf| {
            (c_object_path(&dir, &dep.name, source).with_extension("d")).is_file()
        };
        // A compiler that wrote no list of headers may have read any.
        if (options.c_deps.iter()).any(|dep| !dep.sources.iter().all(|path| told(dep, path))) {
            return None;
        }
        let (certain, mut inputs) = (self.c_reads(), self.c_inputs());
        let mut read = inputs.clone();
        let scripts = self.script_marks.iter().flatten();
        read.extend(scripts.map(|(path, _)| path.clone()));
        read.sort();
        read.dedup();
        let mut world: Vec<incremental::Key> = read
            .iter()
            .map(|path| {
                let bytes = fs::read(path).unwrap_or_default();
                incremental::content_key(&[path.as_os_str().as_encoded_bytes(), &bytes].concat())
            })
            .collect();
        for (_, printed) in &self.script_prints {
            // No other key has what the manifest of a dependency says of C.
            let text = format!("{printed:?}{:?}", options.c_deps);
            world.push(incremental::content_key(text.as_bytes()));
        }
        // Asked after the bytes were read. `mark_scripts` asks for the scripts.
        let changed = |path: &Path| resident::changed_since(path, self.build_started);
        inputs.retain(|path| path.is_file());
        // One that the C compiler read must still be there.
        if certain.iter().chain(&inputs).any(|path| changed(path)) {
            return None;
        }
        if options.has_build_script() {
            // A folder may have taken the place of another, its files with it.
            let folders: FxHashSet<&Path> = (inputs.iter())
                .flat_map(|path| path.ancestors().skip(1).enumerate())
                .filter(|(up, dir)| *up == 0 || self.in_package(dir))
                .map(|(_, dir)| dir)
                .collect();
            if folders.into_iter().any(changed) || self.mark_scripts() != self.script_marks {
                return None;
            }
        }
        Some(incremental::set_key(&world, std::iter::empty()))
    }

    /// What the incremental cache saved in the last build.
    #[must_use]
    pub fn incremental_stats(&self) -> IncrementalStats {
        self.stats
    }

    /// Wall time the last build's link took; zero when it skipped the link.
    #[must_use]
    pub fn link_time(&self) -> std::time::Duration {
        self.link_time
    }

    /// Computes this build's keys, dropping a manifest made for other ones.
    fn record_keys(
        &mut self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        loaded: &[Loaded],
        deps: incremental::Deps,
        bodies: FxHashMap<DefId, incremental::BodyKey>,
    ) {
        // A user's file is in the keys of what it holds.
        let of_std = || loaded.iter().filter(|item| item.module.is_std());
        let files: Vec<&Path> = of_std().map(|item| self.sources.path(item.id)).collect();
        let global = incremental::GlobalKey {
            options: &self.options,
            llvm: self.uses_llvm(),
            files,
        }
        .key();
        let interface = deps.structure;
        if let Some(old) = &self.manifest {
            let why = if old.global != global {
                Some("global")
            } else if old.interface != interface {
                Some("interface")
            } else {
                None
            };
            if let Some(why) = why {
                if timing_on() {
                    let what = match why {
                        "global" => "a file of `std`, an option or the compiler is another",
                        _ => "an inline module, an `import`, an impl or `std` changed",
                    };
                    eprintln!("  nothing of the last build is used: {what}");
                }
                self.stats.dropped = Some(why);
                self.manifest = None;
            }
        }
        let shared = store::dir(self.options.shared_store).map(|_| {
            let files = of_std().map(|item| self.sources.portable(item.id));
            incremental::shared_global(&self.options, self.uses_llvm(), files.collect())
        });
        let mut keys = incremental::Keys {
            global,
            shared,
            interface,
            bodies,
            deps,
            searches: incremental::Searches::default(),
        };
        let searches = (self.manifest.as_ref()).map_or(&[][..], |old| &old.searches);
        keys.add_searches(ctxt, package, &self.sources, searches);
        self.keys = Some(keys);
    }

    /// The options the session runs with.
    #[must_use]
    pub fn options(&self) -> &Options {
        &self.options
    }

    /// Every file the session has read.
    #[must_use]
    pub fn sources(&self) -> &SourceMap {
        &self.sources
    }

    /// The diagnostics, sorted, without the ones the error limit dropped.
    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        self.sink.diagnostics()
    }

    /// The warnings this build replayed from the last one rather than
    /// found, as `(span, message)`. A second check of unchanged files prints
    /// one line for them instead of each.
    #[must_use]
    pub fn replayed_warnings(&self) -> Vec<(Span, String)> {
        self.replayed_own.iter().cloned().collect()
    }

    /// Record types and definitions by span while checking.
    pub fn enable_index(&mut self) {
        self.index = Some(Vec::new());
    }

    /// Leave the types that are too big for the target to a later check.
    pub fn skip_sizes(&mut self) {
        self.skip_sizes = true;
    }

    /// Whether this check leaves something out, so that a whole one may not take its result.
    fn is_part(&self) -> bool {
        self.skip_sizes || self.trust_deps
    }

    /// Keep the bodies of a check, as a check of the same code was
    /// [`Session::found_wide`]: collecting its types reads them all.
    pub fn keep_bodies(&mut self) {
        self.keep_bodies = true;
    }

    /// Whether some type of this build may be too big for the target.
    pub fn found_wide(&self) -> bool {
        self.wide
    }

    /// Check no body of a dependency: another check does.
    pub fn trust_deps(&mut self) {
        self.trust_deps = true;
    }

    /// [`Session::enable_index`] for the package's own files: a dependency's
    /// clean bodies are skipped.
    /// `project`: the folder of all that is no package of others. `known`: those of the packages
    /// that behave as they say.
    pub fn enable_own_index(&mut self, project: &Path, known: &[PathBuf]) {
        self.enable_index();
        self.index_own = Some((project.to_path_buf(), known.to_vec()));
    }

    /// What [`Session::enable_index`] recorded: empty when bodies were not checked.
    #[must_use]
    pub fn index(&self) -> &[IndexEntry] {
        self.index.as_deref().unwrap_or_default()
    }

    /// The integer literals that are `i64` for want of a type, with the index on.
    #[must_use]
    pub fn defaulted(&self) -> &[Span] {
        &self.defaulted
    }

    /// The calls in the bodies checked, and the functions named there, with the index of its own
    /// files on.
    #[must_use]
    pub fn made(&self) -> &[Made] {
        &self.made
    }

    /// How many errors the limit suppressed.
    #[must_use]
    pub fn suppressed(&self) -> usize {
        self.suppressed
    }

    /// Whether any error was reported.
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.sink.has_errors()
    }

    /// The diagnostics in the format the options ask for.
    #[must_use]
    pub fn render_diagnostics(&self) -> String {
        let mut out = String::new();
        for diag in self.diagnostics() {
            match self.options.diag_format {
                DiagFormat::Human => out.push_str(&render_human(diag, &self.sources)),
                DiagFormat::Short => {
                    out.push_str(&shiba_diag::render_short(&[diag], &self.sources, &[]));
                }
                DiagFormat::Json => {
                    let value = render_json(diag, &self.sources);
                    if let Ok(text) = serde_json::to_string(&value) {
                        out.push_str(&text);
                        out.push('\n');
                    }
                }
            }
        }
        out
    }

    /// Run every pass over `pkg`.
    pub fn compile_package(&mut self, pkg: &PackageSource) -> Result<Artifacts, Aborted> {
        // Taken before any file is read, so a stamp recorded from it
        // cannot describe a write this build has not seen.
        self.build_started = SystemTime::now();
        // By tree name: a mount a root module shares sits under a synthetic one.
        self.dep_features = (pkg.deps.iter())
            .filter(|dep| **dep != pkg.name)
            .map(|dep| {
                let tree = pkg.trees.iter().find(|(mount, _)| mount == dep);
                let features = self.options.config.dep_features.get(dep);
                (
                    ast::Symbol::intern(tree.map_or(dep, |(_, tree)| tree)),
                    features.cloned().unwrap_or_default(),
                )
            })
            .collect();
        // A `*_tests.shiba` module is a `#[cfg(test)]` one, so a build
        // without `cfg(test)` for its package leaves its file out (SPEC §13).
        let whole = pkg;
        let without_tests;
        let dropped = |item: &PackageFile| item.is_test_only() && !self.cfg_of(&item.module).test;
        let pkg = if pkg.files.iter().all(|item| !dropped(item)) {
            pkg
        } else {
            let mut copy = pkg.clone();
            copy.files.retain(|item| !dropped(item));
            without_tests = copy;
            &without_tests
        };
        // The last build's writes come before anything reads them.
        if let Some(resident) = &mut self.resident {
            resident.flush_tail();
        }
        self.read_ahead.clear();
        self.read_keys.clear();
        self.read_stamps.clear();
        if let Some(resident) = &mut self.resident {
            resident.reads.take();
            resident.started = Some(self.build_started);
        }
        if let Some(artifacts) = self.fast_path(pkg) {
            self.hand_back_manifest();
            self.count_reads();
            return Ok(artifacts);
        }
        if let Some(artifacts) = self.replay_path(pkg) {
            self.hand_back_manifest();
            // A replay read and parsed nothing, and a resident session
            // still knows the package's files.
            if let Some(resident) = &mut self.resident {
                resident.stats.files = pkg.files.len();
            }
            self.count_reads();
            return Ok(artifacts);
        }
        // Before anything but sources is read: see `changed_since`.
        resident::pass_tick(self.build_started);
        // Only the std modules the program reaches.
        mark("fast path, replay");
        self.take_shared_texts(pkg);
        let selected = self.select_std(pkg);
        self.std_layout = self.measure_std(pkg);
        let result = self.build_package(selected.as_ref().unwrap_or(pkg));
        mark("build_package");
        // A file the package no longer has leaves the resident.
        if let Some(resident) = &mut self.resident {
            let live: FxHashSet<&Path> =
                whole.files.iter().map(|item| item.path.as_path()).collect();
            resident.evict_except(&live);
        }
        // Record what a no-change build compares, but only when the build
        // reported nothing at all, warnings included.
        if self.next.is_some() {
            let mut files: Vec<&Path> = pkg.files.iter().map(|item| item.path.as_path()).collect();
            files.extend(self.included.iter().map(PathBuf::as_path));
            // Inputs the stamp cannot see (C/Go/Zig/Rust sources, headers,
            // Python modules, `build.shiba`) rule the fast path out.
            let options = &self.options;
            let foreign = self.saw_import
                || !options.c_deps.is_empty()
                || !options.go_deps.is_empty()
                || !options.zig_deps.is_empty()
                || !options.rust_deps.is_empty()
                || self.resources().is_some()
                || options.has_build_script()
                || self.is_part();
            let tree = match &result {
                Ok(_) if self.diagnostics().is_empty() && !foreign => {
                    let started = self.build_started;
                    let mounts = incremental::mounts_key(pkg);
                    incremental::tree_stamp(
                        &self.options,
                        self.options.emit,
                        &files,
                        mounts,
                        started,
                    )
                }
                _ => None,
            };
            let quiet = tree.is_some();
            let output = match &result {
                Ok(artifacts) => artifacts.output.as_ref().and_then(|path| {
                    incremental::output_file_stamp(path).map(|key| (path.clone(), key))
                }),
                Err(_) => None,
            };
            let objects = match &result {
                Ok(artifacts) if self.options.emit == Emit::Object => {
                    incremental::object_stamps(artifacts)
                }
                _ => Vec::new(),
            };
            if let Some(next) = self.next.as_mut() {
                next.tree = tree;
                next.quiet = quiet;
                next.output = output;
                next.objects = objects;
                next.included.clone_from(&self.included);
            }
        }
        mark("tree stamp");
        if let Some(next) = self.next.take() {
            let dir = incremental::Manifest::dir(&self.options.out_dir);
            let path = dir.join("manifest.json");
            // A resident session leaves a manifest it holds unchanged alone.
            let kept = self.manifest_stamp.is_some_and(|stamp| {
                self.manifest.as_ref() == Some(&next) && resident::Stamp::of(&path) == Some(stamp)
            });
            // Only a build that emitted units collects objects, so a `check`
            // beside a `build` never deletes the objects it links.
            let emitted = self.stats.cgus_built + self.stats.cgus_reused > 0;
            let stamp = self.manifest_stamp;
            let graph = self.next_graph.take();
            self.tail(move |resident| {
                // A cache that cannot be written only costs the next build its reuse.
                if (kept || next.store(&dir).is_ok()) && emitted {
                    let _ = next.gc(&dir);
                    // The graph describes the units just written; a build
                    // that kept none leaves no stale one behind.
                    match graph {
                        Some(graph) => {
                            let _ = graph.store(&dir);
                        }
                        None => graph::Graph::remove(&dir),
                    }
                }
                if let Some(resident) = resident {
                    let stamp = if kept {
                        stamp
                    } else {
                        resident::Stamp::of(&path)
                    };
                    resident.manifest = stamp.map(|stamp| (path, stamp, next));
                }
            });
        }
        mark("manifest, gc, graph write");
        self.settle_reach();
        self.record_replay(pkg, &result);
        mark("replay record");
        self.count_reads();
        if self.keys.is_some() && timing_on() {
            let stats = self.stats;
            eprintln!(
                "incremental checked {} skipped {} lazy {} invalidated {} mono {} cgus built {} reused {} shared {} linked {}",
                stats.checked,
                stats.skipped,
                stats.lazy,
                stats.invalidated,
                if stats.mono_partial { "partial" } else { "whole" },
                stats.cgus_built,
                stats.cgus_reused,
                stats.cgus_shared,
                stats.linked
            );
        }
        result
    }

    /// An earlier pass's disk texts, as if this build had read them
    /// when that pass began: `build_started` moves back to then, so no stamp
    /// this build records can describe a write after the read.
    fn take_shared_texts(&mut self, pkg: &PackageSource) {
        let Some(kept) = (self.shared_parses.as_ref())
            .filter(|_| self.resident.is_none())
            .and_then(|cache| cache.texts())
        else {
            return;
        };
        let (started, texts) = &*kept;
        self.build_started = self.build_started.min(*started);
        let mut taken = 0;
        for item in pkg.files.iter().filter(|item| item.text.is_none()) {
            if self.read_ahead.contains_key(&item.path) {
                continue;
            }
            if let Some(text) = texts.get(&item.path) {
                // A hash the replay check made is of the disk's text, maybe
                // not this one.
                self.read_keys.remove(&item.path);
                self.read_ahead.insert(item.path.clone(), text.clone());
                taken += 1;
            }
        }
        if timing_on() {
            eprintln!("texts: {taken} of {} shared", pkg.files.len());
        }
    }

    /// `#[cfg]`, expansion and `include_bytes`/`include_str`, for a build with
    /// no resident session. Each item's file is filtered with its own config,
    /// then expanded, then has its includes read relative to itself.
    fn expand_fresh(&mut self, loaded: &mut [Loaded]) {
        let configs: Vec<_> = loaded
            .iter()
            .map(|item| self.cfg_of(&item.module))
            .collect();
        let timing = Timing::start("cfg");
        // A file is filtered alone, so the files go to the threads; their
        // diagnostics merge in file order.
        let cells: Vec<(std::sync::Mutex<&mut Loaded>, _)> = (loaded.iter_mut())
            .map(std::sync::Mutex::new)
            .zip(&configs)
            .collect();
        let sinks = parallel_map(self.threads, &cells, |(cell, per_file)| {
            let mut item = lock(cell);
            let mut sink = ErrorSink::new();
            if let Some((cfg, _)) = &item.expanded {
                sink.extend(cfg.iter().cloned());
                return sink;
            }
            shiba_resolve::cfg::filter(&mut item.file, per_file, &mut sink);
            sink
        });
        drop(cells);
        for mut sink in sinks {
            self.sink.extend(sink.take());
        }
        if self.lazy_std() {
            let std = loaded.iter().filter(|item| in_std(&item.module));
            self.std_files.extend(std.map(|item| item.id));
        }
        drop(timing);
        let timing = Timing::start("expand");
        // Derives parse what they generate, so the files go to the
        // threads too, their diagnostics in file order.
        let cells: Vec<std::sync::Mutex<&mut Loaded>> =
            loaded.iter_mut().map(std::sync::Mutex::new).collect();
        let sinks = parallel_map(self.threads, &cells, |cell| {
            let mut item = lock(cell);
            let mut sink = ErrorSink::new();
            if let Some((_, expand)) = item.expanded.take() {
                sink.extend(expand);
                return sink;
            }
            let id = item.id;
            shiba_resolve::expand(&mut item.file, id, &mut sink);
            sink
        });
        drop(cells);
        for mut sink in sinks {
            self.sink.extend(sink.take());
        }
        drop(timing);
        let timing = Timing::start("include");
        // `include_bytes`/`include_str` read their file now, relative to
        // the file that calls them; the files go to the threads.
        let mut included = Vec::new();
        let mut keys = FxHashMap::default();
        let sources = &self.sources;
        let cells: Vec<std::sync::Mutex<&mut Loaded>> = (loaded.iter_mut())
            .filter(|item| {
                // A call is written with its name, so a text without it has none.
                let text = sources.text(item.id);
                text.contains("include_") || text.contains("env(") || text.contains("env!(")
            })
            .map(std::sync::Mutex::new)
            .collect();
        let walked = parallel_map(self.threads, &cells, |cell| {
            let mut item = lock(cell);
            let dir = sources
                .path(item.id)
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_default();
            let mut sink = ErrorSink::new();
            let mut used = Vec::new();
            shiba_resolve::include::expand(&mut item.file, &dir, &mut sink, &mut used);
            (item.id, sink, used)
        });
        drop(cells);
        for (id, mut sink, used) in walked {
            self.sink.extend(sink.take());
            if !used.is_empty() {
                let pairs = Self::hash_files(&used);
                keys.insert(id, incremental::include_key(&pairs, self.sources.anchors()));
                // An environment variable is no file; the fast path cannot see it.
                let (vars, files): (Vec<_>, Vec<_>) = used
                    .into_iter()
                    .partition(|(path, _)| path.to_string_lossy().starts_with("\0env:"));
                if !vars.is_empty() {
                    self.saw_import = true;
                    self.foreign_import = true;
                }
                included.extend(files.into_iter().map(|(path, _)| path));
            }
        }
        drop(timing);
        self.included = included;
        self.include_keys = keys;
    }

    fn build_package(&mut self, pkg: &PackageSource) -> Result<Artifacts, Aborted> {
        if self.options.target.architecture == Architecture::Wasm32
            && matches!(self.options.emit, Emit::Cdylib | Emit::Python | Emit::Rust)
        {
            self.sink.emit(Diagnostic::error(
                codes::E1009,
                Span::dummy(),
                "wasm32-wasip1 builds a command module only",
            ));
            return Err(self.aborted());
        }
        // Never a silent Cranelift release.
        if self.release_lacks_llvm()
            && !matches!(self.options.emit, Emit::Check | Emit::Ast | Emit::Sir)
        {
            self.sink.emit(Diagnostic::error(
                codes::E1018,
                Span::dummy(),
                "`--release` needs the LLVM backend, but this `shibac` was built without the `llvm` feature; rebuild with LLVM 23.1 (`cargo build --release -p shibac`), or set `backend = \"cranelift\"` in `[profile.release]`",
            ));
            return Err(self.aborted());
        }
        // SPEC §11.5, docs/windows.md: the runtime builds for `x86_64-pc-windows-msvc`
        // on a Windows host only (no cross runtime yet), so any other
        // `*-windows-*` target stops here instead of reaching the linker with
        // an archive it cannot use. A check needs none.
        if self.options.target.operating_system == OperatingSystem::Windows
            && !((self.only_checks() || shiba_link::is_host(&self.options.target))
                && self.options.target.to_string() == "x86_64-pc-windows-msvc")
        {
            let target = &self.options.target;
            let why = if target.to_string() == "x86_64-pc-windows-msvc" {
                format!(
                    "this system cannot build for `{target}`: programs for Windows are built on x86_64 Windows; `shibac check` works here"
                )
            } else {
                format!(
                    "`{target}` is not supported yet: the only target for Windows is `x86_64-pc-windows-msvc`"
                )
            };
            self.sink
                .emit(Diagnostic::error(codes::E1017, Span::dummy(), why));
            return Err(self.aborted());
        }
        // `build.shiba` runs before anything else, so a link directive it
        // prints is known by the time the program is linked. Every package
        // in the graph contributes.
        self.run_build_scripts();
        self.ask_pkg_config();
        self.graph_ahead = None;
        if self.manifest.is_some() && self.partial_mono() {
            let cache = incremental::Manifest::dir(&self.options.out_dir);
            let load = move || graph::Graph::load(&cache);
            self.graph_ahead = std::thread::Builder::new().spawn(load).ok();
        }
        let graveyard = self
            .resident
            .as_ref()
            .map(|resident| resident.graveyard.clone());
        let graveyard = graveyard.as_ref();
        let loaded = {
            let _timing = Timing::start("load");
            self.load(pkg)?
        };
        let mut loaded = Teardown::deferred(loaded, false, graveyard);
        // Items holding a parse error; later passes report nothing there.
        let parse_broken = self.parse_broken(&loaded);
        let parse_errors = self.diagnostics().len();
        mark("parse_broken");
        if self.options.strict {
            self.check_canonical(&loaded);
        }
        // The bindings of `import c` are a file of their own, generated before
        // anything is collected so the module holds real definitions.
        self.build_toolchain_deps(&loaded);
        self.build_rust_deps(&loaded);
        mark("toolchain deps");
        // Only an error this step added stops the run. A parse error from
        // `load` keeps going, so one report carries every phase.
        let before = self.sink.error_count();
        self.import_headers(&mut loaded, pkg)?;
        if self.sink.error_count() > before && !self.options.tolerant {
            return Err(self.aborted());
        }
        mark("import headers");
        // `#[cfg(...)]` runs before collection, so a dropped item never gets a
        // `DefId` and `shibac build` carries no `#[test]` function.
        if self.resident.is_some() {
            let _timing = Timing::start("expand");
            self.expand_resident(&mut loaded, pkg);
        } else {
            self.expand_fresh(&mut loaded);
        }
        self.read_subsystem(&loaded);
        // The ASTs move out of `loaded`, which keeps only ids and hashes.
        let files: Vec<(ModulePath, ast::File)> = loaded
            .iter_mut()
            .map(|item| (item.module.clone(), std::mem::take(&mut item.file)))
            .collect();
        let skip = self.skip_teardown;
        if timing_on() {
            eprintln!("teardown: {}", if skip { "skipped" } else { "freed" });
        }
        // A resident session gets the expanded ASTs back for the next build.
        let files = match &self.resident {
            Some(resident) => {
                let slot = resident.returned.clone();
                Teardown::kept(files, move |files| {
                    *slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(files);
                })
            }
            None => Teardown::new(files, skip),
        };

        let (package, mut collect_sink, layout) = {
            let _timing = Timing::start("collect");
            // std at its fixed ids; dense when std does not fit.
            let laid_out = self.std_layout.clone().and_then(|layout| {
                let (package, sink) = collect_laid_out(PkgId(0), &files, Some(&layout))?;
                Some((package, sink, Some(layout)))
            });
            laid_out.unwrap_or_else(|| {
                let (package, sink) = collect_borrowed(PkgId(0), &files);
                (package, sink, None)
            })
        };
        let mut collected = package.len() as usize;
        // The last build's front end, when only bodies changed since.
        let mut front = self.reusable_front(&loaded, &package, pkg);
        let handed = self
            .resident
            .as_ref()
            .map(|resident| resident.handed.clone());
        let mut package = match handed.clone() {
            Some(handed) => Teardown::kept(package, move |package| {
                lock(&handed).package = Some(package);
            }),
            None => Teardown::deferred(package, skip, graveyard),
        };
        let roots_of = |package: &Package, layout: Option<Arc<StdLayout>>| {
            let deps = dep_roots(package, pkg);
            let uses = dep_uses(package, pkg, &deps);
            Roots {
                off: dep_off(&uses, &deps, &self.options.config.off_deps),
                uses,
                deps,
                prelude: prelude_roots(package, &files),
                layout,
            }
        };
        let mut resolve_roots = roots_of(&package, layout);
        #[cfg(test)]
        if let Some(inputs) = &mut self.resolve_inputs {
            let ids = loaded.iter().map(|item| item.id).collect();
            *inputs = Some((files.to_vec(), ids, package.clone(), resolve_roots.clone()));
        }
        // std files whole from the shared front, when not resident.
        let std_front = (self.std_front.clone())
            .filter(|_| front.is_none() && self.resident.is_none() && !self.options.strict)
            .filter(|_| resolve_roots.layout.is_some());
        // `SHIBA_STD_FRONT_VERIFY`: the package to build without it.
        let mut verify = (std_front.as_ref())
            .filter(|_| self.verify_std_front)
            .map(|_| (*package).clone());
        let mut from_std = None;
        let (mut sink, mut resolved, mut relowered) = {
            let _timing = Timing::start("resolve");
            if let Some(front) = &mut front {
                let edited = self.edited.as_deref().unwrap_or_default();
                let (sink, resolved, relowered) = resolve_again(
                    &mut package,
                    &files,
                    &resolve_roots,
                    &mut front.package,
                    &front.meta.resolved,
                    edited,
                );
                (sink, resolved, Some(relowered))
            } else if let Some(std) = &std_front {
                let ids: Vec<FileId> = loaded.iter().map(|item| item.id).collect();
                let snapshot = StdSnapshot {
                    package: std.package(),
                    resolved: std.resolved(),
                    files: std.files(),
                    layout: std.layout(),
                };
                let (sink, resolved, again) =
                    resolve_from_std(&mut package, &files, &ids, &resolve_roots, &snapshot);
                from_std = Some(again.from_std);
                (sink, resolved, None)
            } else {
                let (sink, resolved) = resolve_recorded(&mut package, &files, &resolve_roots);
                (sink, resolved, None)
            }
        };
        if let Some(clean) = &mut verify {
            let (clean_sink, clean_resolved) = resolve_recorded(clean, &files, &resolve_roots);
            let overflowed = (clean_resolved.overflowed(), resolved.overflowed());
            assert_eq!(
                overflowed.0, overflowed.1,
                "SHIBA_STD_FRONT_VERIFY: overflow"
            );
            if !overflowed.0 {
                same_or_panic("HIR", &hir_digest(clean), &hir_digest(&package));
                let diagnostics = |sink: &ErrorSink| format!("{:#?}", sink.diagnostics());
                same_or_panic("resolve", &diagnostics(&clean_sink), &diagnostics(&sink));
            }
        }
        if resolved.overflowed() {
            // A std file's bodies outgrew its range: dense ids instead.
            let _timing = Timing::start("dense");
            if let (Some(front), Some(resident)) = (front.take(), &self.resident) {
                resident.bury(front.package);
                resident.bury(front.ctxt);
            }
            let dense;
            (dense, collect_sink) = collect_borrowed(PkgId(0), &files);
            *package = dense;
            collected = package.len() as usize;
            resolve_roots = roots_of(&package, None);
            (sink, resolved) = resolve_recorded(&mut package, &files, &resolve_roots);
            relowered = None;
            (from_std, verify) = (None, None);
        }
        package.deps = resolve_roots.deps.iter().map(|&(_, dep)| dep).collect();
        self.stats.std_front_reused = from_std.as_ref().is_some_and(|fixed| !fixed.is_empty());
        // Past resolve only `--emit ast` and a resident read the ASTs.
        let files = if self.resident.is_none() && self.options.emit != Emit::Ast {
            files.free();
            None
        } else {
            Some(files)
        };
        self.extend(collect_sink);
        self.extend_outside(sink, &parse_broken);
        // The global context is kept while every file's interface is the
        // last build's, no item but a local `fn`, `const` or `static`
        // came or went and reuse has not doubled its interner.
        let kept = front.and_then(|front| {
            let resident = self.resident.as_ref()?;
            resident.bury(front.package);
            let ctxt = front.ctxt?;
            let base = front.meta.base_types;
            let interfaces = &front.meta.interfaces;
            let same = interfaces.len() == loaded.len()
                && (interfaces.iter().zip(loaded.iter()))
                    .all(|(old, item)| incremental::same_interface(old, &item.interface));
            if same
                && !self.includes_edited
                && relowered.as_ref().is_some_and(|again| again.locals_only)
                && ctxt.types_interned() <= 2 * base
            {
                Some((ctxt, base))
            } else {
                resident.bury(ctxt);
                None
            }
        });
        let edited: FxHashSet<FileId> = loaded
            .iter()
            .zip(self.edited.iter().flatten())
            .filter(|(_, &edited)| edited)
            .map(|(item, _)| item.id)
            .collect();
        if let Some(resident) = &mut self.resident {
            resident.stats.resolve_reused = relowered.is_some();
            resident.stats.bodies_lowered =
                relowered.as_ref().map_or(0, |again| again.ranges.len());
            resident.stats.signatures_lowered =
                relowered.as_ref().map_or(0, |again| again.signatures);
        }
        // Items that resolved cleanly are still checked; the others are skipped.
        if self.options.strict {
            self.check_strict_spellings("missing-use");
        }
        let resolve_failed = self.has_errors();
        let (broken, poisoned) = self.broken_spans(&package, parse_errors);

        let pointer =
            (self.options.target.pointer_width()).map_or(8, |width| u64::from(width.bytes()));
        if incremental::tracing() {
            package.record_reads();
        }
        let (ctxt, sink, deps, kept_base) = {
            let _timing = Timing::start("global");
            // The dependency graph is built beside the global context;
            // And the body keys from it, which need no context.
            let sources = &self.sources;
            let incremental = self.incremental();
            let includes = std::mem::take(&mut self.include_keys);
            let (package_ref, threads, loaded_ref) = (&*package, self.threads, &*loaded);
            let bound = std::mem::take(&mut resolved.bound);
            let modules = std::mem::take(&mut resolved.modules);
            // A resident's keys of unchanged owners are taken.
            let mut cache = (self.resident.as_mut())
                .filter(|_| incremental)
                .map(|resident| std::mem::take(&mut resident.keys));
            let resident_ref = &mut self.resident;
            std::thread::scope(|scope| {
                let deps = incremental.then(|| {
                    scope.spawn(move || {
                        let files = loaded_ref
                            .iter()
                            .map(|item| (item.id, sources.portable(item.id), &item.interface));
                        let users = (loaded_ref.iter().zip(&modules))
                            .filter(|(item, _)| !item.module.is_std())
                            .filter_map(|(item, module)| Some((item.id, (*module)?)));
                        let scopes = incremental::Scopes::new(package_ref, &bound, sources, users);
                        let scopes = Arc::new(scopes);
                        let deps = match &mut cache {
                            Some(cache) => {
                                incremental::Deps::cached(files, scopes, includes, cache)
                            }
                            None => incremental::Deps::new(
                                files.map(|(id, path, file)| (id, path, &**file)),
                                scopes,
                                includes,
                            ),
                        };
                        let bodies = incremental::body_keys(
                            package_ref,
                            sources,
                            &deps,
                            threads,
                            cache.as_mut(),
                        );
                        (deps, bodies, cache)
                    })
                });
                let attached = kept.and_then(|(ctxt, base)| {
                    let again = relowered.as_ref()?;
                    let edited = |file| edited.contains(&file);
                    let ctxt = ctxt.attach(&package, edited, &again.ranges, &again.old)?;
                    Some((ctxt, base))
                });
                let (ctxt, sink, kept_base) = if let Some((ctxt, base)) = attached {
                    (ctxt, ErrorSink::new(), Some(base))
                } else if let (Some(std), Some(fixed)) = (&std_front, &from_std) {
                    let (ctxt, sink) = GlobalCtxt::build_on(std.global(), &package, fixed, pointer);
                    if let Some(clean) = &verify {
                        let (want, want_sink) = GlobalCtxt::build_for(clean, pointer);
                        same_or_panic("context", &want.fingerprint(), &ctxt.fingerprint());
                        let rest = (want.fingerprint_rest(), ctxt.fingerprint_rest());
                        same_or_panic("context tables", &rest.0, &rest.1);
                        let diagnostics = |sink: &ErrorSink| format!("{:#?}", sink.diagnostics());
                        same_or_panic("global", &diagnostics(&want_sink), &diagnostics(&sink));
                    }
                    (ctxt, sink, None)
                } else {
                    let (ctxt, sink) = GlobalCtxt::build_for(&package, pointer);
                    (ctxt, sink, None)
                };
                let deps = deps.map(|deps| {
                    let (deps, bodies, cache) = deps
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
                    if let (Some(mut cache), Some(resident)) = (cache, resident_ref.as_mut()) {
                        for spent in cache.spent.drain(..) {
                            resident.bury(spent);
                        }
                        resident.stats.keys_computed = cache.computed;
                        resident.keys = cache;
                    }
                    (deps, bodies)
                });
                (ctxt, sink, deps, kept_base)
            })
        };
        if let Some(resident) = &mut self.resident {
            resident.stats.global_reused = kept_base.is_some();
            if timing_on() {
                let attached = relowered.as_ref().map_or(0, |again| again.ranges.len());
                match kept_base {
                    Some(_) => eprintln!("global: reused, {attached} files' locals attached"),
                    None => eprintln!("global: built"),
                }
            }
        }
        // `build_on` copied nothing when lang items disagreed.
        if let Some(std) = &std_front {
            self.stats.std_front_reused &= ctxt.agrees_with(std.global());
        }
        if let Some(handed) = &handed {
            let files = loaded
                .iter()
                .map(|item| {
                    let config = self.file_config(&item.module);
                    let path = self.sources.path(item.id).to_path_buf();
                    (path, item.id, item.module.clone(), config)
                })
                .collect();
            let interfaces = loaded
                .iter()
                .map(|item| Arc::clone(&item.interface))
                .collect();
            lock(handed).meta = Some(resident::FrontMeta {
                files,
                interfaces,
                generated: self.generated.clone(),
                uses: pkg.uses.clone(),
                collected,
                resolved,
                base_types: kept_base.unwrap_or_else(|| ctxt.tcx().count()),
            });
        }
        // A context whose build reported something is not kept: its
        // diagnostics would not be replayed.
        let fresh = kept_base.is_none();
        let ctxt = match handed.filter(|_| sink.is_empty()) {
            Some(handed) => Teardown::kept(ctxt, move |ctxt| {
                let detached = ctxt.detach();
                let mut front = lock(&handed);
                // A new context's base is its size after the bodies,
                // else a cold build's own checking always exceeds 2x.
                if fresh {
                    if let Some(meta) = &mut front.meta {
                        meta.base_types = detached.types_interned();
                    }
                }
                front.ctxt = Some(detached);
            }),
            None => Teardown::new(ctxt, skip),
        };
        #[cfg(test)]
        {
            self.front_digest = Some((tests::digest(&package), ctxt.fingerprint()));
            self.front_paths = Some(tests::def_paths(&package, &self.sources));
        }
        self.extend_outside(sink, &broken);
        if self.has_errors() && !resolve_failed && !self.options.tolerant {
            return Err(self.aborted());
        }

        #[cfg(test)]
        if let Some((deps, bodies)) = deps.as_ref().filter(|_| self.resident.is_some()) {
            let files = (loaded.iter())
                .map(|item| (item.id, self.sources.portable(item.id), &*item.interface));
            self.front_keys = Some(incremental::fresh_digests(
                &package,
                &self.sources,
                files,
                deps,
                bodies,
            ));
        }
        if let Some((deps, bodies)) = deps {
            let _timing = Timing::start("keys");
            self.record_keys(&ctxt, &package, &loaded, deps, bodies);
        }
        // Errors before the bodies may hide a body's own (an `{error}` type
        // unifies with anything), so no body checked now is trusted clean.
        let trusted = !self.has_errors();
        let is_program = !matches!(
            self.options.emit,
            Emit::Cdylib | Emit::Staticlib | Emit::Python | Emit::Rust
        );
        // Mono may start from the last build's instances.
        let partial = self.plan_partial(&ctxt, &package, &pkg.name, is_program);
        mark("plan_partial (graph read)");
        let bodies = {
            let _timing = Timing::start("bodies");
            // `check` runs no mono, so nothing is fetched ahead for it; nor
            // is it for a mono that collects only the changed bodies.
            let ahead = self.options.emit != Emit::Check && partial.is_none();
            self.check_bodies(&ctxt, &package, &broken, &poisoned, ahead)
        };
        if self.options.strict {
            self.check_strict_spellings("trailing_return");
        }
        if timing_on() {
            // The passes inside `bodies`, as CPU time over its threads.
            for (label, nanos) in ["typeck", "lower", "borrowck"].iter().zip(&BODY_NANOS) {
                let millis = nanos.swap(0, Ordering::Relaxed) as f64 / 1e6;
                eprintln!("  {label:<8} {millis:>9.1} ms cpu");
            }
        }
        if let Some(keys) = &mut self.keys {
            keys.add_searches(&ctxt, &package, &self.sources, &[]);
        }
        self.verify_body_reads(&ctxt, &package)?;
        // Memory by structure; `bodies` is complete here.
        memstats::print("bodies", ctxt.tcx().count(), &package, &self.sources);
        let mut bodies = Teardown::deferred(bodies, skip, graveyard);
        let failed = self.has_errors() && !self.options.tolerant;
        let widest = self.note_wide(&ctxt, trusted);
        self.wide = wide(&ctxt);
        let sizes_key = self.keys.as_ref().map(incremental::Keys::of_all);
        let sized = sizes_key.is_some()
            && (self.manifest.as_ref()).is_some_and(|old| old.sizes == sizes_key);
        let unsized_ = self.skip_sizes;
        // Nor on a tolerant build's types that did not check.
        let sizes = if self.has_errors() || unsized_ || sized {
            ErrorSink::new()
        } else {
            let (sink, count) = self.size_errors(&ctxt, &package, &bodies);
            self.stats.sized = count;
            sink
        };
        if self.keys.is_some() {
            self.record_clean(&package, &sizes, trusted);
            let checked = sized || !self.has_errors() && !unsized_;
            if let Some(next) = &mut self.next {
                next.widest = widest;
                next.sizes = sizes_key.filter(|_| checked && sizes.is_empty());
            }
        }
        if failed {
            return Err(self.aborted());
        }
        self.extend(sizes);
        if self.has_errors() && !self.options.tolerant {
            return Err(self.aborted());
        }

        match self.options.emit {
            Emit::Check => return Ok(Artifacts::default()),
            Emit::Ast => return Ok(self.ast_artifacts(files.as_deref().map_or(&[], |f| f))),
            Emit::Sir => return Ok(self.sir_artifacts(&bodies)),
            Emit::Object
            | Emit::Exe
            | Emit::Cdylib
            | Emit::Staticlib
            | Emit::Python
            | Emit::Rust => {}
        }
        // An executable needs a `main`; without one the linker reports
        // an undefined `_S_shiba_main`.
        if self.options.emit == Emit::Exe
            && !package
                .iter_defs()
                .any(|(id, _)| package.is_program_main(id))
        {
            // An empty file has no span of its own: point at its start.
            let entry = loaded
                .iter()
                .find(|l| self.sources.path(l.id).ends_with("src/main.shiba"))
                .or(loaded.first());
            let span = entry.map_or_else(Span::dummy, |l| Span::new(l.id, 0, 0));
            self.emit(Diagnostic::error(
                codes::E1020,
                span,
                "this package builds an executable but declares no `main` function",
            ));
            return Err(self.aborted());
        }

        let mut planned = None;
        // A partial plan whose codegen still needs every instance.
        let mut kept = None;
        let (instances, sink) = {
            let _timing = Timing::start("mono");
            let found = match partial {
                Some(plan) if !matches!(self.options.emit, Emit::Check | Emit::Ast | Emit::Sir) => {
                    self.collect_partially(&ctxt, &package, &bodies, plan, &pkg.name, is_program)
                }
                _ => None,
            };
            if let Some((instances, units)) = found {
                if self.reuse_objects() {
                    planned = Some(units);
                    (instances, ErrorSink::new())
                } else if units.sparse.is_some() {
                    // Only what the edit's LLVM partitions need.
                    kept = Some(units);
                    (instances, ErrorSink::new())
                } else {
                    drop(instances);
                    kept = Some(units);
                    self.collect_lazily(&ctxt, (&*bodies).into(), false)
                }
            } else {
                // No partial plan, so nothing reads the bodies after
                // this collection: mono takes them.
                let owned = std::mem::take(&mut *bodies);
                let found = if self.keys.is_some() || !self.lazy.is_empty() {
                    let record = self.keeps_graph();
                    self.collect_lazily(&ctxt, owned.into(), record)
                } else {
                    collect_instances_from(&ctxt, &self.roots(&ctxt), owned)
                };
                memstats::trim();
                found
            }
        };
        if let Some(reach) = &mut self.std_reach {
            reach.extend(
                instances
                    .iter()
                    .filter_map(shiba_mono::Instance::def)
                    .filter_map(|def| std_module_of(&ctxt, def)),
            );
        }
        let instances = Teardown::deferred(instances, skip, graveyard);
        self.extend(sink);
        if self.has_errors() {
            return Err(self.aborted());
        }
        if self.std_reach.is_some() {
            return Ok(Artifacts::default());
        }
        self.line_bases = self.line_bases_of(&package, &pkg.name);
        let kept_statics = self.kept_statics(&ctxt);
        let options = CodegenOptions {
            package: pkg.name.clone(),
            target: self.options.target.clone(),
            is_program,
            static_library: (self.options.static_library()).then(|| self.unwinds()),
            // A dev `opt >= 2` takes release's inlining, one object.
            optimize: self.options.profile == Profile::Release || self.dev_opt() >= 2,
            speed: self.dev_opt() >= 1,
            sources: self.codegen_sources(),
            calling_statics: kept_statics
                .iter()
                .filter(|&&def| shiba_mono::points_at_code(&ctxt, def))
                .map(|&def| {
                    shiba_mono::symbol(&ctxt, &pkg.name, def, &shiba_types::Substs::empty())
                })
                .collect(),
            kept_statics,
            threads: thread_count(),
            overflow_checks: self.overflow_checks(),
            target_cpu: self.target_cpu(),
            deps_roots: self.deps_roots(pkg),
            deps_opt: self.deps_opt().unwrap_or(0),
        };
        let cache = incremental::Manifest::dir(&self.options.out_dir);
        // One object per unit when the cache can hold them.
        let split = planned.is_some()
            || (self.reuse_objects() && !instances.is_empty() && incremental::usable(&cache));
        let mut artifacts = Artifacts::default();
        let mut named: Option<Vec<PathBuf>> = None;
        let units = if let Some(units) = planned {
            let _timing = Timing::start("codegen");
            let split = match shiba_codegen::Units::partial(
                &ctxt,
                &instances,
                &options,
                &units.table.plans,
                units.defined,
                units.main,
                units.renamed,
            ) {
                Ok(split) => split,
                Err(sink) => {
                    self.extend_anchored(sink, &package);
                    return Err(self.aborted());
                }
            };
            if self.verify_mono {
                self.verify_partial(
                    &ctxt,
                    &package,
                    &bodies,
                    &options,
                    &cache,
                    &units.table,
                    &split,
                )?;
            }
            let paths = self.emit_units(&package, &split, &units.table, &cache)?;
            self.next_graph = Some(units.graph);
            self.note_reach(&ctxt, &package);
            paths
        } else if split {
            self.split_codegen(&ctxt, &package, &instances, &options, &cache)?
        } else {
            let sparse = kept.as_mut().and_then(|units| units.sparse.take());
            // The objects a build that changed no key reuses.
            let reuse = sparse.as_ref().and_then(|sparse| sparse.reuse.as_ref());
            let reused: Option<Vec<Vec<u8>>> = reuse.filter(|_| self.verify_mono).map(|files| {
                files
                    .iter()
                    .map(|file| fs::read(file).unwrap_or_default())
                    .collect()
            });
            let mut objects = None;
            // An edit that changes what may unwind needs every instance.
            let unwinds = sparse.as_ref().and_then(|sparse| {
                let unwinds = self.sparse_unwinds(&ctxt, &instances, &pkg.name, sparse)?;
                let dir = incremental::Manifest::dir(&self.options.out_dir).join("llvm");
                partial::save_unwinds(&dir, &unwinds);
                Some(std::sync::Arc::new(unwinds))
            });
            if let (Some(sparse), Some(units), Some(unwinds)) = (&sparse, &kept, unwinds) {
                if self.verify_mono {
                    self.verify_sparse(
                        &ctxt,
                        &package,
                        &bodies,
                        &options,
                        &cache,
                        &units.table,
                        sparse,
                    )?;
                }
                let found = self.whole_codegen(
                    &ctxt,
                    &package,
                    &instances,
                    &options,
                    &pkg.name,
                    Some(sparse),
                    Some(unwinds),
                )?;
                objects = found;
            }
            let objects = if let Some(objects) = objects {
                objects
            } else {
                // The edit needs every instance after all.
                let all = if sparse.is_some() {
                    self.stats.mono_again = true;
                    let _timing = Timing::start("mono");
                    let (all, sink) = self.collect_lazily(&ctxt, (&*bodies).into(), false);
                    self.extend(sink);
                    if self.has_errors() {
                        return Err(self.aborted());
                    }
                    Some(all)
                } else {
                    None
                };
                let list = all.as_deref().unwrap_or(&instances);
                if let (Some(units), true) = (&kept, self.verify_mono) {
                    self.verify_whole(&ctxt, &package, list, &options, &cache, &units.table)?;
                }
                let found = self
                    .whole_codegen(&ctxt, &package, list, &options, &pkg.name, None, None)?
                    .ok_or_else(|| Aborted::Internal("a whole list was refused".to_string()))?;
                if let Some(reused) = &reused {
                    verify_reuse(reused, &found.0)?;
                }
                found
            };
            let (objects, ids) = objects;
            named = ids;
            // The graph the next build's mono starts from.
            self.next_graph = match kept {
                Some(units) => Some(units.graph),
                None => self.whole_graph(&ctxt, &package, &instances, &options),
            };
            // The whole path answers `want_reach` as the partial one does.
            self.note_reach(&ctxt, &package);
            artifacts.object = objects.first().cloned();
            for extra in objects.iter().skip(1) {
                artifacts.extra.push(extra.clone());
            }
            objects
        };
        if self.gate().is_some_and(Gate::shut) {
            return Ok(Artifacts::default());
        }
        let mut units = units;
        if let Some(lines) = self.line_unit(&options, &cache)? {
            if let Some(named) = &mut named {
                named.push(lines.clone());
            }
            units.push(lines);
        }
        if let Some(flags) = self.panic_unit(&options)? {
            if let Some(named) = &mut named {
                named.push(flags.clone());
            }
            units.push(flags);
        }
        if self.options.emit == Emit::Object {
            return Ok(artifacts);
        }

        let kind = match self.options.emit {
            Emit::Cdylib | Emit::Python | Emit::Rust => OutputKind::Cdylib,
            Emit::Staticlib => OutputKind::Staticlib,
            _ => OutputKind::Exe,
        };
        let output = self.options.out_dir.join(shiba_link::output_name(
            &pkg.name,
            kind,
            &self.options.target,
        ));
        mark("before c_objects");
        let (mut c_objects, mut c_libs) = self.c_objects(&package);
        c_objects.extend(self.resource_file(&pkg.name)?);
        mark("c_objects (pkg-config)");
        if self.has_errors() {
            return Err(self.aborted());
        }
        if self.no_console
            && kind == OutputKind::Exe
            && shiba_link::is_windows(&self.options.target)
        {
            c_libs.push(shiba_link::NO_CONSOLE.to_string());
        }
        // A Windows DLL exports only what its link names, where an ELF or
        // Mach-O library exports every global: list each plain-named function
        // in a `.def` file. A name a `.def` list cannot carry is refused.
        if kind == OutputKind::Cdylib && shiba_link::is_windows(&self.options.target) {
            let names = export::linker_exports(&ctxt, &package);
            let mut refused = false;
            for (name, span) in &names {
                if !export::is_exportable_name(name) {
                    refused = true;
                    self.sink.emit(Diagnostic::error(
                        codes::E0601,
                        *span,
                        format!("`{name}` cannot be the name of a Windows DLL export"),
                    ));
                }
            }
            if refused {
                return Err(self.aborted());
            }
            let definition = self.options.out_dir.join(format!("{}.def", pkg.name));
            let mut text = format!("LIBRARY {}\nEXPORTS\n", pkg.name);
            for (name, _) in &names {
                // link.exe takes quotes as part of the name, so a `.def` keyword
                // is exported by a flag instead.
                if export::is_def_keyword(name) {
                    c_libs.push(format!("-Xlinker /EXPORT:{name}"));
                } else {
                    text.push_str(&format!("    {name}\n"));
                }
            }
            fs::write(&definition, text).map_err(internal)?;
            // `-Xlinker`, not `-Wl,`: the path may hold a comma.
            c_libs.push(format!("-Xlinker /DEF:{}", definition.display()));
        }
        // Without LLVM, the key is what the link reads.
        if let Some((gate, bases)) = self.gate_renaming().filter(|_| !self.uses_llvm()) {
            use sha2::Digest;
            let mut hasher = sha2::Sha256::new();
            let strip = self.strip_mode(kind);
            let shape = (&c_libs, kind, strip, &self.options.target, bases);
            hasher.update(format!("{shape:?}").as_bytes());
            for path in units.iter().chain(&c_objects) {
                let bytes = fs::read(path).map_err(internal)?;
                hasher.update((bytes.len() as u64).to_le_bytes());
                hasher.update(gate.scrub(&bytes));
            }
            if !gate.ask(&hasher.finalize().into()) {
                return Ok(artifacts);
            }
        }
        // A split build whose link inputs and output are unchanged keeps
        // the output; so does a whole one whose objects are all keyed.
        let stamped = if split { Some(&units) } else { named.as_ref() };
        let stamp = if let Some(stamped) = stamped {
            let emit = self.options.emit;
            // A rerun `build.shiba` may have rewritten a library it links.
            let mut read = c_objects.clone();
            read.push(
                self.options
                    .out_dir
                    .join(shiba_pkg::out::BUILD)
                    .join("stamp"),
            );
            for (script, _) in &self.options.build_scripts {
                read.push(self.build_dir_for(script).join("stamp"));
            }
            incremental::link_stamp(
                stamped,
                &read,
                &c_libs,
                kind,
                emit,
                &self.options.target,
                &output,
                self.strip_mode(kind),
            )
        } else {
            None
        };
        mark("link stamp");
        let old = self.manifest.as_ref().and_then(|old| old.link);
        let fresh = stamp
            .is_some_and(|stamp| old.is_some() && incremental::output_stamp(stamp, &output) == old);
        self.link_time = std::time::Duration::ZERO;
        if !fresh {
            if let Some(next) = &mut self.next {
                next.link = None;
            }
            let mut objects = units;
            objects.extend(c_objects);
            let started = std::time::Instant::now();
            let linked = {
                let _timing = Timing::start("link");
                make_way(&output);
                link(&objects, &output, kind, &c_libs, &self.options.target)
            };
            self.link_time = started.elapsed();
            if let Err(error) = linked {
                let mut sink = ErrorSink::new();
                sink.emit(error.diagnostic());
                self.extend_anchored(sink, &package);
                return Err(self.aborted());
            }
            shiba_link::strip(&output, self.strip_mode(kind), &self.options.target);
            self.stats.linked = true;
            if let Some(next) = &mut self.next {
                next.link = stamp.and_then(|stamp| incremental::output_stamp(stamp, &output));
            }
        }
        artifacts.output = Some(output);
        // SPEC §8.6: a library comes with the C header that declares it, and
        // `--emit python` or `--emit rust` adds another language's bindings.
        if matches!(
            self.options.emit,
            Emit::Cdylib | Emit::Staticlib | Emit::Python | Emit::Rust
        ) {
            let library = shiba_link::output_name(&pkg.name, kind, &self.options.target);
            let surface = export::Surface::of(&ctxt, &package, &pkg.name, &library);
            let header = self.options.out_dir.join(format!("{}.h", pkg.name));
            fs::write(&header, surface.header(&ctxt)).map_err(internal)?;
            artifacts.extra.push(header);
            match self.options.emit {
                Emit::Python => {
                    let path = self.options.out_dir.join(format!("{}.py", pkg.name));
                    fs::write(&path, surface.python(&ctxt)).map_err(internal)?;
                    artifacts.extra.push(path);
                }
                Emit::Rust => {
                    let dir = self.options.out_dir.join(format!("{}-sys", pkg.name));
                    for (relative, text) in surface.rust(&ctxt) {
                        let path = dir.join(relative);
                        if let Some(parent) = path.parent() {
                            fs::create_dir_all(parent).map_err(internal)?;
                        }
                        fs::write(&path, text).map_err(internal)?;
                        artifacts.extra.push(path);
                    }
                }
                _ => {}
            }
        }
        Ok(artifacts)
    }

    /// Whether it makes no code, and so needs nothing of the target's.
    fn only_checks(&self) -> bool {
        matches!(self.options.emit, Emit::Check | Emit::Ast | Emit::Sir)
    }

    /// Whether this build links, and so compiles its C dependencies.
    fn links(&self) -> bool {
        !matches!(
            self.options.emit,
            Emit::Check | Emit::Ast | Emit::Sir | Emit::Object
        )
    }

    /// The resources of the program this build links, if it is one for Windows.
    fn resources(&self) -> Option<&shiba_pkg::WindowsResources> {
        let program =
            self.options.emit == Emit::Exe && shiba_link::is_windows(&self.options.target);
        self.options.windows.as_ref().filter(|_| program)
    }

    /// Write the `.res` file with [`Self::resources`] for the program `name`.
    fn resource_file(&mut self, name: &str) -> Result<Option<PathBuf>, Aborted> {
        let Some(resources) = self.resources() else {
            return Ok(None);
        };
        let bytes = match resources.build(&self.options.root, name) {
            Ok(bytes) => bytes,
            // One that changed since the manifest was read.
            Err(faults) => {
                for fault in faults {
                    let found = Diagnostic::error(codes::E1023, Span::dummy(), fault.message);
                    self.sink.emit(found);
                }
                return Err(self.aborted());
            }
        };
        // Not beside the program, where `[resources]` may put a file of this name.
        let dir = self.options.out_dir.join(shiba_pkg::out::C);
        fs::create_dir_all(&dir).map_err(internal)?;
        let path = dir.join(format!("{name}.res"));
        // The same bytes keep their time, by which the link knows them.
        if fs::read(&path).ok().as_deref() != Some(&bytes) {
            fs::write(&path, bytes).map_err(internal)?;
        }
        Ok(Some(path))
    }

    /// Start compiling the C dependencies a linking build will link in
    /// [`Session::c_objects`].
    fn ask_pkg_config(&mut self) {
        self.c_ahead = None;
        if !self.links() || self.options.c_deps.is_empty() {
            return;
        }
        let (root, out_dir) = (self.options.root.clone(), self.options.out_dir.clone());
        let (deps, target) = (self.options.c_deps.clone(), self.options.target.clone());
        let build = move || c_build(&root, &out_dir, &deps, &target);
        self.c_ahead = std::thread::Builder::new().spawn(build).ok();
    }

    /// Compile the C sources `[dependencies.c]` names, and collect the
    /// libraries to link with them.
    fn c_objects(&mut self, package: &Package) -> (Vec<PathBuf>, Vec<String>) {
        let mut sink = ErrorSink::new();
        let built = self.c_ahead.take().and_then(|ahead| ahead.join().ok());
        let (mut objects, static_archives, mut libs, errors) = built.unwrap_or_else(|| {
            let options = &self.options;
            c_build(
                &options.root,
                &options.out_dir,
                &options.c_deps,
                &options.target,
            )
        });
        for error in errors {
            sink.emit(error);
        }
        if timing_on() {
            let hits = ccache::HITS.swap(0, Ordering::Relaxed);
            let misses = ccache::MISSES.swap(0, Ordering::Relaxed);
            if hits + misses > 0 || !self.options.c_deps.is_empty() {
                eprintln!("c-objects hit {hits} miss {misses}");
            }
        }
        if self.python {
            match python_flags() {
                Ok(flags) => libs.extend(flags),
                Err(why) => sink.emit(Diagnostic::error(codes::E1014, Span::dummy(), why)),
            }
        }
        objects.extend(std::mem::take(&mut self.cpp_objects));
        // After every object, so a one-pass linker resolves them.
        objects.extend(static_archives);
        libs.extend(std::mem::take(&mut self.cpp_libs));
        libs.extend(std::mem::take(&mut self.build_libs));
        self.extend_anchored(sink, package);
        (objects, libs)
    }

    /// Read, lex and parse every file of the package.
    fn load(&mut self, pkg: &PackageSource) -> Result<Vec<Loaded>, Aborted> {
        if let Some(mut resident) = self.resident.take() {
            let loaded = self.load_resident(pkg, &mut resident);
            self.resident = Some(resident);
            return loaded;
        }
        // Reading a thousand files is a third of this pass, so the reads run on
        // the same threads as the parses; `add_file` still numbers them in
        // order, which every diagnostic depends on.
        // What `select_std` read is not read again.
        let mut ahead = std::mem::take(&mut self.read_ahead);
        let mut texts: Vec<Option<Result<String, String>>> = pkg
            .files
            .iter()
            .map(|item| {
                let text = ahead.remove(&item.path).filter(|_| item.text.is_none());
                if text.is_none() {
                    // Read again below, so the hash is not this text's.
                    self.read_keys.remove(&item.path);
                }
                text.map(Ok)
            })
            .collect();
        let missing: Vec<usize> = (0..texts.len()).filter(|&at| texts[at].is_none()).collect();
        let read = parallel_map(self.threads, &missing, |&at| {
            let item = &pkg.files[at];
            match &item.text {
                Some(text) => Ok(text.clone()),
                None => fs::read_to_string(&item.path)
                    .map_err(|why| format!("{}: {why}", item.path.display())),
            }
        });
        for (at, text) in missing.into_iter().zip(read) {
            texts[at] = Some(text);
        }
        let mut ids = Vec::with_capacity(pkg.files.len());
        for (item, text) in pkg.files.iter().zip(texts.into_iter().flatten()) {
            let text = text.map_err(|why| self.unreadable(&item.path, why))?;
            ids.push(self.sources.add_file(&item.path, text));
        }
        // Every disk text this build read, for the next pass.
        if let Some(cache) = &self.shared_parses {
            cache.keep_texts(|| {
                let disk = (pkg.files.iter().zip(&ids))
                    .filter(|(item, _)| item.text.is_none())
                    .map(|(item, &id)| (item.path.clone(), self.sources.text(id).to_string()));
                (self.build_started, ahead.into_iter().chain(disk).collect())
            });
        }
        self.mark_foreign(pkg, &ids);
        // Files parse on several threads; diagnostics merge in file order.
        let sources = &self.sources;
        let incremental = self.incremental();
        let jobs: Vec<(FileId, bool, usize)> = (ids.iter().zip(&pkg.files).enumerate())
            .map(|(at, (&id, item))| (id, in_std(&item.module), at))
            .collect();
        // Each file's config, and whether its package is under test.
        let configs: Vec<_> = (pkg.files.iter())
            .map(|item| (self.cfg_of(&item.module), self.under_test(&item.module)))
            .collect();
        let size = |&(id, ..): &(FileId, bool, usize)| sources.text(id).len();
        let shared = self.shared_std.as_ref().filter(|_| !self.options.strict);
        let parses = self.shared_parses.as_ref().filter(|_| !self.options.strict);
        // One package's worth of parses is what `check` can ask for; a
        // bigger cache is a bigger peak, not a bigger hit.
        let capacity = jobs.len();
        let parsed = parallel_map_largest_first(self.threads, &jobs, size, |&(id, std, at)| {
            let (config, under) = (&configs[at].0, configs[at].1);
            // A file's expansion is keyed by its own config, `test`
            // off when its text cannot ask for it.
            let mentions = parses::mentions_test(sources.text(id));
            let key = parses::config_key(config, config.test && mentions);
            if let Some(cache) = shared.filter(|_| std) {
                let (path, text) = (sources.path(id), sources.text(id));
                let portable = sources.portable(id);
                if let Some((file, interface)) =
                    cache.get(path, &portable, text, config, incremental, id)
                {
                    return (
                        file,
                        interface,
                        ErrorSink::new(),
                        Some(Default::default()),
                        false,
                    );
                }
            }
            // A parse another session of this command already made.
            let portable = parses.map(|_| sources.portable(id));
            let entry = parses
                .zip(portable.as_ref())
                .map(|(_, portable)| parses::Entry {
                    portable,
                    text: sources.text(id),
                    incremental,
                    std,
                    id,
                    config: &key,
                });
            if let (Some(cache), Some(entry)) = (parses, &entry) {
                if let Some(parse) = cache.get(entry) {
                    let mut sink = ErrorSink::new();
                    sink.extend(parse.diagnostics.clone());
                    let done = parse.expanded.map(|(_, cfg, expand)| (cfg, expand));
                    return (parse.file, parse.interface, sink, done, true);
                }
            }
            let mut sink = ErrorSink::new();
            let home = if parses.is_some() { parses::home() } else { id };
            let tokens = tokenize(home, sources.text(id), &mut sink);
            let mut file = parse_file(home, sources.text(id), &tokens, &mut sink);
            let interface = parses::interface(
                &sources.portable(id),
                sources.text(id),
                &file,
                std,
                incremental,
            );
            if let Some(cache) = parses {
                // A file `cfg(test)` cannot reach is filtered and
                // expanded once, for both passes; its diagnostics wait for
                // their place in `expand_fresh`. So is a file of a
                // package not under test, which never sees `cfg(test)`.
                let imports =
                    (file.items.iter()).any(|item| matches!(item.kind, ast::ItemKind::Import(_)));
                let expanded = (sink.is_empty() && !imports && (!mentions || !under)).then(|| {
                    let (mut cfg, mut expand) = (ErrorSink::new(), ErrorSink::new());
                    shiba_resolve::cfg::filter(&mut file, config, &mut cfg);
                    shiba_resolve::expand(&mut file, home, &mut expand);
                    (key.as_str().into(), cfg.take(), expand.take())
                });
                let parse = parses::Parse {
                    file,
                    interface: interface.clone(),
                    diagnostics: sink.diagnostics().to_vec(),
                    expanded,
                };
                let given = cache.put(entry.as_ref().expect("the cache's entry"), parse, capacity);
                // The parse's own diagnostics moved with its tree: `sink`
                // still holds them under the id the parse was made at.
                let mut sink = ErrorSink::new();
                sink.extend(given.diagnostics.clone());
                let done = given.expanded.map(|(_, cfg, expand)| (cfg, expand));
                return (given.file, given.interface, sink, done, false);
            }
            (file, interface, sink, None, false)
        });
        let mut shared_count = 0;
        let mut parsed_count = 0;
        let mut loaded = Vec::with_capacity(ids.len());
        for ((item, id), (file, interface, mut sink, done, reused)) in
            pkg.files.iter().zip(ids).zip(parsed)
        {
            self.sink.extend(sink.take());
            if reused {
                shared_count += 1;
            } else {
                parsed_count += 1;
            }
            loaded.push(Loaded {
                module: item.module.clone(),
                file,
                id,
                interface,
                // A shared file comes filtered and expanded.
                expanded: done,
            });
        }
        if timing_on() && parses.is_some() {
            eprintln!(
                "load: {parsed_count} of {} parsed, {shared_count} shared",
                loaded.len()
            );
            let taken = parses.map_or(0, |cache| cache.expanded_taken.load(Ordering::Relaxed));
            eprintln!("expanded: {taken} taken filtered and expanded");
        }
        // A parse error does not stop the run. The files that parsed keep
        // their items, resolve and typeck report what they can, and the report
        // stays in phase order; a body inside a broken item is skipped as a
        // cascade (see `broken_spans`).
        Ok(loaded)
    }

    /// `W0008` is advice for the package being built, not for what it uses.
    fn mark_foreign(&mut self, pkg: &PackageSource, ids: &[FileId]) {
        for (&id, item) in ids.iter().zip(&pkg.files) {
            let foreign = item.module.0.first().is_some_and(|name| {
                (name.as_str() == "std" && !self.check_std)
                    // By tree name: a module of the package may have a dependency's.
                    || pkg.trees.iter().any(|(_, tree)| tree == name.as_str())
            });
            if foreign {
                self.foreign_files.insert(id);
            }
        }
    }

    /// [`Session::load`] through `resident`: a file whose stamp or hash is
    /// unchanged is not read again, and is not parsed again when it would
    /// get the same id. Its AST comes already filtered and expanded when the
    /// last build's fits and nothing needs the raw ones (docs/architecture.md, Resident compiler).
    fn load_resident(
        &mut self,
        pkg: &PackageSource,
        resident: &mut Resident,
    ) -> Result<Vec<Loaded>, Aborted> {
        let mut start = std::time::Instant::now();
        let mut lap = |label: &str| {
            if timing_on() {
                let now = std::time::Instant::now();
                let millis = now.duration_since(start).as_secs_f64() * 1000.0;
                eprintln!("{label:<10} {millis:>9.1} ms");
                start = now;
            }
        };
        resident.absorb();
        self.front = resident.take_front();
        lap("absorb");
        let mut edited = self.front.is_some().then(Vec::new);
        // A text the replay check read is compared, not read again.
        let ahead = std::mem::take(&mut self.read_ahead);
        let stamps = std::mem::take(&mut self.read_stamps);
        let probes = parallel_map(self.threads, &pkg.files, |item| match &item.text {
            Some(_) => Ok(None),
            None => match (ahead.get(&item.path), stamps.get(&item.path)) {
                (Some(text), Some(&stamp)) => Ok(Some(resident.compare(
                    &item.path,
                    text.as_str().into(),
                    stamp,
                ))),
                _ => resident.probe(&item.path).map(Some),
            },
        });
        drop(ahead);
        lap("probe");
        let mut ids = Vec::with_capacity(pkg.files.len());
        let mut found = Vec::with_capacity(pkg.files.len());
        let mut read = 0;
        for (item, probe) in pkg.files.iter().zip(probes) {
            let probe = probe.map_err(|why| self.unreadable(&item.path, why))?;
            let id = match (&probe, &item.text) {
                (_, Some(text)) => self.sources.add_file(&item.path, text.as_str()),
                (Some(resident::Probe::Changed { text, lines, .. }), None) => {
                    read += 1;
                    self.sources
                        .add_file_shared(&item.path, text.clone(), lines.clone())
                }
                // The resident's text and line index, not a copy.
                (Some(resident::Probe::Same(_)) | None, None) => {
                    match resident.files.get(&item.path) {
                        Some(entry) => self.sources.add_file_shared(
                            &item.path,
                            entry.text.clone(),
                            entry.lines.clone(),
                        ),
                        None => self.sources.add_file(&item.path, ""),
                    }
                }
            };
            ids.push(id);
            found.push(probe);
        }
        lap("texts");
        // The resident path marks them too.
        self.mark_foreign(pkg, &ids);
        let incremental = self.incremental();
        // The parse each unchanged file can reuse.
        let fits: Vec<bool> = ids
            .iter()
            .zip(&pkg.files)
            .zip(&found)
            .map(|((&id, item), probe)| {
                matches!(probe, Some(resident::Probe::Same(_)))
                    && resident
                        .files
                        .get(&item.path)
                        .and_then(|entry| entry.parsed.as_ref())
                        .is_some_and(|parsed| parsed.fits(id, &item.module, incremental))
            })
            .collect();
        let sources = &self.sources;
        let jobs: Vec<(FileId, &PackageFile, bool)> = ids
            .iter()
            .zip(&pkg.files)
            .zip(&fits)
            .map(|((&id, item), &fit)| (id, item, fit))
            .collect();
        let shared_parses = self.shared_parses.as_ref().filter(|_| !self.options.strict);
        let capacity = jobs.len();
        let fresh = parallel_map(self.threads, &jobs, |&(id, item, fit)| {
            let std = in_std(&item.module);
            if fit {
                // Do not hand the resident's parse to the cache here: that
                // deep-clones every cached AST on every build (0.6 CPU-s on a
                // large package, against 0.16 saved by sharing). A warm daemon
                // that needs no parse replays and never reaches `load`; the
                // plain pass fills the cache when it does parse.
                return None;
            }
            // A parse the plain pass of this command already made.
            if let Some(cache) = shared_parses {
                let portable = sources.portable(id);
                let entry = parses::Entry {
                    portable: &portable,
                    text: sources.text(id),
                    incremental,
                    std,
                    id,
                    // A resident expands its own: never an expanded parse.
                    config: "",
                };
                if let Some(parse) = cache.get(&entry) {
                    let imports = parse
                        .file
                        .items
                        .iter()
                        .any(|item| matches!(item.kind, ast::ItemKind::Import(_)));
                    return Some(resident::Parsed {
                        id,
                        module: item.module.clone(),
                        incremental,
                        imports,
                        shared: true,
                        file: parse.file,
                        shed: false,
                        interface: parse.interface,
                        diagnostics: parse.diagnostics,
                    });
                }
            }
            let mut sink = ErrorSink::new();
            let home = if shared_parses.is_some() {
                parses::home()
            } else {
                id
            };
            let tokens = tokenize(home, sources.text(id), &mut sink);
            let file = parse_file(home, sources.text(id), &tokens, &mut sink);
            let interface = parses::interface(
                &sources.portable(id),
                sources.text(id),
                &file,
                std,
                incremental,
            );
            let imports = file
                .items
                .iter()
                .any(|item| matches!(item.kind, ast::ItemKind::Import(_)));
            if let Some(cache) = shared_parses {
                let parse = parses::Parse {
                    file,
                    interface: interface.clone(),
                    diagnostics: sink.diagnostics().to_vec(),
                    expanded: None,
                };
                let entry = parses::Entry {
                    portable: &sources.portable(id),
                    text: sources.text(id),
                    incremental,
                    std,
                    id,
                    // A resident expands its own: never an expanded parse.
                    config: "",
                };
                let given = cache.put(&entry, parse, capacity);
                return Some(resident::Parsed {
                    id,
                    module: item.module.clone(),
                    incremental,
                    imports,
                    shared: false,
                    file: given.file,
                    shed: false,
                    interface: given.interface,
                    diagnostics: given.diagnostics,
                });
            }
            Some(resident::Parsed {
                id,
                module: item.module.clone(),
                incremental,
                imports,
                shared: false,
                file,
                shed: false,
                interface,
                diagnostics: sink.take(),
            })
        });
        lap("parse");
        // Generating bindings and the canonical-form check read raw ASTs, so
        // a file that has an `import` — and every file under `--strict` —
        // keeps its raw parse; the rest reuse the expansion the last build
        // made.
        let strict = self.options.strict;
        let raw: Vec<bool> = pkg
            .files
            .iter()
            .zip(&fresh)
            .map(|(item, fresh)| {
                if strict {
                    return true;
                }
                let cached = || {
                    resident
                        .files
                        .get(&item.path)
                        .and_then(|entry| entry.parsed.as_ref())
                };
                fresh
                    .as_ref()
                    .or_else(cached)
                    .is_none_or(|parsed| parsed.imports)
            })
            .collect();
        let mut loaded = Vec::with_capacity(ids.len());
        let mut clone = Vec::new();
        let mut parsed_count = 0;
        let mut shared_count = 0;
        let mut includes_hashed = 0;
        for (index, (((item, id), probe), fresh)) in
            pkg.files.iter().zip(ids).zip(found).zip(fresh).enumerate()
        {
            if let Some(list) = &mut edited {
                // A changed file whose text outside its bodies is the same.
                let edit = match (&probe, &fresh) {
                    // The last build compiled an editor buffer for this
                    // file, so the HIR it left is that text's; lower this one
                    // again from what is on disk.
                    (Some(resident::Probe::Same(_)), None) => {
                        Some(resident.overlays.contains_key(&item.path))
                    }
                    (Some(resident::Probe::Changed { text, .. }), Some(parsed)) => resident
                        .files
                        .get(&item.path)
                        .and_then(|old| Some((&old.text, old.parsed.as_ref()?)))
                        .filter(|(old, was)| {
                            #[cfg(test)]
                            if incremental::WRONG_KEY.get() {
                                return incremental::same_interface(
                                    &was.interface,
                                    &parsed.interface,
                                );
                            }
                            incremental::same_but_bodies(old, &was.file_of(old), text, &parsed.file)
                        })
                        .map(|_| true),
                    // An open buffer: the text the last build saw, from
                    // the editor or from disk, so a body edit in an editor
                    // reuses the front end too.
                    (None, Some(parsed)) => item.text.as_ref().and_then(|text| {
                        let (old, file) =
                            if let Some((old, file)) = resident.overlays.get(&item.path) {
                                (old.as_str(), Cow::Borrowed(file))
                            } else {
                                let entry = resident.files.get(&item.path)?;
                                (&*entry.text, entry.parsed.as_ref()?.file_of(&entry.text))
                            };
                        incremental::same_but_bodies(old, &file, text, &parsed.file).then_some(true)
                    }),
                    _ => None,
                };
                match edit {
                    Some(edit) => list.push(edit),
                    None => edited = None,
                }
            }
            let config = &self.file_config(&item.module);
            let (file, interface, expanded, diagnostics) = if let Some(parsed) = fresh {
                if parsed.shared {
                    shared_count += 1;
                } else {
                    parsed_count += 1;
                }
                let file = parsed.file.clone();
                let interface = parsed.interface.clone();
                let diagnostics = parsed.diagnostics.clone();
                if let Some(probe) = probe {
                    resident.overlays.remove(&item.path);
                    resident.update(&item.path, probe, Some(parsed));
                } else if let Some(text) = &item.text {
                    // An editor buffer, kept for the next check's
                    // body comparison.
                    resident
                        .overlays
                        .insert(item.path.clone(), (text.clone(), file.clone()));
                }
                (file, interface, None, diagnostics)
            } else {
                if let Some(probe) = probe {
                    resident.update(&item.path, probe, None);
                }
                let entry = resident.files.get_mut(&item.path);
                let entry = entry.expect("a file with a parse to reuse is cached");
                let taken = (!raw[index])
                    .then(|| entry.take_expanded(id, config, &mut includes_hashed))
                    .flatten();
                let parsed = entry.parsed.as_ref().expect("a reused parse exists");
                let diagnostics = parsed.diagnostics.clone();
                let interface = parsed.interface.clone();
                if let Some(expanded) = taken {
                    let kept = Some((expanded.cfg, expanded.expand));
                    (expanded.file, interface, kept, diagnostics)
                } else {
                    clone.push(loaded.len());
                    (ast::File::default(), interface, None, diagnostics)
                }
            };
            self.sink.extend(diagnostics);
            loaded.push(Loaded {
                module: item.module.clone(),
                file,
                id,
                interface,
                expanded,
            });
        }
        // A file this build read from disk no longer holds the last
        // build's editor buffer, so the next one compares against the disk.
        for item in pkg.files.iter().filter(|item| item.text.is_none()) {
            resident.overlays.remove(&item.path);
        }
        // Unchanged files without a usable expanded AST copy their parse.
        let copies = parallel_map(self.threads, &clone, |&index| {
            resident
                .files
                .get(&pkg.files[index].path)
                .and_then(|entry| Some(entry.parsed.as_ref()?.file_of(&entry.text).into_owned()))
                .unwrap_or_default()
        });
        for (index, file) in clone.into_iter().zip(copies) {
            loaded[index].file = file;
        }
        let present: FxHashSet<&Path> = pkg.files.iter().map(|item| item.path.as_path()).collect();
        resident
            .files
            .retain(|path, _| present.contains(path.as_path()));
        resident
            .overlays
            .retain(|path, _| present.contains(path.as_path()));
        self.edited = edited;
        resident.stats.files = pkg.files.len();
        resident.stats.read = read;
        resident.stats.parsed = parsed_count;
        resident.stats.includes_hashed = includes_hashed;
        if timing_on() && shared_parses.is_some() {
            // The resident path's own count, so a daemon check can be
            // compared with an in-process one.
            eprintln!(
                "load: {parsed_count} of {} parsed, {shared_count} shared",
                pkg.files.len()
            );
        }
        lap("load rest");
        // As in `load`, a parse error no longer ends the run here.
        Ok(loaded)
    }

    /// The front end the last build left, when this build's files are
    /// its files with only bodies changed and `collect` made the same
    /// definitions up to spans; otherwise it is buried.
    fn reusable_front(
        &mut self,
        loaded: &[Loaded],
        package: &Package,
        pkg: &PackageSource,
    ) -> Option<resident::Front> {
        let front = self.front.take()?;
        let meta = &front.meta;
        // The generated files follow every source file and have no
        // `edited` flag, so they are reused only while their text is the one
        // the last build generated (a changed header keeps its path, id and
        // module, and would otherwise serve stale bindings).
        let generated = self.generated.len();
        let same_files = meta.generated == self.generated
            && meta.uses == pkg.uses
            && self.edited.as_ref().is_some_and(|edited| {
                edited.len() + generated == loaded.len()
                    && meta.files.len() == loaded.len()
                    && loaded
                        .iter()
                        .zip(&meta.files)
                        .all(|(item, (path, id, module, config))| {
                            item.id == *id
                                && item.module == *module
                                && self.sources.path(item.id) == path
                                && self.file_config(&item.module) == *config
                        })
            });
        // The old front fills `package`'s holes with std bodies.
        let same_defs = meta.collected == package.len() as usize
            && front.package.len() as usize >= meta.collected
            && (0..package.len()).all(|index| {
                let id = DefId::new(package.pkg, index);
                package.is_hole(id)
                    || front.package.contains(id) && {
                        let (old, new) = (front.package.def(id), package.def(id));
                        old.kind == new.kind
                            && old.name == new.name
                            && old.parent == new.parent
                            && old.vis == new.vis
                    }
            });
        if same_files && same_defs {
            // One flag per loaded file, so `resolve_again` and the edited set
            // below see a body-only edit for the generated files too.
            if let Some(edited) = &mut self.edited {
                edited.resize(loaded.len(), false);
            }
            return Some(front);
        }
        if let Some(resident) = &self.resident {
            resident.bury(front.package);
            resident.bury(front.ctxt);
        }
        None
    }

    /// What one file's includes read, each file with the hash of what it
    /// held, in path order.
    fn hash_files(read: &[(PathBuf, [u8; 32])]) -> Vec<(PathBuf, [u8; 32])> {
        let mut pairs = read.to_vec();
        pairs.sort();
        pairs.dedup();
        pairs
    }

    /// The `#[cfg]` answers for a file, which differ in std.
    fn file_config(&self, module: &ModulePath) -> String {
        format!("{:?}", self.cfg_of(module))
    }

    /// The `cfg` config of `module`'s file. `in_std` for std's, whose
    /// items alone may carry `#[may_dangle]`; `cfg(test)` only for the
    /// package under test, as rustc sets it for the crate under test alone.
    fn cfg_of(&self, module: &ModulePath) -> shiba_resolve::cfg::Config {
        let mut config = self.options.config.clone();
        config.in_std = in_std(module);
        config.test &= self.under_test(module);
        config.dep_features.clear();
        config.off_deps.clear();
        if let Some(features) = self.dependency(module) {
            config.features.clone_from(features);
        }
        config
    }

    /// Whether `module` belongs to the package under test.
    fn under_test(&self, module: &ModulePath) -> bool {
        self.dependency(module).is_none()
    }

    /// The features of the dependency that holds `module`, if one does.
    fn dependency(&self, module: &ModulePath) -> Option<&Vec<String>> {
        self.dep_features.get(module.0.first()?)
    }

    /// Read `#![windows_subsystem = ".."]`, which a program's main file alone
    /// may set. A test program keeps its console.
    fn read_subsystem(&mut self, loaded: &[Loaded]) {
        self.no_console = false;
        for item in loaded {
            let Some(attr) = item.file.attrs.first() else {
                continue;
            };
            // A dependency's is checked where that package is built.
            if self.dependency(&item.module).is_some() {
                continue;
            }
            // The root module is a program's file and `src/lib.shiba`.
            let library = self.sources.path(item.id).ends_with("src/lib.shiba");
            if library || !item.module.0.is_empty() {
                self.emit(Diagnostic::error(
                    codes::E0501,
                    attr.span,
                    "`windows_subsystem` is for a program's main file",
                ));
                continue;
            }
            let config = self.cfg_of(&item.module);
            let mut sink = ErrorSink::new();
            let set = shiba_resolve::cfg::windows_subsystem(&item.file, &config, &mut sink);
            self.sink.extend(sink.take());
            self.no_console |= !config.test && set.as_deref() == Some("windows");
        }
    }

    /// The `cfg` filter and derive expansion of a resident session: a file
    /// already expanded replays its diagnostics, any other keeps its own for
    /// the next build.
    fn expand_resident(&mut self, loaded: &mut [Loaded], pkg: &PackageSource) {
        let mut filtered = Vec::with_capacity(loaded.len());
        for item in loaded.iter_mut() {
            let per_file = self.cfg_of(&item.module);
            let diagnostics = if let Some((cfg, _)) = &item.expanded {
                cfg.clone()
            } else {
                let mut sink = ErrorSink::new();
                shiba_resolve::cfg::filter(&mut item.file, &per_file, &mut sink);
                sink.take()
            };
            self.sink.extend(diagnostics.iter().cloned());
            filtered.push(diagnostics);
            if per_file.in_std && self.lazy_std() {
                self.std_files.insert(item.id);
            }
        }
        let mut pending = Vec::new();
        let mut reused = 0usize;
        let mut reexpanded = 0usize;
        for ((index, item), cfg) in loaded.iter_mut().enumerate().zip(filtered) {
            let expand = if let Some((_, expand)) = item.expanded.take() {
                reused += 1;
                // A reused expansion read what the resident recorded for it.
                if let (Some(resident), Some(source)) = (&self.resident, pkg.files.get(index)) {
                    let recorded = resident.includes(&source.path);
                    if !recorded.is_empty() {
                        self.include_keys.insert(
                            item.id,
                            incremental::include_key(recorded, self.sources.anchors()),
                        );
                        self.included
                            .extend(recorded.iter().map(|(path, _)| path.clone()));
                    }
                }
                expand
            } else {
                reexpanded += 1;
                let mut sink = ErrorSink::new();
                shiba_resolve::expand(&mut item.file, item.id, &mut sink);
                let source = pkg.files.get(index).map(|file| file.path.clone());
                if let Some(source) = source {
                    let dir = source
                        .parent()
                        .map(std::path::Path::to_path_buf)
                        .unwrap_or_default();
                    let mut included = Vec::new();
                    shiba_resolve::include::expand(&mut item.file, &dir, &mut sink, &mut included);
                    // The next build may reuse this expansion only while the
                    // files it read still hold what they held.
                    let hashed = Self::hash_files(&included);
                    let key = incremental::include_key(&hashed, self.sources.anchors());
                    // As a reused expansion does: none read, no key.
                    if !hashed.is_empty() {
                        self.include_keys.insert(item.id, key);
                    }
                    // What a file's includes read is part of its bodies: a
                    // changed one lowers them again even though its own text
                    // is untouched.
                    if let Some(source) = pkg.files.get(index) {
                        let before = self.resident.as_ref().map(|resident| {
                            incremental::include_key(
                                resident.includes(&source.path),
                                self.sources.anchors(),
                            )
                        });
                        if before.is_some_and(|before| before != key) {
                            self.includes_edited = true;
                            if let Some(edited) = &mut self.edited {
                                edited[index] = true;
                            }
                        }
                    }
                    if let Some(resident) = &mut self.resident {
                        if let Some(source) = pkg.files.get(index) {
                            resident.set_includes(&source.path, hashed);
                        }
                    }
                    if included
                        .iter()
                        .any(|(path, _)| path.to_string_lossy().starts_with("\0env:"))
                    {
                        self.saw_import = true;
                        self.foreign_import = true;
                    }
                    self.included.extend(
                        included
                            .into_iter()
                            .map(|(path, _)| path)
                            .filter(|path| !path.to_string_lossy().starts_with("\0env:")),
                    );
                }
                sink.take()
            };
            self.sink.extend(expand.iter().cloned());
            if let Some(source) = pkg.files.get(index).filter(|source| source.text.is_none()) {
                pending.push(resident::Pending {
                    index,
                    path: source.path.clone(),
                    id: item.id,
                    config: self.file_config(&item.module),
                    cfg,
                    expand,
                });
            }
        }
        if let Some(resident) = &mut self.resident {
            resident.pending = pending;
            resident.strict = self.options.strict;
            // A cache prints its hits, so the count is in `ping`.
            resident.stats.expansions_reused = reused;
            resident.stats.expansions_made = reexpanded;
        }
        if timing_on() {
            eprintln!(
                "expand: {reexpanded} of {} expanded, {reused} reused",
                loaded.len()
            );
        }
    }

    /// Build the `[dependencies.go]` and `[dependencies.zig]` archives and add
    /// them as C dependencies: each toolchain writes a C header and an archive,
    /// which `import c` and the linker then consume like a `[dependencies.c]`
    /// entry (SPEC §8.5).
    fn build_toolchain_deps(&mut self, loaded: &[Loaded]) {
        let go = self.options.go_deps.clone();
        let zig = self.options.zig_deps.clone();
        if go.is_empty() && zig.is_empty() {
            return;
        }
        let span = loaded
            .iter()
            .find(|item| item.module.is_root())
            .map_or_else(Span::dummy, |item| Span::new(item.id, 0, 0));
        let dir = self.options.out_dir.join(shiba_pkg::out::FFI);
        let _ = fs::create_dir_all(&dir);
        for dep in go {
            let archive = dir.join(format!("{}.a", dep.name));
            let header = dir.join(format!("{}.h", dep.name));
            let args = vec![
                String::from("build"),
                String::from("-buildmode=c-archive"),
                String::from("-o"),
                archive.display().to_string(),
                dep.path.display().to_string(),
            ];
            if self.run_tool("go", &args, span) && header.is_file() {
                if shiba_link::is_windows(&self.options.target) {
                    self.start_go_runtime(&dir, span);
                }
                self.add_c_dep(dep.name, &header, Some(&archive), &dir);
            } else if !header.is_file() {
                self.emit(Diagnostic::error(
                    codes::E1014,
                    span,
                    format!(
                        "`go build` wrote no `{}`; a Go package exports its functions with `//export`",
                        header.display()
                    ),
                ));
            }
        }
        for dep in zig {
            let archive = dir.join(format!("{}.a", dep.name));
            let header = dir.join(format!("{}.h", dep.name));
            let args = vec![
                String::from("build-lib"),
                String::from("-O"),
                String::from("ReleaseFast"),
                format!("-femit-bin={}", archive.display()),
                format!("-femit-h={}", header.display()),
                dep.path.display().to_string(),
            ];
            if self.run_tool("zig", &args, span) && header.is_file() {
                self.add_c_dep(dep.name, &header, Some(&archive), &dir);
            } else if !header.is_file() {
                self.emit(Diagnostic::error(
                    codes::E1014,
                    span,
                    format!(
                        "`zig build-lib` wrote no `{}`; export the functions with `export fn`",
                        header.display()
                    ),
                ));
            }
        }
    }

    /// Report every file that is not in canonical form, with the fix.
    /// The top-level items that hold a parse error.
    fn parse_broken(&self, loaded: &[Loaded]) -> Vec<Span> {
        let errors: Vec<Span> = self
            .diagnostics()
            .iter()
            .filter(|diag| diag.severity == Severity::Error)
            .map(Diagnostic::primary_span)
            .collect();
        loaded
            .iter()
            .flat_map(|item| &item.file.items)
            .filter(|item| errors.iter().any(|&at| within(at, &[item.span])))
            .map(|item| item.span)
            .collect()
    }

    fn check_canonical(&mut self, loaded: &[Loaded]) {
        let mut reports = Vec::new();
        // A file that failed to parse has no canonical form to offer;
        // formatting its partial AST would drop the broken code.
        let unparsed: FxHashSet<FileId> = self
            .diagnostics()
            .iter()
            .filter(|diag| diag.severity == Severity::Error)
            .map(|diag| diag.primary_span().file)
            .collect();
        for item in loaded {
            if unparsed.contains(&item.id) {
                continue;
            }
            let text = self.sources.text(item.id);
            if is_canonical(&item.file, &self.sources, text) {
                continue;
            }
            let span = Span::new(item.id, 0, text.len() as u32);
            let formatted = format_file(&item.file, &self.sources);
            let diag = Diagnostic::error(codes::E0901, span, "the source is not in canonical form")
                .with_fix(Fix::replace(span, formatted));
            reports.push(diag);
        }
        for diag in reports {
            self.emit(diag);
        }
    }

    /// `--strict` rejects every accepted spelling. The formatter rewrites most
    /// of them, so [`Self::check_canonical`] sees them; a `missing-use` spelling
    /// has no canonical form to print — the `use` it implies is not in the AST —
    /// so it is rejected here, once the resolver has reported it. So is the
    /// bare `return` that ends a body, which only the type checker knows may go.
    fn check_strict_spellings(&mut self, wanted: &str) {
        // A file `check_canonical` rejected is reported once.
        let rejected: FxHashSet<FileId> = self
            .diagnostics()
            .iter()
            .filter(|diag| diag.code == codes::E0901 && wanted == "trailing_return")
            .map(|diag| diag.primary_span().file)
            .collect();
        let missing: Vec<Diagnostic> = self
            .diagnostics()
            .iter()
            .filter(|diag| {
                diag.code == codes::W0006
                    && diag.extra.get("spelling").and_then(|value| value.as_str()) == Some(wanted)
                    && !rejected.contains(&diag.primary_span().file)
            })
            .map(|diag| {
                let mut strict = Diagnostic::error(
                    codes::E0901,
                    diag.primary_span(),
                    "the source is not in canonical form",
                );
                if let Some(fix) = diag.certain_fix() {
                    strict = strict.with_fix(fix.clone());
                }
                strict
            })
            .collect();
        for diag in missing {
            self.emit(diag);
        }
    }

    /// Type-check, lower, borrow-check and drop-elaborate every body, keyed by
    /// the definition it belongs to; the caller aborts on errors.
    ///
    /// Bodies are checked on several threads; their diagnostics are replayed
    /// in definition order, so the report is the same as a sequential run's.
    /// A body whose key the reused manifest holds clean is skipped, unless
    /// `prefetch` and the last build reached it (mono would ask for it).
    fn check_bodies(
        &mut self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        broken: &[Span],
        poisoned: &FxHashSet<DefId>,
        prefetch: bool,
    ) -> FxHashMap<DefId, Body> {
        // A closure is lowered with the function that holds it.
        let mut defs: Vec<DefId> = package
            .bodies
            .keys()
            .copied()
            .filter(|&def| package.def(def).kind != DefKind::Closure)
            .filter(|&def| !within(package.def(def).span, broken))
            .collect();
        defs.sort_unstable_by_key(|def| def.index);
        let user = |def: &DefId| {
            self.keys
                .as_ref()
                .is_some_and(|keys| keys.deps.user(package.def(*def).span.file))
        };
        self.provided.clear();
        self.growing.clear();
        self.early = self.diagnostics().len();
        self.stats.invalidated = defs.iter().filter(|def| user(def)).count();
        // With no manifest every user body is checked; say so and why.
        if self.manifest.is_none() && std::env::var_os("SHIBA_INVALIDATED").is_some() {
            let why = self.stats.dropped.unwrap_or("no manifest");
            for def in defs.iter().filter(|def| user(def)) {
                eprintln!("invalidated {} ({why})", package.def(*def).name);
            }
        }
        // The last build's verdicts, when its manifest is the one read.
        let memo = (self.manifest.as_mut())
            .and_then(|old| old.verdicts.0.take())
            .and_then(|memo| Arc::try_unwrap(memo).ok());
        let generation = memo.as_ref().map_or(1, |memo| memo.generation + 1);
        let place = |def: &DefId| {
            let span = package.def(*def).span;
            (span.file.0, span.lo)
        };
        let (memo, mut places) = match memo {
            Some(memo) => {
                let incremental::VerdictMemo {
                    bodies,
                    dirty,
                    warned,
                    ..
                } = memo;
                (Some((dirty, warned, generation - 1)), bodies)
            }
            None => (None, VerdictPlaces::default()),
        };
        let mut reused = 0;
        // The resident's restored warnings, taken for this build; an
        // entry is kept only when this build hit or made it.
        let restored_cache: std::sync::Mutex<FxHashMap<incremental::Key, Arc<Vec<Diagnostic>>>> =
            std::sync::Mutex::new(
                (self.resident.as_mut())
                    .map(|r| std::mem::take(&mut r.restored))
                    .unwrap_or_default(),
            );
        let restored_hits = AtomicUsize::new(0);
        let restored_made = AtomicUsize::new(0);
        let restored_used: std::sync::Mutex<FxHashSet<incremental::Key>> =
            std::sync::Mutex::new(FxHashSet::default());
        // A skipped body's warnings again, in the order the bodies have.
        let mut replays = Vec::new();
        // Facts of skipped bodies, by definition.
        let mut facts = Vec::new();
        let all_indexed = self.index.is_some() && self.index_own.is_none();
        if let (Some(old), Some(keys), false) = (&self.manifest, &self.keys, all_indexed) {
            let mut skipped = FxHashSet::default();
            let mut invalidated = 0;
            // Each body's verdict on the threads, applied in order.
            let anchors = find_anchors(
                package,
                &self.sources,
                (old.warned.iter()).flat_map(|(_, _, stored)| {
                    stored
                        .iter()
                        .flat_map(incremental::StoredDiagnostic::anchors)
                }),
            );
            let verdicts = parallel_map(self.threads, &defs, |def| {
                let key = keys.bodies[def].verdict;
                // A key the last build held here, neither warned nor
                // dirty, is in `clean`; a dirty one is in neither.
                if let Some((dirty, warned, last)) = &memo {
                    if let Some((held, seen)) = places.get(&place(def)) {
                        if *held == key
                            && seen.load(Ordering::Relaxed) == *last
                            && !warned.contains(&key)
                        {
                            seen.store(generation, Ordering::Relaxed);
                            return (!dirty.contains(&key), false, false, None, true);
                        }
                    }
                }
                // A nested body shares its owner's key, and is found there.
                let at = package.def(incremental::owner(package, *def)).span;
                let inner = package.def(*def).span.lo - at.lo;
                let from = old.warned.partition_point(|(other, _, _)| *other < key);
                let warned = old.warned[from..].first().is_some_and(|one| one.0 == key);
                let warnings = old.warned[from..]
                    .iter()
                    .take_while(|one| one.0 == key)
                    .find(|one| one.1 == inner)
                    .map(|(_, _, stored)| {
                        // The restored diagnostics depend on the verdict
                        // key, the owner's span, the anchor spans resolved for
                        // this build and the stored text itself, so a changed
                        // manifest entry cannot hit a stale restoration. Only a
                        // resident keeps the cache; a plain build restores and
                        // drops, with no key hashed and no map locked per body.
                        let resident = self.resident.is_some();
                        let cache_key = if resident {
                            let mut hasher = incremental::KeyHash::new();
                            hasher.update(key.0);
                            hasher.update(at.file.0.to_le_bytes());
                            hasher.update(at.lo.to_le_bytes());
                            hasher.update(at.hi.to_le_bytes());
                            hasher.update(inner.to_le_bytes());
                            for one in stored.iter() {
                                for (path, names) in one.anchors() {
                                    hasher.update(path.as_bytes());
                                    hasher.update([0u8]);
                                    for name in names {
                                        hasher.update(name.as_bytes());
                                        hasher.update([0u8]);
                                    }
                                    match anchors.get(&(path, names)).copied().flatten() {
                                        Some(span) => {
                                            hasher.update([1u8]);
                                            hasher.update(span.file.0.to_le_bytes());
                                            hasher.update(span.lo.to_le_bytes());
                                            hasher.update(span.hi.to_le_bytes());
                                        }
                                        None => hasher.update([0u8]),
                                    }
                                }
                                one.hash_into(&mut hasher);
                            }
                            Some(hasher.finish())
                        } else {
                            None
                        };
                        let restore = || -> Option<Vec<Diagnostic>> {
                            stored
                                .iter()
                                .map(|one| {
                                    one.restore_at(at, &|path, names| {
                                        anchors.get(&(path, names)).copied().flatten()
                                    })
                                })
                                .collect()
                        };
                        // The lookup is its own statement so the guard drops
                        // before any insert into the same map.
                        let hit = cache_key.and_then(|cache_key| {
                            restored_cache
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .get(&cache_key)
                                .cloned()
                        });
                        let again: Option<Arc<Vec<Diagnostic>>> = match (cache_key, hit) {
                            (None, _) => restore().map(Arc::new),
                            (Some(cache_key), Some(again)) => {
                                restored_hits.fetch_add(1, Ordering::Relaxed);
                                restored_used
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .insert(cache_key);
                                Some(again)
                            }
                            (Some(cache_key), None) => restore().map(|again| {
                                restored_made.fetch_add(1, Ordering::Relaxed);
                                let again = Arc::new(again);
                                restored_cache
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .insert(cache_key, Arc::clone(&again));
                                restored_used
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .insert(cache_key);
                                again
                            }),
                        };
                        (stored.clone(), again)
                    });
                // One that no longer restores is checked again.
                let lost = matches!(&warnings, Some((_, None)));
                let warnings = warnings.and_then(|(stored, again)| Some((stored, again?)));
                let known = (old.clean.contains(&key) || warned) && !lost;
                (known, warned, lost, warnings, false)
            });
            let mut kept = Vec::with_capacity(defs.len());
            for (def, (known, warned, lost, warnings, hit)) in defs.into_iter().zip(verdicts) {
                if hit {
                    reused += 1;
                } else if self.resident.is_some() {
                    let held = (keys.bodies[&def].verdict, AtomicU64::new(generation));
                    places.insert(place(&def), held);
                }
                invalidated += usize::from(!known && user(&def));
                if !known && user(&def) && std::env::var_os("SHIBA_INVALIDATED").is_some() {
                    eprintln!(
                        "invalidated {} warned={warned} lost={lost}",
                        package.def(def).name
                    );
                }
                let mut skip =
                    known && !(prefetch && old.reachable.contains(&keys.bodies[&def].check));
                if skip && self.is_own(package.def(def).span.file) {
                    skip = self.index.is_none();
                    if skip && self.digests.is_some() {
                        let known = (self.digest_cache.as_ref())
                            .and_then(|cache| cache.get(&digest_key(keys, package, def)));
                        skip = known.is_some();
                        facts.extend(known.map(|known| (def, known)));
                    }
                }
                if skip {
                    skipped.insert(def);
                    if let Some((stored, again)) = warnings {
                        replays.push((def, stored, again));
                    }
                } else {
                    kept.push(def);
                }
            }
            defs = kept;
            self.skipped = skipped;
            self.stats.invalidated = invalidated;
        } else if let (Some(keys), Some(_)) = (&self.keys, &self.resident) {
            for def in &defs {
                let held = (keys.bodies[def].verdict, AtomicU64::new(generation));
                places.insert(place(def), held);
            }
        }
        self.stats.verdicts_reused = reused;
        self.stats.restored_reused = restored_hits.load(Ordering::Relaxed);
        self.stats.restored_made = restored_made.load(Ordering::Relaxed);
        if timing_on() {
            eprintln!(
                "bodies: {reused} verdicts reused, {} warning restores taken, {} made",
                self.stats.restored_reused, self.stats.restored_made
            );
        }
        if let Some(resident) = self.resident.as_mut() {
            resident.restored = restored_used
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .into_iter()
                .filter_map(|key| {
                    restored_cache
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .get(&key)
                        .map(|again| (key, Arc::clone(again)))
                })
                .collect();
        }
        self.verdict_places =
            (self.resident.is_some() && self.keys.is_some()).then_some((generation, places));
        let users: FxHashSet<DefId> = defs.iter().copied().filter(|def| user(def)).collect();
        self.warned.clear();
        self.replayed.clear();
        self.own.clear();
        self.replayed_own.clear();
        if !self.std_files.is_empty() || self.trust_deps {
            // A std body the last build reached is fetched ahead.
            let ahead = |def: &DefId| {
                prefetch
                    && matches!((&self.manifest, &self.keys), (Some(old), Some(keys))
                        if old.reachable.contains(&keys.bodies[def].check))
            };
            let mut lazy = FxHashSet::default();
            defs.retain(|def| {
                let file = package.def(*def).span.file;
                let unchecked = self.std_files.contains(&file)
                    || self.trust_deps && self.foreign_files.contains(&file);
                let skip = unchecked && !ahead(def);
                if skip {
                    lazy.insert(*def);
                }
                !skip
            });
            self.lazy = lazy;
        }
        self.stats.checked = defs.len();
        self.stats.skipped = self.skipped.len();
        self.stats.lazy = self.lazy.len();
        let mut elaborated = FxHashMap::default();
        // A check-only build keeps no body, so the map stays empty.
        let check_only = self.options.emit == Emit::Check && !self.keep_bodies;
        let printing = self.options.emit == Emit::Sir;
        let indexing = self.index.is_some();
        let mut raw = Vec::new();
        let digesting = self.digests.is_some();
        // As for a body, no lifetimes of a type that is wrong.
        let wrong = self.has_errors();
        let headers: Vec<DefId> = (ctxt.impls().iter().copied())
            .chain(package.iter_defs().filter_map(|(id, data)| {
                matches!(data.kind, DefKind::Struct | DefKind::Enum).then_some(id)
            }))
            .filter(|&id| !self.std_files.contains(&package.def(id).span.file))
            .collect();
        for mut sink in parallel_map(self.threads, &headers, |&id| {
            let mut sink = ErrorSink::new();
            if package.def(id).kind == DefKind::Impl {
                if !wrong {
                    shiba_borrowck::check_types(ctxt, id, &mut sink);
                }
                shiba_borrowck::check_impl(ctxt, id, &mut sink);
            } else if !wrong {
                shiba_borrowck::check_fields(ctxt, id, &mut sink);
            }
            sink
        }) {
            for diag in sink.take() {
                self.emit(diag);
            }
        }
        shiba_diag::progress::count("", defs.len(), 0.0, 1.0);
        let owners: Option<Vec<index::Owner>> =
            (self.index_own.as_ref()).map(|(project, known)| {
                let of = |path: &Path| {
                    if path.starts_with(project) {
                        index::Owner::Project
                    } else if known.iter().any(|dir| path.starts_with(dir)) {
                        index::Owner::Known
                    } else {
                        index::Owner::Other
                    }
                };
                (self.sources.files().iter())
                    .map(|file| of(&file.path))
                    .collect()
            });
        let telling = owners.as_deref().map(|owners| index::Telling {
            owners,
            others: owners.contains(&index::Owner::Other),
            sources: &self.sources,
        });
        let all = parallel_map(self.threads, &defs, |&def| {
            let own = digesting && self.is_own(package.def(def).span.file);
            let checked = check_one(
                ctxt,
                def,
                Mode {
                    indexing,
                    telling,
                    digest: own,
                    poisoned: poisoned.contains(&def),
                    check_only,
                    printing,
                },
            );
            shiba_diag::progress::tick();
            checked
        });
        let mut replays = replays.into_iter().peekable();
        // Whether the last build showed these warnings, so this one may fold
        // them. A manifest written by a withholding build must not.
        let shown = self.manifest.as_ref().is_none_or(|old| old.warnings_shown);
        let mut replay = |session: &mut Self, before: Option<DefId>| {
            while let Some((def, stored, again)) =
                replays.next_if(|(def, _, _)| before.is_none_or(|before| def.index < before.index))
            {
                for diag in again.iter() {
                    session
                        .own
                        .insert(own_key(diag.primary_span(), &diag.message));
                    if shown {
                        session
                            .replayed_own
                            .insert((diag.primary_span(), diag.message.clone()));
                    }
                    session.emit(diag.clone());
                }
                session.warned.insert(def, stored);
                session.replayed.insert(def);
            }
        };
        for (def, checked) in defs.into_iter().zip(all) {
            replay(self, Some(def));
            let found = || {
                checked
                    .sinks
                    .iter()
                    .flat_map(|(sink, _)| sink.diagnostics())
            };
            if found().next().is_none() {
                self.quiet.insert(def);
            } else if users.contains(&def) {
                // Warnings only, all inside the body: the next build can
                // report them without checking it.
                let at = package.def(incremental::owner(package, def)).span;
                let stored: Option<Vec<_>> = found()
                    .map(|diag| {
                        incremental::StoredDiagnostic::relative(diag, at, &|span| {
                            anchor_of(package, &self.sources, span)
                        })
                    })
                    .collect();
                if let Some(stored) = stored {
                    self.own
                        .extend(found().map(|diag| own_key(diag.primary_span(), &diag.message)));
                    self.warned.insert(def, Arc::new(stored));
                }
            }
            // A derived `__json_read` or `__json_own` repeats what is wrong with `from_json`.
            let name = package.def(def).name.as_str();
            let repeats = matches!(name, "__json_read" | "__json_own");
            for (sink, outside) in checked.sinks {
                let sink = if repeats {
                    self.without_repeats(sink)
                } else {
                    sink
                };
                if outside {
                    let sink = if poisoned.contains(&def) {
                        self.without_repeats(sink)
                    } else {
                        sink
                    };
                    self.extend_outside(sink, broken);
                } else {
                    self.extend(sink);
                }
            }
            if let Some(found) = checked.digest {
                if let (Some(cache), Some(keys)) = (&self.digest_cache, &self.keys) {
                    cache.put(digest_key(keys, package, def), &found);
                }
                facts.push((def, found));
            }
            // std's own are not all checked, so none counts.
            if checked.growth > 0 && !self.std_files.contains(&package.def(def).span.file) {
                self.growing.insert(def, checked.growth);
            }
            elaborated.extend(checked.bodies);
            raw.extend(checked.index);
            self.defaulted.extend(checked.defaulted);
            self.made.extend(checked.made);
        }
        replay(self, None);
        facts.sort_unstable_by_key(|(def, _)| def.index);
        if let Some(digests) = &mut self.digests {
            digests.extend(facts.into_iter().map(|(def, facts)| {
                let data = package.def(def);
                let file = self.sources.files().get(data.span.file.0 as usize);
                BodyDigest {
                    path: file.map(|file| file.path.clone()).unwrap_or_default(),
                    name: data.name.to_string(),
                    lo: data.span.lo,
                    hi: data.span.hi,
                    facts,
                }
            }));
        }
        if indexing {
            self.index = Some(index::finish(ctxt, &self.sources, raw));
        }
        elaborated
    }

    /// Whether `file` is the package's own, neither std's nor a dependency's.
    fn is_own(&self, file: FileId) -> bool {
        !self.std_files.contains(&file) && !self.foreign_files.contains(&file)
    }

    /// The manifest this build leaves: its keys, and each key whose bodies
    /// were all skipped clean, or checked with no diagnostic (only when
    /// `trusted`), and lie around no diagnostic reported so far or in `sizes`.
    fn record_clean(&mut self, package: &Package, sizes: &ErrorSink, trusted: bool) {
        let Some(keys) = &self.keys else {
            return;
        };
        // Not what dirties a body: a front-end warning, which every build
        // reports whatever the body's verdict, and a warning kept in `warned`.
        let early = self.early;
        let spans: Vec<Span> = self
            .diagnostics()
            .iter()
            .enumerate()
            .filter(|(at, diag)| {
                diag.severity != Severity::Warning
                    || (*at >= early
                        && !self
                            .own
                            .contains(&own_key(diag.primary_span(), &diag.message)))
            })
            .map(|(_, diag)| diag)
            .chain(sizes.diagnostics())
            .flat_map(|diag| diag.spans.iter().map(|(span, _)| *span))
            .filter(|span| !span.is_dummy())
            .collect();
        let mut dirty = FxHashSet::default();
        for (&def, key) in &keys.bodies {
            let data = package.def(def);
            let checked = data.kind == DefKind::Closure
                || self.skipped.contains(&def)
                || (trusted && (self.quiet.contains(&def) || self.warned.contains_key(&def)));
            if !checked
                || self.growing.contains_key(&def)
                || spans.iter().any(|&span| within(span, &[data.span]))
            {
                dirty.insert(key.verdict);
            }
        }
        let mut next = incremental::Manifest::new(keys.global, keys.interface);
        let mut warned: Vec<_> = self
            .warned
            .iter()
            .map(|(&def, stored)| {
                let outer = package.def(incremental::owner(package, def)).span.lo;
                let inner = package.def(def).span.lo - outer;
                (keys.bodies[&def].verdict, inner, stored.clone())
            })
            .filter(|(key, _, _)| !dirty.contains(key))
            .collect();
        warned.sort_by_key(|(key, inner, _)| (*key, *inner));
        warned.dedup_by_key(|(key, inner, _)| (*key, *inner));
        let warned_keys: FxHashSet<incremental::Key> =
            warned.iter().map(|(key, _, _)| *key).collect();
        next.clean = keys
            .bodies
            .values()
            .filter(|key| !dirty.contains(&key.verdict) && !warned_keys.contains(&key.verdict))
            .map(|key| key.verdict)
            .collect();
        // A build that withheld its warnings may not claim the reader saw
        // them, or the next one folds them into a count.
        next.warnings_shown = self.options.warnings_shown;
        next.warned = warned;
        next.searches = keys.searches();
        if let Some((generation, mut bodies)) = self.verdict_places.take() {
            // Places no body holds any more are dropped now and then.
            if bodies.len() > 2 * keys.bodies.len() {
                bodies.retain(|_, (_, seen)| *seen.get_mut() == generation);
            }
            let memo = incremental::VerdictMemo {
                generation,
                bodies,
                dirty,
                warned: warned_keys,
            };
            next.verdicts = incremental::Verdicts(Some(Arc::new(memo)));
        }
        // Until mono runs, the last build's reachable set is the best guess.
        if let Some(old) = &self.manifest {
            next.reachable.clone_from(&old.reachable);
            next.cgus.clone_from(&old.cgus);
            next.link = old.link;
        }
        self.next = Some(next);
    }
}

/// The units a partial plan and the whole collection disagree on.
fn unit_mismatch(
    descs: &[partial::Desc],
    whole: &partial::Table,
    planned: &partial::Table,
) -> Aborted {
    let mut differing = Vec::new();
    for (name, key) in &whole.cgus {
        if planned.cgus.get(name) != Some(key) {
            differing.push(name.as_str());
        }
    }
    for name in planned.cgus.keys() {
        if !whole.cgus.contains_key(name) {
            differing.push(name.as_str());
        }
    }
    let held = descs
        .iter()
        .filter(|desc| differing.contains(&desc.unit.as_str()))
        .count();
    Aborted::Internal(format!(
            "the partial mono planned other units than the whole one: {differing:?} ({held} instances in them)"
        ))
}

impl Session {
    /// The statics a library exports, whether or not a body names them.
    fn kept_statics(&self, ctxt: &GlobalCtxt<'_>) -> Vec<DefId> {
        let mut roots = self.roots(ctxt);
        roots.retain(|&def| ctxt.pkg().def(def).kind == DefKind::Static);
        roots
    }

    /// The statics a build defines: those `instances` name and those a library exports.
    fn statics(&self, ctxt: &GlobalCtxt<'_>, instances: &[shiba_mono::Instance]) -> Vec<DefId> {
        let mut statics = shiba_codegen::statics(instances);
        statics.extend(self.kept_statics(ctxt));
        statics.sort_by_key(|def| def.index);
        statics.dedup();
        statics
    }

    /// What mono starts from: a library also starts from its plain-named
    /// (`#[unsafe_no_mangle]`) functions and statics.
    fn roots(&self, ctxt: &GlobalCtxt<'_>) -> Vec<DefId> {
        let library = matches!(
            self.options.emit,
            Emit::Cdylib | Emit::Staticlib | Emit::Python | Emit::Rust
        );
        shiba_mono::roots_with(ctxt, library)
    }

    /// Mono, lowering each skipped body it reaches on demand, then recording
    /// the reachable keys for the next build's prefetch.
    /// `record` keeps each instance's uses for the graph.
    fn collect_lazily(
        &mut self,
        ctxt: &GlobalCtxt<'_>,
        bodies: Elaborated<'_>,
        record: bool,
    ) -> (Vec<shiba_mono::Instance>, ErrorSink) {
        let seeds: Vec<(DefId, shiba_types::Substs)> = self
            .roots(ctxt)
            .into_iter()
            .map(|def| (def, ctxt.generics_of(def).identity(ctxt.tcx())))
            .collect();
        let (recorded, first) = self.collect_from(ctxt, bodies, &seeds, &[], None, record);
        let instances = recorded.instances;
        if record && !recorded.cut {
            self.recorded = Some((recorded.ids, recorded.uses));
        }
        if let (Some(keys), Some(next)) = (&self.keys, &mut self.next) {
            next.reachable = instances
                .iter()
                .filter_map(shiba_mono::Instance::def)
                .filter_map(|def| keys.bodies.get(&def).map(|key| key.check))
                .collect();
            // The bodies a rebuild checks eagerly are those whose key mono
            // reached; a key can be shared (a nested fn or a closure uses its
            // owner's), so this counts bodies, not keys.
            next.reachable_count = keys
                .bodies
                .values()
                .filter(|key| next.reachable.contains(&key.check))
                .count();
        }
        (instances, first)
    }

    /// Mono from `seeds` and `types`, lowering each skipped body it reaches on demand.
    /// `known` names what an earlier build collected, which is not visited;
    /// `record` keeps each instance's name and uses.
    fn collect_from(
        &mut self,
        ctxt: &GlobalCtxt<'_>,
        bodies: Elaborated<'_>,
        seeds: &[(DefId, shiba_types::Substs)],
        types: &[shiba_mono::Instance],
        known: Option<&dyn Fn(&Use) -> bool>,
        record: bool,
    ) -> (Recorded, ErrorSink) {
        let late = RefCell::new(Vec::new());
        let provide = |defs: &[DefId]| {
            // Anything else takes mono's own path, as without the cache.
            let took: Vec<DefId> = defs
                .iter()
                .copied()
                .filter(|def| self.skipped.contains(def) || self.lazy.contains(def))
                .collect();
            let mut checked = parallel_map(self.threads, &took, |&def| {
                check_one(
                    ctxt,
                    def,
                    Mode {
                        indexing: false,
                        telling: None,
                        digest: false,
                        poisoned: false,
                        check_only: false,
                        printing: false,
                    },
                )
            })
            .into_iter();
            let mut late = late.borrow_mut();
            defs.iter()
                .map(|def| {
                    if !self.skipped.contains(def) && !self.lazy.contains(def) {
                        return None;
                    }
                    let checked = checked.next()?;
                    let provided = Provided {
                        bodies: checked.bodies,
                    };
                    late.push((checked.sinks, self.lazy.contains(def), *def));
                    Some(provided)
                })
                .collect()
        };
        let mut recorded = if record {
            collect_recording(ctxt, seeds, types, bodies, &provide, known)
        } else {
            let roots: Vec<DefId> = seeds.iter().map(|(def, _)| *def).collect();
            let (instances, sink) = collect_instances_lazy(ctxt, &roots, bodies, &provide);
            Recorded {
                instances,
                ids: Vec::new(),
                uses: Vec::new(),
                sink,
                cut: false,
            }
        };
        let late = late.into_inner();
        // A body a second collection asked for again counts once.
        let counted: Vec<bool> = late
            .iter()
            .map(|(_, _, def)| self.provided.insert(*def))
            .collect();
        let lazy = late
            .iter()
            .zip(&counted)
            .filter(|((_, lazy, _), counted)| *lazy && **counted)
            .count();
        let fresh = counted.iter().filter(|counted| **counted).count();
        self.stats.checked += fresh;
        self.stats.skipped -= fresh - lazy;
        self.stats.lazy -= lazy;
        // A clean body has no diagnostic; any here still reaches the report.
        let mut first = ErrorSink::new();
        for ((sinks, _, def), counted) in late.into_iter().zip(counted) {
            // Its diagnostics were reported the first time, or replayed.
            if counted && !self.replayed.contains(&def) {
                for (mut part, _) in sinks {
                    first.extend(part.take());
                }
            }
        }
        first.extend(recorded.sink.take());
        (recorded, first)
    }

    /// Note that a type may be too big though no one length shows it:
    /// when one the program names is large, when an array in a generic function
    /// is long or nests, or when the generic calls together grow one enough.
    ///
    /// The result is for the next build, which skips the bodies this one records clean: how
    /// large a type of those may be. An error is no part of it, or every build after one would
    /// collect all to look for a type too big.
    fn note_wide(&self, ctxt: &GlobalCtxt<'_>, are_items_clean: bool) -> incremental::Widest {
        const LARGE: u64 = 1 << 32;
        // What is left of 2^61 for the calls, past a type under `LARGE` and an
        // array under 2^10 in the last function.
        const GROWN: u32 = 61 - 32 - 10;
        let tcx = ctxt.tcx();
        // A skipped body may be the one with the large length, or with an array that a length
        // of this build makes large.
        let old = self.manifest.as_ref().filter(|_| !self.skipped.is_empty());
        let mut widest = old.map_or(incremental::Widest::default(), |old| old.widest.clone());
        tcx.note_wide(widest.size);
        widest.size = tcx.widest();
        if wide(ctxt) {
            return widest;
        }
        // A resident keeps the items' types, so interns them no more.
        let mut assoc = 0;
        let mut items = Vec::new();
        for (def, data) in ctxt.pkg().iter_defs() {
            if self.std_files.contains(&data.span.file) {
                continue;
            }
            match data.kind {
                DefKind::AssocType => {
                    let ty = ctxt.type_of(def);
                    assoc += ty.map_or(0, |ty| shiba_mono::growth_of(ctxt, ty));
                    items.extend(ty);
                }
                DefKind::Const | DefKind::Static | DefKind::AssocConst => {
                    items.extend(ctxt.type_of(def));
                }
                DefKind::Struct | DefKind::Enum => items.extend(
                    (ctxt.adt_def(def).iter().flat_map(|adt| &adt.variants))
                        .flat_map(|variant| variant.fields.iter().map(|field| field.ty)),
                ),
                _ => {}
            }
        }
        // An infinite type has no layout, nor has one whose type an item with an error gives.
        let has_error = items.iter().any(|ty| ty.has_error(tcx));
        if !are_items_clean || has_error {
            // With an item not clean, no body checked now is recorded clean.
            tcx.note_wide(u64::MAX);
            if are_items_clean {
                widest.size = u64::MAX;
            }
            return widest;
        }
        // Nor has a field of no known type, in a body with an error.
        let lacks_layout = [codes::E0727, codes::E0744, codes::E0805];
        let is_unsure = (self.diagnostics().iter()).any(|diag| lacks_layout.contains(&diag.code));
        let mut known = FxHashSet::default();
        // Bodies that grow a type are never recorded clean, so the next build sums them too.
        let is_any = is_unsure || self.growing.values().sum::<u32>() + assoc >= GROWN;
        let longest = tcx.widest();
        // A resident has no array of these as a type of its own if no body names it.
        let mut parts: FxHashSet<_> = items.iter().copied().collect();
        while let Some(ty) = items.pop() {
            items.extend(ty.walk(tcx).filter(|&part| parts.insert(part)));
        }
        for ty in parts.into_iter().chain(tcx.types()) {
            let flags = tcx.flags(ty);
            if flags.intersects(TyFlags::INFER | TyFlags::ERROR) {
                continue;
            }
            let open = flags.intersects(TyFlags::PARAM | TyFlags::PROJECTION);
            let size = match *tcx.kind_ref(ty) {
                TyKind::Array(inner, len) if open => {
                    let (mut inner, mut len) = (inner, len);
                    let (mut open, mut count) = (0, 1_u64);
                    loop {
                        match tcx.const_value(len) {
                            Some(long) if long >= 1 << 10 => break u64::MAX,
                            Some(long) => count = count.saturating_mul(long),
                            None => open += 1,
                        }
                        let TyKind::Array(next, below) = *tcx.kind_ref(inner) else {
                            widest.note_open(open, count);
                            break 0;
                        };
                        (inner, len) = (next, below);
                    }
                }
                TyKind::Array(..) | TyKind::Tuple(_) | TyKind::Adt(..) if !open => {
                    let has_layout = if is_unsure {
                        shiba_mono::has_layout(ctxt, ty, &mut known)
                    } else {
                        Some(true)
                    };
                    match has_layout {
                        Some(true) => shiba_mono::layout_of(ctxt, ty).size,
                        // Of a body with an error, which is checked again.
                        Some(false) => continue,
                        None => u64::MAX,
                    }
                }
                _ => continue,
            };
            if size >= LARGE {
                // The builds are wide until one skips no body. No size or lengths, as which of the
                // types comes first is for the threads to say.
                widest.size = u64::MAX;
                widest.open.clear();
                break;
            }
        }
        // An unknown length is at most the largest there is.
        let is_any = is_any || widest.elements(longest) >> 8 >= LARGE;
        tcx.note_wide(if is_any { u64::MAX } else { widest.size });
        widest
    }

    /// `E1021` for each type too big for the target whose layout a build
    /// computes, so that `check` rejects what `build` does: mono from what
    /// rustc compiles, `main` and the tests or, of a library, its public
    /// functions too. Only a large length or const argument makes such a type,
    /// so without one nothing is collected. `E0729` too, for a constant that
    /// fails at the types it is read at.
    fn size_errors(
        &self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        bodies: &FxHashMap<DefId, Body>,
    ) -> (ErrorSink, usize) {
        let mut sink = ErrorSink::new();
        let file = |def: DefId| package.def(def).span.file;
        let waits = |(def, data): (DefId, &shiba_hir::DefData)| {
            data.kind == DefKind::AssocConst
                && !self.std_files.contains(&file(def))
                && shiba_typeck::may_fail_at(ctxt, def)
        };
        if !wide(ctxt) && !package.iter_defs().any(waits) {
            return (sink, 0);
        }
        let _timing = Timing::start("sizes");
        for (def, data) in package.iter_defs() {
            let ty = match package.item(def) {
                Some(shiba_hir::ItemKind::Const(item)) if data.kind == DefKind::Const => &item.ty,
                Some(shiba_hir::ItemKind::Static(item)) => &item.ty,
                _ => continue,
            };
            let span = ty.span;
            if self.std_files.contains(&file(def)) {
                continue;
            }
            let big = ctxt
                .type_of(def)
                .and_then(|ty| shiba_mono::too_big(ctxt, ty));
            if let Some(big) = big {
                let message = shiba_typeck::too_big_message(big, ctxt.tcx());
                sink.emit(Diagnostic::error(codes::E1021, span, message));
            }
        }
        let program = package
            .iter_defs()
            .any(|(id, _)| package.is_program_main(id));
        let mut seeds: Vec<_> = (self.roots(ctxt).into_iter())
            .map(|def| (def, ctxt.generics_of(def).identity(ctxt.tcx())))
            .collect();
        seeds.extend(shiba_mono::public_roots(ctxt, |def| {
            !self.std_files.contains(&file(def))
                && (!program || self.foreign_files.contains(&file(def)))
        }));
        let provide = |defs: &[DefId]| {
            parallel_map(self.threads, defs, |&def| {
                let mode = Mode {
                    indexing: false,
                    telling: None,
                    digest: false,
                    poisoned: false,
                    check_only: false,
                    printing: false,
                };
                package.bodies.contains_key(&def).then(|| {
                    let checked = check_one(ctxt, def, mode);
                    Provided {
                        bodies: checked.bodies,
                    }
                })
            })
        };
        let mut found = collect_recording(ctxt, &seeds, &[], bodies, &provide, None);
        for diag in found.sink.take() {
            if matches!(diag.code, codes::E1021 | codes::E0729) {
                sink.emit(diag);
            }
        }
        (sink, found.instances.len())
    }

    /// The parsed files, printed in canonical form.
    fn ast_artifacts(&self, files: &[(ModulePath, ast::File)]) -> Artifacts {
        let mut text = String::new();
        for (_, file) in files {
            text.push_str(&format_file(file, &self.sources));
        }
        Artifacts {
            text: Some(text),
            ..Artifacts::default()
        }
    }

    /// The SIR of every body, in definition order.
    fn sir_artifacts(&self, bodies: &FxHashMap<DefId, Body>) -> Artifacts {
        let mut defs: Vec<&DefId> = bodies.keys().collect();
        defs.sort_by_key(|def| def.index);
        let text = defs
            .into_iter()
            .filter_map(|def| bodies.get(def))
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        Artifacts {
            text: Some(text),
            ..Artifacts::default()
        }
    }

    /// Record a diagnostic, dropping errors past the limit.
    fn emit(&mut self, mut diag: Diagnostic) {
        if diag.code == codes::W0008 && self.foreign_files.contains(&diag.primary_span().file) {
            return;
        }
        if diag.code == codes::W0008 || diag.code == codes::E0710 {
            // An idiom's fix may name source text it could not read.
            for fix in &mut diag.fixes {
                if !fix.text.contains('\u{1}') {
                    continue;
                }
                let file = self.sources.files().get(fix.span.file.0 as usize);
                let source = file.map_or("", |file| &*file.text);
                fix.text = shiba_diag::fill_source_marks_with(
                    &fix.text,
                    source,
                    fix.span.lo,
                    &comments_in,
                );
            }
            // A comments mark that found none leaves an empty insert.
            diag.fixes
                .retain(|fix| fix.kind != shiba_diag::FixKind::Insert || !fix.text.is_empty());
        }
        if diag.code == codes::E0714 && diag.message.contains('\u{1}') {
            let file = self
                .sources
                .files()
                .get(diag.primary_span().file.0 as usize);
            let source = file.map_or("", |file| &*file.text);
            let filled = shiba_diag::fill_source_marks(&diag.message, source, 0);
            // Text of more than one line is left out.
            let call = filled.find(", as in `").filter(|_| filled.contains('\n'));
            diag.message = call.map_or(filled.as_str(), |at| &filled[..at]).to_string();
        }
        self.indent_arms(&mut diag);
        // A limit of 0 is none.
        let limit = self.options.error_limit;
        if diag.severity == Severity::Error && limit != 0 && self.sink.error_count() >= limit {
            self.suppressed += 1;
            return;
        }
        self.sink.emit(diag);
    }

    fn extend(&mut self, mut sink: ErrorSink) {
        for diag in sink.take() {
            self.emit(diag);
        }
    }

    /// The `,` after the only argument goes with it: `load(,)` is no call.
    fn take_comma(&self, diag: &mut Diagnostic) {
        for fix in &mut diag.fixes {
            let Some(file) = self.sources.files().get(fix.span.file.0 as usize) else {
                continue;
            };
            let before = file.text.get(..fix.span.lo as usize).unwrap_or("");
            let rest = file.text.get(fix.span.hi as usize..).unwrap_or("");
            if let (true, Some(after)) = (
                before.trim_end().ends_with('('),
                rest.trim_start().strip_prefix(','),
            ) {
                fix.span.hi += (rest.len() - after.len()) as u32;
            }
        }
    }

    /// Lay out the text of an `E0330` or `E0720` fix the way the formatter would,
    /// for the line the insertion point sits on.
    fn indent_arms(&self, diag: &mut Diagnostic) {
        let arms = diag.code == codes::E0330;
        if diag.code == codes::E0704 || diag.code == codes::E0706 {
            self.tighten_generics(diag);
        }
        if diag
            .extra
            .get("spelling")
            .is_some_and(|it| it == "atomic_ordering")
        {
            self.take_comma(diag);
        }
        if !arms && diag.code != codes::E0720 {
            return;
        }
        for fix in &mut diag.fixes {
            let at = fix.span.lo as usize;
            let Some(file) = self.sources.files().get(fix.span.file.0 as usize) else {
                continue;
            };
            let Some(before) = file.text.get(..at) else {
                continue;
            };
            let start = before.rfind('\n').map_or(0, |i| i + 1);
            let indent = &before[start..];
            let own_line = indent.chars().all(|c| c == ' ');
            if arms {
                if own_line {
                    // The formatter puts a block body on its own lines.
                    fix.text = fix
                        .text
                        .lines()
                        .map(|line| match line.strip_suffix(" { todo() }") {
                            Some(head) => {
                                format!(
                                    "{indent}{head} {{\n{indent}        todo()\n{indent}    }}\n"
                                )
                            }
                            None => format!("{indent}{line}\n"),
                        })
                        .collect();
                    fix.span = Span::new(fix.span.file, start as u32, start as u32);
                }
                continue;
            }
            let field = fix.text.trim_start_matches([',', ' ']).to_string();
            if own_line {
                fix.text = format!("{indent}    {field},\n");
                fix.span = Span::new(fix.span.file, start as u32, start as u32);
            } else {
                // One-line literal: go right after the last token.
                let end = before.trim_end().len() as u32;
                let sep = if before.trim_end().ends_with('{') {
                    " "
                } else {
                    ", "
                };
                fix.text = format!("{sep}{field}");
                fix.span = Span::new(fix.span.file, end, end);
            }
        }
    }

    /// `<'a>` goes right after the name, not after the space that follows it.
    fn tighten_generics(&self, diag: &mut Diagnostic) {
        for fix in &mut diag.fixes {
            let Some(file) = self.sources.files().get(fix.span.file.0 as usize) else {
                continue;
            };
            if !fix.text.starts_with('<') {
                continue;
            }
            let end = file
                .text
                .get(..fix.span.lo as usize)
                .map_or(0, |before| before.trim_end().len() as u32);
            fix.span = Span::new(fix.span.file, end, end);
        }
    }

    /// `sink` without an error that repeats one already reported: the same
    /// code over an overlapping span (resolve and type-check both find it).
    fn without_repeats(&self, mut sink: ErrorSink) -> ErrorSink {
        let mut kept = ErrorSink::new();
        for diag in sink.take() {
            let (at, code) = (diag.primary_span(), diag.code);
            let repeat = diag.severity == Severity::Error
                && self.diagnostics().iter().any(|old| {
                    let there = old.primary_span();
                    old.code == code
                        && there.file == at.file
                        && there.lo < at.hi
                        && at.lo < there.hi
                });
            if !repeat {
                kept.emit(diag);
            }
        }
        kept
    }

    /// Like [`Session::extend`], without the errors inside a broken item or
    /// that mention an error type, which only repeat an earlier error.
    fn extend_outside(&mut self, mut sink: ErrorSink, broken: &[Span]) {
        for diag in sink.take() {
            let cascade = diag.severity == Severity::Error
                && (within(diag.primary_span(), broken) || diag.message.contains("{error}"));
            if !cascade {
                self.emit(diag);
            }
        }
    }

    /// Like [`Session::extend`], giving spanless back-end errors the span of
    /// the function they name, else of `main`.
    fn extend_anchored(&mut self, mut sink: ErrorSink, package: &Package) {
        for mut diag in sink.take() {
            if diag.primary_span().is_dummy() {
                let named = diag.message.split('`').nth(1).unwrap_or("");
                let find = |pred: &dyn Fn(&str) -> bool| {
                    package
                        .iter_defs()
                        .map(|(_, data)| data)
                        .find(|data| data.kind == DefKind::Fn && pred(data.name.as_str()))
                };
                let anchor = find(&|name| {
                    !name.is_empty() && (named == name || named.ends_with(&format!("::{name}")))
                })
                .or_else(|| find(&|name| name == "main"));
                if let (Some(data), Some(first)) = (anchor, diag.spans.first_mut()) {
                    first.0 = data.span;
                }
            }
            self.emit(diag);
        }
    }

    /// The items whose signature (or whose non-body part) has an error, and
    /// the bodies with an unresolved name inside, which are still type-checked.
    fn broken_spans(&self, package: &Package, parsed: usize) -> (Vec<Span>, FxHashSet<DefId>) {
        let mut broken = Vec::new();
        let mut poisoned = FxHashSet::default();
        for (index, diag) in self.diagnostics().iter().enumerate() {
            if diag.severity != Severity::Error {
                continue;
            }
            let at = diag.primary_span();
            let around = package
                .iter_defs()
                .filter(|(_, data)| data.kind != DefKind::Mod && within(at, &[data.span]))
                .min_by_key(|(_, data)| data.span.len());
            // An error outside any item stays in the report; nothing is skipped.
            let Some((id, data)) = around else { continue };
            // The enclosing function of a closure holds the closure's body.
            let mut owner = id;
            while package.def(owner).kind == DefKind::Closure {
                match package.def(owner).parent {
                    Some(parent) => owner = parent,
                    None => break,
                }
            }
            // A parse error leaves a partial body: skipped whole.
            let in_body = index >= parsed
                && package
                    .bodies
                    .get(&owner)
                    .is_some_and(|body| within(at, &[body.value.span]));
            // A resolve error in a signature leaves the body checked too.
            let in_sig = index >= parsed
                && matches!(data.kind, DefKind::Fn | DefKind::AssocFn)
                && package.bodies.contains_key(&id);
            if in_body {
                poisoned.insert(owner);
            } else if in_sig {
                poisoned.insert(id);
            } else {
                broken.push(data.span);
            }
        }
        (broken, poisoned)
    }

    fn aborted(&self) -> Aborted {
        Aborted::Diagnostics(self.sink.error_count())
    }

    /// A file that is not UTF-8 is `E0009` at the first bad byte, not a
    /// bare message; any other read failure stays internal.
    fn unreadable(&mut self, path: &Path, why: String) -> Aborted {
        let Some(diag) = not_utf8(&mut self.sources, path) else {
            return Aborted::Internal(why);
        };
        self.emit(diag);
        self.aborted()
    }
}

/// `E0009` when `path` is not UTF-8, its lossy text added to `sources`.
/// Every reader of a source reports it through this.
pub fn not_utf8(sources: &mut SourceMap, path: &Path) -> Option<Diagnostic> {
    let bytes = fs::read(path).ok()?;
    let at = std::str::from_utf8(&bytes).err()?.valid_up_to();
    // The lossy text shares the valid prefix, so `at` is exact in it, and
    // the bad run is one U+FFFD (3 bytes).
    let id = sources.add_file(path, String::from_utf8_lossy(&bytes).into_owned());
    let span = Span::new(id, at as u32, at as u32 + 3);
    let message = format!(
        "{} is not valid UTF-8: invalid byte at offset {at}",
        path.display()
    );
    Some(Diagnostic::error(codes::E0009, span, message).with_extra("byte_offset", at))
}

/// What checking one body produced, before it is merged into the session.
struct Checked {
    /// Each pass's diagnostics in the order a sequential run reports them;
    /// `true` marks type-check output, which skips cascades.
    sinks: Vec<(ErrorSink, bool)>,
    bodies: Vec<(DefId, Body)>,
    index: Vec<index::Raw>,
    defaulted: Vec<Span>,
    made: Vec<Made>,
    digest: Option<Vec<String>>,
    /// How far its generic calls grow a type ([`shiba_mono::growth`]).
    growth: u32,
}

/// The facts of a body by its [`digest_key`].
#[derive(Debug, Default)]
pub struct DigestCache(std::sync::Mutex<FxHashMap<DigestKey, Vec<String>>>);

/// The build's options and interface, the body's verdict, and where it starts in its owner.
type DigestKey = (incremental::Key, incremental::Key, incremental::Key, u32);

impl DigestCache {
    fn get(&self, key: &DigestKey) -> Option<Vec<String>> {
        lock(&self.0).get(key).cloned()
    }

    fn put(&self, key: DigestKey, facts: &[String]) {
        lock(&self.0).insert(key, facts.to_vec());
    }
}

fn digest_key(keys: &incremental::Keys, package: &Package, def: DefId) -> DigestKey {
    let owner = package.def(incremental::owner(package, def)).span.lo;
    let inner = package.def(def).span.lo - owner;
    (
        keys.global,
        keys.interface,
        keys.bodies[&def].verdict,
        inner,
    )
}

/// What one body of the package's own means, for `shibac fix` to
/// compare across a rewrite ([`shiba_typeck::body_digest`]).
#[derive(Debug, Clone)]
pub struct BodyDigest {
    /// The file and the definition's name and span, which locate it.
    pub path: PathBuf,
    pub name: String,
    pub lo: u32,
    pub hi: u32,
    /// The facts, sorted.
    pub facts: Vec<String>,
}

/// What a body's check should do beyond the passes it always runs.
#[derive(Clone, Copy)]
struct Mode<'a> {
    /// Collect the body's name index (`--index`).
    indexing: bool,
    /// With what each type holds: whether each file is the project's.
    telling: Option<index::Telling<'a>>,
    /// Record the body's digest for the incremental store.
    digest: bool,
    /// A name in the body did not resolve.
    poisoned: bool,
    /// `emit == Emit::Check`: drop the body once it is checked.
    check_only: bool,
    /// `emit == Emit::Sir`: keep the body whole, to print it.
    printing: bool,
}

/// Type-check, lower, borrow-check and drop-elaborate the body of `def`.
/// `mode.poisoned`: a name in the body did not resolve; it is type-checked
/// for its other errors but goes no further.
fn check_one(ctxt: &GlobalCtxt<'_>, def: DefId, mode: Mode<'_>) -> Checked {
    let Mode {
        indexing,
        telling,
        digest,
        poisoned,
        ..
    } = mode;
    let mut checked = Checked {
        sinks: Vec::new(),
        bodies: Vec::new(),
        index: Vec::new(),
        defaulted: Vec::new(),
        made: Vec::new(),
        digest: None,
        growth: 0,
    };
    let clock = || timing_on().then(std::time::Instant::now);
    let start = clock();
    let _reading = shiba_typeck::reading(shiba_typeck::Reader::Body(def));
    let (results, sink) = typeck_body(ctxt, def);
    body_time(0, start);
    if indexing {
        checked.index = index::index_body(ctxt, def, &results, telling);
        checked.defaulted.clone_from(&results.defaulted);
        if telling.is_some() {
            checked.made = index::made(ctxt, def, &results);
        }
    }
    // An unresolved name can leave a type unconstrained: not its own error.
    let sink = if poisoned {
        let mut sink = sink;
        let mut kept = ErrorSink::new();
        for diag in sink.take().into_iter().filter(|d| d.code != codes::E0722) {
            kept.emit(diag);
        }
        kept
    } else {
        sink
    };
    let failed = sink.has_errors() || poisoned;
    checked.sinks.push((sink, true));
    if failed {
        return checked;
    }
    if digest {
        checked.digest = Some(shiba_typeck::body_digest(ctxt, def, &results));
    }
    let start = clock();
    let lowered = lower_body(ctxt, def, &results);
    body_time(1, start);
    let Some(lowered) = lowered else {
        return checked;
    };
    let start = clock();
    // What each closure does with its borrows.
    let facts = shiba_borrowck::Closures::new(ctxt, &lowered.body, &lowered.closures);
    // A region fault is reported by a fn's body and by its closure's, so
    // the errors wait until every body of the item is checked.
    let mut regions: Vec<(Span, String)> = Vec::new();
    // A region-only loan's report waits for the closure holding it.
    let mut deferred: Vec<Diagnostic> = Vec::new();
    let mut closure_faulted = false;
    if lowered.valued {
        let mut sink = ErrorSink::new();
        let refused =
            shiba_borrowck::check_fn_types(&lowered.body, ctxt, Some(def), &facts, &mut sink);
        let key = |diag: &Diagnostic| (diag.code.as_str().to_string(), diag.primary_span());
        let mut valued = ErrorSink::new();
        shiba_borrowck::check_valued(&lowered.body, ctxt, def, &facts, &refused, &mut valued);
        let mut deduped = ErrorSink::new();
        for diag in sink.take() {
            deduped.emit(diag);
        }
        let mut told = Vec::new();
        for diag in valued.take() {
            // Several parts of a type may fail in the same way.
            let words = (key(&diag), diag.message.clone());
            if !told.contains(&words) {
                told.push(words);
                deduped.emit(diag);
            }
        }
        // Its body obeys the same rules. A borrow of its own
        // named local escapes (E0805); its temporaries are extended, as rustc's
        // tail temporaries are, and E0810 is dropped.
        let (_, mut found, valued_regions, valued_deferred) =
            check_body_full(ctxt, &lowered.body, Some(def), None, None, &facts);
        regions.extend(valued_regions);
        let temporary = |diag: &Diagnostic| {
            diag.code == codes::E0805 && diag.message.starts_with("a temporary value")
        };
        deferred.extend(valued_deferred.into_iter().filter(|d| !temporary(d)));
        // The fn-type check already stands where the fault is, so its
        // report of it is the one that stays.
        let reported: Vec<_> = deduped.diagnostics().iter().map(key).collect();
        let mut sink = ErrorSink::new();
        for diag in found.take() {
            let twice = reported.contains(&key(&diag));
            if diag.code != codes::E0810 && !temporary(&diag) && !twice {
                sink.emit(diag);
            }
        }
        checked.sinks.push((deduped, false));
        checked.sinks.push((sink, false));
    } else {
        let (data, sink, own_regions, own_deferred) =
            check_body_full(ctxt, &lowered.body, Some(def), None, None, &facts);
        regions.extend(own_regions);
        deferred.extend(own_deferred);
        checked.sinks.push((sink, false));
        keep_body(
            ctxt,
            &mut checked,
            def,
            elaborate(ctxt, &lowered.body, &data),
            mode,
        );
    }
    // Closures passed for a higher-ranked `Fn` bound.
    let hr = shiba_borrowck::hr_closures(
        ctxt,
        std::iter::once(&lowered.body).chain(lowered.closures.iter().map(|(_, body)| body)),
    );
    for (closure, body) in lowered.closures {
        let (data, mut sink, closure_regions, closure_deferred) = check_body_full(
            ctxt,
            &body,
            None,
            Some(closure),
            hr.get(&closure).map(Vec::as_slice),
            &facts,
        );
        regions.extend(closure_regions);
        deferred.extend(closure_deferred);
        if sink.has_errors() {
            closure_faulted = true;
        }
        // An `Fn`/`FnMut` call passes a reference to the closure, which the
        // caller still owns, so the body must not drop it.
        let kept = (results.closure_kinds.get(&closure) != Some(&ClosureKind::FnOnce))
            .then_some(shiba_sir::Local(1));
        // Nor move out of it, which would drop a capture twice.
        for loc in kept.map_or_else(Vec::new, |env| {
            shiba_borrowck::kept_moves(&body, &data, env)
        }) {
            sink.emit(Diagnostic::error(
                codes::E0806,
                loc.span(&body),
                "cannot move out of a captured variable in an `Fn` closure",
            ));
        }
        checked.sinks.push((sink, false));
        keep_body(
            ctxt,
            &mut checked,
            closure,
            elaborate_keeping(ctxt, &body, &data, kept),
            mode,
        );
    }
    // One report per fault. A region error stands at its statement, so
    // any diagnostic inside that span already reported the same fault, whether
    // it came from this body or from a closure's. An error only — a
    // warning is not a fault, and W0008 sits inside the closure's span.
    if !regions.is_empty() {
        let mut kept: Vec<Span> = checked
            .sinks
            .iter()
            .flat_map(|(sink, _)| sink.diagnostics())
            .filter(|diagnostic| diagnostic.severity == Severity::Error)
            .filter_map(|diagnostic| diagnostic.spans.first().map(|&(span, _)| span))
            .collect();
        let mut sink = ErrorSink::new();
        for (span, message) in regions {
            let twice = kept.iter().any(|other| {
                other.file == span.file
                    && ((span.lo <= other.lo && other.hi <= span.hi)
                        || (other.lo <= span.lo && span.hi <= other.hi))
            });
            if !twice {
                kept.push(span);
                sink.emit(Diagnostic::error(codes::E0805, span, message));
            }
        }
        if !sink.is_empty() {
            checked.sinks.push((sink, false));
        }
    }
    // The fn's report of a borrow a closure also reports is the
    // duplicate. The closure's own report stands where the use is, so the
    // deferred one is dropped when that closure faulted; when it did not, the
    // deferred report is the only one and must be emitted.
    if !deferred.is_empty() && !closure_faulted {
        let mut sink = ErrorSink::new();
        for diag in deferred {
            sink.emit(diag);
        }
        if !sink.is_empty() {
            checked.sinks.push((sink, false));
        }
    }
    body_time(2, start);
    checked
}

/// A check-only build has no use for a checked `Body` — keeping the
/// map was 75 KB per body, +1.2 GB over the plain pass and +2.0 GB over the test
/// pass. `build`, `test` and `run` keep
/// it, because mono and codegen need it.
fn keep_body(
    ctxt: &GlobalCtxt<'_>,
    checked: &mut Checked,
    def: DefId,
    mut body: Body,
    mode: Mode<'_>,
) {
    checked.growth += shiba_mono::growth(ctxt, &body);
    if !mode.check_only {
        // Kept until mono, most of what `bodies` leaves behind.
        if !mode.printing {
            body.compact();
        }
        checked.bodies.push((def, body));
    }
}

/// Whether a length, const argument or type noted is large enough for a
/// type to be too big for the target.
fn wide(ctxt: &GlobalCtxt<'_>) -> bool {
    ctxt.tcx().widest() >= shiba_mono::WIDE_CONST
}

/// Stack for each worker thread: deep but legal inputs recurse deeply.
const WORKER_STACK: usize = 256 << 20;

/// How many threads per-body work runs on: `SHIBA_THREADS`, else the
/// machine's share by cores and memory ([`shiba_resolve::sized`]).
fn thread_count() -> usize {
    std::env::var("SHIBA_THREADS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| shiba_resolve::machine_sizing().threads)
        .max(1)
}

/// Whether this machine's memory, not its cores, limits the build.
#[must_use]
pub fn memory_is_tight() -> bool {
    shiba_resolve::machine_sizing().tight
}

/// Threads that build partition modules: `threads` as `SHIBA_THREADS` or
/// the caller set them, else at most the share whose predicted peak fits
/// the machine's memory.
fn codegen_threads(threads: usize) -> usize {
    if std::env::var_os("SHIBA_THREADS").is_some() {
        return threads.max(1);
    }
    threads.min(shiba_resolve::machine_sizing().codegen).max(1)
}

/// The default: all but two cores, 1..=12. The rule lives in
/// `shiba_resolve` so both crates cannot drift apart again.
#[cfg(test)]
pub(crate) fn default_threads(cores: usize) -> usize {
    shiba_resolve::default_threads(cores)
}

/// `items` mapped by `work` in order, on `SHIBA_THREADS` threads.
pub fn map_parallel<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    parallel_map(thread_count(), items, work)
}

/// [`parallel_map`] starting the largest items by `size` first, so one big
/// file does not start last; the results stay in `items`' order.
fn parallel_map_largest_first<T: Sync, R: Send>(
    threads: usize,
    items: &[T],
    size: impl Fn(&T) -> usize,
    work: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&at| std::cmp::Reverse(size(&items[at])));
    let done = parallel_map(threads, &order, |&at| work(&items[at]));
    let mut slots: Vec<Option<R>> = std::iter::repeat_with(|| None).take(items.len()).collect();
    for (at, result) in order.into_iter().zip(done) {
        slots[at] = Some(result);
    }
    slots.into_iter().flatten().collect()
}

/// `items` mapped by `work`, in order, spread over up to `threads` threads
/// that each take the next unclaimed item.
fn parallel_map<T: Sync, R: Send>(
    threads: usize,
    items: &[T],
    work: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let threads = threads.min(items.len());
    if threads <= 1 {
        return items.iter().map(work).collect();
    }
    let next = AtomicUsize::new(0);
    let run = || {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                return done;
            };
            done.push((index, work(item)));
        }
    };
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .filter_map(|_| {
                std::thread::Builder::new()
                    .stack_size(WORKER_STACK)
                    .spawn_scoped(scope, run)
                    .ok()
            })
            .collect();
        // With no worker started, this thread does the work itself.
        let mut done = if workers.is_empty() {
            run()
        } else {
            Vec::new()
        };
        for worker in workers {
            match worker.join() {
                Ok(part) => done.extend(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        done
    });
    done.sort_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, result)| result).collect()
}

/// Whether `span` lies inside one of `outer`.
fn within(span: Span, outer: &[Span]) -> bool {
    outer
        .iter()
        .any(|o| o.file == span.file && o.lo <= span.lo && span.hi <= o.hi)
}

/// The objects a whole codegen wrote and, when each has one, their cache
/// paths (keys of their bytes).
type Objects = (Vec<PathBuf>, Option<Vec<PathBuf>>);

/// An I/O failure is not a diagnostic: the compiler never ran.
fn internal(why: std::io::Error) -> Aborted {
    Aborted::Internal(why.to_string())
}

/// The objects a build that changed no key
/// reuses are the ones a whole emit makes.
fn verify_reuse(reused: &[Vec<u8>], paths: &[PathBuf]) -> Result<(), Aborted> {
    let same = reused.len() == paths.len()
        && reused
            .iter()
            .zip(paths)
            .all(|(bytes, path)| fs::read(path).is_ok_and(|now| now == *bytes));
    if same {
        Ok(())
    } else {
        Err(Aborted::Internal(format!(
            "the reused objects differ from a whole emit's ({} vs {})",
            reused.len(),
            paths.len()
        )))
    }
}

/// The comments in `text`, which is a run of source.
fn comments_in(text: &str) -> Vec<String> {
    let tokens = tokenize(FileId(0), text, &mut ErrorSink::new());
    tokens
        .iter()
        .filter(|token| token.kind.is_comment())
        .filter_map(|token| text.get(token.span.lo as usize..token.span.hi as usize))
        .map(|comment| comment.trim_end().to_string())
        .collect()
}

/// Whether `module` is std's: its path starts with `std`.
fn in_std(module: &ModulePath) -> bool {
    module.0.first().is_some_and(|name| name.as_str() == "std")
}

/// The codegen unit of `def`: the `::` path of the module that owns
/// it, cut to [`cgu_group`] components so a directory is one object.
fn unit_name(ctxt: &GlobalCtxt<'_>, package: &Package, def: DefId) -> String {
    let mut current = Some(def);
    while let Some(id) = current {
        if package.def(id).kind == DefKind::Mod {
            let path = shiba_mono::path(ctxt, id);
            return if path.is_empty() {
                "{root}".to_string()
            } else {
                group(&path)
            };
        }
        current = package.def(id).parent;
    }
    "{root}".to_string()
}

/// `path` cut to its first [`cgu_group`] components; std's, one more, since
/// std is the biggest unit and an edit that moves one std instance would
/// rebuild all of it.
fn group(path: &str) -> String {
    let std = path == "pkg::std" || path.starts_with("pkg::std::");
    let depth = cgu_group();
    let depth = if depth > 0 && std { depth + 1 } else { depth };
    if depth == 0 {
        return path.to_string();
    }
    path.split("::").take(depth).collect::<Vec<_>>().join("::")
}

/// How many leading `::` components of a module's path name its
/// codegen unit. 0 is the whole path, one object per module.
///
/// One object per module costs the linker (and the on-access scanner behind
/// it) an `open()` per module — 1355 of them on a large package. Grouping by
/// directory is fewer, larger objects; the price is that a body edit rebuilds
/// its whole directory. `SHIBA_CGU_GROUP` overrides it.
pub(crate) fn cgu_group() -> usize {
    static DEPTH: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *DEPTH.get_or_init(|| {
        std::env::var("SHIBA_CGU_GROUP")
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(CGU_GROUP)
    })
}

/// `mutex`'s value, whether or not a holder panicked.
fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
