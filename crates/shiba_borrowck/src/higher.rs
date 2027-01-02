//! An elided lifetime in a bound is higher-ranked, as in Rust:
//! `T: From<&str>` is `for<'x> T: From<&'x str>` and `F: Fn(&str) -> T` is
//! `for<'x> F: Fn(&'x str) -> T`. The callee's body takes a `T` to hold
//! nothing of `'x` (`call_flow`); a caller must not pick one that does.

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_hir::{DefId, DefKind};
use shiba_sir::{
    AggKind, BlockId, Body, ConstKind, Local, Operand, Place, Proj, Rvalue, Stmt, Terminator,
};
use shiba_span::Span;
use shiba_typeck::GlobalCtxt;
use shiba_types::{Folder, GenericArg, Region, Substs, TraitRef, Ty, TyCtxt, TyKind};

use crate::dataflow::Location;

/// Each function item `body` names (called, reified to a `fn` pointer or
/// passed as a value), with the bounds of it and the items above it, and
/// its arguments for them.
fn calls<'a>(
    body: &'a Body,
    ctxt: &'a GlobalCtxt<'_>,
) -> impl Iterator<Item = (Location, &'a TraitRef, &'a Substs)> + 'a {
    let mut items: Vec<(Location, DefId, &'a Substs)> = Vec::new();
    for block in body.reverse_postorder() {
        let data = body.block(block);
        let mut note = |loc: Location, operand: &'a Operand| {
            if let Operand::Const(constant) = operand {
                if let ConstKind::FnItem(def, substs) = &constant.kind {
                    items.push((loc, *def, substs));
                }
            }
        };
        for (stmt, statement) in data.stmts.iter().enumerate() {
            let Stmt::Assign(_, rvalue) = statement else {
                continue;
            };
            let loc = Location { block, stmt };
            match rvalue {
                Rvalue::Use(operand)
                | Rvalue::Cast(_, operand, _)
                | Rvalue::Repeat(operand, _)
                | Rvalue::UnOp(_, operand) => note(loc, operand),
                Rvalue::Aggregate(_, operands) => {
                    for operand in operands {
                        note(loc, operand);
                    }
                }
                Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
                    note(loc, left);
                    note(loc, right);
                }
                _ => {}
            }
        }
        if let Terminator::Call { func, args, .. } = &data.term {
            let loc = Location::terminator(body, block);
            for operand in std::iter::once(func).chain(args) {
                note(loc, operand);
            }
        }
    }
    items.into_iter().flat_map(move |(loc, def, substs)| {
        std::iter::successors(Some(def), |&id| ctxt.pkg().scope_parent(id))
            .flat_map(|id| ctxt.predicates_of(id))
            .map(move |bound| (loc, bound, substs))
    })
}

/// What a value of `ty` is called as: through references and boxes.
fn peel(tcx: &TyCtxt<'_>, mut ty: Ty) -> Ty {
    loop {
        ty = match tcx.kind(ty) {
            TyKind::Ref(_, _, inner) => inner,
            TyKind::Adt(id, substs) if tcx.def_name(id).as_str() == "Box" => match substs.ty(0) {
                Some(inner) => inner,
                None => return ty,
            },
            _ => return ty,
        };
    }
}

fn is_fn_trait(ctxt: &GlobalCtxt<'_>, trait_: DefId) -> bool {
    matches!(ctxt.lang_name(trait_), Some("Fn" | "FnMut" | "FnOnce"))
}

/// Whether `ty` has an elided lifetime: a `&` or a type's argument.
fn elides(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Ref(Region::Erased, _, _) => return true,
            TyKind::Adt(_, substs) if substs.0.contains(&GenericArg::Region(Region::Erased)) => {
                return true
            }
            TyKind::FnPtr(..) | TyKind::FnDef(..) | TyKind::Dyn(..) => continue,
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// Whether a value of `ty` holds a borrow of its own: a reference (even
/// `'static`, which is not every `'x` either) or a type's lifetime argument.
fn borrows(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind(ty) {
            TyKind::Ref(..) => return true,
            TyKind::Adt(_, substs)
                if substs
                    .0
                    .iter()
                    .any(|arg| matches!(arg, GenericArg::Region(_))) =>
            {
                return true
            }
            TyKind::FnPtr(..) | TyKind::FnDef(..) | TyKind::Dyn(..) => continue,
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    false
}

/// The inputs of an `Fn`-family bound that elides a lifetime in them while
/// its result names none, which may then hold no borrow of an argument.
fn hr_inputs(ctxt: &GlobalCtxt<'_>, bound: &TraitRef) -> Option<Vec<Ty>> {
    let tcx = ctxt.tcx();
    if !is_fn_trait(ctxt, bound.trait_) {
        return None;
    }
    let mut tys = bound.substs.tys();
    let (args, output) = (tys.next()?, tys.next()?);
    let inputs = match tcx.kind(args) {
        TyKind::Tuple(items) => items,
        TyKind::Unit => Vec::new(),
        _ => vec![args],
    };
    let opaque = {
        let mut stack = vec![output];
        let mut found = false;
        while let Some(ty) = stack.pop() {
            found |= matches!(tcx.kind_ref(ty), TyKind::Opaque(..));
            stack.extend(ty.walk(tcx));
        }
        found
    };
    (inputs.iter().any(|&ty| elides(tcx, ty))
        && !elides(tcx, output)
        && !opaque
        && crate::loans::may_borrow(tcx, output))
    .then_some(inputs)
}

/// Per closure the bodies pass for a higher-ranked `Fn` bound, its
/// parameter types as each such bound declares them.
pub fn hr_closures<'a>(
    ctxt: &GlobalCtxt<'_>,
    bodies: impl Iterator<Item = &'a Body>,
) -> FxHashMap<DefId, Vec<Vec<Ty>>> {
    let tcx = ctxt.tcx();
    let mut out = FxHashMap::default();
    for body in bodies {
        for (_, bound, substs) in calls(body, ctxt) {
            let Some(inputs) = hr_inputs(ctxt, bound) else {
                continue;
            };
            if let TyKind::Closure(def, _) = tcx.kind(peel(tcx, substs.subst(tcx, bound.self_ty))) {
                let all: &mut Vec<Vec<Ty>> = out.entry(def).or_default();
                if !all.contains(&inputs) {
                    all.push(inputs);
                }
            }
        }
    }
    out
}

/// Each call whose arguments for a bound's type parameters are tied
/// to a lifetime the bound elides.
pub(crate) fn check_calls(body: &Body, ctxt: &GlobalCtxt<'_>, sink: &mut ErrorSink) {
    let tcx = ctxt.tcx();
    for (loc, bound, substs) in calls(body, ctxt) {
        let self_ty = substs.subst(tcx, bound.self_ty);
        let tied = if is_fn_trait(ctxt, bound.trait_) {
            hr_inputs(ctxt, bound).is_some_and(|inputs| {
                let output = bound.substs.tys().nth(1).map(|ty| substs.subst(tcx, ty));
                fn_tied(ctxt, &inputs, output, self_ty)
            })
        } else {
            bound.substs.tys().any(|ty| elides(tcx, ty))
                && borrows(tcx, self_ty)
                && impl_tied(ctxt, bound, substs, self_ty)
        };
        if !tied {
            continue;
        }
        let name = tcx.def_name(bound.trait_);
        let diag = Diagnostic::error(
            codes::E0805,
            loc.span(body),
            format!("implementation of `{name}` is not general enough"),
        )
        .with_label(format!(
            "`{}` must implement `{}` for every lifetime the bound elides, but it holds a borrow tied to one",
            self_ty.display(tcx),
            bound.display(tcx)
        ))
        .with_extra(
            "note",
            if is_fn_trait(ctxt, bound.trait_) {
                "an elided `&` in a bound is higher-ranked (`F: Fn(&str) -> T` is `for<'x> F: Fn(&'x str) -> T`): the result cannot borrow the argument"
            } else {
                "an elided `&` in a bound is higher-ranked (`T: From<&str>` is `for<'x> T: From<&'x str>`): use an owned type, or name the lifetime in the bound"
            },
        );
        sink.emit(diag);
    }
}

/// `have` with an error type for each innermost part that is `wrong` for `want`.
fn blank(tcx: &TyCtxt, want: Ty, have: Ty, wrong: &dyn Fn(Ty, Ty) -> bool) -> Ty {
    if !wrong(want, have) {
        return have;
    }
    let part = |want: Ty, have: Ty| blank(tcx, want, have, wrong);
    let out = match (tcx.kind(want), tcx.kind(have)) {
        (TyKind::Tuple(wants), TyKind::Tuple(haves)) => TyKind::Tuple(
            wants
                .iter()
                .zip(&haves)
                .map(|(&w, &h)| part(w, h))
                .collect(),
        ),
        (TyKind::Adt(a, wants), TyKind::Adt(b, haves)) if a == b => {
            let args = wants.0.iter().zip(&haves.0).map(|(w, h)| match (w, h) {
                (GenericArg::Ty(w), GenericArg::Ty(h)) => GenericArg::Ty(part(*w, *h)),
                _ => *h,
            });
            TyKind::Adt(b, Substs(args.collect()))
        }
        (TyKind::Ref(_, _, w), TyKind::Ref(region, m, h)) => TyKind::Ref(region, m, part(w, h)),
        (TyKind::Array(w, _) | TyKind::Slice(w), TyKind::Array(h, len)) => {
            TyKind::Array(part(w, h), len)
        }
        (TyKind::Slice(w), TyKind::Slice(h)) => TyKind::Slice(part(w, h)),
        _ => TyKind::Error,
    };
    let out = tcx.intern(out);
    // Wrong only as a whole.
    if out == have {
        return tcx.intern(TyKind::Error);
    }
    out
}

/// What [`check_fn_types`] refused: the type of an operand, with an error type
/// for each part that is wrong. By the assignment or call, and which field or
/// argument it is there. The check that comes after it looks at the rest.
#[derive(Default)]
pub struct Refused(FxHashMap<(Location, usize), Ty>);

impl Refused {
    /// `ty`, the type of the operand `index` at `loc` with regions of its own,
    /// without what was refused there.
    pub(crate) fn rest(&self, tcx: &TyCtxt, loc: Location, index: usize, ty: Ty) -> Ty {
        match self.0.get(&(loc, index)) {
            Some(&blanked) => copy_errors(tcx, blanked, ty),
            None => ty,
        }
    }
}

/// `ty` with an error type where `blanked`, the same type up to lifetimes, has one.
fn copy_errors(tcx: &TyCtxt, blanked: Ty, ty: Ty) -> Ty {
    let part = |blanked: Ty, ty: Ty| copy_errors(tcx, blanked, ty);
    let out = match (tcx.kind(blanked), tcx.kind(ty)) {
        (TyKind::Error, _) => TyKind::Error,
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
            TyKind::Tuple(xs.iter().zip(&ys).map(|(&x, &y)| part(x, y)).collect())
        }
        (TyKind::Adt(a, xs), TyKind::Adt(b, ys)) if a == b => {
            let args = xs.0.iter().zip(&ys.0).map(|(x, y)| match (x, y) {
                (GenericArg::Ty(x), GenericArg::Ty(y)) => GenericArg::Ty(part(*x, *y)),
                _ => *y,
            });
            TyKind::Adt(b, Substs(args.collect()))
        }
        (TyKind::Ref(_, _, x), TyKind::Ref(region, m, y)) => TyKind::Ref(region, m, part(x, y)),
        (TyKind::Array(x, _), TyKind::Array(y, len)) => TyKind::Array(part(x, y), len),
        (TyKind::Slice(x), TyKind::Slice(y)) => TyKind::Slice(part(x, y)),
        _ => return ty,
    };
    tcx.intern(out)
}

/// The result of `body` and the temporaries that it is made of.
fn given_back(body: &Body) -> FxHashSet<Local> {
    let mut found = FxHashSet::from_iter([Local::RETURN]);
    let mut stack = vec![Local::RETURN];
    let mut parts: FxHashMap<Local, Vec<Local>> = FxHashMap::default();
    let mut made_of = |dest: Local, operand: &Operand| {
        if let Operand::Copy(place) | Operand::Move(place) = operand {
            if body.local(place.local).name.is_none() {
                parts.entry(dest).or_default().push(place.local);
            }
        }
    };
    for block in &body.blocks {
        for stmt in &block.stmts {
            match stmt {
                Stmt::Assign(to, Rvalue::Use(from) | Rvalue::Cast(_, from, _)) => {
                    made_of(to.local, from);
                }
                Stmt::Assign(to, Rvalue::Aggregate(_, operands)) => {
                    for from in operands {
                        made_of(to.local, from);
                    }
                }
                _ => {}
            }
        }
        if let Terminator::Call { dest, args, .. } = &block.term {
            for from in args {
                made_of(dest.local, from);
            }
        }
    }
    while let Some(local) = stack.pop() {
        for &part in parts.get(&local).into_iter().flatten() {
            if found.insert(part) {
                stack.push(part);
            }
        }
    }
    found
}

/// The locals that get the result of a call, or a copy of one.
fn of_calls(body: &Body) -> FxHashSet<Local> {
    let mut found = FxHashSet::default();
    let mut copies: Vec<(Local, Local)> = Vec::new();
    for block in &body.blocks {
        if let Terminator::Call { dest, .. } = &block.term {
            found.insert(dest.local);
        }
        for stmt in &block.stmts {
            if let Stmt::Assign(to, Rvalue::Use(Operand::Copy(from) | Operand::Move(from))) = stmt {
                copies.push((from.local, to.local));
            }
        }
    }
    let mut grew = !found.is_empty() && !copies.is_empty();
    while grew {
        grew = false;
        for &(from, to) in &copies {
            grew |= found.contains(&from) && found.insert(to);
        }
    }
    // Those of the signature have their names from it.
    found.retain(|local| local.0 > body.arg_count as u32);
    found
}

/// Takes each lifetime's name for one that is not known here. In the type of a call's result it is
/// the callee's, which says nothing of the body's own: the regions of the body tell which it is.
/// Not `Erased`, which in a `fn` type is one that its callers choose.
struct Unknown;

impl Folder for Unknown {
    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        match region {
            Region::Param(index) => shiba_typeck::unknown_region(index),
            _ => region,
        }
    }
}

/// Takes a `HERE` in a callable type for one that the regions of the body tell, as the value
/// has it: not in a further callable, which has it from each of its calls.
struct Known<'a, 'pkg>(&'a GlobalCtxt<'pkg>, u32);

impl Folder for Known<'_, '_> {
    fn fold_ty(&mut self, tcx: &TyCtxt, ty: Ty) -> Ty {
        let calls = match tcx.kind_ref(ty) {
            TyKind::FnPtr(..) => true,
            TyKind::Dyn(refs, ..) => refs.iter().any(|one| is_fn_trait(self.0, one.trait_)),
            _ => false,
        };
        self.1 += u32::from(calls);
        let out = shiba_types::fold_ty(self, tcx, ty);
        self.1 -= u32::from(calls);
        out
    }

    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        match region {
            Region::HERE if self.1 < 2 => Region::UNNAMED,
            _ => region,
        }
    }
}

/// Those that are not known, for a message.
struct Shown;

impl Folder for Shown {
    fn fold_region(&mut self, _tcx: &TyCtxt, region: Region) -> Region {
        match region {
            Region::Infer(_) => Region::UNNAMED,
            _ => region,
        }
    }
}

/// Each value of a `fn` type that promises more than the callable it
/// is made from does (typeck equates the two up to lifetimes).
pub fn check_fn_types(
    body: &Body,
    ctxt: &GlobalCtxt<'_>,
    owner: Option<DefId>,
    facts: &crate::Closures,
    sink: &mut ErrorSink,
) -> Refused {
    // A reified item's type is the pointer's, which names the item's lifetimes.
    let item = |operand: &Operand| {
        let Operand::Const(constant) = operand else {
            return None;
        };
        let ConstKind::FnItem(def, substs) = &constant.kind else {
            return None;
        };
        Some(ctxt.tcx().intern(match ctxt.pkg().def(*def).kind {
            DefKind::Closure => TyKind::Closure(*def, substs.clone()),
            _ => TyKind::FnDef(*def, substs.clone()),
        }))
    };
    let mut items: FxHashMap<Local, Option<Ty>> = FxHashMap::default();
    // How often each temporary is written, and where last.
    let mut writes: FxHashMap<Local, (u32, Span)> = FxHashMap::default();
    // The elements of each temporary that is a tuple or a struct.
    let mut built: FxHashMap<Local, (&AggKind, &[Operand])> = FxHashMap::default();
    // What each temporary is a copy of.
    let mut copied: FxHashMap<Local, &Operand> = FxHashMap::default();
    for (index, block) in body.blocks.iter().enumerate() {
        let id = BlockId(index as u32);
        let mut write = |local: Local, loc: Location| {
            if body.local(local).name.is_none() {
                let (count, _) = writes.get(&local).copied().unwrap_or((0, loc.span(body)));
                writes.insert(local, (count + 1, loc.span(body)));
            }
        };
        for (stmt, statement) in block.stmts.iter().enumerate() {
            if let Stmt::Assign(dest, rvalue) = statement {
                write(dest.local, Location { block: id, stmt });
                let found = match rvalue {
                    Rvalue::Use(operand) | Rvalue::Cast(_, operand, _) => item(operand),
                    _ => None,
                };
                let first = !items.contains_key(&dest.local) && dest.proj.is_empty();
                let temp = body.local(dest.local).name.is_none();
                items.insert(dest.local, found.filter(|_| first && temp));
                if let Rvalue::Use(operand @ (Operand::Copy(_) | Operand::Move(_))) = rvalue {
                    copied.insert(dest.local, operand);
                }
                if let Rvalue::Aggregate(kind @ (AggKind::Tuple | AggKind::Adt(..)), operands) =
                    rvalue
                {
                    built.insert(dest.local, (kind, operands));
                }
            }
        }
        if let Terminator::Call { dest, .. } = &block.term {
            write(dest.local, Location::terminator(body, id));
        }
    }
    // Where a temporary that is written once gets its value.
    let made_at = |temp: Local| {
        writes
            .get(&temp)
            .filter(|(n, _)| *n == 1)
            .map(|(_, at)| *at)
    };
    let wrong = |want: Ty, have: Ty| {
        (has_fn_ptr(ctxt.tcx(), want) || shiba_typeck::has_here(ctxt.tcx(), want))
            && (shiba_typeck::strengthens(ctxt, owner, want, have)
                || facts.leaks_as(ctxt.tcx(), want, have))
    };
    // What a closure gives back may be in any variable first, one of an outer closure too.
    let in_closure = owner.is_some_and(|id| ctxt.pkg().def(id).kind == shiba_hir::DefKind::Closure);
    // One that is refused where it is put in a temporary is told of there. The
    // temporary then has its own type.
    for (local, found) in &mut items {
        *found = found.filter(|&item| {
            let ty = body.local(*local).ty;
            let known = || Known(ctxt, 0).fold_ty(ctxt.tcx(), ty);
            !wrong(if in_closure { ty } else { known() }, item)
        });
    }
    let of_call = of_calls(body);
    let returned = given_back(body);
    let ty_of = |operand: &Operand| match operand {
        Operand::Copy(place) | Operand::Move(place) => items
            .get(&place.local)
            .copied()
            .flatten()
            .filter(|_| place.proj.is_empty())
            .unwrap_or_else(|| {
                let ty = Known(ctxt, 0).fold_ty(ctxt.tcx(), place.ty(body, ctxt));
                if of_call.contains(&place.local) {
                    return Unknown.fold_ty(ctxt.tcx(), ty);
                }
                ty
            }),
        Operand::Const(constant) => item(operand).unwrap_or(constant.ty),
    };
    let tcx = ctxt.tcx();
    // The temporary an operand is, or reads a constant through.
    let temp_of = |operand: &Operand| match operand {
        Operand::Copy(place) | Operand::Move(place) => Some(place.local).filter(|&local| {
            matches!(place.proj[..], [] | [Proj::Deref]) && body.local(local).name.is_none()
        }),
        Operand::Const(_) => None,
    };
    // Where an element or argument of what is at `whole` stands.
    let place_of = |operand: &Operand, whole: Span| {
        let mut temp = temp_of(operand);
        // A copy may have been made elsewhere: ask what it is a copy of. Copies
        // in a loop may have no first one.
        for _ in 0..=copied.len() {
            match temp
                .filter(|&temp| made_at(temp).is_some())
                .and_then(|temp| copied.get(&temp))
            {
                Some(from) => temp = temp_of(from),
                None => break,
            }
        }
        temp.and_then(made_at)
            .filter(|at| at.file == whole.file && whole.lo <= at.lo && at.hi <= whole.hi)
            .unwrap_or(whole)
    };
    // The faults of an `operand` that is not the `want` it stands for: each
    // element of a tuple or struct that is wrong, or the whole when none is by
    // itself.
    let blame = |want: Ty, operand: &Operand, span: Span| {
        let mut faults = Vec::new();
        let mut open = vec![(want, operand.clone(), span)];
        while let Some((want, operand, span)) = open.pop() {
            let have = ty_of(&operand);
            let before = open.len();
            let temp = temp_of(&operand).filter(|&temp| made_at(temp).is_some());
            if let Some((kind, operands)) = temp.and_then(|temp| built.get(&temp)) {
                let fields = crate::loans::aggregate_fields(ctxt, kind, want);
                // The first comes off the stack first.
                for (index, element) in operands.iter().enumerate().rev() {
                    if let Some(want) = fields(index).filter(|&want| wrong(want, ty_of(element))) {
                        open.push((want, element.clone(), place_of(element, span)));
                    }
                }
            }
            if open.len() == before {
                faults.push((span, want, have));
            }
        }
        faults
    };
    let mut reported: Vec<(Span, Ty, Ty)> = Vec::new();
    let mut refused = Refused::default();
    let mut check = |loc: Location,
                     index: usize,
                     want: Ty,
                     operand: &Operand,
                     into: Option<&Place>,
                     given_back: bool| {
        // What the body gives back is for a caller, who has its own.
        let want = if given_back || in_closure {
            want
        } else {
            Known(ctxt, 0).fold_ty(tcx, want)
        };
        let have = ty_of(operand);
        if !wrong(want, have) {
            return;
        }
        refused
            .0
            .insert((loc, index), blank(tcx, want, have, &wrong));
        let mut span = loc.span(body);
        // An element or argument, inside the whole.
        if into.is_none() {
            span = place_of(operand, span);
        }
        for (span, want, have) in blame(want, operand, span) {
            // Two parts of one value may have only its place.
            if reported.contains(&(span, want, have)) {
                continue;
            }
            reported.push((span, want, have));
            let diag = Diagnostic::error(
                codes::E0805,
                span,
                format!(
                    "lifetime may not live long enough: `{}` promises more than `{}` does",
                    want.display(tcx),
                    Shown.fold_ty(tcx, have).display(tcx)
                ),
            )
            .with_label(
                "it must take every argument the `fn` type does, and its result must last as \
                     long",
            );
            sink.emit(diag);
        }
    };
    for block in body.reverse_postorder() {
        let data = body.block(block);
        for (stmt, statement) in data.stmts.iter().enumerate() {
            let Stmt::Assign(dest, rvalue) = statement else {
                continue;
            };
            let loc = Location { block, stmt };
            let back = returned.contains(&dest.local);
            match rvalue {
                Rvalue::Use(operand) => {
                    check(loc, 0, dest.ty(body, ctxt), operand, Some(dest), back);
                }
                Rvalue::Cast(_, operand, want) => check(loc, 0, *want, operand, Some(dest), back),
                Rvalue::Aggregate(kind, operands) => {
                    let fields = crate::loans::aggregate_fields(ctxt, kind, dest.ty(body, ctxt));
                    // An array literal's first element is a coercion
                    // site — rustc coerces only it, so a `for<'x>` pointer may
                    // narrow to the instance there. Every later element must
                    // already have the element type, which typeck's `array`
                    // now enforces, so only those are checked here.
                    let skip = usize::from(matches!(kind, AggKind::Array));
                    for (index, operand) in operands.iter().enumerate().skip(skip) {
                        if let Some(want) = fields(index) {
                            check(loc, index, want, operand, None, back);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Terminator::Call {
            func, args, dest, ..
        } = &data.term
        {
            let Some((inputs, _)) = crate::loans::instantiated(body, ctxt, func) else {
                continue;
            };
            let loc = Location::terminator(body, block);
            let back = returned.contains(&dest.local);
            for (index, (&want, arg)) in inputs.iter().zip(args).enumerate() {
                check(loc, index, want, arg, None, back);
            }
        }
    }
    refused
}

fn has_fn_ptr(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    matches!(tcx.kind_ref(ty), TyKind::FnPtr(..))
        || ty.walk(tcx).into_iter().any(|part| has_fn_ptr(tcx, part))
}

/// Whether the callable `ty` may return a borrow of an input the bound's
/// `inputs` elide the lifetime of. A closure's body is checked instead
/// (`hr_closures`); one that cannot be resolved counts when the bound's
/// result at the call (`output`) holds a borrow.
fn fn_tied(ctxt: &GlobalCtxt<'_>, inputs: &[Ty], output: Option<Ty>, ty: Ty) -> bool {
    let tcx = ctxt.tcx();
    // `Cell::get` gives a `T`, which is an `i32` here.
    if output.is_some_and(|ty| !crate::loans::may_hold_borrow(tcx, ty)) {
        return false;
    }
    let tied = match tcx.kind(peel(tcx, ty)) {
        TyKind::Closure(..) => return false,
        TyKind::FnDef(def, _) => match ctxt.fn_sig(def) {
            Some(sig) => crate::loans::tied_inputs(
                tcx,
                &sig.inputs,
                sig.output,
                &ctxt.declared_outlives(def),
            ),
            None => return output.is_some_and(|ty| borrows(tcx, ty)),
        },
        TyKind::FnPtr(ins, out) => crate::loans::tied_inputs(tcx, &ins, out, &[]),
        TyKind::Dyn(refs, ..) => {
            let sig = refs.iter().find_map(|reference| {
                if !is_fn_trait(ctxt, reference.trait_) {
                    return None;
                }
                let mut tys = reference.substs.tys();
                let (args, out) = (tys.next()?, tys.next()?);
                let ins = match tcx.kind(args) {
                    TyKind::Tuple(items) => items,
                    TyKind::Unit => Vec::new(),
                    _ => vec![args],
                };
                Some((ins, out))
            });
            match sig {
                Some((ins, out)) => crate::loans::tied_inputs(tcx, &ins, out, &[]),
                None => return output.is_some_and(|ty| borrows(tcx, ty)),
            }
        }
        _ => return output.is_some_and(|ty| borrows(tcx, ty)),
    };
    tied.iter()
        .any(|&index| inputs.get(index).is_some_and(|&ty| elides(tcx, ty)))
}

/// Whether the impl that gives `self_ty` the non-`Fn` `bound` (its
/// arguments at the call `substs`) names one of its parameters both in its
/// self type, where it holds a borrow, and where the bound elides a
/// lifetime (`impl<T> From<T> for T` with `T = &str`).
fn impl_tied(ctxt: &GlobalCtxt<'_>, bound: &TraitRef, substs: &Substs, self_ty: Ty) -> bool {
    let tcx = ctxt.tcx();
    let declared: Vec<Ty> = bound.substs.tys().collect();
    let actual: Vec<Ty> = declared.iter().map(|&ty| substs.subst(tcx, ty)).collect();
    ctxt.impls_of_trait(bound.trait_).iter().any(|&id| {
        let Some(header) = ctxt.impl_trait_ref(id) else {
            return false;
        };
        let generics = ctxt.generics_of(id);
        let mut bindings = vec![None; generics.offset as usize + generics.params.len()];
        let patterns: Vec<Ty> = header.substs.tys().collect();
        if patterns.len() != actual.len()
            || !shiba_typeck::match_ty(ctxt, header.self_ty, self_ty, &mut bindings)
            || !patterns
                .iter()
                .zip(&actual)
                .all(|(&pattern, &ty)| shiba_typeck::match_ty(ctxt, pattern, ty, &mut bindings))
        {
            return false;
        }
        let mut params = Vec::new();
        let mut regions = Vec::new();
        for (&pattern, &want) in patterns.iter().zip(&declared) {
            hr_parts(tcx, pattern, want, &mut params, &mut regions);
        }
        let mut stack = vec![header.self_ty];
        while let Some(ty) = stack.pop() {
            match tcx.kind(ty) {
                TyKind::Param(index, _)
                    if params.contains(&index)
                        && bindings
                            .get(index as usize)
                            .copied()
                            .flatten()
                            .is_some_and(|bound| borrows(tcx, bound)) =>
                {
                    return true
                }
                TyKind::Ref(Region::Param(index), _, _) if regions.contains(&index) => return true,
                TyKind::Adt(_, substs)
                    if substs.0.iter().any(|arg| {
                        matches!(arg, GenericArg::Region(Region::Param(index)) if regions.contains(index))
                    }) =>
                {
                    return true
                }
                _ => {}
            }
            stack.extend(ty.walk(tcx));
        }
        false
    })
}

/// The impl's type parameters in `pattern` whose part of the bound `want`
/// elides a lifetime, and its lifetimes matched against an elided one.
fn hr_parts(
    tcx: &TyCtxt<'_>,
    pattern: Ty,
    want: Ty,
    params: &mut Vec<u32>,
    regions: &mut Vec<u32>,
) {
    match (tcx.kind(pattern), tcx.kind(want)) {
        (TyKind::Param(index, _), _) => {
            if elides(tcx, want) {
                params.push(index);
            }
        }
        (TyKind::Ref(region, _, x), TyKind::Ref(elided, _, y)) => {
            if let (Region::Param(index), Region::Erased) = (region, elided) {
                regions.push(index);
            }
            hr_parts(tcx, x, y, params, regions);
        }
        (TyKind::Adt(a, xs), TyKind::Adt(b, ys)) if a == b => {
            for (x, y) in xs.0.iter().zip(&ys.0) {
                match (x, y) {
                    (GenericArg::Ty(x), GenericArg::Ty(y)) => {
                        hr_parts(tcx, *x, *y, params, regions);
                    }
                    (
                        GenericArg::Region(Region::Param(index)),
                        GenericArg::Region(Region::Erased),
                    ) => regions.push(*index),
                    _ => {}
                }
            }
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
            for (&x, &y) in xs.iter().zip(&ys) {
                hr_parts(tcx, x, y, params, regions);
            }
        }
        (TyKind::Slice(x), TyKind::Slice(y)) | (TyKind::Array(x, _), TyKind::Array(y, _)) => {
            hr_parts(tcx, x, y, params, regions);
        }
        _ => {}
    }
}
