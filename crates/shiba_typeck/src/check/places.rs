//! Fields, indexing, dereferences, `?` and casts.

use super::{
    codes, elaborate, probe, range_name, upcast_refs, AdtDef, Checker, DefId, DefKind, Diagnostic,
    ExprKind, Fix, GenericArg, GlobalCtxt, HirExpr, HirType, MethodKind, MethodResolution, Res,
    Span, Substs, Symbol, TraitRef, Ty, TyKind, UintTy, VarKind,
};
use shiba_types::Folder as _;

impl Checker<'_, '_> {
    // ---- places -----------------------------------------------------------

    pub(super) fn field(&mut self, receiver: &HirExpr, name: &shiba_ast::Ident, span: Span) -> Ty {
        let checked = self.check_expr(receiver, None);
        let mut receiver_ty = self.infcx.resolve(checked);
        // A closure parameter still open (`sort_by(|a, b| b.1 ...)` on `Vec<_>`).
        if self.settle_open_receiver(receiver_ty) {
            receiver_ty = self.infcx.resolve(checked);
        }
        receiver_ty = self.normalize(receiver_ty);
        if receiver_ty.has_error(self.tcx()) {
            return self.error_ty();
        }
        let found = self.autoderef_raw(receiver_ty, |ctxt, ty| {
            probe::own_field(ctxt, ty, name.name)
        });
        if let Some(((ty, field), raw)) = found {
            self.check_raw_place(raw, span);
            self.check_visible(field, span);
            ty
        } else {
            let message = format!("`{}` has no field `{}`", self.show(receiver_ty), name.name);
            self.emit(codes::E0716, name.span, message);
            self.error_ty()
        }
    }

    /// A pointer's own `get`, which Rust's `Box` lacks and `Arc`/`Rc`
    /// lack too, yields to a trait's method for the pointer, then to a method of
    /// the pointee's, that takes `count` arguments (`s.get("v")` on an
    /// `Arc<Settings>`). A trait that the file does not name comes last. So does `Box::get_mut`. Rust has no inherent
    /// `Arc::get` taking a key, so its method resolution reaches the pointee's
    /// through the deref; shiba's `Arc::get(&self) -> &T` matches the outer
    /// type first and would otherwise shadow it.
    pub(super) fn boxed_get(
        &mut self,
        candidates: &[probe::Candidate],
        receiver: Ty,
        name: &shiba_ast::Ident,
        count: usize,
    ) -> Option<Vec<probe::Candidate>> {
        let (name, call) = (name.name, name.span);
        let [only] = candidates else {
            return None;
        };
        if !matches!(name.as_str(), "get" | "get_mut") || only.trait_.is_some() {
            return None;
        }
        let mut ty = receiver;
        while let TyKind::Ref(_, _, inner) = self.tcx().kind(ty) {
            ty = self.infcx.resolve(inner);
        }
        let TyKind::Adt(id, substs) = self.tcx().kind(ty) else {
            return None;
        };
        // `Box`, `Arc` or `Rc` -- the three pointers that deref to their
        // pointee and whose own `get` is not the one a caller means.
        let pointer = probe::is_unsize_ptr(self.ctxt, id)
            && self
                .ctxt
                .pkg()
                .def(only.def)
                .parent
                .and_then(|at| self.ctxt.pkg().def(at).parent)
                == self.ctxt.pkg().def(id).parent;
        if !pointer {
            return None;
        }
        let inner = self.infcx.resolve(substs.ty(0)?);
        let solver = self.solver();
        let fits = |candidate: &probe::Candidate| {
            self.ctxt
                .fn_sig(candidate.def)
                .is_some_and(|sig| sig.inputs.len() == count + 1)
        };
        let pkg = self.ctxt.pkg();
        // A trait of a block counts for the calls in that block.
        let around = |trait_: DefId| {
            let block = pkg.def(trait_).parent.map(|parent| pkg.def(parent));
            block.filter(|block| block.is_block()).is_none_or(|block| {
                let span = block.span;
                span.file == call.file && span.lo <= call.lo && call.hi <= span.hi
            })
        };
        let named = |candidate: &probe::Candidate| {
            (candidate.trait_).is_none_or(|trait_| {
                self.scope.contains(&trait_)
                    || around(trait_)
                        && probe::module_of(pkg, trait_) == probe::module_of(pkg, self.owner)
            })
        };
        let (near, far): (Vec<_>, Vec<_>) = (solver.methods_of_traits(ty, name, &self.param_env))
            .into_iter()
            .partition(named);
        [
            near,
            solver.method_candidates(inner, name, &self.param_env),
            far,
        ]
        .into_iter()
        .find(|found| !found.is_empty() && found.iter().all(fits))
    }

    /// The first of `ty` and what it derefs to (references, pointers, `Box`,
    /// user `Deref`s) that `found` accepts (SPEC §3.6).
    pub(super) fn autoderef<R>(
        &mut self,
        ty: Ty,
        found: impl Fn(&GlobalCtxt<'_>, Ty) -> Option<R>,
    ) -> Option<R> {
        self.autoderef_raw(ty, found).map(|(found, _)| found)
    }

    /// As [`Self::autoderef`], and whether the walk went through a raw pointer.
    pub(super) fn autoderef_raw<R>(
        &mut self,
        ty: Ty,
        found: impl Fn(&GlobalCtxt<'_>, Ty) -> Option<R>,
    ) -> Option<(R, bool)> {
        let mut current = ty;
        let mut raw = false;
        for _ in 0..probe::AUTODEREF_STEPS {
            if let Some(found) = found(self.ctxt, current) {
                return Some((found, raw));
            }
            raw |= matches!(self.tcx().kind_ref(current), TyKind::Ptr(..));
            let next = match probe::deref_once(self.ctxt, current) {
                Some(inner) => inner,
                None => self.overloaded_deref(current)?.0,
            };
            current = self.infcx.resolve(next);
        }
        None
    }

    /// A place reached through a raw pointer needs `unsafe`, as `*p` does.
    pub(super) fn check_raw_place(&mut self, raw: bool, span: Span) {
        if raw && self.unsafe_depth == 0 {
            self.emit(
                codes::E0719,
                span,
                "dereferencing a raw pointer needs an `unsafe` block",
            );
        }
    }

    pub(super) fn tuple_field(&mut self, receiver: &HirExpr, index: u32, span: Span) -> Ty {
        let checked = self.check_expr(receiver, None);
        let mut receiver_ty = self.infcx.resolve(checked);
        // A closure parameter still open (`sort_by(|a, b| b.1 ...)` on `Vec<_>`).
        if self.settle_open_receiver(receiver_ty) {
            receiver_ty = self.infcx.resolve(checked);
        }
        receiver_ty = self.normalize(receiver_ty);
        if receiver_ty.has_error(self.tcx()) {
            return self.error_ty();
        }
        let found = self.autoderef_raw(receiver_ty, |ctxt, ty| {
            probe::own_tuple_field(ctxt, ty, index)
        });
        if let Some(((ty, field), raw)) = found {
            self.check_raw_place(raw, span);
            if let Some(field) = field {
                self.check_visible(field, span);
            }
            ty
        } else {
            let message = format!("`{}` has no field `{index}`", self.show(receiver_ty));
            self.emit(codes::E0716, span, message);
            self.error_ty()
        }
    }

    pub(super) fn check_visible(&mut self, field: DefId, span: Span) {
        let data = self.ctxt.pkg().def(field);
        if self.visible_from_here(field) {
            return;
        }
        let message = format!("the field `{}` is private", data.name);
        self.emit(codes::E0407, span, message);
    }

    /// The definition of the field `name` of the struct or variant `res` names.
    pub(super) fn field_def(&self, res: Res, name: Symbol) -> Option<DefId> {
        let id = res.def()?;
        let adt = match self.ctxt.pkg().def(id).kind {
            DefKind::Variant => self.ctxt.pkg().def(id).parent?,
            _ => id,
        };
        let variant = self
            .ctxt
            .adt_def(adt)?
            .variants
            .iter()
            .find(|variant| variant.def_id == id)?;
        variant
            .fields
            .iter()
            .find(|field| field.name == name)
            .map(|field| field.def_id)
    }

    /// "`Borrow` has this method but is not in scope", when a
    /// `#[not_prelude]` trait out of scope would give `ty` a method `name`.
    pub(super) fn not_in_scope_hint(&self, ty: Ty, name: Symbol) -> Option<String> {
        let found = (self.solver().with_any_scope()).method_candidates(ty, name, &self.param_env);
        let trait_ = found
            .iter()
            .filter_map(|candidate| candidate.trait_)
            .find(|&trait_| crate::solve::is_not_prelude(self.ctxt, trait_))?;
        let pkg = self.ctxt.pkg();
        let mut path = Vec::new();
        let mut at = Some(trait_);
        while let Some(id) = at {
            let data = pkg.def(id);
            at = data.parent;
            if at.is_some() {
                path.push(data.name.as_str().to_string());
            }
        }
        path.reverse();
        let short = pkg.def(trait_).name;
        Some(format!(
            "`{short}` has this method but is not in scope; add `use {}`",
            path.join("::")
        ))
    }

    pub(super) fn module_of(&self, id: DefId) -> Option<DefId> {
        probe::module_of(self.ctxt.pkg(), id)
    }

    pub(super) fn index(&mut self, expr: &HirExpr, base: &HirExpr, index: &HirExpr) -> Ty {
        let checked = self.check_expr(base, None);
        let mut base_ty = self.infcx.resolve(checked);
        // Pending obligations may decide an open base.
        if self.settle_open_receiver(base_ty) {
            base_ty = self.infcx.resolve(base_ty);
        }
        base_ty = self.normalize(base_ty);
        if base_ty.has_error(self.tcx()) {
            return self.error_ty();
        }
        // A range literal's ends are `usize` unless they say otherwise.
        let mut range_index = match &index.kind {
            ExprKind::Range(start, end, inclusive) => {
                let name = range_name(start.is_some(), end.is_some(), *inclusive);
                let elem = (start.is_some() || end.is_some()).then(|| self.usize_ty());
                let expected = self.range_ty(name, elem);
                Some(self.check_expr(index, Some(expected)))
            }
            _ => None,
        };
        let mut receivers = [Some(base_ty), probe::deref_once(self.ctxt, base_ty)];
        if let Some(inner) = self.builtin_element(base_ty) {
            // `b[i]` of a `Box<[T]>` or `Box<[T; N]>` indexes what it holds.
            let boxed = !matches!(
                self.tcx().kind_ref(base_ty),
                TyKind::Ref(..) | TyKind::Array(..) | TyKind::Slice(_)
            );
            let index_ty = match range_index {
                Some(ty) => ty,
                // A local may hold a range, so the index is checked open.
                None if matches!(index.kind, ExprKind::Res(Res::Local(_), _)) => {
                    self.check_expr(index, None)
                }
                None => self.check_expr(index, Some(self.usize_ty())),
            };
            let index_ty = self.infcx.resolve(index_ty);
            if !self.is_range(index_ty) {
                if !self.is_never(index_ty) {
                    self.unify_expect(index_ty, self.usize_ty(), index.span);
                }
                return inner;
            }
            if boxed {
                // A `Box`'s range index goes through its `Deref`.
                range_index = Some(index_ty);
            } else {
                // `a[r]` slices: an array is sliced as `[T]`.
                let slice = self.tcx().intern(TyKind::Slice(inner));
                receivers = [Some(slice), None];
                if let Some(ty) = self.index_output(slice, index_ty) {
                    self.unify_index(slice, index_ty, index.span);
                    self.record_index(expr, slice, index_ty);
                    return ty;
                }
            }
        }
        // A map is indexed by `&K`, so only a still-unknown index is a `usize`.
        let index_ty = match range_index {
            Some(ty) => ty,
            None => self.check_expr(index, None),
        };
        let mut index_ty = self.infcx.resolve(index_ty);
        // Pending obligations may decide an open index.
        if self.settle_open_receiver(index_ty) {
            index_ty = self.infcx.resolve(index_ty);
        }
        if matches!(self.tcx().kind_ref(index_ty), TyKind::Infer(_)) {
            self.unify_expect(self.usize_ty(), index_ty, index.span);
            index_ty = self.usize_ty();
        }
        for (step, receiver) in receivers.into_iter().flatten().enumerate() {
            if let Some(ty) = self.index_output(receiver, index_ty) {
                let raw = step > 0 && matches!(self.tcx().kind_ref(base_ty), TyKind::Ptr(..));
                self.check_raw_place(raw, expr.span);
                self.unify_index(receiver, index_ty, index.span);
                self.record_index(expr, receiver, index_ty);
                return ty;
            }
        }
        // Through user `Deref`s (`Arc<Vec<T>>`, `Rc<[T]>`).
        let mut current = base_ty;
        let mut raw = false;
        for _ in 0..probe::AUTODEREF_STEPS {
            raw |= matches!(self.tcx().kind_ref(current), TyKind::Ptr(..));
            let next = match probe::deref_once(self.ctxt, current) {
                Some(inner) => inner,
                None => match self.overloaded_deref(current) {
                    Some((inner, _)) => inner,
                    None => break,
                },
            };
            current = self.infcx.resolve(next);
            // An array or slice behind it (`m.lock()[0]`); SIR takes the same steps.
            if let TyKind::Array(inner, _) | TyKind::Slice(inner) = self.tcx().kind(current) {
                if index_ty == self.usize_ty() {
                    self.check_raw_place(raw, expr.span);
                    return inner;
                }
            }
            if let Some(ty) = self.index_output(current, index_ty) {
                self.check_raw_place(raw, expr.span);
                self.unify_index(current, index_ty, index.span);
                self.record_index(expr, current, index_ty);
                return ty;
            }
        }
        let message = format!("`{}` cannot be indexed", self.show(base_ty));
        self.emit(codes::E0715, base.span, message);
        self.error_ty()
    }

    /// The element type of a builtin indexing of `ty`, through one reference.
    ///
    /// `&[T]`, `&[T; N]` and `&mut [T]` index like the unsized type they point
    /// at, which is what Rust's auto-deref of `Index` amounts to.
    pub(super) fn builtin_element(&self, ty: Ty) -> Option<Ty> {
        let ty = match self.tcx().kind(ty) {
            TyKind::Ref(_, _, inner) => inner,
            // And a `Box` of one.
            TyKind::Adt(id, substs) if probe::is_box(self.ctxt, id) => {
                self.infcx.resolve(substs.ty(0)?)
            }
            _ => ty,
        };
        match self.tcx().kind(ty) {
            TyKind::Array(inner, _) | TyKind::Slice(inner) => Some(inner),
            _ => None,
        }
    }

    /// Whether `ty` is one of the `std::ops` range structs.
    pub(super) fn is_range(&self, ty: Ty) -> bool {
        let TyKind::Adt(def, _) = self.tcx().kind(ty) else {
            return false;
        };
        [
            "Range",
            "RangeInclusive",
            "RangeFrom",
            "RangeTo",
            "RangeToInclusive",
            "RangeFull",
        ]
        .iter()
        .any(|name| self.ctxt.is_lang(def, name))
    }

    /// Record an overloaded `receiver[index]` as a call of `Index::index`,
    /// which SIR turns into `IndexMut::index_mut` in a mutable place.
    pub(super) fn record_index(&mut self, expr: &HirExpr, receiver: Ty, index: Ty) {
        let Some(trait_) = probe::named(self.ctxt, "Index", DefKind::Trait) else {
            return;
        };
        let pkg = self.ctxt.pkg();
        let Some(&def) = pkg.children(trait_).iter().find(|&&child| {
            let data = pkg.def(child);
            data.kind == DefKind::AssocFn && data.name.as_str() == "index"
        }) else {
            return;
        };
        let substs = Substs::new(vec![GenericArg::Ty(index), GenericArg::Ty(receiver)]);
        let key = self.hir(expr.id);
        let resolution = MethodResolution {
            def,
            substs,
            kind: MethodKind::Trait,
        };
        self.results.method_resolutions.insert(key, resolution);
    }

    /// Unify `index` with the index type of the `Index` impl that applies, so
    /// `m[&1]` makes the literal the map's key type.
    pub(super) fn unify_index(&mut self, receiver: Ty, index: Ty, span: Span) {
        let Some(obligation) = self.obligation("Index", receiver, &[index]) else {
            return;
        };
        let Ok(crate::ImplSource::Impl(id, substs)) =
            self.solver().select(&obligation, &self.param_env)
        else {
            return;
        };
        let declared = self
            .ctxt
            .impl_trait_ref(id)
            .and_then(|reference| reference.substs.tys().next());
        if let Some(declared) = declared {
            let declared = substs.subst(self.tcx(), declared);
            self.infcx.unify(declared, index);
        }
        // `i32: PartialEq<{integer}>` decides the literal, whatever else an
        // `i32` compares with.
        if index.has_infer(self.tcx()) {
            self.register_predicates(id, &substs, span);
        }
    }

    /// The `Index::Output` of `receiver[index]`, when `Index` is implemented.
    pub(super) fn index_output(&self, receiver: Ty, index: Ty) -> Option<Ty> {
        let obligation = self.obligation("Index", receiver, &[index])?;
        self.solver()
            .assoc_type_of(&obligation, "Output", &self.param_env)
    }

    pub(super) fn deref(&mut self, inner: &HirExpr, span: Span) -> Ty {
        let checked = self.check_expr(inner, None);
        // Of a `&_` only the reference matters here.
        if matches!(
            self.tcx().kind_ref(self.infcx.resolve(checked)),
            TyKind::Infer(_)
        ) {
            self.settle_open_receiver(checked);
        }
        // `*it.next().unwrap()`: the bound's `Item = &T` decides the type.
        let ty = self.normalize(self.infcx.resolve(checked));
        if ty.has_error(self.tcx()) {
            return self.error_ty();
        }
        match self.tcx().kind(ty) {
            TyKind::Ref(_, _, inner) => inner,
            TyKind::Ptr(_, inner) => {
                if self.unsafe_depth == 0 {
                    self.emit(
                        codes::E0719,
                        span,
                        "dereferencing a raw pointer needs an `unsafe` block",
                    );
                }
                inner
            }
            TyKind::Adt(id, substs) if probe::is_box(self.ctxt, id) => {
                substs.ty(0).unwrap_or_else(|| self.error_ty())
            }
            _ => {
                // `*guard` calls `Deref::deref`, or `deref_mut` in a mutable place.
                if let Some((target, _)) = self.overloaded_deref(ty) {
                    if self.derefs_to_itself(ty) {
                        self.value_deref(span, inner.span, ty);
                    }
                    return target;
                }
                let message = format!("`{}` cannot be dereferenced", self.show(ty));
                self.emit(codes::E0710, span, message);
                self.error_ty()
            }
        }
    }

    /// Whether `ty` is a value of `std` that was once given by reference:
    /// a `*` on it, or a `&` beside it, is left from then.
    pub(super) fn derefs_to_itself(&self, ty: Ty) -> bool {
        let ty = self.infcx.resolve(ty);
        let TyKind::Adt(id, _) = *self.tcx().kind_ref(ty) else {
            return false;
        };
        crate::solve::in_std(self.ctxt, id)
            && (self.solver().overloaded_deref(ty, &self.param_env))
                .is_some_and(|(target, _)| self.infcx.resolve(target) == ty)
    }

    /// `W0006`: the sigil that starts `span` before `inner`, a [`ty`] or
    /// compared with one, is not needed.
    ///
    /// [`ty`]: Self::derefs_to_itself
    pub(super) fn value_deref(&mut self, span: Span, inner: Span, ty: Ty) {
        let message = format!("`{}` is a value here, not a reference", self.show(ty));
        self.sink.emit(
            Diagnostic::warning(codes::W0006, span, message)
                .with_extra("spelling", "value_deref")
                .with_fix(Fix::delete(Span::new(span.file, span.lo, inner.lo))),
        );
    }

    // ---- conversions ------------------------------------------------------

    pub(super) fn try_expr(&mut self, inner: &HirExpr, span: Span, expected: Option<Ty>) -> Ty {
        let checked = self.check_expr(inner, None);
        let mut inner_ty = self.infcx.resolve(checked);
        // A callee's `T` in `F: FnOnce() -> T` is otherwise bound only at the end.
        if matches!(self.tcx().kind_ref(inner_ty), TyKind::Infer(_)) {
            self.settle_waiting_result(inner_ty);
            self.settle_open_bounds(inner_ty);
            inner_ty = self.infcx.resolve(checked);
        }
        inner_ty = self.normalize(inner_ty);
        if inner_ty.has_error(self.tcx()) {
            return self.error_ty();
        }
        let Some((source, source_substs)) = probe::adt_of(self.ctxt, inner_ty) else {
            let message = format!(
                "`?` needs a `Result` or an `Option`, not `{}`",
                self.show(inner_ty)
            );
            self.emit(codes::E0717, span, message);
            return self.error_ty();
        };
        let ret_ty = self.infcx.resolve(self.ret_ty);
        let target = probe::adt_of(self.ctxt, ret_ty);
        let lang = |name: &str| probe::named(self.ctxt, name, DefKind::Enum);
        let (result, option) = (lang("Result"), lang("Option"));
        let flow = self.ctxt.lang_item("ControlFlow");
        match Some(source) {
            id if id == result => {
                let ok = source_substs.ty(0).unwrap_or_else(|| self.error_ty());
                let mut err = source_substs.ty(1).unwrap_or_else(|| self.error_ty());
                // `let n: i32 = s.parse()?`: the `Ok` type picks `F::Err`.
                if let TyKind::Projection { .. } = self.tcx().kind(self.infcx.resolve(err)) {
                    if let Some(expected) = expected {
                        if matches!(
                            self.tcx().kind_ref(self.infcx.resolve(ok)),
                            TyKind::Infer(_)
                        ) {
                            self.infcx.unify(ok, expected);
                        }
                    }
                    err = self.normalize(err);
                }
                // Identity: the error is the function's own non-`Result` type.
                let not_result = target.as_ref().is_none_or(|(adt, _)| Some(*adt) != result);
                let open = |ty| matches!(self.tcx().kind_ref(ty), TyKind::Infer(_) | TyKind::Never);
                if not_result
                    && !open(ret_ty)
                    && !open(self.infcx.resolve(err))
                    && self.infcx.unify(ret_ty, err)
                {
                    self.open_units.push(ok);
                    return ok;
                }
                let Some((target_adt, target_substs)) = target else {
                    // A function whose own type is not an enum: `R: FromResidual<E>`.
                    if !self.residual_converts(ret_ty, err) {
                        let message = format!(
                            "`?` needs the function to return `Result` or a type that implements \
                             `FromResidual<{}>`",
                            self.show(err)
                        );
                        self.emit(codes::E0717, span, message);
                    }
                    self.open_units.push(ok);
                    return ok;
                };
                if Some(target_adt) != result {
                    if !self.residual_converts(ret_ty, err) {
                        let message = format!(
                            "`?` needs the function to return `Result` or a type that implements \
                             `FromResidual<{}>`",
                            self.show(err)
                        );
                        self.emit(codes::E0717, span, message);
                    }
                    self.open_units.push(ok);
                    return ok;
                }
                let target_err = target_substs.ty(1).unwrap_or_else(|| self.error_ty());
                // A closure's error type may be known only at its end (`Ok::<_, E>(x)`).
                let unknown =
                    open(self.infcx.resolve(target_err)) && !open(self.infcx.resolve(err));
                // `it.collect::<Result<Vec<_>, _>>()?`: its impl decides the error.
                let undecided = !open(self.infcx.resolve(target_err))
                    && matches!(
                        self.tcx().kind_ref(self.infcx.resolve(err)),
                        TyKind::Infer(_)
                    );
                if unknown
                    || undecided
                    || matches!(self.tcx().kind_ref(err), TyKind::Projection { .. })
                        && err.has_infer(self.tcx())
                {
                    self.try_converts.push((target_err, err, span));
                } else if !self.converts(target_err, err) {
                    let message = format!(
                        "`{}` does not convert into `{}`",
                        self.show(err),
                        self.show(target_err)
                    );
                    self.emit(codes::E0717, span, message);
                }
                self.open_units.push(ok);
                ok
            }
            id if id == option => {
                let some = source_substs.ty(0).unwrap_or_else(|| self.error_ty());
                match target {
                    Some((target_adt, _)) if Some(target_adt) == option => {}
                    // A closure whose result nothing has said yet: its last
                    // expression gives the rest.
                    None if matches!(self.tcx().kind_ref(ret_ty), TyKind::Infer(_)) => {
                        let value = self.infcx.var_at(VarKind::General, span);
                        let whole = self.tcx().intern(TyKind::Adt(
                            source,
                            Substs::new(vec![GenericArg::Ty(value)]),
                        ));
                        self.infcx.unify(ret_ty, whole);
                    }
                    _ => self.emit(
                        codes::E0717,
                        span,
                        "`?` needs the function to return `Option`",
                    ),
                }
                some
            }
            // `Break` leaves the function with the same value, unconverted.
            id if id == flow => {
                let broken = source_substs.ty(0).unwrap_or_else(|| self.error_ty());
                let going = source_substs.ty(1).unwrap_or_else(|| self.error_ty());
                let target_break = match target {
                    Some((adt, substs)) if Some(adt) == flow => substs.ty(0),
                    _ => None,
                };
                match target_break {
                    None => self.emit(
                        codes::E0717,
                        span,
                        "`?` on a `ControlFlow` needs the function to return `ControlFlow`",
                    ),
                    Some(wanted) => {
                        let broken = self.normalize(broken);
                        let wanted = self.normalize(wanted);
                        if !self.infcx.unify(wanted, broken) {
                            let message = format!(
                                "`?` breaks with `{}`, but the function breaks with `{}`",
                                self.show(broken),
                                self.show(wanted)
                            );
                            self.emit(codes::E0717, span, message);
                        }
                    }
                }
                going
            }
            _ => {
                let message = format!(
                    "`?` needs a `Result` or an `Option`, not `{}`",
                    self.show(inner_ty)
                );
                self.emit(codes::E0717, span, message);
                self.error_ty()
            }
        }
    }

    /// Whether `?` can hand an error to `target`'s own `from_residual`.
    pub(super) fn residual_converts(&mut self, target: Ty, error: Ty) -> bool {
        let Some(obligation) = self.obligation("FromResidual", target, &[error]) else {
            return false;
        };
        self.solver().select(&obligation, &self.param_env).is_ok()
    }

    pub(super) fn converts(&mut self, target: Ty, source: Ty) -> bool {
        if self.infcx.accepts(target, source) {
            return true;
        }
        let Some(obligation) = self.obligation("From", target, &[source]) else {
            return false;
        };
        self.solver().select(&obligation, &self.param_env).is_ok()
    }

    pub(super) fn cast(
        &mut self,
        inner: &HirExpr,
        ty: &HirType,
        span: Span,
        expected: Option<Ty>,
    ) -> Ty {
        let lowered = self.lower(ty);
        // `x as _` where the target decides how `x` is checked.
        if let (TyKind::Infer(_), Some(expected)) = (self.tcx().kind(lowered), expected) {
            let expected = self.infcx.resolve(expected);
            // A `Box<dyn _>`/`Box<[T]>` target is an unsizing, so it
            // settles the `_` as any other cast target does.
            if matches!(
                self.tcx().kind_ref(expected),
                TyKind::FnPtr(..) | TyKind::Ptr(..) | TyKind::Char
            ) || self.boxed_dyn(expected).is_some()
                || self.boxed_inner(expected).is_some()
            {
                self.infcx.unify(lowered, expected);
            }
        }
        let to = self.infcx.resolve(lowered);
        if matches!(self.tcx().kind_ref(to), TyKind::FnPtr(..)) {
            self.fn_ptr_cast(inner, to, span);
            return to;
        }
        // `Box::new(f) as Box<dyn Tr>` is the unsizing coercion.
        // And so is `Box<[T; N]> as Box<[T]>`.
        if self.boxed_dyn(to).is_some()
            || (self.boxed_inner(to).is_some()
                && matches!(
                    self.tcx().kind_ref(self.boxed_inner(to).unwrap_or(to)),
                    TyKind::Slice(_)
                ))
        {
            let natural = self.check_expr(inner, None);
            self.coercion_cast(inner, natural, to, span);
            return to;
        }
        let checked = self.check_expr(inner, None);
        let from = self.infcx.resolve(checked);
        if let TyKind::Infer(_) = self.tcx().kind(from) {
            // Only `u8` casts to `char`, so an integer literal cast to one is a
            // `u8`; anything else is decided once the source type is known.
            let int_to = match self.tcx().kind(to) {
                TyKind::Char => Some(UintTy::U8),
                TyKind::Ptr(..) => Some(UintTy::Usize),
                _ => None,
            };
            if let (Some(VarKind::Int), Some(uint)) = (self.infcx.var_kind_of(from), int_to) {
                self.infcx.unify(from, self.tcx().uint(uint));
            } else {
                self.casts.push((inner.id, from, to, span));
                // An open literal's `to_json()` stays open.
                if self.infcx.var_kind_of(from) != Some(VarKind::Int) {
                    self.open_casts.push(inner.id);
                }
            }
            return to;
        }
        if let TyKind::Infer(_) = self.tcx().kind(to) {
            self.casts.push((inner.id, from, to, span));
            return to;
        }
        // `r as *mut _` may point at what `r` does; decided with the rest.
        if let (TyKind::Ref(..) | TyKind::Ptr(..), TyKind::Ptr(_, want)) =
            (self.tcx().kind(from), self.tcx().kind(to))
        {
            if matches!(
                self.tcx().kind_ref(self.infcx.resolve(want)),
                TyKind::Infer(_)
            ) {
                self.casts.push((inner.id, from, to, span));
                return to;
            }
        }
        // A closure parameter's pointee is decided first. A literal's
        // takes the target (`&mut 5 as *mut i32`): its default here is `i64`.
        if let (TyKind::Ref(_, _, have), TyKind::Ptr(..)) =
            (self.tcx().kind(from), self.tcx().kind(to))
        {
            let have = self.infcx.resolve(have);
            if matches!(self.tcx().kind_ref(have), TyKind::Infer(_))
                && self.infcx.var_kind_of(have) == Some(VarKind::General)
            {
                self.casts.push((inner.id, from, to, span));
                return to;
            }
        }
        // `None as Option<T>`: the target settles what the variant left open. Only
        // a variant without fields: the borrow checker relates no lifetimes of a
        // cast, so a value could leave as one that lives longer.
        if let (TyKind::Adt(have, _), TyKind::Adt(want, _), ExprKind::Res(Res::Def(def), _)) =
            (self.tcx().kind(from), self.tcx().kind(to), &inner.kind)
        {
            let variant = self.ctxt.pkg().def(*def).kind == DefKind::Variant;
            if variant && have == want && self.infcx.unify(from, to) {
                return to;
            }
        }
        if !self.cast_ok(from, to, span) {
            let message = format!("cannot cast `{}` to `{}`", self.show(from), self.show(to));
            self.emit(codes::E0718, span, message);
        }
        to
    }

    /// `inner as Box<dyn Tr>`: `natural` coerces to `to`, or the cast is E0718.
    pub(super) fn coercion_cast(&mut self, inner: &HirExpr, natural: Ty, to: Ty, span: Span) {
        let inner_node = inner.id;
        let (want, from) = (self.normalize(to), self.normalize(natural));
        // A `dyn` target that cannot be one at all is E0743, as
        // rustc's E0038 — before any obligation would offer a derive fix.
        if self.boxed_dyn(want).is_some() {
            self.check_object_safe(want, span);
            if !self.dyn_object_safe(want) {
                self.record(inner_node, to);
                return;
            }
        }
        let coerced = self.coerce(want, from, span);
        if !self.infcx.accepts(want, coerced) && !self.unify_renormalized(want, coerced) {
            // `Box<u8> as Box<dyn Tr>` is the unsizing's unmet `u8: Tr`,
            // not a cast that makes no sense: report it as the obligation. A
            // source that is already unsized is E0718 instead.
            if self.boxed_dyn(want).is_some() {
                if let (TyKind::Adt(a, _), TyKind::Adt(b, from_substs)) =
                    (self.tcx().kind(want), self.tcx().kind(from))
                {
                    if a == b {
                        if let (Some(inner), Some((bounds, _))) =
                            (from_substs.ty(0), self.boxed_dyn(want))
                        {
                            let inner = self.normalize(inner);
                            let sized = !matches!(
                                self.tcx().kind_ref(inner),
                                TyKind::Slice(_) | TyKind::Str | TyKind::Dyn(..)
                            );
                            if sized {
                                for reference in bounds {
                                    let obligation = TraitRef {
                                        trait_: reference.trait_,
                                        self_ty: inner,
                                        substs: reference.substs.clone(),
                                    };
                                    self.obligations.push((obligation, span, Vec::new(), None));
                                }
                                self.record(inner_node, to);
                                return;
                            }
                        }
                    }
                }
            }
            let message = format!("cannot cast `{}` to `{}`", self.show(from), self.show(to));
            self.emit(codes::E0718, span, message);
            return;
        }
        if coerced != from {
            self.check_object_safe(coerced, span);
        }
        if self.boxed_unsizing(want, from) {
            let key = self.hir(inner.id);
            self.results.unsized_from.insert(key, natural);
        }
        self.record(inner.id, to);
    }

    /// `inner as fn(..)`: the coercion to that `fn` pointer.
    pub(super) fn fn_ptr_cast(&mut self, inner: &HirExpr, to: Ty, span: Span) {
        let natural = self.expr_kind(inner, Some(to));
        self.reify_cast(inner.id, natural, to, span);
    }

    /// `natural`, the type of the cast operand `inner`, as the `fn` pointer `to`.
    pub(super) fn reify_cast(&mut self, inner: shiba_ast::NodeId, natural: Ty, to: Ty, span: Span) {
        let (want, from) = (self.normalize(to), self.normalize(natural));
        let coerced = self.coerce(want, from, span);
        if !self.infcx.accepts(want, coerced) && !self.unify_renormalized(want, coerced) {
            self.record(inner, natural);
            let message = format!("cannot cast `{}` to `{}`", self.show(from), self.show(to));
            self.emit(codes::E0718, span, message);
            return;
        }
        if matches!(
            self.tcx().kind_ref(self.infcx.resolve(natural)),
            TyKind::FnDef(..) | TyKind::Closure(..)
        ) {
            let key = self.hir(inner);
            self.results.reified_from.insert(key, natural);
        }
        self.record(inner, to);
    }

    /// A pointer to `*const dyn Tr` is an unsizing: `T: Tr` is owed.
    pub(super) fn cast_ok(&mut self, from: Ty, to: Ty, span: Span) -> bool {
        let tcx = self.tcx();
        let source = match tcx.kind(from) {
            TyKind::Ref(_, have, pointee) => Some((have, pointee)),
            TyKind::Ptr(have, pointee) => Some((have, pointee)),
            _ => None,
        };
        // A raw pointer never casts to a reference (rustc E0605).
        if matches!(
            (tcx.kind_ref(from), tcx.kind(to)),
            (TyKind::Ptr(..), TyKind::Ref(..))
        ) {
            return false;
        }
        // The same rules for a pointer and for a reference, so
        // `&dyn Sub as &dyn Tr` upcasts and `&u8 as &dyn G` is E0743.
        let pointer = match tcx.kind(to) {
            TyKind::Ptr(want, target) => Some((Some(want), target)),
            TyKind::Ref(_, want, target) => Some((Some(want), target)),
            _ => None,
        };
        if let Some((want, target)) = pointer {
            let target = self.infcx.resolve(target);
            if let TyKind::Dyn(bounds, bindings, region) = tcx.kind(target) {
                // Only a pointer or reference unsizes; never `*const` to `*mut`.
                let Some((have, pointee)) = source else {
                    return matches!(tcx.kind_ref(from), TyKind::Infer(_) | TyKind::Error);
                };
                if let Some(want) = want {
                    if !have.is_mut() && want.is_mut() {
                        return false;
                    }
                }
                let pointee = self.infcx.resolve(pointee);
                // A cast to a `dyn G` is only allowed when `G` can be
                // one at all, as the `let x: &dyn G` path already requires.
                self.check_object_safe(target, span);
                match tcx.kind(pointee) {
                    // `dyn A` to `dyn B` only when `B`'s
                    // principal trait is `A`'s, so no vtable for the wrong trait.
                    // The source's associated-type bindings go in too —
                    // `dyn Iterator<Item = u8>` to `Item = u64` would run the
                    // wrong method for the same vtable shape.
                    TyKind::Dyn(from_bounds, from_bindings, _) => {
                        return self.dyn_upcast(&from_bounds, &from_bindings, &bounds, &bindings);
                    }
                    TyKind::Error => {}
                    TyKind::Slice(_) | TyKind::Str => return false,
                    _ => {
                        let bounds = self.with_static(bounds, region);
                        if !self.dyn_coercion(pointee, &bounds, &bindings, span) {
                            // The missing impl is reported as an obligation (E0744).
                            for reference in bounds {
                                let obligation = TraitRef {
                                    trait_: reference.trait_,
                                    self_ty: pointee,
                                    substs: reference.substs.clone(),
                                };
                                self.obligations.push((obligation, span, Vec::new(), None));
                            }
                        }
                        return true;
                    }
                }
            }
        }
        self.castable(from, to)
    }

    /// `dyn A` casts to `dyn B` when `B`'s principal trait is `A`'s with the same
    /// signature, or a supertrait of it whose vtable `A`'s points at. No auto trait is
    /// added.
    pub(super) fn dyn_upcast(
        &self,
        from: &[TraitRef],
        from_bindings: &[(DefId, Ty)],
        to: &[TraitRef],
        to_bindings: &[(DefId, Ty)],
    ) -> bool {
        let tcx = self.tcx();
        // `normalize`, not `resolve`: a projection on one side (`Item = <Vec<u8> as
        // IntoIterator>::Item`) is the same type as `u8` only once the solver has
        // normalized it. The region check compares the lifetimes.
        let same = |a: Ty, b: Ty| {
            let known = |ty: Ty| crate::impls::Erase.fold_ty(tcx, self.normalize(ty));
            known(a) == known(b)
        };
        let principal = |bounds: &[TraitRef]| {
            bounds
                .iter()
                .find(|reference| !self.is_auto_trait(reference.trait_))
                .cloned()
        };
        // An auto trait may be dropped, never added: the vtable does not hold
        // one, but the value must still have it.
        let kept = |bound: &TraitRef| from.iter().any(|have| have.trait_ == bound.trait_);
        if !to.iter().filter(|r| self.is_auto_trait(r.trait_)).all(kept) {
            return false;
        }
        // A source with no principal trait (`dyn Send`) is not a `dyn Tr`.
        let (Some(from), Some(to)) = (principal(from), principal(to)) else {
            return principal(to).is_none();
        };
        if from.trait_ != to.trait_ {
            // A supertrait, through the vtable slot that points at its vtable. What it
            // binds must be what `from` says of it, bound or declared.
            let object = tcx.intern(TyKind::Dyn(
                vec![from.clone()],
                from_bindings.to_vec(),
                shiba_types::Region::Erased,
            ));
            let of_object = TraitRef {
                self_ty: object,
                ..to.clone()
            };
            let named = elaborate(self.ctxt, vec![of_object]);
            let bound = |&(assoc, want): &(DefId, Ty)| {
                let data = self.ctxt.pkg().def(assoc);
                // `to` or a supertrait of it declares the type.
                let of = named.iter().find(|of| data.parent == Some(of.trait_));
                of.is_some_and(|of| {
                    let args = std::iter::once(object).chain(of.substs.tys());
                    let args = args.map(GenericArg::Ty).collect();
                    same(self.ctxt.projection(of.trait_, args, data.name), want)
                })
            };
            return upcast_refs(self.ctxt, &from).iter().any(|up| {
                up.trait_ == to.trait_
                    && up.substs.tys().count() == to.substs.tys().count()
                    && (up.substs.tys().zip(to.substs.tys())).all(|(a, b)| same(a, b))
            }) && to_bindings.iter().all(bound);
        }
        // The same trait with a different associated type is a different
        // method set: `dyn Iterator<Item = u8>` is not `dyn Iterator<Item = u64>`.
        if from_bindings.len() != to_bindings.len() {
            return false;
        }
        for (def, a) in from_bindings {
            let Some((_, b)) = to_bindings.iter().find(|(other, _)| other == def) else {
                return false;
            };
            if !same(*a, *b) {
                return false;
            }
        }
        // The same trait: a different `Fn(A) -> B` is a different vtable.
        from.substs.tys().count() == to.substs.tys().count()
            && (from.substs.tys().zip(to.substs.tys())).all(|(a, b)| same(a, b))
    }

    pub(super) fn castable(&self, from: Ty, to: Ty) -> bool {
        let tcx = self.tcx();
        let from_kind = tcx.kind(from);
        let to_kind = tcx.kind(to);
        let numeric =
            |kind: &TyKind| matches!(kind, TyKind::Int(_) | TyKind::Uint(_) | TyKind::Float(_));
        if from == to || matches!(from_kind, TyKind::Error) || matches!(to_kind, TyKind::Error) {
            return true;
        }
        // A literal whose type was never fixed is reported by inference.
        if matches!(from_kind, TyKind::Infer(_)) || matches!(to_kind, TyKind::Infer(_)) {
            return true;
        }
        if numeric(&from_kind) && numeric(&to_kind) {
            return true;
        }
        // `&T` casts to `*const T`, `&mut T` to either; an array's
        // element pointer and an unsized pointee are the other targets.
        if let (TyKind::Ref(_, have, from_pointee), TyKind::Ptr(want, to_pointee)) =
            (&from_kind, &to_kind)
        {
            if want.is_mut() && !have.is_mut() {
                return false;
            }
            let (from_pointee, to_pointee) = (
                self.infcx.resolve(*from_pointee),
                self.infcx.resolve(*to_pointee),
            );
            let array_elem = match tcx.kind(from_pointee) {
                TyKind::Array(elem, _) => Some(elem),
                _ => None,
            };
            return match tcx.kind(to_pointee) {
                TyKind::Dyn(..) => true,
                TyKind::Slice(elem) if array_elem.is_some() => {
                    self.infcx.unify(array_elem.unwrap_or(elem), elem)
                }
                _ => {
                    self.infcx.unify(from_pointee, to_pointee)
                        || array_elem.is_some_and(|elem| self.infcx.unify(elem, to_pointee))
                }
            };
        }
        // rustc refuses an enum with a `Drop` impl too.
        if let (TyKind::Adt(def, _), TyKind::Int(_) | TyKind::Uint(_)) = (&from_kind, &to_kind) {
            return self.ctxt.adt_def(*def).is_some_and(AdtDef::dataless)
                && self.ctxt.drop_impl(*def).is_none();
        }
        matches!(
            (&from_kind, &to_kind),
            // A pointer casts to an integer of any size, not just `usize`
            // — rustc truncates or extends as the target type says. `bool` and
            // `char` are the other scalar-to-integer casts, so they share the arm;
            // a pointer to `bool`, `char` or a float stays E0718.
            // A function pointer casts to an integer the same way — its
            // address is what the cast widens, so `fn() as u64` is allowed while
            // `fn() as f64` stays E0718.
            (
                TyKind::Bool | TyKind::Char | TyKind::Ptr(_, _) | TyKind::FnPtr(..),
                TyKind::Int(_) | TyKind::Uint(_)
            ) | (TyKind::Uint(UintTy::U8), TyKind::Char)
                | (
                    TyKind::Ptr(_, _) | TyKind::Ref(_, _, _) | TyKind::Uint(UintTy::Usize),
                    TyKind::Ptr(_, _)
                )
        )
    }
}
