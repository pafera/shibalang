//! Proving the bounds a call needs: selecting an impl, and relating the
//! regions it names.

use std::sync::{Mutex, PoisonError};

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_hir::{DefId, DefKind};
use shiba_typeck::{BuiltinImpl, GlobalCtxt, ImplSource, Solver, DEPTH_LIMIT};
use shiba_types::{GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

use super::project::rigid;
use super::relate::regions_in;
use super::ty::{
    capture, erase, is_fn_trait, map, opaque_method, vars_of, with_captures, Site, Var,
};
use super::{
    any_part, hides_any, hides_fn, infer, opaque_regions, split, var, Build, Given, STATIC,
};

impl Build<'_, '_> {
    /// The signature of `def` at `args` (typeck's), its bounds proved.
    pub(super) fn item(
        &mut self,
        def: DefId,
        args: &Substs,
        mapped: bool,
    ) -> Option<(Vec<Ty>, Ty)> {
        let tcx = self.tcx();
        let ctxt = self.ctxt;
        let sig = ctxt.fn_sig(def)?;
        let count = ctxt.lifetimes_above(Some(def));
        let lifetimes: Vec<u32> = (0..count).map(|_| self.fresh()).collect();
        let late = shiba_typeck::late_bound(ctxt, def);
        for (index, &v) in lifetimes.iter().enumerate() {
            if !late.contains(&(index as u32)) {
                self.early.insert(v);
            }
        }
        // `<T as Tr<'a>>::m` named the trait's lifetimes.
        if mapped {
            for (&v, region) in lifetimes
                .iter()
                .zip(args.0.iter().filter_map(|arg| match arg {
                    GenericArg::Region(region) => Some(*region),
                    GenericArg::Ty(_) => None,
                }))
            {
                if let Region::Infer(_) = region {
                    let named = var(region);
                    self.outlives(v, named);
                    self.outlives(named, v);
                }
            }
        }
        let mut substs: Vec<GenericArg> = lifetimes
            .iter()
            .map(|&var| GenericArg::Region(infer(var)))
            .collect();
        for ty in args.tys() {
            let ty = if mapped { ty } else { self.renumber(ty) };
            substs.push(GenericArg::Ty(ty));
        }
        let substs = Substs(substs);
        // The `self` of an `impl T for &S` is not a `&self`.
        let by_value = (ctxt.pkg().def(def).parent)
            .and_then(|parent| ctxt.impl_trait_ref(parent))
            .is_some_and(|reference| sig.inputs.first() == Some(&reference.self_ty));
        let (inputs, mut output, sources) = self.instantiate_from(
            &sig.inputs,
            sig.output,
            sig.has_self && !by_value,
            false,
            &lifetimes,
            true,
        );
        if ctxt.returns_opaque(def) {
            let captured = self.captured(&lifetimes, &inputs, &sources);
            for source in sources {
                self.outlives(source, var(captured[0]));
            }
            let mut own = Vec::new();
            opaque_regions(tcx, output, &mut own);
            for short in own {
                self.outlives(var(captured[0]), short);
            }
            output = capture(ctxt, def, output, &captured);
        } else if matches!(tcx.kind(output), TyKind::Projection { trait_, name, .. }
            if opaque_method(ctxt, trait_, name).is_some_and(|(method, _)| method == def))
        {
            let captured = self.captured(&lifetimes, &inputs, &sources);
            for source in sources {
                self.outlives(source, var(captured[0]));
            }
            output = capture(ctxt, def, output, &captured);
        }
        let mut ins = Vec::new();
        for ty in inputs {
            let ty = substs.subst(tcx, ty);
            let ty = self.normalize(ty);
            self.well_formed(ty, false);
            ins.push(ty);
        }
        let out = substs.subst(tcx, output);
        let out = match self.impl_output(def, &substs, out, &ins) {
            Some(out) => out,
            None => self.normalize(out),
        };
        self.well_formed(out, false);
        // An opaque result holds what the arguments do.
        let mut opaques = Vec::new();
        opaque_regions(tcx, out, &mut opaques);
        for short in opaques {
            for &ty in &ins {
                for long in vars_of(tcx, ty) {
                    self.outlives(long, short);
                }
            }
        }
        self.stores(def, &ins);
        self.require(def, &substs, 0);
        // An impl for `Y<&'static T>` takes `T: 'static` as given, also where only a bound
        // names the type.
        for ty in substs.tys() {
            self.well_formed(ty, false);
            self.formed(ty);
        }
        let parent = ctxt.pkg().def(def).parent;
        if let Some(imp) = parent.filter(|&id| ctxt.pkg().def(id).kind == DefKind::Impl) {
            let of = (ctxt.impl_trait_ref(imp).into_iter()).flat_map(|header| header.substs.tys());
            for ty in ctxt.type_of(imp).into_iter().chain(of) {
                let deep = tcx.flags(ty).intersects(TyFlags::REGION | TyFlags::ERASED);
                if deep || self.bounded(ty) || hides_fn(tcx, ty) {
                    let ty = self.put(ty, &substs);
                    self.well_formed(ty, false);
                    self.formed(ty);
                }
            }
        }
        Some((ins, out))
    }

    /// All that `def` and what it is in declare of their parameters holds at `substs`.
    /// Every use of a bound relies on this: it is the one place that proves them.
    pub(super) fn require(&mut self, def: DefId, substs: &Substs, depth: u32) {
        let (tcx, ctxt) = (self.tcx(), self.ctxt);
        self.require_lifetimes(def, substs);
        self.params_outlive(def, substs);
        for id in std::iter::successors(Some(def), |&id| ctxt.pkg().scope_parent(id)) {
            for bound in ctxt.predicates_of(id) {
                self.prove(bound, substs, depth);
            }
            if ctxt.pkg().def(id).kind == DefKind::Trait {
                let bound = TraitRef {
                    trait_: id,
                    self_ty: shiba_typeck::trait_self(ctxt, id),
                    substs: ctxt.generics_of(id).identity(tcx),
                };
                self.prove(&bound, substs, depth);
            }
        }
        self.bound_items(def, substs);
    }

    /// The part of [`Self::require`] that names no type.
    pub(super) fn require_lifetimes(&mut self, def: DefId, substs: &Substs) {
        let region = |index: u32| substs.region(index as usize).map(var);
        for (long, short) in self.ctxt.declared_outlives(def) {
            if let (Some(long), Some(short)) = (region(long), region(short)) {
                self.outlives(long, short);
            }
        }
        for long in self
            .ctxt
            .declared_static(def)
            .into_iter()
            .filter_map(region)
        {
            self.outlives(long, STATIC);
        }
    }

    /// Whether `ty` names a struct or an enum that declares a bound.
    pub(super) fn bounded(&mut self, ty: Ty) -> bool {
        if let Some(&found) = self.has_bounds.get(&ty) {
            return found;
        }
        let found = bounded(self.ctxt, ty);
        self.has_bounds.insert(ty, found);
        found
    }

    /// Each struct and enum that `ty` names has what it declares: a `Drop` impl uses that,
    /// and variance gives a value a type that it was not made at.
    pub(super) fn formed(&mut self, ty: Ty) {
        let tcx = self.tcx();
        // Proving a bound comes here for the types of a `fn` item, which `ty` names too.
        // Those that only a bound names are asked where a value has them.
        if self.forming || (!self.bounded(ty) && !hides_fn(tcx, ty)) {
            return;
        }
        self.forming = true;
        let lenient = std::mem::replace(&mut self.lenient, true);
        let ty = self.normalize(ty);
        self.new_statement();
        if self.formed.insert(ty) {
            self.formed_once(ty);
        }
        self.lenient = lenient;
        self.forming = false;
    }

    fn formed_once(&mut self, ty: Ty) {
        let tcx = self.tcx();
        let mut seen = FxHashSet::default();
        let mut stack = vec![ty];
        while let Some(part) = stack.pop() {
            if !seen.insert(part) {
                continue;
            }
            match tcx.kind(part) {
                // Its bounds are asked where it is called. An impl takes the `T: 'a` of a
                // `&'a T` in it as given, wherever its header names one.
                TyKind::FnPtr(..) | TyKind::Dyn(..) => {
                    self.well_formed(part, false);
                    continue;
                }
                TyKind::Adt(def, substs) if declares(self.ctxt, def) => {
                    let asked = self.edges.len();
                    self.require(def, &substs, 0);
                    let own = self.edges[asked..].iter().zip(&self.spans[asked..]);
                    self.asked
                        .extend(own.map(|(&(_, short), &at)| (at, short, def)));
                }
                _ => {}
            }
            stack.extend(part.walk(tcx));
        }
    }

    /// The bounds `T: 'a` that `def` declares hold at `substs`: `F: 'a` lets a
    /// callee, or a method of an impl, put its `F` in a `Box<dyn Tr + 'a>`.
    pub(super) fn params_outlive(&mut self, def: DefId, substs: &Substs) {
        let (tcx, ctxt) = (self.tcx(), self.ctxt);
        let params = (ctxt.declared_param_outlives(def).into_iter())
            .filter_map(|(param, short)| Some((substs.ty(param as usize)?, short)));
        let projections = (ctxt.declared_proj_outlives(def).into_iter())
            .map(|(ty, short)| (substs.subst(tcx, ty), short));
        for (ty, short) in params.chain(projections).collect::<Vec<_>>() {
            let Some(short) = substs.region(short as usize).map(var) else {
                continue;
            };
            let ty = self.normalize(ty);
            for long in vars_of(tcx, ty).into_iter().chain(self.owes(ty)) {
                self.outlives(long, short);
            }
        }
    }

    /// The result `out` of the trait method `def` when it is an `impl Trait`
    /// that a known impl decides: the one its method gives for `ins`.
    fn impl_output(&mut self, def: DefId, substs: &Substs, out: Ty, ins: &[Ty]) -> Option<Ty> {
        let TyKind::Projection {
            trait_,
            substs: own,
            name,
        } = self.tcx().kind(out)
        else {
            return None;
        };
        let (method, lifetimes) = opaque_method(self.ctxt, trait_, name)?;
        let own = self.normalize_args(&own);
        let self_ty = own.ty(0)?;
        if method != def || rigid(self.tcx(), self_ty) {
            return None;
        }
        let args: Vec<Ty> = own.tys().skip(1).collect();
        let named = &regions_in(&own)[..lifetimes];
        let (id, own) = self.holds(trait_, self_ty, &args, named, 0)?;
        let pkg = self.ctxt.pkg();
        let item = (pkg.children(id).iter().copied()).find(|&item| {
            let data = pkg.def(item);
            data.kind == DefKind::AssocFn && data.name == pkg.def(def).name
        })?;
        // The impl's arguments, then the method's.
        let count = self.ctxt.generics_of(def).params.len();
        let tys: Vec<Ty> = substs.tys().collect();
        let mut args = own;
        args.0.extend(
            tys[tys.len() - count..]
                .iter()
                .map(|&ty| GenericArg::Ty(ty)),
        );
        let (wants, out) = self.item(item, &args, true)?;
        for (&have, want) in ins.iter().zip(wants) {
            self.sub(have, want);
        }
        Some(out)
    }

    /// What the impl `id` of `own` gives for the trait's `type Item<'x>`, with a
    /// region of its own for each such lifetime. `None` for one without any.
    pub(super) fn lifetimes_given(
        &mut self,
        id: DefId,
        own: &TraitRef,
        wanted: DefId,
    ) -> Option<Given> {
        let ctxt = self.ctxt;
        if ctxt.generics_of(wanted).lifetimes.is_empty() {
            return None;
        }
        let name = ctxt.pkg().def(wanted).name;
        let ty = ctxt.impl_assoc_ty(id, name)?;
        let mut regions: Vec<GenericArg> = (0..self.named)
            .map(|index| GenericArg::Region(infer(1 + index)))
            .collect();
        let first = self.next;
        for &lifetime in &ctxt.generics_of(wanted).lifetimes {
            let any = self.fresh();
            self.region_names.insert(any, lifetime_of(lifetime, name));
            regions.push(GenericArg::Region(infer(any)));
        }
        let its = first..self.next;
        let ty = self.put(ty, &Substs(regions));
        // That is all a caller gives. Nobody has checked the type: a
        // `&'static &'a str` in it does not make `'a` last.
        let known = std::mem::take(&mut self.known);
        self.assume_formed(ty);
        let formed = std::mem::replace(&mut self.known, known);
        self.known.extend(
            (formed.into_iter()).filter(|(long, short)| its.contains(short) && !its.contains(long)),
        );
        Some(Given {
            trait_: own.trait_,
            name,
            self_ty: erase(self.tcx(), own.self_ty),
            ty,
            elided: None,
        })
    }

    /// Adds what a well-formed `ty` and its fields give: `View<'x, T>` holds a
    /// `&'x T`, so `T: 'x`.
    pub(super) fn assume_formed(&mut self, ty: Ty) {
        /// A type can hold ever larger ones of itself.
        const MOST: usize = 64;
        let tcx = self.tcx();
        let mut types = vec![ty];
        let mut at = 0;
        while let Some(&ty) = types.get(at) {
            at += 1;
            self.name_projections(ty);
            self.implied(ty);
            let asked = self.edges.len();
            self.well_formed(ty, false);
            self.known.extend(self.edges[asked..].iter().copied());
            self.forget(asked);
            let mut inside: Vec<Ty> = ty.walk(tcx).collect();
            if let TyKind::Adt(def, substs) = tcx.kind(ty) {
                let adt = self.ctxt.adt_def(def);
                for field in adt
                    .iter()
                    .flat_map(|adt| &adt.variants)
                    .flat_map(|v| &v.fields)
                {
                    inside.push(self.put(field.ty, &substs));
                }
            }
            for ty in inside {
                if types.len() < MOST && !types.contains(&ty) {
                    types.push(ty);
                }
            }
        }
    }

    /// The bounds of the `impl Trait`s that the trait's `method` returns, on what
    /// `item`, the method of the impl `id` of `own`, returns to a caller that knows
    /// only the trait. `hidden` is the associated type that stands for one alone; a
    /// method with type parameters or a default has none.
    pub(super) fn method_result(
        &mut self,
        id: DefId,
        own: &TraitRef,
        hidden: Option<DefId>,
        method: DefId,
        item: DefId,
    ) {
        let (ctxt, tcx) = (self.ctxt, self.tcx());
        let Some(sig) = ctxt.fn_sig(method) else {
            return;
        };
        let params = |def: DefId| {
            let generics = ctxt.generics_of(def);
            let at = move |(at, param): (usize, &shiba_typeck::GenericParam)| {
                let ty = tcx.intern(TyKind::Param(generics.offset + at as u32, param.name));
                GenericArg::Ty(ty)
            };
            generics.params.iter().enumerate().map(at)
        };
        // Typeck reports another number of them.
        if params(method).count() != params(item).count() {
            return;
        }
        // The trait's arguments and the method's, any the caller picks.
        let mut substs = shiba_typeck::bound_substs(ctxt, own);
        let mut lifetimes: Vec<u32> = regions_in(&substs).into_iter().map(var).collect();
        let name = ctxt.pkg().def(method).name;
        for &lifetime in &ctxt.generics_of(method).lifetimes {
            let any = self.fresh();
            self.region_names.insert(any, lifetime_of(lifetime, name));
            lifetimes.push(any);
            substs.0.push(GenericArg::Region(infer(any)));
        }
        substs.0.extend(params(item));
        self.assume_bounds(id, method, &substs);
        let first = self.next;
        let (inputs, _, sources) = self.instantiate_from(
            &sig.inputs,
            tcx.unit(),
            sig.has_self,
            false,
            &lifetimes,
            true,
        );
        self.universals = self.next;
        for any in first..self.next {
            let what = format!("an elided lifetime of the trait's `{name}`");
            self.region_names.insert(any, what);
        }
        let captured = self.captured(&lifetimes, &inputs, &sources);
        let mut ins = Vec::new();
        for ty in inputs {
            let ty = substs.subst(tcx, ty);
            let ty = self.normalize(ty);
            self.implied(ty);
            ins.push(ty);
        }
        let at = |index: u32| lifetimes.get(index as usize).copied();
        for (long, short) in ctxt.declared_outlives(method) {
            if let (Some(long), Some(short)) = (at(long), at(short)) {
                self.known.insert((long, short));
            }
        }
        for long in ctxt.declared_static(method) {
            if let Some(long) = at(long) {
                self.known.insert((long, STATIC));
            }
        }
        let elided = captured[0];
        for source in sources {
            self.outlives(source, var(elided));
        }
        // The method as such a caller calls it.
        let mut args: Vec<GenericArg> = (0..ctxt.lifetimes_above(Some(id)))
            .map(|index| GenericArg::Region(infer(1 + index)))
            .collect();
        args.extend(params(id).chain(params(item)));
        let Some((wants, ty)) = self.item(item, &Substs(args), true) else {
            self.gap();
            return;
        };
        for (&have, want) in ins.iter().zip(wants) {
            self.sub(have, want);
        }
        let Some(wanted) = hidden else {
            let (_, promised, _) =
                self.instantiate_from(&[], sig.output, false, false, &lifetimes, true);
            let promised = capture(ctxt, method, promised, &captured);
            let promised = substs.subst(tcx, promised);
            self.promised(method, promised, ty, 0);
            return;
        };
        self.given = Some(Given {
            trait_: own.trait_,
            name: ctxt.pkg().def(wanted).name,
            self_ty: erase(tcx, own.self_ty),
            ty,
            elided: Some(elided),
        });
        for bound in ctxt.predicates_of(wanted) {
            if is_fn_trait(ctxt, bound.trait_) {
                self.prove(bound, &substs, 0);
                continue;
            }
            let mut bound = bound.clone();
            for arg in &mut bound.substs.0 {
                *arg = match *arg {
                    GenericArg::Ty(ty) => GenericArg::Ty(self.elided_bound(bound.self_ty, ty)),
                    GenericArg::Region(Region::Erased) => GenericArg::Region(elided),
                    region @ GenericArg::Region(_) => region,
                };
            }
            self.prove(&bound, &substs, 0);
        }
        self.bound_items(wanted, &substs);
    }

    /// The bounds of each `impl Trait` of `method` in `want`, on what `have` has there.
    fn promised(&mut self, method: DefId, want: Ty, have: Ty, depth: u32) {
        let tcx = self.tcx();
        if depth > DEPTH_LIMIT {
            self.gap();
            return;
        }
        let TyKind::Opaque(def, index, own) = tcx.kind(want) else {
            for (want, have) in want.walk(tcx).zip(have.walk(tcx)) {
                self.promised(method, want, have, depth + 1);
            }
            return;
        };
        if def != method {
            return;
        }
        let mut bounds = self.opaque_bounds(def, index, &own);
        bounds.reveal(tcx, want, have);
        for bound in &bounds.traits {
            let bound = TraitRef {
                self_ty: have,
                ..bound.clone()
            };
            self.prove(&bound, &Substs::empty(), 0);
        }
        for binding in bounds.bindings {
            let (data, value) = (self.ctxt.pkg().def(binding.assoc), binding.value);
            let Some(of) = binding.reference(self.ctxt) else {
                continue;
            };
            let own = std::iter::once(GenericArg::Ty(have)).chain(of.substs.0);
            let item = (self.ctxt).projection(of.trait_, own.collect(), data.name);
            let item = self.put(item, &Substs::empty());
            let item = self.normalize(item);
            // `Iterator<Item = impl Get<..>>` has one more in the value.
            let mut inner = vec![value];
            let mut nested = false;
            while let Some(ty) = inner.pop() {
                nested |= matches!(tcx.kind(ty), TyKind::Opaque(def, ..) if def == method);
                inner.extend(ty.walk(tcx).filter(|&part| part != ty));
            }
            if nested {
                self.promised(method, value, item, depth + 1);
            } else {
                let value = self.normalize(value);
                self.eq(item, value);
            }
        }
    }

    /// The region an elided one in a bound on `self_ty` is, when that is a
    /// trait method's `impl Trait`.
    fn elided_in(&self, self_ty: Ty) -> Option<Region> {
        let TyKind::Projection {
            trait_,
            substs,
            name,
        } = self.tcx().kind(self_ty)
        else {
            return None;
        };
        if let Some(own) = &self.given {
            if (own.trait_, own.name) == (trait_, name) {
                return own.elided;
            }
        }
        let (_, own) = opaque_method(self.ctxt, trait_, name)?;
        regions_in(&substs).get(own).copied()
    }

    /// `ty`, of a bound on `self_ty`, with that region.
    pub(super) fn elided_bound(&self, self_ty: Ty, ty: Ty) -> Ty {
        let Some(elided) = self.elided_in(self_ty) else {
            return ty;
        };
        map(self.ctxt, ty, Site::Plain, false, &mut |region| {
            if region == Region::Erased {
                elided
            } else {
                region
            }
        })
    }

    /// `#[stores_args]`: what the arguments borrow outlives the receiver's lifetime.
    pub(super) fn stores(&mut self, def: DefId, ins: &[Ty]) {
        if !crate::loans::has_stores_args(self.ctxt, def) {
            return;
        }
        let tcx = self.tcx();
        let Some(TyKind::Ref(_, _, own)) = ins.first().map(|&ty| tcx.kind(ty)) else {
            return;
        };
        let TyKind::Adt(_, substs) = tcx.kind(own) else {
            return;
        };
        let Some(env) = substs.region(0).map(var) else {
            return;
        };
        for &ty in &ins[1..] {
            for long in vars_of(tcx, ty) {
                self.outlives(long, env);
            }
        }
    }

    /// The associated types `def`'s bounds bind, at `substs`.
    pub(super) fn bound_items(&mut self, def: DefId, substs: &Substs) {
        let tcx = self.tcx();
        for binding in self.ctxt.bindings_of(def) {
            let (param, value) = (binding.bound.self_ty, binding.value);
            let data = self.ctxt.pkg().def(binding.assoc);
            let Some(bound) = binding.reference(self.ctxt) else {
                continue;
            };
            let self_ty = substs.subst(tcx, param);
            let elided = self.elided_in(param);
            let value = match self.given {
                Some(Given {
                    elided: Some(_), ..
                }) => self.elided_bound(param, value),
                _ => value,
            };
            let value = self.put(value, substs);
            if !hides_any(tcx, self_ty) && !hides_any(tcx, value) {
                continue;
            }
            // With the trait's own lifetimes: `Out` of `De<'x>` may be nothing but `&'x str`.
            let mut args = vec![GenericArg::Ty(self_ty)];
            for arg in &bound.substs.0 {
                args.push(match *arg {
                    GenericArg::Ty(ty) => GenericArg::Ty(self.put(ty, substs)),
                    GenericArg::Region(region) => {
                        let region = match region {
                            Region::Erased => elided.unwrap_or(region),
                            region => region,
                        };
                        GenericArg::Region(self.put_region(region, substs))
                    }
                });
            }
            let have = self.ctxt.projection(bound.trait_, args, data.name);
            let have = self.put(have, &Substs::empty());
            let have = self.normalize(have);
            let value = self.normalize(value);
            if !unbound(tcx, have) {
                self.eq(have, value);
            }
        }
    }

    /// `region` at `substs`, as [`Self::put`] does it.
    pub(super) fn put_region(&mut self, region: Region, substs: &Substs) -> Region {
        match region {
            Region::Erased | Region::UNNAMED => infer(self.fresh()),
            Region::Param(index) => substs.region(index as usize).unwrap_or(infer(STATIC)),
            Region::Static => infer(STATIC),
            Region::Infer(_) => region,
        }
    }

    /// `ty` at `substs`, its elided regions fresh.
    pub(super) fn put(&mut self, ty: Ty, substs: &Substs) -> Ty {
        let mut next = self.next;
        let ty = with_captures(self.ctxt, ty);
        let ty = map(
            self.ctxt,
            ty,
            Site::Plain,
            false,
            &mut |region| match region {
                Region::Erased | Region::UNNAMED => {
                    next += 1;
                    infer(next - 1)
                }
                Region::Param(index) => match substs.region(index as usize) {
                    Some(region) => region,
                    None => infer(STATIC),
                },
                Region::Static => infer(STATIC),
                Region::Infer(_) => region,
            },
        );
        self.next = next;
        substs.subst(self.tcx(), ty)
    }

    /// `bound` at `substs` holds.
    pub(super) fn prove(&mut self, bound: &TraitRef, substs: &Substs, depth: u32) {
        let tcx = self.tcx();
        if depth > DEPTH_LIMIT {
            self.gap();
            return;
        }
        if is_fn_trait(self.ctxt, bound.trait_) {
            let Some((inputs, output)) = split(tcx, bound) else {
                return;
            };
            let self_ty = self.put(bound.self_ty, substs);
            let self_ty = self.normalize(self_ty);
            let lifetimes: Vec<u32> = (0..)
                .map_while(|index| substs.region(index).map(var))
                .collect();
            if !self.regions(self_ty)
                && !bound
                    .substs
                    .tys()
                    .any(|ty| substs.subst(tcx, ty).index() != ty.index() || hides_any(tcx, ty))
            {
                return;
            }
            let (ins, out) = self.instantiate(&inputs, output, false, true, &lifetimes);
            let mut wants = Vec::new();
            for ty in ins {
                let ty = substs.subst(tcx, ty);
                let ty = self.normalize(ty);
                self.assume_own(ty);
                wants.push(ty);
            }
            let out = substs.subst(tcx, out);
            let out = self.normalize(out);
            self.call_with(self_ty, &wants, out, true, false);
            return;
        }
        let self_ty = self.put(bound.self_ty, substs);
        let self_ty = self.normalize(self_ty);
        match self.ctxt.lang_name(bound.trait_) {
            Some("Static") => {
                let ty = self.unowned(self_ty);
                let mut longs = vars_of(tcx, ty);
                if self.of_impl {
                    longs.extend(self.owes(ty));
                }
                for long in longs {
                    self.outlives(long, STATIC);
                }
                return;
            }
            Some("Send" | "Sync") => return self.auto_holds(bound.trait_, self_ty, depth),
            Some("Sized" | "Drop") => return,
            _ => {}
        }
        let args: Vec<Ty> = bound.substs.tys().collect();
        let mut wants = Vec::new();
        for ty in self.any_elided(bound.trait_, self_ty, args, substs) {
            wants.push(self.normalize(ty));
        }
        // A trait's region arguments are part of the bound, and
        // invariant, so the impl's instantiation has to be the same region.
        let mut region_args: Vec<Region> = Vec::new();
        for arg in &bound.substs.0 {
            let GenericArg::Region(region) = arg else {
                continue;
            };
            let region = match *region {
                Region::Param(index) => match substs.region(index as usize) {
                    Some(region) => region,
                    None => infer(STATIC),
                },
                Region::Static => infer(STATIC),
                other => other,
            };
            region_args.push(region);
        }
        // Not skipped for a type that names no lifetime: an impl may ask for a call of it, or
        // of an associated type of it, with one that it does not take.
        // `impl Copy for Pin<'static>` makes `Pin<'a>: Copy` hold only
        // with `'a: 'static`. A copy operand carries that demand at its own
        // statement; this is the one a `T: Copy` bound makes with no operand
        // at all, as `needs(Pin { x: s })` does.
        if matches!(self.ctxt.lang_name(bound.trait_), Some("Copy")) {
            self.copy_static(self_ty);
        }
        self.holds(bound.trait_, self_ty, &wants, &region_args, depth);
    }

    /// `ty: Send` or `: Sync`, which typeck found without lifetimes: what the impls ask that
    /// make it hold for `ty` or a part of it, as `unsafe impl<T: 'static> Send for W<T>` does.
    pub(super) fn auto_holds(&mut self, trait_: DefId, ty: Ty, depth: u32) {
        /// A type can hold ever larger ones of itself.
        const MOST: usize = 1 << 14;
        // What an impl asks waits here as well, so a long way through the types is not deep.
        let outermost = self.auto_asked.is_empty();
        self.auto_next.push((trait_, ty));
        if !outermost {
            return;
        }
        while let Some((trait_, ty)) = self.auto_next.pop() {
            if !self.regions(ty) || !self.auto_asked.insert((trait_, ty)) {
                continue;
            }
            if self.auto_asked.len() > MOST {
                self.gap();
                break;
            }
            match self.select(trait_, ty, &[]) {
                Some(ImplSource::Builtin(_)) => self.auto_parts(trait_, ty),
                Some(ImplSource::Impl(..) | ImplSource::Param(_)) => {
                    self.holds(trait_, ty, &[], &[], depth + 1);
                }
                _ => {}
            }
        }
        self.auto_next.clear();
        self.auto_asked.clear();
    }

    /// The types that make `ty: Send` or `: Sync` hold, where no impl does.
    fn auto_parts(&mut self, trait_: DefId, ty: Ty) {
        let (ctxt, tcx) = (self.ctxt, self.tcx());
        let parts = match tcx.kind(ty) {
            TyKind::Ref(_, mutability, inner) => {
                let sync = (!mutability.is_mut())
                    .then(|| ctxt.first_named("Sync", DefKind::Trait))
                    .flatten();
                self.auto_next.push((sync.unwrap_or(trait_), inner));
                return;
            }
            TyKind::Tuple(items) => items,
            TyKind::Array(item, _) | TyKind::Slice(item) => vec![item],
            TyKind::Closure(_, substs) => substs.ty(0).into_iter().collect(),
            TyKind::Adt(def, substs) if ctxt.is_lang(def, "PhantomData") => {
                substs.ty(0).into_iter().collect()
            }
            TyKind::Adt(def, substs) => {
                let fields: Vec<Ty> = (ctxt.adt_def(def).iter())
                    .flat_map(|adt| &adt.variants)
                    .flat_map(|variant| &variant.fields)
                    .map(|field| field.ty)
                    .collect();
                (fields.into_iter())
                    .map(|field| {
                        let field = self.put(field, &substs);
                        self.normalize(field)
                    })
                    .collect()
            }
            TyKind::Opaque(def, index, substs) => {
                let Some(hidden) = ctxt.hidden_ty(def, index) else {
                    return;
                };
                vec![self.hidden_at(hidden, &substs)]
            }
            _ => return,
        };
        self.auto_next
            .extend(parts.into_iter().map(|ty| (trait_, ty)));
    }

    /// The type `hidden` behind an `impl Trait` that has `substs`. A lifetime of it that is
    /// not known is one of those that the `impl Trait` captures, so each of them outlives it.
    fn hidden_at(&mut self, hidden: Ty, substs: &Substs) -> Ty {
        let (ctxt, tcx) = (self.ctxt, self.tcx());
        let captured = regions_in(substs);
        let mut next = self.next;
        let first = next;
        let ty = with_captures(ctxt, hidden);
        let ty = map(ctxt, ty, Site::Inferred, false, &mut |region| {
            let known = match region {
                Region::Static => Some(infer(STATIC)),
                // As in `opaque_bounds`.
                Region::Param(index) => captured.get(2 + index as usize).copied(),
                _ => None,
            };
            known.unwrap_or_else(|| {
                next += 1;
                infer(next - 1)
            })
        });
        self.next = next;
        for unknown in first..next {
            for &long in &captured {
                self.outlives(var(long), unknown);
            }
        }
        let types = Substs(substs.tys().map(GenericArg::Ty).collect());
        let ty = types.subst(tcx, ty);
        self.normalize(ty)
    }

    /// The arguments `args` of a bound `self_ty: trait_` at `substs`, an elided
    /// lifetime of theirs any. The same bound has the same ones again: others would
    /// make each goal below a new one.
    fn any_elided(
        &mut self,
        trait_: DefId,
        self_ty: Ty,
        args: Vec<Ty>,
        substs: &Substs,
    ) -> Vec<Ty> {
        let (ctxt, tcx) = (self.ctxt, self.tcx());
        let args: Vec<Ty> = (args.into_iter())
            .map(|ty| {
                let named = &mut |region| match region {
                    Region::Param(index) => substs.region(index as usize).unwrap_or(infer(STATIC)),
                    Region::Static => infer(STATIC),
                    Region::Erased | Region::Infer(_) => region,
                };
                substs.subst(tcx, map(ctxt, ty, Site::Plain, false, named))
            })
            .collect();
        self.new_statement();
        let key = (trait_, self_ty, args);
        if let Some(found) = self.elided.get(&key) {
            return found.clone();
        }
        let mut out = Vec::new();
        for &ty in &key.2 {
            let mut next = self.next;
            let mut any = Vec::new();
            out.push(map(ctxt, ty, Site::Plain, false, &mut |region| {
                if region != Region::Erased {
                    return region;
                }
                any.push(next);
                next += 1;
                infer(next - 1)
            }));
            self.next = next;
            for &p in &any {
                self.origins.entry(p).or_insert(self.span);
            }
            self.placeholders.extend(any);
        }
        self.elided.insert(key, out.clone());
        out
    }

    /// Forgets what holds for one statement at the start of another.
    fn new_statement(&mut self) {
        if self.proved_at != self.span {
            self.proved_at = self.span;
            self.proved.clear();
            self.formed.clear();
            self.elided.clear();
        }
    }

    /// `ty` without the `impl Trait + 'static`s in it, whose bound says that they
    /// hold no borrow, whatever they capture.
    fn unowned(&self, ty: Ty) -> Ty {
        struct Unowned<'a, 'pkg>(&'a shiba_typeck::GlobalCtxt<'pkg>);
        impl shiba_types::Folder for Unowned<'_, '_> {
            fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
                if let TyKind::Opaque(def, index, _) = tcx.kind(ty) {
                    let bounds = self.0.opaque_bounds(def, index, &Substs::empty()).traits;
                    let is_static =
                        |bound: &TraitRef| self.0.lang_name(bound.trait_) == Some("Static");
                    if bounds.iter().any(is_static) {
                        return tcx.unit();
                    }
                }
                shiba_types::fold_ty(self, tcx, ty)
            }
        }
        shiba_types::Folder::fold_ty(&mut Unowned(self.ctxt), self.tcx(), ty)
    }

    /// The `trait_` that a `dyn` of `refs` implements at `args`: one it names,
    /// else a supertrait of one, at the arguments the `dyn` gives it.
    fn object_ref(&mut self, refs: &[TraitRef], trait_: DefId, args: &[Ty]) -> Option<TraitRef> {
        if let Some(own) = refs.iter().find(|r| r.trait_ == trait_) {
            return Some(own.clone());
        }
        let tcx = self.tcx();
        let supers: Vec<TraitRef> = shiba_typeck::elaborate(self.ctxt, refs.to_vec())
            .into_iter()
            .filter(|r| r.trait_ == trait_)
            .collect();
        // `trait Two: Put<i32> + Put<&'static str>` has it twice.
        let same = |r: &&TraitRef| {
            (r.substs.tys().zip(args)).all(|(have, &want)| erase(tcx, have) == erase(tcx, want))
        };
        let own = supers.iter().find(same).or(supers.first())?;
        // What the trait's declaration wrote, as regions of this body.
        let substs = (own.substs.0.iter())
            .map(|arg| match *arg {
                GenericArg::Ty(ty) => GenericArg::Ty(self.put(ty, &Substs::empty())),
                GenericArg::Region(Region::Erased | Region::UNNAMED) => {
                    GenericArg::Region(infer(self.fresh()))
                }
                region @ GenericArg::Region(_) => region,
            })
            .collect();
        Some(TraitRef {
            substs: Substs(substs),
            ..own.clone()
        })
    }

    /// Whether `binding` is of `reference`, whose regions are erased.
    pub(super) fn binds(&self, binding: &shiba_typeck::Binding, reference: &TraitRef) -> bool {
        Solver::new(self.ctxt, &self.infcx, &self.kinds)
            .with_bindings(&self.bindings)
            .binds(binding, reference, &self.env_erased)
    }

    /// The arguments of the trait `bound` that the `dyn` `self_ty` implements, for what
    /// the trait declares. What a supertrait clause elides is any lifetime.
    pub(super) fn object_substs(&mut self, self_ty: Ty, bound: &TraitRef) -> Substs {
        let mut args = Vec::new();
        for region in regions_in(&bound.substs) {
            args.push(GenericArg::Region(match region {
                Region::Erased | Region::UNNAMED => infer(self.fresh()),
                region => region,
            }));
        }
        for ty in bound.substs.tys() {
            args.push(GenericArg::Ty(self.put(ty, &Substs::empty())));
        }
        args.push(GenericArg::Ty(self_ty));
        Substs(args)
    }

    /// Whether the `dyn` `self_ty` of `refs` has `trait_` at `args`, up to lifetimes;
    /// `None` when that depends on a parameter.
    pub(super) fn object_at(
        &mut self,
        self_ty: Ty,
        refs: &[TraitRef],
        trait_: DefId,
        args: &[Ty],
    ) -> Option<bool> {
        let (ctxt, tcx) = (self.ctxt, self.tcx());
        let refs = refs.iter().map(|own| TraitRef {
            self_ty,
            ..own.clone()
        });
        let mut maybe = false;
        for bound in shiba_typeck::elaborate(ctxt, refs.collect()) {
            if bound.trait_ != trait_ {
                continue;
            }
            let (mut same, mut may) = (true, true);
            for (have, &want) in bound.substs.tys().zip(args) {
                let have = self.put(have, &Substs::empty());
                let have = self.normalize(have);
                same &= erase(tcx, have) == erase(tcx, want);
                may &= shiba_typeck::may_equal(tcx, have, want);
            }
            if same {
                return Some(true);
            }
            maybe |= may;
        }
        (!maybe).then_some(false)
    }

    /// What a trait of the `dyn` or `impl Trait` `self_ty` binds the associated type `name`
    /// of its supertrait `trait_` at `args` to: `trait Sub: Table<Key = i32>`.
    pub(super) fn object_item(
        &mut self,
        self_ty: Ty,
        refs: Vec<TraitRef>,
        (trait_, args): (DefId, &[Ty]),
        name: shiba_ast::Symbol,
    ) -> Option<shiba_typeck::Binding> {
        let (ctxt, tcx) = (self.ctxt, self.tcx());
        let refs = refs.into_iter().map(|own| TraitRef { self_ty, ..own });
        for bound in shiba_typeck::elaborate(ctxt, refs.collect()) {
            for binding in ctxt.own_bindings(bound.trait_) {
                let data = ctxt.pkg().def(binding.assoc);
                if data.name != name || data.parent != Some(trait_) {
                    continue;
                }
                let Some(want) = binding.reference(ctxt) else {
                    continue;
                };
                let substs = self.object_substs(self_ty, &bound);
                let same =
                    |have: Ty, want: Ty| erase(tcx, substs.subst(tcx, have)) == erase(tcx, want);
                if same(want.self_ty, self_ty)
                    && (want.substs.tys().zip(args)).all(|(have, &want)| same(have, want))
                {
                    let args = want.substs.0.iter().map(|arg| match *arg {
                        GenericArg::Ty(ty) => GenericArg::Ty(self.put(ty, &substs)),
                        GenericArg::Region(region) => GenericArg::Region(match region {
                            Region::Param(at) => substs.region(at as usize).unwrap_or(region),
                            region => region,
                        }),
                    });
                    let bound = TraitRef {
                        trait_: want.trait_,
                        self_ty,
                        substs: Substs(args.collect()),
                    };
                    return Some(shiba_typeck::Binding {
                        bound,
                        assoc: binding.assoc,
                        value: self.put(binding.value, &substs),
                    });
                }
            }
        }
        None
    }

    /// The bounds that the trait `own` of the `dyn` `self_ty`, and its supertraits,
    /// declare on their associated types, at what it binds them to: `type Key: 'static`
    /// is asked of `dyn Table<Key = &'a str>`, for no impl has been.
    fn object_items(&mut self, self_ty: Ty, own: &TraitRef, depth: u32) {
        let own = TraitRef {
            self_ty,
            ..own.clone()
        };
        let (ctxt, tcx) = (self.ctxt, self.tcx());
        let pkg = ctxt.pkg();
        for bound in shiba_typeck::elaborate(ctxt, vec![own]) {
            let mut substs: Option<Substs> = None;
            if !ctxt.own_bindings(bound.trait_).is_empty() {
                let substs = substs.insert(self.object_substs(self_ty, &bound));
                self.bound_items(bound.trait_, substs);
            }
            for &child in pkg.children(bound.trait_) {
                if pkg.def(child).kind != DefKind::AssocType {
                    continue;
                }
                if ctxt.predicates_of(child).is_empty() {
                    continue;
                }
                let substs = match &mut substs {
                    Some(substs) => substs,
                    none => none.insert(self.object_substs(self_ty, &bound)),
                };
                for want in ctxt.predicates_of(child) {
                    let ty = self.put(want.self_ty, substs);
                    let ty = self.normalize(ty);
                    if !unbound(tcx, ty) {
                        self.prove(want, substs, depth + 1);
                    }
                }
                self.bound_items(child, substs);
            }
        }
    }

    /// Whether no bound and no closure of this body decides which impl gives the goal.
    fn same_in_each_body(&self, (_, self_ty, args): &(DefId, Ty, Vec<Ty>)) -> bool {
        let tcx = self.tcx();
        let own = TyFlags::PARAM | TyFlags::INFER | TyFlags::PROJECTION | TyFlags::ERROR;
        let closed = |ty: Ty| {
            !tcx.flags(ty).intersects(own)
                && !any_part(tcx, ty, |part| {
                    matches!(tcx.kind_ref(part), TyKind::Closure(..) | TyKind::Opaque(..))
                })
        };
        closed(*self_ty)
            && args.iter().all(|&ty| closed(ty))
            && (self.env_erased.iter()).all(|bound| bound.self_ty.has_params(tcx))
    }

    pub(super) fn select(&mut self, trait_: DefId, self_ty: Ty, args: &[Ty]) -> Option<ImplSource> {
        let tcx = self.tcx();
        let self_ty = erase(tcx, self_ty);
        let args: Vec<Ty> = args.iter().map(|&ty| erase(tcx, ty)).collect();
        let key = (trait_, self_ty, args);
        if let Some(found) = self.selected.get(&key) {
            return found.clone();
        }
        let shared = self.same_in_each_body(&key).then(|| {
            let memo = self.ctxt.memo(self_ty, Selected::default);
            (memo, (trait_, key.2.clone()))
        });
        let before = shared.as_ref().and_then(|(memo, goal)| {
            let known = memo.0.lock().unwrap_or_else(PoisonError::into_inner);
            known.get(goal).cloned()
        });
        // Which impl it is was read by the body that asked first.
        if before.is_some() {
            self.ctxt.replay("the impl of a goal", &key);
        }
        let found = before.or_else(|| {
            let _keeping =
                (shared.as_ref()).and_then(|_| self.ctxt.keep("the impl of a goal", &key));
            let solver =
                Solver::new(self.ctxt, &self.infcx, &self.kinds).with_bindings(&self.bindings);
            let reference = TraitRef {
                trait_,
                self_ty,
                substs: Substs(key.2.iter().map(|&ty| GenericArg::Ty(ty)).collect()),
            };
            solver.select(&reference, &self.env_erased).ok()
        });
        if let (Some((memo, goal)), Some(found @ ImplSource::Impl(..))) = (shared, &found) {
            let mut known = memo.0.lock().unwrap_or_else(PoisonError::into_inner);
            known.insert(goal, found.clone());
        }
        self.missed |= found.is_none();
        self.selected.insert(key, found.clone());
        found
    }

    /// Relate `self_ty: trait_<args>` to what makes it hold; the impl's
    /// arguments when one does. `regions` are the bound's region arguments,
    /// invariant, which the impl's own must be.
    ///
    /// Once per statement for the same types and regions, since again
    /// adds nothing: a `Chain`'s `Item` asks what its bound has asked.
    pub(super) fn holds(
        &mut self,
        trait_: DefId,
        self_ty: Ty,
        args: &[Ty],
        regions: &[Region],
        depth: u32,
    ) -> Option<(DefId, Substs)> {
        self.new_statement();
        let goal = (trait_, self_ty, args.to_vec(), regions.to_vec());
        if let Some(found) = self.proved.get(&goal) {
            return found.clone();
        }
        let found = self.holds_inner(trait_, self_ty, args, regions, depth);
        if self.proved_at == self.span {
            self.proved.insert(goal, found.clone());
        }
        found
    }

    fn holds_inner(
        &mut self,
        trait_: DefId,
        self_ty: Ty,
        args: &[Ty],
        regions: &[Region],
        depth: u32,
    ) -> Option<(DefId, Substs)> {
        let tcx = self.tcx();
        let Some(source) = self.select(trait_, self_ty, args) else {
            if hides_any(tcx, self_ty) || args.iter().any(|&ty| hides_any(tcx, ty)) {
                self.gap();
            }
            return None;
        };
        match source {
            ImplSource::Impl(id, found) => {
                let header = self.ctxt.impl_trait_ref(id)?;
                let lifetimes = self.ctxt.lifetimes_above(Some(id));
                // The goal's own types and regions where the header names a
                // parameter: fresh ones would be equal to them, and make each
                // goal below a new one, 2^n of them for `n` traits with two
                // supertraits each.
                let mut own = Named::default();
                own.read(tcx, header.self_ty, self_ty);
                for (pattern, &want) in header.substs.tys().zip(args) {
                    own.read(tcx, pattern, want);
                }
                for (pattern, &want) in regions_in(&header.substs).into_iter().zip(regions) {
                    own.region(pattern, infer(var(want)));
                }
                let mut substs = Vec::new();
                for index in 0..lifetimes {
                    let region = match own.regions.get(&index) {
                        Some(&region) => region,
                        None => infer(self.fresh()),
                    };
                    substs.push(GenericArg::Region(region));
                }
                for (index, ty) in found.tys().enumerate() {
                    let ty = match own.types.get(&(index as u32)) {
                        Some(&own) if erase(tcx, own) == erase(tcx, ty) => own,
                        _ => self.renumber(ty),
                    };
                    substs.push(GenericArg::Ty(ty));
                }
                let substs = Substs(substs);
                let own = self.put(header.self_ty, &substs);
                self.eq(self_ty, own);
                for (pattern, &want) in header.substs.tys().zip(args) {
                    let have = self.put(pattern, &substs);
                    self.eq(have, want);
                }
                // The trait's region arguments, invariant: the impl
                // header's own (`impl G<'static>`) through the impl's substs.
                let mut haves = Vec::new();
                for arg in &header.substs.0 {
                    let GenericArg::Region(region) = *arg else {
                        continue;
                    };
                    haves.push(match region {
                        Region::Param(index) => match substs.region(index as usize) {
                            Some(region) => region,
                            None => infer(STATIC),
                        },
                        Region::Static => infer(STATIC),
                        Region::Erased | Region::UNNAMED => infer(self.fresh()),
                        Region::Infer(var) => Region::Infer(var),
                    });
                }
                for (&have, &want) in haves.iter().zip(regions) {
                    self.outlives(var(have), var(want));
                    self.outlives(var(want), var(have));
                }
                self.depth += 1;
                self.require(id, &substs, depth + 1);
                self.depth -= 1;
                Some((id, substs))
            }
            // What its `impl Trait` names.
            ImplSource::Param(_) if matches!(tcx.kind_ref(self_ty), TyKind::Opaque(..)) => {
                let TyKind::Opaque(def, index, own) = tcx.kind(self_ty) else {
                    return None;
                };
                let bounds = self.opaque_bounds(def, index, &own).traits;
                let same = |bound: &TraitRef| {
                    let (haves, wants) = (bound.substs.tys(), args.iter());
                    bound.trait_ == trait_
                        && (haves.map(|ty| erase(tcx, ty))).eq(wants.map(|&ty| erase(tcx, ty)))
                };
                let bounds = shiba_typeck::elaborate(self.ctxt, bounds);
                let Some(bound) = bounds.into_iter().find(same) else {
                    self.gap();
                    return None;
                };
                for (have, &want) in bound.substs.tys().zip(args) {
                    let have = self.own(have);
                    self.eq(have, want);
                }
                for (have, &want) in regions_in(&bound.substs).into_iter().zip(regions) {
                    let have = self.own_region(have);
                    self.region(have, want, Var::Inv);
                }
                None
            }
            ImplSource::Param(index) => {
                let bound = self.env.get(index as usize)?.clone();
                let own = self.own(bound.self_ty);
                self.eq(self_ty, own);
                for (pattern, &want) in bound.substs.tys().zip(args) {
                    let have = self.elided_bound(self_ty, pattern);
                    let have = self.own(have);
                    self.eq(have, want);
                }
                // The where-clause's region arguments, invariant too. The
                // env's arguments are the enclosing item's parameters, which are
                // the body's own named regions — `own` gives them their variables;
                // `var()` alone would read every one of them as `'static`.
                for (index, &want) in regions.iter().enumerate() {
                    let have = match bound.substs.region(index) {
                        // `'static` is what `prove` asks of a caller for it.
                        Some(Region::Erased) | None => {
                            self.elided_in(self_ty).unwrap_or(infer(STATIC))
                        }
                        Some(have) => have,
                    };
                    let have = var(self.own_region(have));
                    self.outlives(have, var(want));
                    self.outlives(var(want), have);
                }
                None
            }
            ImplSource::Object(_) => {
                if let TyKind::Dyn(refs, _, region) = tcx.kind(self_ty) {
                    if let Some(own) = self.object_ref(&refs, trait_, args) {
                        for (have, &want) in own.substs.tys().zip(args) {
                            self.eq(have, want);
                        }
                        self.object_items(self_ty, &own, depth);
                        // The object's own region arguments, invariant.
                        for (index, &want) in regions.iter().enumerate() {
                            let Some(have) = own.substs.region(index) else {
                                continue;
                            };
                            self.outlives(var(have), var(want));
                            self.outlives(var(want), var(have));
                        }
                    }
                    // The object's own lifetime is bounded by the
                    // trait's region argument, one way — `dyn P<'a>` needs
                    // `'a: 'x`, not `'a == 'x`. So
                    // `fn use_it<'a>(d: &dyn P<'a>) -> &'a str` is fine while
                    // `fn obj<'a>(d: &dyn P<'a>) -> &'static str` cannot return
                    // through it.
                    let have = var(region);
                    for &want in regions {
                        self.outlives(var(want), have);
                    }
                }
                None
            }
            // A closure, a tuple or an array clones its parts; what is `Copy` is only copied.
            ImplSource::Builtin(BuiltinImpl::Clone | BuiltinImpl::Copy) => {
                let parts = match tcx.kind(self_ty) {
                    TyKind::Closure(_, substs) => substs.ty(0).into_iter().collect(),
                    TyKind::Tuple(items) => items,
                    TyKind::Array(item, _) => vec![item],
                    _ => Vec::new(),
                };
                for part in parts {
                    self.holds(trait_, part, &[], &[], depth + 1);
                }
                None
            }
            _ => None,
        }
    }
}

pub(super) fn bounded(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    let tcx = ctxt.tcx();
    any_part(tcx, ty, |part| match tcx.kind_ref(part) {
        TyKind::Adt(def, _) => declares(ctxt, *def),
        // It may stand for one.
        TyKind::Projection { .. } => true,
        _ => false,
    })
}

/// Whether the struct or enum `def` declares a bound.
fn declares(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    let own = ctxt.generics_of(def);
    !own.outlives.is_empty()
        || !own.type_outlives.is_empty()
        || !ctxt.declared_proj_outlives(def).is_empty()
        || !ctxt.predicates_of(def).is_empty()
        || !ctxt.own_bindings(def).is_empty()
}

/// Whether `ty`, normalized, is an associated type that a `dyn` does not bind: nobody
/// knows it.
fn unbound(tcx: &TyCtxt<'_>, mut ty: Ty) -> bool {
    while let TyKind::Projection { substs, .. } = tcx.kind(ty) {
        let Some(inner) = substs.ty(0) else {
            return false;
        };
        ty = inner;
        if matches!(tcx.kind_ref(ty), TyKind::Dyn(..)) {
            return true;
        }
    }
    false
}

fn lifetime_of(lifetime: shiba_ast::Symbol, item: shiba_ast::Symbol) -> String {
    let name = lifetime.as_str().trim_start_matches('\'');
    format!("'{name} of the trait's `{item}`")
}

/// The impls that give a type the traits asked of it, in any body.
#[derive(Default)]
struct Selected(Mutex<FxHashMap<(DefId, Vec<Ty>), ImplSource>>);

/// What an impl header's parameters are in the types it was matched to, each at
/// its first place there.
#[derive(Default)]
struct Named {
    types: FxHashMap<u32, Ty>,
    regions: FxHashMap<u32, Region>,
}

impl Named {
    fn read(&mut self, tcx: &TyCtxt<'_>, pattern: Ty, ty: Ty) {
        match (tcx.kind(pattern), tcx.kind(ty)) {
            (TyKind::Param(index, _), _) => {
                self.types.entry(index).or_insert(ty);
            }
            (TyKind::Ref(have, _, pattern), TyKind::Ref(region, _, ty)) => {
                self.region(have, region);
                self.read(tcx, pattern, ty);
            }
            (TyKind::Ptr(_, pattern), TyKind::Ptr(_, ty))
            | (TyKind::Slice(pattern), TyKind::Slice(ty))
            | (TyKind::Array(pattern, _), TyKind::Array(ty, _)) => self.read(tcx, pattern, ty),
            (TyKind::Tuple(patterns), TyKind::Tuple(tys)) => {
                for (pattern, ty) in patterns.into_iter().zip(tys) {
                    self.read(tcx, pattern, ty);
                }
            }
            (TyKind::Adt(have, patterns), TyKind::Adt(id, substs)) if have == id => {
                for (pattern, ty) in patterns.tys().zip(substs.tys()) {
                    self.read(tcx, pattern, ty);
                }
                let regions = regions_in(&patterns).into_iter().zip(regions_in(&substs));
                for (pattern, region) in regions {
                    self.region(pattern, region);
                }
            }
            _ => {}
        }
    }

    fn region(&mut self, pattern: Region, region: Region) {
        if let (Region::Param(index), Region::Infer(_)) = (pattern, region) {
            if region != Region::UNNAMED {
                self.regions.entry(index).or_insert(region);
            }
        }
    }
}
