//! Reading files that another may change meanwhile.

use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::Path;

use crate::physical;

/// Which file a path leads to, whatever its name is: equal for two names of one file.
/// Without file numbers it is the path on the disk, which tells hard links apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Identity(
    #[cfg(unix)] (u64, u64),
    #[cfg(not(unix))] std::path::PathBuf,
);

impl Identity {
    /// That of what is at `path` itself, which may be a link.
    pub fn of(path: &Path) -> io::Result<Identity> {
        let meta = fs::symlink_metadata(path)?;
        Identity::with(path, &meta)
    }

    /// The same, if `meta` is of what is at `path`.
    #[cfg(unix)]
    pub fn with(_path: &Path, meta: &Metadata) -> io::Result<Identity> {
        use std::os::unix::fs::MetadataExt;
        Ok(Identity((meta.dev(), meta.ino())))
    }

    /// The system gives the name as it is on the disk.
    #[cfg(not(unix))]
    pub fn with(path: &Path, _meta: &Metadata) -> io::Result<Identity> {
        Ok(Identity(physical(path)?))
    }
}

/// Opens a regular file. Anything else, as a pipe that nothing writes to, is an error at once.
pub fn open(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    // Opening a device may do something already.
    let is_file = |meta: Metadata| {
        let why = || io::Error::other("it is no regular file");
        meta.is_file().then_some(()).ok_or_else(why)
    };
    is_file(fs::metadata(path)?)?;
    let file = options.open(path)?;
    is_file(file.metadata()?)?;
    Ok(file)
}

pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open(path.as_ref())?.read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    let mut text = String::new();
    open(path.as_ref())?.read_to_string(&mut text)?;
    Ok(text)
}

/// Opens the regular file whose physical path is `real`, if that is still so: a link that took
/// the place of a part of it is an error.
pub fn open_real(real: &Path) -> io::Result<File> {
    let changed = || io::Error::other("it was replaced while it was copied");
    let file = open(real)?;
    if physical(real)? != real || !is_at(&file, real)? {
        return Err(changed());
    }
    Ok(file)
}

#[cfg(not(windows))]
fn is_at(file: &File, real: &Path) -> io::Result<bool> {
    Ok(Identity::of(real)? == Identity::with(real, &file.metadata()?)?)
}

/// By the path of the open file: that of `real` may lead to another one by now.
#[cfg(windows)]
fn is_at(file: &File, real: &Path) -> io::Result<bool> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFinalPathNameByHandleW(
            file: *mut std::ffi::c_void,
            path: *mut u16,
            size: u32,
            flags: u32,
        ) -> u32;
    }
    // As long as a path can be.
    let mut path = vec![0_u16; 32768];
    // SAFETY: the handle is open, and `path` is writable and as long as said.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            0,
        )
    };
    match path.get(..length as usize) {
        Some([]) | None => Err(io::Error::last_os_error()),
        // `canonicalize` gives a path in the same form.
        Some(path) => Ok(std::ffi::OsString::from_wide(path) == *real.canonicalize()?.as_os_str()),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::{open_real, read, Identity};
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_link_that_came_later_is_not_followed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = crate::physical(dir.path()).expect("physical");
        fs::create_dir(root.join("a")).expect("mkdir");
        fs::create_dir(root.join("b")).expect("mkdir");
        for name in ["a/x", "b/x"] {
            fs::write(root.join(name), name).expect("write");
        }
        let real = root.join("a/x");
        assert!(open_real(&real).is_ok());
        fs::remove_file(&real).expect("remove");
        symlink(root.join("b/x"), &real).expect("link");
        assert!(open_real(&real).is_err());
        fs::remove_dir_all(root.join("a")).expect("remove");
        symlink(root.join("b"), root.join("a")).expect("link");
        assert!(open_real(&real).is_err());
        assert_ne!(
            Identity::of(&root.join("a")).expect("a"),
            Identity::of(&root.join("b")).expect("b")
        );
    }

    #[test]
    fn a_pipe_is_not_waited_for() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pipe = dir.path().join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.expect("mkfifo").success());
        assert!(read(&pipe).is_err());
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::{is_at, open, open_real};
    use std::fs;
    use std::path::Path;

    /// A link to a folder that every account may make.
    fn junction(link: &Path, to: &Path) {
        let plain = |path: &Path| path.display().to_string().replace(r"\\?\", "");
        let mut command = std::process::Command::new("cmd");
        command.args(["/c", "mklink", "/J", &plain(link), &plain(to)]);
        assert!(command.output().expect("cmd").status.success());
    }

    #[test]
    fn a_link_that_came_later_is_not_followed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = crate::physical(dir.path()).expect("physical");
        for name in ["a", "b"] {
            fs::create_dir(root.join(name)).expect("mkdir");
            fs::write(root.join(name).join("x"), name).expect("write");
        }
        let real = root.join("a").join("x");
        assert!(open_real(&real).is_ok());
        fs::rename(root.join("a"), root.join("old")).expect("rename");
        junction(&root.join("a"), &root.join("b"));
        assert!(open_real(&real).is_err());
        // Opened through the link, which is gone again before the path is looked at.
        let file = open(&real).expect("open");
        fs::remove_dir(root.join("a")).expect("remove");
        fs::rename(root.join("old"), root.join("a")).expect("rename");
        assert!(!is_at(&file, &real).expect("a path"));
        assert!(open_real(&real).is_ok());
    }
}
