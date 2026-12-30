//! `shibac import`: a Cargo project read into the files of a shiba one
//! (docs/design/importer.md). Reads the source tree and never writes; `shibac` writes.

mod absent;
mod anyhow;
mod aspaths;
mod axum;
mod behaviour;
mod bindings;
mod blocks;
mod bound;
mod bounds;
mod builds;
mod calls;
mod cargo;
mod comments;
mod conditions;
mod consts;
mod deps;
mod derives;
mod edits;
mod elses;
mod errors;
mod expand;
mod features;
mod foreign;
mod forms;
mod futures;
mod guards;
mod hashes;
mod heaps;
mod held;
mod json;
mod kinds;
mod layout;
mod locals;
mod locks;
mod manifest;
mod maud;
mod maxmind;
mod names;
mod oracle;
mod paths;
mod pins;
mod pool;
mod reach;
mod rules;
mod rusqlite;
mod scopes;
mod selects;
mod serdes;
mod shared;
mod sources;
mod specta;
mod spells;
mod sqlx;
mod stds;
mod sums;
mod tauri;
mod threads;
mod tokios;
mod tracing;
mod tree;
mod turns;
mod views;
mod writes;
mod zones;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use shiba_diag::progress;

pub use behaviour::{EARLY as CERTAIN, MAYBE as UNSURE};
pub use builds::{BuildScript, Builder, Built};
pub use rules::APART;

/// Whether many places have what a finding says, so that a few of them do.
#[must_use]
pub fn is_general(text: &str) -> bool {
    [
        behaviour::HASHED,
        behaviour::TEMPORARIES,
        behaviour::IN_JSON,
        layout::EXIT,
        sums::OVERFLOW,
        sums::SHIFT,
    ]
    .contains(&text)
        || (deps::table().values()).any(|entry| entry.notes.iter().any(|note| note.text == text))
}
pub use cargo::Unmapped;
pub use comments::code_only;
pub use deps::{table, Changed, Entry};
pub use derives::{Asked, MacroCrate, Runner, User, Written};
pub use layout::{awaited, words};
pub use paths::argument;

/// The steps of [`import`], as the progress line names them.
pub const READING: &str = "reading the project";
pub const RUNNING: &str = "running its macros and build scripts";
pub const CONVERTING: &str = "converting";

/// What the caller asks for.
#[derive(Debug, Default)]
pub struct Options {
    /// Workspace members to import, by package name; empty for all.
    pub members: Vec<String>,
    /// The version `shibac = ">=…"` names.
    pub shibac: String,
    /// Directories of bundled packages, the first to look in first.
    pub bundled: Vec<PathBuf>,
    /// Directories outside the project that may be read, physical.
    pub with: Vec<PathBuf>,
    /// Shiba packages to use for crates: the crate's name, and a physical directory that
    /// `with` covers.
    pub stand_ins: BTreeMap<String, PathBuf>,
    /// Crates whose shiba package leaves no work behind when a function returns.
    pub done: Vec<String>,
    /// Where the new project goes, physical.
    pub dest: PathBuf,
    /// Where Cargo keeps its files. Only the source of `windows-sys` is read there.
    pub cargo_home: Option<PathBuf>,
    /// Runs the project's own derive macros; `None` leaves them.
    pub macros: Option<Runner>,
    /// Runs the build scripts whose files the code includes; `None` leaves them.
    pub builds: Option<Builder>,
}

/// Everything an import produces. Paths are relative to the destination.
#[derive(Debug, Default)]
pub struct Imported {
    pub packages: Vec<Package>,
    pub files: Vec<OutFile>,
    /// Links to directories of the project, which are too large to copy: where, and to what.
    pub links: Vec<(PathBuf, PathBuf)>,
    pub findings: Vec<Finding>,
    /// Methods the project gives to types it does not define: a finding each,
    /// if that type has a method of that name in shiba.
    pub extensions: Vec<Extension>,
    /// The names of the `async` functions in each shiba file, as in Rust.
    pub asyncs: BTreeMap<PathBuf, BTreeSet<String>>,
    /// What `with` needs for the path dependencies that were left out.
    pub outside: Vec<PathBuf>,
    /// Whether it uses shiba packages that were there before, and which.
    pub linked: bool,
    pub there: Vec<There>,
    /// With those, the names of the calls that each shiba file awaits in Rust.
    pub awaited: BTreeMap<PathBuf, BTreeSet<String>>,
    /// Where the bundled packages are.
    pub bundled: Vec<PathBuf>,
    /// `shibac check` would never end.
    pub hangs: bool,
}

/// A shiba package that was there before.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct There {
    pub dir: PathBuf,
    /// The crate it stands for.
    pub name: String,
    /// Nothing is left to wait for when a function of it returns.
    pub done: bool,
}

/// One shiba package.
#[derive(Debug)]
pub struct Package {
    pub name: String,
    pub dir: PathBuf,
    /// The Cargo package it came from.
    pub cargo: String,
    /// That package's directory, relative to the source.
    pub rust: PathBuf,
    /// What is left of its `default` features, if some were turned off.
    pub defaults: Option<Vec<String>>,
    pub edition: u16,
    pub files: usize,
    pub lines: usize,
    /// `#[test]` and `#[…::test]` functions.
    pub tests: usize,
    /// The crates it used that are not shiba packages yet.
    pub unmapped: Vec<Unmapped>,
    /// The bundled package that stands in for a crate, by Cargo package.
    pub provided: BTreeMap<String, String>,
    /// How often each rewrite was made.
    pub rules: BTreeMap<&'static str, usize>,
    /// Functions whose statements shiba's parser and Rust's were compared on.
    pub compared: usize,
    /// Functions with an error that ruled the comparison out.
    pub skipped: usize,
    pub formatted: usize,
    /// What each outside crate was used for, by Cargo package.
    pub crates: BTreeMap<String, CrateUse>,
    /// The name each outside crate has in the code, and its Cargo package.
    pub externs: BTreeMap<String, String>,
    pub sources: Vec<Source>,
}

/// One Rust file of a package.
#[derive(Debug)]
pub struct Source {
    pub rust: PathBuf,
    /// Its shiba file; an inlined module has its parent's.
    pub out: PathBuf,
    pub inlined: bool,
    /// Its crate root, a Rust file.
    pub root: PathBuf,
    /// Its module path in shiba. In an integration test it starts with the test's module.
    pub path: Vec<String>,
    /// The names it imports from outside crates, by Cargo package.
    pub names: BTreeMap<String, String>,
    /// The project's other shiba files it names.
    pub uses: BTreeSet<PathBuf>,
}

/// How a package used one outside crate.
#[derive(Debug, Default, Clone)]
pub struct CrateUse {
    /// How often each item was named.
    pub items: BTreeMap<String, usize>,
    pub files: BTreeSet<PathBuf>,
    /// Attributes and derives of the crate that were dropped.
    pub dropped: BTreeMap<String, usize>,
}

/// One file to write.
#[derive(Debug)]
pub struct OutFile {
    pub path: PathBuf,
    pub contents: Vec<u8>,
    /// A file of the project, unchanged.
    pub copied: bool,
}

/// Where a finding belongs in `PORT.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The code may compile and behave differently.
    Check,
    /// Something was left out.
    NotConverted,
    /// A manifest setting with no counterpart.
    Manifest,
    /// It looks for Rust in a file that is shiba now.
    Search,
}

/// One thing the port must know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub kind: Kind,
    /// The Rust file, relative to the source.
    pub file: PathBuf,
    /// 1-based; 0 for the whole file.
    pub line: usize,
    pub text: String,
    pub within: Option<Within>,
}

/// A method of a trait of the project, on another's type.
#[derive(Debug)]
pub struct Extension {
    pub ty: String,
    pub method: String,
    pub finding: Finding,
}

/// Where in its file a finding is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Within {
    /// The function around it.
    pub name: String,
    /// How many functions of that name come before.
    pub nth: usize,
    /// How many lines with the same words come before in that function.
    pub same: usize,
    /// The Rust line itself.
    pub code: String,
    /// The names of the calls that the function awaits.
    pub awaited: Vec<String>,
}

impl Finding {
    fn new(kind: Kind, file: &Path, line: usize, text: impl Into<String>) -> Finding {
        Finding {
            kind,
            file: file.to_path_buf(),
            line,
            text: text.into(),
            within: None,
        }
    }
}

/// Why there is nothing to write.
#[derive(Debug)]
pub enum Error {
    /// The project cannot be imported as asked.
    Project(String),
    /// The importer wrote something wrong.
    Internal(String),
}

/// Read the Cargo project at `source`, a physical directory.
pub fn import(source: &Path, options: &Options) -> Result<Imported, Error> {
    progress::step(READING, "", 0, 0);
    let mut findings = Vec::new();
    let _open = paths::Open::new(
        source,
        outside(source, &options.with),
        options.stand_ins.clone(),
    );
    let mut project =
        cargo::read(source, &options.members, &mut findings).map_err(Error::Project)?;
    let named: BTreeSet<&str> = (project.packages.iter())
        .flat_map(|package| &package.deps)
        .map(|dep| dep.package.as_str())
        .collect();
    // What is `async` is written for the bundled one.
    if options.stand_ins.contains_key("tokio") {
        return Err(Error::Project(
            "`--use tokio=..`: the import writes code for the bundled `rs_tokio` only".to_string(),
        ));
    }
    if let Some(name) = (options.stand_ins.keys()).find(|name| !named.contains(name.as_str())) {
        return Err(Error::Project(format!(
            "`--use {name}=..`: no package that is imported depends on a crate `{name}`, \
             other than for its build script"
        )));
    }
    let left = std::mem::take(&mut project.left);
    let mut deps = project.packages.iter().flat_map(|package| &package.deps);
    let linked = deps.any(|dep| dep.shiba.is_some());
    let there: BTreeSet<There> = (project.packages.iter().flat_map(|package| &package.deps))
        .filter_map(|dep| {
            Some(There {
                dir: shiba_pkg::physical(&source.join(&dep.shiba.as_ref()?.dir)).ok()?,
                name: dep.package.clone(),
                done: options.done.contains(&dep.package),
            })
        })
        .collect();
    let is_there = |name: &&String| there.iter().any(|one| one.name == **name);
    if let Some(name) = options.done.iter().find(|name| !is_there(name)) {
        return Err(Error::Project(format!(
            "`--done {name}`: no package that is imported uses a shiba package for a crate `{name}`"
        )));
    }
    features::turn_off(&mut project.packages, &options.bundled, &mut findings);
    let mut expanded = expand::expand(source, &project.packages, &mut findings);
    features::gate_tests(source, &project.packages, &mut expanded, &mut findings);
    let mut built = Vec::new();
    if options.builds.is_some() || options.macros.is_some() {
        progress::step(RUNNING, "", 0, 0);
    }
    builds::run(
        source,
        &project.packages,
        options.builds,
        &mut expanded,
        &mut built,
    );
    conditions::run(source, &project.packages, &mut expanded, &mut findings);
    derives::run(
        source,
        &mut project,
        options.macros,
        &mut expanded,
        &mut findings,
    );
    maud::run(
        source,
        &project.packages,
        &options.bundled,
        &mut expanded,
        &mut findings,
    );
    let _overlay = expand::Overlay::new(expanded);
    // Each has its old line, which is looked up below.
    for mut finding in built {
        if let Some(expanded) = expand::overlaid(&source.join(&finding.file)) {
            let at = expanded.lines.iter().position(|line| *line == finding.line);
            finding.line = at.map_or(finding.line, |at| at + 1);
        }
        findings.push(finding);
    }
    let mut imported = layout::build(source, &project, options, findings)?;
    imported.asyncs = asyncs(source, &imported.packages);
    imported.outside = left;
    imported.linked = linked;
    if !there.is_empty() {
        imported.awaited = awaits(source, &imported.packages);
    }
    imported.there = there.into_iter().collect();
    imported.bundled.clone_from(&options.bundled);
    // Lines are those of the files as they are, not as expanded.
    let line = |finding: &mut Finding| {
        if let Some(expanded) = expand::overlaid(&source.join(&finding.file)) {
            let at = finding.line.checked_sub(1);
            if let Some(&line) = at.and_then(|at| expanded.lines.get(at)) {
                finding.line = line;
            }
        }
    };
    imported.findings.iter_mut().for_each(line);
    (imported.extensions.iter_mut())
        .map(|extension| &mut extension.finding)
        .for_each(line);
    Ok(imported)
}

/// The `async` functions by shiba file. One in a comment is one too many, which does no harm.
fn asyncs(source: &Path, packages: &[Package]) -> BTreeMap<PathBuf, BTreeSet<String>> {
    let mut found: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    for file in packages.iter().flat_map(|package| &package.sources) {
        let text = tree::read(source, &file.rust).unwrap_or_default();
        let names = found.entry(file.out.clone()).or_default();
        for (at, _) in text.match_indices("async") {
            let mut words = text[at..].split_whitespace().skip(1);
            let name = words
                .find(|word| !matches!(*word, "unsafe" | "extern" | "\"C\""))
                .filter(|word| *word == "fn")
                .and_then(|_| words.next());
            if let Some(name) = name {
                let end = name.find(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '#'));
                let name = &name[..end.unwrap_or(name.len())];
                names.insert(name.trim_start_matches("r#").to_string());
            }
        }
    }
    found
}

/// The names of the calls that are awaited, by shiba file; also those in macros.
fn awaits(source: &Path, packages: &[Package]) -> BTreeMap<PathBuf, BTreeSet<String>> {
    use proc_macro2::{Delimiter, TokenStream, TokenTree};
    fn read(tokens: TokenStream, into: &mut BTreeSet<String>) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let is =
            |at: usize, ch: char| matches!(&tokens[at], TokenTree::Punct(p) if p.as_char() == ch);
        for (at, token) in tokens.iter().enumerate() {
            match token {
                TokenTree::Group(group) => read(group.stream(), into),
                TokenTree::Ident(word) if word == "await" && at > 2 && is(at - 1, '.') => {
                    let mut at = at - 2;
                    // `f(x)?.await` too.
                    while at > 0 && is(at, '?') {
                        at -= 1;
                    }
                    let called = matches!(&tokens[at], TokenTree::Group(group)
                        if group.delimiter() == Delimiter::Parenthesis);
                    if !called {
                        continue;
                    }
                    // The nearest name, or all before it in a `::<..>`.
                    let names = tokens[..at].iter().rev().take_while(|token| {
                        !matches!(token, TokenTree::Group(_))
                            && !matches!(token, TokenTree::Punct(p) if ";=.".contains(p.as_char()))
                    });
                    for token in names {
                        if let TokenTree::Ident(name) = token {
                            into.insert(name.to_string().trim_start_matches("r#").to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut found: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    for file in packages.iter().flat_map(|package| &package.sources) {
        let text = tree::read(source, &file.rust).unwrap_or_default();
        if let Ok(tokens) = text.parse() {
            read(tokens, found.entry(file.out.clone()).or_default());
        }
    }
    found
}

/// The directories `with` that add something, and what each is called in the new project.
fn outside(source: &Path, with: &[PathBuf]) -> Vec<paths::Outside> {
    // Names that the import itself writes.
    let mut taken: BTreeSet<String> = [
        "src",
        "target",
        "port.md",
        "port-rest.md",
        shiba_pkg::MANIFEST,
        shiba_pkg::LOCKFILE,
    ]
    .map(String::from)
    .into();
    let mut found = Vec::new();
    for real in outermost(with.to_vec()) {
        if real.starts_with(source) {
            continue;
        }
        let own = real.file_name().unwrap_or_default().to_string_lossy();
        let own = match own.trim_start_matches('.') {
            "" => "outside",
            own => own,
        };
        let (mut name, mut count) = (own.to_string(), 1);
        while std::fs::symlink_metadata(source.join(&name)).is_ok()
            || !taken.insert(name.to_lowercase())
        {
            count += 1;
            name = format!("{own}-{count}");
        }
        found.push(paths::Outside {
            from: paths::relative(source, &real).into(),
            out: name.into(),
            real,
        });
    }
    found
}

/// `dirs` without those inside another.
fn outermost(mut dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    // A directory comes before what it holds.
    dirs.sort();
    let mut kept: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        if !kept.iter().any(|known| dir.starts_with(known)) {
            kept.push(dir);
        }
    }
    kept
}
