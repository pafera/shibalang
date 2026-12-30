//! R54: what `specta` and `tauri-specta` tell of types and commands, for a project that writes
//! TypeScript from it. `#[derive(Type)]` becomes the impls it stands for, `#[specta::specta]`
//! gives a function a second one, `name__specta`, that describes it. A project that writes none
//! keeps neither: `deps.toml` drops them.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use proc_macro2::{Span, TokenStream};
use quote::ToTokens;
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream, Parser};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, Fields, Lit, Meta, Token, Type};

use crate::apart::MARK;
use crate::calls;
use crate::consts::Place as Home;
use crate::deps;
use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{count, range, whole_line, Rewritten};
use crate::scopes::{Here, Names, Param, Ty};

const RULE: &str = "R54 specta";
pub const CRATE: &str = "specta";
const TAURI: &str = "tauri-specta";
const MACROS: [&str; 2] = ["collect_commands", "collect_events"];

/// In which builds of a package something writes TypeScript.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct When {
    pub always: bool,
    /// The conditions it is under; each asks for `test` or `debug_assertions`.
    pub cfgs: BTreeSet<String>,
}

impl When {
    pub fn is_never(&self) -> bool {
        !self.always && self.cfgs.is_empty()
    }

    pub fn add(&mut self, other: When) {
        self.always |= other.always;
        self.cfgs.extend(other.cfgs);
    }

    /// The same of a file that is under `cfg` as a whole.
    pub fn under(self, cfg: &str) -> When {
        let cfgs = (!self.is_never()).then(|| cfg.to_string());
        When {
            always: false,
            cfgs: cfgs.into_iter().collect(),
        }
    }

    /// The same for a package that this one uses, whose own tests do not run then and whose
    /// features are others.
    pub fn below(&self) -> When {
        let debug =
            |cfg: &String| syn::parse_str(cfg).is_ok_and(|cfg| asks(&cfg, &["debug_assertions"]));
        let always = self.always || !self.cfgs.iter().all(debug);
        let cfgs = (!always && !self.cfgs.is_empty()).then(|| "debug_assertions".to_string());
        When {
            always,
            cfgs: cfgs.into_iter().collect(),
        }
    }

    /// The attribute for what only those builds need.
    fn cfg(&self) -> String {
        let all: Vec<&str> = self.cfgs.iter().map(String::as_str).collect();
        match all.as_slice() {
            _ if self.always => String::new(),
            [] => String::new(),
            [one] => format!("#[cfg({one})]"),
            all => format!("#[cfg(any({}))]", all.join(", ")),
        }
    }
}

/// Whether `cfg` holds only where one of `names` does.
fn asks(cfg: &Meta, names: &[&str]) -> bool {
    match cfg {
        Meta::Path(path) => names.iter().any(|name| path.is_ident(name)),
        Meta::List(list) => {
            let all = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated);
            let Ok(all) = all else { return false };
            let mut each = all.iter().map(|one| asks(one, names));
            if list.path.is_ident("all") {
                each.any(|one| one)
            } else {
                list.path.is_ident("any") && !all.is_empty() && each.all(|one| one)
            }
        }
        Meta::NameValue(_) => false,
    }
}

/// The `cfg` among `attributes` that leaves the code to tests or builds with
/// `debug_assertions`.
fn gate(text: &str, attributes: &[Attribute]) -> Option<String> {
    attributes.iter().find_map(|one| {
        if one.path().is_ident("cfg") {
            let cfg = one.parse_args::<Meta>().ok()?;
            let asks = asks(&cfg, &["test", "debug_assertions"]);
            return asks.then(|| text[range(&cfg)].to_string());
        }
        let last = one.path().segments.last();
        let test = last.is_some_and(|last| last.ident == "test");
        test.then(|| "test".to_string())
    })
}

/// The modules that such a `cfg` is on, from the file of the module `at`.
pub fn gates(text: &str, file: &syn::File, at: &[String]) -> Vec<(Vec<String>, String)> {
    fn add(text: &str, items: &[syn::Item], at: &[String], out: &mut Vec<(Vec<String>, String)>) {
        for item in items {
            let syn::Item::Mod(item) = item else { continue };
            let inner = [at, &[item.ident.unraw().to_string()]].concat();
            out.extend(gate(text, &item.attrs).map(|cfg| (inner.clone(), cfg)));
            if let Some((_, items)) = &item.content {
                add(text, items, &inner, out);
            }
        }
    }
    let mut out: Vec<_> = (gate(text, &file.attrs).into_iter())
        .map(|cfg| (at.to_vec(), cfg))
        .collect();
    add(text, &file.items, at, &mut out);
    out
}

/// When the code of `text` writes TypeScript, or asks for a type's description by itself.
pub fn when(text: &str, file: &syn::File, crates: &Crate) -> When {
    let mut found = When::default();
    let Ok(tokens) = text.parse::<TokenStream>() else {
        return found;
    };
    let writes = |path: &[String]| {
        let Some(package) = path.first().and_then(|head| crates.package(head)) else {
            return false;
        };
        let known = ["specta-macros", "specta-serde", "specta-util"];
        package.starts_with("specta-") && !known.contains(&package)
            || package == CRATE && path.len() > 1
    };
    let uses = names::uses(file);
    let leaves = || uses.iter().flat_map(|item| &item.leaves);
    let skip: Vec<Range<usize>> = uses.iter().map(|item| item.place.clone()).collect();
    let mut some = Gated(text, Vec::new());
    some.visit_file(file);
    let mut add = |at: usize| {
        let inside = some.1.iter().find(|(place, _)| place.contains(&at));
        match inside {
            Some((_, cfg)) => {
                found.cfgs.insert(cfg.clone());
            }
            None => found.always = true,
        }
    };
    for path in names::paths(tokens, &skip) {
        if path.attribute || path.label {
            continue;
        }
        let parts: Vec<String> = path.parts.iter().map(|(name, _)| name.clone()).collect();
        let local = (leaves())
            .find(|leaf| !path.global && !leaf.glob && leaf.local() == parts[0])
            .is_some_and(|leaf| writes(&leaf.path));
        if local || parts.len() > 1 && writes(&parts) {
            add(path.parts[0].1.start);
        }
    }
    for item in &uses {
        let all = |leaf: &names::Leaf| {
            let package = leaf.path.first().and_then(|head| crates.package(head));
            leaf.glob && package != Some(CRATE) && writes(&leaf.path)
        };
        if item.leaves.iter().any(all) {
            add(item.place.start);
        }
    }
    found
}

/// The places of what is under a [`gate`], and its condition.
struct Gated<'a>(&'a str, Vec<(Range<usize>, String)>);

impl Gated<'_> {
    fn add(&mut self, attributes: &[Attribute], place: Range<usize>) {
        self.1
            .extend(gate(self.0, attributes).map(|cfg| (place, cfg)));
    }
}

impl<'ast> Visit<'ast> for Gated<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let attributes = match item {
            syn::Item::Fn(item) => &item.attrs,
            syn::Item::Mod(item) => &item.attrs,
            syn::Item::Impl(item) => &item.attrs,
            syn::Item::Use(item) => &item.attrs,
            syn::Item::Static(item) => &item.attrs,
            syn::Item::Const(item) => &item.attrs,
            syn::Item::Trait(item) => &item.attrs,
            syn::Item::Macro(item) => &item.attrs,
            _ => return,
        };
        self.add(attributes, range(item));
        visit::visit_item(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.add(&item.attrs, range(item));
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        self.add(&local.attrs, range(local));
        visit::visit_local(self, local);
    }

    fn visit_stmt_macro(&mut self, call: &'ast syn::StmtMacro) {
        self.add(&call.attrs, range(call));
    }

    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        // An attribute belongs to the first part of `a.b()?`, and is there for all of it.
        self.add(first_attributes(expr), range(expr));
        visit::visit_expr(self, expr);
    }
}

fn first_attributes(expr: &syn::Expr) -> &[Attribute] {
    use syn::Expr as E;
    let own = match expr {
        E::MethodCall(e) => &e.attrs,
        E::Call(e) => &e.attrs,
        E::Block(e) => &e.attrs,
        E::Try(e) => &e.attrs,
        E::Assign(e) => &e.attrs,
        E::If(e) => &e.attrs,
        E::Match(e) => &e.attrs,
        E::Macro(e) => &e.attrs,
        E::Field(e) => &e.attrs,
        E::Path(e) => &e.attrs,
        E::Struct(e) => &e.attrs,
        E::Unsafe(e) => &e.attrs,
        _ => return &[],
    };
    if !own.is_empty() {
        return own;
    }
    match expr {
        E::MethodCall(e) => first_attributes(&e.receiver),
        E::Call(e) => first_attributes(&e.func),
        E::Try(e) => first_attributes(&e.expr),
        E::Assign(e) => first_attributes(&e.left),
        E::Field(e) => first_attributes(&e.base),
        _ => own,
    }
}

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    here: &Here<'_>,
    module: &str,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if !crates
        .crates
        .values()
        .any(|one| one == CRATE || one == TAURI)
    {
        return;
    }
    let mut own = Here::new(here.calls, here.at.clone());
    own.test.clone_from(&here.test);
    let items = names::uses(file);
    let skip: Vec<Range<usize>> = items.iter().map(|item| item.place.clone()).collect();
    let named = (names::paths(text.parse().unwrap_or_default(), &skip).into_iter())
        .filter(|path| !path.attribute)
        .map(|path| path.parts[0].0.clone())
        .collect();
    let mut specta = Specta {
        text,
        crates,
        head: head(crates, CRATE).unwrap_or(CRATE).to_string(),
        when: crates.described.clone(),
        stands: crates.standing.contains(TAURI),
        lines: &here.lines,
        uses: (items.iter())
            .flat_map(|item| item.leaves.clone())
            .collect(),
        items,
        named,
        here: own,
        module: module.to_string(),
        rust: &here.rust,
        edits,
        out,
    };
    specta.visit_file(file);
    if specta.stands {
        specta.lists(file);
    }
}

/// The names of a path, without its arguments.
fn parts(path: &syn::Path) -> Vec<String> {
    (path.segments.iter())
        .map(|part| part.ident.unraw().to_string())
        .collect()
}

/// The name that the code has for a Cargo package.
fn head<'a>(crates: &'a Crate, package: &str) -> Option<&'a str> {
    let mut all = crates.crates.iter();
    all.find(|(_, one)| *one == package)
        .map(|(head, _)| head.as_str())
}

struct Specta<'a, 'e> {
    text: &'a str,
    crates: &'a Crate,
    /// The name of `specta` here.
    head: String,
    when: When,
    /// Whether a bundled package stands in for `tauri-specta`.
    stands: bool,
    /// The Rust file's line of each line.
    lines: &'a [usize],
    items: Vec<names::Use>,
    uses: Vec<names::Leaf>,
    /// First names of the file's paths that are not in an attribute.
    named: BTreeSet<String>,
    here: Here<'a>,
    module: String,
    /// The Rust file, for the texts of errors.
    rust: &'a str,
    edits: &'e mut Edits,
    out: &'e mut Rewritten,
}

type Paths = Punctuated<syn::Path, Token![,]>;
/// A Cargo package and an item of it.
type Name = (&'static str, &'static str);

const TYPE: Name = (CRATE, "Type");
const EVENT: Name = (TAURI, "Event");

/// A derive of `Type` or `Event`, and the `cfg_attr` it is under.
struct Derive {
    place: Span,
    condition: Option<String>,
    /// Whether the file's own `use` lines tell of it.
    near: bool,
}

/// The parts of a type that its impls repeat.
struct Heading {
    /// `<T: Clone>`, `<T>` and ` where T: specta::Type`.
    params: String,
    given: String,
    bounds: String,
    /// The type parameters.
    names: Vec<String>,
}

impl Specta<'_, '_> {
    /// Whether `path` in an attribute is `name` of `package`.
    fn is(&self, path: &syn::Path, package: &str, name: &str) -> bool {
        match self.here.outside(&parts(path)) {
            Some(found) => self.is_of(&found, package, name),
            None => self.is_near(path, package, name),
        }
    }

    /// As `is`, by the file's own `use` lines, which is all that `deps.toml` goes by.
    fn is_near(&self, path: &syn::Path, package: &str, name: &str) -> bool {
        let parts = parts(path);
        let from = |head: &String| self.crates.package(head) == Some(package);
        match parts.as_slice() {
            [one] => self.uses.iter().any(|leaf| match leaf.path.as_slice() {
                [head] => leaf.glob && one == name && from(head),
                [head, item] => !leaf.glob && leaf.local() == one && item == name && from(head),
                _ => false,
            }),
            [head, item] => item == name && from(head),
            _ => false,
        }
    }

    fn is_of(&self, found: &[String], package: &str, name: &str) -> bool {
        let of = found.first().and_then(|head| self.package(head));
        // `specta` alone, as an attribute, is the macro, not the crate.
        let itself = found.len() == 1 && name == package;
        of == Some(package) && (itself || found.last().is_some_and(|last| last == name))
    }

    /// The Cargo package of a crate's name here, or of one that another package of the project
    /// gives on.
    fn package(&self, head: &str) -> Option<&str> {
        let own = self.crates.crates.get(head);
        own.or_else(|| self.crates.outside.get(head))
            .map(String::as_str)
    }

    /// A derive or an attribute that has the name of one of `specta`, and nothing tells whose it
    /// is: it goes with the others.
    fn unsure(&self, path: &syn::Path, name: &str) -> bool {
        let last = path.segments.last();
        let one = path.segments.len() == 1;
        if last.is_none_or(|last| last.ident != name) {
            return false;
        }
        if let Some(found) = self.here.outside(&parts(path)) {
            // `use other::*` of what is not known may not be where it is from.
            return one && self.package(&found[0]).is_none();
        }
        let found = self.here.names(&parts(path), None);
        one || matches!(found, Names::Unknown | Names::Missing)
    }

    /// The derive of `package`'s `name` among the attributes.
    fn derive(&self, attributes: &[Attribute], (package, name): Name) -> Option<Derive> {
        attributes.iter().find_map(|attribute| {
            let (condition, list) = self.held(attribute)?;
            let paths = list.iter().filter_map(derived).flatten();
            let path = paths
                .into_iter()
                .find(|path| self.is(path, package, name))?;
            // `column!()` in a derive is where its path starts.
            let place = path.segments.first().map(Spanned::span)?;
            Some(Derive {
                place,
                condition,
                near: self.is_near(&path, package, name),
            })
        })
    }

    /// What an attribute stands for, and the condition it is under.
    fn held(&self, attribute: &Attribute) -> Option<(Option<String>, Vec<Meta>)> {
        if !attribute.path().is_ident("cfg_attr") {
            return Some((None, vec![attribute.meta.clone()]));
        }
        let all = attribute.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated);
        let mut all = all.ok()?.into_iter();
        let when = self.text[range(&all.next()?)].to_string();
        Some((Some(when), all.collect()))
    }

    /// Take away the derives `gone`, `#[specta(..)]`, and a `cfg_attr` that holds only such.
    /// What it leaves without a condition is for `deps.toml`.
    fn strip(&mut self, attributes: &[Attribute], gone: &[Name]) {
        let own = !self.when.is_never();
        let mut new = Vec::new();
        for attribute in attributes {
            let Some((condition, list)) = self.held(attribute) else {
                continue;
            };
            let goes = |path: &syn::Path| {
                (gone.iter()).any(|(package, name)| self.is(path, package, name))
            };
            let all_go = |meta: &Meta| match derived(meta) {
                Some(paths) => paths.iter().all(goes),
                None => meta.path().is_ident("specta") || self.is(meta.path(), CRATE, "specta"),
            };
            if !own && condition.is_none() && derived(&attribute.meta).is_none() {
                continue;
            }
            if list.iter().all(all_go) {
                let whole = whole_line(self.text, range(attribute));
                new.push((whole, String::new()));
                continue;
            }
            for paths in list.iter().filter_map(derived) {
                let kept: Vec<&str> = (paths.iter())
                    .filter(|path| !goes(path))
                    .map(|path| &self.text[range(path)])
                    .collect();
                if kept.len() < paths.len() {
                    new.push((range(&paths), kept.join(", ")));
                }
            }
        }
        for (place, text) in new {
            self.edits.replace(place, text);
        }
    }

    /// The `#[cfg]`s that what is written for an item has, each on its line.
    fn cfgs(&self, attributes: &[Attribute], condition: Option<&String>) -> String {
        let own = (attributes.iter())
            .filter(|one| one.path().is_ident("cfg"))
            .map(|one| format!("{}\n", &self.text[range(one)]));
        let when = Some(self.when.cfg()).filter(|when| !when.is_empty());
        let when = when.map(|when| format!("{when}\n"));
        let condition = condition.map(|when| format!("#[cfg({when})]\n"));
        when.into_iter().chain(condition).chain(own).collect()
    }

    fn finding(&mut self, at: Span, text: String) {
        self.out.findings.push((at.start().line, text));
    }

    /// An attribute under a `cfg_attr` of another condition may change the text.
    fn conditions(&mut self, attributes: &[Attribute], condition: Option<&String>, name: &str) {
        for attribute in attributes {
            let Meta::List(list) = &attribute.meta else {
                continue;
            };
            if !list.path.is_ident("cfg_attr") {
                continue;
            }
            let own = condition.and_then(|when| when.parse::<TokenStream>().ok());
            let own = own.is_some_and(|when| when_of(&list.tokens) == Some(when.to_string()));
            let text = list.tokens.to_string();
            let words = ["specta", "serde", "doc", "deprecated"];
            let held = (text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_')))
                .any(|word| words.contains(&word));
            if held && !own {
                let text = format!(
                    "`{name}`: its TypeScript is written as if this `cfg_attr` were not there"
                );
                self.finding(attribute.span(), text);
            }
        }
    }

    fn heading(&self, generics: &syn::Generics) -> Heading {
        let mut params = Vec::new();
        let mut given = Vec::new();
        let mut names = Vec::new();
        for param in &generics.params {
            match param {
                syn::GenericParam::Type(one) => {
                    let bounds = &one.bounds;
                    let colon = if bounds.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", &self.text[range(bounds)])
                    };
                    params.push(format!("{}{colon}", one.ident));
                    given.push(one.ident.to_string());
                    names.push(one.ident.to_string());
                }
                syn::GenericParam::Lifetime(one) => {
                    params.push(self.text[range(one)].to_string());
                    given.push(one.lifetime.to_string());
                }
                syn::GenericParam::Const(one) => {
                    params.push(format!(
                        "const {}: {}",
                        one.ident,
                        &self.text[range(&one.ty)]
                    ));
                    given.push(one.ident.to_string());
                }
            }
        }
        let list = |all: Vec<String>| {
            if all.is_empty() {
                String::new()
            } else {
                format!("<{}>", all.join(", "))
            }
        };
        let own = (generics.where_clause.iter())
            .flat_map(|all| &all.predicates)
            .map(|one| self.text[range(one)].to_string());
        let described = names
            .iter()
            .map(|name| format!("{name}: {}::Type", self.head));
        let bounds: Vec<String> = own.chain(described).collect();
        Heading {
            params: list(params),
            given: list(given),
            bounds: if bounds.is_empty() {
                String::new()
            } else {
                format!(" where {}", bounds.join(", "))
            },
            names,
        }
    }

    /// Where `line!()` and `column!()` say that `at` is.
    fn place(&self, at: Span) -> (usize, usize) {
        let start = at.start();
        let line = self.lines.get(start.line - 1).copied();
        (line.unwrap_or(start.line), start.column + 1)
    }

    fn item(&mut self, item: &syn::DeriveInput) {
        let described = !self.when.is_never();
        let found = self.derive(&item.attrs, TYPE);
        let event = self.derive(&item.attrs, EVENT).filter(|_| self.stands);
        let mut gone = Vec::new();
        gone.extend(event.as_ref().map(|_| EVENT));
        let own = |one: &Derive| described || one.condition.is_some() || !one.near;
        gone.extend(found.as_ref().filter(|one| own(one)).map(|_| TYPE));
        self.strip(&item.attrs, &gone);
        if let Some(event) = event {
            self.event(item, &event);
        }
        let Some(derive) = found.filter(|_| described) else {
            let all = item.attrs.iter().filter_map(|one| self.held(one));
            let mut paths = all
                .flat_map(|(_, list)| list)
                .filter_map(|one| derived(&one));
            if described && paths.any(|all| all.iter().any(|path| self.unsure(path, "Type"))) {
                let text = format!(
                    "`{}` has no TypeScript: whether its `Type` is that of `specta` is not known",
                    item.ident
                );
                self.finding(item.ident.span(), text);
            }
            return;
        };
        self.conditions(
            &item.attrs,
            derive.condition.as_ref(),
            &item.ident.to_string(),
        );
        let heading = self.heading(&item.generics);
        let outer = self.here.generics(&item.generics);
        let written = self.described(item, &derive, &heading);
        self.here.params = outer;
        let of = |fields: &Fields| {
            fields
                .iter()
                .map(|one| one.attrs.clone())
                .collect::<Vec<_>>()
        };
        let inside: Vec<Vec<Attribute>> = match &item.data {
            syn::Data::Struct(data) => of(&data.fields),
            syn::Data::Enum(data) => (data.variants.iter())
                .flat_map(|one| std::iter::once(one.attrs.clone()).chain(of(&one.fields)))
                .collect(),
            syn::Data::Union(_) => Vec::new(),
        };
        for attributes in &inside {
            self.strip(attributes, &[]);
            self.conditions(
                attributes,
                derive.condition.as_ref(),
                &item.ident.to_string(),
            );
        }
        match written {
            Ok(text) => {
                self.edits.after(range(item).end, text);
                count(&mut self.out.counts, RULE, 1);
                self.out.needs.insert(TYPE);
            }
            Err(error) => {
                let text = format!("`{}` has no TypeScript: {error}", item.ident);
                self.finding(error.span(), text);
            }
        }
    }

    /// The impls for a type.
    fn described(
        &self,
        item: &syn::DeriveInput,
        derive: &Derive,
        heading: &Heading,
    ) -> syn::Result<String> {
        let Options {
            all,
            docs,
            deprecated,
        } = Options::of(&item.attrs, derive.condition.as_deref())?;
        let is_enum = matches!(item.data, syn::Data::Enum(_));
        let container = Container::of(&all, is_enum)?;
        if let Some(at) = container.remote {
            return Err(syn::Error::new(at, "`remote` is not known here"));
        }
        let internal = format!("{}::internal", self.head);
        let ident = item.ident.unraw().to_string();
        let name = container
            .name
            .clone()
            .unwrap_or_else(|| format!("{ident:?}"));
        let given: Vec<String> = heading
            .names
            .iter()
            .map(|name| format!("{name:?}"))
            .collect();
        let given = format!("&[{}]", given.join(", "));
        let write = Write {
            specta: self,
            names: &heading.names,
            condition: derive.condition.as_deref(),
        };
        let inline = match &item.data {
            syn::Data::Union(data) => {
                return Err(syn::Error::new_spanned(data.union_token, "it is a union"));
            }
            syn::Data::Struct(data) if container.transparent => write.transparent(&data.fields)?,
            syn::Data::Struct(data) => {
                let tag = container.tag.as_ref();
                let tag = tag.filter(|_| matches!(data.fields, Fields::Named(_)));
                let tag = tag.map_or("None".to_string(), |tag| format!("Some({tag:?})"));
                let fields = write.fields(&data.fields, container.case, Place::Struct)?;
                format!("{internal}::structure::<Self>({given}, {tag}, {fields})")
            }
            syn::Data::Enum(data) => {
                if container.transparent {
                    let text = "`transparent` is not for an enum";
                    return Err(syn::Error::new_spanned(data.enum_token, text));
                }
                let repr = container.repr(&self.head, data.enum_token.span())?;
                let mut all = Vec::new();
                for variant in &data.variants {
                    all.push((
                        write.cfgs(&variant.attrs),
                        write.variant(variant, container.case)?,
                    ));
                }
                let variants = listed(&all);
                let skip = container.no_bigint_checks;
                format!("{internal}::choice::<Self>({given}, {repr}, {skip}, {variants})")
            }
        };
        let link: Vec<String> = (heading.names.iter().enumerate())
            .map(|(at, name)| {
                let argument = format!("{internal}::argument::<{name}>(given, {at}, types)");
                if container.inline && !is_enum {
                    argument
                } else {
                    format!("({name:?}, {argument})")
                }
            })
            .collect();
        let link = link.join(", ");
        let link = if container.inline && !is_enum {
            format!("{internal}::inline::<Self>(vec![{link}], types)")
        } else {
            format!("{internal}::link::<Self>(vec![{link}], types)")
        };
        let start = if inline.contains("&given") {
            format!("let given = {internal}::given(given, {given});\n        ")
        } else {
            String::new()
        };
        // `_name` for what is not used.
        let mark = |text: &str, name: &str| if text.contains(name) { "" } else { "_" };
        let (types, asked) = (
            mark(&inline, "types)"),
            if start.is_empty() { "_" } else { "" },
        );
        let linked = if link.contains("(given") { "" } else { "_" };
        let (line, column) = self.place(derive.place);
        let mut about = format!(
            "{internal}::Named::new({name}, \"::{}:{line}:{column}\", \"{}:{line}:{column}\")",
            self.module, self.rust,
        );
        about.push_str(&said(&docs, &deprecated, &self.head));
        let cfgs = self.cfgs(&item.attrs, derive.condition.as_ref());
        let Heading {
            params,
            given: own,
            bounds,
            ..
        } = heading;
        let of = format!("{}{own}", item.ident);
        let head = &self.head;
        Ok(format!(
            "\n\n{cfgs}{MARK}impl{params} {head}::Type for {of}{bounds} {{\n    \
             fn inline({types}types: &mut {head}::TypeCollection, {asked}given: {head}::Generics<'_>) -> {head}::DataType {{\n        \
             {start}{inline}\n    }}\n    \
             fn reference(types: &mut {head}::TypeCollection, {linked}given: &[{head}::DataType]) -> {head}::DataType {{\n        \
             {link}\n    }}\n}}\n\n\
             {cfgs}{MARK}impl{params} {head}::NamedType for {of}{bounds} {{\n    \
             fn named() -> {internal}::Named {{\n        {about}\n    }}\n}}"
        ))
    }

    /// `#[derive(tauri_specta::Event)]`
    fn event(&mut self, item: &syn::DeriveInput, derive: &Derive) {
        let mut heading = self.heading(&item.generics);
        if self.when.is_never() {
            let own = (item.generics.where_clause.as_ref())
                .map(|all| format!(" {}", &self.text[range(all)]));
            heading.bounds = own.unwrap_or_default();
        }
        let tauri = head(self.crates, TAURI).unwrap_or("tauri_specta");
        let head = &self.head;
        let of = format!("{}{}", item.ident, heading.given);
        let description = if self.when.is_never() {
            String::new()
        } else {
            let cfg = match self.when.cfg().as_str() {
                "" => String::new(),
                cfg => format!("    {cfg}\n"),
            };
            format!(
                "{cfg}    fn description() -> Option<fn(&mut {head}::TypeCollection) -> {head}::DataType> {{\n        \
                 Some(|types| <{of} as {head}::Type>::reference(types, &[]))\n    }}\n"
            )
        };
        let own = Specta::cfgs_of(self.text, &item.attrs);
        let condition = derive.condition.as_ref();
        let condition = condition.map(|when| format!("#[cfg({when})]\n"));
        let name = kebab(&item.ident.to_string());
        let text = format!(
            "\n\n{}{own}{MARK}impl{} {tauri}::Event for {of}{} {{\n    \
             const NAME: &'static str = {name:?};\n{description}}}",
            condition.unwrap_or_default(),
            heading.params,
            heading.bounds,
        );
        self.edits.after(range(item).end, text);
        count(&mut self.out.counts, RULE, 1);
        self.out.needs.insert(EVENT);
    }

    fn cfgs_of(text: &str, attributes: &[Attribute]) -> String {
        (attributes.iter())
            .filter(|one| one.path().is_ident("cfg"))
            .map(|one| format!("{}\n", &text[range(one)]))
            .collect()
    }

    /// `#[specta::specta]`
    fn function(&mut self, item: &syn::ItemFn) {
        let mark = item.attrs.iter().find_map(|one| {
            let (condition, list) = self.held(one)?;
            let at = (list.iter()).position(|one| self.is(one.path(), CRATE, "specta"))?;
            Some((one, condition, list, at))
        });
        let never = self.when.is_never();
        let Some((mark, condition, list, at)) = mark else {
            let all = item.attrs.iter().filter_map(|one| self.held(one));
            let mut all = all.flat_map(|(_, list)| list);
            if !never && all.any(|one| self.unsure(one.path(), "specta")) {
                let text = format!(
                    "`{}` has no TypeScript: whether its `#[specta]` is that of `specta` is not known",
                    item.sig.ident
                );
                self.finding(item.sig.ident.span(), text);
            }
            return;
        };
        if never && condition.is_none() && self.is_near(mark.path(), CRATE, "specta") {
            return;
        }
        if list.len() == 1 {
            let whole = whole_line(self.text, range(mark));
            self.edits.replace(whole, "");
        } else {
            // With the comma beside it.
            let place = match list.get(at + 1) {
                Some(next) => range(&list[at]).start..range(next).start,
                None => range(&list[at - 1]).end..range(&list[at]).end,
            };
            self.edits.replace(place, "");
        }
        if never {
            return;
        }
        match self.signature(item, condition.as_ref()) {
            Ok(text) => {
                self.edits.after(range(item).end, text);
                count(&mut self.out.counts, RULE, 1);
                self.out.needs.insert(TYPE);
            }
            Err(error) => {
                let text = format!("`{}` has no TypeScript: {error}", item.sig.ident);
                self.finding(error.span(), text);
            }
        }
    }

    fn signature(&self, item: &syn::ItemFn, condition: Option<&String>) -> syn::Result<String> {
        let Options {
            docs, deprecated, ..
        } = Options::of(&item.attrs, condition.map(String::as_str))?;
        let head = &self.head;
        let name = item.sig.ident.unraw().to_string();
        let mut made = format!("{head}::datatype::Function::new({name:?})");
        let mut asks = false;
        for argument in &item.sig.inputs {
            let syn::FnArg::Typed(argument) = argument else {
                return Err(syn::Error::new_spanned(argument, "it takes `self`"));
            };
            if self.injected(&argument.ty) {
                continue;
            }
            let syn::Pat::Ident(one) = &*argument.pat else {
                return Err(syn::Error::new_spanned(
                    &argument.pat,
                    "an argument has no plain name",
                ));
            };
            let one = one.ident.unraw().to_string();
            made.push_str(&format!(
                "\n        .arg::<{}>({one:?}, types)",
                self.whole(&argument.ty)?
            ));
            asks = true;
        }
        if let syn::ReturnType::Type(_, ty) = &item.sig.output {
            made.push_str(&format!("\n        .result::<{}>(types)", self.whole(ty)?));
            asks = true;
        }
        made.push_str(&said(&docs, &deprecated, head));
        let vis = match &item.vis {
            syn::Visibility::Inherited => String::new(),
            vis => format!("{} ", &self.text[range(vis)]),
        };
        let generics = &item.sig.generics;
        let (params, bounds) = if generics.params.is_empty() {
            (String::new(), String::new())
        } else {
            let bounds =
                (generics.where_clause.as_ref()).map(|all| format!(" {}", &self.text[range(all)]));
            (self.heading(generics).params, bounds.unwrap_or_default())
        };
        let unused = if asks { "" } else { "_" };
        Ok(format!(
            "\n\n{}{MARK}{vis}fn {}{params}({unused}types: &mut {head}::TypeCollection) -> {head}::datatype::Function{bounds} {{\n    {made}\n}}",
            self.cfgs(&item.attrs, condition),
            second(&name),
        ))
    }

    /// A type as a whole, without the references around it.
    fn whole(&self, ty: &Type) -> syn::Result<String> {
        match ty {
            Type::Reference(of) => self.whole(&of.elem),
            Type::Paren(of) => self.whole(&of.elem),
            Type::Group(of) => self.whole(&of.elem),
            Type::ImplTrait(_) | Type::TraitObject(_) => {
                Err(syn::Error::new_spanned(ty, "a type of it has no name"))
            }
            ty => Ok(self.written(ty)),
        }
    }

    /// Whether Tauri gives the argument, not the page.
    fn injected(&self, ty: &Type) -> bool {
        let Ty::Outside(path) = self.here.ty(ty, None) else {
            return false;
        };
        let names = ["State", "AppHandle", "Window", "Webview", "WebviewWindow"];
        path.len() > 1
            && self.crates.package(&path[0]) == Some("tauri")
            && path
                .last()
                .is_some_and(|last| names.contains(&last.as_str()))
    }

    /// The text of `ty`, with what `specta` describes as another type written as that one.
    fn written(&self, ty: &Type) -> String {
        struct Paths<'a, 's, 'e>(&'s Specta<'a, 'e>, Edits);
        impl<'ast> Visit<'ast> for Paths<'_, '_, '_> {
            fn visit_type_path(&mut self, ty: &'ast syn::TypePath) {
                match self.0.other(ty) {
                    Some((new, true)) => self.1.replace(range(ty), new),
                    Some((new, false)) => {
                        let last = ty.path.segments.last().map(|last| range(&last.ident));
                        let end = last.map_or(range(ty).end, |last| last.end);
                        self.1.replace(range(ty).start..end, new);
                        visit::visit_type_path(self, ty);
                    }
                    None => match self.0.alias(ty) {
                        Some(new) => self.1.replace(range(ty), new),
                        None => visit::visit_type_path(self, ty),
                    },
                }
            }
        }
        let mut paths = Paths(self, Edits::default());
        paths.visit_type(ty);
        let place = range(ty);
        let new = paths.1.apply_in(self.text, &place);
        new.unwrap_or_else(|| self.text[place].to_string())
    }

    /// The type that `specta` describes one of another crate as, and whether that takes the
    /// place of its arguments, too.
    fn other(&self, ty: &syn::TypePath) -> Option<(&'static str, bool)> {
        if ty.qself.is_some() {
            return None;
        }
        match self.here.names(&parts(&ty.path), None) {
            Names::Outside(path) => self.known(&path),
            _ => None,
        }
    }

    fn known(&self, path: &[String]) -> Option<(&'static str, bool)> {
        other(self.package(path.first()?)?, path.last()?)
    }

    /// An alias with a type in it that `specta` describes as another one, written out.
    fn alias(&self, ty: &syn::TypePath) -> Option<String> {
        let ty = Type::Path(ty.clone());
        let (text, new) = self.expand(&ty, None, &BTreeMap::new(), 0)?;
        new.then_some(text)
    }

    /// `ty`, written in the module `at` or else here, as it can be written here, and whether it
    /// has such a type. `given` are the arguments of the alias it is of.
    fn expand(
        &self,
        ty: &Type,
        at: Option<&Home>,
        given: &BTreeMap<String, (String, bool)>,
        depth: usize,
    ) -> Option<(String, bool)> {
        if depth > 32 {
            return None;
        }
        let again = |ty: &Type| self.expand(ty, at, given, depth + 1);
        let plain = || ty.to_token_stream().to_string();
        let all =
            |types: &mut dyn Iterator<Item = &Type>| types.map(again).collect::<Option<Vec<_>>>();
        let join = |all: &[(String, bool)]| {
            let text: Vec<&str> = all.iter().map(|(text, _)| text.as_str()).collect();
            (text.join(", "), all.iter().any(|(_, new)| *new))
        };
        let ty = match ty {
            Type::Paren(of) => return again(&of.elem),
            Type::Group(of) => return again(&of.elem),
            Type::Reference(of) => {
                let (text, new) = again(&of.elem)?;
                let life = (of.lifetime.as_ref())
                    .map(|life| format!("{} ", lasts(&life.to_string(), at, given)));
                return Some((format!("&{}{text}", life.unwrap_or_default()), new));
            }
            Type::Slice(of) => {
                return again(&of.elem).map(|(text, new)| (format!("[{text}]"), new))
            }
            Type::Array(of) => {
                let (text, new) = again(&of.elem)?;
                let len = value(of.len.to_token_stream(), at, given)?;
                return Some((format!("[{text}; {len}]"), new));
            }
            Type::Tuple(of) => {
                let (text, new) = join(&all(&mut of.elems.iter())?);
                let comma = if of.elems.len() == 1 { "," } else { "" };
                return Some((format!("({text}{comma})"), new));
            }
            Type::Path(of) if of.qself.is_none() => of,
            _ => return at.is_none().then(|| (plain(), false)),
        };
        let names = parts(&ty.path);
        let param = ty.path.get_ident().map(ToString::to_string);
        if let Some(found) = param.and_then(|one| given.get(&one)) {
            return Some(found.clone());
        }
        let last = ty.path.segments.last()?;
        let found = self.here.names(&names, at);
        let params: &[Param] = match &found {
            Names::Own(_, params) | Names::Alias(_, params, _) => params,
            _ => &[],
        };
        let lives = (params.iter()).filter(|one| matches!(one, Param::Life(_)));
        let lives = lives.count();
        // Lifetimes may be left out.
        let mut own = vec![None; lives];
        let mut arguments = Vec::new();
        match &last.arguments {
            syn::PathArguments::None => {}
            syn::PathArguments::AngleBracketed(all) => {
                for (index, one) in all.args.iter().enumerate() {
                    let constant = matches!(params.get(own.len()), Some(Param::Const(_)));
                    let new = match one {
                        syn::GenericArgument::Lifetime(one) => {
                            (lasts(&one.to_string(), at, given), false)
                        }
                        syn::GenericArgument::Type(one) if !constant => again(one)?,
                        syn::GenericArgument::Type(_) | syn::GenericArgument::Const(_) => {
                            (value(one.to_token_stream(), at, given)?, false)
                        }
                        one => (one.to_token_stream().to_string(), false),
                    };
                    match one {
                        syn::GenericArgument::Lifetime(_) if index < lives => {
                            own[index] = Some(new.clone());
                        }
                        _ => own.push(Some(new.clone())),
                    }
                    arguments.push(new);
                }
            }
            syn::PathArguments::Parenthesized(_) => return None,
        }
        // The path without the arguments.
        let path = || {
            let end = last.ident.to_string();
            let from = ty.path.segments.iter().take(ty.path.segments.len() - 1);
            let from: String = from
                .map(|part| format!("{}::", part.to_token_stream()))
                .collect();
            let lead = ty.path.leading_colon.map_or("", |_| "::");
            format!("{lead}{from}{end}")
        };
        let written = |far: Option<String>| match at {
            None => Some(path()),
            Some(_) => far,
        };
        // With the defaults of the parameters that have no argument.
        let mut given = BTreeMap::new();
        let mut defaults = Vec::new();
        if let Names::Own(key, params) | Names::Alias(key, params, _) = &found {
            for (at, param) in params.iter().enumerate() {
                let one = own.get(at).cloned().flatten().or_else(|| {
                    if let Param::Life(_) = param {
                        return Some(("'_".to_string(), false));
                    }
                    let new = match param {
                        Param::Type(_, Some(default)) => {
                            self.expand(default, Some(&key.0), &given, depth + 1)
                        }
                        _ => None,
                    };
                    defaults.push(new.clone());
                    new
                });
                let (Param::Type(name, _) | Param::Const(name) | Param::Life(name)) = param;
                given.extend(one.map(|one| (name.clone(), one)));
            }
        }
        let whole = given.len() == params.len();
        // Only where one has to be written out, and then all before it.
        let end = defaults
            .iter()
            .rposition(|one| matches!(one, Some((_, true))));
        for one in defaults.into_iter().take(end.map_or(0, |end| end + 1)) {
            arguments.push(one?);
        }
        let (list, new) = join(&arguments);
        let list = if arguments.is_empty() {
            list
        } else {
            format!("<{list}>")
        };
        let own = match found {
            Names::Outside(found) => match self.known(&found) {
                Some((text, true)) => return Some((text.to_string(), true)),
                Some((text, false)) => return Some((format!("{text}{list}"), true)),
                None => written(Some(found.join("::"))),
            },
            Names::Alias(key, _, of) => {
                let of = whole.then(|| self.expand(of, Some(&key.0), &given, depth + 1));
                let of = of.flatten();
                if let Some((text, true)) = of {
                    return Some((text, true));
                }
                written(self.here.way(&key))
            }
            Names::Own(key, _) => written(self.here.way(&key)),
            Names::Missing => Some(path()),
            Names::Unknown => written(None),
        };
        Some((own? + &list, new))
    }

    /// A `use` of `Type` or of a macro that comes by another module: `deps.toml` drops the first
    /// one, and nothing is left for this one.
    fn import(&mut self, item: &syn::ItemUse) {
        let place = range(item);
        let own = |one: &&names::Use| one.place.end == place.end;
        let Some(whole) = self.items.iter().find(own).cloned() else {
            return;
        };
        let mut leaves = Vec::new();
        for leaf in &whole.leaves {
            let far = leaf.path.len() > 1
                && !leaf.glob
                && !self.crates.crates.contains_key(&leaf.path[0]);
            let Some(found) = self.here.outside(&leaf.path).filter(|_| far) else {
                leaves.push(leaf.clone());
                continue;
            };
            let is = |package, name| self.is_of(&found, package, name);
            if is(CRATE, "Type") && !self.when.is_never() && self.named.contains(leaf.local()) {
                // The trait itself.
                leaves.push(names::Leaf {
                    path: vec![self.head.clone(), "Type".to_string()],
                    ..leaf.clone()
                });
            } else if !(is(CRATE, "Type")
                || is(CRATE, "specta")
                || self.stands && MACROS.iter().any(|name| is(TAURI, name)))
            {
                leaves.push(leaf.clone());
            }
        }
        if leaves != whole.leaves {
            deps::put(self.text, &whole, &leaves, self.edits);
            count(&mut self.out.counts, RULE, 1);
        }
    }

    /// `collect_commands!` and `collect_events!`
    fn lists(&mut self, file: &syn::File) {
        let mut far = Vec::new();
        if let Some(head) = head(self.crates, TAURI) {
            let mut modules = Modules(Vec::new());
            modules.visit_file(file);
            for names in std::iter::once(&Vec::new()).chain(&modules.0) {
                let mut kept = Vec::new();
                for name in names {
                    kept.push(self.here.enter(name));
                }
                far.extend(MACROS.iter().filter_map(|name| {
                    let name = (*name).to_string();
                    let found = self.here.outside(std::slice::from_ref(&name))?;
                    (self.is_of(&found, TAURI, &name)).then(|| (name, head.to_string()))
                }));
                for one in kept.into_iter().rev() {
                    self.here.leave(one);
                }
            }
        }
        for found in calls::of_local(self.text, file, self.crates, TAURI, &MACROS, &far) {
            let Some(group) = &found.given else { continue };
            let place = found.start..group.span_close().byte_range().end;
            let inside = group.span_open().byte_range().end..group.span_close().byte_range().start;
            let paths = Paths::parse_terminated.parse2(group.stream());
            let new = match (found.name.as_str(), paths) {
                ("collect_events", Ok(paths)) => {
                    let events = paths
                        .iter()
                        .map(|path| format!(".event::<{}>()", &self.text[range(path)]));
                    let events: String = events.collect();
                    format!("{}::Events::default(){events}", found.head)
                }
                ("collect_commands", Ok(paths)) if !self.when.is_never() => {
                    let tauri = head(self.crates, "tauri").unwrap_or("tauri");
                    let described = (paths.iter())
                        .map(|path| self.beside(path))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let unused = if described.is_empty() { "_" } else { "" };
                    let commands = format!(
                        "{}::Commands::from({tauri}::generate_handler![{}])",
                        found.head, &self.text[inside]
                    );
                    let described = format!(".described(|{unused}types| vec![{described}])");
                    match self.when.cfg().as_str() {
                        "" => commands + &described,
                        cfg => format!(
                            "{{ let commands = {commands}; {cfg} let commands = commands{described}; commands }}"
                        ),
                    }
                }
                // For R28.
                ("collect_commands", Ok(_)) => {
                    format!("{}::collect_commands![{}]", found.head, &self.text[inside])
                }
                ("collect_events" | "collect_commands", Err(_)) => {
                    let text = format!("`{}!` takes only paths here", found.name);
                    self.finding(group.span_open(), text);
                    continue;
                }
                _ => continue,
            };
            self.edits.replace(place, new);
            count(&mut self.out.counts, RULE, 1);
            self.out.needs.insert(EVENT);
        }
    }

    /// `a::f::<R>` as `a::f__specta::<R>(types)`.
    fn beside(&self, path: &syn::Path) -> String {
        let Some(last) = path.segments.last() else {
            return String::new();
        };
        let place = range(&last.ident);
        let whole = range(path);
        format!(
            "{}{}{}(types)",
            &self.text[whole.start..place.start],
            second(&last.ident.unraw().to_string()),
            &self.text[place.end..whole.end],
        )
    }
}

/// The paths of the `mod name { .. }`s of a file.
struct Modules(Vec<Vec<syn::Ident>>);

impl<'ast> Visit<'ast> for Modules {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let mut inner = Modules(Vec::new());
        visit::visit_item_mod(&mut inner, item);
        self.0.push(vec![item.ident.clone()]);
        for mut path in inner.0 {
            path.insert(0, item.ident.clone());
            self.0.push(path);
        }
    }
}

/// The paths of a derive.
fn derived(meta: &Meta) -> Option<Paths> {
    let Meta::List(list) = meta else {
        return None;
    };
    let paths = list.parse_args_with(Paths::parse_terminated);
    paths.ok().filter(|_| list.path.is_ident("derive"))
}

/// A lifetime that is written in the module `at` or else here, as it can be written here.
fn lasts(name: &str, at: Option<&Home>, given: &BTreeMap<String, (String, bool)>) -> String {
    if at.is_none() || name == "'static" {
        return name.to_string();
    }
    let found = given.get(name).map(|(text, _)| text.as_str());
    found.unwrap_or("'_").to_string()
}

/// A constant argument or a length that is written in the module `at` or else here, as it can be
/// written here: a literal, or a parameter of `given`.
fn value(
    text: TokenStream,
    at: Option<&Home>,
    given: &BTreeMap<String, (String, bool)>,
) -> Option<String> {
    let plain = text.to_string();
    if at.is_none() {
        return Some(plain);
    }
    let bare = plain.trim_matches(|ch| matches!(ch, '{' | '}' | ' '));
    if let Some((found, _)) = given.get(bare) {
        return Some(found.clone());
    }
    let number = bare.trim_start_matches(['-', ' ']);
    syn::parse_str::<Lit>(number).ok().map(|_| plain)
}

fn second(name: &str) -> String {
    format!("{name}__specta")
}

/// The condition of a `cfg_attr`, as written.
fn when_of(tokens: &TokenStream) -> Option<String> {
    let all = Punctuated::<Meta, Token![,]>::parse_terminated.parse2(tokens.clone());
    all.ok()?
        .first()
        .map(|when| when.to_token_stream().to_string())
}

/// `.docs(..)` and `.deprecated(..)`
fn said(docs: &str, deprecated: &Option<Deprecated>, head: &str) -> String {
    let mut out = String::new();
    if !docs.is_empty() {
        out.push_str(&format!(".docs({docs:?})"));
    }
    if let Some(Deprecated { note, since }) = deprecated {
        let of = format!("{head}::datatype::DeprecatedType");
        out.push_str(&match note {
            None => format!(".deprecated({of}::Deprecated)"),
            Some(note) => format!(".deprecated({of}::new({since:?}, {note:?}))"),
        });
    }
    out
}

/// A `vec!`, of which a `#[cfg]` may take a part.
fn listed(all: &[(String, String)]) -> String {
    if all.iter().all(|(cfgs, _)| cfgs.is_empty()) {
        let all: Vec<&str> = all.iter().map(|(_, text)| text.as_str()).collect();
        return format!("vec![{}]", all.join(", "));
    }
    let mut out = "{ let mut all = Vec::new(); ".to_string();
    for (cfgs, text) in all {
        out.push_str(&format!("{cfgs}all.push({text}); "));
    }
    out + "all }"
}

/// What `specta` describes the type `name` of `package` as.
fn other(package: &str, name: &str) -> Option<(&'static str, bool)> {
    let text: &[&str] = match package {
        "indexmap" => {
            return match name {
                "IndexMap" => Some(("std::collections::HashMap", false)),
                "IndexSet" => Some(("std::collections::HashSet", false)),
                _ => None,
            }
        }
        "bytesize" if name == "ByteSize" => return Some(("u64", true)),
        "bson" if name == "Decimal128" => return Some(("i128", true)),
        "chrono" => &[
            "NaiveDateTime",
            "NaiveDate",
            "NaiveTime",
            "Duration",
            "TimeDelta",
            "DateTime",
            "Date",
            "FixedOffset",
            "Utc",
            "Local",
        ],
        "uuid" => &["Uuid", "Hyphenated"],
        "ulid" => &["Ulid"],
        "url" => &["Url"],
        "rust_decimal" => &["Decimal"],
        "bigdecimal" => &["BigDecimal"],
        "ipnetwork" => &["IpNetwork", "Ipv4Network", "Ipv6Network"],
        "mac_address" => &["MacAddress"],
        "time" => &[
            "PrimitiveDateTime",
            "OffsetDateTime",
            "Date",
            "Time",
            "Duration",
            "Weekday",
        ],
        "bson" => &["ObjectId", "DateTime", "Uuid"],
        _ => return None,
    };
    text.contains(&name).then_some(("String", true))
}

#[derive(Clone, Copy, PartialEq)]
enum Place {
    Struct,
    /// `inline` and `skip` of the variant.
    Variant(bool, bool),
}

/// Writes the description of one type.
struct Write<'a, 's, 'e> {
    specta: &'s Specta<'a, 'e>,
    /// The type parameters.
    names: &'s [String],
    condition: Option<&'s str>,
}

impl Write<'_, '_, '_> {
    fn cfgs(&self, attributes: &[Attribute]) -> String {
        Specta::cfgs_of(self.specta.text, attributes)
    }

    fn head(&self) -> &str {
        &self.specta.head
    }

    fn transparent(&self, fields: &Fields) -> syn::Result<String> {
        let mut found = Vec::new();
        for field in fields {
            let options = Field::of(field, self.condition)?;
            if !options.skip {
                found.push((field, options));
            }
        }
        match found.as_slice() {
            [(field, options)] => self.ty(options.ty.as_ref().unwrap_or(&field.ty), options.inline),
            _ => Err(syn::Error::new_spanned(
                fields,
                "it is transparent and has not one field",
            )),
        }
    }

    fn fields(&self, fields: &Fields, case: Option<Case>, place: Place) -> syn::Result<String> {
        let kind = match fields {
            Fields::Unit => return Ok(format!("{}::datatype::Fields::Unit", self.head())),
            Fields::Unnamed(_) => "Unnamed",
            Fields::Named(_) => "Named",
        };
        let mut all = Vec::new();
        for field in fields {
            all.push((self.cfgs(&field.attrs), self.field(field, case, place)?));
        }
        Ok(format!(
            "{}::datatype::Fields::{kind}({})",
            self.head(),
            listed(&all)
        ))
    }

    fn field(&self, field: &syn::Field, case: Option<Case>, place: Place) -> syn::Result<String> {
        let options = Field::of(field, self.condition)?;
        let of = format!("{}::internal", self.head());
        let name = field.ident.as_ref().map(|name| name.unraw().to_string());
        let name = match (&name, options.name) {
            (None, _) => "\"\"".to_string(),
            (_, Some(name)) => name,
            (Some(name), None) => {
                format!("{:?}", case.map_or(name.clone(), |case| case.apply(name)))
            }
        };
        let ty = options.ty.as_ref().unwrap_or(&field.ty);
        let (inline, skip) = match place {
            Place::Struct => (options.inline, options.skip),
            Place::Variant(inline, skip) => (inline, skip || options.skip),
        };
        let mut out = if skip {
            format!("{of}::skipped({name})")
        } else if options.flatten && place == Place::Struct && field.ident.is_some() {
            let ty = self.specta.written(ty);
            let given = if self.names.is_empty() {
                "&[]"
            } else {
                "&given"
            };
            format!("{of}::field({name}, {of}::flatten::<{ty}>({given}, types))")
        } else {
            format!("{of}::field({name}, {})", self.ty(ty, inline)?)
        };
        for (on, call) in [
            (options.optional, ".optional()"),
            (options.flatten, ".flatten()"),
        ] {
            out.push_str(if on { call } else { "" });
        }
        out.push_str(&said(&options.docs, &options.deprecated, self.head()));
        Ok(out)
    }

    fn variant(&self, variant: &syn::Variant, case: Option<Case>) -> syn::Result<String> {
        let options = Variant::of(&variant.attrs, self.condition)?;
        let own = variant.ident.unraw().to_string();
        let name = (options.name)
            .unwrap_or_else(|| format!("{:?}", case.map_or(own.clone(), |case| case.apply(&own))));
        let place = Place::Variant(options.inline, options.skip);
        let fields = self.fields(&variant.fields, options.case, place)?;
        let mut out = format!("{}::internal::variant({name}, {fields})", self.head());
        if options.skip {
            out.push_str(".skip()");
        }
        out.push_str(&said(&options.docs, &options.deprecated, self.head()));
        Ok(out)
    }

    /// The description of a field's type: its arguments are described first, as the same type
    /// may be written with other ones.
    fn ty(&self, ty: &Type, inline: bool) -> syn::Result<String> {
        let internal = format!("{}::internal", self.head());
        let call = if inline { "inline" } else { "reference" };
        let mut given = Vec::new();
        match ty {
            Type::Paren(of) => return self.ty(&of.elem, inline),
            Type::Group(of) => return self.ty(&of.elem, inline),
            Type::Reference(of) => return self.ty(&of.elem, inline),
            Type::Ptr(of) => return self.ty(&of.elem, inline),
            Type::Tuple(of) => {
                for one in &of.elems {
                    given.push(self.ty(one, inline)?);
                }
            }
            Type::Array(syn::TypeArray { elem, .. }) | Type::Slice(syn::TypeSlice { elem, .. }) => {
                given.push(self.ty(elem, inline)?);
            }
            Type::Path(path) => {
                let parameter = path.path.get_ident().map(ToString::to_string);
                let at = self
                    .names
                    .iter()
                    .position(|name| Some(name) == parameter.as_ref());
                if let (Some(at), Some(name)) = (at, parameter) {
                    let call = if inline {
                        "inline_parameter"
                    } else {
                        "parameter"
                    };
                    return Ok(format!(
                        "{internal}::{call}::<{name}>(&given, {at}, {name:?}, types)"
                    ));
                }
                let whole = self.specta.other(path).is_some_and(|(_, whole)| whole);
                match path.path.segments.last().map(|last| &last.arguments) {
                    Some(syn::PathArguments::AngleBracketed(all)) if !whole => {
                        for one in &all.args {
                            if let syn::GenericArgument::Type(one) = one {
                                given.push(self.ty(one, false)?);
                            }
                        }
                    }
                    Some(syn::PathArguments::Parenthesized(_)) => {
                        return Err(syn::Error::new_spanned(ty, "a function is no type for it"));
                    }
                    _ => {}
                }
            }
            ty => {
                return Err(syn::Error::new_spanned(
                    ty,
                    "a type of it is not known here",
                ))
            }
        }
        let ty = self.specta.written(ty);
        if given.is_empty() && !inline {
            return Ok(format!("{internal}::of::<{ty}>(types)"));
        }
        Ok(format!(
            "{internal}::{call}::<{ty}>(vec![{}], types)",
            given.join(", ")
        ))
    }
}

/// `name`, `name = value` or `name(..)` in an attribute, as `specta` reads them.
struct Given {
    key: String,
    at: Span,
    value: Option<Value>,
}

enum Value {
    Lit(Lit),
    Path(syn::Path),
    List,
}

struct List(Vec<Given>);

impl Parse for List {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut all = Vec::new();
        while !input.is_empty() {
            let key = input.call(syn::Ident::parse_any)?;
            let value = if input.peek(syn::token::Paren) {
                let inside;
                syn::parenthesized!(inside in input);
                inside.parse::<List>()?;
                Some(Value::List)
            } else if input.peek(Token![=]) {
                input.parse::<Token![=]>()?;
                Some(if input.peek(Lit) {
                    Value::Lit(input.parse()?)
                } else {
                    Value::Path(input.parse()?)
                })
            } else {
                None
            };
            all.push(Given {
                at: key.span(),
                key: key.to_string(),
                value,
            });
            input.parse::<Option<Token![,]>>()?;
        }
        Ok(List(all))
    }
}

impl Given {
    fn text(&self) -> syn::Result<String> {
        match &self.value {
            Some(Value::Lit(Lit::Str(text))) => Ok(text.value()),
            _ => Err(syn::Error::new(
                self.at,
                format!("`{}` has no text", self.key),
            )),
        }
    }

    /// Without `true` or `false` it is there.
    fn on(&self) -> bool {
        !matches!(&self.value, Some(Value::Lit(Lit::Bool(on))) if !on.value)
    }

    fn path(&self) -> syn::Result<syn::Path> {
        match &self.value {
            Some(Value::Path(path)) => Ok(path.clone()),
            _ => Err(syn::Error::new(
                self.at,
                format!("`{}` has no path", self.key),
            )),
        }
    }

    fn case(&self) -> syn::Result<Case> {
        let name = self.text()?;
        let mut all = CASES.iter();
        let found = all.find(|(known, _)| *known == name);
        found
            .map(|(_, case)| *case)
            .ok_or_else(|| syn::Error::new(self.at, format!("`{name}` is no rule for names")))
    }
}

/// `#[deprecated]`, whose `note` is `None` when it is that alone.
struct Deprecated {
    note: Option<String>,
    since: Option<String>,
}

/// The attributes of one thing: those of `specta`, then `serde`'s.
struct Options {
    all: Vec<(bool, Given)>,
    docs: String,
    deprecated: Option<Deprecated>,
}

impl Options {
    fn of(attributes: &[Attribute], condition: Option<&str>) -> syn::Result<Options> {
        // Those under the `cfg_attr` that the derive is under, too, hold with it.
        let mut metas: Vec<Meta> = Vec::new();
        for attribute in attributes {
            if attribute.path().is_ident("cfg_attr") {
                let all =
                    attribute.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;
                let own = condition
                    .and_then(|when| when.parse::<TokenStream>().ok())
                    .zip(all.first())
                    .is_some_and(|(when, first)| {
                        when.to_string() == first.to_token_stream().to_string()
                    });
                metas.extend(all.into_iter().skip(1).filter(|_| own));
            } else {
                metas.push(attribute.meta.clone());
            }
        }
        let name = |meta: &Meta| {
            meta.path()
                .segments
                .last()
                .map(|last| last.ident.to_string())
        };
        let mut out = Options {
            all: Vec::new(),
            docs: String::new(),
            deprecated: None,
        };
        for (own, of) in [(true, "specta"), (false, "serde"), (false, "repr")] {
            for meta in metas
                .iter()
                .filter(|meta| name(meta).as_deref() == Some(of))
            {
                if let Meta::List(list) = meta {
                    let all = syn::parse2::<List>(list.tokens.clone());
                    // `repr` matters for `transparent` only.
                    let all = if of == "repr" {
                        all.or(Ok(List(Vec::new())))
                    } else {
                        all
                    }?;
                    let known = |one: &Given| of != "repr" || one.key == "transparent";
                    out.all
                        .extend(all.0.into_iter().filter(known).map(|one| (own, one)));
                }
            }
        }
        for meta in &metas {
            let text = |value: &syn::Expr| match value {
                syn::Expr::Lit(syn::ExprLit {
                    lit: Lit::Str(text),
                    ..
                }) => Ok(text.value()),
                other => Err(syn::Error::new_spanned(other, "this is no plain text")),
            };
            match (name(meta).as_deref(), meta) {
                (Some("doc"), Meta::NameValue(pair)) => {
                    if !out.docs.is_empty() {
                        out.docs.push('\n');
                    }
                    out.docs.push_str(&text(&pair.value)?);
                }
                (Some("deprecated"), _) if out.deprecated.is_none() => {
                    let (note, since) = match meta {
                        Meta::Path(_) => (None, None),
                        Meta::NameValue(pair) => (Some(text(&pair.value)?), None),
                        Meta::List(list) => {
                            let all = syn::parse2::<List>(list.tokens.clone())?.0;
                            let of = |key: &str| {
                                all.iter()
                                    .find(|one| one.key == key)
                                    .and_then(|one| one.text().ok())
                            };
                            (Some(of("note").unwrap_or_default()), of("since"))
                        }
                    };
                    out.deprecated = Some(Deprecated { note, since });
                }
                _ => {}
            }
        }
        Ok(out)
    }
}

fn unknown(own: bool, given: &Given) -> syn::Result<()> {
    if own {
        return Err(syn::Error::new(
            given.at,
            format!("`{}` is not known here", given.key),
        ));
    }
    Ok(())
}

/// A name, as an expression: `rename_from_path` gives a path.
fn renamed(name: &mut Option<String>, given: &Given) -> syn::Result<()> {
    let new = if given.key == "rename" {
        format!("{:?}", given.text()?)
    } else {
        given.path()?.to_token_stream().to_string()
    };
    name.get_or_insert(new);
    Ok(())
}

#[derive(Default)]
struct Container {
    case: Option<Case>,
    name: Option<String>,
    tag: Option<String>,
    content: Option<String>,
    untagged: bool,
    inline: bool,
    transparent: bool,
    no_bigint_checks: bool,
    remote: Option<Span>,
}

impl Container {
    fn of(all: &[(bool, Given)], is_enum: bool) -> syn::Result<Container> {
        let mut out = Container::default();
        for (own, given) in all {
            match given.key.as_str() {
                "rename_all" => {
                    let case = given.case()?;
                    out.case.get_or_insert(case);
                }
                "rename" | "rename_from_path" => renamed(&mut out.name, given)?,
                "tag" => {
                    let tag = given.text()?;
                    out.tag.get_or_insert(tag);
                }
                "content" if is_enum => {
                    let content = given.text()?;
                    out.content.get_or_insert(content);
                }
                "untagged" if is_enum => out.untagged = given.on(),
                "unstable_skip_bigint_checks" if is_enum => out.no_bigint_checks = given.on(),
                "inline" => out.inline = given.on(),
                "transparent" => out.transparent = given.on(),
                "remote" => out.remote = Some(given.at),
                // Where the crate is, and whether another way of export has it.
                "crate" | "export" => {}
                _ => unknown(*own, given)?,
            }
        }
        Ok(out)
    }

    fn repr(&self, head: &str, at: Span) -> syn::Result<String> {
        let repr = format!("{head}::datatype::EnumRepr");
        Ok(match (self.untagged, &self.tag, &self.content) {
            (false, None, None) => format!("{repr}::External"),
            (false, Some(tag), None) => format!("{repr}::Internal {{ tag: {tag:?} }}"),
            (false, Some(tag), Some(content)) => {
                format!("{repr}::Adjacent {{ tag: {tag:?}, content: {content:?} }}")
            }
            (true, None, None) => format!("{repr}::Untagged"),
            _ => {
                return Err(syn::Error::new(
                    at,
                    "`tag`, `content` and `untagged` do not fit",
                ))
            }
        })
    }
}

#[derive(Default)]
struct Field {
    name: Option<String>,
    ty: Option<Type>,
    inline: bool,
    skip: bool,
    optional: bool,
    flatten: bool,
    docs: String,
    deprecated: Option<Deprecated>,
}

impl Field {
    fn of(field: &syn::Field, condition: Option<&str>) -> syn::Result<Field> {
        let options = Options::of(&field.attrs, condition)?;
        let mut out = Field {
            docs: options.docs,
            deprecated: options.deprecated,
            ..Field::default()
        };
        for (own, given) in &options.all {
            match given.key.as_str() {
                "rename" | "rename_from_path" => renamed(&mut out.name, given)?,
                "type" => {
                    let path = given.path()?;
                    out.ty.get_or_insert(Type::Path(syn::TypePath {
                        attrs: Vec::new(),
                        qself: None,
                        path,
                    }));
                }
                "inline" => out.inline = given.on(),
                "skip" => out.skip = given.on(),
                "skip_serializing" | "skip_deserializing" => out.skip = true,
                "skip_serializing_if" => out.optional = given.text()? == "Option::is_none",
                "optional" | "default" => out.optional = given.on(),
                "flatten" => out.flatten = given.on(),
                _ => unknown(*own, given)?,
            }
        }
        Ok(out)
    }
}

#[derive(Default)]
struct Variant {
    case: Option<Case>,
    name: Option<String>,
    skip: bool,
    inline: bool,
    docs: String,
    deprecated: Option<Deprecated>,
}

impl Variant {
    fn of(attributes: &[Attribute], condition: Option<&str>) -> syn::Result<Variant> {
        let options = Options::of(attributes, condition)?;
        let mut out = Variant {
            docs: options.docs,
            deprecated: options.deprecated,
            ..Variant::default()
        };
        for (own, given) in &options.all {
            match given.key.as_str() {
                "rename_all" => {
                    let case = given.case()?;
                    out.case.get_or_insert(case);
                }
                "rename" => renamed(&mut out.name, given)?,
                "skip" => out.skip = given.on(),
                "skip_serializing" | "skip_deserializing" => out.skip = true,
                "inline" => out.inline = given.on(),
                _ => unknown(*own, given)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Case {
    Lower,
    Upper,
    Pascal,
    Camel,
    Snake,
    ScreamingSnake,
    Kebab,
    ScreamingKebab,
}

const CASES: [(&str, Case); 8] = [
    ("lowercase", Case::Lower),
    ("UPPERCASE", Case::Upper),
    ("PascalCase", Case::Pascal),
    ("camelCase", Case::Camel),
    ("snake_case", Case::Snake),
    ("SCREAMING_SNAKE_CASE", Case::ScreamingSnake),
    ("kebab-case", Case::Kebab),
    ("SCREAMING-KEBAB-CASE", Case::ScreamingKebab),
];

impl Case {
    fn apply(self, name: &str) -> String {
        match self {
            Case::Lower => name.to_lowercase(),
            Case::Upper => name.to_uppercase(),
            Case::Pascal => joined(name, true),
            Case::Camel => joined(name, false),
            Case::Snake => apart(name, '_'),
            Case::ScreamingSnake => apart(name, '_').to_ascii_uppercase(),
            Case::Kebab => apart(name, '-'),
            Case::ScreamingKebab => apart(name, '-').to_uppercase(),
        }
    }
}

/// `name` in camel case, as `Inflector` 0.11 has it: what follows a digit is a new word, and
/// serde may name it differently.
fn joined(name: &str, mut new: bool) -> String {
    let mut out = String::new();
    // Not changed by the first letter of a word.
    let mut last = ' ';
    for ch in name
        .trim_end_matches(|ch: char| !ch.is_alphanumeric())
        .chars()
    {
        if !ch.is_alphanumeric() {
            new |= !out.is_empty();
        } else if ch.is_numeric() {
            new = true;
            out.push(ch);
        } else if new || last.is_lowercase() && ch.is_uppercase() {
            new = false;
            out.push(ch.to_ascii_uppercase());
        } else {
            last = ch;
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

/// `name` in small letters with `mark` between the words, as `Inflector` has it: a digit is a
/// capital letter to it.
fn apart(name: &str, mark: char) -> String {
    let mut out = String::new();
    let mut first = true;
    let all: Vec<char> = name.chars().collect();
    let small = |at: usize| all.get(at).is_some_and(|ch| ch.is_lowercase());
    // It takes the number of a byte for that of a letter.
    for (at, ch) in name
        .trim_end_matches(|ch: char| !ch.is_alphanumeric())
        .char_indices()
    {
        if !ch.is_alphanumeric() {
            if !first {
                out.push(mark);
            }
            first = true;
            continue;
        }
        if !first && ch == ch.to_ascii_uppercase() && (small(at + 1) || small(at - 1)) {
            out.push(mark);
        }
        first = false;
        out.push(ch.to_ascii_lowercase());
    }
    out
}

/// The name of an event: `heck`'s kebab case of the type's.
fn kebab(name: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for part in name.split(|ch: char| !ch.is_alphanumeric()) {
        let all: Vec<char> = part.chars().collect();
        // Whether the last letter of this word was a small one, or a capital.
        let mut last = None;
        let mut start = 0;
        for (at, ch) in all.iter().enumerate() {
            let Some(next) = all.get(at + 1) else {
                words.push(all[start..].iter().collect());
                break;
            };
            let kind = match (ch.is_lowercase(), ch.is_uppercase()) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => last,
            };
            let end = if kind == Some(true) && next.is_uppercase() {
                at + 1
            } else if last == Some(false) && ch.is_uppercase() && next.is_lowercase() {
                at
            } else {
                last = kind;
                continue;
            };
            words.push(all[start..end].iter().collect());
            (start, last) = (end, None);
        }
    }
    words.join("-").to_lowercase()
}

impl<'ast> Visit<'ast> for Specta<'_, '_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let kept = self.here.enter(&item.ident);
        let outer = self.module.len();
        self.module.push_str(&format!("::{}", item.ident.unraw()));
        visit::visit_item_mod(self, item);
        self.module.truncate(outer);
        self.here.leave(kept);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.import(item);
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.item(&item.clone().into());
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        self.item(&item.clone().into());
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        let outer = self.here.generics(&item.sig.generics);
        self.function(item);
        visit::visit_item_fn(self, item);
        self.here.params = outer;
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.here.block(block);
        visit::visit_block(self, block);
        self.here.blocks.pop();
    }

    /// `builder.typ::<A>()`, which asks for the description of `A`.
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if !self.stands || self.when.always {
            return visit::visit_expr_method_call(self, call);
        }
        let mut given = Vec::new();
        let mut at = call;
        let mut before = None;
        while let ("typ" | "ty", Some(of), true) = (
            at.method.to_string().as_str(),
            &at.turbofish,
            at.args.is_empty(),
        ) {
            given.push(&self.text[range(of)]);
            before = Some(&*at.receiver);
            match &*at.receiver {
                syn::Expr::MethodCall(next) => at = next,
                _ => break,
            }
        }
        let Some(before) = before else {
            return visit::visit_expr_method_call(self, call);
        };
        given.reverse();
        count(&mut self.out.counts, RULE, given.len());
        let (whole, inside) = (range(call), range(before));
        if self.when.is_never() {
            self.edits.replace(inside.end..whole.end, "");
        } else {
            self.edits.before(whole.start, "({ let typed = ");
            let types: String = given.iter().map(|of| format!(".typ{of}()")).collect();
            let text = format!("; {} let typed = typed{types}; typed }})", self.when.cfg());
            self.edits.replace(inside.end..whole.end, text);
        }
        self.visit_expr(before);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{gates, kebab, when, Case, When};
    use crate::names::Crate;
    use crate::rules::rewrite;

    fn crates(described: When) -> Crate {
        let mut crates = Crate {
            described,
            ..Crate::default()
        };
        for (head, package) in [
            ("specta", "specta"),
            ("specta_typescript", "specta-typescript"),
            ("tauri_specta", "tauri-specta"),
            ("tauri", "tauri"),
        ] {
            crates.crates.insert(head.into(), package.into());
            crates.standing.insert(package.into());
        }
        crates
    }

    fn always() -> When {
        When {
            always: true,
            cfgs: BTreeSet::new(),
        }
    }

    #[track_caller]
    fn new(old: &str, described: When) -> String {
        let out = rewrite(old, &crates(described));
        let out = out.expect("Rust").expect("Rust");
        out.text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn who_writes_typescript() {
        let of = |text: &str| {
            let file = syn::parse_file(text).expect("Rust");
            when(text, &file, &crates(When::default()))
        };
        let never = "use specta::Type; use specta_typescript::Typescript;\n\
                     #[derive(Type)] struct A; #[specta::specta] fn f() {}";
        assert!(of(never).is_never());
        assert!(of("fn f() { specta_typescript::Typescript::default(); }").always);
        assert!(of("use specta::Type; fn f<T: Type>() {}").always);
        for (cfg, below) in [
            ("test", ""),
            ("debug_assertions", "#[cfg(debug_assertions)]"),
            ("any(test, debug_assertions)", ""),
            (
                "all(debug_assertions, not(target_os = \"android\"))",
                "#[cfg(debug_assertions)]",
            ),
            ("all(feature = \"a\", any(test, all(test, unix)))", ""),
        ] {
            let found = of(&format!(
                "fn f() {{ #[cfg({cfg})] b.export(specta_typescript::Typescript::new(), 1).unwrap(); }}"
            ));
            assert_eq!(found.cfg(), format!("#[cfg({cfg})]"));
            assert_eq!(found.below().cfg(), below, "{cfg}");
            let found = of(&format!(
                "#[cfg({cfg})] mod a {{ use specta_typescript::Typescript; fn f() {{ Typescript::new(); }} }}"
            ));
            assert_eq!(found.cfg(), format!("#[cfg({cfg})]"));
        }
        for cfg in [
            "not(debug_assertions)",
            "any(debug_assertions, unix)",
            "unix",
            "any()",
        ] {
            assert!(
                of(&format!(
                    "#[cfg({cfg})] fn f() {{ specta_typescript::Typescript::new(); }}"
                ))
                .always,
                "{cfg}"
            );
        }
    }

    #[test]
    fn a_module_s_file_has_the_condition_of_its_declaration() {
        let text =
            "#[cfg(all(debug_assertions, unix))] mod a; mod b { #[cfg(test)] mod c; } mod d;";
        let file = syn::parse_file(text).expect("Rust");
        let name = |all: &[&str]| all.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            gates(text, &file, &name(&["z"])),
            [
                (name(&["z", "a"]), "all(debug_assertions, unix)".to_string()),
                (name(&["z", "b", "c"]), "test".to_string()),
            ]
        );
    }

    #[test]
    fn a_projection_is_no_operator() {
        let text = new(
            "#[derive(specta::Type)] struct A { a: <u8 as Tr>::Out }",
            always(),
        );
        assert!(text.contains("of::<<u8 as Tr>::Out>(types)"), "{text}");
    }

    #[test]
    fn a_condition_of_the_derive_is_that_of_the_impls() {
        let text = new(
            "#[cfg_attr(feature = \"ts\", derive(specta::Type), specta(rename = \"B\"))] struct A { a: u8 }",
            always(),
        );
        assert!(
            text.starts_with("struct A { a: u8 } #[cfg(feature = \"ts\")] impl specta::Type for A"),
            "{text}"
        );
        assert!(text.contains("Named::new(\"B\", "), "{text}");
        let text = new(
            "#[cfg_attr(feature = \"ts\", derive(specta::Type))] struct A;",
            When::default(),
        );
        assert_eq!(text, "struct A;");
    }

    #[test]
    fn names_are_those_of_the_crate() {
        for (case, name, wanted) in [
            (Case::Camel, "x2_y", "x2Y"),
            (Case::Camel, "HTTPServer", "httpserver"),
            (Case::Snake, "Step2", "step_2"),
            (Case::Kebab, "HTTPServer", "http-server"),
            (Case::Pascal, "one_two", "OneTwo"),
        ] {
            assert_eq!(case.apply(name), wanted, "{name}");
        }
        assert_eq!(kebab("HTTPDone2Go"), "http-done2-go");
        assert_eq!(kebab("SomethingHappened"), "something-happened");
    }
}
