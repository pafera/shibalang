//! Writing `shiba.toml`.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::Path;

use shiba_pkg::Manifest;
use shiba_span::SourceMap;
use toml::{Table, Value};

use crate::scripts::CLib;
use crate::{Finding, Kind};

/// What one `shiba.toml` says.
pub struct ManifestOut<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub description: Option<&'a str>,
    pub license: Option<&'a str>,
    pub shibac: &'a str,
    pub deps: Vec<DepOut>,
    /// C files to compile.
    pub c: &'a [CLib],
    pub features: Vec<(String, Vec<String>)>,
    /// Extra programs in `src/bin/`.
    pub bins: Vec<String>,
    /// The profile lines, already written.
    pub profiles: &'a str,
}

/// A path dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepOut {
    pub key: String,
    /// The package's own name when the key is another.
    pub package: Option<String>,
    pub path: String,
    pub features: Vec<String>,
    /// Whether it takes the default features.
    pub defaults: bool,
    /// Whether only a feature turns it on.
    pub optional: bool,
    pub dev: bool,
    /// Its key in `Cargo.toml`; none for the package's own library.
    pub cargo: Option<String>,
    /// Whether it is a bundled package in place of a crate.
    pub stands: bool,
    /// The features it has.
    pub known: BTreeSet<String>,
}

fn quoted(text: &str) -> String {
    Value::String(text.to_string()).to_string()
}

fn list(items: &[String]) -> String {
    let items: Vec<String> = items.iter().map(|item| quoted(item)).collect();
    format!("[{}]", items.join(", "))
}

/// The text of the manifest, which `shiba_pkg` has accepted.
pub fn write(manifest: &ManifestOut) -> Result<String, String> {
    let mut text = format!(
        "[package]\nname = {}\nversion = {}\nedition = \"2026\"\n",
        quoted(manifest.name),
        quoted(manifest.version)
    );
    for (key, value) in [
        ("description", manifest.description),
        ("license", manifest.license),
    ] {
        if let Some(value) = value {
            let _ = writeln!(text, "{key} = {}", quoted(value));
        }
    }
    if !manifest.shibac.is_empty() {
        let _ = writeln!(text, "shibac = \">={}\"", manifest.shibac);
    }
    for (title, dev) in [("dependencies", false), ("dev-dependencies", true)] {
        let mut deps = manifest.deps.iter().filter(|dep| dep.dev == dev).peekable();
        if deps.peek().is_some() {
            let _ = writeln!(text, "\n[{title}]");
        }
        for dep in deps {
            let _ = write!(text, "{} = {{ path = {}", dep.key, quoted(&dep.path));
            if let Some(package) = &dep.package {
                let _ = write!(text, ", package = {}", quoted(package));
            }
            if !dep.features.is_empty() {
                let _ = write!(text, ", features = {}", list(&dep.features));
            }
            if !dep.defaults && dep.known.contains("default") {
                text.push_str(", default-features = false");
            }
            if dep.optional {
                text.push_str(", optional = true");
            }
            text.push_str(" }\n");
        }
    }
    for lib in manifest.c {
        let _ = write!(
            text,
            "\n[dependencies.c.{}]\nheader = {}\nsources = {}\n",
            lib.name,
            quoted(&lib.header),
            list(&lib.sources)
        );
        if !lib.include.is_empty() {
            let _ = writeln!(text, "include = {}", list(&lib.include));
        }
    }
    if !manifest.features.is_empty() {
        text.push_str("\n[features]\n");
        for (name, on) in &manifest.features {
            let _ = writeln!(text, "{} = {}", quoted(name), list(on));
        }
    }
    for bin in &manifest.bins {
        let _ = write!(text, "\n[[bin]]\nname = {}\n", quoted(bin));
    }
    text.push_str(manifest.profiles);

    let mut sources = SourceMap::new();
    let id = sources.add_file(shiba_pkg::MANIFEST, text.clone());
    let (parsed, mut sink) = Manifest::parse(&text, id);
    if parsed.is_none() {
        let why: Vec<String> = sink
            .take()
            .into_iter()
            .map(|diagnostic| diagnostic.message)
            .collect();
        return Err(format!(
            "the manifest written for `{}` is not valid: {}",
            manifest.name,
            why.join("; ")
        ));
    }
    Ok(text)
}

/// The `[profile.*]` tables of a library, for its own tests: Cargo's always unwind.
pub fn library_profiles(cargo: &Table) -> String {
    let mut text = String::new();
    for (cargo_name, name) in [("dev", "debug"), ("release", "release")] {
        let _ = writeln!(text, "\n[profile.{name}]");
        let table = cargo.get(cargo_name);
        if let Some(Value::Boolean(on)) = table.and_then(|table| table.get("overflow-checks")) {
            let _ = writeln!(text, "overflow-checks = {on}");
        }
        text.push_str("panic = \"unwind\"\n");
    }
    text
}

/// Whether `[profile.<name>]` says what `key` is, for all packages.
pub fn is_set(cargo: &Table, name: &str, key: &str) -> bool {
    let table = cargo.get(name);
    let packages = table.and_then(|table| table.get("package")?.as_table());
    table.is_some_and(|table| table.get(key).is_some())
        && !packages.is_some_and(|all| all.values().any(|own| own.get(key).is_some()))
}

/// The `[profile.*]` tables of a program. Cargo unwinds unless told not to and
/// shiba aborts, so `panic` is always written.
pub fn profiles(cargo: &Table, findings: &mut Vec<Finding>) -> String {
    let mut text = String::new();
    let mut lost = |what: String| {
        findings.push(Finding::new(
            Kind::Manifest,
            Path::new("Cargo.toml"),
            0,
            format!("{what} has no counterpart"),
        ));
    };
    for name in cargo.keys() {
        if name != "dev" && name != "release" {
            lost(format!("`[profile.{name}]`"));
        }
    }
    let empty = Table::new();
    for (cargo_name, name) in [("dev", "debug"), ("release", "release")] {
        let table = cargo.get(cargo_name).and_then(Value::as_table);
        let table = table.unwrap_or(&empty);
        let _ = writeln!(text, "\n[profile.{name}]");
        let mut panic = "unwind";
        for (key, value) in table {
            let line = match (key.as_str(), value) {
                ("panic", Value::String(how)) => {
                    if how == "abort" {
                        panic = "abort";
                    }
                    continue;
                }
                ("opt-level", Value::Integer(level @ 0..=3)) => format!("opt = {level}"),
                ("lto", Value::Boolean(true)) => "lto = \"fat\"".to_string(),
                ("lto", Value::Boolean(false)) => "lto = \"thin\"".to_string(),
                ("lto", Value::String(kind)) if ["thin", "fat", "off"].contains(&kind.as_str()) => {
                    format!("lto = {}", quoted(kind))
                }
                ("overflow-checks", Value::Boolean(on)) => format!("overflow-checks = {on}"),
                ("strip", Value::Boolean(on)) => format!("strip = {on}"),
                ("strip", Value::String(kind))
                    if ["none", "debuginfo", "symbols"].contains(&kind.as_str()) =>
                {
                    format!("strip = {}", quoted(kind))
                }
                _ => {
                    lost(format!("`{key} = {value}` of `[profile.{cargo_name}]`"));
                    continue;
                }
            };
            text.push_str(&line);
            text.push('\n');
        }
        let _ = writeln!(text, "panic = \"{panic}\"");
    }
    text
}
