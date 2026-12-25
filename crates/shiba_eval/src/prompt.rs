//! Prompts: the marker line, shared instructions, per-language context, the
//! task spec, and for a fix the previous answer and its failure.

use std::fmt;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::str::FromStr;
use std::time::Duration;

use crate::lang::{clean_env, write_shiba_package, SHIBAC_ENV};
use crate::model::{marker, tail};
use crate::task::{Kind, Lang, Task};
use crate::{run_with_timeout, Error, Result, ScratchDir};

/// The SPEC.md top-level sections a full shiba prompt carries.
pub const SPEC_SECTIONS: [u32; 8] = [2, 3, 4, 5, 6, 7, 10, 16];
/// The sections a lean prompt carries.
pub const LEAN_SPEC_SECTIONS: [u32; 7] = [2, 3, 4, 5, 6, 10, 16];
/// Subsections a lean prompt drops (drop order, unsafe).
pub const LEAN_SPEC_DROP: [&str; 2] = ["4.4", "4.6"];

/// Which shiba context prompts carry (`--context`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContextKind {
    /// [`SPEC_SECTIONS`] plus `shibac api <std> --docs`.
    Full,
    /// `shibac primer` alone: the rules, the accepted spellings, the std
    /// surface and the workflow, with no SPEC slice. `primer` parses here too.
    #[default]
    Lean,
    /// [`LEAN_SPEC_SECTIONS`] minus [`LEAN_SPEC_DROP`], plus the
    /// std surface `shibac primer` prints. The A/B against [`Self::Lean`].
    Spec,
}

impl ContextKind {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            ContextKind::Full => "full",
            ContextKind::Lean => "lean",
            ContextKind::Spec => "spec",
        }
    }
}

impl fmt::Display for ContextKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for ContextKind {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "full" => Ok(ContextKind::Full),
            "lean" | "primer" => Ok(ContextKind::Lean),
            "spec" => Ok(ContextKind::Spec),
            _ => Err(Error(format!(
                "unknown context `{s}` (expected full, lean, spec or primer)"
            ))),
        }
    }
}

/// Per-run context, built once.
#[derive(Debug, Clone, Default)]
pub struct Context {
    /// SPEC slice plus std API; empty when shiba is not run.
    pub shiba: String,
}

impl Context {
    #[must_use]
    pub fn new(spec_slice: &str, std_api: &str) -> Self {
        Context {
            shiba: format!(
                "## shiba language reference (SPEC excerpts)\n\n{}\n\n## shiba standard library API\n\n```\n{}```\n",
                spec_slice.trim_end(),
                std_api
            ),
        }
    }

    /// The shiba context of `kind` from SPEC.md text and the std dir.
    pub fn shiba(
        shibac: &Path,
        spec: &str,
        std_dir: &Path,
        kind: ContextKind,
        timeout: Duration,
    ) -> Result<Self> {
        let api = std_api(shibac, std_dir, kind, timeout)?;
        Ok(Context::new(&spec_slice(spec, kind), &api))
    }

    fn for_lang(&self, lang: Lang) -> &str {
        match lang {
            Lang::Shiba => &self.shiba,
            Lang::Rust => RUST_CONTEXT,
        }
    }
}

const RUST_CONTEXT: &str = "## Rust\n\nA single file `main.rs`, std only (no crates), edition 2021, built with `rustc --edition 2021 -O main.rs`.\n";

/// The `## N. …` sections of SPEC.md that `kind` carries, in order.
#[must_use]
pub fn spec_slice(spec: &str, kind: ContextKind) -> String {
    let (sections, drop): (&[u32], &[&str]) = match kind {
        ContextKind::Full => (&SPEC_SECTIONS, &[]),
        ContextKind::Spec => (&LEAN_SPEC_SECTIONS, &LEAN_SPEC_DROP),
        // The primer carries the rules itself, so no SPEC section is added.
        ContextKind::Lean => (&[], &[]),
    };
    let mut out = String::new();
    let (mut keep, mut keep_sub) = (false, true);
    for line in spec.lines() {
        if let Some(head) = line.strip_prefix("## ") {
            let n = head.split('.').next().and_then(|n| n.trim().parse().ok());
            keep = n.is_some_and(|n| sections.contains(&n));
            keep_sub = true;
        } else if let Some(head) = line.strip_prefix("### ") {
            keep_sub = !drop.contains(&head.split_whitespace().next().unwrap_or(""));
        }
        if keep && keep_sub {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// The std API text for `kind`: `shibac api <std_dir> --docs`, or per lean
/// module `// std::<m>` and its signatures.
pub fn std_api(
    shibac: &Path,
    std_dir: &Path,
    kind: ContextKind,
    timeout: Duration,
) -> Result<String> {
    let io = |e: std::io::Error| Error(format!("shibac api: {e}"));
    let dir = ScratchDir::new("shiba-eval-api").map_err(io)?;
    let cwd = dir.path().join("cwd");
    fs::create_dir(&cwd).map_err(io)?;
    write_shiba_package(&cwd, "fn main() {\n}\n", &[]).map_err(io)?;
    if kind == ContextKind::Full {
        return api(shibac, &cwd, std_dir, true, timeout);
    }
    primer(shibac, &cwd, std_dir, timeout, kind == ContextKind::Spec)
}

/// `shibac primer --std <dir>`: with `surface_only` its JSON `std` field, the
/// std surface the lean context carries, else the whole primer.
fn primer(
    shibac: &Path,
    cwd: &Path,
    std_dir: &Path,
    timeout: Duration,
    surface_only: bool,
) -> Result<String> {
    let io = |e: std::io::Error| Error(format!("shibac primer: {e}"));
    let mut cmd = Command::new(shibac);
    cmd.arg("primer");
    if surface_only {
        cmd.arg("--format").arg("json");
    }
    cmd.arg("--std").arg(std_dir).current_dir(cwd);
    clean_env(&mut cmd, cwd, SHIBAC_ENV).map_err(io)?;
    let fin = run_with_timeout(cmd, b"", timeout).map_err(io)?;
    match fin.status {
        Some(s) if s.success() && !fin.truncated => {
            let text = String::from_utf8_lossy(&fin.stdout).into_owned();
            if !surface_only {
                return Ok(text);
            }
            let value: serde_json::Value = serde_json::from_str(text.trim())
                .map_err(|why| Error(format!("shibac primer: {why}")))?;
            value["std"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| Error("shibac primer: no `std` field".into()))
        }
        _ => Err(Error(format!(
            "`shibac primer` failed: {}{}",
            String::from_utf8_lossy(&fin.stdout),
            String::from_utf8_lossy(&fin.stderr)
        ))),
    }
}

/// `shibac api <package> [--docs]`, run with the scratch package `cwd` as cwd
/// (outside one shibac exits with a usage error).
fn api(shibac: &Path, cwd: &Path, package: &Path, docs: bool, timeout: Duration) -> Result<String> {
    let io = |e: std::io::Error| Error(format!("shibac api: {e}"));
    let mut cmd = Command::new(shibac);
    cmd.arg("api").arg(package).current_dir(cwd);
    if docs {
        cmd.arg("--docs");
    }
    clean_env(&mut cmd, cwd, SHIBAC_ENV).map_err(io)?;
    let fin = run_with_timeout(cmd, b"", timeout).map_err(io)?;
    match fin.status {
        Some(s) if s.success() && !fin.truncated => {
            Ok(String::from_utf8_lossy(&fin.stdout).into_owned())
        }
        _ => Err(Error(format!(
            "`{} api {}` failed: {}{}",
            shibac.display(),
            package.display(),
            String::from_utf8_lossy(&fin.stdout),
            String::from_utf8_lossy(&fin.stderr)
        ))),
    }
}

/// Why the previous attempt failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The answer had no fenced code block.
    NoCode,
    /// Compiler diagnostics (shiba: the JSON array; Rust: stderr).
    Compile(String),
    /// Non-zero exit or timeout (`code` None).
    Runtime {
        code: Option<i32>,
        timed_out: bool,
        stderr: String,
        diff: Option<String>,
    },
    WrongOutput {
        diff: String,
    },
}

impl Failure {
    /// The text shown to the model (and saved as `feedback.txt`).
    #[must_use]
    pub fn render(&self) -> String {
        match self {
            Failure::NoCode => {
                "Your answer contained no fenced code block, so there was nothing to compile.\n"
                    .into()
            }
            Failure::Compile(d) => format!("The program did not compile:\n\n{}", ensure_nl(d)),
            Failure::Runtime {
                code,
                timed_out,
                stderr,
                diff,
            } => {
                let mut s = if *timed_out {
                    "The program was killed at the time limit.\n".to_string()
                } else {
                    match code {
                        Some(c) => format!("The program exited with code {c}.\n"),
                        None => "The program was killed by a signal.\n".to_string(),
                    }
                };
                if !stderr.is_empty() {
                    s += &format!("\nstderr (tail):\n{}", ensure_nl(&tail(stderr, 2000)));
                }
                if let Some(d) = diff {
                    s += &format!("\nstdout differs from the expected output:\n{d}");
                }
                s
            }
            Failure::WrongOutput { diff } => {
                format!("The program ran, but stdout differs from the expected output:\n{diff}")
            }
        }
    }
}

fn ensure_nl(s: &str) -> String {
    if s.ends_with('\n') || s.is_empty() {
        s.to_string()
    } else {
        format!("{s}\n")
    }
}

/// The previous attempt, for a fix prompt.
#[derive(Debug, Clone)]
pub struct Previous<'a> {
    /// The extracted code, or the whole answer when it had none.
    pub code: &'a str,
    pub failure: &'a Failure,
}

/// The shared text every `lang` prompt starts with; byte-identical across
/// tasks, so a model can cache it.
#[must_use]
pub fn shared(ctx: &Context, lang: Lang) -> String {
    format!(
        "Write a complete {lang} program that solves the task below. It reads stdin and \
         command-line arguments only as the task says, and its stdout must match the \
         expected output exactly, byte for byte. Exit with code 0.\n\n{}",
        ctx.for_lang(lang)
    )
}

/// The task-specific text, from the marker line on; `previous` is set for
/// every fix.
#[must_use]
pub fn task_text(task: &Task, lang: Lang, attempt: u32, previous: Option<&Previous<'_>>) -> String {
    let tag = lang.fence_tags()[0];
    let mut p = format!("{}\n", marker(&task.id, lang, attempt));
    p += &format!("\n## Task\n\n{}\n", task.spec.trim_end());
    if task.kind == Kind::Edit {
        if let Some(starting) = task.starting(lang) {
            p += &format!(
                "\n## The program to change\n\n````{tag}\n{}````\n",
                ensure_nl(&starting)
            );
        }
    }
    if !task.files.is_empty() {
        p += "\n## Files the package already has\n\n";
        p += match lang {
            Lang::Shiba => {
                "They are already in the package's `src/`; your answer becomes `src/main.shiba`.\n"
            }
            Lang::Rust => {
                "They are already in the program's directory; your answer becomes `main.rs`.\n"
            }
        };
        for (path, text) in &task.files {
            p += &format!(
                "\n### {}\n\n````{tag}\n{}````\n",
                path.display(),
                ensure_nl(text)
            );
        }
    }
    if let Some(prev) = previous {
        p += &format!(
            "\n## Your previous answer\n\n````{tag}\n{}````\n\n## What went wrong\n\n{}",
            ensure_nl(prev.code),
            prev.failure.render()
        );
        p += "\nFix the program.\n";
    }
    p += &format!(
        "\n## Output format\n\nReply with the whole program in one fenced code block tagged \
         `{tag}` (```{tag} … ```). Nothing outside the block is used.\n"
    );
    p
}

/// Claude model tokens per prompt byte of shiba context. Measured: the lean
/// context cost 36.2k input tokens per task against 2.9k for Rust, over the
/// 67,973 extra bytes: (36.2k - 2.9k) / 67,973 = 0.49.
pub const MODEL_TOKENS_PER_BYTE: f64 = 0.49;
/// Input tokens a call costs beyond its prompt text (Rust 2.9k).
pub const MODEL_BASE_TOKENS: f64 = 2300.0;

/// `\w+|[^\s\w]` matches in `text`: a word run is one, each other
/// non-space char is one.
#[must_use]
pub fn approx_tokens(text: &str) -> usize {
    let (mut n, mut in_word) = (0, false);
    for c in text.chars() {
        let w = c.is_alphanumeric() || c == '_';
        if w {
            n += usize::from(!in_word);
        } else if !c.is_whitespace() {
            n += 1;
        }
        in_word = w;
    }
    n
}

/// What one language's prompts cost.
#[derive(Debug, Clone, PartialEq)]
pub struct Estimate {
    /// Bytes of the shared context (instructions plus language context).
    pub shared_bytes: usize,
    /// [`approx_tokens`] of the shared context.
    pub regex_tokens: usize,
    /// Estimated model input tokens per task (attempt 1).
    pub model_tokens: usize,
    /// Mean bytes of attempt-1 [`task_text`].
    pub task_bytes: usize,
}

/// The cost of `lang` prompts over `tasks`.
#[must_use]
pub fn estimate(ctx: &Context, lang: Lang, tasks: &[Task]) -> Estimate {
    let shared = shared(ctx, lang);
    let total: usize = tasks
        .iter()
        .map(|t| task_text(t, lang, 1, None).len())
        .sum();
    let task_bytes = total / tasks.len().max(1);
    let bytes = (shared.len() + task_bytes) as f64;
    Estimate {
        shared_bytes: shared.len(),
        regex_tokens: approx_tokens(&shared),
        model_tokens: (MODEL_BASE_TOKENS + bytes * MODEL_TOKENS_PER_BYTE).round() as usize,
        task_bytes,
    }
}

/// The whole prompt for `attempt` (1-based): [`shared`], a blank line, [`task_text`].
#[must_use]
pub fn build(
    ctx: &Context,
    task: &Task,
    lang: Lang,
    attempt: u32,
    previous: Option<&Previous<'_>>,
) -> String {
    join(
        &shared(ctx, lang),
        &task_text(task, lang, attempt, previous),
    )
}

/// `shared` and `task` as one stdin prompt.
#[must_use]
pub fn join(shared: &str, task: &str) -> String {
    format!("{shared}\n{task}")
}

/// Line diff of stdout against the expected output: ` ` same, `-` expected
/// only, `+` got only. Long outputs, lines and diffs are cut.
#[must_use]
pub fn diff(expected: &str, got: &str) -> String {
    const MAX_LINES: usize = 300;
    const MAX_OUT: usize = 60;
    const MAX_LINE_BYTES: usize = 200;
    const MAX_BYTES: usize = 8000;
    let e: Vec<&str> = expected.lines().take(MAX_LINES).collect();
    let g: Vec<&str> = got.lines().take(MAX_LINES).collect();
    let mut out = format!(
        "expected {} line(s), got {} line(s)\n--- expected\n+++ got\n",
        expected.lines().count(),
        got.lines().count()
    );
    if e == g {
        out += &format!(
            "(lines equal; the bytes differ: expected {:?}, got {:?} at the end)\n",
            end(expected),
            end(got)
        );
        return out;
    }
    // LCS table.
    let mut l = vec![vec![0u32; g.len() + 1]; e.len() + 1];
    for i in (0..e.len()).rev() {
        for j in (0..g.len()).rev() {
            l[i][j] = if e[i] == g[j] {
                l[i + 1][j + 1] + 1
            } else {
                l[i + 1][j].max(l[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut n, mut cut) = (0, 0, 0, 0);
    let mut push = |out: &mut String, c: char, s: &str| {
        n += 1;
        if n <= MAX_OUT && out.len() < MAX_BYTES {
            out.push(c);
            out.push_str(head(s, MAX_LINE_BYTES));
            if s.len() > MAX_LINE_BYTES {
                out.push_str(" …");
            }
            out.push('\n');
        } else {
            cut += 1;
        }
    };
    while i < e.len() || j < g.len() {
        if i < e.len() && j < g.len() && e[i] == g[j] {
            push(&mut out, ' ', e[i]);
            i += 1;
            j += 1;
        } else if i < e.len() && (j == g.len() || l[i + 1][j] >= l[i][j + 1]) {
            push(&mut out, '-', e[i]);
            i += 1;
        } else {
            push(&mut out, '+', g[j]);
            j += 1;
        }
    }
    if cut > 0 {
        out += &format!("… {cut} more diff line(s)\n");
    }
    out
}

/// The first `max` bytes of `s`, on a char boundary.
fn head(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// The last few bytes, to show a trailing-newline or `\r` difference.
fn end(s: &str) -> String {
    tail(s, 8)
}

#[cfg(test)]
mod tests {
    #[test]
    fn approx_tokens_counts_words_and_punctuation() {
        assert_eq!(approx_tokens(""), 0);
        assert_eq!(approx_tokens("  \n"), 0);
        assert_eq!(approx_tokens("fn main_1() {}"), 6);
        assert_eq!(approx_tokens("a.b::c"), 6);
    }

    use super::*;
    use std::path::PathBuf;

    fn task() -> Task {
        Task {
            id: "01-echo".into(),
            dir: PathBuf::from("/t/01-echo"),
            spec: "Print `hi`.\n".into(),
            expected: "hi\n".into(),
            stdin: None,
            args: Vec::new(),
            kind: Kind::Write,
            files: Vec::new(),
            needs: crate::task::Needs::default(),
        }
    }

    const SPEC: &str = "# SPEC\n\n## 1. Overview\nover\n## 2. Lexical\nlex\n### 2.1 Sub\nsub\n## 4. Own\nown\n### 4.4 Drop\ndrop\n### 4.5 Cell\ncell\n## 7. Attr\nattr\n## 8. FFI\nffi\n## 10. Std\nstd\n## 16. Example\nex\n## 17. Versioning\nver\n";

    #[test]
    fn spec_slice_keeps_listed_sections() {
        assert_eq!(
            spec_slice(SPEC, ContextKind::Full),
            "## 2. Lexical\nlex\n### 2.1 Sub\nsub\n## 4. Own\nown\n### 4.4 Drop\ndrop\n### 4.5 Cell\ncell\n## 7. Attr\nattr\n## 10. Std\nstd\n## 16. Example\nex\n"
        );
        assert_eq!(
            spec_slice(SPEC, ContextKind::Spec),
            "## 2. Lexical\nlex\n### 2.1 Sub\nsub\n## 4. Own\nown\n### 4.5 Cell\ncell\n## 10. Std\nstd\n## 16. Example\nex\n"
        );
        assert_eq!(spec_slice(SPEC, ContextKind::Lean), "");
    }

    fn real_spec() -> String {
        crate::read_doc(Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../SPEC.md"
        )))
        .unwrap()
    }

    #[test]
    fn spec_slice_is_small_and_keeps_key_rules() {
        let full = spec_slice(&real_spec(), ContextKind::Full);
        let lean = spec_slice(&real_spec(), ContextKind::Spec);
        // Every eval prompt carries this text, so it may grow only on purpose:
        // when it does, set the limit just above the new size.
        assert!(
            lean.len() < 56_300 && lean.len() < full.len(),
            "{}",
            lean.len()
        );
        for rule in [
            "Case is enforced by the compiler",
            "An untyped integer literal defaults to `i64`",
            "No implicit numeric conversion",
            "its final expression is the function's value",
            "Three mixtures require parentheses",
            "`let P = e else { D }` are as in Rust",
            "Closures use `fn` syntax",
            "`?` propagates `Result` and `Option`",
            "Bounds go only in `where` clauses",
            "Field-init shorthand",
            "Trait objects: `&dyn Area`",
            "A method call or named-field access looks through references, `Box`",
            "use path::*",
            "Implicit reborrow: a place",
            "A reference coerces through derefs",
            "A `const`/`static` initializer is built from literals",
            "is `(**n).value`",
            "## 16. Example Program",
        ] {
            assert!(lean.contains(rule), "lean SPEC slice lacks {rule:?}");
        }
        assert!(!lean.contains("### 4.6 Unsafe") && !lean.contains("## 7. Attributes"));
    }

    #[test]
    fn context_kind_parses() {
        assert_eq!("lean".parse::<ContextKind>(), Ok(ContextKind::Lean));
        assert_eq!("primer".parse::<ContextKind>(), Ok(ContextKind::Lean));
        assert_eq!("spec".parse::<ContextKind>(), Ok(ContextKind::Spec));
        assert_eq!("full".parse::<ContextKind>(), Ok(ContextKind::Full));
        assert!("huge".parse::<ContextKind>().is_err());
        assert_eq!(ContextKind::default(), ContextKind::Lean);
    }

    #[test]
    fn shared_context_comes_before_task_text() {
        let ctx = Context::new("## 2. Lexical\nlex\n", "pub fn println(s: &str)\n");
        let mut other = task();
        other.id = "02-other".into();
        other.spec = "Print `yo`.\n".into();
        let a = build(&ctx, &task(), Lang::Shiba, 1, None);
        let b = build(&ctx, &other, Lang::Shiba, 1, None);
        let shared = a.find("[eval task=").unwrap();
        assert_eq!(a[..shared], b[..shared]);
        assert!(a[..shared].contains("pub fn println") && !a[..shared].contains("01-echo"));
        assert_eq!(
            a,
            join(
                &super::shared(&ctx, Lang::Shiba),
                &task_text(&task(), Lang::Shiba, 1, None)
            )
        );
        assert!(task_text(&other, Lang::Shiba, 1, None).starts_with("[eval task=02-other "));
    }

    #[test]
    fn shiba_prompt_has_marker_spec_and_slice() {
        let ctx = Context::new(
            &spec_slice(SPEC, ContextKind::Full),
            "pub fn println(s: &str)\n",
        );
        let p = build(&ctx, &task(), Lang::Shiba, 1, None);
        assert!(
            p.contains("\n[eval task=01-echo lang=shiba attempt=1]\n"),
            "{p}"
        );
        assert!(p.contains("## Task\n\nPrint `hi`.\n"), "{p}");
        assert!(p.contains("## 2. Lexical\nlex\n"), "{p}");
        assert!(!p.contains("## 8. FFI"), "{p}");
        assert!(p.contains("pub fn println(s: &str)\n"), "{p}");
        assert!(p.contains("tagged `shiba`"), "{p}");
        assert!(!p.contains("previous answer"), "{p}");
    }

    #[test]
    fn rust_prompt_has_no_spec_slice() {
        let ctx = Context::new(
            &spec_slice(SPEC, ContextKind::Full),
            "pub fn println(s: &str)\n",
        );
        let p = build(&ctx, &task(), Lang::Rust, 1, None);
        assert!(
            p.contains("\n[eval task=01-echo lang=rust attempt=1]\n"),
            "{p}"
        );
        assert!(p.contains("Print `hi`."), "{p}");
        assert!(p.contains("edition 2021"), "{p}");
        assert!(!p.contains("Lexical") && !p.contains("println"), "{p}");
        assert!(p.contains("tagged `rust`"), "{p}");
    }

    #[test]
    fn fix_prompt_has_previous_code_and_failure() {
        let f = Failure::Compile("error[E0308]: mismatched types\n".into());
        let prev = Previous {
            code: "fn main() {}",
            failure: &f,
        };
        let p = build(&Context::default(), &task(), Lang::Rust, 2, Some(&prev));
        assert!(
            p.contains("\n[eval task=01-echo lang=rust attempt=2]\n"),
            "{p}"
        );
        assert!(p.contains("````rust\nfn main() {}\n````\n"), "{p}");
        assert!(p.contains("did not compile:\n\nerror[E0308]"), "{p}");
    }

    #[test]
    fn runtime_failure_render() {
        let f = Failure::Runtime {
            code: Some(101),
            timed_out: false,
            stderr: "panicked".into(),
            diff: Some(diff("a\n", "")),
        };
        assert_eq!(
            f.render(),
            "The program exited with code 101.\n\nstderr (tail):\npanicked\n\nstdout differs from the expected output:\nexpected 1 line(s), got 0 line(s)\n--- expected\n+++ got\n-a\n"
        );
    }

    #[test]
    fn diff_marks_changed_lines() {
        assert_eq!(
            diff("1\n2\nFizz\n4\n", "1\n2\n3\n4\n5\n"),
            "expected 4 line(s), got 5 line(s)\n--- expected\n+++ got\n 1\n 2\n-Fizz\n+3\n 4\n+5\n"
        );
    }

    #[test]
    fn diff_trailing_newline() {
        assert_eq!(
            diff("a\n", "a"),
            "expected 1 line(s), got 1 line(s)\n--- expected\n+++ got\n(lines equal; the bytes differ: expected \"a\\n\", got \"a\" at the end)\n"
        );
    }

    #[test]
    fn diff_is_cut() {
        let got: String = (0..100).map(|i| format!("{i}\n")).collect();
        let d = diff("", &got);
        assert!(d.ends_with("+59\n… 40 more diff line(s)\n"), "{d}");
    }

    #[test]
    fn diff_is_cut_by_bytes() {
        let got: String = (0..50).map(|_| "é".repeat(5000) + "\n").collect();
        let d = diff("", &got);
        assert!(d.len() < 9000, "{}", d.len());
        assert!(
            d.contains(" …\n") && d.ends_with("more diff line(s)\n"),
            "{d}"
        );
    }
}
