//! `shibac import`: writes what `shiba_rsimport` read (docs/design/importer.md §3).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use shiba_diag::{progress, ErrorSink};
use shiba_pkg::{physical, resolve_in, Locked, ResolveOptions};
use shiba_rsimport::{shown, Finding, Imported, Kind, Options, OutFile, Package};
use shiba_span::SourceMap;

use crate::cli::Globals;
use crate::commands::printable;
use crate::context::default_std;
use crate::follow;
use crate::import_tests::{self, Results};
use crate::integers;
use crate::port::{self, dir_name, slashed, Cause, Checked, Places};
use crate::report::Report;
use crate::{notes, record, settle, stopped, waits};

/// `shibac import`.
#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
pub fn import(
    globals: &Globals,
    source: &Path,
    dest: &Path,
    members: &[String],
    with: &[PathBuf],
    copy_assets: bool,
    stand_ins: &[String],
    done: &[String],
    fix: bool,
    check: bool,
    macros: bool,
    tests: bool,
) -> Report {
    let (source, dest) = match places(source, dest) {
        Ok(places) => places,
        Err(why) => return Report::usage(why),
    };
    let mut with: Vec<PathBuf> = match with
        .iter()
        .map(|dir| readable("--with", dir, &source, &dest))
        .collect()
    {
        Ok(with) => with,
        Err(why) => return Report::usage(why),
    };
    let stand_ins = match stand_ins
        .iter()
        .map(|text| stand_in(text, &source, &dest))
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(found) => found,
        Err(why) => return Report::usage(why),
    };
    with.extend(stand_ins.iter().map(|(_, dir)| dir.clone()));
    let mut named = BTreeMap::new();
    for (name, dir) in stand_ins {
        if named.insert(name.clone(), dir).is_some() {
            return Report::usage(format!("`--use` names `{}` twice", shown(&name)));
        }
    }
    let started = Instant::now();
    if crate::cli::shows_progress(globals) {
        let steps = steps(macros, check, check && fix, tests);
        progress::begin_steps(steps, crate::cli::stderr_width());
    }
    let options = Options {
        members: members.to_vec(),
        shibac: env!("CARGO_PKG_VERSION").to_string(),
        // Absolute: the manifests are written elsewhere.
        bundled: (crate::commands::bundled_dir(globals).iter())
            .filter_map(|dir| physical(dir).or_else(|_| std::path::absolute(dir)).ok())
            .collect(),
        with,
        copy_assets,
        stand_ins: named,
        done: done.to_vec(),
        dest: dest.clone(),
        cargo_home: import_tests::cargo_home(),
        macros: macros.then_some(crate::import_macros::run),
        builds: macros.then_some(crate::import_macros::build),
    };
    let mut imported = match shiba_rsimport::import(&source, &options) {
        Ok(imported) => imported,
        Err(shiba_rsimport::Error::Project(why)) => return Report::usage(lines(&why)),
        Err(shiba_rsimport::Error::Internal(why)) => return Report::internal(lines(&why)),
    };
    let std = globals.std_path.clone().or_else(default_std);
    if let Some(std) = std.as_deref().filter(|std| !std.join("src").is_dir()) {
        return Report::usage(format!("`{}` holds no `std`", std.display()));
    }
    let std = std.as_deref();
    // First, so that nothing is written if it cannot be made.
    let temporary = std::env::temp_dir();
    let kept = match check
        .then(|| import_tests::private("shibac-import-", &temporary))
        .transpose()
    {
        Ok(kept) => kept,
        Err(why) => {
            return Report::internal(format!(
                "no folder for the check in `{}`: {why}",
                printable(&temporary.display().to_string())
            ))
        }
    };
    progress::step(WRITING, "", 0, 0);
    port::hidden(&mut imported, std);
    // Beside `dest`, so the rename stays on one file system.
    let staging = match staging(&dest) {
        Ok(staging) => staging,
        Err(why) => return Report::internal(lines(&why)),
    };
    let written = write(staging.path(), &mut imported, std, check)
        .and_then(|()| match resolve(staging.path(), &imported.packages) {
            // What such a package needs may be missing here: the check says so.
            Err(_) if imported.linked => Ok(()),
            done => done,
        })
        .and_then(|()| install(staging.path(), &dest));
    if let Err(why) = written {
        return Report::internal(lines(&why));
    }
    // It is `dest` now.
    let _ = staging.keep();
    let Some(kept) = kept else {
        waits::tell(&dest, &mut imported, &[], &BTreeSet::new());
        if let Err(why) = write_port(&dest, &imported, None, std, None) {
            return Report::internal(lines(&why));
        }
        return report(
            &dest,
            &imported,
            &port::unchecked(&imported, "`--no-check`"),
            None,
            started.elapsed(),
        );
    };
    // A compiler crash from here on leaves a whole project.
    let mut own = globals.clone();
    // A package that was there before is not asked for its script.
    let runs = macros && !port::no_sandbox(globals);
    own.scripts_in = (!runs).then_some(options.bundled);
    let (mut checked, gone) = match follow::check(&dest, kept.path(), &mut imported, &own, fix) {
        Ok(checked) => checked,
        Err(why) => return Report::internal(format!("the new files could not be changed: {why}")),
    };
    drop(kept);
    waits::tell(&dest, &mut imported, &checked, &gone);
    integers::settle(&dest, &mut checked);
    progress::step(REPORTING, "", 0, 0);
    settle::settle(&dest, &mut imported, &checked);
    notes::narrow(&dest, &mut imported, &checked);
    if let Err(why) = write_port(&dest, &imported, Some(&checked), std, None) {
        return Report::internal(lines(&why));
    }
    if tests {
        progress::step(import_tests::TESTING, "", 0, 0);
    }
    let ran = tests.then(|| {
        let bare = globals.allow_unsandboxed_build;
        import_tests::run(
            &source,
            &dest,
            &options.with,
            &imported,
            &checked,
            std,
            bare,
        )
    });
    if ran.is_some() {
        if let Err(why) = write_port(&dest, &imported, Some(&checked), std, ran.as_ref()) {
            return Report::internal(lines(&why));
        }
    }
    report(&dest, &imported, &checked, ran.as_ref(), started.elapsed())
}

const WRITING: &str = "writing the new project";
const REPORTING: &str = "writing PORT.md";

/// The steps of an import, each with about its share of the time.
#[allow(clippy::fn_params_excessive_bools)]
fn steps(macros: bool, check: bool, fix: bool, tests: bool) -> Vec<(&'static str, u32)> {
    let all = [
        (true, shiba_rsimport::READING, 2),
        (macros, shiba_rsimport::RUNNING, 3),
        (true, shiba_rsimport::CONVERTING, 12),
        (true, WRITING, 2),
        (fix, port::FIXING, 65),
        (check, port::CHECKING, 16),
        (check, REPORTING, 1),
        (tests, import_tests::TESTING, 100),
    ];
    let wanted = all.into_iter().filter(|(on, ..)| *on);
    wanted.map(|(_, label, share)| (label, share)).collect()
}

/// `text`, which may quote the project, with only its line breaks as control characters.
fn lines(text: &str) -> String {
    let all: Vec<String> = text.split('\n').map(printable).collect();
    all.join("\n")
}

/// Run the import in a second process: its exit code. `None` if it is to be run here.
pub fn apart(source: &Path, dest: &Path) -> Option<u8> {
    // What is wrong with them is said here.
    let (_, dest) = places(source, dest).ok()?;
    let beside = dest.parent().unwrap_or(Path::new("."));
    stopped::apart(&[std::env::temp_dir(), beside.to_path_buf()], |_| {})
}

/// Both directories, physical, once they are fit to use.
fn places(source: &Path, dest: &Path) -> Result<(PathBuf, PathBuf), String> {
    let shown = dest.display();
    let source = physical(source).map_err(|why| format!("`{}`: {why}", source.display()))?;
    if !source.join("Cargo.toml").is_file() {
        return Err(format!("`{}` has no `Cargo.toml`", source.display()));
    }
    // `symlink_metadata` also sees a link that leads nowhere.
    let dest = if fs::symlink_metadata(dest).is_ok() {
        let dest = physical(dest).map_err(|why| format!("`{shown}`: {why}"))?;
        let mut entries = fs::read_dir(&dest).map_err(|why| format!("`{shown}`: {why}"))?;
        if entries.next().is_some() {
            return Err(format!("`{shown}` is not empty"));
        }
        dest
    } else {
        let name = dest
            .file_name()
            .ok_or_else(|| format!("`{shown}` is not a directory name"))?;
        let parent = match dest.parent() {
            Some(parent) if parent != Path::new("") => parent,
            _ => Path::new("."),
        };
        physical(parent)
            .map_err(|why| format!("`{}`: {why}", parent.display()))?
            .join(name)
    };
    if dest.starts_with(&source) || source.starts_with(&dest) {
        return Err(format!(
            "`{}` and `{}`: one is inside the other",
            source.display(),
            dest.display()
        ));
    }
    Ok((source, dest))
}

/// The crate and the physical directory in a `CRATE=DIR` of `--use`.
fn stand_in(text: &str, source: &Path, dest: &Path) -> Result<(String, PathBuf), String> {
    let (name, dir) = (text.split_once('='))
        .filter(|(name, dir)| !name.is_empty() && !dir.is_empty())
        .ok_or_else(|| format!("`--use {}`: write it as `--use CRATE=DIR`", shown(text)))?;
    let real = readable("--use", Path::new(dir), source, dest)?;
    if !real.join(shiba_pkg::MANIFEST).is_file() {
        return Err(format!(
            "`--use {}`: the directory has no `{}`",
            shown(text),
            shiba_pkg::MANIFEST
        ));
    }
    Ok((name.to_string(), real))
}

/// A directory that `option` names, physical.
fn readable(option: &str, dir: &Path, source: &Path, dest: &Path) -> Result<PathBuf, String> {
    let shown = dir.display();
    let real = physical(dir).map_err(|why| format!("`{option} {shown}`: {why}"))?;
    if !real.is_dir() {
        return Err(format!("`{option} {shown}` is not a directory"));
    }
    // One that holds both is only where they are.
    if real.starts_with(dest) || dest.starts_with(&real) && !source.starts_with(&real) {
        return Err(format!(
            "`{shown}` and `{}`: one is inside the other",
            dest.display()
        ));
    }
    Ok(real)
}

/// Why nothing was written.
type Failure = String;

fn failure(path: &Path, why: impl std::fmt::Display) -> Failure {
    format!("`{}`: {why}", path.display())
}

/// Whether `path` is made of names alone, so that it stays in what it is joined to.
fn is_plain(path: &Path) -> bool {
    (path.components()).all(|part| matches!(part, Component::Normal(_)))
}

/// A new directory beside `dest`, to be renamed to it: others may read it as they may `dest`.
fn staging(dest: &Path) -> Result<tempfile::TempDir, Failure> {
    let parent = dest.parent().unwrap_or(Path::new("."));
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".import-");
    let name = stopped::prefix(name);
    let made = tempfile::Builder::new().prefix(&name).tempdir_in(parent);
    made.map_err(|why| failure(parent, why))
}

/// `check`: it is checked after this.
fn write(
    staging: &Path,
    imported: &mut Imported,
    std: Option<&Path>,
    check: bool,
) -> Result<(), Failure> {
    // Copied files last: one may have a name that the file system takes for a new file's.
    let (rest, first): (Vec<_>, Vec<_>) = (imported.files.iter()).partition(|file| file.copied);
    let mut same = Vec::new();
    for file in first.into_iter().chain(rest) {
        if !is_plain(&file.path) {
            return Err(failure(&file.path, "leads out of the new project"));
        }
        let path = staging.join(&file.path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|why| failure(parent, why))?;
        }
        match fs::File::create_new(&path).and_then(|mut new| new.write_all(&file.contents)) {
            Err(why) if why.kind() == ErrorKind::AlreadyExists => {
                if !fs::read(&path).is_ok_and(|there| there == file.contents) {
                    same.push(file.path.clone());
                }
            }
            made => made.map_err(|why| failure(&path, why))?,
        }
    }
    let mut unread = Vec::new();
    for (from, place) in &imported.copies {
        if !is_plain(place) {
            return Err(failure(place, "leads out of the new project"));
        }
        let path = staging.join(place);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|why| failure(parent, why))?;
        }
        let mut old = match shiba_pkg::files::open_real(from) {
            Ok(old) => old,
            Err(why) => {
                unread.push((place.clone(), why));
                continue;
            }
        };
        match fs::File::create_new(&path) {
            Err(why) if why.kind() == ErrorKind::AlreadyExists => same.push(place.clone()),
            made => {
                let copied = made.and_then(|mut new| {
                    std::io::copy(&mut old, &mut new)?;
                    // A program that the new one starts has to stay one.
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if old.metadata()?.permissions().mode() & 0o100 != 0 {
                            new.set_permissions(fs::Permissions::from_mode(0o755))?;
                        }
                    }
                    Ok(())
                });
                copied.map_err(|why| failure(&path, why))?;
            }
        }
    }
    // Last, so nothing is written through one.
    #[cfg(unix)]
    for (place, to) in &imported.links {
        let path = staging.join(place);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|why| failure(parent, why))?;
        }
        std::os::unix::fs::symlink(to, &path).map_err(|why| failure(&path, why))?;
    }
    // Any other than the converted one is a file of the project under some name for it.
    for package in &imported.packages {
        let script = package.dir.join(shiba_driver::BUILD_SCRIPT);
        let path = staging.join(&script);
        let made = |file: &OutFile| file.path == script && !file.copied;
        if path.is_file() && !imported.files.iter().any(made) {
            fs::remove_file(&path).map_err(|why| failure(&path, why))?;
            same.push(script);
        }
    }
    for path in same {
        let text = format!(
            "`{}` was not copied: a file of the new project has that name, or a build would run it",
            shown(&crate::port::slashed(&path))
        );
        imported.findings.push(Finding {
            kind: Kind::NotConverted,
            file: path,
            line: 0,
            text,
            within: None,
            is_apart: false,
            at: None,
        });
    }
    for (path, why) in unread {
        let text = format!(
            "`{}` was not copied: {why}",
            shown(&crate::port::slashed(&path))
        );
        imported.findings.push(Finding {
            kind: Kind::NotConverted,
            file: path,
            line: 0,
            text,
            within: None,
            is_apart: false,
            at: None,
        });
    }
    write_port(staging, imported, None, std, None)?;
    if check {
        let port = staging.join("PORT.md");
        let marked = fs::read_to_string(&port).and_then(|text| {
            fs::write(
                &port,
                text.replacen("\n\n", &format!("\n\n{UNFINISHED}\n\n"), 1),
            )
        });
        marked.map_err(|why| failure(&port, why))?;
    }
    Ok(())
}

/// In `PORT.md` until the check is done.
const UNFINISHED: &str =
    "**This import was stopped before its check was done.** What follows does \
                          not know of errors: remove this directory and import again.";

fn write_port(
    root: &Path,
    imported: &Imported,
    checked: Option<&[Checked]>,
    std: Option<&Path>,
    ran: Option<&Results>,
) -> Result<(), Failure> {
    let text = port::write(root, imported, checked, std, ran);
    let port = root.join("PORT.md");
    fs::write(&port, text.port).map_err(|why| failure(&port, why))?;
    let notes = root.join(record::FILE);
    let record = record::write(root, imported, checked.unwrap_or(&[]));
    fs::write(&notes, record).map_err(|why| failure(&notes, why))?;
    let rest = root.join(port::REST);
    let Some(text) = text.rest else {
        let _ = fs::remove_file(rest);
        return Ok(());
    };
    fs::write(&rest, text).map_err(|why| failure(&rest, why))
}

/// Every manifest must resolve as written, without the network.
fn resolve(staging: &Path, packages: &[Package]) -> Result<(), Failure> {
    for package in packages {
        let root = staging.join(&package.dir);
        let mut sink = ErrorSink::new();
        let mut sources = SourceMap::new();
        let options = ResolveOptions {
            locked: Locked::read(&root),
            offline: true,
        };
        if resolve_in(&root, &mut sink, &mut sources, &options).is_none() {
            let why: Vec<String> = sink.take().into_iter().map(|diag| diag.message).collect();
            // The staging directory is gone by the time this is read.
            let root = format!("{}{}", staging.display(), std::path::MAIN_SEPARATOR);
            let why = why.join("; ").replace(&root, "");
            return Err(failure(&package.dir.join("shiba.toml"), why));
        }
    }
    Ok(())
}

fn install(staging: &Path, dest: &Path) -> Result<(), Failure> {
    // Elsewhere, the new one takes the place of an empty directory.
    if cfg!(not(unix)) && dest.exists() {
        // Removes only an empty directory.
        fs::remove_dir(dest).map_err(|why| failure(dest, why))?;
    }
    fs::rename(staging, dest).map_err(|why| failure(dest, why))
}

/// `1234567` as `1,234,567`.
fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `1 place`, `1,200 places`.
fn many(number: usize, noun: &str) -> String {
    let end = if number == 1 { "" } else { "s" };
    format!("{} {noun}{end}", grouped(number))
}

/// `rows` with the first column to the left and the others to the right.
fn table(rows: &[Vec<String>]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let width = |at: usize| {
        let cells = rows.iter().filter_map(|row| row.get(at));
        cells.map(|cell| cell.chars().count()).max().unwrap_or(0)
    };
    let widths: Vec<usize> = (0..columns).map(width).collect();
    let mut text = String::new();
    for row in rows {
        for (at, cell) in row.iter().enumerate() {
            let width = widths[at];
            let _ = match at {
                0 => write!(text, "  {cell:<width$}"),
                _ => write!(text, "  {cell:>width$}"),
            };
        }
        text.push('\n');
    }
    text
}

/// What the import did and what is left, for a person.
fn summary(
    dest: &Path,
    imported: &Imported,
    checked: &[Checked],
    ran: Option<&Results>,
    time: Duration,
) -> String {
    let packages = &imported.packages;
    let was_checked = checked.iter().any(|checked| checked.failed.is_none());
    let mut text = format!(
        "imported {} to `{}` in {}\n\n",
        many(packages.len(), "package"),
        printable(&dest.display().to_string()),
        progress::elapsed(time)
    );
    let row = |cells: [&str; 5]| cells.map(str::to_string).to_vec();
    let mut rows = vec![row(["package", "files", "lines", "tests", "errors"])];
    let mut unknown = Vec::new();
    for (package, checked) in packages.iter().zip(checked) {
        let errors = match &checked.failed {
            Some(why) => {
                if was_checked {
                    unknown.push(format!(
                        "`{}` was not checked: {}",
                        package.name,
                        printable(why)
                    ));
                }
                "-".to_string()
            }
            None => grouped(checked.errors.len()),
        };
        let counts = [package.files, package.lines, package.tests].map(grouped);
        rows.push([vec![package.name.clone()], counts.to_vec(), vec![errors]].concat());
    }
    let sum = |of: fn(&Package) -> usize| packages.iter().map(of).sum::<usize>();
    let errors: usize = checked.iter().map(|checked| checked.errors.len()).sum();
    if packages.len() > 1 {
        rows.push(vec![
            "total".to_string(),
            grouped(sum(|package| package.files)),
            grouped(sum(|package| package.lines)),
            grouped(sum(|package| package.tests)),
            if was_checked {
                grouped(errors)
            } else {
                "-".to_string()
            },
        ]);
    }
    text.push_str(&table(&rows));
    text.push('\n');
    unknown.extend(port::not_run(checked).map(|line| printable(&line)));
    for line in unknown {
        let _ = writeln!(text, "{line}");
    }

    let fixes: u64 = checked.iter().map(|checked| checked.fixes).sum();
    let mut rules: BTreeMap<&str, usize> = BTreeMap::new();
    for (rule, times) in packages.iter().flat_map(|package| &package.rules) {
        // `R4` and the like are the rule names of docs/design/importer.md §5.4.
        let name = rule.split_once(' ').map_or(*rule, |(_, name)| name);
        *rules.entry(name).or_default() += times;
    }
    if fixes > 0 {
        rules.insert("`shibac fix`", usize::try_from(fixes).unwrap_or(usize::MAX));
    }
    let mut ranked: Vec<(&str, usize)> = rules.into_iter().collect();
    ranked.sort_by_key(|(_, times)| std::cmp::Reverse(*times));
    let all = ranked.iter().map(|(_, times)| times).sum();
    let most: Vec<String> = (ranked.iter().take(4))
        .map(|(name, times)| format!("{name} {}", grouped(*times)))
        .collect();
    let mut facts = vec![(
        "rewritten",
        format!("{}, most: {}", many(all, "place"), most.join(", ")),
    )];
    if most.is_empty() {
        facts.clear();
    }
    facts.push((
        "compared",
        format!(
            "{} with the Rust, {} skipped for a syntax error",
            many(sum(|package| package.compared), "function"),
            grouped(sum(|package| package.skipped))
        ),
    ));
    let causes = port::causes(imported, checked);
    let provided: BTreeSet<&String> = (packages.iter())
        .flat_map(|package| package.provided.keys())
        .collect();
    let undecided = port::undecided(imported, &causes);
    let named = |names: &[&str]| {
        let shown: Vec<String> = names
            .iter()
            .take(6)
            .map(|name| format!("`{}`", printable(name)))
            .collect();
        let more = names.len().saturating_sub(6);
        let more = if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        };
        shown.join(", ") + &more
    };
    if !provided.is_empty() {
        let count = many(provided.len(), "crate");
        facts.push(("replaced", format!("{count} by shiba packages")));
    }
    let of = |kind: Kind| {
        imported
            .findings
            .iter()
            .filter(move |found| found.kind == kind)
    };
    let ways: BTreeSet<&str> = of(Kind::Check).map(|found| found.text.as_str()).collect();
    if !ways.is_empty() {
        let places = many(of(Kind::Check).count(), "place");
        facts.push((
            "to check",
            format!(
                "{} from Rust that may matter, in {places}",
                many(ways.len(), "difference")
            ),
        ));
    }
    let left = of(Kind::NotConverted).count() + of(Kind::Manifest).count();
    if left > 0 {
        facts.push(("not converted", many(left, "item")));
    }
    if let Some(ran) = ran {
        facts.push(("tests", printable(&ran.summary)));
    }
    let width = facts.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    for (name, fact) in &facts {
        let _ = writeln!(text, "  {name:<width$}  {fact}");
    }

    let mut next = Vec::new();
    next.extend(port::macros(imported, checked));
    if let Some(again) = port::again(imported) {
        next.push(format!("crates outside the project were left out: {again}"));
    }
    if !undecided.is_empty() {
        next.push(format!(
            "replace or drop these crates: {}",
            named(&undecided)
        ));
    }
    if errors > 0 {
        next.push(format!(
            "fix {}: `shibac check --error-limit 0` in a package's directory shows them",
            many(errors, "error")
        ));
    }
    if !ways.is_empty() {
        next.push("look at the differences, under \"Check these first\" in `PORT.md`".to_string());
    }
    if ran.is_none() && was_checked && sum(|package| package.tests) > 0 {
        next.push(port::RUN_TESTS.to_string());
    }
    if !next.is_empty() {
        text.push_str("\nnext:\n");
    }
    for (at, line) in next.iter().enumerate() {
        let _ = writeln!(text, "  {}. {line}", at + 1);
    }
    let port = dest.join("PORT.md");
    let _ = writeln!(
        text,
        "\n`{}` says what is left to do; {}",
        printable(&port.display().to_string()),
        port::NOTES
    );
    text
}

fn report(
    dest: &Path,
    imported: &Imported,
    checked: &[Checked],
    ran: Option<&Results>,
    time: Duration,
) -> Report {
    let mut report = Report::new();
    let total: usize = checked.iter().map(|checked| checked.errors.len()).sum();
    report.text = Some(summary(dest, imported, checked, ran, time));
    report.artifacts = imported
        .packages
        .iter()
        .map(|package| dest.join(&package.dir).join("shiba.toml"))
        .chain([dest.join("PORT.md")])
        .map(|path| path.display().to_string())
        .collect();
    let packages: Vec<Value> = imported
        .packages
        .iter()
        .zip(checked)
        .map(|(package, checked)| {
            let programs: serde_json::Map<String, Value> = (checked.programs.iter())
                .map(|(name, count)| (name.clone(), json!(count.as_ref().ok())))
                .collect();
            let unmapped: Vec<Value> = package
                .unmapped
                .iter()
                .map(|dep| json!({"name": dep.name, "dev": dep.dev, "target": dep.target}))
                .collect();
            json!({
                "name": package.name,
                "path": dir_name(package),
                "cargo": package.cargo,
                "files": package.files,
                "lines": package.lines,
                "tests": package.tests,
                "unmapped": unmapped,
                "provided": package.provided,
                "rules": package.rules,
                "compared": package.compared,
                "skipped": package.skipped,
                "formatted": package.formatted,
                "errors": checked.failed.is_none().then_some(checked.errors.len()),
                "programs": programs,
                "fixes": checked.fixes,
                "failed": checked.failed,
            })
        })
        .collect();
    let places = Places::new(dest, imported);
    let findings: Vec<Value> = imported
        .findings
        .iter()
        .map(|found| {
            json!({
                "kind": match found.kind {
                    Kind::Check => "check",
                    Kind::NotConverted => "not_converted",
                    Kind::Manifest => "manifest",
                    Kind::Search => "search",
                },
                "file": slashed(&found.file),
                "line": found.line,
                "text": found.text,
                "shiba": places.line(found).map(|(source, line)| {
                    json!({"file": slashed(&source.out), "line": line})
                }),
            })
        })
        .collect();
    let causes: Vec<Value> = port::causes(imported, checked)
        .into_iter()
        .map(|(cause, problems)| {
            let (kind, code, text) = match cause {
                Cause::Crate(name) => ("crate", String::new(), name),
                Cause::Follows => ("follows", String::new(), String::new()),
                Cause::Other(code, text) => ("code", code, text),
            };
            json!({"kind": kind, "code": code, "text": text, "errors": problems.len()})
        })
        .collect();
    report.data = json!({
        "root": dest.display().to_string(),
        "packages": packages,
        "outside": imported.outside.iter().map(|dir| dir.display().to_string()).collect::<Vec<_>>(),
        "findings": findings,
        "errors": checked.iter().any(|checked| checked.failed.is_none()).then_some(total),
        "causes": causes,
        "tests": ran.map(|ran| &ran.data),
    });
    report
}
