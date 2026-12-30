//! Unary, binary and assignment operators.

use super::{
    binop_method, binop_text, codes, effect_free, is_bit_op, is_place, probe, unop_method,
    AssignOp, BinOp, Checker, Confidence, DefKind, Diagnostic, ExprKind, Fix, FloatTy, GenericArg,
    HirExpr, ImplSource, IntTy, Lit, MethodKind, MethodResolution, Mutability, Res, SelectionError,
    Span, Substs, Symbol, TraitRef, Ty, TyKind, UnOp, VarKind,
};

/// An operand that its operator may read through a `&`.
pub(super) struct ReadThrough {
    op: &'static str,
    expr: shiba_ast::NodeId,
    at: Span,
    /// Whether `*` needs no parentheses before it.
    postfix: bool,
    certain: bool,
}

impl ReadThrough {
    fn new(op: &'static str, expr: &HirExpr, certain: bool) -> ReadThrough {
        ReadThrough {
            op,
            expr: expr.id,
            at: expr.span,
            // `*` binds tighter than any binary operator or cast.
            postfix: matches!(
                expr.kind,
                ExprKind::Res(..)
                    | ExprKind::Call(..)
                    | ExprKind::MethodCall(..)
                    | ExprKind::Field(..)
                    | ExprKind::TupleField(..)
                    | ExprKind::Index(..)
                    | ExprKind::Deref(_)
            ),
            certain,
        }
    }
}

/// What an operand whose type was not known must turn out to be. Its operator is the built-in
/// one, and the type of the result may be used already: so a `&` is read through only where the
/// result has a type of its own.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Needs {
    /// The value of a shift.
    Integer,
    /// The count of a shift: an integer or a `&` of one.
    Count,
    /// An operand of `& | ^` or `!`.
    Bits,
    /// An operand of `+ - * / %`.
    Number,
    /// The left side of a comparison: a primitive or a `&` of one.
    Compared,
    /// Its right side, of the same type, which the left one is reported for.
    ComparedRight,
}

/// The trait of an arithmetic, bitwise or shift operator.
fn operator_name(op: BinOp) -> Option<&'static str> {
    Some(match op {
        BinOp::BitAnd => "BitAnd",
        BinOp::BitOr => "BitOr",
        BinOp::BitXor => "BitXor",
        BinOp::Shl => "Shl",
        BinOp::Shr => "Shr",
        _ => return probe::binop_trait(op),
    })
}

fn assign_text(op: AssignOp) -> &'static str {
    match op {
        AssignOp::Assign => "=",
        AssignOp::AddAssign => "+=",
        AssignOp::SubAssign => "-=",
        AssignOp::MulAssign => "*=",
        AssignOp::DivAssign => "/=",
        AssignOp::RemAssign => "%=",
        AssignOp::BitAndAssign => "&=",
        AssignOp::BitOrAssign => "|=",
        AssignOp::BitXorAssign => "^=",
        AssignOp::ShlAssign => "<<=",
        AssignOp::ShrAssign => ">>=",
    }
}

impl Checker<'_, '_> {
    // ---- operators --------------------------------------------------------

    pub(super) fn unary(&mut self, expr: &HirExpr, op: UnOp, inner: &HirExpr) -> Ty {
        let span = expr.span;
        let ty = self.check_expr(inner, None);
        // `-<i32 as O>::R` is what the impl says.
        let ty = self.normalize(ty);
        let resolved = self.infcx.resolve(ty);
        if op == UnOp::Neg {
            if let ExprKind::Lit(Lit::Int { .. }) = inner.kind {
                if let Some(last) = self.int_lits.last_mut() {
                    if last.3 == inner.span {
                        last.2 = true;
                    }
                }
            }
        }
        let (ty, resolved) = self.unary_deref(op, inner, ty, resolved);
        match op {
            UnOp::Neg if self.is_numeric(resolved) => {
                self.open_operand(ty, "-", inner, Needs::Number);
                // A negated literal's range check covers an unsigned type.
                if !matches!(inner.kind, ExprKind::Lit(Lit::Int { .. })) {
                    self.negations.push((ty, span));
                }
                ty
            }
            UnOp::Not if self.is_primitive(resolved) => {
                self.open_operand(ty, "!", inner, Needs::Bits);
                if matches!(self.tcx().kind_ref(resolved), TyKind::Bool) {
                    self.bool_ty()
                } else {
                    ty
                }
            }
            _ => {
                let name = probe::unop_trait(op);
                self.operator_method(expr, name, unop_method(op), resolved, None);
                self.operator(name, resolved, None, span)
            }
        }
    }

    /// `W0006`: `-x` and `!x` on a reference to a primitive read through it,
    /// as the binary operators do. Returns the operand type the operator sees.
    pub(super) fn unary_deref(
        &mut self,
        op: UnOp,
        inner: &HirExpr,
        ty: Ty,
        resolved: Ty,
    ) -> (Ty, Ty) {
        let TyKind::Ref(_, _, pointee) = self.tcx().kind(resolved) else {
            return (ty, resolved);
        };
        let pointee = self.infcx.resolve(pointee);
        let fits = match op {
            UnOp::Neg => self.is_numeric(pointee),
            UnOp::Not => self.is_primitive(pointee),
        };
        if !fits {
            return (ty, resolved);
        }
        let text = match op {
            UnOp::Neg => "-",
            UnOp::Not => "!",
        };
        let message = format!(
            "`{text}` reads through this `&{}`; the canonical form writes `*` before it",
            self.show(pointee)
        );
        let at = Span::new(inner.span.file, inner.span.lo, inner.span.lo);
        self.sink.emit(
            Diagnostic::warning(codes::W0006, inner.span, message)
                .with_extra("spelling", "operator_deref")
                .with_fix(Fix::insert(at, "*")),
        );
        let key = self.hir(inner.id);
        self.results.operator_derefs.insert(key);
        (pointee, pointee)
    }

    /// `Some(x)`: a call of an enum's variant.
    fn is_ctor_call(&self, expr: &HirExpr) -> bool {
        let ExprKind::Call(callee, _) = &expr.kind else {
            return false;
        };
        matches!(&callee.kind, ExprKind::Res(res, _)
            if res.def().is_some_and(|id| self.ctxt.pkg().def(id).kind == DefKind::Variant))
    }

    pub(super) fn binary(&mut self, expr: &HirExpr, op: BinOp, lhs: &HirExpr, rhs: &HirExpr) -> Ty {
        let span = expr.span;
        let comparison = matches!(
            op,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        );
        if matches!(op, BinOp::And | BinOp::Or) {
            self.check_expr(lhs, Some(self.bool_ty()));
            self.check_expr(rhs, Some(self.bool_ty()));
            return self.bool_ty();
        }
        if is_bit_op(op) {
            return self.bitwise(expr, op, lhs, rhs);
        }
        // `nth(0)` is `Option<<Chars as Iterator>::Item>`: compare `Option<char>`.
        let left = self.check_expr(lhs, None);
        // `once(f)() == "a"`: what `f` gives, and not the other side, says the type.
        self.settle_open_bounds(left);
        let left = self.normalize(self.infcx.resolve(left));
        // An operand that is not a primitive may meet a different right-hand
        // type (`String == &str`); only a same-shaped one is unified.
        let through = matches!(
            self.tcx().kind(self.infcx.resolve(left)),
            TyKind::Ref(_, _, inner) if self.is_primitive(inner)
        );
        let right = if through || self.is_primitive(left) {
            // A primitive's other side is unified below, where a reference to a
            // primitive gets its own message.
            let found = self.check_expr(rhs, None);
            self.normalize(self.infcx.resolve(found))
        } else {
            // `text == Some(&string)`: the argument coerces, as in Rust.
            let some = comparison
                && matches!(rhs.kind, ExprKind::Call(..))
                && matches!(self.tcx().kind(left), TyKind::Adt(id, _)
                    if self.ctxt.is_lang(id, "Option") || self.ctxt.is_lang(id, "Result"))
                && self.is_ctor_call(rhs);
            let found = self.check_expr(rhs, some.then_some(left));
            let found = self.normalize(self.infcx.resolve(found));
            // Two distinct parameters are not one type: what the operator
            // asks for is `A: PartialEq<B>`, not `A == B`.
            // An impl may take another type of the same head (`W<T> + W<U>`).
            if self.same_head(left, found) && !self.distinct_params(left, found) {
                // Two sides that may be one type compare as one (`&&7 == &&b`).
                let decided = if comparison && self.could_unify(left, found) {
                    None
                } else {
                    self.impl_decides(probe::binop_trait(op), left, found)
                };
                match decided {
                    Some(true) => {}
                    Some(false) => {
                        self.mismatch(left, found, rhs.span);
                        return if comparison {
                            self.bool_ty()
                        } else {
                            self.error_ty()
                        };
                    }
                    None => {
                        self.unify_expect(left, found, rhs.span);
                    }
                }
            }
            found
        };
        // `Vec`, `[T]` and `[T; N]` compare with one element type.
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            let items = |on: &Self| Some((on.sequence_item(left)?, on.sequence_item(right)?));
            if let Some((mut a, mut b)) = items(self) {
                let open = |ty| self.infcx.var_kind_of(ty) == Some(VarKind::General);
                // What made the list may say what is in it: `it.collect::<Vec<_>>()`.
                if open(a) != open(b) {
                    self.solve_open_bounds();
                    self.solve_open_selves();
                    (a, b) = items(self).unwrap_or((a, b));
                }
                if self.could_unify(a, b) {
                    self.infcx.unify(a, b);
                }
            }
        }
        // What made the operands may say what they are: `fams: Vec<_> = it.collect()`.
        let (mut left, mut right) = (left, right);
        if self.infcx.var_kind_of(self.infcx.resolve(left)) == Some(VarKind::General) {
            self.solve_open_bounds();
            self.solve_open_selves();
            left = self.normalize(self.infcx.resolve(left));
            right = self.normalize(self.infcx.resolve(right));
        }
        let (left, right) = self.operator_derefs(op, lhs, left, rhs, right);
        let resolved = self.infcx.resolve(left);
        if let ExprKind::Ref(Mutability::Not, inner) = &rhs.kind {
            if matches!(op, BinOp::Eq | BinOp::Ne) && self.derefs_to_itself(resolved) {
                self.value_deref(rhs.span, inner.span, resolved);
            }
        }
        // A closure's parameter may get its type here: `fn(kind) { kind == Kind::A }`.
        if self.infcx.var_kind_of(resolved) == Some(VarKind::General) && self.overloadable(right) {
            self.infcx.unify(resolved, right);
        }
        let foreign = self.primitive_takes(op, resolved, right);
        let resolved = self.infcx.resolve(resolved);
        if self.is_primitive(resolved) && !foreign {
            // Before the other side gives it a type.
            let needs = if comparison {
                Needs::Compared
            } else {
                Needs::Number
            };
            self.open_operand(left, binop_text(op), lhs, needs);
            if !self.is_never(left) && !self.infcx.accepts(left, right) {
                self.mismatch(left, right, rhs.span);
            }
            if comparison {
                self.open_operand(right, binop_text(op), rhs, Needs::ComparedRight);
                return self.bool_ty();
            }
            if !self.is_numeric(resolved) {
                let message = format!(
                    "`{}` is not defined for `{}`",
                    binop_text(op),
                    self.show(resolved)
                );
                self.emit(codes::E0710, span, message);
            }
            return resolved;
        }
        let Some(name) = probe::binop_trait(op) else {
            return self.bool_ty();
        };
        let right = self.infcx.resolve(right);
        if let Some(method) = binop_method(op) {
            self.operator_method(expr, name, method, resolved, Some(right));
        }
        let ty = self.operator(name, resolved, Some(right), span);
        if comparison {
            self.bool_ty()
        } else {
            ty
        }
    }

    /// Whether the impl that applies to `left <op> right` decides their open
    /// types; `Some(false)` when it cannot take both, `None` when none applies.
    fn impl_decides(&mut self, name: Option<&str>, left: Ty, right: Ty) -> Option<bool> {
        self.bound_decides(name?, left, right);
        let right = self.infcx.resolve(right);
        let obligation = self.obligation(name?, left, &[right])?;
        let source = self.solver().select(&obligation, &self.param_env).ok()?;
        Some(self.unify_impl_args(&source, &obligation))
    }

    /// Whether an impl takes a primitive on the left of a type that is none
    /// (`2.0 * v`). An open literal becomes the one type that has the impl.
    fn primitive_takes(&mut self, op: BinOp, left: Ty, right: Ty) -> bool {
        let right = self.infcx.resolve(right);
        let Some(name) = operator_name(op) else {
            return false;
        };
        if !self.is_primitive(left) || !self.overloadable(right) {
            return false;
        }
        let holds = |this: &Self, left: Ty| {
            this.obligation(name, left, &[right])
                .is_some_and(|obligation| {
                    this.solver().select(&obligation, &this.param_env).is_ok()
                })
        };
        let Some(kind) = self.infcx.var_kind_of(left) else {
            return holds(self, left);
        };
        let tcx = self.tcx();
        let mut options = probe::literal_types(tcx, kind).unwrap_or_default();
        options.retain(|&ty| holds(self, ty));
        let (int, float) = (tcx.int(IntTy::I64), tcx.float(FloatTy::F64));
        let found = match options[..] {
            [only] => only,
            _ if options.contains(&int) => return self.infcx.default_int(left),
            _ if options.contains(&float) => float,
            _ => return false,
        };
        self.infcx.unify(left, found)
    }

    /// The element type of a `Vec`, slice or array, behind references.
    pub(super) fn sequence_item(&self, ty: Ty) -> Option<Ty> {
        let tcx = self.tcx();
        let mut ty = self.infcx.resolve(ty);
        while let TyKind::Ref(_, _, inner) = tcx.kind(ty) {
            ty = self.infcx.resolve(inner);
        }
        match tcx.kind(ty) {
            TyKind::Array(item, _) | TyKind::Slice(item) => Some(item),
            TyKind::Adt(id, substs) if self.ctxt.lang_name(id) == Some("Vec") => {
                substs.tys().next()
            }
            _ => None,
        }
    }

    /// `& | ^ << >>` on integers, and `& | ^` on `bool` (SPEC §5.2).
    pub(super) fn bitwise(
        &mut self,
        expr: &HirExpr,
        op: BinOp,
        lhs: &HirExpr,
        rhs: &HirExpr,
    ) -> Ty {
        let span = expr.span;
        let left = self.check_expr(lhs, None);
        let right = self.check_expr(rhs, None);
        // Rust has them for `&u8`, not for `&mut u8`.
        let mutable = self.is_mut_ref(left) || self.is_mut_ref(right);
        let (left, right) = if mutable {
            (left, right)
        } else {
            self.operator_derefs(op, lhs, left, rhs, right)
        };
        let shift = matches!(op, BinOp::Shl | BinOp::Shr);
        if self.overloadable(left) || self.primitive_takes(op, self.infcx.resolve(left), right) {
            let (name, method) = match op {
                BinOp::BitAnd => ("BitAnd", "bitand"),
                BinOp::BitOr => ("BitOr", "bitor"),
                BinOp::BitXor => ("BitXor", "bitxor"),
                BinOp::Shl => ("Shl", "shl"),
                _ => ("Shr", "shr"),
            };
            self.bound_decides(name, left, right);
            let (lhs_ty, rhs_ty) = (self.infcx.resolve(left), self.infcx.resolve(right));
            let found = self
                .obligation(name, lhs_ty, &[rhs_ty])
                .is_some_and(|obligation| {
                    self.solver().select(&obligation, &self.param_env).is_ok()
                });
            if found {
                self.operator_method(expr, name, method, lhs_ty, Some(rhs_ty));
                return self.operator(name, lhs_ty, Some(rhs_ty), span);
            }
        }
        if shift {
            // A count may be any integer type; SIR converts it to the
            // operand's, so `1u8 << 3u32` needs no cast in the source.
            self.shift_operand(left, binop_text(op), lhs, Needs::Integer);
            self.shift_operand(right, binop_text(op), rhs, Needs::Count);
            return self.infcx.resolve(left);
        }
        let resolved = self.infcx.resolve(left);
        if !self.bit_operand(resolved) {
            let message = format!(
                "`{}` is not defined for `{}`; it applies to integers and `bool`",
                binop_text(op),
                self.show(resolved)
            );
            self.emit(codes::E0710, span, message);
            return resolved;
        }
        self.open_operand(left, binop_text(op), lhs, Needs::Bits);
        if !self.is_never(left) && !self.infcx.accepts(left, right) {
            self.mismatch(left, right, rhs.span);
        }
        self.infcx.resolve(left)
    }

    /// Report `expr`, an operand of the shift `op`, unless `ty` is an integer, or look at it
    /// again once its type is known.
    fn shift_operand(&mut self, ty: Ty, op: &'static str, expr: &HirExpr, needs: Needs) {
        if self.integer_like(ty) {
            self.open_operand(ty, op, expr, needs);
        } else {
            self.not_shifted(ty, op, expr.span);
        }
    }

    fn not_shifted(&mut self, ty: Ty, op: &str, at: Span) {
        let ty = self.infcx.resolve(ty);
        if !ty.has_error(self.tcx()) {
            let found = self.show(ty);
            let message = format!("`{op}` needs an integer operand, found `{found}`");
            self.emit(codes::E0710, at, message);
        }
    }

    /// Look at `expr`, an operand of the built-in `op`, again at the end of the body if its type
    /// is not known yet.
    fn open_operand(&mut self, ty: Ty, op: &'static str, expr: &HirExpr, needs: Needs) {
        let kind = self.infcx.var_kind_of(self.infcx.resolve(ty));
        if !matches!(kind, None | Some(VarKind::Int)) {
            // No certain fix: `*` may not be written where the type is not known.
            let read = ReadThrough::new(op, expr, false);
            self.open_operands.push((ty, needs, read));
        }
    }

    /// The operands `open_operand` left for the end of the body.
    pub(super) fn check_open_operands(&mut self) {
        for (ty, needs, read) in std::mem::take(&mut self.open_operands) {
            let ty = self.infcx.resolve(ty);
            if ty.has_error(self.tcx()) || self.meets(ty, needs) {
                continue;
            }
            // Of `&x` one `&` is read through already, and no operator reads through two.
            let key = self.hir(read.expr);
            let through = matches!(needs, Needs::Count | Needs::Compared | Needs::ComparedRight)
                && !self.results.operator_derefs.contains(&key);
            match self.tcx().kind(ty) {
                TyKind::Ref(_, Mutability::Not, inner) if through && self.meets(inner, needs) => {
                    self.report_read_through(&read, inner);
                }
                _ if needs == Needs::ComparedRight
                    && !self.results.operator_derefs.contains(&key) => {}
                _ if matches!(needs, Needs::Integer | Needs::Count) => {
                    self.not_shifted(ty, read.op, read.at);
                }
                _ => {
                    let message = format!(
                        "`{}` is checked before this operand is known to be `{}`; write the type \
                         where the value gets its name",
                        read.op,
                        self.show(ty)
                    );
                    self.emit(codes::E0710, read.at, message);
                }
            }
        }
    }

    fn meets(&self, ty: Ty, needs: Needs) -> bool {
        match needs {
            Needs::Integer | Needs::Count => self.integer_like(ty),
            Needs::Bits => self.bit_operand(ty),
            Needs::Number => self.is_numeric(ty),
            Needs::Compared | Needs::ComparedRight => {
                self.is_primitive(ty)
                    || matches!(self.tcx().kind_ref(ty), TyKind::Ptr(..) | TyKind::FnPtr(..))
            }
        }
    }

    /// An integer, or a type not known yet.
    pub(super) fn integer_like(&self, ty: Ty) -> bool {
        matches!(
            self.tcx().kind_ref(self.infcx.resolve(ty)),
            TyKind::Int(_) | TyKind::Uint(_) | TyKind::Infer(_)
        )
    }

    /// A type `& | ^` applies to: an integer or `bool`.
    pub(super) fn bit_operand(&self, ty: Ty) -> bool {
        matches!(
            self.tcx().kind_ref(self.infcx.resolve(ty)),
            TyKind::Int(_) | TyKind::Uint(_) | TyKind::Bool | TyKind::Infer(_)
        )
    }

    /// `W0006`: an operator with a reference to a primitive on either side
    /// reads through it, as Rust's `&i32 + &i32` does; the canonical form
    /// writes the `*` (SPEC §2.1). Returns the operand types the operator sees.
    pub(super) fn operator_derefs(
        &mut self,
        op: BinOp,
        lhs: &HirExpr,
        left: Ty,
        rhs: &HirExpr,
        right: Ty,
    ) -> (Ty, Ty) {
        let peeled = |this: &Self, ty: Ty| match this.tcx().kind(this.infcx.resolve(ty)) {
            TyKind::Ref(_, _, inner) if this.is_primitive(inner) => Some(inner),
            _ => None,
        };
        let (l, r) = (peeled(self, left), peeled(self, right));
        if l.is_none() && r.is_none() {
            return (left, right);
        }
        if (l.is_none() && !self.is_primitive(left)) || (r.is_none() && !self.is_primitive(right)) {
            return (left, right);
        }
        for (expr, peeled) in [(lhs, l), (rhs, r)] {
            if let Some(inner) = peeled {
                self.read_through(binop_text(op), expr, inner, true);
            }
        }
        (l.unwrap_or(left), r.unwrap_or(right))
    }

    /// Record that the operator `op` reads its operand through a `&inner`.
    /// The `*` is a `certain` fix unless it changes what is evaluated first.
    pub(super) fn read_through(
        &mut self,
        op: &'static str,
        expr: &HirExpr,
        inner: Ty,
        certain: bool,
    ) {
        self.report_read_through(&ReadThrough::new(op, expr, certain), inner);
    }

    fn report_read_through(&mut self, read: &ReadThrough, inner: Ty) {
        let message = format!(
            "`{}` reads through this `&{}`; the canonical form writes `*` before it",
            read.op,
            self.show(inner)
        );
        let span = read.at;
        let at = Span::new(span.file, span.lo, span.lo);
        let end = Span::new(span.file, span.hi, span.hi);
        let mut diag = Diagnostic::warning(codes::W0006, span, message)
            .with_extra("spelling", "operator_deref");
        diag = if read.postfix {
            diag.with_fix(Fix::insert(at, "*"))
        } else {
            diag.with_fix(Fix::insert(at, "*("))
                .with_fix(Fix::insert(end, ")"))
        };
        if !read.certain {
            for fix in &mut diag.fixes {
                fix.confidence = Confidence::Likely;
            }
        }
        self.sink.emit(diag);
        let key = self.hir(read.expr);
        self.results.operator_derefs.insert(key);
    }

    /// Record an operator on a type parameter or an ADT as a call of the
    /// trait's method, which mono resolves once the type is known.
    pub(super) fn operator_method(
        &mut self,
        expr: &HirExpr,
        name: &str,
        method: &str,
        lhs: Ty,
        rhs: Option<Ty>,
    ) {
        if matches!(self.tcx().kind_ref(lhs), TyKind::Error | TyKind::Infer(_)) {
            return;
        }
        let Some(trait_) = probe::named(self.ctxt, name, DefKind::Trait) else {
            return;
        };
        let pkg = self.ctxt.pkg();
        let Some(&def) = pkg.children(trait_).iter().find(|&&child| {
            let data = pkg.def(child);
            data.kind == DefKind::AssocFn && data.name.as_str() == method
        }) else {
            return;
        };
        // A trait's items see its own arguments, then `Self`.
        let mut args: Vec<GenericArg> = rhs.into_iter().map(GenericArg::Ty).collect();
        args.push(GenericArg::Ty(lhs));
        let key = self.hir(expr.id);
        self.results.method_resolutions.insert(
            key,
            MethodResolution {
                def,
                substs: Substs::new(args),
                kind: MethodKind::Trait,
            },
        );
    }

    /// The type an operator trait's method returns for `ty`.
    /// Resolve a unary or binary operator through the trait that defines it.
    pub(super) fn operator(&mut self, name: &str, lhs: Ty, rhs: Option<Ty>, span: Span) -> Ty {
        // An operand that already failed to check says nothing new.
        if lhs.has_error(self.tcx()) || rhs.is_some_and(|rhs| rhs.has_error(self.tcx())) {
            return self.error_ty();
        }
        let lhs = self.normalize(self.infcx.resolve(lhs));
        let rhs = rhs.map(|rhs| self.normalize(self.infcx.resolve(rhs)));
        if let Some(rhs) = rhs {
            self.bound_decides(name, lhs, rhs);
        }
        let args: Vec<Ty> = rhs.into_iter().collect();
        let Some(obligation) = self.obligation(name, lhs, &args) else {
            let message = self.operator_message(name, lhs, rhs);
            self.emit(codes::E0715, span, message);
            return self.error_ty();
        };
        let mut selected = self.solver().select(&obligation, &self.param_env);
        // Several impls fit an open literal: take the one for its default.
        if matches!(selected, Err(SelectionError::Ambiguous)) {
            let usual = self.solver().at_default(&obligation);
            if let Some(usual) = usual {
                let found = self.solver().select(&usual, &self.param_env);
                if found.is_ok() {
                    for ty in std::iter::once(lhs).chain(args.iter().copied()) {
                        for var in self.open_vars(ty) {
                            if self.infcx.var_kind_of(var) == Some(VarKind::Int) {
                                self.infcx.default_int(var);
                            }
                        }
                    }
                    self.infcx.unify(lhs, usual.self_ty);
                    for (&given, usual) in args.iter().zip(usual.substs.tys()) {
                        self.infcx.unify(given, usual);
                    }
                    selected = found;
                }
            }
        }
        match selected {
            Ok(source) => {
                if !self.unify_impl_args(&source, &obligation) {
                    let message = self.operator_message(name, lhs, rhs);
                    self.emit(codes::E0715, span, message);
                    return self.error_ty();
                }
                self.recheck_open(&source, &obligation, span);
                let output = self
                    .solver()
                    .assoc_type_of(&obligation, "Output", &self.param_env);
                match (output, source) {
                    (Some(output), _) => output,
                    // `T: Add` alone does not say that the sum is a `T`.
                    (None, ImplSource::Param(_)) if name != "PartialEq" && name != "PartialOrd" => {
                        let mut args = vec![GenericArg::Ty(lhs)];
                        args.extend(obligation.substs.0.iter().copied());
                        self.tcx().intern(TyKind::Projection {
                            trait_: obligation.trait_,
                            substs: Substs::new(args),
                            name: Symbol::intern("Output"),
                        })
                    }
                    (None, _) => lhs,
                }
            }
            Err(SelectionError::Overflow) => {
                let message = format!("`{name}` for `{}` needs itself", self.show(lhs));
                self.emit(codes::E0723, span, message);
                self.error_ty()
            }
            Err(SelectionError::Ambiguous) => {
                let message = format!(
                    "more than one `{name}` impl applies to `{}`",
                    self.show(lhs)
                );
                self.emit(codes::E0714, span, message);
                self.error_ty()
            }
            Err(SelectionError::NotImplemented) => {
                let message = self.operator_message(name, lhs, rhs);
                let mut diag = Diagnostic::error(codes::E0715, span, message);
                // `s == arc` where the other side derefs to a type
                // that compares: `*arc`.
                if let Some(note) = rhs.and_then(|rhs| self.deref_operand_note(name, lhs, rhs)) {
                    diag = diag.with_extra("note", note);
                }
                // `==`/`<` of a type that could derive the trait.
                if rhs == Some(lhs) {
                    if let Some(fix) = self.derive_fix(lhs, name) {
                        diag = diag
                            .with_extra("note", format!("add `#[derive({name})]`"))
                            .with_fix(fix);
                    }
                }
                self.sink.emit(diag);
                self.error_ty()
            }
        }
    }

    /// The impl that was selected decides the operand a literal is
    /// (`p * 3` with `impl Mul<i32> for P`, `w += Wrapping(1)`). `false` when
    /// it cannot be both operands at once.
    pub(super) fn unify_impl_args(&mut self, source: &ImplSource, obligation: &TraitRef) -> bool {
        let ImplSource::Impl(id, substs) = source else {
            return true;
        };
        let Some(reference) = self.ctxt.impl_trait_ref(*id) else {
            return true;
        };
        let declared = std::iter::once(reference.self_ty).chain(reference.substs.tys());
        let given = std::iter::once(obligation.self_ty).chain(obligation.substs.tys());
        let pairs: Vec<(Ty, Ty)> = declared.zip(given).collect();
        pairs.into_iter().all(|(declared, given)| {
            let tcx = self.tcx();
            let declared = self.normalize(substs.subst(tcx, declared));
            let open = |ty: Ty| self.infcx.resolve(ty).has_infer(tcx);
            (!open(given) && !open(declared)) || self.infcx.unify(given, declared)
        })
    }

    /// The one bound on `lhs` that can take `rhs` decides its open types
    /// (`t * 2.0` with `T: Mul<f64>`, or with a `t` that is an `impl Mul<f64>`).
    fn bound_decides(&mut self, name: &str, lhs: Ty, rhs: Ty) {
        let rhs = self.infcx.resolve(rhs);
        if !rhs.has_infer(self.tcx()) {
            return;
        }
        let Some(obligation) = self.obligation(name, lhs, &[rhs]) else {
            return;
        };
        let lhs = self.infcx.resolve(lhs);
        let promised = self.solver().opaque_env(lhs);
        let mut fits: Vec<Ty> = (self.param_env.iter().chain(&promised))
            .filter(|bound| {
                bound.trait_ == obligation.trait_
                    && crate::impls::alike(self.tcx(), bound.self_ty, lhs)
            })
            .filter_map(|bound| bound.substs.tys().next())
            .filter(|&want| self.could_unify(want, rhs))
            .collect();
        fits.dedup();
        if let [only] = fits[..] {
            self.infcx.unify(only, rhs);
        }
    }

    /// An impl chosen while an operand was open: its where-clauses decide what
    /// they can and are checked once the body's types are known (`-V(1)` whose
    /// literal becomes a `u8`).
    fn recheck_open(&mut self, source: &ImplSource, obligation: &TraitRef, span: Span) {
        let tcx = self.tcx();
        let open = std::iter::once(obligation.self_ty)
            .chain(obligation.substs.tys())
            .any(|ty| ty.has_infer(tcx));
        if let (true, ImplSource::Impl(id, substs)) = (open, source) {
            self.register_predicates(*id, substs, span);
        }
    }

    /// Which operand of `lhs <op> rhs` to deref (`*rhs`, as many
    /// times as it takes) so the operator applies.
    pub(super) fn deref_operand_note(&mut self, name: &str, lhs: Ty, rhs: Ty) -> Option<String> {
        if !matches!(name, "PartialEq" | "PartialOrd") {
            return None;
        }
        for (side, base, other) in [("right", rhs, lhs), ("left", lhs, rhs)] {
            let mut ty = base;
            for depth in 1..=3 {
                ty = match probe::deref_once(self.ctxt, ty) {
                    Some(inner) => inner,
                    None => self.overloaded_deref(ty)?.0,
                };
                ty = self.infcx.resolve(ty);
                let (l, r) = if side == "right" {
                    (other, ty)
                } else {
                    (ty, other)
                };
                let fits = self
                    .obligation(name, l, &[r])
                    .is_some_and(|ob| self.solver().select(&ob, &self.param_env).is_ok());
                if fits {
                    let (op, stars) = (
                        if name == "PartialEq" { "==" } else { "<" },
                        "*".repeat(depth),
                    );
                    let example = if side == "right" {
                        format!("a {op} {stars}b")
                    } else {
                        format!("{stars}a {op} b")
                    };
                    return Some(format!(
                        "`{}` derefs to `{}`: deref the {side} operand (`{example}`)",
                        self.show(base),
                        self.show(ty),
                    ));
                }
            }
        }
        None
    }

    /// `E0715`'s message: an operator names both types it was given.
    pub(super) fn operator_message(&self, name: &str, lhs: Ty, rhs: Option<Ty>) -> String {
        match rhs {
            Some(rhs) => format!(
                "`{}` does not implement `{name}<{}>`",
                self.show(lhs),
                self.show(rhs)
            ),
            None => format!("`{}` does not implement `{name}`", self.show(lhs)),
        }
    }

    /// `a += b` on a type that is not a primitive, through `AddAssign` and
    /// its kin. `false` when no impl applies.
    pub(super) fn assign_operator(
        &mut self,
        expr: &HirExpr,
        op: AssignOp,
        left: Ty,
        right: Ty,
    ) -> bool {
        let (name, method) = match op {
            AssignOp::Assign => return false,
            AssignOp::AddAssign => ("AddAssign", "add_assign"),
            AssignOp::SubAssign => ("SubAssign", "sub_assign"),
            AssignOp::MulAssign => ("MulAssign", "mul_assign"),
            AssignOp::DivAssign => ("DivAssign", "div_assign"),
            AssignOp::RemAssign => ("RemAssign", "rem_assign"),
            AssignOp::BitAndAssign => ("BitAndAssign", "bitand_assign"),
            AssignOp::BitOrAssign => ("BitOrAssign", "bitor_assign"),
            AssignOp::BitXorAssign => ("BitXorAssign", "bitxor_assign"),
            AssignOp::ShlAssign => ("ShlAssign", "shl_assign"),
            AssignOp::ShrAssign => ("ShrAssign", "shr_assign"),
        };
        self.bound_decides(name, left, right);
        let right = self.infcx.resolve(right);
        let Some(obligation) = self.obligation(name, left, &[right]) else {
            return false;
        };
        let source = match self.solver().select(&obligation, &self.param_env) {
            Ok(source) => source,
            Err(SelectionError::Ambiguous) => match self.only_for_right(&obligation) {
                Some(source) => source,
                None => return false,
            },
            Err(_) => return false,
        };
        if !self.unify_impl_args(&source, &obligation) {
            return false;
        }
        self.recheck_open(&source, &obligation, expr.span);
        self.operator_method(expr, name, method, left, Some(right));
        true
    }

    /// The one impl for an open left side whose own bounds can hold at the right side's type:
    /// `Wrapping<_> += Wrapping<_>` is not `AddAssign<T> for Wrapping<T>` with `T: WrapInt`.
    fn only_for_right(&self, obligation: &TraitRef) -> Option<ImplSource> {
        let tcx = self.tcx();
        let TyKind::Adt(adt, _) = tcx.kind(self.infcx.resolve(obligation.self_ty)) else {
            return None;
        };
        let blanket = (self.ctxt.impls_of_trait(obligation.trait_).iter()).filter(|&&id| {
            (self.ctxt.impl_trait_ref(id))
                .is_some_and(|head| !matches!(tcx.kind_ref(head.self_ty), TyKind::Adt(..)))
        });
        let mut fitting = (self.ctxt.impls_of_trait_for(obligation.trait_, adt).iter())
            .chain(blanket)
            .filter_map(|&id| {
                let head = self.ctxt.impl_trait_ref(id)?;
                self.solver().header_fits(id, head, obligation)?;
                let mut met = vec![None; self.ctxt.generics_of(id).params.len()];
                let sides = (head.substs.tys().chain([head.self_ty]))
                    .zip(obligation.substs.tys().chain([obligation.self_ty]));
                for (have, want) in sides {
                    probe::match_ty(self.ctxt, have, self.infcx.resolve(want), &mut met);
                }
                // A parameter that only the bounds decide leaves the impl possible.
                if met.iter().any(Option::is_none) {
                    return Some(None);
                }
                let substs = self.solver().substs_of(id, &met);
                let never = self.ctxt.predicates_of(id).iter().any(|bound| {
                    matches!(
                        self.solver()
                            .select(&self.solver().substitute(bound, &substs), &self.param_env),
                        Err(SelectionError::NotImplemented)
                    )
                });
                (!never).then_some(Some(ImplSource::Impl(id, substs)))
            });
        match (fitting.next(), fitting.next()) {
            (Some(only), None) => only,
            _ => None,
        }
    }

    /// Whether an operator on `ty` is looked up through its trait.
    pub(super) fn overloadable(&self, ty: Ty) -> bool {
        matches!(
            self.tcx().kind_ref(self.infcx.resolve(ty)),
            TyKind::Adt(..) | TyKind::Param(..) | TyKind::Ref(..) | TyKind::Opaque(..)
        ) && !self.is_primitive(ty)
    }

    pub(super) fn assign(
        &mut self,
        expr: &HirExpr,
        op: AssignOp,
        lhs: &HirExpr,
        rhs: &HirExpr,
    ) -> Ty {
        let mut_static = match lhs.kind {
            ExprKind::Res(Res::Def(id), _) => self.is_mut_static(id),
            _ => false,
        };
        if !is_place(lhs) && !mut_static {
            self.emit(
                codes::E0712,
                lhs.span,
                "the left-hand side of an assignment must be a place",
            );
        }
        let left = self.check_expr(lhs, None);
        self.check_deref_mut(lhs, "assign");
        let overloaded = op != AssignOp::Assign && self.overloadable(left);
        // Any other compound assignment may read its value through a `&`.
        let plain = (op == AssignOp::Assign).then_some(left);
        let right = self.check_expr(rhs, plain);
        if overloaded {
            let (left, right) = (self.infcx.resolve(left), self.infcx.resolve(right));
            if right.has_error(self.tcx()) || self.assign_operator(expr, op, left, right) {
                return self.unit();
            }
        } else {
            let right = match self.tcx().kind(self.infcx.resolve(right)) {
                TyKind::Ref(_, Mutability::Not, inner)
                    if op != AssignOp::Assign && self.is_primitive(inner) =>
                {
                    self.read_through("the assignment", rhs, inner, effect_free(rhs));
                    inner
                }
                _ => right,
            };
            // As in `a << b`, a count may be any integer type.
            if matches!(op, AssignOp::ShlAssign | AssignOp::ShrAssign) {
                self.shift_operand(left, assign_text(op), lhs, Needs::Integer);
                self.shift_operand(right, assign_text(op), rhs, Needs::Count);
                return self.unit();
            }
            self.unify_expect(left, right, rhs.span);
        }
        if op != AssignOp::Assign {
            let resolved = self.infcx.resolve(left);
            let compound = matches!(
                op,
                AssignOp::AddAssign
                    | AssignOp::SubAssign
                    | AssignOp::MulAssign
                    | AssignOp::DivAssign
                    | AssignOp::RemAssign
            );
            let ok = if compound {
                self.is_numeric(resolved)
            } else {
                self.bit_operand(resolved)
            };
            if ok {
                let needs = if compound { Needs::Number } else { Needs::Bits };
                self.open_operand(left, assign_text(op), lhs, needs);
            } else {
                let is_string = matches!(
                    self.tcx().kind(resolved),
                    TyKind::Adt(id, _) if self.ctxt.lang_name(id) == Some("String")
                );
                let hint = if is_string && op == AssignOp::AddAssign {
                    "; append with `.push_str(…)`"
                } else {
                    ""
                };
                let message = format!(
                    "compound assignment on `{}` needs its `std::ops` `*Assign` impl{hint}",
                    self.show(resolved)
                );
                self.emit(codes::E0710, lhs.span, message);
            }
        }
        self.unit()
    }
}
