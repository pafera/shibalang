//! A [`StdLayout`]'s counts on disk, so a one-shot build skips
//! parsing all of std to measure it.

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use shiba_resolve::{ModulePath, StdLayout};

use crate::incremental::{self, field, KeyHash};

const MAGIC: &[u8; 8] = b"SHLAYT01";

/// The (std key, config) of a layout plus the compiler.
fn key((std, config): &(u64, String)) -> [u8; 32] {
    let mut hasher = KeyHash::new();
    incremental::compiler(&mut hasher);
    field(&mut hasher, &std.to_le_bytes());
    field(&mut hasher, config.as_bytes());
    hasher.finish().0
}

/// One file per config: a changed std or compiler overwrites it.
fn path(dir: &Path, (_, config): &(u64, String)) -> PathBuf {
    let hash: [u8; 32] = Sha256::digest(config.as_bytes()).into();
    let hex = shiba_span::hex(&hash[..8]);
    dir.join(format!("std-layout-{hex}"))
}

fn encode(key: &[u8; 32], layout: &StdLayout) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(key);
    let counts = layout.counts();
    out.extend_from_slice(&(counts.len() as u32).to_le_bytes());
    for (segments, items, bodies) in counts {
        out.extend_from_slice(&(segments.len() as u32).to_le_bytes());
        for segment in segments {
            out.extend_from_slice(&(segment.len() as u32).to_le_bytes());
            out.extend_from_slice(segment.as_bytes());
        }
        out.extend_from_slice(&items.to_le_bytes());
        out.extend_from_slice(&bodies.to_le_bytes());
    }
    let sum: [u8; 32] = Sha256::digest(&out).into();
    out.extend_from_slice(&sum);
    out
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
}

/// `None` unless `bytes` is whole, unaltered and for `key`.
fn decode(key: &[u8; 32], bytes: &[u8]) -> Option<StdLayout> {
    let (body, sum) = bytes.split_at_checked(bytes.len().checked_sub(32)?)?;
    if Sha256::digest(body).as_slice() != sum {
        return None;
    }
    let mut read = Reader(body);
    if read.take(8)? != MAGIC || read.take(32)? != key {
        return None;
    }
    let n = read.u32()?;
    let mut counts = Vec::new();
    for _ in 0..n {
        let mut segments = Vec::new();
        for _ in 0..read.u32()? {
            let len = read.u32()? as usize;
            segments.push(std::str::from_utf8(read.take(len)?).ok()?);
        }
        let (items, bodies) = (read.u32()?, read.u32()?);
        counts.push((ModulePath::new(&segments), items, bodies));
    }
    if !read.0.is_empty() {
        return None;
    }
    StdLayout::from_counts(counts)
}

/// The layout stored in `dir` for `layout_key`, if it is intact.
pub(crate) fn load(dir: &Path, layout_key: &(u64, String)) -> Option<StdLayout> {
    let path = path(dir, layout_key);
    if !incremental::usable(dir) || !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    decode(&key(layout_key), &fs::read(path).ok()?)
}

/// Store `layout` in `dir` through a temporary name; failures are ignored.
pub(crate) fn store(dir: &Path, layout_key: &(u64, String), layout: &StdLayout) {
    if !incremental::usable(dir) || fs::create_dir_all(dir).is_err() {
        return;
    }
    let bytes = encode(&key(layout_key), layout);
    let _ = incremental::replace(&path(dir, layout_key), &bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> StdLayout {
        let counts = [
            (ModulePath::new(&["std"]), 3, 2),
            (ModulePath::new(&["std", "vec"]), 5, 7),
            (ModulePath::new(&["std", "io", "fs"]), 1, 0),
        ];
        StdLayout::from_counts(counts).expect("laid out")
    }

    #[test]
    fn a_stored_layout_loads_equal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let key = (7, "cfg".to_string());
        assert!(load(dir.path(), &key).is_none());
        store(dir.path(), &key, &sample());
        assert_eq!(load(dir.path(), &key), Some(sample()));
    }

    #[test]
    fn a_corrupt_truncated_or_mismatched_layout_is_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let key = (7, "cfg".to_string());
        store(dir.path(), &key, &sample());
        let file = path(dir.path(), &key);
        let good = fs::read(&file).expect("stored");
        // Another std with the same config: same file, other key.
        assert!(load(dir.path(), &(8, "cfg".to_string())).is_none());
        for at in [0, 9, 45, good.len() / 2, good.len() - 1] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            fs::write(&file, &bad).expect("write");
            assert!(load(dir.path(), &key).is_none(), "flipped byte {at}");
        }
        for len in [0, 10, good.len() - 1] {
            fs::write(&file, &good[..len]).expect("write");
            assert!(load(dir.path(), &key).is_none(), "truncated to {len}");
        }
        // A rebuild overwrites the bad file.
        store(dir.path(), &key, &sample());
        assert_eq!(load(dir.path(), &key), Some(sample()));
    }

    #[test]
    fn std_layout_from_disk_equals_the_measured_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("src");
        fs::create_dir_all(&src).expect("src");
        fs::write(src.join("main.shiba"), "fn main() {}\n").expect("write");
        let mut package = crate::PackageSource::load("app", dir.path()).expect("load");
        let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
        package.add_dependency("std", &std_path).expect("std");
        let options = crate::Options {
            root: dir.path().to_path_buf(),
            out_dir: dir.path().join("out"),
            emit: crate::Emit::Check,
            std_path: Some(std_path),
            ..crate::Options::default()
        };
        let mut session = crate::Session::new(options);
        let _ = session.compile_package(&package);
        let measured = session.std_layout.clone().expect("a std layout");
        let key = (1, "real".to_string());
        store(dir.path(), &key, &measured);
        assert_eq!(load(dir.path(), &key).as_ref(), Some(&*measured));
    }
}
