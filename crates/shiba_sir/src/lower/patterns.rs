//! Pattern tests and bindings.

use super::{
    const_kind, is_rest_pat, AggKind, BinOp, BlockId, ByRef, CastKind, Const, ConstKind,
    ConstValue, DefKind, GenericArg, GuardBinds, HirPat, Lit, Local, LocalId, Lowerer, Mutability,
    Operand, PatKind, Place, Region, Res, Rvalue, Stmt, Substs, Terminator, Ty, TyKind, UintTy,
};

impl Lowerer<'_, '_> {
    // ---- patterns ---------------------------------------------------------

    /// Match ergonomics: a non-`&` pattern against a reference matches the
    /// referent, as typeck's peel does — every reference layer of it.
    pub(super) fn peel(&self, pat: &HirPat, place: &Place) -> Place {
        if matches!(
            pat.kind,
            PatKind::Ref(..) | PatKind::Wild | PatKind::Rest | PatKind::Bind(..) | PatKind::Or(_)
        ) {
            return place.clone();
        }
        // A `&str` constant matches the `&str` itself, as a string
        // literal does.
        if self.str_const(pat) {
            return place.clone();
        }
        // A string literal matches the `&str` itself.
        if let PatKind::Lit(Lit::Str(_) | Lit::RawStr(_)) = pat.kind {
            let mut place = place.clone();
            for _ in 0..8 {
                let ty = place.ty(&self.body, self.ctxt);
                match self.tcx().kind(ty) {
                    TyKind::Ref(_, _, inner)
                        if !matches!(self.tcx().kind_ref(inner), TyKind::Str) =>
                    {
                        place = place.deref();
                    }
                    _ => break,
                }
            }
            return place;
        }
        // A byte-string literal matches the `&[u8]` or `&[u8; N]` itself.
        if let PatKind::Lit(Lit::ByteStr(_)) = pat.kind {
            let mut place = place.clone();
            for _ in 0..8 {
                let ty = place.ty(&self.body, self.ctxt);
                match self.tcx().kind(ty) {
                    TyKind::Ref(_, _, inner)
                        if !matches!(
                            self.tcx().kind_ref(inner),
                            TyKind::Slice(_) | TyKind::Array(..)
                        ) =>
                    {
                        place = place.deref();
                    }
                    _ => break,
                }
            }
            return place;
        }
        let mut place = place.clone();
        for _ in 0..8 {
            let ty = place.ty(&self.body, self.ctxt);
            if !matches!(self.tcx().kind_ref(ty), TyKind::Ref(..)) {
                break;
            }
            place = place.deref();
        }
        place
    }

    pub(super) fn test_pattern(
        &mut self,
        pat: &HirPat,
        place: &Place,
        success: BlockId,
        failure: BlockId,
    ) {
        let place = &self.peel(pat, place);
        if self.tested.is_some() {
            let reads = match &pat.kind {
                PatKind::Lit(_) | PatKind::Range(..) | PatKind::Res(_) => true,
                PatKind::TupleStruct(..) | PatKind::Struct(..) => self.is_enum(place),
                PatKind::Slice(_) => {
                    let ty = place.ty(&self.body, self.ctxt);
                    matches!(self.tcx().kind_ref(ty), TyKind::Slice(_))
                }
                _ => false,
            };
            if let (true, Some(tested)) = (reads, &mut self.tested) {
                tested.push(place.clone());
            }
        }
        match &pat.kind {
            PatKind::Wild | PatKind::Rest => self.goto(success),
            PatKind::Bind(_, _, _, sub) => match sub {
                Some(sub) => self.test_pattern(sub, place, success, failure),
                None => self.goto(success),
            },
            PatKind::Lit(lit @ (Lit::Str(_) | Lit::RawStr(_))) => {
                let ty = place.ty(&self.body, self.ctxt);
                // A `String` place compares its text, borrowed.
                let string = matches!(self.tcx().kind(ty), TyKind::Adt(id, _) if self.ctxt.lang_name(id) == Some("String"));
                let (value, constant, equal) = if string {
                    let str_ref = self.tcx().intern(TyKind::Ref(
                        Region::Erased,
                        Mutability::Not,
                        self.tcx().str(),
                    ));
                    let string_ref =
                        self.tcx()
                            .intern(TyKind::Ref(Region::Erased, Mutability::Not, ty));
                    let temp = self.temp(string_ref);
                    self.assign(temp, Rvalue::Ref(Mutability::Not, place.clone()));
                    (
                        Operand::Move(Place::new(temp)),
                        self.literal(lit, str_ref),
                        self.std_item(&["std", "string"], "string_equal_str"),
                    )
                } else {
                    let value = self.read(place.clone());
                    let constant = self.literal(lit, ty);
                    (
                        value,
                        constant,
                        self.std_item(&["std", "slice"], "str_equal"),
                    )
                };
                let Some(equal) = equal else {
                    self.goto(failure);
                    return;
                };
                let func = self.fn_item(equal, &Substs::empty());
                let result = self.temp(self.tcx().bool());
                self.call(func, vec![value, constant], Place::new(result));
                self.terminate(Terminator::SwitchInt(
                    Operand::Move(Place::new(result)),
                    vec![(1, success)],
                    failure,
                ));
            }
            PatKind::Lit(lit @ Lit::ByteStr(_)) => {
                let ty = place.ty(&self.body, self.ctxt);
                let mut value = self.read(place.clone());
                let byte = self.tcx().uint(UintTy::U8);
                let slice = self.tcx().intern(TyKind::Slice(byte));
                let slice = self
                    .tcx()
                    .intern(TyKind::Ref(Region::Erased, Mutability::Not, slice));
                // `&[u8; N]` compares as a slice.
                if !matches!(self.tcx().kind(ty), TyKind::Ref(_, _, inner) if matches!(self.tcx().kind(inner), TyKind::Slice(_)))
                {
                    let temp = self.temp(slice);
                    self.assign(temp, Rvalue::Cast(CastKind::Unsize, value, slice));
                    value = Operand::Move(Place::new(temp));
                }
                let constant = self.literal(lit, slice);
                let Some(equal) = self.std_item(&["std", "slice"], "bytes_equal") else {
                    self.goto(failure);
                    return;
                };
                let func = self.fn_item(equal, &Substs::empty());
                let result = self.temp(self.tcx().bool());
                self.call(func, vec![value, constant], Place::new(result));
                self.terminate(Terminator::SwitchInt(
                    Operand::Move(Place::new(result)),
                    vec![(1, success)],
                    failure,
                ));
            }
            PatKind::Lit(lit) => {
                let ty = place.ty(&self.body, self.ctxt);
                let value = self.read(place.clone());
                let constant = self.literal(lit, ty);
                self.test_equal(value, constant, success, failure);
            }
            PatKind::Range(start, end, inclusive) => {
                let ty = place.ty(&self.body, self.ctxt);
                let open = |bound: &HirPat| matches!(bound.kind, PatKind::Wild);
                if !open(start) {
                    let value = self.read(place.clone());
                    let low = self.range_bound(start, ty);
                    let above = self.temp(self.tcx().bool());
                    self.assign(above, Rvalue::BinOp(BinOp::Ge, value, low));
                    let mid = if open(end) { success } else { self.new_block() };
                    self.terminate(Terminator::SwitchInt(
                        Operand::Move(Place::new(above)),
                        vec![(1, mid)],
                        failure,
                    ));
                    if open(end) {
                        return;
                    }
                    self.start(mid);
                }
                let high = self.range_bound(end, ty);
                let value = self.read(place.clone());
                let op = if *inclusive { BinOp::Le } else { BinOp::Lt };
                let below = self.temp(self.tcx().bool());
                self.assign(below, Rvalue::BinOp(op, value, high));
                self.terminate(Terminator::SwitchInt(
                    Operand::Move(Place::new(below)),
                    vec![(1, success)],
                    failure,
                ));
            }
            PatKind::Res(res)
                if res.def().is_some_and(|id| {
                    matches!(
                        self.ctxt.pkg().def(id).kind,
                        DefKind::Const | DefKind::AssocConst
                    )
                }) =>
            {
                let value = res
                    .def()
                    .map(|id| shiba_typeck::eval_declared(self.ctxt, id));
                // A `&str` constant compares as a string literal does.
                if let Some(Ok(value @ ConstValue::Str(_))) = value {
                    self.test_str_const(&value, place, success, failure);
                    return;
                }
                if let Some(Ok(value @ ConstValue::Adt(..))) = value {
                    self.test_const(&value, place, success, failure);
                    return;
                }
                let ty = place.ty(&self.body, self.ctxt);
                let value = self.read(place.clone());
                let constant = self.const_of(res, ty);
                self.test_equal(value, constant, success, failure);
            }
            PatKind::Res(res) => {
                let variant = self.variant_of(res).unwrap_or(0);
                if self.is_enum(place) {
                    self.test_discriminant(place, variant, success, failure);
                } else {
                    self.goto(success);
                }
            }
            PatKind::TupleStruct(res, pats) => {
                let variant = self.variant_of(res).unwrap_or(0);
                let base = self.narrow(place, variant, failure);
                let fields = self.positional(pats, &base, variant);
                self.test_fields(&fields, &base, success, failure);
            }
            PatKind::Struct(res, fields, _) => {
                let variant = self.enum_variant(place, res).unwrap_or(0);
                let base = self.narrow(place, variant, failure);
                let mut sub = Vec::with_capacity(fields.len());
                for (name, pat) in fields {
                    if let Some(index) = self.field_index(&base, variant, name.name) {
                        sub.push((index, pat));
                    }
                }
                self.test_fields(&sub, &base, success, failure);
            }
            PatKind::Tuple(pats) => {
                let fields = self.positional(pats, place, 0);
                self.test_fields(&fields, place, success, failure);
            }
            PatKind::Slice(pats) => {
                let index_ty = self.tcx().uint(UintTy::Usize);
                let len = self.temp(index_ty);
                self.assign(len, Rvalue::Len(place.clone()));
                let rest = pats.iter().any(is_rest_pat);
                let fixed = pats.len() - usize::from(rest);
                let mid = self.new_block();
                if rest {
                    // `[a, .., z]` needs at least its fixed elements.
                    let enough = self.temp(self.tcx().bool());
                    let fixed = Operand::Const(Const::int(index_ty, fixed as u128));
                    self.assign(
                        enough,
                        Rvalue::BinOp(BinOp::Ge, Operand::Copy(Place::new(len)), fixed),
                    );
                    self.terminate(Terminator::SwitchInt(
                        Operand::Move(Place::new(enough)),
                        vec![(1, mid)],
                        failure,
                    ));
                } else {
                    self.terminate(Terminator::SwitchInt(
                        Operand::Copy(Place::new(len)),
                        vec![(fixed as u128, mid)],
                        failure,
                    ));
                }
                self.start(mid);
                let mut current = mid;
                for (index, pat) in pats.iter().enumerate() {
                    let next = if index + 1 == pats.len() {
                        success
                    } else {
                        self.new_block()
                    };
                    self.start(current);
                    if is_rest_pat(pat) {
                        self.goto(next);
                        current = next;
                        continue;
                    }
                    let element = self.slice_element(place, pats, index, Some(len));
                    self.test_pattern(pat, &element, next, failure);
                    current = next;
                }
                if pats.is_empty() {
                    self.start(current);
                    self.goto(success);
                }
            }
            PatKind::Ref(_, inner) => {
                let base = place.deref();
                self.test_pattern(inner, &base, success, failure);
            }
            PatKind::Or(pats) => {
                if pats.is_empty() {
                    self.goto(failure);
                    return;
                }
                let mut current = self.here();
                for (index, pat) in pats.iter().enumerate() {
                    let next = if index + 1 == pats.len() {
                        failure
                    } else {
                        self.new_block()
                    };
                    self.start(current);
                    self.test_pattern(pat, place, success, next);
                    current = next;
                }
            }
        }
    }

    /// The element of `place` that `pats[index]` matches: counted from the
    /// start before a `..`, and from the end after it.
    pub(super) fn slice_element(
        &mut self,
        place: &Place,
        pats: &[HirPat],
        index: usize,
        len: Option<Local>,
    ) -> Place {
        let after_rest = pats[..index].iter().any(is_rest_pat);
        if !after_rest {
            return place.const_index(index as u64);
        }
        // An array's length is known: count back from it.
        let place_ty = place.ty(&self.body, self.ctxt);
        if let TyKind::Array(_, len) = self.tcx().kind(place_ty) {
            if let Some(len) = self.tcx().const_value(len) {
                return place.const_index(len - (pats.len() - index) as u64);
            }
        }
        let index_ty = self.tcx().uint(UintTy::Usize);
        let len = if let Some(len) = len {
            len
        } else {
            let len = self.temp(index_ty);
            self.assign(len, Rvalue::Len(place.clone()));
            len
        };
        let back = Operand::Const(Const::int(index_ty, (pats.len() - index) as u128));
        let at = self.temp(index_ty);
        self.assign(
            at,
            Rvalue::BinOp(BinOp::Sub, Operand::Copy(Place::new(len)), back),
        );
        place.index(at)
    }

    /// Bind `name @ ..` at `index` of a slice pattern of `count` items: the
    /// elements of `place` the `..` skips, as typeck typed them (`[T; M]`,
    /// `&[T; M]` or `&[T]`, `mut` as the pattern's mode).
    pub(super) fn bind_rest(&mut self, pat: &HirPat, place: &Place, index: usize, count: usize) {
        let PatKind::Bind(_, _, id, _) = &pat.kind else {
            return;
        };
        let ty = self.local_ty(*id);
        let local = self.binding_local(*id);
        let span = std::mem::replace(&mut self.span, pat.span);
        match self.tcx().kind(ty) {
            // By value: the skipped elements, moved out one by one.
            TyKind::Array(_, len) => {
                let len = self.tcx().const_value(len).unwrap_or(0);
                let elements = (0..len)
                    .map(|at| self.read(place.const_index(index as u64 + at)))
                    .collect();
                self.assign(
                    Place::new(local),
                    Rvalue::Aggregate(AggKind::Array, elements),
                );
            }
            TyKind::Ref(_, mutability, target) => {
                let elem = match self.tcx().kind(target) {
                    TyKind::Array(elem, _) | TyKind::Slice(elem) => elem,
                    _ => {
                        self.span = span;
                        return;
                    }
                };
                let slice_ty = self.tcx().intern(TyKind::Slice(elem));
                let slice_ref =
                    self.tcx()
                        .intern(TyKind::Ref(Region::Erased, mutability, slice_ty));
                let range = self.slice_range(place, mutability, slice_ref, elem, index, count);
                // A subarray is the same address as its slice.
                let rvalue = if matches!(self.tcx().kind_ref(target), TyKind::Array(..)) {
                    Rvalue::Cast(CastKind::PtrToPtr, Operand::Move(Place::new(range)), ty)
                } else {
                    Rvalue::Use(Operand::Move(Place::new(range)))
                };
                self.assign(Place::new(local), rvalue);
            }
            _ => {}
        }
        self.span = span;
    }

    /// `&place[index..len - (count - index - 1)]` as a `slice_ref`.
    pub(super) fn slice_range(
        &mut self,
        place: &Place,
        mutability: Mutability,
        slice_ref: Ty,
        elem: Ty,
        index: usize,
        count: usize,
    ) -> Local {
        let range = self.temp(slice_ref);
        let name = match mutability {
            Mutability::Not => "slice_range",
            Mutability::Mut => "slice_range_mut",
        };
        let Some(def) = self.std_item(&["std", "intrinsics"], name) else {
            return range;
        };
        let index_ty = self.tcx().uint(UintTy::Usize);
        let len = self.temp(index_ty);
        self.assign(len, Rvalue::Len(place.clone()));
        let place_ty = place.ty(&self.body, self.ctxt);
        let borrowed = self
            .tcx()
            .intern(TyKind::Ref(Region::Erased, mutability, place_ty));
        let mut whole = self.temp(borrowed);
        self.assign(whole, Rvalue::Ref(mutability, place.clone()));
        if matches!(self.tcx().kind_ref(place_ty), TyKind::Array(..)) {
            let unsized_ = self.temp(slice_ref);
            let cast = Rvalue::Cast(
                CastKind::Unsize,
                Operand::Move(Place::new(whole)),
                slice_ref,
            );
            self.assign(unsized_, cast);
            whole = unsized_;
        }
        let after = Operand::Const(Const::int(index_ty, (count - index - 1) as u128));
        let end = self.temp(index_ty);
        self.assign(
            end,
            Rvalue::BinOp(BinOp::Sub, Operand::Copy(Place::new(len)), after),
        );
        let substs = Substs::new(vec![GenericArg::Ty(elem)]);
        let func = self.fn_item(def, &substs);
        let args = vec![
            Operand::Move(Place::new(whole)),
            Operand::Const(Const::int(index_ty, index as u128)),
            Operand::Move(Place::new(end)),
        ];
        self.call(func, args, Place::new(range));
        range
    }

    pub(super) fn test_fields(
        &mut self,
        fields: &[(u32, &HirPat)],
        place: &Place,
        success: BlockId,
        failure: BlockId,
    ) {
        if fields.is_empty() {
            self.goto(success);
            return;
        }
        let mut current = self.here();
        for (index, (field, pat)) in fields.iter().enumerate() {
            let next = if index + 1 == fields.len() {
                success
            } else {
                self.new_block()
            };
            self.start(current);
            self.test_pattern(pat, &place.field(*field), next, failure);
            current = next;
        }
    }

    /// Test that `place` holds the tuple, struct or enum constant `value`,
    /// variant and field by field.
    pub(super) fn test_const(
        &mut self,
        value: &ConstValue,
        place: &Place,
        success: BlockId,
        failure: BlockId,
    ) {
        let ty = place.ty(&self.body, self.ctxt);
        match value {
            ConstValue::Adt(variant, fields) => {
                let base = self.narrow(place, *variant, failure);
                if fields.is_empty() {
                    self.goto(success);
                    return;
                }
                let mut current = self.here();
                for (index, field) in fields.iter().enumerate() {
                    let next = if index + 1 == fields.len() {
                        success
                    } else {
                        self.new_block()
                    };
                    self.start(current);
                    self.test_const(field, &base.field(index as u32), next, failure);
                    current = next;
                }
            }
            ConstValue::Str(_) => {
                let read = self.read(place.clone());
                let constant = Operand::Const(Const {
                    ty,
                    kind: const_kind(value),
                    written: None,
                });
                let Some(equal) = self.std_item(&["std", "slice"], "str_equal") else {
                    self.goto(failure);
                    return;
                };
                let func = self.fn_item(equal, &Substs::empty());
                let result = self.temp(self.tcx().bool());
                self.call(func, vec![read, constant], Place::new(result));
                self.terminate(Terminator::SwitchInt(
                    Operand::Move(Place::new(result)),
                    vec![(1, success)],
                    failure,
                ));
            }
            _ => {
                let read = self.read(place.clone());
                let constant = Operand::Const(Const {
                    ty,
                    kind: const_kind(value),
                    written: None,
                });
                self.test_equal(read, constant, success, failure);
            }
        }
    }

    pub(super) fn test_equal(
        &mut self,
        value: Operand,
        constant: Operand,
        success: BlockId,
        failure: BlockId,
    ) {
        let equal = self.temp(self.tcx().bool());
        self.assign(equal, Rvalue::BinOp(BinOp::Eq, value, constant));
        self.terminate(Terminator::SwitchInt(
            Operand::Move(Place::new(equal)),
            vec![(1, success)],
            failure,
        ));
    }

    /// Whether `pat` is a constant whose value is a string.
    pub(super) fn str_const(&self, pat: &HirPat) -> bool {
        let PatKind::Res(res) = &pat.kind else {
            return false;
        };
        res.def().is_some_and(|id| {
            matches!(
                self.ctxt.pkg().def(id).kind,
                DefKind::Const | DefKind::AssocConst
            ) && matches!(
                shiba_typeck::eval_declared(self.ctxt, id),
                Ok(ConstValue::Str(_))
            )
        })
    }

    /// Compare `place`'s text with a `&str` constant's, through the same
    /// `str_equal` a string literal pattern uses.
    pub(super) fn test_str_const(
        &mut self,
        value: &ConstValue,
        place: &Place,
        success: BlockId,
        failure: BlockId,
    ) {
        let ConstValue::Str(text) = value else {
            self.goto(failure);
            return;
        };
        let ty = place.ty(&self.body, self.ctxt);
        let str_ref = self.tcx().intern(TyKind::Ref(
            Region::Erased,
            Mutability::Not,
            self.tcx().str(),
        ));
        let (read, constant) = if matches!(self.tcx().kind(ty), TyKind::Ref(_, _, inner) if matches!(self.tcx().kind(inner), TyKind::Str))
        {
            (
                self.read(place.clone()),
                Operand::Const(Const {
                    ty,
                    kind: ConstKind::Str(*text),
                    written: None,
                }),
            )
        } else {
            // A `String` place compares its text, borrowed.
            let string_ref = self
                .tcx()
                .intern(TyKind::Ref(Region::Erased, Mutability::Not, ty));
            let temp = self.temp(string_ref);
            self.assign(temp, Rvalue::Ref(Mutability::Not, place.clone()));
            let borrowed = self.temp(str_ref);
            self.assign(
                borrowed,
                Rvalue::Cast(CastKind::Unsize, Operand::Move(Place::new(temp)), str_ref),
            );
            (
                Operand::Move(Place::new(borrowed)),
                Operand::Const(Const {
                    ty: str_ref,
                    kind: ConstKind::Str(*text),
                    written: None,
                }),
            )
        };
        let Some(equal) = self.std_item(&["std", "slice"], "str_equal") else {
            self.goto(failure);
            return;
        };
        let func = self.fn_item(equal, &Substs::empty());
        let result = self.temp(self.tcx().bool());
        self.call(func, vec![read, constant], Place::new(result));
        self.terminate(Terminator::SwitchInt(
            Operand::Move(Place::new(result)),
            vec![(1, success)],
            failure,
        ));
    }

    pub(super) fn test_discriminant(
        &mut self,
        place: &Place,
        variant: u32,
        success: BlockId,
        failure: BlockId,
    ) {
        let ty = place.ty(&self.body, self.ctxt);
        let (tag_ty, test) = self.ctxt.tag_test(ty, variant as usize);
        let tag = self.temp(tag_ty);
        self.assign(tag, Rvalue::Discriminant(place.clone()));
        self.terminate(Terminator::SwitchInt(
            Operand::Move(Place::new(tag)),
            vec![(test, success)],
            failure,
        ));
    }

    /// Test that `place` holds variant `variant`, and project into it.
    pub(super) fn narrow(&mut self, place: &Place, variant: u32, failure: BlockId) -> Place {
        if !self.is_enum(place) {
            return place.clone();
        }
        let mid = self.new_block();
        self.test_discriminant(place, variant, mid, failure);
        self.start(mid);
        place.downcast(variant)
    }

    pub(super) fn is_enum(&self, place: &Place) -> bool {
        let ty = place.ty(&self.body, self.ctxt);
        let Some((adt, _)) = self.adt_of(ty) else {
            return false;
        };
        self.ctxt
            .adt_def(adt)
            .is_some_and(|def| def.variants.len() > 1)
    }

    pub(super) fn enum_variant(&self, place: &Place, res: &Res) -> Option<u32> {
        if !self.is_enum(place) {
            return None;
        }
        self.variant_of(res)
    }

    /// The index of the variant `res` names, if it names one.
    pub(super) fn variant_of(&self, res: &Res) -> Option<u32> {
        let Res::Def(id) = res else {
            return None;
        };
        let pkg = self.ctxt.pkg();
        let data = pkg.def(*id);
        if data.kind != DefKind::Variant {
            return None;
        }
        let parent = data.parent?;
        let adt = self.ctxt.adt_def(parent)?;
        let index = adt.variants.iter().position(|v| v.name == data.name)?;
        Some(index as u32)
    }

    pub(super) fn bind_pattern(&mut self, pat: &HirPat, place: &Place) {
        let outer = self.enter_pattern(pat);
        self.bind_pat(pat, place);
        self.enter_pattern_state(outer);
    }

    /// The local a pattern binding lives in, made live. Every
    /// alternative's binding of a name is one local.
    pub(super) fn binding_local(&mut self, id: LocalId) -> Local {
        let data = self.hir.local(id).clone();
        let shared = data
            .name
            .and_then(|name| self.pat_locals.get(&name).copied());
        let local = shared.unwrap_or_else(|| {
            let ty = self.local_ty(id);
            let local = self.declare(ty, data.mutable, data.name, data.span);
            self.scoped(local);
            if let Some(name) = data.name {
                self.pat_locals.insert(name, local);
            }
            local
        });
        self.push(Stmt::StorageLive(local));
        for id in self.same_binding(id) {
            self.locals.insert(id, local);
        }
        local
    }

    pub(super) fn bind_pat(&mut self, pat: &HirPat, place: &Place) {
        let place = &self.peel(pat, place);
        match &pat.kind {
            PatKind::Bind(by_ref, _, id, sub) => {
                let ty = self.local_ty(*id);
                let local = self.binding_local(*id);
                let place_ty = place.ty(&self.body, self.ctxt);
                // A move into the binding is reported at the pattern.
                let span = std::mem::replace(&mut self.span, pat.span);
                // `ref`, or a binding under a peeled reference, borrows the place.
                match self.tcx().kind(ty) {
                    TyKind::Ref(_, mutability, inner)
                        if matches!(by_ref, ByRef::Yes(_))
                            || self.same_ty(inner, place_ty)
                            || !matches!(self.tcx().kind_ref(place_ty), TyKind::Ref(..)) =>
                    {
                        self.assign(Place::new(local), Rvalue::Ref(mutability, place.clone()));
                        if let (Some(binds @ GuardBinds { strict: true, .. }), Mutability::Mut) =
                            (&mut self.guard_binds, mutability)
                        {
                            binds.ref_muts.push((*id, local, place.clone()));
                        }
                    }
                    _ => {
                        let value = self.read(place.clone());
                        // A copy waits for a match guard too, as Rust's.
                        let waits = match (&self.guard_binds, &value) {
                            (Some(_), Operand::Move(_)) => true,
                            (Some(binds), Operand::Copy(_)) => binds.strict,
                            _ => false,
                        };
                        if let (true, Some(binds)) = (waits, &mut self.guard_binds) {
                            binds.values.push((*id, local, value, pat.span));
                        } else {
                            self.assign(Place::new(local), Rvalue::Use(value));
                        }
                    }
                }
                self.span = span;
                if let Some(sub) = sub {
                    self.bind_pat(sub, place);
                }
            }
            PatKind::TupleStruct(res, pats) => {
                let variant = self.variant_of(res).unwrap_or(0);
                let base = if self.is_enum(place) {
                    place.downcast(variant)
                } else {
                    place.clone()
                };
                for (index, pat) in self.positional(pats, &base, variant) {
                    self.bind_pat(pat, &base.field(index));
                }
            }
            PatKind::Struct(res, fields, _) => {
                let variant = self.enum_variant(place, res).unwrap_or(0);
                let base = if self.is_enum(place) {
                    place.downcast(variant)
                } else {
                    place.clone()
                };
                for (name, pat) in fields {
                    if let Some(index) = self.field_index(&base, variant, name.name) {
                        self.bind_pat(pat, &base.field(index));
                    }
                }
            }
            PatKind::Tuple(pats) => {
                for (index, pat) in self.positional(pats, place, 0) {
                    self.bind_pat(pat, &place.field(index));
                }
            }
            PatKind::Slice(pats) => {
                for (index, pat) in pats.iter().enumerate() {
                    if is_rest_pat(pat) {
                        self.bind_rest(pat, place, index, pats.len());
                        continue;
                    }
                    let element = self.slice_element(place, pats, index, None);
                    self.bind_pat(pat, &element);
                }
            }
            PatKind::Ref(_, inner) => {
                let base = place.deref();
                self.bind_pat(inner, &base);
            }
            // Bind from the first alternative that matches. A guarded
            // arm's alternatives were split before (`match_into`).
            PatKind::Or(pats) => {
                let Some((last, init)) = pats.split_last().filter(|_| pat.binds()) else {
                    return;
                };
                let join = self.new_block();
                for alt in init {
                    let pass = self.new_block();
                    let other = self.new_block();
                    self.test_pattern(alt, place, pass, other);
                    self.start(pass);
                    self.bind_pat(alt, place);
                    self.goto(join);
                    self.start(other);
                }
                self.bind_pat(last, place);
                self.goto(join);
                self.start(join);
            }
            PatKind::Wild
            | PatKind::Lit(_)
            | PatKind::Range(..)
            | PatKind::Res(_)
            | PatKind::Rest => {}
        }
    }
}
