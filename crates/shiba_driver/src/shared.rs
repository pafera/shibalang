//! std's parse, `#[cfg]` filter and expansion, shared by every session
//! in a process that opts in ([`crate::Session::share_std`]). A file is made
//! once under [`HOME`] and handed out as a copy moved to the session's id.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use rustc_hash::{FxHashMap, FxHasher};
use shiba_ast as ast;
use shiba_ast::rehome::{Move, Rehome};
use shiba_diag::ErrorSink;
use shiba_resolve::cfg::Config;
use shiba_resolve::StdLayout;
use shiba_span::FileId;

use crate::incremental::{self, FileInterface};
use crate::lazy::StdGraph;
use crate::std_front::StdFront;

/// The id a shared file is made under; no session's map reaches it.
const HOME: FileId = FileId(u32::MAX - 1);

/// Files held before the least recently used go (the fixture loops
/// hold at most 129, two configs of std).
const CAPACITY: usize = 512;

/// One version per key: a new text replaces the old.
#[derive(PartialEq, Eq, Hash)]
struct Key {
    path: PathBuf,
    config: String,
    interface: bool,
}

struct Held {
    text: u64,
    used: u64,
    slot: Slot,
}

#[derive(Default)]
struct Slots {
    held: FxHashMap<Key, Held>,
    clock: u64,
}

struct Entry {
    text: String,
    file: ast::File,
    interface: Arc<FileInterface>,
}

type Slot = Arc<OnceLock<Option<Entry>>>;

/// Shared std front-end work, keyed by path, text, config and whether the
/// file's incremental interface is wanted.
pub struct StdCache {
    slots: Mutex<Slots>,
    capacity: usize,
    /// std's selection graphs, newest last.
    graphs: Mutex<Vec<Arc<StdGraph>>>,
    /// std layouts by (std key, config), newest last.
    layouts: Mutex<Vec<(LayoutKey, LayoutSlot)>>,
    /// std front snapshots by layout key, newest last.
    fronts: Mutex<Vec<(LayoutKey, FrontSlot)>>,
}

type LayoutKey = (u64, String);

/// Built once: a concurrent caller waits for it.
type LayoutSlot = Arc<OnceLock<Arc<StdLayout>>>;

/// Built once, kept as `None` when std alone reported anything.
type FrontSlot = Arc<OnceLock<Option<Arc<StdFront>>>>;

/// Layout keys whose [`StdFront`] is kept.
const FRONTS: usize = 4;

/// std versions whose [`StdGraph`] is kept.
const GRAPHS: usize = 4;

/// (std, config) pairs whose [`StdLayout`] is kept.
const LAYOUTS: usize = 8;

/// [`StdCache::stats`]: files held, distinct (config, interface) pairs and
/// the source bytes of the files (a proxy for their ASTs).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StdCacheStats {
    pub files: usize,
    pub variants: usize,
    pub bytes: usize,
}

impl StdCache {
    #[must_use]
    pub fn new() -> Arc<StdCache> {
        StdCache::with_capacity(CAPACITY)
    }

    /// A cache of at most `files` files (at least one).
    #[must_use]
    pub fn with_capacity(files: usize) -> Arc<StdCache> {
        Arc::new(StdCache {
            slots: Mutex::default(),
            capacity: files.max(1),
            graphs: Mutex::default(),
            layouts: Mutex::default(),
            fronts: Mutex::default(),
        })
    }

    /// The one cache of this process.
    #[must_use]
    pub fn global() -> Arc<StdCache> {
        static GLOBAL: OnceLock<Arc<StdCache>> = OnceLock::new();
        GLOBAL.get_or_init(StdCache::new).clone()
    }

    /// How many files the cache holds.
    #[must_use]
    pub fn files(&self) -> usize {
        let slots = crate::lock(&self.slots);
        slots
            .held
            .values()
            .filter(|held| matches!(held.slot.get(), Some(Some(_))))
            .count()
    }

    /// The [`StdGraph`] of the std whose key is `key`, built once.
    pub(crate) fn std_graph(&self, key: u64, build: impl FnOnce() -> StdGraph) -> Arc<StdGraph> {
        let found = |graphs: &mut Vec<Arc<StdGraph>>| {
            let at = graphs.iter().position(|graph| graph.key == key)?;
            let graph = graphs.remove(at);
            graphs.push(graph.clone());
            Some(graph)
        };
        if let Some(graph) = found(&mut crate::lock(&self.graphs)) {
            return graph;
        }
        let built = Arc::new(build());
        let mut graphs = crate::lock(&self.graphs);
        if let Some(graph) = found(&mut graphs) {
            return graph;
        }
        if graphs.len() == GRAPHS {
            graphs.remove(0);
        }
        graphs.push(built.clone());
        built
    }

    /// The [`StdLayout`] of the std whose key is `key` under `config`,
    /// built once.
    pub(crate) fn std_layout(
        &self,
        key: LayoutKey,
        build: impl FnOnce() -> StdLayout,
    ) -> Arc<StdLayout> {
        let slot = most_recent(&mut crate::lock(&self.layouts), key, LAYOUTS);
        slot.get_or_init(|| Arc::new(build())).clone()
    }

    /// The [`StdFront`] for layout `key`, built once; `None` when
    /// `build` gave none.
    pub(crate) fn std_front(
        &self,
        key: LayoutKey,
        build: impl FnOnce() -> Option<StdFront>,
    ) -> Option<Arc<StdFront>> {
        let slot = most_recent(&mut crate::lock(&self.fronts), key, FRONTS);
        slot.get_or_init(|| build().map(Arc::new)).clone()
    }

    /// The std fronts held, newest last.
    #[must_use]
    pub fn std_fronts(&self) -> Vec<Arc<StdFront>> {
        (crate::lock(&self.fronts).iter())
            .filter_map(|(_, slot)| slot.get().cloned().flatten())
            .collect()
    }

    /// How many std selection graphs the cache holds.
    #[must_use]
    pub fn std_graphs(&self) -> usize {
        crate::lock(&self.graphs).len()
    }

    /// What the cache holds.
    #[must_use]
    pub fn stats(&self) -> StdCacheStats {
        let slots = crate::lock(&self.slots);
        let mut stats = StdCacheStats::default();
        let mut variants = rustc_hash::FxHashSet::default();
        for (key, held) in &slots.held {
            if let Some(Some(entry)) = held.slot.get() {
                stats.files += 1;
                stats.bytes += entry.text.len();
                variants.insert((&key.config, key.interface));
            }
        }
        stats.variants = variants.len();
        stats
    }

    /// The file at `path` holding `text`, filtered with `config` and
    /// expanded, as `id`; `None` when any step reported a diagnostic or the
    /// file has an `import` (both stay on the session's own path).
    pub(crate) fn get(
        &self,
        path: &Path,
        portable: &Path,
        text: &str,
        config: &Config,
        interface: bool,
        id: FileId,
    ) -> Option<(ast::File, Arc<FileInterface>)> {
        let mut hasher = FxHasher::default();
        text.hash(&mut hasher);
        let hash = hasher.finish();
        let key = Key {
            path: path.to_path_buf(),
            config: format!("{config:?}"),
            interface,
        };
        // An evicted or replaced slot stays alive for whoever holds it, so a
        // session waiting on its in-flight parse still gets it.
        let slot = {
            let mut slots = crate::lock(&self.slots);
            slots.clock += 1;
            let used = slots.clock;
            let held = slots.held.entry(key).or_insert_with(|| Held {
                text: hash,
                used,
                slot: Slot::default(),
            });
            if held.text != hash {
                held.text = hash;
                held.slot = Slot::default();
            }
            held.used = used;
            let slot = held.slot.clone();
            if slots.held.len() > self.capacity {
                evict(&mut slots, self.capacity);
            }
            slot
        };
        let entry = slot
            .get_or_init(|| make(portable, text, config, interface))
            .as_ref()?;
        if entry.text != text {
            return None;
        }
        let mut file = entry.file.clone();
        file.rehome(Move { from: HOME, to: id });
        Some((file, entry.interface.clone()))
    }
}

/// `key`'s slot, made if missing, moved last; the oldest past `cap` dropped.
fn most_recent<T: Default + Clone>(
    held: &mut Vec<(LayoutKey, T)>,
    key: LayoutKey,
    cap: usize,
) -> T {
    let entry = match held.iter().position(|(at, _)| *at == key) {
        Some(at) => held.remove(at),
        None => (key, T::default()),
    };
    if held.len() == cap {
        held.remove(0);
    }
    let slot = entry.1.clone();
    held.push(entry);
    slot
}

/// Drops the least recently used files down to three quarters of `capacity`,
/// so a full cache scans once per quarter of it.
fn evict(slots: &mut Slots, capacity: usize) {
    let keep = (capacity * 3 / 4).max(1);
    let mut used: Vec<u64> = slots.held.values().map(|held| held.used).collect();
    let cut = used.len() - keep;
    let (_, &mut oldest_kept, _) = used.select_nth_unstable(cut);
    slots.held.retain(|_, held| held.used >= oldest_kept);
}

fn make(path: &Path, text: &str, config: &Config, interface: bool) -> Option<Entry> {
    let mut sink = ErrorSink::new();
    let tokens = shiba_lexer::tokenize(HOME, text, &mut sink);
    let mut file = shiba_parser::parse_file(HOME, text, &tokens, &mut sink);
    let imports = file
        .items
        .iter()
        .any(|item| matches!(item.kind, ast::ItemKind::Import(_)));
    if imports || !sink.take().is_empty() {
        return None;
    }
    let interface = if interface {
        incremental::file_interface(path, text, &file, config.in_std)
    } else {
        FileInterface::default()
    };
    shiba_resolve::cfg::filter(&mut file, config, &mut sink);
    shiba_resolve::expand(&mut file, HOME, &mut sink);
    sink.take().is_empty().then(|| Entry {
        text: text.to_string(),
        file,
        interface: Arc::new(interface),
    })
}
