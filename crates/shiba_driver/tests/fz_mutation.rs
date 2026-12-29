//! Mutation fuzzer: mangled fixtures may be rejected, but the compiler must
//! never panic, hang or abort. `SHIBA_FUZZ_ITERS`, `SHIBA_FUZZ_SEED` and
//! `SHIBA_FUZZ_OUT` work as in `fz_differential`; before each case the program
//! is written to `$SHIBA_FUZZ_OUT/last_case.shiba`, so an abort (stack
//! overflow) leaves its input behind.

use crate::compile;
use crate::gen;

use std::fs;
use std::path::{Path, PathBuf};

use compile::{compile, config, save, Outcome};
use gen::Rng;
use shiba_driver::Emit;

/// The fixture paths, sorted. Only paths, so a seed's child opens one
/// file, not all ~900: a virus scanner can make each open cost ~10 ms.
fn corpus() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
    let mut paths = Vec::new();
    for sub in ["run", "ui"] {
        for entry in fs::read_dir(root.join(sub)).expect("read the fixtures") {
            let path = entry.expect("entry").path();
            if path.extension().is_some_and(|e| e == "shiba") {
                paths.push(path);
            }
        }
    }
    paths.sort();
    paths
}

const SNIPPETS: &[&str] = &[
    "(",
    ")",
    "{",
    "}",
    "[",
    "]",
    "<",
    ">",
    "&",
    "&mut ",
    "*",
    "fn ",
    "let ",
    "mut ",
    "match ",
    "if ",
    "else ",
    "loop ",
    "while ",
    "for ",
    "in ",
    "return ",
    "break ",
    "continue ",
    "struct ",
    "enum ",
    "impl ",
    "trait ",
    "where ",
    "use ",
    "pub ",
    "move ",
    "dyn ",
    "as ",
    "'a",
    "::",
    "=>",
    "->",
    "..",
    "..=",
    "?",
    "!",
    "_",
    "0",
    "-1",
    "255",
    "9999999999999999999",
    "\"",
    "'",
    "//",
    "/*",
    "i32",
    "u8",
    "Vec<T>",
    "Self",
    "self",
    "String",
    "Box<dyn Fn()>",
    "\\",
    "\u{0}",
    "é",
];

fn mutate(rng: &mut Rng, text: &str) -> String {
    let mut s = text.to_string();
    for _ in 0..=rng.below(3) {
        let lines: Vec<&str> = s.lines().collect();
        if lines.is_empty() {
            break;
        }
        let ln = rng.below(lines.len() as u64) as usize;
        s = match rng.below(9) {
            0 => lines
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != ln)
                .map(|(_, l)| *l)
                .collect::<Vec<_>>()
                .join("\n"),
            1 => {
                let mut out = lines.clone();
                out.insert(ln, lines[ln]);
                out.join("\n")
            }
            2 => {
                let other = rng.below(lines.len() as u64) as usize;
                let mut out = lines.clone();
                out.swap(ln, other);
                out.join("\n")
            }
            3 => {
                let cut = rng.below(s.len() as u64 + 1) as usize;
                let mut at = cut;
                while !s.is_char_boundary(at) {
                    at -= 1;
                }
                s[..at].to_string()
            }
            4 | 5 => {
                let at = char_boundary(&s, rng.below(s.len() as u64 + 1) as usize);
                let snip = SNIPPETS[rng.below(SNIPPETS.len() as u64) as usize];
                format!("{}{}{}", &s[..at], snip, &s[at..])
            }
            6 => {
                let at = char_boundary(&s, rng.below(s.len() as u64 + 1) as usize);
                let end = char_boundary(&s, (at + 1 + rng.below(6) as usize).min(s.len()));
                format!("{}{}", &s[..at], &s[end..])
            }
            7 => replace_word(rng, &s),
            _ => {
                // Nest: wrap a line in many brackets to probe recursion depth.
                let depth = 1 + rng.below(400) as usize;
                let mut out = lines.clone();
                let wrapped = format!("{}{}{}", "(".repeat(depth), lines[ln], ")".repeat(depth));
                out[ln] = &wrapped;
                out.join("\n")
            }
        };
    }
    s
}

fn char_boundary(s: &str, mut at: usize) -> usize {
    at = at.min(s.len());
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Replace one identifier-like word with another word from the text.
fn replace_word(rng: &mut Rng, s: &str) -> String {
    let words: Vec<&str> = s
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() < 2 {
        return s.to_string();
    }
    let from = words[rng.below(words.len() as u64) as usize];
    let to = words[rng.below(words.len() as u64) as usize];
    s.replacen(from, to, 1)
}

/// Run one seed in this process; `Some(why)` when the compiler misbehaved.
fn one(corpus: &[PathBuf], seed: u64) -> Option<String> {
    let mut rng = Rng(seed);
    let path = &corpus[rng.below(corpus.len() as u64) as usize];
    let text = fs::read_to_string(path).expect("read");
    let mutated = mutate(&mut rng, &text);
    save("last_case.shiba", &mutated);
    let dir = tempfile::tempdir().expect("tempdir");
    let bad = match compile(&mutated, Emit::Check, dir.path()) {
        Outcome::Ok(_) => match compile(&mutated, Emit::Object, dir.path()) {
            Outcome::Panic(p) => Some(format!("panic in codegen: {p}")),
            Outcome::Timeout => Some("codegen timed out".to_string()),
            _ => None,
        },
        Outcome::Rejected(_) => None,
        Outcome::Panic(p) => Some(format!("panic: {p}")),
        Outcome::Timeout => Some("check timed out".to_string()),
    };
    if bad.is_some() {
        save(&format!("mut_seed_{seed}.shiba"), &mutated);
    }
    // The parent prints the end of this.
    bad.map(|why| format!("--- program ---\n{mutated}\n--- cause ---\n{why}"))
}

/// Each seed runs in a child process, so an abort (stack overflow) is a
/// reportable failure instead of the end of the run.
#[test]
fn mutated_fixtures_never_crash_the_compiler() {
    if crate::pool::filtered() {
        return;
    }
    if let Ok(seed) = std::env::var("SHIBA_FUZZ_CHILD") {
        let seed = seed.parse().expect("a seed");
        if let Some(why) = one(&corpus(), seed) {
            eprintln!("{why}");
            std::process::exit(3);
        }
        return;
    }
    let (base, iters) = config(30);
    let exe = std::env::current_exe().expect("test binary");
    let mut failures = Vec::new();
    for seed in base..base + iters {
        let out = std::process::Command::new(&exe)
            .args([
                "--exact",
                "fz_mutation::mutated_fixtures_never_crash_the_compiler",
                "--nocapture",
            ])
            .env("SHIBA_FUZZ_CHILD", seed.to_string())
            .output()
            .expect("spawn the child");
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let tail: String = err
                .chars()
                .rev()
                .take(1500)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            eprintln!("seed {seed}: {} (cause at the end)\n{tail}", out.status);
            failures.push(seed);
        }
    }
    assert!(failures.is_empty(), "failing seeds: {failures:?}");
}
