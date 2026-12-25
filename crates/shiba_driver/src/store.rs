//! Unit objects shared between target dirs, in `$SHIBA_SHARED_CACHE`
//! (`$SHIBA_HOME/cache/units`, else `~/.shiba/cache/units`, when unset;
//! off when set and empty). `<dir>/<2 hex>/<key>.o` holds a header (magic, length,
//! SHA-256) and the object; a torn or corrupt entry is a miss. Written
//! through a temp file and a rename, so readers never see a partial file.

use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use crate::incremental::Key;

/// Units taken from, and added to, the store this process.
pub(crate) static HITS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PUBLISHED: AtomicUsize = AtomicUsize::new(0);

const MAGIC: &[u8; 8] = b"SHOBJ\x01\0\0";
const HEADER: usize = 8 + 8 + 32;
/// Eviction runs once per this many builds that used the store.
const EVERY: u32 = 16;

/// `$SHIBA_SHARED_CACHE`; unset, the per-user default beside the C cache when
/// `default_on` (the CLI's `Options::shared_store`, never a library
/// caller's); set and empty, off.
#[must_use]
pub(crate) fn dir(default_on: bool) -> Option<PathBuf> {
    use std::env::var_os;
    // A compiler that cannot tell which it is shares nothing.
    resolve(
        default_on,
        var_os("SHIBA_SHARED_CACHE"),
        var_os("SHIBA_HOME"),
        var_os("HOME"),
    )
    .filter(|_| compiler().is_some())
}

fn resolve(
    default_on: bool,
    shared: Option<std::ffi::OsString>,
    shiba_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    if let Some(dir) = shared {
        return (!dir.is_empty()).then(|| PathBuf::from(dir));
    }
    if !default_on {
        return None;
    }
    let home = match shiba_home {
        Some(home) => PathBuf::from(home),
        None => PathBuf::from(home?).join(".shiba"),
    };
    Some(home.join("cache").join("units"))
}

fn cap() -> u64 {
    let mb = std::env::var("SHIBA_SHARED_CACHE_MB")
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(4096);
    mb << 20
}

/// What `read` finds of the binary this process runs. On Linux that holds after
/// another took its place, as an upgrade beside a running daemon does; its path is
/// no use then.
fn of_binary<T>(read: impl Fn(&Path) -> std::io::Result<T>) -> Option<T> {
    #[cfg(target_os = "linux")]
    {
        let own = Path::new("/proc/self/exe");
        if own.symlink_metadata().is_ok() {
            return read(own).ok();
        }
    }
    read(&std::env::current_exe().ok()?).ok()
}

/// The metadata of the binary this process runs, which need not be readable.
pub(crate) fn binary_meta() -> Option<fs::Metadata> {
    of_binary(|path| fs::metadata(path))
}

/// An open binary: its bytes stay readable once another file has its path.
struct Held {
    file: fs::File,
    len: u64,
    time: SystemTime,
}

impl Held {
    fn open(path: &Path) -> std::io::Result<Held> {
        let file = fs::File::open(path)?;
        let meta = file.metadata()?;
        let (len, time) = (meta.len(), meta.modified()?);
        Ok(Held { file, len, time })
    }

    /// Its bytes, unless it was written to since it was opened.
    fn bytes(&self) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        (&self.file).read_to_end(&mut bytes).ok()?;
        let meta = self.file.metadata().ok()?;
        let same = meta.len() == self.len && meta.modified().ok()? == self.time;
        (same && !bytes.is_empty()).then_some(bytes)
    }
}

/// The binary this process runs, opened by the first call.
fn binary() -> Option<&'static Held> {
    static BINARY: OnceLock<Option<Held>> = OnceLock::new();
    BINARY.get_or_init(|| of_binary(Held::open)).as_ref()
}

/// Open the binary now, for [`compiler`] to read when it is first asked.
pub(crate) fn hold_binary() {
    let _ = binary();
}

/// The compiler's identity for the store: the bytes of its binary, so a copy
/// of it is the same compiler wherever it sits. `None` when they cannot be read.
pub(crate) fn compiler() -> Option<Key> {
    static HASH: OnceLock<Option<Key>> = OnceLock::new();
    *HASH.get_or_init(|| Some(crate::incremental::content_key(&binary()?.bytes()?)))
}

fn entry(dir: &Path, key: Key) -> PathBuf {
    let name = String::from(key);
    dir.join(&name[..2]).join(format!("{name}.o"))
}

/// The object stored under `key`, when it is whole. A bad entry is removed.
pub(crate) fn fetch(dir: &Path, key: Key) -> Option<Vec<u8>> {
    let path = entry(dir, key);
    let raw = fs::read(&path).ok()?;
    let whole = raw.len() >= HEADER
        && raw[..8] == MAGIC[..]
        && raw[8..16] == ((raw.len() - HEADER) as u64).to_le_bytes()
        && raw[16..HEADER] == Sha256::digest(&raw[HEADER..])[..];
    if !whole {
        let _ = fs::remove_file(&path);
        return None;
    }
    // Most recently used: eviction goes by time of use.
    let _ = fs::File::options()
        .append(true)
        .open(&path)
        .and_then(|file| file.set_modified(SystemTime::now()));
    HITS.fetch_add(1, Ordering::Relaxed);
    Some(raw[HEADER..].to_vec())
}

/// Adds `bytes` under `key`, unless a whole-looking entry is there.
pub(crate) fn publish(dir: &Path, key: Key, bytes: &[u8]) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = entry(dir, key);
    let size = (HEADER + bytes.len()) as u64;
    if fs::metadata(&path).is_ok_and(|meta| meta.len() == size) {
        return;
    }
    let Some(parent) = path.parent() else { return };
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let temp = PathBuf::from(temp);
    let written = shiba_span::create_dir_all(parent).is_ok()
        && fs::File::options()
            .write(true)
            .create_new(true)
            .open(&temp)
            .and_then(|mut file| {
                file.write_all(MAGIC)?;
                file.write_all(&(bytes.len() as u64).to_le_bytes())?;
                file.write_all(&Sha256::digest(bytes))?;
                file.write_all(bytes)
            })
            .is_ok()
        && fs::rename(&temp, &path).is_ok();
    if written {
        PUBLISHED.fetch_add(1, Ordering::Relaxed);
    } else {
        let _ = fs::remove_file(&temp);
    }
}

/// Counts a build that used the store and, every [`EVERY`]th, evicts.
pub(crate) fn used(dir: &Path) {
    let count = dir.join(".builds");
    let seen = fs::read_to_string(&count)
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
        .unwrap_or(0)
        + 1;
    if seen < EVERY {
        let _ = fs::write(&count, seen.to_string());
        return;
    }
    let _ = fs::write(&count, "0");
    evict(dir, cap());
}

/// Deletes the least recently used entries until the store holds 90% of
/// `cap`, and temp files older than an hour.
pub(crate) fn evict(dir: &Path, cap: u64) {
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let now = SystemTime::now();
    for shard in fs::read_dir(dir).into_iter().flatten().flatten() {
        for file in fs::read_dir(shard.path()).into_iter().flatten().flatten() {
            let Ok(meta) = file.metadata() else { continue };
            let path = file.path();
            let used = meta.modified().unwrap_or(now);
            if path.extension().is_some_and(|ext| ext == "tmp") {
                if now.duration_since(used).unwrap_or_default() > Duration::from_hours(1) {
                    let _ = fs::remove_file(&path);
                }
            } else if meta.is_file() {
                entries.push((path, meta.len(), used));
            }
        }
    }
    let mut total: u64 = entries.iter().map(|(_, len, _)| len).sum();
    if total <= cap {
        return;
    }
    entries.sort_by_key(|(_, _, used)| *used);
    for (path, len, _) in entries {
        if total <= cap / 10 * 9 {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An upgrade puts another file at the path: the open one is still read. One
    /// written over in place is not.
    #[cfg(unix)]
    #[test]
    fn a_held_binary_is_the_one_that_was_opened() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("shibac");
        fs::write(&path, "old").expect("write");
        let held = Held::open(&path).expect("open");
        fs::write(dir.path().join("new"), "another").expect("write");
        fs::rename(dir.path().join("new"), &path).expect("replace");
        assert_eq!(held.bytes().as_deref(), Some(&b"old"[..]));

        let held = Held::open(&path).expect("open");
        fs::write(&path, "in place").expect("write");
        assert_eq!(held.bytes(), None);
    }

    #[test]
    fn the_default_dir_follows_shiba_home_and_empty_turns_it_off() {
        let os = |text: &str| Some(std::ffi::OsString::from(text));
        let units = |dir: Option<PathBuf>| dir.map(|dir| dir.display().to_string());
        assert_eq!(
            units(resolve(true, os("/s"), os("/h"), os("/u"))).as_deref(),
            Some("/s")
        );
        assert_eq!(resolve(true, os(""), os("/h"), os("/u")), None);
        assert_eq!(
            units(resolve(true, None, os("/h"), os("/u"))),
            Some(
                Path::new("/h")
                    .join("cache")
                    .join("units")
                    .display()
                    .to_string()
            )
        );
        assert_eq!(
            units(resolve(true, None, None, os("/u"))),
            Some(
                Path::new("/u")
                    .join(".shiba")
                    .join("cache")
                    .join("units")
                    .display()
                    .to_string()
            )
        );
        assert_eq!(resolve(true, None, None, None), None);
        assert_eq!(resolve(false, None, os("/h"), os("/u")), None);
        assert_eq!(
            units(resolve(false, os("/s"), None, None)).as_deref(),
            Some("/s")
        );
    }

    #[test]
    fn eviction_removes_the_least_recently_used_first() {
        let dir = std::env::temp_dir().join(format!("shiba-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (old, new) = (Key([1; 32]), Key([2; 32]));
        publish(&dir, old, &[0; 100]);
        publish(&dir, new, &[0; 100]);
        let past = SystemTime::now() - Duration::from_secs(100);
        fs::File::options()
            .append(true)
            .open(entry(&dir, old))
            .and_then(|file| file.set_modified(past))
            .expect("age");
        evict(&dir, 200);
        assert!(!entry(&dir, old).exists() && entry(&dir, new).exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
