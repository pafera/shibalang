//! The package registry client: index, tarballs and credentials (SPEC §12.3).
//!
//! A registry holds three things: `index.json` (the search listing),
//! `index/<name>.json` (one package's versions) and
//! `packages/<name>/<name>-<version>.tar` (the tarballs, whose SHA-256 the
//! index records). v0.2 implements the `file://` form, so a registry is a
//! directory and a test needs no server; publishing to an `http` registry is
//! refused rather than attempted.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::git::home;
use crate::semver::{Version, VersionReq};

/// The public registry, which GitHub Pages serves for the project's account.
pub const PUBLIC: &str = "https://pafera.github.io/shiba-packages";

/// The repository that takes the public registry's submissions.
const PUBLIC_SUBMIT: &str = "pafera/shiba-packages";

/// The registry a command talks to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registry {
    /// The name `[registries.<name>]` gives it.
    pub name: String,
    /// Its index URL.
    pub index: String,
}

/// One published version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    /// `sha256:<hex>` over the tarball's bytes.
    pub checksum: String,
    #[serde(default)]
    pub yanked: bool,
}

/// One package's index file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub versions: Vec<Release>,
}

/// The search listing: every package the registry holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    #[serde(default)]
    pub packages: Vec<Entry>,
}

/// One line of the search listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// The highest version that is not yanked.
    pub latest: String,
}

/// What `publish` wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    pub name: String,
    pub version: String,
    pub checksum: String,
    pub path: PathBuf,
}

/// The registry `name` names, or the default one.
pub fn find(name: Option<&str>) -> Result<Registry, String> {
    let wanted = name.unwrap_or("default");
    if wanted == "default" {
        // `SHIBA_REGISTRY` points the default registry at a directory, which
        // is how a test publishes without a server or a config file.
        if let Some(index) = std::env::var_os("SHIBA_REGISTRY") {
            return Ok(Registry {
                name: String::from("default"),
                index: index.to_string_lossy().into_owned(),
            });
        }
    }
    let path = home().join("config.toml");
    let text = fs::read_to_string(&path).unwrap_or_default();
    let config: toml::Value = text
        .parse()
        .map_err(|why| format!("`{}` is not valid TOML: {why}", path.display()))?;
    let index = config
        .get("registries")
        .and_then(|registries| registries.get(wanted))
        .and_then(|registry| registry.get("index"))
        .and_then(toml::Value::as_str);
    if let Some(index) = index {
        return Ok(Registry {
            name: wanted.to_string(),
            index: index.to_string(),
        });
    }
    if wanted == "default" {
        return Ok(Registry {
            name: String::from("default"),
            index: String::from(PUBLIC),
        });
    }
    Err(format!(
        "no registry named `{wanted}`; add `[registries.{wanted}] index = \"…\"` to `{}`",
        path.display()
    ))
}

/// The `file://` index a release tarball ships beside `shibac`, when it has
/// one: a `registry/` directory holding `index.json`.
fn shipped_in(exe_dir: &Path) -> Option<String> {
    let dir = exe_dir.join("registry");
    dir.join("index.json")
        .is_file()
        .then(|| format!("file://{}", dir.display()))
}

/// [`shipped_in`] for the directory holding this executable.
fn shipped() -> Option<String> {
    shipped_in(std::env::current_exe().ok()?.parent()?)
}

/// What answers for the public registry when it cannot: the first-party
/// packages a release ships beside `shibac`.
fn fallback(registry: &Registry) -> Option<Registry> {
    (registry.index == PUBLIC)
        .then(shipped)?
        .map(|index| Registry {
            name: registry.name.clone(),
            index,
        })
}

/// The GitHub repository (`owner/name`) that takes `registry`'s submissions:
/// `submit` in its `[registries.<name>]`.
fn submit_repo(registry: &Registry) -> Option<String> {
    if registry.index == PUBLIC {
        return Some(String::from(PUBLIC_SUBMIT));
    }
    let text = fs::read_to_string(home().join("config.toml")).ok()?;
    let config: toml::Value = text.parse().ok()?;
    let entry = config.get("registries")?.get(&registry.name)?;
    // `SHIBA_REGISTRY` may have replaced the index this entry describes.
    if entry.get("index")?.as_str()? != registry.index {
        return None;
    }
    let repo = entry.get("submit")?.as_str()?;
    is_repo(repo).then(|| repo.to_string())
}

/// Whether `text` is a GitHub `owner/name`.
fn is_repo(text: &str) -> bool {
    let plain = |part: &str| {
        !part.is_empty()
            && !part.starts_with('.')
            && (part.chars()).all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    text.split_once('/')
        .is_some_and(|(owner, name)| plain(owner) && plain(name))
}

/// The directory a `file://` index names.
fn local(registry: &Registry) -> Result<PathBuf, String> {
    let Some(path) = registry.index.strip_prefix("file://") else {
        return Err(format!(
            "`{}` is not a `file://` index, and `[registries.{}]` has no `submit = \"owner/repo\"`",
            registry.index, registry.name
        ));
    };
    Ok(PathBuf::from(path))
}

/// The parsed manifest of the package at `root`.
fn manifest_of(root: &Path) -> Result<crate::Manifest, String> {
    let manifest_path = root.join(crate::MANIFEST);
    let text = crate::lockfile::read_regular(&manifest_path)
        .map_err(|why| format!("`{}`: {why}", manifest_path.display()))?;
    let (manifest, sink) = crate::Manifest::parse(&text, shiba_span::FileId(0));
    if let Some(diagnostic) = sink.diagnostics().first() {
        return Err(format!(
            "`{}`: {}",
            manifest_path.display(),
            diagnostic.message
        ));
    }
    manifest.ok_or_else(|| format!("`{}` does not parse", manifest_path.display()))
}

/// A version to submit to a registry that takes GitHub pull requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    pub name: String,
    pub version: String,
    /// The file the pull request adds, and its text.
    pub file: String,
    pub text: String,
    /// The GitHub page that proposes it.
    pub url: String,
}

/// Whether `registry` takes submissions rather than files.
#[must_use]
pub fn takes_submissions(registry: &Registry) -> bool {
    local(registry).is_err() && submit_repo(registry).is_some()
}

/// The submission for the package at `root`: the pushed commit that holds it.
pub fn submission(root: &Path, registry: &Registry) -> Result<Submission, String> {
    let repo = submit_repo(registry)
        .ok_or_else(|| format!("the registry `{}` takes no submissions", registry.name))?;
    let manifest = manifest_of(root)?;
    let package = &manifest.package;
    for (key, value) in [
        ("description", &package.description),
        ("license", &package.license),
    ] {
        if value.as_ref().is_none_or(|text| text.trim().is_empty()) {
            return Err(format!(
                "a public package needs `{key}` in `[package]` of `shiba.toml`"
            ));
        }
    }
    let version = package.version.to_string();
    if fetch_index(registry, &package.name, false)
        .is_ok_and(|index| index.versions.iter().any(|held| held.version == version))
    {
        return Err(format!(
            "`{} {version}` is already published; bump the version",
            package.name
        ));
    }
    let commit = git(root, &["rev-parse", "--verify", "HEAD"])
        .map_err(|why| format!("a public package is published from a git commit: {why}"))?;
    if !git(root, &["status", "--porcelain", "--", "."])?.is_empty() {
        return Err(String::from(
            "the package has changes that are not committed; commit and push them first",
        ));
    }
    if git(root, &["branch", "--remotes", "--contains", &commit])?.is_empty() {
        return Err(format!("commit {commit} is not pushed; push it first"));
    }
    let remote = git(root, &["remote", "get-url", "origin"])?;
    let source = github_repo(&remote).ok_or_else(|| {
        String::from(
            "the git remote `origin` is not a GitHub repository, which a public package needs",
        )
    })?;
    let mut text = format!("source = \"https://github.com/{source}\"\ncommit = \"{commit}\"\n");
    let prefix = git(root, &["rev-parse", "--show-prefix"])?;
    let prefix = prefix.trim_end_matches('/');
    if !prefix.is_empty() {
        text.push_str(&format!("path = {}\n", toml::Value::from(prefix)));
    }
    let file = version_file(&package.name, &version);
    let url = format!(
        "https://github.com/{repo}/new/main?filename={}&value={}",
        percent(&file),
        percent(&text)
    );
    Ok(Submission {
        name: package.name.clone(),
        version,
        file,
        text,
        url,
    })
}

/// Where a submission repository keeps one version.
fn version_file(name: &str, version: &str) -> String {
    format!("packages/{name}/{version}.toml")
}

/// What `git` prints for `args` in `root`, trimmed.
fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|why| format!("`git` could not run: {why}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The `owner/name` of a GitHub remote; never the user or token in its URL.
fn github_repo(remote: &str) -> Option<String> {
    let path = if let Some(path) = remote.strip_prefix("git@github.com:") {
        path
    } else {
        let rest = remote
            .strip_prefix("https://")
            .or_else(|| remote.strip_prefix("ssh://"))?;
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next()?;
        host.eq_ignore_ascii_case("github.com").then_some(path)?
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    is_repo(path).then(|| path.to_string())
}

/// `text` percent-encoded for a query value.
fn percent(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Mark `name version` as withdrawn, or not: no new resolve picks it, and a
/// lockfile that pins it still works. `Some` is the page to edit instead,
/// for a registry that takes submissions.
pub fn yank(
    registry: &Registry,
    name: &str,
    version: &str,
    yanked: bool,
) -> Result<Option<String>, String> {
    checked_name(name)?;
    if Version::parse(version).is_none() || version.contains(['/', '\\']) {
        return Err(format!("`{version}` is not a version"));
    }
    if takes_submissions(registry) {
        return Ok(submit_repo(registry).map(|repo| {
            let file = version_file(name, version);
            format!("https://github.com/{repo}/edit/main/{}", percent(&file))
        }));
    }
    let dir = local(registry)?;
    let mut index = read_index(&dir, name)?;
    let Some(release) = (index.versions.iter_mut()).find(|held| held.version == version) else {
        return Err(format!("`{name} {version}` is not published"));
    };
    release.yanked = yanked;
    write_json(&dir.join("index").join(format!("{name}.json")), &index)?;
    list(&dir, &index)?;
    Ok(None)
}

/// Write `index`'s line of the search listing; a package with no version left
/// to pick has none.
fn list(dir: &Path, index: &Index) -> Result<(), String> {
    let mut listing = read_listing(dir)?;
    listing.packages.retain(|entry| entry.name != index.name);
    let latest = latest_of(index);
    if !latest.is_empty() {
        listing.packages.push(Entry {
            name: index.name.clone(),
            description: index.description.clone(),
            latest,
        });
    }
    listing
        .packages
        .sort_by(|left, right| left.name.cmp(&right.name));
    write_json(&dir.join("index.json"), &listing)
}

/// Publish the package at `root` to `registry`, returning what was written.
pub fn publish(root: &Path, registry: &Registry) -> Result<Published, String> {
    let dir = local(registry)?;
    let manifest = manifest_of(root)?;
    let package = &manifest.package;
    let version = package.version.to_string();
    let tarball = tarball_of(root, &manifest, &registry.name)?;
    let checksum = checksum_of(&tarball);
    let path = dir
        .join("packages")
        .join(&package.name)
        .join(format!("{}-{version}.tar", package.name));
    let mut index = read_index(&dir, &package.name)?;
    if index
        .versions
        .iter()
        .any(|release| release.version == version)
        || path.exists()
    {
        return Err(format!(
            "`{} {version}` is already published; bump the version",
            package.name
        ));
    }
    write(&path, &tarball)?;

    index.name.clone_from(&package.name);
    if let Some(description) = &package.description {
        index.description.clone_from(description);
    }
    index.versions.push(Release {
        version: version.clone(),
        checksum: checksum.clone(),
        yanked: false,
    });
    // As semver: `1.10.0` is above `1.9.0`, which a string compare gets wrong.
    index
        .versions
        .sort_by_cached_key(|release| (Version::parse(&release.version), release.version.clone()));
    write_json(
        &dir.join("index").join(format!("{}.json", package.name)),
        &index,
    )?;

    list(&dir, &index)?;
    Ok(Published {
        name: package.name.clone(),
        version,
        checksum,
        path,
    })
}

/// Every package `registry` lists whose name or description holds `term`.
pub fn search(term: &str, registry: &Registry) -> Result<Vec<Entry>, String> {
    let needle = term.to_lowercase();
    let listing = match local(registry) {
        Ok(dir) => read_listing(&dir)?,
        Err(_) => match (fetch(registry, "index.json"), fallback(registry)) {
            (Ok(bytes), _) => serde_json::from_slice(&bytes)
                .map_err(|why| format!("the listing of `{}`: {why}", registry.name))?,
            (Err(_), Some(shipped)) => read_listing(&local(&shipped)?)?,
            (Err(why), None) => return Err(why),
        },
    };
    Ok(listing
        .packages
        .into_iter()
        .filter(|entry| {
            entry.name.to_lowercase().contains(&needle)
                || entry.description.to_lowercase().contains(&needle)
        })
        .collect())
}

/// Record `token` for `registry`, returning the file it was written to.
///
/// The token is never printed: a registry that needs one is told to read it
/// from here, and no command echoes it.
pub fn login(registry: &Registry, token: &str) -> Result<PathBuf, String> {
    if token.trim().is_empty() {
        return Err("a token cannot be empty".to_string());
    }
    let path = home().join("credentials.toml");
    #[cfg(unix)]
    if fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(format!(
            "`{}` is a symbolic link; refusing to write credentials through it",
            path.display()
        ));
    }
    let text = fs::read_to_string(&path).unwrap_or_default();
    let mut config: toml::Value = text
        .parse()
        // `why` alone would quote the offending line, which holds a token.
        .map_err(|why: toml::de::Error| {
            format!("`{}` is not valid TOML: {}", path.display(), why.message())
        })?;
    let table = config
        .as_table_mut()
        .ok_or_else(|| format!("`{}` is not a table", path.display()))?;
    let tokens = table
        .entry(String::from("tokens"))
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    let tokens = tokens.as_table_mut().ok_or_else(|| {
        format!(
            "`{}` has a `tokens` key that is not a table",
            path.display()
        )
    })?;
    tokens.insert(
        registry.name.clone(),
        toml::Value::String(token.to_string()),
    );
    // The token goes only to the origin it was logged in at.
    let origins = table
        .entry(String::from("origins"))
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    if let Some(origins) = origins.as_table_mut() {
        match origin_of(&registry.index) {
            Some(origin) => origins.insert(registry.name.clone(), toml::Value::String(origin)),
            None => origins.remove(&registry.name),
        };
    }
    let text = toml::to_string(&config)
        .map_err(|why| format!("`{}` could not be written: {why}", path.display()))?;
    write_private(&path, text.as_bytes())?;
    Ok(path)
}

/// Write `bytes` to `path` readable by the owner alone (`0600`), in a `0700`
/// directory: the directory is created `0700` when absent, and an existing one
/// must be writable by its owner alone (and is left as it is). A symlink
/// at either path is refused rather than followed.
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let fail = |why: std::io::Error| format!("`{}`: {why}", path.display());
    if let Some(parent) = path.parent() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            match fs::symlink_metadata(parent) {
                Ok(meta) => {
                    let mode = meta.permissions().mode() & 0o777;
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(format!(
                            "`{}` is not a directory; refusing to store credentials there",
                            parent.display()
                        ));
                    }
                    // SAFETY: `geteuid` reads a process credential and touches no memory.
                    if meta.uid() != unsafe { libc::geteuid() } {
                        return Err(format!(
                            "`{}` is owned by another user; refusing to store credentials there",
                            parent.display()
                        ));
                    }
                    if mode & 0o022 != 0 {
                        return Err(format!(
                            "`{}` is mode {mode:04o}; refusing to store credentials in a directory others can write (chmod go-w it)",
                            parent.display()
                        ));
                    }
                }
                Err(why) if why.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir_all(parent).map_err(fail)?;
                    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(fail)?;
                }
                Err(why) => return Err(fail(why)),
            }
        }
        #[cfg(not(unix))]
        fs::create_dir_all(parent).map_err(fail)?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path).map_err(|why| {
        #[cfg(unix)]
        if why.raw_os_error() == Some(libc::ELOOP) {
            return format!(
                "`{}` is a symbolic link; refusing to write credentials through it",
                path.display()
            );
        }
        fail(why)
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = file.metadata().map_err(fail)?;
        if !meta.is_file() {
            return Err(format!(
                "`{}` is not a regular file; refusing to write credentials there",
                path.display()
            ));
        }
        // SAFETY: `geteuid` reads a process credential and touches no memory.
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(format!(
                "`{}` is owned by another user; refusing to write credentials there",
                path.display()
            ));
        }
        // `fchmod` on the open descriptor: the path is never re-resolved.
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(fail)?;
    }
    file.set_len(0).map_err(fail)?;
    std::io::Write::write_all(&mut file, bytes).map_err(fail)
}

/// `scheme://host[:port]` of an `https` URL, lower-cased with the default port
/// dropped. `None` for anything else, and for an authority that is not a plain
/// `host[:port]` (userinfo, a backslash, glob characters): `curl` and this
/// parser could disagree about which host such a URL names.
fn origin_of(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?.to_lowercase();
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (inner, after) = inner.split_once(']')?;
        let plain = !inner.is_empty()
            && inner
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.');
        let port = match after {
            "" => None,
            after => Some(after.strip_prefix(':')?),
        };
        (plain.then(|| format!("[{inner}]"))?, port)
    } else {
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority.as_str(), None),
        };
        let plain = !host.is_empty()
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
        (plain.then(|| host.to_string())?, port)
    };
    let port = match port {
        None => None,
        Some(port)
            if !port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit()) =>
        {
            (port != "443").then_some(port)
        }
        Some(_) => return None,
    };
    Some(match port {
        Some(port) => format!("https://{host}:{port}"),
        None => format!("https://{host}"),
    })
}

/// What `credentials.toml` holds for a registry.
enum Credential {
    None,
    /// A token logged in at the registry's own origin.
    Token(String),
    /// A token from before origins were stored, or for another origin: never sent.
    Unbound,
}

fn credential(registry: &Registry) -> Credential {
    let Some(config) = fs::read_to_string(home().join("credentials.toml"))
        .ok()
        .and_then(|text| text.parse::<toml::Value>().ok())
    else {
        return Credential::None;
    };
    let Some(token) = config
        .get("tokens")
        .and_then(|tokens| tokens.get(&registry.name))
        .and_then(toml::Value::as_str)
    else {
        return Credential::None;
    };
    let stored = config
        .get("origins")
        .and_then(|origins| origins.get(&registry.name))
        .and_then(toml::Value::as_str);
    match (stored, origin_of(&registry.index)) {
        (Some(stored), Some(now)) if stored == now => Credential::Token(token.to_string()),
        _ => Credential::Unbound,
    }
}

/// The token `registry` was logged in with at its current origin, when there is one.
#[must_use]
pub fn token(registry: &Registry) -> Option<String> {
    match credential(registry) {
        Credential::Token(token) => Some(token),
        _ => None,
    }
}

/// The highest version a package lists that is not yanked.
fn latest_of(index: &Index) -> String {
    index
        .versions
        .iter()
        .filter(|release| !release.yanked)
        // As semver: `1.10.0` is above `1.9.0`, which a string compare gets wrong.
        .filter_map(|release| Some((Version::parse(&release.version)?, &release.version)))
        .max_by(|left, right| left.0.cmp(&right.0))
        .map(|(_, text)| text.clone())
        .unwrap_or_default()
}

fn read_index(dir: &Path, name: &str) -> Result<Index, String> {
    let path = dir.join("index").join(format!("{name}.json"));
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(Index::default());
    };
    serde_json::from_str(&text).map_err(|why| format!("`{}`: {why}", path.display()))
}

fn read_listing(dir: &Path) -> Result<Listing, String> {
    let path = dir.join("index.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(Listing::default());
    };
    serde_json::from_str(&text).map_err(|why| format!("`{}`: {why}", path.display()))
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let text =
        serde_json::to_string_pretty(value).map_err(|why| format!("{why} could not be written"))?;
    write(path, format!("{text}\n").as_bytes())
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|why| format!("`{}`: {why}", parent.display()))?;
    }
    fs::write(path, bytes).map_err(|why| format!("`{}`: {why}", path.display()))
}

/// `sha256:<hex>` over `bytes`.
#[must_use]
pub fn checksum_of(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    format!("sha256:{}", shiba_span::hex(&digest))
}

// ---- installing -----------------------------------------------------------

/// Where a version was unpacked, and what it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// The directory holding the package's `shiba.toml`.
    pub root: PathBuf,
    pub version: Version,
    /// `sha256:<hex>` of the tarball the index records.
    pub checksum: String,
}

/// The file an unpacked version records its tarball's checksum in.
const MARKER: &str = ".shiba-checksum";

/// The file an unpacked version records the hash of its own tree in.
const TREE: &str = ".shiba-tree";

/// `sha256:<hex>` over every path and file body below `dir`, but for the two
/// marker files; `None` when something cannot be read. A symlink or other
/// special file hashes as its kind, so planting one changes the hash.
fn tree_hash(dir: &Path) -> Option<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Option<Vec<u8>>)>) -> Option<()> {
        for entry in fs::read_dir(dir).ok()? {
            let path = entry.ok()?.path();
            let rel = path.strip_prefix(root).ok()?.to_string_lossy().into_owned();
            if rel == MARKER || rel == TREE {
                continue;
            }
            let kind = fs::symlink_metadata(&path).ok()?.file_type();
            if kind.is_dir() {
                out.push((format!("{rel}/"), None));
                walk(root, &path, out)?;
            } else if kind.is_file() {
                out.push((rel, Some(fs::read(&path).ok()?)));
            } else {
                out.push((format!("{rel}?"), None));
            }
        }
        Some(())
    }
    let mut files = Vec::new();
    walk(dir, dir, &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    for (name, body) in files {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(body.unwrap_or_default());
        hasher.update([0]);
    }
    Some(format!("tree:{}", shiba_span::hex(&hasher.finalize())))
}

/// Whether `dir` holds the version with `checksum`, unedited since unpacking.
fn intact(dir: &Path, checksum: &str) -> bool {
    let read = |name: &str| fs::read_to_string(dir.join(name)).ok();
    read(MARKER).is_some_and(|held| held.trim() == checksum)
        && read(TREE).is_some_and(|held| tree_hash(dir).is_some_and(|now| held.trim() == now))
}

/// The directory a registry's packages are unpacked under.
#[must_use]
pub fn cache_dir(registry: &Registry) -> PathBuf {
    let digest = Sha256::digest(registry.index.as_bytes());
    home().join("registry").join(shiba_span::hex(&digest[..8]))
}

/// What one resolve has read, so that each is read once.
#[derive(Debug, Default)]
pub struct Cache {
    /// By registry URL and package name.
    indexes: HashMap<(String, String), Index>,
    /// The unpacked packages known to be whole, with their checksum.
    whole: HashSet<(PathBuf, String)>,
    /// Those whose native declarations stay inside them.
    pub(crate) safe: HashSet<PathBuf>,
}

/// What [`install`] is asked for.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub name: &'a str,
    pub req: &'a VersionReq,
    /// Every requirement the graph puts on `name`: the chosen version must
    /// satisfy each one that allows a version of its semver-compatible range.
    pub others: &'a [VersionReq],
    /// Each version of `name` that `shiba.lock` names, with its checksum.
    pub pins: &'a [(Version, &'a str)],
    /// Read only the cache.
    pub offline: bool,
}

/// Why [`install`] failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// Versions satisfy `req`, but none satisfies every requirement of its
    /// range (`E1007`), rather than any other failure (`E1002`).
    pub conflict: bool,
    pub why: String,
}

impl From<String> for Refused {
    fn from(why: String) -> Refused {
        Refused {
            conflict: false,
            why,
        }
    }
}

/// The versions of `name`, read once for each `cache`.
pub(crate) fn index_of<'a>(
    registry: &Registry,
    name: &str,
    offline: bool,
    cache: &'a mut Cache,
) -> Result<&'a Index, Refused> {
    checked_name(name)?;
    let key = (registry.index.clone(), name.to_string());
    if !cache.indexes.contains_key(&key) {
        // `--offline` forbids the network, not a directory: a `file://`
        // index is read like the cache is, so a shipped registry still works.
        let index = if offline && local(registry).is_err() {
            let mut versions = cached(registry, name);
            if let Some(shipped) = fallback(registry) {
                add_missing(&mut versions, index_at(&shipped, name)?.versions);
            }
            if versions.is_empty() {
                return Err(Refused::from(format!(
                    "`{name}` is not in the package cache, and `--offline` forbids fetching it"
                )));
            }
            Index {
                name: name.to_string(),
                description: String::new(),
                versions,
            }
        } else {
            let index = fetch_index(registry, name, false)?;
            if index.versions.is_empty() {
                return Err(Refused::from(format!(
                    "`{name}` has no published version in `{}`",
                    registry.index
                )));
            }
            index
        };
        cache.indexes.insert(key.clone(), index);
    }
    Ok(&cache.indexes[&key])
}

/// Install the highest version `request` allows: from the cache when it holds
/// the tarball, from the registry otherwise, and never from the network when
/// `offline` is set.
pub fn install(
    registry: &Registry,
    request: &Request<'_>,
    cache: &mut Cache,
) -> Result<Installed, Refused> {
    let Request {
        name,
        req,
        others,
        pins,
        offline,
    } = *request;
    let index = index_of(registry, name, offline, cache)?;
    let release = choose(index, req, others, pins)?;
    let version = Version::parse(&release.version)
        .ok_or_else(|| format!("`{}` is not a version", release.version))?;
    let root = cache_dir(registry)
        .join("src")
        .join(format!("{name}-{version}"));
    // The lock's checksum is checked before the cache answers: a cache hit
    // must not hide a lockfile the registry disagrees with.
    for (_, pinned) in pins.iter().filter(|(pinned, _)| *pinned == version) {
        if *pinned != release.checksum {
            return Err(Refused::from(format!(
                "`{name} {version}` is {} in `{}`, but `shiba.lock` pins {pinned}",
                release.checksum, registry.index
            )));
        }
    }
    // An edited tree is not trusted: it is unpacked again.
    let whole = (root.clone(), release.checksum.clone());
    if cache.whole.contains(&whole) || intact(&root, &release.checksum) {
        cache.whole.insert(whole);
        return Ok(Installed {
            root,
            version,
            checksum: release.checksum,
        });
    }
    if offline && local(registry).is_err() && fallback(registry).is_none() {
        return Err(Refused::from(format!(
            "`{name} {version}` is not in the cache, and `--offline` forbids fetching it"
        )));
    }
    let by = |why: String| format!("`{name} {version}`: {why}");
    let tarball = fetch_tarball(registry, name, &release.version, offline).map_err(by)?;
    let actual = checksum_of(&tarball);
    if actual != release.checksum {
        return Err(Refused::from(format!(
            "`{name} {version}` is {actual}, but `{}` indexes {}",
            registry.index, release.checksum
        )));
    }
    install_tarball(&tarball, &root, &release.checksum).map_err(by)?;
    cache.whole.insert(whole);
    Ok(Installed {
        root,
        version,
        checksum: release.checksum,
    })
}

/// The semver-compatible range `version` is in: its major, or its minor for
/// `0.x`, or its patch for `0.0.x`.
fn range_of(version: &Version) -> (u64, Option<u64>, Option<u64>) {
    match (version.major, version.minor) {
        (0, 0) => (0, Some(0), Some(version.patch)),
        (0, minor) => (0, Some(minor), None),
        (major, _) => (major, None, None),
    }
}

/// Those of `versions` that satisfy every requirement in `others` that allows
/// some version of the same range. They are highest first if `versions` are.
pub(crate) fn fitting<'a>(versions: &'a [Version], others: &[VersionReq]) -> Vec<&'a Version> {
    let mut ranges: BTreeMap<_, Vec<(&Version, bool)>> = BTreeMap::new();
    for version in versions {
        let range = ranges.entry(range_of(version)).or_default();
        range.push((version, true));
    }
    for other in others {
        for range in ranges.values_mut() {
            if range.iter().any(|(version, _)| other.matches(version)) {
                for (version, fits) in range {
                    *fits &= other.matches(version);
                }
            }
        }
    }
    let all = ranges.into_values().rev().flatten();
    all.filter_map(|(version, fits)| fits.then_some(version))
        .collect()
}

/// The version `req` takes: the highest that is [`fitting`], but a pinned one
/// before all others.
fn fit<'a>(
    versions: &'a [Version],
    req: &VersionReq,
    others: &[VersionReq],
    pins: &[Version],
) -> Option<&'a Version> {
    (fitting(versions, others).into_iter())
        .filter(|version| req.matches(version))
        .max_by_key(|version| (pins.contains(version), *version))
}

/// The release [`fit`] gives.
fn choose(
    index: &Index,
    req: &VersionReq,
    others: &[VersionReq],
    pins: &[(Version, &str)],
) -> Result<Release, Refused> {
    let pins: Vec<Version> = pins.iter().map(|(version, _)| version.clone()).collect();
    let (versions, releases): (Vec<Version>, Vec<&Release>) = index
        .versions
        .iter()
        .filter_map(|release| Some((Version::parse(&release.version)?, release)))
        // A lockfile keeps working after a version it pins is yanked.
        .filter(|(version, release)| !release.yanked || pins.contains(version))
        .unzip();
    if let Some(found) = fit(&versions, req, others, &pins) {
        let at = versions.iter().position(|version| version == found);
        return Ok(releases[at.unwrap_or_default()].clone());
    }
    if !versions.iter().any(|version| req.matches(version)) {
        let held: Vec<&str> = releases
            .iter()
            .map(|release| release.version.as_str())
            .collect();
        return Err(Refused::from(if held.is_empty() {
            format!("`{}` has no published version", index.name)
        } else {
            format!(
                "no version of `{}` satisfies `{req}`; the registry has {}",
                index.name,
                held.join(", ")
            )
        }));
    }
    let mut wanted = vec![req.to_string()];
    for other in others.iter().map(ToString::to_string) {
        if !wanted.contains(&other) {
            wanted.push(other);
        }
    }
    Err(Refused {
        conflict: true,
        why: format!(
            "no version of `{}` satisfies all of `{}`",
            index.name,
            wanted.join("`, `")
        ),
    })
}

/// The versions of `name` the cache holds, each with its recorded checksum.
fn cached(registry: &Registry, name: &str) -> Vec<Release> {
    let mut out = Vec::new();
    let dir = cache_dir(registry).join("src");
    let Ok(entries) = fs::read_dir(&dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let held = entry.file_name().to_string_lossy().into_owned();
        // An unpack in progress.
        if held.contains(".tmp.") {
            continue;
        }
        let Some(rest) = held.strip_prefix(&format!("{name}-")) else {
            continue;
        };
        if Version::parse(rest).is_none() {
            continue;
        }
        let Ok(checksum) = fs::read_to_string(entry.path().join(MARKER)) else {
            continue;
        };
        out.push(Release {
            version: rest.to_string(),
            checksum: checksum.trim().to_string(),
            yanked: false,
        });
    }
    out
}

/// One package's index: the registry's versions, and the ones shipped beside
/// `shibac` that it does not hold. `offline` asks no server.
pub fn fetch_index(registry: &Registry, name: &str, offline: bool) -> Result<Index, String> {
    checked_name(name)?;
    let asked = if offline && local(registry).is_err() {
        Err(format!(
            "`--offline` forbids asking the registry `{}`",
            registry.name
        ))
    } else {
        // One that is damaged is an error, not a reason for older versions.
        match read_index_at(registry, name) {
            Ok(index) => Ok(index.map_err(|why| format!("the index of `{name}`: {why}"))?),
            Err(why) => Err(why),
        }
    };
    let shipped = fallback(registry)
        .and_then(|shipped| index_at(&shipped, name).ok())
        .filter(|index| !index.versions.is_empty());
    match (asked, shipped) {
        (Ok(mut index), Some(shipped)) => {
            add_missing(&mut index.versions, shipped.versions);
            Ok(index)
        }
        (Err(_), Some(shipped)) => Ok(shipped),
        (asked, None) => asked,
    }
}

/// Add the releases of `more` whose version `held` lacks.
fn add_missing(held: &mut Vec<Release>, more: Vec<Release>) {
    for release in more {
        if !held.iter().any(|have| have.version == release.version) {
            held.push(release);
        }
    }
}

fn index_at(registry: &Registry, name: &str) -> Result<Index, String> {
    read_index_at(registry, name)?.map_err(|why| format!("the index of `{name}`: {why}"))
}

/// The index, or why it is damaged. The outer `Err` is that there is no answer.
fn read_index_at(registry: &Registry, name: &str) -> Result<Result<Index, String>, String> {
    let bytes = if let Some(dir) = registry.index.strip_prefix("file://") {
        let path = Path::new(dir).join("index").join(format!("{name}.json"));
        match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(why) if why.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Ok(Index {
                    name: name.to_string(),
                    ..Index::default()
                }))
            }
            Err(why) => return Ok(Err(format!("`{}`: {why}", path.display()))),
        }
    } else {
        fetch(registry, &format!("index/{name}.json"))?
    };
    let index: Index = match serde_json::from_slice(&bytes) {
        Ok(index) => index,
        Err(why) => return Ok(Err(why.to_string())),
    };
    let is_wrong = |release: &&Release| Version::parse(&release.version).is_none();
    Ok(match index.versions.iter().find(is_wrong) {
        Some(release) => Err(format!("`{}` is not a version", release.version)),
        None => Ok(index),
    })
}

/// One version's tarball, as the registry holds it.
pub fn fetch_tarball(
    registry: &Registry,
    name: &str,
    version: &str,
    offline: bool,
) -> Result<Vec<u8>, String> {
    checked_name(name)?;
    if Version::parse(version).is_none() || version.contains(['/', '\\']) {
        return Err(format!("`{version}` is not a version"));
    }
    let file = format!("packages/{name}/{name}-{version}.tar");
    let asked = if offline && local(registry).is_err() {
        Err(format!("`--offline` forbids fetching `{name} {version}`"))
    } else {
        fetch(registry, &file)
    };
    asked.or_else(|why| match fallback(registry) {
        Some(shipped) => fetch(&shipped, &file).map_err(|_| why),
        None => Err(why),
    })
}

/// One file of the registry: read from a directory, or `curl`ed over https.
fn fetch(registry: &Registry, relative: &str) -> Result<Vec<u8>, String> {
    if let Some(dir) = registry.index.strip_prefix("file://") {
        let path = Path::new(dir).join(relative);
        return fs::read(&path).map_err(|why| format!("`{}`: {why}", path.display()));
    }
    if !registry.index.starts_with("https://") {
        return Err(format!(
            "`{}` is not a registry v0.5 reads: use `file://` or `https://`",
            registry.index
        ));
    }
    if origin_of(&registry.index).is_none() {
        return Err(format!(
            "`{}` is not a plain `https://host[:port]/…` registry: userinfo, backslashes and glob characters are refused",
            registry.index
        ));
    }
    let url = format!("{}/{relative}", registry.index.trim_end_matches('/'));
    let config = token(registry).map(|token| curl_config(&token));
    let mut command = std::process::Command::new("curl");
    command
        .args(curl_args(&url, config.is_some()))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(if config.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        });
    let mut child = command
        .spawn()
        .map_err(|why| format!("`curl` could not run: {why}"))?;
    if let (Some(config), Some(mut stdin)) = (config, child.stdin.take()) {
        // The token goes over stdin, not argv, where `ps` would show it.
        std::io::Write::write_all(&mut stdin, config.as_bytes())
            .map_err(|why| format!("`curl` could not run: {why}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|why| format!("`curl` could not run: {why}"))?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        let hint = if matches!(credential(registry), Credential::Unbound) {
            "; a stored token for this registry is not sent (it has no origin, or another one): run `shibac login` again"
        } else {
            ""
        };
        return Err(format!(
            "`{url}` could not be fetched: {}{hint}",
            why.trim()
        ));
    }
    Ok(output.stdout)
}

/// A `curl` config sending `token` as `Authorization: Bearer`.
fn curl_config(token: &str) -> String {
    let token = token.replace(['\r', '\n'], "");
    let value = format!("Authorization: Bearer {token}")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("header = \"{value}\"\n")
}

/// `curl`'s arguments for `url`: https only, redirects included, time-limited.
/// With `config`, `curl` also reads its options (the token header) from stdin.
fn curl_args(url: &str, config: bool) -> Vec<String> {
    // `--globoff`: `{}` and `[]` in the URL are not curl's to expand.
    let mut args: Vec<String> = if config {
        vec!["-K".into(), "-".into()]
    } else {
        vec![]
    };
    args.extend(
        [
            "-fsSL",
            "--globoff",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "30",
            "--max-time",
            "300",
            url,
        ]
        .map(String::from),
    );
    args
}

/// `Err` unless `name` is a package name, which is safe in a path.
fn checked_name(name: &str) -> Result<(), String> {
    if crate::manifest::is_valid_name(name) {
        return Ok(());
    }
    Err(format!("`{name}` is not a package name"))
}

/// Unpack `tarball` to `root` with its checksum marker, all or nothing: it is
/// unpacked beside `root`, then renamed into place.
fn install_tarball(tarball: &[u8], root: &Path, checksum: &str) -> Result<(), String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let mut name = root.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".tmp.{}.{nanos}", std::process::id()));
    let temp = root.with_file_name(name);
    let marker = format!("{checksum}\n");
    let unpacked =
        unpack(tarball, &temp).and_then(|()| write(&temp.join(MARKER), marker.as_bytes()));
    let unpacked = unpacked.and_then(|()| {
        let tree =
            tree_hash(&temp).ok_or_else(|| format!("`{}` could not be hashed", temp.display()))?;
        write(&temp.join(TREE), format!("{tree}\n").as_bytes())
    });
    if let Err(why) = unpacked {
        let _ = fs::remove_dir_all(&temp);
        return Err(why);
    }
    let holds = |dir: &Path| intact(dir, checksum);
    // A stale or partial directory from an older run is replaced.
    if root.exists() && !holds(root) {
        let _ = fs::remove_dir_all(root);
    }
    match fs::rename(&temp, root) {
        Ok(()) => Ok(()),
        // Another process won the race with the same tarball: use its copy.
        Err(_) if holds(root) => {
            let _ = fs::remove_dir_all(&temp);
            Ok(())
        }
        Err(why) => {
            let _ = fs::remove_dir_all(&temp);
            Err(format!("`{}`: {why}", root.display()))
        }
    }
}

/// Unpack a ustar tarball below `root`, refusing anything but regular files.
/// Every entry is checked before the first is written.
fn unpack(bytes: &[u8], root: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    let mut at = 0;
    while at + 512 <= bytes.len() {
        let header = &bytes[at..at + 512];
        if header.iter().all(|byte| *byte == 0) {
            break;
        }
        let name = field(header, 0, 100);
        let prefix = field(header, 345, 155);
        let size = octal(header, 124, 12)?;
        let kind = header[156];
        at += 512;
        let end = at
            .checked_add(size)
            .ok_or_else(|| String::from("a tar header names an impossible size"))?;
        if end > bytes.len() {
            return Err(String::from("the tarball ends in the middle of a file"));
        }
        let body = &bytes[at..end];
        at = end + (512 - size % 512) % 512;
        let full = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if kind == b'5' {
            continue;
        }
        if kind != b'0' && kind != 0 {
            return Err(format!(
                "`{full}` is not a regular file; a package tarball holds files only"
            ));
        }
        let Some(relative) = safe_name(&full) else {
            return Err(format!("`{full}` is not a path a package may hold"));
        };
        files.push((relative, body));
    }
    shiba_span::create_dir_all(root).map_err(|why| format!("`{}`: {why}", root.display()))?;
    for (relative, body) in files {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|why| format!("`{}`: {why}", parent.display()))?;
        }
        fs::write(&path, body).map_err(|why| format!("`{}`: {why}", path.display()))?;
    }
    Ok(())
}

/// The `len` bytes at `at` of a header, without trailing NULs.
fn field(header: &[u8], at: usize, len: usize) -> String {
    let slice = &header[at..at + len];
    let end = slice
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).into_owned()
}

/// An octal number in a tar header.
fn octal(header: &[u8], at: usize, len: usize) -> Result<usize, String> {
    let text = field(header, at, len);
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    usize::from_str_radix(text, 8).map_err(|_| format!("`{text}` is not an octal size"))
}

/// `name` as a relative path, or `None` when it could escape `root`.
fn safe_name(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let mut out = PathBuf::new();
    for part in name.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.contains('\\')
            || part.contains('\0')
            // `C:` is a drive on Windows.
            || part.contains(':')
        {
            return None;
        }
        out.push(part);
    }
    Some(out)
}

// ---- the tarball ---------------------------------------------------------

/// `text` with each `path` dependency replaced by the version that path holds:
/// a registry has no sibling directories.
fn versioned_paths(
    root: &Path,
    text: &str,
    dependencies: &[crate::Dependency],
    registry: &str,
) -> Result<String, String> {
    let mut versions = Vec::new();
    for dependency in dependencies {
        if let crate::DepSpec::Path { path, .. } = &dependency.spec {
            let file = root.join(path).join(crate::MANIFEST);
            let text = crate::lockfile::read_regular(&file)
                .map_err(|why| format!("`{}`: {why}", file.display()))?;
            let (manifest, _) = crate::Manifest::parse(&text, shiba_span::FileId(0));
            let manifest =
                manifest.ok_or_else(|| format!("`{}` does not parse", file.display()))?;
            versions.push((&dependency.name, manifest.package.version.to_string()));
        }
    }
    if versions.is_empty() {
        return Ok(text.to_string());
    }
    crate::edit::path_to_version(text, &versions, registry)
}

/// The deterministic tarball of a package: `shiba.toml`, `src/`, `tests/`, the
/// licence files beside the manifest and what `[dependencies.c]` names (header, sources, include dirs, archives), in
/// path order, with a zero time and owner so the checksum is reproducible.
fn tarball_of(root: &Path, package: &crate::Manifest, registry: &str) -> Result<Vec<u8>, String> {
    let manifest = root.join(crate::MANIFEST);
    let text =
        fs::read_to_string(&manifest).map_err(|why| format!("`{}`: {why}", manifest.display()))?;
    let text = versioned_paths(root, &text, &package.dependencies, registry)?;
    let mut files = vec![(String::from(crate::MANIFEST), text.into_bytes())];
    for name in ["src", "tests"] {
        collect(root, &root.join(name), &mut files)?;
    }
    for name in ["build.shiba", "README.md"] {
        let path = root.join(name);
        if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
            files.push(entry(root, &path)?);
        }
    }
    for path in fs::read_dir(root).into_iter().flatten().flatten() {
        let name = path.file_name().to_string_lossy().to_ascii_uppercase();
        let licence = ["LICENSE", "LICENCE", "COPYING", "NOTICE", "PATENTS"]
            .iter()
            .any(|prefix| name.starts_with(prefix));
        if licence && path.file_type().is_ok_and(|kind| kind.is_file()) {
            files.push(entry(root, &path.path())?);
        }
    }
    // Only what resolves inside the package ships, never through a symlink.
    let base = root
        .canonicalize()
        .map_err(|why| format!("`{}`: {why}", root.display()))?;
    let mut named: Vec<PathBuf> = Vec::new();
    for dep in &package.c_deps {
        let paths = (dep.sources.iter())
            .chain(&dep.include)
            .chain(&dep.static_libs);
        named.extend(paths.cloned());
        named.push(PathBuf::from(&dep.header));
    }
    for path in named {
        let path = root.join(path);
        if fs::symlink_metadata(&path).map_or(true, |meta| meta.file_type().is_symlink()) {
            continue;
        }
        let Ok(path) = path.canonicalize() else {
            continue;
        };
        if !path.starts_with(&base) || path == base {
            continue;
        }
        if path.is_dir() {
            collect(&base, &path, &mut files)?;
        } else if path.is_file() {
            files.push(entry(&base, &path)?);
        }
    }
    // Under the names that `[windows]` has for them, by whatever links those lead there.
    for path in (package.windows.iter()).flat_map(crate::Windows::files) {
        if !crate::windows::leaves(root, path) {
            files.push(entry(root, &root.join(path))?);
        }
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));
    files.dedup_by(|left, right| left.0 == right.0);
    let mut out = Vec::new();
    for (name, bytes) in files {
        out.extend(tar_entry(&name, &bytes)?);
    }
    out.extend([0u8; 1024]);
    Ok(out)
}

fn collect(root: &Path, dir: &Path, files: &mut Vec<(String, Vec<u8>)>) -> Result<(), String> {
    if dir.is_symlink() {
        return Ok(());
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if fs::symlink_metadata(&path).map_or(true, |meta| meta.file_type().is_symlink()) {
            continue;
        }
        if path.is_dir() {
            collect(root, &path, files)?;
            continue;
        }
        files.push(entry(root, &path)?);
    }
    Ok(())
}

/// `path`'s name below `root` and its bytes; a name that is not plain
/// components below `root` is refused.
fn entry(root: &Path, path: &Path) -> Result<(String, Vec<u8>), String> {
    let relative = path
        .strip_prefix(root)
        .ok()
        .filter(|relative| {
            relative
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
        })
        .ok_or_else(|| format!("`{}` is not inside the package", path.display()))?;
    // Its parts, without a `.` or a `/` too many.
    let parts = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy());
    let name = parts.collect::<Vec<_>>().join("/");
    if safe_name(&name).is_none() {
        return Err(format!("`{name}` is not a path a package may hold"));
    }
    let bytes = fs::read(path).map_err(|why| format!("`{}`: {why}", path.display()))?;
    Ok((name, bytes))
}

/// One ustar header and its body, padded to a block.
fn tar_entry(name: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    if name.len() > 100 {
        return Err(format!(
            "`{name}` is longer than a tar header holds; shorten the path"
        ));
    }
    let mut header = [0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[100..108].copy_from_slice(b"0000644\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    header[124..136].copy_from_slice(format!("{:011o}\0", bytes.len()).as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    // The checksum is computed with the field itself filled with spaces.
    header[148..156].copy_from_slice(b"        ");
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
    header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut out = header.to_vec();
    out.extend_from_slice(bytes);
    let padding = (512 - bytes.len() % 512) % 512;
    out.extend(std::iter::repeat_n(0u8, padding));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_github_remote_is_read_without_its_credentials() {
        for (remote, repo) in [
            ("https://github.com/a/b.git", Some("a/b")),
            ("https://user:secret@github.com/a/b", Some("a/b")),
            ("git@github.com:a/b.git", Some("a/b")),
            ("ssh://git@github.com/a/b.c/", Some("a/b.c")),
            ("https://github.com.evil.invalid/a/b", None),
            ("https://github.com@evil.invalid/a/b", None),
            ("https://github.com/a/b/c", None),
            ("https://github.com/a/..", None),
            ("https://gitlab.com/a/b", None),
            ("/srv/a/b", None),
        ] {
            assert_eq!(github_repo(remote).as_deref(), repo, "{remote}");
        }
    }

    #[test]
    fn a_shipped_index_is_found_only_when_it_has_a_listing() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(shipped_in(dir.path()), None);
        let registry = dir.path().join("registry");
        fs::create_dir_all(registry.join("index")).expect("registry");
        assert_eq!(shipped_in(dir.path()), None, "no index.json yet");
        fs::write(registry.join("index.json"), "{\"packages\":[]}").expect("listing");
        assert_eq!(
            shipped_in(dir.path()),
            Some(format!("file://{}", registry.display()))
        );
    }

    /// One tar entry named `name` of type `kind`.
    fn entry(name: &str, kind: u8) -> Vec<u8> {
        let mut out = tar_entry(name, b"x").expect("entry");
        out[156] = kind;
        out
    }

    fn tarball(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut out: Vec<u8> = entries.concat();
        out.extend([0u8; 1024]);
        out
    }

    #[test]
    fn unsafe_tar_entries_are_rejected_before_anything_is_written() {
        for bad in [
            entry("../x", b'0'),
            entry("/abs", b'0'),
            entry("C:/x", b'0'),
            entry("link", b'2'),
            entry("hard", b'1'),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let root = dir.path().join("pkg");
            let bytes = tarball(&[entry("shiba.toml", b'0'), bad]);
            assert!(unpack(&bytes, &root).is_err());
            assert!(!root.join("shiba.toml").exists());
        }
    }

    #[test]
    fn curl_refuses_redirects_off_https_and_times_out() {
        let args = curl_args("https://example.org/x", false);
        let has = |flag: &str, value: &str| {
            args.windows(2)
                .any(|pair| pair[0] == flag && pair[1] == value)
        };
        assert!(has("--proto", "=https"), "{args:?}");
        assert!(has("--proto-redir", "=https"), "{args:?}");
        assert!(has("--connect-timeout", "30"), "{args:?}");
        assert!(has("--max-time", "300"), "{args:?}");
        assert!(args.iter().any(|arg| arg == "--globoff"), "{args:?}");
    }

    #[test]
    fn the_latest_version_is_the_highest_by_semver_not_by_text() {
        let release = |version: &str, yanked: bool| Release {
            version: version.to_string(),
            checksum: String::new(),
            yanked,
        };
        let index = Index {
            versions: vec![
                release("1.9.0", false),
                release("1.10.0", false),
                release("2.0.0", true),
            ],
            ..Index::default()
        };
        assert_eq!(latest_of(&index), "1.10.0");
    }

    #[test]
    fn the_origin_is_a_plain_host_and_port_or_nothing() {
        let origin = |url: &str| origin_of(url);
        assert_eq!(
            origin("https://Good.Example/x?y#z").as_deref(),
            Some("https://good.example")
        );
        assert_eq!(
            origin("https://good.example:443/").as_deref(),
            Some("https://good.example")
        );
        assert_eq!(
            origin("https://good.example:8443").as_deref(),
            Some("https://good.example:8443")
        );
        assert_eq!(
            origin("https://[::1]:8443/").as_deref(),
            Some("https://[::1]:8443")
        );
        assert_eq!(origin("https://[::1]/").as_deref(), Some("https://[::1]"));
        for bad in [
            "http://good.example/",
            "https://{good.example,evil.example}/",
            "https://good.example[a]/",
            "https://evil.example@good.example/",
            "https://good.example\\@evil.example/",
            "https://good.example:/",
            "https://good.example:80x/",
            "https://[::1]x/",
            "https:///x",
        ] {
            assert_eq!(origin(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_failed_unpack_leaves_no_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("left-1.0.0");
        // `a/b` cannot be written once `a` is a file: an error mid-unpack.
        let bytes = tarball(&[entry("a", b'0'), entry("a/b", b'0')]);
        assert!(install_tarball(&bytes, &root, "sha256:00").is_err());
        assert!(!root.exists());
        let left: Vec<_> = fs::read_dir(dir.path()).expect("dir").collect();
        assert!(left.is_empty(), "{left:?}");
        // A good one lands whole, marker included.
        let good = tarball(&[entry("shiba.toml", b'0')]);
        install_tarball(&good, &root, "sha256:00").expect("install");
        assert_eq!(
            fs::read_to_string(root.join(MARKER)).expect("marker"),
            "sha256:00\n"
        );
    }

    #[test]
    fn fitting_versions_are_highest_first_in_all_ranges() {
        let versions = ["2.1.0", "2.0.0", "1.2.0", "1.1.0", "0.2.0", "0.1.0"];
        let versions = versions.map(|text| Version::parse(text).expect("a version"));
        let others = ["<1.2", "1", "0.2"].map(|text| VersionReq::parse(text).expect("req"));
        let found: Vec<String> = (fitting(&versions, &others).iter())
            .map(ToString::to_string)
            .collect();
        assert_eq!(found, ["2.1.0", "2.0.0", "1.1.0", "0.2.0", "0.1.0"]);
    }

    #[test]
    fn a_dependency_name_that_is_not_a_package_name_is_refused() {
        let registry = Registry {
            name: String::from("local"),
            index: String::from("file:///nonexistent"),
        };
        let req = VersionReq::parse("1").expect("req");
        let request = Request {
            name: "../x",
            req: &req,
            others: &[],
            pins: &[],
            offline: false,
        };
        let why = install(&registry, &request, &mut Cache::default()).expect_err("refused");
        assert!(why.why.contains("not a package name"), "{why:?}");
    }

    /// A `default` registry bound to `https://registry.invalid`, for `login`.
    #[cfg(unix)]
    fn registry_for_login() -> Registry {
        Registry {
            name: String::from("default"),
            index: String::from("https://registry.invalid"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn login_refuses_a_symlinked_credentials_file_and_leaves_the_target_alone() {
        use std::os::unix::fs::symlink;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        fs::create_dir(&home).expect("home");
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).expect("chmod");
        let victim = dir.path().join("victim.toml");
        fs::write(&victim, "[tokens]\ndefault = \"old\"\n").expect("victim");
        let credentials = home.join("credentials.toml");
        symlink(&victim, &credentials).expect("symlink");
        let _env = crate::tests::env_for(&home, None);
        let why = login(&registry_for_login(), "stolen-token").expect_err("refused");
        assert!(why.contains("symbolic link"), "{why}");
        assert!(
            fs::symlink_metadata(&credentials)
                .expect("stat")
                .file_type()
                .is_symlink(),
            "the link is still there"
        );
        assert_eq!(
            fs::read_to_string(&victim).expect("victim"),
            "[tokens]\ndefault = \"old\"\n",
            "the target is untouched"
        );
    }

    #[cfg(unix)]
    #[test]
    fn login_refuses_a_home_others_can_write() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        fs::create_dir(&home).expect("home");
        fs::set_permissions(&home, fs::Permissions::from_mode(0o775)).expect("chmod");
        let _env = crate::tests::env_for(&home, None);
        let why = login(&registry_for_login(), "tok").expect_err("refused");
        assert!(why.contains("0775"), "{why}");
        assert_eq!(
            fs::metadata(&home).expect("stat").permissions().mode() & 0o777,
            0o775,
            "the directory is left as its owner made it"
        );
        assert!(!home.join("credentials.toml").exists());
    }

    #[cfg(unix)]
    #[test]
    fn login_refuses_a_symlinked_home_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target");
        fs::create_dir(&target).expect("target");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).expect("chmod");
        let linked = dir.path().join("linked");
        std::os::unix::fs::symlink(&target, &linked).expect("symlink");
        let _env = crate::tests::env_for(&linked, None);
        let why = login(&registry_for_login(), "tok").expect_err("refused");
        assert!(why.contains("not a directory"), "{why}");
        assert!(!target.join("credentials.toml").exists());
    }

    #[cfg(unix)]
    #[test]
    fn login_creates_a_private_home_and_tightens_an_existing_credentials_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("sub").join("home");
        let _env = crate::tests::env_for(&home, None);
        login(&registry_for_login(), "first-token").expect("login");
        let mode = |path: &Path| fs::metadata(path).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode(&home), 0o700);
        let credentials = home.join("credentials.toml");
        assert_eq!(mode(&credentials), 0o600);
        let text = fs::read_to_string(&credentials).expect("read");
        assert!(text.contains("first-token"), "{text}");

        // An existing file in the private home keeps old tokens, is tightened
        // to 0600, and the new token is added.
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o644)).expect("chmod");
        login(&registry_for_login(), "second-token").expect("login again");
        assert_eq!(mode(&credentials), 0o600);
        assert_eq!(mode(&home), 0o700);
        let text = fs::read_to_string(&credentials).expect("read");
        assert!(text.contains("second-token"), "{text}");
        assert!(!text.contains("first-token"), "{text}");
    }
}
