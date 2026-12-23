//! `shiba-eval failures`: shibac invocations and failures per Claude Code
//! JSONL transcript or shibacode session `.json` (auto-detected). A shell call
//! holding a `shibac build|check|run|test|fix|fmt` is one invocation; it failed
//! when its result is an error (Claude: `is_error`; shibacode: `Exit code: N`).

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;
use std::fs;
use std::path::PathBuf;

use serde_json::Value;

const SUBS: [&str; 6] = ["build", "check", "run", "test", "fix", "fmt"];

#[derive(Debug, Default, PartialEq)]
pub struct Session {
    pub name: String,
    pub invocations: u64,
    pub failed: u64,
    /// `E0710` -> occurrences in shibac results (errors and warnings).
    pub codes: BTreeMap<String, u64>,
    /// First error line (else first line) of each failed result -> count.
    pub repeats: BTreeMap<String, u64>,
}

/// Whether a shell command runs `shibac <sub>` for one of [`SUBS`].
fn is_shibac(cmd: &str) -> bool {
    let words: Vec<&str> = cmd
        .split(|c: char| c.is_whitespace() || ";&|()`".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().enumerate().any(|(i, w)| {
        (*w == "shibac" || w.ends_with("/shibac"))
            && words[i + 1..]
                .iter()
                .find(|a| !a.starts_with('-'))
                .is_some_and(|a| SUBS.contains(a))
    })
}

/// `E0710` from `error[E0710]:` / `warning[W0006]:`, else from a bare code.
fn codes(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(['[', ']', '"']).filter_map(|t| {
        let b = t.as_bytes();
        (b.len() == 5 && (b[0] == b'E' || b[0] == b'W') && b[1..].iter().all(u8::is_ascii_digit))
            .then(|| t.to_string())
    })
}

fn result_text(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The repeat key: the first `error` line, else a placeholder.
fn key(text: &str) -> String {
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with("error"))
        .unwrap_or("(failed, no error line)");
    line.trim().chars().take(100).collect()
}

#[must_use]
pub fn analyze(name: &str, jsonl: &str) -> Session {
    let mut s = Session {
        name: name.to_string(),
        ..Session::default()
    };
    let mut calls: HashSet<String> = HashSet::new();
    // (call id, text, failed)
    let mut results: Vec<(String, String, bool)> = Vec::new();
    match serde_json::from_str::<Value>(jsonl) {
        Ok(v) if v.pointer("/tree/nodes").is_some() => shibacode(&v, &mut calls, &mut results),
        _ => claude(jsonl, &mut calls, &mut results),
    }
    for (id, text, failed) in results {
        if !calls.contains(&id) {
            continue;
        }
        s.invocations += 1;
        for c in codes(&text) {
            *s.codes.entry(c).or_default() += 1;
        }
        if failed {
            s.failed += 1;
            *s.repeats.entry(key(&text)).or_default() += 1;
        }
    }
    s
}

type Results = Vec<(String, String, bool)>;

/// Claude Code JSONL: `tool_use` Bash blocks and `tool_result` blocks.
fn claude(jsonl: &str, calls: &mut HashSet<String>, results: &mut Results) {
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(Value::Array(blocks)) = v.pointer("/message/content") else {
            continue;
        };
        for b in blocks {
            match b.get("type").and_then(Value::as_str) {
                Some("tool_use") if b.get("name").and_then(Value::as_str) == Some("Bash") => {
                    let cmd = b.pointer("/input/command").and_then(Value::as_str);
                    if let (Some(cmd), Some(id)) = (cmd, b.get("id").and_then(Value::as_str)) {
                        if is_shibac(cmd) {
                            calls.insert(id.to_string());
                        }
                    }
                }
                Some("tool_result") => {
                    let id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("");
                    let text = result_text(b.get("content").unwrap_or(&Value::Null));
                    let failed = b.get("is_error").and_then(Value::as_bool) == Some(true);
                    results.push((id.to_string(), text, failed));
                }
                _ => {}
            }
        }
    }
}

/// shibacode session `.json`: `tree.nodes.*.message`, `bash` tool calls with
/// JSON-string arguments, `tool` messages whose text has `Exit code: N`.
fn shibacode(v: &Value, calls: &mut HashSet<String>, results: &mut Results) {
    let Some(Value::Object(nodes)) = v.pointer("/tree/nodes") else {
        return;
    };
    for m in nodes.values().filter_map(|n| n.get("message")) {
        match m.get("role").and_then(Value::as_str) {
            Some("assistant") => {
                for c in m
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let args = c.pointer("/function/arguments").and_then(Value::as_str);
                    let cmd = args
                        .and_then(|a| serde_json::from_str::<Value>(a).ok())
                        .and_then(|a| a.get("command").and_then(Value::as_str).map(String::from));
                    if c.pointer("/function/name").and_then(Value::as_str) == Some("bash")
                        && cmd.is_some_and(|c| is_shibac(&c))
                    {
                        if let Some(id) = c.get("id").and_then(Value::as_str) {
                            calls.insert(id.to_string());
                        }
                    }
                }
            }
            Some("tool") => {
                let id = m.get("tool_call_id").and_then(Value::as_str).unwrap_or("");
                let text = m.get("content").and_then(Value::as_str).unwrap_or("");
                let failed = text.lines().any(|l| {
                    l.strip_prefix("Exit code: ")
                        .is_some_and(|n| n.trim() != "0")
                }) || text.contains("[note] Exit 0, but the output reports a FAILED");
                results.push((id.to_string(), text.to_string(), failed));
            }
            _ => {}
        }
    }
}

/// `.jsonl` files given directly, or directly inside a given directory.
pub fn collect(paths: &[PathBuf]) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() {
            let mut v: Vec<PathBuf> = fs::read_dir(p)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "jsonl" || x == "json"))
                .collect();
            v.sort();
            out.extend(v);
        } else {
            out.push(p.clone());
        }
    }
    Ok(out)
}

/// Markdown summary: per session, totals, codes, top `top` repeated failures.
pub fn report(paths: &[PathBuf], top: usize) -> std::io::Result<String> {
    let mut sessions = Vec::new();
    for f in collect(paths)? {
        let name = f.file_stem().map_or_else(String::new, |n| {
            n.to_string_lossy().chars().take(8).collect()
        });
        let s = analyze(&name, &fs::read_to_string(&f)?);
        if s.invocations > 0 {
            sessions.push(s);
        }
    }
    Ok(render(&sessions, top))
}

fn render(sessions: &[Session], top: usize) -> String {
    let mut codes: BTreeMap<&str, u64> = BTreeMap::new();
    let mut repeats: BTreeMap<&str, u64> = BTreeMap::new();
    let (mut inv, mut failed) = (0, 0);
    let mut o = String::from("| session | shibac invocations | failed |\n|---|---|---|\n");
    for s in sessions {
        let _ = writeln!(o, "| {} | {} | {} |", s.name, s.invocations, s.failed);
        inv += s.invocations;
        failed += s.failed;
        for (k, n) in &s.codes {
            *codes.entry(k).or_default() += n;
        }
        for (k, n) in &s.repeats {
            *repeats.entry(k).or_default() += n;
        }
    }
    let _ = writeln!(
        o,
        "| total ({} sessions) | {inv} | {failed} |",
        sessions.len()
    );
    fn ranked<'a>(m: &BTreeMap<&'a str, u64>) -> Vec<(&'a str, u64)> {
        let mut v: Vec<_> = m.iter().map(|(k, n)| (*k, *n)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        v
    }
    o.push_str("\n| code | count |\n|---|---|\n");
    for (k, n) in ranked(&codes) {
        let _ = writeln!(o, "| {k} | {n} |");
    }
    o.push_str("\n| top repeated failure | count |\n|---|---|\n");
    for (k, n) in ranked(&repeats).into_iter().take(top) {
        let _ = writeln!(o, "| {} | {n} |", k.replace('|', "\\|"));
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = include_str!("../tests/failures/a.jsonl");
    const B: &str = include_str!("../tests/failures/b.jsonl");

    #[test]
    fn detects_shibac_subcommands() {
        for c in [
            "shibac build",
            "cd x && ./target/release/shibac --strict check src",
            "RUST_LOG=1 shibac run | head",
            "(shibac test)",
        ] {
            assert!(is_shibac(c), "{c}");
        }
        for c in [
            "shibac api std",
            "cargo build -p shibac",
            "echo shibac",
            "ls",
        ] {
            assert!(!is_shibac(c), "{c}");
        }
    }

    #[test]
    fn counts_one_session() {
        let s = analyze("a", A);
        assert_eq!((s.invocations, s.failed), (4, 2));
        assert_eq!(s.codes["E0710"], 3);
        assert_eq!(s.codes["W0006"], 1);
        assert_eq!(s.repeats["error[E0710]: unknown name `x`"], 2);
    }

    #[test]
    fn shibacode_session() {
        let s = analyze("c", include_str!("../tests/failures/shibacode.json"));
        assert_eq!((s.invocations, s.failed), (3, 2));
        assert_eq!(s.codes["E0715"], 1);
        assert_eq!(s.codes["E0710"], 1);
        assert_eq!(s.repeats["error[E0710]: unknown name `x`"], 1);
    }

    #[test]
    fn renders_totals_and_top() {
        let sessions = [analyze("a", A), analyze("b", B)];
        let t = render(&sessions, 1);
        assert!(t.contains("| total (2 sessions) | 5 | 3 |"), "{t}");
        assert!(t.contains("| E0710 | 4 |"), "{t}");
        assert!(t.contains("| error[E0710]: unknown name `x` | 3 |"), "{t}");
        assert!(!t.contains("E0308]: mismatched types |"), "{t}");
    }
}
