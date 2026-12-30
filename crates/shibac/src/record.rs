//! What an import noted, by file and line: `shibac import --notes` prints it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;
use shiba_driver::content_key;
use shiba_pkg::physical;
use shiba_rsimport::Imported;

use crate::commands::printable;
use crate::port::{self, slashed, Checked, Places};
use crate::report::Report;

pub const FILE: &str = "PORT-notes.json";

/// What every import writes.
const PORT: &str = "PORT.md";

const NONE: &str = r#"{"format":1,"texts":[],"files":{}}"#;

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    format: u32,
    texts: Vec<String>,
    /// By file, from the folder of the record.
    files: BTreeMap<String, Noted>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Noted {
    /// Of the text when the import ended.
    hash: String,
    /// A line, or 0, the number of a text, and the place in Rust where no line is known.
    notes: BTreeSet<(usize, usize, String)>,
}

fn hash(text: &[u8]) -> String {
    let key = content_key(text);
    key.0.iter().take(8).fold(String::new(), |mut all, byte| {
        let _ = write!(all, "{byte:02x}");
        all
    })
}

/// The record of the import in `dest`, as text, if it noted anything.
pub fn write(dest: &Path, imported: &Imported, checked: &[Checked]) -> Option<String> {
    let places = Places::new(dest, imported);
    let mut numbers: BTreeMap<String, usize> = BTreeMap::new();
    let mut files: BTreeMap<String, Noted> = BTreeMap::new();
    let mut add = |file: &Path, line: usize, text: &str, rust: String| {
        let next = numbers.len();
        let number = *numbers.entry(text.to_string()).or_insert(next);
        let notes = &mut files.entry(slashed(file)).or_default().notes;
        notes.insert((line, number, rust));
    };
    for found in &imported.findings {
        if let Some((source, line)) = places.line(found) {
            let rust = match line {
                None if found.line > 0 => format!("{}:{}", slashed(&found.file), found.line),
                _ => String::new(),
            };
            let line = line.filter(|_| found.line > 0 || found.at.is_some());
            add(&source.out, line.unwrap_or(0), &found.text, rust);
        }
    }
    for (file, line) in checked.iter().flat_map(|checked| &checked.defaulted) {
        add(file, *line, port::LITERAL, String::new());
    }
    if files.is_empty() {
        return None;
    }
    for (file, noted) in &mut files {
        noted.hash = hash(&fs::read(dest.join(file)).unwrap_or_default());
    }
    let mut texts = vec![String::new(); numbers.len()];
    for (text, at) in numbers {
        texts[at] = text;
    }
    let record = Record {
        format: 1,
        texts,
        files,
    };
    Some(serde_json::to_string(&record).expect("it is plain data"))
}

/// `shibac import --notes`: what the import noted of the file or folder `path`.
pub fn show(path: &Path) -> Report {
    let shown = printable(&path.display().to_string());
    let whole = match find(path) {
        Ok(whole) => whole,
        Err(why) => return Report::usage(format!("`{shown}`: {why}")),
    };
    let Some(root) =
        (whole.ancestors().skip(usize::from(!whole.is_dir()))).find(|dir| dir.join(PORT).is_file())
    else {
        return Report::usage(format!(
            "`{shown}` is in no project that `shibac import` wrote: no folder above it has a `{PORT}`"
        ));
    };
    let read = match fs::read_to_string(root.join(FILE)) {
        // There was nothing to write.
        Err(why) if why.kind() == ErrorKind::NotFound => Ok(NONE.to_string()),
        read => read.map_err(|why| why.to_string()),
    };
    let record = read.and_then(|text| {
        let record: Record = serde_json::from_str(&text).map_err(|why| why.to_string())?;
        let is_whole = |noted: &Noted| noted.notes.iter().all(|one| one.1 < record.texts.len());
        if record.format != 1 || !record.files.values().all(is_whole) {
            return Err("another version of shiba wrote it".to_string());
        }
        Ok(record)
    });
    let record = match record {
        Ok(record) => record,
        Err(why) => return Report::usage(format!("`{FILE}` of the import: {}", printable(&why))),
    };
    let below = whole.strip_prefix(root).unwrap_or(Path::new(""));
    let mut text = String::new();
    let mut data = Vec::new();
    for (file, noted) in &record.files {
        if !Path::new(file).starts_with(below) {
            continue;
        }
        let state = match fs::read(root.join(file)) {
            Ok(now) if hash(&now) == noted.hash => "same",
            Ok(_) => "changed",
            Err(_) => "gone",
        };
        let _ = write!(text, "{}", printable(file));
        let _ = match state {
            "same" => writeln!(text, ":"),
            "changed" => writeln!(
                text,
                ", which has changed since the import: the lines are those it had then:"
            ),
            _ => writeln!(text, ", which is not there any more:"),
        };
        // One line for each text, in the order of the first place.
        let mut order: Vec<usize> = Vec::new();
        let mut places: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        let mut last: BTreeMap<usize, &str> = BTreeMap::new();
        for (line, number, rust) in &noted.notes {
            if !order.contains(number) {
                order.push(*number);
            }
            let place = match (line, rust.as_str()) {
                (0, "") => "all".to_string(),
                // The Rust file once, then its lines.
                (0, rust) => match rust.rsplit_once(':') {
                    Some((from, line)) if last.insert(*number, from) == Some(from) => {
                        line.to_string()
                    }
                    _ => format!("Rust {}", printable(rust)),
                },
                (line, _) => line.to_string(),
            };
            places.entry(*number).or_default().push(place);
            data.push(json!({
                "file": file,
                "state": state,
                "line": (*line > 0).then_some(line),
                "rust": (!rust.is_empty()).then_some(rust),
                "text": record.texts[*number],
            }));
        }
        for number in order {
            let places = places[&number].join(", ");
            let _ = writeln!(text, "  {places}: {}", printable(&record.texts[number]));
        }
    }
    if text.is_empty() && !whole.exists() {
        return Report::usage(format!("`{shown}`: it is not there"));
    }
    if text.is_empty() {
        text = format!("the import noted nothing of `{shown}`\n");
    }
    let mut report = Report::new();
    report.text = Some(text);
    report.data = json!({"root": root.display().to_string(), "notes": data});
    report
}

/// The whole path of `path`, whose file may be gone.
fn find(path: &Path) -> Result<PathBuf, String> {
    if let Ok(whole) = physical(path) {
        return Ok(whole);
    }
    let whole = std::path::absolute(path).map_err(|why| why.to_string())?;
    if whole.components().any(|part| part == Component::ParentDir) {
        return Err("it is not there".to_string());
    }
    let mut dir = whole.as_path();
    while let Some(above) = dir.parent() {
        if let Ok(known) = physical(above) {
            return Ok(known.join(whole.strip_prefix(above).unwrap_or(Path::new(""))));
        }
        dir = above;
    }
    Err("it is not there".to_string())
}
