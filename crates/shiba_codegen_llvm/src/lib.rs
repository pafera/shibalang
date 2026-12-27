//! SIR to LLVM IR, behind the off-by-default `llvm` feature.
//!
//! This is the second release backend SPEC §12.2 promises (`backend =
//! "llvm"`, `lto = "thin"`). It is a *cargo* feature rather than a runtime
//! one because `inkwell` needs `llvm-config` to build at all: with the
//! feature off, this crate is an empty shell and the workspace still builds on
//! a machine with no LLVM.
//!
//! The ABI here is deliberately the same as `shiba_codegen`'s: an aggregate
//! return becomes a leading pointer argument, an aggregate argument is a
//! pointer the callee copies, and a `ScalarPair` travels in two registers. Two
//! backends that disagreed about a signature could not link against the same
//! runtime, and the differential test compares their *output*, which
//! presupposes they agree on the calling convention.

/// A stderr line erases the progress line first, and it is redrawn after.
#[cfg(feature = "llvm")] // without the backend `emit.rs` is not compiled and nothing calls it
macro_rules! eprintln {
    ($($arg:tt)*) => {
        shiba_diag::progress::eprint_line(&format!($($arg)*))
    };
}

pub mod abi;
#[cfg(feature = "llvm")]
pub mod attributes;
#[cfg(all(windows, feature = "llvm"))]
mod exit;
#[cfg(feature = "llvm")]
mod glue;
#[cfg(feature = "llvm")]
pub mod lower;
#[cfg(feature = "llvm")]
mod shim;

use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_mono::Instance;
use shiba_span::Span;
use shiba_typeck::GlobalCtxt;

/// The LLVM this build links, when it has the `llvm` feature.
#[must_use]
pub fn version() -> Option<(u32, u32, u32)> {
    #[cfg(feature = "llvm")]
    {
        #[cfg(windows)]
        exit::keep();
        Some(inkwell::support::get_llvm_version())
    }
    #[cfg(not(feature = "llvm"))]
    {
        None
    }
}

/// What a [`Gate`] asks: given a key, whether the build goes on.
type Ask = dyn Fn(&[u8; 32]) -> bool + Send + Sync;

/// A test harness's say in whether a fresh build goes past the point
/// where its backend input is known: asked with that input's key, a `false`
/// stops the build there, and [`Gate::shut`] says so.
#[derive(Clone)]
pub struct Gate {
    go: std::sync::Arc<Ask>,
    /// What the key holds besides the module (the driver's part).
    pub salt: Vec<u8>,
    /// Names the key reads as others of the same length: a line base's
    /// symbol carries the compiler's identity.
    pub rename: rustc_hash::FxHashMap<Vec<u8>, Vec<u8>>,
    shut: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Gate {
    #[must_use]
    pub fn new(go: impl Fn(&[u8; 32]) -> bool + Send + Sync + 'static) -> Gate {
        Gate {
            go: std::sync::Arc::new(go),
            salt: Vec::new(),
            rename: rustc_hash::FxHashMap::default(),
            shut: std::sync::Arc::default(),
        }
    }

    /// Whether the build goes on past `key`.
    #[must_use]
    pub fn ask(&self, key: &[u8; 32]) -> bool {
        let go = (self.go)(key);
        if !go {
            self.shut.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        go
    }

    /// `bytes` with every `{line}` name in [`Gate::rename`] renamed.
    #[must_use]
    pub fn scrub<'a>(&self, bytes: &'a [u8]) -> std::borrow::Cow<'a, [u8]> {
        const MARK: &[u8] = b"{line}";
        let Some(width) = self.rename.keys().next().map(Vec::len) else {
            return bytes.into();
        };
        let mut out = std::borrow::Cow::Borrowed(bytes);
        let mut at = 0;
        while let Some(found) = bytes[at..].windows(MARK.len()).position(|w| w == MARK) {
            let start = at + found + MARK.len();
            let Some(name) = bytes.get(start..start + width) else {
                break;
            };
            if let Some(to) = self.rename.get(name) {
                out.to_mut()[start..start + width].copy_from_slice(to);
            }
            at = start;
        }
        out
    }

    /// Whether an [`Gate::ask`] stopped the build.
    #[must_use]
    pub fn shut(&self) -> bool {
        self.shut.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl std::fmt::Debug for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Gate(shut: {})", self.shut())
    }
}

/// Whether this build can emit LLVM IR at all.
#[must_use]
pub fn available() -> bool {
    cfg!(feature = "llvm")
}

/// What the backend needs to know about the package it is emitting.
#[derive(Debug, Clone)]
pub struct Options {
    /// The name the module is emitted under.
    pub package: String,
    /// The target to emit for.
    pub target: target_lexicon::Triple,
    /// Whether this package is the program, whose `main` is the entry point.
    pub is_program: bool,
    /// Set if the objects make a static library: whether a panic of the main thread unwinds.
    /// Those that export name the runtime's panic flags, which its archive defines.
    pub static_library: Option<bool>,
    /// Whether to optimize (the release profile).
    pub optimize: bool,
    /// Whether to run the LTO pass over the module (`lto = "thin"`/`"fat"`).
    pub lto: bool,
    /// The sources, which a panic's location is read from.
    pub sources: shiba_span::SourceMap,
    /// Closures whose bodies leave their environment to the caller, so a
    /// `dyn FnOnce` call drops it after the body returns.
    pub kept_closures: rustc_hash::FxHashSet<shiba_hir::DefId>,
    /// The statics a library exports, defined whether or not a body names them.
    pub kept_statics: Vec<shiba_hir::DefId>,
    /// The symbols of those that point at code: foreign code may call it, as an
    /// exported function.
    pub calling_statics: Vec<String>,
    /// Whether `+ - *` panic on overflow (the default); see
    /// `shiba_codegen::Options::overflow_checks`.
    pub overflow_checks: bool,
    /// `native` (host only) or an LLVM CPU name; `None` keeps the default.
    pub target_cpu: Option<String>,
    /// What a panic may unwind out of, when the driver computed it
    /// (an incremental build keys callers by it); else codegen does.
    pub unwinds: Option<std::sync::Arc<shiba_mono::Unwinds>>,
    /// `lto = "fat"`: one module whatever its size.
    pub whole: bool,
    /// Where a partition's object is kept between builds.
    pub cache: Option<Cache>,
    /// How many threads build partitions; 0 is one per core.
    pub threads: usize,
    /// The partition byte budget in percent of the whole module's bitcode; 0 is 100.
    pub budget_percent: u32,
    /// Asked before a fresh module is optimized.
    pub gate: Option<Gate>,
}

/// Partition objects of earlier builds, named by what they were built from.
#[derive(Debug, Clone)]
pub struct Cache {
    pub dir: std::path::PathBuf,
    /// What an object depends on besides its partition: the compiler and
    /// the profile.
    pub salt: Vec<u8>,
    /// Each instance's key, in `instances` order, and what every
    /// instance depends on besides; with them an edit emits only the
    /// partitions it changes.
    pub instances: Option<(Vec<[u8; 32]>, [u8; 32])>,
    /// Every static the instances name: a partial module defines the ones
    /// its partitions own.
    pub statics: Vec<shiba_hir::DefId>,
    /// Every instance the build reaches, by symbol, with its key, when
    /// [`codegen_sparse`] is given only the ones an edit's partitions need.
    pub sparse: Option<Vec<(String, [u8; 32])>>,
    /// The shared object store, when `SHIBA_SHARED_CACHE` is on and
    /// `salt` is the portable key: a partition object another checkout built
    /// is taken from here instead of being built again.
    pub shared: Option<std::path::PathBuf>,
}

/// The instances an edit's partitions need.
#[derive(Debug, Clone, Default)]
pub struct Needed {
    /// By symbol; a name that is no instance's is left as it is.
    pub symbols: Vec<String>,
    /// The entry point wraps `main`, which is then needed too.
    pub entry: bool,
    /// No instance key and not the world changed: the last build's
    /// objects, by cache name, in link order; nothing is emitted.
    pub reuse: Option<Vec<String>>,
}

/// Which instances the partitions an edit rebuilds need, given the
/// changed ones (`instances`, keyed in the cache) and every instance's key
/// (the cache's `sparse`); `None` when the edit must be emitted whole.
#[must_use]
pub fn needed(ctxt: &GlobalCtxt<'_>, instances: &[Instance], options: &Options) -> Option<Needed> {
    #[cfg(feature = "llvm")]
    {
        emit::needed(ctxt, instances, options)
    }
    #[cfg(not(feature = "llvm"))]
    {
        let _ = (ctxt, instances, options);
        None
    }
}

/// Whether the last build left what [`codegen_sparse`] starts from.
#[must_use]
pub fn resumable(options: &Options) -> bool {
    #[cfg(feature = "llvm")]
    {
        emit::resumable(options)
    }
    #[cfg(not(feature = "llvm"))]
    {
        let _ = options;
        false
    }
}

/// [`codegen_package`] from the instances [`needed`] named; `None`
/// when the edit needs every instance after all.
#[must_use]
pub fn codegen_sparse(
    ctxt: &GlobalCtxt<'_>,
    instances: &[Instance],
    options: &Options,
) -> Option<Vec<ObjectFile>> {
    #[cfg(feature = "llvm")]
    {
        emit::sparse(ctxt, instances, options)
    }
    #[cfg(not(feature = "llvm"))]
    {
        let _ = (ctxt, instances, options);
        None
    }
}

/// The locations unit, defining each line base symbol as its line;
/// `None` without the `llvm` feature.
#[must_use]
pub fn line_object(options: &Options, bases: &[(String, u32)]) -> Option<Result<Vec<u8>, String>> {
    #[cfg(feature = "llvm")]
    {
        Some(emit::line_object(options, bases))
    }
    #[cfg(not(feature = "llvm"))]
    {
        let _ = (options, bases);
        None
    }
}

/// One object file, ready to be linked.
#[derive(Debug, Clone)]
pub struct ObjectFile {
    /// The name of the package the object holds.
    pub name: String,
    /// The bytes to write.
    pub bytes: Vec<u8>,
    /// Whether an earlier build made them.
    pub reused: bool,
    /// Its cache name, a key of what it holds.
    pub file: Option<String>,
}

/// Emit every instance of a package into one object file per partition.
///
/// With the `llvm` feature off this reports `E1009` naming the feature, so a
/// manifest asking for `backend = "llvm"` gets an explanation rather than a
/// silent fallback to the other backend.
pub fn codegen_package(
    ctxt: &GlobalCtxt<'_>,
    instances: &[Instance],
    options: &Options,
) -> (Vec<ObjectFile>, ErrorSink) {
    let mut sink = ErrorSink::new();
    #[cfg(not(feature = "llvm"))]
    {
        let _ = (ctxt, instances);
        let message = if options.target.architecture == target_lexicon::Architecture::Wasm32 {
            "wasm32 is emitted through LLVM; rebuild shibac with --features llvm"
        } else {
            "this `shibac` was built without the `llvm` feature, so `backend = \"llvm\"` \
             cannot be honoured; rebuild with `--features shiba_codegen_llvm/llvm`"
        };
        sink.emit(Diagnostic::error(codes::E1009, Span::dummy(), message));
        (Vec::new(), sink)
    }
    #[cfg(feature = "llvm")]
    {
        match emit::package(ctxt, instances, options) {
            Ok(objects) => (objects, sink),
            Err(message) => {
                sink.emit(Diagnostic::error(codes::E1009, Span::dummy(), message));
                (Vec::new(), sink)
            }
        }
    }
}

#[cfg(feature = "llvm")]
mod emit;
