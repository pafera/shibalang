//! The command line surface of SPEC §11.3.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand, ValueEnum};
use shiba_driver::{DiagFormat, Emit};

use crate::bench_costs;
use crate::bundle;
use crate::commands;
use crate::context::{self, Context};
use crate::daemon;
use crate::harness;
use crate::import;
use crate::import_tests;
use crate::lsp;
use crate::record;
use crate::report::{Rendered, Report};
use crate::targets;
use crate::tools;

/// The Shibalang compiler.
#[derive(Debug, Parser)]
#[command(
    name = "shibac",
    version = crate::commands::version_text(),
    about = "The Shibalang compiler"
)]
pub struct Cli {
    #[command(flatten)]
    pub globals: Globals,
    #[command(subcommand)]
    pub command: Command,
}

/// The flags every command accepts.
#[derive(Debug, Clone, Args)]
pub struct Globals {
    /// Print one JSON result object on stdout.
    #[arg(long, global = true)]
    pub json: bool,
    /// How diagnostics are rendered (also `SHIBA_DIAG`): `human` on a terminal, else `short`.
    #[arg(long, global = true, value_enum)]
    pub diag: Option<DiagArg>,
    /// Fail if `shiba.lock` would change.
    #[arg(long, global = true)]
    pub locked: bool,
    /// Read only the lockfile and the package cache; never the network
    /// (also `SHIBA_OFFLINE=1`).
    #[arg(long, global = true)]
    pub offline: bool,
    /// Reject source that is not in canonical form.
    #[arg(long, global = true)]
    pub strict: bool,
    /// Report the spellings and idioms builds accept silently (`W0006`, most
    /// `W0008`).
    #[arg(long, global = true)]
    pub canonical: bool,
    /// Print every warning, including the ones an unchanged file replayed
    /// from the last check (a default run prints one line for those).
    #[arg(long, global = true)]
    pub all_warnings: bool,
    /// Print only errors: no warning or note diagnostic (the counts line and
    /// `--json`'s `data.warnings` still count them).
    #[arg(long = "errors-only", global = true)]
    pub errors_only: bool,
    /// Build with optimizations.
    #[arg(long, global = true)]
    pub release: bool,
    /// Turn on a feature the manifest declares, for `#[cfg(feature = "…")]`
    /// (repeatable, or comma-separated).
    #[arg(long, global = true, value_delimiter = ',')]
    pub features: Vec<String>,
    /// Leave the manifest's `default` features off.
    #[arg(long = "no-default-features", global = true)]
    pub no_default_features: bool,
    /// Link with `AddressSanitizer` and `UBSan` to catch heap misuse at runtime.
    #[arg(long, global = true)]
    pub sanitize: bool,
    /// Run `build.shiba` without a sandbox when the machine has none.
    #[arg(long = "allow-unsandboxed-build", global = true)]
    pub allow_unsandboxed_build: bool,
    /// The target triple to emit for.
    #[arg(long, global = true)]
    pub target: Option<String>,
    /// Where build output goes: `<DIR>/shiba/<profile>/..` (also
    /// `SHIBA_TARGET_DIR`; default `<package root>/target`). A relative path is
    /// taken from the working directory.
    #[arg(long = "target-dir", global = true, value_name = "DIR")]
    pub target_dir: Option<PathBuf>,
    /// Where the standard library lives.
    #[arg(long = "std-path", global = true)]
    pub std_path: Option<PathBuf>,
    /// Stop reporting errors after this many (0: no limit).
    #[arg(long = "error-limit", global = true, default_value_t = 20)]
    pub error_limit: usize,
    /// What to produce.
    #[arg(long, global = true, value_enum)]
    pub emit: Option<EmitArg>,
    /// Let a resident compiler serve `build` and `check`, starting one if
    /// none is running (also `SHIBA_DAEMON=1` or `auto`).
    #[arg(long, global = true)]
    pub daemon: bool,
    /// Rewrite `shiba.lint` from this run's warnings.
    #[arg(long = "update-lint", global = true)]
    pub update_lint: bool,
    /// Show the progress of a build or an import on stderr: `auto` only on a terminal without
    /// `--json` or `--diag json` (also `SHIBA_PROGRESS`).
    #[arg(long, global = true, value_enum)]
    pub progress: Option<ProgressArg>,
    /// Never use a resident compiler (also `SHIBA_DAEMON=0`).
    #[arg(long = "no-daemon", global = true)]
    pub no_daemon: bool,
    /// Whether the client's stdout is a terminal, when a daemon serves it.
    #[arg(skip)]
    pub stdout_tty: Option<bool>,
    /// The client's `SHIBA_DIAG`, when a daemon serves it.
    #[arg(skip)]
    pub diag_env: Option<String>,
    /// Run by [`run_in`]: share std's front end, free each build.
    #[arg(skip)]
    pub in_process: bool,
    /// Threads that check bodies, overriding `SHIBA_THREADS`.
    #[arg(skip)]
    pub threads: Option<usize>,
    /// Run `build.shiba` only of packages in these directories.
    #[arg(skip)]
    pub scripts_in: Option<Vec<PathBuf>>,
}

/// `--diag`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DiagArg {
    Human,
    Json,
    Short,
}

/// `--progress`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProgressArg {
    Auto,
    Always,
    Never,
}

/// Whether `command` shows build progress on stderr, and whether it
/// runs only `check`'s passes. `auto` (the default): stderr is a terminal,
/// `TERM` is not `dumb`, and neither `--json` nor `--diag json` is given.
pub(crate) fn progress_wanted(command: &Command, globals: &Globals) -> Option<bool> {
    let check = matches!(command, Command::Check { .. });
    if !check
        && !matches!(
            command,
            Command::Build { .. }
                | Command::Test { .. }
                | Command::Run { .. }
                | Command::Bundle { .. }
        )
    {
        return None;
    }
    shows_progress(globals).then_some(check)
}

/// Whether `globals` and the terminal let a command show its progress.
pub(crate) fn shows_progress(globals: &Globals) -> bool {
    let asked = globals
        .progress
        .or_else(|| match std::env::var("SHIBA_PROGRESS").ok()?.trim() {
            "always" => Some(ProgressArg::Always),
            "never" => Some(ProgressArg::Never),
            "auto" => Some(ProgressArg::Auto),
            _ => None,
        });
    match asked.unwrap_or(ProgressArg::Auto) {
        ProgressArg::Always => true,
        ProgressArg::Never => false,
        ProgressArg::Auto => {
            std::io::stderr().is_terminal()
                && std::env::var_os("TERM").is_none_or(|term| term != "dumb")
                && !globals.json
                && globals.diag_format() != DiagFormat::Json
        }
    }
}

/// The width of the terminal on stderr, 0 when unknown.
pub(crate) fn stderr_width() -> usize {
    #[cfg(unix)]
    if let Some(width) = tty_width() {
        return width;
    }
    // docs/windows.md: `GetConsoleScreenBufferInfo` on Windows.
    std::env::var("COLUMNS")
        .ok()
        .and_then(|columns| columns.trim().parse().ok())
        .unwrap_or(0)
}

/// The width the terminal on stderr reports, if it is one.
#[cfg(unix)]
fn tty_width() -> Option<usize> {
    // SAFETY: `winsize` is plain data, and `ioctl` writes only into it.
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: TIOCGWINSZ reads the descriptor's size into `size`.
    let got = unsafe { libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, &raw mut size) };
    (got == 0 && size.ws_col > 0).then(|| usize::from(size.ws_col))
}

/// `--emit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EmitArg {
    Check,
    Object,
    Exe,
    Cdylib,
    Staticlib,
    /// A shared library plus a Python `ctypes` module (SPEC §8.6).
    Python,
    /// A shared library plus a Rust `-sys` crate (SPEC §8.6).
    Rust,
    Ast,
    Sir,
}

impl Globals {
    /// The format diagnostics are rendered in: short unless a terminal is watching.
    pub fn diag_format(&self) -> DiagFormat {
        // Before the terminal, as an editor's or a script's choice for all it runs.
        let set = || {
            let name = match &self.diag_env {
                Some(client) => client.clone(),
                None => std::env::var("SHIBA_DIAG").unwrap_or_default(),
            };
            <DiagArg as clap::ValueEnum>::from_str(name.trim(), true).ok()
        };
        match self.diag.or_else(set) {
            Some(DiagArg::Human) => DiagFormat::Human,
            Some(DiagArg::Json) => DiagFormat::Json,
            Some(DiagArg::Short) => DiagFormat::Short,
            None if self
                .stdout_tty
                .unwrap_or_else(|| std::io::stdout().is_terminal()) =>
            {
                DiagFormat::Human
            }
            None => DiagFormat::Short,
        }
    }

    /// The emit mode, defaulting to `default` when `--emit` is absent.
    pub fn emit_or(&self, default: Emit) -> Emit {
        match self.emit {
            None => default,
            Some(EmitArg::Check) => Emit::Check,
            Some(EmitArg::Object) => Emit::Object,
            Some(EmitArg::Exe) => Emit::Exe,
            Some(EmitArg::Cdylib) => Emit::Cdylib,
            Some(EmitArg::Staticlib) => Emit::Staticlib,
            Some(EmitArg::Python) => Emit::Python,
            Some(EmitArg::Rust) => Emit::Rust,
            Some(EmitArg::Ast) => Emit::Ast,
            Some(EmitArg::Sir) => Emit::Sir,
        }
    }
}

/// The commands of SPEC §11.3 that v0.1 ships.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create a package in a new directory.
    New {
        name: String,
        /// Create a library instead of a program.
        #[arg(long)]
        lib: bool,
        /// Do not write `CLAUDE.md` and `AGENTS.md`.
        #[arg(long = "no-agent-files")]
        no_agent_files: bool,
    },
    /// Create a package in the current directory.
    Init {
        /// Do not write `CLAUDE.md` and `AGENTS.md`.
        #[arg(long = "no-agent-files")]
        no_agent_files: bool,
    },
    /// Convert a Cargo project into a new shiba one; `PORT.md` lists the rest.
    Import {
        /// The directory with the project's `Cargo.toml`. Only read.
        #[arg(required_unless_present = "notes")]
        source: Option<PathBuf>,
        /// The directory to create.
        #[arg(required_unless_present = "notes")]
        dest: Option<PathBuf>,
        /// Import nothing: print what the import noted of this file or folder of
        /// the new project, by line.
        #[arg(long, value_name = "PATH", conflicts_with_all = ["source", "dest", "members", "with", "copy_assets", "no_fix", "no_check", "run_macros", "run_tests"])]
        notes: Option<PathBuf>,
        /// Import only this workspace member and what it depends on
        /// (repeatable).
        #[arg(long = "member")]
        members: Vec<String>,
        /// Also read this directory outside the project, and convert the path
        /// dependencies in it (repeatable). Without it none is read, except the
        /// declarations of the crate `windows-sys` in cargo's cache.
        #[arg(long = "with", value_name = "DIR")]
        with: Vec<PathBuf>,
        /// Copy the directories that the code names even if they are large.
        #[arg(long = "copy-assets")]
        copy_assets: bool,
        /// Use the shiba package in a directory for a crate of that name in `Cargo.toml`,
        /// wherever Cargo takes it from. It needs no `--with`.
        #[arg(long = "use", value_name = "CRATE=DIR")]
        stand_ins: Vec<String>,
        /// All functions of the shiba package for this crate are done when they return, so
        /// an `.await` after one that gives no task is dropped (repeatable).
        #[arg(long = "done", value_name = "CRATE")]
        done: Vec<String>,
        /// Asked for what is the default now.
        #[arg(long, hide = true, conflicts_with = "no_fix")]
        fix: bool,
        /// Do not rewrite the new code in shiba's idioms, which takes most of the time.
        #[arg(long = "no-fix")]
        no_fix: bool,
        /// Do not check the new packages, nor fix them: `PORT.md` then has no errors in it.
        #[arg(long = "no-check", conflicts_with = "fix")]
        no_check: bool,
        /// Build the project's own derive macros with cargo and run them, and the
        /// build scripts whose files the code includes. This
        /// runs code of the project, and may download what that depends on.
        /// What such a script writes goes into the new project and may hold
        /// values of this computer (its environment, a `.env` file, the home
        /// folder): `PORT.md` names each file, to be read before you share it.
        #[arg(long = "run-macros")]
        run_macros: bool,
        /// Run the project's tests with cargo and the new ones with `shibac test`,
        /// and list the differences in `PORT.md`. This runs code of the project,
        /// and may download what that depends on. The Rust tests run in a copy,
        /// but directories of `--with` that the project does not use are links in
        /// it, so a test may write there. The shiba tests run in `DEST` itself.
        #[arg(long = "run-tests", conflicts_with = "no_check")]
        run_tests: bool,
    },
    /// Compile the package.
    Build {
        /// What to produce: `bin`, `lib`, `staticlib` or `cdylib`.
        #[arg(long = "lib-type")]
        lib_type: Option<String>,
        /// Build only this `[[bin]]` (or the package's own program, by the
        /// package's name).
        #[arg(long)]
        bin: Option<String>,
        /// Report the largest functions and generics by bytes.
        #[arg(long)]
        sizes: bool,
    },
    /// Make an application and an installer from `[bundle]`, as `tauri build` does.
    Bundle {
        /// What to make, in place of the manifest's `targets`: `app`, `dmg`, `nsis`.
        #[arg(long, value_delimiter = ',', value_name = "NAMES")]
        targets: Vec<String>,
        /// First run the command that makes the front end. It is a shell command of the
        /// project: read it before.
        #[arg(long = "run-before")]
        run_before: bool,
        /// Do not sign the application.
        #[arg(long = "no-sign")]
        no_sign: bool,
        /// The compiler of NSIS. Else that of the variable `SHIBA_MAKENSIS`, of `PATH`, or of
        /// the usual folders.
        #[arg(long, value_name = "FILE")]
        makensis: Option<PathBuf>,
        /// Only write the script of the installer for Windows. Neither builds nor installs
        /// anything, and works on every system.
        #[arg(long = "script-only", conflicts_with_all = ["targets", "run_before", "makensis"])]
        script_only: bool,
    },
    /// Compile and run the package.
    Run {
        /// Run this `[[bin]]` instead of the package's own program.
        #[arg(long)]
        bin: Option<String>,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Type-check and borrow-check without generating code.
    Check {
        /// A `.shiba` file outside any package: check that file as a program.
        /// One inside the package: check the package, report that file's.
        file: Option<PathBuf>,
        /// Check the whole package; report only diagnostics in files whose
        /// path starts with this (`src/net`).
        #[arg(long)]
        only: Option<String>,
        /// Skip `#[test]` and `#[cfg(test)]` code, which is checked by default.
        #[arg(long)]
        no_tests: bool,
        /// Accepted for compatibility; tests are checked by default.
        #[arg(long, hide = true, conflicts_with = "no_tests")]
        tests: bool,
    },
    /// Build and run the package's tests.
    Test {
        /// Name filters (substrings); a test matching any of them runs.
        filter: Vec<String>,
        /// Run only the tests that failed last time or reach a function
        /// whose body, included file or signature changed since they last
        /// passed. A test that reads the outside world (files, the network,
        /// the environment, the clock) cannot be proven unaffected.
        #[arg(long)]
        changed: bool,
        /// Run only the tests that reach this function: its path
        /// (`module::Type::method`) or the end of it. A test whose reach is
        /// not known runs too, and the output says so.
        #[arg(long, value_name = "FUNCTION")]
        reaches: Option<String>,
        /// Run only the tests named exactly by a filter.
        #[arg(long)]
        exact: bool,
        /// Print each test's stdout, not only a failing one's.
        #[arg(long, visible_alias = "nocapture")]
        show_output: bool,
        /// Run only the `#[ignore]`d tests.
        #[arg(long, conflicts_with = "include_ignored")]
        ignored: bool,
        /// Run the `#[ignore]`d tests too.
        #[arg(long)]
        include_ignored: bool,
    },
    /// Build and run the package's benchmarks, optimized (SPEC §11.3).
    Bench {
        filter: Option<String>,
        /// Keep what is measured as the baseline NAME, in `target/bench`.
        #[arg(long, value_name = "NAME")]
        save: Option<String>,
        /// Compare with the baseline NAME: exit code 1 when a benchmark runs more
        /// instructions or allocates more often than the limit allows.
        #[arg(long, value_name = "NAME")]
        compare: Option<String>,
        /// How many percent more than the baseline is allowed.
        #[arg(
            long,
            value_name = "PERCENT",
            default_value_t = 5.0,
            requires = "compare"
        )]
        limit: f64,
        /// Compare with a baseline that another version of shibac made.
        #[arg(long, requires = "compare")]
        across_compilers: bool,
    },
    /// Format the package's sources.
    Fmt {
        /// List the files that would change instead of writing them.
        #[arg(long)]
        check: bool,
        /// Print the formatted source of one file instead of writing it.
        #[arg(long, conflicts_with = "check")]
        stdout: bool,
        /// Only these files (or directories) of the package; default all.
        paths: Vec<PathBuf>,
    },
    /// Apply every fix the compiler is certain of.
    Fix {
        /// Only these files (or directories) of the package; default all.
        paths: Vec<PathBuf>,
        /// Run this command in the package root after the pass, and revert
        /// every fix if it fails.
        #[arg(long)]
        test: Option<String>,
        /// Also apply this `W0008` idiom's likely fixes (repeatable).
        #[arg(long)]
        likely: Vec<String>,
        /// Also apply every `W0008` idiom's likely fixes.
        #[arg(long)]
        idioms: bool,
    },
    /// Print the explanation of a diagnostic code.
    Explain {
        /// A shiba code, or a Rust code with a shiba equivalent.
        code: Option<String>,
        /// List every code with a one-line title.
        #[arg(long)]
        list: bool,
    },
    /// Print the compact context a model needs before writing shiba.
    Primer {
        /// `text` (the default) or `json`.
        #[arg(long)]
        format: Option<String>,
        /// Print the `CLAUDE.md` section instead of the primer.
        #[arg(long = "print-claude-md")]
        print_claude_md: bool,
        /// Where the standard library lives.
        #[arg(long)]
        std: Option<PathBuf>,
    },
    /// Print the public API of a package as signatures.
    Api {
        package: Option<String>,
        /// Print each item's whole doc comment first.
        #[arg(long)]
        docs: bool,
        /// Only this item (and its methods), searched in the whole package or
        /// in the module the argument names: `api std::fs --item read_to_string`.
        #[arg(long)]
        item: Option<String>,
        /// Items of `std` and the package's dependencies whose path or doc
        /// comment holds this word, ignoring case.
        #[arg(long, conflicts_with_all = ["package", "item"])]
        search: Option<String>,
    },
    /// Print a bounded index of the package: modules, public signatures, tests.
    Map {
        /// Print every module, past the 16 KiB bound.
        #[arg(long)]
        all: bool,
        /// Only modules whose path or public items hold this word (ignoring
        /// case); filters before the bound.
        pattern: Option<String>,
    },
    /// Add a dependency to `shiba.toml`.
    Add {
        name: String,
        /// The directory holding the dependency's `shiba.toml`, or with
        /// `--rust` the crate's directory.
        #[arg(long, conflicts_with = "c")]
        path: Option<PathBuf>,
        /// Only a feature turns it on: writes `optional = true` (SPEC §12.2).
        #[arg(long, conflicts_with_all = ["c", "rust"])]
        optional: bool,
        /// A C library: writes `[dependencies.c]` (SPEC §8.1).
        #[arg(long)]
        c: bool,
        /// A Rust crate: writes `[dependencies.rust]` (SPEC §8.3).
        #[arg(long, conflicts_with = "c")]
        rust: bool,
        /// The header `import c` names, or the crate's C header with `--rust`.
        #[arg(long)]
        header: Option<String>,
        /// A system library to link, with `--c`.
        #[arg(long, requires = "c")]
        link: Vec<String>,
        /// A directory the header's own includes live in, with `--c`.
        #[arg(long, requires = "c")]
        include: Vec<PathBuf>,
        /// A C source to compile, with `--c`.
        #[arg(long, requires = "c")]
        sources: Vec<PathBuf>,
    },
    /// Remove a dependency from `shiba.toml`.
    Remove { name: String },
    /// Publish the package to a registry (SPEC §12.3).
    Publish {
        /// The registry `[registries.<name>]` names.
        #[arg(long)]
        registry: Option<String>,
    },
    /// Withdraw a published version: only lockfiles that pin it still use it.
    Yank {
        name: String,
        version: String,
        /// Allow the version again.
        #[arg(long)]
        undo: bool,
        /// The registry `[registries.<name>]` names.
        #[arg(long)]
        registry: Option<String>,
    },
    /// Search a registry for a package.
    Search {
        term: String,
        /// The registry `[registries.<name>]` names.
        #[arg(long)]
        registry: Option<String>,
    },
    /// Record a registry token in `~/.shiba/credentials.toml`.
    Login {
        /// The token; absent with `--stdin`.
        #[arg(required_unless_present = "stdin", conflicts_with = "stdin")]
        token: Option<String>,
        /// Read the token from standard input, so it stays out of `ps` and history.
        #[arg(long)]
        stdin: bool,
        /// The registry `[registries.<name>]` names.
        #[arg(long)]
        registry: Option<String>,
    },
    /// Re-resolve the dependencies and write `shiba.lock`.
    Update {
        /// The one dependency to re-resolve; every one of them when absent.
        name: Option<String>,
    },
    /// Build a cross target's runtime with its C cross compiler (SPEC §11.5).
    Target {
        #[command(subcommand)]
        command: TargetCommand,
    },
    /// Write the package's documentation to `target/doc/<package>.md`.
    Doc,
    /// Remove the build directory.
    Clean {
        /// Empty the shared C object cache (`$SHIBA_HOME/cache/c`) instead.
        #[arg(long)]
        cache: bool,
    },
    /// Print the dependency tree.
    Tree,
    /// Run the language server on stdio.
    Lsp {
        /// Accepted for clients that pass it; the server is always stdio.
        #[arg(long)]
        stdio: bool,
    },
    /// Manage the resident compiler: one per user and compiler binary, for every package.
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    /// Print the compiler's version.
    Version,
}

/// `shibac daemon`.
#[derive(Debug, Clone, Copy, Subcommand)]
pub enum DaemonCommand {
    /// Start the package's daemon in the background.
    Start,
    /// Stop the package's daemon.
    Stop,
    /// Say whether the package's daemon is running.
    Status,
    /// Serve in the foreground until stopped or idle.
    Run,
}

/// `shibac target`.
#[derive(Debug, Subcommand)]
pub enum TargetCommand {
    /// Build `<triple>`'s runtime with its C cross compiler.
    Add { triple: String },
}

/// Parse the command line, run it and return the exit code. With `--json`, a
/// command line clap rejects still gets a JSON envelope.
#[must_use]
pub fn start() -> u8 {
    // Not a command: only cargo calls this.
    let mut args = std::env::args_os().skip(1);
    if args
        .next()
        .is_some_and(|first| first == import_tests::RUNNER)
    {
        if let (Some(dir), Some(program)) = (args.next(), args.next()) {
            return import_tests::runner(Path::new(&dir), &program);
        }
    }
    match Cli::try_parse() {
        Ok(mut cli) => {
            // `lsp` merges the env itself: an initializationOptions dir sits between.
            if !matches!(cli.command, Command::Lsp { .. }) {
                cli.globals.target_dir = context::effective_target_dir(&cli.globals);
            }
            // An upgrade while this waits for the daemon must not change its keys.
            shiba_driver::know_compiler();
            match daemon::forward(&cli) {
                Some(code) => code,
                None => run(cli),
            }
        }
        Err(error) => usage_error(error),
    }
}

/// Report a command line clap rejected.
fn usage_error(error: clap::Error) -> u8 {
    use clap::error::ErrorKind;
    let args: Vec<String> = std::env::args()
        .skip(1)
        .take_while(|arg| arg != "--")
        .collect();
    let help = matches!(
        error.kind(),
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
    );
    if help || !args.iter().any(|arg| arg == "--json") {
        error.exit();
    }
    let command = rejected_command();
    let globals = Globals {
        json: true,
        diag: None,
        locked: false,
        strict: false,
        canonical: false,
        all_warnings: false,
        errors_only: false,
        release: false,
        features: Vec::new(),
        no_default_features: false,
        sanitize: false,
        allow_unsandboxed_build: false,
        target: None,
        std_path: None,
        target_dir: None,
        error_limit: 20,
        emit: None,
        daemon: false,
        progress: None,
        no_daemon: false,
        update_lint: false,
        stdout_tty: None,
        diag_env: None,
        offline: false,
        in_process: false,
        threads: None,
        scripts_in: None,
    };
    let message = error.render().to_string();
    let message = message.lines().next().unwrap_or("invalid command line");
    Report::usage(message.trim_start_matches("error: ")).print(&command, &globals)
}

/// The subcommand a rejected command line named, or `""` when it named none.
/// Global options that take a value consume the next argument, so
/// `--error-limit 3 build --nope` names `build`, not `3`.
fn rejected_command() -> String {
    use clap::CommandFactory;
    let cli = Cli::command();
    let valued: Vec<String> = cli
        .get_arguments()
        .filter(|arg| arg.get_action().takes_values())
        .filter_map(|arg| arg.get_long().map(|long| format!("--{long}")))
        .collect();
    let known: Vec<String> = cli
        .get_subcommands()
        .map(|sub| sub.get_name().to_string())
        .collect();
    let mut skip_value = false;
    for token in std::env::args().skip(1) {
        if token == "--" {
            break;
        }
        if skip_value {
            skip_value = false;
            continue;
        }
        if let Some(long) = token.strip_prefix("--") {
            if !long.contains('=')
                && valued
                    .iter()
                    .any(|name| name.strip_prefix("--") == Some(long))
            {
                skip_value = true;
            }
            continue;
        }
        if token.starts_with('-') && token.len() > 1 {
            continue;
        }
        return if known.contains(&token) {
            token
        } else {
            String::new()
        };
    }
    String::new()
}

/// Run the command line and return its exit code.
pub fn run(cli: Cli) -> u8 {
    let Cli { globals, command } = cli;
    if globals.sanitize {
        // SAFETY: set before any other thread starts.
        unsafe { std::env::set_var("SHIBA_SANITIZE", "1") };
    }
    if let Command::Import {
        source: Some(source),
        dest: Some(dest),
        ..
    } = &command
    {
        if let Some(code) = import::apart(source, dest) {
            return code;
        }
    }
    // After the variable: the display starts a thread.
    if let Some(check) = progress_wanted(&command, &globals) {
        shiba_diag::progress::begin(check, stderr_width());
    }
    let (name, report) = match &command {
        Command::New {
            name,
            lib,
            no_agent_files,
        } => ("new", commands::new(name, *lib, !*no_agent_files)),
        Command::Init { no_agent_files } => ("init", commands::init(!*no_agent_files)),
        Command::Import {
            notes: Some(path), ..
        } => ("import", record::show(path)),
        Command::Import {
            source,
            dest,
            notes: _,
            members,
            with,
            copy_assets,
            stand_ins,
            done,
            fix: _,
            no_fix,
            no_check,
            run_macros,
            run_tests,
        } => (
            "import",
            import::import(
                &globals,
                source.as_deref().unwrap_or(Path::new("")),
                dest.as_deref().unwrap_or(Path::new("")),
                members,
                with,
                *copy_assets,
                stand_ins,
                done,
                !*no_fix,
                !*no_check,
                *run_macros,
                *run_tests,
            ),
        ),
        Command::Build {
            lib_type,
            bin,
            sizes,
        } => (
            "build",
            load(&globals, |ctx| {
                commands::build(ctx, lib_type.as_deref(), bin.as_deref(), *sizes)
            }),
        ),
        Command::Run { bin, args } => ("run", run_or_script(&globals, bin.as_deref(), args)),
        Command::Check {
            file,
            only,
            no_tests,
            ..
        } => (
            "check",
            if let Some(script) = file.as_deref().and_then(script_file) {
                load_script(&globals, script, commands::check)
            } else {
                // A file in the package, or `--only`, checks the whole
                // package and reports what is under the prefix. With neither,
                // every file is under the empty prefix, and a truncated run
                // says how many errors each file still has.
                check_package(&globals, None, file.as_deref(), only.as_deref(), !*no_tests)
            },
        ),
        Command::Test {
            filter,
            changed,
            reaches,
            exact,
            show_output,
            ignored,
            include_ignored,
        } => (
            "test",
            load(&globals, |ctx| {
                let options = harness::Options {
                    reaches: reaches.as_deref(),
                    exact: *exact,
                    show_output: *show_output,
                    ignored: harness::Ignored::of(*ignored, *include_ignored),
                };
                harness::run(ctx, filter, harness::Mode::Test, *changed, options)
            }),
        ),
        Command::Bench {
            filter,
            save,
            compare,
            limit,
            across_compilers,
        } => {
            let baseline = bench_costs::Options {
                save: save.clone(),
                compare: compare.clone(),
                limit: *limit,
                across_compilers: *across_compilers,
            };
            // A benchmark of unoptimized code measures the wrong thing.
            let mut optimized = globals.clone();
            optimized.release = true;
            (
                "bench",
                load(&optimized, |ctx| {
                    harness::bench(ctx, filter.as_slice(), &baseline)
                }),
            )
        }
        Command::Bundle {
            targets,
            run_before,
            no_sign,
            makensis,
            script_only,
        } => {
            let mut optimized = globals.clone();
            optimized.release = true;
            if *script_only && !cfg!(windows) && optimized.target.is_none() {
                optimized.target = Some("x86_64-pc-windows-msvc".to_string());
            }
            let options = bundle::Options {
                targets: match script_only {
                    true => vec!["nsis".to_string()],
                    false => targets.clone(),
                },
                run_before: *run_before,
                no_sign: *no_sign,
                makensis: makensis.clone(),
                script_only: *script_only,
            };
            let mut code = None;
            let report = load(&optimized, |ctx| {
                code = bundle::apart(ctx);
                if code.is_some() {
                    return Report::new();
                }
                bundle::run(ctx, &options)
            });
            // The second process has said all.
            if let Some(code) = code {
                return code;
            }
            ("bundle", report)
        }
        Command::Fmt {
            check,
            stdout,
            paths,
        } => (
            "fmt",
            // A path names the package it sits in, so `shibac fmt std/src/x.shiba`
            // formats `std` even when it is run from another package.
            match fmt_root(paths) {
                Some(root) => match Context::load_at(globals.clone(), root) {
                    Ok(ctx) => tools::fmt(&ctx, *check, *stdout, paths),
                    Err(report) => report,
                },
                None => match paths.first().and_then(|path| script_file(path)) {
                    Some(script) => load_script(&globals, script, |ctx| {
                        tools::fmt(ctx, *check, *stdout, paths)
                    }),
                    None => load(&globals, |ctx| tools::fmt(ctx, *check, *stdout, paths)),
                },
            },
        ),
        Command::Fix {
            paths,
            test,
            likely,
            idioms,
        } => (
            "fix",
            fix_command(&globals, None, paths, test.as_deref(), likely, *idioms),
        ),
        Command::Explain { code, list } => ("explain", commands::explain(code.as_deref(), *list)),
        Command::Primer {
            format,
            print_claude_md,
            std,
        } => (
            "primer",
            commands::primer(
                std.as_deref().or(globals.std_path.as_deref()),
                format.as_deref(),
                *print_claude_md,
            ),
        ),
        Command::Api {
            package,
            docs,
            item,
            search,
        } => (
            "api",
            match search_command(&globals, search.as_deref()) {
                Some(report) => report,
                None => {
                    match api_outside_package(&globals, package.as_deref(), *docs, item.as_deref())
                    {
                        Some(report) => report,
                        None => load(&globals, |ctx| {
                            tools::api(ctx, package.as_deref(), *docs, item.as_deref())
                        }),
                    }
                }
            },
        ),
        Command::Map { all, pattern } => (
            "map",
            load(&globals, |ctx| tools::map(ctx, *all, pattern.as_deref())),
        ),
        Command::Add {
            name,
            path,
            optional,
            c,
            rust,
            header,
            link,
            include,
            sources,
        } => (
            "add",
            load(&globals, |ctx| {
                if *c {
                    commands::add_c(ctx, name, header.as_deref(), link, include, sources)
                } else if *rust {
                    match path {
                        Some(path) => commands::add_rust(ctx, name, path, header.as_deref()),
                        None => Report::usage("`add --rust` needs `--path <crate directory>`"),
                    }
                } else if header.is_some() {
                    Report::usage("`--header` needs `--c` or `--rust`")
                } else {
                    match path {
                        Some(path) => commands::add(ctx, name, path, *optional),
                        None => commands::add_named(ctx, name, *optional),
                    }
                }
            }),
        ),
        Command::Remove { name } => ("remove", load(&globals, |ctx| commands::remove(ctx, name))),
        Command::Publish { registry } => (
            "publish",
            load(&globals, |ctx| commands::publish(ctx, registry.as_deref())),
        ),
        Command::Yank {
            name,
            version,
            undo,
            registry,
        } => (
            "yank",
            commands::yank(name, version, *undo, registry.as_deref()),
        ),
        Command::Search { term, registry } => {
            ("search", commands::search(term, registry.as_deref()))
        }
        Command::Login {
            token,
            stdin,
            registry,
        } => (
            "login",
            commands::login(token.as_deref(), *stdin, registry.as_deref()),
        ),
        // Not `load`: that resolves with the old pins, which is what `update` drops.
        Command::Update { name } => ("update", commands::update(&globals, name.clone())),
        Command::Target { command } => (
            "target",
            match command {
                TargetCommand::Add { triple } => targets::add(triple),
            },
        ),
        Command::Doc => ("doc", load(&globals, tools::doc)),
        Command::Clean { cache: true } => ("clean", commands::clean_cache()),
        Command::Clean { cache: false } => ("clean", commands::clean(&globals)),
        Command::Tree => ("tree", load(&globals, commands::tree)),
        Command::Version => ("version", commands::version()),
        Command::Lsp { stdio: _ } => return lsp::serve(&globals),
        Command::Daemon { command } => match command {
            DaemonCommand::Run => return daemon::run(&globals),
            command => ("daemon", daemon::manage(*command)),
        },
    };
    shiba_driver::mark("command");
    let root = std::env::current_dir()
        .ok()
        .and_then(|cwd| context::find_manifest(&cwd));
    let code = applied(report, &globals, name, root.as_deref()).print(name, &globals);
    shiba_driver::mark("print");
    code
}

/// Run `args` (no `shibac`) in the package at `root` in this process
/// and return what the binary would print; `Err` names a command line it
/// does not run. Only `check` of the whole package and `fix` are served:
/// nothing they do reads the working directory or writes stdout. Sessions
/// share std's front end with every other `run_in` of the process, and check
/// bodies on `threads` threads (`None`: as the binary does).
pub fn run_in(root: &Path, args: &[&str], threads: Option<usize>) -> Result<Rendered, String> {
    let Cli {
        mut globals,
        command,
    } = Cli::try_parse_from(std::iter::once("shibac").chain(args.iter().copied()))
        .map_err(|why| why.to_string())?;
    if globals.sanitize || globals.update_lint {
        return Err("`--sanitize` and `--update-lint` change the process".into());
    }
    // The binary's working directory is a physical path.
    let root = &shiba_pkg::physical(root).map_err(|why| format!("{}: {why}", root.display()))?;
    globals.stdout_tty = Some(false);
    globals.in_process = true;
    globals.threads = threads;
    let (name, report) = match &command {
        Command::Check {
            file: None,
            only,
            no_tests,
            ..
        } => (
            "check",
            check_package(&globals, Some(root), None, only.as_deref(), !*no_tests),
        ),
        Command::Fix {
            paths,
            test,
            likely,
            idioms,
        } if paths.is_empty() => (
            "fix",
            fix_command(
                &globals,
                Some(root),
                paths,
                test.as_deref(),
                likely,
                *idioms,
            ),
        ),
        _ => return Err("only `check` and `fix` of a whole package run in-process".into()),
    };
    Ok(applied(report, &globals, name, Some(root)).render(name, &globals))
}

/// A command's report as printed: with what the package accepts and its
/// `shiba.lint` applied.
pub(crate) fn applied(
    report: Report,
    globals: &Globals,
    name: &str,
    root: Option<&Path>,
) -> Report {
    let report = apply_accepted(report, globals, name, root);
    match root {
        Some(root) => apply_lint(report, globals, name, root),
        None => report,
    }
}

/// `shibac check` of the package at `root` (the working directory's when
/// `None`). A file in the package, or `--only`, checks the whole
/// package and reports what is under the prefix. With neither, every file is
/// under the empty prefix, and a truncated run says how many errors each file
/// still has.
fn check_package(
    globals: &Globals,
    root: Option<&Path>,
    file: Option<&Path>,
    only: Option<&str>,
    tests: bool,
) -> Report {
    let mut prefix = only
        .map(str::to_string)
        .or_else(|| file.map(|f| f.display().to_string()))
        .unwrap_or_default();
    let mut all = globals.clone();
    all.error_limit = 0;
    let report = load_in(&all, root, |ctx| {
        // A file or `--only` prefix that names no source file of the package
        // is a usage error, not a clean check of nothing.
        let cwd = std::env::current_dir().unwrap_or_else(|_| ctx.root.clone());
        let file = file.map(|file| commands::unlinked(file, &ctx.root, &cwd));
        if let (None, Some(file)) = (only, &file) {
            prefix = file.display().to_string();
        }
        if let Some(report) = commands::missing_check_source(ctx, file.as_deref(), only, &cwd) {
            return report;
        }
        // A filtered run prints only part of the package, so it may not
        // leave a replay record that claims every warning it found.
        ctx.filtered.set(!prefix.is_empty());
        commands::check_with(ctx, tests)
    });
    let base = root
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok());
    commands::only_under(report, &prefix, globals.error_limit, base.as_deref())
}

/// Drop the spellings and idioms builds accept silently, counting
/// them; `fix`/`fmt` and `--canonical` keep them. `[lints]` in
/// `shiba.toml` sets `idioms` and `spellings` to `warn` (kept) or `deny`
/// (kept, as errors); the default `allow` hides them, with a count.
pub(crate) fn apply_accepted(
    mut report: Report,
    globals: &Globals,
    command: &str,
    root: Option<&Path>,
) -> Report {
    if globals.canonical || matches!(command, "fix" | "fmt") {
        return report;
    }
    let level = |group: &str| -> String {
        root.and_then(|root| std::fs::read_to_string(root.join(shiba_pkg::MANIFEST)).ok())
            .and_then(|text| shiba_pkg::Manifest::parse(&text, shiba_span::FileId(0)).0)
            .and_then(|manifest| manifest.lints.get(group).cloned())
            .unwrap_or_else(|| "allow".to_string())
    };
    let (idioms, spellings) = (level("idioms"), level("spellings"));
    let mut kept = Vec::new();
    for mut diag in std::mem::take(&mut report.diagnostics) {
        if !shiba_diag::is_accepted(&diag) {
            kept.push(diag);
            continue;
        }
        let is_idiom = diag.code == shiba_diag::codes::W0008;
        let group = if is_idiom { &idioms } else { &spellings };
        match group.as_str() {
            "warn" => kept.push(diag),
            "deny" => {
                diag.severity = shiba_diag::Severity::Error;
                report.status = crate::report::Status::Errors;
                kept.push(diag);
            }
            _ => {
                report.accepted += 1;
                if !is_idiom {
                    note_spelling(&mut report, &diag);
                }
                if is_idiom {
                    report.accepted_idioms += 1;
                    report.accepted_fixable += usize::from(
                        diag.fixes
                            .iter()
                            .any(|fix| fix.confidence == shiba_diag::Confidence::Certain),
                    );
                }
            }
        }
    }
    report.diagnostics = kept;
    report
}

/// Count a hidden `W0006` against its file, keeping the first location.
fn note_spelling(report: &mut Report, diag: &shiba_diag::Diagnostic) {
    let Some((span, _)) = diag.spans.first() else {
        return;
    };
    if span.is_dummy() || (span.file.0 as usize) >= report.sources.files().len() {
        return;
    }
    let loc = report.sources.lookup(*span);
    let path = report.sources.path_str(span.file);
    match report.spelling_files.iter_mut().find(|e| e.0 == path) {
        Some(entry) => entry.1 += 1,
        None => report.spelling_files.push((path, 1, loc.line, loc.col)),
    }
}

/// `shiba.lint`: drop the warnings the package accepts, or rewrite the file;
/// a command that lints nothing (`fmt`, `daemon stop`) neither applies nor
/// reports it.
pub(crate) fn apply_lint(
    mut report: Report,
    globals: &Globals,
    command: &str,
    root: &Path,
) -> Report {
    if !matches!(
        command,
        "check" | "build" | "run" | "test" | "bench" | "fix"
    ) {
        return report;
    }
    if globals.update_lint {
        match crate::baseline::write(&report, root) {
            Ok(count) => report.note.push_str(&format!(
                "wrote {count} entry(ies) to {}\n",
                crate::baseline::FILE
            )),
            Err(why) => report
                .note
                .push_str(&format!("{}: {why}\n", crate::baseline::FILE)),
        }
        return report;
    }
    if let Some(applied) = crate::baseline::apply(&mut report, root) {
        crate::baseline::note(&mut report, &applied);
    }
    report
}

/// Load the package, then run `command` against it.
fn load(globals: &Globals, command: impl FnOnce(&Context) -> Report) -> Report {
    load_in(globals, None, command)
}

/// [`load`] of the package at `root`, or the working directory's.
fn load_in(
    globals: &Globals,
    root: Option<&Path>,
    command: impl FnOnce(&Context) -> Report,
) -> Report {
    shiba_driver::mark("arguments");
    let loaded = match root {
        Some(root) => Context::load_at(globals.clone(), root.to_path_buf()),
        None => Context::load(globals.clone()),
    };
    match loaded {
        Ok(ctx) => {
            shiba_driver::mark("context (packages resolved)");
            command(&ctx)
        }
        Err(report) => report,
    }
}

/// Load a script's implicit package, then run `command` against it.
fn load_script(
    globals: &Globals,
    file: PathBuf,
    command: impl FnOnce(&Context) -> Report,
) -> Report {
    match Context::load_script(globals.clone(), file) {
        Ok(ctx) => command(&ctx),
        Err(report) => report,
    }
}

/// `shibac run`: a `.shiba` path outside any package runs as a script, and
/// the arguments after it are the program's own; otherwise every argument is
/// the package binary's.
fn run_or_script(globals: &Globals, bin: Option<&str>, args: &[String]) -> Report {
    let script = match args {
        [first, rest @ ..] if bin.is_none() => {
            script_file(Path::new(first)).map(|file| (file, rest))
        }
        _ => None,
    };
    let Some((file, rest)) = script else {
        return load(globals, |ctx| commands::run(ctx, bin, args));
    };
    // clap eats the `--`, so `run x.shiba -- a` and `run x.shiba a` are one
    // spelling by the time they get here.
    let program = match rest {
        [dash, rest @ ..] if dash.as_str() == "--" => rest,
        _ => rest,
    };
    load_script(globals, file, |ctx| commands::run(ctx, None, program))
}

/// The file a `run`/`check`/`fmt` argument names as a script: an existing
/// `.shiba` file with no `shiba.toml` above it.
pub(crate) fn script_file(path: &Path) -> Option<PathBuf> {
    if !path.is_file() || path.extension().is_none_or(|ext| ext != "shiba") {
        return None;
    }
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => std::env::current_dir().ok()?,
    };
    if context::find_manifest(&parent.canonicalize().ok()?).is_some() {
        return None;
    }
    path.canonicalize().ok()
}

/// `shibac api --search WORD`: the package's graph and `std`, or `std` alone
/// with no manifest above the working directory.
fn search_command(globals: &Globals, word: Option<&str>) -> Option<Report> {
    let word = word?;
    let outside = std::env::current_dir()
        .ok()
        .is_none_or(|cwd| context::find_manifest(&cwd).is_none());
    Some(if outside {
        tools::search_std(globals.std_path.clone().or_else(context::default_std), word)
    } else {
        load(globals, |ctx| tools::search(ctx, word))
    })
}

/// `shibac api std[::module]` with no manifest above the working directory:
/// `std` ships with the toolchain, so it answers with no package of its own.
fn api_outside_package(
    globals: &Globals,
    package: Option<&str>,
    docs: bool,
    item: Option<&str>,
) -> Option<Report> {
    let name = package?;
    let cwd = std::env::current_dir().ok()?;
    if context::find_manifest(&cwd).is_some() {
        return None;
    }
    if name != "std" && !name.starts_with("std::") {
        // A package the toolchain ships, such as `http`.
        let std = globals.std_path.clone().or_else(context::default_std);
        return tools::api_bundled(std, name, docs, item);
    }
    Some(tools::api_std(
        globals.std_path.clone().or_else(context::default_std),
        name,
        docs,
        item,
    ))
}

/// `shibac fix`: a path names the package it sits in, as for `fmt`;
/// otherwise the package at `root`, or the working directory's.
fn fix_command(
    globals: &Globals,
    root: Option<&Path>,
    paths: &[PathBuf],
    test: Option<&str>,
    likely: &[String],
    idioms: bool,
) -> Report {
    if let Some(name) = likely
        .iter()
        .find(|name| shiba_driver::idiom_contract(name).is_none())
    {
        return Report::usage(format!("`--likely {name}`: no such idiom"));
    }
    let mut likely = likely.to_vec();
    if idioms {
        likely.push("*".to_string());
    } else if likely.iter().any(|name| name == "as_truncating") {
        // `?` on such a cast needs it first.
        likely.push("try_from_impl".to_string());
    }
    let run = |ctx: &Context| tools::fix(ctx, paths, test, &likely);
    match fmt_root(paths) {
        Some(root) => match Context::load_at(globals.clone(), root) {
            Ok(ctx) => run(&ctx),
            Err(report) => report,
        },
        None => load_in(globals, root, run),
    }
}

/// The package root a `fmt` path argument belongs to: the nearest
/// `shiba.toml` at or above it.
fn fmt_root(paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?;
    let start = if first.is_dir() {
        first.as_path()
    } else {
        first.parent()?
    };
    let start = std::fs::canonicalize(start).ok()?;
    crate::context::find_manifest(&start)
}
