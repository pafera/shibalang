//! The JSON envelope every command prints (SPEC §11.3) and the exit codes.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use shiba_diag::{render_human, render_json, Diagnostic, Severity};
use shiba_driver::DiagFormat;
use shiba_span::{SourceMap, Span};

use crate::cli::Globals;

/// The command succeeded.
pub const OK: u8 = 0;
/// The package had errors.
pub const ERRORS: u8 = 1;
/// The command line was wrong, or the package is not there.
pub const USAGE: u8 = 2;
/// The compiler could not run at all.
pub const INTERNAL: u8 = 3;

/// How a command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Errors,
    Usage,
    Internal,
}

/// The commands whose output ends with the error and warning counts.
const COUNTED: [&str; 4] = ["check", "build", "test", "fix"];

/// The commands whose stdout belongs to the program or the test harness,
/// so their diagnostics go to stderr whatever format they are in (`check` and
/// `build` print theirs on stdout, JSON by default when it is not a TTY).
const DIAGS_ON_STDERR: [&str; 2] = ["run", "test"];

/// What one command produced.
pub struct Report {
    pub status: Status,
    /// The human form of the result, printed on stdout.
    pub text: Option<String>,
    /// The `data` member of the JSON envelope.
    pub data: Value,
    /// The files the command wrote.
    pub artifacts: Vec<String>,
    /// The executable, for the commands that produce one.
    pub output: Option<PathBuf>,
    pub diagnostics: Vec<Diagnostic>,
    /// The sources the diagnostics point into.
    pub sources: SourceMap,
    /// The package's directory, to which paths are shown.
    pub base: Option<PathBuf>,
    /// The child's exit code, for `run`.
    pub exit: Option<u8>,
    /// Whether `text` is the whole of stdout, printed verbatim.
    pub raw: bool,
    /// NDJSON events for stderr under `--json` (`test`).
    pub trace: String,
    /// A status line for stderr (`fmt`), kept out of stdout.
    pub note: String,
    /// Route diagnostics to stderr even when stdout is not a program's own
    /// (`fmt --stdout`: stdout carries only the formatted source).
    pub diag_stderr: bool,
    /// Stderr lines written before everything else (a test's crash).
    pub lead: String,
    /// Each own body's digest, when the check was asked for them.
    pub digests: Vec<shiba_driver::BodyDigest>,
    /// Each name and where it is defined, when the check was asked for them.
    pub names: Vec<(Span, Span)>,
    /// With them, what the type of each expression and variable is made of, and has in it.
    pub types: Vec<(Span, shiba_driver::Shape, shiba_driver::Holds)>,
    /// With them, the integer literals that are `i64` for want of a type.
    pub defaulted: Vec<Span>,
    /// With them too, the calls and the functions named as values.
    pub made: Vec<shiba_driver::Made>,
    /// The diagnostics dropped as accepted spellings and idioms.
    pub accepted: usize,
    /// How many of those are `W0008` idioms, and how many of those
    /// `shibac fix` applies (a certain fix).
    pub accepted_idioms: usize,
    pub accepted_fixable: usize,
    /// Per file hiding `W0006`: path, count, first line and column.
    pub spelling_files: Vec<(String, usize, u32, u32)>,
    /// Whether the package holds test code, when a replay record named
    /// it. A replayed report has no source text to look at.
    pub test_code: Option<bool>,
    /// The warnings this build replayed from the last one rather than
    /// found. A second check prints one line for them instead of each.
    pub replayed: Vec<(Span, String)>,
}

impl Report {
    pub fn new() -> Report {
        Report {
            status: Status::Ok,
            text: None,
            data: Value::Null,
            artifacts: Vec::new(),
            output: None,
            diagnostics: Vec::new(),
            sources: SourceMap::new(),
            exit: None,
            raw: false,
            trace: String::new(),
            note: String::new(),
            diag_stderr: false,
            lead: String::new(),
            digests: Vec::new(),
            base: None,
            names: Vec::new(),
            types: Vec::new(),
            defaulted: Vec::new(),
            made: Vec::new(),
            accepted: 0,
            accepted_idioms: 0,
            accepted_fixable: 0,
            spelling_files: Vec::new(),
            test_code: None,
            replayed: Vec::new(),
        }
    }

    /// The command line asked for something that cannot be done.
    pub fn usage(message: impl Into<String>) -> Report {
        Report {
            status: Status::Usage,
            text: Some(format!("{}\n", message.into())),
            ..Report::new()
        }
    }

    /// The compiler could not run.
    pub fn internal(message: impl Into<String>) -> Report {
        Report {
            status: Status::Internal,
            text: Some(format!("{}\n", message.into())),
            ..Report::new()
        }
    }

    /// Whether any error was reported.
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|diag| diag.severity == Severity::Error)
    }

    /// The directories to which paths are shown: the package's, else the current one.
    pub(crate) fn bases(&self) -> Vec<PathBuf> {
        let here = std::env::current_dir().ok();
        let here = here.filter(|dir| dir.parent().is_some());
        self.base.clone().into_iter().chain(here).collect()
    }

    /// The numbers of errors and of warnings reported.
    fn counts(&self) -> (usize, usize) {
        let count = |severity| {
            self.diagnostics
                .iter()
                .filter(|diag| diag.severity == severity)
                .count()
        };
        (count(Severity::Error), count(Severity::Warning))
    }

    /// The exit code of SPEC §11.3.
    pub fn code(&self) -> u8 {
        match self.status {
            Status::Ok => self.exit.unwrap_or(OK),
            Status::Errors => self.exit.unwrap_or(ERRORS),
            Status::Usage => USAGE,
            Status::Internal => INTERNAL,
        }
    }

    /// Print the result and return the exit code.
    pub fn print(self, command: &str, globals: &Globals) -> u8 {
        self.render(command, globals).write()
    }

    /// The bytes [`Report::print`] writes, in order, and the exit code.
    pub fn render(&self, command: &str, globals: &Globals) -> Rendered {
        let mut rendered = Rendered {
            chunks: Vec::new(),
            code: self.code(),
        };
        rendered.push(Stream::Stderr, self.lead.clone());
        let mut out = String::new();
        if self.raw {
            if let Some(text) = &self.text {
                out.push_str(text);
            }
            rendered.push(Stream::Stdout, out);
            return rendered;
        }
        if globals.json {
            rendered.push(Stream::Stderr, self.trace.clone());
            let mut obj = Map::new();
            obj.insert(
                "ok".into(),
                Value::Bool(
                    self.status == Status::Ok && !self.has_errors() && self.exit.unwrap_or(0) == 0,
                ),
            );
            obj.insert("command".into(), Value::String(command.to_string()));
            obj.insert(
                "diagnostics".into(),
                Value::Array(
                    self.diagnostics
                        .iter()
                        .filter(|diag| shown(globals, diag))
                        .map(|diag| render_json(diag, &self.sources))
                        .collect(),
                ),
            );
            obj.insert(
                "artifacts".into(),
                Value::Array(self.artifacts.iter().cloned().map(Value::String).collect()),
            );
            let mut data = if !self.data.is_null() {
                self.data.clone()
            } else if let Some(text) = &self.text {
                let mut map = Map::new();
                map.insert("message".into(), Value::String(text.trim_end().to_string()));
                Value::Object(map)
            } else {
                Value::Object(Map::new())
            };
            if let (true, Value::Object(map)) = (COUNTED.contains(&command), &mut data) {
                let (errors, warnings) = self.counts();
                map.insert("errors".into(), Value::from(errors));
                map.insert("warnings".into(), Value::from(warnings));
            }
            if let (true, Value::Object(map)) =
                (COUNTED.contains(&command) || self.accepted > 0, &mut data)
            {
                map.insert("accepted".into(), Value::from(self.accepted));
            }
            if let (true, Value::Object(map)) = (self.accepted_idioms > 0, &mut data) {
                map.insert("accepted_idioms".into(), Value::from(self.accepted_idioms));
                map.insert(
                    "accepted_fixable".into(),
                    Value::from(self.accepted_fixable),
                );
            }
            if let (false, Value::Object(map)) = (self.spelling_files.is_empty(), &mut data) {
                let files = self.spelling_files.iter().map(|(file, count, line, col)| {
                    json!({"file": file, "count": count, "first": format!("{line}:{col}")})
                });
                map.insert("spelling_files".into(), Value::Array(files.collect()));
            }
            obj.insert("data".into(), data);
            out.push_str(&Value::Object(obj).to_string());
            out.push('\n');
        } else {
            // A spelling warning repeats on every build and on every site, so
            // it is one line naming the fix, not one diagnostic each.
            let fold = !self.has_errors();
            let mut spelling = 0usize;
            // A warning the last check already printed, in a file this
            // one did not change, is one line rather than one diagnostic each.
            // `--all-warnings`, `--json` and `--canonical` still print every
            // one: the first two ask for them, the third is the flag whose
            // whole job is to show what a default run hides.
            let hide = !globals.all_warnings && !globals.json && !globals.canonical && fold;
            // `run` and `test` own stdout, so nothing of the compiler's
            // may land there.
            let own_stdout = DIAGS_ON_STDERR.contains(&command) || self.diag_stderr;
            let mut hidden = 0usize;
            let mut hidden_files: Vec<shiba_span::FileId> = Vec::new();
            // `--canonical --all-warnings` lists each spelling site.
            let list = globals.canonical && globals.all_warnings;
            let mut short = Vec::new();
            for diag in self.diagnostics.iter().filter(|diag| shown(globals, diag)) {
                if fold && !list && diag.code.as_str() == "W0006" {
                    // The line only where `W0006` is asked for.
                    spelling += usize::from(globals.canonical);
                    continue;
                }
                if hide
                    && diag.severity == Severity::Warning
                    // A spelling or idiom's visibility is `[lints]`' and
                    // `--canonical`'s, which a replay's key does not carry: a
                    // `[lints]` edit shows one that the last run hid, so it is
                    // new to the reader even though it was replayed.
                    && !shiba_diag::is_accepted(diag)
                    && self
                        .replayed
                        .iter()
                        .any(|(span, message)| *span == diag.primary_span() && *message == diag.message)
                {
                    hidden += 1;
                    let file = diag.primary_span().file;
                    if !hidden_files.contains(&file) {
                        hidden_files.push(file);
                    }
                    continue;
                }
                match globals.diag_format() {
                    DiagFormat::Json => {
                        if let Ok(text) = serde_json::to_string(&render_json(diag, &self.sources)) {
                            if own_stdout {
                                rendered.push(Stream::Stdout, std::mem::take(&mut out));
                                rendered.push(Stream::Stderr, format!("{text}\n"));
                            } else {
                                out.push_str(&text);
                                out.push('\n');
                            }
                        }
                    }
                    DiagFormat::Short => short.push(diag),
                    DiagFormat::Human => {
                        rendered.push(Stream::Stdout, std::mem::take(&mut out));
                        rendered.push(Stream::Stderr, render_human(diag, &self.sources));
                    }
                }
            }
            let text = shiba_diag::render_short(&short, &self.sources, &self.bases());
            if own_stdout {
                rendered.push(Stream::Stdout, std::mem::take(&mut out));
                rendered.push(Stream::Stderr, text);
            } else {
                out.push_str(&text);
            }
            if spelling > 0 {
                rendered.push(Stream::Stdout, std::mem::take(&mut out));
                rendered.push(
                    Stream::Stderr,
                    format!(
                        "{spelling} spelling warning(s) (W0006); `shibac fix` rewrites them \
                         (`--all-warnings` lists them)\n"
                    ),
                );
            }
            if hidden > 0 {
                rendered.push(Stream::Stdout, std::mem::take(&mut out));
                rendered.push(
                    Stream::Stderr,
                    format!(
                        "{hidden} warning(s) in {} unchanged file(s); `shibac check --all-warnings` lists them\n",
                        hidden_files.len()
                    ),
                );
            }
            if let Some(text) = &self.text {
                out.push_str(text);
            }
        }
        rendered.push(Stream::Stdout, out);
        if !globals.json {
            rendered.push(Stream::Stderr, self.note.clone());
        }
        // Idiom notes a default run hides are one line, not nothing.
        // One line for every file, not one each.
        if !globals.json && !globals.canonical && !self.spelling_files.is_empty() {
            let total: usize = self.spelling_files.iter().map(|entry| entry.1).sum();
            let (file, _, line, col) = &self.spelling_files[0];
            let file = shiba_diag::relative(Path::new(file), &self.bases()).display();
            rendered.push(
                Stream::Stderr,
                format!(
                    "note: {total} Rust spelling(s) in {} file(s), first at {file}:{line}:{col}; `shibac fix` will rewrite them\n",
                    self.spelling_files.len()
                ),
            );
        }
        if !globals.json && !globals.canonical && self.accepted_idioms > 0 {
            rendered.push(
                Stream::Stderr,
                format!(
                    "{} idiom note(s) hidden; `shibac check --canonical` lists them, `shibac fix` applies {} (`fix --idioms` also the likely ones)\n",
                    self.accepted_idioms, self.accepted_fixable
                ),
            );
        }
        if !globals.json && COUNTED.contains(&command) {
            let (errors, warnings) = self.counts();
            let plural =
                |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
            let parts: Vec<String> = [(errors, "error"), (warnings, "warning")]
                .into_iter()
                .filter(|(n, _)| *n > 0)
                .map(|(n, word)| plural(n, word))
                .collect();
            if !parts.is_empty() {
                rendered.push(Stream::Stderr, format!("{}\n", parts.join(", ")));
            }
        }
        rendered
    }
}

/// Whether `--errors-only` lets `diag` through.
fn shown(globals: &Globals, diag: &Diagnostic) -> bool {
    !globals.errors_only || diag.severity == Severity::Error
}

/// `shibac` reads `std` from disk, so an error inside it means the binary is
/// older than the std tree: attach that note to the first such error, once.
pub fn note_std_errors(report: &mut Report, std_path: Option<&Path>) {
    let Some(std) = std_path else {
        return;
    };
    let std = std.canonicalize().unwrap_or_else(|_| std.to_path_buf());
    let first = report.diagnostics.iter().position(|diag| {
        if diag.severity != Severity::Error {
            return false;
        }
        let file = diag.primary_span().file;
        if file.0 as usize >= report.sources.files().len() {
            return false;
        }
        let path = report.sources.path(file);
        path.canonicalize()
            .unwrap_or_else(|_| path.to_path_buf())
            .starts_with(&std)
    });
    let Some(first) = first else {
        return;
    };
    let note = format!(
        "this error is inside std ({}), which this shibac cannot compile; std is probably \
         newer than the binary — rebuild it: cargo build --release -p shibac",
        std.display()
    );
    let diag = report.diagnostics[first].clone().with_extra("note", note);
    report.diagnostics[first] = diag;
}

/// Which of the process's outputs a chunk goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// A command's output, as the bytes for each stream in order, and its exit code.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub chunks: Vec<(Stream, Vec<u8>)>,
    pub code: u8,
}

impl Rendered {
    fn push(&mut self, stream: Stream, text: String) {
        if !text.is_empty() {
            self.chunks.push((stream, text.into_bytes()));
        }
    }

    /// Write the chunks to this process's stdout and stderr; return the code.
    #[must_use]
    pub fn write(&self) -> u8 {
        shiba_diag::progress::end();
        let mut out = std::io::stdout().lock();
        let mut err = std::io::stderr().lock();
        for (stream, bytes) in &self.chunks {
            let _ = match stream {
                Stream::Stdout => out.write_all(bytes).and_then(|()| out.flush()),
                Stream::Stderr => err.write_all(bytes),
            };
        }
        let _ = out.flush();
        self.code
    }
}
