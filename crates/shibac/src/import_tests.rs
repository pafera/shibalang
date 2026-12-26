//! `shibac import --run-tests`: runs the project's tests with cargo's build of a copy
//! of it, those of the new packages with `shibac test`, and compares
//! (docs/design/importer.md §5.7).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use shiba_rsimport::{Imported, Package, Source};

use crate::harness::spawn_output;
use crate::port::{code, dir_name, slashed, Checked};

/// The limit of a test, unless `SHIBA_TEST_TIMEOUT_SECS` gives one.
const TEST: Duration = Duration::from_mins(2);
/// The limit of one run of `cargo` or `shibac test`.
const WHOLE: Duration = Duration::from_hours(1);
/// How long tests are run again, alone.
const AGAIN: Duration = Duration::from_mins(10);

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
    /// Where its tests run.
    dir: PathBuf,
    cargo: String,
    libraries: Vec<PathBuf>,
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
    /// Which side failed beside other tests, and not alone.
    alone: Option<&'static str>,
}

/// Compare the tests of the packages in `dest` with those of `source`.
pub fn run(
    source: &Path,
    dest: &Path,
    with: &[PathBuf],
    imported: &Imported,
    checked: &[Checked],
    std: Option<&Path>,
) -> Results {
    let mut notes = Vec::new();
    let compared = tempfile::Builder::new()
        .prefix("shibac-tests-")
        .tempdir()
        .and_then(|dir| Ok((dir.path().canonicalize()?, dir)))
        .map_err(|why| why.to_string())
        .and_then(|(at, _dir)| {
            let run = Run {
                source,
                dest,
                imported,
                std,
                limit: crate::watchdog::hard_limit()
                    .filter(|_| std::env::var_os("SHIBA_TEST_TIMEOUT_SECS").is_some())
                    .unwrap_or(TEST),
                copy: copied(source, with, &at.join("src"))?,
                at,
            };
            Ok(run.compare(checked, &mut notes))
        });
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

struct Run<'a> {
    source: &'a Path,
    dest: &'a Path,
    imported: &'a Imported,
    std: Option<&'a Path>,
    limit: Duration,
    /// A temporary directory, canonical.
    at: PathBuf,
    /// The copy of the project in it.
    copy: PathBuf,
}

impl Run<'_> {
    fn compare(&self, checked: &[Checked], notes: &mut Vec<String>) -> Results {
        let packages = &self.imported.packages;
        let mut ready = Vec::new();
        for (package, checked) in packages.iter().zip(checked) {
            let clean = checked.failed.is_none()
                && checked.errors.is_empty()
                && checked.programs.iter().all(|(_, count)| count.is_ok());
            // `..` leads to a directory of `--with`.
            let inside = package.rust.components().next() != Some(Component::ParentDir);
            if package.tests > 0 && !(clean && inside) {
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

        let mut programs = Vec::new();
        let mut built = BTreeSet::new();
        for (package, _) in packages.iter().zip(&ready).filter(|(_, ready)| **ready) {
            if !built.insert(&package.rust) {
                continue;
            }
            match self.build(package) {
                Ok(some) => programs.extend(some),
                Err(why) => notes.push(format!(
                    "The Rust tests of `{}` were not run: {}",
                    package.cargo,
                    plain(&why)
                )),
            }
        }

        let mut cases = Vec::new();
        for program in &programs {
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
                continue;
            }
            match self.list(program) {
                Ok(tests) => cases.extend(tests.into_iter().map(|(rust, ignored)| Case {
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
                    alone: None,
                })),
                Err(why) => notes.push(format!(
                    "`{}` does not list its tests: {}",
                    code(&plain(&slashed(&program.root)), 200),
                    plain(&why)
                )),
            }
        }
        let ran = parallel(&cases, |case| match case.ran {
            Outcome::Ignored => Outcome::Ignored,
            _ => self.rust(case),
        });
        for (case, ran) in cases.iter_mut().zip(ran) {
            case.ran = ran;
        }

        let mut extra = 0;
        for (at, package) in packages.iter().enumerate() {
            if !cases.iter().any(|case| case.package == at) {
                continue;
            }
            let found = match self.shiba(at, None) {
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
            let bare: HashMap<String, &String> =
                found.keys().map(|name| (bare(name), name)).collect();
            let mut known = BTreeSet::new();
            for case in cases.iter_mut().filter(|case| case.package == at) {
                let name = (found.get_key_value(&case.shiba).map(|(name, _)| name))
                    .or_else(|| bare.get(&self::bare(&case.shiba)).copied());
                if let Some(name) = name {
                    known.insert(name);
                    case.new = Some(found[name].clone());
                    case.shiba.clone_from(name);
                }
            }
            extra += found.len() - known.len();
        }
        let late = self.again(&mut cases);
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
        self.results(&cases, extra, notes)
    }

    /// Run each test that failed on one side once more, alone. Returns how many there was
    /// no time for.
    fn again(&self, cases: &mut [Case<'_>]) -> usize {
        let started = Instant::now();
        let mut late = 0;
        for case in cases {
            let failed = |outcome: &Outcome| matches!(outcome, Outcome::Failed(_));
            let before = (failed(&case.ran), case.new.as_ref().is_some_and(failed));
            if case.ran == Outcome::Ignored || before == (false, false) {
                continue;
            }
            if started.elapsed() > AGAIN {
                late += 1;
                continue;
            }
            case.ran = self.rust(case);
            let runs = case
                .new
                .as_ref()
                .is_some_and(|new| *new != Outcome::Ignored);
            // Nothing to learn where both fail.
            if runs && !(failed(&case.ran) && before.1) {
                if let Ok(found) = self.shiba(case.package, Some(&case.shiba)) {
                    case.new = found.get(&case.shiba).cloned().or(case.new.take());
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

    /// Cargo's test programs of `package`.
    fn build(&self, package: &Package) -> Result<Vec<Program>, String> {
        let dir = self.copy.join(&package.rust);
        let mut cargo = Command::new("cargo");
        cargo
            .args(["test", "--no-run", "--tests", "--no-fail-fast"])
            .arg("--message-format=json-render-diagnostics")
            .current_dir(&dir)
            .env("CARGO_TARGET_DIR", self.at.join("target"))
            .env("CARGO_TERM_COLOR", "never");
        let mut above = package.rust.ancestors();
        if above.any(|dir| self.source.join(dir).join("Cargo.lock").is_file()) {
            cargo.arg("--locked");
        }
        if let Some(features) = &package.defaults {
            cargo.args(["--no-default-features", "--features", &features.join(",")]);
        }
        let (output, late) = spawn_output(cargo, Some(WHOLE)).map_err(|why| match why.kind() {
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
        let text = String::from_utf8_lossy(&output.stdout);
        let mut libraries = vec![
            self.at.join("target/debug/deps"),
            self.at.join("target/debug"),
        ];
        let mut programs = Vec::new();
        for line in text.lines() {
            let Ok(message) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            for path in message["linked_paths"].as_array().into_iter().flatten() {
                let path = path.as_str().unwrap_or_default();
                let path = path.split_once('=').map_or(path, |(_, path)| path);
                // Cargo passes on only its own output.
                libraries.extend(Some(PathBuf::from(path)).filter(|at| at.starts_with(&self.at)));
            }
            if message["profile"]["test"] != true {
                continue;
            }
            let path = message["target"]["src_path"].as_str().map(Path::new);
            let root = path.and_then(|path| path.strip_prefix(&self.copy).ok());
            if let (Some(exe), Some(root)) = (message["executable"].as_str(), root) {
                programs.push(Program {
                    exe: exe.into(),
                    root: root.to_path_buf(),
                    dir: dir.clone(),
                    cargo: package.cargo.clone(),
                    libraries: Vec::new(),
                });
            }
        }
        for program in &mut programs {
            program.libraries.clone_from(&libraries);
        }
        Ok(programs)
    }

    /// `program` in the environment that cargo would give it.
    fn command(&self, program: &Program) -> Command {
        let mut command = Command::new(&program.exe);
        command
            .current_dir(&program.dir)
            .env("CARGO", "cargo")
            .env("CARGO_MANIFEST_DIR", &program.dir)
            .env("CARGO_PKG_NAME", &program.cargo);
        let name = match std::env::consts::OS {
            "macos" => "DYLD_FALLBACK_LIBRARY_PATH",
            "windows" => "PATH",
            _ => "LD_LIBRARY_PATH",
        };
        let old = std::env::var_os(name).unwrap_or_default();
        let mut paths = program.libraries.clone();
        paths.extend(std::env::split_paths(&old).filter(|path| path != Path::new("")));
        if cfg!(target_os = "macos") && old.is_empty() {
            // What an unset variable stands for.
            paths.extend(["/usr/local/lib", "/usr/lib"].map(PathBuf::from));
        }
        if let Ok(all) = std::env::join_paths(paths) {
            command.env(name, all);
        }
        static SET: OnceLock<Vec<(String, String)>> = OnceLock::new();
        command.envs(SET.get_or_init(|| configured(&self.copy)).iter().cloned());
        command
    }

    /// The tests in `program`, and whether each is ignored.
    fn list(&self, program: &Program) -> Result<Vec<(String, bool)>, String> {
        let names = |more: &[&str]| {
            let mut command = self.command(program);
            command.args(["--list", "--format", "terse"]).args(more);
            let (output, late) =
                spawn_output(command, Some(self.limit)).map_err(|why| why.to_string())?;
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
        match spawn_output(command, Some(self.limit)) {
            Ok((output, false)) if output.status.success() => Outcome::Passed,
            Ok((_, late)) => Outcome::Failed(if late { "timed out" } else { "" }.to_string()),
            Err(why) => Outcome::Failed(why.to_string()),
        }
    }

    /// What `shibac test` says of the package's tests, or of the one named `only`.
    fn shiba(&self, at: usize, only: Option<&str>) -> Result<BTreeMap<String, Outcome>, String> {
        let own = std::env::current_exe().map_err(|why| why.to_string())?;
        let mut command = Command::new(own);
        command
            .args(["test", "--json", "--offline", "--no-daemon", "--target-dir"])
            .arg(self.at.join("shiba").join(at.to_string()))
            .current_dir(self.dest.join(&self.imported.packages[at].dir))
            .env("SHIBA_TEST_TIMEOUT_SECS", self.limit.as_secs().to_string());
        if let Some(std) = self.std {
            command.arg("--std-path").arg(std);
        }
        if let Some(name) = only {
            command.args(["--exact", "--", name]);
        }
        let (output, late) = spawn_output(command, Some(WHOLE)).map_err(|why| why.to_string())?;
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
        let mut found = BTreeMap::new();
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
            if !name.starts_with("doc ") {
                found.insert(name.to_string(), outcome);
            }
        }
        Ok(found)
    }

    fn results(&self, cases: &[Case<'_>], extra: usize, notes: &[String]) -> Results {
        let packages = &self.imported.packages;
        let (mut same, mut both, mut ignored, mut fixed) = (0, 0, 0, 0);
        let mut lines = Vec::new();
        let mut differ = Vec::new();
        let mut alone = Vec::new();
        for case in cases {
            let package = &packages[case.package];
            let rust = code(&plain(&case.rust), 200);
            let shown = format!("`{}`: `{rust}`", package.name);
            let kind = match (&case.ran, &case.new) {
                (Outcome::Ignored, _) => {
                    ignored += 1;
                    continue;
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
            let text = match &case.new {
                Some(Outcome::Failed(why)) => first_line(why),
                _ => String::new(),
            };
            if case.ran == Outcome::Passed {
                let mut out = format!("- {shown} {kind}");
                if let Some(file) = &file {
                    let line = line.map(|line| format!(":{line}")).unwrap_or_default();
                    out.push_str(&format!(", `{}{line}`", code(&plain(file), 200)));
                }
                if !text.is_empty() {
                    out.push_str(&format!(": `{}`", code(&text, 200)));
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
        }
        let mut all = vec![format!("- {summary}.")];
        all.extend(notes.iter().map(|note| format!("- {note}.")));
        all.extend(lines);
        if !notes.is_empty() {
            summary.push_str("; not all were run");
        }
        Results {
            data: json!({
                "compared": cases.len(),
                "same": same,
                "differ": wrong,
                "only_rust_fails": fixed,
                "both_fail": both,
                "ignored": ignored,
                "only_shiba": extra,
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
            .max_by_key(|source| depth(source));
        let Some(source) = best else {
            return (None, None);
        };
        let text = fs::read_to_string(self.dest.join(&source.out)).unwrap_or_default();
        let mut lines = text.lines().enumerate();
        let mut find = |word: &str, name: &str| {
            lines.find_map(|(at, line)| {
                let (_, rest) = line.split_once(word)?;
                let end = rest.find(|ch: char| !(ch.is_alphanumeric() || "_#".contains(ch)));
                (bare(&rest[..end.unwrap_or(rest.len())]) == bare(name)).then_some(at + 1)
            })
        };
        // A module put into its parent is a `mod` there.
        let from = if source.inlined { 0 } else { depth(source) };
        for module in &modules[from..] {
            find("mod ", module);
        }
        (Some(slashed(&source.out)), find("fn ", name))
    }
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
    if call.starts_with(&format!("{label}::")) {
        call
    } else {
        format!("{label}::{call}")
    }
}

/// `path` without what tells a reserved word from a name.
fn bare(path: &str) -> String {
    let parts = path.split("::");
    let parts = parts.map(|part| part.trim_start_matches("r#").trim_end_matches('_'));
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

/// Copy the project below `to`, beside links to what `with` names, so that its relative
/// paths still lead there. Returns the copy's directory.
fn copied(source: &Path, with: &[PathBuf], to: &Path) -> Result<PathBuf, String> {
    let mut base = source.parent().unwrap_or(source);
    while let Some(above) =
        (base.parent()).filter(|_| !with.iter().all(|dir| dir.starts_with(base)))
    {
        base = above;
    }
    let at = |path: &Path| to.join(path.strip_prefix(base).unwrap_or(path));
    let show = |path: &Path, why: std::io::Error| format!("`{}`: {why}", path.display());
    let copy = at(source);
    fs::create_dir_all(&copy).map_err(|why| show(&copy, why))?;
    duplicate(source, &copy, &(source, &copy))?;
    let mut links = with.to_vec();
    while let Some(dir) = links.pop() {
        if dir == source || dir.starts_with(source) || at(&dir).is_symlink() {
            continue;
        }
        if source.starts_with(&dir) {
            let entries = fs::read_dir(&dir).map_err(|why| show(&dir, why))?;
            links.extend(entries.flatten().map(|entry| entry.path()));
            continue;
        }
        let new = at(&dir);
        if let Some(above) = new.parent() {
            fs::create_dir_all(above).map_err(|why| show(above, why))?;
        }
        link(&dir, &new).map_err(|why| show(&dir, why))?;
    }
    // Cargo and rustup also look above the project.
    for name in [
        "rust-toolchain",
        "rust-toolchain.toml",
        ".cargo/config.toml",
    ] {
        let mut above = source.ancestors().skip(1);
        let home = std::env::home_dir();
        let found = above.find(|dir| Some(*dir) != home.as_deref() && dir.join(name).is_file());
        let new = to.join(name);
        if let Some(dir) = found.filter(|_| !new.exists()) {
            if let Some(above) = new.parent() {
                fs::create_dir_all(above).map_err(|why| show(above, why))?;
            }
            fs::copy(dir.join(name), &new).map_err(|why| show(&new, why))?;
        }
    }
    Ok(copy)
}

/// Copy what is in `from` to `to`, but no build output. `whole` is the project and its copy.
fn duplicate(from: &Path, to: &Path, whole: &(&Path, &Path)) -> Result<(), String> {
    let show = |path: &Path, why: std::io::Error| format!("`{}`: {why}", path.display());
    for entry in fs::read_dir(from).map_err(|why| show(from, why))? {
        let entry = entry.map_err(|why| show(from, why))?;
        let (path, name) = (entry.path(), entry.file_name());
        let kind = entry.file_type().map_err(|why| show(&path, why))?;
        let new = to.join(&name);
        if kind.is_dir() {
            let made = name == "target" && from.join("Cargo.toml").is_file()
                || name == "node_modules"
                || name == ".git"
                || path.join("CACHEDIR.TAG").is_file();
            if !made {
                fs::create_dir_all(&new).map_err(|why| show(&new, why))?;
                duplicate(&path, &new, whole)?;
            }
        } else if kind.is_file() {
            fs::copy(&path, &new).map_err(|why| show(&path, why))?;
        } else if let Ok(real) = path.canonicalize() {
            // A link into the project leads into the copy: a test may write there.
            let real = match real.strip_prefix(whole.0) {
                Ok(inside) => whole.1.join(inside),
                Err(_) => real,
            };
            if kind.is_symlink() {
                link(&real, &new).map_err(|why| show(&path, why))?;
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

/// The variables that `[env]` of the project's cargo configuration sets.
fn configured(copy: &Path) -> Vec<(String, String)> {
    let text = fs::read_to_string(copy.join(".cargo/config.toml")).unwrap_or_default();
    let table: toml::Table = text.parse().unwrap_or_default();
    let all = table.get("env").and_then(toml::Value::as_table);
    let mut set = Vec::new();
    for (name, value) in all.into_iter().flatten() {
        let is = |key: &str| value.get(key).and_then(toml::Value::as_bool) == Some(true);
        let text = value.as_str().or_else(|| value.get("value")?.as_str());
        let Some(text) = text.filter(|_| is("force") || std::env::var_os(name).is_none()) else {
            continue;
        };
        let text = if is("relative") {
            copy.join(text).to_string_lossy().into_owned()
        } else {
            text.to_string()
        };
        set.push((name.clone(), text));
    }
    set
}
