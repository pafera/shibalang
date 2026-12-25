//! `Cargo.toml` files read by Cargo's rules, without Cargo.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use crate::{paths, Finding, Kind};

const CARGO: &str = "Cargo.toml";
pub const MACRO_CRATE: &str = "a proc-macro crate: shiba has no macros";

/// The packages to import and the profiles, which Cargo reads from the root only.
#[derive(Debug)]
pub struct Project {
    pub packages: Vec<CargoPackage>,
    pub profiles: Table,
}

#[derive(Debug)]
pub struct CargoPackage {
    /// Relative to the source root; empty for the root package.
    pub dir: PathBuf,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub edition: u16,
    pub license: Option<String>,
    pub lib: Option<Target>,
    /// Whether that is a library of procedural macros.
    pub macros: bool,
    pub bins: Vec<Target>,
    /// Integration tests: each a crate of its own.
    pub tests: Vec<Target>,
    pub deps: Vec<Dep>,
    pub features: BTreeMap<String, Vec<String>>,
    /// The optional dependencies each feature turns on itself.
    pub needs: BTreeMap<String, BTreeSet<String>>,
}

/// A crate root.
#[derive(Debug, Clone)]
pub struct Target {
    pub name: String,
    /// Relative to the source root.
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct Dep {
    /// The key in the manifest.
    pub key: String,
    /// The Cargo package it names.
    pub package: String,
    pub renamed: bool,
    pub dev: bool,
    pub optional: bool,
    pub features: Vec<String>,
    /// Whether it takes the crate's default features.
    pub defaults: bool,
    /// The `cfg(..)` or triple of a `[target.…]` table.
    pub target: Option<String>,
    /// Its directory, when it is in the source tree.
    pub path: Option<PathBuf>,
}

impl Dep {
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
    let reader = Reader { source, workspace };
    let mut dirs = BTreeSet::new();
    if root.contains_key("package") {
        dirs.insert(PathBuf::new());
    }
    if let Some(workspace) = workspace {
        dirs.extend(members(source, workspace, findings));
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
        let package = reader.package(&dir, notes.entry(dir.clone()).or_default())?;
        queue.extend(package.deps.iter().filter_map(|dep| dep.path.clone()));
        packages.insert(dir, package);
    }

    let mut packages: Vec<CargoPackage> = packages.into_values().collect();
    if !wanted.is_empty() {
        packages = chosen(packages, wanted)?;
    }
    for package in &packages {
        findings.extend(notes.remove(&package.dir).unwrap_or_default());
    }
    let profiles = root
        .get("profile")
        .and_then(Value::as_table)
        .cloned()
        .unwrap_or_default();
    Ok(Project { packages, profiles })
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
    let text = std::fs::read_to_string(source.join(&path))
        .map_err(|why| format!("`{}`: {why}", path.display()))?;
    text.parse::<Table>()
        .map_err(|why| format!("`{}`: {why}", path.display()))
}

fn note(dir: &Path, text: impl Into<String>) -> Finding {
    Finding::new(Kind::Manifest, &dir.join(CARGO), 0, text)
}

/// The directories `members` names and `exclude` does not.
fn members(source: &Path, workspace: &Table, findings: &mut Vec<Finding>) -> Vec<PathBuf> {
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
            match paths::normalize(&dir) {
                Some(dir) => found.push(dir),
                None => findings.push(note(
                    Path::new(""),
                    format!("the member `{pattern}` is outside the project; not imported"),
                )),
            }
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
}

impl Reader<'_> {
    fn package(&self, dir: &Path, findings: &mut Vec<Finding>) -> Result<CargoPackage, String> {
        let table = manifest(self.source, dir)?;
        let place = dir.join(CARGO).display().to_string();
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
        let (deps, (features, needs)) = self.dependencies(dir, &table, &place, findings)?;

        for key in ["default-run", "links"] {
            if package.contains_key(key) {
                findings.push(note(dir, format!("`{key}` has no counterpart")));
            }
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
                    format!("`crate-type = {kinds:?}`: ask for it with `shibac build --lib-type`"),
                ));
            }
        }
        self.left_out(dir, package, &table, findings);
        Ok(CargoPackage {
            dir: dir.to_path_buf(),
            version: text("version")?.unwrap_or_else(|| "0.0.0".to_string()),
            description: text("description")?,
            edition: text("edition")?
                .and_then(|text| text.parse().ok())
                .unwrap_or(2015),
            license: text("license")?,
            lib,
            macros,
            bins,
            tests: self.found(dir, &table, "test", "tests"),
            deps,
            features,
            needs,
            name,
        })
    }

    /// A `[package]` string, taken from the workspace when it says so.
    fn field(&self, package: &Table, key: &str, place: &str) -> Result<Option<String>, String> {
        let value = match package.get(key) {
            Some(Value::Table(table)) if table.contains_key("workspace") => self
                .workspace
                .ok_or_else(|| above(place))?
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
                    });
                }
                let main = path.join("main.rs");
                self.source.join(&main).is_file().then_some(Target {
                    name: entry,
                    path: main,
                })
            })
            .collect()
    }

    /// Findings for the targets an import does not convert.
    fn left_out(&self, dir: &Path, package: &Table, table: &Table, findings: &mut Vec<Finding>) {
        let mut left = |path: PathBuf, text: String| {
            findings.push(Finding::new(Kind::NotConverted, &path, 0, text));
        };
        let script = match package.get("build") {
            Some(Value::String(path)) => Some(dir.join(path)),
            Some(Value::Boolean(false)) => None,
            _ => Some(dir.join("build.rs")),
        };
        if let Some(script) = script {
            if let Ok(text) = std::fs::read_to_string(self.source.join(&script)) {
                left(
                    script,
                    format!("build script, {} lines", text.lines().count()),
                );
            }
        }
        for (kind, folder) in [("example", "examples"), ("bench", "benches")] {
            for target in self.found(dir, table, kind, folder) {
                left(target.path, kind.to_string());
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn dependencies(
        &self,
        dir: &Path,
        table: &Table,
        place: &str,
        findings: &mut Vec<Finding>,
    ) -> Result<(Vec<Dep>, (Features, Needs)), String> {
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
            for key in table
                .get("build-dependencies")
                .and_then(Value::as_table)
                .into_iter()
                .flat_map(Table::keys)
            {
                findings.push(note(dir, format!("build dependency `{key}` was left out")));
            }
        }
        let features = features(dir, table, &deps, findings);
        Ok((deps, features))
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
                .ok_or_else(|| above(place))?
                .get("dependencies")
                .and_then(|shared| shared.get(key))
                .ok_or_else(|| format!("`{place}`: the workspace has no dependency `{key}`"))?;
            (shared.as_table(), Path::new(""))
        } else {
            (own, dir)
        };
        let of = |name: &str| shared.and_then(|shared| shared.get(name));
        let mut features = strings(of("features"));
        if inherits {
            features.extend(strings(own.and_then(|own| own.get("features"))));
        }
        let package = of("package").and_then(Value::as_str);
        let mut path = None;
        if let Some(text) = of("path").and_then(Value::as_str) {
            path = paths::normalize(&base.join(text))
                .filter(|path| paths::inside(self.source, &path.join(CARGO)));
            if path.is_none() {
                findings.push(note(
                    dir,
                    format!("`{key}` is at `{text}`, outside the project; not imported"),
                ));
            }
        }
        let defaults = of("default-features").and_then(Value::as_bool) != Some(false);
        let library = (crate::deps::table().get(key).filter(|_| package.is_none()))
            .and_then(|entry| entry.library.clone());
        Ok(Dep {
            key: library.unwrap_or(key.to_string()),
            package: package.unwrap_or(key).to_string(),
            renamed: package.is_some(),
            dev: false,
            optional: own
                .and_then(|own| own.get("optional"))
                .and_then(Value::as_bool)
                == Some(true),
            features,
            defaults,
            target: None,
            path,
        })
    }
}

/// `dir/path`, without `..` when it stays in the project.
fn join(dir: &Path, path: &str) -> PathBuf {
    let path = dir.join(path);
    paths::normalize(&path).unwrap_or(path)
}

fn above(place: &str) -> String {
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
type Needs = BTreeMap<String, BTreeSet<String>>;

/// `[features]` without the entries that turn on a dependency, plus the feature each
/// optional dependency is. A `dep/feature` stays, for a dependency in the project.
fn features(
    dir: &Path,
    table: &Table,
    deps: &[Dep],
    findings: &mut Vec<Finding>,
) -> (Features, Needs) {
    let mut features: BTreeMap<String, Vec<String>> = table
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
    for dep in deps.iter().filter(|dep| dep.optional) {
        let key = dep.name();
        findings.push(note(
            dir,
            format!("`{key}` is optional in Cargo and always on here"),
        ));
        if !explicit.contains(key) {
            features.entry(key.to_string()).or_default();
        }
    }
    let needs = (features.iter())
        .map(|(name, on)| {
            let on = on.iter().map(|on| match on.split_once('/') {
                Some((dep, _)) => dep,
                None => on.strip_prefix("dep:").unwrap_or_default(),
            });
            let own = Some(name.as_str()).filter(|name| !explicit.contains(*name));
            let named: BTreeSet<&str> = on.chain(own).collect();
            let deps = deps.iter().filter(|dep| dep.optional);
            let all = deps.map(Dep::name).filter(|dep| named.contains(dep));
            (name.clone(), all.map(str::to_string).collect())
        })
        .collect();
    let known: BTreeSet<String> = features.keys().cloned().collect();
    for (name, on) in &mut features {
        // `dep/feature` turns on the feature `dep` too, if that is one.
        let more: Vec<String> = (on.iter())
            .filter_map(|other| Some(other.split_once('/')?.0.to_string()))
            .filter(|dep| known.contains(dep) && !on.contains(dep) && dep != name)
            .filter(|dep| deps.iter().any(|other| other.optional && other.key == *dep))
            .collect();
        on.extend(more);
        on.retain(|other| {
            if other.contains('/') {
                return true;
            }
            // It is always there.
            if (other.strip_prefix("dep:")).is_some_and(|dep| deps.iter().any(|it| it.key == dep)) {
                return false;
            }
            // An optional build dependency is a feature in Cargo; it is left out here.
            let keep = known.contains(other);
            if !keep {
                findings.push(note(
                    dir,
                    format!("feature `{name}` no longer turns on `{other}`"),
                ));
            }
            keep
        });
    }
    (features, needs)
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
