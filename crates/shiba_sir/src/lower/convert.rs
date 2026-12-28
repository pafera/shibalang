//! `?`, casts, references and closures.

use super::{
    collect_block_locals, push_children, AggKind, CapturePlace, CastKind, ClosureKind,
    ClosureParam, Const, ConstKind, ConstValue, DefId, DefKind, ExprKind, GenericArg, HirBlock,
    HirExpr, HirId, Local, LocalId, Lowerer, Mutability, Operand, Place, Promoted, Region, Res,
    Rvalue, Stmt, Substs, Terminator, Ty, TyKind, UintTy,
};

impl Lowerer<'_, '_> {
    // ---- conversions ------------------------------------------------------

    pub(super) fn try_into(&mut self, inner: &HirExpr, dest: Place) {
        let inner_ty = self.ty_of(inner);
        let Some((source, source_substs)) = self.adt_of(inner_ty) else {
            self.terminate(Terminator::Unreachable);
            return;
        };
        let is_result = self.tcx().def_name(source).as_str() == "Result";
        // `ControlFlow` is declared `Continue`, `Break`.
        let is_flow = self.ctxt.is_lang(source, "ControlFlow");
        let (ok, bad) = if is_result || is_flow { (0, 1) } else { (1, 0) };
        let value = self.expr(inner);
        let local = self.store(value, inner_ty);
        let place = Place::new(local);
        let tag = self.temp(self.tcx().uint(UintTy::Usize));
        self.assign(tag, Rvalue::Discriminant(place.clone()));
        let ok_block = self.new_block();
        let bad_block = self.new_block();
        let join = self.new_block();
        self.terminate(Terminator::SwitchInt(
            Operand::Move(Place::new(tag)),
            vec![(bad, bad_block)],
            ok_block,
        ));
        self.start(ok_block);
        let payload = self.read(place.downcast(ok).field(0));
        self.assign(dest, Rvalue::Use(payload));
        self.goto(join);
        self.start(bad_block);
        let ret = self.body.local(Local::RETURN).ty;
        // A function whose own type is neither `Result` nor `Option` ends the
        // chain through `FromResidual`: `R::from_residual(error)`.
        let target = self.adt_of(ret);
        let known = match target {
            Some((id, _)) => matches!(self.tcx().def_name(id).as_str(), "Result" | "Option"),
            None => false,
        };
        let source_err = source_substs.ty(1).unwrap_or_else(|| self.error());
        let converted = if is_result
            && !matches!(target, Some((id, _)) if self.tcx().def_name(id).as_str() == "Result")
            && self.same_ty(source_err, ret)
        {
            // Identity: the error is the function's own type.
            self.read(place.downcast(1).field(0))
        } else if let (true, Some((target_adt, target_substs))) = (is_flow, target.clone()) {
            let payload = self.read(place.downcast(1).field(0));
            let result = self.temp(ret);
            let aggregate = AggKind::Adt(target_adt, 1, target_substs);
            self.assign(result, Rvalue::Aggregate(aggregate, vec![payload]));
            Operand::Move(Place::new(result))
        } else if known {
            match target {
                // `None` has no payload: build the target's own `None`.
                Some((target_adt, target_substs)) if !is_result => {
                    let result = self.temp(ret);
                    let aggregate = AggKind::Adt(target_adt, 0, target_substs);
                    self.assign(result, Rvalue::Aggregate(aggregate, Vec::new()));
                    Operand::Move(Place::new(result))
                }
                Some((target_adt, target_substs)) => {
                    let payload = self.read(place.downcast(1).field(0));
                    let source_err = source_substs.ty(1).unwrap_or_else(|| self.error());
                    let target_err = target_substs.ty(1).unwrap_or_else(|| self.error());
                    // Lifetimes aside: `&'static str` into `&str` converts nothing.
                    let value = if self.same_ty(target_err, source_err) {
                        payload
                    } else {
                        self.convert(payload, source_err, target_err)
                    };
                    let result = self.temp(ret);
                    let aggregate = AggKind::Adt(target_adt, 1, target_substs);
                    self.assign(result, Rvalue::Aggregate(aggregate, vec![value]));
                    Operand::Move(Place::new(result))
                }
                None => {
                    self.terminate(Terminator::Unreachable);
                    self.start(join);
                    return;
                }
            }
        } else {
            if !is_result {
                self.terminate(Terminator::Unreachable);
                self.start(join);
                return;
            }
            let payload = self.read(place.downcast(1).field(0));
            let error = source_substs.ty(1).unwrap_or_else(|| self.error());
            let Some(value) = self.residual(payload, error, ret) else {
                self.terminate(Terminator::Unreachable);
                self.start(join);
                return;
            };
            value
        };
        self.assign(Place::new(Local::RETURN), Rvalue::Use(converted));
        self.unwind(0);
        self.terminate(Terminator::Return);
        self.start(join);
    }

    /// `R::from_residual(error)`: what `?` returns when the function's own
    /// type is not `Result`.
    pub(super) fn residual(&mut self, error: Operand, error_ty: Ty, target: Ty) -> Option<Operand> {
        let trait_ = self.std_item(&["std", "ops"], "FromResidual")?;
        let def = self.trait_fn(trait_, "from_residual")?;
        // `FromResidual<E>`'s `Self` follows its declared parameter, as
        // `From<T>`'s does.
        let substs = Substs::new(vec![GenericArg::Ty(error_ty), GenericArg::Ty(target)]);
        let local = self.temp(target);
        let func = self.fn_item(def, &substs);
        self.call(func, vec![error], Place::new(local));
        Some(Operand::Move(Place::new(local)))
    }

    /// Convert an error value with `From::from`; mono picks the impl.
    pub(super) fn convert(&mut self, value: Operand, source: Ty, target: Ty) -> Operand {
        let Some(trait_) = self.std_item(&["std", "convert"], "From") else {
            return value;
        };
        let Some(def) = self.trait_fn(trait_, "from") else {
            return value;
        };
        // `From<T>`'s `Self` follows its declared parameter.
        let substs = Substs::new(vec![GenericArg::Ty(source), GenericArg::Ty(target)]);
        let local = self.temp(target);
        let func = self.fn_item(def, &substs);
        self.call(func, vec![value], Place::new(local));
        Operand::Move(Place::new(local))
    }

    pub(super) fn cast_into(&mut self, expr: &HirExpr, inner: &HirExpr, dest: Place) {
        let target = self.ty_of(expr);
        // Typeck coerced `inner` to the pointer.
        if matches!(self.tcx().kind_ref(target), TyKind::FnPtr(..)) {
            assert!(
                matches!(
                    self.tcx().kind_ref(self.ty_of(inner)),
                    TyKind::FnPtr(..) | TyKind::Never | TyKind::Error
                ),
                "a cast to a `fn` pointer typeck did not coerce"
            );
            self.expr_into(inner, dest);
            return;
        }
        let source = self.ty_of(inner);
        // `&mut` as a raw pointer reborrows; it does not move.
        let ptr = match (self.tcx().kind(source), self.tcx().kind(target)) {
            (TyKind::Ref(_, Mutability::Mut, _), TyKind::Ptr(mutability, _)) => Some(mutability),
            _ => None,
        };
        // A closure may hold only the pointee of `inner`.
        let pointee = match ptr {
            Some(_) => self
                .upvar_pointee(inner)
                .or_else(|| self.place(inner).map(|place| place.deref())),
            None => None,
        };
        let operand = match (ptr, pointee) {
            (Some(mutability), Some(pointee)) => {
                let TyKind::Ref(region, _, target_pointee) = self.tcx().kind(source) else {
                    unreachable!()
                };
                let ty = self
                    .tcx()
                    .intern(TyKind::Ref(region, mutability, target_pointee));
                let temp = self.temp(ty);
                self.assign(temp, Rvalue::Ref(mutability, pointee));
                Operand::Move(Place::new(temp))
            }
            _ => self.expr(inner),
        };
        // An enum's discriminant is its tag, at the tag's own type.
        let adt = self
            .adt_of(source)
            .and_then(|(def, _)| self.ctxt.adt_def(def));
        if let (Some(adt), TyKind::Int(_) | TyKind::Uint(_)) = (adt, self.tcx().kind(target)) {
            let tag_ty = self.ctxt.tag_ty(adt);
            // Not `store`, which would read a moved local in place.
            let value = self.temp(source);
            self.assign(value, Rvalue::Use(operand));
            let tag = self.temp(tag_ty);
            self.assign(tag, Rvalue::Discriminant(Place::new(value)));
            let tag = Operand::Move(Place::new(tag));
            self.assign(dest, Rvalue::Cast(CastKind::IntToInt, tag, target));
            return;
        }
        let kind = self.cast_kind(source, target);
        self.assign(dest, Rvalue::Cast(kind, operand, target));
    }

    pub(super) fn cast_kind(&self, source: Ty, target: Ty) -> CastKind {
        // A `dyn` pointer cast to another principal trait swaps the vtable.
        let principal = |ty: Ty| match self.tcx().kind(ty) {
            TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => match self.tcx().kind(inner) {
                TyKind::Dyn(refs, ..) => refs.iter().map(|reference| reference.trait_).find(|id| {
                    !matches!(self.ctxt.lang_name(*id), Some("Send" | "Sync" | "Static"))
                }),
                _ => None,
            },
            _ => None,
        };
        // No principal on the target (`dyn Send`): the vtable stays.
        if let (Some(have), Some(want)) = (principal(source), principal(target)) {
            if have != want {
                return CastKind::Unsize;
            }
        }
        let source = self.tcx().kind(source);
        let target = self.tcx().kind(target);
        match (&source, &target) {
            (TyKind::Int(_) | TyKind::Uint(_) | TyKind::Bool, TyKind::Int(_) | TyKind::Uint(_)) => {
                CastKind::IntToInt
            }
            (TyKind::Int(_) | TyKind::Uint(_), TyKind::Float(_)) => CastKind::IntToFloat,
            (TyKind::Float(_), TyKind::Int(_) | TyKind::Uint(_)) => CastKind::FloatToInt,
            (TyKind::Float(_), TyKind::Float(_)) => CastKind::FloatToFloat,
            (TyKind::Ptr(..), TyKind::Ptr(..)) => CastKind::PtrToPtr,
            (TyKind::Ptr(..), TyKind::Int(_) | TyKind::Uint(_)) => CastKind::PtrToInt,
            (TyKind::Int(_) | TyKind::Uint(_), TyKind::Ptr(..)) => CastKind::IntToPtr,
            (TyKind::FnDef(..) | TyKind::FnPtr(..), TyKind::Ptr(..)) => CastKind::FnToPtr,
            // `b as &[u8]` of a `&[u8]`: it has its length already.
            (TyKind::Ref(_, _, have), TyKind::Ref(_, _, want))
                if matches!(
                    (self.tcx().kind_ref(*have), self.tcx().kind(*want)),
                    (TyKind::Slice(_), TyKind::Slice(_)) | (TyKind::Str, TyKind::Str)
                ) =>
            {
                CastKind::PtrToPtr
            }
            (TyKind::Ref(..), TyKind::Ref(..)) => CastKind::Unsize,
            (TyKind::Array(..) | TyKind::Adt(..), TyKind::Slice(_) | TyKind::Dyn(..)) => {
                CastKind::Unsize
            }
            _ => CastKind::IntToInt,
        }
    }

    pub(super) fn ref_into(
        &mut self,
        expr: &HirExpr,
        mutability: Mutability,
        inner: &HirExpr,
        dest: Place,
    ) {
        // An extended operand goes to the block holding the `let`: the value it
        // is a part of, not what an index or an argument in it makes.
        let lift = match self.let_scope {
            Some(at) if self.extended.remove(&expr.id) => {
                Some((shiba_hir::parts(inner).map(|part| part.id).collect(), at))
            }
            _ => None,
        };
        let outer = std::mem::replace(&mut self.lift, lift);
        // `&*pointer` borrows what the pointer points at; reading `*pointer`
        // into a temporary first would move the value out instead.
        let promoted = (mutability == Mutability::Not)
            .then(|| self.promoted(inner))
            .flatten();
        // `&mut *v[i]` needs `v[i]` as a mutable place: the `&mut` applies to
        // the deref's target, so the base is written through, not read.
        let place = match (&inner.kind, mutability) {
            _ if promoted.is_some() => promoted.expect("checked"),
            // `&mut *base` writes through the deref, so `base` is lowered as a
            // mutable place; a shared `&*base` only reads it.
            (ExprKind::Deref(base), _) if self.overloaded(self.ty_of(base)).is_none() => {
                match self.upvar_place(inner) {
                    Some(place) => place,
                    None if mutability == Mutability::Mut => self.mut_place(base).deref(),
                    None => self.base_place(base).deref(),
                }
            }
            (_, Mutability::Mut) => self.mut_place(inner),
            (_, Mutability::Not) => self.base_place(inner),
        };
        self.lift = outer;
        let source = place.ty(&self.body, self.ctxt);
        let target = self.ty_of(expr);
        let referent = match self.tcx().kind(target) {
            TyKind::Ref(_, _, inner) => inner,
            _ => source,
        };
        if source == referent {
            let temp = self.temp(target);
            self.assign(temp, Rvalue::Ref(mutability, place));
            self.assign(dest, Rvalue::Use(Operand::Move(Place::new(temp))));
            return;
        }
        // `&String` as `&str` is `Deref::deref(&place)` — a chain of derefs, not
        // an unsizing cast. Typeck recorded each step, so the calls are found by
        // type.
        if let Some(reached) = self.deref_chain(place.clone(), referent, mutability) {
            let temp = self.temp(target);
            self.assign(temp, Rvalue::Ref(mutability, reached));
            self.assign(dest, Rvalue::Use(Operand::Move(Place::new(temp))));
            return;
        }
        // `T::Item` and what a bound says it is are one type.
        let (from, to) = (self.adt_of(source), self.adt_of(referent));
        if from.is_some() && from.map(|adt| adt.0) == to.map(|adt| adt.0) {
            self.assign(dest, Rvalue::Ref(mutability, place));
            return;
        }
        let source_ty = self
            .tcx()
            .intern(TyKind::Ref(Region::Erased, mutability, source));
        let temp = self.temp(source_ty);
        self.assign(temp, Rvalue::Ref(mutability, place));
        let cast = Rvalue::Cast(CastKind::Unsize, Operand::Move(Place::new(temp)), target);
        self.assign(dest, cast);
    }

    /// A call argument; one typeck marked is borrowed, not moved.
    pub(super) fn arg(&mut self, arg: &HirExpr) -> Operand {
        let key = HirId::new(self.hir_owner, arg.id);
        if !self.results.autoref_args.contains(&key) {
            return self.expr(arg);
        }
        let place = self.base_place(arg);
        let ty = self.ty_of(arg);
        let by_ref = self
            .tcx()
            .intern(TyKind::Ref(Region::Erased, Mutability::Not, ty));
        let temp = self.temp(by_ref);
        self.assign(temp, Rvalue::Ref(Mutability::Not, place));
        Operand::Move(Place::new(temp))
    }

    /// Whether dropping a value of `ty` runs a `Drop` impl.
    pub(super) fn has_destructor(&self, ty: Ty) -> bool {
        let tcx = self.tcx();
        let Some(drop) = self.ctxt.lang_item("Drop") else {
            return false;
        };
        let mut stack = vec![ty];
        let mut seen = Vec::new();
        while let Some(ty) = stack.pop() {
            if seen.contains(&ty) {
                continue;
            }
            seen.push(ty);
            match tcx.kind(ty) {
                TyKind::Adt(id, substs) => {
                    if !self.ctxt.impls_of_trait_for(drop, id).is_empty() {
                        return true;
                    }
                    if let Some(adt) = self.ctxt.adt_def(id) {
                        for field in adt.variants.iter().flat_map(|variant| &variant.fields) {
                            stack.push(self.ctxt.field_ty(field, &substs));
                        }
                    }
                }
                TyKind::Tuple(items) => stack.extend(items),
                TyKind::Array(item, _) => stack.push(item),
                _ => {}
            }
        }
        false
    }

    /// Whether the types the const `def` is read at decide its value, or whose
    /// value it is.
    fn typed_const(&self, expr: &HirExpr, def: DefId) -> bool {
        let key = HirId::new(self.hir_owner, expr.id);
        (self.results.trait_consts.get(&key)).is_some_and(|&(read, _)| {
            read != def || shiba_typeck::eval_const(self.ctxt, def).is_err_and(|error| error.waits)
        })
    }

    /// Rust's promotion of `&CONST` and `&[]` to `'static`: a `const`
    /// item's read-only copy, and an empty array reached through a raw
    /// pointer (it has no bytes, so any address holds it).
    pub(super) fn promoted(&mut self, inner: &HirExpr) -> Option<Place> {
        match &inner.kind {
            ExprKind::Res(Res::Def(def), _)
                if !self.typed_const(inner, self.picked_const(*def, inner)) =>
            {
                let def = self.picked_const(*def, inner);
                let pkg = self.ctxt.pkg();
                let data = pkg.def(def);
                let in_trait = data
                    .parent
                    .is_some_and(|parent| pkg.def(parent).kind == DefKind::Trait);
                let ty = self.ty_of(inner);
                // As Rust, never a value with interior mutability or
                // a destructor: those borrow a fresh temporary.
                let plain = matches!(data.kind, DefKind::Const | DefKind::AssocConst)
                    && !in_trait
                    && !ty.has_params(self.tcx())
                    && !ty.has_error(self.tcx())
                    && shiba_typeck::frozen(self.ctxt, ty)
                    && !self.has_destructor(ty);
                plain.then(|| self.const_data_place(def, inner))
            }
            ExprKind::Array(items) if items.is_empty() => {
                let ty = self.ty_of(inner);
                let value = self.base_place(inner);
                let ptr = self.tcx().intern(TyKind::Ptr(Mutability::Not, ty));
                let local = self.temp(ptr);
                self.assign(Place::new(local), Rvalue::AddrOf(Mutability::Not, value));
                self.const_ptrs.insert(local);
                Some(Place::new(local).deref())
            }
            _ => {
                let ty = self.ty_of(inner);
                let tcx = self.tcx();
                // A static is already `'static`: `&NAME` must be the address of
                // `NAME` itself, never a promoted copy of its initializer.
                if ty.has_params(tcx)
                    || ty.has_error(tcx)
                    || !shiba_typeck::frozen(self.ctxt, ty)
                    || self.has_destructor(ty)
                    || self.reads_static(inner)
                {
                    return None;
                }
                let value =
                    shiba_typeck::eval_expr(self.ctxt, (self.hir_owner, self.results), inner, ty)
                        .ok()?;
                // The value says how its lifetimes relate: `&[Of::<&'y str>::O]`.
                let like = if self.ties_any(inner) {
                    self.checked_only(inner, ty)
                } else {
                    0..0
                };
                let place = self.promoted_place(ty, value, None);
                if let Some(promoted) = self.body.promoted.last_mut() {
                    promoted.like = like;
                }
                Some(place)
            }
        }
    }

    /// `expr` in a block that never runs, for the region check: the locals it uses, its value
    /// first.
    fn checked_only(&mut self, expr: &HirExpr, ty: Ty) -> std::ops::Range<u32> {
        let (check, after) = (self.new_block(), self.new_block());
        let never = Operand::Const(Const::bool(self.tcx().bool(), false));
        self.terminate(Terminator::SwitchInt(never, vec![(1, check)], after));
        self.start(check);
        let first = self.body.locals.len() as u32;
        // No scope of the running code ends these.
        let scopes = std::mem::take(&mut self.scopes);
        let like = self.temp(ty);
        self.expr_into(expr, Place::new(like));
        self.scopes = scopes;
        self.terminate(Terminator::Unreachable);
        self.start(after);
        first..self.body.locals.len() as u32
    }

    /// Whether `expr` or a part of it, as the `ID` in `takes(ID)`, is of a type that
    /// `ties_regions`.
    fn ties_any(&self, expr: &HirExpr) -> bool {
        let mut stack = vec![expr];
        while let Some(expr) = stack.pop() {
            if self.ties_regions(self.ty_of(expr), &mut Vec::new()) {
                return true;
            }
            push_children(expr, &mut stack);
        }
        false
    }

    /// Whether a value of type `ty` can hold a `fn` whose lifetimes depend on each other. The
    /// data of a constant is `'static`, so that those of a plain reference are free.
    /// `seen`: the types whose fields are looked at.
    fn ties_regions(&self, ty: Ty, seen: &mut Vec<DefId>) -> bool {
        match self.tcx().kind(ty) {
            TyKind::Ref(_, _, inner) | TyKind::Array(inner, _) | TyKind::Slice(inner) => {
                self.ties_regions(inner, seen)
            }
            TyKind::Tuple(items) => items.iter().any(|&item| self.ties_regions(item, seen)),
            TyKind::Adt(def, _) if !self.names_region(ty) => {
                if seen.contains(&def) {
                    return false;
                }
                seen.push(def);
                let fields = (self.ctxt.adt_def(def).into_iter()).flat_map(|adt| &adt.variants);
                (fields.flat_map(|variant| &variant.fields))
                    .any(|field| self.ties_regions(field.ty, seen))
            }
            _ => self.names_region(ty),
        }
    }

    fn names_region(&self, ty: Ty) -> bool {
        let tcx = self.tcx();
        match tcx.kind(ty) {
            TyKind::Ref(..) | TyKind::Dyn(..) | TyKind::Closure(..) | TyKind::Opaque(..) => true,
            TyKind::Adt(def, _) if !self.ctxt.generics_of(def).lifetimes.is_empty() => true,
            _ => ty.walk(tcx).any(|part| self.names_region(part)),
        }
    }

    /// Whether `expr` reads a `static`, which is `'static` already and so is
    /// never promoted.
    pub(super) fn reads_static(&self, expr: &HirExpr) -> bool {
        let mut stack = vec![expr];
        while let Some(expr) = stack.pop() {
            if let ExprKind::Res(Res::Def(def), _) = &expr.kind {
                if matches!(
                    self.ctxt.pkg().def(*def).kind,
                    DefKind::Static | DefKind::ExternStatic
                ) {
                    return true;
                }
            }
            push_children(expr, &mut stack);
        }
        false
    }

    /// The place a promoted temporary's read-only object is read from; `read` is the
    /// constant it is a copy of.
    pub(super) fn promoted_place(
        &mut self,
        ty: Ty,
        value: ConstValue,
        read: Option<(DefId, Substs)>,
    ) -> Place {
        let index = self.body.promoted.len() as u32;
        self.body.promoted.push(Promoted {
            ty,
            value,
            read,
            like: 0..0,
        });
        let ptr = self.tcx().intern(TyKind::Ptr(Mutability::Not, ty));
        let local = self.temp(ptr);
        let address = Operand::Const(Const {
            ty: ptr,
            kind: ConstKind::Promoted(index),
            written: None,
        });
        self.assign(Place::new(local), Rvalue::Use(address));
        self.const_ptrs.insert(local);
        Place::new(local).deref()
    }

    /// The place reached by dereferencing `place` down to `want`, through
    /// builtin derefs and recorded user `Deref`s, or `None` when no chain
    /// reaches it (an unsizing cast, which the caller emits instead).
    pub(super) fn deref_chain(
        &mut self,
        mut place: Place,
        want: Ty,
        mutability: Mutability,
    ) -> Option<Place> {
        for _ in 0..8 {
            let current = place.ty(&self.body, self.ctxt);
            if self.same_but_regions(current, want) {
                return Some(place);
            }
            // A `Box<T>` or a pointer points at its target already.
            match self.tcx().kind(current) {
                TyKind::Ref(..) | TyKind::Ptr(..) => {
                    place = place.deref();
                    continue;
                }
                TyKind::Adt(id, _) if self.is_box_ty(id) => {
                    place = place.deref();
                    continue;
                }
                _ => {}
            }
            let (_, has_mut) = self.overloaded(current)?;
            if mutability.is_mut() && !has_mut {
                return None;
            }
            // `overloaded_deref` hands back the dereferenced place already.
            place = self.overloaded_deref(place, mutability.is_mut())?;
        }
        None
    }

    /// Whether `a` and `b` differ at most in their regions (`&'static str`
    /// reached for a `&str`; `[&'a T]` for a `[&T]`).
    pub(super) fn same_but_regions(&self, a: Ty, b: Ty) -> bool {
        self.same_ty(a, b)
    }

    /// Whether `id` is `std`'s `Box`, whose deref is builtin.
    pub(super) fn is_box_ty(&self, id: shiba_hir::DefId) -> bool {
        self.std_item(&["std", "boxed"], "Box") == Some(id)
    }

    // ---- closures ---------------------------------------------------------

    pub(super) fn closure_into(
        &mut self,
        expr: &HirExpr,
        moved: bool,
        params: &[ClosureParam],
        closure: DefId,
        dest: Place,
    ) {
        let block = self.ctxt.pkg().closure_block(closure);
        let (def, substs) = match self.tcx().kind(self.ty_of(expr)) {
            TyKind::Closure(def, substs) => (def, substs),
            _ => (closure, Substs::empty()),
        };
        let kind = self
            .results
            .closure_kinds
            .get(&def)
            .copied()
            .unwrap_or(ClosureKind::FnOnce);
        // Typeck decided the captures, since the closure's type holds them.
        let upvars: Vec<(CapturePlace, Option<Mutability>)> =
            if let Some(captures) = self.results.closure_captures.get(&def) {
                captures.clone()
            } else {
                let by_ref = !moved && !matches!(kind, ClosureKind::FnOnce);
                let mode = by_ref.then_some(if matches!(kind, ClosureKind::Fn) {
                    Mutability::Not
                } else {
                    Mutability::Mut
                });
                let upvars = self.upvars(block);
                upvars
                    .into_iter()
                    .map(|local| {
                        let projs = Vec::new();
                        (CapturePlace { local, projs }, mode)
                    })
                    .collect()
            };
        // Creating it reads what its body only mentions.
        for place in self
            .results
            .closure_fake_reads
            .get(&def)
            .into_iter()
            .flatten()
        {
            if let Some(place) = self.capture_place(place) {
                self.push(Stmt::FakeRead(place));
            }
        }
        let mut captures = Vec::with_capacity(upvars.len());
        let mut operands = Vec::with_capacity(upvars.len());
        let mut upvar_tys = Vec::with_capacity(upvars.len());
        for (upvar, mode) in upvars {
            let place = self
                .capture_place(&upvar)
                .unwrap_or(Place::new(Local::RETURN));
            let ty = place.ty(&self.body, self.ctxt);
            let (capture_ty, operand) = if let Some(mutability) = mode {
                // What a `&'a` points to is lent for `'a` (typeck's
                // `close_captures`).
                let mut region = Region::Erased;
                if let (Mutability::Not, Some((crate::Proj::Deref, through))) =
                    (mutability, place.proj.split_last())
                {
                    let through = Place {
                        local: place.local,
                        proj: through.to_vec(),
                    };
                    if let TyKind::Ref(held, Mutability::Not, _) =
                        self.tcx().kind(through.ty(&self.body, self.ctxt))
                    {
                        region = held;
                    }
                }
                let reference = self.tcx().intern(TyKind::Ref(region, mutability, ty));
                let temp = self.temp(reference);
                self.assign(temp, Rvalue::Ref(mutability, place));
                (reference, Operand::Move(Place::new(temp)))
            } else {
                (ty, self.read(place))
            };
            captures.push((upvar, mode.is_some()));
            upvar_tys.push(capture_ty);
            operands.push(operand);
        }
        let body = self.lower_closure(def, params, block, &captures, upvar_tys);
        self.closures.push((def, body));
        // A closure coerced to a `fn` pointer is the address of its body: its
        // environment is `()`, which the ABI does not pass.
        let key = HirId::new(self.hir_owner, expr.id);
        if let Some(&reified) = self.results.reified_from.get(&key) {
            if let TyKind::Closure(def, substs) = self.tcx().kind(reified) {
                let value = Operand::Const(Const {
                    ty: self.ty_of(expr),
                    kind: ConstKind::FnItem(def, substs),
                    written: None,
                });
                self.assign(dest, Rvalue::Use(value));
                return;
            }
        }
        let aggregate = AggKind::Closure(def, substs);
        self.assign(dest, Rvalue::Aggregate(aggregate, operands));
    }

    /// The enclosing body's locals a closure uses, in first-use order.
    pub(super) fn upvars(&self, block: &HirBlock) -> Vec<LocalId> {
        let mut used = Vec::new();
        collect_block_locals(self.ctxt.pkg(), block, &mut used);
        let mut upvars: Vec<LocalId> = Vec::new();
        for id in used {
            if upvars.contains(&id) {
                continue;
            }
            if self.local_place(id).is_some() {
                upvars.push(id);
            }
        }
        upvars
    }
}
