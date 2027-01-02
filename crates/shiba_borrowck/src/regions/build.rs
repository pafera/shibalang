//! Building a body's region constraints: variables for its locals and its
//! calls, and the edges between them.

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_hir::DefId;
use shiba_sir::Body;
use shiba_typeck::{GlobalCtxt, InferCtxt, OpaqueBounds};
use shiba_types::{Folder, GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyKind};

use super::relate::regions_in;
use super::ty::{erase, is_fn_trait, map, vars_of, with_captures, Site, Summaries, Var};
use super::{infer, var, Build, STATIC};

impl<'a, 'pkg> Build<'a, 'pkg> {
    pub(super) fn new(
        ctxt: &'a GlobalCtxt<'pkg>,
        body: &'a Body,
        summaries: &'a Summaries,
        parent: Option<DefId>,
    ) -> Build<'a, 'pkg> {
        let tcx: &'a TyCtxt<'pkg> = ctxt.tcx();
        let env: Vec<TraitRef> = parent
            .map(|def| shiba_typeck::param_env(ctxt, def))
            .unwrap_or_default();
        let env_erased = env.iter().map(|bound| erase_bound(tcx, bound)).collect();
        let named = ctxt.lifetimes_above(parent);
        let universals = 1 + named;
        // One region variable per type parameter, numbered above the
        // universal range so it is never reported as an undeclared `'a: 'b`.
        let mut param_vars = FxHashMap::default();
        let mut param_names = FxHashMap::default();
        if let Some(def) = parent {
            for (index, name) in ctxt.params_in_scope(def) {
                let var = universals + param_vars.len() as u32;
                param_vars.insert(index, var);
                param_names.insert(var, name.as_str().to_string());
            }
        }
        // One variable per projection the bounds or the locals name,
        // and per parameter with none above: typeck's ambiguous `I::Item`
        // (two parameters bounded by one trait) and a trait's `Self`.
        let mut projs: Vec<Ty> = Vec::new();
        let proj_outlives = parent.map_or_else(Vec::new, |def| ctxt.declared_proj_outlives(def));
        let mut stack: Vec<Ty> = (env.iter())
            .flat_map(|bound| std::iter::once(bound.self_ty).chain(bound.substs.tys()))
            .chain(proj_outlives.iter().map(|&(ty, _)| ty))
            .chain(body.locals.iter().map(|decl| decl.ty))
            .collect();
        let mut seen: FxHashSet<Ty> = FxHashSet::default();
        while let Some(ty) = stack.pop() {
            if !seen.insert(ty) {
                continue;
            }
            let opaque = match tcx.kind(ty) {
                TyKind::Projection { .. } => true,
                TyKind::Param(index, _) => !param_vars.contains_key(&index),
                _ => false,
            };
            if opaque {
                projs.push(ty);
            }
            stack.extend(super::free_parts(tcx, ty));
        }
        projs.sort_unstable();
        let mut proj_vars = FxHashMap::default();
        for &ty in &projs {
            let key = erase(tcx, ty);
            if !proj_vars.contains_key(&key) {
                let var = universals + (param_vars.len() + proj_vars.len()) as u32;
                proj_vars.insert(key, var);
                param_names.insert(var, key.display(tcx).to_string());
            }
        }
        let mut build = Build {
            ctxt,
            refused: None,
            body,
            summaries,
            infcx: InferCtxt::new(tcx),
            kinds: FxHashMap::default(),
            env,
            env_erased,
            bindings: parent
                .map(|def| shiba_typeck::body_bindings(ctxt, def))
                .unwrap_or_default(),
            selected: FxHashMap::default(),
            proved: FxHashMap::default(),
            proved_at: body.span,
            auto_asked: rustc_hash::FxHashSet::default(),
            auto_next: Vec::new(),
            elided: FxHashMap::default(),
            has_regions: FxHashMap::default(),
            has_bounds: FxHashMap::default(),
            forming: false,
            in_dyns: false,
            asked: Vec::new(),
            owed: FxHashMap::default(),
            formed: FxHashSet::default(),
            lenient: false,
            locals: Vec::new(),
            binds: Vec::new(),
            next: universals + (param_vars.len() + proj_vars.len()) as u32,
            universals,
            layers: shiba_types::Layers::default(),
            placeholders: FxHashSet::default(),
            impl_self: None,
            early: FxHashSet::default(),
            origins: FxHashMap::default(),
            known: FxHashSet::default(),
            swaps: Vec::new(),
            later: Vec::new(),
            noted: Vec::new(),
            edges: Vec::new(),
            spans: Vec::new(),
            span: body.span,
            loans: FxHashMap::default(),
            depth: 0,
            steps: None,
            endless: false,
            expanding: Vec::new(),
            no_end: None,
            named,
            opaque: None,
            hidden: FxHashMap::default(),
            of_impl: false,
            deep: false,
            missed: false,
            given: None,
            gaps: Vec::new(),
            owner: parent,
            param_vars,
            param_names,
            region_names: FxHashMap::default(),
            proj_vars,
            proj_parts: Vec::new(),
            implied: FxHashMap::default(),
        };
        // `T: 'static` is a `Static` marker bound in the parameter
        // environment (item.rs's `WhereBound` says so), not a `type_outlives`
        // entry: read it there, or `fn ok<T: Debug + 'static>` is refused.
        // A projection's `'static` bound is kept too, on its variable.
        let statics: Vec<u32> = build
            .env
            .iter()
            .filter(|bound| build.ctxt.lang_name(bound.trait_) == Some("Static"))
            .filter_map(|bound| match build.tcx().kind(bound.self_ty) {
                TyKind::Param(index, _) => (build.param_vars.get(&index))
                    .or_else(|| build.proj_vars.get(&bound.self_ty))
                    .copied(),
                TyKind::Projection { .. } => {
                    build.proj_vars.get(&erase(tcx, bound.self_ty)).copied()
                }
                _ => None,
            })
            .collect();
        for var in statics {
            // A declared bound is known, not a demand: `outlives` keeps an
            // edge *to* STATIC, and solve.rs reports those from a universal.
            build.known.insert((var, STATIC));
        }
        // `T: Trait<'r>` with `trait Trait<'a>: 'a` gives `T: 'r`; the
        // elaborated env carries supertraits with their arguments mapped.
        let mut implied = Vec::new();
        for bound in &build.env {
            let erased = erase(tcx, bound.self_ty);
            let var = match tcx.kind(bound.self_ty) {
                TyKind::Param(index, _) => build.param_vars.get(&index),
                _ => None,
            };
            let vars = match var.or_else(|| build.proj_vars.get(&erased)) {
                Some(&var) => vec![var],
                // `Wr<T>: Trait<'r>` gives `T: 'r`.
                None if matches!(tcx.kind_ref(bound.self_ty), TyKind::Adt(..)) => {
                    build.params_of(bound.self_ty)
                }
                None => continue,
            };
            for index in ctxt.trait_self_outlives(bound.trait_) {
                for &var in &vars {
                    match bound.substs.region(index as usize) {
                        Some(Region::Param(short)) => implied.push((var, 1 + short)),
                        Some(Region::Static) => implied.push((var, STATIC)),
                        _ => {}
                    }
                }
            }
        }
        build.known.extend(implied);
        for (ty, short) in proj_outlives {
            if let Some(&var) = build.proj_vars.get(&erase(tcx, ty)) {
                build.known.insert((var, 1 + short));
                continue;
            }
            // An impl's `Self: 'a` gives its parameters' (rustc's
            // outlives components; regions via `declared_self_outlives`).
            for var in build.params_of(ty) {
                build.known.insert((var, 1 + short));
            }
        }
        // Each projection's components, for `close`'s `P: 'r` rule.
        let mut parts: FxHashMap<u32, Option<Vec<u32>>> = FxHashMap::default();
        for &ty in &projs {
            let pv = build.proj_vars[&erase(tcx, ty)];
            // A parameter's own variable has no components: no rule.
            let mut own: Option<Vec<u32>> = None;
            if let TyKind::Projection {
                trait_,
                substs,
                name,
            } = tcx.kind(ty)
            {
                let mut list = Vec::new();
                let mut regions = Vec::new();
                // Not the lifetimes of `type Item<'x>`: uses with others share the
                // variable, and each has to outlive `'r` itself.
                for arg in ctxt.split_projection(trait_, name, &substs).0 {
                    match arg {
                        GenericArg::Region(region) => regions.push(*region),
                        GenericArg::Ty(ty) => {
                            super::ty::regions_of(tcx, *ty, &mut regions);
                            list.extend(build.params_of(*ty));
                        }
                    }
                }
                own = Some(list);
                for region in regions {
                    match (region, own.as_mut()) {
                        (Region::Static, _) | (_, None) => {}
                        (Region::Param(index), Some(list)) => list.push(1 + index),
                        _ => own = None,
                    }
                }
            }
            let entry = parts.entry(pv).or_insert_with(|| Some(Vec::new()));
            match (entry.as_mut(), own) {
                (Some(list), Some(own)) => list.extend(own),
                _ => *entry = None,
            }
        }
        let mut parts: Vec<(u32, Option<Vec<u32>>)> = parts.into_iter().collect();
        parts.sort_unstable();
        build.proj_parts = parts;
        // The `T: 'a` bounds the source declared are edges too.
        if let Some(def) = parent {
            for (index, short) in ctxt.declared_param_outlives(def) {
                if let Some(&var) = build.param_vars.get(&index) {
                    build.known.insert((var, 1 + short));
                }
            }
        }
        build
    }

    /// Takes the bounds of the trait's `method` at `substs` in place of those that
    /// the method of the impl `id` declares: a caller through the trait keeps no
    /// others.
    pub(super) fn assume_bounds(&mut self, id: DefId, method: DefId, substs: &Substs) {
        let (tcx, ctxt) = (self.tcx(), self.ctxt);
        let mut bounds = ctxt.predicates_of(id).to_vec();
        for bound in ctxt.predicates_of(method) {
            let args = bound.substs.0.iter().map(|arg| match *arg {
                GenericArg::Ty(ty) => GenericArg::Ty(substs.subst(tcx, ty)),
                GenericArg::Region(Region::Param(index)) => {
                    GenericArg::Region(substs.region(index as usize).unwrap_or(Region::Erased))
                }
                region @ GenericArg::Region(_) => region,
            });
            bounds.push(TraitRef {
                trait_: bound.trait_,
                self_ty: substs.subst(tcx, bound.self_ty),
                substs: Substs(args.collect()),
            });
        }
        self.assume_env(shiba_typeck::complete_env(ctxt, bounds));
        let mut bindings = ctxt.bindings_of(id);
        for binding in ctxt.bindings_of(method) {
            bindings.push(binding.subst(tcx, substs));
        }
        self.bindings = shiba_typeck::bindings_under(ctxt, &self.env, bindings);
        let params = (ctxt.declared_param_outlives(method).into_iter())
            .filter_map(|(param, short)| Some((substs.ty(param as usize)?, short)));
        let projections = (ctxt.declared_proj_outlives(method).into_iter())
            .map(|(ty, short)| (substs.subst(tcx, ty), short));
        for (ty, short) in params.chain(projections).collect::<Vec<_>>() {
            let Some(short) = substs.region(short as usize).map(var) else {
                continue;
            };
            let longs = self.given_by(ty);
            self.known
                .extend(longs.into_iter().map(|long| (long, short)));
        }
    }

    /// What lasts as long as a `ty` that is known to: its lifetimes and parameters.
    /// An associated type may last longer than what it is an associated type of.
    fn given_by(&self, ty: Ty) -> Vec<u32> {
        struct Owned;
        impl Folder for Owned {
            fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
                if matches!(tcx.kind_ref(ty), TyKind::Projection { .. }) {
                    return tcx.unit();
                }
                shiba_types::fold_ty(self, tcx, ty)
            }
        }
        let tcx = self.tcx();
        let mut longs = vars_of(tcx, Owned.fold_ty(tcx, ty));
        longs.extend(self.params_of(ty));
        longs
    }

    /// Gives each projection in `ty` that has none a variable, for bounds on it.
    pub(super) fn name_projections(&mut self, ty: Ty) {
        let tcx = self.tcx();
        let mut stack = vec![ty];
        while let Some(ty) = stack.pop() {
            stack.extend(super::free_parts(tcx, ty));
            let key = erase(tcx, ty);
            let TyKind::Projection { substs, .. } = tcx.kind(ty) else {
                continue;
            };
            if self.proj_vars.contains_key(&key) {
                continue;
            }
            let mut parts: Vec<u32> = regions_in(&substs).into_iter().map(var).collect();
            for arg in substs.tys() {
                parts.extend(vars_of(tcx, arg));
                parts.extend(self.owed_by(arg));
            }
            let own = self.fresh();
            self.proj_vars.insert(key, own);
            self.param_names.insert(own, key.display(tcx).to_string());
            self.proj_parts.push((own, Some(parts)));
        }
    }

    /// Takes `env` as the bounds that hold, with what it gives further on.
    pub(super) fn assume_env(&mut self, env: Vec<TraitRef>) {
        let (tcx, ctxt) = (self.tcx(), self.ctxt);
        self.env = if self.deep {
            shiba_typeck::deep_env(ctxt, env)
        } else {
            env
        };
        self.env_erased = (self.env.iter())
            .map(|bound| erase_bound(tcx, bound))
            .collect();
        self.selected.clear();
        self.proved.clear();
        self.formed.clear();
        for bound in self.env.clone() {
            if ctxt.lang_name(bound.trait_) == Some("Static") {
                let ty = self.own(bound.self_ty);
                let longs = self.given_by(ty);
                self.known
                    .extend(longs.into_iter().map(|long| (long, STATIC)));
            }
        }
    }

    pub(super) fn tcx(&self) -> &'a TyCtxt<'pkg> {
        self.ctxt.tcx()
    }

    pub(super) fn fresh(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }

    /// Every region of an inferred type a fresh variable.
    pub(super) fn renumber(&mut self, ty: Ty) -> Ty {
        let ty = with_captures(self.ctxt, ty);
        let mut next = self.next;
        let out = map(self.ctxt, ty, Site::Inferred, &mut |_| {
            next += 1;
            infer(next - 1)
        });
        self.next = next;
        self.objects_outlive(out);
        out
    }

    /// The regions the `impl Trait`s of a function capture, in the order
    /// `opaque_bounds` reads them, given its instantiated lifetimes and inputs
    /// and the regions an elided one of its output comes from.
    pub(super) fn captured(
        &mut self,
        lifetimes: &[u32],
        inputs: &[Ty],
        sources: &[u32],
    ) -> Vec<Region> {
        let mut sources = sources.to_vec();
        sources.sort_unstable();
        sources.dedup();
        let elided = match sources[..] {
            [one] => one,
            // Any that every source outlives, which the caller of this says.
            _ => self.fresh(),
        };
        let mut out = vec![infer(elided)];
        out.extend(lifetimes.iter().copied().map(infer));
        for &ty in inputs {
            out.extend(vars_of(self.tcx(), ty).into_iter().map(infer));
        }
        out
    }

    /// The bounds of an opaque type with the regions it captured. Those left
    /// erased are a `Fn` bound's own.
    pub(super) fn opaque_bounds(&self, def: DefId, index: u32, substs: &Substs) -> OpaqueBounds {
        let (ctxt, tcx) = (self.ctxt, self.tcx());
        let regions = regions_in(substs);
        let own = regions.first().copied().unwrap_or(infer(STATIC));
        let elided = regions.get(1).copied().unwrap_or(own);
        let region = |region: Region| match region {
            Region::Static => infer(STATIC),
            Region::Param(index) => regions.get(2 + index as usize).copied().unwrap_or(own),
            Region::Erased => elided,
            Region::Infer(_) => region,
        };
        let put = |ty: Ty, call: bool| {
            map(ctxt, ty, Site::Plain, &mut |r| match r {
                Region::Erased if call => r,
                r => region(r),
            })
        };
        let types = Substs(substs.tys().map(GenericArg::Ty).collect());
        let mut bounds = ctxt.opaque_bounds(def, index, &Substs::empty());
        let of = |bound: &mut TraitRef| {
            let call = is_fn_trait(ctxt, bound.trait_);
            for arg in &mut bound.substs.0 {
                *arg = match *arg {
                    GenericArg::Ty(ty) => GenericArg::Ty(types.subst(tcx, put(ty, call))),
                    GenericArg::Region(r) => GenericArg::Region(region(r)),
                };
            }
        };
        bounds.traits.iter_mut().for_each(of);
        for binding in &mut bounds.bindings {
            of(&mut binding.bound);
            binding.bound.self_ty = types.subst(tcx, binding.bound.self_ty);
            binding.value = types.subst(tcx, put(binding.value, false));
        }
        // `impl PartialEq` is `PartialEq` of the type itself, with the regions it captured.
        if !regions.is_empty() {
            let own = tcx.intern(TyKind::Opaque(def, index, substs.clone()));
            bounds.reveal(tcx, own, own);
        }
        bounds
    }

    /// Named and `'static` regions are the body's, others fresh.
    pub(super) fn own(&mut self, ty: Ty) -> Ty {
        self.own_at(ty, Site::Plain)
    }

    /// `own`, of a type that the body writes.
    pub(super) fn own_in_body(&mut self, ty: Ty) -> Ty {
        let out = self.own_at(ty, Site::Body);
        self.objects_outlive(out);
        out
    }

    /// `own`, of a type that a closure writes for a parameter.
    pub(super) fn own_bound(&mut self, ty: Ty) -> Ty {
        // Before `own`, a number that no region has yet for each it binds.
        let mut binds = std::mem::take(&mut self.binds);
        let ty = with_captures(self.ctxt, ty);
        let ty = map(self.ctxt, ty, Site::Plain, &mut |region| {
            if region != Region::Erased {
                return region;
            }
            binds.push(self.next);
            infer(self.fresh())
        });
        self.binds = binds;
        self.own(ty)
    }

    fn own_at(&mut self, ty: Ty, site: Site) -> Ty {
        let mut next = self.next;
        let named = self.named;
        let ty = with_captures(self.ctxt, ty);
        // One that a signature gives to an alias is in each place that the alias has it. In a
        // body each is inferred.
        let mut here = None;
        let out = map(self.ctxt, ty, site, &mut |region| match region {
            Region::Static => infer(STATIC),
            Region::Param(index) if index < named => infer(1 + index),
            Region::Infer(_) if !region.is_unknown() => region,
            Region::HERE if here.is_some() => here.unwrap_or(region),
            _ => {
                next += 1;
                if region == Region::HERE && site != Site::Body {
                    here = Some(infer(next - 1));
                }
                infer(next - 1)
            }
        });
        self.next = next;
        out
    }

    /// `&'r (dyn Tr + 'x)` needs `'x: 'r`, for each such type in `ty`.
    fn objects_outlive(&mut self, ty: Ty) {
        let tcx = self.tcx();
        let mut stack = vec![ty];
        while let Some(ty) = stack.pop() {
            if let TyKind::Ref(Region::Infer(short), _, inner) = tcx.kind(ty) {
                if let TyKind::Dyn(_, _, Region::Infer(long)) = tcx.kind(inner) {
                    self.outlives(long.0, short.0);
                }
            }
            stack.extend(super::free_parts(tcx, ty));
        }
    }

    /// A named region of the body's own, as `own` gives it (`Param` below the
    /// body's own count is one of them; anything else is fresh).
    pub(super) fn own_region(&mut self, region: Region) -> Region {
        match region {
            Region::Static => infer(STATIC),
            Region::Param(index) if index < self.named => infer(1 + index),
            Region::Infer(_) if !region.is_unknown() => region,
            _ => infer(self.fresh()),
        }
    }

    pub(super) fn regions(&mut self, ty: Ty) -> bool {
        if let Some(&found) = self.has_regions.get(&ty) {
            return found;
        }
        let found = !vars_of(self.tcx(), ty).is_empty();
        self.has_regions.insert(ty, found);
        found
    }

    /// `long: short`.
    pub(super) fn outlives(&mut self, long: u32, short: u32) {
        if long == short || long == STATIC || self.known.contains(&(long, short)) {
            return;
        }
        self.edges.push((long, short));
        self.spans.push(self.span);
    }

    pub(super) fn region(&mut self, a: Region, b: Region, at: Var) {
        let (a, b) = (var(a), var(b));
        if matches!(at, Var::Co | Var::Inv) {
            self.outlives(a, b);
        }
        if matches!(at, Var::Contra | Var::Inv) {
            self.outlives(b, a);
        }
    }

    pub(super) fn sub(&mut self, have: Ty, want: Ty) {
        self.relate(have, want, Var::Co);
    }

    pub(super) fn eq(&mut self, have: Ty, want: Ty) {
        self.relate(have, want, Var::Inv);
    }
}

/// `bound` as the solver selects by it: without its regions.
fn erase_bound(tcx: &TyCtxt<'_>, bound: &TraitRef) -> TraitRef {
    let args = bound.substs.tys().map(|ty| GenericArg::Ty(erase(tcx, ty)));
    TraitRef {
        trait_: bound.trait_,
        self_ty: erase(tcx, bound.self_ty),
        substs: Substs(args.collect()),
    }
}
