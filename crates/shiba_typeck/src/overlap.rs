//! Two impls that are for one type only by what an associated type names:
//! `impl<A: Has> Tr<<A as Has>::T> for F<A>` and `impl Tr<P> for F<X>`, where `X::T` is `P`.
//!
//! Such a pair is refused only with an example: a type for each parameter with which the two
//! headers are the same and every bound of both impls holds. No other pair is, as a program that
//! Rust takes would then have an error. The search is short, so an overlap may be missed.

use std::cell::Cell;

use rustc_hash::FxHashMap;
use shiba_ast::Symbol;
use shiba_hir::DefId;
use shiba_types::{
    Folder, GenericArg, IntTy, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind, UintTy,
};

use crate::global::GlobalCtxt;
use crate::impls::Erase;
use crate::solve::{shifted_by, unify_pattern, Solver, RIGHT};

/// The types of a header, the self type first, with what their associated types name whatever the
/// parameters are, and the same with a parameter of its own for each that is still open. `None`
/// if one is too large. Made once, for the first pair that asks.
pub(crate) type Resolved = std::sync::OnceLock<Option<(Vec<Ty>, Vec<Ty>)>>;

/// How many choices of a type are tried for one pair, and for one parameter.
const TRIES: u32 = 200;
const CHOICES: usize = 48;
/// The parts of a type that is still compared, as one may double at each step, and of all types
/// that are read for one pair.
const PARTS: usize = 10_000;
const ALL_PARTS: usize = 200_000;

/// The header of an impl. The parameters of `tys` start at `offset`.
pub(crate) struct Side<'h> {
    pub id: DefId,
    pub offset: u32,
    pub tys: &'h [Ty],
    pub resolved: &'h Resolved,
}

/// Whether there is a type that both impls are for.
pub(crate) fn has_example(
    ctxt: &GlobalCtxt<'_>,
    solver: &Solver<'_, '_>,
    left: &Side<'_>,
    right: &Side<'_>,
) -> bool {
    let tcx = ctxt.tcx();
    let named = |side: &Side<'_>| {
        (side.tys.iter()).any(|&ty| tcx.flags(ty).intersects(TyFlags::PROJECTION))
    };
    if left.tys.len() != right.tys.len() || !named(left) && !named(right) {
        return false;
    }
    let (Some((xs, open_xs)), Some((ys, open_ys))) = (
        resolved(solver, left, 2 * RIGHT),
        resolved(solver, right, 3 * RIGHT),
    ) else {
        return false;
    };
    // Most pairs end here.
    let mut bindings = FxHashMap::default();
    if !(open_xs.iter().zip(open_ys)).all(|(&a, &b)| unify_pattern(ctxt, a, b, &mut bindings)) {
        return false;
    }
    let mut state = State {
        equal: xs.iter().copied().zip(ys.iter().copied()).collect(),
        next: 4 * RIGHT,
        ..State::default()
    };
    let mut search = Search {
        ctxt,
        solver,
        tries: TRIES,
        fuel: Cell::new(ALL_PARTS),
    };
    // Before anything of the bounds is read.
    if !search.settle(&mut state) {
        return false;
    }
    search.add(&mut state, left.id, left.offset);
    search.add(&mut state, right.id, right.offset);
    search.run(state)
}

/// [`Resolved`] of a header, whose new parameters come after `free`.
fn resolved<'h>(
    solver: &Solver<'_, '_>,
    side: &Side<'h>,
    free: u32,
) -> Option<&'h (Vec<Ty>, Vec<Ty>)> {
    let tcx = solver.tcx();
    let types = side.resolved.get_or_init(|| {
        let mut all = Vec::new();
        for &ty in side.tys {
            let ty = solver.normalize(ty, &[]);
            if !fits(tcx, ty, &Cell::new(PARTS)) {
                return None;
            }
            all.push(ty);
        }
        let mut any = AnyNamed(free);
        let open = all.iter().map(|&ty| any.fold_ty(tcx, ty)).collect();
        Some((all, open))
    });
    types.as_ref()
}

/// Puts a new parameter in the place of each associated type.
struct AnyNamed(u32);

impl Folder for AnyNamed {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        if !tcx.flags(ty).intersects(TyFlags::PROJECTION) {
            return ty;
        }
        if !matches!(tcx.kind_ref(ty), TyKind::Projection { .. }) {
            return shiba_types::fold_ty(self, tcx, ty);
        }
        self.0 += 1;
        tcx.intern(TyKind::Param(self.0, Symbol::intern("_")))
    }
}

#[derive(Default, Clone)]
struct State {
    /// What each parameter stands for.
    bindings: FxHashMap<u32, Ty>,
    /// What has to be the same type.
    equal: Vec<(Ty, Ty)>,
    /// The associated types that are not known yet, each with a parameter in its place.
    open: Vec<(Ty, u32)>,
    /// The impls whose bounds have to hold, with the offsets of their parameters.
    impls: Vec<(DefId, u32)>,
    /// The next parameter that nothing uses.
    next: u32,
}

struct Search<'s, 'a, 'pkg> {
    ctxt: &'s GlobalCtxt<'pkg>,
    solver: &'s Solver<'a, 'pkg>,
    tries: u32,
    /// How many parts of types may still be read.
    fuel: Cell<usize>,
}

impl Search<'_, '_, '_> {
    /// Tries types for what is still open in `state`.
    fn run(&mut self, mut state: State) -> bool {
        if self.tries == 0 {
            return false;
        }
        self.tries -= 1;
        if !self.settle(&mut state) {
            return false;
        }
        let Some((param, is_const)) = self.next_param(&state) else {
            return self.holds(&mut state);
        };
        for (ty, of) in self.choices(&mut state, param, is_const) {
            let mut state = state.clone();
            if let Some(id) = of {
                let offset = state.next;
                state.next += self.params(id).last().map_or(0, |last| last.0 + 1);
                self.add(&mut state, id, offset);
                let ty = shifted_by(self.ctxt, ty, offset);
                state.bindings.insert(param, ty);
            } else {
                state.bindings.insert(param, ty);
            }
            if self.run(state) {
                return true;
            }
        }
        false
    }

    /// Asks for the bounds of `id` too: `T: Has<Out = U>` says what is the same.
    fn add(&self, state: &mut State, id: DefId, offset: u32) {
        state.impls.push((id, offset));
        for binding in self.ctxt.bindings_of(id) {
            let bound = &binding.bound;
            let mut args = vec![GenericArg::Ty(bound.self_ty)];
            args.extend(bound.substs.0.iter().copied());
            let named = self.ctxt.tcx().intern(TyKind::Projection {
                trait_: bound.trait_,
                substs: Substs::new(args),
                name: self.ctxt.pkg().def(binding.assoc).name,
            });
            let own = |ty| shifted_by(self.ctxt, ty, offset);
            state.equal.push((own(named), own(binding.value)));
        }
    }

    /// Binds what follows from what is known. `false` if no types can make all of it true.
    fn settle(&self, state: &mut State) -> bool {
        let tcx = self.ctxt.tcx();
        loop {
            let before = (state.bindings.len(), state.open.len());
            let open = (state.open.iter())
                .map(|&(ty, at)| (tcx.intern(TyKind::Param(at, Symbol::intern("_"))), ty));
            for (a, b) in open.chain(state.equal.iter().copied()).collect::<Vec<_>>() {
                let (Some(a), Some(b)) = (self.known(state, a), self.known(state, b)) else {
                    return false;
                };
                if a != b && !unify_pattern(self.ctxt, a, b, &mut state.bindings) {
                    return false;
                }
            }
            // `A = <A as Has>::T` makes a new one each time: a type for `A` decides it.
            if before == (state.bindings.len(), state.open.len()) || state.open.len() > 24 {
                return true;
            }
        }
    }

    /// `ty` with all that is known of it, and a parameter for each associated type that is not.
    /// `None` if one names nothing, or the type is too large.
    fn known(&self, state: &mut State, ty: Ty) -> Option<Ty> {
        let tcx = self.ctxt.tcx();
        let ty = self
            .solver
            .normalize(bound(tcx, &self.fuel, state, ty)?, &[]);
        if tcx.flags(ty).intersects(TyFlags::ERROR | TyFlags::INFER) || !fits(tcx, ty, &self.fuel) {
            return None;
        }
        if !tcx.flags(ty).intersects(TyFlags::PROJECTION) {
            return Some(ty);
        }
        struct Open<'s> {
            state: &'s mut State,
            is_none: bool,
        }
        impl Folder for Open<'_> {
            fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
                if !tcx.flags(ty).intersects(TyFlags::PROJECTION) {
                    return ty;
                }
                if !matches!(tcx.kind_ref(ty), TyKind::Projection { .. }) {
                    return shiba_types::fold_ty(self, tcx, ty);
                }
                self.is_none |= !ty.has_params(tcx);
                let seen = self.state.open.iter().find(|&&(open, _)| open == ty);
                let at = seen.map(|&(_, at)| at).unwrap_or_else(|| {
                    let at = self.state.next;
                    self.state.next += 1;
                    self.state.open.push((ty, at));
                    at
                });
                tcx.intern(TyKind::Param(at, Symbol::intern("_")))
            }
        }
        let mut open = Open {
            state,
            is_none: false,
        };
        let ty = open.fold_ty(tcx, ty);
        if open.is_none {
            return None;
        }
        bound(tcx, &self.fuel, state, ty)
    }

    /// The parameters of an impl: the index of each, whether it is a const, and whether it may be
    /// unsized.
    fn params(&self, id: DefId) -> Vec<(u32, bool, bool)> {
        let generics = self.ctxt.generics_of(id);
        let indexed = generics.params.iter().zip(generics.offset..);
        let of = |(param, at): (&crate::global::GenericParam, u32)| {
            let is_relaxed = param.is_const || self.ctxt.relaxes_sized(param.def_id);
            (at, param.is_const, is_relaxed)
        };
        indexed.map(of).collect()
    }

    /// A parameter that is still open, and whether it is a const: first one that an associated
    /// type waits for.
    fn next_param(&self, state: &State) -> Option<(u32, bool)> {
        let tcx = self.ctxt.tcx();
        let all: Vec<(u32, bool)> = (state.impls.iter())
            .flat_map(|&(id, offset)| {
                let params = self.params(id).into_iter();
                params.map(move |(at, is_const, _)| (offset + at, is_const))
            })
            .collect();
        let root = |at: u32| {
            let ty = tcx.intern(TyKind::Param(at, Symbol::intern("_")));
            bound(tcx, &self.fuel, state, ty).unwrap_or(ty)
        };
        let first = |ty: Ty| {
            let mut stack = vec![ty];
            while let Some(ty) = stack.pop() {
                if let TyKind::Param(at, _) = *tcx.kind_ref(ty) {
                    return Some(at);
                }
                if ty.has_params(tcx) {
                    stack.extend(ty.walk(tcx));
                }
            }
            None
        };
        let waiting =
            (state.open.iter()).filter_map(|&(ty, _)| first(bound(tcx, &self.fuel, state, ty)?));
        let rest = all.iter().filter_map(|&(at, _)| first(root(at)));
        let open = waiting.chain(rest).next()?;
        let is_const = (all.iter()).any(|&(at, is_const)| {
            is_const && matches!(tcx.kind_ref(root(at)), TyKind::Param(own, _) if *own == open)
        });
        Some((open, is_const))
    }

    /// Types to try for `param`: those with an impl of the rarest trait that it needs, each with
    /// that impl, then some that have most of std's traits.
    fn choices(&self, state: &mut State, param: u32, is_const: bool) -> Vec<(Ty, Option<DefId>)> {
        let tcx = self.ctxt.tcx();
        if is_const {
            return [1, 0, 2].map(|n| (tcx.const_usize(n), None)).to_vec();
        }
        let mut rarest: Option<&[DefId]> = None;
        for (id, offset) in state.impls.clone() {
            for bound in self.ctxt.predicates_of(id) {
                let self_ty = self.known(state, shifted_by(self.ctxt, bound.self_ty, offset));
                let is_param =
                    |ty: Ty| matches!(tcx.kind_ref(ty), TyKind::Param(at, _) if *at == param);
                let impls = self.ctxt.impls_of_trait(bound.trait_);
                if self_ty.is_some_and(is_param)
                    && !impls.is_empty()
                    && rarest.is_none_or(|old| impls.len() < old.len())
                {
                    rarest = Some(impls);
                }
            }
        }
        let mut found = Vec::new();
        for &id in rarest.unwrap_or(&[]) {
            let Some(of) = self.ctxt.impl_trait_ref(id) else {
                continue;
            };
            let is_open = TyFlags::PROJECTION | TyFlags::ERROR | TyFlags::INFER;
            if tcx.flags(of.self_ty).intersects(is_open)
                || matches!(tcx.kind_ref(of.self_ty), TyKind::Param(..))
            {
                continue;
            }
            found.push((of.self_ty, Some(id)));
        }
        // One without parameters is an example at once.
        found.sort_by_key(|(ty, _)| ty.has_params(tcx));
        found.truncate(CHOICES);
        found.push((tcx.int(IntTy::I32), None));
        found.push((tcx.uint(UintTy::U8), None));
        found
    }

    /// Whether `ty` has a struct or tuple that ends in a `str`, slice or `dyn`: which bounds such
    /// a type meets is not always known here.
    fn has_unsized_end(&self, ty: Ty) -> bool {
        let tcx = self.ctxt.tcx();
        let mut stack = vec![ty];
        while let Some(ty) = stack.pop() {
            let is_whole = matches!(tcx.kind_ref(ty), TyKind::Adt(..) | TyKind::Tuple(_));
            if is_whole && self.solver.ends_unsized(ty) {
                return true;
            }
            stack.extend(ty.walk(tcx));
        }
        false
    }

    /// Whether the types in `state`, one for each parameter, are an example.
    fn holds(&self, state: &mut State) -> bool {
        let tcx = self.ctxt.tcx();
        let whole = |state: &mut State, ty: Ty| {
            let ty = self.known(state, ty)?;
            let is_whole =
                !ty.has_params(tcx) && !hides_lifetime(tcx, ty) && !self.has_unsized_end(ty);
            is_whole.then(|| Erase.fold_ty(tcx, ty))
        };
        for (a, b) in state.equal.clone() {
            // `unify_pattern` does not read all of a `dyn`.
            let a = whole(state, a);
            if a.is_none() || a != whole(state, b) {
                return false;
            }
        }
        state.impls.clone().into_iter().all(|(id, offset)| {
            let is_sized = self.params(id).into_iter().all(|(at, _, is_relaxed)| {
                let ty = tcx.intern(TyKind::Param(offset + at, Symbol::intern("_")));
                bound(tcx, &self.fuel, state, ty).is_some_and(|ty| {
                    let kind = tcx.kind_ref(ty);
                    is_relaxed || !matches!(kind, TyKind::Str | TyKind::Slice(_) | TyKind::Dyn(..))
                })
            });
            is_sized
                && self.ctxt.predicates_of(id).iter().all(|bound| {
                    // The solver does not compare what such a type takes and returns.
                    let name = self.ctxt.lang_name(bound.trait_);
                    if matches!(name, Some("Fn" | "FnMut" | "FnOnce")) {
                        return false;
                    }
                    let mut own = |ty| whole(state, shifted_by(self.ctxt, ty, offset));
                    let Some(self_ty) = own(bound.self_ty) else {
                        return false;
                    };
                    let args = (bound.substs.0.iter()).map(|arg| match *arg {
                        GenericArg::Ty(ty) => own(ty).map(GenericArg::Ty),
                        region @ GenericArg::Region(_) => Some(region),
                    });
                    let Some(args) = args.collect::<Option<Vec<_>>>() else {
                        return false;
                    };
                    let goal = TraitRef {
                        trait_: bound.trait_,
                        self_ty,
                        substs: Substs::new(args),
                    };
                    let goal = Erase.fold_trait_ref(tcx, goal);
                    self.solver.select(&goal, &[]).is_ok()
                })
        })
    }
}

/// `ty` with what its parameters stand for. `None` if that is too large.
fn bound(tcx: &TyCtxt, fuel: &Cell<usize>, state: &State, mut ty: Ty) -> Option<Ty> {
    struct Bound<'b> {
        bindings: &'b FxHashMap<u32, Ty>,
        is_changed: bool,
    }
    impl Folder for Bound<'_> {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            if !ty.has_params(tcx) {
                return ty;
            }
            if let TyKind::Param(at, _) = tcx.kind_ref(ty) {
                let own = self.bindings.get(at).copied();
                self.is_changed |= own.is_some();
                return own.unwrap_or(ty);
            }
            shiba_types::fold_ty(self, tcx, ty)
        }
    }
    loop {
        let mut folder = Bound {
            bindings: &state.bindings,
            is_changed: false,
        };
        ty = folder.fold_ty(tcx, ty);
        if !fits(tcx, ty, fuel) {
            return None;
        }
        if !folder.is_changed {
            return Some(ty);
        }
    }
}

/// Whether `ty` is small enough, also for what is left of `fuel`.
fn fits(tcx: &TyCtxt, ty: Ty, fuel: &Cell<usize>) -> bool {
    let most = PARTS.min(fuel.get());
    let mut stack = vec![ty];
    for read in 0..most {
        let Some(ty) = stack.pop() else {
            fuel.set(fuel.get() - read);
            return true;
        };
        stack.extend(ty.walk(tcx));
    }
    fuel.set(fuel.get() - most);
    false
}

/// Whether `ty` has a lifetime inside a `fn` or `dyn` type, where `fn(&u8)` and `fn(&'static u8)`
/// are two types that read alike here.
fn hides_lifetime(tcx: &TyCtxt, ty: Ty) -> bool {
    let mut stack = vec![(ty, false)];
    while let Some((ty, is_inside)) = stack.pop() {
        let kind = tcx.kind_ref(ty);
        let has_own = match kind {
            TyKind::Ref(..) => true,
            TyKind::Adt(_, substs) => {
                (substs.0.iter()).any(|arg| matches!(arg, GenericArg::Region(_)))
            }
            _ => false,
        };
        if is_inside && has_own {
            return true;
        }
        let is_inside = is_inside || matches!(kind, TyKind::FnPtr(..) | TyKind::Dyn(..));
        stack.extend(ty.walk(tcx).map(|part| (part, is_inside)));
    }
    false
}
