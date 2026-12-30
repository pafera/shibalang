//! The where-clauses of an impl's method against the trait's, with their lifetimes: a
//! caller through the trait has shown only what the trait's say.

use shiba_ast::Symbol;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::DefId;
use shiba_types::{Folder, GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

use rustc_hash::{FxHashMap, FxHashSet};

use super::{Erase, Named, ToImpl};
use crate::binding::Binding;
use crate::global::GlobalCtxt;
use crate::impl_outlives::{aliases, parts, Facts};
use crate::infer::InferCtxt;
use crate::method_regions::{calls, Mark, Regions};
use crate::solve::{ImplSource, SelectionError, Solver};
use crate::variances::regions_of;

/// Impls that ask for impls, as deep as `select` goes, and all that are looked at.
const DEPTH: u32 = 128;
const STEPS: u32 = 20_000;

/// `E0805` for a where-clause of `method` that the trait's `wanted` has with other
/// lifetimes, `T: Conv<&'static str>` for `T: Conv<&'a str>`, and `E0756` for one that
/// says more of an associated type, or that a type outlives a lifetime. `types` are those of
/// the trait's signature.
pub(super) fn check<'pkg>(
    ctxt: &GlobalCtxt<'pkg>,
    (id, wanted, method): (DefId, DefId, DefId),
    types: &[Ty],
    folder: &ToImpl<'_, '_>,
    mark: &mut Mark,
    regions: &mut Regions<'_, 'pkg>,
    sink: &mut ErrorSink,
) {
    let tcx = ctxt.tcx();
    let have = ctxt.predicates_of(method);
    let bindings = ctxt.own_bindings(method);
    // The impl's own bounds hold for every method of it.
    let of_impl = ctxt.declared_param_outlives(id);
    let mut outlive = ctxt.declared_param_outlives(method);
    outlive.retain(|bound| !of_impl.contains(bound));
    // `Vec<T>: 'a`, `T::Out: 'a` and `Self: 'a`.
    let types_of_impl = ctxt.declared_proj_outlives(id);
    let mut types_outlive = ctxt.declared_proj_outlives(method);
    types_outlive.retain(|bound| !types_of_impl.contains(bound));
    let is_static = |bound: &TraitRef| ctxt.lang_name(bound.trait_) == Some("Static");
    let asks = !(outlive.is_empty() && types_outlive.is_empty()) || have.iter().any(is_static);
    if bindings.is_empty() && have.is_empty() && !asks {
        return;
    }
    let mut folder = ToImpl {
        impl_bindings: folder.impl_bindings.clone(),
        want_own: folder.want_own.clone(),
        own: folder.own.clone(),
        ..*folder
    };
    let mut to_impl = |bound: &TraitRef| {
        let marked = mark.of_bound(calls(ctxt, bound), |mark| {
            map(bound, &mut |arg| match arg {
                GenericArg::Ty(ty) => GenericArg::Ty(mark.fold_ty(tcx, ty)),
                GenericArg::Region(region) => GenericArg::Region(mark.fold_region(tcx, region)),
            })
        });
        map(&marked, &mut |arg| match arg {
            GenericArg::Ty(ty) => GenericArg::Ty(folder.fold_ty(tcx, ty)),
            region @ GenericArg::Region(_) => region,
        })
    };
    let mut env: Vec<TraitRef> = ctxt
        .predicates_of(wanted)
        .iter()
        .map(&mut to_impl)
        .collect();
    let mut known = ctxt.bindings_of(id);
    for binding in ctxt.own_bindings(wanted) {
        let bound = to_impl(&binding.bound);
        // A bound without arguments, to give the value the same way.
        let value = to_impl(&TraitRef {
            trait_: binding.bound.trait_,
            self_ty: binding.value,
            substs: Substs::empty(),
        });
        known.push(Binding {
            bound,
            assoc: binding.assoc,
            value: value.self_ty,
        });
    }
    // What the trait says outlives what, and the types of its signature.
    let param = |of: DefId, index: u32| {
        let owner = std::iter::successors(Some(of), |&id| ctxt.pkg().scope_parent(id))
            .find(|&id| ctxt.generics_of(id).offset <= index)?;
        let generics = ctxt.generics_of(owner);
        let own = generics.params.get((index - generics.offset) as usize)?;
        Some(tcx.intern(TyKind::Param(index, own.name)))
    };
    let (mut long, mut given) = (Vec::new(), Vec::new());
    if asks {
        let of_trait = (ctxt.declared_param_outlives(wanted).into_iter())
            .filter_map(|(ty, lifetime)| Some((param(wanted, ty)?, lifetime)))
            .chain(ctxt.declared_proj_outlives(wanted));
        for (ty, lifetime) in of_trait {
            let bound = to_impl(&TraitRef {
                trait_: wanted,
                self_ty: ty,
                substs: Substs::new(vec![GenericArg::Region(Region::Param(lifetime))]),
            });
            if let Some(region) = bound.substs.region(0) {
                long.push((bound.self_ty, region));
            }
        }
        for &ty in types {
            let bound = to_impl(&TraitRef {
                trait_: wanted,
                self_ty: ty,
                substs: Substs::empty(),
            });
            given.push(bound.self_ty);
        }
    }
    env.extend(ctxt.predicates_of(id).iter().cloned());
    // With what traits say of their associated types.
    let mut env = crate::check::deep_env(ctxt, crate::check::complete_env(ctxt, env));
    let known = crate::check::bindings_of_env(ctxt, &env, known, true);
    let infcx = InferCtxt::new(tcx);
    let closures = FxHashMap::default();
    super::solved();
    let own_env = crate::check::param_env(ctxt, method);
    let own_bindings = crate::check::body_bindings(ctxt, method);
    let own = Solver::new(ctxt, &infcx, &closures).with_bindings(&own_bindings);
    let mut put = |arg| match arg {
        GenericArg::Ty(ty) => GenericArg::Ty(Named::put(ctxt, &own, &own_env, ty)),
        region @ GenericArg::Region(_) => region,
    };
    let name = ctxt.pkg().def(method).name;
    let of_trait = ctxt.pkg().def(wanted).name;
    let span = ctxt.pkg().def(method).span;
    let theirs = Solver::new(ctxt, &infcx, &closures).with_bindings(&known);
    // `T::Out: Tr` says it of `U` with `T: As<Out = U>`.
    let named: Vec<TraitRef> = (env.iter())
        .map(|bound| {
            map(bound, &mut |arg| match arg {
                GenericArg::Ty(ty) => GenericArg::Ty(Named::put(ctxt, &theirs, &env, ty)),
                region @ GenericArg::Region(_) => region,
            })
        })
        .filter(|bound| !env.contains(bound))
        .collect();
    env.extend(named);
    let mut facts = Facts::default();
    if asks {
        for (ty, lifetime) in of_impl {
            facts.params.insert((ty, Region::Param(lifetime)));
        }
        for (ty, lifetime) in types_of_impl {
            facts.add(tcx, ty, Region::Param(lifetime));
        }
        // With `T: As<Out = U>`, `T::Out: 'a` says it of `U`.
        for (ty, region) in long {
            facts.add(tcx, ty, region);
            facts.add(tcx, Named::put(ctxt, &theirs, &env, ty), region);
        }
        let named: Vec<Ty> = (given.iter())
            .map(|&ty| Named::put(ctxt, &theirs, &env, ty))
            .collect();
        given.extend(named);
        facts.implied(ctxt, given);
        facts.said(ctxt, env.clone());
    }
    let mut bounds = Bounds {
        ctxt,
        solver: theirs,
        erased: env.iter().map(|bound| erased(tcx, bound)).collect(),
        env: env.clone(),
        known: &known,
        regions,
        held: FxHashSet::default(),
        steps: 0,
    };
    // `I::Item: Tr` is `u8: Tr` where the trait says `I: Iterator<Item = u8>`.
    let by_trait = Solver::new(ctxt, &infcx, &closures).with_bindings(&known);
    let by_trait = |ty: Ty| Named::put(ctxt, &by_trait, &env, ty);
    for written in have.iter().filter(|bound| !is_static(bound)) {
        let bound = map(written, &mut put);
        let named = map(&bound, &mut |arg| match arg {
            GenericArg::Ty(ty) => GenericArg::Ty(by_trait(ty)),
            region @ GenericArg::Region(_) => region,
        });
        if named != bound && !bounds.lacks(&named) && bounds.holds(&named, 0) {
            continue;
        }
        // `check_where` leaves this one.
        if projects(tcx, written) && bounds.lacks(&bound) {
            let message = format!(
                "`{name}` has the bound `{}: {}`, which the trait's `{of_trait}` does not",
                bound.self_ty.display(tcx),
                bound.display(tcx),
            );
            sink.emit(Diagnostic::error(codes::E0756, span, message));
            return;
        }
        if !bounds.holds(&bound, 0) {
            let message = format!(
                "`{name}` has the bound `{}: {}` with other lifetimes than the trait's `{of_trait}`",
                bound.self_ty.display(tcx),
                bound.display(tcx),
            );
            sink.emit(Diagnostic::error(codes::E0805, span, message));
            return;
        }
    }
    for binding in bindings {
        let binding = Binding {
            bound: map(&binding.bound, &mut put),
            assoc: binding.assoc,
            value: Named::put(ctxt, &own, &own_env, binding.value),
        };
        let (code, rest) = match bounds.binds(&binding) {
            Binds::Yes => continue,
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
        sink.emit(Diagnostic::error(code, span, message));
        return;
    }
    // Last, as the others name lifetimes exactly: `T: 'a + 'b` alone leaves open which one
    // the impl's `'a` is. `Held<'b>: 'a` leaves less open than `T: 'a`.
    for &(long, short) in &facts.regions {
        bounds.regions.know(long, short);
    }
    let mut outlive: Vec<(Ty, Region)> = (outlive.into_iter())
        .filter_map(|(ty, lifetime)| Some((param(method, ty)?, lifetime)))
        .chain(types_outlive)
        .map(|(ty, lifetime)| (ty, Region::Param(lifetime)))
        .chain(
            (have.iter().filter(|bound| is_static(bound)))
                .map(|bound| (bound.self_ty, Region::Static)),
        )
        .collect();
    outlive.sort_by_key(|&(ty, _)| parts(tcx, ty).0.is_empty());
    for (ty, lifetime) in outlive {
        let put = Named::put(ctxt, &own, &own_env, ty);
        let named = by_trait(put);
        let regions = &mut *bounds.regions;
        if !outlives(tcx, &facts, regions, put, lifetime)
            && (named == put || !outlives(tcx, &facts, regions, named, lifetime))
        {
            let lifetime = match lifetime {
                Region::Param(index) => ctxt.lifetime_name(method, index),
                _ => Some(Symbol::intern("static")),
            };
            let message = format!(
                "`{name}` has the bound `{}: '{}`, which the trait's `{of_trait}` does not",
                ty.display(tcx),
                lifetime.map_or_else(String::new, |name| name.to_string()),
            );
            sink.emit(Diagnostic::error(codes::E0756, span, message));
            return;
        }
    }
}

struct Bounds<'s, 'r, 'a, 'pkg> {
    ctxt: &'s GlobalCtxt<'pkg>,
    /// Knows what the trait's where-clauses say.
    solver: Solver<'s, 'pkg>,
    /// The trait's where-clauses, as the impl sees them, and the impl's own.
    env: Vec<TraitRef>,
    /// The same without lifetimes, for `select`.
    erased: Vec<TraitRef>,
    known: &'s [Binding],
    regions: &'r mut Regions<'a, 'pkg>,
    /// What an impl gives, as it was found.
    held: FxHashSet<TraitRef>,
    steps: u32,
}

/// Whether `ty` outlives `short` by what is known.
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
            _ => false,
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

impl Bounds<'_, '_, '_, '_> {
    /// Whether nothing gives `bound`, whatever its lifetimes.
    fn lacks(&self, bound: &TraitRef) -> bool {
        let tcx = self.ctxt.tcx();
        !has_error(tcx, bound)
            && matches!(
                self.solver.select(&erased(tcx, bound), &self.erased),
                Err(SelectionError::NotImplemented)
            )
    }

    /// Whether `bound` holds with its lifetimes. That it does without them is
    /// `check_where`'s to say.
    fn holds(&mut self, bound: &TraitRef, depth: u32) -> bool {
        let ctxt = self.ctxt;
        let tcx = ctxt.tcx();
        if has_error(tcx, bound) {
            return true;
        }
        self.steps += 1;
        if depth > DEPTH || self.steps > STEPS {
            return false;
        }
        if self.held.contains(bound) {
            return true;
        }
        let same = erased(tcx, bound);
        // One without lifetimes may be there by an impl that asks for one with them.
        if !names_lifetimes(tcx, bound) && self.erased.contains(&same) {
            return true;
        }
        for (one, plain) in self.env.iter().zip(&self.erased) {
            if *plain == same && self.regions.same_bound(one, bound) {
                return true;
            }
        }
        if ctxt.lang_name(bound.trait_) == Some("Static") {
            let mut held = Vec::new();
            regions_of(tcx, bound.self_ty, &mut held);
            return self.regions.attempt(|regions| {
                for region in held {
                    regions.outlives(region, Region::Static);
                }
            });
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
                self.erased[index as usize] != same && self.regions.same_bound(one, bound)
            }
            Ok(ImplSource::FnPointer) => self.regions.called(bound.self_ty, bound),
            Ok(ImplSource::Object(_)) => {
                let TyKind::Dyn(refs, ..) = tcx.kind(bound.self_ty) else {
                    return false;
                };
                let of_object = |one: &TraitRef| TraitRef {
                    self_ty: bound.self_ty,
                    ..one.clone()
                };
                let refs = crate::check::elaborate(ctxt, refs.iter().map(of_object).collect());
                (refs.iter())
                    .filter(|one| erased(tcx, one) == same)
                    .any(|one| self.regions.same_bound(one, bound))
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
        let lifetimes = ctxt.generics_of(id).lifetimes.len();
        let chosen: Vec<_> = (0..lifetimes)
            .map(|_| Some(self.regions.choose()))
            .collect();
        let args = self.solver.impl_args(id, bound, &chosen, &self.env);
        let (Some(header), Some(args)) = (ctxt.impl_trait_ref(id), args) else {
            return true;
        };
        let mut choose = Choose(self.regions);
        let header = map(
            &self.solver.substitute(header, &args),
            &mut |arg| match arg {
                GenericArg::Ty(ty) => GenericArg::Ty(choose.fold_ty(tcx, ty)),
                GenericArg::Region(region) => GenericArg::Region(choose.fold_region(tcx, region)),
            },
        );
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
            let needed = self.solver.substitute(needed, &args);
            self.holds(&needed, depth + 1)
        }) && ctxt.own_bindings(id).iter().all(|needed| {
            let needed = needed.subst(tcx, &args);
            matches!(self.binds(&needed), Binds::Yes)
        })
    }

    /// Whether the associated type is what `binding` says.
    fn binds(&mut self, binding: &Binding) -> Binds {
        let tcx = self.ctxt.tcx();
        let bound = &binding.bound;
        if has_error(tcx, bound) || binding.value.has_error(tcx) {
            return Binds::Yes;
        }
        let same = erased(tcx, bound);
        let mut values: Vec<(TraitRef, Ty)> = (self.known.iter())
            .filter(|one| one.assoc == binding.assoc && erased(tcx, &one.bound) == same)
            .map(|one| (one.bound.clone(), one.value))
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
        let named = |ty: Ty| {
            let plain = Erase.fold_ty(tcx, ty);
            Erase.fold_ty(tcx, self.solver.normalize(plain, &self.erased))
        };
        let value = named(binding.value);
        let mut found = Binds::No;
        for (of, ty) in values {
            let plain = named(ty);
            if plain.has_error(tcx) || value.has_error(tcx) {
                return Binds::Yes;
            }
            if plain != value {
                continue;
            }
            found = Binds::OtherLifetimes;
            let holds = self.regions.attempt(|regions| {
                regions.same(of.self_ty, bound.self_ty);
                regions.arguments(&of, bound);
                regions.same(ty, binding.value);
            });
            if holds {
                return Binds::Yes;
            }
        }
        found
    }
}

/// Puts a lifetime chosen to fit in place of each `'_` of an impl's header.
struct Choose<'r, 'a, 'pkg>(&'r mut Regions<'a, 'pkg>);

impl Folder for Choose<'_, '_, '_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        match tcx.kind_ref(ty) {
            // Its elided lifetimes are its own.
            TyKind::FnPtr(..) | TyKind::Dyn(..) => ty,
            _ => shiba_types::fold_ty(self, tcx, ty),
        }
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        match region {
            Region::Erased => self.0.choose(),
            _ => region,
        }
    }
}

fn map(bound: &TraitRef, put: &mut impl FnMut(GenericArg) -> GenericArg) -> TraitRef {
    let GenericArg::Ty(self_ty) = put(GenericArg::Ty(bound.self_ty)) else {
        unreachable!("a type stays one")
    };
    TraitRef {
        trait_: bound.trait_,
        self_ty,
        substs: Substs::new(bound.substs.0.iter().map(|&arg| put(arg)).collect()),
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

fn names_lifetimes(tcx: &TyCtxt, bound: &TraitRef) -> bool {
    let flags = TyFlags::REGION | TyFlags::RE_PARAM | TyFlags::ERASED;
    bound.substs.region(0).is_some()
        || (std::iter::once(bound.self_ty).chain(bound.substs.tys()))
            .any(|ty| tcx.flags(ty).intersects(flags))
}

fn has_error(tcx: &TyCtxt, bound: &TraitRef) -> bool {
    bound.self_ty.has_error(tcx) || bound.substs.tys().any(|ty| ty.has_error(tcx))
}
