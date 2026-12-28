//! R36: hand-written `serde` code on `rs_serde`, which has the traits of
//! `serde` over the values of `std::json`. An impl gets the method that
//! `std::json` calls, and a function that a field names gets a module.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{FnArg, GenericParam, Token, TypeParamBound, WherePredicate};

use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{arguments, conditions, count, range, whole_line, Rewritten, PLAIN};

pub const CRATE: &str = "serde";
/// The options that `deps.rs` writes as `with` and `skip_if`.
pub const WITH: &str = "json_with";
pub const SKIP: &str = "json_skip_if";
const RULE: &str = "R36 serde impls";
const VALUE: &str = "std::json::Value";
const ERROR: &str = "std::json::JsonError";

/// The traits that have the input's lifetime in `serde`.
const BORROWING: &[&str] = &[
    "Deserialize",
    "Deserializer",
    "Visitor",
    "SeqAccess",
    "MapAccess",
    "EnumAccess",
    "VariantAccess",
    "DeserializeSeed",
    "IntoDeserializer",
];

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if !crates.beside.contains(CRATE) {
        return;
    }
    let Some(head) = (crates.crates.iter())
        .find(|(head, package)| *package == CRATE && crates.package(head).is_some())
        .map(|(head, _)| head.clone())
    else {
        return;
    };
    let mut uses: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    for leaf in (names::uses(file).into_iter())
        .flat_map(|item| item.leaves)
        .filter(|leaf| !leaf.glob && leaf.local() != "_")
    {
        let mut path = leaf.path.clone();
        // `serde::Deserializer` is `serde::de::Deserializer`.
        let theirs = crates.package(&path[0]) == Some(CRATE);
        if theirs && path.len() == 3 && (path[1] == "de" || path[1] == "ser") && path[2] != "Error"
        {
            path.remove(1);
        }
        let path = Some(path);
        uses.entry(leaf.local().to_string())
            .and_modify(|known| {
                if *known != path {
                    *known = None;
                }
            })
            .or_insert(path);
    }
    let known = Known { crates, uses };
    let mut serde = Serde {
        text,
        head,
        known: &known,
        edits,
        out,
        bounds: Vec::new(),
        readers: Vec::new(),
        fixed: None,
        replaced: Vec::new(),
        body: false,
        module: 0,
        joined: BTreeMap::new(),
        done: 0,
    };
    serde.items(&file.items);
    serde.visit_file(file);
    let (replaced, mut done) = (serde.replaced, serde.done);
    done += lifetimes(text, file, &known, &replaced, edits);
    count(&mut out.counts, RULE, done);
}

/// The names of the functions that fields give to `serialize_with` and
/// `deserialize_with`.
pub fn wires(file: &syn::File) -> BTreeSet<String> {
    struct Wires(BTreeSet<String>);
    impl<'ast> Visit<'ast> for Wires {
        fn visit_field(&mut self, field: &'ast syn::Field) {
            for option in field.attrs.iter().flat_map(options) {
                if let Some((_, path)) = named(&option).filter(|(kind, _)| kind != "with") {
                    self.0
                        .extend(path.rsplit("::").next().map(|name| name.trim().to_string()));
                }
            }
        }
    }
    let mut found = Wires(BTreeSet::new());
    found.visit_file(file);
    found.0
}

/// The options of a `#[serde(..)]`.
fn options(attribute: &syn::Attribute) -> Vec<syn::Meta> {
    if !attribute.path().is_ident(CRATE) {
        return Vec::new();
    }
    (attribute.parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated))
        .map(|list| list.into_iter().collect())
        .unwrap_or_default()
}

/// The kind and the path of a `with` option.
fn named(option: &syn::Meta) -> Option<(String, String)> {
    let kind = option.path().get_ident()?.to_string();
    let syn::Meta::NameValue(pair) = option else {
        return None;
    };
    let syn::Expr::Lit(syn::ExprLit {
        lit: syn::Lit::Str(path),
        ..
    }) = &pair.value
    else {
        return None;
    };
    matches!(
        kind.as_str(),
        "with" | "serialize_with" | "deserialize_with"
    )
    .then(|| (kind, path.value()))
}

/// What the names of the file stand for.
struct Known<'a> {
    crates: &'a Crate,
    /// `None` for a name that is two things.
    uses: BTreeMap<String, Option<Vec<String>>>,
}

impl Known<'_> {
    /// The path of `serde` that `path` is, without `de::` and `ser::`.
    fn serde(&self, path: &syn::Path) -> Option<String> {
        let parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        self.whole(parts)
    }

    fn whole(&self, mut parts: Vec<String>) -> Option<String> {
        let first = parts.first()?;
        let from = match self.uses.get(first) {
            Some(path) => path.clone()?,
            // By a glob: every other file that names it means the same.
            None if parts.len() == 1 && !self.crates.defined.contains(first) => {
                let mut paths = (self.crates.imported.get(first)?.iter()).filter(|path| {
                    !(path.first())
                        .is_some_and(|head| matches!(head.as_str(), "crate" | "super" | "self"))
                });
                let path = paths.next()?.clone();
                if paths.next().is_some() {
                    return None;
                }
                path
            }
            None => vec![first.clone()],
        };
        parts.splice(..1, from);
        if self.crates.package(&parts[0])? != CRATE {
            return None;
        }
        let rest = parts[1..].join("::");
        let rest = (rest.strip_prefix("de::").or(rest.strip_prefix("ser::"))).unwrap_or(&rest);
        Some(rest.to_string())
    }

    /// The path, in this module, of what a field's `path` names, if that is
    /// the project's own function or module.
    fn own(&self, path: &str) -> Option<Vec<String>> {
        let mut parts: Vec<String> = path
            .split("::")
            .map(|part| part.trim().to_string())
            .collect();
        let word = |part: &String| {
            !part.is_empty() && part.chars().all(|ch| ch == '_' || ch.is_alphanumeric())
        };
        if !parts.iter().all(word) {
            return None;
        }
        // A type's function.
        let owner = parts.len().checked_sub(2).map(|at| &parts[at]);
        if owner.is_some_and(|name| name.starts_with(char::is_uppercase)) {
            return None;
        }
        if let Some(from) = self.uses.get(&parts[0]) {
            let from = from.clone()?;
            // A name of its own is brought in by its path, a module as it is.
            let foreign = self.foreign(&from[0]);
            if foreign {
                return None;
            }
            if parts.len() == 1 {
                parts = from;
            }
        }
        (!self.foreign(&parts[0])).then_some(parts)
    }

    fn foreign(&self, head: &str) -> bool {
        matches!(head, "std" | "core" | "alloc") || self.crates.package(head).is_some()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    De,
    Ser,
}

impl Side {
    fn module(self) -> &'static str {
        match self {
            Side::De => "de",
            Side::Ser => "ser",
        }
    }

    /// The side of a trait that has an `Error`.
    fn of(name: &str) -> Option<Side> {
        match name {
            "Deserializer" | "SeqAccess" | "MapAccess" | "EnumAccess" | "VariantAccess" => {
                Some(Side::De)
            }
            "Serializer"
            | "SerializeSeq"
            | "SerializeTuple"
            | "SerializeTupleStruct"
            | "SerializeTupleVariant"
            | "SerializeMap"
            | "SerializeStruct"
            | "SerializeStructVariant" => Some(Side::Ser),
            _ => None,
        }
    }
}

struct Serde<'a> {
    text: &'a str,
    /// The crate's name here.
    head: String,
    known: &'a Known<'a>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
    /// The type parameters in scope, by the trait of `serde` they have.
    bounds: Vec<(String, String)>,
    /// The parameters that are a deserializer.
    readers: Vec<String>,
    /// The type parameter that is now one type.
    fixed: Option<(String, Side)>,
    /// Places written anew.
    replaced: Vec<Range<usize>>,
    /// Whether this is in a function.
    body: bool,
    /// Where the module around this starts.
    module: usize,
    /// The modules made for a field with two functions, by where they are, with
    /// each condition that one is there for.
    joined: BTreeMap<(String, usize), Vec<String>>,
    done: usize,
}

/// Whether a block leaves its function by `?` or `return`.
struct Leaves(bool);

impl<'ast> Visit<'ast> for Leaves {
    fn visit_expr_try(&mut self, _: &'ast syn::ExprTry) {
        self.0 = true;
    }

    fn visit_expr_return(&mut self, _: &'ast syn::ExprReturn) {
        self.0 = true;
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in arguments(call) {
            Leaves::visit_expr(self, &argument);
        }
    }

    fn visit_expr_closure(&mut self, _: &'ast syn::ExprClosure) {}

    fn visit_item(&mut self, _: &'ast syn::Item) {}
}

/// A function that reads or writes one value with a (de)serializer.
struct Wire<'a> {
    side: Side,
    /// The type parameter of that.
    param: &'a syn::Ident,
    /// What it reads, or is given to write.
    ty: &'a syn::Type,
}

fn bounds_of<'a>(generics: &'a syn::Generics) -> impl Iterator<Item = (String, &'a syn::Path)> {
    let one = |bound: &'a TypeParamBound| match bound {
        TypeParamBound::Trait(bound) => Some(&bound.path),
        _ => None,
    };
    let own = (generics.type_params())
        .flat_map(move |param| {
            let name = param.ident.to_string();
            param.bounds.iter().map(move |bound| (name.clone(), bound))
        })
        .collect::<Vec<_>>();
    let after = (generics.where_clause.iter())
        .flat_map(|clause| &clause.predicates)
        .filter_map(|predicate| match predicate {
            WherePredicate::Type(of) => {
                let syn::Type::Path(path) = &of.bounded_ty else {
                    return None;
                };
                Some((path.path.get_ident()?.to_string(), of))
            }
            _ => None,
        })
        .flat_map(|(name, of)| of.bounds.iter().map(move |bound| (name.clone(), bound)));
    (own.into_iter().chain(after)).filter_map(move |(name, bound)| Some((name, one(bound)?)))
}

fn is_type(name: &str) -> bool {
    name.starts_with(char::is_uppercase) || PLAIN.contains(&name)
}

fn words_of(of: &impl ToTokens) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    names::words(of.to_token_stream(), &mut found);
    found
}

impl Serde<'_> {
    fn trait_of(&self, name: &str) -> Option<&str> {
        let (_, of) = (self.bounds.iter()).rfind(|(known, _)| known == name)?;
        Some(of)
    }

    fn enter(&mut self, generics: &syn::Generics) {
        for param in generics.type_params() {
            self.bounds.push((param.ident.to_string(), String::new()));
        }
        for (name, path) in bounds_of(generics) {
            if let Some(of) = self.known.serde(path) {
                self.bounds.push((name, of));
            }
        }
    }

    fn enter_function(&mut self, signature: &syn::Signature) {
        self.enter(&signature.generics);
        for input in &signature.inputs {
            let FnArg::Typed(input) = input else {
                continue;
            };
            let reads = match &*input.ty {
                syn::Type::Path(path) => (path.path.get_ident())
                    .and_then(|name| self.trait_of(&name.to_string()))
                    .is_some_and(|of| of == "Deserializer" || of == "Serializer"),
                syn::Type::ImplTrait(of) => of.bounds.iter().any(|bound| match bound {
                    TypeParamBound::Trait(bound) => {
                        (self.known.serde(&bound.path)).is_some_and(|of| of == "Deserializer")
                    }
                    _ => false,
                }),
                _ => false,
            };
            if let (syn::Pat::Ident(name), true) = (&*input.pat, reads) {
                self.readers.push(name.ident.to_string());
            }
        }
    }

    /// What `signature` is, if a field can name it.
    fn wire<'b>(&self, signature: &'b syn::Signature) -> Option<Wire<'b>> {
        let mut inputs = Vec::new();
        for input in &signature.inputs {
            match input {
                FnArg::Typed(input) => inputs.push(&*input.ty),
                FnArg::Receiver(_) => return None,
            }
        }
        let param = |ty: &syn::Type, of: &str| {
            let syn::Type::Path(path) = ty else {
                return None;
            };
            let name = path.path.get_ident()?;
            let param = (signature.generics.type_params()).find(|param| param.ident == *name)?;
            (bounds_of(&signature.generics))
                .any(|(known, path)| {
                    param.ident == known && self.known.serde(path).is_some_and(|name| name == of)
                })
                .then_some(&param.ident)
        };
        match inputs[..] {
            [from] => {
                let syn::ReturnType::Type(_, result) = &signature.output else {
                    return None;
                };
                let syn::Type::Path(result) = &**result else {
                    return None;
                };
                let syn::PathArguments::AngleBracketed(args) =
                    &result.path.segments.last()?.arguments
                else {
                    return None;
                };
                let Some(syn::GenericArgument::Type(ty)) = args.args.first() else {
                    return None;
                };
                Some(Wire {
                    side: Side::De,
                    param: param(from, "Deserializer")?,
                    ty,
                })
            }
            [ty, to] => Some(Wire {
                side: Side::Ser,
                param: param(to, "Serializer")?,
                ty,
            }),
            _ => None,
        }
    }

    /// `to_json` or `from_json` that calls `item`, which is `up` from there.
    fn function(&self, item: &syn::ItemFn, wire: &Wire<'_>, nested: bool) -> String {
        let (head, text) = (&self.head, self.text);
        let words = |of: &str| {
            let mut found = BTreeSet::new();
            names::words(of.parse().unwrap_or_default(), &mut found);
            found
        };
        let moved = |ty: &str| if nested { below(ty) } else { ty.to_string() };
        let own = wire.param.to_string();
        let mut others = Vec::new();
        let mut kept = words(&text[range(wire.ty)]);
        for param in item.sig.generics.params.iter().rev() {
            let (name, stays) = match param {
                GenericParam::Type(param) => (param.ident.to_string(), param.ident != own),
                GenericParam::Const(param) => (param.ident.to_string(), true),
                GenericParam::Lifetime(param) => {
                    let name = param.lifetime.ident.to_string();
                    let used = kept.contains(&name);
                    (name, used)
                }
            };
            if stays {
                let source = &text[range(param)];
                kept.extend(words(source));
                kept.insert(name);
                others.insert(0, moved(source));
            }
        }
        let bounds: Vec<String> = (item.sig.generics.where_clause.iter())
            .flat_map(|clause| &clause.predicates)
            .filter(|of| match of {
                WherePredicate::Type(of) => !words_of(&of.bounded_ty).contains(&own),
                WherePredicate::Lifetime(of) => kept.contains(&of.lifetime.ident.to_string()),
                _ => false,
            })
            .map(|of| moved(&text[range(of)]))
            .collect();
        let generics = if others.is_empty() {
            String::new()
        } else {
            format!("<{}>", others.join(", "))
        };
        let bounds = if bounds.is_empty() {
            String::new()
        } else {
            format!(" where {}", bounds.join(", "))
        };
        let name = format!("{}{}", if nested { "super::" } else { "" }, item.sig.ident);
        let ty = moved(&text[range(wire.ty)]);
        match wire.side {
            Side::De => format!(
                "pub fn from_json{generics}(value: &{VALUE}) -> Result<{ty}, {ERROR}>{bounds} {{\n    \
                 {name}({head}::json::reader(value))\n}}"
            ),
            Side::Ser => format!(
                "pub fn to_json{generics}(value: {ty}) -> {VALUE}{bounds} {{\n    \
                 {head}::json::written({name}(value, {head}::json::Serializer))\n}}"
            ),
        }
    }

    /// Give the functions that fields name what `std::json` calls.
    fn items(&mut self, items: &[syn::Item]) {
        let has = |name: &str| {
            (items.iter()).any(|item| matches!(item, syn::Item::Fn(item) if item.sig.ident == name))
        };
        for item in items {
            let item = match item {
                syn::Item::Mod(module) => {
                    if let Some((_, items)) = &module.content {
                        self.items(items);
                    }
                    continue;
                }
                syn::Item::Fn(item) => item,
                _ => continue,
            };
            let Some(wire) = self.wire(&item.sig) else {
                continue;
            };
            let end = range(item).end;
            let attributes = conditions(&item.attrs, self.text);
            let name = item.sig.ident.to_string();
            let (usual, made) = match wire.side {
                Side::De => ("deserialize", "from_json"),
                Side::Ser => ("serialize", "to_json"),
            };
            if name == usual && !has(made) {
                let new = self.function(item, &wire, false);
                self.edits.after(end, format!("\n\n{attributes}{new}"));
                self.done += 1;
            }
            if self.known.crates.wires.contains(&name) {
                let new = self.function(item, &wire, true);
                // What a field does not name stays its type's own.
                let other = match wire.side {
                    Side::De => format!(
                        "pub fn to_json<T: ?Sized + std::json::Serialize>(value: &T) -> {VALUE} \
                         {{\n    value.to_json()\n}}"
                    ),
                    Side::Ser => format!(
                        "pub fn from_json<T: std::json::Deserialize>(value: &{VALUE}) -> \
                         Result<T, {ERROR}> {{\n    T::from_json(value)\n}}"
                    ),
                };
                let vis = &self.text[range(&item.vis)];
                self.edits.after(
                    end,
                    format!(
                        "\n\n{attributes}{vis} mod {name}__json {{\n    use super::*;\n    \
                         {new}\n    {other}\n}}"
                    ),
                );
                self.done += 1;
            }
        }
    }

    // ---- fields ----

    /// `cfg` is that of the variant.
    fn fields(
        &mut self,
        item: Range<usize>,
        attrs: &[syn::Attribute],
        cfg: &str,
        fields: &syn::Fields,
    ) {
        let cfg = conditions(attrs, self.text) + cfg;
        let derives = |name: &str| {
            (attrs.iter())
                .filter(|attribute| attribute.path().is_ident("derive"))
                .any(|attribute| words_of(&attribute.meta).contains(name))
        };
        let reads = derives("Deserialize");
        let whole = attrs.iter().flat_map(options);
        let filled = whole
            .into_iter()
            .any(|option| option.path().is_ident("default"));
        for field in fields {
            self.field(&item, &cfg, field, reads && !filled);
        }
    }

    fn field(&mut self, item: &Range<usize>, cfg: &str, field: &syn::Field, reads: bool) {
        let all: Vec<syn::Meta> = field.attrs.iter().flat_map(options).collect();
        let is = |name: &str| all.iter().any(|option| option.path().is_ident(name));
        let mut given: BTreeMap<String, String> = all.iter().filter_map(named).collect();
        let borrow = is("borrow");
        if given.is_empty() && !borrow {
            return;
        }
        let with = if is("skip") {
            // Nothing calls it.
            given.clear();
            None
        } else {
            let cfg = cfg.to_string() + &conditions(&field.attrs, self.text);
            self.module(item, cfg, &given)
        };
        let whole = with.is_some() || given.is_empty();
        // A derive gives a missing `Option` as `None` by the type's name; serde
        // wants the member where a function reads it.
        let by = given.contains_key("with") || given.contains_key("deserialize_with");
        let mut skip = "";
        if with.is_some() && by && reads && !is("default") {
            if let syn::Type::Path(path) = &field.ty {
                if path.path.segments.len() == 1 && path.path.segments[0].ident == "Option" {
                    self.edits.before(range(path).start, "std::option::");
                    skip = "std::option::Option::is_none";
                }
            }
        }
        let is_none = |option: &syn::Meta| {
            let written = &self.text[range(option)];
            !skip.is_empty()
                && option.path().is_ident("skip_serializing_if")
                && written.contains("Option::is_none")
        };
        let mut with = with;
        for attribute in &field.attrs {
            let list = options(attribute);
            let gone = |option: &syn::Meta| {
                option.path().is_ident("borrow") || whole && named(option).is_some()
            };
            if !list.iter().any(|option| gone(option) || is_none(option)) {
                continue;
            }
            let mut new: Vec<String> = Vec::new();
            if list.iter().any(|option| named(option).is_some()) {
                new.extend(with.take().map(|path| format!("{WITH} = \"{path}\"")));
            }
            let kept = list.iter().filter(|option| !gone(option));
            new.extend(kept.map(|option| {
                if is_none(option) {
                    format!("{SKIP} = \"{skip}\"")
                } else {
                    self.text[range(option)].to_string()
                }
            }));
            if new.is_empty() {
                let place = whole_line(self.text, range(attribute));
                self.edits.replace(place, "");
            } else {
                let new = format!("#[serde({})]", new.join(", "));
                self.edits.replace(range(attribute), new);
            }
            self.done += 1;
        }
    }

    /// The module that `#[json(with = ..)]` can name for what a field gives.
    fn module(
        &mut self,
        item: &Range<usize>,
        cfg: String,
        given: &BTreeMap<String, String>,
    ) -> Option<String> {
        if let Some(path) = given.get("with") {
            self.known.own(path)?;
            return Some(path.clone());
        }
        let made = |path: Option<&String>| -> Option<Option<Vec<String>>> {
            let Some(path) = path else {
                return Some(None);
            };
            let mut parts = self.known.own(path)?;
            parts.last_mut()?.push_str("__json");
            Some(Some(parts))
        };
        let writes = made(given.get("serialize_with"))?;
        let reads = made(given.get("deserialize_with"))?;
        let (writes, reads) = match (writes, reads) {
            (Some(writes), Some(reads)) if writes != reads => (writes, reads),
            (Some(one), _) | (_, Some(one)) => return Some(one.join("::")),
            (None, None) => return None,
        };
        // Both sides need one module, beside the type.
        if self.body {
            return None;
        }
        let last = |parts: &[String]| parts.last().cloned().unwrap_or_default();
        let mut name = format!(
            "{}__{}",
            last(&writes).trim_end_matches("__json"),
            last(&reads)
        );
        let all = (self.joined)
            .entry((name.clone(), self.module))
            .or_default();
        let known = all.iter().position(|one| *one == cfg);
        let nth = known.unwrap_or(all.len());
        if nth > 0 {
            name.push_str(&format!("_{}", nth + 1));
        }
        if known.is_none() {
            all.push(cfg.clone());
            let path = |parts: &[String]| {
                let up = match parts[0].as_str() {
                    "crate" => "",
                    "self" => return format!("super::{}", parts[1..].join("::")),
                    "super" => "super::",
                    head if parts.len() == 1 || self.known.crates.defined.contains(head) => {
                        "super::"
                    }
                    _ => "",
                };
                format!("{up}{}", parts.join("::"))
            };
            let new = format!(
                "\n\n{cfg}mod {name} {{\n    pub use {}::to_json;\n    pub use {}::from_json;\n}}",
                path(&writes),
                path(&reads)
            );
            self.edits.after(item.end, new);
        }
        Some(name)
    }

    // ---- impls ----

    /// `fn deserialize(d: D)` as `from_json`, on a deserializer of that value.
    fn reading(&mut self, method: &syn::ImplItemFn) -> bool {
        let signature = &method.sig;
        let [FnArg::Typed(input)] = signature.inputs.iter().collect::<Vec<_>>()[..] else {
            return false;
        };
        let syn::Pat::Ident(name) = &*input.pat else {
            return self.wild(method, &input.pat);
        };
        self.head_of(method, &format!("fn from_json({}: &{VALUE})", name.ident));
        let made = format!(
            "\n        let {} = {}::json::reader({});",
            &self.text[range(name)],
            self.head,
            name.ident
        );
        self.edits
            .after(method.block.brace_token.span.open().byte_range().end, made);
        true
    }

    fn wild(&mut self, method: &syn::ImplItemFn, pattern: &syn::Pat) -> bool {
        if !matches!(pattern, syn::Pat::Wild(_)) {
            return false;
        }
        self.head_of(method, &format!("fn from_json(_: &{VALUE})"));
        true
    }

    /// Replace a method's signature up to its result; the `where` goes.
    fn head_of(&mut self, method: &syn::ImplItemFn, new: &str) {
        let signature = &method.sig;
        let start = range(&signature.fn_token).start;
        let end = signature.paren_token.span.close().byte_range().end;
        self.put(start..end, new);
        if let Some(clause) = &signature.generics.where_clause {
            self.put(range(clause), "");
        }
    }

    fn put(&mut self, place: Range<usize>, new: &str) {
        self.edits.replace(place.clone(), new);
        self.replaced.push(place);
    }

    /// `fn serialize(&self, s: S)` as `to_json`.
    fn writing(&mut self, method: &syn::ImplItemFn) -> bool {
        let signature = &method.sig;
        let [FnArg::Receiver(_), FnArg::Typed(input)] =
            signature.inputs.iter().collect::<Vec<_>>()[..]
        else {
            return false;
        };
        let head = self.head.clone();
        let pattern = &self.text[range(&*input.pat)];
        let open = method.block.brace_token.span.open().byte_range();
        let close = method.block.brace_token.span.close().byte_range();
        let start = range(&signature.fn_token).start;
        self.put(start..open.start, &format!("fn to_json(&self) -> {VALUE} "));
        let mut leaves = Leaves(false);
        leaves.visit_block(&method.block);
        if leaves.0 {
            self.edits.after(
                open.end,
                format!(
                    "\n        let write = |{pattern}: {head}::json::Serializer| \
                     -> Result<{VALUE}, {ERROR}> {{"
                ),
            );
            self.edits.before(
                close.start,
                format!(
                    "}};\n        {head}::json::written(write({head}::json::Serializer))\n    "
                ),
            );
        } else {
            let made = format!("\n        let {pattern} = {head}::json::Serializer;");
            if let [syn::Stmt::Expr(only, None)] = method.block.stmts.as_slice() {
                let place = range(only);
                self.edits.after(open.end, made);
                self.edits
                    .before(place.start, format!("{head}::json::written("));
                self.edits.after(place.end, ")");
            } else {
                self.edits.after(
                    open.end,
                    format!("{made}\n        {head}::json::written({{"),
                );
                self.edits.before(close.start, "})\n    ");
            }
        }
        let words = words_of(&method.block);
        if words.contains("custom") || words.contains("Err") {
            self.out.differ.push((
                signature.fn_token.span.start().line,
                "an error of this `Serialize` impl stops the program, since `to_json` gives none"
                    .to_string(),
            ));
        }
        true
    }

    fn implement(&mut self, item: &syn::ItemImpl, side: Side) -> bool {
        let name = match side {
            Side::De => "deserialize",
            Side::Ser => "serialize",
        };
        let [syn::ImplItem::Fn(method)] = item.items.as_slice() else {
            return false;
        };
        if method.sig.ident != name {
            return false;
        }
        let made = match side {
            Side::De => self.reading(method),
            Side::Ser => self.writing(method),
        };
        if !made {
            return false;
        }
        let param = method.sig.generics.type_params().next();
        self.fixed = param.map(|param| (param.ident.to_string(), side));
        for attribute in &method.attrs {
            self.visit_attribute(attribute);
        }
        if side == Side::De {
            self.visit_return_type(&method.sig.output);
        }
        let depth = (self.bounds.len(), self.readers.len());
        self.enter_function(&method.sig);
        let body = std::mem::replace(&mut self.body, true);
        self.visit_block(&method.block);
        self.body = body;
        self.bounds.truncate(depth.0);
        self.readers.truncate(depth.1);
        self.fixed = None;
        self.done += 1;
        true
    }

    // ---- paths ----

    /// `format_args!(..)`, which shiba lacks, as `format!(..)`.
    fn formats(&mut self, arguments: &Punctuated<syn::Expr, Token![,]>) {
        for argument in arguments {
            let mut argument = argument;
            while let syn::Expr::Reference(of) = argument {
                argument = &of.expr;
            }
            if let syn::Expr::Macro(call) = argument {
                if call.mac.path.is_ident("format_args") {
                    self.edits.replace(range(&call.mac.path), "format");
                    self.done += 1;
                }
            }
        }
    }

    fn path(&mut self, path: &syn::Path, qself: Option<&syn::QSelf>, expression: bool) {
        let parts: Vec<&syn::PathSegment> = path.segments.iter().collect();
        let (first, last) = (parts[0], parts[parts.len() - 1]);
        let head = first.ident.to_string();
        let between = |at: usize| range(parts[at]).end..range(&parts[at + 1].ident).start;
        if expression && self.trait_call(path, qself, &parts) {
            return;
        }
        if qself.is_some() {
            return;
        }
        let fixed = (self.fixed.as_ref()).and_then(|(name, side)| (*name == head).then_some(*side));
        let error = parts.len() > 1 && parts[1].ident == "Error";
        let side = fixed.or_else(|| Side::of(self.trait_of(&head)?));
        let Some(side) = side else {
            return;
        };
        let place =
            range(&first.ident).start..range(&parts[usize::from(parts.len() > 1)].ident).end;
        if expression && error && parts.len() == 3 {
            // shiba has no `D::Error::custom`.
            self.edits.before(place.start, "<");
            let new = format!(" as {}::{}::Error>::", self.head, side.module());
            self.edits.replace(between(1), new);
            self.done += 1;
        }
        if fixed.is_none() {
            return;
        }
        let ty = match side {
            Side::De => "Deserializer",
            Side::Ser => "Serializer",
        };
        let ty = format!("{}::json::{ty}", self.head);
        let new = match (parts.len(), last.ident.to_string().as_str()) {
            (1, _) => ty,
            _ if error => ERROR.to_string(),
            (2, "Ok") if side == Side::Ser => VALUE.to_string(),
            // An associated type or function.
            _ => {
                let of = match side {
                    Side::De => "Deserializer",
                    Side::Ser => "Serializer",
                };
                let new = format!("<{ty} as {}::{of}>::", self.head);
                self.edits
                    .replace(range(&first.ident).start..between(0).end, new);
                return;
            }
        };
        self.edits.replace(place, new);
    }

    /// `T::deserialize` and `T::serialize`, which only a trait of `rs_serde` has.
    fn trait_call(
        &mut self,
        path: &syn::Path,
        qself: Option<&syn::QSelf>,
        parts: &[&syn::PathSegment],
    ) -> bool {
        let last = &parts[parts.len() - 1].ident;
        let (theirs, new) = if last == "deserialize" {
            ("Deserialize", "de::DeserializeFrom")
        } else if last == "serialize" {
            ("Serialize", "ser::SerializeInto")
        } else {
            return false;
        };
        let new = format!("{}::{new}", self.head);
        let before = parts.len() - 1;
        if before == 0 {
            return false;
        }
        let owner: Vec<String> = (parts[..before].iter())
            .map(|part| part.ident.to_string())
            .collect();
        let place = range(parts[0]).start..range(parts[before - 1]).end;
        if self.known.whole(owner).is_some_and(|of| of == theirs) {
            if qself.is_none_or(|of| of.position == before) {
                self.put(place, &new);
                self.done += 1;
            }
            return false;
        }
        if qself.is_some() || path.leading_colon.is_some() {
            return false;
        }
        let name = parts[before - 1].ident.to_string();
        let own = match self.trait_of(&name).filter(|_| before == 1) {
            Some(of) => !matches!(of, "Deserialize" | "Serialize" | "DeserializeOwned"),
            None => !is_type(&name) || self.known.crates.serdes,
        };
        if own {
            return false;
        }
        self.qualify(parts, before, &new);
        true
    }

    /// `T::f` as `<T as new>::f`.
    fn qualify(&mut self, parts: &[&syn::PathSegment], before: usize, new: &str) {
        let owner = parts[before - 1];
        self.edits.before(range(parts[0]).start, "<");
        let holes = match owner.ident.to_string().as_str() {
            "Option" | "Vec" | "Box" | "Rc" | "Arc" | "HashSet" | "BTreeSet" | "VecDeque" => "<_>",
            "HashMap" | "BTreeMap" | "Result" => "<_, _>",
            _ => "",
        };
        if owner.arguments.is_none() {
            self.edits.after(range(&owner.ident).end, holes);
        }
        for part in &parts[..before] {
            if let syn::PathArguments::AngleBracketed(args) = &part.arguments {
                if let Some(colons) = &args.colon2_token {
                    self.edits.replace(range(colons), "");
                }
            }
        }
        let gap = range(owner).end..range(&parts[before].ident).start;
        self.edits.replace(gap, format!(" as {new}>::"));
        self.done += 1;
    }
}

/// `ty` as a module below this one names it.
fn below(ty: &str) -> String {
    let tokens: TokenStream = ty.parse().unwrap_or_default();
    let mut edits = Edits::default();
    for path in names::paths(tokens, &[]) {
        let (first, place) = &path.parts[0];
        match first.as_str() {
            "super" if !path.global => edits.before(place.start, "super::"),
            "self" if !path.global => edits.replace(place.clone(), "super"),
            _ => {}
        }
    }
    edits.apply(ty).unwrap_or_else(|| ty.to_string())
}

impl<'ast> Visit<'ast> for Serde<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        // An item in a function has none of its types.
        let fixed = self.fixed.take();
        let depth = (self.bounds.len(), self.readers.len());
        visit::visit_item(self, item);
        self.bounds.truncate(depth.0);
        self.readers.truncate(depth.1);
        self.fixed = fixed;
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let around = std::mem::replace(&mut self.module, range(item).start);
        visit::visit_item_mod(self, item);
        self.module = around;
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.fields(range(item), &item.attrs, "", &item.fields);
        visit::visit_item_struct(self, item);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        for variant in &item.variants {
            let cfg = conditions(&variant.attrs, self.text);
            self.fields(range(item), &item.attrs, &cfg, &variant.fields);
        }
        visit::visit_item_enum(self, item);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.enter_function(&item.sig);
        let body = std::mem::replace(&mut self.body, true);
        visit::visit_item_fn(self, item);
        self.body = body;
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.enter(&item.generics);
        visit::visit_item_trait(self, item);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        self.enter(&item.generics);
        let of = (item.trait_.as_ref()).and_then(|(path, _)| self.known.serde(path));
        let side = match of.as_deref() {
            Some("Deserialize") => Some(Side::De),
            Some("Serialize") => Some(Side::Ser),
            _ => None,
        };
        if let Some(side) = side {
            if !self.implement(item, side) {
                self.out.findings.push((
                    item.impl_token.span.start().line,
                    "this impl of `serde` has a form the importer does not know: write \
                     `to_json` or `from_json` by hand"
                        .to_string(),
                ));
            }
            return;
        }
        if of.as_deref() == Some("Visitor") {
            let has = |name: &str| {
                (item.items.iter())
                    .any(|item| matches!(item, syn::ImplItem::Fn(item) if item.sig.ident == name))
            };
            if !has("visit_str") && (has("visit_string") || has("visit_borrowed_str")) {
                self.out.differ.push((
                    item.impl_token.span.start().line,
                    "this visitor gets a string by `visit_str`, which it does not have".to_string(),
                ));
            }
        }
        if let Some(of) = of.filter(|of| Side::of(of).is_some()) {
            self.bounds.push(("Self".to_string(), of));
        }
        visit::visit_item_impl(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        let depth = (self.bounds.len(), self.readers.len());
        self.enter_function(&item.sig);
        let body = std::mem::replace(&mut self.body, true);
        visit::visit_impl_item_fn(self, item);
        self.body = body;
        self.bounds.truncate(depth.0);
        self.readers.truncate(depth.1);
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        let depth = (self.bounds.len(), self.readers.len());
        self.enter_function(&item.sig);
        visit::visit_trait_item_fn(self, item);
        self.bounds.truncate(depth.0);
        self.readers.truncate(depth.1);
    }

    fn visit_impl_item_macro(&mut self, item: &'ast syn::ImplItemMacro) {
        // `rs_serde` forwards what is not written.
        if (self.known.serde(&item.mac.path)).is_some_and(|of| of == "forward_to_deserialize_any") {
            self.put(range(item), "");
            self.done += 1;
        }
    }

    fn visit_type_path(&mut self, of: &'ast syn::TypePath) {
        self.path(&of.path, of.qself.as_ref(), false);
        visit::visit_type_path(self, of);
    }

    fn visit_expr_path(&mut self, of: &'ast syn::ExprPath) {
        self.path(&of.path, of.qself.as_ref(), true);
        visit::visit_expr_path(self, of);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == "collect_str" {
            self.formats(&call.args);
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(of) = &*call.func {
            if of
                .path
                .segments
                .last()
                .is_some_and(|name| name.ident == "custom")
            {
                self.formats(&call.args);
            }
        }
        // `T::deserialize(d)`, whatever else has that name.
        if let syn::Expr::Path(of) = &*call.func {
            let parts: Vec<&syn::PathSegment> = of.path.segments.iter().collect();
            let before = parts.len() - 1;
            let given = call.args.last().is_some_and(|given| {
                matches!(given, syn::Expr::Path(given) if given.path.get_ident()
                    .is_some_and(|name| self.readers.iter().any(|known| name == known)))
            });
            if self.known.crates.serdes && of.qself.is_none() && before > 0 && given {
                let new = match parts[before].ident.to_string().as_str() {
                    "deserialize" => "de::DeserializeFrom",
                    "serialize" => "ser::SerializeInto",
                    _ => "",
                };
                let owner = parts[before - 1].ident.to_string();
                let theirs = self.known.serde(&of.path).is_some();
                if !new.is_empty() && is_type(&owner) && !theirs {
                    let new = format!("{}::{new}", self.head);
                    self.qualify(&parts, before, &new);
                    for argument in &call.args {
                        self.visit_expr(argument);
                    }
                    return;
                }
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &arguments(call) {
            self.visit_expr(argument);
        }
    }
}

// ---- lifetimes ----

/// Take the input's lifetime out of the traits of `serde`, and out of the
/// parameters where nothing else has it.
fn lifetimes(
    text: &str,
    file: &syn::File,
    known: &Known<'_>,
    replaced: &[Range<usize>],
    edits: &mut Edits,
) -> usize {
    let mut all = Vec::new();
    ticks(text.parse().unwrap_or_default(), &mut all);
    let mut found = Lifetimes {
        known,
        all,
        gone: Vec::new(),
        cuts: Vec::new(),
    };
    found.visit_file(file);
    let mut cuts = found.cuts;
    cuts.retain(|cut| {
        !replaced
            .iter()
            .any(|new| new.start <= cut.start && cut.end <= new.end)
    });
    for cut in &cuts {
        edits.replace(cut.clone(), "");
    }
    cuts.len()
}

/// Every `'name` in `tokens`.
fn ticks(tokens: TokenStream, found: &mut Vec<(String, Range<usize>)>) {
    let mut before: Option<usize> = None;
    for token in tokens {
        match token {
            TokenTree::Group(group) => ticks(group.stream(), found),
            TokenTree::Punct(mark) if mark.as_char() == '\'' => {
                before = Some(mark.span().byte_range().start);
                continue;
            }
            TokenTree::Ident(name) => {
                if let Some(start) = before {
                    let end = name.span().byte_range().end;
                    found.push((name.to_string(), start..end));
                }
            }
            _ => {}
        }
        before = None;
    }
}

struct Lifetimes<'a> {
    known: &'a Known<'a>,
    all: Vec<(String, Range<usize>)>,
    /// Lifetimes that go.
    gone: Vec<Range<usize>>,
    /// What to take out for that.
    cuts: Vec<Range<usize>>,
}

impl Lifetimes<'_> {
    fn within(&self, place: &Range<usize>) -> bool {
        (self.gone.iter()).any(|gone| gone.start <= place.start && place.end <= gone.end)
    }

    /// The parameters of an item over `item` that nothing needs any more.
    fn parameters(&mut self, item: Range<usize>, generics: &syn::Generics) {
        let idle: Vec<bool> = (generics.params.iter())
            .map(|param| {
                let GenericParam::Lifetime(param) = param else {
                    return false;
                };
                let own = range(&param.lifetime);
                let mut uses = (self.all.iter())
                    .filter(|(name, at)| {
                        param.lifetime.ident == name
                            && item.start <= at.start
                            && at.end <= item.end
                            && *at != own
                    })
                    .peekable();
                uses.peek().is_some() && uses.all(|(_, at)| self.within(at))
            })
            .collect();
        if !idle.contains(&true) {
            return;
        }
        let places: Vec<Range<usize>> = generics.params.iter().map(range).collect();
        for (place, _) in places.iter().zip(&idle).filter(|(_, idle)| **idle) {
            self.gone.push(place.clone());
        }
        let Some(last) = idle.iter().rposition(|idle| !idle) else {
            let (Some(open), Some(close)) = (&generics.lt_token, &generics.gt_token) else {
                return;
            };
            self.cuts.push(range(open).start..range(close).end);
            return;
        };
        for at in (0..last).filter(|at| idle[*at]) {
            self.cuts.push(places[at].start..places[at + 1].start);
        }
        if last + 1 < places.len() {
            self.cuts
                .push(places[last].end..places[places.len() - 1].end);
        }
    }
}

impl<'ast> Visit<'ast> for Lifetimes<'_> {
    fn visit_path(&mut self, path: &'ast syn::Path) {
        visit::visit_path(self, path);
        let Some(last) = path.segments.last() else {
            return;
        };
        let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
            return;
        };
        let Some(syn::GenericArgument::Lifetime(lifetime)) = args.args.first() else {
            return;
        };
        let theirs = self.known.serde(path);
        if !theirs.is_some_and(|name| BORROWING.contains(&name.as_str())) {
            return;
        }
        self.gone.push(range(lifetime));
        self.cuts.push(match args.args.iter().nth(1) {
            Some(next) => range(lifetime).start..range(next).start,
            None => range(args),
        });
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        visit::visit_item_impl(self, item);
        // The trait here has no lifetime for them.
        for method in &item.items {
            let syn::ImplItem::Fn(method) = method else {
                continue;
            };
            if method.sig.ident != "visit_borrowed_str"
                && method.sig.ident != "visit_borrowed_bytes"
            {
                continue;
            }
            for input in &method.sig.inputs {
                let FnArg::Typed(input) = input else {
                    continue;
                };
                if let syn::Type::Reference(of) = &*input.ty {
                    if let Some(lifetime) = &of.lifetime {
                        self.gone.push(range(lifetime));
                        self.cuts
                            .push(range(lifetime).start..range(&*of.elem).start);
                    }
                }
            }
        }
        self.parameters(range(item), &item.generics);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        visit::visit_item_fn(self, item);
        self.parameters(range(item), &item.sig.generics);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        visit::visit_impl_item_fn(self, item);
        self.parameters(range(item), &item.sig.generics);
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        visit::visit_trait_item_fn(self, item);
        self.parameters(range(item), &item.sig.generics);
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        visit::visit_item_struct(self, item);
        self.parameters(range(item), &item.generics);
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        visit::visit_item_trait(self, item);
        self.parameters(range(item), &item.generics);
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;
    use crate::rules::Rewritten;

    fn made(rust: &str) -> Rewritten {
        let mut crates = Crate::default();
        for name in ["serde", "chrono"] {
            crates.crates.insert(name.into(), name.into());
        }
        crates.beside.insert("serde".into());
        let file = syn::parse_file(rust).expect("Rust");
        crates.wires = super::wires(&file).into();
        crates.add(&file, rust.parse().expect("tokens"));
        let made = crate::rules::rewrite(rust, &crates);
        made.expect("Rust").expect(rust)
    }

    /// `rust` becomes a text with each of `wanted`.
    fn becomes(rust: &str, wanted: &[&str]) -> Rewritten {
        let made = made(rust);
        for wanted in wanted {
            assert!(made.text.contains(wanted), "no `{wanted}` in {}", made.text);
        }
        assert!(!made.text.contains("'de"), "{}", made.text);
        made
    }

    #[test]
    fn an_impl_gets_the_method_of_std() {
        becomes(
            "use serde::{Deserialize, Deserializer};\nstruct A;\n\
             impl<'de> Deserialize<'de> for A {\n    \
             fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {\n        \
             String::deserialize(d).map(|_| A)\n    }\n}\n",
            &[
                "impl Deserialize for A {\n    fn from_json(d: &std::json::Value) \
                 -> Result<Self, std::json::JsonError> {\n        \
                 let d = serde::json::reader(d);\n        \
                 <String as serde::de::DeserializeFrom>::deserialize(d).map(|_| A)\n",
            ],
        );
        let made = becomes(
            "struct A(i32);\nimpl serde::Serialize for A {\n    \
             fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {\n        \
             s.serialize_i32(self.0)\n    }\n}\n",
            &[
                "impl std::json::Serialize for A {\n    fn to_json(&self) -> std::json::Value {\n",
                "serde::json::written(s.serialize_i32(self.0))",
            ],
        );
        assert!(made.findings.is_empty() && made.differ.is_empty());
    }

    #[test]
    fn a_visitor_keeps_its_own_lifetimes() {
        becomes(
            "use serde::de::{SeqAccess, Visitor};\nstruct V<'a>(&'a str);\n\
             impl<'de: 'a, 'a> Visitor<'de> for V<'a> {\n    type Value = ();\n    \
             fn visit_seq<A: SeqAccess<'de>>(self, _: A) -> Result<(), A::Error> {\n        \
             Ok(())\n    }\n}\n",
            &[
                "impl<'a> Visitor for V<'a> {",
                "fn visit_seq<A: SeqAccess>(",
            ],
        );
    }

    #[test]
    fn a_module_for_with_gets_both_functions() {
        becomes(
            "mod secs {\n    use serde::{Deserialize, Deserializer, Serializer};\n    \
             pub fn serialize<S: Serializer>(t: &u64, s: S) -> Result<S::Ok, S::Error> {\n        \
             s.serialize_u64(*t)\n    }\n    \
             pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {\n        \
             u64::deserialize(d)\n    }\n}\n\
             #[derive(serde::Serialize, serde::Deserialize)]\nstruct A {\n    \
             #[serde(with = \"secs\")]\n    t: u64,\n}\n",
            &[
                "pub fn to_json(value: &u64) -> std::json::Value {",
                "pub fn from_json(value: &std::json::Value) -> Result<u64, std::json::JsonError> {",
                "#[json(with = \"secs\")]",
                "<u64 as serde::de::DeserializeFrom>::deserialize(d)",
            ],
        );
    }

    #[test]
    fn a_function_for_a_field_gets_a_module() {
        let made = becomes(
            "use serde::{Deserialize, Deserializer, Serializer};\n\
             fn get<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i32>, D::Error> {\n    \
             Option::<i32>::deserialize(d)\n}\n\
             fn put<S: Serializer>(n: &Option<i32>, s: S) -> Result<S::Ok, S::Error> {\n    \
             s.serialize_none()\n}\n\
             #[derive(Deserialize)]\nstruct A {\n    \
             #[serde(deserialize_with = \"get\")]\n    a: Option<i32>,\n    \
             #[serde(rename = \"x\", default, deserialize_with = \"get\", serialize_with = \"put\")]\n    \
             b: Option<i32>,\n    \
             #[serde(with = \"chrono::serde::ts_seconds\")]\n    c: i64,\n}\n",
            &[
                "mod get__json {",
                "super::get(serde::json::reader(value))",
                "mod put__json {",
                "serde::json::written(super::put(value, serde::json::Serializer))",
                "mod put__get__json {",
                "pub use super::put__json::to_json;",
                "pub use super::get__json::from_json;",
                // Not to be `None` when it is missing.
                "#[json(with = \"get__json\")]\n    a: std::option::Option<i32>,",
                "#[json(with = \"put__get__json\", rename = \"x\", default)]\n    b: Option<i32>,",
                "#[serde(with = \"chrono::serde::ts_seconds\")]",
            ],
        );
        assert_eq!(made.findings.len(), 1);
        assert!(made.findings[0].1.contains("chrono::serde::ts_seconds"));
    }

    #[test]
    fn functions_with_the_same_names_stay() {
        let rust = "struct A;\nimpl A {\n    fn serialize(&self) -> i32 {\n        1\n    }\n    \
                    fn deserialize(text: &str) -> A {\n        A\n    }\n}\n\
                    fn f(text: &str) -> A {\n    A::deserialize(text)\n}\n";
        assert_eq!(made(rust).text, rust);
    }

    #[test]
    fn what_may_differ_is_told() {
        let made = becomes(
            "struct V;\nimpl<'de> serde::de::Visitor<'de> for V {\n    type Value = String;\n    \
             fn visit_string<E>(self, v: String) -> Result<String, E> {\n        Ok(v)\n    }\n}\n",
            &["impl serde::de::Visitor for V {"],
        );
        assert_eq!(made.differ.len(), 1);
        let made = becomes(
            "struct A;\nimpl serde::Serialize for A {\n    \
             fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {\n        \
             Err(serde::ser::Error::custom(format_args!(\"{}\", 1)))\n    }\n}\n",
            &["custom(format!(\"{}\", 1))"],
        );
        assert_eq!(made.differ.len(), 1);
    }
}
