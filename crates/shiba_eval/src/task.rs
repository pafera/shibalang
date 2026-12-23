//! Task format: `eval/tasks/<NN-name>/` with `spec.md`, `expected.txt`,
//! optional `stdin.txt` and `args.txt` (one argument per line), and
//! `reference.shiba` / `reference.rs` (checked by `crates/shibac/tests`).
//!
//! Three optional extensions: `kind.txt` holding `edit` (the default is
//! `write`) makes the task a change to an existing program, which then needs
//! `starting.shiba` and `starting.rs`; and `files/` holds extra files of the
//! package, which a build copies into `src/` (shiba) or next to `main.rs`
//! (Rust).
//!
//! `sandbox.txt` opts a task into more sandbox access: a line `exec PATH`
//! allows running that system tool, and `loopback` allows TCP on 127.0.0.1.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Lang {
    Shiba,
    Rust,
}

impl Lang {
    pub const ALL: [Lang; 2] = [Lang::Shiba, Lang::Rust];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Lang::Shiba => "shiba",
            Lang::Rust => "rust",
        }
    }

    /// Fence info-string tags that mark this language's code.
    #[must_use]
    pub fn fence_tags(self) -> &'static [&'static str] {
        match self {
            Lang::Shiba => &["shiba"],
            Lang::Rust => &["rust", "rs"],
        }
    }
}

impl fmt::Display for Lang {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Lang {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Lang::ALL
            .into_iter()
            .find(|l| l.name() == s)
            .ok_or_else(|| Error(format!("unknown language `{s}` (expected shiba or rust)")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    /// Write the program the spec describes.
    #[default]
    Write,
    /// Change the program `starting.shiba` / `starting.rs` holds.
    Edit,
}

/// Extra sandbox access a task needs (`sandbox.txt`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Needs {
    /// Absolute paths of system tools the program may run.
    pub exec: Vec<String>,
    /// TCP bind and connect on 127.0.0.1.
    pub loopback: bool,
}

impl Needs {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.exec.is_empty() && !self.loopback
    }
}

fn parse_needs(id: &str, text: &str) -> Result<Needs> {
    let mut n = Needs::default();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match line.split_once(' ') {
            None if line == "loopback" => n.loopback = true,
            Some(("exec", p))
                if p.trim().starts_with('/') && !p.contains(['"', '\\', '(', ')']) =>
            {
                n.exec.push(p.trim().to_string());
            }
            _ => return Err(Error(format!("task {id}: bad sandbox.txt line `{line}`"))),
        }
    }
    Ok(n)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// The directory name, e.g. `01-fizzbuzz`.
    pub id: String,
    pub dir: PathBuf,
    pub spec: String,
    pub expected: String,
    pub stdin: Option<String>,
    pub args: Vec<String>,
    /// `kind.txt`.
    pub kind: Kind,
    /// `files/`: extra files of the package, by path relative to `src/`, in
    /// path order.
    pub files: Vec<(PathBuf, String)>,
    /// `sandbox.txt`.
    pub needs: Needs,
}

impl Task {
    #[must_use]
    pub fn reference(&self, lang: Lang) -> PathBuf {
        self.dir.join(match lang {
            Lang::Shiba => "reference.shiba",
            Lang::Rust => "reference.rs",
        })
    }

    /// The program an edit task starts from, when it has one for `lang`.
    #[must_use]
    pub fn starting(&self, lang: Lang) -> Option<String> {
        fs::read_to_string(self.dir.join(match lang {
            Lang::Shiba => "starting.shiba",
            Lang::Rust => "starting.rs",
        }))
        .ok()
    }
}

pub fn load_task(dir: &Path) -> Result<Task> {
    let id = dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| {
            Error(format!(
                "{}: task directory name is not UTF-8",
                dir.display()
            ))
        })?
        .to_string();
    let required =
        |name: &str| read(dir, name)?.ok_or_else(|| Error(format!("task {id}: missing {name}")));
    let spec = required("spec.md")?;
    let expected = required("expected.txt")?;
    let stdin = read(dir, "stdin.txt")?;
    let args = read(dir, "args.txt")?
        .map(|s| {
            s.lines()
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let kind = match read(dir, "kind.txt")?.as_deref().map(str::trim) {
        None | Some("" | "write") => Kind::Write,
        Some("edit") => Kind::Edit,
        Some(other) => return Err(Error(format!("task {id}: unknown kind `{other}`"))),
    };
    if kind == Kind::Edit {
        for name in ["starting.shiba", "starting.rs"] {
            if read(dir, name)?.is_none() {
                return Err(Error(format!("task {id}: kind edit needs {name}")));
            }
        }
    }
    let needs = match read(dir, "sandbox.txt")? {
        Some(t) => parse_needs(&id, &t)?,
        None => Needs::default(),
    };
    Ok(Task {
        id,
        dir: dir.to_path_buf(),
        spec,
        expected,
        stdin,
        args,
        kind,
        files: read_files(&dir.join("files"))?,
        needs,
    })
}

/// Every file under `dir`, recursively, by relative path; empty when absent.
fn read_files(dir: &Path) -> Result<Vec<(PathBuf, String)>> {
    let mut out = Vec::new();
    collect(dir, Path::new(""), &mut out)?;
    out.sort();
    Ok(out)
}

fn collect(dir: &Path, prefix: &Path, out: &mut Vec<(PathBuf, String)>) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error(format!("{}: {e}", dir.display()))),
    };
    for entry in entries {
        let entry = entry.map_err(|e| Error(format!("{}: {e}", dir.display())))?;
        let path = entry.path();
        let relative = prefix.join(entry.file_name());
        let is_dir = entry
            .file_type()
            .map_err(|e| Error(format!("{}: {e}", path.display())))?
            .is_dir();
        if is_dir {
            collect(&path, &relative, out)?;
        } else {
            let text =
                fs::read_to_string(&path).map_err(|e| Error(format!("{}: {e}", path.display())))?;
            out.push((relative, text));
        }
    }
    Ok(())
}

/// Every subdirectory of `root`, sorted by id; `only` (if non-empty) selects
/// ids and an unknown one is an error.
pub fn load_tasks(root: &Path, only: &[String]) -> Result<Vec<Task>> {
    let entries = fs::read_dir(root).map_err(|e| Error(format!("{}: {e}", root.display())))?;
    let mut dirs = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|e| Error(format!("{}: {e}", root.display())))?
            .path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    dirs.sort();
    let mut tasks = dirs
        .iter()
        .map(|d| load_task(d))
        .collect::<Result<Vec<_>>>()?;
    if !only.is_empty() {
        if let Some(missing) = only.iter().find(|id| !tasks.iter().any(|t| &t.id == *id)) {
            return Err(Error(format!("no task `{missing}` in {}", root.display())));
        }
        tasks.retain(|t| only.contains(&t.id));
    }
    if tasks.is_empty() {
        return Err(Error(format!("no tasks in {}", root.display())));
    }
    Ok(tasks)
}

fn read(dir: &Path, name: &str) -> Result<Option<String>> {
    let path = dir.join(name);
    match fs::read_to_string(&path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error(format!("{}: {e}", path.display()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ScratchDir;

    fn task(root: &Path, id: &str, files: &[(&str, &str)]) {
        let dir = root.join(id);
        fs::create_dir(&dir).unwrap();
        for (name, body) in files {
            fs::write(dir.join(name), body).unwrap();
        }
    }

    #[test]
    fn loads_a_full_task() {
        let root = ScratchDir::new("shiba-eval-test").unwrap();
        task(
            root.path(),
            "01-echo",
            &[
                ("spec.md", "Echo."),
                ("expected.txt", "a b\n"),
                ("stdin.txt", "in\n"),
                ("args.txt", "a b\n\nc\n"),
            ],
        );
        let t = load_task(&root.path().join("01-echo")).unwrap();
        assert_eq!(t.id, "01-echo");
        assert_eq!(t.spec, "Echo.");
        assert_eq!(t.expected, "a b\n");
        assert_eq!(t.stdin.as_deref(), Some("in\n"));
        assert_eq!(t.args, ["a b", "c"]);
        assert_eq!(t.kind, Kind::Write);
        assert!(t.files.is_empty());
        assert_eq!(t.starting(Lang::Shiba), None);
        assert!(t.reference(Lang::Rust).ends_with("01-echo/reference.rs"));
    }

    #[test]
    fn an_edit_task_needs_both_starting_programs() {
        let root = ScratchDir::new("shiba-eval-test").unwrap();
        task(
            root.path(),
            "01-x",
            &[
                ("spec.md", "s"),
                ("expected.txt", ""),
                ("kind.txt", "edit\n"),
                ("starting.shiba", "fn main() {\n    return\n}\n"),
            ],
        );
        let err = load_task(&root.path().join("01-x")).unwrap_err();
        assert_eq!(err.0, "task 01-x: kind edit needs starting.rs");
        fs::write(root.path().join("01-x/starting.rs"), "fn main() {}\n").unwrap();
        let t = load_task(&root.path().join("01-x")).unwrap();
        assert_eq!(t.kind, Kind::Edit);
        assert!(t
            .starting(Lang::Rust)
            .is_some_and(|s| s.contains("fn main")));
    }

    #[test]
    fn files_are_read_recursively_by_relative_path() {
        let root = ScratchDir::new("shiba-eval-test").unwrap();
        task(
            root.path(),
            "01-x",
            &[("spec.md", "s"), ("expected.txt", "")],
        );
        let dir = root.path().join("01-x/files");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(
            dir.join("util.shiba"),
            "pub fn one() -> i32 {\n    return 1\n}\n",
        )
        .unwrap();
        fs::write(dir.join("sub/deep.shiba"), "pub const N: i32 = 1\n").unwrap();
        let t = load_task(&root.path().join("01-x")).unwrap();
        let paths: Vec<String> = t
            .files
            .iter()
            .map(|(path, _)| path.to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(paths, ["sub/deep.shiba", "util.shiba"]);
        assert!(t.files[1].1.contains("pub fn one"));
    }

    #[test]
    fn an_unknown_kind_is_an_error() {
        let root = ScratchDir::new("shiba-eval-test").unwrap();
        task(
            root.path(),
            "01-x",
            &[
                ("spec.md", "s"),
                ("expected.txt", ""),
                ("kind.txt", "refactor\n"),
            ],
        );
        let err = load_task(&root.path().join("01-x")).unwrap_err();
        assert_eq!(err.0, "task 01-x: unknown kind `refactor`");
    }

    #[test]
    fn optional_files_default() {
        let root = ScratchDir::new("shiba-eval-test").unwrap();
        task(
            root.path(),
            "01-x",
            &[("spec.md", "s"), ("expected.txt", "")],
        );
        let t = load_task(&root.path().join("01-x")).unwrap();
        assert_eq!(t.stdin, None);
        assert!(t.args.is_empty());
    }

    #[test]
    fn missing_expected_is_an_error() {
        let root = ScratchDir::new("shiba-eval-test").unwrap();
        task(root.path(), "01-x", &[("spec.md", "s")]);
        let err = load_task(&root.path().join("01-x")).unwrap_err();
        assert_eq!(err.0, "task 01-x: missing expected.txt");
        assert!(load_tasks(root.path(), &[]).is_err());
    }

    #[test]
    fn load_tasks_sorts_and_filters() {
        let root = ScratchDir::new("shiba-eval-test").unwrap();
        let files = [("spec.md", "s"), ("expected.txt", "e")];
        task(root.path(), "02-b", &files);
        task(root.path(), "01-a", &files);
        let ids = |ts: Vec<Task>| ts.into_iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(ids(load_tasks(root.path(), &[]).unwrap()), ["01-a", "02-b"]);
        assert_eq!(
            ids(load_tasks(root.path(), &["02-b".into()]).unwrap()),
            ["02-b"]
        );
        let err = load_tasks(root.path(), &["03-c".into()]).unwrap_err();
        assert!(err.0.starts_with("no task `03-c`"), "{err}");
    }

    #[test]
    fn lang_parses() {
        assert_eq!("shiba".parse::<Lang>().unwrap(), Lang::Shiba);
        assert_eq!("rust".parse::<Lang>().unwrap(), Lang::Rust);
        assert!("go".parse::<Lang>().is_err());
    }
}

#[cfg(test)]
mod needs_tests {
    use super::*;

    #[test]
    fn parses_sandbox_txt() {
        let n = parse_needs("t", "exec /usr/bin/sort\nloopback\n").unwrap();
        assert_eq!(n.exec, ["/usr/bin/sort"]);
        assert!(n.loopback);
        assert!(parse_needs("t", "exec sort").is_err());
        assert!(parse_needs("t", "network").is_err());
    }
}
