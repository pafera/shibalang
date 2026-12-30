//! The time that each function takes here, for `SHIBA_COPIES`.

use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use rustc_hash::FxHashMap;

static TIMES: Mutex<Option<FxHashMap<String, u64>>> = Mutex::new(None);

/// Whether the equal copies of generic functions are to be counted.
#[must_use]
pub fn counts_copies() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIBA_COPIES").is_some())
}

/// Now, while times are asked for.
pub(crate) fn start() -> Option<Instant> {
    counts_copies().then(Instant::now)
}

pub(crate) fn nanos(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Add `nanos` to the time of the function `symbol`.
pub(crate) fn add(symbol: &str, nanos: u64) {
    let mut times = TIMES.lock().unwrap_or_else(PoisonError::into_inner);
    *(times.get_or_insert_default().entry(symbol.to_string())).or_default() += nanos;
}

/// The nanoseconds that each symbol took since the last call.
#[must_use]
pub fn take_times() -> FxHashMap<String, u64> {
    let mut times = TIMES.lock().unwrap_or_else(PoisonError::into_inner);
    times.take().unwrap_or_default()
}
