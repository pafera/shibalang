//! Proving the bounds a call needs: selecting an impl, and relating the
//! regions it names.

use shiba_hir::{DefId, DefKind};
use shiba_typeck::{ImplSource, Solver, DEPTH_LIMIT};
use shiba_types::{GenericArg, Region, Substs, TraitRef, Ty, TyKind};

use super::project::rigid;
use super::relate::regions_in;
use super::ty::{
    capture, erase, is_fn_trait, map, opaque_method, vars_of, with_captures, Site, Var,
};
use super::{hides_any, hides_fn, infer, opaque_regions, split, var, Build, STATIC};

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
        let (inputs, mut output, sources) =
            self.instantiate_from(&sig.inputs, sig.output, sig.has_self, false, &lifetimes);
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
        for (long, short) in ctxt.declared_outlives(def) {
            if let (Some(&long), Some(&short)) =
                (lifetimes.get(long as usize), lifetimes.get(short as usize))
            {
                self.outlives(long, short);
            }
        }
        for long in ctxt.declared_static(def) {
            if let Some(&long) = lifetimes.get(long as usize) {
                self.outlives(long, STATIC);
            }
        }
        self.params_outlive(def, &substs);
        self.stores(def, &ins);
        for id in std::iter::successors(Some(def), |&id| ctxt.pkg().def(id).parent) {
            for bound in ctxt.predicates_of(id) {
                self.prove(bound, &substs, 0);
            }
            if ctxt.pkg().def(id).kind == DefKind::Trait {
                let bound = TraitRef {
                    trait_: id,
                    self_ty: shiba_typeck::trait_self(ctxt, id),
                    substs: ctxt.generics_of(id).identity(tcx),
                };
                self.prove(&bound, &substs, 0);
            }
        }
        self.bound_items(def, &substs);
        Some((ins, out))
    }

    /// The bounds `T: 'a` that `def` declares hold at `substs`: `F: 'a` lets a
    /// callee, or a method of an impl, put its `F` in a `Box<dyn Tr + 'a>`.
    fn params_outlive(&mut self, def: DefId, substs: &Substs) {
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
            for long in vars_of(tcx, ty).into_iter().chain(self.owed_by(ty)) {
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
        for (param, assoc, value) in self.ctxt.bindings_of(def) {
            let data = self.ctxt.pkg().def(assoc);
            let Some(trait_) = data.parent else { continue };
            let self_ty = substs.subst(tcx, param);
            let value = self.put(value, substs);
            if !self.regions(self_ty) && !self.regions(value) {
                continue;
            }
            // The trait's other arguments are in the predicate.
            let mut args = vec![GenericArg::Ty(self_ty)];
            if let Some(bound) = self
                .ctxt
                .predicates_of(def)
                .iter()
                .find(|bound| bound.trait_ == trait_ && bound.self_ty == param)
            {
                for ty in bound.substs.tys() {
                    let ty = self.put(ty, substs);
                    args.push(GenericArg::Ty(ty));
                }
            }
            let have = tcx.intern(TyKind::Projection {
                trait_,
                substs: Substs(args),
                name: data.name,
            });
            let have = self.normalize(have);
            let value = self.normalize(value);
            self.eq(have, value);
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
            self.call(self_ty, &wants, out, true);
            return;
        }
        let self_ty = self.put(bound.self_ty, substs);
        let self_ty = self.normalize(self_ty);
        match self.ctxt.lang_name(bound.trait_) {
            Some("Static") => {
                for long in vars_of(tcx, self_ty) {
                    self.outlives(long, STATIC);
                }
                return;
            }
            Some("Send" | "Sync" | "Sized" | "Drop") => return,
            _ => {}
        }
        let args: Vec<Ty> = bound.substs.tys().collect();
        // An elided lifetime of a bound is any.
        let mut wants = Vec::new();
        for ty in args {
            let mut next = self.next;
            let mut any = Vec::new();
            let ty = map(
                self.ctxt,
                ty,
                Site::Plain,
                false,
                &mut |region| match region {
                    Region::Erased => {
                        any.push(next);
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
            for &p in &any {
                self.origins.entry(p).or_insert(self.span);
            }
            self.placeholders.extend(any);
            let ty = substs.subst(tcx, ty);
            wants.push(self.normalize(ty));
        }
        // A `fn` type hides its regions, but its binder is matched too.
        let mut any = self.regions(self_ty) || hides_fn(tcx, self_ty);
        for &ty in &wants {
            any |= self.regions(ty) || hides_fn(tcx, ty);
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
            any |= !matches!(region, Region::Infer(_));
            region_args.push(region);
        }
        if !any && region_args.is_empty() {
            return;
        }
        // `impl Copy for Pin<'static>` makes `Pin<'a>: Copy` hold only
        // with `'a: 'static`. A copy operand carries that demand at its own
        // statement; this is the one a `T: Copy` bound makes with no operand
        // at all, as `needs(Pin { x: s })` does.
        if matches!(self.ctxt.lang_name(bound.trait_), Some("Copy")) {
            self.copy_static(self_ty);
        }
        self.holds(bound.trait_, self_ty, &wants, &region_args, depth);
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
                GenericArg::Region(Region::Erased) => GenericArg::Region(infer(self.fresh())),
                region @ GenericArg::Region(_) => region,
            })
            .collect();
        Some(TraitRef {
            substs: Substs(substs),
            ..own.clone()
        })
    }

    pub(super) fn select(&mut self, trait_: DefId, self_ty: Ty, args: &[Ty]) -> Option<ImplSource> {
        let tcx = self.tcx();
        let self_ty = erase(tcx, self_ty);
        let args: Vec<Ty> = args.iter().map(|&ty| erase(tcx, ty)).collect();
        let key = (trait_, self_ty, args);
        if let Some(found) = self.selected.get(&key) {
            return found.clone();
        }
        let solver = Solver::new(self.ctxt, &self.infcx, &self.kinds).with_bindings(&self.bindings);
        let reference = TraitRef {
            trait_,
            self_ty,
            substs: Substs(key.2.iter().map(|&ty| GenericArg::Ty(ty)).collect()),
        };
        let found = solver.select(&reference, &self.env_erased).ok();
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
        if self.proved_at != self.span {
            self.proved_at = self.span;
            self.proved.clear();
        }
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
            if self.regions(self_ty) || args.iter().any(|&ty| self.regions(ty)) {
                self.gap();
            }
            return None;
        };
        match source {
            ImplSource::Impl(id, found) => {
                let header = self.ctxt.impl_trait_ref(id)?;
                let lifetimes = self.ctxt.lifetimes_above(Some(id));
                let mut substs = Vec::new();
                for _ in 0..lifetimes {
                    substs.push(GenericArg::Region(infer(self.fresh())));
                }
                for ty in found.tys() {
                    substs.push(GenericArg::Ty(self.renumber(ty)));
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
                        Region::Erased => infer(self.fresh()),
                        Region::Infer(var) => Region::Infer(var),
                    });
                }
                for (&have, &want) in haves.iter().zip(regions) {
                    self.outlives(var(have), var(want));
                    self.outlives(var(want), var(have));
                }
                for (long, short) in self.ctxt.declared_outlives(id) {
                    if let (Some(long), Some(short)) =
                        (substs.region(long as usize), substs.region(short as usize))
                    {
                        self.outlives(var(long), var(short));
                    }
                }
                // A declared `'b: 'static` is a constraint on the impl.
                for long in self.ctxt.declared_static(id) {
                    if let Some(long) = substs.region(long as usize) {
                        self.outlives(var(long), STATIC);
                    }
                }
                self.params_outlive(id, &substs);
                for bound in self.ctxt.predicates_of(id) {
                    self.prove(bound, &substs, depth + 1);
                }
                self.depth += 1;
                self.bound_items(id, &substs);
                self.depth -= 1;
                Some((id, substs))
            }
            // What its `impl Trait` names.
            ImplSource::Param(_) if matches!(tcx.kind(self_ty), TyKind::Opaque(..)) => {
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
            _ => None,
        }
    }
}
