//! Lints on integer casts, bounds and conversions.

use super::{
    assign_op, gap, inert, int_bits, int_range, same_place, source_mark, AssignOp, BinOp, Checker,
    DefKind, ExprKind, Fix, HirBlock, HirExpr, IntRange, IntTy, Known, Lit, LocalId, NodeId, Res,
    RootUses, Span, TryConverts, Ty, TyKind, UintTy, UnOp, Visitor,
};

impl Checker<'_, '_> {
    /// Whether `expr` is made of literals and constants: `Some(true)` when
    /// a constant or a cast gives it its type.
    pub(super) fn idiom_const_bound(&self, expr: &HirExpr) -> Option<bool> {
        match &expr.kind {
            ExprKind::Lit(Lit::Int { .. }) => Some(false),
            ExprKind::Res(Res::Def(id), None)
                if self.ctxt.pkg().def(*id).kind == DefKind::Const =>
            {
                Some(true)
            }
            ExprKind::Binary(_, left, right) => {
                Some(self.idiom_const_bound(left)? | self.idiom_const_bound(right)?)
            }
            ExprKind::Unary(_, inner) => self.idiom_const_bound(inner),
            ExprKind::Cast(inner, _) => self.idiom_const_bound(inner).map(|_| true),
            _ => None,
        }
    }

    /// What a bound's place is read from: `Some(None)` for a constant,
    /// `Some(Some(root))` for a local or `self`.
    pub(super) fn idiom_bound_root(&self, mut expr: &HirExpr) -> Option<Option<Res>> {
        loop {
            match &expr.kind {
                ExprKind::Field(inner, _)
                | ExprKind::TupleField(inner, _)
                | ExprKind::Deref(inner) => {
                    expr = inner;
                }
                ExprKind::Res(res @ (Res::Local(_) | Res::SelfValue), _) => {
                    return Some(Some(*res));
                }
                ExprKind::Res(Res::Def(id), None)
                    if self.ctxt.pkg().def(*id).kind == DefKind::Const =>
                {
                    return Some(None);
                }
                _ => return None,
            }
        }
    }

    /// `x = x op y` is `x op= y` when `x` is a place that evaluates to the
    /// same thing either way, `y` cannot change it, and `op=` means `op` at
    /// these types (a primitive, or `std`'s impls of both).
    pub(super) fn idiom_assign_op(&mut self, expr: &HirExpr) {
        let ExprKind::Assign(AssignOp::Assign, target, value) = &expr.kind else {
            return;
        };
        let ExprKind::Binary(op, left, right) = &value.kind else {
            return;
        };
        let Some((name, text)) = assign_op(*op) else {
            return;
        };
        if !same_place(target, left) {
            return;
        }
        let mut roots = Vec::new();
        let mut indexed = false;
        if !self.idiom_plain_place(target, &mut roots, &mut indexed) {
            return;
        }
        // `y` is evaluated first in `x op= y`: an index's bounds check moves
        // after it.
        if indexed && !inert(right) {
            return;
        }
        let mut uses = RootUses {
            pkg: self.ctxt.pkg(),
            roots: &roots,
            stack: Vec::new(),
            found: Vec::new(),
        };
        uses.walk_expr(right);
        if uses
            .found
            .iter()
            .any(|(top, parent)| self.idiom_changes(top, *parent))
        {
            return;
        }
        let (Some(place_ty), Some(right_ty)) = (self.idiom_ty(target.id), self.idiom_ty(right.id))
        else {
            return;
        };
        if self.is_primitive(place_ty) {
            let fits = if matches!(
                op,
                BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr
            ) {
                self.bit_operand(place_ty)
            } else {
                self.is_numeric(place_ty)
            };
            if !fits || place_ty != right_ty || self.idiom_ty(value.id) != Some(place_ty) {
                return;
            }
        } else {
            // Both operators from `std`, whose `op=` does what `op` does.
            let binary = self.results.method_resolutions.get(&self.hir(value.id));
            if !binary.is_some_and(|found| self.idiom_std_def(found.def)) {
                return;
            }
            let Some(obligation) = self.obligation(name, place_ty, &[right_ty]) else {
                return;
            };
            match self.solver().select(&obligation, &self.param_env) {
                Ok(crate::solve::ImplSource::Impl(id, _)) if self.idiom_std_def(id) => {}
                _ => return,
            }
        }
        self.idiom_emit(
            expr.span,
            "assign_op",
            format!("this assignment is `{text}`"),
            vec![Fix::replace(
                gap(target.span, right.span),
                format!(" {text} "),
            )],
        );
    }

    /// Whether `expr` is a local or `self`, through fields, builtin derefs
    /// and constant or local indexes of a `Vec`, slice or array: a place
    /// read and written with no call of a user's. Gathers the locals it reads.
    pub(super) fn idiom_plain_place<'hir>(
        &self,
        expr: &'hir HirExpr,
        roots: &mut Vec<&'hir HirExpr>,
        indexed: &mut bool,
    ) -> bool {
        // `ty` reaches what `found` accepts through references and `Box`.
        let reach = |id: NodeId, found: &dyn Fn(Ty) -> bool| {
            let Some(mut ty) = self.idiom_ty(id) else {
                return false;
            };
            for _ in 0..crate::probe::AUTODEREF_STEPS {
                if found(ty) {
                    return true;
                }
                match self.tcx().kind(ty) {
                    TyKind::Ref(_, _, inner) => ty = self.infcx.resolve(inner),
                    TyKind::Adt(id, substs) if crate::probe::is_box(self.ctxt, id) => {
                        let Some(inner) = substs.tys().next() else {
                            return false;
                        };
                        ty = self.infcx.resolve(inner);
                    }
                    _ => return false,
                }
            }
            false
        };
        match &expr.kind {
            ExprKind::Res(Res::Local(_) | Res::SelfValue, None) => {
                roots.push(expr);
                true
            }
            ExprKind::Field(inner, field) => {
                reach(inner.id, &|ty| {
                    crate::probe::own_field(self.ctxt, ty, field.name).is_some()
                }) && self.idiom_plain_place(inner, roots, indexed)
            }
            ExprKind::TupleField(inner, index) => {
                reach(inner.id, &|ty| {
                    crate::probe::own_tuple_field(self.ctxt, ty, *index).is_some()
                }) && self.idiom_plain_place(inner, roots, indexed)
            }
            ExprKind::Deref(inner) => {
                let builtin = self
                    .idiom_ty(inner.id)
                    .is_some_and(|ty| match self.tcx().kind(ty) {
                        TyKind::Ref(..) => true,
                        TyKind::Adt(id, _) => crate::probe::is_box(self.ctxt, id),
                        _ => false,
                    });
                builtin && self.idiom_plain_place(inner, roots, indexed)
            }
            ExprKind::Index(base, index) => {
                let sequence = reach(base.id, &|ty| match self.tcx().kind(ty) {
                    TyKind::Slice(_) | TyKind::Array(..) => true,
                    TyKind::Adt(id, _) => self.ctxt.lang_name(id) == Some("Vec"),
                    _ => false,
                });
                let fixed = match &index.kind {
                    ExprKind::Lit(Lit::Int { .. }) => true,
                    ExprKind::Res(Res::Local(_), None) => {
                        roots.push(index);
                        true
                    }
                    ExprKind::Res(Res::Def(id), None) => {
                        self.ctxt.pkg().def(*id).kind == DefKind::Const
                    }
                    _ => false,
                };
                *indexed = true;
                sequence && fixed && self.idiom_plain_place(base, roots, indexed)
            }
            _ => false,
        }
    }

    /// `x as T` that can lose value (`T` narrower on some target, or of the
    /// other sign) is `T::try_from(x)?` where `?` converts the error. Where
    /// a local `E` lacks the `From`, the fix inserts it (`try_from_impl`). Each is
    /// likely: the code may mean the value that `as` gives.
    pub(super) fn idiom_as_truncating(&mut self, expr: &HirExpr, closure: bool, known: &Known) {
        let ExprKind::Cast(inner, _) = &expr.kind else {
            return;
        };
        let (Some(from), Some(to)) = (self.idiom_ty(inner.id), self.idiom_ty(expr.id)) else {
            return;
        };
        let u128_to_other = matches!(self.tcx().kind_ref(from), TyKind::Uint(UintTy::U128))
            && !matches!(self.tcx().kind_ref(to), TyKind::Uint(UintTy::U128));
        let (Some(from), Some(to)) = (
            int_range(self.tcx().kind(from)),
            int_range(self.tcx().kind(to)),
        ) else {
            return;
        };
        // Within what `T` holds on every target.
        let fits = |(lo, hi): (i128, i128), (narrow, _): IntRange| lo >= narrow.0 && hi <= narrow.1;
        if fits(from.1, to) && !u128_to_other {
            return;
        }
        if self
            .idiom_value_range(inner, from, known)
            .is_some_and(|range| fits(range, to))
        {
            return;
        }
        let owner = self.ctxt.pkg().def(self.owner).kind;
        if matches!(owner, DefKind::Const | DefKind::Static)
            || crate::interp::is_const_fn(self.ctxt, self.owner)
        {
            return;
        }
        let target = self.show(self.idiom_ty(expr.id).expect("typed above"));
        let message =
            format!("this `as {target}` can lose value; `{target}::try_from` says when it does");
        let converts = if closure {
            TryConverts::No
        } else {
            self.idiom_try_converts()
        };
        // `(y % 3) as u8`: the parentheses go with the cast.
        let first = match &inner.kind {
            ExprKind::Binary(_, first, _)
            | ExprKind::Cast(first, _)
            | ExprKind::MethodCall(first, ..)
            | ExprKind::Field(first, _)
            | ExprKind::TupleField(first, _)
            | ExprKind::Index(first, _)
            | ExprKind::Call(first, _)
            | ExprKind::Try(first) => Some(first.span),
            _ => None,
        };
        let mut value = inner.span;
        if first.is_some_and(|first| first.lo > value.lo && first.hi < value.hi) {
            value = Span::new(value.file, value.lo + 1, value.hi - 1);
        }
        // Where `?` cannot convert: clamping, for a reviewer to confirm.
        let saturating = |message: String| {
            let fix = Fix::replace(
                expr.span,
                format!("{target}::saturating_from({})", source_mark(value)),
            )
            .likely();
            let message = format!("{message}; `{target}::saturating_from` clamps instead");
            (message, vec![fix])
        };
        if let TryConverts::Local(error) = converts {
            let name = self.ctxt.pkg().def(error).name.as_str().to_string();
            let message = format!(
                "{message}, once `impl From<std::num::TryFromIntError> for {name}` lets `?` convert"
            );
            let Some(made) = self.idiom_error_ctor(error) else {
                let (message, fixes) = saturating(message);
                self.idiom_emit(expr.span, "as_truncating", message, fixes);
                return;
            };
            let item = self.ctxt.pkg().def(error).span;
            let text = format!(
                "\n\nimpl From<std::num::TryFromIntError> for {name} {{\n    \
                 fn from(why: std::num::TryFromIntError) -> {name} {{\n        {made}\n    }}\n}}"
            );
            let fix = Fix::insert(Span::new(item.file, item.hi, item.hi), text).likely();
            self.idiom_emit(expr.span, "try_from_impl", message, vec![fix]);
            return;
        }
        if converts == TryConverts::No {
            let (message, fixes) = saturating(message);
            self.idiom_emit(expr.span, "as_truncating", message, fixes);
            return;
        }
        let fix = Fix::replace(
            expr.span,
            format!("{target}::try_from({})?", source_mark(value)),
        )
        .likely();
        self.idiom_emit(expr.span, "as_truncating", message, vec![fix]);
    }

    /// The values `expr` of integer range `range` can have, when it is a
    /// constant expression, `x & M`, `x % N` or `x >> K` with constant
    /// `M`/`N`/`K`, a std collection's `len()`, std `min`/`max`, or a
    /// local bounded by `known`.
    pub(super) fn idiom_value_range(
        &self,
        expr: &HirExpr,
        range: IntRange,
        known: &Known,
    ) -> Option<(i128, i128)> {
        if let Some(value) = self.idiom_const_int(expr) {
            return Some((value, value));
        }
        let signed = range.0 .0 < 0;
        match &expr.kind {
            ExprKind::Binary(BinOp::BitAnd, left, right) => {
                let mask = self
                    .idiom_const_int(right)
                    .or_else(|| self.idiom_const_int(left))?;
                (mask >= 0).then_some((0, mask))
            }
            // A `for` variable's range, and arithmetic on bounded values.
            ExprKind::Range(Some(lo), Some(hi), inclusive) => {
                let lo = self.idiom_value_range(lo, range, known)?;
                let hi = self.idiom_value_range(hi, range, known)?;
                let top = if *inclusive {
                    hi.1
                } else {
                    hi.1.checked_sub(1)?
                };
                Some((lo.0, top.max(lo.0)))
            }
            ExprKind::Binary(
                op @ (BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div),
                left,
                right,
            ) => {
                let a = self.idiom_value_range(left, range, known)?;
                let b = self.idiom_value_range(right, range, known)?;
                let corners = |f: fn(i128, i128) -> Option<i128>| -> Option<(i128, i128)> {
                    let all = [f(a.0, b.0)?, f(a.0, b.1)?, f(a.1, b.0)?, f(a.1, b.1)?];
                    Some((*all.iter().min()?, *all.iter().max()?))
                };
                let out = match op {
                    BinOp::Add => (a.0.checked_add(b.0)?, a.1.checked_add(b.1)?),
                    BinOp::Sub => (a.0.checked_sub(b.1)?, a.1.checked_sub(b.0)?),
                    BinOp::Mul => corners(i128::checked_mul)?,
                    _ if b.0 > 0 || b.1 < 0 => corners(i128::checked_div)?,
                    _ => return None,
                };
                // Out of the type's range it overflows, so no bound holds.
                (out.0 >= range.1 .0 && out.1 <= range.1 .1).then_some(out)
            }
            // A cast keeps a value both types hold: `(b & 7) as u32`.
            ExprKind::Cast(inner, _) => {
                let from = int_range(self.tcx().kind(self.idiom_ty(inner.id)?))?;
                let out = self.idiom_value_range(inner, from, known)?;
                (out.0 >= range.0 .0 && out.1 <= range.0 .1).then_some(out)
            }
            // `1 << (b & 7)`; `(a << 4) | b` of bounded non-negative values.
            ExprKind::Binary(BinOp::Shl, left, right) => {
                let a = self.idiom_value_range(left, range, known)?;
                let k = self.idiom_value_range(right, range, known)?;
                if a.0 < 0 || k.0 < 0 || k.1 >= i128::from(int_bits(range.0)) {
                    return None;
                }
                let hi =
                    a.1.checked_mul(1i128.checked_shl(u32::try_from(k.1).ok()?)?)?;
                (hi <= range.1 .1).then_some((a.0 << k.0, hi))
            }
            ExprKind::Binary(BinOp::BitOr | BinOp::BitXor, left, right) => {
                let a = self.idiom_value_range(left, range, known)?;
                let b = self.idiom_value_range(right, range, known)?;
                if a.0 < 0 || b.0 < 0 {
                    return None;
                }
                let top = u128::try_from(a.1.max(b.1)).ok()?;
                let ones =
                    i128::try_from(u128::MAX.checked_shr(top.leading_zeros()).unwrap_or(0)).ok()?;
                Some((0, ones.min(range.1 .1)))
            }
            ExprKind::Binary(BinOp::Rem, _, right) => {
                let n = self.idiom_const_int(right)?.checked_abs()?;
                let top = n.checked_sub(1)?;
                Some(if signed { (-top, top) } else { (0, top) })
            }
            ExprKind::Binary(BinOp::Shr, left, right) => {
                let k = self.idiom_const_int(right)?;
                if k < 0 || k >= i128::from(int_bits(range.0)) {
                    return None;
                }
                let k = u32::try_from(k).ok()?;
                let (lo, hi) = self
                    .idiom_value_range(left, range, known)
                    .unwrap_or(range.1);
                // `u128`'s top is understated in `range`.
                let hi = if !signed && hi == i128::MAX {
                    i128::try_from(u128::MAX.checked_shr(k)?).ok()?
                } else {
                    hi >> k
                };
                Some((lo >> k, hi))
            }
            // At most `isize::MAX` elements of a non-zero size on any target.
            ExprKind::MethodCall(receiver, name, _, args)
                if name.name.as_str() == "len" && args.is_empty() =>
            {
                let resolution = self.results.method_resolutions.get(&self.hir(expr.id))?;
                if !self.idiom_std_def(resolution.def) {
                    return None;
                }
                let mut ty = self.idiom_ty(receiver.id)?;
                while let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
                    ty = self.infcx.resolve(inner);
                }
                let sized = match self.tcx().kind(ty) {
                    TyKind::Str => true,
                    TyKind::Slice(item) => self.idiom_nonzero_size(item, &mut Vec::new()),
                    TyKind::Adt(def, substs) if self.idiom_std_def(def) => {
                        match self.ctxt.pkg().def(def).name.as_str() {
                            "String" => true,
                            "Vec" | "VecDeque" => substs
                                .tys()
                                .next()
                                .is_some_and(|item| self.idiom_nonzero_size(item, &mut Vec::new())),
                            _ => false,
                        }
                    }
                    _ => false,
                };
                sized.then_some((0, i128::from(i64::MAX)))
            }
            ExprKind::MethodCall(receiver, name, _, args)
                if matches!(name.name.as_str(), "min" | "max") && args.len() == 1 =>
            {
                let resolution = self.results.method_resolutions.get(&self.hir(expr.id))?;
                if !self.idiom_std_def(resolution.def) {
                    return None;
                }
                let a = self
                    .idiom_value_range(receiver, range, known)
                    .unwrap_or(range.1);
                let b = self
                    .idiom_value_range(&args[0], range, known)
                    .unwrap_or(range.1);
                Some(if name.name.as_str() == "min" {
                    (a.0.min(b.0), a.1.min(b.1))
                } else {
                    (a.0.max(b.0), a.1.max(b.1))
                })
            }
            ExprKind::Res(Res::Local(local), None) => {
                if known.assigned.contains(local) {
                    return None;
                }
                let mut bounds = Vec::new();
                for fact in known.facts {
                    let never = |block: &HirBlock| {
                        self.idiom_ty(block.id).is_some_and(|ty| self.is_never(ty))
                    };
                    if fact.guard.is_none_or(never) {
                        self.idiom_bounds(fact.cond, fact.holds, &mut bounds);
                    }
                }
                let mut out = range.1;
                for (found, lo, hi) in bounds {
                    if found == *local {
                        out = (out.0.max(lo), out.1.min(hi));
                    }
                }
                let init = known.lets.iter().find(|(found, _)| found == local);
                if let Some((lo, hi)) =
                    init.and_then(|(_, init)| self.idiom_value_range(init, range, known))
                {
                    out = (out.0.max(lo), out.1.min(hi));
                }
                Some(out)
            }
            _ => None,
        }
    }

    /// The `local <op> constant` bounds `cond` gives when it is `holds`:
    /// a `&&` of them, or the negation of a `||`.
    pub(super) fn idiom_bounds(
        &self,
        cond: &HirExpr,
        holds: bool,
        out: &mut Vec<(LocalId, i128, i128)>,
    ) {
        use BinOp::{And, Eq, Ge, Gt, Le, Lt, Ne, Or};
        match &cond.kind {
            ExprKind::Binary(And, left, right) if holds => {
                self.idiom_bounds(left, holds, out);
                self.idiom_bounds(right, holds, out);
            }
            ExprKind::Binary(Or, left, right) if !holds => {
                self.idiom_bounds(left, holds, out);
                self.idiom_bounds(right, holds, out);
            }
            ExprKind::Unary(UnOp::Not, inner) => self.idiom_bounds(inner, !holds, out),
            ExprKind::Binary(op @ (Lt | Le | Gt | Ge | Eq | Ne), left, right) => {
                let local = |expr: &HirExpr| match expr.kind {
                    ExprKind::Res(Res::Local(local), None) => Some(local),
                    _ => None,
                };
                let flip = |op| match op {
                    Lt => Gt,
                    Le => Ge,
                    Gt => Lt,
                    Ge => Le,
                    op => op,
                };
                let (local, value, op) = match (local(left), local(right)) {
                    (Some(found), _) => (found, self.idiom_const_int(right), *op),
                    (None, Some(found)) => (found, self.idiom_const_int(left), flip(*op)),
                    _ => return,
                };
                let Some(c) = value else {
                    return;
                };
                let op = if holds {
                    op
                } else {
                    match op {
                        Lt => Ge,
                        Le => Gt,
                        Gt => Le,
                        Ge => Lt,
                        Eq => Ne,
                        _ => Eq,
                    }
                };
                let bound = match op {
                    Lt => (i128::MIN, c.saturating_sub(1)),
                    Le => (i128::MIN, c),
                    Gt => (c.saturating_add(1), i128::MAX),
                    Ge => (c, i128::MAX),
                    Eq => (c, c),
                    _ => return,
                };
                out.push((local, bound.0, bound.1));
            }
            _ => {}
        }
    }

    /// The value of a constant integer expression: literals and consts
    /// under `+ - * / << >>` and `-`, each step within its type on every
    /// target.
    pub(super) fn idiom_const_int(&self, expr: &HirExpr) -> Option<i128> {
        let ty = self.idiom_ty(expr.id)?;
        let (narrow, _) = int_range(self.tcx().kind(ty))?;
        let value = match &expr.kind {
            ExprKind::Lit(Lit::Int { value, .. }) => i128::try_from(*value).ok()?,
            ExprKind::Unary(UnOp::Neg, inner) => self.idiom_const_int(inner)?.checked_neg()?,
            // And a std type's own `i64::MAX`.
            ExprKind::Res(Res::Def(id), _)
                if self.ctxt.pkg().def(*id).kind == DefKind::Const
                    || (self.ctxt.pkg().def(*id).kind == DefKind::AssocConst
                        && self.idiom_std_def(*id)
                        && self.ctxt.pkg().def(*id).parent.is_some_and(|parent| {
                            self.ctxt.pkg().def(parent).kind == DefKind::Impl
                        })) =>
            {
                match crate::consts::eval_const(self.ctxt, *id).ok()? {
                    crate::consts::ConstValue::Int(bits) => {
                        // Two's complement in the constant's own type.
                        if narrow.0 < 0 {
                            let width = 128 - self.idiom_int_bits(ty)?;
                            ((bits << width) as i128) >> width
                        } else {
                            i128::try_from(bits).ok()?
                        }
                    }
                    _ => return None,
                }
            }
            ExprKind::Binary(op, left, right) => {
                let a = self.idiom_const_int(left)?;
                let b = self.idiom_const_int(right)?;
                let shift = || u32::try_from(b).ok().filter(|&k| k < int_bits(narrow));
                match op {
                    BinOp::Add => a.checked_add(b)?,
                    BinOp::Sub => a.checked_sub(b)?,
                    BinOp::Mul => a.checked_mul(b)?,
                    BinOp::Div => a.checked_div(b)?,
                    BinOp::Shl => a.checked_mul(1i128.checked_shl(shift()?)?)?,
                    BinOp::Shr => a >> shift()?,
                    _ => return None,
                }
            }
            _ => return None,
        };
        (narrow.0..=narrow.1).contains(&value).then_some(value)
    }

    /// Whether a `ty` value takes at least one byte: a generic or unknown
    /// type does not.
    pub(super) fn idiom_nonzero_size(&self, ty: Ty, seen: &mut Vec<Ty>) -> bool {
        if seen.contains(&ty) {
            return false;
        }
        seen.push(ty);
        let tcx = self.tcx();
        let sized = match tcx.kind(ty) {
            TyKind::Int(_)
            | TyKind::Uint(_)
            | TyKind::Float(_)
            | TyKind::Bool
            | TyKind::Char
            | TyKind::Ref(..)
            | TyKind::Ptr(..)
            | TyKind::FnPtr(..) => true,
            TyKind::Tuple(items) => items
                .iter()
                .any(|&item| self.idiom_nonzero_size(item, seen)),
            TyKind::Array(item, len) => {
                matches!(tcx.kind(len), TyKind::Const(n) if n > 0)
                    && self.idiom_nonzero_size(item, seen)
            }
            TyKind::Adt(def, substs) => self.ctxt.adt_def(def).is_some_and(|adt| {
                adt.variants.len() > 1
                    || adt.variants.iter().any(|variant| {
                        variant.fields.iter().any(|field| {
                            self.idiom_nonzero_size(self.ctxt.field_ty(field, &substs), seen)
                        })
                    })
            }),
            _ => false,
        };
        seen.pop();
        sized
    }

    pub(super) fn idiom_int_bits(&self, ty: Ty) -> Option<u32> {
        Some(match self.tcx().kind(ty) {
            TyKind::Int(IntTy::I8) | TyKind::Uint(UintTy::U8) => 8,
            TyKind::Int(IntTy::I16) | TyKind::Uint(UintTy::U16) => 16,
            TyKind::Int(IntTy::I32) | TyKind::Uint(UintTy::U32) => 32,
            TyKind::Int(IntTy::I64 | IntTy::Isize) | TyKind::Uint(UintTy::U64 | UintTy::Usize) => {
                64
            }
            TyKind::Int(IntTy::I128) | TyKind::Uint(UintTy::U128) => 128,
            _ => return None,
        })
    }

    /// Whether `?` in this function turns a `TryFromIntError` into its error,
    /// or could once a local, non-generic error type gains the `From`.
    pub(crate) fn idiom_try_converts(&mut self) -> TryConverts {
        let Some(sig) = self.ctxt.fn_sig(self.owner) else {
            return TryConverts::No;
        };
        let output = self.infcx.resolve(sig.output);
        let TyKind::Adt(id, substs) = self.tcx().kind(output) else {
            return TryConverts::No;
        };
        if self.ctxt.lang_name(id) != Some("Result") {
            return TryConverts::No;
        }
        let Some(error) = substs.tys().nth(1) else {
            return TryConverts::No;
        };
        let Some(source) = crate::probe::named(self.ctxt, "TryFromIntError", DefKind::Struct)
            .filter(|id| self.idiom_std_def(*id))
        else {
            return TryConverts::No;
        };
        let source = self
            .tcx()
            .intern(TyKind::Adt(source, shiba_types::Substs::empty()));
        if error == source {
            return TryConverts::Yes;
        }
        let converts = self
            .obligation("From", error, &[source])
            .is_some_and(|obligation| self.solver().select(&obligation, &self.param_env).is_ok());
        if converts {
            return TryConverts::Yes;
        }
        match self.tcx().kind(error) {
            TyKind::Adt(id, substs)
                if substs.tys().next().is_none()
                    && matches!(
                        self.ctxt.pkg().def(id).kind,
                        DefKind::Struct | DefKind::Enum
                    )
                    && !self.idiom_std_def(id) =>
            {
                TryConverts::Local(id)
            }
            _ => TryConverts::No,
        }
    }
}
