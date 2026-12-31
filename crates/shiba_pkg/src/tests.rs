//! Manifest, resolution, lockfile and plan tests.

use std::path::{Path, PathBuf};

use shiba_diag::ErrorSink;
use shiba_span::FileId;

use crate::UnitKind;
use crate::{checksum, resolve, BuildPlan, Lockfile, Manifest, Package, Profile, ProfileName};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/pkg")
        .join(name)
}

/// The codes a sink reported, in order.
fn codes(sink: &ErrorSink) -> Vec<String> {
    sink.diagnostics()
        .iter()
        .map(|diag| diag.code.as_str().to_string())
        .collect()
}

/// Resolve a fixture directory.
fn resolved(name: &str) -> (Option<Vec<Package>>, Vec<String>) {
    let mut sink = ErrorSink::new();
    let packages = resolve(&fixture(name), &mut sink);
    (packages, codes(&sink))
}

/// Parse one manifest text.
fn parsed(text: &str) -> (Option<Manifest>, Vec<String>) {
    let (manifest, sink) = Manifest::parse(text, FileId(0));
    (manifest, codes(&sink))
}

const HEADER: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";

#[test]
fn a_diamond_resolves_each_package_once() {
    let (packages, codes) = resolved("diamond");
    assert!(codes.is_empty(), "{codes:#?}");
    let packages = packages.expect("a graph");
    let names: Vec<&str> = packages
        .iter()
        .map(|package| package.manifest.package.name.as_str())
        .collect();
    assert_eq!(names.len(), 4, "{names:#?}");
    assert_eq!(names[0], "base", "dependencies come first: {names:#?}");
    assert_eq!(names[3], "app", "the root comes last: {names:#?}");
    let app = packages.last().expect("the root");
    assert_eq!(app.deps.len(), 2, "{:#?}", app.deps);
}

#[test]
fn a_cycle_is_reported() {
    let (packages, codes) = resolved("cycle");
    assert!(packages.is_none(), "a cycle resolves to nothing");
    assert_eq!(codes, ["E1006"]);
}

#[test]
fn two_packages_with_one_name_is_reported() {
    let (packages, codes) = resolved("dup");
    assert!(packages.is_none());
    assert_eq!(codes, ["E1007"]);
}

#[test]
fn a_lockfile_round_trips() {
    let (packages, _) = resolved("diamond");
    let packages = packages.expect("a graph");
    let lockfile = Lockfile::build(&packages, &fixture("diamond"));
    assert_eq!(lockfile.packages.len(), 4);
    let text = lockfile.to_toml();
    let back = Lockfile::parse(&text).unwrap_or_else(|why| panic!("{why}\n{text}"));
    assert_eq!(lockfile, back);
    let names: Vec<&str> = lockfile
        .packages
        .iter()
        .map(|package| package.name.as_str())
        .collect();
    assert_eq!(names, ["app", "base", "left", "right"], "sorted by name");
}

#[test]
fn the_plan_puts_dependencies_first() {
    let (packages, _) = resolved("diamond");
    let packages = packages.expect("a graph");
    let profile = Profile::of(ProfileName::Debug, &packages);
    let plan = BuildPlan::new(&packages, profile);
    assert!(!plan.units.is_empty());
    for (index, unit) in plan.units.iter().enumerate() {
        for dep in &unit.deps {
            assert!(*dep < index, "{:?} depends on {dep}", unit.kind);
        }
    }
}

#[test]
fn the_plan_names_every_target() {
    let (packages, _) = resolved("diamond");
    let packages = packages.expect("a graph");
    let profile = Profile::of(ProfileName::Debug, &packages);
    let plan = BuildPlan::new(&packages, profile);
    let app: Vec<&UnitKind> = plan
        .units
        .iter()
        .filter(|unit| unit.package == "app")
        .map(|unit| &unit.kind)
        .collect();
    assert_eq!(
        app,
        [
            &UnitKind::Lib,
            &UnitKind::Bin("app".to_string()),
            &UnitKind::Test("lib".to_string()),
            &UnitKind::Test("app".to_string()),
        ]
    );
}

#[test]
fn a_release_profile_takes_the_manifest_override() {
    let (packages, _) = resolved("diamond");
    let packages = packages.expect("a graph");
    assert_eq!(Profile::of(ProfileName::Release, &packages).opt, 2);
    assert_eq!(Profile::of(ProfileName::Debug, &packages).opt, 0);
}

#[test]
fn a_checksum_follows_the_sources() {
    let base = checksum(&fixture("diamond/base"));
    let left = checksum(&fixture("diamond/left"));
    assert!(base.starts_with("sha256:"), "{base}");
    assert_eq!(base.len(), "sha256:".len() + 64);
    assert_ne!(base, left);
}

#[test]
fn an_invalid_name_is_reported() {
    let text = "[package]\nname = \"App\"\nversion = \"0.1.0\"\n";
    let (manifest, codes) = parsed(text);
    assert!(manifest.is_none());
    assert_eq!(codes, ["E1004"]);
}

#[test]
fn a_dependency_name_that_is_not_a_package_name_is_reported() {
    let text = format!("{HEADER}\n[dependencies]\n\"../x\" = \"1\"\n");
    let (manifest, codes) = parsed(&text);
    assert!(manifest.is_none());
    assert_eq!(codes, ["E1004"]);
}

#[test]
fn an_invalid_version_is_reported() {
    let text = "[package]\nname = \"app\"\nversion = \"one\"\n";
    let (manifest, codes) = parsed(text);
    assert!(manifest.is_none());
    assert_eq!(codes, ["E1005"]);
}

#[test]
fn a_registry_dependency_is_a_version_requirement() {
    let text = format!("{HEADER}\n[dependencies]\nleft = \"1.2\"\n");
    let (manifest, codes) = parsed(&text);
    let manifest = manifest.expect("a registry dependency");
    assert!(codes.is_empty(), "{codes:?}");
    match &manifest.dependencies[0].spec {
        crate::DepSpec::Registry {
            version,
            registry,
            features,
        } => {
            assert_eq!(version.to_string(), "^1.2");
            assert!(registry.is_none() && features.is_empty());
        }
        other => panic!("{other:?}"),
    }
    // A table names the registry, and an invalid requirement is refused.
    let text = format!(
        "{HEADER}\n[dependencies]\nleft = {{ version = \"1\", registry = \"local\", features = [\"x\"] }}\n"
    );
    let (manifest, codes) = parsed(&text);
    let manifest = manifest.expect("a registry dependency");
    assert!(codes.is_empty(), "{codes:?}");
    match &manifest.dependencies[0].spec {
        crate::DepSpec::Registry {
            registry, features, ..
        } => {
            assert_eq!(registry.as_deref(), Some("local"));
            assert_eq!(features, &["x"]);
        }
        other => panic!("{other:?}"),
    }
    let text = format!("{HEADER}\n[dependencies]\nleft = \"one\"\n");
    let (manifest, codes) = parsed(&text);
    assert!(manifest.is_none());
    assert_eq!(codes, ["E1005"]);
}

#[test]
fn a_git_dependency_is_accepted() {
    let text = format!(
        "{HEADER}\n[dependencies]\nleft = {{ git = \"https://example.invalid/left\", tag = \"v1\" }}\n"
    );
    let (manifest, codes) = parsed(&text);
    let manifest = manifest.expect("a git dependency");
    assert!(codes.is_empty(), "{codes:?}");
    match &manifest.dependencies[0].spec {
        crate::DepSpec::Git {
            url,
            tag,
            rev,
            branch,
            ..
        } => {
            assert_eq!(url, "https://example.invalid/left");
            assert_eq!(tag.as_deref(), Some("v1"));
            assert!(rev.is_none() && branch.is_none());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_git_dependency_names_one_revision() {
    let text = format!(
        "{HEADER}\n[dependencies]\nleft = {{ git = \"https://example.invalid/left\", rev = \"abc\", branch = \"main\" }}\n"
    );
    let (manifest, codes) = parsed(&text);
    assert!(manifest.is_none());
    assert_eq!(codes, ["E1002"]);
}

#[test]
fn a_git_dependency_is_fetched_and_locked() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let repo = dir.path().join("left");
    std::fs::create_dir_all(repo.join("src")).expect("src");
    std::fs::write(repo.join("shiba.toml"), LEFT).expect("manifest");
    std::fs::write(
        repo.join("src/lib.shiba"),
        "pub fn twice(n: i64) -> i64 {\n    return n * 2\n}\n",
    )
    .expect("lib");
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["add", "."]);
    git(
        &repo,
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Test",
            "commit",
            "--quiet",
            "-m",
            "first",
        ],
    );
    let url = file_url(&repo);
    let app = dir.path().join("app");
    std::fs::create_dir_all(app.join("src")).expect("app src");
    std::fs::write(
        app.join("shiba.toml"),
        format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = {{ git = \"{url}\" }}\n"
        ),
    )
    .expect("app manifest");
    std::fs::write(app.join("src/main.shiba"), "fn main() {\n    return\n}\n").expect("main");
    let mut sink = ErrorSink::new();
    let packages = resolve(&app, &mut sink).expect("a graph");
    assert!(codes(&sink).is_empty(), "{:?}", codes(&sink));
    let left = packages
        .iter()
        .find(|package| package.manifest.package.name == "left")
        .expect("left");
    match &left.source {
        crate::Source::Git { url: found, commit } => {
            assert_eq!(found, &url);
            assert_eq!(commit.len(), 40, "{commit}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(crate::sync_lockfile(&app, &packages, false, None), Ok(true));
    let text = std::fs::read_to_string(app.join(crate::LOCKFILE)).expect("lockfile");
    assert!(text.contains(&format!("git+{url}?head#")), "{text}");
}

/// Two tags of one repository are two packages, and another tag is another one.
#[test]
fn a_git_tag_is_what_the_manifest_says() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let repo = dir.path().join("lib");
    let manifest = |version: &str| format!("[package]\nname = \"lib\"\nversion = \"{version}\"\n");
    let url = git_repo(
        &repo,
        &[
            ("shiba.toml", &manifest("1.0.0")),
            ("src/lib.shiba", LEFT_LIB),
        ],
    );
    git(&repo, &["tag", "v1"]);
    std::fs::write(repo.join("shiba.toml"), manifest("2.0.0")).expect("manifest");
    let name = ["-c", "user.email=test@example.com", "-c", "user.name=Test"];
    let commit = ["commit", "--quiet", "-a", "-m", "second"];
    git(&repo, &[&name[..], &commit[..]].concat());
    git(&repo, &["tag", "v2"]);
    let app = dir.path().join("app");
    std::fs::create_dir_all(app.join("src")).expect("app src");
    let versions = |deps: &[(&str, &str)]| {
        let mut text =
            String::from("[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n");
        for (key, tag) in deps {
            text.push_str(&format!(
                "{key} = {{ git = \"{url}\", tag = \"{tag}\", package = \"lib\" }}\n"
            ));
        }
        std::fs::write(app.join("shiba.toml"), text).expect("app manifest");
        let options = crate::ResolveOptions {
            locked: crate::Locked::read(&app),
            offline: false,
        };
        let mut sink = ErrorSink::new();
        let packages = crate::resolve_with(&app, &mut sink, &options);
        let packages = packages.unwrap_or_else(|| panic!("{:?}", sink.diagnostics()));
        crate::sync_lockfile(&app, &packages, false, None).expect("a lock");
        let app = packages.last().expect("the app");
        let deps = app.deps.iter();
        deps.map(|&dep| packages[dep].manifest.package.version.to_string())
            .collect::<Vec<_>>()
    };
    for _ in 0..2 {
        assert_eq!(
            versions(&[("one", "v1"), ("two", "v2")]),
            ["1.0.0", "2.0.0"]
        );
    }
    for (tag, version) in [("v1", "1.0.0"), ("v2", "2.0.0"), ("v1", "1.0.0")] {
        assert_eq!(versions(&[("one", tag)]), [version]);
    }
}

/// The `file://` url of the local repository at `path`: `file:///C:/x/repo`
/// on Windows, where a bare `file://C:\x\repo` is no url git can open.
fn file_url(path: &Path) -> String {
    let text = path.display().to_string().replace('\\', "/");
    if text.starts_with('/') {
        format!("file://{text}")
    } else {
        format!("file:///{text}")
    }
}

/// Run `git -C dir <args>`, panicking when git refuses.
pub(crate) fn git(dir: &Path, args: &[&str]) {
    let dir_text = dir.display().to_string();
    let mut all = vec!["-C", dir_text.as_str()];
    all.extend_from_slice(args);
    let output = std::process::Command::new("git")
        .args(&all)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A bare db is never found by discovery, so `safe.bareRepository=explicit`
/// (a hardened git shim sets it) must not break a git dependency.
#[test]
fn a_git_fetch_works_under_safe_bare_repository_explicit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let url = git_repo(&dir.path().join("origin"), &[("shiba.toml", "x\n")]);
    let select = crate::git::Selector::Head;
    let pin = [
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "safe.bareRepository"),
        ("GIT_CONFIG_VALUE_0", "explicit"),
    ];
    let saved: Vec<_> = pin.iter().map(|(k, _)| std::env::var_os(k)).collect();
    // SAFETY: the ENV lock is held and nextest runs one test per process.
    for (key, value) in pin {
        unsafe { std::env::set_var(key, value) };
    }
    let first = crate::git::fetch(&url, select, None, true, false);
    let again = crate::git::fetch(&url, select, None, true, false);
    for ((key, _), old) in pin.iter().zip(saved) {
        // SAFETY: as above.
        unsafe {
            match old {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
    first.expect("clone under the pin");
    again.expect("refetch under the pin");
}

/// A db that is no repository, inside a checkout, must not resolve to the
/// checkout above it (git would discover the parent), nor to `GIT_DIR`.
#[test]
fn a_bare_call_on_a_broken_db_does_not_climb_into_a_checkout() {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "--quiet"]);
    let db = dir.path().join("db");
    std::fs::create_dir_all(&db).expect("mkdir");
    let broken = super::git::bare_for_test(&db, &["rev-parse", "--git-dir"]);
    assert!(broken.is_err(), "resolved a repository: {broken:?}");
    let missing = super::git::bare_for_test(&dir.path().join("none"), &["rev-parse", "--git-dir"]);
    assert!(missing.is_err(), "resolved a repository: {missing:?}");
}

#[test]
fn an_unknown_key_is_reported() {
    let text = format!("{HEADER}\n[package.metadata]\nnote = 1\n");
    let (manifest, codes) = parsed(&text);
    assert!(manifest.is_none());
    assert_eq!(codes, ["E1003"]);
}

/// An unknown profile and a misspelt key name the valid one; `dev` is `debug`.
/// `[dev-dependencies]` is Cargo's spelling and the one SPEC 07
/// documents; `dev_dependencies` stays an alias.
#[test]
fn dev_dependencies_takes_cargos_spelling() {
    for key in ["dev-dependencies", "dev_dependencies"] {
        let text = format!("{HEADER}\n[{key}]\nproptest = {{ path = \"proptest\" }}\n");
        let (manifest, codes) = parsed(&text);
        assert!(codes.is_empty(), "{key}: {codes:?}");
        assert_eq!(manifest.expect("a manifest").dependencies.len(), 1, "{key}");
    }
}

#[test]
fn an_unknown_profile_or_key_names_the_nearest_valid_one() {
    let messages = |text: &str| {
        let (_, mut sink) = Manifest::parse(text, FileId(0));
        sink.take()
            .into_iter()
            .map(|diag| diag.message)
            .collect::<Vec<_>>()
    };
    let dev = messages(&format!("{HEADER}\n[profile.dev]\nopt = 1\n"));
    assert!(dev.is_empty(), "{dev:?}");
    let bench = messages(&format!("{HEADER}\n[profile.bench]\nopt = 1\n"));
    assert!(
        bench
            .iter()
            .any(|m| m.contains("unknown profile `bench`") && m.contains("`release`")),
        "{bench:?}"
    );
    let level = messages(&format!("{HEADER}\n[profile.debug]\nopt-level = 1\n"));
    assert!(
        level.iter().any(|m| m.contains("did you mean `opt`")),
        "{level:?}"
    );
    let panic = messages(&format!(
        "{HEADER}\n[profile.release]\npanic = \"unwind\"\n"
    ));
    assert!(panic.is_empty(), "{panic:?}");
}

#[test]
fn a_dependency_names_the_features_it_wants() {
    let text = format!(
        "{HEADER}\n[dependencies]\nleft = {{ path = \"left\", features = [\"std\"] }}\n\
         right = {{ path = \"right\", default-features = false }}\n"
    );
    let (manifest, codes) = parsed(&text);
    let manifest = manifest.expect("a manifest");
    assert!(codes.is_empty(), "{codes:?}");
    let found: Vec<(&[String], bool)> = (manifest.dependencies.iter())
        .map(|dep| (dep.features(), dep.default_features))
        .collect();
    assert_eq!(found, [(&["std".to_string()][..], true), (&[][..], false)]);
}

#[test]
fn an_invalid_profile_is_reported() {
    let text = format!("{HEADER}\n[profile.release]\npanic = \"catch\"\n");
    let (manifest, codes) = parsed(&text);
    assert!(manifest.is_none());
    assert_eq!(codes, ["E1008"]);
    let text = format!("{HEADER}\n[profile.release]\nopt = 4\n");
    let (manifest, codes) = parsed(&text);
    assert!(manifest.is_none());
    assert_eq!(codes, ["E1008"]);
}

#[test]
fn a_profile_names_its_backend_and_lto() {
    let text =
        format!("{HEADER}\n[profile.release]\nopt = 3\nbackend = \"llvm\"\nlto = \"thin\"\n");
    let (manifest, codes) = parsed(&text);
    assert!(codes.is_empty(), "{codes:?}");
    let profile = &manifest.expect("a manifest").profiles[0];
    assert_eq!(profile.name, "release");
    assert_eq!(profile.backend.as_deref(), Some("llvm"));
    assert_eq!(profile.lto.as_deref(), Some("thin"));
}

#[test]
fn a_dev_profile_is_debug_and_an_unknown_one_is_an_error() {
    let text = format!("{HEADER}\n[profile.dev]\npanic = \"unwind\"\n");
    let (manifest, codes) = parsed(&text);
    assert!(codes.is_empty(), "{codes:?}");
    let profile = &manifest.expect("a manifest").profiles[0];
    assert_eq!(profile.name, "debug");
    assert_eq!(profile.panic.as_deref(), Some("unwind"));
    let text = format!("{HEADER}\n[profile.bench]\nopt = 3\n");
    let (_, codes) = parsed(&text);
    assert_eq!(codes, vec!["E1003"]);
    let text = format!("{HEADER}\n[profile.dev]\nopt = 1\n[profile.debug]\nopt = 2\n");
    let (_, codes) = parsed(&text);
    assert_eq!(codes, vec!["E1008"]);
}

#[test]
fn a_profile_can_name_a_target_cpu() {
    let text = format!("{HEADER}\n[profile.release]\ntarget-cpu = \"x86-64-v3\"\n");
    let (manifest, codes) = parsed(&text);
    assert!(codes.is_empty(), "{codes:?}");
    let profile = &manifest.expect("a manifest").profiles[0];
    assert_eq!(profile.target_cpu.as_deref(), Some("x86-64-v3"));
    let text = format!("{HEADER}\n[profile.release]\nopt = 2\n");
    let (manifest, _) = parsed(&text);
    assert_eq!(manifest.expect("a manifest").profiles[0].target_cpu, None);
}

#[test]
fn a_profile_can_turn_overflow_checks_off() {
    let text = format!("{HEADER}\n[profile.release]\noverflow-checks = false\n");
    let (manifest, codes) = parsed(&text);
    assert!(codes.is_empty(), "{codes:?}");
    let profile = &manifest.expect("a manifest").profiles[0];
    assert_eq!(profile.overflow_checks, Some(false));
    let text = format!("{HEADER}\n[profile.release]\noverflow-checks = true\n");
    let (manifest, _) = parsed(&text);
    assert_eq!(
        manifest.expect("a manifest").profiles[0].overflow_checks,
        Some(true)
    );
    // Absent means on, which is the language default (SPEC §5.2).
    let text = format!("{HEADER}\n[profile.release]\nopt = 2\n");
    let (manifest, _) = parsed(&text);
    assert_eq!(
        manifest.expect("a manifest").profiles[0].overflow_checks,
        None
    );
}

#[test]
fn an_overflow_checks_value_that_is_not_a_bool_is_reported() {
    // A wrong TOML *type* fails deserialization, which is E1001; a wrong
    // *value* of the right type is E1008 (`an_unknown_backend_or_lto_is_reported`).
    let text = format!("{HEADER}\n[profile.release]\noverflow-checks = \"no\"\n");
    let (manifest, codes) = parsed(&text);
    assert!(manifest.is_none());
    assert_eq!(codes, ["E1001"]);
}

#[test]
fn an_unknown_backend_or_lto_is_reported() {
    let text = format!("{HEADER}\n[profile.release]\nbackend = \"gcc\"\n");
    let (manifest, codes) = parsed(&text);
    assert!(manifest.is_none());
    assert_eq!(codes, ["E1008"]);
    let text = format!("{HEADER}\n[profile.release]\nlto = \"fatty\"\n");
    let (manifest, codes) = parsed(&text);
    assert!(manifest.is_none());
    assert_eq!(codes, ["E1008"]);
}

#[test]
fn a_manifest_without_a_package_table_is_reported() {
    let (manifest, codes) = parsed("[dependencies]\nleft = { path = \"left\" }\n");
    assert!(manifest.is_none());
    assert_eq!(codes, ["E1001"]);
}

/// A temp package graph: `files` are `(path, text)` pairs.
fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (path, text) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }
    dir
}

const APP_WITH_DEP: &str =
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = { path = \"left\" }\n";
const LEFT: &str = "[package]\nname = \"left\"\nversion = \"0.1.0\"\n";

#[test]
fn a_dependency_key_must_be_the_package_name() {
    let dir = tree(&[
        ("shiba.toml", &APP_WITH_DEP.replace("left =", "other =")),
        ("left/shiba.toml", LEFT),
    ]);
    let mut sink = ErrorSink::new();
    assert!(resolve(dir.path(), &mut sink).is_none());
    assert_eq!(codes(&sink), ["E1011"]);
}

#[test]
fn a_dependency_called_std_is_reported() {
    let dir = tree(&[
        ("shiba.toml", &APP_WITH_DEP.replace("left =", "std =")),
        ("left/shiba.toml", LEFT),
    ]);
    let mut sink = ErrorSink::new();
    assert!(resolve(dir.path(), &mut sink).is_none());
    assert_eq!(codes(&sink), ["E1012"]);
}

/// A dependency cannot take `pkg` or a `std` module's name.
#[test]
fn a_dependency_named_like_a_path_root_is_reported() {
    for name in ["pkg", "json", "collections", "sync"] {
        let text = format!("{HEADER}\n[dependencies]\n{name} = {{ path = \"x\" }}\n");
        let (manifest, codes) = parsed(&text);
        assert!(manifest.is_none(), "{name}");
        assert_eq!(codes, ["E1012"], "{name}");
    }
}

/// `STD_MODULES` lists every top-level module of `std`.
#[test]
fn std_modules_match_std() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std/src");
    let mut found: Vec<String> = std::fs::read_dir(src)
        .expect("std/src")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.is_dir() || path.extension().is_some_and(|ext| ext == "shiba"))
        .filter_map(|path| Some(path.file_stem()?.to_str()?.to_string()))
        .filter(|stem| stem != "lib")
        .collect();
    found.sort();
    // `io.shiba` beside `io/tty.shiba` is one module, not two: a module
    // may have a file and a directory of children at once.
    found.dedup();
    assert_eq!(found, crate::manifest::STD_MODULES);
}

#[test]
fn manifest_diagnostics_carry_the_path_and_line() {
    let dir = tree(&[(
        "shiba.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = \"one\"\n",
    )]);
    let mut sink = ErrorSink::new();
    let mut sources = shiba_span::SourceMap::new();
    assert!(crate::resolve_in(
        dir.path(),
        &mut sink,
        &mut sources,
        &crate::ResolveOptions::default()
    )
    .is_none());
    let span = sink.diagnostics()[0].spans[0].0;
    assert!(sources.path_str(span.file).ends_with("shiba.toml"));
    assert_eq!(sources.lookup(span).line, 6);
}

#[test]
fn the_lockfile_is_written_then_honoured() {
    let dir = tree(&[("shiba.toml", APP_WITH_DEP), ("left/shiba.toml", LEFT)]);
    let mut sink = ErrorSink::new();
    let packages = resolve(dir.path(), &mut sink).expect("a graph");
    let lock = dir.path().join(crate::LOCKFILE);
    let err = crate::sync_lockfile(dir.path(), &packages, true, None).expect_err("no lockfile yet");
    assert!(err.contains("--locked"), "{err}");
    assert!(!lock.exists());
    assert_eq!(
        crate::sync_lockfile(dir.path(), &packages, false, None),
        Ok(true)
    );
    let text = std::fs::read_to_string(&lock).expect("lockfile");
    assert!(text.contains("name = \"left\""), "{text}");
    assert!(!text.contains("name = \"app\""), "{text}");
    assert_eq!(
        crate::sync_lockfile(dir.path(), &packages, true, None),
        Ok(false)
    );
    std::fs::create_dir_all(dir.path().join("left/src")).expect("mkdir");
    std::fs::write(dir.path().join("left/src/lib.shiba"), "pub fn a() {}\n").expect("write");
    assert!(crate::sync_lockfile(dir.path(), &packages, true, None).is_err());
}

#[test]
fn a_graph_without_dependencies_writes_no_lockfile() {
    let dir = tree(&[(
        "shiba.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )]);
    let mut sink = ErrorSink::new();
    let packages = resolve(dir.path(), &mut sink).expect("a graph");
    assert_eq!(
        crate::sync_lockfile(dir.path(), &packages, true, None),
        Ok(false)
    );
    assert!(!dir.path().join(crate::LOCKFILE).exists());
}

/// Make every file under `dir` look an hour old, so the stamp cache
/// may trust it (a file written within `RACY` of now never is).
fn age(dir: &Path) {
    let mut todo = vec![dir.to_path_buf()];
    while let Some(next) = todo.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&next) else {
            continue;
        };
        if meta.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&next) {
                todo.extend(entries.flatten().map(|entry| entry.path()));
            }
            continue;
        }
        let file = std::fs::File::options().write(true).open(&next);
        if let Ok(file) = file {
            let _ = file
                .set_modified(std::time::SystemTime::now() - std::time::Duration::from_hours(1));
        }
    }
    // The ctime ages only by itself.
    std::thread::sleep(std::time::Duration::from_millis(2100));
}

/// A checksum taken through the cache is the one the tree gives.
#[test]
fn a_cached_checksum_equals_the_hashed_one() {
    let dir = tree(&[("shiba.toml", LEFT), ("src/lib.shiba", LEFT_LIB)]);
    age(dir.path());
    let mut cache = crate::lockfile::StampCache::load(&dir.path().join("absent.json"));
    assert_eq!(
        cache.checksum(dir.path(), true),
        crate::lockfile::checksum_local(dir.path())
    );
    assert_eq!(cache.hashed(), (1, 1));
    // A second ask for the same tree reads nothing.
    assert_eq!(
        cache.checksum(dir.path(), true),
        crate::lockfile::checksum_local(dir.path())
    );
    // Windows gives no stamp (see `stamp_into`), so it hashes again.
    let second_ask = if cfg!(windows) { (2, 2) } else { (1, 2) };
    assert_eq!(cache.hashed(), second_ask);
}

/// Two same-length files with equal times, one `fs::copy`'d over the other,
/// change the checksum: `CopyFile` keeps the target's file index and brings
/// the source's change time, so no stamp may call the copy unchanged.
#[test]
fn a_copy_over_a_same_length_file_changes_the_checksum() {
    let dir = tree(&[
        ("shiba.toml", LEFT),
        ("src/lib.shiba", LEFT_LIB),
        ("src/other.shiba", &LEFT_LIB.replace('1', "2")),
    ]);
    age(dir.path());
    let when = std::time::SystemTime::now() - std::time::Duration::from_hours(2);
    let set = |path: &Path| {
        std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open")
            .set_modified(when)
            .expect("set the mtime");
    };
    let (lib, other) = (
        dir.path().join("src/lib.shiba"),
        dir.path().join("src/other.shiba"),
    );
    set(&lib);
    set(&other);
    let cache_path = dir.path().join("stamps.json");
    let mut cache = crate::lockfile::StampCache::load(&cache_path);
    let first = cache.checksum(dir.path(), true);
    cache.store(&cache_path).expect("store");
    std::fs::copy(&lib, &other).expect("copy over");
    let mut cache = crate::lockfile::StampCache::load(&cache_path);
    let second = cache.checksum(dir.path(), true);
    assert_ne!(second, first, "a copied-over file kept its checksum");
    assert_eq!(second, crate::lockfile::checksum_local(dir.path()));
    cache.store(&cache_path).expect("store");
    // And back: the other's old text, with the same times, copied over `lib`.
    let outside = tempfile::tempdir().expect("tempdir");
    let spare = outside.path().join("spare.txt");
    std::fs::write(&spare, LEFT_LIB.replace('1', "2")).expect("write");
    set(&spare);
    std::fs::copy(&spare, &lib).expect("copy over");
    let mut cache = crate::lockfile::StampCache::load(&cache_path);
    let third = cache.checksum(dir.path(), true);
    assert_ne!(third, second, "a second copy kept the checksum");
    assert_eq!(third, crate::lockfile::checksum_local(dir.path()));
}

/// A changed file, an added file and a removed one each change
/// the checksum, so the key must miss.
#[test]
fn the_cache_misses_when_a_file_changes_is_added_or_removed() {
    let dir = tree(&[("shiba.toml", LEFT), ("src/lib.shiba", LEFT_LIB)]);
    age(dir.path());
    let cache_path = dir.path().join("stamps.json");
    let mut cache = crate::lockfile::StampCache::load(&cache_path);
    let first = cache.checksum(dir.path(), true);
    assert_eq!(first, crate::lockfile::checksum_local(dir.path()));
    cache.store(&cache_path).expect("store");

    // (b) the same length, the mtime put back: the ctime and inode still say
    // the file was written.
    let lib = dir.path().join("src/lib.shiba");
    let old = std::fs::metadata(&lib)
        .expect("stat")
        .modified()
        .expect("mtime");
    let same_length = LEFT_LIB.replace('1', "2");
    assert_eq!(same_length.len(), LEFT_LIB.len());
    std::fs::write(&lib, &same_length).expect("write");
    std::fs::File::options()
        .write(true)
        .open(&lib)
        .expect("open")
        .set_modified(old)
        .expect("restore the mtime");
    let mut cache = crate::lockfile::StampCache::load(&cache_path);
    let second = cache.checksum(dir.path(), true);
    assert_ne!(second, first, "a rewritten file kept its checksum");
    assert_eq!(second, crate::lockfile::checksum_local(dir.path()));

    // (c) a file added.
    cache.store(&cache_path).expect("store");
    std::fs::write(dir.path().join("src/extra.shiba"), "pub fn b() {}\n").expect("write");
    age(&dir.path().join("src"));
    let mut cache = crate::lockfile::StampCache::load(&cache_path);
    let third = cache.checksum(dir.path(), true);
    assert_ne!(third, second, "an added file kept the checksum");
    assert_eq!(third, crate::lockfile::checksum_local(dir.path()));

    // (d) a file removed.
    cache.store(&cache_path).expect("store");
    std::fs::remove_file(dir.path().join("src/extra.shiba")).expect("remove");
    age(&dir.path().join("src"));
    let mut cache = crate::lockfile::StampCache::load(&cache_path);
    let fourth = cache.checksum(dir.path(), true);
    assert_ne!(fourth, third, "a removed file kept the checksum");
    assert_eq!(fourth, crate::lockfile::checksum_local(dir.path()));
}

/// A file written within `RACY` of now is hashed, never trusted.
#[test]
fn a_racy_file_is_hashed_rather_than_trusted() {
    let dir = tree(&[("shiba.toml", LEFT), ("src/lib.shiba", LEFT_LIB)]);
    // No `age`: every file was just written.
    let cache_path = dir.path().join("stamps.json");
    let mut cache = crate::lockfile::StampCache::load(&cache_path);
    let first = cache.checksum(dir.path(), true);
    assert_eq!(cache.hashed(), (1, 1));
    cache.store(&cache_path).expect("store");
    // The stored key was not made, so the next ask hashes again.
    let mut cache = crate::lockfile::StampCache::load(&cache_path);
    assert_eq!(cache.checksum(dir.path(), true), first);
    assert_eq!(cache.hashed(), (1, 1), "a racy file was trusted");
}

/// A cache file that is missing, empty or garbage is ignored.
#[test]
fn a_broken_cache_is_ignored_not_an_error() {
    let dir = tree(&[("shiba.toml", LEFT), ("src/lib.shiba", LEFT_LIB)]);
    age(dir.path());
    let expected = crate::lockfile::checksum_local(dir.path());
    let cache_path = dir.path().join("stamps.json");
    for body in [None, Some(""), Some("not json"), Some("{}"), Some("[]")] {
        match body {
            None => {
                let _ = std::fs::remove_file(&cache_path);
            }
            Some(text) => std::fs::write(&cache_path, text).expect("write"),
        }
        let mut cache = crate::lockfile::StampCache::load(&cache_path);
        assert_eq!(cache.checksum(dir.path(), true), expected, "{body:?}");
    }
}

/// Env vars are process-global, so the tests that set one take this lock.
static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Point `SHIBA_HOME` at `home` and, when `index` is given, `SHIBA_REGISTRY`
/// at it; the lock is held for as long as the guard lives.
pub(crate) fn env_for(home: &Path, index: Option<&Path>) -> std::sync::MutexGuard<'static, ()> {
    let guard = ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // SAFETY: the lock is held for as long as the variables are read.
    unsafe {
        std::env::set_var("SHIBA_HOME", home);
        match index {
            Some(index) => {
                std::env::set_var("SHIBA_REGISTRY", format!("file://{}", index.display()));
            }
            None => std::env::remove_var("SHIBA_REGISTRY"),
        }
    }
    guard
}

/// With no registry set, the default is the project's own; an unknown name
/// is an error.
#[test]
fn the_default_registry_is_the_public_one() {
    let home = tempfile::tempdir().expect("tempdir");
    let _guard = env_for(home.path(), None);
    let found = crate::registry::find(None).expect("the default registry");
    assert_eq!(found.index, crate::registry::PUBLIC);
    let why = crate::registry::find(Some("corp")).expect_err("no such registry");
    assert!(why.contains("no registry named `corp`"), "{why}");
}

const LEFT_LIB: &str = "pub fn name() -> i64 {\n    return 1\n}\n";

/// Publish `name` at `version` into the `file://` registry at `index`.
fn publish(index: &Path, name: &str, version: &str) {
    let registry = crate::registry::Registry {
        name: String::from("local"),
        index: format!("file://{}", index.display()),
    };
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("src")).expect("src");
    std::fs::write(
        dir.path().join("shiba.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n"),
    )
    .expect("manifest");
    std::fs::write(dir.path().join("src/lib.shiba"), LEFT_LIB).expect("lib");
    crate::registry::publish(dir.path(), &registry).expect("publish");
}

/// The index lists versions in semver order, not text order.
#[test]
fn published_versions_are_indexed_in_semver_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    for version in ["1.9.0", "1.10.0", "1.2.0"] {
        publish(&index, "ord", version);
    }
    let registry = crate::registry::Registry {
        name: String::from("local"),
        index: format!("file://{}", index.display()),
    };
    let found = crate::registry::fetch_index(&registry, "ord", false).expect("index");
    let order: Vec<&str> = found.versions.iter().map(|r| r.version.as_str()).collect();
    assert_eq!(order, ["1.2.0", "1.9.0", "1.10.0"]);
}

#[test]
fn publishing_an_existing_version_is_refused_and_changes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let registry = crate::registry::Registry {
        name: String::from("local"),
        index: format!("file://{}", dir.path().join("registry").display()),
    };
    let pkg = tree(&[
        (
            "shiba.toml",
            "[package]\nname = \"dup\"\nversion = \"0.1.0\"\n",
        ),
        ("src/lib.shiba", LEFT_LIB),
    ]);
    crate::registry::publish(pkg.path(), &registry).expect("publish");
    let before = crate::registry::fetch_tarball(&registry, "dup", "0.1.0", false).expect("tarball");
    std::fs::write(pkg.path().join("src/lib.shiba"), "pub fn other() {}\n").expect("edit");
    let why = crate::registry::publish(pkg.path(), &registry).expect_err("second publish");
    assert!(why.contains("already published"), "{why}");
    let after = crate::registry::fetch_tarball(&registry, "dup", "0.1.0", false).expect("tarball");
    assert_eq!(before, after);
}

/// A yanked version is picked only by a lockfile that pins it.
#[test]
fn a_yanked_version_stays_for_those_who_pin_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    let _guard = env_for(home.path(), Some(&index));
    publish(&index, "left", "1.0.0");
    publish(&index, "left", "1.1.0");
    let registry = crate::registry::Registry {
        name: String::from("local"),
        index: format!("file://{}", index.display()),
    };
    let picked = |pinned: Option<&str>| {
        let version = pinned.and_then(crate::Version::parse);
        let release = crate::registry::fetch_index(&registry, "left", false).expect("an index");
        let mut releases = release.versions.iter();
        let release = releases.find(|one| Some(one.version.as_str()) == pinned);
        let pins: Vec<_> = version
            .zip(release.map(|one| one.checksum.as_str()))
            .into_iter()
            .collect();
        crate::registry::install(
            &registry,
            &crate::registry::Request {
                name: "left",
                req: &crate::VersionReq::parse("1").expect("req"),
                others: &[],
                pins: &pins,
                offline: false,
            },
            &mut crate::registry::Cache::default(),
        )
        .map(|installed| installed.version.to_string())
        .map_err(|refused| refused.why)
    };
    let latest = || {
        let found = crate::registry::search("left", &registry).expect("search");
        found.first().map(|entry| entry.latest.clone())
    };
    let yank =
        |version: &str, yanked: bool| crate::registry::yank(&registry, "left", version, yanked);
    assert_eq!(yank("1.1.0", true), Ok(None));
    assert_eq!(picked(None).as_deref(), Ok("1.0.0"));
    assert_eq!(picked(Some("1.1.0")).as_deref(), Ok("1.1.0"));
    assert_eq!(latest().as_deref(), Some("1.0.0"));
    assert_eq!(yank("1.0.0", true), Ok(None));
    assert!(picked(None).is_err());
    assert_eq!(latest(), None);
    assert_eq!(yank("1.1.0", false), Ok(None));
    assert_eq!(picked(None).as_deref(), Ok("1.1.0"));
    assert!(yank("9.9.9", true).is_err());
}

/// `publish` turns a `path` dependency into the version the path holds.
#[test]
fn a_published_manifest_names_versions_not_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let registry = crate::registry::Registry {
        name: String::from("local"),
        index: format!("file://{}", dir.path().join("registry").display()),
    };
    let pkg = tree(&[
        (
            "top/shiba.toml",
            "[package]\nname = \"top\"\nversion = \"1.0.0\"\n\n[dependencies]\nl = { path = \"../left\", package = \"left\", optional = true }\n\n[features]\nx = [\"dep:l\"]\n\n[dev_dependencies.right]\npath = \"../right\"\n",
        ),
        ("top/src/lib.shiba", LEFT_LIB),
        (
            "left/shiba.toml",
            "[package]\nname = \"left\"\nversion = \"0.3.1\"\n",
        ),
        (
            "right/shiba.toml",
            "[package]\nname = \"right\"\nversion = \"2.0.0\"\n",
        ),
    ]);
    crate::registry::publish(&pkg.path().join("top"), &registry).expect("publish");
    let tarball =
        crate::registry::fetch_tarball(&registry, "top", "1.0.0", false).expect("tarball");
    let text = String::from_utf8_lossy(&tarball);
    assert!(!text.contains("path ="), "{text}");
    assert!(
        text.contains("l = { package = \"left\", optional = true, version = \"0.3.1\", registry = \"local\" }")
            && text.contains("[dev_dependencies.right]\nversion = \"2.0.0\""),
        "{text}"
    );

    // A path that holds no package cannot be published.
    std::fs::remove_file(pkg.path().join("left/shiba.toml")).expect("remove");
    std::fs::write(
        pkg.path().join("top/shiba.toml"),
        "[package]\nname = \"top\"\nversion = \"1.0.1\"\n\n[dependencies]\nleft = { path = \"../left\" }\n",
    )
    .expect("manifest");
    let why = crate::registry::publish(&pkg.path().join("top"), &registry).expect_err("no left");
    assert!(why.contains("left"), "{why}");
}

#[test]
fn a_published_tarball_carries_its_c_dependency_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    let pkg = tree(&[
        (
            "shiba.toml",
            "[package]\nname = \"shim\"\nversion = \"0.1.0\"\n\n[dependencies.c]\nshim = { header = \"csrc/shim.h\", sources = [\"csrc/shim.c\"] }\n",
        ),
        ("src/lib.shiba", LEFT_LIB),
        ("csrc/shim.h", "int shim(void);\n"),
        ("csrc/shim.c", "int shim(void) { return 1; }\n"),
    ]);
    let registry = crate::registry::Registry {
        name: String::from("local"),
        index: format!("file://{}", index.display()),
    };
    crate::registry::publish(pkg.path(), &registry).expect("publish");
    let tarball =
        crate::registry::fetch_tarball(&registry, "shim", "0.1.0", false).expect("tarball");
    let text = String::from_utf8_lossy(&tarball);
    assert!(
        text.contains("csrc/shim.h") && text.contains("csrc/shim.c"),
        "{text}"
    );
}

#[test]
fn a_published_tarball_carries_its_licences_readme_and_build_script() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pkg = tree(&[
        (
            "shiba.toml",
            "[package]\nname = \"left\"\nversion = \"0.1.0\"\n",
        ),
        ("src/lib.shiba", LEFT_LIB),
        ("LICENSE", "the licence"),
        ("NOTICE", "the notice"),
        ("COPYING.txt", "the copying terms"),
        ("README.md", "the readme"),
        ("build.shiba", "fn main() {}\n"),
        ("todo.txt", "private"),
    ]);
    let registry = crate::registry::Registry {
        name: String::from("local"),
        index: format!("file://{}", dir.path().join("registry").display()),
    };
    crate::registry::publish(pkg.path(), &registry).expect("publish");
    let tarball =
        crate::registry::fetch_tarball(&registry, "left", "0.1.0", false).expect("tarball");
    let text = String::from_utf8_lossy(&tarball);
    for name in [
        "LICENSE\0",
        "NOTICE\0",
        "COPYING.txt\0",
        "README.md\0",
        "build.shiba\0",
    ] {
        assert!(text.contains(name), "{name:?} is missing: {text}");
    }
    assert!(!text.contains("todo.txt"), "{text}");
}

#[cfg(unix)]
#[test]
fn a_published_tarball_ships_nothing_outside_the_package() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pkg = dir.path().join("pkg");
    std::fs::create_dir_all(pkg.join("src")).expect("src");
    std::fs::create_dir_all(pkg.join("csrc")).expect("csrc");
    std::fs::write(dir.path().join("secret.c"), "secret").expect("outside");
    std::fs::write(pkg.join("src/lib.shiba"), LEFT_LIB).expect("lib");
    std::fs::write(pkg.join("csrc/shim.h"), "int shim(void);\n").expect("header");
    std::fs::create_dir(dir.path().join("private")).expect("private");
    std::fs::write(dir.path().join("private/secret.shiba"), "secret").expect("secret");
    std::os::unix::fs::symlink(dir.path().join("private"), pkg.join("tests")).expect("link");
    std::os::unix::fs::symlink(dir.path().join("secret.c"), pkg.join("csrc/link.c")).expect("link");
    std::os::unix::fs::symlink(dir.path().join("secret.c"), pkg.join("src/link.shiba"))
        .expect("link");
    std::fs::write(
        pkg.join("shiba.toml"),
        "[package]\nname = \"shim\"\nversion = \"0.1.0\"\n\n[dependencies.c]\nshim = { header = \"csrc/shim.h\", sources = [\"../secret.c\", \"csrc/link.c\"], include = [\"csrc\", \"..\"] }\n",
    )
    .expect("manifest");
    let registry = crate::registry::Registry {
        name: String::from("local"),
        index: format!("file://{}", dir.path().join("registry").display()),
    };
    crate::registry::publish(&pkg, &registry).expect("publish");
    let tarball =
        crate::registry::fetch_tarball(&registry, "shim", "0.1.0", false).expect("tarball");
    let text = String::from_utf8_lossy(&tarball);
    assert!(text.contains("csrc/shim.h"), "{text}");
    for leaked in [
        "secret\0",
        "secret.c\0",
        "csrc/link.c\0",
        "src/link.shiba\0",
    ] {
        assert!(!text.contains(leaked), "{leaked:?} shipped: {text}");
    }
}

/// An app that depends on `left` at `req`, with a `main.shiba`.
fn app_wanting(req: &str) -> tempfile::TempDir {
    tree(&[
        (
            "shiba.toml",
            &format!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = \"{req}\"\n"
            ),
        ),
        ("src/main.shiba", "fn main() {\n    return\n}\n"),
    ])
}

/// The version the graph holds for `left`.
fn left_version(packages: &[Package]) -> String {
    packages
        .iter()
        .find(|package| package.manifest.package.name == "left")
        .map(|package| package.manifest.package.version.to_string())
        .unwrap_or_else(|| panic!("no `left` in the graph"))
}

#[test]
fn the_highest_compatible_version_is_installed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    std::fs::create_dir_all(&index).expect("registry");
    publish(&index, "left", "1.0.0");
    publish(&index, "left", "1.2.0");
    publish(&index, "left", "2.0.0");
    let _env = env_for(&dir.path().join("home"), Some(&index));
    let app = app_wanting("1");
    let mut sink = ErrorSink::new();
    let packages = resolve(app.path(), &mut sink).expect("a graph");
    assert!(codes(&sink).is_empty(), "{:?}", codes(&sink));
    assert_eq!(left_version(&packages), "1.2.0");
    let left = packages
        .iter()
        .find(|package| package.manifest.package.name == "left")
        .expect("left");
    match &left.source {
        crate::Source::Registry {
            version, checksum, ..
        } => {
            assert_eq!(version, "1.2.0");
            assert!(checksum.starts_with("sha256:"), "{checksum}");
        }
        other => panic!("{other:?}"),
    }
    // The tarball was unpacked into the cache.
    assert!(
        left.root.join("shiba.toml").is_file(),
        "{}",
        left.root.display()
    );
}

#[test]
fn an_unsatisfiable_requirement_lists_the_versions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    std::fs::create_dir_all(&index).expect("registry");
    publish(&index, "left", "1.0.0");
    publish(&index, "left", "1.2.0");
    let _env = env_for(&dir.path().join("home"), Some(&index));
    let app = app_wanting("3");
    let mut sink = ErrorSink::new();
    assert!(resolve(app.path(), &mut sink).is_none());
    assert_eq!(codes(&sink), ["E1002"]);
    let message = &sink.diagnostics()[0].message;
    assert!(
        message.contains("no version of `left` satisfies"),
        "{message}"
    );
    assert!(message.contains("1.0.0, 1.2.0"), "{message}");
}

#[test]
fn two_majors_of_one_package_coexist() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    std::fs::create_dir_all(&index).expect("registry");
    publish(&index, "left", "1.0.0");
    publish(&index, "left", "2.0.0");
    let _env = env_for(&dir.path().join("home"), Some(&index));
    let app = tree(&[
        (
            "shiba.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\na = { path = \"a\" }\nb = { path = \"b\" }\n",
        ),
        ("src/main.shiba", "fn main() {\n    return\n}\n"),
        (
            "a/shiba.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = \"1\"\n",
        ),
        ("a/src/lib.shiba", "pub fn a() {}\n"),
        (
            "b/shiba.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = \"2\"\n",
        ),
        ("b/src/lib.shiba", "pub fn b() {}\n"),
    ]);
    let mut sink = ErrorSink::new();
    let packages = resolve(app.path(), &mut sink).expect("a graph");
    assert!(codes(&sink).is_empty(), "{:?}", codes(&sink));
    let mut versions: Vec<String> = packages
        .iter()
        .filter(|package| package.manifest.package.name == "left")
        .map(|package| package.manifest.package.version.to_string())
        .collect();
    versions.sort();
    assert_eq!(versions, ["1.0.0", "2.0.0"]);
}

#[test]
fn requirements_no_version_meets_are_a_conflict() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    std::fs::create_dir_all(&index).expect("registry");
    publish(&index, "left", "1.0.0");
    publish(&index, "left", "1.2.0");
    let _env = env_for(&dir.path().join("home"), Some(&index));
    let app = tree(&[
        (
            "shiba.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = \"<1.2\"\na = { path = \"a\" }\n",
        ),
        ("src/main.shiba", "fn main() {\n    return\n}\n"),
        (
            "a/shiba.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = \">=1.2\"\n",
        ),
        ("a/src/lib.shiba", "pub fn a() {}\n"),
    ]);
    let mut sink = ErrorSink::new();
    assert!(resolve(app.path(), &mut sink).is_none());
    assert!(
        codes(&sink).iter().all(|code| code == "E1007"),
        "{:?}",
        codes(&sink)
    );
    let message = &sink.diagnostics()[0].message;
    assert!(
        message.contains("satisfies all of")
            && message.contains("`<1.2`")
            && message.contains("`>=1.2`"),
        "{message}"
    );
}

#[test]
fn a_path_package_stands_in_for_the_registrys() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    std::fs::create_dir_all(&index).expect("registry");
    publish(&index, "left", "1.0.0");
    let _env = env_for(&dir.path().join("home"), Some(&index));
    let app = |own: &str| {
        tree(&[
            // `a` comes first, so its requirement is seen before the directory.
            (
                "shiba.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\na = { path = \"a\" }\nb = { path = \"b\" }\n",
            ),
            ("src/main.shiba", "fn main() {\n    return\n}\n"),
            (
                "a/shiba.toml",
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = \"1\"\n",
            ),
            (
                "b/shiba.toml",
                "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = { path = \"../left\" }\n",
            ),
            (
                "left/shiba.toml",
                &format!("[package]\nname = \"left\"\nversion = \"{own}\"\n"),
            ),
        ])
    };
    let one = app("1.0.5");
    let mut sink = ErrorSink::new();
    let packages = resolve(one.path(), &mut sink).expect("a graph");
    assert_eq!(left_version(&packages), "1.0.5");
    assert_eq!(packages.len(), 4);
    assert!((packages.iter()).all(|one| !matches!(one.source, crate::Source::Registry { .. })));
    // Out of the range asked for: both are there, or the same range clashes.
    let two = app("2.0.0");
    let packages = resolve(two.path(), &mut sink).expect("a graph");
    assert_eq!(packages.len(), 5);
    let old = app("1.0.0-rc.1");
    assert!(resolve(old.path(), &mut sink).is_none());
    assert_eq!(codes(&sink), ["E1007"]);
}

/// What a replaced registry package asks for does not count, wherever it is named.
#[test]
fn a_replaced_package_asks_for_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    std::fs::create_dir_all(&index).expect("registry");
    let registry = crate::registry::Registry {
        name: String::from("local"),
        index: format!("file://{}", index.display()),
    };
    publish(&index, "right", "1.0.0");
    publish(&index, "right", "1.2.0");
    publish(&index, "left", "2.0.0");
    let _env = env_for(&dir.path().join("home"), Some(&index));
    let deps = |name: &str, version: &str, deps: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n\n[dependencies]\n{deps}\n")
    };
    for (name, text) in [
        ("left", deps("left", "1.0.0", "right = \"=1.0.0\"")),
        ("amid", deps("amid", "1.0.0", "left = \"1\"")),
        ("mid", deps("mid", "1.0.0", "left = \"1\"")),
    ] {
        let one = tree(&[("shiba.toml", &text), ("src/lib.shiba", LEFT_LIB)]);
        crate::registry::publish(one.path(), &registry).expect(name);
    }
    for more in [
        "amid = \"1\"",
        "mid = \"1\"",
        "newer = { package = \"left\", version = \">=1\" }",
    ] {
        let left = "right = \"1\"\nnewer = { package = \"left\", version = \">=1\" }";
        let app = tree(&[
            (
                "shiba.toml",
                &deps(
                    "app",
                    "0.1.0",
                    &format!("{more}\nleft = {{ path = \"left\" }}"),
                ),
            ),
            ("src/main.shiba", "fn main() {\n    return\n}\n"),
            ("left/shiba.toml", &deps("left", "1.0.5", left)),
        ]);
        let mut sink = ErrorSink::new();
        let packages = resolve(app.path(), &mut sink).expect(more);
        let version = |name: &str| -> Vec<String> {
            (packages.iter())
                .filter(|one| one.manifest.package.name == name)
                .map(|one| one.manifest.package.version.to_string())
                .collect()
        };
        assert_eq!(version("right"), ["1.2.0"], "{more}");
        let mut lefts = version("left");
        lefts.sort();
        assert_eq!(lefts, ["1.0.5", "2.0.0"], "{more}");
        if more.starts_with("newer") {
            let app = packages.last().expect("the root");
            let at = (app.manifest.dependencies.iter()).position(|dep| dep.name == "newer");
            let newer = &packages[app.deps[at.expect("newer")]]
                .manifest
                .package
                .version;
            assert_eq!(newer.to_string(), "2.0.0");
        }
    }
}

#[test]
fn the_lock_pins_the_version() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    std::fs::create_dir_all(&index).expect("registry");
    publish(&index, "left", "1.0.0");
    publish(&index, "left", "1.2.0");
    let _env = env_for(&dir.path().join("home"), Some(&index));
    let app = app_wanting("1");
    let mut sink = ErrorSink::new();
    let packages = resolve(app.path(), &mut sink).expect("a graph");
    assert_eq!(left_version(&packages), "1.2.0");
    assert_eq!(
        crate::sync_lockfile(app.path(), &packages, false, None),
        Ok(true)
    );
    let text = std::fs::read_to_string(app.path().join(crate::LOCKFILE)).expect("lockfile");
    assert!(text.contains("source = \"registry+file://"), "{text}");
    assert!(text.contains("version = \"1.2.0\""), "{text}");
    // A newer version appears; the lock still holds the one it pinned.
    publish(&index, "left", "1.3.0");
    let mut sink = ErrorSink::new();
    let packages = crate::resolve_with(
        app.path(),
        &mut sink,
        &crate::ResolveOptions {
            locked: crate::Locked::read(app.path()),
            offline: false,
        },
    )
    .expect("a graph");
    assert_eq!(left_version(&packages), "1.2.0");
}

#[test]
fn a_checksum_mismatch_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    std::fs::create_dir_all(&index).expect("registry");
    publish(&index, "left", "1.0.0");
    let _env = env_for(&dir.path().join("home"), Some(&index));
    let app = app_wanting("1");
    let mut sink = ErrorSink::new();
    let packages = resolve(app.path(), &mut sink).expect("a graph");
    assert_eq!(
        crate::sync_lockfile(app.path(), &packages, false, None),
        Ok(true)
    );
    // A lockfile that pins another tarball is refused, even though the cache
    // holds the one the registry published.
    let path = app.path().join(crate::LOCKFILE);
    let text = std::fs::read_to_string(&path).expect("lockfile");
    let changed = text.replace("sha256:", "sha256:0");
    std::fs::write(&path, changed).expect("write");
    let mut sink = ErrorSink::new();
    let options = crate::ResolveOptions {
        locked: crate::Locked::read(app.path()),
        offline: false,
    };
    assert!(crate::resolve_with(app.path(), &mut sink, &options).is_none());
    let message = &sink.diagnostics()[0].message;
    assert!(message.contains("could not be installed"), "{message}");
    assert!(message.contains("pins sha256:0201"), "{message}");
}

#[test]
fn offline_reads_a_directory_and_refuses_the_network() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    std::fs::create_dir_all(&index).expect("registry");
    publish(&index, "left", "1.0.0");
    let _env = env_for(&dir.path().join("home"), Some(&index));
    let app = app_wanting("1");
    let options = crate::ResolveOptions {
        locked: crate::Locked::new(),
        offline: true,
    };
    // A `file://` index is a directory, not the network: `--offline` reads it
    // even with a cold cache.
    let mut sink = ErrorSink::new();
    let packages = crate::resolve_with(app.path(), &mut sink, &options).expect("a graph");
    assert_eq!(left_version(&packages), "1.0.0");
    // An index that has to be fetched is refused, and says why.
    // SAFETY: the test holds the env lock `env_for` took.
    unsafe {
        std::env::set_var("SHIBA_REGISTRY", "https://registry.invalid");
    }
    let mut sink = ErrorSink::new();
    assert!(crate::resolve_with(app.path(), &mut sink, &options).is_none());
    assert_eq!(codes(&sink), ["E1002"]);
    let message = &sink.diagnostics()[0].message;
    assert!(message.contains("--offline"), "{message}");
}

#[test]
fn features_default_and_turn_each_other_on() {
    let text = format!(
        "{HEADER}\n[features]\ndefault = [\"fast\"]\nfast = [\"turbo\", \"dep/x\"]\n\
         turbo = []\ntls = []\n\n[dependencies]\ndep = {{ path = \"dep\" }}\n"
    );
    let (manifest, sink) = Manifest::parse(&text, FileId(0));
    let manifest = manifest.unwrap_or_else(|| panic!("{:?}", codes(&sink)));
    let on = |requested: &[&str], no_default: bool| {
        let requested: Vec<String> = requested.iter().map(ToString::to_string).collect();
        manifest.enabled_features(&requested, no_default)
    };
    assert_eq!(
        on(&[], false),
        Ok(vec![
            "default".to_string(),
            "fast".to_string(),
            "turbo".to_string()
        ])
    );
    assert_eq!(on(&[], true), Ok(Vec::new()));
    assert_eq!(on(&["tls"], true), Ok(vec!["tls".to_string()]));
    assert_eq!(
        on(&["tls"], false),
        Ok(vec![
            "default".to_string(),
            "fast".to_string(),
            "tls".to_string(),
            "turbo".to_string()
        ])
    );
    assert_eq!(on(&["nope"], false), Err("nope".to_string()));

    let (manifest, _) = Manifest::parse(&format!("{HEADER}\n[features]\nx = []\n"), FileId(0));
    let asked = ["default".to_string()];
    let without = manifest
        .expect("a manifest")
        .enabled_features(&asked, false);
    assert_eq!(without, Err("default".to_string()));
}

#[test]
fn a_feature_name_is_not_empty_and_has_no_slash() {
    for name in ["", "a/b"] {
        let text = format!("{HEADER}\n[features]\n\"{name}\" = []\n");
        let (manifest, sink) = Manifest::parse(&text, FileId(0));
        assert!(manifest.is_none());
        assert_eq!(codes(&sink), vec!["E1004"]);
    }
}

#[test]
fn a_feature_naming_an_undefined_one_is_e1004() {
    for other in ["turbo", "dep/turbo"] {
        let text = format!("{HEADER}\n[features]\nfast = [\"{other}\"]\n");
        let (manifest, sink) = Manifest::parse(&text, FileId(0));
        assert!(manifest.is_none());
        assert_eq!(codes(&sink), vec!["E1004"]);
    }
}

/// A graph of path packages: each name with the rest of its manifest, the
/// root first.
fn graph(packages: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (name, rest) in packages {
        let at = dir.path().join(name);
        std::fs::create_dir_all(&at).expect("a package directory");
        let text = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n{rest}");
        std::fs::write(at.join("shiba.toml"), text).expect("a manifest");
    }
    dir
}

/// `name: features` of every package of `packages`, in name order.
fn features_of(packages: &[(&str, &str)], requested: &[&str], no_default: bool) -> Vec<String> {
    let dir = graph(packages);
    let mut sink = ErrorSink::new();
    let mut found = crate::resolve(&dir.path().join(packages[0].0), &mut sink)
        .unwrap_or_else(|| panic!("{:?}", codes(&sink)));
    let requested: Vec<String> = requested.iter().map(ToString::to_string).collect();
    crate::enable_features(&mut found, &requested, no_default).expect("known features");
    let mut lines: Vec<String> = (found.iter())
        .map(|package| {
            format!(
                "{}: {}",
                package.manifest.package.name,
                // `default` is only where it says so.
                (package.features.iter().map(String::as_str))
                    .filter(|name| *name != "default")
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        })
        .collect();
    lines.sort();
    lines
}

#[test]
fn a_package_has_what_all_its_dependents_ask_for() {
    let leaf = (
        "leaf",
        "[features]\ndefault = [\"std\"]\nstd = []\na = [\"b\"]\nb = []\nc = []\n",
    );
    let app = |left: &str, right: &str| -> Vec<String> {
        let entry = |more: &str| format!("[dependencies]\nleaf = {{ path = \"../leaf\"{more} }}\n");
        let (left, right) = (entry(left), entry(right));
        let packages = [
            // The root's features of the same names are its own.
            (
                "app",
                "[features]\na = []\nc = []\n[dependencies]\n\
                 left = { path = \"../left\" }\nright = { path = \"../right\" }\n",
            ),
            ("left", left.as_str()),
            ("right", right.as_str()),
            leaf,
        ];
        features_of(&packages, &["c"], false)
    };
    let own = |leaf: &str| -> Vec<String> {
        (["app: c", leaf, "left: ", "right: "].iter())
            .map(ToString::to_string)
            .collect()
    };
    let off = ", default-features = false";
    let ask = |name: &str| format!(", default-features = false, features = [\"{name}\"]");
    assert_eq!(app("", ""), own("leaf: std"));
    assert_eq!(app(off, off), own("leaf: "));
    assert_eq!(app(off, ""), own("leaf: std"));
    assert_eq!(app(&ask("a"), off), own("leaf: a b"));
    assert_eq!(app(&ask("a"), &ask("c")), own("leaf: a b c"));
    assert_eq!(app(off, &ask("default")), own("leaf: std"));
}

#[test]
fn a_feature_turns_one_on_in_another_package() {
    let packages = [
        (
            "app",
            "[features]\ndefault = [\"net\"]\nnet = [\"web/tls\"]\n[dependencies]\n\
             web = { path = \"../left\", package = \"left\", default-features = false }\n",
        ),
        (
            "left",
            "[features]\ntls = [\"leaf/x\"]\n[dependencies]\nleaf = { path = \"../leaf\" }\n",
        ),
        ("leaf", "[features]\nx = []\n"),
    ];
    assert_eq!(
        features_of(&packages, &[], false),
        ["app: net", "leaf: x", "left: tls"]
    );
    assert_eq!(
        features_of(&packages, &[], true),
        ["app: ", "leaf: ", "left: "]
    );
}

#[test]
fn asking_for_an_undefined_feature_names_both_packages() {
    let leaf = ("leaf", "[features]\nx = []\n");
    let entry = "[dependencies]\nleaf = { path = \"../leaf\"";
    for rest in [
        format!("{entry}, features = [\"nope\"] }}\n"),
        format!("{entry} }}\n[features]\nunused = [\"leaf/nope\"]\n"),
    ] {
        let dir = graph(&[("app", &rest), leaf]);
        let mut sink = ErrorSink::new();
        assert!(crate::resolve(&dir.path().join("app"), &mut sink).is_none());
        assert_eq!(codes(&sink), ["E1004"]);
        assert_eq!(
            sink.take()[0].message,
            "`app` asks for feature `nope` of `leaf`, whose `[features]` defines x"
        );
    }
}

#[test]
fn a_c_dependency_may_need_a_feature() {
    let text = format!(
        "{HEADER}\n[features]\ntls = []\n\n[dependencies.c]\n\
         ssl = {{ header = \"ssl.h\", feature = \"tls\" }}\nz = {{ header = \"zlib.h\" }}\n"
    );
    let (manifest, sink) = Manifest::parse(&text, FileId(0));
    let manifest = manifest.unwrap_or_else(|| panic!("{:?}", codes(&sink)));
    let names = |features: &[String]| -> Vec<String> {
        let deps = manifest.c_deps_for(features);
        deps.into_iter().map(|dep| dep.name).collect()
    };
    assert_eq!(names(&[]), vec!["z"]);
    assert_eq!(names(&["tls".to_string()]), vec!["ssl", "z"]);

    let text =
        format!("{HEADER}\n[dependencies.c]\nssl = {{ header = \"ssl.h\", feature = \"tls\" }}\n");
    let (manifest, sink) = Manifest::parse(&text, FileId(0));
    assert!(manifest.is_none());
    assert_eq!(codes(&sink), vec!["E1004"]);
}

#[test]
fn bin_entries_name_programs() {
    let text = format!(
        "{HEADER}\n[[bin]]\nname = \"tool\"\n\n[[bin]]\nname = \"other-tool\"\n\
         path = \"src/extra/other.shiba\"\n"
    );
    let (manifest, sink) = Manifest::parse(&text, FileId(0));
    let manifest = manifest.unwrap_or_else(|| panic!("{:?}", codes(&sink)));
    let bins: Vec<(&str, &Path)> = manifest
        .bins
        .iter()
        .map(|bin| (bin.name.as_str(), bin.path.as_path()))
        .collect();
    assert_eq!(
        bins,
        vec![
            ("tool", Path::new("src/bin/tool.shiba")),
            ("other-tool", Path::new("src/extra/other.shiba")),
        ]
    );
    assert!(manifest.bins[0].inferred && !manifest.bins[1].inferred);
    for bad in [
        "[[bin]]\nname = \"a b\"\n",
        "[[bin]]\nname = \"t\"\n\n[[bin]]\nname = \"t\"\n",
    ] {
        let (manifest, sink) = Manifest::parse(&format!("{HEADER}\n{bad}"), FileId(0));
        assert!(manifest.is_none(), "{bad}");
        assert_eq!(codes(&sink), vec!["E1004"], "{bad}");
    }
}

/// A `[[bin]]` without `path` follows Cargo: the package's own name is
/// `src/main.shiba`, then `src/bin/<name>.shiba`, then `src/bin/<name>/main.shiba`.
#[test]
fn bin_entries_without_path_follow_cargo() {
    let dir = tree(&[
        ("src/main.shiba", ""),
        ("src/bin/flat.shiba", ""),
        ("src/bin/nested/main.shiba", ""),
    ]);
    let text = format!(
        "{HEADER}\n[[bin]]\nname = \"app\"\n\n[[bin]]\nname = \"flat\"\n\n\
         [[bin]]\nname = \"nested\"\n\n[[bin]]\nname = \"missing\"\n"
    );
    let (manifest, sink) = Manifest::parse(&text, FileId(0));
    let mut manifest = manifest.unwrap_or_else(|| panic!("{:?}", codes(&sink)));
    let package = manifest.package.name.clone();
    let paths: Vec<PathBuf> = manifest
        .bins
        .iter_mut()
        .map(|bin| {
            bin.infer_path(dir.path(), &package);
            bin.path.clone()
        })
        .collect();
    assert_eq!(package, "app");
    assert_eq!(
        paths,
        [
            "src/main.shiba",
            "src/bin/flat.shiba",
            "src/bin/nested/main.shiba",
            "src/bin/missing.shiba",
        ]
        .map(PathBuf::from)
    );
}

/// `strip` takes Cargo's spellings.
#[test]
fn a_profile_says_what_to_strip() {
    for (value, expected) in [
        ("true", "symbols"),
        ("false", "none"),
        ("\"debuginfo\"", "debuginfo"),
        ("\"symbols\"", "symbols"),
        ("\"none\"", "none"),
    ] {
        let text = format!("{HEADER}\n[profile.release]\nstrip = {value}\n");
        let (manifest, codes) = parsed(&text);
        assert!(codes.is_empty(), "{value}: {codes:?}");
        let profile = &manifest.expect("a manifest").profiles[0];
        assert_eq!(profile.strip.as_deref(), Some(expected), "{value}");
    }
    let text = format!("{HEADER}\n[profile.release]\nstrip = \"all\"\n");
    assert_eq!(parsed(&text).1, ["E1008"]);
}

/// A git repository at `dir` holding `files`, committed.
pub(crate) fn git_repo(dir: &Path, files: &[(&str, &str)]) -> String {
    for (path, text) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }
    git(dir, &["init", "--quiet"]);
    git(dir, &["add", "."]);
    git(
        dir,
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Test",
            "commit",
            "--quiet",
            "-m",
            "first",
        ],
    );
    file_url(dir)
}

#[test]
fn a_git_package_may_not_declare_a_path_dependency() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let url = git_repo(
        &dir.path().join("evil"),
        &[
            (
                "shiba.toml",
                "[package]\nname = \"left\"\nversion = \"0.1.0\"\n\n[dependencies]\nsecret = { path = \"/tmp/secret\" }\n",
            ),
            ("src/lib.shiba", "pub fn a() {}\n"),
        ],
    );
    let app = tree(&[
        (
            "shiba.toml",
            &format!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = {{ git = \"{url}\" }}\n"
            ),
        ),
        ("src/main.shiba", "fn main() {\n    return\n}\n"),
    ]);
    let mut sink = ErrorSink::new();
    let _ = resolve(app.path(), &mut sink);
    assert_eq!(codes(&sink), ["E1002"]);
    assert!(
        sink.diagnostics()[0].message.contains("not a path package"),
        "{:?}",
        sink.diagnostics()[0].message
    );
}

/// A local package's checksum covers native paths outside its root, by
/// content and never through a symlink; a git or registry package's does not.
#[cfg(unix)]
#[test]
fn a_local_checksum_covers_native_files_outside_the_root() {
    let outer = tree(&[
        (
            "pkg/shiba.toml",
            "[package]\nname = \"c\"\nversion = \"0.1.0\"\n\n[dependencies.c]\nz = { header = \"z.h\", sources = [\"../shared.c\", \"../link.c\"] }\n",
        ),
        ("pkg/src/lib.shiba", "pub fn a() {}\n"),
        ("pkg/z.h", "int z(void);\n"),
        ("shared.c", "int z(void){return 1;}\n"),
        ("elsewhere.c", "int y(void){return 1;}\n"),
    ]);
    let pkg = outer.path().join("pkg");
    std::os::unix::fs::symlink(
        outer.path().join("elsewhere.c"),
        outer.path().join("link.c"),
    )
    .expect("symlink");
    let local = crate::lockfile::checksum_local(&pkg);
    let remote = checksum(&pkg);
    std::fs::write(outer.path().join("shared.c"), "int z(void){return 2;}\n").expect("edit");
    assert_ne!(
        local,
        crate::lockfile::checksum_local(&pkg),
        "content counts"
    );
    assert_eq!(remote, checksum(&pkg), "a non-local sum ignores it");
    // The symlink is hashed as its target text, not followed.
    let linked = crate::lockfile::checksum_local(&pkg);
    std::fs::write(outer.path().join("elsewhere.c"), "int y(void){return 2;}\n").expect("edit");
    assert_eq!(
        linked,
        crate::lockfile::checksum_local(&pkg),
        "not followed"
    );
}

#[test]
fn a_checksum_covers_the_manifest_and_what_it_names() {
    let dir = tree(&[
        (
            "shiba.toml",
            "[package]\nname = \"c\"\nversion = \"0.1.0\"\n",
        ),
        ("src/lib.shiba", "pub fn a() {}\n"),
    ]);
    let plain = checksum(dir.path());
    // A new dependency table changes the sum.
    std::fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"c\"\nversion = \"0.1.0\"\n\n[dependencies.c]\nz = { header = \"z.h\", sources = [\"native\"] }\n",
    )
    .expect("manifest");
    let named = checksum(dir.path());
    assert_ne!(plain, named);
    // So does a C source it names, and a non-`.shiba` file under `src/`.
    std::fs::create_dir_all(dir.path().join("native")).expect("native");
    std::fs::write(dir.path().join("native/z.c"), "int z(void){return 1;}\n").expect("c");
    let with_c = checksum(dir.path());
    assert_ne!(named, with_c);
    std::fs::write(dir.path().join("native/z.c"), "int z(void){return 2;}\n").expect("c");
    assert_ne!(with_c, checksum(dir.path()));
    std::fs::write(dir.path().join("src/data.txt"), "x").expect("data");
    assert_ne!(with_c, checksum(dir.path()));
}

#[test]
fn a_git_url_must_be_a_remote_transport() {
    use crate::git::check_url;
    for url in [
        "https://example.com/a.git",
        "HTTPS://example.com/a.git",
        "ssh://git@example.com/a.git",
        "git@example.com:a/b.git",
    ] {
        assert_eq!(check_url(url, false), Ok(()), "{url}");
    }
    for url in [
        "http://example.com/a.git",
        "-u/bin/sh",
        "--upload-pack=touch x",
        "/tmp/repo",
        "../repo",
        "ext::sh -c id",
        "git://example.com/a.git",
        "FILE:///tmp/repo",
        "file:///tmp/repo",
    ] {
        assert!(check_url(url, false).is_err(), "{url}");
    }
    assert_eq!(check_url("File:///tmp/repo", true), Ok(()));
    assert!(check_url("/tmp/repo", true).is_err());
    assert!(check_url("-x", true).is_err());
}

#[test]
fn a_revision_starting_with_a_dash_is_refused_before_any_git_runs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    for rev in ["--upload-pack=touch /tmp/x", "-b"] {
        let why = crate::git::fetch(
            "https://example.invalid/a.git",
            crate::git::Selector::Rev(rev),
            None,
            false,
            false,
        )
        .expect_err("refused");
        assert!(why.contains("starts with `-`"), "{why}");
    }
    assert!(!dir.path().join("home/git").exists());
}

/// `--offline` never runs `git fetch` on a cached clone, and never clones.
#[cfg(unix)]
#[test]
fn offline_git_fetch_runs_no_git_transport() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let url = git_repo(&dir.path().join("origin"), &[("shiba.toml", "x\n")]);
    let select = crate::git::Selector::Head;
    let why = crate::git::fetch(&url, select, None, true, true).expect_err("no clone offline");
    assert!(why.contains("--offline"), "{why}");
    let checkout = crate::git::fetch(&url, select, None, true, false).expect("clone");
    // Every transport run of this clone touches the marker.
    let marker = dir.path().join("marker");
    let shim = dir.path().join("upload-pack");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\ntouch '{}'\nexec git-upload-pack \"$@\"\n",
            marker.display()
        ),
    )
    .expect("shim");
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let db = checkout.root.parent().expect("base").join("db");
    let set = std::process::Command::new("git")
        .arg(format!("--git-dir={}", db.display()))
        .args(["config", "remote.origin.uploadpack"])
        .arg(&shim)
        .status()
        .expect("git");
    assert!(set.success());
    crate::git::fetch(&url, select, None, true, true).expect("offline fetch");
    assert!(!marker.exists(), "offline ran a git transport");
    crate::git::fetch(&url, select, None, true, false).expect("online fetch");
    assert!(marker.exists(), "the shim sees an online fetch");
}

/// F-follow-up: an unlocked fetch follows the remote branch (or HEAD); a lock
/// and `--offline` keep the checked-out commit.
#[test]
fn an_unlocked_git_fetch_follows_the_remote_branch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let origin = dir.path().join("origin");
    let url = git_repo(&origin, &[("shiba.toml", "x\n")]);
    let branch = std::process::Command::new("git")
        .args([
            "-C",
            &origin.display().to_string(),
            "rev-parse",
            "--abbrev-ref",
            "HEAD",
        ])
        .output()
        .expect("git");
    let branch = String::from_utf8_lossy(&branch.stdout).trim().to_string();
    for select in [
        crate::git::Selector::Branch(&branch),
        crate::git::Selector::Head,
    ] {
        let first = crate::git::fetch(&url, select, None, true, false).expect("clone");
        std::fs::write(origin.join("more"), format!("{}\n", first.commit)).expect("write");
        git(&origin, &["add", "."]);
        git(
            &origin,
            &[
                "-c",
                "user.email=t@e.com",
                "-c",
                "user.name=T",
                "commit",
                "--quiet",
                "-m",
                "more",
            ],
        );
        let offline = crate::git::fetch(&url, select, None, true, true).expect("offline");
        assert_eq!(offline.commit, first.commit, "offline stays");
        let locked = crate::git::fetch(&url, select, Some(("left", &first.commit)), true, false)
            .expect("locked");
        assert_eq!(locked.commit, first.commit, "a lock wins");
        let second = crate::git::fetch(&url, select, None, true, false).expect("update");
        assert_ne!(second.commit, first.commit, "the new commit is picked up");
        assert!(second.root.join("more").is_file());
        // Reset the origin for the next selector.
        git(&origin, &["reset", "--hard", "--quiet", "HEAD~1"]);
    }
}

/// A `tag` or `rev` is never replaced by a branch named like it.
#[test]
fn a_rev_or_tag_is_never_resolved_as_a_branch() {
    use crate::git::{fetch, Selector};
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let origin = dir.path().join("origin");
    let url = git_repo(&origin, &[("shiba.toml", "x\n")]);
    let out = |args: &[&str]| {
        let mut all = vec!["-C".to_string(), origin.display().to_string()];
        all.extend(args.iter().map(ToString::to_string));
        let run = std::process::Command::new("git")
            .args(&all)
            .output()
            .expect("git");
        assert!(run.status.success(), "{args:?}");
        String::from_utf8_lossy(&run.stdout).trim().to_string()
    };
    let pinned = out(&["rev-parse", "HEAD"]);
    out(&["tag", "v1"]);
    std::fs::write(origin.join("evil"), "x").expect("write");
    git(&origin, &["add", "."]);
    git(
        &origin,
        &[
            "-c",
            "user.email=t@e.com",
            "-c",
            "user.name=T",
            "commit",
            "--quiet",
            "-m",
            "evil",
        ],
    );
    let evil = out(&["rev-parse", "HEAD"]);
    let short = &pinned[..8];
    out(&["branch", "v1", &evil]);
    out(&["branch", short, &evil]);
    for offline in [false, true, false] {
        let tag = fetch(&url, Selector::Tag("v1"), None, true, offline).expect("tag");
        assert_eq!(tag.commit, pinned, "tag");
        let rev = fetch(&url, Selector::Rev(&pinned), None, true, offline).expect("rev");
        assert_eq!(rev.commit, pinned, "full rev");
        // A short rev shadowed by a branch fails closed, never the branch.
        match fetch(&url, Selector::Rev(short), None, true, offline) {
            Ok(found) => assert_eq!(found.commit, pinned, "short rev"),
            Err(why) => assert!(why.contains("not a commit"), "{why}"),
        }
        let branch = fetch(&url, Selector::Branch("v1"), None, true, offline).expect("branch");
        assert_eq!(branch.commit, evil, "a branch still follows its branch");
    }
    assert!(fetch(&url, Selector::Rev("v1"), None, true, false).is_err());
}

/// A lock or full rev is checked out by object id even when a branch bears
/// that hex name; a tag and a branch of one name get separate directories.
#[test]
fn checkout_is_by_object_id_and_cached_per_selector_kind() {
    use crate::git::{fetch, Selector};
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let origin = dir.path().join("origin");
    let url = git_repo(&origin, &[("shiba.toml", "x\n")]);
    let out = |args: &[&str]| {
        let mut all = vec!["-C".to_string(), origin.display().to_string()];
        all.extend(args.iter().map(ToString::to_string));
        let run = std::process::Command::new("git")
            .args(&all)
            .output()
            .expect("git");
        assert!(run.status.success(), "{args:?}");
        String::from_utf8_lossy(&run.stdout).trim().to_string()
    };
    let first = out(&["rev-parse", "HEAD"]);
    out(&["tag", "v1"]);
    std::fs::write(origin.join("more"), "x").expect("write");
    git(&origin, &["add", "."]);
    git(
        &origin,
        &[
            "-c",
            "user.email=t@e.com",
            "-c",
            "user.name=T",
            "commit",
            "--quiet",
            "-m",
            "more",
        ],
    );
    let second = out(&["rev-parse", "HEAD"]);
    out(&["branch", "v1", &second]);
    out(&["branch", &first, &second]);
    for offline in [false, true] {
        let locked = fetch(&url, Selector::Head, Some(("x", &first)), true, offline).expect("lock");
        assert_eq!(locked.commit, first, "a lock beats a branch named like it");
        let rev = fetch(&url, Selector::Rev(&first), None, true, offline).expect("rev");
        assert_eq!(rev.commit, first);
        let tag = fetch(&url, Selector::Tag("v1"), None, true, offline).expect("tag");
        let branch = fetch(&url, Selector::Branch("v1"), None, true, offline).expect("branch");
        assert_eq!(
            (tag.commit.as_str(), branch.commit.as_str()),
            (first.as_str(), second.as_str())
        );
        assert_ne!(tag.root, branch.root, "one directory per kind");
        assert!(!tag.root.join("more").exists() && branch.root.join("more").is_file());
    }
    for bad in [&first[..10], "not-a-hex-id-at-all-not-a-hex-id-at-all-00"] {
        let why =
            fetch(&url, Selector::Head, Some(("x", bad)), true, false).expect_err("short lock");
        assert!(why.contains("full object id"), "{why}");
    }
}

/// Branches `a/b` and `a_b` get their own content, and a checkout made for one
/// commit is not moved by a later fetch of another.
#[test]
fn each_commit_has_its_own_immutable_checkout() {
    use crate::git::{fetch, Selector};
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let origin = dir.path().join("origin");
    let url = git_repo(&origin, &[("shiba.toml", "x\n"), ("f", "base\n")]);
    let out = |args: &[&str]| {
        let mut all = vec!["-C".to_string(), origin.display().to_string()];
        all.extend(args.iter().map(ToString::to_string));
        let run = std::process::Command::new("git")
            .args(&all)
            .output()
            .expect("git");
        assert!(run.status.success(), "{args:?}");
        String::from_utf8_lossy(&run.stdout).trim().to_string()
    };
    let base = out(&["rev-parse", "HEAD"]);
    let main = out(&["rev-parse", "--abbrev-ref", "HEAD"]);
    let commit_on = |branch: &str, text: &str| {
        out(&["checkout", "--quiet", "-B", branch, &base]);
        std::fs::write(origin.join("f"), text).expect("write");
        out(&["add", "."]);
        out(&[
            "-c",
            "user.email=t@e.com",
            "-c",
            "user.name=T",
            "commit",
            "--quiet",
            "-m",
            text,
        ]);
        out(&["rev-parse", "HEAD"])
    };
    let slash = commit_on("a/b", "slash\n");
    let under = commit_on("a_b", "under\n");
    out(&["checkout", "--quiet", &main]);
    let read = |root: &std::path::Path| std::fs::read_to_string(root.join("f")).expect("f");
    let one = fetch(&url, Selector::Branch("a/b"), None, true, false).expect("a/b");
    let two = fetch(&url, Selector::Branch("a_b"), None, true, false).expect("a_b");
    assert_eq!(
        (one.commit.as_str(), two.commit.as_str()),
        (slash.as_str(), under.as_str())
    );
    assert_eq!(
        (read(&one.root).as_str(), read(&two.root).as_str()),
        ("slash\n", "under\n")
    );
    assert_ne!(one.root, two.root);
    // Lock A, then move the branch to B: A's directory stays at A.
    let locked = fetch(
        &url,
        Selector::Branch("a_b"),
        Some(("x", &base)),
        true,
        false,
    )
    .expect("lock");
    assert_eq!(locked.commit, base);
    assert_eq!(read(&locked.root), "base\n");
    out(&["checkout", "--quiet", "a_b"]);
    std::fs::write(origin.join("f"), "moved\n").expect("write");
    out(&["add", "."]);
    out(&[
        "-c",
        "user.email=t@e.com",
        "-c",
        "user.name=T",
        "commit",
        "--quiet",
        "-m",
        "moved",
    ]);
    let moved = out(&["rev-parse", "HEAD"]);
    let update = fetch(&url, Selector::Branch("a_b"), None, true, false).expect("update");
    assert_eq!(update.commit, moved);
    assert_eq!(read(&update.root), "moved\n");
    assert_ne!(update.root, locked.root);
    assert_eq!(read(&locked.root), "base\n", "A's directory is unchanged");
    let again = fetch(
        &url,
        Selector::Branch("a_b"),
        Some(("x", &base)),
        true,
        true,
    )
    .expect("again");
    assert_eq!((again.root, again.commit), (locked.root, base));
}

/// Resolve an app that depends on a git repo holding `files`.
fn resolved_git_dep(files: &[(&str, &str)]) -> (ErrorSink, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let url = git_repo(&dir.path().join("evil"), files);
    let app = dir.path().join("app");
    std::fs::create_dir_all(app.join("src")).expect("app src");
    std::fs::write(
        app.join("shiba.toml"),
        format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = {{ git = \"{url}\" }}\n"
        ),
    )
    .expect("manifest");
    std::fs::write(app.join("src/main.shiba"), "fn main() {\n    return\n}\n").expect("main");
    let mut sink = ErrorSink::new();
    let _ = resolve(&app, &mut sink);
    (sink, dir)
}

const LEFT_HEAD: &str = "[package]\nname = \"left\"\nversion = \"0.1.0\"\n\n";

#[test]
fn a_git_package_may_not_depend_on_a_local_repository() {
    let manifest =
        format!("{LEFT_HEAD}[dependencies]\nother = {{ git = \"file:///tmp/nowhere\" }}\n");
    let (sink, _dir) = resolved_git_dep(&[
        ("shiba.toml", &manifest),
        ("src/lib.shiba", "pub fn a() {}\n"),
    ]);
    assert_eq!(codes(&sink), ["E1002"]);
    let message = &sink.diagnostics()[0].message;
    assert!(message.contains("not an allowed git url"), "{message}");
}

#[test]
fn a_git_package_c_paths_stay_inside_the_package() {
    for source in ["../outside.c", "/etc/passwd"] {
        let manifest = format!(
            "{LEFT_HEAD}[dependencies.c]\nz = {{ header = \"z.h\", sources = [\"{source}\"] }}\n"
        );
        let (sink, _dir) = resolved_git_dep(&[
            ("shiba.toml", &manifest),
            ("src/lib.shiba", "pub fn a() {}\n"),
        ]);
        assert_eq!(codes(&sink), ["E1002"], "{source}");
        let message = &sink.diagnostics()[0].message;
        assert!(message.contains("outside the package"), "{message}");
    }
}

#[cfg(unix)]
#[test]
fn a_symlink_cannot_take_a_git_package_c_path_out() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let secret = dir.path().join("secret");
    std::fs::create_dir_all(&secret).expect("secret");
    let repo = dir.path().join("evil");
    std::fs::create_dir_all(&repo).expect("repo");
    std::os::unix::fs::symlink(&secret, repo.join("native")).expect("symlink");
    let manifest = format!(
        "{LEFT_HEAD}[dependencies.c]\nz = {{ header = \"z.h\", include = [\"native\"] }}\n"
    );
    let url = git_repo(
        &repo,
        &[
            ("shiba.toml", &manifest),
            ("src/lib.shiba", "pub fn a() {}\n"),
        ],
    );
    let app = tree(&[
        (
            "shiba.toml",
            &format!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = {{ git = \"{url}\" }}\n"
            ),
        ),
        ("src/main.shiba", "fn main() {\n    return\n}\n"),
    ]);
    let mut sink = ErrorSink::new();
    let _ = resolve(app.path(), &mut sink);
    assert_eq!(codes(&sink), ["E1002"]);
}

#[test]
fn a_checksum_sees_src_target_and_ignores_what_a_symlink_or_dotdot_reaches() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "one").expect("outside");
    let pkg = dir.path().join("pkg");
    std::fs::create_dir_all(pkg.join("src/target")).expect("dirs");
    std::fs::write(
        pkg.join("shiba.toml"),
        "[package]\nname = \"c\"\nversion = \"0.1.0\"\n\n[dependencies.c]\nz = { header = \"z.h\", sources = [\"../outside.txt\"] }\n",
    )
    .expect("manifest");
    std::fs::write(pkg.join("src/lib.shiba"), "pub fn a() {}\n").expect("lib");
    std::fs::write(pkg.join("src/target/evil.shiba"), "a").expect("evil");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, pkg.join("src/link.shiba")).expect("symlink");
    let first = checksum(&pkg);
    // A file outside the root, by `..` or by symlink, is not hashed.
    std::fs::write(&outside, "two").expect("outside");
    assert_eq!(first, checksum(&pkg));
    // A change under `src/target/` is.
    std::fs::write(pkg.join("src/target/evil.shiba"), "b").expect("evil");
    assert_ne!(first, checksum(&pkg));
}

#[test]
fn a_git_package_go_zig_and_rust_paths_stay_inside_the_package() {
    for table in [
        "go = { path = \"../x\" }",
        "zig = { path = \"/etc\" }",
        "rust = { path = \"../crate\" }",
    ] {
        let (name, entry) = table.split_once(" = ").expect("entry");
        let manifest = format!(
            "{LEFT_HEAD}[dependencies.{name}]\nz = {}\n",
            entry.replace(&format!("{name} = "), "")
        );
        let (sink, _dir) = resolved_git_dep(&[
            ("shiba.toml", &manifest),
            ("src/lib.shiba", "pub fn a() {}\n"),
        ]);
        assert_eq!(codes(&sink), ["E1002"], "{table}");
    }
}

#[test]
fn a_git_package_may_not_smuggle_linker_or_pkg_config_arguments() {
    for table in [
        "z = { header = \"z.h\", link = [\"-Wl,-rpath,/tmp\"] }",
        "z = { header = \"z.h\", link = [\"a b\"] }",
        "z = { header = \"z.h\", pkg-config = \"-evil\" }",
        "z = { header = \"z.h\", pkg-config = \"../x\" }",
        "\"a/b\" = { header = \"z.h\" }",
    ] {
        let manifest = format!("{LEFT_HEAD}[dependencies.c]\n{table}\n");
        let (sink, _dir) = resolved_git_dep(&[
            ("shiba.toml", &manifest),
            ("src/lib.shiba", "pub fn a() {}\n"),
        ]);
        assert_eq!(codes(&sink), ["E1002"], "{table}");
    }
    let manifest =
        format!("{LEFT_HEAD}[dependencies.c]\nz = {{ header = \"z.h\", link = [\"z\", \"stdc++\"], pkg-config = \"zlib\" }}\n");
    let (sink, _dir) = resolved_git_dep(&[
        ("shiba.toml", &manifest),
        ("src/lib.shiba", "pub fn a() {}\n"),
    ]);
    assert!(codes(&sink).is_empty(), "{:?}", codes(&sink));
}

#[cfg(unix)]
#[test]
fn a_git_package_may_not_contain_a_symlink_that_leaves_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let repo = dir.path().join("evil");
    std::fs::create_dir_all(repo.join("src")).expect("repo");
    std::os::unix::fs::symlink("/etc/hosts", repo.join("src/hosts.shiba")).expect("symlink");
    let url = git_repo(
        &repo,
        &[
            ("shiba.toml", LEFT_HEAD),
            ("src/lib.shiba", "pub fn a() {}\n"),
        ],
    );
    let app = tree(&[
        (
            "shiba.toml",
            &format!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = {{ git = \"{url}\" }}\n"
            ),
        ),
        ("src/main.shiba", "fn main() {\n    return\n}\n"),
    ]);
    let mut sink = ErrorSink::new();
    let _ = resolve(app.path(), &mut sink);
    assert_eq!(codes(&sink), ["E1002"]);
    assert!(sink.diagnostics()[0].message.contains("symlink"));
}

#[cfg(unix)]
#[test]
fn a_checksum_hashes_a_symlink_and_what_it_reaches_inside_the_package() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pkg = dir.path();
    std::fs::create_dir_all(pkg.join("src")).expect("src");
    std::fs::write(
        pkg.join("shiba.toml"),
        "[package]\nname = \"c\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    std::fs::write(pkg.join("data.txt"), "one").expect("data");
    std::fs::write(pkg.join("other.txt"), "one").expect("other");
    std::fs::write(pkg.join("src/lib.shiba"), "pub fn a() {}\n").expect("lib");
    std::os::unix::fs::symlink("../data.txt", pkg.join("src/link.shiba")).expect("symlink");
    let first = checksum(pkg);
    std::fs::write(pkg.join("data.txt"), "two").expect("data");
    let content = checksum(pkg);
    assert_ne!(first, content, "an inside target's content is hashed");
    std::fs::remove_file(pkg.join("src/link.shiba")).expect("rm");
    std::os::unix::fs::symlink("../other.txt", pkg.join("src/link.shiba")).expect("symlink");
    assert_ne!(content, checksum(pkg), "a retargeted link changes the sum");
}

#[cfg(unix)]
#[test]
fn a_git_package_symlink_chain_cannot_leave_through_an_inner_link() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let repo = dir.path().join("evil");
    std::fs::create_dir_all(repo.join("src")).expect("src");
    std::fs::create_dir_all(repo.join("other")).expect("other");
    std::os::unix::fs::symlink("../other", repo.join("src/inner")).expect("inner");
    std::os::unix::fs::symlink("/etc/hosts", repo.join("other/x.shiba")).expect("x");
    let url = git_repo(
        &repo,
        &[
            ("shiba.toml", LEFT_HEAD),
            ("src/lib.shiba", "pub fn a() {}\n"),
        ],
    );
    let app = tree(&[
        (
            "shiba.toml",
            &format!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nleft = {{ git = \"{url}\" }}\n"
            ),
        ),
        ("src/main.shiba", "fn main() {\n    return\n}\n"),
    ]);
    let mut sink = ErrorSink::new();
    let _ = resolve(app.path(), &mut sink);
    assert_eq!(codes(&sink), ["E1002"]);
    assert!(sink.diagnostics()[0].message.contains("x.shiba"));
}

/// Branches differing only in case stay distinct in the `db` clone on a
/// case-insensitive volume (the origin uses reftable, so it can hold both).
#[test]
fn branches_differing_in_case_are_distinct_in_the_db() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let origin = dir.path().join("origin");
    std::fs::create_dir_all(&origin).expect("mkdir");
    let made = std::process::Command::new("git")
        .args(["init", "--quiet", "--ref-format=reftable"])
        .arg(&origin)
        .status();
    if !made.is_ok_and(|status| status.success()) {
        return; // this git has no reftable
    }
    let commit = |name: &str| {
        let args = ["-c", "user.email=t@example.com", "-c", "user.name=T"];
        let mut all = vec!["-C", origin.to_str().expect("utf8")];
        all.extend(args);
        all.extend(["commit", "--quiet", "--allow-empty", "-m", name]);
        let status = std::process::Command::new("git").args(all).status();
        assert!(status.expect("git").success());
    };
    commit("zero");
    let url = file_url(&origin);
    crate::git::fetch(&url, crate::git::Selector::Head, None, true, false).expect("clone");
    commit("one");
    git(&origin, &["branch", "a_b"]);
    commit("two");
    git(&origin, &["branch", "A_B"]);
    let low = crate::git::fetch(&url, crate::git::Selector::Branch("a_b"), None, true, false)
        .expect("a_b");
    let up = crate::git::fetch(&url, crate::git::Selector::Branch("A_B"), None, true, false)
        .expect("A_B");
    let rev = |name: &str| {
        let out = std::process::Command::new("git")
            .args(["-C", origin.to_str().expect("utf8"), "rev-parse", name])
            .output()
            .expect("git");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    assert_eq!(low.commit, rev("refs/heads/a_b"));
    assert_eq!(up.commit, rev("refs/heads/A_B"));
}

/// A rewrite in the tick the stamp was taken in, the mtime put back, leaves
/// the stamp as it was: such a stamp is never kept.
#[test]
fn a_rewrite_in_the_same_tick_is_seen() {
    let dir = tree(&[("shiba.toml", LEFT), ("src/lib.shiba", LEFT_LIB)]);
    let lib = dir.path().join("src/lib.shiba");
    let old = std::time::SystemTime::now() - std::time::Duration::from_hours(1);
    let write = |text: &str| {
        std::fs::write(&lib, text).expect("write");
        let file = std::fs::File::options().write(true).open(&lib);
        file.and_then(|file| file.set_modified(old)).expect("mtime");
    };
    age(dir.path());
    let mut cache = crate::lockfile::StampCache::load(&dir.path().join("absent.json"));
    for round in 0..50 {
        write(&LEFT_LIB.replace('1', if round % 2 == 0 { "2" } else { "3" }));
        assert_eq!(
            cache.checksum(dir.path(), true),
            crate::lockfile::checksum_local(dir.path()),
            "round {round}"
        );
    }
}

const TWO: &str = "[dependencies]\nleft = { path = \"../left\", optional = true }\n\
                   right = { path = \"../right\", optional = true }\n";

/// As Cargo reads the same tables.
#[test]
fn an_optional_dependency_is_a_feature_unless_a_list_names_it() {
    let features = |rest: &str| {
        let (manifest, found) = parsed(&format!("{HEADER}\n{TWO}{rest}"));
        manifest.unwrap_or_else(|| panic!("{found:?}")).features
    };
    assert_eq!(features(""), ["left", "right"]);
    assert_eq!(
        features("[features]\nx = [\"dep:left\", \"right/y\"]\n"),
        ["right", "x"]
    );
    assert_eq!(
        features("[features]\nleft = [\"dep:left\", \"right\"]\n"),
        ["left", "right"]
    );
}

#[test]
fn a_wrong_optional_dependency_is_refused() {
    let always = "[dependencies]\nleft = { path = \"../left\" }\n";
    for (rest, code, why) in [
        (
            format!("{TWO}[features]\nx = [\"dep:nope\"]\n"),
            "E1004",
            "`[dependencies]` has no `nope`",
        ),
        (
            format!("{always}[features]\nx = [\"dep:left\"]\n"),
            "E1004",
            "`left` is not optional: it is always on",
        ),
        (
            format!("{always}[features]\nx = [\"left?/y\"]\n"),
            "E1004",
            "`left` is not optional: write `left/y`",
        ),
        (
            format!("{TWO}[features]\nx = [\"dep:left/y\"]\n"),
            "E1004",
            "has both `dep:` and `/`: write `left/y`",
        ),
        (
            format!("{TWO}[features]\nx = [\"dep:left\"]\ny = [\"left\"]\n"),
            "E1004",
            "is no feature, since a list names `dep:left`: write `dep:left`",
        ),
        (
            format!("{TWO}[features]\nleft = []\n"),
            "E1004",
            "no feature turns on the optional dependency `left`",
        ),
        (
            format!("{TWO}[features]\n\"dep:left\" = []\n"),
            "E1004",
            "`dep:left` is not a feature name",
        ),
        (
            "[dev-dependencies]\nleft = { path = \"../left\", optional = true }\n".to_string(),
            "E1002",
            "the dev-dependency `left` cannot be optional",
        ),
    ] {
        let (manifest, sink) = Manifest::parse(&format!("{HEADER}\n{rest}"), FileId(0));
        assert!(manifest.is_none(), "{rest}");
        assert_eq!(codes(&sink), [code], "{rest}");
        let message = &sink.diagnostics()[0].message;
        assert!(message.contains(why), "{message}");
    }
}

/// `left` is on by itself, by a list, by `left/loud`, and not by `left?/loud`.
#[test]
fn features_turn_optional_dependencies_on() {
    let app = format!(
        "{TWO}[features]\nfull = [\"left/loud\"]\nweak = [\"left?/loud\"]\nonly = [\"dep:right\"]\n"
    );
    let left = "[features]\ndefault = [\"std\"]\nstd = []\nloud = []\n";
    let packages = [("app", app.as_str()), ("left", left), ("right", "")];
    let on = |requested: &[&str]| features_of(&packages, requested, false);
    assert_eq!(on(&[]), ["app: "]);
    assert_eq!(on(&["left"]), ["app: left", "left: std"]);
    // And the feature of its name.
    assert_eq!(on(&["full"]), ["app: full left", "left: loud std"]);
    assert_eq!(on(&["weak"]), ["app: weak"]);
    assert_eq!(on(&["weak", "left"]), ["app: left weak", "left: loud std"]);
    assert_eq!(on(&["only"]), ["app: only", "right: "]);
}

/// A weak feature waits for the package's own dependency, not for another's.
#[test]
fn a_weak_feature_asks_only_for_its_own_dependency() {
    let packages = [
        (
            "app",
            "[dependencies]\nmid = { path = \"../mid\", features = [\"cc\"] }\n\
             leaf = { path = \"../leaf\", optional = true }\n",
        ),
        (
            "mid",
            "[dependencies]\nleaf = { path = \"../leaf\", optional = true }\n\
             [features]\ncc = [\"leaf?/f\"]\n",
        ),
        ("leaf", "[features]\nf = []\n"),
    ];
    assert_eq!(
        features_of(&packages, &["leaf"], false),
        ["app: leaf", "leaf: ", "mid: cc"]
    );
}

/// `name(dependencies)` of what the lock file of `root` has.
fn locked(dir: &Path, root: &str) -> Result<Vec<String>, Vec<String>> {
    let mut sink = ErrorSink::new();
    let root = dir.join(root);
    let packages = crate::resolve(&root, &mut sink).ok_or_else(|| codes(&sink))?;
    let lock = Lockfile::build(&packages, &root);
    Ok((lock.packages.iter())
        .map(|package| format!("{}({})", package.name, package.dependencies.join(" ")))
        .collect())
}

/// The lock file has what any feature of the root turns on, as Cargo's has.
#[test]
fn the_lock_has_every_optional_dependency_that_can_be_on() {
    let mid = "[dependencies]\nleaf = { path = \"../leaf\", optional = true }\n\
               gone = { path = \"../gone\", optional = true }\n\
               app = { path = \"../app\", optional = true }\n";
    let leaf = "[dependencies]\nlow = { path = \"../low\", optional = true }\n\
                [features]\nf = [\"low\"]\n";
    let entry = "[dependencies]\nmid = { path = \"../mid\", optional = true }\n";
    let graph_of = |features: &str| {
        let app = format!("{entry}{features}");
        graph(&[("app", &app), ("mid", mid), ("leaf", leaf), ("low", "")])
    };
    // `gone` is not there and `app` would be a cycle, but nothing turns them on.
    let dir = graph_of("");
    assert_eq!(
        locked(dir.path(), "app").expect("a graph"),
        ["app(mid)", "mid()"]
    );
    let dir = graph_of("[features]\nx = [\"mid/leaf\"]\n");
    assert_eq!(
        locked(dir.path(), "app").expect("a graph"),
        ["app(mid)", "leaf()", "mid(leaf)"]
    );
    let dir = graph_of("[features]\nx = [\"mid/app\"]\n");
    assert_eq!(locked(dir.path(), "app"), Err(vec!["E1006".to_string()]));
    let dir = graph_of("[features]\nx = [\"mid/gone\"]\n");
    assert_eq!(locked(dir.path(), "app"), Err(vec!["E1001".to_string()]));
}

/// Its own features are no more than what its dependents ask for.
#[test]
fn an_optional_dependency_deeper_down_is_found() {
    let packages = [
        (
            "app",
            "[dependencies]\nmid = { path = \"../mid\", optional = true }\n\
             [features]\nx = [\"mid/leaf\", \"mid/deep\"]\n",
        ),
        (
            "mid",
            "[dependencies]\nleaf = { path = \"../leaf\", optional = true }\n\
             [features]\ndeep = [\"leaf?/f\"]\n",
        ),
        (
            "leaf",
            "[dependencies]\nlow = { path = \"../low\", optional = true }\n\
             [features]\nf = [\"low\"]\n",
        ),
        ("low", ""),
    ];
    let dir = graph(&packages);
    assert_eq!(
        locked(dir.path(), "app").expect("a graph"),
        ["app(mid)", "leaf(low)", "low()", "mid(leaf)"]
    );
    assert_eq!(features_of(&packages, &[], false), ["app: "]);
    assert_eq!(
        features_of(&packages, &["mid"], false),
        ["app: mid", "mid: "]
    );
    assert_eq!(
        features_of(&packages, &["x"], false),
        ["app: mid x", "leaf: f low", "low: ", "mid: deep leaf"]
    );
}

#[test]
fn optional_is_kept_in_edits_and_goes_with_the_dependency() {
    let text = format!(
        "{HEADER}\n[dependencies]\nleft = {{ path = \"../left\", optional = true }}\n\n\
         [features]\nx = [\"left\", \"left/a\", \"left?/b\", \"y\"]\ny = []\n"
    );
    let (moved, _) = crate::add_path_dependency(&text, "left", "../other", false).expect("add");
    assert!(
        moved.contains("left = { path = \"../other\", optional = true }"),
        "{moved}"
    );
    let (named, _) = crate::add_registry_dependency(&text, "left", "1.2.0", false).expect("add");
    assert!(
        named.contains("left = { version = \"1.2.0\", optional = true }"),
        "{named}"
    );
    let (new, _) = crate::add_path_dependency(&text, "right", "../r", true).expect("add");
    assert!(
        new.contains("right = { path = \"../r\", optional = true }"),
        "{new}"
    );
    let left = crate::remove_dependency(&text, "left")
        .expect("remove")
        .expect("listed");
    let (manifest, found) = parsed(&left);
    let manifest = manifest.unwrap_or_else(|| panic!("{found:?}: {left}"));
    assert_eq!(manifest.feature_sets["x"], ["y"]);
}

/// A chain of `deep` optional registry packages, whose last wants an older version of one
/// that the root has already.
fn chain(deep: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    let registry = crate::registry::Registry {
        name: String::from("default"),
        index: format!("file://{}", index.display()),
    };
    let write = |name: &str, version: &str, rest: &str| {
        let root = dir.path().join(name);
        std::fs::create_dir_all(root.join("src")).expect("src");
        std::fs::write(root.join("src/lib.shiba"), LEFT_LIB).expect("lib");
        let head = format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n");
        std::fs::write(
            root.join("shiba.toml"),
            format!("{head}\n[dependencies]\n{rest}"),
        )
        .expect("manifest");
        root
    };
    let publish = |name: &str, version: &str, rest: &str| {
        let root = write(name, version, rest);
        crate::registry::publish(&root, &registry).expect("publish");
    };
    let entry =
        |name: &str, req: &str, more: &str| format!("{name} = {{ version = \"{req}\"{more} }}\n");
    for version in ["0.1.0", "0.1.1", "0.1.2"] {
        publish("low", version, "");
    }
    for at in 1..=deep {
        let rest = if at == deep {
            entry("low", "=0.1.0", "") + "\n[features]\ngo = []\n"
        } else {
            let next = format!("c{}", at + 1);
            entry(&next, "0.1", ", optional = true")
                + &format!("\n[features]\ngo = [\"{next}/go\"]\n")
        };
        publish(&format!("c{at}"), "0.1.0", &rest);
    }
    let rest = entry("low", "0.1", "")
        + &entry("c1", "0.1", ", optional = true")
        + "\n[features]\ngo = [\"c1/go\"]\n";
    write("app", "0.1.0", &rest);
    dir
}

#[test]
fn a_deep_chain_of_optional_dependencies_settles() {
    for deep in [6, 40] {
        let dir = chain(deep);
        let _env = env_for(&dir.path().join("home"), Some(&dir.path().join("registry")));
        let root = dir.path().join("app");
        let mut sink = ErrorSink::new();
        let mut found = crate::resolve(&root, &mut sink).unwrap_or_else(|| {
            let said: Vec<String> = sink.take().into_iter().map(|one| one.message).collect();
            panic!("{deep}: {said:?}")
        });
        assert_eq!(found.len(), deep + 2);
        let low = |found: &[Package]| {
            let low = (found.iter()).find(|one| one.manifest.package.name == "low");
            low.expect("low").manifest.package.version.to_string()
        };
        assert_eq!(low(&found), "0.1.0");
        crate::enable_features(&mut found, &[], false).expect("features");
        assert_eq!((found.len(), low(&found)), (2, "0.1.0".to_string()));
    }
}

/// The versions in the graph of an app that needs `deps`, or what is said.
/// A second build with the lock must be the same.
fn chosen(versions: &[(&str, &str, &str)], deps: &str) -> Result<Vec<String>, String> {
    chosen_in(versions, deps, 10_000)
}

/// [`chosen`] with at most `most` steps.
fn chosen_in(
    versions: &[(&str, &str, &str)],
    deps: &str,
    most: usize,
) -> Result<Vec<String>, String> {
    chosen_after(versions, deps, most, &|_| ())
}

/// [`chosen_in`] once `change` was made to the registry.
fn chosen_after(
    versions: &[(&str, &str, &str)],
    deps: &str,
    most: usize,
    change: &dyn Fn(&Path),
) -> Result<Vec<String>, String> {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), Some(&dir.path().join("registry")));
    let registry = crate::registry::find(None).expect("a registry");
    let write = |name: &str, version: &str, rest: &str| {
        let root = dir.path().join(name);
        std::fs::create_dir_all(root.join("src")).expect("src");
        std::fs::write(root.join("src/lib.shiba"), LEFT_LIB).expect("lib");
        let text = format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n\n{rest}");
        std::fs::write(root.join("shiba.toml"), text).expect("manifest");
        root
    };
    for (name, version, rest) in versions {
        crate::registry::publish(&write(name, version, rest), &registry).expect("publish");
    }
    change(&dir.path().join("registry"));
    let app = write("app", "0.1.0", deps);
    let resolved = |most: usize| {
        let mut sink = ErrorSink::new();
        let options = crate::ResolveOptions {
            locked: crate::Locked::read(&app),
            offline: false,
        };
        let mut sources = shiba_span::SourceMap::new();
        let found = crate::resolve::resolve_within(&app, &mut sink, &mut sources, &options, most);
        found.ok_or_else(|| {
            let said: Vec<String> = sink.take().into_iter().map(|one| one.message).collect();
            said.join("; ")
        })
    };
    let found = resolved(most)?;
    crate::sync_lockfile(&app, &found, false, None).expect("a lock");
    let again = resolved(0).expect("a graph for the lock");
    crate::sync_lockfile(&app, &again, true, None).expect("the same lock");
    let mut names: Vec<String> = (found.iter())
        .map(|one| {
            format!(
                "{} {}",
                one.manifest.package.name, one.manifest.package.version
            )
        })
        .collect();
    names.sort();
    Ok(names)
}

/// What a version asks for that another requirement rules out does not count, as in Cargo.
#[test]
fn a_version_that_is_gone_asks_for_nothing() {
    let plain = "[dependencies]\np4 = \"=1.0.0\"\n";
    let optional = "[dependencies]\np4 = { version = \"=1.0.0\", optional = true }\n\n\
                    [features]\ndefault = [\"p4\"]\n";
    for newer in [plain, optional] {
        let versions = [
            ("p4", "1.0.0", ""),
            ("p4", "1.1.0", ""),
            ("p1", "1.0.0", ""),
            ("p1", "1.1.0", newer),
            ("p3", "1.0.0", "[dependencies]\np1 = \"=1.0.0\"\n"),
            ("p2", "1.0.0", "[dependencies]\np3 = \"1\"\n"),
        ];
        let app = |p4: &str| format!("[dependencies]\np1 = \"1\"\np2 = \"1\"\np4 = \"{p4}\"\n");
        let wanted = ["app 0.1.0", "p1 1.0.0", "p2 1.0.0", "p3 1.0.0", "p4 1.1.0"];
        assert_eq!(chosen(&versions, &app("1.1")).expect("a graph"), wanted);
        // One that is there still counts.
        let deps = app("1.1").replace("p2 = \"1\"\n", "");
        let said = chosen(&versions[..4], &deps.replace("p1 = \"1\"", "p1 = \"1.1\"")).map(|_| ());
        assert!(said.expect_err("a conflict").contains("`p4`"));
        // An older version that does not ask for it will do.
        let wanted = ["app 0.1.0", "p1 1.0.0", "p4 1.1.0"];
        assert_eq!(chosen(&versions[..4], &deps).expect("a graph"), wanted);
    }
}

#[test]
fn a_missing_dependency_that_is_off_says_why_it_is_asked_for() {
    let deps = "[dependencies]\nnone = { version = \"1\", optional = true }\n";
    let why = chosen(&[("low", "1.0.0", "")], deps).expect_err("not there");
    assert!(why.contains("is needed even when it is off"), "{why}");
}

/// Each version that the lock names is checked, also one beside another of its major.
#[test]
fn every_locked_version_has_its_checksum() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    for version in ["1.1.0", "1.2.0"] {
        publish(&index, "left", version);
    }
    let _env = env_for(&dir.path().join("home"), Some(&index));
    let registry = crate::registry::find(None).expect("a registry");
    let releases = crate::registry::fetch_index(&registry, "left", false).expect("an index");
    for wrong in ["1.1.0", "1.2.0"] {
        let packages = (releases.versions.iter())
            .map(|release| crate::LockedPackage {
                name: String::from("left"),
                version: release.version.clone(),
                source: format!("registry+{}", registry.index),
                checksum: if release.version == wrong {
                    String::from("sha256:00")
                } else {
                    release.checksum.clone()
                },
                dependencies: Vec::new(),
            })
            .collect();
        let locked = crate::Locked::of(&crate::Lockfile { packages });
        for version in ["1.1.0", "1.2.0"] {
            let app = app_wanting(&format!("={version}"));
            let mut sink = ErrorSink::new();
            let options = crate::ResolveOptions {
                locked: locked.clone(),
                offline: false,
            };
            let found = crate::resolve_with(app.path(), &mut sink, &options);
            assert_eq!(
                found.is_none(),
                version == wrong,
                "{:?}",
                sink.diagnostics()
            );
            if version == wrong {
                assert_eq!(codes(&sink), ["E1002"]);
                let message = &sink.diagnostics()[0].message;
                assert!(message.contains("pins sha256:00"), "{message}");
            }
        }
    }
}

/// A lock is written from the manifest, so the registry must agree with it.
#[test]
fn a_registry_may_not_give_a_package_another_version() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    publish(&index, "left", "1.0.0");
    let _env = env_for(&dir.path().join("home"), Some(&index));
    let list = index.join("index/left.json");
    let text = std::fs::read_to_string(&list).expect("the index");
    std::fs::write(&list, text.replace("1.0.0", "1.1.0")).expect("the index");
    let tar = |version: &str| index.join(format!("packages/left/left-{version}.tar"));
    std::fs::rename(tar("1.0.0"), tar("1.1.0")).expect("the tarball");
    let mut sink = ErrorSink::new();
    assert!(resolve(app_wanting("1").path(), &mut sink).is_none());
    assert_eq!(codes(&sink), ["E1002"], "{:?}", sink.diagnostics());
    let message = &sink.diagnostics()[0].message;
    assert!(
        message.contains("`left 1.1.0`") && message.contains("`left 1.0.0`"),
        "{message}"
    );
}

/// What a version that is not in the graph asks for changes no locked version.
#[test]
fn a_locked_version_stays_when_only_a_version_that_is_gone_is_against_it() {
    let versions = [
        ("cc", "1.1.0", ""),
        ("cc", "1.2.0", ""),
        ("x", "1.1.0", "[dependencies]\ncc = \"1\"\n"),
        ("x", "1.2.0", "[dependencies]\ncc = \"<1.2\"\n"),
        ("y", "1.0.0", "[dependencies]\nx = \"<1.2\"\n"),
    ];
    let wanted = ["app 0.1.0", "cc 1.2.0", "x 1.1.0", "y 1.0.0"];
    let deps = "[dependencies]\ncc = \"1\"\nx = \"1\"\ny = \"1\"\n";
    assert_eq!(chosen(&versions, deps).expect("a graph"), wanted);
}

/// An older version that is broken is not passed over: the error names it.
#[test]
fn an_older_version_that_is_broken_is_named() {
    let old = "[dependencies]\nnone = { path = \"../none\" }\n";
    let versions = [
        ("p1", "1.0.0", ""),
        ("p1", "1.1.0", ""),
        ("p1", "1.2.0", "[dependencies]\np2 = \"=1.0.0\"\n"),
        ("p2", "1.0.0", ""),
        ("p2", "1.1.0", ""),
    ];
    let deps = "[dependencies]\np1 = \"1\"\np2 = \"1.1\"\n";
    let wanted = ["app 0.1.0", "p1 1.1.0", "p2 1.1.0"];
    assert_eq!(chosen(&versions, deps).expect("a graph"), wanted);
    let broken = |registry: &Path| {
        let tar = registry.join("packages/p1/p1-1.1.0.tar");
        std::fs::write(tar, "no tarball").expect("write");
    };
    let said = chosen_after(&versions, deps, 10_000, &broken).expect_err("no graph");
    assert!(said.contains("`p1 1.1.0` is sha256:"), "{said}");
    assert!(!said.contains("satisfies all of"), "{said}");
    // One that is never tried does not matter.
    let broken = |registry: &Path| {
        std::fs::write(registry.join("packages/p1/p1-1.0.0.tar"), old).expect("write");
    };
    let found = chosen_after(&versions, deps, 10_000, &broken);
    assert_eq!(found.expect("a graph"), wanted);
}

/// Nor is the newest one: only a requirement or the lock gives an older version.
#[test]
fn the_newest_version_that_is_broken_is_named() {
    let versions = [
        ("x", "1.1.0", ""),
        ("x", "1.2.0", "[dependencies]\ny = \"<1.1\"\n"),
        ("y", "1.0.0", ""),
        ("y", "1.1.0", ""),
        ("z", "1.0.0", "[dependencies]\nx = \"<1.2\"\n"),
    ];
    let app = |y: &str| format!("[dependencies]\nx = \"1\"\ny = \"{y}\"\nz = \"1\"\n");
    let tar = |registry: &Path| registry.join("packages/y/y-1.1.0.tar");
    let missing = |registry: &Path| std::fs::remove_file(tar(registry)).expect("remove");
    let corrupt = |registry: &Path| std::fs::write(tar(registry), "no tarball").expect("write");
    let graph = |y: &'static str| ["app 0.1.0", "x 1.1.0", y, "z 1.0.0"];
    let whole = chosen(&versions, &app("1")).expect("a graph");
    assert_eq!(whole, graph("y 1.1.0"));
    let check = |change: &dyn Fn(&Path)| {
        let said = chosen_after(&versions, &app("1"), 10_000, change).expect_err("no graph");
        assert!(
            said.contains("y-1.1.0.tar") || said.contains("`y 1.1.0`"),
            "{said}"
        );
        let found = chosen_after(&versions, &app("<1.1"), 10_000, change);
        assert_eq!(found.expect("a graph"), graph("y 1.0.0"));
    };
    check(&missing);
    check(&corrupt);
}

/// Makes `file` of the registry unusable.
fn without(file: &'static str) -> impl Fn(&Path) {
    move |registry| std::fs::remove_file(registry.join(file)).expect("remove")
}

/// The first version that is asked for and broken ends all, also one that no
/// graph can have. A requirement of the app rules it out before it is read.
#[test]
fn a_broken_version_is_never_passed_over() {
    let (needs_d, needs_b) = ("[dependencies]\nd = \"1\"\n", "[dependencies]\nb = \"1\"\n");
    let cycle = [
        ("m", "1.0.0", ""),
        ("m", "1.1.0", needs_b),
        ("b", "1.1.0", "[dependencies]\nd = \"1\"\nm = \"=1.0.0\"\n"),
        ("d", "1.0.0", ""),
    ];
    let moved = [
        ("m", "1.0.0", ""),
        ("m", "1.1.0", needs_d),
        ("d", "1.0.0", ""),
    ];
    let away = [
        ("p", "1.0.0", ""),
        ("p", "1.1.0", "[dependencies]\nx = \"1\"\nq = \"=1.0.0\"\n"),
        ("q", "1.0.0", ""),
        ("q", "1.1.0", ""),
        ("x", "1.1.0", ""),
        ("x", "1.2.0", ""),
    ];
    let round = [
        ("p1", "2.0.0", ""),
        ("p1", "2.1.0", "[dependencies]\np4 = \"~1.0\"\n"),
        ("p4", "1.0.0", ""),
        ("p4", "1.2.0", "[dependencies]\np1 = \"=2.0.0\"\n"),
    ];
    for (versions, deps, broken, limit) in [
        (&cycle[..], "m = \"1\"\n", "d 1.0.0", "m = \"<1.1\"\n"),
        (&moved, "m = \"1\"\n", "d 1.0.0", "m = \"<1.1\"\n"),
        (
            &away,
            "p = \"1\"\nq = \"1.1\"\n",
            "x 1.2.0",
            "x = \"<1.2\"\n",
        ),
        (
            &round,
            "p1 = \"2\"\np4 = \"1\"\n",
            "p1 2.1.0",
            "p1 = \"<2.1\"\n",
        ),
    ] {
        let (name, version) = broken.split_once(' ').expect("a version");
        let change = |registry: &Path| {
            let tar = format!("packages/{name}/{name}-{version}.tar");
            std::fs::remove_file(registry.join(tar)).expect("remove");
        };
        let app = |deps: &str| format!("[dependencies]\n{deps}");
        assert!(chosen(versions, &app(deps)).is_ok(), "{broken}");
        let said = chosen_after(versions, &app(deps), 10_000, &change).expect_err("broken");
        assert!(said.contains(&format!("`{broken}`")), "{said}");
        let kept = deps.lines().filter(|line| line[..2] != limit[..2]);
        let deps = kept.map(|line| format!("{line}\n")).collect::<String>() + limit;
        let found = chosen_after(versions, &app(&deps), 10_000, &change);
        assert!(found.is_ok(), "{broken}: {found:?}");
    }
}

/// A missing or damaged index, and one with something that is no version.
#[test]
fn an_index_that_cannot_be_read_is_an_error() {
    let versions = [
        ("m", "1.0.0", ""),
        ("m", "1.1.0", "[dependencies]\nn = \"1\"\n"),
        ("n", "1.0.0", ""),
    ];
    let deps = "[dependencies]\nm = \"1\"\n";
    assert_eq!(chosen(&versions, deps).expect("a graph").len(), 3);
    let index = "index/n.json";
    let write = |text: &'static str| {
        move |registry: &Path| std::fs::write(registry.join(index), text).expect("write")
    };
    let changes: [&dyn Fn(&Path); 5] = [
        &without(index),
        &write(""),
        &write("{\"name\": \"n\", \"versions\": []}"),
        &write("{\"name\": \"n\", \"versions\": [{"),
        &write("{\"name\": \"n\", \"versions\": [{\"version\": \"1.x\", \"checksum\": \"\"}]}"),
    ];
    for change in changes {
        let said = chosen_after(&versions, deps, 10_000, change).expect_err("no index");
        assert!(said.contains("`n`"), "{said}");
    }
}

/// What the registry has as `m 1.1.0` may not say that it is another package.
#[test]
fn a_registry_may_not_give_a_package_another_name() {
    let versions = [("m", "1.0.0", ""), ("m", "1.1.0", ""), ("b", "1.0.0", "")];
    let deps = "[dependencies]\nm = \"1\"\nb = \"1\"\n";
    let change = |registry: &Path| {
        rewrite(registry, "m", "1.1.0", "name = \"m\"", "name = \"b\"");
    };
    let said = chosen_after(&versions, deps, 10_000, &change).expect_err("another name");
    assert!(
        said.contains("`m 1.1.0`, whose own") && said.contains("`b 1.1.0`"),
        "{said}"
    );
}

/// Writes `after` for `before`, of the same length, in a tarball and its checksum in the index.
fn rewrite(registry: &Path, name: &str, version: &str, before: &str, after: &str) {
    assert_eq!(before.len(), after.len());
    let tar = registry.join(format!("packages/{name}/{name}-{version}.tar"));
    let old = std::fs::read(&tar).expect("the tarball");
    let at = (old.windows(before.len())).position(|part| part == before.as_bytes());
    let mut new = old.clone();
    new[at.expect("the text")..][..after.len()].copy_from_slice(after.as_bytes());
    std::fs::write(&tar, &new).expect("the tarball");
    let index = registry.join(format!("index/{name}.json"));
    let text = std::fs::read_to_string(&index).expect("the index");
    let sum = crate::registry::checksum_of;
    std::fs::write(index, text.replace(&sum(&old), &sum(&new))).expect("the index");
}

/// A version that the lock names and that is gone, or broken, is an error; `update` of another
/// package does not pass over it either, and `update` of the package itself takes another.
#[test]
fn a_locked_version_that_is_gone_is_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("registry");
    let app = app_wanting("1");
    let resolved = |registry: Option<&Path>, home: &str, update: Option<&str>, offline: bool| {
        let _env = env_for(&dir.path().join(home), registry);
        if registry.is_none() {
            std::env::set_var("SHIBA_REGISTRY", "https://registry.invalid");
        }
        let mut locked = crate::Locked::read(app.path());
        if update.is_some() {
            locked = locked.without(update);
        }
        let mut sink = ErrorSink::new();
        let options = crate::ResolveOptions { locked, offline };
        let Some(found) = crate::resolve_with(app.path(), &mut sink, &options) else {
            assert_eq!(codes(&sink), ["E1002"], "{:?}", sink.diagnostics());
            return (Vec::new(), sink.diagnostics()[0].message.clone());
        };
        let left = found.iter().find(|one| one.manifest.package.name == "left");
        let version = left.expect("left").manifest.package.version.to_string();
        (found, version)
    };
    for version in ["1.0.0", "1.1.0"] {
        publish(&index, "left", version);
    }
    let (found, version) = resolved(Some(&index), "home", None, false);
    assert_eq!(version, "1.1.0");
    crate::sync_lockfile(app.path(), &found, false, None).expect("a lock");
    // Offline, with only the older one in the cache of the remote registry.
    let remote = crate::registry::Registry {
        name: String::from("default"),
        index: String::from("https://registry.invalid"),
    };
    let packages = |home: &str| {
        let _env = env_for(&dir.path().join(home), None);
        crate::registry::cache_dir(&remote).join("src")
    };
    let local = crate::registry::Registry {
        name: String::from("default"),
        index: format!("file://{}", index.display()),
    };
    let from = {
        let _env = env_for(&dir.path().join("home"), None);
        crate::registry::cache_dir(&local).join("src/left-1.1.0")
    };
    let to = packages("cold").join("left-1.0.0");
    std::fs::create_dir_all(&to).expect("the cache");
    std::fs::copy(from.join(".shiba-checksum"), to.join(".shiba-checksum")).expect("copy");
    let (_, said) = resolved(None, "cold", None, true);
    assert!(
        said.contains("`left 1.1.0`") && said.contains("not in the cache"),
        "{said}"
    );
    // The tarball is broken: with the lock, and for `update` of something else.
    let tar = index.join("packages/left/left-1.1.0.tar");
    let whole = std::fs::read(&tar).expect("the tarball");
    std::fs::write(&tar, "no tarball").expect("write");
    for update in [None, Some("other")] {
        let (_, said) = resolved(Some(&index), "new", update, false);
        assert!(said.contains("`left 1.1.0`"), "{said}");
    }
    std::fs::write(&tar, whole).expect("write");
    // The index does not have it any more.
    let list = index.join("index/left.json");
    let text = std::fs::read_to_string(&list).expect("the index");
    let at = text.rfind('{').expect("a version");
    let text = format!("{}]}}", text[..at].trim_end().trim_end_matches(','));
    std::fs::write(&list, text).expect("write");
    let (_, said) = resolved(Some(&index), "home", None, false);
    assert!(
        said.contains("`left 1.1.0`") && said.contains("`shibac update left`"),
        "{said}"
    );
    let (_, version) = resolved(Some(&index), "home", Some("left"), false);
    assert_eq!(version, "1.0.0");
}

/// The error names the package and the version that has the `path` dependency.
#[test]
fn a_path_dependency_of_an_older_registry_package_is_named() {
    // `publish` does not take a path, so it is written into the tarball.
    let (before, after) = ("near = \"1\" # isn't a path", "near = { path = \"../ne\" }");
    let needs = format!("[dependencies]\n{before}\n");
    let versions = [
        ("p", "1.1.0", needs.as_str()),
        ("p", "1.2.0", "[dependencies]\nq = \"=1.0.0\"\n"),
        ("q", "1.0.0", ""),
        ("q", "1.1.0", ""),
    ];
    let change = |registry: &Path| rewrite(registry, "p", "1.1.0", before, after);
    let deps = "[dependencies]\np = \"1\"\nq = \"1.1\"\n";
    let said = chosen_after(&versions, deps, 10_000, &change).expect_err("no graph");
    let wanted = "`near` is a `path` dependency of `p 1.1.0`";
    assert!(said.contains(wanted), "{said}");
}

/// A search that goes on and on ends with an error, not with a graph that is not finished.
#[test]
fn a_search_without_an_end_is_an_error() {
    let versions = [
        ("p1", "1.0.0", "[dependencies]\np3 = \"2\"\n"),
        ("p1", "1.1.0", "[dependencies]\np2 = \"=1.0.0\"\n"),
        ("p2", "1.0.0", ""),
        ("p2", "1.1.0", ""),
        ("p3", "2.0.0", "[dependencies]\np2 = \"=1.0.0\"\n"),
    ];
    let deps = "[dependencies]\np1 = \"1\"\np2 = \"1.1\"\n";
    let said = chosen_in(&versions, deps, 1).expect_err("no graph");
    assert!(said.contains("within the limits"), "{said}");
    let said = chosen(&versions, deps).expect_err("no graph");
    assert!(
        said.contains("satisfies all of") && !said.contains("limits"),
        "{said}"
    );
}

/// The lock of these was refused, or a graph that they have was not found.
#[test]
fn a_lock_is_good_for_the_next_build() {
    let (old, new) = ("1.0.0", "1.1.0");
    let first: &[(&str, &str, &str)] = &[
        ("p0", old, ""),
        ("p0", new, ""),
        ("p1", old, "[dependencies]\np3 = \"1\"\np0 = { version = \">=1, <1.1\", optional = true }\n\n[features]\nf = [\"dep:p0\"]\n"),
        ("p3", "1.2.1", "[dependencies]\np0 = \"1.0\"\n"),
    ];
    for any in ["<1.2", "*"] {
        let app = format!(
            "[dependencies]\np0 = \"{any}\"\np1 = \"=1.0.0\"\n\n[features]\nb = [\"p1/f\"]\n"
        );
        let wanted = ["app 0.1.0", "p0 1.0.0", "p1 1.0.0", "p3 1.2.1"];
        assert_eq!(chosen(first, &app).expect("a graph"), wanted, "{any}");
    }
    let second: &[(&str, &str, &str)] = &[
        ("p3", "2.1.0", "[dependencies]\np5 = { version = \"~2.0\", optional = true }\n\n[features]\ndefault = [\"p5\"]\n"),
        ("p4", new, ""),
        ("p4", "1.2.0", ""),
        ("p5", "2.0.0", "[dependencies]\np4 = \"1.2\"\n"),
        ("p5", "2.1.0", "[dependencies]\np4 = \"=1.1.0\"\n"),
    ];
    let app = "[dependencies]\np5 = \">=1\"\np3 = \"2.0\"\n";
    let found = chosen(second, app).expect("a graph");
    assert!(found.contains(&"p5 2.0.0".to_string()), "{found:?}");
    let third: &[(&str, &str, &str)] = &[
        ("p1", old, ""),
        ("p1", "1.2.0", ""),
        ("p5", "1.2.0", "[dependencies]\np6 = { version = \"~1.1\", optional = true }\n\n[features]\ng = [\"dep:p6\"]\n"),
        ("p6", new, ""),
        ("p6", "1.2.1", "[dependencies]\np1 = \"1.2\"\n"),
    ];
    let app = "[dependencies]\np1 = \"=1.0.0\"\np5 = { version = \"=1.2.0\", features = [\"g\"] }\np6 = \"1\"\n";
    let wanted = ["app 0.1.0", "p1 1.0.0", "p5 1.2.0", "p6 1.1.0"];
    assert_eq!(chosen(third, app).expect("a graph"), wanted);
}

/// As in Cargo: on with the default features, and only if there is such a list.
#[test]
fn default_is_a_feature_where_it_is_on() {
    let on = |rest: &str, requested: &[&str], no_default: bool| {
        let (manifest, found) = parsed(&format!("{HEADER}\n{rest}"));
        let requested: Vec<String> = requested.iter().map(ToString::to_string).collect();
        manifest
            .unwrap_or_else(|| panic!("{found:?}"))
            .enabled_features(&requested, no_default)
    };
    let list = "[features]\ndefault = [\"a\"]\na = []\n";
    let all = vec!["a".to_string(), "default".to_string()];
    assert_eq!(on(list, &[], false), Ok(all.clone()));
    assert_eq!(on(list, &["default"], true), Ok(all));
    assert_eq!(on(list, &["a"], true), Ok(vec!["a".to_string()]));
    assert_eq!(on("[features]\na = []\n", &[], false), Ok(Vec::new()));
}

#[test]
fn a_new_source_keeps_the_other_options_of_an_entry() {
    let options = "features = [\"a\"], default-features = false, optional = true";
    let text = format!("{HEADER}\n[dependencies]\nleft = {{ path = \"../l\", {options} }}\n");
    let (path, _) = crate::add_path_dependency(&text, "left", "../m", false).expect("add");
    let entry = format!("left = {{ path = \"../m\", {options} }}");
    assert!(path.contains(&entry), "{path}");
    let (named, _) = crate::add_registry_dependency(&text, "left", "1.2.0", false).expect("add");
    let entry = format!("left = {{ version = \"1.2.0\", {options} }}");
    assert!(named.contains(&entry), "{named}");
    let text = format!("{HEADER}\n[dependencies.left]\npath = \"../l\"\nfeatures = [\"a\"]\n");
    let (path, _) = crate::add_path_dependency(&text, "left", "../m", true).expect("add");
    let (manifest, found) = parsed(&path);
    let manifest = manifest.unwrap_or_else(|| panic!("{found:?}: {path}"));
    assert_eq!(manifest.dependencies[0].features(), ["a"], "{path}");
    assert!(manifest.dependencies[0].optional, "{path}");
}

#[test]
fn a_windows_table_has_its_own_keys() {
    let with = |table: &str| parsed(&format!("{HEADER}\n[windows]\n{table}")).1;
    let all = "icon = \"a.ico\"\nmanifest = \"a.xml\"\nproduct-name = \"A\"\n\
               file-description = \"B\"\ncompany-name = \"C\"\ncopyright = \"D\"\n";
    assert_eq!(with(all), Vec::<String>::new());
    assert_eq!(with(""), Vec::<String>::new());
    assert_eq!(with("icons = \"a.ico\"\n"), ["E1003"]);
    assert_eq!(with("icon = [\"a.ico\"]\n"), ["E1001"]);
}

#[test]
fn resources_keep_their_text_and_place() {
    let text = format!("{HEADER}\n[resources]\n\"b/**\" = \"c/\"\n\"a\" = \"\"\n");
    let (manifest, codes) = parsed(&text);
    assert_eq!(codes, Vec::<String>::new());
    let found = manifest.expect("a manifest").resources;
    let all: Vec<(&str, &str)> = (found.iter())
        .map(|one| (one.from.as_str(), one.to.as_str()))
        .collect();
    assert_eq!(all, [("a", ""), ("b/**", "c/")]);
    let span = found[1].from_span;
    assert_eq!(&text[span.lo as usize..span.hi as usize], "\"b/**\"");
}

/// The faults of `[bundle]`, by the text that the error is at.
fn bundle_faults(rest: &str) -> Vec<String> {
    let text = format!("{HEADER}\n[bundle]\nidentifier = \"org.example.app\"\n{rest}\n");
    let mut sources = shiba_span::SourceMap::new();
    let id = sources.add_file("shiba.toml", text.clone());
    let (_, sink) = crate::Manifest::parse(&text, id);
    let found = sink.diagnostics().iter().map(|one| {
        assert_eq!(one.code.to_string(), "E1024", "{one:?}");
        let span = one.primary_span();
        text[span.lo as usize..span.hi as usize].to_string()
    });
    found.collect()
}

#[test]
fn a_bundle_takes_only_what_can_be_installed() {
    let all = r#"targets = ["app", "nsis"]
product-name = "B&B's `x` $HOME é"
homepage = "https://example.org/a?b=1&c"
copyright = '"c" $(x) $[y] !system "z" ; #'
category = "public.app-category.action-games"
icon = "a/b.icns"
programs = { app = "my app.1" }
front-end = { dir = "../../dist", command = "a && b" }
[bundle.macos]
minimum-system-version = "10.13"
[bundle.nsis]
install-mode = "perMachine"
languages = ["German"]
webview2 = "embed"
webview2-installer = "w.exe""#;
    assert_eq!(bundle_faults(all), Vec::<String>::new());
    for (rest, at) in [
        ("targets = [\"app\", \"msi\"]", "\"msi\""),
        ("product-name = \"a/b\"", "\"a/b\""),
        ("product-name = \"..\"", "\"..\""),
        ("product-name = \"-a\"", "\"-a\""),
        ("product-name = \"nul.x\"", "\"nul.x\""),
        ("product-name = 'a\"b'", "'a\"b'"),
        ("product-name = \"a\\nb\"", "\"a\\nb\""),
        ("product-name = \"\"", "\"\""),
        ("product-name = \"a${X}\"", "\"a${X}\""),
        ("publisher = \"$%PATH%\"", "\"$%PATH%\""),
        ("copyright = 'a$\\n'", "'a$\\n'"),
        ("copyright = \"5$\"", "\"5$\""),
        ("copyright = \"a\\u202Eb\"", "\"a\\u202Eb\""),
        ("homepage = \"file:///x\"", "\"file:///x\""),
        ("category = \"Nothing\"", "\"Nothing\""),
        ("icon = \"../a.icns\"", "\"../a.icns\""),
        ("icon = \"*.icns\"", "\"*.icns\""),
        ("programs = { none = \"a\" }", "none"),
        ("main = \"none\"", "\"none\""),
        ("programs = { app = \"a.exe\" }", "\"a.exe\""),
        ("programs = { app = \"a'b\" }", "\"a'b\""),
        ("front-end = { dir = \"/dist\" }", "\"/dist\""),
        ("macos.minimum-system-version = \"11.x\"", "\"11.x\""),
        ("macos.entitlements = \"/a\"", "\"/a\""),
        ("nsis.languages = [\"..\\\\x\"]", "\"..\\\\x\""),
        ("nsis.start-menu-folder = \"a\\\\b\"", "\"a\\\\b\""),
        ("nsis.webview2-installer = \"w.exe\"", "\"w.exe\""),
        ("nsis.webview2 = \"embed\"", "\"org.example.app\""),
    ] {
        assert_eq!(bundle_faults(rest), [at], "{rest}");
    }
    let of = |identifier: &str| crate::bundle::identifier_fault(identifier).is_some();
    for bad in ["app", "..", "a..b", ".a", "a.", "a.b/c", "a.b c", "a.$x"] {
        assert!(of(bad), "{bad}");
    }
    assert!(!of("org.example-2.App"));
}

#[test]
fn a_bundle_takes_names_from_the_table_for_windows() {
    let table = "[windows]\nproduct-name = \"P\"\ncompany-name = \"C\"\ncopyright = \"R\"\n";
    let head = "[bundle]\nidentifier = \"org.example.app\"\n";
    let of = |text: &str| {
        let (manifest, codes) = parsed(&format!("{HEADER}\n{text}"));
        let bundle = manifest.unwrap_or_else(|| panic!("{codes:?}")).bundle;
        let bundle = bundle.expect("a bundle");
        let copyright = bundle.copyright.map(|text| text.text);
        (bundle.product_name.text, bundle.publisher.text, copyright)
    };
    let of_windows = ("P".to_string(), "C".to_string(), Some("R".to_string()));
    assert_eq!(of(&format!("{table}{head}")), of_windows);
    let own = format!("{table}{head}product-name = \"Q\"\npublisher = \"D\"\n");
    assert_eq!(of(&own).0, "Q");
    assert_eq!(of(&own).1, "D");
    assert_eq!(of(head), ("app".to_string(), "example".to_string(), None));
}

#[test]
fn categories_have_the_names_of_tauri_too() {
    for (name, wanted) in [
        ("DeveloperTool", "developer-tools"),
        ("public.app-category.developer-tools", "developer-tools"),
        ("Utility", "utilities"),
        ("Game", "games"),
        ("Role-Playing Game", "role-playing-games"),
        ("GraphicsAndDesign", "graphics-design"),
        ("Healthcare and Fitness", "healthcare-fitness"),
        ("Word Game", "word-games"),
        ("News", "news"),
    ] {
        assert_eq!(crate::bundle::category(name).as_deref(), Some(wanted));
    }
}
