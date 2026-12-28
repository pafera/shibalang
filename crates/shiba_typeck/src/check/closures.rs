//! Closures and what they capture.

use super::{
    capture_path, chain_identity, codes, field_order, mutates_upvar, probe, stronger, writes_upvar,
    BinOp, Capture, CaptureCx, CapturePlace, CaptureProj, Checker, ClosureKind, CondPart, Ctx,
    DefId, ExprKind, GenericArg, HirBlock, HirExpr, HirPat, HirType, LocalId, Mutability, PatKind,
    Region, Res, Span, StmtKind, Substs, Ty, TyFlags, TyKind, VarKind,
};

use crate::impls::Erase;
use shiba_types::{Folder, TyCtxt};

/// Whether every lifetime of a type is elided.
struct Elided(bool);

impl Elided {
    fn all(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
        let mut elided = Elided(true);
        elided.fold_ty(tcx, ty);
        elided.0
    }
}

impl Folder for Elided {
    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        self.0 &= matches!(region, Region::Erased | Region::Infer(_));
        region
    }
}

impl Checker<'_, '_> {
    pub(super) fn closure(
        &mut self,
        is_move: bool,
        params: &[shiba_hir::ClosureParam],
        ret: Option<&HirType>,
        def: DefId,
        expected: Option<Ty>,
    ) -> Ty {
        let block = self.ctxt.pkg().closure_block(def);
        let boxed = self.boxed_closure.is_some();
        if !boxed && self.expects_once(expected) {
            self.results.once_closures.insert(def);
        }
        let wanted = self.expected_closure_sig(expected);
        // Annotations a boxed closure's `dyn` repeats are not flagged.
        let lint = if boxed { None } else { wanted.clone() };
        let outer = self
            .results
            .local_ty
            .iter()
            .map(|&ty| !matches!(self.tcx().kind_ref(ty), TyKind::Error))
            .collect();
        self.captures.push((outer, Vec::new()));
        let deferred_before = self.deferred_closures.len();
        let mut param_tys = Vec::with_capacity(params.len());
        let mut redundant = Vec::new();
        let expected = (wanted.as_ref()).is_some_and(|(inputs, _)| inputs.len() == params.len());
        let mut binds = Vec::new();
        for (index, param) in params.iter().enumerate() {
            let ty = if let Some(ty) = &param.ty {
                let ty = self.lower(ty);
                if self.closure_fixed(lint.as_ref(), params.len(), Some(index), ty) {
                    redundant.push(index);
                }
                if !expected {
                    binds.push((index as u32, ty));
                }
                ty
            } else {
                // An unwritten type is the expected signature's (§5.6).
                let var = self.infcx.var_at(VarKind::General, param.span);
                let want = wanted
                    .as_ref()
                    .filter(|(inputs, _)| inputs.len() == params.len())
                    .and_then(|(inputs, _)| inputs.get(index).copied());
                if let Some(want) = want {
                    let want = self.normalize(want);
                    self.infcx.unify(var, want);
                }
                var
            };
            self.check_pat_irrefutable(&param.pat, ty, "parameter");
            param_tys.push(ty);
        }
        if !binds.is_empty() {
            self.results.closure_binds.insert(def, binds);
        }
        let ret_ty = match ret {
            Some(ty) => self.lower(ty),
            None => self.infcx.var_at(VarKind::General, block.span),
        };
        let ret_redundant =
            ret.is_some() && self.closure_fixed(lint.as_ref(), params.len(), None, ret_ty);
        if !redundant.is_empty() || ret_redundant {
            self.closure_redundant
                .insert(def, (redundant, ret_redundant));
        }
        // Tie the result to the expected one now, so what follows the call
        // (`.map(fn(x) { … }).len()`) sees the body's type.
        let want = wanted
            .as_ref()
            .filter(|(inputs, _)| inputs.len() == params.len())
            .map(|(_, output)| *output);
        if let Some(want) = want {
            let want = self.normalize(want);
            self.infcx.unify(ret_ty, want);
        }
        let saved = std::mem::replace(&mut self.ret_ty, ret_ty);
        let tries = self.try_converts.len();
        let body_ty = self.check_block(block, Some(ret_ty), false, false);
        self.ret_ty = saved;
        let ended = self.is_never(body_ty) || block.tail.is_none() && self.never_ends(block);
        if !ended {
            self.unify_expect(ret_ty, body_ty, block.span);
        }
        self.check_closure_tries(tries);
        if ended {
            self.open_units.push(ret_ty);
        }
        // A `move` closure takes its captures by value. Otherwise each is
        // taken by the least its uses need: by value if moved out, `&mut` if
        // written, else `&`.
        let used = self
            .captures
            .pop()
            .map(|(_, used)| used)
            .unwrap_or_default();
        self.maybe_copy.set(false);
        let sig = (param_tys, ret_ty);
        let mut env = self.close_captures(
            def,
            used.clone(),
            is_move,
            wanted.is_some(),
            sig.clone(),
            true,
        );
        // A `Copy` verdict that waits on a literal's type is settled once
        // the literals have theirs, as rustc's upvar pass (`settle_closures`).
        // An enclosing closure waits on one nested inside it.
        // So does one that uses a deferred closure (calls it, borrows it).
        let uses_deferred = used
            .iter()
            .any(|&id| self.mentions_deferred(self.results.local(id)));
        if self.maybe_copy.get() || self.deferred_closures.len() > deferred_before || uses_deferred
        {
            let hole = self.infcx.var_at(VarKind::General, block.span);
            self.deferred_closures
                .push((def, used, is_move, wanted.is_some(), sig, hole));
            env = hole;
        }
        // The environment, then the owner's own parameters, so a closure of
        // each instantiation of a generic owner is a type of its own.
        let mut args = vec![GenericArg::Ty(env)];
        args.extend(
            chain_identity(self.ctxt, self.owner)
                .into_iter()
                .map(GenericArg::Ty),
        );
        self.tcx().intern(TyKind::Closure(def, Substs::new(args)))
    }

    /// The captures, kind and environment type of closure `def`. While
    /// `provisional`, a `Copy` verdict may wait on a literal's type
    /// (`maybe_copy`), and nothing is reported.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn close_captures(
        &mut self,
        def: DefId,
        mut used: Vec<LocalId>,
        is_move: bool,
        has_wanted: bool,
        sig: (Vec<Ty>, Ty),
        provisional: bool,
    ) -> Ty {
        let block = self.ctxt.pkg().closure_block(def);
        let (param_tys, ret_ty) = sig;
        self.results.closure_writes.remove(&def);
        self.results.closure_fake_reads.remove(&def);
        let (mut places, diverging, mentions) = self.capture_places(block, &used, is_move);
        // A root only mentioned is not captured.
        used.retain(|&id| {
            places.iter().any(|(place, ..)| place.local == id)
                || !mentions.iter().any(|place| place.local == id)
        });
        // The kind follows the body, not `move`: moving a capture out makes
        // it `FnOnce`, writing one `FnMut`.
        let captured = &used;
        let kind = if self.consumes_block(block, captured) {
            ClosureKind::FnOnce
        } else if mutates_upvar(self.ctxt.pkg(), block, &|expr, pats| {
            self.writes_capture(expr, pats, captured)
        }) {
            // A `move` closure owns its environment, so its writes persist:
            // an `FnMut` body takes `&mut` to it (SIR lowering).
            if self.results.once_closures.contains(&def) {
                ClosureKind::FnOnce
            } else {
                ClosureKind::FnMut
            }
        } else {
            ClosureKind::Fn
        };
        self.results.closure_kinds.insert(def, kind);
        // rustc reports E0594 at each place a `Fn` closure assigns,
        // not one E0744 at the call. Record them while the body is in hand.
        // Only for a closure written at the `Fn` site: one stored in a local
        // first is rustc's unmapped E0525, which stays E0744.
        let writes = if has_wanted {
            writes_upvar(self.ctxt.pkg(), block, &|expr, pats| {
                self.write_place(expr, pats, captured)
            })
        } else {
            Vec::new()
        };
        if !writes.is_empty() {
            self.results.closure_writes.insert(def, writes);
        }
        self.results.closure_sigs.insert(def, (param_tys, ret_ty));
        if !mentions.is_empty() {
            self.results.closure_fake_reads.insert(def, mentions);
        }
        // A root no place covers is captured whole.
        for &id in &used {
            if places.iter().any(|(place, ..)| place.local == id) {
                continue;
            }
            let mode = (!is_move).then_some(Mutability::Not);
            let place = CapturePlace {
                local: id,
                projs: Vec::new(),
            };
            places.push((place, vec![self.results.local(id)], mode));
        }
        for (place, span) in diverging {
            if provisional && self.maybe_copy.get() {
                break;
            }
            let name = self.capture_name(&place);
            self.emit(
                codes::E0753,
                span,
                format!(
                    "this takes all of `{name}` into the closure, but Rust 2021 captures only the parts it binds, and a part left out has a `Drop` impl"
                ),
            );
        }
        let mut fields = Vec::with_capacity(places.len());
        let mut captures = Vec::with_capacity(places.len());
        let mut tys = Vec::with_capacity(places.len());
        for (place, place_tys, mode) in places {
            let ty = place_tys.last().copied().unwrap_or_else(|| self.error_ty());
            // What a `&'a` points to is lent for `'a`, however short the
            // closure's borrow of the place holding that reference would be.
            let mut region = Region::Erased;
            if let (Some(Mutability::Not), Some(CaptureProj::Deref), [.., through, _]) =
                (mode, place.projs.last(), place_tys.as_slice())
            {
                let through = if place.projs.len() == 1 {
                    self.results.local(place.local)
                } else {
                    *through
                };
                if let TyKind::Ref(held, Mutability::Not, _) =
                    self.tcx().kind(self.infcx.resolve(through))
                {
                    region = held;
                }
            }
            fields.push(match mode {
                Some(mutability) => self.tcx().intern(TyKind::Ref(region, mutability, ty)),
                None => ty,
            });
            captures.push((place, mode));
            tys.push(place_tys);
        }
        self.results.closure_captures.insert(def, captures);
        self.capture_tys.insert(def, tys);
        if fields.is_empty() {
            self.unit()
        } else {
            self.tcx().intern(TyKind::Tuple(fields))
        }
    }

    /// Whether `wanted`'s input `index` (`None`: its output) is already
    /// `written`, so the annotation adds nothing.
    pub(super) fn closure_fixed(
        &self,
        wanted: Option<&(Vec<Ty>, Ty)>,
        arity: usize,
        index: Option<usize>,
        written: Ty,
    ) -> bool {
        let Some((inputs, output)) = wanted.filter(|(inputs, _)| inputs.len() == arity) else {
            return false;
        };
        let want = match index {
            Some(index) => inputs[index],
            None => *output,
        };
        let want = self.infcx.resolve(self.normalize(want));
        let written = self.infcx.resolve(written);
        let tcx = self.tcx();
        // An elided lifetime is the expected one, whatever that is.
        let elided = Erase.fold_ty(tcx, want);
        let same = want == written
            || Elided::all(tcx, written) && { elided == Erase.fold_ty(tcx, written) };
        // A `dyn` is a coercion target; a variable, a choice the annotation makes.
        same && !elided.has_infer(tcx)
            && !elided.has_error(tcx)
            && !tcx.flags(elided).intersects(TyFlags::DYN)
    }

    /// Whether a closure is passed as a type that must be `FnOnce` and need
    /// be neither `Fn` nor `FnMut`.
    fn expects_once(&self, expected: Option<Ty>) -> bool {
        let Some(expected) = expected.map(|ty| self.infcx.resolve(ty)) else {
            return false;
        };
        let mut once = false;
        for (obligation, _, _, _) in &self.obligations {
            if self.infcx.resolve(obligation.self_ty) != expected {
                continue;
            }
            match self.ctxt.lang_name(obligation.trait_) {
                Some("FnOnce") => once = true,
                Some("Fn" | "FnMut") => return false,
                _ => {}
            }
        }
        once
    }

    /// The parameter and return types a closure is expected to have: from an
    /// `fn` pointer type, a `dyn Fn` or bounded parameter, or the `Fn`-family
    /// obligation on the inference variable the closure is passed as.
    pub(super) fn expected_closure_sig(&mut self, expected: Option<Ty>) -> Option<(Vec<Ty>, Ty)> {
        let tcx = self.tcx();
        if let Some(boxed) = self.boxed_closure.take() {
            if let Some((inputs, output, _)) = self.fn_bound_sig(boxed) {
                return Some((inputs, output));
            }
        }
        let expected = self.infcx.resolve(expected?);
        if let TyKind::FnPtr(inputs, output) = tcx.kind(expected) {
            return Some((inputs, output));
        }
        if let Some((inputs, output, _)) = self.fn_bound_sig(expected) {
            return Some((inputs, output));
        }

        let obligations = self.obligations.clone();
        obligations.iter().find_map(|(obligation, _, _, _)| {
            if !matches!(
                self.ctxt.lang_name(obligation.trait_),
                Some("Fn" | "FnMut" | "FnOnce")
            ) || self.infcx.resolve(obligation.self_ty) != expected
            {
                return None;
            }
            let mut bound = obligation.substs.tys();
            let (args, output) = (bound.next()?, bound.next()?);
            let inputs = match tcx.kind(self.infcx.resolve(args)) {
                TyKind::Tuple(items) => items,
                TyKind::Unit => Vec::new(),
                _ => vec![args],
            };
            Some((inputs, output))
        })
    }

    /// Whether the call `expr` is of an `FnMut`.
    pub(super) fn calls_mut(&self, expr: &HirExpr) -> bool {
        self.results.call_kinds.get(&self.hir(expr.id)) == Some(&ClosureKind::FnMut)
    }

    /// Whether `expr` writes, `&mut`-borrows or calls a `&mut self` method
    /// on a place rooted at one of `captured`. If `pats` match its value,
    /// whether one of them borrows a part of the place mutably.
    pub(super) fn writes_capture(
        &self,
        expr: &HirExpr,
        pats: &[&HirPat],
        captured: &[LocalId],
    ) -> bool {
        let place = match &expr.kind {
            _ if !pats.is_empty() => {
                if !pats.iter().any(|pat| self.binds_by_mut(pat)) {
                    return false;
                }
                expr
            }
            // `f(r)` writes through the `&mut` it hands on.
            _ if self.reborrow_of(expr) == Some(Mutability::Mut) => expr,
            ExprKind::Assign(_, lhs, _) => lhs,
            ExprKind::Ref(Mutability::Mut, inner) => inner,
            // A `&mut` cast to a raw pointer reborrows uniquely.
            ExprKind::Cast(inner, _) if self.mut_ptr_cast(expr, inner) => inner,
            ExprKind::MethodCall(receiver, ..) => {
                if !self.receiver_by_mut(expr) {
                    return false;
                }
                receiver
            }
            ExprKind::Closure(..) => {
                return self.nested_capture(expr, captured, Some(Mutability::Mut));
            }
            // Calling an `FnMut` writes it.
            ExprKind::Call(callee, _) if self.calls_mut(expr) => callee,
            _ => return false,
        };
        !self.through_raw_deref(place)
            && self
                .place_root(place)
                .is_some_and(|root| captured.contains(&root))
    }

    /// The kind of borrow `expr`, a `&mut` place used as a value, is handed
    /// on as: a coercion or a known reference type reborrows it, not moves.
    pub(super) fn reborrow_of(&self, expr: &HirExpr) -> Option<Mutability> {
        let key = self.hir(expr.id);
        let from = *self.results.ref_coerced_from.get(&key)?;
        if !self.is_mut_ref(from) || self.place_root(expr).is_none() {
            return None;
        }
        match self.tcx().kind(self.infcx.resolve(self.results.expr(key)?)) {
            TyKind::Ref(_, mutability, _) => Some(mutability),
            _ => None,
        }
    }

    /// Whether `call` is a method taking `&mut self`.
    pub(super) fn receiver_by_mut(&self, call: &HirExpr) -> bool {
        self.results
            .method_resolutions
            .get(&self.hir(call.id))
            .and_then(|resolution| self.ctxt.fn_sig(resolution.def))
            .and_then(|sig| sig.inputs.first().copied())
            .is_some_and(|first| {
                matches!(
                    self.tcx().kind_ref(first),
                    TyKind::Ref(_, Mutability::Mut, _)
                )
            })
    }

    /// The captured place `expr` writes by *assigning* it or borrowing
    /// it mutably, with the write's span, so a `Fn`-only use can name it
    /// (rustc's E0594/E0596). Calling an `FnMut` capture is not one: rustc
    /// reports that at the call as an unmapped E0525.
    pub(super) fn write_place(
        &self,
        expr: &HirExpr,
        pats: &[&HirPat],
        captured: &[LocalId],
    ) -> Option<(CapturePlace, Span)> {
        let place = match &expr.kind {
            _ if !pats.is_empty() => {
                if !pats.iter().any(|pat| self.binds_by_mut(pat)) {
                    return None;
                }
                expr
            }
            ExprKind::Assign(_, lhs, _) => lhs,
            ExprKind::Ref(Mutability::Mut, inner) => inner,
            ExprKind::Cast(inner, _) if self.mut_ptr_cast(expr, inner) => inner,
            ExprKind::MethodCall(receiver, ..) => {
                if !self.receiver_by_mut(expr) {
                    return None;
                }
                receiver
            }
            _ => return None,
        };
        if self.through_raw_deref(place) {
            return None;
        }
        let root = self.place_root(place)?;
        if !captured.contains(&root) {
            return None;
        }
        // A local that is not `mut` is `check_mut_receiver`'s E0809 already;
        // rustc reports that one fault once.
        if self.immutable_root(place).is_some() {
            return None;
        }
        let (place, _) = self.expr_capture_path(place)?;
        Some((place, expr.span))
    }

    /// Whether `expr` is a place reached through `*`s and fields of a
    /// local, so a cast of it reborrows rather than moving the local.
    pub(super) fn cast_place(expr: &HirExpr) -> bool {
        match &expr.kind {
            ExprKind::Res(..) => true,
            ExprKind::Deref(inner) | ExprKind::Field(inner, _) | ExprKind::TupleField(inner, _) => {
                Self::cast_place(inner)
            }
            _ => false,
        }
    }

    /// Whether `cast` turns the `&mut` place `inner` into a `*mut`.
    pub(super) fn mut_ptr_cast(&self, cast: &HirExpr, inner: &HirExpr) -> bool {
        self.ref_ptr_cast(cast, inner) == Some(Mutability::Mut)
    }

    /// The pointer mutability when `cast` turns the `&mut` local `inner` into a raw pointer.
    pub(super) fn ref_ptr_cast(&self, cast: &HirExpr, inner: &HirExpr) -> Option<Mutability> {
        let ty = |expr: &HirExpr| self.results.expr(self.hir(expr.id));
        // `*r` of an `&mut &mut T` is a place too: the cast reborrows
        // `**r`, so the capture is `*r`, not `r` by value.
        if !Self::cast_place(inner) || !ty(inner).is_some_and(|ty| self.is_mut_ref(ty)) {
            return None;
        }
        match self.tcx().kind(self.infcx.resolve(ty(cast)?)) {
            TyKind::Ptr(mutability, _) => Some(mutability),
            _ => None,
        }
    }

    /// Whether `expr` is a place reached through a raw pointer's `*`;
    /// writing it does not write the pointer.
    pub(super) fn through_raw_deref(&self, expr: &HirExpr) -> bool {
        match &expr.kind {
            ExprKind::Deref(inner) => {
                let ptr = self
                    .results
                    .expr(self.hir(inner.id))
                    .map(|ty| self.infcx.resolve(ty))
                    .is_some_and(|ty| matches!(self.tcx().kind_ref(ty), TyKind::Ptr(..)));
                ptr || self.through_raw_deref(inner)
            }
            ExprKind::Field(inner, _)
            | ExprKind::TupleField(inner, _)
            | ExprKind::Index(inner, _) => self.through_raw_deref(inner),
            _ => false,
        }
    }

    /// Whether nested closure `expr` captures a place rooted in one of
    /// `captured` in `mode`; by value (`None`) only a non-`Copy` one.
    pub(super) fn nested_capture(
        &self,
        expr: &HirExpr,
        captured: &[LocalId],
        mode: Option<Mutability>,
    ) -> bool {
        let ExprKind::Closure(_, _, _, def) = &expr.kind else {
            return false;
        };
        let (Some(places), Some(tys)) = (
            self.results.closure_captures.get(def),
            self.capture_tys.get(def),
        ) else {
            return false;
        };
        places.iter().zip(tys).any(|((place, have), tys)| {
            *have == mode
                && captured.contains(&place.local)
                && (mode.is_some() || tys.last().is_some_and(|&ty| !self.copies(ty)))
        })
    }

    /// The local a path names: `self` names the receiver's.
    pub(super) fn res_local(&self, res: &Res) -> Option<LocalId> {
        match res {
            Res::Local(id) => Some(*id),
            Res::SelfValue => self.self_local,
            _ => None,
        }
    }

    /// The local a place expression starts from.
    pub(super) fn place_root(&self, expr: &HirExpr) -> Option<LocalId> {
        match &expr.kind {
            ExprKind::Res(res, _) => self.res_local(res),
            ExprKind::Field(inner, _)
            | ExprKind::TupleField(inner, _)
            | ExprKind::Index(inner, _)
            | ExprKind::Deref(inner) => self.place_root(inner),
            _ => None,
        }
    }

    /// Record a use of `id` in every closure being checked that it is
    /// outer to.
    pub(super) fn note_capture(&mut self, id: LocalId) {
        for (outer, used) in &mut self.captures {
            if outer.get(id.index()).copied().unwrap_or(false) && !used.contains(&id) {
                used.push(id);
            }
        }
    }

    /// Whether `ty` is copied rather than moved.
    pub(super) fn copies(&self, ty: Ty) -> bool {
        self.copies_with(ty, false)
    }

    /// `commit`: the impl that makes `ty` `Copy` fixes its literals' types.
    /// Otherwise they stay open and `maybe_copy` notes the verdict is a guess.
    pub(super) fn copies_with(&self, ty: Ty, commit: bool) -> bool {
        let ty = self.infcx.resolve(ty);
        let copies = crate::solve::copy_env_tys(self.ctxt, &self.param_env);
        let lit = |ty| match self.infcx.var_kind_of(ty)? {
            VarKind::Int => Some(self.tcx().int(shiba_types::IntTy::I32)),
            VarKind::Float => Some(self.tcx().float(shiba_types::FloatTy::F64)),
            _ => None,
        };
        let pending = std::cell::RefCell::new(Vec::new());
        let cx = crate::solve::CopyCx {
            copies: &copies,
            env: &self.param_env,
            lit: Some(&lit),
            pending: Some(&pending),
        };
        if crate::solve::is_copy_cx(self.ctxt, ty, &cx) {
            let pending = pending.take();
            if !commit && !pending.is_empty() {
                self.maybe_copy.set(true);
            }
            if commit {
                for (var, decided) in pending {
                    self.infcx.unify(var, decided);
                }
            }
            return true;
        }
        if matches!(
            self.infcx.var_kind_of(ty),
            Some(VarKind::Int | VarKind::Float)
        ) {
            return true;
        }
        if !matches!(self.tcx().kind_ref(ty), TyKind::Param(..)) {
            return false;
        }
        self.obligation("Copy", ty, &[])
            .is_some_and(|obligation| self.solver().select(&obligation, &self.param_env).is_ok())
    }

    /// Whether a closure body moves one of `captured` out.
    pub(super) fn consumes_block(&self, block: &HirBlock, captured: &[LocalId]) -> bool {
        block.stmts.iter().any(|stmt| match &stmt.kind {
            // A pattern that binds nothing by value only mentions.
            StmtKind::Let(pat, _, init) => init
                .as_ref()
                .is_some_and(|init| self.consumes(init, captured, self.binds_by_value(pat))),
            StmtKind::Expr(expr) => self.consumes(expr, captured, true),
            StmtKind::Item(_) => false,
        }) || block
            .tail
            .as_ref()
            .is_some_and(|tail| self.consumes(tail, captured, true))
    }

    /// Whether a let-chain head moves one of `captured` out.
    pub(super) fn parts_consume(&self, parts: &[CondPart], captured: &[LocalId]) -> bool {
        parts.iter().any(|part| match part {
            CondPart::Expr(value) => self.consumes(value, captured, true),
            CondPart::Let(pat, value) => self.consumes(value, captured, self.binds_by_value(pat)),
        })
    }

    /// Whether `expr` moves one of `captured` out; `moving` when its value
    /// is taken rather than read in place.
    pub(super) fn consumes(&self, expr: &HirExpr, captured: &[LocalId], moving: bool) -> bool {
        let value = |expr: &HirExpr| self.consumes(expr, captured, true);
        let place = |expr: &HirExpr| self.consumes(expr, captured, false);
        let block = |block: &HirBlock| self.consumes_block(block, captured);
        if moving && self.reborrow_of(expr).is_some() {
            return place(expr);
        }
        match &expr.kind {
            ExprKind::Res(res, _) => self.res_local(res).is_some_and(|id| {
                moving && captured.contains(&id) && !self.copies(self.results.local(id))
            }),
            // Moving a field moves out of the capture it is reached from.
            ExprKind::Field(inner, _) | ExprKind::TupleField(inner, _) => {
                let moved = moving
                    && self
                        .results
                        .expr(self.hir(expr.id))
                        .is_some_and(|ty| !self.copies(ty))
                    && self.rooted_in(inner, captured);
                moved || place(inner)
            }
            ExprKind::Ref(_, inner) | ExprKind::Deref(inner) => {
                // `*b` with `b: Box<_>` moves the box.
                place(inner) || self.moves_box_through(expr, captured, moving)
            }
            ExprKind::Index(base, index) => place(base) || value(index),
            ExprKind::Cast(inner, _) if self.ref_ptr_cast(expr, inner).is_some() => place(inner),
            ExprKind::Unary(_, inner) | ExprKind::Try(inner) | ExprKind::Cast(inner, _) => {
                value(inner)
            }
            ExprKind::Binary(op, lhs, rhs) => {
                let compare = matches!(
                    op,
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                );
                if compare {
                    place(lhs) || place(rhs)
                } else {
                    value(lhs) || value(rhs)
                }
            }
            ExprKind::Assign(_, lhs, rhs) => place(lhs) || value(rhs),
            ExprKind::ArrayRepeat(item, count) => value(item) || value(count),
            ExprKind::Call(callee, args) => {
                // A `format`/`println` hole borrows its argument.
                let holes = self.results.format_args.contains_key(&self.hir(expr.id));
                // Calling a captured `FnOnce` value moves it.
                let once =
                    self.results.call_kinds.get(&self.hir(expr.id)) == Some(&ClosureKind::FnOnce);
                (if once { value(callee) } else { place(callee) })
                    || args
                        .iter()
                        .any(|arg| if holes { place(arg) } else { value(arg) })
            }
            ExprKind::MethodCall(receiver, _, _, args) => {
                let by_value = self
                    .results
                    .method_resolutions
                    .get(&self.hir(expr.id))
                    .and_then(|resolution| self.ctxt.fn_sig(resolution.def))
                    .and_then(|sig| sig.inputs.first().copied())
                    .is_some_and(|first| !matches!(self.tcx().kind_ref(first), TyKind::Ref(..)));
                let receiver_moved = if by_value {
                    value(receiver)
                } else {
                    place(receiver)
                };
                receiver_moved || args.iter().any(value)
            }
            ExprKind::Tuple(items) | ExprKind::Array(items) => items.iter().any(value),
            ExprKind::StructLit(_, _, fields, base) => {
                fields.iter().any(|(_, field)| value(field)) || base.as_deref().is_some_and(value)
            }
            ExprKind::Block(inner) | ExprKind::Loop(_, inner) | ExprKind::Unsafe(inner) => {
                block(inner)
            }
            ExprKind::If(cond, then, otherwise) => {
                value(cond) || block(then) || otherwise.as_deref().is_some_and(value)
            }
            ExprKind::Match(scrutinee, arms) => {
                let binds = arms.iter().any(|arm| self.binds_by_value(&arm.pat));
                let scrutinee_moved = if binds {
                    value(scrutinee)
                } else {
                    place(scrutinee)
                };
                scrutinee_moved || arms.iter().any(|arm| block(&arm.body))
            }
            ExprKind::While(_, cond, body) => value(cond) || block(body),
            ExprKind::IfChain(parts, then, otherwise) => {
                self.parts_consume(parts, captured)
                    || block(then)
                    || otherwise.as_deref().is_some_and(value)
            }
            ExprKind::WhileChain(_, parts, body) => {
                self.parts_consume(parts, captured) || block(body)
            }
            ExprKind::For(_, _, iter, body) => value(iter) || block(body),
            // A nested closure moves what it captures by value.
            ExprKind::Closure(..) => self.nested_capture(expr, captured, None),
            ExprKind::Return(inner) | ExprKind::Break(_, inner) => {
                inner.as_deref().is_some_and(value)
            }
            ExprKind::Range(start, end, _) => {
                start.as_deref().is_some_and(value) || end.as_deref().is_some_and(value)
            }
            _ => false,
        }
    }

    /// Whether `expr` is a field path rooted in one of `captured`, by value.
    pub(super) fn rooted_in(&self, expr: &HirExpr, captured: &[LocalId]) -> bool {
        match &expr.kind {
            ExprKind::Res(res, _) => self.res_local(res).is_some_and(|id| {
                captured.contains(&id)
                    && !matches!(
                        self.tcx()
                            .kind_ref(self.infcx.resolve(self.results.local(id))),
                        TyKind::Ref(..)
                    )
            }),
            ExprKind::Field(inner, _) | ExprKind::TupleField(inner, _) => {
                self.rooted_in(inner, captured)
            }
            _ => false,
        }
    }

    /// A move of `*b` with `b: Box<_>` moves `b` itself, so the closure
    /// owns it and is `FnOnce` (rustc's `move || *b`).
    pub(super) fn moves_box_through(
        &self,
        expr: &HirExpr,
        captured: &[LocalId],
        moving: bool,
    ) -> bool {
        if !moving {
            return false;
        }
        let ExprKind::Deref(inner) = &expr.kind else {
            return false;
        };
        let ExprKind::Res(res, _) = &inner.kind else {
            return false;
        };
        let Some(id) = self.res_local(res) else {
            return false;
        };
        if !captured.contains(&id) {
            return false;
        }
        let ty = self.infcx.resolve(self.results.local(id));
        let TyKind::Adt(boxed, substs) = self.tcx().kind(ty) else {
            return false;
        };
        // `*b` on a `Copy` pointee copies it and leaves the closure `Fn`.
        let Some(pointee) = substs.ty(0) else {
            return false;
        };
        !self.copies(pointee) && probe::is_box(self.ctxt, boxed)
    }

    /// Whether `pat` binds a non-`Copy` value by value.
    pub(super) fn binds_by_value(&self, pat: &HirPat) -> bool {
        match &pat.kind {
            PatKind::Bind(_, _, id, sub) => {
                let ty = self.infcx.resolve(self.results.local(*id));
                let by_ref = self
                    .results
                    .pat_ty
                    .get(&self.hir(pat.id))
                    .is_some_and(|&matched| self.infcx.resolve(matched) != ty);
                (!by_ref && !self.copies(ty))
                    || sub.as_deref().is_some_and(|sub| self.binds_by_value(sub))
            }
            PatKind::TupleStruct(_, items)
            | PatKind::Tuple(items)
            | PatKind::Slice(items)
            | PatKind::Or(items) => items.iter().any(|item| self.binds_by_value(item)),
            PatKind::Struct(_, fields, _) => {
                fields.iter().any(|(_, field)| self.binds_by_value(field))
            }
            PatKind::Ref(_, inner) => self.binds_by_value(inner),
            PatKind::Wild
            | PatKind::Lit(_)
            | PatKind::Range(..)
            | PatKind::Res(_)
            | PatKind::Rest => false,
        }
    }

    /// Whether `pat` binds a part of what it matches by `&mut`.
    pub(super) fn binds_by_mut(&self, pat: &HirPat) -> bool {
        match &pat.kind {
            PatKind::Bind(_, _, id, sub) => {
                let ty = self.infcx.resolve(self.results.local(*id));
                let matched = self.results.pat_ty.get(&self.hir(pat.id));
                (self.is_mut_ref(ty) && matched.is_some_and(|&ty2| self.infcx.resolve(ty2) != ty))
                    || sub.as_deref().is_some_and(|sub| self.binds_by_mut(sub))
            }
            PatKind::TupleStruct(_, items)
            | PatKind::Tuple(items)
            | PatKind::Slice(items)
            | PatKind::Or(items) => items.iter().any(|item| self.binds_by_mut(item)),
            PatKind::Struct(_, fields, _) => {
                fields.iter().any(|(_, field)| self.binds_by_mut(field))
            }
            PatKind::Ref(_, inner) => self.binds_by_mut(inner),
            PatKind::Wild
            | PatKind::Lit(_)
            | PatKind::Range(..)
            | PatKind::Res(_)
            | PatKind::Rest => false,
        }
    }

    /// Record the use of `value` by the patterns it is matched with.
    fn matched_uses(&self, value: &HirExpr, pats: &[&HirPat], cx: &mut CaptureCx<'_>) {
        let ctx = self.pat_ctx(pats.iter().copied());
        self.note_pattern_capture(value, pats, ctx, cx);
        // Patterns that look through a `&mut` borrow what it points to.
        let through = ctx == Ctx::Write
            && !(pats.iter()).any(|pat| matches!(pat.kind, PatKind::Bind(..)))
            && (self.results.expr(self.hir(value.id)))
                .is_some_and(|ty| self.is_mut_ref(self.infcx.resolve(ty)));
        if through {
            self.referent_uses(value, ctx, cx);
        } else {
            self.expr_uses(value, ctx, cx);
        }
    }

    /// Rust 2021's captures of a closure body: each use of a place rooted
    /// in `captured`, truncated and merged into the fewest places, roots in
    /// `captured`'s order and each root's places by field.
    pub(super) fn capture_places(
        &self,
        block: &HirBlock,
        captured: &[LocalId],
        is_move: bool,
    ) -> (Vec<Capture>, Vec<(CapturePlace, Span)>, Vec<CapturePlace>) {
        let mut cx = CaptureCx {
            captured,
            is_move,
            uses: Vec::new(),
            diverging: Vec::new(),
            mentions: Vec::new(),
        };
        self.block_uses(block, &mut cx);
        let mut merged: Vec<(CapturePlace, Vec<Ty>, Option<Mutability>)> = Vec::new();
        for (mut place, mut tys, mode) in cx.uses {
            let mut keep = place.projs.len();
            // A capture by value cannot move out through a pointer…
            if mode.is_none() {
                if let Some(at) = place
                    .projs
                    .iter()
                    .position(|proj| *proj == CaptureProj::Deref)
                {
                    keep = keep.min(at);
                }
                // …nor out of a type with a `Drop` impl.
                if !self.copies(tys[keep]) {
                    let drops = tys[..keep].iter().position(|&ty| {
                        matches!(self.tcx().kind(self.infcx.resolve(ty)),
                            TyKind::Adt(id, _) if self.ctxt.drop_impl(id).is_some())
                    });
                    if let Some(at) = drops {
                        keep = at;
                    }
                }
            } else if mode == Some(Mutability::Not) {
                // Past a shared reference, a reference to it serves as well.
                let last = place.projs[..keep]
                    .iter()
                    .rposition(|proj| *proj == CaptureProj::Deref);
                if let Some(at) = last {
                    if matches!(
                        self.tcx().kind_ref(self.infcx.resolve(tys[at])),
                        TyKind::Ref(_, Mutability::Not, _)
                    ) {
                        keep = at + 1;
                    }
                }
            }
            place.projs.truncate(keep);
            tys.truncate(keep + 1);
            if let Some(ancestor) = merged
                .iter_mut()
                .find(|(have, ..)| have.is_prefix_of(&place))
            {
                ancestor.2 = stronger(ancestor.2, mode);
                continue;
            }
            let mut mode = mode;
            merged.retain(|(have, _, have_mode)| {
                let absorbed = place.is_prefix_of(have);
                if absorbed {
                    mode = stronger(mode, *have_mode);
                }
                !absorbed
            });
            merged.push((place, tys, mode));
        }
        let mut out = Vec::with_capacity(merged.len());
        for &root in captured {
            let start = out.len();
            out.extend(
                merged
                    .iter()
                    .filter(|(place, ..)| place.local == root)
                    .cloned(),
            );
            out[start..].sort_by(|(a, ..), (b, ..)| field_order(a, b));
        }
        // Only where the place itself is taken by value: an ancestor taken
        // whole is what Rust takes too.
        let diverging = cx
            .diverging
            .into_iter()
            .filter(|(place, _)| {
                out.iter()
                    .any(|(have, _, mode)| have == place && mode.is_none())
            })
            .collect();
        (out, diverging, cx.mentions)
    }

    /// Note a pattern match on a captured place that shiba takes whole by
    /// value where Rust 2021 takes only the parts the patterns bind, when a
    /// part left out has a user `Drop`, which would drop at another time.
    pub(super) fn note_pattern_capture(
        &self,
        scrutinee: &HirExpr,
        pats: &[&HirPat],
        ctx: Ctx,
        cx: &mut CaptureCx<'_>,
    ) {
        if !cx.is_move && ctx != Ctx::Value {
            return;
        }
        let Some((place, tys)) = self.expr_capture_path(scrutinee) else {
            return;
        };
        if !cx.captured.contains(&place.local) {
            return;
        }
        let ty = tys.last().copied().unwrap_or_else(|| self.error_ty());
        if self.uncovered_drop(pats, ty, cx.is_move) {
            cx.diverging.push((place, scrutinee.span));
        }
    }

    /// Whether a part of a `ty` value matched by `pats` that Rust 2021 would
    /// not capture by value (unbound, or bound by reference outside a `move`
    /// closure) has a user `Drop`.
    pub(super) fn uncovered_drop(&self, pats: &[&HirPat], ty: Ty, is_move: bool) -> bool {
        let ty = self.infcx.resolve(ty);
        let tcx = self.tcx();
        let fields: Vec<Ty> = match tcx.kind(ty) {
            TyKind::Tuple(items) => items,
            TyKind::Adt(id, substs) => match self.ctxt.adt_def(id) {
                Some(adt) if adt.variants.len() == 1 => adt.variants[0]
                    .fields
                    .iter()
                    .map(|field| self.ctxt.field_ty(field, &substs))
                    .collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        let mut parts = Vec::new();
        for &pat in pats {
            match &pat.kind {
                PatKind::Wild | PatKind::Rest => {}
                PatKind::Bind(_, _, id, None) => {
                    let by_ref =
                        self.results
                            .pat_ty
                            .get(&self.hir(pat.id))
                            .is_some_and(|&matched| {
                                self.infcx.resolve(matched)
                                    != self.infcx.resolve(self.results.local(*id))
                            });
                    if is_move || !by_ref {
                        return false;
                    }
                }
                PatKind::Tuple(_) | PatKind::TupleStruct(..) | PatKind::Struct(..)
                    if !fields.is_empty() =>
                {
                    parts.push(pat);
                }
                // A read of the whole place (a literal, a variant, …).
                _ => return false,
            }
        }
        if parts.is_empty() {
            return self.has_user_drop(ty, 0);
        }
        (0..fields.len()).any(|index| {
            let subs: Vec<&HirPat> = parts
                .iter()
                .filter_map(|pat| self.field_pat(pat, ty, index, fields.len()))
                .collect();
            self.uncovered_drop(&subs, fields[index], is_move)
        })
    }

    /// The subpattern of a tuple or struct pattern for field `index` of
    /// `count`; `None` where the pattern leaves it out.
    pub(super) fn field_pat<'p>(
        &self,
        pat: &'p HirPat,
        ty: Ty,
        index: usize,
        count: usize,
    ) -> Option<&'p HirPat> {
        match &pat.kind {
            PatKind::Tuple(items) | PatKind::TupleStruct(_, items) => {
                match items
                    .iter()
                    .position(|item| matches!(item.kind, PatKind::Rest))
                {
                    Some(rest) if index >= rest => {
                        let from_end = count - index;
                        let after = items.len() - rest - 1;
                        (from_end <= after).then(|| &items[items.len() - from_end])
                    }
                    _ => items.get(index),
                }
            }
            PatKind::Struct(_, fields, _) => {
                let TyKind::Adt(id, _) = self.tcx().kind(ty) else {
                    return None;
                };
                let name = self.ctxt.adt_def(id)?.variants[0].fields.get(index)?.name;
                fields
                    .iter()
                    .find(|(field, _)| field.name == name)
                    .map(|(_, pat)| pat)
            }
            _ => None,
        }
    }

    /// Whether dropping a `ty` may run a `Drop` impl outside `std` (one of a
    /// type parameter or `dyn` may).
    pub(super) fn has_user_drop(&self, ty: Ty, depth: u32) -> bool {
        if depth > 16 {
            return false;
        }
        let tcx = self.tcx();
        let ty = self.infcx.resolve(ty);
        match tcx.kind(ty) {
            TyKind::Adt(id, substs) => {
                let own = self
                    .ctxt
                    .drop_impl(id)
                    .is_some_and(|imp| !crate::export::in_std(self.ctxt, imp));
                own || substs.tys().any(|arg| self.has_user_drop(arg, depth + 1))
                    || (!crate::export::in_std(self.ctxt, id)
                        && self.ctxt.adt_def(id).is_some_and(|adt| {
                            adt.variants
                                .iter()
                                .flat_map(|variant| &variant.fields)
                                .any(|field| {
                                    self.has_user_drop(
                                        self.ctxt.field_ty(field, &substs),
                                        depth + 1,
                                    )
                                })
                        }))
            }
            TyKind::Tuple(items) => items
                .iter()
                .any(|&item| self.has_user_drop(item, depth + 1)),
            TyKind::Array(inner, _) | TyKind::Slice(inner) => self.has_user_drop(inner, depth + 1),
            TyKind::Closure(_, substs) => substs
                .ty(0)
                .is_some_and(|env| self.has_user_drop(env, depth + 1)),
            TyKind::Param(..) | TyKind::Dyn(..) => true,
            _ => false,
        }
    }

    /// How a captured place is written: `d.0`, `(*r).x`.
    pub(super) fn capture_name(&self, place: &CapturePlace) -> String {
        let pkg = self.ctxt.pkg();
        let mut name = pkg
            .body(self.owner)
            .locals
            .get(place.local.index())
            .and_then(|data| data.name)
            .map_or_else(|| "_".to_string(), |name| name.as_str().to_string());
        for proj in &place.projs {
            name = match proj {
                CaptureProj::Deref => format!("(*{name})"),
                CaptureProj::Field(index) => format!("{name}.{index}"),
            };
        }
        name
    }

    pub(super) fn block_uses(&self, block: &HirBlock, cx: &mut CaptureCx<'_>) {
        for stmt in &block.stmts {
            match &stmt.kind {
                StmtKind::Let(pat, _, init) => {
                    if let Some(init) = init {
                        if !pat.binds() && self.mention(init, cx) {
                            continue;
                        }
                        self.matched_uses(init, &[pat], cx);
                    }
                }
                StmtKind::Expr(expr) => self.expr_uses(expr, Ctx::Value, cx),
                StmtKind::Item(_) => {}
            }
        }
        if let Some(tail) = &block.tail {
            self.expr_uses(tail, Ctx::Value, cx);
        }
    }

    /// How a pattern uses the place it matches: by value if it moves a part
    /// out, else by reference.
    pub(super) fn pat_ctx<'p>(&self, pats: impl Iterator<Item = &'p HirPat> + Clone) -> Ctx {
        if pats.clone().any(|pat| self.binds_by_value(pat)) {
            Ctx::Value
        } else if pats.clone().any(|pat| self.binds_by_mut(pat)) {
            Ctx::Write
        } else {
            Ctx::Read
        }
    }

    /// The path `expr` names, as a closure would capture it.
    pub(super) fn expr_capture_path(&self, expr: &HirExpr) -> Option<(CapturePlace, Vec<Ty>)> {
        capture_path(
            self.ctxt,
            expr,
            // The type before a coercion at the use: the capture holds
            // the value, not what the use coerced it to.
            &|expr| {
                let id = self.hir(expr.id);
                let results = &self.results;
                results
                    .unsized_from
                    .get(&id)
                    .or_else(|| results.ref_coerced_from.get(&id))
                    .or_else(|| results.view_from.get(&id))
                    .or_else(|| results.reified_from.get(&id))
                    .copied()
                    .or_else(|| results.expr(id))
                    .map(|ty| self.infcx.resolve(ty))
            },
            &|res| self.res_local(res),
        )
    }

    /// Whether the method `call` takes by `&self`, or as a copy, what the `&` place
    /// `receiver` points to, not that reference itself: `self.shared.get()`
    /// reads through `self.shared`, which the closure need not borrow.
    fn received_through(&self, call: &HirExpr, receiver: &HirExpr) -> bool {
        let shared = |ty: Ty| match self.tcx().kind(self.infcx.resolve(ty)) {
            TyKind::Ref(_, Mutability::Not, inner) => Some(self.infcx.resolve(inner)),
            _ => None,
        };
        let Some(resolution) = self.results.method_resolutions.get(&self.hir(call.id)) else {
            return false;
        };
        let Some(first) = (self.ctxt.fn_sig(resolution.def)).and_then(|sig| sig.inputs.first())
        else {
            return false;
        };
        let Some(held) = self.results.expr(self.hir(receiver.id)) else {
            return false;
        };
        let first = resolution.substs.subst(self.tcx(), *first);
        let taken = shared(first).or(Some(first));
        let sees_through = |taken: Ty| {
            taken != self.infcx.resolve(held)
                && !matches!(
                    self.tcx().kind_ref(taken),
                    TyKind::Ref(..) | TyKind::Infer(_)
                )
        };
        shared(held).is_some() && taken.is_some_and(sees_through)
    }

    /// The captured places a let-chain head uses: each `let` as a `match`.
    pub(super) fn parts_uses(&self, parts: &[CondPart], cx: &mut CaptureCx<'_>) {
        for part in parts {
            match part {
                CondPart::Expr(value) => self.expr_uses(value, Ctx::Value, cx),
                CondPart::Let(pat, value) => self.matched_uses(value, &[pat], cx),
            }
        }
    }

    fn is_shared_ref(&self, ty: Ty) -> bool {
        matches!(
            self.tcx().kind_ref(self.infcx.resolve(ty)),
            TyKind::Ref(_, Mutability::Not, _)
        )
    }

    /// Record a use of what the reference `expr` points to.
    fn referent_uses(&self, expr: &HirExpr, ctx: Ctx, cx: &mut CaptureCx<'_>) {
        if let Some((mut place, mut tys)) = self.expr_capture_path(expr) {
            let ty = self.infcx.resolve(*tys.last().unwrap());
            if let TyKind::Ref(_, _, pointee) = self.tcx().kind(ty) {
                tys.push(pointee);
                place.projs.push(CaptureProj::Deref);
                self.note_use(place, tys, ctx, cx);
                return;
            }
        }
        self.expr_uses(expr, ctx, cx);
    }

    /// Record the captured places `expr` uses, `ctx` saying how its value is.
    pub(super) fn expr_uses(&self, expr: &HirExpr, ctx: Ctx, cx: &mut CaptureCx<'_>) {
        let handed_on = self.reborrow_of(expr).filter(|_| ctx == Ctx::Value);
        if let Some(mutability) = handed_on {
            let ctx = if mutability.is_mut() {
                Ctx::Write
            } else {
                Ctx::Read
            };
            self.referent_uses(expr, ctx, cx);
            return;
        }
        if let Some((place, tys)) = self.expr_capture_path(expr) {
            self.note_use(place, tys, ctx, cx);
            return;
        }
        let borrow = if ctx == Ctx::Write {
            Ctx::Write
        } else {
            Ctx::Read
        };
        match &expr.kind {
            ExprKind::Lit(_) | ExprKind::Res(..) | ExprKind::Continue(_) => {}
            ExprKind::Deref(inner) if self.through_raw_deref(expr) => {
                self.expr_uses(inner, Ctx::Read, cx);
            }
            ExprKind::Field(inner, _) | ExprKind::TupleField(inner, _) | ExprKind::Deref(inner) => {
                self.expr_uses(inner, borrow, cx);
            }
            ExprKind::Index(base, index) => {
                self.expr_uses(base, borrow, cx);
                self.expr_uses(index, Ctx::Value, cx);
            }
            ExprKind::Ref(mutability, inner) => {
                let ctx = if mutability.is_mut() {
                    Ctx::Write
                } else {
                    Ctx::Read
                };
                self.expr_uses(inner, ctx, cx);
            }
            // `&mut` cast to a raw pointer reborrows uniquely.
            // It borrows through the `&mut`, not the place holding it.
            ExprKind::Cast(inner, _) if self.ref_ptr_cast(expr, inner).is_some() => {
                let ctx = if self.mut_ptr_cast(expr, inner) {
                    Ctx::Write
                } else {
                    Ctx::Read
                };
                self.referent_uses(inner, ctx, cx);
            }
            ExprKind::Unary(_, inner) | ExprKind::Try(inner) | ExprKind::Cast(inner, _) => {
                self.expr_uses(inner, Ctx::Value, cx);
            }
            ExprKind::Binary(op, lhs, rhs) => {
                let compare = matches!(
                    op,
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                );
                let ctx = if compare { Ctx::Read } else { Ctx::Value };
                self.expr_uses(lhs, ctx, cx);
                self.expr_uses(rhs, ctx, cx);
            }
            ExprKind::Assign(_, lhs, rhs) => {
                self.expr_uses(lhs, Ctx::Write, cx);
                self.expr_uses(rhs, Ctx::Value, cx);
            }
            ExprKind::ArrayRepeat(item, count) => {
                self.expr_uses(item, Ctx::Value, cx);
                self.expr_uses(count, Ctx::Value, cx);
            }
            ExprKind::Call(callee, args) => {
                let id = self.hir(expr.id);
                let holes = self.results.format_args.contains_key(&id);
                let once = self.results.call_kinds.get(&id) == Some(&ClosureKind::FnOnce);
                let ctx = if self.calls_mut(expr) {
                    Ctx::Write
                } else if once {
                    Ctx::Value
                } else {
                    Ctx::Read
                };
                if !(self.results.builtin_callees).contains_key(&self.hir(callee.id)) {
                    self.expr_uses(callee, ctx, cx);
                }
                let sig = match callee.kind {
                    ExprKind::Res(Res::Def(def), _) => self.ctxt.fn_sig(def),
                    _ => None,
                };
                for (at, arg) in args.iter().enumerate() {
                    // A `&T` given for a `&T` is reborrowed.
                    let takes = sig.and_then(|sig| sig.inputs.get(at).copied());
                    if takes.is_some_and(|ty| self.is_shared_ref(ty))
                        && (self.results.expr(self.hir(arg.id)))
                            .is_some_and(|ty| self.is_shared_ref(ty))
                    {
                        self.referent_uses(arg, Ctx::Read, cx);
                    } else {
                        self.expr_uses(arg, if holes { Ctx::Read } else { Ctx::Value }, cx);
                    }
                }
            }
            ExprKind::MethodCall(receiver, _, _, args) => {
                let first = self
                    .results
                    .method_resolutions
                    .get(&self.hir(expr.id))
                    .and_then(|resolution| self.ctxt.fn_sig(resolution.def))
                    .and_then(|sig| sig.inputs.first().copied());
                let ctx = match first.map(|first| self.tcx().kind(first)) {
                    Some(TyKind::Ref(_, Mutability::Mut, _)) => Ctx::Write,
                    Some(TyKind::Ref(..)) | None => Ctx::Read,
                    Some(_) => Ctx::Value,
                };
                if ctx != Ctx::Write && self.received_through(expr, receiver) {
                    self.referent_uses(receiver, Ctx::Read, cx);
                } else {
                    self.expr_uses(receiver, ctx, cx);
                }
                for arg in args {
                    self.expr_uses(arg, Ctx::Value, cx);
                }
            }
            ExprKind::Tuple(items) | ExprKind::Array(items) => {
                for item in items {
                    self.expr_uses(item, Ctx::Value, cx);
                }
            }
            ExprKind::StructLit(_, _, fields, base) => {
                for (_, field) in fields {
                    self.expr_uses(field, Ctx::Value, cx);
                }
                if let Some(base) = base {
                    self.note_base_capture(base, fields, cx);
                    self.expr_uses(base, Ctx::Value, cx);
                }
            }
            ExprKind::Block(block) | ExprKind::Loop(_, block) | ExprKind::Unsafe(block) => {
                self.block_uses(block, cx);
            }
            ExprKind::If(cond, then, otherwise) => {
                self.expr_uses(cond, Ctx::Value, cx);
                self.block_uses(then, cx);
                if let Some(otherwise) = otherwise {
                    self.expr_uses(otherwise, Ctx::Value, cx);
                }
            }
            ExprKind::Match(scrutinee, arms) => {
                let mention = arms.iter().all(|arm| self.tests_nothing(&arm.pat))
                    && self.mention(scrutinee, cx);
                if !mention {
                    let pats: Vec<&HirPat> = arms.iter().map(|arm| &arm.pat).collect();
                    self.matched_uses(scrutinee, &pats, cx);
                }
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        self.expr_uses(guard, Ctx::Value, cx);
                    }
                    self.block_uses(&arm.body, cx);
                }
            }
            ExprKind::While(_, cond, body) => {
                self.expr_uses(cond, Ctx::Value, cx);
                self.block_uses(body, cx);
            }
            ExprKind::IfChain(parts, then, otherwise) => {
                self.parts_uses(parts, cx);
                self.block_uses(then, cx);
                if let Some(otherwise) = otherwise {
                    self.expr_uses(otherwise, Ctx::Value, cx);
                }
            }
            ExprKind::WhileChain(_, parts, body) => {
                self.parts_uses(parts, cx);
                self.block_uses(body, cx);
            }
            ExprKind::For(_, _, iter, body) => {
                self.expr_uses(iter, Ctx::Value, cx);
                self.block_uses(body, cx);
            }
            // A nested closure uses what it captures, as it captures it.
            ExprKind::Closure(_, _, _, def) => {
                let def = *def;
                // What it only mentions, this closure mentions too.
                for place in self
                    .results
                    .closure_fake_reads
                    .get(&def)
                    .into_iter()
                    .flatten()
                {
                    if cx.captured.contains(&place.local) && !cx.mentions.contains(place) {
                        cx.mentions.push(place.clone());
                    }
                }
                let places = self.results.closure_captures.get(&def);
                let tys = self.capture_tys.get(&def);
                let (Some(places), Some(tys)) = (places, tys) else {
                    return;
                };
                for ((place, mode), tys) in places.iter().zip(tys) {
                    let ctx = match mode {
                        None => Ctx::Value,
                        Some(Mutability::Not) => Ctx::Read,
                        Some(Mutability::Mut) => Ctx::Write,
                    };
                    self.note_use(place.clone(), tys.clone(), ctx, cx);
                }
            }
            ExprKind::Return(inner) | ExprKind::Break(_, inner) => {
                if let Some(inner) = inner {
                    self.expr_uses(inner, Ctx::Value, cx);
                }
            }
            ExprKind::Range(start, end, _) => {
                for bound in [start, end].into_iter().flatten() {
                    self.expr_uses(bound, Ctx::Value, cx);
                }
            }
        }
    }

    /// Whether `expr` names a place, which a pattern that binds and
    /// tests nothing only mentions: noted, not captured.
    pub(super) fn mention(&self, expr: &HirExpr, cx: &mut CaptureCx<'_>) -> bool {
        let Some((place, _)) = self.expr_capture_path(expr) else {
            return false;
        };
        if cx.captured.contains(&place.local) && !cx.mentions.contains(&place) {
            cx.mentions.push(place);
        }
        true
    }

    /// Whether `pat` matches every value without reading or binding any of
    /// it, as SIR's `test_pattern` lowers it.
    pub(super) fn tests_nothing(&self, pat: &HirPat) -> bool {
        match &pat.kind {
            PatKind::Wild | PatKind::Rest => true,
            PatKind::Tuple(items) => items.iter().all(|item| self.tests_nothing(item)),
            PatKind::Ref(_, inner) => self.tests_nothing(inner),
            PatKind::Struct(_, fields, _) => {
                self.one_variant(pat) && fields.iter().all(|(_, field)| self.tests_nothing(field))
            }
            PatKind::TupleStruct(_, items) => {
                self.one_variant(pat) && items.iter().all(|item| self.tests_nothing(item))
            }
            _ => false,
        }
    }

    /// Whether `pat` matches an ADT of one variant, which no test reads.
    pub(super) fn one_variant(&self, pat: &HirPat) -> bool {
        let Some(&ty) = self.results.pat_ty.get(&self.hir(pat.id)) else {
            return false;
        };
        match self.tcx().kind(self.peel_refs(self.infcx.resolve(ty))) {
            TyKind::Adt(id, _) => self
                .ctxt
                .adt_def(id)
                .is_some_and(|adt| adt.variants.len() == 1),
            _ => false,
        }
    }

    /// `S { a, ..base }` on a captured `base`: Rust 2021 takes only the
    /// fields not written, so a written one with a user `Drop` diverges.
    pub(super) fn note_base_capture(
        &self,
        base: &HirExpr,
        fields: &[(shiba_ast::Ident, HirExpr)],
        cx: &mut CaptureCx<'_>,
    ) {
        let Some((place, tys)) = self.expr_capture_path(base) else {
            return;
        };
        let ty = self
            .infcx
            .resolve(tys.last().copied().unwrap_or_else(|| self.error_ty()));
        if !cx.captured.contains(&place.local) || self.copies(ty) {
            return;
        }
        let TyKind::Adt(id, substs) = self.tcx().kind(ty) else {
            return;
        };
        let Some(variant) = self.ctxt.adt_def(id).and_then(|adt| adt.variants.first()) else {
            return;
        };
        let written = variant.fields.iter().any(|field| {
            fields.iter().any(|(name, _)| name.name == field.name)
                && self.has_user_drop(self.ctxt.field_ty(field, &substs), 0)
        });
        if written {
            cx.diverging.push((place, base.span));
        }
    }

    /// Record a use of `place` if it is rooted in a capture. A `move`
    /// closure takes everything by value; otherwise a copy is a shared
    /// borrow.
    pub(super) fn note_use(
        &self,
        place: CapturePlace,
        tys: Vec<Ty>,
        ctx: Ctx,
        cx: &mut CaptureCx<'_>,
    ) {
        if !cx.captured.contains(&place.local) {
            return;
        }
        let mode = if cx.is_move {
            None
        } else {
            match ctx {
                Ctx::Value if tys.last().is_some_and(|&ty| self.copies(ty)) => {
                    Some(Mutability::Not)
                }
                Ctx::Value => None,
                Ctx::Read => Some(Mutability::Not),
                Ctx::Write => Some(Mutability::Mut),
            }
        };
        cx.uses.push((place, tys, mode));
    }
}
