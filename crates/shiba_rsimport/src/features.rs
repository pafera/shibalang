//! Default features that need a crate with no shiba package are off.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::cargo::{CargoPackage, Dep};
use crate::{deps, layout, Finding, Kind};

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
    let Some((dep, feature)) = on.split_once('/') else {
        return Some((at, on.to_string()));
    };
    let dep = dep.trim_end_matches('?');
    let deps = &packages[at].deps;
    let dir = deps.iter().find(|it| it.key == dep)?.path.as_ref()?;
    let to = packages.iter().position(|it| it.dir == *dir)?;
    Some((to, feature.to_string()))
}

/// The features that need a missing crate, each with those crates.
fn blocked(packages: &[CargoPackage], bundled: &[PathBuf]) -> BTreeMap<Feature, BTreeSet<String>> {
    let mut out: BTreeMap<Feature, BTreeSet<String>> = BTreeMap::new();
    for (at, package) in packages.iter().enumerate() {
        for (feature, needs) in &package.needs {
            let crates: BTreeSet<String> = (package.deps.iter())
                .filter(|dep| needs.contains(dep.name()) && missing(dep, bundled))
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
                    .filter_map(|on| out.get(&leads(packages, at, on)?))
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
    let Some((dep, _)) = on.split_once('/') else {
        return list.cloned().collect();
    };
    list.filter_map(|on| {
        let Some((far, feature)) = on.split_once('/') else {
            return Some(format!("{dep}/{on}"));
        };
        // Another member, if `at` has it too.
        let far = far.trim_end_matches('?');
        let dir = |deps: &[Dep]| deps.iter().find(|it| it.key == far)?.path.clone();
        let there = dir(&packages[to].deps)?;
        let own = (packages[at].deps.iter()).find(|it| it.path.as_ref() == Some(&there))?;
        Some(format!("{}/{feature}", own.key))
    })
    .collect()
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
            let crates = leads(packages, at, &feature).and_then(|to| blocked.get(&to));
            let Some(crates) = crates else {
                kept.push(feature);
                continue;
            };
            left.extend(under(packages, at, &feature).into_iter().rev());
            // Its own feature, which turned it on, is said already.
            if feature.contains('/') && !package.features["default"].contains(&feature) {
                continue;
            }
            let names: Vec<String> = crates.iter().map(|name| format!("`{name}`")).collect();
            let (these, have) = match names.len() {
                1 => ("the crate", "has"),
                _ => ("the crates", "have"),
            };
            let names = names.join(", ");
            let text = match asks(packages, at, &feature) {
                Some(by) => format!(
                    "the feature `{feature}` is on, since `{by}` asks for it, but {these} {names} \
                     {have} no shiba package"
                ),
                None => format!(
                    "the default feature `{feature}` is off: {these} {names} {have} no shiba \
                     package; once there is one, add `{feature}` to `default` in `shiba.toml` again"
                ),
            };
            let file = package.dir.join("Cargo.toml");
            findings.push(Finding::new(Kind::NotConverted, &file, 0, text));
        }
        packages[at].defaults = Some(kept.clone());
        packages[at].features.insert("default".to_string(), kept);
    }
}
