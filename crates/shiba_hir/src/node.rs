//! Expression, type, pattern and statement HIR.

use crate::{DefId, HirTraitRef, Item, LocalId, Res};
use shiba_ast::{AssignOp, BinOp, ByRef, Ident, Label, Lit, Mutability, NodeId, Symbol, UnOp};
use shiba_span::Span;

/// A type with its paths resolved.
#[derive(Debug, Clone)]
pub struct HirType {
    pub id: NodeId,
    pub span: Span,
    pub kind: TypeKind,
}

#[derive(Debug, Clone)]
pub enum TypeKind {
    /// A path that resolved to a definition, a primitive or `Self`, with the
    /// type arguments written after it, lifetimes among them.
    Res(Res, Vec<HirType>),
    /// A lifetime argument (`W<'a>`), by name; lowering turns it into the
    /// region it names.
    Lifetime(Symbol),
    /// The lifetime is kept by name; only borrowck needs more than that.
    Ref(Option<Symbol>, Mutability, Box<HirType>),
    Ptr(Mutability, Box<HirType>),
    Array(Box<HirType>, Box<HirExpr>),
    /// `[T; _]`: the length is inferred.
    ArrayInfer(Box<HirType>),
    Slice(Box<HirType>),
    Tuple(Vec<HirType>),
    FnPtr(Vec<HirType>, Option<Box<HirType>>),
    /// The bounds and the lifetime bound written among them, by name.
    Dyn(Vec<HirTraitRef>, Option<Symbol>),
    Impl(Vec<HirTraitRef>),
    Never,
    /// Only from `let` without an annotation.
    Infer,
    /// A const argument: a literal, a const parameter, a `const`, `{ expr }`.
    Const(Box<HirExpr>),
    /// First in a value path's arguments only: the type the path goes
    /// through, written with arguments (`Buf::<16>::new`).
    Qualifier(Box<HirType>),
    /// `<T as Trait>::Name`: the associated type `Name` of `Trait`.
    QPath(Box<HirType>, Box<HirTraitRef>, DefId, Vec<HirType>),
    /// First in a value path's arguments only: `<T as Trait<A>>::f`'s `T`
    /// and the trait's arguments `A`.
    QSelf(Box<HirType>, Vec<HirType>),
    /// Last in a const path's arguments only: the type an alias in the
    /// path names, and the in-scope traits that give the path's type a const
    /// of its name; typeck reports `E0724` when more than one applies.
    Candidates(Option<Box<HirType>>, Vec<DefId>),
}

/// An expression with its paths resolved.
#[derive(Debug, Clone)]
pub struct HirExpr {
    pub id: NodeId,
    pub span: Span,
    pub kind: ExprKind,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    Lit(Lit),
    /// A resolved name, with turbofish arguments if any were written.
    Res(Res, Option<Vec<HirType>>),
    Unary(UnOp, Box<HirExpr>),
    Binary(BinOp, Box<HirExpr>, Box<HirExpr>),
    Assign(AssignOp, Box<HirExpr>, Box<HirExpr>),
    Call(Box<HirExpr>, Vec<HirExpr>),
    MethodCall(Box<HirExpr>, Ident, Option<Vec<HirType>>, Vec<HirExpr>),
    Field(Box<HirExpr>, Ident),
    TupleField(Box<HirExpr>, u32),
    Index(Box<HirExpr>, Box<HirExpr>),
    Try(Box<HirExpr>),
    Cast(Box<HirExpr>, HirType),
    Ref(Mutability, Box<HirExpr>),
    Deref(Box<HirExpr>),
    Tuple(Vec<HirExpr>),
    Array(Vec<HirExpr>),
    ArrayRepeat(Box<HirExpr>, Box<HirExpr>),
    StructLit(
        Res,
        Option<Vec<HirType>>,
        Vec<(Ident, HirExpr)>,
        Option<Box<HirExpr>>,
    ),
    Block(HirBlock),
    If(Box<HirExpr>, HirBlock, Option<Box<HirExpr>>),
    Match(Box<HirExpr>, Vec<HirArm>),
    Loop(Option<Label>, HirBlock),
    While(Option<Label>, Box<HirExpr>, HirBlock),
    /// `if` with a let-chain head; each `Let` binds through the body.
    IfChain(Vec<CondPart>, HirBlock, Option<Box<HirExpr>>),
    WhileChain(Option<Label>, Vec<CondPart>, HirBlock),
    For(Option<Label>, HirPat, Box<HirExpr>, HirBlock),
    /// Its definition holds the body ([`crate::Package::closure_block`]).
    Closure(bool, Vec<ClosureParam>, Option<HirType>, DefId),
    Return(Option<Box<HirExpr>>),
    Break(Option<Label>, Option<Box<HirExpr>>),
    Continue(Option<Label>),
    Unsafe(HirBlock),
    Range(Option<Box<HirExpr>>, Option<Box<HirExpr>>, bool),
}

/// One `&&` operand of a let-chain head.
#[derive(Debug, Clone)]
pub enum CondPart {
    Expr(HirExpr),
    Let(HirPat, HirExpr),
}

/// A closure parameter: the pattern that binds it and its annotated type.
#[derive(Debug, Clone)]
pub struct ClosureParam {
    pub pat: HirPat,
    pub ty: Option<HirType>,
    pub span: Span,
}

/// A pattern with its paths resolved and its bindings numbered.
#[derive(Debug, Clone)]
pub struct HirPat {
    pub id: NodeId,
    pub span: Span,
    pub kind: PatKind,
}

/// Each sub-pattern of a tuple or tuple-struct pattern over `arity`
/// fields with its field index; a `..` stands for the missing middle.
pub fn positional(pats: &[HirPat], arity: usize) -> impl Iterator<Item = (usize, &HirPat)> {
    let rest = pats
        .iter()
        .position(|pat| matches!(pat.kind, PatKind::Rest));
    pats.iter()
        .enumerate()
        .filter_map(move |(at, pat)| match rest {
            Some(rest) if at == rest => None,
            Some(rest) if at > rest => Some((arity.checked_sub(pats.len() - at)?, pat)),
            _ => Some((at, pat)),
        })
}

impl HirPat {
    /// The locals this pattern binds, in source order, every alternative's.
    pub fn bindings(&self, out: &mut Vec<LocalId>) {
        match &self.kind {
            PatKind::Bind(_, _, id, sub) => {
                out.push(*id);
                if let Some(sub) = sub {
                    sub.bindings(out);
                }
            }
            PatKind::TupleStruct(_, pats)
            | PatKind::Tuple(pats)
            | PatKind::Slice(pats)
            | PatKind::Or(pats) => pats.iter().for_each(|pat| pat.bindings(out)),
            PatKind::Struct(_, fields, _) => fields.iter().for_each(|(_, pat)| pat.bindings(out)),
            PatKind::Range(lo, hi, _) => {
                lo.bindings(out);
                hi.bindings(out);
            }
            PatKind::Ref(_, inner) => inner.bindings(out),
            PatKind::Wild | PatKind::Lit(_) | PatKind::Res(_) | PatKind::Rest => {}
        }
    }

    #[must_use]
    pub fn binds(&self) -> bool {
        let mut out = Vec::new();
        self.bindings(&mut out);
        !out.is_empty()
    }

    /// Whether an or-pattern that binds is in this pattern.
    #[must_use]
    pub fn has_binding_or(&self) -> bool {
        match &self.kind {
            PatKind::Or(pats) => self.binds() || pats.iter().any(HirPat::has_binding_or),
            PatKind::Bind(_, _, _, Some(sub)) | PatKind::Ref(_, sub) => sub.has_binding_or(),
            PatKind::TupleStruct(_, pats) | PatKind::Tuple(pats) | PatKind::Slice(pats) => {
                pats.iter().any(HirPat::has_binding_or)
            }
            PatKind::Struct(_, fields, _) => fields.iter().any(|(_, pat)| pat.has_binding_or()),
            _ => false,
        }
    }

    /// Whether a `ref mut` is in this pattern.
    #[must_use]
    pub fn has_ref_mut(&self) -> bool {
        match &self.kind {
            PatKind::Bind(ByRef::Yes(Mutability::Mut), ..) => true,
            PatKind::Bind(_, _, _, Some(sub)) | PatKind::Ref(_, sub) => sub.has_ref_mut(),
            PatKind::Or(pats)
            | PatKind::TupleStruct(_, pats)
            | PatKind::Tuple(pats)
            | PatKind::Slice(pats) => pats.iter().any(HirPat::has_ref_mut),
            PatKind::Struct(_, fields, _) => fields.iter().any(|(_, pat)| pat.has_ref_mut()),
            _ => false,
        }
    }

    /// How many `or_alternatives` there are, saturating.
    #[must_use]
    pub fn or_alternative_count(&self) -> usize {
        if !self.has_binding_or() {
            return 1;
        }
        let product = |pats: &mut dyn Iterator<Item = &HirPat>| {
            pats.fold(1usize, |n, pat| {
                n.saturating_mul(pat.or_alternative_count())
            })
        };
        match &self.kind {
            PatKind::Or(pats) => pats.iter().fold(0usize, |n, pat| {
                n.saturating_add(pat.or_alternative_count())
            }),
            PatKind::Bind(_, _, _, Some(sub)) | PatKind::Ref(_, sub) => sub.or_alternative_count(),
            PatKind::TupleStruct(_, pats) | PatKind::Tuple(pats) | PatKind::Slice(pats) => {
                product(&mut pats.iter())
            }
            PatKind::Struct(_, fields, _) => product(&mut fields.iter().map(|(_, pat)| pat)),
            _ => 1,
        }
    }

    /// The pattern as alternatives with no binding or-pattern left,
    /// in the order Rust tries them (`(A(x) | B(x), C)` is `(A(x), C)`, then
    /// `(B(x), C)`); an or-pattern that binds nothing stays.
    #[must_use]
    pub fn or_alternatives(&self) -> Vec<HirPat> {
        if !self.has_binding_or() {
            return vec![self.clone()];
        }
        let with = |kind| HirPat {
            id: self.id,
            span: self.span,
            kind,
        };
        match &self.kind {
            PatKind::Or(pats) => pats.iter().flat_map(HirPat::or_alternatives).collect(),
            PatKind::Bind(by_ref, mutability, id, Some(sub)) => (sub.or_alternatives())
                .into_iter()
                .map(|sub| {
                    with(PatKind::Bind(
                        *by_ref,
                        *mutability,
                        *id,
                        Some(Box::new(sub)),
                    ))
                })
                .collect(),
            PatKind::Ref(mutability, inner) => (inner.or_alternatives())
                .into_iter()
                .map(|inner| with(PatKind::Ref(*mutability, Box::new(inner))))
                .collect(),
            PatKind::TupleStruct(res, pats) => product(pats)
                .into_iter()
                .map(|pats| with(PatKind::TupleStruct(*res, pats)))
                .collect(),
            PatKind::Tuple(pats) => product(pats)
                .into_iter()
                .map(|pats| with(PatKind::Tuple(pats)))
                .collect(),
            PatKind::Slice(pats) => product(pats)
                .into_iter()
                .map(|pats| with(PatKind::Slice(pats)))
                .collect(),
            PatKind::Struct(res, fields, rest) => {
                let pats: Vec<HirPat> = fields.iter().map(|(_, pat)| pat.clone()).collect();
                product(&pats)
                    .into_iter()
                    .map(|pats| {
                        let fields = (fields.iter().zip(pats))
                            .map(|((name, _), pat)| (name.clone(), pat))
                            .collect();
                        with(PatKind::Struct(*res, fields, *rest))
                    })
                    .collect()
            }
            _ => vec![self.clone()],
        }
    }
}

/// Every choice of one alternative per pattern, the first varying slowest.
fn product(pats: &[HirPat]) -> Vec<Vec<HirPat>> {
    let mut out = vec![Vec::new()];
    for pat in pats {
        let alternatives = pat.or_alternatives();
        out = out
            .into_iter()
            .flat_map(|prefix| {
                alternatives.iter().map(move |alt| {
                    let mut next = prefix.clone();
                    next.push(alt.clone());
                    next
                })
            })
            .collect();
    }
    out
}

#[derive(Debug, Clone)]
pub enum PatKind {
    Wild,
    Lit(Lit),
    /// Each bound is a `Lit` or a `Res` naming a constant.
    /// A bound that is left out is `Wild`.
    Range(Box<HirPat>, Box<HirPat>, bool),
    /// The binding's [`LocalId`] replaces the name; the name is in
    /// `Body::locals`.
    Bind(ByRef, Mutability, LocalId, Option<Box<HirPat>>),
    Res(Res),
    TupleStruct(Res, Vec<HirPat>),
    Struct(Res, Vec<(Ident, HirPat)>, bool),
    Tuple(Vec<HirPat>),
    Slice(Vec<HirPat>),
    Rest,
    /// `&p` or `&mut p`, which match a reference of that mutability alone.
    Ref(Mutability, Box<HirPat>),
    Or(Vec<HirPat>),
}

#[derive(Debug, Clone)]
pub struct HirBlock {
    pub id: NodeId,
    pub span: Span,
    pub stmts: Vec<HirStmt>,
    pub tail: Option<Box<HirExpr>>,
    /// Rust reads the tail as the last statement's continuation.
    pub continues: bool,
}

#[derive(Debug, Clone)]
pub struct HirStmt {
    pub id: NodeId,
    pub span: Span,
    pub kind: StmtKind,
    /// The `let` a destructuring assignment lowers to; its pattern
    /// uses no default binding modes, as rustc's `AssignDesugar`.
    pub assign_desugar: bool,
}

#[derive(Debug, Clone)]
pub enum StmtKind {
    /// `let PAT [: T] [= value]`; without a value the binding is initialized
    /// by a later assignment.
    Let(HirPat, Option<HirType>, Option<HirExpr>),
    Expr(HirExpr),
    Item(Item),
}

#[derive(Debug, Clone)]
pub struct HirArm {
    pub pat: HirPat,
    pub guard: Option<Box<HirExpr>>,
    pub body: HirBlock,
    pub span: Span,
    /// The `else` of `let ... else`: its body must have type `!`.
    pub diverges: bool,
    /// Written as `if let`, `while let` or `let ... else`, not as `match`.
    pub sugar: bool,
}
