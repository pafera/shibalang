//! Fetching a git dependency into `$SHIBA_HOME/git`.
//!
//! One bare clone per url (`<home>/git/<hash of the url>/db`) and one checkout
//! per commit (`commit-<oid>`, never changed once made): a commit already on
//! disk is reused, so a second build of a locked graph touches no network. `git` itself does the work — v0.2 links no git library.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

use rustc_hash::FxHasher;

use crate::manifest::DepSpec;

/// The directory shiba keeps its downloads in: `$SHIBA_HOME`, else `~/.shiba`.
#[must_use]
pub fn home() -> PathBuf {
    if let Some(explicit) = std::env::var_os("SHIBA_HOME") {
        return PathBuf::from(explicit);
    }
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(".shiba"),
        None => PathBuf::from(".shiba"),
    }
}

/// A fetched dependency: the checkout's directory and the commit it holds.
#[derive(Debug, Clone)]
pub struct Checkout {
    pub root: PathBuf,
    pub commit: String,
}

/// What a manifest asks a git dependency for.
#[derive(Debug, Clone, Copy)]
pub enum Selector<'a> {
    /// A `rev`: a hex object id (or prefix); never resolved as a ref name.
    Rev(&'a str),
    /// A `tag`: only `refs/tags/<name>`.
    Tag(&'a str),
    /// A `branch`: follows `refs/remotes/origin/<name>`.
    Branch(&'a str),
    /// Nothing named: the remote's default branch.
    Head,
}

impl<'a> Selector<'a> {
    /// The URL and the selector of a `git` dependency.
    pub(crate) fn of(spec: &'a DepSpec) -> Option<(&'a str, Selector<'a>)> {
        let DepSpec::Git {
            url,
            rev,
            tag,
            branch,
            ..
        } = spec
        else {
            return None;
        };
        let selector = match (rev, tag, branch) {
            (Some(name), _, _) => Selector::Rev(name),
            (None, Some(name), _) => Selector::Tag(name),
            (None, None, Some(name)) => Selector::Branch(name),
            (None, None, None) => Selector::Head,
        };
        Some((url, selector))
    }

    /// Whether it can stand for `commit`, whatever the remote says.
    pub(crate) fn allows(self, commit: &str) -> bool {
        match self {
            Selector::Rev(rev) => {
                (commit.to_ascii_lowercase()).starts_with(&rev.to_ascii_lowercase())
            }
            _ => true,
        }
    }
}

/// As `shiba.lock` has it: `head`, `branch=main`, `tag=v1` or `rev=1a2b3c`,
/// with `%` escapes for what the file or its own syntax would not take.
impl std::fmt::Display for Selector<'_> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (kind, name) = match self {
            Selector::Rev(name) => ("rev=", *name),
            Selector::Tag(name) => ("tag=", *name),
            Selector::Branch(name) => ("branch=", *name),
            Selector::Head => ("head", ""),
        };
        out.write_str(kind)?;
        for ch in name.chars() {
            if ch.is_alphanumeric() || "-_./+@=".contains(ch) {
                write!(out, "{ch}")?;
            } else {
                for byte in ch.encode_utf8(&mut [0; 4]).bytes() {
                    write!(out, "%{byte:02X}")?;
                }
            }
        }
        Ok(())
    }
}

/// Fetch `url` and check out what `selector` asks for, or `locked`, the
/// package's name and the commit that the lockfile has for it.
///
/// `local` is whether the package asking is a local one; a git or registry
/// package may reach only remote transports. `offline` never runs
/// `git fetch` or `git clone`.
///
/// Refs are fetched into one bare clone per url (`db`); each commit is then
/// checked out once, into `commit-<oid>`, which nothing touches afterwards.
/// A locked commit is fetched only when it is not here yet.
pub fn fetch(
    url: &str,
    selector: Selector<'_>,
    locked: Option<(&str, &str)>,
    local: bool,
    offline: bool,
) -> Result<Checkout, String> {
    check_url(url, local)?;
    let name = match selector {
        Selector::Rev(name) | Selector::Tag(name) | Selector::Branch(name) => name,
        Selector::Head => "HEAD",
    };
    let wanted = locked.map_or(name, |(_, commit)| commit);
    if wanted.starts_with('-') {
        return Err(format!("`{wanted}` is not a revision: it starts with `-`"));
    }
    let pinned = locked.map(|(_, commit)| commit.to_ascii_lowercase());
    if pinned.as_ref().is_some_and(|commit| !is_oid(commit)) {
        return Err(format!("locked commit `{wanted}` is not a full object id"));
    }
    let protocols = if local { "https:ssh:file" } else { "https:ssh" };
    let base = home().join("git").join(hash(url));
    let db = base.join("db");
    if let Some(commit) = &pinned {
        let root = base.join(format!("commit-{commit}"));
        if root.join(".git").is_dir() && head_is(&root, commit, protocols) {
            let commit = commit.clone();
            return Ok(Checkout { root, commit });
        }
    }
    let is_here = |commit: &String| {
        let object = format!("{commit}^{{commit}}");
        let found = bare(
            &db,
            &["rev-parse", "--verify", "--quiet", &object],
            protocols,
        );
        found.is_ok_and(|found| found.trim() == commit)
    };
    let mut unfetched = None;
    if db.join("HEAD").is_file() {
        if !offline && !pinned.as_ref().is_some_and(is_here) {
            reftable(&db, protocols);
            // A failure here (no network) is not fatal: the db may already
            // hold what is asked for.
            let fetched = bare(
                &db,
                &[
                    "fetch",
                    "--quiet",
                    "--force",
                    "origin",
                    "+refs/heads/*:refs/heads/*",
                    "+refs/tags/*:refs/tags/*",
                    "+HEAD:refs/shiba/head",
                ],
                protocols,
            );
            unfetched = fetched.err();
        }
    } else if offline {
        return Err(format!(
            "`{url}` is not in the git cache, and `--offline` forbids cloning it"
        ));
    } else {
        shiba_span::create_dir_all(&base).map_err(|why| format!("{}: {why}", base.display()))?;
        let tmp = base.join(format!("db-{}", unique()));
        let tmp_text = tmp.display().to_string();
        // Reftable keeps `a_b` and `A_B` apart on a case-insensitive
        // volume; a git without it falls back to the files backend.
        let cloned = run(
            &[
                "clone",
                "--bare",
                "--quiet",
                "--ref-format=reftable",
                "--",
                url,
                &tmp_text,
            ],
            protocols,
        )
        .or_else(|_| {
            let _ = std::fs::remove_dir_all(&tmp);
            run(
                &["clone", "--bare", "--quiet", "--", url, &tmp_text],
                protocols,
            )
        })
        .map_err(|why| format!("cannot clone `{url}`: {why}"));
        let moved = cloned.and_then(|_| {
            let _ = bare(
                &tmp,
                &["fetch", "--quiet", "origin", "+HEAD:refs/shiba/head"],
                protocols,
            );
            std::fs::rename(&tmp, &db)
                .or_else(|why| {
                    // Another process installed one first; use it.
                    if db.join("HEAD").is_file() {
                        Ok(())
                    } else {
                        Err(why)
                    }
                })
                .map_err(|why| format!("{}: {why}", db.display()))
        });
        if moved.is_err() || tmp.exists() {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        moved?;
    }
    // Each selector resolves in its own namespace, so a branch named like a
    // pinned tag or rev never replaces it.
    let resolve = |what: &str| -> Result<String, String> {
        bare(
            &db,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{what}^{{commit}}"),
            ],
            protocols,
        )
        .map(|text| text.trim().to_string())
        .map_err(|_| format!("`{wanted}` is not in `{url}`"))
    };
    let named_ref = |prefix: &str| -> Result<String, String> {
        let full = format!("{prefix}{name}");
        bare(&db, &["check-ref-format", &full], protocols)
            .map_err(|_| format!("`{name}` is not a valid name"))?;
        Ok(full)
    };
    let target = match (locked, selector) {
        (Some((package, commit)), _) => {
            let want = commit.to_ascii_lowercase();
            if !is_here(&want) {
                let what = format!("the commit {commit}, which `shiba.lock` pins,");
                return Err(match unfetched {
                    _ if offline => format!("{what} is not in the git cache, and `--offline` forbids fetching it"),
                    Some(why) => format!("{what} is not in the git cache, and `{url}` cannot be fetched: {why}"),
                    None => format!("{what} is not in `{url}` any more; `shibac update {package}` takes another one, or `shibac update` when others are named too"),
                });
            }
            want
        }
        (None, Selector::Rev(rev)) => {
            if rev.len() < 4 || !rev.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("`{rev}` is not a hex revision"));
            }
            let full = resolve(rev)?;
            if !full.starts_with(&rev.to_ascii_lowercase()) {
                return Err(format!("`{rev}` is not a commit of `{url}`"));
            }
            full
        }
        (None, Selector::Tag(_)) => resolve(&named_ref("refs/tags/")?)?,
        (None, Selector::Branch(_)) => resolve(&named_ref("refs/heads/")?)?,
        (None, Selector::Head) => resolve("refs/shiba/head").or_else(|_| resolve("HEAD"))?,
    };
    if !is_oid(&target) {
        return Err(format!("`{wanted}` of `{url}` did not resolve to a commit"));
    }
    let root = base.join(format!("commit-{target}"));
    if !(root.join(".git").is_dir() && head_is(&root, &target, protocols)) {
        let tmp = base.join(format!("wc-{}", unique()));
        let made = checkout_into(&db, &tmp, &target);
        let placed = made.and_then(|()| {
            std::fs::rename(&tmp, &root).or_else(|why| {
                if root.join(".git").is_dir() && head_is(&root, &target, protocols) {
                    Ok(())
                } else {
                    Err(format!("{}: {why}", root.display()))
                }
            })
        });
        if tmp.exists() {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        placed.map_err(|why| format!("cannot check out `{wanted}` of `{url}`: {why}"))?;
    }
    if !head_is(&root, &target, protocols) {
        return Err(format!("`{wanted}` of `{url}` is not at {target}"));
    }
    Ok(Checkout {
        root,
        commit: target,
    })
}

/// Move a files-backend `db` to reftable, best effort.
fn reftable(db: &Path, protocols: &str) {
    if bare(db, &["rev-parse", "--show-ref-format"], protocols).is_ok_and(|f| f.trim() == "files") {
        let _ = bare(db, &["refs", "migrate", "--ref-format=reftable"], protocols);
    }
}

/// Whether the checkout at `root` is at `oid`.
fn head_is(root: &Path, oid: &str, protocols: &str) -> bool {
    git(root, &["rev-parse", "HEAD"], protocols).is_ok_and(|head| head.trim() == oid)
}

/// A shared clone of `db` at `tmp`, checked out at `oid` by id (never by name).
fn checkout_into(db: &Path, tmp: &Path, oid: &str) -> Result<(), String> {
    let (db_text, tmp_text) = (db.display().to_string(), tmp.display().to_string());
    // The db is ours, so only `file` is allowed here.
    run(
        &[
            "clone",
            "--shared",
            "--no-checkout",
            "--quiet",
            "--",
            &db_text,
            &tmp_text,
        ],
        "file",
    )?;
    git(
        tmp,
        &[
            "checkout",
            "--quiet",
            "--detach",
            &format!("{oid}^{{commit}}"),
            "--",
        ],
        "file",
    )?;
    if head_is(tmp, oid, "file") {
        Ok(())
    } else {
        Err(format!("checked out the wrong commit, not {oid}"))
    }
}

/// A name no other process or call of ours is using.
fn unique() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |span| span.as_nanos());
    format!(
        "{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Refuse a url git could take for an option or a local path: only `https://`
/// and `ssh://` (and `user@host:path`) pass; `file://` only for a local package.
pub(crate) fn check_url(url: &str, local: bool) -> Result<(), String> {
    let lower = url.to_ascii_lowercase();
    let remote = lower.starts_with("https://") || lower.starts_with("ssh://") || is_scp(url);
    let allowed = remote || (local && lower.starts_with("file://"));
    if url.starts_with('-') || !allowed {
        let want = if local {
            "`https://`, `ssh://`, `git@host:path` or `file://`"
        } else {
            "`https://`, `ssh://` or `git@host:path`; a git or registry package may not name a local repository"
        };
        return Err(format!("`{url}` is not an allowed git url: use {want}"));
    }
    Ok(())
}

/// `user@host:path`, git's scp form: no `/` before the first `:`.
fn is_scp(url: &str) -> bool {
    let Some((host, _)) = url.split_once(':') else {
        return false;
    };
    host.contains('@') && !host.contains('/') && !host.starts_with('-')
}

/// The 16 hex digits that stand for one url, so two urls cannot share a clone.
fn hash(url: &str) -> String {
    let mut hasher = FxHasher::default();
    url.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// A full 40- (SHA-1) or 64-hex (SHA-256) object id.
fn is_oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `git -C dir <args>` and its trimmed stdout.
fn git(dir: &Path, args: &[&str], protocols: &str) -> Result<String, String> {
    let mut all = vec!["-C"];
    let dir_text = dir.display().to_string();
    all.push(&dir_text);
    all.extend_from_slice(args);
    run(&all, protocols)
}

/// `git -C db <args>` on shiba's own bare db: `-c safe.bareRepository=all`
/// (last `-c` wins over a wrapper's `explicit`) keeps `-C`'s ownership check.
fn bare(db: &Path, args: &[&str], protocols: &str) -> Result<String, String> {
    let db_text = db.display().to_string();
    let mut all = vec!["-c", "safe.bareRepository=all", "-C", db_text.as_str()];
    all.extend_from_slice(args);
    // Discovery may not climb out of a missing or corrupt db into a checkout.
    let ceiling = db.parent().and_then(|parent| parent.canonicalize().ok());
    run_in(&all, protocols, ceiling.as_deref())
}

#[cfg(test)]
pub(crate) fn bare_for_test(db: &Path, args: &[&str]) -> Result<String, String> {
    bare(db, args, "file")
}

/// `git <args>` and its trimmed stdout.
fn run(args: &[&str], protocols: &str) -> Result<String, String> {
    run_in(args, protocols, None)
}

fn run_in(args: &[&str], protocols: &str, ceiling: Option<&Path>) -> Result<String, String> {
    let mut command = Command::new("git");
    // The caller's repository variables must not redirect our git.
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        // Nor its config, hooks or helpers. `GIT_SSH_COMMAND` stays.
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_TEMPLATE_DIR",
        "GIT_EXEC_PATH",
    ] {
        command.env_remove(var);
    }
    for (var, _) in std::env::vars_os() {
        let text = var.to_string_lossy();
        if text.starts_with("GIT_CONFIG_KEY_") || text.starts_with("GIT_CONFIG_VALUE_") {
            command.env_remove(&var);
        }
    }
    if let Some(ceiling) = ceiling {
        command.env("GIT_CEILING_DIRECTORIES", ceiling);
    }
    // A checkout's bytes, and so its checksum, are the same on every system:
    // the machine's `core.autocrlf` and `core.eol` (a Windows git defaults to
    // `autocrlf=true`) must not rewrite a dependency's line endings.
    let output = command
        .env("GIT_ALLOW_PROTOCOL", protocols)
        .args(["-c", "core.autocrlf=false", "-c", "core.eol=lf"])
        .args(args)
        .output()
        .map_err(|why| format!("cannot run `git`: {why}"))?;
    if !output.status.success() {
        let text = String::from_utf8_lossy(&output.stderr);
        let line = text
            .lines()
            .next()
            .unwrap_or("git failed")
            .trim()
            .to_string();
        return Err(line);
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
