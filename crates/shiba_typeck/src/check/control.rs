//! Arrays, struct literals, branches, loops and ranges.

use super::{
    codes, exhaust, fn_item_tail, probe, regions_in, Checker, CondPart, DefId, DefKind, Diagnostic,
    ExprKind, Fix, Folder, GenericArg, HirBlock, HirExpr, HirPat, HirType, InferCtxt, IntTy, Label,
    Mutability, Package, Res, Span, Substs, Symbol, TraitRef, Ty, TyKind, Unnamed, VarKind,
    MAX_GUARDED_ALTERNATIVES,
};
use crate::binding::Binding;

impl Checker<'_, '_> {
    // ---- aggregates -------------------------------------------------------

    pub(super) fn array(&mut self, items: &[HirExpr], span: Span, expected: Option<Ty>) -> Ty {
        let Some(first) = items.first() else {
            // `[]` takes its element type, and its zero length, from an
            // expected array type: a `let` annotation, a parameter, a return
            // type or a struct field. A non-zero length is the caller's
            // mismatch to report.
            if let Some(expected) = expected {
                if let TyKind::Array(elem, _) = self.tcx().kind(self.infcx.resolve(expected)) {
                    return self.tcx().array(elem, 0);
                }
            }
            if expected.is_none_or(|ty| {
                matches!(
                    self.tcx().kind_ref(self.infcx.resolve(ty)),
                    TyKind::Infer(_)
                )
            }) {
                let elem = self.infcx.var_at(VarKind::General, span);
                return self.tcx().array(elem, 0);
            }
            self.emit(
                codes::E0710,
                span,
                "an empty array literal needs a type annotation",
            );
            return self.tcx().array(self.error_ty(), 0);
        };
        // An expected element type is each element's coercion site.
        let expected_elem = expected.and_then(|ty| match self.tcx().kind(self.infcx.resolve(ty)) {
            TyKind::Array(elem, _) => Some(elem),
            _ => None,
        });
        let mut elem = match expected_elem {
            Some(elem) => {
                // The element type stays the expected one. Letting the
                // unification result win turns it into the higher-ranked form
                // the first element's own type has, and every later element is
                // then judged against that instead of the instance written.
                let ty = self.check_expr(first, Some(elem));
                self.unify_expect(elem, ty, first.span);
                elem
            }
            None => self.check_expr(first, None),
        };
        let mut reported = false;
        for (at, item) in items.iter().enumerate().skip(1) {
            // One that never gives a value says nothing about the type.
            if expected_elem.is_none() && self.is_never(elem) {
                elem = self.check_expr(item, None);
                continue;
            }
            // Function items join as a `fn` pointer.
            if expected_elem.is_none() && self.joins_as_pointer(elem) {
                let ty = self.check_expr(item, None);
                if let Some(pointer) = self.join_fn_items(elem, ty) {
                    // Joining an item with a pointer instance is a LUB,
                    // so a `for<'x>` item and a `fn(&'a str)` instance have
                    // none — the check the unify path below makes.
                    reported |= self.join_lub(elem, ty, item.span);
                    for item in &items[..=at] {
                        self.reify_tail(item, pointer);
                    }
                    elem = pointer;
                } else {
                    self.unify_expect(elem, ty, item.span);
                }
                continue;
            }
            if expected_elem.is_none() && self.joins_by_deref(elem) {
                let ty = self.check_expr(item, None);
                match self.join_deref(elem, ty) {
                    Some(target) => {
                        for item in &items[..at] {
                            self.deref_tail(item, target);
                        }
                        elem = target;
                    }
                    None => self.join_behind(elem, ty, item),
                }
                continue;
            }
            // A later element is still checked with `elem` as its
            // expectation, so a `fn` item in a tuple element reifies to the
            // pointer (a bare `check_expr(item, None)` leaves it an item). The
            // higher-ranked-vs-instance half is `lub_binders` below.
            let ty = self.check_expr(item, Some(elem));
            let natural = self.natural(item.id).unwrap_or(ty);
            // One error per literal: a later element meets the pointer the
            // join made and would report the same mismatch again.
            if !reported {
                reported = self.lub_binders(expected_elem.unwrap_or(elem), natural, item.span);
            }
            self.unify_expect(elem, ty, item.span);
        }
        let elem = self.part_ty(elem, expected_elem, span);
        self.tcx().array(elem, items.len() as u64)
    }

    /// The LUB check two elements or branches that join as a `fn`
    /// pointer still owe. An item's own pointer is `for<'x>`; an instance
    /// `fn(&'a str) -> &'a str` is not, and rustc has no LUB for the pair, so
    /// `[id, h]` and `if b { id } else { h }` are E0308 there.
    pub(super) fn join_lub(&mut self, first: Ty, second: Ty, span: Span) -> bool {
        let (first, second) = (self.infcx.resolve(first), self.infcx.resolve(second));
        let tcx = self.tcx();
        match (tcx.kind(first), tcx.kind(second)) {
            // The pointer's regions are what the comparison needs.
            (TyKind::FnPtr(..), TyKind::FnDef(..)) => self.lub_binders(first, second, span),
            (TyKind::FnDef(..), TyKind::FnPtr(..)) => self.lub_binders(second, first, span),
            _ => false,
        }
    }

    pub(super) fn array_len(&mut self, expr: &HirExpr) -> Ty {
        if self.ambiguous_len(expr) {
            return self.tcx().const_usize(0);
        }
        if let Some(len) = crate::lower::array_len(self.ctxt, self.owner, expr) {
            len
        } else {
            let (code, message) = crate::lower::length_error(self.ctxt, self.owner, expr);
            self.emit(code, expr.span, message);
            self.tcx().const_usize(0)
        }
    }

    pub(super) fn struct_lit(
        &mut self,
        res: &Res,
        args: &Option<Vec<HirType>>,
        fields: &[(shiba_ast::Ident, HirExpr)],
        base: &Option<Box<HirExpr>>,
        span: Span,
        expected: Option<Ty>,
    ) -> Ty {
        let Some(id) = res.def() else {
            if *res == Res::SelfTy {
                self.emit(codes::E0701, span, "`Self` is not a struct");
            }
            return self.error_ty();
        };
        let data = self.ctxt.pkg().def(id);
        if !matches!(data.kind, DefKind::Struct | DefKind::Variant) {
            let message = format!("`{}` is not a struct", data.name);
            self.emit(codes::E0701, span, message);
            return self.error_ty();
        }
        let (adt_id, variant_id) = if data.kind == DefKind::Variant {
            (data.parent.expect("a variant has a parent"), id)
        } else {
            (id, id)
        };
        let adt_ty = self.fresh_adt_ty(adt_id, args, span);
        self.expect_adt(adt_ty, expected);
        let substs = match self.tcx().kind(adt_ty) {
            TyKind::Adt(_, substs) => substs,
            _ => Substs::empty(),
        };
        self.register_adt_predicates(adt_id, &substs, span);
        let declared = self
            .ctxt
            .adt_def(adt_id)
            .and_then(|adt| {
                adt.variants
                    .iter()
                    .find(|variant| variant.def_id == variant_id)
                    .cloned()
            })
            .map(|variant| variant.fields)
            .unwrap_or_default();
        for (name, value) in fields {
            if let Some(field) = declared.iter().find(|field| field.name == name.name) {
                self.check_visible(field.def_id, name.span);
                let expected = self.ctxt.field_ty(field, &substs);
                let actual = self.check_expr(value, Some(expected));
                self.unify_expect(expected, actual, value.span);
            } else {
                let message = format!(
                    "`{}` has no field `{}`",
                    self.tcx().def_name(adt_id),
                    name.name
                );
                self.emit(codes::E0721, name.span, message);
            }
        }
        if let Some(base) = base {
            // The base may hold another variant (rustc's E0436).
            if data.kind == DefKind::Variant {
                let message = "`..` takes the other fields from a struct, not from an enum";
                self.emit(codes::E0701, base.span, message);
            }
            let ty = self.check_expr(base, Some(adt_ty));
            self.unify_expect(adt_ty, ty, base.span);
        } else {
            let mut separate = !fields.is_empty();
            for field in &declared {
                if fields.iter().any(|(name, _)| name.name == field.name) {
                    continue;
                }
                // Each inserted field follows a written one or another fix's.
                let comma = if separate { ", " } else { "" };
                separate = true;
                let at = Span::new(
                    span.file,
                    span.hi.saturating_sub(1),
                    span.hi.saturating_sub(1),
                );
                let diag = Diagnostic::error(
                    codes::E0720,
                    span,
                    format!(
                        "the field `{}` is missing from this `{}` literal",
                        field.name,
                        self.tcx().def_name(adt_id)
                    ),
                )
                .with_fix(Fix::insert(at, format!("{comma}{}: todo()", field.name)));
                self.sink.emit(diag);
            }
        }
        adt_ty
    }

    pub(super) fn if_expr(
        &mut self,
        cond: &HirExpr,
        then: &HirBlock,
        otherwise: &Option<Box<HirExpr>>,
        expected: Option<Ty>,
        value_unused: bool,
    ) -> Ty {
        self.check_expr(cond, Some(self.bool_ty()));
        self.if_branches(then, otherwise, expected, value_unused)
    }

    /// A let-chain head: `bool` parts, and `let` patterns checked as
    /// a `match` arm's, without exhaustiveness.
    pub(super) fn cond_parts(&mut self, parts: &[CondPart]) {
        for part in parts {
            match part {
                CondPart::Expr(value) => {
                    self.check_expr(value, Some(self.bool_ty()));
                }
                CondPart::Let(pat, value) => {
                    let ty = self.check_expr(value, None);
                    let ty = self.matched_ty(ty, [pat]);
                    self.check_pat(pat, ty);
                    if pat.has_ref_mut() {
                        self.check_deref_mut(value, "borrow as mutable");
                    }
                }
            }
        }
    }

    pub(super) fn if_branches(
        &mut self,
        then: &HirBlock,
        otherwise: &Option<Box<HirExpr>>,
        expected: Option<Ty>,
        value_unused: bool,
    ) -> Ty {
        // An `if` with no `else` has no value to give, so its `then`
        // block's value is unused. Neither has an `if` in statement position,
        // whose branches are statements in disguise.
        // An `if` with no `else` where `()` is wanted, whose block ends
        // in a value: say why, and offer the discard.
        let unit_wanted = otherwise.is_none()
            && !value_unused
            && expected.is_some_and(|ty| self.is_unit(self.infcx.resolve(ty)));
        let expected = if fn_item_tail(then) {
            self.unless_open(expected)
        } else {
            expected
        };
        let then_expected = if unit_wanted { None } else { expected };
        let then_ty = if value_unused {
            self.check_unused_block(then)
        } else {
            self.check_block(then, then_expected, false, otherwise.is_none())
        };
        if let (true, Some(tail)) = (unit_wanted, &then.tail) {
            let resolved = self.infcx.resolve(then_ty);
            let concrete = !matches!(self.tcx().kind_ref(resolved), TyKind::Infer(_));
            if concrete && !self.is_unit(resolved) && !self.is_never(resolved) {
                let at = Span::new(tail.span.file, tail.span.lo, tail.span.lo);
                self.sink.emit(
                    Diagnostic::error(
                        codes::E0710,
                        tail.span,
                        "this `if` has no `else`, so its block must end in `()`, not a value",
                    )
                    .with_extra(
                        "note",
                        "the value is unused: discard it with `let _ =`, or add an `else`",
                    )
                    .with_fix(Fix::insert(at, "let _ = ")),
                );
                return self.unit();
            }
        }
        let Some(otherwise) = otherwise else {
            if !value_unused {
                let unit = self.unit();
                if !self.is_never(then_ty) {
                    self.unify_expect(then_ty, unit, then.span);
                }
                return unit;
            }
            // With no `else` it can complete, so `()` even when
            // `then` is `!`.
            return self.unit();
        };
        if value_unused {
            let else_ty = match &otherwise.kind {
                // `else if` and `else if let`: the chain is one statement.
                ExprKind::If(..) | ExprKind::IfChain(..) | ExprKind::Match(..) => {
                    self.check_stmt_expr(otherwise)
                }
                ExprKind::Block(block) => self.check_unused_block(block),
                _ => self.check_expr(otherwise, expected),
            };
            return if self.is_never(then_ty) && self.is_never(else_ty) {
                self.never()
            } else {
                self.unit()
            };
        }
        // Two function items join as a `fn` pointer.
        let by_deref = expected.is_none() && self.joins_by_deref(then_ty);
        let wanted = match expected {
            None if by_deref || self.joins_as_pointer(then_ty) || self.is_never(then_ty) => None,
            _ => expected.or(Some(then_ty)),
        };
        let else_ty = self.check_expr(otherwise, wanted);
        if by_deref {
            if let Some(target) = self.join_deref(then_ty, else_ty) {
                self.deref_block(then, target);
                return target;
            }
            self.join_behind(then_ty, else_ty, otherwise);
            return then_ty;
        }
        if let Some(pointer) = self.join_fn_items(then_ty, else_ty) {
            // A join is still a LUB, so an item's `for<'x>` pointer and
            // an instance have none.
            self.join_lub(then_ty, else_ty, otherwise.span);
            self.reify_block(then, pointer);
            self.reify_tail(otherwise, pointer);
            return pointer;
        }
        // With no expected type the first branch fixes it, as an array
        // literal's first element does, so an instance `fn(&'a str)` and a
        // `for<'x>` pointer have no join (rustc E0308).
        if expected.is_none() && !self.is_fn_item(then_ty) {
            let natural = self.natural(otherwise.id).unwrap_or(else_ty);
            self.lub_binders(then_ty, natural, otherwise.span);
        }
        // A diverging `then` says nothing about the type.
        if self.is_never(then_ty) {
            return else_ty;
        }
        self.unify_expect(then_ty, else_ty, otherwise.span);
        then_ty
    }

    pub(super) fn match_expr(
        &mut self,
        scrutinee: &HirExpr,
        arms: &[shiba_hir::HirArm],
        expected: Option<Ty>,
        span: Span,
        value_unused: bool,
    ) -> Ty {
        let scrutinee_ty = self.check_expr(scrutinee, None);
        let scrutinee_ty = self.matched_ty(scrutinee_ty, arms.iter().map(|arm| &arm.pat));
        let mut result: Option<Ty> = None;
        let mut all_never = true;
        let expected = if arms.iter().any(|arm| fn_item_tail(&arm.body)) {
            self.unless_open(expected)
        } else {
            expected
        };
        let mut reported = false;
        for (at, arm) in arms.iter().enumerate() {
            self.check_pat(&arm.pat, scrutinee_ty);
            if arm.pat.has_ref_mut() {
                self.check_deref_mut(scrutinee, "borrow as mutable");
            }
            if let Some(guard) = &arm.guard {
                self.check_expr(guard, Some(self.bool_ty()));
                // A guarded arm is lowered once per combination of its binding
                // or-patterns' alternatives; bound that.
                let count = arm.pat.or_alternative_count();
                if count > MAX_GUARDED_ALTERNATIVES {
                    let message = format!(
                        "this guarded pattern has {count} combinations of or-pattern alternatives that bind; at most {MAX_GUARDED_ALTERNATIVES} are supported: split the arm, or move the or-patterns into the guard"
                    );
                    self.emit(codes::E0335, arm.pat.span, message);
                }
            }
            if arm.diverges {
                let ty = self.check_block(&arm.body, None, false, false);
                let resolved = self.infcx.resolve(ty);
                if !matches!(self.tcx().kind_ref(resolved), TyKind::Never | TyKind::Error) {
                    let at = arm
                        .body
                        .tail
                        .as_ref()
                        .map_or(arm.body.span, |tail| tail.span);
                    let message = format!(
                        "expected `!`, found `{}`: the `else` of `let ... else` must not complete",
                        self.show(ty)
                    );
                    self.emit(codes::E0710, at, message);
                }
                continue;
            }
            if value_unused {
                // A statement's arms are statements in disguise, and
                // so is the `else if` an `if let` chains to.
                let chained = arm.body.tail.as_deref().filter(|tail| {
                    arm.sugar
                        && arm.body.stmts.is_empty()
                        && tail.span == arm.body.span
                        && matches!(
                            tail.kind,
                            ExprKind::If(..) | ExprKind::IfChain(..) | ExprKind::Match(..)
                        )
                });
                let ty = match chained {
                    Some(tail) => {
                        let ty = self.check_stmt_expr(tail);
                        self.record(arm.body.id, ty);
                        ty
                    }
                    None => self.check_unused_block(&arm.body),
                };
                all_never = all_never && self.is_never(ty);
                continue;
            }
            // A diverging arm says nothing about the type.
            let known = result.filter(|&ty| !self.is_never(self.infcx.resolve(ty)));
            let by_deref = match known {
                Some(ty) if expected.is_none() && self.joins_by_deref(ty) => Some(ty),
                _ => None,
            };
            let wanted = match known {
                Some(ty) if expected.is_none() && self.joins_as_pointer(ty) => None,
                _ if by_deref.is_some() => None,
                _ => known.or(expected),
            };
            let arm_ty = self.check_block(&arm.body, wanted, false, false);
            if let Some(previous) = by_deref {
                if let Some(target) = self.join_deref(previous, arm_ty) {
                    for arm in &arms[..at] {
                        self.deref_block(&arm.body, target);
                    }
                    result = Some(target);
                } else if !self.join_behind_block(previous, arm_ty, &arm.body) {
                    self.unify_expect(previous, arm_ty, arm.span);
                }
                continue;
            }
            let joined = result.and_then(|previous| self.join_fn_items(previous, arm_ty));
            if let Some(pointer) = joined {
                // As in `if`, the join owes the LUB check.
                if let Some(previous) = result {
                    reported |= self.join_lub(previous, arm_ty, arm.body.span);
                }
                for arm in &arms[..=at] {
                    self.reify_block(&arm.body, pointer);
                }
                result = joined;
                continue;
            }
            result = Some(match result {
                Some(previous) => {
                    // A `{ .. }` arm coerces its tail inside the block.
                    let bare = arm
                        .body
                        .tail
                        .as_ref()
                        .filter(|tail| arm.body.stmts.is_empty() && tail.span == arm.body.span);
                    if !reported {
                        if let Some(natural) = bare.and_then(|tail| self.natural(tail.id)) {
                            reported = self.lub_binders(previous, natural, arm.span);
                        }
                    }
                    // A diverging first arm says nothing about the type.
                    if self.is_never(previous) {
                        arm_ty
                    } else {
                        self.unify_expect(previous, arm_ty, arm.span);
                        previous
                    }
                }
                None => arm_ty,
            });
        }
        self.check_exhaustive(arms, scrutinee_ty, span);
        if value_unused {
            return if all_never { self.never() } else { self.unit() };
        }
        result.unwrap_or_else(|| self.never())
    }

    /// `expected`, unless it is a variable: a function item would fix it to
    /// its own type before another branch is seen.
    pub(super) fn unless_open(&self, expected: Option<Ty>) -> Option<Ty> {
        expected.filter(|&ty| {
            !matches!(
                self.tcx().kind_ref(self.infcx.resolve(ty)),
                TyKind::Infer(_)
            )
        })
    }

    pub(super) fn is_fn_item(&self, ty: Ty) -> bool {
        matches!(
            self.tcx().kind_ref(self.infcx.resolve(ty)),
            TyKind::FnDef(..)
        )
    }

    /// A closure that captures nothing, which a `fn` pointer can hold.
    pub(super) fn is_captureless_closure(&self, ty: Ty) -> bool {
        let TyKind::Closure(id, _) = self.tcx().kind(self.infcx.resolve(ty)) else {
            return false;
        };
        self.results
            .closure_captures
            .get(&id)
            .is_some_and(Vec::is_empty)
    }

    /// Whether a branch of this type may join another as a `fn` pointer, so
    /// the next branch must not be checked against it.
    pub(super) fn joins_as_pointer(&self, ty: Ty) -> bool {
        self.is_fn_item(ty) || self.is_captureless_closure(ty)
    }

    /// The `fn` pointer two branches join as: two different function
    /// items, or an item and a pointer of its signature.
    pub(super) fn join_fn_items(&mut self, first: Ty, second: Ty) -> Option<Ty> {
        let (first, second) = (self.infcx.resolve(first), self.infcx.resolve(second));
        let instance = !(self.binds_one(first) && self.binds_one(second));
        let pointer = match (self.tcx().kind(first), self.tcx().kind(second)) {
            (TyKind::FnDef(a, xs), TyKind::FnDef(b, ys)) => {
                let open = first.has_infer(self.tcx()) || second.has_infer(self.tcx());
                if a == b && (xs == ys || open || self.infcx.unify(first, second)) {
                    return None;
                }
                let pointer = self.item_pointer(first, instance)?;
                self.item_pointer(second, instance)?;
                pointer
            }
            (TyKind::FnDef(..), TyKind::FnPtr(..)) => {
                self.item_pointer(first, instance)?;
                second
            }
            // An item and a closure that captures nothing join too,
            // at the item's pointer.
            (TyKind::FnDef(..), TyKind::Closure(id, _)) => {
                let pointer = self.item_pointer(first, instance)?;
                if !self.closure_fits(id, pointer) {
                    return None;
                }
                pointer
            }
            (TyKind::Closure(id, _), TyKind::FnDef(..)) => {
                let pointer = self.item_pointer(second, instance)?;
                if !self.closure_fits(id, pointer) {
                    return None;
                }
                pointer
            }
            _ => return None,
        };
        for ty in [first, second] {
            if self.is_fn_item(ty) {
                let have = self.item_pointer(ty, instance)?;
                if !self.infcx.unify(pointer, have) {
                    return None;
                }
            }
        }
        Some(pointer)
    }

    /// Whether the closure `id` may be coerced to the `fn` pointer
    /// `pointer`: it captures nothing and its signature matches.
    pub(super) fn closure_fits(&mut self, id: DefId, pointer: Ty) -> bool {
        let empty = self
            .results
            .closure_captures
            .get(&id)
            .is_some_and(Vec::is_empty);
        let Some((params, ret)) = self.results.closure_sigs.get(&id).cloned() else {
            return false;
        };
        let TyKind::FnPtr(inputs, output) = self.tcx().kind(pointer) else {
            return false;
        };
        let (inputs, output) = (inputs.clone(), output);
        empty
            && params.len() == inputs.len()
            && params
                .iter()
                .zip(&inputs)
                .all(|(param, want)| self.infcx.unify(*param, *want))
            && self.infcx.unify(ret, output)
    }

    /// Whether `ty` is a function with a lifetime in one place of its inputs; that of a
    /// constructor is its type's.
    fn binds_one(&self, ty: Ty) -> bool {
        let TyKind::FnDef(id, _) = self.tcx().kind(ty) else {
            return false;
        };
        let kind = self.ctxt.pkg().def(id).kind;
        if matches!(kind, DefKind::Struct | DefKind::Variant) {
            return false;
        }
        (self.ctxt.fn_sig(id)).is_some_and(|sig| regions_in(self.tcx(), &sig.inputs) == 1)
    }

    /// The `fn` pointer type of a safe function item. As an `instance` its lifetime is one
    /// to infer, as that of a closure or of `id::<&str>` is.
    pub(super) fn item_pointer(&mut self, item: Ty, instance: bool) -> Option<Ty> {
        let TyKind::FnDef(id, substs) = self.tcx().kind(item) else {
            return None;
        };
        // A foreign function is unsafe too.
        if self.ctxt.pkg().def(id).kind == DefKind::ExternFn {
            return None;
        }
        let sig = (self.ctxt.fn_sig(id)).filter(|sig| !sig.is_unsafe)?.clone();
        // `fn(&str) -> &str` binds one lifetime; which of several is which needs their names.
        let tcx = self.tcx();
        let pointer = if regions_in(tcx, &sig.inputs) > 1 {
            let inputs = sig.inputs.iter().map(|&ty| substs.subst(tcx, ty)).collect();
            let output = substs.subst(tcx, sig.output);
            tcx.intern(TyKind::FnPtr(inputs, output))
        } else {
            let pointer = self.reified(id, &substs, &sig);
            match tcx.kind(pointer) {
                TyKind::FnPtr(inputs, output) if instance => {
                    let inputs = inputs.iter().map(|&ty| Unnamed.fold_ty(tcx, ty)).collect();
                    tcx.intern(TyKind::FnPtr(inputs, Unnamed.fold_ty(tcx, output)))
                }
                _ => pointer,
            }
        };
        Some(self.normalize(pointer))
    }

    /// Whether `ty` is a `&` of a type with a `Deref`: the next branch may be a `&` of
    /// its target, which both join as (`[&string, "a"]`).
    pub(super) fn joins_by_deref(&mut self, ty: Ty) -> bool {
        match self.tcx().kind(self.infcx.resolve(ty)) {
            TyKind::Ref(_, Mutability::Not, inner) => {
                let inner = self.infcx.resolve(inner);
                matches!(self.tcx().kind_ref(inner), TyKind::Adt(..))
                    && (probe::deref_once(self.ctxt, inner).is_some()
                        || self.overloaded_deref(inner).is_some())
            }
            _ => false,
        }
    }

    /// The type of `next` when `previous` coerces to it by `Deref`.
    pub(super) fn join_deref(&mut self, previous: Ty, next: Ty) -> Option<Ty> {
        let next = self.infcx.resolve(next);
        let TyKind::Ref(_, _, from) = self.tcx().kind(self.infcx.resolve(previous)) else {
            return None;
        };
        let TyKind::Ref(region, _, to) = self.tcx().kind(next) else {
            return None;
        };
        let to = self.infcx.resolve(to);
        if matches!(self.tcx().kind_ref(to), TyKind::Infer(_)) || self.could_unify(from, to) {
            return None;
        }
        let found = self.deref_chain(from, to, Mutability::Not);
        found.then(|| self.tcx().intern(TyKind::Ref(region, Mutability::Not, to)))
    }

    /// Relate a branch checked with no expectation to the type before it.
    fn join_behind(&mut self, previous: Ty, ty: Ty, expr: &HirExpr) {
        if self.join_deref(ty, previous).is_some() {
            self.deref_tail(expr, previous);
        } else {
            self.unify_expect(previous, ty, expr.span);
        }
    }

    fn join_behind_block(&mut self, previous: Ty, ty: Ty, block: &HirBlock) -> bool {
        let joins = self.join_deref(ty, previous).is_some();
        if joins {
            self.deref_block(block, previous);
        }
        joins
    }

    /// Coerce the reference `block` ends in to `target`.
    fn deref_block(&mut self, block: &HirBlock, target: Ty) {
        if let Some(tail) = &block.tail {
            if self.deref_tail(tail, target) {
                self.record(block.id, target);
            }
        }
    }

    fn deref_tail(&mut self, expr: &HirExpr, target: Ty) -> bool {
        let key = self.hir(expr.id);
        let Some(&natural) = self.results.expr_ty.get(&key) else {
            return false;
        };
        if self.is_never(self.infcx.resolve(natural)) {
            return false;
        }
        match &expr.kind {
            ExprKind::Block(block) | ExprKind::Unsafe(block) => self.deref_block(block, target),
            ExprKind::If(_, then, otherwise) | ExprKind::IfChain(_, then, otherwise) => {
                self.deref_block(then, target);
                if let Some(otherwise) = otherwise {
                    self.deref_tail(otherwise, target);
                }
            }
            ExprKind::Match(_, arms) => {
                for arm in arms {
                    self.deref_block(&arm.body, target);
                }
            }
            ExprKind::Ref(..) => {}
            _ => {
                self.results.ref_coerced_from.entry(key).or_insert(natural);
            }
        }
        self.record(expr.id, target);
        true
    }

    /// Make the function item `block` ends in the `fn` pointer `pointer`.
    pub(super) fn reify_block(&mut self, block: &HirBlock, pointer: Ty) {
        if let Some(tail) = &block.tail {
            if self.reify_tail(tail, pointer) {
                self.record(block.id, pointer);
            }
        }
    }

    pub(super) fn reify_tail(&mut self, expr: &HirExpr, pointer: Ty) -> bool {
        let key = self.hir(expr.id);
        let Some(&natural) = self.results.expr_ty.get(&key) else {
            return false;
        };
        // A closure that captures nothing becomes the pointer too.
        if !self.is_fn_item(natural) && !self.is_captureless_closure(natural) {
            return false;
        }
        match &expr.kind {
            ExprKind::Block(block) | ExprKind::Unsafe(block) => self.reify_block(block, pointer),
            ExprKind::If(_, then, otherwise) | ExprKind::IfChain(_, then, otherwise) => {
                self.reify_block(then, pointer);
                if let Some(otherwise) = otherwise {
                    self.reify_tail(otherwise, pointer);
                }
            }
            ExprKind::Match(_, arms) => {
                for arm in arms {
                    self.reify_block(&arm.body, pointer);
                }
            }
            _ => {
                let natural = self.infcx.resolve(natural);
                self.results.reified_from.insert(key, natural);
            }
        }
        self.record(expr.id, pointer);
        true
    }

    /// Report a `match` that misses a value, or an arm that is unreachable.
    pub(super) fn check_exhaustive(
        &mut self,
        arms: &[shiba_hir::HirArm],
        scrutinee: Ty,
        span: Span,
    ) {
        let ty = self.infcx.resolve(scrutinee);
        // A literal's type is decided by its default, after the body.
        if ty.has_infer(self.tcx()) {
            let arms = arms
                .iter()
                .map(|arm| (arm.pat.clone(), arm.guard.is_some()))
                .collect();
            self.open_matches.push((arms, ty, span));
            return;
        }
        let arms: Vec<(&HirPat, bool)> = arms
            .iter()
            .map(|arm| (&arm.pat, arm.guard.is_some()))
            .collect();
        self.check_arms(&arms, ty, span);
    }

    pub(super) fn check_arms(&mut self, arms: &[(&HirPat, bool)], ty: Ty, span: Span) {
        let ty = self.infcx.resolve(ty);
        if ty.has_infer(self.tcx()) || matches!(self.tcx().kind_ref(ty), TyKind::Error) {
            return;
        }
        let mut normalized = Vec::with_capacity(arms.len());
        for &(pat, guarded) in arms {
            let Some(pats) = exhaust::patterns(self.ctxt, pat, ty) else {
                return;
            };
            normalized.push(exhaust::Arm {
                pats,
                guarded,
                span: pat.span,
            });
        }
        exhaust::check_match(self.ctxt, &normalized, ty, span, self.sink);
    }

    pub(super) fn loop_expr(&mut self, label: Option<&Label>, block: &HirBlock) -> Ty {
        let break_ty = self.infcx.var_at(VarKind::General, block.span);
        self.breaks.push((label.map(|l| l.name), break_ty));
        self.check_unused_block(block);
        self.breaks.pop();
        if self.infcx.resolve(break_ty) == break_ty {
            // A loop with no `break` never returns a value.
            self.infcx.force(break_ty, self.never());
        }
        break_ty
    }

    pub(super) fn for_expr(
        &mut self,
        label: Option<&Label>,
        pat: &HirPat,
        iter: &HirExpr,
        block: &HirBlock,
    ) -> Ty {
        let checked = self.check_expr(iter, None);
        let iter_ty = self.infcx.resolve(checked);
        // An array iterates as the slice it unsizes to; its elements are
        // copied out of it by value.
        let elem = match self.tcx().kind(iter_ty) {
            TyKind::Array(inner, _) => inner,
            TyKind::Ref(region, mutability, inner) => match self.tcx().kind(inner) {
                TyKind::Array(elem, _) => self.tcx().intern(TyKind::Ref(region, mutability, elem)),
                _ => self.iter_elem(iter_ty, iter.span),
            },
            // A range of open integers yields that integer: the body may
            // still decide it (`for i in 0..4 { items[i] }`).
            TyKind::Adt(def, substs)
                if ["Range", "RangeInclusive", "RangeFrom"]
                    .iter()
                    .any(|name| self.ctxt.is_lang(def, name))
                    && substs.ty(0).is_some_and(|elem| {
                        self.infcx.var_kind_of(self.infcx.resolve(elem)) == Some(VarKind::Int)
                    }) =>
            {
                substs.ty(0).expect("checked")
            }
            _ => self.iter_elem(iter_ty, iter.span),
        };
        self.check_pat_irrefutable(pat, elem, "`for`");
        self.breaks.push((label.map(|l| l.name), self.unit()));
        self.check_unused_block(block);
        self.breaks.pop();
        self.unit()
    }

    /// `Range<T>` (or the range struct `name`), the type a `start..end`
    /// expression has; `RangeFull` has no element.
    pub(super) fn range_ty(&mut self, name: &str, elem: Option<Ty>) -> Ty {
        let Some(def) = probe::named(self.ctxt, name, DefKind::Struct) else {
            return self.error_ty();
        };
        let Some(elem) = elem else {
            return self.tcx().intern(TyKind::Adt(def, Substs::new(Vec::new())));
        };
        let mut elem = self.infcx.resolve(elem);
        // Integer ends stay open until use (`let r = 1..3` then `v[r]`); any
        // other open end iterates `i64`.
        let open_int = self.infcx.var_kind_of(elem) == Some(VarKind::Int);
        if !open_int && matches!(self.tcx().kind_ref(elem), TyKind::Infer(_)) {
            self.infcx.force(elem, self.tcx().int(IntTy::I64));
            elem = self.infcx.resolve(elem);
        }
        let substs = Substs::new(vec![GenericArg::Ty(elem)]);
        self.tcx().intern(TyKind::Adt(def, substs))
    }

    /// Give a range whose integer ends are still open its default `i64`
    /// ends, so its impls can be selected.
    pub(super) fn default_range_elem(&mut self, ty: Ty) {
        let ty = self.infcx.resolve(ty);
        if !self.is_range(ty) {
            return;
        }
        let TyKind::Adt(_, substs) = self.tcx().kind(ty) else {
            return;
        };
        if let Some(elem) = substs.ty(0) {
            let elem = self.infcx.resolve(elem);
            if self.infcx.var_kind_of(elem) == Some(VarKind::Int) {
                self.infcx.default_int(elem);
            }
        }
    }

    pub(super) fn iter_elem(&mut self, ty: Ty, span: Span) -> Ty {
        self.default_range_elem(ty);
        self.settle_open_receiver(ty);
        let ty = self.infcx.resolve(ty);
        if let Some(obligation) = self.obligation("IntoIterator", ty, &[]) {
            if self.solver().select(&obligation, &self.param_env).is_ok() {
                let iter = self
                    .solver()
                    .assoc_type_of(&obligation, "IntoIter", &self.param_env);
                let reference = iter.and_then(|iter| self.obligation("Iterator", iter, &[]));
                if let Some(item) = reference.as_ref().and_then(|reference| {
                    self.solver()
                        .assoc_type_of(reference, "Item", &self.param_env)
                }) {
                    // An iterator not known yet decides its item later; the
                    // item read here must still be that one.
                    if ty.has_infer(self.tcx()) {
                        // What the open iterator leaves undecided is a
                        // variable the binding fills, not a silent error.
                        let item = self.open_errors(item, span);
                        self.defer_item(reference.expect("an item has an iterator"), item, span);
                        return item;
                    }
                    return item;
                }
                // `I: IntoIterator`: nothing says what `I::IntoIter` is, but
                // the trait's own `Item` is what it yields.
                if matches!(self.tcx().kind_ref(ty), TyKind::Param(..)) {
                    let item = self
                        .solver()
                        .assoc_type_of(&obligation, "Item", &self.param_env);
                    if let Some(item) = item {
                        return item;
                    }
                    let mut args = vec![GenericArg::Ty(ty)];
                    args.extend(obligation.substs.0.iter().copied());
                    return self.tcx().intern(TyKind::Projection {
                        trait_: obligation.trait_,
                        substs: Substs::new(args),
                        name: Symbol::intern("Item"),
                    });
                }
            }
        }
        let mut message = format!("`{}` cannot be iterated", self.show(ty));
        let lent = TyKind::Ref(shiba_types::Region::Erased, Mutability::Not, ty);
        let lent = self.obligation("IntoIterator", self.tcx().intern(lent), &[]);
        if lent.is_some_and(|lent| self.solver().select(&lent, &self.param_env).is_ok()) {
            message.push_str(" by value, only by reference: write `&` or `&mut` before it, as in `&x` or `&(x + y)`");
        }
        self.emit(codes::E0715, span, message);
        self.error_ty()
    }

    /// `ty` with a fresh variable for each error type in it.
    pub(super) fn open_errors(&mut self, ty: Ty, span: Span) -> Ty {
        struct Open<'c, 'a, 'pkg>(&'c InferCtxt<'a, 'pkg>, Span);
        impl shiba_types::Folder for Open<'_, '_, '_> {
            fn fold_ty(&mut self, tcx: &shiba_types::TyCtxt, ty: Ty) -> Ty {
                if matches!(tcx.kind_ref(ty), TyKind::Error) {
                    return self.0.var_at(VarKind::General, self.1);
                }
                shiba_types::fold_ty(self, tcx, ty)
            }
        }
        if !ty.has_error(self.tcx()) {
            return ty;
        }
        shiba_types::Folder::fold_ty(&mut Open(&self.infcx, span), self.tcx(), ty)
    }

    /// `E0722` when a type recorded for the body still holds a variable or an
    /// error nothing reported: lowering and codegen must never meet one.
    pub(super) fn check_decided(&mut self) {
        if self.sink.has_errors() {
            return;
        }
        struct Undecided<'c, 'a, 'pkg> {
            checker: &'c Checker<'a, 'pkg>,
            found: Option<Span>,
        }
        impl<'hir, 'pkg: 'hir> shiba_hir::visit::Visitor<'hir> for Undecided<'_, '_, 'pkg> {
            fn package(&self) -> Option<&'hir Package> {
                Some(self.checker.ctxt.pkg())
            }

            fn walk_expr(&mut self, expr: &'hir HirExpr) {
                if self.found.is_some() {
                    return;
                }
                let checker = self.checker;
                let key = checker.hir(expr.id);
                if let Some(&ty) = checker.results.expr_ty.get(&key) {
                    // As `finish_results` leaves it.
                    let ty = checker.normalize(checker.infcx.resolve(ty));
                    let tcx = checker.tcx();
                    // An error type was reported where it arose.
                    if ty.has_error(tcx) {
                        return;
                    }
                    if ty.has_infer(tcx) {
                        self.found = Some(expr.span);
                        return;
                    }
                }
                shiba_hir::visit::walk::expr(self, expr);
            }
        }
        let body: &shiba_hir::Body = self.ctxt.pkg().body(self.owner);
        let mut visitor = Undecided {
            checker: self,
            found: None,
        };
        shiba_hir::visit::Visitor::walk_expr(&mut visitor, &body.value);
        if let Some(span) = visitor.found {
            let message = "this type is never constrained; annotate it or use turbofish";
            self.emit(codes::E0722, span, message);
        }
    }

    /// Record `iterator: Iterator<Item = item>` for the end of the body.
    pub(super) fn defer_item(&mut self, iterator: TraitRef, item: Ty, span: Span) {
        let pkg = self.ctxt.pkg();
        let assoc = pkg
            .children(iterator.trait_)
            .iter()
            .copied()
            .find(|&child| {
                let data = pkg.def(child);
                data.kind == DefKind::AssocType && data.name.as_str() == "Item"
            });
        if let Some(assoc) = assoc {
            let bindings = vec![Binding {
                bound: iterator.clone(),
                assoc,
                value: item,
            }];
            self.obligations.push((iterator, span, bindings, None));
        }
    }
}
