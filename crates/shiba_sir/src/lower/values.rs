//! Operators, aggregates and constants.

use super::{
    assign_binop, binop, const_kind, is_comparison, AggKind, AssignOp, AstBinOp, AstUnOp, BinOp,
    CastKind, Const, ConstKind, ConstValue, DefId, DefKind, ExprKind, GenericArg, HirExpr, HirId,
    IntTy, Lit, Lowerer, Mutability, Operand, Place, Proj, Region, Res, Rvalue, Substs, Symbol,
    Terminator, Ty, TyKind, UnOp,
};

impl Lowerer<'_, '_> {
    // ---- operators --------------------------------------------------------

    pub(super) fn unary_into(&mut self, expr: &HirExpr, op: AstUnOp, inner: &HirExpr, dest: Place) {
        if let Some(resolution) = self.method_resolution(expr) {
            let args = vec![self.receiver(inner, &resolution)];
            self.call_method(&resolution, args, dest);
            return;
        }
        let ty = self.ty_of(expr);
        if let (AstUnOp::Neg, Some(min)) = (op, self.int_min(ty)) {
            // A negative literal is a constant, not a checked negation.
            if let ExprKind::Lit(Lit::Int { value, .. }) = &inner.kind {
                if *value <= min {
                    let bits = min.wrapping_shl(1).wrapping_sub(*value)
                        & min.wrapping_shl(1).wrapping_sub(1);
                    let value = Operand::Const(Const::int(ty, bits));
                    self.assign(dest, Rvalue::Use(value));
                    return;
                }
            }
            // `-x` is `0 - x`, so `-MIN` overflows (SPEC §5.2).
            let operand = self.operand_through(inner);
            let zero = Operand::Const(Const::int(ty, 0));
            self.arith(BinOp::Sub, zero, operand, ty, dest);
            return;
        }
        let operand = self.operand_through(inner);
        let op = match op {
            AstUnOp::Neg => UnOp::Neg,
            AstUnOp::Not => UnOp::Not,
        };
        self.assign(dest, Rvalue::UnOp(op, operand));
    }

    /// The bits of a signed integer type's minimum, masked to its width.
    pub(super) fn int_min(&self, ty: Ty) -> Option<u128> {
        let bits = match self.tcx().kind(ty) {
            TyKind::Int(IntTy::I8) => 8,
            TyKind::Int(IntTy::I16) => 16,
            TyKind::Int(IntTy::I32) => 32,
            TyKind::Int(IntTy::I64) => 64,
            TyKind::Int(IntTy::Isize) => self.ctxt.pointer_size() * 8,
            TyKind::Int(IntTy::I128) => 128,
            _ => return None,
        };
        Some(1u128 << (bits - 1))
    }

    pub(super) fn binary_into(
        &mut self,
        expr: &HirExpr,
        op: AstBinOp,
        lhs: &HirExpr,
        rhs: &HirExpr,
        dest: Place,
    ) {
        if let Some(resolution) = self.method_resolution(expr) {
            let mut receiver = self.receiver(lhs, &resolution);
            // A comparison borrows its right side too (`eq(&self, &Rhs)`).
            let right = if is_comparison(op) {
                let place = self.base_place(rhs);
                let ty = place.ty(&self.body, self.ctxt);
                let reference = self
                    .tcx()
                    .intern(TyKind::Ref(Region::Erased, Mutability::Not, ty));
                let temp = self.temp(reference);
                self.assign(temp, Rvalue::Ref(Mutability::Not, place));
                Operand::Move(Place::new(temp))
            } else {
                receiver = self.settle(receiver, [rhs]);
                self.expr(rhs)
            };
            self.call_method(&resolution, vec![receiver, right], dest);
            return;
        }
        if matches!(op, AstBinOp::And | AstBinOp::Or) {
            self.short_circuit(op, lhs, rhs, dest);
            return;
        }
        let Some(bin) = binop(op) else {
            self.terminate(Terminator::Unreachable);
            return;
        };
        let left = self.operand_through(lhs);
        let left = self.settle(left, [rhs]);
        let ty = self.ty_of(expr);
        let right = self.operand_through(rhs);
        let right = self.count(bin, right, rhs, ty);
        self.arith(bin, left, right, ty, dest);
    }

    /// `value` of `rhs` as the right operand of `bin` at `ty`. The count of a shift may be any
    /// integer type; the shift works on the left operand's.
    fn count(&mut self, bin: BinOp, value: Operand, rhs: &HirExpr, ty: Ty) -> Operand {
        let mut from = self.ty_of(rhs);
        if let TyKind::Ref(_, _, inner) = self.tcx().kind(from) {
            from = inner;
        }
        if !bin.is_shift() || from == ty {
            return value;
        }
        let temp = self.temp(ty);
        self.assign(temp, Rvalue::Cast(CastKind::IntToInt, value, ty));
        Operand::Move(Place::new(temp))
    }

    /// `operand`, with its value taken now if evaluating `later` could change the place it reads:
    /// as in Rust, `i + { i = 5; 1 }` adds to what `i` was.
    pub(super) fn settle<'e>(
        &mut self,
        operand: Operand,
        later: impl IntoIterator<Item = &'e HirExpr>,
    ) -> Operand {
        let (Operand::Copy(place) | Operand::Move(place)) = &operand else {
            return operand;
        };
        if !self.can_change(place) || later.into_iter().all(|expr| self.is_calm(expr)) {
            return operand;
        }
        let ty = place.ty(&self.body, self.ctxt);
        let temp = self.temp(ty);
        self.assign(temp, Rvalue::Use(operand));
        Operand::Move(Place::new(temp))
    }

    /// Whether anything may write to `place` or move out of it: it is no temporary.
    fn can_change(&self, place: &Place) -> bool {
        self.body.locals[place.local.index()].name.is_some()
            || place.proj.iter().any(|proj| matches!(proj, Proj::Deref))
    }

    /// Whether a method of std that is given a `&` of a `ty` can neither write through it nor run
    /// code of the user: it is made of plain values and collections of them.
    fn is_inert(&self, ty: Ty) -> bool {
        match self.tcx().kind(ty) {
            TyKind::Bool
            | TyKind::Char
            | TyKind::Str
            | TyKind::Int(_)
            | TyKind::Uint(_)
            | TyKind::Float(_) => true,
            TyKind::Ref(_, Mutability::Not, inner)
            | TyKind::Array(inner, _)
            | TyKind::Slice(inner) => self.is_inert(inner),
            TyKind::Tuple(items) => items.iter().all(|&item| self.is_inert(item)),
            TyKind::Adt(id, ref substs) => {
                shiba_typeck::in_std(self.ctxt, id)
                    && shiba_typeck::frozen(self.ctxt, ty)
                    && (substs.0.iter())
                        .all(|arg| matches!(arg, GenericArg::Ty(ty) if self.is_inert(*ty)))
            }
            _ => false,
        }
    }

    /// Whether `expr`, which calls `def` with `operands`, only reads: `def` is std's, takes inert
    /// values by `&`, or numbers, and gives an inert one, which `parse::<User>()` does not.
    fn only_reads(&self, expr: &HirExpr, def: DefId, operands: &[&HirExpr]) -> bool {
        let by_value = |ty: Ty| {
            !matches!(
                self.tcx().kind_ref(ty),
                TyKind::Ref(_, Mutability::Not, _)
                    | TyKind::Int(_)
                    | TyKind::Uint(_)
                    | TyKind::Float(_)
                    | TyKind::Bool
                    | TyKind::Char
            )
        };
        shiba_typeck::in_std(self.ctxt, def)
            && self.is_inert(self.ty_of(expr))
            && (self.ctxt.fn_sig(def)).is_some_and(|sig| !sig.inputs.iter().any(|&ty| by_value(ty)))
            && (operands.iter())
                .all(|operand| self.is_inert(self.ty_of(operand)) && self.is_calm(operand))
    }

    /// Whether evaluating `expr` only reads, as far as its form tells.
    pub(super) fn is_calm(&self, expr: &HirExpr) -> bool {
        match &expr.kind {
            ExprKind::MethodCall(receiver, _, _, args) => {
                let operands: Vec<&HirExpr> = std::iter::once(&**receiver).chain(args).collect();
                (self.method_resolution(expr))
                    .is_some_and(|resolution| self.only_reads(expr, resolution.def, &operands))
            }
            ExprKind::Lit(_) | ExprKind::Res(..) => true,
            ExprKind::Field(inner, _)
            | ExprKind::TupleField(inner, _)
            | ExprKind::Deref(inner)
            | ExprKind::Ref(Mutability::Not, inner) => {
                self.overloaded(self.ty_of(inner)).is_none() && self.is_calm(inner)
            }
            ExprKind::Cast(inner, _) => self.is_calm(inner),
            ExprKind::Unary(_, inner) => {
                self.method_resolution(expr).is_none() && self.is_calm(inner)
            }
            ExprKind::Binary(_, left, right) | ExprKind::Index(left, right) => {
                match self.method_resolution(expr) {
                    Some(resolution) => self.only_reads(expr, resolution.def, &[left, right]),
                    None => self.is_calm(left) && self.is_calm(right),
                }
            }
            _ => false,
        }
    }

    /// An operator's operand, read through the reference it is when typeck
    /// says the operator does (`a + b` on two `&i32`).
    pub(super) fn operand_through(&mut self, expr: &HirExpr) -> Operand {
        let key = HirId::new(self.hir_owner, expr.id);
        // A place is read through, not moved (a `&mut` binding in a guard).
        if self.results.operator_derefs.contains(&key) {
            if let Some(place) = self.place(expr) {
                return self.read(place.deref());
            }
        }
        let value = self.expr(expr);
        if !self.results.operator_derefs.contains(&key) {
            return value;
        }
        let local = self.store(value, self.ty_of(expr));
        self.read(Place::new(local).deref())
    }

    /// Evaluate `left bin right` into `dest`, asserting that it cannot
    /// overflow or divide by zero.
    pub(super) fn arith(&mut self, bin: BinOp, left: Operand, right: Operand, ty: Ty, dest: Place) {
        let integer = matches!(self.tcx().kind_ref(ty), TyKind::Int(_) | TyKind::Uint(_));
        if integer && bin.is_checkable() {
            let pair = self
                .tcx()
                .intern(TyKind::Tuple(vec![ty, self.tcx().bool()]));
            let temp = self.temp(pair);
            self.assign(temp, Rvalue::CheckedBinOp(bin, left, right));
            let overflow = self.temp(self.tcx().bool());
            self.assign(
                overflow,
                Rvalue::Use(Operand::Move(Place::new(temp).field(1))),
            );
            let next = self.new_block();
            self.terminate(Terminator::Assert {
                cond: Operand::Move(Place::new(overflow)),
                expected: false,
                code: "P0002",
                index: None,
                next,
            });
            self.start(next);
            self.assign(dest, Rvalue::Use(Operand::Move(Place::new(temp).field(0))));
            return;
        }
        // A constant divisor other than 0 and -1 needs no checks.
        let constant = match &right {
            Operand::Const(Const {
                kind: ConstKind::Int(value),
                ..
            }) => Some(*value),
            _ => None,
        };
        let minus_one = self
            .int_min(ty)
            .map(|min| min.wrapping_shl(1).wrapping_sub(1));
        if integer
            && matches!(bin, BinOp::Div | BinOp::Rem)
            && constant.is_some_and(|value| value != 0 && Some(value) != minus_one)
        {
            self.assign(dest, Rvalue::BinOp(bin, left, right));
            return;
        }
        if integer && matches!(bin, BinOp::Div | BinOp::Rem) {
            let right = self.store(right, ty);
            let zero = Operand::Const(Const::int(ty, 0));
            let nonzero = self.temp(self.tcx().bool());
            self.assign(
                nonzero,
                Rvalue::BinOp(BinOp::Ne, Operand::Copy(Place::new(right)), zero),
            );
            let next = self.new_block();
            self.terminate(Terminator::Assert {
                cond: Operand::Move(Place::new(nonzero)),
                expected: true,
                code: "P0004",
                index: None,
                next,
            });
            self.start(next);
            // `MIN / -1` and `MIN % -1` overflow (SPEC §5.2).
            let left = match self.int_min(ty) {
                Some(min) => {
                    let left = self.store(left, ty);
                    let is_min = self.temp(self.tcx().bool());
                    let low = Operand::Const(Const::int(ty, min));
                    self.assign(
                        is_min,
                        Rvalue::BinOp(BinOp::Eq, Operand::Copy(Place::new(left)), low),
                    );
                    let check = self.new_block();
                    let ok = self.new_block();
                    self.terminate(Terminator::SwitchInt(
                        Operand::Move(Place::new(is_min)),
                        vec![(1, check)],
                        ok,
                    ));
                    self.start(check);
                    let not_neg = self.temp(self.tcx().bool());
                    let minus_one =
                        Operand::Const(Const::int(ty, min.wrapping_shl(1).wrapping_sub(1)));
                    self.assign(
                        not_neg,
                        Rvalue::BinOp(BinOp::Ne, Operand::Copy(Place::new(right)), minus_one),
                    );
                    self.terminate(Terminator::Assert {
                        cond: Operand::Move(Place::new(not_neg)),
                        expected: true,
                        code: "P0002",
                        index: None,
                        next: ok,
                    });
                    self.start(ok);
                    Operand::Copy(Place::new(left))
                }
                None => left,
            };
            self.assign(
                dest,
                Rvalue::BinOp(bin, left, Operand::Copy(Place::new(right))),
            );
            return;
        }
        self.assign(dest, Rvalue::BinOp(bin, left, right));
    }

    pub(super) fn short_circuit(
        &mut self,
        op: AstBinOp,
        lhs: &HirExpr,
        rhs: &HirExpr,
        dest: Place,
    ) {
        let left = self.condition(lhs);
        let right_block = self.new_block();
        let short_block = self.new_block();
        let join = self.new_block();
        let short = self.bool_const(matches!(op, AstBinOp::Or));
        if matches!(op, AstBinOp::And) {
            self.terminate(Terminator::SwitchInt(
                left,
                vec![(1, right_block)],
                short_block,
            ));
        } else {
            self.terminate(Terminator::SwitchInt(
                left,
                vec![(1, short_block)],
                right_block,
            ));
        }
        // `terminate` ended the block, so the short-circuit result needs a
        // block of its own: an assignment here would land nowhere.
        self.start(short_block);
        self.assign(dest.clone(), Rvalue::Use(short));
        self.goto(join);
        self.start(right_block);
        let right = self.condition(rhs);
        self.assign(dest, Rvalue::Use(right));
        self.goto(join);
        self.start(join);
    }

    /// The `bool` a condition or an operand of `&&` and `||` gives, whose
    /// temporaries die with it.
    pub(super) fn condition(&mut self, expr: &HirExpr) -> Operand {
        let flag = Place::new(self.temp(self.tcx().bool()));
        self.enter_temps();
        let value = self.expr(expr);
        self.assign(flag.clone(), Rvalue::Use(value));
        self.exit_scope();
        Operand::Copy(flag)
    }

    pub(super) fn assign_op_into(
        &mut self,
        expr: &HirExpr,
        op: AssignOp,
        lhs: &HirExpr,
        rhs: &HirExpr,
        dest: Place,
    ) {
        // As in Rust, the value is evaluated before the place it is assigned
        // to, unless an operator method takes the place first.
        let resolution = self.method_resolution(expr);
        if matches!(op, AssignOp::Assign) {
            let value = self.rhs_value(rhs, lhs);
            let place = self.mut_place(lhs);
            // `x = x` moves the old value out first, and has none to drop.
            let value = match value {
                Operand::Move(from) if from.local == place.local => {
                    let ty = from.ty(&self.body, self.ctxt);
                    let old = self.temp(ty);
                    self.assign(old, Rvalue::Use(Operand::Move(from)));
                    Operand::Move(Place::new(old))
                }
                value => value,
            };
            self.assign(place, Rvalue::Use(value));
        } else {
            let in_place = resolution.as_ref().is_some_and(|resolution| {
                self.ctxt
                    .fn_sig(resolution.def)
                    .is_some_and(|sig| matches!(self.tcx().kind_ref(sig.output), TyKind::Unit))
            });
            if let (Some(resolution), true) = (&resolution, in_place) {
                // `text += more` on a `String`: `push_str(&mut text, more)`.
                let receiver = self.receiver(lhs, resolution);
                let args = vec![receiver, self.expr(rhs)];
                let unit = self.tcx().unit();
                let temp = self.temp(unit);
                self.call_method(resolution, args, Place::new(temp));
            } else if let Some(resolution) = resolution {
                let right = self.rhs_value(rhs, lhs);
                let place = self.mut_place(lhs);
                let args = vec![self.read(place.clone()), right];
                self.call_method(&resolution, args, place);
            } else {
                let Some(bin) = assign_binop(op).and_then(binop) else {
                    self.terminate(Terminator::Unreachable);
                    return;
                };
                let ty = self.ty_of(lhs);
                let key = HirId::new(self.hir_owner, rhs.id);
                if self.results.operator_derefs.contains(&key) {
                    // Rust's `AddAssign<&T>` call: `&mut` to the place, reserved
                    // while the value is evaluated, then both live at a call.
                    let place = self.mut_place(lhs);
                    let by_mut = TyKind::Ref(Region::Erased, Mutability::Mut, ty);
                    let by_mut = self.tcx().intern(by_mut);
                    let reserved = self.temp(by_mut);
                    self.assign(reserved, Rvalue::Ref(Mutability::Mut, place));
                    let value = self.expr(rhs);
                    let value = Place::new(self.store(value, self.ty_of(rhs)));
                    let mut target = Place::new(reserved);
                    // Without the call `reserved` is a plain `&mut`: stricter.
                    if let Some(both) = self.std_item(&["std", "ops"], "assigned_by_ref") {
                        let mut from = self.ty_of(rhs);
                        if let TyKind::Ref(_, _, inner) = self.tcx().kind(from) {
                            from = inner;
                        }
                        let types = vec![GenericArg::Ty(ty), GenericArg::Ty(from)];
                        let func = self.fn_item(both, &Substs::new(types));
                        let args = vec![Operand::Move(target), Operand::Copy(value.clone())];
                        target = Place::new(self.temp(by_mut));
                        self.call(func, args, target.clone());
                    }
                    let target = target.deref();
                    let left = self.read(target.clone());
                    let right = self.read(value.deref());
                    let right = self.count(bin, right, rhs, ty);
                    self.arith(bin, left, right, ty, target);
                    let value = self.unit();
                    self.assign(dest, Rvalue::Use(value));
                    return;
                }
                let right = self.rhs_value(rhs, lhs);
                let place = self.mut_place(lhs);
                let left = self.read(place.clone());
                let right = self.count(bin, right, rhs, ty);
                self.arith(bin, left, right, ty, place);
            }
        }
        let value = self.unit();
        self.assign(dest, Rvalue::Use(value));
    }

    /// The right-hand side of an assignment, read into a temporary when
    /// it is a projected place. Rust evaluates the value before the place it
    /// is assigned to; `v[0] = v[1]` reads `v[1]` before `&mut v[0]` borrows
    /// `v`, and reading it afterwards is E0802.
    pub(super) fn rhs_value(&mut self, rhs: &HirExpr, lhs: &HirExpr) -> Operand {
        let operand = self.expr(rhs);
        let operand = self.settle(operand, [lhs]);
        let projected = match &operand {
            Operand::Copy(place) | Operand::Move(place) if !place.proj.is_empty() => {
                Some(place.ty(&self.body, self.ctxt))
            }
            _ => None,
        };
        match projected {
            Some(ty) => Operand::Move(Place::new(self.store(operand, ty))),
            None => operand,
        }
    }

    // ---- aggregates -------------------------------------------------------
    pub(super) fn repeat_into(&mut self, expr: &HirExpr, value: &HirExpr, dest: Place) {
        let count = match self.tcx().kind(self.ty_of(expr)) {
            TyKind::Array(_, len) => len,
            _ => self.tcx().const_usize(0),
        };
        let operand = self.expr(value);
        let element = match operand {
            Operand::Const(_) => operand,
            other => {
                let ty = self.ty_of(value);
                let local = self.store(other, ty);
                // A repeat with a count above 0 moves the operand into
                // the array; a count of 0 keeps it in the local so the scope's
                // drop still drops it once.
                let count = self.tcx().const_value(count).unwrap_or(0);
                if count > 0 && !self.is_copy(ty) {
                    Operand::Move(Place::new(local))
                } else {
                    Operand::Copy(Place::new(local))
                }
            }
        };
        self.assign(dest, Rvalue::Repeat(element, count));
    }

    pub(super) fn struct_into(
        &mut self,
        expr: &HirExpr,
        res: &Res,
        fields: &[(shiba_ast::Ident, HirExpr)],
        base: Option<&HirExpr>,
        dest: Place,
    ) {
        let Some((adt, substs)) = self.adt_of(self.ty_of(expr)) else {
            self.terminate(Terminator::Unreachable);
            return;
        };
        let variant = self.variant_of(res).unwrap_or(0);
        let names: Vec<Symbol> = match self
            .ctxt
            .adt_def(adt)
            .and_then(|def| def.variants.get(variant as usize))
        {
            Some(data) => data.fields.iter().map(|field| field.name).collect(),
            None => Vec::new(),
        };
        // The values in the order written, then the base, as Rust does.
        let mut given: Vec<Option<Operand>> = vec![None; names.len()];
        for (at, (field, value)) in fields.iter().enumerate() {
            let value = self.expr(value);
            let later = fields[at + 1..].iter().map(|(_, value)| value);
            let value = self.settle(value, later.chain(base));
            let value = self.pin(value);
            if let Some(index) = names.iter().position(|name| *name == field.name) {
                given[index].get_or_insert(value);
            }
        }
        let base_place = base.map(|base| self.base_place(base));
        let mut operands = Vec::with_capacity(names.len());
        for (index, value) in given.into_iter().enumerate() {
            operands.push(match (value, &base_place) {
                (Some(value), _) => value,
                (None, Some(place)) => self.read(place.field(index as u32)),
                (None, None) => self.unit(),
            });
        }
        let aggregate = AggKind::Adt(adt, variant, substs);
        self.assign(dest, Rvalue::Aggregate(aggregate, operands));
    }

    pub(super) fn range_into(
        &mut self,
        expr: &HirExpr,
        start: Option<&HirExpr>,
        end: Option<&HirExpr>,
        inclusive: bool,
        dest: Place,
    ) {
        let Some((adt, substs)) = self.adt_of(self.ty_of(expr)) else {
            let value = self.unit();
            self.assign(dest, Rvalue::Use(value));
            return;
        };
        let mut operands = Vec::new();
        if let Some(start) = start {
            let start = self.expr(start);
            operands.push(self.settle(start, end));
        }
        if let Some(end) = end {
            operands.push(self.expr(end));
        }
        // `RangeInclusive::exhausted`.
        if inclusive && operands.len() == 2 {
            let ty = self.tcx().bool();
            operands.push(Operand::Const(Const::bool(ty, false)));
        }
        self.assign(
            dest,
            Rvalue::Aggregate(AggKind::Adt(adt, 0, substs), operands),
        );
    }

    /// The constant a path names: of two inherent impls' (`B::<i32>::Q`,
    /// `B::<u8>::Q`) the one typeck picked, not the one its name found.
    pub(super) fn picked_const(&self, def: shiba_hir::DefId, expr: &HirExpr) -> shiba_hir::DefId {
        let key = HirId::new(self.hir_owner, expr.id);
        let pkg = self.ctxt.pkg();
        let of_impl = |id: shiba_hir::DefId| {
            (pkg.def(id).parent).is_some_and(|parent| pkg.def(parent).kind == DefKind::Impl)
        };
        match self.results.trait_consts.get(&key) {
            Some(&(picked, _)) if of_impl(def) && of_impl(picked) => picked,
            _ => def,
        }
    }

    pub(super) fn res_into(&mut self, res: &Res, expr: &HirExpr, dest: Place) {
        let res = &match res {
            Res::Def(def) => Res::Def(self.picked_const(*def, expr)),
            res => *res,
        };
        // `T::N`: mono reads the impl's value.
        let key = HirId::new(self.hir_owner, expr.id);
        // Typeck also records an inherent const's impl arguments here, so
        // the region check can relate its lifetimes. `AssocConst` is mono's
        // trait-const form, and codegen rejects it wherever the const does not
        // evaluate to a scalar, so anything else keeps the plain paths below.
        let scalar = res.def().is_some_and(|def| self.scalar_const(def));
        if let (true, Some(_), Some((def, substs))) =
            (scalar, res.def(), self.results.trait_consts.get(&key))
        {
            let value = Operand::Const(Const {
                ty: self.ty_of(expr),
                kind: ConstKind::AssocConst(*def, substs.clone()),
                written: None,
            });
            self.assign(dest, Rvalue::Use(value));
            return;
        }
        // A tuple, struct, enum or slice constant in a mutable place: a copy.
        if let Res::Def(def) = res {
            let array = matches!(self.tcx().kind_ref(self.ty_of(expr)), TyKind::Array(..));
            let in_place = !array || self.holds_dyn(*def) || self.holds_closure(*def);
            if in_place && self.const_data(*def) {
                let place = self.const_data_place(*def, expr);
                self.assign(dest, Rvalue::Use(Operand::Copy(place)));
                return;
            }
        }
        let ty = self.ty_of(expr);
        // A function item used as a `fn` pointer: its address.
        let key = HirId::new(self.hir_owner, expr.id);
        if let Some(&reified) = self.results.reified_from.get(&key) {
            if let TyKind::FnDef(def, substs) = self.tcx().kind(reified) {
                let written = self.path_written(expr);
                let value = Operand::Const(Const {
                    ty,
                    kind: ConstKind::FnItem(def, substs),
                    written,
                });
                self.mark_user_fn(expr);
                self.assign(dest, Rvalue::Use(value));
                return;
            }
        }
        match self.tcx().kind(ty) {
            TyKind::FnDef(def, substs) => {
                let written = self.path_written(expr);
                let value = Operand::Const(Const {
                    ty,
                    kind: ConstKind::FnItem(def, substs),
                    written,
                });
                self.mark_user_fn(expr);
                self.assign(dest, Rvalue::Use(value));
            }
            TyKind::Adt(adt, substs) => {
                let variant = self.variant_of(res).unwrap_or(0);
                let aggregate = AggKind::Adt(adt, variant, substs);
                self.assign(dest, Rvalue::Aggregate(aggregate, Vec::new()));
            }
            TyKind::Array(..) => {
                if let Some(Ok(value)) = res.def().map(|id| shiba_typeck::eval_const(self.ctxt, id))
                {
                    self.const_into(&value, ty, dest);
                } else {
                    // Reported by typeck already.
                    let value = self.const_of(res, ty);
                    self.assign(dest, Rvalue::Use(value));
                }
            }
            _ => {
                let value = self.const_of(res, ty);
                self.assign(dest, Rvalue::Use(value));
            }
        }
    }

    /// A constant array, built in place element by element.
    pub(super) fn const_into(&mut self, value: &ConstValue, ty: Ty, dest: Place) {
        if let (ConstValue::Repeat(item, _), TyKind::Array(element, len)) =
            (value, self.tcx().kind(ty))
        {
            let local = self.temp(element);
            self.const_into(item, element, Place::new(local));
            let item = Operand::Copy(Place::new(local));
            self.assign(dest, Rvalue::Repeat(item, len));
            return;
        }
        let (ConstValue::Array(items), TyKind::Array(element, _)) = (value, self.tcx().kind(ty))
        else {
            let value = Operand::Const(Const {
                ty,
                kind: const_kind(value),
                written: None,
            });
            self.assign(dest, Rvalue::Use(value));
            return;
        };
        let operands = items
            .iter()
            .map(|item| {
                if let ConstValue::Array(_) | ConstValue::Repeat(..) = item {
                    let local = self.temp(element);
                    self.const_into(item, element, Place::new(local));
                    Operand::Move(Place::new(local))
                } else {
                    Operand::Const(Const {
                        ty: element,
                        kind: const_kind(item),
                        written: None,
                    })
                }
            })
            .collect();
        self.assign(dest, Rvalue::Aggregate(AggKind::Array, operands));
    }

    /// The value of a `const` item, when it is written as a literal.
    pub(super) fn const_of(&self, res: &Res, ty: Ty) -> Operand {
        let zero_sized = Operand::Const(Const {
            ty,
            kind: ConstKind::ZeroSized,
            written: None,
        });
        let Some(id) = res.def() else {
            return zero_sized;
        };
        // A const parameter's value: mono knows it.
        let data = self.ctxt.pkg().def(id);
        if data.kind == DefKind::ConstParam {
            let Some((_, index)) = self.ctxt.param_owner(id) else {
                return zero_sized;
            };
            let param = self.tcx().intern(TyKind::Param(index, data.name));
            return Operand::Const(Const {
                ty,
                kind: ConstKind::Param(param),
                written: None,
            });
        }
        let kind = match shiba_typeck::eval_declared(self.ctxt, id) {
            Ok(value) => const_kind(&value),
            // Reported by typeck already.
            Err(_) => return zero_sized,
        };
        Operand::Const(Const {
            ty,
            kind,
            written: None,
        })
    }
}
