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

/// How the lifetimes of a std type are judged. One that holds a raw pointer does not tell by
/// its fields.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum OfStd {
    /// As its type parameters, all alike: what the borrow checker goes by.
    Alike,
    /// Each by its own use, `'a` of `IterMut<'a, T>` as in Rust: only to say which of an
    /// impl's signatures, all accepted by the other rule, is refused.
    Each,
}

/// The variances of the lifetime and type parameters of `def`.
///
/// Memoized in `GlobalCtxt`, not a thread-local: a daemon or a test binary
/// reuses the thread across packages, where `DefId`s collide, and a wrong
/// variance is unsound.
pub fn variances(ctxt: &GlobalCtxt<'_>, def: DefId) -> Variances {
    variances_by(ctxt, OfStd::Alike, def)
}

pub(crate) fn variances_by(ctxt: &GlobalCtxt<'_>, of_std: OfStd, def: DefId) -> Variances {
    if let Some(found) = ctxt.variances(of_std, def) {
        return found;
    }
    let mut guess: FxHashMap<DefId, (Vec<Var>, Vec<Var>)> = FxHashMap::default();
    loop {
        let before = guess.clone();
        let mut seen = FxHashSet::default();
        variance_of(ctxt, of_std, def, &mut guess, &mut seen);
        if guess == before {
            break;
        }
    }
    // Not kept when a type it reaches is not lowered yet.
    if guess.keys().all(|&id| ctxt.adt_def(id).is_some()) {
        ctxt.store_variances(of_std, &guess);
    }
    Arc::new(guess.remove(&def).unwrap_or_else(|| {
        let generics = ctxt.generics_of(def);
        all_of(Var::Inv, (generics.lifetimes.len(), generics.params.len()))
    }))
}

fn all_of(var: Var, (lifetimes, params): (usize, usize)) -> (Vec<Var>, Vec<Var>) {
    (vec![var; lifetimes], vec![var; params])
}

fn variance_of(
    ctxt: &GlobalCtxt<'_>,
    of_std: OfStd,
    def: DefId,
    guess: &mut FxHashMap<DefId, (Vec<Var>, Vec<Var>)>,
    seen: &mut FxHashSet<DefId>,
) {
    if !seen.insert(def) {
        return;
    }
    let generics = ctxt.generics_of(def);
    let (lifetimes, params) = (generics.lifetimes.len(), generics.params.len());
    let Some(adt) = ctxt.adt_def(def) else {
        guess.insert(def, all_of(Var::Inv, (lifetimes, params)));
        return;
    };
    // The type parameters of a std type have one variance, which a list may give.
    let std = crate::export::in_std(ctxt, def).then(|| {
        if crate::method_regions::invariant(ctxt, def) {
            Var::Inv
        } else {
            Var::Co
        }
    });
    let alike =
        of_std == OfStd::Alike || lifetimes == 0 || ctxt.tcx().def_name(def).as_str() == "Scope";
    if let Some(all) = std.filter(|_| alike) {
        guess.insert(def, all_of(all, (lifetimes, params)));
        return;
    }
    // `Ref<'a, T>` holds a raw pointer: no field of it tells of `'a`.
    let least = if std.is_some() { Var::Co } else { Var::Bi };
    guess
        .entry(def)
        .or_insert_with(|| (vec![least; lifetimes], vec![std.unwrap_or(Var::Bi); params]));
    for variant in &adt.variants {
        for field in &variant.fields {
            let mut uses = (vec![Var::Bi; lifetimes], vec![Var::Bi; params]);
            variance_in(ctxt, of_std, field.ty, Var::Co, &mut uses, guess, seen);
            let own = guess.get_mut(&def).unwrap_or_else(|| unreachable!());
            for (a, b) in own.0.iter_mut().zip(uses.0) {
                *a = a.join(b);
            }
            if std.is_none() {
                for (a, b) in own.1.iter_mut().zip(uses.1) {
                    *a = a.join(b);
                }
            }
        }
    }
}

fn variance_in(
    ctxt: &GlobalCtxt<'_>,
    of_std: OfStd,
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
            variance_in(ctxt, of_std, inner, at, uses, guess, seen);
        }
        TyKind::Ptr(m, inner) => {
            let at = if m.is_mut() { Var::Inv } else { at };
            variance_in(ctxt, of_std, inner, at, uses, guess, seen);
        }
        TyKind::Adt(id, substs) => {
            let (regions, tys) = if let Some(found) = ctxt.variances(of_std, id) {
                (*found).clone()
            } else {
                variance_of(ctxt, of_std, id, guess, seen);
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
                        variance_in(ctxt, of_std, *own, at, uses, guess, seen);
                        t += 1;
                    }
                }
            }
        }
        TyKind::Tuple(items) => {
            for item in items {
                variance_in(ctxt, of_std, item, at, uses, guess, seen);
            }
        }
        TyKind::Array(item, _) | TyKind::Slice(item) => {
            variance_in(ctxt, of_std, item, at, uses, guess, seen);
        }
        TyKind::FnPtr(inputs, output) => {
            for input in inputs {
                variance_in(ctxt, of_std, input, at.then(Var::Contra), uses, guess, seen);
            }
            variance_in(ctxt, of_std, output, at, uses, guess, seen);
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
                variance_in(ctxt, of_std, part, Var::Inv, uses, guess, seen);
            }
        }
        _ => {
            for part in ty.walk(tcx) {
                variance_in(ctxt, of_std, part, Var::Inv, uses, guess, seen);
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
