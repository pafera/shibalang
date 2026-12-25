//! Which locals are live at each point, which loan checking reads.

use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_sir::{Body, Local, Operand, Place, Proj, Rvalue, Stmt, Terminator};

use crate::bitset::BitSet;
use crate::dataflow::{analyze, Analysis, Direction, Location, Results};

/// Where each local of a body is live.
pub struct Liveness {
    live: Results,
    /// As `live`, but for drops; none if no drop counts.
    read: Option<Rc<Results>>,
    /// The locals whose drop may read a borrow.
    drops: Vec<bool>,
    renewed: FxHashMap<Location, Local>,
    held: Option<Held>,
}

/// What may hold a value where: a local that only a drop reads is not live once its value
/// has been moved out, though another path may leave one there.
pub(crate) struct Held {
    pub(crate) init: Rc<Results>,
    /// The move paths of each local whose destructor may read a borrow.
    pub(crate) paths: FxHashMap<Local, Vec<u32>>,
}

impl Liveness {
    /// Whether `local` may still be read after `loc`.
    #[must_use]
    pub fn is_live(&self, local: Local, loc: Location) -> bool {
        self.live
            .before(loc)
            .is_some_and(|set| set.contains(local.0))
            && self.held.as_ref().is_none_or(|held| {
                let (Some(paths), Some(init)) = (held.paths.get(&local), held.init.before(loc))
                else {
                    return true;
                };
                paths.iter().any(|&path| init.contains(path))
            })
    }

    /// Whether something other than a drop reads `local` after `loc`. Where nothing does,
    /// only the borrows in its `drop_parts` count.
    pub(crate) fn is_read(&self, local: Local, loc: Location) -> bool {
        self.read.as_ref().map_or_else(
            || self.is_live(local, loc),
            |read| (read.before(loc)).is_some_and(|set| set.contains(local.0)),
        )
    }

    /// Whether a drop of `local` may read a borrow.
    pub(crate) fn drop_reads(&self, local: Local) -> bool {
        self.drops.get(local.index()) == Some(&true)
    }

    /// The local that is live at `loc` only for the drop of the value it had, which
    /// `loc` replaces: what that value borrowed ends there.
    pub(crate) fn renewed(&self, loc: Location) -> Option<Local> {
        self.renewed.get(&loc).copied()
    }
}

/// Compute the liveness of every local of `body`.
#[must_use]
pub fn liveness(body: &Body) -> Liveness {
    liveness_dropping(body, Vec::new())
}

/// As [`liveness`], where the end of storage of a local `drops` marks
/// reads it: its destructor may use what it borrows.
#[must_use]
pub fn liveness_dropping(body: &Body, drops: Vec<bool>) -> Liveness {
    liveness_unmoved(
        body,
        drops,
        FxHashSet::default(),
        &Unwinding::default(),
        (None, None),
    )
}

/// Per point that may panic, the locals that a panic there drops and whose
/// destructors may read what they borrow.
pub(crate) type Unwinding = FxHashMap<Location, Vec<Local>>;

/// But not a storage end in `moved`, whose local was moved out; and a point that may
/// panic reads what it drops.
pub(crate) fn liveness_unmoved(
    body: &Body,
    drops: Vec<bool>,
    moved: FxHashSet<Location>,
    unwinding: &Unwinding,
    // The last is another liveness of `body`, whose reads are the same.
    (held, other): (Option<Held>, Option<&Liveness>),
) -> Liveness {
    let read = other.map_or_else(
        || {
            (drops.contains(&true)).then(|| {
                let read = Live {
                    drops: Vec::new(),
                    moved: FxHashSet::default(),
                    unwinding: &Unwinding::default(),
                };
                Rc::new(analyze(body, &read))
            })
        },
        |other| other.read.clone(),
    );
    let live = Live {
        drops,
        moved,
        unwinding,
    };
    let mut renewed = FxHashMap::default();
    for (&loc, locals) in unwinding {
        let block = body.block(loc.block);
        let dest = match (block.stmts.get(loc.stmt), &block.term) {
            (Some(Stmt::Assign(dest, _)), _) | (None, Terminator::Call { dest, .. }) => dest,
            _ => continue,
        };
        if dest.proj.is_empty() && locals.contains(&dest.local) {
            let mut read = BitSet::new(body.locals.len());
            live.step(body, loc, &mut read);
            if !read.contains(dest.local.0) {
                renewed.insert(loc, dest.local);
            }
        }
    }
    Liveness {
        live: analyze(body, &live),
        read,
        drops: live.drops,
        renewed,
        held,
    }
}

/// The backward analysis: a local is live where a later read still uses it.
struct Live<'a> {
    drops: Vec<bool>,
    moved: FxHashSet<Location>,
    unwinding: &'a Unwinding,
}

impl Live<'_> {
    fn step(&self, body: &Body, loc: Location, state: &mut BitSet) {
        let block = body.block(loc.block);
        let Some(stmt) = block.stmts.get(loc.stmt) else {
            match &block.term {
                Terminator::SwitchInt(operand, _, _) => reads_operand(operand, state),
                Terminator::Assert { cond, .. } => reads_operand(cond, state),
                Terminator::Call {
                    func, args, dest, ..
                } => {
                    writes_place(dest, state);
                    reads_index_locals(dest, state);
                    reads_operand(func, state);
                    for arg in args {
                        reads_operand(arg, state);
                    }
                }
                Terminator::Drop { place, .. } => reads_place(place, state),
                Terminator::Goto(_) | Terminator::Return | Terminator::Unreachable => {}
            }
            return;
        };
        match stmt {
            Stmt::Assign(dest, rvalue) => {
                writes_place(dest, state);
                reads_index_locals(dest, state);
                reads_rvalue(rvalue, state);
            }
            Stmt::StorageDead(local)
                if self.drops.get(local.index()) == Some(&true) && !self.moved.contains(&loc) =>
            {
                state.insert(local.0);
            }
            // The place's local is live here, so the loans its value
            // holds stay live — but nothing is read, moved or borrowed.
            Stmt::Mention(place) | Stmt::FakeRead(place) | Stmt::Ascribe(_, place) => {
                reads_place(place, state);
            }
            // Its value starts after this, or is gone.
            Stmt::StorageLive(local) | Stmt::StorageDead(local) => {
                state.remove(local.0);
            }
            Stmt::Nop => {}
        }
    }
}

impl Analysis for Live<'_> {
    fn direction(&self) -> Direction {
        Direction::Backward
    }

    fn bits(&self, body: &Body) -> usize {
        body.locals.len()
    }

    fn seed(&self, body: &Body) -> BitSet {
        BitSet::new(body.locals.len())
    }

    fn transfer(&self, body: &Body, loc: Location, state: &mut BitSet) {
        self.step(body, loc, state);
        for local in self.unwinding.get(&loc).into_iter().flatten() {
            state.insert(local.0);
        }
    }
}

fn reads_operand(operand: &Operand, state: &mut BitSet) {
    match operand {
        Operand::Copy(place) | Operand::Move(place) => reads_place(place, state),
        Operand::Const(_) => {}
    }
}

fn reads_rvalue(rvalue: &Rvalue, state: &mut BitSet) {
    match rvalue {
        Rvalue::Use(operand) | Rvalue::Repeat(operand, _) => reads_operand(operand, state),
        Rvalue::Ref(_, place)
        | Rvalue::AddrOf(_, place)
        | Rvalue::Len(place)
        | Rvalue::Discriminant(place) => reads_place(place, state),
        Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
            reads_operand(left, state);
            reads_operand(right, state);
        }
        Rvalue::UnOp(_, operand) | Rvalue::Cast(_, operand, _) => reads_operand(operand, state),
        Rvalue::Aggregate(_, operands) => {
            for operand in operands {
                reads_operand(operand, state);
            }
        }
    }
}

fn reads_place(place: &Place, state: &mut BitSet) {
    state.insert(place.local.0);
    reads_index_locals(place, state);
}

fn reads_index_locals(place: &Place, state: &mut BitSet) {
    for proj in &place.proj {
        if let Proj::Index(local) = proj {
            state.insert(local.0);
        }
    }
}

/// A write kills the local it writes, unless it writes through a pointer or a part only:
/// what the rest holds is still read later.
fn writes_place(place: &Place, state: &mut BitSet) {
    if place.proj.iter().any(|proj| matches!(proj, Proj::Deref)) {
        // Writing through a reference reads the reference.
        reads_place(place, state);
        return;
    }
    if place.proj.is_empty() {
        state.remove(place.local.0);
    }
}
