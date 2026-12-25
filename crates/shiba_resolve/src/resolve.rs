//! Phase 2 of name resolution: imports, signatures and bodies.

mod bodies;
mod imports;
mod items;
mod names;
mod types;

use std::borrow::Cow;
use std::cell::RefCell;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use shiba_ast as ast;
use shiba_ast::rehome::{Move, Rehome};
use shiba_ast::{ByRef, Mutability, NodeId, Symbol, Vis};
use shiba_diag::{codes, edit_distance, Diagnostic, ErrorSink, Fix};
use shiba_hir as hir;
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{DefId, DefKind, HirExpr, HirPat, HirType, LocalId, Package, Res};
use shiba_span::{FileId, Span};

use crate::collect::std_first;
use crate::{ModulePath, StdLayout};

/// An id for a node the AST has no id for, such as a receiver type.
const SYNTHETIC: NodeId = NodeId(u32::MAX);

/// What every module sees without importing it, and the roots a path may start
/// with.
#[derive(Debug, Default, Clone)]
pub struct Roots {
    /// A dependency name and the root module of its package, which `pkg::`
    /// inside it names.
    pub deps: Vec<(Symbol, DefId)>,
    /// The dependencies each package may name, keyed by its top module (the
    /// root for the root package), as (name, mount); a package not listed
    /// names none.
    pub uses: Vec<(DefId, Vec<(Symbol, Symbol)>)>,
    /// Names visible in every module, which the driver fills from `std`.
    pub prelude: Vec<DefId>,
    /// The layout the package was collected with; std bodies fill its
    /// body ranges.
    pub layout: Option<Arc<StdLayout>>,
}

/// Resolve every path in `package`, whose items came from `files`.
///
/// Every [`DefId`] in `roots` must belong to `package`; resolving names in
/// another package needs the dependency table of a later task.
pub fn resolve<'a>(
    package: &'a mut Package,
    files: &'a [(ModulePath, ast::File)],
    roots: &'a Roots,
) -> ErrorSink {
    resolve_recorded(package, files, roots).0
}

/// [`resolve`], also recording what lowering each file's bodies did, for
/// [`resolve_again`].
pub fn resolve_recorded(
    package: &mut Package,
    files: &[(ModulePath, ast::File)],
    roots: &Roots,
) -> (ErrorSink, Resolved) {
    resolve_on(package, files, roots, thread_count())
}

/// [`resolve_recorded`] lowering bodies on `threads` threads.
pub(crate) fn resolve_on(
    package: &mut Package,
    files: &[(ModulePath, ast::File)],
    roots: &Roots,
    threads: usize,
) -> (ErrorSink, Resolved) {
    let mut sink = ErrorSink::new();
    #[cfg(test)]
    THREADED.set(false);
    let resolved = Resolver::new(package, &mut sink, roots).run(files, threads);
    sink.sort();
    (sink, resolved)
}

#[cfg(test)]
thread_local! {
    /// Whether the last [`resolve_on`] here lowered bodies on threads.
    pub(crate) static THREADED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// How many threads lower bodies: `SHIBA_THREADS`, else the machine's [`sized`] share.
fn thread_count() -> usize {
    std::env::var("SHIBA_THREADS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| machine_sizing().threads)
        .max(1)
}

/// The default thread cap: all but two cores, 1..=12. A cold
/// `check --tests` of a large package takes 3454 ms with 4 threads, 2031 ms
/// with 8 and 1685 ms with 12.
///
/// Shared, not copied: `shiba_driver::default_threads` calls this one.
#[must_use]
pub fn default_threads(cores: usize) -> usize {
    cores.saturating_sub(2).clamp(1, 12)
}

const GIB: u64 = 1 << 30;

/// What a machine's cores and memory allow. Measured on a large package
/// (`bench/portmem.py`): a release build holds `BASE`
/// (front end plus the whole LLVM module) and each partition module alive at
/// once adds `PER_MODULE`; a debug build stays near 2 GiB at any thread count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sizing {
    /// Threads for per-body work.
    pub threads: usize,
    /// Threads building partition modules (each holds one module alive).
    pub codegen: usize,
    /// The partition byte budget, in percent of the whole module's bitcode.
    pub budget_percent: u32,
    /// Concurrent C compiles.
    pub c_jobs: usize,
    /// Memory, not cores, limits the partition modules alive at once.
    pub tight: bool,
}

/// Memory use the sizing aims under, in percent of physical memory.
const TARGET_PERCENT: u64 = 60;
/// A release build's memory with one partition module alive.
const BASE: u64 = GIB * 4;
/// What each further live partition module adds (11.6 GiB at 12 live).
const PER_MODULE: u64 = GIB * 7 / 10;
/// What each further body-check or C-compile thread adds.
const PER_THREAD: u64 = GIB / 10;

/// Thread counts and the partition budget for `cores` cores and `memory`
/// bytes (`None`: unknown, so no memory limit). Never fewer than one thread.
#[must_use]
pub fn sized(cores: usize, memory: Option<u64>) -> Sizing {
    let cores = cores.max(1);
    let wanted = default_threads(cores);
    let room = memory.map_or(u64::MAX, |memory| memory / 100 * TARGET_PERCENT);
    let by_threads =
        usize::try_from(room.saturating_sub(2 * GIB) / PER_THREAD).unwrap_or(usize::MAX);
    let live = usize::try_from(room.saturating_sub(BASE) / PER_MODULE).unwrap_or(usize::MAX);
    let codegen = wanted.min(live.max(1));
    Sizing {
        threads: wanted.min(by_threads.max(1)),
        codegen,
        budget_percent: 25 * u32::try_from(codegen.max(4)).unwrap_or(u32::MAX),
        c_jobs: cores.min(by_threads.max(1)),
        tight: codegen < wanted,
    }
}

/// Physical memory in bytes: `SHIBA_MEMORY_MB` (a sizing input for tests),
/// else `hw.memsize` / `/proc/meminfo` (`MemAvailable` if lower); `None` if unknown.
#[must_use]
pub fn machine_memory() -> Option<u64> {
    static MEMORY: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *MEMORY.get_or_init(|| {
        if let Some(mb) = std::env::var("SHIBA_MEMORY_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            return Some(mb << 20);
        }
        if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
            let kb = |key: &str| {
                text.lines().find_map(|line| {
                    line.strip_prefix(key)?
                        .trim()
                        .strip_suffix("kB")?
                        .trim()
                        .parse::<u64>()
                        .ok()
                })
            };
            return kb("MemTotal:")
                .map(|total| kb("MemAvailable:").map_or(total, |free| free.min(total)) << 10);
        }
        let out = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()?;
        String::from_utf8(out.stdout).ok()?.trim().parse().ok()
    })
}

/// [`sized`] for this machine.
#[must_use]
pub fn machine_sizing() -> Sizing {
    static SIZING: std::sync::OnceLock<Sizing> = std::sync::OnceLock::new();
    *SIZING.get_or_init(|| {
        sized(
            std::thread::available_parallelism().map_or(1, std::num::NonZero::get),
            machine_memory(),
        )
    })
}

/// What lowering each file's bodies did (docs/architecture.md, Resident compiler).
#[derive(Debug, Clone, Default)]
pub struct Resolved {
    files: Vec<FileBodies>,
    /// A std file's bodies outgrew their layout range.
    overflowed: bool,
    /// Per file, the std files its lowering's results came from
    /// ([`Resolved::note_std_deps`]); empty until noted.
    deps: Vec<Vec<ModulePath>>,
    /// What each user module's `use`s bind, unordered.
    pub bound: Vec<Bound>,
    /// Each file's module, in `files` order.
    pub modules: Vec<Option<DefId>>,
}

/// A name a `use` of `module` binds, itself or through a glob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bound {
    pub module: DefId,
    pub name: Symbol,
    /// The type namespace, else the value one.
    pub type_ns: bool,
    pub target: DefId,
    /// Whether a path from outside `module` may name it.
    pub exported: bool,
}

impl Resolved {
    /// Whether a std file's bodies outgrew their layout range; the ids are
    /// then not the layout's, so resolve again densely.
    #[must_use]
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    /// How many files were recorded, in `files` order.
    #[must_use]
    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Note, per std file of `files` (as resolved into `package` under
    /// `layout`), which std files own a definition its signatures or bodies
    /// name, or an ancestor module of one. A session lacking one of those
    /// may resolve the file otherwise, so [`resolve_from_std`] lowers it.
    pub fn note_std_deps(
        &mut self,
        package: &Package,
        files: &[(ModulePath, ast::File)],
        layout: &StdLayout,
    ) {
        let owners = layout.owners();
        let owner = |index: u32| {
            let at = owners.partition_point(|(range, _)| range.end <= index);
            (owners.get(at)).and_then(|(range, path)| range.contains(&index).then_some(*path))
        };
        // `S::N` taking a trait's default needs the impl that applies it.
        let mut trait_impls: FxHashMap<DefId, Vec<DefId>> = FxHashMap::default();
        for (id, data) in package.iter_defs() {
            if let (DefKind::Impl, Some(hir::ItemKind::Impl(decl))) = (data.kind, package.item(id))
            {
                if let Some(trait_ref) = &decl.trait_ref {
                    trait_impls.entry(trait_ref.trait_).or_default().push(id);
                }
            }
        }
        self.deps = (files.iter().zip(&self.files))
            .map(|((path, _), file)| {
                if !path.is_std() {
                    return Vec::new();
                }
                let mut refs = Refs(Vec::new());
                let region = file
                    .region
                    .clone()
                    .map(|index| DefId::new(package.pkg, index));
                for id in (file.items.iter().chain(&file.owners).copied()).chain(region) {
                    refs.0.push(id);
                    if let Some(item) = package.item(id) {
                        refs.walk_item(item);
                    }
                    if let Some(body) = package.bodies.get(&id) {
                        refs.walk_body(body);
                    }
                }
                let via: Vec<DefId> = (refs.0.iter())
                    .filter(|&&id| {
                        package.contains(id) && package.def(id).kind == DefKind::AssocConst
                    })
                    .filter_map(|&id| trait_impls.get(&package.def(id).parent?))
                    .flatten()
                    .copied()
                    .collect();
                refs.0.extend(via);
                let mut deps: Vec<ModulePath> = Vec::new();
                for mut id in refs.0 {
                    while package.contains(id) {
                        if let Some(dep) = owner(id.index).filter(|dep| *dep != path) {
                            if !deps.contains(dep) {
                                deps.push(dep.clone());
                            }
                        }
                        let Some(parent) = package.def(id).parent else {
                            break;
                        };
                        id = parent;
                    }
                }
                deps
            })
            .collect();
    }
}

/// Every definition a signature or body names.
struct Refs(Vec<DefId>);

impl Refs {
    fn res(&mut self, res: Res) {
        self.0.extend(res.def());
    }
}

impl<'hir> Visitor<'hir> for Refs {
    fn walk_generic_param(&mut self, param: &'hir hir::GenericParam) {
        if let Some(ty) = &param.default {
            self.walk_type(ty);
        }
    }

    fn walk_where_bound(&mut self, bound: &'hir hir::WhereBound) {
        self.0.push(bound.param);
        if let Some(proj) = &bound.proj {
            self.walk_type(proj);
        }
        for tr in &bound.traits {
            self.walk_trait_ref(tr);
        }
    }

    fn walk_trait_ref(&mut self, tr: &'hir hir::HirTraitRef) {
        self.0.push(tr.trait_);
        for arg in &tr.args {
            self.walk_type(arg);
        }
        for binding in &tr.bindings {
            self.0.push(binding.assoc);
            self.walk_type(&binding.ty);
        }
    }

    fn walk_type(&mut self, ty: &'hir HirType) {
        match &ty.kind {
            hir::TypeKind::Res(res, _) => self.res(*res),
            hir::TypeKind::QPath(_, _, id) => self.0.push(*id),
            _ => {}
        }
        walk::ty(self, ty);
    }

    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        match &expr.kind {
            hir::ExprKind::Res(res, _) | hir::ExprKind::StructLit(res, ..) => self.res(*res),
            _ => {}
        }
        walk::expr(self, expr);
    }

    fn walk_pat(&mut self, pat: &'hir HirPat) {
        match &pat.kind {
            hir::PatKind::Res(res)
            | hir::PatKind::TupleStruct(res, _)
            | hir::PatKind::Struct(res, ..) => self.res(*res),
            _ => {}
        }
        walk::pat(self, pat);
    }
}

#[derive(Debug, Clone, Default)]
struct FileBodies {
    /// The definitions its bodies allocated: closures and local items.
    region: Range<u32>,
    /// The definitions before `region` whose body, initializer or item its
    /// bodies set.
    owners: Vec<DefId>,
    /// Whether lowering its bodies reported anything.
    reported: bool,
    /// The definitions lowering its signatures gave an item.
    items: Vec<DefId>,
    /// Whether lowering its signatures reported anything.
    items_reported: bool,
    /// The impl lookups its bodies made that no inherent impl
    /// answered, which a user's impl may answer instead.
    weak: Vec<Weak>,
}

/// An impl lookup (head, name) no inherent impl answered; whether a
/// trait impl's own item did.
type Weak = (ImplHead, Symbol, bool);

/// What [`resolve_again`] lowered anew.
#[derive(Debug, Clone, Default)]
pub struct Relowered {
    /// The definitions allocated again, each a range of indices.
    pub ranges: Vec<Range<u32>>,
    /// The ranges those files' bodies allocated before.
    pub old: Vec<Range<u32>>,
    /// Whether every definition those ranges held before or hold now is a
    /// closure or a local `fn`, `const` or `static` with its parameters: what
    /// `GlobalCtxt::attach` can redo.
    pub locals_only: bool,
    /// Files whose signatures were lowered rather than taken from `old`.
    pub signatures: usize,
    /// Per file, whether its bodies were taken from `old`.
    pub kept: Vec<bool>,
    /// [`resolve_from_std`]'s std files whose items and bodies came
    /// from the snapshot, as did every std file they name, transitively:
    /// their module slot, item and body ranges, sorted.
    pub from_std: Vec<Range<u32>>,
}

/// [`resolve_recorded`] for a `package` collected anew from `files` after
/// only the bodies of the files marked `edited` changed, each the same
/// definitions as `old`'s up to spans. A file before which every body
/// allocated as many definitions as last time, and which is not edited,
/// and whose bodies reported nothing, takes its bodies, initializers,
/// closures and local items from `old` (moving them out); every other
/// file's bodies are lowered. An edited file's signatures are lowered, so
/// their spans are current; another's are taken from `old` when lowering
/// them reported nothing last time.
pub fn resolve_again(
    package: &mut Package,
    files: &[(ModulePath, ast::File)],
    roots: &Roots,
    old: &mut Package,
    before: &Resolved,
    edited: &[bool],
) -> (ErrorSink, Resolved, Relowered) {
    let mut sink = ErrorSink::new();
    let (resolved, relowered) = Resolver::new(package, &mut sink, roots).run_again(
        files,
        &mut Old::Resident(old),
        before,
        edited,
    );
    sink.sort();
    (sink, resolved, relowered)
}

/// std's front end over every std file, for [`resolve_from_std`].
pub struct StdSnapshot<'a> {
    pub package: &'a Package,
    /// With [`Resolved::note_std_deps`] noted.
    pub resolved: &'a Resolved,
    /// Each file of `resolved` and the id its spans carry.
    pub files: &'a [(ModulePath, FileId)],
    pub layout: &'a StdLayout,
}

/// [`resolve_recorded`] for `package`, collected from `files` (whose
/// spans carry `ids`) under `roots.layout`, taking a std file's items and
/// bodies from `std` when lowering them here cannot differ: `std` was laid
/// out alike, this package has every std file they name, and none of its
/// own impls answers a lookup their bodies made of a std type's impls.
/// Every other file is lowered.
pub fn resolve_from_std(
    package: &mut Package,
    files: &[(ModulePath, ast::File)],
    ids: &[FileId],
    roots: &Roots,
    std: &StdSnapshot<'_>,
) -> (ErrorSink, Resolved, Relowered) {
    let same = roots.layout.as_deref() == Some(std.layout)
        && std.resolved.deps.len() == std.resolved.files.len();
    debug_assert!(
        same || roots.layout.is_none(),
        "a snapshot of another layout"
    );
    let selected: FxHashSet<&ModulePath> = files.iter().map(|(path, _)| path).collect();
    let at_of: FxHashMap<&ModulePath, usize> = (std.files.iter().enumerate())
        .map(|(at, (path, _))| (path, at))
        .collect();
    let mut before = Resolved {
        files: vec![FileBodies::default(); files.len()],
        ..Resolved::default()
    };
    let (mut edited, mut moves) = (vec![true; files.len()], vec![None; files.len()]);
    for (index, (path, _)) in files.iter().enumerate() {
        let Some(&at) = at_of.get(path).filter(|_| same && path.is_std()) else {
            continue;
        };
        let prev = &std.resolved.files[at];
        // std regions line up by construction.
        let start = std.layout.bodies(path).map(|range| range.start);
        debug_assert_eq!(Some(prev.region.start), start, "{path:?}");
        if Some(prev.region.start) == start
            && !(prev.reported || prev.items_reported)
            && std.resolved.deps[at]
                .iter()
                .all(|dep| selected.contains(dep))
        {
            before.files[index] = prev.clone();
            edited[index] = false;
            moves[index] = Some(Move {
                from: std.files[at].1,
                to: ids[index],
            });
        }
    }
    let mut sink = ErrorSink::new();
    let (resolved, mut relowered) = Resolver::new(package, &mut sink, roots).run_again(
        files,
        &mut Old::Std(std.package, moves),
        &before,
        &edited,
    );
    sink.sort();
    // Taken whole, and so is every std file it names, transitively. Global
    // lowers the others in id order, seeing only earlier items' bounds: a
    // later std file one names, transitively, is lowered there too.
    let std_at: Vec<(&ModulePath, usize)> = (files.iter())
        .filter(|(path, _)| path.is_std())
        .filter_map(|(path, _)| Some((path, *at_of.get(path)?)))
        .collect();
    let pos = |path: &ModulePath| std.layout.items(path).map(|range| range.start);
    let mut fixed: FxHashSet<&ModulePath> = (files.iter().enumerate())
        .filter(|&(index, _)| !edited[index] && relowered.kept[index])
        .map(|(_, (path, _))| path)
        .collect();
    loop {
        let before = fixed.len();
        let deps = &std.resolved.deps;
        let mut drop: FxHashSet<&ModulePath> = (std_at.iter())
            .filter(|&&(path, at)| {
                fixed.contains(path) && !deps[at].iter().all(|dep| fixed.contains(dep))
            })
            .map(|&(path, _)| path)
            .collect();
        for &(lowered, at) in std_at.iter().filter(|(path, _)| !fixed.contains(path)) {
            let (mut seen, mut stack) = (FxHashSet::default(), vec![at]);
            while let Some(at) = stack.pop() {
                for dep in &std.resolved.deps[at] {
                    let Some(&next) = at_of.get(dep).filter(|_| selected.contains(dep)) else {
                        continue;
                    };
                    if seen.insert(dep) {
                        stack.push(next);
                        if fixed.contains(dep) && pos(dep) > pos(lowered) {
                            drop.insert(dep);
                        }
                    }
                }
            }
        }
        fixed.retain(|path| !drop.contains(path));
        if fixed.len() == before {
            break;
        }
    }
    let mut ranges: Vec<Range<u32>> = (fixed.iter())
        .flat_map(|&path| {
            let module = std.layout.module_slot(path).map(|slot| slot..slot + 1);
            [module, std.layout.items(path), std.layout.bodies(path)]
        })
        .flatten()
        .filter(|range| !range.is_empty())
        .collect();
    ranges.sort_unstable_by_key(|range| range.start);
    relowered.from_std = ranges;
    (sink, resolved, relowered)
}

/// Where [`Resolver::run_again`] takes unedited files' items and bodies.
enum Old<'p> {
    /// The last build's package: they move out.
    Resident(&'p mut Package),
    /// std's front: cloned, spans moved per file index.
    Std(&'p Package, Vec<Option<Move>>),
}

impl Old<'_> {
    fn package(&self) -> &Package {
        match self {
            Old::Resident(package) => package,
            Old::Std(package, _) => package,
        }
    }

    fn cloned<T: Clone + Rehome>(
        moves: &[Option<Move>],
        at: usize,
        value: Option<&T>,
    ) -> Option<T> {
        let mut value = value?.clone();
        if let Some(by) = moves[at] {
            value.rehome(by);
        }
        Some(value)
    }

    fn take_item(&mut self, id: DefId, at: usize) -> Option<hir::ItemKind> {
        match self {
            Old::Resident(package) => package.items.remove(&id),
            Old::Std(package, moves) => Old::cloned(moves, at, package.item(id)),
        }
    }

    fn take_body(&mut self, id: DefId, at: usize) -> Option<hir::Body> {
        match self {
            Old::Resident(package) => package.bodies.remove(&id),
            Old::Std(package, moves) => Old::cloned(moves, at, package.bodies.get(&id)),
        }
    }

    fn def(&self, id: DefId, at: usize) -> hir::DefData {
        match self {
            Old::Resident(package) => package.def(id).clone(),
            Old::Std(package, moves) => {
                Old::cloned(moves, at, Some(package.def(id))).expect("a definition")
            }
        }
    }
}

/// Why an import could not be resolved.
#[derive(Debug, Clone, Copy)]
enum Reason {
    /// A name in the path does not exist.
    Missing,
    /// The name belongs to another import that has not resolved, so the two
    /// can only be a cycle.
    Waiting,
    /// A relative path (`self::`, `super::`).
    Relative,
}

/// The names an item's signature is resolved in.
#[derive(Clone)]
struct Ctx {
    module: DefId,
    /// The definition whose signature is being lowered.
    owner: DefId,
    /// The type parameters in scope, with the definition each introduced.
    generics: Vec<(Symbol, DefId)>,
    /// The impl or trait whose associated items `Self` names.
    self_ty: Option<DefId>,
    /// The parameters of the items a body's nested item is written in.
    /// A nested item sees none of them, so naming one is `E0812`.
    outer: Vec<Symbol>,
    /// Whether an enclosing item declares a `Self`, which a nested
    /// item may not name either.
    outer_self: bool,
}

impl Ctx {
    fn new(module: DefId) -> Ctx {
        Ctx {
            module,
            owner: module,
            generics: Vec::new(),
            self_ty: None,
            outer: Vec::new(),
            outer_self: false,
        }
    }

    /// The parameters an enclosing item declared, which a nested item
    /// may not use.
    fn hidden(&self, name: Symbol) -> bool {
        self.outer.contains(&name)
    }
}

/// The definitions of a list of items, consumed in declaration order.
struct Cursor {
    ids: Vec<DefId>,
    pos: usize,
}

/// Where definitions are read and written: the package, or, for one file's
/// bodies on a worker thread, the package shared and what those add.
enum Store<'a> {
    Own(&'a mut Package),
    Shared(&'a Package, Box<Overlay>),
}

/// What one file's bodies add to a shared package, in the order the
/// sequential pass adds it.
#[derive(Default)]
struct Overlay {
    /// The index of its first definition.
    start: u32,
    defs: Vec<hir::DefData>,
    /// The whole child list of every parent that gained a child.
    children: FxHashMap<DefId, Vec<DefId>>,
    items: Vec<(DefId, hir::ItemKind)>,
    bodies: Vec<(DefId, hir::Body)>,
    /// The latest entry of `items` and of `bodies` for a definition.
    item_at: FxHashMap<DefId, usize>,
    body_at: FxHashMap<DefId, usize>,
}

impl Store<'_> {
    fn base(&self) -> &Package {
        match self {
            Store::Own(package) => package,
            Store::Shared(package, _) => package,
        }
    }

    fn own(&mut self) -> &mut Package {
        match self {
            Store::Own(package) => package,
            Store::Shared(..) => unreachable!("only bodies are lowered on a shared package"),
        }
    }

    fn len(&self) -> u32 {
        match self {
            Store::Own(package) => package.len(),
            Store::Shared(_, overlay) => overlay.start + overlay.defs.len() as u32,
        }
    }

    fn alloc(&mut self, data: hir::DefData) -> DefId {
        match self {
            Store::Own(package) => package.alloc(data),
            Store::Shared(base, overlay) => {
                let id = DefId::new(base.pkg, overlay.start + overlay.defs.len() as u32);
                if let Some(parent) = data.parent {
                    (overlay.children.entry(parent))
                        .or_insert_with(|| base.children(parent).to_vec())
                        .push(id);
                }
                overlay.defs.push(data);
                id
            }
        }
    }

    #[inline]
    fn def(&self, id: DefId) -> &hir::DefData {
        match self {
            // In `overlay`: wraps below its start.
            Store::Shared(_, overlay)
                if id.index.wrapping_sub(overlay.start) < overlay.defs.len() as u32 =>
            {
                &overlay.defs[(id.index - overlay.start) as usize]
            }
            _ => self.base().def(id),
        }
    }

    #[inline]
    fn children(&self, id: DefId) -> &[DefId] {
        match self {
            Store::Own(package) => package.children(id),
            Store::Shared(base, overlay) => overlay
                .children
                .get(&id)
                .map_or_else(|| base.children(id), Vec::as_slice),
        }
    }

    fn child_named(&self, id: DefId, name: Symbol, type_ns: bool) -> Option<DefId> {
        match self {
            Store::Own(package) => package.child_named(id, name, type_ns),
            Store::Shared(..) => self.children(id).iter().copied().find(|&child| {
                let data = self.def(child);
                data.name == name
                    && if type_ns {
                        data.kind.in_type_ns()
                    } else {
                        data.kind.in_value_ns()
                    }
            }),
        }
    }

    #[inline]
    fn item(&self, id: DefId) -> Option<&hir::ItemKind> {
        match self {
            Store::Own(package) => package.item(id),
            Store::Shared(base, overlay) => match overlay.item_at.get(&id) {
                Some(&at) => Some(&overlay.items[at].1),
                None => base.item(id),
            },
        }
    }

    fn body(&self, id: DefId) -> &hir::Body {
        match self {
            Store::Own(package) => package.body(id),
            Store::Shared(base, overlay) => match overlay.body_at.get(&id) {
                Some(&at) => &overlay.bodies[at].1,
                None => base.body(id),
            },
        }
    }

    fn set_item(&mut self, id: DefId, kind: hir::ItemKind) {
        match self {
            Store::Own(package) => package.set_item(id, kind),
            Store::Shared(_, overlay) => {
                overlay.item_at.insert(id, overlay.items.len());
                overlay.items.push((id, kind));
            }
        }
    }

    fn set_body(&mut self, id: DefId, body: hir::Body) {
        match self {
            Store::Own(package) => package.set_body(id, body),
            Store::Shared(_, overlay) => {
                overlay.body_at.insert(id, overlay.bodies.len());
                overlay.bodies.push((id, body));
            }
        }
    }

    fn iter_defs(&self) -> Box<dyn Iterator<Item = (DefId, &hir::DefData)> + '_> {
        match self {
            Store::Own(package) => Box::new(package.iter_defs()),
            Store::Shared(base, overlay) => {
                let (pkg, start) = (base.pkg, overlay.start);
                let added = (overlay.defs.iter().enumerate())
                    .map(move |(at, data)| (DefId::new(pkg, start + at as u32), data));
                // In id order; a std file's overlay fills base holes.
                Box::new(
                    (base.iter_defs_in(0..start))
                        .chain(added)
                        .chain(base.iter_defs_in(start..base.len())),
                )
            }
        }
    }
}

/// The names one module imported, by namespace: a module `helper` and a
/// function `helper` brought in together do not collide.
#[derive(Default, Clone)]
struct Imported {
    type_ns: FxHashMap<Symbol, DefId>,
    value_ns: FxHashMap<Symbol, DefId>,
}

/// A name of a module in the type (`true`) or value namespace.
type Slot = (DefId, Symbol, bool);

/// What `inherit_globs` keeps between rounds.
#[derive(Default)]
struct GlobState {
    /// `(module, target, re-exports)` of each glob whose path resolved.
    links: Vec<(DefId, DefId, bool)>,
    /// What an explicit `use` bound.
    named: FxHashSet<Slot>,
    /// The module inside which a re-exported private import is visible.
    homes: FxHashMap<DefId, FxHashMap<(Symbol, bool), DefId>>,
}

/// What a worker thread lowering one file's bodies reads.
struct Shared<'s> {
    package: &'s Package,
    roots: &'s Roots,
    modules: &'s FxHashMap<ModulePath, DefId>,
    imports: &'s FxHashMap<DefId, Imported>,
    reexports: &'s FxHashMap<DefId, FxHashMap<Symbol, DefId>>,
    packaged: &'s FxHashSet<(DefId, Symbol)>,
    ambiguous: &'s FxHashSet<Slot>,
    /// The visibility reports already made, so a retry does not repeat
    /// one and a suppressed retry does not lose one.
    reported_private: &'s FxHashSet<(u32, u32, DefId)>,
    test_modules: &'s FxHashSet<DefId>,
    impls: &'s FxHashMap<ImplHead, Vec<DefId>>,
    impl_heads: &'s FxHashMap<DefId, ImplHead>,
    hinted: &'s FxHashSet<(DefId, Symbol)>,
    failed: &'s FxHashMap<Symbol, Vec<DefId>>,
    collected: u32,
}

/// One file's bodies lowered on a worker thread.
struct FileLowered {
    overlay: Overlay,
    sink: ErrorSink,
    owners: Vec<DefId>,
    hinted: FxHashSet<(DefId, Symbol)>,
    weak: Vec<Weak>,
}

impl Shared<'_> {
    /// Lower `file`'s bodies, numbering what they allocate from `start`;
    /// `None` when they filed an impl block, which later files would see.
    fn lower(&self, (path, file): &(ModulePath, ast::File), start: u32) -> Option<FileLowered> {
        let mut sink = ErrorSink::new();
        let overlay = Box::new(Overlay {
            start,
            ..Overlay::default()
        });
        let mut r = Resolver {
            package: Store::Shared(self.package, overlay),
            sink: &mut sink,
            roots: self.roots,
            modules: Cow::Borrowed(self.modules),
            imports: Cow::Borrowed(self.imports),
            reexports: Cow::Borrowed(self.reexports),
            packaged: self.packaged.clone(),
            ambiguous: Cow::Borrowed(self.ambiguous),
            reported_private: self.reported_private.clone(),
            test_modules: self.test_modules.clone(),
            bodies: true,
            pending_bounds: Vec::new(),
            impl_params: Vec::new(),
            impl_bounds: Vec::new(),
            near_locals: Vec::new(),
            cfg_shadow: None,
            lone_name: false,
            block_uses: Vec::new(),
            block_consts: Vec::new(),
            body_seeds: Vec::new(),
            not_prelude: std::cell::OnceCell::new(),
            collected: self.collected,
            owners: Vec::new(),
            sig_items: Vec::new(),
            use_at: None,
            hinted: self.hinted.clone(),
            impls: Cow::Borrowed(self.impls),
            impl_heads: Cow::Borrowed(self.impl_heads),
            by_name: RefCell::default(),
            weak: RefCell::default(),
            failed: Cow::Borrowed(self.failed),
            test_items: FxHashSet::default(),
            call_paren: None,
            alias_heads: FxHashMap::default(),
            supertraits: FxHashMap::default(),
            via_alias: None,
            unsure_inherent: false,
            in_len: false,
            in_pat: false,
            synth_id: SYNTHETIC.0,
        };
        r.lower_file(path, file);
        if matches!(r.impls, Cow::Owned(_)) || matches!(r.impl_heads, Cow::Owned(_)) {
            return None;
        }
        let owners = std::mem::take(&mut r.owners);
        let hinted = std::mem::take(&mut r.hinted);
        let weak = r.weak.take();
        let Store::Shared(_, overlay) = r.package else {
            unreachable!("a worker's package is shared")
        };
        Some(FileLowered {
            overlay: *overlay,
            sink,
            owners,
            hinted,
            weak,
        })
    }
}

/// How many definitions lowering `file`'s bodies allocates: one per closure
/// and what [`Resolver::alloc_item`] allocates for each item in a block.
pub(crate) fn body_defs(file: &ast::File) -> u32 {
    use shiba_ast::visit::Visitor;
    struct Count(u32);
    impl<'ast> Visitor<'ast> for Count {
        fn walk_expr(&mut self, expr: &'ast ast::Expr) {
            if let ast::ExprKind::Closure(..) = expr.kind {
                self.0 += 1;
            }
            shiba_ast::visit::walk::expr(self, expr);
        }

        fn walk_stmt(&mut self, stmt: &'ast ast::Stmt) {
            match &stmt.kind {
                ast::StmtKind::Item(item) => {
                    let generics = |generics: &ast::Generics| {
                        let params = generics.params.iter();
                        params
                            .filter(|param| !matches!(param, ast::GenericParam::Lifetime(_)))
                            .count() as u32
                    };
                    let fields = |kind: &ast::StructKind| match kind {
                        ast::StructKind::Named(fields) | ast::StructKind::Tuple(fields) => {
                            fields.len() as u32
                        }
                        ast::StructKind::Unit => 0,
                    };
                    self.0 += match &item.kind {
                        ast::ItemKind::Fn(decl) => 1 + generics(&decl.generics),
                        ast::ItemKind::Struct(decl) => {
                            1 + fields(&decl.kind) + generics(&decl.generics)
                        }
                        ast::ItemKind::Enum(decl) => {
                            let variants = decl.variants.iter().map(|variant| {
                                1 + u32::from(variant.discr.is_some())
                                    + match &variant.kind {
                                        ast::VariantKind::Unit => 0,
                                        ast::VariantKind::Tuple(types) => types.len() as u32,
                                        ast::VariantKind::Struct(fields) => fields.len() as u32,
                                    }
                            });
                            1 + variants.sum::<u32>() + generics(&decl.generics)
                        }
                        ast::ItemKind::Const(_) | ast::ItemKind::Static(_) => 1,
                        ast::ItemKind::TypeAlias(alias) => 1 + generics(&alias.generics),
                        // Not allocated, so its bodies are not lowered.
                        _ => return,
                    };
                    self.walk_item(item);
                }
                ast::StmtKind::Let(pat, ty, value) => {
                    self.walk_pattern(pat);
                    if let Some(ty) = ty {
                        self.walk_type(ty);
                    }
                    if let Some(value) = value {
                        self.walk_expr(value);
                    }
                }
                ast::StmtKind::Expr(expr) => self.walk_expr(expr),
            }
        }
    }
    let mut count = Count(0);
    count.walk_file(file);
    count.0
}

struct Resolver<'a> {
    package: Store<'a>,
    sink: &'a mut ErrorSink,
    roots: &'a Roots,
    modules: Cow<'a, FxHashMap<ModulePath, DefId>>,
    /// The names each module has imported, by namespace.
    imports: Cow<'a, FxHashMap<DefId, Imported>>,
    /// The names a module's `pub use` declarations export: what a path may
    /// reach through it.
    reexports: Cow<'a, FxHashMap<DefId, FxHashMap<Symbol, DefId>>>,
    /// `(module, name)` of the re-exports a `pub(package) use` made.
    /// Such a name is in scope for the package's own modules and no other's,
    /// so a glob in a dependent package must not see it (rustc's E0603).
    packaged: FxHashSet<(DefId, Symbol)>,
    /// Names two globs give, one through a private import: an error
    /// where used.
    ambiguous: Cow<'a, FxHashSet<Slot>>,
    /// The `(file, lo, item)` triples `require_visible` has already
    /// reported. The site is the written name's own span, so `{hidden, hidden}`
    /// reports twice as rustc does; a retried import re-checks visibility and
    /// only a repeat at the same span is dropped, because suppressing the
    /// retry's check altogether loses a real error.
    reported_private: FxHashSet<(u32, u32, DefId)>,
    /// Whether the pass that lowers bodies has begun.
    bodies: bool,
    /// The where-clause of the signature being lowered, so `F::Err` in its
    /// parameters or result finds the trait `F: FromStr` names.
    pending_bounds: Vec<hir::WhereBound>,
    /// The anonymous type parameters still to be handed to the `impl Trait`
    /// parameter types being lowered, in source order.
    impl_params: Vec<DefId>,
    /// The bounds those parameters took.
    impl_bounds: Vec<hir::WhereBound>,
    /// The locals in scope at an unresolved name, for its suggestions.
    near_locals: Vec<Symbol>,
    /// Set while resolving the arguments of a `cfg(..)` call that a user `cfg` takes.
    cfg_shadow: Option<&'static str>,
    /// The unresolved name is a one-segment path, so never a module's prefix.
    lone_name: bool,
    /// The names `use` binds in the enclosing blocks, innermost last, each with the fn of its block.
    block_uses: Vec<(Symbol, DefId, DefId)>,
    /// The constants, statics and fns of the enclosing blocks, each with the length `block_uses`
    /// had: what comes after is further in. Then the fn of the block.
    block_consts: Vec<(DefId, usize, DefId)>,
    /// What [`Lowering`] seeds a body's outermost scope with; see
    /// [`Lowering::local_item`]. Empty outside a block-item lowering.
    body_seeds: Vec<(Symbol, DefId)>,
    /// The `#[not_prelude]` traits, found once.
    not_prelude: std::cell::OnceCell<Vec<DefId>>,
    /// How many definitions there were before any body was lowered.
    collected: u32,
    /// The collected definitions the file being lowered gave a body,
    /// initializer or item while lowering bodies.
    owners: Vec<DefId>,
    /// The definitions given an item while lowering signatures.
    sig_items: Vec<DefId>,
    /// Where a `use` goes in the file being lowered: before its first one.
    use_at: Option<Span>,
    /// The (module, name) pairs whose import fix is already certain.
    hinted: FxHashSet<(DefId, Symbol)>,
    /// The impl blocks lowered so far, by the head of their self type and in
    /// definition order: what `Type::name` searches.
    impls: Cow<'a, FxHashMap<ImplHead, Vec<DefId>>>,
    /// The head each of those impls is filed under.
    impl_heads: Cow<'a, FxHashMap<DefId, ImplHead>>,
    /// What each type alias starts with, until its item is lowered.
    alias_heads: FxHashMap<DefId, ImplHead>,
    /// Each trait's supertraits, until its item is lowered.
    supertraits: FxHashMap<DefId, Vec<DefId>>,
    /// Each large module's children by name, and how many it indexed;
    /// children are only appended.
    by_name: RefCell<FxHashMap<DefId, ByName>>,
    /// Items whose header failed to parse, with the modules
    /// they were declared in.
    failed: Cow<'a, FxHashMap<Symbol, Vec<DefId>>>,
    /// `(module, name)` of each item only a `cfg(test)` build keeps.
    test_items: FxHashSet<(DefId, Symbol)>,
    /// The modules holding a `#[test]`/`#[bench]` item, directly or
    /// below, which the generated runner names by path.
    test_modules: FxHashSet<DefId>,
    /// [`FileBodies::weak`] of the file being lowered.
    weak: RefCell<Vec<Weak>>,
    /// The parentheses of the call whose callee is being lowered, so a
    /// fix that names a variant can drop them.
    call_paren: Option<Span>,
    /// The type alias the last path's associated item was reached through.
    via_alias: Option<DefId>,
    /// Set by `path_res` for a `Self::name` that an inherent item may be: only typeck
    /// can tell whether its impl applies.
    unsure_inherent: bool,
    /// Whether an array length or const argument is being lowered: typeck picks no
    /// impl there.
    in_len: bool,
    /// Whether `path_res` is asked for a pattern's path, which may be a const.
    in_pat: bool,
    /// The next id of a node lowering made up, counting down from
    /// [`SYNTHETIC`] and reset per file, so a file's ids are its own.
    synth_id: u32,
}

/// A module's children by name, and how many of them are in it.
type ByName = (usize, FxHashMap<Symbol, Vec<DefId>>);

/// What an impl block's self type starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ImplHead {
    Def(DefId),
    Prim(hir::PrimTy),
}

/// How many types `ty` is made of, up to a little over `max`.
fn type_size(ty: &HirType, max: usize) -> usize {
    let all = |list: &[HirType]| {
        (list.iter()).fold(1, |sum, ty| {
            if sum > max {
                sum
            } else {
                sum + type_size(ty, max)
            }
        })
    };
    match &ty.kind {
        hir::TypeKind::Res(_, list) | hir::TypeKind::Tuple(list) => all(list),
        hir::TypeKind::Ref(_, _, ty)
        | hir::TypeKind::Ptr(_, ty)
        | hir::TypeKind::Array(ty, _)
        | hir::TypeKind::Slice(ty) => 1 + type_size(ty, max),
        _ => 1,
    }
}

/// The const parameter that a length or const argument is.
fn const_param(expr: &HirExpr) -> Option<DefId> {
    match &expr.kind {
        hir::ExprKind::Res(Res::Def(id), _) => Some(*id),
        _ => None,
    }
}

/// `ty` with `args` for an alias's parameters; what is not looked into becomes
/// [`hir::TypeKind::Infer`], which may be anything.
fn put_in(ty: &HirType, args: &[(DefId, &HirType)]) -> HirType {
    if args.is_empty() {
        return ty.clone();
    }
    let all = |list: &[HirType]| list.iter().map(|ty| put_in(ty, args)).collect();
    let one = |ty: &HirType| Box::new(put_in(ty, args));
    let kind = match &ty.kind {
        hir::TypeKind::Res(Res::Def(id), _) if args.iter().any(|(param, _)| param == id) => {
            let arg = args.iter().find(|(param, _)| param == id);
            return arg.expect("found above").1.clone();
        }
        hir::TypeKind::Res(res, inner) => hir::TypeKind::Res(*res, all(inner)),
        hir::TypeKind::Ref(life, mutability, inner) => {
            hir::TypeKind::Ref(*life, *mutability, one(inner))
        }
        hir::TypeKind::Ptr(mutability, inner) => hir::TypeKind::Ptr(*mutability, one(inner)),
        hir::TypeKind::Slice(inner) => hir::TypeKind::Slice(one(inner)),
        hir::TypeKind::Tuple(items) => hir::TypeKind::Tuple(all(items)),
        hir::TypeKind::Lifetime(name) => hir::TypeKind::Lifetime(*name),
        hir::TypeKind::Never => hir::TypeKind::Never,
        hir::TypeKind::Const(expr) => {
            let id = const_param(expr);
            if let Some((_, arg)) = args.iter().find(|(param, _)| Some(*param) == id) {
                return (*arg).clone();
            }
            match expr.kind {
                hir::ExprKind::Lit(_) => ty.kind.clone(),
                _ => hir::TypeKind::Infer,
            }
        }
        _ => hir::TypeKind::Infer,
    };
    HirType { kind, ..ty.clone() }
}

/// Whether two lengths or const arguments are the same: known for literals only.
fn same_const(left: &HirExpr, right: &HirExpr) -> Fit {
    match (&left.kind, &right.kind) {
        (
            hir::ExprKind::Lit(ast::Lit::Int { value: left, .. }),
            hir::ExprKind::Lit(ast::Lit::Int { value: right, .. }),
        ) => {
            if left == right {
                Fit::Yes
            } else {
                Fit::No
            }
        }
        _ => Fit::Maybe,
    }
}

/// Whether an impl applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Fit {
    No,
    Maybe,
    Yes,
}

impl Fit {
    fn and(self, other: Self) -> Self {
        self.min(other)
    }
}

fn impl_head(ty: &HirType) -> Option<ImplHead> {
    match &ty.kind {
        hir::TypeKind::Res(Res::Def(id), _) => Some(ImplHead::Def(*id)),
        hir::TypeKind::Res(Res::Prim(prim), _) => Some(ImplHead::Prim(*prim)),
        _ => None,
    }
}

include!(concat!(env!("OUT_DIR"), "/std_items.rs"));

/// Whether `std::prelude` already brings `name` into scope. Such a name never
/// needs a `use`, so the lazy loader must not load a module for it.
#[must_use]
pub fn in_prelude(name: &str) -> bool {
    STD_PRELUDE.binary_search(&name).is_ok()
}

/// Every name a `std` module exports, for the driver's lazy loader: a bare
/// name in the source may be one of them, and then its module has to be
/// loaded even though nothing writes `std::<module>`.
pub fn std_item_names() -> impl Iterator<Item = &'static str> {
    STD_ITEMS.iter().map(|(item, _)| *item)
}

/// `null` and `Null` are the same name for a variant match — case
/// folded, with `_` removed, so `opt_allow_once` finds `OptAllowOnce`.
fn fold_name(name: &str) -> String {
    (name.chars())
        .filter(|c| *c != '_')
        .flat_map(char::to_lowercase)
        .collect()
}

/// Both names lex the same: `env` never offers `Fn`, `V2` never `Eq`.
fn same_case_class(a: &str, b: &str) -> bool {
    shiba_lexer::classify_ident(a) == shiba_lexer::classify_ident(b)
}

/// Every file's `failed_items`, by the module each was declared in.
fn failed_items(
    files: &[(ModulePath, ast::File)],
    modules: &FxHashMap<ModulePath, DefId>,
) -> FxHashMap<Symbol, Vec<DefId>> {
    let mut out: FxHashMap<Symbol, Vec<DefId>> = FxHashMap::default();
    for (path, file) in files {
        for failed in &file.failed_items {
            let mut at = path.clone();
            at.0.extend(failed.inline.iter().copied());
            if let Some(&module) = modules.get(&at) {
                out.entry(failed.name.name).or_default().push(module);
            }
        }
    }
    out
}

/// Whether the definition is a free function carrying `#[test]` or
/// `#[bench]`, the two the generated runner calls by their path. `#[cfg(test)]`
/// drops both outside a test build (`cfg::retain`), so this is only true of an
/// item that survives there. Only a `DefKind::Fn` counts: rustc rejects
/// `#[test]` on anything else, so a stray attribute on a struct or module must
/// not relax privacy.
fn has_test_attr(data: &hir::DefData) -> bool {
    data.kind == DefKind::Fn
        && data
            .attrs
            .iter()
            .any(|attr| matches!(attr.name.name.as_str(), "test" | "bench"))
}

/// Every module of the package under test that holds a
/// `#[test]`/`#[bench]` item, directly or transitively. A dependency's items
/// are dropped by `cfg::retain` (it keeps neither outside a test build for
/// it), so only the package under test's items are here; `std` checking
/// itself is mounted as a dependency but is the package under test.
fn test_modules(package: &Package) -> FxHashSet<DefId> {
    let mut out = FxHashSet::default();
    for (_, data) in package.iter_defs() {
        if !has_test_attr(data) {
            continue;
        }
        let mut current = data.parent;
        while let Some(at) = current {
            let parent = package.def(at);
            if parent.kind != DefKind::Mod || !out.insert(at) {
                break;
            }
            current = parent.parent;
        }
    }
    out
}

/// Per module, the names a `cfg(test)` build alone declares.
fn test_items(
    files: &[(ModulePath, ast::File)],
    modules: &FxHashMap<ModulePath, DefId>,
) -> FxHashSet<(DefId, Symbol)> {
    let mut out = FxHashSet::default();
    for (path, file) in files {
        if let Some(&module) = modules.get(path) {
            out.extend(file.test_items.iter().map(|name| (module, *name)));
        }
    }
    out
}

/// The std modules with a public item called `name`.
///
/// Public because the driver's lazy loader needs it: a bare `Rc` in the source
/// is reached through `std::rc`, so that module has to be loaded even though
/// nothing writes `std::rc`.
pub fn std_modules(name: &str) -> impl Iterator<Item = &'static str> + use<'_> {
    let start = STD_ITEMS.partition_point(|(item, _)| *item < name);
    STD_ITEMS[start..]
        .iter()
        .take_while(move |(item, _)| *item == name)
        .map(|(_, module)| *module)
}

/// The `impl Trait` types in `decl`'s parameters, outermost first, in the
/// order [`Resolver::ty`] meets them.
pub(crate) fn param_impls(decl: &ast::FnDecl) -> Vec<&ast::Type> {
    fn walk<'a>(ty: &'a ast::Type, out: &mut Vec<&'a ast::Type>) {
        match &ty.kind {
            ast::TypeKind::Impl(refs) => {
                out.push(ty);
                for reference in refs {
                    for arg in &reference.args {
                        walk(arg, out);
                    }
                }
            }
            ast::TypeKind::Path(_, args) | ast::TypeKind::Tuple(args) => {
                for arg in args {
                    walk(arg, out);
                }
            }
            ast::TypeKind::Ref(_, _, inner)
            | ast::TypeKind::Ptr(_, inner)
            | ast::TypeKind::Array(inner, _)
            | ast::TypeKind::ArrayInfer(inner)
            | ast::TypeKind::Slice(inner) => walk(inner, out),
            ast::TypeKind::FnPtr(inputs, output) => {
                for arg in inputs {
                    walk(arg, out);
                }
                if let Some(output) = output {
                    walk(output, out);
                }
            }
            ast::TypeKind::Dyn(refs, _) => {
                for reference in refs {
                    reference.args.iter().for_each(|arg| walk(arg, out));
                }
            }
            ast::TypeKind::Qualifier(args) => {
                for arg in args {
                    walk(arg, out);
                }
            }
            ast::TypeKind::QPath(inner, _, _) | ast::TypeKind::QSelf(inner, _) => walk(inner, out),
            ast::TypeKind::Never | ast::TypeKind::Infer | ast::TypeKind::Const(_) => {}
        }
    }
    let mut out = Vec::new();
    for param in &decl.params {
        if let ast::Param::Named(named) = param {
            walk(&named.ty, &mut out);
        }
    }
    out
}

/// Whether a trait method's `-> impl Trait` becomes a hidden associated
/// type: the method has no body and no type or const parameters, written or
/// anonymous.
pub(crate) fn returns_opaque_assoc(decl: &ast::FnDecl) -> bool {
    decl.body.is_none()
        && matches!(&decl.ret, Some(ty) if matches!(ty.kind, ast::TypeKind::Impl(_)))
        && decl
            .generics
            .params
            .iter()
            .all(|param| matches!(param, ast::GenericParam::Lifetime(_)))
        && param_impls(decl).is_empty()
}

/// The name of a lifetime argument (`'a`), which the parser keeps as a
/// one-segment path spelled with its quote.
pub(crate) fn lifetime_arg(ty: &ast::Type) -> Option<Symbol> {
    let ast::TypeKind::Path(path, args) = &ty.kind else {
        return None;
    };
    if !args.is_empty() || path.segments.len() != 1 {
        return None;
    }
    let name = path.segments[0].name.as_str();
    name.strip_prefix('\'').map(Symbol::intern)
}

/// The name an anonymous `impl Trait` parameter shows in messages.
pub(crate) fn impl_param_name(ty: &ast::Type) -> Symbol {
    let ast::TypeKind::Impl(refs) = &ty.kind else {
        return Symbol::intern("impl Trait");
    };
    let names: Vec<&str> = refs
        .iter()
        .filter_map(|reference| reference.path.segments.last())
        .map(|segment| segment.name.as_str())
        .collect();
    Symbol::intern(&format!("impl {}", names.join(" + ")))
}

impl<'a> Resolver<'a> {
    fn new(package: &'a mut Package, sink: &'a mut ErrorSink, roots: &'a Roots) -> Resolver<'a> {
        let mut impls: FxHashMap<ImplHead, Vec<DefId>> = FxHashMap::default();
        let mut impl_heads = FxHashMap::default();
        for (id, data) in package.iter_defs() {
            if data.kind != DefKind::Impl {
                continue;
            }
            if let Some(hir::ItemKind::Impl(decl)) = package.item(id) {
                if let Some(head) = impl_head(&decl.self_ty) {
                    impls.entry(head).or_default().push(id);
                    impl_heads.insert(id, head);
                }
            }
        }
        let test_modules = test_modules(package);
        Resolver {
            impls: Cow::Owned(impls),
            impl_heads: Cow::Owned(impl_heads),
            collected: package.len(),
            test_modules,
            package: Store::Own(package),
            sink,
            roots,
            modules: Cow::Owned(FxHashMap::default()),
            imports: Cow::Owned(FxHashMap::default()),
            reexports: Cow::Owned(FxHashMap::default()),
            packaged: FxHashSet::default(),
            ambiguous: Cow::Owned(FxHashSet::default()),
            reported_private: FxHashSet::default(),
            bodies: false,
            pending_bounds: Vec::new(),
            impl_params: Vec::new(),
            impl_bounds: Vec::new(),
            near_locals: Vec::new(),
            cfg_shadow: None,
            lone_name: false,
            block_uses: Vec::new(),
            block_consts: Vec::new(),
            body_seeds: Vec::new(),
            not_prelude: std::cell::OnceCell::new(),
            owners: Vec::new(),
            sig_items: Vec::new(),
            use_at: None,
            hinted: FxHashSet::default(),
            by_name: RefCell::default(),
            weak: RefCell::default(),
            call_paren: None,
            alias_heads: FxHashMap::default(),
            supertraits: FxHashMap::default(),
            via_alias: None,
            unsure_inherent: false,
            in_len: false,
            in_pat: false,
            synth_id: SYNTHETIC.0,
            failed: Cow::Owned(FxHashMap::default()),
            test_items: FxHashSet::default(),
        }
    }
}

impl Resolver<'_> {
    fn run(mut self, files: &[(ModulePath, ast::File)], threads: usize) -> Resolved {
        // std's files first, so its definitions take the ids they would
        // whatever the user's modules are called.
        let order = std_first_of(files);
        self.build_modules();
        self.failed = Cow::Owned(failed_items(files, &self.modules));
        self.test_items = test_items(files, &self.modules);
        self.resolve_imports();
        let bound = self.bound();
        self.file_impl_heads_early(files, &order);
        let sigs = self.lower_files(files, None, &order);
        self.file_alias_impls();
        self.dependency_inherent();
        self.bodies = true;
        let first = first_of_module(files);
        let threaded = (threads > 1)
            .then(|| self.lower_bodies_on(files, &first, &order, threads))
            .flatten();
        let mut resolved = threaded.unwrap_or_else(|| {
            let mut resolved = Resolved {
                files: vec![FileBodies::default(); files.len()],
                ..Resolved::default()
            };
            for &index in &order {
                let (path, file) = &files[index];
                resolved.files[index] = self.lower_bodies(path, file, first[index]);
            }
            resolved
        });
        for (file, (items, reported, _)) in resolved.files.iter_mut().zip(sigs) {
            (file.items, file.items_reported) = (items, reported);
        }
        resolved.overflowed = self.package.base().overflowed();
        resolved.bound = bound;
        resolved.modules = files
            .iter()
            .map(|(path, _)| self.modules.get(path).copied())
            .collect();
        resolved
    }

    /// What the user modules' `use`s bound.
    fn bound(&self) -> Vec<Bound> {
        let mut out = Vec::new();
        for (&module, names) in &*self.imports {
            if self.package.def(self.package_of(module)).name.as_str() == "std" {
                continue;
            }
            let uses = self.package.base().imports.get(&module);
            let shared =
                || (uses.into_iter().flatten()).filter(|import| import.vis != Vis::Private);
            let all = shared().any(|import| import.glob);
            let some: FxHashSet<Symbol> = shared().flat_map(import_names).collect();
            for (type_ns, table) in [(true, &names.type_ns), (false, &names.value_ns)] {
                out.extend(table.iter().map(|(&name, &target)| Bound {
                    module,
                    name,
                    type_ns,
                    target,
                    exported: all || some.contains(&name),
                }));
            }
        }
        out
    }

    /// The pass [`resolve_again`] describes.
    fn run_again(
        mut self,
        files: &[(ModulePath, ast::File)],
        old: &mut Old<'_>,
        before: &Resolved,
        edited: &[bool],
    ) -> (Resolved, Relowered) {
        let order = std_first_of(files);
        self.build_modules();
        self.failed = Cow::Owned(failed_items(files, &self.modules));
        self.test_items = test_items(files, &self.modules);
        self.resolve_imports();
        let bound = self.bound();
        self.file_impl_heads_early(files, &order);
        let sigs = self.lower_files(files, Some((old, before, edited)), &order);
        self.file_alias_impls();
        self.dependency_inherent();
        self.bodies = true;
        let first = first_of_module(files);
        let mut resolved = Resolved {
            files: vec![FileBodies::default(); files.len()],
            bound,
            modules: files
                .iter()
                .map(|(path, _)| self.modules.get(path).copied())
                .collect(),
            ..Resolved::default()
        };
        let mut relowered = Relowered {
            ranges: Vec::new(),
            old: Vec::new(),
            locals_only: true,
            signatures: sigs.iter().filter(|(_, _, lowered)| *lowered).count(),
            kept: vec![false; files.len()],
            from_std: Vec::new(),
        };
        let only_locals = |package: &Package, range: Range<u32>| {
            range.map(|index| DefId::new(package.pkg, index)).all(|id| {
                matches!(
                    package.def(id).kind,
                    DefKind::Closure
                        | DefKind::Fn
                        | DefKind::Const
                        | DefKind::Static
                        | DefKind::TypeParam
                        | DefKind::ConstParam
                )
            })
        };
        for &index in &order {
            let (path, file) = &files[index];
            let prev = &before.files[index];
            let laid = self.body_range(path);
            let start = laid
                .as_ref()
                .map_or_else(|| self.package.len(), |range| range.start);
            // A diagnostic may point into an edited file, so it is not replayed.
            if !edited[index]
                && prev.region.start == start
                && !prev.reported
                && (matches!(old, Old::Resident(_)) || !self.answered_outside_std(&prev.weak))
            {
                self.transplant(old, prev, laid.is_some(), index);
                resolved.files[index] = prev.clone();
                relowered.kept[index] = true;
                continue;
            }
            relowered.locals_only &= only_locals(old.package(), prev.region.clone());
            relowered.old.push(prev.region.clone());
            let lowered = self.lower_bodies(path, file, first[index]);
            relowered.locals_only &= only_locals(self.package.base(), lowered.region.clone());
            relowered.ranges.push(lowered.region.clone());
            resolved.files[index] = lowered;
        }
        for (file, (items, reported, _)) in resolved.files.iter_mut().zip(sigs) {
            (file.items, file.items_reported) = (items, reported);
        }
        resolved.overflowed = self.package.base().overflowed();
        (resolved, relowered)
    }

    /// Every file's [`Self::lower_bodies`] on `threads` threads, each file's
    /// definitions numbered from where the sequential pass starts them, and
    /// added to the package in file order. `None`, with nothing changed, when
    /// a file's bodies allocated other than [`body_defs`] foresaw or filed an
    /// impl block.
    fn lower_bodies_on(
        &mut self,
        files: &[(ModulePath, ast::File)],
        first: &[bool],
        order: &[usize],
        threads: usize,
    ) -> Option<Resolved> {
        let work: Vec<usize> = order
            .iter()
            .copied()
            .filter(|&index| first[index])
            .collect();
        if work.len() < 2 {
            return None;
        }
        // Counted on the threads too; it walks every body.
        let counts = parallel_map(threads, files, |(_, file)| body_defs(file));
        // The files are numbered in `order`, so a file's region starts
        // where the files before it in that order end; a laid-out std
        // file's at its body range.
        let mut spans = vec![0u32..0; order.len()];
        let mut next = self.package.len();
        for (at, &index) in order.iter().enumerate() {
            let count = if first[index] { counts[index] } else { 0 };
            spans[at] = match self.body_range(&files[index].0) {
                // The sequential pass flags the overflow.
                Some(range) if count > range.end - range.start => return None,
                Some(range) => range.start..range.start + count,
                None => {
                    next += count;
                    next - count..next
                }
            };
        }
        let at_of: FxHashMap<usize, usize> = (order.iter().copied())
            .enumerate()
            .map(|(at, index)| (index, at))
            .collect();
        let shared = Shared {
            package: self.package.base(),
            roots: self.roots,
            modules: &self.modules,
            imports: &self.imports,
            reexports: &self.reexports,
            packaged: &self.packaged,
            ambiguous: &self.ambiguous,
            reported_private: &self.reported_private,
            test_modules: &self.test_modules,
            impls: &self.impls,
            impl_heads: &self.impl_heads,
            hinted: &self.hinted,
            failed: &self.failed,
            collected: self.collected,
        };
        let done = parallel_map(threads, &work, |&index| {
            let at = at_of[&index];
            let lowered = shared.lower(&files[index], spans[at].start)?;
            let end = lowered.overlay.start + lowered.overlay.defs.len() as u32;
            (end == spans[at].end).then_some(lowered)
        });
        let mut lowered: Vec<Option<FileLowered>> = files.iter().map(|_| None).collect();
        for (index, file) in work.into_iter().zip(done) {
            lowered[index] = Some(file?);
        }
        let mut resolved = Resolved {
            files: vec![FileBodies::default(); files.len()],
            ..Resolved::default()
        };
        for (at, &index) in order.iter().enumerate() {
            let start = spans[at].start;
            let Some(mut file) = lowered[index].take() else {
                resolved.files[index] = FileBodies {
                    region: start..start,
                    ..FileBodies::default()
                };
                continue;
            };
            debug_assert_eq!(start, file.overlay.start, "a file's bodies start in order");
            let laid = self.body_range(&files[index].0);
            if let Some(range) = laid.clone() {
                self.package.own().seek(range);
            } else {
                debug_assert_eq!(start, self.package.len(), "a file's bodies start in order");
            }
            for data in file.overlay.defs {
                self.package.alloc(data);
            }
            if laid.is_some() {
                self.package.own().unseek();
            }
            for (id, item) in file.overlay.items {
                self.set_item(id, item);
            }
            for (id, body) in file.overlay.bodies {
                self.package.set_body(id, body);
            }
            self.hinted.extend(file.hinted);
            resolved.files[index] = FileBodies {
                region: start..spans[at].end,
                owners: file.owners,
                reported: !file.sink.is_empty(),
                weak: file.weak,
                ..FileBodies::default()
            };
            self.sink.extend(file.sink.take());
        }
        #[cfg(test)]
        THREADED.set(true);
        Some(resolved)
    }

    /// Lower the bodies of one file, recording what that did.
    fn lower_bodies(&mut self, path: &ModulePath, file: &ast::File, first: bool) -> FileBodies {
        let laid = self.body_range(path);
        let start = laid
            .as_ref()
            .map_or_else(|| self.package.len(), |range| range.start);
        let reported = self.sink.len();
        if first {
            if let Some(range) = laid.clone() {
                self.package.own().seek(range);
            }
            self.lower_file(path, file);
        }
        let end = match laid {
            Some(range) => {
                self.package.own().unseek();
                // Up to the first hole left, so no region holds one.
                let package = self.package.base();
                (start..range.end)
                    .find(|&index| package.is_hole(DefId::new(package.pkg, index)))
                    .unwrap_or(range.end)
            }
            None => self.package.len(),
        };
        FileBodies {
            region: start..end,
            owners: std::mem::take(&mut self.owners),
            reported: self.sink.len() > reported,
            weak: self.weak.take(),
            ..FileBodies::default()
        }
    }

    /// Take a file's lowered bodies from `old`, whose definitions up to
    /// `self.collected` are this package's, and whose `prev.region` lines up;
    /// `laid` when that region is a std file's layout holes.
    fn transplant(&mut self, old: &mut Old<'_>, prev: &FileBodies, laid: bool, at: usize) {
        for &owner in &prev.owners {
            if let Some(body) = old.take_body(owner, at) {
                self.package.set_body(owner, body);
            }
            match old.take_item(owner, at) {
                Some(item @ (hir::ItemKind::Const(_) | hir::ItemKind::Static(_))) => {
                    self.set_item(owner, item);
                }
                Some(item) if self.package.item(owner).is_none() => {
                    self.set_item(owner, item);
                }
                _ => {}
            }
        }
        if laid {
            self.package.own().seek(prev.region.clone());
        }
        for index in prev.region.clone() {
            let id = DefId::new(old.package().pkg, index);
            let new = self.package.alloc(old.def(id, at));
            debug_assert_eq!(new, id, "a transplanted region lines up");
            if let Some(item) = old.take_item(id, at) {
                self.set_item(id, item);
            }
            if let Some(body) = old.take_body(id, at) {
                self.package.set_body(id, body);
            }
        }
        if laid {
            self.package.own().unseek();
        }
    }

    /// Whether an impl outside std's ids would answer one of `weak`
    /// before the std impl that did: an inherent one, or any when no trait
    /// impl's own item did.
    fn answered_outside_std(&self, weak: &[Weak]) -> bool {
        let Some(end) = self.roots.layout.as_ref().map(|layout| layout.end()) else {
            return true;
        };
        let inherent = |id: DefId| {
            matches!(
                self.package.item(id),
                Some(hir::ItemKind::Impl(decl)) if decl.trait_ref.is_none()
            )
        };
        weak.iter().any(|&(head, name, by_trait)| {
            (self.impls.get(&head).into_iter().flatten()).any(|&id| {
                id.index >= end
                    && (!by_trait || inherent(id))
                    && (self.child(id, name).is_some() || self.default_item(&[id], name).is_some())
            })
        })
    }

    /// The ids a std file's bodies fill under a layout.
    fn body_range(&self, path: &ModulePath) -> Option<Range<u32>> {
        self.roots.layout.as_ref()?.bodies(path)
    }

    /// Store `id`'s item, filing an impl block under its self type.
    fn set_item(&mut self, id: DefId, kind: hir::ItemKind) {
        if !self.bodies {
            self.sig_items.push(id);
        }
        if self.package.def(id).kind == DefKind::Impl {
            let head = match &kind {
                hir::ItemKind::Impl(decl) => impl_head(&decl.self_ty),
                _ => None,
            };
            self.file_impl_head(id, head.map(|head| self.through_alias(head)));
        }
        self.package.set_item(id, kind);
    }

    /// File `id` under `head` (nowhere, for `None`), replacing whatever it was
    /// filed under. `set_item` and the early pass share it.
    fn file_impl_head(&mut self, id: DefId, head: Option<ImplHead>) {
        if self.impl_heads.get(&id).copied() == head {
            return;
        }
        if let Some(old) = self.impl_heads.to_mut().remove(&id) {
            if let Some(list) = self.impls.to_mut().get_mut(&old) {
                list.retain(|&held| held != id);
            }
        }
        if let Some(head) = head {
            let list = self.impls.to_mut().entry(head).or_default();
            let at = list.partition_point(|held| held.index < id.index);
            list.insert(at, id);
            self.impl_heads.to_mut().insert(id, head);
        }
    }

    /// `E0725`: an inherent impl of a dependency's type, outside it.
    fn dependency_inherent(&mut self) {
        let mut found: Vec<(DefId, Span, Symbol)> = Vec::new();
        for (head, impls) in self.impls.iter() {
            let ImplHead::Def(ty) = *head else { continue };
            let owner = self.package_of(ty);
            if !self.is_dep(owner) {
                continue;
            }
            for &id in impls {
                let Some(hir::ItemKind::Impl(decl)) = self.package.item(id) else {
                    continue;
                };
                if decl.trait_ref.is_none() && self.package_of(id) != owner {
                    found.push((id, decl.self_ty.span, self.package.def(ty).name));
                }
            }
        }
        // `impl dyn dep::Trait`, written out or through aliases.
        for (id, data) in self.package.iter_defs() {
            if data.kind != DefKind::Impl {
                continue;
            }
            let Some(hir::ItemKind::Impl(decl)) = self.package.item(id) else {
                continue;
            };
            if decl.trait_ref.is_some() {
                continue;
            }
            let mut self_ty = &decl.self_ty;
            // Bounded: an alias may name itself (E0701).
            for _ in 0..32 {
                let hir::TypeKind::Res(Res::Def(alias), _) = self_ty.kind else {
                    break;
                };
                match self.package.item(alias) {
                    Some(hir::ItemKind::TypeAlias(hir::TypeAlias { ty: Some(ty), .. })) => {
                        self_ty = ty;
                    }
                    _ => break,
                }
            }
            let hir::TypeKind::Dyn(refs, _) = &self_ty.kind else {
                continue;
            };
            // An auto trait may come before the principal one.
            let principal = refs.iter().find(|reference| {
                let name = self.package.def(reference.trait_).name;
                !matches!(name.as_str(), "Send" | "Sync" | "Static")
                    || self
                        .package
                        .def(self.package_of(reference.trait_))
                        .name
                        .as_str()
                        != "std"
            });
            let Some(reference) = principal else {
                continue;
            };
            let owner = self.package_of(reference.trait_);
            if self.is_dep(owner) && self.package_of(id) != owner {
                let name = self.package.def(reference.trait_).name;
                found.push((id, decl.self_ty.span, name));
            }
        }
        found.sort_unstable_by_key(|&(id, ..)| id.index);
        for (_, span, name) in found {
            let message = format!(
                "`{name}` is not a type this package defines, so `impl` cannot add items to it"
            );
            self.sink
                .emit(Diagnostic::error(codes::E0725, span, message));
        }
    }

    /// File each impl of a type alias under the type it stands for; a
    /// tuple's or an array's is found through its trait.
    fn file_alias_impls(&mut self) {
        let mut found: Vec<(DefId, DefId)> = (self.impls.iter())
            .filter_map(|(head, impls)| match head {
                ImplHead::Def(id) if self.package.def(*id).kind == DefKind::TypeAlias => {
                    Some(impls.iter().map(|&imp| (imp, *id)))
                }
                _ => None,
            })
            .flatten()
            .collect();
        found.sort_unstable_by_key(|(imp, _)| imp.index);
        for (imp, alias) in found {
            let target = self.alias_head(alias);
            if let Some(list) = self.impls.to_mut().get_mut(&ImplHead::Def(alias)) {
                list.retain(|&held| held != imp);
            }
            self.impl_heads.to_mut().remove(&imp);
            if let Some(head) = target {
                let list = self.impls.to_mut().entry(head).or_default();
                let at = list.partition_point(|held| held.index < imp.index);
                list.insert(at, imp);
                self.impl_heads.to_mut().insert(imp, head);
            }
        }
    }

    /// The nominal or primitive type an alias stands for.
    fn alias_head(&self, alias: DefId) -> Option<ImplHead> {
        let mut current = alias;
        // Bounded: an alias may name itself (E0701).
        for _ in 0..32 {
            let head = match self.package.item(current) {
                Some(hir::ItemKind::TypeAlias(item)) => impl_head(item.ty.as_ref()?),
                Some(_) => None,
                None => self.alias_heads.get(&current).copied(),
            };
            match head? {
                ImplHead::Def(id) if self.package.def(id).kind == DefKind::TypeAlias => {
                    current = id;
                }
                head => return Some(head),
            }
        }
        None
    }

    /// `head`, or what it stands for when it is an alias of a type with one.
    fn through_alias(&self, head: ImplHead) -> ImplHead {
        match head {
            ImplHead::Def(id) => self.alias_head(id).unwrap_or(head),
            ImplHead::Prim(_) => head,
        }
    }

    /// `id`, or the struct or enum the alias `id` stands for.
    fn unaliased(&self, id: DefId) -> DefId {
        if self.package.def(id).kind != DefKind::TypeAlias {
            return id;
        }
        match self.alias_head(id) {
            Some(ImplHead::Def(target)) => target,
            _ => id,
        }
    }

    /// Whether `id` is an impl block of no trait.
    fn inherent(&self, id: DefId) -> bool {
        match self.package.item(id) {
            Some(hir::ItemKind::Impl(decl)) => decl.trait_ref.is_none(),
            Some(_) => false,
            // Not lowered yet: `file_impl_heads_early` files no other.
            None => self.impl_heads.contains_key(&id),
        }
    }

    /// The struct or enum the impl block `id` is of.
    fn impl_adt(&self, id: DefId) -> Option<DefId> {
        let Some(hir::ItemKind::Impl(decl)) = self.package.item(id) else {
            return None;
        };
        match decl.self_ty.kind {
            hir::TypeKind::Res(Res::Def(ty), _) => Some(self.unaliased(ty)),
            _ => None,
        }
    }

    /// The one trait in scope in `module` with an associated fn or const
    /// `name`: how an alias of a tuple or an array names its items.
    /// When several have it, the one an impl implements `wanted` for.
    fn scoped_trait_item(
        &self,
        module: DefId,
        name: Symbol,
        wanted: &hir::HirType,
    ) -> Option<DefId> {
        let mut traits: Vec<DefId> = self.roots.prelude.clone();
        let mut at = Some(module);
        while let Some(module) = at {
            traits.extend(self.package.children(module));
            traits.extend(
                self.imports
                    .get(&module)
                    .into_iter()
                    .flat_map(|names| names.type_ns.values().chain(names.value_ns.values())),
            );
            at = self.around_block(module);
        }
        traits.extend(self.block_uses.iter().map(|(_, id, _)| *id));
        traits.retain(|&id| self.package.def(id).kind == DefKind::Trait);
        traits.sort_unstable_by_key(|id| id.index);
        traits.dedup();
        let mut found: Vec<DefId> = (traits.into_iter())
            .filter_map(|id| self.child(id, name))
            .filter(|&id| {
                let kind = self.package.def(id).kind;
                matches!(kind, DefKind::AssocFn | DefKind::AssocConst)
            })
            .collect();
        if found.len() > 1 {
            // The one an impl implements `wanted` for.
            let mut implementing: Vec<DefId> = Vec::new();
            for &candidate in &found {
                let Some(trait_) = self.package.def(candidate).parent else {
                    continue;
                };
                let mut applies = false;
                for (impl_id, data) in self.package.iter_defs() {
                    if data.kind != DefKind::Impl {
                        continue;
                    }
                    let Some(hir::ItemKind::Impl(decl)) = self.package.item(impl_id) else {
                        continue;
                    };
                    if decl.trait_ref.as_ref().map(|reference| reference.trait_) != Some(trait_) {
                        continue;
                    }
                    if self.same_shape(&decl.self_ty, wanted) {
                        applies = true;
                        break;
                    }
                }
                if applies {
                    implementing.push(candidate);
                }
            }
            if implementing.len() == 1 {
                return implementing.first().copied();
            }
            return None;
        }
        found.pop()
    }

    /// With no alias type to weigh: the one trait in scope with `name`.
    fn scoped_trait_item_any(&self, module: DefId, name: Symbol) -> Option<DefId> {
        let mut traits: Vec<DefId> = self.roots.prelude.clone();
        let mut at = Some(module);
        while let Some(module) = at {
            traits.extend(self.package.children(module));
            traits.extend(
                self.imports
                    .get(&module)
                    .into_iter()
                    .flat_map(|names| names.type_ns.values().chain(names.value_ns.values())),
            );
            at = self.around_block(module);
        }
        traits.extend(self.block_uses.iter().map(|(_, id, _)| *id));
        traits.retain(|&id| self.package.def(id).kind == DefKind::Trait);
        traits.sort_unstable_by_key(|id| id.index);
        traits.dedup();
        let mut found = (traits.into_iter())
            .filter_map(|id| self.child(id, name))
            .filter(|&id| {
                let kind = self.package.def(id).kind;
                matches!(kind, DefKind::AssocFn | DefKind::AssocConst)
            });
        let only = found.next()?;
        found.next().is_none().then_some(only)
    }

    /// Whether two types have the same shape — the same constructor at
    /// every level, equal elements where both are plain paths, and a type
    /// parameter matching anything. A plain alias is expanded on either side
    /// first, so `impl A for Pr` and `(i64, i64)` compare alike.
    fn same_shape(&self, left: &hir::HirType, right: &hir::HirType) -> bool {
        self.same_shape_at(left, right, 0)
    }

    /// The type a plain, argument-less alias path names, if it is one.
    fn expand_plain(&self, ty: &hir::HirType) -> Option<hir::HirType> {
        let id = match &ty.kind {
            hir::TypeKind::Res(Res::Def(id), args) if args.is_empty() => *id,
            _ => return None,
        };
        if self.package.def(id).kind != DefKind::TypeAlias {
            return None;
        }
        match self.package.item(id) {
            Some(hir::ItemKind::TypeAlias(item)) => item.ty.clone(),
            _ => None,
        }
    }

    fn same_shape_at(&self, left: &hir::HirType, right: &hir::HirType, depth: u32) -> bool {
        // Bounded: an alias may name itself (E0701).
        if depth > 16 {
            return false;
        }
        if let Some(expanded) = self.expand_plain(left) {
            return self.same_shape_at(&expanded, right, depth + 1);
        }
        if let Some(expanded) = self.expand_plain(right) {
            return self.same_shape_at(left, &expanded, depth + 1);
        }
        let plain = |ty: &hir::HirType| match &ty.kind {
            hir::TypeKind::Res(Res::Def(id), args) if args.is_empty() => Some(*id),
            _ => None,
        };
        let parameter = |ty: &hir::HirType| {
            plain(ty).is_some_and(|id| self.package.def(id).kind == DefKind::TypeParam)
        };
        if parameter(left) || parameter(right) {
            return true;
        }
        let nested = |l: &[hir::HirType], r: &[hir::HirType]| {
            l.len() == r.len()
                && l.iter()
                    .zip(r)
                    .all(|(a, b)| self.same_shape_at(a, b, depth + 1))
        };
        match (&left.kind, &right.kind) {
            (hir::TypeKind::Res(l, largs), hir::TypeKind::Res(r, rargs)) => {
                let same_head = match (l, r) {
                    (Res::Def(a), Res::Def(b)) => self.unaliased(*a) == self.unaliased(*b),
                    (Res::Prim(a), Res::Prim(b)) => a == b,
                    _ => false,
                };
                same_head && nested(largs, rargs)
            }
            (hir::TypeKind::Tuple(l), hir::TypeKind::Tuple(r)) => nested(l, r),
            (hir::TypeKind::Slice(l), hir::TypeKind::Slice(r)) => {
                self.same_shape_at(l, r, depth + 1)
            }
            (hir::TypeKind::Ref(_, lm, l), hir::TypeKind::Ref(_, rm, r)) => {
                lm == rm && self.same_shape_at(l, r, depth + 1)
            }
            (hir::TypeKind::Ptr(lm, l), hir::TypeKind::Ptr(rm, r)) => {
                lm == rm && self.same_shape_at(l, r, depth + 1)
            }
            (hir::TypeKind::Array(l, _), hir::TypeKind::Array(r, _)) => {
                self.same_shape_at(l, r, depth + 1)
            }
            (hir::TypeKind::FnPtr(li, lo), hir::TypeKind::FnPtr(ri, ro)) => {
                nested(li, ri)
                    && match (lo, ro) {
                        (Some(a), Some(b)) => self.same_shape_at(a, b, depth + 1),
                        (None, None) => true,
                        _ => false,
                    }
            }
            _ => false,
        }
    }

    /// Whether the impl `id` is one for the type of the impl `imp`, whose
    /// parameters stand for any type; both are filed under `head`.
    fn impl_fits(&self, id: DefId, imp: DefId, head: ImplHead) -> Fit {
        let decl = |at| match self.package.item(at) {
            Some(hir::ItemKind::Impl(decl)) => Some(decl),
            _ => None,
        };
        let plain = match head {
            ImplHead::Prim(_) => true,
            ImplHead::Def(id) => match self.package.item(id) {
                Some(hir::ItemKind::Struct(item)) => item.generics.params.is_empty(),
                Some(hir::ItemKind::Enum(item)) => item.generics.params.is_empty(),
                _ => false,
            },
        };
        let Some(of) = decl(id) else {
            // Not lowered yet.
            return if plain { Fit::Yes } else { Fit::Maybe };
        };
        if plain && of.where_.is_empty() {
            return Fit::Yes;
        }
        let Some(own) = decl(imp) else {
            return Fit::Maybe;
        };
        let relaxed = |of: &hir::ImplDef, param: DefId| {
            (of.where_.iter()).any(|bound| bound.unsized_ && bound.param == param)
        };
        let mut bound = Vec::new();
        let shape = self.header_fits(id, &of.self_ty, &own.self_ty, &mut bound, 0);
        let sized = bound.iter().fold(Fit::Yes, |fit, (param, ty)| {
            fit.and(if relaxed(of, *param) {
                Fit::Yes
            } else {
                self.type_sized(ty, &|param| relaxed(own, param), 0)
            })
        });
        let shape = shape.and(sized);
        let same = |ty: &HirType, id: DefId| matches!(&ty.kind, hir::TypeKind::Res(Res::Def(of), args) if *of == id && args.is_empty());
        // A bound that `imp` has on the same parameter holds.
        let holds = |clause: &hir::WhereBound| {
            let Some((_, ty)) = bound.iter().find(|(param, _)| *param == clause.param) else {
                return false;
            };
            !clause.self_ty
                && clause.proj.is_none()
                && clause.traits.iter().all(|of| {
                    of.args.is_empty()
                        && of.bindings.is_empty()
                        && own.where_.iter().any(|own| {
                            !own.self_ty
                                && own.proj.is_none()
                                && same(ty, own.param)
                                && (own.traits.iter()).any(|own| self.bound_gives(own, of.trait_))
                        })
                })
        };
        if of.where_.iter().all(holds) {
            shape
        } else {
            shape.and(Fit::Maybe)
        }
    }

    /// Whether `ty` is `Sized`: a struct or tuple is if its last field is, a parameter
    /// unless `open` says it is `?Sized`.
    fn type_sized(&self, ty: &HirType, open: &dyn Fn(DefId) -> bool, depth: u32) -> Fit {
        if depth > 16 {
            return Fit::Maybe;
        }
        if let Some(ty) = self.expand_alias(ty) {
            return self.type_sized(&ty, open, depth + 1);
        }
        let (id, args) = match &ty.kind {
            hir::TypeKind::Res(Res::Prim(hir::PrimTy::Str), _)
            | hir::TypeKind::Slice(_)
            | hir::TypeKind::Dyn(..) => return Fit::No,
            hir::TypeKind::QPath(..) | hir::TypeKind::Infer => return Fit::Maybe,
            hir::TypeKind::Tuple(items) => {
                let last = items.last();
                return last.map_or(Fit::Yes, |last| self.type_sized(last, open, depth + 1));
            }
            hir::TypeKind::Res(Res::Def(id), args) => (*id, args),
            hir::TypeKind::Res(Res::Prim(_), _) => return Fit::Yes,
            hir::TypeKind::Res(..) => return Fit::Maybe,
            _ => return Fit::Yes,
        };
        match self.package.def(id).kind {
            DefKind::Enum => return Fit::Yes,
            DefKind::TypeParam if !open(id) => return Fit::Yes,
            DefKind::Struct => {}
            _ => return Fit::Maybe,
        }
        let Some(hir::ItemKind::Struct(of)) = self.package.item(id) else {
            return Fit::Maybe;
        };
        let Some(field) = of.fields.last() else {
            return Fit::Yes;
        };
        let params = of.generics.params.iter().map(|param| param.def_id);
        let args = args
            .iter()
            .filter(|arg| !matches!(arg.kind, hir::TypeKind::Lifetime(_)));
        let args: Vec<(DefId, &HirType)> = params.zip(args).collect();
        let relaxed =
            |param: DefId| (of.where_.iter()).any(|bound| bound.unsized_ && bound.param == param);
        // Of a parameter left out, or one that is always `Sized`, only that matters.
        let given: Vec<_> = (args.iter().copied())
            .filter(|&(param, ty)| relaxed(param) && type_size(ty, 1000) <= 1000)
            .collect();
        let open = |param: DefId| open(param) || relaxed(param);
        self.type_sized(&put_in(&field.ty, &given), &open, depth + 1)
    }

    /// Whether the bound `own` gives the trait `wanted`, itself or by a supertrait.
    fn bound_gives(&self, own: &hir::HirTraitRef, wanted: DefId) -> bool {
        let mut pending = vec![own];
        let mut seen: Vec<DefId> = Vec::new();
        while let Some(of) = pending.pop() {
            if !of.args.is_empty() || seen.contains(&of.trait_) {
                continue;
            }
            if of.trait_ == wanted {
                return true;
            }
            seen.push(of.trait_);
            if let Some(hir::ItemKind::Trait(decl)) = self.package.item(of.trait_) {
                pending.extend(&decl.supertraits);
            }
        }
        false
    }

    /// Whether `ty` is what the header `of` of the impl `imp` is for; `bound` holds the
    /// parameters of `imp` met so far.
    fn header_fits(
        &self,
        imp: DefId,
        of: &HirType,
        ty: &HirType,
        bound: &mut Vec<(DefId, HirType)>,
        depth: u32,
    ) -> Fit {
        // Bounded: an alias may name itself (E0701).
        if depth > 16 {
            return Fit::Maybe;
        }
        if let Some(of) = self.expand_alias(of) {
            return self.header_fits(imp, &of, ty, bound, depth + 1);
        }
        if let Some(ty) = self.expand_alias(ty) {
            return self.header_fits(imp, of, &ty, bound, depth + 1);
        }
        let kind_of = |id: DefId| self.package.def(id).kind;
        let param = |ty: &HirType| match &ty.kind {
            hir::TypeKind::Res(Res::Def(id), _)
                if matches!(kind_of(*id), DefKind::TypeParam | DefKind::ConstParam) =>
            {
                Some(*id)
            }
            hir::TypeKind::Const(expr) => {
                const_param(expr).filter(|&id| kind_of(id) == DefKind::ConstParam)
            }
            _ => None,
        };
        if let Some(id) = param(of).filter(|&id| self.package.def(id).parent == Some(imp)) {
            if let Some((_, first)) = bound.iter().find(|(param, _)| *param == id) {
                let first = first.clone();
                return self.header_fits(imp, &first, ty, bound, depth + 1);
            }
            bound.push((id, ty.clone()));
            return Fit::Yes;
        }
        // The same parameter of our own impl; another const parameter may be equal.
        match (param(of), param(ty)) {
            (Some(left), Some(right)) if left == right => return Fit::Yes,
            (Some(id), _) | (_, Some(id)) if kind_of(id) == DefKind::ConstParam => {
                // Our own stands for any value, so it is no other parameter nor one value.
                let named = |id| kind_of(id) == DefKind::Const;
                let plain = |ty: &HirType| {
                    param(ty).is_some()
                        || match &ty.kind {
                            hir::TypeKind::Res(Res::Def(id), _) => named(*id),
                            hir::TypeKind::Const(expr) => {
                                matches!(expr.kind, hir::ExprKind::Lit(_))
                                    || const_param(expr).is_some_and(named)
                            }
                            _ => false,
                        }
                };
                return if plain(of) && plain(ty) {
                    Fit::No
                } else {
                    Fit::Maybe
                };
            }
            _ => {}
        }
        // What may be any type once it is known.
        let known = |ty: &HirType| match &ty.kind {
            hir::TypeKind::Res(Res::Prim(_), _) => true,
            hir::TypeKind::Res(Res::Def(id), _) => matches!(
                self.package.def(*id).kind,
                DefKind::Struct | DefKind::Enum | DefKind::TypeParam
            ),
            hir::TypeKind::Ref(..)
            | hir::TypeKind::Ptr(..)
            | hir::TypeKind::Array(..)
            | hir::TypeKind::Slice(_)
            | hir::TypeKind::Tuple(_)
            | hir::TypeKind::FnPtr(..)
            | hir::TypeKind::Dyn(..)
            | hir::TypeKind::Const(_)
            | hir::TypeKind::Never => true,
            _ => false,
        };
        if !known(of) || !known(ty) {
            return Fit::Maybe;
        }
        let mut all = |left: &[HirType], right: &[HirType]| {
            let types = |list: &[HirType]| -> Vec<HirType> {
                (list.iter())
                    .filter(|ty| !matches!(ty.kind, hir::TypeKind::Lifetime(_)))
                    .cloned()
                    .collect()
            };
            let (left, right) = (types(left), types(right));
            // An argument left out is the parameter's default.
            let start = if left.len() == right.len() {
                Fit::Yes
            } else {
                Fit::Maybe
            };
            (left.iter().zip(&right)).fold(start, |fit, (of, ty)| {
                fit.and(self.header_fits(imp, of, ty, bound, depth + 1))
            })
        };
        match (&of.kind, &ty.kind) {
            (hir::TypeKind::Res(of, left), hir::TypeKind::Res(ty, right)) => {
                if of == ty {
                    all(left, right)
                } else {
                    Fit::No
                }
            }
            (hir::TypeKind::Tuple(left), hir::TypeKind::Tuple(right)) => {
                if left.len() == right.len() {
                    all(left, right)
                } else {
                    Fit::No
                }
            }
            (hir::TypeKind::Slice(of), hir::TypeKind::Slice(ty)) => {
                self.header_fits(imp, of, ty, bound, depth + 1)
            }
            (hir::TypeKind::Ref(_, left, of), hir::TypeKind::Ref(_, right, ty))
            | (hir::TypeKind::Ptr(left, of), hir::TypeKind::Ptr(right, ty)) => {
                if left == right {
                    self.header_fits(imp, of, ty, bound, depth + 1)
                } else {
                    Fit::No
                }
            }
            (hir::TypeKind::Array(of, left), hir::TypeKind::Array(ty, right)) => {
                let len = |len: &HirExpr| HirType {
                    kind: hir::TypeKind::Const(Box::new(len.clone())),
                    ..(**of).clone()
                };
                (self.header_fits(imp, of, ty, bound, depth + 1)).and(self.header_fits(
                    imp,
                    &len(left),
                    &len(right),
                    bound,
                    depth + 1,
                ))
            }
            (hir::TypeKind::Const(left), hir::TypeKind::Const(right)) => same_const(left, right),
            (hir::TypeKind::Dyn(left, _), hir::TypeKind::Dyn(right, _)) => {
                let has = |list: &[hir::HirTraitRef], id| list.iter().any(|of| of.trait_ == id);
                if !left.iter().all(|of| has(right, of.trait_))
                    || !right.iter().all(|of| has(left, of.trait_))
                {
                    return Fit::No;
                }
                left.iter().fold(Fit::Yes, |fit, of| {
                    let mut same = right.iter().filter(|ty| ty.trait_ == of.trait_);
                    let (Some(ty), None) = (same.next(), same.next()) else {
                        return fit.and(Fit::Maybe);
                    };
                    let mut fit = fit.and(all(&of.args, &ty.args));
                    if of.bindings.len() != ty.bindings.len() {
                        fit = fit.and(Fit::Maybe);
                    }
                    for left in &of.bindings {
                        let right = ty.bindings.iter().find(|right| right.assoc == left.assoc);
                        fit = fit.and(right.map_or(Fit::Maybe, |right| {
                            all(
                                std::slice::from_ref(&left.ty),
                                std::slice::from_ref(&right.ty),
                            )
                        }));
                    }
                    fit
                })
            }
            (hir::TypeKind::Never, hir::TypeKind::Never) => Fit::Yes,
            (hir::TypeKind::FnPtr(..), hir::TypeKind::FnPtr(..)) => Fit::Maybe,
            _ => Fit::No,
        }
    }

    /// The type an alias names, its arguments put in.
    fn expand_alias(&self, ty: &HirType) -> Option<HirType> {
        let hir::TypeKind::Res(Res::Def(id), args) = &ty.kind else {
            return None;
        };
        let Some(hir::ItemKind::TypeAlias(alias)) = self.package.item(*id) else {
            return None;
        };
        let args = args
            .iter()
            .filter(|arg| !matches!(arg.kind, hir::TypeKind::Lifetime(_)));
        let params = alias.generics.params.iter().map(|param| param.def_id);
        let args: Vec<(DefId, &HirType)> = params.zip(args).collect();
        let whole = args.len() == alias.generics.params.len();
        // An alias that names itself (E0701) could grow without end.
        if args.iter().any(|(_, ty)| type_size(ty, 1000) > 1000) {
            return None;
        }
        alias
            .ty
            .as_ref()
            .filter(|_| whole)
            .map(|ty| put_in(ty, &args))
    }

    /// A `Self::name` that only typeck could decide, where it does not get to.
    fn unsure_self(&mut self, path: &ast::Path) {
        let name = path.segments[1].name;
        let message = format!(
            "`Self::{name}` may be this trait's or the type's own `{name}`, whose impl may not apply here; write the type instead of `Self`"
        );
        (self.sink).emit(Diagnostic::error(codes::E0724, path.span, message));
    }

    /// Note that lowering bodies set `id`'s body, initializer or item.
    fn owns(&mut self, id: DefId) {
        // std bodies' ids sit below `collected` under a layout.
        let std_body = |layout: &Arc<StdLayout>| layout.std_bodies().contains(&id.index);
        if self.bodies
            && id.index < self.collected
            && !self.roots.layout.as_ref().is_some_and(std_body)
        {
            self.owners.push(id);
        }
    }

    fn root(&self) -> DefId {
        self.modules[&ModulePath::root()]
    }

    /// Map every module path to its definition, starting at the root.
    fn build_modules(&mut self) {
        let mut root = None;
        for (id, data) in self.package.iter_defs() {
            if data.kind == DefKind::Mod && data.parent.is_none() {
                root = Some(id);
            }
        }
        let Some(root) = root else { return };
        self.modules.to_mut().insert(ModulePath::root(), root);
        let mut queue = vec![(root, ModulePath::root())];
        while let Some((module, path)) = queue.pop() {
            let children: Vec<DefId> = self.package.children(module).to_vec();
            for child in children {
                let data = self.package.def(child);
                if data.kind != DefKind::Mod {
                    continue;
                }
                let mut child_path = path.clone();
                child_path.0.push(data.name);
                self.modules.to_mut().insert(child_path.clone(), child);
                queue.push((child, child_path));
            }
        }
    }
}

/// One body being lowered: its locals, its lexical scopes and its loops.
struct Lowering<'r, 'a> {
    r: &'r mut Resolver<'a>,
    ctx: Ctx,
    owner: DefId,
    receiver: bool,
    locals: Vec<hir::LocalData>,
    /// [`hir::Body::scoped`].
    scoped: Vec<(NodeId, Vec<DefId>)>,
    scopes: Vec<FxHashMap<Symbol, Binding>>,
    /// Block-local items allocated ahead of the block's statements, by item.
    local_items: FxHashMap<ast::NodeId, DefId>,
    /// The block-local item names visible where this body was lowered, so a
    /// nested fn's own lowering finds itself and its siblings (Rust scopes
    /// block items over the whole block, bodies included).
    seeds: Vec<(Symbol, DefId)>,
    /// How many block `use` names each scope started with.
    use_marks: Vec<(usize, usize)>,
    /// One entry per enclosing loop, holding its label.
    loops: Vec<Option<Symbol>>,
    /// The parameters of this fn or closure, so a repeat is an error.
    params: Vec<Symbol>,
    /// How many of the next `let`s take apart a closure's pattern
    /// parameters, whose names count as parameters.
    param_lets: usize,
}

#[derive(Clone, Copy)]
enum Binding {
    Local(LocalId),
    Item(DefId),
}

/// The names the parser gave a closure's pattern parameters, one per
/// leading `let <pattern> = <name>` it wrote, whose span is the pattern's.
fn pattern_param_lets(params: &[ast::Param], block: &ast::Block) -> Vec<Symbol> {
    let names: Vec<Symbol> = params
        .iter()
        .filter_map(|param| match param {
            ast::Param::Named(named) => Some(named.name.name),
            ast::Param::Receiver(_) => None,
        })
        .collect();
    let mut out = Vec::new();
    for stmt in &block.stmts {
        let ast::StmtKind::Let(pat, None, Some(value)) = &stmt.kind else {
            break;
        };
        let ast::ExprKind::Path(path, None) = &value.kind else {
            break;
        };
        let [ident] = path.segments.as_slice() else {
            break;
        };
        if value.span != pat.span || stmt.span != pat.span || !names.contains(&ident.name) {
            break;
        }
        out.push(ident.name);
    }
    out
}

/// A binding pattern for a parameter, whose name the AST gives no node id.
fn binding_pat(local: LocalId, span: Span) -> HirPat {
    HirPat {
        id: SYNTHETIC,
        span,
        kind: hir::PatKind::Bind(ByRef::No, Mutability::Not, local, None),
    }
}

/// Every name `pat` binds, at the span it binds it. An `|` binds one set
/// of names for all its alternatives, so only its first counts.
fn collect_bindings(locals: &[hir::LocalData], pat: &HirPat, out: &mut Vec<(Symbol, Span)>) {
    collect_bindings_in(locals, pat, None, out);
}

/// Every `|` pattern in `pat`, alternatives included.
fn collect_ors<'p>(pat: &'p HirPat, out: &mut Vec<&'p HirPat>) {
    let mut each = |sub: &'p HirPat| collect_ors(sub, out);
    match &pat.kind {
        hir::PatKind::Or(items) => {
            for item in items {
                each(item);
            }
            out.push(pat);
        }
        hir::PatKind::Bind(_, _, _, Some(sub)) | hir::PatKind::Ref(_, sub) => each(sub),
        hir::PatKind::Tuple(items)
        | hir::PatKind::Slice(items)
        | hir::PatKind::TupleStruct(_, items) => {
            for item in items {
                each(item);
            }
        }
        hir::PatKind::Struct(_, fields, _) => {
            for (_, value) in fields {
                each(value);
            }
        }
        hir::PatKind::Range(lo, hi, _) => {
            each(lo);
            each(hi);
        }
        hir::PatKind::Bind(_, _, _, None)
        | hir::PatKind::Wild
        | hir::PatKind::Lit(_)
        | hir::PatKind::Res(_)
        | hir::PatKind::Rest => {}
    }
}

/// [`collect_bindings`], taking alternative `alt` of the `|` at `choice`
/// instead of its first.
fn collect_bindings_in(
    locals: &[hir::LocalData],
    pat: &HirPat,
    choice: Option<(*const HirPat, usize)>,
    out: &mut Vec<(Symbol, Span)>,
) {
    let collect_bindings = |locals, sub, out: &mut _| collect_bindings_in(locals, sub, choice, out);
    match &pat.kind {
        hir::PatKind::Bind(_, _, local, sub) => {
            if let Some(name) = locals.get(local.index()).and_then(|data| data.name) {
                out.push((name, pat.span));
            }
            if let Some(sub) = sub {
                collect_bindings(locals, sub, out);
            }
        }
        hir::PatKind::Or(items) => {
            let alt = match choice {
                Some((at, alt)) if std::ptr::eq(at, pat) => alt,
                _ => 0,
            };
            if let Some(item) = items.get(alt) {
                collect_bindings(locals, item, out);
            }
        }
        hir::PatKind::Tuple(items) | hir::PatKind::Slice(items) => {
            for item in items {
                collect_bindings(locals, item, out);
            }
        }
        hir::PatKind::TupleStruct(_, items) => {
            for item in items {
                collect_bindings(locals, item, out);
            }
        }
        hir::PatKind::Struct(_, fields, _) => {
            for (_, value) in fields {
                collect_bindings(locals, value, out);
            }
        }
        hir::PatKind::Range(lo, hi, _) => {
            collect_bindings(locals, lo, out);
            collect_bindings(locals, hi, out);
        }
        hir::PatKind::Ref(_, inner) => collect_bindings(locals, inner, out),
        hir::PatKind::Wild | hir::PatKind::Lit(_) | hir::PatKind::Res(_) | hir::PatKind::Rest => {}
    }
}

/// Whether `left = ..` destructures rather than assigns one place.
fn destructures(left: &ast::Expr) -> bool {
    match &left.kind {
        ast::ExprKind::Tuple(_)
        | ast::ExprKind::Array(_)
        | ast::ExprKind::StructLit(..)
        | ast::ExprKind::Underscore => true,
        ast::ExprKind::Call(callee, _) => matches!(callee.kind, ast::ExprKind::Path(..)),
        _ => false,
    }
}

fn receiver_ty(param: &ast::SelfParam) -> HirType {
    let base = HirType {
        id: SYNTHETIC,
        span: param.span,
        kind: hir::TypeKind::Res(Res::SelfTy, Vec::new()),
    };
    if param.is_ref {
        HirType {
            id: SYNTHETIC,
            span: param.span,
            kind: hir::TypeKind::Ref(
                param.lifetime.as_ref().map(|lifetime| lifetime.name),
                param.mutability,
                Box::new(base),
            ),
        }
    } else {
        base
    }
}

fn unit_ty(span: Span) -> HirType {
    HirType {
        id: SYNTHETIC,
        span,
        kind: hir::TypeKind::Res(Res::Prim(hir::PrimTy::Unit), Vec::new()),
    }
}

/// Writes `Self::A` in an enum's discriminant as `E::A`.
struct NameSelf(Symbol);

impl<'ast> ast::visit::MutVisitor<'ast> for NameSelf {
    fn walk_path(&mut self, path: &'ast mut ast::Path) {
        if let [first, _, ..] = &mut path.segments[..] {
            if first.name.as_str() == "Self" {
                first.name = self.0;
            }
        }
    }
}

/// The type of an enum's discriminants: its `#[repr(u8)]`, else `isize`.
fn discr_type(attrs: &[ast::Attr], value: &ast::Expr) -> hir::HirType {
    hir::HirType {
        id: value.id,
        span: value.span,
        kind: hir::TypeKind::Res(Res::Prim(discr_int(attrs)), Vec::new()),
    }
}

pub(crate) fn discr_int(attrs: &[ast::Attr]) -> hir::PrimTy {
    (attrs.iter())
        .filter(|attr| attr.name.name.as_str() == "repr")
        .flat_map(|attr| &attr.args)
        .filter_map(|arg| hir::PrimTy::from_name(arg.name.name.as_str()))
        .rfind(|ty| matches!(ty, hir::PrimTy::Int(_) | hir::PrimTy::Uint(_)))
        .unwrap_or(hir::PrimTy::Int(hir::IntTy::Isize))
}

fn param_names(generics: &hir::Generics) -> Vec<(Symbol, DefId)> {
    generics
        .params
        .iter()
        .map(|param| (param.name, param.def_id))
        .collect()
}

/// A `T: 'a` bound of a `where` clause is a generics-level outlives
/// bound, so the region check reads it where it reads `'a: 'b`.
fn type_outlives(generics: &mut hir::Generics, where_: &[hir::WhereBound]) {
    for bound in where_ {
        if bound.proj.is_some() || bound.self_ty {
            continue;
        }
        for lifetime in &bound.lifetimes {
            generics.type_outlives.push((bound.param, *lifetime));
        }
    }
}

fn import_names(import: &hir::Import) -> Vec<Symbol> {
    match &import.list {
        Some(names) => names.clone(),
        None => match (import.path.last().copied(), import.alias) {
            (Some(_), Some(alias)) => vec![alias],
            (Some(last), None) => vec![last],
            (None, _) => Vec::new(),
        },
    }
}

fn display_path(segments: &[Symbol]) -> String {
    let mut out = String::new();
    for (index, segment) in segments.iter().enumerate() {
        if index > 0 {
            out.push_str("::");
        }
        out.push_str(segment.as_str());
    }
    out
}

/// `W0006` for a relative path head, with the absolute path as its fix.
fn relative_spelling(head: Span, names: &[Symbol]) -> Diagnostic {
    let text = display_path(names);
    Diagnostic::warning(
        codes::W0006,
        head,
        format!("paths are absolute: this is `{text}`"),
    )
    .with_extra("spelling", "relative_path")
    .with_fix(Fix::replace(head, text))
}

fn is_relative(name: Symbol) -> bool {
    matches!(name.as_str(), "self" | "super" | "crate")
}

/// `crate::` is `pkg::`: one certain fix, so `shibac fix` clears `E0408`.
fn crate_fix(import: &hir::Import) -> Option<Fix> {
    let first = *import.path.first()?;
    if first.as_str() != "crate" {
        return None;
    }
    let span = *import.name_spans.first()?;
    Some(Fix::replace(span, "pkg"))
}

/// Per file, whether it is the first with its module path: a later one is
/// never lowered.
/// `items` mapped by `work`, in order, on up to `threads` threads that each
/// take the next unclaimed item.
fn parallel_map<T: Sync, R: Send>(
    threads: usize,
    items: &[T],
    work: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let run = || {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                return done;
            };
            done.push((index, work(item)));
        }
    };
    let mut done: Vec<(usize, R)> = Vec::new();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads.min(items.len()))
            .map(|_| {
                std::thread::Builder::new()
                    // Deep but legal bodies recurse deeply.
                    .stack_size(256 << 20)
                    .spawn_scoped(scope, run)
                    .expect("a resolve worker starts")
            })
            .collect();
        for worker in workers {
            done.extend(worker.join().expect("a resolve worker finishes"));
        }
    });
    done.sort_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, result)| result).collect()
}

/// The indices of `files` with std's first, so std's definitions take
/// the ids they would whatever the user's modules are called.
fn std_first_of(files: &[(ModulePath, ast::File)]) -> Vec<usize> {
    let paths: Vec<&ModulePath> = files.iter().map(|(path, _)| path).collect();
    std_first(&paths)
}

fn first_of_module(files: &[(ModulePath, ast::File)]) -> Vec<bool> {
    let mut seen: Vec<&ModulePath> = Vec::new();
    files
        .iter()
        .map(|(path, _)| {
            let first = !seen.contains(&path);
            if first {
                seen.push(path);
            }
            first
        })
        .collect()
}
