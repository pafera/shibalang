//! R60: `#[derive(StructOfArray)]` of `soa_derive` as `#[derive(SoA)]`.

use std::collections::{BTreeMap, BTreeSet};

use quote::ToTokens;
use syn::ext::IdentExt;
use syn::spanned::Spanned;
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
    if !crates.soas.is_empty() {
        let mut impls = Impls {
            crates,
            found: Vec::new(),
        };
        impls.visit_file(file);
        out.differ.append(&mut impls.found);
    }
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

/// Whether dropping a `ty` does no more than free memory: a type of `std` that is known by its
/// name, if nothing else in the crate may have that name.
fn only_frees(ty: &Type, crates: &Crate) -> bool {
    const PRIMITIVE: [&str; 17] = [
        "bool", "char", "f32", "f64", "i128", "i16", "i32", "i64", "i8", "isize", "str", "u128",
        "u16", "u32", "u64", "u8", "usize",
    ];
    const PRELUDE: [&str; 4] = ["Box", "Option", "String", "Vec"];
    const IMPORTED: [&str; 10] = [
        "Arc", "BTreeMap", "BTreeSet", "Duration", "HashMap", "HashSet", "Instant", "PathBuf",
        "Rc", "VecDeque",
    ];
    match ty {
        Type::Reference(_) | Type::Ptr(_) | Type::FnPtr(_) => true,
        Type::Array(of) => only_frees(&of.elem, crates),
        Type::Slice(of) => only_frees(&of.elem, crates),
        Type::Paren(of) => only_frees(&of.elem, crates),
        Type::Tuple(of) => of.elems.iter().all(|ty| only_frees(ty, crates)),
        Type::Path(path) => {
            let parts: Vec<String> = (path.path.segments.iter())
                .map(|part| part.ident.to_string())
                .collect();
            let name = parts[parts.len() - 1].as_str();
            let given = path.path.segments.iter().all(|part| match &part.arguments {
                syn::PathArguments::AngleBracketed(given) => {
                    given.args.iter().all(|arg| match arg {
                        syn::GenericArgument::Type(ty) => only_frees(ty, crates),
                        _ => true,
                    })
                }
                _ => true,
            });
            let imports = crates.imported.get(name);
            let of_std = imports.is_none_or(|paths| paths.iter().all(|path| is_std(path)));
            let known = if parts.len() > 1 {
                is_std(&parts) && (PRELUDE.contains(&name) || IMPORTED.contains(&name))
            } else if PRIMITIVE.contains(&name) {
                true
            } else {
                !globs_outside(crates)
                    && (PRELUDE.contains(&name) || IMPORTED.contains(&name) && imports.is_some())
            };
            path.qself.is_none() && given && known && of_std && !crates.defined.contains(name)
        }
        _ => false,
    }
}

fn is_std(path: &[String]) -> bool {
    path.len() > 1 && ["std", "core", "alloc"].contains(&path[0].as_str())
}

/// Whether a `use ..::*` may bring in any name, also one of the prelude.
fn globs_outside(crates: &Crate) -> bool {
    crates.globs.iter().any(|path| is_outside(path, crates))
}

/// Whether `path` may lead to another crate that is not `std`.
fn is_outside(path: &[String], crates: &Crate) -> bool {
    path.first().is_some_and(|head| {
        !["alloc", "core", "crate", "self", "std", "super"].contains(&head.as_str())
            && !crates.defined.contains(head)
            && crates.package(head) != Some(CRATE)
    })
}

/// The name without `r#`.
fn plain(name: &syn::Ident) -> String {
    name.unraw().to_string()
}

/// What the whole project has of the derive.
#[derive(Debug, Default, Clone)]
pub struct Soas {
    /// For each struct with it, what else it derives.
    derives: BTreeMap<String, BTreeSet<String>>,
    /// The names that a `use .. as` or a `type` gives, and those they may stand for.
    names: BTreeMap<String, BTreeSet<String>>,
    /// The functions of each trait.
    traits: BTreeMap<String, BTreeSet<String>>,
}

/// One of the types that the derive makes, or the struct itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Made {
    Own,
    Vec,
    Ref,
    RefMut,
}

impl Made {
    const ALL: [Made; 4] = [Made::Own, Made::Vec, Made::Ref, Made::RefMut];

    fn end(self) -> &'static str {
        match self {
            Made::Own => "",
            Made::Vec => "Vec",
            Made::Ref => "Ref",
            Made::RefMut => "RefMut",
        }
    }

    /// The inherent methods that `soa_derive` 0.14 gives it and `#[derive(SoA)]` does not.
    fn theirs(self) -> &'static [&'static str] {
        match self {
            Made::Own => &["as_mut", "as_ref"],
            Made::Vec => &[
                "append",
                "as_mut_ptr",
                "as_mut_slice",
                "as_ptr",
                "as_slice",
                "capacity",
                "from_raw_parts",
                "get_unchecked",
                "get_unchecked_mut",
                "index",
                "index_mut",
                "replace",
                "reserve_exact",
                "resize",
                "retain",
                "retain_mut",
                "shrink_to_fit",
                "slice",
                "slice_mut",
                "split_off",
            ],
            Made::Ref => &["as_ptr"],
            Made::RefMut => &["as_mut_ptr", "as_ptr", "replace"],
        }
    }

    /// Those that only `#[derive(SoA)]` gives it.
    fn ours(self) -> &'static [&'static str] {
        match self {
            Made::Vec => &["sort_by_key"],
            _ => &[],
        }
    }
}

impl Soas {
    pub fn is_empty(&self) -> bool {
        self.derives.is_empty()
    }

    /// Note the other names and the traits of the file `text`.
    pub fn learn(&mut self, text: &str) {
        let Ok(file) = crate::tree::parse(text, syn::parse_file) else {
            return;
        };
        for leaf in names::uses(&file).iter().flat_map(|item| &item.leaves) {
            if let (Some(alias), Some(last)) = (&leaf.alias, leaf.path.last()) {
                let names = self.names.entry(alias.clone()).or_default();
                names.insert(last.clone());
            }
        }
        self.visit_file(&file);
    }

    /// `name` and all that it may stand for.
    fn meant(&self, name: &str) -> BTreeSet<String> {
        let mut all = BTreeSet::new();
        let mut pending = vec![name.to_string()];
        while let Some(name) = pending.pop() {
            if all.insert(name.clone()) {
                pending.extend(self.names.get(&name).into_iter().flatten().cloned());
            }
        }
        all
    }

    /// The structs and made types that `name` may be, wherever they are defined.
    fn of(&self, name: &str) -> BTreeSet<(Made, String)> {
        let mut found = BTreeSet::new();
        for name in self.meant(name) {
            for made in Made::ALL {
                let of = name.strip_suffix(made.end());
                if let Some(of) = of.filter(|of| self.derives.contains_key(*of)) {
                    found.insert((made, of.to_string()));
                }
            }
        }
        found
    }
}

impl<'ast> Visit<'ast> for Soas {
    fn visit_item_type(&mut self, item: &'ast syn::ItemType) {
        let names = self.names.entry(item.ident.to_string()).or_default();
        names::words(item.ty.to_token_stream(), names);
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        let methods = self.traits.entry(item.ident.to_string()).or_default();
        methods.extend(item.items.iter().filter_map(|item| match item {
            syn::TraitItem::Fn(method) => Some(plain(&method.sig.ident)),
            _ => None,
        }));
        syn::visit::visit_item_trait(self, item);
    }
}

/// The `impl`s that do not go with the derive. Names are not resolved: one that may be a made
/// type counts as one, since a line too many is better than none.
struct Impls<'a> {
    crates: &'a Crate,
    found: Vec<(usize, String)>,
}

impl<'ast> Visit<'ast> for Impls<'_> {
    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if let Some((of, _)) = &item.trait_ {
            let line = item.impl_token.span.start().line;
            let said = self.against(of, item);
            self.found.extend(said.into_iter().map(|what| (line, what)));
        }
        syn::visit::visit_item_impl(self, item);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let mut words = BTreeSet::new();
        names::words(call.tokens.clone(), &mut words);
        if !words.contains("impl") {
            return;
        }
        let traits = &self.crates.soas.traits;
        let of_traits = words.iter().filter_map(|word| traits.get(word)).flatten();
        let methods: BTreeSet<&str> = (words.iter().chain(of_traits))
            .map(|word| word.trim_start_matches("r#"))
            .collect();
        let named: Vec<String> = (Made::ALL.iter())
            .flat_map(|made| made.theirs().iter().chain(made.ours()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|name| methods.contains(**name))
            .map(|name| format!("`{name}()`"))
            .collect();
        if !named.is_empty() {
            let what = format!(
                "an `impl` in this macro may be for a type of `#[derive(SoA)]`: `soa_derive` and \
                 it do not have the same methods of their own, so a call of {} may be another one",
                named.join(", ")
            );
            self.found.push((call.path.span().start().line, what));
        }
    }
}

impl Impls<'_> {
    /// What does not go with the derive in `item`, an `impl` of the trait `of`.
    fn against(&self, of: &syn::Path, item: &syn::ItemImpl) -> Vec<String> {
        let soas = &self.crates.soas;
        let mut ty = &*item.self_ty;
        loop {
            ty = match ty {
                Type::Reference(inner) => &inner.elem,
                Type::Paren(inner) => &inner.elem,
                Type::Group(inner) => &inner.elem,
                _ => break,
            };
        }
        let (Type::Path(on), Some(trait_)) = (ty, of.segments.last()) else {
            return Vec::new();
        };
        let trait_ = trait_.ident.to_string();
        let on = (on.path.segments.last()).map_or(String::new(), |last| last.ident.to_string());
        let mut names = BTreeSet::from([on]);
        if names.iter().any(|on| soas.names.contains_key(on)) {
            // `type Id<T> = T` is what it is given.
            names::words(ty.to_token_stream(), &mut names);
        }
        let mut types: BTreeSet<_> = names.iter().flat_map(|name| soas.of(name)).collect();
        let mut params = item.generics.type_params();
        if params.any(|param| names.contains(&param.ident.to_string())) {
            // It is for every type.
            let all = soas.derives.keys();
            types = all
                .flat_map(|name| Made::ALL.map(|made| (made, name.clone())))
                .collect();
        }
        let mut methods: BTreeSet<String> = (item.items.iter())
            .filter_map(|item| match item {
                syn::ImplItem::Fn(method) => Some(plain(&method.sig.ident)),
                _ => None,
            })
            .collect();
        let meant = soas.meant(&trait_);
        let written: Vec<_> = (meant.iter())
            .filter_map(|name| soas.traits.get(name))
            .collect();
        let is = |name: &str| meant.contains(name);
        // One of another crate may have more methods than this writes.
        let unknown = (written.is_empty() || self.may_be_outside(of, &trait_))
            && !self.is_of_std(of, &trait_);
        methods.extend(written.into_iter().flatten().cloned());
        let mut said = Vec::new();
        for made in Made::ALL {
            let names: Vec<&String> = (types.iter())
                .filter(|(kind, _)| *kind == made)
                .map(|(_, name)| name)
                .collect();
            let Some(first) = names.first() else {
                continue;
            };
            let name = format!("{first}{}", made.end());
            if made == Made::Own && is("Drop") {
                said.push(format!(
                    "`#[derive(SoA)]` refuses a struct with a `Drop`: move it to the type of a \
                     field of `{name}`"
                ));
            }
            let derives = |of: &str| names.iter().any(|name| soas.derives[*name].contains(of));
            if made != Made::Own && DERIVED.contains(&trait_.as_str()) && derives(&trait_) {
                said.push(format!(
                    "`{name}` has `{trait_}` already, since its struct derives it: leave this one \
                     out, or write the struct's by hand"
                ));
                continue;
            }
            // `to_owned()` of a row needs `Clone` here.
            let owned = matches!(made, Made::Ref | Made::RefMut)
                && names
                    .iter()
                    .any(|name| !soas.derives[*name].contains("Clone"));
            let mut theirs = made.theirs().to_vec();
            theirs.extend(owned.then_some("to_owned"));
            let list = |all: &[&str]| {
                let has = |one: &&&str| unknown || is("Deref") || methods.contains(**one);
                let named = all.iter().filter(has).map(|one| format!("`{one}()`"));
                named.collect::<Vec<_>>().join(", ")
            };
            let may = if unknown {
                format!(". `{trait_}` may be of another crate: look whether it has one of them")
            } else {
                String::new()
            };
            let (theirs, ours) = (list(&theirs), list(made.ours()));
            if !theirs.is_empty() {
                said.push(format!(
                    "`soa_derive` gives `{name}` a method of its own for each of {theirs}, and \
                     `#[derive(SoA)]` does not: a call is now that of this `{trait_}`{may}"
                ));
            }
            if !ours.is_empty() {
                said.push(format!(
                    "`#[derive(SoA)]` gives `{name}` a method of its own for {ours}, and \
                     `soa_derive` does not: a call is no longer that of this `{trait_}`{may}"
                ));
            }
        }
        said
    }

    /// Whether the trait `path`, whose last part is `name`, may be one of another crate, also when
    /// the project has one of that name.
    fn may_be_outside(&self, path: &syn::Path, name: &str) -> bool {
        let parts: Vec<String> = path
            .segments
            .iter()
            .map(|part| plain(&part.ident))
            .collect();
        let first = if parts.len() > 1 { &parts[0] } else { name };
        let named = match self.crates.imported.get(first) {
            Some(paths) => paths.iter().any(|path| is_outside(path, self.crates)),
            None if parts.len() > 1 => is_outside(&parts, self.crates),
            None => false,
        };
        named || globs_outside(self.crates)
    }

    /// Whether the trait `path`, whose last part is `name`, is one of `std`.
    fn is_of_std(&self, path: &syn::Path, name: &str) -> bool {
        const PRELUDE: [&str; 24] = [
            "AsMut",
            "AsRef",
            "Clone",
            "Copy",
            "Default",
            "DoubleEndedIterator",
            "Drop",
            "Eq",
            "ExactSizeIterator",
            "Extend",
            "From",
            "FromIterator",
            "Into",
            "IntoIterator",
            "Iterator",
            "Ord",
            "PartialEq",
            "PartialOrd",
            "Send",
            "Sync",
            "ToOwned",
            "ToString",
            "TryFrom",
            "TryInto",
        ];
        let parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        if parts.len() > 1 {
            let head = self.crates.imported.get(&parts[0]);
            return is_std(&parts)
                || head.is_some_and(|paths| paths.iter().all(|path| is_std(path)));
        }
        match self.crates.imported.get(name) {
            Some(paths) => paths.iter().all(|path| is_std(path)),
            None => PRELUDE.contains(&name),
        }
    }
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
                .derives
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
        crates.soas.learn(text);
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
        for (text, wanted) in [
            // By another name, and by one that another type has.
            (
                "impl AsRef<str> for P { fn as_ref(&self) {} }",
                "`P` a method of its own for each of `as_ref()`",
            ),
            (
                "use rows::P as Row; impl AsMut<str> for Row { fn as_mut(&mut self) {} }",
                "`as_mut()`",
            ),
            (
                "type A = rows::P; type B = A; impl AsRef<str> for B { fn as_ref(&self) {} }",
                "`as_ref()`",
            ),
            (
                "mod inner { pub struct P; } impl AsRef<str> for rows::P { fn as_ref(&self) {} }",
                "`as_ref()`",
            ),
            (
                "impl std::ops::Deref for P { fn deref(&self) {} }",
                "`as_mut()`, `as_ref()`",
            ),
            // A trait of the project's, with what it gives by itself.
            (
                "trait T { fn capacity(&self) {} } impl T for PVec {}",
                "`PVec` a method of its own for each of `capacity()`",
            ),
            (
                "trait T { fn sort_by_key(&self); } impl T for PVec { fn sort_by_key(&self) {} }",
                "is no longer that of this `T`",
            ),
            (
                "trait T { fn replace(&self); } impl T for PRefMut<'_> { fn replace(&self) {} }",
                "`PRefMut`",
            ),
            (
                "trait T { fn to_owned(&self); } impl T for PRef<'_> { fn to_owned(&self) {} }",
                "`to_owned()`",
            ),
            (
                "trait T { fn as_ref(&self); } impl<X> T for X { fn as_ref(&self) {} }",
                "`P` a method",
            ),
            (
                "trait T { fn as_ref(self); } impl T for &P { fn as_ref(self) {} }",
                "`P` a method",
            ),
            (
                "impl std::ops::Index<usize> for PVec { fn index(&self, at: usize) {} }",
                "`index()`",
            ),
            ("use far::T; impl T for PVec {}", "may be of another crate"),
            (
                "mod o { pub trait T {} } use far::T; impl T for P {}",
                "may be of another crate",
            ),
            (
                "mod o { pub trait T {} } impl far::T for P {}",
                "may be of another crate",
            ),
            (
                "mod o { pub trait T {} } use far::*; impl T for P {}",
                "may be of another crate",
            ),
            (
                "mod o { pub trait T {} } use o::T; impl T for P {} impl o::T for PVec {}",
                "",
            ),
            // One name for `Drop` here and for a trait there.
            (
                "mod d { use std::ops::Drop as Tr; } mod v { pub trait V { fn as_ref(&self) {} } } \
                 use v::V as Tr; impl Tr for P {}",
                "`as_ref()`",
            ),
            // An alias of what it is given.
            (
                "type Id<X> = X; impl AsRef<str> for Id<rows::P> { fn as_ref(&self) {} }",
                "`as_ref()`",
            ),
            (
                "type L<'a, X> = &'a X; trait T { fn as_ref(self); } impl T for L<'_, P> {}",
                "`as_ref()`",
            ),
            (
                "type Id<X> = X; trait T { fn as_ref(&self) {} } impl<X> T for Id<X> {}",
                "`as_ref()`",
            ),
            (
                "use std::ops::Deref as Dr; impl Dr for P { fn deref(&self) {} }",
                "`as_mut()`, `as_ref()`",
            ),
            (
                "impl std::ops::Deref for PVec { fn deref(&self) {} }",
                "a method of its own for `sort_by_key()`",
            ),
            (
                "trait T { fn r#as_ref(&self) {} } impl T for P {}",
                "`as_ref()`",
            ),
            (
                "macro_rules! m { ($t:ty) => { impl T for $t { fn as_ref(&self) {} } } }",
                "an `impl` in this macro",
            ),
            (
                "impl Drop for P { fn drop(&mut self) {} }",
                "refuses a struct with a `Drop`",
            ),
            (
                "impl std::fmt::Debug for PVec { fn fmt(&self) {} }",
                "has `Debug` already",
            ),
            // Nothing of the two.
            ("impl std::fmt::Display for PVec { fn fmt(&self) {} }", ""),
            ("impl Default for P { fn default() -> P {} }", ""),
            (
                "trait T { fn name(&self); fn len(&self); } impl T for PVec {} impl T for P {}",
                "",
            ),
            (
                "struct Other; impl AsRef<str> for Other { fn as_ref(&self) {} }",
                "",
            ),
            (
                "macro_rules! m { ($t:ty) => { impl T for $t { fn name(&self) {} } } }",
                "",
            ),
        ] {
            let said = said(text, "Debug");
            assert!(
                said.contains(wanted) && said.is_empty() == wanted.is_empty(),
                "{text}: {said}"
            );
        }
        // A name of `std` that is another type's.
        for (uses, ty, frees) in [
            ("use std::time::Instant;", "Instant", true),
            ("use loud::Dd as Instant;", "Instant", false),
            ("use loud::Instant;", "Instant", false),
            ("", "Instant", false),
            ("", "std::time::Instant", true),
            ("", "loud::Instant", false),
            ("", "String", true),
            ("use loud::Dd as String;", "String", false),
            ("use loud::*;", "String", false),
            ("use loud::*; use std::time::Instant;", "Instant", false),
            ("use loud::*;", "std::time::Instant", true),
            ("use loud::*;", "u8", true),
            (
                "use super::*; use soa_derive::*;",
                "Vec<Option<String>>",
                true,
            ),
            ("struct Vec;", "Vec", false),
        ] {
            let said = said(&format!("{uses} {}", derive("Clone", ty)), "Clone");
            assert_eq!(said.is_empty(), frees, "{uses} {ty}: {said}");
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
