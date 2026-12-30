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
use crate::waits::Gone;
use crate::{integers, settle, waits};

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
        checked.waits.retain(|(file, _), _| same(file));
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
    // Two in one line may say the same where no code may be quoted.
    let mut known: HashMap<_, usize> = HashMap::new();
    for error in &old.errors {
        *known.entry(key(error)).or_default() += 1;
    }
    let mut is_known = |error: &Problem| {
        let left = known.get_mut(&key(error)).filter(|left| **left > 0);
        left.map(|left| *left -= 1).is_some()
    };
    // No type is larger with an `i32`, and only a whole check looks for these.
    let sizes = [codes::E1021.to_string(), codes::E0729.to_string()];
    let mut errors = new.errors.iter();
    new.failed.is_some() && old.failed.is_none()
        || errors.any(|error| !sizes.contains(&error.code) && !is_known(error))
}

/// Drop the waits after calls of shiba packages that were there before: code with an error for one
/// is not rewritten by `shibac fix`. These rounds leave the tests out.
fn settle_waits(
    dest: &Path,
    private: &Path,
    imported: &Imported,
    globals: &Globals,
    needs: &Needs,
    gone: &mut Gone,
) -> io::Result<()> {
    let mut state = vec![Checked::default(); imported.packages.len()];
    let mut only: BTreeSet<usize> = (0..state.len()).collect();
    // A third layer of waits is rare: the rounds with `shibac fix` find it.
    for again in [false, true] {
        for (at, new) in port::check(dest, private, imported, globals, &only, again, false) {
            state[at] = new;
        }
        let edits = waits::edits(dest, &state, imported.made, gone);
        let files: BTreeSet<PathBuf> = make(dest, edits)?.into_keys().collect();
        if files.is_empty() {
            break;
        }
        // Those that only use such a package have to be seen again if their errors may be of it.
        let own = needs.owners(&files);
        only = needs.reached(&files);
        only.retain(|at| {
            let one = &state[*at];
            own.contains(at)
                || !one.errors.is_empty()
                || one.failed.is_some()
                || one.programs.iter().any(|(_, count)| count.is_err())
                || one.waits.keys().any(|(file, _)| files.contains(file))
        });
    }
    Ok(())
}

/// `shibac fix` the packages, if asked for, check them, and make what follows from that.
/// What the last check of each says, and what is told of waits that are gone.
pub fn check(
    dest: &Path,
    private: &Path,
    imported: &mut Imported,
    globals: &Globals,
    fix: bool,
) -> io::Result<(Vec<Checked>, Gone)> {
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
    let mut gone = Gone::new();
    let mut again = !imported.there.is_empty();
    if again {
        settle_waits(dest, private, imported, globals, &needs, &mut gone)?;
    }
    // A round that only drops waits does not count, as long as there may be a wait for each.
    let sources = imported.packages.iter().flat_map(|one| &one.sources);
    let waits = sources.map(|source| {
        let text = std::fs::read_to_string(dest.join(&source.out)).unwrap_or_default();
        text.matches(waits::WAIT).count()
    });
    let mut waits: usize = waits.sum();
    let mut round = 0;
    while round <= ROUNDS {
        let is_last = round == ROUNDS;
        round += 1;
        if !refix.is_empty() {
            for (at, new) in port::fix(dest, private, imported, globals, &refix, &needs, again) {
                fixes[at] += new.fixes;
                state[at] = new;
            }
            refix.clear();
        }
        let mut made = Made::new();
        if !is_last {
            forget_moved(dest, &mut state);
            let mut edits = settle::unlock(dest, imported, &state);
            let drops = waits::edits(dest, &state, imported.made, &mut gone);
            let is_settled = drops.is_empty();
            if edits.is_empty() && !is_settled && drops.len() <= waits {
                round -= 1;
            }
            waits = waits.saturating_sub(drops.len());
            edits.extend(drops);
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
            // The type of an integer may show only without the waits.
            if is_settled {
                edits.extend(
                    integers::edits(dest, &state)
                        .into_iter()
                        .filter(|edit| !typed.contains(&edit.file) && is_known(&edit.file)),
                );
            }
            made = make(dest, edits)?;
        }
        open.extend(needs.reached(&made.keys().cloned().collect()));
        if open.is_empty() {
            break;
        }
        let new = port::check(dest, private, imported, globals, &open, again, true);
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
            let left = leave_benches(dest, imported, &mut state)?;
            if !left.is_empty() {
                gone.retain(|(file, _)| !left.contains(file));
                open = needs.owners(&left);
            }
        }
    }
    for (checked, fixes) in state.iter_mut().zip(fixes) {
        checked.fixes = fixes;
    }
    Ok((state, gone))
}

/// By the file of each bench of `package` that is there, its shiba files that only benches have as
/// a module.
fn bench_files(
    benches: &BTreeSet<PathBuf>,
    package: &Package,
) -> BTreeMap<PathBuf, BTreeSet<PathBuf>> {
    let sources = &package.sources;
    let others: BTreeSet<&PathBuf> = (sources.iter())
        .filter(|source| !source.roots.is_subset(benches))
        .map(|source| &source.out)
        .collect();
    let of = |bench: &PathBuf| {
        (sources.iter())
            .filter(|source| source.roots.contains(bench) && !others.contains(&source.out))
            .map(|source| source.out.clone())
            .collect()
    };
    (sources.iter())
        .filter(|source| benches.contains(&source.rust) && source.rust == source.root)
        .map(|source| (source.rust.clone(), of(&source.rust)))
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
        for (bench, files) in bench_files(&imported.benches, package) {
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
            let is_own = |one: &Source| one.out == *file && one.generated;
            if !package.sources.iter().any(is_own) {
                let lines = std::fs::read_to_string(&path)?.lines().count();
                package.lines = package.lines.saturating_sub(lines);
                package.files = package.files.saturating_sub(1);
            }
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
    for package in &imported.packages {
        // What is said of a build script says so.
        let own = |one: &&Source| !port::is_script(package, one) && !one.generated;
        for source in package.sources.iter().filter(own) {
            *times.entry(&source.rust).or_default() += 1;
        }
    }
    for found in &mut imported.findings {
        if !found.is_apart
            && rust.contains(&found.file)
            && found.text.starts_with("is a module of ")
        {
            let times = times.get(&found.file).copied().unwrap_or_default();
            found.text = match times {
                0 | 1 => String::new(),
                _ => copied(times),
            };
        }
    }
    // What each copy gave is one finding now.
    let mut seen: Vec<Finding> = Vec::new();
    imported.findings.retain(|found| {
        let is_one =
            !found.is_apart && rust.contains(&found.file) && times.get(&found.file) == Some(&1);
        let again = is_one && seen.contains(found);
        if is_one && !again {
            seen.push(found.clone());
        }
        !again
    });
    rust.retain(|file| !times.contains_key(file));
    imported.findings.retain(|found| !found.text.is_empty());
    imported.files.retain(|file| !gone.contains(&file.path));
    imported.asyncs.retain(|file, _| !gone.contains(file));
    (imported.findings).retain(|found| found.is_apart || !rust.contains(&found.file));
    for (bench, why) in left {
        imported.findings.push(Finding {
            kind: Kind::NotConverted,
            file: bench,
            line: 0,
            text: left_behind(&why),
            within: None,
            is_apart: false,
            at: None,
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
