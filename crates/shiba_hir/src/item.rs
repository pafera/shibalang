//! Item-level HIR: the shape of each definition, with paths resolved.

use crate::{DefId, HirExpr, HirType};
use shiba_ast::{Symbol, Vis};
use shiba_span::Span;

/// An item, keyed by the definition it introduces.
#[derive(Debug, Clone)]
pub struct Item {
    pub def_id: DefId,
    pub kind: ItemKind,
}

/// The shape of one item's definition.
#[derive(Debug, Clone)]
pub enum ItemKind {
    Fn(FnSig),
    /// A `fn` declared in an `extern` block: a signature with no body.
    ExternFn(FnSig),
    Struct(StructDef),
    Enum(EnumDef),
    Trait(TraitDef),
    Impl(ImplDef),
    Const(Const),
    Static(Static),
    TypeAlias(TypeAlias),
}

/// A function signature.
#[derive(Debug, Clone)]
pub struct FnSig {
    pub generics: Generics,
    pub inputs: Vec<HirType>,
    /// The unit type when the source had no return annotation.
    pub output: HirType,
    pub where_: Vec<WhereBound>,
    pub abi: Option<Symbol>,
    pub is_unsafe: bool,
    /// `const fn`.
    pub is_const: bool,
    /// Whether the first input is a `self` receiver.
    pub has_self: bool,
    pub span: Span,
}

/// The generic parameters of an item: type parameters, each with its own
/// [`DefId`], and lifetime parameters, which are matched by name.
#[derive(Debug, Clone)]
pub struct Generics {
    pub params: Vec<GenericParam>,
    pub lifetimes: Vec<LifetimeParam>,
    /// Declared `'long: 'short` bounds.
    pub outlives: Vec<(LifetimeParam, LifetimeParam)>,
    /// Declared `T: 'a` bounds, a type parameter outliving a named
    /// lifetime (or `'static`).
    pub type_outlives: Vec<(DefId, LifetimeParam)>,
    pub span: Span,
}

impl Generics {
    #[must_use]
    pub fn empty(span: Span) -> Generics {
        Generics {
            params: Vec::new(),
            lifetimes: Vec::new(),
            outlives: Vec::new(),
            type_outlives: Vec::new(),
            span,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.params.is_empty() && self.lifetimes.is_empty()
    }

    /// The parameter called `name`, if it is a type parameter.
    #[must_use]
    pub fn param(&self, name: Symbol) -> Option<&GenericParam> {
        self.params.iter().find(|param| param.name == name)
    }

    /// The index of the lifetime parameter called `name`.
    #[must_use]
    pub fn lifetime(&self, name: Symbol) -> Option<u32> {
        self.lifetimes
            .iter()
            .position(|lifetime| lifetime.name == name)
            .map(|index| index as u32)
    }
}

/// One type or const parameter.
#[derive(Debug, Clone)]
pub struct GenericParam {
    pub def_id: DefId,
    pub name: Symbol,
    pub span: Span,
    /// `const N: usize`.
    pub is_const: bool,
    /// A const parameter's type (`u8`, `bool`, `char`, ...).
    pub const_ty: Option<crate::PrimTy>,
    /// `T = Default`: the argument a path may leave out.
    pub default: Option<HirType>,
}

/// A lifetime parameter. It has no [`DefId`]: a lifetime is matched by name and
/// never resolved to a definition.
#[derive(Debug, Clone, Copy)]
pub struct LifetimeParam {
    pub name: Symbol,
    pub span: Span,
}

impl LifetimeParam {
    /// The name of the `nth` lifetime that an impl's header leaves out. No source has it.
    #[must_use]
    pub fn left_out(nth: usize) -> Symbol {
        Symbol::intern(&format!("_:{nth}"))
    }

    #[must_use]
    pub fn is_left_out(name: Symbol) -> bool {
        name.as_str().starts_with("_:")
    }
}

/// A `where T: Trait + Trait` entry, with `T` resolved to its parameter.
#[derive(Debug, Clone)]
pub struct WhereBound {
    /// The parameter bounded; for `where Self: Trait`, the trait or impl
    /// whose `Self` it is.
    pub param: DefId,
    /// `where Self: Trait`: `param` is the enclosing trait or impl, not a
    /// type parameter.
    pub self_ty: bool,
    /// `T::Item: Trait`: the projection bounded, headed by `param`.
    pub proj: Option<HirType>,
    pub traits: Vec<HirTraitRef>,
    /// `T: 'a`, the named lifetimes this bound holds. `'static` is a
    /// trait bound instead, and reaches the region check through
    /// [`Generics::outlives`].
    pub lifetimes: Vec<LifetimeParam>,
    /// `T: ?Sized`, which drops the implicit `Sized` bound.
    pub unsized_: bool,
    pub span: Span,
}

/// A trait applied to a type: `Trait<Args>`.
#[derive(Debug, Clone)]
pub struct HirTraitRef {
    pub trait_: DefId,
    pub args: Vec<HirType>,
    /// `Trait<Name = Type>`: the associated types this reference binds.
    pub bindings: Vec<HirTraitBinding>,
    pub span: Span,
}

/// One `Name = Type` binding of a trait reference's associated type.
#[derive(Debug, Clone)]
pub struct HirTraitBinding {
    pub assoc: DefId,
    pub ty: HirType,
    pub span: Span,
}

/// A struct definition.
#[derive(Debug, Clone)]
pub struct StructDef {
    pub generics: Generics,
    pub kind: StructKind,
    pub fields: Vec<FieldDef>,
    /// The `where` clause.
    pub where_: Vec<WhereBound>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructKind {
    Named,
    Tuple,
    Unit,
}

/// One field, named or positional. A positional field is named by its index.
#[derive(Debug, Clone)]
pub struct FieldDef {
    pub def_id: DefId,
    pub name: Symbol,
    pub ty: HirType,
    pub vis: Vis,
}

/// An enum definition.
#[derive(Debug, Clone)]
pub struct EnumDef {
    pub generics: Generics,
    pub variants: Vec<VariantDef>,
    /// The `where` clause.
    pub where_: Vec<WhereBound>,
}

#[derive(Debug, Clone)]
pub struct VariantDef {
    pub def_id: DefId,
    pub name: Symbol,
    pub kind: VariantKind,
    pub fields: Vec<FieldDef>,
    /// The `const` holding a written discriminant (`= 1`).
    pub discr: Option<DefId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariantKind {
    Unit,
    Tuple,
    Struct,
}

/// A trait definition.
#[derive(Debug, Clone)]
pub struct TraitDef {
    pub generics: Generics,
    pub supertraits: Vec<HirTraitRef>,
    /// `trait X<'a>: 'a`, the lifetimes `Self` outlives.
    pub self_outlives: Vec<LifetimeParam>,
    /// The where-clause's predicates that are not on `Self`, which
    /// `where Self: ..` joins `supertraits` and `self_outlives` instead.
    pub where_: Vec<WhereBound>,
    pub items: Vec<DefId>,
    pub is_unsafe: bool,
}

/// An impl block, either inherent or for a trait.
#[derive(Debug, Clone)]
pub struct ImplDef {
    pub generics: Generics,
    pub trait_ref: Option<HirTraitRef>,
    pub self_ty: HirType,
    pub where_: Vec<WhereBound>,
    pub items: Vec<DefId>,
    pub is_unsafe: bool,
}

/// A constant. `value` is `None` in a trait declaration.
#[derive(Debug, Clone)]
pub struct Const {
    pub ty: HirType,
    pub value: Option<HirExpr>,
}

/// A static. `value` is `None` for a declaration in an `extern` block.
#[derive(Debug, Clone)]
pub struct Static {
    pub ty: HirType,
    pub value: Option<HirExpr>,
    pub is_mut: bool,
}

/// A type alias. `ty` is `None` in a trait declaration.
#[derive(Debug, Clone)]
pub struct TypeAlias {
    pub generics: Generics,
    /// A trait's `type Item: Display`: the bounds on the associated type.
    pub bounds: Vec<HirTraitRef>,
    /// `type Item: ?Sized`.
    pub unsized_: bool,
    pub ty: Option<HirType>,
}
