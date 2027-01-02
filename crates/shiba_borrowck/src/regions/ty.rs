//! Variance of a definition's lifetime and type parameters, so a
//! constraint on `Vec<&'a T>` becomes one on `'a`.

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_hir::{DefId, DefKind};
use shiba_typeck::GlobalCtxt;
use shiba_types::{
    GenericArg, Layers, Region, RegionVar, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind,
};

pub(super) use shiba_typeck::{Var, Variances};

/// What a closure's body needs of the regions its type and signature name,
/// numbered `0..` as: static, the function's lifetimes, then the rest.
#[derive(Debug, Clone)]
pub(crate) struct Summary {
    pub(super) env: Ty,
    pub(super) inputs: Vec<Ty>,
    pub(super) output: Ty,
    pub(super) named: u32,
    pub(super) count: u32,
    /// (long, short).
    pub(super) needs: Vec<(u32, u32)>,
    /// (summary var, type parameter index) for every parameter this
    /// closure's `Build` numbered, so the parent maps them back to its own.
    pub(super) params: Vec<(u32, u32)>,
    /// (summary var, erased projection), mapped back the same way.
    pub(super) projs: Vec<(u32, Ty)>,
}

impl Summary {
    /// Whether the closure's result may hold the borrow of a variable it
    /// captures by reference, rather than only what that variable holds
    /// (`fn() { words[1] }` over a `Vec<&str>`).
    pub(crate) fn lends_captures(&self, tcx: &TyCtxt<'_>) -> bool {
        let captures = match tcx.kind(self.env) {
            TyKind::Tuple(items) => items,
            _ => vec![self.env],
        };
        let output = vars_of(tcx, self.output);
        captures.iter().any(|&capture| match tcx.kind(capture) {
            TyKind::Ref(Region::Infer(RegionVar(own)), _, _) => {
                output.contains(&own)
                    || (self.needs.iter())
                        .any(|(long, short)| *long == own && output.contains(short))
            }
            // A captured value is the closure's own.
            _ => vars_of(tcx, capture).iter().any(|own| {
                output.contains(own)
                    || (self.needs.iter())
                        .any(|(long, short)| long == own && output.contains(short))
            }),
        })
    }
}

pub(crate) type Summaries = FxHashMap<DefId, std::sync::Arc<Summary>>;

/// The variances of the lifetime and type parameters of `def`.
///
/// Memoized in `GlobalCtxt`, not a thread-local: a daemon or a test binary
/// reuses the thread across packages, where `DefId`s collide, and a wrong
/// variance is unsound.
pub(crate) fn variances(ctxt: &GlobalCtxt<'_>, def: DefId) -> Variances {
    if let Some(found) = ctxt.variances(def) {
        return found;
    }
    let mut guess: FxHashMap<DefId, (Vec<Var>, Vec<Var>)> = FxHashMap::default();
    loop {
        let before = guess.clone();
        let mut seen = FxHashSet::default();
        variance_of(ctxt, def, &mut guess, &mut seen);
        if guess == before {
            break;
        }
    }
    ctxt.store_variances(&guess);
    ctxt.variances(def).unwrap_or_else(|| {
        let generics = ctxt.generics_of(def);
        std::sync::Arc::new((
            vec![Var::Inv; generics.lifetimes.len()],
            vec![Var::Inv; generics.params.len()],
        ))
    })
}

fn variance_of(
    ctxt: &GlobalCtxt<'_>,
    def: DefId,
    guess: &mut FxHashMap<DefId, (Vec<Var>, Vec<Var>)>,
    seen: &mut FxHashSet<DefId>,
) {
    if !seen.insert(def) {
        return;
    }
    let generics = ctxt.generics_of(def);
    let (lifetimes, params) = (generics.lifetimes.len(), generics.params.len());
    if shiba_typeck::in_std(ctxt, def) {
        let all = if shiba_typeck::invariant_std(ctxt, def) {
            Var::Inv
        } else {
            Var::Co
        };
        guess.insert(def, (vec![all; lifetimes], vec![all; params]));
        return;
    }
    guess
        .entry(def)
        .or_insert_with(|| (vec![Var::Bi; lifetimes], vec![Var::Bi; params]));
    let Some(adt) = ctxt.adt_def(def) else {
        return;
    };
    for variant in &adt.variants {
        for field in &variant.fields {
            let mut uses = (vec![Var::Bi; lifetimes], vec![Var::Bi; params]);
            variance_in(ctxt, field.ty, Var::Co, &mut uses, guess, seen);
            let own = guess.get_mut(&def).unwrap_or_else(|| unreachable!());
            for (a, b) in own.0.iter_mut().zip(uses.0) {
                *a = a.join(b);
            }
            for (a, b) in own.1.iter_mut().zip(uses.1) {
                *a = a.join(b);
            }
        }
    }
}

fn variance_in(
    ctxt: &GlobalCtxt<'_>,
    ty: Ty,
    at: Var,
    uses: &mut (Vec<Var>, Vec<Var>),
    guess: &mut FxHashMap<DefId, (Vec<Var>, Vec<Var>)>,
    seen: &mut FxHashSet<DefId>,
) {
    let tcx = ctxt.tcx();
    let region = |region: Region, at: Var, uses: &mut (Vec<Var>, Vec<Var>)| {
        if let Region::Param(index) = region {
            if let Some(slot) = uses.0.get_mut(index as usize) {
                *slot = slot.join(at);
            }
        }
    };
    match tcx.kind(ty) {
        TyKind::Param(index, _) => {
            if let Some(slot) = uses.1.get_mut(index as usize) {
                *slot = slot.join(at);
            }
        }
        TyKind::Ref(r, m, inner) => {
            region(r, at, uses);
            let at = if m.is_mut() { Var::Inv } else { at };
            variance_in(ctxt, inner, at, uses, guess, seen);
        }
        TyKind::Ptr(m, inner) => {
            let at = if m.is_mut() { Var::Inv } else { at };
            variance_in(ctxt, inner, at, uses, guess, seen);
        }
        TyKind::Adt(id, substs) => {
            let (regions, tys) = if let Some(found) = ctxt.variances(id) {
                (*found).clone()
            } else {
                variance_of(ctxt, id, guess, seen);
                guess.get(&id).cloned().unwrap_or_default()
            };
            let (mut r, mut t) = (0, 0);
            for arg in &substs.0 {
                match arg {
                    GenericArg::Region(own) => {
                        region(
                            *own,
                            at.then(regions.get(r).copied().unwrap_or(Var::Inv)),
                            uses,
                        );
                        r += 1;
                    }
                    GenericArg::Ty(own) => {
                        let at = at.then(tys.get(t).copied().unwrap_or(Var::Inv));
                        variance_in(ctxt, *own, at, uses, guess, seen);
                        t += 1;
                    }
                }
            }
        }
        TyKind::Tuple(items) => {
            for item in items {
                variance_in(ctxt, item, at, uses, guess, seen);
            }
        }
        TyKind::Array(item, _) | TyKind::Slice(item) => {
            variance_in(ctxt, item, at, uses, guess, seen);
        }
        TyKind::FnPtr(inputs, output) => {
            for input in inputs {
                variance_in(ctxt, input, at.then(Var::Contra), uses, guess, seen);
            }
            variance_in(ctxt, output, at, uses, guess, seen);
        }
        // `dyn Tr<..> + 'r`: covariant in `'r`, invariant in the rest.
        TyKind::Dyn(refs, _, own) => {
            region(own, at, uses);
            for arg in refs.iter().flat_map(|r| &r.substs.0) {
                if let GenericArg::Region(named) = arg {
                    region(*named, Var::Inv, uses);
                }
            }
            for part in ty.walk(tcx) {
                variance_in(ctxt, part, Var::Inv, uses, guess, seen);
            }
        }
        _ => {
            for part in ty.walk(tcx) {
                variance_in(ctxt, part, Var::Inv, uses, guess, seen);
            }
            let mut found = Vec::new();
            regions_of(tcx, ty, &mut found);
            for r in found {
                region(r, Var::Inv, uses);
            }
        }
    }
}

/// The regions of `ty` in order, a `fn`'s own excluded.
pub(super) fn regions_of(tcx: &TyCtxt<'_>, ty: Ty, out: &mut Vec<Region>) {
    if !(tcx.flags(ty)).intersects(TyFlags::REGION | TyFlags::ERASED) {
        return;
    }
    match tcx.kind_ref(ty) {
        TyKind::Ref(region, _, inner) => {
            out.push(*region);
            regions_of(tcx, *inner, out);
        }
        TyKind::Adt(_, substs)
        | TyKind::FnDef(_, substs)
        | TyKind::Closure(_, substs)
        | TyKind::Opaque(_, _, substs)
        | TyKind::Projection { substs, .. } => {
            for arg in &substs.0 {
                match arg {
                    GenericArg::Region(region) => out.push(*region),
                    GenericArg::Ty(ty) => regions_of(tcx, *ty, out),
                }
            }
        }
        TyKind::Dyn(refs, bindings, region) => {
            for reference in refs {
                for arg in &reference.substs.0 {
                    match arg {
                        GenericArg::Region(region) => out.push(*region),
                        GenericArg::Ty(ty) => regions_of(tcx, *ty, out),
                    }
                }
            }
            out.push(*region);
            for (_, ty) in bindings {
                regions_of(tcx, *ty, out);
            }
        }
        TyKind::Tuple(items) => items.iter().for_each(|&ty| regions_of(tcx, ty, out)),
        TyKind::Array(inner, _) | TyKind::Slice(inner) | TyKind::Ptr(_, inner) => {
            regions_of(tcx, *inner, out);
        }
        TyKind::FnPtr(inputs, output) => {
            for &ty in inputs.iter().chain([output]) {
                regions_of(tcx, ty, out);
            }
        }
        _ => {}
    }
    // Erased regions left are a `fn` type's own.
    if matches!(tcx.kind_ref(ty), TyKind::FnPtr(..)) {
        out.retain(|region| *region != Region::Erased);
    }
}

/// At most how many `regions_of` lists, without listing them: a `fn`'s own count too.
pub(super) fn region_count(tcx: &TyCtxt<'_>, ty: Ty) -> usize {
    fn count(tcx: &TyCtxt<'_>, ty: Ty, known: &mut FxHashMap<Ty, usize>) -> usize {
        if !(tcx.flags(ty)).intersects(TyFlags::REGION | TyFlags::ERASED) {
            return 0;
        }
        if let Some(&found) = known.get(&ty) {
            return found;
        }
        let named = |substs: &Substs| {
            let regions = substs.0.iter();
            regions
                .filter(|arg| matches!(arg, GenericArg::Region(_)))
                .count()
        };
        let own = match tcx.kind_ref(ty) {
            TyKind::Ref(..) => 1,
            TyKind::Adt(_, substs)
            | TyKind::FnDef(_, substs)
            | TyKind::Closure(_, substs)
            | TyKind::Opaque(_, _, substs)
            | TyKind::Projection { substs, .. } => named(substs),
            TyKind::Dyn(refs, ..) => 1 + refs.iter().map(|one| named(&one.substs)).sum::<usize>(),
            _ => 0,
        };
        let all = (ty.walk(tcx)).fold(own, |sum: usize, one| {
            sum.saturating_add(count(tcx, one, known))
        });
        known.insert(ty, all);
        all
    }
    count(tcx, ty, &mut FxHashMap::default())
}

pub(super) fn vars_of(tcx: &TyCtxt<'_>, ty: Ty) -> Vec<u32> {
    let mut regions = Vec::new();
    regions_of(tcx, ty, &mut regions);
    regions
        .into_iter()
        .filter_map(|region| match region {
            // One of a `fn` type around it is no variable of a body.
            region if region.here_level().is_some() => None,
            Region::Infer(RegionVar(var)) => Some(var),
            _ => None,
        })
        .collect()
}

pub(super) fn is_fn_trait(ctxt: &GlobalCtxt<'_>, trait_: DefId) -> bool {
    matches!(ctxt.lang_name(trait_), Some("Fn" | "FnMut" | "FnOnce"))
}

/// Where a `dyn` with no written region stands.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Site {
    Plain,
    /// Behind a reference of this region.
    Behind(Region),
    /// In a type that a body writes: behind `&dyn Tr` it is inferred, behind
    /// `&'a dyn Tr` it is `'a`.
    Body,
    /// In a type that inference made: no `dyn` in it has a default, for
    /// `&mut *owner` holds the owner's `dyn Tr + 'static` for less long.
    Inferred,
}

/// How many regions an `impl Trait` that `def` returns captures: what an elided
/// one in its bounds is, the lifetimes in scope, and each one written or elided
/// in a parameter.
pub(super) fn captures(ctxt: &GlobalCtxt<'_>, def: DefId) -> usize {
    let inputs = ctxt.fn_sig(def).map_or(&[][..], |sig| &sig.inputs);
    let elided: usize = (inputs.iter())
        .map(|&ty| map(ctxt, ty, Site::Plain, &mut |_| Region::UNNAMED))
        .map(|ty| vars_of(ctxt.tcx(), ty).len())
        .sum();
    1 + ctxt.lifetimes_above(Some(def)) as usize + elided
}

/// The trait method whose `-> impl Trait`, at an implementor not known yet, the
/// projection to `name` is, and how many lifetimes its trait declares. One
/// bounded by `'static` holds no borrow, so it captures nothing.
pub(super) fn opaque_method(
    ctxt: &GlobalCtxt<'_>,
    trait_: DefId,
    name: shiba_ast::Symbol,
) -> Option<(DefId, usize)> {
    let method = shiba_hir::opaque_assoc_method(name)?;
    let pkg = ctxt.pkg();
    let def = (pkg.children(trait_).iter().copied()).find(|&item| {
        let data = pkg.def(item);
        data.kind == DefKind::AssocFn && data.name == method
    })?;
    let hidden = (pkg.children(trait_).iter().copied()).find(|&item| {
        let data = pkg.def(item);
        data.kind == DefKind::AssocType && data.name == name
    })?;
    let owned = (ctxt.predicates_of(hidden).iter())
        .any(|bound| ctxt.lang_name(bound.trait_) == Some("Static"));
    (!owned).then(|| (def, ctxt.lifetimes_above(Some(trait_)) as usize))
}

/// `ty` with each opaque type's regions, when it has none yet: the one its
/// value is valid for, then those it captures. A trait method's has the
/// trait's lifetimes in place of the first.
pub(super) fn with_captures(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Ty {
    struct Add<'a, 'pkg>(&'a GlobalCtxt<'pkg>);
    impl shiba_types::Folder for Add<'_, '_> {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            let ty = shiba_types::fold_ty(self, tcx, ty);
            let unknown = GenericArg::Region(Region::UNNAMED);
            match tcx.kind(ty) {
                TyKind::Opaque(def, index, mut substs) => {
                    let known =
                        |arg: &GenericArg| matches!(arg, GenericArg::Region(Region::Infer(_)));
                    if substs.0.iter().any(known) {
                        return ty;
                    }
                    substs.0.retain(|arg| matches!(arg, GenericArg::Ty(_)));
                    let regions = 1 + captures(self.0, def);
                    substs.0.extend(std::iter::repeat_n(unknown, regions));
                    tcx.intern(TyKind::Opaque(def, index, substs))
                }
                TyKind::Projection {
                    trait_,
                    mut substs,
                    name,
                } => {
                    let Some((def, own)) = opaque_method(self.0, trait_, name) else {
                        return ty;
                    };
                    let have = substs.0.len() - substs.tys().count();
                    if have > own {
                        return ty;
                    }
                    let regions = own - have + captures(self.0, def);
                    substs.0.extend(std::iter::repeat_n(unknown, regions));
                    tcx.intern(TyKind::Projection {
                        trait_,
                        substs,
                        name,
                    })
                }
                _ => ty,
            }
        }
    }
    if ctxt.tcx().flags(ty).intersects(TyFlags::PROJECTION) {
        shiba_types::Folder::fold_ty(&mut Add(ctxt), ctxt.tcx(), ty)
    } else {
        ty
    }
}

/// `ty`, the declared result of a call of `def`, with the regions its opaque
/// types capture there.
pub(super) fn capture(ctxt: &GlobalCtxt<'_>, def: DefId, ty: Ty, captured: &[Region]) -> Ty {
    struct Capture<'a, 'pkg>(&'a GlobalCtxt<'pkg>, DefId, &'a [Region]);
    impl shiba_types::Folder for Capture<'_, '_> {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            let ty = shiba_types::fold_ty(self, tcx, ty);
            let captured = self.2.iter().map(|&region| GenericArg::Region(region));
            match tcx.kind(ty) {
                TyKind::Opaque(def, index, mut substs) if def == self.1 => {
                    substs.0.extend(captured);
                    tcx.intern(TyKind::Opaque(def, index, substs))
                }
                TyKind::Projection {
                    trait_,
                    mut substs,
                    name,
                } => match opaque_method(self.0, trait_, name) {
                    Some((def, own)) if def == self.1 => {
                        substs.0.retain(|arg| matches!(arg, GenericArg::Ty(_)));
                        // The elided one is first, then the trait's.
                        substs.0.extend(captured.clone().skip(1).take(own));
                        substs.0.extend(captured);
                        tcx.intern(TyKind::Projection {
                            trait_,
                            substs,
                            name,
                        })
                    }
                    _ => ty,
                },
                _ => ty,
            }
        }
    }
    shiba_types::Folder::fold_ty(&mut Capture(ctxt, def, captured), ctxt.tcx(), ty)
}

/// `ty` with each region replaced by `f`; `fn` types keep their elided ones.
/// A `dyn` and an opaque type get a region argument. `f` gets `HERE` for a
/// [`Region::here`] of `ty`'s own place; one of a `fn` type around it stays.
pub(super) fn map(
    ctxt: &GlobalCtxt<'_>,
    ty: Ty,
    site: Site,
    f: &mut dyn FnMut(Region) -> Region,
) -> Ty {
    map_in(ctxt, ty, site, Layers::default(), f)
}

/// [`map`] for a `ty` that is inside of `layers`.
pub(super) fn map_in(
    ctxt: &GlobalCtxt<'_>,
    ty: Ty,
    site: Site,
    layers: Layers,
    f: &mut dyn FnMut(Region) -> Region,
) -> Ty {
    let tcx = ctxt.tcx();
    let bound = layers.bind();
    let change = |region: Region, layers: Layers, f: &mut dyn FnMut(Region) -> Region| {
        if region == Region::Erased && layers.bind() || !layers.outside(region) {
            region
        } else if region.here_level().is_some() {
            // One that `f` leaves as it is keeps its level.
            Some(f(Region::HERE))
                .filter(|found| *found != Region::HERE)
                .unwrap_or(region)
        } else {
            f(region)
        }
    };
    let within = match site {
        Site::Inferred | Site::Body => site,
        _ => Site::Plain,
    };
    let map_args = |substs: &Substs, layers: Layers, f: &mut dyn FnMut(Region) -> Region| {
        Substs(
            substs
                .0
                .iter()
                .map(|arg| match *arg {
                    GenericArg::Ty(ty) => GenericArg::Ty(map_in(ctxt, ty, within, layers, f)),
                    GenericArg::Region(region) => GenericArg::Region(change(region, layers, f)),
                })
                .collect(),
        )
    };
    let kind = match tcx.kind(ty) {
        TyKind::Ref(region, m, inner) => {
            let elided = region == Region::Erased;
            let region = change(region, layers, f);
            let behind = match site {
                Site::Inferred => site,
                Site::Body if elided && !bound => site,
                _ => Site::Behind(region),
            };
            TyKind::Ref(region, m, map_in(ctxt, inner, behind, layers, f))
        }
        TyKind::Ptr(m, inner) => TyKind::Ptr(m, map_in(ctxt, inner, within, layers, f)),
        TyKind::Slice(inner) => TyKind::Slice(map_in(ctxt, inner, within, layers, f)),
        TyKind::Array(inner, len) => TyKind::Array(map_in(ctxt, inner, within, layers, f), len),
        TyKind::Tuple(items) => TyKind::Tuple(
            items
                .into_iter()
                .map(|ty| map_in(ctxt, ty, within, layers, f))
                .collect(),
        ),
        TyKind::Adt(id, substs) => {
            let mut substs = map_args(&substs, layers, f);
            // Typeck may leave a type's lifetimes out.
            let want = ctxt.generics_of(id).lifetimes.len();
            let have = substs
                .0
                .iter()
                .filter(|arg| matches!(arg, GenericArg::Region(_)))
                .count();
            for _ in have..want {
                let region = change(Region::Erased, layers, f);
                substs.0.insert(have, GenericArg::Region(region));
            }
            TyKind::Adt(id, substs)
        }
        TyKind::FnDef(id, substs) => TyKind::FnDef(id, map_args(&substs, layers, f)),
        TyKind::Closure(id, substs) => TyKind::Closure(id, map_args(&substs, layers, f)),
        TyKind::Projection {
            trait_,
            substs,
            name,
        } => TyKind::Projection {
            trait_,
            substs: map_args(&substs, layers, f),
            name,
        },
        TyKind::Opaque(id, index, substs) => {
            let mut own: Vec<Region> = (substs.0.iter())
                .filter_map(|arg| match arg {
                    GenericArg::Region(region @ Region::Infer(_)) => Some(*region),
                    _ => None,
                })
                .collect();
            if own.is_empty() {
                own.push(Region::Erased);
            }
            let mut args = map_args(
                &Substs(
                    substs
                        .0
                        .iter()
                        .filter(|arg| matches!(arg, GenericArg::Ty(_)))
                        .copied()
                        .collect(),
                ),
                layers,
                f,
            );
            args.0.extend(own.into_iter().map(|region| {
                GenericArg::Region(if layers.outside(region) {
                    f(region)
                } else {
                    region
                })
            }));
            TyKind::Opaque(id, index, args)
        }
        TyKind::FnPtr(inputs, output) => TyKind::FnPtr(
            inputs
                .into_iter()
                .map(|ty| map_in(ctxt, ty, within, layers.enter(true), f))
                .collect(),
            map_in(ctxt, output, within, layers.enter(true), f),
        ),
        TyKind::Dyn(refs, bindings, region) => {
            let calls = refs.iter().any(|r| is_fn_trait(ctxt, r.trait_));
            let inside = if shiba_types::is_layer(tcx, ty) {
                layers.enter(calls)
            } else {
                layers
            };
            let refs: Vec<TraitRef> = refs
                .into_iter()
                .map(|mut reference| {
                    reference.substs = map_args(&reference.substs, inside, f);
                    reference
                })
                .collect();
            // Behind `&'r`, an unwritten region is `'r` (Rust's default).
            let region = match (region, site) {
                (Region::Erased, Site::Behind(outer)) => outer,
                _ => change(region, layers, f),
            };
            let bindings = bindings
                .into_iter()
                .map(|(def, ty)| (def, map_in(ctxt, ty, within, inside, f)))
                .collect();
            TyKind::Dyn(refs, bindings, region)
        }
        _ => return ty,
    };
    tcx.intern(kind)
}

/// `ty` as typeck knows it.
pub(super) fn erase(tcx: &TyCtxt<'_>, ty: Ty) -> Ty {
    /// Inside a `fn` type or a `dyn Fn(..)` an erased region reads as
    /// elided (bound), so a free one there (`'static`, a named one, a
    /// variable) erases to `'static`: still free, and typeck's selection
    /// ignores which. A [`Region::here`] of a callable type in `ty` stays, as what is found
    /// for `ty` is put back into the body.
    struct Erase(u32, Layers);
    impl shiba_types::Folder for Erase {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            // Nothing to erase.
            let flags = TyFlags::REGION | TyFlags::PROJECTION;
            if !tcx.flags(ty).intersects(flags) {
                return ty;
            }
            let (inside, own) = match tcx.kind_ref(ty) {
                TyKind::FnPtr(..) => (true, None),
                TyKind::Dyn(refs, _, region) => {
                    let calls = refs.iter().any(|r| {
                        matches!(tcx.def_name(r.trait_).as_str(), "Fn" | "FnMut" | "FnOnce")
                    });
                    // The `'static` default stays, as typeck lowered it.
                    let own = match *region {
                        Region::Static | Region::Infer(RegionVar(0)) => Region::Static,
                        region => self.fold_region(tcx, region),
                    };
                    (calls, Some(own))
                }
                _ => (false, None),
            };
            let around = self.1;
            if shiba_types::is_layer(tcx, ty) {
                self.1 = around.enter(inside);
            }
            self.0 += u32::from(inside);
            let ty = shiba_types::fold_ty(self, tcx, ty);
            self.0 -= u32::from(inside);
            self.1 = around;
            match tcx.kind(ty) {
                TyKind::Dyn(refs, bindings, region) if own.is_some_and(|own| own != region) => {
                    tcx.intern(TyKind::Dyn(refs, bindings, own.unwrap_or(region)))
                }
                TyKind::Projection {
                    trait_,
                    mut substs,
                    name,
                } if shiba_hir::opaque_assoc_method(name).is_some() => {
                    substs.0.retain(|arg| matches!(arg, GenericArg::Ty(_)));
                    tcx.intern(TyKind::Projection {
                        trait_,
                        substs,
                        name,
                    })
                }
                TyKind::Opaque(id, index, mut substs) => {
                    substs.0.retain(|arg| matches!(arg, GenericArg::Ty(_)));
                    tcx.intern(TyKind::Opaque(id, index, substs))
                }
                _ => ty,
            }
        }
        fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
            if !self.1.outside(region) {
                region
            } else if self.0 > 0 && region != Region::Erased {
                Region::Static
            } else {
                Region::Erased
            }
        }
    }
    shiba_types::Folder::fold_ty(&mut Erase(0, Layers::default()), tcx, ty)
}
