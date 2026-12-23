//! Lexical path helpers. No symlink is followed here.

use std::path::{Component, Path, PathBuf};

/// `path` without `.` and with `a/..` removed. `None` if it climbs above its start.
pub fn normalize(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(name) => out.push(name),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// The path from directory `from` to `to`, with `/`. Both relative to one root.
pub fn relative(from: &Path, to: &Path) -> String {
    let from: Vec<_> = from.components().collect();
    let to: Vec<_> = to.components().collect();
    let same = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts = vec!["..".to_string(); from.len() - same];
    parts.extend(
        to[same..]
            .iter()
            .map(|part| part.as_os_str().to_string_lossy().into_owned()),
    );
    if parts.is_empty() {
        return ".".to_string();
    }
    parts.join("/")
}

/// Whether `path` under `root` exists and, links followed, stays inside it.
pub fn inside(root: &Path, path: &Path) -> bool {
    root.join(path)
        .canonicalize()
        .is_ok_and(|real| real.starts_with(root))
}

#[cfg(test)]
mod tests {
    use super::{normalize, relative};
    use std::path::{Path, PathBuf};

    #[test]
    fn normalize_removes_dots_and_refuses_to_climb_out() {
        let of = |text: &str| normalize(Path::new(text));
        assert_eq!(of("a/./b/../c"), Some(PathBuf::from("a/c")));
        assert_eq!(of("a/../../c"), None);
        assert_eq!(of("/etc/passwd"), None);
    }

    #[test]
    fn relative_climbs_to_the_common_directory() {
        let of = |from: &str, to: &str| relative(Path::new(from), Path::new(to));
        assert_eq!(of("app/src", "res/x.txt"), "../../res/x.txt");
        assert_eq!(of("app/src", "app/src/x.txt"), "x.txt");
        assert_eq!(of("", "app"), "app");
        assert_eq!(of("app", "app"), ".");
    }
}
