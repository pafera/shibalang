//! Moving HIR to another [`shiba_span::FileId`], as `shiba_ast::rehome` moves
//! the AST: a std front end shared between sessions is lowered under
//! one id and handed out under each session's. Every struct is destructured
//! without `..`, so a new field or variant does not compile until it is moved.

use shiba_ast::rehome::{Move, Rehome};

use crate::{
    Body, ClosureParam, CondPart, Const, DefData, DefId, DefKind, EnumDef, ExprKind, FieldDef,
    FnSig, GenericParam, Generics, HirArm, HirBlock, HirExpr, HirPat, HirStmt, HirTraitBinding,
    HirTraitRef, HirType, ImplDef, Import, Item, ItemKind, LifetimeParam, LocalData, LocalId,
    PatKind, PrimTy, Res, Static, StmtKind, StructDef, StructKind, TraitDef, TypeAlias, TypeKind,
    VariantDef, VariantKind, WhereBound,
};

macro_rules! leaves {
    ($($ty:ty),*) => {
        $(impl Rehome for $ty {
            fn rehome(&mut self, _: Move) {}
        })*
    };
}

leaves!(
    DefId,
    LocalId,
    Res,
    PrimTy,
    DefKind,
    StructKind,
    VariantKind
);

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
    DefData { kind, name, parent, vis, span, attrs }
    Body { params, value, locals, scoped }
    LocalData { name, mutable, span }
    Import { module, vis, path, list, alias, glob, span, name_spans }
    Item { def_id, kind }
    FnSig { generics, inputs, output, where_, abi, is_unsafe, is_const, has_self, span }
    Generics { params, lifetimes, outlives, type_outlives, span }
    GenericParam { def_id, name, span, is_const, const_ty, default }
    LifetimeParam { name, span }
    WhereBound { param, self_ty, proj, traits, lifetimes, unsized_, span }
    HirTraitRef { trait_, args, bindings, span }
    HirTraitBinding { assoc, ty, span }
    StructDef { generics, kind, fields, where_ }
    FieldDef { def_id, name, ty, vis }
    EnumDef { generics, variants, where_ }
    VariantDef { def_id, name, kind, fields, discr }
    TraitDef { generics, supertraits, self_outlives, where_, items, is_unsafe }
    ImplDef { generics, trait_ref, self_ty, where_, items, is_unsafe }
    Const { ty, value }
    Static { ty, value, is_mut }
    TypeAlias { generics, bounds, lifetimes, unsized_, ty }
    HirType { id, span, kind }
    HirExpr { id, span, kind }
    ClosureParam { pat, ty, span }
    HirPat { id, span, kind }
    HirBlock { id, span, stmts, tail, continues }
    HirStmt { id, span, kind, assign_desugar }
    HirArm { pat, guard, body, span, diverges, sugar }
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
        Fn(a), ExternFn(a), Struct(a), Enum(a), Trait(a), Impl(a), Const(a), Static(a),
        TypeAlias(a),
    }
    TypeKind {
        Res(a, b), Lifetime(a), Ref(a, b, c), Ptr(a, b), Array(a, b), ArrayInfer(a), Slice(a),
        Tuple(a), FnPtr(a, b), Dyn(a, b), Impl(a), Never, Infer, Const(a), Qualifier(a),
        QPath(a, b, c, d), QSelf(a, b), Candidates(a, b),
    }
    ExprKind {
        Lit(a), Res(a, b), Unary(a, b), Binary(a, b, c), Assign(a, b, c), Call(a, b),
        MethodCall(a, b, c, d), Field(a, b), TupleField(a, b), Index(a, b), Try(a), Cast(a, b),
        Ref(a, b), Deref(a), Tuple(a), Array(a), ArrayRepeat(a, b), StructLit(a, b, c, d),
        Block(a), If(a, b, c), Match(a, b), Loop(a, b), While(a, b, c), IfChain(a, b, c),
        WhileChain(a, b, c), For(a, b, c, d), Closure(a, b, c, d), Return(a), Break(a, b),
        Continue(a), Unsafe(a), Range(a, b, c),
    }
    CondPart { Expr(a), Let(a, b) }
    PatKind {
        Wild, Lit(a), Range(a, b, c), Bind(a, b, c, d), Res(a), TupleStruct(a, b),
        Struct(a, b, c), Tuple(a), Slice(a), Rest, Ref(a, b), Or(a),
    }
    StmtKind { Let(a, b, c), Expr(a), Item(a) }
}
