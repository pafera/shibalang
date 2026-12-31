//! Random packages on disk, with fixed seeds: a lock is good for the next build.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use shiba_diag::ErrorSink;

use crate::registry::{cache_dir, publish, Registry};
use crate::solve::tests::Dice;
use crate::tests::{env_for, git_repo};
use crate::{resolve_with, sync_lockfile, Locked, Package, ResolveOptions, Source, LOCKFILE};

const REQS: [&str; 10] = [
    "1", "1", "1.1", "=1.0.0", "<1.1", ">=1", "2", "*", "~1.0", ">=1, <2",
];
const VERSIONS: [&str; 6] = ["0.1.0", "1.0.0", "1.1.0", "1.2.0", "2.0.0", "2.1.0"];

/// Apps for each set of registries.
const APPS: u64 = 25;

/// The name of a package; no registry has `p6`.
fn package(dice: &mut Dice) -> String {
    format!("p{}", dice.roll(13) / 2)
}

/// The manifest of `name`, which needs `paths` (name and directory) and some of the registries.
fn manifest(
    dice: &mut Dice,
    name: &str,
    version: &str,
    needs: usize,
    paths: &[(String, String)],
) -> String {
    let mut deps = BTreeMap::new();
    for (package, place) in paths {
        deps.insert(package.clone(), (package.clone(), place.clone()));
    }
    for _ in 0..dice.roll(needs + 1) {
        let package = package(dice);
        let two = ["", "", "", ", registry = \"two\""];
        let place = format!("version = \"{}\"{}", dice.one(&REQS), dice.one(&two));
        deps.insert(package.clone(), (package, place));
    }
    let mut text = format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n\n");
    let mut on = Vec::new();
    text.push_str("[dependencies]\n");
    for (at, (key, (package, place))) in deps.into_iter().enumerate() {
        // Another key puts it at another place among the entries.
        let key = match dice.roll(4) {
            0 => format!("{}{at}", dice.one(&["a", "z"])),
            _ => key,
        };
        let optional = dice.roll(3) == 0;
        text.push_str(&format!(
            "{key} = {{ package = \"{package}\", {place}, optional = {optional}{} }}\n",
            dice.one(&["", "", ", features = [\"f\"]"])
        ));
        match dice.roll(3) {
            0 if optional => on.push(format!("\"{key}\"")),
            1 => on.push(format!("\"{key}/f\"")),
            _ => {}
        }
    }
    let default = dice.one(&["", "\"f\""]);
    text + &format!(
        "\n[features]\nf = [{}]\ndefault = [{default}]\n",
        on.join(", ")
    )
}

fn write(root: &Path, text: &str) {
    fs::create_dir_all(root).expect("a directory");
    fs::write(root.join(crate::MANIFEST), text).expect("a manifest");
}

fn link_all(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("a directory");
    for one in fs::read_dir(from).expect("a directory") {
        let one = one.expect("an entry");
        let to = to.join(one.file_name());
        if one.file_type().expect("a kind").is_dir() {
            link_all(&one.path(), &to);
        } else {
            fs::hard_link(one.path(), to).expect("a link");
        }
    }
}

/// What the packages of a graph are, and where each is from.
fn shown(packages: &[Package]) -> Vec<String> {
    let mut out: Vec<String> = (packages.iter())
        .map(|one| {
            let package = &one.manifest.package;
            let from = match &one.source {
                Source::Registry { checksum, .. } => checksum.clone(),
                Source::Git { commit, .. } => commit.clone(),
                Source::Path | Source::Root => one.root.display().to_string(),
            };
            format!("{} {} {from} {:?}", package.name, package.version, one.off)
        })
        .collect();
    out.sort();
    out
}

fn resolved(app: &Path, locked: Locked, offline: bool) -> Result<Vec<Package>, String> {
    let mut sink = ErrorSink::new();
    let options = ResolveOptions { locked, offline };
    resolve_with(app, &mut sink, &options).ok_or_else(|| {
        let said = sink.take().into_iter().map(|one| one.message);
        said.collect::<Vec<_>>().join("; ")
    })
}

#[derive(Debug, Default)]
struct Counts {
    solved: usize,
    refused: usize,
    /// Of the solved ones.
    paths: usize,
    two: usize,
    git: usize,
    updated: usize,
    /// After a change of the manifests or of the addresses.
    changed: usize,
    /// Of these, refused because a version has other bytes now.
    other: usize,
}

/// Name, version and checksum of what is from a registry.
fn bytes(packages: &[Package]) -> BTreeMap<(String, String), String> {
    let mut out = BTreeMap::new();
    for one in packages {
        if let Source::Registry { checksum, .. } = &one.source {
            let package = &one.manifest.package;
            let key = (package.name.clone(), package.version.to_string());
            out.insert(key, checksum.clone());
        }
    }
    out
}

/// Two registries, some git packages, and the homes of a machine.
struct Machine {
    dir: tempfile::TempDir,
    git: Vec<String>,
}

impl Machine {
    fn registry(&self, name: &str) -> Registry {
        let path = self.dir.path().join(name);
        let path = path.display().to_string().replace('\\', "/");
        Registry {
            name: name.to_string(),
            index: format!("file://{path}"),
        }
    }

    fn remote(name: &str) -> Registry {
        Registry {
            name: name.to_string(),
            index: format!("https://{name}.invalid"),
        }
    }

    /// The home that reads directories, or the one that knows only servers.
    fn home(&self, is_remote: bool) -> PathBuf {
        let home = if is_remote { "far" } else { "near" };
        self.dir.path().join(home)
    }

    /// One whose registries are empty.
    fn empty() -> Machine {
        let machine = Machine {
            dir: tempfile::tempdir().expect("tempdir"),
            git: Vec::new(),
        };
        for is_remote in [false, true] {
            let mut text = String::new();
            for name in ["default", "two"] {
                let registry = if is_remote {
                    Machine::remote(name)
                } else {
                    machine.registry(name)
                };
                text.push_str(&format!(
                    "[registries.{name}]\nindex = \"{}\"\n",
                    registry.index
                ));
            }
            fs::create_dir_all(machine.home(is_remote)).expect("a home");
            fs::write(machine.home(is_remote).join("config.toml"), text).expect("a config");
        }
        machine
    }

    fn publish(&self, registry: &str, text: &str) {
        let root = self.dir.path().join("package");
        write(&root, text);
        publish(&root, &self.registry(registry)).expect("publish");
    }

    fn new(dice: &mut Dice, with_git: bool) -> Machine {
        let mut machine = Machine::empty();
        for registry in ["default", "two"] {
            for package in 0..6 {
                for version in VERSIONS {
                    if dice.roll(2) > 0 {
                        continue;
                    }
                    let name = format!("p{package}");
                    machine.publish(registry, &manifest(dice, &name, version, 1, &[]));
                }
            }
        }
        for at in 0..if with_git { 2 } else { 0 } {
            let name = format!("g{at}");
            let text = manifest(dice, &name, "0.1.0", 2, &[]);
            let url = git_repo(&machine.dir.path().join(&name), &[(crate::MANIFEST, &text)]);
            machine.git.push(url);
        }
        machine
    }

    /// Write an app and the packages near it; only some are asked for.
    fn app(&self, dice: &mut Dice, at: u64) -> PathBuf {
        let root = self.dir.path().join(format!("apps/{at}"));
        let mut near: Vec<(String, String)> = Vec::new();
        for (at, url) in self.git.iter().enumerate() {
            near.push((format!("g{at}"), format!("git = \"{url}\"")));
        }
        for at in 0..dice.roll(6) {
            let dir = format!("w{at}");
            let name = if dice.roll(2) == 0 {
                dir.clone()
            } else {
                package(dice)
            };
            let version = dice.one(&["1.0.0", "1.0.5", "1.1.5", "2.0.0"]);
            let paths: Vec<_> = near.iter().filter(|_| dice.roll(3) == 0).cloned().collect();
            write(&root.join(&dir), &manifest(dice, &name, version, 1, &paths));
            near.push((name, format!("path = \"../{dir}\"")));
        }
        let paths: Vec<_> = near.iter().filter(|_| dice.roll(2) == 0).cloned().collect();
        let app = root.join("app");
        write(&app, &manifest(dice, "app", "0.1.0", 3, &paths));
        app
    }

    /// Point the names at these registries, for the home that reads directories.
    fn point(&self, default: &str, two: &str) {
        let [default, two] = [default, two].map(|name| self.registry(name).index);
        let text = format!(
            "[registries.default]\nindex = \"{default}\"\n[registries.two]\nindex = \"{two}\"\n"
        );
        fs::write(self.home(false).join("config.toml"), text).expect("a config");
    }

    /// Change a manifest or an address: a version that the lock of `found` names keeps
    /// its bytes, or there is an error.
    fn changed(
        &self,
        dice: &mut Dice,
        app: &Path,
        found: &[Package],
        what: &str,
        counts: &mut Counts,
    ) {
        let old = bytes(found);
        let near = found
            .iter()
            .filter(|one| matches!(one.source, Source::Path | Source::Root));
        let near: Vec<&Path> = near.map(|one| one.root.as_path()).collect();
        for _ in 0..3 {
            let path = near[dice.roll(near.len())].join(crate::MANIFEST);
            let text = fs::read_to_string(&path).expect("a manifest");
            match dice.roll(5) {
                0 => self.point("two", "default"),
                1 => self.point("default", "default"),
                2 => self.point("two", "two"),
                _ => {
                    let entries: Vec<usize> = (text.lines().enumerate())
                        .filter(|(_, line)| line.contains(", version = "))
                        .map(|(at, _)| at)
                        .collect();
                    if entries.is_empty() {
                        continue;
                    }
                    let at = entries[dice.roll(entries.len())];
                    let new: Vec<String> = (text.lines().enumerate())
                        .map(|(line, held)| match held.contains(", registry = \"two\"") {
                            _ if line != at => held.to_string(),
                            true => held.replace(", registry = \"two\"", ""),
                            false => held.replace(", optional", ", registry = \"two\", optional"),
                        })
                        .collect();
                    fs::write(&path, new.join("\n")).expect("a manifest");
                }
            }
            let new = {
                let _env = env_for(&self.home(false), None);
                resolved(app, Locked::read(app), false)
            };
            counts.changed += 1;
            match new {
                Ok(new) => {
                    for (package, sum) in bytes(&new) {
                        let held = old.get(&package).unwrap_or(&sum);
                        assert_eq!(*held, sum, "{what}: {package:?}");
                    }
                }
                Err(why) => counts.other += usize::from(why.contains("from another registry")),
            }
            fs::write(&path, text).expect("a manifest");
            self.point("default", "two");
        }
    }

    /// The next builds with the lock of `found`: online, `--locked` and `--offline`.
    fn again(&self, app: &Path, found: &[Package], what: &str) {
        let same = |offline: bool| {
            let again = resolved(app, Locked::read(app), offline);
            let again = again.unwrap_or_else(|why| panic!("{what}, offline {offline}: {why}"));
            assert_eq!(shown(found), shown(&again), "{what}, offline {offline}");
            let written = sync_lockfile(app, &again, true, None);
            let none = found.len() == 1;
            assert!(written == Ok(false) || none, "{what}: {written:?}");
        };
        {
            let _env = env_for(&self.home(false), None);
            sync_lockfile(app, found, false, None).expect("a lock");
            same(false);
        }
        // As if servers had answered: the cache has what the graph has.
        let lock = app.join(LOCKFILE);
        let Ok(near) = fs::read_to_string(&lock) else {
            return;
        };
        let mut far = near.clone();
        let mut dirs = Vec::new();
        for name in ["default", "two"] {
            let (local, remote) = (self.registry(name), Machine::remote(name));
            far = far.replace(
                &format!("registry+{}\"", local.index),
                &format!("registry+{}\"", remote.index),
            );
            let _env = env_for(&self.home(true), None);
            dirs.push((local.index, cache_dir(&remote)));
        }
        for one in found {
            if let Source::Registry { url, .. } = &one.source {
                let (_, dir) = (dirs.iter().find(|(from, _)| from == url)).expect("a registry");
                let name = one.root.file_name().expect("a name");
                link_all(&one.root, &dir.join("src").join(name));
            }
        }
        fs::write(&lock, far).expect("a lock");
        let git = [self.home(false).join("git"), self.home(true).join("git")];
        let has_git = git[0].is_dir();
        if has_git {
            fs::rename(&git[0], &git[1]).expect("the git cache");
        }
        {
            let _env = env_for(&self.home(true), None);
            let again = resolved(app, Locked::read(app), true);
            let again = again.unwrap_or_else(|why| panic!("{what}, offline: {why}"));
            assert_eq!(shown(found), shown(&again), "{what}, offline");
            assert_eq!(sync_lockfile(app, &again, true, None), Ok(false), "{what}");
        }
        if has_git {
            fs::rename(&git[1], &git[0]).expect("the git cache");
        }
        for (_, dir) in dirs {
            let _ = fs::remove_dir_all(dir);
        }
        fs::write(&lock, near).expect("a lock");
    }
}

fn run(sets: std::ops::Range<u64>) -> Counts {
    let mut counts = Counts::default();
    for set in sets {
        let dice = &mut Dice(set);
        let machine = Machine::new(dice, set % 25 == 0);
        for at in 0..APPS {
            let what = format!("set {set}, app {at}");
            let app = machine.app(dice, at);
            let first = |locked: Locked| {
                let _env = env_for(&machine.home(false), None);
                resolved(&app, locked, false)
            };
            let Ok(found) = first(Locked::new()) else {
                counts.refused += 1;
                continue;
            };
            counts.solved += 1;
            let has =
                |is: &dyn Fn(&Source) -> bool| usize::from(found.iter().any(|one| is(&one.source)));
            let two = machine.registry("two").index;
            counts.paths += has(&|source| *source == Source::Path);
            counts.git += has(&|source| matches!(source, Source::Git { .. }));
            counts.two +=
                has(&|source| matches!(source, Source::Registry { url, .. } if *url == two));
            machine.again(&app, &found, &what);
            machine.changed(dice, &app, &found, &what, &mut counts);
            let one = &found[dice.roll(found.len())].manifest.package.name;
            if let Ok(found) = first(Locked::read(&app).without(Some(one))) {
                counts.updated += 1;
                machine.again(&app, &found, &format!("{what}, update {one}"));
            }
        }
    }
    counts
}

fn plain(name: &str, version: &str, deps: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n\n[dependencies]\n{deps}\n")
}

fn versions_of(packages: &[Package], name: &str) -> Vec<String> {
    (packages.iter())
        .filter(|one| one.manifest.package.name == name)
        .map(|one| one.manifest.package.version.to_string())
        .collect()
}

/// It is known before a registry is asked for a package of its name.
#[test]
fn a_path_package_deeper_down_stands_in_from_the_start() {
    for (name, optional) in [("w", false), ("w", true), ("a0", false)] {
        let machine = Machine::empty();
        machine.publish("default", &plain("a", "1.0.0", "x = \"1\""));
        machine.publish(
            "default",
            &plain("b", "1.0.0", "w = { version = \"1\", features = [\"x\"] }"),
        );
        let root = machine.dir.path();
        let needs = format!("x = {{ path = \"../x\", optional = {optional} }}");
        write(&root.join("w"), &plain(name, "1.0.0", &needs));
        write(&root.join("x"), &plain("x", "1.0.5", ""));
        let more = if optional { "b = \"1\"\n" } else { "" };
        let app = root.join("app");
        let deps = format!("a = \"1\"\n{more}{name} = {{ path = \"../w\" }}");
        write(&app, &plain("app", "0.1.0", &deps));
        let found = {
            let _env = env_for(&machine.home(false), None);
            resolved(&app, Locked::new(), false).expect("a graph")
        };
        assert_eq!(versions_of(&found, "x"), ["1.0.5"]);
        machine.again(&app, &found, name);
    }
}

/// A pin counts for the registry it is from, and for another one only if that has none.
#[test]
fn a_pin_is_of_one_registry() {
    let machine = Machine::empty();
    machine.publish("default", &plain("x", "1.0.0", ""));
    machine.publish("two", &plain("x", "2.0.0", "# another\n"));
    let needs = "x = { version = \"2\", registry = \"two\" }";
    machine.publish("default", &plain("y", "1.0.0", needs));
    let app = machine.dir.path().join("app");
    let deps = "x1 = { package = \"x\", version = \">=1\" }\ny = \"1\"";
    write(&app, &plain("app", "0.1.0", deps));
    let resolved = |locked: Locked| {
        let _env = env_for(&machine.home(false), None);
        resolved(&app, locked, false)
    };
    let found = resolved(Locked::new()).expect("a graph");
    machine.again(&app, &found, "two registries");
    // The manifest names the other registry now, which lacks the version.
    let deps = "x = { version = \">=1\", registry = \"two\" }";
    write(&app, &plain("app", "0.1.0", deps));
    let text = fs::read_to_string(app.join(LOCKFILE)).expect("a lock");
    let at = text
        .find("[[package]]\nname = \"x\"\nversion = \"2")
        .expect("x 2.0.0");
    fs::write(app.join(LOCKFILE), &text[..at]).expect("a lock");
    let why = resolved(Locked::read(&app)).expect_err("not there");
    assert!(
        why.contains("`x 1.0.0`") && why.contains("`shibac update x`"),
        "{why}"
    );
    // It has the version, but not the same package.
    machine.publish("two", &plain("x", "1.0.0", "# another\n"));
    let why = resolved(Locked::read(&app)).expect_err("another");
    assert!(
        why.contains("another registry") && why.contains("`shibac update x`"),
        "{why}"
    );
    let found = resolved(Locked::read(&app).without(Some("x"))).expect("a graph");
    assert_eq!(versions_of(&found, "x"), ["2.0.0"]);
}

/// Also when the lock has another version from the registry that is asked now.
#[test]
fn a_locked_version_keeps_its_bytes() {
    let machine = Machine::empty();
    for version in ["1.0.0", "2.0.0"] {
        machine.publish("default", &plain("x", version, ""));
    }
    machine.publish("two", &plain("x", "2.0.0", "# another\n"));
    let app = machine.dir.path().join("app");
    let deps = "x1 = { package = \"x\", version = \"1\" }\nx2 = { package = \"x\", version = \"2\", registry = \"two\" }";
    let text = plain("app", "0.1.0", deps);
    write(&app, &text);
    let resolved = |locked: Locked| {
        let _env = env_for(&machine.home(false), None);
        resolved(&app, locked, false)
    };
    let found = resolved(Locked::new()).expect("a graph");
    machine.again(&app, &found, "two registries");
    let refused = || {
        for locked in [
            Locked::read(&app),
            Locked::read(&app).without(Some("other")),
        ] {
            let why = resolved(locked).expect_err("other bytes");
            assert!(
                why.contains("`x 2.0.0`") && why.contains("`shibac update x`"),
                "{why}"
            );
        }
        let new = resolved(Locked::read(&app).without(Some("x"))).expect("a graph");
        assert_eq!(versions_of(&new, "x").len(), 2);
    };
    machine.point("default", "default");
    refused();
    machine.point("default", "two");
    write(&app, &text.replace(", registry = \"two\"", ""));
    refused();
}

/// The registry's package does not replace a `path` package behind an entry that is off
/// and that cannot be read.
#[test]
fn a_path_package_that_is_gone_is_an_error_when_it_is_needed() {
    let machine = Machine::empty();
    machine.publish("default", &plain("x", "1.0.0", ""));
    machine.publish("default", &plain("a", "1.0.0", "x = \"1\""));
    let root = machine.dir.path();
    let needs = "x = { path = \"../x\", optional = true }";
    write(&root.join("w"), &plain("w", "1.0.0", needs));
    write(&root.join("x"), &plain("x", "1.0.5", ""));
    let app = root.join("app");
    let write_app = |more: &str| {
        let deps = format!("w = {{ path = \"../w\" }}\n{more}");
        write(&app, &plain("app", "0.1.0", &deps));
    };
    write_app("a = \"1\"");
    let said = |locked: Locked| {
        let _env = env_for(&machine.home(false), None);
        let mut sink = ErrorSink::new();
        let options = ResolveOptions {
            locked,
            offline: false,
        };
        let found = resolve_with(&app, &mut sink, &options);
        let codes = sink
            .take()
            .into_iter()
            .map(|one| one.code.as_str().to_string());
        found
            .map(|found| versions_of(&found, "x"))
            .ok_or(codes.collect::<Vec<_>>())
    };
    let found = {
        let _env = env_for(&machine.home(false), None);
        resolved(&app, Locked::new(), false).expect("a graph")
    };
    assert_eq!(versions_of(&found, "x"), ["1.0.5"]);
    machine.again(&app, &found, "with x");
    let error = |code: &str| Err(vec![code.to_string()]);
    write(&root.join("x"), "[package\n");
    assert_eq!(said(Locked::new()), error("E1001"));
    fs::remove_dir_all(root.join("x")).expect("remove");
    assert_eq!(said(Locked::new()), error("E1001"));
    assert_eq!(said(Locked::read(&app)), error("E1001"));
    // Nothing asks for it any more, but the lock has it.
    write_app("");
    assert_eq!(said(Locked::read(&app)), error("E1001"));
    assert_eq!(said(Locked::read(&app).without(Some("x"))), Ok(Vec::new()));
}

/// Offline, an older version does not stand in for one whose dependency is not cached.
#[test]
fn what_the_cache_lacks_is_named_without_a_lock() {
    let machine = Machine::empty();
    machine.publish("default", &plain("k", "1.0.0", ""));
    machine.publish("default", &plain("k", "1.1.0", "n = \"1.1\""));
    machine.publish("default", &plain("n", "1.0.0", ""));
    machine.publish("default", &plain("n", "1.1.0", ""));
    let app = machine.dir.path().join("app");
    let cache = |is_remote: bool, registry: &Registry| {
        let _env = env_for(&machine.home(is_remote), None);
        cache_dir(registry).join("src")
    };
    let far = cache(true, &Machine::remote("default"));
    for deps in ["k = \"1\"", "k = \"=1.0.0\"\nn = \"=1.0.0\""] {
        write(&app, &plain("app", "0.1.0", deps));
        let _env = env_for(&machine.home(false), None);
        resolved(&app, Locked::new(), false).expect("a graph");
    }
    link_all(&cache(false, &machine.registry("default")), &far);
    write(&app, &plain("app", "0.1.0", "k = \"1\""));
    let _env = env_for(&machine.home(true), None);
    let found = resolved(&app, Locked::new(), true).expect("a graph");
    assert_eq!(versions_of(&found, "k"), ["1.1.0"]);
    fs::remove_dir_all(far.join("n-1.1.0")).expect("remove");
    let why = resolved(&app, Locked::new(), true).expect_err("not cached");
    assert!(
        why.contains("`n`") && why.contains("is in the cache"),
        "{why}"
    );
}

/// The next build has the same graph, also with `--locked` and `--offline`.
#[test]
fn the_next_build_has_the_same_graph() {
    let counts = run(0..5);
    assert!(counts.solved > 30 && counts.refused > 10, "{counts:?}");
    assert!(counts.paths > 10 && counts.two > 5, "{counts:?}");
    assert!(counts.other > 0, "{counts:?}");
}

/// `SHIBA_SETS=4000 cargo test --release -p shiba_pkg -- --ignored many_next_builds`
#[test]
#[ignore = "takes minutes"]
fn many_next_builds_have_the_same_graph() {
    let read =
        |name: &str, or: u64| std::env::var(name).map_or(or, |text| text.parse().expect(name));
    let from = read("SHIBA_FROM", 0);
    println!("{:?}", run(from..from + read("SHIBA_SETS", 400)));
}

/// A lock that cannot be read may pin a version, so none is chosen anew.
#[test]
fn a_lock_that_cannot_be_read_does_not_move_a_version() {
    let machine = Machine::empty();
    machine.publish("default", &plain("x", "1.0.0", ""));
    let app = machine.dir.path().join("app");
    write(&app, &plain("app", "0.1.0", "x = \"1\""));
    let _env = env_for(&machine.home(false), None);
    let found = resolved(&app, Locked::new(), false).expect("a graph");
    crate::sync_lockfile(&app, &found, false, None).expect("a lock");
    let good = fs::read_to_string(app.join(crate::LOCKFILE)).expect("a lock");
    machine.publish("default", &plain("x", "1.1.0", ""));
    for bad in [
        format!("<<<<<<< ours\n{good}"),
        good.replace("\"1.0.0\"", "\"one\""),
    ] {
        fs::write(app.join(crate::LOCKFILE), bad).expect("a lock");
        for locked in [Locked::read(&app), Locked::read(&app).without(Some("y"))] {
            assert!(resolved(&app, locked, false).is_err());
        }
        let all = Locked::read(&app).without(None);
        let new = resolved(&app, all, false).expect("an update");
        assert_eq!(versions_of(&new, "x"), ["1.1.0"]);
    }
}
