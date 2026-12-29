//! What the check, the lowering, the instantiation and the codegen of each body ask for of other
//! items, recorded while `SHIBA_MONO_VERIFY` is on: the build then holds each read against what
//! the key of its reader was made from. An input that no key has shows at the first build that
//! reads it, whatever is edited.
//!
//! An answer kept for later readers keeps what it read with it ([`Reads::keep`]), so each of them
//! reads that too ([`Reads::replay`]).

use std::cell::RefCell;
use std::hash::{BuildHasher, Hash};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use shiba_ast::Symbol;

use crate::DefId;

/// On whose behalf something is asked.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Reader {
    /// The check of this body, or the evaluation of this constant.
    Body(DefId),
    /// The code of the instance with this symbol.
    Code(Arc<str>),
    /// Making the instance of a function at arguments of this hash.
    Instance(DefId, Arc<str>),
    /// Making the drop glue of the type with this key.
    Glue(Arc<str>),
}

/// What was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Read {
    /// The declaration, type, signature, layout, value or hidden types of a definition.
    Def(DefId),
    /// An impl that was chosen.
    Impl(DefId),
    /// The code of a body.
    Text(DefId),
    /// The items of this name, found or not.
    Name(Symbol),
    /// The methods of this name on this struct or enum, found or not.
    Method(DefId, Symbol),
    /// An answer of this kind that was kept without what it read: a fault of the recording.
    Lost(&'static str),
}

/// Who reads on this thread, and the answers being worked out, innermost last.
#[derive(Default)]
struct Current {
    reader: Option<Reader>,
    kept: Vec<FxHashSet<Read>>,
}

thread_local! {
    static CURRENT: RefCell<Current> = RefCell::new(Current::default());
}

/// Puts the reader before back when dropped.
pub struct Reading(Current);

impl Drop for Reading {
    fn drop(&mut self) {
        let before = std::mem::take(&mut self.0);
        CURRENT.with(|current| *current.borrow_mut() = before);
    }
}

/// Until the result is dropped, this thread reads for `reader`.
#[must_use]
pub fn reading(reader: Reader) -> Reading {
    let next = Current {
        reader: Some(reader),
        kept: Vec::new(),
    };
    Reading(CURRENT.with(|current| current.replace(next)))
}

/// The name of a kept answer: its kind and the hash of its key.
type Answer = (&'static str, u64);

/// The reads of one build.
#[derive(Debug, Default)]
pub struct Reads {
    all: Mutex<FxHashSet<(Reader, Read)>>,
    kept: Mutex<FxHashMap<Answer, Arc<FxHashSet<Read>>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Reads {
    pub fn note(&self, read: Read) {
        let reader = CURRENT.with(|current| {
            let mut current = current.borrow_mut();
            match current.kept.last_mut() {
                Some(kept) => {
                    kept.insert(read);
                    None
                }
                None => current.reader.clone(),
            }
        });
        if let Some(reader) = reader {
            lock(&self.all).insert((reader, read));
        }
    }

    /// What was recorded since the last call.
    pub fn take(&self) -> FxHashSet<(Reader, Read)> {
        std::mem::take(&mut lock(&self.all))
    }

    /// Until the result is dropped, keep what this thread reads with the answer of this kind for
    /// `key`. To be dropped before the answer itself is kept.
    #[must_use]
    pub fn keep(&self, kind: &'static str, key: impl Hash) -> Keeping<'_> {
        CURRENT.with(|current| current.borrow_mut().kept.push(FxHashSet::default()));
        Keeping {
            reads: self,
            answer: (kind, FxBuildHasher.hash_one(key)),
        }
    }

    /// The kept answer of this kind for `key` is read again, and all it read, if that was kept.
    pub fn replays(&self, kind: &'static str, key: impl Hash) -> bool {
        let answer = (kind, FxBuildHasher.hash_one(key));
        let kept = lock(&self.kept).get(&answer).cloned();
        if let Some(kept) = &kept {
            kept.iter().for_each(|&read| self.note(read));
        }
        kept.is_some()
    }

    /// [`Self::replays`], where it must have been kept.
    pub fn replay(&self, kind: &'static str, key: impl Hash) {
        if !self.replays(kind, key) {
            self.note(Read::Lost(kind));
        }
    }
}

/// See [`Reads::keep`].
pub struct Keeping<'a> {
    reads: &'a Reads,
    answer: Answer,
}

impl Drop for Keeping<'_> {
    fn drop(&mut self) {
        let read = CURRENT.with(|current| current.borrow_mut().kept.pop());
        let read = read.unwrap_or_default();
        let mut kept = lock(&self.reads.kept);
        let known = kept.entry(self.answer).or_default();
        if !read.is_subset(known) {
            *known = Arc::new(known.union(&read).copied().collect());
        }
        drop(kept);
        for read in read {
            self.reads.note(read);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PkgId;

    #[test]
    fn a_kept_answer_is_read_by_each_who_asks_for_it() {
        let reads = Reads::default();
        let def = |index| DefId::new(PkgId(0), index);
        let body = |index| Reader::Body(def(index));
        {
            let _reading = reading(body(1));
            let _outer = reads.keep("outer", 1);
            reads.note(Read::Def(def(10)));
            {
                let _inner = reads.keep("inner", 2);
                reads.note(Read::Def(def(11)));
                // Another body checked meanwhile reads for itself.
                let _other = reading(body(3));
                reads.note(Read::Def(def(12)));
            }
        }
        {
            let _reading = reading(body(2));
            reads.replay("outer", 1);
            reads.replay("outer", 5);
        }
        let mut all: Vec<_> = (reads.take().into_iter())
            .map(|(reader, read)| match (reader, read) {
                (Reader::Body(by), Read::Def(read)) => (by.index, read.index),
                (Reader::Body(by), Read::Lost("outer")) => (by.index, 0),
                other => panic!("{other:?}"),
            })
            .collect();
        all.sort_unstable();
        assert_eq!(all, [(1, 10), (1, 11), (2, 0), (2, 10), (2, 11), (3, 12)]);
        // Outside of any body nothing is recorded.
        reads.note(Read::Def(def(1)));
        assert!(reads.take().is_empty());
    }
}
