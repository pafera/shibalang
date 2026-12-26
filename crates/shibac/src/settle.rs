//! Which calls of an imported project reach an `async` function of it: the importer
//! guesses by name where it does not know a type, and the check of the new code knows.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use shiba_rsimport::{words as words_of, Finding, Imported, CERTAIN, UNSURE};

use crate::port::{Checked, Places};
use crate::report::Report;

/// What a call reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reached {
    /// An `async` function of the project.
    Waits,
    /// A function of `std`, which nobody awaits.
    Std,
    /// Another, which may give something that is awaited.
    Other,
}

type Lines = BTreeMap<usize, Vec<(String, Reached)>>;

/// By shiba file and line, the names there that some `async` function has.
pub type Calls = HashMap<PathBuf, Lines>;

/// A name as it is in Rust: a reserved word was given a `_`.
fn plain(name: &str) -> &str {
    name.trim_start_matches("r#").trim_end_matches('_')
}

/// The name a path ends in: `new` of `Vec::<u8>::new`.
fn last(path: &str) -> &str {
    let path = match path.split_once("::<") {
        Some((path, rest)) if !rest.contains(">::") => path,
        _ => path,
    };
    path.rsplit("::").next().unwrap_or(path).trim()
}

/// Whether `names` has `name`.
fn has(names: &BTreeSet<String>, name: &str) -> bool {
    names.contains(name) || names.iter().any(|one| plain(one) == plain(name))
}

/// What the check behind `report` knows of the calls in the files below `dest`.
pub fn calls(
    dest: &Path,
    std: Option<&Path>,
    imported: &Imported,
    report: &Report,
    into: &mut Calls,
) {
    let all: BTreeSet<&str> = (imported.asyncs.values().flatten())
        .map(|name| plain(name))
        .collect();
    let mut own: HashMap<u32, Option<PathBuf>> = HashMap::new();
    let mut file = |id: shiba_span::FileId| {
        let path = || report.sources.path(id).strip_prefix(dest).ok();
        (own.entry(id.0))
            .or_insert_with(|| path().map(Path::to_path_buf))
            .clone()
    };
    for (span, def) in &report.names {
        let whole = report.sources.snippet(*span);
        let name = last(whole);
        if !all.contains(plain(name)) {
            continue;
        }
        let Some(at) = file(span.file) else {
            continue;
        };
        // Its name there: an alias has another.
        let named = report.sources.snippet(*def);
        let reached = match file(def.file) {
            Some(path) if (imported.asyncs.get(&path)).is_some_and(|names| has(names, named)) => {
                Reached::Waits
            }
            None if std.is_some_and(|std| report.sources.path(def.file).starts_with(std)) => {
                Reached::Std
            }
            _ => Reached::Other,
        };
        // The line of the name: a path may be over several.
        let rows = whole
            .rfind(name)
            .map_or(0, |at| whole[..at].matches('\n').count());
        let line = report.sources.lookup(*span).line as usize + rows;
        let found = into.entry(at).or_default().entry(line).or_default();
        found.push((plain(name).to_string(), reached));
    }
}

/// The names of `wanted` that `line` calls, each time.
fn called(line: &str, wanted: &BTreeSet<&str>) -> Vec<String> {
    let line = line.split("//").next().unwrap_or(line);
    let is_name = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut found = Vec::new();
    let mut start = None;
    for (at, ch) in line.char_indices() {
        if is_name(ch) {
            start.get_or_insert(at);
            continue;
        }
        let Some(from) = start.take() else {
            continue;
        };
        let (name, rest) = (&line[from..at], &line[at..]);
        let is_call = rest.starts_with('(') || rest.starts_with("::<");
        if is_call && wanted.contains(plain(name)) && !line[..from].ends_with("fn ") {
            found.push(plain(name).to_string());
        }
    }
    found
}

/// Drop the findings of a call that is no `async` function's, and be sure of the others.
pub fn settle(dest: &Path, imported: &mut Imported, checked: &[Checked]) {
    let mut calls: HashMap<&Path, &Lines> = HashMap::new();
    for (path, lines) in checked.iter().flat_map(|checked| &checked.calls) {
        // A package that uses this one saw it without its test code.
        let known = calls.entry(path).or_insert(lines);
        if known.len() < lines.len() {
            *known = lines;
        }
    }
    let names: BTreeSet<&str> = (imported.asyncs.values().flatten())
        .map(|name| plain(name))
        .collect();
    let places = Places::new(dest, imported);
    let answers: Vec<Option<bool>> = (imported.findings.iter())
        .map(|found| {
            let is_ours = found.text == UNSURE || found.text == CERTAIN;
            is_ours.then(|| answer(&places, &calls, &names, found))?
        })
        .collect();
    drop(places);
    let mut answers = answers.into_iter();
    imported.findings.retain_mut(|found| {
        let answer = answers.next().flatten();
        if answer == Some(true) {
            found.text = CERTAIN.to_string();
        }
        answer != Some(false)
    });
}

/// Whether the call `found` is about is of an `async` function, if that is known.
fn answer(
    places: &Places<'_>,
    calls: &HashMap<&Path, &Lines>,
    names: &BTreeSet<&str>,
    found: &Finding,
) -> Option<bool> {
    let within = found.within.as_ref()?;
    let mut words = words_of(&within.code);
    words.remove("await");
    let wanted: BTreeSet<&str> = (words.iter())
        .map(|word| plain(word))
        .filter(|word| names.contains(word))
        .collect();
    let (source, line) = places.line(found)?;
    let known = calls.get(source.out.as_path())?;
    // Each call of the names in `lines`: `None` if one is not known.
    let all = |lines: &mut dyn Iterator<Item = (usize, &String)>| {
        let mut answers: Vec<(String, Reached)> = Vec::new();
        for (line, text) in lines {
            let mut there = known.get(&line).cloned().unwrap_or_default();
            for name in called(text, &wanted) {
                let at = there.iter().position(|(one, _)| *one == name)?;
                answers.push(there.remove(at));
            }
        }
        (!answers.is_empty()).then_some(answers)
    };
    let (function, first) = places.function(source, found)?;
    let numbered = || (first + 1..).zip(function);
    // Wherever the line is.
    if all(&mut numbered()).is_some_and(|all| no_early(&all, &within.awaited)) {
        return Some(false);
    }
    let line = line?;
    let (_, text) = numbered().find(|(at, _)| *at == line)?;
    if !words_of(text).is_superset(&words) {
        return None;
    }
    let there = all(&mut numbered().filter(|(at, _)| *at == line))?;
    let awaited = shiba_rsimport::awaited(&within.code);
    if no_early(&there, &awaited) {
        return Some(false);
    }
    let waits = there.iter().all(|(_, reached)| *reached == Reached::Waits);
    (waits && awaited.is_empty()).then_some(true)
}

/// Whether each `async` function in `calls` is surely awaited: `awaited` has as many
/// calls of the name as may be.
fn no_early(calls: &[(String, Reached)], awaited: &[String]) -> bool {
    let waiting = calls
        .iter()
        .filter(|(_, reached)| *reached == Reached::Waits);
    waiting.map(|(name, _)| name).all(|name| {
        let may = |one: &&(String, Reached)| one.0 == *name && one.1 != Reached::Std;
        let waited = awaited.iter().filter(|one| plain(one) == name);
        waited.count() >= calls.iter().filter(may).count()
    })
}

#[cfg(test)]
mod tests {
    use super::{called, last, no_early, BTreeSet, Reached};

    #[test]
    fn names_of_calls() {
        assert_eq!(last("Vec::<u8>::new"), "new");
        assert_eq!(last("load::<Vec<u8>>"), "load");
        assert_eq!(last("len"), "len");
        let wanted = BTreeSet::from(["get", "match"]);
        let line = "fn get() { a.get(1) + b.get + x.r#match::<T>(2) } // get(3)";
        assert_eq!(called(line, &wanted), ["get", "match"]);
        let calls = [("get", Reached::Waits), ("get", Reached::Std)];
        let calls = calls.map(|(name, reached)| (name.to_string(), reached));
        let get = "get".to_string();
        assert!(no_early(&calls, std::slice::from_ref(&get)));
        assert!(!no_early(&calls, &[]));
        // Of the two, only one is awaited, and it may be the other.
        let more = [calls[0].clone(), (get.clone(), Reached::Other)];
        assert!(!no_early(&more, &[get]));
    }
}
