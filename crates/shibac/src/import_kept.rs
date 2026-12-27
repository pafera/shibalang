//! The results of the Rust tests of `--run-tests`, kept for a later import of the same
//! sources (docs/design/importer.md §5.7).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use shiba_rsimport::Imported;
use shiba_span::hex;

use crate::harness::{spawn_output, Ran};

/// Goes up with each change of the file or of what the key covers.
const FORMAT: u32 = 1;
/// The most files that are kept.
const MOST: usize = 20;
/// The largest file that is read.
const LARGEST: u64 = 16 << 20;
/// Stands for the temporary directory of a run.
const TMP: &str = "<tmp>";

/// What would be copied for a run, read instead.
pub struct Seen {
    /// Where the copy would be.
    to: PathBuf,
    entries: BTreeMap<PathBuf, Vec<u8>>,
    /// The names in the `[env]` tables of cargo's configurations.
    env: BTreeSet<String>,
    /// Something is only linked, so what is in it is not known.
    pub linked: bool,
}

impl Seen {
    pub fn new(to: &Path) -> Seen {
        Seen {
            to: to.to_path_buf(),
            entries: BTreeMap::new(),
            env: BTreeSet::new(),
            linked: false,
        }
    }

    fn add(&mut self, at: &Path, what: Vec<u8>) {
        let at = at.strip_prefix(&self.to).unwrap_or(at);
        self.entries.insert(at.to_path_buf(), what);
    }

    pub fn dir(&mut self, at: &Path) {
        self.add(at, b"d".to_vec());
    }

    pub fn link(&mut self, to: &Path, at: &Path) {
        if let Ok(to) = to.strip_prefix(&self.to) {
            let what = [b"l", to.as_os_str().as_encoded_bytes()].concat();
            self.add(at, what);
        } else {
            self.linked = true;
        }
    }

    pub fn file(&mut self, from: &Path, at: &Path) -> std::io::Result<()> {
        let mut file = fs::File::open(from)?;
        #[cfg(unix)]
        let mode = std::os::unix::fs::PermissionsExt::mode(&file.metadata()?.permissions());
        #[cfg(not(unix))]
        let mode = u32::from(file.metadata()?.permissions().readonly());
        let mut hash = Sha256::new();
        let mut some = vec![0; 1 << 16];
        loop {
            let read = file.read(&mut some)?;
            if read == 0 {
                break;
            }
            hash.update(&some[..read]);
        }
        if config(at) {
            self.names(&fs::read_to_string(from).unwrap_or_default());
        }
        let what = [&b"f"[..], &mode.to_le_bytes(), hash.finalize().as_slice()].concat();
        self.add(at, what);
        Ok(())
    }

    pub fn text(&mut self, text: &str, at: &Path) {
        if config(at) {
            self.names(text);
        }
        self.add(at, [b"t", text.as_bytes()].concat());
    }

    fn names(&mut self, config: &str) {
        let table: toml::Table = config.parse().unwrap_or_default();
        let env = table.get("env").and_then(toml::Value::as_table);
        self.env
            .extend(env.into_iter().flat_map(|env| env.keys().cloned()));
    }
}

/// Whether `file` is a configuration of cargo.
fn config(file: &Path) -> bool {
    file.parent().is_some_and(|dir| dir.ends_with(".cargo"))
}

/// Whether the variable may change what cargo builds or how a test ends. Not `PATH`.
fn builds_with(name: &str) -> bool {
    let not = [
        "CARGO_MAKEFLAGS",
        "CARGO_TARGET_DIR",
        "RUST_RECURSION_COUNT",
    ];
    let starts = [
        "CARGO",
        "RUST",
        "CC",
        "CXX",
        "CFLAGS",
        "CPPFLAGS",
        "LDFLAGS",
        "LD",
        "DYLD_",
        "AR",
        "HOST_",
        "TARGET",
        "PKG_CONFIG",
        "CMAKE",
        "BINDGEN",
        "LIBCLANG",
        "OPENSSL",
        "SDKROOT",
        "DEVELOPER_DIR",
        "MACOSX_",
        "IPHONEOS_",
        "SOURCE_DATE_EPOCH",
        "LANG",
        "LC_",
        "TZ",
        "SHIBA_TEST_TIMEOUT_SECS",
    ];
    !not.contains(&name) && starts.iter().any(|start| name.starts_with(start))
}

/// The key of a run: `seen` is what it copies, `ready` which packages have their tests
/// run. `None` where the results cannot be kept.
pub fn key(
    mut seen: Seen,
    source: &Path,
    imported: &Imported,
    ready: &[bool],
    cargo_home: Option<&Path>,
) -> Option<String> {
    if seen.linked || imported.linked || !imported.outside.is_empty() {
        return None;
    }
    let mut hash = Sha256::new();
    let mut add = |part: &[u8]| {
        hash.update(part.len().to_le_bytes());
        hash.update(part);
    };
    add(&FORMAT.to_le_bytes());
    add(env!("CARGO_PKG_VERSION").as_bytes());
    add(std::env::consts::OS.as_bytes());
    add(std::env::consts::ARCH.as_bytes());
    for (package, ready) in imported.packages.iter().zip(ready) {
        add(package.name.as_bytes());
        add(package.cargo.as_bytes());
        add(package.rust.as_os_str().as_encoded_bytes());
        add(format!("{:?} {ready}", package.defaults).as_bytes());
    }
    // A package's directory may have a toolchain of its own.
    let dirs: BTreeSet<&Path> = imported.packages.iter().map(|one| &*one.rust).collect();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    for dir in dirs {
        for (program, flag) in [(std::ffi::OsStr::new("cargo"), "-V"), (&rustc, "-vV")] {
            let mut command = Command::new(program);
            command.arg(flag).current_dir(source.join(dir));
            let limit = Some(Duration::from_mins(10));
            let (said, late) = spawn_output(command, limit, Ran::Tool).ok()?;
            if late || !said.status.success() {
                return None;
            }
            add(&said.stdout);
        }
    }
    for name in ["config.toml", "config"] {
        let text = cargo_home.and_then(|home| fs::read_to_string(home.join(name)).ok());
        if let Some(text) = &text {
            seen.names(text);
        }
        add(format!("{text:?}").as_bytes());
    }
    let mut env: Vec<_> = std::env::vars_os()
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            builds_with(&name) || seen.env.contains(&*name)
        })
        .collect();
    env.sort();
    for (name, value) in env {
        add(name.as_encoded_bytes());
        add(value.as_encoded_bytes());
    }
    for (path, what) in &seen.entries {
        add(path.as_os_str().as_encoded_bytes());
        add(what);
    }
    Some(hex(hash.finalize().as_slice()))
}

/// Whether a variable may hold a secret.
pub fn secret(name: &str, value: &str) -> bool {
    if name.starts_with("CARGO_PKG_") {
        return false;
    }
    let name = name.to_ascii_uppercase();
    let words = ["TOKEN", "SECRET", "PASSW", "CREDENTIAL", "KEY"];
    words.iter().any(|word| name.contains(word)) || value.contains("://") && value.contains('@')
}

/// `value` as it is kept, if it holds in a later run: in the temporary directory `at`, only
/// what is in the project's `copy`, or an empty directory of the build, which `dirs` gets.
pub fn portable(
    value: &str,
    at: &Path,
    copy: &Path,
    source: &Path,
    dirs: &mut BTreeSet<String>,
) -> Option<String> {
    let own = at.file_name()?.to_str()?;
    if !value.contains(own) {
        return (!value.starts_with(TMP)).then(|| value.to_string());
    }
    let rest = value.strip_prefix(at.to_str()?)?;
    if !rest.starts_with(['/', '\\']) || rest.contains(own) {
        return None;
    }
    let kept = format!("{TMP}{rest}");
    let path = Path::new(value);
    if path.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    if let Ok(below) = path.strip_prefix(copy) {
        source.join(below).exists().then_some(kept)
    } else {
        let empty = path.starts_with(at.join("target"))
            && fs::read_dir(path).is_ok_and(|mut all| all.next().is_none());
        empty.then(|| {
            dirs.insert(kept.clone());
            kept
        })
    }
}

#[derive(Clone)]
pub struct Program {
    /// Relative to the project.
    pub root: PathBuf,
    /// Each passed, or is ignored.
    pub tests: Vec<(String, bool)>,
    pub variables: BTreeMap<String, String>,
}

pub struct Kept {
    /// Seconds since 1970.
    pub made: u64,
    /// Empty directories that variables name.
    pub dirs: BTreeSet<String>,
    pub programs: Vec<Program>,
}

impl Kept {
    /// Whether a variable names what is in the copy of the project.
    pub fn needs_copy(&self) -> bool {
        let all = self.programs.iter().flat_map(|one| one.variables.values());
        all.into_iter().any(|value| in_tmp(value, "src"))
    }

    /// Put the temporary directory `at` in and make the directories. `false` if something
    /// that a variable names is not there.
    pub fn restore(&mut self, at: &Path) -> bool {
        let Some(at) = at.to_str() else { return false };
        let back = |value: &str| value.replacen(TMP, at, 1);
        for dir in &self.dirs {
            if !in_tmp(dir, "target") || fs::create_dir_all(back(dir)).is_err() {
                return false;
            }
        }
        let all = self.programs.iter_mut();
        for value in all.flat_map(|one| one.variables.values_mut()) {
            if !value.starts_with(TMP) {
                continue;
            }
            let known = in_tmp(value, "src") || in_tmp(value, "target");
            *value = back(value);
            if !known || !Path::new(value).exists() {
                return false;
            }
        }
        true
    }
}

/// Whether the kept `value` is in the directory `dir` of the temporary one.
fn in_tmp(value: &str, dir: &str) -> bool {
    let Some(rest) = value.strip_prefix(TMP) else {
        return false;
    };
    let mut parts = Path::new(rest.trim_start_matches(['/', '\\'])).components();
    parts.next() == Some(Component::Normal(dir.as_ref()))
        && parts.all(|part| matches!(part, Component::Normal(_)))
}

/// Where the files are: in shiba's home.
pub fn dir() -> Option<PathBuf> {
    let home = shiba_pkg::git::home();
    home.is_absolute()
        .then(|| home.join("cache").join("import-tests"))
}

fn file(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.json"))
}

/// What is kept for `key`. A file that is odd counts as none.
pub fn load(dir: &Path, key: &str) -> Option<Kept> {
    let file = file(dir, key);
    let about = fs::symlink_metadata(&file).ok()?;
    if !about.is_file() || about.len() > LARGEST {
        return None;
    }
    let said: Value = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
    if said["format"] != FORMAT || said["key"] != key {
        return None;
    }
    let text = |value: &Value| value.as_str().map(str::to_string);
    let program = |one: &Value| {
        let tests = one["tests"].as_array()?.iter().map(|test| {
            let ignored = match test[1].as_str()? {
                "passed" => false,
                "ignored" => true,
                _ => return None,
            };
            Some((text(&test[0])?, ignored))
        });
        let variables = one["variables"].as_object()?.iter();
        Some(Program {
            root: text(&one["root"])?.into(),
            tests: tests.collect::<Option<_>>()?,
            variables: variables
                .map(|(name, value)| Some((name.clone(), text(value)?)))
                .collect::<Option<_>>()?,
        })
    };
    let dirs = said["dirs"].as_array()?.iter().map(text);
    let programs = said["programs"].as_array()?.iter().map(program);
    Some(Kept {
        made: said["made"].as_u64()?,
        dirs: dirs.collect::<Option<_>>()?,
        programs: programs.collect::<Option<_>>()?,
    })
}

pub fn forget(dir: &Path, key: &str) {
    let _ = fs::remove_file(file(dir, key));
}

/// Keep `kept` for `key`. A failure only means that the tests run again.
pub fn store(dir: &Path, key: &str, kept: &Kept) -> std::io::Result<()> {
    let programs: Vec<Value> = (kept.programs.iter())
        .map(|one| {
            let tests: Vec<Value> = (one.tests.iter())
                .map(|(name, ignored)| json!([name, if *ignored { "ignored" } else { "passed" }]))
                .collect();
            json!({"root": one.root, "tests": tests, "variables": one.variables})
        })
        .collect();
    let said = json!({
        "format": FORMAT,
        "key": key,
        "made": kept.made,
        "dirs": kept.dirs,
        "programs": programs,
    });
    shiba_span::create_dir_all(dir)?;
    if dir.is_symlink() {
        return Ok(());
    }
    #[cfg(unix)]
    fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    // Only the user can read it.
    let mut new = tempfile::Builder::new().prefix("new-").tempfile_in(dir)?;
    new.write_all(said.to_string().as_bytes())?;
    new.persist(file(dir, key))?;
    prune(dir);
    Ok(())
}

/// Remove the oldest of its files beyond [`MOST`].
fn prune(dir: &Path) {
    let mut all: Vec<(SystemTime, PathBuf)> = (fs::read_dir(dir).into_iter().flatten().flatten())
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".json")
                .is_some_and(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()))
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    all.sort();
    for (_, old) in all.iter().take(all.len().saturating_sub(MOST)) {
        let _ = fs::remove_file(old);
    }
}

pub fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

/// The day of `secs` since 1970 in UTC, as `2026-01-31`.
pub fn date(secs: u64) -> String {
    // Howard Hinnant's `civil_from_days`.
    let day = secs / 86_400 + 719_468;
    let (era, of_era) = (day / 146_097, day % 146_097);
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = era * 400 + year + u64::from(month <= 2);
    format!("{year}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(date(1_798_329_600), "2026-12-27");
    }

    #[test]
    fn keeps_the_newest_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let kept = Kept {
            made: 1,
            dirs: BTreeSet::new(),
            programs: Vec::new(),
        };
        let key = |at: usize| format!("{at:064}");
        for at in 0..MOST + 2 {
            store(dir.path(), &key(at), &kept).expect("store");
            let old = UNIX_EPOCH + Duration::from_secs(at as u64);
            let file = fs::File::options()
                .write(true)
                .open(file(dir.path(), &key(at)));
            file.and_then(|file| file.set_modified(old)).expect("age");
        }
        prune(dir.path());
        assert_eq!(fs::read_dir(dir.path()).expect("read").count(), MOST);
        assert!(load(dir.path(), &key(0)).is_none());
        assert!(load(dir.path(), &key(MOST + 1)).is_some());
    }
}
