//! Type layouts.

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_hir::DefId;
use shiba_sir::{Body, Const, ConstKind, Operand, Rvalue, Stmt, Terminator};
use shiba_typeck::{AdtDef, AdtKind, ConstValue, GlobalCtxt};
use shiba_types::{FloatTy, IntTy, Substs, TraitRef, Ty, TyFlags, TyKind, UintTy};

/// How many bytes a pointer is on the target `ctxt` compiles for.
#[must_use]
pub fn pointer_size(ctxt: &GlobalCtxt<'_>) -> u64 {
    ctxt.pointer_size()
}

/// How deeply a type may nest before it is treated as unsized, which
/// `check_sized` then reports; only an infinite type gets that deep.
const DEPTH_LIMIT: u32 = 4096;

/// The size a type too big for the target is given: no other reaches it, and
/// one more fits a `u64`, so only an array's product can overflow.
const TOO_BIG: u64 = 1 << 61;

/// The kind of scalar a type holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarTy {
    Int(IntTy),
    Uint(UintTy),
    Float(FloatTy),
    Bool,
    Char,
    Ptr,
}

/// How a value is passed to and returned from a function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Abi {
    Scalar(ScalarTy),
    ScalarPair,
    Aggregate,
    Uninhabited,
    Zst,
    /// A `str`, `[T]` or `dyn Trait` value, which has no size of its own.
    Unsized,
}

/// One variant of an enum, as laid out in the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantLayout {
    /// The offset of each field, in declaration order, from the value's start.
    pub fields: Vec<u64>,
    /// The bytes this variant's fields occupy, before the value is aligned.
    pub size: u64,
}

/// How the variants of a value are told apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Variants {
    /// A struct, tuple, array or scalar: one shape, no tag.
    Single,
    /// A tag at `tag_offset`, then one payload per variant.
    Tagged {
        tag_ty: Ty,
        tag_offset: u64,
        variants: Vec<VariantLayout>,
    },
    /// A null pointer stands for the unit variant, so no tag is stored.
    NullNiche { some_variant: u32 },
}

/// The size, alignment and shape of a type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub size: u64,
    pub align: u64,
    /// The offset of each field, in declaration order, when there is one shape.
    pub fields: Vec<u64>,
    pub variants: Variants,
    pub abi: Abi,
}

impl Layout {
    /// A type with no bytes, such as `()`.
    #[must_use]
    pub fn zst() -> Layout {
        Layout {
            size: 0,
            align: 1,
            fields: Vec::new(),
            variants: Variants::Single,
            abi: Abi::Zst,
        }
    }

    /// A type with no values, such as `!`.
    #[must_use]
    pub fn uninhabited() -> Layout {
        Layout {
            size: 0,
            align: 1,
            fields: Vec::new(),
            variants: Variants::Single,
            abi: Abi::Uninhabited,
        }
    }

    /// A type whose size reaches the target's bound, which mono reports.
    fn too_big(align: u64) -> Layout {
        Layout {
            size: TOO_BIG,
            align,
            fields: Vec::new(),
            variants: Variants::Single,
            abi: Abi::Aggregate,
        }
    }

    /// Whether no value of the type fits the target (`E1021`).
    #[must_use]
    pub fn is_too_big(&self) -> bool {
        self.size == TOO_BIG
    }

    /// A type whose size is not known, such as `str`.
    #[must_use]
    pub fn unsized_layout() -> Layout {
        Layout {
            size: 0,
            align: 1,
            fields: Vec::new(),
            variants: Variants::Single,
            abi: Abi::Unsized,
        }
    }

    /// Whether the type occupies no bytes.
    #[must_use]
    pub fn is_zst(&self) -> bool {
        self.size == 0
    }

    /// The offset of field `index` of `variant`.
    #[must_use]
    pub fn field(&self, variant: u32, index: usize) -> Option<u64> {
        match &self.variants {
            Variants::Single => self.fields.get(index).copied(),
            Variants::Tagged { variants, .. } => {
                variants.get(variant as usize)?.fields.get(index).copied()
            }
            Variants::NullNiche { .. } => self.fields.get(index).copied(),
        }
    }
}

/// The layout of `ty`.
///
/// A type that still holds a parameter or an inference variable has no layout
/// of its own; it is given an empty one, since monomorphization must have
/// substituted every parameter away before codegen asks.
pub fn layout_of(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Layout {
    layout_at(ctxt, ty, 0)
}

/// A `static`'s data object: its bytes, alignment and, for each pointer in
/// it, the offset to fill with the address of what it points to.
#[derive(Debug, Default, Clone, PartialEq, Eq, Hash)]
pub struct ConstData {
    pub bytes: Vec<u8>,
    pub align: u64,
    pub relocs: Vec<(usize, Reloc)>,
}

/// What a pointer in a [`ConstData`] points to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Reloc {
    /// The text of a `&str` or `&[u8]`.
    Bytes(std::sync::Arc<[u8]>),
    /// The elements of another `&[T]`.
    Data(Box<ConstData>),
    /// A non-generic function.
    Fn(DefId),
    /// The vtable of a type for a trait (`Instance::Vtable`).
    Vtable(Ty, TraitRef),
}

/// A hash of `ty` and `data` that does not read interning addresses,
/// which differ between runs: types and vtables go in by their keys.
#[must_use]
pub fn const_data_hash(ctxt: &GlobalCtxt<'_>, ty: Ty, data: &ConstData) -> u64 {
    use std::hash::{Hash, Hasher};
    fn feed(ctxt: &GlobalCtxt<'_>, data: &ConstData, hasher: &mut rustc_hash::FxHasher) {
        (&data.bytes, data.align).hash(hasher);
        for (offset, reloc) in &data.relocs {
            offset.hash(hasher);
            match reloc {
                Reloc::Bytes(bytes) => (0u8, bytes).hash(hasher),
                Reloc::Data(inner) => {
                    1u8.hash(hasher);
                    feed(ctxt, inner, hasher);
                }
                Reloc::Fn(def) => (2u8, def).hash(hasher),
                Reloc::Vtable(ty, reference) => {
                    let vtable = crate::Instance::Vtable(*ty, reference.clone());
                    (3u8, vtable.symbol(ctxt, "")).hash(hasher);
                }
            }
        }
    }
    let mut hasher = rustc_hash::FxHasher::default();
    crate::type_key(ctxt, ty).hash(&mut hasher);
    feed(ctxt, data, &mut hasher);
    hasher.finish()
}

/// The data object of a `static` of `ty` holding `value` (zeroed where it
/// has no value).
#[must_use]
pub fn const_bytes(ctxt: &GlobalCtxt<'_>, ty: Ty, value: Option<&ConstValue>) -> ConstData {
    let layout = layout_of(ctxt, ty);
    let mut data = ConstData {
        bytes: vec![0u8; layout.size.max(1) as usize],
        align: layout.align.max(1),
        relocs: Vec::new(),
    };
    if let Some(value) = value {
        write_const(ctxt, ty, value, 0, &mut data);
    }
    data
}

fn write_const(ctxt: &GlobalCtxt<'_>, ty: Ty, value: &ConstValue, at: usize, data: &mut ConstData) {
    let size = layout_of(ctxt, ty).size as usize;
    let bits = match *value {
        ConstValue::Int(bits) => bits,
        ConstValue::Float(value) if size == 4 => u128::from((value as f32).to_bits()),
        ConstValue::Float(value) => u128::from(value.to_bits()),
        ConstValue::Bool(value) => u128::from(value),
        ConstValue::Char(value) => u128::from(value as u32),
        ConstValue::Str(_) | ConstValue::Bytes(_) => {
            // `&str` and `&[u8]` are (pointer, length); the pointer is a
            // relocation.
            let pointer = pointer_size(ctxt) as usize;
            if size != 2 * pointer {
                return;
            }
            let text: std::sync::Arc<[u8]> = match value {
                ConstValue::Bytes(bytes) => bytes.clone(),
                ConstValue::Str(text) => std::sync::Arc::from(text.as_str().as_bytes()),
                _ => return,
            };
            let len = (text.len() as u64).to_le_bytes();
            if let Some(slot) = data.bytes.get_mut(at + pointer..at + 2 * pointer) {
                slot.copy_from_slice(&len[..pointer]);
            }
            data.relocs.push((at, Reloc::Bytes(text)));
            return;
        }
        ConstValue::Slice(ref items) => {
            let pointer = pointer_size(ctxt) as usize;
            let tcx = ctxt.tcx();
            let element = match tcx.kind(ty) {
                TyKind::Ref(_, _, inner) => match tcx.kind(inner) {
                    TyKind::Slice(element) => element,
                    _ => return,
                },
                _ => return,
            };
            if size != 2 * pointer {
                return;
            }
            let array = tcx.array(element, items.len() as u64);
            let inner = const_bytes(ctxt, array, Some(&ConstValue::Array(items.clone())));
            let len = (items.len() as u64).to_le_bytes();
            if let Some(slot) = data.bytes.get_mut(at + pointer..at + 2 * pointer) {
                slot.copy_from_slice(&len[..pointer]);
            }
            data.relocs.push((at, Reloc::Data(Box::new(inner))));
            return;
        }
        ConstValue::Dyn(ref inner, source, object) => {
            // `&dyn Trait` is (pointer to the value, vtable).
            let pointer = pointer_size(ctxt) as usize;
            let TyKind::Dyn(refs, ..) = ctxt.tcx().kind(object) else {
                return;
            };
            let Some(reference) = refs.into_iter().next() else {
                return;
            };
            if size != 2 * pointer {
                return;
            }
            let value = const_bytes(ctxt, source, Some(inner));
            data.relocs.push((at, Reloc::Data(Box::new(value))));
            data.relocs
                .push((at + pointer, Reloc::Vtable(source, reference)));
            return;
        }
        ConstValue::Fn(def) => {
            if size == pointer_size(ctxt) as usize {
                data.relocs.push((at, Reloc::Fn(def)));
            }
            return;
        }
        ConstValue::Adt(variant, ref fields) => {
            let tcx = ctxt.tcx();
            let tys: Vec<Ty> = match tcx.kind(ty) {
                TyKind::Tuple(items) => items,
                TyKind::Adt(def, substs) => ctxt
                    .adt_def(def)
                    .and_then(|adt| adt.variants.get(variant as usize))
                    .map(|v| v.fields.iter().map(|f| ctxt.field_ty(f, &substs)).collect())
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            let layout = layout_of(ctxt, ty);
            let transparent = match tcx.kind(ty) {
                TyKind::Adt(def, _) => ctxt.adt_def(def).is_some_and(|adt| adt.repr.transparent),
                _ => false,
            };
            if let Variants::Tagged {
                tag_ty, tag_offset, ..
            } = layout.variants
            {
                let adt = match tcx.kind(ty) {
                    TyKind::Adt(def, _) => ctxt.adt_def(def),
                    _ => None,
                };
                let tag = adt.map_or(0, |adt| ctxt.tag(adt, variant as usize));
                let tag = ConstValue::Int(tag);
                write_const(ctxt, tag_ty, &tag, at + tag_offset as usize, data);
            }
            // A null niche's unit variant is all zeroes.
            for (index, (&field, value)) in tys.iter().zip(fields).enumerate() {
                // A transparent wrapper of a scalar lists no fields.
                let offset = if transparent {
                    Some(0)
                } else {
                    layout
                        .field(variant, index)
                        .or((index == 0 && layout.fields.is_empty()).then_some(0))
                };
                if let Some(offset) = offset {
                    write_const(ctxt, field, value, at + offset as usize, data);
                }
            }
            return;
        }
        ConstValue::Repeat(ref item, len) => {
            let TyKind::Array(element, _) = ctxt.tcx().kind(ty) else {
                return;
            };
            let stride = layout_of(ctxt, element).size as usize;
            let relocs = data.relocs.len();
            write_const(ctxt, element, item, at, data);
            if data.relocs.len() > relocs {
                for index in 1..len {
                    write_const(ctxt, element, item, at + index * stride, data);
                }
            } else if let Some(out) = data.bytes.get_mut(at..at + len * stride) {
                // The bytes start zeroed.
                if out[..stride].iter().any(|&byte| byte != 0) {
                    for index in 1..len {
                        out.copy_within(..stride, index * stride);
                    }
                }
            }
            return;
        }
        ConstValue::Array(ref items) => {
            let TyKind::Array(element, _) = ctxt.tcx().kind(ty) else {
                return;
            };
            let stride = layout_of(ctxt, element).size as usize;
            for (index, item) in items.iter().enumerate() {
                write_const(ctxt, element, item, at + index * stride, data);
            }
            return;
        }
    };
    let Some(out) = data.bytes.get_mut(at..at + size) else {
        return;
    };
    let width = out.len().min(16);
    out[..width].copy_from_slice(&bits.to_le_bytes()[..width]);
}

/// The size of `ty` in bytes.
pub fn size_of(ctxt: &GlobalCtxt<'_>, ty: Ty) -> u64 {
    layout_of(ctxt, ty).size
}

/// The alignment of `ty` in bytes.
pub fn align_of(ctxt: &GlobalCtxt<'_>, ty: Ty) -> u64 {
    layout_of(ctxt, ty).align
}

/// How far the calls of a generic `body` can grow a type parameter, as
/// the sum of the powers of two: `f::<(T, T)>()` doubles `T`, so 1. An unknown
/// length counts as [`WIDE_CONST`](crate::WIDE_CONST).
#[must_use]
pub fn growth(ctxt: &GlobalCtxt<'_>, body: &Body) -> u32 {
    let tcx = ctxt.tcx();
    let mut memo = FxHashMap::default();
    let mut bits = 0;
    let mut take = |operand: &Operand| {
        if let Operand::Const(Const {
            kind: ConstKind::FnItem(_, substs),
            ..
        }) = operand
        {
            let most = (substs.tys())
                .filter(|&ty| tcx.flags(ty).intersects(TyFlags::PARAM))
                .map(|ty| copies(ctxt, ty, &mut memo))
                .max();
            bits += most.unwrap_or(0).max(1).next_power_of_two().ilog2();
        }
    };
    for block in &body.blocks {
        for stmt in &block.stmts {
            if let Stmt::Assign(_, Rvalue::Use(operand) | Rvalue::Cast(_, operand, _)) = stmt {
                take(operand);
            }
        }
        if let Terminator::Call { func, args, .. } = &block.term {
            take(func);
            args.iter().for_each(&mut take);
        }
    }
    bits
}

/// [`growth`] of naming the open type `ty`, an impl's associated type.
#[must_use]
pub fn growth_of(ctxt: &GlobalCtxt<'_>, ty: Ty) -> u32 {
    let copies = copies(ctxt, ty, &mut FxHashMap::default());
    copies.max(1).next_power_of_two().ilog2()
}

/// How many values of one type parameter a value of `ty` holds, at most 2^60.
/// An infinite type (`E0727`) is cut short.
fn copies(ctxt: &GlobalCtxt<'_>, ty: Ty, memo: &mut FxHashMap<Ty, u64>) -> u64 {
    const MOST: u64 = 1 << 60;
    let tcx = ctxt.tcx();
    if !tcx.flags(ty).intersects(TyFlags::PARAM) || memo.len() > 1000 {
        return 0;
    }
    if let Some(&known) = memo.get(&ty) {
        return known;
    }
    memo.insert(ty, 0);
    let mut below = |ty| copies(ctxt, ty, memo);
    let found = match tcx.kind(ty) {
        TyKind::Param(..) | TyKind::Projection { .. } => 1,
        TyKind::Tuple(items) => items.into_iter().map(below).fold(0, u64::saturating_add),
        TyKind::Array(inner, len) => {
            below(inner).saturating_mul(tcx.const_value(len).unwrap_or(crate::WIDE_CONST))
        }
        TyKind::Closure(_, substs) => substs.ty(0).map_or(0, below),
        TyKind::Adt(def, substs) => ctxt.adt_def(def).map_or(0, |adt| {
            (adt.variants.iter())
                .map(|variant| {
                    (variant.fields.iter())
                        .map(|field| below(ctxt.field_ty(field, &substs)))
                        .fold(0, u64::saturating_add)
                })
                .max()
                .unwrap_or(0)
        }),
        _ => 0,
    }
    .min(MOST);
    memo.insert(ty, found);
    found
}

/// The type inside `ty` (itself, an element or a field) that makes it too big
/// for the target, if one does: the innermost, which rustc names.
pub fn too_big(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Option<Ty> {
    if !layout_of(ctxt, ty).is_too_big() {
        return None;
    }
    let part = match ctxt.tcx().kind(ty) {
        // `field_types` gives an empty array none.
        TyKind::Array(inner, _) => too_big(ctxt, inner),
        TyKind::Closure(_, substs) => substs.ty(0).and_then(|env| too_big(ctxt, env)),
        _ => crate::field_types(ctxt, ty)
            .into_iter()
            .find_map(|field| too_big(ctxt, field)),
    };
    Some(part.unwrap_or(ty))
}

/// Whether [`layout_of`] can answer for `ty`: not where a part of it is a projection that stands
/// for nothing, as after an error. `None` where it has too many parts to tell. `known` holds the
/// types found to have one.
pub fn has_layout(ctxt: &GlobalCtxt<'_>, ty: Ty, known: &mut FxHashSet<Ty>) -> Option<bool> {
    const PARTS: usize = 1 << 16;
    let tcx = ctxt.tcx();
    let mut next = vec![ty];
    let mut seen = FxHashSet::default();
    while let Some(ty) = next.pop() {
        if known.contains(&ty) || !seen.insert(ty) {
            continue;
        }
        if seen.len() > PARTS {
            return None;
        }
        match tcx.kind(ty) {
            TyKind::Projection { .. } => return Some(false),
            // `field_types` gives an empty array none, but its element is laid out.
            TyKind::Array(inner, _) => next.push(inner),
            TyKind::Closure(_, substs) => next.extend(substs.ty(0)),
            TyKind::Opaque(..) => {
                let revealed = crate::instance::normalize(ctxt, ty);
                next.extend((revealed != ty).then_some(revealed));
            }
            _ => next.extend(crate::field_types(ctxt, ty)),
        }
    }
    known.extend(seen);
    Some(true)
}

/// Whether `ty` has a size known at compile time.
pub fn is_sized(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    !matches!(layout_of(ctxt, ty).abi, Abi::Unsized)
}

/// The layout of `ty` found at `depth`, cached per type. Only an infinite
/// type, which `check_sized` reports, is cut short by the depth.
fn layout_at(ctxt: &GlobalCtxt<'_>, ty: Ty, depth: u32) -> Layout {
    if depth > DEPTH_LIMIT {
        return Layout::unsized_layout();
    }
    Layout::clone(&ctxt.memo(ty, || compute_layout(ctxt, ty, depth)))
}

fn compute_layout(ctxt: &GlobalCtxt<'_>, ty: Ty, depth: u32) -> Layout {
    let tcx = ctxt.tcx();
    match tcx.kind(ty) {
        TyKind::Int(int) => scalar(int_size(ctxt, int), ScalarTy::Int(int)),
        TyKind::Uint(uint) => scalar(uint_size(ctxt, uint), ScalarTy::Uint(uint)),
        TyKind::Float(float) => scalar(float_size(float), ScalarTy::Float(float)),
        TyKind::Bool => scalar(1, ScalarTy::Bool),
        TyKind::Char => scalar(4, ScalarTy::Char),
        TyKind::Unit => Layout::zst(),
        TyKind::Never => Layout::uninhabited(),
        TyKind::Str | TyKind::Slice(_) | TyKind::Dyn(..) => Layout::unsized_layout(),
        TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => {
            if is_fat(ctxt, inner) {
                fat_pointer(ctxt)
            } else {
                scalar(pointer_size(ctxt), ScalarTy::Ptr)
            }
        }
        TyKind::FnPtr(..) => scalar(pointer_size(ctxt), ScalarTy::Ptr),
        TyKind::FnDef(..) => Layout::zst(),
        TyKind::Closure(def, substs) => closure_layout(ctxt, def, &substs),
        TyKind::Tuple(items) => aggregate(ctxt, &items, false, false, depth),
        TyKind::Array(inner, len) => array(ctxt, inner, ctxt.tcx().len_of(len), depth),
        TyKind::Adt(def, substs) => adt(ctxt, def, &substs, depth),
        // A projection is normalized away before a layout is asked for, so one
        // reaching here is a compiler bug: a zero size keeps it from turning
        // into a wrong offset, and a debug build names the type.
        TyKind::Projection { .. } => {
            debug_assert!(
                false,
                "a projection reached a layout: {}",
                ty.display(ctxt.tcx())
            );
            Layout::zst()
        }
        // A const argument is no value's type.
        TyKind::Const(_) => Layout::zst(),
        TyKind::Opaque(..) => {
            let revealed = crate::instance::normalize(ctxt, ty);
            if revealed == ty {
                Layout::zst()
            } else {
                layout_at(ctxt, revealed, depth + 1)
            }
        }
        TyKind::Param(..) | TyKind::Infer(_) | TyKind::Error => Layout::zst(),
    }
}

fn scalar(size: u64, kind: ScalarTy) -> Layout {
    Layout {
        size,
        align: size.max(1),
        fields: Vec::new(),
        variants: Variants::Single,
        abi: Abi::Scalar(kind),
    }
}

fn fat_pointer(ctxt: &GlobalCtxt<'_>) -> Layout {
    Layout {
        size: 2 * pointer_size(ctxt),
        align: pointer_size(ctxt),
        fields: Vec::new(),
        variants: Variants::Single,
        abi: Abi::ScalarPair,
    }
}

/// Whether a reference to `inner` is a fat pointer.
fn is_fat(ctxt: &GlobalCtxt<'_>, inner: Ty) -> bool {
    matches!(
        ctxt.tcx().kind(inner),
        TyKind::Str | TyKind::Slice(_) | TyKind::Dyn(..)
    )
}

fn int_size(ctxt: &GlobalCtxt<'_>, int: IntTy) -> u64 {
    match int {
        IntTy::I8 => 1,
        IntTy::I16 => 2,
        IntTy::I32 => 4,
        IntTy::I64 => 8,
        IntTy::I128 => 16,
        IntTy::Isize => pointer_size(ctxt),
    }
}

fn uint_size(ctxt: &GlobalCtxt<'_>, uint: UintTy) -> u64 {
    match uint {
        UintTy::U8 => 1,
        UintTy::U16 => 2,
        UintTy::U32 => 4,
        UintTy::U64 => 8,
        UintTy::U128 => 16,
        UintTy::Usize => pointer_size(ctxt),
    }
}

fn float_size(float: FloatTy) -> u64 {
    match float {
        FloatTy::F32 => 4,
        FloatTy::F64 => 8,
    }
}

fn align_up(value: u64, align: u64) -> u64 {
    if align <= 1 {
        value
    } else {
        value.div_ceil(align) * align
    }
}

/// `size` when a value of it fits the target.
fn bounded(ctxt: &GlobalCtxt<'_>, size: Option<u64>) -> Option<u64> {
    size.filter(|&size| size < ctxt.size_bound())
}

fn array(ctxt: &GlobalCtxt<'_>, inner: Ty, len: u64, depth: u32) -> Layout {
    let element = layout_at(ctxt, inner, depth + 1);
    // An element too big stays so at length 0.
    if matches!(element.abi, Abi::Unsized) || element.is_too_big() {
        return element;
    }
    if element.size == 0 || len == 0 {
        return Layout {
            size: 0,
            align: element.align,
            fields: Vec::new(),
            variants: Variants::Single,
            abi: Abi::Zst,
        };
    }
    let Some(size) = bounded(ctxt, element.size.checked_mul(len)) else {
        return Layout::too_big(element.align);
    };
    Layout {
        size,
        align: element.align,
        // Element offsets are `index * element.size`; a table would be `len` long.
        fields: Vec::new(),
        variants: Variants::Single,
        abi: Abi::Aggregate,
    }
}

/// Lay out a struct, tuple or closure: C order for `#[repr(c)]` and packed
/// types, and fields sorted by alignment otherwise.
fn aggregate(ctxt: &GlobalCtxt<'_>, fields: &[Ty], c: bool, packed: bool, depth: u32) -> Layout {
    let layouts: Vec<Layout> = fields
        .iter()
        .map(|&ty| layout_at(ctxt, ty, depth + 1))
        .collect();
    if layouts
        .iter()
        .any(|layout| matches!(layout.abi, Abi::Unsized))
    {
        return Layout::unsized_layout();
    }
    let mut align = 1;
    let mut offsets = vec![0u64; layouts.len()];
    let mut size = 0;
    let mut order: Vec<usize> = (0..layouts.len()).collect();
    if !c && !packed {
        order.sort_by_key(|&index| (std::cmp::Reverse(layouts[index].align), index));
    }
    for index in order {
        let field = &layouts[index];
        let field_align = if packed { 1 } else { field.align };
        align = align.max(field_align);
        let offset = if packed {
            size
        } else {
            align_up(size, field.align)
        };
        offsets[index] = offset;
        let Some(end) = bounded(ctxt, offset.checked_add(field.size)) else {
            return Layout::too_big(align);
        };
        size = end;
    }
    let Some(size) = bounded(ctxt, Some(align_up(size, align))) else {
        return Layout::too_big(align);
    };
    let abi = if size == 0 {
        Abi::Zst
    } else if is_scalar_pair(ctxt, &layouts, size) {
        Abi::ScalarPair
    } else {
        Abi::Aggregate
    };
    Layout {
        size,
        align,
        fields: offsets,
        variants: Variants::Single,
        abi,
    }
}

/// Whether an aggregate of these fields is passed in two registers.
fn is_scalar_pair(ctxt: &GlobalCtxt<'_>, layouts: &[Layout], size: u64) -> bool {
    layouts.len() == 2
        && size <= 2 * pointer_size(ctxt)
        && layouts
            .iter()
            .all(|layout| matches!(layout.abi, Abi::Scalar(_)) && layout.size > 0)
}

/// The layout of a closure: its captures, laid out as a struct.
///
/// The first argument of a closure type is its environment, a tuple of the
/// captures (or `()`), which is also the closure body's first parameter.
fn closure_layout(ctxt: &GlobalCtxt<'_>, _def: DefId, substs: &Substs) -> Layout {
    match substs.ty(0) {
        Some(env) => layout_of(ctxt, env),
        None => Layout::zst(),
    }
}

/// The field a transparent `adt` is laid out as: the first that has a size, else the first.
fn wrapped_field(ctxt: &GlobalCtxt<'_>, adt: &AdtDef, substs: &Substs, depth: u32) -> Option<Ty> {
    let fields = &adt.variants.first()?.fields;
    let mut tys = fields.iter().map(|field| ctxt.field_ty(field, substs));
    let first = tys.next()?;
    let sized = |ty: Ty| !matches!(layout_at(ctxt, ty, depth + 1).abi, Abi::Zst);
    if sized(first) {
        return Some(first);
    }
    Some(tys.find(|&ty| sized(ty)).unwrap_or(first))
}

/// `ty` without its transparent wrappers: the type it is passed as.
#[must_use]
pub fn unwrapped(ctxt: &GlobalCtxt<'_>, mut ty: Ty) -> Ty {
    while let TyKind::Adt(def, substs) = ctxt.tcx().kind(ty) {
        let inner = (ctxt.adt_def(def))
            .filter(|adt| adt.repr.transparent)
            .and_then(|adt| wrapped_field(ctxt, adt, &substs, 0));
        match inner {
            Some(inner) if inner != ty => ty = inner,
            _ => break,
        }
    }
    ty
}

fn adt(ctxt: &GlobalCtxt<'_>, def: DefId, substs: &Substs, depth: u32) -> Layout {
    let Some(adt) = ctxt.adt_def(def) else {
        return Layout::zst();
    };
    if adt.repr.transparent {
        // Laid out as what it wraps, whose own fields and shapes are not its.
        let count = adt.variants.first().map_or(0, |one| one.fields.len());
        return match wrapped_field(ctxt, adt, substs, depth) {
            Some(inner) => Layout {
                fields: vec![0; count],
                variants: Variants::Single,
                ..layout_at(ctxt, inner, depth + 1)
            },
            None => Layout::zst(),
        };
    }
    match adt.kind {
        AdtKind::Struct(_) => {
            let fields: Vec<Ty> = adt
                .variants
                .first()
                .map(|variant| {
                    variant
                        .fields
                        .iter()
                        .map(|field| ctxt.field_ty(field, substs))
                        .collect()
                })
                .unwrap_or_default();
            aggregate(ctxt, &fields, adt.repr.c, adt.repr.packed, depth)
        }
        AdtKind::Enum => enum_layout(ctxt, adt, substs, depth),
    }
}

fn enum_layout(ctxt: &GlobalCtxt<'_>, adt: &AdtDef, substs: &Substs, depth: u32) -> Layout {
    let payloads: Vec<Vec<Ty>> = adt
        .variants
        .iter()
        .map(|variant| {
            variant
                .fields
                .iter()
                .map(|field| ctxt.field_ty(field, substs))
                .collect()
        })
        .collect();
    let niche = (!adt.writes_discr()).then(|| null_niche(ctxt, &payloads));
    if let Some(some_variant) = niche.flatten() {
        return Layout {
            size: pointer_size(ctxt),
            align: pointer_size(ctxt),
            fields: vec![0],
            variants: Variants::NullNiche { some_variant },
            abi: Abi::Scalar(ScalarTy::Ptr),
        };
    }
    let laid_out: Vec<Layout> = payloads
        .iter()
        .map(|fields| aggregate(ctxt, fields, adt.repr.c, adt.repr.packed, depth))
        .collect();
    if laid_out
        .iter()
        .any(|layout| matches!(layout.abi, Abi::Unsized))
    {
        return Layout::unsized_layout();
    }
    if let Some(big) = laid_out.iter().find(|layout| layout.is_too_big()) {
        return big.clone();
    }
    let tag_ty = ctxt.tag_ty(adt);
    let tag = layout_at(ctxt, tag_ty, depth + 1);
    let payload_align = laid_out
        .iter()
        .map(|layout| layout.align)
        .max()
        .unwrap_or(1);
    let payload_size = laid_out.iter().map(|layout| layout.size).max().unwrap_or(0);
    let tag_offset = 0;
    let payload_offset = align_up(tag.size, payload_align);
    let align = tag.align.max(payload_align);
    let size = align_up(payload_offset + payload_size, align);
    if bounded(ctxt, Some(size)).is_none() {
        return Layout::too_big(align);
    }
    let variants = laid_out
        .iter()
        .map(|layout| VariantLayout {
            fields: layout
                .fields
                .iter()
                .map(|offset| offset + payload_offset)
                .collect(),
            size: layout.size,
        })
        .collect();
    Layout {
        size,
        align,
        fields: Vec::new(),
        variants: Variants::Tagged {
            tag_ty,
            tag_offset,
            variants,
        },
        abi: Abi::Aggregate,
    }
}

/// The index of the variant a null pointer stands for, if the enum has one.
fn null_niche(ctxt: &GlobalCtxt<'_>, payloads: &[Vec<Ty>]) -> Option<u32> {
    if payloads.len() != 2 {
        return None;
    }
    let payload = match (payloads[0].is_empty(), payloads[1].is_empty()) {
        (true, false) => 1,
        (false, true) => 0,
        _ => return None,
    };
    let [field] = payloads[payload].as_slice() else {
        return None;
    };
    let named = |def: DefId, name: &str| ctxt.tcx().def_name(def).as_str() == name;
    // A pointer to an unsized value is two words; the niche covers one.
    let thin = |ty: Ty| {
        !matches!(
            ctxt.tcx().kind(ty),
            TyKind::Dyn(..) | TyKind::Slice(_) | TyKind::Str
        )
    };
    let niche = match ctxt.tcx().kind(*field) {
        TyKind::Ref(_, _, inner) => thin(inner),
        // Not `FnDef`, which has no bytes.
        TyKind::FnPtr(..) => true,
        // `Box<T>` is a struct holding a pointer; its `None` is that null.
        TyKind::Adt(def, substs) => {
            named(def, "Box")
                && substs.ty(0).is_some_and(thin)
                && ctxt.adt_def(def).is_some_and(|inner| {
                    inner.variants.len() == 1
                        && inner.variants[0].fields.len() == 1
                        && matches!(
                            ctxt.tcx().kind(inner.variants[0].fields[0].ty),
                            TyKind::Ptr(..) | TyKind::Ref(..)
                        )
                })
        }
        _ => false,
    };
    niche.then_some(payload as u32)
}

pub use shiba_typeck::frozen;

/// Whether the static `def` must live in writable memory: `static mut`, or a
/// type with interior mutability (an atomic, lock, `Once`, cell).
#[must_use]
pub fn static_writable(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    let is_mut = matches!(
        ctxt.pkg().item(def),
        Some(shiba_hir::ItemKind::Static(data)) if data.is_mut
    );
    is_mut || ctxt.type_of(def).is_none_or(|ty| !frozen(ctxt, ty))
}
