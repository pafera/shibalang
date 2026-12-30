//! The trait's types as the impl sees them, with their lifetimes.

use rustc_hash::FxHashMap;
use shiba_ast::Symbol;
use shiba_hir::{DefId, DefKind};
use shiba_types::{fold_ty, Folder, GenericArg, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

use crate::binding::Binding;
use crate::global::GlobalCtxt;
use crate::infer::InferCtxt;
use crate::lower::OwnLifetimes;
use crate::solve::Solver;

/// Puts the impl's arguments in place of the trait's parameters.
pub(super) struct ToImpl<'a, 'pkg> {
    pub(super) ctxt: &'a GlobalCtxt<'pkg>,
    pub(super) reference: &'a TraitRef,
    /// The impl.
    pub(super) impl_id: DefId,
    /// The impl's own where-clauses, so a projection of one of its parameters
    /// can be normalized.
    pub(super) impl_env: &'a [TraitRef],
    /// The associated types those where-clauses bind.
    pub(super) impl_bindings: Vec<Binding>,
    pub(super) trait_own: u32,
    /// The trait method's own parameters, by index and name.
    pub(super) want_own: Vec<(u32, Symbol)>,
    /// The impl method's own parameters, in order.
    pub(super) own: Vec<Ty>,
}

impl ToImpl<'_, '_> {
    /// `ty` with what its associated types are.
    fn put(&self, ty: Ty) -> Ty {
        if !(self.ctxt.tcx().flags(ty)).intersects(TyFlags::PROJECTION) {
            return ty;
        }
        super::super::solved();
        let infcx = InferCtxt::new(self.ctxt.tcx());
        let closures = FxHashMap::default();
        let solver = Solver::new(self.ctxt, &infcx, &closures).with_bindings(&self.impl_bindings);
        Named::put(self.ctxt, &solver, self.impl_env, ty)
    }

    /// The impl's value for the associated type `name` of the trait or of a
    /// supertrait, which another impl for the same type may define.
    fn assoc_value(&self, name: Symbol, own: &[GenericArg]) -> Option<Ty> {
        let pkg = self.ctxt.pkg();
        if let Some(value) = self.ctxt.impl_assoc_ty(self.impl_id, name) {
            let mut own = OwnLifetimes {
                above: self.ctxt.lifetimes_above(Some(self.impl_id)),
                regions: own.to_vec(),
            };
            let value = own.fold_ty(self.ctxt.tcx(), value);
            return Some(self.put(value));
        }
        super::super::solved();
        let infcx = InferCtxt::new(self.ctxt.tcx());
        let closures = FxHashMap::default();
        let solver = Solver::new(self.ctxt, &infcx, &closures).with_bindings(&self.impl_bindings);
        let elaborated = crate::check::elaborate(self.ctxt, vec![self.reference.clone()]);
        // `elaborate` lists a bound's supertraits before the bound itself, so
        // the whole list is worth a look: `Self::Item` is declared on
        // `Iterator`, not on `DoubleEndedIterator`.
        elaborated.iter().find_map(|bound| {
            let declares = pkg.children(bound.trait_).iter().any(|&child| {
                let data = pkg.def(child);
                data.kind == DefKind::AssocType && data.name == name
            });
            if !declares {
                return None;
            }
            solver.assoc_type_in(bound, name, own, self.impl_env)
        })
    }
}

impl Folder for ToImpl<'_, '_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        let TyKind::Param(index, name) = tcx.kind(ty) else {
            let ty = fold_ty(self, tcx, ty);
            // `<Self as Trait>::Item` is what this impl says it is, once the
            // self type has been put in place.
            let TyKind::Projection {
                trait_,
                substs,
                name,
            } = tcx.kind(ty)
            else {
                return ty;
            };
            if substs.ty(0) == Some(self.reference.self_ty) {
                let own = self.ctxt.split_projection(trait_, name, &substs).1;
                if let Some(value) = self.assoc_value(name, own) {
                    return value;
                }
            }
            // `<I as Iterator>::Item` with `I` one of the impl's parameters is
            // decided by the impl's own where-clauses.
            return self.put(ty);
        };
        if index < self.trait_own {
            return self.reference.substs.ty(index as usize).unwrap_or(ty);
        }
        if index == self.trait_own {
            return self.reference.self_ty;
        }
        if let Some(position) = self.want_own.iter().position(|&own| own == (index, name)) {
            return self.own.get(position).copied().unwrap_or(ty);
        }
        // An associated type the opaque-parameter lowering named; anything
        // else is one of the impl's own parameters, which stays as it is.
        self.assoc_value(name, &[]).unwrap_or(ty)
    }
}

/// Puts in each associated type with its lifetimes and those of its impl's header, which
/// `normalize` erases.
pub(super) struct Named<'s, 'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    solver: &'s Solver<'a, 'pkg>,
    env: &'s [TraitRef],
    /// What was found, and those being looked at: one defined by itself is left.
    known: FxHashMap<Ty, Option<Ty>>,
    /// The other types that name one: a type may have a part many times.
    seen: FxHashMap<Ty, Ty>,
}

impl<'s, 'a, 'pkg> Named<'s, 'a, 'pkg> {
    pub(super) fn put(
        ctxt: &'a GlobalCtxt<'pkg>,
        solver: &'s Solver<'a, 'pkg>,
        env: &'s [TraitRef],
        ty: Ty,
    ) -> Ty {
        if !ctxt.tcx().flags(ty).intersects(TyFlags::PROJECTION) {
            return ty;
        }
        super::super::solved();
        // One without an end is reported at the impl that gives it.
        if solver.no_end(ty, env).is_some() {
            return ty;
        }
        let mut named = Named {
            ctxt,
            solver,
            env,
            known: FxHashMap::default(),
            seen: FxHashMap::default(),
        };
        solver.normalize(named.fold_ty(ctxt.tcx(), ty), env)
    }
}

impl Folder for Named<'_, '_, '_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        if !tcx.flags(ty).intersects(TyFlags::PROJECTION) {
            return ty;
        }
        if let Some(&seen) = self.seen.get(&ty) {
            return seen;
        }
        let written = ty;
        let ty = fold_ty(self, tcx, ty);
        let TyKind::Projection {
            trait_,
            substs,
            name,
        } = tcx.kind(ty)
        else {
            self.seen.insert(written, ty);
            return ty;
        };
        let (args, own) = self.ctxt.split_projection(trait_, name, &substs);
        let Some((GenericArg::Ty(self_ty), rest)) = args.split_first() else {
            return ty;
        };
        let reference = TraitRef {
            trait_,
            self_ty: *self_ty,
            substs: Substs(rest.to_vec()),
        };
        // One that never ends is `normalize`'s to tell.
        if let Some(known) = self.known.get(&ty) {
            return known.unwrap_or(ty);
        }
        if self.known.len() >= 256 {
            return ty;
        }
        self.known.insert(ty, None);
        // `type A<'x> = <T as Tr>::B<'x>`.
        let value = match self.solver.assoc_type_in(&reference, name, own, self.env) {
            Some(value) if value != ty => self.fold_ty(tcx, value),
            value => value.unwrap_or(ty),
        };
        self.known.insert(ty, Some(value));
        value
    }
}
