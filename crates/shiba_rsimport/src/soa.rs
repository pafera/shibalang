//! R60: `#[derive(StructOfArray)]` of `soa_derive` as `#[derive(SoA)]`.

use std::collections::{BTreeMap, BTreeSet};

use syn::{Data, DeriveInput, Fields, Type};

use crate::calls;
use crate::edits::Edits;
use crate::errors::{Paths, Types};
use crate::names::{self, Crate};
use crate::rules::{count, range, whole_line, Rewritten};
use syn::visit::Visit;

const RULE: &str = "R60 soa_derive";
pub const CRATE: &str = "soa_derive";
pub const TRAIT: &str = "StructOfArray";

/// What the new types derive when the struct does.
const DERIVED: [&str; 3] = ["Clone", "Debug", "PartialEq"];

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let mut impls = Impls {
        soas: &crates.soas,
        others: BTreeSet::new(),
        found: Vec::new(),
    };
    impls.others = others(file, &crates.soas);
    impls.visit_file(file);
    out.differ.append(&mut impls.found);
    let uses = names::uses(file);
    let mut named: Vec<&str> = (uses.iter().flat_map(|item| &item.leaves))
        .filter(|leaf| is_derive(&leaf.path, crates))
        .map(names::Leaf::local)
        .collect();
    if !names::starred(file, crates, CRATE).is_empty() {
        named.push(TRAIT);
    }
    let names_it = |path: &syn::Path| {
        let parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        match parts.as_slice() {
            [one] => named.contains(&one.as_str()),
            parts => is_derive(parts, crates),
        }
    };
    // Its trait is used too, or another module has it from here.
    let mut other = Others {
        names_it: &names_it,
        found: false,
    };
    other.visit_file(file);
    let gives_on = |item: &names::Use| {
        let is_pub = text[item.place.clone()]
            .split("use")
            .next()
            .unwrap_or("")
            .contains("pub");
        let is = |leaf: &names::Leaf| is_derive(&leaf.path, crates);
        // `use super::StructOfArray`.
        let again =
            |leaf: &names::Leaf| leaf.path.last().is_some_and(|name| name == TRAIT) && !is(leaf);
        is_pub && item.leaves.iter().any(is) || item.leaves.iter().any(again)
    };
    let mut kept = other.found || uses.iter().any(gives_on);
    let zips = calls::of_these(text, file, crates, CRATE, &["soa_zip"]);
    for found in (zips.iter()).filter(|found| found.name == "soa_zip" && found.given.is_some()) {
        kept = true;
        let line = text[..found.start].matches('\n').count() + 1;
        let what = "`soa_zip!` has no counterpart: walk the columns with `zip`, or use `iter()`";
        out.findings.push((line, what.to_string()));
    }
    let mut words = BTreeSet::new();
    if let Ok(tokens) = text.parse() {
        names::words(tokens, &mut words);
    }
    let mut types = Types(Vec::new());
    types.visit_file(file);
    for input in &types.0 {
        let mut lists = Vec::new();
        for attribute in (input.attrs.iter()).filter(|one| one.path().is_ident("derive")) {
            if let Ok(list) = attribute.parse_args_with(Paths::parse_terminated) {
                lists.extend(list);
            }
        }
        let Some(place) = lists.iter().find(|path| names_it(path)).map(range) else {
            continue;
        };
        if let Some(why) = refused(input, &lists) {
            kept = true;
            let line = input.ident.span().start().line;
            let name = &input.ident;
            let what = format!("`StructOfArray` of `{name}` is not `#[derive(SoA)]`: {why}");
            out.findings.push((line, what));
            continue;
        }
        edits.replace(place, "SoA");
        for attribute in (input.attrs.iter()).filter(|one| one.path().is_ident("soa_derive")) {
            edits.replace(whole_line(text, range(attribute)), "");
        }
        count(&mut out.counts, RULE, 1);
        let name = &input.ident;
        let line = name.span().start().line;
        let derives = |of: &str| lists.iter().any(|one| one.is_ident(of));
        if !derives("Clone") && crates.owned {
            let what = format!(
                "`{name}` does not derive `Clone`: `to_owned()` of a `{name}Ref` then gives a \
                 `{name}Ref` and not a `{name}`, as it does with `soa_derive` if the fields are \
                 `Clone`"
            );
            out.differ.push((line, what));
        }
        if crates.drops && !(fields(input)).all(|field| only_frees(&field.ty, crates)) {
            let what = format!(
                "a `{name}Vec` that is dropped drops one column after the other; that of \
                 `soa_derive` drops whole rows, the last one first: it matters where a `Drop` has an effect"
            );
            out.differ.push((line, what));
        }
        let slices = [
            format!("{name}Slice"),
            format!("{name}SliceMut"),
            "as_slice".to_string(),
            "as_mut_slice".to_string(),
        ];
        if slices.iter().any(|one| words.contains(one)) {
            let what = format!(
                "`{name}Vec` has no slices: sort with its own `sort_by_key`, and take the slice of \
                 a column (`all.x.as_slice()`)"
            );
            out.findings.push((line, what));
        }
    }
    if kept {
        return;
    }
    for item in &uses {
        if let [leaf] = item.leaves.as_slice() {
            // Of a `use soa_derive::*`, only what the crate names itself is left.
            let all = leaf.glob
                && matches!(leaf.path.as_slice(), [head] if crates.package(head) == Some(CRATE))
                && !words
                    .iter()
                    .any(|word| word.contains("SoA") && word != "SoA");
            if is_derive(&leaf.path, crates) || all {
                edits.replace(whole_line(text, item.place.clone()), "");
            }
        }
    }
}

fn fields(input: &DeriveInput) -> impl Iterator<Item = &syn::Field> {
    let data = match &input.data {
        Data::Struct(data) => Some(&data.fields),
        _ => None,
    };
    data.into_iter().flatten()
}

/// Whether dropping a `ty` does no more than free memory.
fn only_frees(ty: &Type, crates: &Crate) -> bool {
    const PLAIN: [&str; 28] = [
        "Arc", "BTreeMap", "BTreeSet", "Box", "Duration", "HashMap", "HashSet", "Instant",
        "Option", "PathBuf", "Rc", "String", "Vec", "VecDeque", "bool", "char", "f32", "f64",
        "i128", "i16", "i32", "i64", "i8", "isize", "str", "u16", "u32", "u64",
    ];
    const MORE: [&str; 3] = ["u128", "u8", "usize"];
    match ty {
        Type::Reference(_) | Type::Ptr(_) | Type::FnPtr(_) => true,
        Type::Array(of) => only_frees(&of.elem, crates),
        Type::Slice(of) => only_frees(&of.elem, crates),
        Type::Paren(of) => only_frees(&of.elem, crates),
        Type::Tuple(of) => of.elems.iter().all(|ty| only_frees(ty, crates)),
        Type::Path(path) => path.path.segments.last().is_some_and(|last| {
            let name = last.ident.to_string();
            let given = match &last.arguments {
                syn::PathArguments::AngleBracketed(given) => {
                    given.args.iter().all(|arg| match arg {
                        syn::GenericArgument::Type(ty) => only_frees(ty, crates),
                        _ => true,
                    })
                }
                _ => true,
            };
            let plain = PLAIN.contains(&name.as_str()) || MORE.contains(&name.as_str());
            plain && given && !crates.defined.contains(&name)
        }),
        _ => false,
    }
}

/// For each struct of the project that has the derive, what else it derives.
pub type Soas = BTreeMap<String, BTreeSet<String>>;

/// The names of `soas` that this file gives to a type without the derive.
fn others(file: &syn::File, soas: &Soas) -> BTreeSet<String> {
    let mut defined = names::defined_in(file);
    let mut own = Soas::new();
    made_in(file, &mut own);
    defined.retain(|name| !own.contains_key(name));
    let has = |name: &&String| soas.contains_key(*name) || row_of(name, soas).is_some();
    defined.iter().filter(has).cloned().collect()
}

/// What the struct derives that `name` is a made type of.
fn row_of<'s>(name: &str, soas: &'s Soas) -> Option<&'s BTreeSet<String>> {
    (["Vec", "RefMut", "Ref"].iter()).find_map(|end| soas.get(name.strip_suffix(end)?))
}

/// The `impl`s that do not go with the derive.
struct Impls<'a> {
    soas: &'a Soas,
    others: BTreeSet<String>,
    found: Vec<(usize, String)>,
}

impl<'ast> Visit<'ast> for Impls<'_> {
    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if let (Some((of, _)), Type::Path(on)) = (&item.trait_, &*item.self_ty) {
            if let (Some(of), Some(on)) = (of.segments.last(), on.path.segments.last()) {
                let (of, on) = (of.ident.to_string(), on.ident.to_string());
                if !self.others.contains(&on) {
                    let line = item.impl_token.span.start().line;
                    (self.found).extend(against(&of, &on, self.soas).map(|what| (line, what)));
                }
            }
        }
        syn::visit::visit_item_impl(self, item);
    }
}

/// What does not go with the derive in an `impl of for on`.
fn against(of: &str, on: &str, soas: &Soas) -> Option<String> {
    if soas.contains_key(on) {
        return match of {
            "AsRef" | "AsMut" | "Deref" => {
                let (call, gives) = match of {
                    "AsMut" => ("as_mut", "RefMut"),
                    _ => ("as_ref", "Ref"),
                };
                Some(format!(
                    "`soa_derive` gives `{on}` a method `{call}()` that makes a `{on}{gives}`, and \
                     `#[derive(SoA)]` does not: a `{call}()` of a `{on}` is now that of this `{of}`"
                ))
            }
            "Drop" => Some(format!(
                "`#[derive(SoA)]` refuses a struct with a `Drop`: move it to the type of a field \
                 of `{on}`"
            )),
            _ => None,
        };
    }
    row_of(on, soas)?.contains(of).then(|| {
        format!(
            "`{on}` has `{of}` already, since its struct derives it: leave this one out, or write \
             the struct's by hand"
        )
    })
}

/// The structs of `text` that have the derive.
pub fn made(text: &str, found: &mut Soas) {
    if !text.contains(TRAIT) {
        return;
    }
    if let Ok(file) = crate::tree::parse(text, syn::parse_file) {
        made_in(&file, found);
    }
}

fn made_in(file: &syn::File, found: &mut Soas) {
    let named: BTreeSet<String> = (names::uses(file).iter().flat_map(|item| &item.leaves))
        .filter(|leaf| leaf.path.last().is_some_and(|name| name == TRAIT))
        .map(|leaf| leaf.local().to_string())
        .chain([TRAIT.to_string()])
        .collect();
    let mut types = Types(Vec::new());
    types.visit_file(file);
    for input in &types.0 {
        let mut derives = BTreeSet::new();
        for attribute in (input.attrs.iter()).filter(|one| one.path().is_ident("derive")) {
            if let Ok(list) = attribute.parse_args_with(Paths::parse_terminated) {
                let last = |path: &syn::Path| path.segments.last().map(|one| one.ident.to_string());
                derives.extend(list.iter().filter_map(last));
            }
        }
        if derives.iter().any(|name| named.contains(name)) {
            found
                .entry(input.ident.to_string())
                .or_default()
                .extend(derives);
        }
    }
}

/// Whether a path outside a derive names the trait.
struct Others<'a> {
    names_it: &'a dyn Fn(&syn::Path) -> bool,
    found: bool,
}

impl<'ast> Visit<'ast> for Others<'_> {
    fn visit_path(&mut self, path: &'ast syn::Path) {
        let mut start = path.clone();
        while !start.segments.is_empty() && !self.found {
            self.found = (self.names_it)(&start);
            start.segments.pop();
        }
        syn::visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let mut words = BTreeSet::new();
        names::words(call.tokens.clone(), &mut words);
        for word in &words {
            // Not one that names no path, as `_`.
            if let Ok(path) = syn::parse_str::<syn::Path>(word) {
                self.found |= (self.names_it)(&path);
            }
        }
        syn::visit::visit_macro(self, call);
    }
}

/// Whether code of `text` names the derive, whatever it comes from.
pub fn names_it(text: &str) -> bool {
    let mut words = BTreeSet::new();
    if text.contains(TRAIT) {
        names::words(text.parse().unwrap_or_default(), &mut words);
    }
    words.contains(TRAIT)
}

fn is_derive(path: &[String], crates: &Crate) -> bool {
    matches!(path, [head, name] if name == TRAIT && crates.package(head) == Some(CRATE))
}

/// What of `input`, which derives `derives`, `SoA` does not do.
fn refused(input: &DeriveInput, derives: &[syn::Path]) -> Option<String> {
    let Data::Struct(data) = &input.data else {
        return Some("it is not a struct".to_string());
    };
    let Fields::Named(fields) = &data.fields else {
        return Some("its fields have no names".to_string());
    };
    if !input.generics.params.is_empty() {
        return Some("it has generic parameters".to_string());
    }
    let nested =
        |field: &syn::Field| (field.attrs.iter()).any(|one| one.path().is_ident("nested_soa"));
    if fields.named.iter().any(nested) {
        return Some("`#[nested_soa]` has no counterpart".to_string());
    }
    for attribute in &input.attrs {
        if attribute.path().is_ident("soa_attr") {
            return Some("`#[soa_attr(..)]` has no counterpart".to_string());
        }
        if !attribute.path().is_ident("soa_derive") {
            continue;
        }
        let Ok(asked) = attribute.parse_args_with(Paths::parse_terminated) else {
            return Some("its `#[soa_derive(..)]` is not a list of traits".to_string());
        };
        for path in &asked {
            let is = |name: &str| path.is_ident(name);
            let has = |name: &str| derives.iter().any(|one| one.is_ident(name));
            match DERIVED.into_iter().find(|name| is(name)) {
                Some(name) if !has(name) => {
                    return Some(format!(
                        "its types have `{name}` only when the struct derives it"
                    ));
                }
                None if !is("Default") => {
                    let name = path.segments.last().map(|part| part.ident.to_string());
                    let name = name.unwrap_or_default();
                    return Some(format!("its types cannot derive `{name}`"));
                }
                _ => {}
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;
    use crate::rules::Rewritten;

    fn new(text: &str) -> Rewritten {
        let mut crates = Crate::default();
        crates
            .crates
            .insert("soa_derive".into(), "soa_derive".into());
        crate::rules::rewrite(text, &crates).unwrap().unwrap()
    }

    #[test]
    fn a_derive_is_soa() {
        let made = new(
            "use soa_derive::StructOfArray;\n#[derive(Clone, Debug, StructOfArray)]\n\
             #[soa_derive(Clone, Debug)]\npub struct P {\n    x: f32,\n}\n",
        );
        assert_eq!(
            made.text,
            "#[derive(Clone, Debug, SoA)]\npub struct P {\n    x: f32,\n}\n"
        );
        assert!(made.findings.is_empty(), "{:?}", made.findings);
        for text in [
            "#[derive(soa_derive::StructOfArray)]\nstruct P {\n    x: f32,\n}\n",
            "use soa_derive::StructOfArray as Soa;\n#[derive(Soa)]\nstruct P {\n    x: f32,\n}\n",
        ] {
            assert_eq!(
                new(text).text,
                "#[derive(SoA)]\nstruct P {\n    x: f32,\n}\n"
            );
        }
    }

    #[test]
    fn what_soa_does_not_do_stays_and_is_said() {
        for (item, why) in [
            ("struct P(f32);", "its fields have no names"),
            ("struct P<T> { x: T }", "it has generic parameters"),
            ("struct P { #[nested_soa] x: Q }", "`#[nested_soa]`"),
            (
                "#[soa_attr(Vec, cfg(test))] struct P { x: f32 }",
                "`#[soa_attr(..)]`",
            ),
            (
                "#[soa_derive(Serialize)] struct P { x: f32 }",
                "cannot derive `Serialize`",
            ),
            (
                "#[soa_derive(Debug)] struct P { x: f32 }",
                "`Debug` only when",
            ),
            (
                "struct P { x: f32 }\nfn f(p: &PVec) { soa_zip!(p, [x]); }",
                "`soa_zip!` has no counterpart",
            ),
        ] {
            let made = new(&format!(
                "use soa_derive::*;\n#[derive(StructOfArray)]\n{item}\n"
            ));
            assert!(made.text.contains("use soa_derive::*;"), "{}", made.text);
            assert_eq!(made.findings.len(), 1, "{item}");
            assert!(made.findings[0].1.contains(why), "{:?}", made.findings);
        }
        let made = new(
            "use soa_derive::StructOfArray;\n#[derive(StructOfArray)]\nstruct P {\n    x: f32,\n}\n\
             fn f(all: &mut PVec) {\n    all.as_mut_slice().sort_by_key(|p| *p.x as i32);\n}\n",
        );
        assert!(
            made.findings[0].1.contains("`PVec` has no slices"),
            "{:?}",
            made.findings
        );
        for item in [
            "type All = <P as StructOfArray>::Type;",
            "fn f<T: StructOfArray>() {}",
            "pub use soa_derive::StructOfArray;",
            "mod d {\n    use super::StructOfArray;\n}",
            "fn f() { println!(\"{}\", size_of::<<P as StructOfArray>::Type>()); }",
        ] {
            let text = format!(
                "use soa_derive::StructOfArray;\n#[derive(StructOfArray)]\nstruct P {{\n    x: f32,\n}}\n{item}\n"
            );
            let made = new(&text).text;
            assert!(made.contains("use soa_derive::StructOfArray"), "{made}");
            assert!(made.contains("derive(SoA)"), "{made}");
        }
        // Another crate's derive of that name.
        let other =
            "use other::StructOfArray;\n#[derive(StructOfArray)]\nstruct P {\n    x: f32,\n}\n";
        assert_eq!(new(other).text, other);
    }

    /// Of a project whose struct `P` derives `derives` too.
    fn uses(text: &str, derives: &str) -> Rewritten {
        let mut crates = Crate {
            drops: true,
            owned: true,
            ..Crate::default()
        };
        crates
            .crates
            .insert("soa_derive".into(), "soa_derive".into());
        let struct_ = format!(
            "use soa_derive::StructOfArray;\n#[derive({derives}, StructOfArray)]\nstruct P {{\n    x: f32,\n}}\n"
        );
        super::made(&struct_, &mut crates.soas);
        let tokens: proc_macro2::TokenStream = text.parse().unwrap();
        crates.add(&syn::parse_file(text).unwrap(), tokens);
        crate::rules::rewrite(text, &crates).unwrap().unwrap()
    }

    #[test]
    fn what_differs_from_the_crate_is_said() {
        let said = |text: &str, derives: &str| {
            let made = uses(text, derives);
            let all: Vec<String> = made.differ.into_iter().map(|(_, what)| what).collect();
            all.join("\n")
        };
        let derive = |derives: &str, ty: &str| {
            format!("use soa_derive::StructOfArray;\n#[derive({derives}, StructOfArray)]\nstruct P {{\n    x: {ty},\n}}\n")
        };
        assert!(said(&derive("Debug", "f32"), "Debug").contains("does not derive `Clone`"));
        assert!(said(&derive("Clone", "Loud"), "Clone").contains("one column after the other"));
        assert!(said(&derive("Clone", "Option<Vec<Loud>>"), "Clone").contains("one column"));
        assert_eq!(
            said(&derive("Clone", "Vec<(String, [u8; 4])>"), "Clone"),
            ""
        );
        for (of, on, wanted) in [
            ("AsRef<str>", "P", "`as_ref()`"),
            ("AsMut<str>", "P", "`as_mut()`"),
            ("Drop", "P", "refuses a struct with a `Drop`"),
            ("std::fmt::Debug", "PVec", "has `Debug` already"),
            ("std::fmt::Display", "PVec", ""),
            ("Default", "P", ""),
        ] {
            let text = said(&format!("impl {of} for {on} {{}}"), "Debug");
            assert!(
                text.contains(wanted) && text.is_empty() == wanted.is_empty(),
                "{of}: {text}"
            );
        }
    }

    #[test]
    fn a_glob_of_the_crate_goes() {
        let text = "use soa_derive::*;\n#[derive(StructOfArray)]\nstruct P {\n    x: f32,\n}\n";
        assert!(!new(text).text.contains("soa_derive"));
        let text = format!("{text}fn f<T: SoAVec<P>>() {{}}\n");
        assert!(new(&text).text.contains("use soa_derive::*;"));
    }
}
