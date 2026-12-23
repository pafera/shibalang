//! A global string interner, so identifiers are `Copy` and compare by index.

use std::collections::HashMap;
use std::fmt;
use std::hash::{BuildHasher, BuildHasherDefault};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError, RwLock};

use rustc_hash::FxHasher;

/// An interned string. Interning leaks the string, which is bounded by the
/// number of distinct names a program mentions.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Symbol(u32);

type Fx = BuildHasherDefault<FxHasher>;

/// Names hash to one of these maps, so parse threads rarely share a lock.
const SHARDS: usize = 64;
/// `as_str` reads a chunked table with no lock; ids past it use `OVERFLOW`.
const CHUNK: usize = 1 << 12;
const CHUNKS: usize = 1 << 12;

type Chunk = &'static [OnceLock<&'static str>];

type Shard = RwLock<HashMap<&'static str, u32, Fx>>;

static SHARD_MAPS: [OnceLock<Shard>; SHARDS] = [const { OnceLock::new() }; SHARDS];
static TABLE: [OnceLock<Chunk>; CHUNKS] = [const { OnceLock::new() }; CHUNKS];
static OVERFLOW: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
static NEXT: AtomicU32 = AtomicU32::new(0);

fn shard(name: &str) -> &'static Shard {
    let at = Fx::default().hash_one(name) as usize % SHARDS;
    SHARD_MAPS[at].get_or_init(|| RwLock::new(HashMap::default()))
}

impl Symbol {
    #[must_use]
    pub fn intern(name: &str) -> Symbol {
        let shard = shard(name);
        let known = shard.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(&index) = known.get(name) {
            return Symbol(index);
        }
        drop(known);
        let mut map = shard.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(&index) = map.get(name) {
            return Symbol(index);
        }
        let leaked: &'static str = Box::leak(name.to_string().into_boxed_str());
        let index = NEXT.fetch_add(1, Ordering::Relaxed);
        let at = index as usize;
        if at < CHUNK * CHUNKS {
            let chunk = TABLE[at / CHUNK]
                .get_or_init(|| Box::leak((0..CHUNK).map(|_| OnceLock::new()).collect()));
            let _ = chunk[at % CHUNK].set(leaked);
        } else {
            let mut overflow = OVERFLOW.lock().unwrap_or_else(PoisonError::into_inner);
            let past = at - CHUNK * CHUNKS;
            if overflow.len() <= past {
                overflow.resize(past + 1, "");
            }
            overflow[past] = leaked;
        }
        // Published before the id leaves the shard's lock.
        map.insert(leaked, index);
        Symbol(index)
    }

    pub fn as_str(self) -> &'static str {
        let at = self.0 as usize;
        if at < CHUNK * CHUNKS {
            return TABLE[at / CHUNK]
                .get()
                .and_then(|chunk| chunk[at % CHUNK].get())
                .copied()
                .unwrap_or("");
        }
        let overflow = OVERFLOW.lock().unwrap_or_else(PoisonError::into_inner);
        overflow.get(at - CHUNK * CHUNKS).copied().unwrap_or("")
    }

    #[must_use]
    pub fn index(self) -> u32 {
        self.0
    }
}

impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.as_str())
    }
}

impl serde::Serialize for Symbol {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interning_is_idempotent() {
        let a = Symbol::intern("foo");
        let b = Symbol::intern("foo");
        assert_eq!(a, b);
        assert_eq!(a.as_str(), "foo");
        assert_ne!(a, Symbol::intern("bar"));
    }
}
