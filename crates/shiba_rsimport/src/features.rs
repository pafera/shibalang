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
        && dep.path.is_none()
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
            if let Some(on) = package.features.get(&feature) {
                left.extend(on.iter().rev().cloned());
            }
            // Its own feature, which turned it on, is said already.
            if feature.contains('/') && !package.features["default"].contains(&feature) {
                continue;
            }
            let names: Vec<String> = crates.iter().map(|name| format!("`{name}`")).collect();
            let (these, have) = match names.len() {
                1 => ("the crate", "has"),
                _ => ("the crates", "have"),
            };
            let text = format!(
                "the default feature `{feature}` is off: {these} {} {have} no shiba package; \
                 once there is one, add `{feature}` to `default` in `shiba.toml` again",
                names.join(", ")
            );
            let file = package.dir.join("Cargo.toml");
            findings.push(Finding::new(Kind::NotConverted, &file, 0, text));
        }
        packages[at].features.insert("default".to_string(), kept);
    }
}
