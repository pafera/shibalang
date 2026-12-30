//! Path helpers. A path of the source is relative to the project, or leads out of it
//! (`../lib/src/a.rs`) into a directory that `--with` names.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use crate::shown;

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

/// A word of a command that is printed, quoted for the shell. It is made of the raw text and
/// not changed after that, so it is no `&str` for [`crate::shown`] to take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Argument(String);

impl Argument {
    /// `None` for a text that would have to change between backquotes, or that is an option.
    #[must_use]
    pub fn new(text: &str) -> Option<Argument> {
        Argument::quoted(text, cfg!(windows))
    }

    fn quoted(text: &str, windows: bool) -> Option<Argument> {
        // What a double quote does not keep from `cmd` or PowerShell, which takes the curved
        // ones for it too. A last `\` would hide the quote.
        let expands = |ch: char| "%$!^&\"\u{201c}\u{201d}\u{201e}".contains(ch);
        let odd = windows && (text.contains(expands) || text.ends_with('\\'));
        if odd || text.is_empty() || text.starts_with('-') || shown(text) != text {
            return None;
        }
        let safe = if windows { "/._-+:\\" } else { "/._-+:@," };
        let plain = |ch: char| ch.is_alphanumeric() || safe.contains(ch);
        Some(Argument(if text.chars().all(plain) {
            text.to_string()
        } else if windows {
            format!("\"{text}\"")
        } else {
            format!("'{}'", text.replace('\'', "'\\''"))
        }))
    }

    #[must_use]
    pub fn of(path: &Path) -> Option<Argument> {
        path.to_str().and_then(Argument::new)
    }
}

impl std::fmt::Display for Argument {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

/// What `text` says of `dir` in a command, or that no command can name it.
pub fn advice(dir: &Path, text: impl FnOnce(&Argument) -> String) -> String {
    Argument::of(dir).map_or_else(|| rename(dir), |dir| text(&dir))
}

/// What to do about a directory that no printed command can name.
#[must_use]
pub fn rename(dir: &Path) -> String {
    format!(
        "`{}` needs another name first, as this one is not safe in a command",
        shown(&dir.to_string_lossy())
    )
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
    use super::{normalize, relative, Argument};
    use std::path::{Path, PathBuf};

    #[test]
    fn a_character_without_a_look_is_written_out() {
        // One of Cc, Cf, Co, Zl and Zp each, and more of those that hide or turn text.
        for ch in "\u{7f}\u{85}\u{ad}\u{600}\u{61c}\u{6dd}\u{180e}\u{200b}\u{200d}\u{202e}\u{2066}\u{feff}\u{fff9}\u{110bd}\u{1d173}\u{e0001}\u{e0041}\u{e007f}\u{e000}\u{f0000}\u{10fffd}\u{2028}\u{2029}\u{34f}\u{2800}\u{3164}\u{ffa0}\u{fe0f}\u{e0101}".chars() {
            let text = format!("a{ch}b");
            assert_eq!(crate::visible(&text), format!("a{}b", ch.escape_default()));
        }
        let seen = "aé e\u{301} 漢\u{3000}字 ह\u{93f} 😀 ❤ ❤\u{fe0f} \u{a0}'\\\"";
        assert_eq!(crate::visible(seen), seen);
    }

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

    /// Neither system's shell may read more in a name than the name.
    #[test]
    fn an_argument_is_the_name_or_nothing() {
        let quoted = |text: &str, windows: bool| {
            Argument::quoted(text, windows).map(|argument| argument.to_string())
        };
        for windows in [false, true] {
            for text in [
                "",
                "-rf",
                "a`b",
                "a\nb",
                "a\u{1b}b",
                "a\u{202e}b",
                "a\u{61c}b",
                "a\u{ad}b",
                "a\u{e0041}b",
            ] {
                assert_eq!(quoted(text, windows), None, "{text:?}");
            }
            assert_eq!(quoted("/a/b-1", windows).as_deref(), Some("/a/b-1"));
        }
        for text in [
            "%A%",
            "$(a)",
            "$a",
            "a!b",
            "a^b",
            "a&b",
            "a\"b",
            "a\u{201d}b",
            "a b\\",
        ] {
            assert_eq!(quoted(text, true), None, "{text}");
        }
        assert_eq!(quoted(r"C:\a b", true).as_deref(), Some(r#""C:\a b""#));
        assert_eq!(quoted("a❤\u{fe0f}", false).as_deref(), Some("'a❤\u{fe0f}'"));
        assert_eq!(quoted("❤\u{fe0f}\u{fe0f}", false), None);
        assert_eq!(quoted("a;b", true).as_deref(), Some("\"a;b\""));
        assert_eq!(quoted("a,b", true).as_deref(), Some("\"a,b\""));
        assert_eq!(quoted("$(a);b", false).as_deref(), Some("'$(a);b'"));
        assert_eq!(quoted("it's", false).as_deref(), Some(r"'it'\''s'"));
        assert_eq!(quoted(r"a\b", false).as_deref(), Some(r"'a\b'"));
    }
}
