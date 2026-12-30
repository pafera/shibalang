//! R55: `dec!` of `rust_decimal`, as the constant it makes.

use std::collections::BTreeSet;

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::Visit;

use crate::calls;
use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{count, Rewritten};

pub const PACKAGES: [&str; 2] = ["rust_decimal", "rust_decimal_macros"];

/// Its largest number has 96 bits.
const MAX: i128 = (1 << 96) - 1;
const MAX_SCALE: i32 = 28;

/// `dec!(-1.5)` becomes `rust_decimal::Decimal::from_parts(15, 0, 0, true, 1)`.
pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let own = own(file, crates);
    // The constant is the first crate's, which the macro needs too.
    let decimal = (crates.crates.iter()).find(|(_, package)| *package == PACKAGES[0]);
    let mut done = BTreeSet::new();
    for package in PACKAGES {
        if !crates.standing.contains(package) {
            continue;
        }
        let far = prelude(file, crates, package);
        for found in calls::of_local(text, file, crates, package, &["dec"], &far) {
            let (Some(group), "dec") = (found.given, found.name.as_str()) else {
                continue;
            };
            // A `dec!` that may be another one stays, and is an error.
            if !text[found.start..found.end].contains("::")
                && own.contains(&text[found.start..found.end])
            {
                continue;
            }
            // Rust's compiler refuses the others.
            let Some((number, scale)) = value(group.stream()) else {
                continue;
            };
            // Both crates may bring it in by `*`.
            if !done.insert(found.start) {
                continue;
            }
            let size = number.unsigned_abs();
            let part = |shift: u32| (size >> shift) as u32;
            let new = format!(
                "{}::Decimal::from_parts({}, {}, {}, {}, {scale})",
                decimal.map_or(&found.head, |(name, _)| name),
                part(0),
                part(32),
                part(64),
                number < 0
            );
            edits.replace(found.start..group.span_close().byte_range().end, new);
            count(&mut out.counts, "R55 dec!", 1);
        }
    }
}

/// The names in `file` of macros that are, or may be, others than `dec!`.
fn own(file: &syn::File, crates: &Crate) -> BTreeSet<String> {
    struct Defined(BTreeSet<String>);
    impl<'ast> Visit<'ast> for Defined {
        fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
            self.0.extend(item.ident.as_ref().map(ToString::to_string));
        }
    }
    let mut own = Defined(BTreeSet::new());
    own.visit_file(file);
    for leaf in names::used(file).iter().filter(|leaf| !leaf.glob) {
        let package = leaf.path.first().and_then(|head| crates.package(head));
        if !package.is_some_and(|package| PACKAGES.contains(&package)) {
            own.0.insert(leaf.local().to_string());
        }
    }
    own.0
}

/// `dec`, where `use rust_decimal::prelude::*` brings it in.
fn prelude(file: &syn::File, crates: &Crate, package: &str) -> Vec<(String, String)> {
    (names::used(file).into_iter())
        .filter(|leaf| leaf.glob && leaf.path.len() == 2 && leaf.path[1] == "prelude")
        .filter(|leaf| crates.package(&leaf.path[0]) == Some(package))
        .map(|leaf| ("dec".to_string(), leaf.path[0].clone()))
        .collect()
}

/// The digits and the scale: `1.23e-4`, `0xff`, and with `radix 2` and `exp -3` beside it.
fn value(given: TokenStream) -> Option<(i128, i32)> {
    let (mut radix, mut exp, mut number) = (None, None, None);
    let tokens: Vec<TokenTree> = given.into_iter().collect();
    let comma =
        |token: &TokenTree| matches!(token, TokenTree::Punct(mark) if mark.as_char() == ',');
    for part in tokens.split(comma).filter(|part| !part.is_empty()) {
        let text = |part: &[TokenTree]| part.iter().map(ToString::to_string).collect::<String>();
        let (into, part) = match part {
            [TokenTree::Ident(name), rest @ ..] if name == "radix" => (&mut radix, rest),
            [TokenTree::Ident(name), rest @ ..] if name == "exp" => (&mut exp, rest),
            all => (&mut number, all),
        };
        if into.replace(text(part)).is_some() {
            return None;
        }
    }
    let number = number?;
    let (negative, digits) = match number.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, number.as_str()),
    };
    let exp: i32 = exp.map_or(Some(0), |exp| exp.replace('_', "").parse().ok())?;
    let (size, exp) = match radix {
        Some(radix) => (whole(digits, radix.parse().ok()?)?, exp),
        None => match digits.get(..2) {
            Some("0b") => (whole(&digits[2..], 2)?, exp),
            Some("0o") => (whole(&digits[2..], 8)?, exp),
            Some("0x") => (whole(&digits[2..], 16)?, exp),
            _ => decimal(digits, exp)?,
        },
    };
    let size = match exp {
        0..=MAX_SCALE => size.checked_mul(10i128.pow(exp.unsigned_abs()))?,
        _ if (-MAX_SCALE..0).contains(&exp) => size,
        _ => return None,
    };
    (size <= MAX).then_some((if negative { -size } else { size }, -exp.min(0)))
}

/// `12.5e3` as 125 and an exponent.
fn decimal(digits: &str, exp: i32) -> Option<(i128, i32)> {
    let (digits, more) = digits.split_once(['e', 'E']).unwrap_or((digits, "0"));
    let more: i32 = more.replace('_', "").parse().ok()?;
    let (front, back) = digits.split_once('.').unwrap_or((digits, ""));
    let scale = back.bytes().filter(u8::is_ascii_digit).count();
    whole(front, 10)?;
    let all = whole(&format!("{front}{back}"), 10)?;
    let exp = exp.checked_add(more)?;
    Some((all, exp.checked_sub(i32::try_from(scale).ok()?)?))
}

fn whole(digits: &str, radix: u32) -> Option<i128> {
    let digits = digits.replace('_', "");
    if !(2..=36).contains(&radix) || digits.starts_with(['+', '-']) {
        return None;
    }
    i128::from_str_radix(&digits, radix).ok()
}

#[cfg(test)]
mod tests {
    use super::value;

    /// The numbers of the crate's own tests.
    #[test]
    fn every_form_of_a_number() {
        for (given, wanted) in [
            ("0.00", Some((0, 2))),
            ("- 1.23", Some((-123, 2))),
            ("1.", Some((1, 0))),
            ("-1.111_009", Some((-1_111_009, 6))),
            ("-0b1_1111", Some((-31, 0))),
            ("0o1_777", Some((1023, 0))),
            ("-0x1_Ffff", Some((-131_071, 0))),
            ("1.23e+2", Some((123, 0))),
            ("-1.23e-2", Some((-123, 4))),
            ("9.7E-7", Some((97, 8))),
            ("12e3", Some((12000, 0))),
            ("12345E-28", Some((12345, 28))),
            ("100, radix 2", Some((4, 0))),
            ("radix 36, z1", Some((1261, 0))),
            ("radix 36, -1_xyz", Some((-90683, 0))),
            ("radix 2, 10, exp 5", Some((200_000, 0))),
            ("exp - 3, radix 8, -1_777", Some((-1023, 3))),
            (
                "79_228_162_514_264_337_593_543_950_335",
                Some((79_228_162_514_264_337_593_543_950_335, 0)),
            ),
            ("79_228_162_514_264_337_593_543_950_336", None),
            ("1e-29", None),
            ("1e29", None),
            ("$x", None),
            ("", None),
            ("1, 2", None),
            ("x", None),
        ] {
            assert_eq!(value(given.parse().unwrap()), wanted, "{given}");
        }
    }
}
