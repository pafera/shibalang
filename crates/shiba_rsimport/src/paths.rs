//! Path helpers. A path of the source is relative to the project, or leads out of it
//! (`../lib/src/a.rs`) into a directory that `--with` names.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// A directory outside the project that may be read.
#[derive(Debug, Clone)]
pub struct Outside {
    /// Physical.
    pub real: PathBuf,
    /// The same from the project: `../lib`.
    pub from: PathBuf,
    /// What stands for it in the new project.
    pub out: PathBuf,
}

#[derive(Clone, Default)]
pub struct Roots {
    source: PathBuf,
    outside: Vec<Outside>,
    /// The shiba package to use for a crate, by the crate's name.
    stand_ins: BTreeMap<String, PathBuf>,
}

thread_local! {
    static ROOTS: RefCell<Roots> = RefCell::default();
}

/// While this lives, the directories may be read as the project is.
pub struct Open(());

impl Open {
    pub fn new(source: &Path, outside: Vec<Outside>, stand_ins: BTreeMap<String, PathBuf>) -> Open {
        let roots = Roots {
            source: source.to_path_buf(),
            outside,
            stand_ins,
        };
        ROOTS.with(|own| *own.borrow_mut() = roots);
        Open(())
    }
}

/// The directories of this thread, for another's.
pub fn roots() -> Roots {
    ROOTS.with(|roots| roots.borrow().clone())
}

/// Lets this thread read `roots` for as long as it lives.
pub fn open_thread(roots: Roots) {
    ROOTS.with(|own| *own.borrow_mut() = roots);
}

impl Drop for Open {
    fn drop(&mut self) {
        ROOTS.with(|roots| *roots.borrow_mut() = Roots::default());
    }
}

/// The physical directory of the shiba package to use for the crate `name`.
pub fn stand_in(name: &str) -> Option<PathBuf> {
    ROOTS.with(|roots| roots.borrow().stand_ins.get(name).cloned())
}

/// The outside directory that `path` is in.
fn outside(path: &Path) -> Option<Outside> {
    ROOTS.with(|roots| {
        (roots.borrow().outside.iter())
            .filter(|one| path.starts_with(&one.from))
            .max_by_key(|one| one.from.components().count())
            .cloned()
    })
}

/// The directory whose rules `path` is under: the project (empty) or one outside.
pub fn root(path: &Path) -> PathBuf {
    outside(path).map(|one| one.from).unwrap_or_default()
}

/// The physical directory for `root(path)`.
pub fn real_root(source: &Path, path: &Path) -> PathBuf {
    outside(path).map_or_else(|| source.to_path_buf(), |one| one.real)
}

/// The outside directories that none of `dirs` is in.
pub fn unused<'a>(dirs: impl Iterator<Item = &'a Path>) -> Vec<PathBuf> {
    let used: Vec<PathBuf> = dirs.map(root).collect();
    ROOTS.with(|roots| {
        (roots.borrow().outside.iter())
            .filter(|one| !used.contains(&one.from))
            .map(|one| one.real.clone())
            .collect()
    })
}

/// Where what is at `path` goes in the new project, if nothing else moves it.
pub fn placed(path: &Path) -> PathBuf {
    match outside(path) {
        Some(one) => (one.out.components())
            .chain(path.strip_prefix(&one.from).unwrap_or(path).components())
            .collect(),
        None => path.to_path_buf(),
    }
}

/// The path from the project of a whole path, if that may be read.
pub fn place(real: &Path) -> Option<PathBuf> {
    ROOTS.with(|roots| {
        let roots = roots.borrow();
        if let Ok(rest) = real.strip_prefix(&roots.source) {
            return (roots.source != Path::new("")).then(|| rest.to_path_buf());
        }
        roots.outside.iter().find_map(|one| {
            let rest = real.strip_prefix(&one.real).ok()?;
            Some(one.from.components().chain(rest.components()).collect())
        })
    })
}

/// `path` without `.` and `a/..`, if it is in a directory that may be read.
pub fn known(path: &Path) -> Option<PathBuf> {
    normalize(path).or_else(|| place(&whole(path)))
}

/// `path` from the root of the file system.
pub fn whole(path: &Path) -> PathBuf {
    let path = ROOTS.with(|roots| roots.borrow().source.join(path));
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            _ => out.push(part),
        }
    }
    out
}

/// How a manifest in `from` names `to`, both whole: relative if they share more than
/// the root of the file system.
pub fn reference(from: &Path, to: &Path) -> String {
    let top = |path: &Path| {
        let mut parts = path.components();
        let named = parts.position(|part| matches!(part, Component::Normal(_)));
        path.components()
            .take(named.map_or(0, |at| at + 1))
            .collect::<PathBuf>()
    };
    if top(from) == top(to) {
        relative(from, to)
    } else {
        to.to_string_lossy().into_owned()
    }
}

/// `dir` as an argument on a command line.
#[must_use]
pub fn argument(dir: &Path) -> String {
    let text = dir.display().to_string();
    let plain = |ch: char| ch.is_alphanumeric() || "/\\._-+:@,".contains(ch);
    if text.chars().all(plain) {
        text
    } else if cfg!(windows) {
        format!("\"{text}\"")
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// `path` without `.` and with `a/..` removed. `None` if it climbs above its start.
pub fn normalize(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(name) => out.push(name),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// The path from directory `from` to `to`, with `/`. Both relative to one root.
pub fn relative(from: &Path, to: &Path) -> String {
    // No path goes back down from `..`, unless it is whole.
    let up = |path: &Path| path.components().next() == Some(Component::ParentDir);
    if up(from) {
        return relative(&whole(from), &whole(to));
    }
    let from: Vec<_> = from.components().collect();
    let to: Vec<_> = to.components().collect();
    let same = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts = vec!["..".to_string(); from.len() - same];
    parts.extend(
        to[same..]
            .iter()
            .map(|part| part.as_os_str().to_string_lossy().into_owned()),
    );
    if parts.is_empty() {
        return ".".to_string();
    }
    parts.join("/")
}

/// `path` as the findings write it, on Windows too.
pub fn slashed(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// Whether `path` exists and, links followed, stays inside its own root.
pub fn inside(source: &Path, path: &Path) -> bool {
    shiba_pkg::physical(&source.join(path))
        .is_ok_and(|real| real.starts_with(real_root(source, path)))
}

#[cfg(test)]
mod tests {
    use super::{normalize, relative};
    use std::path::{Path, PathBuf};

    #[test]
    fn normalize_removes_dots_and_refuses_to_climb_out() {
        let of = |text: &str| normalize(Path::new(text));
        assert_eq!(of("a/./b/../c"), Some(PathBuf::from("a/c")));
        assert_eq!(of("a/../../c"), None);
        assert_eq!(of("/etc/passwd"), None);
    }

    #[test]
    fn relative_climbs_to_the_common_directory() {
        let of = |from: &str, to: &str| relative(Path::new(from), Path::new(to));
        assert_eq!(of("app/src", "res/x.txt"), "../../res/x.txt");
        assert_eq!(of("app/src", "app/src/x.txt"), "x.txt");
        assert_eq!(of("", "app"), "app");
        assert_eq!(of("app", "app"), ".");
    }
}
