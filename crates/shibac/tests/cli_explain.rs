//! Every explain page's Wrong / Fixed examples are compiled with `shibac`:
//! the wrong one must report its code, the fixed one must not.

use crate::pool;

use std::fs;
use std::path::Path;

use serde_json::Value;

/// Codes whose examples need more than one file or the environment, so they
/// are shown but not compiled here.
const NOT_COMPILED: &[&str] = &[
    "E0008", "E0012", "E0332", "E0402", "E0403", "E0407", "E0807", "E0408", "E0725", "E0751",
    "E0758", "E1006", "E1007", "E1011", "E1013", "E1014", "E1017", "E1018", "E1020", "W0005",
];
/// Codes with no example: the cause cannot be written as a short program.
const NO_EXAMPLE: &[&str] = &["E0009", "E1009", "E1010"];

/// Codes whose example is a `shiba.toml` rather than a source file. Not every
/// `E10` code is one: `E1021` is a source error.
const MANIFEST: &[&str] = &[
    "E1001", "E1002", "E1003", "E1004", "E1005", "E1006", "E1007", "E1008", "E1011", "E1012",
    "E1013", "E1014", "E1019", "E1022", "E1023", "E1024",
];

/// The indented block that follows `header` in `page`.
fn section(page: &str, header: &str) -> Option<String> {
    let start = page.find(&format!("\n\n{header}:\n"))? + header.len() + 4;
    let rest = &page[start..];
    let end = rest.find("\n\n").map_or(rest.len(), |_| {
        // A blank line inside the example is followed by an indented line.
        let mut end = rest.len();
        let mut at = 0;
        while let Some(found) = rest[at..].find("\n\n") {
            let next = at + found + 2;
            if !rest[next..].starts_with("    ") {
                end = at + found;
                break;
            }
            at = next;
        }
        end
    });
    let text: Vec<&str> = rest[..end]
        .lines()
        .map(|line| line.strip_prefix("    ").unwrap_or(line))
        .collect();
    Some(text.join("\n") + "\n")
}

/// The codes `shibac check` reports for `text` as `file` of a fresh package.
fn codes_of(dir: &Path, code: &str, text: &str, runtime: bool) -> (i32, Vec<String>, String) {
    let toml = MANIFEST.contains(&code);
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir.join("src")).expect("src");
    if toml {
        fs::write(dir.join("shiba.toml"), text).expect("manifest");
        fs::write(dir.join("src/main.shiba"), "fn main() {}\n").expect("main");
    } else {
        let mut source = text.to_string();
        if !source.contains("fn main") {
            source.push_str("\nfn main() {}\n");
        }
        fs::write(
            dir.join("shiba.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .expect("manifest");
        fs::write(dir.join("src/main.shiba"), source).expect("main");
    }
    let mut args = vec![
        if runtime { "run" } else { "check" },
        "--json",
        "--canonical",
    ];
    if code == "E0901" {
        args.push("--strict");
    }
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(&args)
        .output()
        .expect("run shibac");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let value: Value = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    let codes = value["diagnostics"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|diag| diag["code"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (output.status.code().unwrap_or(-1), codes, stderr)
}

#[test]
fn every_page_has_a_wrong_and_a_fixed_example() {
    for (code, page) in shiba_diag::all_codes() {
        if NO_EXAMPLE.contains(code) {
            continue;
        }
        assert!(
            section(page, "Wrong").is_some(),
            "{code} has no Wrong example"
        );
        assert!(
            section(page, "Fixed").is_some(),
            "{code} has no Fixed example"
        );
    }
}

#[test]
fn the_examples_do_what_they_say() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pages: Vec<(&str, &str)> = shiba_diag::all_codes()
        .iter()
        .copied()
        .filter(|(code, _)| !NOT_COMPILED.contains(code) && !NO_EXAMPLE.contains(code))
        .collect();
    pool::for_each(&pages, |&(code, page)| {
        let dir = tmp.path().join(code);
        let mut failures = Vec::new();
        let (Some(wrong), Some(fixed)) = (section(page, "Wrong"), section(page, "Fixed")) else {
            panic!("{code}: no examples");
        };
        let runtime = code.starts_with('P');
        let (exit, codes, stderr) = codes_of(&dir, code, &wrong, runtime);
        if runtime {
            if exit != crate::PANIC_EXIT || !stderr.contains(code) {
                failures.push(format!("{code}: wrong exited {exit}, stderr {stderr}"));
            }
        } else if !codes.iter().any(|found| found == code) {
            failures.push(format!("{code}: wrong example reported {codes:?}"));
        }
        let (exit, codes, stderr) = codes_of(&dir, code, &fixed, runtime);
        let manifest = MANIFEST.contains(&code);
        if manifest {
            // The fixed manifests point at directories that do not exist.
            if codes.iter().any(|found| found == code) {
                failures.push(format!("{code}: fixed example still reports it"));
            }
        } else if exit != 0 || !codes.is_empty() {
            failures.push(format!(
                "{code}: fixed exited {exit} with {codes:?} {stderr}"
            ));
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

/// The primer does not list accepted spellings, so the `W0006` page
/// names every `name!` the compiler accepts.
#[test]
fn explain_w0006_names_every_accepted_spelling() {
    let output = crate::shibac_cmd()
        .args(["explain", "W0006"])
        .output()
        .expect("run shibac");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    for spelling in shiba_parser::MACRO_SPELLINGS {
        assert!(
            text.contains(&format!("{spelling}!")),
            "W0006 lacks `{spelling}!`"
        );
    }
}
