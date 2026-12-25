//! One build at a time in a build directory: two would delete each other's objects.
use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

/// The lock of a build directory, given back when the last clone drops.
pub struct Held(File);

impl Drop for Held {
    fn drop(&mut self) {
        // Windows may release a closed file's lock later.
        let _ = self.0.unlock();
    }
}

/// What this process holds: its threads build programs of one package together.
type Slot = Arc<Mutex<Weak<Held>>>;
static SLOTS: Mutex<BTreeMap<PathBuf, Slot>> = Mutex::new(BTreeMap::new());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Wait until no other process builds in `dir`. `None` if there cannot be a lock, as on
/// some network file systems: the build goes on without one.
pub fn hold(dir: &Path) -> Option<Arc<Held>> {
    let slot = lock(&SLOTS).entry(dir.to_path_buf()).or_default().clone();
    let mut slot = lock(&slot);
    if let Some(held) = slot.upgrade() {
        return Some(held);
    }
    let held = Arc::new(Held(wait(dir)?));
    *slot = Arc::downgrade(&held);
    Some(held)
}

/// Whether another process builds in `dir`.
#[cfg(unix)]
pub fn busy(dir: &Path) -> bool {
    open(&dir.with_extension("lock"))
        .is_some_and(|file| matches!(file.try_lock(), Err(TryLockError::WouldBlock)))
}

fn open(path: &Path) -> Option<File> {
    let mut options = File::options();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    // Shared to read and write, not to delete: `shibac clean` cannot remove it while it is open.
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 1 | 2);
    options.open(path).ok()
}

fn wait(dir: &Path) -> Option<File> {
    // Beside `dir`, which a build may make anew.
    let path = dir.with_extension("lock");
    let mut said = false;
    loop {
        fs::create_dir_all(path.parent()?).ok()?;
        let file = open(&path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                if !said {
                    let dir = dir.display();
                    shiba_diag::progress::eprint_line(&format!(
                        "shibac: waiting for another build in `{dir}`"
                    ));
                    said = true;
                }
                file.lock().ok()?;
            }
            Err(TryLockError::Error(_)) => return None,
        }
        if still_at(&file, &path) {
            return Some(file);
        }
    }
}

/// Whether `path` is still `file`: `shibac clean` may have removed it meanwhile.
#[cfg(unix)]
fn still_at(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let id = |meta: fs::Metadata| (meta.dev(), meta.ino());
    match (file.metadata(), fs::symlink_metadata(path)) {
        (Ok(file), Ok(path)) => id(file) == id(path),
        _ => false,
    }
}

/// Nothing removes a file that [`open`] has open.
#[cfg(not(unix))]
fn still_at(_file: &File, _path: &Path) -> bool {
    true
}

/// The programs of one test run, under names of their own: a build that starts while
/// the tests run replaces the file it built.
pub struct Programs {
    /// `run-<process>-<count>.lock`, held while the run lasts.
    path: PathBuf,
    lock: Option<File>,
    kept: Vec<PathBuf>,
}

/// The longest path that Windows starts a program from.
const MAX_PATH: usize = 259;

impl Programs {
    /// With a lock file in `dir`. The caller holds the build directory.
    pub fn new(dir: &Path) -> Option<Programs> {
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        for entry in fs::read_dir(dir).ok()?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("run-") && ended(&entry.path()) {
                let _ = fs::remove_file(entry.path());
            }
        }
        let path = dir.join(format!("run-{}-{count}.lock", std::process::id()));
        let lock = open(&path)?;
        lock.try_lock().ok()?;
        Some(Programs {
            path,
            lock: Some(lock),
            kept: Vec::new(),
        })
    }

    /// `program` under a name that stays, beside it, or as it is if that cannot be.
    pub fn keep(&mut self, program: &Path) -> PathBuf {
        let kept = self.name_of(program).filter(|(built, kept)| {
            // Left by a run with the same process number. A copy over a link to `built` would
            // empty it.
            let _ = fs::remove_file(kept);
            !kept.exists()
                && (fs::hard_link(built, kept).or_else(|_| fs::copy(built, kept).map(drop))).is_ok()
        });
        let Some((_, kept)) = kept else {
            return program.to_path_buf();
        };
        self.kept.push(kept.clone());
        kept
    }

    /// The file of `program` and its name in this run, once those of runs that ended are gone.
    fn name_of(&self, program: &Path) -> Option<(PathBuf, PathBuf)> {
        let suffix = std::env::consts::EXE_SUFFIX;
        let (dir, name) = (program.parent()?, program.file_name()?.to_str()?);
        let locks = self.path.parent()?;
        let start = format!("{name}.run-");
        for entry in fs::read_dir(dir).ok()?.flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            let id = (file.strip_prefix(&start)).and_then(|rest| rest.strip_suffix(suffix));
            if id.is_some_and(|id| ended(&locks.join(format!("run-{id}.lock")))) {
                let _ = fs::remove_file(entry.path());
            }
        }
        let id = self.path.file_stem()?.to_str()?;
        let kept = dir.join(format!("{name}.{id}{suffix}"));
        let fits = !cfg!(windows) || kept.as_os_str().len() <= MAX_PATH;
        fits.then(|| (dir.join(format!("{name}{suffix}")), kept))
    }
}

/// Whether the run that held the lock file `path` is over.
fn ended(path: &Path) -> bool {
    !path.exists() || open(path).is_some_and(|file| file.try_lock().is_ok())
}

impl Drop for Programs {
    fn drop(&mut self) {
        for kept in &self.kept {
            let _ = fs::remove_file(kept);
        }
        drop(self.lock.take());
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program that a killed run with the same process number left does not cost the built one.
    #[test]
    fn a_left_program_is_replaced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let suffix = std::env::consts::EXE_SUFFIX;
        let built = dir.path().join(format!("app{suffix}"));
        fs::write(&built, "program").expect("built");
        let mut programs = Programs::new(dir.path()).expect("lock");
        let (_, name) = programs.name_of(&dir.path().join("app")).expect("name");
        fs::hard_link(&built, &name).expect("left");
        let kept = programs.keep(&dir.path().join("app"));
        assert_eq!(kept, name);
        for file in [&built, &kept] {
            assert_eq!(fs::read(file).expect("program"), b"program");
        }
        drop(programs);
        assert!(built.exists() && !kept.exists());
    }

    /// `shibac clean` during a build does not let another one begin.
    #[cfg(windows)]
    #[test]
    fn a_held_lock_file_stays() {
        let dir = tempfile::tempdir().expect("tempdir");
        let out = dir.path().join("dev");
        let held = hold(&out).expect("held");
        assert!(fs::remove_file(out.with_extension("lock")).is_err());
        drop(held);
        assert!(fs::remove_file(out.with_extension("lock")).is_ok());
    }
}
