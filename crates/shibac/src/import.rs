//! `shibac import`: writes what `shiba_rsimport` read (docs/design/importer.md §3).

use std::fmt::Write;
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Component, Path, PathBuf};

use serde_json::{json, Value};
use shiba_diag::ErrorSink;
use shiba_pkg::{physical, resolve_in, Locked, ResolveOptions};
use shiba_rsimport::{Finding, Imported, Kind, Options, Package};
use shiba_span::SourceMap;

use crate::cli::Globals;
use crate::context::default_std;
use crate::import_tests::{self, Results};
use crate::port::{self, dir_name, slashed, Cause, Checked, Places};
use crate::report::Report;
use crate::settle;

/// `shibac import`.
#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
pub fn import(
    globals: &Globals,
    source: &Path,
    dest: &Path,
    members: &[String],
    with: &[PathBuf],
    fix: bool,
    check: bool,
    macros: bool,
    tests: bool,
) -> Report {
    let (source, dest) = match places(source, dest) {
        Ok(places) => places,
        Err(why) => return Report::usage(why),
    };
    let with = match with
        .iter()
        .map(|dir| readable(dir, &source, &dest))
        .collect()
    {
        Ok(with) => with,
        Err(why) => return Report::usage(why),
    };
    let options = Options {
        members: members.to_vec(),
        shibac: env!("CARGO_PKG_VERSION").to_string(),
        // Absolute: the manifests are written elsewhere.
        bundled: (crate::commands::bundled_dir(globals).iter())
            .filter_map(|dir| physical(dir).or_else(|_| std::path::absolute(dir)).ok())
            .collect(),
        with,
        dest: dest.clone(),
        cargo_home: import_tests::cargo_home(),
        macros: macros.then_some(crate::import_macros::run),
        builds: macros.then_some(crate::import_macros::build),
    };
    let mut imported = match shiba_rsimport::import(&source, &options) {
        Ok(imported) => imported,
        Err(shiba_rsimport::Error::Project(why)) => return Report::usage(why),
        Err(shiba_rsimport::Error::Internal(why)) => return Report::internal(why),
    };
    let std = globals.std_path.clone().or_else(default_std);
    if let Some(std) = std.as_deref().filter(|std| !std.join("src").is_dir()) {
        return Report::usage(format!("`{}` holds no `std`", std.display()));
    }
    let std = std.as_deref();
    port::hidden(&mut imported, std);
    // Beside `dest`, so the rename stays on one file system.
    let mut staging = dest.clone().into_os_string();
    staging.push(format!(".import-{}", std::process::id()));
    let staging = PathBuf::from(staging);
    let written = write(&staging, &mut imported, std)
        .and_then(|()| match resolve(&staging, &imported.packages) {
            // What such a package needs may be missing here: the check says so.
            Err(_) if imported.linked => Ok(()),
            done => done,
        })
        .and_then(|()| install(&staging, &dest));
    if let Err(why) = written {
        // This run made it: `write` refuses a directory that exists.
        if !why.foreign {
            let _ = fs::remove_dir_all(&staging);
        }
        return Report::internal(why.text);
    }
    if !check {
        return report(
            &dest,
            &imported,
            &port::unchecked(&imported, "`--no-check`"),
            None,
        );
    }
    // A compiler crash from here on leaves a whole project.
    let mut own = globals.clone();
    // A package that was there before is not asked for its script.
    own.scripts_in = (!macros).then_some(options.bundled);
    let mut checked = port::check(&dest, &imported, &own, fix);
    if settle::unlock(&dest, &mut imported, &checked) {
        checked = port::check(&dest, &imported, &own, fix);
    }
    settle::settle(&dest, &mut imported, &checked);
    if let Err(why) = write_port(&dest, &imported, Some(&checked), std, None) {
        return Report::internal(why.text);
    }
    let ran =
        tests.then(|| import_tests::run(&source, &dest, &options.with, &imported, &checked, std));
    if ran.is_some() {
        if let Err(why) = write_port(&dest, &imported, Some(&checked), std, ran.as_ref()) {
            return Report::internal(why.text);
        }
    }
    report(&dest, &imported, &checked, ran.as_ref())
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

/// A directory of `--with`, physical.
fn readable(dir: &Path, source: &Path, dest: &Path) -> Result<PathBuf, String> {
    let shown = dir.display();
    let real = physical(dir).map_err(|why| format!("`--with {shown}`: {why}"))?;
    if !real.is_dir() {
        return Err(format!("`--with {shown}` is not a directory"));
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
struct Failure {
    text: String,
    /// The staging directory is another's.
    foreign: bool,
}

fn failure(path: &Path, why: impl std::fmt::Display) -> Failure {
    Failure {
        text: format!("`{}`: {why}", path.display()),
        foreign: false,
    }
}

fn write(staging: &Path, imported: &mut Imported, std: Option<&Path>) -> Result<(), Failure> {
    fs::create_dir(staging).map_err(|why| Failure {
        foreign: true,
        ..failure(staging, why)
    })?;
    // Copied files last: one may have a name that the file system takes for a new file's.
    let (rest, first): (Vec<_>, Vec<_>) = (imported.files.iter()).partition(|file| file.copied);
    let mut same = Vec::new();
    for file in first.into_iter().chain(rest) {
        let plain = file
            .path
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
        if !plain {
            return Err(failure(&file.path, "leads out of the new project"));
        }
        let path = staging.join(&file.path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|why| failure(parent, why))?;
        }
        let made = fs::File::create_new(&path).and_then(|mut new| new.write_all(&file.contents));
        match made {
            Err(why) if why.kind() == ErrorKind::AlreadyExists => {
                if !fs::read(&path).is_ok_and(|there| there == file.contents) {
                    same.push(file.path.clone());
                }
            }
            made => made.map_err(|why| failure(&path, why))?,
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
    // The importer makes none, so it is a file of the project under some name for it.
    for package in &imported.packages {
        let script = package.dir.join(shiba_driver::BUILD_SCRIPT);
        let path = staging.join(&script);
        if path.is_file() {
            fs::remove_file(&path).map_err(|why| failure(&path, why))?;
            same.push(script);
        }
    }
    for path in same {
        let text = format!(
            "`{}` was not copied: a file of the new project has that name, or a build would run it",
            path.display()
        );
        imported.findings.push(Finding {
            kind: Kind::NotConverted,
            file: path,
            line: 0,
            text,
            within: None,
        });
    }
    write_port(staging, imported, None, std, None)
}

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
    if dest.exists() {
        // Removes only an empty directory.
        fs::remove_dir(dest).map_err(|why| failure(dest, why))?;
    }
    fs::rename(staging, dest).map_err(|why| failure(dest, why))
}

fn report(dest: &Path, imported: &Imported, checked: &[Checked], ran: Option<&Results>) -> Report {
    let mut report = Report::new();
    let mut text = String::new();
    let mut total = 0;
    for (package, checked) in imported.packages.iter().zip(checked) {
        total += checked.errors.len();
        let errors = match &checked.failed {
            Some(why) => format!("not checked: {why}"),
            None => format!("{} errors", checked.errors.len()),
        };
        let _ = writeln!(
            text,
            "imported `{}` to `{}`: {} files, {} lines, {errors}",
            package.name,
            dest.join(&package.dir).display(),
            package.files,
            package.lines
        );
    }
    if let Some(flags) = port::flags(imported) {
        let _ = writeln!(
            text,
            "crates outside the project were left out: `{flags}` uses them too"
        );
    }
    if let Some(ran) = ran {
        let _ = writeln!(text, "tests: {}", ran.summary);
    } else if imported.packages.iter().any(|package| package.tests > 0) {
        let _ = writeln!(text, "{}", port::RUN_TESTS);
    }
    let _ = writeln!(
        text,
        "`{}` says what is left to do",
        dest.join("PORT.md").display()
    );
    report.text = Some(text);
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
