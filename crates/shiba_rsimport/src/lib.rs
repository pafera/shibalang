//! `shibac import`: a Cargo project read into the files of a shiba one
//! (docs/design/importer.md). Reads the source tree and never writes; `shibac` writes.

mod absent;
mod anyhow;
mod apart;
mod aspaths;
mod axum;
mod behaviour;
pub mod benches;
mod bindings;
mod blocks;
mod bound;
mod bounds;
mod builds;
mod bundle;
mod calls;
mod cargo;
mod comments;
mod conditions;
mod consts;
mod decimals;
mod deps;
mod derives;
mod desktop;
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
mod plain;
mod pool;
mod reach;
mod rules;
mod rusqlite;
mod scopes;
mod scripts;
mod selects;
mod serdes;
mod shared;
mod soa;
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
mod values;
mod views;
mod writes;
mod zones;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use shiba_diag::progress;

pub use behaviour::{EARLY as CERTAIN, MAYBE as UNSURE};
pub use builds::{BuildScript, Builder, Built, MAY_HOLD};
pub use futures::{is_run, is_wait};
pub use rules::APART;

/// Whether many places have what a finding says, so that a few of them do.
#[must_use]
pub fn is_general(text: &str) -> bool {
    [
        behaviour::HASHED,
        behaviour::TEMPORARIES,
        behaviour::IN_JSON,
        sums::OVERFLOW,
        sums::SHIFT,
    ]
    .contains(&text)
        || (deps::table().values()).any(|entry| entry.notes.iter().any(|note| note.text == text))
}
/// What a difference that much of a project may have depends on: the check can tell where.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Concern {
    /// A float becomes a JSON value.
    Float,
    /// The keys of a JSON object are put in order.
    Order,
    /// JSON is read, and what is wrong with it told.
    Faults,
    Overflow,
    /// A `HashMap` or a `HashSet` is gone through.
    Hashed,
    /// A JSON value is read as an enum that has a variant with named fields.
    Variants,
}

/// What the check can tell of, by the text of its finding.
#[must_use]
pub fn concerns() -> BTreeMap<&'static str, Concern> {
    let notes = deps::table().values().flat_map(|entry| &entry.notes);
    notes
        .filter_map(|note| Some((note.text.as_str(), note.concern?)))
        .chain([
            (behaviour::HASHED, Concern::Hashed),
            (sums::OVERFLOW, Concern::Overflow),
        ])
        .collect()
}
pub use cargo::Unmapped;
pub use comments::code_only;
pub use deps::{table, Changed, Entry};
pub use derives::{Asked, MacroCrate, Runner, User, Written};
pub use layout::{awaited, copied, words};
pub use paths::{rename, Argument};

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
    /// Copy the directories that strings name however large they are.
    pub copy_assets: bool,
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
    /// Files to copy that are not in `files`, as there may be much in them: from where, whole,
    /// and to where.
    pub copies: Vec<(PathBuf, PathBuf)>,
    pub findings: Vec<Finding>,
    /// Methods the project gives to types it does not define: a finding each,
    /// if that type has a method of that name in shiba.
    pub extensions: Vec<Extension>,
    /// The names of the `async` functions in each shiba file, as in Rust.
    pub asyncs: BTreeMap<PathBuf, BTreeSet<String>>,
    /// Those of the functions that are not, if `there` has any.
    pub plain: BTreeMap<PathBuf, BTreeSet<String>>,
    /// What `with` needs for the path dependencies that were left out.
    pub outside: Vec<PathBuf>,
    /// Whether it uses shiba packages that were there before, and which.
    pub linked: bool,
    /// Whether it has files that a build script made on this computer, so that no report may
    /// quote its code.
    pub made: bool,
    pub there: Vec<There>,
    /// Where the bundled packages are.
    pub bundled: Vec<PathBuf>,
    /// `shibac check` would never end.
    pub hangs: bool,
    /// The project's own macros that were not run.
    pub own_macros: OwnMacros,
    /// The Rust files of the benches that are test code now.
    pub benches: BTreeSet<PathBuf>,
}

/// Macros of the project that the code still names.
#[derive(Debug, Default)]
pub struct OwnMacros {
    /// The derives that an import with `--run-macros` runs.
    pub derives: BTreeSet<String>,
    /// Their helper attributes.
    pub helpers: BTreeSet<String>,
    /// The types that have one of them.
    pub types: BTreeSet<String>,
    /// The packages, by their Cargo directory, that are gone once the derives are run.
    pub dirs: BTreeSet<PathBuf>,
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
    /// Whether that is a library of procedural macros.
    pub macros: bool,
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
    /// Whether a closure given to a stream or a cell ends in the name of a future.
    pub names_future: bool,
}

/// One Rust file of a package.
#[derive(Debug)]
pub struct Source {
    pub rust: PathBuf,
    /// Its shiba file; an inlined module has its parent's.
    pub out: PathBuf,
    pub inlined: bool,
    /// It holds only what the importer wrote for the file, whose other `Source` has the rest.
    pub generated: bool,
    /// Its crate root, a Rust file.
    pub root: PathBuf,
    /// The root of every crate that has it as a module: tests and benches may share one. That of
    /// a build script that is another file too, or another package's, is no file of the project.
    pub roots: BTreeSet<PathBuf>,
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
    /// Whether it is about a build script whose file is another shiba file too, or several.
    pub is_apart: bool,
    /// The shiba file and its line, where the check found them.
    pub at: Option<(PathBuf, usize)>,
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

/// Whether `ch` has no look of its own: it is of the class Cc, Cf, Co, Cs, Cn, Zl or Zp, which
/// are, with the spaces, what the standard library does not print, or a mark or a letter that is
/// drawn as nothing.
#[must_use]
pub fn is_unseen(ch: char) -> bool {
    if ch.is_ascii() {
        return ch.is_ascii_control();
    }
    if matches!(ch, '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
        | '\u{ffa0}' | '\u{e0100}'..='\u{e01ef}')
    {
        return true;
    }
    // Not the first in its text, so that a mark on a letter stays.
    let text = ['a', ch].iter().collect::<String>();
    let is_space = ch.is_whitespace() && !ch.is_control();
    text.escape_debug().nth(2).is_some() && (!is_space || matches!(ch, '\u{2028}' | '\u{2029}'))
}

/// The characters of `text`, and whether each is unseen. U+FE0F after a symbol is a part of it:
/// it asks for the look of an emoji.
pub fn unseen(text: &str) -> impl Iterator<Item = (char, bool)> + '_ {
    let mut last = ' ';
    text.chars().map(move |ch| {
        let before = std::mem::replace(&mut last, ch);
        let is_symbol = matches!(before, '©' | '®' | '‼' | '⁉' | '\u{2100}'..='\u{27bf}'
            | '\u{2900}'..='\u{297f}' | '\u{2b00}'..='\u{2bff}' | '〰' | '〽' | '㊗' | '㊙'
            | '\u{1f000}'..='\u{1faff}');
        (ch, is_unseen(ch) && !(ch == '\u{fe0f}' && is_symbol))
    })
}

/// `text` on one line, with the characters that have no look of their own written out.
#[must_use]
pub fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (ch, is_unseen) in unseen(text) {
        // Among these are the marks that turn the direction of the text.
        if is_unseen {
            out.extend(ch.escape_default());
        } else {
            out.push(ch);
        }
    }
    out
}

/// A text of the project, which may hold anything, for between backquotes.
#[must_use]
pub fn shown(text: &str) -> String {
    visible(text).replace('`', "'")
}

impl Finding {
    pub fn new(kind: Kind, file: &Path, line: usize, text: impl Into<String>) -> Finding {
        Finding {
            kind,
            file: file.to_path_buf(),
            line,
            text: visible(&text.into()),
            within: None,
            is_apart: false,
            at: None,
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

/// What stands for a finding on code that a build script made.
const OF_MADE: &str = "the import has something to say of the code that the build script made in \
                       this file, which it does not quote: read that code beside the Rust";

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
             other than for its build script",
            name = shown(name)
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
    let is_bundled = |name: &&String| {
        let mut there = there.iter().filter(|one| one.name == **name).peekable();
        match there.peek() {
            Some(_) => there.any(|one| options.bundled.iter().any(|dir| one.dir.starts_with(dir))),
            None => {
                named.contains(name.as_str()) && layout::stand_in(name, &options.bundled).is_some()
            }
        }
    };
    if let Some(name) = options.done.iter().find(is_bundled) {
        return Err(Error::Project(format!(
            "`--done {name}`: the shiba package for `{name}` is a bundled one, and the import \
             knows what of it is done: leave this out",
            name = shown(name)
        )));
    }
    let is_there = |name: &&String| there.iter().any(|one| one.name == **name);
    if let Some(name) = options.done.iter().find(|name| !is_there(name)) {
        return Err(Error::Project(format!(
            "`--done {name}`: no package that is imported uses a shiba package for a crate `{name}`",
            name = shown(name)
        )));
    }
    features::turn_off(&mut project.packages, &options.bundled, &mut findings);
    let mut expanded = expand::expand(source, &project.packages, &mut findings);
    let benches = benches::run(source, &mut project.packages, &mut expanded, &mut findings);
    features::gate_tests(source, &project.packages, &mut expanded, &mut findings);
    // What was said before can hold nothing that a script made.
    let mut known: BTreeSet<String> = findings.iter().map(|one| one.text.clone()).collect();
    let mut built = Vec::new();
    let mut pastes = Vec::new();
    if options.builds.is_some() || options.macros.is_some() {
        progress::step(RUNNING, "", 0, 0);
    }
    project.made = builds::run(
        source,
        &project.packages,
        options.builds,
        &mut expanded,
        &mut built,
        &mut pastes,
    );
    let has_made = !project.made.is_empty();
    known.extend(built.iter().map(|finding| finding.text.clone()));
    desktop::run(
        source,
        &project.packages,
        &mut expanded,
        &mut findings,
        &mut built,
    );
    conditions::run(source, &project.packages, &mut expanded, &mut findings);
    let own_macros = derives::run(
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
    let (scripts, renamed) = scripts::run(source, &mut project.packages, &mut expanded);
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
    imported.own_macros = own_macros;
    imported.benches = benches;
    if !there.is_empty() {
        imported.plain = plain(source, &imported.packages);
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
    hide(&mut imported.findings, &pastes, &known);
    let extensions = imported.extensions.iter_mut();
    let extensions = extensions.map(|extension| &mut extension.finding);
    for finding in imported.findings.iter_mut().chain(extensions) {
        if let Some((script, package)) = renamed.get(&finding.file) {
            finding.file.clone_from(script);
            finding.is_apart = true;
            if !is_general(&finding.text) {
                finding.text = scripts::of(package.as_deref(), &finding.text);
            }
        }
    }
    let own = |file: &mut PathBuf| {
        if let Some((script, _)) = renamed.get(file) {
            file.clone_from(script);
        }
    };
    let sources = imported
        .packages
        .iter_mut()
        .flat_map(|package| &mut package.sources);
    for file in sources {
        own(&mut file.rust);
        own(&mut file.root);
    }
    // A bench that was left out may include what a script made.
    let mut kept: BTreeSet<&Path> = BTreeSet::new();
    for source in imported.packages.iter().flat_map(|one| &one.sources) {
        kept.insert(&source.rust);
    }
    (imported.findings).retain(|one| !one.text.ends_with(MAY_HOLD) || kept.contains(&*one.file));
    imported.made = has_made || pastes.iter().any(|(file, _)| kept.contains(&**file));
    // These have the lines of the files already.
    imported.findings.extend(scripts);
    Ok(imported)
}

/// Replaces what may quote a file that a build script made: one of no line may be on it too.
fn hide(findings: &mut Vec<Finding>, pastes: &[(PathBuf, usize)], known: &BTreeSet<String>) {
    for finding in &mut *findings {
        let mut here = pastes.iter().filter(|(file, _)| *file == finding.file);
        let is_of_made = here.any(|(_, line)| finding.line == 0 || *line == finding.line);
        if is_of_made && !known.contains(&finding.text) {
            finding.text = OF_MADE.to_string();
        }
    }
    let mut seen = BTreeSet::new();
    findings.retain(|one| one.text != OF_MADE || seen.insert((one.file.clone(), one.line)));
}

/// The `async` functions by shiba file. One in a comment is one too many, which does no harm.
fn asyncs(source: &Path, packages: &[Package]) -> BTreeMap<PathBuf, BTreeSet<String>> {
    let mut found: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    let all = packages.iter().flat_map(|package| &package.sources);
    for file in all.filter(|file| !file.generated) {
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

/// The functions that are not `async`, by shiba file; one in a comment is one too many.
fn plain(source: &Path, packages: &[Package]) -> BTreeMap<PathBuf, BTreeSet<String>> {
    let mut found: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    for file in packages.iter().flat_map(|package| &package.sources) {
        let text = tree::read(source, &file.rust).unwrap_or_default();
        let names = found.entry(file.out.clone()).or_default();
        for (at, word) in text.match_indices("fn ") {
            let mut before = text[..at].split_whitespace().rev();
            let head = |word: &&str| ["unsafe", "extern", "\"C\""].contains(word);
            if before.find(|word| !head(word)) != Some("async") {
                let name = text[at + word.len()..]
                    .trim_start()
                    .trim_start_matches("r#");
                let end = name.find(|ch: char| !(ch.is_alphanumeric() || ch == '_'));
                names.insert(name[..end.unwrap_or(name.len())].to_string());
            }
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

#[cfg(test)]
mod tests {
    use super::{hide, Finding, Kind, OF_MADE};
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    #[test]
    fn a_finding_of_no_line_does_not_name_made_code() {
        let of =
            |file: &str, line, text: &str| Finding::new(Kind::Check, Path::new(file), line, text);
        let mut found = vec![
            of("a.rs", 0, "`fn made`"),
            of("a.rs", 0, "known"),
            of("a.rs", 2, "`fn own`"),
            of("a.rs", 3, "`fn made`"),
            of("b.rs", 0, "`fn own`"),
        ];
        let known = BTreeSet::from(["known".to_string()]);
        hide(&mut found, &[(PathBuf::from("a.rs"), 3)], &known);
        let texts: Vec<&str> = found.iter().map(|one| one.text.as_str()).collect();
        assert_eq!(texts, [OF_MADE, "known", "`fn own`", OF_MADE, "`fn own`"]);
    }
}
