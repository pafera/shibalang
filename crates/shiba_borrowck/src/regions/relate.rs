//! Relating two types: which region outlives which, through a reference, an
//! ADT's variances, a projection or a `dyn`.

use rustc_hash::FxHashSet;
use shiba_hir::DefId;
use shiba_types::{GenericArg, Region, Substs, TraitRef, Ty, TyKind};

use super::project::rigid;
use super::ty::{erase, is_fn_trait, map, variances, vars_of, Site, Var};
use super::{hides_any, hides_fn, infer, split, var, Build, STATIC};

impl Build<'_, '_> {
    pub(super) fn relate(&mut self, a: Ty, b: Ty, at: Var) {
        let shown = at != Var::Bi && (self.regions(a) || self.regions(b));
        if a == b || !(shown || hides_fn(self.tcx(), a) || hides_fn(self.tcx(), b)) {
            return;
        }
        let tcx = self.tcx();
        match (tcx.kind(a), tcx.kind(b)) {
            (TyKind::Never | TyKind::Error | TyKind::Infer(_), _)
            | (_, TyKind::Error | TyKind::Infer(_) | TyKind::Never) => {}
            (TyKind::Ref(x, m, p), TyKind::Ref(y, n, q)) => {
                self.region(x, y, at);
                // A `dyn`'s region shrinks behind `&mut` too, as a coercion.
                let object = matches!(tcx.kind_ref(q), TyKind::Dyn(..));
                let inner = if n.is_mut() && m.is_mut() && !(object && at == Var::Co) {
                    Var::Inv
                } else {
                    Var::Co
                };
                self.relate(p, q, at.then(inner));
            }
            (TyKind::Ref(_, _, p) | TyKind::Ptr(_, p), TyKind::Ptr(m, q)) => {
                let inner = if m.is_mut() { Var::Inv } else { Var::Co };
                self.relate(p, q, at.then(inner));
            }
            (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) if x == y => {
                let variance = variances(self.ctxt, x);
                let regions = |s: &Substs| -> Vec<Region> {
                    s.0.iter()
                        .filter_map(|arg| match arg {
                            GenericArg::Region(region) => Some(*region),
                            GenericArg::Ty(_) => None,
                        })
                        .collect()
                };
                for (index, (x, y)) in regions(&xs).into_iter().zip(regions(&ys)).enumerate() {
                    let own = variance.0.get(index).copied().unwrap_or(Var::Inv);
                    self.region(x, y, at.then(own));
                }
                for (index, (x, y)) in xs.tys().zip(ys.tys()).enumerate() {
                    let own = variance.1.get(index).copied().unwrap_or(Var::Inv);
                    self.relate(x, y, at.then(own));
                }
            }
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) if xs.len() == ys.len() => {
                for (x, y) in xs.into_iter().zip(ys) {
                    self.relate(x, y, at);
                }
            }
            (TyKind::Array(x, _) | TyKind::Slice(x), TyKind::Array(y, _) | TyKind::Slice(y)) => {
                self.relate(x, y, at);
            }
            (TyKind::Closure(x, xs), TyKind::Closure(y, ys)) if x == y => {
                // As rustc: its body may write to what it holds.
                for (x, y) in xs.tys().zip(ys.tys()) {
                    self.relate(x, y, Var::Inv);
                }
            }
            (TyKind::FnDef(x, xs), TyKind::FnDef(y, ys)) if x == y => {
                for (x, y) in xs.tys().zip(ys.tys()) {
                    self.relate(x, y, Var::Inv);
                }
            }
            (TyKind::Opaque(x, i, xs), TyKind::Opaque(y, j, ys)) if (x, i) == (y, j) => {
                for (x, y) in xs.tys().zip(ys.tys()) {
                    self.relate(x, y, Var::Inv);
                }
                let (xs, ys) = (regions_in(&xs), regions_in(&ys));
                let (Some((&x, xs)), Some((&y, ys))) = (xs.split_first(), ys.split_first()) else {
                    return;
                };
                // The hidden type may name a captured region anywhere, so
                // those are equal, as in Rust.
                if xs.len() == ys.len() {
                    self.region(x, y, at);
                    for (&x, &y) in xs.iter().zip(ys) {
                        self.region(x, y, Var::Inv);
                    }
                } else {
                    self.region(x, y, Var::Inv);
                    for &region in xs.iter().chain(ys) {
                        self.region(region, x, Var::Inv);
                    }
                }
            }
            (_, TyKind::Opaque(def, index, own)) if self.opaque == Some(def) => {
                let bound = own.region(0).map_or(STATIC, var);
                let known = self.hidden.get(&index).copied();
                let hidden = known.unwrap_or_else(|| {
                    let hidden = self.renumber(a);
                    self.hidden.insert(index, hidden);
                    let mut bounds = self.opaque_bounds(def, index, &own);
                    bounds.reveal(tcx, b, hidden);
                    // `impl Sub<Key = &'a u8>` binds an associated type of a supertrait.
                    let bindings: Vec<(TraitRef, (DefId, Ty))> = (bounds.bindings.iter())
                        .filter_map(|b| Some((b.reference(self.ctxt)?, (b.assoc, b.value))))
                        .collect();
                    let supers = (bindings.iter().map(|(of, _)| of))
                        .filter(|sup| !bounds.traits.iter().any(|own| own.same_but_self(sup)));
                    for own in bounds.traits.iter().chain(supers) {
                        let bound = TraitRef {
                            self_ty: hidden,
                            ..own.clone()
                        };
                        // Lifetimes included: `De<'a> + De<'b, Out = &'b str>` says nothing
                        // of the `Out` of `De<'a>`.
                        let bindings: Vec<(DefId, Ty)> = (bindings.iter())
                            .filter(|(of, _)| of.same_but_self(own))
                            .map(|&(_, binding)| binding)
                            .collect();
                        self.satisfies(hidden, std::slice::from_ref(&bound), &bindings, true);
                    }
                    hidden
                });
                for region in vars_of(tcx, hidden) {
                    self.outlives(region, bound);
                }
                self.relate(a, hidden, at);
            }
            // rustc's `Dynamic`: the object region varies with `at`, the
            // trait arguments are invariant. An `Fn*` bound's elided
            // (higher-ranked) lifetimes are placeholders in `b` and fresh in
            // `a`, then the two signatures are equal.
            (TyKind::Dyn(xs, xb, x), TyKind::Dyn(ys, yb, y)) => {
                self.region(x, y, at);
                for y in &ys {
                    let Some(x) = xs.iter().find(|x| x.trait_ == y.trait_) else {
                        self.upcast(a, &xs, y);
                        // What a supertrait clause binds: `Sub: Table<Key = &'static str>`.
                        for &(assoc, value) in &yb {
                            if !xb.iter().any(|x| x.0 == assoc) {
                                self.upcast_binding(a, y, assoc, value);
                            }
                        }
                        continue;
                    };
                    if is_fn_trait(self.ctxt, x.trait_) {
                        let (Some(want), Some(have)) = (split(tcx, y), split(tcx, x)) else {
                            self.gap();
                            continue;
                        };
                        if want.0.len() != have.0.len() {
                            self.gap();
                            continue;
                        }
                        match at {
                            Var::Co => self.eq_fn(&have, &want, false),
                            Var::Contra => self.eq_fn(&want, &have, false),
                            Var::Inv | Var::Bi => self.eq_fn(&have, &want, true),
                        }
                        continue;
                    }
                    for (x, y) in x.substs.tys().zip(y.substs.tys()) {
                        self.relate(x, y, Var::Inv);
                    }
                    // The trait's lifetime arguments, invariant.
                    for (&x, &y) in regions_in(&x.substs).iter().zip(&regions_in(&y.substs)) {
                        self.region(x, y, Var::Inv);
                    }
                }
                for x in &xb {
                    if let Some(y) = yb.iter().find(|y| y.0 == x.0) {
                        self.relate(x.1, y.1, Var::Inv);
                    }
                }
            }
            (TyKind::FnPtr(xs, x), TyKind::FnPtr(ys, y))
                if at == Var::Inv && xs.len() == ys.len() =>
            {
                self.eq_fn(&(xs, x), &(ys, y), true);
            }
            (
                TyKind::FnPtr(..) | TyKind::FnDef(..) | TyKind::Closure(..),
                TyKind::FnPtr(inputs, output),
            ) => {
                self.call_as(a, &inputs, output, at);
                if at == Var::Inv || at == Var::Contra {
                    if let TyKind::FnPtr(inputs, output) = tcx.kind(a) {
                        self.call_as(b, &inputs, output, Var::Co);
                    }
                }
            }
            (
                TyKind::Projection {
                    trait_,
                    substs: xs,
                    name,
                },
                TyKind::Projection { substs: ys, .. },
            ) => {
                for (x, y) in xs.tys().zip(ys.tys()) {
                    self.relate(x, y, Var::Inv);
                }
                // A trait method's `-> impl Trait`: what it captured is equal.
                if shiba_hir::opaque_assoc_method(name).is_some() {
                    let (xs, ys) = (regions_in(&xs), regions_in(&ys));
                    if xs.len() != ys.len() {
                        self.gap();
                    }
                    for (&x, &y) in xs.iter().zip(&ys) {
                        self.region(x, y, Var::Inv);
                    }
                } else {
                    // An impl decides how `type Item<'x>` uses its lifetime.
                    let own = |substs| self.ctxt.split_projection(trait_, name, substs).1;
                    let pairs: Vec<_> = own(&xs).iter().zip(own(&ys)).collect();
                    for pair in pairs {
                        if let (GenericArg::Region(x), GenericArg::Region(y)) = pair {
                            self.region(*x, *y, Var::Inv);
                        }
                    }
                }
            }
            (TyKind::Projection { .. }, _) | (_, TyKind::Projection { .. }) => {
                let (x, y) = (self.normalize(a), self.normalize(b));
                if (x, y) == (a, b) || self.depth > 16 {
                    // A rigid projection has no impl to select until
                    // monomorphization, so failing to normalize it is the
                    // answer, not a gap.
                    if !(rigid(tcx, a) || rigid(tcx, b)) {
                        self.gap();
                    }
                } else {
                    self.depth += 1;
                    self.relate(x, y, at);
                    self.depth -= 1;
                }
            }
            _ => {
                self.gap();
            }
        }
    }

    /// The signature `have` at some choice of the lifetimes it binds is `want`, for any
    /// choice of those of `want`; when `same`, also the other way round. That is one walk: two
    /// at each level of a nested type are too many.
    fn eq_fn(&mut self, have: &(Vec<Ty>, Ty), want: &(Vec<Ty>, Ty), same: bool) {
        let (wants, want) = self.instantiate(&want.0, want.1, false, true, &[]);
        let (haves, have) = self.instantiate(&have.0, have.1, false, same, &[]);
        if same {
            // What both bind at the same place is one lifetime.
            let all = |inputs: &[Ty], output| [inputs, &[output]].concat();
            for (&one, &other) in all(&haves, have).iter().zip(&all(&wants, want)) {
                let (one, other) = (vars_of(self.tcx(), one), vars_of(self.tcx(), other));
                for (&x, &y) in one.iter().zip(&other).filter(|_| one.len() == other.len()) {
                    if self.placeholders.contains(&x) && self.placeholders.contains(&y) {
                        self.known.extend([(x, y), (y, x)]);
                    }
                }
            }
        }
        for (h, w) in haves.into_iter().zip(wants) {
            let (h, w) = (self.normalize(h), self.normalize(w));
            self.eq(h, w);
        }
        let (have, want) = (self.normalize(have), self.normalize(want));
        self.eq(have, want);
    }

    /// The `dyn` `have` of `refs` becomes one of its supertrait `want`, whose arguments
    /// are those that the traits of `have` give it: `dyn Sub<'x, 'y>` with
    /// `Sub<'x, 'y>: Table<'y>` becomes `dyn Table<'y>`.
    fn upcast(&mut self, have: Ty, refs: &[TraitRef], want: &TraitRef) {
        let tcx = self.tcx();
        let own = refs.iter().map(|own| TraitRef {
            self_ty: have,
            ..own.clone()
        });
        let mut found = false;
        for bound in shiba_typeck::elaborate(self.ctxt, own.collect()) {
            if bound.trait_ != want.trait_ {
                continue;
            }
            let args = self.object_substs(have, &bound);
            let pairs: Vec<(Ty, Ty)> = (args.tys().zip(want.substs.tys()))
                .map(|(x, y)| (self.normalize(x), self.normalize(y)))
                .collect();
            if pairs.iter().any(|&(x, y)| erase(tcx, x) != erase(tcx, y)) {
                continue;
            }
            found = true;
            for (x, y) in pairs {
                self.relate(x, y, Var::Inv);
            }
            for (&x, &y) in regions_in(&args).iter().zip(&regions_in(&want.substs)) {
                self.region(x, y, Var::Inv);
            }
        }
        if !found {
            self.gap();
        }
    }

    /// The associated type `assoc` that `want` binds to `value` is that of the `dyn`
    /// `have`.
    fn upcast_binding(&mut self, have: Ty, want: &TraitRef, assoc: DefId, value: Ty) {
        let data = self.ctxt.pkg().def(assoc);
        let own = TraitRef {
            self_ty: have,
            ..want.clone()
        };
        // `want` or a supertrait of it declares the type.
        let named = shiba_typeck::elaborate(self.ctxt, vec![own]);
        let of = named.iter().find(|of| data.parent == Some(of.trait_));
        let found = of.and_then(|of| {
            let mut args = vec![GenericArg::Ty(have)];
            args.extend(of.substs.0.iter().copied());
            self.project(of.trait_, &Substs(args), data.name)
        });
        if let Some(found) = found {
            let (found, value) = (self.normalize(found), self.normalize(value));
            self.eq(found, value);
        } else if hides_any(self.tcx(), value) {
            self.gap();
        }
    }

    /// `callee` is used as a callable of `inputs` and `output`, whose elided
    /// regions are any.
    pub(super) fn call_as(&mut self, callee: Ty, inputs: &[Ty], output: Ty, at: Var) {
        if at == Var::Contra {
            return;
        }
        let (wants, want) = self.instantiate(inputs, output, false, true, &[]);
        self.call_with(callee, &wants, want, false, false);
    }

    /// A signature with its elided regions fresh variables (or, `any`,
    /// placeholders) and its named ones `lifetimes`.
    pub(super) fn instantiate(
        &mut self,
        inputs: &[Ty],
        output: Ty,
        receiver: bool,
        any: bool,
        lifetimes: &[u32],
    ) -> (Vec<Ty>, Ty) {
        let (inputs, output, _) =
            self.instantiate_from(inputs, output, receiver, any, lifetimes, false);
        (inputs, output)
    }

    /// `instantiate`, with the regions an elided one of the output comes from.
    /// An `item`'s opaque result may hold one that comes from no input.
    pub(super) fn instantiate_from(
        &mut self,
        inputs: &[Ty],
        output: Ty,
        receiver: bool,
        any: bool,
        lifetimes: &[u32],
        item: bool,
    ) -> (Vec<Ty>, Ty, Vec<u32>) {
        let mut elided = Vec::new();
        let mut first = None;
        let mut all = Vec::new();
        // Those that a trait impl's method writes, without and with the impl's own.
        let mut written: [Option<Vec<u32>>; 2] = [None, None];
        let mut out = Vec::new();
        let name = |index: u32| infer(lifetimes.get(index as usize).copied().unwrap_or(STATIC));
        for (index, &input) in inputs.iter().enumerate() {
            let mut next = self.next;
            let (mut own, mut seen) = (Vec::new(), Vec::new());
            // `Alias<&str>` has it wherever the alias has its parameter.
            let mut here = None;
            let ty = map(self.ctxt, input, Site::Plain, &mut |region| {
                let region = match region {
                    Region::HERE if here.is_some() => here.unwrap_or(region),
                    Region::Erased | Region::UNNAMED | Region::HERE => {
                        elided.push(next);
                        next += 1;
                        if region == Region::HERE {
                            here = Some(infer(next - 1));
                        }
                        infer(next - 1)
                    }
                    Region::Param(index) => name(index),
                    Region::Static => infer(STATIC),
                    Region::Infer(_) => region,
                };
                if region != infer(STATIC) {
                    own.push(var(region));
                }
                seen.push(region);
                region
            });
            self.next = next;
            let is_ref = matches!(self.tcx().kind_ref(ty), TyKind::Ref(..));
            if index == 0
                && receiver
                && is_ref
                && self.impl_self.is_none_or(|(self_, _)| self_ != input)
            {
                first = own.first().copied();
            }
            if let Some((self_, above)) = self.impl_self {
                for (written, above) in written.iter_mut().zip([above, 0]) {
                    let mut kept = Vec::new();
                    let marked = shiba_typeck::sources_in(self.ctxt, self_, above, input);
                    map(self.ctxt, marked, Site::Plain, &mut |region| {
                        kept.push(!region.is_unknown());
                        region
                    });
                    for (&region, _) in seen.iter().zip(kept).filter(|&(_, kept)| kept) {
                        let written = written.get_or_insert_default();
                        if region != infer(STATIC) {
                            written.push(var(region));
                        }
                    }
                }
            }
            all.extend(own);
            out.push(ty);
        }
        if let (Some((_, above)), Some(owner)) = (self.impl_self, self.owner) {
            for region in shiba_typeck::item_sources(self.ctxt, owner) {
                for (written, above) in written.iter_mut().zip([above, 0]) {
                    match region {
                        Region::Param(index) if index < above => {}
                        Region::Param(index) => {
                            (written.get_or_insert_default()).push(var(name(index)));
                        }
                        _ => _ = written.get_or_insert_default(),
                    }
                }
            }
        }
        let sources = match first {
            Some(region) => vec![region],
            None => match written.into_iter().flatten().next() {
                Some(written) => written,
                None if lifetimes.is_empty() && !elided.is_empty() => elided.clone(),
                None => all,
            },
        };
        // What borrows from no elided input is what its one named input is, or
        // lives for the whole program.
        let lone = (!item && !sources.iter().any(|v| elided.contains(v))).then(|| {
            let one = sources.first().filter(|v| sources.iter().all(|o| o == *v));
            infer(one.copied().unwrap_or(STATIC))
        });
        let mut result = Vec::new();
        let mut next = self.next;
        // All that the output leaves out are one lifetime.
        let mut one = lone;
        let ty = map(self.ctxt, output, Site::Plain, &mut |region| match region {
            Region::Erased | Region::HERE if one.is_some() => one.unwrap_or(region),
            Region::Erased | Region::UNNAMED | Region::HERE => {
                result.push(next);
                next += 1;
                if region != Region::UNNAMED {
                    one = Some(infer(next - 1));
                }
                infer(next - 1)
            }
            Region::Param(index) => name(index),
            Region::Static => infer(STATIC),
            Region::Infer(_) => region,
        });
        self.next = next;
        if any {
            self.placeholders.extend(elided.iter().chain(&result));
            for &p in elided.iter().chain(&result) {
                self.origins.entry(p).or_insert(self.span);
            }
            for &input in &out {
                self.assume_own(input);
            }
        }
        for &r in &result {
            for &source in &sources {
                if any {
                    self.known.insert((source, r));
                    if sources.len() == 1 {
                        self.known.insert((r, source));
                    }
                } else {
                    self.outlives(source, r);
                }
            }
        }
        (out, ty, sources)
    }

    /// The bounds a parameter's type `ty` gives the lifetimes its own `fn` type
    /// binds. It gives the body's none: `fn(&'static &'a T)` does not make
    /// `'a: 'static` hold.
    pub(super) fn assume_own(&mut self, ty: Ty) {
        let known = std::mem::take(&mut self.known);
        self.implied(ty);
        let given = std::mem::replace(&mut self.known, known);
        let own = &self.placeholders;
        self.known.extend(
            given
                .into_iter()
                .filter(|(long, short)| own.contains(long) || own.contains(short)),
        );
    }

    /// The bounds a well-formed `ty` gives.
    pub(super) fn implied(&mut self, ty: Ty) {
        self.well_formed(ty, true);
    }

    pub(super) fn well_formed(&mut self, ty: Ty, assume: bool) {
        if !self.regions(ty) {
            return;
        }
        let tcx = self.tcx();
        // An `assume` seeds the bounds a `fn` type's signature implies:
        // `fn(&'x T)` needs `T: 'x` just as a `&'x T` argument does. A
        // demand checks its parameters too; its own (erased) lifetimes ask
        // nothing.
        if assume && matches!(tcx.kind_ref(ty), TyKind::FnPtr(..)) {
            self.seed_implied_fields(ty);
            return;
        }
        if let TyKind::Ref(region, _, inner) = tcx.kind(ty) {
            let short = var(region);
            // An erased region (`var` reads it as `'static`) asks nothing.
            let erased = region == Region::Erased;
            for long in vars_of(tcx, inner) {
                if erased {
                    continue;
                }
                if assume {
                    self.known.insert((long, short));
                } else {
                    self.outlives(long, short);
                }
            }
            // `&'r T` implies `T: 'r` — but only when the type is being
            // well-formed as a signature's, where it is an assumption that lets
            // `impl<'a, K, V> Iterator for Iter<'a, K, V>` stand with no
            // `K: 'a` written. On the demand path (a call's instantiated
            // signature) it is a demand, never `known`: that would
            // turn any callee mentioning `&'static T` into an assumption of
            // `T: 'static` for the rest of the body.
            let longs = if assume {
                self.params_of(inner)
            } else {
                self.owes(inner)
            };
            for long in longs {
                if erased {
                    continue;
                }
                if assume {
                    self.known.insert((long, short));
                } else {
                    self.outlives(long, short);
                }
            }
        }
        // `struct S<'x, T>(&'x T, T)` implies `T: 'x`
        // (RFC 2093), so a signature naming `S<'x, T>` may hand `T` to a
        // `dyn Tr + 'x` with no bound written. Walking a recursive
        // type's fields never bottoms out, so the expansion is iterative and
        // bounded rather than a recursive `well_formed`.
        if assume {
            self.seed_implied_fields(ty);
        } else if let TyKind::Adt(def, substs) = tcx.kind(ty) {
            // On the demand path the same bounds are demands: a call
            // naming `S<'static, U>` asks `U: 'static`.
            for (param, lifetime) in self.implied_of(def) {
                let (Some(region), Some(arg)) =
                    (substs.region(lifetime as usize), substs.ty(param as usize))
                else {
                    continue;
                };
                if region == Region::Erased {
                    continue;
                }
                let short = var(region);
                for long in vars_of(tcx, arg).into_iter().chain(self.owes(arg)) {
                    self.outlives(long, short);
                }
            }
        }
        for part in ty.walk(tcx) {
            self.well_formed(part, assume);
        }
    }

    /// Seed the bounds a type's fields imply — `struct S<'x, T>(&'x T,
    /// T)` implies `T: 'x` (RFC 2093), which rustc treats as given wherever
    /// `S<'x, T>` appears in a signature or an impl header.
    ///
    /// The bounds come from `implied_of`, which works them out once per
    /// definition in that definition's own parameters; this walk only visits
    /// the ADTs `ty` mentions and substitutes each one's pairs. So there is no
    /// expansion here to bound: a recursive type stops at the definition, and
    /// nesting (`A<'x, T>(Vec<B<'x, T>>)`) costs nothing, where a depth cap
    /// over-expanded types cut real bounds.
    fn seed_implied_fields(&mut self, ty: Ty) {
        let tcx = self.tcx();
        let mut seen: FxHashSet<Ty> = FxHashSet::default();
        let mut uses: Vec<(DefId, Substs)> = Vec::new();
        let mut stack = vec![ty];
        while let Some(part) = stack.pop() {
            if !seen.insert(part) {
                continue;
            }
            match tcx.kind(part) {
                // An elided lifetime here is one a `fn` type binds: it says
                // nothing of `'static`, which `var` reads it as.
                TyKind::Ref(region, _, pointee) if region != Region::Erased => {
                    let short = var(region);
                    for long in self.params_of(pointee) {
                        self.known.insert((long, short));
                    }
                }
                TyKind::Adt(def, substs) => uses.push((def, substs)),
                _ => {}
            }
            stack.extend(part.walk(tcx));
        }
        for (def, substs) in uses {
            for (param, lifetime) in self.implied_of(def) {
                let (Some(region), Some(arg)) =
                    (substs.region(lifetime as usize), substs.ty(param as usize))
                else {
                    continue;
                };
                if region == Region::Erased {
                    continue;
                }
                let short = var(region);
                for long in self.params_of(arg) {
                    self.known.insert((long, short));
                }
            }
        }
    }

    /// The `(type parameter, lifetime)` pairs `def`'s fields imply, in
    /// `def`'s own parameter positions. Iterated to a fixpoint over the ADTs
    /// the fields mention, as rustc's `inferred_outlives_of` does, so a cycle
    /// settles instead of being cut.
    ///
    /// The iteration is monotone: a round only *adds* pairs, and stops when no
    /// round adds one, so it runs at most |params| x |lifetimes| rounds per
    /// ADT. Comparing freshly recomputed lists instead would not terminate:
    /// two mutually recursive ADTs that swap their arguments
    /// (`A<'a, T, U>(B<'a, U, T>)` beside `B<'a, T, U>(A<'a, T, U>)`) derive
    /// the same two bounds in the opposite order each round.
    fn implied_of(&mut self, def: DefId) -> Vec<(u32, u32)> {
        if let Some(pairs) = self.implied.get(&def) {
            let mut out: Vec<(u32, u32)> = pairs.iter().copied().collect();
            out.sort_unstable();
            return out;
        }
        let defs = self.reachable(def);
        for &def in &defs {
            self.implied.entry(def).or_default();
        }
        loop {
            let mut changed = false;
            for &def in &defs {
                let pairs = self.implied_once(def);
                let known = self.implied.entry(def).or_default();
                for pair in pairs {
                    changed |= known.insert(pair);
                }
            }
            if !changed {
                break;
            }
        }
        let mut out: Vec<(u32, u32)> = self
            .implied
            .get(&def)
            .map(|pairs| pairs.iter().copied().collect())
            .unwrap_or_default();
        out.sort_unstable();
        out
    }

    /// One round of `implied_of`: `def`'s fields read against the pairs its
    /// nested ADTs have so far.
    fn implied_once(&self, def: DefId) -> FxHashSet<(u32, u32)> {
        let tcx = self.tcx();
        let Some(adt) = self.ctxt.adt_def(def) else {
            return FxHashSet::default();
        };
        let mut out: FxHashSet<(u32, u32)> = FxHashSet::default();
        for variant in &adt.variants {
            for field in &variant.fields {
                let mut seen: FxHashSet<Ty> = FxHashSet::default();
                let mut stack = vec![field.ty];
                while let Some(part) = stack.pop() {
                    if !seen.insert(part) {
                        continue;
                    }
                    match tcx.kind(part) {
                        TyKind::Ref(Region::Param(lifetime), _, pointee) => {
                            for param in self.own_params(pointee, def) {
                                out.insert((param, lifetime));
                            }
                        }
                        TyKind::Adt(inner, substs) => {
                            let nested = self.implied.get(&inner).cloned().unwrap_or_default();
                            for (param, lifetime) in nested {
                                let (Some(Region::Param(lifetime)), Some(arg)) =
                                    (substs.region(lifetime as usize), substs.ty(param as usize))
                                else {
                                    continue;
                                };
                                for param in self.own_params(arg, def) {
                                    out.insert((param, lifetime));
                                }
                            }
                        }
                        _ => {}
                    }
                    stack.extend(part.walk(tcx));
                }
            }
        }
        out
    }

    /// The type parameter positions of `def` that `ty` mentions. A projection
    /// is not descended into, as in `params_of`.
    fn own_params(&self, ty: Ty, def: DefId) -> Vec<u32> {
        let tcx = self.tcx();
        let generics = self.ctxt.generics_of(def);
        let mut out = Vec::new();
        let mut seen: FxHashSet<Ty> = FxHashSet::default();
        let mut stack = vec![ty];
        while let Some(part) = stack.pop() {
            if !seen.insert(part) {
                continue;
            }
            if let TyKind::Param(index, _) = tcx.kind(part) {
                let position = index.wrapping_sub(generics.offset);
                if index >= generics.offset
                    && (position as usize) < generics.params.len()
                    && !out.contains(&position)
                {
                    out.push(position);
                }
            }
            if matches!(tcx.kind_ref(part), TyKind::Projection { .. }) {
                continue;
            }
            stack.extend(part.walk(tcx));
        }
        out
    }

    /// Every ADT reachable through `def`'s fields, `def` included.
    fn reachable(&self, def: DefId) -> Vec<DefId> {
        let tcx = self.tcx();
        let mut seen: FxHashSet<DefId> = FxHashSet::default();
        let mut out = Vec::new();
        let mut stack = vec![def];
        while let Some(def) = stack.pop() {
            if !seen.insert(def) {
                continue;
            }
            out.push(def);
            let Some(adt) = self.ctxt.adt_def(def) else {
                continue;
            };
            for variant in &adt.variants {
                for field in &variant.fields {
                    let mut parts = vec![field.ty];
                    let mut visited: FxHashSet<Ty> = FxHashSet::default();
                    while let Some(part) = parts.pop() {
                        if !visited.insert(part) {
                            continue;
                        }
                        if let TyKind::Adt(inner, _) = tcx.kind(part) {
                            if !seen.contains(&inner) {
                                stack.push(inner);
                            }
                        }
                        parts.extend(part.walk(tcx));
                    }
                }
            }
        }
        out
    }
}

pub(super) fn regions_in(substs: &Substs) -> Vec<Region> {
    substs
        .0
        .iter()
        .filter_map(|arg| match arg {
            GenericArg::Region(region) => Some(*region),
            GenericArg::Ty(_) => None,
        })
        .collect()
}
