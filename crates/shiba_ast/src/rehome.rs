//! Moving a file's AST to another [`FileId`]: a parse shared between
//! sessions is made under one id and handed out under each session's.
//! Every struct is destructured without `..`, so a new field or variant does
//! not compile until it is moved too.

use shiba_span::{FileId, Span};

use crate::{
    Arm, AssignOp, Attr, AttrArg, BinOp, Block, Bound, ByRef, Comment, CondPart, ConstDecl,
    EnumDecl, Expr, ExprKind, ExternBlock, FailedItem, Field, File, FnDecl, GenericParam, Generics,
    Ident, ImplDecl, ImportDecl, ImportLang, ImportOption, Item, ItemKind, Label, Lifetime, Lit,
    ModDecl, Mutability, NamedParam, NodeId, Param, PatKind, Path, Pattern, SelfParam, StaticDecl,
    Stmt, StmtKind, StructDecl, StructKind, Sugar, Symbol, TailLead, TraitBinding, TraitDecl,
    TraitRef, Type, TypeAlias, TypeKind, UnOp, UseDecl, Variant, VariantKind, Vis,
};

/// Spans in `from` move to `to`; others (dummy ones) stay.
#[derive(Clone, Copy)]
pub struct Move {
    pub from: FileId,
    pub to: FileId,
}

pub trait Rehome {
    fn rehome(&mut self, by: Move);
}

impl Rehome for Span {
    fn rehome(&mut self, by: Move) {
        if self.file == by.from {
            self.file = by.to;
        }
    }
}

macro_rules! leaves {
    ($($ty:ty),*) => {
        $(impl Rehome for $ty {
            fn rehome(&mut self, _: Move) {}
        })*
    };
}

leaves!(
    Symbol, NodeId, String, bool, u32, usize, Vis, Mutability, ByRef, Lit, BinOp, UnOp, AssignOp,
    Sugar, TailLead, ImportLang
);

impl<T: Rehome> Rehome for Vec<T> {
    fn rehome(&mut self, by: Move) {
        for one in self {
            one.rehome(by);
        }
    }
}

impl<T: Rehome> Rehome for Option<T> {
    fn rehome(&mut self, by: Move) {
        if let Some(one) = self {
            one.rehome(by);
        }
    }
}

impl<T: Rehome> Rehome for Box<T> {
    fn rehome(&mut self, by: Move) {
        (**self).rehome(by);
    }
}

impl<A: Rehome, B: Rehome> Rehome for (A, B) {
    fn rehome(&mut self, by: Move) {
        self.0.rehome(by);
        self.1.rehome(by);
    }
}

macro_rules! fields {
    ($($ty:ident { $($field:ident),* })*) => {
        $(impl Rehome for $ty {
            fn rehome(&mut self, by: Move) {
                let $ty { $($field),* } = self;
                $($field.rehome(by);)*
            }
        })*
    };
}

fields! {
    File { attrs, items, comments, json, cfg_bang, failed_items, test_items }
    FailedItem { name, inline }
    Comment { span, text, doc }
    Item { id, span, doc, attrs, vis, kind }
    ModDecl { name, items, span }
    Ident { name, span }
    Path { segments, span }
    Attr { name, args, span }
    AttrArg { name, value, nested, span }
    Generics { params, defaults, outlives, span }
    Lifetime { name, span }
    Bound { ty, proj, self_ty, traits, lifetimes, unsized_, span }
    TraitRef { path, args, span, paren, bindings }
    TraitBinding { name, ty, span }
    SelfParam { is_ref, lifetime, mutability, ty, span }
    NamedParam { name, ty, mutable, span }
    FnDecl { name, generics, params, ret, where_, body, is_unsafe, is_const, abi, span }
    StructDecl { name, generics, kind, where_, span }
    Field { doc, attrs, vis, name, ty, span }
    EnumDecl { name, generics, variants, where_, span }
    Variant { doc, attrs, name, kind, discr, span }
    TraitDecl { name, generics, supertraits, supertrait_lifetimes, where_, members, is_unsafe, span }
    ImplDecl { generics, trait_, self_ty, where_, members, is_unsafe, span }
    ConstDecl { name, ty, value, span }
    StaticDecl { name, ty, value, is_mut, span }
    TypeAlias { name, generics, bounds, lifetimes, unsized_, ty, span }
    UseDecl { path, list, alias, glob, span }
    ImportDecl { lang, path, alias, options, span }
    ImportOption { name, value }
    ExternBlock { abi, items, span }
    Type { id, span, kind }
    Expr { id, span, kind }
    Label { name, span }
    Arm { attrs, pat, guard, body, span, diverges, sugar }
    Block { id, span, stmts, tail, lead }
    Stmt { id, span, attrs, kind }
    Pattern { id, span, kind }
}

macro_rules! variants {
    ($($ty:ident { $($variant:ident $(($($field:ident),*))?),* $(,)? })*) => {
        $(impl Rehome for $ty {
            fn rehome(&mut self, by: Move) {
                match self {
                    $($ty::$variant $(($($field),*))? => {
                        $($($field.rehome(by);)*)?
                    })*
                }
            }
        })*
    };
}

variants! {
    ItemKind {
        Fn(a), Struct(a), Enum(a), Trait(a), Impl(a), Const(a), Static(a), TypeAlias(a), Use(a),
        Import(a), Extern(a), Mod(a),
    }
    GenericParam { Lifetime(a), Type(a), Const(a, b) }
    Param { Receiver(a), Named(a) }
    StructKind { Named(a), Tuple(a), Unit }
    VariantKind { Unit, Tuple(a), Struct(a) }
    TypeKind {
        Path(a, b), Ref(a, b, c), Ptr(a, b), Array(a, b), ArrayInfer(a), Slice(a), Tuple(a),
        FnPtr(a, b), Dyn(a, b), Impl(a), Never, Infer, Const(a), Qualifier(a), QPath(a, b, c, d),
        QSelf(a, b),
    }
    ExprKind {
        Lit(a), Path(a, b), Unary(a, b), Binary(a, b, c), Assign(a, b, c), Call(a, b),
        MethodCall(a, b, c, d), Field(a, b), TupleField(a, b), Index(a, b), Try(a), Cast(a, b),
        Ref(a, b), Deref(a), Tuple(a), Array(a), ArrayRepeat(a, b), StructLit(a, b, c, d),
        Block(a), If(a, b, c), Match(a, b), Loop(a, b), While(a, b, c), IfChain(a, b, c),
        WhileChain(a, b, c), For(a, b, c, d), Closure(a, b, c, d), Return(a), Break(a, b),
        Continue(a), Unsafe(a), Range(a, b, c), Underscore,
    }
    CondPart { Expr(a), Let(a, b) }
    StmtKind { Let(a, b, c), Expr(a), Item(a) }
    PatKind {
        Wild, Lit(a), Range(a, b, c), Bind(a, b, c, d), Path(a), TupleStruct(a, b),
        Struct(a, b, c), Tuple(a), Slice(a), Rest, Ref(a, b), Or(a),
    }
}
