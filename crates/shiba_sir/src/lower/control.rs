//! Branches, loops and jumps.

use super::places::pointers_to;
use super::{
    body_bindings, param_env, AggKind, BinOp, BlockId, ByRef, CastKind, CondPart, Const, DefId,
    DefKind, ExprKind, FxHashMap, GenericArg, GuardBinds, HirArm, HirBlock, HirExpr, HirPat,
    InferCtxt, Local, LocalId, LoopTarget, Lowerer, Mutability, Operand, PatKind, PatState, Place,
    Region, Rvalue, Solver, Stmt, Substs, Symbol, Terminator, TraitRef, Ty, TyKind, UintTy,
};

impl Lowerer<'_, '_> {
    // ---- control flow -----------------------------------------------------

    pub(super) fn if_into(
        &mut self,
        cond: &HirExpr,
        then: &HirBlock,
        otherwise: Option<&HirExpr>,
        dest: Place,
    ) {
        // The condition's temporaries die before either branch runs.
        let flag = self.temp(self.tcx().bool());
        self.enter_temps();
        let value = self.expr(cond);
        self.assign(Place::new(flag), Rvalue::Use(value));
        self.exit_scope();
        let then_block = self.new_block();
        let else_block = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::SwitchInt(
            Operand::Copy(Place::new(flag)),
            vec![(1, then_block)],
            else_block,
        ));
        self.start(then_block);
        let value = self.block_value(then);
        self.assign_operand(dest.clone(), value);
        self.goto(join);
        self.start(else_block);
        if let Some(otherwise) = otherwise {
            self.expr_into(otherwise, dest.clone());
        } else {
            let value = self.unit();
            self.assign(dest.clone(), Rvalue::Use(value));
        }
        self.goto(join);
        self.start(join);
    }

    /// A let-chain head. Each part opens a scope; a part that fails
    /// ends every scope opened so far and jumps to `fail` (Rust 2024: the
    /// scrutinee temporaries die before the `else`). On success the scopes
    /// stay open for the body; the caller exits them.
    pub(super) fn cond_chain(&mut self, parts: &[CondPart], fail: BlockId) {
        let depth = self.scopes.len();
        for part in parts {
            let pass = self.new_block();
            let failed = self.new_block();
            self.enter_scope();
            let bind = match part {
                CondPart::Expr(cond) => {
                    // A `&&` operand's temporaries die before the next part.
                    let flag = self.condition(cond);
                    self.terminate(Terminator::SwitchInt(flag, vec![(1, pass)], failed));
                    None
                }
                CondPart::Let(pat, value) => {
                    let place = if pat.has_ref_mut() {
                        self.mut_place(value)
                    } else {
                        self.base_place(value)
                    };
                    self.test_pattern(pat, &place, pass, failed);
                    Some((pat, place))
                }
            };
            // Before the bindings join the scope: the failing path has none.
            self.start(failed);
            self.unwind(depth);
            self.goto(fail);
            self.start(pass);
            if let Some((pat, place)) = bind {
                self.bind_pattern(pat, &place);
            }
        }
    }

    pub(super) fn if_chain_into(
        &mut self,
        parts: &[CondPart],
        then: &HirBlock,
        otherwise: Option<&HirExpr>,
        dest: Place,
    ) {
        let else_block = self.new_block();
        let join = self.new_block();
        self.cond_chain(parts, else_block);
        let value = self.block_value(then);
        self.assign_operand(dest.clone(), value);
        for _ in parts {
            self.exit_scope();
        }
        self.goto(join);
        self.start(else_block);
        if let Some(otherwise) = otherwise {
            self.expr_into(otherwise, dest.clone());
        } else {
            let value = self.unit();
            self.assign(dest.clone(), Rvalue::Use(value));
        }
        self.goto(join);
        self.start(join);
    }

    pub(super) fn while_chain_into(
        &mut self,
        label: Option<Symbol>,
        parts: &[CondPart],
        body: &HirBlock,
        dest: Place,
    ) {
        let head = self.new_block();
        let join = self.new_block();
        let value = self.temp(self.tcx().unit());
        let depth = self.scopes.len();
        self.goto(head);
        self.start(head);
        self.cond_chain(parts, join);
        self.loops.push(LoopTarget {
            label,
            break_to: join,
            continue_to: head,
            value,
            depth,
        });
        self.enter_scope();
        let _ = self.block_value(body);
        self.exit_scope();
        for _ in parts {
            self.exit_scope();
        }
        self.goto(head);
        self.loops.pop();
        self.start(join);
        let value = self.unit();
        self.assign(dest, Rvalue::Use(value));
    }

    pub(super) fn match_into(&mut self, scrutinee: &HirExpr, arms: &[HirArm], dest: Place) {
        // What `if let` and `let .. else` make to test `P` dies before the
        // `else` runs, as in Rust 2024.
        let (arms, otherwise) = match arms {
            [first, last]
                if first.sugar
                    && last.guard.is_none()
                    && matches!(last.pat.kind, PatKind::Wild) =>
            {
                (std::slice::from_ref(first), Some(&last.body))
            }
            _ => (arms, None),
        };
        let outside = self.scopes.len();
        let held: Vec<usize> = self.scopes.iter().map(|scope| scope.locals.len()).collect();
        if otherwise.is_some() {
            self.enter_temps();
        }
        // Arms that test nothing on an uncaptured scrutinee read none
        // of it, so a never-written stand-in serves.
        let named = if self.uncaptured(scrutinee) {
            let ty = self.ty_of(scrutinee);
            let ty = self
                .tcx()
                .intern(TyKind::Ref(Region::Erased, Mutability::Not, ty));
            Some(Place::new(self.temp(ty)).deref())
        } else {
            // A match mentions its scrutinee, so the loans its value
            // holds stay live to here (rustc's `FakeRead(ForMatchedPlace)`).
            let mutable = arms.iter().any(|arm| arm.pat.has_ref_mut());
            self.matched_place(scrutinee, mutable)
                .inspect(|place| self.push(Stmt::Mention(place.clone())))
        };
        let place = match named {
            Some(place) => place,
            None => self.base_place(scrutinee),
        };
        // What a `let .. else` keeps to the end of its block: the scope that
        // has it, and where in that scope.
        let kept = (held.into_iter().enumerate())
            .map(|(at, from)| (at, from..self.scopes[at].locals.len()))
            .find(|(_, range)| !range.is_empty());
        let join = self.new_block();
        let mut current = self.here();
        for arm in arms {
            let body = self.new_block();
            let next = self.new_block();
            // A guarded arm tries each alternative of its or-patterns in
            // turn, binding from it; a failing guard tries the next, as Rust,
            // but a failing let-chain condition does not.
            let strict = !arm.sugar;
            let expanded;
            let candidates = if arm.guard.is_some() && arm.pat.has_binding_or() {
                expanded = arm.pat.or_alternatives();
                expanded.as_slice()
            } else {
                std::slice::from_ref(&arm.pat)
            };
            let mut tests = Vec::with_capacity(candidates.len());
            for (index, candidate) in candidates.iter().enumerate() {
                let fail = if index + 1 == candidates.len() {
                    next
                } else {
                    self.new_block()
                };
                let pass = self.new_block();
                self.start(current);
                self.tested = (strict && arm.guard.is_some()).then(Vec::new);
                self.test_pattern(candidate, &place, pass, fail);
                tests.push((pass, fail, self.tested.take().unwrap_or_default()));
                current = fail;
            }
            let depth = self.scopes.len();
            self.enter_scope();
            let outer = self.enter_pattern(&arm.pat);
            for (candidate, (pass, fail, tested)) in candidates.iter().zip(tests) {
                self.start(pass);
                let Some(guard) = &arm.guard else {
                    self.bind_pat(candidate, &place);
                    continue;
                };
                let outer_binds = self.guard_binds.replace(GuardBinds {
                    strict,
                    ..GuardBinds::default()
                });
                // Before a `ref mut` binding borrows what a pointer leads to. The conditions of a
                // let-chain come after its bindings, and may change it.
                let mut pointers = Vec::new();
                if strict && (candidate.binds() || !tested.is_empty()) {
                    pointers = pointers_to(&place);
                    pointers.extend(tested.iter().flat_map(pointers_to));
                }
                let mut held = self.hold(pointers);
                self.bind_pat(candidate, &place);
                let binds =
                    std::mem::replace(&mut self.guard_binds, outer_binds).unwrap_or_default();
                let span = std::mem::replace(&mut self.span, candidate.span);
                held.extend(self.hold_for_guard(&binds, tested));
                self.span = span;
                // A guard's own patterns bind afresh.
                let pattern = self.enter_pattern_state(Default::default());
                // The guard's temporaries die before the arm runs, as Rust's.
                let flag = self.temp(self.tcx().bool());
                self.enter_temps();
                let value = self.expr(guard);
                self.assign(Place::new(flag), Rvalue::Use(value));
                self.enter_pattern_state(pattern);
                for (id, ..) in &binds.values {
                    for id in self.same_binding(*id) {
                        self.guard_places.remove(&id);
                    }
                }
                for (id, ..) in &binds.ref_muts {
                    for id in self.same_binding(*id) {
                        self.guard_places.remove(&id);
                    }
                }
                self.read_held(held);
                self.exit_scope();
                let passed = self.new_block();
                let failed = self.new_block();
                let value = Operand::Copy(Place::new(flag));
                self.terminate(Terminator::SwitchInt(value, vec![(1, passed)], failed));
                self.start(failed);
                self.unwind(depth);
                self.goto(if strict { fail } else { next });
                self.start(passed);
                for (_, local, value, span) in binds.values {
                    let span = std::mem::replace(&mut self.span, span);
                    self.assign(Place::new(local), Rvalue::Use(value));
                    self.span = span;
                }
                self.goto(body);
            }
            self.enter_pattern_state(outer);
            if arm.guard.is_none() {
                self.goto(body);
            }
            self.start(body);
            let value = self.block_value(&arm.body);
            self.assign_operand(dest.clone(), value);
            self.unwind(outside);
            self.pop_scope();
            self.goto(join);
            current = next;
        }
        self.start(current);
        if let Some(otherwise) = otherwise {
            self.exit_scope();
            // The kept temporaries die here too. The `else` leaves, so its
            // jumps must not end them again.
            let kept = kept.map(|(at, range)| {
                let from = range.start;
                let locals: Vec<Local> = self.scopes[at].locals.drain(range).collect();
                for local in self.death_order(locals.iter().copied()) {
                    self.push(Stmt::StorageDead(local));
                }
                (at, from, locals)
            });
            let value = self.block_value(otherwise);
            self.assign_operand(dest, value);
            self.goto(join);
            if let Some((at, from, locals)) = kept {
                self.scopes[at].locals.splice(from..from, locals);
            }
        } else {
            self.terminate(Terminator::Unreachable);
        }
        self.start(join);
    }

    /// As Rust's fake borrows, a guard holds a shared borrow of
    /// each place the arm's tests read and of each by-value binding's place,
    /// and sees a `&mut` binding through `&`; so borrowck rejects a guard that
    /// reassigns or `&mut`-borrows the scrutinee, or moves or mutates a
    /// binding. A pointer on the way to one may not change either: it may lead to a shorter
    /// slice. Returns the borrows, to be read after the guard.
    pub(super) fn hold_for_guard(
        &mut self,
        binds: &GuardBinds,
        mut tested: Vec<Place>,
    ) -> Vec<(Local, Ty)> {
        for (_, _, value, _) in &binds.values {
            if let Operand::Copy(place) | Operand::Move(place) = value {
                tested.extend(pointers_to(place));
            }
        }
        // A `&mut` binding already holds what it overlaps.
        tested.retain(|place| {
            !binds.ref_muts.iter().any(|(_, _, bound)| {
                bound.local == place.local
                    && (bound.proj.starts_with(&place.proj) || place.proj.starts_with(&bound.proj))
            })
        });
        let mut held = self.hold(tested);
        for (id, _, value, span) in &binds.values {
            let (Operand::Copy(place) | Operand::Move(place)) = value else {
                continue;
            };
            let span = std::mem::replace(&mut self.span, *span);
            let (shared, ty) = self.shared_borrow(place);
            self.span = span;
            if binds.strict {
                self.body.locals[shared.index()].name = self.hir.local(*id).name;
                self.guard_views.push(shared);
            }
            for id in self.same_binding(*id) {
                self.guard_places.insert(id, Place::new(shared).deref());
            }
            held.push((shared, ty));
        }
        for (id, local, _) in &binds.ref_muts {
            let (shared, ty) = self.shared_borrow(&Place::new(*local));
            self.body.locals[shared.index()].name = self.hir.local(*id).name;
            self.guard_views.push(shared);
            for id in self.same_binding(*id) {
                self.guard_places.insert(id, Place::new(shared).deref());
            }
            held.push((shared, ty));
        }
        held
    }

    /// A fake borrow of each of `places`, for `read_held`.
    pub(super) fn hold(&mut self, places: Vec<Place>) -> Vec<(Local, Ty)> {
        let mut held: Vec<(Local, Ty)> = Vec::new();
        for (at, place) in places.iter().enumerate() {
            if !places[..at].contains(place) {
                let borrow = self.shared_borrow(place);
                self.fake_borrows.push(borrow.0);
                held.push(borrow);
            }
        }
        held
    }

    /// Read borrows that were held, which ends them.
    pub(super) fn read_held(&mut self, held: Vec<(Local, Ty)>) {
        for (shared, ty) in held {
            let read = self.temp(ty);
            self.assign(
                Place::new(read),
                Rvalue::Use(Operand::Copy(Place::new(shared))),
            );
        }
    }

    pub(super) fn shared_borrow(&mut self, place: &Place) -> (Local, Ty) {
        let ty = place.ty(&self.body, self.ctxt);
        let ty = self
            .tcx()
            .intern(TyKind::Ref(Region::Erased, Mutability::Not, ty));
        let shared = self.temp(ty);
        self.assign(
            Place::new(shared),
            Rvalue::Ref(Mutability::Not, place.clone()),
        );
        (shared, ty)
    }

    /// Start binding `pat`, whose alternatives share a local per name;
    /// returns the state to restore.
    pub(super) fn enter_pattern(&mut self, pat: &HirPat) -> PatState {
        let mut ids = Vec::new();
        pat.bindings(&mut ids);
        let mut groups: FxHashMap<Symbol, Vec<LocalId>> = FxHashMap::default();
        for id in ids {
            if let Some(name) = self.hir.local(id).name {
                groups.entry(name).or_default().push(id);
            }
        }
        self.enter_pattern_state((FxHashMap::default(), groups))
    }

    pub(super) fn enter_pattern_state(&mut self, (locals, groups): PatState) -> PatState {
        let locals = std::mem::replace(&mut self.pat_locals, locals);
        let groups = std::mem::replace(&mut self.pat_groups, groups);
        (locals, groups)
    }

    /// The HIR locals one binding of the current pattern is, one per
    /// or-pattern alternative.
    pub(super) fn same_binding(&self, id: LocalId) -> Vec<LocalId> {
        self.hir
            .local(id)
            .name
            .and_then(|name| self.pat_groups.get(&name))
            .filter(|ids| ids.contains(&id))
            .cloned()
            .unwrap_or_else(|| vec![id])
    }

    pub(super) fn loop_into(
        &mut self,
        expr: &HirExpr,
        label: Option<Symbol>,
        body: &HirBlock,
        dest: Place,
    ) {
        let ty = self.ty_of(expr);
        let result = self.temp(ty);
        let head = self.new_block();
        let join = self.new_block();
        self.goto(head);
        self.start(head);
        self.loops.push(LoopTarget {
            label,
            break_to: join,
            continue_to: head,
            value: result,
            depth: self.scopes.len(),
        });
        self.enter_scope();
        let _ = self.block_value(body);
        self.exit_scope();
        self.goto(head);
        self.loops.pop();
        self.start(join);
        let value = Operand::Move(Place::new(result));
        self.assign(dest, Rvalue::Use(value));
    }

    pub(super) fn while_into(
        &mut self,
        label: Option<Symbol>,
        cond: &HirExpr,
        body: &HirBlock,
        dest: Place,
    ) {
        let head = self.new_block();
        let body_block = self.new_block();
        let join = self.new_block();
        let value = self.temp(self.tcx().unit());
        self.goto(head);
        self.start(head);
        // The condition's temporaries die before the body, each turn.
        let flag = self.temp(self.tcx().bool());
        self.enter_temps();
        let condition = self.expr(cond);
        self.assign(Place::new(flag), Rvalue::Use(condition));
        self.exit_scope();
        self.terminate(Terminator::SwitchInt(
            Operand::Copy(Place::new(flag)),
            vec![(1, body_block)],
            join,
        ));
        self.start(body_block);
        self.loops.push(LoopTarget {
            label,
            break_to: join,
            continue_to: head,
            value,
            depth: self.scopes.len(),
        });
        self.enter_scope();
        let _ = self.block_value(body);
        self.exit_scope();
        self.goto(head);
        self.loops.pop();
        self.start(join);
        let value = self.unit();
        self.assign(dest, Rvalue::Use(value));
    }

    pub(super) fn for_into(
        &mut self,
        label: Option<Symbol>,
        pat: &HirPat,
        iter: &HirExpr,
        body: &HirBlock,
        dest: Place,
    ) {
        if let ExprKind::Range(Some(start), Some(end), false) = &iter.kind {
            let ty = self.pat_ty(pat);
            let counted = matches!(self.tcx().kind_ref(ty), TyKind::Int(_) | TyKind::Uint(_))
                && matches!(
                    pat.kind,
                    PatKind::Bind(ByRef::No, _, _, None) | PatKind::Wild
                );
            if counted {
                self.counted_for(label, pat, start, end, ty, body, dest);
                return;
            }
        }
        if self.slice_for(label, pat, iter, body, &dest) {
            return;
        }
        // An array iterates through the slice it unsizes to, and one taken by
        // value hands out copies of its elements; one whose elements are not
        // `Copy` is moved into its `IntoIterator` impl.
        let iter_ty = self.ty_of(iter);
        let copies = match self.tcx().kind(iter_ty) {
            TyKind::Array(elem, _) => self.is_copy(elem),
            _ => true,
        };
        let ctxt = self.ctxt;
        let tcx = ctxt.tcx();
        let slice_ref = |mutability, elem| {
            let slice = tcx.intern(TyKind::Slice(elem));
            tcx.intern(TyKind::Ref(Region::Erased, mutability, slice))
        };
        let (source_ty, by_value) = match tcx.kind(iter_ty) {
            TyKind::Array(elem, _) if copies => (slice_ref(Mutability::Not, elem), true),
            TyKind::Ref(_, mutability, inner) => match tcx.kind(inner) {
                TyKind::Array(elem, _) => (slice_ref(mutability, elem), false),
                _ => (iter_ty, false),
            },
            _ => (iter_ty, false),
        };
        let found = match self.find_method(source_ty, "into_iter") {
            Some((def, substs)) => self.fn_output(def, &substs).map(|out| (def, substs, out)),
            // `I: IntoIterator`: the trait's method, which mono resolves.
            None => self
                .deferred_method(source_ty, "IntoIterator", "into_iter")
                .map(|(def, substs, trait_)| {
                    let out = tcx.intern(TyKind::Projection {
                        trait_,
                        substs: substs.clone(),
                        name: Symbol::intern("IntoIter"),
                    });
                    (def, substs, out)
                }),
        };
        let Some((into_iter, into_substs, iterator_ty)) = found else {
            self.terminate(Terminator::Unreachable);
            return;
        };
        let iterator = self.temp(iterator_ty);
        let value = if by_value {
            let place = self.base_place(iter);
            let array_ref = tcx.intern(TyKind::Ref(Region::Erased, Mutability::Not, iter_ty));
            let borrowed = self.temp(array_ref);
            self.assign(borrowed, Rvalue::Ref(Mutability::Not, place));
            let unsized_ = Operand::Move(Place::new(borrowed));
            let slice = self.temp(source_ty);
            self.assign(slice, Rvalue::Cast(CastKind::Unsize, unsized_, source_ty));
            Operand::Move(Place::new(slice))
        } else if source_ty != iter_ty {
            let array_ref = self.expr(iter);
            let slice = self.temp(source_ty);
            self.assign(slice, Rvalue::Cast(CastKind::Unsize, array_ref, source_ty));
            Operand::Move(Place::new(slice))
        } else {
            self.expr(iter)
        };
        let func = self.fn_item(into_iter, &into_substs);
        self.call(func, vec![value], Place::new(iterator));
        let found = match self.find_method(iterator_ty, "next") {
            Some((def, substs)) => self.fn_output(def, &substs).map(|out| (def, substs, out)),
            // `I: Iterator`, or a `-> impl Iterator`: `Iterator::next` on it,
            // which mono resolves; the item is the pattern's type.
            None => self
                .deferred_method(iterator_ty, "Iterator", "next")
                .and_then(|(def, substs, _)| {
                    let (option, _) = self.adt_of(self.ctxt.fn_sig(def)?.output)?;
                    let item = GenericArg::Ty(self.pat_ty(pat));
                    let out = tcx.intern(TyKind::Adt(option, Substs::new(vec![item])));
                    Some((def, substs, out))
                }),
        };
        let Some((next_fn, next_substs, option_ty)) = found else {
            self.terminate(Terminator::Unreachable);
            return;
        };
        let item_ty = self
            .adt_of(option_ty)
            .and_then(|(_, substs)| substs.ty(0))
            .unwrap_or_else(|| self.error());
        let head = self.new_block();
        let some_block = self.new_block();
        let join = self.new_block();
        self.goto(head);
        self.start(head);
        let option = self.temp(option_ty);
        let reference_ty =
            self.tcx()
                .intern(TyKind::Ref(Region::Erased, Mutability::Mut, iterator_ty));
        let reference = self.temp(reference_ty);
        self.assign(
            reference,
            Rvalue::Ref(Mutability::Mut, Place::new(iterator)),
        );
        let func = self.fn_item(next_fn, &next_substs);
        self.call(
            func,
            vec![Operand::Move(Place::new(reference))],
            Place::new(option),
        );
        let tag = self.temp(self.tcx().uint(UintTy::Usize));
        self.assign(tag, Rvalue::Discriminant(Place::new(option)));
        self.terminate(Terminator::SwitchInt(
            Operand::Move(Place::new(tag)),
            vec![(1, some_block)],
            join,
        ));
        self.start(some_block);
        let payload = self.read(Place::new(option).downcast(1).field(0));
        // What the pattern leaves of an item drops each round, after the
        // bindings.
        let depth = self.scopes.len();
        self.enter_temps();
        let slot = self.temp(item_ty);
        self.assign(Place::new(slot), Rvalue::Use(payload));
        self.enter_scope();
        let item = if by_value {
            Place::new(slot).deref()
        } else {
            Place::new(slot)
        };
        self.bind_pattern(pat, &item);
        let value = self.temp(self.tcx().unit());
        self.loops.push(LoopTarget {
            label,
            break_to: join,
            continue_to: head,
            value,
            depth,
        });
        let _ = self.block_value(body);
        self.exit_scope();
        self.exit_scope();
        self.goto(head);
        self.loops.pop();
        self.start(join);
        let value = self.unit();
        self.assign(dest, Rvalue::Use(value));
    }

    /// A shared slice view of `ty`: `&[T]` as it is, `&[T; N]` unsized,
    /// `&Vec<T>` through `as_slice`.
    pub(super) fn slice_view(&self, ty: Ty) -> Option<(Ty, Option<(DefId, Substs)>)> {
        let tcx = self.tcx();
        let TyKind::Ref(_, Mutability::Not, inner) = tcx.kind(ty) else {
            return None;
        };
        let slice = |elem| {
            let slice = tcx.intern(TyKind::Slice(elem));
            tcx.intern(TyKind::Ref(Region::Erased, Mutability::Not, slice))
        };
        match tcx.kind(inner) {
            TyKind::Slice(_) => Some((ty, None)),
            TyKind::Array(elem, _) => Some((slice(elem), None)),
            TyKind::Adt(adt, substs) if Some(adt) == self.std_item(&["std", "vec"], "Vec") => {
                let elem = substs.ty(0)?;
                Some((slice(elem), Some(self.find_method(inner, "as_slice")?)))
            }
            _ => None,
        }
    }

    /// `operand`, of type `ty`, as the `&[T]` [`Self::slice_for`] walks.
    pub(super) fn walk_of(
        &mut self,
        operand: Operand,
        ty: Ty,
        view: (Ty, Option<(DefId, Substs)>),
    ) -> Local {
        let (slice_ty, via) = view;
        let slice = self.temp(slice_ty);
        if let Some((def, substs)) = via {
            let func = self.fn_item(def, &substs);
            self.call(func, vec![operand], Place::new(slice));
        } else if self.same_ty(ty, slice_ty) {
            self.assign(slice, Rvalue::Use(operand));
        } else {
            self.assign(slice, Rvalue::Cast(CastKind::Unsize, operand, slice_ty));
        }
        slice
    }

    /// What a `for` over a shared slice, array or `Vec`, or over
    /// `.iter()`/`.iter().enumerate()` of one, walks, and whether it counts.
    pub(super) fn slice_source(&mut self, iter: &HirExpr) -> Option<(Local, bool)> {
        let std_adt = |this: &Self, ty: Ty, module: &str, name: &str| {
            this.adt_of(ty).map(|(adt, _)| adt) == this.std_item(&["std", module], name)
                && this.std_item(&["std", module], name).is_some()
        };
        let mut expr = iter;
        let mut counted = false;
        if let ExprKind::MethodCall(receiver, name, _, args) = &expr.kind {
            if name.name.as_str() == "enumerate" && args.is_empty() {
                let resolution = self.method_resolution(expr)?;
                let out = self.fn_output(resolution.def, &resolution.substs)?;
                if !std_adt(self, out, "iter_ext", "Enumerate") {
                    return None;
                }
                expr = receiver;
                counted = true;
            }
        }
        if let ExprKind::MethodCall(receiver, name, _, args) = &expr.kind {
            if name.name.as_str() != "iter" || !args.is_empty() {
                return None;
            }
            let resolution = self.method_resolution(expr)?;
            let out = self.fn_output(resolution.def, &resolution.substs)?;
            if !std_adt(self, out, "slice", "Iter") {
                return None;
            }
            let first = *self.ctxt.fn_sig(resolution.def)?.inputs.first()?;
            let ty = resolution.substs.subst(self.tcx(), first);
            let view = self.slice_view(ty)?;
            self.span = expr.span;
            let operand = self.receiver(receiver, &resolution);
            return Some((self.walk_of(operand, ty, view), counted));
        }
        if counted {
            return None;
        }
        let ty = self.ty_of(expr);
        let view = self.slice_view(ty)?;
        let operand = self.expr(expr);
        Some((self.walk_of(operand, ty, view), false))
    }

    /// A `for` over a slice (see [`Self::slice_source`]) as a counted loop
    /// over its indices: no `Iter`, no `next`, no `Option`, no bounds check.
    pub(super) fn slice_for(
        &mut self,
        label: Option<Symbol>,
        pat: &HirPat,
        iter: &HirExpr,
        body: &HirBlock,
        dest: &Place,
    ) -> bool {
        let Some((slice, counted)) = self.slice_source(iter) else {
            return false;
        };
        let tcx = self.tcx();
        let usize_ty = tcx.uint(UintTy::Usize);
        let slice_ty = Place::new(slice).deref().ty(&self.body, self.ctxt);
        let elem = match tcx.kind(slice_ty) {
            TyKind::Slice(elem) => elem,
            _ => self.error(),
        };
        let element_ref = tcx.intern(TyKind::Ref(Region::Erased, Mutability::Not, elem));
        let item_ty = if counted {
            tcx.intern(TyKind::Tuple(vec![usize_ty, element_ref]))
        } else {
            element_ref
        };
        let limit = self.temp(usize_ty);
        self.assign(limit, Rvalue::Len(Place::new(slice).deref()));
        let counter = self.temp(usize_ty);
        self.assign(
            counter,
            Rvalue::Use(Operand::Const(Const::int(usize_ty, 0))),
        );
        let head = self.new_block();
        let body_block = self.new_block();
        let step = self.new_block();
        let join = self.new_block();
        self.goto(head);
        self.start(head);
        let more = self.temp(self.tcx().bool());
        self.assign(
            more,
            Rvalue::BinOp(
                BinOp::Lt,
                Operand::Copy(Place::new(counter)),
                Operand::Copy(Place::new(limit)),
            ),
        );
        self.terminate(Terminator::SwitchInt(
            Operand::Move(Place::new(more)),
            vec![(1, body_block)],
            join,
        ));
        self.start(body_block);
        // Below the length, so in bounds.
        let at = self.temp(usize_ty);
        self.assign(at, Rvalue::Use(Operand::Copy(Place::new(counter))));
        let element = self.temp(element_ref);
        // Through `slice` each round, which keeps its loan live; a loan
        // of the item is the iterator's.
        let place = Place::new(slice).deref().index(at);
        self.span = iter.span;
        self.assign(element, Rvalue::Ref(Mutability::Not, place));
        let slot = if counted {
            let slot = self.temp(item_ty);
            self.assign(
                slot,
                Rvalue::Aggregate(
                    AggKind::Tuple,
                    vec![
                        Operand::Copy(Place::new(at)),
                        Operand::Move(Place::new(element)),
                    ],
                ),
            );
            slot
        } else {
            element
        };
        let depth = self.scopes.len();
        self.enter_scope();
        self.bind_pattern(pat, &Place::new(slot));
        let value = self.temp(self.tcx().unit());
        self.loops.push(LoopTarget {
            label,
            break_to: join,
            continue_to: step,
            value,
            depth,
        });
        let _ = self.block_value(body);
        self.exit_scope();
        self.goto(step);
        self.loops.pop();
        self.start(step);
        self.assign(
            counter,
            Rvalue::BinOp(
                BinOp::Add,
                Operand::Copy(Place::new(counter)),
                Operand::Const(Const::int(usize_ty, 1)),
            ),
        );
        self.goto(head);
        self.start(join);
        let value = self.unit();
        self.assign(dest.clone(), Rvalue::Use(value));
        true
    }

    /// `for i in start..end` over integers, as the counted loop it is: no
    /// `Range`, no `next`, no `Option`. A backend that does not inline pays
    /// for those on every round.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn counted_for(
        &mut self,
        label: Option<Symbol>,
        pat: &HirPat,
        start: &HirExpr,
        end: &HirExpr,
        ty: Ty,
        body: &HirBlock,
        dest: Place,
    ) {
        let counter = self.temp(ty);
        let first = self.expr(start);
        self.assign(counter, Rvalue::Use(first));
        let limit = self.temp(ty);
        let last = self.expr(end);
        self.assign(limit, Rvalue::Use(last));
        let head = self.new_block();
        let body_block = self.new_block();
        let step = self.new_block();
        let join = self.new_block();
        self.goto(head);
        self.start(head);
        let more = self.temp(self.tcx().bool());
        self.assign(
            more,
            Rvalue::BinOp(
                BinOp::Lt,
                Operand::Copy(Place::new(counter)),
                Operand::Copy(Place::new(limit)),
            ),
        );
        self.terminate(Terminator::SwitchInt(
            Operand::Move(Place::new(more)),
            vec![(1, body_block)],
            join,
        ));
        self.start(body_block);
        let slot = self.temp(ty);
        self.assign(slot, Rvalue::Use(Operand::Copy(Place::new(counter))));
        let depth = self.scopes.len();
        self.enter_scope();
        self.bind_pattern(pat, &Place::new(slot));
        let value = self.temp(self.tcx().unit());
        self.loops.push(LoopTarget {
            label,
            break_to: join,
            continue_to: step,
            value,
            depth,
        });
        let _ = self.block_value(body);
        self.exit_scope();
        self.goto(step);
        self.loops.pop();
        self.start(step);
        // Below the limit, so one more cannot overflow.
        self.assign(
            counter,
            Rvalue::BinOp(
                BinOp::Add,
                Operand::Copy(Place::new(counter)),
                Operand::Const(Const::int(ty, 1)),
            ),
        );
        self.goto(head);
        self.start(join);
        let value = self.unit();
        self.assign(dest, Rvalue::Use(value));
    }

    /// `trait_name::name` at `Self = ty`, for a `ty` only mono knows: a type
    /// parameter, an opaque type or an associated type.
    pub(super) fn deferred_method(
        &self,
        ty: Ty,
        trait_name: &str,
        name: &str,
    ) -> Option<(DefId, Substs, DefId)> {
        if !matches!(
            self.tcx().kind_ref(ty),
            TyKind::Param(..) | TyKind::Opaque(..) | TyKind::Projection { .. }
        ) {
            return None;
        }
        let pkg = self.ctxt.pkg();
        self.ctxt.read_method(ty, Symbol::intern(name));
        let trait_ = self.ctxt.first_named(trait_name, DefKind::Trait)?;
        let method = pkg.children(trait_).iter().copied().find(|&child| {
            let data = pkg.def(child);
            data.kind == DefKind::AssocFn && data.name.as_str() == name
        })?;
        Some((method, Substs::new(vec![GenericArg::Ty(ty)]), trait_))
    }

    /// The method called `name` on `ty`, by scanning the impl blocks whose
    /// self type names `ty`'s definition.
    pub(super) fn find_method(&self, ty: Ty, name: &str) -> Option<(DefId, Substs)> {
        let pkg = self.ctxt.pkg();
        let wanted = Symbol::intern(name);
        self.ctxt.read_method(ty, wanted);
        let mut impls: Vec<DefId> = match self.adt_of(ty) {
            Some((adt, _)) => self.ctxt.inherent_impls_of(adt).to_vec(),
            None => Vec::new(),
        };
        impls.extend_from_slice(self.ctxt.impls_with_method(wanted));
        // An inherent method wins over a trait's, as in method calls.
        impls.sort_by_key(|&id| self.ctxt.impl_trait_ref(id).is_some());
        for impl_id in impls {
            // Each name looked up so is of a trait of std.
            let of = self.ctxt.impl_trait_ref(impl_id).map(|of| of.trait_);
            if of.is_some_and(|of| !shiba_typeck::in_std(self.ctxt, of)) {
                continue;
            }
            // `impl<T> Iterator for Range<T>` and `impl Iterator for
            // Range<i32>` both exist: only the impl whose self type matches
            // this receiver can supply the method.
            let self_ty = match self.ctxt.impl_trait_ref(impl_id) {
                Some(reference) => reference.self_ty,
                None => match self.ctxt.type_of(impl_id) {
                    Some(ty) => ty,
                    None => continue,
                },
            };
            let mut bindings = vec![None; self.ctxt.generics_of(impl_id).params.len()];
            if !self.match_self(self_ty, ty, &mut bindings) {
                continue;
            }
            let Some(method) = pkg.children(impl_id).iter().copied().find(|&child| {
                let data = pkg.def(child);
                data.kind == DefKind::AssocFn && data.name == wanted
            }) else {
                continue;
            };
            // A blanket impl (`impl<I: Tr> .. for I`) needs `ty: Tr`.
            if matches!(self.tcx().kind_ref(self_ty), TyKind::Param(..))
                && !self.blanket_bounds_hold(impl_id, ty)
            {
                continue;
            }
            // Parameters the header leaves open come from the where-clauses.
            let substs = self.with_solver(|solver, env| solver.impl_substs(impl_id, bindings, env));
            let args = substs.tys().map(GenericArg::Ty).collect();
            return Some((method, Substs::new(args)));
        }
        None
    }

    /// Whether every bound the blanket impl puts on its self parameter holds at `ty`.
    pub(super) fn blanket_bounds_hold(&self, impl_id: DefId, ty: Ty) -> bool {
        let Some(own) = self.ctxt.impl_trait_ref(impl_id) else {
            return true;
        };
        let mut bounds = (self.ctxt.predicates_of(impl_id).iter())
            .filter(|bound| bound.self_ty == own.self_ty && bound.substs.tys().next().is_none());
        self.with_solver(|solver, env| {
            bounds.all(|bound| {
                let obligation = TraitRef {
                    trait_: bound.trait_,
                    self_ty: ty,
                    substs: Substs::empty(),
                };
                solver.select(&obligation, env).is_ok()
            })
        })
    }

    /// `ask` a solver that knows what typeck's did of this body: its
    /// closures' signatures, and `T` of `I: Iterator<Item = T>`.
    pub(super) fn with_solver<R>(&self, ask: impl FnOnce(&Solver<'_, '_>, &[TraitRef]) -> R) -> R {
        let infcx = InferCtxt::new(self.tcx());
        let env = param_env(self.ctxt, self.hir_owner);
        let bindings = body_bindings(self.ctxt, self.hir_owner);
        let solver = Solver::new(self.ctxt, &infcx, &self.results.closure_kinds)
            .with_sigs(&self.results.closure_sigs)
            .with_bindings(&bindings)
            .with_owner(self.hir_owner);
        ask(&solver, &env)
    }

    /// Whether the impl's self type `pattern` names `actual`, binding the
    /// impl's parameters as it goes.
    pub(super) fn match_self(&self, pattern: Ty, actual: Ty, bindings: &mut [Option<Ty>]) -> bool {
        let tcx = self.tcx();
        if let TyKind::Param(index, _) = tcx.kind(pattern) {
            return match bindings.get_mut(index as usize) {
                Some(slot) => {
                    if let Some(bound) = *slot {
                        bound == actual
                    } else {
                        *slot = Some(actual);
                        true
                    }
                }
                None => false,
            };
        }
        match (tcx.kind(pattern), tcx.kind(actual)) {
            (TyKind::Adt(left, left_args), TyKind::Adt(right, right_args)) => {
                left == right
                    && left_args.tys().count() == right_args.tys().count()
                    && left_args
                        .tys()
                        .zip(right_args.tys())
                        .all(|(left, right)| self.match_self(left, right, bindings))
            }
            (TyKind::Ref(_, left_mut, left), TyKind::Ref(_, right_mut, right)) => {
                left_mut == right_mut && self.match_self(left, right, bindings)
            }
            (TyKind::Slice(left), TyKind::Slice(right)) => self.match_self(left, right, bindings),
            (TyKind::Array(left, left_len), TyKind::Array(right, right_len)) => {
                self.match_self(left_len, right_len, bindings)
                    && self.match_self(left, right, bindings)
            }
            (TyKind::Tuple(left), TyKind::Tuple(right)) => {
                left.len() == right.len()
                    && left
                        .into_iter()
                        .zip(right)
                        .all(|(left, right)| self.match_self(left, right, bindings))
            }
            _ => pattern == actual,
        }
    }

    pub(super) fn return_into(&mut self, value: Option<&HirExpr>) {
        let span = self.span;
        let value = match value {
            Some(value) => {
                let operand = self.expr(value);
                self.span = value.span;
                operand
            }
            None => self.unit(),
        };
        let ret = self.body.local(Local::RETURN).ty;
        if !matches!(self.tcx().kind_ref(ret), TyKind::Never) {
            self.assign(Place::new(Local::RETURN), Rvalue::Use(value));
        }
        self.span = span;
        // Every open scope ends here, as at the end of the body.
        self.unwind(0);
        self.terminate(Terminator::Return);
    }

    pub(super) fn break_into(&mut self, label: Option<Symbol>, value: Option<&HirExpr>) {
        let Some(target) = self.loop_target(label) else {
            self.terminate(Terminator::Unreachable);
            return;
        };
        let value = match value {
            Some(value) => self.expr(value),
            None => self.unit(),
        };
        self.assign(Place::new(target.value), Rvalue::Use(value));
        self.unwind(target.depth);
        self.goto(target.break_to);
    }

    pub(super) fn continue_into(&mut self, label: Option<Symbol>) {
        let Some(target) = self.loop_target(label) else {
            self.terminate(Terminator::Unreachable);
            return;
        };
        self.unwind(target.depth);
        self.goto(target.continue_to);
    }

    pub(super) fn loop_target(&self, label: Option<Symbol>) -> Option<LoopTarget> {
        match label {
            Some(name) => self
                .loops
                .iter()
                .rev()
                .find(|target| target.label == Some(name))
                .copied(),
            None => self.loops.last().copied(),
        }
    }
}
