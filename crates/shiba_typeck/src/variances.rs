//! The variance of a definition's lifetime and type parameters, kept in
//! `GlobalCtxt` so a daemon that reuses a thread across packages cannot read
//! another package's answer for a colliding `DefId`.

use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_hir::DefId;
use shiba_types::{GenericArg, Region, Ty, TyCtxt, TyFlags, TyKind};

use crate::global::GlobalCtxt;

/// The variance of one parameter.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Var {
    Bi,
    Co,
    Contra,
    Inv,
}

impl Var {
    #[must_use]
    pub fn join(self, other: Var) -> Var {
        match (self, other) {
            (Var::Bi, x) | (x, Var::Bi) => x,
            (x, y) if x == y => x,
            _ => Var::Inv,
        }
    }

    #[must_use]
    pub fn then(self, inner: Var) -> Var {
        match (self, inner) {
            (Var::Bi, _) | (_, Var::Bi) => Var::Bi,
            (Var::Inv, _) | (_, Var::Inv) => Var::Inv,
            (Var::Co, x) => x,
            (Var::Contra, Var::Co) => Var::Contra,
            (Var::Contra, _) => Var::Co,
        }
    }
}

/// (lifetimes, type parameters).
pub type Variances = Arc<(Vec<Var>, Vec<Var>)>;

/// A round of the variance fixpoint: the guesses for every definition it
/// reached.
pub type Guess = FxHashMap<DefId, (Vec<Var>, Vec<Var>)>;

/// The variances of the lifetime and type parameters of `def`.
///
/// Memoized in `GlobalCtxt`, not a thread-local: a daemon or a test binary
/// reuses the thread across packages, where `DefId`s collide, and a wrong
/// variance is unsound.
pub fn variances(ctxt: &GlobalCtxt<'_>, def: DefId) -> Variances {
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
        Arc::new((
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
    if crate::export::in_std(ctxt, def) {
        let all = if crate::method_regions::invariant(ctxt, def) {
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
pub fn regions_of(tcx: &TyCtxt<'_>, ty: Ty, out: &mut Vec<Region>) {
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
    out.retain(|region| {
        *region != Region::Erased || !matches!(tcx.kind_ref(ty), TyKind::FnPtr(..))
    });
}
