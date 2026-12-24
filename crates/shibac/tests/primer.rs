//! `shibac primer`: its size, its rules, and the examples it shows.

use std::fs;
use std::path::{Path, PathBuf};

fn shibac(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run shibac");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn std_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std")
}

fn package() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(dir.path().join("src/main.shiba"), "fn main() {}\n").expect("main");
    dir
}

#[test]
fn the_primer_is_small_and_states_every_rule() {
    let dir = package();
    let std = std_dir();
    let (code, text, stderr) = shibac(dir.path(), &["primer", "--std", std.to_str().unwrap()]);
    assert_eq!(code, 0, "{stderr}");
    // A model reads the primer on every task, so it may grow only on purpose:
    // when it does, set the budget to the new size.
    const PRIMER_BUDGET: usize = 12_468;
    assert!(
        text.len() <= PRIMER_BUDGET,
        "the primer is {} bytes, over the budget of {PRIMER_BUDGET} by {} (crates/shibac/tests/primer.rs:PRIMER_BUDGET); raise it if the growth is intended",
        text.len(),
        text.len().saturating_sub(PRIMER_BUDGET)
    );
    // What is Rust's own is not listed.
    assert!(!text.contains("fn Vec<T>::push(") && !text.contains("fn Option<T>::map<"));
    let prose = text.split("## The std surface").next().unwrap_or_default();
    assert!(
        prose.len() < 2_600,
        "the prose is {} bytes, over the budget of 2600 by {} (crates/shibac/tests/primer.rs:the_primer_is_small_and_states_every_rule); raise it if the growth is intended",
        prose.len(),
        prose.len().saturating_sub(2_599)
    );
    for rule in [
        "need parentheses",
        "fn(x) { x + 1 }",
        "A literal is a `String`",
        "Formatting is a function",
        "keep insertion order",
        "FromResidual",
        "or_code",
        "Rust's spellings",
        "shibac check --json",
        "shibac fix",
        "shibac explain",
        "// std::collections",
        "`std::random`",
        "regex = \"0.1\"",
    ] {
        assert!(text.contains(rule), "the primer lacks {rule:?}");
    }
}

#[test]
fn the_primer_json_carries_the_std_surface() {
    let dir = package();
    let std = std_dir();
    let (code, text, stderr) = shibac(
        dir.path(),
        &["primer", "--format", "json", "--std", std.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{stderr}");
    let value: serde_json::Value = serde_json::from_str(text.trim()).expect("one JSON object");
    let surface = value["std"].as_str().expect("std");
    // The three tiers: a signature, a `Type: a, b` row, an index line.
    // The budget is the measured size.
    const SURFACE_BUDGET: usize = 10_053;
    assert!(surface.contains("// std::fs\n") && surface.contains("fn exists<P>("));
    assert!(surface.contains("\nFile: open, create\n"), "{surface}");
    assert!(surface.contains("\n// std::net: ") && surface.contains(" TcpListener,"));
    assert!(
        surface.len() <= SURFACE_BUDGET,
        "the surface is {} bytes, over the budget of {SURFACE_BUDGET} by {} (crates/shibac/tests/primer.rs:SURFACE_BUDGET); raise it if the growth is intended",
        surface.len(),
        surface.len().saturating_sub(SURFACE_BUDGET)
    );
    assert_eq!(value["std_bytes"].as_u64(), Some(surface.len() as u64));
    let (code, _, stderr) = shibac(
        dir.path(),
        &["primer", "--format", "yaml", "--std", std.to_str().unwrap()],
    );
    assert_eq!(code, 2, "{stderr}");
}

/// `--json primer` carries the primer and the std surface in `data`, not just
/// their sizes.
#[test]
fn the_primer_json_envelope_carries_the_text() {
    let dir = package();
    let std = std_dir();
    let std_arg = std.to_str().expect("utf-8");
    let (code, plain, stderr) = shibac(dir.path(), &["primer", "--std", std_arg]);
    assert_eq!(code, 0, "{stderr}");
    let (code, out, stderr) = shibac(dir.path(), &["--json", "primer", "--std", std_arg]);
    assert_eq!(code, 0, "{stderr}");
    let value: serde_json::Value = serde_json::from_str(out.trim()).expect("one JSON object");
    assert_eq!(value["command"], "primer");
    let text = value["data"]["text"].as_str().expect("data.text");
    assert_eq!(text, plain);
    assert_eq!(value["data"]["bytes"].as_u64(), Some(text.len() as u64));
    assert!(value["data"]["std"]
        .as_str()
        .is_some_and(|surface| surface.contains("// std::fs\n")));
    assert!(value["data"]["std_bytes"].as_u64().is_some_and(|n| n > 0));
    // `--format json` still prints the same object as its whole output.
    let (code, out, _) = shibac(
        dir.path(),
        &["primer", "--format", "json", "--std", std_arg],
    );
    assert_eq!(code, 0);
    let value: serde_json::Value = serde_json::from_str(out.trim()).expect("one JSON object");
    assert_eq!(value["text"], plain);
    let (code, out, _) = shibac(
        dir.path(),
        &["--json", "primer", "--format", "json", "--std", std_arg],
    );
    assert_eq!(code, 0);
    let value: serde_json::Value = serde_json::from_str(out.trim()).expect("one JSON object");
    assert_eq!(value["data"]["text"], plain);
}

/// Every `shiba` code block of the primer compiles.
#[test]
fn every_primer_example_compiles() {
    let primer = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/shibac/src/primer.md"),
    )
    .expect("primer.md");
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in primer.lines() {
        match (&mut current, line.trim()) {
            (None, "```shiba") => current = Some(String::new()),
            (Some(text), "```") => blocks.push(std::mem::take(text)),
            (Some(text), _) => {
                text.push_str(line);
                text.push('\n');
            }
            (None, _) => {}
        }
    }
    assert!(!blocks.is_empty(), "the primer shows no shiba example");
    let std = std_dir();
    for (index, block) in blocks.iter().enumerate() {
        let dir = package();
        fs::write(dir.path().join("src/main.shiba"), block).expect("write");
        let (code, out, stderr) =
            shibac(dir.path(), &["check", "--std-path", std.to_str().unwrap()]);
        assert_eq!(code, 0, "block {index} does not compile: {out}{stderr}");
    }
}

/// The primer's stdin example compiles as written in a `main` that reads lines and trims them.
#[test]
fn the_primer_stdin_example_compiles_with_trim() {
    let primer = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/shibac/src/primer.md"),
    )
    .expect("primer.md");
    let start = primer
        .find("`for line in io::stdin()")
        .expect("stdin example span")
        + 1;
    let span = &primer[start..start + primer[start..].find('`').expect("span end")];
    assert!(
        span.contains("unwrap()") && span.contains(".trim()"),
        "{span}"
    );
    let dir = package();
    let main = format!("use std::io\n\nfn main() {{\n    {span}\n}}\n");
    fs::write(dir.path().join("src/main.shiba"), main).expect("write");
    let std = std_dir();
    let (code, out, stderr) = shibac(dir.path(), &["check", "--std-path", std.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{stderr}");
}

#[test]
fn new_writes_the_agent_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (code, _, stderr) = shibac(dir.path(), &["new", "app"]);
    assert_eq!(code, 0, "{stderr}");
    for name in ["CLAUDE.md", "AGENTS.md"] {
        let text = fs::read_to_string(dir.path().join("app").join(name))
            .unwrap_or_else(|why| panic!("{name}: {why}"));
        assert!(text.contains("shibac primer"), "{name}: {text}");
        for cmd in [
            "shibac api std::fs",
            "--item",
            "shibac map",
            "shibac explain",
        ] {
            assert!(text.contains(cmd), "{name} lacks {cmd}: {text}");
        }
    }
    let (code, _, stderr) = shibac(dir.path(), &["new", "bare", "--no-agent-files"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(!dir.path().join("bare").join("CLAUDE.md").exists());
    let (code, text, _) = shibac(dir.path(), &["primer", "--print-claude-md"]);
    assert_eq!(code, 0);
    assert!(text.contains("shibac primer"), "{text}");
}

/// Each rule the primer leaves out is taught by the diagnostic
/// the Rust habit gets (message or note). Accepted spellings (`;`,
/// `|x|`, inline bounds, `Point { x }`, `name!`, `use Enum::*`) compile and
/// need none; `HashMap`/`HashSet` are aliases of `Map`/`Set`.
#[test]
fn every_dropped_rule_is_taught_by_a_diagnostic() {
    const CASES: &[(&str, &str, &str)] = &[
        (
            "static NAMES: Vec<String> = vec![String::from(\"a\")]\n\nfn main() {\n    println(\"{}\", NAMES.len())\n}\n",
            "E0729",
            "LazyLock::new",
        ),
        (
            "fn main() {\n    let x: i64 = 1\n    let y: usize = 2\n    println(\"{}\", x + y)\n}\n",
            "E0710",
            "no implicit numeric conversion",
        ),
        (
            "fn main() {\n    let a: &str = \"x\"\n    let mut v: Vec<String> = Vec::new()\n    v.push(a)\n}\n",
            "E0710",
            "a string literal is a `String` where one is expected",
        ),
        (
            "fn take(s: &str) -> usize {\n    s.len()\n}\n\nfn main() {\n    let a = String::from(\"x\")\n    println(\"{}\", take(a))\n}\n",
            "E0710",
            "`&str` with `&s`",
        ),
        (
            "use std::ffi::OsString\n\nfn take(s: &str) -> usize {\n    s.len()\n}\n\nfn main() {\n    let o = OsString::new()\n    println(\"{}\", take(&o))\n}\n",
            "E0710",
            "OS text is `&str`/`String`",
        ),
        (
            "use std::path::Path\n\nfn main() {\n    let p = Path::new(\"a/b\")\n    let n: String = p.file_name().unwrap().to_string_lossy().into_owned()\n}\n",
            "E0715",
            "OS text is `&str`/`String`",
        ),
        (
            "use std::path::Path\n\nfn open<P: AsRef<Path>>(p: P) -> bool {\n    std::fs::exists(p)\n}\n\nfn main() {}\n",
            "E0744",
            "`P: AsPath`",
        ),
        (
            "fn main() {\n    let v: Vec<i64> = Vec::new()\n    v.pushh(1)\n}\n",
            "E0715",
            "`fn push(&mut Vec<T>, T)`; `shibac api std::vec::Vec`",
        ),
        (
            "fn main() {\n    let (a, b, c) = (true, false, true)\n    println(\"{}\", a && b || c)\n}\n",
            "E0310",
            "`(a && b) || c`",
        ),
        (
            "fn main() {\n    let a: u32 = 3\n    println(\"{}\", a & 1 == 1)\n}\n",
            "E0310",
            "`(a & b) == c`",
        ),
        (
            "fn main() {\n    let a = 1\n    let x = a\n        + 2\n    println(\"{x}\")\n}\n",
            "E0010",
            "end the previous line",
        ),
        (
            "fn main() {\n    let a = 1\n    let x = a\n        - 2\n    println(\"{x}\")\n}\n",
            "W0009",
            "does not continue the previous one",
        ),
        (
            "fn sum((a, b): (i64, i64)) -> i64 {\n    a + b\n}\n\nfn main() {}\n",
            "E0010",
            "a parameter is a name, not a pattern",
        ),
        (
            "struct point {\n    x: i64\n}\n\nfn main() {}\n",
            "E0010",
            "case is part of the grammar",
        ),
        (
            "fn main() {\n    let fooBar = 1\n    println(\"{fooBar}\")\n}\n",
            "E0001",
            "write `foo_bar`",
        ),
        (
            "fn main() {\n    let x: u8 = 300\n}\n",
            "E0101",
            "does not fit in `u8`",
        ),
        (
            "fn main() {\n    let s = \"\\x80\"\n}\n",
            "E0003",
            "write `\\u{NN}`",
        ),
        (
            "trait Area {\n    fn area(&self) -> i64\n}\n\nfn total(a: &Area) -> i64 {\n    a.area()\n}\n\nfn main() {}\n",
            "E0701",
            "write `dyn Area`",
        ),
        (
            "fn main() {\n    let v = vec![1]\n    println(\"{v.len()}\")\n}\n",
            "E0730",
            "any other expression goes after the template",
        ),
    ];
    let dir = package();
    let main = dir.path().join("src/main.shiba");
    let mut missing = Vec::new();
    for &(rust, code, taught) in CASES {
        fs::write(&main, rust).expect("main");
        let (_, out, stderr) = shibac(dir.path(), &["check", "--json", "--no-daemon"]);
        let value: serde_json::Value =
            serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("{out}{stderr}"));
        let found = value["diagnostics"].as_array().is_some_and(|diags| {
            diags.iter().any(|diag| {
                let text = format!(
                    "{} {}",
                    diag["message"].as_str().unwrap_or(""),
                    diag["note"].as_str().unwrap_or("")
                );
                diag["code"] == code && text.contains(taught)
            })
        });
        if !found {
            missing.push(format!("{code} {taught:?} for\n{rust}got {out}"));
        }
        let (_, page, _) = shibac(dir.path(), &["explain", code]);
        if !page.contains("\nWrong:\n") || !page.contains("\nFixed:\n") {
            missing.push(format!("{code}: explain page lacks Wrong/Fixed"));
        }
    }
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}
