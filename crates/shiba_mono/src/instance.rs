//! Instance collection: every body, drop glue and vtable codegen must emit.

use std::collections::VecDeque;
use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::{Mutability, Symbol, Vis};
use shiba_borrowck::{drop_method, endless_drop, needs_drop};
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{DefId, DefKind, ItemKind, VariantKind};
use shiba_hir::{Reader, Reading};
use shiba_sir::{
    lower_body, AggKind, BasicBlock, BinOp, BlockId, Body, CastKind, Const, ConstKind, DropGuard,
    Local, LocalDecl, Operand, Place, Proj, Rvalue, Stmt, Terminator, UnwindDrop,
};
use shiba_span::Span;
use shiba_typeck::{
    in_std, object_methods, too_big_message, typeck_body, BuiltinImpl, ClosureKind, GlobalCtxt,
    ImplSource, InferCtxt, SelectionError, Solver,
};
use shiba_types::{
    fix_args, fix_regions, Folder, GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyFlags,
    TyKind,
};

use crate::layout::{layout_of, too_big, Abi};
use crate::mangle;

/// The vtable slot holding the type's drop glue.
pub const VTABLE_DROP: u32 = 0;
/// The vtable slot holding the type's size.
pub const VTABLE_SIZE: u32 = 1;
/// The vtable slot holding the type's alignment.
pub const VTABLE_ALIGN: u32 = 2;
/// The first vtable slot holding a method, in the trait's declaration order.
pub const VTABLE_FIRST_METHOD: u32 = 3;

/// One item codegen emits.
#[derive(Debug, Clone)]
pub enum Instance {
    /// A function or closure body at one set of type arguments.
    Fn {
        def: DefId,
        substs: Substs,
        body: Body,
    },
    /// The drop glue of one concrete type.
    DropGlue(Ty),
    /// The vtable of one concrete type implementing one trait.
    Vtable(Ty, TraitRef),
}

impl Instance {
    /// The definition this instance came from, if it is a body.
    #[must_use]
    pub fn def(&self) -> Option<DefId> {
        match self {
            Instance::Fn { def, .. } => Some(*def),
            Instance::DropGlue(_) | Instance::Vtable(..) => None,
        }
    }

    /// The body codegen translates, if this instance has one.
    #[must_use]
    pub fn body(&self) -> Option<&Body> {
        match self {
            Instance::Fn { body, .. } => Some(body),
            Instance::DropGlue(_) | Instance::Vtable(..) => None,
        }
    }

    /// The symbol this instance is emitted under.
    pub fn symbol(&self, ctxt: &GlobalCtxt<'_>, package: &str) -> String {
        match self {
            Instance::Fn { def, substs, .. } => mangle::symbol(ctxt, package, *def, substs),
            Instance::DropGlue(ty) => {
                mangle::generated(package, "drop glue", &mangle::type_key(ctxt, *ty))
            }
            Instance::Vtable(ty, reference) => {
                mangle::vtable(package, &vtable_key(ctxt, *ty, reference))
            }
        }
    }
}

/// The definitions a program starts from: `main`, every `#[export]` function
/// and every `#[test]`.
pub fn roots(ctxt: &GlobalCtxt<'_>) -> Vec<DefId> {
    roots_with(ctxt, false)
}

/// [`roots`], and for a library (`library`) every non-generic
/// `#[unsafe_no_mangle]` function and every static with a plain name too: it
/// exports them, as Rust's `#[no_mangle]`.
/// An executable keeps only what it reaches, so an unused one (a `malloc` of
/// its own) never reaches the link.
pub fn roots_with(ctxt: &GlobalCtxt<'_>, library: bool) -> Vec<DefId> {
    ctxt.pkg()
        .iter_defs()
        .filter(|(id, data)| {
            if data.kind == DefKind::Static {
                return library
                    && (has_attr(ctxt, *id, "export") || has_attr(ctxt, *id, "unsafe_no_mangle"));
            }
            let entry = ctxt.pkg().is_program_main(*id);
            matches!(data.kind, DefKind::Fn | DefKind::AssocFn)
                && (entry
                    || has_attr(ctxt, *id, "export")
                    || has_attr(ctxt, *id, "test")
                    || (library
                        && data.kind == DefKind::Fn
                        && has_attr(ctxt, *id, "unsafe_no_mangle")
                        && ctxt.generics_of(*id).params.is_empty()))
        })
        .map(|(id, _)| id)
        .collect()
}

/// What rustc compiles of a library though nothing calls it: each
/// `keep` function with no type or const parameter around it that is `pub` or
/// implements a trait, and is not `#[inline]`; at no lifetimes.
pub fn public_roots(ctxt: &GlobalCtxt<'_>, keep: impl Fn(DefId) -> bool) -> Vec<(DefId, Substs)> {
    let pkg = ctxt.pkg();
    let mut found = Vec::new();
    for (def, data) in pkg.iter_defs() {
        let public = || {
            data.vis == Vis::Public
                || data.parent.is_some_and(|parent| {
                    matches!(pkg.item(parent), Some(ItemKind::Impl(imp)) if imp.trait_ref.is_some())
                })
        };
        let concrete = || {
            std::iter::successors(Some(def), |&id| pkg.scope_parent(id)).all(|id| {
                pkg.def(id).kind != DefKind::Trait && ctxt.generics_of(id).params.is_empty()
            })
        };
        if matches!(data.kind, DefKind::Fn | DefKind::AssocFn)
            && keep(def)
            && pkg.bodies.contains_key(&def)
            && public()
            && !has_attr(ctxt, def, "inline")
            && concrete()
        {
            let mut substs = ctxt.generics_of(def).identity(ctxt.tcx());
            for arg in &mut substs.0 {
                if let GenericArg::Region(region) = arg {
                    *region = Region::Erased;
                }
            }
            found.push((def, substs));
        }
    }
    found
}

/// Whether `def` carries the attribute called `name`.
pub fn has_attr(ctxt: &GlobalCtxt<'_>, def: DefId, name: &str) -> bool {
    ctxt.pkg()
        .def(def)
        .attrs
        .iter()
        .any(|attr| attr.name.name.as_str() == name)
}

/// How `#[inline]` and `#[cold]` ask for a function to be inlined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inline {
    /// `#[inline(always)]`.
    Always,
    /// `#[inline]`.
    Hint,
    /// `#[inline(never)]` or `#[cold]`.
    Never,
}

/// What `def`'s attributes say about inlining it, if anything.
pub fn inline_kind(ctxt: &GlobalCtxt<'_>, def: DefId) -> Option<Inline> {
    let mut kind = None;
    for attr in &ctxt.pkg().def(def).attrs {
        match attr.name.name.as_str() {
            // A cold function is not inlined even when it is also `#[inline]`.
            "cold" => return Some(Inline::Never),
            "inline" => {
                let arg = attr
                    .args
                    .iter()
                    .find(|arg| matches!(arg.name.name.as_str(), "never" | "always"));
                kind = Some(match arg.map(|arg| arg.name.name.as_str()) {
                    Some("never") => Inline::Never,
                    Some("always") => Inline::Always,
                    _ => Inline::Hint,
                });
            }
            _ => {}
        }
    }
    kind
}

/// `Some(false)` when `def` is `#[cold]` or `#[inline(never)]`, `Some(true)`
/// when it is `#[inline]`.
pub fn inline_hint(ctxt: &GlobalCtxt<'_>, def: DefId) -> Option<bool> {
    inline_kind(ctxt, def).map(|kind| kind != Inline::Never)
}

/// Monomorphize everything reachable from `roots`.
///
/// Each body is type-checked and lowered once, substituted at every type
/// argument it is reached with, and walked for the callees, drop glue and
/// vtables it needs. A local whose type has no size is `E0726`.
pub fn collect_instances(ctxt: &GlobalCtxt<'_>, roots: &[DefId]) -> (Vec<Instance>, ErrorSink) {
    collect_instances_with(ctxt, roots, &FxHashMap::default())
}

/// Monomorphize everything reachable from `roots`, starting from the bodies
/// already type-checked, lowered and drop-elaborated.
pub fn collect_instances_with(
    ctxt: &GlobalCtxt<'_>,
    roots: &[DefId],
    elaborated: &FxHashMap<DefId, Body>,
) -> (Vec<Instance>, ErrorSink) {
    collect_instances_keeping(ctxt, roots, elaborated, &FxHashSet::default())
}

/// [`collect_instances_with`], where the closures in `kept` leave their
/// environment to the caller: a call that moves one in drops it after.
pub fn collect_instances_keeping<'a>(
    ctxt: &'a GlobalCtxt<'_>,
    roots: &[DefId],
    elaborated: impl Into<Elaborated<'a>>,
    kept: &FxHashSet<DefId>,
) -> (Vec<Instance>, ErrorSink) {
    let mut collector = Collector::new(ctxt, elaborated.into());
    collector.kept.clone_from(kept);
    for &def in roots {
        collector.seed(def, ctxt.generics_of(def).identity(ctxt.tcx()));
    }
    collector.run();
    (collector.instances, collector.sink)
}

/// Bodies a provider lowered on demand: a def's checked and elaborated body
/// with its closures', and the closures that keep their environment.
#[derive(Default)]
pub struct Provided {
    pub bodies: Vec<(DefId, Body)>,
    pub kept: Vec<DefId>,
}

/// Lowers a batch of defs on demand, answering each in order.
pub type Provide<'a> = dyn Fn(&[DefId]) -> Vec<Option<Provided>> + 'a;

/// The bodies mono starts from: shared, each copied into its
/// instances, or owned, when nothing reads them after this collection, so a
/// body with one instance is moved into it and the rest freed with the map
/// when the collection ends.
pub enum Elaborated<'a> {
    Shared(&'a FxHashMap<DefId, Body>),
    /// The bodies, and the defs whose body was moved into its instance.
    Owned(FxHashMap<DefId, Body>, FxHashSet<DefId>),
}

impl<'a> From<&'a FxHashMap<DefId, Body>> for Elaborated<'a> {
    fn from(map: &'a FxHashMap<DefId, Body>) -> Elaborated<'a> {
        Elaborated::Shared(map)
    }
}

impl From<FxHashMap<DefId, Body>> for Elaborated<'_> {
    fn from(map: FxHashMap<DefId, Body>) -> Elaborated<'static> {
        Elaborated::Owned(map, FxHashSet::default())
    }
}

impl Elaborated<'_> {
    fn extend(&mut self, bodies: Vec<(DefId, Body)>) {
        if let Elaborated::Owned(map, _) = self {
            map.extend(bodies);
        }
    }

    fn contains(&self, def: DefId) -> bool {
        match self {
            Elaborated::Shared(map) => map.contains_key(&def),
            Elaborated::Owned(map, moved) => map.contains_key(&def) || moved.contains(&def),
        }
    }

    /// `def`'s body; moved out when owned and `once` (its only instance).
    ///
    /// # Panics
    /// When a moved body is asked for again: `once` was wrong about it, and
    /// going on would leave its second instance undefined at link time.
    fn body(&mut self, def: DefId, once: bool) -> Option<Body> {
        match self {
            Elaborated::Shared(map) => map.get(&def).cloned(),
            Elaborated::Owned(map, moved) => {
                assert!(
                    !moved.contains(&def),
                    "the body of {def:?} was moved into its instance and is asked for again"
                );
                if once {
                    let body = map.remove(&def);
                    if body.is_some() {
                        moved.insert(def);
                    }
                    body
                } else {
                    map.get(&def).cloned()
                }
            }
        }
    }
}

/// [`collect_instances_keeping`], where a body missing from `elaborated` comes
/// from `provide`; a def it declines (`None`) takes the unchecked lowering.
/// `provide` gets each wave of the queue's missing defs at once, in queue
/// order, and answers each in that order, so it may lower them in parallel.
pub fn collect_instances_lazy<'a>(
    ctxt: &'a GlobalCtxt<'_>,
    roots: &[DefId],
    elaborated: impl Into<Elaborated<'a>>,
    kept: &FxHashSet<DefId>,
    provide: &'a Provide<'a>,
) -> (Vec<Instance>, ErrorSink) {
    let mut collector = Collector::new(ctxt, elaborated.into());
    collector.kept.clone_from(kept);
    collector.provide = Some(provide);
    for &def in roots {
        collector.seed(def, ctxt.generics_of(def).identity(ctxt.tcx()));
    }
    collector.run();
    (collector.instances, collector.sink)
}

/// One item mono emits, named the way a symbol names it: a body at
/// the hash of its type arguments, a type's drop glue, a type's vtable.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Use {
    Fn(DefId, String),
    Glue(String),
    Vtable(String),
}

impl Use {
    /// The symbol the item is emitted under: [`Instance::symbol`]'s.
    pub fn symbol(&self, ctxt: &GlobalCtxt<'_>, package: &str) -> String {
        match self {
            Use::Fn(def, hash) => mangle::symbol_hashed(ctxt, package, *def, hash),
            Use::Glue(key) => mangle::generated(package, "drop glue", key),
            Use::Vtable(key) => mangle::vtable(package, key),
        }
    }
}

/// A collection that kept, for each instance, what it is and what it uses.
pub struct Recorded {
    pub instances: Vec<Instance>,
    /// Each instance's own name, in `instances` order.
    pub ids: Vec<Use>,
    /// What each instance needs emitted, sorted, in `instances` order.
    pub uses: Vec<Vec<Use>>,
    pub sink: ErrorSink,
    /// Some instance's body was cut, as nothing here runs it, so no
    /// later collection may take these as known.
    pub cut: bool,
}

/// [`collect_instances_lazy`] from `seeds`, recording each instance's uses.
/// `types` are drop glue and vtables to start from too.
/// An item `known` answers for is used but not collected, nor is anything
/// only it reaches.
pub fn collect_recording<'a>(
    ctxt: &'a GlobalCtxt<'_>,
    seeds: &[(DefId, Substs)],
    types: &[Instance],
    elaborated: impl Into<Elaborated<'a>>,
    kept: &FxHashSet<DefId>,
    provide: &'a Provide<'a>,
    known: Option<&'a dyn Fn(&Use) -> bool>,
) -> Recorded {
    let mut collector = Collector::new(ctxt, elaborated.into());
    collector.kept.clone_from(kept);
    collector.provide = Some(provide);
    collector.record = true;
    collector.known = known;
    for (def, substs) in seeds {
        collector.seed(*def, substs.clone());
    }
    for instance in types {
        match instance {
            Instance::DropGlue(ty) => collector.run_drop(*ty),
            Instance::Vtable(ty, reference) => {
                collector.vtables_of(*ty, vec![reference.clone()]);
            }
            Instance::Fn { .. } => {}
        }
    }
    collector.run();
    let mut uses = collector.uses;
    uses.extend(collector.glue_uses);
    uses.extend(collector.vtable_uses);
    Recorded {
        instances: collector.instances,
        ids: collector.ids,
        uses,
        sink: collector.sink,
        cut: collector.unrun.cut,
    }
}

/// What a call to a trait method resolved to.
enum Target {
    /// The impl's method, at the impl's type arguments.
    Impl(DefId, Substs),
    /// A slot in the vtable of a `dyn` value.
    Vtable(DefId, u32, Ty),
    /// The language's own operation on a primitive, which has no impl.
    Builtin(Builtin),
}

/// A trait method a primitive implements without an impl block.
#[derive(Debug, Clone, Copy)]
enum Builtin {
    Bin(BinOp),
    /// `Clone::clone` of a `Copy` type.
    Copy,
}

/// The function whose body holds `def`: a closure is lowered with it.
fn owner_fn(pkg: &shiba_hir::Package, mut def: DefId) -> Option<DefId> {
    while pkg.def(def).kind == DefKind::Closure {
        def = pkg.def(def).parent?;
    }
    Some(def)
}

/// How many instances of one function may nest (Rust's `recursion_limit`
/// default): a call chain that reaches the same function this many times,
/// each at a type of its own, is polymorphic recursion without end.
const INSTANTIATION_LIMIT: usize = 128;

/// Rust's `type_length_limit`: the most type nodes the arguments of one
/// instance may hold, counted as a tree. A growing type (`f((x.clone(), x))`)
/// doubles each level, so this stops it long before the depth limit.
const TYPE_LENGTH_LIMIT: usize = 1 << 20;

/// Whether the types in `substs` hold more than [`TYPE_LENGTH_LIMIT`] nodes
/// counted as a tree; stops counting at the limit.
fn too_long(tcx: &TyCtxt<'_>, substs: &Substs) -> bool {
    let mut count = 0usize;
    let mut stack: Vec<Ty> = substs.tys().collect();
    while let Some(ty) = stack.pop() {
        count += 1;
        if count > TYPE_LENGTH_LIMIT {
            return true;
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// The least const argument or array length a type too big for the target is
/// looked for with. The driver looks for one made of shorter ones; what
/// is left, which `build` still rejects, is a type only std's own generic
/// functions grow so far.
pub const WIDE_CONST: u64 = 1 << 20;

/// The intrinsics that read the layout of their type argument.
fn reads_layout(name: &str) -> bool {
    matches!(
        name,
        "size_of"
            | "align_of"
            | "ptr_offset"
            | "slice_len"
            | "slice_range"
            | "slice_range_mut"
            | "slice_from_raw_parts"
            | "slice_from_raw_parts_mut"
    )
}

/// An instance's definition and the hash of its type arguments.
type Key = (DefId, String);

/// What only drop glue nothing runs reaches. A local's type has its
/// glue collected whether or not the local is dropped, but rustc sizes a
/// `Box`'s pointee only where a drop is.
#[derive(Default)]
struct Unrun {
    /// Whether this collection keeps it: only when a type may be too big.
    on: bool,
    /// Whether what is being collected is unrun.
    here: bool,
    /// The instances queued or visited as unrun.
    held: FxHashMap<Key, Held>,
    /// The instances reached as run.
    run: FxHashSet<Key>,
    /// How what was held was reached as run.
    chains: FxHashMap<Key, Rc<Chain>>,
    /// The glue collected as run.
    glue: FxHashSet<String>,
    /// Whether a body was cut.
    cut: bool,
}

/// What an unrun instance does once it is run.
#[derive(Default)]
struct Held {
    calls: Vec<Key>,
    drops: Vec<Ty>,
    errors: Vec<(shiba_diag::Code, String, Span)>,
}

/// Why an item has no finite set of instances.
#[derive(Clone, Copy)]
enum TooDeep {
    Nested,
    Long,
    /// A type that holds itself at a larger type, which its drop goes into.
    Drop,
    /// One that seems to, by an associated type: the search for its end was given up.
    GivenUp,
}

/// The instances a body was reached through, innermost first.
struct Chain {
    def: DefId,
    parent: Option<Rc<Chain>>,
    /// Instances on the path, this one included.
    len: usize,
    /// Those of `def`.
    nested: usize,
}

impl Chain {
    /// The chain of an instance of `def` reached from `parent`.
    fn push(parent: &Option<Rc<Chain>>, def: DefId) -> Rc<Chain> {
        let len = parent.as_ref().map_or(0, |chain| chain.len) + 1;
        let mut nested = 1;
        // A path shorter than the limit cannot hold that many of one function.
        if len > INSTANTIATION_LIMIT {
            let mut at = parent.as_deref();
            while let Some(chain) = at {
                nested += usize::from(chain.def == def);
                at = chain.parent.as_deref();
            }
        }
        Rc::new(Chain {
            def,
            parent: parent.clone(),
            len,
            nested,
        })
    }
}

struct Collector<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    /// The bodies already lowered and elaborated, which this pass only
    /// substitutes and rewrites.
    elaborated: Elaborated<'a>,
    /// Closures whose bodies keep their environment.
    kept: FxHashSet<DefId>,
    /// Lowers a body `elaborated` lacks, when given.
    provide: Option<&'a Provide<'a>>,
    /// The bodies `provide` returned, and whether it took each def asked.
    provided: Elaborated<'static>,
    asked: FxHashMap<DefId, bool>,
    queue: VecDeque<(DefId, Substs, String, Rc<Chain>)>,
    /// The instance being visited and how it was reached.
    chain: Option<Rc<Chain>>,
    /// Callees refused for [`INSTANTIATION_LIMIT`], reported at the next visit's end.
    too_deep: Vec<(DefId, TooDeep)>,
    reported_deep: FxHashSet<DefId>,
    seen: FxHashSet<(DefId, String)>,
    /// Keep each instance's name and uses.
    record: bool,
    /// Items collected before, which are used but not visited.
    known: Option<&'a dyn Fn(&Use) -> bool>,
    /// The uses of the item being collected.
    current: Vec<Use>,
    ids: Vec<Use>,
    uses: Vec<Vec<Use>>,
    glue_uses: Vec<Vec<Use>>,
    vtable_uses: Vec<Vec<Use>>,
    drops: FxHashSet<String>,
    vtables: FxHashSet<String>,
    drop_glue: Vec<Ty>,
    vtable: Vec<(Ty, TraitRef)>,
    /// Each constant's `&dyn` (source, object) pairs, so a table is walked once.
    const_dyns: FxHashMap<DefId, std::rc::Rc<[(Ty, Ty)]>>,
    instances: Vec<Instance>,
    sink: ErrorSink,
    unrun: Unrun,
    /// The instance being visited.
    visiting: Option<Key>,
    /// Where an `E1021` was reported.
    reported_big: FxHashSet<Span>,
}

impl<'a, 'pkg> Collector<'a, 'pkg> {
    fn new(ctxt: &'a GlobalCtxt<'pkg>, elaborated: Elaborated<'a>) -> Collector<'a, 'pkg> {
        Collector {
            ctxt,
            elaborated,
            kept: FxHashSet::default(),
            provide: None,
            provided: FxHashMap::default().into(),
            asked: FxHashMap::default(),
            queue: VecDeque::new(),
            chain: None,
            too_deep: Vec::new(),
            reported_deep: FxHashSet::default(),
            seen: FxHashSet::default(),
            record: false,
            known: None,
            current: Vec::new(),
            ids: Vec::new(),
            uses: Vec::new(),
            glue_uses: Vec::new(),
            vtable_uses: Vec::new(),
            drops: FxHashSet::default(),
            vtables: FxHashSet::default(),
            drop_glue: Vec::new(),
            vtable: Vec::new(),
            const_dyns: FxHashMap::default(),
            instances: Vec::new(),
            sink: ErrorSink::new(),
            unrun: Unrun {
                on: ctxt.tcx().widest() >= WIDE_CONST,
                ..Unrun::default()
            },
            visiting: None,
            reported_big: FxHashSet::default(),
        }
    }

    fn tcx(&self) -> &'a TyCtxt<'pkg> {
        self.ctxt.tcx()
    }

    /// Start from `def`. A static has no body: what its value points at is needed.
    fn seed(&mut self, def: DefId, substs: Substs) {
        if self.ctxt.pkg().def(def).kind != DefKind::Static {
            self.enqueue(def, substs);
            return;
        }
        let mut fns = Vec::new();
        if let Ok(value) = shiba_typeck::eval_const(self.ctxt, def) {
            const_fns(&value, &mut fns);
        }
        for (callee, substs) in fns {
            self.enqueue(callee, substs);
        }
        self.const_vtables(def);
    }

    fn enqueue(&mut self, def: DefId, substs: Substs) {
        let substs = fix_args(self.tcx(), substs);
        let chain = Chain::push(&self.chain, def);
        if chain.nested > INSTANTIATION_LIMIT {
            self.too_deep.push((def, TooDeep::Nested));
            return;
        }
        if too_long(self.tcx(), &substs) {
            self.too_deep.push((def, TooDeep::Long));
            return;
        }
        let hash = mangle::hash(self.ctxt, &substs);
        if self.record {
            self.current.push(Use::Fn(def, hash.clone()));
        }
        if self.unrun.on {
            self.note_run((def, hash.clone()));
        }
        self.queue.push_back((def, substs, hash, chain));
    }

    /// `key` is reached: as unrun, held under what reaches it, or run,
    /// which frees the errors of all it calls.
    fn note_run(&mut self, key: Key) {
        if self.unrun.here {
            if let Some(at) = self.visiting_held() {
                at.calls.push(key.clone());
            }
            if !self.unrun.run.contains(&key) {
                self.unrun.held.entry(key).or_default();
            }
            return;
        }
        let mut stack = vec![key];
        while let Some(key) = stack.pop() {
            if !self.unrun.run.insert(key.clone()) {
                continue;
            }
            if let Some(held) = self.unrun.held.remove(&key) {
                let _reading = self.reading(|| Reader::Instance(key.0, key.1.as_str().into()));
                let chain = Chain::push(&self.chain, key.0);
                self.unrun.chains.insert(key.clone(), chain);
                stack.extend(held.calls);
                for (code, message, span) in held.errors {
                    let site = self.user_site(key.0, span);
                    self.emit_big(code, message, site);
                }
                // The uses are recorded already.
                let uses = std::mem::take(&mut self.current);
                for ty in held.drops {
                    self.drop_glue(ty);
                }
                self.current = uses;
            }
        }
    }

    /// The instance being visited, if it is unrun.
    fn visiting_held(&mut self) -> Option<&mut Held> {
        (self.visiting.as_ref()).and_then(|at| self.unrun.held.get_mut(at))
    }

    /// `E1021` saying `message` at `span` in `def`, held while nothing runs it.
    fn report_big(&mut self, def: DefId, message: String, span: Span) {
        self.report_run(def, codes::E1021, message, span);
    }

    /// [`Self::report_big`] for the error `code`.
    fn report_run(&mut self, def: DefId, code: shiba_diag::Code, message: String, span: Span) {
        if let Some(held) = self.visiting_held() {
            held.errors.push((code, message, span));
        } else {
            let site = self.user_site(def, span);
            self.emit_big(code, message, site);
        }
    }

    /// `E0722`: `body` of `def` calls `callee` with a type parameter that nothing decided.
    /// Any layout for it is a guess, and reads memory as what it is not.
    fn report_undecided(&mut self, def: DefId, body: &Body, callee: DefId) {
        let call = body.blocks.iter().find(|block| {
            matches!(&block.term, Terminator::Call { func: Operand::Const(constant), .. }
                if matches!(&constant.kind, ConstKind::FnItem(def, _) if *def == callee))
        });
        let span = call.map_or(self.ctxt.pkg().def(def).span, |block| block.term_span);
        let name = self.ctxt.pkg().def(callee).name;
        let message =
            format!("a type parameter of the impl or function of `{name}` is not decided here");
        self.report_run(def, codes::E0722, message, span);
    }

    /// An instance nothing runs with a type too big for the target is
    /// still emitted, for the glue that names it: it only panics.
    fn empty_unrun(&mut self) {
        let held = &self.unrun.held;
        if held.values().all(|held| held.errors.is_empty()) {
            return;
        }
        for instance in &mut self.instances {
            let Instance::Fn { def, substs, body } = instance else {
                continue;
            };
            let key = (*def, mangle::hash(self.ctxt, substs));
            if held.get(&key).is_none_or(|held| held.errors.is_empty()) {
                continue;
            }
            for local in &mut body.locals {
                if layout_of(self.ctxt, local.ty).is_too_big() {
                    local.ty = self.ctxt.tcx().unit();
                }
            }
            self.unrun.cut = true;
            // The panic goes on to a second block: none enters the first.
            body.blocks = vec![BasicBlock::new(), BasicBlock::new()];
            body.blocks[0].term = trap(self.ctxt, BlockId(1));
            body.unwind.clear();
        }
    }

    fn emit_big(&mut self, code: shiba_diag::Code, message: String, span: Span) {
        if self.reported_big.insert(span) {
            self.sink.emit(Diagnostic::error(code, span, message));
        }
    }

    /// `span` in `def`, or for std's code the call into std that reached it.
    fn user_site(&self, def: DefId, span: Span) -> Span {
        if !in_std(self.ctxt, def) {
            return span;
        }
        let mut callee = def;
        let mut at = self.chain.as_deref();
        while let Some(chain) = at {
            if in_std(self.ctxt, chain.def) {
                callee = chain.def;
                at = chain.parent.as_deref();
                continue;
            }
            let body = self.instances.iter().find_map(|instance| match instance {
                Instance::Fn { def, body, .. } if *def == chain.def => Some(body),
                _ => None,
            });
            let call = body.and_then(|body| {
                body.blocks.iter().find(|block| {
                    matches!(&block.term, Terminator::Call { func: Operand::Const(constant), .. }
                        if matches!(&constant.kind, ConstKind::FnItem(def, _) if *def == callee))
                })
            });
            return call.map_or(self.ctxt.pkg().def(chain.def).span, |block| block.term_span);
        }
        span
    }

    /// Whether `item` was collected by an earlier build.
    fn is_known(&self, item: &Use) -> bool {
        self.known.is_some_and(|known| known(item))
    }

    /// Until the result is dropped, what is asked is asked for `reader`, if that is recorded.
    fn reading(&self, reader: impl FnOnce() -> Reader) -> Option<Reading> {
        (self.ctxt.pkg().reads()).map(|_| shiba_hir::reading(reader()))
    }

    /// The uses recorded since the last call, sorted, each once.
    fn take_uses(&mut self) -> Vec<Use> {
        let mut uses = std::mem::take(&mut self.current);
        uses.sort();
        uses.dedup();
        uses
    }

    fn run(&mut self) {
        // Waves: the queue as it stands, its missing bodies provided first.
        // Items keep FIFO order, so the result is the one-at-a-time one.
        // The seeds are no item's uses.
        self.current.clear();
        loop {
            self.prefetch();
            let wave = self.queue.len();
            if wave == 0 {
                break;
            }
            for _ in 0..wave {
                if let Some((def, substs, hash, chain)) = self.queue.pop_front() {
                    self.chain = Some(chain);
                    self.visit(def, &substs, hash);
                }
            }
        }
        self.empty_unrun();
        for ty in std::mem::take(&mut self.drop_glue) {
            if self.record {
                self.ids.push(Use::Glue(mangle::type_key(self.ctxt, ty)));
            }
            self.instances.push(Instance::DropGlue(ty));
        }
        for (ty, reference) in std::mem::take(&mut self.vtable) {
            if self.record {
                self.ids
                    .push(Use::Vtable(vtable_key(self.ctxt, ty, &reference)));
            }
            self.instances.push(Instance::Vtable(ty, reference));
        }
    }

    /// Ask `provide` at once for every queued def's owner it was not asked.
    fn prefetch(&mut self) {
        let Some(provide) = self.provide else {
            return;
        };
        let pkg = self.ctxt.pkg();
        let mut owners = Vec::new();
        let mut fresh = FxHashSet::default();
        for (def, _, hash, _) in &self.queue {
            let def = *def;
            // A body collected before is not lowered again.
            if self.known.is_some()
                && (self.seen.contains(&(def, hash.clone()))
                    || self.is_known(&Use::Fn(def, hash.clone())))
            {
                continue;
            }
            if self.elaborated.contains(def) {
                continue;
            }
            let Some(owner) = owner_fn(pkg, def) else {
                continue;
            };
            if !self.asked.contains_key(&owner) && fresh.insert(owner) {
                owners.push(owner);
            }
        }
        if owners.is_empty() {
            return;
        }
        let answers = provide(&owners);
        for (owner, provided) in owners.into_iter().zip(answers) {
            let took = provided.is_some();
            if let Some(provided) = provided {
                self.kept.extend(provided.kept);
                self.provided.extend(provided.bodies);
            }
            self.asked.insert(owner, took);
        }
    }

    /// Instantiate `def` at `substs` once, queueing what its body calls.
    fn visit(&mut self, def: DefId, substs: &Substs, hash: String) {
        if self.known.is_some() && self.is_known(&Use::Fn(def, hash.clone())) {
            return;
        }
        if !self.seen.insert((def, hash.clone())) {
            return;
        }
        // A body that neither it nor any item around it makes
        // generic has one instance, so an owned map gives it up.
        let once = substs.0.is_empty() && no_generics(self.ctxt, def);
        let found = match self.elaborated.body(def, once) {
            Some(body) => Some(Some(body)),
            None => match self.builtin_body(def, substs) {
                Some(body) => Some(Some(body)),
                None => self.lazy(def, once),
            },
        };
        let bodies = match found {
            Some(Some(body)) => vec![(def, body)],
            Some(None) => return,
            // A closure is lowered with the function that holds it.
            None if self.ctxt.pkg().def(def).kind == DefKind::Closure => return,
            None => {
                // A tuple constructor has no source body; it is built here.
                if let Some(body) = constructor_body(self.ctxt, def) {
                    vec![(def, body)]
                } else {
                    let _reading = self.reading(|| Reader::Body(def));
                    let (results, mut errors) = typeck_body(self.ctxt, def);
                    self.sink.extend(errors.take());
                    let Some(lowered) = lower_body(self.ctxt, def, &results) else {
                        return;
                    };
                    let mut bodies = vec![(def, lowered.body)];
                    bodies.extend(lowered.closures);
                    bodies
                }
            }
        };
        for (owner, body) in bodies {
            if owner != def && !self.seen.insert((owner, hash.clone())) {
                continue;
            }
            self.current.clear();
            let _reading = self.reading(|| Reader::Instance(owner, hash.as_str().into()));
            let mut body = subst_body_owned(self.ctxt, def, body, substs);
            fold_is_copy(self.ctxt, &mut body);
            let key = (owner, hash.clone());
            if let Some(chain) = self.unrun.chains.remove(&key) {
                self.chain = Some(chain);
            }
            if owner != def
                && self.unrun.held.contains_key(&(def, hash.clone()))
                && !self.unrun.run.contains(&key)
            {
                self.unrun.held.entry(key.clone()).or_default();
            }
            self.unrun.here = self.unrun.held.contains_key(&key);
            self.visiting = Some(key);
            if self.unrun.on {
                clear_unreached(self.ctxt, &mut body);
            }
            let sized = self.check_sized(owner, &body);
            self.flatten_boxed_fns(&mut body);
            let mut callees = self.value_calls(&mut body);
            callees.extend(self.rewrite_calls(&mut body));
            callees.extend(fn_values(self.ctxt, &body));
            if sized {
                self.check_layouts(owner, &body);
            }
            self.scan(&body);
            for (callee, callee_substs) in callees {
                if undecided(self.tcx(), &callee_substs) && !undecided(self.tcx(), substs) {
                    self.report_undecided(owner, &body, callee);
                    continue;
                }
                self.enqueue(callee, callee_substs);
            }
            self.report_too_deep(&body);
            if self.record {
                self.ids.push(Use::Fn(owner, hash.clone()));
                let uses = self.take_uses();
                self.uses.push(uses);
            }
            body.compact();
            self.instances.push(Instance::Fn {
                def: owner,
                substs: substs.clone(),
                body,
            });
        }
    }

    /// `E0758` for each callee `enqueue` refused, at its call in `body`.
    fn report_too_deep(&mut self, body: &Body) {
        for (def, why) in std::mem::take(&mut self.too_deep) {
            if !self.reported_deep.insert(def) {
                continue;
            }
            let span = body
                .blocks
                .iter()
                .find(|block| match &block.term {
                    Terminator::Call {
                        func: Operand::Const(constant),
                        ..
                    } => matches!(&constant.kind, ConstKind::FnItem(callee, _) if *callee == def),
                    _ => false,
                })
                .map_or(body.span, |block| block.term_span);
            let name = self.ctxt.pkg().def(def).name;
            let message = match why {
                TooDeep::Long => format!(
                    "reached the type-length limit while instantiating `{name}`: its type arguments exceed {TYPE_LENGTH_LIMIT} type nodes"
                ),
                TooDeep::Nested => format!(
                    "`{name}` is instantiated {INSTANTIATION_LIMIT} levels deep: each call to it needs another instance at a larger type"
                ),
                TooDeep::Drop => format!(
                    "a value of `{name}` cannot be dropped: it holds `{name}` at a larger type, which holds it at a still larger one, without end"
                ),
                TooDeep::GivenUp => format!(
                    "a value of `{name}` cannot be dropped: it holds `{name}` at other types again and again, and no end was found"
                ),
            };
            let note = match why {
                TooDeep::Drop | TooDeep::GivenUp => {
                    "hold the inner value at the same type arguments, or behind a reference, which is not dropped"
                }
                _ => {
                    "a function that calls itself at a growing type argument (`f(Some(x))`) has no finite set of instances; keep the type argument fixed"
                }
            };
            let diag = Diagnostic::error(codes::E0758, span, message).with_extra("note", note);
            self.sink.emit(diag);
        }
    }

    /// `def`'s body from `provide`, asked once per enclosing function;
    /// `None` when `provide` declines it.
    fn lazy(&mut self, def: DefId, once: bool) -> Option<Option<Body>> {
        let provide = self.provide?;
        let owner = owner_fn(self.ctxt.pkg(), def)?;
        let took =
            *self
                .asked
                .entry(owner)
                .or_insert_with(|| match provide(&[owner]).pop().flatten() {
                    Some(provided) => {
                        self.kept.extend(provided.kept);
                        self.provided.extend(provided.bodies);
                        true
                    }
                    None => false,
                });
        took.then(|| self.provided.body(def, once))
    }

    /// Report a local whose type has no size, which no layout can describe,
    /// and the first too big for the target. Whether none is too big.
    fn check_sized(&mut self, def: DefId, body: &Body) -> bool {
        let mut reported = FxHashSet::default();
        let mut fits = true;
        for local in &body.locals {
            let layout = layout_of(self.ctxt, local.ty);
            if layout.is_too_big() && fits {
                fits = false;
                let ty = too_big(self.ctxt, local.ty).unwrap_or(local.ty);
                self.report_big(def, too_big_message(ty, self.tcx()), local.span);
            }
            if layout.abi != Abi::Unsized {
                continue;
            }
            let printed = local.ty.display(self.tcx()).to_string();
            if !reported.insert(printed.clone()) {
                continue;
            }
            let message = format!("a local cannot have the unsized type `{printed}`");
            let diag = Diagnostic::error(codes::E0726, local.span, message)
                .with_label("put it behind a reference or `Box`");
            self.sink.emit(diag);
        }
        fits
    }

    /// The first type `body` needs the layout of, though no local has
    /// it, that is too big: one a field or element is read out of through a
    /// pointer, or the argument of an intrinsic that reads its layout.
    /// Or a constant's error at this instance's types.
    fn check_layouts(&mut self, def: DefId, body: &Body) {
        let ctxt = self.ctxt;
        let big = |message: String| (codes::E1021, message);
        let place = |place: &Place| {
            (place.proj.windows(2).enumerate())
                .filter(|(_, pair)| pair[0] == Proj::Deref && pair[1] != Proj::Deref)
                .find_map(|(at, _)| {
                    let base = Place {
                        local: place.local,
                        proj: place.proj[..=at].to_vec(),
                    };
                    sized_part(ctxt, base.ty(body, ctxt)).map(big)
                })
        };
        let operand = |operand: &Operand| match operand {
            Operand::Copy(at) | Operand::Move(at) => place(at),
            Operand::Const(Const {
                kind: ConstKind::AssocConst(def, substs),
                ..
            }) => assoc_value(ctxt, *def, substs)
                .and_then(Result::err)
                .filter(|error| !error.message.is_empty())
                .map(|error| (error.code, error.message)),
            Operand::Const(constant) => match (&constant.kind, ctxt.tcx().kind(constant.ty)) {
                (ConstKind::ConstData(..) | ConstKind::Promoted(_), TyKind::Ptr(_, inner)) => {
                    sized_part(ctxt, inner).map(big)
                }
                _ => None,
            },
        };
        let mut found = None;
        for block in &body.blocks {
            for (stmt, &span) in block.stmts.iter().zip(&block.spans) {
                let Stmt::Assign(dest, rvalue) = stmt else {
                    continue;
                };
                let ty = place(dest).or_else(|| match rvalue {
                    Rvalue::Use(one)
                    | Rvalue::Repeat(one, _)
                    | Rvalue::UnOp(_, one)
                    | Rvalue::Cast(_, one, _) => operand(one),
                    Rvalue::BinOp(op, left, right) => (*op == BinOp::Offset)
                        .then(|| match ctxt.tcx().kind(operand_ty(left, body, ctxt)) {
                            TyKind::Ptr(_, inner) => sized_part(ctxt, inner).map(big),
                            _ => None,
                        })
                        .flatten()
                        .or_else(|| operand(left))
                        .or_else(|| operand(right)),
                    Rvalue::CheckedBinOp(_, left, right) => {
                        operand(left).or_else(|| operand(right))
                    }
                    Rvalue::Aggregate(_, all) => all.iter().find_map(operand),
                    Rvalue::Ref(_, at)
                    | Rvalue::AddrOf(_, at)
                    | Rvalue::Len(at)
                    | Rvalue::Discriminant(at) => place(at),
                });
                found = found.or_else(|| ty.map(|ty| (ty, span)));
            }
            let ty = match &block.term {
                Terminator::Call {
                    func, args, dest, ..
                } => match func {
                    Operand::Const(Const {
                        kind: ConstKind::FnItem(callee, substs),
                        ..
                    }) if is_intrinsic(ctxt, *callee)
                        && reads_layout(ctxt.pkg().def(*callee).name.as_str()) =>
                    {
                        substs.ty(0).and_then(|ty| sized_part(ctxt, ty)).map(big)
                    }
                    _ => None,
                }
                .or_else(|| operand(func))
                .or_else(|| args.iter().find_map(operand))
                .or_else(|| place(dest)),
                Terminator::SwitchInt(one, ..) | Terminator::Assert { cond: one, .. } => {
                    operand(one)
                }
                Terminator::Drop { place: at, .. } => place(at),
                _ => None,
            };
            found = found.or_else(|| ty.map(|ty| (ty, block.term_span)));
            if found.is_some() {
                break;
            }
        }
        if let Some(((code, message), span)) = found {
            self.report_run(def, code, message, span);
        }
    }

    /// The glue `body` runs: by its drops, those of a panic included. What
    /// else calls glue is `drop_in_place` and a vtable's drop slot; the rest of
    /// `scan`'s is unrun.
    fn run_glue(&mut self, body: &Body) {
        if !self.unrun.on {
            return;
        }
        let mut drops = unwound(self.ctxt, body);
        drops.extend(body.blocks.iter().filter_map(|block| match &block.term {
            Terminator::Drop { place, .. } => Some(place.ty(body, self.ctxt)),
            _ => None,
        }));
        for ty in drops {
            self.run_drop(ty);
        }
    }

    /// The glue of `ty`, which what is being visited runs, or puts in a vtable.
    fn run_drop(&mut self, ty: Ty) {
        if let Some(held) = self.visiting_held() {
            held.drops.push(ty);
        }
        self.drop_glue(ty);
    }

    /// The glue of a type `body` names, which `run_glue` runs if it drops one.
    fn named_glue(&mut self, ty: Ty) {
        let unrun = std::mem::replace(&mut self.unrun.here, true);
        self.drop_glue(ty);
        self.unrun.here = unrun;
    }

    /// `Box<Box<dyn F>>` unsized to `Box<dyn F>` (a generic
    /// `Box::new(f)` at `f: Box<dyn F>`) is the inner box, the outer one
    /// freed, so no vtable calls through a `Box<dyn>`. Another unsizing to a
    /// `dyn Fn*` of what is no closure, `fn` item or `fn` pointer (a
    /// `Box<dyn Fn*>`, `&F`) has no vtable call slot: `E1009`.
    fn flatten_boxed_fns(&mut self, body: &mut Body) {
        let tcx = self.tcx();
        let held = |ty: Ty| match tcx.kind(ty) {
            TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => Some(inner),
            TyKind::Adt(_, substs) if is_box(tcx, ty) => substs.ty(0),
            _ => None,
        };
        let fn_ref = |ty: Ty| match tcx.kind(ty) {
            TyKind::Dyn(refs, ..) => refs
                .into_iter()
                .find(|reference| is_fn_trait(self.ctxt, reference.trait_)),
            _ => None,
        };
        let mut flatten = Vec::new();
        let mut same_pointer = Vec::new();
        for (index, block) in body.blocks.iter().enumerate() {
            for (at, stmt) in block.stmts.iter().enumerate() {
                let Stmt::Assign(dest, Rvalue::Cast(CastKind::Unsize, operand, target)) = stmt
                else {
                    continue;
                };
                let (Operand::Copy(place) | Operand::Move(place)) = operand else {
                    continue;
                };
                let source = place.ty(body, self.ctxt);
                // `&(dyn A + Send)` as `&dyn A`: the same fat pointer.
                let is_dyn =
                    |ty: Option<Ty>| ty.is_some_and(|ty| matches!(tcx.kind(ty), TyKind::Dyn(..)));
                if is_dyn(held(source)) && is_dyn(held(*target)) {
                    // A supertrait's vtable is another pointer.
                    if !is_upcast(tcx, held(source), held(*target)) {
                        same_pointer.push((index, at));
                    }
                    continue;
                }
                let (Some(pointee), Some(want)) = (held(source), held(*target).and_then(fn_ref))
                else {
                    continue;
                };
                // A closure or `fn` item has a vtable call slot; so does a
                // `fn` pointer, whose slot calls through it, and a
                // `Box<F>`, whose slot calls `F`'s.
                if callable_box(tcx, pointee, 0) {
                    continue;
                }
                let have = Some(pointee)
                    .filter(|&boxed| is_box(tcx, boxed))
                    .and_then(held)
                    .and_then(fn_ref);
                let same = have
                    .is_some_and(|have| have.trait_ == want.trait_ && have.substs == want.substs);
                if same && is_box(tcx, source) && matches!(operand, Operand::Move(_)) {
                    flatten.push((index, at, dest.clone(), place.clone()));
                    continue;
                }
                let message = format!(
                    "`{}` cannot be turned into `{}` yet: only a closure, a `fn` item, a `fn` pointer or a `Box` of one has a `dyn Fn*` vtable; pass a `Box<dyn …>` on as it is",
                    source.display(tcx),
                    target.display(tcx)
                );
                let span = body.span_at(BlockId(index as u32), at);
                self.sink
                    .emit(Diagnostic::error(codes::E1009, span, message));
            }
        }
        for (index, at) in same_pointer {
            if let Stmt::Assign(_, rvalue @ Rvalue::Cast(CastKind::Unsize, ..)) =
                &mut body.blocks[index].stmts[at]
            {
                let Rvalue::Cast(_, operand, _) =
                    std::mem::replace(rvalue, Rvalue::Len(Place::new(Local(0))))
                else {
                    continue;
                };
                *rvalue = Rvalue::Use(operand);
            }
        }
        // Last first, so each split leaves the earlier indices in place.
        for (index, at, dest, outer) in flatten.into_iter().rev() {
            let span = body.blocks[index].spans[at];
            let unit = tcx.unit();
            let TyKind::Adt(box_def, _) = tcx.kind(outer.ty(body, self.ctxt)) else {
                continue;
            };
            let holder_ty = tcx.intern(TyKind::Adt(
                box_def,
                Substs::new(vec![GenericArg::Ty(unit)]),
            ));
            let holder = Place::new(Local(body.locals.len() as u32));
            body.locals.push(LocalDecl {
                ty: holder_ty,
                mutable: true,
                name: None,
                span,
            });
            let unit_ptr = tcx.intern(TyKind::Ptr(Mutability::Mut, unit));
            let after = BlockId(body.blocks.len() as u32);
            let block = &mut body.blocks[index];
            block.stmts[at] =
                Stmt::Assign(dest, Rvalue::Use(Operand::Copy(outer.field(0).deref())));
            let mut rest = BasicBlock::new();
            rest.stmts = block.stmts.split_off(at + 1);
            rest.spans = block.spans.split_off(at + 1);
            rest.term_span = block.term_span;
            let cast = Rvalue::Cast(CastKind::PtrToPtr, Operand::Copy(outer.field(0)), unit_ptr);
            block.push(Stmt::Assign(holder.field(0), cast), span);
            rest.term = std::mem::replace(
                &mut block.term,
                Terminator::Drop {
                    place: holder,
                    guard: DropGuard::Unplanned,
                    next: after,
                },
            );
            block.term_span = span;
            body.blocks.push(rest);
        }
    }

    /// Point every call of a callable value at what it calls: a closure at
    /// its body, with the closure itself as the environment argument, and a
    /// `dyn Fn` at its vtable's call slot. Every closure built here needs its
    /// body too.
    fn value_calls(&mut self, body: &mut Body) -> Vec<(DefId, Substs)> {
        let tcx = self.tcx();
        let mut callees = Vec::new();
        for block in &body.blocks {
            for stmt in &block.stmts {
                if let Stmt::Assign(_, Rvalue::Aggregate(AggKind::Closure(def, substs), _)) = stmt {
                    callees.push((*def, closure_body_substs(substs)));
                }
            }
        }
        let callee_tys: Vec<Option<Ty>> = body
            .blocks
            .iter()
            .map(|block| match &block.term {
                Terminator::Call {
                    func: Operand::Copy(place) | Operand::Move(place),
                    ..
                } => Some(place.ty(body, self.ctxt)),
                _ => None,
            })
            .collect();
        let mut freed = Vec::new();
        let mut dropped = Vec::new();
        for (index, (block, ty)) in body.blocks.iter_mut().zip(callee_tys).enumerate() {
            let (Some(ty), Terminator::Call { func, args, .. }) = (ty, &mut block.term) else {
                continue;
            };
            let (Operand::Copy(mut place) | Operand::Move(mut place)) = func.clone() else {
                continue;
            };
            // `&&F` (`f: &F` at `F = &G`) calls through to `&G`, and a box of
            // anything but a `dyn` calls what it holds. The arms below take
            // what is left. A box moved into the call goes after it: whole, or
            // only its memory if the call took the closure out of it.
            let mut ty = ty;
            let mut boxes = Vec::new();
            let mut owned = matches!(func, Operand::Move(_));
            let holds = |ty: Ty| match tcx.kind(ty) {
                TyKind::Adt(_, held) if is_box(tcx, ty) => held
                    .ty(0)
                    .filter(|&held| !matches!(tcx.kind(held), TyKind::Dyn(..))),
                _ => None,
            };
            loop {
                if let Some(held) = holds(ty) {
                    if owned {
                        boxes.push(place.clone());
                    }
                    place = place.field(0).deref();
                    ty = held;
                } else {
                    match tcx.kind(ty) {
                        TyKind::Ref(_, _, inner)
                            if matches!(tcx.kind(inner), TyKind::Ref(..))
                                || holds(inner).is_some() =>
                        {
                            owned = false;
                            place = place.deref();
                            ty = inner;
                        }
                        _ => break,
                    }
                }
                *func = Operand::Copy(place.clone());
            }
            let taken = owned
                && match tcx.kind(ty) {
                    TyKind::Closure(def, _) => !self.kept.contains(&def),
                    TyKind::Adt(_, held) if is_box(tcx, ty) => held
                        .ty(0)
                        .and_then(|held| fn_trait_of(self.ctxt, held))
                        .is_some_and(|trait_| tcx.def_name(trait_).as_str() == "FnOnce"),
                    _ => false,
                };
            if taken {
                freed.extend(boxes.into_iter().map(|place| (index, place)));
            } else if !boxes.is_empty() {
                dropped.push((index, boxes.swap_remove(0)));
            }
            match tcx.kind(ty) {
                TyKind::Closure(def, substs) => {
                    // A closure moved into a call whose body keeps its
                    // environment (an `Fn` closure called as `FnOnce`) is
                    // dropped after.
                    let moved = matches!(func, Operand::Move(_));
                    if moved && self.kept.contains(&def) {
                        dropped.push((index, place.clone()));
                    }
                    let body_substs = closure_body_substs(&substs);
                    let callee = Operand::Const(Const {
                        ty: tcx.intern(TyKind::FnDef(def, body_substs.clone())),
                        kind: ConstKind::FnItem(def, body_substs.clone()),
                        written: None,
                    });
                    let env = std::mem::replace(func, callee);
                    // An `Fn` or `FnMut` body takes a reference to the
                    // environment, which is the closure the caller still owns.
                    let env = if let Some(mutability) = env_reference(self.ctxt, def, &substs) {
                        let (Operand::Copy(place) | Operand::Move(place)) = env else {
                            continue;
                        };
                        let ty = tcx.intern(TyKind::Ref(
                            Region::Erased,
                            mutability,
                            substs.ty(0).unwrap_or_else(|| tcx.error()),
                        ));
                        let temp = Local(body.locals.len() as u32);
                        let span = block.term_span;
                        body.locals.push(LocalDecl {
                            ty,
                            mutable: true,
                            name: None,
                            span,
                        });
                        block.stmts.push(Stmt::Assign(
                            Place::new(temp),
                            Rvalue::Ref(mutability, place),
                        ));
                        block.spans.push(span);
                        Operand::Move(Place::new(temp))
                    } else {
                        env
                    };
                    args.insert(0, env);
                    callees.push((def, body_substs));
                }
                // A named function held as a value: call it directly.
                TyKind::FnDef(def, substs) => {
                    *func = Operand::Const(Const {
                        ty,
                        kind: ConstKind::FnItem(def, substs),
                        written: None,
                    });
                }
                TyKind::Ref(_, _, inner) => {
                    // A reference to a closure calls its body directly: the
                    // pointer *is* the reference the body takes.
                    if let TyKind::Closure(def, substs) = tcx.kind(inner) {
                        let by_ref = env_reference(self.ctxt, def, &substs).is_some();
                        let body_substs = closure_body_substs(&substs);
                        let callee = Operand::Const(Const {
                            ty: tcx.intern(TyKind::FnDef(def, body_substs.clone())),
                            kind: ConstKind::FnItem(def, body_substs.clone()),
                            written: None,
                        });
                        let env = std::mem::replace(func, callee);
                        let env = if by_ref {
                            env
                        } else {
                            Operand::Copy(place.deref())
                        };
                        args.insert(0, env);
                        callees.push((def, body_substs));
                        continue;
                    }
                    // A reference to a named function or to a function
                    // pointer, as `&F` is once `F` is one: call what it names.
                    match tcx.kind(inner) {
                        TyKind::FnDef(def, substs) => {
                            *func = Operand::Const(Const {
                                ty: inner,
                                kind: ConstKind::FnItem(def, substs),
                                written: None,
                            });
                            continue;
                        }
                        TyKind::FnPtr(..) => {
                            *func = Operand::Copy(place.deref());
                            continue;
                        }
                        // `&F` at `F = Box<dyn Fn>` calls the `dyn` in the box.
                        // `Arc` and `Rc` hold the value the same way.
                        TyKind::Adt(_, box_substs) if is_unsize_ptr(tcx, inner) => {
                            if let Some(trait_) = box_substs
                                .ty(0)
                                .and_then(|held| fn_trait_of(self.ctxt, held))
                            {
                                *func = Operand::Const(Const {
                                    ty: inner,
                                    kind: ConstKind::VtableMethod(trait_, VTABLE_FIRST_METHOD),
                                    written: None,
                                });
                                args.insert(0, Operand::Copy(place.deref().field(0)));
                            }
                            continue;
                        }
                        _ => {}
                    }
                    if let Some(trait_) = fn_trait_of(self.ctxt, inner) {
                        let slot = Operand::Const(Const {
                            ty,
                            kind: ConstKind::VtableMethod(trait_, VTABLE_FIRST_METHOD),
                            written: None,
                        });
                        args.insert(0, std::mem::replace(func, slot));
                    }
                }
                // An `Arc` or an `Rc` of a `dyn Fn` is called the same
                // way, through the pointer it holds.
                TyKind::Adt(_, substs) if is_unsize_ptr(tcx, ty) => {
                    let Some(trait_) = substs.ty(0).and_then(|inner| fn_trait_of(self.ctxt, inner))
                    else {
                        continue;
                    };
                    // Calling a `Box<dyn FnOnce>` moves the closure out of
                    // the box, whose memory is freed after the call. An
                    // `Arc` or an `Rc` shares its value, so it only ever
                    // calls `Fn`/`FnMut` and nothing is freed here.
                    if is_box(tcx, ty) {
                        if tcx.def_name(trait_).as_str() == "FnOnce" {
                            freed.push((index, place.clone()));
                        } else if matches!(func, Operand::Move(_)) {
                            // A `Box<dyn Fn>` moved into a call as `FnOnce` is dropped after.
                            dropped.push((index, place.clone()));
                        }
                    }
                    *func = Operand::Const(Const {
                        ty,
                        kind: ConstKind::VtableMethod(trait_, VTABLE_FIRST_METHOD),
                        written: None,
                    });
                    args.insert(0, Operand::Copy(place.field(0)));
                }
                _ => {}
            }
        }
        for (block, place) in dropped {
            let after = BlockId(body.blocks.len() as u32);
            let span = body.blocks[block].term_span;
            let Terminator::Call { next, .. } = &mut body.blocks[block].term else {
                continue;
            };
            let next = std::mem::replace(next, after);
            // Live across the call under a flag, so the unwind table
            // drops it if the call panics.
            let flag = self.unwind_flag(body, span);
            let set = |value| {
                Stmt::Assign(
                    Place::new(flag),
                    Rvalue::Use(Operand::Const(Const::bool(tcx.bool(), value))),
                )
            };
            body.blocks[block].push(set(true), span);
            let mut drop = BasicBlock::new();
            drop.push(set(false), span);
            drop.term = Terminator::Drop {
                place: place.clone(),
                guard: DropGuard::Flag(flag),
                next,
            };
            drop.term_span = span;
            body.blocks.push(drop);
            body.unwind.insert(
                0,
                UnwindDrop {
                    place,
                    flag,
                    unless: None,
                    free: false,
                    during: None,
                    fill: None,
                },
            );
        }
        for (block, boxed) in freed {
            self.free_after(body, BlockId(block as u32), &boxed);
        }
        callees
    }

    /// A new drop flag, cleared in the prologue: the unwind table
    /// reads it from there on.
    fn unwind_flag(&self, body: &mut Body, span: shiba_span::Span) -> Local {
        let tcx = self.tcx();
        let bool_ty = tcx.bool();
        let flag = Local(body.locals.len() as u32);
        body.locals.push(LocalDecl {
            ty: bool_ty,
            mutable: true,
            name: None,
            span,
        });
        let clear = Stmt::Assign(
            Place::new(flag),
            Rvalue::Use(Operand::Const(Const::bool(bool_ty, false))),
        );
        let entry = &mut body.blocks[0];
        entry.stmts.insert(0, clear);
        entry.spans.insert(0, span);
        flag
    }

    /// Free the box `boxed` once the call ending `block` returns, without
    /// dropping what it held: a `Box<()>` aliasing it is dropped under a flag
    /// set across the call, so the unwind table frees it if the call panics.
    fn free_after(&self, body: &mut Body, block: BlockId, boxed: &Place) {
        let tcx = self.tcx();
        let TyKind::Adt(box_def, _) = tcx.kind(boxed.ty(body, self.ctxt)) else {
            return;
        };
        let free = BlockId(body.blocks.len() as u32);
        let Terminator::Call { next, .. } = &mut body.blocks[block.index()].term else {
            return;
        };
        let after = std::mem::replace(next, free);
        let span = body.blocks[block.index()].term_span;
        let unit = tcx.unit();
        let holder_ty = tcx.intern(TyKind::Adt(
            box_def,
            Substs::new(vec![GenericArg::Ty(unit)]),
        ));
        let holder = Place::new(Local(body.locals.len() as u32));
        body.locals.push(LocalDecl {
            ty: holder_ty,
            mutable: true,
            name: None,
            span,
        });
        let bool_ty = tcx.bool();
        let flag = self.unwind_flag(body, span);
        let set = |value| {
            Stmt::Assign(
                Place::new(flag),
                Rvalue::Use(Operand::Const(Const::bool(bool_ty, value))),
            )
        };
        body.unwind.insert(
            0,
            UnwindDrop {
                place: holder.clone(),
                flag,
                unless: None,
                free: false,
                during: None,
                fill: None,
            },
        );
        let unit_ptr = tcx.intern(TyKind::Ptr(shiba_ast::Mutability::Mut, unit));
        let cast = Rvalue::Cast(CastKind::PtrToPtr, Operand::Copy(boxed.field(0)), unit_ptr);
        let call = &mut body.blocks[block.index()];
        call.push(Stmt::Assign(holder.field(0), cast), span);
        call.push(set(true), span);
        let mut free_block = BasicBlock::new();
        // Cleared first, as drop elaboration does.
        free_block.push(set(false), span);
        free_block.term = Terminator::Drop {
            place: holder,
            guard: DropGuard::Flag(flag),
            next: after,
        };
        free_block.term_span = span;
        body.blocks.push(free_block);
    }

    /// Point every call to a trait method at the impl's method or a vtable
    /// slot, and hand back the bodies it discovered.
    fn rewrite_calls(&mut self, body: &mut Body) -> Vec<(DefId, Substs)> {
        let mut callees = Vec::new();
        let receivers: Vec<Option<Ty>> = body
            .blocks
            .iter()
            .map(|block| match &block.term {
                Terminator::Call { args, .. } => {
                    args.first().map(|arg| operand_ty(arg, body, self.ctxt))
                }
                _ => None,
            })
            .collect();
        for (index, block) in body.blocks.iter_mut().enumerate() {
            for stmt in &mut block.stmts {
                if let Stmt::Assign(_, rvalue) = stmt {
                    for_each_operand(rvalue, &mut |operand| {
                        self.resolve(operand, &mut callees);
                    });
                }
            }
            match &mut block.term {
                Terminator::Call {
                    func,
                    args,
                    dest,
                    next,
                } => {
                    let builtin = self.resolve_receiver(func, receivers[index], &mut callees);
                    for arg in args.iter_mut() {
                        self.resolve(arg, &mut callees);
                    }
                    if let Some(builtin) = builtin {
                        let rvalue = builtin_rvalue(builtin, args, receivers[index], self.ctxt);
                        block.stmts.push(Stmt::Assign(dest.clone(), rvalue));
                        block.term = Terminator::Goto(*next);
                    }
                }
                Terminator::SwitchInt(operand, _, _) => self.resolve(operand, &mut callees),
                Terminator::Assert { cond, index, .. } => {
                    self.resolve(cond, &mut callees);
                    if let Some((at, len)) = index {
                        self.resolve(at, &mut callees);
                        self.resolve(len, &mut callees);
                    }
                }
                _ => {}
            }
        }
        callees
    }

    fn resolve(&mut self, operand: &mut Operand, callees: &mut Vec<(DefId, Substs)>) {
        // A builtin has no function to point at, so the item stays as it is.
        let _ = self.resolve_receiver(operand, None, callees);
    }

    /// Resolve `operand` as a callee, whose first argument has type `receiver`.
    ///
    /// A method call on a `dyn` value names the trait's own `Self` placeholder,
    /// so the object is only known from the argument at the call site. A
    /// primitive's builtin operation is handed back for the caller to inline.
    fn resolve_receiver(
        &mut self,
        operand: &mut Operand,
        receiver: Option<Ty>,
        callees: &mut Vec<(DefId, Substs)>,
    ) -> Option<Builtin> {
        let Operand::Const(constant) = operand else {
            return None;
        };
        let ConstKind::FnItem(def, substs) = &constant.kind else {
            return None;
        };
        let (def, substs) = (*def, substs.clone());
        if !self.is_trait_method(def) {
            if self.ctxt.pkg().bodies.contains_key(&def) {
                callees.push((def, substs));
            }
            return None;
        }
        let target = self.resolve_trait_method(def, &substs, receiver)?;
        match target {
            Target::Impl(method, method_substs) => {
                constant.ty = self
                    .tcx()
                    .intern(TyKind::FnDef(method, method_substs.clone()));
                constant.kind = ConstKind::FnItem(method, method_substs.clone());
                if self.ctxt.pkg().bodies.contains_key(&method) {
                    callees.push((method, method_substs));
                }
            }
            Target::Vtable(trait_, slot, fn_ty) => {
                constant.ty = fn_ty;
                constant.kind = ConstKind::VtableMethod(trait_, slot);
            }
            Target::Builtin(builtin) => return Some(builtin),
        }
        None
    }

    /// The body of a trait method without one, at a type for which it is the language's own
    /// operation. Calls do that in place; `T::clone` as a value needs a function.
    fn builtin_body(&self, def: DefId, substs: &Substs) -> Option<Body> {
        let (ctxt, tcx) = (self.ctxt, self.tcx());
        if ctxt.pkg().bodies.contains_key(&def) || !self.is_trait_method(def) {
            return None;
        }
        let Some(Target::Builtin(builtin)) = self.resolve_trait_method(def, substs, None) else {
            return None;
        };
        let sig = ctxt.fn_sig(def)?;
        let inputs: Vec<Ty> = (sig.inputs.iter())
            .map(|&ty| normalize(ctxt, substs.subst(tcx, ty)))
            .collect();
        let args: Vec<Operand> = (1..=inputs.len())
            .map(|at| Operand::Copy(Place::new(Local(at as u32))))
            .collect();
        let value = builtin_rvalue(builtin, &args, inputs.first().copied(), ctxt);
        let output = normalize(ctxt, substs.subst(tcx, sig.output));
        Some(one_step_body(
            output,
            inputs,
            value,
            ctxt.pkg().def(def).span,
        ))
    }

    fn is_trait_method(&self, def: DefId) -> bool {
        let pkg = self.ctxt.pkg();
        let data = pkg.def(def);
        data.kind == DefKind::AssocFn
            && data
                .parent
                .is_some_and(|parent| pkg.def(parent).kind == DefKind::Trait)
    }

    /// The impl's version of a trait function that takes no `self`.
    fn resolve_static_trait_fn(&self, def: DefId, substs: &Substs) -> Option<Target> {
        let ctxt = self.ctxt;
        let trait_ = ctxt.pkg().def(def).parent?;
        let own = ctxt.generics_of(trait_).params.len();
        let tys: Vec<Ty> = substs.tys().collect();
        let receiver = *tys.get(own)?;
        if matches!(self.tcx().kind(receiver), TyKind::Param(..)) {
            return None;
        }
        let name = ctxt.pkg().def(def).name;
        let reference = TraitRef {
            trait_,
            self_ty: receiver,
            substs: Substs::new(tys.iter().take(own).map(|&ty| GenericArg::Ty(ty)).collect()),
        };
        match select(ctxt, &reference) {
            Ok(ImplSource::Impl(impl_id, impl_substs)) => {
                let Some(method) = impl_method(ctxt, impl_id, name) else {
                    return Some(Target::Impl(def, substs.clone()));
                };
                let mut args = impl_substs.0;
                args.extend(tys.iter().skip(own + 1).map(|&ty| GenericArg::Ty(ty)));
                Some(Target::Impl(method, Substs::new(args)))
            }
            _ => None,
        }
    }

    fn resolve_trait_method(
        &self,
        def: DefId,
        substs: &Substs,
        hint: Option<Ty>,
    ) -> Option<Target> {
        let ctxt = self.ctxt;
        let tcx = self.tcx();
        let sig = ctxt.fn_sig(def)?;
        // An associated function without `self` (`T::default()`) names `Self`
        // only through the substitution.
        let Some(&declared) = sig.inputs.first() else {
            return self.resolve_static_trait_fn(def, substs);
        };
        let self_ty = substs.subst(tcx, declared);
        // The first input is `&Self` for a `&self` receiver and `Self`
        // otherwise, so `Self` is the substituted type less at most that one
        // reference. Stripping every reference loses a `Self` that is itself
        // one: `impl Display for &str` declares `fn fmt(&self)`, whose first
        // input is `&&str`.
        let mut receiver = match (tcx.kind(declared), tcx.kind(self_ty)) {
            (TyKind::Ref(..), TyKind::Ref(_, _, inner)) => inner,
            _ => self_ty,
        };
        // A trait's items see its own arguments, then `Self`.
        let trait_ = ctxt.pkg().def(def).parent?;
        let own = ctxt.generics_of(trait_).params.len();
        let tys: Vec<Ty> = substs.tys().collect();
        let mut known = false;
        if let Some(&self_arg) = tys.get(own) {
            let open = match tcx.kind(self_arg) {
                TyKind::Param(..) => true,
                TyKind::Dyn(refs, ..) => {
                    is_object_trait(ctxt, self_arg, &refs, (trait_, &tys[..own]))
                }
                _ => false,
            };
            if !open {
                receiver = self_arg;
                known = true;
            }
        }
        // A method call on a trait object names the trait's own `Self`
        // placeholder, so the object is only known from the argument. A known
        // `Self = &dyn Trait` keeps its own impl.
        if let Some(hint) = hint.filter(|_| !known) {
            let hinted = strip_refs(tcx, hint);
            if matches!(tcx.kind(hinted), TyKind::Dyn(..))
                || matches!(tcx.kind(receiver), TyKind::Param(..))
            {
                receiver = hinted;
            }
        }
        let object = match tcx.kind(receiver) {
            TyKind::Dyn(refs, ..) => Some(refs),
            _ => None,
        };
        // `impl Tr for dyn Obj`: that impl's methods, not a slot of `Obj`'s vtable.
        let at = (trait_, tys.get(..own).unwrap_or(&tys));
        if let Some(refs) = object.filter(|refs| is_object_trait(ctxt, receiver, refs, at)) {
            let reference = TraitRef {
                self_ty: receiver,
                ..refs.first()?.clone()
            };
            // Without a slot it is a method of an `impl Other for dyn Trait`.
            if let Some(index) = method_index(ctxt, &reference, def, at.1) {
                let inputs = sig.inputs.iter().map(|&ty| substs.subst(tcx, ty));
                let fn_ty = tcx.intern(TyKind::FnPtr(
                    inputs.collect(),
                    substs.subst(tcx, sig.output),
                ));
                let slot = VTABLE_FIRST_METHOD + index;
                return Some(Target::Vtable(reference.trait_, slot, fn_ty));
            }
        }
        let name = ctxt.pkg().def(def).name;
        let reference = TraitRef {
            trait_,
            self_ty: receiver,
            substs: Substs::new(tys.iter().take(own).map(|&ty| GenericArg::Ty(ty)).collect()),
        };
        // The trait's default body, at the receiver's type.
        let default_body = || {
            let mut args = substs.clone();
            let mut types = args.0.iter_mut().filter_map(|arg| match arg {
                GenericArg::Ty(ty) => Some(ty),
                GenericArg::Region(_) => None,
            });
            if let Some(self_arg) = types.nth(own) {
                *self_arg = receiver;
            }
            Target::Impl(def, args)
        };
        match select(ctxt, &reference) {
            Ok(ImplSource::Impl(impl_id, impl_substs)) => {
                let Some(method) = impl_method(ctxt, impl_id, name) else {
                    return Some(default_body());
                };
                // The method's own arguments follow the impl's.
                let mut args = impl_substs.0;
                args.extend(tys.iter().skip(own + 1).map(|&ty| GenericArg::Ty(ty)));
                Some(Target::Impl(method, Substs::new(args)))
            }
            Ok(ImplSource::Builtin(BuiltinImpl::Clone | BuiltinImpl::Copy))
                if name.as_str() == "clone" =>
            {
                if let TyKind::Closure(_, captured) = tcx.kind(receiver) {
                    if let Some(env) = captured
                        .ty(0)
                        .filter(|&env| !shiba_typeck::is_copy(ctxt, env))
                    {
                        let args = [receiver, env].map(GenericArg::Ty).to_vec();
                        return Some(Target::Impl(closure_clone(ctxt)?, Substs::new(args)));
                    }
                }
                Some(Target::Builtin(Builtin::Copy))
            }
            // `clone_from`.
            Ok(ImplSource::Builtin(BuiltinImpl::Clone | BuiltinImpl::Copy))
                if ctxt.pkg().bodies.contains_key(&def) =>
            {
                Some(default_body())
            }
            Err(SelectionError::NotImplemented) => {
                builtin_op(ctxt, &reference, name.as_str()).map(Target::Builtin)
            }
            _ => None,
        }
    }

    /// Walk the body for the types that need drop glue and the `dyn` values
    /// that need a vtable.
    fn scan(&mut self, body: &Body) {
        self.run_glue(body);
        for local in &body.locals {
            self.named_glue(local.ty);
        }
        // A box freed on unwind runs `Box<()>`'s glue.
        for entry in body.unwind.iter().filter(|entry| entry.free) {
            self.named_glue(entry.ty(body, self.ctxt));
        }
        // A promoted temporary needs the vtables and bodies its value
        // names, though no operand of the body does.
        for promoted in &body.promoted {
            self.named_glue(promoted.ty);
            let mut dyns = Vec::new();
            const_dyns(&promoted.value, &mut dyns);
            for (source, object) in dyns {
                if let TyKind::Dyn(refs, ..) = self.tcx().kind(object) {
                    self.vtables_of(source, refs);
                }
            }
            let mut fns = Vec::new();
            const_fns(&promoted.value, &mut fns);
            for (def, substs) in fns {
                self.enqueue(def, substs);
            }
        }
        for block in &body.blocks {
            for stmt in &block.stmts {
                let Stmt::Assign(_, rvalue) = stmt else {
                    continue;
                };
                match rvalue {
                    Rvalue::Use(operand)
                    | Rvalue::Repeat(operand, _)
                    | Rvalue::UnOp(_, operand)
                    | Rvalue::Cast(_, operand, _) => self.operand(operand),
                    Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
                        self.operand(left);
                        self.operand(right);
                    }
                    Rvalue::Aggregate(kind, operands) => {
                        for operand in operands {
                            self.operand(operand);
                        }
                        match kind {
                            AggKind::Adt(_, _, substs) | AggKind::Closure(_, substs) => {
                                for ty in substs.tys() {
                                    self.named_glue(ty);
                                }
                            }
                            AggKind::Tuple | AggKind::Array => {}
                        }
                    }
                    Rvalue::Ref(..) | Rvalue::AddrOf(..) | Rvalue::Len(_) => {}
                    Rvalue::Discriminant(place) => self.named_glue(place.ty(body, self.ctxt)),
                }
                if let Rvalue::Cast(CastKind::Unsize, operand, target) = rvalue {
                    self.unsize(body, operand, *target);
                }
            }
            match &block.term {
                Terminator::Call { func, args, .. } => {
                    self.operand(func);
                    for arg in args {
                        self.operand(arg);
                    }
                }
                Terminator::SwitchInt(operand, _, _) => self.operand(operand),
                Terminator::Assert { cond, index, .. } => {
                    self.operand(cond);
                    if let Some((at, len)) = index {
                        self.operand(at);
                        self.operand(len);
                    }
                }
                Terminator::Drop { place, .. } => self.named_glue(place.ty(body, self.ctxt)),
                _ => {}
            }
        }
    }

    fn operand(&mut self, operand: &Operand) {
        if let Operand::Const(constant) = operand {
            self.named_glue(constant.ty);
            // A constant `&dyn Trait` points at its type's vtable.
            if let ConstKind::Static(def) | ConstKind::ConstData(def, _) = &constant.kind {
                self.const_vtables(*def);
            }
            // A callee may drop its type arguments (`drop_in_place::<T>`),
            // and nothing else in this body need name them.
            if let ConstKind::FnItem(callee, substs) = &constant.kind {
                let drops = is_intrinsic(self.ctxt, *callee)
                    && self.ctxt.pkg().def(*callee).name.as_str() == "drop_in_place";
                for ty in substs.tys() {
                    if drops {
                        self.run_drop(ty);
                    } else {
                        self.named_glue(ty);
                    }
                }
            }
        }
    }

    /// The vtables the value of the constant or static `def` points at.
    fn const_vtables(&mut self, def: DefId) {
        let ctxt = self.ctxt;
        let dyns = self.const_dyns.entry(def).or_insert_with(|| {
            let mut found = Vec::new();
            if let Ok(value) = shiba_typeck::eval_const(ctxt, def) {
                const_dyns(&value, &mut found);
            }
            let mut seen = FxHashSet::default();
            found.retain(|&pair| seen.insert(pair));
            found.into()
        });
        for &(source, object) in dyns.clone().iter() {
            if let TyKind::Dyn(refs, ..) = self.tcx().kind(object) {
                self.vtables_of(source, refs);
            }
        }
    }

    /// A `&Concrete` turned into a `&dyn Trait` needs that type's vtable.
    fn unsize(&mut self, body: &Body, operand: &Operand, target: Ty) {
        let inner = match self.tcx().kind(target) {
            TyKind::Ref(_, _, inner) => inner,
            TyKind::Adt(_, substs) if is_unsize_ptr(self.tcx(), target) => match substs.ty(0) {
                Some(inner) => inner,
                None => return,
            },
            _ => return,
        };
        let TyKind::Dyn(refs, ..) = self.tcx().kind(inner) else {
            return;
        };
        let (Operand::Move(place) | Operand::Copy(place)) = operand else {
            return;
        };
        let source = place.ty(body, self.ctxt);
        // A `dyn` upcast reads the vtable it has.
        if let TyKind::Ref(_, _, held) | TyKind::Ptr(_, held) = self.tcx().kind(source) {
            if matches!(self.tcx().kind(held), TyKind::Dyn(..)) {
                return;
            }
        }
        if let TyKind::Adt(_, substs) = self.tcx().kind(source) {
            if is_unsize_ptr(self.tcx(), source)
                && substs
                    .ty(0)
                    .is_some_and(|held| matches!(self.tcx().kind(held), TyKind::Dyn(..)))
            {
                return;
            }
        }
        // One level, as codegen: `&&str` to `&dyn Debug` is `&str`'s vtable.
        let source = match self.tcx().kind(source) {
            TyKind::Adt(_, substs) if is_unsize_ptr(self.tcx(), source) => {
                substs.ty(0).unwrap_or(source)
            }
            TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => inner,
            _ => source,
        };
        self.vtables_of(source, refs);
    }

    /// The vtables of `source` for each of `refs`, and its drop glue.
    fn vtables_of(&mut self, source: Ty, refs: Vec<TraitRef>) {
        let source = fix_regions(self.tcx(), source);
        // The type's size is a slot.
        if let (Some(message), Some((def, _))) =
            (sized_part(self.ctxt, source), self.visiting.clone())
        {
            self.report_big(def, message, self.ctxt.pkg().def(def).span);
        }
        // The vtable's drop slot holds this glue.
        self.run_drop(source);
        for reference in refs {
            let reference = fix_reference(self.tcx(), &reference);
            let key = vtable_key(self.ctxt, source, &reference);
            let item = Use::Vtable(key.clone());
            if self.record {
                self.current.push(item.clone());
            }
            if self.is_known(&item) {
                continue;
            }
            if self.vtables.insert(key) {
                let methods = vtable_methods(self.ctxt, source, &reference);
                let slot = self.vtable.len();
                self.vtable.push((source, reference.clone()));
                self.vtable_uses.push(Vec::new());
                // The methods are the vtable's uses, not the body's.
                let outer = std::mem::take(&mut self.current);
                for (method, substs) in methods {
                    self.enqueue(method, substs);
                }
                if self.record && needs_drop(self.ctxt, source) {
                    self.current
                        .push(Use::Glue(mangle::type_key(self.ctxt, source)));
                }
                // Its slots for the supertraits' vtables.
                let supers = self.vtable_supers(source, &reference);
                self.vtables_of(source, supers);
                self.vtable_uses[slot] = self.take_uses();
                self.current = outer;
            } else if self.unrun.on {
                // Seen, but maybe only from glue nothing runs.
                for (method, substs) in vtable_methods(self.ctxt, source, &reference) {
                    self.note_run((method, mangle::hash(self.ctxt, &substs)));
                }
                let supers = self.vtable_supers(source, &reference);
                self.vtables_of(source, supers);
            }
        }
    }

    /// The supertraits whose vtables `source`'s for `reference` points at.
    fn vtable_supers(&self, source: Ty, reference: &TraitRef) -> Vec<TraitRef> {
        let concrete = TraitRef {
            trait_: reference.trait_,
            self_ty: source,
            substs: reference.substs.clone(),
        };
        upcast_vtable_refs(self.ctxt, reference, &concrete)
    }

    /// Record the drop glue of `ty`, and of the fields it drops in turn.
    fn drop_glue(&mut self, ty: Ty) {
        let ty = fix_regions(self.tcx(), ty);
        if !needs_drop(self.ctxt, ty) {
            return;
        }
        if let Some(endless) = endless_drop(self.ctxt, ty) {
            let why = if endless.certain {
                TooDeep::Drop
            } else {
                TooDeep::GivenUp
            };
            self.too_deep.push((endless.adt, why));
            return;
        }
        let key = mangle::type_key(self.ctxt, ty);
        if self.record || self.known.is_some() {
            let item = Use::Glue(key.clone());
            if self.is_known(&item) {
                self.current.push(item);
                return;
            }
            if self.record {
                self.current.push(item);
            }
        }
        let run = self.unrun.on && !self.unrun.here && self.unrun.glue.insert(key.clone());
        if !self.drops.insert(key) {
            // Collected as unrun: only what it reaches is run now.
            if run {
                self.glue_parts(ty);
            }
            return;
        }
        let slot = self.drop_glue.len();
        self.drop_glue.push(ty);
        self.glue_uses.push(Vec::new());
        // What the glue calls is its own uses, not the body's.
        let outer = std::mem::take(&mut self.current);
        self.glue_parts(ty);
        self.glue_uses[slot] = self.take_uses();
        self.current = outer;
    }

    /// The `drop` method of `ty` and the glue of its fields.
    fn glue_parts(&mut self, ty: Ty) {
        let _reading = self.reading(|| Reader::Glue(mangle::type_key(self.ctxt, ty).into()));
        if let TyKind::Adt(def, substs) = self.tcx().kind(ty) {
            if let Some(method) = drop_method(self.ctxt, def) {
                self.enqueue(method, substs.clone());
            }
        }
        for field in field_types(self.ctxt, ty) {
            self.drop_glue(field);
        }
    }
}

fn undecided(tcx: &TyCtxt<'_>, substs: &Substs) -> bool {
    substs.tys().any(|ty| ty.has_error(tcx))
}

/// `E1021`'s message when `ty`, or a slice's element, is too big for the target.
fn sized_part(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Option<String> {
    let big = match ctxt.tcx().kind(ty) {
        TyKind::Slice(inner) => too_big(ctxt, inner),
        _ => too_big(ctxt, ty),
    };
    big.map(|big| too_big_message(big, ctxt.tcx()))
}

/// Empty the blocks no path reaches, which rustc does not compile.
fn clear_unreached(ctxt: &GlobalCtxt<'_>, body: &mut Body) {
    let mut reached = vec![false; body.blocks.len()];
    let mut stack = vec![0];
    while let Some(at) = stack.pop() {
        if !std::mem::replace(&mut reached[at], true) {
            let next = match &body.blocks[at].term {
                Terminator::Call { dest, .. }
                    if matches!(ctxt.tcx().kind(dest.ty(body, ctxt)), TyKind::Never) =>
                {
                    continue;
                }
                term => term.successors(),
            };
            stack.extend(next.into_iter().map(BlockId::index));
        }
    }
    for ((at, block), reached) in (0..).zip(&mut body.blocks).zip(reached) {
        if !reached {
            block.stmts.clear();
            block.spans.clear();
            block.term = trap(ctxt, BlockId(at));
        }
    }
}

/// The types a panic in `body` may drop: of each entry whose flag may be
/// set at something that can panic.
fn unwound(ctxt: &GlobalCtxt<'_>, body: &Body) -> Vec<Ty> {
    let entries: Vec<&UnwindDrop> = (body.unwind.iter())
        .filter(|entry| entry.fill.is_none())
        .collect();
    if entries.is_empty() {
        return Vec::new();
    }
    // A flag nothing writes is taken as set, as is one not written a constant.
    let mut set: FxHashSet<Local> = entries.iter().map(|entry| entry.flag).collect();
    for stmt in body.blocks.iter().flat_map(|block| &block.stmts) {
        if let Stmt::Assign(dest, _) = stmt {
            set.remove(&dest.local);
        }
    }
    let flags: FxHashSet<Local> = entries.iter().map(|entry| entry.flag).collect();
    let mut live: FxHashSet<Local> = FxHashSet::default();
    let mut into: Vec<Option<FxHashSet<Local>>> = vec![None; body.blocks.len()];
    into[0] = Some(set);
    let mut stack = vec![BlockId::START];
    while let Some(at) = stack.pop() {
        let mut state = into[at.index()].clone().unwrap_or_default();
        let block = &body.blocks[at.index()];
        for stmt in &block.stmts {
            if let Stmt::Assign(dest, rvalue) = stmt {
                if flags.contains(&dest.local) {
                    match rvalue {
                        Rvalue::Use(Operand::Const(Const {
                            kind: ConstKind::Bool(false),
                            ..
                        })) => state.remove(&dest.local),
                        _ => state.insert(dest.local),
                    };
                }
            }
        }
        if let Terminator::Call { .. } | Terminator::Drop { .. } | Terminator::Assert { .. } =
            &block.term
        {
            live.extend(&state);
        }
        for next in block.term.successors() {
            let known = into[next.index()].is_some();
            let entry = into[next.index()].get_or_insert_with(FxHashSet::default);
            let before = entry.len();
            entry.extend(&state);
            if !known || entry.len() > before {
                stack.push(next);
            }
        }
    }
    (entries.iter())
        .filter(|entry| live.contains(&entry.flag))
        .map(|entry| entry.ty(body, ctxt))
        .collect()
}

/// A panic: a cut body is not run, and if it ever were, must not be
/// undefined.
fn trap(ctxt: &GlobalCtxt<'_>, next: BlockId) -> Terminator {
    Terminator::Assert {
        cond: Operand::Const(Const::bool(ctxt.tcx().bool(), false)),
        expected: true,
        code: "P0005",
        index: None,
        next,
    }
}

/// Whether `def` is one of std's intrinsics.
fn is_intrinsic(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    ctxt.fn_sig(def)
        .and_then(|sig| sig.abi)
        .is_some_and(|abi| abi.as_str() == "shiba-intrinsic")
}

/// The supertrait references a vtable of `reference` points at, each
/// with `reference`'s own `Self`.
pub fn upcast_vtable_refs(
    ctxt: &GlobalCtxt<'_>,
    reference: &TraitRef,
    concrete: &TraitRef,
) -> Vec<TraitRef> {
    shiba_typeck::upcast_refs(ctxt, concrete)
        .into_iter()
        .map(|up| TraitRef {
            trait_: up.trait_,
            self_ty: reference.self_ty,
            substs: up.substs,
        })
        .collect()
}

/// `have` and `want`, two `dyn`s, differ in their principal trait.
pub fn is_upcast(tcx: &TyCtxt<'_>, have: Option<Ty>, want: Option<Ty>) -> bool {
    let first = |ty: Option<Ty>| match ty.map(|ty| tcx.kind(ty)) {
        Some(TyKind::Dyn(refs, ..)) => refs.first().map(|reference| reference.trait_),
        _ => None,
    };
    first(have) != first(want)
}

/// Whether `object`, a `dyn` of `refs`, has `trait_` at `args` in its vtable: its own
/// trait or a supertrait.
fn is_object_trait(
    ctxt: &GlobalCtxt<'_>,
    object: Ty,
    refs: &[TraitRef],
    (trait_, args): (DefId, &[Ty]),
) -> bool {
    matches!(ctxt.lang_name(trait_), Some("Fn" | "FnMut" | "FnOnce"))
        || refs.iter().any(|one| {
            let one = TraitRef {
                self_ty: object,
                ..one.clone()
            };
            let is = |bound: &TraitRef| bound.trait_ == trait_ && is_at(ctxt, bound, args);
            is(&one) || (object_methods(ctxt, &one).iter()).any(|(bound, _)| is(bound))
        })
}

/// Whether the trait arguments of `bound` are `args`: `dyn Two` of a
/// `trait Two: Put<i32> + Put<String>` has the methods of both.
fn is_at(ctxt: &GlobalCtxt<'_>, bound: &TraitRef, args: &[Ty]) -> bool {
    let known = |ty| GenericArg::Ty(normalize(ctxt, ty));
    let at = |args: Vec<GenericArg>| TraitRef {
        substs: Substs::new(args),
        ..bound.clone()
    };
    let want = at(args.iter().copied().map(known).collect());
    shiba_typeck::same_trait(ctxt, &at(bound.substs.tys().map(known).collect()), &want)
}

/// The slot of `source`'s vtable that holds the vtable of its supertrait
/// `want`: after the methods, in [`shiba_typeck::upcast_refs`] order.
pub fn upcast_slot(ctxt: &GlobalCtxt<'_>, source: &TraitRef, want: &TraitRef) -> Option<u32> {
    let index = shiba_typeck::upcast_refs(ctxt, source)
        .iter()
        .position(|up| {
            let args: Vec<Ty> = want.substs.tys().collect();
            up.trait_ == want.trait_ && is_at(ctxt, up, &args)
        })?;
    let methods = shiba_typeck::object_methods(ctxt, source).len();
    Some(VTABLE_FIRST_METHOD + methods as u32 + index as u32)
}

/// The vtable slot a `dyn` to `dyn` cast loads: `Some(None)` keeps the
/// vtable (same principal, or none on the target), `None` is no supertrait.
pub fn dyn_cast_slot(
    ctxt: &GlobalCtxt<'_>,
    have: &[TraitRef],
    want: &[TraitRef],
) -> Option<Option<u32>> {
    fn principal<'a>(ctxt: &GlobalCtxt<'_>, refs: &'a [TraitRef]) -> Option<&'a TraitRef> {
        refs.iter()
            .find(|r| !matches!(ctxt.lang_name(r.trait_), Some("Send" | "Sync" | "Static")))
    }
    let Some(want) = principal(ctxt, want) else {
        return Some(None);
    };
    let have = principal(ctxt, have)?;
    if have.trait_ == want.trait_ {
        return Some(None);
    }
    upcast_slot(ctxt, have, want).map(Some)
}

/// `reference` with the lifetimes of an instance.
fn fix_reference(tcx: &TyCtxt<'_>, reference: &TraitRef) -> TraitRef {
    TraitRef {
        trait_: reference.trait_,
        self_ty: fix_regions(tcx, reference.self_ty),
        substs: fix_args(tcx, reference.substs.clone()),
    }
}

/// What a vtable is told apart by: the type and the trait reference.
fn vtable_key(ctxt: &GlobalCtxt<'_>, ty: Ty, reference: &TraitRef) -> String {
    let reference = &fix_reference(ctxt.tcx(), reference);
    let mut key = format!(
        "{}|{}#{}",
        mangle::type_key(ctxt, ty),
        reference.display(ctxt.tcx()),
        mangle::path(ctxt, reference.trait_)
    );
    for arg in reference.substs.tys() {
        key.push(',');
        key.push_str(&mangle::type_key(ctxt, arg));
    }
    key
}

/// How many parts that need dropping a type may have, at every depth, for
/// drop glue to inline it.
const INLINE_PARTS: u32 = 48;

/// Whether the drop glue around a value of `ty` inlines its drop, not calls
/// its glue: in full, a large tree of enums makes every level's glue hold a
/// copy of all the levels below, with megabytes of frame.
pub fn glue_inlines(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    struct Inlines(bool);
    let count = || {
        let mut left = INLINE_PARTS;
        let mut stack = vec![ty];
        while let Some(ty) = stack.pop() {
            for field in field_types(ctxt, ty) {
                if needs_drop(ctxt, field) {
                    if left == 0 {
                        return Inlines(false);
                    }
                    left -= 1;
                    stack.push(field);
                }
            }
        }
        Inlines(true)
    };
    ctxt.memo(ty, count).0
}

/// The types of `ty`'s fields, which its drop glue drops in turn.
pub fn field_types(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Vec<Ty> {
    let tcx = ctxt.tcx();
    match tcx.kind(ty) {
        TyKind::Tuple(items) => items,
        TyKind::Array(inner, len) => {
            if tcx.const_value(len) == Some(0) {
                Vec::new()
            } else {
                vec![inner]
            }
        }
        TyKind::Closure(_, substs) => substs
            .ty(0)
            .map_or_else(Vec::new, |env| field_types(ctxt, env)),
        TyKind::Adt(def, substs) => ctxt
            .adt_def(def)
            .map(|adt| {
                adt.variants
                    .iter()
                    .flat_map(|variant| variant.fields.iter())
                    .map(|field| ctxt.field_ty(field, &substs))
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn operand_ty(operand: &Operand, body: &Body, ctxt: &GlobalCtxt<'_>) -> Ty {
    match operand {
        Operand::Copy(place) | Operand::Move(place) => place.ty(body, ctxt),
        Operand::Const(constant) => constant.ty,
    }
}

/// `std::clone::closure`.
fn closure_clone(ctxt: &GlobalCtxt<'_>) -> Option<DefId> {
    let pkg = ctxt.pkg();
    let module = pkg.def(ctxt.lang_item("Clone")?).parent?;
    let mut items = pkg.children(module).iter().copied();
    items.find(|&item| pkg.def(item).name.as_str() == "closure")
}

fn strip_refs(tcx: &TyCtxt<'_>, ty: Ty) -> Ty {
    let mut current = ty;
    for _ in 0..8 {
        match tcx.kind(current) {
            TyKind::Ref(_, _, inner) => current = inner,
            _ => return current,
        }
    }
    current
}

/// The concrete methods a vtable of `ty` implementing `reference` holds, in
/// the trait's declaration order, each with the type arguments codegen must
/// instantiate it at.
pub fn vtable_methods(ctxt: &GlobalCtxt<'_>, ty: Ty, reference: &TraitRef) -> Vec<(DefId, Substs)> {
    let concrete = TraitRef {
        trait_: reference.trait_,
        self_ty: ty,
        substs: reference.substs.clone(),
    };
    // Supertrait methods follow the trait's own, each from its own impl.
    let mut methods = Vec::new();
    for (bound, child) in object_methods(ctxt, &concrete) {
        let Ok(ImplSource::Impl(impl_id, impl_substs)) = select(ctxt, &bound) else {
            return Vec::new();
        };
        // A default method's arguments: the trait's own, then `Self`.
        let mut defaults: Vec<GenericArg> = bound.substs.tys().map(GenericArg::Ty).collect();
        defaults.push(GenericArg::Ty(ty));
        match impl_method(ctxt, impl_id, ctxt.pkg().def(child).name) {
            Some(method) => methods.push((method, impl_substs)),
            None => methods.push((child, Substs::new(defaults))),
        }
    }
    methods
}

/// The vtable position of the method called `name` of `reference`'s trait
/// or a supertrait, in [`object_methods`] order.
/// The slot of the trait method `def` at the trait arguments `args`; two supertraits
/// may both have a method of its name (`Debug::fmt`, `Display::fmt`).
fn method_index(
    ctxt: &GlobalCtxt<'_>,
    reference: &TraitRef,
    def: DefId,
    args: &[Ty],
) -> Option<u32> {
    object_methods(ctxt, reference)
        .iter()
        .position(|(bound, child)| *child == def && is_at(ctxt, bound, args))
        .map(|index| index as u32)
}

fn impl_method(ctxt: &GlobalCtxt<'_>, impl_id: DefId, name: Symbol) -> Option<DefId> {
    ctxt.pkg().children(impl_id).iter().copied().find(|&child| {
        let data = ctxt.pkg().def(child);
        data.kind == DefKind::AssocFn && data.name == name
    })
}

/// Select the impl of a fully concrete trait reference.
fn select(ctxt: &GlobalCtxt<'_>, reference: &TraitRef) -> Result<ImplSource, SelectionError> {
    let infcx = InferCtxt::new(ctxt.tcx());
    let closures = FxHashMap::default();
    // `reference` names the types behind `-> impl Trait`; a closure's recorded
    // signature does not, and would match nothing.
    let reveal = |ty| normalize(ctxt, ty);
    let mut source = Solver::new(ctxt, &infcx, &closures)
        .revealing(&reveal)
        .select(reference, &[])?;
    // Its own lifetimes come erased, which in a `type Out = fn(&'a str)` would stand for any.
    if let ImplSource::Impl(_, substs) = &mut source {
        *substs = fix_args(ctxt.tcx(), std::mem::take(substs));
    }
    Ok(source)
}

/// The builtin operation a primitive performs for a comparison trait's method.
fn builtin_op(ctxt: &GlobalCtxt<'_>, reference: &TraitRef, method: &str) -> Option<Builtin> {
    let tcx = ctxt.tcx();
    let primitive = matches!(
        tcx.kind(reference.self_ty),
        TyKind::Int(_) | TyKind::Uint(_) | TyKind::Float(_) | TyKind::Bool | TyKind::Char
    );
    if !primitive || reference.substs.tys().any(|ty| ty != reference.self_ty) {
        return None;
    }
    let bin = |op| Some(Builtin::Bin(op));
    match (tcx.def_name(reference.trait_).as_str(), method) {
        ("PartialEq", "eq") => bin(BinOp::Eq),
        ("PartialEq", "ne") => bin(BinOp::Ne),
        ("PartialOrd", "lt") => bin(BinOp::Lt),
        ("PartialOrd", "gt") => bin(BinOp::Gt),
        ("PartialOrd", "le") => bin(BinOp::Le),
        ("PartialOrd", "ge") => bin(BinOp::Ge),
        _ => None,
    }
}

/// The rvalue a builtin call becomes. The receiver is `&self`, so it is read
/// through the reference.
fn builtin_rvalue(
    builtin: Builtin,
    args: &[Operand],
    receiver: Option<Ty>,
    ctxt: &GlobalCtxt<'_>,
) -> Rvalue {
    let mut operands = args.iter().cloned();
    let first = operands.next().map(|operand| match (&operand, receiver) {
        (Operand::Copy(place) | Operand::Move(place), Some(ty))
            if matches!(ctxt.tcx().kind(ty), TyKind::Ref(..)) =>
        {
            Operand::Copy(place.deref())
        }
        _ => operand,
    });
    let unit = || Operand::Const(Const::unit(ctxt.tcx().unit()));
    let first = first.unwrap_or_else(unit);
    match builtin {
        // A comparison's right side is `&Rhs`.
        Builtin::Bin(
            op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge),
        ) => {
            let second = match operands.next() {
                Some(Operand::Copy(place) | Operand::Move(place)) => Operand::Copy(place.deref()),
                other => other.unwrap_or_else(unit),
            };
            Rvalue::BinOp(op, first, second)
        }
        Builtin::Bin(op) => Rvalue::BinOp(op, first, operands.next().unwrap_or_else(unit)),
        Builtin::Copy => Rvalue::Use(first),
    }
}

/// Whether the value of the constant or static `def` holds a function or a vtable.
pub fn points_at_code(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    let (mut fns, mut dyns) = (Vec::new(), Vec::new());
    if let Ok(value) = shiba_typeck::eval_const(ctxt, def) {
        const_fns(&value, &mut fns);
        const_dyns(&value, &mut dyns);
    }
    !fns.is_empty() || !dyns.is_empty()
}

/// The functions `body` uses as values (`let f: fn() = g`, an argument, a
/// constant or `static` holding one), not only calls: each needs a body of
/// its own for its address.
fn fn_values(ctxt: &GlobalCtxt<'_>, body: &Body) -> Vec<(DefId, Substs)> {
    let mut found = Vec::new();
    let mut take = |operand: &Operand| match operand {
        Operand::Const(Const {
            kind: ConstKind::FnItem(def, substs),
            ..
        }) => found.push((*def, substs.clone())),
        Operand::Const(Const {
            kind: ConstKind::Static(def) | ConstKind::ConstData(def, _),
            ..
        }) => {
            if let Ok(value) = shiba_typeck::eval_const(ctxt, *def) {
                const_fns(&value, &mut found);
            }
        }
        _ => {}
    };
    for block in &body.blocks {
        for stmt in &block.stmts {
            match stmt {
                Stmt::Assign(_, Rvalue::Use(operand) | Rvalue::Cast(_, operand, _)) => {
                    take(operand);
                }
                Stmt::Assign(_, Rvalue::Aggregate(_, operands)) => {
                    operands.iter().for_each(&mut take);
                }
                _ => {}
            }
        }
        if let Terminator::Call { args, .. } = &block.term {
            args.iter().for_each(&mut take);
        }
    }
    // A foreign one has no body here.
    found.retain(|(def, _)| ctxt.pkg().def(*def).kind != DefKind::ExternFn);
    found
}

/// The functions a constant value holds.
/// The (source, object) types of the `&dyn Trait`s in a constant value.
/// The body a tuple struct's or a tuple variant's constructor is
/// emitted as: build the value from its arguments. `None` for anything else.
fn constructor_body(ctxt: &GlobalCtxt<'_>, def: DefId) -> Option<Body> {
    let tcx = ctxt.tcx();
    let data = ctxt.pkg().def(def);
    let (adt, variant) = match data.kind {
        DefKind::Struct => (def, 0),
        DefKind::Variant => {
            let parent = data.parent?;
            let index = (ctxt.adt_def(parent)?)
                .variants
                .iter()
                .position(|candidate| candidate.def_id == def)?;
            (parent, index as u32)
        }
        _ => return None,
    };
    let found = ctxt.adt_def(adt)?.variants.get(variant as usize)?;
    if found.kind != VariantKind::Tuple {
        return None;
    }
    // The fields are in terms of the type's own parameters; the instance's
    // substitution is applied to this body as to any other.
    let substs = ctxt.generics_of(adt).identity(tcx);
    let span = data.span;
    let fields: Vec<Ty> = found.fields.iter().map(|field| field.ty).collect();
    let operands = (1..=fields.len())
        .map(|at| Operand::Move(Place::new(Local(at as u32))))
        .collect();
    let whole = tcx.intern(TyKind::Adt(adt, substs.clone()));
    let value = Rvalue::Aggregate(AggKind::Adt(adt, variant, substs), operands);
    Some(one_step_body(whole, fields, value, span))
}

/// The body of a function that takes `inputs` and returns `value`, made from its arguments.
fn one_step_body(output: Ty, inputs: Vec<Ty>, value: Rvalue, span: Span) -> Body {
    let arg_count = inputs.len();
    let locals = std::iter::once(output)
        .chain(inputs)
        .enumerate()
        .map(|(at, ty)| LocalDecl {
            ty,
            mutable: at == 0,
            name: None,
            span,
        })
        .collect();
    let mut block = BasicBlock::new();
    block.push(Stmt::Assign(Place::new(Local::RETURN), value), span);
    block.term = Terminator::Return;
    block.term_span = span;
    Body {
        locals,
        blocks: vec![block],
        arg_count,
        span,
        guard_views: Box::default(),
        fake_borrows: Box::default(),
        annotated: Vec::new(),
        unwind: Vec::new(),
        promoted: Vec::new(),
        written: None,
        deaths: Box::default(),
    }
}

fn const_dyns(value: &shiba_typeck::ConstValue, found: &mut Vec<(Ty, Ty)>) {
    match value {
        shiba_typeck::ConstValue::Dyn(inner, source, object) => {
            found.push((*source, *object));
            const_dyns(inner, found);
        }
        shiba_typeck::ConstValue::Repeat(item, _) => const_dyns(item, found),
        shiba_typeck::ConstValue::Array(items)
        | shiba_typeck::ConstValue::Slice(items)
        | shiba_typeck::ConstValue::Adt(_, items) => {
            for item in items {
                const_dyns(item, found);
            }
        }
        _ => {}
    }
}

fn const_fns(value: &shiba_typeck::ConstValue, found: &mut Vec<(DefId, Substs)>) {
    match value {
        shiba_typeck::ConstValue::Fn(def) => found.push((*def, Substs::empty())),
        shiba_typeck::ConstValue::Dyn(inner, ..) => const_fns(inner, found),
        shiba_typeck::ConstValue::Repeat(item, _) => const_fns(item, found),
        shiba_typeck::ConstValue::Array(items)
        | shiba_typeck::ConstValue::Slice(items)
        | shiba_typeck::ConstValue::Adt(_, items) => {
            for item in items {
                const_fns(item, found);
            }
        }
        _ => {}
    }
}

/// Whether `def` is a function that it and every item around it declare no
/// lifetime, type or const parameter and no `Self` for: then every use names
/// it at no arguments. Not a closure: one is reached at its caller's
/// arguments too (`mk(fn(x) { x + 7 })` in `tests/run/fn_ptr_cast.shiba`).
fn no_generics(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    matches!(ctxt.pkg().def(def).kind, DefKind::Fn | DefKind::AssocFn)
        && std::iter::successors(Some(def), |&id| ctxt.pkg().scope_parent(id)).all(|id| {
            let generics = ctxt.generics_of(id);
            generics.params.is_empty()
                && generics.lifetimes.is_empty()
                && generics.offset == 0
                && !elides_lifetime(ctxt, id)
        })
}

/// Whether `id` is an impl of a trait for a type with lifetimes. Drop glue asks for the
/// `drop` of `X<'_>` at the lifetimes of `X`, which the impl does not declare.
fn elides_lifetime(ctxt: &GlobalCtxt<'_>, id: DefId) -> bool {
    let self_ty = ctxt.impl_trait_ref(id).map(|reference| reference.self_ty);
    self_ty.is_some_and(|ty| match ctxt.tcx().kind(ty) {
        TyKind::Adt(_, substs) => substs
            .0
            .iter()
            .any(|arg| matches!(arg, GenericArg::Region(_))),
        _ => false,
    })
}

/// `body` with each generic parameter replaced by the argument for it.
pub fn subst_body(ctxt: &GlobalCtxt<'_>, def: DefId, body: &Body, substs: &Substs) -> Body {
    subst_body_owned(ctxt, def, body.clone(), substs)
}

/// [`subst_body`], folding `body` in place rather than a copy.
fn subst_body_owned(ctxt: &GlobalCtxt<'_>, def: DefId, mut out: Body, substs: &Substs) -> Body {
    let tcx = ctxt.tcx();
    let mut substituter = Substituter {
        ctxt,
        substs,
        assoc: assoc_values(ctxt, def, substs),
    };
    note_opaque_uses(ctxt, def, &out);
    for local in &mut out.locals {
        local.ty = substituter.fold_ty(tcx, local.ty);
    }
    for promoted in &mut out.promoted {
        promoted.ty = substituter.fold_ty(tcx, promoted.ty);
        (promoted.value).map_tys(&mut |ty| substituter.fold_ty(tcx, ty));
    }
    for block in &mut out.blocks {
        for stmt in &mut block.stmts {
            if let Stmt::Assign(_, rvalue) = stmt {
                subst_rvalue(tcx, &mut substituter, rvalue);
            }
        }
        match &mut block.term {
            Terminator::Call { func, args, .. } => {
                subst_operand(tcx, &mut substituter, func);
                for arg in args {
                    subst_operand(tcx, &mut substituter, arg);
                }
            }
            Terminator::SwitchInt(operand, _, _) => subst_operand(tcx, &mut substituter, operand),
            Terminator::Assert { cond, index, .. } => {
                subst_operand(tcx, &mut substituter, cond);
                if let Some((at, len)) = index {
                    subst_operand(tcx, &mut substituter, at);
                    subst_operand(tcx, &mut substituter, len);
                }
            }
            _ => {}
        }
    }
    out
}

/// `is_copy::<T>()` folded to its answer, the branch it decides made the
/// only one: the dead arm's callees are never collected nor compiled.
fn fold_is_copy(ctxt: &GlobalCtxt<'_>, body: &mut Body) {
    let tcx = ctxt.tcx();
    let span = body.span;
    let mut folded = false;
    for block in &mut body.blocks {
        let Terminator::Call {
            func:
                Operand::Const(Const {
                    kind: ConstKind::FnItem(def, substs),
                    ..
                }),
            dest,
            next,
            ..
        } = &block.term
        else {
            continue;
        };
        let intrinsic = ctxt
            .fn_sig(*def)
            .and_then(|sig| sig.abi)
            .is_some_and(|abi| abi.as_str() == "shiba-intrinsic");
        if !intrinsic || ctxt.pkg().def(*def).name.as_str() != "is_copy" {
            continue;
        }
        let ty = substs.tys().next().unwrap_or_else(|| tcx.error());
        let value = Const {
            ty: tcx.bool(),
            kind: ConstKind::Bool(shiba_typeck::is_copy(ctxt, ty)),
            written: None,
        };
        let (dest, next) = (dest.clone(), *next);
        block
            .stmts
            .push(Stmt::Assign(dest, Rvalue::Use(Operand::Const(value))));
        block.spans.push(span);
        block.term = Terminator::Goto(next);
        folded = true;
    }
    if !folded {
        return;
    }
    // Locals every write of which is the same known bool.
    let mut opaque: FxHashSet<Local> = (1..=body.arg_count as u32).map(Local).collect();
    let mut writes: FxHashMap<Local, Vec<Operand>> = FxHashMap::default();
    for block in &body.blocks {
        for stmt in &block.stmts {
            let Stmt::Assign(place, rvalue) = stmt else {
                continue;
            };
            match rvalue {
                Rvalue::Use(operand) if place.proj.is_empty() => {
                    writes.entry(place.local).or_default().push(operand.clone());
                }
                Rvalue::Ref(_, borrowed) | Rvalue::AddrOf(_, borrowed) => {
                    opaque.insert(borrowed.local);
                    opaque.insert(place.local);
                }
                _ => {
                    opaque.insert(place.local);
                }
            }
        }
        if let Terminator::Call { dest, .. } = &block.term {
            opaque.insert(dest.local);
        }
    }
    let mut known: FxHashMap<Local, bool> = FxHashMap::default();
    let value_of = |operand: &Operand, known: &FxHashMap<Local, bool>| match operand {
        Operand::Const(Const {
            kind: ConstKind::Bool(bit),
            ..
        }) => Some(*bit),
        Operand::Copy(place) | Operand::Move(place) if place.proj.is_empty() => {
            known.get(&place.local).copied()
        }
        _ => None,
    };
    loop {
        let mut grew = false;
        for (local, operands) in &writes {
            if opaque.contains(local) || known.contains_key(local) {
                continue;
            }
            let bits: Option<Vec<bool>> = operands.iter().map(|o| value_of(o, &known)).collect();
            if let Some(bits) = bits.filter(|bits| bits.iter().all(|&bit| bit == bits[0])) {
                known.insert(*local, bits[0]);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    for block in &mut body.blocks {
        if let Terminator::SwitchInt(operand, arms, otherwise) = &block.term {
            if let Some(bit) = value_of(operand, &known) {
                let target = arms
                    .iter()
                    .find(|(value, _)| *value == u128::from(bit))
                    .map_or(*otherwise, |(_, target)| *target);
                block.term = Terminator::Goto(target);
            }
        }
    }
    let mut live = vec![false; body.blocks.len()];
    let mut stack = vec![BlockId::START];
    while let Some(id) = stack.pop() {
        if std::mem::replace(&mut live[id.0 as usize], true) {
            continue;
        }
        match &body.blocks[id.0 as usize].term {
            Terminator::Goto(next)
            | Terminator::Call { next, .. }
            | Terminator::Drop { next, .. }
            | Terminator::Assert { next, .. } => stack.push(*next),
            Terminator::SwitchInt(_, arms, otherwise) => {
                stack.extend(arms.iter().map(|(_, target)| *target));
                stack.push(*otherwise);
            }
            Terminator::Return | Terminator::Unreachable => {}
        }
    }
    for (block, live) in body.blocks.iter_mut().zip(live) {
        if !live {
            block.stmts.clear();
            block.spans.clear();
            block.term = Terminator::Unreachable;
        }
    }
}

/// Tell `ctxt` whose `-> impl Trait` the locals of `def`'s body name, the
/// ones those return included: the object built from it holds their types.
fn note_opaque_uses(ctxt: &GlobalCtxt<'_>, def: DefId, body: &Body) {
    let tcx = ctxt.tcx();
    let mut found: Vec<DefId> = Vec::new();
    let mut stack: Vec<Ty> = body
        .locals
        .iter()
        .map(|local| local.ty)
        .filter(|&ty| tcx.flags(ty).intersects(TyFlags::PROJECTION))
        .collect();
    while let Some(ty) = stack.pop() {
        if let TyKind::Opaque(opaque, ..) = tcx.kind(ty) {
            if !found.contains(&opaque) {
                found.push(opaque);
                stack.extend(ctxt.hidden_tys(opaque));
            }
        }
        stack.extend(ty.walk(tcx));
    }
    if !found.is_empty() {
        ctxt.note_opaque_uses(def, found);
    }
}

struct Substituter<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    substs: &'a Substs,
    /// A default method's associated types and their values for its `Self`.
    assoc: Vec<(Ty, Ty)>,
}

/// The value of each associated type of the trait that holds `def`, when
/// `def` is a trait's item and its `Self` is known.
fn assoc_values(ctxt: &GlobalCtxt<'_>, def: DefId, substs: &Substs) -> Vec<(Ty, Ty)> {
    let pkg = ctxt.pkg();
    let Some(trait_) = pkg
        .def(def)
        .parent
        .filter(|&parent| pkg.def(parent).kind == DefKind::Trait)
    else {
        return Vec::new();
    };
    let own = ctxt.generics_of(trait_).params.len();
    let tys: Vec<Ty> = substs.tys().collect();
    let Some(&self_ty) = tys.get(own) else {
        return Vec::new();
    };
    let reference = TraitRef {
        trait_,
        self_ty,
        substs: Substs::new(tys.iter().take(own).map(|&ty| GenericArg::Ty(ty)).collect()),
    };
    let Ok(ImplSource::Impl(impl_id, impl_substs)) = select(ctxt, &reference) else {
        return Vec::new();
    };
    let params = shiba_typeck::assoc_params(ctxt, trait_);
    let assoc = pkg
        .children(trait_)
        .iter()
        .filter(|&&child| pkg.def(child).kind == DefKind::AssocType);
    let mut out = Vec::new();
    for (&param, &child) in params.iter().zip(assoc) {
        let name = pkg.def(child).name;
        if let Some(value) = ctxt.impl_assoc_ty(impl_id, name) {
            out.push((param, impl_substs.subst(ctxt.tcx(), value)));
        }
    }
    out
}

/// `<Self as Trait>::Name` decided by the impl `select` finds, or `ty` itself
/// when nothing decides it.
fn normalize_projection(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Ty {
    let tcx = ctxt.tcx();
    // A `-> impl Trait` is the type its function's body returns.
    if let TyKind::Opaque(def, index, substs) = tcx.kind(ty) {
        if let Some(revealed) = impl_opaque(ctxt, def, &substs) {
            return revealed;
        }
        return ctxt
            .hidden_ty(def, index)
            .map_or(ty, |hidden| substs.subst(tcx, hidden));
    }
    let TyKind::Projection {
        trait_,
        substs,
        name,
    } = tcx.kind(ty)
    else {
        return ty;
    };
    let Some(self_ty) = substs.ty(0) else {
        return ty;
    };
    let (args, own) = ctxt.split_projection(trait_, name, &substs);
    let reference = TraitRef {
        trait_,
        self_ty,
        substs: Substs::new(args.iter().skip(1).copied().collect()),
    };
    if matches!(tcx.kind(self_ty), TyKind::Dyn(..)) {
        let infcx = InferCtxt::new(tcx);
        let closures = FxHashMap::default();
        let solver = Solver::new(ctxt, &infcx, &closures);
        if let Some(found) = solver.object_item(&reference, name.as_str(), &[]) {
            return found.unwrap_or(ty);
        }
    }
    let Ok(ImplSource::Impl(impl_id, impl_substs)) = select(ctxt, &reference) else {
        return ty;
    };
    let Some(resolved) = ctxt.impl_assoc_value(impl_id, name, &impl_substs, own) else {
        return ty;
    };
    if resolved == ty {
        return ty;
    }
    resolved
}

/// A trait method's `-> impl Trait`: the return type of the impl's
/// method, when the impl `select`s for `Self` defines it.
fn impl_opaque(ctxt: &GlobalCtxt<'_>, def: DefId, substs: &Substs) -> Option<Ty> {
    let pkg = ctxt.pkg();
    let trait_ = pkg
        .def(def)
        .parent
        .filter(|&parent| pkg.def(parent).kind == DefKind::Trait)?;
    let own = ctxt.generics_of(trait_).params.len();
    let tys: Vec<Ty> = substs.tys().collect();
    let self_ty = *tys.get(own)?;
    let reference = TraitRef {
        trait_,
        self_ty,
        substs: Substs::new(tys.iter().take(own).map(|&ty| GenericArg::Ty(ty)).collect()),
    };
    let Ok(ImplSource::Impl(impl_id, impl_substs)) = select(ctxt, &reference) else {
        return None;
    };
    let method = impl_method(ctxt, impl_id, pkg.def(def).name)?;
    let output = ctxt.fn_sig(method)?.output;
    let mut args = impl_substs.0;
    args.extend(tys.iter().skip(own + 1).map(|&ty| GenericArg::Ty(ty)));
    Some(Substs::new(args).subst(ctxt.tcx(), output))
}

/// `ty` with every projection whose self type is known replaced by what the
/// impl for it declares. Mono has no inference variables left, so a projection
/// that survives this is one nothing decides (a `dyn` trait object's own
/// associated type) rather than one the substitution could have resolved.
pub fn normalize(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Ty {
    if !ctxt.tcx().flags(ty).intersects(TyFlags::PROJECTION) {
        return ty;
    }
    struct Normalizer<'a, 'pkg> {
        ctxt: &'a GlobalCtxt<'pkg>,
    }
    impl Folder for Normalizer<'_, '_> {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            if !tcx.flags(ty).intersects(TyFlags::PROJECTION) {
                return ty;
            }
            let ty = shiba_types::fold_ty(self, tcx, ty);
            let resolved = normalize_projection(self.ctxt, ty);
            if resolved == ty {
                ty
            } else {
                self.fold_ty(tcx, resolved)
            }
        }
    }
    Normalizer { ctxt }.fold_ty(ctxt.tcx(), ty)
}

impl Folder for Substituter<'_, '_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        let mut ty = ty;
        for &(param, value) in &self.assoc {
            ty = replace_ty(tcx, ty, param, value);
        }
        let ty = self.substs.subst(tcx, ty);
        // The substitution may have made a projection's self type concrete.
        fix_regions(tcx, normalize(self.ctxt, ty))
    }

    /// Codegen treats every lifetime alike, so there is one instance for all of them. An
    /// edit's build finds it again without knowing which lifetimes it was first made with.
    fn fold_region(&mut self, _tcx: &TyCtxt, _region: Region) -> Region {
        Region::Static
    }
}

/// The value of the associated const `def` at `substs`: for a trait's, the
/// impl's, or the default when the impl keeps it. `None` while they are open.
fn assoc_value(
    ctxt: &GlobalCtxt<'_>,
    def: DefId,
    substs: &Substs,
) -> Option<Result<shiba_typeck::ConstValue, shiba_typeck::ConstError>> {
    let tcx = ctxt.tcx();
    if substs.tys().any(|ty| shiba_typeck::is_open(tcx, ty)) {
        return None;
    }
    let substs = Substs::new(
        (substs.0.iter())
            .map(|arg| match arg {
                GenericArg::Ty(ty) => GenericArg::Ty(normalize(ctxt, *ty)),
                region @ GenericArg::Region(_) => *region,
            })
            .collect(),
    );
    Some(shiba_typeck::eval_const_at(ctxt, def, &substs))
}

/// [`assoc_value`], for mono's `ConstKind`.
fn assoc_const(ctxt: &GlobalCtxt<'_>, def: DefId, substs: &Substs) -> Option<ConstKind> {
    use shiba_typeck::ConstValue;
    Some(match assoc_value(ctxt, def, substs)?.ok()? {
        ConstValue::Int(bits) => ConstKind::Int(bits),
        ConstValue::Float(value) => ConstKind::Float(value.to_bits()),
        ConstValue::Bool(value) => ConstKind::Bool(value),
        ConstValue::Char(value) => ConstKind::Char(value),
        ConstValue::Str(text) => ConstKind::Str(text),
        ConstValue::Bytes(text) => ConstKind::Bytes(text),
        _ => return None,
    })
}

fn subst_operand(tcx: &TyCtxt<'_>, substituter: &mut Substituter<'_, '_>, operand: &mut Operand) {
    if let Operand::Const(constant) = operand {
        constant.ty = substituter.fold_ty(tcx, constant.ty);
        match &mut constant.kind {
            ConstKind::FnItem(def, substs) => {
                *substs = substituter.fold_substs(tcx, substs.clone());
                // A closure used as a `fn` pointer has its type's arguments.
                if substituter.ctxt.pkg().def(*def).kind == DefKind::Closure {
                    *substs = closure_body_substs(substs);
                }
            }
            // A const parameter's value is known here.
            ConstKind::Param(param) => {
                let value = substituter.fold_ty(tcx, *param);
                constant.kind = match (tcx.const_value(value), tcx.kind(constant.ty)) {
                    (Some(value), TyKind::Bool) => ConstKind::Bool(value != 0),
                    (Some(value), TyKind::Char) => ConstKind::Char(
                        u32::try_from(value)
                            .ok()
                            .and_then(char::from_u32)
                            .unwrap_or('\0'),
                    ),
                    // A negative argument is stored two's complement in 64 bits.
                    (Some(value), TyKind::Int(_)) => {
                        ConstKind::Int(i128::from(value as i64) as u128)
                    }
                    (Some(value), _) => ConstKind::Int(u128::from(value)),
                    (None, _) => ConstKind::Param(value),
                };
            }
            ConstKind::AssocConst(def, substs) => {
                *substs = substituter.fold_substs(tcx, substs.clone());
                if let Some(kind) = assoc_const(substituter.ctxt, *def, substs) {
                    constant.kind = kind;
                }
            }
            _ => {}
        }
    }
}

fn subst_rvalue(tcx: &TyCtxt<'_>, substituter: &mut Substituter<'_, '_>, rvalue: &mut Rvalue) {
    match rvalue {
        Rvalue::Use(operand) | Rvalue::UnOp(_, operand) => {
            subst_operand(tcx, substituter, operand);
        }
        Rvalue::Repeat(operand, count) => {
            subst_operand(tcx, substituter, operand);
            *count = substituter.fold_ty(tcx, *count);
        }
        Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
            subst_operand(tcx, substituter, left);
            subst_operand(tcx, substituter, right);
        }
        Rvalue::Cast(_, operand, ty) => {
            subst_operand(tcx, substituter, operand);
            *ty = substituter.fold_ty(tcx, *ty);
        }
        Rvalue::Aggregate(kind, operands) => {
            for operand in operands {
                subst_operand(tcx, substituter, operand);
            }
            match kind {
                AggKind::Adt(_, _, substs) | AggKind::Closure(_, substs) => {
                    *substs = substituter.fold_substs(tcx, substs.clone());
                }
                AggKind::Tuple | AggKind::Array => {}
            }
        }
        Rvalue::Ref(..) | Rvalue::AddrOf(..) | Rvalue::Len(_) | Rvalue::Discriminant(_) => {}
    }
}

fn for_each_operand(rvalue: &mut Rvalue, f: &mut impl FnMut(&mut Operand)) {
    match rvalue {
        Rvalue::Use(operand)
        | Rvalue::Repeat(operand, _)
        | Rvalue::UnOp(_, operand)
        | Rvalue::Cast(_, operand, _) => f(operand),
        Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
            f(left);
            f(right);
        }
        Rvalue::Aggregate(_, operands) => {
            for operand in operands {
                f(operand);
            }
        }
        Rvalue::Ref(..) | Rvalue::AddrOf(..) | Rvalue::Len(_) | Rvalue::Discriminant(_) => {}
    }
}

/// The types `body` names: those of its locals, in their order, and once each those of its
/// constants, of what it builds and converts to, of the functions it calls with their arguments,
/// and of what it reads through a pointer. With their layouts they are all that its code depends
/// on beyond itself.
#[must_use]
pub fn body_types(ctxt: &GlobalCtxt<'_>, body: &Body) -> Vec<Ty> {
    struct Found {
        tys: Vec<Ty>,
        seen: FxHashSet<Ty>,
    }
    impl Found {
        /// The type of a method called on a `dyn` still has the trait's associated types.
        fn add(&mut self, ctxt: &GlobalCtxt<'_>, ty: Ty) {
            let ty = normalize(ctxt, ty);
            if self.seen.insert(ty) {
                self.tys.push(ty);
            }
        }

        /// What a field is read out of behind a pointer is in no local's type if the pointer
        /// is itself in a field.
        fn place(&mut self, ctxt: &GlobalCtxt<'_>, body: &Body, place: &Place) {
            let through = |pair: &[Proj]| pair[0] != Proj::Deref && pair[1] == Proj::Deref;
            for (at, _) in (place.proj.windows(2).enumerate()).filter(|(_, pair)| through(pair)) {
                let base = Place {
                    local: place.local,
                    proj: place.proj[..=at + 1].to_vec(),
                };
                self.add(ctxt, base.ty(body, ctxt));
            }
        }

        fn operand(&mut self, ctxt: &GlobalCtxt<'_>, body: &Body, operand: &Operand) {
            match operand {
                Operand::Copy(place) | Operand::Move(place) => self.place(ctxt, body, place),
                Operand::Const(constant) => {
                    self.add(ctxt, constant.ty);
                    if let ConstKind::FnItem(def, substs) = &constant.kind {
                        self.add(ctxt, ctxt.tcx().intern(TyKind::FnDef(*def, substs.clone())));
                    }
                }
            }
        }
    }
    let mut found = Found {
        tys: Vec::new(),
        seen: FxHashSet::default(),
    };
    // Each local's, also one another has: two associated types may swap what they are.
    for local in &body.locals {
        let ty = normalize(ctxt, local.ty);
        found.seen.insert(ty);
        found.tys.push(ty);
    }
    for promoted in &body.promoted {
        found.add(ctxt, promoted.ty);
    }
    for block in &body.blocks {
        for stmt in &block.stmts {
            let Stmt::Assign(dest, rvalue) = stmt else {
                continue;
            };
            found.place(ctxt, body, dest);
            match rvalue {
                Rvalue::Use(one) | Rvalue::UnOp(_, one) => found.operand(ctxt, body, one),
                Rvalue::Cast(_, one, ty) | Rvalue::Repeat(one, ty) => {
                    found.add(ctxt, *ty);
                    found.operand(ctxt, body, one);
                }
                Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
                    found.operand(ctxt, body, left);
                    found.operand(ctxt, body, right);
                }
                Rvalue::Aggregate(kind, operands) => {
                    match kind {
                        AggKind::Adt(def, _, substs) => {
                            found.add(ctxt, ctxt.tcx().intern(TyKind::Adt(*def, substs.clone())));
                        }
                        AggKind::Closure(def, substs) => {
                            found.add(
                                ctxt,
                                ctxt.tcx().intern(TyKind::Closure(*def, substs.clone())),
                            );
                        }
                        AggKind::Tuple | AggKind::Array => {}
                    }
                    for one in operands {
                        found.operand(ctxt, body, one);
                    }
                }
                Rvalue::Ref(_, place)
                | Rvalue::AddrOf(_, place)
                | Rvalue::Len(place)
                | Rvalue::Discriminant(place) => found.place(ctxt, body, place),
            }
        }
        match &block.term {
            Terminator::Call {
                func, args, dest, ..
            } => {
                found.operand(ctxt, body, func);
                for arg in args {
                    found.operand(ctxt, body, arg);
                }
                found.place(ctxt, body, dest);
            }
            Terminator::SwitchInt(operand, ..) => found.operand(ctxt, body, operand),
            Terminator::Drop { place, .. } => {
                found.place(ctxt, body, place);
                found.add(ctxt, place.ty(body, ctxt));
            }
            Terminator::Assert { cond, index, .. } => {
                found.operand(ctxt, body, cond);
                if let Some((at, len)) = index {
                    found.operand(ctxt, body, at);
                    found.operand(ctxt, body, len);
                }
            }
            Terminator::Goto(_) | Terminator::Return | Terminator::Unreachable => {}
        }
    }
    found.tys
}

/// Whether `ty` is one of the types codegen turns into a fat pointer.
pub fn is_fat_pointer(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    matches!(
        ctxt.tcx().kind(ty),
        TyKind::Str | TyKind::Slice(_) | TyKind::Dyn(..)
    )
}

/// Whether `ty` is a `Box`, `Arc` or `Rc`: a struct around one
/// pointer to its `T`, which an unsizing cast makes fat.
pub fn is_unsize_ptr(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    matches!(tcx.kind(ty), TyKind::Adt(id, _) if matches!(tcx.def_name(id).as_str(), "Box" | "Arc" | "Rc"))
}

/// Whether `ty` has a `dyn Fn*` vtable call slot of its own: a closure, a
/// `fn` item, a `fn` pointer, or a `Box` of one.
fn callable_box(tcx: &TyCtxt<'_>, ty: Ty, depth: u32) -> bool {
    if depth > 8 {
        return false;
    }
    match tcx.kind(ty) {
        TyKind::Closure(..) | TyKind::FnDef(..) | TyKind::FnPtr(..) => true,
        TyKind::Adt(_, substs) if is_box(tcx, ty) => substs
            .ty(0)
            .is_some_and(|inner| callable_box(tcx, inner, depth + 1)),
        _ => false,
    }
}

/// Whether `ty` is `std::boxed::Box<T>`.
fn is_box(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    matches!(tcx.kind(ty), TyKind::Adt(id, _) if tcx.def_name(id).as_str() == "Box")
}

/// The arguments a closure's body is instantiated at: its type's, less the
/// environment that comes first.
pub fn closure_body_substs(substs: &Substs) -> Substs {
    Substs::new(substs.tys().skip(1).map(GenericArg::Ty).collect())
}

/// The reference to its environment the body of closure `def` takes: an `Fn`
/// or `FnMut` body leaves it with the caller. `None` for one that takes it
/// whole, or has none.
#[must_use]
pub fn env_reference(ctxt: &GlobalCtxt<'_>, def: DefId, substs: &Substs) -> Option<Mutability> {
    if matches!(ctxt.tcx().kind(substs.ty(0)?), TyKind::Unit) {
        return None;
    }
    match ctxt.closure_info(def)?.0 {
        ClosureKind::Fn => Some(Mutability::Not),
        ClosureKind::FnMut => Some(Mutability::Mut),
        ClosureKind::FnOnce => None,
    }
}

/// The `Fn`-family trait of a `dyn Fn(A) -> R`, whose vtable's first method
/// slot calls the value.
pub fn fn_trait_of(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Option<DefId> {
    let TyKind::Dyn(bounds, ..) = ctxt.tcx().kind(ty) else {
        return None;
    };
    bounds
        .iter()
        .map(|bound| bound.trait_)
        .find(|&trait_| is_fn_trait(ctxt, trait_))
}

/// Whether `trait_` is `Fn`, `FnMut` or `FnOnce`.
pub fn is_fn_trait(ctxt: &GlobalCtxt<'_>, trait_: DefId) -> bool {
    matches!(
        ctxt.tcx().def_name(trait_).as_str(),
        "Fn" | "FnMut" | "FnOnce"
    )
}

/// `ty` with every occurrence of `from` replaced by `to`.
fn replace_ty(tcx: &TyCtxt<'_>, ty: Ty, from: Ty, to: Ty) -> Ty {
    struct Replace(Ty, Ty);
    impl Folder for Replace {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            if ty == self.0 {
                return self.1;
            }
            shiba_types::fold_ty(self, tcx, ty)
        }
    }
    Replace(from, to).fold_ty(tcx, ty)
}
