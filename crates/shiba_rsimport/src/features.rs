//! Default features that need a crate with no shiba package are off, and what needs a
//! feature that is off.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::cargo::{CargoPackage, Dep, Turn};
use crate::expand::Expanded;
use crate::{deps, layout, shown, tree, Finding, Kind};

/// A package's index and its feature.
type Feature = (usize, String);

/// Whether nothing here stands for `dep`, which is no part of the project.
fn missing(dep: &Dep, bundled: &[PathBuf]) -> bool {
    dep.optional
        && dep.is_crate()
        && !deps::table().contains_key(&dep.package)
        && layout::stand_in(&dep.package, bundled).is_none()
}

/// The feature that `on`, listed by the package `at`, names in the project.
fn leads(packages: &[CargoPackage], at: usize, on: &str) -> Option<Feature> {
    match Turn::of(on) {
        Turn::Feature(on) => Some((at, on.to_string())),
        Turn::Dep(_) => None,
        Turn::In { dep, feature, .. } => {
            let dep = packages[at].deps.iter().find(|it| it.name() == dep)?;
            Some((place(packages, dep)?, feature.to_string()))
        }
    }
}

/// The package of the project that `dep` is.
fn place(packages: &[CargoPackage], dep: &Dep) -> Option<usize> {
    let dir = dep.path.as_ref()?;
    packages.iter().position(|it| it.dir == *dir)
}

/// What `on`, listed by the package `at`, turns on in it at once: a feature, or an
/// optional dependency with the features it asks for.
fn at_once(packages: &[CargoPackage], at: usize, on: &str) -> Vec<Feature> {
    let mut out: Vec<Feature> = leads(packages, at, on).into_iter().collect();
    let package = &packages[at];
    let name = match Turn::of(on) {
        Turn::Feature(_) => return out,
        Turn::Dep(name) => name,
        // It asks only for a dependency that is on.
        Turn::In {
            dep, weak: true, ..
        } => {
            let is_off = package.optional(dep).is_some() && !package.defaults_on().1.contains(dep);
            if is_off {
                out.clear();
            }
            return out;
        }
        Turn::In { dep, .. } => dep,
    };
    let Some(dep) = package.optional(name) else {
        return out;
    };
    if matches!(Turn::of(on), Turn::In { .. }) {
        out.push((at, name.to_string()));
    }
    if let Some(to) = place(packages, dep) {
        out.extend(dep.features.iter().map(|feature| (to, feature.clone())));
    }
    out
}

/// The features that need a missing crate, each with those crates.
fn blocked(packages: &[CargoPackage], bundled: &[PathBuf]) -> BTreeMap<Feature, BTreeSet<String>> {
    let mut out: BTreeMap<Feature, BTreeSet<String>> = BTreeMap::new();
    for (at, package) in packages.iter().enumerate() {
        for (feature, on) in &package.features {
            let crates: BTreeSet<String> = (on.iter())
                .filter_map(|on| match Turn::of(on) {
                    Turn::Dep(dep)
                    | Turn::In {
                        dep, weak: false, ..
                    } => package.optional(dep),
                    _ => None,
                })
                .filter(|dep| missing(dep, bundled))
                .map(|dep| dep.package.clone())
                .collect();
            if !crates.is_empty() {
                out.insert((at, feature.clone()), crates);
            }
        }
    }
    loop {
        let mut more = Vec::new();
        for (at, package) in packages.iter().enumerate() {
            for (feature, on) in &package.features {
                let own = (at, feature.clone());
                let crates: BTreeSet<String> = (on.iter())
                    .flat_map(|on| at_once(packages, at, on))
                    .filter_map(|on| out.get(&on))
                    .flatten()
                    .cloned()
                    .collect();
                if !out
                    .get(&own)
                    .is_some_and(|known| known.is_superset(&crates))
                    && !crates.is_empty()
                {
                    more.push((own, crates));
                }
            }
        }
        if more.is_empty() {
            return out;
        }
        for (feature, crates) in more {
            out.entry(feature).or_default().extend(crates);
        }
    }
}

/// What the feature `on`, listed by the package `at`, turns on, as `at` would list it.
fn under(packages: &[CargoPackage], at: usize, on: &str) -> Vec<String> {
    let Some((to, feature)) = leads(packages, at, on) else {
        return Vec::new();
    };
    let list = packages[to].features.get(&feature).into_iter().flatten();
    let Turn::In { dep, weak, .. } = Turn::of(on) else {
        return list.cloned().collect();
    };
    let mark = if weak { "?" } else { "" };
    let mut out: Vec<String> = list
        .filter_map(|on| {
            let (far, feature) = match Turn::of(on) {
                Turn::Feature(on) => return Some(format!("{dep}{mark}/{on}")),
                Turn::Dep(_) => return None,
                Turn::In { dep, feature, .. } => (dep, feature),
            };
            // Another member, if `at` has it too.
            let dir = |deps: &[Dep]| deps.iter().find(|it| it.name() == far)?.path.clone();
            let there = dir(&packages[to].deps)?;
            let own = (packages[at].deps.iter()).find(|it| it.path.as_ref() == Some(&there))?;
            Some(format!("{}/{feature}", own.name()))
        })
        .collect();
    // The dependency itself stays on.
    if !weak && packages[at].optional(dep).is_some() {
        let is_feature = packages[at].features.contains_key(dep);
        out.push(format!("{}{dep}", if is_feature { "" } else { "dep:" }));
    }
    out
}

/// The member with a dependency on the package `at` that names its `feature`.
fn asks<'a>(packages: &'a [CargoPackage], at: usize, feature: &str) -> Option<&'a str> {
    let (at, feature) = leads(packages, at, feature)?;
    let dir = &packages[at].dir;
    let names = |dep: &Dep| {
        !dep.optional && dep.path.as_ref() == Some(dir) && dep.features.contains(&feature)
    };
    let by = packages
        .iter()
        .find(|package| package.deps.iter().any(names))?;
    Some(&by.name)
}

/// Take from each `default` the features that need a missing crate. One that also turns on
/// others leaves those.
pub fn turn_off(packages: &mut [CargoPackage], bundled: &[PathBuf], findings: &mut Vec<Finding>) {
    let blocked = blocked(packages, bundled);
    for (at, package) in packages.iter_mut().enumerate() {
        // A program that cannot be built is not worth a feature that is on.
        for bin in package.bins.iter_mut().chain(&mut package.examples) {
            bin.requires
                .retain(|on| !blocked.contains_key(&(at, on.clone())));
        }
    }
    for at in 0..packages.len() {
        let default = (at, "default".to_string());
        if !blocked.contains_key(&default) {
            continue;
        }
        let package = &packages[at];
        let mut left: Vec<String> = package.features["default"].iter().rev().cloned().collect();
        let (mut kept, mut seen) = (Vec::new(), BTreeSet::new());
        while let Some(feature) = left.pop() {
            if !seen.insert(feature.clone()) {
                continue;
            }
            let own = &packages[at];
            let gone = match Turn::of(&feature) {
                Turn::Dep(dep) => own.optional(dep).filter(|dep| missing(dep, bundled)),
                _ => None,
            };
            if let Some(dep) = gone {
                // Else the feature that lists it was said to be off.
                if package.features["default"].contains(&feature) {
                    let text = format!(
                        "`default` no longer turns on `{on}`: the crate `{}` has no shiba \
                         package; once there is one, add it to `[dependencies]` as optional and \
                         `{on}` to `default` in `shiba.toml`",
                        shown(&dep.package),
                        on = shown(&feature)
                    );
                    let file = package.dir.join("Cargo.toml");
                    findings.push(Finding::new(Kind::NotConverted, &file, 0, text));
                }
                continue;
            }
            let crates: BTreeSet<&String> = (at_once(packages, at, &feature).iter())
                .filter_map(|on| blocked.get(on))
                .flatten()
                .collect();
            if crates.is_empty() {
                kept.push(feature);
                continue;
            }
            left.extend(under(packages, at, &feature).into_iter().rev());
            // Its own feature, which turned it on, is said already.
            if feature.contains('/') && !package.features["default"].contains(&feature) {
                continue;
            }
            let names: Vec<String> = crates
                .iter()
                .map(|name| format!("`{}`", shown(name)))
                .collect();
            let (these, have) = match names.len() {
                1 => ("the crate", "has"),
                _ => ("the crates", "have"),
            };
            let names = names.join(", ");
            let on = shown(&feature);
            let text = match asks(packages, at, &feature) {
                Some(by) => format!(
                    "the feature `{on}` is on, since `{}` asks for it, but {these} {names} \
                     {have} no shiba package",
                    shown(by)
                ),
                None => format!(
                    "the default feature `{on}` is off: {these} {names} {have} no shiba \
                     package; once there is one, add `{on}` to `default` in `shiba.toml` again"
                ),
            };
            let file = package.dir.join("Cargo.toml");
            findings.push(Finding::new(Kind::NotConverted, &file, 0, text));
        }
        // Cargo's command line takes no `dep:`.
        let is_plain = |on: &&String| !on.starts_with("dep:");
        packages[at].defaults = Some(kept.iter().filter(is_plain).cloned().collect());
        packages[at].features.insert("default".to_string(), kept);
    }
}

/// The text of `file` as it is so far.
pub fn read(
    source: &Path,
    file: &Path,
    files: &HashMap<PathBuf, Arc<Expanded>>,
) -> Option<Expanded> {
    if let Some(old) = files.get(file) {
        return Some(Expanded {
            text: old.text.clone(),
            lines: old.lines.clone(),
            html: old.html,
        });
    }
    let text = tree::read(source, file.strip_prefix(source).ok()?).ok()?;
    let lines = (1..=text.matches('\n').count() + 1).collect();
    Some(Expanded {
        text,
        lines,
        html: 0,
    })
}

/// The features of `package` whose lists lead to `wanted`.
fn leading(package: &CargoPackage, wanted: impl Fn(Turn<'_>) -> bool) -> Vec<&String> {
    let leads = |name: &&String| {
        let on = package.turned_on(std::slice::from_ref(*name)).0;
        let mut lists = on.iter().filter_map(|on| package.features.get(on));
        lists.any(|list| list.iter().any(|entry| wanted(Turn::of(entry))))
    };
    package.features.keys().filter(leads).collect()
}

/// Give an integration test whose `required-features` turn on a dependency that is off by
/// default a `#![cfg(..)]` of them: Cargo leaves it out then.
pub fn gate_tests(
    source: &Path,
    packages: &[CargoPackage],
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
    findings: &mut Vec<Finding>,
) {
    for package in packages {
        let (on, deps) = package.defaults_on();
        for test in &package.tests {
            let needed = package.turned_on(&test.requires).1;
            if needed.is_subset(&deps) {
                continue;
            }
            let file = source.join(&test.path);
            let mut terms = Vec::new();
            for name in &test.requires {
                let Turn::In { dep, feature, .. } = Turn::of(name) else {
                    if !on.contains(name) {
                        terms.push(format!("feature = {name:?}"));
                    }
                    continue;
                };
                if deps.contains(dep) || package.optional(dep).is_none() {
                    continue;
                }
                // No `cfg` asks about a feature of a dependency.
                let mut all = leading(
                    package,
                    |it| matches!(it, Turn::In { dep: d, feature: f, weak: false } if d == dep && f == feature),
                );
                if all.is_empty() {
                    all = leading(package, |it| match it {
                        Turn::Dep(it)
                        | Turn::In {
                            dep: it,
                            weak: false,
                            ..
                        } => it == dep,
                        _ => false,
                    });
                    findings.push(Finding::new(
                        Kind::Manifest,
                        &package.dir.join("Cargo.toml"),
                        0,
                        format!(
                            "the test `{}` needs `{}`: here it is there whenever `{}` is on",
                            shown(&test.name),
                            shown(name),
                            shown(dep)
                        ),
                    ));
                }
                let all: Vec<String> = (all.iter())
                    .map(|name| format!("feature = {name:?}"))
                    .collect();
                terms.push(match all.as_slice() {
                    [one] => one.clone(),
                    all => format!("any({})", all.join(", ")),
                });
            }
            let Some(old) = read(source, &file, files).filter(|_| !terms.is_empty()) else {
                continue;
            };
            let text = format!("#![cfg(all({}))] {}", terms.join(", "), old.text);
            files.insert(file, Arc::new(Expanded { text, ..old }));
        }
    }
}
