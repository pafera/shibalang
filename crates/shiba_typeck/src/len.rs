//! The value of an array length or const argument, read from HIR alone:
//! lengths are lowered with signatures, before any body has types, so the
//! constant interpreter (`interp.rs`), which needs them, cannot run here.
//!
//! Integers carry the type inference gives them (`types.rs`), so arithmetic
//! overflows where it does at run time. Whatever is not understood has no
//! value (`E0703`, `E0202`).

mod types;

use std::borrow::Cow;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::{AssignOp, BinOp, ByRef, Lit, Mutability, Symbol, UnOp, Vis};
use shiba_hir::{
    put_self, Applies, Around, DefId, DefKind, ExprKind, Fit, FloatTy, Headers, HirBlock, HirExpr,
    HirPat, HirType, IntTy, ItemKind, LocalId, PatKind, PrimTy, Res, StmtKind, TypeKind, UintTy,
};

use crate::GlobalCtxt;
use types::Want;

const USIZE: PrimTy = PrimTy::Uint(UintTy::Usize);

/// The most steps one length may take.
const STEP_LIMIT: u32 = 100_000;
/// The deepest chain of `const`s, `const fn` calls and nested expressions.
const DEPTH_LIMIT: u32 = 200;
/// The longest constant array held element by element.
const ARRAY_LIMIT: usize = 4096;

#[derive(Clone, PartialEq)]
enum Value {
    /// A `u128` as the `i128` of the same bits.
    Int(i128, PrimTy),
    Bool(bool),
    Char(char),
    Unit,
    Tuple(Vec<Value>),
    Array(Vec<Value>),
    /// A struct that is not generic, its fields in declaration order.
    Struct(DefId, Vec<Value>),
    /// A unit variant.
    Variant(DefId),
}

enum Stop {
    /// Not a value this evaluator computes.
    Fail,
    Return(Value),
    Break(Option<Symbol>, Value),
    Continue(Option<Symbol>),
}

type Eval<T> = Result<T, Stop>;

/// What one body sees.
#[derive(Default)]
struct Frame<'a> {
    /// What the body is written in.
    owner: Option<DefId>,
    locals: FxHashMap<LocalId, Value>,
    /// The local `self` is.
    this: Option<LocalId>,
    /// The type `Self` is.
    self_ty: Option<&'a HirType>,
    /// The const arguments of a generic `const fn`.
    consts: FxHashMap<DefId, Value>,
    /// The size and alignment of its type arguments, where known.
    sizes: FxHashMap<DefId, (u64, u64)>,
}

struct Len<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    frame: Frame<'a>,
    steps: u32,
    depth: u32,
    /// The inherent method of a type's name, looked up once.
    methods: FxHashMap<(Res, Symbol), Option<DefId>>,
    /// The types of the unsuffixed literals in the bodies of `inferred`.
    literals: FxHashMap<*const HirExpr, PrimTy>,
    inferred: FxHashSet<*const HirExpr>,
    /// Whether a type asked for its size is too big for the target.
    too_big: bool,
}

impl<'a, 'pkg> Len<'a, 'pkg> {
    fn new(ctxt: &'a GlobalCtxt<'pkg>) -> Len<'a, 'pkg> {
        Len {
            ctxt,
            frame: Frame::default(),
            steps: 0,
            depth: 0,
            methods: FxHashMap::default(),
            literals: FxHashMap::default(),
            inferred: FxHashSet::default(),
            too_big: false,
        }
    }
}

/// The value of a length or const argument, as the bits of its type `want`.
pub(crate) fn const_bits(
    ctxt: &GlobalCtxt<'_>,
    owner: DefId,
    expr: &HirExpr,
    want: PrimTy,
) -> Option<u64> {
    let mut len = Len::new(ctxt);
    len.frame.owner = Some(owner);
    match len.root(expr, want).ok()? {
        // 64 bits, which widen as the type does: an `i128` past `i64` has none.
        Value::Int(value, _) if matches!(want, PrimTy::Int(_)) => {
            i64::try_from(value).map(|value| value as u64).ok()
        }
        Value::Int(value, _) => u64::try_from(value).ok(),
        Value::Bool(value) => Some(u64::from(value)),
        Value::Char(value) => Some(u64::from(u32::from(value))),
        _ => None,
    }
}

/// Whether `expr` has no value because it asks for the size of a type too big
/// for the target (`E1021`).
pub(crate) fn too_big(ctxt: &GlobalCtxt<'_>, owner: DefId, expr: &HirExpr, want: PrimTy) -> bool {
    let mut len = Len::new(ctxt);
    len.frame.owner = Some(owner);
    len.root(expr, want).is_err() && len.too_big
}

/// No argument written: the resolver's trait list is none or one trait's
/// (two are ambiguous: typeck's E0724, not a value).
fn bare(args: &Option<Vec<HirType>>) -> bool {
    match args.as_deref() {
        None => true,
        Some([only]) => matches!(&only.kind, TypeKind::Candidates(_, traits) if traits.len() == 1),
        Some(_) => false,
    }
}

/// Whether `expr` is all a length or const argument may be: what is
/// evaluated whole, so that its value checks it. The rest goes in a `const`
/// item or a `const fn`, whose bodies are checked.
pub(crate) fn plain(expr: &HirExpr) -> bool {
    // A `&` is an argument, or under a `*`.
    let arg = |expr: &HirExpr| match &expr.kind {
        ExprKind::Ref(Mutability::Not, inner) => plain(inner),
        _ => plain(expr),
    };
    match &expr.kind {
        ExprKind::Lit(_) | ExprKind::Res(..) => true,
        // Their right side may not be evaluated.
        ExprKind::Binary(BinOp::And | BinOp::Or, ..) => false,
        ExprKind::Binary(_, left, right) | ExprKind::Index(left, right) => {
            plain(left) && plain(right)
        }
        ExprKind::Unary(_, inner)
        | ExprKind::Cast(inner, _)
        | ExprKind::Field(inner, _)
        | ExprKind::TupleField(inner, _) => plain(inner),
        ExprKind::Deref(inner) => arg(inner),
        ExprKind::Call(callee, args) => {
            matches!(callee.kind, ExprKind::Res(..)) && args.iter().all(arg)
        }
        ExprKind::MethodCall(receiver, _, _, args) => {
            // `[1, 2].len()`
            let receiver = match &receiver.kind {
                ExprKind::Array(items) => items.iter().all(plain),
                ExprKind::ArrayRepeat(item, count) => plain(item) && plain(count),
                _ => plain(receiver),
            };
            receiver && args.iter().all(arg)
        }
        ExprKind::Block(block) => {
            block.stmts.is_empty() && block.tail.as_ref().is_some_and(|tail| plain(tail))
        }
        _ => false,
    }
}

impl Value {
    /// How many values it holds: what copying it costs.
    fn weight(&self) -> u32 {
        match self {
            Value::Tuple(items) | Value::Array(items) | Value::Struct(_, items) => {
                (items.iter()).fold(1, |sum: u32, item| sum.saturating_add(item.weight()))
            }
            _ => 1,
        }
    }
}

fn int(value: Value) -> Eval<(i128, PrimTy)> {
    match value {
        Value::Int(value, ty) => Ok((value, ty)),
        _ => Err(Stop::Fail),
    }
}

/// Whether `ty` is the one type whose values need not fit an `i128`.
fn wide(ty: PrimTy) -> bool {
    matches!(ty, PrimTy::Uint(UintTy::U128))
}

/// How `a` and `b` of type `ty` compare.
fn order(a: i128, b: i128, ty: PrimTy) -> std::cmp::Ordering {
    if wide(ty) {
        (a as u128).cmp(&(b as u128))
    } else {
        a.cmp(&b)
    }
}

fn bool(value: Value) -> Eval<bool> {
    match value {
        Value::Bool(value) => Ok(value),
        _ => Err(Stop::Fail),
    }
}

impl<'a> Len<'a, '_> {
    fn step(&mut self) -> Eval<()> {
        self.charge(1)
    }

    fn charge(&mut self, steps: u32) -> Eval<()> {
        self.steps = self.steps.saturating_add(steps);
        if self.steps > STEP_LIMIT || self.depth > DEPTH_LIMIT {
            return Err(Stop::Fail);
        }
        Ok(())
    }

    // ---- types ------------------------------------------------------------

    /// `ty` through aliases and `Self`.
    fn resolve<'t>(&self, ty: &'t HirType) -> Eval<&'t HirType>
    where
        'a: 't,
    {
        let mut ty = ty;
        for _ in 0..8 {
            ty = match &ty.kind {
                TypeKind::Res(Res::SelfTy, _) => self.frame.self_ty.ok_or(Stop::Fail)?,
                TypeKind::Res(Res::Def(def), args) if args.is_empty() => {
                    match self.ctxt.pkg().item(*def) {
                        Some(ItemKind::TypeAlias(alias)) => alias.ty.as_ref().ok_or(Stop::Fail)?,
                        _ => return Ok(ty),
                    }
                }
                _ => return Ok(ty),
            };
        }
        Err(Stop::Fail)
    }

    fn prim(&self, ty: &HirType) -> Eval<PrimTy> {
        match &self.resolve(ty)?.kind {
            TypeKind::Res(Res::Prim(prim), args) if args.is_empty() => Ok(*prim),
            _ => Err(Stop::Fail),
        }
    }

    /// The size and alignment of a type whose layout needs no definition.
    fn layout(&mut self, ty: &HirType) -> Eval<(u64, u64)> {
        self.step()?;
        self.depth += 1;
        let layout = self.layout_of(ty);
        self.depth -= 1;
        layout
    }

    fn layout_of(&mut self, ty: &HirType) -> Eval<(u64, u64)> {
        let pointer = self.ctxt.pointer_size();
        let ty = self.resolve(ty)?;
        let size = match &ty.kind {
            TypeKind::Res(Res::Prim(prim), _) => match prim {
                PrimTy::Bool => 1,
                PrimTy::Char | PrimTy::Float(FloatTy::F32) => 4,
                PrimTy::Float(FloatTy::F64) => 8,
                PrimTy::Unit => return Ok((0, 1)),
                PrimTy::Int(IntTy::I128) | PrimTy::Uint(UintTy::U128) => 16,
                PrimTy::Int(_) | PrimTy::Uint(_) => u64::from(self.width(*prim)?) / 8,
                PrimTy::Str | PrimTy::Never => return Err(Stop::Fail),
            },
            TypeKind::Res(Res::Def(def), _) => {
                return self.frame.sizes.get(def).copied().ok_or(Stop::Fail)
            }
            TypeKind::Ref(_, _, inner) | TypeKind::Ptr(_, inner) => {
                match &self.resolve(inner)?.kind {
                    TypeKind::Slice(_)
                    | TypeKind::Dyn(..)
                    | TypeKind::Res(Res::Prim(PrimTy::Str), _) => {
                        return Ok((2 * pointer, pointer))
                    }
                    // What a type parameter stands for may be unsized.
                    TypeKind::Res(Res::Def(def), _)
                        if !matches!(
                            self.ctxt.pkg().def(*def).kind,
                            DefKind::Struct | DefKind::Enum
                        ) =>
                    {
                        return Err(Stop::Fail)
                    }
                    TypeKind::QPath(..) => return Err(Stop::Fail),
                    _ => pointer,
                }
            }
            TypeKind::FnPtr(..) => pointer,
            TypeKind::Array(inner, len) => {
                let (size, align) = self.layout(inner)?;
                let (len, _) = int(self.root(len, USIZE)?)?;
                let len = u64::try_from(len).map_err(|_| Stop::Fail)?;
                let size = size
                    .checked_mul(len)
                    .filter(|&size| size < self.ctxt.size_bound());
                self.too_big |= size.is_none();
                return Ok((size.ok_or(Stop::Fail)?, align));
            }
            TypeKind::Tuple(items) if items.is_empty() => return Ok((0, 1)),
            _ => return Err(Stop::Fail),
        };
        Ok((size, size))
    }

    /// The values of `ty`, but a `u128` past `i128::MAX`.
    fn bounds(&self, ty: PrimTy) -> Eval<(i128, i128)> {
        let tcx = self.ctxt.tcx();
        let ty = match ty {
            PrimTy::Int(IntTy::I128) => return Ok((i128::MIN, i128::MAX)),
            PrimTy::Uint(UintTy::U128) => return Ok((0, i128::MAX)),
            PrimTy::Int(ty) => tcx.int(crate::lower::int_ty(ty)),
            PrimTy::Uint(ty) => tcx.uint(crate::lower::uint_ty(ty)),
            _ => return Err(Stop::Fail),
        };
        let (min, max) =
            crate::check::int_bounds(tcx.kind(ty), self.ctxt.pointer_size()).ok_or(Stop::Fail)?;
        Ok((min, i128::try_from(max).map_err(|_| Stop::Fail)?))
    }

    fn width(&self, ty: PrimTy) -> Eval<u32> {
        if let PrimTy::Int(IntTy::I128) | PrimTy::Uint(UintTy::U128) = ty {
            return Ok(128);
        }
        let (min, max) = self.bounds(ty)?;
        Ok(max.count_ones() + u32::from(min < 0))
    }

    /// `value` in range of `ty`; an overflow has no value.
    fn fit(&self, value: Option<i128>, ty: PrimTy) -> Eval<Value> {
        let value = value.ok_or(Stop::Fail)?;
        let (min, max) = self.bounds(ty)?;
        if value < min || value > max {
            return Err(Stop::Fail);
        }
        Ok(Value::Int(value, ty))
    }

    /// `value`, which must be a `want`.
    fn coerce_prim(&self, value: Value, want: PrimTy) -> Eval<Value> {
        match (&value, want) {
            (Value::Bool(_), PrimTy::Bool)
            | (Value::Char(_), PrimTy::Char)
            | (Value::Unit, PrimTy::Unit) => Ok(value),
            (&Value::Int(_, ty), want) if ty == want => Ok(value),
            _ => Err(Stop::Fail),
        }
    }

    /// `value` as a `want`. An alias may be cyclic (`type A = &A`).
    fn coerce(&mut self, value: Value, want: &HirType) -> Eval<Value> {
        self.step()?;
        self.depth += 1;
        let value = self.coerce_to(value, want);
        self.depth -= 1;
        value
    }

    fn coerce_to(&mut self, value: Value, want: &HirType) -> Eval<Value> {
        let want = self.resolve(want)?;
        match (value, &want.kind) {
            (value, TypeKind::Res(Res::Prim(prim), _)) => self.coerce_prim(value, *prim),
            (value, TypeKind::Ref(_, Mutability::Not, inner)) => self.coerce(value, inner),
            (Value::Array(items), TypeKind::Array(_, len))
                if int(self.root(len, USIZE)?)?.0 != items.len() as i128 =>
            {
                Err(Stop::Fail)
            }
            (Value::Variant(def), TypeKind::Res(Res::Def(want), args))
                if self.ctxt.pkg().def(def).parent == Some(*want) && args.is_empty() =>
            {
                Ok(Value::Variant(def))
            }
            (Value::Struct(def, fields), TypeKind::Res(Res::Def(want), args))
                if def == *want && args.is_empty() =>
            {
                Ok(Value::Struct(def, fields))
            }
            (
                Value::Array(items),
                TypeKind::Array(inner, _) | TypeKind::ArrayInfer(inner) | TypeKind::Slice(inner),
            ) => items
                .into_iter()
                .map(|item| self.coerce(item, inner))
                .collect::<Eval<_>>()
                .map(Value::Array),
            (Value::Tuple(items), TypeKind::Tuple(wants)) if items.len() == wants.len() => items
                .into_iter()
                .zip(wants)
                .map(|(item, want)| self.coerce(item, want))
                .collect::<Eval<_>>()
                .map(Value::Tuple),
            (Value::Unit, TypeKind::Tuple(wants)) if wants.is_empty() => Ok(Value::Unit),
            _ => Err(Stop::Fail),
        }
    }

    fn cast(&self, value: &Value, want: PrimTy) -> Eval<Value> {
        let value = match *value {
            Value::Int(value, _) => value,
            Value::Bool(value) => i128::from(value),
            Value::Char(value) => i128::from(u32::from(value)),
            _ => return Err(Stop::Fail),
        };
        let (min, max) = self.bounds(want)?;
        if self.width(want)? == 128 {
            // The same bits, sign-extended from a signed type.
            return Ok(Value::Int(value, want));
        }
        let span = max - min + 1;
        Ok(Value::Int(
            value.wrapping_sub(min).rem_euclid(span) + min,
            want,
        ))
    }

    /// `value` cast to `want`, whatever its type.
    fn wrap(&self, value: i128, want: PrimTy) -> Eval<Value> {
        self.cast(&Value::Int(value, want), want)
    }

    fn usize(value: i128) -> Value {
        Value::Int(value, USIZE)
    }

    /// The integer literal `expr`, if it is one.
    fn literal(&self, expr: &HirExpr, negate: bool) -> Option<Eval<Value>> {
        let ExprKind::Lit(lit @ (Lit::Int { value, suffix } | Lit::NegInt { value, suffix })) =
            &expr.kind
        else {
            return None;
        };
        let ty = match suffix {
            Some(suffix) => PrimTy::from_name(suffix.as_str()),
            None => self.literals.get(&std::ptr::from_ref(expr)).copied(),
        };
        if ty.is_some_and(wide) && !negate && matches!(lit, Lit::Int { .. }) {
            return Some(Ok(Value::Int(*value as i128, ty?)));
        }
        let value = i128::try_from(*value).ok();
        let value = if matches!(lit, Lit::NegInt { .. }) == negate {
            value
        } else {
            value.map(|value| -value)
        };
        Some(ty.ok_or(Stop::Fail).and_then(|ty| self.fit(value, ty)))
    }

    /// The value of `expr`, a length or const argument: a body of its own.
    fn root(&mut self, expr: &HirExpr, want: PrimTy) -> Eval<Value> {
        let locals = std::mem::take(&mut self.frame.locals);
        let this = self.frame.this.take();
        let fits =
            plain(expr) && (!self.inferred.insert(expr) || self.infer(expr, &[], Want::Prim(want)));
        let value = if fits {
            self.expr(expr)
        } else {
            Err(Stop::Fail)
        };
        self.frame.locals = locals;
        self.frame.this = this;
        // Nothing leaves it but its value.
        let value = value.map_err(|_| Stop::Fail)?;
        self.coerce_prim(value, want)
    }

    // ---- expressions --------------------------------------------------------

    fn expr(&mut self, expr: &HirExpr) -> Eval<Value> {
        self.step()?;
        self.depth += 1;
        let value = self.kind(expr);
        self.depth -= 1;
        value
    }

    fn exprs(&mut self, exprs: &[HirExpr]) -> Eval<Vec<Value>> {
        exprs.iter().map(|expr| self.expr(expr)).collect()
    }

    fn local(&mut self, local: LocalId) -> Eval<Value> {
        let weight = self.frame.locals.get(&local).map_or(1, Value::weight);
        self.charge(weight)?;
        self.frame.locals.get(&local).cloned().ok_or(Stop::Fail)
    }

    fn kind(&mut self, expr: &HirExpr) -> Eval<Value> {
        if let Some(value) = self.literal(expr, false) {
            return value;
        }
        match &expr.kind {
            ExprKind::Lit(Lit::Bool(value)) => Ok(Value::Bool(*value)),
            ExprKind::Lit(Lit::Char(value)) => Ok(Value::Char(*value)),
            ExprKind::Res(Res::Local(local), None) => self.local(*local),
            ExprKind::Res(Res::SelfValue, None) => {
                let this = self.frame.this.ok_or(Stop::Fail)?;
                self.local(this)
            }
            // Whatever its enum's arguments, or an alias's.
            ExprKind::Res(Res::Def(def), _)
                if self.ctxt.pkg().def(*def).kind == DefKind::Variant =>
            {
                Ok(Value::Variant(*def))
            }
            // The resolver's own impl may not be the one that applies at the
            // written type (typeck's `pick_const` does the same in expressions).
            ExprKind::Res(Res::Def(def), args) if self.open_impl(*def, args) => {
                let picked = self.picked_const(*def, args.as_deref().unwrap_or_default());
                self.item(picked.ok_or(Stop::Fail)?)
            }
            ExprKind::Res(Res::Def(def), args) if bare(args) => match self.frame.consts.get(def) {
                Some(value) => Ok(value.clone()),
                None => self.item(*def),
            },
            ExprKind::Unary(UnOp::Neg, inner) => {
                let literal = self.literal(inner, true);
                let (value, ty) = match literal {
                    // `-128i8`
                    Some(value) => int(value?)?,
                    None => int(self.expr(inner)?)?,
                };
                if matches!(ty, PrimTy::Uint(_)) {
                    return Err(Stop::Fail);
                }
                if matches!(inner.kind, ExprKind::Lit(_)) {
                    return Ok(Value::Int(value, ty));
                }
                self.fit(value.checked_neg(), ty)
            }
            ExprKind::Unary(UnOp::Not, inner) => match self.expr(inner)? {
                Value::Bool(value) => Ok(Value::Bool(!value)),
                Value::Int(value, ty) => self.wrap(!value, ty),
                _ => Err(Stop::Fail),
            },
            ExprKind::Binary(BinOp::And, left, right) => Ok(Value::Bool(
                bool(self.expr(left)?)? && bool(self.expr(right)?)?,
            )),
            ExprKind::Binary(BinOp::Or, left, right) => Ok(Value::Bool(
                bool(self.expr(left)?)? || bool(self.expr(right)?)?,
            )),
            ExprKind::Binary(op, left, right) => {
                let left = self.expr(left)?;
                let right = self.expr(right)?;
                self.binary(*op, left, right)
            }
            ExprKind::Cast(inner, ty) => {
                let mut value = self.expr(inner)?;
                if let Value::Variant(def) = value {
                    value = self.discr(def)?;
                }
                self.cast(&value, self.prim(ty)?)
            }
            ExprKind::Ref(Mutability::Not, inner) | ExprKind::Deref(inner) => self.expr(inner),
            ExprKind::Tuple(items) if items.is_empty() => Ok(Value::Unit),
            ExprKind::Tuple(items) => self.exprs(items).map(Value::Tuple),
            ExprKind::Array(items) if items.len() <= ARRAY_LIMIT => {
                self.exprs(items).map(Value::Array)
            }
            ExprKind::ArrayRepeat(item, count) => {
                let item = self.expr(item)?;
                let (count, _) = int(self.root(count, USIZE)?)?;
                let count = usize::try_from(count).map_err(|_| Stop::Fail)?;
                if count > ARRAY_LIMIT {
                    return Err(Stop::Fail);
                }
                self.charge((count as u32).saturating_mul(item.weight()))?;
                Ok(Value::Array(vec![item; count]))
            }
            ExprKind::TupleField(base, index) => match self.expr(base)? {
                Value::Tuple(mut items) | Value::Struct(_, mut items)
                    if (*index as usize) < items.len() =>
                {
                    Ok(items.swap_remove(*index as usize))
                }
                _ => Err(Stop::Fail),
            },
            ExprKind::Field(base, name) => {
                let Value::Struct(def, mut fields) = self.expr(base)? else {
                    return Err(Stop::Fail);
                };
                let Some(ItemKind::Struct(data)) = self.ctxt.pkg().item(def) else {
                    return Err(Stop::Fail);
                };
                let index = (data.fields.iter()).position(|field| field.name == name.name);
                Ok(fields.swap_remove(index.ok_or(Stop::Fail)?))
            }
            ExprKind::Index(base, index) => {
                let base = self.expr(base)?;
                let index = self.expr(index)?;
                let (index, _) = int(self.coerce_prim(index, USIZE)?)?;
                let index = usize::try_from(index).map_err(|_| Stop::Fail)?;
                match base {
                    Value::Array(mut items) if index < items.len() => Ok(items.swap_remove(index)),
                    _ => Err(Stop::Fail),
                }
            }
            ExprKind::StructLit(res, None, fields, None) => {
                let def = match res {
                    Res::Def(def) => *def,
                    Res::SelfTy => match &self.frame.self_ty.ok_or(Stop::Fail)?.kind {
                        TypeKind::Res(Res::Def(def), _) => *def,
                        _ => return Err(Stop::Fail),
                    },
                    _ => return Err(Stop::Fail),
                };
                let Some(ItemKind::Struct(data)) = self.ctxt.pkg().item(def) else {
                    return Err(Stop::Fail);
                };
                if !data.generics.params.is_empty() || fields.len() != data.fields.len() {
                    return Err(Stop::Fail);
                }
                // Evaluated as written, stored as declared.
                let mut values = FxHashMap::default();
                for (name, value) in fields {
                    values.insert(name.name, self.expr(value)?);
                }
                let mut out = Vec::with_capacity(data.fields.len());
                for field in &data.fields {
                    let value = values.remove(&field.name).ok_or(Stop::Fail)?;
                    out.push(self.coerce(value, &field.ty)?);
                }
                Ok(Value::Struct(def, out))
            }
            ExprKind::MethodCall(receiver, name, None, args) => {
                if args.is_empty() && name.name.as_str() == "len" {
                    if let Ok(len) = self.len(receiver) {
                        return Ok(Self::usize(len));
                    }
                }
                let receiver = self.expr(receiver)?;
                let def = self.method(&receiver, name.name)?;
                let mut values = vec![receiver];
                values.extend(self.exprs(args)?);
                self.call(def, None, values)
            }
            ExprKind::Call(callee, args) => match &callee.kind {
                ExprKind::Res(Res::Def(def), generics) => {
                    let args = self.exprs(args)?;
                    let (def, generics) = self
                        .picked_fn(*def, generics.as_deref())
                        .ok_or(Stop::Fail)?;
                    self.call(def, Some(generics), args)
                }
                _ => Err(Stop::Fail),
            },
            ExprKind::Block(block) => self.block(block),
            ExprKind::If(cond, then, otherwise) => {
                if bool(self.expr(cond)?)? {
                    self.block(then)
                } else if let Some(otherwise) = otherwise {
                    self.expr(otherwise)
                } else {
                    Ok(Value::Unit)
                }
            }
            ExprKind::Match(on, arms) => {
                let on = self.expr(on)?;
                for arm in arms {
                    if arm.guard.is_some() {
                        return Err(Stop::Fail);
                    }
                    if matches(&arm.pat, &on)? {
                        return self.block(&arm.body);
                    }
                }
                Err(Stop::Fail)
            }
            ExprKind::While(label, cond, body) => {
                let label = label.as_ref().map(|label| label.name);
                while bool(self.expr(cond)?)? {
                    if self.turn(label, body)?.is_some() {
                        break;
                    }
                }
                Ok(Value::Unit)
            }
            ExprKind::Loop(label, body) => {
                let label = label.as_ref().map(|label| label.name);
                loop {
                    self.step()?;
                    if let Some(value) = self.turn(label, body)? {
                        return Ok(value);
                    }
                }
            }
            ExprKind::For(label, pat, iter, body) => {
                let label = label.as_ref().map(|label| label.name);
                let ExprKind::Range(Some(start), Some(end), inclusive) = &iter.kind else {
                    return Err(Stop::Fail);
                };
                let (start, start_ty) = int(self.expr(start)?)?;
                let (end, end_ty) = int(self.expr(end)?)?;
                if start_ty != end_ty {
                    return Err(Stop::Fail);
                }
                let mut at = start;
                while order(at, end, start_ty).is_lt() || (*inclusive && at == end) {
                    self.step()?;
                    match &pat.kind {
                        PatKind::Wild => {}
                        PatKind::Bind(ByRef::No, _, local, None) => {
                            self.frame.locals.insert(*local, Value::Int(at, start_ty));
                        }
                        _ => return Err(Stop::Fail),
                    }
                    if self.turn(label, body)?.is_some() {
                        break;
                    }
                    if at == end {
                        break;
                    }
                    at = at.wrapping_add(1);
                }
                Ok(Value::Unit)
            }
            ExprKind::Break(label, value) => {
                let value = match value {
                    Some(value) => self.expr(value)?,
                    None => Value::Unit,
                };
                Err(Stop::Break(label.as_ref().map(|label| label.name), value))
            }
            ExprKind::Continue(label) => {
                Err(Stop::Continue(label.as_ref().map(|label| label.name)))
            }
            ExprKind::Return(Some(value)) => Err(Stop::Return(self.expr(value)?)),
            ExprKind::Assign(op, place, value) => {
                let ExprKind::Res(Res::Local(local), None) = &place.kind else {
                    return Err(Stop::Fail);
                };
                let mut value = self.expr(value)?;
                // No entry: a binding declared without a value.
                if let Some(old) = self.frame.locals.get(local).cloned() {
                    value = match binop(*op) {
                        Some(op) => self.binary(op, old, value)?,
                        None => match old {
                            Value::Int(_, ty) => self.coerce_prim(value, ty)?,
                            _ => value,
                        },
                    };
                } else if binop(*op).is_some() {
                    return Err(Stop::Fail);
                }
                self.frame.locals.insert(*local, value);
                Ok(Value::Unit)
            }
            _ => Err(Stop::Fail),
        }
    }

    /// One turn of the loop `label`: a value to leave with, or `None`.
    fn turn(&mut self, label: Option<Symbol>, body: &HirBlock) -> Eval<Option<Value>> {
        let mine = |target: Option<Symbol>| target.is_none() || target == label;
        match self.block(body) {
            Ok(_) => Ok(None),
            Err(Stop::Continue(target)) if mine(target) => Ok(None),
            Err(Stop::Break(target, value)) if mine(target) => Ok(Some(value)),
            Err(stop) => Err(stop),
        }
    }

    fn binary(&self, op: BinOp, left: Value, right: Value) -> Eval<Value> {
        if let (&Value::Bool(a), &Value::Bool(b)) = (&left, &right) {
            return Ok(Value::Bool(match op {
                BinOp::Eq => a == b,
                BinOp::Ne | BinOp::BitXor => a != b,
                BinOp::BitAnd => a && b,
                BinOp::BitOr => a || b,
                _ => return Err(Stop::Fail),
            }));
        }
        let ((a, a_ty), (b, b_ty)) = (int(left)?, int(right)?);
        if let BinOp::Shl | BinOp::Shr = op {
            let width = self.width(a_ty)?;
            let bits = u32::try_from(b).ok().filter(|&bits| bits < width);
            let bits = bits.ok_or(Stop::Fail)?;
            if op == BinOp::Shr {
                let value = if wide(a_ty) {
                    (a as u128 >> bits) as i128
                } else {
                    a >> bits
                };
                return Ok(Value::Int(value, a_ty));
            }
            // Bits shifted out are lost, as at run time.
            return self.wrap(a << bits, a_ty);
        }
        if a_ty != b_ty {
            return Err(Stop::Fail);
        }
        let order = order(a, b, a_ty);
        let compared = match op {
            BinOp::Eq => Some(order.is_eq()),
            BinOp::Ne => Some(order.is_ne()),
            BinOp::Lt => Some(order.is_lt()),
            BinOp::Le => Some(order.is_le()),
            BinOp::Gt => Some(order.is_gt()),
            BinOp::Ge => Some(order.is_ge()),
            _ => None,
        };
        if let Some(value) = compared {
            return Ok(Value::Bool(value));
        }
        if wide(a_ty) {
            let (a, b) = (a as u128, b as u128);
            let value = match op {
                BinOp::Add => a.checked_add(b),
                BinOp::Sub => a.checked_sub(b),
                BinOp::Mul => a.checked_mul(b),
                BinOp::Div => a.checked_div(b),
                BinOp::Rem => a.checked_rem(b),
                BinOp::BitAnd => Some(a & b),
                BinOp::BitOr => Some(a | b),
                BinOp::BitXor => Some(a ^ b),
                _ => None,
            };
            return value
                .map(|value| Value::Int(value as i128, a_ty))
                .ok_or(Stop::Fail);
        }
        let value = match op {
            BinOp::Add => a.checked_add(b),
            BinOp::Sub => a.checked_sub(b),
            BinOp::Mul => a.checked_mul(b),
            BinOp::Div => a.checked_div(b),
            BinOp::Rem => {
                // `MIN % -1` overflows as `MIN / -1` does.
                self.fit(a.checked_div(b), a_ty)?;
                a.checked_rem(b)
            }
            BinOp::BitAnd => Some(a & b),
            BinOp::BitOr => Some(a | b),
            BinOp::BitXor => Some(a ^ b),
            _ => return Err(Stop::Fail),
        };
        self.fit(value, a_ty)
    }

    // ---- items --------------------------------------------------------------

    /// Whether the path to `def`, a const of an impl or trait, may mean another impl's.
    fn open_impl(&self, def: DefId, args: &Option<Vec<HirType>>) -> bool {
        let pkg = self.ctxt.pkg();
        let data = pkg.def(def);
        let (Some(args), Some(parent)) = (args.as_deref(), data.parent) else {
            return false;
        };
        let through = (args.first()).is_some_and(|first| {
            matches!(first.kind, TypeKind::Qualifier(_) | TypeKind::QSelf(..))
        });
        let listed =
            (args.last()).is_some_and(|last| matches!(last.kind, TypeKind::Candidates(..)));
        data.kind == DefKind::AssocConst
            && match pkg.def(parent).kind {
                DefKind::Impl => through || listed,
                DefKind::Trait => through,
                _ => false,
            }
    }

    /// The type `Self` is inside `def`, an item of an impl.
    fn self_ty(&self, def: DefId) -> Option<&'a HirType> {
        let pkg = self.ctxt.pkg();
        match pkg.item(pkg.def(def).parent?) {
            Some(ItemKind::Impl(imp)) => Some(&imp.self_ty),
            _ => None,
        }
    }

    /// The fn that the path to `def` with `args` calls, and its own arguments: through
    /// `Self` the one of the impl that applies. `None` when that is not sure.
    fn picked_fn<'t>(
        &self,
        def: DefId,
        args: Option<&'t [HirType]>,
    ) -> Option<(DefId, &'t [HirType])> {
        let args = args.unwrap_or(&[]);
        let Some((TypeKind::Qualifier(through), own)) =
            args.split_first().map(|(first, own)| (&first.kind, own))
        else {
            return Some((def, args));
        };
        if !matches!(through.kind, TypeKind::Res(Res::SelfTy, _)) {
            return None;
        }
        let pkg = self.ctxt.pkg();
        let data = pkg.def(def);
        let imp = std::iter::successors(self.frame.owner, |&id| pkg.def(id).parent)
            .find(|&id| pkg.def(id).kind == DefKind::Impl)?;
        if data.parent == Some(imp) {
            return Some((def, own));
        }
        let Some(ItemKind::Impl(around)) = pkg.item(imp) else {
            return None;
        };
        let applies = |&item: &DefId| {
            let data = pkg.def(item);
            data.kind == DefKind::AssocFn
                && self.visible(item)
                && data.parent.is_some_and(|id| match pkg.item(id) {
                    Some(ItemKind::Impl(of)) => {
                        (self
                            .ctxt
                            .impl_applies(id, of, &around.self_ty, &self.around()))
                        .surely()
                    }
                    _ => false,
                })
        };
        let found = self
            .ctxt
            .written_items(data.name)
            .iter()
            .find(|item| applies(item))?;
        Some((*found, own))
    }

    /// The bounds of the items around.
    fn around(&self) -> Around<'a> {
        let pkg = self.ctxt.pkg();
        let items = std::iter::successors(self.frame.owner, |&id| pkg.def(id).parent);
        let items = items.filter_map(|id| {
            let clauses: &[_] = match pkg.item(id)? {
                ItemKind::Fn(of) | ItemKind::ExternFn(of) => &of.where_,
                ItemKind::Struct(of) => &of.where_,
                ItemKind::Enum(of) => &of.where_,
                ItemKind::Trait(of) => &of.where_,
                ItemKind::Impl(of) => &of.where_,
                _ => return None,
            };
            Some((id, clauses))
        });
        Around {
            items: items.collect(),
            all: true,
        }
    }

    /// Whether the body may name `item`: a private one is its module's.
    fn visible(&self, item: DefId) -> bool {
        let pkg = self.ctxt.pkg();
        let data = pkg.def(item);
        let module_of = |mut id: DefId| loop {
            let data = pkg.def(id);
            if data.kind == DefKind::Mod && !data.is_block() {
                return Some(id);
            }
            id = data.parent?;
        };
        let home = data.parent.and_then(module_of);
        let mut at = self.frame.owner.and_then(module_of);
        if data.vis == Vis::Package {
            return (self.frame.owner).is_none_or(|at| pkg.package_of(at) == pkg.package_of(item));
        }
        if data.vis != Vis::Private || home.is_none() {
            return true;
        }
        while let Some(module) = at {
            if Some(module) == home {
                return true;
            }
            at = pkg.def(module).parent.and_then(module_of);
        }
        false
    }

    /// The const that `def`'s name is at the type `args` writes: the one of the
    /// inherent impl that applies there, else of a trait's. `None` when
    /// more than one may be meant.
    fn picked_const(&self, def: DefId, args: &[HirType]) -> Option<DefId> {
        let pkg = self.ctxt.pkg();
        let data = pkg.def(def);
        let imp = data.parent?;
        let inside =
            std::iter::successors(self.frame.owner, |&id| pkg.def(id).parent).find_map(|id| {
                match pkg.item(id) {
                    Some(ItemKind::Impl(around)) => Some((id, around)),
                    _ => None,
                }
            });
        let of_trait = pkg.def(imp).kind == DefKind::Trait;
        let mut written = match (args.first().map(|arg| &arg.kind), pkg.item(imp)?) {
            // Of a trait with arguments, the type has more than one const.
            (Some(TypeKind::QSelf(_, of)), _) if !of.is_empty() => return None,
            // As the default of one.
            (Some(TypeKind::QSelf(..)), ItemKind::Trait(of)) if !of.generics.params.is_empty() => {
                return None
            }
            (Some(TypeKind::QSelf(ty, _)), _) => Cow::Borrowed(&**ty),
            (_, ItemKind::Impl(own)) => written_type(args, &own.self_ty),
            (Some(TypeKind::Qualifier(ty)), ItemKind::Trait(_)) => Cow::Borrowed(&**ty),
            _ => return None,
        };
        let child_of = |parent: DefId| {
            (pkg.children(parent).iter().copied()).find(|&child| {
                let item = pkg.def(child);
                item.kind == DefKind::AssocConst && item.name == data.name
            })
        };
        // `G::S` and `Alias::S` leave the arguments to inference.
        let open = has_hole(&written);
        if !of_trait && matches!(written.kind, TypeKind::Res(Res::SelfTy, _)) {
            let (id, around) = inside?;
            // In a trait's impl the resolver has matched the headers.
            if around.trait_ref.is_some() {
                return Some(def);
            }
            if let Some(own) = child_of(id) {
                return Some(own);
            }
        }
        if let Some((_, around)) = inside {
            written = Cow::Owned(put_self(&written, &around.self_ty));
        }
        let around = self.around();
        let fits = |imp: DefId| match pkg.item(imp) {
            Some(ItemKind::Impl(of)) => self.ctxt.impl_applies(imp, of, &written, &around),
            _ => Applies {
                header: Fit::No,
                sized: Fit::No,
                bounds: Fit::No,
            },
        };
        let may = |of: Applies| of.header.and(of.sized).and(of.bounds) != Fit::No;
        let mut found = Vec::new();
        let inherent = self.ctxt.written_items(data.name).iter();
        for &item in inherent.filter(|_| !of_trait) {
            if pkg.def(item).kind != DefKind::AssocConst || !self.visible(item) {
                continue;
            }
            let applies = fits(pkg.def(item).parent?);
            if applies.surely() {
                return Some(item);
            }
            if may(applies) {
                found.push((item, applies, around.composed()));
            }
        }
        let traits = match args.last().map(|arg| &arg.kind) {
            Some(TypeKind::Candidates(_, traits)) => traits,
            _ if of_trait => std::slice::from_ref(&imp),
            _ => &[],
        };
        for &trait_ in traits {
            // A bound says of which `Tr<X>` a parameter's const is.
            let several = matches!(pkg.item(trait_), Some(ItemKind::Trait(of))
                if !of.generics.params.is_empty());
            if several && self.ctxt.names_param(&written) {
                return None;
            }
            for &imp in self.ctxt.written_impls(trait_) {
                let applies = fits(imp);
                if may(applies) {
                    found.push((child_of(imp).or_else(|| child_of(trait_))?, applies, true));
                }
            }
        }
        // The only one left is meant, or the path is wrong, which its header tells. But a
        // type that names a parameter may have the const by a bound.
        match found[..] {
            [(only, applies, _)] if applies.surely() => Some(only),
            [(only, applies, given)]
                if (open || applies.header == Fit::Yes)
                    && !(given && self.ctxt.names_param(&written)) =>
            {
                Some(only)
            }
            _ => None,
        }
    }

    /// The value of the `const` `def`, at its declared type.
    fn item(&mut self, def: DefId) -> Eval<Value> {
        let ctxt = self.ctxt;
        let Some(ItemKind::Const(data)) = ctxt.pkg().item(def) else {
            return Err(Stop::Fail);
        };
        let value = data.value.as_ref().ok_or(Stop::Fail)?;
        let frame = Frame {
            owner: Some(def),
            self_ty: self.self_ty(def),
            ..Frame::default()
        };
        self.within(frame, |len| {
            if len.inferred.insert(value) {
                len.infer(value, &[], Want::Ty(&data.ty));
            }
            let value = len.expr(value)?;
            len.coerce(value, &data.ty)
        })
    }

    /// The discriminant of `variant`, whose enum `as` may read.
    fn discr(&mut self, variant: DefId) -> Eval<Value> {
        let pkg = self.ctxt.pkg();
        let adt = pkg.def(variant).parent.ok_or(Stop::Fail)?;
        let Some(ItemKind::Enum(data)) = pkg.item(adt) else {
            return Err(Stop::Fail);
        };
        let dataless = (data.variants.iter()).all(|variant| {
            variant.fields.is_empty()
                && (variant.discr.is_none() || variant.kind == shiba_hir::VariantKind::Unit)
        });
        let dropped = || {
            pkg.iter_defs().any(|(id, data)| {
                data.kind == DefKind::Impl
                    && matches!(pkg.item(id), Some(ItemKind::Impl(imp))
                        if matches!(imp.self_ty.kind, TypeKind::Res(Res::Def(of), _) if of == adt)
                            && (imp.trait_ref.as_ref())
                                .is_some_and(|of| self.ctxt.lang_name(of.trait_) == Some("Drop")))
            })
        };
        if !dataless || dropped() {
            return Err(Stop::Fail);
        }
        let at = (data.variants.iter()).position(|other| other.def_id == variant);
        let at = at.ok_or(Stop::Fail)?;
        let written = (data.variants[..=at].iter().enumerate().rev())
            .find_map(|(from, variant)| Some((from, variant.discr?)));
        let Some((from, def)) = written else {
            return Ok(Self::usize(at as i128));
        };
        let (value, ty) = int(self.item(def)?)?;
        self.fit(value.checked_add((at - from) as i128), ty)
    }

    /// `run` in `frame`; its `return` is its value.
    fn within(
        &mut self,
        frame: Frame<'a>,
        run: impl FnOnce(&mut Self) -> Eval<Value>,
    ) -> Eval<Value> {
        let outer = std::mem::replace(&mut self.frame, frame);
        let value = match run(self) {
            Err(Stop::Return(value)) => Ok(value),
            Err(Stop::Break(..) | Stop::Continue(_)) => Err(Stop::Fail),
            other => other,
        };
        self.frame = outer;
        value
    }

    /// The inherent method `name` of `receiver`'s type, if it has exactly one.
    fn method(&mut self, receiver: &Value, name: Symbol) -> Eval<DefId> {
        let res = match *receiver {
            Value::Int(_, ty) => Res::Prim(ty),
            Value::Struct(adt, _) => Res::Def(adt),
            Value::Variant(def) => Res::Def(self.ctxt.pkg().def(def).parent.ok_or(Stop::Fail)?),
            _ => return Err(Stop::Fail),
        };
        self.method_of(res, name).ok_or(Stop::Fail)
    }

    fn method_of(&mut self, res: Res, name: Symbol) -> Option<DefId> {
        if let Some(found) = self.methods.get(&(res, name)) {
            return *found;
        }
        let found = self.find_method(res, name);
        self.methods.insert((res, name), found);
        found
    }

    fn find_method(&self, res: Res, name: Symbol) -> Option<DefId> {
        let pkg = self.ctxt.pkg();
        let mut found = None;
        for (id, data) in pkg.iter_defs() {
            if data.kind != DefKind::Impl {
                continue;
            }
            let Some(ItemKind::Impl(imp)) = pkg.item(id) else {
                continue;
            };
            let TypeKind::Res(of, args) = &imp.self_ty.kind else {
                continue;
            };
            if *of != res || imp.trait_ref.is_some() || !args.is_empty() {
                continue;
            }
            let methods = pkg.children(id).iter().filter(|&&child| {
                let data = pkg.def(child);
                data.kind == DefKind::AssocFn && data.name == name
            });
            for &method in methods {
                if found.replace(method).is_some() {
                    return None;
                }
            }
        }
        found
    }

    /// The integer intrinsics std's `const fn`s are built on.
    fn intrinsic(&self, name: &str, args: Vec<Value>) -> Eval<Value> {
        let mut args = args
            .into_iter()
            .map(int)
            .collect::<Eval<Vec<_>>>()?
            .into_iter();
        let (a, ty) = args.next().ok_or(Stop::Fail)?;
        let wrap = |value: i128| self.wrap(value, ty);
        let width = self.width(ty)?;
        let bits = (a as u128) & (u128::MAX >> (128 - width));
        let count = |value: u32| Value::Int(value.into(), PrimTy::Uint(UintTy::U32));
        match name {
            "int_bitnot" => return wrap(!a),
            "int_count_ones" => return Ok(count(bits.count_ones())),
            "int_leading_zeros" => return Ok(count(bits.leading_zeros() - (128 - width))),
            "int_trailing_zeros" => return Ok(count(bits.trailing_zeros().min(width))),
            _ => {}
        }
        let (b, b_ty) = args.next().ok_or(Stop::Fail)?;
        let op = match name {
            "int_bitand" => BinOp::BitAnd,
            "int_bitor" => BinOp::BitOr,
            "int_bitxor" => BinOp::BitXor,
            "int_shl" => BinOp::Shl,
            "int_shr" => BinOp::Shr,
            "int_wrapping_add" => return wrap(a.wrapping_add(b)),
            "int_wrapping_sub" => return wrap(a.wrapping_sub(b)),
            "int_wrapping_mul" => return wrap(a.wrapping_mul(b)),
            "int_add_overflows" | "int_sub_overflows" | "int_mul_overflows" => {
                let op = match name {
                    "int_add_overflows" => BinOp::Add,
                    "int_sub_overflows" => BinOp::Sub,
                    _ => BinOp::Mul,
                };
                let value = self.binary(op, Value::Int(a, ty), Value::Int(b, ty));
                return Ok(Value::Bool(value.is_err()));
            }
            _ => return Err(Stop::Fail),
        };
        self.binary(op, Value::Int(a, ty), Value::Int(b, b_ty))
    }

    /// A call of a `const fn`. Its generic arguments, if it has any, are
    /// written out: nothing is inferred here.
    fn call(&mut self, def: DefId, generics: Option<&[HirType]>, args: Vec<Value>) -> Eval<Value> {
        self.step()?;
        let ctxt = self.ctxt;
        let pkg = ctxt.pkg();
        let generics = generics.unwrap_or(&[]);
        let Some(ItemKind::Fn(sig) | ItemKind::ExternFn(sig)) = pkg.item(def) else {
            return Err(Stop::Fail);
        };
        if (sig.abi).is_some_and(|abi| abi.as_str() == "shiba-intrinsic") {
            return match (pkg.def(def).name.as_str(), generics) {
                ("size_of", [ty]) => self.layout(ty).map(|(size, _)| Self::usize(size.into())),
                ("align_of", [ty]) => self.layout(ty).map(|(_, align)| Self::usize(align.into())),
                (name, _) => self.intrinsic(name, args),
            };
        }
        let body = self.ctxt.foreign_body(def).ok_or(Stop::Fail)?;
        if !sig.is_const
            || sig.is_unsafe
            || sig.abi.is_some()
            || sig.generics.params.len() != generics.len()
            || args.len() != body.params.len()
            || args.len() != sig.inputs.len()
        {
            return Err(Stop::Fail);
        }
        let mut frame = Frame {
            owner: Some(def),
            self_ty: self.self_ty(def),
            this: body.local_named(Symbol::intern("self")),
            ..Frame::default()
        };
        // Generic impls' parameters have no values here.
        if let Some(ItemKind::Impl(imp)) = pkg.def(def).parent.and_then(|at| pkg.item(at)) {
            if !imp.generics.params.is_empty() {
                return Err(Stop::Fail);
            }
        }
        for (param, arg) in sig.generics.params.iter().zip(generics) {
            if let Some(want) = param.const_ty {
                let TypeKind::Const(value) = &arg.kind else {
                    return Err(Stop::Fail);
                };
                let value = self.root(value, want)?;
                frame.consts.insert(param.def_id, value);
            } else if let Ok(layout) = self.layout(arg) {
                frame.sizes.insert(param.def_id, layout);
            }
        }
        let self_ty = frame.self_ty;
        self.within(frame, |len| {
            if len.inferred.insert(&raw const body.value) {
                let params: Vec<_> = (sig.inputs.iter().zip(&body.params))
                    .filter_map(|(ty, (_, pat))| match pat.kind {
                        PatKind::Bind(ByRef::No, _, local, None) => Some((local, ty)),
                        _ => None,
                    })
                    .collect();
                len.infer(&body.value, &params, Want::Ty(&sig.output));
            }
            for ((value, ty), (_, pat)) in args.into_iter().zip(&sig.inputs).zip(&body.params) {
                let PatKind::Bind(ByRef::No, _, local, None) = &pat.kind else {
                    return Err(Stop::Fail);
                };
                let value = len.coerce(value, ty)?;
                len.frame.locals.insert(*local, value);
            }
            let value = match len.expr(&body.value) {
                Ok(value) | Err(Stop::Return(value)) => value,
                Err(stop) => return Err(stop),
            };
            len.frame.self_ty = self_ty;
            len.coerce(value, &sig.output)
        })
    }

    /// The length of a `const` array, slice or string, or of a literal one,
    /// without its elements' values.
    fn len(&mut self, expr: &HirExpr) -> Eval<i128> {
        self.step()?;
        self.depth += 1;
        let ctxt = self.ctxt;
        let len = match &expr.kind {
            ExprKind::Lit(Lit::Str(text) | Lit::RawStr(text)) => Ok(text.len() as i128),
            ExprKind::Lit(Lit::ByteStr(bytes)) => Ok(bytes.len() as i128),
            ExprKind::Array(items) => Ok(items.len() as i128),
            ExprKind::ArrayRepeat(_, count) => self
                .root(count, USIZE)
                .and_then(int)
                .map(|(count, _)| count),
            ExprKind::Ref(Mutability::Not, inner) => self.len(inner),
            ExprKind::Res(Res::Local(local), None) => match self.frame.locals.get(local) {
                Some(Value::Array(items)) => Ok(items.len() as i128),
                _ => Err(Stop::Fail),
            },
            ExprKind::Res(Res::Def(def), args) if bare(args) => match ctxt.pkg().item(*def) {
                Some(ItemKind::Const(data)) if sequence(&data.ty) => match &data.value {
                    Some(value) => self.len(value),
                    None => Err(Stop::Fail),
                },
                _ => Err(Stop::Fail),
            },
            _ => Err(Stop::Fail),
        };
        self.depth -= 1;
        len
    }

    fn block(&mut self, block: &HirBlock) -> Eval<Value> {
        for stmt in &block.stmts {
            match &stmt.kind {
                StmtKind::Let(pat, ty, value) => {
                    let PatKind::Bind(ByRef::No, _, local, None) = &pat.kind else {
                        return Err(Stop::Fail);
                    };
                    let Some(value) = value else {
                        self.frame.locals.remove(local);
                        continue;
                    };
                    let mut value = self.expr(value)?;
                    if let Some(ty) = ty {
                        value = self.coerce(value, ty)?;
                    }
                    self.frame.locals.insert(*local, value);
                }
                StmtKind::Expr(expr) => {
                    self.expr(expr)?;
                }
                StmtKind::Item(_) => {}
            }
        }
        match &block.tail {
            Some(tail) => self.expr(tail),
            None => Ok(Value::Unit),
        }
    }
}

fn matches(pat: &HirPat, on: &Value) -> Eval<bool> {
    match &pat.kind {
        PatKind::Wild => Ok(true),
        PatKind::Lit(Lit::Int { value, .. }) => Ok(match on {
            Value::Int(on, ty) if wide(*ty) => *on as u128 == *value,
            Value::Int(on, _) => i128::try_from(*value) == Ok(*on),
            _ => false,
        }),
        PatKind::Lit(Lit::NegInt { value, .. }) => Ok(i128::try_from(*value)
            .is_ok_and(|value| matches!(on, Value::Int(on, _) if *on == -value))),
        PatKind::Lit(Lit::Bool(value)) => Ok(*on == Value::Bool(*value)),
        PatKind::Or(pats) => {
            for pat in pats {
                if matches(pat, on)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Err(Stop::Fail),
    }
}

/// Whether `ty` is an array, or a reference to a slice, array or `str`: a
/// type whose `len` is std's.
fn sequence(ty: &HirType) -> bool {
    match &ty.kind {
        TypeKind::Array(..) | TypeKind::ArrayInfer(_) | TypeKind::Slice(_) => true,
        TypeKind::Res(Res::Prim(PrimTy::Str), _) => true,
        TypeKind::Ref(_, _, inner) => sequence(inner),
        _ => false,
    }
}

/// The type that a const's path with `args` goes through; `own` is the type of
/// the impl that the resolver found the const in.
fn written_type<'t>(args: &'t [HirType], own: &'t HirType) -> Cow<'t, HirType> {
    if let Some(TypeKind::Qualifier(inner)) = args.first().map(|arg| &arg.kind) {
        return Cow::Borrowed(inner);
    }
    // The resolver's trait list is no argument.
    let (alias, args) = match args {
        [rest @ .., last] if matches!(last.kind, TypeKind::Candidates(..)) => {
            (Some(&last.kind), rest)
        }
        _ => (None, args),
    };
    if let Some(TypeKind::Candidates(Some(written), _)) = alias {
        return Cow::Borrowed(written);
    }
    match &own.kind {
        TypeKind::Res(head @ Res::Def(_), of) => {
            let holes = || {
                let types = (of.iter()).filter(|arg| !matches!(arg.kind, TypeKind::Lifetime(_)));
                types.map(|arg| HirType {
                    kind: TypeKind::Infer,
                    ..arg.clone()
                })
            };
            let args = if args.is_empty() {
                holes().collect()
            } else {
                args.to_vec()
            };
            Cow::Owned(HirType {
                kind: TypeKind::Res(*head, args),
                ..own.clone()
            })
        }
        _ => Cow::Borrowed(own),
    }
}

/// Whether part of `ty` is left to inference.
fn has_hole(ty: &HirType) -> bool {
    match &ty.kind {
        TypeKind::Infer => true,
        TypeKind::Res(_, args) | TypeKind::Tuple(args) => args.iter().any(has_hole),
        TypeKind::Ref(_, _, ty)
        | TypeKind::Ptr(_, ty)
        | TypeKind::Array(ty, _)
        | TypeKind::ArrayInfer(ty)
        | TypeKind::Slice(ty) => has_hole(ty),
        _ => false,
    }
}

fn binop(op: AssignOp) -> Option<BinOp> {
    Some(match op {
        AssignOp::Assign => return None,
        AssignOp::AddAssign => BinOp::Add,
        AssignOp::SubAssign => BinOp::Sub,
        AssignOp::MulAssign => BinOp::Mul,
        AssignOp::DivAssign => BinOp::Div,
        AssignOp::RemAssign => BinOp::Rem,
        AssignOp::BitAndAssign => BinOp::BitAnd,
        AssignOp::BitOrAssign => BinOp::BitOr,
        AssignOp::BitXorAssign => BinOp::BitXor,
        AssignOp::ShlAssign => BinOp::Shl,
        AssignOp::ShrAssign => BinOp::Shr,
    })
}
