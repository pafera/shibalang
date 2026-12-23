//! `shibac target add <triple>`: a cross target's runtime archive (SPEC §11.5).

use std::path::Path;
use std::str::FromStr;

use serde_json::json;
use target_lexicon::Triple;

use crate::report::Report;

/// One line of `~/.shiba/targets.toml`.
struct Entry {
    triple: String,
    cc: String,
    archive: String,
}

/// `shibac target add <triple>`.
pub fn add(text: &str) -> Report {
    let triple = match Triple::from_str(text) {
        Ok(triple) => triple,
        Err(why) => return Report::usage(format!("`{text}` is not a target triple: {why}")),
    };
    let installed = match shiba_link::install_target(&triple) {
        Ok(installed) => installed,
        Err(why) => return Report::usage(why),
    };
    let archive = installed.archive.display().to_string();
    let manifest = shiba_link::targets_manifest();
    if let Err(why) = record(
        &manifest,
        Entry {
            triple: triple.to_string(),
            cc: installed.cc.clone(),
            archive: archive.clone(),
        },
    ) {
        return Report::internal(why);
    }
    let mut report = Report::new();
    report.text = Some(format!(
        "installed `{triple}`\n  cc: {}\n  runtime: {archive}\n",
        installed.cc
    ));
    report.artifacts = vec![archive.clone(), manifest.display().to_string()];
    report.data = json!({
        "triple": triple.to_string(),
        "cc": installed.cc,
        "archive": archive,
    });
    report
}

/// Write `entry` into `path`, replacing the one the same triple left before.
fn record(path: &Path, entry: Entry) -> Result<(), String> {
    let before = std::fs::read_to_string(path).unwrap_or_default();
    let mut entries: Vec<Entry> = parse(&before)
        .into_iter()
        .filter(|old| old.triple != entry.triple)
        .collect();
    entries.push(entry);
    entries.sort_by(|a, b| a.triple.cmp(&b.triple));
    let mut text = String::from(
        "# Targets `shibac target add` installed, newest last per triple.\n\
         # Written by the compiler; `--target <triple>` links with `archive`.\n",
    );
    for entry in &entries {
        text.push_str(&format!(
            "\n[[target]]\ntriple = \"{}\"\ncc = \"{}\"\narchive = \"{}\"\n",
            entry.triple, entry.cc, entry.archive
        ));
    }
    std::fs::write(path, text).map_err(|why| format!("{}: {why}", path.display()))
}

/// The entries a `targets.toml` holds; a line it cannot read is dropped.
fn parse(text: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut current = Entry {
        triple: String::new(),
        cc: String::new(),
        archive: String::new(),
    };
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            if !current.triple.is_empty() {
                entries.push(current);
            }
            current = Entry {
                triple: String::new(),
                cc: String::new(),
                archive: String::new(),
            };
            continue;
        }
        if let Some(value) = value_of(line, "triple") {
            current.triple = value;
        } else if let Some(value) = value_of(line, "cc") {
            current.cc = value;
        } else if let Some(value) = value_of(line, "archive") {
            current.archive = value;
        }
    }
    if !current.triple.is_empty() {
        entries.push(current);
    }
    entries
}

/// The value of a `key = "value"` line.
fn value_of(line: &str, key: &str) -> Option<String> {
    let rest = line.strip_prefix(key)?.strip_prefix('=')?.trim();
    Some(rest.trim_matches('"').to_string())
}
