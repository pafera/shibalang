//! A file's parse, shared between `check`'s plain pass and its
//! `cfg(test)` one.
//!
//! Only **parsing** is shareable: `cfg(test)` removes `#[cfg(not(test))]`
//! items, so the two passes are different programs and their `filter`,
//! `expand`, `resolve` and `global` must stay apart. But a `shiba_ast::File`
//! is what the parser made of a text — no configuration and no session
//! reaches it — so the same text parses to the same tree in both.
//!
//! A file is made under [`HOME`] and handed out as a copy moved to the
//! session's own id, the way [`crate::StdCache`] hands out std's.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rustc_hash::FxHashMap;
use shiba_ast as ast;
use shiba_ast::rehome::{Move, Rehome};
use shiba_diag::Diagnostic;
use shiba_span::FileId;

use crate::incremental::{self, FileInterface};

/// The id a shared parse is made under; no session's map reaches it.
///
/// Below `Span::DUMMY` (`MAX`), `shared::HOME` (`MAX - 1`) and the std
/// layout's throwaway id (`MAX - 2`), so a span that leaks out of a shared
/// parse fails loudly instead of naming std's file.
const HOME: FileId = FileId(u32::MAX - 3);

/// What one file's parse produced: the tree, the incremental interface (which
/// depends on the text and `std`, not on the configuration) and the parser's
/// own diagnostics.
#[derive(Clone)]
pub(crate) struct Parse {
    pub(crate) file: ast::File,
    pub(crate) interface: Arc<FileInterface>,
    pub(crate) diagnostics: Vec<Diagnostic>,
    /// `file` is filtered and expanded already, under the config
    /// named (`cfg(test)` off), with the `cfg` and `expand` diagnostics.
    pub(crate) expanded: Option<Expanded>,
}

/// The config an expanded parse was filtered under, and its `cfg` and
/// `expand` diagnostics.
pub(crate) type Expanded = (Arc<str>, Vec<Diagnostic>, Vec<Diagnostic>);

/// The portable path and the text itself: a hash alone would let two texts
/// that collide hand back the other's tree, which is a wrong program and no
/// error at all.
type Key = (PathBuf, String, bool, bool);

/// What a cache entry is keyed by, and the id its holder wants it back as.
pub(crate) struct Entry<'a> {
    pub(crate) portable: &'a Path,
    pub(crate) text: &'a str,
    pub(crate) incremental: bool,
    pub(crate) std: bool,
    pub(crate) id: FileId,
    /// The session's `cfg` config for this file, `test` off: an expanded
    /// parse is handed out only under the config it was filtered with.
    pub(crate) config: &'a str,
}

/// Parses, shared by every session that opts in
/// ([`crate::Session::share_parses`]).
#[derive(Default)]
pub struct ParseCache {
    held: Mutex<FxHashMap<Key, Arc<Parse>>>,
    /// The texts the first pass read from disk, and when it began.
    texts: Mutex<Option<Arc<Texts>>>,
    /// `select`'s scans, by path and text hash.
    pub(crate) scans: Mutex<crate::lazy::ScanCache>,
    /// How many filtered and expanded parses a later pass took.
    pub(crate) expanded_taken: std::sync::atomic::AtomicUsize,
}

/// Disk texts by path, and the time before the first of them was read.
pub(crate) type Texts = (std::time::SystemTime, FxHashMap<PathBuf, String>);

impl ParseCache {
    #[must_use]
    pub fn new() -> Arc<ParseCache> {
        Arc::new(ParseCache::default())
    }

    /// Keep the texts a pass read, unless an earlier pass's are kept: the
    /// first reads are the oldest, and `started` must precede them all.
    pub(crate) fn keep_texts(&self, texts: impl FnOnce() -> Texts) {
        let mut held = crate::lock(&self.texts);
        if held.is_none() {
            *held = Some(Arc::new(texts()));
        }
    }

    /// The kept texts and when their pass began.
    pub(crate) fn texts(&self) -> Option<Arc<Texts>> {
        crate::lock(&self.texts).clone()
    }

    /// The parse of `entry`'s text, as `entry.id`; `None` when this cache has
    /// not made it.
    pub(crate) fn get(&self, entry: &Entry<'_>) -> Option<Parse> {
        let key = (
            entry.portable.to_path_buf(),
            entry.text.to_string(),
            entry.incremental,
            entry.std,
        );
        let parse = crate::lock(&self.held).get(&key).cloned()?;
        if (parse.expanded.as_ref()).is_some_and(|(config, ..)| &**config != entry.config) {
            return None;
        }
        if parse.expanded.is_some() {
            self.expanded_taken
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Some(rehome(&parse, entry.id))
    }

    /// Keep `parse` — made under [`HOME`] — for `entry`'s text, and give it
    /// back as `entry.id`.
    ///
    /// The cache is dropped when it grows past the session's file count, which
    /// is what a command can ask for: `check` needs one package's parses for
    /// one more pass, so a bigger cache is a bigger peak, not a bigger hit.
    pub(crate) fn put(&self, entry: &Entry<'_>, parse: Parse, capacity: usize) -> Parse {
        let key = (
            entry.portable.to_path_buf(),
            entry.text.to_string(),
            entry.incremental,
            entry.std,
        );
        let mut held = crate::lock(&self.held);
        if held.len() >= capacity {
            held.clear();
        }
        held.insert(key, Arc::new(parse.clone()));
        drop(held);
        // The caller's copy moves to its id; only the kept one is cloned.
        let mut parse = parse;
        moved(&mut parse, entry.id);
        parse
    }
}

/// `parse` as `id`.
fn rehome(parse: &Parse, id: FileId) -> Parse {
    let mut copy = parse.clone();
    moved(&mut copy, id);
    copy
}

/// `parse`, made under [`HOME`], moved to `id` in place.
fn moved(parse: &mut Parse, id: FileId) {
    let by = Move { from: HOME, to: id };
    parse.file.rehome(by);
    let expanded = parse
        .expanded
        .iter_mut()
        .flat_map(|(_, cfg, expand)| cfg.iter_mut().chain(expand));
    for diag in parse.diagnostics.iter_mut().chain(expanded) {
        for (span, _) in &mut diag.spans {
            span.rehome(by);
        }
        for fix in &mut diag.fixes {
            fix.span.rehome(by);
        }
    }
}

/// Whether `text` can say `test` anywhere — the only way a file's
/// `#[cfg]`, `#[test]` or `cfg!` can depend on `cfg(test)`. A file that
/// cannot is filtered and expanded alike by both of `check`'s passes.
pub(crate) fn mentions_test(text: &str) -> bool {
    let ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let bytes = text.as_bytes();
    // `panic` too — a file that asks for `cfg(panic)` gets
    // its own key via `test` when the test pass flips abort→unwind, rather
    // than sharing the plain pass's abort-configured expansion.
    ["test", "panic"].iter().any(|&word| {
        text.match_indices(word).any(|(at, _)| {
            let before = at.checked_sub(1).map(|at| bytes[at]);
            let after = bytes.get(at + word.len()).copied();
            !before.is_some_and(ident) && !after.is_some_and(ident)
        })
    })
}

/// A file's `cfg` config as a key; `test`: `cfg(test)` is on and the text
/// can ask for it, else it is off, as both passes see it.
pub(crate) fn config_key(config: &shiba_resolve::cfg::Config, test: bool) -> String {
    // `panic` filters `#[cfg(panic = ..)]` items, which a shared expanded
    // tree must not silently change; but the test pass flipping
    // abort→unwind (context.rs) would otherwise key every file apart
    // and lose the plain pass's expansion. The filter runs under the
    // plain config for shared files (`!mentions || !under`), and a file
    // that mentions `panic` in cfg keeps its own key via `test` above.
    let config = shiba_resolve::cfg::Config {
        test,
        panic: String::from("abort"),
        ..config.clone()
    };
    format!("{config:?}")
}

/// The id a parse that will be shared is made under.
pub(crate) fn home() -> FileId {
    HOME
}

/// The interface a file gets, keyed by its text and `std` alone.
pub(crate) fn interface(
    portable: &Path,
    text: &str,
    file: &ast::File,
    std: bool,
    incremental: bool,
) -> Arc<FileInterface> {
    if !incremental {
        return Arc::new(FileInterface::default());
    }
    Arc::new(incremental::file_interface(portable, text, file, std))
}
