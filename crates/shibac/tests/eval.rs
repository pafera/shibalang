//! The eval loop end to end, with `eval/fake-model.sh` answering from
//! the canned files in `eval/fake/` instead of a real model.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};
use shiba_eval::prompt::{spec_slice, std_api, Context};
use shiba_eval::{Config, ContextKind, Lang};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn config(model_cmd: String, only: &[&str], out: &Path) -> Config {
    let repo = repo();
    Config {
        tasks_dir: repo.join("eval/tasks"),
        model_cmd,
        shibac: env!("CARGO_BIN_EXE_shibac").into(),
        rustc: "rustc".into(),
        langs: vec![Lang::Shiba, Lang::Rust],
        max_fixes: 3,
        seeds: 1,
        // A build's own limit, not a thing any test asserts on: a cold
        // `shibac build` takes 10 s on an idle host and over 30 s when the
        // load is 20+, and a timeout there shows up as a spurious
        // `compile_error` in the report these tests compare exactly.
        timeout: Duration::from_mins(2),
        model_timeout: Duration::from_secs(30),
        out_dir: out.to_path_buf(),
        only: only.iter().map(|s| (*s).to_string()).collect(),
        spec: repo.join("SPEC.md"),
        std_dir: repo.join("std"),
        context: ContextKind::Lean,
        jobs: 8,
        // Canned answers, not model code.
        allow_unsandboxed: true,
        allow_task_grants: true,
    }
}

fn report(dir: &Path) -> Value {
    let text = std::fs::read_to_string(dir.join("report.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// `task lang` → attempt kinds.
fn kinds(report: &Value) -> Vec<String> {
    report["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let ks: Vec<&str> = r["attempts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a["kind"].as_str().unwrap())
                .collect();
            format!(
                "{} {}: {}",
                r["task"].as_str().unwrap(),
                r["lang"].as_str().unwrap(),
                ks.join(" ")
            )
        })
        .collect()
}

#[test]
fn fake_model_run_reports_exact_metrics() {
    let repo = repo();
    let out = tempfile::tempdir().unwrap();
    let cmd = format!(
        "sh '{}' '{}'",
        repo.join("eval/fake-model.sh").display(),
        repo.join("eval/fake").display()
    );
    let only = [
        "01-fizzbuzz",
        "02-fibonacci",
        "06-run-length",
        "07-roman-numerals",
    ];
    let outcome = shiba_eval::run(&config(cmd, &only, out.path())).unwrap();
    assert!(outcome.dir.starts_with(out.path()));
    assert!(outcome.dir.join("report.md").is_file());
    let r = report(&outcome.dir);
    assert_eq!(
        kinds(&r),
        [
            "01-fizzbuzz shiba: pass",
            "01-fizzbuzz rust: pass",
            "02-fibonacci shiba: compile_error pass",
            "02-fibonacci rust: compile_error pass",
            "06-run-length shiba: wrong_output wrong_output pass",
            "06-run-length rust: compile_error pass",
            "07-roman-numerals shiba: wrong_output wrong_output wrong_output wrong_output",
            "07-roman-numerals rust: pass",
        ]
    );
    let pick = |lang: &str| {
        let m = &r["metrics"][lang];
        json!({
            "tasks": m["tasks"],
            "first_try_compile_rate": m["first_try_compile_rate"],
            "first_try_pass_rate": m["first_try_pass_rate"],
            "final_pass_rate": m["final_pass_rate"],
            "model_errors": m["model_errors"],
            "mean_fixes_passing": m["mean_fixes_passing"],
            "mean_fixes_all": m["mean_fixes_all"],
        })
    };
    assert_eq!(
        pick("shiba"),
        json!({
            "tasks": 4,
            "first_try_compile_rate": 0.75,
            "first_try_pass_rate": 0.25,
            "final_pass_rate": 0.75,
            "model_errors": 0,
            "mean_fixes_passing": 1.0,
            "mean_fixes_all": 1.5,
        })
    );
    assert_eq!(
        pick("rust"),
        json!({
            "tasks": 4,
            "first_try_compile_rate": 0.5,
            "first_try_pass_rate": 0.5,
            "final_pass_rate": 1.0,
            "model_errors": 0,
            "mean_fixes_passing": 0.5,
            "mean_fixes_all": 0.5,
        })
    );
    // The type and borrow errors reached the fix prompts.
    let attempts = outcome.dir.join("attempts");
    let feedback = |name: &str| std::fs::read_to_string(attempts.join(name)).unwrap();
    assert!(feedback("02-fibonacci.rust.0.1.feedback.txt").contains("E0502"));
    assert!(feedback("02-fibonacci.shiba.0.1.feedback.txt").contains("E0710"));
    assert!(feedback("06-run-length.rust.0.1.feedback.txt").contains("no fenced code block"));
}

#[test]
fn failing_model_command_is_a_model_error() {
    let out = tempfile::tempdir().unwrap();
    let outcome = shiba_eval::run(&config(
        "echo broken >&2; exit 3".into(),
        &["01-fizzbuzz"],
        out.path(),
    ))
    .unwrap();
    let r = report(&outcome.dir);
    assert_eq!(
        kinds(&r),
        [
            "01-fizzbuzz shiba: model_error",
            "01-fizzbuzz rust: model_error"
        ]
    );
    for lang in ["shiba", "rust"] {
        let m = &r["metrics"][lang];
        assert_eq!(m["model_errors"], 1, "{lang}");
        assert_eq!(m["final_pass_rate"], 0.0, "{lang}");
    }
    assert!(outcome.dir.join("report.md").is_file());
}

/// A task whose `sandbox.txt` needs fork/exec fails on its own: the run
/// finishes and writes a report, instead of ending every later task.
#[test]
fn a_task_that_needs_grants_fails_alone_and_the_run_finishes() {
    if shiba_eval::lang::Sandbox::detect() != shiba_eval::lang::Sandbox::SandboxExec {
        return; // bwrap contains fork/exec, so there is nothing to refuse
    }
    let out = tempfile::tempdir().unwrap();
    let cmd = format!(
        "sh '{}' '{}'",
        repo().join("eval/fake-model.sh").display(),
        repo().join("eval/fake").display()
    );
    let mut c = config(cmd, &["38-cmd-pipeline", "01-fizzbuzz"], out.path());
    c.allow_task_grants = false;
    let outcome = shiba_eval::run(&c).unwrap();
    assert!(outcome.dir.join("report.md").is_file());
    let r = report(&outcome.dir);
    assert_eq!(
        kinds(&r),
        [
            "01-fizzbuzz shiba: pass",
            "01-fizzbuzz rust: pass",
            "38-cmd-pipeline shiba: runtime_error",
            "38-cmd-pipeline rust: runtime_error",
        ]
    );
    let feedback = std::fs::read_to_string(
        outcome
            .dir
            .join("attempts/38-cmd-pipeline.shiba.0.1.feedback.txt"),
    )
    .unwrap();
    assert!(feedback.contains("--allow-task-grants"), "{feedback}");
}

/// A build that keeps timing out ends the run, but the tasks that
/// finished still get `report.json` and `report.md`.
#[test]
fn a_build_timeout_still_writes_the_report() {
    use std::os::unix::fs::PermissionsExt;
    let out = tempfile::tempdir().unwrap();
    let rustc = out.path().join("rustc");
    std::fs::write(
        &rustc,
        "#!/bin/sh\nif /usr/bin/grep -qi fizz main.rs; then /bin/sleep 30; fi\nprintf '#!/bin/sh\\n' > main\n/bin/chmod +x main\n",
    )
    .unwrap();
    std::fs::set_permissions(&rustc, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cmd = format!(
        "sh '{}' '{}'",
        repo().join("eval/fake-model.sh").display(),
        repo().join("eval/fake").display()
    );
    let runs = out.path().join("runs");
    let mut c = config(cmd, &["01-fizzbuzz", "02-fibonacci"], &runs);
    c.langs = vec![Lang::Rust];
    c.rustc = rustc;
    c.timeout = Duration::from_secs(3);
    let err = shiba_eval::run(&c).unwrap_err();
    assert!(err.0.contains("timed out"), "{}", err.0);
    let dir = std::fs::read_dir(&runs)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(dir.join("report.md").is_file());
    let r = report(&dir);
    assert_eq!(kinds(&r).len(), 1, "{:?}", kinds(&r));
    assert!(kinds(&r)[0].starts_with("02-fibonacci rust: "));
    let aborted = r["aborted"].as_array().unwrap();
    assert_eq!(aborted.len(), 1);
    assert!(aborted[0].as_str().unwrap().contains("01-fizzbuzz rust"));
}

/// Identifiers after `sep` in `text`: `.name(`, `x::name(`, `use std::m`.
fn idents_after<'a>(text: &'a str, sep: &str) -> Vec<&'a str> {
    text.match_indices(sep)
        .map(|(i, _)| {
            let rest = &text[i + sep.len()..];
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            &rest[..end]
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// Whether `api` lists `name` as a signature or in a `Type: a, b` row.
/// `api` without variants, fields or trait members, which the
/// primer leaves to Rust's own names.
fn without_members(api: &str) -> String {
    let traits: Vec<&str> = api
        .lines()
        .filter_map(|line| line.strip_prefix("pub trait "))
        .map(|rest| rest.split(['<', ':', ' ']).next().unwrap_or(""))
        .collect();
    let member = |line: &str| {
        ["pub variant ", "pub field ", "pub type ", "pub const "]
            .iter()
            .any(|p| line.starts_with(p))
            || line.strip_prefix("pub fn ").is_some_and(|rest| {
                let owner = rest.split(['<', ':', '(']).next().unwrap_or("");
                rest[owner.len()..].starts_with(['<', ':']) && traits.contains(&owner)
            })
    };
    let mut kept: Vec<&str> = api.lines().filter(|line| !member(line)).collect();
    kept.push("");
    kept.join("\n")
}

fn lists_fn(api: &str, name: &str) -> bool {
    ["::", "fn "]
        .iter()
        .any(|p| api.contains(&format!("{p}{name}(")) || api.contains(&format!("{p}{name}<")))
        || api.lines().any(|line| {
            line.split_once(": ").is_some_and(|(owner, names)| {
                !owner.is_empty()
                    && !owner.contains(char::is_whitespace)
                    && names.split(", ").any(|n| n == name)
            })
        })
}

/// The `// std::<m>: A, b` index lines of `api` as `(m, names)`.
fn index_lines(api: &str) -> Vec<(&str, Vec<&str>)> {
    api.lines()
        .filter_map(|line| line.strip_prefix("// std::")?.split_once(": "))
        .map(|(m, names)| (m, names.split(", ").collect()))
        .collect()
}

/// Whether `name`, called in `code`, is an item of an indexed module: a
/// method of a type an index line names, or `m::name` of an indexed `m`.
fn indexed(full: &str, code: &str, index: &[(&str, Vec<&str>)], name: &str) -> bool {
    index.iter().any(|(m, names)| {
        names.contains(&name)
            || code.contains(&format!("{m}::{name}("))
            || names.iter().any(|t| {
                full.lines().any(|l| {
                    l.strip_prefix("pub fn ")
                        .or_else(|| l.strip_prefix("pub const fn "))
                        .and_then(|r| r.strip_prefix(*t))
                        .and_then(|r| r.split_once("::"))
                        .is_some_and(|(generics, rest)| {
                            (generics.is_empty() || generics.starts_with('<'))
                                && rest
                                    .strip_prefix(name)
                                    .is_some_and(|r| r.starts_with('(') || r.starts_with('<'))
                        })
                })
            })
    })
}

/// The lean context's measured size in bytes. A model reads it on every task,
/// so raise this only when it grows on purpose.
const LEAN_BUDGET: usize = 12_000;

#[test]
fn lean_context_is_smaller_than_spec_and_keeps_the_std_surface() {
    let repo = repo();
    let shibac = Path::new(env!("CARGO_BIN_EXE_shibac"));
    let spec = shiba_eval::read_doc(&repo.join("SPEC.md")).unwrap();
    let std_dir = repo.join("std");
    let t = Duration::from_mins(1);
    let lean = std_api(shibac, &std_dir, ContextKind::Lean, t).unwrap();
    let old = std_api(shibac, &std_dir, ContextKind::Spec, t).unwrap();
    let lean_ctx = Context::new(&spec_slice(&spec, ContextKind::Lean), &lean).shiba;
    let spec_ctx = Context::new(&spec_slice(&spec, ContextKind::Spec), &old).shiba;
    assert!(
        lean_ctx.len() < spec_ctx.len(),
        "lean {} vs spec {}",
        lean_ctx.len(),
        spec_ctx.len()
    );
    for rule in ["need parentheses", "// std::collections\n", "shibac fix"] {
        assert!(lean_ctx.contains(rule), "the lean context lacks {rule:?}");
    }
}

#[test]
fn lean_context_is_small_and_covers_the_reference_solutions() {
    let repo = repo();
    let shibac = Path::new(env!("CARGO_BIN_EXE_shibac"));
    let spec = shiba_eval::read_doc(&repo.join("SPEC.md")).unwrap();
    let std_dir = repo.join("std");
    let t = Duration::from_mins(1);
    let lean = std_api(shibac, &std_dir, ContextKind::Lean, t).unwrap();
    let full = std_api(shibac, &std_dir, ContextKind::Full, t).unwrap();
    let full = without_members(&full);
    let ctx = Context::new(&spec_slice(&spec, ContextKind::Lean), &lean).shiba;
    // Lean is the primer alone; the guard is its measured size.
    assert!(
        ctx.len() <= LEAN_BUDGET,
        "lean context is {} bytes, over the budget of {LEAN_BUDGET} by {} (crates/shibac/tests/eval.rs:LEAN_BUDGET); raise it if the growth is intended",
        ctx.len(),
        ctx.len().saturating_sub(LEAN_BUDGET)
    );
    assert!(lean.contains("// std::collections\n") && lean.contains("\nfn i64::saturating_from<"));
    // The surface is three tiers; a reference call is a signature, a
    // `Type: a, b` row, Rust's own, or a method of a type an index line names.
    let index = index_lines(&lean);
    // An item the lean API leaves out as Rust's own still counts as known.
    let as_rust = std::fs::read_to_string(repo.join("crates/shibac/src/primer_as_rust.txt"))
        .unwrap()
        .lines()
        .map(|line| format!("{line}(\n"))
        .collect::<String>();
    assert!(!lean.contains("fn i8::") && !lean.contains("fn f32::"));
    let mut missing = Vec::new();
    for entry in std::fs::read_dir(repo.join("eval/tasks")).unwrap() {
        let dir = entry.unwrap().path();
        let code = std::fs::read_to_string(dir.join("reference.shiba")).unwrap();
        let own = idents_after(&code, "fn ");
        for m in idents_after(&code, "use std::") {
            if !lean.contains(&format!("// std::{m}\n")) && !index.iter().any(|(i, _)| *i == m) {
                missing.push(format!("{}: std::{m}", dir.display()));
            }
        }
        // `.name` counts as a call only when called: `node.value` is a field.
        let methods = code.match_indices('.').filter_map(|(i, _)| {
            let rest = &code[i + 1..];
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
            let called = rest[end..].starts_with('(') || rest[end..].starts_with("::<");
            (end > 0 && called).then(|| &rest[..end])
        });
        let calls = methods.chain(idents_after(&code, "::"));
        for name in calls {
            let std_fn = lists_fn(&full, name) && !own.contains(&name);
            if std_fn
                && !lists_fn(&lean, name)
                && !lists_fn(&as_rust, name)
                && !indexed(&full, &code, &index, name)
            {
                missing.push(format!("{}: {name}", dir.display()));
            }
        }
    }
    assert!(missing.is_empty(), "lean API lacks {missing:?}");
}

/// The lean context keeps the primer, the `use` rule, stdin and every
/// std module a reference solution uses, and is not cut far under its budget.
/// Without the `use` rule and stdin, a model reads `/dev/stdin` and writes `io::`
/// with no `use`.
#[test]
fn lean_context_has_the_primer_stdin_and_the_reference_modules() {
    let repo = repo();
    let shibac = Path::new(env!("CARGO_BIN_EXE_shibac"));
    let spec = shiba_eval::read_doc(&repo.join("SPEC.md")).unwrap();
    let t = Duration::from_mins(1);
    let lean = std_api(shibac, &repo.join("std"), ContextKind::Lean, t).unwrap();
    let ctx = Context::new(&spec_slice(&spec, ContextKind::Lean), &lean).shiba;
    assert!(
        ctx.len() * 10 >= LEAN_BUDGET * 9,
        "lean context is {} bytes, under 90% of its budget {LEAN_BUDGET}",
        ctx.len()
    );
    for item in [
        "# Writing shiba",
        "need no `use`",
        "use std::io",
        "io::stdin().lines()",
        "\nfn stdin() -> Stdin\n",
        "\nStdin: ",
        "\nBufReader: ",
        "## The std surface",
    ] {
        assert!(ctx.contains(item), "the lean context lacks {item:?}");
    }
    let mut missing = Vec::new();
    for entry in std::fs::read_dir(repo.join("eval/tasks")).unwrap() {
        let code = std::fs::read_to_string(entry.unwrap().path().join("reference.shiba")).unwrap();
        for m in idents_after(&code, "use std::") {
            if !ctx.contains(&format!("// std::{m}\n")) && !ctx.contains(&format!("// std::{m}: "))
            {
                missing.push(m.to_string());
            }
        }
    }
    assert!(
        missing.is_empty(),
        "the lean context lacks std modules {missing:?}"
    );
}
