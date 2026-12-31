//! The where-clauses of an impl's method against the trait's: a caller through the trait has
//! shown only what the trait's say. It runs after all other checks of the method and only adds
//! errors, so whatever it cannot tell it leaves alone.

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::Symbol;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::DefId;
use shiba_types::{Folder, GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

use super::Erase;
use crate::binding::Binding;
use crate::global::GlobalCtxt;
use crate::infer::InferCtxt;
use crate::solve::{ImplSource, SelectionError, Solver};

pub(super) mod consts;
mod facts;
mod put;
mod regions;
mod variances;

use facts::{aliases, parts, Facts};
use put::{Named, ToImpl};
use regions::{calls, names_lifetimes, Mark, Put, Regions};

/// Impls that ask for impls, as deep as `select` goes, and all that are looked at.
const DEPTH: u32 = 128;
const STEPS: u32 = 2_000;

/// `E0756` for a where-clause of `method`, of the impl `id` for `reference`, that the trait's
/// `wanted` does not have, and `E0805` for one that it has with other lifetimes:
/// `T: Conv<&'static str>` for `T: Conv<&'a str>`.
pub(super) fn check(
    ctxt: &GlobalCtxt<'_>,
    (id, wanted, method): (DefId, DefId, DefId),
    reference: &TraitRef,
    sink: &mut ErrorSink,
) {
    let tcx = ctxt.tcx();
    let have = ctxt.predicates_of(method);
    let bindings = ctxt.own_bindings(method);
    // The impl's own bounds hold for every method of it.
    let of_impl = ctxt.declared_param_outlives(id);
    let mut outlive = ctxt.declared_param_outlives(method);
    outlive.retain(|bound| !of_impl.contains(bound));
    // `Vec<T>: 'a` and `Self: 'a`.
    let types_of_impl = ctxt.declared_proj_outlives(id);
    let mut types_outlive = ctxt.declared_proj_outlives(method);
    types_outlive.retain(|bound| !types_of_impl.contains(bound));
    if bindings.is_empty() && have.is_empty() && outlive.is_empty() && types_outlive.is_empty() {
        return;
    }
    let (Some(want_sig), Some(have_sig)) = (ctxt.fn_sig(wanted), ctxt.fn_sig(method)) else {
        return;
    };
    super::solved();
    let (name, span) = (ctxt.pkg().def(method).name, ctxt.pkg().def(method).span);
    let of_trait = ctxt.pkg().def(wanted).name;
    let mut report = |code, message: String| {
        sink.emit(Diagnostic::error(code, span, message));
    };

    // The trait's view, as the impl sees it: with a mark for each lifetime of the trait's.
    let impl_env = crate::check::param_env(ctxt, id);
    let (theirs, ours) = (ctxt.generics_of(wanted), ctxt.generics_of(method));
    let mut to_impl = ToImpl {
        ctxt,
        reference,
        impl_id: id,
        impl_env: &impl_env,
        impl_bindings: crate::check::body_bindings(ctxt, id),
        trait_own: ctxt.generics_of(reference.trait_).params.len() as u32,
        want_own: (theirs.params.iter().enumerate())
            .map(|(index, param)| (theirs.offset + index as u32, param.name))
            .collect(),
        own: (ours.params.iter().enumerate())
            .map(|(index, param)| tcx.intern(TyKind::Param(ours.offset + index as u32, param.name)))
            .collect(),
    };
    let mut mark = Mark::default();
    let types: Vec<Ty> = (want_sig.inputs.iter().chain([&want_sig.output]))
        .map(|&ty| {
            let marked = mark.fold_ty(tcx, ty);
            to_impl.fold_ty(tcx, marked)
        })
        .collect();
    let mut put = |bound: &TraitRef| {
        let marked = mark.of_bound(ctxt, bound);
        to_impl.fold_trait_ref(tcx, marked)
    };
    let mut env: Vec<TraitRef> = ctxt.predicates_of(wanted).iter().map(&mut put).collect();
    let mut known = ctxt.bindings_of(id);
    for binding in ctxt.own_bindings(wanted) {
        let bound = put(&binding.bound);
        known.push(Binding {
            bound,
            assoc: binding.assoc,
            value: put(&alone(wanted, binding.value)).self_ty,
        });
    }
    let mut long: Vec<(Ty, Region)> = Vec::new();
    let said = (ctxt.declared_param_outlives(wanted).into_iter())
        .filter_map(|(index, lifetime)| Some((param(ctxt, wanted, index)?, lifetime)))
        .chain(ctxt.declared_proj_outlives(wanted));
    for (ty, lifetime) in said {
        let mut bound = alone(wanted, ty);
        (bound.substs.0).push(GenericArg::Region(Region::Param(lifetime)));
        let bound = put(&bound);
        long.extend((bound.substs.region(0)).map(|region| (bound.self_ty, region)));
    }
    env.extend(ctxt.predicates_of(id).iter().cloned());
    // With what traits say of their associated types.
    let mut env = crate::check::deep_env(ctxt, crate::check::complete_env(ctxt, env));
    let mut known = crate::check::bindings_under(ctxt, &env, known);
    known.extend(deep_bindings(ctxt, &env));

    let infcx = InferCtxt::new(tcx);
    let closures = FxHashMap::default();
    let own_env = crate::check::param_env(ctxt, method);
    let own_bindings = crate::check::body_bindings(ctxt, method);
    let own = Solver::new(ctxt, &infcx, &closures).with_bindings(&own_bindings);
    let by_impl = |ty: Ty| Named::put(ctxt, &own, &own_env, ty);
    let theirs = Solver::new(ctxt, &infcx, &closures).with_bindings(&known);
    // `T::Out: Tr` says it of `U` with `T: As<Out = U>`.
    let more: Vec<TraitRef> = (env.iter())
        .map(|bound| map(bound, |ty| Named::put(ctxt, &theirs, &env, ty)))
        .filter(|bound| !env.contains(bound))
        .collect();
    env.extend(more);

    let mut facts = Facts::default();
    for (index, lifetime) in of_impl {
        facts.params.insert((index, Region::Param(lifetime)));
    }
    for (ty, lifetime) in types_of_impl {
        facts.add(tcx, ty, Region::Param(lifetime));
    }
    for (ty, region) in long {
        facts.add(tcx, ty, region);
        facts.add(tcx, Named::put(ctxt, &theirs, &env, ty), region);
    }
    let mut given = types.clone();
    given.extend(types.iter().map(|&ty| Named::put(ctxt, &theirs, &env, ty)));
    given.push(reference.self_ty);
    given.extend(reference.substs.tys());
    facts.implied(ctxt, given.clone());
    facts.said(ctxt, &env);

    // Which lifetime of the trait's each of the method's own is, by the parameters.
    let mut regions = Regions::new(ctxt, reference, (wanted, method));
    regions.implied(given);
    for &(long, short) in &facts.regions {
        regions.know(long, short);
    }
    for (&want, &have) in types.iter().zip(&have_sig.inputs) {
        regions.param(want, by_impl(have));
    }
    // An impl for `V<'_>` names no lifetime that a clause could be compared with, and where the
    // parameters are not told apart, or a fact may be missing, no clause is either.
    let named = |ty: Ty| !leaves_out(tcx, ty);
    let compares = !facts.cut
        && regions.hold()
        && named(reference.self_ty)
        && (reference.substs.0.iter()).all(|arg| match *arg {
            GenericArg::Ty(ty) => named(ty),
            GenericArg::Region(region) => region != Region::Erased,
        });
    let mut bounds = Bounds {
        ctxt,
        erased: env.iter().map(|bound| erased(tcx, bound)).collect(),
        env,
        known: &known,
        solver: theirs,
        regions,
        compares,
        held: FxHashSet::default(),
        steps: 0,
    };

    let by_trait = Solver::new(ctxt, &infcx, &closures).with_bindings(&known);
    let env = bounds.env.clone();
    let by_trait = |ty: Ty| Named::put(ctxt, &by_trait, &env, ty);
    let is_static = |bound: &TraitRef| ctxt.lang_name(bound.trait_) == Some("Static");
    for written in have.iter().filter(|bound| !is_static(bound)) {
        let bound = map(written, by_impl);
        // `I::Item: Tr` is `u8: Tr` where the trait says `I: Iterator<Item = u8>`.
        let named = map(&bound, by_trait);
        if named != bound && !bounds.lacks(&named) && bounds.holds(&named, 0) {
            continue;
        }
        let shown = format!("`{}: {}`", bound.self_ty.display(tcx), bound.display(tcx));
        // The check of the clauses without their lifetimes leaves this one.
        if projects(tcx, written) && bounds.lacks(&bound) {
            let message =
                format!("`{name}` has the bound {shown}, which the trait's `{of_trait}` does not");
            return report(codes::E0756, message);
        }
        let blurred = blurs(ctxt, written) && bound != *written;
        if !blurred && !bounds.holds(&bound, 0) {
            let message = format!(
                "`{name}` has the bound {shown} with other lifetimes than the trait's `{of_trait}`"
            );
            return report(codes::E0805, message);
        }
    }
    for written in bindings {
        let value = alone(written.assoc, written.value);
        let blurred = blurs(ctxt, &written.bound) || blurs(ctxt, &value);
        let binding = Binding {
            bound: map(&written.bound, by_impl),
            assoc: written.assoc,
            value: by_impl(written.value),
        };
        let (code, rest) = match bounds.binds(&binding) {
            Binds::Yes => continue,
            Binds::OtherLifetimes if blurred => continue,
            Binds::OtherLifetimes => (codes::E0805, "with other lifetimes than the trait's"),
            Binds::No => (codes::E0756, "which it is not for the trait's"),
        };
        let message = format!(
            "`{name}` has the bound that `{}` of `{}: {}` is `{}`, {rest} `{of_trait}`",
            ctxt.pkg().def(binding.assoc).name,
            binding.bound.self_ty.display(tcx),
            binding.bound.display(tcx),
            binding.value.display(tcx),
        );
        return report(code, message);
    }
    if !compares {
        return;
    }
    // Last, as the others name lifetimes exactly: `T: 'a + 'b` alone leaves open which one
    // the impl's `'a` is. `Held<'b>: 'a` leaves less open than `T: 'a`.
    let mut outlive: Vec<(Ty, Region)> = (outlive.into_iter())
        .filter_map(|(index, lifetime)| Some((param(ctxt, method, index)?, lifetime)))
        .chain(types_outlive)
        .map(|(ty, lifetime)| (ty, Region::Param(lifetime)))
        .chain(
            (have.iter().filter(|bound| is_static(bound)))
                .map(|bound| (bound.self_ty, Region::Static)),
        )
        .collect();
    outlive.sort_by_key(|&(ty, _)| parts(tcx, ty).0.is_empty());
    for (ty, short) in outlive {
        let put = by_impl(ty);
        let named = by_trait(put);
        let regions = &mut bounds.regions;
        if outlives(tcx, &facts, regions, put, short)
            || named != put && outlives(tcx, &facts, regions, named, short)
        {
            continue;
        }
        let short = match short {
            Region::Param(index) => ctxt.lifetime_name(method, index),
            _ => Some(Symbol::intern("static")),
        };
        let message = format!(
            "`{name}` has the bound `{}: '{}`, which the trait's `{of_trait}` does not",
            ty.display(tcx),
            short.map_or_else(String::new, |name| name.to_string()),
        );
        return report(codes::E0756, message);
    }
}

/// What traits say of the associated types of an associated type:
/// `trait Bo { type O: Iterator<Item = u8> }` for `T::N: Bo`.
fn deep_bindings(ctxt: &GlobalCtxt<'_>, env: &[TraitRef]) -> Vec<Binding> {
    let tcx = ctxt.tcx();
    let mut found = Vec::new();
    for bound in env {
        if !matches!(tcx.kind_ref(bound.self_ty), TyKind::Projection { .. }) {
            continue;
        }
        let lifetimes = ctxt.generics_of(bound.trait_).lifetimes.len();
        let mut substs = crate::check::bound_substs(ctxt, bound);
        // A bound has all of its trait's lifetimes or none.
        if substs.region(0).is_none() {
            let left_out = vec![GenericArg::Region(Region::Erased); lifetimes];
            substs.0.splice(0..0, left_out);
        }
        for &item in ctxt.pkg().children(bound.trait_) {
            // Each use of a `type Item<'x>` has lifetimes of its own.
            if ctxt.generics_of(item).lifetimes.is_empty() {
                let said = ctxt.own_bindings(item).iter();
                found.extend(said.map(|binding| binding.subst(tcx, &substs)));
            }
        }
    }
    found
}

/// `ty` as a bound without arguments, to be put in the impl's terms as one.
fn alone(def: DefId, ty: Ty) -> TraitRef {
    TraitRef {
        trait_: def,
        self_ty: ty,
        substs: Substs::empty(),
    }
}

/// The type parameter `index` of `of` or of what is around it.
fn param(ctxt: &GlobalCtxt<'_>, of: DefId, index: u32) -> Option<Ty> {
    let owner = std::iter::successors(Some(of), |&id| ctxt.pkg().scope_parent(id))
        .find(|&id| ctxt.generics_of(id).offset <= index)?;
    let generics = ctxt.generics_of(owner);
    let own = generics.params.get((index - generics.offset) as usize)?;
    Some(ctxt.tcx().intern(TyKind::Param(index, own.name)))
}

/// Whether a lifetime of `ty` has no name, those aside that a `fn` type binds.
fn leaves_out(tcx: &TyCtxt, ty: Ty) -> bool {
    let mut any = false;
    Put(|| {
        any = true;
        Region::Erased
    })
    .fold_ty(tcx, ty);
    any
}

struct Bounds<'s, 'a, 'pkg> {
    ctxt: &'s GlobalCtxt<'pkg>,
    /// Knows what the trait's where-clauses say.
    solver: Solver<'s, 'pkg>,
    /// The trait's where-clauses, as the impl sees them, and the impl's own.
    env: Vec<TraitRef>,
    /// The same without lifetimes, for `select`.
    erased: Vec<TraitRef>,
    known: &'s [Binding],
    regions: Regions<'a, 'pkg>,
    /// Whether the lifetimes are known well enough to be compared.
    compares: bool,
    /// What an impl gives, as it was found.
    held: FxHashSet<TraitRef>,
    steps: u32,
}

/// Whether `ty` outlives `short` by what is known, or that cannot be told.
fn outlives(
    tcx: &TyCtxt,
    facts: &Facts,
    regions: &mut Regions<'_, '_>,
    ty: Ty,
    short: Region,
) -> bool {
    let mut by = |known: Vec<Region>| {
        (known.into_iter()).any(|long| regions.attempt(|regions| regions.outlives(long, short)))
    };
    let (own, params) = parts(tcx, ty);
    let params = params.into_iter().all(|(index, _)| {
        let known = facts.params.iter().filter(|known| known.0 == index);
        by(known.map(|known| known.1).collect())
    });
    if !params || !own.into_iter().all(|region| by(vec![region])) {
        return false;
    }
    // `type Out: 'a` of a trait is not kept anywhere, `type Out: 'static` is.
    if short != Region::Static {
        return true;
    }
    let mut inner = Vec::new();
    aliases(tcx, ty, &mut inner);
    inner.into_iter().all(|alias| {
        let plain = Erase.fold_ty(tcx, alias);
        let known = (facts.aliases.iter()).filter(|known| Erase.fold_ty(tcx, known.0) == plain);
        let known: Vec<(Ty, Region)> = known.copied().collect();
        let said = known.into_iter().any(|(one, long)| {
            regions.attempt(|regions| {
                regions.same(one, alias);
                regions.outlives(long, short);
            })
        });
        // Or all that it is made of does.
        said || match tcx.kind(alias) {
            TyKind::Projection { substs, .. } => substs.0.iter().all(|arg| match *arg {
                GenericArg::Ty(ty) => outlives(tcx, facts, regions, ty, short),
                GenericArg::Region(region) => {
                    regions.attempt(|regions| regions.outlives(region, short))
                }
            }),
            _ => true,
        }
    })
}

enum Binds {
    Yes,
    OtherLifetimes,
    No,
}

/// Whether an associated type is named in `bound`.
fn projects(tcx: &TyCtxt, bound: &TraitRef) -> bool {
    std::iter::once(bound.self_ty)
        .chain(bound.substs.tys())
        .any(|ty| tcx.flags(ty).intersects(TyFlags::PROJECTION))
}

impl Bounds<'_, '_, '_> {
    /// Whether nothing gives `bound`, whatever its lifetimes.
    fn lacks(&self, bound: &TraitRef) -> bool {
        let tcx = self.ctxt.tcx();
        !has_error(tcx, bound)
            && matches!(
                self.solver.select(&erased(tcx, bound), &self.erased),
                Err(SelectionError::NotImplemented)
            )
    }

    /// Whether `bound` holds with its lifetimes, or that cannot be told. That it does without
    /// them is the other check's to say.
    fn holds(&mut self, bound: &TraitRef, depth: u32) -> bool {
        let ctxt = self.ctxt;
        let tcx = ctxt.tcx();
        self.steps += 1;
        if !self.compares
            || depth > DEPTH
            || self.steps > STEPS
            || has_error(tcx, bound)
            || !named(ctxt, bound)
            || self.held.contains(bound)
        {
            return true;
        }
        let same = erased(tcx, bound);
        let written = std::iter::once(bound.self_ty).chain(bound.substs.tys());
        let plain =
            bound.substs.region(0).is_none() && !{ written }.any(|ty| names_lifetimes(tcx, ty));
        // One without lifetimes may be there by an impl that asks for one with them.
        if plain && self.erased.contains(&same) {
            return true;
        }
        for (one, plain) in self.env.iter().zip(&self.erased) {
            if *plain == same && (!named(ctxt, one) || self.regions.same_bound(one, bound)) {
                return true;
            }
        }
        match self.solver.select(&same, &self.erased) {
            Ok(ImplSource::Impl(id, _)) => {
                let holds = self.impl_holds(id, bound, depth);
                if holds {
                    self.held.insert(bound.clone());
                }
                holds
            }
            Ok(ImplSource::Param(index)) => {
                let one = &self.env[index as usize];
                // One of the same type was looked at above.
                self.erased[index as usize] != same
                    && (!named(ctxt, one) || self.regions.same_bound(one, bound))
            }
            Ok(ImplSource::FnPointer) => self.regions.called(bound.self_ty, bound),
            Ok(ImplSource::Object(_)) => {
                let TyKind::Dyn(refs, ..) = tcx.kind(bound.self_ty) else {
                    return true;
                };
                let of_object = |one: &TraitRef| TraitRef {
                    self_ty: bound.self_ty,
                    ..one.clone()
                };
                let refs = crate::check::elaborate(ctxt, refs.iter().map(of_object).collect());
                let mut refs = (refs.iter())
                    .filter(|one| erased(tcx, one) == same)
                    .peekable();
                refs.peek().is_none()
                    || refs.any(|one| !named(ctxt, one) || self.regions.same_bound(one, bound))
            }
            Ok(ImplSource::Builtin(_) | ImplSource::Closure(_) | ImplSource::Deferred) | Err(_) => {
                true
            }
        }
    }

    /// Whether the impl `id`, which gives `bound` without lifetimes, does so with them.
    fn impl_holds(&mut self, id: DefId, bound: &TraitRef, depth: u32) -> bool {
        let ctxt = self.ctxt;
        let tcx = ctxt.tcx();
        let Some(header) = ctxt.impl_trait_ref(id) else {
            return true;
        };
        let mut types = vec![None; ctxt.generics_of(id).params.len()];
        let headers = std::iter::once(header.self_ty).chain(header.substs.tys());
        let given = std::iter::once(bound.self_ty).chain(bound.substs.tys());
        for (pattern, actual) in headers.zip(given) {
            crate::probe::match_ty(ctxt, pattern, actual, &mut types);
        }
        // One that only a clause of the impl says is not looked for.
        let Some(types) = types.into_iter().collect::<Option<Vec<Ty>>>() else {
            return true;
        };
        let lifetimes = ctxt.generics_of(id).lifetimes.len();
        let args: Vec<GenericArg> = (0..lifetimes)
            .map(|_| GenericArg::Region(self.regions.choose()))
            .chain(types.into_iter().map(GenericArg::Ty))
            .collect();
        let args = Substs::new(args);
        let header = self.solver.substitute(header, &args);
        // Each `'_` of the header is one more to choose.
        let header = Put(|| self.regions.choose()).fold_trait_ref(tcx, header);
        let region = |index: u32| args.region(index as usize).unwrap_or(Region::Erased);
        let fits = self.regions.attempt(|regions| {
            regions.same(header.self_ty, bound.self_ty);
            regions.arguments(&header, bound);
            for (long, short) in ctxt.declared_outlives(id) {
                regions.outlives(region(long), region(short));
            }
            for long in ctxt.declared_static(id) {
                regions.outlives(region(long), Region::Static);
            }
        });
        fits && ctxt.predicates_of(id).iter().all(|needed| {
            blurs(ctxt, needed) || {
                let needed = self.solver.substitute(needed, &args);
                self.holds(&needed, depth + 1)
            }
        }) && ctxt.own_bindings(id).iter().all(|needed| {
            let value = alone(needed.assoc, needed.value);
            if blurs(ctxt, &needed.bound) || blurs(ctxt, &value) {
                return true;
            }
            let needed = needed.subst(tcx, &args);
            !matches!(self.binds(&needed), Binds::OtherLifetimes)
        })
    }

    /// Whether the associated type is what `binding` says.
    fn binds(&mut self, binding: &Binding) -> Binds {
        let tcx = self.ctxt.tcx();
        let bound = &binding.bound;
        if has_error(tcx, bound) || binding.value.has_error(tcx) {
            return Binds::Yes;
        }
        // `I: ExactSizeIterator<Item = u8>` says it of `I: Iterator`.
        let declaring = |bound: &TraitRef| {
            let trait_ = self.ctxt.pkg().def(binding.assoc).parent;
            let mut all = crate::check::elaborate(self.ctxt, vec![bound.clone()]).into_iter();
            all.find(|one| Some(one.trait_) == trait_)
                .unwrap_or_else(|| bound.clone())
        };
        let bound = &declaring(bound);
        let same = erased(tcx, bound);
        let mut values: Vec<(TraitRef, Ty)> = (self.known.iter())
            .filter(|one| one.assoc == binding.assoc)
            .map(|one| (declaring(&one.bound), one.value))
            .filter(|one| erased(tcx, &one.0) == same)
            .collect();
        if values.is_empty() {
            let name = tcx.def_name(binding.assoc);
            let found = self.solver.assoc_type_in(bound, name, &[], &self.env);
            // What nobody says is only itself.
            let itself = || {
                let mut args = vec![GenericArg::Ty(bound.self_ty)];
                args.extend(bound.substs.0.iter().copied());
                self.ctxt.projection(bound.trait_, args, name)
            };
            values.push((bound.clone(), found.unwrap_or_else(itself)));
        }
        // Two names may be of one type.
        let plain = |ty: Ty| {
            let plain = Erase.fold_ty(tcx, ty);
            Erase.fold_ty(tcx, self.solver.normalize(plain, &self.erased))
        };
        let value = plain(binding.value);
        let mut found = Binds::No;
        for (of, ty) in values {
            let other = plain(ty);
            if other.has_error(tcx) || value.has_error(tcx) {
                return Binds::Yes;
            }
            if other != value {
                continue;
            }
            let known = self.compares
                && named(self.ctxt, bound)
                && named(self.ctxt, &of)
                && !leaves_out(tcx, ty)
                && !leaves_out(tcx, binding.value);
            let holds = !known
                || self.regions.attempt(|regions| {
                    regions.same(of.self_ty, bound.self_ty);
                    regions.arguments(&of, bound);
                    regions.same(ty, binding.value);
                });
            if holds {
                return Binds::Yes;
            }
            found = Binds::OtherLifetimes;
        }
        found
    }
}

/// Whether each lifetime of `bound` has a name; those left out of an `Fn` bound are its own.
fn named(ctxt: &GlobalCtxt<'_>, bound: &TraitRef) -> bool {
    let tcx = ctxt.tcx();
    !leaves_out(tcx, bound.self_ty)
        && (calls(ctxt, bound)
            || (bound.substs.0.iter()).all(|arg| match *arg {
                GenericArg::Ty(ty) => !leaves_out(tcx, ty),
                GenericArg::Region(region) => region != Region::Erased,
            }))
}

/// Whether an associated type is named inside an `Fn` bound, a `fn` type or a `dyn`. A lifetime
/// that is lost when it is put in would be read as one that they bind.
fn blurs(ctxt: &GlobalCtxt<'_>, bound: &TraitRef) -> bool {
    let tcx = ctxt.tcx();
    let has = |ty: Ty| tcx.flags(ty).intersects(TyFlags::PROJECTION);
    if calls(ctxt, bound) && bound.substs.tys().any(has) {
        return true;
    }
    let mut stack: Vec<Ty> = std::iter::once(bound.self_ty)
        .chain(bound.substs.tys())
        .collect();
    while let Some(ty) = stack.pop() {
        if !has(ty) {
            continue;
        }
        if matches!(tcx.kind_ref(ty), TyKind::FnPtr(..) | TyKind::Dyn(..)) {
            return true;
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

fn map(bound: &TraitRef, put: impl Fn(Ty) -> Ty) -> TraitRef {
    TraitRef {
        trait_: bound.trait_,
        self_ty: put(bound.self_ty),
        substs: Substs::new(
            (bound.substs.0.iter())
                .map(|&arg| match arg {
                    GenericArg::Ty(ty) => GenericArg::Ty(put(ty)),
                    region @ GenericArg::Region(_) => region,
                })
                .collect(),
        ),
    }
}

/// `bound` without lifetimes.
fn erased(tcx: &TyCtxt, bound: &TraitRef) -> TraitRef {
    let tys = (bound.substs.tys()).map(|ty| GenericArg::Ty(Erase.fold_ty(tcx, ty)));
    TraitRef {
        trait_: bound.trait_,
        self_ty: Erase.fold_ty(tcx, bound.self_ty),
        substs: Substs::new(tys.collect()),
    }
}

fn has_error(tcx: &TyCtxt, bound: &TraitRef) -> bool {
    bound.self_ty.has_error(tcx) || bound.substs.tys().any(|ty| ty.has_error(tcx))
}
