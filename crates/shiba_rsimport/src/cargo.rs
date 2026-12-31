//! `Cargo.toml` files read by Cargo's rules, without Cargo.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use crate::builds::Made;
use crate::{paths, shown, Finding, Kind};

const CARGO: &str = "Cargo.toml";
const MANIFEST: &str = shiba_pkg::MANIFEST;
pub const MACRO_CRATE: &str = "a proc-macro crate: shiba has no macros";

/// The packages to import and the profiles, which Cargo reads from the root only.
#[derive(Debug)]
pub struct Project {
    pub packages: Vec<CargoPackage>,
    pub profiles: Table,
    /// Whether a target is older than the 2024 edition, and whether one is not. A crate of
    /// macros counts too: what they write keeps its edition, and the crate itself may go.
    pub editions: (bool, bool),
    /// The directories to name to read the path dependencies that were left out.
    pub left: Vec<PathBuf>,
    /// What build scripts wrote for `include_bytes!`.
    pub made: Made,
}

#[derive(Debug)]
pub struct CargoPackage {
    /// Relative to the source root; empty for the root package.
    pub dir: PathBuf,
    /// Its workspace's directory, or its own when it has none.
    pub workspace: PathBuf,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub edition: u16,
    /// That, and those that its targets set for themselves.
    pub editions: Vec<u16>,
    pub license: Option<String>,
    pub lib: Option<Target>,
    /// Whether that is a library of procedural macros.
    pub macros: bool,
    pub bins: Vec<Target>,
    /// The program that `cargo run` starts, if it is named.
    pub default_run: Option<String>,
    /// Integration tests: each a crate of its own.
    pub tests: Vec<Target>,
    pub examples: Vec<Target>,
    pub benches: Vec<Target>,
    /// Its build script.
    pub script: Option<PathBuf>,
    /// Its build dependencies.
    pub build: Vec<Dep>,
    /// The files that the new script needs, from `dir`, and the line that names each.
    pub left: Vec<(usize, String)>,
    /// What that script says of the program's own resources.
    pub asked: Option<crate::bundle::Asked>,
    /// Whether this stands for the script of the package of the same directory.
    pub is_script: bool,
    pub deps: Vec<Dep>,
    /// As Cargo reads them, so with those that optional dependencies are.
    pub features: BTreeMap<String, Vec<String>>,
    /// The latter, which the manifest does not name.
    pub implicit: BTreeSet<String>,
    /// What is left of `default`, if some of it was turned off.
    pub defaults: Option<Vec<String>>,
}

/// A crate root.
#[derive(Debug, Clone)]
pub struct Target {
    pub name: String,
    /// Relative to the source root.
    pub path: PathBuf,
    /// Its `required-features`.
    pub requires: Vec<String>,
}

/// One entry of a feature's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn<'a> {
    Feature(&'a str),
    /// `dep:name`.
    Dep(&'a str),
    /// `dep/feature` and `dep?/feature`.
    In {
        dep: &'a str,
        feature: &'a str,
        weak: bool,
    },
}

impl Turn<'_> {
    pub fn of(text: &str) -> Turn<'_> {
        match text.split_once('/') {
            Some((dep, feature)) => Turn::In {
                dep: dep.trim_end_matches('?'),
                feature,
                weak: dep.ends_with('?'),
            },
            None => (text.strip_prefix("dep:")).map_or(Turn::Feature(text), Turn::Dep),
        }
    }
}

impl CargoPackage {
    /// The optional dependency that a list calls `name`.
    pub fn optional(&self, name: &str) -> Option<&Dep> {
        let mut deps = self.deps.iter();
        deps.find(|dep| dep.optional && dep.name() == name)
    }

    /// The features that the entries `on` turn on in the package, and the optional
    /// dependencies.
    pub fn turned_on(&self, on: &[String]) -> (BTreeSet<String>, BTreeSet<String>) {
        let (mut features, mut deps) = (BTreeSet::new(), BTreeSet::new());
        let mut queue: Vec<&str> = on.iter().map(String::as_str).collect();
        while let Some(entry) = queue.pop() {
            let feature = match Turn::of(entry) {
                Turn::Feature(name) => name,
                Turn::Dep(dep) => {
                    deps.insert(dep.to_string());
                    continue;
                }
                Turn::In { dep, weak, .. } => {
                    if weak || self.optional(dep).is_none() {
                        continue;
                    }
                    deps.insert(dep.to_string());
                    // And the feature of its name.
                    dep
                }
            };
            if let Some(more) = self.features.get(feature) {
                if features.insert(feature.to_string()) {
                    queue.extend(more.iter().map(String::as_str));
                }
            }
        }
        (features, deps)
    }

    /// The package that its build script is by itself, with these dependencies.
    pub fn for_script(&self, deps: Vec<Dep>) -> CargoPackage {
        CargoPackage {
            dir: self.dir.clone(),
            workspace: self.workspace.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            description: None,
            edition: self.edition,
            editions: Vec::new(),
            license: None,
            lib: None,
            macros: false,
            bins: Vec::new(),
            default_run: None,
            tests: Vec::new(),
            examples: Vec::new(),
            benches: Vec::new(),
            script: self.script.clone(),
            build: Vec::new(),
            left: Vec::new(),
            asked: None,
            is_script: true,
            deps,
            features: self.features.clone(),
            implicit: BTreeSet::new(),
            defaults: None,
        }
    }

    /// What is on by default.
    pub fn defaults_on(&self) -> (BTreeSet<String>, BTreeSet<String>) {
        self.turned_on(&["default".to_string()])
    }
}

#[derive(Debug, Clone)]
pub struct Dep {
    /// The key in the manifest.
    pub key: String,
    /// The Cargo package it names.
    pub package: String,
    pub renamed: bool,
    /// What it asks for: `0.59`.
    pub version: Option<String>,
    pub dev: bool,
    pub optional: bool,
    pub features: Vec<String>,
    /// Whether it takes the crate's default features.
    pub defaults: bool,
    /// The `cfg(..)` or triple of a `[target.…]` table.
    pub target: Option<String>,
    /// Its directory, when that may be read.
    pub path: Option<PathBuf>,
    /// The directory to name with `--with`, when it may not.
    pub left: Option<PathBuf>,
    /// The shiba package that is there already; then `path` is none.
    pub shiba: Option<Shiba>,
}

/// A directory with a `shiba.toml`: it is used as it is.
#[derive(Debug, Clone)]
pub struct Shiba {
    /// Relative to the source root.
    pub dir: PathBuf,
    pub name: String,
    /// What the Rust code calls it.
    pub library: String,
    pub features: BTreeSet<String>,
    /// The packages it needs, and what those need.
    pub uses: BTreeSet<String>,
}

impl Dep {
    /// Whether it is neither of the project nor a shiba package.
    pub fn is_crate(&self) -> bool {
        self.path.is_none() && self.shiba.is_none()
    }

    /// Its key in Cargo.toml, not the name of its library.
    pub fn name(&self) -> &str {
        if self.renamed {
            &self.key
        } else {
            &self.package
        }
    }
}

/// A dependency with no shiba package yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unmapped {
    pub name: String,
    pub dev: bool,
    pub target: Option<String>,
}

/// Read the project at `source`: its workspace members, or its one package.
pub fn read(
    source: &Path,
    wanted: &[String],
    findings: &mut Vec<Finding>,
) -> Result<Project, String> {
    let root = manifest(source, Path::new(""))?;
    let workspace = root.get("workspace").and_then(Value::as_table);
    let mut left = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    if root.contains_key("package") {
        dirs.insert(PathBuf::new());
    }
    if let Some(workspace) = workspace {
        dirs.extend(members(source, workspace, findings, &mut left));
    }
    if dirs.is_empty() {
        return Err(format!("`{CARGO}` has neither a package nor a workspace"));
    }
    for table in ["patch", "replace"] {
        if root.contains_key(table) {
            findings.push(note(Path::new(""), format!("`[{table}]` was not read")));
        }
    }

    // Cargo also takes in every path dependency under the root.
    let mut packages: BTreeMap<PathBuf, CargoPackage> = BTreeMap::new();
    let mut notes: BTreeMap<PathBuf, Vec<Finding>> = BTreeMap::new();
    let mut queue: Vec<PathBuf> = dirs.into_iter().collect();
    while let Some(dir) = queue.pop() {
        if packages.contains_key(&dir) {
            continue;
        }
        let far = if paths::root(&dir) == Path::new("") {
            None
        } else {
            Some(above(source, &dir)?)
        };
        let (base, workspace) = match &far {
            None => (Path::new(""), workspace),
            Some(Some((base, table))) => (base.as_path(), Some(table)),
            Some(None) => (dir.as_path(), None),
        };
        let reader = Reader {
            source,
            workspace,
            base,
        };
        let package = reader.package(&dir, notes.entry(dir.clone()).or_default())?;
        queue.extend(package.deps.iter().filter_map(|dep| dep.path.clone()));
        packages.insert(dir, package);
    }

    // A member may be a shiba package already, which its dependents use.
    let links: BTreeSet<PathBuf> = (packages.values().flat_map(|package| &package.deps))
        .filter_map(|dep| Some(dep.shiba.as_ref()?.dir.clone()))
        .collect();
    packages.retain(|dir, _| !links.contains(dir));
    let mut packages: Vec<CargoPackage> = packages.into_values().collect();
    // The project's own come first, and so keep their names.
    packages.sort_by_key(|package| paths::root(&package.dir) != Path::new(""));
    if !wanted.is_empty() {
        packages = chosen(packages, wanted)?;
    }
    for package in &packages {
        findings.extend(notes.remove(&package.dir).unwrap_or_default());
        left.extend(package.deps.iter().filter_map(|dep| dep.left.clone()));
    }
    let left = crate::outermost(left.into_iter().collect());
    let used = packages.iter().map(|package| package.dir.as_path());
    for real in paths::unused(used.chain(links.iter().map(PathBuf::as_path))) {
        let text = format!(
            "`{}` of `--with`: no path dependency leads there",
            shown(&real.to_string_lossy())
        );
        findings.push(note(Path::new(""), text));
    }
    let profiles = root
        .get("profile")
        .and_then(Value::as_table)
        .cloned()
        .unwrap_or_default();
    let mut editions = packages.iter().flat_map(|package| &package.editions);
    Ok(Project {
        made: Made::new(),
        editions: (
            editions.clone().any(|&edition| edition < 2024),
            editions.any(|&edition| edition >= 2024),
        ),
        packages,
        profiles,
        left,
    })
}

/// The workspace of the package at `dir` outside the project, as Cargo finds it, but
/// not above the directory that may be read.
fn above(source: &Path, dir: &Path) -> Result<Option<(PathBuf, Table)>, String> {
    let shared = |table: Table| match table.get("workspace") {
        Some(Value::Table(shared)) => Some(shared.clone()),
        _ => None,
    };
    let own = manifest(source, dir)?;
    let named = own.get("package").and_then(|own| own.get("workspace"));
    if let Some(named) = named.and_then(Value::as_str) {
        let at = paths::known(&dir.join(named))
            .filter(|at| paths::inside(source, &at.join(CARGO)))
            .ok_or_else(|| {
                let at = source.join(dir).join(named);
                let at = shiba_pkg::physical(&at).unwrap_or(at);
                format!(
                    "`{}` is of the workspace at `{}`: {}",
                    shown(&paths::slashed(&dir.join(CARGO))),
                    shown(named),
                    paths::advice(&at, |at| format!("name that too, with `--with {at}`"))
                )
            })?;
        return Ok(shared(manifest(source, &at)?).map(|table| (at, table)));
    }
    let root = paths::root(dir);
    for at in dir.ancestors().take_while(|at| at.starts_with(&root)) {
        if !source.join(at).join(CARGO).is_file() {
            continue;
        }
        let Some(table) = shared(manifest(source, at)?) else {
            continue;
        };
        let out = |out: &String| dir.starts_with(at.join(out));
        if at == dir || !strings(table.get("exclude")).iter().any(out) {
            return Ok(Some((at.to_path_buf(), table)));
        }
    }
    Ok(None)
}

/// The directory to name with `--with` for the crate at `real`: that of its workspace,
/// if there may be one. Only whether there are manifests above is looked at.
fn wanted(real: &Path) -> PathBuf {
    let mut above = real.ancestors().skip(1);
    above
        .find(|dir| dir.join(CARGO).is_file())
        .unwrap_or(real)
        .to_path_buf()
}

/// Why the crate at `text` from `base` is left out, and the directory that `--with` needs.
fn refused(source: &Path, base: &Path, text: &str) -> (String, Option<PathBuf>) {
    let dir = source.join(base).join(text);
    let Ok(real) = shiba_pkg::physical(&dir) else {
        // A crate may have gone when the one above it became shiba.
        let above = (Path::new(text).ancestors().skip(1))
            .take_while(|at| at.file_name().is_some())
            .find(|at| source.join(base).join(at).join(MANIFEST).is_file());
        let why = above.map_or_else(String::new, |at| {
            format!(
                ", and `{}` is a shiba package now",
                shown(&paths::slashed(at))
            )
        });
        return (format!("which is missing{why}; not imported"), None);
    };
    let shiba = real.join(MANIFEST).is_file();
    if !shiba && !real.join(CARGO).is_file() {
        let why = format!("which has neither a `{CARGO}` nor a `{MANIFEST}`; not imported");
        return (why, None);
    }
    // A link in a directory that may be read leads out of it.
    if paths::place(&real).is_some() {
        return ("outside the project; not imported".to_string(), None);
    }
    if shiba {
        let why = format!(
            "outside the project, and a shiba package already: {}",
            paths::advice(&real, |dir| format!("`--with {dir}` uses it"))
        );
        return (why, Some(real));
    }
    let dir = wanted(&real);
    let why = format!(
        "outside the project; not imported: {}",
        paths::advice(&dir, |dir| format!("`--with {dir}` does that"))
    );
    (why, Some(dir))
}

/// The shiba package in the directory `text` from `base`, if there is one that may be
/// read. The code calls it by its Cargo library's name, or else by `key`.
fn shiba(source: &Path, base: &Path, text: &str, key: &str) -> Option<Result<Shiba, String>> {
    let dir = paths::place(&shiba_pkg::physical(&source.join(base).join(text)).ok()?)?;
    let file = dir.join(MANIFEST);
    // The project itself is what is imported.
    if dir == Path::new("") || !readable(source, &file) {
        return None;
    }
    let text = shiba_pkg::files::read_to_string(source.join(&file)).unwrap_or_default();
    let id = shiba_span::SourceMap::new().add_file(MANIFEST, text.clone());
    let (parsed, mut sink) = shiba_pkg::Manifest::parse(&text, id);
    let Some(parsed) = parsed else {
        let why: Vec<String> = (sink.take().into_iter())
            .map(|diagnostic| diagnostic.message)
            .collect();
        return Some(Err(why.join("; ")));
    };
    let old = manifest(source, &dir).ok();
    let library = (old.as_ref())
        .and_then(|old| old.get("lib")?.get("name")?.as_str())
        .unwrap_or(key);
    let mut uses = BTreeSet::new();
    needs(source, &dir, &parsed, &mut BTreeSet::new(), &mut uses);
    Some(Ok(Shiba {
        dir,
        uses,
        name: parsed.package.name,
        library: library.replace('-', "_"),
        features: parsed.features.into_iter().collect(),
    }))
}

/// Whether `file` is one that may be read: not a pipe, say.
fn readable(source: &Path, file: &Path) -> bool {
    paths::inside(source, file) && source.join(file).is_file()
}

/// Add the names of the packages that the one in `dir` needs, and of what those that may
/// be read need.
fn needs(
    source: &Path,
    dir: &Path,
    package: &shiba_pkg::Manifest,
    seen: &mut BTreeSet<PathBuf>,
    names: &mut BTreeSet<String>,
) {
    for dep in &package.dependencies {
        names.insert(dep.package.as_ref().unwrap_or(&dep.name).clone());
        let shiba_pkg::DepSpec::Path { path, .. } = &dep.spec else {
            continue;
        };
        let real = shiba_pkg::physical(&source.join(dir).join(path)).ok();
        let Some(dir) = real.and_then(|real| paths::place(&real)) else {
            continue;
        };
        let file = dir.join(MANIFEST);
        if readable(source, &file) && seen.insert(dir.clone()) {
            let text = shiba_pkg::files::read_to_string(source.join(&file)).unwrap_or_default();
            let id = shiba_span::SourceMap::new().add_file(MANIFEST, text.clone());
            if let (Some(package), _) = shiba_pkg::Manifest::parse(&text, id) {
                needs(source, &dir, &package, seen, names);
            }
        }
    }
}

/// The package directory at `text` from `base`, if it may be read.
fn reach(source: &Path, base: &Path, text: &str) -> Option<PathBuf> {
    let holds = |dir: &PathBuf| paths::inside(source, &dir.join(CARGO));
    // One directory may have several names, and must be one package.
    let real = || paths::place(&shiba_pkg::physical(&source.join(base).join(text)).ok()?);
    paths::normalize(&base.join(text))
        .filter(holds)
        .or_else(|| real().filter(holds))
}

/// The packages `wanted` names and the path dependencies they need.
fn chosen(packages: Vec<CargoPackage>, wanted: &[String]) -> Result<Vec<CargoPackage>, String> {
    let mut keep: BTreeSet<PathBuf> = BTreeSet::new();
    let mut queue = Vec::new();
    for name in wanted {
        let found = packages.iter().find(|package| package.name == *name);
        let Some(found) = found else {
            let names: Vec<&str> = packages.iter().map(|p| p.name.as_str()).collect();
            return Err(format!(
                "no member is called `{name}`; there are: {}",
                names.join(", ")
            ));
        };
        queue.push(found.dir.clone());
    }
    while let Some(dir) = queue.pop() {
        if !keep.insert(dir.clone()) {
            continue;
        }
        let package = packages.iter().find(|package| package.dir == dir);
        queue.extend(
            package
                .iter()
                .flat_map(|package| &package.deps)
                .filter_map(|dep| dep.path.clone()),
        );
    }
    Ok(packages
        .into_iter()
        .filter(|package| keep.contains(&package.dir))
        .collect())
}

fn manifest(source: &Path, dir: &Path) -> Result<Table, String> {
    let path = dir.join(CARGO);
    if !paths::inside(source, &path) {
        return Err(format!("`{}` is not a file of the project", path.display()));
    }
    let text = shiba_pkg::files::read_to_string(source.join(&path))
        .map_err(|why| format!("`{}`: {why}", path.display()))?;
    text.parse::<Table>()
        .map_err(|why| format!("`{}`: {why}", path.display()))
}

fn note(dir: &Path, text: impl Into<String>) -> Finding {
    Finding::new(Kind::Manifest, &dir.join(CARGO), 0, text)
}

/// The directories `members` names and `exclude` does not.
fn members(
    source: &Path,
    workspace: &Table,
    findings: &mut Vec<Finding>,
    left: &mut BTreeSet<PathBuf>,
) -> Vec<PathBuf> {
    let excluded: Vec<PathBuf> = strings(workspace.get("exclude"))
        .iter()
        .filter_map(|path| paths::normalize(Path::new(path)))
        .collect();
    let mut found = Vec::new();
    for pattern in strings(workspace.get("members")) {
        let globbed = pattern.contains(['*', '?']);
        let mut dirs = vec![PathBuf::new()];
        for part in pattern.split('/').filter(|part| !matches!(*part, "" | ".")) {
            dirs = if part == "**" {
                below(source, dirs)
            } else if part.contains(['*', '?']) {
                dirs.iter()
                    .flat_map(|dir| {
                        subdirectories(&source.join(dir))
                            .into_iter()
                            .filter(|name| matches(part, name))
                            .map(|name| dir.join(name))
                            .collect::<Vec<_>>()
                    })
                    .collect()
            } else {
                dirs.iter().map(|dir| dir.join(part)).collect()
            };
        }
        // A glob may match directories that are no package; a plain name must be one.
        dirs.retain(|dir| !globbed || source.join(dir).join(CARGO).is_file());
        for dir in dirs {
            if let Some(dir) = paths::normalize(&dir) {
                found.push(dir);
                continue;
            }
            let text = dir.to_string_lossy();
            if let Some(dir) = reach(source, Path::new(""), &text) {
                found.push(dir);
                continue;
            }
            let (why, with) = refused(source, Path::new(""), &text);
            left.extend(with);
            findings.push(note(
                Path::new(""),
                format!(
                    "the member `{}` is at `{}`, {why}",
                    shown(&pattern),
                    shown(&paths::slashed(&dir))
                ),
            ));
        }
    }
    // The caller knows whether the root is a package.
    found.retain(|dir| *dir != Path::new("") && !excluded.iter().any(|out| dir.starts_with(out)));
    found
}

/// `dirs` and every directory under them, but no links, hidden or build ones.
fn below(source: &Path, dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut found = BTreeSet::new();
    let mut queue = dirs;
    while let Some(dir) = queue.pop() {
        for name in subdirectories(&source.join(&dir)) {
            let next = dir.join(&name);
            if !name.starts_with('.') && name != "target" && !source.join(&next).is_symlink() {
                queue.push(next);
            }
        }
        found.insert(dir);
    }
    found.into_iter().collect()
}

fn subdirectories(dir: &Path) -> Vec<String> {
    entries(dir)
        .into_iter()
        .filter(|name| dir.join(name).is_dir())
        .collect()
}

/// The names in `dir`, sorted; empty when it cannot be read.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// Whether `name` matches a glob of `*` and `?`.
fn matches(pattern: &str, name: &str) -> bool {
    let mut chars = pattern.chars();
    match chars.next() {
        None => name.is_empty(),
        Some('*') => {
            let rest = chars.as_str();
            matches(rest, name)
                || name
                    .char_indices()
                    .any(|(at, ch)| matches(rest, &name[at + ch.len_utf8()..]))
        }
        Some(want) => {
            let mut name = name.chars();
            name.next().is_some_and(|ch| want == '?' || want == ch)
                && matches(chars.as_str(), name.as_str())
        }
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_string))
        .collect()
}

struct Reader<'a> {
    source: &'a Path,
    workspace: Option<&'a Table>,
    /// The workspace's directory.
    base: &'a Path,
}

impl Reader<'_> {
    fn package(&self, dir: &Path, findings: &mut Vec<Finding>) -> Result<CargoPackage, String> {
        let table = manifest(self.source, dir)?;
        let place = paths::slashed(&dir.join(CARGO));
        let package = table
            .get("package")
            .and_then(Value::as_table)
            .ok_or_else(|| format!("`{place}` has no `[package]`"))?;
        let name = package
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("`{place}`: the package has no name"))?
            .to_string();
        // It becomes a directory, so it must be a plain name, as in Cargo.
        if name.is_empty()
            || !name
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
        {
            return Err(format!("`{place}`: `{name}` is not a package name"));
        }
        let text = |key: &str| self.field(package, key, &place);
        let lib = self.library(dir, &name, &table, findings);
        let bins = self.programs(dir, &name, &table);
        let (deps, features, implicit) = self.dependencies(dir, &table, &place, findings)?;

        if package.contains_key("links") {
            findings.push(note(dir, "`links` has no counterpart".to_string()));
        }
        let mut macros = false;
        if let Some(lib) = table.get("lib").and_then(Value::as_table) {
            macros = lib.get("proc-macro").and_then(Value::as_bool) == Some(true);
            if macros {
                findings.push(note(dir, MACRO_CRATE));
            }
            let kinds = strings(lib.get("crate-type"));
            if kinds.iter().any(|kind| kind != "lib" && kind != "rlib") {
                findings.push(note(
                    dir,
                    format!(
                        "`crate-type = {}`: ask for it with `shibac build --lib-type`",
                        shown(&format!("{kinds:?}"))
                    ),
                ));
            }
        }
        let script = match package.get("build") {
            Some(Value::String(path)) => Some(dir.join(path)),
            Some(Value::Boolean(false)) => None,
            _ => Some(dir.join("build.rs")),
        };
        let script = script.filter(|script| self.source.join(script).is_file());
        let script = script.map(|script| paths::known(&script).unwrap_or(script));
        let edition = text("edition")?
            .and_then(|text| text.parse().ok())
            .unwrap_or(2015);
        let own = ["lib", "bin", "test", "example", "bench"].map(|kind| match table.get(kind) {
            Some(Value::Array(all)) => all.iter().collect(),
            one => one.into_iter().collect::<Vec<_>>(),
        });
        let own = own.iter().flatten().filter_map(|target| {
            let edition = target.get("edition")?.as_str()?;
            edition.parse().ok()
        });
        Ok(CargoPackage {
            editions: own.chain([edition]).collect(),
            dir: dir.to_path_buf(),
            workspace: self.base.to_path_buf(),
            version: text("version")?.unwrap_or_else(|| "0.0.0".to_string()),
            description: text("description")?,
            edition,
            license: text("license")?,
            lib,
            macros,
            bins,
            default_run: text("default-run")?,
            tests: self.found(dir, &table, "test", "tests"),
            examples: self.examples(dir, &table, findings),
            benches: self.found(dir, &table, "bench", "benches"),
            script,
            build: self.build_dependencies(dir, &table, &place),
            left: Vec::new(),
            asked: None,
            is_script: false,
            deps,
            features,
            implicit,
            defaults: None,
            name,
        })
    }

    /// A `[package]` string, taken from the workspace when it says so.
    fn field(&self, package: &Table, key: &str, place: &str) -> Result<Option<String>, String> {
        let value = match package.get(key) {
            Some(Value::Table(table)) if table.contains_key("workspace") => self
                .workspace
                .ok_or_else(|| up(self.source, self.base, place))?
                .get("package")
                .and_then(|shared| shared.get(key)),
            other => other,
        };
        Ok(value.and_then(Value::as_str).map(str::to_string))
    }

    fn library(
        &self,
        dir: &Path,
        name: &str,
        table: &Table,
        findings: &mut Vec<Finding>,
    ) -> Option<Target> {
        let lib = table.get("lib").and_then(Value::as_table);
        let of = |key: &str| lib.and_then(|lib| lib.get(key)).and_then(Value::as_str);
        let path = join(dir, of("path").unwrap_or("src/lib.rs"));
        if !self.source.join(&path).is_file() || !paths::inside(self.source, &path) {
            if lib.is_some() || self.source.join(&path).exists() {
                findings.push(Finding::new(
                    Kind::NotConverted,
                    &path,
                    0,
                    "the library has no such file in the project",
                ));
            }
            return None;
        }
        Some(Target {
            name: of("name").map_or_else(|| name.replace('-', "_"), str::to_string),
            path,
            requires: Vec::new(),
        })
    }

    /// `src/main.rs`, `src/bin/*` and `[[bin]]`; the package's own program first.
    fn programs(&self, dir: &Path, name: &str, table: &Table) -> Vec<Target> {
        let mut found = Vec::new();
        let auto = table
            .get("package")
            .and_then(|package| package.get("autobins"))
            .and_then(Value::as_bool)
            != Some(false);
        let main = dir.join("src/main.rs");
        let mut inferred = self.roots(&dir.join("src/bin"));
        if self.source.join(&main).is_file() {
            inferred.insert(
                0,
                Target {
                    name: name.to_string(),
                    path: main,
                    requires: Vec::new(),
                },
            );
        }
        for bin in listed(table, "bin") {
            let Some(bin_name) = bin.get("name").and_then(Value::as_str) else {
                continue;
            };
            let path = match bin.get("path").and_then(Value::as_str) {
                Some(path) => join(dir, path),
                None => match inferred.iter().find(|known| known.name == bin_name) {
                    Some(known) => known.path.clone(),
                    // The layout reports that it is missing.
                    None => dir.join("src/bin").join(format!("{bin_name}.rs")),
                },
            };
            found.push(Target {
                name: bin_name.to_string(),
                path,
                requires: strings(bin.get("required-features")),
            });
        }
        if auto {
            for target in inferred {
                if !found
                    .iter()
                    .any(|known| known.name == target.name || known.path == target.path)
                {
                    found.push(target);
                }
            }
        }
        found.sort_by_key(|target| (target.name != name, target.name.clone()));
        found
    }

    /// The crate roots of `[[kind]]` and of directory `folder`.
    fn found(&self, dir: &Path, table: &Table, kind: &str, folder: &str) -> Vec<Target> {
        let inferred = self.roots(&dir.join(folder));
        let auto = table
            .get("package")
            .and_then(|package| package.get(format!("auto{folder}")))
            .and_then(Value::as_bool)
            != Some(false);
        let mut found = if auto { inferred.clone() } else { Vec::new() };
        for entry in listed(table, kind) {
            let of = |key: &str| entry.get(key).and_then(Value::as_str);
            let Some(name) = of("name") else {
                continue;
            };
            let path = match of("path") {
                Some(path) => join(dir, path),
                None => match inferred.iter().find(|known| known.name == name) {
                    Some(known) => known.path.clone(),
                    None => dir.join(folder).join(format!("{name}.rs")),
                },
            };
            found.retain(|known| known.path != path && known.name != name);
            found.push(Target {
                name: name.to_string(),
                path,
                requires: strings(entry.get("required-features")),
            });
        }
        found
    }

    /// `dir/x.rs` and `dir/x/main.rs`.
    fn roots(&self, dir: &Path) -> Vec<Target> {
        entries(&self.source.join(dir))
            .into_iter()
            .filter_map(|entry| {
                let path = dir.join(&entry);
                if let Some(stem) = entry.strip_suffix(".rs") {
                    return Some(Target {
                        name: stem.to_string(),
                        path,
                        requires: Vec::new(),
                    });
                }
                let main = path.join("main.rs");
                self.source.join(&main).is_file().then_some(Target {
                    name: entry,
                    path: main,
                    requires: Vec::new(),
                })
            })
            .collect()
    }

    /// Findings for the targets an import does not convert.
    /// The examples that are programs.
    fn examples(&self, dir: &Path, table: &Table, findings: &mut Vec<Finding>) -> Vec<Target> {
        let mut found = self.found(dir, table, "example", "examples");
        let is_library = |target: &Target| {
            listed(table, "example").into_iter().any(|entry| {
                let kinds = strings(entry.get("crate-type"));
                entry.get("name").and_then(Value::as_str) == Some(&target.name)
                    && kinds.iter().any(|kind| kind != "bin")
            })
        };
        found.retain(|target| {
            let is_library = is_library(target);
            if is_library {
                findings.push(Finding::new(
                    Kind::NotConverted,
                    &target.path,
                    0,
                    "an example that is a library, not a program",
                ));
            }
            !is_library
        });
        found
    }

    fn dependencies(
        &self,
        dir: &Path,
        table: &Table,
        place: &str,
        findings: &mut Vec<Finding>,
    ) -> Result<(Vec<Dep>, Features, BTreeSet<String>), String> {
        let mut deps = Vec::new();
        let mut tables = vec![(None, table)];
        if let Some(targets) = table.get("target").and_then(Value::as_table) {
            for (cfg, target) in targets {
                tables.extend(target.as_table().map(|table| (Some(cfg.clone()), table)));
            }
        }
        for (target, table) in tables {
            for (kind, dev) in [("dependencies", false), ("dev-dependencies", true)] {
                let Some(entries) = table.get(kind).and_then(Value::as_table) else {
                    continue;
                };
                for (key, value) in entries {
                    let dep = self.dependency(dir, key, value, place, findings)?;
                    deps.push(Dep {
                        dev,
                        target: target.clone(),
                        ..dep
                    });
                }
            }
        }
        let (features, implicit) = features(dir, table, &deps, findings);
        Ok((deps, features, implicit))
    }

    /// Those of every system. `scripts.rs` tells which are left out.
    fn build_dependencies(&self, dir: &Path, table: &Table, place: &str) -> Vec<Dep> {
        let targets = table.get("target").and_then(Value::as_table);
        let targets = targets.into_iter().flat_map(Table::values);
        std::iter::once(table)
            .chain(targets.filter_map(Value::as_table))
            .filter_map(|table| table.get("build-dependencies")?.as_table())
            .flatten()
            .filter_map(|(key, value)| {
                self.dependency(dir, key, value, place, &mut Vec::new())
                    .ok()
            })
            .collect()
    }

    fn dependency(
        &self,
        dir: &Path,
        key: &str,
        value: &Value,
        place: &str,
        findings: &mut Vec<Finding>,
    ) -> Result<Dep, String> {
        let own = value.as_table();
        let inherits = own.is_some_and(|own| own.contains_key("workspace"));
        // What the entry says, and the directory its `path` starts at.
        let (shared, base) = if inherits {
            let shared = self
                .workspace
                .ok_or_else(|| up(self.source, self.base, place))?
                .get("dependencies")
                .and_then(|shared| shared.get(key))
                .ok_or_else(|| format!("`{place}`: the workspace has no dependency `{key}`"))?;
            (shared.as_table(), self.base)
        } else {
            (own, dir)
        };
        let of = |name: &str| shared.and_then(|shared| shared.get(name));
        let mut features = strings(of("features"));
        if inherits {
            features.extend(strings(own.and_then(|own| own.get("features"))));
        }
        let package = of("package").and_then(Value::as_str);
        let (mut path, mut left, mut ready) = (None, None, None);
        let stand_in = paths::stand_in(package.unwrap_or(key));
        // What the crate it stands for calls itself.
        let library = (stand_in.as_ref().and(of("path")).and_then(Value::as_str))
            .and_then(|text| reach(self.source, base, text))
            .and_then(|dir| {
                shiba_pkg::files::read_to_string(self.source.join(dir).join(CARGO)).ok()
            })
            .and_then(|text| text.parse::<Table>().ok())
            .and_then(|table| Some(table.get("lib")?.get("name")?.as_str()?.to_string()));
        let mut given = None;
        if let Some(real) = &stand_in {
            // The caller chose it, so one that cannot be used is no detail.
            let text = real.to_string_lossy();
            let mut found = shiba(self.source, Path::new(""), &text, key)
                .unwrap_or_else(|| Err(format!("it holds no `{MANIFEST}` that may be read")))
                .map_err(|why| {
                    let name = shown(package.unwrap_or(key));
                    format!("`--use {name}={}`: {}", shown(&text), shown(&why))
                })?;
            let known = crate::deps::table().get(key);
            if package.is_some() {
                found.library = key.replace('-', "_");
            } else if let Some(own) = known.and_then(|entry| entry.library.clone()) {
                found.library = own;
            } else if let Some(own) = library {
                found.library = own.replace('-', "_");
                given = Some(found.library.clone());
            }
            let version = (of("version").and_then(Value::as_str))
                .or(value.as_str())
                .map_or_else(String::new, |version| format!(" `{}`", shown(version)));
            let text = format!(
                "`{}`{version} is the shiba package `{}`, as `--use` says",
                shown(key),
                shown(&found.name)
            );
            findings.push(note(dir, text));
            ready = Some(found);
        }
        let named = of("path").and_then(Value::as_str);
        if let Some(text) = named.filter(|_| stand_in.is_none()) {
            match shiba(self.source, base, text, key) {
                Some(Ok(mut found)) => {
                    if package.is_some() {
                        found.library = key.replace('-', "_");
                    }
                    ready = Some(found);
                }
                Some(Err(why)) => findings.push(note(
                    dir,
                    format!(
                        "`{}`: the `{MANIFEST}` in `{}` was not used: {}",
                        shown(key),
                        shown(text),
                        shown(&why)
                    ),
                )),
                None => path = reach(self.source, base, text),
            }
            if path.is_none() && ready.is_none() {
                let (why, with) = refused(self.source, base, text);
                left = with;
                findings.push(note(
                    dir,
                    format!("`{}` is at `{}`, {why}", shown(key), shown(text)),
                ));
            }
        }
        let defaults = of("default-features").and_then(Value::as_bool) != Some(false);
        let library = (crate::deps::table().get(key).filter(|_| package.is_none()))
            .and_then(|entry| entry.library.clone());
        Ok(Dep {
            key: library.or(given).unwrap_or(key.to_string()),
            package: package.unwrap_or(key).to_string(),
            renamed: package.is_some(),
            version: (of("version").and_then(Value::as_str))
                .or(shared.is_none().then(|| value.as_str()).flatten())
                .map(str::to_string),
            dev: false,
            optional: own
                .and_then(|own| own.get("optional"))
                .and_then(Value::as_bool)
                == Some(true),
            features,
            defaults,
            target: None,
            path,
            left,
            shiba: ready,
        })
    }
}

/// `dir/path`, without `..` when it may be read.
fn join(dir: &Path, path: &str) -> PathBuf {
    let path = dir.join(path);
    paths::known(&path).unwrap_or(path)
}

/// What to do about a package at `dir` whose workspace is not there to read.
fn up(source: &Path, dir: &Path, place: &str) -> String {
    if paths::root(dir) != Path::new("") {
        let top = paths::real_root(source, dir);
        let wanted = wanted(&top);
        if wanted == top {
            return format!("`{place}` inherits from a workspace, and there is none above it");
        }
        return format!(
            "`{place}` inherits from a workspace above it: {}",
            paths::advice(&wanted, |dir| format!("name that with `--with {dir}`"))
        );
    }
    format!(
        "`{place}` inherits from a workspace above it: import the workspace's directory \
         with `--member`"
    )
}

/// The tables of `[[kind]]`.
fn listed<'a>(table: &'a Table, kind: &str) -> impl Iterator<Item = &'a Table> {
    table
        .get(kind)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_table)
}

type Features = BTreeMap<String, Vec<String>>;

/// `[features]`, plus the feature that each optional dependency is, and the names of those.
fn features(
    dir: &Path,
    table: &Table,
    deps: &[Dep],
    findings: &mut Vec<Finding>,
) -> (Features, BTreeSet<String>) {
    let mut features: Features = table
        .get("features")
        .and_then(Value::as_table)
        .into_iter()
        .flatten()
        .map(|(name, on)| (name.clone(), strings(Some(on))))
        .collect();
    // `dep:name` anywhere takes away the feature `name` would be.
    let explicit: BTreeSet<String> = features
        .values()
        .flatten()
        .filter_map(|on| on.strip_prefix("dep:").map(str::to_string))
        .collect();
    let mut implicit = BTreeSet::new();
    for name in deps.iter().filter(|dep| dep.optional).map(Dep::name) {
        if !explicit.contains(name) && !features.contains_key(name) {
            implicit.insert(name.to_string());
        }
    }
    let own = |name: &String| (name.clone(), vec![format!("dep:{name}")]);
    features.extend(implicit.iter().map(own));
    let known: BTreeSet<String> = features.keys().cloned().collect();
    for (name, on) in &mut features {
        on.retain(|other| {
            // An optional build dependency is a feature in Cargo; it is left out here.
            let keep = match Turn::of(other) {
                Turn::Feature(other) => known.contains(other),
                Turn::Dep(dep) => deps.iter().any(|it| it.name() == dep),
                Turn::In { .. } => true,
            };
            if !keep {
                findings.push(note(
                    dir,
                    format!(
                        "feature `{}` no longer turns on `{}`",
                        shown(name),
                        shown(other)
                    ),
                ));
            }
            keep
        });
    }
    (features, implicit)
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn a_member_glob_matches_whole_names() {
        assert!(matches("*", "core"));
        assert!(matches("lib-*", "lib-é"));
        assert!(matches("a?c", "abc"));
        assert!(!matches("lib-*", "a-lib-x"));
        assert!(!matches("a?c", "ac"));
    }
}
