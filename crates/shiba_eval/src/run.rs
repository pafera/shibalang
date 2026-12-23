//! The loop: for each task and language, attempts `1..=1 + max_fixes` of
//! prompt, answer, compile, run, compare; a pass or a model error ends it.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use crate::lang::{self, Toolchain};
use crate::model::{extract_code, Model, Prompt, Usage};
use crate::prompt::{self, Context, Failure, Previous};
use crate::task::{Lang, Task};
use crate::{Error, Result, ScratchDir};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Includes an answer with no fenced code block.
    CompileError,
    /// Non-zero exit, signal or timeout.
    RuntimeError,
    WrongOutput,
    Pass,
    /// The model command failed, timed out or reported `is_error`.
    ModelError,
}

impl Kind {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Kind::CompileError => "compile_error",
            Kind::RuntimeError => "runtime_error",
            Kind::WrongOutput => "wrong_output",
            Kind::Pass => "pass",
            Kind::ModelError => "model_error",
        }
    }

    #[must_use]
    pub fn letter(self) -> char {
        match self {
            Kind::CompileError => 'C',
            Kind::RuntimeError => 'R',
            Kind::WrongOutput => 'W',
            Kind::Pass => 'P',
            Kind::ModelError => 'M',
        }
    }

    /// The program built.
    #[must_use]
    pub fn compiled(self) -> bool {
        matches!(self, Kind::RuntimeError | Kind::WrongOutput | Kind::Pass)
    }
}

#[derive(Debug, Clone)]
pub struct Attempt {
    pub n: u32,
    pub kind: Kind,
    pub usage: Usage,
    pub model_wall: Duration,
    /// `None` when nothing was compiled.
    pub compile_wall: Option<Duration>,
    pub run_wall: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct TaskResult {
    pub task: String,
    pub lang: Lang,
    /// Which `--seeds` run produced this (0 when there is one).
    pub seed: usize,
    pub attempts: Vec<Attempt>,
}

impl TaskResult {
    #[must_use]
    pub fn passed(&self) -> bool {
        self.attempts.last().is_some_and(|a| a.kind == Kind::Pass)
    }
}

/// What every task run shares.
pub struct Env<'a, M> {
    pub model: &'a M,
    pub toolchain: Toolchain,
    pub ctx: Context,
    pub max_fixes: u32,
    /// `attempts/` under the run directory.
    pub attempts_dir: PathBuf,
    /// Holds `context.<lang>.txt`, see [`write_contexts`]; absolute.
    pub context_dir: PathBuf,
}

/// The shared context file for `lang` under `dir`.
#[must_use]
pub fn context_file(dir: &Path, lang: Lang) -> PathBuf {
    dir.join(format!("context.{lang}.txt"))
}

/// Writes each language's [`prompt::shared`] text once, so every task reads
/// the same bytes.
pub fn write_contexts(ctx: &Context, langs: &[Lang], dir: &Path) -> Result<()> {
    for &lang in langs {
        let path = context_file(dir, lang);
        fs::write(&path, prompt::shared(ctx, lang))
            .map_err(|e| Error(format!("{}: {e}", path.display())))?;
    }
    Ok(())
}

/// Runs every (task, lang) pair, `jobs` at a time; results in input order,
/// then the errors of pairs that ended the run (a build timeout), so the
/// finished ones still reach the report.
#[must_use]
pub fn run_all<M: Model + Sync>(
    env: &Env<'_, M>,
    tasks: &[Task],
    langs: &[Lang],
    jobs: usize,
    seeds: usize,
) -> (Vec<TaskResult>, Vec<Error>) {
    let work: Vec<(&Task, Lang, usize)> = (0..seeds.max(1))
        .flat_map(|seed| {
            tasks
                .iter()
                .flat_map(move |t| langs.iter().map(move |&l| (t, l, seed)))
        })
        .collect();
    let next = AtomicUsize::new(0);
    let slots: Mutex<Vec<Option<Result<TaskResult>>>> =
        Mutex::new((0..work.len()).map(|_| None).collect());
    let worker = || loop {
        let i = next.fetch_add(1, Ordering::Relaxed);
        let Some(&(task, lang, seed)) = work.get(i) else {
            break;
        };
        let r = solve(env, task, lang, seed);
        if let Ok(r) = &r {
            let kinds: String = r.attempts.iter().map(|a| a.kind.letter()).collect();
            eprintln!("{} {} seed {seed}: {kinds}", r.task, r.lang);
        }
        slots.lock().unwrap()[i] = Some(r);
    };
    thread::scope(|s| {
        for _ in 1..jobs.max(1) {
            s.spawn(worker);
        }
        worker();
    });
    let mut done = Vec::new();
    let mut aborted = Vec::new();
    for r in slots.into_inner().unwrap() {
        match r.expect("every slot is filled") {
            Ok(r) => done.push(r),
            Err(e) => aborted.push(e),
        }
    }
    (done, aborted)
}

/// One task in one language.
pub fn solve<M: Model>(
    env: &Env<'_, M>,
    task: &Task,
    lang: Lang,
    seed: usize,
) -> Result<TaskResult> {
    let mut attempts = Vec::new();
    let mut previous: Option<(String, Failure)> = None;
    // A task the sandbox cannot contain fails once, by itself: returning an
    // error here would end every later task and write no report.
    if let Some(why) = lang::task_grant_refusal(&env.toolchain, task) {
        eprintln!("{} {lang} seed {seed}: R ({why})", task.id);
        let path = env
            .attempts_dir
            .join(format!("{}.{lang}.{seed}.1.feedback.txt", task.id));
        fs::write(&path, format!("{why}\n"))
            .map_err(|e| Error(format!("{}: {e}", path.display())))?;
        return Ok(TaskResult {
            task: task.id.clone(),
            lang,
            seed,
            attempts: vec![Attempt {
                n: 1,
                kind: Kind::RuntimeError,
                usage: Usage::default(),
                model_wall: Duration::ZERO,
                compile_wall: None,
                run_wall: None,
            }],
        });
    }
    let shared = prompt::shared(&env.ctx, lang);
    let shared_file = context_file(&env.context_dir, lang);
    for n in 1..=1 + env.max_fixes {
        let prev = previous
            .as_ref()
            .map(|(code, failure)| Previous { code, failure });
        let prompt = prompt::task_text(task, lang, n, prev.as_ref());
        let save = |part: &str, text: &str| {
            let path = env
                .attempts_dir
                .join(format!("{}.{lang}.{seed}.{n}.{part}.txt", task.id));
            fs::write(&path, text).map_err(|e| Error(format!("{}: {e}", path.display())))
        };
        save("prompt", &prompt)?;
        let start = Instant::now();
        let reply = env.model.ask(&Prompt {
            shared: &shared,
            shared_file: &shared_file,
            task: &prompt,
        });
        let model_wall = start.elapsed();
        let mut attempt = Attempt {
            n,
            kind: Kind::ModelError,
            usage: Usage::default(),
            model_wall,
            compile_wall: None,
            run_wall: None,
        };
        let reply = match reply {
            Ok(r) => r,
            Err(e) => {
                save("feedback", &format!("{e}\n"))?;
                attempts.push(attempt);
                break;
            }
        };
        save("answer", &reply.text)?;
        attempt.usage = reply.usage;
        let failure = match extract_code(&reply.text, lang) {
            None => {
                attempt.kind = Kind::CompileError;
                (reply.text, Failure::NoCode)
            }
            Some(code) => {
                // The same code again builds and runs the same: reuse the verdict.
                let again = match (&previous, attempts.last()) {
                    (Some((last, f)), Some(a)) if *last == code && *f != Failure::NoCode => {
                        Some((a.kind, f.clone(), a.compile_wall, a.run_wall))
                    }
                    _ => None,
                };
                let (kind, failure) = if let Some((kind, f, compile, run)) = again {
                    (attempt.compile_wall, attempt.run_wall) = (compile, run);
                    (kind, Some(f))
                } else {
                    check(env, task, lang, &code, &mut attempt)?
                };
                attempt.kind = kind;
                match failure {
                    None => {
                        attempts.push(attempt);
                        break;
                    }
                    Some(f) => (code, f),
                }
            }
        };
        save("feedback", &failure.1.render())?;
        attempts.push(attempt);
        previous = Some(failure);
    }
    Ok(TaskResult {
        task: task.id.clone(),
        lang,
        seed,
        attempts,
    })
}

/// Builds of one answer tried before a timeout fails the run.
const BUILD_TRIES: u32 = 3;

/// Compiles and runs `code`; `None` failure is a pass.
fn check<M>(
    env: &Env<'_, M>,
    task: &Task,
    lang: Lang,
    code: &str,
    attempt: &mut Attempt,
) -> Result<(Kind, Option<Failure>)> {
    let io = |e: std::io::Error| Error(format!("{} {lang}: {e}", task.id));
    // A build that hits its time limit says nothing about the code: retry, then
    // fail the run rather than call it a compile error.
    let mut tries = 0;
    let (dir, compiled) = loop {
        let dir = ScratchDir::new("shiba-eval-build").map_err(io)?;
        let compiled = lang::compile(&env.toolchain, lang, task, code, dir.path()).map_err(io)?;
        tries += 1;
        if !compiled.timed_out {
            break (dir, compiled);
        }
        if tries == BUILD_TRIES {
            return Err(Error(format!(
                "{} {lang}: the build timed out {tries} times after {} s (host overloaded? \
                 raise --timeout); not a verdict on the answer",
                task.id,
                env.toolchain.timeout.as_secs()
            )));
        }
    };
    attempt.compile_wall = Some(compiled.wall);
    let exe = match compiled.result {
        Ok(exe) => exe,
        Err(diagnostics) => return Ok((Kind::CompileError, Some(Failure::Compile(diagnostics)))),
    };
    let fin = lang::execute(&env.toolchain, &exe, task, dir.path()).map_err(io)?;
    attempt.run_wall = Some(fin.wall);
    let stdout = String::from_utf8_lossy(&fin.stdout);
    let diff = (stdout != task.expected).then(|| prompt::diff(&task.expected, &stdout));
    // Over the cap is a failure even if the kept head matches.
    let cut = fin.truncated.then(|| {
        format!(
            "(output passed the {} MiB cap and was cut)\n",
            crate::OUTPUT_CAP >> 20
        )
    });
    Ok(match fin.status {
        Some(s) if s.success() && cut.is_none() && diff.is_none() => (Kind::Pass, None),
        Some(s) if s.success() => (
            Kind::WrongOutput,
            Some(Failure::WrongOutput {
                diff: cut.unwrap_or_default() + &diff.unwrap_or_default(),
            }),
        ),
        status => (
            Kind::RuntimeError,
            Some(Failure::Runtime {
                code: status.and_then(|s| s.code()),
                timed_out: status.is_none(),
                stderr: String::from_utf8_lossy(&fin.stderr).into_owned()
                    + cut.as_deref().unwrap_or(""),
                diff,
            }),
        ),
    })
}

/// `eval/out/<UTC yyyymmdd-hhmmss>[-n]`, created.
pub fn create_run_dir(out: &Path) -> Result<(String, PathBuf)> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let stamp = utc_stamp(secs);
    fs::create_dir_all(out).map_err(|e| Error(format!("{}: {e}", out.display())))?;
    for n in 1.. {
        let id = if n == 1 {
            stamp.clone()
        } else {
            format!("{stamp}-{n}")
        };
        let dir = out.join(&id);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok((id, dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(Error(format!("{}: {e}", dir.display()))),
        }
    }
    unreachable!()
}

/// `yyyymmdd-hhmmss` in UTC.
fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ModelError, Reply};
    use std::cell::RefCell;

    #[test]
    fn stamp() {
        assert_eq!(utc_stamp(0), "19700101-000000");
        assert_eq!(utc_stamp(1_793_965_845), "20261106-115045");
        assert_eq!(utc_stamp(951_782_400), "20000229-000000");
    }

    /// Answers from a list, in order; records the prompts.
    struct Canned {
        answers: Vec<Result<&'static str, ()>>,
        prompts: RefCell<Vec<String>>,
    }

    #[test]
    fn context_file_holds_the_shared_prompt_prefix() {
        let out = ScratchDir::new("shiba-eval-ctx").unwrap();
        let ctx = Context::default();
        write_contexts(&ctx, &[Lang::Rust], out.path()).unwrap();
        let file = fs::read_to_string(context_file(out.path(), Lang::Rust)).unwrap();
        assert_eq!(file, prompt::shared(&ctx, Lang::Rust));
        let whole = prompt::build(&ctx, &rust_task(), Lang::Rust, 2, None);
        assert!(whole.starts_with(&file));
    }

    impl Model for Canned {
        fn ask(&self, prompt: &Prompt<'_>) -> Result<Reply, ModelError> {
            let mut p = self.prompts.borrow_mut();
            p.push(prompt.whole());
            match self.answers[p.len() - 1] {
                Ok(text) => Ok(Reply {
                    text: text.into(),
                    usage: Usage::default(),
                    wall: Duration::ZERO,
                }),
                Err(()) => Err(ModelError::Reported("down".into())),
            }
        }
    }

    fn rust_task() -> Task {
        Task {
            id: "01-echo".into(),
            dir: PathBuf::new(),
            spec: "Print the argument and stdin.".into(),
            expected: "x in\n".into(),
            stdin: Some("in".into()),
            args: vec!["x".into()],
            kind: crate::task::Kind::Write,
            files: Vec::new(),
            needs: crate::task::Needs::default(),
        }
    }

    fn solve_with(
        answers: Vec<Result<&'static str, ()>>,
    ) -> (TaskResult, Vec<String>, PathBuf, ScratchDir) {
        let out = ScratchDir::new("shiba-eval-test").unwrap();
        let model = Canned {
            answers,
            prompts: RefCell::new(Vec::new()),
        };
        let env = Env {
            model: &model,
            toolchain: Toolchain {
                shibac: "shibac".into(),
                rustc: "rustc".into(),
                // Bounds a hang, not a speed: a 30 s rustc budget timed out
                // under a loaded test run and read as a compile error.
                timeout: Duration::from_mins(3),
                sandbox: lang::Sandbox::detect(),
                allow_unsandboxed: true,
                allow_task_grants: true,
            },
            ctx: Context::default(),
            max_fixes: 3,
            attempts_dir: out.path().to_path_buf(),
            context_dir: out.path().to_path_buf(),
        };
        let r = solve(&env, &rust_task(), Lang::Rust, 0).unwrap();
        let dir = out.path().to_path_buf();
        (r, model.prompts.into_inner(), dir, out)
    }

    const GOOD: &str = "```rust\nuse std::io::Read;\nfn main() {\n    let mut s = String::new();\n    std::io::stdin().read_to_string(&mut s).unwrap();\n    println!(\"{} {s}\", std::env::args().nth(1).unwrap());\n}\n```";

    #[test]
    fn loop_fixes_until_pass() {
        let (r, prompts, dir, _keep) = solve_with(vec![
            Ok("no code here"),
            Ok("```rust\nfn main() { let x: i32 = \"s\"; }\n```"),
            Ok("```rust\nfn main() { println!(\"x\"); }\n```"),
            Ok(GOOD),
        ]);
        let kinds: Vec<Kind> = r.attempts.iter().map(|a| a.kind).collect();
        assert_eq!(
            kinds,
            [
                Kind::CompileError,
                Kind::CompileError,
                Kind::WrongOutput,
                Kind::Pass
            ]
        );
        assert!(r.passed());
        assert!(r.attempts[0].compile_wall.is_none());
        assert!(r.attempts[1].compile_wall.is_some() && r.attempts[1].run_wall.is_none());
        assert!(
            prompts[1].contains("no fenced code block"),
            "{}",
            prompts[1]
        );
        assert!(prompts[2].contains("mismatched types"), "{}", prompts[2]);
        assert!(prompts[3].contains("-x in\n+x\n"), "{}", prompts[3]);
        for f in [
            "01-echo.rust.0.1.prompt.txt",
            "01-echo.rust.0.1.answer.txt",
            "01-echo.rust.0.1.feedback.txt",
            "01-echo.rust.0.4.answer.txt",
        ] {
            assert!(dir.join(f).is_file(), "{f}");
        }
        assert!(!dir.join("01-echo.rust.0.4.feedback.txt").exists());
    }

    #[test]
    fn runtime_error_then_model_error_stops() {
        let (r, prompts, dir, _keep) = solve_with(vec![
            Ok("```rust\nfn main() { std::process::exit(3) }\n```"),
            Err(()),
        ]);
        let kinds: Vec<Kind> = r.attempts.iter().map(|a| a.kind).collect();
        assert_eq!(kinds, [Kind::RuntimeError, Kind::ModelError]);
        assert_eq!(prompts.len(), 2);
        assert!(prompts[1].contains("exited with code 3"), "{}", prompts[1]);
        let fb = fs::read_to_string(dir.join("01-echo.rust.0.2.feedback.txt")).unwrap();
        assert_eq!(fb, "model reported an error: down\n");
    }

    #[test]
    fn output_over_the_cap_fails() {
        let (r, prompts, _dir, _keep) = solve_with(vec![
            Ok("```rust\nfn main() { print!(\"{}\", \"x\".repeat(2 << 20)); }\n```"),
            Err(()),
        ]);
        assert_eq!(r.attempts[0].kind, Kind::WrongOutput);
        assert!(prompts[1].contains("1 MiB cap"), "{}", prompts[1]);
        assert!(prompts[1].len() < 20_000, "{}", prompts[1].len());
    }

    #[test]
    #[cfg(unix)] // a `#!/bin/sh` script stands in for rustc
    fn a_build_timeout_fails_the_run_not_the_answer() {
        use std::os::unix::fs::PermissionsExt;
        let out = ScratchDir::new("shiba-eval-test").unwrap();
        let slow = out.path().join("rustc");
        fs::write(&slow, "#!/bin/sh\nsleep 5\n").unwrap();
        fs::set_permissions(&slow, fs::Permissions::from_mode(0o755)).unwrap();
        let model = Canned {
            answers: vec![Ok(GOOD); 3],
            prompts: RefCell::new(Vec::new()),
        };
        let env = Env {
            model: &model,
            toolchain: Toolchain {
                shibac: "shibac".into(),
                rustc: slow,
                timeout: Duration::from_millis(1),
                sandbox: lang::Sandbox::detect(),
                allow_unsandboxed: true,
                allow_task_grants: true,
            },
            ctx: Context::default(),
            max_fixes: 3,
            attempts_dir: out.path().to_path_buf(),
            context_dir: out.path().to_path_buf(),
        };
        let err = solve(&env, &rust_task(), Lang::Rust, 0).unwrap_err();
        assert!(err.0.contains("timed out 3 times"), "{}", err.0);
        // Never fed back to the model as a compile error.
        assert_eq!(model.prompts.borrow().len(), 1);
    }
}
