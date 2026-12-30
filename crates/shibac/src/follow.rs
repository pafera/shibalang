//! The edits that follow from what a check of the imported code knows. All of one round are made
//! together, each from the places of that check, and then what they reach is checked once.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};

use shiba_diag::codes;
use shiba_rsimport::benches::left_behind;
use shiba_rsimport::{visible, Finding, Imported, Kind};

use crate::cli::Globals;
use crate::port::{self, Checked, Needs, Problem};
use crate::report::Report;
use crate::{integers, settle};

/// Bytes of a new file to write anew.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edit {
    pub file: PathBuf,
    pub from: usize,
    pub to: usize,
    pub text: String,
    /// Taken back if the code has more errors with it.
    pub trial: bool,
}

/// By file, the hash of the text that a check read: `None` if two checks read different ones.
pub type Read = HashMap<PathBuf, Option<u64>>;

fn hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Note the texts below `dest` that `report` is about.
pub fn read(dest: &Path, report: &Report, into: &mut Read) {
    for file in report.sources.files() {
        if let Ok(path) = file.path.strip_prefix(dest) {
            let new = Some(hash(&file.text));
            let known = into.entry(path.to_path_buf()).or_insert(new);
            if *known != new {
                *known = None;
            }
        }
    }
}

/// Forget the places in files that are not as the check read them.
fn forget_moved(dest: &Path, state: &mut [Checked]) {
    let mut now: HashMap<PathBuf, Option<u64>> = HashMap::new();
    for checked in state {
        let mut same = |file: &PathBuf| {
            let now = now.entry(file.clone()).or_insert_with(|| {
                let text = std::fs::read_to_string(dest.join(file)).ok()?;
                Some(hash(&text))
            });
            now.is_some() && checked.read.get(file) == Some(&*now)
        };
        checked.calls.retain(|file, _| same(file));
        checked.integers.retain(|file, _| same(file));
        checked.inner.retain(|(file, _), _| same(file));
    }
}

/// `text` with `edits`, which are of it and in order.
fn edited<'a>(text: &str, edits: impl DoubleEndedIterator<Item = &'a Edit>) -> String {
    let mut text = text.to_string();
    // From the end, so that the places stay right.
    for edit in edits.rev() {
        text.replace_range(edit.from..edit.to, &edit.text);
    }
    text
}

/// What the files of a round were before, and its edits.
type Made = BTreeMap<PathBuf, (String, BTreeSet<Edit>)>;

fn make(dest: &Path, edits: Vec<Edit>) -> io::Result<Made> {
    let mut made = Made::new();
    for edit in edits {
        if !made.contains_key(&edit.file) {
            let text = std::fs::read_to_string(dest.join(&edit.file))?;
            made.insert(edit.file.clone(), (text, BTreeSet::new()));
        }
        if let Some((_, all)) = made.get_mut(&edit.file) {
            all.insert(edit);
        }
    }
    for (file, (text, edits)) in &made {
        std::fs::write(dest.join(file), edited(text, edits.iter()))?;
    }
    Ok(made)
}

/// Whether `new` has an error that `old` did not.
fn is_worse(old: &Checked, new: &Checked) -> bool {
    let key = |error: &Problem| {
        (
            error.file.clone(),
            error.line,
            error.code.clone(),
            error.message.clone(),
        )
    };
    let known: BTreeSet<_> = old.errors.iter().map(key).collect();
    // No type is larger with an `i32`, and only a whole check looks for these.
    let sizes = [codes::E1021.to_string(), codes::E0729.to_string()];
    let mut errors = new.errors.iter();
    new.failed.is_some() && old.failed.is_none()
        || errors.any(|error| !sizes.contains(&error.code) && !known.contains(&key(error)))
}

/// `shibac fix` the packages, if asked for, check them, and make what follows from that.
/// What the last check of each says.
pub fn check(
    dest: &Path,
    private: &Path,
    imported: &mut Imported,
    globals: &Globals,
    fix: bool,
) -> io::Result<Vec<Checked>> {
    /// Without one edit the type for the next is known.
    const ROUNDS: usize = 6;
    let every: BTreeSet<usize> = (0..imported.packages.len()).collect();
    let needs = Needs::new(dest, imported);
    let mut state = vec![Checked::default(); every.len()];
    let mut fixes = vec![0; every.len()];
    let mut refix = if fix { every.clone() } else { BTreeSet::new() };
    let mut open = every;
    // Files with types already.
    let mut typed: BTreeSet<PathBuf> = BTreeSet::new();
    let mut again = false;
    for round in 0..=ROUNDS {
        if !refix.is_empty() {
            for (at, new) in port::fix(dest, private, imported, globals, &refix, &needs, again) {
                fixes[at] += new.fixes;
                state[at] = new;
            }
            refix.clear();
        }
        let mut made = Made::new();
        if round < ROUNDS {
            forget_moved(dest, &mut state);
            let mut edits = settle::unlock(dest, imported, &state);
            if fix && !edits.is_empty() {
                // Code that had an error for it was not rewritten.
                let files = make(dest, edits)?.into_keys().collect();
                refix = needs.owners(&files);
                open.extend(needs.reached(&files));
                again = true;
                continue;
            }
            // A new error is one of these edits' only if all before are known.
            let is_known = |file: &PathBuf| {
                let reached = needs.reached(&BTreeSet::from([file.clone()]));
                reached.iter().all(|at| state[*at].whole)
            };
            edits.extend(
                integers::edits(dest, &state)
                    .into_iter()
                    .filter(|edit| !typed.contains(&edit.file) && is_known(&edit.file)),
            );
            made = make(dest, edits)?;
        }
        open.extend(needs.reached(&made.keys().cloned().collect()));
        if open.is_empty() {
            break;
        }
        let new = port::check(dest, private, imported, globals, &open, again);
        again = true;
        let worse: BTreeSet<usize> = (new.iter())
            .filter(|(at, new)| is_worse(&state[**at], new))
            .map(|(at, _)| *at)
            .collect();
        for (at, new) in new {
            state[at] = new;
        }
        open.clear();
        // Take the types back that a package with a new error sees.
        for (file, (text, edits)) in &made {
            let tried = edits.iter().any(|edit| edit.trial);
            if tried {
                typed.insert(file.clone());
            }
            let files = BTreeSet::from([file.clone()]);
            let reached = needs.reached(&files);
            if tried && !reached.is_disjoint(&worse) {
                let sure = edits.iter().filter(|edit| !edit.trial);
                std::fs::write(dest.join(file), edited(text, sure))?;
                open.extend(reached);
            }
        }
        if open.is_empty() {
            let gone = leave_benches(dest, imported, &mut state)?;
            if !gone.is_empty() {
                open = needs.owners(&gone);
            }
        }
    }
    for (checked, fixes) in state.iter_mut().zip(fixes) {
        checked.fixes = fixes;
    }
    Ok(state)
}

/// Take back the benches that have an error in shiba, which `shibac test` would stop at too. The
/// shiba files that are gone.
fn leave_benches(
    dest: &Path,
    imported: &mut Imported,
    state: &mut [Checked],
) -> io::Result<BTreeSet<PathBuf>> {
    let mut gone = BTreeSet::new();
    for bench in imported.benches.clone() {
        for (package, checked) in imported.packages.iter_mut().zip(&mut *state) {
            let (own, others): (Vec<_>, Vec<_>) =
                (package.sources.iter()).partition(|source| source.root == bench);
            let mut files: BTreeSet<PathBuf> =
                own.iter().map(|source| source.out.clone()).collect();
            for other in others {
                files.remove(&other.out);
            }
            let mut errors = checked.errors.iter();
            let Some(error) = errors.find(|error| files.contains(&error.file)) else {
                continue;
            };
            let why = format!("in shiba, {}", visible(&error.message));
            let rust: BTreeSet<PathBuf> = own.iter().map(|source| source.rust.clone()).collect();
            package.sources.retain(|source| source.root != bench);
            for file in &files {
                let path = dest.join(file);
                let lines = std::fs::read_to_string(&path)?.lines().count();
                package.lines = package.lines.saturating_sub(lines);
                package.files = package.files.saturating_sub(1);
                std::fs::remove_file(&path)?;
                // Only if nothing else is in it.
                let _ = std::fs::remove_dir(path.with_extension(""));
            }
            imported.files.retain(|file| !files.contains(&file.path));
            imported.asyncs.retain(|file, _| !files.contains(file));
            checked.errors.retain(|error| !files.contains(&error.file));
            imported
                .findings
                .retain(|found| !rust.contains(&found.file));
            imported.findings.push(Finding {
                kind: Kind::NotConverted,
                file: bench.clone(),
                line: 0,
                text: left_behind(&why),
                within: None,
            });
            imported.benches.remove(&bench);
            gone.extend(files);
        }
    }
    Ok(gone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_of_one_check_are_made_together() {
        let edit = |at: usize, text: &str, trial| Edit {
            file: PathBuf::from("a"),
            from: at,
            to: at,
            text: text.to_string(),
            trial,
        };
        let edits = BTreeSet::from([edit(13, "_result", false), edit(1, "i32", true)]);
        let text = "1; into_inner(); 2";
        assert_eq!(edited(text, edits.iter()), "1i32; into_inner_result(); 2");
        // Only what may be wrong is taken back.
        let sure = edits.iter().filter(|edit| !edit.trial);
        assert_eq!(edited(text, sure), "1; into_inner_result(); 2");
    }

    #[test]
    fn a_new_error_is_told_from_an_old_one() {
        let with = |all: &[(&str, &str)]| Checked {
            errors: (all.iter())
                .map(|(code, message)| Problem::new(code, message))
                .collect(),
            ..Checked::default()
        };
        let old = with(&[("E0715", "a"), ("E0715", "b")]);
        assert!(!is_worse(&old, &with(&[("E0715", "b")])));
        assert!(is_worse(&old, &with(&[("E0715", "c")])));
        assert!(!is_worse(&old, &with(&[("E1021", "too big")])));
        let failed = Checked {
            failed: Some("it crashed".to_string()),
            ..Checked::default()
        };
        assert!(is_worse(&old, &failed) && !is_worse(&failed, &failed));
    }
}
