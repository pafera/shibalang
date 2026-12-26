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
use shiba_rsimport::{Imported, Package, Source};

use crate::harness::{interrupted, outlive_signals, outlive_signals_end, spawn_output, Ran};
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
    env: BTreeMap<String, String>,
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
    // A signal ends what runs first, then this.
    outlive_signals();
    let mut notes = Vec::new();
    let made = tempfile::Builder::new().prefix("shibac-tests-").tempdir();
    let compared = made.map_err(|why| why.to_string()).and_then(|made| {
        let run = made
            .path()
            .canonicalize()
            .map_err(|why| why.to_string())
            .and_then(|at| {
                let near = |package: &Package| {
                    let dir = source.join(&package.rust).canonicalize().ok()?;
                    (!dir.starts_with(source)).then_some(dir)
                };
                let outside: Vec<PathBuf> = imported.packages.iter().filter_map(near).collect();
                let run = Run {
                    source,
                    dest,
                    imported,
                    std,
                    limit: crate::watchdog::hard_limit()
                        .filter(|_| std::env::var_os("SHIBA_TEST_TIMEOUT_SECS").is_some())
                        .unwrap_or(TEST),
                    copy: copied(source, with, &outside, &at.join("src"))?,
                    at,
                };
                Ok(run.compare(checked, &mut notes))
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
            if let Ok(about) = entry.metadata() {
                let mut mode = about.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                mode.set_readonly(false);
                let _ = fs::set_permissions(entry.path(), mode);
            }
        }
    }
    fs::remove_dir_all(dir)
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
                Ok((some, own)) => {
                    programs.extend(some);
                    notes.extend(own.iter().map(|root| {
                        format!(
                            "`{}` has a harness of its own (`harness = false`): it was not run",
                            code(&plain(&slashed(root)), 200)
                        )
                    }));
                }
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
                    clash: false,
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
            let Some(program) = cases.iter().find(|case| case.package == at) else {
                continue;
            };
            let found = match self.shiba(at, program.program, None) {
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
            extra += left;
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

    /// Run each test that failed on one side once more there, alone. Where it passed it is
    /// not run again: it may not find things as it did. Returns how many there was no time for.
    fn again(&self, cases: &mut [Case<'_>]) -> usize {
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
                let found = self.shiba(case.package, case.program, Some(&case.shiba));
                if found.is_ok_and(|found| found.all.get(&case.shiba) == Some(&Outcome::Passed)) {
                    case.new = Some(Outcome::Passed);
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

    /// What `cargo` prints.
    fn cargo(&self, mut cargo: Command) -> Result<String, String> {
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
    fn build(&self, package: &Package) -> Result<(Vec<Program>, Vec<PathBuf>), String> {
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
        let ways = tempfile::tempdir_in(&self.at).map_err(|why| why.to_string())?;
        let own = std::env::current_exe().map_err(|why| why.to_string())?;
        let runner =
            [&own, Path::new(RUNNER), ways.path()].map(|part| part.to_string_lossy().into());
        let runner = toml::Value::Array(runner.map(toml::Value::String).into());

        let mut cargo = Command::new("cargo");
        cargo
            .args(["test", "--tests", "--no-fail-fast", "-p", &id])
            .arg("--message-format=json-render-diagnostics")
            // The second is for a `build.target`.
            .args(["--config", &format!("target.{host}.runner={runner}")])
            .args(["--config", &format!("target.'cfg(all())'.runner={runner}")])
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
            .envs(&program.env);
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

    /// What `shibac test` says of the package's tests, or of the one named `only`. They
    /// get the variables that `program` gets from cargo.
    fn shiba(&self, at: usize, program: &Program, only: Option<&str>) -> Result<Found, String> {
        let own = std::env::current_exe().map_err(|why| why.to_string())?;
        let dir = self.dest.join(&self.imported.packages[at].dir);
        let mut command = Command::new(own);
        command
            .args(["test", "--json", "--offline", "--no-daemon", "--target-dir"])
            .arg(self.at.join("shiba").join(at.to_string()))
            .current_dir(&dir)
            .envs(
                program
                    .env
                    .iter()
                    .filter(|(name, value)| passed_on(name, value)),
            )
            .env("CARGO_MANIFEST_DIR", &dir)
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

/// The results of `shibac test` by name, and the names that several tests have.
#[derive(Default)]
struct Found {
    all: BTreeMap<String, Outcome>,
    twice: BTreeSet<String>,
}

/// Give each case of the package `at` its test in `found`: by its name, else without `r#`,
/// else without the `_` that a reserved word was given. Returns how many tests are left.
fn matched(cases: &mut [Case<'_>], at: usize, found: &Found) -> usize {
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
    left.len()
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
        "RUST",
        "DYLD_",
        "LD_",
    ];
    name != "PATH"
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

const TOOLCHAIN: [&str; 2] = ["rust-toolchain", "rust-toolchain.toml"];
const CONFIG: [&str; 2] = [".cargo/config.toml", ".cargo/config"];

/// Copy the project below `to`, and the crates `outside` it that it uses, beside links to
/// the rest of what `with` names, so that relative paths still lead there. Returns the
/// project's copy.
fn copied(
    source: &Path,
    with: &[PathBuf],
    outside: &[PathBuf],
    to: &Path,
) -> Result<PathBuf, String> {
    let show = |path: &Path, why: std::io::Error| format!("`{}`: {why}", path.display());
    // Cargo and rustup also look above the project. Cargo reads its own directory anyway.
    let home = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    let home = home.or_else(|| Some(std::env::home_dir()?.join(".cargo")));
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
    for (from, to) in &whole {
        fs::create_dir_all(to).map_err(|why| show(to, why))?;
        duplicate(from, to, &whole)?;
    }
    for file in &above {
        let new = at(file);
        fs::create_dir_all(parent(&new)).map_err(|why| show(&new, why))?;
        let text = fs::read_to_string(file).map_err(|why| show(file, why))?;
        let dir = file.ancestors().nth(2).unwrap_or(file);
        let config = parent(file).ends_with(".cargo");
        let text = config
            .then_some(&text)
            .and_then(|text| rooted(text, dir))
            .unwrap_or(text);
        fs::write(&new, text).map_err(|why| show(&new, why))?;
    }
    let mut links = with.to_vec();
    while let Some(dir) = links.pop() {
        let new = at(&dir);
        if whole.iter().any(|(own, _)| dir.starts_with(own)) || new.is_symlink() {
            continue;
        }
        let holds = |inner: &Path| inner.starts_with(&dir);
        if whole.iter().any(|(own, _)| holds(own)) || above.iter().any(|file| holds(file)) {
            // A file of `above` is written already.
            if dir.is_dir() {
                let entries = fs::read_dir(&dir).map_err(|why| show(&dir, why))?;
                links.extend(entries.flatten().map(|entry| entry.path()));
            }
            continue;
        }
        fs::create_dir_all(parent(&new)).map_err(|why| show(&new, why))?;
        link(&dir, &new).map_err(|why| show(&dir, why))?;
    }
    Ok(at(source))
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
    if let Some(toml::Value::Array(all)) = table.get_mut("paths") {
        all.iter_mut().for_each(whole);
    }
    Some(table.to_string())
}

/// Copy what is in `from` to `to`, but no build output. `whole` is each directory that is
/// copied, with its copy.
fn duplicate(from: &Path, to: &Path, whole: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let show = |path: &Path, why: std::io::Error| format!("`{}`: {why}", path.display());
    if interrupted() {
        return Err("it was stopped".to_string());
    }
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
            // A link into what is copied leads into the copy: a test may write there.
            let copy =
                |(from, to): &(PathBuf, PathBuf)| Some(to.join(real.strip_prefix(from).ok()?));
            if kind.is_symlink() {
                let real = whole.iter().find_map(copy).unwrap_or(real);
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
