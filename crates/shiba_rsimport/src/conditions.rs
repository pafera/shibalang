//! R54: `#[cfg_attr(..)]` on an item, which shiba does not have. The `serde` derives of a
//! simple type are written without the condition, since `std::json` is always there. Any
//! other item is written once for each case, under a `#[cfg(..)]`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use quote::ToTokens as _;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::Token;

use crate::cargo::CargoPackage;
use crate::edits::Edits;
use crate::expand::{files_of, moved, Expanded, Spans};
use crate::rules::{is_idle_attribute, is_known, range, whole_line};
use crate::{features, Finding, Kind};

/// More conditions on one item would write it more than four times.
const MOST: usize = 2;
/// A `cfg_attr` may hold another.
const PASSES: usize = 8;

pub fn run(
    source: &Path,
    packages: &[CargoPackage],
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
    findings: &mut Vec<Finding>,
) {
    for package in packages {
        let texts: Vec<(PathBuf, Expanded)> = files_of(source, &package.dir)
            .into_iter()
            .filter_map(|file| {
                let file = source.join(file);
                let text = features::read(source, &file, files)?;
                Some((file, text))
            })
            .collect();
        if !texts.iter().any(|(_, text)| text.text.contains("cfg_attr")) {
            continue;
        }
        let mut types = Types::default();
        for parsed in texts
            .iter()
            .filter_map(|(_, text)| syn::parse_file(&text.text).ok())
        {
            types.visit_file(&parsed);
        }
        let has_serde = package.deps.iter().any(|dep| dep.package == "serde");
        if has_serde {
            types.settle();
        } else {
            types.all.clear();
        }
        let (mut always, mut copied) = (0, 0);
        for (file, mut text) in texts {
            if !text.text.contains("cfg_attr") {
                continue;
            }
            let mut changed = false;
            for pass in 0..PASSES {
                let Ok(parsed) = syn::parse_file(&text.text) else {
                    break;
                };
                let mut found = Found {
                    text: &text.text,
                    types: (pass == 0).then_some(&types),
                    always: 0,
                    places: Vec::new(),
                };
                found.visit_file(&parsed);
                if found.places.is_empty() {
                    break;
                }
                always += found.always;
                copied += found.places.len() - found.always;
                text = written(&text, &found.places);
                changed = true;
            }
            if changed {
                files.insert(file, Arc::new(text));
            }
        }
        let manifest = package.dir.join("Cargo.toml");
        let mut find = |text| findings.push(Finding::new(Kind::Manifest, &manifest, 0, text));
        if always > 0 {
            find(format!(
                "the `serde` derives of {always} types are always there, not only with the \
                 feature that gives them: they need no crate here"
            ));
        }
        if copied > 0 {
            find(format!(
                "{copied} items with a `cfg_attr` are written once for each case of its \
                 condition, under a `#[cfg(..)]`: change them together"
            ));
        }
    }
}

/// An item, and what each copy of it changes in its text.
type Place = (Range<usize>, Vec<Spans>);

/// `old` with each place replaced by its copies.
fn written(old: &Expanded, places: &[Place]) -> Expanded {
    let breaks = |text: &str| text.matches('\n').count();
    let mut text = String::new();
    let mut lines = vec![old.lines[0]];
    let (mut at, mut line) = (0, 0);
    for (place, copies) in places {
        let before = &old.text[at..place.start];
        text.push_str(before);
        lines.extend(&old.lines[line + 1..=line + breaks(before)]);
        line += breaks(before);
        let item = &old.text[place.clone()];
        let last = line + breaks(item);
        for (nth, spans) in copies.iter().enumerate() {
            if nth > 0 {
                text.push('\n');
                lines.push(old.lines[line]);
            }
            let mut edits = Edits::default();
            for (span, new) in spans {
                edits.replace(span.clone(), new.clone());
            }
            text.push_str(&edits.apply(item).unwrap_or_else(|| item.to_string()));
            lines.extend(&moved(item, &old.lines[line..=last], spans)[1..]);
        }
        at = place.end;
        line = last;
    }
    text.push_str(&old.text[at..]);
    lines.extend(&old.lines[line + 1..]);
    Expanded {
        text,
        lines,
        html: old.html,
    }
}

/// `#[cfg_attr(when, metas..)]`.
struct Condition {
    /// Without the `not` around it.
    when: String,
    /// Whether the attributes are there where `when` holds.
    is: bool,
    metas: Vec<syn::Meta>,
    at: Range<usize>,
}

fn metas(attribute: &syn::Attribute) -> Option<Vec<syn::Meta>> {
    let list = attribute.parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated);
    Some(list.ok()?.into_iter().collect())
}

/// One that shiba's own rules leave.
fn condition(attribute: &syn::Attribute) -> Option<Condition> {
    let is_outer = matches!(attribute.style, syn::AttrStyle::Outer);
    if !is_outer || !attribute.path().is_ident("cfg_attr") || is_idle_attribute(attribute) {
        return None;
    }
    let mut metas = metas(attribute)?;
    let mut when = metas.drain(..1).next()?;
    // Which file a module is was settled before.
    if !is_known(&when) || metas.is_empty() || metas.iter().any(|m| m.path().is_ident("path")) {
        return None;
    }
    let mut is = true;
    while let syn::Meta::List(list) = &when {
        if !list.path.is_ident("not") {
            break;
        }
        when = list.parse_args().ok()?;
        is = !is;
    }
    Some(Condition {
        when: when.to_token_stream().to_string(),
        is,
        metas,
        at: range(attribute),
    })
}

/// The attributes that belong to an item: its own, and those of its fields and variants.
#[derive(Default)]
struct Attributes(Vec<syn::Attribute>);

impl Visit<'_> for Attributes {
    fn visit_attribute(&mut self, attribute: &syn::Attribute) {
        self.0.push(attribute.clone());
    }

    fn visit_expr(&mut self, _: &syn::Expr) {}
}

/// The traits of `serde` that `meta` derives; `None` if it is anything else than such a derive
/// or `serde(..)`.
fn derives(meta: &syn::Meta) -> Option<BTreeSet<String>> {
    if meta.path().is_ident("serde") {
        return Some(BTreeSet::new());
    }
    let syn::Meta::List(list) = meta else {
        return None;
    };
    if !list.path.is_ident("derive") {
        return None;
    }
    let paths = list.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated);
    paths.ok()?.iter().map(serdes).collect()
}

fn serdes(path: &syn::Path) -> Option<String> {
    let parts: Vec<String> = (path.segments.iter())
        .map(|part| part.ident.to_string())
        .collect();
    let (last, before) = parts.split_last()?;
    let is_serde = matches!(before, [] | [_]) && before.iter().all(|head| head == "serde");
    (is_serde && matches!(last.as_str(), "Serialize" | "Deserialize")).then(|| last.clone())
}

/// One definition of a type.
struct Type {
    /// The traits of `serde` it derives, with or without a condition.
    traits: BTreeSet<String>,
    /// The types of the project in it that need them too.
    needs: BTreeSet<String>,
    /// Whether they may be there always.
    is_simple: bool,
}

/// The types of a package by name.
#[derive(Default)]
struct Types {
    all: BTreeMap<String, Vec<Type>>,
    /// Those with such an impl by hand.
    by_hand: BTreeSet<String>,
}

impl Types {
    /// Leave the types whose parts have the traits always, too.
    fn settle(&mut self) {
        for name in &self.by_hand {
            self.all.remove(name);
        }
        loop {
            let has = |name: &String, traits: &BTreeSet<String>| {
                self.all.get(name).is_some_and(|all| {
                    (all.iter()).all(|one| one.is_simple && one.traits.is_superset(traits))
                })
            };
            let gone: Vec<String> = (self.all.iter())
                .filter(|(_, all)| {
                    !all.iter().all(|one| {
                        one.is_simple && one.needs.iter().all(|need| has(need, &one.traits))
                    })
                })
                .map(|(name, _)| name.clone())
                .collect();
            if gone.is_empty() {
                return;
            }
            for name in gone {
                self.all.remove(&name);
            }
        }
    }

    fn add(
        &mut self,
        name: &syn::Ident,
        is_simple: bool,
        own: &[syn::Attribute],
        all: &[syn::Attribute],
        parts: &[&syn::Fields],
    ) {
        let mut plain = BTreeSet::new();
        for attribute in all.iter().filter(|one| one.path().is_ident("derive")) {
            let paths =
                attribute.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated);
            plain.extend(paths.into_iter().flatten().filter_map(|path| serdes(&path)));
        }
        let (whens, traits) = conditional(all);
        let mut one = Type {
            is_simple,
            needs: BTreeSet::new(),
            traits,
        };
        if whens.is_empty() {
            one.is_simple &= !plain.is_empty();
            one.traits = plain;
        } else {
            // The options may differ by the condition, or be for a derive without one.
            one.is_simple &= whens.len() == 1 && plain.is_empty() && !one.traits.is_empty();
            one.is_simple &= parts.iter().all(|fields| one_shape(fields));
            let newtype = matches!(parts, [syn::Fields::Unnamed(_)]);
            one.is_simple &= options(own).is_some_and(|all| {
                (all.iter()).all(|one| {
                    is_plain_option(one) || newtype && one.path().is_ident("transparent")
                })
            });
            for field in parts.iter().flat_map(|fields| fields.iter()) {
                one.is_simple &= simple(&field.ty, &mut one.needs) && {
                    let is_own = matches!(&field.ty, syn::Type::Path(ty)
                        if ty.path.get_ident().is_some_and(|name| !is_std(&name.to_string())));
                    options(&field.attrs).is_some_and(|all| {
                        // The type needs a `Default` then.
                        let needs = |name: &str| all.iter().any(|one| one.path().is_ident(name));
                        all.iter().all(is_plain_option)
                            && !(is_own && (needs("default") || needs("skip")))
                    })
                };
            }
        }
        self.all.entry(name.to_string()).or_default().push(one);
    }
}

fn is_simple(generics: &syn::Generics, own: &[syn::Attribute]) -> bool {
    generics.params.is_empty() && !own.iter().any(|one| one.path().is_ident("cfg"))
}

/// The conditions on `serde` in `attributes`, and the traits derived under them.
fn conditional(attributes: &[syn::Attribute]) -> (BTreeSet<(String, bool)>, BTreeSet<String>) {
    let (mut whens, mut traits) = (BTreeSet::new(), BTreeSet::new());
    for found in attributes.iter().filter_map(condition) {
        let of: Option<Vec<_>> = found.metas.iter().map(derives).collect();
        if let Some(of) = of {
            whens.insert((found.when, found.is));
            traits.extend(of.into_iter().flatten());
        }
    }
    (whens, traits)
}

/// Whether `std::json` derives for such fields without any condition of its own.
fn one_shape(fields: &syn::Fields) -> bool {
    !matches!(fields, syn::Fields::Unnamed(fields) if fields.unnamed.len() != 1)
}

/// The options of `serde` in `attributes`, under a condition or not.
fn options(attributes: &[syn::Attribute]) -> Option<Vec<syn::Meta>> {
    let mut all = Vec::new();
    let mut add = |meta: &syn::Meta| {
        let syn::Meta::List(list) = meta else {
            return None;
        };
        let list = list.parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated);
        all.extend(list.ok()?);
        Some(())
    };
    for attribute in attributes {
        if attribute.path().is_ident("serde") {
            add(&attribute.meta)?;
        }
        for meta in condition(attribute).iter().flat_map(|one| &one.metas) {
            if meta.path().is_ident("serde") {
                add(meta)?;
            }
        }
    }
    Some(all)
}

/// Whether `std::json` has the option and it names nothing that may be off.
fn is_plain_option(option: &syn::Meta) -> bool {
    const NAMES: [&str; 5] = ["rename", "alias", "tag", "content", "rename_all"];
    const FLAGS: [&str; 6] = [
        "default",
        "skip",
        "flatten",
        "untagged",
        "deny_unknown_fields",
        "other",
    ];
    const EMPTY: [&str; 5] = [
        "Option::is_none",
        "Vec::is_empty",
        "String::is_empty",
        "HashMap::is_empty",
        "BTreeMap::is_empty",
    ];
    let is = |names: &[&str]| names.iter().any(|name| option.path().is_ident(name));
    match option {
        syn::Meta::Path(_) => is(&FLAGS),
        syn::Meta::NameValue(pair) => {
            let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(value),
                ..
            }) = &pair.value
            else {
                return false;
            };
            is(&NAMES) || is(&["skip_serializing_if"]) && EMPTY.contains(&value.value().as_str())
        }
        syn::Meta::List(_) => false,
    }
}

/// Types of `std` that `std::json` reads and writes, and that have a `Default`.
fn is_std(name: &str) -> bool {
    const ALL: [&str; 20] = [
        "bool", "char", "i8", "i16", "i32", "i64", "isize", "u8", "u16", "u32", "u64", "usize",
        "f32", "f64", "String", "Option", "Vec", "Box", "HashMap", "BTreeMap",
    ];
    ALL.contains(&name)
}

/// Whether `ty` is of such types and the project's own, which go to `needs`.
fn simple(ty: &syn::Type, needs: &mut BTreeSet<String>) -> bool {
    let syn::Type::Path(syn::TypePath {
        qself: None, path, ..
    }) = ty
    else {
        return false;
    };
    let Some(last) = path.segments.last().filter(|_| path.segments.len() == 1) else {
        return false;
    };
    let name = last.ident.to_string();
    let types: Vec<&syn::Type> = match &last.arguments {
        syn::PathArguments::None if !is_std(&name) => {
            needs.insert(name);
            return true;
        }
        syn::PathArguments::None => return true,
        syn::PathArguments::AngleBracketed(list) => (list.args.iter())
            .filter_map(|arg| match arg {
                syn::GenericArgument::Type(ty) => Some(ty),
                _ => None,
            })
            .collect(),
        syn::PathArguments::Parenthesized(_) => return false,
    };
    if name.ends_with("Map") {
        let is_text = matches!(types.first(), Some(syn::Type::Path(key))
            if key.path.is_ident("String"));
        if !is_text {
            return false;
        }
    }
    is_std(&name) && types.into_iter().all(|ty| simple(ty, needs))
}

impl<'ast> Visit<'ast> for Types {
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        let mut all = Attributes::default();
        all.visit_item_struct(item);
        self.add(
            &item.ident,
            is_simple(&item.generics, &item.attrs),
            &item.attrs,
            &all.0,
            &[&item.fields],
        );
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        let mut all = Attributes::default();
        all.visit_item_enum(item);
        // An option of a variant is judged as one of the enum.
        let mut own = item.attrs.clone();
        own.extend(item.variants.iter().flat_map(|one| one.attrs.clone()));
        let parts: Vec<&syn::Fields> = item.variants.iter().map(|one| &one.fields).collect();
        self.add(
            &item.ident,
            is_simple(&item.generics, &item.attrs),
            &own,
            &all.0,
            &parts,
        );
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if let (Some((path, _)), syn::Type::Path(ty)) = (&item.trait_, &*item.self_ty) {
            let last = path.segments.last().map(|part| part.ident.to_string());
            if matches!(last.as_deref(), Some("Serialize" | "Deserialize")) {
                self.by_hand
                    .extend(ty.path.segments.last().map(|part| part.ident.to_string()));
            }
        }
        visit::visit_item_impl(self, item);
    }
}

struct Found<'a> {
    text: &'a str,
    /// The types whose derives need no condition.
    types: Option<&'a Types>,
    always: usize,
    places: Vec<Place>,
}

impl Found<'_> {
    /// Whether the item at `place` with its attributes `own`, and `all` with those of its
    /// parts, is replaced.
    fn item(
        &mut self,
        place: Range<usize>,
        name: Option<&syn::Ident>,
        own: &[syn::Attribute],
        all: &[syn::Attribute],
    ) -> bool {
        let is_test = own.iter().any(|one| {
            let last = one.path().segments.last();
            last.is_some_and(|last| last.ident == "test")
        });
        let mut found: Vec<Condition> = (all.iter().filter_map(condition))
            // A later rule has this.
            .filter(|one| {
                !(is_test && one.metas.len() == 1 && one.metas[0].path().is_ident("ignore"))
            })
            .collect();
        let is_always = name.is_some_and(|name| {
            let types = self
                .types
                .and_then(|types| types.all.get(&name.to_string()));
            types.is_some()
        });
        let is_serde = |one: &Condition| one.metas.iter().all(|meta| derives(meta).is_some());
        let relative = |at: &Range<usize>| at.start - place.start..at.end - place.start;
        let given = |one: &Condition| {
            let metas: Vec<String> = (one.metas.iter())
                .map(|meta| format!("#[{}]", &self.text[range(meta)]))
                .collect();
            (relative(&one.at), metas.join("\n"))
        };
        if is_always && found.iter().any(is_serde) {
            found.retain(is_serde);
            let spans = found.iter().map(given).collect();
            self.always += 1;
            self.places.push((place, vec![spans]));
            return true;
        }
        let whens: BTreeSet<String> = found.iter().map(|one| one.when.clone()).collect();
        if whens.is_empty() || whens.len() > MOST {
            return false;
        }
        let whens: Vec<String> = whens.into_iter().collect();
        let item = &self.text[place.clone()];
        // Below the doc comment.
        let is_doc = |one: &&syn::Attribute| one.path().is_ident("doc");
        let head = match own.iter().find(|one| !is_doc(one)) {
            Some(first) => relative(&range(first)).start,
            None => own.last().map_or(0, |last| {
                let end = relative(&range(last)).end;
                end + item[end..].len() - item[end..].trim_start().len()
            }),
        };
        let mut copies = Vec::new();
        for case in 0..1 << whens.len() {
            let holds = |when: &String| {
                let at = whens.iter().position(|one| one == when);
                at.is_some_and(|at| case >> at & 1 == 0)
            };
            let terms: Vec<String> = (whens.iter())
                .map(|when| {
                    if holds(when) {
                        when.clone()
                    } else {
                        format!("not({when})")
                    }
                })
                .collect();
            let terms = match terms.as_slice() {
                [one] => one.clone(),
                all => format!("all({})", all.join(", ")),
            };
            let mut spans: Spans = (found.iter())
                .map(|one| {
                    if holds(&one.when) == one.is {
                        given(one)
                    } else {
                        (whole_line(item, relative(&one.at)), String::new())
                    }
                })
                .collect();
            let cfg = format!("#[cfg({terms})]\n");
            match spans.iter_mut().find(|(at, _)| at.contains(&head)) {
                Some((_, new)) => new.insert_str(0, &cfg),
                None => spans.push((head..head, cfg)),
            }
            copies.push(spans);
        }
        self.places.push((place, copies));
        true
    }
}

impl<'ast> Visit<'ast> for Found<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let mut all = Attributes::default();
        let (name, own) = match item {
            syn::Item::Struct(it) => {
                all.visit_item_struct(it);
                (Some(&it.ident), &it.attrs[..])
            }
            syn::Item::Enum(it) => {
                all.visit_item_enum(it);
                (Some(&it.ident), &it.attrs[..])
            }
            syn::Item::Union(it) => {
                all.visit_item_union(it);
                (None, &it.attrs[..])
            }
            // A module's file is found by the walk.
            syn::Item::Mod(_) | syn::Item::Macro(_) => return visit::visit_item(self, item),
            _ => (None, crate::rules::attributes(item)),
        };
        if all.0.is_empty() {
            all.0 = own.to_vec();
        }
        if !self.item(range(item), name, own, &all.0) {
            visit::visit_item(self, item);
        }
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        let own = match item {
            syn::ImplItem::Const(it) => &it.attrs[..],
            syn::ImplItem::Fn(it) => &it.attrs,
            syn::ImplItem::Type(it) => &it.attrs,
            _ => &[],
        };
        if !self.item(range(item), None, own, own) {
            visit::visit_impl_item(self, item);
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        let own = match item {
            syn::TraitItem::Const(it) => &it.attrs[..],
            syn::TraitItem::Fn(it) => &it.attrs,
            syn::TraitItem::Type(it) => &it.attrs,
            _ => &[],
        };
        if !self.item(range(item), None, own, own) {
            visit::visit_trait_item(self, item);
        }
    }
}
