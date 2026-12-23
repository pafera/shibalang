//! Which locals are live at each point, which loan checking reads.

use rustc_hash::FxHashSet;
use shiba_sir::{Body, Local, Operand, Place, Proj, Rvalue, Stmt, Terminator};

use crate::bitset::BitSet;
use crate::dataflow::{analyze, Analysis, Direction, Location, Results};

/// Where each local of a body is live.
pub struct Liveness {
    live: Results,
}

impl Liveness {
    /// Whether `local` may still be read after `loc`.
    #[must_use]
    pub fn is_live(&self, local: Local, loc: Location) -> bool {
        self.live
            .before(loc)
            .is_some_and(|set| set.contains(local.0))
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
    liveness_unmoved(body, drops, FxHashSet::default())
}

/// But not a storage end in `moved`, whose local was moved out.
pub(crate) fn liveness_unmoved(
    body: &Body,
    drops: Vec<bool>,
    moved: FxHashSet<Location>,
) -> Liveness {
    Liveness {
        live: analyze(body, &Live { drops, moved }),
    }
}

/// The backward analysis: a local is live where a later read still uses it.
struct Live {
    drops: Vec<bool>,
    moved: FxHashSet<Location>,
}

impl Analysis for Live {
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
            Stmt::StorageLive(_) | Stmt::StorageDead(_) | Stmt::Nop => {}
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

/// A write kills the local it writes, unless it writes through a pointer.
fn writes_place(place: &Place, state: &mut BitSet) {
    if place.proj.iter().any(|proj| matches!(proj, Proj::Deref)) {
        // Writing through a reference reads the reference.
        reads_place(place, state);
        return;
    }
    state.remove(place.local.0);
}
