//! R41: the macros of `scopeguard` as calls, and the derives of `zeroize` as the
//! impls they stand for.

use std::collections::BTreeSet;

use quote::ToTokens;
use syn::{Attribute, Data, DeriveInput, Fields};

use crate::calls;
use crate::edits::Edits;
use crate::errors::{Paths, Types};
use crate::names::{self, Crate};
use crate::rules::{count, range, whole_line, Rewritten};
use syn::visit::Visit;

const RULE: &str = "R41 guards";

/// Stands for the call that wipes a field, until it is known which.
const WIPE: &str = "WIPE";

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if crates.standing.contains("scopeguard") {
        defers(text, file, crates, edits, out);
    }
    if crates.standing.contains("zeroize") {
        derives(text, file, crates, edits, out);
    }
}

fn defers(text: &str, file: &syn::File, crates: &Crate, edits: &mut Edits, out: &mut Rewritten) {
    let mut words = BTreeSet::new();
    if let Ok(tokens) = text.parse() {
        names::words(tokens, &mut words);
    }
    // A `drop(_guard)` of the file's own must not find ours.
    let name = std::iter::once("_guard".to_string())
        .chain((2..=words.len() + 2).map(|at| format!("_guard_{at}")))
        .find(|name| !words.contains(name))
        .unwrap_or_default();
    let macros = ["defer", "defer_on_success", "defer_on_unwind"];
    for found in calls::of_these(text, file, crates, "scopeguard", &macros) {
        let guard = match found.name.as_str() {
            "defer" => "guard",
            "defer_on_success" => "guard_on_success",
            "defer_on_unwind" => "guard_on_unwind",
            _ => continue,
        };
        let Some(group) = found.given else {
            continue;
        };
        // Only the ends change, so one inside another is found too.
        let open = group.span_open().byte_range().end;
        let close = group.span_close().byte_range();
        let ended = text[close.end..].trim_start().starts_with(';');
        let head = &found.head;
        edits.replace(
            found.start..open,
            format!("let {name} = {head}::{guard}((), |_| {{"),
        );
        edits.replace(close, if ended { "})" } else { "});" });
        count(&mut out.counts, RULE, 1);
    }
}

fn derives(text: &str, file: &syn::File, crates: &Crate, edits: &mut Edits, out: &mut Rewritten) {
    let uses = names::uses(file);
    let starred = names::starred(file, crates, "zeroize");
    // The name here, the crate's name, the derive.
    let named: Vec<(&str, &str, &str)> =
        (uses.iter().flat_map(|item| &item.leaves))
            .filter_map(|leaf| match leaf.path.as_slice() {
                [head, name] if ours(head, name, crates) => {
                    Some((leaf.local(), head.as_str(), name.as_str()))
                }
                _ => None,
            })
            .chain(starred.iter().flat_map(|head| {
                ["Zeroize", "ZeroizeOnDrop"].map(|name| (name, head.as_str(), name))
            }))
            .collect();
    let which = |path: &syn::Path| -> Option<(String, bool)> {
        let parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        let (head, name) = match parts.as_slice() {
            [one] => {
                let (_, head, name) = named.iter().find(|(local, _, _)| local == one)?;
                (head.to_string(), name.to_string())
            }
            [head, name] if ours(head, name, crates) => (head.clone(), name.clone()),
            _ => return None,
        };
        Some((head, name == "ZeroizeOnDrop"))
    };
    let mut types = Types(Vec::new());
    types.visit_file(file);
    for input in &types.0 {
        let mut head = None;
        let (mut wipes, mut drops) = (false, false);
        let mut lists = Vec::new();
        for attribute in input
            .attrs
            .iter()
            .filter(|one| one.path().is_ident("derive"))
        {
            let Ok(list) = attribute.parse_args_with(Paths::parse_terminated) else {
                continue;
            };
            let mut found = false;
            for (name, on_drop) in list.iter().filter_map(&which) {
                head = Some(name);
                found = true;
                wipes |= !on_drop;
                drops |= on_drop;
            }
            if found {
                lists.push((attribute, list));
            }
        }
        let Some(head) = head else {
            continue;
        };
        let Some(impls) = impls(text, input, &head, wipes, drops, edits) else {
            continue;
        };
        for (attribute, list) in &lists {
            let rest: Vec<&str> = (list.iter())
                .filter(|path| which(path).is_none())
                .map(|path| &text[range(path)])
                .collect();
            if rest.is_empty() {
                edits.replace(whole_line(text, range(attribute)), "");
            } else {
                edits.replace(range(list), rest.join(", "));
            }
        }
        edits.after(range(input).end, impls);
        count(&mut out.counts, RULE, 1);
    }
}

fn ours(head: &str, name: &str, crates: &Crate) -> bool {
    crates.package(head) == Some("zeroize") && matches!(name, "Zeroize" | "ZeroizeOnDrop")
}

/// What a `#[zeroize(..)]` says; `None` for something this does not know.
fn marks(attributes: &[Attribute]) -> Option<(bool, bool)> {
    let (mut skip, mut drop) = (false, false);
    for one in attributes
        .iter()
        .filter(|one| one.path().is_ident("zeroize"))
    {
        one.parse_nested_meta(|meta| {
            if meta.path.is_ident("skip") {
                skip = true;
            } else if meta.path.is_ident("drop") {
                drop = true;
            } else {
                return Err(meta.error("another mark"));
            }
            Ok(())
        })
        .ok()?;
    }
    Some((skip, drop))
}

/// The impls, or `None` for a type whose derive stays, which is an error in shiba:
/// one with a type or const parameter, a `bound`, or a field with a `cfg`.
fn impls(
    text: &str,
    input: &DeriveInput,
    head: &str,
    wipes: bool,
    drops: bool,
    edits: &mut Edits,
) -> Option<String> {
    let plain = |param| matches!(param, &syn::GenericParam::Lifetime(_));
    if !input.generics.params.iter().all(plain) {
        return None;
    }
    let (_, old_drop) = marks(&input.attrs)?;
    let mut gone: Vec<&Attribute> = input.attrs.iter().collect();
    let made = match &input.data {
        Data::Struct(data) => {
            let mut lines = String::new();
            for (at, field) in data.fields.iter().enumerate() {
                gone.extend(&field.attrs);
                if field.attrs.iter().any(|one| one.path().is_ident("cfg")) {
                    return None;
                }
                if !marks(&field.attrs)?.0 {
                    let name = (field.ident.as_ref()).map_or(at.to_string(), ToString::to_string);
                    lines.push_str(&format!("        {WIPE}(&mut self.{name});\n"));
                }
            }
            lines
        }
        Data::Enum(data) => {
            let mut arms = String::new();
            for one in &data.variants {
                gone.extend(&one.attrs);
                if one.attrs.iter().any(|one| one.path().is_ident("cfg")) {
                    return None;
                }
                arms.push_str(&arm(one, &mut gone)?);
            }
            if arms.is_empty() {
                arms
            } else {
                format!("        match self {{\n{arms}        }}\n")
            }
        }
        Data::Union(_) => return None,
    };
    for attribute in gone {
        if attribute.path().is_ident("zeroize") {
            edits.replace(whole_line(text, range(attribute)), "");
        }
    }
    let (generics, arguments, bounds) = input.generics.split_for_impl();
    let compact = |tokens: proc_macro2::TokenStream| tokens.to_string().replace("' ", "'");
    let of = format!(
        "{}{} {}",
        input.ident,
        compact(arguments.to_token_stream()),
        compact(bounds.to_token_stream())
    );
    let (of, generics) = (of.trim_end(), compact(generics.to_token_stream()));
    let outer = (input.attrs.iter())
        .filter(|one| one.path().is_ident("cfg"))
        .map(|one| format!("{}\n", &text[range(one)]))
        .collect::<String>();
    let body = made.replace(WIPE, &format!("{head}::Zeroize::zeroize"));
    // `#[derive(ZeroizeOnDrop)]` leaves a field that only wipes itself to its own drop, and
    // which one that is, the two traits decide by the field's type.
    let on_drop = if drops && !made.is_empty() {
        let calls = made.lines().map(|line| match line.split_once(WIPE) {
            Some((before, place)) => {
                format!("{before}{}.wipe_or_leave();\n", place.trim_end_matches(';'))
            }
            None => format!("{line}\n"),
        });
        format!(
            "        use {head}::derive::{{Leave, Wipe}};\n{}",
            calls.collect::<String>()
        )
    } else {
        body.clone()
    };
    let mut made = String::new();
    if wipes {
        made.push_str(&format!(
            "\n\n{outer}impl{generics} {head}::Zeroize for {of} {{\n    \
             fn zeroize(&mut self) {{\n{body}    }}\n}}"
        ));
    }
    if drops || old_drop {
        made.push_str(&format!(
            "\n\n{outer}impl{generics} Drop for {of} {{\n    fn drop(&mut self) {{\n{on_drop}    }}\n}}"
        ));
    }
    if drops {
        made.push_str(&format!(
            "\n\n{outer}impl{generics} {head}::ZeroizeOnDrop for {of} {{}}"
        ));
    }
    Some(made)
}

fn arm<'a>(one: &'a syn::Variant, gone: &mut Vec<&'a Attribute>) -> Option<String> {
    let skipped = marks(&one.attrs)?.0;
    let (mut bound, mut lines) = (Vec::new(), String::new());
    for (at, field) in one.fields.iter().enumerate() {
        gone.extend(&field.attrs);
        if field.attrs.iter().any(|one| one.path().is_ident("cfg")) {
            return None;
        }
        let wiped = !marks(&field.attrs)?.0 && !skipped;
        // A name of its own, for a field called `self` or like the crate.
        let local = format!("field_{at}");
        if wiped {
            lines.push_str(&format!("                {WIPE}({local});\n"));
        }
        match (&field.ident, wiped) {
            (Some(name), true) => bound.push(format!("{name}: {local}")),
            (Some(_), false) => {}
            (None, true) => bound.push(local),
            (None, false) => bound.push("_".to_string()),
        }
    }
    let fields = match &one.fields {
        Fields::Named(_) => {
            bound.push("..".to_string());
            format!(" {{ {} }}", bound.join(", "))
        }
        Fields::Unnamed(_) => format!("({})", bound.join(", ")),
        Fields::Unit => String::new(),
    };
    let name = &one.ident;
    Some(format!(
        "            Self::{name}{fields} => {{\n{lines}            }}\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(text: &str) -> String {
        let mut crates = Crate::default();
        for name in ["scopeguard", "zeroize"] {
            crates.crates.insert(name.into(), name.into());
            crates.standing.insert(name.into());
        }
        crate::rules::rewrite(text, &crates).unwrap().unwrap().text
    }

    #[test]
    fn a_defer_is_a_guard() {
        assert_eq!(
            after(
                "use scopeguard::defer;\nfn f() {\n    defer! { a(); defer!(b()); }\n    c();\n}\n"
            ),
            "fn f() {\n    let _guard = scopeguard::guard((), |_| { a(); let _guard = \
             scopeguard::guard((), |_| {b()}); });\n    c();\n}\n"
        );
        let new =
            after("use scopeguard::*;\nfn f() { let _guard = l(); defer!(b()); drop(_guard); }\n");
        assert!(
            new.contains("let _guard_2 = scopeguard::guard((), |_| {b()});"),
            "{new}"
        );
        let new = after("fn f() { scopeguard::defer_on_unwind! { a() } }\n");
        assert!(
            new.contains("scopeguard::guard_on_unwind((), |_| { a() });"),
            "{new}"
        );
    }

    #[test]
    fn a_derive_is_its_impls() {
        let new = after(
            "use zeroize::{Zeroize, ZeroizeOnDrop};\n#[derive(Clone, Zeroize, ZeroizeOnDrop)]\n\
             struct Key<'a> {\n    bytes: [u8; 32],\n    #[zeroize(skip)]\n    name: &'a str,\n}\n",
        );
        for part in [
            "#[derive(Clone)]\nstruct Key<'a> {\n    bytes: [u8; 32],\n    name: &'a str,\n}",
            "impl< 'a > zeroize::Zeroize for Key< 'a > {\n    fn zeroize(&mut self) {\n        \
             zeroize::Zeroize::zeroize(&mut self.bytes);\n    }\n}",
            "impl< 'a > Drop for Key< 'a > {\n    fn drop(&mut self) {\n        \
             use zeroize::derive::{Leave, Wipe};\n        \
             (&mut self.bytes).wipe_or_leave();\n    }\n}",
            "impl< 'a > zeroize::ZeroizeOnDrop for Key< 'a > {}",
        ] {
            assert!(new.contains(part), "{part}\n---\n{new}");
        }
        let new = after("use zeroize::*;\n#[derive(Zeroize)]\nstruct A(u8);\n");
        assert!(new.contains("impl zeroize::Zeroize for A {"), "{new}");
        let new = after(
            "#[derive(zeroize::Zeroize)]\n#[zeroize(drop)]\nenum E {\n    A(u8, #[zeroize(skip)] \
             u8),\n    B { x: u8 },\n    #[zeroize(skip)]\n    C(u8),\n    D,\n}\n",
        );
        for part in [
            "Self::A(field_0, _) => {\n                zeroize::Zeroize::zeroize(field_0);\n",
            "Self::B { x: field_0, .. } => {",
            "Self::C(_) => {\n            }",
            "Self::D => {\n            }",
            "impl Drop for E {",
        ] {
            assert!(new.contains(part), "{part}\n---\n{new}");
        }
        assert!(
            !new.contains("derive") && !new.contains("#[zeroize"),
            "{new}"
        );
    }

    #[test]
    fn a_form_it_does_not_know_stays() {
        for text in [
            "#[derive(zeroize::Zeroize)]\nstruct A<T>(T);\n",
            "#[derive(zeroize::Zeroize)]\n#[zeroize(bound = \"\")]\nstruct A(u8);\n",
        ] {
            assert!(after(text).contains("derive(zeroize::Zeroize)"), "{text}");
        }
    }
}
