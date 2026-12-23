//! Names that exist in Rust's std but deliberately not in shibalang.
//!
//! A port that writes one gets `E0405`/`E0409` and a note saying what to write
//! instead, so it does not have to grep `std` to find out why the name is
//! missing.

/// `(name, guidance)`, matched against the name a diagnostic could not find.
pub(crate) const RUST_ONLY: &[(&str, &str)] = &[
    (
        "Ordering",
        "an atomic's `Ordering` argument is accepted and ignored (every op is `SeqCst`); `shibac fix` drops it: `COUNTER.fetch_add(1)`",
    ),
    (
        "Relaxed",
        "an atomic's `Ordering` argument is accepted and ignored (every op is `SeqCst`); `shibac fix` drops it: `COUNTER.fetch_add(1)`",
    ),
    (
        "Acquire",
        "an atomic's `Ordering` argument is accepted and ignored (every op is `SeqCst`); `shibac fix` drops it: `COUNTER.fetch_add(1)`",
    ),
    (
        "Release",
        "an atomic's `Ordering` argument is accepted and ignored (every op is `SeqCst`); `shibac fix` drops it: `COUNTER.fetch_add(1)`",
    ),
    (
        "AcqRel",
        "an atomic's `Ordering` argument is accepted and ignored (every op is `SeqCst`); `shibac fix` drops it: `COUNTER.fetch_add(1)`",
    ),
    (
        "SeqCst",
        "an atomic's `Ordering` argument is accepted and ignored (every op is `SeqCst`); `shibac fix` drops it: `COUNTER.fetch_add(1)`",
    ),
    ("VFour", "`IpAddr::VFour` is spelled `IpAddr::V4`, as in Rust"),
    ("VSix", "`IpAddr::VSix` is spelled `IpAddr::V6`, as in Rust"),
];

/// The guidance for a name Rust's std has and shibalang does not.
pub(crate) fn guidance(name: &str) -> Option<&'static str> {
    RUST_ONLY
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, text)| *text)
}

/// `(Rust's name, shiba's)` for a std type that is renamed, not left out.
pub(crate) const RENAMED: &[(&str, &str)] = &[("HashMap", "Map"), ("HashSet", "Set")];

/// The shiba name of a renamed Rust type.
pub(crate) fn renamed(name: &str) -> Option<&'static str> {
    RENAMED
        .iter()
        .find(|(rust, _)| *rust == name)
        .map(|(_, shiba)| *shiba)
}
