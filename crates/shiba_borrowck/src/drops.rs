//! Drop elaboration: insert a `Drop` terminator wherever a value that needs
//! one goes out of scope, is overwritten, or is left behind by a return.

use std::collections::VecDeque;
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_hir::DefKind;
use shiba_sir::{
    BasicBlock, BinOp, BlockId, Body, Const, ConstKind, DropGuard, Fill, Local, LocalDecl, Operand,
    Place, Proj, Rvalue, Stmt, Terminator, UnwindDrop,
};
use shiba_span::Span;
use shiba_typeck::{type_size, AdtKind, GlobalCtxt};
use shiba_types::{GenericArg, Region, Ty, TyCtxt, TyKind, UintTy};

use crate::dataflow::Location;
use crate::loans::may_borrow;
use crate::movecheck::MoveData;
use crate::places::{MovePathIndex, MovePaths};

/// A drop to insert at one point of a block.
#[derive(Debug, Clone)]
enum DropAction {
    Drop {
        place: Place,
        /// The flag that says the value is still there, when it may not be.
        guard: Option<usize>,
    },
    /// The value an assignment replaces behind a reference, a `Box` or an
    /// index. The place is not this frame's to drop on unwind.
    Replaced { place: Place },
    /// What is left of a partly moved enum: `arms[v]` runs when `place`
    /// holds variant `v`.
    Variants {
        place: Place,
        guard: Option<usize>,
        arms: Vec<Vec<DropAction>>,
    },
    /// What is left of a partly moved struct, tuple or array: `actions`
    /// run once `guard` is tested and cleared.
    Fields {
        guard: usize,
        actions: Vec<DropAction>,
    },
    /// A field inside `Fields`, dropped unconditionally; the unwind table
    /// reads its parent's flag `table`.
    Field { place: Place, table: usize },
    /// Free a box whose content is gone, by `func(move place)`.
    Free { place: Place, func: Operand },
}

/// One write to a drop flag, made at a point of a block.
#[derive(Debug, Clone)]
enum FlagAction {
    /// The flag holds `value`.
    Set(usize, bool),
    /// A payload flag is cleared. Its own index space, not `Set`'s.
    PayloadFlag(usize),
    /// The payload flags of the variant a move is about to take a part of: each is set if
    /// its enum was `whole` until now. Not at the assignment: a `&mut` may change the
    /// variant until then, as `Option::take` does.
    Payload { whole: Whole, flags: Vec<usize> },
}

/// The flag that says no part of an enum has been moved out: an `intact` flag, or, for an
/// enum in the payload of another, its own payload flag.
#[derive(Debug, Clone, Copy)]
enum Whole {
    Flag(usize),
    Payload(usize),
}

/// A flag for one field of one variant of a partly moved enum, which
/// only the unwind table reads: set from the first move out of the value, which held
/// that variant, while the field is still there.
#[derive(Debug)]
struct PayloadFlag {
    /// The field the flag stands for.
    place: Place,
    /// The innermost enum it is in, and the variant it belongs to.
    root: Place,
    variant: u32,
    local: Local,
}

thread_local! {
    /// Flag slots visited by `set_flags`/`break_into`; a scaling test reads it.
    pub(crate) static FLAG_VISITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn visit(n: usize) {
    FLAG_VISITS.with(|c| c.set(c.get() + n as u64));
}

/// Insert the drops `body` needs, given what borrowck learned about its moves.
///
/// Every `StorageDead`, every assignment to a place that may already hold a
/// value, and every `Return` drops what is left of the locals involved, in
/// reverse declaration order. A place that is definitely initialised is
/// dropped unconditionally, one that is only initialised on some paths is
/// guarded by a flag local set `true` when the place is assigned and `false`
/// when it is moved out, and a partially moved place drops the fields that
/// remain.
pub fn elaborate(ctxt: &GlobalCtxt<'_>, body: &Body, data: &MoveData) -> Body {
    elaborate_keeping(ctxt, body, data, None)
}

/// [`elaborate`], leaving `kept` undropped at `Return`: the environment of a
/// closure called through `Fn`/`FnMut`, which the caller still owns.
pub fn elaborate_keeping(
    ctxt: &GlobalCtxt<'_>,
    body: &Body,
    data: &MoveData,
    kept: Option<Local>,
) -> Body {
    let planner = Planner {
        ctxt,
        body,
        kept,
        paths: data.paths(),
        data,
        drops: Vec::with_capacity(body.blocks.len()),
        sets: Vec::with_capacity(body.blocks.len()),
        after: vec![Vec::new(); body.blocks.len()],
        flags: Vec::new(),
        slots: FxHashMap::default(),
        intact: FxHashMap::default(),
        parts: FxHashMap::default(),
        moved: moved_paths(body, data),
        payload: Vec::new(),
        payload_slots: FxHashMap::default(),
        by_local: FxHashMap::default(),
        wholes_by_local: FxHashMap::default(),
        dest_paths: FxHashMap::default(),
    };
    let planner = planner
        .plan()
        .plan_unwind()
        .plan_intact()
        .plan_parts()
        .plan_payload()
        .plan_updates()
        .plan_payload_locals();
    let unwind = planner.unwind_table();
    let mut wholes = Vec::new();
    for action in planner.drops.iter().flatten().flatten() {
        planner.wholes(action, &mut wholes);
    }
    Rewriter {
        ctxt,
        body,
        drops: &planner.drops,
        sets: &planner.sets,
        after: &planner.after,
        flags: &planner.flags,
        intact: &planner.intact,
        parts: &planner.parts,
        flag_places: planner
            .flags
            .iter()
            .map(|(path, _)| planner.paths.place(*path).clone())
            .collect(),
        payload: &planner.payload,
        wholes: &wholes,
        blocks: Vec::new(),
        cur: 0,
        map: vec![BlockId(0); body.blocks.len()],
        copied: Vec::new(),
        landings: Vec::new(),
        tags: Vec::new(),
        unwind,
        dest_paths: &planner.dest_paths,
        fills: Vec::new(),
    }
    .run()
}

/// Whether a value of `ty` has anything to drop.
pub fn needs_drop(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    needs_drop_in(ctxt, ty, &mut Vec::new(), &mut FxHashSet::default())
}

/// `stack` holds the ADTs being expanded with their type sizes, `done` the
/// types found not to need a drop, or being expanded: only an infinite type
/// (`E0727`) holds itself, and it adds nothing.
fn needs_drop_in(
    ctxt: &GlobalCtxt<'_>,
    ty: Ty,
    stack: &mut Vec<(shiba_hir::DefId, usize)>,
    done: &mut FxHashSet<Ty>,
) -> bool {
    let tcx = ctxt.tcx();
    match tcx.kind(ty) {
        TyKind::Adt(def, substs) => {
            if has_drop_impl(ctxt, def) {
                return true;
            }
            if no_drop(ctxt, def) {
                return false;
            }
            let size = type_size(tcx, ty);
            if !done.insert(ty) {
                return false;
            }
            // Glue for nothing is empty; a drop left out is a leak.
            if shiba_typeck::grows(stack, def, size, done.len()) {
                return true;
            }
            let Some(adt) = ctxt.adt_def(def) else {
                return false;
            };
            stack.push((def, size));
            let needs = adt.variants.iter().any(|variant| {
                variant
                    .fields
                    .iter()
                    .any(|field| needs_drop_in(ctxt, ctxt.field_ty(field, &substs), stack, done))
            });
            stack.pop();
            needs
        }
        // A closure's arguments are its upvars after its parameters, and
        // treating a parameter as an upvar only adds a drop whose glue is
        // empty.
        TyKind::Closure(_, substs) => substs
            .ty(0)
            .is_some_and(|env| needs_drop_in(ctxt, env, stack, done)),
        TyKind::Tuple(items) => items
            .iter()
            .any(|&item| needs_drop_in(ctxt, item, stack, done)),
        TyKind::Array(inner, len) => {
            ctxt.tcx().const_value(len) != Some(0) && needs_drop_in(ctxt, inner, stack, done)
        }
        // A type parameter may need a drop once monomorphized, and the glue of
        // a concrete instantiation that does not is empty; so may an
        // associated type (`Option<I::Item>`) or an `impl Trait`. One that is `Copy` never does.
        TyKind::Projection { .. } | TyKind::Opaque(..) => !shiba_typeck::is_copy(ctxt, ty),
        TyKind::Param(..) => true,
        _ => false,
    }
}

/// The number of types in `ty`, itself included. `known` has those of the types in it: one that
/// doubles is much larger than what it is made of.
fn count_types(tcx: &TyCtxt<'_>, ty: Ty, known: &mut FxHashMap<Ty, usize>) -> usize {
    if let Some(&count) = known.get(&ty) {
        return count;
    }
    let inner = ty.walk(tcx).map(|inner| count_types(tcx, inner, known));
    let count = inner.fold(1, |sum: usize, count| sum.saturating_add(count));
    known.insert(ty, count);
    count
}

/// A type whose drop has no end, as [`endless_drop`] found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endless {
    pub adt: shiba_hir::DefId,
    /// Whether its declaration says so, not a search that was given up.
    pub certain: bool,
}

/// The ADT for which the drop of a value of `ty` has no end, as it holds one at a larger type
/// that holds one at a still larger type: `struct E<T>(Option<Box<E<Vec<T>>>>)`.
///
/// A build would stop at its limit for nested instances, but only after it made all up to
/// there, or, with two such fields, not in any time.
pub fn endless_drop(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Option<Endless> {
    let find = || {
        let mut search = Search::default();
        let found = search.run(ctxt, ty);
        // A search that came to its end saw all that `ty` holds, so none of it is endless
        // either. What is around an endless one is. Where reads are recorded each notes its own.
        if ctxt.pkg().reads().is_none() {
            let around = search.path.iter().map(|around| around.ty);
            let same: Vec<Ty> = match found {
                None => search.seen.into_iter().collect(),
                Some(_) => around.collect(),
            };
            for inner in same.into_iter().filter(|&inner| inner != ty) {
                ctxt.memo(inner, || Found(found));
            }
        }
        Found(found)
    };
    ctxt.memo(ty, find).0
}

/// What [`endless_drop`] found for a type.
#[derive(Clone, Copy)]
struct Found(Option<Endless>);

/// For each parameter of an ADT, whether what it stands for is dropped with the ADT: `None` if
/// not, `Some(false)` if that depends on the arguments.
#[derive(Clone, PartialEq)]
struct Dropped(Vec<Option<bool>>);

/// A parameter of an ADT, by its place.
type Param = (shiba_hir::DefId, u32);

/// Where a parameter goes, in the declaration of its ADT.
struct Pass {
    from: u32,
    /// The parameter whose argument it is in.
    to: Param,
    /// Whether the argument is a larger type than it.
    larger: bool,
    /// Whether the ADT with that argument is dropped whatever the arguments are.
    certain: bool,
}

/// How the parameters of an ADT get into the arguments of the ADTs that are dropped with it.
#[derive(Default)]
struct Passes {
    to: Vec<Pass>,
    /// Whether an associated type of a parameter is in what is dropped. It may be any type.
    projects: bool,
}

/// `adt` with its own parameters as arguments.
fn own_type(ctxt: &GlobalCtxt<'_>, adt: shiba_hir::DefId) -> Ty {
    let own = ctxt.generics_of(adt).identity(ctxt.tcx());
    ctxt.tcx().intern(TyKind::Adt(adt, own))
}

/// Whether the drop of `adt` drops its arguments: a `Box` or `Vec` holds a pointer, and drops
/// what it points at.
fn drops_args(ctxt: &GlobalCtxt<'_>, adt: shiba_hir::DefId) -> bool {
    drop_impl(ctxt, adt).is_some_and(|impl_| {
        let attrs = &ctxt.pkg().def(impl_).attrs;
        (attrs.iter()).any(|attr| attr.name.name.as_str() == "may_dangle")
    })
}

/// Read off the declaration of `adt` what is dropped with it and names a parameter. `dropped`
/// says it of an ADT in its fields and one of its parameters.
fn follow(
    ctxt: &GlobalCtxt<'_>,
    adt: shiba_hir::DefId,
    mut dropped: impl FnMut(shiba_hir::DefId, usize) -> Option<bool>,
) -> (Dropped, Passes) {
    let tcx = ctxt.tcx();
    let own = own_type(ctxt, adt);
    let mut params = vec![None; own.walk(tcx).count()];
    let mut passes = Passes::default();
    let Some(data) = ctxt.adt_def(adt).filter(|_| !no_drop(ctxt, adt)) else {
        return (Dropped(params), passes);
    };
    let fields = data.variants.iter().flat_map(|variant| &variant.fields);
    let mut stack: Vec<(Ty, bool)> = fields.map(|field| (field.ty, true)).collect();
    if drops_args(ctxt, adt) {
        stack.extend(own.walk(tcx).map(|param| (param, true)));
    }
    let mut seen: FxHashMap<Ty, bool> = FxHashMap::default();
    while let Some((ty, certain)) = stack.pop() {
        // Without a parameter it is one type.
        if !ty.has_params(tcx) || (seen.get(&ty)).is_some_and(|&before| before || !certain) {
            continue;
        }
        seen.insert(ty, certain);
        match tcx.kind(ty) {
            TyKind::Param(at, _) => {
                if let Some(param) = params.get_mut(at as usize) {
                    *param = (*param).max(Some(certain));
                }
            }
            TyKind::Adt(def, substs) => {
                for (at, arg) in substs.tys().enumerate() {
                    passes.enter(tcx, arg, (def, at as u32), certain);
                    if let Some(always) = dropped(def, at) {
                        stack.push((arg, certain && always));
                    }
                }
            }
            // It may be a parameter it names, or hold one.
            TyKind::Projection { .. } => {
                passes.projects = true;
                stack.extend(ty.walk(tcx).map(|named| (named, false)));
            }
            TyKind::Tuple(items) => stack.extend(items.into_iter().map(|item| (item, certain))),
            TyKind::Array(item, len) => match tcx.const_value(len) {
                Some(0) => {}
                len => stack.push((item, certain && len.is_some())),
            },
            TyKind::Slice(item) => stack.push((item, certain)),
            _ => {}
        }
    }
    (Dropped(params), passes)
}

impl Passes {
    /// `arg` is the argument `to`.
    fn enter(&mut self, tcx: &TyCtxt<'_>, arg: Ty, to: Param, certain: bool) {
        let mut seen = FxHashSet::default();
        let mut stack = vec![arg];
        while let Some(ty) = stack.pop() {
            if !ty.has_params(tcx) || !seen.insert(ty) {
                continue;
            }
            match tcx.kind(ty) {
                TyKind::Param(from, _) => self.to.push(Pass {
                    from,
                    to,
                    larger: ty != arg,
                    certain,
                }),
                TyKind::Projection { .. } => self.projects = true,
                _ => stack.extend(ty.walk(tcx)),
            }
        }
    }
}

/// See [`Dropped`]. ADTs may be in each other, so it is found for all in `adt` together, from
/// none dropped on; what changes for one is looked at again in those that name it.
fn dropped(ctxt: &GlobalCtxt<'_>, adt: shiba_hir::DefId) -> Arc<Dropped> {
    let find = || {
        // Those in an ADT are before it, so that a line of them is done at once.
        let mut order = Vec::new();
        let mut users: FxHashMap<shiba_hir::DefId, Vec<shiba_hir::DefId>> = FxHashMap::default();
        let mut found: FxHashMap<shiba_hir::DefId, Dropped> = FxHashMap::default();
        let mut stack = vec![(adt, false)];
        while let Some((at, done)) = stack.pop() {
            if done {
                order.push(at);
                continue;
            }
            if found.contains_key(&at) {
                continue;
            }
            if let Some(known) = ctxt.memoized::<Dropped>(own_type(ctxt, at)) {
                found.insert(at, (*known).clone());
                continue;
            }
            stack.push((at, true));
            let (none, _) = follow(ctxt, at, |def, _| {
                stack.push((def, false));
                users.entry(def).or_default().push(at);
                // All arguments are gone into, dropped or not.
                Some(false)
            });
            found.insert(at, Dropped(vec![None; none.0.len()]));
        }
        let mut waiting: FxHashSet<_> = order.iter().copied().collect();
        let mut next: VecDeque<_> = order.iter().copied().collect();
        while let Some(at) = next.pop_front() {
            waiting.remove(&at);
            let look = |def, param: usize| {
                (found.get(&def)).and_then(|def: &Dropped| def.0.get(param).copied().flatten())
            };
            let (now, _) = follow(ctxt, at, look);
            if found.get(&at) != Some(&now) {
                found.insert(at, now);
                let again = users.get(&at).into_iter().flatten().copied();
                next.extend(again.filter(|&user| waiting.insert(user)));
            }
        }
        // Where reads are recorded each notes its own.
        if ctxt.pkg().reads().is_none() {
            for &at in order.iter().filter(|&&at| at != adt) {
                ctxt.memo(own_type(ctxt, at), || found[&at].clone());
            }
        }
        found.remove(&adt).unwrap_or(Dropped(Vec::new()))
    };
    ctxt.memo(own_type(ctxt, adt), find)
}

/// See [`Passes`]. It is the declaration's, the same for each use of `adt`.
fn passes(ctxt: &GlobalCtxt<'_>, adt: shiba_hir::DefId) -> Arc<Passes> {
    let find = || {
        let look = |def, at: usize| dropped(ctxt, def).0.get(at).copied().flatten();
        follow(ctxt, adt, look).1
    };
    ctxt.memo(own_type(ctxt, adt), find)
}

/// Whether `from` gets to `to`, or is it; with `certain`, whatever the arguments are.
fn gets_to(ctxt: &GlobalCtxt<'_>, from: Param, to: Param, certain: bool) -> bool {
    let mut seen = FxHashSet::default();
    let mut stack = vec![from];
    while let Some(at) = stack.pop() {
        if at == to {
            return true;
        }
        if seen.insert(at) {
            let next = passes(ctxt, at.0);
            let next = (next.to.iter()).filter(|pass| pass.from == at.1);
            stack.extend((next.filter(|pass| pass.certain || !certain)).map(|pass| pass.to));
        }
    }
    false
}

/// Whether a type without end may go through an ADT again and again, at larger arguments. That
/// takes a parameter that comes back to itself in a larger type, on the way through the
/// declarations; without one there are only finitely many types, however long a line they make.
#[derive(Clone, Copy, PartialEq)]
enum Grows {
    Never,
    /// That depends on an associated type or on the length of an array.
    Perhaps,
    /// Each value of it holds one at a larger type.
    Always,
}

fn grows(ctxt: &GlobalCtxt<'_>, adt: shiba_hir::DefId) -> Grows {
    let find = || {
        let own = passes(ctxt, adt);
        let comes_back = |certain: bool| {
            (own.to.iter())
                .filter(|pass| pass.larger && (pass.certain || !certain))
                .any(|pass| gets_to(ctxt, pass.to, (adt, pass.from), certain))
        };
        if comes_back(true) {
            Grows::Always
        } else if own.projects || comes_back(false) {
            Grows::Perhaps
        } else {
            Grows::Never
        }
    };
    *ctxt.memo(own_type(ctxt, adt), find)
}

/// How often the types around one may grow, of those that grow [`Grows::Perhaps`], since an ADT
/// came that was not around them, or named by one, yet. A line through many structs that each lead
/// to a larger type has an end, but one without an end goes round the same ones.
const MAX_GROWTH: usize = 512;
/// Growth that may be the start of one without an end.
const SOME_GROWTH: usize = 8;
/// How many types there may be, of those that grow [`Grows::Perhaps`] four and of others in some
/// growth one. A type that counts in binary digits grows only every 2^n times.
const MAX_PERHAPS: usize = 1 << 18;
/// The size of a type that is too large to make, if it is in some growth.
const MAX_SIZE: usize = 1 << 22;

/// The search of [`endless_drop`].
#[derive(Default)]
struct Search {
    /// All types it looked at.
    seen: FxHashSet<Ty>,
    /// The ADTs around a type.
    path: Vec<Around>,
    /// How often each ADT is in `path`.
    around: FxHashMap<shiba_hir::DefId, usize>,
    /// For each one in `path` of an ADT that grows [`Grows::Perhaps`]: its depth, the number of
    /// types in the largest up to it, and how often that grew.
    largest: FxHashMap<shiba_hir::DefId, Vec<(usize, usize, usize)>>,
    perhaps: usize,
    sizes: FxHashMap<Ty, usize>,
}

struct Around {
    ty: Ty,
    adt: shiba_hir::DefId,
    perhaps: bool,
    /// The depth of the last ADT that was not around itself, or of a later type that
    /// [`Search::names_new`] found.
    new: usize,
    /// Whether it or one around it is in [`SOME_GROWTH`].
    growing: bool,
}

impl Search {
    /// Go into `ty`, an `adt`; `false` to give up.
    fn enter(&mut self, tcx: &TyCtxt<'_>, ty: Ty, adt: shiba_hir::DefId, perhaps: bool) -> bool {
        let depth = self.path.len();
        let times = self.around.entry(adt).or_default();
        *times += 1;
        let last = self.path.last();
        let new = last.filter(|_| *times > 1).map_or(depth, |last| last.new);
        let mut growing = last.is_some_and(|last| last.growing);
        let mut goes_on = true;
        if perhaps {
            let size = count_types(tcx, ty, &mut self.sizes);
            let largest = self.largest.entry(adt).or_default();
            let (before, most, growth) = largest.last().copied().unwrap_or((depth, size, 0));
            let growth = if before < new { 0 } else { growth } + usize::from(size > most);
            largest.push((depth, size.max(most), growth));
            growing |= growth >= SOME_GROWTH;
            goes_on = growth < MAX_GROWTH && (size < MAX_SIZE || growth < SOME_GROWTH);
        }
        self.path.push(Around {
            ty,
            adt,
            perhaps,
            new,
            growing,
        });
        self.perhaps += if perhaps { 4 } else { usize::from(growing) };
        (goes_on || self.names_new(tcx, adt)) && self.perhaps < MAX_PERHAPS
    }

    /// Whether `adt` grew less since the last type around it that names an ADT for the first time.
    /// Only looked at where the growth is too much, as few get there.
    fn names_new(&mut self, tcx: &TyCtxt<'_>, adt: shiba_hir::DefId) -> bool {
        let mut seen = FxHashSet::default();
        let mut named = FxHashSet::default();
        let mut new = 0;
        for (depth, around) in self.path.iter().enumerate() {
            let before = named.len();
            let mut stack = vec![around.ty];
            while let Some(ty) = stack.pop() {
                if seen.insert(ty) {
                    if let TyKind::Adt(def, _) = tcx.kind(ty) {
                        named.insert(def);
                    }
                    stack.extend(ty.walk(tcx));
                }
            }
            if named.len() > before {
                new = depth;
            }
        }
        for around in &mut self.path[new..] {
            around.new = around.new.max(new);
        }
        let Some(largest) = self.largest.get_mut(&adt) else {
            return false;
        };
        let (mut most, mut growth) = (usize::MAX, 0);
        for entry in largest.iter_mut().filter(|entry| entry.0 >= new) {
            growth += usize::from(entry.1 > most);
            most = entry.1;
            entry.2 = growth;
        }
        let too_large = most >= MAX_SIZE && growth >= SOME_GROWTH;
        growth < MAX_GROWTH && !too_large
    }

    /// The first ADT of those that grow, the same one wherever in their circle it began.
    fn named(&self) -> Option<shiba_hir::DefId> {
        let grows = |adt: &shiba_hir::DefId| {
            let largest = self.largest.get(adt).and_then(|largest| largest.last());
            largest.is_some_and(|&(_, _, growth)| growth > 1)
        };
        (self.path.iter().filter(|around| around.perhaps))
            .map(|around| around.adt)
            .filter(grows)
            .min()
    }

    fn leave(&mut self) {
        let Some(left) = self.path.pop() else {
            return;
        };
        if let Some(times) = self.around.get_mut(&left.adt) {
            *times -= 1;
        }
        if let Some(largest) = self.largest.get_mut(&left.adt).filter(|_| left.perhaps) {
            largest.pop();
        }
    }

    /// No recursion: a type may be deeper than the stack.
    fn run(&mut self, ctxt: &GlobalCtxt<'_>, ty: Ty) -> Option<Endless> {
        let tcx = ctxt.tcx();
        // `None` is where the last ADT that was gone into ends.
        let mut stack = vec![Some(ty)];
        while let Some(next) = stack.pop() {
            let Some(ty) = next else {
                self.leave();
                continue;
            };
            if !self.seen.insert(ty) {
                continue;
            }
            match ctxt.memoized::<Found>(ty).map(|known| known.0) {
                Some(None) => continue,
                Some(endless) => return endless,
                None => {}
            }
            let inner = match tcx.kind(ty) {
                TyKind::Adt(def, substs) => {
                    let Some(adt) = ctxt.adt_def(def).filter(|_| !no_drop(ctxt, def)) else {
                        continue;
                    };
                    let grows = grows(ctxt, def);
                    if grows == Grows::Always {
                        return Some(Endless {
                            adt: def,
                            certain: true,
                        });
                    }
                    if !self.enter(tcx, ty, def, grows == Grows::Perhaps) {
                        return Some(Endless {
                            adt: self.named().unwrap_or(def),
                            certain: false,
                        });
                    }
                    stack.push(None);
                    let mut inner: Vec<Ty> = Vec::new();
                    if drops_args(ctxt, def) {
                        inner.extend(substs.tys());
                    }
                    let fields = adt.variants.iter().flat_map(|variant| &variant.fields);
                    inner.extend(fields.map(|field| ctxt.field_ty(field, &substs)));
                    inner
                }
                TyKind::Tuple(items) => items.into_iter().collect(),
                TyKind::Array(_, len) if tcx.const_value(len) == Some(0) => continue,
                TyKind::Array(item, _) | TyKind::Slice(item) => vec![item],
                TyKind::Closure(_, substs) => substs.ty(0).into_iter().collect(),
                _ => continue,
            };
            stack.extend(inner.into_iter().rev().map(Some));
        }
        None
    }
}

/// Whether the fields of `adt` are never dropped with it: std's `ManuallyDrop`, which is
/// marked `#[no_drop]`.
fn no_drop(ctxt: &GlobalCtxt<'_>, adt: shiba_hir::DefId) -> bool {
    let attrs = &ctxt.pkg().def(adt).attrs;
    (attrs.iter()).any(|attr| attr.name.name.as_str() == "no_drop")
}

fn is_enum(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    let TyKind::Adt(def, _) = ctxt.tcx().kind(ty) else {
        return false;
    };
    (ctxt.adt_def(def)).is_some_and(|adt| matches!(adt.kind, AdtKind::Enum))
}

/// Whether `adt` has a `Drop` impl.
fn has_drop_impl(ctxt: &GlobalCtxt<'_>, adt: shiba_hir::DefId) -> bool {
    drop_impl(ctxt, adt).is_some()
}

/// The `Drop` impl of `adt`, if it has one.
pub fn drop_impl(ctxt: &GlobalCtxt<'_>, adt: shiba_hir::DefId) -> Option<shiba_hir::DefId> {
    ctxt.drop_impl(adt)
}

/// Whether dropping a value of `ty` may run code that reads what the value holds.
pub fn drop_uses(ctxt: &GlobalCtxt<'_>, ty: Ty) -> bool {
    !drop_parts(ctxt, ty).is_empty()
}

/// The types in `ty` whose drop may read every borrow they hold, as rustc's dropck finds
/// them; a borrow in no such part may end before `ty` is dropped. A part has a `Drop` impl
/// that is not `#[may_dangle]` (std's containers and smart pointers drop their contents
/// only), or is a trait object or a type not known here.
pub(crate) fn drop_parts(ctxt: &GlobalCtxt<'_>, ty: Ty) -> Vec<Ty> {
    parts_in(ctxt, ty, 0)
}

/// Past these a type is taken as one part: a recursive one may grow without end.
const MAX_PART_TYPES: usize = 512;
const MAX_PART_DEPTH: usize = 8;

fn parts_in(ctxt: &GlobalCtxt<'_>, whole: Ty, depth: usize) -> Vec<Ty> {
    let tcx = ctxt.tcx();
    if depth > MAX_PART_DEPTH {
        return vec![whole];
    }
    let mut parts = Vec::new();
    let mut seen = FxHashSet::default();
    let mut stack = vec![whole];
    while let Some(ty) = stack.pop() {
        if !seen.insert(ty) {
            continue;
        }
        if seen.len() > MAX_PART_TYPES {
            return vec![whole];
        }
        match tcx.kind(ty) {
            TyKind::Adt(def, substs) => {
                if let Some(impl_) = drop_impl(ctxt, def) {
                    let attrs = &ctxt.pkg().def(impl_).attrs;
                    let dangles = attrs
                        .iter()
                        .find(|attr| attr.name.name.as_str() == "may_dangle");
                    let Some(dangles) = dangles else {
                        parts.push(ty);
                        continue;
                    };
                    stack.extend(substs.tys());
                    // `#[may_dangle(Item)]`: it drops an item of the iterator too.
                    if !dangles.args.is_empty() {
                        let iterator = ctxt.first_named("Iterator", DefKind::Trait);
                        let (Some(iterator), Some(of)) = (iterator, substs.ty(0)) else {
                            parts.push(ty);
                            continue;
                        };
                        let of = vec![GenericArg::Ty(of)];
                        stack.push(ctxt.projection(iterator, of, dangles.args[0].name.name));
                    }
                    continue;
                }
                let Some(adt) = ctxt.adt_def(def).filter(|_| !no_drop(ctxt, def)) else {
                    continue;
                };
                for variant in &adt.variants {
                    for field in &variant.fields {
                        // As declared: what `A::T` is found to be here does not say
                        // which regions of `A` it borrows for.
                        stack.push(substs.subst(tcx, field.ty));
                    }
                }
            }
            TyKind::Tuple(tys) => stack.extend(tys),
            TyKind::Array(ty, _) | TyKind::Slice(ty) => stack.push(ty),
            // It drops its captures, whose types are its first argument. Those recorded for
            // it name no region of the body it is made in.
            TyKind::Closure(def, substs) => {
                if let Some(env) = substs.ty(0) {
                    stack.push(env);
                } else if let Some(env) = ctxt.closure_env(def) {
                    let own = parts_in(ctxt, env, depth + 1);
                    if own.iter().any(|&part| may_borrow(tcx, part)) {
                        parts.push(ty);
                    } else {
                        parts.extend(own);
                    }
                }
            }
            // What is `Copy` has no drop, whatever it is.
            TyKind::Projection { .. } | TyKind::Opaque(..) if shiba_typeck::is_copy(ctxt, ty) => {}
            // The regions it names are those that what it stands for may borrow for.
            TyKind::Projection { .. } => {
                let infcx = shiba_typeck::InferCtxt::new(tcx);
                let closures = FxHashMap::default();
                let solver = shiba_typeck::Solver::new(ctxt, &infcx, &closures);
                let known = solver.normalize(ty, &[]);
                let open = matches!(tcx.kind_ref(known), TyKind::Projection { .. });
                let own = parts_in(ctxt, known, depth + 1);
                if open || own.iter().any(|&part| !owns_all(tcx, part)) {
                    parts.push(ty);
                } else {
                    parts.extend(own);
                }
            }
            TyKind::Dyn(..) | TyKind::Param(..) | TyKind::Opaque(..) => parts.push(ty),
            _ => {}
        }
    }
    parts
}

/// Whether a value of `ty` can hold no borrow but a `'static` one.
fn owns_all(tcx: &TyCtxt<'_>, ty: Ty) -> bool {
    let mut stack = vec![ty];
    while let Some(ty) = stack.pop() {
        match tcx.kind_ref(ty) {
            TyKind::Param(..)
            | TyKind::Opaque(..)
            | TyKind::Closure(..)
            | TyKind::Projection { .. }
            | TyKind::Infer(..) => return false,
            TyKind::Ref(region, ..) | TyKind::Dyn(_, _, region) if *region != Region::Static => {
                return false;
            }
            TyKind::Dyn(refs, bindings, _) => {
                let named = |arg: &GenericArg| matches!(arg, GenericArg::Region(region) if *region != Region::Static);
                if refs.iter().any(|of| of.substs.0.iter().any(named)) {
                    return false;
                }
                stack.extend(refs.iter().flat_map(|of| of.substs.tys()));
                stack.extend(bindings.iter().map(|&(_, value)| value));
                continue;
            }
            TyKind::Adt(_, substs)
                if substs.0.iter().any(
                    |arg| matches!(arg, GenericArg::Region(region) if *region != Region::Static),
                ) =>
            {
                return false;
            }
            _ => {}
        }
        stack.extend(ty.walk(tcx));
    }
    true
}

/// The `drop` method of `adt`'s `Drop` impl, if it has one.
pub fn drop_method(ctxt: &GlobalCtxt<'_>, adt: shiba_hir::DefId) -> Option<shiba_hir::DefId> {
    let impl_ = drop_impl(ctxt, adt)?;
    ctxt.pkg().children(impl_).iter().copied().find(|&child| {
        let data = ctxt.pkg().def(child);
        data.kind == DefKind::AssocFn && data.name.as_str() == "drop"
    })
}

/// Setting the flags in `payload` of variant `variant` of the enum at `root`, if it has any.
fn payload_action(
    payload: &[PayloadFlag],
    (root, variant): (&Place, u32),
    whole: Whole,
) -> Option<FlagAction> {
    let flags: Vec<usize> = (payload.iter().enumerate())
        .filter(|(_, flag)| flag.variant == variant && flag.root == *root)
        .map(|(slot, _)| slot)
        .collect();
    (!flags.is_empty()).then_some(FlagAction::Payload { whole, flags })
}

/// Variant `variant` of the enum at `place`, as moves out of it name it: the only variant
/// of an enum goes without its name.
fn variant_place(adt: &shiba_typeck::AdtDef, place: &Place, variant: usize) -> Place {
    if adt.variants.len() == 1 {
        place.clone()
    } else {
        place.downcast(variant as u32)
    }
}

/// Which drops and flag assignments belong to each point of each block.
struct Planner<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    body: &'a Body,
    /// A parameter `Return` leaves alone.
    kept: Option<Local>,
    paths: &'a MovePaths,
    data: &'a MoveData,
    /// `drops[block][point]`, where `point == stmts.len()` is the terminator.
    drops: Vec<Vec<Vec<DropAction>>>,
    /// `sets[block][point]`: flag assignments to make before that point.
    sets: Vec<Vec<Vec<FlagAction>>>,
    /// `after[block]`: flag assignments once a `Call` has returned.
    after: Vec<Vec<FlagAction>>,
    /// The path each flag guards, in creation order.
    flags: Vec<(MovePathIndex, Local)>,
    slots: FxHashMap<MovePathIndex, usize>,
    /// `intact[slot]`: a second flag for a path that may be moved out of in
    /// part, cleared by such a move. The unwind table drops the whole place
    /// only under this one; the path's own flag still guards what is left.
    intact: FxHashMap<usize, usize>,
    /// The flag of each field of a partly moved place that has
    /// no path of its own, and of a partly moved box's allocation (keyed by
    /// the box): set with the parent's, cleared just before its own drop, so
    /// a panic in one field's drop still drops the fields after it.
    parts: FxHashMap<Place, usize>,
    /// The paths some statement moves out of.
    moved: Vec<bool>,
    /// The payload flags of a partly moved enum, in creation order.
    payload: Vec<PayloadFlag>,
    payload_slots: FxHashMap<Place, usize>,
    /// Flag slots by root local, ascending; built by `plan_updates`.
    by_local: FxHashMap<Local, Vec<usize>>,
    /// Intact-flag slots by root local, ascending.
    wholes_by_local: FxHashMap<Local, Vec<usize>>,
    /// The path of each assignment that drops its old value, by
    /// `(block, statement)`.
    dest_paths: FxHashMap<(usize, usize), Place>,
}

impl Planner<'_, '_> {
    fn plan(mut self) -> Self {
        for (index, block) in self.body.blocks.iter().enumerate() {
            let block_id = BlockId(index as u32);
            let points = block.stmts.len() + 1;
            self.drops.push(vec![Vec::new(); points]);
            self.sets.push(vec![Vec::new(); points]);
            for (stmt_index, stmt) in block.stmts.iter().enumerate() {
                let loc = Location {
                    block: block_id,
                    stmt: stmt_index,
                };
                let mut actions = Vec::new();
                match stmt {
                    Stmt::StorageDead(local) => {
                        if let Some(path) = self.paths.root(*local) {
                            self.place(path, loc, &mut actions);
                        }
                    }
                    Stmt::Assign(dest, _) => {
                        if let Some(path) = self.paths.path_of(dest) {
                            if self.data.maybe_init(path, loc) {
                                self.place(path, loc, &mut actions);
                                let place = self.paths.place(path).clone();
                                self.dest_paths.insert((index, stmt_index), place);
                            }
                        } else if self.holds_a_value(dest)
                            && needs_drop(self.ctxt, dest.ty(self.body, self.ctxt))
                        {
                            actions.push(DropAction::Replaced {
                                place: dest.clone(),
                            });
                        }
                    }
                    Stmt::StorageLive(_)
                    | Stmt::Mention(_)
                    | Stmt::FakeRead(_)
                    | Stmt::Ascribe(..)
                    | Stmt::Nop => {}
                }
                self.drops[index][stmt_index] = actions;
            }
            // A call overwrites its destination, so drops what it still holds
            // unless the call takes that value as an argument.
            if let Terminator::Call { dest, args, .. } = &block.term {
                let taken = args.iter().any(|arg| {
                    matches!(arg, Operand::Move(place) if place.local == dest.local
                        && (place.proj.starts_with(&dest.proj)
                            || dest.proj.starts_with(&place.proj)))
                });
                if let Some(path) = self.paths.path_of(dest).filter(|_| !taken) {
                    let loc = Location::terminator(self.body, block_id);
                    let mut actions = Vec::new();
                    self.place(path, loc, &mut actions);
                    self.drops[index][block.stmts.len()] = actions;
                }
            }
            if matches!(block.term, Terminator::Return) {
                let loc = Location::terminator(self.body, block_id);
                let mut actions = Vec::new();
                // Only a local that may still be initialized has a drop; a
                // match with many returning arms has many locals and returns.
                let mut roots: Vec<MovePathIndex> = self
                    .data
                    .maybe_init_paths(loc)
                    .filter(|&path| {
                        let place = self.paths.place(path);
                        place.proj.is_empty()
                            && place.local != Local::RETURN
                            && Some(place.local) != self.kept
                    })
                    .collect();
                // Paths sort by local, so this is the locals in reverse.
                roots.reverse();
                for path in roots {
                    self.place(path, loc, &mut actions);
                }
                self.drops[index][block.stmts.len()] = actions;
            }
        }
        self
    }

    /// Whether `place`, which has no move path, always holds a value: it is
    /// behind a reference or a `Box`, or is an element. A write through a
    /// raw pointer may be what initializes the memory, so it drops nothing.
    fn holds_a_value(&self, place: &Place) -> bool {
        let tcx = self.ctxt.tcx();
        let mut behind = false;
        for (at, proj) in place.proj.iter().enumerate() {
            match proj {
                Proj::Deref => {
                    let base = Place {
                        local: place.local,
                        proj: place.proj[..at].to_vec(),
                    };
                    // `std`'s `Box` is dereferenced through the pointer it
                    // holds. Known by identity: a user type called `Box`
                    // owns nothing behind its pointer.
                    let std_box = self.ctxt.lang_item("Box");
                    let boxed = |place: &Place| {
                        matches!(tcx.kind(place.ty(self.body, self.ctxt)),
                            TyKind::Adt(adt, _) if std_box == Some(adt))
                    };
                    let owner = match base.proj.split_last() {
                        Some((Proj::Field(0), rest)) => boxed(&Place {
                            local: base.local,
                            proj: rest.to_vec(),
                        }),
                        _ => false,
                    };
                    let raw =
                        matches!(tcx.kind_ref(base.ty(self.body, self.ctxt)), TyKind::Ptr(..));
                    if raw && !owner {
                        return false;
                    }
                    behind = true;
                }
                Proj::Index(_) | Proj::ConstIndex(_) => behind = true,
                Proj::Field(_) | Proj::Downcast(_) => {}
            }
        }
        behind
    }

    /// The drop actions for one path: nothing if it is definitely gone, a
    /// single drop, under a flag if it may be gone, when nothing below it was
    /// ever moved on its own, and otherwise the fields that may remain one at
    /// a time, an enum's behind a switch on its variant.
    fn place(&mut self, path: MovePathIndex, loc: Location, out: &mut Vec<DropAction>) {
        if !self.data.maybe_init(path, loc) {
            return;
        }
        let place = self.paths.place(path).clone();
        let ty = place.ty(self.body, self.ctxt);
        if !needs_drop(self.ctxt, ty) {
            return;
        }
        // Every place the unwind table may drop carries a flag, not only one
        // that may be gone: a place dropped unconditionally is dead after the
        // drop, and a panic there must not drop it a second time.
        let guard = Some(self.slot(path));
        let partly = self
            .paths
            .descendants(path)
            .any(|below| self.moved[below.index()]);
        if !partly || self.initialized(path, loc) {
            out.push(DropAction::Drop { place, guard });
            return;
        }
        if let Some(func) = self.box_free(&place) {
            // What is left of `*b`, then the allocation alone.
            let mut actions = Vec::new();
            self.field(place.deref(), guard, loc, &mut actions);
            actions.push(DropAction::Free { place, func });
            if let Some(guard) = guard {
                out.push(DropAction::Fields { guard, actions });
            }
            return;
        }
        let tcx = self.ctxt.tcx();
        let (variants, is_enum) = match tcx.kind(ty) {
            TyKind::Adt(def, _) => match self.ctxt.adt_def(def) {
                Some(adt) => (
                    adt.variants.iter().map(|v| v.fields.len()).collect(),
                    matches!(adt.kind, AdtKind::Enum),
                ),
                None => (Vec::new(), false),
            },
            TyKind::Tuple(items) => (vec![items.len()], false),
            _ => (Vec::new(), false),
        };
        if is_enum && variants.len() > 1 {
            // A part that is gone on every way here says which variant it is: a `match` that
            // returns from each arm needs only the drops of that arm's variant there.
            let known = (self.paths.descendants(path)).find_map(|below| {
                if !self.moved[below.index()] || self.data.maybe_init(below, loc) {
                    return None;
                }
                match self.paths.place(below).proj.get(place.proj.len()) {
                    Some(Proj::Downcast(variant)) => Some(*variant as usize),
                    _ => None,
                }
            });
            let mut arms = Vec::with_capacity(variants.len());
            for (variant, &count) in variants.iter().enumerate() {
                let base = place.downcast(variant as u32);
                let mut arm = Vec::new();
                if known.is_some_and(|known| known != variant) {
                    arms.push(arm);
                    continue;
                }
                for index in 0..count {
                    self.field(base.field(index as u32), None, loc, &mut arm);
                }
                arms.push(arm);
            }
            if arms.iter().any(|arm| !arm.is_empty()) {
                out.push(DropAction::Variants { place, guard, arms });
            }
            return;
        }
        // The parent's flag is tested once: each field clearing it would
        // skip the fields after it.
        let fields: Vec<Place> = match (&variants[..], tcx.kind(ty)) {
            (&[count], _) => (0..count).map(|i| place.field(i as u32)).collect(),
            (_, TyKind::Array(_, len)) => {
                self.array_order(&place, tcx.const_value(len).unwrap_or(0), loc)
            }
            _ => Vec::new(),
        };
        if !fields.is_empty() {
            let mut actions = Vec::new();
            for field in fields {
                self.field(field, guard, loc, &mut actions);
            }
            if let (false, Some(guard)) = (actions.is_empty(), guard) {
                out.push(DropAction::Fields { guard, actions });
            }
            return;
        }
        // A type whose remaining parts cannot be named drops the paths it
        // has and leaves the rest: a leak, not a double free.
        let children = self.children(path);
        for child in children {
            self.place(child, loc, out);
        }
    }

    /// The order rustc drops an array's remaining elements in — each
    /// maximal ascending run of consecutive ones, the rightmost run first.
    /// `[_, a, ..]` on `[D(9), D(10), D(11)]` therefore prints `11` then `9`,
    /// not `9` then `11`. A moved element separates two runs.
    ///
    /// "Remaining" is *definitely* initialized, not possibly: a refutable
    /// pattern leaves an element maybe-initialized on one path only, and rustc
    /// splits the run there instead of merging it with its neighbours. An
    /// element only partly there (a nested array with one field moved) is not
    /// a run at all; those drop after every run, in index order.
    fn array_order(&self, place: &Place, len: u64, loc: Location) -> Vec<Place> {
        let mut runs: Vec<Vec<Place>> = Vec::new();
        let mut run: Vec<Place> = Vec::new();
        let mut partial: Vec<Place> = Vec::new();
        fn flush(run: &mut Vec<Place>, runs: &mut Vec<Vec<Place>>) {
            if !run.is_empty() {
                runs.push(std::mem::take(run));
            }
        }
        for index in 0..len {
            let element = place.const_index(index);
            let Some(path) = self.paths.path_of(&element) else {
                // No path: nothing ever moved it, or nothing below it.
                run.push(element);
                continue;
            };
            let below = self
                .paths
                .descendants(path)
                .any(|child| self.data.maybe_uninit(child, loc));
            if !self.data.maybe_uninit(path, loc) && !below {
                run.push(element);
            } else if below || self.data.maybe_init(path, loc) {
                flush(&mut run, &mut runs);
                partial.push(element);
            } else {
                flush(&mut run, &mut runs);
            }
        }
        flush(&mut run, &mut runs);
        runs.into_iter().rev().flatten().chain(partial).collect()
    }

    /// `Box::free_moved` for `place`, a box whose `*place` is a path.
    fn box_free(&self, place: &Place) -> Option<Operand> {
        self.paths.path_of(&place.deref())?;
        let std_box = self.ctxt.lang_item("Box")?;
        let tcx = self.ctxt.tcx();
        let TyKind::Adt(adt, substs) = tcx.kind(place.ty(self.body, self.ctxt)) else {
            return None;
        };
        if adt != std_box {
            return None;
        }
        let pkg = self.ctxt.pkg();
        let def = self.ctxt.inherent_impls_of(adt).iter().find_map(|&impl_| {
            pkg.children(impl_).iter().copied().find(|&child| {
                let data = pkg.def(child);
                data.kind == DefKind::AssocFn && data.name.as_str() == "free_moved"
            })
        })?;
        Some(Operand::Const(Const {
            ty: tcx.intern(TyKind::FnDef(def, substs.clone())),
            kind: ConstKind::FnItem(def, substs),
            written: None,
        }))
    }

    /// Drop one field of a partly moved value: by its own path if it has
    /// one, and otherwise under its parent's guard, since nothing moved it.
    fn field(
        &mut self,
        field: Place,
        guard: Option<usize>,
        loc: Location,
        out: &mut Vec<DropAction>,
    ) {
        match self.paths.path_of(&field) {
            Some(child) => self.place(child, loc, out),
            None => {
                if needs_drop(self.ctxt, field.ty(self.body, self.ctxt)) {
                    out.push(match guard {
                        Some(table) => DropAction::Field {
                            place: field,
                            table,
                        },
                        None => DropAction::Drop {
                            place: field,
                            guard,
                        },
                    });
                }
            }
        }
    }

    /// Whether `path` and everything below it is definitely initialized.
    fn initialized(&self, path: MovePathIndex, loc: Location) -> bool {
        !self.data.maybe_uninit(path, loc)
            && !self
                .paths
                .descendants(path)
                .any(|below| self.data.maybe_uninit(below, loc))
    }

    /// The paths one projection below `path`.
    fn children(&self, path: MovePathIndex) -> Vec<MovePathIndex> {
        let place = self.paths.place(path);
        self.paths
            .descendants(path)
            .filter(|child| self.paths.place(*child).proj.len() == place.proj.len() + 1)
            .collect()
    }

    /// The flag guarding `path`, created on first use.
    fn slot(&mut self, path: MovePathIndex) -> usize {
        if let Some(&slot) = self.slots.get(&path) {
            return slot;
        }
        let slot = self.flags.len();
        let local = Local(self.body.locals.len() as u32 + slot as u32);
        self.flags.push((path, local));
        self.slots.insert(path, slot);
        slot
    }

    /// The flagged paths `action` drops whole.
    fn wholes(&self, action: &DropAction, out: &mut Vec<Place>) {
        match action {
            DropAction::Drop {
                place,
                guard: Some(slot),
            } => {
                if self.paths.place(self.flags[*slot].0) == place && !out.contains(place) {
                    out.push(place.clone());
                }
            }
            DropAction::Variants { arms, .. } => {
                for inner in arms.iter().flatten() {
                    self.wholes(inner, out);
                }
            }
            DropAction::Fields { actions, .. } => {
                for inner in actions {
                    self.wholes(inner, out);
                }
            }
            DropAction::Drop { .. }
            | DropAction::Replaced { .. }
            | DropAction::Field { .. }
            | DropAction::Free { .. } => {}
        }
    }

    /// A flag for every owned local a panic may find initialized, and
    /// for the struct and tuple parts of one that may be partly moved, so the
    /// unwind table knows exactly what is live at each panic.
    fn plan_unwind(mut self) -> Self {
        let mut panics = Vec::new();
        for (index, block) in self.body.blocks.iter().enumerate() {
            if matches!(
                block.term,
                Terminator::Call { .. } | Terminator::Assert { .. } | Terminator::Drop { .. }
            ) {
                panics.push(Location::terminator(self.body, BlockId(index as u32)));
            }
            // A drop may panic too.
            for (point, actions) in self.drops[index].iter().enumerate() {
                if !actions.is_empty() {
                    panics.push(Location {
                        block: BlockId(index as u32),
                        stmt: point,
                    });
                }
            }
        }
        if panics.is_empty() {
            return self;
        }
        for local in 1..self.body.locals.len() {
            let local = Local(local as u32);
            if Some(local) == self.kept {
                continue;
            }
            let Some(root) = self.paths.root(local) else {
                continue;
            };
            if !needs_drop(self.ctxt, self.body.local(local).ty) {
                continue;
            }
            if panics.iter().any(|&loc| self.data.maybe_init(root, loc)) {
                self.unwind_slots(root);
            }
        }
        self
    }

    /// One flag per droppable field of every partly moved enum: what is left of it once
    /// a part has gone. The unwind table can ask a flag, not a tag.
    fn plan_payload(mut self) -> Self {
        for index in 0..self.paths.len() {
            let path = MovePathIndex(index as u32);
            let place = self.paths.place(path).clone();
            // One in another's payload is a unit of that, planned before it, or leaks.
            if self.in_enum(&place) && !self.payload_slots.contains_key(&place) {
                continue;
            }
            if Some(place.local) == self.kept || place.local == Local::RETURN {
                continue;
            }
            let TyKind::Adt(def, _) = self.ctxt.tcx().kind(place.ty(self.body, self.ctxt)) else {
                continue;
            };
            let Some(adt) = self.ctxt.adt_def(def) else {
                continue;
            };
            if !matches!(adt.kind, AdtKind::Enum) {
                continue;
            }
            let partly = self
                .paths
                .descendants(path)
                .any(|below| self.moved[below.index()]);
            if !partly {
                continue;
            }
            for (field, variant) in self.payload_fields(&place).into_iter().flatten() {
                self.payload_slot(&field, (&place, variant));
            }
        }
        self
    }

    /// Whether `place` is in the payload of an enum.
    fn in_enum(&self, place: &Place) -> bool {
        (0..place.proj.len()).any(|len| {
            let above = Place {
                local: place.local,
                proj: place.proj[..len].to_vec(),
            };
            is_enum(self.ctxt, above.ty(self.body, self.ctxt))
        })
    }

    /// A move of `place` takes a part of the enum at `root`, whose flag is `whole`: set the
    /// payload flags of the variant that `place` is in.
    fn set_payload(&self, root: &Place, whole: Whole, place: &Place, out: &mut Vec<FlagAction>) {
        let variant = match place.proj.get(root.proj.len()) {
            Some(Proj::Downcast(variant)) => *variant,
            _ => 0,
        };
        out.extend(payload_action(&self.payload, (root, variant), whole));
    }

    /// A move out of `place`, an assignment to it or its `StorageDead` clears the
    /// payload flags of everything it holds: a new value is whole.
    fn clear_payload(&self, place: &Place, out: &mut Vec<FlagAction>) {
        let place = self.paths.canon(place);
        for slot in 0..self.payload.len() {
            let field = &self.payload[slot].place;
            // A move inside a flagged part also takes it down: it leaks the
            // rest on a panic rather than dropping what was moved.
            if field.local == place.local
                && (field.proj.starts_with(&place.proj) || place.proj.starts_with(&field.proj))
            {
                out.push(FlagAction::PayloadFlag(slot));
            }
        }
    }

    /// The payload flag of one enum field, created on first use.
    fn payload_slot(&mut self, field: &Place, (root, variant): (&Place, u32)) -> usize {
        if let Some(&slot) = self.payload_slots.get(field) {
            return slot;
        }
        let slot = self.payload.len();
        self.payload.push(PayloadFlag {
            place: field.clone(),
            root: root.clone(),
            variant,
            local: Local(0),
        });
        self.payload_slots.insert(field.clone(), slot);
        slot
    }

    /// Where the payload flags live, once every flag local is known.
    fn plan_payload_locals(mut self) -> Self {
        let base = self.body.locals.len() + self.flags.len();
        for (index, flag) in self.payload.iter_mut().enumerate() {
            flag.local = Local((base + index) as u32);
        }
        self
    }

    /// The flags `unwind_entries` reads for `path` and its parts.
    fn unwind_slots(&mut self, path: MovePathIndex) {
        self.slot(path);
        for child in self.unwind_children(path) {
            if let Some(child) = child.1 {
                self.unwind_slots(child);
            }
        }
    }

    /// When `path` may be partly moved and is a struct, tuple or array: each field
    /// or element that needs a drop, with its own path if it has one. Otherwise none
    /// (an enum's payload has its own flags).
    fn unwind_children(&self, path: MovePathIndex) -> Vec<(Place, Option<MovePathIndex>)> {
        let partly = self
            .paths
            .descendants(path)
            .any(|below| self.moved[below.index()]);
        if !partly {
            return Vec::new();
        }
        let place = self.paths.place(path).clone();
        // A box's content, then (`unwind_entries`) its allocation.
        if self.box_free(&place).is_some() {
            let content = place.deref();
            if !needs_drop(self.ctxt, content.ty(self.body, self.ctxt)) {
                return Vec::new();
            }
            return vec![(content.clone(), self.paths.path_of(&content))];
        }
        let ty = place.ty(self.body, self.ctxt);
        let tcx = self.ctxt.tcx();
        let count = match tcx.kind(ty) {
            TyKind::Adt(def, _) => match self.ctxt.adt_def(def) {
                Some(adt) if matches!(adt.kind, AdtKind::Struct(_)) && adt.variants.len() == 1 => {
                    adt.variants[0].fields.len()
                }
                _ => 0,
            },
            TyKind::Tuple(items) => items.len(),
            _ => 0,
        };
        let parts: Vec<Place> = match self.elements(&place, ty) {
            Some(elements) => elements,
            None => (0..count).map(|i| place.field(i as u32)).collect(),
        };
        (parts.into_iter())
            .filter(|field| needs_drop(self.ctxt, field.ty(self.body, self.ctxt)))
            .map(|field| {
                let path = self.paths.path_of(&field);
                (field, path)
            })
            .collect()
    }

    /// The elements of `place`, if its type `ty` is an array, in the order a panic drops
    /// them: the runs between those a move takes or breaks into, the last first. rustc's order
    /// differs where a move takes a part of an element.
    fn elements(&self, place: &Place, ty: Ty) -> Option<Vec<Place>> {
        let tcx = self.ctxt.tcx();
        let TyKind::Array(_, len) = tcx.kind(ty) else {
            return None;
        };
        let len = tcx.const_value(len).unwrap_or(0);
        let mut runs: Vec<Vec<Place>> = vec![Vec::new()];
        for index in 0..len {
            let element = place.const_index(index);
            let broken = self.paths.path_of(&element).is_some_and(|path| {
                self.moved[path.index()]
                    || (self.paths.descendants(path)).any(|below| self.moved[below.index()])
            });
            if broken {
                runs.extend([vec![element], Vec::new()]);
            } else if let Some(run) = runs.last_mut() {
                run.push(element);
            }
        }
        Some(runs.into_iter().rev().flatten().collect())
    }

    /// The frame's unwind table, in drop order: locals as their scopes end, those
    /// that no scope holds in reverse, a partly moved one's remaining fields in order.
    fn unwind_table(&self) -> Vec<UnwindDrop> {
        let mut out = Vec::new();
        let mut seen = FxHashSet::default();
        let rest = (1..self.body.locals.len() as u32).rev().map(Local);
        for local in self.body.deaths.iter().copied().chain(rest) {
            if !seen.insert(local) {
                continue;
            }
            let Some(root) = self.paths.root(local) else {
                continue;
            };
            if self.slots.contains_key(&root) && Some(local) != self.kept {
                self.unwind_entries(root, None, &mut out);
            }
        }
        out
    }

    /// `path` is live when its flag is set and `unless` is not. A partly
    /// moved one drops whole only while intact, and else drops its parts.
    fn unwind_entries(
        &self,
        path: MovePathIndex,
        unless: Option<Local>,
        out: &mut Vec<UnwindDrop>,
    ) {
        let place = self.paths.place(path).clone();
        if !needs_drop(self.ctxt, place.ty(self.body, self.ctxt)) {
            return;
        }
        let Some(&slot) = self.slots.get(&path) else {
            return;
        };
        let flag = self.flags[slot].1;
        let partly = self
            .paths
            .descendants(path)
            .any(|below| self.moved[below.index()]);
        if !partly {
            out.push(UnwindDrop {
                place,
                flag,
                unless,
                free: false,
                during: None,
                fill: None,
            });
            return;
        }
        let Some(&whole) = self.intact.get(&slot) else {
            return;
        };
        let intact = self.flags[whole].1;
        out.push(UnwindDrop {
            place: place.clone(),
            flag: intact,
            unless,
            free: false,
            during: None,
            fill: None,
        });
        // What is left of an enum's payload, field by field, each under the flag that
        // says the value holds its variant and the field is still there.
        if self.payload_fields(&place).is_some() {
            self.payload_entries(&place, intact, out);
            return;
        }
        let part = |place: &Place| self.parts.get(place).map_or(flag, |&at| self.flags[at].1);
        for (field, child) in self.unwind_children(path) {
            match child {
                Some(child) => self.unwind_entries(child, Some(intact), out),
                None => out.push(UnwindDrop {
                    flag: part(&field),
                    place: field,
                    unless: Some(intact),
                    free: false,
                    during: None,
                    fill: None,
                }),
            }
        }
        // What is left of `*b`, then the allocation alone.
        if self.box_free(&place).is_some() {
            out.push(UnwindDrop {
                flag: part(&place),
                place,
                unless: Some(intact),
                free: true,
                during: None,
                fill: None,
            });
        }
    }

    /// The entries of the payload of the enum at `place`, and of the enums in it that may
    /// be partly moved too; `whole` says that it is all there.
    fn payload_entries(&self, place: &Place, whole: Local, out: &mut Vec<UnwindDrop>) {
        for (field, _) in self.payload_fields(place).into_iter().flatten() {
            let Some(&slot) = self.payload_slots.get(&field) else {
                continue;
            };
            let flag = self.payload[slot].local;
            out.push(UnwindDrop {
                place: field.clone(),
                flag,
                unless: Some(whole),
                free: false,
                during: None,
                fill: None,
            });
            self.payload_entries(&field, flag, out);
        }
    }

    /// The fields of a partly moved enum that need a drop, by variant.
    fn payload_fields(&self, place: &Place) -> Option<Vec<(Place, u32)>> {
        let ty = place.ty(self.body, self.ctxt);
        let TyKind::Adt(def, _) = self.ctxt.tcx().kind(ty) else {
            return None;
        };
        let adt = self.ctxt.adt_def(def)?;
        if !matches!(adt.kind, AdtKind::Enum) {
            return None;
        }
        let mut out = Vec::new();
        for (variant, data) in adt.variants.iter().enumerate() {
            let base = variant_place(adt, place, variant);
            let mut units = Vec::new();
            for index in 0..data.fields.len() {
                let field = base.field(index as u32);
                if needs_drop(self.ctxt, field.ty(self.body, self.ctxt)) {
                    self.payload_units(field, &mut units);
                }
            }
            out.extend(units.into_iter().map(|unit| (unit, variant as u32)));
        }
        Some(out)
    }

    /// The parts of an enum field that get their own payload flag: the field
    /// itself, or, when a move takes a part of it, its droppable tuple or
    /// struct fields or array elements, recursively, so that move clears only its own flag.
    fn payload_units(&self, field: Place, out: &mut Vec<Place>) {
        let partly = self.paths.path_of(&field).is_some_and(|path| {
            self.paths
                .descendants(path)
                .any(|below| self.moved[below.index()])
        });
        let ty = field.ty(self.body, self.ctxt);
        let fields = |count: usize| (0..count).map(|i| field.field(i as u32)).collect();
        let parts: Option<Vec<Place>> = match self.ctxt.tcx().kind(ty) {
            _ if !partly => None,
            TyKind::Array(..) => self.elements(&field, ty),
            TyKind::Tuple(items) => Some(fields(items.len())),
            TyKind::Adt(def, _) if !has_drop_impl(self.ctxt, def) => self
                .ctxt
                .adt_def(def)
                .filter(|adt| matches!(adt.kind, AdtKind::Struct(..)))
                .map(|adt| fields(adt.variants[0].fields.len())),
            _ => None,
        };
        let Some(parts) = parts else {
            out.push(field);
            return;
        };
        for part in parts {
            if needs_drop(self.ctxt, part.ty(self.body, self.ctxt)) {
                self.payload_units(part, out);
            }
        }
    }

    /// Give every flagged path that may be partly moved its `intact` flag.
    fn plan_intact(mut self) -> Self {
        for slot in 0..self.flags.len() {
            let path = self.flags[slot].0;
            let partly = self
                .paths
                .descendants(path)
                .any(|below| self.moved[below.index()]);
            if partly {
                let whole = self.flags.len();
                let local = Local(self.body.locals.len() as u32 + whole as u32);
                self.flags.push((path, local));
                self.intact.insert(slot, whole);
            }
        }
        self
    }

    /// A flag for each part the unwind table drops of a partly
    /// moved place with no flag of its own. Its path is the parent's, so it
    /// is set and cleared with it, but a drop of what is left clears each
    /// one only as that part's drop starts.
    fn plan_parts(mut self) -> Self {
        let mut slots: Vec<usize> = self.intact.keys().copied().collect();
        slots.sort_unstable();
        for slot in slots {
            let path = self.flags[slot].0;
            let place = self.paths.place(path).clone();
            let mut parts: Vec<Place> = self
                .unwind_children(path)
                .into_iter()
                .filter(|(_, child)| child.is_none())
                .map(|(field, _)| field)
                .collect();
            if self.box_free(&place).is_some() {
                parts.push(place);
            }
            for part in parts {
                let at = self.flags.len();
                let local = Local(self.body.locals.len() as u32 + at as u32);
                self.flags.push((path, local));
                self.parts.insert(part, at);
            }
        }
        self
    }

    /// The flag assignments every statement implies: an assignment makes the
    /// flags under its place `true` and a move makes them `false`.
    fn plan_updates(mut self) -> Self {
        for (slot, (path, _)) in self.flags.iter().enumerate() {
            let local = self.paths.place(*path).local;
            self.by_local.entry(local).or_default().push(slot);
        }
        let mut wholes: Vec<usize> = self.intact.values().copied().collect();
        wholes.sort_unstable();
        for whole in wholes {
            let local = self.paths.place(self.flags[whole].0).local;
            self.wholes_by_local.entry(local).or_default().push(whole);
        }
        for (index, block) in self.body.blocks.iter().enumerate() {
            for (stmt_index, stmt) in block.stmts.iter().enumerate() {
                let mut sets = Vec::new();
                match stmt {
                    Stmt::Assign(dest, rvalue) => {
                        for place in moved_by_rvalue(rvalue) {
                            self.set_flags(place, false, &mut sets);
                            self.break_into(place, &mut sets);
                            self.clear_payload(place, &mut sets);
                        }
                        self.set_flags(dest, true, &mut sets);
                        self.mend(dest, &mut sets);
                        self.clear_payload(dest, &mut sets);
                    }
                    // The dead local's value was dropped: a later iteration or
                    // exit must not find its flags still set.
                    Stmt::StorageDead(local) => {
                        self.set_flags(&Place::new(*local), false, &mut sets);
                        self.clear_payload(&Place::new(*local), &mut sets);
                    }
                    Stmt::StorageLive(_)
                    | Stmt::Mention(_)
                    | Stmt::FakeRead(_)
                    | Stmt::Ascribe(..)
                    | Stmt::Nop => {}
                }
                self.sets[index][stmt_index + 1] = sets;
            }
            let position = block.stmts.len();
            let mut sets = Vec::new();
            for place in moved_by_terminator(&block.term) {
                self.set_flags(place, false, &mut sets);
                self.break_into(place, &mut sets);
                self.clear_payload(place, &mut sets);
            }
            self.sets[index][position].extend(sets);
            if let Terminator::Call { dest, .. } = &block.term {
                let mut sets = Vec::new();
                self.set_flags(dest, true, &mut sets);
                self.mend(dest, &mut sets);
                self.clear_payload(dest, &mut sets);
                self.after[index] = sets;
            }
        }
        // A parameter is live at entry, so the flags of its paths start set;
        // every other flag starts false (`Rewriter::initialise_flags`).
        let mut sets = Vec::new();
        for (slot, (path, _)) in self.flags.iter().enumerate() {
            let local = self.paths.place(*path).local.index();
            if local >= 1 && local <= self.body.arg_count {
                sets.push(FlagAction::Set(slot, true));
            }
        }
        self.sets[0][0].extend(sets);
        self
    }

    /// A move out of `place` leaves every path above it no longer intact.
    fn break_into(&self, place: &Place, out: &mut Vec<FlagAction>) {
        let place = self.paths.canon(place);
        let wholes = self.wholes_by_local.get(&place.local);
        visit(wholes.map_or(0, Vec::len));
        for &whole in wholes.into_iter().flatten() {
            let above = self.paths.place(self.flags[whole].0);
            if above.local == place.local
                && above.proj.len() < place.proj.len()
                && place.proj.starts_with(&above.proj)
            {
                self.set_payload(above, Whole::Flag(whole), &place, out);
                out.push(FlagAction::Set(whole, false));
            }
        }
        // Then the enums in a payload, from the outside in; `clear_payload` ends their own.
        let mut inside: Vec<(usize, &Place)> = (self.payload.iter().enumerate())
            .map(|(slot, flag)| (slot, &flag.place))
            .filter(|(_, above)| {
                above.local == place.local
                    && above.proj.len() < place.proj.len()
                    && place.proj.starts_with(&above.proj)
            })
            .collect();
        inside.sort_by_key(|(_, above)| above.proj.len());
        for (slot, above) in inside {
            self.set_payload(above, Whole::Payload(slot), &place, out);
        }
    }

    /// A write into a box's content that refills every part moved
    /// out of a place above it makes that place intact again, so a panic
    /// drops it whole.
    fn mend(&self, dest: &Place, out: &mut Vec<FlagAction>) {
        let dest = self.paths.canon(dest);
        if !dest.proj.contains(&Proj::Deref) {
            return;
        }
        for &whole in self.wholes_by_local.get(&dest.local).into_iter().flatten() {
            let path = self.flags[whole].0;
            let above = self.paths.place(path);
            let refilled = above.proj.len() < dest.proj.len()
                && dest.proj.starts_with(&above.proj)
                && self
                    .paths
                    .descendants(path)
                    .filter(|below| self.moved[below.index()])
                    .all(|below| self.paths.place(below).proj.starts_with(&dest.proj));
            if refilled {
                out.push(FlagAction::Set(whole, true));
            }
        }
    }

    fn set_flags(&self, place: &Place, value: bool, out: &mut Vec<FlagAction>) {
        let place = self.paths.canon(place);
        let slots = self.by_local.get(&place.local);
        visit(slots.map_or(0, Vec::len));
        for &slot in slots.into_iter().flatten() {
            let flag = self.paths.place(self.flags[slot].0);
            if flag.proj.starts_with(&place.proj) {
                out.push(FlagAction::Set(slot, value));
            }
        }
    }
}

/// Which paths some move in `body` moves out of.
/// Where a body moves out of `kept`, which it does not own; typeck's
/// closure kind must have made such a body `FnOnce`.
#[must_use]
pub fn kept_moves(body: &Body, data: &MoveData, kept: Local) -> Vec<Location> {
    (0..body.blocks.len())
        .flat_map(|block| data.moves_in(BlockId(block as u32)))
        .filter(|out| data.paths().place(out.path).local == kept)
        .map(|out| out.location)
        .collect()
}

fn moved_paths(body: &Body, data: &MoveData) -> Vec<bool> {
    let mut moved = vec![false; data.paths().len()];
    for block in 0..body.blocks.len() {
        for out in data.moves_in(BlockId(block as u32)) {
            moved[out.path.index()] = true;
        }
    }
    moved
}

/// The places `rvalue` moves out of.
fn moved_by_rvalue(rvalue: &Rvalue) -> Vec<&Place> {
    let mut out = Vec::new();
    match rvalue {
        Rvalue::Use(one)
        | Rvalue::Repeat(one, _)
        | Rvalue::UnOp(_, one)
        | Rvalue::Cast(_, one, _) => {
            push_move(one, &mut out);
        }
        Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
            push_move(left, &mut out);
            push_move(right, &mut out);
        }
        Rvalue::Aggregate(_, operands) => {
            for one in operands {
                push_move(one, &mut out);
            }
        }
        Rvalue::Ref(..) | Rvalue::AddrOf(..) | Rvalue::Len(_) | Rvalue::Discriminant(_) => {}
    }
    out
}

fn push_move<'a>(operand: &'a Operand, out: &mut Vec<&'a Place>) {
    if let Operand::Move(place) = operand {
        out.push(place);
    }
}

/// The places a terminator moves out of.
fn moved_by_terminator(term: &Terminator) -> Vec<&Place> {
    let operands: Vec<&Operand> = match term {
        Terminator::SwitchInt(one, _, _) => vec![one],
        Terminator::Assert { cond, .. } => vec![cond],
        Terminator::Call { func, args, .. } => {
            // The callee operand is moved too: `f()` takes the closure by value.
            let mut operands = vec![func];
            operands.extend(args.iter());
            operands
        }
        _ => Vec::new(),
    };
    operands
        .into_iter()
        .filter_map(|operand| match operand {
            Operand::Move(place) => Some(place),
            Operand::Copy(_) | Operand::Const(_) => None,
        })
        .collect()
}

/// Rebuilds the body with the planned drops inserted, splitting blocks.
struct Rewriter<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    body: &'a Body,
    drops: &'a [Vec<Vec<DropAction>>],
    sets: &'a [Vec<Vec<FlagAction>>],
    after: &'a [Vec<FlagAction>],
    flags: &'a [(MovePathIndex, Local)],
    intact: &'a FxHashMap<usize, usize>,
    parts: &'a FxHashMap<Place, usize>,
    /// The place each flag's path names.
    flag_places: Vec<Place>,
    /// The payload flags of a partly moved enum.
    payload: &'a [PayloadFlag],
    /// The places some point drops whole.
    wholes: &'a [Place],
    blocks: Vec<BasicBlock>,
    cur: usize,
    map: Vec<BlockId>,
    copied: Vec<usize>,
    /// `(call, landing)`: a call block whose successor sets flags first.
    landings: Vec<(usize, usize)>,
    /// The types of the locals the variant switches and frees added.
    tags: Vec<Ty>,
    /// The unwind table.
    unwind: Vec<UnwindDrop>,
    dest_paths: &'a FxHashMap<(usize, usize), Place>,
    /// Per assignment that drops, its flag, its place, its fill and
    /// its path.
    fills: Vec<(Local, Place, Fill, Option<Place>)>,
}

impl Rewriter<'_, '_> {
    fn run(mut self) -> Body {
        for (index, block) in self.body.blocks.iter().enumerate() {
            let first = self.open();
            self.map[index] = BlockId(first as u32);
            self.cur = first;
            let points = block.stmts.len();
            for position in 0..=points {
                let span = self.body.span_at(BlockId(index as u32), position);
                let sets = self.sets[index][position].clone();
                for action in &sets {
                    self.flag_action(action, span);
                }
                let actions = self.drops[index][position].clone();
                if let (Some(Stmt::Assign(dest, rvalue)), false) =
                    (block.stmts.get(position), actions.is_empty())
                {
                    let span = block.spans.get(position).copied().unwrap_or(span);
                    self.assignment(index, position, dest, rvalue, &actions, span);
                    continue;
                }
                for action in &actions {
                    self.drop_action(action, span);
                }
                if position < points {
                    let stmt = block.stmts[position].clone();
                    let span = block.spans.get(position).copied().unwrap_or(span);
                    self.blocks[self.cur].push(stmt, span);
                }
            }
            let block = &mut self.blocks[self.cur];
            block.term = self.body.blocks[index].term.clone();
            block.term_span = self.body.blocks[index].term_span;
            self.copied.push(self.cur);
            if let Terminator::Call { next, .. } = &self.body.blocks[index].term {
                if !self.after[index].is_empty() {
                    let span = self.body.blocks[index].term_span;
                    let call = self.cur;
                    let landing = self.open();
                    self.cur = landing;
                    for action in &self.after[index] {
                        let action = action.clone();
                        self.flag_action(&action, span);
                    }
                    self.blocks[landing].term = Terminator::Goto(*next);
                    self.blocks[landing].term_span = span;
                    self.copied.push(landing);
                    self.landings.push((call, landing));
                }
            }
        }
        for index in std::mem::take(&mut self.copied) {
            let term = self.blocks[index].term.clone();
            self.blocks[index].term = remap(&term, &self.map);
        }
        for (call, landing) in std::mem::take(&mut self.landings) {
            if let Terminator::Call { next, .. } = &mut self.blocks[call].term {
                *next = BlockId(landing as u32);
            }
        }
        self.front();
        self.initialise_flags();
        let mut locals = self.body.locals.clone();
        let bool_ty = self.ctxt.tcx().bool();
        for _ in self.flags {
            locals.push(LocalDecl {
                ty: bool_ty,
                mutable: true,
                name: None,
                span: self.body.span,
            });
        }
        for _ in self.payload {
            locals.push(LocalDecl {
                ty: bool_ty,
                mutable: true,
                name: None,
                span: self.body.span,
            });
        }
        for &ty in &self.tags {
            locals.push(LocalDecl {
                ty,
                mutable: true,
                name: None,
                span: self.body.span,
            });
        }
        self.leave_out_checks(&mut locals);
        Body {
            locals,
            blocks: self.blocks,
            arg_count: self.body.arg_count,
            span: self.body.span,
            guard_views: self.body.guard_views.clone(),
            fake_borrows: self.body.fake_borrows.clone(),
            annotated: self.body.annotated.clone(),
            unwind: std::mem::take(&mut self.unwind),
            promoted: self.body.promoted.clone(),
            // Its locations are the lowered body's; borrowck is done.
            written: None,
            deaths: Box::default(),
        }
    }

    /// Empties the blocks that were only for the region check, and takes the type off their
    /// locals, so that they need no room in the frame.
    fn leave_out_checks(&mut self, locals: &mut [LocalDecl]) {
        let checked =
            |local: u32| (self.body.promoted.iter()).any(|promoted| promoted.like.contains(&local));
        if (self.body.promoted.iter()).all(|promoted| promoted.like.is_empty()) {
            return;
        }
        for block in &mut self.blocks {
            if let Terminator::SwitchInt(Operand::Const(value), _, next) = &block.term {
                if matches!(value.kind, ConstKind::Bool(false)) {
                    block.term = Terminator::Goto(*next);
                }
            }
        }
        let mut runs = vec![false; self.blocks.len()];
        let mut stack = vec![BlockId(0)];
        while let Some(block) = stack.pop() {
            if !std::mem::replace(&mut runs[block.index()], true) {
                stack.extend(self.blocks[block.index()].term.successors());
            }
        }
        for (block, runs) in self.blocks.iter_mut().zip(runs) {
            if !runs {
                *block = BasicBlock::new();
                block.term = Terminator::Unreachable;
            }
        }
        for (index, local) in locals.iter_mut().enumerate() {
            if checked(index as u32) {
                local.ty = self.ctxt.tcx().unit();
            }
        }
        (self.unwind).retain(|drop| !checked(drop.place.local.0));
    }

    /// `dest = rvalue` dropping the old value (`actions`): `rvalue`
    /// first, then the drop under a flag the table's fill reads, so a panic
    /// in it leaves `dest` holding the new value.
    fn assignment(
        &mut self,
        index: usize,
        position: usize,
        dest: &Place,
        rvalue: &Rvalue,
        actions: &[DropAction],
        span: Span,
    ) {
        let tcx = self.ctxt.tcx();
        let ty = dest.ty(self.body, self.ctxt);
        let mut sets = Vec::new();
        for action in &self.sets[index][position + 1] {
            match action {
                FlagAction::Set(slot, value) => sets.push((self.flags[*slot].1, *value)),
                FlagAction::PayloadFlag(slot) => sets.push((self.payload[*slot].local, false)),
                FlagAction::Payload { .. } => {}
            }
        }
        let (from, stmt) = match rvalue {
            Rvalue::Use(Operand::Move(place)) if place.proj.is_empty() => {
                (place.local, Stmt::Assign(dest.clone(), rvalue.clone()))
            }
            _ => {
                let temp = self.tag(Some(ty));
                let eval = Stmt::Assign(Place::new(temp), rvalue.clone());
                self.blocks[self.cur].push(eval, span);
                for action in &self.sets[index][position + 1] {
                    if matches!(action, FlagAction::Payload { .. }) {
                        self.flag_action(action, span);
                    }
                }
                // What it moved is in `temp` now, which the table never drops.
                for &(flag, value) in &sets {
                    if !value {
                        self.clear(flag, span);
                    }
                }
                let value = Rvalue::Use(Operand::Move(Place::new(temp)));
                (temp, Stmt::Assign(dest.clone(), value))
            }
        };
        let place = if dest.proj.iter().any(|proj| matches!(proj, Proj::Index(_))) {
            let ptr = tcx.intern(TyKind::Ptr(shiba_ast::Mutability::Mut, ty));
            let at = self.tag(Some(ptr));
            let addr = Rvalue::AddrOf(shiba_ast::Mutability::Mut, dest.clone());
            self.blocks[self.cur].push(Stmt::Assign(Place::new(at), addr), span);
            Place::new(at).deref()
        } else {
            dest.clone()
        };
        let flag = self.tag(Some(tcx.bool()));
        let on = Const::bool(tcx.bool(), true);
        let set = Stmt::Assign(Place::new(flag), Rvalue::Use(Operand::Const(on)));
        self.blocks[self.cur].push(set, span);
        // The table drops what is left under `flag` alone, so a part that may be partly
        // moved is all there or in parts, never both: from here on in parts. An enum's
        // actions see to its own flag.
        let path = self.dest_paths.get(&(index, position)).cloned();
        if let Some(path) = &path {
            let mut inner: Vec<usize> = (self.intact.iter())
                .filter(|&(&slot, _)| {
                    let place = &self.flag_places[slot];
                    place.local == path.local
                        && place.proj.len() > path.proj.len()
                        && place.proj.starts_with(&path.proj)
                        && !is_enum(self.ctxt, place.ty(self.body, self.ctxt))
                })
                .map(|(_, &whole)| whole)
                .collect();
            inner.sort_unstable();
            for whole in inner {
                self.clear(self.flags[whole].1, span);
            }
        }
        for action in actions {
            self.drop_action(action, span);
        }
        self.clear(flag, span);
        self.blocks[self.cur].push(stmt, span);
        self.fills.push((flag, place, Fill { from, sets }, path));
    }

    /// The fills and what is left of the values they replace, first.
    fn front(&mut self) {
        let mut front = Vec::new();
        for (flag, place, fill, path) in &self.fills {
            let flag = *flag;
            if let Some(path) = path {
                for entry in &self.unwind {
                    if entry.place.local == path.local && entry.place.proj.starts_with(&path.proj) {
                        front.push(UnwindDrop {
                            unless: None,
                            during: Some(flag),
                            ..entry.clone()
                        });
                    }
                }
            }
            front.push(UnwindDrop {
                place: place.clone(),
                flag,
                unless: None,
                free: false,
                during: None,
                fill: Some(fill.clone()),
            });
        }
        front.append(&mut self.unwind);
        self.unwind = front;
    }

    /// Write a flag, or a partly moved enum's payload flags.
    fn flag_action(&mut self, action: &FlagAction, span: Span) {
        let bool_ty = self.ctxt.tcx().bool();
        match action {
            FlagAction::Set(slot, value) => {
                let flag = Place::new(self.flags[*slot].1);
                let value = Const::bool(bool_ty, *value);
                let stmt = Stmt::Assign(flag, Rvalue::Use(Operand::Const(value)));
                self.blocks[self.cur].push(stmt, span);
            }
            FlagAction::PayloadFlag(slot) => {
                let local = self.payload[*slot].local;
                let value = Const::bool(bool_ty, false);
                let stmt = Stmt::Assign(Place::new(local), Rvalue::Use(Operand::Const(value)));
                self.blocks[self.cur].push(stmt, span);
            }
            FlagAction::Payload { whole, flags } => {
                self.set_flags_if(self.whole(*whole), flags, span);
            }
        }
    }

    /// Set the payload flags `flags` if the flag `whole` is. If it is not, an earlier move
    /// left them right.
    fn set_flags_if(&mut self, whole: Local, flags: &[usize], span: Span) {
        let copy = |local: Local| Operand::Copy(Place::new(local));
        for &slot in flags {
            let local = self.payload[slot].local;
            let either = Rvalue::BinOp(BinOp::BitOr, copy(local), copy(whole));
            self.blocks[self.cur].push(Stmt::Assign(Place::new(local), either), span);
        }
    }

    fn set_variant_if(&mut self, whole: Local, root: (&Place, u32), span: Span) {
        let action = payload_action(self.payload, root, Whole::Flag(0));
        if let Some(FlagAction::Payload { flags, .. }) = action {
            self.set_flags_if(whole, &flags, span);
        }
    }

    /// The flag that says `place`, guarded by `guard`, is all there, if it has one.
    fn whole_of(&self, place: &Place, guard: Option<usize>) -> Option<Local> {
        let intact = guard.and_then(|slot| self.intact.get(&slot));
        let whole = intact.map(|&whole| Whole::Flag(whole)).or_else(|| {
            let slot = self.payload.iter().position(|flag| flag.place == *place);
            slot.map(Whole::Payload)
        })?;
        Some(self.whole(whole))
    }

    fn whole(&self, whole: Whole) -> Local {
        match whole {
            Whole::Flag(slot) => self.flags[slot].1,
            Whole::Payload(slot) => self.payload[slot].local,
        }
    }

    /// The index of the first tag local, after every flag local.
    fn tag_base(&self) -> usize {
        self.body.locals.len() + self.flags.len() + self.payload.len()
    }

    /// A new local after the flags, a `usize` unless `ty` says otherwise.
    fn tag(&mut self, ty: Option<Ty>) -> Local {
        let local = Local((self.tag_base() + self.tags.len()) as u32);
        let ty = ty.unwrap_or_else(|| self.ctxt.tcx().uint(UintTy::Usize));
        self.tags.push(ty);
        local
    }

    /// The next block, which is always fresh and so needs no remapping.
    fn open(&mut self) -> usize {
        self.blocks.push(BasicBlock::new());
        self.blocks.len() - 1
    }

    /// End the current block with `term`, pointing at a fresh successor.
    fn end(&mut self, term: impl FnOnce(BlockId) -> Terminator, span: Span) {
        let next = self.open();
        let block = &mut self.blocks[self.cur];
        block.term = term(BlockId(next as u32));
        block.term_span = span;
        self.cur = next;
    }

    fn drop_action(&mut self, action: &DropAction, span: Span) {
        match action {
            DropAction::Drop { place, guard: None } => {
                let place = place.clone();
                self.clear_payload(&place, span);
                self.end(
                    |next| Terminator::Drop {
                        place,
                        guard: DropGuard::Unplanned,
                        next,
                    },
                    span,
                );
            }
            DropAction::Replaced { place } => {
                let place = place.clone();
                self.end(
                    |next| Terminator::Drop {
                        place,
                        guard: DropGuard::Unplanned,
                        next,
                    },
                    span,
                );
            }
            // The drop itself jumps to the join, so needs no block of its own.
            DropAction::Drop {
                place,
                guard: Some(slot),
            } => {
                let flag = Place::new(self.flags[*slot].1);
                let drop_block = self.open();
                let skip = self.open();
                let block = &mut self.blocks[self.cur];
                block.term = Terminator::SwitchInt(
                    Operand::Copy(flag.clone()),
                    vec![(0, BlockId(skip as u32))],
                    BlockId(drop_block as u32),
                );
                block.term_span = span;
                // Cleared first, so a panic inside the drop itself cannot let
                // the unwind table drop the place a second time.
                let clear = Const::bool(self.ctxt.tcx().bool(), false);
                self.blocks[drop_block]
                    .push(Stmt::Assign(flag, Rvalue::Use(Operand::Const(clear))), span);
                // And every flag below it, a part's or a refilled
                // path's: the table must not drop a part of it again.
                self.cur = drop_block;
                let below: Vec<Local> = self
                    .flag_places
                    .iter()
                    .enumerate()
                    .filter(|&(at, above)| {
                        !self.intact.is_empty()
                            && at != *slot
                            && above.local == place.local
                            && above.proj.starts_with(&place.proj)
                    })
                    .map(|(at, _)| self.flags[at].1)
                    .collect();
                for local in below {
                    self.clear(local, span);
                }
                // The table asks the `intact` flag of a whole place, if it
                // has one: a part moved out must not be dropped again.
                let mut guard = DropGuard::Flag(self.flags[*slot].1);
                let whole = self
                    .intact
                    .get(slot)
                    .filter(|_| self.wholes.contains(place));
                if let Some(&whole) = whole {
                    let table = self.flags[whole].1;
                    guard = DropGuard::Flag(table);
                    let clear = Const::bool(self.ctxt.tcx().bool(), false);
                    let stmt = Stmt::Assign(Place::new(table), Rvalue::Use(Operand::Const(clear)));
                    self.blocks[drop_block].push(stmt, span);
                }
                // A part of a place that is also dropped whole: the table
                // would drop it twice, so it leaks there instead.
                let part = self.wholes.iter().any(|above| {
                    above.local == place.local
                        && above.proj.len() < place.proj.len()
                        && place.proj.starts_with(&above.proj)
                });
                if part {
                    guard = DropGuard::Unplanned;
                }
                for local in self.payload_clears(place) {
                    let value = Const::bool(self.ctxt.tcx().bool(), false);
                    let stmt = Stmt::Assign(Place::new(local), Rvalue::Use(Operand::Const(value)));
                    self.blocks[drop_block].push(stmt, span);
                }
                let block = &mut self.blocks[drop_block];
                block.term = Terminator::Drop {
                    place: place.clone(),
                    guard,
                    next: BlockId(skip as u32),
                };
                block.term_span = span;
                self.cur = skip;
            }
            DropAction::Variants { place, guard, arms } => {
                let place = place.clone();
                self.guarded(*guard, span, |this| {
                    // What is left is dropped here part by part, and each drop clears the
                    // flag of its part: if one panics, the table drops the others.
                    let whole = this.whole_of(&place, *guard);
                    if whole.is_none() {
                        this.clear_payload(&place, span);
                    }
                    this.variants(&place, whole, arms, span);
                });
            }
            DropAction::Fields { guard, actions } => {
                self.guarded(Some(*guard), span, |this| {
                    // What is left is dropped here; the table must not
                    // drop the place whole if one of these drops panics.
                    let place = this.flag_places[*guard].clone();
                    if let Some(whole) = this.whole_of(&place, Some(*guard)) {
                        // An enum with one variant.
                        this.set_variant_if(whole, (&place, 0), span);
                        this.clear(whole, span);
                    }
                    for action in actions {
                        this.drop_action(action, span);
                    }
                });
            }
            DropAction::Free { place, func } => {
                if let Some(&at) = self.parts.get(place) {
                    self.clear(self.flags[at].1, span);
                }
                let dest = Place::new(self.tag(Some(self.ctxt.tcx().unit())));
                let (func, args) = (func.clone(), vec![Operand::Move(place.clone())]);
                self.end(
                    |next| Terminator::Call {
                        func,
                        args,
                        dest,
                        next,
                    },
                    span,
                );
            }
            DropAction::Field { place, table } => {
                let part = self.wholes.iter().any(|above| {
                    above.local == place.local
                        && above.proj.len() < place.proj.len()
                        && place.proj.starts_with(&above.proj)
                });
                let own = self.parts.get(place).map(|&at| self.flags[at].1);
                let guard = if part {
                    DropGuard::Unplanned
                } else {
                    DropGuard::Flag(own.unwrap_or(self.flags[*table].1))
                };
                if let Some(own) = own {
                    self.clear(own, span);
                }
                let place = place.clone();
                self.clear_payload(&place, span);
                self.end(|next| Terminator::Drop { place, guard, next }, span);
            }
        }
    }

    /// Clear the flag `local` at the current point.
    fn clear(&mut self, local: Local, span: Span) {
        let value = Const::bool(self.ctxt.tcx().bool(), false);
        let stmt = Stmt::Assign(Place::new(local), Rvalue::Use(Operand::Const(value)));
        self.blocks[self.cur].push(stmt, span);
    }

    /// Run `inner` only when the flag in `guard`, if any, is set.
    fn guarded(&mut self, guard: Option<usize>, span: Span, inner: impl FnOnce(&mut Self)) {
        let Some(slot) = guard else {
            inner(self);
            return;
        };
        let flag = Place::new(self.flags[slot].1);
        let body = self.open();
        let skip = self.open();
        let block = &mut self.blocks[self.cur];
        block.term = Terminator::SwitchInt(
            Operand::Copy(flag.clone()),
            vec![(0, BlockId(skip as u32))],
            BlockId(body as u32),
        );
        block.term_span = span;
        self.cur = body;
        // Cleared before the guarded drops run, for the same reason as above.
        let clear = Const::bool(self.ctxt.tcx().bool(), false);
        self.blocks[body].push(Stmt::Assign(flag, Rvalue::Use(Operand::Const(clear))), span);
        inner(self);
        let block = &mut self.blocks[self.cur];
        block.term = Terminator::Goto(BlockId(skip as u32));
        block.term_span = span;
        self.cur = skip;
    }

    /// The payload flags a drop of `place` takes down, so a later panic
    /// does not drop a field of a value this frame no longer holds.
    fn payload_clears(&self, place: &Place) -> Vec<Local> {
        self.payload
            .iter()
            .filter(|flag| {
                flag.place.local == place.local
                    && (flag.place.proj.starts_with(&place.proj)
                        || place.proj.starts_with(&flag.place.proj))
            })
            .map(|flag| flag.local)
            .collect()
    }

    /// [`payload_clears`], written at the current point.
    fn clear_payload(&mut self, place: &Place, span: Span) {
        let bool_ty = self.ctxt.tcx().bool();
        for local in self.payload_clears(place) {
            let value = Const::bool(bool_ty, false);
            let stmt = Stmt::Assign(Place::new(local), Rvalue::Use(Operand::Const(value)));
            self.blocks[self.cur].push(stmt, span);
        }
    }

    /// Switch on the variant `place` holds and run that variant's drops; the flag
    /// `whole` says that the enum is all there.
    fn variants(
        &mut self,
        place: &Place,
        whole: Option<Local>,
        arms: &[Vec<DropAction>],
        span: Span,
    ) {
        let ty = place.ty(self.body, self.ctxt);
        let tag = self.tag(Some(self.ctxt.tag_test(ty, 0).0));
        let read = Stmt::Assign(Place::new(tag), Rvalue::Discriminant(place.clone()));
        self.blocks[self.cur].push(read, span);
        let switch = self.cur;
        let join = self.open();
        let mut targets = Vec::new();
        for (variant, arm) in arms.iter().enumerate() {
            if arm.is_empty() {
                continue;
            }
            let start = self.open();
            targets.push((self.ctxt.tag_test(ty, variant).1, BlockId(start as u32)));
            self.cur = start;
            if let Some(whole) = whole {
                self.set_variant_if(whole, (place, variant as u32), span);
                self.clear(whole, span);
            }
            for action in arm {
                self.drop_action(action, span);
            }
            let block = &mut self.blocks[self.cur];
            block.term = Terminator::Goto(BlockId(join as u32));
            block.term_span = span;
        }
        let block = &mut self.blocks[switch];
        block.term = Terminator::SwitchInt(
            Operand::Copy(Place::new(tag)),
            targets,
            BlockId(join as u32),
        );
        block.term_span = span;
        self.cur = join;
        // And where the variant had nothing to drop.
        if let Some(whole) = whole {
            self.clear(whole, span);
        }
    }

    /// A flag starts out `false`: it is set `true` where the place is
    /// assigned.
    fn initialise_flags(&mut self) {
        let entry = self.map[0].index();
        let bool_ty = self.ctxt.tcx().bool();
        let span = self.body.span;
        let mut stmts = Vec::new();
        let mut spans = Vec::new();
        for (_, local) in self.flags {
            stmts.push(Stmt::StorageLive(*local));
            spans.push(span);
            let value = Const::bool(bool_ty, false);
            let assign = Stmt::Assign(Place::new(*local), Rvalue::Use(Operand::Const(value)));
            stmts.push(assign);
            spans.push(span);
        }
        for &(flag, ..) in &self.fills {
            let value = Const::bool(bool_ty, false);
            stmts.push(Stmt::Assign(
                Place::new(flag),
                Rvalue::Use(Operand::Const(value)),
            ));
            spans.push(span);
        }
        for flag in self.payload {
            stmts.push(Stmt::StorageLive(flag.local));
            spans.push(span);
            let value = Const::bool(bool_ty, false);
            let assign = Stmt::Assign(Place::new(flag.local), Rvalue::Use(Operand::Const(value)));
            stmts.push(assign);
            spans.push(span);
        }
        stmts.extend(std::mem::take(&mut self.blocks[entry].stmts));
        spans.extend(std::mem::take(&mut self.blocks[entry].spans));
        self.blocks[entry].stmts = stmts;
        self.blocks[entry].spans = spans;
    }
}

/// Point every successor at the block that now holds it.
fn remap(term: &Terminator, map: &[BlockId]) -> Terminator {
    let to = |block: BlockId| map[block.index()];
    match term {
        Terminator::Goto(next) => Terminator::Goto(to(*next)),
        Terminator::SwitchInt(operand, targets, otherwise) => Terminator::SwitchInt(
            operand.clone(),
            targets
                .iter()
                .map(|(value, block)| (*value, to(*block)))
                .collect(),
            to(*otherwise),
        ),
        Terminator::Call {
            func,
            args,
            dest,
            next,
        } => Terminator::Call {
            func: func.clone(),
            args: args.clone(),
            dest: dest.clone(),
            next: to(*next),
        },
        Terminator::Drop { place, guard, next } => Terminator::Drop {
            place: place.clone(),
            guard: *guard,
            next: to(*next),
        },
        Terminator::Assert {
            cond,
            expected,
            code,
            index,
            next,
        } => Terminator::Assert {
            cond: cond.clone(),
            expected: *expected,
            code,
            index: index.clone(),
            next: to(*next),
        },
        Terminator::Return => Terminator::Return,
        Terminator::Unreachable => Terminator::Unreachable,
    }
}
