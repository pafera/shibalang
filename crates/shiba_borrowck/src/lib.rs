//! Borrow checking: liveness, loans and move checking over SIR.

mod bitset;
mod copied;
mod dataflow;
mod drops;
mod higher;
mod liveness;
mod loans;
mod movecheck;
mod places;
mod regions;
#[cfg(test)]
mod tests;
mod universal;

pub use dataflow::Location;
pub use drops::{
    drop_impl, drop_method, elaborate, elaborate_keeping, endless_drop, kept_moves, needs_drop,
};
pub use higher::{check_fn_types, hr_closures, Refused};
pub use liveness::{liveness, Liveness};
pub use loans::{borrows_nonstatic, static_dyn, Closures};
pub use movecheck::{
    check_body, check_body_full, check_body_of, static_dyn_error, MoveData, MoveOut,
};
pub use places::{MovePath, MovePathIndex, MovePaths};
pub use regions::{check_fields, check_impl, check_types, check_valued};

#[cfg(test)]
thread_local! {
    /// Work done by the analyses whose cost grows with a body.
    static WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Count `units` of work, in tests only.
#[inline]
pub(crate) fn tally(units: usize) {
    #[cfg(test)]
    WORK.with(|work| work.set(work.get() + units));
    #[cfg(not(test))]
    let _ = units;
}

/// The work counted on this thread since the last call.
#[cfg(test)]
pub(crate) fn take_work() -> usize {
    WORK.with(|work| work.replace(0))
}
