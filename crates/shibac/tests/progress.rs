//! `--progress` draws one stderr line in place while a build runs.
//! Off (`never`, or `auto` without a terminal) the output is what it was;
//! on, every other stderr line is whole, written between frames.

use std::fs;
use std::path::Path;

/// Erase-line: each frame starts with it, and so does the clear before any
/// other stderr write.
const CLEAR: &str = "\r\x1b[2K";

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn shibac(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Run {
    let mut command = super::shibac_cmd();
    command
        .env_remove("SHIBA_PROGRESS")
        .env_remove("SHIBA_TIMINGS")
        .current_dir(dir)
        .args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().expect("run shibac");
    // Each run has its own package dir; its name is not the output's.
    let named = |bytes: &[u8]| {
        crate::mask_dir(&String::from_utf8_lossy(bytes), dir)
            .replace(&dir.display().to_string(), "$DIR")
    };
    Run {
        code: output.status.code().expect("shibac exited"),
        stdout: named(&output.stdout),
        stderr: named(&output.stderr),
    }
}

/// A program that truncates a `u8`: a `W0008` warning on every build.
fn package() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(
        dir.path().join("src/main.shiba"),
        "fn main() {\n    let x: i64 = 300\n    let b = x as u8\n    println(\"{b}\")\n}\n",
    )
    .expect("main");
    dir
}

/// Stderr cut at each erase: the frames, and the text written between them.
fn split(stderr: &str) -> (Vec<&str>, String) {
    let mut frames = Vec::new();
    let mut text = String::new();
    for piece in stderr.split(CLEAR) {
        if piece.starts_with('[') && !piece.contains('\n') {
            frames.push(piece);
        } else {
            assert!(
                piece.is_empty() || piece.ends_with('\n'),
                "a write between frames is whole lines: {piece:?}"
            );
            text.push_str(piece);
        }
    }
    (frames, text)
}

#[test]
fn progress_always_draws_frames_naming_the_passes() {
    for (args, env) in [
        (&["build", "--progress=always"][..], &[][..]),
        (&["build"][..], &[("SHIBA_PROGRESS", "always")][..]),
        (&["check", "--progress", "always"][..], &[][..]),
    ] {
        let dir = package();
        let run = shibac(dir.path(), args, env);
        assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
        let (frames, _) = split(&run.stderr);
        assert!(
            frames.iter().any(|frame| frame.contains(" stage ")
                && frame.contains('%')
                && frame.contains(" select ")),
            "{args:?}: {frames:?}"
        );
        assert!(
            frames.iter().any(|frame| frame.contains(" bodies ")),
            "{args:?}: {frames:?}"
        );
        let last = run.stderr.rsplit(CLEAR).next().unwrap_or_default();
        assert!(
            !last.starts_with('['),
            "the line is erased at the end: {last:?}"
        );
    }
}

#[test]
fn progress_auto_on_a_pipe_changes_nothing() {
    for command in ["build", "check", "run"] {
        let never = shibac(package().path(), &[command, "--progress=never"], &[]);
        let auto = shibac(package().path(), &[command, "--progress=auto"], &[]);
        let default = shibac(package().path(), &[command], &[]);
        for run in [&auto, &default] {
            assert_eq!(run.code, never.code, "{command}");
            assert_eq!(run.stdout, never.stdout, "{command}");
            assert_eq!(run.stderr, never.stderr, "{command}");
        }
        assert!(
            !never.stderr.contains('\r'),
            "{command}: {:?}",
            never.stderr
        );
    }
}

#[test]
fn a_diagnostic_written_during_progress_is_its_own_line() {
    // `run` prints its warnings on stderr, below the bar; `SHIBA_TIMINGS`
    // lines are written while the bar is drawn.
    let plain = shibac(package().path(), &["run", "--progress=never"], &[]);
    let run = shibac(
        package().path(),
        &["run", "--progress=always"],
        &[("SHIBA_TIMINGS", "1")],
    );
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.stdout, plain.stdout);
    let (frames, text) = split(&run.stderr);
    assert!(!frames.is_empty(), "{:?}", run.stderr);
    let warnings: Vec<&str> = plain
        .stderr
        .lines()
        .filter(|line| line.contains("W0008"))
        .collect();
    assert!(!warnings.is_empty(), "{:?}", plain.stderr);
    for warning in warnings {
        assert!(
            text.lines().any(|line| line == warning),
            "{warning:?} is not a whole line of {text:?}"
        );
    }
    // A timing line came between two frames: the line was cleared for it.
    let between = run
        .stderr
        .split(CLEAR)
        .collect::<Vec<_>>()
        .windows(3)
        .any(|three| {
            three[0].starts_with('[')
                && three[1].starts_with("select ")
                && three[1].ends_with(" ms\n")
                && three[2].starts_with('[')
        });
    assert!(between, "{:?}", run.stderr);
}

#[test]
fn a_failed_stderr_write_under_progress_exits() {
    // A panic while stderr is held would deadlock the panic hook.
    use std::io::Read;
    let dir = package();
    let mut child = super::shibac_cmd()
        .current_dir(dir.path())
        .args(["build", "--progress=always"])
        .env("SHIBA_TIMINGS", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn shibac");
    let mut pipe = child.stderr.take().expect("stderr");
    let mut first = [0u8; 1];
    pipe.read_exact(&mut first).expect("a first byte");
    drop(pipe);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        if child.try_wait().expect("wait").is_some() {
            return;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("shibac hung after its stderr closed");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// The history file a build or check leaves beside the manifest.
fn history(dir: &Path, kind: &str) -> std::path::PathBuf {
    dir.join(format!("target/shiba/debug/progress-{kind}.tsv"))
}

/// Each frame's eta in seconds, `None` where it has none.
fn etas(stderr: &str) -> Vec<Option<u64>> {
    let (frames, _) = split(stderr);
    frames
        .iter()
        .map(|frame| {
            let eta = frame.split(" eta ~").nth(1)?;
            let (minutes, seconds) = match eta.split_once('m') {
                Some((minutes, seconds)) => (minutes.parse::<u64>().ok()?, seconds),
                None => (0, eta),
            };
            Some(minutes * 60 + seconds.strip_suffix('s')?.parse::<u64>().ok()?)
        })
        .collect()
}

/// A body edit, so the next build compiles again.
fn edit(dir: &Path, n: u32) {
    fs::write(
        dir.join("src/main.shiba"),
        format!(
            "fn main() {{\n    let x: i64 = {n}\n    let b = x as u8\n    println(\"{{b}}\")\n}}\n"
        ),
    )
    .expect("main");
}

#[test]
fn progress_eta_needs_history() {
    let dir = package();
    let first = shibac(dir.path(), &["build", "--progress=always"], &[]);
    assert_eq!(first.code, 0, "{}", first.stderr);
    let none = etas(&first.stderr);
    assert!(
        !none.is_empty() && none.iter().all(Option::is_none),
        "{none:?}"
    );
    let text = fs::read_to_string(history(dir.path(), "build")).expect("history");
    assert!(
        text.starts_with("shiba-progress 1\n0\tselect\t\t"),
        "{text}"
    );
    edit(dir.path(), 301);
    let second = shibac(dir.path(), &["build", "--progress=always"], &[]);
    assert_eq!(second.code, 0, "{}", second.stderr);
    let some = etas(&second.stderr);
    assert!(
        !some.is_empty() && some.iter().all(Option::is_some),
        "{some:?}"
    );
    // Off, nothing is recorded.
    let off = package();
    shibac(off.path(), &["build", "--progress=never"], &[]);
    assert!(!history(off.path(), "build").exists());
}

#[test]
fn progress_eta_shrinks_across_frames() {
    // A recorded run far slower than this one: the eta counts down from the
    // recorded total as each pass ends early.
    let dir = package();
    shibac(dir.path(), &["build", "--progress=never"], &[]);
    let stages = [
        "select",
        "layout",
        "load",
        "cfg",
        "expand",
        "include",
        "collect",
        "resolve",
        "global",
        "keys",
        "bodies",
        "mono",
        "codegen-llvm",
        "write",
        "graph",
        "link",
    ];
    let mut text = String::from("shiba-progress 1\n");
    for stage in stages {
        text.push_str(&format!("0\t{stage}\t\t5.000\t0\n"));
    }
    fs::write(history(dir.path(), "build"), text).expect("history");
    edit(dir.path(), 302);
    let run = shibac(dir.path(), &["build", "--progress=always"], &[]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let etas: Vec<u64> = etas(&run.stderr).into_iter().flatten().collect();
    assert!(etas.first().is_some_and(|eta| *eta >= 60), "{etas:?}");
    assert!(run.stderr.contains(" eta ~1m"), "{:?}", run.stderr);
    for pair in etas.windows(2) {
        assert!(pair[1] <= pair[0] + 1, "the eta rose: {etas:?}");
    }
    assert!(etas.last() < etas.first(), "{etas:?}");
}

#[test]
fn a_corrupt_progress_history_is_no_history() {
    let dir = package();
    shibac(dir.path(), &["build", "--progress=never"], &[]);
    for bad in [
        "",
        "shiba-progress 1\n0\tselect\t\tlots\t0\n",
        "garbage\n\u{1}\u{2}",
    ] {
        fs::write(history(dir.path(), "build"), bad).expect("corrupt");
        edit(dir.path(), 303 + u32::try_from(bad.len()).unwrap_or(0));
        let run = shibac(dir.path(), &["build", "--progress=always"], &[]);
        assert_eq!(run.code, 0, "{}", run.stderr);
        let etas = etas(&run.stderr);
        assert!(etas.iter().all(Option::is_none), "{bad:?}: {etas:?}");
        // This run's times replace it.
        let text = fs::read_to_string(history(dir.path(), "build")).expect("history");
        assert!(text.starts_with("shiba-progress 1\n"), "{text}");
    }
}

#[cfg(unix)] // the resident compiler is Unix-only: the daemon listens on a Unix socket
#[test]
fn progress_eta_comes_through_the_daemon() {
    let dir = package();
    let runtime = tempfile::Builder::new()
        .prefix("sd")
        .tempdir_in("/tmp")
        .expect("runtime dir");
    let env = [
        ("XDG_RUNTIME_DIR", runtime.path().to_str().expect("utf-8")),
        ("SHIBA_DAEMON", "1"),
        ("SHIBA_DAEMON_IDLE", "600"),
    ];
    let first = shibac(dir.path(), &["check", "--progress=always"], &env);
    assert_eq!(first.code, 0, "{}", first.stderr);
    edit(dir.path(), 310);
    let second = shibac(dir.path(), &["check", "--progress=always"], &env);
    let status = shibac(dir.path(), &["--json", "daemon", "status"], &env[..1]);
    shibac(dir.path(), &["daemon", "stop"], &env[..1]);
    assert!(status.stdout.contains("\"builds\":2"), "{}", status.stdout);
    assert_eq!(second.code, 0, "{}", second.stderr);
    assert!(history(dir.path(), "check").exists());
    let etas = etas(&second.stderr);
    assert!(etas.iter().any(Option::is_some), "{etas:?}");
}

/// A Cargo project of a library and a program.
fn cargo_project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("rs");
    fs::create_dir_all(root.join("src")).expect("src");
    for (file, text) in [
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "src/lib.rs",
            "pub fn one() -> i32 { 1 }\n\n#[test]\nfn is_one() { assert_eq!(one(), 1); }\n",
        ),
        (
            "src/main.rs",
            "fn main() { println!(\"{}\", app::one()); }\n",
        ),
    ] {
        fs::write(root.join(file), text).expect("write");
    }
    dir
}

#[test]
fn an_import_shows_its_steps_and_a_summary() {
    let dir = cargo_project();
    let run = shibac(
        dir.path(),
        &["import", "rs", "out", "--progress=always"],
        &[],
    );
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let (frames, text) = split(&run.stderr);
    assert_eq!(text, "", "{:?}", run.stderr);
    let steps = [
        "step 1/6 reading the project",
        "step 2/6 converting 0/2 files",
        "step 3/6 writing the new project",
        "step 4/6 rewriting in shiba's idioms 0/2 packages",
        "step 5/6 checking 0/2 packages",
        "step 6/6 writing PORT.md",
    ];
    let mut left = frames.iter();
    for step in steps {
        assert!(
            left.any(|frame| frame.contains(step)),
            "no `{step}` in its place: {frames:?}"
        );
    }
    // The bar never goes back, and the compiler's own passes are not shown.
    let shares: Vec<u32> = (frames.iter())
        .map(|frame| {
            let (_, rest) = frame.split_once(']').expect("a bar");
            let (share, _) = rest.split_once('%').expect("a share");
            share.trim().parse().expect("a number")
        })
        .collect();
    assert!(shares.is_sorted(), "{shares:?}");
    assert!(!run.stderr.contains(" stage "), "{:?}", run.stderr);
    for wanted in [
        "imported 2 packages to ",
        "\n  package  files  lines  tests  errors\n",
        "\n  total        2 ",
        "\n  compared ",
        "\nnext:\n  1. ",
        "PORT.md` says what is left to do\n",
    ] {
        assert!(
            run.stdout.contains(wanted),
            "no {wanted:?} in {}",
            run.stdout
        );
    }

    let quiet = cargo_project();
    let run = shibac(quiet.path(), &["import", "rs", "out", "--no-check"], &[]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.stderr, "");
    assert!(run.stdout.contains("      -\n"), "{}", run.stdout);
}

/// A name in `Cargo.toml` may hold anything.
#[test]
fn an_import_prints_no_escapes_of_the_project() {
    let dir = cargo_project();
    let root = dir.path().join("rs");
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
        [dependencies]\nodd = { version = \"1\", package = \"o\\u001b[2Jdd\" }\n";
    fs::write(root.join("Cargo.toml"), manifest).expect("write");
    fs::write(
        root.join("src/lib.rs"),
        "pub fn one() -> i32 { odd::one() }\n",
    )
    .expect("write");
    let run = shibac(dir.path(), &["import", "rs", "out", "--no-check"], &[]);
    let all = run.stdout + &run.stderr;
    assert!(!all.contains('\u{1b}'), "{all:?}");
    assert!(run.code != 0 || all.contains("`o?[2Jdd`"), "{all:?}");

    // Nor does one that fails.
    for (text, at) in [
        (
            "[package]\nname = \"a\\u001b[31mb\"\nversion = \"0.1.0\"\n",
            "a?[31mb",
        ),
        ("[package]\nname = \"a\"\n\u{1b}[31m = 1\n", "?[31m"),
    ] {
        fs::write(root.join("Cargo.toml"), text).expect("write");
        let run = shibac(dir.path(), &["import", "rs", "other"], &[]);
        let all = run.stdout + &run.stderr;
        assert_ne!(run.code, 0, "{all}");
        assert!(all.contains(at) && !all.contains('\u{1b}'), "{all:?}");
    }
}

/// Only what needs a decision is named.
#[test]
fn an_import_names_the_crates_that_are_left() {
    let dir = cargo_project();
    let root = dir.path().join("rs");
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
        [dependencies]\nasync-trait = \"0.1\"\nodd = \"1\"\n";
    fs::write(root.join("Cargo.toml"), manifest).expect("write");
    let code = "use async_trait::async_trait;\n\n#[async_trait]\npub trait Get {\n    \
        async fn get(&self) -> i32;\n}\n\npub fn one() -> i32 { odd::one() }\n";
    fs::write(root.join("src/lib.rs"), code).expect("write");
    let run = shibac(dir.path(), &["import", "rs", "out", "--no-check"], &[]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let wanted = "replace or drop these crates: `odd`\n";
    assert!(run.stdout.contains(wanted), "{}", run.stdout);
    let port = fs::read_to_string(dir.path().join("out/PORT.md")).expect("read");
    assert!(port.contains("- **`odd`**"), "{port}");
    assert!(!port.contains("**`async-trait`**"), "{port}");
}
