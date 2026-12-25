//! C objects shared between builds in `$SHIBA_HOME/cache/c`.
//!
//! An entry is keyed by content, never mtimes: the source bytes, the command
//! (its output paths left out), the target, the compiler's path and
//! `--version`, and every header the depfile of the compile that made it
//! lists. `<base>.h` lists those headers under the key of the rest;
//! `<key>.o` is the object and `<key>.sum` its length and hash, so a torn or
//! corrupt entry is a miss.

use sha2::{Digest, Sha256};
use shiba_span::hex;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use crate::resident::{changed_since, pass_tick};

/// Hits and misses this process, for `SHIBA_TIMINGS`.
pub(crate) static HITS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static MISSES: AtomicUsize = AtomicUsize::new(0);

/// The cache's size cap; the oldest entries go first past it.
const CAP: u64 = 2 << 30;

/// `$SHIBA_HOME/cache/c`, else `~/.shiba/cache/c`; `None` under
/// `SHIBA_C_CACHE=0`.
#[must_use]
pub fn dir() -> Option<PathBuf> {
    if std::env::var("SHIBA_C_CACHE").is_ok_and(|value| value.trim() == "0") {
        return None;
    }
    let home = match std::env::var_os("SHIBA_HOME") {
        Some(home) => PathBuf::from(home),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".shiba"),
    };
    Some(home.join("cache").join("c"))
}

/// Why a compile made no object.
pub(crate) enum Failed {
    /// The compiler could not be run.
    Run(String),
    /// It ran and refused; its stderr.
    Refused(String),
}

/// One compile: `program args… -MD -MF deps`, where `args` write `object`
/// from `source`, and `target` is the triple it compiles for.
pub(crate) struct Job<'a> {
    pub program: &'a str,
    pub args: &'a [String],
    pub source: &'a Path,
    pub object: &'a Path,
    pub deps: &'a Path,
    pub target: &'a str,
}

/// Compile `job`, or copy its object from the cache. A miss publishes what
/// it compiled.
pub(crate) fn compile(job: &Job<'_>) -> Result<(), Failed> {
    let cache = dir();
    let base = cache.as_ref().and_then(|_| base_key(job));
    if let (Some(cache), Some(base)) = (&cache, &base) {
        if hit(cache, base, job) {
            HITS.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
    }
    // What is saved from here on is newer than `started`.
    let started = SystemTime::now();
    pass_tick(started);
    let mut command = Command::new(job.program);
    command.args(job.args).arg("-MD").arg("-MF").arg(job.deps);
    match command.output() {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            return Err(Failed::Refused(
                String::from_utf8_lossy(&output.stderr).into_owned(),
            ))
        }
        Err(why) => return Err(Failed::Run(why.to_string())),
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    if let (Some(cache), Some(base)) = (&cache, &base) {
        publish(cache, base, job, started);
    }
    Ok(())
}

/// The key of all but the headers.
fn base_key(job: &Job<'_>) -> Option<String> {
    let mut hasher = Sha256::new();
    let mut put = |bytes: &[u8]| {
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    put(b"shiba-c-cache 1");
    put(job.target.as_bytes());
    put(&identity(job.program)?);
    let object = job.object.display().to_string();
    let deps = job.deps.display().to_string();
    for arg in job.args {
        // The output paths differ between builds that make the same object.
        let arg = if *arg == object || *arg == deps {
            "<out>"
        } else {
            arg
        };
        put(arg.as_bytes());
    }
    put(&fs::read(job.source).ok()?);
    Some(hex(&hasher.finalize()))
}

/// The compiler's resolved path and `--version`, once per process each.
fn identity(program: &str) -> Option<Vec<u8>> {
    static SEEN: std::sync::Mutex<Vec<(String, Option<Vec<u8>>)>> =
        std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, found)) = seen.iter().find(|(name, _)| name == program) {
        return found.clone();
    }
    let found = (|| {
        let path = resolve(program)?;
        let output = Command::new(&path).arg("--version").output().ok()?;
        let mut identity = path.display().to_string().into_bytes();
        identity.push(0);
        identity.extend(output.stdout);
        identity.extend(output.stderr);
        Some(identity)
    })();
    seen.push((program.to_string(), found.clone()));
    found
}

/// `program` as `PATH` finds it. On Windows a name without an extension is
/// the `.exe` of that name, as `CreateProcess` runs it.
fn resolve(program: &str) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(windows) && Path::new(program).extension().is_none() {
        vec![format!("{program}.exe"), program.to_string()]
    } else {
        vec![program.to_string()]
    };
    if program.contains(std::path::MAIN_SEPARATOR) || program.contains('/') {
        return names
            .iter()
            .find_map(|name| fs::canonicalize(name).ok())
            .filter(|path| path.is_file());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|candidate| candidate.is_file())
        .and_then(|found| fs::canonicalize(found).ok())
}

/// The full key: `base` and the bytes of each header.
fn full_key(base: &str, headers: &[PathBuf]) -> Option<String> {
    let mut hasher = Sha256::new();
    hasher.update(base.as_bytes());
    for header in headers {
        let bytes = fs::read(header).ok()?;
        let name = header.display().to_string();
        hasher.update((name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Some(hex(&hasher.finalize()))
}

/// Install the cached object for `job`, when there is a sound one.
fn hit(cache: &Path, base: &str, job: &Job<'_>) -> bool {
    let Ok(list) = fs::read_to_string(cache.join(format!("{base}.h"))) else {
        return false;
    };
    let headers: Vec<PathBuf> = list.lines().map(PathBuf::from).collect();
    let Some(key) = full_key(base, &headers) else {
        return false;
    };
    let entry = cache.join(format!("{key}.o"));
    let Ok(bytes) = fs::read(&entry) else {
        return false;
    };
    let sum = fs::read_to_string(cache.join(format!("{key}.sum"))).unwrap_or_default();
    if sum != checksum(&bytes) {
        // Torn or corrupt: the miss compiles and publishes it again.
        let _ = fs::remove_file(&entry);
        return false;
    }
    let mut depfile = format!("{}: {}", job.object.display(), escape(job.source));
    for header in &headers {
        depfile.push_str(" \\\n  ");
        depfile.push_str(&escape(header));
    }
    depfile.push('\n');
    if !write_new(job.object, &bytes) || fs::write(job.deps, depfile).is_err() {
        return false;
    }
    // Most recently used: eviction goes by mtime.
    let _ = fs::File::options()
        .append(true)
        .open(&entry)
        .and_then(|file| file.set_modified(SystemTime::now()));
    true
}

/// Write `bytes` to `path` through a temp file; its mtime is now, which the
/// in-tree check (`c_object_is_fresh`) compares with its inputs'.
fn write_new(path: &Path, bytes: &[u8]) -> bool {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let mut temp = path.as_os_str().to_owned();
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    temp.push(format!(".tmp{}.{next}", std::process::id()));
    let temp = PathBuf::from(temp);
    let done = fs::write(&temp, bytes).is_ok() && fs::rename(&temp, path).is_ok();
    if !done {
        let _ = fs::remove_file(&temp);
    }
    done
}

/// Copy what `job` compiled since `started` into the cache: object and sum first,
/// the header list last, each through a temp file and a rename. Nothing when the
/// source or a header may have changed under the compiler: other projects would
/// take the old object for the new text.
fn publish(cache: &Path, base: &str, job: &Job<'_>, started: SystemTime) {
    let Ok(text) = fs::read_to_string(job.deps) else {
        return;
    };
    let headers: Vec<PathBuf> = crate::depfile_inputs(&text)
        .into_iter()
        .filter(|input| input != job.source)
        .collect();
    let Some(key) = full_key(base, &headers) else {
        return;
    };
    // Asked after the bytes were read for the key.
    if base_key(job).as_deref() != Some(base)
        || changed_since(job.source, started)
        || (headers.iter()).any(|header| changed_since(header, started))
    {
        return;
    }
    let Ok(bytes) = fs::read(job.object) else {
        return;
    };
    if shiba_span::create_dir_all(cache).is_err() {
        return;
    }
    let list: Vec<String> = headers.iter().map(|h| h.display().to_string()).collect();
    let published = write_new(&cache.join(format!("{key}.o")), &bytes)
        && write_new(
            &cache.join(format!("{key}.sum")),
            checksum(&bytes).as_bytes(),
        )
        && write_new(&cache.join(format!("{base}.h")), list.join("\n").as_bytes());
    if published {
        evict(cache, CAP);
    }
}

/// Remove the oldest objects until the cache holds at most `cap` bytes.
fn evict(cache: &Path, cap: u64) {
    let Ok(entries) = fs::read_dir(cache) else {
        return;
    };
    let mut objects: Vec<(SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "o"))
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            Some((meta.modified().ok()?, meta.len(), entry.path()))
        })
        .collect();
    let mut total: u64 = objects.iter().map(|(_, len, _)| len).sum();
    objects.sort();
    for (_, len, path) in objects {
        if total <= cap {
            break;
        }
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(path.with_extension("sum"));
        total -= len;
    }
}

/// Empty the cache (`shibac clean --cache`); what it removed.
///
/// # Errors
/// The directory exists and could not be removed.
pub fn clear() -> Result<Option<PathBuf>, String> {
    let Some(dir) = dir() else {
        return Ok(None);
    };
    match fs::remove_dir_all(&dir) {
        Ok(()) => Ok(Some(dir)),
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(why) => Err(format!("{}: {why}", dir.display())),
    }
}

fn checksum(bytes: &[u8]) -> String {
    format!("{} {}", bytes.len(), hex(&Sha256::digest(bytes)))
}

/// A path in a depfile, as `depfile_inputs` reads it.
fn escape(path: &Path) -> String {
    (path.display().to_string())
        .replace(' ', "\\ ")
        .replace('#', "\\#")
        .replace('$', "$$")
}

#[cfg(test)]
mod tests {
    #[test]
    fn eviction_removes_the_oldest_first() {
        let dir = tempfile::tempdir().expect("tempdir");
        let at = |name: &str| dir.path().join(name);
        for (index, name) in ["old.o", "mid.o", "new.o"].iter().enumerate() {
            std::fs::write(at(name), [0u8; 100]).expect("write");
            std::fs::write(at(name).with_extension("sum"), "x").expect("write");
            let time = std::time::SystemTime::UNIX_EPOCH
                + std::time::Duration::from_secs(1_000 + index as u64);
            std::fs::File::options()
                .append(true)
                .open(at(name))
                .and_then(|file| file.set_modified(time))
                .expect("set mtime");
        }
        super::evict(dir.path(), 200);
        assert!(!at("old.o").exists() && !at("old.sum").exists());
        assert!(at("mid.o").exists() && at("new.o").exists());
    }
}
