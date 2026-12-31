//! What `shiba.lock` holds for `git` packages, with repositories on disk.

use std::fs;
use std::path::{Path, PathBuf};

use shiba_diag::ErrorSink;

use crate::tests::{env_for, git, git_repo};
use crate::{resolve_with, sync_lockfile, Locked, ResolveOptions, Source, LOCKFILE};

const VERSIONS: [&str; 3] = ["0.1.0", "1.0.0", "2.3.0"];

/// A repository of the package `name`.
struct Repo {
    dir: PathBuf,
    name: String,
    url: String,
}

impl Repo {
    fn new(dir: &Path, name: &str, version: &str) -> Repo {
        let text = format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n");
        let files = [("shiba.toml", &*text), ("src/lib.shiba", "pub fn a() {}\n")];
        let url = git_repo(dir, &files);
        git(dir, &["branch", "-M", "main"]);
        Repo {
            dir: dir.to_path_buf(),
            name: name.to_string(),
            url,
        }
    }

    fn head(&self) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("git");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A new commit on the current branch.
    fn commit(&self, version: &str) -> String {
        let text = format!(
            "[package]\nname = \"{}\"\nversion = \"{version}\"\n# after {}\n",
            self.name,
            self.head()
        );
        fs::write(self.dir.join("shiba.toml"), text).expect("a manifest");
        let who = ["-c", "user.email=test@example.com", "-c", "user.name=Test"];
        let args = ["commit", "--quiet", "-a", "-m", "next"];
        git(&self.dir, &[&who[..], &args[..]].concat());
        self.head()
    }

    /// Take the last commit back and put another in its place.
    fn force(&self, version: &str) -> String {
        git(&self.dir, &["reset", "--hard", "--quiet", "HEAD~1"]);
        // Within one second the same content would be the same commit.
        fs::write(self.dir.join("src/lib.shiba"), "pub fn b() {}\n").expect("a source");
        self.commit(version)
    }

    /// An entry for it under `key`, with `rest` such as `, tag = "v1"`.
    fn entry(&self, key: &str, rest: &str) -> String {
        format!(
            "{key} = {{ git = \"{}\", package = \"{}\"{rest} }}\n",
            self.url, self.name
        )
    }
}

fn write_app(app: &Path, deps: &str) {
    fs::create_dir_all(app).expect("a directory");
    let text = format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n{deps}");
    fs::write(app.join("shiba.toml"), text).expect("a manifest");
}

/// The `name version commit` of each git package, sorted.
fn resolve(
    app: &Path,
    locked: Locked,
    is_locked: bool,
    offline: bool,
) -> Result<Vec<String>, String> {
    let mut sink = ErrorSink::new();
    let options = ResolveOptions { locked, offline };
    let packages = resolve_with(app, &mut sink, &options).ok_or_else(|| {
        let said = sink.take().into_iter().map(|one| one.message);
        said.collect::<Vec<_>>().join("; ")
    })?;
    sync_lockfile(app, &packages, is_locked, None)?;
    let mut out: Vec<String> = (packages.iter())
        .filter_map(|one| {
            let Source::Git { commit, .. } = &one.source else {
                return None;
            };
            let package = &one.manifest.package;
            Some(format!("{} {} {commit}", package.name, package.version))
        })
        .collect();
    out.sort();
    Ok(out)
}

fn build(app: &Path) -> Result<Vec<String>, String> {
    resolve(app, Locked::read(app), false, false)
}

fn build_locked(app: &Path) -> Result<Vec<String>, String> {
    resolve(app, Locked::read(app), true, false)
}

fn build_offline(app: &Path) -> Result<Vec<String>, String> {
    resolve(app, Locked::read(app), false, true)
}

fn update(app: &Path, name: Option<&str>) -> Result<Vec<String>, String> {
    resolve(app, Locked::read(app).without(name), false, false)
}

fn lock(app: &Path) -> String {
    fs::read_to_string(app.join(LOCKFILE)).expect("a lock")
}

/// Write the lock as versions before the selector did.
fn make_old(app: &Path) {
    let mut out = String::new();
    for line in lock(app).lines() {
        let parts = (line.strip_prefix("source = \"git+"))
            .and_then(|rest| Some((rest.split_once('?')?.0, rest.rsplit_once('#')?.1)));
        match parts {
            Some((url, commit)) => out.push_str(&format!("source = \"git+{url}#{commit}\n")),
            None => out.push_str(&format!("{line}\n")),
        }
    }
    fs::write(app.join(LOCKFILE), out).expect("a lock");
}

#[test]
fn a_plain_build_keeps_the_locked_commit() {
    for version in VERSIONS {
        for kind in ["head", "branch", "tag", "rev"] {
            let dir = tempfile::tempdir().expect("tempdir");
            let _env = env_for(&dir.path().join("home"), None);
            let app = dir.path().join("app");
            let left = Repo::new(&dir.path().join("left"), "left", version);
            git(&left.dir, &["tag", "v"]);
            let old = left.head();
            let rest = match kind {
                "head" => String::new(),
                "branch" => String::from(", branch = \"main\""),
                "tag" => String::from(", tag = \"v\""),
                _ => format!(", rev = \"{}\"", &old[..8]),
            };
            write_app(&app, &left.entry("left", &rest));
            let first = build(&app).expect("a graph");
            assert_eq!(first, [format!("left {version} {old}")]);
            let text = lock(&app);
            let new = left.commit(version);
            git(&left.dir, &["tag", "--force", "v"]);
            // A branch with the name of the short hash.
            git(&left.dir, &["branch", &old[..8]]);
            for _ in 0..2 {
                assert_eq!(build(&app).as_ref(), Ok(&first), "{kind} {version}");
                assert_eq!(build_locked(&app).as_ref(), Ok(&first), "{kind} {version}");
                assert_eq!(build_offline(&app).as_ref(), Ok(&first), "{kind} {version}");
                assert_eq!(lock(&app), text);
            }
            // Another machine.
            fs::remove_dir_all(dir.path().join("home")).expect("remove");
            git(&left.dir, &["branch", "-D", &old[..8]]);
            assert_eq!(build(&app).as_ref(), Ok(&first), "{kind} {version}");
            let wanted = if kind == "rev" { old } else { new };
            let wanted = Ok(vec![format!("left {version} {wanted}")]);
            assert_eq!(update(&app, Some("left")), wanted, "{kind} {version}");
            assert_eq!(build(&app), wanted, "{kind} {version}");
        }
    }
}

#[test]
fn a_new_selector_or_url_moves_only_that_package() {
    for version in VERSIONS {
        let dir = tempfile::tempdir().expect("tempdir");
        let _env = env_for(&dir.path().join("home"), None);
        let app = dir.path().join("app");
        let left = Repo::new(&dir.path().join("left"), "left", version);
        let right = Repo::new(&dir.path().join("right"), "right", version);
        let other = Repo::new(&dir.path().join("other"), "left", version);
        let other_head = other.commit(version);
        let stays = right.entry("right", ", branch = \"main\"");
        let kept = format!("right {version} {}", right.head());
        write_app(&app, &(left.entry("left", "") + &stays));
        build(&app).expect("a graph");
        right.commit(version);
        let rev = left.commit(version);
        git(&left.dir, &["tag", "v"]);
        left.commit(version);
        git(&left.dir, &["branch", "side"]);
        let side = left.head();
        let main = left.commit(version);
        for (entry, commit) in [
            (left.entry("left", ", tag = \"v\""), &rev),
            (left.entry("left", ", branch = \"side\""), &side),
            (left.entry("left", &format!(", rev = \"{rev}\"")), &rev),
            (left.entry("left", ", branch = \"main\""), &main),
            (other.entry("left", ", branch = \"main\""), &other_head),
            (left.entry("left", ""), &main),
        ] {
            write_app(&app, &(entry.clone() + &stays));
            let why = build_locked(&app).expect_err("another selector");
            assert!(why.contains("is out of date"), "{why}");
            let wanted = Ok(vec![format!("left {version} {commit}"), kept.clone()]);
            assert_eq!(build(&app), wanted, "{entry}");
            assert_eq!(build_locked(&app), wanted, "{entry}");
        }
    }
}

/// Two majors of one repository are matched by what each entry asks for.
#[test]
fn two_majors_of_one_package_keep_their_commits() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let app = dir.path().join("app");
    let left = Repo::new(&dir.path().join("left"), "left", "1.0.0");
    git(&left.dir, &["branch", "old"]);
    let one = format!("left 1.0.0 {}", left.head());
    let two = format!("left 2.0.0 {}", left.commit("2.0.0"));
    let deps = left.entry("a", ", branch = \"old\"") + &left.entry("b", "");
    write_app(&app, &deps);
    let both = Ok(vec![one.clone(), two.clone()]);
    assert_eq!(build(&app), both);
    left.commit("3.0.0");
    assert_eq!(build(&app), both);
    // Only the second one moves.
    git(&left.dir, &["tag", "v3"]);
    let three = format!("left 3.0.0 {}", left.head());
    git(&left.dir, &["checkout", "--quiet", "old"]);
    left.commit("1.1.0");
    write_app(
        &app,
        &(left.entry("a", ", branch = \"old\"") + &left.entry("b", ", tag = \"v3\"")),
    );
    assert_eq!(build(&app), Ok(vec![one, three]));
}

/// One commit that two packages ask for in two ways is kept for both.
#[test]
fn each_selector_of_one_commit_is_recorded() {
    for version in VERSIONS {
        let dir = tempfile::tempdir().expect("tempdir");
        let _env = env_for(&dir.path().join("home"), None);
        let app = dir.path().join("app");
        let left = Repo::new(&dir.path().join("left"), "left", version);
        git(&left.dir, &["tag", "v"]);
        let odd = "a&b=c#d%é";
        git(&left.dir, &["branch", odd]);
        let first = Ok(vec![format!("left {version} {}", left.head())]);
        let mid = dir.path().join("mid");
        write_app(&mid, &left.entry("left", ", branch = \"main\""));
        let text = fs::read_to_string(mid.join("shiba.toml")).expect("a manifest");
        let text = text.replace("\"app\"", "\"mid\"");
        fs::write(mid.join("shiba.toml"), text).expect("a manifest");
        let deps = |rest: &str| left.entry("left", rest) + "mid = { path = \"../mid\" }\n";
        write_app(&app, &deps(", tag = \"v\""));
        assert_eq!(build(&app), first);
        left.commit(version);
        git(&left.dir, &["tag", "--force", "v"]);
        assert_eq!(build(&app), first);
        assert_eq!(build_locked(&app), first);
        // Another selector of the same commit.
        write_app(&app, &deps(&format!(", branch = \"{odd}\"")));
        assert_eq!(build(&app), first, "{}", lock(&app));
        git(&left.dir, &["branch", "--force", odd]);
        assert_eq!(build(&app), first, "{}", lock(&app));
        assert_eq!(build_locked(&app), first);
    }
}

#[test]
fn a_lock_without_selectors_keeps_its_commits() {
    for version in VERSIONS {
        for rest in ["", ", branch = \"main\"", ", tag = \"v\""] {
            let dir = tempfile::tempdir().expect("tempdir");
            let _env = env_for(&dir.path().join("home"), None);
            let app = dir.path().join("app");
            let left = Repo::new(&dir.path().join("left"), "left", version);
            git(&left.dir, &["tag", "v"]);
            write_app(&app, &left.entry("left", rest));
            let first = build(&app).expect("a graph");
            let full = lock(&app);
            make_old(&app);
            let old = lock(&app);
            assert_ne!(old, full);
            left.commit(version);
            assert_eq!(build_locked(&app).as_ref(), Ok(&first), "{rest}");
            assert_eq!(lock(&app), old, "--locked writes nothing");
            assert_eq!(build(&app).as_ref(), Ok(&first), "{rest}");
            assert_eq!(lock(&app), full, "it is completed");
            // What is wrong otherwise still counts.
            make_old(&app);
            let changed = lock(&app).replace("sha256:", "sha256:0");
            fs::write(app.join(LOCKFILE), changed).expect("a lock");
            assert!(build_locked(&app).is_err());
        }
        // A tag that moved, or another one, is not what the lock had.
        for (at, moves) in [("v", true), ("w", false)] {
            let dir = tempfile::tempdir().expect("tempdir");
            let _env = env_for(&dir.path().join("home"), None);
            let app = dir.path().join("app");
            let left = Repo::new(&dir.path().join("left"), "left", version);
            git(&left.dir, &["tag", "v"]);
            write_app(&app, &left.entry("left", ", tag = \"v\""));
            build(&app).expect("a graph");
            make_old(&app);
            let old = lock(&app);
            let new = left.commit(version);
            let force: &[&str] = if moves { &["--force"] } else { &[] };
            git(&left.dir, &[&["tag"], force, &[at]].concat());
            write_app(&app, &left.entry("left", &format!(", tag = \"{at}\"")));
            for result in [build(&app), build_locked(&app)] {
                let why = result.expect_err("another commit");
                assert!(why.contains("`shibac update left`"), "{why}");
                assert_eq!(lock(&app), old);
            }
            let wanted = Ok(vec![format!("left {version} {new}")]);
            assert_eq!(update(&app, Some("left")), wanted);
        }
        // A `rev` says by itself that the lock is of another one.
        let dir = tempfile::tempdir().expect("tempdir");
        let _env = env_for(&dir.path().join("home"), None);
        let app = dir.path().join("app");
        let left = Repo::new(&dir.path().join("left"), "left", version);
        write_app(&app, &left.entry("left", ""));
        build(&app).expect("a graph");
        make_old(&app);
        let new = left.commit(version);
        write_app(&app, &left.entry("left", &format!(", rev = \"{new}\"")));
        assert_eq!(build(&app), Ok(vec![format!("left {version} {new}")]));
    }
}

#[test]
fn a_lock_without_selectors_may_have_two_majors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let app = dir.path().join("app");
    let left = Repo::new(&dir.path().join("left"), "left", "1.0.0");
    git(&left.dir, &["tag", "v1"]);
    left.commit("2.0.0");
    write_app(
        &app,
        &(left.entry("a", ", tag = \"v1\"") + &left.entry("b", ", branch = \"main\"")),
    );
    let both = build(&app).expect("a graph");
    make_old(&app);
    assert_eq!(build(&app).as_ref(), Ok(&both));
    make_old(&app);
    let old = lock(&app);
    left.commit("2.0.0");
    // Which commit the branch had is not known any more.
    let why = build(&app).expect_err("not known");
    assert!(why.contains("`shibac update left`"), "{why}");
    assert_eq!(lock(&app), old);
    update(&app, Some("left")).expect("an update");
}

#[test]
fn a_locked_commit_that_is_gone_is_an_error() {
    for version in VERSIONS {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let _env = env_for(&home, None);
        let app = dir.path().join("app");
        let left = Repo::new(&dir.path().join("left"), "left", version);
        left.commit(version);
        write_app(&app, &left.entry("one", ", branch = \"main\""));
        let first = build(&app);
        assert!(first.is_ok(), "{first:?}");
        let text = lock(&app);
        let new = left.force(version);
        git(&left.dir, &["reflog", "expire", "--expire=now", "--all"]);
        git(&left.dir, &["gc", "--quiet", "--prune=now"]);
        assert_eq!(build(&app), first, "it is in the cache");
        fs::remove_dir_all(&home).expect("remove");
        for result in [build(&app), build_locked(&app)] {
            let why = result.expect_err("it is gone");
            assert!(why.contains("`shibac update left`"), "{why}");
            assert_eq!(lock(&app), text);
        }
        let wanted = Ok(vec![format!("left {version} {new}")]);
        assert_eq!(update(&app, Some("left")), wanted);
    }
}

/// The checkout of the locked commit is all that a build needs.
#[test]
fn a_cached_commit_needs_no_remote() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let _env = env_for(&home, None);
    let app = dir.path().join("app");
    let left = Repo::new(&dir.path().join("left"), "left", "1.0.0");
    write_app(&app, &left.entry("left", ", branch = \"main\""));
    let first = build(&app);
    fs::rename(&left.dir, dir.path().join("away")).expect("rename");
    assert_eq!(build(&app), first);
    assert_eq!(build_offline(&app), first);
    fs::remove_dir_all(&home).expect("remove");
    let why = build_offline(&app).expect_err("not cached");
    assert!(why.contains("--offline"), "{why}");
    // A remote that does not answer is not a commit that is gone.
    let why = build(&app).expect_err("no remote");
    assert!(!why.contains("shibac update"), "{why}");
}

/// A lock that cannot be read may pin a commit, so none is chosen anew.
#[test]
fn a_lock_that_cannot_be_read_does_not_move_a_commit() {
    for version in VERSIONS {
        let dir = tempfile::tempdir().expect("tempdir");
        let _env = env_for(&dir.path().join("home"), None);
        let app = dir.path().join("app");
        let left = Repo::new(&dir.path().join("left"), "left", version);
        write_app(&app, &left.entry("left", ""));
        build(&app).expect("a graph");
        let good = lock(&app);
        left.commit(version);
        for bad in [
            format!("<<<<<<< ours\n{good}"),
            String::new(),
            good.replace("[[package]]", "[[packages]]"),
            good.replace("name = \"left\"", "name = \"left\"\nmore = 1"),
            good.replace(&format!("\"{version}\""), "\"one\""),
        ] {
            fs::write(app.join(LOCKFILE), &bad).expect("a lock");
            for result in [build(&app), build_locked(&app), update(&app, Some("x"))] {
                let why = result.expect_err("not read");
                assert!(why.contains("`shiba.lock` cannot be read"), "{why}");
            }
            assert_eq!(lock(&app), bad);
        }
        update(&app, None).expect("an update");
        build_locked(&app).expect("a good lock");
    }
}

/// Both sides of a merge, and an entry whose URL holds what looks like a selector.
#[test]
fn an_entry_counts_only_if_it_is_the_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = env_for(&dir.path().join("home"), None);
    let app = dir.path().join("app");
    let left = Repo::new(&dir.path().join("left"), "left", "1.0.0");
    let first = left.head();
    write_app(&app, &left.entry("left", ", branch = \"main\""));
    build(&app).expect("a graph");
    let good = lock(&app);
    let second = left.commit("1.0.0");
    let entry = &good[good.find("[[package]]").expect("an entry")..];
    let third = left.commit("1.0.0");
    fs::write(
        app.join(LOCKFILE),
        format!("{good}\n{}", entry.replace(&first, &second)),
    )
    .expect("a lock");
    let why = build(&app).expect_err("two commits");
    assert!(why.contains("does not say which one"), "{why}");
    let other = good.replace("?branch=main#", "?branch=main&x?head#");
    assert_ne!(other, good);
    fs::write(app.join(LOCKFILE), other).expect("a lock");
    assert_eq!(build(&app), Ok(vec![format!("left 1.0.0 {third}")]));
}
