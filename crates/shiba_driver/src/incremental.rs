//! Incremental build keys and the cache manifest (docs/architecture.md, Incremental builds).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use std::hash::Hasher;

use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use serde::{Deserialize, Serialize};
use shiba_ast as ast;
use shiba_ast::visit::Visitor;
use shiba_ast::Symbol;
use shiba_diag::{Confidence, Diagnostic, Fix, FixKind, Severity};
use shiba_hir::{DefId, DefKind, Package};
use shiba_span::{FileId, SourceMap, Span};
use shiba_typeck::{GlobalCtxt, Read};
use shiba_types::TyKind;
use siphasher::sip128::{Hasher128, SipHasher13};

use crate::resident::{changed_since, Stamp};
use crate::Options;

/// Bumped whenever a key's inputs or the manifest's shape change.
///
/// 9: the key hash is SipHash-1-3, not SHA-256, so no key of a format
/// 8 cache is the same key.
///
/// 10: a key covers what the names it reads resolve to.
///
/// 11: a body beside a large length counts as clean, and the manifest has the length.
///
/// 12: an instance's key covers the types that the closures it names take and return.
///
/// 13: it covers every type in the instance's code, with its layout.
///
/// 14: no part of a key is a sum, so a swap of two items' contents changes it.
///
/// 15: a body's key covers what its code names and its text does not, and the impls that decided a
/// type for it.
///
/// 16: an instance has one lifetime, so the names of many changed.
///
/// 17: an item does not answer to the names of its fields.
///
/// 18: how large the types of the clean bodies may be, without an error's part.
///
/// 19: the user's files are in the keys of what they hold, not in every one.
///
/// 20: no impl hangs on a type that a `cfg` may remove.
///
/// 21: most inline modules are in the keys of what they hold too.
pub const CACHE_FORMAT: u32 = 21;

/// A 256-bit key digest, written as hex in the manifest.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Key(pub [u8; 32]);

/// The incremental hash: 256 bits from two SipHash-1-3 streams with different
/// keys, so [`Key`] stays the 32 bytes the manifest, the object store and the
/// LLVM partition keys were built around.
///
/// Every body is hashed in both `check` passes, and SHA-256 took 12% of an
/// edit run. Nothing here needs a cryptographic hash: the keys
/// never leave the process, an attacker cannot choose what is hashed, and a
/// collision costs a body wrongly taken as unchanged — the same thing a
/// 128-bit hash risks, and far below the rate of the file stamps' own two
/// second racy window. SipHash-1-3 is what `HashMap` uses.
#[derive(Clone)]
pub(crate) struct KeyHash {
    first: SipHasher13,
    second: SipHasher13,
}

impl KeyHash {
    /// The keys the two streams start from: `(0, 0)`, as `SipHasher13::new`,
    /// and a second pair, so the two halves cannot agree by construction.
    const SECOND: (u64, u64) = (0x9e37_79b9_7f4a_7c15, 0xc2b2_ae3d_27d4_eb4f);

    pub(crate) fn new() -> KeyHash {
        KeyHash {
            first: SipHasher13::new(),
            second: SipHasher13::new_with_keys(Self::SECOND.0, Self::SECOND.1),
        }
    }

    pub(crate) fn update(&mut self, bytes: impl AsRef<[u8]>) {
        let bytes = bytes.as_ref();
        self.first.write(bytes);
        self.second.write(bytes);
    }

    pub(crate) fn finish(&self) -> Key {
        let mut key = [0; 32];
        let first: u128 = self.first.finish128().into();
        let second: u128 = self.second.finish128().into();
        key[..16].copy_from_slice(&first.to_le_bytes());
        key[16..].copy_from_slice(&second.to_le_bytes());
        Key(key)
    }
}

// Hex in JSON, the 32 bytes in a binary file.
impl Serialize for Key {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            String::from(*self).serialize(serializer)
        } else {
            self.0.serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Key, D::Error> {
        if deserializer.is_human_readable() {
            let text = String::deserialize(deserializer)?;
            Key::try_from(text).map_err(serde::de::Error::custom)
        } else {
            <[u8; 32]>::deserialize(deserializer).map(Key)
        }
    }
}

impl From<Key> for String {
    fn from(key: Key) -> String {
        shiba_span::hex(&key.0)
    }
}

impl TryFrom<String> for Key {
    type Error = String;

    fn try_from(text: String) -> Result<Key, String> {
        let bytes = text.as_bytes();
        if bytes.len() != 64 {
            return Err(format!("a key is 64 hex digits, not {}", bytes.len()));
        }
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            b'A'..=b'F' => Ok(byte - b'A' + 10),
            _ => Err(format!("`{}` is not a hex digit", char::from(byte))),
        };
        let mut key = [0; 32];
        for (out, pair) in key.iter_mut().zip(bytes.chunks(2)) {
            *out = digit(pair[0])? << 4 | digit(pair[1])?;
        }
        Ok(Key(key))
    }
}

/// Feeds one length-prefixed field, so adjacent fields cannot run together.
pub(crate) fn field(hasher: &mut KeyHash, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn finish(hasher: KeyHash) -> Key {
    hasher.finish()
}
/// What every key depends on: the compiler, the target, the profile, the
/// backend, the `cfg` answers, the root and the set of `std`'s files. Not the user's:
/// what one of them holds has its place in its own keys ([`Deps::new`]).
pub struct GlobalKey<'a> {
    pub options: &'a Options,
    pub llvm: bool,
    pub files: Vec<&'a Path>,
}

/// Open this process's binary now, so that its keys stay its own. A process that
/// outlives an upgrade calls this first, or they could be the new binary's.
pub fn know_compiler() {
    crate::store::hold_binary();
    compiler(&mut KeyHash::new());
}

/// The cache format and the compiler itself: a rebuilt `shibac` misses
/// every entry.
pub(crate) fn compiler(hasher: &mut KeyHash) {
    field(hasher, &CACHE_FORMAT.to_le_bytes());
    // The first answer is kept: a binary put in this one's place is not it.
    static STAMP: OnceLock<(String, u64, u128)> = OnceLock::new();
    let (path, len, time) = STAMP.get_or_init(|| {
        // Canonical: a symlink to the same binary is the same compiler.
        let exe = std::env::current_exe()
            .ok()
            .map(|exe| exe.canonicalize().unwrap_or(exe));
        let meta = crate::store::binary_meta();
        let stamp = meta.and_then(|meta| Some((meta.len(), meta.modified().ok()?)));
        // A compiler that cannot be identified matches no earlier build.
        let (len, time) = stamp.unwrap_or_else(|| (0, SystemTime::now()));
        (format!("{exe:?}"), len, mtime_nanos(time))
    });
    field(hasher, path.as_bytes());
    field(hasher, &len.to_le_bytes());
    field(hasher, &time.to_le_bytes());
}

/// The bindings of one `import c`, kept while the compiler, the header's
/// path, the include directories and every file clang read are the same:
/// loading libclang and parsing took 20 ms a build on a large package.
#[derive(Debug, Serialize, Deserialize)]
pub struct Bindings {
    /// The compiler, the header's path and the include directories.
    pub key: Key,
    /// Each file clang read, with its content hash.
    pub inputs: Vec<(PathBuf, Key)>,
    pub source: String,
    /// The names of the declarations left out.
    pub skipped: Vec<String>,
}

impl Bindings {
    #[must_use]
    pub fn key(header: &Path, includes: &[PathBuf], target: &[String]) -> Key {
        let mut hasher = KeyHash::new();
        compiler(&mut hasher);
        field(&mut hasher, header.as_os_str().as_encoded_bytes());
        field(&mut hasher, target.join("\0").as_bytes());
        for dir in includes {
            field(&mut hasher, dir.as_os_str().as_encoded_bytes());
        }
        finish(hasher)
    }

    /// The record at `path`, when it is `key`'s and every input still
    /// holds the bytes it held. A file that would now be found earlier on
    /// the include path is not seen, as with a C object's depfile.
    #[must_use]
    pub fn load(path: &Path, key: Key, hash: &dyn Fn(&Path) -> Option<Key>) -> Option<Bindings> {
        let kept: Bindings = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        let same = kept.key == key
            && !kept.inputs.is_empty()
            && (kept.inputs.iter()).all(|(input, held)| hash(input) == Some(*held));
        same.then_some(kept)
    }

    /// Keeps the bindings clang made from `inputs` since `started`, or nothing when
    /// one of them cannot be read back or may have changed under it.
    pub fn store(
        path: &Path,
        key: Key,
        inputs: &[PathBuf],
        started: SystemTime,
        source: &str,
        skipped: Vec<String>,
    ) {
        let inputs: Option<Vec<(PathBuf, Key)>> = inputs
            .iter()
            .map(|input| Some((input.clone(), content_key(&fs::read(input).ok()?))))
            .collect();
        // Asked after the hashes were made.
        let same = |inputs: &Vec<(PathBuf, Key)>| {
            !(inputs.iter()).any(|(input, _)| changed_since(input, started))
        };
        let Some(inputs) = inputs.filter(same) else {
            let _ = fs::remove_file(path);
            return;
        };
        let record = Bindings {
            key,
            inputs,
            source: source.to_string(),
            skipped,
        };
        if let Ok(text) = serde_json::to_vec(&record) {
            let _ = replace(path, &text);
        }
    }
}

impl GlobalKey<'_> {
    #[must_use]
    pub fn key(&self) -> Key {
        let mut hasher = KeyHash::new();
        compiler(&mut hasher);
        let options = self.options;
        field(&mut hasher, options.target.to_string().as_bytes());
        field(&mut hasher, format!("{:?}", options.profile).as_bytes());
        field(
            &mut hasher,
            format!("{:?}", options.profile_spec).as_bytes(),
        );
        field(&mut hasher, &[u8::from(self.llvm)]);
        field(&mut hasher, format!("{:?}", options.config).as_bytes());
        // The codegen units' names, which the graph and the manifest
        // hold, are the module paths cut to this depth.
        field(&mut hasher, &(crate::cgu_group() as u64).to_le_bytes());
        // std's units are one component deeper.
        field(&mut hasher, b"std+1");
        field(&mut hasher, options.root.as_os_str().as_encoded_bytes());
        field(&mut hasher, format!("{:?}", options.std_path).as_bytes());
        let mut files = self.files.clone();
        files.sort();
        for path in files {
            field(&mut hasher, path.as_os_str().as_encoded_bytes());
        }
        if options.static_library() {
            field(&mut hasher, b"static library");
        }
        finish(hasher)
    }
}

/// [`GlobalKey`] for the shared object store: the compiler's bytes,
/// not its path, and the files by their portable paths, so a copy of the
/// tree elsewhere has the same key.
#[must_use]
pub fn shared_global(options: &Options, llvm: bool, mut files: Vec<PathBuf>) -> Key {
    let mut hasher = KeyHash::new();
    field(&mut hasher, &CACHE_FORMAT.to_le_bytes());
    // Without a compiler key the store is off.
    let compiler = crate::store::compiler().map(|key| key.0);
    field(&mut hasher, compiler.as_ref().map_or(&[], |key| &key[..]));
    field(&mut hasher, options.target.to_string().as_bytes());
    field(&mut hasher, format!("{:?}", options.profile).as_bytes());
    field(
        &mut hasher,
        format!("{:?}", options.profile_spec).as_bytes(),
    );
    field(&mut hasher, &[u8::from(llvm)]);
    field(&mut hasher, format!("{:?}", options.config).as_bytes());
    field(&mut hasher, &(crate::cgu_group() as u64).to_le_bytes());
    field(&mut hasher, b"std+1");
    files.sort();
    for path in files {
        field(&mut hasher, path.as_os_str().as_encoded_bytes());
    }
    if options.static_library() {
        field(&mut hasher, b"static library");
    }
    finish(hasher)
}

/// Collects every `FnDecl.body` span but a `const fn`'s, which constants
/// evaluate, and an `-> impl Trait` fn's, whose `Send`/`Sync` its callers
/// read, and one that declares types; nothing below a body or a type is visited.
struct BodySpans(Vec<(usize, usize)>);

/// Whether `ty` holds an `impl Trait`.
fn has_impl(ty: &ast::Type) -> bool {
    match &ty.kind {
        ast::TypeKind::Impl(_) => true,
        ast::TypeKind::Path(_, args) | ast::TypeKind::Tuple(args) => args.iter().any(has_impl),
        ast::TypeKind::Ref(_, _, inner)
        | ast::TypeKind::Ptr(_, inner)
        | ast::TypeKind::Array(inner, _)
        | ast::TypeKind::ArrayInfer(inner)
        | ast::TypeKind::Slice(inner) => has_impl(inner),
        _ => false,
    }
}

impl<'ast> Visitor<'ast> for BodySpans {
    fn walk_fn(&mut self, decl: &'ast ast::FnDecl) {
        let kept = decl.is_const
            || decl.ret.as_ref().is_some_and(has_impl)
            || (decl.body.as_ref()).is_some_and(shiba_resolve::body_declares_types);
        if let Some(body) = decl.body.as_ref().filter(|_| !kept) {
            self.0.push((body.span.lo as usize, body.span.hi as usize));
        }
    }

    fn walk_expr(&mut self, _expr: &'ast ast::Expr) {}

    fn walk_type(&mut self, _ty: &'ast ast::Type) {}
}

/// Collects the text that no new module can change for others, in the bodies that [`BodySpans`]
/// keeps for the types in them. That is a body without the items in it: its own key has what its
/// paths come to. In those items it is their bodies again, and the names of parameters and fields.
struct Inner<'a> {
    bytes: &'a [u8],
    parts: Vec<(usize, usize)>,
    /// The items in the body it walks, by their spans.
    items: Option<Vec<(usize, usize)>>,
    /// Whether it is in an item of a body.
    nested: bool,
}

impl Inner<'_> {
    fn name(&mut self, name: &ast::Ident) {
        if self.nested && is_written(name, self.bytes) {
            self.parts
                .push((name.span.lo as usize, name.span.hi as usize));
        }
    }
}

impl<'ast> Visitor<'ast> for Inner<'_> {
    fn walk_item(&mut self, item: &'ast ast::Item) {
        let nested = self.nested;
        if let Some(items) = &mut self.items {
            items.push((item.span.lo as usize, item.span.hi as usize));
            self.nested = true;
        }
        let items = self.items.take();
        shiba_ast::visit::walk::item(self, item);
        self.items = items;
        self.nested = nested;
    }

    fn walk_fn(&mut self, decl: &'ast ast::FnDecl) {
        for param in &decl.params {
            if let ast::Param::Named(param) = param {
                self.name(&param.name);
            }
        }
        let Some(body) = &decl.body else { return };
        self.items = Some(Vec::new());
        self.walk_block(body);
        let mut items = self.items.take().unwrap_or_default();
        // Others read these: a constant's value, or whether a hidden type is `Send`.
        if decl.is_const || decl.ret.as_ref().is_some_and(has_impl) {
            return;
        }
        items.sort_unstable();
        let (lo, hi) = (body.span.lo as usize, body.span.hi as usize);
        self.parts.extend(kept(lo, hi, &items));
    }

    fn walk_field(&mut self, field: &'ast ast::Field) {
        self.name(&field.name);
    }
}

/// The hash of `text` with every function body cut out: top-level functions,
/// impl members and trait default methods.
#[must_use]
pub fn interface_hash(text: &str, file: &ast::File) -> [u8; 32] {
    let mut spans = BodySpans(Vec::new());
    spans.walk_file(file);
    spans.0.sort_unstable();
    let bytes = text.as_bytes();
    let mut hasher = KeyHash::new();
    let mut at = 0;
    for (lo, hi) in spans.0 {
        let (lo, hi) = (lo.clamp(at, bytes.len()), hi.min(bytes.len()));
        hasher.update(&bytes[at..lo]);
        // Not UTF-8, so no source text spells a cut.
        hasher.update([0xff]);
        at = at.max(hi);
    }
    hasher.update(&bytes[at..]);
    hasher.finish().0
}

/// Whether two texts are the same with their function bodies cut out, each
/// cut at the bodies of its parse: only bodies changed.
#[must_use]
pub fn same_but_bodies(old: &str, old_file: &ast::File, new: &str, new_file: &ast::File) -> bool {
    let cuts = |file: &ast::File| {
        let mut spans = BodySpans(Vec::new());
        spans.walk_file(file);
        spans.0.sort_unstable();
        spans.0
    };
    // The text between bodies, in order, ending with the tail.
    fn segments(text: &str, spans: Vec<(usize, usize)>) -> Vec<&[u8]> {
        let bytes = text.as_bytes();
        let mut at = 0;
        let mut out = Vec::with_capacity(spans.len() + 1);
        for (lo, hi) in spans {
            let (lo, hi) = (lo.clamp(at, bytes.len()), hi.min(bytes.len()));
            out.push(&bytes[at..lo]);
            at = at.max(hi);
        }
        out.push(&bytes[at..]);
        out
    }
    segments(old, cuts(old_file)) == segments(new, cuts(new_file))
}

/// One file's interface is the last build's, whole: what
/// [`Deps::cached`] compares.
pub(crate) fn same_interface(old: &Arc<FileInterface>, new: &Arc<FileInterface>) -> bool {
    #[cfg(test)]
    if WRONG_KEY.get() {
        return old.items.len() == new.items.len();
    }
    Arc::ptr_eq(old, new) || old.same_graph(new)
}

#[cfg(test)]
thread_local! {
    /// For a negative test: interfaces compared by length only.
    pub(crate) static WRONG_KEY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The `FxHash` of a name's text: how the dependency graph names an item.
/// Two names that collide only add a dependency.
fn name_hash(bytes: &[u8]) -> u64 {
    let mut hasher = FxHasher::default();
    hasher.write(bytes);
    hasher.finish()
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Calls `each(start, name)` for every identifier in `bytes[lo..hi]`, split
/// as the lexer splits them (ASCII words not starting with a digit), in
/// comments and strings too, and for the `W` of `{:0W$}`, with whether it is a path's tail (after a `::`).
/// Returns whether any word may be one: the text has a `use`, or a comment
/// after a `::`.
fn words(bytes: &[u8], lo: usize, hi: usize, mut each: impl FnMut(usize, u64, bool)) -> bool {
    let hi = hi.min(bytes.len());
    let skip = |mut at: usize| {
        while at < hi && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        &bytes[at..hi]
    };
    let comment = |rest: &[u8]| rest.starts_with(b"//") || rest.starts_with(b"/*");
    let mut wide = false;
    let mut at = lo;
    while at < hi {
        if !is_word(bytes[at]) {
            if bytes[at..hi].starts_with(b"::") {
                at += 1;
                wide |= comment(skip(at + 1));
            }
            at += 1;
            continue;
        }
        let mut start = at;
        while at < hi && is_word(bytes[at]) {
            at += 1;
        }
        if bytes[start].is_ascii_digit() {
            if at == hi || bytes[at] != b'$' {
                continue;
            }
            while start < at && bytes[start].is_ascii_digit() {
                start += 1;
            }
            if start == at {
                continue;
            }
        }
        let word = &bytes[start..at];
        wide |= word == b"use";
        let before = bytes[lo..start].trim_ascii_end();
        let tail = before.ends_with(b"::") || before.ends_with(b"*/");
        each(start, name_hash(word), tail);
    }
    wide
}

/// What a `use` binds a name to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Binding {
    /// The name, and each definition's path with that of the module that binds it, sorted.
    paths: Vec<Key>,
    /// The key of `paths`.
    key: Key,
    /// The names of those it renames, whose items a user of the name reads.
    renamed: Vec<u64>,
    /// Whether a path may start here: a `use` names it, in the type namespace.
    head: bool,
}

type Bound = FxHashMap<u64, Binding>;

/// What the `use`s of the user modules bind, so that a key changes
/// when a name it reads resolves to something else, whichever file says so.
#[derive(Debug, Default)]
pub struct Scopes {
    /// A module's index and those of the modules around it, innermost first.
    chains: FxHashMap<DefId, Vec<u32>>,
    /// The modules a file holds: its own and the inline ones.
    held: FxHashMap<FileId, Vec<DefId>>,
    /// Those without the inline ones: its own, and those of its blocks.
    outer: FxHashMap<FileId, Vec<DefId>>,
    modules: Vec<Bound>,
    /// The hash of each module's path.
    paths: Vec<Key>,
    /// What a path through any module may name.
    exported: Bound,
    /// The hash of the path of the module each file is.
    homes: FxHashMap<FileId, Key>,
    /// The path that a panic in each file prints, where a copy of the tree elsewhere prints
    /// another: outside the package's folder.
    printed: FxHashMap<FileId, String>,
    /// Whether `std` may be another than the real one in some module: what a `derive` or `?` names
    /// there is in no text.
    other_std: bool,
    /// Per name, the hash of the paths of the modules called so.
    called: FxHashMap<u64, Key>,
    /// The dependencies that each package lists, and the names it has for them.
    listed: Key,
}

impl Scopes {
    /// The scopes of `package`, whose user `files` of `sources` are these modules.
    #[must_use]
    pub fn new(
        package: &Package,
        bound: &[shiba_resolve::Bound],
        sources: &SourceMap,
        files: impl IntoIterator<Item = (FileId, DefId)>,
    ) -> Scopes {
        let mut scopes = Scopes::default();
        let mut index: FxHashMap<DefId, u32> = FxHashMap::default();
        let mut own: FxHashMap<DefId, Vec<FileId>> = FxHashMap::default();
        for (file, module) in files {
            own.entry(module).or_default().push(file);
            if sources.portable(file).starts_with("..") {
                scopes.printed.insert(file, sources.panic_path(file));
            }
        }
        for (&module, files) in &own {
            // Not a file that has only the path of another one's module, or of an inline one. The
            // module of a file without items or comments has no span: it is the file's if no other
            // file has it.
            let span = package.def(module).span;
            let one = files.len() == 1 && span == Span::DUMMY;
            for &file in files.iter().filter(|&&file| one || span.file == file) {
                let home = finish(site_names(package, module));
                scopes.homes.insert(file, home);
            }
        }
        let listed = package.sees.iter().map(|(&home, sees)| {
            let deps = sees.deps.iter().map(|&(name, dep)| {
                let mut hasher = site_names(package, dep);
                field(&mut hasher, name.as_str().as_bytes());
                finish(hasher)
            });
            chain_key([
                finish(site_names(package, home)),
                sorted_key(deps.collect()),
            ])
        });
        scopes.listed = sorted_key(listed.collect());
        let mut found: Vec<DefId> = bound.iter().map(|bound| bound.module).collect();
        // Every module of a file: an inline one may bind nothing itself.
        let mut inner: Vec<DefId> = own.keys().copied().collect();
        while let Some(module) = inner.pop() {
            found.push(module);
            let children = package.children(module).iter().copied();
            inner.extend(children.filter(|&id| package.def(id).kind == DefKind::Mod));
        }
        found.sort_unstable_by_key(|module| module.index);
        found.dedup();
        let mut called: FxHashMap<u64, Vec<Key>> = FxHashMap::default();
        for &module in &found {
            let name = name_hash(package.def(module).name.as_str().as_bytes());
            let path = finish(site_names(package, module));
            called.entry(name).or_default().push(path);
        }
        let is_user = |def: DefId| {
            let file = package.def(def).span.file;
            own.contains_key(&def) || own.values().flatten().any(|&other| other == file)
        };
        let of_std = |&&module: &&DefId| package.def(module).name.as_str() == "std";
        scopes.other_std = found.iter().filter(of_std).any(|&module| is_user(module));
        let called = called.into_iter();
        scopes.called = called.map(|(name, at)| (name, sorted_key(at))).collect();
        for &module in &found {
            let mut chain = Vec::new();
            let mut file = None;
            let mut inline = false;
            let mut at = Some(module);
            while let Some(id) = at {
                let next = index.len() as u32;
                chain.push(*index.entry(id).or_insert_with(|| {
                    scopes.modules.push(Bound::default());
                    scopes.paths.push(finish(site_names(package, id)));
                    next
                }));
                if file.is_none() {
                    file = own.get(&id);
                    // Of the last one before the file's own.
                    if file.is_none() {
                        inline = !package.def(id).is_block();
                    }
                }
                at = package.def(id).parent;
            }
            for &file in file.into_iter().flatten() {
                scopes.held.entry(file).or_default().push(module);
                if !inline {
                    scopes.outer.entry(file).or_default().push(module);
                }
            }
            scopes.chains.insert(module, chain);
        }
        let mut targets: FxHashMap<DefId, Key> = FxHashMap::default();
        for bound in bound {
            let target = package.def(bound.target);
            let path = *targets.entry(bound.target).or_insert_with(|| {
                let mut hasher = site_names(package, bound.target);
                field(&mut hasher, target.kind.describe().as_bytes());
                finish(hasher)
            });
            let name = name_hash(bound.name.as_str().as_bytes());
            let real = name_hash(target.name.as_str().as_bytes());
            if bound.name.as_str() == "std" {
                scopes.other_std |= real != name || is_user(bound.target);
            }
            // A trait in scope also gives its items' names.
            let items = match target.kind {
                DefKind::Trait => package.children(bound.target),
                _ => &[],
            };
            let item = |&item| name_hash(package.def(item).name.as_str().as_bytes());
            let names = std::iter::once((name, (name != real).then_some(real), bound.type_ns))
                .chain(items.iter().map(|id| (item(id), None, false)));
            let module = index[&bound.module] as usize;
            for (name, renamed, head) in names {
                let mut hasher = KeyHash::new();
                hasher.update(name.to_le_bytes());
                hasher.update(scopes.paths[module].0);
                hasher.update(path.0);
                let path = finish(hasher);
                let tables = [
                    Some(&mut scopes.modules[module]),
                    bound.exported.then_some(&mut scopes.exported),
                ];
                for table in tables.into_iter().flatten() {
                    let binding = table.entry(name).or_default();
                    binding.paths.push(path);
                    binding.renamed.extend(renamed);
                    binding.head |= head;
                }
            }
        }
        for table in (scopes.modules.iter_mut()).chain([&mut scopes.exported]) {
            for binding in table.values_mut() {
                binding.renamed.sort_unstable();
                binding.renamed.dedup();
                binding.key = sorted_key(std::mem::take(&mut binding.paths));
            }
        }
        scopes
    }

    /// What may bind `name` in the module of `chain`: its `use`s, else those of
    /// its package's root, which a path may start at. After a `::` (`tail`),
    /// those of any module.
    fn bindings<'a>(
        &'a self,
        chain: &'a [u32],
        name: u64,
        tail: bool,
    ) -> impl Iterator<Item = &'a Binding> {
        let own = (chain.first()).and_then(|&at| self.modules[at as usize].get(&name));
        let outer = tail || own.is_none_or(|own| !own.head);
        let around = chain.get(1..).filter(|_| outer).unwrap_or_default();
        let exported = tail.then(|| self.exported.get(&name));
        own.into_iter()
            .chain((around.iter()).filter_map(move |&at| self.modules[at as usize].get(&name)))
            .chain(exported.flatten())
    }

    /// The modules in which an item of `file` may look a name up, or an `inline` module.
    fn within(&self, file: FileId, inline: bool) -> impl Iterator<Item = &DefId> {
        let modules = if inline { &self.held } else { &self.outer };
        modules.get(&file).into_iter().flatten()
    }

    /// The chain of the module `def` is in, past a block's hidden one.
    fn chain(&self, package: &Package, def: DefId) -> &[u32] {
        let mut at = Some(def);
        while let Some(id) = at {
            let data = package.def(id);
            if data.kind == DefKind::Mod && !data.is_block() {
                return self.chains.get(&id).map_or(&[], Vec::as_slice);
            }
            at = data.parent;
        }
        &[]
    }

    /// What `mentions` resolve to in the modules of `file`, and which modules are called like those
    /// in `hidden`: a new one may hide what a name, or the start of a path, was.
    fn mentioned(
        &self,
        (file, inline): (FileId, bool),
        mentions: &[(u64, bool)],
        hidden: impl Iterator<Item = u64>,
    ) -> Key {
        let mut found: Vec<Key> = Vec::new();
        found.extend(hidden.filter_map(|name| self.called.get(&name)));
        for module in self.within(file, inline) {
            for &(name, tail) in mentions {
                for binding in self.bindings(&self.chains[module], name, tail) {
                    found.push(binding.key);
                }
            }
        }
        sorted_key(found)
    }

    /// What every path of every module comes to.
    fn all(&self) -> Key {
        let tables = self.paths.iter().zip(&self.modules).map(|(path, table)| {
            let bound = table.values().map(|binding| binding.key);
            chain_key([*path, sorted_key(bound.collect())])
        });
        sorted_key(tables.collect())
    }

    /// Which package each of `files`, sorted by path, is in, and what the manifests list: an
    /// edit of a manifest alone may give a package the name of another.
    fn wiring(&self, files: impl Iterator<Item = FileId>) -> Key {
        let mut hasher = KeyHash::new();
        for file in files {
            let home = self.homes.get(&file).map_or(&[][..], |home| &home.0);
            field(&mut hasher, home);
        }
        hasher.update(self.listed.0);
        hasher.update(sorted_key(self.called.values().copied().collect()).0);
        finish(hasher)
    }

    /// Where `file`, at `path`, is: what it holds is another thing elsewhere.
    fn place(&self, file: FileId, path: &Path) -> Key {
        let mut hasher = KeyHash::new();
        field(&mut hasher, path.as_os_str().as_encoded_bytes());
        let home = self.homes.get(&file).map_or(&[][..], |home| &home.0);
        field(&mut hasher, home);
        finish(hasher)
    }

    /// The names some module or path binds otherwise than in `old`.
    fn changed(&self, old: &Scopes, out: &mut FxHashSet<u64>) {
        fn differ(a: &Bound, b: &Bound, out: &mut FxHashSet<u64>) {
            out.extend(
                a.iter()
                    .filter(|(name, to)| b.get(name) != Some(to))
                    .map(|(name, _)| *name),
            );
            out.extend(b.keys().filter(|name| !a.contains_key(name)));
        }
        let by_path = |scopes: &Scopes| -> FxHashMap<Key, usize> {
            (scopes.paths.iter().enumerate())
                .map(|(at, path)| (*path, at))
                .collect()
        };
        let (new_at, old_at) = (by_path(self), by_path(old));
        let none = Bound::default();
        for (path, &at) in &new_at {
            let before = old_at.get(path).map_or(&none, |&at| &old.modules[at]);
            differ(&self.modules[at], before, out);
        }
        for (path, &at) in &old_at {
            if !new_at.contains_key(path) {
                differ(&none, &old.modules[at], out);
            }
        }
        differ(&self.exported, &old.exported, out);
    }
}

/// One key for `keys` as a set of its own: how many there are and each, sorted. Never a sum or an
/// XOR: two changes that swap what two names have would cancel. The caller's keys say what each
/// belongs to.
fn sorted_key(mut keys: Vec<Key>) -> Key {
    keys.sort_unstable();
    let mut hasher = KeyHash::new();
    hasher.update((keys.len() as u64).to_le_bytes());
    for key in keys {
        hasher.update(key.0);
    }
    finish(hasher)
}

/// One key for `keys` in this order.
fn chain_key<const N: usize>(keys: [Key; N]) -> Key {
    let mut hasher = KeyHash::new();
    for key in keys {
        hasher.update(key.0);
    }
    finish(hasher)
}

/// One key for `head` and the set `keys`, whatever order they come in.
pub(crate) fn set_key<'a>(head: &[Key], keys: impl Iterator<Item = &'a Key>) -> Key {
    let mut hasher = KeyHash::new();
    hasher.update((head.len() as u64).to_le_bytes());
    for key in head {
        hasher.update(key.0);
    }
    hasher.update(sorted_key(keys.copied().collect()).0);
    finish(hasher)
}

/// One item's interface: its text with bodies cut out, the names it
/// answers to and the names that text mentions.
#[derive(Debug, Clone)]
struct ItemInterface {
    lo: u32,
    hi: u32,
    own: Key,
    names: Vec<u64>,
    mentions: Vec<(u64, bool)>,
    /// Those that a new module may hide, if not all: see [`Inner`].
    hidden: Option<Vec<u64>>,
    /// An inherent impl member's header, which it depends on.
    parent: Option<u32>,
    /// A trait impl's self type (struct, enum, or the trait of a `dyn`),
    /// declared in this file: that item depends on the impl.
    head: Option<u32>,
    /// Its text is in the file's structure too, which every key has.
    coarse: bool,
    /// Whether it is an inline module or in one, where other `use`s count.
    inline: bool,
}

/// A file's part of the interface. A std file is one opaque hash in
/// the structure; a user file is its items, its `use`s and the structure:
/// `import`s and the impls not hung on a type of this file.
#[derive(Debug, Clone, Default)]
pub struct FileInterface {
    std: bool,
    structure: [u8; 32],
    /// Per name a `use` binds, the sum of the keys of the `use`s binding it:
    /// what resolving that name in this file depends on.
    uses: Uses,
    /// The offsets of the declared names, sorted: no reference.
    decls: Vec<u32>,
    items: Vec<ItemInterface>,
    /// The names the structure's text mentions.
    coarse: Vec<(u64, bool)>,
    /// Those that its impls on types of other files mention, and its blocks and inline
    /// modules with impls: a use of an impl may name nothing of these.
    loose: Vec<(u64, bool)>,
    /// Those of `coarse` that a new module may hide.
    hidden: Vec<u64>,
    /// Whether an inline module mentions some of them.
    inline: bool,
}

impl FileInterface {
    /// Whether this is a file of the user's with no more than items and `use`s.
    fn is_items(&self) -> bool {
        !self.std
            && self.coarse.is_empty()
            && self.loose.is_empty()
            && self.structure == KeyHash::new().finish().0
    }

    /// The bytes this interface holds: its items and its `use` lanes,
    /// which is what a resident keeps of it between builds.
    #[must_use]
    pub fn bytes(&self) -> usize {
        let items: usize = self
            .items
            .iter()
            .map(|item| {
                std::mem::size_of::<ItemInterface>()
                    + item.names.len() * 8
                    + item.mentions.len() * 16
                    + item.hidden.as_ref().map_or(0, Vec::len) * 8
            })
            .sum();
        std::mem::size_of::<FileInterface>()
            + items
            + self.decls.len() * 4
            + (self.coarse.len() + self.loose.len()) * 16
            + self.hidden.len() * 8
            + self.uses.len() * (8 + std::mem::size_of::<Key>())
    }

    /// Whether `self` and `other` give the same graph and deep keys: all but
    /// where the items sit and the `use`s, which [`Deps::cached`] retakes.
    pub(crate) fn same_graph(&self, other: &FileInterface) -> bool {
        self.std == other.std
            && self.structure == other.structure
            && self.coarse == other.coarse
            && self.loose == other.loose
            && self.hidden == other.hidden
            && self.inline == other.inline
            && self.items.len() == other.items.len()
            && self.items.iter().zip(&other.items).all(|(a, b)| {
                a.own == b.own
                    && a.names == b.names
                    && a.mentions == b.mentions
                    && a.hidden == b.hidden
                    && a.parent == b.parent
                    && a.head == b.head
            })
    }
}

/// Per name, the key of the file's `use`s that bind it, in their order.
type Uses = FxHashMap<u64, Key>;

/// Adds where `ident` is declared to `out`, if the file has its name there: the field `0` of
/// `struct Meters(Length)` has the place of its type, which is a mention.
fn declare(ident: &ast::Ident, bytes: &[u8], out: &mut FxHashSet<u32>) {
    if is_written(ident, bytes) {
        out.insert(ident.span.lo);
    }
}

/// Whether the text has `ident` where it says it is; the `0` of a tuple's field is at its type.
fn is_written(ident: &ast::Ident, bytes: &[u8]) -> bool {
    let at = bytes.get(ident.span.lo as usize..).unwrap_or_default();
    let name = ident.name.as_str().as_bytes();
    at.starts_with(name) && !at.get(name.len()).is_some_and(|&next| is_word(next))
}

/// The declared names below `item`, by start offset: a declaration
/// mentions no other item.
fn decls(item: &ast::Item, bytes: &[u8], out: &mut FxHashSet<u32>) {
    fn generics(generics: &ast::Generics, bytes: &[u8], out: &mut FxHashSet<u32>) {
        for ident in generics.types() {
            declare(ident, bytes, out);
        }
    }
    fn fields(fields: &[ast::Field], bytes: &[u8], out: &mut FxHashSet<u32>) {
        for field in fields {
            declare(&field.name, bytes, out);
        }
    }
    match &item.kind {
        ast::ItemKind::Fn(decl) => {
            declare(&decl.name, bytes, out);
            generics(&decl.generics, bytes, out);
            for param in &decl.params {
                if let ast::Param::Named(param) = param {
                    declare(&param.name, bytes, out);
                }
            }
        }
        ast::ItemKind::Struct(decl) => {
            declare(&decl.name, bytes, out);
            generics(&decl.generics, bytes, out);
            if let ast::StructKind::Named(list) | ast::StructKind::Tuple(list) = &decl.kind {
                fields(list, bytes, out);
            }
        }
        ast::ItemKind::Enum(decl) => {
            declare(&decl.name, bytes, out);
            generics(&decl.generics, bytes, out);
            for variant in &decl.variants {
                declare(&variant.name, bytes, out);
                if let ast::VariantKind::Struct(list) = &variant.kind {
                    fields(list, bytes, out);
                }
            }
        }
        ast::ItemKind::Trait(decl) => {
            declare(&decl.name, bytes, out);
            generics(&decl.generics, bytes, out);
            for member in &decl.members {
                decls(member, bytes, out);
            }
        }
        ast::ItemKind::Impl(decl) => {
            generics(&decl.generics, bytes, out);
            for member in &decl.members {
                decls(member, bytes, out);
            }
        }
        ast::ItemKind::Const(decl) => {
            declare(&decl.name, bytes, out);
        }
        ast::ItemKind::Static(decl) => {
            declare(&decl.name, bytes, out);
        }
        ast::ItemKind::TypeAlias(alias) => {
            declare(&alias.name, bytes, out);
            generics(&alias.generics, bytes, out);
        }
        ast::ItemKind::Extern(block) => {
            for inner in &block.items {
                decls(inner, bytes, out);
            }
        }
        ast::ItemKind::Mod(decl) => {
            declare(&decl.name, bytes, out);
            for inner in &decl.items {
                decls(inner, bytes, out);
            }
        }
        ast::ItemKind::Use(_) | ast::ItemKind::Import(_) => {}
    }
}

/// The names an item answers to: its own, and those of its variants or members, which a body
/// may name without naming the item. Not those of its fields: a value whose field is named has
/// a type, and that came from something that is named and names the type in turn, or from an
/// impl, which hangs on a type or is in the structure, or was searched for ([`Searches`]).
fn answers(item: &ast::Item) -> Vec<Symbol> {
    let mut out = Vec::new();
    match &item.kind {
        ast::ItemKind::Fn(decl) => out.push(decl.name.name),
        ast::ItemKind::Struct(decl) => {
            out.push(decl.name.name);
            // The types that `derive(SoA)` declares are in no text.
            let derived = item
                .attrs
                .iter()
                .filter(|attr| attr.name.name.as_str() == "derive");
            if (derived.flat_map(|attr| &attr.args)).any(|arg| arg.name.name.as_str() == "SoA") {
                let named = |suffix| Symbol::intern(&format!("{}{suffix}", decl.name.name));
                out.extend(shiba_resolve::SOA_TYPES.iter().map(named));
            }
        }
        ast::ItemKind::Enum(decl) => {
            out.push(decl.name.name);
            out.extend(decl.variants.iter().map(|variant| variant.name.name));
        }
        ast::ItemKind::Trait(decl) => {
            out.push(decl.name.name);
            out.extend(decl.members.iter().flat_map(answers));
        }
        ast::ItemKind::Impl(decl) => out.extend(decl.members.iter().flat_map(answers)),
        ast::ItemKind::Const(decl) => out.push(decl.name.name),
        ast::ItemKind::Static(decl) => out.push(decl.name.name),
        ast::ItemKind::TypeAlias(alias) => out.push(alias.name.name),
        ast::ItemKind::Extern(block) => out.extend(block.items.iter().flat_map(answers)),
        ast::ItemKind::Mod(decl) => out.extend(decl.items.iter().flat_map(answers)),
        ast::ItemKind::Use(_) | ast::ItemKind::Import(_) => {}
    }
    out
}

/// The one-segment name an impl's self type hangs on, through references
/// and pointers, and whether it is a `dyn` trait.
fn head(ty: &ast::Type) -> Option<(Symbol, bool)> {
    match &ty.kind {
        ast::TypeKind::Path(path, _) if path.segments.len() == 1 => {
            Some((path.segments[0].name, false))
        }
        ast::TypeKind::Ref(_, _, inner) | ast::TypeKind::Ptr(_, inner) => head(inner),
        ast::TypeKind::Dyn(traits, _)
            if traits.len() == 1 && traits[0].path.segments.len() == 1 =>
        {
            Some((traits[0].path.segments[0].name, true))
        }
        _ => None,
    }
}

/// The name a struct or enum (`false`) or a trait (`true`) declares.
fn type_name(item: &ast::Item) -> Option<(Symbol, bool)> {
    match &item.kind {
        ast::ItemKind::Struct(decl) => Some((decl.name.name, false)),
        ast::ItemKind::Enum(decl) => Some((decl.name.name, false)),
        ast::ItemKind::Trait(decl) => Some((decl.name.name, true)),
        _ => None,
    }
}

/// Whether who uses anything of an inline module has a name in it: it has no alias or `import`,
/// and its impls are on types that it declares beside them, whatever a `cfg` says.
fn is_plain(decl: &ast::ModDecl) -> bool {
    let named = |name: (Symbol, bool)| {
        let mut of_name = (decl.items.iter()).filter(|item| type_name(item) == Some(name));
        of_name
            .next()
            .is_some_and(|item| !shiba_resolve::cfg::may_go(item))
            && of_name.next().is_none()
    };
    let bound = |name: Symbol| {
        decl.items.iter().any(|item| match &item.kind {
            ast::ItemKind::Use(decl) => (decl.list.iter().flatten())
                .chain(&decl.alias)
                .chain(decl.path.last())
                .any(|ident| ident.name == name),
            _ => false,
        })
    };
    decl.items.iter().all(|item| match &item.kind {
        ast::ItemKind::Import(_) | ast::ItemKind::TypeAlias(_) => false,
        ast::ItemKind::Mod(decl) => is_plain(decl),
        ast::ItemKind::Impl(decl) => head(&decl.self_ty).is_some_and(|name| {
            !decl.generics.types().any(|ident| ident.name == name.0)
                && !bound(name.0)
                && named(name)
        }),
        _ => true,
    })
}

/// `bytes[lo..hi]` with the `cuts` (sorted) taken out.
fn kept(lo: usize, hi: usize, cuts: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = lo;
    for &(cut_lo, cut_hi) in cuts {
        if cut_hi <= at || cut_lo >= hi {
            continue;
        }
        if cut_lo > at {
            out.push((at, cut_lo));
        }
        at = at.max(cut_hi);
    }
    if at < hi {
        out.push((at, hi));
    }
    out
}

/// Collects the names the parser writes itself, `wrapping_add` for `+%` and `to_json` for `json!`,
/// and those a `for` calls.
struct Written<'a> {
    bytes: &'a [u8],
    names: Vec<(usize, u64)>,
}

impl<'ast> shiba_ast::visit::Visitor<'ast> for Written<'_> {
    fn walk_ident(&mut self, ident: &'ast ast::Ident) {
        let (lo, hi) = (ident.span.lo as usize, ident.span.hi as usize);
        let name = ident.name.as_str().as_bytes();
        if self.bytes.get(lo..hi) != Some(name) {
            self.names.push((lo, name_hash(name)));
        }
    }

    fn walk_expr(&mut self, expr: &'ast ast::Expr) {
        if matches!(expr.kind, ast::ExprKind::For(..)) {
            for name in ["into_iter", "next"] {
                let at = expr.span.lo as usize;
                self.names.push((at, name_hash(name.as_bytes())));
            }
        }
        shiba_ast::visit::walk::expr(self, expr);
    }
}

/// Builds one file's items.
struct FileItems<'a> {
    bytes: &'a [u8],
    path: &'a [u8],
    uses: Uses,
    decls: FxHashSet<u32>,
    /// Where the parser put a name the text does not have, and the name.
    written: Vec<(usize, u64)>,
    /// What [`Inner`] finds, sorted.
    inner: Vec<(usize, usize)>,
    /// The header of the plain inline module whose items it adds, if any.
    module: Option<u32>,
    /// How many items so far had each content (by `FxHash`), so equal
    /// ones differ.
    seen: FxHashMap<u64, u32>,
    items: Vec<ItemInterface>,
}

impl FileItems<'_> {
    /// `item`'s text in `lo..hi`, function bodies cut out.
    fn text(&self, item: &ast::Item, lo: usize, hi: usize) -> Vec<(usize, usize)> {
        let mut spans = BodySpans(Vec::new());
        spans.walk_item(item);
        spans.0.sort_unstable();
        kept(lo, hi.min(self.bytes.len()), &spans.0)
    }

    fn range(&self, item: &ast::Item) -> (usize, usize) {
        let end = self.bytes.len();
        (
            (item.span.lo as usize).min(end),
            (item.span.hi as usize).min(end),
        )
    }

    /// Adds an impl on a type declared beside it: a trait's as one item, which it returns, an
    /// inherent one as its header and its members.
    fn hung(&mut self, item: &ast::Item, decl: &ast::ImplDecl) -> Option<u32> {
        let range = self.range(item);
        if decl.trait_.is_some() {
            let segments = self.text(item, range.0, range.1);
            return Some(self.push("trait impl", range, &segments, answers(item)));
        }
        // The header ends where the members begin.
        let mut end = decl.self_ty.span.hi as usize;
        for bound in &decl.where_ {
            end = end.max(bound.span.hi as usize);
        }
        // `where 'b: 'static` is kept with the generics.
        for (_, short) in &decl.generics.outlives {
            end = end.max(short.span.hi as usize);
        }
        let end = end.clamp(range.0, range.1);
        let header = self.push("impl", (range.0, end), &[(range.0, end)], Vec::new());
        for member in &decl.members {
            let member_range = self.range(member);
            let segments = self.text(member, member_range.0, member_range.1);
            let index = self.push("member", member_range, &segments, answers(member));
            self.items[index as usize].parent = Some(header);
        }
        None
    }

    /// Adds a plain inline module ([`is_plain`]): a header with its `use`s, which each of its
    /// items has as its parent, and these as those of a file.
    fn module(&mut self, item: &ast::Item, decl: &ast::ModDecl) {
        let range = self.range(item);
        let is_use = |item: &&ast::Item| matches!(item.kind, ast::ItemKind::Use(_));
        let end = (decl.items.iter())
            .map(|item| self.range(item).0)
            .min()
            .unwrap_or(range.1);
        let mut segments = vec![(range.0, end)];
        segments.extend(
            decl.items
                .iter()
                .filter(is_use)
                .map(|item| self.range(item)),
        );
        let header = self.push("module", (range.0, end), &segments, Vec::new());
        let outer = self.module.replace(header);
        let mut declared: FxHashMap<(Symbol, bool), u32> = FxHashMap::default();
        let mut heads: Vec<(u32, (Symbol, bool))> = Vec::new();
        for item in decl.items.iter().filter(|item| !is_use(item)) {
            match &item.kind {
                ast::ItemKind::Mod(decl) => self.module(item, decl),
                ast::ItemKind::Impl(decl) => {
                    let index = self.hung(item, decl);
                    heads.extend(index.zip(head(&decl.self_ty)));
                }
                _ => {
                    let range = self.range(item);
                    let segments = self.text(item, range.0, range.1);
                    let index = self.push("item", range, &segments, answers(item));
                    declared.extend(type_name(item).map(|name| (name, index)));
                }
            }
        }
        for (index, on) in heads {
            self.items[index as usize].head = declared.get(&on).copied();
        }
        self.module = outer;
    }

    /// The names `segments` mention, each once, with whether it is ever a tail.
    fn mentions(&self, segments: &[(usize, usize)]) -> Vec<(u64, bool)> {
        let mut mentions = Vec::new();
        let mut wide = false;
        for &(lo, hi) in segments {
            wide |= words(self.bytes, lo, hi, |start, name, tail| {
                if !self.decls.contains(&(start as u32)) {
                    mentions.push((name, tail));
                }
            });
            let first = self.written.partition_point(|&(at, _)| at < lo);
            let written = self.written[first..].iter();
            mentions
                .extend((written.take_while(|&&(at, _)| at < hi)).map(|&(_, name)| (name, true)));
        }
        if wide {
            for mention in &mut mentions {
                mention.1 = true;
            }
        }
        mentions.sort_unstable_by(|a, b| (a.0, b.1).cmp(&(b.0, a.1)));
        mentions.dedup_by_key(|mention| mention.0);
        mentions
    }

    /// The names in `segments` that a new module may hide, if not all.
    fn hidden(&self, segments: &[(usize, usize)]) -> Option<Vec<u64>> {
        let cut = |&(lo, hi): &(usize, usize)| {
            let first = self.inner.partition_point(|part| part.1 <= lo);
            let parts = self.inner[first..]
                .iter()
                .take_while(move |part| part.0 < hi);
            parts.copied()
        };
        segments.iter().flat_map(cut).next()?;
        let left: Vec<(usize, usize)> = (segments.iter())
            .flat_map(|segment| kept(segment.0, segment.1, &cut(segment).collect::<Vec<_>>()))
            .collect();
        Some(
            self.mentions(&left)
                .iter()
                .map(|mention| mention.0)
                .collect(),
        )
    }

    /// All names in `segments` that a new module may hide.
    fn may_hide(&self, segments: &[(usize, usize)]) -> Vec<u64> {
        let all = || {
            self.mentions(segments)
                .iter()
                .map(|mention| mention.0)
                .collect()
        };
        self.hidden(segments).unwrap_or_else(all)
    }

    fn content(&self, tag: &str, segments: &[(usize, usize)]) -> Key {
        let mut hasher = KeyHash::new();
        field(&mut hasher, tag.as_bytes());
        for &(lo, hi) in segments {
            hasher.update(&self.bytes[lo..hi]);
            // Not UTF-8, so no source text spells a cut.
            hasher.update([0xff]);
        }
        finish(hasher)
    }

    fn push(
        &mut self,
        tag: &str,
        (lo, hi): (usize, usize),
        segments: &[(usize, usize)],
        names: Vec<Symbol>,
    ) -> u32 {
        let mentions = self.mentions(segments);
        let hidden = self.hidden(segments);
        // The `use`s that bind a name it mentions.
        let mut uses = KeyHash::new();
        for (name, _) in &mentions {
            if let Some(key) = self.uses.get(name) {
                uses.update(name.to_le_bytes());
                uses.update(key.0);
            }
        }
        let mut hasher = KeyHash::new();
        field(&mut hasher, self.path);
        hasher.update(finish(uses).0);
        let mut same = FxHasher::default();
        field(&mut hasher, tag.as_bytes());
        same.write(tag.as_bytes());
        for &(lo, hi) in segments {
            hasher.update(&self.bytes[lo..hi]);
            // Not UTF-8, so no source text spells a cut.
            hasher.update([0xff]);
            same.write(&self.bytes[lo..hi]);
            same.write_u8(0xff);
        }
        let nth = self.seen.entry(same.finish()).or_insert(0);
        hasher.update(nth.to_le_bytes());
        *nth += 1;
        let mut names: Vec<u64> = names
            .iter()
            .map(|name| name_hash(name.as_str().as_bytes()))
            .collect();
        names.sort_unstable();
        names.dedup();
        let index = self.items.len() as u32;
        let coarse = matches!(tag, "header" | "mod");
        self.items.push(ItemInterface {
            coarse,
            lo: lo as u32,
            hi: hi as u32,
            own: finish(hasher),
            names,
            mentions,
            hidden,
            parent: self.module,
            head: None,
            inline: self.module.is_some() || tag == "mod",
        });
        index
    }
}

/// A file's [`FileInterface`]: for std, the [`interface_hash`]; for a user
/// file, one item per fn, struct, enum, trait, const, static, alias, extern
/// block and trait impl, and per inherent impl a header and one item per
/// member. An impl is an item only when its self type is a struct or enum
/// (or `dyn` trait) this file declares by a one-segment name; any other is
/// structure, as are `import`s. The items of an inline module are too, below
/// a header with its `use`s, or all of it is structure ([`is_plain`]).
#[must_use]
pub fn file_interface(path: &Path, text: &str, file: &ast::File, std: bool) -> FileInterface {
    if std {
        return FileInterface {
            std: true,
            structure: interface_hash(text, file),
            ..FileInterface::default()
        };
    }
    let bytes = text.as_bytes();
    let span = |item: &ast::Item| {
        (
            (item.span.lo as usize).min(bytes.len()),
            (item.span.hi as usize).min(bytes.len()),
        )
    };
    let mut uses = Uses::default();
    let mut bound: FxHashSet<Symbol> = FxHashSet::default();
    // The struct, enum and trait names an impl may hang on, and those
    // declared twice (an error), which none may. Nor on one that a `cfg` may remove: the
    // impl is then on another type, which a glob gives.
    let mut types: FxHashSet<(Symbol, bool)> = FxHashSet::default();
    let mut twice: FxHashSet<(Symbol, bool)> = FxHashSet::default();
    for item in &file.items {
        let (lo, hi) = span(item);
        if let ast::ItemKind::Use(decl) = &item.kind {
            let mut hasher = KeyHash::new();
            field(&mut hasher, &bytes[lo..hi]);
            let key = finish(hasher);
            // Every name it may bind: a list's, else the alias or the last.
            let mut names: Vec<Symbol> = decl.list.iter().flatten().map(|i| i.name).collect();
            names.extend(decl.alias.iter().map(|ident| ident.name));
            names.extend(decl.path.last().map(|ident| ident.name));
            names.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
            names.dedup();
            for name in names {
                bound.insert(name);
                let entry = uses.entry(name_hash(name.as_str().as_bytes())).or_default();
                *entry = chain_key([*entry, key]);
            }
        } else if let ast::ItemKind::Import(decl) = &item.kind {
            bound.insert(decl.module_name());
        } else if let Some(name) = type_name(item) {
            if !types.insert(name) || shiba_resolve::cfg::may_go(item) {
                twice.insert(name);
            }
        }
    }
    let mut written = Written {
        bytes,
        names: Vec::new(),
    };
    shiba_ast::visit::Visitor::walk_file(&mut written, file);
    written.names.sort_unstable();
    let mut inner = Inner {
        bytes,
        parts: Vec::new(),
        items: None,
        nested: false,
    };
    inner.walk_file(file);
    inner.parts.sort_unstable();
    let mut builder = FileItems {
        written: written.names,
        inner: inner.parts,
        module: None,
        bytes,
        path: path.as_os_str().as_encoded_bytes(),
        uses,
        decls: FxHashSet::default(),
        seen: FxHashMap::default(),
        items: Vec::new(),
    };
    for item in &file.items {
        decls(item, bytes, &mut builder.decls);
    }
    let mut structure: Vec<Key> = Vec::new();
    let mut coarse: Vec<(u64, bool)> = Vec::new();
    let mut loose: Vec<(u64, bool)> = Vec::new();
    let mut hidden: Vec<u64> = Vec::new();
    let mut inline = false;
    let mut heads: Vec<(u32, (Symbol, bool))> = Vec::new();
    let mut blocks: Vec<(usize, usize)> = Vec::new();
    let mut declared: FxHashMap<(Symbol, bool), u32> = FxHashMap::default();
    for item in &file.items {
        let range = span(item);
        // And so is a block that declares types.
        if shiba_resolve::declares_types(item) {
            structure.push(builder.content("block", &[range]));
            inline |= matches!(item.kind, ast::ItemKind::Mod(_));
            blocks.push(range);
            hidden.extend(builder.may_hide(&builder.text(item, range.0, range.1)));
            let names = builder.mentions(&[range]);
            if shiba_resolve::declares_impl(item) {
                loose.extend(&names);
            }
            coarse.extend(names);
        }
        match &item.kind {
            ast::ItemKind::Use(_) => {}
            ast::ItemKind::Import(_) => {
                structure.push(builder.content("import", &[range]));
            }
            ast::ItemKind::Mod(decl) if is_plain(decl) => builder.module(item, decl),
            // Others may use what is in it and name nothing of it: structure. Its items' users
            // read what that text mentions.
            ast::ItemKind::Mod(_) => {
                let segments = builder.text(item, range.0, range.1);
                structure.push(builder.content("mod", &segments));
                inline = true;
                hidden.extend(builder.may_hide(&segments));
                let names = builder.mentions(&segments);
                if shiba_resolve::declares_impl(item) {
                    loose.extend(&names);
                }
                coarse.extend(names);
                builder.push("mod", range, &segments, answers(item));
            }
            // An alias may file another file's impls.
            ast::ItemKind::TypeAlias(_) => {
                structure.push(builder.content("alias", &[range]));
                coarse.extend(builder.mentions(&[range]));
                hidden.extend(builder.may_hide(&[range]));
                builder.push("item", range, &[range], answers(item));
            }
            ast::ItemKind::Impl(decl) => {
                let params: FxHashSet<Symbol> =
                    decl.generics.types().map(|ident| ident.name).collect();
                let on = head(&decl.self_ty).filter(|name| {
                    !params.contains(&name.0)
                        && !bound.contains(&name.0)
                        && types.contains(name)
                        && !twice.contains(name)
                });
                let Some(on) = on else {
                    let segments = builder.text(item, range.0, range.1);
                    structure.push(builder.content("impl", &segments));
                    loose.extend(builder.mentions(&segments));
                    hidden.extend(builder.may_hide(&segments));
                    // Its bodies depend on what the header names: whether a struct is
                    // `Sized` decides whose const `Self::K` is.
                    let end = decl
                        .members
                        .first()
                        .map_or(range.1, |member| span(member).0);
                    builder.push("header", range, &[(range.0, end)], Vec::new());
                    continue;
                };
                if let Some(index) = builder.hung(item, decl) {
                    heads.push((index, on));
                }
            }
            _ => {
                let segments = builder.text(item, range.0, range.1);
                let index = builder.push("item", range, &segments, answers(item));
                if let Some(name) = type_name(item) {
                    declared.insert(name, index);
                }
            }
        }
    }
    for (index, on) in heads {
        if let Some(&head) = declared.get(&on) {
            builder.items[index as usize].head = Some(head);
        } else {
            // Not hung on anything: structure, like any other coarse impl.
            let item = &mut builder.items[index as usize];
            item.coarse = true;
            structure.push(item.own);
            loose.extend(&item.mentions);
            let names = item.mentions.iter().map(|mention| mention.0);
            hidden.extend(item.hidden.clone().unwrap_or_else(|| names.collect()));
        }
    }
    for item in &mut builder.items {
        let (lo, hi) = (item.lo as usize, item.hi as usize);
        item.coarse |= blocks.iter().any(|block| block.0 <= lo && hi <= block.1);
    }
    coarse.extend(&loose);
    loose.sort_unstable();
    loose.dedup();
    structure.sort_unstable();
    let mut hasher = KeyHash::new();
    for part in structure {
        hasher.update(part.0);
    }
    let mut decls: Vec<u32> = builder.decls.into_iter().collect();
    decls.sort_unstable();
    coarse.sort_unstable();
    coarse.dedup();
    hidden.sort_unstable();
    hidden.dedup();
    FileInterface {
        std: false,
        structure: hasher.finish().0,
        uses: builder.uses,
        decls,
        items: builder.items,
        coarse,
        loose,
        hidden,
        inline,
    }
}

/// Tarjan's strongly connected components of `adj`, iteratively: each
/// node's component, numbered so every component comes after those it
/// reaches, and the count.
fn components(adj: &[Vec<u32>]) -> (Vec<u32>, usize) {
    const NONE: u32 = u32::MAX;
    let count = adj.len();
    let mut index = vec![NONE; count];
    let mut low = vec![0; count];
    let mut on_stack = vec![false; count];
    let mut component = vec![NONE; count];
    let mut stack: Vec<u32> = Vec::new();
    let mut calls: Vec<(u32, usize)> = Vec::new();
    let mut next = 0;
    let mut found = 0;
    for root in 0..count {
        if index[root] != NONE {
            continue;
        }
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root as u32);
        on_stack[root] = true;
        calls.push((root as u32, 0));
        while let Some(&(node, edge)) = calls.last() {
            let node = node as usize;
            if let Some(&to) = adj[node].get(edge) {
                if let Some(call) = calls.last_mut() {
                    call.1 += 1;
                }
                let to = to as usize;
                if index[to] == NONE {
                    index[to] = next;
                    low[to] = next;
                    next += 1;
                    stack.push(to as u32);
                    on_stack[to] = true;
                    calls.push((to as u32, 0));
                } else if on_stack[to] {
                    low[node] = low[node].min(index[to]);
                }
                continue;
            }
            calls.pop();
            if let Some(&(caller, _)) = calls.last() {
                let caller = caller as usize;
                low[caller] = low[caller].min(low[node]);
            }
            if low[node] == index[node] {
                while let Some(member) = stack.pop() {
                    on_stack[member as usize] = false;
                    component[member as usize] = found;
                    if member as usize == node {
                        break;
                    }
                }
                found += 1;
            }
        }
    }
    (component, found as usize)
}

/// What a body's or unit's key depends on beyond its own text: the
/// structure, each user file's `use`s and items, and the deep interface
/// of every item: its own text and, transitively, that of every item its
/// text names.
#[derive(Default, Clone)]
pub struct Deps {
    /// The hash of every std interface, coarse impl and `import`.
    pub structure: Key,
    /// [`Scopes::wiring`].
    wiring: Key,
    /// The hash of every user item's own interface: what no body edit
    /// changes and any signature edit does.
    pub surface: Key,
    files: FxHashMap<FileId, Arc<DepFile>>,
    /// Per name, the key of the deep keys of the items answering to it.
    names: Arc<FxHashMap<u64, Key>>,
    /// The graph the keys were made from, when the build checks them.
    trace: Option<Arc<Trace>>,
    /// Per file, the hash of every file its `include_bytes`/`include_str`
    /// read: an edit to one changes the bodies that read it.
    includes: FxHashMap<FileId, [u8; 32]>,
    scopes: Arc<Scopes>,
}

/// One file's items, by `lo`: (lo, hi, parent, deep key).
#[derive(Default)]
struct DepFile {
    std: bool,
    /// [`Scopes::place`].
    place: Key,
    uses: Uses,
    decls: Vec<u32>,
    items: Vec<(u32, u32, Option<u32>, Key)>,
    /// The place of its first item among all.
    base: u32,
}

/// The graph the deep keys were made from.
struct Trace {
    /// Per item, those its deep key holds beside its own.
    adj: Vec<Vec<u32>>,
    /// The items the structure holds: their text, or their deep keys.
    coarse: FxHashSet<u32>,
    /// Per item, the names its text mentions.
    mentions: Vec<FxHashSet<u64>>,
    /// Per name, the items answering to it.
    answering: FxHashMap<u64, Vec<u32>>,
}

/// Whether the build holds what each body reads against its key (`SHIBA_MONO_VERIFY`).
pub(crate) fn tracing() -> bool {
    TRACING.load(std::sync::atomic::Ordering::Relaxed)
}

static TRACING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// From now on every build of this process does ([`tracing`]).
pub(crate) fn trace() {
    TRACING.store(true, std::sync::atomic::Ordering::Relaxed);
}

impl Deps {
    /// The dependency graph of `files`: an item depends on every item
    /// answering to a name its text mentions, an inherent member on its
    /// header, and a struct, enum or trait on the trait impls hung on it.
    /// An item's deep key hashes its own and those of the components it
    /// reaches, so it changes when anything it depends on changes.
    /// `includes` is what each file's includes read.
    #[must_use]
    pub fn new<'a>(
        files: impl IntoIterator<Item = (FileId, PathBuf, &'a FileInterface)>,
        scopes: Arc<Scopes>,
        includes: FxHashMap<FileId, [u8; 32]>,
    ) -> Deps {
        let mut files: Vec<(FileId, PathBuf, &FileInterface)> = files.into_iter().collect();
        files.sort_by(|a, b| a.1.cmp(&b.1));
        let mut structure = KeyHash::new();
        field(&mut structure, &CACHE_FORMAT.to_le_bytes());
        for (id, path, file) in &files {
            // What a file of items holds is reached by a name or a path: the key of a body has what
            // its paths come to, and that of an item which modules are called like a name in it. Not so
            // a file without a module of its own: it may take the meaning of one with its name.
            if file.is_items() && scopes.homes.contains_key(id) {
                continue;
            }
            structure.update(scopes.place(*id, path).0);
            structure.update([u8::from(file.std)]);
            structure.update(file.structure);
            structure.update(
                scopes
                    .mentioned(
                        (*id, file.inline),
                        &file.coarse,
                        file.hidden.iter().copied(),
                    )
                    .0,
            );
            if let Some(read) = includes.get(id).filter(|_| !file.loose.is_empty()) {
                structure.update(read);
            }
        }
        let wiring = scopes.wiring(files.iter().map(|file| file.0));
        structure.update(scopes.listed.0);
        let mut base = Vec::with_capacity(files.len());
        let mut all: Vec<&ItemInterface> = Vec::new();
        // Each item's own key and what its names resolve to.
        let mut own: Vec<Key> = Vec::new();
        let mut hasher = KeyHash::new();
        for (id, path, file) in &files {
            base.push(all.len());
            all.extend(&file.items);
            if file.std {
                continue;
            }
            let place = scopes.place(*id, path);
            hasher.update(place.0);
            let read = includes.get(id);
            let first = own.len();
            for item in &file.items {
                // With its header's: the text of a member does not say whose it is.
                let header = (item.parent).map_or(Key::default(), |at| own[first + at as usize]);
                let all = item.mentions.iter().map(|mention| mention.0);
                let all = all.filter(|_| item.hidden.is_none());
                let hidden = all.chain(item.hidden.iter().flatten().copied());
                let mentioned = scopes.mentioned((*id, item.inline), &item.mentions, hidden);
                let mut key = chain_key([item.own, place, mentioned, header]);
                // The text of `const A: &str = include_str("a.txt")` does not say what
                // it is, and other files read it. Every item of such a file: an include
                // is seldom edited, and a macro may hold it.
                if let Some(read) = read {
                    let mut hasher = KeyHash::new();
                    hasher.update(key.0);
                    hasher.update(read);
                    key = finish(hasher);
                }
                hasher.update(key.0);
                own.push(key);
            }
        }
        let surface = finish(hasher);
        if scopes.other_std {
            structure.update(scopes.all().0);
            structure.update(wiring.0);
            structure.update(surface.0);
        }
        let mut answering: FxHashMap<u64, Vec<u32>> = FxHashMap::default();
        for (index, item) in all.iter().enumerate() {
            for &name in &item.names {
                answering.entry(name).or_default().push(index as u32);
            }
        }
        let mut adj: Vec<Vec<u32>> = vec![Vec::new(); all.len()];
        for ((id, _, file), &base) in files.iter().zip(&base) {
            for (local, item) in file.items.iter().enumerate() {
                let node = base + local;
                for &(name, tail) in &item.mentions {
                    if let Some(items) = answering.get(&name) {
                        adj[node].extend(items);
                    }
                    for module in scopes.within(*id, item.inline) {
                        for binding in scopes.bindings(&scopes.chains[module], name, tail) {
                            for items in binding.renamed.iter().filter_map(|to| answering.get(to)) {
                                adj[node].extend(items);
                            }
                        }
                    }
                }
                if let Some(parent) = item.parent {
                    adj[node].push((base + parent as usize) as u32);
                }
                if let Some(head) = item.head {
                    adj[base + head as usize].push(node as u32);
                }
            }
        }
        for edges in &mut adj {
            edges.sort_unstable();
            edges.dedup();
        }
        let (component, count) = components(&adj);
        let mut members: Vec<Vec<u32>> = vec![Vec::new(); count];
        for (node, &comp) in component.iter().enumerate() {
            members[comp as usize].push(node as u32);
        }
        let mut deep = vec![Key::default(); count];
        for comp in 0..count {
            let mut reached: Vec<u32> = members[comp]
                .iter()
                .flat_map(|&node| &adj[node as usize])
                .map(|&to| component[to as usize])
                .filter(|&to| to as usize != comp)
                .collect();
            reached.sort_unstable();
            reached.dedup();
            let reached = sorted_key(reached.iter().map(|&to| deep[to as usize]).collect());
            let owns = members[comp].iter().map(|&n| own[n as usize]).collect();
            deep[comp] = chain_key([sorted_key(owns), reached]);
        }
        let item_deep = |node: usize| deep[component[node] as usize];
        let mut names: FxHashMap<u64, Key> = FxHashMap::default();
        for (name, items) in &answering {
            let deep = items.iter().map(|&item| item_deep(item as usize));
            names.insert(*name, sorted_key(deep.collect()));
        }
        // An impl without an item of its own changes with what it names: a body
        // may use it and name neither.
        let mut loose = Vec::new();
        for (id, _, file) in &files {
            for &(name, tail) in &file.loose {
                loose.extend(names.get(&name).map(|key| (name, *key)));
                for module in scopes.within(*id, file.inline) {
                    for binding in scopes.bindings(&scopes.chains[module], name, tail) {
                        for to in &binding.renamed {
                            loose.extend(names.get(to).map(|key| (*to, *key)));
                        }
                    }
                }
            }
        }
        loose.sort_unstable();
        loose.dedup();
        structure.update((loose.len() as u64).to_le_bytes());
        for (name, key) in &loose {
            structure.update(name.to_le_bytes());
            structure.update(key.0);
        }
        let structure = finish(structure);
        let traced: Vec<&FileInterface> = files.iter().map(|&(_, _, file)| file).collect();
        let files = files
            .iter()
            .zip(&base)
            .map(|((id, path, file), &base)| {
                let items = file
                    .items
                    .iter()
                    .enumerate()
                    .map(|(local, item)| (item.lo, item.hi, item.parent, item_deep(base + local)))
                    .collect();
                let dep = DepFile {
                    std: file.std,
                    place: scopes.place(*id, path),
                    uses: file.uses.clone(),
                    decls: file.decls.clone(),
                    items,
                    base: base as u32,
                };
                (*id, Arc::new(dep))
            })
            .collect();
        let trace = tracing().then(|| {
            let mut mentions: Vec<FxHashSet<u64>> = (all.iter())
                .map(|item| item.mentions.iter().map(|m| m.0).collect())
                .collect();
            // The structure has the text of these, and the keys of what the loose impls name.
            let mut coarse: FxHashSet<u32> = FxHashSet::default();
            for (file, &base) in traced.iter().zip(&base) {
                let named = || file.loose.iter().chain(&file.coarse).map(|m| m.0);
                for (local, _) in (file.items.iter().enumerate()).filter(|(_, item)| item.coarse) {
                    coarse.insert((base + local) as u32);
                    mentions[base + local].extend(named());
                }
            }
            if scopes.other_std {
                coarse.extend(0..all.len() as u32);
            }
            // `loose` has the names behind a rename too.
            let held = loose.iter().filter_map(|(name, _)| answering.get(name));
            coarse.extend(held.flatten());
            let mut next: Vec<u32> = coarse.iter().copied().collect();
            while let Some(at) = next.pop() {
                next.extend((adj[at as usize].iter()).filter(|&&to| coarse.insert(to)));
            }
            Arc::new(Trace {
                adj,
                coarse,
                mentions,
                answering,
            })
        });
        Deps {
            structure,
            wiring,
            surface,
            files,
            names: Arc::new(names),
            trace,
            includes,
            scopes,
        }
    }

    /// [`Deps::new`], taking the last build's graph from `cache` while
    /// every file's items read as they did (a body edit only moves them).
    #[must_use]
    pub fn cached<'a>(
        files: impl IntoIterator<Item = (FileId, PathBuf, &'a Arc<FileInterface>)>,
        scopes: Arc<Scopes>,
        includes: FxHashMap<FileId, [u8; 32]>,
        cache: &mut KeyCache,
    ) -> Deps {
        let mut files: Vec<(FileId, PathBuf, &Arc<FileInterface>)> = files.into_iter().collect();
        files.sort_by(|a, b| a.1.cmp(&b.1));
        let old_names = cache.deps.as_ref().map(|old| Arc::clone(&old.names));
        cache.changed.clear();
        if let Some(old) = &cache.deps {
            scopes.changed(&old.scopes, &mut cache.changed);
        }
        let wiring = scopes.wiring(files.iter().map(|file| file.0));
        let old = cache.deps.take().filter(|deps| {
            cache.changed.is_empty()
                && deps.wiring == wiring
                && cache.files.len() == files.len()
                && cache.files.iter().zip(&files).all(
                    |((path, old_id, old), (id, new_path, new))| {
                        path == new_path
                            && deps.includes.get(old_id) == includes.get(id)
                            && (Arc::ptr_eq(old, new) || old.same_graph(new))
                    },
                )
        });
        let deps = match old {
            Some(old) => {
                let files = cache
                    .files
                    .iter()
                    .zip(&files)
                    .map(|((_, old_id, old_file), (id, _, new))| {
                        let dep = &old.files[old_id];
                        let dep = if Arc::ptr_eq(old_file, new) {
                            Arc::clone(dep)
                        } else {
                            let items = (new.items.iter().zip(&dep.items))
                                .map(|(item, old)| (item.lo, item.hi, item.parent, old.3))
                                .collect();
                            Arc::new(DepFile {
                                std: new.std,
                                place: dep.place,
                                uses: new.uses.clone(),
                                decls: new.decls.clone(),
                                items,
                                base: dep.base,
                            })
                        };
                        (*id, dep)
                    })
                    .collect();
                Deps {
                    files,
                    includes,
                    scopes,
                    ..old
                }
            }
            None => Deps::new(
                (files.iter()).map(|(id, path, file)| (*id, path.clone(), &***file)),
                scopes,
                includes,
            ),
        };
        if let Some(old) = &old_names {
            if !Arc::ptr_eq(old, &deps.names) {
                cache.changed.extend(
                    (old.iter())
                        .filter(|(name, key)| deps.names.get(name) != Some(key))
                        .map(|(name, _)| *name)
                        .chain(
                            deps.names
                                .keys()
                                .filter(|name| !old.contains_key(name))
                                .copied(),
                        ),
                );
            }
        }
        cache.files = (files.iter())
            .map(|(id, path, file)| (path.clone(), *id, Arc::clone(file)))
            .collect();
        cache.deps = Some(deps.clone());
        deps
    }

    /// Whether `file` is a user file: not std's.
    #[must_use]
    pub fn user(&self, file: FileId) -> bool {
        self.files.get(&file).is_some_and(|file| !file.std)
    }

    /// Whether `file` is one of std's.
    pub(crate) fn std(&self, file: FileId) -> bool {
        self.files.get(&file).is_some_and(|file| file.std)
    }

    /// The deep keys of the items around `span`, innermost first: the item
    /// whose text holds it and an inherent member's header.
    fn around(&self, span: Span, mut each: impl FnMut(&Key)) {
        let Some(file) = self.files.get(&span.file) else {
            return;
        };
        let at = file.items.partition_point(|item| item.0 <= span.lo);
        let Some(mut index) = at.checked_sub(1) else {
            return;
        };
        let item = &file.items[index];
        if span.hi > item.1 {
            return;
        }
        loop {
            let item = &file.items[index];
            each(&item.3);
            match item.2 {
                Some(parent) => index = parent as usize,
                None => return,
            }
        }
    }

    /// The deep key of the user item that declares `span` (a struct, enum,
    /// trait, fn or static), `None` for std and the structure's own.
    #[must_use]
    pub fn item(&self, span: Span) -> Option<Key> {
        let mut found = None;
        self.around(span, |key| {
            found.get_or_insert(*key);
        });
        found
    }

    /// What a body's key adds to its text: for a user body, the items
    /// around it, and per word of its text (comments and strings too) not
    /// declaring a name, every item answering to it and every `use` of its
    /// file binding it; a std body names no user item, and the structure
    /// holds std.
    /// And what each word resolves to through the `use`s in reach of
    /// `chain`'s module, and what its code names, which is more: `json!` and
    /// a derive write calls of their own.
    /// `seen` collects the names the words looked up.
    fn body(
        &self,
        span: Span,
        chain: &[u32],
        text: &[u8],
        hidden: &Hidden,
        hasher: &mut KeyHash,
        seen: Option<&mut Vec<u64>>,
    ) {
        hasher.update(self.structure.0);
        // A file whose includes read something else has other bodies.
        if let Some(includes) = self.includes.get(&span.file) {
            hasher.update(includes);
        }
        let Some(file) = self.files.get(&span.file) else {
            // Unknown, so never clean.
            hasher.update(fresh().0);
            return;
        };
        if file.std {
            return;
        }
        hasher.update(file.place.0);
        // The code has it, and another checkout may take the object.
        if let Some(path) = self.scopes.printed.get(&span.file) {
            field(hasher, path.as_bytes());
        }
        // In the text's order, each after a byte that says what it is: which word a key is for
        // counts as much as the key.
        let mut feed = |what: u8, key: &Key| {
            hasher.update([what]);
            hasher.update(key.0);
        };
        let mut renamed: Vec<u64> = Vec::new();
        let mut looked: FxHashSet<(u64, bool)> = FxHashSet::default();
        let declares = |start: usize| (file.decls.binary_search(&(span.lo + start as u32))).is_ok();
        let wide = words(text, 0, text.len(), |start, name, tail| {
            // The text says where a word is again.
            if declares(start) || !looked.insert((name, tail)) {
                return;
            }
            for binding in self.scopes.bindings(chain, name, tail) {
                feed(0, &binding.key);
                renamed.extend(&binding.renamed);
            }
            if let Some(key) = self.names.get(&name) {
                feed(1, key);
            }
            if let Some(key) = file.uses.get(&name) {
                feed(2, key);
            }
        });
        if wide {
            words(text, 0, text.len(), |start, name, _| {
                if declares(start) || !looked.insert((name, true)) {
                    return;
                }
                for binding in self.scopes.bindings(chain, name, true) {
                    feed(3, &binding.key);
                    renamed.extend(&binding.renamed);
                }
            });
        }
        renamed.sort_unstable();
        renamed.dedup();
        for name in &renamed {
            if let Some(key) = self.names.get(name) {
                feed(4, key);
            }
        }
        self.around(span, |key| feed(5, key));
        // What the code names and the text does not.
        feed(6, &hidden.targets);
        for name in &hidden.names {
            if let Some(key) = self.names.get(name) {
                feed(7, key);
            }
        }
        if let Some(seen) = seen {
            seen.extend(&hidden.names);
            seen.extend(looked.iter().map(|&(name, _)| name));
            seen.extend(renamed);
        }
    }

    /// One key of the deep keys [`Deps::around`] gives.
    fn around_key(&self, span: Span) -> Key {
        let mut hasher = KeyHash::new();
        self.around(span, |key| hasher.update(key.0));
        finish(hasher)
    }
}

/// Whether what `users` read is in the keys made for them: a definition by an item that those of
/// the key reach, a name by a word of the text or of the code. Returns what is not, as text.
pub(crate) fn unkeyed_reads(
    package: &Package,
    sources: &SourceMap,
    deps: &Deps,
    readers: &[(String, Vec<Held>, FxHashSet<Read>)],
) -> Vec<String> {
    let Some(trace) = &deps.trace else {
        return Vec::new();
    };
    let mut bodies: FxHashMap<DefId, Vec<DefId>> = FxHashMap::default();
    for &def in package.bodies.keys() {
        bodies.entry(owner(package, def)).or_default().push(def);
    }
    let node = |def: DefId| {
        let span = package.def(def).span;
        let file = deps.files.get(&span.file)?;
        let at = file
            .items
            .partition_point(|item| item.0 <= span.lo)
            .checked_sub(1)?;
        (span.hi <= file.items[at].1).then_some(file.base + at as u32)
    };
    // A derived method is what the derive says: who uses one has the type.
    let types: FxHashSet<u32> = (package.iter_defs())
        .filter(|(_, data)| matches!(data.kind, DefKind::Struct | DefKind::Enum))
        .filter_map(|(def, _)| node(def))
        .collect();
    let derived = |kind: DefKind, node: u32| kind == DefKind::AssocFn && types.contains(&node);
    let text_of = |span: Span| {
        (sources.files().get(span.file.0 as usize))
            .and_then(|file| file.text.get(span.lo as usize..span.hi as usize))
            .unwrap_or_default()
    };
    let mut missing = Vec::new();
    for (reader, held, reads) in readers {
        let mut names: FxHashSet<u64> = FxHashSet::default();
        let mut reached: FxHashSet<u32> = FxHashSet::default();
        let mut own: FxHashSet<DefId> = FxHashSet::default();
        let mut calls = HintCalls::default();
        for held in held {
            match *held {
                Held::Item(def) => {
                    own.insert(def);
                    if let Some(node) = node(def) {
                        names.extend(&trace.mentions[node as usize]);
                        reached.insert(node);
                    }
                }
                Held::Body(def) => {
                    own.insert(def);
                    let span = package.def(def).span;
                    let hidden = Hidden::of(package, bodies.get(&def).map_or(&[], Vec::as_slice));
                    calls.casts |= hidden.hints.casts;
                    calls.calls.extend(&hidden.hints.calls);
                    let mut seen = Vec::new();
                    deps.body(
                        span,
                        deps.scopes.chain(package, def),
                        text_of(span).as_bytes(),
                        &hidden,
                        &mut KeyHash::new(),
                        Some(&mut seen),
                    );
                    reached.extend(
                        seen.iter()
                            .filter_map(|name| trace.answering.get(name))
                            .flatten(),
                    );
                    names.extend(seen);
                    reached.extend(node(def));
                }
            }
        }
        let named = |def: DefId| {
            let name = package.def(def).name;
            calls.calls.contains(&name_hash(name.as_str().as_bytes()))
        };
        // A function a call names, or one beside it.
        let hinted = |def: DefId| {
            let beside = (package.def(def).parent).map_or(&[][..], |at| package.children(at));
            named(def) || beside.iter().any(|&other| named(other))
        };
        let mut next: Vec<u32> = reached.iter().copied().collect();
        while let Some(at) = next.pop() {
            next.extend((trace.adj[at as usize].iter()).filter(|&&to| reached.insert(to)));
        }
        for read in reads {
            let what = match *read {
                // The same holds for std's types.
                Read::Method(on, _) if !deps.user(package.def(on).span.file) => continue,
                Read::Name(name) | Read::Method(_, name) => {
                    if names.contains(&name_hash(name.as_str().as_bytes())) {
                        continue;
                    }
                    format!("the name `{name}`")
                }
                Read::Lost(kind) => format!("a kept answer without its reads ({kind})"),
                // Hung on its type, or structure.
                Read::Impl(def) => {
                    if !deps.user(package.def(def).span.file)
                        || node(def).is_none_or(|node| {
                            reached.contains(&node) || trace.coarse.contains(&node)
                        })
                    {
                        continue;
                    }
                    let file = sources.portable(package.def(def).span.file);
                    format!("the impl in {}", file.display())
                }
                Read::Text(def) => {
                    let data = package.def(def);
                    let known = || {
                        node(def).is_none_or(|node| {
                            reached.contains(&node) || trace.coarse.contains(&node)
                        })
                    };
                    if !deps.user(data.span.file)
                        || own.contains(&owner(package, def))
                        || (text_in_item(package, def) && known())
                        || hinted(def)
                    {
                        continue;
                    }
                    format!("the code of `{}`", site_path(package, def))
                }
                Read::Def(def) => {
                    let data = package.def(def);
                    // `try_from_impl` reads the error types' `new` and the consts beside them.
                    let errors = data.kind == DefKind::Const
                        || (data.kind == DefKind::AssocFn && data.name.as_str() == "new");
                    if errors && calls.casts {
                        continue;
                    }
                    // An item without a node is part of the structure, which every key has.
                    if !deps.user(data.span.file)
                        || matches!(data.kind, DefKind::Impl | DefKind::Mod)
                        || own.contains(&owner(package, def))
                        || node(def).is_none_or(|node| {
                            reached.contains(&node)
                                || trace.coarse.contains(&node)
                                || derived(data.kind, node)
                        })
                    {
                        continue;
                    }
                    format!("{} `{}`", data.kind.describe(), site_path(package, def))
                }
            };
            missing.push(format!("{reader} reads {what}"));
        }
    }
    missing.sort_unstable();
    missing
}

/// Whether the code of `def` is in its item's own text, as others read it.
pub(crate) fn text_in_item(package: &Package, def: DefId) -> bool {
    matches!(
        package.def(def).kind,
        DefKind::Const | DefKind::AssocConst | DefKind::Static
    ) || matches!(package.item(def), Some(shiba_hir::ItemKind::Fn(decl)) if decl.is_const)
}

/// `def`'s path, for a message.
pub(crate) fn site_path(package: &Package, def: DefId) -> String {
    let mut names = vec![package.def(def).name.as_str()];
    let mut at = package.def(def).parent;
    while let Some(id) = at {
        names.push(package.def(id).name.as_str());
        at = package.def(id).parent;
    }
    names.reverse();
    names.join("::")
}

/// What a key was made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Held {
    /// The deep key of an item.
    Item(DefId),
    /// The key of a body.
    Body(DefId),
}

/// The hash of what one file's includes read: every path and the hash of the
/// bytes it held, in path order.
#[must_use]
pub fn include_key(pairs: &[(PathBuf, [u8; 32])], anchors: &shiba_span::Anchors) -> [u8; 32] {
    let mut sorted: Vec<(PathBuf, &[u8; 32])> = (pairs.iter())
        .map(|(path, hash)| (anchors.portable(path), hash))
        .collect();
    sorted.sort();
    let mut hasher = KeyHash::new();
    for (path, hash) in sorted {
        hasher.update(path.as_os_str().as_encoded_bytes());
        hasher.update([0xff]);
        hasher.update(hash);
    }
    hasher.finish().0
}

/// A key no other build computes.
pub(crate) fn fresh() -> Key {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let mut hasher = KeyHash::new();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    field(&mut hasher, &nanos.to_le_bytes());
    field(&mut hasher, &std::process::id().to_le_bytes());
    field(
        &mut hasher,
        &COUNT.fetch_add(1, Ordering::Relaxed).to_le_bytes(),
    );
    finish(hasher)
}

/// The definition whose key a body uses: its outermost ancestor with a
/// body, so a closure or an item written inside a body shares that body's key
/// (a nested fn may name a struct declared beside it).
#[must_use]
pub fn owner(package: &Package, def: DefId) -> DefId {
    let mut owner = def;
    let mut current = package.def(def).parent;
    while let Some(id) = current {
        if package.bodies.contains_key(&id) {
            owner = id;
        }
        current = package.def(id).parent;
    }
    owner
}

/// The keys one body has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BodyKey {
    /// What the body checks: its text and what [`Deps`] adds, not where it
    /// sits. An edit above it leaves this key alone, so the body is not
    /// checked again.
    pub check: Key,
    /// What its object embeds: `check` plus the body's start column, and its
    /// start line unless it has a `base`.
    pub object: Key,
    /// For a user body, the key its owner's line base symbol is named
    /// by — its names and column, not its text, path or line — unless another
    /// body in its file shares it. Its panic locations are then lines past
    /// that symbol's, which the locations unit defines.
    pub base: Option<Key>,
    /// What its warnings depend on, which keys its clean or warned record:
    /// `check`, and for a `Mutex` static, whose `W0008` (`mutex_atomic`,
    /// `lazy_flag`) reads every body, the `check` of each user body that
    /// names it or a field of what it holds.
    pub verdict: Key,
    /// For a closure whose owner holds no item, its own text and
    /// place; with what checking it decides (`partial::closure_body_key`),
    /// its object's key in place of its owner's.
    pub own: Option<Key>,
}

/// The last build's [`Deps`] and body keys, kept by a resident so the
/// next build computes only the owners whose text or dependencies changed.
#[derive(Default)]
pub struct KeyCache {
    /// The files the cached graph was made of, by path.
    files: Vec<(PathBuf, FileId, Arc<FileInterface>)>,
    deps: Option<Deps>,
    /// Per path, the last build's owners.
    owners: FxHashMap<PathBuf, OwnerFile>,
    /// The names whose items' deep keys this build changed.
    changed: FxHashSet<u64>,
    /// The owners a build replaced, for the caller to drop off its path.
    pub spent: Vec<Box<dyn Send + Sync>>,
    /// Owners whose key the last build computed rather than took.
    pub computed: usize,
}

impl KeyCache {
    /// Whether an owner file's path ends with `suffix`.
    #[cfg(test)]
    pub(crate) fn has_file(&self, suffix: &str) -> bool {
        self.owners.keys().any(|path| path.ends_with(suffix))
    }
}

/// One file's cached owners and what all of their keys read.
struct OwnerFile {
    text: Arc<str>,
    dep: Arc<DepFile>,
    structure: Key,
    includes: Option<[u8; 32]>,
    /// By the hash of an owner's names and its length.
    owners: FxHashMap<(u64, u32), Vec<Arc<Owned>>>,
}

/// One owner's keys and what they read beyond its text.
struct Owned {
    lo: u32,
    check: Key,
    line: u32,
    col: u32,
    /// Whether its object key leaves the line to its base, and that key.
    based: bool,
    object: Key,
    base: Key,
    /// The deep keys of the items around it.
    around: Key,
    /// The names its words looked up, sorted.
    words: Arc<[u64]>,
    /// [`scoped_key`] of its body.
    scoped: u64,
    /// [`Hidden`] of its bodies.
    hidden: (Vec<u64>, Key),
    /// What its bodies name that the statics read.
    seen: Option<Arc<SeenKeys>>,
    /// Its closures' `own` keys, with what they read besides its text.
    closures: Vec<OwnedClosure>,
}

/// [`Seen`] by the statics' checks, for the statics `statics_key` names.
struct SeenKeys {
    statics_key: Key,
    statics: Vec<Key>,
    fields: Vec<Symbol>,
}

#[derive(Clone, PartialEq, Eq)]
struct OwnedClosure {
    lo: u32,
    hi: u32,
    line: u32,
    col: u32,
    base: Option<Key>,
    around: Key,
    own: Key,
}

/// What the resolved code of an owner's bodies names. The text does not say all of it: the parser
/// writes `x.to_json()` for `json!(x)`, a derive writes whole bodies, a `for` calls `next`.
#[derive(Default)]
struct Hidden {
    hints: HintCalls,
    /// Its methods and the names of its definitions, sorted.
    names: Vec<u64>,
    /// The key of the definitions' paths: a name may come to mean another one.
    targets: Key,
}

impl Hidden {
    fn of(package: &Package, bodies: &[DefId]) -> Hidden {
        let mut walk = HiddenWalk {
            package,
            names: FxHashSet::default(),
            targets: FxHashSet::default(),
            methods: Vec::new(),
            functions: Vec::new(),
            insert: false,
            object: false,
            literal: false,
            casts: false,
        };
        for body in bodies {
            shiba_hir::visit::Visitor::walk_body(&mut walk, &package.bodies[body]);
        }
        let paths = walk.targets.iter().map(|&target| {
            let mut path = site_names(package, target);
            field(&mut path, package.def(target).kind.describe().as_bytes());
            finish(path)
        });
        let targets = sorted_key(paths.collect());
        let mut names: Vec<u64> = walk.names.into_iter().collect();
        names.sort_unstable();
        // An object is built by `insert` or from a literal's pairs, a struct read by a literal.
        let object = [walk.insert, walk.object].contains(&true);
        let mut calls = if object { walk.methods } else { Vec::new() };
        calls.extend(walk.functions.iter().filter(|_| walk.literal));
        calls.sort_unstable();
        calls.dedup();
        let hints = HintCalls {
            calls,
            casts: walk.casts,
        };
        Hidden {
            hints,
            names,
            targets,
        }
    }
}

struct HiddenWalk<'a> {
    package: &'a Package,
    names: FxHashSet<u64>,
    targets: FxHashSet<DefId>,
    /// The names of the methods called without arguments.
    methods: Vec<u64>,
    /// The names of the functions called by path.
    functions: Vec<u64>,
    /// What else it has: a call of an `insert`, a path to an `Object`, a struct literal, `as`.
    insert: bool,
    object: bool,
    literal: bool,
    casts: bool,
}

/// What of a body lets a hint read other items than the code names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct HintCalls {
    /// The names of the functions whose code it may read (`json_derive`), sorted.
    calls: Vec<u64>,
    /// Whether it may read the error types' `new` (`try_from_impl`).
    casts: bool,
}

/// What `W0008` reads of other items: `json_derive` the code of an enum's `as_str` and of the parse
/// functions beside it, `try_from_impl` the `new` of an error type and the consts of its module.
struct HintReads {
    /// Per name, the functions it means that have such code, and those beside them.
    texts: FxHashMap<u64, Vec<DefId>>,
    /// The headers of every `new` and const.
    errors: Key,
}

impl HintReads {
    fn new(package: &Package, sources: &SourceMap, deps: &Deps) -> HintReads {
        let text = |file: FileId, lo: u32, hi: u32| {
            (sources.files().get(file.0 as usize))
                .and_then(|file| file.text.get(lo as usize..hi as usize))
                .unwrap_or_default()
        };
        let mut texts: FxHashMap<u64, Vec<DefId>> = FxHashMap::default();
        let mut errors = Vec::new();
        for (def, data) in package.iter_defs() {
            let span = data.span;
            if !deps.user(span.file) {
                continue;
            }
            let name = data.name.as_str();
            match data.kind {
                DefKind::Fn | DefKind::AssocFn => {
                    let whole = text(span.file, span.lo, span.hi);
                    if whole.contains("match") && whole.contains('"') {
                        texts
                            .entry(name_hash(name.as_bytes()))
                            .or_default()
                            .push(def);
                    }
                }
                _ => {}
            }
            let (from, end) = match data.kind {
                DefKind::Const => (span.lo, '='),
                // From the header of its impl, which names the type.
                DefKind::AssocFn if name == "new" => (
                    data.parent.map_or(span.lo, |at| package.def(at).span.lo),
                    '{',
                ),
                _ => continue,
            };
            let mut hasher = site_names(package, def);
            let head = |lo: u32| text(span.file, lo, span.hi).split(end).next().unwrap_or("");
            field(&mut hasher, head(from).as_bytes());
            field(&mut hasher, head(span.lo).as_bytes());
            errors.push(finish(hasher));
        }
        HintReads {
            texts,
            errors: sorted_key(errors),
        }
    }

    /// Per name, the key of the code a hint may read at a call of it. Those beside a function are
    /// one key per impl, so many impls with a method of one name cost no more than their methods.
    fn keys(&self, package: &Package, check: impl Fn(DefId) -> Option<Key>) -> FxHashMap<u64, Key> {
        let mut beside: FxHashMap<Option<DefId>, Vec<Key>> = FxHashMap::default();
        for &def in self.texts.values().flatten() {
            let group = beside.entry(package.def(def).parent).or_default();
            group.extend(check(def));
        }
        let beside: FxHashMap<Option<DefId>, Key> = (beside.into_iter())
            .map(|(parent, keys)| (parent, sorted_key(keys)))
            .collect();
        (self.texts.iter())
            .map(|(&name, defs)| {
                let groups = defs.iter().map(|&def| beside[&package.def(def).parent]);
                (name, sorted_key(groups.collect()))
            })
            .collect()
    }
}

impl HiddenWalk<'_> {
    fn name(&mut self, name: &str) {
        self.names.insert(name_hash(name.as_bytes()));
    }

    fn target(&mut self, target: DefId) {
        if self.targets.insert(target) {
            let name = self.package.def(target).name.as_str();
            self.object |= name == "Object";
            self.name(name);
        }
    }

    fn res(&mut self, res: &shiba_hir::Res) {
        if let shiba_hir::Res::Def(target) = res {
            self.target(*target);
        }
    }
}

impl<'hir> shiba_hir::visit::Visitor<'hir> for HiddenWalk<'_> {
    fn walk_expr(&mut self, expr: &'hir shiba_hir::HirExpr) {
        use shiba_hir::ExprKind;
        match &expr.kind {
            ExprKind::Res(res, _) => self.res(res),
            ExprKind::StructLit(res, ..) => {
                self.res(res);
                self.literal = true;
            }
            ExprKind::MethodCall(_, name, _, args) => {
                let name = name.name.as_str();
                self.name(name);
                self.insert |= name == "insert";
                if args.is_empty() {
                    self.methods.push(name_hash(name.as_bytes()));
                }
            }
            ExprKind::Call(callee, _) => {
                if let ExprKind::Res(shiba_hir::Res::Def(id), _) = &callee.kind {
                    let name = self.package.def(*id).name.as_str();
                    self.functions.push(name_hash(name.as_bytes()));
                }
            }
            ExprKind::Cast(..) => self.casts = true,
            // Lowering looks these up, a method of the type's own first.
            ExprKind::For(..) => {
                self.name("into_iter");
                self.name("next");
            }
            _ => {}
        }
        shiba_hir::visit::walk::expr(self, expr);
    }

    fn walk_type(&mut self, ty: &'hir shiba_hir::HirType) {
        match &ty.kind {
            shiba_hir::TypeKind::Res(res, _) => self.res(res),
            shiba_hir::TypeKind::Candidates(_, traits) => {
                for &trait_ in traits {
                    self.target(trait_);
                }
            }
            _ => {}
        }
        shiba_hir::visit::walk::ty(self, ty);
    }

    fn walk_trait_ref(&mut self, reference: &'hir shiba_hir::HirTraitRef) {
        self.target(reference.trait_);
        for arg in &reference.args {
            self.walk_type(arg);
        }
    }

    fn walk_pat(&mut self, pat: &'hir shiba_hir::HirPat) {
        use shiba_hir::PatKind;
        if let PatKind::Res(res) | PatKind::TupleStruct(res, _) | PatKind::Struct(res, ..) =
            &pat.kind
        {
            self.res(res);
        }
        shiba_hir::visit::walk::pat(self, pat);
    }
}

/// The hash of an owner's name and its ancestors'.
fn site_id(package: &Package, owner: DefId) -> u64 {
    let mut hasher = FxHasher::default();
    let mut current = Some(owner);
    while let Some(id) = current {
        hasher.write(package.def(id).name.as_str().as_bytes());
        hasher.write_u8(0xff);
        current = package.def(id).parent;
    }
    hasher.finish()
}

/// The names `owner` and its ancestors have, hashed.
fn site_names(package: &Package, owner: DefId) -> KeyHash {
    let mut site = KeyHash::new();
    field(&mut site, package.def(owner).name.as_str().as_bytes());
    let mut parent = package.def(owner).parent;
    while let Some(id) = parent {
        field(&mut site, package.def(id).name.as_str().as_bytes());
        parent = package.def(id).parent;
    }
    site
}

/// One owner's keys as `body_keys` makes them.
struct Made {
    check: Key,
    loc: shiba_span::Loc,
    base: Key,
    /// The cached owner taken, else what this one read.
    old: Option<Arc<Owned>>,
    around: Key,
    words: Option<Arc<[u64]>>,
    site: u64,
    scoped: u64,
    hidden: Hidden,
}

/// Hashes `def` with all its modules: two items of one package may have one name.
fn hash_path(package: &Package, def: DefId, hasher: &mut FxHasher) {
    let mut at = Some(def);
    while let Some(id) = at {
        let data = package.def(id);
        hasher.write(data.name.as_str().as_bytes());
        hasher.write_u8(0);
        at = data.parent;
    }
    hasher.write_u8(1);
}

/// What of `text`, a body, may find through [`shiba_hir::Sees`] besides the dependencies, which
/// the structure has: the packages they export, and the traits they export with a method the
/// text has a word of.
fn sees_key(package: &Package, owner: DefId, text: &str, hasher: &mut FxHasher) {
    if package.sees.is_empty() {
        return;
    }
    let Some(sees) = package.sees.get(&package.package_of(owner)) else {
        return;
    };
    for &id in &sees.through {
        hash_path(package, id, hasher);
    }
    for &id in &sees.traits {
        let mut names = package.children(id).iter().map(|&id| package.def(id).name);
        if names.any(|name| text.contains(name.as_str())) {
            hash_path(package, id, hasher);
        }
    }
}

/// The traits in scope a body's method calls see. A `use` of one binds
/// the trait's name, not the method's, so the body's words miss it.
fn scoped_key(package: &Package, owner: DefId, text: &str) -> u64 {
    let Some(body) = package.bodies.get(&owner) else {
        return 0;
    };
    let mut hasher = FxHasher::default();
    sees_key(package, owner, text, &mut hasher);
    // A file numbers its nodes from its start: counted from the body's own, an edit in an earlier
    // body leaves them.
    let own = body.value.id.0;
    for (id, traits) in &body.scoped {
        hasher.write_u32(id.0.wrapping_sub(own));
        for &trait_ in traits {
            hash_path(package, trait_, &mut hasher);
        }
    }
    hasher.finish()
}

/// The key of every body: its [`owner`]'s file and text, and what [`Deps`]
/// adds, hashed on `threads` threads. The def path is left out: within
/// one structure the span names the def, and `mangle::path` took about 15 ms
/// on the bench whether or not it ran in parallel. With a `cache`, an
/// owner whose text, names, file and dependencies read as they did takes
/// the last build's keys.
#[must_use]
pub fn body_keys(
    package: &Package,
    sources: &SourceMap,
    deps: &Deps,
    threads: usize,
    cache: Option<&mut KeyCache>,
) -> FxHashMap<DefId, BodyKey> {
    // Timed: fingerprinting is a visible share of an edit run.
    let started = crate::timing_on().then(std::time::Instant::now);
    let resident = cache.is_some();
    let keys = body_keys_timed(package, sources, deps, threads, cache);
    if let Some(started) = started {
        let bodies = package.bodies.len();
        eprintln!(
            "body keys {:<8} {:>9.1} ms, {bodies} bodies",
            if resident { "resident" } else { "cold" },
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
    keys
}

/// [`body_keys`], without the timing.
fn body_keys_timed(
    package: &Package,
    sources: &SourceMap,
    deps: &Deps,
    threads: usize,
    cache: Option<&mut KeyCache>,
) -> FxHashMap<DefId, BodyKey> {
    let pairs: Vec<(DefId, DefId)> = package
        .bodies
        .keys()
        .map(|&def| (def, owner(package, def)))
        .collect();
    let mut owners: Vec<DefId> = pairs.iter().map(|&(_, owner)| owner).collect();
    owners.sort_by_key(|def| def.index);
    owners.dedup();
    let mut held: FxHashMap<DefId, Vec<DefId>> = FxHashMap::default();
    for &(def, owner) in &pairs {
        held.entry(owner).or_default().push(def);
    }
    let text_of = |span: Span| {
        let file = sources.files().get(span.file.0 as usize);
        let text = file
            .and_then(|file| file.text.get(span.lo as usize..span.hi as usize))
            .unwrap_or_default();
        (file, text)
    };
    // The names whose items' deep keys changed, and per file the
    // cached owners when what all of them read is unchanged.
    let changed = cache.as_deref().map(|cache| &cache.changed);
    let olds: Vec<Option<&OwnerFile>> = match cache.as_deref() {
        Some(cache) => (sources.files().iter().enumerate())
            .map(|(index, _)| {
                let id = FileId(index as u32);
                let dep = deps.files.get(&id)?;
                cache.owners.get(&sources.portable(id)).filter(|old| {
                    old.structure == deps.structure
                        && old.includes == deps.includes.get(&id).copied()
                        && (Arc::ptr_eq(&old.dep, dep)
                            || (old.dep.std == dep.std
                                && old.dep.place == dep.place
                                && old.dep.uses == dep.uses))
                })
            })
            .collect(),
        None => Vec::new(),
    };
    let caching = cache.is_some();
    let keys: Vec<Made> = crate::parallel_map(threads, &owners, |&owner| {
        let span = package.def(owner).span;
        let (file, text) = text_of(span);
        let loc = sources.lookup(span);
        let (site, around) = if caching {
            (site_id(package, owner), deps.around_key(span))
        } else {
            (0, Key::default())
        };
        let scoped = scoped_key(package, owner, text);
        let hidden = if deps.user(span.file) {
            Hidden::of(package, &held[&owner])
        } else {
            Hidden::default()
        };
        let found = olds
            .get(span.file.0 as usize)
            .copied()
            .flatten()
            .and_then(|old| {
                let same_text = file.is_some_and(|file| Arc::ptr_eq(&old.text, &file.text));
                old.owners
                    .get(&(site, span.hi - span.lo))?
                    .iter()
                    .find(|owned| {
                        ((same_text && owned.lo == span.lo)
                            || old
                                .text
                                .get(owned.lo as usize..owned.lo as usize + text.len())
                                == Some(text))
                            && owned.around == around
                            && owned.scoped == scoped
                            && owned.hidden.1 == hidden.targets
                            && owned.hidden.0 == hidden.names
                            && changed.is_none_or(|changed| {
                                changed.is_empty()
                                    || !owned.words.iter().any(|w| changed.contains(w))
                            })
                    })
            });
        if let Some(owned) = found {
            let base = if owned.col == loc.col {
                owned.base
            } else {
                let mut base = site_names(package, owner);
                field(&mut base, &loc.col.to_le_bytes());
                finish(base)
            };
            return Made {
                check: owned.check,
                loc,
                base,
                old: Some(Arc::clone(owned)),
                around,
                words: None,
                site,
                scoped,
                hidden,
            };
        }
        let mut hasher = KeyHash::new();
        let portable = sources.portable(span.file);
        let path = portable.as_os_str().as_encoded_bytes();
        field(&mut hasher, path);
        // The names keep two bodies with the same text apart — `impl A` and
        // `impl B` may both hold `fn new` with one body — while where the
        // body sits does not, which is what lets an edit above it leave it
        // checked.
        let mut site_hash = site_names(package, owner);
        // A line base is named by the names and column, not the text,
        // so an edit inside the body keeps the locations unit.
        let mut base = site_hash.clone();
        field(&mut base, &loc.col.to_le_bytes());
        field(&mut site_hash, text.as_bytes());
        hasher.update(finish(site_hash).0);
        field(&mut hasher, &scoped.to_le_bytes());
        let mut words = caching.then(Vec::new);
        let chain = deps.scopes.chain(package, owner);
        deps.body(
            span,
            chain,
            text.as_bytes(),
            &hidden,
            &mut hasher,
            words.as_mut(),
        );
        let words = words.map(|mut words| {
            words.sort_unstable();
            words.dedup();
            Arc::from(words)
        });
        Made {
            check: finish(hasher),
            loc,
            base: finish(base),
            old: None,
            around,
            words,
            site,
            scoped,
            hidden,
        }
    });
    let at = |def: DefId| {
        owners
            .binary_search_by_key(&def.index, |owner| owner.index)
            .expect("an owner")
    };
    let user = |owner: &DefId| deps.user(package.def(*owner).span.file);
    // The column stays in every object key (a same-line edit before
    // the body moves it); the line only where no line base stands in for it.
    let file_of = |owner: &DefId| package.def(*owner).span.file;
    let mut seen: FxHashMap<(FileId, Key), usize> = FxHashMap::default();
    for (owner, made) in owners.iter().zip(&keys) {
        if user(owner) {
            *seen.entry((file_of(owner), made.base)).or_default() += 1;
        }
    }
    let mut by_owner: FxHashMap<DefId, BodyKey> = owners
        .iter()
        .zip(&keys)
        .map(|(owner, made)| {
            let based = user(owner) && seen.get(&(file_of(owner), made.base)) == Some(&1);
            let object = match &made.old {
                Some(old)
                    if old.based == based
                        && old.col == made.loc.col
                        && (based || old.line == made.loc.line) =>
                {
                    old.object
                }
                _ => {
                    let mut object = KeyHash::new();
                    object.update(made.check.0);
                    if !based {
                        field(&mut object, &made.loc.line.to_le_bytes());
                    }
                    field(&mut object, &made.loc.col.to_le_bytes());
                    finish(object)
                }
            };
            let key = BodyKey {
                check: made.check,
                object,
                base: based.then_some(made.base),
                verdict: made.check,
                own: None,
            };
            (*owner, key)
        })
        .collect();
    // A static whose type is `Mutex` (renamed or not) or an alias may be one.
    let reads_all: Vec<DefId> = owners
        .iter()
        .copied()
        .filter(|owner| {
            // Most owners are not statics; a Vec index answers that
            // without a hash lookup per owner. `extern` statics lower to an
            // `ItemKind::Static` too, so `ExternStatic` counts as before.
            if !matches!(
                package.def(*owner).kind,
                DefKind::Static | DefKind::ExternStatic
            ) {
                return false;
            }
            let Some(shiba_hir::ItemKind::Static(decl)) = package.item(*owner) else {
                return false;
            };
            let shiba_hir::TypeKind::Res(shiba_hir::Res::Def(ty), _) = &decl.ty.kind else {
                return false;
            };
            user(owner)
                && ((!deps.user(package.def(*ty).span.file)
                    && package.def(*ty).name.as_str() == "Mutex")
                    || matches!(package.item(*ty), Some(shiba_hir::ItemKind::TypeAlias(_))))
        })
        .collect();
    // What each user owner names, by the statics' checks, kept per
    // owner while the statics are the same.
    let statics_key = set_key(&[], reads_all.iter().map(|s| &by_owner[s].check));
    let mut stable_seen: Vec<Option<Arc<SeenKeys>>> = (keys.iter())
        .map(|made| made.old.as_ref().and_then(|old| old.seen.clone()))
        .collect();
    if !reads_all.is_empty() {
        // The bodies a static's idiom reads: those whose HIR names it, through
        // any import or re-export, and for `lazy_flag` those that name a field
        // of what it holds (`None`: unknown, every body).
        let held: Vec<Option<FxHashSet<Symbol>>> = reads_all
            .iter()
            .map(|&owner| match package.item(owner) {
                Some(shiba_hir::ItemKind::Static(decl)) => held_fields(package, &decl.ty, 0),
                _ => None,
            })
            .collect();
        let statics: FxHashSet<DefId> = reads_all.iter().copied().collect();
        let stale: Vec<bool> = (owners.iter().zip(&stable_seen))
            .map(|(owner, seen)| {
                user(owner)
                    && seen
                        .as_ref()
                        .is_none_or(|seen| seen.statics_key != statics_key)
            })
            .collect();
        // The walk over stale bodies runs on the threads; a result is
        // merged per owner, since an owner's closures own more bodies.
        let todo: Vec<(DefId, usize)> = pairs
            .iter()
            .copied()
            .filter(|&(_, owner)| stale[at(owner)])
            .map(|(def, owner)| (def, at(owner)))
            .collect();
        let walked = crate::parallel_map(threads, &todo, |&(def, index)| {
            let mut entry = Seen::default();
            let mut walk = SeenWalk(&statics, &mut entry);
            shiba_hir::visit::Visitor::walk_expr(&mut walk, &package.bodies[&def].value);
            (index, entry)
        });
        let mut seen: FxHashMap<usize, Seen> = FxHashMap::default();
        for (index, found) in walked {
            let entry = seen.entry(index).or_default();
            entry.statics.extend(found.statics);
            entry.fields.extend(found.fields);
        }
        for (index, found) in seen {
            let mut checks: Vec<Key> = found.statics.iter().map(|s| by_owner[s].check).collect();
            checks.sort_unstable();
            let mut fields: Vec<Symbol> = found.fields.into_iter().collect();
            fields.sort_unstable();
            stable_seen[index] = Some(Arc::new(SeenKeys {
                statics_key,
                statics: checks,
                fields,
            }));
        }
        for (static_, held) in reads_all.iter().zip(&held) {
            let check = by_owner[static_].check;
            let mut all: Vec<Key> = (owners.iter().zip(&stable_seen))
                .filter(|&(&other, found)| {
                    other != *static_
                        && user(&other)
                        && match found {
                            Some(found) => {
                                found.statics.binary_search(&check).is_ok()
                                    || held.as_ref().is_none_or(|held| {
                                        found.fields.iter().any(|field| held.contains(field))
                                    })
                            }
                            None => held.is_none(),
                        }
                })
                .map(|(other, _)| by_owner[other].check)
                .collect();
            all.sort_unstable();
            let key = by_owner.get_mut(static_).expect("an owner");
            let mut hasher = KeyHash::new();
            hasher.update(key.check.0);
            for other in &all {
                hasher.update(other.0);
            }
            key.verdict = finish(hasher);
        }
    }
    // Some hints read other items than the code names.
    let hints = HintReads::new(package, sources, deps);
    let texts = hints.keys(package, |def| by_owner.get(&def).map(|key| key.check));
    for (owner, made) in owners.iter().zip(&keys) {
        let mut read: Vec<Key> = (made.hidden.hints.calls.iter())
            .filter_map(|name| texts.get(name).copied())
            .collect();
        read.extend(made.hidden.hints.casts.then_some(hints.errors));
        if !read.is_empty() && user(owner) {
            let key = by_owner.get_mut(owner).expect("an owner");
            key.verdict = chain_key([key.verdict, sorted_key(read)]);
        }
    }
    // A closure's text, file and place in its owner's line base (or
    // its line), unless an item in the owner may be what it names.
    let mut closures: Vec<Vec<OwnedClosure>> = vec![Vec::new(); owners.len()];
    let own: FxHashMap<DefId, Key> = pairs
        .iter()
        .filter(|&&(def, owner)| {
            package.def(def).kind == DefKind::Closure && !holds_items(package, owner)
        })
        .map(|&(def, owner)| {
            let span = package.def(def).span;
            let (_, text) = text_of(span);
            let at_loc = sources.lookup(span);
            let key = by_owner[&owner];
            let line = match key.base {
                Some(_) => at_loc.line - sources.lookup(package.def(owner).span).line,
                None => at_loc.line,
            };
            let index = at(owner);
            let made = &keys[index];
            let lo = span.lo - package.def(owner).span.lo;
            let mut entry = OwnedClosure {
                lo,
                hi: span.hi - package.def(owner).span.lo,
                line,
                col: at_loc.col,
                base: key.base,
                around: if caching {
                    deps.around_key(span)
                } else {
                    Key::default()
                },
                own: Key::default(),
            };
            let cached = made.old.as_ref().and_then(|old| {
                old.closures.iter().find(|old| {
                    OwnedClosure {
                        own: old.own,
                        ..entry.clone()
                    } == **old
                })
            });
            if let Some(old) = cached {
                entry.own = old.own;
            } else {
                let mut hasher = KeyHash::new();
                let portable = sources.portable(span.file);
                field(&mut hasher, portable.as_os_str().as_encoded_bytes());
                field(&mut hasher, text.as_bytes());
                if let Some(base) = key.base {
                    hasher.update(base.0);
                }
                field(&mut hasher, &line.to_le_bytes());
                field(&mut hasher, &at_loc.col.to_le_bytes());
                let chain = deps.scopes.chain(package, owner);
                deps.body(
                    span,
                    chain,
                    text.as_bytes(),
                    &made.hidden,
                    &mut hasher,
                    None,
                );
                entry.own = finish(hasher);
            }
            let own = entry.own;
            if caching {
                closures[index].push(entry);
            }
            (def, own)
        })
        .collect();
    if let Some(cache) = cache {
        cache.computed = keys.iter().filter(|made| made.old.is_none()).count();
        let mut files: Vec<Option<OwnerFile>> = sources.files().iter().map(|_| None).collect();
        for (((owner, made), seen), mut closures) in
            owners.iter().zip(keys).zip(stable_seen).zip(closures)
        {
            let span = package.def(*owner).span;
            let (Some(file), Some(dep)) = (
                sources.files().get(span.file.0 as usize),
                deps.files.get(&span.file),
            ) else {
                continue;
            };
            closures.sort_unstable_by_key(|closure| (closure.lo, closure.hi));
            let key = &by_owner[owner];
            let based = key.base.is_some();
            let same_seen = |old: &Owned| match (&old.seen, &seen) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (a, b) => a.is_none() && b.is_none(),
            };
            let owned = match made.old {
                Some(old)
                    if old.lo == span.lo
                        && old.line == made.loc.line
                        && old.col == made.loc.col
                        && old.based == based
                        && same_seen(&old)
                        && old.closures == closures =>
                {
                    old
                }
                old => Arc::new(Owned {
                    lo: span.lo,
                    check: made.check,
                    line: made.loc.line,
                    col: made.loc.col,
                    based,
                    object: key.object,
                    base: made.base,
                    around: made.around,
                    words: made
                        .words
                        .or_else(|| old.map(|old| Arc::clone(&old.words)))
                        .unwrap_or_default(),
                    scoped: made.scoped,
                    hidden: (made.hidden.names, made.hidden.targets),
                    seen,
                    closures,
                }),
            };
            let entry = files[span.file.0 as usize].get_or_insert_with(|| OwnerFile {
                text: Arc::clone(&file.text),
                dep: Arc::clone(dep),
                structure: deps.structure,
                includes: deps.includes.get(&span.file).copied(),
                owners: FxHashMap::default(),
            });
            entry
                .owners
                .entry((made.site, span.hi - span.lo))
                .or_default()
                .push(owned);
        }
        let files = (files.into_iter().zip(sources.files()))
            .enumerate()
            .filter_map(|(index, (owners, _))| {
                Some((sources.portable(FileId(index as u32)), owners?))
            })
            .collect();
        let spent = std::mem::replace(&mut cache.owners, files);
        cache.spent.push(Box::new(spent));
    }
    pairs
        .into_iter()
        .map(|(def, owner)| {
            let key = BodyKey {
                own: own.get(&def).copied(),
                ..by_owner[&owner]
            };
            (def, key)
        })
        .collect()
}

/// Digests of `deps` and `bodies`, and of the same computed afresh.
#[cfg(test)]
pub(crate) fn fresh_digests<'a>(
    package: &Package,
    sources: &SourceMap,
    files: impl IntoIterator<Item = (FileId, PathBuf, &'a FileInterface)>,
    deps: &Deps,
    bodies: &FxHashMap<DefId, BodyKey>,
) -> (String, String) {
    fn digest(package: &Package, deps: &Deps, bodies: &FxHashMap<DefId, BodyKey>) -> String {
        let mut files: Vec<_> = deps.files.iter().collect();
        files.sort_by_key(|(id, _)| id.0);
        let files: Vec<_> = (files.into_iter())
            .map(|(id, file)| {
                let mut uses: Vec<_> = file.uses.iter().collect();
                uses.sort_by_key(|(name, _)| **name);
                (id.0, file.std, uses, &file.decls, &file.items)
            })
            .collect();
        let mut names: Vec<_> = deps.names.iter().collect();
        names.sort_by_key(|(name, _)| **name);
        let mut includes: Vec<_> = deps
            .includes
            .iter()
            .map(|(id, hash)| (id.0, hash))
            .collect();
        includes.sort_unstable();
        let mut bodies: Vec<_> = bodies.iter().collect();
        bodies.sort_by_key(|(def, _)| def.index);
        let lines = |items: Vec<String>| items.join("\n");
        [
            format!("{:?} {:?} {includes:?}", deps.structure, deps.surface),
            lines(files.iter().map(|file| format!("{file:?}")).collect()),
            lines(names.iter().map(|name| format!("{name:?}")).collect()),
            lines(
                bodies
                    .iter()
                    .map(|body| format!("{} {body:?}", package.def(*body.0).name.as_str()))
                    .collect(),
            ),
        ]
        .join("\n")
    }
    let fresh = Deps::new(files, Arc::clone(&deps.scopes), deps.includes.clone());
    let fresh_bodies = body_keys(package, sources, &fresh, 2, None);
    (
        digest(package, deps, bodies),
        digest(package, &fresh, &fresh_bodies),
    )
}

/// Whether a body defines an item (a nested fn, struct, const…),
/// which its closures may name: their own text does not say what it is.
fn holds_items(package: &Package, def: DefId) -> bool {
    package.children(def).iter().any(|&kid| {
        !matches!(
            package.def(kid).kind,
            DefKind::Closure | DefKind::TypeParam | DefKind::ConstParam
        ) || holds_items(package, kid)
    })
}

/// What a body names that a static's `W0008` reads.
#[derive(Default)]
struct Seen {
    statics: FxHashSet<DefId>,
    fields: FxHashSet<Symbol>,
}

struct SeenWalk<'a>(&'a FxHashSet<DefId>, &'a mut Seen);

impl<'hir> shiba_hir::visit::Visitor<'hir> for SeenWalk<'_> {
    fn walk_expr(&mut self, expr: &'hir shiba_hir::HirExpr) {
        match &expr.kind {
            shiba_hir::ExprKind::Res(shiba_hir::Res::Def(id), _) if self.0.contains(id) => {
                self.1.statics.insert(*id);
            }
            shiba_hir::ExprKind::Field(_, name) => {
                self.1.fields.insert(name.name);
            }
            _ => {}
        }
        shiba_hir::visit::walk::expr(self, expr);
    }
}

/// The field names of what the `Mutex<T>` typed `ty` holds; `None` when
/// unknown.
fn held_fields(
    package: &Package,
    ty: &shiba_hir::HirType,
    depth: u32,
) -> Option<FxHashSet<Symbol>> {
    use shiba_hir::{ItemKind, Res, TypeKind};
    let TypeKind::Res(Res::Def(id), args) = &ty.kind else {
        return Some(FxHashSet::default());
    };
    match package.item(*id) {
        Some(ItemKind::TypeAlias(alias)) if depth < 16 => {
            held_fields(package, alias.ty.as_ref()?, depth + 1)
        }
        Some(ItemKind::TypeAlias(_)) | None => None,
        Some(_) => {
            let mut all = FxHashSet::default();
            for arg in args {
                all.extend(fields_of(package, arg, depth)?);
            }
            Some(all)
        }
    }
}

/// The field names of the struct or enum `ty` names.
fn fields_of(package: &Package, ty: &shiba_hir::HirType, depth: u32) -> Option<FxHashSet<Symbol>> {
    use shiba_hir::{ItemKind, Res, TypeKind};
    let TypeKind::Res(Res::Def(id), _) = &ty.kind else {
        return Some(FxHashSet::default());
    };
    match package.item(*id) {
        Some(ItemKind::Struct(def)) => Some(def.fields.iter().map(|field| field.name).collect()),
        Some(ItemKind::Enum(def)) => Some(
            def.variants
                .iter()
                .flat_map(|variant| variant.fields.iter().map(|field| field.name))
                .collect(),
        ),
        Some(ItemKind::TypeAlias(alias)) if depth < 16 => {
            fields_of(package, alias.ty.as_ref()?, depth + 1)
        }
        Some(ItemKind::TypeAlias(_)) | None => None,
        Some(_) => Some(FxHashSet::default()),
    }
}

/// `key` named by `path` too.
#[must_use]
pub fn named(key: Key, path: &Path) -> Key {
    let mut hasher = KeyHash::new();
    hasher.update(key.0);
    field(&mut hasher, path.as_os_str().as_encoded_bytes());
    finish(hasher)
}

/// The key of the locations unit: the build's global key and every
/// line base with its line.
#[must_use]
pub fn lines_key(global: Key, bases: &[(String, u32)]) -> Key {
    let mut hasher = KeyHash::new();
    hasher.update(global.0);
    field(&mut hasher, b"lines");
    for (symbol, line) in bases {
        field(&mut hasher, symbol.as_bytes());
        field(&mut hasher, &line.to_le_bytes());
    }
    finish(hasher)
}

/// What the last incremental build recorded, in `<out>/.incremental/manifest.json`.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub global: Key,
    pub interface: Key,
    /// The body keys checked clean.
    pub clean: BTreeSet<Key>,
    /// The body keys the last mono reached, checked ahead of it next time.
    pub reachable: BTreeSet<Key>,
    /// How many instances mono reached. Two of them can share a def, and two
    /// defs can share a key, so this is the count `checked` is comparable
    /// with, not `reachable.len()`.
    #[serde(default)]
    pub reachable_count: usize,
    /// Codegen units: unit name to its key and object file name under `cgu/`.
    pub cgus: BTreeMap<String, (Key, String)>,
    /// The link stamp of the last output.
    pub link: Option<Key>,
    /// The stamp of the tree the last build read, when it was safe to
    /// record one; a build whose tree still matches needs no work at all.
    pub tree: Option<Key>,
    /// The last build reported nothing at all, warnings included, so a
    /// fast-path build can never hide a diagnostic.
    pub quiet: bool,
    /// Whether the build that wrote this manifest showed its warnings to
    /// the reader. The next build folds a replayed warning into a count because the
    /// reader has seen it; a `--errors-only` build withholds them, so the
    /// next build must print them instead. `true` when a manifest lacks the
    /// field.
    #[serde(default = "shown_by_default")]
    pub warnings_shown: bool,
    /// The output file and the stamp it had, for an emit that writes one.
    pub output: Option<(PathBuf, Key)>,
    /// For an object emit, every object written and its stamp.
    #[serde(default)]
    pub objects: Vec<(PathBuf, Key)>,
    /// The files `include_bytes`/`include_str` read: the tree stamp
    /// covers them, so a fast-path build must read the same list.
    #[serde(default)]
    pub included: Vec<PathBuf>,
    /// The bodies checked with warnings only: the key, where the body
    /// starts within its [`owner`] (which shares the key), and the warnings,
    /// their spans relative to the owner's start. Sorted.
    /// Shared, so a replayed body's warnings are not copied.
    #[serde(default)]
    pub warned: Vec<(Key, u32, Arc<Vec<StoredDiagnostic>>)>,
    /// See [`Searches`].
    pub searches: Vec<(Key, Vec<Key>)>,
    /// How large a type of the bodies recorded clean may be.
    #[serde(default)]
    pub widest: Widest,
    /// The bodies whose types were all found small enough ([`Keys::of_all`]).
    #[serde(default)]
    pub sizes: Option<Key>,
    /// In memory only, so a manifest read from disk has none.
    #[serde(skip)]
    pub verdicts: Verdicts,
}

/// How large a type of some bodies may be.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Widest {
    /// The largest length or const argument, or the size of a type too large to tell.
    pub size: u64,
    /// For the arrays in generic functions, by how many of their lengths are not known there:
    /// the most elements that the known ones make. How large such an array gets is for the
    /// callers to say, which may be new when this body is not looked at.
    pub open: Vec<u64>,
}

impl Widest {
    /// Note an array with `open` lengths not known, whose others make `count` elements.
    pub fn note_open(&mut self, open: usize, count: u64) {
        if self.open.len() <= open {
            self.open.resize(open + 1, 0);
        }
        self.open[open] = self.open[open].max(count);
    }

    /// The most elements of such an array when no length is more than `longest`.
    pub fn elements(&self, longest: u64) -> u64 {
        let of = |(open, count): (usize, &u64)| {
            count.saturating_mul(longest.saturating_pow(u32::try_from(open).unwrap_or(u32::MAX)))
        };
        self.open.iter().enumerate().map(of).max().unwrap_or(0)
    }
}

/// The build that made a manifest, for the next build of the same
/// resident: where each body sat and its verdict key, and the keys it left
/// dirty or warned. A key the last build held is clean now unless dirty or
/// warned, so a body whose key is unchanged needs no lookup in `clean`.
#[derive(Default, Clone)]
pub struct Verdicts(pub Option<Arc<VerdictMemo>>);

/// Not the manifest's content: two manifests that differ only here are equal.
impl PartialEq for Verdicts {
    fn eq(&self, _: &Verdicts) -> bool {
        true
    }
}

impl std::fmt::Debug for Verdicts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self.0.as_ref().map_or(0, |memo| memo.bodies.len());
        write!(f, "Verdicts({len})")
    }
}

/// See [`Verdicts`].
#[derive(Default)]
pub struct VerdictMemo {
    /// The build that made it; an entry of an older build is stale.
    pub generation: u64,
    /// By (file, start): the body's verdict key and the last build that
    /// held it there.
    pub bodies: FxHashMap<(u32, u32), (Key, AtomicU64)>,
    /// The keys `record_clean` left out of `clean` for a diagnostic or an
    /// unchecked body.
    pub dirty: FxHashSet<Key>,
    /// The keys `warned` holds.
    pub warned: FxHashSet<Key>,
}

/// A [`Manifest::read_ahead`] not yet taken: its directory and its read.
type Ahead = Option<(PathBuf, std::thread::JoinHandle<Option<Manifest>>)>;
static AHEAD: std::sync::Mutex<Ahead> = std::sync::Mutex::new(None);

impl Manifest {
    /// An empty manifest for these keys.
    #[must_use]
    pub fn new(global: Key, interface: Key) -> Manifest {
        Manifest {
            format: CACHE_FORMAT,
            global,
            interface,
            ..Manifest::default()
        }
    }

    /// The cache directory below `out_dir`.
    #[must_use]
    pub fn dir(out_dir: &Path) -> PathBuf {
        out_dir.join(shiba_pkg::out::INCREMENTAL)
    }

    /// The manifest in `dir`; `None` when it is missing, unreadable, corrupt
    /// or of another format, or the cache is not [`usable`], which means a
    /// clean build.
    #[must_use]
    pub fn load(dir: &Path) -> Option<Manifest> {
        let ahead = crate::lock(&AHEAD).take();
        match ahead {
            Some((at, ahead)) if at == dir => ahead.join().ok().flatten(),
            _ => Self::read(dir),
        }
    }

    /// Start [`Manifest::load`] of `dir` on a thread; the next load of
    /// `dir` takes its answer unless a store came between.
    pub fn read_ahead(dir: &Path) {
        let at = dir.to_path_buf();
        let read = move || Self::read(&at);
        if let Ok(ahead) = std::thread::Builder::new().spawn(read) {
            *crate::lock(&AHEAD) = Some((dir.to_path_buf(), ahead));
        }
    }

    fn read(dir: &Path) -> Option<Manifest> {
        let path = dir.join("manifest.json");
        if !usable(dir) || !fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        let text = fs::read(path).ok()?;
        let manifest: Manifest = serde_json::from_slice(&text).ok()?;
        (manifest.format == CACHE_FORMAT).then_some(manifest)
    }

    /// Writes the manifest to a temporary name and renames it into place.
    pub fn store(&self, dir: &Path) -> io::Result<()> {
        if !usable(dir) {
            return Err(unusable(dir));
        }
        fs::create_dir_all(dir)?;
        crate::lock(&AHEAD).take();
        let text = serde_json::to_vec(self).map_err(io::Error::other)?;
        replace(&dir.join("manifest.json"), &text)
    }

    /// Writes one unit's object as `dir/cgu/<name>`, through a temporary
    /// name, and returns its path.
    pub fn store_object(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
        if !usable(dir) {
            return Err(unusable(dir));
        }
        let cgu = dir.join("cgu");
        fs::create_dir_all(&cgu)?;
        let path = cgu.join(name);
        // Content-keyed: identical bytes already there are left alone.
        let same = fs::symlink_metadata(&path)
            .is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64)
            && fs::read(&path).is_ok_and(|old| old == bytes);
        if !same {
            replace(&path, bytes)?;
        }
        Ok(path)
    }

    /// Deletes the objects under `dir/cgu` the manifest no longer names:
    /// regular files named `<key>.o` only, and nothing when the cache is
    /// not [`usable`].
    pub fn gc(&self, dir: &Path) -> io::Result<()> {
        if !usable(dir) {
            return Err(unusable(dir));
        }
        let entries = match fs::read_dir(dir.join("cgu")) {
            Ok(entries) => entries,
            Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(why) => return Err(why),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let kept = self.cgus.values().any(|(_, object)| **object == *name);
            let object = name.to_str().is_some_and(|name| {
                name.strip_suffix(".o").is_some_and(|stem| {
                    stem.len() == 64 && stem.bytes().all(|b| b.is_ascii_hexdigit())
                })
            });
            let file = fs::symlink_metadata(entry.path()).is_ok_and(|meta| meta.is_file());
            if object && file && !kept {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

/// Whether `path` is a real directory or absent: not a symlink or a file.
fn real_dir_or_absent(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => meta.is_dir(),
        Err(why) => why.kind() == io::ErrorKind::NotFound,
    }
}

/// Whether the cache in `dir` may be read and written: `dir` and its `cgu`
/// are real directories or absent, so a planted symlink (CWE-59) disables
/// the cache instead of redirecting a write or a delete.
#[must_use]
pub fn usable(dir: &Path) -> bool {
    real_dir_or_absent(dir) && real_dir_or_absent(&dir.join("cgu"))
}

fn unusable(dir: &Path) -> io::Error {
    io::Error::other(format!("{}: not a real directory", dir.display()))
}

/// Writes `bytes` to a fresh temporary file beside `path`, created with
/// `create_new` under a pid/time/counter name, and renames it over `path`.
pub(crate) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(
        ".{}.{nanos}.{}.tmp",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    let temp = PathBuf::from(temp);
    if let Err(why) = write_new(&temp, bytes) {
        let _ = fs::remove_file(&temp);
        return Err(why);
    }
    fs::rename(&temp, path)
}

/// The key of one codegen unit: `global`, `interface`, whether it is built
/// for a program, and each item's symbol with the body keys it depends on.
#[must_use]
pub fn unit_key(
    global: Key,
    interface: Key,
    program: bool,
    mut items: Vec<(String, Vec<Key>)>,
) -> Key {
    items.sort();
    let mut hasher = KeyHash::new();
    hasher.update(global.0);
    hasher.update(interface.0);
    hasher.update([u8::from(program)]);
    for (symbol, keys) in items {
        field(&mut hasher, symbol.as_bytes());
        field(&mut hasher, &(keys.len() as u64).to_le_bytes());
        for key in keys {
            hasher.update(key.0);
        }
    }
    finish(hasher)
}

/// A file's size and mtime in nanoseconds, zeros when it cannot be read.
fn file_stamp(hasher: &mut KeyHash, path: &Path) {
    let meta = fs::metadata(path).ok();
    let mtime = meta
        .as_ref()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_nanos());
    field(hasher, path.as_os_str().as_encoded_bytes());
    field(hasher, &meta.map_or(0, |meta| meta.len()).to_le_bytes());
    field(hasher, &mtime.to_le_bytes());
}

/// What a link reads (docs/architecture.md, Incremental builds): the unit objects in link order
/// (content-keyed, so the path names the bytes), the other objects by path,
/// size and mtime, the libraries, kind, emit, target, output path, the
/// runtime archive and the linker's environment. `None` when the archive
/// cannot be found, so the link runs and reports it.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn link_stamp(
    units: &[PathBuf],
    others: &[PathBuf],
    libs: &[String],
    kind: shiba_link::OutputKind,
    emit: crate::Emit,
    target: &target_lexicon::Triple,
    output: &Path,
    strip: &str,
) -> Option<Key> {
    let archive = if shiba_link::is_host(target) {
        shiba_link::runtime_archive()
    } else {
        shiba_link::cross_archive(target)
    }?;
    let mut hasher = KeyHash::new();
    field(&mut hasher, &CACHE_FORMAT.to_le_bytes());
    field(&mut hasher, &(units.len() as u64).to_le_bytes());
    for unit in units {
        field(&mut hasher, unit.as_os_str().as_encoded_bytes());
    }
    field(&mut hasher, &(others.len() as u64).to_le_bytes());
    for other in others {
        file_stamp(&mut hasher, other);
    }
    field(&mut hasher, &(libs.len() as u64).to_le_bytes());
    for lib in libs {
        field(&mut hasher, lib.as_bytes());
    }
    field(
        &mut hasher,
        format!("{kind:?} {emit:?} {target} {strip}").as_bytes(),
    );
    field(&mut hasher, output.as_os_str().as_encoded_bytes());
    file_stamp(&mut hasher, &archive);
    field(&mut hasher, &[u8::from(shiba_link::sanitize())]);
    for var in [
        "SHIBA_CC".to_string(),
        shiba_link::target_cc_env(target),
        "MACOSX_DEPLOYMENT_TARGET".to_string(),
    ] {
        let value = std::env::var_os(var).unwrap_or_default();
        field(&mut hasher, value.as_encoded_bytes());
    }
    Some(finish(hasher))
}

/// `stamp` bound to the output the link wrote: its size and mtime, so an
/// output replaced by another build or touched misses. `None` when the
/// output is not a regular file.
#[must_use]
pub fn output_stamp(stamp: Key, output: &Path) -> Option<Key> {
    if !fs::symlink_metadata(output).is_ok_and(|meta| meta.is_file()) {
        return None;
    }
    let mut hasher = KeyHash::new();
    hasher.update(stamp.0);
    file_stamp(&mut hasher, output);
    Some(finish(hasher))
}

/// Writes a file that must not exist yet, so a symlink there is not followed.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)
}

/// The keys one build computed.
pub struct Keys {
    pub global: Key,
    /// [`shared_global`], when the object store is on.
    pub shared: Option<Key>,
    /// [`Deps::structure`]: what invalidates everything.
    pub interface: Key,
    pub bodies: FxHashMap<DefId, BodyKey>,
    pub deps: Deps,
    /// See [`Searches`].
    pub(crate) searches: Searches,
}

/// The traits whose impls decided a type no text names, as `Shape::new()` has the one type with
/// an impl of `Shape`. Only the check of a body tells, so its key is made again after it, and the
/// next build starts from what the manifest kept.
#[derive(Default)]
pub(crate) struct Searches {
    /// By the check key without them, by [`path_key`]: the traits, and the functions whose
    /// `-> impl Trait` the body holds, as what those searched is behind it.
    of: BTreeMap<Key, BTreeSet<Key>>,
    /// The keys without them, of the bodies that have any.
    plain: FxHashMap<DefId, BodyKey>,
    /// The traits of those bodies, their functions' included.
    traits: FxHashMap<DefId, BTreeSet<Key>>,
}

/// A trait's or a function's name for the manifest.
fn path_key(package: &Package, def: DefId) -> Key {
    content_key(site_path(package, def).as_bytes())
}

/// The struct or enum impl `id` is for, behind references.
fn implementor(ctxt: &GlobalCtxt<'_>, id: DefId) -> Option<DefId> {
    let mut ty = ctxt.impl_trait_ref(id)?.self_ty;
    loop {
        match *ctxt.tcx().kind_ref(ty) {
            TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => ty = inner,
            TyKind::Adt(def, _) => return Some(def),
            _ => return None,
        }
    }
}

impl Keys {
    /// The user's impls of `trait_` and the types they are for.
    fn impls<'a>(
        &'a self,
        ctxt: &'a GlobalCtxt<'_>,
        package: &'a Package,
        trait_: DefId,
    ) -> impl Iterator<Item = (DefId, Option<DefId>)> + 'a {
        (ctxt.impls_of_trait(trait_).iter())
            .filter(|&&id| self.deps.user(package.def(id).span.file))
            .map(|&id| (id, implementor(ctxt, id)))
    }

    /// The items a body's searches put into its key, for `SHIBA_MONO_VERIFY`.
    pub(crate) fn searched_items(
        &self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        body: DefId,
    ) -> Vec<Held> {
        let Some(traits) = self.searches.traits.get(&body) else {
            return Vec::new();
        };
        (ctxt.implemented_traits())
            .filter(|&(trait_, _)| traits.contains(&path_key(package, trait_)))
            .flat_map(|(trait_, _)| self.impls(ctxt, package, trait_))
            .flat_map(|(id, on)| [Some(id), on])
            .flatten()
            .map(Held::Item)
            .collect()
    }

    /// Whether what `def` is, a trait or a function that returns `impl Trait`, may depend on an impl
    /// of the user's: std's functions do not, unless an impl has its own.
    fn may_search(&self, package: &Package, def: DefId) -> bool {
        let data = package.def(def);
        data.kind == DefKind::Trait
            || self.deps.user(data.span.file)
            || (data.parent).is_some_and(|at| package.def(at).kind == DefKind::Trait)
    }

    /// The functions that return `impl Trait`, by [`path_key`], each with the bodies that may
    /// decide what: its own, and for a trait's method those of the impls.
    fn hiding(&self, ctxt: &GlobalCtxt<'_>, package: &Package) -> FxHashMap<Key, Vec<Key>> {
        let mut found: FxHashMap<Key, Vec<Key>> = FxHashMap::default();
        for def in ctxt.opaque_fns() {
            let data = package.def(def);
            let Some(body) = self.bodies.get(&owner(package, def)) else {
                continue;
            };
            let trait_ = (data.parent)
                .and_then(|at| ctxt.impl_trait_ref(at))
                .map(|reference| reference.trait_);
            let declared = trait_.and_then(|trait_| {
                let mut methods = package.children(trait_).iter().copied();
                methods.find(|&method| package.def(method).name == data.name)
            });
            for def in [Some(def), declared].into_iter().flatten() {
                if self.may_search(package, def) {
                    found
                        .entry(path_key(package, def))
                        .or_default()
                        .push(body.check);
                }
            }
        }
        found
    }

    /// Put the impls of the traits in `of`, and of those the bodies checked so far searched, into
    /// the keys of the bodies that searched them.
    pub(crate) fn add_searches(
        &mut self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        sources: &SourceMap,
        of: &[(Key, Vec<Key>)],
    ) {
        let mut found = ctxt.searched();
        found.retain(|&body, read| {
            read.retain(|&def| self.may_search(package, def));
            !read.is_empty() && self.deps.user(package.def(body).span.file)
        });
        if of.is_empty() && found.is_empty() {
            return;
        }
        for (def, plain) in self.searches.plain.drain() {
            self.bodies.insert(def, plain);
        }
        let all = &mut self.searches.of;
        all.extend(
            of.iter()
                .map(|(key, read)| (*key, read.iter().copied().collect())),
        );
        for (body, read) in found {
            if let Some(key) = self.bodies.get(&owner(package, body)) {
                let read = read.iter().map(|&def| path_key(package, def));
                all.entry(key.check).or_default().extend(read);
            }
        }
        // What each body reaches through the functions of this build, which the manifest may not
        // know: a new impl of a trait's method is behind an old call of it.
        let hiding = self.hiding(ctxt, package);
        // From what is read to who reads it: a body reads traits and functions, and a function
        // stands for its bodies.
        let mut readers: FxHashMap<Key, Vec<Key>> = FxHashMap::default();
        let mut reached: FxHashMap<Key, BTreeSet<Key>> = FxHashMap::default();
        for (&body, read) in &self.searches.of {
            for read in read {
                if hiding.contains_key(read) {
                    readers.entry(*read).or_default().push(body);
                } else {
                    reached.entry(body).or_default().insert(*read);
                }
            }
        }
        // Nothing to follow where no body searched.
        if !reached.is_empty() {
            for (&function, bodies) in &hiding {
                for &body in bodies {
                    readers.entry(body).or_default().push(function);
                }
            }
        }
        let mut next: Vec<Key> = reached.keys().copied().collect();
        while let Some(at) = next.pop() {
            let Some(to) = readers.get(&at) else {
                continue;
            };
            let traits = reached[&at].clone();
            for &reader in to {
                let held = reached.entry(reader).or_default();
                let before = held.len();
                held.extend(&traits);
                if held.len() > before {
                    next.push(reader);
                }
            }
        }
        let mut sets: BTreeMap<Key, Vec<Key>> = (reached.values().flatten())
            .map(|&key| (key, Vec::new()))
            .collect();
        for (trait_, _) in ctxt.implemented_traits() {
            let Some(set) = sets.get_mut(&path_key(package, trait_)) else {
                continue;
            };
            for (id, on) in self.impls(ctxt, package, trait_) {
                let mut hasher = KeyHash::new();
                let span = package.def(id).span;
                let text = (sources.files().get(span.file.0 as usize))
                    .and_then(|file| file.text.get(span.lo as usize..span.hi as usize))
                    .unwrap_or_default();
                let header = text.split('{').next().unwrap_or_default();
                field(&mut hasher, header.as_bytes());
                for def in [Some(id), on].into_iter().flatten() {
                    field(&mut hasher, site_path(package, def).as_bytes());
                    if let Some(key) = self.deps.item(package.def(def).span) {
                        hasher.update(key.0);
                    }
                }
                set.push(finish(hasher));
            }
        }
        let sets: BTreeMap<Key, Key> = (sets.into_iter())
            .map(|(key, set)| (key, sorted_key(set)))
            .collect();
        self.searches.traits.clear();
        for (&def, key) in &mut self.bodies {
            let Some(traits) = reached.get(&key.check) else {
                continue;
            };
            self.searches.plain.insert(def, *key);
            self.searches.traits.insert(def, traits.clone());
            let read = set_key(&[], traits.iter().map(|key| &sets[key]));
            key.check = chain_key([key.check, read]);
            key.object = chain_key([key.object, read]);
            key.verdict = chain_key([key.verdict, read]);
            key.own = key.own.map(|own| chain_key([own, read]));
        }
    }

    /// What the next build's [`Keys::add_searches`] takes.
    pub(crate) fn searches(&self) -> Vec<(Key, Vec<Key>)> {
        if self.searches.of.is_empty() {
            return Vec::new();
        }
        let held: FxHashSet<Key> = (self.bodies.iter())
            .map(|(def, key)| self.searches.plain.get(def).unwrap_or(key).check)
            .collect();
        (self.searches.of.iter())
            .filter(|(key, _)| held.contains(key))
            .map(|(key, traits)| (*key, traits.iter().copied().collect()))
            .collect()
    }

    /// The options, the interface and every body.
    pub(crate) fn of_all(&self) -> Key {
        let bodies = self.bodies.values().map(|key| &key.check);
        set_key(&[self.global, self.interface], bodies)
    }
}

/// The module each file of `pkg` is and the dependencies that the manifests list: what an edit
/// of a manifest changes with no file changed.
pub(crate) fn mounts_key(pkg: &crate::PackageSource) -> Key {
    let mut hasher = KeyHash::new();
    let mut files: Vec<_> = (pkg.files.iter())
        .map(|file| (&file.path, &file.module))
        .collect();
    files.sort_unstable();
    for (path, module) in files {
        field(&mut hasher, path.as_os_str().as_encoded_bytes());
        for name in &module.0 {
            field(&mut hasher, name.as_str().as_bytes());
        }
    }
    let mut uses: Vec<_> = pkg.uses.iter().collect();
    uses.sort_unstable();
    field(&mut hasher, format!("{uses:?}").as_bytes());
    finish(hasher)
}

/// The stamp a no-change build compares, `None` when it is unsafe to
/// record one.
///
/// It covers the global key (the options, the compiler's identity and the
/// file paths), the [`mounts_key`], the emit mode and each file's stamp. One that is not
/// [`Stamp::settled`] at `started`, when the build began, may have changed
/// since the build read it, so there is no stamp then. Off Unix there never is.
pub(crate) fn tree_stamp(
    options: &Options,
    emit: crate::Emit,
    files: &[&Path],
    mounts: Key,
    started: SystemTime,
) -> Option<Key> {
    let mut hasher = KeyHash::new();
    field(&mut hasher, &CACHE_FORMAT.to_le_bytes());
    field(&mut hasher, mounts.0.as_slice());
    let global = GlobalKey {
        options,
        llvm: false,
        files: files.to_vec(),
    }
    .key();
    field(&mut hasher, global.0.as_slice());
    field(&mut hasher, format!("{emit:?}").as_bytes());
    // As the stamp of the link: a program names the macOS that it is built for.
    let oldest = std::env::var_os("MACOSX_DEPLOYMENT_TARGET").unwrap_or_default();
    field(&mut hasher, oldest.as_encoded_bytes());
    for path in files {
        let stamp = Stamp::of(path)?.settled(started)?;
        field(&mut hasher, path.to_string_lossy().as_bytes());
        field(&mut hasher, format!("{stamp:?}").as_bytes());
    }
    Some(finish(hasher))
}

fn mtime_nanos(time: SystemTime) -> u128 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos())
}

/// One `build.shiba` as an input to a replay record: which script,
/// the variables it was given (`SHIBA_TARGET`, `SHIBA_PROFILE`) and the
/// files it named. The script's own text and the files it named are in the
/// record's `inputs`, with their content keys, so a replay compares them
/// with the rest.
///
/// The directives the script printed are deliberately NOT recorded here: a
/// script whose text and named files are unchanged prints what it printed,
/// and anything it reads without naming (an environment variable, a file
/// the package does not name) is a documented limit.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BuildScript {
    /// The script's path, `<package root>/build.shiba`.
    pub script: PathBuf,
    /// `SHIBA_TARGET` as the script was given it.
    pub target: String,
    /// `SHIBA_PROFILE` as the script was given it.
    pub profile: String,
    /// Each `shiba:rerun-if-changed=` file, resolved against the package root.
    pub named: Vec<PathBuf>,
}

/// What a build read and reported, so a build that reads the same
/// bytes replays the report and does no other work. Unlike the tree stamp it
/// compares contents, so it holds across a `touch`, with warnings, and with
/// C dependencies.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Replay {
    pub format: u32,
    /// The options, the compiler and the package's file list.
    pub global: Key,
    pub emit: String,
    /// Whether the build that wrote this record printed its warnings to
    /// the reader. The next build folds a replayed warning into a count because the
    /// reader has seen it; a `--errors-only` build withholds them, so the
    /// next build must print them instead. `true` when a record lacks the
    /// field.
    #[serde(default = "shown_by_default")]
    pub shown: bool,
    /// Every source file in `FileId` order, with its content hash.
    pub files: Vec<(PathBuf, Key)>,
    /// Each of `files`' length: a build whose files all differ in length from
    /// these cannot match, and rejects the record without reading or hashing
    /// anything.
    pub sizes: Vec<u64>,
    /// What else the build read: includes, C headers and sources, manifests.
    pub inputs: Vec<(PathBuf, Key)>,
    /// Each `build.shiba` the build ran. A record that lacks the field
    /// holds none, so a build that has a script rejects it.
    #[serde(default)]
    pub scripts: Vec<BuildScript>,
    /// Each of `files` then `inputs` in that order, the stamp it had
    /// when the build began. A stamp that still holds says the file holds what
    /// it held, without reading it. Empty when a record lacks the field.
    #[serde(default)]
    pub stamps: Vec<Option<crate::resident::Stamp>>,
    /// Whether any file of the root package holds test code, which a
    /// `--no-tests` check reports. `None` when a record lacks the field:
    /// the replay then reads those files to answer it.
    #[serde(default)]
    pub test_code: Option<bool>,
    /// The output file and its stamp, for an emit that writes one.
    pub output: Option<(PathBuf, Key)>,
    /// For an object emit, every object written and its stamp.
    #[serde(default)]
    pub objects: Vec<(PathBuf, Key)>,
    /// The roots a test build asked about, and what each reached.
    pub reach: Option<(Vec<String>, Vec<Option<Key>>)>,
    /// Per root, whether it starts a program (`Session::starters`).
    #[serde(default)]
    pub starters: Option<Vec<Option<bool>>>,
    /// Kept in a file of its own. A record that a changed file rejects
    /// is read on every edit, and these are 88-91% of its bytes: parsing them
    /// to throw them away cost more than the rest of the record.
    #[serde(skip)]
    pub diagnostics: Vec<StoredDiagnostic>,
    /// The nonce the diagnostics file written with this record carries.
    /// The two files are renamed separately, so without it a build that stored
    /// between the reader's `load` and its `load_diagnostics` would have the
    /// reader replay another build's diagnostics. A record with `None` is not
    /// replayed.
    #[serde(default)]
    pub diagnostics_key: Option<Key>,
}

/// A record without the field counts as one whose warnings were printed.
fn shown_by_default() -> bool {
    true
}

/// A record's diagnostics, bound to the record by the nonce its own
/// write chose.
#[derive(Serialize, Deserialize)]
struct StoredDiagnostics {
    key: Key,
    diagnostics: Vec<StoredDiagnostic>,
}

/// [`StoredDiagnostics`] as it is written: the same JSON, without copying what
/// a record already holds.
#[derive(Serialize)]
struct StoredDiagnosticsRef<'a> {
    key: Key,
    diagnostics: &'a [StoredDiagnostic],
}

/// A fix as the replay file holds it: kind, `(file, lo, hi)`, text, whether
/// it is certain, and the path a `Create` writes.
type StoredFix = (u8, (u32, u32, u32), String, bool, Option<String>);

/// A [`Diagnostic`] as the replay file holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredDiagnostic {
    code: String,
    severity: u8,
    message: String,
    spans: Vec<(u32, u32, u32, Option<String>)>,
    extra: serde_json::Map<String, serde_json::Value>,
    fixes: Vec<StoredFix>,
    caused_by: Option<usize>,
    /// Fixes outside the body: the fix, the file and the names of the item
    /// they sit in; its span is then relative to that item's start.
    #[serde(default)]
    anchors: Vec<(usize, String, Vec<String>)>,
}

/// A JSON value hashed in place, without allocating a string per
/// restored diagnostic: a map iterates in key order.
fn json_hash(value: &serde_json::Value, hasher: &mut KeyHash) {
    use serde_json::Value;
    match value {
        Value::Null => field(hasher, &[0]),
        Value::Bool(b) => field(hasher, &[1, u8::from(*b)]),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                field(hasher, &[2]);
                field(hasher, &i.to_le_bytes());
            } else if let Some(u) = n.as_u64() {
                field(hasher, &[6]);
                field(hasher, &u.to_le_bytes());
            } else {
                field(hasher, &[7]);
                field(hasher, &n.to_string().into_bytes());
            }
        }
        Value::String(s) => {
            field(hasher, &[3]);
            field(hasher, s.as_bytes());
        }
        Value::Array(items) => {
            field(hasher, &[4]);
            field(hasher, &(items.len() as u64).to_le_bytes());
            for item in items {
                json_hash(item, hasher);
            }
        }
        Value::Object(map) => {
            field(hasher, &[5]);
            field(hasher, &(map.len() as u64).to_le_bytes());
            for (key, value) in map {
                field(hasher, key.as_bytes());
                json_hash(value, hasher);
            }
        }
    }
}

/// The item a fix outside its body sits in: its file path, its name and its
/// parents' names, and its span.
pub type Anchor = (String, Vec<String>, Span);

impl StoredDiagnostic {
    #[must_use]
    pub fn of(diag: &Diagnostic) -> StoredDiagnostic {
        let span = |span: Span| (span.file.0, span.lo, span.hi);
        StoredDiagnostic {
            code: diag.code.as_str().to_string(),
            severity: match diag.severity {
                Severity::Error => 0,
                Severity::Warning => 1,
                Severity::Note => 2,
            },
            message: diag.message.clone(),
            spans: diag
                .spans
                .iter()
                .map(|(at, label)| (at.file.0, at.lo, at.hi, label.clone()))
                .collect(),
            extra: diag.extra.clone(),
            fixes: diag
                .fixes
                .iter()
                .map(|fix| {
                    let kind = match fix.kind {
                        FixKind::Insert => 0,
                        FixKind::Replace => 1,
                        FixKind::Delete => 2,
                        FixKind::Create => 3,
                    };
                    let certain = fix.confidence == Confidence::Certain;
                    (
                        kind,
                        span(fix.span),
                        fix.text.clone(),
                        certain,
                        fix.path.clone(),
                    )
                })
                .collect(),
            caused_by: diag.caused_by,
            anchors: Vec::new(),
        }
    }

    /// The diagnostic again; `None` for a code this compiler does not have.
    #[must_use]
    pub fn restore(&self) -> Option<Diagnostic> {
        let span = |(file, lo, hi): (u32, u32, u32)| Span::new(FileId(file), lo, hi);
        self.restore_with(span, |_, at| Some(span(at)))
    }

    /// [`Self::restore`], each span through `span` and each fix's through
    /// `fix` (its index and stored span), `None` when `fix` gives none.
    fn restore_with(
        &self,
        span: impl Fn((u32, u32, u32)) -> Span,
        fix: impl Fn(usize, (u32, u32, u32)) -> Option<Span>,
    ) -> Option<Diagnostic> {
        // A map, not a walk of every code per restored warning.
        static CODES: std::sync::OnceLock<FxHashMap<&'static str, &'static str>> =
            std::sync::OnceLock::new();
        let codes = CODES.get_or_init(|| {
            (shiba_diag::all_codes().iter())
                .map(|(code, _)| (*code, *code))
                .collect()
        });
        let code = shiba_diag::Code(codes.get(self.code.as_str())?);
        let severity = match self.severity {
            0 => Severity::Error,
            1 => Severity::Warning,
            _ => Severity::Note,
        };
        let first = self.spans.first()?;
        let mut diag = Diagnostic::new(
            code,
            severity,
            span((first.0, first.1, first.2)),
            self.message.clone(),
        );
        diag.spans = self
            .spans
            .iter()
            .map(|(file, lo, hi, label)| (span((*file, *lo, *hi)), label.clone()))
            .collect();
        diag.extra.clone_from(&self.extra);
        diag.fixes = (self.fixes.iter().enumerate())
            .map(|(index, (kind, at, text, certain, path))| {
                Some(Fix {
                    kind: match kind {
                        0 => FixKind::Insert,
                        1 => FixKind::Replace,
                        2 => FixKind::Delete,
                        _ => FixKind::Create,
                    },
                    span: fix(index, *at)?,
                    text: text.clone(),
                    confidence: if *certain {
                        Confidence::Certain
                    } else {
                        Confidence::Likely
                    },
                    path: path.clone(),
                })
            })
            .collect::<Option<_>>()?;
        diag.caused_by = self.caused_by;
        Some(diag)
    }

    /// A warning of the body at `body`, its spans relative to the body's
    /// start; `None` for anything else, or one that points outside it. A fix
    /// outside it is relative to the item `anchor` finds for it.
    #[must_use]
    pub fn relative(
        diag: &Diagnostic,
        body: Span,
        anchor: &dyn Fn(Span) -> Option<Anchor>,
    ) -> Option<StoredDiagnostic> {
        let inside = |at: Span| at.file == body.file && body.lo <= at.lo && at.hi <= body.hi;
        let plain = diag.severity == Severity::Warning
            && diag.caused_by.is_none()
            && diag.spans.iter().all(|(at, _)| inside(*at));
        if !plain {
            return None;
        }
        let mut stored = StoredDiagnostic::of(diag);
        for at in &mut stored.spans {
            (at.0, at.1, at.2) = (0, at.1 - body.lo, at.2 - body.lo);
        }
        for (at, fix) in diag.fixes.iter().enumerate() {
            // A created file's span names nothing.
            if fix.path.is_some() {
                continue;
            }
            let base = if inside(fix.span) {
                body.lo
            } else {
                let (path, names, item) = anchor(fix.span)?;
                stored.anchors.push((at, path, names));
                item.lo
            };
            let span = &mut stored.fixes[at].1;
            *span = (
                0,
                fix.span.lo.checked_sub(base)?,
                fix.span.hi.checked_sub(base)?,
            );
        }
        Some(stored)
    }

    /// The items its fixes outside the body sit in: a path and names each.
    pub fn anchors(&self) -> impl Iterator<Item = (&str, &[String])> {
        (self.anchors.iter()).map(|(_, path, names)| (path.as_str(), names.as_slice()))
    }

    /// A hash of everything [`Self::restore_at`] reads besides the
    /// body's span and the anchor spans — the stored text itself, so a changed
    /// manifest entry cannot hit a stale cache entry under the same key.
    pub fn hash_into(&self, hasher: &mut KeyHash) {
        field(hasher, self.code.as_bytes());
        field(hasher, &[self.severity]);
        field(hasher, self.message.as_bytes());
        field(hasher, &(self.spans.len() as u64).to_le_bytes());
        for (file, lo, hi, label) in &self.spans {
            field(hasher, &file.to_le_bytes());
            field(hasher, &lo.to_le_bytes());
            field(hasher, &hi.to_le_bytes());
            match label {
                Some(label) => {
                    field(hasher, &[1]);
                    field(hasher, label.as_bytes());
                }
                None => field(hasher, &[0]),
            }
        }
        field(hasher, &(self.fixes.len() as u64).to_le_bytes());
        for (kind, at, text, certain, path) in &self.fixes {
            field(hasher, &[*kind, u8::from(*certain)]);
            field(hasher, &at.0.to_le_bytes());
            field(hasher, &at.1.to_le_bytes());
            field(hasher, &at.2.to_le_bytes());
            field(hasher, text.as_bytes());
            match path {
                Some(path) => {
                    field(hasher, &[1]);
                    field(hasher, path.as_bytes());
                }
                None => field(hasher, &[0]),
            }
        }
        match self.caused_by {
            Some(by) => {
                field(hasher, &[1]);
                field(hasher, &(by as u64).to_le_bytes());
            }
            None => field(hasher, &[0]),
        }
        field(hasher, &(self.anchors.len() as u64).to_le_bytes());
        for (at, path, names) in &self.anchors {
            field(hasher, &(*at as u64).to_le_bytes());
            field(hasher, path.as_bytes());
            field(hasher, &(names.len() as u64).to_le_bytes());
            for name in names {
                field(hasher, name.as_bytes());
            }
        }
        field(hasher, &(self.extra.len() as u64).to_le_bytes());
        for (key, value) in &self.extra {
            field(hasher, key.as_bytes());
            json_hash(value, hasher);
        }
    }

    /// [`Self::hash_into`] as one key, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn content_hash(&self) -> Key {
        let mut hasher = KeyHash::new();
        self.hash_into(&mut hasher);
        hasher.finish()
    }

    /// [`Self::relative`] undone, for the body now at `body`; `find` gives
    /// the span of an anchor item.
    #[must_use]
    pub fn restore_at(
        &self,
        body: Span,
        find: &dyn Fn(&str, &[String]) -> Option<Span>,
    ) -> Option<Diagnostic> {
        // Built in place, not from a shifted clone.
        let span = |(_, lo, hi): (u32, u32, u32)| Span::new(body.file, lo + body.lo, hi + body.lo);
        self.restore_with(span, |at, (file, lo, hi)| {
            if self.fixes[at].4.is_some() {
                return Some(Span::new(FileId(file), lo, hi));
            }
            let item = match self.anchors.iter().find(|one| one.0 == at) {
                Some((_, path, names)) => find(path, names)?,
                None => body,
            };
            Some(Span::new(item.file, lo + item.lo, hi + item.lo))
        })
    }
}

impl Replay {
    /// One record per emit mode, so a `check` beside a `build` keeps both.
    fn file(dir: &Path, emit: &str) -> PathBuf {
        dir.join(format!("replay-{}.json", emit.to_ascii_lowercase()))
    }

    /// What `emit`'s record replays, beside it.
    fn diagnostics_file(dir: &Path, emit: &str) -> PathBuf {
        dir.join(format!(
            "replay-diagnostics-{}.json",
            emit.to_ascii_lowercase()
        ))
    }

    /// The record of `emit` below `dir`, when it is this format's.
    #[must_use]
    pub fn load(dir: &Path, emit: &str) -> Option<Replay> {
        if !usable(dir) {
            return None;
        }
        let text = fs::read_to_string(Replay::file(dir, emit)).ok()?;
        let replay: Replay = serde_json::from_str(&text).ok()?;
        (replay.format == CACHE_FORMAT).then_some(replay)
    }

    /// The diagnostics `emit`'s record replays, read only by a build
    /// whose files all still hold what the record says, and only when the file
    /// is the one that record was written with.
    #[must_use]
    pub fn load_diagnostics(dir: &Path, emit: &str, key: Key) -> Option<Vec<StoredDiagnostic>> {
        if !usable(dir) {
            return None;
        }
        let text = fs::read_to_string(Replay::diagnostics_file(dir, emit)).ok()?;
        let stored: StoredDiagnostics = serde_json::from_str(&text).ok()?;
        (stored.key == key).then_some(stored.diagnostics)
    }

    pub fn store(&self, dir: &Path) -> io::Result<()> {
        if !usable(dir) {
            return Err(unusable(dir));
        }
        fs::create_dir_all(dir)?;
        let record = serde_json::to_string(self).map_err(io::Error::other)?;
        let diagnostics = serde_json::to_string(&StoredDiagnosticsRef {
            key: self.diagnostics_key.unwrap_or_default(),
            diagnostics: &self.diagnostics,
        })
        .map_err(io::Error::other)?;
        // The record goes first: it is what a replay checks, and a record whose
        // diagnostics are not yet written is rejected (a full build), never
        // replayed against the last build's diagnostics.
        let _ = fs::remove_file(Replay::diagnostics_file(dir, &self.emit));
        let stored = replace(&Replay::file(dir, &self.emit), record.as_bytes()).and_then(|()| {
            replace(
                &Replay::diagnostics_file(dir, &self.emit),
                diagnostics.as_bytes(),
            )
        });
        if stored.is_err() {
            Replay::forget(dir, &self.emit);
        }
        stored
    }

    /// Rewrite the record with `shown` set, leaving the diagnostics
    /// sidecar alone — `load` never reads it into the record, so a plain
    /// re-store would wipe it.
    pub fn set_shown(&self, dir: &Path, shown: bool) -> io::Result<()> {
        if !usable(dir) {
            return Err(unusable(dir));
        }
        let next = Replay {
            shown,
            ..self.clone()
        };
        let record = serde_json::to_string(&next).map_err(io::Error::other)?;
        replace(&Replay::file(dir, &self.emit), record.as_bytes())
    }

    /// Forget the record of `emit`: the build that ran left none to trust.
    pub fn forget(dir: &Path, emit: &str) {
        let _ = fs::remove_file(Replay::file(dir, emit));
        let _ = fs::remove_file(Replay::diagnostics_file(dir, emit));
    }
}

/// `global` with what else decides a build's report and output: every
/// option, and the environment the link reads.
#[must_use]
pub fn replay_key(global: Key, options: &str) -> Key {
    let mut hasher = KeyHash::new();
    field(&mut hasher, &global.0);
    field(&mut hasher, options.as_bytes());
    for var in [
        "SHIBA_SANITIZE",
        "SHIBA_CC",
        "SHIBA_RT_ARCHIVE",
        "SHIBA_RT_SAN_ARCHIVE",
        // What `[dependencies.c]` pkg-config links.
        "SHIBA_STATIC_C",
        "PKG_CONFIG_PATH",
        "MACOSX_DEPLOYMENT_TARGET",
    ] {
        let value = std::env::var_os(var).unwrap_or_default();
        field(&mut hasher, value.as_encoded_bytes());
    }
    finish(hasher)
}

/// A value no two stores share, binding a record to the diagnostics
/// file written with it. The two are renamed separately, so a build that
/// stored between a reader's `load` and its `load_diagnostics` would otherwise
/// have the reader replay another build's diagnostics. Not a content hash:
/// hashing 2-4 MB costs milliseconds on the store and on every replay.
#[must_use]
pub fn fresh_nonce() -> Key {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    let mut hasher = KeyHash::new();
    field(&mut hasher, &std::process::id().to_le_bytes());
    field(&mut hasher, &nanos.to_le_bytes());
    field(
        &mut hasher,
        &COUNT.fetch_add(1, Ordering::Relaxed).to_le_bytes(),
    );
    finish(hasher)
}

/// The content hash of `bytes`.
#[must_use]
pub fn content_key(bytes: &[u8]) -> Key {
    let mut hasher = KeyHash::new();
    hasher.update(bytes);
    finish(hasher)
}

/// The stamp of an output file: its length and mtime.
#[must_use]
pub fn output_file_stamp(path: &Path) -> Option<Key> {
    let meta = fs::metadata(path).ok()?;
    let mut hasher = KeyHash::new();
    field(&mut hasher, &CACHE_FORMAT.to_le_bytes());
    field(&mut hasher, &meta.len().to_le_bytes());
    field(
        &mut hasher,
        &mtime_nanos(meta.modified().ok()?).to_le_bytes(),
    );
    Some(finish(hasher))
}

/// The stamps of every object an object emit wrote; empty when one is
/// missing, so no record can stand for a build that left no object.
#[must_use]
pub fn object_stamps(artifacts: &crate::Artifacts) -> Vec<(PathBuf, Key)> {
    let stamped: Option<Vec<_>> = (artifacts.object.iter().chain(&artifacts.extra))
        .map(|path| output_file_stamp(path).map(|key| (path.clone(), key)))
        .collect();
    stamped.unwrap_or_default()
}

/// The artifacts of an object emit whose objects all still carry the
/// recorded stamps.
#[must_use]
pub fn objects_unchanged(recorded: &[(PathBuf, Key)]) -> Option<crate::Artifacts> {
    let ((first, _), rest) = recorded.split_first()?;
    for (path, key) in recorded {
        if output_file_stamp(path)? != *key {
            return None;
        }
    }
    Some(crate::Artifacts {
        object: Some(first.clone()),
        extra: rest.iter().map(|(path, _)| path.clone()).collect(),
        ..crate::Artifacts::default()
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use shiba_hir::DefId;

    #[cfg(unix)]
    use super::{usable, write_new};
    use super::{Key, Keys, Manifest};
    use crate::{Emit, Options, PackageSource, Session};

    const BASE: &str = "\
struct Point {
    x: i32
}

fn one() -> i32 {
    return 1
}

fn two() -> i32 {
    return 2
}

fn main() {
    let _ = one()
    let _ = two()
}
";

    fn keys(dir: &Path, text: &str) -> Keys {
        let src = dir.join("src");
        fs::create_dir_all(&src).expect("create src");
        fs::write(src.join("main.shiba"), text).expect("write the root file");
        let package = PackageSource::load("app", dir).expect("load the package");
        let mut session = Session::new(Options {
            root: dir.to_path_buf(),
            out_dir: dir.join("out"),
            emit: Emit::Check,
            incremental: true,
            ..Options::default()
        });
        let result = session.compile_package(&package);
        assert!(result.is_ok(), "{}", session.render_diagnostics());
        session.keys.take().expect("keys were computed")
    }

    /// The defs whose keys differ between `before` and `after`.
    fn changed(before: &Keys, after: &Keys) -> Vec<DefId> {
        let mut defs: Vec<DefId> = before
            .bodies
            .iter()
            .filter(|(def, key)| after.bodies.get(*def) != Some(*key))
            .map(|(def, _)| *def)
            .collect();
        defs.sort_by_key(|def| def.index);
        defs
    }

    /// `two`'s def: the one body `return 2` → `return 3` changes.
    fn two(dir: &Path) -> DefId {
        let before = keys(dir, BASE);
        let after = keys(dir, &BASE.replace("return 2", "return 3"));
        assert_eq!(before.global, after.global);
        assert_eq!(before.interface, after.interface);
        let changed = changed(&before, &after);
        assert_eq!(changed.len(), 1, "{changed:?}");
        changed[0]
    }

    #[test]
    fn a_body_edit_changes_that_key_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        two(dir.path());
    }

    #[test]
    fn a_closure_and_a_nested_fn_share_the_outer_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let text = BASE.replace(
            "    return 2\n",
            "    fn inner() -> i32 {\n        return 2\n    }\n    let _f = fn() -> i32 { return inner() }\n    return inner()\n",
        );
        let keys = keys(dir.path(), &text);
        let two = keys.bodies[&two(dir.path())].check;
        let shared = keys.bodies.values().filter(|key| key.check == two).count();
        assert_eq!(shared, 3, "`two`, `inner` and the closure");
    }

    const DEPS: &str = "\
struct Point {
    x: i32
}

fn one() -> i32 {
    return 1
}

fn make() -> Point {
    return Point { x: 1 }
}

fn uses_point() -> i32 {
    let _p = make()
    return 0
}

fn main() {
    let _ = one()
    let _ = uses_point()
}
";

    /// An edit keeps the structure and changes the keys of what
    /// depends on the edited item, transitively; a `use` those of the
    /// bodies naming what it binds (`main` names `one`).
    #[test]
    fn an_interface_edit_changes_its_dependents_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = keys(dir.path(), DEPS);
        let edits = [
            // `one` and its caller `main`.
            (DEPS.replace("fn one() -> i32", "fn one() -> i64"), 2),
            // `make` names `Point`; `uses_point` names `make`.
            (DEPS.replace("    x: i32", "    x: i64"), 2),
            (format!("{DEPS}use pkg::one as uno\n"), 1),
        ];
        for (edit, count) in edits {
            let after = keys(dir.path(), &edit);
            assert_eq!(after.interface, base.interface, "{edit}");
            assert_eq!(changed(&base, &after).len(), count, "{edit}");
        }
    }

    /// A line above a function leaves its keys alone; its line base
    /// moves instead.
    #[test]
    fn a_line_above_a_function_keeps_its_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let before = keys(dir.path(), BASE);
        // Inside `one`'s body, so the interface holds and only positions move.
        let after = keys(dir.path(), &BASE.replace("return 1\n", "return 1\n\n"));
        assert_eq!(before.interface, after.interface);
        let two = two(dir.path());
        assert!(before.bodies[&two].base.is_some());
        assert_eq!(before.bodies[&two], after.bodies[&two]);
        let above = keys(dir.path(), &BASE.replace("fn two()", "\nfn two()"));
        assert_eq!(before.bodies[&two], above.bodies[&two]);
    }

    #[test]
    fn the_same_input_gives_the_same_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = keys(dir.path(), BASE);
        let second = keys(dir.path(), BASE);
        assert_eq!(first.global, second.global);
        assert_eq!(first.interface, second.interface);
        assert_eq!(first.bodies, second.bodies);
        assert!(!first.bodies.is_empty());
    }

    #[test]
    fn the_manifest_round_trips_and_a_corrupt_one_is_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut manifest = Manifest::new(Key([1; 32]), Key([2; 32]));
        manifest.clean.insert(Key([3; 32]));
        manifest
            .cgus
            .insert("app".into(), (Key([4; 32]), object(4)));
        manifest.store(dir.path()).expect("store");
        assert_eq!(Manifest::load(dir.path()), Some(manifest.clone()));
        let cgu = dir.path().join("cgu");
        fs::create_dir_all(&cgu).expect("cgu");
        fs::write(cgu.join(object(4)), "").expect("kept");
        fs::write(cgu.join(object(5)), "").expect("stale");
        manifest.gc(dir.path()).expect("gc");
        assert!(cgu.join(object(4)).exists());
        assert!(!cgu.join(object(5)).exists());
        let path = dir.path().join("manifest.json");
        let text = fs::read_to_string(&path).expect("read");
        fs::write(&path, &text[..text.len() / 2]).expect("truncate");
        assert_eq!(Manifest::load(dir.path()), None);
        fs::write(&path, "not json").expect("garbage");
        assert_eq!(Manifest::load(dir.path()), None);
    }

    /// The body keys changed hash function, so a manifest written by an
    /// older compiler must be rejected rather than read — its `clean` keys name
    /// nothing this compiler would compute, and every body would look edited.
    #[test]
    fn a_manifest_of_another_format_is_not_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut manifest = Manifest::new(Key([1; 32]), Key([2; 32]));
        manifest.clean.insert(Key([3; 32]));
        manifest.store(dir.path()).expect("store");
        assert!(Manifest::load(dir.path()).is_some(), "precondition");
        let path = dir.path().join("manifest.json");
        // The next format down, as an older compiler would have written it.
        let text = fs::read_to_string(&path).expect("read");
        let older = text.replacen(
            &format!("\"format\":{}", super::CACHE_FORMAT),
            &format!("\"format\":{}", super::CACHE_FORMAT - 1),
            1,
        );
        assert_ne!(older, text, "precondition: the format is in the file");
        fs::write(&path, &older).expect("rewrite");
        assert_eq!(
            Manifest::load(dir.path()),
            None,
            "a format {} manifest must not be read by format {}",
            super::CACHE_FORMAT - 1,
            super::CACHE_FORMAT,
        );
    }

    fn object(byte: u8) -> String {
        format!("{}.o", String::from(Key([byte; 32])))
    }

    #[test]
    fn kept_bindings_miss_when_an_input_or_the_key_changes() {
        use super::{Bindings, SystemTime};
        let dir = tempfile::tempdir().expect("tempdir");
        let header = dir.path().join("v.h");
        let record = dir.path().join("v.json");
        fs::write(&header, "long v(void);\n").expect("header");
        let key = Bindings::key(&header, &[], &[]);
        Bindings::store(
            &record,
            key,
            std::slice::from_ref(&header),
            SystemTime::now(),
            "source",
            vec![],
        );
        let hash = |path: &Path| fs::read(path).ok().map(|bytes| super::content_key(&bytes));
        let kept = Bindings::load(&record, key, &hash).expect("kept");
        assert_eq!(kept.source, "source");
        // Another include path is another key.
        let other = Bindings::key(&header, &[dir.path().to_path_buf()], &[]);
        assert!(Bindings::load(&record, other, &hash).is_none());
        fs::write(&header, "long w(void);\n").expect("edit");
        assert!(Bindings::load(&record, key, &hash).is_none());
        // Saved while clang read it: the bindings may be of the old text.
        let started = SystemTime::now();
        crate::resident::pass_tick(started);
        fs::write(&header, "long x(void);\n").expect("edit");
        let inputs = std::slice::from_ref(&header);
        Bindings::store(&record, key, inputs, started, "source", vec![]);
        assert!(Bindings::load(&record, key, &hash).is_none());
        fs::remove_file(&header).expect("remove");
        assert!(Bindings::load(&record, key, &hash).is_none());
    }

    #[test]
    fn the_graph_round_trips_and_other_bytes_are_none() {
        use crate::graph::{Graph, Node, GRAPH_FORMAT};
        let dir = tempfile::tempdir().expect("tempdir");
        let graph = Graph {
            format: GRAPH_FORMAT,
            global: Key([1; 32]),
            nodes: vec![Node {
                symbol: "main".into(),
                check: Key([2; 32]),
                uses: vec![0],
                ..Node::default()
            }],
            ..Graph::default()
        };
        graph.store(dir.path()).expect("store");
        let read = Graph::load(dir.path()).expect("load");
        assert_eq!(read.global, graph.global);
        assert_eq!(read.nodes[0].symbol, "main");
        assert_eq!(read.nodes[0].check, Key([2; 32]));
        let path = dir.path().join("mono.bin");
        let bytes = fs::read(&path).expect("read");
        fs::write(&path, &bytes[..bytes.len() / 2]).expect("truncate");
        assert!(Graph::load(dir.path()).is_none());
        // Another format's number leads: nothing after it is decoded.
        let mut other = bytes.clone();
        other[0] ^= 1;
        fs::write(&path, other).expect("other");
        assert!(Graph::load(dir.path()).is_none());
    }

    #[test]
    #[cfg(unix)] // a symlink needs Developer Mode or privilege on Windows
    fn gc_does_not_follow_a_symlinked_cgu_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let victim = elsewhere.path().join(object(9));
        fs::write(&victim, "keep").expect("victim");
        let cache = dir.path().join("incremental");
        fs::create_dir_all(&cache).expect("cache");
        std::os::unix::fs::symlink(elsewhere.path(), cache.join("cgu")).expect("symlink");
        assert!(!usable(&cache));
        let manifest = Manifest::new(Key([1; 32]), Key([2; 32]));
        assert!(manifest.gc(&cache).is_err());
        assert!(manifest.store(&cache).is_err());
        assert!(victim.exists());
        assert!(!cache.join("manifest.json").exists());
    }

    #[test]
    #[cfg(unix)] // a symlink needs Developer Mode or privilege on Windows
    fn gc_deletes_only_stale_regular_objects() {
        let dir = tempfile::tempdir().expect("tempdir");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let victim = elsewhere.path().join("victim");
        fs::write(&victim, "keep").expect("victim");
        let cgu = dir.path().join("cgu");
        fs::create_dir_all(&cgu).expect("cgu");
        std::os::unix::fs::symlink(&victim, cgu.join(object(7))).expect("symlink");
        fs::write(cgu.join("notes.txt"), "").expect("other");
        fs::write(cgu.join(object(8)), "").expect("stale");
        Manifest::default().gc(dir.path()).expect("gc");
        assert!(victim.exists());
        assert!(fs::symlink_metadata(cgu.join(object(7))).is_ok());
        assert!(cgu.join("notes.txt").exists());
        assert!(!cgu.join(object(8)).exists());
    }

    #[test]
    #[cfg(unix)] // a symlink needs Developer Mode or privilege on Windows
    fn a_symlinked_cache_dir_disables_the_cache() {
        let dir = tempfile::tempdir().expect("tempdir");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let real = Manifest::new(Key([1; 32]), Key([2; 32]));
        real.store(elsewhere.path()).expect("store");
        let cache = dir.path().join("incremental");
        std::os::unix::fs::symlink(elsewhere.path(), &cache).expect("symlink");
        assert!(!usable(&cache));
        assert_eq!(Manifest::load(&cache), None);
        let other = Manifest::new(Key([3; 32]), Key([4; 32]));
        assert!(other.store(&cache).is_err());
        assert_eq!(Manifest::load(elsewhere.path()), Some(real));
    }

    #[test]
    #[cfg(unix)] // a symlink needs Developer Mode or privilege on Windows
    fn a_planted_temp_symlink_is_not_written_through() {
        let dir = tempfile::tempdir().expect("tempdir");
        let victim = dir.path().join("victim");
        fs::write(&victim, "keep").expect("victim");
        let temp = dir.path().join("manifest.json.tmp");
        std::os::unix::fs::symlink(&victim, &temp).expect("symlink");
        assert!(write_new(&temp, b"evil").is_err());
        assert_eq!(fs::read_to_string(&victim).expect("read"), "keep");
    }

    /// The restored-warning cache key covers the stored text
    /// itself, not only the body's span, so any changed field of a stored
    /// diagnostic changes its content hash.
    #[test]
    fn a_stored_diagnostics_content_hash_covers_every_field() {
        use super::StoredDiagnostic;
        use shiba_diag::Diagnostic;
        use shiba_span::{FileId, Span};
        let base = Diagnostic::warning(
            shiba_diag::codes::W0001,
            Span::new(FileId(0), 10, 12),
            "a warning",
        );
        let stored = StoredDiagnostic::of(&base);
        let hash = stored.content_hash();
        let variants: Vec<StoredDiagnostic> = vec![
            {
                let mut d = base.clone();
                d.message = String::from("another message");
                StoredDiagnostic::of(&d)
            },
            {
                let mut d = base.clone();
                d.spans = vec![(Span::new(FileId(0), 10, 12), Some(String::from("label")))];
                StoredDiagnostic::of(&d)
            },
            {
                let mut d = base.clone();
                d.extra.insert("k".into(), serde_json::Value::Bool(true));
                StoredDiagnostic::of(&d)
            },
            {
                let mut d = base.clone();
                d.fixes = vec![shiba_diag::Fix::replace(
                    Span::new(FileId(0), 10, 12),
                    "new text",
                )];
                StoredDiagnostic::of(&d)
            },
            {
                let mut d = base.clone();
                d.caused_by = Some(1);
                StoredDiagnostic::of(&d)
            },
        ];
        for other in &variants {
            assert_ne!(
                hash,
                other.content_hash(),
                "a changed field must change the content hash"
            );
        }
    }
}
