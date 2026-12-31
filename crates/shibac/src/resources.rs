//! `[resources]` of the root package: copied beside its programs by `build` and `run`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};

use shiba_diag::{codes, Diagnostic};
use shiba_pkg::Resource;
use shiba_span::Span;

use crate::context::Context;
use crate::report::{Report, Status};

/// Folders that a build has in the output folder.
const BUILD_FOLDERS: [&str; 9] = [
    "bin",
    "build",
    "check-test",
    "cimport",
    "cpp",
    "ffi",
    "incremental",
    "python",
    "tests",
];

/// A file to have beside the program.
pub struct Copy {
    from: PathBuf,
    meta: Metadata,
    /// From the output folder.
    place: PathBuf,
    span: Span,
}

/// Why there is none, and where in `shiba.toml`.
type Refused = (Span, String);

/// What `[resources]` names. Nothing is copied yet, so that an error comes before the build.
#[allow(clippy::result_large_err)]
pub fn plan(ctx: &Context) -> Result<Vec<Copy>, Report> {
    let resources = &ctx.root_package().manifest.resources;
    if resources.is_empty() || ctx.script.is_some() {
        return Ok(Vec::new());
    }
    find(ctx, resources).map_err(|refused| error(ctx, refused))
}

/// Copy the files that are new or changed.
#[allow(clippy::result_large_err)]
pub fn copy(ctx: &Context, plan: &[Copy]) -> Result<(), Report> {
    if plan.is_empty() {
        return Ok(());
    }
    let _alone = crate::target_lock::hold(&ctx.out_dir);
    let mut folders = BTreeSet::new();
    for one in plan {
        let place = ctx.out_dir.join(&one.place);
        folder(&ctx.out_dir, &one.place, &mut folders)
            .and_then(|()| put(one, &ctx.out_dir))
            .map_err(|why| {
                let (from, to) = (one.from.display(), place.display());
                error(
                    ctx,
                    (one.span, format!("cannot copy `{from}` to `{to}`: {why}")),
                )
            })?;
    }
    Ok(())
}

fn error(ctx: &Context, (span, why): Refused) -> Report {
    let mut report = Report {
        status: Status::Errors,
        ..Report::new()
    };
    let path = ctx.root.join(shiba_pkg::MANIFEST);
    let text = fs::read_to_string(&path).unwrap_or_default();
    // It may have changed since it was read.
    let is_there =
        text.is_char_boundary(span.lo as usize) && text.is_char_boundary(span.hi as usize);
    let file = report.sources.add_file(&path, text);
    let span = if is_there {
        Span::new(file, span.lo, span.hi)
    } else {
        Span::new(file, 0, 0)
    };
    (report.diagnostics).push(Diagnostic::error(codes::E1022, span, why));
    report.base = Some(ctx.root.clone());
    report
}

fn find(ctx: &Context, resources: &[Resource]) -> Result<Vec<Copy>, Refused> {
    let target = ctx.target.to_string();
    let exe = if ctx.target.operating_system == target_lexicon::OperatingSystem::Windows {
        ".exe"
    } else {
        ""
    };
    let mut search = Search {
        root: shiba_pkg::physical(&ctx.root).unwrap_or_else(|_| ctx.root.clone()),
        built: shiba_pkg::physical(&ctx.target_dir.join("shiba")).ok(),
        found: Vec::new(),
    };
    let mut copies = Vec::new();
    for one in resources {
        // Checked with the names of this target: they, not the text, say where a file goes.
        let from = Resource::source(&one.from, &target, exe).map_err(|why| (one.from_span, why))?;
        let to = Resource::place(&one.to, &target, exe).map_err(|why| (one.to_span, why))?;
        search
            .all(&from)
            .map_err(|why| (one.from_span, format!("`{}` {why}", from.join("/"))))?;
        let folder: PathBuf = to.iter().collect();
        let is_folder = Resource::is_folder(&one.to);
        for file in search.found.drain(..) {
            // A file by its own name; what is in a folder has a path below that.
            let place = match file.below {
                Some(below) => folder.join(below),
                None if is_folder => folder.join(file.path.file_name().unwrap_or_default()),
                None => folder.clone(),
            };
            only_names(&place).map_err(|why| (one.to_span, why.to_string()))?;
            copies.push(Copy {
                from: file.path,
                meta: file.meta,
                place,
                span: one.to_span,
            });
        }
    }
    distinct(ctx, copies)
}

/// `path` as a file system that ignores case has it.
fn key(path: &Path) -> String {
    let parts: Vec<_> = (path.iter()).map(|part| part.to_string_lossy()).collect();
    parts.join("/").to_lowercase()
}

/// `copies` without those that are there twice, if no two are in each other's way or in that of
/// the build.
fn distinct(ctx: &Context, copies: Vec<Copy>) -> Result<Vec<Copy>, Refused> {
    let manifest = &ctx.root_package().manifest;
    let is_wasm = ctx.target.architecture == target_lexicon::Architecture::Wasm32;
    let end_of_program = match ctx.target.operating_system {
        target_lexicon::OperatingSystem::Windows => ".exe",
        _ if is_wasm => ".wasm",
        _ => "",
    };
    let names =
        std::iter::once(&manifest.package.name).chain(manifest.bins.iter().map(|bin| &bin.name));
    let programs: BTreeSet<String> = (names.clone())
        .map(|name| format!("{name}{end_of_program}").to_lowercase())
        .collect();
    let bins: BTreeSet<String> = names
        .map(|name| format!("bin/{name}").to_lowercase())
        .collect();
    let mut taken: BTreeMap<String, Copy> = BTreeMap::new();
    for one in copies {
        let place = key(&one.place);
        let shown = one.place.display();
        let first = place.split('/').next().unwrap_or_default();
        let second: Vec<&str> = place.split('/').take(2).collect();
        if programs.contains(first) {
            return Err((
                one.span,
                format!("`{shown}` would overwrite the program `{first}`"),
            ));
        }
        let is_part = [".panic.o", ".pdb"].iter().any(|end| {
            place
                .strip_suffix(end)
                .is_some_and(|name| programs.contains(&format!("{name}{end_of_program}")))
        });
        if is_part
            || BUILD_FOLDERS.contains(&&*place)
            || ["check-test", "incremental", "lock-stamps.json"].contains(&first)
            || bins.contains(&second.join("/"))
        {
            let why = format!("`{shown}` is a name that the build itself uses beside the program");
            return Err((one.span, why));
        }
        match taken.get(&place) {
            Some(other) if is_same(&other.from, &one.from) => {}
            Some(other) => {
                let (a, b) = (other.from.display(), one.from.display());
                let why = format!("both `{a}` and `{b}` would be `{shown}` beside the program");
                return Err((one.span, why));
            }
            None => {
                taken.insert(place, one);
            }
        }
    }
    for (place, one) in &taken {
        let mut above = place.match_indices('/').map(|(at, _)| &place[..at]);
        if let Some(file) = above.find_map(|dir| taken.get(dir)) {
            let (dir, from) = (file.place.display(), file.from.display());
            let why = format!("`{dir}` beside the program would be a folder and the file `{from}`");
            return Err((one.span, why));
        }
    }
    Ok(taken.into_values().collect())
}

fn is_same(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

struct Found {
    path: PathBuf,
    meta: Metadata,
    /// Its path below the folder that was named; none for a file that was named itself.
    below: Option<PathBuf>,
}

struct Search {
    /// The package, physical.
    root: PathBuf,
    /// Where builds go.
    built: Option<PathBuf>,
    found: Vec<Found>,
}

impl Search {
    /// Finds the files of `from`, a path or a pattern in the package. The error goes on after
    /// that name.
    fn all(&mut self, from: &[String]) -> Result<(), String> {
        let parts: Vec<&str> = from.iter().map(String::as_str).collect();
        let fixed = parts.iter().take_while(|part| !part.contains('*')).count();
        let (base, pattern) = parts.split_at(fixed);
        let path = self.root.join(base.iter().collect::<PathBuf>());
        let real = self.real(&path)?;
        let meta = fs::metadata(&real).map_err(|why| format!("cannot be read: {why}"))?;
        if meta.is_dir() {
            let pattern = if pattern.is_empty() { &["**"] } else { pattern };
            self.below(&path, &mut vec![real], Path::new(""), pattern)?;
            if self.found.is_empty() && fixed < parts.len() {
                return Err("matches no file of the package".to_string());
            }
            Ok(())
        } else if !pattern.is_empty() {
            Err("matches no file of the package".to_string())
        } else if meta.is_file() {
            self.found.push(Found {
                path,
                meta,
                below: None,
            });
            Ok(())
        } else {
            Err("is no file and no folder".to_string())
        }
    }

    /// Where `path` leads, if that is in the package and not made by a build.
    fn real(&self, path: &Path) -> Result<PathBuf, String> {
        let real = shiba_pkg::physical(path).map_err(|why| match why.kind() {
            io::ErrorKind::NotFound => {
                let name = path.strip_prefix(&self.root).unwrap_or(path);
                format!("is not there: the package has no `{}`", name.display())
            }
            _ => format!("cannot be read: {why}"),
        })?;
        if !real.starts_with(&self.root) {
            return Err(format!(
                "leaves the package: a symbolic link leads to `{}`",
                real.display()
            ));
        }
        if (self.built.as_ref()).is_some_and(|built| real.starts_with(built)) {
            return Err(format!(
                "has a folder that a build makes, `{}`",
                real.display()
            ));
        }
        Ok(real)
    }

    /// The files in `dir` that `pattern` matches. `reals` has the physical path of `dir` last,
    /// and those of the folders on the way there before it.
    fn below(
        &mut self,
        dir: &Path,
        reals: &mut Vec<PathBuf>,
        below: &Path,
        pattern: &[&str],
    ) -> Result<(), String> {
        let (first, rest) = pattern.split_first().expect("a pattern");
        let is_deep = *first == "**";
        if is_deep && !rest.is_empty() {
            self.below(dir, reals, below, rest)?;
        }
        let failed = |why: io::Error| format!("cannot be read: `{}`: {why}", dir.display());
        for entry in fs::read_dir(dir).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let name = entry.file_name();
            if !is_deep && !matches(&name.to_string_lossy(), first) {
                continue;
            }
            let (path, below) = (dir.join(&name), below.join(&name));
            let mut kind = entry.file_type().map_err(failed)?;
            let mut real = None;
            if kind.is_symlink() {
                let to = self.real(&path)?;
                kind = fs::metadata(&to).map_err(failed)?.file_type();
                if kind.is_dir() && reals.iter().any(|above| above.starts_with(&to)) {
                    return Err(format!(
                        "has a link to a folder that it is in, `{}`",
                        path.display()
                    ));
                }
                real = Some(to);
            }
            if kind.is_dir() && (is_deep || !rest.is_empty()) {
                let real = match real {
                    Some(real) => real,
                    None => self.real(&reals.last().expect("a folder").join(&name))?,
                };
                reals.push(real);
                let pattern = if is_deep { pattern } else { rest };
                self.below(&path, reals, &below, pattern)?;
                reals.pop();
            } else if kind.is_file() && rest.is_empty() {
                let meta = fs::metadata(&path).map_err(failed)?;
                self.found.push(Found {
                    path,
                    meta,
                    below: Some(below),
                });
            }
        }
        Ok(())
    }
}

/// Whether `name` is `pattern`, where each `*` stands for any text.
fn matches(name: &str, pattern: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return name == pattern;
    };
    let Some(mut name) = name.strip_prefix(start) else {
        return false;
    };
    let mut parts: Vec<&str> = rest.split('*').collect();
    let end = parts.pop().unwrap_or_default();
    for part in parts {
        match name.find(part) {
            Some(at) => name = &name[at + part.len()..],
            None => return false,
        }
    }
    name.ends_with(end)
}

/// Refuses a `place` that is not made of names alone, so that it cannot leave the folder it is
/// joined to.
fn only_names(place: &Path) -> io::Result<()> {
    let mut parts = place.components().peekable();
    if parts.peek().is_some() && parts.all(|part| matches!(part, Component::Normal(_))) {
        return Ok(());
    }
    let why = format!("`{}` leaves the folder of the program", place.display());
    Err(io::Error::other(why))
}

/// Makes the folders of `place` in `out`, none of them through a link: what is behind one is not
/// the build's to write.
fn folder(out: &Path, place: &Path, known: &mut BTreeSet<PathBuf>) -> io::Result<()> {
    only_names(place)?;
    let mut dir = out.to_path_buf();
    for part in place.parent().unwrap_or(Path::new("")) {
        dir.push(part);
        if known.contains(&dir) {
            continue;
        }
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.is_dir() => {}
            Ok(meta) if meta.is_symlink() => {
                let why = format!(
                    "`{}` is a symbolic link, which may leave the output folder; remove it",
                    dir.display()
                );
                return Err(io::Error::other(why));
            }
            Ok(_) => {
                let why = format!("`{}` is a file; remove it", dir.display());
                return Err(io::Error::other(why));
            }
            Err(why) if why.kind() == io::ErrorKind::NotFound => fs::create_dir(&dir)?,
            Err(why) => return Err(why),
        }
        known.insert(dir.clone());
    }
    Ok(())
}

/// Whether the file `there` is a copy of `from`, by size, time and the right to run it.
fn is_current(from: &Metadata, there: &Metadata) -> bool {
    #[cfg(unix)]
    let runs =
        |meta: &Metadata| std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runs = |_: &Metadata| true;
    there.is_file()
        && from.len() == there.len()
        && runs(from) == runs(there)
        && matches!((from.modified(), there.modified()), (Ok(a), Ok(b)) if a == b)
}

fn put(one: &Copy, out: &Path) -> io::Result<()> {
    only_names(&one.place)?;
    let place = &*out.join(&one.place);
    match fs::symlink_metadata(place) {
        Ok(there) if is_current(&one.meta, &there) => return Ok(()),
        Ok(there) if there.is_dir() => return Err(io::Error::other("a folder is there")),
        _ => {}
    }
    let mut name = OsString::from(".");
    name.push(place.file_name().unwrap_or_default());
    name.push(format!(".{}", std::process::id()));
    let temp = place.with_file_name(name);
    let _ = fs::remove_file(&temp);
    // A new file, renamed over the old: macOS may stop a program that is written in place.
    let made = write(&one.from, &temp).and_then(|()| {
        fs::rename(&temp, place).or_else(|_| {
            // Windows does not rename over a program that runs.
            shiba_driver::make_way(place);
            fs::rename(&temp, place)
        })
    });
    made.inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// A copy with the time of the file, by which the next build knows it.
fn write(from: &Path, to: &Path) -> io::Result<()> {
    let mut old = File::open(from)?;
    let meta = old.metadata()?;
    let mut new = File::create_new(to)?;
    io::copy(&mut old, &mut new)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        new.set_permissions(fs::Permissions::from_mode(mode | 0o200))?;
    }
    new.set_modified(meta.modified()?)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::{folder, matches, put, Copy};

    /// The second check, for a place that the first let through.
    #[test]
    fn nothing_is_written_outside_the_folder() {
        let dir = tempfile::tempdir().expect("tempdir");
        let out = dir.path().join("out");
        std::fs::create_dir(&out).expect("mkdir");
        let from = dir.path().join("from");
        std::fs::write(&from, "x").expect("write");
        let whole = dir.path().join("whole/x");
        for place in ["../x", "a/../../x", "", whole.to_str().expect("utf-8")] {
            let one = Copy {
                from: from.clone(),
                meta: std::fs::metadata(&from).expect("meta"),
                place: place.into(),
                span: shiba_span::Span::dummy(),
            };
            assert!(folder(&out, Path::new(place), &mut BTreeSet::new()).is_err());
            assert!(put(&one, &out).is_err(), "{place}");
        }
        let all = std::fs::read_dir(dir.path()).expect("read").count();
        assert_eq!(all, 2);
    }

    #[test]
    fn a_star_is_any_text() {
        for (name, pattern, is_it) in [
            ("a.png", "*.png", true),
            ("a.png", "a*", true),
            ("a.png", "*", true),
            ("a.png", "a.png*", true),
            ("abcab", "a*b*ab", true),
            ("ab", "a*b*b", false),
            ("a.jpg", "*.png", false),
            ("aba", "ab*ba", false),
        ] {
            assert_eq!(matches(name, pattern), is_it, "{name} {pattern}");
        }
    }
}
