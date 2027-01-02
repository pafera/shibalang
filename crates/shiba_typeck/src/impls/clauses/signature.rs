//! The lifetimes of an impl's method against the trait's: the impl's signature must be a
//! subtype of the trait's. Each lifetime has a name before the two are related. Those of the
//! trait's are fixed, as a caller chooses them; the impl's own are free, to be chosen to fit.

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::visit::{walk, Visitor};
use shiba_hir::{DefId, DefKind, HirType, Res, TypeKind};
use shiba_types::{Folder, GenericArg, Region, RegionVar, TraitRef, Ty, TyCtxt, TyFlags, TyKind};

use super::facts::{Facts, FEW};
use super::put::{Named, ToImpl};
use super::variances::{regions_of, variances};
use crate::global::{FnSig, GlobalCtxt};
use crate::infer::InferCtxt;
use crate::solve::Solver;
use crate::variances::{Guess, Var};

/// `E0805` when the signature of `method`, of the impl `id` for `reference`, asks for longer
/// lifetimes than the trait's `wanted` gives, or gives shorter ones. The types are the same.
pub(in crate::impls) fn check(
    ctxt: &GlobalCtxt<'_>,
    (id, wanted, method): (DefId, DefId, DefId),
    reference: &TraitRef,
    sink: &mut ErrorSink,
) {
    let tcx = ctxt.tcx();
    let (Some(want), Some(have)) = (ctxt.fn_sig(wanted), ctxt.fn_sig(method)) else {
        return;
    };
    if stricter(ctxt, wanted, method) {
        sink.emit(
            Diagnostic::error(
                codes::E0805,
                ctxt.pkg().def(method).span,
                "`impl` method has stricter lifetime bounds than the `trait` method",
            )
            .with_span(
                ctxt.pkg().def(wanted).span,
                "the trait method declares no such bound",
            ),
        );
        return;
    }
    let any = |ty: Ty| names_lifetimes(tcx, ty) || tcx.flags(ty).intersects(TyFlags::PROJECTION);
    if !(have.inputs.iter().chain([&have.output])).any(|&ty| any(ty)) {
        return;
    }

    let related = relate(ctxt, (id, wanted, method), reference, (want, have));
    let Related {
        mut relation,
        pairs,
        inputs,
        impl_env,
        ..
    } = related;

    // A caller has shown that the trait's types are well-formed.
    let lent = lent_types(ctxt, want);
    let shown = pairs.iter().enumerate();
    let shown = shown.filter(|(index, _)| !lent.contains(index));
    let mut known: Option<Vec<Ty>> = Some(
        (shown.map(|(_, pair)| pair.0))
            .chain([reference.self_ty])
            .chain(reference.substs.tys())
            .collect(),
    );
    for (index, &(given, taken)) in pairs.iter().enumerate() {
        if given == taken || given.has_error(tcx) || taken.has_error(tcx) {
            continue;
        }
        if index < inputs {
            relation.gives(given, taken);
        } else {
            relation.gives(taken, given);
        }
        if relation.holds() {
            continue;
        }
        if let Some(types) = known.take() {
            relation.know(types, reference, &impl_env);
            if relation.holds() {
                continue;
            }
        }
        let data = ctxt.pkg().def(method);
        let written = ctxt.fn_sig(method).map_or(taken, |sig| {
            sig.inputs.get(index).copied().unwrap_or(sig.output)
        });
        let of_trait = ctxt.pkg().def(reference.trait_).name;
        let (what, wrong) = if index == inputs {
            (
                "the return type".to_string(),
                format!("which may not live as long as the trait `{of_trait}` promises"),
            )
        } else {
            let wrong = format!("whose lifetime the trait `{of_trait}` does not require");
            match (want.has_self, index) {
                (true, 0) => ("the receiver".to_string(), wrong),
                (has_self, _) => (
                    format!("parameter {}", index + usize::from(!has_self)),
                    wrong,
                ),
            }
        };
        let message = format!(
            "`impl` method signature doesn't match `trait` method signature: {what} is `{}`, {wrong}",
            written.display(tcx),
        );
        sink.emit(
            Diagnostic::error(codes::E0805, data.span, message)
                .with_span(ctxt.pkg().def(wanted).span, "the trait declares it here"),
        );
        return;
    }
}

/// The types of an impl's method and of the trait's, in the impl's terms.
pub(super) struct Related<'a, 'pkg> {
    pub(super) relation: Relation<'a, 'pkg>,
    /// What each lifetime of the trait's method is, and of the impl's.
    pub(super) theirs: Own,
    pub(super) ours: Own,
    /// The trait's type and the impl's: the parameters, then the result.
    pub(super) pairs: Vec<(Ty, Ty)>,
    pub(super) inputs: usize,
    /// Each a lifetime of the trait's method and the impl's in its place, where the result is an
    /// `impl B`, which is not compared.
    same: Option<Vec<(Region, Region)>>,
    impl_env: Vec<TraitRef>,
}

impl Related<'_, '_> {
    /// Whether the impl's signature is a subtype of the trait's when `types` are well-formed.
    pub(super) fn holds(&mut self, types: Vec<Ty>, reference: &TraitRef) -> bool {
        self.relation.know(types, reference, &self.impl_env);
        for (index, &(given, taken)) in self.pairs.iter().enumerate() {
            if index < self.inputs {
                self.relation.gives(given, taken);
            } else {
                self.relation.gives(taken, given);
            }
        }
        match &self.same {
            Some(same) => same.iter().for_each(|&(theirs, ours)| {
                self.relation.region(theirs, ours, Var::Inv);
            }),
            None => self.relation.never(),
        }
        self.relation.holds()
    }
}

/// The two signatures with a name for each lifetime. Nothing is related yet.
pub(super) fn relate<'a, 'pkg>(
    ctxt: &'a GlobalCtxt<'pkg>,
    (id, wanted, method): (DefId, DefId, DefId),
    reference: &TraitRef,
    (want, have): (&FnSig, &FnSig),
) -> Related<'a, 'pkg> {
    let tcx = ctxt.tcx();
    let mut relation = Relation::new(ctxt);
    let above = ctxt.generics_of(reference.trait_).lifetimes.len() as u32;
    let theirs = (0..ctxt.lifetimes_above(Some(wanted)))
        .map(|index| match reference.substs.region(index as usize) {
            Some(region) if index < above => region,
            _ => relation.fresh(Kind::Fixed(0)),
        })
        .collect();
    let own_from = ctxt.lifetimes_above(ctxt.pkg().scope_parent(method));
    let ours = (0..ctxt.lifetimes_above(Some(method)))
        .map(|index| {
            if index < own_from {
                Region::Param(index)
            } else {
                relation.fresh(Kind::Free(0))
            }
        })
        .collect();
    let (theirs, ours) = (Own(theirs), Own(ours));
    let items: Vec<(u32, Region)> = (item_sources(ctxt, method).into_iter())
        .map(|region| match region {
            Region::Param(index) => (index, ours.0[index as usize]),
            _ => (u32::MAX, region),
        })
        .collect();
    relation.declare(wanted, wanted, &theirs);
    relation.declare(method, id, &ours);

    let want_inputs = want
        .inputs
        .iter()
        .map(|&ty| Own::put(&theirs, tcx, ty))
        .collect();
    let want_output = Own::put(&theirs, tcx, want.output);
    let have_inputs = have
        .inputs
        .iter()
        .map(|&ty| Own::put(&ours, tcx, ty))
        .collect();
    let have_output = Own::put(&ours, tcx, have.output);
    let shape = |self_, above, has_self, items| Shape::Item {
        self_,
        above,
        has_self,
        items,
    };
    let trait_self = crate::lower::trait_self(ctxt, reference.trait_);
    let want_sig = relation.signature(
        (want_inputs, want_output),
        shape(trait_self, 0, want.has_self, &[]),
        Kind::Fixed(0),
    );
    let have_sig = relation.signature(
        (have_inputs, have_output),
        shape(reference.self_ty, own_from, have.has_self, &items),
        Kind::Free(0),
    );

    // The trait's types, as the impl sees them.
    let (generics, own) = (ctxt.generics_of(wanted), ctxt.generics_of(method));
    let impl_env = crate::check::param_env(ctxt, id);
    let mut to_impl = ToImpl {
        ctxt,
        reference,
        impl_id: id,
        impl_env: &impl_env,
        impl_bindings: crate::check::body_bindings(ctxt, id),
        trait_own: ctxt.generics_of(reference.trait_).params.len() as u32,
        want_own: (generics.params.iter().enumerate())
            .map(|(index, param)| (generics.offset + index as u32, param.name))
            .collect(),
        own: (own.params.iter().enumerate())
            .map(|(index, param)| tcx.intern(TyKind::Param(own.offset + index as u32, param.name)))
            .collect(),
    };
    let env = crate::check::param_env(ctxt, method);
    let bindings = crate::check::body_bindings(ctxt, method);
    let (infcx, closures) = (InferCtxt::new(tcx), FxHashMap::default());
    let solver = Solver::new(ctxt, &infcx, &closures).with_bindings(&bindings);
    let mut put = |want: Ty, have: Ty| {
        let want = to_impl.fold_ty(tcx, want);
        let want = Named::put(ctxt, &solver, &env, want);
        (want, Named::put(ctxt, &solver, &env, have))
    };
    let mut pairs: Vec<(Ty, Ty)> = (want_sig.0.iter().zip(&have_sig.0))
        .map(|(&want, &have)| put(want, have))
        .collect();
    let inputs = pairs.len();
    // What a `-> impl B` returns is compared with `B`.
    let hidden = |name| shiba_hir::opaque_assoc_method(name).is_some();
    let opaque = match *tcx.kind_ref(want.output) {
        TyKind::Opaque(..) => true,
        TyKind::Projection { name, .. } | TyKind::Param(_, name) => hidden(name),
        _ => false,
    };
    if !opaque {
        pairs.push(put(want_sig.1, have_sig.1));
    }

    let same = if opaque {
        let theirs = theirs
            .0
            .get(ctxt.lifetimes_above(ctxt.pkg().scope_parent(wanted)) as usize..);
        let ours = ours.0.get(own_from as usize..);
        (theirs.zip(ours))
            .filter(|(theirs, ours)| theirs.len() == ours.len())
            .map(|(theirs, ours)| theirs.iter().copied().zip(ours.iter().copied()).collect())
    } else {
        Some(Vec::new())
    };
    Related {
        relation,
        theirs,
        ours,
        pairs,
        inputs,
        same,
        impl_env,
    }
}

/// Whether the impl's `method` declares a lifetime bound that the trait's `wanted` lacks, by
/// position: callers through the trait would not honour it. An impl's own bounds count as
/// extra too (conservative).
fn stricter(ctxt: &GlobalCtxt<'_>, wanted: DefId, method: DefId) -> bool {
    let above = |id| ctxt.lifetimes_above(ctxt.pkg().scope_parent(id));
    let (own, of_trait) = (above(method), above(wanted));
    let theirs = ctxt.declared_outlives(wanted);
    let to_trait = |index: u32| index.checked_sub(own).map(|index| index + of_trait);
    let of_impl = ctxt.pkg().scope_parent(method);
    let of_impl = of_impl.map_or_else(Vec::new, |id| ctxt.declared_static(id));
    let adds = |long: &u32| *long < own && !of_impl.contains(long);
    if ctxt.declared_static(method).iter().any(adds) {
        return true;
    }
    (ctxt.declared_outlives(method).into_iter()).any(|(long, short)| {
        match (to_trait(long), to_trait(short)) {
            (Some(long), Some(short)) => long != short && !theirs.contains(&(long, short)),
            _ => true,
        }
    })
}

/// A callable's parameters and result.
type Sig = (Vec<Ty>, Ty);

/// Who chooses a lifetime, and in how many `fn` types it is: one outside cannot be chosen to
/// be one inside.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Fixed(u32),
    Free(u32),
}

/// What an elided lifetime of a result may come from.
#[derive(Clone, Copy, PartialEq)]
enum Shape<'s> {
    Item {
        self_: Ty,
        /// The impl's lifetimes are the parameters before.
        above: u32,
        has_self: bool,
        /// Those that `item_sources` gives, each with its index.
        items: &'s [(u32, Region)],
    },
    /// A `fn` type or an `Fn` bound.
    Callable,
}

/// (longer, shorter).
type Edge = (Region, Region);

pub(super) struct Relation<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    /// Of each `Region::Infer`. One of the impl's is a `Region::Param`, and fixed.
    kinds: Vec<Kind>,
    /// The `fn` types that run while one of each is chosen, by level: it is in a parameter.
    running: Vec<u64>,
    /// Those around what is related now.
    runs: u64,
    given: FxHashSet<Edge>,
    needs: Vec<Edge>,
    variances: Guess,
}

impl<'a, 'pkg> Relation<'a, 'pkg> {
    pub(super) fn new(ctxt: &'a GlobalCtxt<'pkg>) -> Relation<'a, 'pkg> {
        Relation {
            ctxt,
            kinds: Vec::new(),
            running: Vec::new(),
            runs: 1,
            given: FxHashSet::default(),
            needs: Vec::new(),
            variances: Guess::default(),
        }
    }

    fn fresh(&mut self, kind: Kind) -> Region {
        self.kinds.push(kind);
        self.running.push(self.runs);
        Region::Infer(RegionVar(self.kinds.len() as u32 - 1))
    }

    fn kind(&self, region: Region) -> Kind {
        match region {
            Region::Infer(RegionVar(index)) => {
                (self.kinds.get(index as usize).copied()).unwrap_or(Kind::Fixed(0))
            }
            _ => Kind::Fixed(0),
        }
    }

    /// Whether the `fn` type of `level`, or one in it that may have its lifetimes, still runs
    /// where `region` is chosen.
    fn runs_in(&self, region: Region, level: u32) -> bool {
        match region {
            Region::Infer(RegionVar(index)) if level < 63 => {
                (self.running.get(index as usize)).is_none_or(|running| running >> level != 0)
            }
            _ => true,
        }
    }

    /// Names each elided lifetime by a new one.
    fn name(&mut self, kind: Kind) -> Name<'_, 'pkg, impl FnMut() -> Region + use<'_, 'a, 'pkg>> {
        let ctxt = self.ctxt;
        Name {
            ctxt,
            next: move || self.fresh(kind),
            behind: None,
            inside: None,
            here: None,
        }
    }

    /// The bounds that `of` and the items around it declare on their lifetimes: known where `by`
    /// declares them too, and otherwise asked for, as a caller has not shown them.
    pub(super) fn declare(&mut self, of: DefId, by: DefId, own: &Own) {
        let at = |index: u32| own.0[index as usize];
        let declared = |of: DefId| -> Vec<Edge> {
            (self.ctxt.declared_outlives(of).into_iter())
                .map(|(long, short)| (at(long), at(short)))
                .chain(
                    (self.ctxt.declared_static(of).into_iter())
                        .map(|long| (at(long), Region::Static)),
                )
                .collect()
        };
        let shown = declared(by);
        for (long, short) in declared(of) {
            if shown.contains(&(long, short)) {
                self.given.insert((long, short));
            } else {
                self.need(long, short);
            }
        }
    }

    /// What an impl for `reference` may assume: `types` are well-formed, and what it says holds.
    pub(super) fn know(&mut self, types: Vec<Ty>, reference: &TraitRef, env: &[TraitRef]) {
        let mut facts = Facts::default();
        facts.implied(self.ctxt, types, FEW);
        facts.said(self.ctxt, std::slice::from_ref(reference));
        facts.said(self.ctxt, env);
        self.given.extend(facts.regions);
    }

    /// A `sub` is given for a `sup`. One still without a name is any.
    pub(super) fn gives(&mut self, sub: Ty, sup: Ty) {
        let tcx = self.ctxt.tcx();
        let sub = self.name(Kind::Fixed(0)).fold_ty(tcx, sub);
        let sup = self.name(Kind::Fixed(0)).fold_ty(tcx, sup);
        self.relate(sub, sup, Var::Co, 0);
    }

    /// Names the elided lifetimes of a signature (SPEC §4.2), as borrowck does for its body.
    fn signature(&mut self, (inputs, output): Sig, shape: Shape<'_>, kind: Kind) -> Sig {
        let tcx = self.ctxt.tcx();
        let old = self.kinds.len() as u32;
        let inputs: Vec<Ty> = (inputs.iter())
            .map(|&ty| {
                let mut name = self.name(kind);
                name.inside = Some(0);
                name.fold_ty(tcx, ty)
            })
            .collect();
        if !(tcx.flags(output)).intersects(TyFlags::ERASED | TyFlags::REGION) {
            return (inputs, output);
        }
        let regions = |ty: Ty| {
            let mut found = Vec::new();
            regions_of(tcx, ty, &mut found);
            found.retain(|region| !matches!(region, Region::Erased | Region::Static));
            found
        };
        let mut sources: Vec<Region> = match shape {
            Shape::Callable => inputs.iter().flat_map(|&ty| regions(ty)).collect(),
            Shape::Item {
                self_,
                above,
                has_self,
                items,
            } => {
                let receiver = (inputs.first())
                    .filter(|&&ty| has_self && ty != self_)
                    .filter(|&&ty| matches!(tcx.kind_ref(ty), TyKind::Ref(..)))
                    .and_then(|&ty| regions(ty).first().copied());
                // With the impl's own when there is no other. A `'static` one counts too.
                let written = [above, 0].into_iter().find_map(|above| {
                    let mut found = Vec::new();
                    for &ty in &inputs {
                        regions_of(tcx, sources_in(self.ctxt, self_, above, ty), &mut found);
                    }
                    found.retain(|region| *region != Region::Erased && !region.is_unknown());
                    let items = items.iter().filter(|(index, _)| *index >= above);
                    found.extend(items.map(|(_, region)| *region));
                    (!found.is_empty()).then_some(found)
                });
                match (receiver, written) {
                    (Some(region), _) => vec![region],
                    (_, Some(mut written)) => {
                        written.retain(|&region| region != Region::Static);
                        written
                    }
                    (_, None) => inputs.iter().flat_map(|&ty| regions(ty)).collect(),
                }
            }
        };
        let elided = |region: &Region| matches!(region, Region::Infer(var) if var.0 >= old);
        if shape == Shape::Callable && sources.iter().any(elided) {
            sources.retain(elided);
        }
        let mut seen = FxHashSet::default();
        sources.retain(|&region| seen.insert(region));
        let lone = match sources[..] {
            [] => Some(Region::Static),
            [one] => Some(one),
            _ if shape == Shape::Callable && !sources.iter().any(elided) => Some(Region::Static),
            _ => None,
        };
        // All that the output leaves out are one lifetime.
        let mut one = lone;
        let mut name = Name {
            ctxt: self.ctxt,
            next: || {
                *one.get_or_insert_with(|| {
                    let region = self.fresh(kind);
                    for &source in &sources {
                        match kind {
                            Kind::Free(_) => self.need(source, region),
                            Kind::Fixed(_) => _ = self.given.insert((source, region)),
                        }
                    }
                    region
                })
            },
            behind: None,
            inside: Some(0),
            here: None,
        };
        let output = name.fold_ty(tcx, output);
        (inputs, output)
    }

    /// `long` has to outlive `short`.
    fn need(&mut self, long: Region, short: Region) {
        if long != short && long != Region::Static {
            self.needs.push((long, short));
        }
    }

    fn region(&mut self, sub: Region, sup: Region, at: Var) {
        // Without a name, a `fn` type around binds it: both are in the same place.
        let sub = if sub == Region::Erased || sub.is_unknown() {
            Region::UNNAMED
        } else {
            sub
        };
        let sup = if sup == Region::Erased || sup.is_unknown() {
            Region::UNNAMED
        } else {
            sup
        };
        if matches!(at, Var::Co | Var::Inv) {
            self.need(sub, sup);
        }
        if matches!(at, Var::Contra | Var::Inv) {
            self.need(sup, sub);
        }
    }

    /// A `sub` is used as a `sup`, inside `level` `fn` types.
    fn relate(&mut self, sub: Ty, sup: Ty, at: Var, level: u32) {
        let tcx = self.ctxt.tcx();
        // One without lifetimes, or whose lifetimes each have a name, fits itself.
        if !names_lifetimes(tcx, sub) && !names_lifetimes(tcx, sup)
            || sub == sup && !tcx.flags(sub).intersects(TyFlags::ERASED)
        {
            return;
        }
        let behind = |m: shiba_ast::Mutability| if m.is_mut() { Var::Inv } else { at };
        match (tcx.kind(sub), tcx.kind(sup)) {
            (TyKind::Ref(x, m, a), TyKind::Ref(y, _, b)) => {
                self.region(x, y, at);
                self.relate(a, b, behind(m), level);
            }
            (TyKind::Ptr(m, a), TyKind::Ptr(_, b)) => self.relate(a, b, behind(m), level),
            (TyKind::Adt(id, xs), TyKind::Adt(other, ys)) if id == other => {
                let (lifetimes, types) = variances(self.ctxt, &mut self.variances, id);
                let (mut lifetimes, mut types) = (lifetimes.into_iter(), types.into_iter());
                for (x, y) in xs.0.iter().zip(&ys.0) {
                    let var = match x {
                        GenericArg::Region(_) => lifetimes.next(),
                        GenericArg::Ty(_) => types.next(),
                    };
                    self.argument(x, y, at.then(var.unwrap_or(Var::Inv)), level);
                }
            }
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
                for (x, y) in xs.into_iter().zip(ys) {
                    self.relate(x, y, at, level);
                }
            }
            (TyKind::Array(x, _), TyKind::Array(y, _)) | (TyKind::Slice(x), TyKind::Slice(y)) => {
                self.relate(x, y, at, level);
            }
            (TyKind::FnPtr(xs, x), TyKind::FnPtr(ys, y)) => {
                self.callable(&(xs, x), &(ys, y), at, Var::Contra, level);
            }
            (TyKind::Dyn(xs, of_x, x), TyKind::Dyn(ys, of_y, y)) => {
                self.region(x, y, at);
                for (x, y) in xs.iter().zip(&ys) {
                    if calls(self.ctxt, x) {
                        if let (Some(x), Some(y)) =
                            (bound_sig(self.ctxt, x), bound_sig(self.ctxt, y))
                        {
                            self.callable(&x, &y, at, Var::Inv, level);
                        }
                        continue;
                    }
                    self.exact(&x.substs.0, &y.substs.0, level);
                }
                for (&(_, x), &(_, y)) in of_x.iter().zip(&of_y) {
                    self.relate(x, y, Var::Inv, level);
                }
            }
            (TyKind::Projection { substs: xs, .. }, TyKind::Projection { substs: ys, .. })
            | (TyKind::Opaque(_, _, xs), TyKind::Opaque(_, _, ys)) => {
                self.exact(&xs.0, &ys.0, level);
            }
            // Not known to be one type.
            _ => self.never(),
        }
    }

    /// What cannot be compared does not hold.
    fn never(&mut self) {
        self.needs.push((Region::UNNAMED, Region::Static));
    }

    fn argument(&mut self, sub: &GenericArg, sup: &GenericArg, at: Var, level: u32) {
        match (sub, sup) {
            (GenericArg::Region(x), GenericArg::Region(y)) => self.region(*x, *y, at),
            (GenericArg::Ty(x), GenericArg::Ty(y)) if at != Var::Bi => {
                self.relate(*x, *y, at, level);
            }
            _ => {}
        }
    }

    fn exact(&mut self, sub: &[GenericArg], sup: &[GenericArg], level: u32) {
        for (x, y) in sub.iter().zip(sup) {
            self.argument(x, y, Var::Inv, level);
        }
    }

    /// Two callables, whose elided lifetimes are their own: those of the one that is asked for
    /// are any, those of the one that is given are chosen to fit.
    fn callable(&mut self, sub: &Sig, sup: &Sig, at: Var, inputs: Var, level: u32) {
        if at == Var::Bi {
            return;
        }
        if sub.0.len() != sup.0.len() {
            return self.never();
        }
        let level = level + 1;
        for (used, one, other) in [(Var::Co, sub, sup), (Var::Contra, sup, sub)] {
            if at != used && at != Var::Inv {
                continue;
            }
            let other = self.signature(other.clone(), Shape::Callable, Kind::Fixed(level));
            let one = self.signature(one.clone(), Shape::Callable, Kind::Free(level));
            let runs = self.runs;
            self.runs |= 1 << level.min(63);
            for (&x, &y) in one.0.iter().zip(&other.0) {
                self.relate(x, y, inputs, level);
            }
            self.runs = runs;
            let output = if inputs == Var::Inv {
                Var::Inv
            } else {
                Var::Co
            };
            self.relate(one.1, other.1, output, level);
        }
    }

    /// The trait says that `long` outlives `short`.
    pub(super) fn shown(&mut self, long: Region, short: Region) {
        if long != Region::Erased && short != Region::Erased {
            self.given.insert((long, short));
        }
    }

    /// Whether what `need` adds holds; it is left out when not.
    pub(super) fn attempt(&mut self, need: impl FnOnce(&mut Self)) -> bool {
        let before = self.needs.len();
        need(self);
        let holds = self.holds();
        if !holds {
            self.needs.truncate(before);
        }
        holds
    }

    /// `long` has to outlive `short`.
    pub(super) fn outlives(&mut self, long: Region, short: Region) {
        self.region(long, short, Var::Co);
    }

    /// `a` and `b` are one type.
    pub(super) fn same(&mut self, a: Ty, b: Ty) {
        self.relate(a, b, Var::Inv, 0);
    }

    /// Whether `want` holding makes the impl's bound `have` hold, the lifetimes too.
    pub(super) fn same_bound(&mut self, want: &TraitRef, have: &TraitRef) -> bool {
        self.attempt(|relation| {
            relation.same(want.self_ty, have.self_ty);
            relation.arguments(want, have);
        })
    }

    /// The arguments of a bound that holds, `want`, for those of `have`.
    pub(super) fn arguments(&mut self, want: &TraitRef, have: &TraitRef) {
        // What takes a `&str` takes a `&'static str`.
        if calls(self.ctxt, want) {
            if let (Some(want), Some(have)) =
                (bound_sig(self.ctxt, want), bound_sig(self.ctxt, have))
            {
                return self.callable(&want, &have, Var::Co, Var::Contra, 0);
            }
        }
        if want.substs.0.len() != have.substs.0.len() {
            return self.never();
        }
        self.exact(&want.substs.0, &have.substs.0, 0);
    }

    /// Whether the `fn` type `ty` is called with what `have`, an `Fn` bound, says.
    pub(super) fn called(&mut self, ty: Ty, have: &TraitRef) -> bool {
        let TyKind::FnPtr(inputs, output) = self.ctxt.tcx().kind(ty) else {
            return false;
        };
        let Some(want) = bound_sig(self.ctxt, have) else {
            return false;
        };
        self.attempt(|relation| {
            relation.callable(&(inputs, output), &want, Var::Co, Var::Contra, 0);
        })
    }

    /// A lifetime chosen to fit.
    pub(super) fn choose(&mut self) -> Region {
        self.fresh(Kind::Free(0))
    }

    /// `bound` of the trait's or the impl's method with a name for each lifetime. One that is
    /// left out is only itself: the trait's clause has it in the same place, or none does.
    pub(super) fn bound(&mut self, own: &Own, bound: &TraitRef) -> TraitRef {
        let tcx = self.ctxt.tcx();
        let mut put = Own(own.0.clone());
        let bound = put.fold_trait_ref(tcx, bound.clone());
        let mut name = Name {
            ctxt: self.ctxt,
            next: || Region::UNNAMED,
            behind: None,
            inside: None,
            here: None,
        };
        if calls(self.ctxt, &bound) {
            // Those of an `Fn` bound are its own.
            return TraitRef {
                self_ty: name.fold_ty(tcx, bound.self_ty),
                ..bound
            };
        }
        name.fold_trait_ref(tcx, bound)
    }

    /// Whether some choice of the free lifetimes meets all needs, for any fixed ones of which
    /// only what is given is known.
    pub(super) fn holds(&self) -> bool {
        let by_long = |edges: &mut dyn Iterator<Item = &Edge>| {
            let mut all: FxHashMap<Region, Vec<Region>> = FxHashMap::default();
            for &(long, short) in edges {
                all.entry(long).or_default().push(short);
            }
            all
        };
        let needs = by_long(&mut self.needs.iter());
        let given = by_long(&mut self.given.iter());
        needs.keys().all(|&long| {
            let Kind::Fixed(inside) = self.kind(long) else {
                return true;
            };
            let mut known = FxHashSet::from_iter([long]);
            let mut stack = vec![long];
            while let Some(at) = stack.pop() {
                let next = given.get(&at).into_iter().flatten();
                stack.extend(next.filter(|&&short| known.insert(short)));
            }
            if known.contains(&Region::Static) {
                return true;
            }
            // Through free ones, with the outermost of them.
            let mut seen = FxHashSet::default();
            let mut stack = vec![(long, u32::MAX)];
            while let Some((at, outermost)) = stack.pop() {
                for &short in needs.get(&at).into_iter().flatten() {
                    match self.kind(short) {
                        // One chosen before `long` would be shorter than any, and what has it
                        // still runs. In `fn(&'x str) -> fn(&'x str)` the outer one is done.
                        Kind::Free(level) if level < inside && self.runs_in(long, level) => {
                            return false;
                        }
                        Kind::Free(level) => {
                            let next = (short, outermost.min(level));
                            if seen.insert(next) {
                                stack.push(next);
                            }
                        }
                        // A free one that outlives any inside is `'static`.
                        Kind::Fixed(level) if level > outermost => return false,
                        Kind::Fixed(_) if !known.contains(&short) => return false,
                        Kind::Fixed(_) => {}
                    }
                }
            }
            true
        })
    }
}

/// Which types of a trait method's `sig` (the result comes last) name an associated type with
/// its own lifetime. `Self::Item<'x>` may be a `&'x T` in an impl, and a caller that knows only
/// the trait does not show `T: 'x`.
#[must_use]
pub fn lent_types(ctxt: &GlobalCtxt<'_>, sig: &FnSig) -> Vec<usize> {
    let tcx = ctxt.tcx();
    let lent = |ty: Ty| {
        let mut seen = FxHashSet::default();
        let mut stack = vec![ty];
        while let Some(ty) = stack.pop() {
            match tcx.kind_ref(ty) {
                TyKind::Projection { trait_, name, .. }
                    if ctxt.item_lifetimes(*trait_, *name) > 0 =>
                {
                    return true;
                }
                _ if seen.insert(ty) => stack.extend(ty.walk(tcx)),
                _ => {}
            }
        }
        false
    };
    (sig.inputs.iter().chain([&sig.output]).enumerate())
        .filter_map(|(index, &ty)| lent(ty).then_some(index))
        .collect()
}

/// The lifetimes that the parameters of `method` write in the arguments of an associated type:
/// `Self::X<'a>` has the `'a`, wherever the type that it is in the impl has it.
#[must_use]
pub fn item_sources(ctxt: &GlobalCtxt<'_>, method: DefId) -> Vec<Region> {
    struct Find<'a, 'pkg> {
        ctxt: &'a GlobalCtxt<'pkg>,
        method: DefId,
        found: Vec<Region>,
    }
    impl<'hir> Visitor<'hir> for Find<'_, '_> {
        fn walk_type(&mut self, ty: &'hir HirType) {
            match &ty.kind {
                TypeKind::FnPtr(..) => return,
                TypeKind::Res(Res::Def(def), args)
                    if self.ctxt.pkg().def(*def).kind == DefKind::AssocType =>
                {
                    self.found.extend(args.iter().filter_map(|arg| {
                        match arg.kind {
                            TypeKind::Lifetime(name) if name.as_str() == "static" => {
                                Some(Region::Static)
                            }
                            TypeKind::Lifetime(name) => (self.ctxt)
                                .lifetime_index_above(self.method, name)
                                .map(Region::Param),
                            _ => None,
                        }
                    }));
                }
                _ => {}
            }
            walk::ty(self, ty);
        }
    }
    let mut find = Find {
        ctxt,
        method,
        found: Vec::new(),
    };
    for input in ctxt.pkg().fn_sig(method).map_or(&[][..], |sig| &sig.inputs) {
        find.walk_type(input);
    }
    find.found
}

/// `ty`, a parameter's type, with `UNNAMED` for each lifetime that an elided result does not
/// borrow from when another is written: one of `self_`, the `Self` of the trait or the impl,
/// one of the first `above`, the impl's, which its associated types bring, and one inside a
/// `fn` type, whose elided ones stay.
#[must_use]
pub fn sources_in(ctxt: &GlobalCtxt<'_>, self_: Ty, above: u32, ty: Ty) -> Ty {
    struct Sources<'a, 'pkg> {
        ctxt: &'a GlobalCtxt<'pkg>,
        self_: Ty,
        above: u32,
        /// In a part whose lifetimes are none.
        inside: bool,
        bound: bool,
        behind: bool,
    }
    impl Folder for Sources<'_, '_> {
        fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
            let behind = std::mem::take(&mut self.behind);
            if !names_lifetimes(tcx, ty) {
                return ty;
            }
            let outside = (self.inside, self.bound);
            self.inside |= ty == self.self_;
            let ty = match tcx.kind(ty) {
                TyKind::Ref(region, m, inner) => {
                    let region = self.fold_region(tcx, region);
                    self.behind = true;
                    let inner = self.fold_ty(tcx, inner);
                    self.behind = false;
                    tcx.intern(TyKind::Ref(region, m, inner))
                }
                TyKind::Dyn(refs, bindings, mut region) => {
                    // One without a lifetime has the reference's.
                    if region != Region::Erased || !behind {
                        region = self.fold_region(tcx, region);
                    }
                    self.bound |= refs.iter().any(|bound| calls(self.ctxt, bound));
                    let refs = (refs.into_iter())
                        .map(|bound| self.fold_trait_ref(tcx, bound))
                        .collect();
                    let bindings = (bindings.into_iter())
                        .map(|(item, ty)| (item, self.fold_ty(tcx, ty)))
                        .collect();
                    tcx.intern(TyKind::Dyn(refs, bindings, region))
                }
                TyKind::Projection {
                    trait_,
                    mut substs,
                    name,
                } if substs.ty(0) == Some(self.self_) => {
                    // `Self::X<'b>` writes the `'b` alone.
                    let written = self.ctxt.split_projection(trait_, name, &substs).1.len();
                    let of_trait = substs.0.len() - written;
                    for (index, arg) in substs.0.iter_mut().enumerate() {
                        let inside = std::mem::replace(&mut self.inside, index < of_trait);
                        *arg = match *arg {
                            GenericArg::Region(region) => {
                                GenericArg::Region(self.fold_region(tcx, region))
                            }
                            GenericArg::Ty(ty) => GenericArg::Ty(self.fold_ty(tcx, ty)),
                        };
                        self.inside = inside;
                    }
                    tcx.intern(TyKind::Projection {
                        trait_,
                        substs,
                        name,
                    })
                }
                kind => {
                    self.bound |= matches!(kind, TyKind::FnPtr(..));
                    shiba_types::fold_ty(self, tcx, ty)
                }
            };
            (self.inside, self.bound) = outside;
            ty
        }

        fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
            match region {
                Region::Erased if self.bound => region,
                Region::Param(index) if index < self.above => Region::UNNAMED,
                _ if self.inside || self.bound => Region::UNNAMED,
                _ => region,
            }
        }
    }
    let mut sources = Sources {
        ctxt,
        self_,
        above,
        inside: false,
        bound: false,
        behind: false,
    };
    sources.fold_ty(ctxt.tcx(), ty)
}

/// Puts a region in place of each named lifetime, by its index.
pub(super) struct Own(pub(super) Vec<Region>);

impl Own {
    pub(super) fn put(&self, tcx: &TyCtxt, ty: Ty) -> Ty {
        Own(self.0.clone()).fold_ty(tcx, ty)
    }
}

impl Folder for Own {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        if !(tcx.flags(ty)).intersects(TyFlags::RE_PARAM) {
            return ty;
        }
        shiba_types::fold_ty(self, tcx, ty)
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        match region {
            Region::Param(index) => self.0.get(index as usize).copied().unwrap_or(region),
            _ => region,
        }
    }
}

impl<F: FnMut() -> Region> Name<'_, '_, F> {
    /// A `fn` type or a `dyn Fn`, whose own lifetimes stay.
    fn callable(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        let (Some(inside), true) = (self.inside, tcx.flags(ty).intersects(TyFlags::REGION)) else {
            return ty;
        };
        self.inside = Some(inside + 1);
        let ty = shiba_types::fold_ty(self, tcx, ty);
        self.inside = Some(inside);
        ty
    }
}

/// Names each elided lifetime, but for those that a `fn` type or an `Fn` bound binds.
struct Name<'a, 'pkg, F> {
    ctxt: &'a GlobalCtxt<'pkg>,
    next: F,
    /// The lifetime of the reference right around, which a `dyn` without one has too.
    behind: Option<Region>,
    /// In how many callable types of it the place is, where those are looked into: `Alias<&str>`
    /// has one of the signature in the alias's `fn` type.
    inside: Option<u32>,
    /// The one that such an alias has, in each place.
    here: Option<Region>,
}

impl<F: FnMut() -> Region> Folder for Name<'_, '_, F> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        let behind = self.behind.take();
        if !(tcx.flags(ty)).intersects(TyFlags::ERASED | TyFlags::REGION) {
            return ty;
        }
        match tcx.kind(ty) {
            TyKind::FnPtr(..) => self.callable(tcx, ty),
            TyKind::Ref(region, m, inner) => {
                let region = self.fold_region(tcx, region);
                self.behind = Some(region);
                let inner = self.fold_ty(tcx, inner);
                self.behind = None;
                tcx.intern(TyKind::Ref(region, m, inner))
            }
            TyKind::Dyn(refs, bindings, region) => {
                let region = match (region, behind) {
                    (Region::Erased, Some(behind)) => behind,
                    _ => self.fold_region(tcx, region),
                };
                let binds = refs.iter().any(|bound| calls(self.ctxt, bound));
                let object = tcx.intern(TyKind::Dyn(refs, bindings, region));
                if binds {
                    let inner = self.callable(tcx, object);
                    return shiba_types::with_own(tcx, inner, Some(region));
                }
                shiba_types::fold_ty(self, tcx, object)
            }
            _ => shiba_types::fold_ty(self, tcx, ty),
        }
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        match region {
            Region::Erased if self.inside.unwrap_or(0) == 0 => (self.next)(),
            _ => match (region.here_level(), self.inside) {
                (Some(level), Some(inside)) if level == inside => {
                    *self.here.get_or_insert_with(&mut self.next)
                }
                _ => region,
            },
        }
    }
}

/// Whether `ty` names a lifetime, written or left out. Long types mostly do not.
pub(super) fn names_lifetimes(tcx: &TyCtxt, ty: Ty) -> bool {
    tcx.flags(ty)
        .intersects(TyFlags::REGION | TyFlags::RE_PARAM | TyFlags::ERASED)
}

/// The signature an `Fn`-family bound names.
pub(super) fn bound_sig(ctxt: &GlobalCtxt<'_>, bound: &TraitRef) -> Option<Sig> {
    let mut tys = bound.substs.tys();
    let (args, output) = (tys.next()?, tys.next()?);
    let inputs = match ctxt.tcx().kind(args) {
        TyKind::Tuple(items) => items,
        TyKind::Unit => Vec::new(),
        _ => vec![args],
    };
    Some((inputs, output))
}

pub(super) fn calls(ctxt: &GlobalCtxt<'_>, bound: &TraitRef) -> bool {
    matches!(
        ctxt.lang_name(bound.trait_),
        Some("Fn" | "FnMut" | "FnOnce")
    )
}
