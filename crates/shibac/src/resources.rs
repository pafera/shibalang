//! The files that the root package names for its programs: `[resources]`, copied beside them by
//! `build` and `run`, and the icon and the manifest of `[windows]`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};

use shiba_diag::{codes, Code, Diagnostic};
use shiba_pkg::files::Identity;
use shiba_pkg::out::{self, Own};
use shiba_pkg::Resource;
use shiba_span::Span;

use crate::context::Context;
use crate::report::{Report, Status};

/// A file to have beside the program.
pub struct Copy {
    from: PathBuf,
    /// Its physical path, which is in the package.
    real: PathBuf,
    meta: Metadata,
    /// From the output folder.
    pub(crate) place: PathBuf,
    pub(crate) span: Span,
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

/// Whether the files of `[windows]` can go into a program, on every system.
#[allow(clippy::result_large_err)]
pub fn check_windows(ctx: &Context) -> Result<(), Report> {
    let Some(resources) = ctx.root_package().manifest.windows_resources() else {
        return Ok(());
    };
    let Err(faults) = resources.build(&ctx.root, "a") else {
        return Ok(());
    };
    let found = faults.into_iter().map(|fault| {
        let span = fault.span.unwrap_or(Span::dummy());
        (codes::E1023, span, fault.message)
    });
    Err(errors(ctx, found))
}

/// Copy the files that are new or changed.
#[allow(clippy::result_large_err)]
pub fn copy(ctx: &Context, plan: &[Copy]) -> Result<(), Report> {
    if plan.is_empty() {
        return Ok(());
    }
    let _alone = crate::target_lock::hold(&ctx.out_dir);
    let mut folders = BTreeSet::new();
    let mut there = There::new(&ctx.out_dir, &own(&ctx.root_package().manifest));
    for one in plan {
        let place = ctx.out_dir.join(&one.place);
        folder(&ctx.out_dir, &one.place, &mut folders)
            .and_then(|()| there.put(one))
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
    errors(ctx, [(codes::E1022, span, why)])
}

/// Errors at places in `shiba.toml`.
fn errors(ctx: &Context, found: impl IntoIterator<Item = (Code, Span, String)>) -> Report {
    let mut report = Report {
        status: Status::Errors,
        ..Report::new()
    };
    let path = ctx.root.join(shiba_pkg::MANIFEST);
    let text = fs::read_to_string(&path).unwrap_or_default();
    let file = report.sources.add_file(&path, text.clone());
    for (code, span, why) in found {
        // It may have changed since it was read.
        let is_there =
            text.is_char_boundary(span.lo as usize) && text.is_char_boundary(span.hi as usize);
        let span = if is_there {
            Span::new(file, span.lo, span.hi)
        } else {
            Span::new(file, 0, 0)
        };
        (report.diagnostics).push(Diagnostic::error(code, span, why));
    }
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
        files: 0,
        linked: 0,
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
                real: file.real,
                meta: file.meta,
                place,
                span: one.to_span,
            });
        }
    }
    distinct(ctx, copies)
}

/// What the build has there.
fn own(manifest: &shiba_pkg::Manifest) -> Own {
    let bins = manifest.bins.iter().map(|bin| bin.name.as_str());
    Own::new(std::iter::once(manifest.package.name.as_str()).chain(bins))
}

/// `path` with `/`.
fn slashed(path: &Path) -> String {
    let parts: Vec<_> = (path.iter()).map(|part| part.to_string_lossy()).collect();
    parts.join("/")
}

/// `copies` without those that are there twice, if no two are in each other's way or in that of
/// the build.
fn distinct(ctx: &Context, copies: Vec<Copy>) -> Result<Vec<Copy>, Refused> {
    let own = own(&ctx.root_package().manifest);
    let mut taken: BTreeMap<String, Copy> = BTreeMap::new();
    for one in copies {
        let shown = slashed(&one.place);
        if let Some(why) = own.fault(&shown) {
            return Err((one.span, why));
        }
        // As a file system that ignores case has it.
        let place = shown.to_lowercase();
        match taken.get(&place) {
            Some(other) if other.real == one.real => {}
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

/// What is in the output folder and is not to be replaced, by what a name leads to: which names
/// are one differs between file systems.
struct There<'a> {
    out: &'a Path,
    /// The paths of the build.
    names: Vec<String>,
    build: HashMap<Identity, String>,
    /// The starts of places that are none of these.
    free: HashSet<PathBuf>,
    /// What this run has put there or left.
    kept: HashMap<Identity, &'a Path>,
}

impl<'a> There<'a> {
    fn new(out: &'a Path, own: &Own) -> There<'a> {
        let mut there = There {
            out,
            names: own.paths().collect(),
            build: HashMap::new(),
            free: HashSet::new(),
            kept: HashMap::new(),
        };
        there.look();
        there
    }

    fn look(&mut self) {
        self.build.clear();
        for name in &self.names {
            if let Ok(one) = Identity::of(&self.out.join(name)) {
                self.build.insert(one, name.clone());
            }
        }
    }

    /// Copies `one`, if it is new or changed and its place is no other file by another name.
    fn put(&mut self, one: &'a Copy) -> io::Result<()> {
        only_names(&one.place)?;
        let start = start(&one.place);
        let is_known = self.free.contains(start);
        let mut is_link = !is_known && self.is_link(start)?;
        let path = self.out.join(&one.place);
        let there = fs::symlink_metadata(&path).ok();
        let mut is = (there.as_ref()).and_then(|meta| Identity::with(&path, meta).ok());
        if let Some(other) = is.as_ref().and_then(|is| self.kept.get(is)) {
            if !self.are_two(&one.place, other) {
                let why = format!("this is `{}`, by another name", other.display());
                return Err(io::Error::other(why));
            }
            is_link = true;
        }
        // The copy of one link is not that of the other: it becomes a file of its own.
        if put(one, &path, there.filter(|_| !is_link).as_ref())? {
            is = None;
        }
        if !is_known {
            // A name of the build that nothing had may lead there now.
            if !start.to_string_lossy().is_ascii() {
                self.look();
                self.is_link(start)
                    .inspect_err(|_| self.remove(&one.place))?;
            }
            self.free.insert(start.to_path_buf());
        }
        let is = is.map_or_else(|| Identity::of(&path), Ok)?;
        self.kept.insert(is, &one.place);
        Ok(())
    }

    /// Whether `start` is a hard link to a file of the build. It is an error if it is that file.
    fn is_link(&self, start: &Path) -> io::Result<bool> {
        let mut is_link = false;
        for part in start.ancestors().filter(|part| *part != Path::new("")) {
            let is = Identity::of(&self.out.join(part)).ok();
            if let Some(name) = is.and_then(|is| self.build.get(&is)) {
                if !self.are_two(part, Path::new(name)) {
                    let other = out::other(&slashed(part));
                    let why = format!("this is `{name}` of the build, by another name; {other}");
                    return Err(io::Error::other(why));
                }
                is_link = true;
            }
        }
        Ok(is_link)
    }

    /// Whether `place` and `other`, which are one file, are two hard links to it: if not, the
    /// file system takes both names for the same.
    fn are_two(&self, place: &Path, other: &Path) -> bool {
        self.is_listed(place) && self.is_listed(other)
    }

    /// Whether each folder has the names of `place` as they are written.
    fn is_listed(&self, place: &Path) -> bool {
        let mut dir = self.out.to_path_buf();
        place.iter().all(|name| {
            let mut all = fs::read_dir(&dir).into_iter().flatten().flatten();
            dir.push(name);
            all.any(|one| one.file_name() == name)
        })
    }

    fn remove(&self, place: &Path) {
        let _ = fs::remove_file(self.out.join(place));
        let above = place.ancestors().skip(1);
        for dir in above.filter(|dir| *dir != Path::new("")) {
            let _ = fs::remove_dir(self.out.join(dir));
        }
    }
}

/// As much of `place` as can be a path of the build: a name, or two in `bin`.
fn start(place: &Path) -> &Path {
    let is_bin = |name: &std::ffi::OsStr| name.eq_ignore_ascii_case(out::BIN);
    let most = if place.iter().next().is_some_and(is_bin) {
        2
    } else {
        1
    };
    let above = place.iter().count().saturating_sub(most);
    place.ancestors().nth(above).unwrap_or(place)
}

struct Found {
    path: PathBuf,
    real: PathBuf,
    meta: Metadata,
    /// Its path below the folder that was named; none for a file that was named itself.
    below: Option<PathBuf>,
}

struct Search {
    /// The package, physical.
    root: PathBuf,
    /// Where builds go.
    built: Option<PathBuf>,
    /// How many so far.
    files: usize,
    /// How many folders with a link on the way.
    linked: usize,
    found: Vec<Found>,
}

const MOST_FILES: usize = 100_000;
/// Links that each lead to two folders with more such links make a tree without an end in sight.
const MOST_LINKED: usize = 20_000;
/// Longer than any real path, so only links get there.
const MOST_DEEP: usize = 500;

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
                real,
                meta,
                below: None,
            });
            Ok(())
        } else {
            Err("is no file and no folder".to_string())
        }
    }

    fn is_built(&self, real: &Path) -> bool {
        (self.built.as_ref()).is_some_and(|built| real.starts_with(built))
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
        if self.is_built(&real) {
            return Err(format!(
                "has a folder that a build makes, `{}`",
                real.display()
            ));
        }
        Ok(real)
    }

    /// The files in `dir` that `pattern` matches. `reals` has the physical path of `dir` last,
    /// and those of the folders on the way there before it. Only that path is opened: a system
    /// takes no path with many links in it.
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
        let own = reals.last().expect("a folder").clone();
        for entry in fs::read_dir(&own).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let name = entry.file_name();
            if !is_deep && !matches(&name.to_string_lossy(), first) {
                continue;
            }
            let (path, below) = (dir.join(&name), below.join(&name));
            let mut kind = entry.file_type().map_err(failed)?;
            let mut real = None;
            if kind.is_symlink() {
                let to = self.real(&own.join(&name))?;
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
                let real = if let Some(real) = real {
                    real
                } else {
                    let real = own.join(&name);
                    // A pattern may go over it; only its name is an error.
                    if self.is_built(&real) {
                        continue;
                    }
                    real
                };
                // Whether a link is on the way: the path is not that of the folder itself.
                if path != real {
                    self.linked += 1;
                    if self.linked > MOST_LINKED || reals.len() > MOST_DEEP {
                        return Err(format!(
                            "is too much: `[resources]` can have {MOST_LINKED} folders behind \
                             links, and {MOST_DEEP} in each other; one more is in `{}`",
                            own.display()
                        ));
                    }
                }
                reals.push(real);
                let pattern = if is_deep { pattern } else { rest };
                self.below(&path, reals, &below, pattern)?;
                reals.pop();
            } else if kind.is_dir() || !rest.is_empty() {
                // Another part of the pattern has to come, or one for files.
            } else if !kind.is_file() {
                let why = format!("has `{}`, which is no file and no folder", path.display());
                return Err(why);
            } else {
                if let Some(name) = (below.iter()).find(|name| !is_name(name)) {
                    let name = name.to_string_lossy();
                    return Err(format!(
                        "has `{}`: `{}` is no name that every system has",
                        path.display(),
                        name.escape_debug()
                    ));
                }
                let real = real.unwrap_or_else(|| own.join(&name));
                let meta = fs::symlink_metadata(&real).map_err(failed)?;
                self.files += 1;
                if self.files > MOST_FILES {
                    return Err(format!(
                        "is too much: `[resources]` can have {MOST_FILES} files, and `{}` is one \
                         more",
                        path.display()
                    ));
                }
                self.found.push(Found {
                    path,
                    real,
                    meta,
                    below: Some(below),
                });
            }
        }
        Ok(())
    }
}

fn is_name(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(Resource::is_name)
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
pub(crate) fn folder(out: &Path, place: &Path, known: &mut BTreeSet<PathBuf>) -> io::Result<()> {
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
                let why = format!(
                    "`{}` is a file, maybe of an earlier build, where a folder has to be; \
                     remove it",
                    dir.display()
                );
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

/// Whether it had to copy `one` to `place`, where `there` is.
fn put(one: &Copy, place: &Path, there: Option<&Metadata>) -> io::Result<bool> {
    match there {
        Some(there) if is_current(&one.meta, there) => return Ok(false),
        Some(there) if there.is_dir() => {
            let why = "a folder is there, maybe of an earlier build; remove it";
            return Err(io::Error::other(why));
        }
        _ => {}
    }
    // Not made of the file's name, which may be as long as a name can be.
    let temp = place.with_file_name(format!(".shiba-{}", std::process::id()));
    let _ = fs::remove_file(&temp);
    // A new file, renamed over the old: macOS may stop a program that is written in place.
    let made = write(&one.real, &temp).and_then(|()| {
        fs::rename(&temp, place).or_else(|_| {
            // Windows does not rename over a program that runs.
            shiba_driver::make_way(place);
            fs::rename(&temp, place)
        })
    });
    made.map(|()| true).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// A copy with the time of the file, by which the next build knows it.
fn write(from: &Path, to: &Path) -> io::Result<()> {
    let mut old = shiba_pkg::files::open_real(from)?;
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

    use super::{folder, matches, Copy, There};
    use shiba_pkg::out::Own;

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
                real: from.clone(),
                meta: std::fs::metadata(&from).expect("meta"),
                place: place.into(),
                span: shiba_span::Span::dummy(),
            };
            assert!(folder(&out, Path::new(place), &mut BTreeSet::new()).is_err());
            let mut there = There::new(&out, &Own::new(["app"]));
            assert!(there.put(&one).is_err(), "{place}");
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
