//! The edits that follow from what a check of the imported code knows. All of one round are made
//! together, each from the places of that check, and then what they reach is checked once.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};

use shiba_diag::codes;
use shiba_rsimport::benches::left_behind;
use shiba_rsimport::{copied, visible, Finding, Imported, Kind, Package, Source};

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

/// By the file of each bench of `package` that is there, the files that it reaches and no other
/// code but benches does.
fn bench_files(
    dest: &Path,
    benches: &BTreeSet<PathBuf>,
    package: &Package,
) -> BTreeMap<PathBuf, BTreeSet<PathBuf>> {
    let sources = &package.sources;
    let of_bench: BTreeSet<&PathBuf> = (sources.iter())
        .filter(|source| benches.contains(&source.root))
        .map(|source| &source.out)
        .collect();
    let stem = |file: &Path| {
        // `common/mod.shiba` is `common`.
        let place = file.with_extension("");
        let place = if place.ends_with("mod") {
            place.parent()
        } else {
            Some(&*place)
        };
        let name = place.and_then(Path::file_name).unwrap_or_default();
        name.to_string_lossy().into_owned()
    };
    // The files are only test code, so few others name one: by a path or by its module's name.
    let names = |text: &str, file: &Path| {
        let stem = stem(file);
        let mut words = text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'));
        words.any(|word| word == stem)
    };
    let mut edges: BTreeMap<&PathBuf, BTreeSet<&PathBuf>> = BTreeMap::new();
    for source in sources {
        let text = std::fs::read_to_string(dest.join(&source.out)).unwrap_or_default();
        let inside = source.out.with_extension("");
        let near = of_bench.iter().filter(|file| {
            **file != &source.out
                && (source.uses.contains(**file) || file.starts_with(&inside) || names(&text, file))
        });
        edges.entry(&source.out).or_default().extend(near);
    }
    let reached = |from: Vec<&PathBuf>| {
        let mut all: BTreeSet<PathBuf> = BTreeSet::new();
        let mut open = from;
        while let Some(file) = open.pop() {
            if all.insert(file.clone()) {
                open.extend(edges.get(file).into_iter().flatten());
            }
        }
        all
    };
    let others = sources.iter().map(|source| &source.out);
    let others = reached(others.filter(|out| !of_bench.contains(out)).collect());
    (sources.iter())
        .filter(|source| benches.contains(&source.rust) && source.rust == source.root)
        .map(|source| {
            let mut own = reached(vec![&source.out]);
            own.retain(|file| !others.contains(file));
            (source.rust.clone(), own)
        })
        .collect()
}

/// Take back the benches that have an error in shiba, which `shibac test` would stop at too. The
/// shiba files that are gone.
fn leave_benches(
    dest: &Path,
    imported: &mut Imported,
    state: &mut [Checked],
) -> io::Result<BTreeSet<PathBuf>> {
    let mut gone = BTreeSet::new();
    let mut rust = BTreeSet::new();
    let mut left = Vec::new();
    for (package, checked) in imported.packages.iter_mut().zip(state) {
        if checked.errors.is_empty() {
            continue;
        }
        let (mut bad, mut good) = (BTreeSet::new(), BTreeSet::new());
        for (bench, files) in bench_files(dest, &imported.benches, package) {
            let mut errors = checked.errors.iter();
            if let Some(error) = errors.find(|error| files.contains(&error.file)) {
                let why = format!("in shiba, {}", visible(&error.message));
                left.push((bench, why));
                bad.extend(files);
            } else {
                good.extend(files);
            }
        }
        let files: BTreeSet<PathBuf> = bad.difference(&good).cloned().collect();
        for file in &files {
            let path = dest.join(file);
            let lines = std::fs::read_to_string(&path)?.lines().count();
            package.lines = package.lines.saturating_sub(lines);
            package.files = package.files.saturating_sub(1);
            std::fs::remove_file(&path)?;
        }
        for file in &files {
            // Only if nothing else is in them.
            let _ = std::fs::remove_dir(dest.join(file).with_extension(""));
            let _ = std::fs::remove_dir(dest.join(file).parent().unwrap_or(dest));
        }
        let is_gone = |source: &Source| files.contains(&source.out);
        let sources = package.sources.iter().filter(|source| is_gone(source));
        rust.extend(sources.map(|source| source.rust.clone()));
        package.sources.retain(|source| !is_gone(source));
        checked.errors.retain(|error| !files.contains(&error.file));
        gone.extend(files);
    }
    // One file may be in several places.
    let mut times: BTreeMap<&PathBuf, usize> = BTreeMap::new();
    for source in imported.packages.iter().flat_map(|one| &one.sources) {
        *times.entry(&source.rust).or_default() += 1;
    }
    for found in &mut imported.findings {
        if rust.contains(&found.file) && found.text.starts_with("is a module of ") {
            let times = times.get(&found.file).copied().unwrap_or_default();
            found.text = match times {
                0 | 1 => String::new(),
                _ => copied(times),
            };
        }
    }
    rust.retain(|file| !times.contains_key(file));
    imported.findings.retain(|found| !found.text.is_empty());
    imported.files.retain(|file| !gone.contains(&file.path));
    imported.asyncs.retain(|file, _| !gone.contains(file));
    (imported.findings).retain(|found| !rust.contains(&found.file));
    for (bench, why) in left {
        imported.findings.push(Finding {
            kind: Kind::NotConverted,
            file: bench,
            line: 0,
            text: left_behind(&why),
            within: None,
        });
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
