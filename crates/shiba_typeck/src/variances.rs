//! The variance of a definition's lifetime and type parameters, kept in
//! `GlobalCtxt` so a daemon that reuses a thread across packages cannot read
//! another package's answer for a colliding `DefId`.

use std::sync::Arc;

use rustc_hash::FxHashMap;
use shiba_hir::DefId;

/// The variance of one parameter.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Var {
    Bi,
    Co,
    Contra,
    Inv,
}

impl Var {
    #[must_use]
    pub fn join(self, other: Var) -> Var {
        match (self, other) {
            (Var::Bi, x) | (x, Var::Bi) => x,
            (x, y) if x == y => x,
            _ => Var::Inv,
        }
    }

    #[must_use]
    pub fn then(self, inner: Var) -> Var {
        match (self, inner) {
            (Var::Bi, _) | (_, Var::Bi) => Var::Bi,
            (Var::Inv, _) | (_, Var::Inv) => Var::Inv,
            (Var::Co, x) => x,
            (Var::Contra, Var::Co) => Var::Contra,
            (Var::Contra, _) => Var::Co,
        }
    }
}

/// (lifetimes, type parameters).
pub type Variances = Arc<(Vec<Var>, Vec<Var>)>;

/// A round of the variance fixpoint: the guesses for every definition it
/// reached.
pub type Guess = FxHashMap<DefId, (Vec<Var>, Vec<Var>)>;
