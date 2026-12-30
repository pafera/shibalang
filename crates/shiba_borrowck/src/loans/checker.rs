//! Checking each point of a body against its live loans.

use super::{
    active_blocks, aggregate_fields, behind_elided, box_pointer, codes, erase_regions,
    holds_opaque, lifetime_span, may_borrow, names_region, names_static, needs_static,
    operand_loans, outlived, overlaps, path_loans, referent_loans, repoints, shallow_overlaps,
    static_dyn, static_only, tied_inputs, transfer, AggKind, BitSet, ConstKind, DefId, DefKind,
    Diagnostic, Fix, FxHashMap, GenericArg, Loan, LoanChecker, Local, Location, Mutability,
    Operand, Place, Proj, Region, Rvalue, State, Stmt, Substs, Terminator, TraitRef, Ty, TyKind,
};

impl LoanChecker<'_, '_> {
    /// A trait method's caller ties the result to the arguments the
    /// trait's signature names; the impl's may not tie it to another.
    pub(super) fn impl_signature(&mut self) {
        let ctxt = self.ctxt;
        let tcx = ctxt.tcx();
        let pkg = ctxt.pkg();
        let Some(def) = self.owner else {
            return;
        };
        let Some(trait_ref) = pkg
            .def(def)
            .parent
            .and_then(|parent| ctxt.impl_trait_ref(parent))
        else {
            return;
        };
        let Some(shiba_hir::ItemKind::Trait(declared)) = pkg.item(trait_ref.trait_) else {
            return;
        };
        let name = pkg.def(def).name;
        let Some(&method) = declared
            .items
            .iter()
            .find(|&&item| pkg.def(item).name == name)
        else {
            return;
        };
        let (Some(own), Some(trait_sig)) = (ctxt.fn_sig(def), ctxt.fn_sig(method)) else {
            return;
        };
        // An impl method declares no lifetime bound its trait method
        // lacks: callers through the trait would not honour it. An impl's own
        // bounds count as extra too (conservative).
        let own_base = ctxt.lifetimes_above(pkg.scope_parent(def));
        let trait_base = ctxt.lifetimes_above(pkg.scope_parent(method));
        let theirs = ctxt.declared_outlives(method);
        let to_trait = |index: u32| index.checked_sub(own_base).map(|i| i + trait_base);
        let stricter = ctxt
            .declared_outlives(def)
            .into_iter()
            .any(|(long, short)| match (to_trait(long), to_trait(short)) {
                (Some(long), Some(short)) => long != short && !theirs.contains(&(long, short)),
                _ => true,
            });
        if stricter {
            let mut diag = Diagnostic::error(
                codes::E0805,
                pkg.def(def).span,
                "`impl` method has stricter lifetime bounds than the `trait` method",
            );
            if let Some(sig) = pkg.fn_sig(method) {
                diag = diag.with_span(sig.output.span, "the trait method declares no such bound");
            }
            self.sink.emit(diag);
            return;
        }
        if own.inputs.len() != trait_sig.inputs.len() {
            return;
        }
        // What the impl chooses is compared with the types.
        if shiba_typeck::chosen_result(ctxt, method) {
            return;
        }
        let allowed = tied_inputs(
            tcx,
            &trait_sig.inputs,
            trait_sig.output,
            &ctxt.declared_outlives(method),
        );
        let Some(&extra) = tied_inputs(tcx, &own.inputs, own.output, &ctxt.declared_outlives(def))
            .iter()
            .find(|index| !allowed.contains(index))
        else {
            return;
        };
        let message = format!(
            "`impl` method signature doesn't match `trait` method signature: its result may borrow {}, which the trait's does not",
            self.name(Local(extra as u32 + 1))
        );
        let mut diag = Diagnostic::error(codes::E0805, pkg.def(def).span, message);
        if let Some(sig) = pkg.fn_sig(def) {
            diag = diag.with_span(sig.output.span, "found this result type");
        }
        if let Some(sig) = pkg.fn_sig(method) {
            diag = diag.with_span(sig.output.span, "expected the trait's lifetimes");
        }
        self.sink.emit(diag);
    }

    pub(super) fn run(&mut self) {
        self.impl_signature();
        for block in self.body.reverse_postorder() {
            let points = self.body.block(block).stmts.len();
            for stmt in 0..=points {
                self.check_point(Location { block, stmt });
            }
        }
        self.left_by_panic();
        // Last, for a borrow with another fault: one that must outlive a lifetime
        // counts as held by each value whose type names that lifetime.
        if !self.unwinding.is_empty() {
            for block in self.body.reverse_postorder() {
                for stmt in 0..=self.body.block(block).stmts.len() {
                    self.unwound(Location { block, stmt });
                }
            }
        }
    }

    pub(super) fn check_point(&mut self, loc: Location) {
        if !self.loans.unrelated.is_empty() {
            self.stored(loc);
        }
        if self.loans.universal.as_ref().is_some_and(|universal| {
            !universal.sinks.is_empty()
                || !self.loans.statics.is_empty()
                || universal
                    .env
                    .iter()
                    .any(|(_, _, behind)| !behind.is_empty())
        }) {
            self.stored_region(loc);
        }
        let block = self.body.block(loc.block);
        let Some(stmt) = block.stmts.get(loc.stmt) else {
            match &block.term {
                Terminator::SwitchInt(operand, _, _) => self.operand(operand, loc),
                Terminator::Assert { cond, .. } => self.operand(cond, loc),
                Terminator::Call {
                    func, args, dest, ..
                } => {
                    if self.loans.activations.contains(&loc) {
                        self.activate(loc);
                    }
                    self.static_args(func, args, loc);
                    self.operand(func, loc);
                    for arg in args {
                        self.operand(arg, loc);
                    }
                    self.write(dest, loc);
                    if dest.local == Local::RETURN {
                        self.returned(loc);
                    }
                }
                Terminator::Drop { place, .. } => self.write(place, loc),
                Terminator::Return => self.escaped(loc),
                Terminator::Goto(_) | Terminator::Unreachable => {}
            }
            return;
        };
        match stmt {
            Stmt::Assign(dest, rvalue) => {
                if !dest.proj.is_empty() {
                    self.static_store(dest, rvalue, loc);
                } else if self.body.annotated.contains(&dest.local) {
                    self.static_let(dest, rvalue, loc);
                }
                if let Rvalue::Cast(_, operand, target) = rvalue {
                    self.static_cast(operand, *target, loc);
                }
                match rvalue {
                    Rvalue::Ref(mutability, place) => {
                        self.borrow(place, *mutability == Mutability::Mut, loc);
                    }
                    Rvalue::Use(operand)
                    | Rvalue::Repeat(operand, _)
                    | Rvalue::Cast(_, operand, _)
                    | Rvalue::UnOp(_, operand) => {
                        self.operand(operand, loc);
                    }
                    Rvalue::Aggregate(kind, operands) => {
                        if let AggKind::Adt(def, variant, substs) = kind {
                            if self.loans.plain.contains(dest) {
                                // A type declaring a lifetime holds
                                // the signature's regions (typeck left its
                                // arguments out).
                                let declared = !self.ctxt.generics_of(*def).lifetimes.is_empty();
                                // A raw pointer holds no borrow, whatever it was made of.
                                let adt = self.ctxt.adt_def(*def);
                                let fields =
                                    adt.and_then(|adt| adt.variants.get(*variant as usize));
                                let raw = |at: usize| {
                                    let field = fields.and_then(|variant| variant.fields.get(at));
                                    field.is_some_and(|field| {
                                        let tcx = self.ctxt.tcx();
                                        let ty = substs.subst(tcx, field.ty);
                                        matches!(tcx.kind_ref(ty), TyKind::Ptr(..))
                                    })
                                };
                                let held: Vec<&Operand> = (operands.iter().enumerate())
                                    .filter(|&(at, _)| !raw(at))
                                    .map(|(_, operand)| operand)
                                    .collect();
                                self.unheld(dest, &held, loc, declared);
                            } else {
                                self.static_fields(dest, *def, *variant, operands, loc);
                            }
                        }
                        for operand in operands {
                            self.operand(operand, loc);
                        }
                    }
                    Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
                        self.operand(left, loc);
                        self.operand(right, loc);
                    }
                    Rvalue::AddrOf(_, place) | Rvalue::Len(place) | Rvalue::Discriminant(place) => {
                        self.read(place, loc);
                    }
                }
                if dest.local == Local::RETURN {
                    self.returned(loc);
                }
                self.write(dest, loc);
            }
            Stmt::StorageDead(local) => self.storage_dead(*local, loc),
            // Liveness keeps the place's loans live through a mention;
            // nothing is read, so a mention conflicts with no borrow (p5) and
            // is no read of a moved value (p4).
            Stmt::Mention(_) | Stmt::FakeRead(_) | Stmt::StorageLive(_) | Stmt::Nop => {}
            Stmt::Ascribe(local, place) => {
                let dest = Place::new(*local);
                self.static_let(&dest, &Rvalue::Use(Operand::Copy(place.clone())), loc);
            }
        }
    }

    /// A struct or enum whose type cannot hold a borrow (no lifetime or type
    /// parameter) built from a value that borrows: its `&'static` or
    /// `Box<dyn Fn…>` field would outlive the borrow unseen.
    pub(super) fn unheld(
        &mut self,
        dest: &Place,
        operands: &[&Operand],
        loc: Location,
        declared: bool,
    ) {
        let state = &self.before[loc.block.index()][loc.stmt];
        for operand in operands {
            let held = operand_loans(self.paths, self.loans, state, operand);
            let universal = self.loans.universal.as_ref();
            let Some(index) = held.iter().find(|&index| {
                !(self.reported.contains(&index)
                    || !self.not_static(index)
                    || declared && universal.is_some_and(|u| u.seed_of(index).is_some()))
            }) else {
                continue;
            };
            self.reported.push(index);
            let loan = self.loans.get(index);
            let message = format!(
                "`{}` has no lifetime parameter, so it cannot hold this borrow of {}",
                dest.ty(self.body, self.ctxt).display(self.ctxt.tcx()),
                self.name(loan.place.local)
            );
            let diag = Diagnostic::error(codes::E0810, loc.span(self.body), message)
                .with_span(loan.origin.span(self.body), "borrowed here");
            self.sink.emit(diag);
            return;
        }
    }

    /// Whether loan `index` may end: not of a static, nor a
    /// signature's `'static` region.
    pub(super) fn shorter_than_static(&self, index: u32) -> bool {
        if self
            .loans
            .statics
            .contains(&self.loans.get(index).place.local)
        {
            return false;
        }
        // What an argument typed `&'static T` borrows is `'static`.
        let tcx = self.ctxt.tcx();
        if self
            .loans
            .unrelated
            .iter()
            .any(|&(_, from, loan)| loan == index && static_only(tcx, self.body.local(from).ty))
        {
            return false;
        }
        let universal = self.loans.universal.as_ref();
        !universal
            .and_then(|universal| universal.seed_of(index))
            .is_some_and(|seed| seed.region == crate::universal::Key::Static)
    }

    /// An assignment into a field (or through a pointer) of a
    /// `&'static` type cannot store a shorter borrow.
    pub(super) fn static_store(&mut self, dest: &Place, rvalue: &Rvalue, loc: Location) {
        let tcx = self.ctxt.tcx();
        let ty = dest.ty(self.body, self.ctxt);
        if !static_only(tcx, ty) || !may_borrow(tcx, ty) {
            return;
        }
        let held = match rvalue {
            Rvalue::Use(operand) | Rvalue::Cast(_, operand, _) => {
                let state = &self.before[loc.block.index()][loc.stmt];
                operand_loans(self.paths, self.loans, state, operand)
            }
            Rvalue::Ref(..) => {
                let mut out = BitSet::new(self.loans.len());
                if let Some(&index) = self.loans.origins.get(&loc) {
                    out.insert(index);
                }
                out
            }
            _ => return,
        };
        let Some(index) = held
            .iter()
            .find(|&index| !self.reported.contains(&index) && self.shorter_than_static(index))
        else {
            return;
        };
        self.reported.push(index);
        let loan = self.loans.get(index);
        let message = format!(
            "this place is `{}`, so it cannot hold this borrow of {}",
            ty.display(tcx),
            self.name(loan.place.local)
        );
        let diag = Diagnostic::error(codes::E0810, loc.span(self.body), message)
            .with_span(loan.origin.span(self.body), "borrowed here");
        self.sink.emit(diag);
    }

    /// A `&'static` field of a type that may hold borrows cannot hold
    /// a shorter one, so what is read back out of it borrows nothing.
    pub(super) fn static_fields(
        &mut self,
        dest: &Place,
        def: DefId,
        variant: u32,
        operands: &[Operand],
        loc: Location,
    ) {
        let tcx = self.ctxt.tcx();
        let Some(fields) = self
            .ctxt
            .adt_def(def)
            .and_then(|adt| adt.variants.get(variant as usize))
            .map(|variant| variant.fields.clone())
        else {
            return;
        };
        let state = &self.before[loc.block.index()][loc.stmt];
        for (field, operand) in fields.iter().zip(operands) {
            // `source` of a `&&'static str` is a borrow of what the inner one refers to.
            if !static_only(tcx, field.ty)
                || !may_borrow(tcx, field.ty)
                || self.reborrows_static(operand)
                || self.reads_static_field(operand)
            {
                continue;
            }
            let held = operand_loans(self.paths, self.loans, state, operand);
            let Some(index) = held
                .iter()
                .find(|&index| !self.reported.contains(&index) && self.shorter_than_static(index))
            else {
                continue;
            };
            self.reported.push(index);
            let loan = self.loans.get(index);
            let message = format!(
                "`{}.{}` is `{}`, so it cannot hold this borrow of {}",
                dest.ty(self.body, self.ctxt).display(tcx),
                field.name,
                field.ty.display(tcx),
                self.name(loan.place.local)
            );
            let diag = Diagnostic::error(codes::E0810, loc.span(self.body), message)
                .with_span(loan.origin.span(self.body), "borrowed here");
            self.sink.emit(diag);
            return;
        }
    }

    /// A loan that cannot last for `'static`: not of a static, a
    /// `'static` argument, a promoted constant, nor a reborrow through a
    /// raw pointer, a `&'static` or a `&T` (whose own loans say).
    pub(super) fn not_static(&self, index: u32) -> bool {
        if !self.shorter_than_static(index) {
            return false;
        }
        // A signature region's seed.
        if self.stands_for_argument(index) {
            return true;
        }
        let place = &self.loans.get(index).place;
        match self.pointer_ty(place) {
            Some(ty) => !matches!(
                self.ctxt.tcx().kind_ref(ty),
                TyKind::Ptr(..)
                    | TyKind::Ref(Region::Static, _, _)
                    | TyKind::Ref(_, Mutability::Not, _)
            ),
            None => !self.promoted(place.local),
        }
    }

    /// The type of the reference or raw pointer `place` last dereferences. A
    /// `Box` is part of the place that holds it.
    pub(super) fn pointer_ty(&self, place: &Place) -> Option<Ty> {
        super::pointers(self.body, self.ctxt, place)
            .next()
            .map(|pointer| pointer.ty(self.body, self.ctxt))
    }

    /// Whether `operand` is read out of a field that is declared `'static`, which was
    /// checked when it was filled: `M { on: true, ..M::new(target) }`.
    pub(super) fn reads_static_field(&self, operand: &Operand) -> bool {
        let (Operand::Move(place) | Operand::Copy(place)) = operand else {
            return false;
        };
        let tcx = self.ctxt.tcx();
        (0..place.proj.len()).any(|at| {
            let Proj::Field(index) = place.proj[at] else {
                return false;
            };
            // A field of a variant is behind a `Downcast`.
            let (variant, of) = match at.checked_sub(1).map(|last| &place.proj[last]) {
                Some(&Proj::Downcast(variant)) => (variant as usize, at - 1),
                _ => (0, at),
            };
            let base = Place {
                local: place.local,
                proj: place.proj[..of].to_vec(),
            };
            let TyKind::Adt(def, _) = tcx.kind(base.ty(self.body, self.ctxt)) else {
                return false;
            };
            self.ctxt
                .adt_def(def)
                .and_then(|adt| adt.variants.get(variant)?.fields.get(index as usize))
                .is_some_and(|field| static_only(tcx, field.ty))
        })
    }

    /// Whether `operand` is a temporary reborrowing through a
    /// `&'static` or a raw pointer (`&**z` for `z: &&'static T`): what it
    /// was read through does not bound it.
    pub(super) fn reborrows_static(&self, operand: &Operand) -> bool {
        let (Operand::Copy(place) | Operand::Move(place)) = operand else {
            return false;
        };
        let local = place.local;
        if !place.proj.is_empty()
            || self.body.local(local).name.is_some()
            || local.index() <= self.body.arg_count
        {
            return false;
        }
        let mut found = None;
        for block in &self.body.blocks {
            for stmt in &block.stmts {
                if let Stmt::Assign(dest, rvalue) = stmt {
                    if dest.local == local {
                        if found.is_some() || !dest.proj.is_empty() {
                            return false;
                        }
                        found = Some(rvalue);
                    }
                }
            }
            if let Terminator::Call { dest, .. } = &block.term {
                if dest.local == local {
                    return false;
                }
            }
        }
        match found {
            Some(Rvalue::Ref(_, place)) => self.through_static(place),
            Some(Rvalue::Use(operand) | Rvalue::Cast(_, operand, _)) => {
                self.reborrows_static(operand)
            }
            _ => false,
        }
    }

    /// Whether `operand` may hold a shorter borrow than its type
    /// says: a value whose type is not `'static`-only, or a temporary built
    /// (not returned by a call) from one. A call's result, a named local
    /// or a place read is trusted: its type was checked where it was made.
    pub(super) fn suspect(&self, operand: &Operand, depth: usize) -> bool {
        let (Operand::Copy(place) | Operand::Move(place)) = operand else {
            return false;
        };
        if !needs_static(self.ctxt.tcx(), place.ty(self.body, self.ctxt)) {
            return true;
        }
        let local = place.local;
        if self.loans.closure_results.contains(&local) {
            return true;
        }
        if depth == 0
            || !place.proj.is_empty()
            || self.body.local(local).name.is_some()
            || local.index() <= self.body.arg_count
        {
            return false;
        }
        self.body.blocks.iter().any(|block| {
            block.stmts.iter().any(|stmt| match stmt {
                Stmt::Assign(dest, rvalue) if dest.local == local => match rvalue {
                    Rvalue::Use(operand) | Rvalue::Cast(_, operand, _) => {
                        self.suspect(operand, depth - 1)
                    }
                    Rvalue::Aggregate(_, operands) => operands
                        .iter()
                        .any(|operand| self.suspect(operand, depth - 1)),
                    Rvalue::Ref(_, place) => !self.through_static(place),
                    _ => false,
                },
                _ => false,
            })
        })
    }

    /// Whether `place`'s last dereference is of a `&'static` or a raw
    /// pointer.
    pub(super) fn through_static(&self, place: &Place) -> bool {
        !self.loans.closure_results.contains(&place.local)
            && self.pointer_ty(place).is_some_and(|ty| {
                matches!(
                    self.ctxt.tcx().kind_ref(ty),
                    TyKind::Ptr(..) | TyKind::Ref(Region::Static, _, _)
                )
            })
    }

    /// A temporary only ever set to a constant (`&5`, `&(1, "a")`),
    /// which Rust promotes to `'static`.
    pub(super) fn promoted(&self, local: Local) -> bool {
        // Two levels per borrow (`&` -> place -> its local), and Rust's own
        // promotion nests as deep as the expression does.
        self.promoted_within(local, 16)
    }

    /// [`Self::promoted`], bounded: `&&()` nests one promoted temporary in the
    /// next, so the chain is walked a few links deep and no further.
    pub(super) fn promoted_within(&self, local: Local, depth: u32) -> bool {
        if depth == 0 {
            return false;
        }
        if self.body.local(local).name.is_some() || local.index() <= self.body.arg_count {
            return false;
        }
        // Rust does not promote a value with a destructor or interior
        // mutability, and `&S { v: 1 }` of such a struct is E0515 in rustc.
        let ty = self.body.local(local).ty;
        if crate::drops::needs_drop(self.ctxt, ty) || !shiba_typeck::frozen(self.ctxt, ty) {
            return false;
        }
        let constant = |operand: &Operand| match operand {
            // What a parameter decides has no value yet, so no read-only copy.
            Operand::Const(constant) => !matches!(
                constant.kind,
                ConstKind::Static(_)
                    | ConstKind::FnItem(..)
                    | ConstKind::VtableMethod(..)
                    | ConstKind::AssocConst(..)
                    | ConstKind::Param(_)
            ),
            // `&&()` — the outer borrow's operand is a read of the
            // inner promoted temporary, which is a constant too.
            Operand::Copy(place) | Operand::Move(place) => {
                place.proj.is_empty() && self.promoted_within(place.local, depth - 1)
            }
        };
        let mut set = false;
        for block in &self.body.blocks {
            for stmt in &block.stmts {
                let Stmt::Assign(dest, rvalue) = stmt else {
                    continue;
                };
                if dest.local != local {
                    continue;
                }
                let ok = dest.proj.is_empty()
                    && match rvalue {
                        Rvalue::Use(operand) => constant(operand),
                        Rvalue::Aggregate(_, operands) => operands.iter().all(constant),
                        // `&&()` — a borrow of the promoted inner
                        // temporary is itself a promoted constant.
                        Rvalue::Ref(_, place) => self.promoted_place(place, depth - 1),
                        _ => false,
                    };
                if !ok || set {
                    return false;
                }
                set = true;
            }
            if let Terminator::Call { dest, .. } = &block.term {
                if dest.local == local {
                    return false;
                }
            }
        }
        set
    }

    /// The place a promoted borrow reads — the temporary itself, a
    /// `&*p` of one (`&()` lowers to a borrow of a constant raw pointer), or a
    /// field of one (`&&S { v: 1 }.v`).
    pub(super) fn promoted_place(&self, place: &Place, depth: u32) -> bool {
        if depth == 0 {
            return false;
        }
        if !place
            .proj
            .iter()
            .all(|proj| matches!(proj, Proj::Deref | Proj::Field(_)))
        {
            return false;
        }
        self.promoted_within(place.local, depth)
    }

    /// `let a: &'static T = &local`: a written `'static` type keeps
    /// the borrow for `'static`.
    pub(super) fn static_let(&mut self, dest: &Place, rvalue: &Rvalue, loc: Location) {
        let tcx = self.ctxt.tcx();
        let ty = self.body.local(dest.local).ty;
        if !needs_static(tcx, ty) {
            return;
        }
        let state = &self.before[loc.block.index()][loc.stmt];
        let held = match rvalue {
            Rvalue::Use(operand) | Rvalue::Cast(_, operand, _) => {
                let direct = self.direct_loans(operand);
                let own = !self.reborrows_static(operand) && self.suspect(operand, 8);
                if direct.is_none() && !own {
                    return;
                }
                let mut held = direct.unwrap_or_else(|| BitSet::new(self.loans.len()));
                if own {
                    held.union(&operand_loans(self.paths, self.loans, state, operand));
                }
                held
            }
            Rvalue::Ref(_, place) if self.through_static(place) => return,
            Rvalue::Aggregate(_, operands) => {
                let mut out = BitSet::new(self.loans.len());
                for operand in operands.iter().filter(|operand| self.suspect(operand, 8)) {
                    out.union(&operand_loans(self.paths, self.loans, state, operand));
                }
                out
            }
            Rvalue::Ref(..) => {
                let mut out = BitSet::new(self.loans.len());
                if let Some(&index) = self.loans.origins.get(&loc) {
                    out.insert(index);
                }
                out
            }
            _ => return,
        };
        let Some(index) = held.iter().find(|&index| self.not_static(index)) else {
            return;
        };
        // `let _: &'static str = s` has no place to name, and rustc
        // blames the annotation rather than an unnamed temporary.
        if self.body.local(dest.local).name.is_none() {
            return self.annotation_error(index, loc);
        }
        let why = format!("{} is `{}`", self.name(dest.local), ty.display(tcx));
        self.static_error(index, loc, &why);
    }

    /// When `operand` is a temporary a call made, the loans of the
    /// arguments its result holds by its type (`Loans::direct`): a generic
    /// callee's signature does not bound them.
    pub(super) fn direct_loans(&self, operand: &Operand) -> Option<BitSet> {
        let (Operand::Copy(place) | Operand::Move(place)) = operand else {
            return None;
        };
        if !place.proj.is_empty() || self.body.local(place.local).name.is_some() {
            return None;
        }
        let block = self.body.reverse_postorder().into_iter().find(|&block| {
            matches!(&self.body.block(block).term,
                Terminator::Call { dest, .. } if dest.local == place.local && dest.proj.is_empty())
        })?;
        let loc = Location::terminator(self.body, block);
        let indices = self.loans.direct.get(&loc)?;
        let Terminator::Call { args, .. } = &self.body.block(block).term else {
            return None;
        };
        let state = &self.before[loc.block.index()][loc.stmt];
        let mut out = BitSet::new(self.loans.len());
        for &(index, whole) in indices {
            let Some(arg) = args.get(index) else {
                continue;
            };
            let carried = operand_loans(self.paths, self.loans, state, arg);
            if whole {
                out.union(&carried);
            } else {
                out.union(&referent_loans(self.paths, self.loans, state, &carried));
            }
        }
        Some(out)
    }

    /// rustc's wording for a written `let` type: "type annotation
    /// requires that `'1` must outlive `'static`".
    pub(super) fn annotation_error(&mut self, index: u32, loc: Location) {
        if self.reported.contains(&index) {
            return;
        }
        self.reported.push(index);
        let loan = self.loans.get(index);
        let seed = self
            .loans
            .universal
            .as_ref()
            .and_then(|universal| Some((universal, universal.seed_of(index)?)));
        let message = match seed {
            Some((universal, seed)) => format!(
                "lifetime may not live long enough: type annotation requires that `{}` of {} must outlive `'static`",
                universal.name(self.ctxt, seed.region),
                self.name(loan.place.local)
            ),
            None => format!(
                "lifetime may not live long enough: type annotation requires that {} outlives `'static`",
                self.name(loan.place.local)
            ),
        };
        let mut diag = Diagnostic::error(codes::E0805, loc.span(self.body), message);
        if loan.origin.span(self.body) != loc.span(self.body) {
            diag = diag.with_span(loan.origin.span(self.body), "borrowed here");
        }
        self.sink.emit(diag);
    }

    /// Loan `index` must last for `'static` because of `why`.
    pub(super) fn static_error(&mut self, index: u32, loc: Location, why: &str) {
        // The loan's end of scope is not reported again (`outlives`).
        if self.reported.contains(&index) {
            return;
        }
        self.reported.push(index);
        let loan = self.loans.get(index);
        let seed = self
            .loans
            .universal
            .as_ref()
            .and_then(|universal| Some((universal, universal.seed_of(index)?)));
        let message = match seed {
            Some((universal, seed)) => format!(
                "lifetime may not live long enough: {why}, so `{}` of {} must outlive `'static`",
                universal.name(self.ctxt, seed.region),
                self.name(loan.place.local)
            ),
            None => format!(
                "{} does not live long enough: {why}, so this borrow must last for `'static`",
                self.name(loan.place.local)
            ),
        };
        let mut diag = Diagnostic::error(codes::E0805, loc.span(self.body), message);
        if seed.is_none() && loan.origin.span(self.body) != loc.span(self.body) {
            diag = diag.with_span(loan.origin.span(self.body), "borrowed here");
        }
        self.sink.emit(diag);
    }

    /// An argument to a parameter typed `&'static T` (or holding only
    /// `'static` borrows) must not borrow anything shorter.
    pub(super) fn static_args(&mut self, func: &Operand, args: &[Operand], loc: Location) {
        if !self.static_params(func, args, loc) && !self.static_bounds(func, args, loc) {
            self.bound_args(func, args, loc);
        }
    }

    /// [`Self::static_args`] by the callee's own signature; whether it
    /// reported.
    pub(super) fn static_params(
        &mut self,
        func: &Operand,
        args: &[Operand],
        loc: Location,
    ) -> bool {
        let tcx = self.ctxt.tcx();
        // A call through a `fn` pointer or a closure carries its
        // signature in the callee's own type, so a `&'static` parameter is
        // enforced there too. Before, only a direct `FnItem` call was.
        let (name, inputs) = match func {
            Operand::Const(constant) => {
                let ConstKind::FnItem(def, _) = constant.kind else {
                    return false;
                };
                let Some(sig) = self.ctxt.fn_sig(def) else {
                    return false;
                };
                (Some(def), sig.inputs.clone())
            }
            Operand::Copy(place) | Operand::Move(place) => {
                match tcx.kind(place.ty(self.body, self.ctxt)) {
                    TyKind::FnPtr(inputs, _) => (None, inputs.clone()),
                    TyKind::Closure(def, _) => match self.ctxt.closure_info(def) {
                        Some((_, params, _)) => (None, params),
                        None => return false,
                    },
                    _ => return false,
                }
            }
        };
        let state = &self.before[loc.block.index()][loc.stmt];
        for (param, arg) in inputs.iter().zip(args) {
            if !needs_static(tcx, *param) || self.reborrows_static(arg) || !self.suspect(arg, 8) {
                continue;
            }
            let held = operand_loans(self.paths, self.loans, state, arg);
            let Some(index) = held.iter().find(|&index| self.not_static(index)) else {
                continue;
            };
            let why = match name {
                Some(def) => format!(
                    "`{}` takes `{}`",
                    tcx.def_name(def).as_str(),
                    param.display(tcx)
                ),
                None => format!("this call takes `{}`", param.display(tcx)),
            };
            self.static_error(index, loc, &why);
            return true;
        }
        false
    }

    /// An argument whose `'static` inference chose, where the callee
    /// bounds its type by `Static`; whether it reported.
    pub(super) fn static_bounds(
        &mut self,
        func: &Operand,
        args: &[Operand],
        loc: Location,
    ) -> bool {
        let tcx = self.ctxt.tcx();
        let short = |arg: &Operand| self.loans.inferred(arg);
        if !args.iter().any(short) {
            return false;
        }
        let Operand::Const(constant) = func else {
            return false;
        };
        let ConstKind::FnItem(def, _) = constant.kind else {
            return false;
        };
        let Some(sig) = self.ctxt.fn_sig(def) else {
            return false;
        };
        let bounds = shiba_typeck::param_env(self.ctxt, def);
        let state = &self.before[loc.block.index()][loc.stmt];
        for (&input, arg) in sig.inputs.iter().zip(args) {
            if !short(arg) {
                continue;
            }
            let mut parts = vec![input];
            let mut at = 0;
            while at < parts.len() {
                parts.extend(parts[at].walk(tcx));
                at += 1;
            }
            let Some(bound) = bounds.iter().find(|bound| {
                self.ctxt.lang_name(bound.trait_) == Some("Static")
                    && matches!(tcx.kind_ref(bound.self_ty), TyKind::Param(..))
                    && parts.contains(&bound.self_ty)
            }) else {
                continue;
            };
            // The bound is about the type: the `&` of a `&self` may be short.
            let mut held = operand_loans(self.paths, self.loans, state, arg);
            for _ in 0..behind_elided(tcx, input).0 {
                held = referent_loans(self.paths, self.loans, state, &held);
            }
            let Some(index) = held.iter().find(|&index| self.not_static(index)) else {
                continue;
            };
            let why = format!(
                "`{}` bounds it by `{}: Static`",
                tcx.def_name(def).as_str(),
                bound.self_ty.display(tcx)
            );
            self.static_error(index, loc, &why);
            return true;
        }
        false
    }

    /// A value whose `'static` inference chose cannot become a
    /// `Box<dyn Trait>`.
    pub(super) fn static_cast(&mut self, operand: &Operand, target: Ty, loc: Location) {
        let tcx = self.ctxt.tcx();
        if !self.loans.inferred(operand) || static_dyn(tcx, target).is_none() {
            return;
        }
        let state = &self.before[loc.block.index()][loc.stmt];
        let held = operand_loans(self.paths, self.loans, state, operand);
        let found = held.iter().find(|&index| self.not_static(index));
        if let Some(index) = found {
            let why = format!("`{}` owns its contents", target.display(tcx));
            self.static_error(index, loc, &why);
        }
    }

    /// In a generic fn, a call through a bound that names one of the
    /// fn's own lifetimes (`T: From<&'a str>`, `F: Fn(&'a str) -> T`): `'a`
    /// outlives the body, so an argument in an `'a` position holds no loan
    /// of a local.
    pub(super) fn bound_args(&mut self, func: &Operand, args: &[Operand], loc: Location) {
        let tcx = self.ctxt.tcx();
        let state = &self.before[loc.block.index()][loc.stmt];
        for (input, required, keys, bound) in self.bound_inputs(func) {
            let Some(arg) = args.get(input) else {
                continue;
            };
            if self.reborrows_static(arg) {
                continue;
            }
            // Behind an elided `&` (`&Wrap<'a>`), the referent's loans.
            let mut held = operand_loans(self.paths, self.loans, state, arg);
            for _ in 0..behind_elided(tcx, required).0 {
                held = referent_loans(self.paths, self.loans, state, &held);
            }
            let Some(index) = held.iter().find(|&index| self.local_loan(index, &keys)) else {
                continue;
            };
            let why = format!(
                "the bound `{}: {}` takes `{}`",
                bound.self_ty.display(tcx),
                bound.display(tcx),
                required.display(tcx)
            );
            self.outlive_error(index, loc, &why, &keys);
            return;
        }
    }

    /// Whether loan `index` borrows a local, which no lifetime of the
    /// signature (`keys`) can outlast: not an argument's region, nor a
    /// reborrow through a reference typed with one of `keys` or `'static`.
    /// In a closure's body, a reborrow through any other reference may
    /// reach its function's locals.
    pub(super) fn local_loan(&self, index: u32, keys: &[crate::universal::Key]) -> bool {
        if self.stands_for_argument(index) {
            return false;
        }
        let place = &self.loans.get(index).place;
        match self.pointer_ty(place).map(|ty| self.ctxt.tcx().kind(ty)) {
            Some(TyKind::Ref(Region::Param(region), _, _)) => {
                !keys.contains(&crate::universal::Key::Named(region))
            }
            Some(TyKind::Ref(Region::Static, _, _) | TyKind::Ptr(..)) => false,
            Some(_) if self.owner.is_none() => true,
            _ => self.not_static(index),
        }
    }

    /// The item whose generics a body sees: its own, or for a
    /// closure's body the closure's (whose parents are its function's).
    pub(super) fn env_def(&self) -> Option<DefId> {
        self.owner.or(self.closure)
    }

    /// The parameters of the callee `func` whose type a bound of the
    /// body's function gives with one of its lifetimes: (argument, its
    /// type, the lifetimes, the bound). A trait method's call meets the
    /// bound exactly (typeck compares lifetimes), up to erasure here.
    #[allow(clippy::type_complexity)]
    pub(super) fn bound_inputs(
        &self,
        func: &Operand,
    ) -> Vec<(usize, Ty, Vec<crate::universal::Key>, TraitRef)> {
        let ctxt = self.ctxt;
        let tcx = ctxt.tcx();
        let mut out = Vec::new();
        let Some(env) = self.env_def() else {
            return out;
        };
        // The bounds typeck assumed: the body's function's, elaborated.
        let Some(item) = std::iter::successors(Some(env), |&id| ctxt.pkg().def(id).parent)
            .find(|&id| matches!(ctxt.pkg().def(id).kind, DefKind::Fn | DefKind::AssocFn))
        else {
            return out;
        };
        let env_bounds = shiba_typeck::param_env(ctxt, item);
        let named_bound = |bound: &&TraitRef| {
            std::iter::once(bound.self_ty)
                .chain(bound.substs.tys())
                .any(|ty| names_region(tcx, ty))
        };
        let mut push = |index: usize, ty: Ty, bound: &TraitRef| {
            if let Some(keys) = outlived(tcx, behind_elided(tcx, ty).1) {
                out.push((index, ty, keys, bound.clone()));
            }
        };
        match func {
            Operand::Const(constant) => {
                let ConstKind::FnItem(def, substs) = &constant.kind else {
                    return out;
                };
                let Some(trait_) = ctxt
                    .pkg()
                    .def(*def)
                    .parent
                    .filter(|&parent| matches!(ctxt.pkg().def(parent).kind, DefKind::Trait))
                else {
                    return out;
                };
                // A trait's parameters come first, then its `Self`.
                let generics = ctxt.generics_of(trait_);
                let offset = generics.offset as usize;
                let self_index = generics.chain_len() as usize;
                let (Some(self_ty), Some(sig)) = (substs.ty(self_index), ctxt.fn_sig(*def)) else {
                    return out;
                };
                let mut actual = vec![erase_regions(tcx, self_ty)];
                for index in 0..generics.params.len() {
                    match substs.ty(offset + index) {
                        Some(ty) => actual.push(erase_regions(tcx, ty)),
                        None => return out,
                    }
                }
                for bound in env_bounds.iter().filter(named_bound).filter(|bound| {
                    bound.trait_ == trait_
                        && std::iter::once(bound.self_ty)
                            .chain(bound.substs.tys())
                            .map(|ty| erase_regions(tcx, ty))
                            .eq(actual.iter().copied())
                }) {
                    // The method's parameters at the bound's arguments.
                    let bound_tys: Vec<Ty> = bound.substs.tys().collect();
                    let mut position = 0;
                    let instantiated = Substs::new(
                        substs
                            .0
                            .iter()
                            .map(|arg| {
                                let GenericArg::Ty(ty) = arg else {
                                    return *arg;
                                };
                                let index = position;
                                position += 1;
                                GenericArg::Ty(if index == self_index {
                                    bound.self_ty
                                } else {
                                    index
                                        .checked_sub(offset)
                                        .and_then(|at| bound_tys.get(at).copied())
                                        .unwrap_or(*ty)
                                })
                            })
                            .collect(),
                    );
                    for (index, &input) in sig.inputs.iter().enumerate() {
                        push(
                            index,
                            instantiated.subst(tcx, erase_regions(tcx, input)),
                            bound,
                        );
                    }
                }
            }
            Operand::Copy(place) | Operand::Move(place) => {
                let mut callee = place.ty(self.body, self.ctxt);
                while let TyKind::Ref(_, _, inner) = tcx.kind(callee) {
                    callee = inner;
                }
                if !matches!(tcx.kind_ref(callee), TyKind::Param(..)) {
                    return out;
                }
                for bound in env_bounds.iter().filter(named_bound).filter(|bound| {
                    bound.self_ty == callee
                        && matches!(
                            ctxt.lang_name(bound.trait_),
                            Some("Fn" | "FnMut" | "FnOnce")
                        )
                }) {
                    let Some(args) = bound.substs.tys().next() else {
                        continue;
                    };
                    let inputs = match tcx.kind(args) {
                        TyKind::Tuple(items) => items,
                        TyKind::Unit => Vec::new(),
                        _ => vec![args],
                    };
                    for (index, ty) in inputs.into_iter().enumerate() {
                        push(index, ty, bound);
                    }
                }
            }
        }
        out
    }

    /// Loan `index` must outlive `keys` because of `why`.
    pub(super) fn outlive_error(
        &mut self,
        index: u32,
        loc: Location,
        why: &str,
        keys: &[crate::universal::Key],
    ) {
        use crate::universal::Key;
        let Some(index_of) = keys.iter().find_map(|key| match key {
            Key::Named(index) => Some(*index),
            _ => None,
        }) else {
            self.static_error(index, loc, why);
            return;
        };
        if self.reported.contains(&index) {
            return;
        }
        self.reported.push(index);
        let region = self
            .env_def()
            .and_then(|def| self.ctxt.lifetime_name(def, index_of))
            .map_or_else(
                || shiba_types::DisplayRegion(Region::Param(index_of)).to_string(),
                |name| format!("'{}", name.as_str()),
            );
        let loan = self.loans.get(index);
        let seed = self
            .loans
            .universal
            .as_ref()
            .and_then(|universal| Some((universal, universal.seed_of(index)?)));
        let message = match seed {
            Some((universal, seed)) => format!(
                "lifetime may not live long enough: {why}, so `{}` of {} must outlive `{region}`",
                universal.name(self.ctxt, seed.region),
                self.name(loan.place.local)
            ),
            None => format!(
                "{} does not live long enough: {why}, so this borrow must outlive `{region}`",
                self.name(loan.place.local)
            ),
        };
        let mut diag = Diagnostic::error(codes::E0805, loc.span(self.body), message);
        if seed.is_none() && loan.origin.span(self.body) != loc.span(self.body) {
            diag = diag.with_span(loan.origin.span(self.body), "borrowed here");
        }
        self.sink.emit(diag);
    }

    pub(super) fn operand(&mut self, operand: &Operand, loc: Location) {
        match operand {
            Operand::Copy(place) => self.read(place, loc),
            Operand::Move(place) => self.mov(place, loc),
            Operand::Const(_) => {}
        }
    }

    /// A read of `place` conflicts with a live mutable borrow of it.
    pub(super) fn read(&mut self, place: &Place, loc: Location) {
        let live = self.live_loans(loc);
        for index in live.iter() {
            let loan = self.loans.get(index);
            if !loan.mutable
                || !self.activated(loan, loc)
                || !overlaps(self.body, self.ctxt, place, &loan.place)
            {
                continue;
            }
            let message = format!(
                "cannot read {} because it is mutably borrowed",
                self.name(place.local)
            );
            let diag = Diagnostic::error(codes::E0803, loc.span(self.body), message)
                .with_span(loan.origin.span(self.body), "borrowed here");
            self.sink.emit(diag);
            return;
        }
    }

    /// A write to `place` conflicts with any live borrow of it.
    pub(super) fn write(&mut self, place: &Place, loc: Location) {
        let live = self.live_loans(loc);
        let raw = place;
        let place = &box_pointer(self.body, self.ctxt, place);
        for index in live.iter() {
            let loan = self.loans.get(index);
            let borrowed = &box_pointer(self.body, self.ctxt, &loan.place);
            if loan.shallow {
                if !shallow_overlaps(raw, &loan.place) {
                    continue;
                }
            } else if !overlaps(self.body, self.ctxt, place, borrowed)
                || repoints(self.body, self.ctxt, place, borrowed)
            {
                continue;
            }
            let message = format!(
                "cannot assign to {} because it is borrowed",
                self.name(place.local)
            );
            let diag = Diagnostic::error(codes::E0804, loc.span(self.body), message)
                .with_span(loan.origin.span(self.body), "borrowed here");
            self.sink.emit(diag);
            return;
        }
    }

    /// A move out of `place` conflicts with any live borrow of it.
    pub(super) fn mov(&mut self, place: &Place, loc: Location) {
        let live = self.live_loans(loc);
        for index in live.iter() {
            let loan = self.loans.get(index);
            if !overlaps(self.body, self.ctxt, place, &loan.place)
                || (loan.shallow && !shallow_overlaps(place, &loan.place))
            {
                continue;
            }
            let message = format!(
                "cannot move out of {} because it is borrowed",
                self.name(place.local)
            );
            let diag = Diagnostic::error(codes::E0804, loc.span(self.body), message)
                .with_span(loan.origin.span(self.body), "borrowed here");
            self.sink.emit(diag);
            return;
        }
    }

    /// A new borrow of `place` conflicts with the loans already live on it.
    pub(super) fn borrow(&mut self, place: &Place, mutable: bool, loc: Location) {
        // A two-phase `&mut` (an autoref receiver) only reserves the
        // place until its call: as a shared borrow, checked as `&mut` there.
        let reserved = self
            .loans
            .at(loc)
            .filter(|&index| self.loans.get(index).activation.is_some_and(|at| at != loc));
        match reserved {
            Some(index) if mutable => {
                if self.conflicts(place, true, loc, None, None, true) {
                    self.reserved_reported.push(index);
                }
            }
            _ => {
                self.conflicts(place, mutable, loc, None, None, false);
            }
        }
    }

    /// At a call, the two-phase borrows it activates become `&mut`.
    pub(super) fn activate(&mut self, loc: Location) {
        let reserved: Vec<u32> = (0..self.loans.loans.len() as u32)
            .filter(|&index| {
                let loan = self.loans.get(index);
                loan.mutable && loan.activation == Some(loc)
            })
            .collect();
        let Terminator::Call { next, args, .. } = &self.body.block(loc.block).term else {
            return;
        };
        // A value the call's operands only read was read before it
        // activates; what it stores or returns is held after.
        let after = Location {
            block: *next,
            stmt: 0,
        };
        let mut live = BitSet::new(self.loans.len());
        for (&path, held) in &self.after(loc) {
            self.add_live(path, held, after, &mut live);
        }
        // And what the region check finds in scope there (a loan an
        // impl ties to the result, which the dataflow leaves to it).
        if let Some(found) = self.nll.as_ref().and_then(|nll| {
            nll.live
                .get(after.block.index())
                .and_then(|b| b.get(after.stmt))
        }) {
            live.union(found);
        }
        // A borrow passed to the call is used during it.
        let state = &self.before[loc.block.index()][loc.stmt];
        for arg in args.iter().skip(1) {
            live.union(&operand_loans(self.paths, self.loans, state, arg));
        }
        live.union(&self.escaping_loans(loc));
        for &(_, _, loan) in &self.loans.unrelated {
            live.remove(loan);
        }
        if let Some(universal) = &self.loans.universal {
            for index in 0..universal.seeds.len() as u32 {
                live.remove(universal.first + index);
            }
        }
        // A reborrow through a `&T` holds what that reference does, not the
        // place it was read from (Rust ignores such loans).
        for index in live.clone().iter() {
            let place = &self.loans.get(index).place;
            let behind_shared = (0..place.proj.len()).any(|at| {
                matches!(place.proj[at], Proj::Deref)
                    && matches!(
                        self.ctxt.tcx().kind_ref(
                            Place {
                                local: place.local,
                                proj: place.proj[..at].to_vec(),
                            }
                            .ty(self.body, self.ctxt)
                        ),
                        TyKind::Ref(_, Mutability::Not, _)
                    )
            });
            if behind_shared {
                live.remove(index);
            }
        }
        for index in reserved {
            if self.reserved_reported.contains(&index) {
                continue;
            }
            let place = self.loans.get(index).place.clone();
            self.conflicts(&place, true, loc, Some(index), Some(&live), false);
        }
    }

    /// Report the first live loan `place`'s borrow conflicts with; whether
    /// there was one. A reservation (`reserve`) conflicts with `&mut` only.
    pub(super) fn conflicts(
        &mut self,
        place: &Place,
        mutable: bool,
        loc: Location,
        own: Option<u32>,
        live: Option<&BitSet>,
        reserve: bool,
    ) -> bool {
        let live = live.cloned().unwrap_or_else(|| self.live_loans(loc));
        for index in live.iter() {
            if Some(index) == own {
                continue;
            }
            let loan = self.loans.get(index);
            if reserve && !(loan.mutable && self.activated(loan, loc)) {
                continue;
            }
            if !overlaps(self.body, self.ctxt, place, &loan.place)
                || (loan.shallow && !shallow_overlaps(place, &loan.place))
            {
                continue;
            }
            if mutable {
                let name = self.name(place.local);
                let message = if loan.mutable {
                    format!("cannot borrow {name} as mutable more than once at a time")
                } else {
                    format!(
                        "cannot borrow {name} as mutable because it is also borrowed as immutable"
                    )
                };
                let diag = Diagnostic::error(codes::E0802, loc.span(self.body), message)
                    .with_span(loan.origin.span(self.body), "first borrow here");
                self.sink.emit(diag);
                return true;
            }
            if loan.mutable && self.activated(loan, loc) {
                let name = self.name(place.local);
                let message = format!(
                    "cannot borrow {name} as immutable because it is also borrowed as mutable"
                );
                let diag = Diagnostic::error(codes::E0803, loc.span(self.body), message)
                    .with_span(loan.origin.span(self.body), "mutable borrow here");
                self.sink.emit(diag);
                return true;
            }
        }
        false
    }

    /// The loans held after the point at `loc`.
    pub(super) fn after(&self, loc: Location) -> State {
        let mut state = self.before[loc.block.index()][loc.stmt].clone();
        transfer(self.body, self.paths, self.loans, loc, &mut state);
        state
    }

    /// Whether a loan is of a local the body owns: not an argument, and not
    /// through a dereference (what a pointer points at is not tracked).
    pub(super) fn owned_local(&self, loan: &Loan) -> bool {
        loan.place.local.index() > self.body.arg_count && self.box_derefs_only(&loan.place)
    }

    /// Whether every `*` in `place` goes through a `Box` the body owns
    /// rather than a reference or a raw pointer. What a pointer points at is
    /// not tracked, but a `Box`'s contents live in the local that holds the
    /// box, so `&*b` of a local `Box` is a borrow of the local: returning it
    /// is rustc's E0515.
    pub(super) fn box_derefs_only(&self, place: &Place) -> bool {
        for (at, proj) in place.proj.iter().enumerate() {
            if !matches!(proj, Proj::Deref) {
                continue;
            }
            let prefix = Place {
                local: place.local,
                proj: place.proj[..at].to_vec(),
            };
            if !crate::places::box_deref(self.ctxt, self.body, &prefix) {
                return false;
            }
        }
        true
    }

    /// As `owned_local`, but a parameter counts too: it dies with the
    /// call (a reference one as well). The closure environment does not.
    pub(super) fn owned_or_param(&self, loan: &Loan) -> bool {
        let local = loan.place.local;
        if local.index() > self.body.arg_count {
            return self.owned_local(loan);
        }
        !crate::places::is_env(self.body, local) && self.box_derefs_only(&loan.place)
    }

    /// Whether loan `index` stands for what an argument borrows by its type
    /// (the `'a` of a `Box<Text<'a>>`), which outlives the argument.
    fn stands_for_argument(&self, index: u32) -> bool {
        (self.loans.universal.as_ref()).is_some_and(|universal| universal.seed_of(index).is_some())
    }

    /// Whether `local` is a temporary of a `const`'s or `static`'s initializer:
    /// its value is worked out at compile time and kept beside the item's,
    /// whatever made it (`&[P { f: fn() { 4 } }]`).
    fn constant_part(&self, local: Local) -> bool {
        let item = self.owner.map(|def| self.ctxt.pkg().def(def).kind);
        let decl = self.body.local(local);
        self.closure.is_none()
            && matches!(
                item,
                Some(DefKind::Const | DefKind::AssocConst | DefKind::Static)
            )
            && decl.name.is_none()
            // A value that typeck works out is never dropped.
            && (self.owner.is_some_and(|def| shiba_typeck::has_value(self.ctxt, def))
                || (!crate::drops::needs_drop(self.ctxt, decl.ty)
                    && shiba_typeck::frozen(self.ctxt, decl.ty)))
    }

    /// A borrow of a local returned from the body outlives the local.
    pub(super) fn returned(&mut self, loc: Location) {
        let state = self.after(loc);
        let path = self.paths.root(Local::RETURN);
        let held = path_loans(self.paths, self.loans, &state, path);
        self.returned_region(loc, &held);
        self.escapes_closure(loc, &held);
        let reference = matches!(
            self.ctxt.tcx().kind_ref(self.body.local(Local::RETURN).ty),
            TyKind::Ref(..)
        );
        // A `-> impl Trait` may be a closure, whose borrow of a by-value
        // argument dies with the call as one of a `let` does.
        let opaque = holds_opaque(self.ctxt.tcx(), self.body.local(Local::RETURN).ty);
        for index in held.iter() {
            // It stands for what the argument borrows, not a borrow of it.
            if (self.loans.unrelated.iter()).any(|&(_, _, marker)| marker == index) {
                continue;
            }
            let loan = self.loans.get(index);
            let argument = opaque
                && loan.place.proj.is_empty()
                && loan.place.local != Local::RETURN
                && !crate::places::is_env(self.body, loan.place.local);
            if !(self.owned_or_param(loan) || argument)
                || self.stands_for_argument(index)
                || self.reported.contains(&index)
            {
                continue;
            }
            // A promoted constant lives for `'static`, so a shared
            // borrow of it may be returned. Rust never promotes a `&mut`.
            if !loan.mutable
                && (self.promoted(loan.place.local) || self.constant_part(loan.place.local))
            {
                continue;
            }
            self.reported.push(index);
            let local = loan.place.local;
            let name = self.name(local);
            let message = if reference {
                format!("cannot return a reference to the local {name}")
            } else {
                format!("cannot return a value that borrows the local {name}")
            };
            let mut diag = Diagnostic::error(codes::E0805, loc.span(self.body), message);
            let declared = self.body.local(local).span;
            if !declared.is_dummy() {
                diag = diag.with_span(declared, "the local is declared here");
            }
            if !reference {
                diag = diag.with_span(loan.origin.span(self.body), "borrowed here");
                // A closure returned without `move` borrows what it
                // captures; taking it by value is what Rust's note says.
                if let Some(span) = self.returned_closure(local) {
                    diag = diag
                        .with_extra(
                            "note",
                            format!(
                                "to force the closure to take ownership of {name} (and any other referenced variables), use the `move` keyword"
                            ),
                        )
                        .with_fix(Fix::insert(span, "move "));
                }
            }
            self.sink.emit(diag);
            return;
        }
    }

    /// The span of the closure expression the body returns, when it
    /// captures `local` by reference: `move` would take it by value instead.
    pub(super) fn returned_closure(&self, local: Local) -> Option<shiba_span::Span> {
        let mut refs: FxHashMap<Local, Place> = FxHashMap::default();
        let mut assigns: FxHashMap<Local, &Rvalue> = FxHashMap::default();
        for block in self.body.reverse_postorder() {
            for statement in &self.body.block(block).stmts {
                let Stmt::Assign(dest, rvalue) = statement else {
                    continue;
                };
                if !dest.proj.is_empty() {
                    continue;
                }
                if let Rvalue::Ref(_, place) = rvalue {
                    refs.insert(dest.local, place.clone());
                }
                assigns.insert(dest.local, rvalue);
            }
        }
        // `-> impl Trait` wraps the closure in a cast, so follow the chain.
        let mut at = Local::RETURN;
        for _ in 0..8 {
            match assigns.get(&at)? {
                Rvalue::Use(Operand::Copy(place) | Operand::Move(place))
                | Rvalue::Cast(_, Operand::Copy(place) | Operand::Move(place), _)
                    if place.proj.is_empty() =>
                {
                    at = place.local;
                }
                Rvalue::Aggregate(AggKind::Closure(def, _), operands) => {
                    let captured = operands.iter().any(|operand| {
                        let (Operand::Copy(place) | Operand::Move(place)) = operand else {
                            return false;
                        };
                        if !place.proj.is_empty() {
                            return false;
                        }
                        place.local == local
                            || refs.get(&place.local).is_some_and(|target| {
                                target.local == local && target.proj.is_empty()
                            })
                    });
                    return captured.then(|| self.ctxt.pkg().def(*def).span);
                }
                _ => return None,
            }
        }
        None
    }

    /// A closure returns a borrow of what it owns or holds by `&mut`:
    /// a second call could alias it, or the closure drop it.
    pub(super) fn escapes_closure(&mut self, loc: Location, held: &BitSet) {
        if !crate::places::is_env(self.body, Local(1)) {
            return;
        }
        let tcx = self.ctxt.tcx();
        // One that runs once can hand on the `&mut` it holds.
        let once = self
            .closure
            .and_then(|def| self.ctxt.closure_info(def))
            .is_some_and(|(kind, ..)| kind == shiba_typeck::ClosureKind::FnOnce);
        for index in held.iter() {
            let loan = self.loans.get(index);
            if loan.place.local != Local(1) || self.reported.contains(&index) {
                continue;
            }
            // Past the capture's field, the first reference read through
            // decides: a shared one is copied out; a `&mut` or none is the
            // closure's own.
            let Some(field) = loan
                .place
                .proj
                .iter()
                .position(|proj| matches!(proj, Proj::Field(_)))
            else {
                continue;
            };
            let mut unique = None;
            for at in field + 1..=loan.place.proj.len() {
                if at < loan.place.proj.len() && !matches!(loan.place.proj[at], Proj::Deref) {
                    continue;
                }
                let prefix = Place {
                    local: Local(1),
                    proj: loan.place.proj[..at].to_vec(),
                };
                if crate::places::box_deref(self.ctxt, self.body, &prefix) {
                    continue;
                }
                match tcx.kind(prefix.ty(self.body, self.ctxt)) {
                    TyKind::Ref(_, Mutability::Not, _) | TyKind::Ptr(..) => {
                        unique = Some(false);
                        break;
                    }
                    TyKind::Ref(_, Mutability::Mut, _) => {
                        unique = Some(true);
                        break;
                    }
                    _ => {}
                }
            }
            let message = match unique {
                Some(false) => continue,
                Some(true) if once => continue,
                Some(true) => "captured variable cannot escape `FnMut` closure body",
                None => "returns a reference to a captured variable which escapes the closure body",
            };
            self.reported.push(index);
            let diag = Diagnostic::error(codes::E0805, loc.span(self.body), message)
                .with_span(loan.origin.span(self.body), "borrowed here")
                .with_extra(
                    "note",
                    "a closure's result cannot borrow its own captures; return an owned value, or take the data as an argument",
                );
            self.sink.emit(diag);
            return;
        }
    }

    /// The result holds a region of an argument that the result's
    /// type does not let it hold.
    pub(super) fn returned_region(&mut self, loc: Location, held: &BitSet) {
        use crate::universal::Key;
        let Some(universal) = &self.loans.universal else {
            return;
        };
        let Some(output) = universal.output.as_ref().filter(|keys| !keys.is_empty()) else {
            return;
        };
        // A `Box<dyn Trait>` result is `E0810`'s (`static_dyn_error`).
        if static_dyn(self.ctxt.tcx(), self.body.local(Local::RETURN).ty).is_some() {
            return;
        }
        for index in held.iter() {
            let Some(seed) = universal.seed_of(index) else {
                continue;
            };
            // An inferred region may be any of the result's but `'static`.
            if universal.inferred(index) {
                let written = universal.written.as_deref().unwrap_or(&[]);
                if written.contains(&Key::Static) && self.in_static_part(loc, index) {
                    self.regions.push(seed.region);
                    let diag = self.region_error(
                        loc,
                        seed.region,
                        seed.input,
                        Key::Static,
                        "returning this value",
                    );
                    self.sink.emit(diag);
                    return;
                }
                continue;
            }
            // A higher-ranked closure's result may hold its captures.
            if (universal.closure && !universal.env.is_empty() && seed.input == 0)
                || self.regions.contains(&seed.region)
                || (universal.tracked[seed.input]
                    && output
                        .iter()
                        .any(|&key| universal.outlives(seed.region, key)))
            {
                continue;
            }
            self.regions.push(seed.region);
            let diag = if universal.closure {
                // rustc's wording for a closure the bound makes
                // higher-ranked.
                Diagnostic::error(codes::E0805, loc.span(self.body), "lifetime may not live long enough")
                    .with_label(format!(
                        "returning this value requires that the borrow in {} outlives the closure call",
                        self.name(Local(seed.input as u32 + 1))
                    ))
                    .with_extra(
                        "note",
                        "an elided `&` in a bound is higher-ranked (`F: Fn(&str) -> T` is `for<'x> F: Fn(&'x str) -> T`): the result cannot borrow the argument; a closure whose value nobody needs ends in `()`",
                    )
            } else {
                self.region_error(
                    loc,
                    seed.region,
                    seed.input,
                    output[0],
                    "returning this value",
                )
            };
            self.sink.emit(diag);
            return;
        }
    }

    /// Whether the value returned at `loc` may hold loan `index` where
    /// its type says `'static`: in an operand of that type when the value is
    /// built here, else anywhere.
    pub(super) fn in_static_part(&self, loc: Location, index: u32) -> bool {
        let Some(Stmt::Assign(dest, Rvalue::Aggregate(kind, operands))) =
            self.body.block(loc.block).stmts.get(loc.stmt)
        else {
            return true;
        };
        let state = &self.before[loc.block.index()][loc.stmt];
        let fields = aggregate_fields(self.ctxt, kind, dest.ty(self.body, self.ctxt));
        operands.iter().enumerate().any(|(at, operand)| {
            fields(at).is_none_or(|ty| names_static(self.ctxt.tcx(), ty))
                && operand_loans(self.paths, self.loans, state, operand).contains(index)
        })
    }

    /// The point at `loc` stores in what a `&mut` argument points to a
    /// region of another argument that its type does not let it hold.
    pub(super) fn stored_region(&mut self, loc: Location) {
        let block = self.body.block(loc.block);
        let stores = match block.stmts.get(loc.stmt) {
            Some(Stmt::Assign(dest, _)) => self.paths.path_of(dest).is_none(),
            Some(_) => false,
            None => matches!(block.term, Terminator::Call { .. }),
        };
        let Some(universal) = &self.loans.universal else {
            return;
        };
        if !stores {
            return;
        }
        let before = &self.before[loc.block.index()][loc.stmt];
        let after = self.after(loc);
        for (sink, behind) in &universal.sinks {
            let local = Local(*sink as u32 + 1);
            let root = self.paths.root(local);
            let old = path_loans(self.paths, self.loans, before, root);
            for index in path_loans(self.paths, self.loans, &after, root).iter() {
                let Some(seed) = universal.seed_of(index) else {
                    continue;
                };
                if old.contains(index)
                    || seed.input == *sink
                    || self.regions.contains(&seed.region)
                    || behind
                        .iter()
                        .any(|&key| universal.outlives(seed.region, key))
                    || self
                        .loans
                        .unrelated
                        .iter()
                        .any(|&(to, from, _)| to == local && from == Local(seed.input as u32 + 1))
                {
                    continue;
                }
                self.regions.push(seed.region);
                let diag = self.region_error(loc, seed.region, seed.input, behind[0], "argument");
                self.sink.emit(diag);
                return;
            }
        }
        // A capture's `&mut` takes no shorter region of another.
        for (place, own, behind) in &universal.env {
            if behind.is_empty() {
                continue;
            }
            let path = self.paths.path_of(place);
            let old = path_loans(self.paths, self.loans, before, path);
            for index in path_loans(self.paths, self.loans, &after, path).iter() {
                let Some(seed) = universal.seed_of(index) else {
                    continue;
                };
                if old.contains(index)
                    || own.contains(&index)
                    || self.regions.contains(&seed.region)
                    || behind
                        .iter()
                        .any(|&key| universal.outlives(seed.region, key))
                {
                    continue;
                }
                self.regions.push(seed.region);
                let diag = self.region_error(loc, seed.region, seed.input, behind[0], "argument");
                self.sink.emit(diag);
                return;
            }
        }
        // A static, or what a borrow of one reaches, holds only `'static`.
        if self.loans.statics.is_empty() {
            return;
        }
        // A result that also borrows the static is not stored in it.
        let written = match block.stmts.get(loc.stmt) {
            Some(Stmt::Assign(dest, _)) => Some(dest.local),
            _ => match &block.term {
                Terminator::Call { dest, .. } => Some(dest.local),
                _ => None,
            },
        };
        for (&path, held) in &after {
            let local = self.paths.place(path).local;
            if Some(local) == written && !self.loans.statics.contains(&local) {
                continue;
            }
            let of_static = self.loans.statics.contains(&local)
                || held.iter().any(|index| {
                    self.loans
                        .statics
                        .contains(&self.loans.get(index).place.local)
                });
            if !of_static {
                continue;
            }
            let old = before.get(&path);
            for index in held.iter() {
                let Some(seed) = universal.seed_of(index) else {
                    continue;
                };
                if old.is_some_and(|old| old.contains(index)) || self.regions.contains(&seed.region)
                {
                    continue;
                }
                self.regions.push(seed.region);
                let diag = self.region_error(
                    loc,
                    seed.region,
                    seed.input,
                    crate::universal::Key::Static,
                    "argument",
                );
                self.sink.emit(diag);
                return;
            }
        }
    }

    /// `region`, of argument `input`, must outlive `required`: rustc's
    /// "lifetime may not live long enough", or `E0621` for an elided one.
    pub(super) fn region_error(
        &self,
        loc: Location,
        region: crate::universal::Key,
        input: usize,
        required: crate::universal::Key,
        what: &str,
    ) -> Diagnostic {
        use crate::universal::Key;
        let universal = self.loans.universal.as_ref().expect("checked");
        let name = |key| universal.name(self.ctxt, key);
        let arg = Local(input as u32 + 1);
        let sig = self.owner.and_then(|def| self.ctxt.pkg().fn_sig(def));
        let ty_span = sig.and_then(|sig| sig.inputs.get(input)).map(|ty| ty.span);
        let span = loc.span(self.body);
        // A capture's region, which the closure's caller chose.
        if input == 0 && crate::places::is_env(self.body, Local(1)) {
            return Diagnostic::error(codes::E0805, span, "lifetime may not live long enough")
                .with_label(format!(
                    "{what} requires that the borrow in a captured variable outlive `{}`",
                    name(required)
                ));
        }
        if matches!(region, Key::Anon(_))
            && required != Key::Static
            && !matches!(required, Key::Named(_))
        {
            let mut diag =
                Diagnostic::error(codes::E0805, span, "lifetime may not live long enough")
                    .with_label(format!(
                        "{what} requires that `{}` must outlive `{}`",
                        name(region),
                        name(required)
                    ));
            if let Some(ty_span) = ty_span {
                diag = diag.with_span(
                    ty_span,
                    format!(
                        "let's call the lifetime of this reference `{}`",
                        name(region)
                    ),
                );
            }
            return diag;
        }
        if matches!(region, Key::Anon(_)) {
            let mut diag = Diagnostic::error(
                codes::E0805,
                span,
                format!(
                    "explicit lifetime required in the type of {}",
                    self.name(arg)
                ),
            )
            .with_label(format!("lifetime `{}` required", name(required)));
            if let Some(ty_span) = ty_span {
                diag = diag.with_span(
                    ty_span,
                    format!(
                        "add explicit lifetime `{}` to the type of {}",
                        name(required),
                        self.name(arg)
                    ),
                );
            }
            return diag;
        }
        let mut diag = Diagnostic::error(codes::E0805, span, "lifetime may not live long enough")
            .with_label(format!(
                "{what} requires that `{}` must outlive `{}`",
                name(region),
                name(required)
            ));
        if let Some(decl) = self
            .owner
            .and_then(|def| lifetime_span(self.ctxt, def, region))
        {
            diag = diag.with_span(decl, format!("lifetime `{}` defined here", name(region)));
        }
        diag
    }

    /// The point at `loc` stores a borrow of one argument in a `&mut` one
    /// whose signature does not let it outlive the call holding it.
    pub(super) fn stored(&mut self, loc: Location) {
        let before = &self.before[loc.block.index()][loc.stmt];
        let after = self.after(loc);
        for &(sink, source, loan) in &self.loans.unrelated {
            let root = self.paths.root(sink);
            if self.reported.contains(&loan)
                || !path_loans(self.paths, self.loans, &after, root).contains(loan)
                || path_loans(self.paths, self.loans, before, root).contains(loan)
            {
                continue;
            }
            self.reported.push(loan);
            let (sink, source) = (self.name(sink), self.name(source));
            let message = format!("{sink} may outlive the borrow of {source} stored in it");
            let diag = Diagnostic::error(codes::E0805, loc.span(self.body), message)
                .with_label(
                    "their lifetimes differ in the signature: store an owned value, or name one lifetime for both",
                );
            self.sink.emit(diag);
        }
    }

    /// A local's storage ends while a live value still borrows it.
    pub(super) fn storage_dead(&mut self, local: Local, loc: Location) {
        let mut held = self.live_loans(loc);
        held.union(&self.escaping_loans(loc));
        for index in held.iter() {
            let loan = self.loans.get(index);
            if loan.place.local != local || !self.owned_local(loan) {
                continue;
            }
            // A promoted constant's storage does not end with the
            // function — `&A` of a unit struct is `&'static A`, as in Rust.
            if !loan.mutable && self.promoted(loan.place.local) {
                continue;
            }
            self.outlives(index, loc);
            return;
        }
    }

    /// A panic at `loc` drops the locals in the order their scopes end, whatever the
    /// code after `loc` moves. None may die after a value whose drop it reads.
    fn unwound(&mut self, loc: Location) {
        let Some(holders) = self.unwinding.get(&loc) else {
            return;
        };
        let suspects = match self.suspects.take() {
            Some(suspects) => suspects,
            None => self.suspects(),
        };
        let mut after = None;
        for holder in holders {
            let Some(early) = suspects.get(holder) else {
                continue;
            };
            let at = (loc.block.index(), loc.stmt);
            let Some(state) = self.before.get(at.0).and_then(|block| block.get(at.1)) else {
                break;
            };
            // What the call that panics stores before it does is dropped too.
            let after = after.get_or_insert_with(|| {
                let mut after = state.clone();
                if loc.stmt == self.body.block(loc.block).stmts.len() {
                    transfer(self.body, self.paths, self.loans, loc, &mut after);
                }
                after
            });
            let mut known = BitSet::new(self.loans.len());
            for (&path, held) in after.iter() {
                if self.paths.place(path).local == *holder {
                    self.add_dropped(path, held, &mut known);
                }
            }
            let mut held = known.clone();
            if let Some(nll) = &self.nll {
                let live = nll.live.get(at.0).and_then(|block| block.get(at.1));
                let shows = matches!(nll.drop_holds.get(holder.index()), Some(Some(_)));
                if let Some(live) = live.filter(|_| shows) {
                    held.union(live);
                } else if let (Some(live), Some(hidden)) = (live, nll.drop_hidden.get(holder)) {
                    let mut live = live.clone();
                    live.intersect(hidden);
                    held.union(&live);
                }
            }
            let mut found = early.iter().filter(|&index| held.contains(index));
            if let Some(index) = found.find(|index| !self.reported.contains(index)) {
                self.reported.push(index);
                self.dropped_before(index, (*holder, known.contains(index)), loc);
            }
        }
        self.suspects = Some(suspects);
    }

    /// Per local that some panic drops, the loans it may hold of locals that a panic
    /// drops before it. Most functions have none.
    fn suspects(&self) -> FxHashMap<Local, BitSet> {
        let mut deaths = vec![usize::MAX; self.body.locals.len()];
        let rest = (0..deaths.len() as u32).rev().map(Local);
        for (at, local) in self.body.deaths.iter().copied().chain(rest).enumerate() {
            let place = &mut deaths[local.index()];
            *place = at.min(*place);
        }
        let lent: Vec<(u32, usize)> = (0..self.loans.len() as u32)
            .filter_map(|index| {
                let loan = self.loans.get(index);
                let local = loan.place.local;
                (self.owned_or_param(loan)
                    && (loan.mutable || !self.promoted(local))
                    && crate::drops::needs_drop(self.ctxt, self.body.local(local).ty))
                .then(|| (index, deaths[local.index()]))
            })
            .collect();
        let mut out: FxHashMap<Local, BitSet> = FxHashMap::default();
        let mut seen = vec![false; deaths.len()];
        for &holder in self.unwinding.values().flatten() {
            if std::mem::replace(&mut seen[holder.index()], true) {
                continue;
            }
            let holds = self
                .nll
                .as_ref()
                .and_then(|nll| nll.drop_holds.get(holder.index()));
            let holds = holds.and_then(Option::as_ref);
            let mut early = BitSet::new(self.loans.len());
            for &(index, _) in lent.iter().filter(|&&(index, dies)| {
                dies < deaths[holder.index()] && holds.is_none_or(|holds| holds.contains(index))
            }) {
                early.insert(index);
            }
            if !early.is_empty() {
                out.insert(holder, early);
            }
        }
        out
    }

    fn dropped_before(&mut self, index: u32, (holder, known): (Local, bool), loc: Location) {
        let loan = self.loans.get(index);
        let of = |local: Local| {
            if self.body.local(local).name.is_none() && !crate::places::is_env(self.body, local) {
                "a temporary value".to_string()
            } else {
                self.name(local)
            }
        };
        let (name, holder) = (of(loan.place.local), of(holder));
        let diag = Diagnostic::error(
            codes::E0805,
            loan.origin.span(self.body),
            format!("{name} does not live long enough"),
        )
        .with_label(if known {
            format!("borrowed here and held by {holder}")
        } else {
            format!("borrowed here, and {holder} may hold it")
        })
        .with_span(
            loc.span(self.body),
            format!("a panic here drops {name} before {holder}, whose drop may use the borrow"),
        );
        self.sink.emit(diag);
    }

    /// At a return, an argument that holds a `&mut` must not have taken a
    /// borrow of a local.
    pub(super) fn escaped(&mut self, loc: Location) {
        let region = self.nll_escaping(loc);
        if self.nll.is_some() {
            self.escapes_closure(loc, &region);
        }
        for index in self.escaping_loans(loc).iter() {
            let loan = self.loans.get(index);
            // A promoted constant lives for `'static`. A `&mut` is
            // never promoted, so it keeps its report.
            if !loan.mutable && self.promoted(loan.place.local) {
                continue;
            }
            let param = region.contains(index)
                && self.owned_or_param(loan)
                && !self.stands_for_argument(index);
            if self.owned_local(loan) || param {
                self.outlives(index, loc);
                return;
            }
        }
    }

    /// Where no path goes on to a `return`, a panic is still a way out: what the caller
    /// lent must hold no borrow of a local there either.
    fn left_by_panic(&mut self) {
        if self.loans.len() == 0 {
            return;
        }
        let blocks = self.body.blocks.len();
        let mut before: Vec<Vec<shiba_sir::BlockId>> = vec![Vec::new(); blocks];
        let mut stack = Vec::new();
        let mut returns = vec![false; blocks];
        for (at, data) in self.body.blocks.iter().enumerate() {
            let block = shiba_sir::BlockId(at as u32);
            if matches!(data.term, Terminator::Return) {
                returns[at] = true;
                stack.push(block);
            }
            for next in self.body.successors(block) {
                before[next.index()].push(block);
            }
        }
        while let Some(block) = stack.pop() {
            for &from in &before[block.index()] {
                if !std::mem::replace(&mut returns[from.index()], true) {
                    stack.push(from);
                }
            }
        }
        for block in self.body.reverse_postorder() {
            if returns[block.index()] {
                continue;
            }
            let data = self.body.block(block);
            for stmt in 0..=data.stmts.len() {
                let destroys = |place: &Place| {
                    crate::drops::drop_uses(self.ctxt, place.ty(self.body, self.ctxt))
                };
                let panics = match data.stmts.get(stmt) {
                    Some(Stmt::StorageDead(local)) => destroys(&Place::new(*local)),
                    Some(Stmt::Assign(dest, _)) => destroys(dest),
                    Some(_) => false,
                    None => matches!(
                        data.term,
                        Terminator::Call { .. } | Terminator::Assert { .. }
                    ),
                };
                if panics {
                    self.escaped(Location { block, stmt });
                }
            }
        }
    }

    /// The loans in scope at `loc` that outlive the body, by regions.
    pub(super) fn nll_escaping(&self, loc: Location) -> BitSet {
        let mut out = BitSet::new(self.loans.len());
        if let Some(nll) = &self.nll {
            let live = nll
                .live
                .get(loc.block.index())
                .and_then(|b| b.get(loc.stmt));
            for index in live.into_iter().flat_map(BitSet::iter) {
                if nll.escaping.contains(index) {
                    out.insert(index);
                }
            }
        }
        out
    }

    /// Report loan `index` as outliving its local, whose storage ends at
    /// `loc`.
    pub(super) fn outlives(&mut self, index: u32, loc: Location) {
        if self.reported.contains(&index) {
            return;
        }
        self.reported.push(index);
        let loan = self.loans.get(index);
        let name = if self.body.local(loan.place.local).name.is_none()
            && !crate::places::is_env(self.body, loan.place.local)
        {
            "a temporary value".to_string()
        } else {
            self.name(loan.place.local)
        };
        let state = &self.before[loc.block.index()][loc.stmt];
        let holder = self.escaping.iter().copied().find(|&local| {
            path_loans(self.paths, self.loans, state, self.paths.root(local)).contains(index)
        });
        let label = match holder {
            Some(holder) => format!(
                "borrowed here and stored in {}, which outlives the function",
                self.name(holder)
            ),
            None => format!("borrowed here, but the borrow is used after {name} goes away"),
        };
        let message = format!("{name} does not live long enough");
        let origin = loan.origin.span(self.body);
        let mut diag = Diagnostic::error(codes::E0805, origin, message).with_label(label);
        let end = loc.span(self.body);
        if end != origin && holder.is_none() {
            let data = self.body.block(loc.block);
            let ends = match data.stmts.get(loc.stmt) {
                Some(stmt) => matches!(stmt, Stmt::StorageDead(_)),
                None => matches!(data.term, Terminator::Return),
            };
            diag = diag.with_span(
                end,
                if ends {
                    format!("{name} goes out of scope here")
                } else {
                    format!("a panic here drops {name}")
                },
            );
        }
        // A loan only the region check calls escaping is one fault
        // reported twice — the fn names the borrow, its closure the use. A fn
        // body defers it; the driver drops it when one of the item's closures
        // reported and emits it when none did.
        let region_only = self.nll.is_some()
            && self.nll_escaping(loc).contains(index)
            && !self.old_escaping_loans(loc).contains(index);
        if region_only && self.closure.is_none() {
            self.deferred.push(diag);
            return;
        }
        self.sink.emit(diag);
    }

    /// The loans held by arguments that outlive the body.
    pub(super) fn escaping_loans(&self, loc: Location) -> BitSet {
        let mut out = self.old_escaping_loans(loc);
        if self.nll.is_some() {
            out.union(&self.nll_escaping(loc));
        }
        out
    }

    /// The loans held by arguments that outlive the body, as the loan check
    /// has always seen them.
    pub(super) fn old_escaping_loans(&self, loc: Location) -> BitSet {
        let mut out = BitSet::new(self.loans.len());
        // As `live_loans`, a point with no state holds none.
        let Some(state) = self
            .before
            .get(loc.block.index())
            .and_then(|block| block.get(loc.stmt))
        else {
            return out;
        };
        for &local in &self.escaping {
            out.union(&path_loans(
                self.paths,
                self.loans,
                state,
                self.paths.root(local),
            ));
        }
        out
    }

    /// Add to `out` what `path` holds, `held`, if its local is live at `loc`; if only for
    /// its drop, then what that may read.
    fn add_live(&self, path: crate::MovePathIndex, held: &BitSet, loc: Location, out: &mut BitSet) {
        let local = self.paths.place(path).local;
        if self.live.is_read(local, loc) {
            out.union(held);
        } else if self.live.is_live(local, loc) {
            self.add_dropped(path, held, out);
        }
    }

    /// Add to `out` those of the loans `held` by `path` that a drop of it may read.
    fn add_dropped(&self, path: crate::MovePathIndex, held: &BitSet, out: &mut BitSet) {
        let place = self.paths.place(path);
        let reads = *(self.drop_paths.borrow_mut())
            .entry(path)
            .or_insert_with(|| {
                let parts = crate::drops::drop_parts(self.ctxt, place.ty(self.body, self.ctxt));
                parts.iter().any(|&part| may_borrow(self.ctxt.tcx(), part))
            });
        if !reads {
            return;
        }
        let holds = self.nll.as_ref();
        match holds.and_then(|nll| nll.drop_holds.get(place.local.index())?.as_ref()) {
            Some(holds) => {
                let mut held = held.clone();
                held.intersect(holds);
                out.union(&held);
            }
            None => {
                out.union(held);
            }
        }
    }

    /// The loans live at `loc`: those held by a path whose local is live.
    pub(super) fn live_loans(&self, loc: Location) -> BitSet {
        let mut out = BitSet::new(self.loans.len());
        if let Some(nll) = &self.nll {
            let found = nll
                .live
                .get(loc.block.index())
                .and_then(|b| b.get(loc.stmt));
            for index in found.into_iter().flat_map(BitSet::iter) {
                out.insert(index);
            }
        }
        let Some(state) = self
            .before
            .get(loc.block.index())
            .and_then(|b| b.get(loc.stmt))
        else {
            return out;
        };
        for (&path, held) in state {
            self.add_live(path, held, loc, &mut out);
        }
        // What an argument holds outlives the body (`Scope::spawn`).
        out.union(&self.escaping_loans(loc));
        for &(_, _, loan) in &self.loans.unrelated {
            out.remove(loan);
        }
        if let Some(universal) = &self.loans.universal {
            for index in 0..universal.seeds.len() as u32 {
                out.remove(universal.first + index);
            }
        }
        out
    }

    /// Whether a two-phase loan has become a real borrow at `loc`.
    pub(super) fn activated(&self, loan: &Loan, loc: Location) -> bool {
        match loan.activation {
            None => true,
            Some(at) if at.block == loc.block => loc.stmt >= at.stmt,
            // Past the reservation, a loop's next iteration has a new one.
            Some(_) if loc.block == loan.origin.block && loc.stmt > loan.origin.stmt => false,
            Some(at) => loan
                .active_in
                .get_or_init(|| active_blocks(self.body, at, loan.origin))[loc.block.index()],
        }
    }

    pub(super) fn name(&self, local: Local) -> String {
        crate::places::local_name(self.body, local)
    }
}
