//! Places: locals, captures, fields, indexing and dereferences.

use super::{
    capture_path, BinOp, CapturePlace, CaptureProj, CastKind, Const, ConstKind, ConstValue, DefId,
    DefKind, ExprKind, GenericArg, HirExpr, HirId, HirPat, Local, LocalId, Lowerer,
    MethodResolution, Mutability, Operand, Place, Region, Res, Rvalue, Substs, Symbol, Terminator,
    Ty, TyKind, UintTy, ENV,
};
use crate::Proj;

/// The pointers that `place` is reached through.
pub(super) fn pointers_to(place: &Place) -> Vec<Place> {
    (place.proj.iter().enumerate())
        .filter(|(_, proj)| matches!(proj, Proj::Deref))
        .map(|(at, _)| Place {
            local: place.local,
            proj: place.proj[..at].to_vec(),
        })
        .collect()
}

impl Lowerer<'_, '_> {
    // ---- places -----------------------------------------------------------

    pub(super) fn local_place(&self, id: LocalId) -> Option<Place> {
        let place = self.capture_place(&CapturePlace {
            local: id,
            projs: Vec::new(),
        });
        assert!(
            place.is_some() || self.env.iter().all(|(have, _)| have.local != id),
            "a closure holds only parts of local {id:?}, but its whole is used"
        );
        place
    }

    /// Where `place` lives: in a local of this body, or in the environment
    /// field holding it or an ancestor of it.
    pub(super) fn capture_place(&self, place: &CapturePlace) -> Option<Place> {
        let (mut base, rest) = if let Some(at) = self.guard_places.get(&place.local) {
            (at.clone(), &place.projs[..])
        } else if let Some(&local) = self.locals.get(&place.local) {
            (Place::new(local), &place.projs[..])
        } else {
            let index = self
                .env
                .iter()
                .position(|(have, _)| have.is_prefix_of(place))?;
            let (have, by_ref) = &self.env[index];
            let field = if self.env_ref {
                Place::new(ENV).deref().field(index as u32)
            } else {
                Place::new(ENV).field(index as u32)
            };
            let field = if *by_ref { field.deref() } else { field };
            (field, &place.projs[have.projs.len()..])
        };
        for proj in rest {
            base = match proj {
                CaptureProj::Deref => base.deref(),
                CaptureProj::Field(index) => base.field(*index),
            };
        }
        Some(base)
    }

    /// The place a path rooted in a capture of this closure names, which
    /// may be all the closure holds of its root.
    pub(super) fn upvar_place(&self, expr: &HirExpr) -> Option<Place> {
        if self.env.is_empty() {
            return None;
        }
        let (path, _) = capture_path(
            self.ctxt,
            expr,
            &|expr| self.results.expr(HirId::new(self.hir_owner, expr.id)),
            &|res| match res {
                Res::Local(id) => Some(*id),
                Res::SelfValue => self.hir.local_named(Symbol::intern("self")),
                _ => None,
            },
        )?;
        if self.locals.contains_key(&path.local) {
            return None;
        }
        self.capture_place(&path)
    }

    /// Where the pointee of the captured reference `expr` lives.
    pub(super) fn upvar_pointee(&self, expr: &HirExpr) -> Option<Place> {
        if self.env.is_empty() {
            return None;
        }
        let (mut path, _) = capture_path(
            self.ctxt,
            expr,
            &|expr| self.results.expr(HirId::new(self.hir_owner, expr.id)),
            &|res| match res {
                Res::Local(id) => Some(*id),
                Res::SelfValue => self.hir.local_named(Symbol::intern("self")),
                _ => None,
            },
        )?;
        if self.locals.contains_key(&path.local) {
            return None;
        }
        path.projs.push(CaptureProj::Deref);
        self.capture_place(&path)
    }

    /// Whether `expr` is a path rooted in an enclosing body's local
    /// this closure did not capture (typeck: it only mentions it).
    pub(super) fn uncaptured(&self, expr: &HirExpr) -> bool {
        let path = capture_path(
            self.ctxt,
            expr,
            &|expr| self.results.expr(HirId::new(self.hir_owner, expr.id)),
            &|res| match res {
                Res::Local(id) => Some(*id),
                Res::SelfValue => self.hir.local_named(Symbol::intern("self")),
                _ => None,
            },
        );
        path.is_some_and(|(path, _)| {
            !self.locals.contains_key(&path.local) && self.capture_place(&path).is_none()
        }) && self.upvar_pointee(expr).is_none()
    }

    pub(super) fn self_place(&self) -> Option<Place> {
        let id = self.hir.local_named(Symbol::intern("self"))?;
        self.local_place(id)
    }

    /// The place an expression names, if it names one.
    pub(super) fn place(&mut self, expr: &HirExpr) -> Option<Place> {
        if let Some(place) = self.upvar_place(expr) {
            return Some(place);
        }
        // A closure may hold only what a reference points to: lend that again.
        if let Some(pointee) = self.upvar_pointee(expr) {
            let ty = self.ty_of(expr);
            if let TyKind::Ref(_, mutability, _) = self.tcx().kind(ty) {
                let local = self.temp(ty);
                self.assign(local, Rvalue::Ref(mutability, pointee));
                return Some(Place::new(local));
            }
        }
        match &expr.kind {
            ExprKind::Res(Res::Local(id), _) => self.local_place(*id),
            ExprKind::Res(Res::SelfValue, _) => self.self_place(),
            ExprKind::Res(Res::Def(def), _)
                if matches!(
                    self.ctxt.pkg().def(*def).kind,
                    DefKind::Static | DefKind::ExternStatic
                ) =>
            {
                Some(self.static_place(*def, expr))
            }
            ExprKind::Res(Res::Def(def), _)
                if !self.mutable_place && self.const_data(self.picked_const(*def, expr)) =>
            {
                let def = self.picked_const(*def, expr);
                let place = self.const_data_place(def, expr);
                // A value with interior mutability or a destructor is a fresh copy
                // at each use, as Rust's `const`, never the read-only object.
                let ty = self.ty_of(expr);
                if shiba_typeck::frozen(self.ctxt, ty) && !self.const_drops(def, ty) {
                    return Some(place);
                }
                let local = self.root_temp(expr, ty);
                self.assign(Place::new(local), Rvalue::Use(Operand::Copy(place)));
                Some(Place::new(local))
            }
            ExprKind::Deref(inner) if self.overloaded(self.ty_of(inner)).is_some() => {
                let base = self.base_place(inner);
                let mutable = self.mutable_place;
                self.overloaded_deref(base, mutable)
            }
            ExprKind::Deref(inner) => Some(self.pointee_base(inner)?.deref()),
            // A temporary's field is a place in it, so it can be
            // borrowed (`make().name.len()`); the temporary drops whole.
            ExprKind::Field(inner, name) => {
                let base = self.base_place(inner);
                Some(self.field_place(base, name.name))
            }
            ExprKind::TupleField(inner, index) => {
                let base = self.base_place(inner);
                Some(self.tuple_field_place(base, *index))
            }
            ExprKind::Index(base, index) => {
                if let Some(resolution) = self.method_resolution(expr) {
                    return Some(self.overloaded_index(expr, base, index, &resolution));
                }
                let base = self.pointee_base(base)?;
                Some(self.index_place(base, index))
            }
            _ => None,
        }
    }

    /// `ty`'s user `Deref::Target` and whether it is `DerefMut`, as typeck
    /// recorded them.
    pub(super) fn overloaded(&self, ty: Ty) -> Option<(Ty, bool)> {
        self.results
            .overloaded_derefs
            .iter()
            .find(|&&(source, ..)| self.same_ty(source, ty))
            .map(|&(_, target, mutable)| (target, mutable))
    }

    /// `*Deref::deref(&place)`, or `*DerefMut::deref_mut(&mut place)` when
    /// `mutable` and the type has it. Through `deref`, a write is borrowck's
    /// "assign through a shared reference".
    pub(super) fn overloaded_deref(&mut self, place: Place, mutable: bool) -> Option<Place> {
        let source = place.ty(&self.body, self.ctxt);
        let (target, has_mut) = self.overloaded(source)?;
        let (mutability, trait_, method) = if mutable && has_mut {
            (Mutability::Mut, "DerefMut", "deref_mut")
        } else {
            (Mutability::Not, "Deref", "deref")
        };
        let def = self
            .std_item(&["std", "ops"], trait_)
            .and_then(|trait_| self.trait_fn(trait_, method))?;
        let source_ref = self
            .tcx()
            .intern(TyKind::Ref(Region::Erased, mutability, source));
        let target_ref = self
            .tcx()
            .intern(TyKind::Ref(Region::Erased, mutability, target));
        let this = self.temp(source_ref);
        self.assign(this, Rvalue::Ref(mutability, place));
        let result = self.temp(target_ref);
        let func = self.fn_item(def, &Substs::new(vec![GenericArg::Ty(source)]));
        self.call(
            func,
            vec![Operand::Move(Place::new(this))],
            Place::new(result),
        );
        Some(Place::new(result).deref())
    }

    /// The place that patterns take apart; `mutable` if one has a `ref mut`.
    pub(super) fn matched_place(&mut self, expr: &HirExpr, mutable: bool) -> Option<Place> {
        let outer = std::mem::replace(&mut self.mutable_place, mutable);
        let place = self.place(expr);
        self.mutable_place = outer;
        place
    }

    /// The place `expr` names when it is written or mutably borrowed.
    pub(super) fn mut_place(&mut self, expr: &HirExpr) -> Place {
        let outer = std::mem::replace(&mut self.mutable_place, true);
        let place = self.base_place(expr);
        self.mutable_place = outer;
        place
    }

    /// `*Index::index(&base, index)`, or `*IndexMut::index_mut(&mut base,
    /// index)` in a mutable place.
    pub(super) fn overloaded_index(
        &mut self,
        expr: &HirExpr,
        base: &HirExpr,
        index: &HirExpr,
        resolution: &MethodResolution,
    ) -> Place {
        let mutability = if self.mutable_place {
            Mutability::Mut
        } else {
            Mutability::Not
        };
        let def = match mutability {
            Mutability::Mut => self
                .std_item(&["std", "ops"], "IndexMut")
                .and_then(|trait_| self.trait_fn(trait_, "index_mut"))
                .unwrap_or(resolution.def),
            Mutability::Not => resolution.def,
        };
        let receiver = resolution
            .substs
            .tys()
            .last()
            .unwrap_or_else(|| self.error());
        let mut place = self.base_place(base);
        for _ in 0..8 {
            let ty = place.ty(&self.body, self.ctxt);
            if ty == receiver {
                break;
            }
            match self.tcx().kind(ty) {
                TyKind::Ref(..) | TyKind::Ptr(..) => place = place.deref(),
                _ if self.boxed(ty).is_some() => place = place.field(0).deref(),
                // `arc[i]` through a user `Deref`.
                _ if self.overloaded(ty).is_some() => {
                    match self.overloaded_deref(place.clone(), mutability.is_mut()) {
                        Some(reached) => place = reached,
                        None => break,
                    }
                }
                _ => break,
            }
        }
        let tcx = self.tcx();
        let by_ref = tcx.intern(TyKind::Ref(Region::Erased, mutability, receiver));
        let output = tcx.intern(TyKind::Ref(Region::Erased, mutability, self.ty_of(expr)));
        let this = self.temp(by_ref);
        let place_ty = place.ty(&self.body, self.ctxt);
        if matches!(self.tcx().kind_ref(place_ty), TyKind::Array(..)) && place_ty != receiver {
            // An array sliced by a range is borrowed as `[T]`.
            let array_ref = self
                .tcx()
                .intern(TyKind::Ref(Region::Erased, mutability, place_ty));
            let array = self.temp(array_ref);
            self.assign(array, Rvalue::Ref(mutability, place));
            let operand = Operand::Move(Place::new(array));
            self.assign(this, Rvalue::Cast(CastKind::Unsize, operand, by_ref));
        } else {
            self.assign(this, Rvalue::Ref(mutability, place));
        }
        let outer = std::mem::replace(&mut self.mutable_place, false);
        let index = self.expr(index);
        self.mutable_place = outer;
        let result = self.temp(output);
        self.span = expr.span;
        let func = self.fn_item(def, &resolution.substs);
        // The `[]` operator, not a `index_mut(..)` the user wrote.
        let block = self.here();
        self.body.blocks[block.index()].index_call = true;
        self.call(
            func,
            vec![Operand::Move(Place::new(this)), index],
            Place::new(result),
        );
        Place::new(result).deref()
    }

    /// The place `expr` names, or a temporary holding it when it is a reference
    /// or pointer: a field reached through one is still a place.
    pub(super) fn pointee_base(&mut self, expr: &HirExpr) -> Option<Place> {
        if let Some(place) = self.place(expr) {
            return Some(place);
        }
        let ty = self.ty_of(expr);
        // A temporary guard's target is a place too (`lock.write().x = 1`).
        if !matches!(self.tcx().kind_ref(ty), TyKind::Ref(..) | TyKind::Ptr(..))
            && self.overloaded(ty).is_none()
        {
            return None;
        }
        Some(self.base_place(expr))
    }

    /// A static is reached through its address.
    pub(super) fn static_place(&mut self, def: DefId, expr: &HirExpr) -> Place {
        let ty = self.ty_of(expr);
        let ptr = self.tcx().intern(TyKind::Ptr(Mutability::Mut, ty));
        let local = self.temp(ptr);
        let addr = Operand::Const(Const {
            ty: ptr,
            kind: ConstKind::Static(def),
            written: None,
        });
        self.assign(Place::new(local), Rvalue::Use(addr));
        Place::new(local).deref()
    }

    /// Whether `def` is a `const` array, tuple, struct, enum or `&[T]` read in
    /// place from one read-only copy, instead of rebuilt at each use.
    /// Whether `def` evaluates to a value mono's `ConstKind` can carry: a
    /// number, `bool`, `char` or `&str`. Anything else must not be emitted as
    /// `AssocConst`, which codegen cannot resolve.
    pub(super) fn scalar_const(&self, def: DefId) -> bool {
        (self.ctxt.type_of(def)).is_some_and(|ty| shiba_typeck::is_scalar(self.tcx(), ty))
    }

    pub(super) fn const_data(&self, def: DefId) -> bool {
        let pkg = self.ctxt.pkg();
        let data = pkg.def(def);
        let in_trait = data
            .parent
            .is_some_and(|parent| pkg.def(parent).kind == DefKind::Trait);
        if !matches!(data.kind, DefKind::Const | DefKind::AssocConst) || in_trait {
            return false;
        }
        self.ctxt.type_of(def).is_some_and(|ty| {
            let tcx = self.tcx();
            let aggregate = match tcx.kind(ty) {
                TyKind::Array(..) | TyKind::Tuple(_) | TyKind::Adt(..) => true,
                TyKind::Ref(_, _, inner) => match tcx.kind(inner) {
                    TyKind::Slice(element) => {
                        !matches!(tcx.kind_ref(element), TyKind::Uint(UintTy::U8))
                    }
                    TyKind::Dyn(..) => true,
                    _ => false,
                },
                TyKind::FnPtr(..) => self.holds_closure(def),
                _ => false,
            };
            // `(Option<T>, i32)` of an impl's `T`: one value for every `T`, or no value.
            aggregate
                && !ty.has_error(tcx)
                && (!shiba_typeck::is_open(tcx, ty)
                    || shiba_typeck::eval_const(self.ctxt, def).is_ok())
        })
    }

    /// Whether dropping the constant `def`, read at `ty`, runs a `Drop` impl. `None` does not,
    /// so `&NONE` of an `Option<String>` is `'static`, as in Rust.
    fn const_drops(&self, def: DefId, ty: Ty) -> bool {
        fn walk(lowerer: &Lowerer<'_, '_>, ty: Ty, value: &ConstValue) -> bool {
            if !lowerer.has_destructor(ty) {
                return false;
            }
            let ctxt = lowerer.ctxt;
            match (ctxt.tcx().kind(ty), value) {
                (TyKind::Adt(id, substs), ConstValue::Adt(variant, items)) => {
                    let own = (ctxt.lang_item("Drop"))
                        .is_some_and(|drop| !ctxt.impls_of_trait_for(drop, id).is_empty());
                    let variant =
                        (ctxt.adt_def(id)).and_then(|adt| adt.variants.get(*variant as usize));
                    own || variant.is_none_or(|variant| {
                        (variant.fields.iter().zip(items))
                            .any(|(field, item)| walk(lowerer, ctxt.field_ty(field, &substs), item))
                    })
                }
                (TyKind::Tuple(tys), ConstValue::Adt(_, items)) => {
                    (tys.iter().zip(items)).any(|(&ty, item)| walk(lowerer, ty, item))
                }
                (TyKind::Array(item, _), ConstValue::Array(items)) => {
                    items.iter().any(|one| walk(lowerer, item, one))
                }
                (TyKind::Array(item, _), ConstValue::Repeat(one, _)) => walk(lowerer, item, one),
                _ => true,
            }
        }
        shiba_typeck::eval_const(self.ctxt, def).is_ok_and(|value| walk(self, ty, &value))
    }

    /// Whether the constant `def` holds a `&dyn Trait`.
    pub(super) fn holds_dyn(&self, def: DefId) -> bool {
        self.const_holds(def, &|value| matches!(value, ConstValue::Dyn(..)))
    }

    /// Whether the constant `def` holds a closure. The region check knows the signature of a
    /// closure only in the function it is in, so such a value is read at the declared type.
    pub(super) fn holds_closure(&self, def: DefId) -> bool {
        let pkg = self.ctxt.pkg();
        self.const_holds(
            def,
            &|value| matches!(value, ConstValue::Fn(id) if pkg.def(*id).kind == DefKind::Closure),
        )
    }

    fn const_holds(&self, def: DefId, is: &dyn Fn(&ConstValue) -> bool) -> bool {
        fn walk(value: &ConstValue, is: &dyn Fn(&ConstValue) -> bool) -> bool {
            is(value)
                || match value {
                    ConstValue::Repeat(item, _) => walk(item, is),
                    ConstValue::Array(items)
                    | ConstValue::Slice(items)
                    | ConstValue::Adt(_, items) => items.iter().any(|item| walk(item, is)),
                    _ => false,
                }
        }
        shiba_typeck::eval_const(self.ctxt, def).is_ok_and(|value| walk(&value, is))
    }

    /// A `const` array is reached through the address of its read-only copy.
    pub(super) fn const_data_place(&mut self, def: DefId, expr: &HirExpr) -> Place {
        let ty = self.ty_of(expr);
        let read = (self.results.trait_consts).get(&HirId::new(self.hir_owner, expr.id));
        let read = read.filter(|read| read.0 == def).cloned();
        // Its layout differs by the type it is read at, so it has a copy for each.
        let declared = self.ctxt.type_of(def);
        if declared.is_some_and(|ty| shiba_typeck::is_open(self.tcx(), ty)) {
            let value =
                (read.as_ref()).map(|(def, at)| shiba_typeck::eval_const_at(self.ctxt, *def, at));
            if let Some(Ok(value)) = value {
                return self.promoted_place(ty, value, read);
            }
        }
        let ptr = self.tcx().intern(TyKind::Ptr(Mutability::Not, ty));
        let local = self.temp(ptr);
        let substs = read.map_or_else(Substs::empty, |read| read.1);
        let addr = Operand::Const(Const {
            ty: ptr,
            kind: ConstKind::ConstData(def, substs),
            written: None,
        });
        self.assign(Place::new(local), Rvalue::Use(addr));
        self.const_ptrs.insert(local);
        Place::new(local).deref()
    }

    /// The place an expression names, evaluating it into a temporary first if
    /// it does not name one.
    pub(super) fn base_place(&mut self, expr: &HirExpr) -> Place {
        if let Some(place) = self.place(expr) {
            return place;
        }
        let ty = self.ty_of(expr);
        let local = self.root_temp(expr, ty);
        let place = Place::new(local);
        self.expr_into(expr, place.clone());
        place
    }

    /// The temporary for `expr`'s value, which a `let` that borrows it or a
    /// part of it keeps to the end of its block.
    fn root_temp(&mut self, expr: &HirExpr, ty: Ty) -> Local {
        let at = match &self.lift {
            Some((parts, at)) if parts.contains(&expr.id) => *at,
            _ => return self.temp(ty),
        };
        let held: Vec<bool> = self.scopes[at..]
            .iter_mut()
            .map(|scope| std::mem::replace(&mut scope.temps, false))
            .collect();
        let local = self.temp(ty);
        for (scope, temps) in self.scopes[at..].iter_mut().zip(held) {
            scope.temps = temps;
        }
        local
    }

    /// Whether `ty` is a tuple or a tuple struct.
    pub(super) fn tuple_like(&self, ty: Ty) -> bool {
        match self.tcx().kind(ty) {
            TyKind::Tuple(_) => true,
            TyKind::Adt(id, _) => (self.ctxt.adt_def(id).and_then(|adt| adt.as_struct()))
                .is_some_and(|only| only.kind == shiba_hir::VariantKind::Tuple),
            _ => false,
        }
    }

    /// Project into tuple field `index`, dereferencing the base as needed.
    pub(super) fn tuple_field_place(&mut self, base: Place, index: u32) -> Place {
        let mut base = base;
        for _ in 0..8 {
            let ty = base.ty(&self.body, self.ctxt);
            if matches!(self.tcx().kind_ref(ty), TyKind::Ref(..) | TyKind::Ptr(..)) {
                base = base.deref();
            } else if self.boxed(ty).is_some() {
                base = base.field(0).deref();
            } else if !self.tuple_like(ty) && self.overloaded(ty).is_some() {
                // Only tuples and tuple structs have `.0`; a `Deref` type's target may.
                let mutable = self.mutable_place;
                base = self.overloaded_deref(base.clone(), mutable).unwrap_or(base);
            } else {
                break;
            }
        }
        base.field(index)
    }

    /// Project into the field called `name`, dereferencing the base as needed.
    pub(super) fn field_place(&mut self, base: Place, name: Symbol) -> Place {
        let mut base = base;
        for _ in 0..8 {
            let ty = base.ty(&self.body, self.ctxt);
            match self.tcx().kind(ty) {
                TyKind::Ref(..) | TyKind::Ptr(..) => base = base.deref(),
                TyKind::Adt(adt, _) => {
                    let Some(def) = self.ctxt.adt_def(adt) else {
                        return base;
                    };
                    let index = def
                        .as_struct()
                        .and_then(|only| only.fields.iter().position(|f| f.name == name));
                    let Some(index) = index else {
                        // A field of the boxed value, or of a user `Deref`'s target.
                        if self.boxed(ty).is_some() {
                            base = base.field(0).deref();
                            continue;
                        }
                        let mutable = self.mutable_place;
                        match self.overloaded_deref(base.clone(), mutable) {
                            Some(target) => {
                                base = target;
                                continue;
                            }
                            None => return base,
                        }
                    };
                    return base.field(index as u32);
                }
                _ => return base,
            }
        }
        base
    }

    /// How many fields `place` has, a tuple's or `variant`'s.
    pub(super) fn field_count(&self, place: &Place, variant: u32) -> usize {
        let ty = place.ty(&self.body, self.ctxt);
        if let TyKind::Tuple(items) = self.tcx().kind(ty) {
            return items.len();
        }
        self.adt_of(ty)
            .and_then(|(adt, _)| self.ctxt.adt_def(adt))
            .and_then(|def| def.variants.get(variant as usize).map(|v| v.fields.len()))
            .unwrap_or(0)
    }

    /// The sub-patterns of a tuple or tuple-struct pattern with their
    /// field indices.
    pub(super) fn positional<'p>(
        &self,
        pats: &'p [HirPat],
        place: &Place,
        variant: u32,
    ) -> Vec<(u32, &'p HirPat)> {
        let arity = self.field_count(place, variant);
        shiba_hir::positional(pats, arity)
            .map(|(index, pat)| (index as u32, pat))
            .collect()
    }

    /// The field called `name` of variant `variant`, by its declaration index.
    pub(super) fn field_index(&self, place: &Place, variant: u32, name: Symbol) -> Option<u32> {
        let ty = place.ty(&self.body, self.ctxt);
        let (adt, _) = self.adt_of(ty)?;
        let def = self.ctxt.adt_def(adt)?;
        let variant = def.variants.get(variant as usize)?;
        let index = variant.fields.iter().position(|f| f.name == name)?;
        Some(index as u32)
    }

    /// In `s[i][j]`, `i` is in bounds of the slice that `s` pointed to before `j` is evaluated. So
    /// `j` may not change a pointer on the way to that slice: as in Rust, a fake borrow of each is
    /// held until then. Returns them, for `read_held`.
    fn hold_for_index(&mut self, base: &Place) -> Vec<(Local, Ty)> {
        let prefix = |len: usize| Place {
            local: base.local,
            proj: base.proj[..len].to_vec(),
        };
        let checked = (0..base.proj.len()).rev().find(|&at| {
            matches!(base.proj[at], Proj::Index(_) | Proj::ConstIndex(_)) && {
                let ty = prefix(at).ty(&self.body, self.ctxt);
                matches!(self.tcx().kind_ref(ty), TyKind::Slice(_))
            }
        });
        self.hold(pointers_to(&prefix(checked.unwrap_or(0))))
    }

    /// Index a place, asserting that the index is in bounds.
    pub(super) fn index_place(&mut self, mut base: Place, index: &HirExpr) -> Place {
        // A slice behind a pointer is indexed through it.
        for _ in 0..8 {
            let ty = base.ty(&self.body, self.ctxt);
            let boxed = matches!(self.tcx().kind(ty), TyKind::Adt(id, _) if self.is_box_ty(id));
            if boxed || matches!(self.tcx().kind_ref(ty), TyKind::Ref(..) | TyKind::Ptr(..)) {
                base = base.deref();
                continue;
            }
            if matches!(
                self.tcx().kind_ref(ty),
                TyKind::Array(..) | TyKind::Slice(_)
            ) {
                break;
            }
            // Or behind a user `Deref`.
            let Some(target) = self.overloaded_deref(base.clone(), self.mutable_place) else {
                break;
            };
            base = target;
        }
        let base_ty = base.ty(&self.body, self.ctxt);
        let length = match self.tcx().kind(base_ty) {
            TyKind::Array(_, len) => Some(len),
            _ => None,
        };
        let index_ty = self.tcx().uint(UintTy::Usize);
        let held = if self.is_calm(index) {
            Vec::new()
        } else {
            self.hold_for_index(&base)
        };
        let outer = std::mem::replace(&mut self.mutable_place, false);
        let value = self.expr(index);
        self.mutable_place = outer;
        let local = self.store(value, index_ty);
        self.read_held(held);
        let length = if let Some(len) = length {
            Operand::Const(Const::len(self.tcx(), index_ty, len))
        } else {
            let temp = self.temp(index_ty);
            self.assign(temp, Rvalue::Len(base.clone()));
            Operand::Copy(Place::new(temp))
        };
        let in_bounds = self.temp(self.tcx().bool());
        self.assign(
            in_bounds,
            Rvalue::BinOp(BinOp::Lt, Operand::Copy(Place::new(local)), length.clone()),
        );
        let next = self.new_block();
        self.terminate(Terminator::Assert {
            cond: Operand::Copy(Place::new(in_bounds)),
            expected: true,
            code: "P0001",
            index: Some((Operand::Copy(Place::new(local)), length)),
            next,
        });
        self.start(next);
        base.index(local)
    }
}
