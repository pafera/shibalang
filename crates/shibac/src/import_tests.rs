//! `shibac import --run-tests`: runs the project's tests with cargo's build of a copy
//! of it, those of the new packages with `shibac test`, and compares
//! (docs/design/importer.md §5.7).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use shiba_diag::progress;
use shiba_pkg::physical;
use shiba_rsimport::{Imported, Package, Source};

use crate::harness::{interrupted, outlive_signals, outlive_signals_end, spawn_output, Ran};
use crate::import_kept::{self as keep, Kept, Seen};
use crate::port::{code, dir_name, slashed, Checked};

/// The limit of a test, unless `SHIBA_TEST_TIMEOUT_SECS` gives one.
const TEST: Duration = Duration::from_mins(2);
/// The limit of one run of `cargo` or `shibac test`.
const WHOLE: Duration = Duration::from_hours(1);
/// How long tests are run again, alone.
const AGAIN: Duration = Duration::from_mins(10);
/// The first argument of `shibac` as cargo's runner.
pub const RUNNER: &str = "__cargo-runner";

/// What the comparison found.
pub struct Results {
    pub summary: String,
    /// For `PORT.md`.
    pub lines: Vec<String>,
    /// For `--json`.
    pub data: Value,
}

#[derive(Clone, PartialEq, Eq)]
enum Outcome {
    Passed,
    Ignored,
    /// With its message.
    Failed(String),
}

/// A test program that cargo built.
struct Program {
    exe: PathBuf,
    /// Its crate root, relative to the project.
    root: PathBuf,
    /// Where cargo runs it, and with what variables.
    dir: PathBuf,
    env: Variables,
}

type Variables = BTreeMap<String, String>;
/// Each name, and whether it is ignored.
type Tests = Vec<(String, bool)>;

/// How a test fails without cargo's variables, and which of them it needs, if known.
struct Needs {
    why: String,
    names: Vec<String>,
}

/// A failing test that only shiba has.
struct Extra {
    package: usize,
    name: String,
    needs: Needs,
}

/// One Rust test and its shiba one.
struct Case<'a> {
    program: &'a Program,
    package: usize,
    rust: String,
    shiba: String,
    ran: Outcome,
    /// `None`: there is no such test.
    new: Option<Outcome>,
    /// Another test has its name.
    clash: bool,
    /// Why it passes only with variables that cargo sets.
    needs: Option<Needs>,
    /// Which side failed beside other tests, and not alone.
    alone: Option<&'static str>,
}

/// The step of [`run`], as the progress line names it.
pub const TESTING: &str = "running the tests";

/// Compare the tests of the packages in `dest` with those of `source`.
pub fn run(
    source: &Path,
    dest: &Path,
    with: &[PathBuf],
    imported: &Imported,
    checked: &[Checked],
    std: Option<&Path>,
    fresh: bool,
) -> Results {
    // A signal ends what runs first, then this.
    outlive_signals();
    let mut notes = Vec::new();
    let made = private("shibac-tests-", &std::env::temp_dir());
    let compared = made.map_err(|why| why.to_string()).and_then(|made| {
        let run = physical(made.path())
            .map_err(|why| why.to_string())
            .and_then(|at| {
                let near = |package: &Package| {
                    let dir = physical(&source.join(&package.rust)).ok()?;
                    (!dir.starts_with(source)).then_some(dir)
                };
                let outside: Vec<PathBuf> = imported.packages.iter().filter_map(near).collect();
                let ready: Vec<bool> = (imported.packages.iter().zip(checked))
                    .map(|(package, checked)| clean(checked) && inside(package))
                    .collect();
                let cache = keep::dir();
                let key = || {
                    cache.as_ref()?;
                    // Never made.
                    let to = at.join("read");
                    let seen = Some(Seen::new(&to));
                    let (.., seen) = walked(source, false, with, &outside, &to, seen).ok()?;
                    keep::key(seen?, source, imported, &ready, cargo_home().as_deref())
                };
                let before = key();
                let mut kept = None;
                if let (Some(dir), Some(key)) = (&cache, &before) {
                    if fresh {
                        keep::forget(dir, key);
                    } else {
                        kept = keep::load(dir, key);
                    }
                }
                // The shiba tests need the copy only for links.
                let needed =
                    !imported.links.is_empty() || kept.as_ref().is_none_or(Kept::needs_copy);
                let (copy, git) = if needed {
                    copied(source, false, with, &outside, &at.join("src"))?
                } else {
                    (at.join("src"), false)
                };
                let kept = kept.and_then(|mut kept| kept.restore(&at).then_some(kept));
                let (copy, git) = if kept.is_none() && !needed {
                    copied(source, false, with, &outside, &at.join("src"))?
                } else {
                    (copy, git)
                };
                let (mut above, mut bad) = (Vec::new(), Vec::new());
                for dir in [&at, dest.parent().unwrap_or(dest)] {
                    let fits = std::env::join_paths([dir]).is_ok();
                    if fits { &mut above } else { &mut bad }.push(dir);
                }
                notes.extend(bad.iter().map(|dir| {
                    format!(
                        "A test that calls git may find a repository above `{}`: \
                         `{CEILING}` takes no such path",
                        code(&plain(&slashed(dir)), 300)
                    )
                }));
                let own = apart(
                    &copy,
                    source,
                    &imported.links,
                    &at.join("linked"),
                    &mut notes,
                );
                let _links = Relinked::to(&own, source, dest, &imported.links, &mut notes)?;
                let run = Run {
                    source,
                    dest,
                    imported,
                    std,
                    limit: crate::watchdog::hard_limit()
                        .filter(|_| std::env::var_os("SHIBA_TEST_TIMEOUT_SECS").is_some())
                        .unwrap_or(TEST),
                    copy,
                    git,
                    above: std::env::join_paths(above).map_err(|why| why.to_string())?,
                    at: at.clone(),
                    kept,
                };
                let (mut results, record) = run.compare(checked, &mut notes);
                // Not if something changed meanwhile.
                if let (Some(dir), Some(before), Some(record)) = (&cache, &before, record) {
                    if !interrupted() && key().as_ref() == Some(before) {
                        let _ = keep::store(dir, before, &record);
                    }
                }
                results.data["kept"] = Value::Null;
                if let Some(kept) = &run.kept {
                    let date = keep::date(kept.made);
                    results.lines.insert(
                        1,
                        format!(
                            "- The Rust results were kept from an earlier run of the same \
                             sources, on {date} (UTC): `--fresh-tests` runs them again."
                        ),
                    );
                    results.summary.push_str(&format!(
                        "; Rust results kept from {date} (`--fresh-tests` runs them again)"
                    ));
                    results.data["kept"] = date.into();
                }
                for (place, _) in &imported.links {
                    let at = dest.join(place);
                    if at.exists() && !at.is_symlink() {
                        results = results.with(&format!(
                            "a test put something else where the link `{}` was",
                            code(&plain(&slashed(place)), 300)
                        ));
                    }
                }
                Ok(results)
            });
        let left = made.keep();
        if let Err(why) = remove(&left) {
            let what = format!("`{}` is left behind: {why}", left.display());
            return run.map(|results| results.with(&what));
        }
        run
    });
    outlive_signals_end();
    match compared {
        Ok(results) => results,
        Err(why) => {
            let why = format!("not run: {}", plain(&why));
            Results {
                lines: vec![format!("- {why}.")],
                data: json!({ "failed": why }),
                summary: why,
            }
        }
    }
}

/// A new directory in `dir` that only the user can enter, whatever the umask is.
fn private(prefix: &str, dir: &Path) -> std::io::Result<tempfile::TempDir> {
    let mut made = tempfile::Builder::new();
    made.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        made.permissions(fs::Permissions::from_mode(0o700));
    }
    made.tempdir_in(dir)
}

impl Results {
    fn with(mut self, note: &str) -> Results {
        self.lines.push(format!("- {note}."));
        if let Some(notes) = self.data["notes"].as_array_mut() {
            notes.push(note.into());
        }
        self
    }
}

/// Cargo starts this for each test program instead of it: the program and how it would run
/// go to a file in `dir`. Returns the exit code.
pub fn runner(dir: &Path, program: &std::ffi::OsStr) -> u8 {
    let env: serde_json::Map<String, Value> = std::env::vars_os()
        .filter_map(|(name, value)| {
            Some((name.into_string().ok()?, value.into_string().ok()?.into()))
        })
        .collect();
    let said = json!({
        "exe": Path::new(program),
        "dir": std::env::current_dir().unwrap_or_default(),
        "env": env,
    });
    let file = dir.join(format!("{}.json", std::process::id()));
    u8::from(fs::write(file, said.to_string()).is_err())
}

/// Remove `dir`, with the directories in it that a test made read-only.
fn remove(dir: &Path) -> std::io::Result<()> {
    if fs::remove_dir_all(dir).is_ok() {
        return Ok(());
    }
    let mut queue = vec![dir.to_path_buf()];
    while let Some(at) = queue.pop() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&at, fs::Permissions::from_mode(0o700));
        }
        for entry in fs::read_dir(&at).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                queue.push(entry.path());
            }
            #[cfg(windows)]
            if let Some(about) = entry.metadata().ok().filter(|about| !about.is_symlink()) {
                let mut mode = about.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                mode.set_readonly(false);
                let _ = fs::set_permissions(entry.path(), mode);
            }
        }
    }
    fs::remove_dir_all(dir)
}

/// The directory that the links in the new project lead below while the tests run: `to`, which
/// looks like the `copy` of the project and has directories of its own where a link leads.
/// So neither the Rust nor the shiba tests see what the others write there.
fn apart(
    copy: &Path,
    source: &Path,
    links: &[(PathBuf, PathBuf)],
    to: &Path,
    notes: &mut Vec<String>,
) -> PathBuf {
    let below = links
        .iter()
        .filter_map(|(_, to)| to.strip_prefix(source).ok());
    let below: BTreeSet<&Path> = below.filter(|dir| copy.join(dir).is_dir()).collect();
    if below.is_empty() {
        return copy.to_path_buf();
    }
    match again(copy, &below, to) {
        Ok(()) => to.to_path_buf(),
        Err(why) => {
            let _ = remove(to);
            notes.push(format!(
                "The Rust and the shiba tests share the directories that are links, so one may \
                 see what the other wrote: a second copy failed: {}",
                plain(&why)
            ));
            copy.to_path_buf()
        }
    }
}

/// Copy the directories `below` the `copy` to `to`, with links to all that is beside them.
fn again(copy: &Path, below: &BTreeSet<&Path>, to: &Path) -> Result<(), String> {
    let show = |path: &Path, why: std::io::Error| format!("`{}`: {why}", path.display());
    let mut whole: Vec<(PathBuf, PathBuf)> =
        (below.iter().map(|dir| (copy.join(dir), to.join(dir)))).collect();
    let dirs = whole.clone();
    // Any other link in them leads to the one copy there is.
    whole.push((copy.to_path_buf(), copy.to_path_buf()));
    let mut room = Room {
        own: to.to_path_buf(),
        small: false,
        link: None,
        git: false,
        files: 0,
        bytes: 0,
        seen: None,
    };
    for (from, to) in dirs {
        // One in another is there with that.
        if !to.exists() {
            fs::create_dir_all(&to).map_err(|why| show(&to, why))?;
            duplicate(&from, &to, &mut whole, &mut room)?;
        }
    }
    let above: BTreeSet<&Path> = below
        .iter()
        .flat_map(|dir| dir.ancestors().skip(1))
        .collect();
    for dir in above {
        // Within another of them.
        if below.iter().any(|one| dir.starts_with(one)) {
            continue;
        }
        let from = copy.join(dir);
        for entry in fs::read_dir(&from).map_err(|why| show(&from, why))? {
            let entry = entry.map_err(|why| show(&from, why))?;
            let new = to.join(dir).join(entry.file_name());
            if fs::symlink_metadata(&new).is_err() {
                link(&entry.path(), &new).map_err(|why| show(&new, why))?;
            }
        }
    }
    Ok(())
}

/// While it lives, the links in the new project lead to a copy: what a test writes there
/// does not change the project.
struct Relinked<'a> {
    dest: &'a Path,
    links: &'a [(PathBuf, PathBuf)],
}

impl<'a> Relinked<'a> {
    fn to(
        copy: &Path,
        source: &Path,
        dest: &'a Path,
        links: &'a [(PathBuf, PathBuf)],
        notes: &mut Vec<String>,
    ) -> Result<Relinked<'a>, String> {
        // It leads them back if one of them fails, too.
        let made = Relinked { dest, links };
        for (place, to) in links {
            let below = to.strip_prefix(source).map_err(|why| why.to_string())?;
            let new = copy.join(below);
            let place = dest.join(place);
            let done = if new.is_dir() {
                relink(&new, &place)
            } else {
                // Never the project itself.
                notes.push(format!(
                    "The tests ran without the link `{}`: the copy of the project does not have it",
                    code(&plain(&slashed(below)), 300)
                ));
                fs::remove_file(&place)
            };
            done.map_err(|why| format!("`{}`: {why}", place.display()))?;
        }
        Ok(made)
    }
}

impl Drop for Relinked<'_> {
    fn drop(&mut self) {
        for (place, to) in self.links {
            // A directory that a test made in its place stays, and is no way to the project.
            let _ = relink(to, &self.dest.join(place));
        }
    }
}

/// Make the link `at` lead to `to`.
fn relink(to: &Path, at: &Path) -> std::io::Result<()> {
    if at.is_symlink() {
        fs::remove_file(at)?;
    }
    link(to, at)
}

struct Run<'a> {
    source: &'a Path,
    dest: &'a Path,
    imported: &'a Imported,
    std: Option<&'a Path>,
    limit: Duration,
    /// A temporary directory, physical.
    at: PathBuf,
    /// The copy of the project in it.
    copy: PathBuf,
    /// Whether the original is in a git repository, or has one in it.
    git: bool,
    /// For `CEILING`.
    above: std::ffi::OsString,
    /// The Rust results of an earlier run, which then does not run again.
    kept: Option<Kept>,
}

/// Whether the check found nothing wrong in a package.
fn clean(checked: &Checked) -> bool {
    checked.failed.is_none()
        && checked.errors.is_empty()
        && checked.programs.iter().all(|(_, count)| count.is_ok())
}

/// Whether it is of the project: `..` leads to a directory of `--with`.
fn inside(package: &Package) -> bool {
    package.rust.components().next() != Some(Component::ParentDir)
}

impl Run<'_> {
    /// Also returns the Rust results, where they can be kept.
    fn compare(&self, checked: &[Checked], notes: &mut Vec<String>) -> (Results, Option<Kept>) {
        let packages = &self.imported.packages;
        let mut ready = Vec::new();
        // Whether all of the Rust side ran.
        let mut whole = true;
        for (package, checked) in packages.iter().zip(checked) {
            let (clean, inside) = (clean(checked), inside(package));
            if package.tests > 0 && !(clean && inside) {
                whole = false;
                let why = if clean {
                    "is not of the project"
                } else {
                    "has errors"
                };
                notes.push(format!(
                    "`{}` {why}: its tests were not run ({})",
                    package.name, package.tests
                ));
            }
            ready.push(clean && inside);
        }

        let noted = notes.len();
        // With the tests of each where they are kept.
        let mut programs: Vec<(Program, Option<Tests>)> = Vec::new();
        let kept = self.kept.iter().flat_map(|kept| &kept.programs);
        programs.extend(kept.map(|one| {
            let program = Program {
                exe: PathBuf::new(),
                root: one.root.clone(),
                dir: PathBuf::new(),
                env: one.variables.clone(),
            };
            (program, Some(one.tests.clone()))
        }));
        let (mut built, mut unbuilt) = (BTreeSet::new(), BTreeSet::new());
        for (package, _) in packages.iter().zip(&ready).filter(|(_, ready)| **ready) {
            if self.kept.is_some() || !built.insert(&package.rust) {
                continue;
            }
            let _item = progress::item(
                format_args!("building the Rust tests of `{}`", package.name),
                1,
            );
            match self.build(package, notes, &mut whole) {
                Ok((some, own)) => {
                    programs.extend(some.into_iter().map(|program| (program, None)));
                    notes.extend(own.iter().map(|root| {
                        format!(
                            "`{}` has a harness of its own (`harness = false`): it was not run",
                            code(&plain(&slashed(root)), 200)
                        )
                    }));
                }
                Err(why) => {
                    unbuilt.insert(&package.rust);
                    notes.push(format!(
                        "The Rust tests of `{}` were not run: {}",
                        package.cargo,
                        plain(&why)
                    ));
                }
            }
        }

        let mut cases = Vec::new();
        let mut listed = Vec::new();
        for (program, tests) in &programs {
            let of = |at: usize| {
                let mut sources = packages[at].sources.iter();
                sources.any(|source| source.root == program.root)
            };
            let Some(at) = (0..packages.len()).find(|at| of(*at)) else {
                let shown = slashed(&program.root);
                notes.push(format!(
                    "`{}` was not converted: its tests were not run",
                    code(&plain(&shown), 200)
                ));
                continue;
            };
            if !ready[at] {
                whole = false;
                continue;
            }
            match tests.clone().map_or_else(|| self.list(program), Ok) {
                Ok(tests) => cases.extend(
                    tests
                        .into_iter()
                        .inspect(|one| {
                            listed.push((program.root.clone(), one.clone()));
                        })
                        .map(|(rust, ignored)| Case {
                            program,
                            package: at,
                            shiba: shiba_name(&packages[at], &program.root, &rust),
                            rust,
                            ran: if ignored {
                                Outcome::Ignored
                            } else {
                                Outcome::Passed
                            },
                            new: None,
                            clash: false,
                            needs: None,
                            alone: None,
                        }),
                ),
                Err(why) => notes.push(format!(
                    "`{}` does not list its tests: {}",
                    code(&plain(&slashed(&program.root)), 200),
                    plain(&why)
                )),
            }
        }
        if self.kept.is_none() {
            progress::step(TESTING, "Rust tests", cases.len(), cases.len());
            let ran = parallel(&cases, |case| {
                if case.ran == Outcome::Ignored {
                    return Outcome::Ignored;
                }
                let _item = progress::item(format_args!("`{}`", case.rust), 1);
                self.rust(case)
            });
            progress::step(TESTING, "", 0, 0);
            for (case, ran) in cases.iter_mut().zip(ran) {
                case.ran = ran;
            }
        }
        let passed = |case: &Case<'_>| !matches!(case.ran, Outcome::Failed(_));
        let whole = whole && notes.len() == noted && cases.iter().all(passed);
        let record = (self.kept.is_none() && whole)
            .then(|| self.record(&programs, &listed))
            .flatten();

        let (mut extra, mut failing) = (0, Vec::new());
        let mut variables: Vec<Variables> = Vec::new();
        // Those that only shiba has.
        let mut passing: Vec<Vec<String>> = vec![Vec::new(); packages.len()];
        for (at, package) in packages.iter().enumerate() {
            let program = cases.iter().find(|case| case.package == at);
            variables.push(program.map_or_else(Variables::new, |case| self.variables(at, case)));
            // Its tests may be ones that Rust leaves out.
            let own = ready[at] && package.tests > 0 && !unbuilt.contains(&package.rust);
            if program.is_none() && !own {
                continue;
            }
            let _item = progress::item(format_args!("the shiba tests of `{}`", package.name), 1);
            let found = match self.shiba(at, &variables[at], None) {
                Ok(found) => found,
                Err(why) => {
                    let before = cases.len();
                    cases.retain(|case| case.package != at);
                    notes.push(format!(
                        "`shibac test` did not run in `{}`, so its tests were not compared ({}): {}",
                        package.name,
                        before - cases.len(),
                        plain(&why)
                    ));
                    continue;
                }
            };
            let left = matched(&mut cases, at, &found);
            let twice = cases.extract_if(.., |case| case.package == at && case.clash);
            let twice: Vec<String> = twice.map(|case| code(&plain(&case.rust), 200)).collect();
            if !twice.is_empty() {
                notes.push(format!(
                    "In `{}` these have the same name as another test, so they were not \
                     compared: `{}`",
                    package.name,
                    twice.join("`, `")
                ));
            }
            extra += left.len();
            let mut alone = Vec::new();
            for name in left {
                match &found.all[&name] {
                    Outcome::Failed(why) => {
                        if self.alone(at, &variables[at], &name) != Some(Outcome::Passed) {
                            let needs = Needs {
                                why: why.clone(),
                                names: Vec::new(),
                            };
                            failing.push(Extra {
                                package: at,
                                name,
                                needs,
                            });
                        }
                    }
                    Outcome::Passed => alone.push(name),
                    Outcome::Ignored => {}
                }
            }
            passing[at] = alone;
        }
        let late = self.again(&mut cases, &variables);
        for at in 0..packages.len() {
            self.bare_run(
                at,
                &variables[at],
                &mut cases,
                &passing[at],
                &mut failing,
                notes,
            );
        }
        if late > 0 {
            notes.push(format!(
                "{} not run again alone, as that took too long",
                if late == 1 {
                    "1 test that failed was".to_string()
                } else {
                    format!("{late} tests that failed were")
                }
            ));
        }
        let failed = |case: &Case<'_>| matches!(case.ran, Outcome::Failed(_));
        if self.git && cases.iter().any(failed) {
            notes.push(
                "The copy that the Rust tests ran in has no `.git`, so those that need the \
                 repository fail for that reason"
                    .to_string(),
            );
        }
        (self.results(&cases, extra, &failing, notes), record)
    }

    /// What to keep of the Rust side, unless a variable cannot be.
    fn record(
        &self,
        programs: &[(Program, Option<Tests>)],
        listed: &[(PathBuf, (String, bool))],
    ) -> Option<Kept> {
        let mut dirs = BTreeSet::new();
        let mut all = Vec::new();
        for (program, _) in programs {
            let mut variables = Variables::new();
            for (name, value) in &program.env {
                if !passed_on(name, value) {
                    continue;
                }
                if keep::secret(name, value) {
                    return None;
                }
                let value = keep::portable(value, &self.at, &self.copy, self.source, &mut dirs)?;
                variables.insert(name.clone(), value);
            }
            let own = listed.iter().filter(|(root, _)| *root == program.root);
            all.push(keep::Program {
                root: program.root.clone(),
                tests: own.map(|(_, test)| test.clone()).collect(),
                variables,
            });
        }
        Some(Kept {
            made: keep::now(),
            dirs,
            programs: all,
        })
    }

    /// Run each test that failed on one side once more there, alone. Where it passed it is
    /// not run again: it may not find things as it did. Returns how many there was no time for.
    fn again(&self, cases: &mut [Case<'_>], variables: &[Variables]) -> usize {
        let started = Instant::now();
        let mut late = 0;
        for case in cases {
            let failed = |outcome: &Outcome| matches!(outcome, Outcome::Failed(_));
            let before = (failed(&case.ran), case.new.as_ref().is_some_and(failed));
            if before == (false, false) {
                continue;
            }
            if started.elapsed() > AGAIN {
                late += 1;
                continue;
            }
            // A second failure may only be of what the first left, so the first one counts.
            if before.0 && self.rust(case) == Outcome::Passed {
                case.ran = Outcome::Passed;
            }
            // Nothing to learn where both fail.
            if before.1 && case.ran == Outcome::Passed {
                let found = self.alone(case.package, &variables[case.package], &case.shiba);
                if found == Some(Outcome::Passed) {
                    case.new = found;
                }
            }
            if case.ran == Outcome::Passed && case.new == Some(Outcome::Passed) {
                case.alone = Some(match before {
                    (true, true) => "Rust and shiba",
                    (true, false) => "Rust",
                    _ => "shiba",
                });
            }
        }
        late
    }

    /// How the test `name` of the package `at` ends when it runs alone.
    fn alone(&self, at: usize, variables: &Variables, name: &str) -> Option<Outcome> {
        self.shiba(at, variables, Some(name)).ok()?.all.remove(name)
    }

    /// Run the tests of the package `at` without cargo's variables, as its user will, and
    /// note which then fail of the `cases` that pass and of the tests `passing`, which only
    /// shiba has.
    fn bare_run(
        &self,
        at: usize,
        variables: &Variables,
        cases: &mut [Case<'_>],
        passing: &[String],
        failing: &mut Vec<Extra>,
        notes: &mut Vec<String>,
    ) {
        let sources = self
            .imported
            .packages
            .iter()
            .flat_map(|package| &package.sources);
        let texts: Vec<String> = sources
            .filter_map(|source| fs::read_to_string(self.dest.join(&source.out)).ok())
            .collect();
        let has = |word: &str| texts.iter().any(|text| text.contains(word));
        if variables.is_empty() {
            return;
        }
        let none = Variables::new();
        let found = match self.shiba(at, &none, None) {
            Ok(found) => found,
            Err(why) => {
                notes.push(format!(
                    "`shibac test` did not run in `{}` without the variables that cargo sets, so \
                     tests that need them are not known: {}",
                    self.imported.packages[at].name,
                    plain(&why)
                ));
                return;
            }
        };
        let started = Instant::now();
        let mut unknown = Vec::new();
        let mut needed = |name: &str| {
            let Some(Outcome::Failed(why)) = found.all.get(name) else {
                return None;
            };
            let passes =
                |variables: &Variables| self.alone(at, variables, name) == Some(Outcome::Passed);
            if started.elapsed() > AGAIN {
                unknown.push(code(&plain(name), 200));
                return None;
            }
            if passes(&none) {
                return None;
            }
            if !passes(variables) {
                // It fails on what an earlier run left.
                unknown.push(code(&plain(name), 200));
                return None;
            }
            let without = |one: &&String| {
                let mut rest = variables.clone();
                rest.remove(*one);
                has(one) && !passes(&rest)
            };
            Some(Needs {
                why: why.clone(),
                names: variables.keys().filter(without).cloned().collect(),
            })
        };
        for case in cases.iter_mut().filter(|case| case.package == at) {
            if (&case.ran, &case.new) == (&Outcome::Passed, &Some(Outcome::Passed)) {
                case.needs = needed(&case.shiba);
            }
        }
        for name in passing {
            if let Some(needs) = needed(name) {
                failing.push(Extra {
                    package: at,
                    name: name.clone(),
                    needs,
                });
            }
        }
        if !unknown.is_empty() {
            notes.push(format!(
                "In `{}` these pass once and fail when they run again, so it is not known \
                 whether they need variables that cargo sets: `{}`",
                self.imported.packages[at].name,
                unknown.join("`, `")
            ));
        }
    }

    /// The variables of cargo that the tests of the package `at` get.
    fn variables(&self, at: usize, case: &Case<'_>) -> Variables {
        let dir = self.dest.join(&self.imported.packages[at].dir);
        let all = case.program.env.iter();
        let mut variables: Variables = all
            .filter(|(name, value)| passed_on(name, value))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        variables.insert(
            "CARGO_MANIFEST_DIR".to_string(),
            dir.to_string_lossy().into_owned(),
        );
        variables
    }

    /// Cargo's id of the package in `dir`.
    fn id(&self, dir: &Path) -> Result<String, String> {
        let mut cargo = Command::new("cargo");
        cargo
            .args(["metadata", "--no-deps", "--format-version", "1"])
            .current_dir(dir);
        let said: Value = serde_json::from_str(&self.cargo(cargo)?).unwrap_or_default();
        let mut all = said["packages"].as_array().into_iter().flatten();
        let own = all
            .find(|one| {
                one["manifest_path"].as_str().map(Path::new) == Some(&dir.join("Cargo.toml"))
            })
            .ok_or("cargo does not know the package")?;
        let text = |key: &str| own[key].as_str().unwrap_or_default().to_string();
        // Before 1.77 an id was no argument.
        Ok(Some(text("id"))
            .filter(|id| !id.contains(' '))
            .unwrap_or_else(|| format!("{}@{}", text("name"), text("version"))))
    }

    /// Let git in what `command` starts find no repository of the user.
    fn no_git(&self, command: &mut Command) {
        for name in GIT {
            command.env_remove(name);
        }
        command.env(CEILING, &self.above);
    }

    /// What `cargo` prints.
    fn cargo(&self, mut cargo: Command) -> Result<String, String> {
        self.no_git(&mut cargo);
        cargo
            .env("CARGO_TARGET_DIR", self.at.join("target"))
            .env("CARGO_TERM_COLOR", "never");
        let (output, late) =
            spawn_output(cargo, Some(WHOLE), Ran::Tool).map_err(|why| match why.kind() {
                ErrorKind::NotFound => "`cargo` is not installed".to_string(),
                _ => format!("`cargo`: {why}"),
            })?;
        if late {
            return Err(format!("cargo did not end in {} s", WHOLE.as_secs()));
        }
        if !output.status.success() {
            let text = String::from_utf8_lossy(&output.stderr);
            let line = text.lines().find(|line| line.starts_with("error"));
            let mut why = format!(
                "cargo says `{}`",
                code(&plain(line.unwrap_or("nothing")), 300)
            );
            if let Some(flags) = crate::port::flags(self.imported) {
                why.push_str(&format!(". They may need `{flags}`"));
            }
            return Err(why);
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Cargo's test programs of `package`, and the crate roots with a harness of their own.
    fn build(
        &self,
        package: &Package,
        notes: &mut Vec<String>,
        whole: &mut bool,
    ) -> Result<(Vec<Program>, Vec<PathBuf>), String> {
        let dir = self.copy.join(&package.rust);
        let manifest = dir.join("Cargo.toml");
        let id = self.id(&dir)?;
        let mut host = Command::new("rustc");
        host.arg("-vV").current_dir(&dir);
        let host =
            spawn_output(host, Some(WHOLE), Ran::Tool).map_err(|why| format!("`rustc`: {why}"))?;
        let host = String::from_utf8_lossy(&host.0.stdout).into_owned();
        let host = host.lines().find_map(|line| line.strip_prefix("host: "));
        let host = host.ok_or("`rustc` does not say its host")?;
        let ways = private("ways-", &self.at).map_err(|why| why.to_string())?;
        let own = std::env::current_exe().map_err(|why| why.to_string())?;
        let runner = [&own, Path::new(RUNNER), ways.path()];
        let runner = runner.map(|part| part.to_string_lossy().into_owned());
        let read = |file: &Path| -> toml::Table {
            let text = fs::read_to_string(file).unwrap_or_default();
            text.parse().unwrap_or_default()
        };
        let home = cargo_home().unwrap_or_default();
        let real_home = physical(&home).unwrap_or_else(|_| home.clone());
        let mut own_file = read(&home.join("config.toml"));
        let mut lines = BTreeSet::new();
        let mut far = BTreeMap::new();
        for (key, given) in runners(&mut own_file) {
            if given.is_str() {
                lines.insert(key.clone());
            }
            far.insert(key.clone(), parts(given, home.parent().unwrap_or(&home)));
        }
        // Cargo merges no list with a line, so all get the form that the user's own file has.
        let form = |key: &str, parts: &[String]| {
            if lines.contains(key) {
                toml::Value::from(parts.join(" "))
            } else {
                toml::Value::from(parts.to_vec())
            }
        };
        // The nearest counts.
        let mut theirs: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for at in dir.ancestors().take_while(|at| at.starts_with(&self.at)) {
            for file in CONFIG.map(|name| at.join(name)) {
                let mut table = read(&file);
                let mut changed = false;
                for (key, given) in runners(&mut table) {
                    let parts = parts(given, at);
                    *given = form(key, &parts);
                    theirs.entry(key.clone()).or_insert(parts);
                    changed = true;
                }
                if changed {
                    // Never through a link out of the copy.
                    if !physical(&file).is_ok_and(|real| real.starts_with(&self.at)) {
                        return Err(format!("`{}` leads out of the copy", file.display()));
                    }
                    // The original may be read-only, and so its copy.
                    fs::remove_file(&file)
                        .and_then(|()| fs::write(&file, table.to_string()))
                        .map_err(|why| format!("`{}`: {why}", file.display()))?;
                }
            }
        }
        for (key, parts) in far {
            theirs.entry(key).or_insert(parts);
        }
        if !theirs.contains_key(host) {
            // Cargo looks at these only where the host has none.
            let others = theirs.keys().filter(|key| key.starts_with("cfg("));
            notes.extend(others.map(|key| {
                format!(
                    "The runner of `[target.'{}']` was not used",
                    code(&plain(key), 200)
                )
            }));
        }
        let ours = |key: &str| {
            let mut all = theirs.get(key).cloned().unwrap_or_default();
            all.extend(runner.iter().cloned());
            format!(
                "target.{}.runner={}",
                toml::Value::from(key),
                form(key, &all)
            )
        };

        let mut cargo = Command::new("cargo");
        cargo
            .args(["test", "--tests", "--no-fail-fast", "-p", &id])
            .arg("--message-format=json-render-diagnostics")
            // The second is for a `build.target`.
            .args(["--config", &ours(host)])
            .args(["--config", &ours("cfg(all())")])
            .current_dir(&dir);
        let mut above = package.rust.ancestors();
        if above.any(|dir| self.source.join(dir).join("Cargo.lock").is_file()) {
            cargo.arg("--locked");
        }
        if let Some(features) = &package.defaults {
            cargo.args(["--no-default-features", "--features", &features.join(",")]);
        }
        let text = self.cargo(cargo)?;

        let mut started: HashMap<PathBuf, Value> = HashMap::new();
        for file in fs::read_dir(ways.path()).into_iter().flatten().flatten() {
            let said = fs::read_to_string(file.path()).unwrap_or_default();
            let said: Value = serde_json::from_str(&said).unwrap_or_default();
            if let Some(exe) = said["exe"].as_str() {
                started.insert(exe.into(), said);
            }
        }
        let table = fs::read_to_string(&manifest).unwrap_or_default();
        let table: toml::Table = table.parse().unwrap_or_default();
        let (mut programs, mut own) = (Vec::new(), Vec::new());
        for line in text.lines() {
            let Ok(message) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let of = message["manifest_path"].as_str().map(Path::new);
            // A dependency that is read where it is may change unseen.
            *whole &= of.is_none_or(|of| {
                let homes = [&home, &real_home];
                let cached = |home: &&PathBuf| home.is_absolute() && of.starts_with(home);
                of.starts_with(&self.at) || homes.iter().any(cached)
            });
            if message["profile"]["test"] != true || of != Some(&manifest) {
                continue;
            }
            let target = &message["target"];
            let path = target["src_path"].as_str().map(Path::new);
            let root = path.and_then(|path| path.strip_prefix(&self.copy).ok());
            let (Some(exe), Some(root)) = (message["executable"].as_str(), root) else {
                continue;
            };
            if own_harness(&table, target) {
                own.push(root.to_path_buf());
                continue;
            }
            let said = started.get(Path::new(exe));
            let said = said.ok_or("cargo did not start its test programs")?;
            let env = said["env"].as_object().into_iter().flatten();
            programs.push(Program {
                exe: exe.into(),
                root: root.to_path_buf(),
                dir: said["dir"].as_str().map_or(dir.clone(), PathBuf::from),
                env: env
                    .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_string())))
                    .collect(),
            });
        }
        Ok((programs, own))
    }

    /// `program` as cargo would start it.
    fn command(&self, program: &Program) -> Command {
        let mut command = Command::new(&program.exe);
        command
            .current_dir(&program.dir)
            .env_clear()
            .envs(&program.env)
            .env("PWD", &program.dir);
        command
    }

    /// The tests in `program`, and whether each is ignored.
    fn list(&self, program: &Program) -> Result<Vec<(String, bool)>, String> {
        let names = |more: &[&str]| {
            let mut command = self.command(program);
            command.args(["--list", "--format", "terse"]).args(more);
            let (output, late) = spawn_output(command, Some(self.limit), Ran::Test)
                .map_err(|why| why.to_string())?;
            if late || !output.status.success() {
                return Err("it has a harness of its own, or fails at its start".to_string());
            }
            let text = String::from_utf8_lossy(&output.stdout);
            let names = text.lines().filter_map(|line| line.strip_suffix(": test"));
            Ok(names.map(str::to_string).collect::<Vec<_>>())
        };
        let all = names(&[])?;
        let ignored: BTreeSet<String> = names(&["--ignored"])?.into_iter().collect();
        Ok(all
            .into_iter()
            .map(|name| {
                let skip = ignored.contains(&name);
                (name, skip)
            })
            .collect())
    }

    /// Run the Rust test in a process of its own, as `shibac test` does.
    fn rust(&self, case: &Case<'_>) -> Outcome {
        let mut command = self.command(case.program);
        command.args(["--exact", &case.rust]);
        match spawn_output(command, Some(self.limit), Ran::Test) {
            Ok((output, false)) if output.status.success() => Outcome::Passed,
            Ok((_, late)) => Outcome::Failed(if late { "timed out" } else { "" }.to_string()),
            Err(why) => Outcome::Failed(why.to_string()),
        }
    }

    /// What `shibac test` says of the package's tests, or of the one named `only`, with
    /// these variables.
    fn shiba(&self, at: usize, variables: &Variables, only: Option<&str>) -> Result<Found, String> {
        let own = std::env::current_exe().map_err(|why| why.to_string())?;
        let dir = self.dest.join(&self.imported.packages[at].dir);
        let mut command = Command::new(own);
        self.no_git(&mut command);
        command
            .args(["test", "--json", "--offline", "--no-daemon", "--target-dir"])
            .arg(self.at.join("shiba").join(at.to_string()))
            .current_dir(&dir)
            .envs(variables)
            .env("PWD", &dir)
            .env("SHIBA_TEST_TIMEOUT_SECS", self.limit.as_secs().to_string());
        if let Some(std) = self.std {
            command.arg("--std-path").arg(std);
        }
        if let Some(name) = only {
            command.args(["--exact", "--", name]);
        }
        let (output, late) =
            spawn_output(command, Some(WHOLE), Ran::Tool).map_err(|why| why.to_string())?;
        if late {
            return Err(format!("it did not end in {} s", WHOLE.as_secs()));
        }
        let said: Value = serde_json::from_slice(&output.stdout)
            .map_err(|_| "it gave no result, so the compiler may have crashed".to_string())?;
        let Some(events) = said["data"]["events"].as_array() else {
            let mut all = said["diagnostics"].as_array().into_iter().flatten();
            let first = all.find(|one| one["severity"] == "error");
            let why = first.map_or(&said["data"]["message"], |one| &one["message"]);
            return Err(format!(
                "`{}`",
                code(&plain(why.as_str().unwrap_or("no reason given")), 300)
            ));
        };
        let mut found = Found::default();
        for event in events {
            let name = event["name"].as_str().unwrap_or_default();
            let outcome = match event["status"].as_str() {
                Some("pass") => Outcome::Passed,
                Some("ignored") => Outcome::Ignored,
                Some("fail") => {
                    Outcome::Failed(event["message"].as_str().unwrap_or_default().to_string())
                }
                _ => continue,
            };
            // The Rust side runs no doc tests.
            if !name.starts_with("doc ") && found.all.insert(name.to_string(), outcome).is_some() {
                found.twice.insert(name.to_string());
            }
        }
        Ok(found)
    }

    fn results(
        &self,
        cases: &[Case<'_>],
        extra: usize,
        failing: &[Extra],
        notes: &[String],
    ) -> Results {
        let packages = &self.imported.packages;
        let (mut same, mut both, mut ignored, mut fixed) = (0, 0, 0, 0);
        let mut lines = Vec::new();
        let mut differ = Vec::new();
        let mut alone = Vec::new();
        let mut both_failed = Vec::new();
        for case in cases {
            let package = &packages[case.package];
            let rust = code(&plain(&case.rust), 200);
            let shown = format!("`{}`: `{rust}`", package.name);
            let kind = match (&case.ran, &case.new) {
                (Outcome::Ignored, _) => {
                    ignored += 1;
                    continue;
                }
                (Outcome::Passed, Some(Outcome::Passed)) if case.needs.is_some() => {
                    "needs variables"
                }
                (Outcome::Passed, Some(Outcome::Passed)) => {
                    same += 1;
                    if let Some(side) = case.alone {
                        lines.push(format!(
                            "- {shown} passes alone, but in {side} not beside the other tests"
                        ));
                        alone.push(json!({"package": package.name, "rust": plain(&case.rust), "side": side}));
                    }
                    continue;
                }
                (Outcome::Failed(_), Some(Outcome::Passed)) => {
                    fixed += 1;
                    lines.push(format!("- {shown} fails only in Rust"));
                    "fails only in Rust"
                }
                (Outcome::Failed(_), _) => {
                    both += 1;
                    let (file, line) = self.place(case);
                    let (how, text) = match &case.new {
                        Some(Outcome::Failed(why)) => ("fails in both", first_line(why)),
                        Some(_) => ("fails in Rust and is ignored in shiba", String::new()),
                        None => ("fails in Rust and is missing in shiba", String::new()),
                    };
                    let mut out = format!("- {shown} {how}");
                    if !text.is_empty() {
                        out.push_str(&format!(", in shiba with `{}`", code(&text, 200)));
                    }
                    lines.push(out);
                    both_failed.push(json!({
                        "package": package.name,
                        "path": dir_name(package),
                        "rust": plain(&case.rust),
                        "shiba": case.new.as_ref().map(|_| plain(&case.shiba)),
                        "file": file,
                        "line": line,
                        "text": text,
                    }));
                    continue;
                }
                (Outcome::Passed, None) => "is missing",
                (Outcome::Passed, Some(Outcome::Ignored)) => "is ignored",
                (Outcome::Passed, Some(Outcome::Failed(why))) => {
                    if why.starts_with("timed out after ") {
                        "times out"
                    } else if why.starts_with("was killed by signal ") {
                        "crashes"
                    } else {
                        "fails"
                    }
                }
            };
            let (file, line) = self.place(case);
            let text = match (&case.new, &case.needs) {
                (Some(Outcome::Failed(why)), _) | (_, Some(Needs { why, .. })) => first_line(why),
                _ => String::new(),
            };
            if case.ran == Outcome::Passed {
                let mut out = match case.needs {
                    Some(_) => format!("- {shown} fails in `shibac test`"),
                    None => format!("- {shown} {kind}"),
                };
                if let Some(file) = &file {
                    let line = line.map(|line| format!(":{line}")).unwrap_or_default();
                    out.push_str(&format!(", `{}{line}`", code(&plain(file), 200)));
                }
                if !text.is_empty() {
                    out.push_str(&format!(": `{}`", code(&text, 200)));
                }
                if let Some(needs) = &case.needs {
                    out.push_str(&needs.text());
                }
                lines.push(out);
            }
            differ.push(json!({
                "package": package.name,
                "path": dir_name(package),
                "rust": plain(&case.rust),
                "shiba": plain(&case.shiba),
                "kind": kind,
                "file": file,
                "line": line,
                "text": text,
                "variables": case.needs.as_ref().map_or(&[][..], |needs| &needs.names),
            }));
        }
        let mut only = Vec::new();
        for Extra {
            package,
            name,
            needs,
        } in failing
        {
            let package = &packages[*package];
            let (name, text) = (plain(name), first_line(&needs.why));
            let mut line = format!(
                "- `{}`: `{}` fails, and Rust did not run it: `{}`",
                package.name,
                code(&name, 200),
                code(&text, 200)
            );
            if !needs.names.is_empty() {
                line.push_str(&needs.text());
            }
            lines.push(line);
            only.push(json!({
                "package": package.name,
                "path": dir_name(package),
                "shiba": name,
                "text": text,
                "variables": needs.names,
            }));
        }
        let wrong = differ.len() - fixed;
        let mut summary = format!(
            "{} compared: {same} pass in both, {wrong} only in Rust, {fixed} only in shiba, \
             {both} fail in both, {ignored} ignored",
            count(cases.len(), "test")
        );
        if extra > 0 {
            summary.push_str(&format!("; {extra} more only shiba has"));
            if !failing.is_empty() {
                summary.push_str(&format!(", of which {} fail", failing.len()));
            }
        }
        let mut all = vec![format!("- {summary}.")];
        all.extend(notes.iter().map(|note| format!("- {note}.")));
        all.extend(lines);
        if !notes.is_empty() {
            summary.push_str("; not all could be compared in full");
        }
        Results {
            data: json!({
                "compared": cases.len(),
                "same": same,
                "differ": wrong,
                "only_rust_fails": fixed,
                "both_fail": both,
                "both_failed": both_failed,
                "ignored": ignored,
                "only_shiba": extra,
                "only_shiba_failed": only,
                "differences": differ,
                "alone": alone,
                "notes": notes,
            }),
            summary,
            lines: all,
        }
    }

    /// The shiba file of a test, and the line of its function.
    fn place(&self, case: &Case<'_>) -> (Option<String>, Option<usize>) {
        let parts: Vec<&str> = case.rust.split("::").collect();
        let (name, modules) = parts.split_last().unwrap_or((&"", &[]));
        let package = &self.imported.packages[case.package];
        let own = |source: &&Source| source.root == case.program.root;
        let sources = || package.sources.iter().filter(own);
        // An integration test's paths have its module first.
        let skip = roots(package).find(own).map_or(0, |root| root.path.len());
        let depth = |source: &Source| source.path.len().saturating_sub(skip);
        let best = sources()
            .filter(|source| {
                let path = &source.path[skip.min(source.path.len())..];
                path.len() <= modules.len()
                    && path.iter().zip(modules).all(|(a, b)| bare(a) == bare(b))
            })
            .max_by_key(|source| {
                let same = source.path[skip.min(source.path.len())..]
                    .iter()
                    .zip(modules);
                (
                    depth(source),
                    same.filter(|(a, b)| plainer(a) == plainer(b)).count(),
                )
            });
        let Some(source) = best else {
            return (None, None);
        };
        let text = fs::read_to_string(self.dest.join(&source.out)).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let find = |from: usize, word: &str, name: &str| {
            let called = |line: &str| {
                let (_, rest) = line.split_once(word)?;
                let end = rest.find(|ch: char| !(ch.is_alphanumeric() || "_#".contains(ch)));
                Some(rest[..end.unwrap_or(rest.len())].to_string())
            };
            let first = |like: fn(&str) -> String| {
                let mut lines = lines.iter().enumerate().skip(from);
                lines.find(|(_, line)| called(line).is_some_and(|own| like(&own) == like(name)))
            };
            first(plainer).or_else(|| first(bare)).map(|(at, _)| at + 1)
        };
        // A module put into its parent is a `mod` there.
        let inner = if source.inlined { 0 } else { depth(source) };
        let from = modules[inner..]
            .iter()
            .fold(0, |from, module| find(from, "mod ", module).unwrap_or(from));
        (Some(slashed(&source.out)), find(from, "fn ", name))
    }
}

impl Needs {
    fn text(&self) -> String {
        if self.names.is_empty() {
            return "; it needs a variable that cargo sets".to_string();
        }
        let names: Vec<String> = (self.names.iter())
            .map(|name| format!("`{}`", code(&plain(name), 200)))
            .collect();
        format!("; it needs {}, which cargo sets", names.join(", "))
    }
}

/// The results of `shibac test` by name, and the names that several tests have.
#[derive(Default)]
struct Found {
    all: BTreeMap<String, Outcome>,
    twice: BTreeSet<String>,
}

/// Give each case of the package `at` its test in `found`: by its name, else without `r#`,
/// else without the `_` that a reserved word was given. Returns the tests that are left.
fn matched(cases: &mut [Case<'_>], at: usize, found: &Found) -> Vec<String> {
    let mut left: BTreeSet<&String> = found.all.keys().collect();
    let mut cases: Vec<&mut Case<'_>> =
        cases.iter_mut().filter(|case| case.package == at).collect();
    for like in [str::to_string, plainer, bare] {
        let mut names: HashMap<String, Vec<&String>> = HashMap::new();
        for name in &left {
            names.entry(like(name)).or_default().push(name);
        }
        let mut wanted: HashMap<String, usize> = HashMap::new();
        for case in &cases {
            *wanted.entry(like(&case.shiba)).or_default() += 1;
        }
        cases.retain_mut(|case| {
            let key = like(&case.shiba);
            let Some(names) = names.get(&key) else {
                return true;
            };
            left.remove(names[0]);
            case.clash = names.len() > 1 || wanted[&key] > 1 || found.twice.contains(names[0]);
            case.new = Some(found.all[names[0]].clone());
            case.shiba.clone_from(names[0]);
            false
        });
    }
    left.into_iter().cloned().collect()
}

/// Whether the manifest gives the target of a message of cargo a harness of its own.
fn own_harness(manifest: &toml::Table, target: &Value) -> bool {
    let off =
        |table: &toml::Value| table.get("harness").and_then(toml::Value::as_bool) == Some(false);
    let name = target["name"].as_str().unwrap_or_default();
    let kind = target["kind"][0].as_str().unwrap_or_default();
    match manifest.get(kind) {
        Some(toml::Value::Array(all)) => all
            .iter()
            .any(|one| one.get("name").and_then(toml::Value::as_str) == Some(name) && off(one)),
        _ if !["bin", "test", "example", "bench"].contains(&kind) => {
            manifest.get("lib").is_some_and(off)
        }
        _ => false,
    }
}

/// Whether a variable that a Rust test gets is one for its shiba test too: one that cargo or
/// its configuration sets, but not where Rust's programs and libraries are.
fn passed_on(name: &str, value: &str) -> bool {
    let not = [
        "CARGO_BIN_EXE_",
        "CARGO_MANIFEST_",
        "CARGO_TARGET_",
        "RUSTC",
        "RUSTDOC",
        "RUSTUP_",
        "RUSTFLAGS",
        "RUST_RECURSION_COUNT",
        "DYLD_",
        "LD_",
    ];
    !["PATH", "PWD", "OLDPWD", CEILING].contains(&name)
        && !not.iter().any(|start| name.starts_with(start))
        && std::env::var(name).as_deref() != Ok(value)
}

/// `work` on each of `cases`, on every core.
fn parallel<T: Sync, R: Send>(cases: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads.min(cases.len()))
            .map(|_| {
                scope.spawn(|| {
                    let mut own = Vec::new();
                    loop {
                        let at = next.fetch_add(1, Ordering::Relaxed);
                        let Some(case) = cases.get(at) else {
                            return own;
                        };
                        own.push((at, work(case)));
                    }
                })
            })
            .collect();
        let done = handles.into_iter().map(std::thread::ScopedJoinHandle::join);
        done.flat_map(|own| own.unwrap_or_else(|why| std::panic::resume_unwind(why)))
            .collect()
    });
    done.sort_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, result)| result).collect()
}

/// The crate roots of `package`, its first program before the others.
fn roots(package: &Package) -> impl Iterator<Item = &Source> {
    // A child is read before its parent.
    let all = package.sources.iter().rev();
    all.filter(|source| source.rust == source.root)
}

/// What `shibac test` calls the Rust test `name` of the crate `root`.
fn shiba_name(package: &Package, root: &Path, name: &str) -> String {
    let label = |out: &Path| match out.parent() {
        Some(dir) if dir.ends_with("src/bin") => out
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        _ => package.name.clone(),
    };
    let own = roots(package).find(|source| source.root == root);
    // The first program has the tests of the package's modules.
    let first = roots(package).next();
    let (label, module) = match own {
        Some(own) if own.path.is_empty() => (label(&own.out), None),
        Some(own) => (
            first.map_or_else(|| package.name.clone(), |first| label(&first.out)),
            own.path.first(),
        ),
        None => (package.name.clone(), None),
    };
    let call = module.map_or_else(|| name.to_string(), |module| format!("{module}::{name}"));
    format!("{label}::{call}")
}

/// `path` without `r#`.
fn plainer(path: &str) -> String {
    let parts = path.split("::");
    let parts = parts.map(|part| part.strip_prefix("r#").unwrap_or(part));
    parts.collect::<Vec<_>>().join("::")
}

/// The same, and without the `_` at the end of a name.
fn bare(path: &str) -> String {
    let path = plainer(path);
    let parts = path.split("::").map(|part| part.trim_end_matches('_'));
    parts.collect::<Vec<_>>().join("::")
}

fn count(number: usize, noun: &str) -> String {
    format!("{number} {noun}{}", if number == 1 { "" } else { "s" })
}

/// `text` without control characters, and those that hide or turn text.
fn plain(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .filter(|ch| {
            !matches!(ch, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
        .collect()
}

/// The first line of a failure, and where it was.
fn first_line(message: &str) -> String {
    // What the test printed comes after.
    let message = message.split("\n---- ").next().unwrap_or_default();
    let mut lines = message.lines().map(str::trim);
    let first = lines.find(|line| !line.is_empty()).unwrap_or_default();
    let place = message.rsplit_once(" at ").map(|(_, place)| place.trim());
    match place.filter(|at| at.contains(':') && !at.contains(char::is_whitespace)) {
        Some(at) if !first.ends_with(at) => plain(&format!("{first} at {at}")),
        _ => plain(first),
    }
}

/// The runner of each target in a cargo configuration.
fn runners(table: &mut toml::Table) -> impl Iterator<Item = (&String, &mut toml::Value)> {
    let all = table.get_mut("target").and_then(toml::Value::as_table_mut);
    let all = all.into_iter().flat_map(toml::Table::iter_mut);
    all.filter_map(|(key, target)| Some((key, target.get_mut("runner")?)))
}

/// The words of a runner in a configuration that is in `dir`: a line or a list.
fn parts(runner: &toml::Value, dir: &Path) -> Vec<String> {
    let mut parts: Vec<String> = match runner {
        toml::Value::String(line) => line.split_whitespace().map(str::to_string).collect(),
        toml::Value::Array(all) => {
            let all = all.iter().filter_map(toml::Value::as_str);
            all.map(str::to_string).collect()
        }
        _ => Vec::new(),
    };
    // Only a name with a slash is a path.
    if let Some(program) = parts.first_mut().filter(|name| name.contains(['/', '\\'])) {
        *program = dir.join(&*program).to_string_lossy().into_owned();
    }
    parts
}

/// Where cargo keeps its own files.
pub fn cargo_home() -> Option<PathBuf> {
    let home = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    home.or_else(|| Some(std::env::home_dir()?.join(".cargo")))
}

/// Where git looks for no repository, nor above.
const CEILING: &str = "GIT_CEILING_DIRECTORIES";
/// What names git's repository, or a part of it.
const GIT: [&str; 8] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

const TOOLCHAIN: [&str; 2] = ["rust-toolchain", "rust-toolchain.toml"];
const CONFIG: [&str; 2] = [".cargo/config.toml", ".cargo/config"];

/// Copy the project below `to`, and the crates `outside` it that it uses, beside links to
/// the rest of what `with` names, so that relative paths still lead there. Returns the
/// project's copy, and whether git would find a repository from the original. With `small`,
/// a project that is too big is not copied.
pub fn copied(
    source: &Path,
    small: bool,
    with: &[PathBuf],
    outside: &[PathBuf],
    to: &Path,
) -> Result<(PathBuf, bool), String> {
    let done = walked(source, small, with, outside, to, None)?;
    Ok((done.0, done.1))
}

/// [`copied`], or with `seen` the same files read and none written.
fn walked(
    source: &Path,
    small: bool,
    with: &[PathBuf],
    outside: &[PathBuf],
    to: &Path,
    seen: Option<Seen>,
) -> Result<(PathBuf, bool, Option<Seen>), String> {
    let show = |path: &Path, why: std::io::Error| format!("`{}`: {why}", path.display());
    // One in another is read with that.
    let mut with = with.to_vec();
    with.sort_unstable();
    with.dedup_by(|dir, before| dir.starts_with(before));
    // Cargo and rustup also look above the project. Cargo reads its own directory anyway.
    let home = cargo_home();
    let above: Vec<PathBuf> = (source.ancestors().skip(1))
        .flat_map(|dir| {
            let configs = CONFIG.iter().filter(|_| Some(dir.join(".cargo")) != home);
            let all = TOOLCHAIN.iter().chain(configs);
            all.map(|name| dir.join(name)).collect::<Vec<_>>()
        })
        .filter(|file| file.is_file())
        .collect();
    let parent = |file: &Path| file.parent().unwrap_or(file).to_path_buf();
    let mut base = source.parent().unwrap_or(source);
    while !(with.iter().all(|dir| dir.starts_with(base))
        && above.iter().all(|file| parent(file).starts_with(base)))
    {
        let Some(above) = base.parent() else { break };
        base = above;
    }
    let at = |path: &Path| {
        let parts = path.strip_prefix(base).unwrap_or(path).components();
        // Never the path itself, as `join` would give for a whole one.
        let parts = parts.filter(|part| matches!(part, Component::Normal(_)));
        parts.fold(to.to_path_buf(), |dir, part| dir.join(part))
    };
    let mut whole = vec![(source.to_path_buf(), at(source))];
    for dir in outside {
        whole.push((dir.clone(), at(dir)));
    }
    // One in another is copied with that.
    let copies = whole.clone();
    let within = |dir: &Path| {
        copies
            .iter()
            .any(|(own, _)| dir != own && dir.starts_with(own))
    };
    whole.retain(|(dir, _)| !within(dir));
    let mut linked = whole.clone();
    let mut room = Room {
        own: parent(to),
        small,
        link: None,
        git: source.ancestors().any(|dir| dir.join(".git").exists()),
        files: 0,
        bytes: 0,
        seen,
    };
    for (from, to) in &whole {
        room.dir(to).map_err(|why| show(to, why))?;
        duplicate(from, to, &mut linked, &mut room)?;
    }
    for file in &above {
        let new = at(file);
        room.parent(&new).map_err(|why| show(&new, why))?;
        let text = fs::read_to_string(file).map_err(|why| show(file, why))?;
        let dir = file.ancestors().nth(2).unwrap_or(file);
        let config = parent(file).ends_with(".cargo");
        let text = config
            .then_some(&text)
            .and_then(|text| rooted(text, dir))
            .unwrap_or(text);
        room.write(&new, &text).map_err(|why| show(&new, why))?;
    }
    let back = links_back(&with, &whole, &room.own)?;
    let mut links = with;
    while let Some(dir) = links.pop() {
        let new = at(&dir);
        // Cargo's own directory may be there, and a configuration in the copy is written to.
        let config = dir.ends_with(".cargo") && !above.iter().any(|file| file.starts_with(&dir));
        if whole.iter().any(|(own, _)| dir.starts_with(own)) || new.is_symlink() || config {
            continue;
        }
        if dir == room.own || dir.ends_with(".git") {
            room.git |= dir != room.own;
            continue;
        }
        if let Some(real) = back.get(&dir) {
            let real = in_copy(&linked, real).unwrap_or_else(|| at(real));
            room.parent(&new).map_err(|why| show(&new, why))?;
            room.link(&real, &new).map_err(|why| show(&dir, why))?;
            continue;
        }
        let holds = |inner: &Path| inner.starts_with(&dir);
        if whole.iter().any(|(own, _)| holds(own))
            || above.iter().chain(back.keys()).any(|file| holds(file))
        {
            // A file of `above` is written already.
            if dir.is_dir() {
                let entries = fs::read_dir(&dir).map_err(|why| show(&dir, why))?;
                links.extend(entries.flatten().map(|entry| entry.path()));
            }
            continue;
        }
        room.parent(&new).map_err(|why| show(&new, why))?;
        if dir.is_file() {
            room.take(&dir)?;
            room.file(&dir, &new).map_err(|why| show(&dir, why))?;
        } else if dir.is_dir() {
            room.link(&dir, &new).map_err(|why| show(&dir, why))?;
        }
    }
    Ok((at(source), room.git, room.seen))
}

/// The links in `with` that lead to what is copied, or to a directory with it or with such
/// a link, and where to. Nothing in `own` counts.
fn links_back(
    with: &[PathBuf],
    whole: &[(PathBuf, PathBuf)],
    own: &Path,
) -> Result<BTreeMap<PathBuf, PathBuf>, String> {
    let mut all = Vec::new();
    let mut queue = with.to_vec();
    while let Some(dir) = queue.pop() {
        if interrupted() {
            return Err("it was stopped".to_string());
        }
        if dir == own || whole.iter().any(|(from, _)| dir.starts_with(from)) {
            continue;
        }
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                queue.push(entry.path());
            } else if kind.is_symlink() {
                all.extend(physical(&entry.path()).map(|real| (entry.path(), real)));
            }
        }
    }
    let mut back = BTreeMap::new();
    loop {
        let before = back.len();
        for (path, real) in &all {
            let found = (whole.iter())
                .any(|(from, _)| real.starts_with(from) || from.starts_with(real))
                || back.keys().any(|link: &PathBuf| link.starts_with(real));
            if found && !back.contains_key(path) {
                back.insert(path.clone(), real.clone());
            }
        }
        if back.len() == before {
            return Ok(back);
        }
    }
}

/// Where the copy of `real` is, if it is in one of the directories that are copied.
fn in_copy(whole: &[(PathBuf, PathBuf)], real: &Path) -> Option<PathBuf> {
    let copy = |(from, to): &(PathBuf, PathBuf)| Some(to.join(real.strip_prefix(from).ok()?));
    whole.iter().find_map(copy)
}

/// A cargo configuration whose relative paths start at `dir`, to be read elsewhere.
fn rooted(text: &str, dir: &Path) -> Option<String> {
    let mut table: toml::Table = text.parse().ok()?;
    let whole = |path: &mut toml::Value| {
        if let toml::Value::String(path) = path {
            *path = dir.join(&*path).to_string_lossy().into_owned();
        }
    };
    if let Some(toml::Value::Table(all)) = table.get_mut("env") {
        for (_, one) in all.iter_mut() {
            if one.get("relative").and_then(toml::Value::as_bool) == Some(true) {
                if let toml::Value::Table(one) = one {
                    one.remove("relative");
                    one.get_mut("value").into_iter().for_each(whole);
                }
            }
        }
    }
    if let Some(toml::Value::Table(all)) = table.get_mut("source") {
        for (_, one) in all.iter_mut() {
            for key in ["directory", "local-registry"] {
                one.get_mut(key).into_iter().for_each(whole);
            }
        }
    }
    for (_, runner) in runners(&mut table) {
        *runner = parts(runner, dir).into();
    }
    if let Some(toml::Value::Array(all)) = table.get_mut("paths") {
        all.iter_mut().for_each(whole);
    }
    Some(table.to_string())
}

/// The most that is copied from outside the project by links, and beside them: files and bytes.
const MOST: (usize, u64) = (100_000, 1 << 30);
/// The same with the project itself, for a build script.
const MOST_OWN: (usize, u64) = (200_000, 4 << 30);

/// What was copied from there.
struct Room {
    /// The temporary directory, which is not copied.
    own: PathBuf,
    /// Whether the project's own files count too.
    small: bool,
    /// The link that was followed to here.
    link: Option<PathBuf>,
    /// Whether a `.git` was left out.
    git: bool,
    files: usize,
    bytes: u64,
    /// Where nothing is written.
    seen: Option<Seen>,
}

impl Room {
    fn dir(&mut self, new: &Path) -> std::io::Result<()> {
        match &mut self.seen {
            Some(seen) => seen.dir(new),
            None => fs::create_dir_all(new)?,
        }
        Ok(())
    }

    /// Make the directory that `new` will be in.
    fn parent(&self, new: &Path) -> std::io::Result<()> {
        match (&self.seen, new.parent()) {
            (None, Some(dir)) => fs::create_dir_all(dir),
            _ => Ok(()),
        }
    }

    fn file(&mut self, from: &Path, new: &Path) -> std::io::Result<()> {
        match &mut self.seen {
            Some(seen) => seen.file(from, new),
            None => fs::copy(from, new).map(drop),
        }
    }

    fn write(&mut self, new: &Path, text: &str) -> std::io::Result<()> {
        match &mut self.seen {
            Some(seen) => seen.text(text, new),
            None => fs::write(new, text)?,
        }
        Ok(())
    }

    fn link(&mut self, to: &Path, new: &Path) -> std::io::Result<()> {
        match &mut self.seen {
            Some(seen) => seen.link(to, new),
            None => link(to, new)?,
        }
        Ok(())
    }

    fn take(&mut self, file: &Path) -> Result<(), String> {
        self.files += 1;
        self.bytes += fs::metadata(file).map_or(0, |about| about.len());
        let most = if self.small { MOST_OWN } else { MOST };
        if self.files > most.0 || self.bytes > most.1 {
            if self.small && self.link.is_none() {
                return Err(format!(
                    "the project is too big to copy: more than {} files or {} MiB",
                    most.0,
                    most.1 >> 20
                ));
            }
            let link = self.link.as_deref().unwrap_or(file);
            return Err(format!(
                "there is too much to copy outside the project, at `{}`",
                link.display()
            ));
        }
        Ok(())
    }
}

/// Copy what is in `from` to `to`, but no build output. What a link leads to is copied too:
/// a test, or this, may write there. `whole` is each directory that is copied, with its copy.
fn duplicate(
    from: &Path,
    to: &Path,
    whole: &mut Vec<(PathBuf, PathBuf)>,
    room: &mut Room,
) -> Result<(), String> {
    let show = |path: &Path, why: std::io::Error| format!("`{}`: {why}", path.display());
    if interrupted() {
        return Err("it was stopped".to_string());
    }
    for entry in fs::read_dir(from).map_err(|why| show(from, why))? {
        let entry = entry.map_err(|why| show(from, why))?;
        let (path, name) = (entry.path(), entry.file_name());
        let kind = entry.file_type().map_err(|why| show(&path, why))?;
        let new = to.join(&name);
        // A file in a work tree or a submodule: git would find the repository by it.
        if name == ".git" || path == room.own {
            room.git |= name == ".git";
            continue;
        }
        let made = || {
            name == "target" && from.join("Cargo.toml").is_file()
                || name == "node_modules"
                || path.join("CACHEDIR.TAG").is_file()
        };
        if kind.is_dir() {
            if !made() {
                room.dir(&new).map_err(|why| show(&new, why))?;
                duplicate(&path, &new, whole, room)?;
            }
        } else if kind.is_file() {
            if room.small || room.link.is_some() {
                room.take(&path)?;
            }
            room.file(&path, &new).map_err(|why| show(&path, why))?;
        } else if let Some(real) = physical(&path).ok().filter(|_| kind.is_symlink()) {
            if real.starts_with(&room.own) {
                continue;
            }
            if let Some(copy) = in_copy(whole, &real) {
                room.link(&copy, &new).map_err(|why| show(&path, why))?;
            } else if real.is_file() {
                room.take(&path)?;
                room.file(&real, &new).map_err(|why| show(&path, why))?;
            } else if real.is_dir() && !made() {
                room.dir(&new).map_err(|why| show(&new, why))?;
                // First, so a link back to it ends here.
                whole.push((real.clone(), new.clone()));
                let first = room.link.is_none();
                room.link.get_or_insert(path);
                duplicate(&real, &new, whole, room)?;
                if first {
                    room.link = None;
                }
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn link(to: &Path, at: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(to, at)
}

#[cfg(windows)]
fn link(to: &Path, at: &Path) -> std::io::Result<()> {
    if to.is_dir() {
        std::os::windows::fs::symlink_dir(to, at)
    } else {
        std::os::windows::fs::symlink_file(to, at)
    }
}
