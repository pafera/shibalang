//! `shiba.lint`: the warnings a package has accepted, and why.
//!
//! One line per class, `code idiom path count` (`-` where the code carries no
//! idiom), so a `#` line above it holds the reason. `shibac check
//! --update-lint` rewrites the file from the run; every other command drops
//! the warnings it accepts, so a *new* one is the only one on screen. An
//! entry that matches fewer sites than it records is reported as stale, which
//! is what makes the file shrink when the code changes.

use std::collections::HashMap;
use std::path::Path;

use shiba_diag::{Diagnostic, Severity};
use shiba_span::SourceMap;

use crate::report::Report;

/// The file a package keeps its accepted warnings in.
pub const FILE: &str = "shiba.lint";

/// One accepted diagnostic class in one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub code: String,
    pub idiom: String,
    pub path: String,
    pub count: usize,
}

impl Entry {
    fn key(&self) -> (String, String, String) {
        (self.code.clone(), self.idiom.clone(), self.path.clone())
    }
}

/// What one run did with the baseline.
pub struct Applied {
    /// How many warnings the baseline absorbed.
    pub accepted: usize,
    /// Entries that matched fewer sites than they record.
    pub stale: Vec<(Entry, usize)>,
}

/// Read `shiba.lint` from the package root; `None` when the package has none.
pub fn load(root: &Path) -> Option<Vec<Entry>> {
    let text = std::fs::read_to_string(root.join(FILE)).ok()?;
    let mut entries = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(code), Some(idiom), Some(path), Some(count)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Ok(count) = count.parse::<usize>() else {
            continue;
        };
        entries.push(Entry {
            code: code.to_string(),
            idiom: idiom.to_string(),
            path: path.to_string(),
            count,
        });
    }
    Some(entries)
}

/// The `(code, idiom, path)` a diagnostic is accepted under.
fn key(diag: &Diagnostic, sources: &SourceMap, root: &Path) -> (String, String, String) {
    let idiom = diag
        .extra
        .get("idiom")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("-")
        .to_string();
    let span = diag.primary_span();
    let path = if span.is_dummy() || span.file.0 as usize >= sources.files().len() {
        "-".to_string()
    } else {
        let full = sources.path(span.file);
        full.strip_prefix(root)
            .unwrap_or(full)
            .to_string_lossy()
            .replace('\\', "/")
    };
    (diag.code.to_string(), idiom, path)
}

/// Drop the warnings the package's `shiba.lint` accepts.
pub fn apply(report: &mut Report, root: &Path) -> Option<Applied> {
    let entries = load(root)?;
    let mut budget: HashMap<(String, String, String), usize> = HashMap::new();
    for entry in &entries {
        *budget.entry(entry.key()).or_default() += entry.count;
    }
    let mut accepted = 0;
    let mut kept = Vec::with_capacity(report.diagnostics.len());
    for diag in std::mem::take(&mut report.diagnostics) {
        if diag.severity == Severity::Warning {
            let key = key(&diag, &report.sources, root);
            if let Some(left) = budget.get_mut(&key) {
                if *left > 0 {
                    *left -= 1;
                    accepted += 1;
                    continue;
                }
            }
        }
        kept.push(diag);
    }
    report.diagnostics = kept;
    let stale = entries
        .into_iter()
        // Builds drop an accepted idiom first, so its entry is not stale.
        .filter(|entry| !accepted_entry(entry))
        .filter_map(|entry| {
            let left = budget.get(&entry.key()).copied().unwrap_or(0);
            (left > 0).then_some((entry, left))
        })
        .collect();
    Some(Applied { accepted, stale })
}

/// Whether `entry` records a class builds accept silently.
fn accepted_entry(entry: &Entry) -> bool {
    entry.code == "W0006"
        || (entry.code == "W0008" && shiba_diag::ACCEPTED_IDIOMS.contains(&entry.idiom.as_str()))
}

const HEADER: &str = "# Warnings this package accepts: `code idiom path count`.\n\
     # `shibac check --update-lint` rewrites this file; a line that matches\n\
     # fewer sites than it records is reported as stale.\n";

type Key = (String, String, String);

/// The `#` lines above each entry in the current file, by key, and
/// those after the last entry; the generated header is not kept.
fn comments(root: &Path) -> (HashMap<Key, String>, String) {
    let mut notes: HashMap<Key, String> = HashMap::new();
    let Ok(text) = std::fs::read_to_string(root.join(FILE)) else {
        return (notes, String::new());
    };
    let mut pending = String::new();
    for line in text.strip_prefix(HEADER).unwrap_or(&text).lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            pending.push_str(line);
            pending.push('\n');
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if let [code, idiom, path, _] = parts[..] {
            let key = (code.to_string(), idiom.to_string(), path.to_string());
            notes
                .entry(key)
                .or_default()
                .push_str(&std::mem::take(&mut pending));
        }
    }
    (notes, pending)
}

/// Write `shiba.lint` from this run's warnings; return the entries written.
pub fn write(report: &Report, root: &Path) -> std::io::Result<usize> {
    let mut order: Vec<(String, String, String)> = Vec::new();
    let mut counts: HashMap<(String, String, String), usize> = HashMap::new();
    for diag in &report.diagnostics {
        if diag.severity != Severity::Warning || shiba_diag::is_accepted(diag) {
            continue;
        }
        let key = key(diag, &report.sources, root);
        let count = counts.entry(key.clone()).or_insert(0);
        if *count == 0 {
            order.push(key);
        }
        *count += 1;
    }
    let (mut notes, tail) = comments(root);
    let mut text = String::from(HEADER);
    for key in &order {
        let count = counts[key];
        if let Some(lines) = notes.remove(key) {
            text.push_str(&lines);
        }
        text.push_str(&format!("{} {} {} {}\n", key.0, key.1, key.2, count));
    }
    text.push_str(&tail);
    std::fs::write(root.join(FILE), text)?;
    Ok(order.len())
}

/// Say what the baseline did, in the report's stderr note.
pub fn note(report: &mut Report, applied: &Applied) {
    if applied.accepted > 0 {
        report.note.push_str(&format!(
            "{} warning(s) accepted by {FILE}\n",
            applied.accepted
        ));
    }
    for (entry, left) in &applied.stale {
        report.note.push_str(&format!(
            "{FILE}: {} {} {} records {} site(s) it no longer matches; \
             `shibac check --update-lint` rewrites it\n",
            entry.code, entry.idiom, entry.path, left
        ));
    }
}
