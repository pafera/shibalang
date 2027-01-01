//! The where-clauses of an impl's method against the trait's: a caller through the trait has
//! shown only what the trait's say. It runs after all other checks of the method. A clause whose
//! lifetimes cannot be compared is refused.

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::Symbol;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{DefId, DefKind};
use shiba_types::{Folder, GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

use super::Erase;
use crate::binding::Binding;
use crate::global::GlobalCtxt;
use crate::infer::InferCtxt;
use crate::solve::{BuiltinImpl, ImplSource, SelectionError, Solver};

pub(super) mod consts;
mod facts;
mod put;
pub(super) mod signature;
mod variances;

use facts::{aliases, parts, Facts, FEW, MANY};
use put::{Named, ToImpl};
use signature::{names_lifetimes, Own, Relation};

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
    let (Some(want_sig), Some(have_sig)) = (ctxt.fn_sig(wanted), ctxt.fn_sig(method)) else {
        return;
    };
    if bindings.is_empty() && have.is_empty() && outlive.is_empty() && types_outlive.is_empty() {
        // The impl's own `-> Option<&'static T>` relies on `T: 'static` as a clause does.
        let named = |ty: &&Ty| {
            tcx.flags(**ty)
                .intersects(TyFlags::RE_PARAM | TyFlags::REGION)
        };
        let types = have_sig.inputs.iter().chain([&have_sig.output]);
        let types: Vec<Ty> = types.filter(named).copied().collect();
        let mut relied = Facts::default();
        relied.implied(ctxt, types, FEW);
        let none = relied.params.is_empty() && relied.aliases.is_empty();
        if none && relied.regions.is_empty() && !relied.cut {
            return;
        }
    }
    super::solved();
    let (name, span) = (ctxt.pkg().def(method).name, ctxt.pkg().def(method).span);
    let of_trait = ctxt.pkg().def(wanted).name;
    let mut report = |code, message: String| {
        sink.emit(Diagnostic::error(code, span, message));
    };

    // The trait's types as the impl sees them. One that is lent shows nothing.
    let lent = signature::lent_types(ctxt, want_sig);
    let mut related =
        signature::relate(ctxt, (id, wanted, method), reference, (want_sig, have_sig));
    let given: Vec<Ty> = (related.pairs.iter().enumerate())
        .filter(|(index, _)| !lent.contains(index))
        .map(|(_, pair)| pair.0)
        .chain([reference.self_ty])
        .chain(reference.substs.tys())
        .collect();
    // What the impl's own types say, which its body takes as given.
    let mut relied = Facts::default();
    let pairs: Vec<(Ty, Ty)> = (related.pairs.iter().enumerate())
        .filter(|(index, pair)| !lent.contains(index) && pair.0 != pair.1)
        .map(|(_, pair)| (pair.0, pair.1))
        .collect();
    let written = || pairs.iter().map(|pair| pair.1).collect();
    relied.implied(ctxt, written(), FEW);
    let compares = related.holds(given.clone(), reference);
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
    let signature::Related {
        mut relation,
        theirs: Own(at_trait),
        ours,
        ..
    } = related;
    let of_trait_method = Own(at_trait);
    let mut put = |bound: &TraitRef| {
        let named = relation.bound(&of_trait_method, bound);
        to_impl.fold_trait_ref(tcx, named)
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
    // What a clause says of an associated type has the method's own lifetimes, as the clause has.
    let by_impl = |ty: Ty| Named::put(ctxt, &own, &own_env, ty);
    let of_method = |relation: &mut Relation<'_, '_>, bound: &TraitRef| {
        relation.bound(&ours, &map(bound, by_impl))
    };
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
    // The same with what the trait's clauses say of an associated type.
    let named: Vec<Ty> = (given.iter())
        .map(|&ty| Named::put(ctxt, &theirs, &env, ty))
        .collect();
    let given: Vec<Ty> = given.into_iter().chain(named).collect();
    facts.implied(ctxt, given.clone(), FEW);
    facts.said(ctxt, &env);
    for &(long, short) in &facts.regions {
        relation.shown(long, short);
    }
    let mut bounds = Bounds {
        ctxt,
        erased: env.iter().map(|bound| erased(tcx, bound)).collect(),
        env,
        known: &known,
        solver: theirs,
        relation,
        facts,
        compares,
        held: FxHashSet::default(),
        steps: 0,
    };

    let by_trait = Solver::new(ctxt, &infcx, &closures).with_bindings(&known);
    let env = bounds.env.clone();
    let by_trait = |ty: Ty| Named::put(ctxt, &by_trait, &env, ty);
    let is_static = |bound: &TraitRef| ctxt.lang_name(bound.trait_) == Some("Static");
    for written in have.iter().filter(|bound| !is_static(bound)) {
        let bound = of_method(&mut bounds.relation, written);
        // `I::Item: Tr` is `u8: Tr` where the trait says `I: Iterator<Item = u8>`.
        let named = map(&bound, by_trait);
        let other = named != bound && !bounds.lacks(&named);
        if other && bounds.holds(&named, 0) {
            continue;
        }
        let shown = format!("`{}: {}`", bound.self_ty.display(tcx), bound.display(tcx));
        // The check of the clauses without their lifetimes leaves this one.
        if projects(tcx, written) && bounds.lacks(&bound) {
            let message =
                format!("`{name}` has the bound {shown}, which the trait's `{of_trait}` does not");
            return report(codes::E0756, message);
        }
        // `I::Item: Send` shows no lifetime, but what it is may have one that the impl asks for.
        let holds = if other {
            bounds.said(&bound)
        } else {
            bounds.holds(&bound, 0)
        };
        if !holds {
            let message = format!(
                "`{name}` has the bound {shown} with other lifetimes than the trait's `{of_trait}`"
            );
            return report(codes::E0805, message);
        }
    }
    for written in bindings {
        let value = alone(written.assoc, written.value);
        let binding = Binding {
            bound: of_method(&mut bounds.relation, &written.bound),
            assoc: written.assoc,
            value: of_method(&mut bounds.relation, &value).self_ty,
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
        return report(code, message);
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
    if relied.cut {
        relied = Facts::default();
        let same = |relation: &mut Relation<'_, '_>| {
            (pairs.iter()).all(|&(one, other)| {
                relation.attempt(|relation| {
                    relation.same(one, other);
                })
            })
        };
        // Types that are the trait's rely on nothing else.
        if !same(&mut bounds.relation) {
            relied.implied(ctxt, written(), MANY);
            bounds.facts.implied(ctxt, given, MANY);
            for &(long, short) in &bounds.facts.regions {
                bounds.relation.shown(long, short);
            }
        }
    }
    let mut relies: Vec<(Ty, Region)> = (relied.params.into_iter())
        .filter_map(|(index, short)| Some((param(ctxt, method, index)?, short)))
        .chain(relied.aliases)
        .collect();
    for (ty, short) in outlive {
        let mut asked = alone(method, ty);
        asked.substs.0.push(GenericArg::Region(short));
        let asked = of_method(&mut bounds.relation, &asked);
        let put = asked.self_ty;
        let at = asked.substs.region(0).unwrap_or(Region::UNNAMED);
        let named = by_trait(put);
        if bounds.outlives(put, at) || named != put && bounds.outlives(named, at) {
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
    // In one order, as each choice narrows the next.
    relies.sort_by_key(|asked| format!("{asked:?}"));
    let holds = |bounds: &mut Bounds<'_, '_, '_>, ty: Ty, short: Region| {
        let named = by_trait(ty);
        bounds.outlives(ty, short) || named != ty && bounds.outlives(named, short)
    };
    let between = bounds.relation.attempt(|relation| {
        (relied.regions.iter()).for_each(|&(long, short)| relation.outlives(long, short));
    });
    if relied.cut
        || !between
        || !(relies.into_iter()).all(|(ty, short)| holds(&mut bounds, ty, short))
    {
        let message = format!(
            "the types of `{name}` rely on a lifetime bound that those of the trait's `{of_trait}` \
             do not show"
        );
        report(codes::E0805, message);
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

struct Bounds<'s, 'a, 'pkg> {
    ctxt: &'s GlobalCtxt<'pkg>,
    /// Knows what the trait's where-clauses say.
    solver: Solver<'s, 'pkg>,
    /// The trait's where-clauses, as the impl sees them, and the impl's own.
    env: Vec<TraitRef>,
    /// The same without lifetimes, for `select`.
    erased: Vec<TraitRef>,
    known: &'s [Binding],
    relation: Relation<'a, 'pkg>,
    facts: Facts,
    /// Whether the signatures fit, without which no clause does.
    compares: bool,
    /// What an impl gives, as it was found.
    held: FxHashSet<TraitRef>,
    steps: u32,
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
    /// Whether `ty` is known to outlive `short`.
    fn outlives(&mut self, ty: Ty, short: Region) -> bool {
        let tcx = self.ctxt.tcx();
        let relation = &mut self.relation;
        let mut by = |known: Vec<Region>| {
            (known.into_iter())
                .any(|long| relation.attempt(|relation| relation.outlives(long, short)))
        };
        let (own, params) = parts(tcx, ty);
        let params = params.into_iter().all(|(index, _)| {
            let known = self.facts.params.iter().filter(|known| known.0 == index);
            by(known.map(|known| known.1).collect())
        });
        if !self.compares || !params || !own.into_iter().all(|region| by(vec![region])) {
            return false;
        }
        let mut inner = Vec::new();
        aliases(tcx, ty, &mut inner);
        inner.into_iter().all(|alias| {
            let plain = Erase.fold_ty(tcx, alias);
            let known: Vec<(Ty, Region)> = (self.facts.aliases.iter().copied())
                .filter(|known| Erase.fold_ty(tcx, known.0) == plain)
                .collect();
            let said = known.into_iter().any(|(one, long)| {
                self.relation.attempt(|relation| {
                    relation.same(one, alias);
                    relation.outlives(long, short);
                })
            });
            // Or all that it is made of does.
            said || match tcx.kind(alias) {
                TyKind::Projection { substs, .. } | TyKind::Opaque(_, _, substs) => {
                    substs.0.iter().all(|arg| match *arg {
                        GenericArg::Ty(ty) => self.outlives(ty, short),
                        GenericArg::Region(region) => {
                            (self.relation).attempt(|relation| relation.outlives(region, short))
                        }
                    })
                }
                _ => false,
            }
        })
    }

    /// Whether nothing gives `bound`, whatever its lifetimes.
    fn lacks(&self, bound: &TraitRef) -> bool {
        let tcx = self.ctxt.tcx();
        !has_error(tcx, bound)
            && matches!(
                self.solver.select(&erased(tcx, bound), &self.erased),
                Err(SelectionError::NotImplemented)
            )
    }

    /// Whether a clause says `bound`, with its lifetimes.
    fn said(&mut self, bound: &TraitRef) -> bool {
        let same = erased(self.ctxt.tcx(), bound);
        (self.env.iter().zip(&self.erased))
            .any(|(one, plain)| *plain == same && self.relation.same_bound(one, bound))
    }

    /// Whether `bound` is shown to hold with its lifetimes. That it does without them is the
    /// other check's to say.
    fn holds(&mut self, bound: &TraitRef, depth: u32) -> bool {
        let ctxt = self.ctxt;
        let tcx = ctxt.tcx();
        if has_error(tcx, bound) || self.held.contains(bound) {
            return true;
        }
        self.steps += 1;
        if !self.compares || depth > DEPTH || self.steps > STEPS {
            return false;
        }
        if ctxt.lang_name(bound.trait_) == Some("Static") {
            return self.outlives(bound.self_ty, Region::Static);
        }
        let same = erased(tcx, bound);
        let written = std::iter::once(bound.self_ty).chain(bound.substs.tys());
        let plain =
            bound.substs.region(0).is_none() && !{ written }.any(|ty| names_lifetimes(tcx, ty));
        // One without lifetimes may be there by an impl that asks for one with them.
        if plain && self.erased.contains(&same) {
            return true;
        }
        if self.said(bound) {
            return true;
        }
        match self.solver.select(&same, &self.erased) {
            Ok(ImplSource::Impl(id, args)) => {
                let holds = self.impl_holds(id, &args, bound, depth);
                if holds {
                    self.held.insert(bound.clone());
                }
                holds
            }
            Ok(ImplSource::Param(index)) => {
                let one = &self.env[index as usize];
                // One of the same type was looked at above.
                self.erased[index as usize] != same && self.relation.same_bound(one, bound)
            }
            Ok(ImplSource::FnPointer) => self.relation.called(bound.self_ty, bound),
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
                    .any(|one| self.relation.same_bound(one, bound))
            }
            // `(Of<T>, u8): Send` may be there by an impl for `T: Tr<'static>`.
            Ok(ImplSource::Builtin(rule)) => {
                plain && !depends(tcx, bound.self_ty) || self.parts_hold(rule, bound, depth)
            }
            Ok(ImplSource::Closure(_) | ImplSource::Deferred)
            | Err(SelectionError::NotImplemented) => plain,
            // Not found out.
            Err(SelectionError::Ambiguous | SelectionError::Overflow) => false,
        }
    }

    /// Whether the parts of a type hold what a rule without an impl asks of them:
    /// `(V<'a>,): Clone` asks `V<'a>: Clone`.
    fn parts_hold(&mut self, rule: BuiltinImpl, bound: &TraitRef, depth: u32) -> bool {
        let ctxt = self.ctxt;
        let tcx = ctxt.tcx();
        let part = |ty: Ty| TraitRef {
            self_ty: ty,
            ..bound.clone()
        };
        let auto = matches!(rule, BuiltinImpl::Send | BuiltinImpl::Sync);
        let parts: Vec<TraitRef> = match tcx.kind(bound.self_ty) {
            _ if matches!(rule, BuiltinImpl::Sized | BuiltinImpl::Error) => return true,
            TyKind::Ref(_, m, inner) if auto => {
                let sync = (!m.is_mut()).then(|| ctxt.first_named("Sync", DefKind::Trait));
                vec![TraitRef {
                    trait_: sync.flatten().unwrap_or(bound.trait_),
                    ..part(inner)
                }]
            }
            TyKind::Ref(..) | TyKind::Ptr(..) | TyKind::FnPtr(..) | TyKind::Dyn(..) => return true,
            TyKind::Tuple(items) => items.into_iter().map(part).collect(),
            TyKind::Array(item, _) | TyKind::Slice(item) => vec![part(item)],
            // `impl Copy for P<'static>` says it, not the fields.
            TyKind::Adt(def, _) if matches!(rule, BuiltinImpl::Copy | BuiltinImpl::Clone) => {
                let impls = ctxt.impls_of_trait_for(bound.trait_, def).to_vec();
                let none = Substs::empty();
                return (impls.into_iter()).any(|id| self.impl_holds(id, &none, bound, depth));
            }
            // Its fields decide, as for `auto_trait`: `Mutex<T>` may be `Sync` where `T` is not.
            TyKind::Adt(def, substs) => match ctxt.adt_def(def) {
                Some(adt) if !ctxt.is_lang(def, "PhantomData") => {
                    (adt.variants.iter().flat_map(|variant| &variant.fields))
                        .map(|field| part(substs.subst(tcx, field.ty)))
                        .collect()
                }
                _ => substs.tys().map(part).collect(),
            },
            _ => return !names_lifetimes(tcx, bound.self_ty),
        };
        // A type that holds itself. What was found by it is as wrong as it is.
        let before = self.held.clone();
        self.held.insert(bound.clone());
        let holds = parts.iter().all(|part| {
            let put = |ty: Ty| Named::put(ctxt, &self.solver, &self.env, ty);
            let part = map(part, put);
            let asks = names_lifetimes(tcx, part.self_ty) || depends(tcx, part.self_ty);
            !asks || self.holds(&part, depth + 1)
        });
        if !holds {
            self.held = before;
        }
        holds
    }

    /// Whether the impl `id`, which gives `bound` without lifetimes, does so with them.
    fn impl_holds(&mut self, id: DefId, found: &Substs, bound: &TraitRef, depth: u32) -> bool {
        let ctxt = self.ctxt;
        let tcx = ctxt.tcx();
        let Some(header) = ctxt.impl_trait_ref(id) else {
            return false;
        };
        let mut types = vec![None; ctxt.generics_of(id).params.len()];
        let headers = std::iter::once(header.self_ty).chain(header.substs.tys());
        let given = std::iter::once(bound.self_ty).chain(bound.substs.tys());
        for (pattern, actual) in headers.zip(given) {
            crate::probe::match_ty(ctxt, pattern, actual, &mut types);
        }
        // `U` of `impl<T, U> Q for T where T: Iterator<Item = U>` is what the clause says.
        let missing: Vec<usize> = (0..types.len()).filter(|&at| types[at].is_none()).collect();
        for at in missing {
            let plain = found.ty(at).filter(|&ty| !names_lifetimes(tcx, ty));
            types[at] = plain.or_else(|| self.said_by_clause(id, at, &types));
        }
        let Some(types) = types.into_iter().collect::<Option<Vec<Ty>>>() else {
            return false;
        };
        let lifetimes = ctxt.generics_of(id).lifetimes.len();
        let args: Vec<GenericArg> = (0..lifetimes)
            .map(|_| GenericArg::Region(self.relation.choose()))
            .chain(types.into_iter().map(GenericArg::Ty))
            .collect();
        let args = Substs::new(args);
        let header = self.solver.substitute(header, &args);
        let region = |index: u32| args.region(index as usize).unwrap_or(Region::Erased);
        let fits = self.relation.attempt(|relation| {
            relation.same(header.self_ty, bound.self_ty);
            relation.arguments(&header, bound);
            for (long, short) in ctxt.declared_outlives(id) {
                relation.outlives(region(long), region(short));
            }
            for long in ctxt.declared_static(id) {
                relation.outlives(region(long), Region::Static);
            }
        });
        // `T: 'a` and `T: 'static` of the impl's own.
        let mut outlive: Vec<(Ty, Region)> = (ctxt.declared_param_outlives(id).into_iter())
            .filter_map(|(index, short)| Some((args.ty(index as usize)?, region(short))))
            .collect();
        outlive.extend(
            (ctxt.declared_param_static(id).into_iter())
                .filter_map(|index| Some((args.ty(index as usize)?, Region::Static))),
        );
        let types = ctxt.declared_proj_outlives(id).into_iter();
        outlive.extend(types.map(|(ty, short)| {
            let ty = args.subst(tcx, ty);
            let ty = Named::put(ctxt, &self.solver, &self.env, ty);
            (ty, region(short))
        }));
        fits && (outlive.into_iter()).all(|(ty, short)| self.outlives(ty, short))
            && ctxt.predicates_of(id).iter().all(|needed| {
                let needed = self.solver.substitute(needed, &args);
                let needed = map(&needed, |ty| Named::put(ctxt, &self.solver, &self.env, ty));
                self.holds(&needed, depth + 1)
            })
            && ctxt.own_bindings(id).iter().all(|needed| {
                let needed = needed.subst(tcx, &args);
                !matches!(self.binds(&needed), Binds::OtherLifetimes)
            })
    }

    /// The type parameter `at` of the impl `id`, which a clause without lifetimes of its own
    /// says to be an associated type of the others, `types`.
    fn said_by_clause(&self, id: DefId, at: usize, types: &[Option<Ty>]) -> Option<Ty> {
        let ctxt = self.ctxt;
        let tcx = ctxt.tcx();
        let error = tcx.intern(TyKind::Error);
        let args = std::iter::repeat_n(Region::UNNAMED, ctxt.generics_of(id).lifetimes.len())
            .map(GenericArg::Region)
            .chain((types.iter()).map(|ty| GenericArg::Ty(ty.unwrap_or(error))));
        let args = Substs::new(args.collect());
        ctxt.own_bindings(id).iter().find_map(|said| {
            let is_it = matches!(*tcx.kind_ref(said.value), TyKind::Param(index, _) if index as usize == at);
            let named = said.bound.substs.region(0).is_some()
                || (std::iter::once(said.bound.self_ty).chain(said.bound.substs.tys()))
                    .any(|ty| names_lifetimes(tcx, ty));
            if !is_it || named {
                return None;
            }
            let bound = self.declaring(said.assoc, &self.solver.substitute(&said.bound, &args));
            if has_error(tcx, &bound) {
                return None;
            }
            let name = tcx.def_name(said.assoc);
            self.solver.assoc_type_in(&bound, name, &[], &self.env)
        })
    }

    /// `bound` as one of the trait that has `assoc`: `I: ExactSizeIterator<Item = u8>` says it
    /// of `I: Iterator`.
    fn declaring(&self, assoc: DefId, bound: &TraitRef) -> TraitRef {
        let trait_ = self.ctxt.pkg().def(assoc).parent;
        let mut all = crate::check::elaborate(self.ctxt, vec![bound.clone()]).into_iter();
        all.find(|one| Some(one.trait_) == trait_)
            .unwrap_or_else(|| bound.clone())
    }

    /// Whether the associated type is what `binding` says.
    fn binds(&mut self, binding: &Binding) -> Binds {
        let tcx = self.ctxt.tcx();
        let bound = &binding.bound;
        if has_error(tcx, bound) || binding.value.has_error(tcx) {
            return Binds::Yes;
        }
        let declaring = |bound: &TraitRef| self.declaring(binding.assoc, bound);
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
        // `I::IntoIter: Iterator<Item = I::Item>`, with the lifetimes of what `I::Item` is.
        let named: Vec<(TraitRef, Ty)> = (values.iter())
            .map(|(of, ty)| (of, Named::put(self.ctxt, &self.solver, &self.env, *ty), ty))
            .filter(|(_, named, ty)| named != *ty)
            .map(|(of, named, _)| (of.clone(), named))
            .collect();
        values.extend(named);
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
            let holds = self.compares
                && self.relation.attempt(|relation| {
                    relation.same(of.self_ty, bound.self_ty);
                    relation.arguments(&of, bound);
                    relation.same(ty, binding.value);
                });
            if holds {
                return Binds::Yes;
            }
            found = Binds::OtherLifetimes;
        }
        found
    }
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

/// Whether `ty` is not the same type for each use of the method.
fn depends(tcx: &TyCtxt, ty: Ty) -> bool {
    tcx.flags(ty)
        .intersects(TyFlags::PARAM | TyFlags::PROJECTION)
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
