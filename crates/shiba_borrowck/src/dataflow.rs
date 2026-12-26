//! A worklist fixpoint over the CFG, for the bit-set analyses borrowck runs.

use shiba_sir::{BlockId, Body};
use shiba_span::Span;

use crate::bitset::{BitRow, BitSet};

/// A point in a body: statement `stmt` of `block`, where `stmt` equal to the
/// block's statement count names its terminator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Location {
    /// The block the point is in.
    pub block: BlockId,
    /// The statement index, or the block's statement count for its terminator.
    pub stmt: usize,
}

impl Location {
    /// The terminator of `block`.
    #[must_use]
    pub fn terminator(body: &Body, block: BlockId) -> Location {
        Location {
            block,
            stmt: body.block(block).stmts.len(),
        }
    }

    /// The source span of this point.
    #[must_use]
    pub fn span(self, body: &Body) -> Span {
        body.span_at(self.block, self.stmt)
    }
}

/// Which way an analysis flows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Forward,
    Backward,
}

/// A union-lattice bit-set analysis over one body.
pub(crate) trait Analysis {
    /// Which way the facts flow.
    fn direction(&self) -> Direction;

    /// How many bits a state holds.
    fn bits(&self, body: &Body) -> usize;

    /// The state the analysis starts from.
    fn seed(&self, body: &Body) -> BitSet;

    /// Apply one point's gen and kill to `state`.
    fn transfer(&self, body: &Body, loc: Location, state: &mut BitSet);
}

/// The state in force at every point of every block; the states share
/// what they have in common.
pub(crate) struct Results {
    /// The index of each block's first point; one more entry ends the last.
    starts: Vec<usize>,
    states: Vec<BitSet>,
}

impl Results {
    /// The state before `loc`, or `None` past the end of a block.
    pub(crate) fn before(&self, loc: Location) -> Option<BitRow<'_>> {
        let block = loc.block.index();
        let point = self.starts.get(block)? + loc.stmt;
        if point >= *self.starts.get(block + 1)? {
            return None;
        }
        Some(self.states[point].row())
    }
}

/// Run `analysis` to a fixpoint and record the state at every point.
pub(crate) fn analyze(body: &Body, analysis: &impl Analysis) -> Results {
    let count = body.blocks.len();
    let bits = analysis.bits(body);
    let seed = analysis.seed(body);
    let forward = analysis.direction() == Direction::Forward;
    let preds = body.predecessors();
    let mut entry: Vec<BitSet> = (0..count).map(|_| BitSet::new(bits)).collect();
    let mut exit = entry.clone();
    let mut queued = vec![true; count];
    let mut worklist = body.reverse_postorder();
    worklist.reverse();
    while let Some(block) = worklist.pop() {
        queued[block.index()] = false;
        let points = body.block(block).stmts.len();
        if forward {
            let mut state = BitSet::new(bits);
            if block == BlockId::START {
                state.union(&seed);
            }
            for &pred in &preds[block.index()] {
                state.union(&exit[pred.index()]);
            }
            entry[block.index()] = state.clone();
            for stmt in 0..=points {
                analysis.transfer(body, Location { block, stmt }, &mut state);
            }
            if state == exit[block.index()] {
                continue;
            }
            exit[block.index()] = state;
            for next in body.successors(block) {
                if !queued[next.index()] {
                    queued[next.index()] = true;
                    worklist.push(next);
                }
            }
        } else {
            let mut successors = body.successors(block).peekable();
            let mut state = BitSet::new(bits);
            if successors.peek().is_none() {
                state.union(&seed);
            }
            for next in successors {
                state.union(&entry[next.index()]);
            }
            exit[block.index()] = state.clone();
            for stmt in (0..=points).rev() {
                analysis.transfer(body, Location { block, stmt }, &mut state);
            }
            if state == entry[block.index()] {
                continue;
            }
            entry[block.index()] = state;
            for &pred in &preds[block.index()] {
                if !queued[pred.index()] {
                    queued[pred.index()] = true;
                    worklist.push(pred);
                }
            }
        }
    }
    let mut starts = Vec::with_capacity(count + 1);
    let mut total = 0;
    for block in &body.blocks {
        starts.push(total);
        total += block.stmts.len() + 1;
    }
    starts.push(total);
    let mut states = vec![BitSet::new(bits); total];
    for index in 0..count {
        let block = BlockId(index as u32);
        let points = body.block(block).stmts.len();
        let mut record = |stmt: usize, state: &BitSet| {
            crate::tally(1);
            states[starts[index] + stmt].clone_from(state);
        };
        if forward {
            let mut state = entry[index].clone();
            for stmt in 0..=points {
                record(stmt, &state);
                analysis.transfer(body, Location { block, stmt }, &mut state);
            }
        } else {
            let mut state = exit[index].clone();
            for stmt in (0..=points).rev() {
                analysis.transfer(body, Location { block, stmt }, &mut state);
                record(stmt, &state);
            }
        }
    }
    Results { starts, states }
}
