//! Move checking: the initialisation analyses and the `E08` diagnostics.

use std::rc::Rc;

use rustc_hash::FxHashMap;
use shiba_ast::Mutability;
use shiba_diag::{codes, Diagnostic, ErrorSink, Fix};
use shiba_hir::{DefId, DefKind};
use shiba_sir::{AggKind, BlockId, Body, Local, Operand, Place, Proj, Rvalue, Stmt, Terminator};
use shiba_span::Span;
use shiba_typeck::{is_copy, GlobalCtxt};
use shiba_types::{Ty, TyCtxt, TyKind};

use crate::bitset::{BitRow, BitSet};
use crate::dataflow::{analyze, Analysis, Direction, Location, Results};
use crate::liveness::{Held, Unwinding};
use crate::places::{MovePathIndex, MovePaths};

/// The repair for an assignment through an immutable parameter, which has no
/// `mut` to insert.
const ARGUMENT_LABEL: &str =
    "an argument cannot be declared `mut`; take it as `&mut T`, or bind it to a new name";

/// A move out of a place.
#[derive(Debug, Clone, Copy)]
pub struct MoveOut {
    /// The path that was moved.
    pub path: MovePathIndex,
    /// Where the move happened.
    pub location: Location,
}

/// What borrowck learned about moves, for drop elaboration.
pub struct MoveData {
    paths: MovePaths,
    moves: Vec<Vec<MoveOut>>,
    uninit: Results,
    init: Rc<Results>,
}

impl MoveData {
    /// Every place a move can move out of.
    #[must_use]
    pub fn paths(&self) -> &MovePaths {
        &self.paths
    }

    /// The moves out of each block, in program order.
    #[must_use]
    pub fn moves_in(&self, block: BlockId) -> &[MoveOut] {
        &self.moves[block.index()]
    }

    /// Whether `path` may be uninitialized at `loc`.
    #[must_use]
    pub fn maybe_uninit(&self, path: MovePathIndex, loc: Location) -> bool {
        self.uninit
            .before(loc)
            .is_some_and(|set| set.contains(path.0))
    }

    /// Whether `path` may be initialized at `loc`.
    #[must_use]
    pub fn maybe_init(&self, path: MovePathIndex, loc: Location) -> bool {
        self.init
            .before(loc)
            .is_some_and(|set| set.contains(path.0))
    }

    /// Every path that may be initialized at `loc`, in index order.
    pub fn maybe_init_paths(&self, loc: Location) -> impl Iterator<Item = MovePathIndex> + '_ {
        self.init
            .before(loc)
            .into_iter()
            .flat_map(|set| set.iter().map(MovePathIndex))
    }
}

/// Check one body for moved and uninitialized values.
pub fn check_body(ctxt: &GlobalCtxt<'_>, body: &Body) -> (MoveData, ErrorSink) {
    check_body_of(ctxt, body, None)
}

/// `check_body` for the body of `owner`, whose signature names its regions.
pub fn check_body_of(
    ctxt: &GlobalCtxt<'_>,
    body: &Body,
    owner: Option<DefId>,
) -> (MoveData, ErrorSink) {
    let (data, sink, _, _) =
        check_inner(ctxt, body, (owner, None), None, &crate::Closures::default());
    (data, sink)
}

/// `check_body_of` given what the package's closures return (
/// `Closures`), and, for a closure passed for a higher-ranked `Fn`
/// bound, its parameter types as the bound declares them (`hr`).
/// A closure's body names its closure (`closure`, whose function's
/// bounds it sees).
pub fn check_body_full(
    ctxt: &GlobalCtxt<'_>,
    body: &Body,
    owner: Option<DefId>,
    closure: Option<DefId>,
    hr: Option<&[Vec<Ty>]>,
    facts: &crate::Closures,
) -> (MoveData, ErrorSink, Vec<(Span, String)>, Vec<Diagnostic>) {
    check_inner(ctxt, body, (owner, closure), hr, facts)
}

fn check_inner(
    ctxt: &GlobalCtxt<'_>,
    body: &Body,
    (owner, closure): (Option<DefId>, Option<DefId>),
    hr: Option<&[Vec<Ty>]>,
    facts: &crate::Closures,
) -> (MoveData, ErrorSink, Vec<(Span, String)>, Vec<Diagnostic>) {
    let paths = MovePaths::build(body, ctxt);
    let uninit = analyze(
        body,
        &Init {
            paths: &paths,
            uninit: true,
        },
    );
    let init = analyze(
        body,
        &Init {
            paths: &paths,
            uninit: false,
        },
    );
    // Only a type with a part that may hold a borrow has loans its drop could read.
    let mut seen: FxHashMap<_, bool> = FxHashMap::default();
    let drops: Vec<bool> = body
        .locals
        .iter()
        .map(|decl| {
            *seen.entry(decl.ty).or_insert_with(|| {
                crate::loans::may_borrow(ctxt.tcx(), decl.ty)
                    && (crate::drops::drop_parts(ctxt, decl.ty).iter())
                        .any(|&part| crate::loans::may_borrow(ctxt.tcx(), part))
            })
        })
        .collect();
    let unwinding = unwinding(ctxt, body, &paths, &init, &drops);
    let init = Rc::new(init);
    let holders: FxHashMap<Local, Vec<u32>> = (0..body.locals.len() as u32)
        .map(Local)
        .filter(|local| drops[local.index()])
        .filter_map(|local| {
            let all = paths.subtree(paths.root(local)?);
            Some((local, all.map(|path| path.0).collect()))
        })
        .collect();
    let of_init = Rc::clone(&init);
    let held = || {
        (!holders.is_empty()).then(|| Held {
            init: Rc::clone(&of_init),
            paths: holders.clone(),
        })
    };
    let live = {
        let moved = rustc_hash::FxHashSet::default();
        crate::liveness::liveness_unmoved(body, drops.clone(), moved, &unwinding, (held(), None))
    };
    let mut checker = Checker {
        ctxt,
        body,
        paths,
        uninit,
        init,
        moves: vec![Vec::new(); body.blocks.len()],
        sites: FxHashMap::default(),
        reach: FxHashMap::default(),
        reported: Vec::new(),
        sink: ErrorSink::new(),
    };
    checker.run();
    // NLL's liveness, which knows a moved-out local's storage end is
    // not a read.
    let unmoved = {
        let mut moved = rustc_hash::FxHashSet::default();
        for block in body.reverse_postorder() {
            for (stmt, statement) in body.block(block).stmts.iter().enumerate() {
                let Stmt::StorageDead(local) = statement else {
                    continue;
                };
                let loc = Location { block, stmt };
                let held = checker.paths.root(*local).is_none_or(|root| {
                    checker.paths.subtree(root).any(|path| {
                        checker
                            .init
                            .before(loc)
                            .is_some_and(|set| set.contains(path.0))
                    })
                });
                if !held {
                    moved.insert(loc);
                }
            }
        }
        crate::liveness::liveness_unmoved(body, drops, moved, &unwinding, (held(), Some(&live)))
    };
    let (mut sink, regions, deferred) = crate::loans::check(
        body,
        ctxt,
        &checker.paths,
        (&live, Some(&unmoved), &unwinding),
        (owner, closure),
        hr,
        facts,
    );
    crate::higher::check_calls(body, ctxt, &mut sink);
    crate::higher::check_fn_types(body, ctxt, closure.or(owner), facts, &mut sink);
    sink.extend(checker.sink.take());
    // The region errors come back to the driver, which emits them once
    // every body of the item is checked: the same fault is reported by a fn's
    // body and by its closure's, and only there is both visible.
    // A body the loan checks already faulted reports only theirs: the region
    // check names the same fault at the borrow's origin, not at its use.
    let regions = if sink.has_errors() {
        Vec::new()
    } else {
        regions
    };
    sink.sort();
    let data = MoveData {
        paths: checker.paths,
        moves: checker.moves,
        uninit: checker.uninit,
        init: checker.init,
    };
    (data, sink, regions, deferred)
}

/// Per point that may panic, the locals of `drops` that may hold a value there, but for
/// what a call takes: a panic drops them. A call and an `Assert` may panic, and so may
/// a destructor, which runs where a scope ends and where a value is replaced.
fn unwinding(
    ctxt: &GlobalCtxt<'_>,
    body: &Body,
    paths: &MovePaths,
    init: &Results,
    drops: &[bool],
) -> Unwinding {
    let mut out = Unwinding::default();
    let held: Vec<(Local, MovePathIndex)> = (0..body.locals.len() as u32)
        .map(Local)
        .filter(|local| drops[local.index()])
        .filter_map(|local| Some((local, paths.root(local)?)))
        .collect();
    if held.is_empty() {
        return out;
    }
    let mut runs: FxHashMap<_, bool> = FxHashMap::default();
    let mut runs_code = |place: &Place, before: BitRow<'_>| {
        paths
            .path_of(place)
            .is_none_or(|path| paths.subtree(path).any(|path| before.contains(path.0)))
            && *(runs.entry(place.ty(body, ctxt)))
                .or_insert_with_key(|&ty| crate::drops::drop_uses(ctxt, ty))
    };
    let analysis = Init {
        paths,
        uninit: false,
    };
    for block in body.reverse_postorder() {
        let data = body.block(block);
        for stmt in 0..=data.stmts.len() {
            let loc = Location { block, stmt };
            let Some(before) = init.before(loc) else {
                continue;
            };
            let mut state = before.to_set();
            let panics = match data.stmts.get(stmt) {
                Some(Stmt::StorageDead(local)) => {
                    let place = Place::new(*local);
                    let panics = runs_code(&place, before);
                    if let Some(root) = paths.root(*local) {
                        analysis.make_uninit(&mut state, root);
                    }
                    panics
                }
                Some(Stmt::Assign(dest, rvalue)) => {
                    let panics = runs_code(dest, before);
                    analysis.rvalue(&mut state, rvalue);
                    panics
                }
                Some(_) => false,
                None => match &data.term {
                    Terminator::Call { func, args, .. } => {
                        analysis.operand(&mut state, func);
                        for arg in args {
                            analysis.operand(&mut state, arg);
                        }
                        true
                    }
                    Terminator::Assert { .. } => true,
                    _ => false,
                },
            };
            if !panics {
                continue;
            }
            let locals: Vec<Local> = (held.iter())
                .filter(|(_, root)| paths.subtree(*root).any(|path| state.contains(path.0)))
                .map(|&(local, _)| local)
                .collect();
            if !locals.is_empty() {
                out.insert(loc, locals);
            }
        }
    }
    out
}

/// The `MaybeUninit` analysis, and its dual `MaybeInit`.
struct Init<'a> {
    paths: &'a MovePaths,
    /// `true` tracks paths that may be uninitialized, `false` those that may
    /// be initialized.
    uninit: bool,
}

impl Init<'_> {
    /// A path and everything below it become uninitialized.
    fn make_uninit(&self, state: &mut BitSet, path: MovePathIndex) {
        for path in self.paths.subtree(path) {
            if self.uninit {
                state.insert(path.0);
            } else {
                state.remove(path.0);
            }
        }
    }

    /// A path and everything below it become initialized.
    fn make_init(&self, state: &mut BitSet, path: MovePathIndex) {
        for path in self.paths.subtree(path) {
            if self.uninit {
                state.remove(path.0);
            } else {
                state.insert(path.0);
            }
        }
    }

    /// A local goes out of scope: neither analysis claims anything about it.
    fn forget(&self, state: &mut BitSet, path: MovePathIndex) {
        for path in self.paths.subtree(path) {
            state.remove(path.0);
        }
    }

    fn operand(&self, state: &mut BitSet, operand: &Operand) {
        if let Operand::Move(place) = operand {
            if let Some(path) = self.paths.path_of(place) {
                self.make_uninit(state, path);
            }
        }
    }

    fn rvalue(&self, state: &mut BitSet, rvalue: &Rvalue) {
        match rvalue {
            Rvalue::Use(operand) | Rvalue::Repeat(operand, _) => self.operand(state, operand),
            Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
                self.operand(state, left);
                self.operand(state, right);
            }
            Rvalue::UnOp(_, operand) | Rvalue::Cast(_, operand, _) => self.operand(state, operand),
            Rvalue::Aggregate(_, operands) => {
                for operand in operands {
                    self.operand(state, operand);
                }
            }
            Rvalue::Ref(_, _) | Rvalue::AddrOf(_, _) | Rvalue::Len(_) | Rvalue::Discriminant(_) => {
            }
        }
    }
}

impl Analysis for Init<'_> {
    fn direction(&self) -> Direction {
        Direction::Forward
    }

    fn bits(&self, _body: &Body) -> usize {
        self.paths.len()
    }

    fn seed(&self, body: &Body) -> BitSet {
        let mut state = BitSet::new(self.paths.len());
        if self.uninit {
            for path in 0..self.paths.len() {
                state.insert(path as u32);
            }
        }
        for index in 0..body.arg_count {
            if let Some(root) = self.paths.root(Local(index as u32 + 1)) {
                self.make_init(&mut state, root);
            }
        }
        state
    }

    fn transfer(&self, body: &Body, loc: Location, state: &mut BitSet) {
        let block = body.block(loc.block);
        let Some(stmt) = block.stmts.get(loc.stmt) else {
            match &block.term {
                Terminator::SwitchInt(operand, _, _) => self.operand(state, operand),
                Terminator::Assert { cond, .. } => self.operand(state, cond),
                Terminator::Call {
                    func, args, dest, ..
                } => {
                    self.operand(state, func);
                    for arg in args {
                        self.operand(state, arg);
                    }
                    if let Some(path) = self.paths.path_of(dest) {
                        self.make_init(state, path);
                    }
                }
                Terminator::Drop { .. }
                | Terminator::Goto(_)
                | Terminator::Return
                | Terminator::Unreachable => {}
            }
            return;
        };
        match stmt {
            Stmt::Assign(dest, rvalue) => {
                self.rvalue(state, rvalue);
                if let Some(path) = self.paths.path_of(dest) {
                    self.make_init(state, path);
                }
            }
            Stmt::StorageLive(local) => {
                if let Some(root) = self.paths.root(*local) {
                    self.make_uninit(state, root);
                }
            }
            Stmt::StorageDead(local) => {
                if let Some(root) = self.paths.root(*local) {
                    self.forget(state, root);
                }
            }
            // A mention is no use, so it neither reads a moved value
            // nor initialises one.
            Stmt::Mention(_) | Stmt::FakeRead(_) | Stmt::Ascribe(..) | Stmt::Nop => {}
        }
    }
}

/// Why a place may not be written.
enum Denied {
    /// It is behind a `&` reference.
    Shared,
    /// It is behind a `*const` pointer, which rustc names as such.
    ConstPtr,
    /// Its binding is not `mut`.
    Binding,
}

struct Checker<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    body: &'a Body,
    paths: MovePaths,
    uninit: Results,
    init: Rc<Results>,
    moves: Vec<Vec<MoveOut>>,
    /// Where each path was first moved, for the "value moved here" label.
    sites: FxHashMap<MovePathIndex, Location>,
    /// Which blocks reach which, so a move in a loop is labelled as one.
    reach: FxHashMap<BlockId, Vec<bool>>,
    /// The `(local, span)` of each use already reported as moved.
    reported: Vec<(Local, Span)>,
    sink: ErrorSink,
}

impl Checker<'_, '_> {
    /// `W0010`: a borrow of a `const` with interior mutability borrows a
    /// new copy (clippy's `borrow_interior_mutable_const`).
    fn interior_const_borrows(&mut self) {
        let mut consts: FxHashMap<Local, shiba_hir::DefId> = FxHashMap::default();
        let mut copies: FxHashMap<Local, shiba_hir::DefId> = FxHashMap::default();
        for block in &self.body.blocks {
            for (statement, &span) in block.stmts.iter().zip(&block.spans) {
                let Stmt::Assign(dest, rvalue) = statement else {
                    continue;
                };
                match rvalue {
                    Rvalue::Use(Operand::Const(constant)) => {
                        if let shiba_sir::ConstKind::ConstData(def, _) = &constant.kind {
                            let def = *def;
                            consts.insert(dest.local, def);
                        }
                    }
                    Rvalue::Use(Operand::Copy(place))
                        if place.proj == [Proj::Deref] && dest.proj.is_empty() =>
                    {
                        if let Some(&def) = consts.get(&place.local) {
                            if !shiba_typeck::frozen(self.ctxt, self.body.local(dest.local).ty) {
                                copies.insert(dest.local, def);
                            }
                        }
                    }
                    Rvalue::Ref(_, place)
                        if place.proj.is_empty() && copies.remove(&place.local).is_some() =>
                    {
                        self.sink.emit(
                                Diagnostic::warning(
                                    codes::W0010,
                                    span,
                                    "a `const` item with interior mutability should not be borrowed",
                                )
                                .with_extra(
                                    "note",
                                    "the borrow is of a new copy, so a change through it is lost; make the item a `static`, or assign it to a local first",
                                ),
                            );
                    }
                    _ => {}
                }
            }
        }
    }

    fn run(&mut self) {
        self.interior_const_borrows();
        self.collect_moves();
        for block in self.body.reverse_postorder() {
            let points = self.body.block(block).stmts.len();
            for stmt in 0..=points {
                self.check_point(Location { block, stmt });
            }
        }
    }

    /// Record every move first, so a use in an earlier block can still name
    /// the move that reached it through a back edge.
    fn collect_moves(&mut self) {
        for block in self.body.reverse_postorder() {
            let points = self.body.block(block).stmts.len();
            for stmt in 0..=points {
                let loc = Location { block, stmt };
                for place in self.moved_places_at(loc) {
                    let Some(path) = self.paths.path_of(&place) else {
                        continue;
                    };
                    self.moves[block.index()].push(MoveOut {
                        path,
                        location: loc,
                    });
                    self.sites.entry(path).or_insert(loc);
                }
            }
        }
    }

    /// The places the point at `loc` moves out of.
    fn moved_places_at(&self, loc: Location) -> Vec<Place> {
        let block = self.body.block(loc.block);
        let operands = match block.stmts.get(loc.stmt) {
            Some(Stmt::Assign(_, rvalue)) => rvalue_operands(rvalue),
            Some(_) => Vec::new(),
            None => terminator_operands(&block.term),
        };
        operands
            .into_iter()
            .filter_map(|operand| match operand {
                Operand::Move(place) => Some(place.clone()),
                Operand::Copy(_) | Operand::Const(_) => None,
            })
            .collect()
    }

    fn check_point(&mut self, loc: Location) {
        let body = self.body;
        let block = body.block(loc.block);
        let Some(stmt) = block.stmts.get(loc.stmt) else {
            match &block.term {
                Terminator::SwitchInt(operand, _, _) => self.check_operand(operand, loc),
                Terminator::Assert { cond, .. } => self.check_operand(cond, loc),
                Terminator::Call {
                    func, args, dest, ..
                } => {
                    self.check_operand(func, loc);
                    for arg in args {
                        self.check_operand(arg, loc);
                    }
                    self.check_moved_here(&terminator_operands(&block.term), loc);
                    self.check_write(dest, loc);
                }
                Terminator::Drop { place, .. } => self.check_read(place, loc),
                Terminator::Goto(_) | Terminator::Return | Terminator::Unreachable => {}
            }
            return;
        };
        match stmt {
            Stmt::Assign(dest, rvalue) => {
                self.check_rvalue(rvalue, loc);
                self.check_moved_here(&rvalue_operands(rvalue), loc);
                self.check_write(dest, loc);
            }
            Stmt::FakeRead(place) => self.check_read(place, loc),
            Stmt::Mention(_)
            | Stmt::Ascribe(..)
            | Stmt::StorageLive(_)
            | Stmt::StorageDead(_)
            | Stmt::Nop => {}
        }
    }

    fn check_rvalue(&mut self, rvalue: &Rvalue, loc: Location) {
        match rvalue {
            Rvalue::Use(operand) | Rvalue::Repeat(operand, _) => self.check_operand(operand, loc),
            Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
                self.check_operand(left, loc);
                self.check_operand(right, loc);
            }
            Rvalue::UnOp(_, operand) => self.check_operand(operand, loc),
            // A `T` to `Box<dyn Tr>` unsizing owes `T: 'static`, which
            // the region check proves (`regions/coerce.rs`); reading typeck's
            // erased regions here refused `Box::new(W { x: "a" })`.
            Rvalue::Cast(_, operand, _) => {
                self.check_operand(operand, loc);
            }
            Rvalue::Aggregate(_, operands) => {
                for operand in operands {
                    self.check_operand(operand, loc);
                }
            }
            Rvalue::Ref(mutability, place) => {
                if *mutability == Mutability::Mut {
                    self.check_mut_borrow(place, loc);
                }
                self.check_read(place, loc);
            }
            Rvalue::AddrOf(_, place) | Rvalue::Len(place) | Rvalue::Discriminant(place) => {
                self.check_read(place, loc);
            }
        }
    }

    fn check_operand(&mut self, operand: &Operand, loc: Location) {
        match operand {
            Operand::Copy(place) => self.check_read(place, loc),
            Operand::Move(place) => {
                if self.paths.path_of(place).is_none() {
                    let ty = place.ty(self.body, self.ctxt);
                    if !is_copy(self.ctxt, ty) {
                        self.report_borrowed_move(place, loc);
                    }
                    return;
                }
                self.check_drop_move(place, loc);
                self.check_read(place, loc);
            }
            Operand::Const(_) => {}
        }
    }

    fn check_read(&mut self, place: &Place, loc: Location) {
        self.check_read_in(place, loc, true);
    }

    /// `check_read`; `descend` also reports a part moved out of `place`.
    fn check_read_in(&mut self, place: &Place, loc: Location, descend: bool) {
        // A read through a dereference or an index: the nearest tracked
        // place holding the pointer or the array stands for it.
        let Some((path, len)) = (0..=place.proj.len()).rev().find_map(|len| {
            let path = self.paths.path_of(&Place {
                local: place.local,
                proj: place.proj[..len].to_vec(),
            })?;
            Some((path, len))
        }) else {
            return;
        };
        // An untracked field or constant index is disjoint from every moved one.
        let disjoint = matches!(
            place.proj.get(len),
            Some(Proj::Field(_) | Proj::ConstIndex(_))
        );
        let Some(state) = self.uninit.before(loc) else {
            return;
        };
        let candidates: Vec<MovePathIndex> = std::iter::once(path)
            .chain(self.paths.ancestors(path))
            .filter(|path| state.contains(path.0))
            .collect();
        if let Some(site) = self.move_site(&candidates, loc) {
            self.report_moved(place, loc, site, false);
            return;
        }
        if let Some(site) = self
            .moved_descendant(path, loc)
            .filter(|_| descend && !disjoint)
        {
            self.report_moved(place, loc, site, true);
            return;
        }
        if candidates.first() == Some(&path) {
            let definite = !self
                .init
                .before(loc)
                .is_some_and(|set| set.contains(path.0));
            self.report_uninitialized(place, loc, definite);
        }
    }

    fn moved_descendant(&mut self, path: MovePathIndex, loc: Location) -> Option<Location> {
        let state = self.uninit.before(loc)?;
        let candidates: Vec<MovePathIndex> = self
            .paths
            .descendants(path)
            .filter(|path| state.contains(path.0))
            .collect();
        if candidates.is_empty() {
            return None;
        }
        self.move_site(&candidates, loc)
    }

    /// The move out of one of `candidates` that reaches `loc`: the latest one
    /// before it in its block, else one in a block that reaches it, else the
    /// first move of any candidate.
    fn move_site(&mut self, candidates: &[MovePathIndex], loc: Location) -> Option<Location> {
        let mut first = None;
        for &path in candidates {
            let mut before: Option<Location> = None;
            let mut other = None;
            for block in 0..self.moves.len() {
                for index in 0..self.moves[block].len() {
                    let out = self.moves[block][index];
                    if out.path != path {
                        continue;
                    }
                    let site = out.location;
                    if site.block == loc.block && site.stmt < loc.stmt {
                        if before.is_none_or(|known| known.stmt < site.stmt) {
                            before = Some(site);
                        }
                    } else if other.is_none() && self.reaches_point(site, loc) {
                        other = Some(site);
                    }
                }
            }
            if let Some(site) = before.or(other) {
                return Some(site);
            }
            if first.is_none() {
                // Not the use itself: `v = v` for a `v` that has no value yet.
                first = self.sites.get(&path).copied().filter(|&site| site != loc);
            }
        }
        first
    }

    /// Whether control can go from the point `from` to the later point `to`.
    fn reaches_point(&mut self, from: Location, to: Location) -> bool {
        if from.block == to.block {
            return from.stmt < to.stmt || self.in_cycle(from.block);
        }
        self.reaches(from.block, to.block)
    }

    fn check_write(&mut self, place: &Place, loc: Location) {
        let body = self.body;
        if self.check_part_of_moved(place, loc) {
            return;
        }
        if place.proj.iter().any(|proj| matches!(proj, Proj::Deref)) {
            // Writing through a moved `&mut` uses it.
            let base = (0..place.proj.len()).find(|&at| {
                place.proj[at] == Proj::Deref && {
                    let prefix = Place {
                        local: place.local,
                        proj: place.proj[..at].to_vec(),
                    };
                    matches!(
                        self.ctxt.tcx().kind_ref(prefix.ty(self.body, self.ctxt)),
                        TyKind::Ref(..)
                    )
                }
            });
            if let Some(at) = base {
                let prefix = Place {
                    local: place.local,
                    proj: place.proj[..at].to_vec(),
                };
                self.check_read(&prefix, loc);
            } else if let Some(owner) = self.box_owner(place) {
                // A write through a box needs the box, not its content.
                self.check_read_in(&owner, loc, false);
            }
            match self.denied(place) {
                Some(Denied::Shared | Denied::ConstPtr) if self.guard_view(place) => {
                    self.report_guard_mut(place, "assign through", loc);
                }
                Some(Denied::Shared) => self.report_shared_write(
                    loc,
                    "a shared reference",
                    "a `&mut` reference is required",
                ),
                Some(Denied::ConstPtr) => self.report_shared_write(
                    loc,
                    "a `*const` pointer",
                    "a `*mut` pointer is required",
                ),
                Some(Denied::Binding) => self.report_immutable_field(place, loc),
                None => {}
            }
            // Writing through a pointer is not a write to the local itself.
            return;
        }
        // A closure that runs once owns its captures; whether a captured
        // binding is `mut` is checked where it is captured.
        if body.local(place.local).mutable || crate::places::is_env(body, place.local) {
            return;
        }
        if place.proj.is_empty() {
            let assigned = self
                .paths
                .root(place.local)
                .zip(self.init.before(loc))
                .is_some_and(|(path, set)| set.contains(path.0));
            if assigned {
                self.report_immutable(place, loc);
            }
        } else {
            self.report_immutable_field(place, loc);
        }
    }

    /// Why `place` may not be written or `&mut`-borrowed: a `&` or `*const` on the
    /// way, or a non-`mut` binding not reached through a `&mut`.
    fn denied(&self, place: &Place) -> Option<Denied> {
        let tcx = self.ctxt.tcx();
        let mut binding = true;
        for index in (0..place.proj.len()).rev() {
            if !matches!(place.proj[index], Proj::Deref) {
                continue;
            }
            let prefix = Place {
                local: place.local,
                proj: place.proj[..index].to_vec(),
            };
            match tcx.kind(prefix.ty(self.body, self.ctxt)) {
                TyKind::Ref(_, Mutability::Not, _) => return Some(Denied::Shared),
                TyKind::Ref(_, Mutability::Mut, _) => binding = false,
                TyKind::Ptr(Mutability::Not, _) => return Some(Denied::ConstPtr),
                TyKind::Ptr(..) => return None,
                _ => {}
            }
        }
        let local = self.body.local(place.local);
        let free = local.mutable || crate::places::is_env(self.body, place.local);
        (binding && !free).then_some(Denied::Binding)
    }

    /// Whether the borrow at `loc` becomes a closure's capture.
    fn captured_at(&self, loc: Location) -> bool {
        let Some(Stmt::Assign(dest, _)) = self.body.block(loc.block).stmts.get(loc.stmt) else {
            return false;
        };
        let mut wanted = vec![dest.local];
        let mut seen = vec![dest.local];
        while let Some(local) = wanted.pop() {
            for block in &self.body.blocks {
                for statement in &block.stmts {
                    let Stmt::Assign(into, rvalue) = statement else {
                        continue;
                    };
                    match rvalue {
                        Rvalue::Aggregate(AggKind::Closure(..), operands)
                            if operands.iter().any(|operand| {
                                matches!(operand, Operand::Move(p) | Operand::Copy(p) if p.local == local && p.proj.is_empty())
                            }) =>
                        {
                            return true;
                        }
                        Rvalue::Use(Operand::Move(from) | Operand::Copy(from))
                            if from.local == local
                                && from.proj.is_empty()
                                && into.proj.is_empty()
                                && !seen.contains(&into.local) =>
                        {
                            seen.push(into.local);
                            wanted.push(into.local);
                        }
                        _ => {}
                    }
                }
            }
        }
        false
    }

    /// `&mut place` needs a place that may be written.
    fn check_mut_borrow(&mut self, place: &Place, loc: Location) {
        let message = match self.denied(place) {
            None => return,
            // A closure captures a `&mut` binding by a unique borrow,
            // as Rust does, which needs no `mut` (`|w| out.push(w)`).
            Some(Denied::Binding)
                if place.proj.is_empty()
                    && matches!(
                        self.ctxt.tcx().kind_ref(self.body.local(place.local).ty),
                        TyKind::Ref(_, Mutability::Mut, _)
                    )
                    && self.captured_at(loc) =>
            {
                return
            }
            Some(Denied::Shared) if self.guard_view(place) => {
                return self.report_guard_mut(place, "mutably borrow", loc);
            }
            Some(Denied::ConstPtr) if self.guard_view(place) => {
                return self.report_guard_mut(place, "mutably borrow", loc);
            }
            Some(Denied::Shared) => {
                "cannot borrow as mutable: the place is behind a `&` reference".to_string()
            }
            // rustc names the pointer, not a reference (E0596).
            Some(Denied::ConstPtr) => {
                "cannot borrow as mutable: the place is behind a `*const` pointer".to_string()
            }
            Some(Denied::Binding) => format!(
                "cannot borrow {} as mutable: it is not declared `mut`",
                self.name(place.local)
            ),
        };
        let mut diag = Diagnostic::error(codes::E0809, loc.span(self.body), message);
        if place.proj.iter().all(|proj| !matches!(proj, Proj::Deref)) {
            if let Some(fix) = self.mut_fix(place.local) {
                diag = diag.with_fix(fix);
            }
        }
        self.sink.emit(diag);
    }

    /// Assigning a field of a value that is not there: moved out whole, or
    /// never initialized.
    /// The innermost `Box` a write to `place` goes through, when
    /// nothing but fields and boxes lead to it.
    fn box_owner(&self, place: &Place) -> Option<Place> {
        let std_box = self.ctxt.lang_item("Box")?;
        let mut owner = None;
        for (at, proj) in place.proj.iter().enumerate() {
            if *proj != Proj::Deref {
                continue;
            }
            let prefix = Place {
                local: place.local,
                proj: place.proj[..at].to_vec(),
            };
            let (prefix, boxed) = match prefix.proj.split_last() {
                Some((Proj::Field(0), rest)) if self.is_box(place.local, rest, std_box) => (
                    Place {
                        local: place.local,
                        proj: rest.to_vec(),
                    },
                    true,
                ),
                _ => {
                    let boxed = self.is_box(place.local, &prefix.proj, std_box);
                    (prefix, boxed)
                }
            };
            if !boxed {
                return owner;
            }
            owner = Some(prefix);
        }
        owner
    }

    fn is_box(&self, local: Local, proj: &[Proj], std_box: DefId) -> bool {
        let place = Place {
            local,
            proj: proj.to_vec(),
        };
        matches!(self.ctxt.tcx().kind(place.ty(self.body, self.ctxt)),
            TyKind::Adt(adt, _) if adt == std_box)
    }

    fn check_part_of_moved(&mut self, place: &Place, loc: Location) -> bool {
        // An element is written into an array that is all there, for an index names any.
        let element = (place.proj.iter())
            .position(|proj| matches!(proj, Proj::Index(_) | Proj::ConstIndex(_)));
        let end = element.unwrap_or(place.proj.len());
        // A moved box's `*b` is a path too.
        if !place.proj[..end]
            .iter()
            .all(|proj| matches!(proj, Proj::Field(_) | Proj::Deref))
        {
            return false;
        }
        // Without a path of its own, it is there as long as what it is in.
        let near = (0..=end).rev().find_map(|len| {
            let whole = Place {
                local: place.local,
                proj: place.proj[..len].to_vec(),
            };
            Some((self.paths.path_of(&whole)?, len == end))
        });
        let Some((path, own)) = near else {
            return false;
        };
        let Some(state) = self.uninit.before(loc) else {
            return false;
        };
        let mut needed = self.paths.ancestors(path);
        if element.is_some() && own {
            needed.extend(self.paths.subtree(path));
        } else if !own {
            needed.push(path);
        }
        let ancestors: Vec<MovePathIndex> = (needed.into_iter())
            .filter(|path| state.contains(path.0))
            .collect();
        if ancestors.is_empty() {
            return false;
        }
        let name = self.name(place.local);
        let diag = match self.move_site(&ancestors, loc) {
            Some(site) => Diagnostic::error(
                codes::E0801,
                loc.span(self.body),
                format!("assign to part of moved value: {name}"),
            )
            .with_span(site.span(self.body), self.move_label(site, loc)),
            None => Diagnostic::error(
                codes::E0807,
                loc.span(self.body),
                format!(
                    "{} of {name} is assigned before {name} is initialized",
                    if element.is_some() {
                        "an element"
                    } else {
                        "a field"
                    }
                ),
            ),
        };
        self.sink.emit(diag);
        true
    }

    /// A place read after an earlier operand of the same point moved it, as
    /// in `(x, x)` or `f(x, x)`.
    fn check_moved_here(&mut self, operands: &[&Operand], loc: Location) {
        let mut moved: Vec<&Place> = Vec::new();
        for operand in operands {
            let place = match operand {
                Operand::Copy(place) | Operand::Move(place) => place,
                Operand::Const(_) => continue,
            };
            let reached = moved.iter().any(|earlier| {
                earlier.local == place.local
                    && (earlier.proj.starts_with(&place.proj)
                        || place.proj.starts_with(&earlier.proj))
            });
            if reached {
                let diag = Diagnostic::error(
                    codes::E0801,
                    loc.span(self.body),
                    format!(
                        "use of moved value: {}",
                        crate::places::place_name(self.ctxt, self.body, place)
                    ),
                )
                .with_label("value moved here and used again in the same expression");
                self.sink.emit(diag);
                return;
            }
            if let Operand::Move(place) = operand {
                if self.paths.path_of(place).is_some() {
                    moved.push(place);
                }
            }
        }
    }

    fn name(&self, local: Local) -> String {
        crate::places::local_name(self.body, local)
    }

    fn report_moved(&mut self, place: &Place, loc: Location, site: Location, partial: bool) {
        // One expression can read a place several times, e.g. a `match`.
        let key = (place.local, loc.span(self.body));
        // A binding in a reported `match` is the same use.
        let nested = |a: Span, b: Span| a.file == b.file && a.lo <= b.lo && b.hi <= a.hi;
        if self
            .reported
            .iter()
            .any(|&(local, span)| local == key.0 && (nested(span, key.1) || nested(key.1, span)))
        {
            return;
        }
        self.reported.push(key);
        let ty = place.ty(self.body, self.ctxt);
        let what = if partial {
            "use of partially moved value: "
        } else {
            "use of moved value: "
        };
        let mut diag = Diagnostic::error(
            codes::E0801,
            loc.span(self.body),
            format!(
                "{what}{}",
                crate::places::place_name(self.ctxt, self.body, place)
            ),
        )
        .with_span(site.span(self.body), self.move_label(site, loc));
        if !partial {
            if let Some(fix) = self.clone_fix(site, ty) {
                diag = diag.with_fix(fix);
            }
            if let Some(note) = self.copy_note(ty) {
                diag = diag.with_extra("note", note);
            }
            if self.moved_into_spawn(site) {
                diag = diag.with_extra(
                    "note",
                    "a value shared between threads goes in an `Arc`: `let x = Arc::new(x)`, then move an `Arc::clone(&x)` into each closure",
                );
            }
        }
        self.sink.emit(diag);
    }

    /// Whether the move at `site` captures into a closure that is then
    /// passed to a function named `spawn`.
    fn moved_into_spawn(&self, site: Location) -> bool {
        let Some(Stmt::Assign(dest, Rvalue::Aggregate(AggKind::Closure(..), _))) =
            self.body.block(site.block).stmts.get(site.stmt)
        else {
            return false;
        };
        let mut holders = vec![dest.local];
        for block in &self.body.blocks {
            for stmt in &block.stmts {
                if let Stmt::Assign(to, Rvalue::Use(Operand::Move(from) | Operand::Copy(from))) =
                    stmt
                {
                    if holders.contains(&from.local) && !holders.contains(&to.local) {
                        holders.push(to.local);
                    }
                }
            }
        }
        self.body.blocks.iter().any(|block| {
            let Terminator::Call { func, args, .. } = &block.term else {
                return false;
            };
            let spawns = matches!(
                func,
                Operand::Const(shiba_sir::Const { kind: shiba_sir::ConstKind::FnItem(def, _), .. })
                    if self.ctxt.pkg().def(*def).name.as_str() == "spawn"
            );
            spawns
                && args.iter().any(|arg| {
                    matches!(arg, Operand::Move(place) | Operand::Copy(place) if holders.contains(&place.local))
                })
        })
    }

    /// A struct of plain `Copy` fields could be `Copy` itself.
    fn copy_note(&self, ty: Ty) -> Option<String> {
        let tcx = self.ctxt.tcx();
        let TyKind::Adt(id, substs) = tcx.kind(ty) else {
            return None;
        };
        let pkg = self.ctxt.pkg();
        let mut top = id;
        while let Some(parent) = pkg.def(top).parent {
            if pkg.def(parent).parent.is_none() {
                break;
            }
            top = parent;
        }
        if pkg.def(top).name.as_str() == "std" || pkg.def(id).kind != DefKind::Struct {
            return None;
        }
        // Never for a type with a destructor (E0184).
        if self.ctxt.drop_impl(id).is_some() {
            return None;
        }
        let adt = self.ctxt.adt_def(id)?;
        let fields = &adt.variants.first()?.fields;
        let copy = fields
            .iter()
            .all(|field| is_copy(self.ctxt, self.ctxt.field_ty(field, &substs)));
        (copy && !fields.is_empty()).then(|| {
            format!(
                "every field of `{}` is `Copy`: `#[derive(Clone, Copy)]` makes it copy instead of move",
                pkg.def(id).name
            )
        })
    }

    fn report_uninitialized(&mut self, place: &Place, loc: Location, definite: bool) {
        let name = self.name(place.local);
        let message = if definite {
            format!("{name} is used before it is initialized")
        } else {
            format!("{name} may be used before it is initialized on some paths")
        };
        self.sink.emit(Diagnostic::error(
            codes::E0807,
            loc.span(self.body),
            message,
        ));
    }

    /// `E0811`: a move out of a field (or variant) of a value whose type has
    /// its own `Drop`, which would then run on a value missing a part. Rust's
    /// E0509.
    fn check_drop_move(&mut self, place: &Place, loc: Location) {
        // `*b.0` is a box's content, not a field of the box.
        let canon = self.paths.canon(place).into_owned();
        let place = &canon;
        let tcx = self.ctxt.tcx();
        for (len, proj) in place.proj.iter().enumerate() {
            if !matches!(proj, Proj::Field(_) | Proj::Downcast(_)) {
                continue;
            }
            let base = Place {
                local: place.local,
                proj: place.proj[..len].to_vec(),
            };
            let base_ty = base.ty(self.body, self.ctxt);
            let TyKind::Adt(adt, _) = tcx.kind(base_ty) else {
                continue;
            };
            if crate::drops::drop_impl(self.ctxt, adt).is_none() {
                continue;
            }
            let moved = place.ty(self.body, self.ctxt);
            // `make().name` moves out of a temporary, not a `_N`.
            let owner = match self.body.local(place.local).name {
                Some(_) => self.name(place.local),
                None => "a temporary".to_string(),
            };
            let message = format!(
                "cannot move a field out of {owner}: its type `{}` implements `Drop`",
                base_ty.display(tcx),
            );
            let label = format!(
                "this moves a `{}` out; `Drop::drop` needs the whole value, so clone it, \
                 or take it with `mem::take`/`mem::replace`/`Option::take`",
                moved.display(tcx)
            );
            let diag =
                Diagnostic::error(codes::E0811, loc.span(self.body), message).with_label(label);
            self.sink.emit(diag);
            return;
        }
    }

    fn report_borrowed_move(&mut self, place: &Place, loc: Location) {
        let borrowed = place.proj.iter().any(|proj| matches!(proj, Proj::Deref));
        let message = if borrowed {
            "cannot move out of borrowed content"
        } else {
            "cannot move out of an index"
        };
        let label = if crate::places::is_env(self.body, place.local) {
            "the closure captured this variable by reference, so it does not own it".to_string()
        } else {
            format!("{} is not owned here", self.name(place.local))
        };
        let diag = Diagnostic::error(codes::E0806, loc.span(self.body), message).with_label(label);
        self.sink.emit(diag);
    }

    /// Whether `place` is reached through the shared view a match
    /// guard has of a binding.
    fn guard_view(&self, place: &Place) -> bool {
        self.body.guard_views.contains(&place.local)
            && matches!(place.proj.first(), Some(Proj::Deref))
    }

    fn report_guard_mut(&mut self, place: &Place, what: &str, loc: Location) {
        let message = format!(
            "cannot {what} {} in a match guard: a guard sees the arm's bindings as shared",
            self.name(place.local)
        );
        let diag = Diagnostic::error(codes::E0809, loc.span(self.body), message)
            .with_label("change it in the arm's body, after the guard");
        self.sink.emit(diag);
    }

    /// What a write is blocked by, worded as rustc words it.
    fn report_shared_write(&mut self, loc: Location, behind: &str, needed: &str) {
        let message = format!("cannot assign through {behind}");
        let diag = Diagnostic::error(codes::E0809, loc.span(self.body), message).with_label(needed);
        self.sink.emit(diag);
    }

    fn report_immutable(&mut self, place: &Place, loc: Location) {
        let name = self.name(place.local);
        let message = if self.is_arg(place.local) {
            format!("cannot assign to immutable argument {name}")
        } else {
            format!("cannot assign twice to immutable variable {name}")
        };
        let mut diag = Diagnostic::error(codes::E0808, loc.span(self.body), message);
        match self.mut_fix(place.local) {
            Some(fix) => diag = diag.with_fix(fix),
            None => diag = diag.with_label(ARGUMENT_LABEL),
        }
        self.sink.emit(diag);
    }

    fn report_immutable_field(&mut self, place: &Place, loc: Location) {
        let message = format!(
            "cannot assign to a field of immutable binding {}",
            self.name(place.local)
        );
        let mut diag = Diagnostic::error(codes::E0809, loc.span(self.body), message);
        match self.mut_fix(place.local) {
            Some(fix) => diag = diag.with_fix(fix),
            None => diag = diag.with_label(ARGUMENT_LABEL),
        }
        self.sink.emit(diag);
    }

    /// Whether `local` is a parameter rather than a `let` binding.
    fn is_arg(&self, local: Local) -> bool {
        local.0 as usize <= self.body.arg_count
    }

    /// `mut ` before the binding, so the assignment becomes legal.
    ///
    /// A parameter has no `mut` to add: the grammar spells `mut self` and
    /// nothing else, so the fix would insert `mut` into `fn f(mut p: Point)`
    /// and turn a borrow error into a parse error.
    fn mut_fix(&self, local: Local) -> Option<Fix> {
        if self.is_arg(local) {
            return None;
        }
        let span = self.body.local(local).span;
        if span.is_dummy() {
            return None;
        }
        Some(Fix::insert(Span::new(span.file, span.lo, span.lo), "mut "))
    }

    /// `.clone()` after the moved expression, when its type can be cloned.
    fn clone_fix(&self, site: Location, ty: shiba_types::Ty) -> Option<Fix> {
        if !implements_clone(self.ctxt, ty) {
            return None;
        }
        let span = site.span(self.body);
        if span.is_dummy() {
            return None;
        }
        Some(Fix::insert(Span::new(span.file, span.hi, span.hi), ".clone()").likely())
    }

    fn move_label(&mut self, site: Location, use_site: Location) -> &'static str {
        if self.in_previous_iteration(site.block, use_site.block) {
            "value moved here, in previous iteration of loop"
        } else {
            "value moved here"
        }
    }

    /// Whether a move in `from` reaches a use in `to` through a loop, so the
    /// move the user sees is the one made in the previous iteration.
    fn in_previous_iteration(&mut self, from: BlockId, to: BlockId) -> bool {
        if from == to {
            return self.in_cycle(from);
        }
        self.reaches(from, to) && self.reaches(to, from)
    }

    fn in_cycle(&mut self, block: BlockId) -> bool {
        self.body
            .successors(block)
            .into_iter()
            .any(|next| next == block || self.reaches(next, block))
    }

    fn reaches(&mut self, from: BlockId, to: BlockId) -> bool {
        if let Some(reach) = self.reach.get(&from) {
            return reach[to.index()];
        }
        let mut reach = vec![false; self.body.blocks.len()];
        reach[from.index()] = true;
        let mut stack = vec![from];
        while let Some(block) = stack.pop() {
            for next in self.body.successors(block) {
                if !reach[next.index()] {
                    reach[next.index()] = true;
                    stack.push(next);
                }
            }
        }
        let answer = reach[to.index()];
        self.reach.insert(from, reach);
        answer
    }
}

/// Every operand `rvalue` reads.
fn rvalue_operands(rvalue: &Rvalue) -> Vec<&Operand> {
    match rvalue {
        Rvalue::Use(operand) | Rvalue::Repeat(operand, _) => vec![operand],
        Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => vec![left, right],
        Rvalue::UnOp(_, operand) | Rvalue::Cast(_, operand, _) => vec![operand],
        Rvalue::Aggregate(_, operands) => operands.iter().collect(),
        Rvalue::Ref(_, _) | Rvalue::AddrOf(_, _) | Rvalue::Len(_) | Rvalue::Discriminant(_) => {
            Vec::new()
        }
    }
}

/// Every operand `term` reads.
fn terminator_operands(term: &Terminator) -> Vec<&Operand> {
    match term {
        Terminator::SwitchInt(operand, _, _) | Terminator::Assert { cond: operand, .. } => {
            vec![operand]
        }
        Terminator::Call { func, args, .. } => {
            // The callee is used after the arguments are evaluated.
            let mut operands: Vec<&Operand> = args.iter().collect();
            operands.push(func);
            operands
        }
        Terminator::Goto(_)
        | Terminator::Return
        | Terminator::Unreachable
        | Terminator::Drop { .. } => Vec::new(),
    }
}

/// Whether the package has a `Clone` impl that could apply to `ty`.
fn implements_clone(ctxt: &GlobalCtxt<'_>, ty: shiba_types::Ty) -> bool {
    if is_copy(ctxt, ty) {
        return true;
    }
    let tcx = ctxt.tcx();
    let def = match tcx.kind(ty) {
        TyKind::Adt(def, _) => def,
        _ => return false,
    };
    ctxt.pkg().iter_defs().any(|(id, data)| {
        if data.kind != DefKind::Impl {
            return false;
        }
        let Some(reference) = ctxt.impl_trait_ref(id) else {
            return false;
        };
        if tcx.def_name(reference.trait_).as_str() != "Clone" {
            return false;
        }
        matches!(tcx.kind(reference.self_ty), TyKind::Adt(other, _) if other == def)
    })
}

/// `E0810`: `source` borrows, so it cannot become the `'static` `object`.
pub fn static_dyn_error(tcx: &TyCtxt<'_>, source: Ty, object: Ty, span: Span) -> Diagnostic {
    let (boxed, pointer) = match tcx.kind(source) {
        TyKind::Adt(id, substs) => (substs.ty(0).unwrap_or(source), tcx.def_name(id).to_string()),
        _ => (source, "Box".to_string()),
    };
    let message = format!(
        "`{}` borrows, so it cannot become `{pointer}<{}>`, which owns its contents (`'static`)",
        boxed.display(tcx),
        object.display(tcx)
    );
    Diagnostic::error(codes::E0810, span, message)
        .with_label("box a value that owns its data, or use a `&dyn` reference")
}
