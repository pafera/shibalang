//! The interned type forms, substitutions and trait references.

use shiba_ast::{Mutability, Symbol};
use shiba_hir::DefId;

use crate::fold::{Folder, SubstFolder};
use crate::TyCtxt;

/// A type: an index into a [`TyCtxt`]'s interner, so two equal types are the
/// same index and comparison is a `u32` compare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ty(u32);

impl Ty {
    /// The index this type was interned at.
    #[must_use]
    pub fn index(self) -> usize {
        self.0 as usize
    }

    pub(crate) fn from_index(index: u32) -> Ty {
        Ty(index)
    }

    /// Whether the type is an integer, signed or unsigned.
    pub fn is_integral(self, tcx: &TyCtxt) -> bool {
        matches!(tcx.kind_ref(self), TyKind::Int(_) | TyKind::Uint(_))
    }

    /// Whether the type is a floating-point number.
    pub fn is_float(self, tcx: &TyCtxt) -> bool {
        matches!(tcx.kind_ref(self), TyKind::Float(_))
    }

    /// Whether the type fits in a machine register.
    pub fn is_scalar(self, tcx: &TyCtxt) -> bool {
        matches!(
            tcx.kind_ref(self),
            TyKind::Int(_)
                | TyKind::Uint(_)
                | TyKind::Float(_)
                | TyKind::Bool
                | TyKind::Char
                | TyKind::Ptr(..)
                | TyKind::FnPtr(..)
                | TyKind::FnDef(..)
        )
    }

    /// Whether the type is a primitive that is copied by value.
    pub fn is_copy_primitive(self, tcx: &TyCtxt) -> bool {
        matches!(
            tcx.kind_ref(self),
            TyKind::Int(_)
                | TyKind::Uint(_)
                | TyKind::Float(_)
                | TyKind::Bool
                | TyKind::Char
                | TyKind::Unit
                | TyKind::Never
        )
    }

    /// The types this one mentions directly, without recursing.
    pub fn walk(self, tcx: &TyCtxt) -> impl Iterator<Item = Ty> {
        let mut children = Vec::new();
        match tcx.kind_ref(self) {
            TyKind::Adt(_, substs)
            | TyKind::FnDef(_, substs)
            | TyKind::Closure(_, substs)
            | TyKind::Opaque(_, _, substs)
            | TyKind::Projection { substs, .. } => {
                children.extend(substs.tys());
            }
            TyKind::Tuple(items) => children.extend(items),
            TyKind::Array(inner, len) => {
                children.push(*inner);
                children.push(*len);
            }
            TyKind::Slice(inner) | TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => {
                children.push(*inner);
            }
            TyKind::FnPtr(inputs, output) => {
                children.extend(inputs);
                children.push(*output);
            }
            TyKind::Dyn(refs, bindings, ..) => {
                for reference in refs {
                    children.push(reference.self_ty);
                    children.extend(reference.substs.tys());
                }
                children.extend(bindings.iter().map(|&(_, value)| value));
            }
            _ => {}
        }
        children.into_iter()
    }

    /// Whether the type mentions an inference variable anywhere.
    pub fn has_infer(self, tcx: &TyCtxt) -> bool {
        tcx.flags(self).intersects(TyFlags::INFER)
    }

    /// Whether the type mentions a generic parameter anywhere.
    pub fn has_params(self, tcx: &TyCtxt) -> bool {
        tcx.flags(self).intersects(TyFlags::PARAM)
    }

    /// Whether the type mentions an error anywhere.
    pub fn has_error(self, tcx: &TyCtxt) -> bool {
        tcx.flags(self).intersects(TyFlags::ERROR)
    }

    /// Whether `part` occurs anywhere in the type, the type itself included.
    pub fn mentions(self, tcx: &TyCtxt, part: Ty) -> bool {
        let mut stack = vec![self];
        while let Some(ty) = stack.pop() {
            if ty == part {
                return true;
            }
            stack.extend(ty.walk(tcx));
        }
        false
    }
}

/// What a type mentions anywhere inside it, worked out when it is interned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TyFlags(u16);

impl TyFlags {
    pub const EMPTY: TyFlags = TyFlags(0);
    /// A type inference variable.
    pub const INFER: TyFlags = TyFlags(1);
    /// A generic type parameter.
    pub const PARAM: TyFlags = TyFlags(1 << 1);
    /// A lifetime parameter.
    pub const RE_PARAM: TyFlags = TyFlags(1 << 2);
    pub const ERROR: TyFlags = TyFlags(1 << 3);
    /// A trait object.
    pub const DYN: TyFlags = TyFlags(1 << 4);

    /// The type mentions an associated type that normalization may replace.
    pub const PROJECTION: TyFlags = TyFlags(1 << 5);

    /// A lifetime that is not erased.
    pub const REGION: TyFlags = TyFlags(1 << 6);

    /// A `fn` type.
    pub const FN_PTR: TyFlags = TyFlags(1 << 7);

    /// An erased lifetime.
    pub const ERASED: TyFlags = TyFlags(1 << 8);

    /// A lifetime that is a parameter or an inference variable.
    pub const NAMED: TyFlags = TyFlags(1 << 9);

    /// An erased lifetime that is not inside a `fn` or `dyn` type.
    pub const BARE: TyFlags = TyFlags(1 << 10);

    /// These flags without those of `other`.
    #[must_use]
    pub fn without(self, other: TyFlags) -> TyFlags {
        TyFlags(self.0 & !other.0)
    }

    /// Whether any flag of `other` is set.
    #[must_use]
    pub fn intersects(self, other: TyFlags) -> bool {
        self.0 & other.0 != 0
    }
}

impl std::ops::BitOr for TyFlags {
    type Output = TyFlags;

    fn bitor(self, other: TyFlags) -> TyFlags {
        TyFlags(self.0 | other.0)
    }
}

/// A signed integer type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IntTy {
    I8,
    I16,
    I32,
    I64,
    I128,
    Isize,
}

impl IntTy {
    /// The type as SPEC §3.1 spells it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            IntTy::I8 => "i8",
            IntTy::I16 => "i16",
            IntTy::I32 => "i32",
            IntTy::I64 => "i64",
            IntTy::I128 => "i128",
            IntTy::Isize => "isize",
        }
    }
}

/// An unsigned integer type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UintTy {
    U8,
    U16,
    U32,
    U64,
    U128,
    Usize,
}

impl UintTy {
    /// The type as SPEC §3.1 spells it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            UintTy::U8 => "u8",
            UintTy::U16 => "u16",
            UintTy::U32 => "u32",
            UintTy::U64 => "u64",
            UintTy::U128 => "u128",
            UintTy::Usize => "usize",
        }
    }
}

/// A floating-point type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FloatTy {
    F32,
    F64,
}

impl FloatTy {
    /// The type as SPEC §3.1 spells it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            FloatTy::F32 => "f32",
            FloatTy::F64 => "f64",
        }
    }
}

/// What a type is. Interned by [`TyCtxt::intern`], so the same kind is always
/// the same [`Ty`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TyKind {
    Int(IntTy),
    Uint(UintTy),
    Float(FloatTy),
    Bool,
    Char,
    Str,
    Unit,
    Never,
    /// A struct, enum or type alias, with its arguments.
    Adt(DefId, Substs),
    Tuple(Vec<Ty>),
    /// An array and its length, a const: [`TyKind::Const`], a const
    /// parameter's `Param`, or an inference variable.
    Array(Ty, Ty),
    /// A `usize` value where a const generic argument goes. It is not the
    /// type of any value.
    Const(u64),
    Slice(Ty),
    Ref(Region, Mutability, Ty),
    Ptr(Mutability, Ty),
    /// The type of a `fn` pointer.
    FnPtr(Vec<Ty>, Ty),
    /// The type of a named function, which codegen turns into a pointer.
    FnDef(DefId, Substs),
    /// A closure's type; the arguments are its upvars after its parameters.
    Closure(DefId, Substs),
    /// What `fn f() -> impl Trait` returns: the function and its arguments.
    /// Typeck knows only the bounds; mono replaces it with the body's type.
    Opaque(DefId, u32, Substs),
    /// The traits, then each associated type the `dyn` binds
    /// (`dyn Iterator<Item = u32>`): the associated type's def and its value,
    /// sorted by def; then the object's own region (`+ 'a`), defaulted as in
    /// Rust: `Box<dyn Tr>` is `'static`, `&'a dyn Tr` is `'a`.
    Dyn(Vec<TraitRef>, Vec<(DefId, Ty)>, Region),
    /// An associated type of a trait, written `<Self as Trait>::Name`; the self
    /// type is `substs[0]`. Typeck normalizes one away wherever the self type is
    /// known.
    Projection {
        trait_: DefId,
        substs: Substs,
        name: Symbol,
    },
    /// A generic parameter by index and by name, so diagnostics can print it.
    Param(u32, Symbol),
    Infer(InferVar),
    Error,
}

/// What a const generic argument is: a view of the [`Ty`] that stands for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConstKind {
    Value(u64),
    Param(u32, Symbol),
    Infer(InferVar),
    Error,
}

/// A lifetime. Only borrowck distinguishes these; typeck treats every region
/// outside a signature or struct definition as [`Region::Erased`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Region {
    Static,
    Param(u32),
    Erased,
    Infer(RegionVar),
}

impl Region {
    /// A lifetime that nothing names, inside a `fn` type: `Erased` would read
    /// there as one of that type's own, for any caller to choose.
    pub const UNNAMED: Region = Region::Infer(RegionVar(u32::MAX));

    /// One that the type checker does not know yet where it stands: `UNNAMED` inside a `fn`
    /// type and `Erased` elsewhere. No type keeps it.
    pub const OPEN: Region = Region::Infer(RegionVar(u32::MAX - 1));
    /// An elided one of an associated type's or an alias's arguments, in a `fn` type of that:
    /// an outside one as `UNNAMED`, but no body tells which it is. In a type it is
    /// [`Region::here`]; this one stands where the associated type or the alias does.
    pub const HERE: Region = Region::Infer(RegionVar(u32::MAX - 2));

    /// How many callable types a [`Region::here`] may be out of.
    const LEVELS: u32 = 60;

    /// `HERE`, for a place that is inside `level` callable types (see [`Layers`]) more than the
    /// associated type: in `fn(&str) -> T::O<'_>` with `fn(&'a u8)` for `O<'a>`, the one of the
    /// `&u8` is out of one, so it is of the `fn(&str)`.
    #[must_use]
    pub fn here(level: u32) -> Region {
        if level > Region::LEVELS {
            return Region::UNNAMED;
        }
        Region::Infer(RegionVar(u32::MAX - 2 - level))
    }

    /// The level of a [`Region::here`].
    #[must_use]
    pub fn here_level(self) -> Option<u32> {
        match self {
            Region::Infer(RegionVar(var)) => (u32::MAX - 2)
                .checked_sub(var)
                .filter(|level| *level <= Region::LEVELS),
            _ => None,
        }
    }

    /// The region, with every [`Region::here`] as `HERE`: one that stands by itself.
    #[must_use]
    pub fn alone(self) -> Region {
        match self.here_level() {
            Some(_) => Region::HERE,
            None => self,
        }
    }

    /// Whether it is an outside lifetime of a `fn` type that is not known there.
    #[must_use]
    pub fn is_unknown(self) -> bool {
        self == Region::UNNAMED || self.here_level().is_some()
    }
}

/// The callable types around a place, the innermost first: whether each binds lifetimes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Layers(u64);

impl Layers {
    /// In one more callable type.
    #[must_use]
    pub fn enter(self, binds: bool) -> Layers {
        Layers(self.0 << 1 | u64::from(binds))
    }

    /// Whether one of them binds lifetimes.
    #[must_use]
    pub fn bind(self) -> bool {
        self.0 != 0
    }

    /// Whether `region`, at this place, is of none of them.
    #[must_use]
    pub fn outside(self, region: Region) -> bool {
        region.here_level().is_none_or(|level| self.0 >> level == 0)
    }
}

/// An inference variable standing for a type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InferVar(pub u32);

/// An inference variable standing for a region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RegionVar(pub u32);

/// One argument of a generic application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GenericArg {
    Ty(Ty),
    Region(Region),
}

/// The generic arguments of an application, in declaration order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Substs(pub Vec<GenericArg>);

impl TyKind {
    /// The bytes this kind's heap payload holds beyond the
    /// `TyKind` itself — the `Vec`s a `Tuple`, `Substs`, `FnPtr` or `Dyn`
    /// owns. A `Slot` is `size_of::<Slot>()` whatever the kind, so without
    /// this every aggregate type was counted as if its arguments were free.
    #[must_use]
    pub fn payload_bytes(&self) -> usize {
        fn vecs<T>(vec: &Vec<T>) -> usize {
            vec.capacity() * std::mem::size_of::<T>()
        }
        match self {
            TyKind::Adt(_, substs) | TyKind::FnDef(_, substs) | TyKind::Closure(_, substs) => {
                vecs(&substs.0)
            }
            TyKind::Projection { substs, .. } => vecs(&substs.0),
            TyKind::Tuple(tys) | TyKind::FnPtr(tys, _) => vecs(tys),
            TyKind::Dyn(traits, assoc, _) => {
                vecs(traits)
                    + vecs(assoc)
                    + traits.iter().map(|one| vecs(&one.substs.0)).sum::<usize>()
            }
            _ => 0,
        }
    }
}

impl Substs {
    #[must_use]
    pub fn new(args: Vec<GenericArg>) -> Substs {
        Substs(args)
    }

    /// The empty argument list, as a path with no `<>` has.
    #[must_use]
    pub fn empty() -> Substs {
        Substs(Vec::new())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// The type arguments, skipping regions.
    pub fn tys(&self) -> impl Iterator<Item = Ty> + '_ {
        self.0.iter().filter_map(|arg| match arg {
            GenericArg::Ty(ty) => Some(*ty),
            GenericArg::Region(_) => None,
        })
    }

    /// The type argument at `index`, counting only type arguments.
    #[must_use]
    pub fn ty(&self, index: usize) -> Option<Ty> {
        self.tys().nth(index)
    }

    /// The region argument at `index`, counting only region arguments.
    #[must_use]
    pub fn region(&self, index: usize) -> Option<Region> {
        self.0
            .iter()
            .filter_map(|arg| match arg {
                GenericArg::Region(region) => Some(*region),
                GenericArg::Ty(_) => None,
            })
            .nth(index)
    }

    /// `ty` with each generic parameter replaced by its argument here.
    pub fn subst(&self, tcx: &TyCtxt, ty: Ty) -> Ty {
        SubstFolder::new(self).fold_ty(tcx, ty)
    }
}

/// A trait applied to a type: `Iterator<Item = i32>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TraitRef {
    pub trait_: DefId,
    pub self_ty: Ty,
    pub substs: Substs,
}

impl TraitRef {
    /// Whether both are the same bound, on whatever types.
    #[must_use]
    pub fn same_but_self(&self, other: &TraitRef) -> bool {
        self.trait_ == other.trait_ && self.substs == other.substs
    }

    /// Whether the type or a trait argument is itself an unresolved type.
    pub fn is_broken(&self, tcx: &TyCtxt) -> bool {
        let error = |ty: Ty| matches!(tcx.kind_ref(ty), TyKind::Error);
        let mut args = self.substs.0.iter();
        error(self.self_ty) || args.any(|arg| matches!(arg, GenericArg::Ty(ty) if error(*ty)))
    }
}
