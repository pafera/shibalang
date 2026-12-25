//! Solving one body's constraints: what must outlive what, which loans
//! escape, and where each loan is live.

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_hir::DefId;
use shiba_sir::{Body, Local};
use shiba_span::Span;
use shiba_typeck::GlobalCtxt;
use shiba_types::{GenericArg, Region, Ty, TyCtxt, TyKind};

use super::closure::{closure_build, local_ty};
use super::ty::{capture, erase, map, vars_of, Site, Summaries};
use super::{infer, opaque_regions, var};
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
            for (to, span) in graph.reach(from, &|_| false) {
                if universal(to) && to != from && !build.known.contains(&(from, to)) {
                    errors.push((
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
    }
    // A closure's env reference: its call may be short.
    if closure.is_some() && matches!(tcx.kind(build.locals[1]), TyKind::Ref(..)) {
        let env = build.universals - 1;
        for (to, span) in graph.reach(env, &|_| false) {
            if universal(to) && to != env && !build.known.contains(&(env, to)) {
                errors.push((
                    span,
                    format!(
                        "captured variable cannot escape: the closure's environment `'?{env}` must outlive `{}`",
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
        for (to, _) in &reached {
            holding.extend(holders.get(to).into_iter().flatten().copied());
        }
        if !escapes {
            judged.insert(index);
            held.extend(holding.iter().map(|&local| (local, index)));
        }
        let mut stack = vec![Location {
            block: origin.block,
            stmt: origin.stmt + 1,
        }];
        while let Some(loc) = stack.pop() {
            if out.live[loc.block.index()][loc.stmt].contains(index) {
                continue;
            }
            if !escapes && !holding.iter().any(|&local| live.is_live(local, loc)) {
                continue;
            }
            out.live[loc.block.index()][loc.stmt].insert(index);
            if loans.killed(loc, index) {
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
                }
            }
        }
    }
    let mut any = BitSet::new(loans.len());
    for index in (0..loans.len() as u32).filter(|&index| !judged.contains(index)) {
        any.insert(index);
    }
    out.holds = (shown.iter())
        .map(|shown| shown.then(|| any.clone()))
        .collect();
    for (local, index) in held {
        if let Some(holds) = &mut out.holds[local.index()] {
            holds.insert(index);
        }
    }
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
    let (ins, mut out, sources) = build.instantiate_from(&inputs, output, receiver, true, &names);
    let mut opaques = Vec::new();
    opaque_regions(tcx, out, &mut opaques);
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
    for &ty in &ins {
        build.implied(ty);
    }
    build.implied(out);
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
        if let Some(header) = ctxt.impl_trait_ref(parent) {
            let ty = build.own(header.self_ty);
            build.implied(ty);
            for ty in header.substs.tys() {
                let ty = build.own(ty);
                build.implied(ty);
            }
        }
    }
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

/// The regions of a `const` or `static` body, whose value is `'static`.
pub fn check_valued(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    owner: DefId,
    facts: &crate::loans::Closures,
    sink: &mut shiba_diag::ErrorSink,
) {
    let mut build = Build::new(ctxt, body, &facts.summaries, Some(owner));
    for (index, decl) in body.locals.iter().enumerate() {
        let ty = if index == 0 {
            map(
                ctxt,
                ctxt.type_of(owner).unwrap_or(decl.ty),
                Site::Plain,
                false,
                &mut |_| infer(STATIC),
            )
        } else {
            local_ty(&mut build, Local(index as u32))
        };
        build.locals.push(ty);
    }
    build.walk();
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
                && (to == STATIC || build.placeholders.contains(&to) || build.early.contains(&to))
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
    for diag in crate::regions::gap_diagnostics(std::mem::take(&mut build.gaps)) {
        sink.emit(diag);
    }
}
