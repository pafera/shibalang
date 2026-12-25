//! The closed set of attributes (SPEC §7).
//!
//! `#[cfg(...)]` filtering walks every node that can carry an attribute, so
//! the name check rides along with it: a name the compiler does not read is
//! `E0501` rather than silently ignored.

use shiba_ast::Attr;
use shiba_diag::{codes, Diagnostic, ErrorSink};

/// Every attribute name the compiler reads. SPEC §7 lists the set;
/// two are the compiler's own — `track_caller` and
/// `unsafe_no_mangle` — and are used by std and by exported libraries.
const KNOWN: &[&str] = &[
    // Rust's lint levels: shiba has its own lints (`shiba.lint`), so these
    // are read and ignored.
    "allow",
    "bench",
    "cfg",
    "cold",
    "deny",
    "deprecated",
    "derive",
    "expect",
    "export",
    "forbid",
    "ignore",
    "inline",
    "json",
    "may_dangle",
    "must_use",
    "no_drop",
    "not_prelude",
    "repr",
    "should_panic",
    "stores_args",
    "test",
    "track_caller",
    "unsafe_no_mangle",
    "warn",
];

/// Report every attribute in `attrs` whose name is not one the compiler reads.
/// `#[stores_args]` says that a method keeps in `*self` what its arguments
/// borrow. It only adds checks for the caller, and only a type's own methods
/// have them: [`check_trait_member`] refuses it on a trait's. `#[default]` marks the `Default` variant, so it is known on a
/// variant only.
pub fn check(attrs: &[Attr], in_std: bool, variant: bool, sink: &mut ErrorSink) {
    for attr in attrs {
        let name = attr.name.name.as_str();
        // `#[tokio::main]`/`#[tokio::test]` are an async runtime's; the
        // parser already reports them as `E0755` (shibalang has no async), so
        // they are not also an unknown attribute.
        if name == "tokio" {
            continue;
        }
        if name == "default" {
            if !variant {
                sink.emit(Diagnostic::error(
                    codes::E0501,
                    attr.span,
                    "`default` is valid on an enum variant only",
                ));
            }
            continue;
        }
        if KNOWN.contains(&name) {
            if matches!(name, "may_dangle" | "no_drop" | "not_prelude") && !in_std {
                sink.emit(Diagnostic::error(
                    codes::E0501,
                    attr.span,
                    format!("`{name}` is the compiler's own attribute; it is used by `std` only"),
                ));
            }
            continue;
        }
        let message = if name == "doc" {
            String::from("`doc` is not an attribute the compiler knows; write a `///` doc comment")
        } else {
            format!("`{name}` is not an attribute the compiler knows")
        };
        sink.emit(Diagnostic::error(codes::E0501, attr.span, message));
    }
}

/// Report `#[stores_args]` on a trait's method, in the trait or an impl of it:
/// a call through the trait does not say which type keeps the borrows.
pub fn check_trait_member(attrs: &[Attr], sink: &mut ErrorSink) {
    for attr in attrs {
        if attr.name.name.as_str() == "stores_args" {
            sink.emit(Diagnostic::error(
                codes::E0501,
                attr.span,
                "`stores_args` is valid on a method of the type itself, not of a trait",
            ));
        }
    }
}
