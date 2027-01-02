//! Normalizing a projection to the type an impl says, and relating a call's
//! arguments to its signature.

use shiba_ast::Mutability;
use shiba_hir::{DefId, DefKind};
use shiba_typeck::{parts, Binding, ImplSource, Solver, DEPTH_LIMIT};
use shiba_types::{GenericArg, Region, Substs, TraitRef, Ty, TyFlags, TyKind};

use super::relate::regions_in;
use super::ty::{
    capture, captures, erase, is_fn_trait, map_in, opaque_method, region_count, regions_of, Site,
};
use super::{infer, split, Build, Gap, NoEnd, STATIC};

/// How many types one call of `normalize` may look at, for an associated type whose
/// arguments grow at each step. The fixtures and packages stay below 100, but a deep nest
/// with many `where` clauses looks at each level again and again.
const STEP_LIMIT: u32 = 1 << 16;

/// How many lifetimes a type may hold that still names an associated type: they are listed
/// one by one, and a type that holds itself twice doubles them at each step.
const REGION_LIMIT: usize = 1 << 18;

/// How often an associated type may be met inside of what it is: its lifetimes may differ
/// a few times, but one bound to a pair of itself doubles at each step.
const REPEAT_LIMIT: usize = 8;

impl Build<'_, '_> {
    /// `ty` with each associated type replaced by what it is known to be.
    pub(super) fn normalize(&mut self, ty: Ty) -> Ty {
        let outermost = self.steps.is_none();
        if outermost {
            self.steps = Some(0);
        }
        let out = self.normalize_part(ty);
        if outermost {
            self.steps = None;
            // The way there is long, and says nothing.
            if self.endless {
                return ty;
            }
        }
        out
    }

    /// Reports that `normalize` stopped early: an associated type has no end, or the type is
    /// too deep.
    fn cut_short(&mut self) {
        // One that is only deep, or has many parts, is not said to have no end: what an impl
        // gives must take as many steps as typeck allows. What a bound says is the same for
        // every type, so one that grew does so for ever.
        let tcx = self.tcx();
        let far = self.expanding.len() >= DEPTH_LIMIT as usize;
        let by_bound = |ty: Ty| match tcx.kind(ty) {
            TyKind::Projection { substs, .. } => (substs.ty(0))
                .is_some_and(|of| rigid(tcx, of) || matches!(tcx.kind(of), TyKind::Opaque(..))),
            _ => false,
        };
        let item = |ty: Ty| match tcx.kind(ty) {
            TyKind::Projection { trait_, name, .. } => Some((trait_, name)),
            _ => None,
        };
        let again = (self.expanding.iter().enumerate()).rfind(|&(at, &ty)| {
            let mut before = self.expanding[..at].iter();
            before.any(|&other| {
                other == ty
                    || (self.endless
                        && (far || by_bound(ty))
                        && item(ty) == item(other)
                        && parts(tcx, ty) > parts(tcx, other))
            })
        });
        let item = again.and_then(|(_, &ty)| {
            let (trait_, name) = item(ty)?;
            Some(NoEnd {
                trait_,
                name,
                bound: by_bound(ty),
            })
        });
        // Everything stops after the first, which is the one to name.
        if self.endless {
            self.no_end = self.no_end.or(item);
        }
        self.gaps.push(Gap {
            span: self.span,
            no_end: if self.endless { self.no_end } else { item },
        });
    }

    fn normalize_part(&mut self, ty: Ty) -> Ty {
        let tcx = self.tcx();
        if !tcx.flags(ty).intersects(TyFlags::PROJECTION) {
            return ty;
        }
        if let Some(steps) = &mut self.steps {
            *steps += 1;
            self.endless |= *steps > STEP_LIMIT;
        }
        // What is beside it may be as deep, and beside that again.
        self.endless |= self.depth > DEPTH_LIMIT;
        if self.endless {
            self.cut_short();
            return ty;
        }
        self.depth += 1;
        let kind = match tcx.kind(ty) {
            TyKind::Ref(r, m, inner) => TyKind::Ref(r, m, self.normalize(inner)),
            TyKind::Ptr(m, inner) => TyKind::Ptr(m, self.normalize(inner)),
            TyKind::Slice(inner) => TyKind::Slice(self.normalize(inner)),
            TyKind::Array(inner, len) => TyKind::Array(self.normalize(inner), len),
            TyKind::Tuple(items) => {
                TyKind::Tuple(items.into_iter().map(|ty| self.normalize(ty)).collect())
            }
            TyKind::Adt(id, substs) => TyKind::Adt(id, self.normalize_args(&substs)),
            TyKind::Closure(id, substs) => TyKind::Closure(id, self.normalize_args(&substs)),
            TyKind::FnDef(id, substs) => TyKind::FnDef(id, self.normalize_args(&substs)),
            TyKind::Opaque(id, index, substs) => {
                TyKind::Opaque(id, index, self.normalize_args(&substs))
            }
            TyKind::FnPtr(inputs, output) => {
                let around = self.layers;
                self.layers = around.enter(true);
                let inputs = inputs.into_iter().map(|ty| self.normalize(ty)).collect();
                let output = self.normalize(output);
                self.layers = around;
                TyKind::FnPtr(inputs, output)
            }
            TyKind::Dyn(mut refs, mut bindings, region) if self.in_dyns => {
                let around = self.layers;
                if shiba_types::is_layer(tcx, ty) {
                    let binds = refs.iter().any(|one| is_fn_trait(self.ctxt, one.trait_));
                    self.layers = around.enter(binds);
                }
                for reference in &mut refs {
                    reference.substs = self.normalize_args(&reference.substs);
                }
                for (_, value) in &mut bindings {
                    *value = self.normalize(*value);
                }
                self.layers = around;
                TyKind::Dyn(refs, bindings, region)
            }
            TyKind::Projection {
                trait_,
                substs,
                name,
            } => {
                let substs = self.normalize_args(&substs);
                let out = self.project_in_fn(trait_, &substs, name).or_else(|| {
                    // What an impl asks is of no `fn` type around this.
                    let around = std::mem::take(&mut self.layers);
                    let out = self.project(trait_, &substs, name);
                    self.layers = around;
                    out
                });
                self.depth -= 1;
                return match out {
                    Some(out) if out != ty => {
                        let erased = erase(tcx, ty);
                        let met = self.expanding.iter().filter(|&&one| one == erased).count();
                        // Each may be of a larger type than the last: typeck stops here too.
                        let far = self.expanding.len() >= DEPTH_LIMIT as usize;
                        self.endless |= tcx.flags(out).intersects(TyFlags::PROJECTION)
                            && (met >= REPEAT_LIMIT
                                || far
                                || region_count(tcx, out) > REGION_LIMIT);
                        self.expanding.push(erased);
                        let out = self.normalize(out);
                        self.expanding.pop();
                        out
                    }
                    _ => tcx.intern(TyKind::Projection {
                        trait_,
                        substs,
                        name,
                    }),
                };
            }
            _ => {
                self.depth -= 1;
                return ty;
            }
        };
        self.depth -= 1;
        tcx.intern(kind)
    }

    pub(super) fn normalize_args(&mut self, substs: &Substs) -> Substs {
        Substs(
            substs
                .0
                .iter()
                .map(|arg| match arg {
                    GenericArg::Ty(ty) => GenericArg::Ty(self.normalize(*ty)),
                    other @ GenericArg::Region(_) => *other,
                })
                .collect(),
        )
    }

    /// The arguments of `binding`'s bound are `args`, with the same lifetimes: what
    /// `T: Tab<&'static u8, Key = &'static u8>` binds is not the `Key` of `Tab<&'a u8>`.
    fn eq_args(&mut self, binding: &Binding, args: &[Ty], named: &[Region]) {
        let Some(bound) = binding.reference(self.ctxt) else {
            return;
        };
        let tcx = self.tcx();
        // The lifetimes of `T: Tab<'a, Key = u8>` itself.
        let theirs = (bound.substs.0.iter()).filter_map(|arg| match *arg {
            GenericArg::Region(region) => Some(region),
            GenericArg::Ty(_) => None,
        });
        for (theirs, &ours) in theirs.zip(named) {
            let borrow = |region| tcx.intern(TyKind::Ref(region, Mutability::Not, tcx.unit()));
            let theirs = self.own(borrow(theirs));
            self.eq(theirs, borrow(ours));
        }
        for (theirs, &ours) in bound.substs.tys().zip(args) {
            if theirs != ours {
                let theirs = self.own(theirs);
                let theirs = self.normalize(theirs);
                self.eq(theirs, ours);
            }
        }
    }

    /// What an impl has for an associated type that holds a lifetime which a `fn` type around
    /// it binds: that one is no region of the body.
    fn project_in_fn(
        &mut self,
        trait_: DefId,
        substs: &Substs,
        name: shiba_ast::Symbol,
    ) -> Option<Ty> {
        let of_fn = |region: &Region| *region == Region::Erased || !self.layers.outside(*region);
        if !self.layers.bind() {
            return None;
        }
        let mut regions = Vec::new();
        for arg in &substs.0 {
            match *arg {
                GenericArg::Region(region) => regions.push(region),
                GenericArg::Ty(ty) => regions_of(self.tcx(), ty, &mut regions),
            }
        }
        if !regions.iter().any(of_fn) {
            return None;
        }
        let (args_of, items) = self.ctxt.split_projection(trait_, name, substs);
        let self_ty = args_of.iter().find_map(|arg| match *arg {
            GenericArg::Ty(ty) => Some(ty),
            GenericArg::Region(_) => None,
        })?;
        let mut rest: Vec<GenericArg> = args_of.to_vec();
        let at = rest
            .iter()
            .position(|arg| *arg == GenericArg::Ty(self_ty))?;
        rest.remove(at);
        let reference = TraitRef {
            trait_,
            self_ty,
            substs: Substs(rest),
        };
        let found = Solver::new(self.ctxt, &self.infcx, &self.kinds)
            .with_bindings(&self.bindings)
            .impl_type(&reference, name, items, &self.env_erased)?;
        let (layers, mut next) = (self.layers, self.next);
        let found = map_in(
            self.ctxt,
            found,
            Site::Plain,
            layers,
            &mut |region| match region {
                Region::Static => infer(STATIC),
                Region::Infer(_) if !region.is_unknown() => region,
                _ => {
                    next += 1;
                    infer(next - 1)
                }
            },
        );
        self.next = next;
        Some(found)
    }

    pub(super) fn project(
        &mut self,
        trait_: DefId,
        substs: &Substs,
        name: shiba_ast::Symbol,
    ) -> Option<Ty> {
        let tcx = self.tcx();
        let pkg = self.ctxt.pkg();
        let self_ty = substs.ty(0)?;
        if let Some(own) = &self.given {
            if (own.trait_, own.name) == (trait_, name) && own.self_ty == erase(tcx, self_ty) {
                return Some(own.ty);
            }
        }
        let args: Vec<Ty> = substs.tys().skip(1).collect();
        let reference = TraitRef {
            trait_,
            self_ty: erase(tcx, self_ty),
            substs: Substs((args.iter().map(|&ty| GenericArg::Ty(erase(tcx, ty)))).collect()),
        };
        // The projection's trait lifetimes, when the caller has made them regions.
        let mut named: Vec<Region> = Vec::new();
        let (args_of, items) = self.ctxt.split_projection(trait_, name, substs);
        for arg in args_of {
            match *arg {
                GenericArg::Region(Region::Static) => named.push(infer(STATIC)),
                GenericArg::Region(region @ Region::Infer(_)) => named.push(region),
                GenericArg::Region(_) => {
                    named.clear();
                    break;
                }
                GenericArg::Ty(_) => {}
            }
        }
        // What a trait method's `impl Trait` captured comes after them.
        named.truncate(self.ctxt.lifetimes_above(Some(trait_)) as usize);
        let is = |assoc: DefId| {
            let data = pkg.def(assoc);
            data.name == name && data.parent == Some(trait_)
        };
        match tcx.kind(self_ty) {
            TyKind::Opaque(def, index, own) => {
                let bounds = self.opaque_bounds(def, index, &own);
                let found = (bounds.bindings.iter())
                    .find(|b| is(b.assoc) && self.binds(&b.of(self_ty), &reference));
                if let Some(found) = found.cloned() {
                    self.eq_args(&found, &args, &named);
                    return Some(found.value);
                }
                let found = self.object_item(self_ty, bounds.traits, (trait_, &args), name);
                if let Some(found) = found {
                    self.eq_args(&found, &args, &named);
                    return Some(found.value);
                }
                // Else an impl for all types says it, as that of `IntoIterator` for
                // each `Iterator`.
            }
            TyKind::Dyn(refs, bindings, ..) => {
                let found = bindings.iter().find(|b| is(b.0)).map(|b| b.1);
                if found.is_some() && args.is_empty() {
                    return found;
                }
                // An impl says it for the trait at other arguments.
                match self.object_at(self_ty, &refs, trait_, &args) {
                    Some(true) => {
                        return found.or_else(|| {
                            let item = self.object_item(self_ty, refs, (trait_, &args), name);
                            item.map(|binding| binding.value)
                        });
                    }
                    None => return None,
                    Some(false) => {}
                }
            }
            TyKind::Param(..) | TyKind::Projection { .. } => {
                let found = self
                    .bindings
                    .iter()
                    .find(|b| is(b.assoc) && self.binds(b, &reference))
                    .cloned();
                if let Some(binding) = found {
                    self.eq_args(&binding, &args, &named);
                    let (of, found) = (binding.bound.self_ty, binding.value);
                    // `V::View<'static>: Iterator<Item = &'static str>` says nothing
                    // of another `V::View<'x>`.
                    if matches!(tcx.kind_ref(self_ty), TyKind::Projection { .. }) {
                        let of = self.own(of);
                        self.eq(self_ty, of);
                    }
                    let found = self.elided_bound(self_ty, found);
                    return Some(self.own(found));
                }
            }
            _ => {}
        }
        let found = (|| {
            let (id, own) = self.holds(trait_, self_ty, &args, &named, 0)?;
            let mut ty = self.ctxt.impl_assoc_ty(id, name)?;
            // The `impl Trait` of the impl's method holds the impl's lifetimes.
            if let Some((method, _)) = opaque_method(self.ctxt, trait_, name) {
                let named = pkg.def(method).name;
                let item = (pkg.children(id).iter().copied()).find(|&item| {
                    let data = pkg.def(item);
                    data.kind == DefKind::AssocFn && data.name == named
                });
                if let Some(item) = item {
                    let mut captured = vec![Region::UNNAMED; 1 + captures(self.ctxt, item)];
                    for (at, region) in captured.iter_mut().skip(2).zip(regions_in(&own)) {
                        *at = region;
                    }
                    ty = capture(self.ctxt, item, ty, &captured);
                }
            }
            // The lifetimes of `type Item<'x>` come after the impl's.
            let mut own = own;
            for arg in items {
                own.0.push(match arg {
                    GenericArg::Region(Region::Static) => GenericArg::Region(infer(STATIC)),
                    GenericArg::Region(Region::Infer(_)) => *arg,
                    _ => GenericArg::Region(infer(self.fresh())),
                });
            }
            Some(self.put(ty, &own))
        })();
        // A projection of a type with a concrete head that no impl
        // answers is a gap. A rigid head — a parameter, or a projection over
        // one — has no impl to select until monomorphization, so `None` there
        // is the answer, not a gap.
        // A `dyn` is the spec's `Object` carve-out (`holds` answers it), and a
        // rigid head has no impl to select yet: neither is a gap.
        if found.is_none()
            && !rigid(tcx, self_ty)
            && !matches!(tcx.kind_ref(self_ty), TyKind::Dyn(..))
            // Nor is `where Pair<N, A>: Pow`, which a caller answers.
            && (!self.lenient
                || !matches!(self.select(trait_, self_ty, &args), Some(ImplSource::Param(_))))
        {
            self.gap();
        }
        found
    }

    /// Call `callee` on values of `args`; the result is used as `out`.
    pub(super) fn call(&mut self, callee: Ty, args: &[Ty], out: Ty) {
        self.call_with(callee, args, out, false, true);
    }

    /// `call`, with a result that is `out` when `exact`. Not `now`: `callee` becomes another
    /// callable, which is called with `args` later.
    pub(super) fn call_with(&mut self, callee: Ty, args: &[Ty], out: Ty, exact: bool, now: bool) {
        crate::tally(1);
        let tcx = self.tcx();
        let (inputs, output) = match tcx.kind(callee) {
            TyKind::FnDef(def, substs) => {
                let Some(found) = self.item(def, &substs, true) else {
                    self.gap();

                    return;
                };
                found
            }
            TyKind::FnPtr(inputs, output) => self.instantiate(&inputs, output, false, false, &[]),
            TyKind::Closure(def, substs) => {
                // `closure` reports the gap itself.
                let Some(found) = self.closure(def, &substs) else {
                    return;
                };
                found
            }
            TyKind::Dyn(refs, ..) => {
                let Some(found) = refs
                    .iter()
                    .filter(|r| is_fn_trait(self.ctxt, r.trait_))
                    .find_map(|r| split(tcx, r))
                else {
                    self.gap();
                    return;
                };
                self.instantiate(&found.0, found.1, false, false, &[])
            }
            TyKind::Ref(_, _, inner) => return self.call_with(inner, args, out, exact, now),
            TyKind::Adt(id, substs)
                if matches!(tcx.def_name(id).as_str(), "Box" | "Arc" | "Rc") =>
            {
                match substs.ty(0) {
                    Some(inner) => self.call_with(inner, args, out, exact, now),
                    None => self.gap(),
                }
                return;
            }
            TyKind::Param(..) | TyKind::Opaque(..) | TyKind::Projection { .. } => {
                let erased = erase(tcx, callee);
                let bound = match tcx.kind(callee) {
                    TyKind::Opaque(def, index, substs) => self
                        .opaque_bounds(def, index, &substs)
                        .traits
                        .into_iter()
                        .find(|b| is_fn_trait(self.ctxt, b.trait_)),
                    _ => self
                        .env
                        .iter()
                        .zip(&self.env_erased)
                        .find(|(b, e)| is_fn_trait(self.ctxt, b.trait_) && e.self_ty == erased)
                        .map(|(b, _)| b.clone()),
                };
                let Some((inputs, output)) = bound.and_then(|b| split(tcx, &b)) else {
                    // A rigid callee has no `Fn` bound to read until
                    // monomorphization, as with `project`.
                    self.missed = true;
                    if !rigid(tcx, callee) {
                        self.gap();
                    }
                    return;
                };
                let names: Vec<u32> = (1..=self.named).collect();
                self.instantiate(&inputs, output, false, false, &names)
            }
            _ => {
                // An error callee already has a report of its own: a gap on
                // top of it is the same fault reported twice.
                if !callee.has_error(tcx) {
                    self.gap();
                }
                return;
            }
        };
        if inputs.len() != args.len() {
            self.gap();

            return;
        }
        // The body of a `fn(Option<&'x T>) -> Box<dyn Tr + 'x>` takes `T: 'x` as given, and `None`
        // does not say it. `item` asks it of a function that is known.
        let asks = !matches!(tcx.kind_ref(callee), TyKind::FnDef(..));
        for (&have, want) in args.iter().zip(inputs) {
            let want = self.normalize(want);
            if asks {
                let asked = self.edges.len();
                self.well_formed(want, false);
                self.note_swaps(asked, have, want, now);
            }
            self.sub(have, want);
        }
        let output = self.normalize(output);
        // Only the body of a function takes the bounds of its result as given, and `item` asks
        // them where a callable is made of it.
        if asks && now {
            self.well_formed(output, false);
        }
        if exact {
            self.eq(output, out);
        } else {
            self.sub(output, out);
        }
    }
}

/// Whether no impl can be selected for `ty` yet: a parameter, or a projection
/// whose own self type is rigid.
pub(super) fn rigid(tcx: &shiba_types::TyCtxt<'_>, ty: Ty) -> bool {
    match tcx.kind(ty) {
        TyKind::Param(..) => true,
        TyKind::Projection { substs, .. } => substs.ty(0).is_some_and(|ty| rigid(tcx, ty)),
        _ => false,
    }
}
