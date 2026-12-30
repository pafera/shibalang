//! Which calls of an imported project reach an `async` function of it: the importer
//! guesses by name where it does not know a type, and the check of the new code knows.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use shiba_rsimport::{
    code_only, words as words_of, Finding, Imported, Kind, APART, CERTAIN, UNSURE,
};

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

type Lines = BTreeMap<usize, BTreeMap<usize, (String, Reached)>>;

/// By shiba file, line and column, the calls there of a name that some `async` function has.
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
        let from = whole.rfind(name).unwrap_or(0);
        // Else a variable or a function given as a value.
        let rest = &report.sources.text(span.file)[span.hi as usize..];
        if !is_call(&whole[from + name.len()..]) && !is_call(rest) {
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
        // The place of the name: a path may be over several lines.
        let start = report.sources.lookup(*span);
        let before = &whole[..from];
        let line = start.line as usize + before.matches('\n').count();
        let column = match before.rsplit_once('\n') {
            Some((_, before)) => before.chars().count() + 1,
            None => start.col as usize + before.chars().count(),
        };
        let found = into.entry(at).or_default().entry(line).or_default();
        let known = found
            .entry(column)
            .or_insert_with(|| (plain(name).to_string(), reached));
        // Another program's may be another function.
        if known.1 != reached {
            known.1 = match reached {
                Reached::Waits => reached,
                _ if known.1 == Reached::Waits => known.1,
                _ => Reached::Other,
            };
        }
    }
}

/// By shiba file and line, the calls of `into_inner` there: whether each is of a lock.
pub type Inner = BTreeMap<(PathBuf, usize), BTreeMap<usize, bool>>;

/// What the check behind `report` knows of numbers without a type and of `into_inner`.
pub fn values(dest: &Path, std: Option<&Path>, report: &Report, into: &mut Checked) {
    let place = |span: &shiba_span::Span| {
        let path = report.sources.path(span.file).strip_prefix(dest).ok()?;
        let at = report.sources.lookup(*span);
        Some((path.to_path_buf(), at.line as usize, at.col as usize))
    };
    for (file, line, _) in report.defaulted.iter().filter_map(place) {
        into.defaulted.insert((file, line));
    }
    for (span, def) in &report.names {
        if report.sources.snippet(*span) != "into_inner" {
            continue;
        }
        let Some((file, line, col)) = place(span) else {
            continue;
        };
        // A lock's `impl` has both; that of a `PoisonError` or a cell does not.
        let text = report.sources.text(def.file);
        let (before, after) = text.split_at(def.lo as usize);
        let start = before.rfind("\nimpl").unwrap_or(0);
        let end = after
            .find("\nimpl")
            .map_or(text.len(), |at| before.len() + at);
        let is_std = std.is_some_and(|std| report.sources.path(def.file).starts_with(std));
        let is_lock = is_std && text[start..end].contains("fn into_inner_result(");
        *(into.inner.entry((file, line)).or_default())
            .entry(col)
            .or_default() |= is_lock;
    }
}

/// Answer the findings on `into_inner` by what the check knows of it: write
/// `into_inner_result` for a lock's, and say nothing of another's. Whether a file changed.
pub fn unlock(dest: &Path, imported: &mut Imported, checked: &[Checked]) -> bool {
    let mut inner = Inner::new();
    for (place, calls) in checked.iter().flat_map(|checked| &checked.inner) {
        for (col, is_lock) in calls {
            *(inner.entry(place.clone()).or_default())
                .entry(*col)
                .or_default() |= is_lock;
        }
    }
    let places = Places::new(dest, imported);
    // By function: how many findings it has, and each call there with what is known of it.
    type Call = (usize, usize, Option<bool>);
    let mut functions: BTreeMap<(PathBuf, usize), (usize, Vec<Call>)> = BTreeMap::new();
    let within: Vec<Option<(PathBuf, usize)>> = (imported.findings.iter())
        .map(|found| {
            let (source, _) = (found.text == APART).then(|| places.line(found))??;
            let (lines, first) = places.function(source, found)?;
            let key = (source.out.clone(), first);
            let (findings, calls) = functions.entry(key.clone()).or_default();
            *findings += 1;
            if *findings == 1 {
                let code = code_only(&lines.join("\n"));
                for (line, text) in (first + 1..).zip(code.split('\n')) {
                    let there = inner.get(&(source.out.clone(), line));
                    for (col, _) in called(text, &BTreeSet::from(["into_inner"])) {
                        let known = there.and_then(|there| there.get(&col).copied());
                        calls.push((line, col, known));
                    }
                }
            }
            Some(key)
        })
        .collect();
    drop(places);
    let mut locks = BTreeSet::new();
    // Every call is known, and is none of a lock or one that a finding is about: a lock's
    // `into_inner` that a rule wrote is right as it is.
    functions.retain(|(file, _), (findings, calls)| {
        let is_lock = |call: &&Call| call.2 == Some(true);
        let all = !calls.is_empty() && calls.iter().all(|call| call.2.is_some());
        if !all || calls.iter().any(|call| is_lock(&call)) && calls.len() != *findings {
            return false;
        }
        let own = calls.iter().filter(is_lock);
        locks.extend(own.map(|(line, col, _)| (file.clone(), *line, *col)));
        true
    });
    let answers: Vec<bool> = (within.iter())
        .map(|key| (key.as_ref()).is_some_and(|key| functions.contains_key(key)))
        .collect();
    let mut answers = answers.into_iter();
    let mut kept = std::mem::take(&mut imported.findings);
    let mut changed = false;
    let mut failed = false;
    // From the end, so that the columns stay right.
    for (file, line, col) in locks.iter().rev() {
        let path = dest.join(file);
        let done = std::fs::read_to_string(&path).ok().and_then(|text| {
            let start: usize = (text.split_inclusive('\n').take(line - 1).map(str::len)).sum();
            let own = text[start..].char_indices().nth(col - 1)?.0;
            let end = start + own + "into_inner".len();
            let is_it = text.get(start + own..end) == Some("into_inner");
            is_it.then(|| format!("{}_result{}", &text[..end], &text[end..]))
        });
        if done.is_some_and(|text| std::fs::write(&path, text).is_ok()) {
            changed = true;
        } else {
            failed = true;
        }
    }
    kept.retain(|_| !answers.next().unwrap_or(false) || failed);
    imported.findings = kept;
    changed
}

/// A `.wait_task()` after a call of a shiba package's function that gives a plain value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Done {
    file: PathBuf,
    /// The bytes from the call's end to the wait's.
    from: usize,
    to: usize,
    name: String,
    gives: String,
}

const WAIT: &str = "wait_task";

/// What the check behind `report` refuses to wait for, where a function of a package in
/// `there` gave it. Shiba has no `async`, so that function is done when it returns.
pub fn done(dest: &Path, there: &[PathBuf], report: &Report, into: &mut BTreeSet<Done>) {
    let is_there = |def: shiba_span::Span| {
        let path = report.sources.path(def.file);
        there.iter().any(|dir| path.starts_with(dir))
    };
    let refused = (report.diagnostics.iter())
        .filter(|diag| diag.code == shiba_diag::codes::E0715)
        .filter_map(|diag| Some((diag.spans.first()?.0, diag.message.as_str())));
    for (span, message) in refused {
        let gives = (message.strip_prefix("no method `wait_task` applies to `"))
            .and_then(|rest| rest.strip_suffix('`'));
        let (Some(gives), WAIT) = (gives, report.sources.snippet(span)) else {
            continue;
        };
        // Work that is still to run, or a handle of it: then the wait is not to be dropped.
        let words = words_of(gives);
        let late = [
            "fn",
            "dyn",
            "impl",
            "closure",
            "JoinHandle",
            "Receiver",
            "Task",
            "Notified",
        ];
        if late.iter().any(|word| words.contains(*word)) {
            continue;
        }
        let Ok(file) = report.sources.path(span.file).strip_prefix(dest) else {
            continue;
        };
        let text = report.sources.text(span.file);
        let (lo, hi) = (span.lo as usize, span.hi as usize);
        let Some(call) = text[..lo].trim_end().strip_suffix('.').map(str::trim_end) else {
            continue;
        };
        if !text[hi..].starts_with("()") {
            continue;
        }
        // The function whose arguments end there.
        let called = report.names.iter().find(|(name, def)| {
            name.file == span.file
                && name.hi as usize <= call.len()
                && is_arguments(&call[name.hi as usize..])
                && is_there(*def)
        });
        if let Some((name, _)) = called {
            into.insert(Done {
                file: file.to_path_buf(),
                from: call.len(),
                to: hi + 2,
                name: last(report.sources.snippet(*name)).to_string(),
                gives: gives.to_string(),
            });
        }
    }
}

/// Whether `text` is the arguments of one call and nothing else.
fn is_arguments(text: &str) -> bool {
    if !text.starts_with('(') || !text.ends_with(')') {
        return false;
    }
    let code = code_only(text);
    let mut depth = 0;
    let closed = code.char_indices().find(|(_, ch)| {
        depth += i32::from(*ch == '(') - i32::from(*ch == ')');
        depth == 0
    });
    closed.is_some_and(|(at, _)| at + 1 == code.len())
}

/// Drop the waits that `done` found, each with a finding. Whether a file changed.
pub fn unwait(dest: &Path, imported: &mut Imported, checked: &[Checked]) -> bool {
    let all: BTreeSet<&Done> = checked.iter().flat_map(|checked| &checked.done).collect();
    let mut changed = false;
    // From the end, so that the places stay right.
    for one in all.into_iter().rev() {
        let path = dest.join(&one.file);
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let is_it = (text.get(one.from..one.to)).is_some_and(|wait| {
            wait.trim_start().starts_with('.') && wait.ends_with("wait_task()")
        });
        if !is_it || std::fs::write(&path, [&text[..one.from], &text[one.to..]].concat()).is_err() {
            continue;
        }
        changed = true;
        let mut sources = imported
            .packages
            .iter()
            .flat_map(|package| &package.sources);
        let rust = sources.find(|source| source.out == one.file);
        imported.findings.push(Finding {
            kind: Kind::Check,
            file: rust.map_or_else(|| one.file.clone(), |source| source.rust.clone()),
            line: 0,
            text: format!(
                "`{}` of a shiba package gives `{}` when it returns, so its `.await` was dropped: \
                 a `select!`, `timeout` or `abort` around the call cannot stop it",
                one.name, one.gives
            ),
            within: None,
        });
    }
    changed
}

/// Whether `rest`, which follows a name, makes it a call.
fn is_call(rest: &str) -> bool {
    let rest = rest.trim_start();
    rest.starts_with('(') || rest.starts_with("::<")
}

/// The columns and names of `wanted` that `line`, without its comments, calls.
fn called(line: &str, wanted: &BTreeSet<&str>) -> Vec<(usize, String)> {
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
        let before = line[..from].trim_end_matches("r#");
        if is_call(rest) && wanted.contains(plain(name)) && !before.ends_with("fn ") {
            found.push((before.chars().count() + 1, plain(name).to_string()));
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
    let mut words = words_of(&code_only(&within.code));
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
            for (column, name) in called(text, &wanted) {
                answers.push(there.remove(&column).filter(|(one, _)| *one == name)?);
            }
            // Of a macro, say.
            if (there.values()).any(|(name, _)| wanted.contains(name.as_str())) {
                return None;
            }
        }
        (!answers.is_empty()).then_some(answers)
    };
    let (function, first) = places.function(source, found)?;
    let code = code_only(&function.join("\n"));
    let function: Vec<String> = code.split('\n').map(str::to_string).collect();
    let numbered = || (first + 1..).zip(&function);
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
        let line = shiba_rsimport::code_only(line);
        let found = [(14, "get"), (33, "match")].map(|(at, name)| (at, name.to_string()));
        assert_eq!(called(&line, &wanted), found);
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
