//! The types of the integer literals of one body, as inference gives them:
//! what the value of `x << 1` is depends on the type `x` gets later.
//!
//! What is not understood gives no type to the literals it could constrain
//! (they are *open*), and a literal without one has no value. A literal
//! nothing constrains is an `i64`.

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::{AssignOp, BinOp, ByRef, Lit, Symbol, UnOp};
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{
    DefId, DefKind, ExprKind, FloatTy, HirBlock, HirExpr, HirPat, HirType, IntTy, ItemKind,
    LocalId, PatKind, PrimTy, Res, StmtKind, TypeKind, UintTy,
};

use super::{binop, Len, USIZE};

const BOOL: Ty = Ty::Prim(PrimTy::Bool);
const I64: PrimTy = PrimTy::Int(IntTy::I64);

/// The deepest expression looked into.
const DEPTH_LIMIT: u32 = 300;

#[derive(Clone)]
enum Ty {
    Var(usize),
    Prim(PrimTy),
    Ref(Box<Ty>),
    /// An array or a slice.
    Seq(Box<Ty>),
    Tuple(Vec<Ty>),
    /// A struct that is not generic.
    Adt(DefId),
}

#[derive(Clone)]
enum Var {
    To(Ty),
    Free { int: bool, open: bool },
}

struct Infer<'l, 'a, 'pkg> {
    len: &'l mut Len<'a, 'pkg>,
    vars: Vec<Var>,
    locals: FxHashMap<LocalId, Ty>,
    /// The locals bound once, with a value.
    fixed: FxHashSet<LocalId>,
    literals: Vec<(*const HirExpr, Ty)>,
    /// What each enclosing loop's `break` gives.
    loops: Vec<(Option<Symbol>, Ty)>,
    output: Ty,
    /// What an item's generic parameters stand for, while its type is read.
    params: FxHashMap<DefId, Ty>,
    depth: u32,
    /// Not a program: two types do not meet, or a name is private.
    failed: bool,
}

/// What `expr` and the bodies in it name.
#[derive(Default)]
struct Names(Vec<LocalId>);

impl<'hir> Visitor<'hir> for Names {
    fn walk_expr(&mut self, expr: &'hir HirExpr) {
        if let ExprKind::Res(Res::Local(local), _) = &expr.kind {
            self.0.push(*local);
        }
        walk::expr(self, expr);
    }
}

impl Len<'_, '_> {
    /// Type the literals of `expr`, a body of its own whose locals are
    /// `params`. Whether nothing in it is seen to be wrong.
    pub(super) fn infer(
        &mut self,
        expr: &HirExpr,
        params: &[(LocalId, &HirType)],
        want: Want<'_>,
    ) -> bool {
        let mut infer = Infer {
            len: self,
            vars: Vec::new(),
            locals: FxHashMap::default(),
            fixed: FxHashSet::default(),
            literals: Vec::new(),
            loops: Vec::new(),
            output: BOOL,
            params: FxHashMap::default(),
            depth: 0,
            failed: false,
        };
        for &(local, ty) in params {
            let ty = infer.lower(ty, 0);
            infer.locals.insert(local, ty);
        }
        infer.output = match want {
            Want::Prim(prim) => Ty::Prim(prim),
            Want::Ty(ty) => infer.lower(ty, 0),
        };
        let ty = infer.expr(expr);
        let output = infer.output.clone();
        if !matches!(output, Ty::Prim(PrimTy::Unit)) {
            infer.unify(&output, &ty);
        }
        let literals = std::mem::take(&mut infer.literals);
        for (at, ty) in literals {
            let ty = match infer.shallow(&ty) {
                Ty::Prim(prim) => Some(prim),
                Ty::Var(var) => match infer.vars[var] {
                    Var::Free { open: false, .. } => Some(I64),
                    _ => None,
                },
                _ => None,
            };
            if let Some(ty) = ty {
                infer.len.literals.insert(at, ty);
            }
        }
        !infer.failed
    }
}

/// What a body's value must be.
#[derive(Clone, Copy)]
pub(super) enum Want<'t> {
    Prim(PrimTy),
    Ty(&'t HirType),
}

impl Infer<'_, '_, '_> {
    // ---- types ------------------------------------------------------------

    fn fresh(&mut self, int: bool, open: bool) -> Ty {
        self.vars.push(Var::Free { int, open });
        Ty::Var(self.vars.len() - 1)
    }

    fn var(&mut self) -> Ty {
        self.fresh(false, false)
    }

    /// A type not known here.
    fn unknown(&mut self) -> Ty {
        self.fresh(false, true)
    }

    fn shallow(&self, ty: &Ty) -> Ty {
        let mut ty = ty;
        while let Ty::Var(var) = ty {
            match &self.vars[*var] {
                Var::To(to) => ty = to,
                Var::Free { .. } => break,
            }
        }
        ty.clone()
    }

    /// `ty` behind its references.
    fn peeled(&self, ty: &Ty) -> Ty {
        let mut ty = self.shallow(ty);
        while let Ty::Ref(inner) = ty {
            ty = self.shallow(&inner);
        }
        ty
    }

    /// Something unseen may constrain `ty`.
    fn open(&mut self, ty: &Ty) {
        match self.shallow(ty) {
            Ty::Var(var) => {
                if let Var::Free { open, .. } = &mut self.vars[var] {
                    *open = true;
                }
            }
            Ty::Ref(inner) | Ty::Seq(inner) => self.open(&inner),
            Ty::Tuple(items) => items.iter().for_each(|item| self.open(item)),
            Ty::Prim(_) | Ty::Adt(_) => {}
        }
    }

    fn occurs(&self, var: usize, ty: &Ty) -> bool {
        match self.shallow(ty) {
            Ty::Var(other) => var == other,
            Ty::Ref(inner) | Ty::Seq(inner) => self.occurs(var, &inner),
            Ty::Tuple(items) => items.iter().any(|item| self.occurs(var, item)),
            Ty::Prim(_) | Ty::Adt(_) => false,
        }
    }

    fn unify(&mut self, a: &Ty, b: &Ty) {
        let (a, b) = (self.shallow(a), self.shallow(b));
        match (&a, &b) {
            (Ty::Prim(PrimTy::Never), _) | (_, Ty::Prim(PrimTy::Never)) => {}
            (&Ty::Var(x), &Ty::Var(y)) if x == y => {}
            (&Ty::Var(x), other) | (other, &Ty::Var(x)) => {
                let Var::Free { int, open } = self.vars[x] else {
                    return;
                };
                if let Ty::Var(y) = *other {
                    if let Var::Free { int: i, open: o } = &mut self.vars[y] {
                        *i |= int;
                        *o |= open;
                    }
                } else {
                    let integer = matches!(other, Ty::Prim(PrimTy::Int(_) | PrimTy::Uint(_)));
                    if (int && !integer) || self.occurs(x, other) {
                        return self.mismatch(&a, &b);
                    }
                    if open {
                        self.open(other);
                    }
                }
                self.vars[x] = Var::To(other.clone());
            }
            (Ty::Prim(x), Ty::Prim(y)) if x == y => {}
            (Ty::Adt(x), Ty::Adt(y)) if x == y => {}
            (Ty::Ref(x), Ty::Ref(y)) | (Ty::Seq(x), Ty::Seq(y)) => self.unify(x, y),
            (Ty::Tuple(x), Ty::Tuple(y)) if x.len() == y.len() => {
                for (x, y) in x.iter().zip(y) {
                    self.unify(x, y);
                }
            }
            _ => self.mismatch(&a, &b),
        }
    }

    /// Only a coercion not known here can make two types meet that differ.
    fn mismatch(&mut self, a: &Ty, b: &Ty) {
        self.failed = true;
        self.open(a);
        self.open(b);
    }

    /// The type `ty` is where it is written.
    fn lower(&mut self, ty: &HirType, depth: u32) -> Ty {
        if depth > 32 {
            return self.unknown();
        }
        let Ok(ty) = self.len.resolve(ty) else {
            return self.unknown();
        };
        match &ty.kind {
            TypeKind::Res(Res::Prim(prim), args) if args.is_empty() => Ty::Prim(*prim),
            TypeKind::Never => Ty::Prim(PrimTy::Never),
            TypeKind::Ref(_, _, inner) => Ty::Ref(Box::new(self.lower(inner, depth + 1))),
            TypeKind::Array(inner, _) | TypeKind::ArrayInfer(inner) | TypeKind::Slice(inner) => {
                Ty::Seq(Box::new(self.lower(inner, depth + 1)))
            }
            TypeKind::Tuple(items) if items.is_empty() => Ty::Prim(PrimTy::Unit),
            TypeKind::Tuple(items) => {
                Ty::Tuple(items.iter().map(|ty| self.lower(ty, depth + 1)).collect())
            }
            TypeKind::Res(Res::Def(def), args) if args.is_empty() => {
                if let Some(ty) = self.params.get(def) {
                    return ty.clone();
                }
                match self.len.ctxt.pkg().item(*def) {
                    Some(ItemKind::Struct(data)) if data.generics.is_empty() => Ty::Adt(*def),
                    _ => self.unknown(),
                }
            }
            TypeKind::Infer => self.var(),
            _ => self.unknown(),
        }
    }

    /// `ty` as written in the item `def`.
    fn lower_in(&mut self, def: DefId, ty: &HirType) -> Ty {
        let self_ty = self.len.self_ty(def);
        let outer = std::mem::replace(&mut self.len.frame.self_ty, self_ty);
        let ty = self.lower(ty, 0);
        self.len.frame.self_ty = outer;
        ty
    }

    // ---- expressions --------------------------------------------------------

    fn expr(&mut self, expr: &HirExpr) -> Ty {
        if self.depth > DEPTH_LIMIT {
            return self.opaque(expr);
        }
        self.depth += 1;
        let ty = self.kind(expr);
        self.depth -= 1;
        ty
    }

    /// `expr` is not understood: what it names may be constrained there.
    fn opaque(&mut self, expr: &HirExpr) -> Ty {
        let mut names = Names::default();
        names.walk_expr(expr);
        for local in names.0 {
            if let Some(ty) = self.locals.get(&local).cloned() {
                self.open(&ty);
            }
        }
        let output = self.output.clone();
        self.open(&output);
        for (_, ty) in self.loops.clone() {
            self.open(&ty);
        }
        self.unknown()
    }

    /// `expr`, which something not known here constrains.
    fn opened(&mut self, expr: &HirExpr) {
        let ty = self.expr(expr);
        self.open(&ty);
    }

    fn all_opened(&mut self, exprs: &[HirExpr]) -> Ty {
        for expr in exprs {
            self.opened(expr);
        }
        self.unknown()
    }

    fn expect(&mut self, expr: &HirExpr, want: &Ty) {
        let ty = self.expr(expr);
        self.unify(want, &ty);
    }

    /// The type two branches meet at.
    fn join(&mut self, a: Ty, b: &Ty) -> Ty {
        if let Ty::Prim(PrimTy::Never) = self.shallow(&a) {
            return b.clone();
        }
        self.unify(&a, b);
        a
    }

    fn integer(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Prim(PrimTy::Int(_) | PrimTy::Uint(_)) => true,
            Ty::Var(var) => matches!(self.vars[*var], Var::Free { int: true, .. }),
            _ => false,
        }
    }

    fn kind(&mut self, expr: &HirExpr) -> Ty {
        match &expr.kind {
            ExprKind::Lit(Lit::Int { suffix, .. } | Lit::NegInt { suffix, .. }) => {
                if let Some(suffix) = suffix {
                    match PrimTy::from_name(suffix.as_str()) {
                        Some(prim) => Ty::Prim(prim),
                        None => self.unknown(),
                    }
                } else {
                    let ty = self.fresh(true, false);
                    self.literals.push((expr, ty.clone()));
                    ty
                }
            }
            ExprKind::Lit(Lit::Bool(_)) => BOOL,
            ExprKind::Lit(Lit::Char(_)) => Ty::Prim(PrimTy::Char),
            ExprKind::Lit(Lit::Str(_) | Lit::RawStr(_)) => Ty::Ref(Box::new(Ty::Prim(PrimTy::Str))),
            ExprKind::Lit(Lit::ByteStr(_)) => Ty::Ref(Box::new(Ty::Seq(Box::new(Ty::Prim(
                PrimTy::Uint(UintTy::U8),
            ))))),
            ExprKind::Res(Res::Local(local), None) => match self.locals.get(local) {
                Some(ty) => ty.clone(),
                None => self.unknown(),
            },
            ExprKind::Res(Res::SelfValue, None) => {
                let this = self.len.frame.this;
                match this.and_then(|this| self.locals.get(&this)) {
                    Some(ty) => ty.clone(),
                    None => self.unknown(),
                }
            }
            ExprKind::Res(Res::Def(def), None) => {
                let ctxt = self.len.ctxt;
                if ctxt.pkg().def(*def).kind == DefKind::ConstParam {
                    return Ty::Prim(crate::lower::const_param_prim(ctxt, *def));
                }
                match ctxt.pkg().item(*def) {
                    Some(ItemKind::Const(data)) => self.lower_in(*def, &data.ty),
                    Some(ItemKind::Static(data)) => self.lower_in(*def, &data.ty),
                    _ => self.unknown(),
                }
            }
            ExprKind::Unary(op, inner) => {
                let ty = self.expr(inner);
                let ty = self.peeled(&ty);
                match (op, &ty) {
                    (UnOp::Not, Ty::Prim(PrimTy::Bool))
                    | (UnOp::Neg, Ty::Prim(PrimTy::Float(_))) => ty,
                    _ if self.integer(&ty) => ty,
                    _ => {
                        self.open(&ty);
                        self.unknown()
                    }
                }
            }
            ExprKind::Binary(op, left, right) => {
                let left = self.expr(left);
                let right = self.expr(right);
                self.binary(*op, &left, &right)
            }
            ExprKind::Cast(inner, ty) => {
                let from = self.expr(inner);
                let to = self.lower(ty, 0);
                match to {
                    // Only a `u8` casts to a `char`.
                    Ty::Prim(PrimTy::Char) if self.integer(&self.shallow(&from)) => {
                        self.unify(&from, &Ty::Prim(PrimTy::Uint(UintTy::U8)));
                    }
                    Ty::Prim(_) if self.integer(&self.shallow(&from)) => {}
                    _ => self.open(&from),
                }
                to
            }
            ExprKind::Ref(_, inner) => Ty::Ref(Box::new(self.expr(inner))),
            ExprKind::Deref(inner) => {
                let ty = self.expr(inner);
                match self.shallow(&ty) {
                    Ty::Ref(inner) => *inner,
                    ty => {
                        self.failed |= self.integer(&ty);
                        self.open(&ty);
                        self.unknown()
                    }
                }
            }
            ExprKind::Tuple(items) if items.is_empty() => Ty::Prim(PrimTy::Unit),
            ExprKind::Tuple(items) => Ty::Tuple(items.iter().map(|item| self.expr(item)).collect()),
            ExprKind::Array(items) => {
                let elem = self.var();
                for item in items {
                    self.expect(item, &elem);
                }
                Ty::Seq(Box::new(elem))
            }
            // The count is a body of its own.
            ExprKind::ArrayRepeat(item, _) => Ty::Seq(Box::new(self.expr(item))),
            ExprKind::TupleField(base, index) => {
                let base = self.expr(base);
                let field = match self.peeled(&base) {
                    Ty::Tuple(items) => items.get(*index as usize).cloned(),
                    Ty::Adt(def) => self.field(def, |at, _| at == *index as usize),
                    _ => None,
                };
                self.known(field, &base)
            }
            ExprKind::Field(base, name) => {
                let base = self.expr(base);
                let field = match self.peeled(&base) {
                    Ty::Adt(def) => self.field(def, |_, field| field == name.name),
                    _ => None,
                };
                self.known(field, &base)
            }
            ExprKind::Index(base, index) => {
                let base = self.expr(base);
                let index = self.expr(index);
                let at = self.shallow(&index);
                let item = match self.peeled(&base) {
                    Ty::Seq(item) if self.integer(&at) => {
                        self.unify(&at, &Ty::Prim(USIZE));
                        Some(*item)
                    }
                    _ => {
                        self.open(&at);
                        None
                    }
                };
                self.known(item, &base)
            }
            ExprKind::StructLit(res, None, fields, None) => {
                let ty = match res {
                    Res::Def(def) => match self.len.ctxt.pkg().item(*def) {
                        Some(ItemKind::Struct(data)) if data.generics.is_empty() => Ty::Adt(*def),
                        _ => self.unknown(),
                    },
                    _ => match self.len.frame.self_ty {
                        Some(ty) => self.lower(ty, 0),
                        None => self.unknown(),
                    },
                };
                for (name, value) in fields {
                    let value = self.expr(value);
                    let want = match &ty {
                        Ty::Adt(def) => self.field(*def, |_, field| field == name.name),
                        _ => None,
                    };
                    match want {
                        Some(want) => self.unify(&want, &value),
                        None => self.open(&value),
                    }
                }
                ty
            }
            ExprKind::MethodCall(receiver, name, None, args) => {
                let receiver = self.expr(receiver);
                let on = self.peeled(&receiver);
                if args.is_empty() && name.name.as_str() == "len" {
                    if let Ty::Seq(_) | Ty::Prim(PrimTy::Str) = on {
                        return Ty::Prim(USIZE);
                    }
                }
                let res = match on {
                    Ty::Prim(prim) => Some(Res::Prim(prim)),
                    Ty::Adt(def) => Some(Res::Def(def)),
                    _ => None,
                };
                let def = res.and_then(|res| self.len.method_of(res, name.name));
                if let Some(def) = def {
                    self.call(def, None, args, true)
                } else {
                    self.open(&receiver);
                    self.all_opened(args)
                }
            }
            ExprKind::Call(callee, args) => {
                let ExprKind::Res(Res::Def(def), generics) = &callee.kind else {
                    self.opened(callee);
                    return self.all_opened(args);
                };
                match self.len.picked_fn(*def, generics.as_deref()) {
                    Some((def, generics)) => self.call(def, Some(generics), args, false),
                    None => self.all_opened(args),
                }
            }
            ExprKind::Block(block) => self.block(block),
            ExprKind::If(cond, then, otherwise) => {
                self.expect(cond, &BOOL);
                let then = self.block(then);
                match otherwise {
                    Some(otherwise) => {
                        let otherwise = self.expr(otherwise);
                        self.join(then, &otherwise)
                    }
                    None => Ty::Prim(PrimTy::Unit),
                }
            }
            ExprKind::Match(on, arms) => {
                let on = self.expr(on);
                let mut ty = Ty::Prim(PrimTy::Never);
                for arm in arms {
                    self.pat(&arm.pat, &on);
                    if let Some(guard) = &arm.guard {
                        self.expect(guard, &BOOL);
                    }
                    let arm = self.block(&arm.body);
                    ty = self.join(ty, &arm);
                }
                ty
            }
            ExprKind::While(label, cond, body) => {
                self.expect(cond, &BOOL);
                let unit = Ty::Prim(PrimTy::Unit);
                self.looped(label.as_ref().map(|label| label.name), unit.clone(), body);
                unit
            }
            ExprKind::Loop(label, body) => {
                let ty = self.var();
                self.looped(label.as_ref().map(|label| label.name), ty.clone(), body);
                ty
            }
            ExprKind::For(label, pat, iter, body) => {
                let item = if let ExprKind::Range(Some(start), Some(end), _) = &iter.kind {
                    let start = self.expr(start);
                    let end = self.expr(end);
                    self.unify(&start, &end);
                    start
                } else {
                    self.opened(iter);
                    self.unknown()
                };
                self.pat(pat, &item);
                let unit = Ty::Prim(PrimTy::Unit);
                self.looped(label.as_ref().map(|label| label.name), unit.clone(), body);
                unit
            }
            ExprKind::Break(label, value) => {
                let label = label.as_ref().map(|label| label.name);
                let target = (self.loops.iter().rev())
                    .find(|(name, _)| label.is_none() || *name == label)
                    .map(|(_, ty)| ty.clone());
                let value = match value {
                    Some(value) => self.expr(value),
                    None => Ty::Prim(PrimTy::Unit),
                };
                match target {
                    Some(target) => self.unify(&target, &value),
                    None => self.open(&value),
                }
                Ty::Prim(PrimTy::Never)
            }
            ExprKind::Continue(_) | ExprKind::Return(None) => Ty::Prim(PrimTy::Never),
            ExprKind::Return(Some(value)) => {
                let output = self.output.clone();
                self.expect(value, &output);
                Ty::Prim(PrimTy::Never)
            }
            ExprKind::Assign(op, place, value) => {
                if let ExprKind::Res(Res::Local(local), None) = &place.kind {
                    self.failed |= self.fixed.contains(local);
                }
                let place = self.expr(place);
                let value = self.expr(value);
                self.assign(*op, &place, &value);
                Ty::Prim(PrimTy::Unit)
            }
            // An assoc const spelled with arguments (`Grid::SIDE`,
            // `G::<u8>::S`) still has its declared type.
            ExprKind::Res(Res::Def(def), args @ Some(written)) => {
                let ctxt = self.len.ctxt;
                if ctxt.pkg().def(*def).kind == DefKind::AssocConst {
                    let def = if self.len.open_impl(*def, args) {
                        self.len.picked_const(*def, written)
                    } else {
                        Some(*def)
                    };
                    match def.map(|def| (def, ctxt.pkg().item(def))) {
                        Some((def, Some(ItemKind::Const(data)))) => self.lower_in(def, &data.ty),
                        _ => self.unknown(),
                    }
                } else {
                    self.opaque(expr)
                }
            }
            _ => self.opaque(expr),
        }
    }

    fn known(&mut self, part: Option<Ty>, whole: &Ty) -> Ty {
        part.unwrap_or_else(|| {
            self.open(whole);
            self.unknown()
        })
    }

    /// The type of the field of the struct `def` that `is` picks.
    fn field(&mut self, def: DefId, is: impl Fn(usize, Symbol) -> bool) -> Option<Ty> {
        let Some(ItemKind::Struct(data)) = self.len.ctxt.pkg().item(def) else {
            return None;
        };
        let mut fields = data.fields.iter().enumerate();
        let (_, field) = fields.find(|(at, field)| is(*at, field.name))?;
        self.failed |= !self.len.visible(field.def_id);
        Some(self.lower_in(def, &field.ty))
    }

    fn binary(&mut self, op: BinOp, left: &Ty, right: &Ty) -> Ty {
        if let BinOp::And | BinOp::Or = op {
            self.unify(left, &BOOL);
            self.unify(right, &BOOL);
            return BOOL;
        }
        let (left, right) = (self.peeled(left), self.peeled(right));
        let compares = matches!(
            op,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        );
        let scalar = |ty: &Ty| match ty {
            Ty::Prim(
                PrimTy::Bool
                | PrimTy::Char
                | PrimTy::Int(_)
                | PrimTy::Uint(_)
                | PrimTy::Float(FloatTy::F32 | FloatTy::F64),
            ) => true,
            ty => self.integer(ty),
        };
        if !scalar(&left) || !scalar(&right) {
            // An operator may be a trait's.
            self.open(&left);
            self.open(&right);
            return if compares { BOOL } else { self.unknown() };
        }
        if let BinOp::Shl | BinOp::Shr = op {
            return left;
        }
        self.unify(&left, &right);
        if compares {
            BOOL
        } else {
            left
        }
    }

    fn assign(&mut self, op: AssignOp, place: &Ty, value: &Ty) {
        match binop(op) {
            Some(op) => {
                self.binary(op, place, value);
            }
            None => self.unify(place, value),
        }
    }

    fn looped(&mut self, label: Option<Symbol>, ty: Ty, body: &HirBlock) {
        self.loops.push((label, ty));
        self.block(body);
        self.loops.pop();
    }

    /// A call of `def`; a `method`'s receiver is not in `args`.
    fn call(
        &mut self,
        def: DefId,
        generics: Option<&[HirType]>,
        args: &[HirExpr],
        method: bool,
    ) -> Ty {
        let pkg = self.len.ctxt.pkg();
        let Some(ItemKind::Fn(sig) | ItemKind::ExternFn(sig)) = pkg.item(def) else {
            return self.all_opened(args);
        };
        self.failed |= !self.len.visible(def);
        // Nothing here proves a bound.
        self.failed |=
            !sig.where_.is_empty() && sig.abi.is_none_or(|abi| abi.as_str() != "shiba-intrinsic");
        let inputs = &sig.inputs[usize::from(method).min(sig.inputs.len())..];
        let generics = generics.unwrap_or(&[]);
        if inputs.len() != args.len() {
            return self.all_opened(args);
        }
        // A bound may decide a parameter.
        let plain = sig.where_.is_empty() && sig.generics.params.len() == generics.len()
            || sig.abi.is_some_and(|abi| abi.as_str() == "shiba-intrinsic");
        let mut params = FxHashMap::default();
        for (at, param) in sig.generics.params.iter().enumerate() {
            let ty = match generics.get(at) {
                Some(ty) if !param.is_const => self.lower(ty, 0),
                _ if plain => self.var(),
                _ => self.unknown(),
            };
            params.insert(param.def_id, ty);
        }
        let outer = std::mem::replace(&mut self.params, params);
        let inputs: Vec<Ty> = inputs.iter().map(|ty| self.lower_in(def, ty)).collect();
        let output = self.lower_in(def, &sig.output);
        self.params = outer;
        for (arg, want) in args.iter().zip(&inputs) {
            self.expect(arg, want);
        }
        output
    }

    fn block(&mut self, block: &HirBlock) -> Ty {
        let mut never = false;
        for stmt in &block.stmts {
            let ty = match &stmt.kind {
                StmtKind::Let(pat, ty, value) => {
                    let declared = match ty {
                        Some(ty) => self.lower(ty, 0),
                        None => self.var(),
                    };
                    let mut found = declared.clone();
                    if let Some(value) = value {
                        found = self.expr(value);
                        self.unify(&declared, &found);
                    }
                    self.pat(pat, &declared);
                    if let (None, PatKind::Bind(_, _, local, _)) = (value, &pat.kind) {
                        self.fixed.remove(local);
                    }
                    found
                }
                StmtKind::Expr(expr) => self.expr(expr),
                StmtKind::Item(_) => continue,
            };
            never |= matches!(self.shallow(&ty), Ty::Prim(PrimTy::Never));
        }
        match &block.tail {
            Some(tail) => self.expr(tail),
            None if never => Ty::Prim(PrimTy::Never),
            None => Ty::Prim(PrimTy::Unit),
        }
    }

    /// `on` against `pat`.
    fn pat(&mut self, pat: &HirPat, on: &Ty) {
        match &pat.kind {
            PatKind::Wild => {}
            PatKind::Bind(ByRef::No, mutability, local, None) => {
                self.locals.insert(*local, on.clone());
                if !mutability.is_mut() {
                    self.fixed.insert(*local);
                }
            }
            PatKind::Lit(Lit::Int { suffix: None, .. } | Lit::NegInt { suffix: None, .. }) => {
                let on = self.peeled(on);
                if !self.integer(&on) {
                    self.open(&on);
                }
            }
            PatKind::Lit(Lit::Bool(_)) => {
                let on = self.peeled(on);
                self.unify(&on, &BOOL);
            }
            PatKind::Or(pats) => pats.iter().for_each(|pat| self.pat(pat, on)),
            _ => self.open(on),
        }
    }
}
