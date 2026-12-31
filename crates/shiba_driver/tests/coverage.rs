//! Every diagnostic code is reached by a test that names it.
//!
//! A fixture names a code with a `//~` comment, the same marker the `tests/ui`
//! runner reads. A code no fixture can reach names the Rust test that reaches
//! it in [`REACHED_ELSEWHERE`], and that pointer is checked: a stale entry
//! fails. What is left is [`PENDING`], pinned by [`MAX_PENDING`] so it may
//! shrink and may never grow — otherwise this test reports green by
//! construction, which is what it did before v0.6.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Codes no fixture reaches yet, each group with the reason it is hard to
/// reach. Removing a code from here is what adding a fixture looks like.
const PENDING: &[(&str, &[&str])] = &[
    (
        "never emitted: an unreachable arm is reported as `W0001`",
        &["E0332"],
    ),
    (
        "a backend failure needs a program the backend rejects",
        &["E1009"],
    ),
];

/// Codes a Rust test reaches instead of a fixture: the code, and the test file
/// that names it. `tests/ui` cannot reach these — they need a command line, a
/// C header or a broken toolchain — so the pointer is the evidence, and a
/// pointer at a file that no longer names the code is a failure.
///
/// `crates/shibac/tests/cli_explain.rs` is deliberately not usable here: it
/// walks every code to check its page, so it would mark all of them reached.
const REACHED_ELSEWHERE: &[(&str, &str)] = &[
    ("E0009", "crates/shibac/tests/cli_plumbing.rs"),
    ("E0758", "crates/shiba_mono/src/tests.rs"),
    ("E1010", "crates/shibac/tests/cli_plumbing.rs"),
    ("E1013", "crates/shibac/tests/cli_plumbing.rs"),
    ("E1014", "crates/shibac/tests/cli.rs"),
    ("E1017", "crates/shiba_driver/src/tests.rs"),
    ("E1018", "crates/shibac/tests/cli.rs"),
    ("E1019", "crates/shibac/tests/cli.rs"),
    ("E1022", "crates/shibac/tests/resources.rs"),
    ("E1023", "crates/shibac/tests/windows_resources.rs"),
    ("E1024", "crates/shibac/tests/bundle.rs"),
    ("E1020", "crates/shibac/tests/cli_plumbing.rs"),
    ("W0005", "crates/shibac/tests/cli.rs"),
];

/// `PENDING` may shrink. It may not grow.
const MAX_PENDING: usize = 2;

#[test]
fn every_code_has_a_fixture() {
    if crate::pool::filtered() {
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut mentioned: BTreeSet<String> = BTreeSet::new();
    for dir in ["tests/ui", "tests/run"] {
        let mut paths = Vec::new();
        collect(&root.join(dir), &mut paths);
        paths.sort();
        for path in paths {
            let text = fs::read_to_string(&path).expect("read the fixture");
            mentioned.extend(codes_in(&text));
        }
    }
    let mut elsewhere: BTreeSet<String> = BTreeSet::new();
    for (code, file) in REACHED_ELSEWHERE {
        let path = root.join(file);
        let text =
            fs::read_to_string(&path).unwrap_or_else(|why| panic!("{}: {why}", path.display()));
        assert!(
            text.contains(&format!("\"{code}\"")),
            "{file} no longer names `{code}`; give the code a fixture or move it to `PENDING`"
        );
        assert!(
            !mentioned.contains(*code),
            "`{code}` has a fixture now, so take it out of `REACHED_ELSEWHERE`"
        );
        elsewhere.insert((*code).to_string());
    }
    let mut pending: BTreeSet<&str> = BTreeSet::new();
    for (_, codes) in PENDING {
        pending.extend(codes.iter().copied());
    }
    let mut missing: Vec<&str> = Vec::new();
    for (code, _) in shiba_diag::all_codes() {
        if !mentioned.contains(*code) && !elsewhere.contains(*code) && !pending.contains(code) {
            missing.push(code);
        }
    }
    assert!(
        missing.is_empty(),
        "codes with no fixture and no `PENDING` entry: {missing:?}"
    );
    for code in &pending {
        assert!(
            shiba_diag::all_codes()
                .iter()
                .any(|(known, _)| known == code),
            "`PENDING` names `{code}`, which is not a code"
        );
        assert!(
            !mentioned.contains(*code) && !elsewhere.contains(*code),
            "`{code}` is reached now, so take it out of `PENDING`"
        );
    }
    assert!(
        pending.len() <= MAX_PENDING,
        "`PENDING` holds {} codes, more than the {MAX_PENDING} this test allows: \
         a new code needs a fixture, not a sentence",
        pending.len()
    );
}

/// The `.shiba` and `.toml` files below `dir`.
fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|why| panic!("{}: {why}", dir.display()));
    for entry in entries {
        let path = entry.expect("read the directory").path();
        if path.is_dir() {
            collect(&path, out);
        } else if path
            .extension()
            .is_some_and(|ext| ext == "shiba" || ext == "toml")
        {
            out.push(path);
        }
    }
}

/// The codes a fixture's `//~` comments name.
fn codes_in(text: &str) -> Vec<String> {
    let mut codes = Vec::new();
    for line in text.lines() {
        let Some((_, rest)) = line.split_once("//~") else {
            continue;
        };
        let rest = rest.trim().trim_start_matches('^').trim();
        let Some(word) = rest.split_whitespace().next() else {
            continue;
        };
        if word.len() == 5 && word.starts_with(['E', 'W', 'P']) && word[1..].parse::<u32>().is_ok()
        {
            codes.push(word.to_string());
        }
    }
    codes
}
