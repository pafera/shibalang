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
use crate::{features, names, tree, Finding, Kind};

/// The most copies of one item, with those of what it is in.
const MOST: usize = 4;
/// Each but the last copies something inside what the one before copied.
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
        let place = |file: &Path| {
            let root = source.join(&package.dir);
            Place::of(file.strip_prefix(root).unwrap_or(file))
        };
        let mut types = Types::default();
        for (file, text) in &texts {
            if let Ok(parsed) = syn::parse_file(&text.text) {
                types.at = place(file);
                types.list(&parsed.items);
                types.visit_file(&parsed);
            }
        }
        let has_serde = package.deps.iter().any(|dep| dep.package == "serde");
        if has_serde {
            types.settle();
        } else {
            types.all.clear();
        }
        let (mut always, mut copied) = (0, 0);
        let mut left = BTreeSet::new();
        for (file, mut text) in texts {
            if !text.text.contains("cfg_attr") {
                continue;
            }
            let mut changed = false;
            let mut regions = Vec::new();
            for pass in 0..PASSES {
                let Ok(parsed) = syn::parse_file(&text.text) else {
                    break;
                };
                let mut found = Found {
                    text: &text.text,
                    at: place(&file),
                    types: (pass == 0).then_some(&types),
                    regions: &regions,
                    always: 0,
                    places: Vec::new(),
                    left: Vec::new(),
                };
                found.visit_file(&parsed);
                let line = |at: usize| text.lines[text.text[..at].matches('\n').count()];
                left.extend(found.left.iter().map(|&at| (file.clone(), line(at))));
                if found.places.is_empty() {
                    break;
                }
                always += found.always;
                copied += found.places.len() - found.always;
                (text, regions) = written(&text, &found.places, &regions);
                changed = true;
            }
            if changed {
                files.insert(file, Arc::new(text));
            }
        }
        for (file, line) in left {
            let file = file.strip_prefix(source).unwrap_or(&file);
            let why = "a `cfg_attr` of this item stays, which is `E0501`: with the conditions on \
                       the item and on what it is in, there would be more than four copies of it";
            findings.push(Finding::new(
                Kind::NotConverted,
                file,
                line,
                why.to_string(),
            ));
        }
        let manifest = package.dir.join("Cargo.toml");
        let mut find = |text| findings.push(Finding::new(Kind::Manifest, &manifest, 0, text));
        if always > 0 {
            find(format!(
                "the `serde` derives of {} are always there, not only with the feature that gives \
                 them: they need no crate here",
                counted(always, "type")
            ));
        }
        if copied > 0 {
            find(format!(
                "{} with a `cfg_attr`: there is a copy for each case of the condition, under a \
                 `#[cfg(..)]`; change them together",
                counted(copied, "item")
            ));
        }
    }
}

fn counted(count: usize, what: &str) -> String {
    format!("{count} {what}{}", if count == 1 { "" } else { "s" })
}

/// A module: the root of its crate, as far as the file tells it, and its path there.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    root: PathBuf,
    path: Vec<String>,
    /// Whether it is the body of a function.
    is_block: bool,
}

impl Place {
    /// The module in `file`, which is relative to its package.
    fn of(file: &Path) -> Place {
        let stem = file.with_extension("");
        let parts: Vec<String> = (stem.iter())
            .map(|part| part.to_string_lossy().into_owned())
            .collect();
        match parts.as_slice() {
            [src, rest @ ..] if src == "src" && rest.first().is_some_and(|it| it != "bin") => {
                let end = match rest {
                    [only] if only == "lib" || only == "main" => 0,
                    [before @ .., last] if last == "mod" => before.len(),
                    _ => rest.len(),
                };
                Place {
                    root: PathBuf::from("src"),
                    path: rest[..end].to_vec(),
                    is_block: false,
                }
            }
            _ => Place {
                root: file.to_path_buf(),
                ..Place::default()
            },
        }
    }

    /// The module that `path` of a `use` here leads to; `None` in another crate.
    fn to(&self, path: &[String]) -> Option<Place> {
        let mut place = self.clone();
        let mut rest = path;
        match path.first()?.as_str() {
            "crate" => place.path.clear(),
            "self" => {}
            "super" => {
                while let ["super", ..] = rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                    place.path.pop()?;
                    rest = &rest[1..];
                }
                place.path.extend_from_slice(rest);
                return Some(place);
            }
            _ => return None,
        }
        place.path.extend_from_slice(&rest[1..]);
        Some(place)
    }
}

/// An item, and what each copy of it changes in its text.
type Copies = (Range<usize>, Vec<Spans>);

/// A copy, and how many there are of what is in it.
type Region = (Range<usize>, usize);

/// `old` with each place replaced by its copies, and where the copies are.
fn written(old: &Expanded, places: &[Copies], regions: &[Region]) -> (Expanded, Vec<Region>) {
    let breaks = |text: &str| text.matches('\n').count();
    let mut text = String::new();
    let mut lines = vec![old.lines[0]];
    let (mut at, mut line) = (0, 0);
    let mut made: Vec<Region> = Vec::new();
    // Where each place ends, before and after.
    let mut ends = vec![(0, 0)];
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
            let start = text.len();
            text.push_str(&edits.apply(item).unwrap_or_else(|| item.to_string()));
            made.push((start..text.len(), copies.len() * around(regions, place)));
            lines.extend(&moved(item, &old.lines[line..=last], spans)[1..]);
        }
        at = place.end;
        ends.push((at, text.len()));
        line = last;
    }
    // A region is around a place, or beside it.
    let new = |at: usize| {
        let last = ends.iter().rev().find(|(old, _)| *old <= at);
        last.map_or(at, |(old, new)| at - old + new)
    };
    made.extend((regions.iter()).filter_map(|(at, count)| {
        let is_kept = !places
            .iter()
            .any(|(place, _)| place.start <= at.start && at.end <= place.end);
        is_kept.then(|| (new(at.start)..new(at.end), *count))
    }));
    text.push_str(&old.text[at..]);
    lines.extend(&old.lines[line + 1..]);
    let new = Expanded {
        text,
        lines,
        html: old.html,
    };
    (new, made)
}

/// How many copies there are of what is at `place`.
fn around(regions: &[Region], place: &Range<usize>) -> usize {
    let around = regions
        .iter()
        .filter(|(at, _)| at.start <= place.start && place.end <= at.end);
    around.map(|(_, count)| *count).max().unwrap_or(1)
}

/// `#[cfg_attr(when, metas..)]`.
struct Condition {
    /// Without the `not` around it.
    when: String,
    /// Whether the attributes are there where `when` holds.
    is: bool,
    metas: Vec<syn::Meta>,
    /// The attributes, those of a `cfg_attr` in it too, and what holds for each.
    parts: Vec<(Vec<Term>, Range<usize>)>,
    at: Range<usize>,
}

/// A condition without the `not` around it, and whether it holds.
type Term = (String, bool);

/// What a `cfg_attr` says, and the attributes in it.
fn split(meta: &syn::Meta) -> Option<(Term, Vec<syn::Meta>)> {
    let list = meta.require_list().ok()?;
    let list = list.parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated);
    let mut metas: Vec<syn::Meta> = list.ok()?.into_iter().collect();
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
    Some(((when.to_token_stream().to_string(), is), metas))
}

/// The attributes in `metas`, which `terms` are around.
fn parts(terms: &[Term], metas: &[syn::Meta], out: &mut Vec<(Vec<Term>, Range<usize>)>) {
    for meta in metas {
        let inner = meta.path().is_ident("cfg_attr").then(|| split(meta));
        if let Some((term, metas)) = inner.flatten() {
            parts(&[terms, &[term]].concat(), &metas, out);
        } else {
            out.push((terms.to_vec(), range(meta)));
        }
    }
}

/// One that shiba's own rules leave.
fn condition(attribute: &syn::Attribute) -> Option<Condition> {
    let is_outer = matches!(attribute.style, syn::AttrStyle::Outer);
    if !is_outer || !attribute.path().is_ident("cfg_attr") || is_idle_attribute(attribute) {
        return None;
    }
    let ((when, is), metas) = split(&attribute.meta)?;
    let mut all = Vec::new();
    parts(&[(when.clone(), is)], &metas, &mut all);
    Some(Condition {
        when,
        is,
        metas,
        parts: all,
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
    /// The names of those that it derives without a path.
    bare: BTreeSet<String>,
    /// The names of the types in it, which need them too.
    needs: BTreeSet<String>,
    /// Whether an option asks for its `Default`, which it may not have always.
    lacks_default: bool,
    /// Whether they may be there always.
    is_simple: bool,
}

/// What the `use` items of a module bring in.
#[derive(Default)]
struct Uses {
    /// The path of each name.
    names: BTreeMap<String, BTreeSet<Vec<String>>>,
    /// Whether there is all of a module of another crate.
    is_open: bool,
}

type Key = (Place, String);

/// The types of a package.
#[derive(Default)]
struct Types {
    /// The module at hand.
    at: Place,
    all: BTreeMap<Key, Vec<Type>>,
    uses: BTreeMap<Place, Uses>,
    /// Names of `std` or the prelude that something else has somewhere.
    taken: BTreeSet<String>,
    /// Whether a module is in a file that its name does not tell.
    has_paths: bool,
    /// Those with a `Default` by hand, without a condition.
    defaults: BTreeSet<Key>,
    /// Those with such an impl by hand.
    by_hand: BTreeSet<String>,
}

impl Types {
    /// Read the names that `items`, the list of the module at hand, brings in.
    fn list(&mut self, items: &[syn::Item]) {
        for item in items {
            match item {
                syn::Item::Use(item) => {
                    let mut leaves = Vec::new();
                    names::flatten(&item.tree, &mut Vec::new(), &mut leaves);
                    let uses = self.uses.entry(self.at.clone()).or_default();
                    for leaf in leaves {
                        let is_std = (leaf.path.first())
                            .is_some_and(|head| matches!(head.as_str(), "std" | "core" | "alloc"));
                        if leaf.glob {
                            let head = leaf.path.first().map_or("", String::as_str);
                            uses.is_open |=
                                !is_std && !matches!(head, "crate" | "self" | "super" | "serde");
                            continue;
                        }
                        let Some(last) = leaf.path.last().cloned() else {
                            continue;
                        };
                        let name = leaf.alias.unwrap_or_else(|| last.clone());
                        if !is_std || last != name {
                            self.taken.insert(name.clone());
                        }
                        uses.names.entry(name).or_default().insert(leaf.path);
                    }
                }
                syn::Item::Struct(item) => _ = self.taken.insert(item.ident.to_string()),
                syn::Item::Enum(item) => _ = self.taken.insert(item.ident.to_string()),
                syn::Item::Union(item) => _ = self.taken.insert(item.ident.to_string()),
                syn::Item::Type(item) => _ = self.taken.insert(item.ident.to_string()),
                syn::Item::Mod(item) => {
                    self.has_paths |= tree::path_attribute(&item.attrs).is_some()
                        || tree::conditional_path(&item.attrs);
                }
                _ => {}
            }
        }
    }

    /// The type of the project that `name` is in `place`. `None` if that is not sure.
    fn find(&self, place: &Place, name: &str) -> Option<Key> {
        let paths = |place: &Place| self.uses.get(place).and_then(|uses| uses.names.get(name));
        let own = (place.clone(), name.to_string());
        let Some(all) = paths(place) else {
            return Some(own);
        };
        let path = all.first().filter(|_| all.len() == 1 && !self.has_paths)?;
        let (last, before) = path.split_last()?;
        let to = place.to(before).filter(|_| last == name)?;
        // It may only pass there.
        (!self.all.contains_key(&own) && paths(&to).is_none()).then(|| (to, name.to_string()))
    }

    /// Whether `name` is that of `std` in `place`.
    fn is_std(&self, place: &Place, name: &str) -> bool {
        let uses = self.uses.get(place);
        let is_open = uses.is_some_and(|uses| uses.is_open);
        let is_used = uses.is_some_and(|uses| uses.names.contains_key(name));
        !self.taken.contains(name)
            && if name.ends_with("Map") {
                is_used
            } else {
                !is_open
            }
    }

    /// Whether what `one`, a type in `place`, has by itself may be there always.
    fn is_always(&self, (place, name): &Key, one: &Type) -> bool {
        let is_serde = |name: &String| {
            let uses = self.uses.get(place).and_then(|uses| uses.names.get(name));
            uses.is_some_and(|all| all.iter().all(|path| *path == ["serde", name.as_str()]))
        };
        one.is_simple
            && one.bare.iter().all(is_serde)
            && (one.needs.iter()).all(|name| !is_std(name) || self.is_std(place, name))
            && (!one.lacks_default || self.defaults.contains(&(place.clone(), name.clone())))
    }

    /// Leave the types whose parts have the traits always, too.
    fn settle(&mut self) {
        let gone: Vec<Key> = (self.all.iter())
            .filter(|(key, all)| {
                self.by_hand.contains(&key.1) || !all.iter().all(|one| self.is_always(key, one))
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in gone {
            self.all.remove(&key);
        }
        loop {
            let has = |place: &Place, name: &String, traits: &BTreeSet<String>| {
                let all = self.find(place, name).and_then(|key| self.all.get(&key));
                all.is_some_and(|all| all.iter().all(|one| one.traits.is_superset(traits)))
            };
            let gone: Vec<Key> = (self.all.iter())
                .filter(|((place, _), all)| {
                    !all.iter().all(|one| {
                        let mut own = one.needs.iter().filter(|name| !is_std(name));
                        own.all(|name| has(place, name, &one.traits))
                    })
                })
                .map(|(key, _)| key.clone())
                .collect();
            if gone.is_empty() {
                return;
            }
            for key in gone {
                self.all.remove(&key);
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
        let mut derives_default = false;
        for attribute in all.iter().filter(|one| one.path().is_ident("derive")) {
            let paths =
                attribute.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated);
            for path in paths.into_iter().flatten() {
                derives_default |= path.is_ident("Default");
                plain.extend(serdes(&path));
            }
        }
        let (whens, traits) = conditional(all);
        let mut one = Type {
            is_simple: is_simple && !self.at.is_block,
            needs: BTreeSet::new(),
            bare: bare(all),
            lacks_default: false,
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
                one.lacks_default = !derives_default
                    && (all.iter()).any(|option| option.path().is_ident("default"));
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
        let key = (self.at.clone(), name.to_string());
        self.all.entry(key).or_default().push(one);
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

/// The names of the traits of `serde` derived under a condition without a path.
fn bare(attributes: &[syn::Attribute]) -> BTreeSet<String> {
    let found = attributes.iter().filter_map(condition);
    let lists = found.flat_map(|one| one.metas).filter_map(|meta| {
        let list = meta.require_list().ok()?;
        let paths = list.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated);
        paths.ok().filter(|_| list.path.is_ident("derive"))
    });
    let own = lists.flatten().filter(|path| path.get_ident().is_some());
    own.filter_map(|path| serdes(&path)).collect()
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

/// Whether `ty` is of such types and the project's own; the names of all go to `needs`.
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
    needs.insert(name.clone());
    let types: Vec<&syn::Type> = match &last.arguments {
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
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if let Some((_, items)) = &item.content {
            self.at.path.push(item.ident.to_string());
            self.list(items);
            visit::visit_item_mod(self, item);
            self.at.path.pop();
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        let is_block = std::mem::replace(&mut self.at.is_block, true);
        visit::visit_block(self, block);
        self.at.is_block = is_block;
    }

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
            let is_conditional = |one: &syn::Attribute| {
                one.path().is_ident("cfg") || one.path().is_ident("cfg_attr")
            };
            if let (Some("Default"), Some(name)) = (last.as_deref(), ty.path.get_ident()) {
                if !item.attrs.iter().any(is_conditional) {
                    self.defaults.insert((self.at.clone(), name.to_string()));
                }
            }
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
    /// The module at hand.
    at: Place,
    /// The types whose derives need no condition.
    types: Option<&'a Types>,
    /// The copies made so far.
    regions: &'a [Region],
    always: usize,
    places: Vec<Copies>,
    /// Where items are that would have too many copies.
    left: Vec<usize>,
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
            let key = (self.at.clone(), name.to_string());
            self.types.is_some_and(|types| types.all.contains_key(&key))
        });
        let is_serde = |one: &Condition| one.metas.iter().all(|meta| derives(meta).is_some());
        let relative = |at: &Range<usize>| at.start - place.start..at.end - place.start;
        let given = |one: &Condition, holds: &dyn Fn(&Term) -> bool| {
            let metas: Vec<String> = (one.parts.iter())
                .filter(|(terms, _)| terms.iter().all(holds))
                .map(|(_, meta)| format!("#[{}]", &self.text[meta.clone()]))
                .collect();
            (relative(&one.at), metas.join("\n"))
        };
        if is_always && found.iter().any(is_serde) {
            found.retain(is_serde);
            let spans = found.iter().map(|one| given(one, &|_| true)).collect();
            self.always += 1;
            self.places.push((place, vec![spans]));
            return true;
        }
        let terms = (found.iter()).flat_map(|one| one.parts.iter().flat_map(|(terms, _)| terms));
        let whens: BTreeSet<String> = terms.map(|(when, _)| when.clone()).collect();
        if whens.is_empty() {
            return false;
        }
        let copies = 1usize.checked_shl(u32::try_from(whens.len()).unwrap_or(u32::MAX));
        let all = copies.and_then(|copies| copies.checked_mul(around(self.regions, &place)));
        if all.is_none_or(|all| all > MOST) {
            self.left.push(place.start);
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
                    let (at, new) = given(one, &|(when, is)| holds(when) == *is);
                    if new.is_empty() {
                        (whole_line(item, at), new)
                    } else {
                        (at, new)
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
    fn visit_block(&mut self, block: &'ast syn::Block) {
        let is_block = std::mem::replace(&mut self.at.is_block, true);
        visit::visit_block(self, block);
        self.at.is_block = is_block;
    }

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
            syn::Item::Mod(it) => {
                self.at.path.push(it.ident.to_string());
                visit::visit_item(self, item);
                self.at.path.pop();
                return;
            }
            syn::Item::Macro(_) => return visit::visit_item(self, item),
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
