//! The LLVM function attributes a definition earns.

use shiba_mono::{inline_kind, Inline};
use shiba_typeck::GlobalCtxt;

/// The attribute names to put on a function LLVM defines, in a fixed order.
///
/// None is `nounwind`: a panic unwinds through every frame (a forced
/// unwind, `thread.c`), running the landing pads of those that hold
/// values to drop; `uwtable` keeps the tables of those that hold none.
#[must_use]
pub fn function_attrs(ctxt: &GlobalCtxt<'_>, def: shiba_hir::DefId) -> Vec<&'static str> {
    let mut attrs = Vec::new();
    if shiba_mono::has_attr(ctxt, def, "cold") {
        // `#[cold]` implies `noinline` in LLVM only when both are written.
        attrs.push("cold");
        attrs.push("noinline");
    } else {
        match inline_kind(ctxt, def) {
            Some(Inline::Always) => attrs.push("alwaysinline"),
            Some(Inline::Hint) => attrs.push("inlinehint"),
            Some(Inline::Never) => attrs.push("noinline"),
            None => {}
        }
    }
    attrs.push("uwtable");
    attrs
}

/// The attribute names to put on a C runtime function the backend declares.
///
/// `noreturn` says control never comes back; `cold` keeps it off the path the
/// optimizer inlines and unrolls along. Every one but those a panic
/// unwinds through ([`may_unwind`]) is `nounwind`, so its callers need no
/// `invoke` and LLVM can infer `nounwind` for theirs.
#[must_use]
pub fn runtime_attrs(symbol: &str) -> Vec<&'static str> {
    let mut attrs = Vec::new();
    if matches!(
        symbol,
        "shiba_rt_panic_at" | "shiba_rt_panic_coded" | "shiba_rt_exit" | "shiba_rt_abort"
    ) {
        attrs.push("noreturn");
        attrs.push("cold");
    }
    if !may_unwind(symbol) {
        attrs.push("nounwind");
    }
    attrs
}

/// Whether a panic may unwind out of the C function `symbol`: the
/// runtime's panic entry points and the calls that run Shiba code on this
/// thread. Any other C function never unwinds: a panic leaving a user
/// `extern "c"` function it calls back aborts.
#[must_use]
pub fn may_unwind(symbol: &str) -> bool {
    (symbol.starts_with("shiba_rt_panic") && symbol != "shiba_rt_panic_cannot_unwind")
        || matches!(symbol, "shiba_rt_thread_contain" | "shiba_rt_catch")
}
