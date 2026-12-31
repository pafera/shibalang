//! Solving one body's constraints: what must outlive what, which loans
//! escape, and where each loan is live.

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_hir::{DefId, DefKind};
use shiba_sir::{Body, Local};
use shiba_span::Span;
use shiba_typeck::GlobalCtxt;
use shiba_types::{GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyKind};

use super::closure::{closure_build, local_ty};
use super::ty::{capture, erase, map, vars_of, Site, Summaries};
use super::{any_part, infer, opaque_regions, var};
use super::{Build, Solved, STATIC};
use crate::bitset::BitSet;
use crate::dataflow::Location;
use crate::liveness::Liveness;
use crate::universal::Key;

/// Build and solve the regions of `body`.
pub(crate) fn solve(
    ctxt: &GlobalCtxt<'_>,
    body: &Body,
    (owner, closure): (Option<DefId>, Option<DefId>),
    summaries: &Summaries,
    loans: &crate::loans::Loans,
    live: &Liveness,
) -> Solved {
    let tcx = ctxt.tcx();
    let mut build = if let Some(def) = closure {
        closure_build(ctxt, def, body, summaries).0
    } else {
        let mut build = Build::new(ctxt, body, summaries, owner);
        if let Some(owner) = owner {
            fn_locals(&mut build, owner);
        } else {
            for index in 0..body.locals.len() {
                let ty = build.own(body.locals[index].ty);
                build.locals.push(ty);
            }
        }
        build
    };
    build.walk();
    build.close();
    build.dump();
    let mut graph = build.solve();
    let mut errors: Vec<(Span, String)> = Vec::new();
    let universal = |v: u32| v < build.universals;
    // Regions of the signature (a closure's go to its summary).
    if closure.is_none() {
        for from in 1..build.universals {
            let mut shown = None;
            for (to, span) in graph.reach(from, &|_| false) {
                let asked = universal(to) || build.placeholders.contains(&to);
                if asked
                    && to != from
                    && !build.known.contains(&(from, to))
                    && !(shown.get_or_insert_with(|| build.shown(&mut graph, from))).contains(&to)
                {
                    let text = build
                        .declared_need(from, to, span)
                        .unwrap_or_else(|| build.too_short(from, to, span));
                    errors.push((span, text));
                    break;
                }
            }
        }
    }
    // A closure's parameter may be as short as the call.
    for (from, to, span) in build.escapes(&mut graph, vars_of(tcx, build.locals[0])) {
        let kept = vars_of(tcx, build.locals[1]).contains(&to);
        let to = match to {
            _ if build.placeholders.contains(&to) => "'static".to_string(),
            _ if kept => "what it captures".to_string(),
            to => build.describe(to),
        };
        let advice = if kept {
            "keep a clone of the value"
        } else {
            "leave out the parameter's type, or name the lifetime in it"
        };
        errors.push((
            span,
            format!(
                "borrowed data escapes the closure: {} must outlive {to}, but the type written \
                 for it takes any; {advice}",
                build.describe(from)
            ),
        ));
    }
    // A closure's env reference: its call may be short.
    if closure.is_some() && matches!(tcx.kind_ref(build.locals[1]), TyKind::Ref(..)) {
        let env = build.universals - 1;
        for (to, span) in graph.reach(env, &|_| false) {
            if universal(to) && to != env && !build.known.contains(&(env, to)) {
                errors.push((
                    span,
                    format!(
                        "captured variable cannot escape: the closure's environment must outlive {}",
                        build.describe(to)
                    ),
                ));
                break;
            }
        }
    }
    // Where each variable is live.
    let mut holders: FxHashMap<u32, Vec<Local>> = FxHashMap::default();
    for (index, &ty) in build.locals.iter().enumerate() {
        for v in vars_of(tcx, ty) {
            let list = holders.entry(v).or_default();
            if list.last() != Some(&Local(index as u32)) {
                list.push(Local(index as u32));
            }
        }
    }
    // And those of the parts whose drop may read them.
    let mut droppers: FxHashMap<u32, Vec<Local>> = FxHashMap::default();
    let mut drop_shown = vec![true; build.locals.len()];
    let reading = |&(index, _): &(usize, &Ty)| live.drop_reads(Local(index as u32));
    for (index, &ty) in build.locals.iter().enumerate().filter(reading) {
        for part in crate::drops::drop_parts(ctxt, ty) {
            drop_shown[index] &= match tcx.kind_ref(part) {
                // It owns what it holds; its trait's arguments are named.
                TyKind::Dyn(_, _, Region::Static) => {
                    (super::free_parts(tcx, part).iter()).all(|&named| shows_borrows(ctxt, named))
                }
                _ => shows_borrows(ctxt, part),
            };
            for v in vars_of(tcx, part) {
                let list = droppers.entry(v).or_default();
                if list.last() != Some(&Local(index as u32)) {
                    list.push(Local(index as u32));
                }
            }
        }
    }
    let mut placeholders: Vec<u32> = build.placeholders.iter().copied().collect();
    placeholders.sort_unstable();
    for p in placeholders {
        for (to, span) in graph.reach(p, &|_| false) {
            let bad = to != p
                && !build.known.contains(&(p, to))
                && (universal(to)
                    || build.placeholders.contains(&to)
                    || build.early.contains(&to)
                    || holders.contains_key(&to));
            if bad {
                errors.push((
                    span,
                    format!(
                        "an elided `&` in a bound is higher-ranked (`for<'x>`): {} cannot be \
                         required to outlive {}",
                        build.describe(p),
                        build.describe(to)
                    ),
                ));
                break;
            }
        }
    }
    let shown: Vec<bool> = (build.locals.iter())
        .map(|&ty| shows_borrows(ctxt, ty))
        .collect();
    let mut out = Solved {
        holds: Vec::new(),
        drop_holds: Vec::new(),
        drop_hidden: FxHashMap::default(),
        live: body
            .blocks
            .iter()
            .map(|block| vec![BitSet::new(loans.len()); block.stmts.len() + 1])
            .collect(),
        escaping: BitSet::new(loans.len()),
        errors: Vec::new(),
        gaps: std::mem::take(&mut build.gaps),
    };
    // The loans whose holders are known, and those holders.
    let mut judged = BitSet::new(loans.len());
    let mut held: Vec<(Local, u32)> = Vec::new();
    let mut dropped: Vec<(Local, u32)> = Vec::new();
    let mut origins: Vec<(Location, u32)> = build.loans.iter().map(|(&l, &r)| (l, r)).collect();
    origins.sort_unstable();
    for (origin, region) in origins {
        let Some(index) = loans.at(origin) else {
            continue;
        };
        let reached = graph.reach(region, &|_| false);
        let mut escapes = false;
        for &(to, _) in &reached {
            if universal(to) {
                escapes = true;
            } else if build.placeholders.contains(&to) {
                let known = &build.known;
                escapes |= graph
                    .reach(region, &|v| known.contains(&(v, to)))
                    .iter()
                    .any(|r| r.0 == to);
            }
        }
        if escapes {
            out.escaping.insert(index);
        }
        let mut holding = FxHashSet::default();
        let mut dropping = FxHashSet::default();
        for (to, _) in &reached {
            holding.extend(holders.get(to).into_iter().flatten().copied());
            dropping.extend(droppers.get(to).into_iter().flatten().copied());
        }
        let holds = |local: Local, loc: Location| {
            live.is_read(local, loc) || (dropping.contains(&local) && live.is_live(local, loc))
        };
        if !escapes {
            judged.insert(index);
            held.extend(holding.iter().map(|&local| (local, index)));
            dropped.extend(dropping.iter().map(|&local| (local, index)));
        }
        let mut stack = vec![Location {
            block: origin.block,
            stmt: origin.stmt + 1,
        }];
        while let Some(loc) = stack.pop() {
            if out.live[loc.block.index()][loc.stmt].contains(index) {
                continue;
            }
            if !escapes && !holding.iter().any(|&local| holds(local, loc)) {
                continue;
            }
            out.live[loc.block.index()][loc.stmt].insert(index);
            if loans.killed(loc, index) {
                continue;
            }
            let ends =
                |old: Local| !(holding.iter()).any(|&local| local != old && holds(local, loc));
            if !escapes && live.renewed(loc).is_some_and(ends) {
                continue;
            }
            if loc.stmt < body.block(loc.block).stmts.len() {
                stack.push(Location {
                    block: loc.block,
                    stmt: loc.stmt + 1,
                });
            } else {
                for block in body.successors(loc.block) {
                    stack.push(Location { block, stmt: 0 });
                }
            }
        }
    }
    // An argument's own borrows go where its regions do: those of a `&` in
    // its type where that `&`'s does, so `v: &[&'a T]` lends its items for
    // `'a`, not for as long as the slice is.
    if closure.is_none() {
        for (index, arg, reference) in loans.of_arguments() {
            let Some(&ty) = build.locals.get(arg.index()) else {
                continue;
            };
            judged.insert(index);
            let mut vars = reference.map_or_else(Vec::new, |(key, to)| {
                let mut vars = ref_vars(tcx, ty, to);
                let named = |v: u32| match key {
                    Key::Named(index) => v == 1 + index,
                    _ => v > build.named,
                };
                if vars.iter().any(|&v| named(v)) {
                    vars.retain(|&v| named(v));
                }
                vars
            });
            if vars.is_empty() {
                vars = vars_of(tcx, ty);
            }
            for v in vars {
                let reached = graph.reach(v, &|_| false);
                for to in std::iter::once(v).chain(reached.iter().map(|r| r.0)) {
                    let holding = holders.get(&to).into_iter().flatten();
                    held.extend(holding.map(|&local| (local, index)));
                    let dropping = droppers.get(&to).into_iter().flatten();
                    dropped.extend(dropping.map(|&local| (local, index)));
                }
            }
        }
    }
    let mut any = BitSet::new(loans.len());
    for index in (0..loans.len() as u32).filter(|&index| !judged.contains(index)) {
        any.insert(index);
    }
    let gather = |shown: &[bool], held: Vec<(Local, u32)>| {
        let mut out: Vec<Option<BitSet>> = (shown.iter())
            .map(|shown| shown.then(|| any.clone()))
            .collect();
        for (local, index) in held {
            if let Some(holds) = &mut out[local.index()] {
                holds.insert(index);
            }
        }
        out
    };
    out.holds = gather(&shown, held);
    for &(local, index) in dropped
        .iter()
        .filter(|(local, _)| !drop_shown[local.index()])
    {
        (out.drop_hidden.entry(local))
            .or_insert_with(|| BitSet::new(loans.len()))
            .insert(index);
    }
    out.drop_holds = gather(&drop_shown, dropped);
    errors.sort_by_key(|e| e.0.lo);
    errors.dedup_by_key(|e| e.0.lo);
    out.errors = errors;
    out
}

/// The regions of the references to a `pointee` in `ty`.
fn ref_vars(tcx: &TyCtxt<'_>, ty: Ty, pointee: Ty) -> Vec<u32> {
    let pointee = erase(tcx, pointee);
    let mut out = Vec::new();
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        if let TyKind::Ref(Region::Infer(region), _, inner) = tcx.kind_ref(ty) {
            if erase(tcx, *inner) == pointee {
                out.push(region.0);
            }
        }
        stack.extend(ty.walk(tcx));
    }
    out
}

/// Whether every borrow a value of `ty` can hold is in a region `ty` names:
/// it has no closure, object of a closure or opaque type, whose borrows only
/// the dataflow follows.
fn shows_borrows(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    let tcx = ctxt.tcx();
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind_ref(ty) {
            TyKind::Bool
            | TyKind::Char
            | TyKind::Int(_)
            | TyKind::Uint(_)
            | TyKind::Float(_)
            | TyKind::Str
            | TyKind::Unit
            | TyKind::Never
            | TyKind::Const(_)
            | TyKind::Slice(_)
            | TyKind::Tuple(_) => {}
            // It stands for a type that names no region of the body.
            TyKind::Param(..) => {}
            // Its length holds nothing.
            TyKind::Array(item, _) => {
                stack.push(*item);
                continue;
            }
            // What is behind `&dyn Trait` borrows no more than the `&` does.
            TyKind::Ref(Region::Infer(_), _, inner) if plain_object(tcx, *inner) => continue,
            TyKind::Ref(Region::Infer(_), ..) => {}
            // What an object owns outlives the region it names.
            TyKind::Dyn(_, _, Region::Infer(_)) if plain_object(tcx, ty) => {
                stack.extend(super::free_parts(tcx, ty));
                continue;
            }
            TyKind::Adt(id, substs) => {
                let named = |arg: &GenericArg| !matches!(arg, GenericArg::Region(region) if !matches!(region, Region::Infer(_)));
                if !substs.0.iter().all(named) || !fields_show(ctxt, *id) {
                    return false;
                }
            }
            _ => return false,
        }
        stack.extend(ty.walk(tcx));
    }
    true
}

/// Whether `ty` is a `dyn` of a trait that is not a closure's.
fn plain_object(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let TyKind::Dyn(refs, ..) = tcx.kind_ref(ty) else {
        return false;
    };
    !refs.iter().any(|reference| {
        let name = tcx.def_name(reference.trait_);
        matches!(name.as_str(), "Fn" | "FnMut" | "FnOnce")
    })
}

/// Whether nothing in the type `def`, at any depth, hides a borrow its type
/// does not name: a closure behind a `dyn` that is not `'static`, or what a
/// `#[stores_args]` method keeps in it (`Scope`).
fn fields_show(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    let tcx = ctxt.tcx();
    ctxt.names_borrows(def, || {
        let mut seen = FxHashSet::from_iter([def]);
        let mut defs = vec![def];
        while let Some(def) = defs.pop() {
            if crate::loans::keeps_args(ctxt, def) {
                return false;
            }
            let fields = ctxt.adt_def(def).into_iter().flat_map(|adt| &adt.variants);
            let mut stack: Vec<Ty> = fields
                .flat_map(|variant| variant.fields.iter().map(|field| field.ty))
                .collect();
            while let Some(ty) = stack.pop() {
                match tcx.kind_ref(ty) {
                    TyKind::Ref(_, _, inner) if plain_object(tcx, *inner) => continue,
                    // It owns what it holds; its trait's arguments are named.
                    TyKind::Dyn(_, _, Region::Static) => {
                        stack.extend(super::free_parts(tcx, ty));
                        continue;
                    }
                    TyKind::Dyn(..) | TyKind::Opaque(..) | TyKind::Closure(..) => {
                        return false;
                    }
                    TyKind::Adt(inner, _) if seen.insert(*inner) => defs.push(*inner),
                    _ => {}
                }
                stack.extend(ty.walk(tcx));
            }
        }
        true
    })
}

/// Whether `def` is a constant or a static.
fn is_value(ctxt: &GlobalCtxt<'_>, def: DefId) -> bool {
    matches!(
        ctxt.pkg().def(def).kind,
        DefKind::Const | DefKind::AssocConst | DefKind::Static
    )
}

/// The declared type `ty` of the constant `owner`: an elided lifetime is `'static`, one of
/// its impl or trait is itself.
fn value_ty(build: &Build<'_, '_>, owner: DefId, ty: Ty) -> Ty {
    let ty = build.ctxt.type_of(owner).unwrap_or(ty);
    map(
        build.ctxt,
        ty,
        Site::Plain,
        false,
        &mut |region| match region {
            Region::Param(index) if index < build.named => infer(1 + index),
            _ => infer(STATIC),
        },
    )
}

/// What `owner` may assume of the lifetimes it and the impl it is in name.
fn assume_header(build: &mut Build<'_, '_>, owner: DefId) {
    let ctxt = build.ctxt;
    let self_outlives = ctxt.declared_self_outlives(owner);
    for (long, short) in ctxt
        .declared_outlives(owner)
        .into_iter()
        .chain(self_outlives)
    {
        build.known.insert((1 + long, 1 + short));
    }
    for long in ctxt.declared_static(owner) {
        build.known.insert((1 + long, STATIC));
    }
    if let Some(parent) = ctxt.pkg().def(owner).parent {
        // A constant has no receiver whose type gives this.
        if is_value(ctxt, owner) && ctxt.pkg().def(parent).kind == DefKind::Impl {
            if let Some(ty) = ctxt.type_of(parent) {
                let ty = build.own(ty);
                build.implied(ty);
            }
        }
        if let Some(header) = ctxt.impl_trait_ref(parent) {
            let ty = build.own(header.self_ty);
            build.implied(ty);
            for ty in header.substs.tys() {
                let ty = build.own(ty);
                build.implied(ty);
            }
        }
    }
}

fn fn_locals(build: &mut Build<'_, '_>, owner: DefId) {
    let body = build.body;
    let ctxt = build.ctxt;
    let tcx = ctxt.tcx();
    let names: Vec<u32> = (1..=build.named).collect();
    let inputs: Vec<Ty> = (1..=body.arg_count)
        .map(|index| body.local(Local(index as u32)).ty)
        .collect();
    let output = body.local(Local::RETURN).ty;
    let receiver = ctxt.fn_sig(owner).is_some_and(|sig| sig.has_self);
    // Callers through the trait know what its signature says.
    build.impl_self = (ctxt.pkg().def(owner).parent)
        .and_then(|parent| Some((ctxt.impl_trait_ref(parent)?.self_ty, parent)))
        .map(|(self_, parent)| (self_, ctxt.lifetimes_above(Some(parent))));
    let (ins, mut out, sources) =
        build.instantiate_from(&inputs, output, receiver, true, &names, true);
    build.impl_self = None;
    let mut opaques = Vec::new();
    opaque_regions(tcx, out, &mut opaques);
    if is_value(ctxt, owner) {
        out = value_ty(build, owner, output);
    }
    if !opaques.is_empty() {
        build.opaque = Some(owner);
        let captured = build.captured(&names, &ins, &sources);
        for &region in &opaques {
            build.known.insert((var(captured[0]), region));
        }
        for source in sources {
            build.known.insert((source, var(captured[0])));
        }
        out = capture(ctxt, owner, out, &captured);
    }
    // The elided regions are the caller's, not placeholders.
    build.placeholders.clear();
    build.universals = build.next;
    // A body may assume its own signature is well-formed.
    let lent = lent_types(ctxt, owner);
    for (index, &ty) in ins.iter().enumerate() {
        if !lent.contains(&index) {
            build.implied(ty);
        }
    }
    // Nobody who reads a constant proves its type for it.
    if !is_value(ctxt, owner) && !lent.contains(&ins.len()) {
        build.implied(out);
    }
    assume_header(build, owner);
    // Each may hold whatever an argument lends.
    for region in opaques {
        for &ty in &ins {
            for long in vars_of(tcx, ty) {
                build.known.insert((long, region));
            }
        }
    }
    let universals = build.universals;
    for v in 1..universals {
        build.known.insert((STATIC, v));
    }
    build.locals.push(out);
    build.locals.extend(ins);
    for index in body.arg_count + 1..body.locals.len() {
        let ty = local_ty(build, Local(index as u32));
        build.locals.push(ty);
    }
}

/// Which types of the signature of `method` (the result comes last) are, in the trait that its
/// impl is for, ones that name an associated type with its own lifetime. `Self::Item<'x>` may be
/// a `&'x T` here, and a caller that knows only the trait does not show `T: 'x`.
fn lent_types(ctxt: &GlobalCtxt<'_>, method: DefId) -> Vec<usize> {
    let (pkg, tcx) = (ctxt.pkg(), ctxt.tcx());
    let data = pkg.def(method);
    let header = data.parent.and_then(|id| ctxt.impl_trait_ref(id));
    let wanted = header.and_then(|header| {
        (pkg.children(header.trait_).iter()).find(|&&item| {
            let other = pkg.def(item);
            other.kind == DefKind::AssocFn && other.name == data.name
        })
    });
    let Some(sig) = wanted.and_then(|&item| ctxt.fn_sig(item)) else {
        return Vec::new();
    };
    let lent = |ty: Ty| {
        any_part(tcx, ty, |part| match tcx.kind_ref(part) {
            TyKind::Projection { trait_, name, .. } => ctxt.item_lifetimes(*trait_, *name) > 0,
            _ => false,
        })
    };
    (sig.inputs.iter().chain([&sig.output]).enumerate())
        .filter_map(|(index, &ty)| lent(ty).then_some(index))
        .collect()
}

/// The regions of a `const` or `static` body, whose value is `'static`.
pub fn check_valued(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    owner: DefId,
    facts: &crate::loans::Closures,
    refused: &crate::Refused,
    sink: &mut shiba_diag::ErrorSink,
) {
    let mut build = Build::new(ctxt, body, &facts.summaries, Some(owner));
    build.refused = Some(refused);
    // With the variables of the type parameters.
    build.universals = build.next;
    for (index, decl) in body.locals.iter().enumerate() {
        let ty = if index == 0 {
            value_ty(&build, owner, decl.ty)
        } else {
            local_ty(&mut build, Local(index as u32))
        };
        build.locals.push(ty);
    }
    assume_header(&mut build, owner);
    for v in 1..build.universals {
        build.known.insert((STATIC, v));
    }
    build.walk();
    build.close();
    build.dump();
    // A constant's borrows are promoted.
    let loans: FxHashSet<u32> = build.loans.values().copied().collect();
    let mut graph = build.solve();
    // A universal named lifetime that must outlive another.
    for from in 1..build.universals {
        for (to, span) in graph.reach(from, &|_| false) {
            if to != from && to < build.universals && !build.known.contains(&(from, to)) {
                sink.emit(shiba_diag::Diagnostic::error(
                    shiba_diag::codes::E0805,
                    span,
                    format!(
                        "lifetime may not live long enough: {} must outlive {}",
                        build.describe(from),
                        build.describe(to)
                    ),
                ));
                break;
            }
        }
    }
    let mut placeholders: Vec<u32> = build.placeholders.iter().copied().collect();
    placeholders.sort_unstable();
    for p in placeholders {
        for (to, span) in graph.reach(p, &|_| false) {
            if to != p
                && !build.known.contains(&(p, to))
                && !loans.contains(&to)
                && (to < build.universals
                    || build.placeholders.contains(&to)
                    || build.early.contains(&to))
            {
                sink.emit(shiba_diag::Diagnostic::error(
                    shiba_diag::codes::E0805,
                    span,
                    format!(
                        "an elided `&` in a bound is higher-ranked (`for<'x>`): {} cannot be \
                         required to outlive {}",
                        build.describe(p),
                        build.describe(to)
                    ),
                ));
                break;
            }
        }
    }
    // A span the checker could not relate is an error, not a pass. This
    // build and `loans::check`'s are not the same one, so each reports what it
    // found; the driver drops a report both of them make.
    for diag in crate::regions::gap_diagnostics(build.tcx(), std::mem::take(&mut build.gaps)) {
        sink.emit(diag);
    }
}

/// Whether the type of the impl `id` has its trait's supertraits, its trait's
/// parameters their bounds, and its associated types and its methods' `impl
/// Trait`s theirs, at the lifetimes the impl gives them. A body with a
/// `T: Sub` or a `&dyn Sub` takes them as given.
pub fn check_impl(ctxt: &GlobalCtxt<'_>, id: DefId, sink: &mut shiba_diag::ErrorSink) {
    let Some(header) = ctxt.impl_trait_ref(id) else {
        return;
    };
    if header.self_ty.has_error(ctxt.tcx()) {
        return;
    }
    if ctxt.lang_name(header.trait_) == Some("Drop") {
        super::drop_impl::check(ctxt, id, header.self_ty, sink);
        return;
    }
    let pkg = ctxt.pkg();
    let own_where = shiba_typeck::trait_where(ctxt, header.trait_);
    let asks = |def: DefId| !ctxt.predicates_of(def).is_empty();
    let children = pkg.children(header.trait_);
    let of_kind = |kind: shiba_hir::DefKind| {
        (children.iter().copied()).filter(move |&item| pkg.def(item).kind == kind)
    };
    let types: Vec<DefId> = of_kind(shiba_hir::DefKind::AssocType)
        .filter(|&item| shiba_hir::opaque_assoc_method(pkg.def(item).name).is_none())
        .filter(|&item| asks(item))
        .collect();
    if asks(header.trait_) || !own_where.is_empty() || !types.is_empty() {
        let clean = check_header(ctxt, id, id, sink, |build, own| {
            let substs = shiba_typeck::bound_substs(ctxt, own);
            // `type Item<'x>` meets its bounds for any `'x`.
            let given: Vec<_> = (types.iter())
                .map(|&item| build.lifetimes_given(id, own, item))
                .collect();
            build.universals = build.next;
            for wanted in &own_where {
                build.prove(wanted, &substs, 0);
            }
            // `type Item: Get<&'static str>` asks it of the impl's `type Item`.
            for (&item, given) in types.iter().zip(given) {
                build.given = given;
                for wanted in ctxt.predicates_of(item) {
                    build.prove(wanted, &substs, 0);
                }
                build.bound_items(item, &substs);
            }
            build.given = None;
            for bound in shiba_typeck::elaborate(ctxt, vec![own.clone()]) {
                // `Fn` has its own supertraits.
                if super::ty::is_fn_trait(ctxt, bound.trait_) {
                    continue;
                }
                let substs = shiba_typeck::bound_substs(ctxt, &bound);
                for wanted in ctxt.predicates_of(bound.trait_) {
                    // Typeck reports a missing `'static` (E0748).
                    if ctxt.lang_name(wanted.trait_) != Some("Static") {
                        build.prove(wanted, &substs, 0);
                    }
                }
                build.bound_items(bound.trait_, &substs);
            }
        });
        if !clean {
            return;
        }
    }
    for method in of_kind(shiba_hir::DefKind::AssocFn) {
        let name = pkg.def(method).name;
        let hidden = of_kind(shiba_hir::DefKind::AssocType)
            .find(|&item| shiba_hir::opaque_assoc_method(pkg.def(item).name) == Some(name));
        // A default is held to the bound where the trait writes it.
        let own = (pkg.children(id).iter().copied()).find(|&item| {
            let data = pkg.def(item);
            data.kind == shiba_hir::DefKind::AssocFn && data.name == name
        });
        let Some(item) = own else { continue };
        if !hidden.map_or(ctxt.returns_opaque(method), asks) {
            continue;
        }
        let clean = check_header(ctxt, id, item, sink, |build, own| {
            build.method_result(id, own, hidden, method, item);
        });
        if !clean {
            return;
        }
    }
}

/// `demand` of the header of the impl `id`, in the scope of `owner`: the impl or
/// a method of it. Whether it holds.
fn check_header<'pkg>(
    ctxt: &GlobalCtxt<'pkg>,
    id: DefId,
    owner: DefId,
    sink: &mut shiba_diag::ErrorSink,
    demand: impl Fn(&mut Build<'_, 'pkg>, &TraitRef),
) -> bool {
    // What the bounds give further on is a lot in some programs, and few need it.
    let (faults, missed) = header_faults(ctxt, id, owner, false, &demand);
    if faults.is_empty() && !missed {
        return true;
    }
    let (faults, _) = header_faults(ctxt, id, owner, true, &demand);
    let clean = faults.is_empty();
    for fault in faults {
        sink.emit(fault);
    }
    clean
}

/// Why `demand` does not hold, and `Build::missed`; `deep` as in `Build`.
fn header_faults<'pkg>(
    ctxt: &GlobalCtxt<'pkg>,
    id: DefId,
    owner: DefId,
    deep: bool,
    demand: &impl Fn(&mut Build<'_, 'pkg>, &TraitRef),
) -> (Vec<shiba_diag::Diagnostic>, bool) {
    let Some(header) = ctxt.impl_trait_ref(id) else {
        return (Vec::new(), false);
    };
    faults_of(ctxt, header, id, owner, deep, demand)
}

/// [`header_faults`] of the header `header`, whose own bounds `id` declares.
pub(super) fn faults_of<'pkg>(
    ctxt: &GlobalCtxt<'pkg>,
    header: &TraitRef,
    id: DefId,
    owner: DefId,
    deep: bool,
    demand: &impl Fn(&mut Build<'_, 'pkg>, &TraitRef),
) -> (Vec<shiba_diag::Diagnostic>, bool) {
    let span = match ctxt.pkg().item(id) {
        Some(shiba_hir::ItemKind::Impl(def)) if owner == id => def.self_ty.span,
        _ => ctxt.pkg().def(owner).span,
    };
    let body = Body {
        locals: Vec::new(),
        blocks: Vec::new(),
        arg_count: 0,
        span,
        guard_views: Box::default(),
        fake_borrows: Box::default(),
        deaths: Box::default(),
        annotated: Vec::new(),
        unwind: Vec::new(),
        promoted: Vec::new(),
        written: None,
    };
    let summaries = Summaries::default();
    let mut build = Build::new(ctxt, &body, &summaries, Some(owner));
    build.of_impl = true;
    build.deep = deep;
    // The header with this check's regions: an elided one is any lifetime,
    // the same in the type and in the supertraits.
    let own = TraitRef {
        trait_: header.trait_,
        self_ty: build.own(header.self_ty),
        substs: Substs(
            (header.substs.0.iter())
                .map(|arg| match *arg {
                    GenericArg::Ty(ty) => GenericArg::Ty(build.own(ty)),
                    GenericArg::Region(region) => GenericArg::Region(build.own_region(region)),
                })
                .collect(),
        ),
    };
    for any in 1 + build.named..build.next {
        if !build.param_names.contains_key(&any) {
            let what = "an elided lifetime of this impl".to_string();
            build.region_names.insert(any, what);
        }
    }
    build.universals = build.next;
    build.implied(own.self_ty);
    for ty in own.substs.tys() {
        build.implied(ty);
    }
    for (long, short) in
        (ctxt.declared_outlives(owner).into_iter()).chain(ctxt.declared_self_outlives(id))
    {
        build.known.insert((1 + long, 1 + short));
    }
    for long in ctxt.declared_static(owner) {
        build.known.insert((1 + long, STATIC));
    }
    build.assume_env(shiba_typeck::param_env(ctxt, owner));
    demand(&mut build, &own);
    for v in 1..build.universals {
        build.known.insert((STATIC, v));
    }
    build.close();
    let mut graph = build.solve();
    let name = ctxt.tcx().def_name(header.trait_);
    let missed = build.missed;
    let fault = |message: String| {
        let note = format!(
            "`{name}` names these lifetimes in a supertrait or in a bound of a \
             parameter, an associated type or an `impl Trait`"
        );
        let faults = vec![
            shiba_diag::Diagnostic::error(shiba_diag::codes::E0805, span, message)
                .with_extra("note", note),
        ];
        (faults, missed)
    };
    for from in 1..build.universals {
        for (to, span) in graph.reach(from, &|_| false) {
            if to != from && to < build.universals && !build.known.contains(&(from, to)) {
                return fault(build.too_short(from, to, span));
            }
        }
    }
    let mut placeholders: Vec<u32> = build.placeholders.iter().copied().collect();
    placeholders.sort_unstable();
    for p in placeholders {
        for (to, _) in graph.reach(p, &|_| false) {
            let any = to < build.universals || build.placeholders.contains(&to);
            if to != p && any && !build.known.contains(&(p, to)) {
                return fault(
                    "an elided `&` in a bound is any lifetime, and this type \
                     implements it only for some"
                        .to_string(),
                );
            }
        }
    }
    let gaps = crate::regions::gap_diagnostics(build.tcx(), std::mem::take(&mut build.gaps));
    (gaps, missed)
}
