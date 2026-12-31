//! Writing `shiba.toml`.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::Path;

use shiba_pkg::Manifest;
use shiba_span::SourceMap;
use toml::{Table, Value};

use crate::{shown, Finding, Kind};

/// What one `shiba.toml` says.
pub struct ManifestOut<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub description: Option<&'a str>,
    pub license: Option<&'a str>,
    pub shibac: &'a str,
    pub deps: Vec<DepOut>,
    pub features: Vec<(String, Vec<String>)>,
    /// Extra programs in `src/bin/`.
    pub bins: Vec<String>,
    /// `[windows]` and `[resources]`, already written.
    pub bundle: String,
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
    if !manifest.features.is_empty() {
        text.push_str("\n[features]\n");
        for (name, on) in &manifest.features {
            let _ = writeln!(text, "{} = {}", quoted(name), list(on));
        }
    }
    for bin in &manifest.bins {
        let _ = write!(text, "\n[[bin]]\nname = {}\n", quoted(bin));
    }
    text.push_str(&manifest.bundle);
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
        let of = |profile: &str, key: &str| cargo.get(profile)?.get(key);
        let test = |key: &str| of("test", key).filter(|_| name == "debug");
        let checks = test("overflow-checks").or_else(|| of(cargo_name, "overflow-checks"));
        if let Some(Value::Boolean(on)) = checks {
            let _ = writeln!(text, "overflow-checks = {on}");
        }
        if let Some(Value::Integer(level @ 0..=3)) = test("opt-level") {
            let _ = writeln!(text, "opt = {level}");
        }
        text.push_str("panic = \"unwind\"\n");
    }
    text.push_str(&deps_profile(cargo));
    text
}

/// `[profile.debug.deps]`, for what `[profile.dev.package."*"]` says.
fn deps_profile(cargo: &Table) -> String {
    let level = (|| cargo.get("dev")?.get("package")?.get("*")?.get("opt-level"))();
    match level {
        Some(Value::Integer(level @ 0..=3)) => format!("\n[profile.debug.deps]\nopt = {level}\n"),
        _ => String::new(),
    }
}

/// Whether `[profile.<name>]` says what `key` is, for all packages.
pub fn is_set(cargo: &Table, name: &str, key: &str) -> bool {
    let table = cargo.get(name);
    let packages = table.and_then(|table| table.get("package")?.as_table());
    table.is_some_and(|table| table.get(key).is_some())
        && !packages.is_some_and(|all| all.values().any(|own| own.get(key).is_some()))
}

/// Keys of a profile that change how fast a build is, how fast or large the program is or what
/// a debugger knows, but not what the program does.
const BUILD_ONLY: [&str; 9] = [
    "build-override",
    "codegen-units",
    "debug",
    "incremental",
    "inherits",
    "lto",
    "opt-level",
    "split-debuginfo",
    "strip",
];

/// The `[profile.*]` tables of a program. Cargo unwinds unless told not to and
/// shiba does not, so `panic` is always written.
pub fn profiles(cargo: &Table, findings: &mut Vec<Finding>) -> String {
    let mut text = String::new();
    let mut find = |text: String| {
        let place = Path::new("Cargo.toml");
        findings.push(Finding::new(Kind::Manifest, place, 0, text));
    };
    // What only a build shows, by profile: one line tells of all.
    let mut quiet: Vec<String> = Vec::new();
    let empty = Table::new();
    for (cargo_name, name) in [("dev", "debug"), ("release", "release")] {
        let table = cargo.get(cargo_name).and_then(Value::as_table);
        let table = table.unwrap_or(&empty);
        let _ = writeln!(text, "\n[profile.{name}]");
        let mut panic = "unwind";
        let mut left = Vec::new();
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
                // As it is in shiba.
                ("debug-assertions", Value::Boolean(on)) if *on == (name == "debug") => continue,
                ("package", Value::Table(packages)) => {
                    let mut any = false;
                    for (package, own) in packages {
                        for (key, value) in own.as_table().unwrap_or(&empty) {
                            if BUILD_ONLY.contains(&key.as_str()) {
                                let all = name == "debug" && package == "*" && key == "opt-level";
                                any |= !all || !matches!(value, Value::Integer(0..=3));
                            } else {
                                let place = format!("{cargo_name}.package.{}", quoted(package));
                                find(lost(key, value, &place));
                            }
                        }
                    }
                    if any {
                        left.push("package");
                    }
                    continue;
                }
                (key, _) if BUILD_ONLY.contains(&key) => {
                    left.push(key);
                    continue;
                }
                (key, value) => {
                    find(lost(key, value, cargo_name));
                    continue;
                }
            };
            text.push_str(&line);
            text.push('\n');
        }
        let _ = writeln!(text, "panic = \"{panic}\"");
        if !left.is_empty() {
            let keys: Vec<String> = left.iter().map(|key| format!("`{key}`")).collect();
            quiet.push(format!("{} of `[profile.{cargo_name}]`", keys.join(", ")));
        }
    }
    text.push_str(&deps_profile(cargo));
    for (name, table) in cargo {
        let Some(table) = table
            .as_table()
            .filter(|_| name != "dev" && name != "release")
        else {
            continue;
        };
        let parent = match (name.as_str(), table.get("inherits").and_then(Value::as_str)) {
            (_, Some(parent)) => parent,
            ("bench", None) => "release",
            _ => "dev",
        };
        let parent = cargo.get(parent).and_then(Value::as_table);
        let packages = (table.get("package").and_then(Value::as_table)).into_iter();
        let packages = packages.flatten().map(|(package, own)| {
            let place = format!("{name}.package.{}", quoted(package));
            (place, own.as_table().unwrap_or(&empty))
        });
        let mut told = 0;
        for (place, own) in std::iter::once((name.clone(), table)).chain(packages) {
            for (key, value) in own {
                let same = parent.and_then(|parent| parent.get(key)) == Some(value);
                if key == "package" || BUILD_ONLY.contains(&key.as_str()) || same {
                    continue;
                }
                told += 1;
                find(match (place.as_str(), key.as_str()) {
                    ("test", "overflow-checks") => format!(
                        "`{} = {}` of `[profile.test]` holds for the tests of a library; \
                         those of a program have what `[profile.debug]` says",
                        shown(key),
                        shown(&value.to_string())
                    ),
                    _ => lost(key, value, &place),
                });
            }
        }
        let mut keys = table.keys().filter(|key| *key != "inherits");
        if told == 0 || keys.any(|key| BUILD_ONLY.contains(&key.as_str())) {
            quiet.push(format!("`[profile.{}]`", shown(name)));
        }
    }
    if !quiet.is_empty() {
        find(format!(
            "left out, as it changes only the time of a build, the program's speed or size, or \
             what a debugger knows: {}",
            quiet.join("; ")
        ));
    }
    text
}

/// A setting that a program can notice.
fn lost(key: &str, value: &Value, profile: &str) -> String {
    let why = match key {
        "debug-assertions" => {
            "a shiba program has `debug_assert` and `cfg(debug_assertions)` in debug builds only"
        }
        "panic" | "overflow-checks" if !profile.contains(".package.") => {
            "shiba has the profiles `debug` and `release` only, so write it in the one you build with"
        }
        _ => "it has no counterpart",
    };
    format!(
        "`{} = {}` of `[profile.{}]`: {why}",
        shown(key),
        shown(&value.to_string()),
        shown(profile)
    )
}
