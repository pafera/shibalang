//! The interner and the context every type lives in.

use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{OnceLock, PoisonError, RwLock};

use rustc_hash::{FxBuildHasher, FxHashMap};
use shiba_ast::Symbol;
use shiba_hir::{DefId, Package};

use crate::{ConstKind, FloatTy, IntTy, Region, Substs, Ty, TyFlags, TyKind, UintTy};

/// Slots in the first chunk; chunk `n` holds `FIRST << n`.
const FIRST: usize = 64;
/// Enough chunks for every `u32` index.
const CHUNKS: usize = 27;
/// Independently locked parts of the dedup index.
const SHARDS: usize = 16;

/// One interned type and what is known about it.
struct Slot {
    kind: TyKind,
    flags: TyFlags,
    /// Two bits per [`Memo`]: known, then the answer; and [`SEEN`].
    memo: AtomicU8,
    /// The type without its lifetimes, as [`TyCtxt::erased`] keeps it: its index and one more,
    /// or 0 while nothing asked.
    erased: AtomicU32,
}

/// Interned since its store was attached, so its ids name the package's
/// items; a kept store has types of items long gone.
const SEEN: u8 = 1 << 7;

/// The estimated bytes of `count` interned types — their
/// [`Slot`]s plus the shard maps that dedup them.
///
/// The `Slot`s are exact. The shard maps are not: each holds a `TyKind` key and
/// a `Ty` value per entry, but a `TyKind`'s heap payload (a `Tuple`'s or a
/// `Substs`' `Vec`, a `Dyn`'s two) is allocated separately and is NOT counted
/// here — see [`TyKind::payload_bytes`] for that, which needs the store itself.
#[must_use]
pub fn type_bytes(count: usize) -> usize {
    let slots = count * std::mem::size_of::<Slot>();
    let shards = count * (std::mem::size_of::<TyKind>() + std::mem::size_of::<Ty>());
    slots + shards
}

/// A yes/no question about a type whose answer never changes once the
/// package's items are known, cached per type by [`TyCtxt::memo`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Memo {
    IsCopy,
}

/// What a type needs: the interner, and the package its definition ids name.
///
/// Interning takes `&self`, so a query can allocate a type while it reads the
/// context. The context is `Sync`: types live in chunks that never move, so
/// reading one takes no lock, and the index that dedups them is sharded.
/// A type's index depends on interning order, which threads make
/// nondeterministic, so nothing may order output by [`Ty`].
pub struct TyCtxt<'pkg> {
    pkg: &'pkg Package,
    chunks: [OnceLock<Box<[OnceLock<Slot>]>>; CHUNKS],
    len: AtomicU32,
    shards: [RwLock<FxHashMap<TyKind, Ty>>; SHARDS],
    widest: AtomicU64,
}

/// A [`TyCtxt`]'s types, detached from the package their ids name, so a
/// resident compiler can keep them across builds (docs/architecture.md, Resident compiler).
pub struct TyStore {
    chunks: [OnceLock<Box<[OnceLock<Slot>]>>; CHUNKS],
    len: AtomicU32,
    shards: [RwLock<FxHashMap<TyKind, Ty>>; SHARDS],
}

impl TyStore {
    /// How many types are interned.
    #[must_use]
    pub fn count(&self) -> usize {
        self.len.load(Ordering::Relaxed) as usize
    }

    /// The approximate bytes this store holds: one
    /// [`Slot`] per interned type, the shard maps that dedup them (a `TyKind`
    /// key and a `Ty` value per entry), and each kind's own heap payload.
    ///
    /// An estimate from capacities, not a measurement: the point is to name a
    /// structure in the memory report, and a real figure would need an
    /// allocator hook that changed what it measured.
    #[must_use]
    pub fn bytes(&self) -> usize {
        let payload: usize = (0..self.count())
            .filter_map(|index| {
                let (chunk, offset) = locate(index);
                self.chunks[chunk].get()?.get(offset)?.get()
            })
            .map(|slot| slot.kind.payload_bytes())
            .sum();
        type_bytes(self.count()) + payload
    }

    /// An independent copy with the same [`Ty`] numbering, so many sessions
    /// can start from one shared base. Cheap: an all-std store
    /// (~8k types) copies in ~0.2-0.4 ms, so no layered lookup is needed.
    #[must_use]
    pub fn fork(&self) -> TyStore {
        let chunks = std::array::from_fn(|chunk| {
            let copy = OnceLock::new();
            if let Some(slots) = self.chunks[chunk].get() {
                let _ = copy.set(slots.iter().map(copy_slot).collect());
            }
            copy
        });
        TyStore {
            chunks,
            len: AtomicU32::new(self.len.load(Ordering::Relaxed)),
            shards: std::array::from_fn(|shard| {
                let map = self.shards[shard].read();
                RwLock::new(map.unwrap_or_else(PoisonError::into_inner).clone())
            }),
        }
    }

    /// The context over `pkg`, every [`Memo`] answer forgotten.
    #[must_use]
    pub fn attach(self, pkg: &Package) -> TyCtxt<'_> {
        let TyStore {
            chunks,
            len,
            shards,
        } = self;
        let tcx = TyCtxt {
            pkg,
            chunks,
            len,
            shards,
            widest: AtomicU64::new(0),
        };
        for index in 0..tcx.count() {
            let slot = tcx.get(Ty::from_index(index as u32));
            slot.memo.store(0, Ordering::Relaxed);
            slot.erased.store(0, Ordering::Relaxed);
            tcx.widen(&slot.kind);
        }
        tcx
    }
}

fn copy_slot(slot: &OnceLock<Slot>) -> OnceLock<Slot> {
    let copy = OnceLock::new();
    if let Some(slot) = slot.get() {
        let _ = copy.set(Slot {
            kind: slot.kind.clone(),
            flags: slot.flags,
            memo: AtomicU8::new(slot.memo.load(Ordering::Relaxed)),
            erased: AtomicU32::new(slot.erased.load(Ordering::Relaxed)),
        });
    }
    copy
}

/// The primitive types, interned first so their index is [`common_index`].
const COMMON: [TyKind; 20] = [
    TyKind::Bool,
    TyKind::Char,
    TyKind::Unit,
    TyKind::Never,
    TyKind::Str,
    TyKind::Error,
    TyKind::Int(IntTy::I8),
    TyKind::Int(IntTy::I16),
    TyKind::Int(IntTy::I32),
    TyKind::Int(IntTy::I64),
    TyKind::Int(IntTy::I128),
    TyKind::Int(IntTy::Isize),
    TyKind::Uint(UintTy::U8),
    TyKind::Uint(UintTy::U16),
    TyKind::Uint(UintTy::U32),
    TyKind::Uint(UintTy::U64),
    TyKind::Uint(UintTy::U128),
    TyKind::Uint(UintTy::Usize),
    TyKind::Float(FloatTy::F32),
    TyKind::Float(FloatTy::F64),
];

/// Where a primitive sits in [`COMMON`], so interning one takes no lock.
fn common_index(kind: &TyKind) -> Option<u32> {
    Some(match kind {
        TyKind::Bool => 0,
        TyKind::Char => 1,
        TyKind::Unit => 2,
        TyKind::Never => 3,
        TyKind::Str => 4,
        TyKind::Error => 5,
        TyKind::Int(int) => 6 + *int as u32,
        TyKind::Uint(uint) => 12 + *uint as u32,
        TyKind::Float(float) => 18 + *float as u32,
        _ => return None,
    })
}

/// Debug only: `SHIBA_TY_SKEW=N` interns N dummies after [`COMMON`], shifting
/// every other [`Ty`], to prove output ignores `Ty` numbering.
#[cfg(debug_assertions)]
fn skew() -> u64 {
    static SKEW: OnceLock<u64> = OnceLock::new();
    *SKEW.get_or_init(|| {
        std::env::var("SHIBA_TY_SKEW")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    })
}

impl<'pkg> TyCtxt<'pkg> {
    #[must_use]
    pub fn new(pkg: &'pkg Package) -> TyCtxt<'pkg> {
        let tcx = TyCtxt {
            pkg,
            chunks: std::array::from_fn(|_| OnceLock::new()),
            len: AtomicU32::new(0),
            shards: std::array::from_fn(|_| RwLock::default()),
            widest: AtomicU64::new(0),
        };
        for kind in COMMON {
            tcx.insert(kind);
        }
        #[cfg(debug_assertions)]
        for n in 0..skew() {
            tcx.insert(TyKind::Const(u64::MAX - n));
        }
        #[cfg(debug_assertions)]
        tcx.widest.store(0, Ordering::Relaxed);
        tcx
    }

    /// The types without the package.
    #[must_use]
    pub fn detach(self) -> TyStore {
        let TyCtxt {
            pkg: _,
            chunks,
            len,
            shards,
            widest: _,
        } = self;
        TyStore {
            chunks,
            len,
            shards,
        }
    }

    /// How many types are interned.
    #[must_use]
    pub fn count(&self) -> usize {
        self.len.load(Ordering::Relaxed) as usize
    }

    /// Every type interned since the store was attached.
    pub fn types(&self) -> impl Iterator<Item = Ty> + use<'_, 'pkg> {
        (0..self.len.load(Ordering::Relaxed))
            .map(Ty::from_index)
            .filter(|&ty| self.get(ty).memo.load(Ordering::Relaxed) & SEEN != 0)
    }

    /// The largest const argument or array length interned so far, or number
    /// noted: without a large one no type is too big for the target.
    #[must_use]
    pub fn widest(&self) -> u64 {
        self.widest.load(Ordering::Relaxed)
    }

    /// Note a type of `size` bytes, which no one length shows.
    pub fn note_wide(&self, size: u64) {
        self.widest.fetch_max(size, Ordering::Relaxed);
    }

    fn widen(&self, kind: &TyKind) {
        if let TyKind::Const(value) = *kind {
            self.note_wide(value);
        }
    }

    /// The one [`Ty`] for `kind`, allocating it the first time it is seen.
    pub fn intern(&self, kind: TyKind) -> Ty {
        match common_index(&kind) {
            Some(index) => Ty::from_index(index),
            None => self.insert(kind),
        }
    }

    fn insert(&self, kind: TyKind) -> Ty {
        let hash = FxBuildHasher.hash_one(&kind);
        let shard = &self.shards[(hash >> 32) as usize % SHARDS];
        let known = shard.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(&ty) = known.get(&kind) {
            let memo = &self.get(ty).memo;
            if memo.load(Ordering::Relaxed) & SEEN == 0 {
                memo.fetch_or(SEEN, Ordering::Relaxed);
            }
            return ty;
        }
        drop(known);
        let mut map = shard.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(&ty) = map.get(&kind) {
            return ty;
        }
        self.widen(&kind);
        let ty = Ty::from_index(self.len.fetch_add(1, Ordering::Relaxed));
        let slot = Slot {
            kind: kind.clone(),
            flags: self.flags_of(&kind),
            memo: AtomicU8::new(SEEN),
            erased: AtomicU32::new(0),
        };
        // The index is fresh, so the slot is empty; it is filled before the
        // map, the only way to learn the index, can hand it out.
        let _ = self.slot(ty.index()).set(slot);
        map.insert(kind, ty);
        ty
    }

    /// The slot for `index`, allocating its chunk on first use.
    fn slot(&self, index: usize) -> &OnceLock<Slot> {
        let (chunk, offset) = locate(index);
        let slots = self.chunks[chunk]
            .get_or_init(|| (0..FIRST << chunk).map(|_| OnceLock::new()).collect());
        &slots[offset]
    }

    fn get(&self, ty: Ty) -> &Slot {
        let (chunk, offset) = locate(ty.index());
        self.chunks[chunk]
            .get()
            .and_then(|slots| slots[offset].get())
            .expect("a `Ty` interned by another `TyCtxt`")
    }

    /// What a type is, borrowed.
    pub fn kind_ref(&self, ty: Ty) -> &TyKind {
        &self.get(ty).kind
    }

    /// What a type is, as an owned copy; [`TyCtxt::kind_ref`] avoids the copy.
    pub fn kind(&self, ty: Ty) -> TyKind {
        self.kind_ref(ty).clone()
    }

    /// What a type mentions anywhere inside it.
    pub fn flags(&self, ty: Ty) -> TyFlags {
        self.get(ty).flags
    }

    /// The answer to `memo` for `ty`, computing it with `compute` once.
    pub fn memo(&self, ty: Ty, memo: Memo, compute: impl FnOnce() -> bool) -> bool {
        let known = 1u8 << (2 * memo as u8);
        let yes = known << 1;
        let cell = &self.get(ty).memo;
        let bits = cell.load(Ordering::Relaxed);
        if bits & known != 0 {
            return bits & yes != 0;
        }
        let answer = compute();
        cell.fetch_or(if answer { known | yes } else { known }, Ordering::Relaxed);
        answer
    }

    /// `ty` as `erase` makes it, which must not depend on anything else, computed once.
    pub fn erased(&self, ty: Ty, erase: impl FnOnce() -> Ty) -> Ty {
        let cell = &self.get(ty).erased;
        // What another thread stored may be a type this one has not met.
        let known = cell.load(Ordering::Acquire);
        if known != 0 {
            return Ty::from_index(known - 1);
        }
        let out = erase();
        cell.store(out.index() as u32 + 1, Ordering::Release);
        out
    }

    fn flags_of(&self, kind: &TyKind) -> TyFlags {
        let region = |region: &Region| match region {
            Region::Param(_) => TyFlags::RE_PARAM | TyFlags::REGION | TyFlags::NAMED,
            Region::Infer(_) => TyFlags::REGION | TyFlags::NAMED,
            Region::Erased => TyFlags::ERASED | TyFlags::BARE,
            Region::Static => TyFlags::REGION,
        };
        let substs = |substs: &Substs| {
            substs
                .0
                .iter()
                .fold(TyFlags::EMPTY, |flags, arg| match arg {
                    crate::GenericArg::Ty(ty) => flags | self.flags(*ty),
                    crate::GenericArg::Region(r) => flags | region(r),
                })
        };
        let tys = |tys: &[Ty]| {
            tys.iter()
                .fold(TyFlags::EMPTY, |flags, &ty| flags | self.flags(ty))
        };
        match kind {
            TyKind::Adt(_, args) | TyKind::FnDef(_, args) | TyKind::Closure(_, args) => {
                substs(args)
            }
            TyKind::Tuple(items) => tys(items),
            TyKind::Array(inner, len) => self.flags(*inner) | self.flags(*len),
            TyKind::Slice(inner) | TyKind::Ptr(_, inner) => self.flags(*inner),
            TyKind::Ref(r, _, inner) => region(r) | self.flags(*inner),
            TyKind::FnPtr(inputs, output) => {
                (TyFlags::FN_PTR | tys(inputs) | self.flags(*output)).without(TyFlags::BARE)
            }
            TyKind::Dyn(refs, bindings, r) => {
                let flags = refs.iter().fold(TyFlags::DYN, |flags, reference| {
                    flags | self.flags(reference.self_ty) | substs(&reference.substs)
                });
                bindings
                    .iter()
                    .fold(flags, |flags, &(_, value)| flags | self.flags(value))
                    .without(TyFlags::BARE)
                    | region(r)
            }
            TyKind::Projection { substs: args, .. } | TyKind::Opaque(_, _, args) => {
                TyFlags::PROJECTION | substs(args)
            }
            TyKind::Param(..) => TyFlags::PARAM,
            TyKind::Infer(_) => TyFlags::INFER,
            TyKind::Error => TyFlags::ERROR,
            _ => TyFlags::EMPTY,
        }
    }

    /// The package the definition ids in a type belong to.
    pub fn pkg(&self) -> &'pkg Package {
        self.pkg
    }

    /// The name of a definition, for diagnostics and `Display`.
    pub fn def_name(&self, id: DefId) -> Symbol {
        self.pkg.def(id).name
    }

    pub fn unit(&self) -> Ty {
        self.intern(TyKind::Unit)
    }

    pub fn bool(&self) -> Ty {
        self.intern(TyKind::Bool)
    }

    pub fn never(&self) -> Ty {
        self.intern(TyKind::Never)
    }

    pub fn str(&self) -> Ty {
        self.intern(TyKind::Str)
    }

    pub fn error(&self) -> Ty {
        self.intern(TyKind::Error)
    }

    pub fn int(&self, int: IntTy) -> Ty {
        self.intern(TyKind::Int(int))
    }

    pub fn uint(&self, uint: UintTy) -> Ty {
        self.intern(TyKind::Uint(uint))
    }

    pub fn float(&self, float: FloatTy) -> Ty {
        self.intern(TyKind::Float(float))
    }

    /// The const argument `value`.
    pub fn const_usize(&self, value: u64) -> Ty {
        self.intern(TyKind::Const(value))
    }

    /// `[inner; len]` at a known length.
    pub fn array(&self, inner: Ty, len: u64) -> Ty {
        self.intern(TyKind::Array(inner, self.const_usize(len)))
    }

    /// What the const argument `ty` is; `Error` for a type that is none.
    pub fn const_kind(&self, ty: Ty) -> ConstKind {
        match *self.kind_ref(ty) {
            TyKind::Const(value) => ConstKind::Value(value),
            TyKind::Param(index, name) => ConstKind::Param(index, name),
            TyKind::Infer(var) => ConstKind::Infer(var),
            _ => ConstKind::Error,
        }
    }

    /// The value of a const argument, once it is known.
    pub fn const_value(&self, ty: Ty) -> Option<u64> {
        match *self.kind_ref(ty) {
            TyKind::Const(value) => Some(value),
            _ => None,
        }
    }

    /// A concrete array's length; mono, layout and codegen see no other.
    pub fn len_of(&self, len: Ty) -> u64 {
        debug_assert!(
            self.const_value(len).is_some(),
            "an array length left generic"
        );
        self.const_value(len).unwrap_or(0)
    }
}

/// The chunk an index lives in, and its offset there.
fn locate(index: usize) -> (usize, usize) {
    let shifted = index + FIRST;
    let top = usize::BITS - 1 - shifted.leading_zeros();
    let chunk = (top - FIRST.trailing_zeros()) as usize;
    (chunk, shifted - (1 << top))
}
