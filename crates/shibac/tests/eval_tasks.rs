//! The eval task set (`eval/tasks/`): each task's `reference.shiba` is
//! fmt-canonical, and it and `reference.rs` both print `expected.txt` when run
//! with the task's `stdin.txt` and `args.txt`. A `kind.txt` of `edit` also
//! makes its `starting.shiba` and `starting.rs` compile, and a task's `files/`
//! join the package in both languages.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

struct Task {
    id: String,
    dir: PathBuf,
    expected: String,
    stdin: Option<String>,
    args: Vec<String>,
    /// `kind.txt`: `edit` when the task changes an existing program.
    edit: bool,
    /// `files/`: a file of the package, relative path and source.
    files: Vec<(PathBuf, PathBuf)>,
}

fn tasks() -> Vec<Task> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../eval/tasks");
    let mut dirs: Vec<PathBuf> = fs::read_dir(&root)
        .expect("eval/tasks")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.into_iter()
        .map(|dir| {
            let read = |name: &str| fs::read_to_string(dir.join(name)).ok();
            let id = dir.file_name().unwrap().to_string_lossy().into_owned();
            assert!(
                read("spec.md").is_some_and(|s| !s.trim().is_empty()),
                "{id}: no spec.md"
            );
            let edit = read("kind.txt").is_some_and(|kind| kind.trim() == "edit");
            if edit {
                for name in ["starting.shiba", "starting.rs"] {
                    assert!(read(name).is_some(), "{id}: kind edit needs {name}");
                }
            }
            Task {
                expected: read("expected.txt").unwrap_or_else(|| panic!("{id}: no expected.txt")),
                stdin: read("stdin.txt"),
                args: read("args.txt")
                    .unwrap_or_default()
                    .lines()
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect(),
                edit,
                files: files_of(&dir.join("files"), Path::new("")),
                id,
                dir,
            }
        })
        .collect()
}

/// Every file under `dir`, by relative path.
fn files_of(dir: &Path, prefix: &Path) -> Vec<(PathBuf, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries {
        let path = entry.expect("entry").path();
        let relative = prefix.join(path.file_name().expect("a file name"));
        if path.is_dir() {
            out.extend(files_of(&path, &relative));
        } else {
            out.push((relative, path));
        }
    }
    out.sort();
    out
}

/// Run `program` with the task's args and stdin; its stdout, or why it failed.
fn run(task: &Task, program: &Path) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(&task.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn {}: {e}", program.display()))?;
    let input = task.stdin.clone().unwrap_or_default();
    let mut pipe = child.stdin.take().unwrap();
    let writer = thread::spawn(move || pipe.write_all(input.as_bytes()));
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    writer.join().unwrap().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "exit {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn check_output(task: &Task, lang: &str, got: Result<String, String>) -> Result<(), String> {
    match got {
        Ok(out) if out == task.expected => Ok(()),
        Ok(out) => Err(format!(
            "{} {lang}: stdout differs\n--- got\n{out}--- expected\n{}",
            task.id, task.expected
        )),
        Err(e) => Err(format!("{} {lang}: {e}", task.id)),
    }
}

/// The task's files and `main` as a shiba package; the directory (which must
/// outlive the program) and the executable, when it builds.
fn shiba_package(task: &Task, main: &Path) -> Result<(tempfile::TempDir, PathBuf), String> {
    let fail = |e: std::io::Error| format!("{} shiba: {e}", task.id);
    let pkg = tempfile::tempdir().map_err(|e| e.to_string())?;
    fs::write(
        pkg.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .map_err(fail)?;
    fs::create_dir(pkg.path().join("src")).map_err(fail)?;
    for (relative, source) in &task.files {
        let path = pkg.path().join("src").join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(fail)?;
        }
        fs::copy(source, &path).map_err(fail)?;
    }
    fs::copy(main, pkg.path().join("src/main.shiba")).map_err(fail)?;
    for args in [&["fmt", "--check"][..], &["build", "--diag", "human"]] {
        let out = crate::shibac_cmd()
            .current_dir(pkg.path())
            .args(args)
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!(
                "{} shiba: `shibac {}` failed\n{}{}",
                task.id,
                args.join(" "),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    let program = pkg
        .path()
        .join("target/shiba/debug")
        .join(crate::exe_name("app"));
    Ok((pkg, program))
}

/// The task's files and `main` as a Rust program; the directory and the
/// executable, when it builds.
fn rust_program(task: &Task, main: &Path) -> Result<(tempfile::TempDir, PathBuf), String> {
    let fail = |e: std::io::Error| format!("{} rust: {e}", task.id);
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    for (relative, source) in &task.files {
        let path = dir.path().join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(fail)?;
        }
        fs::copy(source, &path).map_err(fail)?;
    }
    fs::copy(main, dir.path().join("main.rs")).map_err(fail)?;
    let program = dir.path().join(crate::exe_name("reference"));
    let out = Command::new("rustc")
        .args(["--edition", "2021", "-o"])
        .arg(&program)
        .arg(dir.path().join("main.rs"))
        .output()
        .map_err(|e| format!("rustc: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{} rust: rustc failed\n{}",
            task.id,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok((dir, program))
}

fn check_shiba(task: &Task) -> Result<(), String> {
    let (_pkg, program) = shiba_package(task, &task.dir.join("reference.shiba"))?;
    check_output(task, "shiba", run(task, &program))
}

fn check_rust(task: &Task) -> Result<(), String> {
    let (_dir, program) = rust_program(task, &task.dir.join("reference.rs"))?;
    check_output(task, "rust", run(task, &program))
}

/// An edit task's starting point has to build in both languages: it is what
/// the model is shown.
fn check_starting(task: &Task) -> Result<(), String> {
    if !task.edit {
        return Ok(());
    }
    shiba_package(task, &task.dir.join("starting.shiba")).map(drop)?;
    rust_program(task, &task.dir.join("starting.rs")).map(drop)
}

#[test]
fn references_print_expected() {
    let tasks = tasks();
    assert_eq!(tasks.len(), 48, "every directory of eval/tasks");
    let failures: Vec<String> = thread::scope(|s| {
        let handles: Vec<_> = tasks
            .iter()
            .map(|t| s.spawn(move || [check_shiba(t), check_rust(t), check_starting(t)]))
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .filter_map(Result::err)
            .collect()
    });
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
