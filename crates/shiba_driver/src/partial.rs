//! Mono that re-collects only what a changed body reaches, from the
//! [`Graph`] the last build left.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::Mutability;
use shiba_codegen::UnitPlan;
use shiba_diag::ErrorSink;
use shiba_hir::{DefId, DefKind, Package, PkgId};
use shiba_mono::{Instance, Use};
use shiba_sir::Body;
use shiba_typeck::{in_std, GlobalCtxt};
use shiba_types::{FloatTy, GenericArg, IntTy, Region, Substs, TraitRef, Ty, TyKind, UintTy};

use crate::graph::{Arg, Code, Graph, Node, Shape, Source, TraitCode, GRAPH_FORMAT};
use crate::incremental::{self, Key, Keys};
use crate::{parallel_map, unit_name, Emit, Session};

/// Where one of a unit item's keys comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Src {
    Body(DefId),
    /// A closure a type names, and its [`closure_key`] when this
    /// build checked it (else its owner's check key stands in).
    Closure(DefId, Option<Key>),
    /// A closure's body, and what checking it decided
    /// ([`closure_body_key`]) when this build did.
    ClosureBody(DefId, Option<Key>),
    Item(DefId),
    Opaque(DefId),
    /// The names and layouts of the types in an instance's code ([`types_key`]); `None`: one is
    /// not known, and nothing made from it is used again.
    Types(Option<Key>),
}

/// An instance as a unit sees it.
pub(crate) struct Desc {
    pub symbol: String,
    pub unit: String,
    pub sources: Vec<Src>,
}

/// One item of a unit, and the instance emitted for it when there is one.
pub(crate) struct UnitItem {
    pub unit: String,
    pub symbol: String,
    pub keys: Vec<Key>,
    pub instance: Option<usize>,
}

/// The units of a build: what each emits, its key and its object's name.
pub(crate) struct Table {
    pub plans: Vec<UnitPlan>,
    pub cgus: BTreeMap<String, (Key, String)>,
    /// Each plan's key in the shared store, when it is on.
    pub shared: Vec<Option<Key>>,
}

/// `keys.shared` for a unit of `package`; the store's key.
pub(crate) fn shared_unit(
    shared: Option<Key>,
    package: &str,
    name: &str,
    program: bool,
    held: Vec<(String, Vec<Key>)>,
    interface: Key,
) -> Option<Key> {
    let mut global = incremental::KeyHash::new();
    global.update(shared?.0);
    incremental::field(&mut global, package.as_bytes());
    incremental::field(&mut global, name.as_bytes());
    let global = global.finish();
    Some(incremental::unit_key(global, interface, program, held))
}

/// `keys.shared` for a package's whole object: every instance's key,
/// in the order the collection made them, over the world.
pub(crate) fn shared_whole(
    shared: Option<Key>,
    package: &str,
    program: bool,
    world: [u8; 32],
    items: &[[u8; 32]],
) -> Option<Key> {
    let mut hasher = incremental::KeyHash::new();
    hasher.update(shared?.0);
    incremental::field(&mut hasher, package.as_bytes());
    incremental::field(&mut hasher, b"whole");
    hasher.update([u8::from(program)]);
    hasher.update(world);
    hasher.update((items.len() as u64).to_le_bytes());
    for key in items {
        hasher.update(key);
    }
    Some(hasher.finish())
}

/// A whole build's objects, as one blob for the shared store: a whole
/// module is one object, but an LLVM release program's plan makes several
/// partitions, so the count and each object's name are stored too.
pub(crate) fn encode_whole(objects: &[shiba_codegen::ObjectFile]) -> Vec<u8> {
    let mut out = (objects.len() as u64).to_le_bytes().to_vec();
    for object in objects {
        out.extend((object.name.len() as u64).to_le_bytes());
        out.extend(object.name.as_bytes());
        out.extend((object.bytes.len() as u64).to_le_bytes());
        out.extend(&object.bytes);
    }
    out
}

/// [`encode_whole`]'s inverse; `None` for a blob it did not write.
pub(crate) fn decode_whole(blob: &[u8]) -> Option<Vec<shiba_codegen::ObjectFile>> {
    fn take<'a>(blob: &'a [u8], at: &mut usize, len: usize) -> Option<&'a [u8]> {
        let end = at.checked_add(len)?;
        let slice = blob.get(*at..end)?;
        *at = end;
        Some(slice)
    }
    fn number(blob: &[u8], at: &mut usize) -> Option<usize> {
        usize::try_from(u64::from_le_bytes(take(blob, at, 8)?.try_into().ok()?)).ok()
    }
    let mut at = 0;
    let count = number(blob, &mut at)?;
    let mut objects = Vec::new();
    for _ in 0..count {
        let name_len = number(blob, &mut at)?;
        let name = String::from_utf8(take(blob, &mut at, name_len)?.to_vec()).ok()?;
        let bytes_len = number(blob, &mut at)?;
        let bytes = take(blob, &mut at, bytes_len)?.to_vec();
        objects.push(shiba_codegen::ObjectFile { name, bytes });
    }
    (at == blob.len()).then_some(objects)
}

/// Add to `out` what code that names `types` depends on beyond its own body: what it uses of
/// the closures they hold ([`closure_key`]; their captures are in the
/// symbol), the user structs, enums, traits and fns they name (layouts,
/// impls, signatures), and the bodies behind each `impl Trait`. A closure's
/// body is an instance of its own, which callers name by symbol and its own
/// key covers (LLVM copies it into a partition by that key), so an edit
/// inside it leaves the code that holds the closure alone. The types it takes
/// and returns count too: no argument names them, but the code that calls it
/// holds values of them.
fn type_sources(ctxt: &GlobalCtxt<'_>, types: Vec<Ty>, out: &mut Vec<Src>) {
    let tcx = ctxt.tcx();
    let mut seen: FxHashSet<Ty> = FxHashSet::default();
    let mut named: FxHashSet<DefId> = FxHashSet::default();
    let mut hidden: FxHashSet<DefId> = FxHashSet::default();
    let mut stack = types;
    stack.reverse();
    while let Some(ty) = stack.pop() {
        if !seen.insert(ty) {
            continue;
        }
        let mut opaque = None;
        // Std has no key of its own: all of it is in every key.
        let mut item = |def: DefId| {
            if named.insert(def) && !in_std(ctxt, def) {
                out.push(Src::Item(def));
            }
        };
        match tcx.kind_ref(ty) {
            TyKind::Closure(def, _) => {
                if named.insert(*def) {
                    out.push(Src::Closure(*def, closure_key(ctxt, *def)));
                    // Without them the key of its owner's body stands in, which holds all that
                    // body names.
                    if let Some((_, params, ret)) = ctxt.closure_info(*def) {
                        stack.extend(params);
                        stack.push(ret);
                    }
                }
            }
            TyKind::Adt(def, _) => item(*def),
            TyKind::FnDef(def, _) => {
                item(*def);
                opaque = ctxt.returns_opaque(*def).then_some(*def);
            }
            TyKind::Opaque(def, ..) => opaque = Some(*def),
            TyKind::Projection { trait_, .. } => item(*trait_),
            TyKind::Dyn(refs, ..) => {
                for reference in refs {
                    item(reference.trait_);
                }
            }
            _ => {}
        }
        if let Some(def) = opaque.filter(|&def| hidden.insert(def)) {
            out.push(Src::Opaque(def));
            stack.extend(ctxt.hidden_tys(def));
        }
        stack.extend(ty.walk(tcx));
    }
}

/// One key of the names and layouts of `types`. The definitions they name have keys, but what a
/// closure, an associated type or an `impl Trait` stands for may change to another type, also
/// one that has no definition. `None` if one has no layout to ask for: a key without it would say
/// that code is the same which need not be.
fn types_key(ctxt: &GlobalCtxt<'_>, types: &[Ty]) -> Option<Key> {
    struct Facts(Key);
    let tcx = ctxt.tcx();
    let mut keys = Vec::with_capacity(types.len());
    let mut seen: FxHashSet<Ty> = FxHashSet::default();
    // Those given count each time and in their order: two of them may swap what they are.
    let mut stack: Vec<(Ty, bool)> = types.iter().rev().map(|&ty| (ty, true)).collect();
    while let Some((ty, given)) = stack.pop() {
        let ty = shiba_mono::normalize(ctxt, ty);
        let new = seen.insert(ty);
        if !new && !given {
            continue;
        }
        if matches!(
            tcx.kind_ref(ty),
            TyKind::Projection { .. } | TyKind::Opaque(..) | TyKind::Param(..) | TyKind::Infer(_)
        ) {
            return None;
        }
        let facts = || {
            let mut text = shiba_mono::type_key(ctxt, ty);
            if !matches!(tcx.kind_ref(ty), TyKind::Const(_)) {
                text.push_str(&format!("{:?}", shiba_mono::layout_of(ctxt, ty)));
            }
            Facts(incremental::content_key(text.as_bytes()))
        };
        keys.push(ctxt.memo(ty, facts).0);
        if !new {
            continue;
        }
        if let TyKind::Dyn(refs, bindings, _) = tcx.kind_ref(ty) {
            // The self type of its traits is a parameter: no value has it.
            let args = refs.iter().flat_map(|reference| reference.substs.tys());
            stack.extend(args.map(|ty| (ty, false)));
            stack.extend(bindings.iter().map(|&(_, value)| (value, false)));
        } else {
            stack.extend(ty.walk(tcx).map(|ty| (ty, false)));
        }
    }
    Some(incremental::set_key(&keys, std::iter::empty()))
}

/// What code naming a closure's type uses of it beyond its symbol
/// (which spells its captures): its kind, by which its body keeps its environment or not, and
/// its signature. `None` when this build did not check it.
pub(crate) fn closure_key(ctxt: &GlobalCtxt<'_>, def: DefId) -> Option<Key> {
    let (kind, params, ret) = ctxt.closure_info(def)?;
    let mut text = format!("closure {kind:?}");
    for ty in params.iter().chain([&ret]) {
        text.push('\0');
        text.push_str(&shiba_mono::type_key(ctxt, *ty));
    }
    Some(incremental::content_key(text.as_bytes()))
}

/// The key a closure source stands for: its own, else its owner's check key.
fn closure_source(keys: &Keys, package: &Package, def: DefId, key: Option<Key>) -> Key {
    key.unwrap_or_else(|| owner_key(keys, package, def).check)
}

/// What a closure's body decides beyond its own text: its
/// [`closure_key`], its environment and what each closure there decides.
/// `None` when this build did not check it.
pub(crate) fn closure_body_key(ctxt: &GlobalCtxt<'_>, def: DefId) -> Option<Key> {
    let env = ctxt.closure_env(def)?;
    let mut parts = vec![closure_key(ctxt, def)?];
    parts.push(incremental::content_key(
        shiba_mono::type_key(ctxt, env).as_bytes(),
    ));
    let mut stack = vec![env];
    while let Some(ty) = stack.pop() {
        if let TyKind::Closure(held, _) = ctxt.tcx().kind(ty) {
            parts.push(closure_key(ctxt, held)?);
        }
        stack.extend(ty.walk(ctxt.tcx()));
    }
    Some(incremental::set_key(&parts, std::iter::empty()))
}

/// The key a closure body source stands for: its own text's with what
/// checking it decided, else its owner's object key.
fn body_source(keys: &Keys, package: &Package, def: DefId, key: Option<Key>) -> Key {
    let own = keys.bodies.get(&def).and_then(|body| body.own);
    match (own, key) {
        (Some(own), Some(key)) => incremental::set_key(&[own, key], std::iter::empty()),
        _ => owner_key(keys, package, def).object,
    }
}

/// The keys of the body `def` is written in.
///
/// A constructor has no body, and is its type's text.
fn owner_key(keys: &Keys, package: &Package, def: DefId) -> incremental::BodyKey {
    let owner = incremental::owner(package, def);
    keys.bodies.get(&owner).copied().unwrap_or_else(|| {
        let item = known_item(keys, package, owner);
        incremental::BodyKey {
            check: item,
            object: item,
            ..Default::default()
        }
    })
}

/// The symbol, unit and key sources of `instance`.
pub(crate) fn describe(
    ctxt: &GlobalCtxt<'_>,
    package: &Package,
    name: &str,
    instance: &Instance,
) -> Desc {
    let symbol = instance.symbol(ctxt, name);
    let mut sources = Vec::new();
    let unit = match instance {
        Instance::Fn { def, substs, body } => {
            let owner = incremental::owner(package, *def);
            if package.def(*def).kind == DefKind::Closure {
                sources.push(Src::ClosureBody(*def, closure_body_key(ctxt, *def)));
            } else {
                sources.push(Src::Body(owner));
            }
            let mut types = shiba_mono::body_types(ctxt, body);
            sources.push(Src::Types(types_key(ctxt, &types)));
            types.extend(substs.tys());
            // A `-> impl Trait` the body names is the type its function's
            // body returns.
            let mut opaques = ctxt.opaque_uses(*def);
            if owner != *def {
                opaques.extend(ctxt.opaque_uses(owner));
            }
            for opaque in opaques {
                sources.push(Src::Opaque(opaque));
                types.extend(ctxt.hidden_tys(opaque));
            }
            type_sources(ctxt, types, &mut sources);
            unit_name(ctxt, package, *def)
        }
        Instance::DropGlue(ty) => {
            let mut types = shiba_mono::field_types(ctxt, *ty);
            types.push(*ty);
            sources.push(Src::Types(types_key(ctxt, &types)));
            type_sources(ctxt, types, &mut sources);
            shiba_codegen::GLUE_UNIT.to_string()
        }
        Instance::Vtable(ty, reference) => {
            let types: Vec<Ty> = std::iter::once(*ty).chain(reference.substs.tys()).collect();
            sources.push(Src::Types(types_key(ctxt, &types)));
            type_sources(ctxt, types, &mut sources);
            sources.push(Src::Item(reference.trait_));
            shiba_codegen::GLUE_UNIT.to_string()
        }
    };
    Desc {
        symbol,
        unit,
        sources,
    }
}

/// The key each source has in this build.
pub(crate) fn source_keys(keys: &Keys, package: &Package, sources: &[Src]) -> Vec<Key> {
    let mut found = Vec::with_capacity(sources.len());
    for source in sources {
        match source {
            Src::Body(def) | Src::Opaque(def) => {
                found.push(owner_key(keys, package, *def).object);
            }
            Src::Closure(def, key) => found.push(closure_source(keys, package, *def, *key)),
            Src::ClosureBody(def, key) => found.push(body_source(keys, package, *def, *key)),
            Src::Item(def) => found.push(known_item(keys, package, *def)),
            Src::Types(key) => found.push(key.unwrap_or_else(incremental::fresh)),
        }
    }
    found
}

/// The deep key of the item `def`. One written in a body has none: the body's own check key
/// stands in, as what the item names may be beside it.
fn item_key(keys: &Keys, package: &Package, def: DefId) -> Option<Key> {
    let owner = incremental::owner(package, def);
    if owner == def {
        keys.deps.item(package.def(def).span)
    } else {
        keys.bodies.get(&owner).map(|key| key.check)
    }
}

/// [`item_key`], where one that is not known is as if it had changed. Std's items have none: the
/// structure holds them.
fn known_item(keys: &Keys, package: &Package, def: DefId) -> Key {
    item_key(keys, package, def).unwrap_or_else(|| {
        if keys.deps.std(package.def(def).span.file) {
            Key::default()
        } else {
            incremental::fresh()
        }
    })
}

/// An instance's key for the LLVM backend: its symbol and its sources' keys.
pub(crate) fn instance_key(symbol: &str, keys: &[Key]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(symbol.as_bytes());
    hasher.update([0]);
    for key in keys {
        hasher.update(key.0);
    }
    hasher.finalize().into()
}

/// The file in the LLVM cache holding what the last build found a
/// panic may unwind out of, per symbol with its digest.
pub(crate) const UNWIND_FILE: &str = "unwind";

/// The last LLVM build's unwind verdicts, from its cache `dir`.
pub(crate) fn stored_unwinds(dir: &std::path::Path) -> Option<shiba_mono::Unwinds> {
    shiba_mono::Unwinds::from_text(&fs::read_to_string(dir.join(UNWIND_FILE)).ok()?)
}

/// Keep `unwinds` for the next build; written whole and renamed, so
/// a concurrent build reads the old file or the new one.
pub(crate) fn save_unwinds(dir: &std::path::Path, unwinds: &shiba_mono::Unwinds) {
    let path = dir.join(UNWIND_FILE);
    let temp = dir.join(format!("{UNWIND_FILE}.{}", std::process::id()));
    if fs::create_dir_all(dir).is_ok() && fs::write(&temp, unwinds.to_text()).is_ok() {
        let _ = fs::rename(&temp, &path);
    }
}

/// An LLVM instance's key with what its code read of the unwind
/// analysis: its own verdict and its callees' ([`shiba_mono::Unwinds::digest`]).
/// A callee that starts to panic changes its callers' keys, so their
/// partitions are emitted again with `invoke`s.
pub(crate) fn unwind_key(key: [u8; 32], digest: u64) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(key);
    hasher.update(digest.to_le_bytes());
    hasher.finalize().into()
}

/// What every instance depends on besides its key: the interface and
/// the statics.
pub(crate) fn llvm_world(interface: Key, statics: &[(DefId, String, Vec<Key>)]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut world = Sha256::new();
    world.update(interface.0);
    for (_, symbol, held) in statics {
        world.update(symbol.as_bytes());
        world.update([0]);
        for key in held {
            world.update(key.0);
        }
    }
    world.finalize().into()
}

/// Every instance a partial collection reached, by symbol, with its
/// LLVM key; the world; the statics.
pub(crate) struct Sparse {
    pub items: Vec<(String, [u8; 32])>,
    pub world: [u8; 32],
    pub statics: Vec<DefId>,
    /// Nothing changed: the last build's objects, in link order.
    pub reuse: Option<Vec<std::path::PathBuf>>,
    /// The edit's instances whose keys hold a new unwind digest.
    pub digests: FxHashMap<String, u64>,
}

/// Each static with the symbol and keys of its unit item.
pub(crate) fn static_items(
    ctxt: &GlobalCtxt<'_>,
    package: &Package,
    keys: &Keys,
    name: &str,
    statics: Vec<DefId>,
) -> Vec<(DefId, String, Vec<Key>)> {
    statics
        .into_iter()
        .map(|def| {
            let symbol = shiba_mono::symbol(ctxt, name, def, &Substs::empty());
            // The item around a static in a body is the fn's interface,
            // which leaves the static's value out.
            let owner = incremental::owner(package, def);
            let source = if owner == def {
                Src::Item(def)
            } else {
                Src::Body(owner)
            };
            (
                def,
                format!("static {symbol}"),
                source_keys(keys, package, &[source]),
            )
        })
        .collect()
}

/// Group `items` into units, key each, and mark the ones whose object the
/// cache does not hold.
pub(crate) fn unit_table(
    keys: &Keys,
    program: bool,
    package: &str,
    old: Option<&BTreeMap<String, (Key, String)>>,
    cache: &Path,
    items: Vec<UnitItem>,
    statics: Vec<(DefId, String, Vec<Key>)>,
) -> Table {
    // The plan, its instances by symbol, and what its key hashes.
    type Unit = (UnitPlan, Vec<(String, usize)>, Vec<(String, Vec<Key>)>);
    fn unit(units: &mut BTreeMap<String, Unit>, name: String) -> &mut Unit {
        units.entry(name.clone()).or_insert_with(|| {
            let plan = UnitPlan {
                name,
                instances: Vec::new(),
                statics: Vec::new(),
                build: false,
            };
            (plan, Vec::new(), Vec::new())
        })
    }
    let mut units: BTreeMap<String, Unit> = BTreeMap::new();
    for item in items {
        let (_, own, held) = unit(&mut units, item.unit);
        if let Some(instance) = item.instance {
            own.push((item.symbol.clone(), instance));
        }
        held.push((item.symbol, item.keys));
    }
    for (def, symbol, item_keys) in statics {
        let (plan, _, held) = unit(&mut units, shiba_codegen::GLUE_UNIT.to_string());
        plan.statics.push(def);
        held.push((symbol, item_keys));
    }
    let mut plans = Vec::new();
    let mut cgus = BTreeMap::new();
    let mut shared = Vec::new();
    for (name, (mut plan, mut own, held)) in units {
        // By symbol, so a unit's object does not depend on the order mono
        // reached its instances in.
        own.sort();
        plan.instances = own.into_iter().map(|(_, instance)| instance).collect();
        shared.push(shared_unit(
            keys.shared,
            package,
            &name,
            program,
            held.clone(),
            keys.interface,
        ));
        let key = incremental::unit_key(keys.global, keys.interface, program, held);
        let object = format!("{}.o", String::from(key));
        let cached = old.and_then(|old| old.get(&name)) == Some(&(key, object.clone()))
            && fs::symlink_metadata(cache.join("cgu").join(&object))
                .is_ok_and(|meta| meta.is_file());
        plan.build = !cached;
        cgus.insert(name, (key, object));
        plans.push(plan);
    }
    Table {
        plans,
        cgus,
        shared,
    }
}

/// The definitions a graph names, each once.
struct Defs {
    list: Vec<(u32, u32, String)>,
    index: FxHashMap<DefId, u32>,
}

impl Defs {
    fn new() -> Defs {
        Defs {
            list: Vec::new(),
            index: FxHashMap::default(),
        }
    }

    /// The table of a loaded graph, whose entries `defs` name now.
    fn resume(list: Vec<(u32, u32, String)>, defs: &[Option<DefId>]) -> Defs {
        let index = (defs.iter().enumerate())
            .filter_map(|(at, def)| Some(((*def)?, at as u32)))
            .collect();
        Defs { list, index }
    }

    fn intern(&mut self, ctxt: &GlobalCtxt<'_>, def: DefId) -> u32 {
        if let Some(&at) = self.index.get(&def) {
            return at;
        }
        let at = self.list.len() as u32;
        self.list
            .push((def.pkg.0, def.index, shiba_mono::path(ctxt, def)));
        self.index.insert(def, at);
        at
    }
}

const INTS: [IntTy; 6] = [
    IntTy::I8,
    IntTy::I16,
    IntTy::I32,
    IntTy::I64,
    IntTy::I128,
    IntTy::Isize,
];
const UINTS: [UintTy; 6] = [
    UintTy::U8,
    UintTy::U16,
    UintTy::U32,
    UintTy::U64,
    UintTy::U128,
    UintTy::Usize,
];
const FLOATS: [FloatTy; 2] = [FloatTy::F32, FloatTy::F64];

/// `ty` as the graph stores it. `None` for a type that names a closure or
/// is not concrete: nothing a later build could find again.
fn encode(ctxt: &GlobalCtxt<'_>, defs: &mut Defs, ty: Ty) -> Option<Code> {
    let tcx = ctxt.tcx();
    Some(match tcx.kind(ty) {
        TyKind::Int(int) => Code::Int(INTS.iter().position(|&held| held == int)? as u8),
        TyKind::Uint(uint) => Code::Uint(UINTS.iter().position(|&held| held == uint)? as u8),
        TyKind::Float(float) => Code::Float(FLOATS.iter().position(|&held| held == float)? as u8),
        TyKind::Bool => Code::Bool,
        TyKind::Char => Code::Char,
        TyKind::Str => Code::Str,
        TyKind::Unit => Code::Unit,
        TyKind::Never => Code::Never,
        TyKind::Adt(def, substs) => {
            Code::Adt(named(ctxt, defs, def)?, encode_args(ctxt, defs, &substs)?)
        }
        TyKind::FnDef(def, substs) => {
            Code::FnDef(named(ctxt, defs, def)?, encode_args(ctxt, defs, &substs)?)
        }
        TyKind::Tuple(items) => Code::Tuple(
            items
                .iter()
                .map(|&item| encode(ctxt, defs, item))
                .collect::<Option<_>>()?,
        ),
        TyKind::Array(item, len) => {
            Code::Array(Box::new(encode(ctxt, defs, item)?), tcx.const_value(len)?)
        }
        TyKind::Const(value) => Code::Const(value),
        TyKind::Slice(item) => Code::Slice(Box::new(encode(ctxt, defs, item)?)),
        TyKind::Ref(region @ (Region::Erased | Region::Static), mutability, inner) => Code::Ref(
            region == Region::Static,
            mutability == Mutability::Mut,
            Box::new(encode(ctxt, defs, inner)?),
        ),
        TyKind::Ptr(mutability, inner) => Code::Ptr(
            mutability == Mutability::Mut,
            Box::new(encode(ctxt, defs, inner)?),
        ),
        TyKind::FnPtr(params, output) => Code::FnPtr(
            params
                .iter()
                .map(|&param| encode(ctxt, defs, param))
                .collect::<Option<_>>()?,
            Box::new(encode(ctxt, defs, output)?),
        ),
        // A `dyn` binding an associated type is not encoded: no reuse.
        TyKind::Dyn(refs, bindings, Region::Static) if bindings.is_empty() => Code::Dyn(
            refs.iter()
                .map(|reference| encode_trait(ctxt, defs, reference))
                .collect::<Option<_>>()?,
        ),
        TyKind::Ref(..)
        | TyKind::Dyn(..)
        | TyKind::Closure(..)
        | TyKind::Opaque(..)
        | TyKind::Projection { .. }
        | TyKind::Param(..)
        | TyKind::Infer(_)
        | TyKind::Error => return None,
    })
}

/// A definition the graph may name: one of this package that is no closure.
fn named(ctxt: &GlobalCtxt<'_>, defs: &mut Defs, def: DefId) -> Option<u32> {
    (def.pkg == ctxt.pkg().pkg && ctxt.pkg().def(def).kind != DefKind::Closure)
        .then(|| defs.intern(ctxt, def))
}

fn encode_args(ctxt: &GlobalCtxt<'_>, defs: &mut Defs, substs: &Substs) -> Option<Vec<Arg>> {
    substs
        .0
        .iter()
        .map(|arg| match arg {
            GenericArg::Ty(ty) => encode(ctxt, defs, *ty).map(Arg::Ty),
            GenericArg::Region(Region::Erased) => Some(Arg::Erased),
            GenericArg::Region(Region::Static) => Some(Arg::Static),
            GenericArg::Region(_) => None,
        })
        .collect()
}

fn encode_trait(ctxt: &GlobalCtxt<'_>, defs: &mut Defs, reference: &TraitRef) -> Option<TraitCode> {
    Some(TraitCode(
        named(ctxt, defs, reference.trait_)?,
        encode(ctxt, defs, reference.self_ty)?,
        encode_args(ctxt, defs, &reference.substs)?,
    ))
}

/// The type `code` stored, with `defs` what the graph's definitions are now.
fn decode(ctxt: &GlobalCtxt<'_>, defs: &[Option<DefId>], code: &Code) -> Option<Ty> {
    let tcx = ctxt.tcx();
    let def = |at: u32| defs.get(at as usize).copied().flatten();
    let mutability = |mutable: bool| {
        if mutable {
            Mutability::Mut
        } else {
            Mutability::Not
        }
    };
    let list = |codes: &[Code]| -> Option<Vec<Ty>> {
        codes.iter().map(|code| decode(ctxt, defs, code)).collect()
    };
    Some(
        tcx.intern(match code {
            Code::Int(at) => TyKind::Int(*INTS.get(*at as usize)?),
            Code::Uint(at) => TyKind::Uint(*UINTS.get(*at as usize)?),
            Code::Float(at) => TyKind::Float(*FLOATS.get(*at as usize)?),
            Code::Bool => TyKind::Bool,
            Code::Char => TyKind::Char,
            Code::Str => TyKind::Str,
            Code::Unit => TyKind::Unit,
            Code::Never => TyKind::Never,
            Code::Adt(at, args) => TyKind::Adt(def(*at)?, decode_args(ctxt, defs, args)?),
            Code::FnDef(at, args) => TyKind::FnDef(def(*at)?, decode_args(ctxt, defs, args)?),
            Code::Tuple(items) => TyKind::Tuple(list(items)?),
            Code::Array(item, len) => {
                TyKind::Array(decode(ctxt, defs, item)?, tcx.const_usize(*len))
            }
            Code::Const(value) => TyKind::Const(*value),
            Code::Slice(item) => TyKind::Slice(decode(ctxt, defs, item)?),
            Code::Ref(fixed, mutable, inner) => TyKind::Ref(
                if *fixed {
                    Region::Static
                } else {
                    Region::Erased
                },
                mutability(*mutable),
                decode(ctxt, defs, inner)?,
            ),
            Code::Ptr(mutable, inner) => {
                TyKind::Ptr(mutability(*mutable), decode(ctxt, defs, inner)?)
            }
            Code::FnPtr(params, output) => {
                TyKind::FnPtr(list(params)?, decode(ctxt, defs, output)?)
            }
            Code::Dyn(refs) => TyKind::Dyn(
                refs.iter()
                    .map(|reference| decode_trait(ctxt, defs, reference))
                    .collect::<Option<_>>()?,
                Vec::new(),
                Region::Static,
            ),
        }),
    )
}

fn decode_args(ctxt: &GlobalCtxt<'_>, defs: &[Option<DefId>], args: &[Arg]) -> Option<Substs> {
    let args: Option<Vec<GenericArg>> = args
        .iter()
        .map(|arg| match arg {
            Arg::Ty(code) => decode(ctxt, defs, code).map(GenericArg::Ty),
            Arg::Erased => Some(GenericArg::Region(Region::Erased)),
            Arg::Static => Some(GenericArg::Region(Region::Static)),
        })
        .collect();
    args.map(Substs::new)
}

fn decode_trait(
    ctxt: &GlobalCtxt<'_>,
    defs: &[Option<DefId>],
    code: &TraitCode,
) -> Option<TraitRef> {
    Some(TraitRef {
        trait_: defs.get(code.0 as usize).copied().flatten()?,
        self_ty: decode(ctxt, defs, &code.1)?,
        substs: decode_args(ctxt, defs, &code.2)?,
    })
}

/// The function instance `node` stored, if its arguments were written down
/// and still give its symbol: the check that the types are the same ones.
fn fn_of(
    ctxt: &GlobalCtxt<'_>,
    defs: &[Option<DefId>],
    name: &str,
    node: &Node,
) -> Option<(DefId, Substs)> {
    let def = defs[node.def? as usize]?;
    let substs = if node.plain {
        lifetimes(node.regions)
    } else {
        let Some(Shape::Fn(args)) = &node.shape else {
            return None;
        };
        decode_args(ctxt, defs, args)?
    };
    (shiba_mono::symbol(ctxt, name, def, &substs) == node.symbol).then_some((def, substs))
}

/// The drop glue or vtable `node` stored, under the same check.
fn glue_of(
    ctxt: &GlobalCtxt<'_>,
    defs: &[Option<DefId>],
    name: &str,
    node: &Node,
) -> Option<Instance> {
    let instance = match node.shape.as_ref()? {
        Shape::Glue(code) => Instance::DropGlue(decode(ctxt, defs, code)?),
        Shape::Vtable(code, reference) => Instance::Vtable(
            decode(ctxt, defs, code)?,
            decode_trait(ctxt, defs, reference)?,
        ),
        Shape::Fn(_) => return None,
    };
    (instance.symbol(ctxt, name) == node.symbol).then_some(instance)
}

/// The body a closure's vtable calls, when `instance` is one.
fn closure_body(ctxt: &GlobalCtxt<'_>, instance: &Instance) -> Option<(DefId, Substs)> {
    let Instance::Vtable(ty, _) = instance else {
        return None;
    };
    let TyKind::Closure(def, substs) = ctxt.tcx().kind(*ty) else {
        return None;
    };
    Some((def, shiba_mono::closure_body_substs(&substs)))
}

/// The node of `instance`, with no uses yet.
fn node_of(
    ctxt: &GlobalCtxt<'_>,
    package: &Package,
    keys: &Keys,
    defs: &mut Defs,
    instance: &Instance,
    desc: &Desc,
) -> Node {
    let mut node = Node {
        symbol: desc.symbol.clone(),
        unit: desc.unit.clone(),
        ..Node::default()
    };
    if let Instance::Fn { def, substs, .. } = instance {
        let closure = package.def(*def).kind == DefKind::Closure;
        let owner = incremental::owner(package, *def);
        let generic = substs.tys().next().is_some()
            || ctxt
                .generics_of(*def)
                .identity(ctxt.tcx())
                .tys()
                .next()
                .is_some();
        node.plain = !closure && !generic;
        node.regions = substs.0.len() as u32;
        if !closure && generic {
            node.shape = encode_args(ctxt, defs, substs).map(Shape::Fn);
        }
        node.def = (!closure).then(|| defs.intern(ctxt, *def));
        node.owner = Some(defs.intern(ctxt, owner));
        node.check = owner_key(keys, package, owner).check;
    }
    match instance {
        Instance::DropGlue(ty) => node.shape = encode(ctxt, defs, *ty).map(Shape::Glue),
        Instance::Vtable(ty, reference) => {
            node.shape = encode(ctxt, defs, *ty)
                .zip(encode_trait(ctxt, defs, reference))
                .map(|(ty, reference)| Shape::Vtable(ty, reference));
        }
        Instance::Fn { .. } => {}
    }
    node.sources = desc
        .sources
        .iter()
        .map(|source| match *source {
            Src::Body(def) => Source::Body(defs.intern(ctxt, def)),
            Src::Closure(def, key) => Source::Closure(
                defs.intern(ctxt, def),
                owner_key(keys, package, def).check,
                key,
            ),
            Src::ClosureBody(def, key) => Source::ClosureBody(
                defs.intern(ctxt, def),
                owner_key(keys, package, def).check,
                key,
            ),
            Src::Item(def) => Source::Item(defs.intern(ctxt, def)),
            Src::Opaque(def) => Source::Opaque(defs.intern(ctxt, def)),
            Src::Types(key) => Source::Types(key),
        })
        .collect();
    node.statics = shiba_codegen::statics(std::slice::from_ref(instance))
        .into_iter()
        .map(|def| defs.intern(ctxt, def))
        .collect();
    node.starts = starts(ctxt, package, instance);
    node
}

/// The C functions that start a program: std's own, and the C library's.
const STARTERS: [&str; 15] = [
    "shiba_rt_spawn",
    "shiba_rt_spawn_pty",
    "shiba_rt_run",
    "posix_spawn",
    "posix_spawnp",
    "system",
    "popen",
    "execl",
    "execle",
    "execlp",
    "execv",
    "execve",
    "execvp",
    "execvP",
    "execvpe",
];

/// Whether `instance`'s body names one of [`STARTERS`].
fn starts(ctxt: &GlobalCtxt<'_>, package: &Package, instance: &Instance) -> bool {
    (shiba_codegen::functions(std::slice::from_ref(instance)).into_iter()).any(|def| {
        package.def(def).kind == DefKind::ExternFn
            && shiba_typeck::raw_name(ctxt, def)
                .is_some_and(|name| STARTERS.contains(&name.as_str()))
    })
}

/// The graph of a whole collection: `ids` and `uses` are its record.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_graph(
    ctxt: &GlobalCtxt<'_>,
    package: &Package,
    keys: &Keys,
    program: bool,
    instances: &[Instance],
    descs: &[Desc],
    ids: &[Use],
    uses: &[Vec<Use>],
    main: Option<usize>,
    renamed: bool,
) -> Graph {
    let mut defs = Defs::new();
    let at: FxHashMap<&Use, u32> = ids
        .iter()
        .enumerate()
        .map(|(index, id)| (id, index as u32))
        .collect();
    let mut nodes = Vec::with_capacity(instances.len());
    for (index, (instance, desc)) in instances.iter().zip(descs).enumerate() {
        let mut node = node_of(ctxt, package, keys, &mut defs, instance, desc);
        // A use with no body (an `extern` function) has no node.
        node.uses = uses.get(index).map_or_else(Vec::new, |uses| {
            uses.iter()
                .filter_map(|item| at.get(item).copied())
                .collect()
        });
        nodes.push(node);
    }
    Graph {
        format: GRAPH_FORMAT,
        global: keys.global,
        interface: keys.interface,
        program,
        defs_held: package.len(),
        items: item_keys(package, keys, &defs.list, &nodes),
        defs: defs.list,
        nodes,
        main: main.map(|index| index as u32),
        renamed,
    }
}

/// The key each item that `nodes` name has in this build.
fn item_keys(
    package: &Package,
    keys: &Keys,
    defs: &[(u32, u32, String)],
    nodes: &[Node],
) -> Vec<(u32, Option<Key>)> {
    let named: BTreeSet<u32> = (nodes.iter().flat_map(|node| &node.sources))
        .filter_map(|source| match source {
            Source::Item(def) => Some(*def),
            _ => None,
        })
        .collect();
    (named.into_iter())
        .map(|at| {
            let (pkg, index, _) = &defs[at as usize];
            let def = DefId::new(PkgId(*pkg), *index);
            (at, item_key(keys, package, def))
        })
        .collect()
}

/// The node of each function with no type argument, by its `::` path.
pub(crate) fn plain_nodes(graph: &Graph) -> FxHashMap<&str, usize> {
    let mut named: FxHashMap<&str, usize> = FxHashMap::default();
    for (index, node) in graph.nodes.iter().enumerate() {
        if let (true, Some(def)) = (node.plain, node.def) {
            // Stored from the root module's own name down.
            let path = graph.defs.get(def as usize).map(|def| def.2.as_str());
            if let Some((_, below)) = path.and_then(|path| path.split_once("::")) {
                named.insert(below, index);
            }
        }
    }
    named
}

/// Per node, whether it is one of `found` or uses one, through any others.
pub(crate) fn users(graph: &Graph, found: impl Iterator<Item = usize>) -> Vec<bool> {
    let count = graph.nodes.len();
    let mut users: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (at, node) in graph.nodes.iter().enumerate() {
        for &to in &node.uses {
            if let Some(users) = users.get_mut(to as usize) {
                users.push(at);
            }
        }
    }
    let mut reached = vec![false; count];
    let mut next: Vec<usize> = found.collect();
    for &at in &next {
        reached[at] = true;
    }
    while let Some(at) = next.pop() {
        for &user in &users[at] {
            if !std::mem::replace(&mut reached[user], true) {
                next.push(user);
            }
        }
    }
    reached
}

/// Per root, whether it reaches code that starts a program; `None` for one the graph does
/// not name.
pub(crate) fn starters(graph: &Graph, roots: &[String]) -> Vec<Option<bool>> {
    let starting = (0..graph.nodes.len()).filter(|&at| graph.nodes[at].starts);
    let starts = users(graph, starting);
    let named = plain_nodes(graph);
    (roots.iter())
        .map(|root| named.get(root.as_str()).map(|&at| starts[at]))
        .collect()
}

/// Per root, a function named by its `::` path, one key of everything it
/// reaches in `graph`: each instance's symbol, its body's check key and the
/// keys of what its code names, under the build's global key, structure
/// and surface. `None` for a root the graph has no plain instance of. A
/// check key, not an object key: a line added above a body moves its panic
/// locations and is not a change here.
pub(crate) fn reach_keys(
    graph: &Graph,
    keys: &Keys,
    package: &Package,
    roots: &[String],
    threads: usize,
) -> Vec<Option<Key>> {
    let def_of = |at: u32| {
        let (pkg, index, _) = graph.defs.get(at as usize)?;
        let def = DefId::new(PkgId(*pkg), *index);
        package.contains(def).then_some(def)
    };
    let item =
        |at: u32| def_of(at).map_or_else(incremental::fresh, |def| known_item(keys, package, def));
    let check = |at: u32| {
        def_of(at).map_or_else(incremental::fresh, |def| {
            owner_key(keys, package, def).check
        })
    };
    let own = parallel_map(threads, &graph.nodes, |node| {
        let mut parts = vec![incremental::content_key(node.symbol.as_bytes()), node.check];
        for source in &node.sources {
            parts.push(match *source {
                Source::Body(def) | Source::Opaque(def) => check(def),
                Source::Closure(def, ..) | Source::ClosureBody(def, ..) => check(def),
                Source::Item(def) => item(def),
                Source::Types(key) => key.unwrap_or_else(incremental::fresh),
            });
        }
        parts.extend(node.statics.iter().map(|&def| item(def)));
        incremental::set_key(&parts, std::iter::empty())
    });
    let named = plain_nodes(graph);
    let head = [keys.global, keys.interface, keys.deps.surface];
    parallel_map(threads, roots, |root| {
        let start = *named.get(root.as_str())?;
        let mut seen = vec![false; graph.nodes.len()];
        let mut reached = vec![start];
        seen[start] = true;
        let mut next = 0;
        while let Some(&at) = reached.get(next) {
            next += 1;
            for &to in &graph.nodes[at].uses {
                let to = to as usize;
                if to < seen.len() && !seen[to] {
                    seen[to] = true;
                    reached.push(to);
                }
            }
        }
        Some(incremental::set_key(
            &head,
            reached.iter().map(|&at| &own[at]),
        ))
    })
}

/// A graph whose nodes this build can start from.
pub(crate) struct Plan {
    graph: Graph,
    /// What each entry of the graph's `defs` names now.
    defs: Vec<Option<DefId>>,
    /// The nodes whose body changed, or a type they name.
    stale: Vec<bool>,
    /// What to collect each of those nodes again from. One without a seed is a closure, which
    /// comes back with the function that holds it, or has one in its type, and comes back with
    /// what uses it.
    seeds: FxHashMap<usize, Seed>,
}

enum Seed {
    /// A function at its arguments.
    Fn(DefId, Substs),
    /// Drop glue or a vtable.
    Type(Box<Instance>),
}

/// What a partial collection decided: the units, the symbols they define,
/// the entry point and the graph the build leaves.
pub(crate) struct Planned {
    pub table: Table,
    pub defined: FxHashMap<String, usize>,
    pub main: Option<usize>,
    pub renamed: Option<String>,
    pub graph: Graph,
    /// What the LLVM backend emits a sparse list against.
    pub sparse: Option<Sparse>,
}

/// Which entries a second collection visits, so that each instance a unit
/// to build needs comes back with its type arguments.
struct Derive {
    /// The entries that use each entry.
    users: Vec<Vec<usize>>,
    /// The entries to visit again.
    open: Vec<bool>,
    /// The entries a seed is known to reach.
    rooted: Vec<bool>,
    seeds: Vec<(DefId, Substs)>,
}

impl Derive {
    /// Start from `at` itself, if its own name says how it is instantiated.
    fn root(&mut self, at: usize, seed_of: &dyn Fn(usize) -> Option<(DefId, Substs)>) -> bool {
        if self.rooted[at] {
            return true;
        }
        let Some(seed) = seed_of(at) else {
            return false;
        };
        self.seeds.push(seed);
        self.open[at] = true;
        self.rooted[at] = true;
        true
    }

    /// Reach `at` from a user that can be reached, the ones a name says
    /// first. An entry on the path being tried is no way to itself.
    fn reach(&mut self, at: usize, seed_of: &dyn Fn(usize) -> Option<(DefId, Substs)>) -> bool {
        if self.rooted[at] {
            return true;
        }
        if self.open[at] {
            return false;
        }
        self.open[at] = true;
        let users = self.users[at].clone();
        let found = users.iter().any(|&user| self.rooted[user])
            || users.iter().any(|&user| self.root(user, seed_of))
            || users.iter().any(|&user| self.reach(user, seed_of));
        self.rooted[at] = found;
        if !found {
            self.open[at] = false;
        }
        found
    }
}

/// The arguments of an instance that has `count` lifetimes and no types.
fn lifetimes(count: u32) -> Substs {
    Substs::new(
        (0..count)
            .map(|_| GenericArg::Region(Region::Static))
            .collect(),
    )
}

/// The index in [`Graph::defs`] of a definition the package has no more.
const GONE: u32 = u32::MAX;

/// Whether a graph may name a definition of this kind.
fn is_named(kind: DefKind) -> bool {
    !(kind.is_param()
        || matches!(
            kind,
            DefKind::Mod | DefKind::Impl | DefKind::Field | DefKind::AssocType | DefKind::TypeAlias
        ))
}

/// What each entry of `graph.defs` names now: an item that was added or removed moves the index
/// of every later one, so an entry is the one definition of its path, or none. `None` when an
/// index moved and two share a path, as the methods of impls for `a::E` and `b::E` do: nothing
/// says which one it was.
fn find_defs(
    ctxt: &GlobalCtxt<'_>,
    package: &Package,
    pkg: PkgId,
    graph: &Graph,
    threads: usize,
) -> Option<Vec<Option<DefId>>> {
    let still = parallel_map(threads, &graph.defs, |(owner, index, path)| {
        let def = DefId::new(PkgId(*owner), *index);
        (def.pkg == pkg && package.contains(def) && shiba_mono::path(ctxt, def) == *path)
            .then_some(def)
    });
    let moved = |(at, def): (usize, &Option<DefId>)| def.is_none() && graph.defs[at].1 != GONE;
    if graph.defs_held == package.len() && !still.iter().enumerate().any(moved) {
        return Some(still);
    }
    // `std` comes first and is the same, so a user's edit moves nothing in it.
    let in_std = |def: DefId| shiba_typeck::in_std(ctxt, def);
    let kept = |def: &Option<DefId>| def.filter(|&def| in_std(def));
    let named: Vec<DefId> = (package.iter_defs())
        .filter(|(def, data)| is_named(data.kind) && !in_std(*def))
        .map(|(def, _)| def)
        .collect();
    let paths = parallel_map(threads, &named, |def| shiba_mono::path(ctxt, *def));
    let mut by_path: FxHashMap<&str, Option<DefId>> = FxHashMap::default();
    for (path, def) in paths.iter().zip(&named) {
        (by_path.entry(path))
            .and_modify(|held| *held = None)
            .or_insert(Some(*def));
    }
    (graph.defs.iter().zip(&still))
        .map(|((_, _, path), still)| match kept(still) {
            Some(def) => Some(Some(def)),
            None => match by_path.get(path.as_str()) {
                Some(None) => None,
                Some(&found) => Some(found),
                None => Some(None),
            },
        })
        .collect()
}

/// Whether `node` names a definition the package has no more.
fn is_lost(ctxt: &GlobalCtxt<'_>, defs: &[Option<DefId>], node: &Node) -> bool {
    let is_gone = |def: u32| defs[def as usize].is_none();
    let sources = (node.sources.iter()).filter_map(|source| match *source {
        Source::Body(def)
        | Source::Closure(def, ..)
        | Source::ClosureBody(def, ..)
        | Source::Item(def)
        | Source::Opaque(def) => Some(def),
        Source::Types(_) => None,
    });
    let own = node.def.into_iter().chain(node.owner);
    own.chain(sources)
        .chain(node.statics.iter().copied())
        .any(is_gone)
        || match &node.shape {
            Some(Shape::Fn(args)) => decode_args(ctxt, defs, args).is_none(),
            Some(Shape::Glue(code)) => decode(ctxt, defs, code).is_none(),
            Some(Shape::Vtable(code, reference)) => {
                decode(ctxt, defs, code).is_none() || decode_trait(ctxt, defs, reference).is_none()
            }
            None => false,
        }
}

/// Say why nothing of the last build's graph is used.
fn whole(why: &str) -> Option<Plan> {
    if crate::timing_on() {
        eprintln!("  mono: the whole collection, {why}");
    }
    None
}

impl Session {
    /// The last build's graph, when this build may start from it: same options, modules and
    /// `std`, no definition that may be one of two, and no large part changed. What a changed
    /// or lost definition was used by is collected again. `None` means the whole collection.
    pub(crate) fn plan_partial(
        &mut self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        name: &str,
        program: bool,
    ) -> Option<Plan> {
        let ahead = self.graph_ahead.take();
        let builds = matches!(
            self.options.emit,
            Emit::Object | Emit::Exe | Emit::Cdylib | Emit::Staticlib | Emit::Python | Emit::Rust
        );
        if !builds
            || !self.partial_mono()
            || self.index.is_some()
            || std::env::var_os("SHIBA_MONO_FULL").is_some()
        {
            return None;
        }
        // By default LLVM resumes only from what a split build left.
        if self.llvm_partial.is_none()
            && self.sparse_llvm()
            && !shiba_codegen_llvm::resumable(&self.llvm_options(name, program, false))
        {
            return None;
        }
        let keys = self.keys.as_ref()?;
        self.manifest.as_ref()?;
        let cache = incremental::Manifest::dir(&self.options.out_dir);
        let mut graph = match ahead {
            Some(ahead) => ahead.join().ok().flatten(),
            None => Graph::load(&cache),
        }?;
        crate::mark("graph load");
        if graph.global != keys.global {
            return whole("a file of `std`, an option or the compiler is another");
        }
        if graph.interface != keys.interface {
            return whole("an inline module, an `import`, an impl or `std` changed");
        }
        if graph.program != program {
            return whole("a library became a program, or the other way");
        }
        let pkg = package.iter_defs().next()?.0.pkg;
        let Some(defs) = find_defs(ctxt, package, pkg, &graph, self.threads) else {
            return whole("a definition moved, and another has its name");
        };
        for (held, def) in graph.defs.iter_mut().zip(&defs) {
            held.1 = def.map_or(GONE, |def| def.index);
        }
        crate::mark("graph defs named");
        // A function that became exported is in no unit yet. A static is no node of the graph, so
        // a library that exports one is always collected whole.
        let held: FxHashSet<DefId> = (graph.nodes.iter())
            .filter_map(|node| defs[node.def? as usize])
            .collect();
        if self.roots(ctxt).iter().any(|root| !held.contains(root)) {
            return whole("a new entry point");
        }
        let changed: FxHashSet<u32> = graph
            .nodes
            .iter()
            .filter_map(|node| {
                let owner = node.owner?;
                let now = defs[owner as usize].map(|def| owner_key(keys, package, def).check);
                (now != Some(node.check)).then_some(owner)
            })
            .collect();
        // A body behind a `-> impl Trait` decides types its users hold.
        let opaque = graph.nodes.iter().any(|node| {
            node.sources
                .iter()
                .any(|source| matches!(source, Source::Opaque(def) if changed.contains(def)))
        });
        if opaque {
            return whole("a body behind `-> impl Trait` changed");
        }
        // What an instance uses comes from the types it names too: their fields, and whether they
        // have a `Drop`. A std body at a user's type never changes itself, and glue has no body.
        let retyped: FxHashSet<u32> = (graph.items.iter())
            .filter(|(at, key)| {
                defs[*at as usize].map(|def| known_item(keys, package, def))
                    != Some(key.unwrap_or_default())
            })
            .map(|(at, _)| *at)
            .collect();
        // What a closure takes or returns is not in its name.
        let resigned = |def: Option<DefId>, check: Key, key: Option<Key>| {
            def.is_none_or(|def| {
                owner_key(keys, package, def).check != check
                    && (key.is_none() || closure_key(ctxt, def) != key)
            })
        };
        let names_retyped = |node: &Node| {
            node.sources.iter().any(|source| match *source {
                Source::Item(at) => retyped.contains(&at),
                Source::Closure(at, check, key) => resigned(defs[at as usize], check, key),
                Source::Types(key) => key.is_none(),
                _ => false,
            })
        };
        let edited = |node: &Node| node.owner.is_some_and(|owner| changed.contains(&owner));
        let lost: Vec<bool> = if defs.contains(&None) {
            parallel_map(self.threads, &graph.nodes, |node| {
                is_lost(ctxt, &defs, node)
            })
        } else {
            vec![false; graph.nodes.len()]
        };
        let mut stale: Vec<bool> = parallel_map(self.threads, &graph.nodes, |node| {
            edited(node) || names_retyped(node)
        });
        for (stale, lost) in stale.iter_mut().zip(&lost) {
            *stale |= lost;
        }
        // A closure comes back only with the function that holds it.
        let holders: FxHashSet<u32> = (graph.nodes.iter().zip(&stale))
            .filter(|(node, stale)| **stale && node.def.is_none())
            .filter_map(|(node, _)| node.owner)
            .collect();
        for (node, stale) in graph.nodes.iter().zip(&mut stale) {
            *stale |= node.def.is_some_and(|def| holders.contains(&def));
        }
        let mut seeds = FxHashMap::default();
        let mut users: Option<Vec<Vec<usize>>> = None;
        let mut queue: Vec<usize> = (0..graph.nodes.len()).filter(|&at| stale[at]).collect();
        let mut next = 0;
        while let Some(&index) = queue.get(next) {
            next += 1;
            // Past this the whole collection is no slower.
            if queue.len() > graph.nodes.len() / 2 {
                return whole("most of it changed");
            }
            let node = &graph.nodes[index];
            if !lost[index] && edited(node) && node.def.is_none() {
                // A closure comes back with the function that holds it, each instance of which
                // was edited too.
                continue;
            }
            // Its users hold the type its body decides.
            if edited(node)
                && (node.def.and_then(|def| defs[def as usize]))
                    .is_some_and(|def| ctxt.returns_opaque(def))
            {
                return whole("a function that returns `impl Trait` changed");
            }
            // A generic instance comes back from the arguments the graph
            // wrote down, when it could write them.
            if let Some((def, substs)) = fn_of(ctxt, &defs, name, node) {
                seeds.insert(index, Seed::Fn(def, substs));
            } else if let Some(instance) = glue_of(ctxt, &defs, name, node) {
                seeds.insert(index, Seed::Type(Box::new(instance)));
            } else {
                // Its name does not say what it is of, as with a closure in its arguments: it
                // comes back with what uses it.
                let users = users.get_or_insert_with(|| {
                    let mut users = vec![Vec::new(); graph.nodes.len()];
                    for (at, node) in graph.nodes.iter().enumerate() {
                        for &used in &node.uses {
                            users[used as usize].push(at);
                        }
                    }
                    users
                });
                for &user in &users[index] {
                    if !std::mem::replace(&mut stale[user], true) {
                        queue.push(user);
                    }
                }
            }
        }
        Some(Plan {
            graph,
            defs,
            stale,
            seeds,
        })
    }

    /// Collect from `plan`'s changed bodies only, and plan the units from
    /// the graph. `None` when the graph cannot answer: a unit to build holds
    /// an instance only its callers can name, or the glue changed.
    pub(crate) fn collect_partially(
        &mut self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        bodies: &FxHashMap<DefId, Body>,
        plan: Plan,
        name: &str,
        program: bool,
    ) -> Option<(Vec<Instance>, Planned)> {
        let keys = self.keys.take()?;
        let stats = self.stats;
        let provided = self.provided.clone();
        let found = self.partial_inner(ctxt, package, bodies, plan, name, program, &keys);
        self.keys = Some(keys);
        match found {
            Ok(found) => Some(found),
            Err(why) => {
                if crate::timing_on() {
                    eprintln!("  mono: the whole collection, {why}");
                }
                // The whole collection asks for these bodies again, and
                // reports and counts them then.
                self.stats = stats;
                self.provided = provided;
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn partial_inner(
        &mut self,
        ctxt: &GlobalCtxt<'_>,
        package: &Package,
        bodies: &FxHashMap<DefId, Body>,
        plan: Plan,
        name: &str,
        program: bool,
        keys: &Keys,
    ) -> Result<(Vec<Instance>, Planned), String> {
        let Plan {
            graph,
            defs,
            stale,
            mut seeds,
        } = plan;
        let old = graph.nodes.len();
        // Entries: the graph's nodes, then the instances collected now.
        let mut entry: FxHashMap<String, usize> = graph
            .nodes
            .iter()
            .enumerate()
            .filter(|(index, _)| !stale[*index])
            .map(|(index, node)| (node.symbol.clone(), index))
            .collect();
        let roots: FxHashSet<String> = (self.roots(ctxt).into_iter())
            .map(|def| {
                let identity = ctxt.generics_of(def).identity(ctxt.tcx());
                shiba_mono::symbol(ctxt, name, def, &identity)
            })
            .collect();
        let mut queue: Vec<usize> = (0..old)
            .filter(|&at| roots.contains(&graph.nodes[at].symbol))
            .collect();
        let mut instances: Vec<Instance> = Vec::new();
        let mut descs: Vec<Desc> = Vec::new();
        let mut named: Vec<Vec<Use>> = Vec::new();
        let mut sink = ErrorSink::new();
        // What the roots still reach, and what each of those uses.
        let mut reached = vec![false; old];
        let mut uses: Vec<Vec<usize>> = vec![Vec::new(); old];
        // Collected again only once something that still holds uses it: what an edit dropped may
        // no longer have a meaning, as an instance at a type that lost an impl.
        let mut waiting: Vec<usize> = Vec::new();
        loop {
            while let Some(at) = queue.pop() {
                if at < old && stale[at] {
                    match entry.get(&graph.nodes[at].symbol) {
                        Some(&again) => queue.push(again),
                        None => waiting.push(at),
                    }
                    continue;
                }
                if std::mem::replace(&mut reached[at], true) {
                    continue;
                }
                if at < old {
                    queue.extend(graph.nodes[at].uses.iter().map(|&used| used as usize));
                } else {
                    queue.extend(
                        (named[at - old].iter())
                            .filter_map(|item| entry.get(&item.symbol(ctxt, name)).copied()),
                    );
                }
            }
            if waiting.is_empty() {
                break;
            }
            let (mut functions, mut types) = (Vec::new(), Vec::new());
            for at in &waiting {
                match seeds.remove(at) {
                    Some(Seed::Fn(def, substs)) => functions.push((def, substs)),
                    Some(Seed::Type(instance)) => types.push(*instance),
                    None => {}
                }
            }
            if functions.is_empty() && types.is_empty() {
                let symbol = &graph.nodes[waiting[0]].symbol;
                return Err(format!("`{symbol}` did not come back"));
            }
            let (found, mut late) = {
                let known = |item: &Use| entry.contains_key(&item.symbol(ctxt, name));
                self.collect_from(ctxt, bodies.into(), &functions, &types, Some(&known), true)
            };
            if found.cut {
                return Err("a body nothing runs was cut".to_string());
            }
            if late.has_errors() {
                return Err("a changed body has an error".to_string());
            }
            sink.extend(late.take());
            for instance in &found.instances {
                let desc = describe(ctxt, package, name, instance);
                entry.insert(desc.symbol.clone(), old + descs.len());
                descs.push(desc);
            }
            instances.extend(found.instances);
            named.extend(found.uses);
            reached.resize(old + descs.len(), false);
            queue.append(&mut waiting);
        }
        let symbol_of = |at: usize| -> &str {
            if at < old {
                &graph.nodes[at].symbol
            } else {
                &descs[at - old].symbol
            }
        };
        uses.resize(old + descs.len(), Vec::new());
        for at in (0..reached.len()).filter(|&at| reached[at]) {
            uses[at] = if at < old {
                (graph.nodes[at].uses.iter())
                    .filter_map(|&used| {
                        let used = used as usize;
                        if stale[used] {
                            entry.get(&graph.nodes[used].symbol).copied()
                        } else {
                            Some(used)
                        }
                    })
                    .collect()
            } else {
                (named[at - old].iter())
                    .filter_map(|item| entry.get(&item.symbol(ctxt, name)).copied())
                    .collect()
            };
        }
        let order: Vec<usize> = (0..reached.len()).filter(|&at| reached[at]).collect();
        // The units, keyed as the whole collection keys them.
        let mut items = Vec::with_capacity(order.len());
        // The LLVM backend emits only what an edit's partitions need.
        let sparse = self.sparse_llvm();
        // The keys hold the last build's unwind digests.
        let unwinds = if sparse {
            stored_unwinds(&incremental::Manifest::dir(&self.options.out_dir).join("llvm"))
        } else {
            None
        };
        // The edit's own instances, analysed now; a changed digest
        // with the same verdicts changes only their keys.
        let fresh = unwinds.as_ref().map(|known| {
            let symbols: Vec<String> = descs.iter().map(|desc| desc.symbol.clone()).collect();
            shiba_mono::may_unwind(
                ctxt,
                name,
                &instances,
                &symbols,
                self.overflow_checks(),
                Some(known),
            )
        });
        let digests: FxHashMap<String, u64> = match (&unwinds, &fresh) {
            (Some(known), Some(fresh)) => descs
                .iter()
                .map(|desc| (desc.symbol.clone(), fresh.digest(&desc.symbol)))
                .filter(|(symbol, digest)| known.digest(symbol) != *digest)
                .collect(),
            _ => FxHashMap::default(),
        };
        let digest = |symbol: &str| {
            digests
                .get(symbol)
                .copied()
                .unwrap_or_else(|| unwinds.as_ref().map_or(0, |known| known.digest(symbol)))
        };
        let mut llvm_items = Vec::new();
        let mut members: FxHashMap<&str, Vec<usize>> = FxHashMap::default();
        let mut statics: BTreeSet<DefId> = BTreeSet::new();
        // The sources a kept node is stored with again.
        let mut rekeyed: FxHashMap<usize, Vec<Source>> = FxHashMap::default();
        for &at in &order {
            let (unit, item_keys) = if at < old {
                let node = &graph.nodes[at];
                // A closure source whose owner changed is keyed again.
                let mut stored = node.sources.clone();
                let mut fresh = false;
                let named = |def: u32| defs[def as usize].ok_or("a definition is gone");
                let sources = (node.sources.iter())
                    .zip(&mut stored)
                    .map(|(source, again)| match *source {
                        Source::Body(def) => Ok(Src::Body(named(def)?)),
                        Source::Closure(index, check, key) => {
                            let def = named(index)?;
                            let now = owner_key(keys, package, def).check;
                            if now == check {
                                return Ok(Src::Closure(def, key));
                            }
                            let key = closure_key(ctxt, def);
                            (fresh, *again) = (true, Source::Closure(index, now, key));
                            Ok(Src::Closure(def, key))
                        }
                        Source::ClosureBody(index, check, key) => {
                            let def = named(index)?;
                            let now = owner_key(keys, package, def).check;
                            if now == check {
                                return Ok(Src::ClosureBody(def, key));
                            }
                            let key = closure_body_key(ctxt, def);
                            (fresh, *again) = (true, Source::ClosureBody(index, now, key));
                            Ok(Src::ClosureBody(def, key))
                        }
                        Source::Item(def) => Ok(Src::Item(named(def)?)),
                        Source::Opaque(def) => Ok(Src::Opaque(named(def)?)),
                        Source::Types(key) => Ok(Src::Types(key)),
                    })
                    .collect::<Result<Vec<Src>, &str>>()?;
                if fresh {
                    rekeyed.insert(at, stored);
                }
                for &def in &node.statics {
                    statics.insert(named(def)?);
                }
                (node.unit.as_str(), source_keys(keys, package, &sources))
            } else {
                let desc = &descs[at - old];
                let instance = &instances[at - old];
                statics.extend(shiba_codegen::statics(std::slice::from_ref(instance)));
                (
                    desc.unit.as_str(),
                    source_keys(keys, package, &desc.sources),
                )
            };
            members.entry(unit).or_default().push(at);
            if sparse {
                llvm_items.push((
                    symbol_of(at).to_string(),
                    unwind_key(
                        instance_key(symbol_of(at), &item_keys),
                        digest(symbol_of(at)),
                    ),
                ));
            }
            items.push(UnitItem {
                unit: unit.to_string(),
                symbol: symbol_of(at).to_string(),
                keys: item_keys,
                instance: None,
            });
        }
        let statics: Vec<DefId> = statics.into_iter().collect();
        let cache = incremental::Manifest::dir(&self.options.out_dir);
        let held = static_items(ctxt, package, keys, name, statics.clone());
        let world = llvm_world(keys.interface, &held);
        let mut table = unit_table(
            keys,
            program,
            name,
            self.manifest.as_ref().map(|last| &last.cgus),
            &cache,
            items,
            held,
        );
        // With no object to reuse, codegen collects whole; no unit
        // needs its instances here.
        if !self.reuse_objects() {
            for plan in &mut table.plans {
                plan.build = false;
            }
        }
        // A unit to build needs each of its instances. One the graph holds
        // is collected again: a plain function from its own name, any other
        // from the nearest functions that use it and can be named.
        let total = reached.len();
        let seed_of = |at: usize| -> Option<(DefId, Substs)> {
            if at >= old {
                return match &instances[at - old] {
                    Instance::Fn { def, substs, .. } => Some((*def, substs.clone())),
                    _ => None,
                };
            }
            fn_of(ctxt, &defs, name, &graph.nodes[at])
        };
        let mut wanted = vec![false; total];
        let mut derived = Derive {
            users: Vec::new(),
            open: vec![false; total],
            rooted: vec![false; total],
            seeds: Vec::new(),
        };
        let mut unnamed: Vec<usize> = Vec::new();
        // The glue unit's instances are types, read back from the graph.
        let mut glue: Vec<(usize, Instance)> = Vec::new();
        let mut taken: FxHashSet<usize> = FxHashSet::default();
        let mut targets: Vec<usize> = table
            .plans
            .iter()
            .filter(|unit| unit.build)
            .flat_map(|unit| members.get(unit.name.as_str()).into_iter().flatten())
            .copied()
            .collect();
        let sparse = if sparse {
            // The instances the partitions an edit rebuilds need.
            let mut llvm = self.llvm_options(name, program, false);
            llvm.cache = self.partition_cache_of(keys);
            let present: Vec<[u8; 32]> = descs
                .iter()
                .map(|desc| {
                    let key =
                        instance_key(&desc.symbol, &source_keys(keys, package, &desc.sources));
                    unwind_key(key, digest(&desc.symbol))
                })
                .collect();
            if let Some(cache) = &mut llvm.cache {
                cache.instances = Some((present, world));
                cache.sparse = Some(llvm_items);
            }
            // The heads it compares carry the verdicts.
            if let (Some(mut known), Some(fresh)) = (unwinds, fresh) {
                known.merge(fresh);
                llvm.unwinds = Some(std::sync::Arc::new(known));
            }
            // Without it, codegen collects whole and this plan's graph is kept.
            let needed = shiba_codegen_llvm::needed(ctxt, &instances, &llvm);
            crate::mark("llvm needed");
            if needed.is_none() && crate::timing_on() {
                eprintln!("  mono: the LLVM backend needs every instance");
            }
            let dir = llvm.cache.as_ref().map(|cache| cache.dir.clone());
            needed.map(|needed| {
                for symbol in &needed.symbols {
                    targets.extend(entry.get(symbol).copied());
                }
                if needed.entry {
                    targets.extend(graph.main.map(|main| main as usize));
                }
                let items = llvm
                    .cache
                    .and_then(|cache| cache.sparse)
                    .unwrap_or_default();
                let reuse = needed
                    .reuse
                    .zip(dir)
                    .map(|(files, dir)| files.iter().map(|file| dir.join(file)).collect());
                Sparse {
                    items,
                    world,
                    statics: statics.clone(),
                    reuse,
                    digests,
                }
            })
        } else {
            None
        };
        for at in targets {
            if at >= old || !reached[at] {
                continue;
            }
            if graph.nodes[at].unit == shiba_codegen::GLUE_UNIT {
                if wanted[at] || !taken.insert(at) {
                    continue;
                }
                // One that names a closure comes back, as a function
                // does, from what uses it.
                if let Some(instance) = glue_of(ctxt, &defs, name, &graph.nodes[at]) {
                    glue.push((at, instance));
                } else {
                    wanted[at] = true;
                    unnamed.push(at);
                }
                continue;
            }
            if !std::mem::replace(&mut wanted[at], true) && !derived.root(at, &seed_of) {
                unnamed.push(at);
            }
        }
        if !unnamed.is_empty() {
            derived.users = vec![Vec::new(); total];
            for &at in &order {
                for &used in &uses[at] {
                    derived.users[used].push(at);
                }
            }
            for at in unnamed {
                if !derived.reach(at, &seed_of) {
                    return Err(format!(
                        "nothing that names `{}` can be named",
                        symbol_of(at)
                    ));
                }
            }
            // Past this the whole collection is no slower; for a sparse
            // list, past half, where codegen too would take every one.
            let share = if sparse.is_some() { 2 } else { 4 };
            if derived.seeds.len() > order.len() / share {
                return Err(format!(
                    "{} functions to collect again",
                    derived.seeds.len()
                ));
            }
        }
        let Derive {
            open, seeds: again, ..
        } = derived;
        let mut index: FxHashMap<String, usize> = descs
            .iter()
            .enumerate()
            .map(|(at, desc)| (desc.symbol.clone(), at))
            .collect();
        for (at, instance) in glue {
            index.insert(graph.nodes[at].symbol.clone(), instances.len());
            instances.push(instance);
        }
        if !again.is_empty() {
            let second = {
                let known = |item: &Use| {
                    entry
                        .get(&item.symbol(ctxt, name))
                        .is_some_and(|&at| !open[at])
                };
                self.collect_from(ctxt, bodies.into(), &again, &[], Some(&known), true)
            };
            let (second, mut late) = second;
            if second.cut {
                return Err("a body nothing runs was cut".to_string());
            }
            if late.has_errors() {
                return Err("a body collected again has an error".to_string());
            }
            sink.extend(late.take());
            for instance in second.instances {
                let symbol = instance.symbol(ctxt, name);
                match entry.get(&symbol) {
                    Some(&at) if wanted[at] => {
                        index.insert(symbol, instances.len());
                        instances.push(instance);
                    }
                    // Collected only for what it names.
                    Some(&at) if open[at] => {}
                    _ => return Err(format!("`{symbol}` was collected again unasked")),
                }
            }
        }
        // A closure's vtable calls the body through a shim that reads the
        // body's signature, so codegen needs each such body's instance. The
        // vtable's own type says how the body is instantiated.
        let mut have: FxHashSet<String> = instances
            .iter()
            .filter(|instance| matches!(instance, Instance::Fn { .. }))
            .map(|instance| instance.symbol(ctxt, name))
            .collect();
        let mut shims: Vec<(DefId, Substs)> = Vec::new();
        let mut asked: FxHashSet<String> = FxHashSet::default();
        for instance in &instances {
            if let Some((def, substs)) = closure_body(ctxt, instance) {
                let symbol = shiba_mono::symbol(ctxt, name, def, &substs);
                if have.insert(symbol.clone()) {
                    asked.insert(symbol);
                    shims.push((def, substs));
                }
            }
        }
        if !shims.is_empty() {
            let third = {
                let known = |item: &Use| {
                    let symbol = item.symbol(ctxt, name);
                    !asked.contains(&symbol) && entry.contains_key(&symbol)
                };
                self.collect_from(ctxt, bodies.into(), &shims, &[], Some(&known), true)
            };
            let (third, mut late) = third;
            if third.cut {
                return Err("a body nothing runs was cut".to_string());
            }
            if late.has_errors() {
                return Err("a closure body collected again has an error".to_string());
            }
            sink.extend(late.take());
            if third.instances.len() != shims.len() {
                return Err("a vtable's closure body did not come back alone".to_string());
            }
            instances.extend(third.instances);
        }
        let mut defined: FxHashMap<String, usize> = FxHashMap::default();
        for (unit, plan) in table.plans.iter_mut().enumerate() {
            let mut own: Vec<&str> = members
                .get(plan.name.as_str())
                .into_iter()
                .flatten()
                .map(|&at| symbol_of(at))
                .collect();
            // In the order `unit_table` gives a whole collection's.
            own.sort_unstable();
            for symbol in own {
                if plan.build {
                    let at = index.get(symbol);
                    plan.instances
                        .push(*at.ok_or_else(|| format!("`{symbol}` has no instance"))?);
                }
                defined.insert(symbol.to_string(), unit);
            }
            for &def in &plan.statics {
                defined.insert(shiba_mono::symbol(ctxt, name, def, &Substs::empty()), unit);
            }
        }
        // The graph this build leaves: what is reached, in entry order.
        let mut slot = vec![u32::MAX; reached.len()];
        for (at, &from) in order.iter().enumerate() {
            slot[from] = at as u32;
        }
        let main = match graph.main {
            Some(main) => {
                let main = main as usize;
                let at = if stale[main] {
                    entry.get(&graph.nodes[main].symbol).copied()
                } else {
                    Some(main)
                };
                Some(
                    at.filter(|&at| reached[at])
                        .ok_or("the entry point is gone")?,
                )
            }
            None => None,
        };
        let mut table_defs = Defs::resume(graph.defs.clone(), &defs);
        let mut nodes = Vec::with_capacity(order.len());
        for &at in &order {
            let mut node = if at < old {
                let mut node = graph.nodes[at].clone();
                if let Some(sources) = rekeyed.remove(&at) {
                    node.sources = sources;
                }
                node
            } else {
                // Its key is the one this build's body has.
                node_of(
                    ctxt,
                    package,
                    keys,
                    &mut table_defs,
                    &instances[at - old],
                    &descs[at - old],
                )
            };
            node.uses = uses[at].iter().map(|&used| slot[used]).collect();
            nodes.push(node);
        }
        let planned = Planned {
            defined,
            main: main.and_then(|at| index.get(symbol_of(at)).copied()),
            renamed: main
                .filter(|_| graph.renamed)
                .map(|at| symbol_of(at).to_string()),
            sparse,
            graph: Graph {
                format: GRAPH_FORMAT,
                global: keys.global,
                interface: keys.interface,
                program,
                defs_held: package.len(),
                items: item_keys(package, keys, &table_defs.list, &nodes),
                defs: table_defs.list,
                main: main.map(|at| slot[at]),
                renamed: graph.renamed,
                nodes,
            },
            table,
        };
        if let Some(next) = &mut self.next {
            // Hashed for the count: 7,000 tree lookups took 5 ms on a large package.
            let reachable: FxHashSet<Key> = planned
                .graph
                .nodes
                .iter()
                .filter_map(|node| node.owner)
                .filter_map(|owner| {
                    let (pkg, index, _) = &planned.graph.defs[owner as usize];
                    keys.bodies
                        .get(&DefId::new(PkgId(*pkg), *index))
                        .map(|key| key.check)
                })
                .collect();
            next.reachable_count = keys
                .bodies
                .values()
                .filter(|key| reachable.contains(&key.check))
                .count();
            next.reachable = reachable.into_iter().collect();
        }
        self.extend(sink);
        self.stats.mono_partial = true;
        Ok((instances, planned))
    }
}
