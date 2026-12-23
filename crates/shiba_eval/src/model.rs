//! Model protocol: `sh -c <model-cmd>`, cwd a fresh empty temp dir. With a
//! `{context_file}` placeholder in the command, the shared context goes in
//! that file and only the task text on stdin; else both go on stdin. Stdout
//! is `claude -p --output-format json` JSON (has `result`) or plain text.
//! Usage may also come on `$SHIBA_EVAL_USAGE_FILE` or stderr (see README).

use std::fmt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use crate::task::Lang;
use crate::{run_with_timeout, ScratchDir};

pub const DEFAULT_MODEL_CMD: &str = r#"claude -p --output-format json --tools "" --no-session-persistence --strict-mcp-config --safe-mode --exclude-dynamic-system-prompt-sections --append-system-prompt-file {context_file}"#;

/// Replaced by the shell-quoted absolute path of the shared context file.
pub const CONTEXT_FILE: &str = "{context_file}";

/// One model call's input.
#[derive(Debug, Clone, Copy)]
pub struct Prompt<'a> {
    /// The per-language shared text, the same for every task of a run.
    pub shared: &'a str,
    /// Holds exactly `shared`.
    pub shared_file: &'a Path,
    /// The rest, from the marker line on.
    pub task: &'a str,
}

impl Prompt<'_> {
    /// The single stdin prompt for a command without [`CONTEXT_FILE`].
    #[must_use]
    pub fn whole(&self) -> String {
        crate::prompt::join(self.shared, self.task)
    }
}

/// The first line of every prompt.
#[must_use]
pub fn marker(task: &str, lang: Lang, attempt: u32) -> String {
    format!("[eval task={task} lang={lang} attempt={attempt}]")
}

/// What the model reported about itself; `None` when not reported.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub duration_ms: Option<u64>,
}

impl Usage {
    /// Fields of `self`, else of `other`.
    #[must_use]
    pub fn or(self, other: Usage) -> Usage {
        Usage {
            input_tokens: self.input_tokens.or(other.input_tokens),
            output_tokens: self.output_tokens.or(other.output_tokens),
            cache_creation_input_tokens: self
                .cache_creation_input_tokens
                .or(other.cache_creation_input_tokens),
            cache_read_input_tokens: self
                .cache_read_input_tokens
                .or(other.cache_read_input_tokens),
            cost_usd: self.cost_usd.or(other.cost_usd),
            duration_ms: self.duration_ms.or(other.duration_ms),
        }
    }
}

/// Env var naming a file the model command may append usage lines to.
pub const USAGE_FILE_ENV: &str = "SHIBA_EVAL_USAGE_FILE";

/// Stderr lines `shiba-eval-usage: {json}` carry the same objects.
pub const USAGE_STDERR_PREFIX: &str = "shiba-eval-usage:";

/// Sums usage objects (`input_tokens`, `output_tokens`,
/// `cache_creation_input_tokens`, `cache_read_input_tokens`, `cost_usd`) from
/// JSON lines; other lines are skipped, absent fields stay `None`.
#[must_use]
pub fn parse_usage_lines<'a>(lines: impl Iterator<Item = &'a str>) -> Usage {
    fn add(a: &mut Option<u64>, v: Option<u64>) {
        if let Some(v) = v {
            *a = Some(a.unwrap_or(0) + v);
        }
    }
    let mut u = Usage::default();
    for line in lines {
        let Ok(Value::Object(o)) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let n = |k: &str| o.get(k).and_then(Value::as_u64);
        add(&mut u.input_tokens, n("input_tokens"));
        add(&mut u.output_tokens, n("output_tokens"));
        add(
            &mut u.cache_creation_input_tokens,
            n("cache_creation_input_tokens"),
        );
        add(&mut u.cache_read_input_tokens, n("cache_read_input_tokens"));
        if let Some(c) = o.get("cost_usd").and_then(Value::as_f64) {
            u.cost_usd = Some(u.cost_usd.unwrap_or(0.0) + c);
        }
    }
    u
}

#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub text: String,
    pub is_error: bool,
    pub usage: Usage,
}

#[must_use]
pub fn parse_output(stdout: &str) -> Parsed {
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(stdout.trim()) {
        if let Some(result) = obj.get("result") {
            let usage = obj.get("usage");
            let tokens = |k: &str| usage.and_then(|u| u.get(k)).and_then(Value::as_u64);
            return Parsed {
                text: result
                    .as_str()
                    .map_or_else(|| result.to_string(), str::to_string),
                is_error: obj.get("is_error").and_then(Value::as_bool) == Some(true),
                usage: Usage {
                    input_tokens: tokens("input_tokens"),
                    output_tokens: tokens("output_tokens"),
                    cache_creation_input_tokens: tokens("cache_creation_input_tokens"),
                    cache_read_input_tokens: tokens("cache_read_input_tokens"),
                    cost_usd: obj.get("total_cost_usd").and_then(Value::as_f64),
                    duration_ms: obj.get("duration_ms").and_then(Value::as_u64),
                },
            };
        }
    }
    Parsed {
        text: stdout.to_string(),
        is_error: false,
        usage: Usage::default(),
    }
}

/// The last fence tagged for `lang`, else the last fence; `None` with no fence.
#[must_use]
pub fn extract_code(answer: &str, lang: Lang) -> Option<String> {
    let fences = fences(answer);
    fences
        .iter()
        .rev()
        .find(|f| lang.fence_tags().contains(&f.tag.as_str()))
        .or(fences.last())
        .map(|f| f.body.clone())
}

struct Fence {
    tag: String,
    body: String,
}

fn fences(text: &str) -> Vec<Fence> {
    let mut out = Vec::new();
    // (backtick count, tag, body)
    let mut open: Option<(usize, String, String)> = None;
    for line in text.lines() {
        let t = line.trim_start();
        let ticks = t.bytes().take_while(|&b| b == b'`').count();
        let rest = &t[ticks..];
        match &mut open {
            None if ticks >= 3 => {
                let tag = rest
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                open = Some((ticks, tag, String::new()));
            }
            None => {}
            Some((n, _, _)) if ticks >= *n && rest.trim().is_empty() => {
                let (_, tag, body) = open.take().unwrap();
                out.push(Fence { tag, body });
            }
            Some((_, _, body)) => {
                body.push_str(line);
                body.push('\n');
            }
        }
    }
    // An unclosed fence (truncated answer) runs to the end.
    if let Some((_, tag, body)) = open {
        out.push(Fence { tag, body });
    }
    out
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub text: String,
    pub usage: Usage,
    /// Measured by the harness.
    pub wall: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ModelError {
    Spawn(String),
    Timeout(Duration),
    /// Non-zero exit; `stderr` is the tail.
    Failed {
        code: Option<i32>,
        stderr: String,
    },
    /// JSON output with `is_error: true`.
    Reported(String),
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelError::Spawn(e) => write!(f, "model command failed to start: {e}"),
            ModelError::Timeout(d) => write!(f, "model timed out after {}s", d.as_secs()),
            ModelError::Failed { code, stderr } => match code {
                Some(c) => write!(f, "model exited with {c}: {stderr}"),
                None => write!(f, "model killed by a signal: {stderr}"),
            },
            ModelError::Reported(e) => write!(f, "model reported an error: {e}"),
        }
    }
}

impl std::error::Error for ModelError {}

pub trait Model {
    fn ask(&self, prompt: &Prompt<'_>) -> Result<Reply, ModelError>;
}

#[derive(Debug, Clone)]
pub struct CommandModel {
    pub cmd: String,
    pub timeout: Duration,
}

impl Model for CommandModel {
    fn ask(&self, prompt: &Prompt<'_>) -> Result<Reply, ModelError> {
        let spawn = |e: std::io::Error| ModelError::Spawn(e.to_string());
        let dir = ScratchDir::new("shiba-eval-model").map_err(spawn)?;
        let (line, stdin) = if self.cmd.contains(CONTEXT_FILE) {
            let path = sh_quote(&prompt.shared_file.to_string_lossy());
            (
                self.cmd.replace(CONTEXT_FILE, &path),
                prompt.task.to_string(),
            )
        } else {
            (self.cmd.clone(), prompt.whole())
        };
        let mut cmd = Command::new("sh");
        let usage_file = dir.path().join("usage.jsonl");
        cmd.arg("-c")
            .arg(&line)
            .current_dir(dir.path())
            .env(USAGE_FILE_ENV, &usage_file);
        let fin = run_with_timeout(cmd, stdin.as_bytes(), self.timeout).map_err(spawn)?;
        let Some(status) = fin.status else {
            return Err(ModelError::Timeout(self.timeout));
        };
        let stderr = String::from_utf8_lossy(&fin.stderr);
        let side = parse_usage_lines(
            std::fs::read_to_string(&usage_file)
                .unwrap_or_default()
                .lines()
                .chain(
                    stderr
                        .lines()
                        .filter_map(|l| l.strip_prefix(USAGE_STDERR_PREFIX)),
                ),
        );
        let mut parsed = parse_output(&String::from_utf8_lossy(&fin.stdout));
        parsed.usage = parsed.usage.or(side);
        if parsed.is_error {
            return Err(ModelError::Reported(parsed.text));
        }
        if !status.success() {
            return Err(ModelError::Failed {
                code: status.code(),
                stderr: tail(&stderr, 2000),
            });
        }
        Ok(Reply {
            text: parsed.text,
            usage: parsed.usage,
            wall: fin.wall,
        })
    }
}

/// `s` single-quoted for `sh`.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The last `max` bytes of `s`, on a char boundary.
pub(crate) fn tail(s: &str, max: usize) -> String {
    let mut start = s.len().saturating_sub(max);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_format() {
        assert_eq!(
            marker("01-fizzbuzz", Lang::Shiba, 1),
            "[eval task=01-fizzbuzz lang=shiba attempt=1]"
        );
        assert_eq!(
            marker("20-traffic", Lang::Rust, 4),
            "[eval task=20-traffic lang=rust attempt=4]"
        );
    }

    #[test]
    fn parses_claude_json() {
        let out = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":1234,
            "result":"```rust\nfn main() {}\n```","total_cost_usd":0.0125,
            "usage":{"input_tokens":5,"cache_creation_input_tokens":100,
                     "cache_read_input_tokens":200,"output_tokens":42}}"#;
        let p = parse_output(out);
        assert_eq!(p.text, "```rust\nfn main() {}\n```");
        assert!(!p.is_error);
        assert_eq!(
            p.usage,
            Usage {
                input_tokens: Some(5),
                output_tokens: Some(42),
                cache_creation_input_tokens: Some(100),
                cache_read_input_tokens: Some(200),
                cost_usd: Some(0.0125),
                duration_ms: Some(1234),
            }
        );
    }

    #[test]
    fn json_is_error() {
        let p = parse_output(r#"{"is_error":true,"result":"rate limited"}"#);
        assert!(p.is_error);
        assert_eq!(p.text, "rate limited");
        assert_eq!(p.usage, Usage::default());
    }

    #[test]
    fn plain_text_and_json_without_result() {
        for out in ["just code\n", r#"{"answer":"x"}"#, "[1,2]"] {
            let p = parse_output(out);
            assert_eq!(p.text, out);
            assert!(!p.is_error);
            assert_eq!(p.usage, Usage::default());
        }
    }

    #[test]
    fn fence_prefers_last_tagged() {
        let a = "```shiba\nfirst\n```\ntext\n```rust\nr\n```\n```shiba\nsecond\n```\n```\nuntagged\n```\n";
        assert_eq!(extract_code(a, Lang::Shiba).as_deref(), Some("second\n"));
        assert_eq!(extract_code(a, Lang::Rust).as_deref(), Some("r\n"));
    }

    #[test]
    fn fence_falls_back_to_last() {
        let a = "```text\nnot it\n```\n```\nlast\n```";
        assert_eq!(extract_code(a, Lang::Shiba).as_deref(), Some("last\n"));
        assert_eq!(
            extract_code("```RS,ignore\nx\n```", Lang::Rust).as_deref(),
            Some("x\n")
        );
    }

    #[test]
    fn no_fence_is_none() {
        assert_eq!(extract_code("fn main() {}\n", Lang::Rust), None);
        assert_eq!(extract_code("", Lang::Shiba), None);
    }

    #[test]
    fn longer_fence_and_unclosed() {
        let a = "````rust\n```\ninner\n```\n````\n";
        assert_eq!(
            extract_code(a, Lang::Rust).as_deref(),
            Some("```\ninner\n```\n")
        );
        assert_eq!(
            extract_code("```shiba\ncut off", Lang::Shiba).as_deref(),
            Some("cut off\n")
        );
    }

    fn prompt<'a>(task: &'a str, file: &'a Path) -> Prompt<'a> {
        Prompt {
            shared: "ctx\n",
            shared_file: file,
            task,
        }
    }

    #[test]
    fn command_model_runs_in_empty_dir_with_prompt_on_stdin() {
        let m = CommandModel {
            cmd: "ls -A | wc -l | tr -d ' '; cat".into(),
            timeout: Duration::from_secs(10),
        };
        let r = m
            .ask(&prompt(
                "[eval task=t lang=rust attempt=1]\n",
                Path::new("/x"),
            ))
            .unwrap();
        assert_eq!(r.text, "0\nctx\n\n[eval task=t lang=rust attempt=1]\n");
    }

    #[test]
    fn context_file_placeholder_takes_the_shared_text() {
        let dir = ScratchDir::new("shiba-eval-test").unwrap();
        let file = dir.path().join("it's ctx.txt");
        std::fs::write(&file, "ctx\n").unwrap();
        let m = CommandModel {
            cmd: "cat {context_file}; echo --; cat".into(),
            timeout: Duration::from_secs(10),
        };
        let r = m.ask(&prompt("[eval]\n", &file)).unwrap();
        assert_eq!(r.text, "ctx\n--\n[eval]\n");
    }

    #[test]
    fn usage_from_file_and_stderr_is_summed() {
        let m = CommandModel {
            cmd: r#"echo '{"input_tokens":10,"output_tokens":2,"cost_usd":0.5}' >> "$SHIBA_EVAL_USAGE_FILE"
echo 'noise' >&2
echo 'shiba-eval-usage: {"input_tokens":5,"output_tokens":1,"cost_usd":0.25}' >&2
echo ans"#
                .into(),
            timeout: Duration::from_secs(10),
        };
        let r = m.ask(&prompt("", Path::new("/x"))).unwrap();
        assert_eq!(r.text, "ans\n");
        assert_eq!(r.usage.input_tokens, Some(15));
        assert_eq!(r.usage.output_tokens, Some(3));
        assert_eq!(r.usage.cost_usd, Some(0.75));
        assert_eq!(r.usage.cache_read_input_tokens, None);
    }

    #[test]
    fn stdout_json_usage_wins_over_side_channel() {
        let m = CommandModel {
            cmd: r#"echo '{"output_tokens":9}' >> "$SHIBA_EVAL_USAGE_FILE"
echo '{"result":"x","usage":{"output_tokens":4}}'"#
                .into(),
            timeout: Duration::from_secs(10),
        };
        let r = m.ask(&prompt("", Path::new("/x"))).unwrap();
        assert_eq!(r.usage.output_tokens, Some(4));
    }

    #[test]
    fn command_model_errors() {
        let m = |cmd: &str, ms| CommandModel {
            cmd: cmd.into(),
            timeout: Duration::from_millis(ms),
        };
        assert!(matches!(
            m("echo boom >&2; exit 3", 10_000).ask(&prompt("", Path::new("/x"))),
            Err(ModelError::Failed { code: Some(3), stderr }) if stderr == "boom\n"
        ));
        assert!(matches!(
            m(r#"echo '{"is_error":true,"result":"no"}'; exit 1"#, 10_000).ask(&prompt("", Path::new("/x"))),
            Err(ModelError::Reported(e)) if e == "no"
        ));
        assert!(matches!(
            m("sleep 30", 200).ask(&prompt("", Path::new("/x"))),
            Err(ModelError::Timeout(_))
        ));
    }
}
