//! What a resident compiler keeps between builds (docs/architecture.md, Resident compiler).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast as ast;
use shiba_diag::Diagnostic;
use shiba_hir::Package;
use shiba_resolve::{ModulePath, Resolved};
use shiba_span::FileId;
use shiba_typeck::Detached;

use crate::incremental::{FileInterface, Key, Manifest};

/// Values a build is done with, dropped by the caller off the request's path.
pub(crate) type Graveyard = Arc<Mutex<Vec<Box<dyn Send>>>>;

/// Where a build gives its expanded ASTs back, in its file order.
pub(crate) type Returned = Arc<Mutex<Option<Vec<(ModulePath, ast::File)>>>>;

/// A stamp this close to the time it was taken may hide a later write in
/// the same tick, so such a file is hashed next time.
const RACY: Duration = Duration::from_secs(2);

/// A file's identity on disk, trusted in place of its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Stamp {
    len: u64,
    /// Nanoseconds since the epoch, so the record is portable and ordered.
    mtime: u128,
    /// The inode, device and change time, when the platform has them.
    /// Without them a stamp is `len` + `mtime`, which a copy that restores
    /// both defeats, so [`Stamp::settled`] refuses to trust one. A record
    /// written before this field existed loads as `None`, which is never
    /// trusted: it is hashed.
    #[serde(default)]
    identity: Option<(u64, u64, (i64, i64))>,
}

impl Stamp {
    /// The stamp of `path`, `None` when it cannot be read.
    pub(crate) fn of(path: &Path) -> Option<Stamp> {
        let meta = fs::metadata(path).ok()?;
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.ino(), meta.dev(), (meta.ctime(), meta.ctime_nsec())))
        };
        // Off Unix there is no stamp, so every file is hashed. Windows has a
        // file index, a change time and a USN, and none is sound: `CopyFile`
        // over a file keeps the index and brings the source's times; a copy
        // made while a build runs would pair the new USN with the old text's
        // hash; and a mapped write moves the USN late.
        #[cfg(not(unix))]
        let identity = None;
        Some(Stamp {
            len: meta.len(),
            mtime: nanos(meta.modified().ok()?),
            identity,
        })
    }

    /// The stamp, unless it may describe bytes other than the ones a build
    /// read.
    ///
    /// The mtime and the change time are both at least `RACY` older than `at`:
    /// a file written just before the build could be written again in the same
    /// tick. On Unix a writer that puts the mtime back still moves the
    /// kernel-set ctime; off Unix there is no identity, so nothing is settled.
    /// `at` is when the build began, before it read anything.
    pub(crate) fn settled(self, at: SystemTime) -> Option<Stamp> {
        let now = at.duration_since(UNIX_EPOCH).ok()?.as_nanos();
        let (_, _, (ctime, ctime_nsec)) = self.identity?;
        let ctime = u128::try_from(ctime).ok()? * 1_000_000_000 + ctime_nsec as u128;
        let old = |time: u128| now.saturating_sub(time) >= RACY.as_nanos();
        (old(self.mtime) && old(ctime)).then_some(self)
    }

    /// The stamp, where a write always moves it.
    pub(crate) fn exact(self) -> Option<Stamp> {
        self.identity.map(|_| self)
    }

    /// The file's length, as the stamp saw it.
    pub(crate) fn len(self) -> u64 {
        self.len
    }
}

/// The time a file written now is given; none written later is older. Linux and
/// Windows give that of their last clock tick, some milliseconds ago.
pub(crate) fn write_time() -> SystemTime {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: an all-zero `timespec` is a valid out-buffer.
        let mut now: libc::timespec = unsafe { std::mem::zeroed() };
        // SAFETY: `now` is a writable `timespec`.
        let status = unsafe { libc::clock_gettime(libc::CLOCK_REALTIME_COARSE, &raw mut now) };
        let secs = u64::try_from(now.tv_sec).ok().filter(|_| status == 0);
        let time = secs.map(|secs| Duration::new(secs, now.tv_nsec as u32));
        if let Some(time) = time.and_then(|time| UNIX_EPOCH.checked_add(time)) {
            return time;
        }
    }
    #[cfg(windows)]
    {
        #[repr(C)]
        struct FileTime {
            low: u32,
            high: u32,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetSystemTimeAsFileTime(time: *mut FileTime);
        }
        let mut now = FileTime { low: 0, high: 0 };
        // SAFETY: `now` is a writable `FILETIME`; the call cannot fail.
        unsafe { GetSystemTimeAsFileTime(&raw mut now) };
        let time = from_file_time(u64::from(now.high) << 32 | u64::from(now.low));
        if let Some(time) = time {
            return time;
        }
    }
    SystemTime::now()
}

/// Wait, some milliseconds at most, until a file written now is newer than `start`.
/// What is read after that holds every write that does not look newer.
pub(crate) fn pass_tick(start: SystemTime) {
    // The bound is for a clock that was set back.
    for _ in 0..200 {
        if write_time() > start {
            return;
        }
        std::thread::sleep(Duration::from_micros(500));
    }
}

/// Whether `path` was written after `start`, so that a build which began then, and
/// read it after [`pass_tick`], may have read something else. A file that cannot be
/// read may have been.
pub(crate) fn changed_since(path: &Path, start: SystemTime) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return true;
    };
    // The change time alone, where there is one: an mtime can be in the future.
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt;
        let secs = u64::try_from(meta.ctime()).unwrap_or(0);
        UNIX_EPOCH.checked_add(Duration::new(secs, meta.ctime_nsec() as u32))
    };
    #[cfg(windows)]
    let changed =
        (attributes(path).and_then(|file| change_time(&file))).or_else(|| meta.modified().ok());
    #[cfg(not(any(unix, windows)))]
    let changed = meta.modified().ok();
    let Some(changed) = changed else {
        return true;
    };
    // Some file systems count whole seconds, or two.
    let whole = nanos(changed).is_multiple_of(1_000_000_000);
    let margin = if whole { RACY } else { Duration::ZERO };
    changed.checked_add(margin).is_none_or(|end| end > start)
}

/// A Windows file time, which counts units of 100 ns from 1601.
#[cfg(windows)]
fn from_file_time(ticks: u64) -> Option<SystemTime> {
    const TO_UNIX: u64 = 116_444_736_000_000_000;
    let ticks = ticks.checked_sub(TO_UNIX)?;
    let since = Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100);
    UNIX_EPOCH.checked_add(since)
}

/// The file or directory `path`, opened to ask about it.
#[cfg(windows)]
fn attributes(path: &Path) -> Option<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    /// Opens a directory too.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()
}

/// When the file or its attributes last changed, where the file system keeps that.
#[cfg(windows)]
fn change_time(file: &fs::File) -> Option<SystemTime> {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    #[derive(Default)]
    struct BasicInfo {
        created: i64,
        read: i64,
        written: i64,
        changed: i64,
        attributes: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            file: *mut std::ffi::c_void,
            class: i32,
            info: *mut BasicInfo,
            size: u32,
        ) -> i32;
    }
    const FILE_BASIC_INFO: i32 = 0;
    let mut info = BasicInfo::default();
    // SAFETY: the handle is open, and `info` is writable and as long as said.
    let done = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_BASIC_INFO,
            &raw mut info,
            size_of::<BasicInfo>() as u32,
        )
    };
    let ticks = u64::try_from(info.changed).ok().filter(|_| done != 0)?;
    from_file_time(ticks)
}

/// The size and dates of each file, a line each, for a record to compare with a later call.
/// A Windows copy keeps the modified and change times of its source, so a file replaced by an
/// older one is not [`changed_since`]. Elsewhere the change time tells, and this is empty.
pub(crate) fn dates<'a>(paths: impl Iterator<Item = &'a Path>) -> String {
    #[cfg(windows)]
    {
        let line = |path: &Path| {
            let file = attributes(path)?;
            let meta = file.metadata().ok()?;
            let changed = change_time(&file).map_or(0, nanos);
            let modified = nanos(meta.modified().ok()?);
            Some(format!("\n{} {modified} {changed}", meta.len()))
        };
        paths
            .map(|path| line(path).unwrap_or_else(|| "\n-".into()))
            .collect()
    }
    #[cfg(not(windows))]
    {
        let _ = paths;
        String::new()
    }
}

/// `time` as nanoseconds since the epoch, `0` before it.
fn nanos(time: SystemTime) -> u128 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos())
}

/// One source file as the last build read it.
pub(crate) struct CachedFile {
    /// `None` when only the hash can tell the file is unchanged.
    stamp: Option<Stamp>,
    hash: [u8; 32],
    pub(crate) text: Arc<str>,
    pub(crate) lines: Arc<[u32]>,
    pub(crate) parsed: Option<Parsed>,
    /// The AST after `cfg` and derive expansion, while no build holds it.
    expanded: Option<Expanded>,
    /// The files `include_bytes`/`include_str` read for it, with the hash
    /// each had: a changed one is a changed AST.
    includes: Vec<(PathBuf, [u8; 32])>,
    /// Each include's settled stamp, trusted in place of its hash.
    include_stamps: Vec<Option<Stamp>>,
}

impl CachedFile {
    /// Whether `path` still holds `text`, by its stamp alone.
    pub(crate) fn current(&self, path: &Path) -> bool {
        self.stamp.is_some() && Stamp::of(path) == self.stamp
    }

    /// The expanded AST, when it was made for file `id` under `config` and
    /// every file its includes read still holds what it held: by its stamp,
    /// else by its hash, counted in `hashed`.
    pub(crate) fn take_expanded(
        &mut self,
        id: FileId,
        config: &str,
        hashed: &mut usize,
    ) -> Option<Expanded> {
        let fits = self
            .expanded
            .as_ref()
            .is_some_and(|expanded| expanded.id == id && expanded.config == config)
            && (self.includes.iter().zip(&mut self.include_stamps)).all(|((path, hash), stamp)| {
                // It could not be read: look again, whatever its stamp.
                if *hash == [0; 32] {
                    return false;
                }
                let now = Stamp::of(path);
                if stamp.is_some() && now == *stamp {
                    return true;
                }
                *hashed += 1;
                let same = sha256_of(path) == Some(*hash);
                // Hashed and the same: settled, the stamp holds next time.
                *stamp = now
                    .filter(|_| same)
                    .and_then(|now| now.settled(SystemTime::now()));
                same
            });
        if fits {
            self.expanded.take()
        } else {
            self.expanded = None;
            None
        }
    }
}

/// The hash of what `path` holds, `None` when it cannot be read — the
/// incremental hash, which is what the manifest and replay record store and
/// what `incremental::content_key` computes.
///
/// Not to be confused with [`sha256_of`]: the two are compared against
/// different things and must not be interchanged.
pub(crate) fn content_hash(path: &Path) -> Option<[u8; 32]> {
    Some(crate::incremental::content_key(&fs::read(path).ok()?).0)
}

/// SHA-256 of what `path` holds, `None` when it cannot be read.
///
/// `shiba_resolve`'s include expander records each `include_str`/
/// `include_bytes` file's hash, and it cannot see `incremental::content_key`
/// (`shiba_resolve` does not depend on `shiba_driver`), so the include
/// comparison stays on SHA-256. Interchanging the two made every include look
/// edited on every build, so both live here, named for what they are.
pub(crate) fn sha256_of(path: &Path) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    Some(Sha256::digest(fs::read(path).ok()?).into())
}

/// A file's AST after `cfg` and derive expansion, with their diagnostics.
pub(crate) struct Expanded {
    id: FileId,
    /// The `#[cfg]` answers it was filtered with.
    config: String,
    pub(crate) file: ast::File,
    pub(crate) cfg: Vec<Diagnostic>,
    pub(crate) expand: Vec<Diagnostic>,
}

/// A source file a build read but did not load (a std module nothing
/// reached), kept with the settled stamp taken before the read.
pub(crate) struct Unloaded {
    stamp: Stamp,
    text: Arc<str>,
}

/// This build's source reads, by whether a stamp vouched for the
/// held text (`stamped`) or the file was opened (`read`).
#[derive(Default)]
pub(crate) struct Reads {
    pub(crate) stamped: AtomicUsize,
    pub(crate) read: AtomicUsize,
}

impl Reads {
    pub(crate) fn stamped(&self, n: usize) {
        self.stamped.fetch_add(n, Ordering::Relaxed);
    }

    pub(crate) fn read(&self, n: usize) {
        self.read.fetch_add(n, Ordering::Relaxed);
    }

    /// The counts so far, zeroed.
    pub(crate) fn take(&self) -> (usize, usize) {
        (
            self.stamped.swap(0, Ordering::Relaxed),
            self.read.swap(0, Ordering::Relaxed),
        )
    }
}

/// What a build expanded, waiting for its AST to come back.
pub(crate) struct Pending {
    /// The file's place among the build's files.
    pub(crate) index: usize,
    pub(crate) path: PathBuf,
    pub(crate) id: FileId,
    pub(crate) config: String,
    pub(crate) cfg: Vec<Diagnostic>,
    pub(crate) expand: Vec<Diagnostic>,
}

/// The last build's front end: its package, what resolving it did, and
/// its global context when that reported nothing.
pub(crate) struct Front {
    pub(crate) meta: FrontMeta,
    pub(crate) package: Package,
    pub(crate) ctxt: Option<Detached>,
}

/// What a front end was built from.
pub(crate) struct FrontMeta {
    /// Per file, in build order: its path, id, module and `cfg` answers.
    pub(crate) files: Vec<(PathBuf, FileId, ModulePath, String)>,
    /// Per file, its interface: the global context's reuse key.
    pub(crate) interfaces: Vec<Arc<crate::incremental::FileInterface>>,
    /// The files an `import` generated, with the hash of each text, in
    /// build order. A changed header changes them, so the front end is not
    /// reused.
    pub(crate) generated: Vec<(PathBuf, [u8; 32])>,
    /// How many definitions `collect` made.
    pub(crate) collected: usize,
    pub(crate) resolved: Resolved,
    /// Types interned when the kept context was built from scratch, which
    /// bounds how far reuse lets the interner grow.
    pub(crate) base_types: usize,
}

/// What a build hands back of its front end, once it is done with it.
#[derive(Default)]
pub(crate) struct Handed {
    pub(crate) meta: Option<FrontMeta>,
    pub(crate) package: Option<Package>,
    pub(crate) ctxt: Option<Detached>,
}

/// A file's parse, valid for the same text under the same id.
pub(crate) struct Parsed {
    pub(crate) id: FileId,
    pub(crate) module: ModulePath,
    pub(crate) incremental: bool,
    /// Whether the file has an `import`, whose bindings are generated from
    /// the raw AST.
    pub(crate) imports: bool,
    /// Taken from the parse cache rather than parsed here, so the
    /// `parsed` statistic must not count it.
    pub(crate) shared: bool,
    /// Empty when `shed`: the file's expansion is held instead.
    pub(crate) file: ast::File,
    /// `file` was dropped; [`Parsed::file_of`] parses the text again.
    pub(crate) shed: bool,
    pub(crate) interface: Arc<FileInterface>,
    pub(crate) diagnostics: Vec<Diagnostic>,
}

impl Parsed {
    /// Whether this parse is the one a build would make of file `id`.
    pub(crate) fn fits(&self, id: FileId, module: &ModulePath, incremental: bool) -> bool {
        self.id == id && self.module == *module && self.incremental == incremental
    }

    /// The raw AST of `text`, the file's held text: parsed again when shed.
    pub(crate) fn file_of(&self, text: &str) -> std::borrow::Cow<'_, ast::File> {
        if !self.shed {
            return std::borrow::Cow::Borrowed(&self.file);
        }
        let mut sink = shiba_diag::ErrorSink::new();
        let tokens = shiba_lexer::tokenize(self.id, text, &mut sink);
        std::borrow::Cow::Owned(shiba_parser::parse_file(self.id, text, &tokens, &mut sink))
    }
}

/// What reading a file found against the cache.
pub(crate) enum Probe {
    /// The cached text is current; with the stamp to keep.
    Same(Option<Stamp>),
    /// The text is new.
    Changed {
        text: Arc<str>,
        lines: Arc<[u32]>,
        hash: [u8; 32],
        stamp: Option<Stamp>,
    },
}

/// What one resident holds, per cache.
///
/// `text_bytes` and `interface_bytes` are counted; `parsed_bytes` and
/// `expanded_bytes` are the counted AST nodes times the allocator's measured
/// block size, which is a floor because not every node kind can be counted
/// (see [`Nodes`]). `total()` sums them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    /// Source files the resident holds.
    pub files: usize,
    /// The source text and its line index.
    pub text_bytes: usize,
    /// The parsed ASTs, node by node.
    pub parsed_bytes: usize,
    /// The expanded ASTs kept between builds, node by node.
    pub expanded_bytes: usize,
    /// The nodes counted in those two, which is where the bytes come from.
    pub nodes: usize,
    /// The incremental interfaces.
    pub interface_bytes: usize,
    /// The overlays: editor buffers and their parses.
    pub overlay_bytes: usize,
    /// Restored stored warnings kept between builds.
    pub restored_bytes: usize,
}

impl Held {
    /// The sum of every cache.
    #[must_use]
    pub fn total(&self) -> usize {
        self.text_bytes
            + self.parsed_bytes
            + self.expanded_bytes
            + self.interface_bytes
            + self.overlay_bytes
            + self.restored_bytes
    }
}

/// Counts an AST's items, expressions and names.
///
/// This is a **floor**, not a total: `Visitor`'s `walk_stmt`, `walk_type` and
/// `walk_pattern` bodies are trait defaults with no `walk::` free function, so
/// they cannot be counted and descended at once. Every statement, type and
/// pattern allocation is therefore missing, and the byte figure below is what
/// the counted nodes cost, not what the tree costs.
#[derive(Default)]
struct Nodes {
    count: usize,
}

impl<'ast> shiba_ast::visit::Visitor<'ast> for Nodes {
    fn walk_item(&mut self, item: &'ast ast::Item) {
        self.count += 1;
        shiba_ast::visit::walk::item(self, item);
    }

    fn walk_expr(&mut self, expr: &'ast ast::Expr) {
        self.count += 1;
        shiba_ast::visit::walk::expr(self, expr);
    }

    fn walk_ident(&mut self, _ident: &'ast ast::Ident) {
        self.count += 1;
    }
}

/// The node count of `file`.
fn nodes(file: &ast::File) -> usize {
    let mut counter = Nodes::default();
    shiba_ast::visit::Visitor::walk_file(&mut counter, file);
    counter.count
}

/// What the counted nodes of a tree cost in memory.
///
/// The constant is measured: `heap` on a resident that had checked a large package
/// reported 8,297,392 malloced blocks in 2,175,406,512 bytes, **262 bytes**
/// each, and the ASTs are most of those blocks. It is applied to a *floor* of
/// the node count (see [`Nodes`]), so this under-estimates — which is the safe
/// direction for a figure quoted as the caches' share.
///
/// No JSON length is added: `serde_json::to_vec` of every cached tree is
/// ~327 MB of transient allocation per `status`, which is itself the retention
/// the figure is trying to account for.
const NODE_BYTES: usize = 262;

fn tree_bytes(file: &ast::File) -> usize {
    nodes(file) * NODE_BYTES
}

/// What a resident compiler keeps between builds: the text and parse of each
/// file, the last incremental manifest, and the values builds are done with.
#[derive(Default)]
pub struct Resident {
    pub(crate) files: FxHashMap<PathBuf, CachedFile>,
    /// Files read but not loaded, so the next build need not read them.
    pub(crate) unloaded: FxHashMap<PathBuf, Unloaded>,
    pub(crate) reads: Reads,
    /// When the current build began; a stamp is settled against it.
    pub(crate) started: Option<SystemTime>,
    /// The hash of each non-source input (an include, a header clang
    /// read, `shiba.toml`) under its settled stamp.
    /// `None` for one that stats but cannot be read (a directory).
    hashes: Mutex<FxHashMap<PathBuf, Hashed>>,
    /// `manifest.json` as this process last wrote or read it.
    pub(crate) manifest: Option<(PathBuf, Stamp, Manifest)>,
    pub(crate) graveyard: Graveyard,
    /// The last build's expanded ASTs, in its file order, once it is done.
    pub(crate) returned: Returned,
    pub(crate) pending: Vec<Pending>,
    /// The last build was `--strict`, whose every file reads its raw
    /// parse, so `absorb` keeps them.
    pub(crate) strict: bool,
    /// Whether a build leaves its manifest and replay writes in `tail`
    /// for the caller to run once its reply is sent.
    pub(crate) defer_tail: bool,
    pub(crate) tail: Mutex<Vec<Tail>>,
    /// For a file a caller gave text for instead of letting the build
    /// read it (an editor buffer), that text and its parse, so the next
    /// check can tell a body-only edit from a signature change.
    pub(crate) overlays: FxHashMap<PathBuf, (String, ast::File)>,
    /// The last build's front end, once it is handed back.
    pub(crate) handed: Arc<Mutex<Handed>>,
    pub(crate) stats: ResidentStats,
    /// The last build's dependency graph and body keys.
    pub(crate) keys: crate::incremental::KeyCache,
    /// What a served `test` found last time, and the key it was found
    /// under: `shibac test`'s discovery result, which is not this crate's type.
    pub(crate) found: Mutex<Option<(String, Box<dyn std::any::Any + Send>)>>,
    /// Whether `take_found` handed a value out this build.
    pub(crate) discovery_reused: std::sync::atomic::AtomicBool,
    /// Each file's `lazy::scan`, under its text's hash.
    pub(crate) scans: crate::lazy::ScanCache,
    /// Stored warnings' restored diagnostics, under a key of the
    /// verdict key, body start and anchor spans they restore against, so a
    /// replay of an unchanged warning takes them instead of restoring again.
    pub(crate) restored: FxHashMap<crate::incremental::Key, Arc<Vec<Diagnostic>>>,
}

/// An input's settled stamp and the hash read under it.
type Hashed = (Stamp, Option<[u8; 32]>);

/// A build's disk write left for after its reply.
pub(crate) type Tail = Box<dyn FnOnce(&mut Resident) + Send>;

/// What the resident state saved in the last build.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ResidentStats {
    /// Source files of the build.
    pub files: usize,
    /// Files read from disk: new, or a stamp that could not be trusted.
    pub read: usize,
    /// Files parsed rather than taken from the cache.
    pub parsed: usize,
    /// Whether the incremental manifest came from memory.
    pub manifest_reused: bool,
    /// Whether the last build's package was reused, only bodies changing.
    pub resolve_reused: bool,
    /// Files whose bodies were lowered again when it was.
    pub bodies_lowered: usize,
    /// Files whose signatures were lowered again when it was.
    pub signatures_lowered: usize,
    /// Whether the last build's global context was reused.
    pub global_reused: bool,
    /// Owners whose body keys were computed, not taken from the last.
    pub keys_computed: usize,
    /// Included files hashed because their stamp could not be trusted.
    pub includes_hashed: usize,
    /// Files whose `cfg`/derive expansion was reused rather than made again
    /// (a cache that never hits costs memory and buys nothing, so the
    /// count is in the `ping` answer and a test asserts a hit).
    pub expansions_reused: usize,
    /// Files expanded again because no copy fitted.
    pub expansions_made: usize,
    /// Whether `test`'s discovery was reused rather than run again.
    pub discovery_reused: bool,
    /// Source texts a stamp vouched for, so they were not read.
    pub files_stamped: usize,
    /// Source files opened and read, across every pass.
    pub files_read: usize,
    /// Files whose `lazy::scan` was reused, and those scanned.
    pub scans_reused: usize,
    pub scans_made: usize,
}

impl Resident {
    #[must_use]
    pub fn new() -> Resident {
        Resident::default()
    }

    /// Have builds leave their manifest and replay writes for
    /// [`Resident::flush_tail`], so the caller replies first.
    pub fn defer_tail(&mut self, on: bool) {
        self.defer_tail = on;
    }

    /// Run the writes the last build left. The next build runs them first, so
    /// it reads what a build with no deferral would have written.
    pub fn flush_tail(&mut self) {
        let jobs =
            std::mem::take(&mut *self.tail.get_mut().unwrap_or_else(PoisonError::into_inner));
        for job in jobs {
            job(self);
        }
    }

    /// What the last build reused.
    #[must_use]
    pub fn stats(&self) -> ResidentStats {
        ResidentStats {
            discovery_reused: self.discovery_reused.load(Ordering::Relaxed),
            ..self.stats
        }
    }

    /// What this resident holds: each cache's size, so the daemon's
    /// RSS can be explained rather than guessed at.
    #[must_use]
    pub fn held(&self) -> Held {
        let mut held = Held {
            files: self.files.len(),
            ..Held::default()
        };
        for file in self.files.values() {
            held.text_bytes += file.text.len() + file.lines.len() * 4;
            if let Some(parsed) = &file.parsed {
                held.parsed_bytes += tree_bytes(&parsed.file);
                held.nodes += nodes(&parsed.file);
                held.interface_bytes += parsed.interface.bytes();
            }
            if let Some(expanded) = &file.expanded {
                held.expanded_bytes += tree_bytes(&expanded.file);
                held.nodes += nodes(&expanded.file);
            }
        }
        for held_text in self.unloaded.values() {
            held.text_bytes += held_text.text.len();
        }
        for (text, file) in self.overlays.values() {
            held.overlay_bytes += text.len() + tree_bytes(file);
        }
        // A restored diagnostic's own storage, a floor: the message,
        // each span's label and each fix's text, plus one Vec slot each.
        for again in self.restored.values() {
            for diag in again.iter() {
                held.restored_bytes += diag.message.len() + 48;
                for (_, label) in &diag.spans {
                    held.restored_bytes += 16 + label.as_ref().map_or(0, String::len);
                }
                for fix in &diag.fixes {
                    held.restored_bytes += 32 + fix.text.len();
                    held.restored_bytes += fix.path.as_ref().map_or(0, String::len);
                }
            }
        }
        held
    }

    /// Whether any table holds `path`.
    #[cfg(test)]
    pub(crate) fn tracks(&self, path: &Path) -> bool {
        self.files.contains_key(path)
            || self.unloaded.contains_key(path)
            || self.overlays.contains_key(path)
            || self.scans.holds(path)
    }

    /// Drop what is held for a path outside `live`, a file the build
    /// just finished no longer has.
    pub(crate) fn evict_except(&mut self, live: &FxHashSet<&Path>) {
        self.files.retain(|path, _| live.contains(path.as_path()));
        self.unloaded
            .retain(|path, _| live.contains(path.as_path()));
        self.overlays
            .retain(|path, _| live.contains(path.as_path()));
        self.scans.retain(live);
    }

    /// Keep `value` for [`Resident::take_graves`] instead of dropping it now.
    pub fn bury<T: Send + 'static>(&self, value: T) {
        self.graveyard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Box::new(value));
    }

    /// The values builds were done with, for the caller to drop when no
    /// one is waiting.
    #[must_use]
    pub fn take_graves(&self) -> Vec<Box<dyn Send>> {
        std::mem::take(
            &mut *self
                .graveyard
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Stat `path` and read it only when the stamp says it may have changed.
    pub(crate) fn probe(&self, path: &Path) -> Result<Probe, String> {
        let stamp = Stamp::of(path);
        let cached = self.files.get(path);
        if let (Some(entry), Some(stamp)) = (cached, stamp) {
            if entry.stamp == Some(stamp) {
                self.reads.stamped(1);
                return Ok(Probe::Same(Some(stamp)));
            }
        }
        // A text read before, unloaded, whose stamp still holds.
        let held = self
            .unloaded
            .get(path)
            .filter(|held| stamp == Some(held.stamp));
        let text: Arc<str> = if let Some(held) = held {
            self.reads.stamped(1);
            held.text.clone()
        } else {
            self.reads.read(1);
            fs::read_to_string(path)
                .map_err(|why| format!("{}: {why}", path.display()))?
                .into()
        };
        Ok(self.compare(path, text, stamp))
    }

    /// When the current build began; now, outside a build.
    fn started(&self) -> SystemTime {
        self.started.unwrap_or_else(SystemTime::now)
    }

    /// [`Resident::probe`] of a text already read, `stamp` taken before the
    /// read (the replay check's, so `load` does not read it again).
    pub(crate) fn compare(&self, path: &Path, text: Arc<str>, stamp: Option<Stamp>) -> Probe {
        let stamp = stamp.and_then(|stamp| stamp.settled(self.started()));
        let hash: [u8; 32] = crate::incremental::content_key(text.as_bytes()).0;
        match self.files.get(path) {
            Some(entry) if entry.hash == hash => Probe::Same(stamp),
            _ => Probe::Changed {
                lines: shiba_span::line_starts(&text),
                text,
                hash,
                stamp,
            },
        }
    }

    /// The text of `path` this resident holds, when a stamp says it is
    /// still what the file holds: loaded, or read and left unloaded.
    pub(crate) fn held_text(&self, path: &Path) -> Option<&Arc<str>> {
        if let Some(entry) = self.files.get(path) {
            return entry.current(path).then_some(&entry.text);
        }
        let held = self.unloaded.get(path)?;
        (Stamp::of(path) == Some(held.stamp)).then_some(&held.text)
    }

    /// The hash of what `path` holds, read only when its stamp is not
    /// the settled one the last read left.
    pub(crate) fn hash_of(&self, path: &Path) -> Option<[u8; 32]> {
        let stamp = Stamp::of(path);
        let hashes = self.hashes.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&(held, hash)) = hashes.get(path) {
            if stamp == Some(held) {
                self.reads.stamped(1);
                return hash;
            }
        }
        drop(hashes);
        let hash = content_hash(path);
        if hash.is_some() {
            self.reads.read(1);
        }
        let mut hashes = self.hashes.lock().unwrap_or_else(PoisonError::into_inner);
        match stamp.and_then(|stamp| stamp.settled(self.started())) {
            Some(stamp) => {
                hashes.insert(path.to_path_buf(), (stamp, hash));
            }
            None => {
                hashes.remove(path);
            }
        }
        hash
    }

    /// Keep a text a build read without loading it, under the stamp
    /// taken before the read, once that stamp is settled.
    pub(crate) fn keep_unloaded(&mut self, path: &Path, stamp: Option<Stamp>, text: &str) {
        if self.files.contains_key(path) {
            return;
        }
        match stamp.and_then(|stamp| stamp.settled(self.started())) {
            Some(stamp) => {
                self.unloaded.insert(
                    path.to_path_buf(),
                    Unloaded {
                        stamp,
                        text: text.into(),
                    },
                );
            }
            None => {
                self.unloaded.remove(path);
            }
        }
    }

    /// Remember the files `path`'s includes read, and what each held. The
    /// stamps are taken after the reads, so a write since the build began shows
    /// as unsettled.
    pub(crate) fn set_includes(&mut self, path: &Path, includes: Vec<(PathBuf, [u8; 32])>) {
        let started = self.started();
        if let Some(entry) = self.files.get_mut(path) {
            entry.include_stamps = (includes.iter())
                .map(|(path, _)| Stamp::of(path).and_then(|stamp| stamp.settled(started)))
                .collect();
            entry.includes = includes;
        }
    }

    /// The files `path`'s includes read, as the last build found them.
    pub(crate) fn includes(&self, path: &Path) -> &[(PathBuf, [u8; 32])] {
        self.files
            .get(path)
            .map_or(&[], |entry| entry.includes.as_slice())
    }

    /// The content hash of `path` as the last build read it.
    pub(crate) fn content_key(&self, path: &Path) -> Option<Key> {
        self.files.get(path).map(|entry| Key(entry.hash))
    }

    /// The hash and text of `path` as it holds them now, reading it only
    /// when its stamp says it may have changed.
    pub fn fresh(&self, path: &Path) -> Option<([u8; 32], Arc<str>)> {
        match self.probe(path) {
            Ok(Probe::Same(_)) => {
                let entry = self.files.get(path)?;
                Some((entry.hash, entry.text.clone()))
            }
            Ok(Probe::Changed { hash, text, .. }) => Some((hash, text)),
            Err(_) => None,
        }
    }

    /// The value kept under `key`, taken so the caller may hand it back
    /// with [`Resident::keep_found`].
    pub fn take_found<T: 'static>(&self, key: &str) -> Option<T> {
        let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        let (held, value) = found.take()?;
        if held != key {
            *found = Some((held, value));
            return None;
        }
        match value.downcast::<T>() {
            Ok(value) => {
                self.discovery_reused.store(true, Ordering::Relaxed);
                Some(*value)
            }
            Err(value) => {
                *found = Some((held, value));
                None
            }
        }
    }

    /// Keep `value` for the next build whose key is `key`.
    pub fn keep_found<T: Send + 'static>(&self, key: String, value: T) {
        *self.found.lock().unwrap_or_else(PoisonError::into_inner) = Some((key, Box::new(value)));
    }

    /// Whether this build's discovery was reused, for its stats.
    pub fn set_discovery_reused(&self, on: bool) {
        self.discovery_reused.store(on, Ordering::Relaxed);
    }

    /// Record what a build found for `path`.
    pub(crate) fn update(&mut self, path: &Path, probe: Probe, parsed: Option<Parsed>) {
        self.unloaded.remove(path);
        match probe {
            Probe::Same(stamp) => {
                if let Some(entry) = self.files.get_mut(path) {
                    entry.stamp = stamp;
                    if parsed.is_some() {
                        entry.parsed = parsed;
                        entry.expanded = None;
                    }
                }
            }
            Probe::Changed {
                text,
                lines,
                hash,
                stamp,
            } => {
                self.files.insert(
                    path.to_path_buf(),
                    CachedFile {
                        stamp,
                        hash,
                        text,
                        lines,
                        parsed,
                        expanded: None,
                        includes: Vec::new(),
                        include_stamps: Vec::new(),
                    },
                );
            }
        }
    }

    /// Take what the last build gave back once its graves are dropped,
    /// so the time between builds holds one AST per file, not two.
    pub fn settle(&mut self) {
        let given = (self.returned.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .is_some();
        if given {
            self.absorb();
        }
    }

    /// Keep the expanded ASTs the last build gave back, for files still as
    /// they were.
    pub(crate) fn absorb(&mut self) {
        self.flush_tail();
        let returned = self
            .returned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let pending = std::mem::take(&mut self.pending);
        let Some(mut files) = returned else {
            return;
        };
        let mut files_shed = Vec::new();
        for pending in pending {
            let Some((_, file)) = files.get_mut(pending.index) else {
                continue;
            };
            if let Some(entry) = self.files.get_mut(&pending.path) {
                entry.expanded = Some(Expanded {
                    id: pending.id,
                    config: pending.config,
                    file: std::mem::take(file),
                    cfg: pending.cfg,
                    expand: pending.expand,
                });
                // One AST per file; the raw one is remade when needed.
                let keep = |parsed: &&mut Parsed| !parsed.imports && !self.strict;
                if let Some(parsed) = entry.parsed.as_mut().filter(keep) {
                    files_shed.push(std::mem::take(&mut parsed.file));
                    parsed.shed = true;
                }
            }
        }
        self.bury(files);
        self.bury(files_shed);
    }

    /// The front end the last build handed back, when it got as far as
    /// resolving.
    pub(crate) fn take_front(&mut self) -> Option<Front> {
        let handed =
            std::mem::take(&mut *self.handed.lock().unwrap_or_else(PoisonError::into_inner));
        match handed {
            Handed {
                meta: Some(meta),
                package: Some(package),
                ctxt,
            } => Some(Front {
                meta,
                package,
                ctxt,
            }),
            handed => {
                self.bury(handed.package);
                self.bury(handed.ctxt);
                None
            }
        }
    }

    /// The manifest this process holds for `path`, when the file is still
    /// the one it read or wrote.
    pub(crate) fn take_manifest(&mut self, path: &Path) -> Option<(Stamp, Manifest)> {
        let (held, stamp, _) = self.manifest.as_ref()?;
        if held != path || Stamp::of(path) != Some(*stamp) {
            self.manifest = None;
            return None;
        }
        self.manifest
            .take()
            .map(|(_, stamp, manifest)| (stamp, manifest))
    }
}
