//! Indexes the public items of std by name, for `E0409`'s import fix.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs};

/// Modules whose items are never named by a `use`.
const SKIP: &[&str] = &["lib", "prelude", "intrinsics", "libc", "tests"];

fn walk(dir: &Path, prefix: &str, out: &mut Vec<(String, String)>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .expect("read std")
        .map(|entry| entry.expect("entry").path())
        .collect();
    entries.sort();
    for path in entries {
        println!("cargo:rerun-if-changed={}", path.display());
        let stem = path
            .file_stem()
            .expect("stem")
            .to_string_lossy()
            .to_string();
        if path.is_dir() {
            walk(&path, &format!("{prefix}{stem}::"), out);
            continue;
        }
        if path.extension().is_none_or(|ext| ext != "shiba") {
            continue;
        }
        let module = match (stem.as_str(), prefix) {
            ("mod", _) => prefix.trim_end_matches("::").to_string(),
            _ if SKIP.contains(&stem.as_str()) && prefix.is_empty() => continue,
            _ => format!("{prefix}{stem}"),
        };
        let text = fs::read_to_string(&path).expect("read std file");
        for line in text.lines() {
            let Some(rest) = line.strip_prefix("pub ") else {
                continue;
            };
            let Some((kind, rest)) = rest.split_once(' ') else {
                continue;
            };
            if !matches!(kind, "struct" | "enum" | "trait" | "fn" | "type" | "const") {
                continue;
            }
            // `pub const fn f()` names `f`, not `fn`.
            let rest = if kind == "const" {
                rest.strip_prefix("fn ").unwrap_or(rest)
            } else {
                rest
            };
            let name: String = rest
                .chars()
                .take_while(|ch| ch.is_alphanumeric() || *ch == '_')
                .collect();
            if !name.is_empty() {
                out.push((name, module.clone()));
            }
        }
    }
}

/// The names `std::prelude` brings into scope: they need no `use`, so nothing
/// has to be loaded for one.
fn prelude(manifest: &Path) -> Vec<String> {
    let path = manifest.join("../../std/src/prelude.shiba");
    println!("cargo:rerun-if-changed={}", path.display());
    let text = fs::read_to_string(&path).expect("read the prelude");
    let mut names: Vec<String> = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("use std::"))
        .filter_map(|rest| rest.rsplit("::").next())
        .map(|name| {
            name.trim()
                .trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '_')
                .to_string()
        })
        .filter(|name| !name.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let mut items = Vec::new();
    walk(&manifest.join("../../std/src"), "", &mut items);
    items.sort();
    items.dedup();
    let mut code = String::from("pub(crate) static STD_ITEMS: &[(&str, &str)] = &[\n");
    for (name, module) in &items {
        writeln!(code, "    ({name:?}, {module:?}),").expect("write");
    }
    code.push_str("];\n");
    let prelude = prelude(&manifest);
    code.push_str("\npub(crate) static STD_PRELUDE: &[&str] = &[\n");
    for name in &prelude {
        writeln!(code, "    {name:?},").expect("write");
    }
    code.push_str("];\n");
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("std_items.rs");
    fs::write(out, code).expect("write the index");
}
