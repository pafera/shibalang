//! Differential fuzzer: random well-typed programs must check, build, run
//! without a signal, and print what the generator's interpreter predicts
//! (which includes one `drop` line per Drop value, in order).
//!
//! `SHIBA_FUZZ_ITERS=n` sets the iteration count (default 12), `SHIBA_FUZZ_SEED`
//! the first seed, `SHIBA_FUZZ_OUT=dir` saves failing programs. Reproduce one
//! with `SHIBA_FUZZ_SEED=<seed> SHIBA_FUZZ_ITERS=1`.

use crate::compile;
use crate::gen;
use crate::pool;

use std::sync::Mutex;

use compile::{compile, config, run, save, Outcome};
use shiba_driver::Emit;

/// Why a seed failed, or `None` when it passed.
fn check_seed(seed: u64) -> Option<String> {
    let program = gen::generate(seed);
    let source = program.source();
    let expected = program.expected();
    let fail = |why: String| {
        save(&format!("seed_{seed}.shiba"), &source);
        Some(format!(
            "seed {seed}: {why}\n--- program ---\n{source}\n--- expected stdout ---\n{expected}"
        ))
    };
    let dir = tempfile::tempdir().expect("tempdir");
    match compile(&source, Emit::Check, dir.path()) {
        Outcome::Ok(_) => {}
        Outcome::Rejected(d) => return fail(format!("check rejected a valid program:\n{d}")),
        Outcome::Panic(p) => return fail(format!("compiler panic in check: {p}")),
        Outcome::Timeout => return fail("check timed out".into()),
    }
    let exe = match compile(&source, Emit::Exe, dir.path()) {
        Outcome::Ok(Some(exe)) => exe,
        Outcome::Ok(None) => return fail("no executable".into()),
        Outcome::Rejected(d) => return fail(format!("check passed but build failed:\n{d}")),
        Outcome::Panic(p) => return fail(format!("compiler panic in build: {p}")),
        Outcome::Timeout => return fail("build timed out".into()),
    };
    let ran = run(&exe);
    match ran.exit {
        Ok(0) => {}
        Ok(code) => return fail(format!("exit code {code}\nstderr: {}", ran.stderr)),
        Err(sig) => return fail(format!("killed by signal {sig}\nstderr: {}", ran.stderr)),
    }
    if ran.stdout != expected {
        let (got, want): (Vec<_>, Vec<_>) =
            (ran.stdout.lines().collect(), expected.lines().collect());
        let at = got
            .iter()
            .zip(&want)
            .position(|(a, b)| a != b)
            .unwrap_or(got.len().min(want.len()));
        return fail(format!(
            "stdout differs at line {} (got {:?}, want {:?}); got:\n{}",
            at + 1,
            got.get(at),
            want.get(at),
            ran.stdout
        ));
    }
    if ran.stderr.contains("Sanitizer") {
        return fail(format!("sanitizer report:\n{}", ran.stderr));
    }
    None
}

#[test]
fn generated_programs_build_and_behave() {
    if crate::pool::filtered() {
        return;
    }
    let (base, iters) = config(12);
    let failures = Mutex::new(Vec::new());
    let seeds: Vec<u64> = (base..base + iters).collect();
    pool::for_each(&seeds, |&seed| {
        if let Some(why) = check_seed(seed) {
            eprintln!("{why}");
            failures.lock().expect("lock").push(seed);
        }
    });
    let mut failures = failures.into_inner().expect("lock");
    failures.sort_unstable();
    assert!(failures.is_empty(), "failing seeds: {failures:?}");
}

/// The generator's own output is deterministic.
#[test]
fn generation_is_reproducible() {
    if crate::pool::filtered() {
        return;
    }
    assert_eq!(gen::generate(7).source(), gen::generate(7).source());
    assert_ne!(gen::generate(7).source(), gen::generate(8).source());
}
