use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use shiba_eval::{Config, ContextKind, Lang, DEFAULT_MODEL_CMD};

#[derive(Parser)]
#[command(
    name = "shiba-eval",
    version,
    about = "Model eval harness: shiba vs Rust"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Ask the model for each task and language, compile, fix and run.
    Run(Box<RunArgs>),
    /// Two runs side by side; refused when their seed counts differ.
    Compare(Box<CompareArgs>),
    /// shibac invocations, failures and diagnostic codes in Claude Code
    /// JSONL transcripts.
    Failures(FailuresArgs),
    /// Bytes and estimated model tokens of each eval context; no model run.
    Context(ContextArgs),
}

#[derive(Args)]
struct ContextArgs {
    #[arg(long, default_value = "lean")]
    context: ContextKind,
    #[arg(long, default_value = "shibac")]
    shibac: PathBuf,
    #[arg(long, default_value = "SPEC.md")]
    spec: PathBuf,
    #[arg(long = "std", default_value = "std")]
    std_dir: PathBuf,
    #[arg(long, default_value = "eval/tasks")]
    tasks: PathBuf,
    #[arg(long)]
    json: bool,
}

fn context_report(a: &ContextArgs) -> shiba_eval::Result<String> {
    use shiba_eval::prompt::{estimate, Context};
    let err =
        |p: &std::path::Path, e: std::io::Error| shiba_eval::Error(format!("{}: {e}", p.display()));
    let spec = shiba_eval::read_doc(&a.spec).map_err(|e| err(&a.spec, e))?;
    let std_dir = std::fs::canonicalize(&a.std_dir).map_err(|e| err(&a.std_dir, e))?;
    let tasks = shiba_eval::task::load_tasks(&a.tasks, &[])?;
    let shibac = std::fs::canonicalize(&a.shibac).map_err(|e| err(&a.shibac, e))?;
    let ctx = Context::shiba(&shibac, &spec, &std_dir, a.context, Duration::from_mins(1))?;
    let mut rows = Vec::new();
    for lang in Lang::ALL {
        let e = estimate(&ctx, lang, &tasks);
        rows.push((lang, e));
    }
    if a.json {
        let v: Vec<_> = rows
            .iter()
            .map(|(l, e)| {
                serde_json::json!({
                    "lang": l.name(),
                    "context": if *l == Lang::Shiba { a.context.name() } else { "rust" },
                    "shared_bytes": e.shared_bytes,
                    "regex_tokens": e.regex_tokens,
                    "model_tokens": e.model_tokens,
                    "task_bytes": e.task_bytes,
                })
            })
            .collect();
        return Ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&v).unwrap_or_default()
        ));
    }
    let mut out = String::from("lang  context  shared B  regex tok  model tok  task B\n");
    for (l, e) in rows {
        let c = if l == Lang::Shiba {
            a.context.name()
        } else {
            "-"
        };
        out += &format!(
            "{:<5} {:<8} {:>8}  {:>9}  {:>9}  {:>6}\n",
            l.name(),
            c,
            e.shared_bytes,
            e.regex_tokens,
            e.model_tokens,
            e.task_bytes
        );
    }
    Ok(out)
}

#[derive(Args)]
struct FailuresArgs {
    /// Transcript files, or directories of `*.jsonl`.
    #[arg(required = true)]
    paths: Vec<PathBuf>,
    /// Repeated failures to list.
    #[arg(long, default_value_t = 10)]
    top: usize,
}

#[derive(Args)]
struct CompareArgs {
    /// The newer run's `report.json`.
    a: PathBuf,
    /// The baseline run's `report.json`.
    b: PathBuf,
}

#[derive(Args)]
struct RunArgs {
    #[arg(long, default_value = "eval/tasks")]
    tasks: PathBuf,
    /// Shell command; prompt on stdin, answer (claude JSON or text) on stdout.
    #[arg(long, default_value = DEFAULT_MODEL_CMD)]
    model_cmd: String,
    #[arg(long, default_value = "shibac")]
    shibac: PathBuf,
    #[arg(long, default_value = "rustc")]
    rustc: PathBuf,
    #[arg(long, value_delimiter = ',', default_value = "shiba,rust")]
    langs: Vec<Lang>,
    #[arg(long, default_value_t = 3)]
    max_fixes: u32,
    /// Per compile and per program run.
    #[arg(long, default_value_t = 10)]
    timeout_secs: u64,
    /// Per model call.
    #[arg(long, default_value_t = 600)]
    model_timeout_secs: u64,
    #[arg(long, default_value = "eval/out")]
    out: PathBuf,
    /// Task ids, comma-separated.
    #[arg(long, value_delimiter = ',')]
    only: Vec<String>,
    /// SPEC.md, sliced into shiba prompts.
    #[arg(long, default_value = "SPEC.md")]
    spec: PathBuf,
    /// The std package, for `shibac api`.
    #[arg(long = "std", default_value = "std")]
    std_dir: PathBuf,
    /// Shiba prompt context: `lean` (`shibac primer` alone, no SPEC slice;
    /// `primer` is an alias), `spec` (a SPEC subset plus the primer's
    /// std surface) or `full` (SPEC §2–§7/§10/§16, all std with docs).
    #[arg(long, default_value = "lean")]
    context: ContextKind,
    /// Task runs in parallel.
    #[arg(long, default_value_t = 1)]
    jobs: usize,
    /// How many times each (task, language) runs; the report shows the mean
    /// and the min-max spread. Three seeds cannot resolve a few points — a run
    /// of unchanged code moved the first-try rate 14 points — so the default
    /// is five.
    #[arg(long, default_value_t = 5)]
    seeds: usize,
    /// Run programs unconfined when neither `sandbox-exec` nor `bwrap` exists.
    #[arg(long)]
    allow_unsandboxed: bool,
    /// On macOS, honour `sandbox.txt` grants (fork+exec of listed tools,
    /// host loopback TCP), which `sandbox-exec` cannot fully contain.
    #[arg(long)]
    allow_task_grants: bool,
}

fn main() -> ExitCode {
    let a = match Cli::parse().cmd {
        Cmd::Run(a) => *a,
        Cmd::Failures(a) => {
            return match shiba_eval::failures::report(&a.paths, a.top) {
                Ok(t) => {
                    print!("{t}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("shiba-eval: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Cmd::Context(a) => {
            return match context_report(&a) {
                Ok(t) => {
                    print!("{t}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("shiba-eval: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Cmd::Compare(a) => {
            return match shiba_eval::compare::compare(&a.a, &a.b) {
                Ok(table) => {
                    print!("{table}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("shiba-eval: {e}");
                    ExitCode::FAILURE
                }
            }
        }
    };
    let config = Config {
        tasks_dir: a.tasks,
        model_cmd: a.model_cmd,
        shibac: a.shibac,
        rustc: a.rustc,
        langs: a.langs,
        max_fixes: a.max_fixes,
        timeout: Duration::from_secs(a.timeout_secs),
        model_timeout: Duration::from_secs(a.model_timeout_secs),
        out_dir: a.out,
        only: a.only,
        spec: a.spec,
        std_dir: a.std_dir,
        context: a.context,
        jobs: a.jobs,
        seeds: a.seeds.max(1),
        allow_unsandboxed: a.allow_unsandboxed,
        allow_task_grants: a.allow_task_grants,
    };
    match shiba_eval::run(&config) {
        Ok(out) => {
            print!("{}", out.report.to_markdown());
            println!("\nreport: {}", out.dir.join("report.md").display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("shiba-eval: {e}");
            ExitCode::FAILURE
        }
    }
}
