//! What a call's name stands for: a function of the project, or one from outside. The
//! modules, `use` lines, types and methods of the project are in the table. What it does
//! not have, or has twice, is `Unknown`: an item inside a function is only partly in it,
//! and what a macro makes is not.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::visit::{self, Visit};
use syn::{Expr, Type};

use crate::behaviour::bare;
use crate::consts::{plain, Place};
use crate::names::{self, Leaf};
use crate::tokios;

/// A type or trait: its module and its name there.
pub type Key = (Place, String);

/// `self`, `&self` and `&mut self`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Own {
    Value,
    Shared,
    Changed,
}

/// How the function takes `self`.
pub fn own(signature: &syn::Signature) -> Option<Own> {
    let Some(syn::FnArg::Receiver(own)) = signature.inputs.first() else {
        return None;
    };
    let changes = match &own.kind {
        syn::ReceiverKind::Reference(_, _, changes) => changes.is_some(),
        syn::ReceiverKind::Typed(_, ty) => match &**ty {
            Type::Reference(ty) => ty.mutability.is_some(),
            _ => return Some(Own::Value),
        },
        _ => return Some(Own::Value),
    };
    Some(if changes { Own::Changed } else { Own::Shared })
}

#[derive(Clone)]
pub struct Function {
    /// Whether it is `async`; `None` when `cfg` picks between two that differ.
    pub waits: Option<bool>,
    /// Whether `cfg` on it, or on what it is in, may take this method away.
    picked: bool,
    pub output: Option<Type>,
    pub at: Place,
    /// The type or trait it is a method of.
    pub owner: Option<Key>,
    /// Whether a bound of it is `Fn(..) -> F` for a type parameter or a future `F`.
    pub takes_makers: bool,
    /// For each argument after `self`, what its bound `Fn(..)` gives it.
    asks: Vec<Vec<Type>>,
    /// Which arguments after `self` are futures, and whether those are `'static`.
    pub futures: Vec<Option<bool>>,
    /// How it takes `self`; `None` if it does not, or if two that may be meant differ.
    pub own: Option<Own>,
    /// Its type parameters, and those of its `impl`.
    params: BTreeSet<String>,
}

/// What a call calls.
#[derive(Clone)]
pub enum Called {
    Own(Rc<Function>),
    /// A path from the name of a crate on.
    Outside(Vec<String>),
    Unknown,
}

/// The type of a value, without references, `Arc`, `Rc` and `Box`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    Own(Key),
    Outside(Vec<String>),
    Unknown,
}

/// A parameter, and the default of a type.
pub enum Param {
    /// `'a`
    Life(String),
    Type(String, Option<Box<Type>>),
    /// shiba has no default for one.
    Const(String),
}

/// What the path of a type leads to.
pub enum Names<'a> {
    Outside(Vec<String>),
    /// With its parameters.
    Own(Key, &'a [Param]),
    /// Its parameters and what it stands for, as written where it is.
    Alias(Key, &'a [Param], &'a Type),
    Unknown,
    /// Nothing has the name, as with `u8` and `Vec`.
    Missing,
}

/// What a path leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Full {
    Module(Place),
    Item(Key),
    /// `T::name`
    Member(Key, String),
    Outside(Vec<String>),
    /// More than one thing, or a thing the table does not have.
    Unknown,
    /// Nothing has the name.
    Missing,
}

/// Rust has a function and a type of one name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Want {
    Value,
    Type,
    /// A macro, a derive or an attribute: only `use` lines tell of one.
    Macro,
}

#[derive(Default)]
struct Kept {
    fields: BTreeMap<String, Type>,
    params: BTreeSet<String>,
    alias: Option<Type>,
    /// The first type parameter.
    first: Option<String>,
    /// All of them.
    order: Vec<Param>,
}

struct Import {
    leaf: Leaf,
    public: bool,
    /// Whether `cfg` may take it away.
    picked: bool,
}

/// The names of a module or a block.
#[derive(Default)]
pub struct Module {
    functions: BTreeMap<String, Rc<Function>>,
    types: BTreeMap<String, Kept>,
    /// Constants, and the modules of a block.
    others: BTreeSet<String>,
    /// Its own modules.
    modules: BTreeSet<String>,
    uses: Vec<Import>,
    /// What `cfg` may take away, so that a glob or an outer name counts.
    picked: BTreeSet<(Want, String)>,
    /// What is not `pub`.
    private: BTreeSet<(Want, String)>,
}

struct Impl {
    at: Place,
    ty: Type,
    params: BTreeSet<String>,
    of: Option<Vec<String>>,
    methods: Vec<(String, Function)>,
}

#[derive(Default)]
struct Members {
    own: BTreeMap<String, Rc<Function>>,
    /// From the `impl`s of traits.
    given: BTreeMap<String, Rc<Function>>,
    traits: Vec<Key>,
    /// The methods that a reference or a pointer to it has of its own.
    pointer: BTreeSet<String>,
}

/// The members of each type and trait, and the methods that any type may have.
type AllMembers = (HashMap<Key, Members>, BTreeSet<String>);

/// A module, a name there, what is wanted, whether a path starts with it, and whether
/// private names count.
type Asked = (Place, String, Want, bool, bool);

#[derive(Default)]
pub struct Calls {
    modules: HashMap<Place, Module>,
    impls: Vec<Impl>,
    /// The modules whose own files have a `cfg`.
    away: HashSet<Place>,
    /// By crate root, the root each other crate of the project has.
    externs: HashMap<usize, BTreeMap<String, usize>>,
    /// The names of the crates from outside.
    heads: BTreeSet<String>,
    /// The methods of the `impl`s inside functions and of macros.
    loose: BTreeSet<String>,
    inner: BTreeSet<String>,
    members: RefCell<Option<Rc<AllMembers>>>,
    known: RefCell<HashMap<Asked, Full>>,
    /// The lookups under way, so that globs in a circle end.
    busy: RefCell<Vec<(Place, String, Want)>>,
    steps: Cell<usize>,
}

fn params(generics: &syn::Generics) -> BTreeSet<String> {
    (generics.type_params())
        .map(|param| plain(&param.ident))
        .collect()
}

fn ordered(generics: &syn::Generics) -> Vec<Param> {
    (generics.params.iter())
        .map(|param| match param {
            syn::GenericParam::Type(param) => {
                let default = param.default.as_ref().map(|(_, ty)| Box::new(ty.clone()));
                Param::Type(plain(&param.ident), default)
            }
            syn::GenericParam::Const(param) => Param::Const(plain(&param.ident)),
            syn::GenericParam::Lifetime(param) => Param::Life(param.lifetime.to_string()),
        })
        .collect()
}

fn is_future(bound: &syn::TypeParamBound) -> bool {
    matches!(bound, syn::TypeParamBound::Trait(bound)
        if bound.path.segments.last().is_some_and(|last| last.ident == "Future"))
}

fn takes_makers(signature: &syn::Signature) -> bool {
    struct Makers<'a>(&'a BTreeSet<String>, bool);
    impl<'ast> Visit<'ast> for Makers<'_> {
        fn visit_parenthesized_generic_arguments(
            &mut self,
            given: &'ast syn::ParenthesizedGenericArguments,
        ) {
            if let syn::ReturnType::Type(_, ty) = &given.output {
                let future = ty.to_token_stream().to_string().contains("Future");
                self.1 |= future || is_any(ty, self.0);
            }
        }
    }
    let params = waiting(&signature.generics).into_keys().collect();
    let mut found = Makers(&params, false);
    found.visit_signature(signature);
    found.1
}

/// The type parameters that are futures, and whether each is `'static`.
fn waiting(generics: &syn::Generics) -> BTreeMap<String, bool> {
    (generics.type_params())
        .filter_map(|param| {
            let rules = generics.where_clause.iter();
            let rules = rules
                .flat_map(|rules| &rules.predicates)
                .filter_map(|rule| match rule {
                    syn::WherePredicate::Type(rule) => match &rule.bounded_ty {
                        Type::Path(ty) if ty.path.is_ident(&param.ident) => Some(&rule.bounds),
                        _ => None,
                    },
                    _ => None,
                });
            let bounds: Vec<_> = param.bounds.iter().chain(rules.flatten()).collect();
            (bounds.iter().any(|bound| is_future(bound)))
                .then(|| (plain(&param.ident), bounds.into_iter().any(is_static)))
        })
        .collect()
}

fn is_static(bound: &syn::TypeParamBound) -> bool {
    matches!(bound, syn::TypeParamBound::Lifetime(of) if of.ident == "static")
}

fn futures(signature: &syn::Signature) -> Vec<Option<bool>> {
    let params = waiting(&signature.generics);
    (signature.inputs.iter())
        .filter_map(|input| match input {
            syn::FnArg::Typed(input) => Some(&*input.ty),
            syn::FnArg::Receiver(_) => None,
        })
        .map(|ty| match ty {
            Type::ImplTrait(ty) => {
                (ty.bounds.iter().any(is_future)).then(|| ty.bounds.iter().any(is_static))
            }
            Type::Path(ty) => params.get(&plain(ty.path.get_ident()?)).copied(),
            _ => None,
        })
        .collect()
}

/// The types in the `Fn(..)` bound of each argument after `self`: none if it has no such bound.
fn asks(signature: &syn::Signature) -> Vec<Vec<Type>> {
    let given = |bounds: Vec<&syn::TypeParamBound>| {
        bounds.into_iter().find_map(|bound| {
            let syn::TypeParamBound::Trait(bound) = bound else {
                return None;
            };
            match &bound.path.segments.last()?.arguments {
                syn::PathArguments::Parenthesized(given) => Some(
                    given
                        .inputs
                        .iter()
                        .map(|arg| arg.ty.clone())
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            }
        })
    };
    let of_param = |name: &syn::Ident| {
        let rules = signature.generics.where_clause.iter();
        let rules = rules
            .flat_map(|rules| &rules.predicates)
            .filter_map(|rule| match rule {
                syn::WherePredicate::Type(rule) => match &rule.bounded_ty {
                    Type::Path(ty) if ty.path.is_ident(name) => Some(&rule.bounds),
                    _ => None,
                },
                _ => None,
            })
            .flatten();
        let mut params = signature.generics.type_params();
        let own = params.find(|param| param.ident == *name);
        own.and_then(|param| given(param.bounds.iter().chain(rules).collect()))
    };
    (signature.inputs.iter())
        .filter_map(|input| match input {
            syn::FnArg::Typed(input) => Some(&*input.ty),
            syn::FnArg::Receiver(_) => None,
        })
        .map(|ty| match ty {
            Type::ImplTrait(ty) => given(ty.bounds.iter().collect()),
            Type::Path(ty) => ty.path.get_ident().and_then(of_param),
            _ => None,
        })
        .map(Option::unwrap_or_default)
        .collect()
}

fn function(signature: &syn::Signature, at: &Place, outer: &BTreeSet<String>) -> Function {
    Function {
        waits: Some(signature.asyncness.is_some()),
        picked: false,
        output: match &signature.output {
            syn::ReturnType::Type(_, ty) => Some((**ty).clone()),
            syn::ReturnType::Default => None,
        },
        at: at.clone(),
        owner: None,
        takes_makers: takes_makers(signature),
        asks: asks(signature),
        futures: futures(signature),
        own: own(signature),
        params: &params(&signature.generics) | outer,
    }
}

/// Add `new`; two that differ give one that is neither.
fn put(all: &mut BTreeMap<String, Rc<Function>>, name: String, mut new: Function) {
    if let Some(old) = all.get(&name) {
        new.picked |= old.picked;
        if old.waits != new.waits {
            new.waits = None;
        }
        let text = |of: &Function| of.output.to_token_stream().to_string();
        if text(old) != text(&new) {
            new.output = None;
        }
    }
    all.insert(name, Rc::new(new));
}

/// Whether `cfg` picks what has `attrs`: another of the name may be the real one.
pub fn picked(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| attr.path().is_ident("cfg"))
}

/// Add `new`; `_`, which is no known type, where two differ.
fn put_type(all: &mut BTreeMap<String, Kept>, name: String, mut new: Kept) {
    let text = |ty: &Type| ty.to_token_stream().to_string();
    if let Some(old) = all.remove(&name) {
        new.alias = match (old.alias, new.alias) {
            (Some(old), Some(new)) if text(&old) == text(&new) => Some(new),
            (None, None) => None,
            _ => Some(syn::parse_quote!(_)),
        };
        new.params.extend(old.params);
        new.first = new.first.filter(|first| old.first.as_ref() == Some(first));
        for (name, ty) in old.fields {
            put_field(&mut new.fields, name, ty);
        }
    }
    all.insert(name, new);
}

fn put_field(all: &mut BTreeMap<String, Type>, name: String, mut ty: Type) {
    let text = |ty: &Type| ty.to_token_stream().to_string();
    if all.get(&name).is_some_and(|old| text(old) != text(&ty)) {
        ty = syn::parse_quote!(_);
    }
    all.insert(name, ty);
}

fn parts(path: &syn::Path) -> Vec<String> {
    path.segments
        .iter()
        .map(|part| plain(&part.ident))
        .collect()
}

type Seen<'a> = (
    &'a [syn::Attribute],
    &'a syn::Visibility,
    Want,
    &'a syn::Ident,
);

fn seen(item: &syn::Item) -> Option<Seen<'_>> {
    Some(match item {
        syn::Item::Fn(item) => (&item.attrs, &item.vis, Want::Value, &item.sig.ident),
        syn::Item::Const(item) => (&item.attrs, &item.vis, Want::Value, &item.ident),
        syn::Item::Static(item) => (&item.attrs, &item.vis, Want::Value, &item.ident),
        syn::Item::Mod(item) => (&item.attrs, &item.vis, Want::Type, &item.ident),
        syn::Item::Struct(item) => (&item.attrs, &item.vis, Want::Type, &item.ident),
        syn::Item::Type(item) => (&item.attrs, &item.vis, Want::Type, &item.ident),
        syn::Item::Enum(item) => (&item.attrs, &item.vis, Want::Type, &item.ident),
        syn::Item::Union(item) => (&item.attrs, &item.vis, Want::Type, &item.ident),
        syn::Item::Trait(item) => (&item.attrs, &item.vis, Want::Type, &item.ident),
        _ => return None,
    })
}

/// The methods the table does not hold: of `impl`s inside functions, and of macros.
struct Loose<'a> {
    loose: &'a mut BTreeSet<String>,
    /// Those of types that are inside a function too: no other type has them.
    inner: &'a mut BTreeSet<String>,
    /// The types of each block around.
    blocks: Vec<BTreeSet<String>>,
}

impl Loose<'_> {
    fn tokens(&mut self, tokens: TokenStream) {
        let mut function = false;
        for token in tokens {
            match token {
                TokenTree::Group(group) => self.tokens(group.stream()),
                TokenTree::Ident(name) if function => {
                    self.loose.insert(plain(&name));
                    function = false;
                }
                TokenTree::Ident(name) => function = name == "fn",
                _ => function = false,
            }
        }
    }
}

impl<'ast> Visit<'ast> for Loose<'_> {
    fn visit_block(&mut self, block: &'ast syn::Block) {
        let types = block.stmts.iter().filter_map(|stmt| match stmt {
            syn::Stmt::Item(syn::Item::Struct(item)) => Some(plain(&item.ident)),
            syn::Stmt::Item(syn::Item::Enum(item)) => Some(plain(&item.ident)),
            _ => None,
        });
        self.blocks.push(types.collect());
        visit::visit_block(self, block);
        self.blocks.pop();
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if !self.blocks.is_empty() {
            let inner = matches!(&*item.self_ty, Type::Path(ty)
                if ty.path.segments.len() == 1
                    && self.blocks.iter().any(|all| all.contains(&plain(&ty.path.segments[0].ident))));
            let to = if inner {
                &mut *self.inner
            } else {
                &mut *self.loose
            };
            to.extend(item.items.iter().filter_map(|item| match item {
                syn::ImplItem::Fn(item) => Some(plain(&item.sig.ident)),
                _ => None,
            }));
        }
        visit::visit_item_impl(self, item);
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        self.tokens(item.mac.tokens.clone());
    }
}

/// The items of a module or a block, without what is inside them.
pub fn gather<'a>(items: impl Iterator<Item = &'a syn::Item>, at: &Place, block: bool) -> Module {
    let mut found = Module::default();
    let none = BTreeSet::new();
    for item in items {
        let mut kept = Kept::default();
        if let Some((attrs, vis, want, name)) = seen(item) {
            if matches!(vis, syn::Visibility::Inherited) {
                found.private.insert((want, plain(name)));
            }
            if picked(attrs) {
                found.picked.insert((want, plain(name)));
            }
        }
        let name = match item {
            syn::Item::Fn(item) => {
                let name = plain(&item.sig.ident);
                put(&mut found.functions, name, function(&item.sig, at, &none));
                continue;
            }
            syn::Item::Use(item) => {
                let mut leaves = Vec::new();
                names::flatten(&item.tree, &mut Vec::new(), &mut leaves);
                let public = !matches!(item.vis, syn::Visibility::Inherited);
                let picked = picked(&item.attrs);
                let leaves = leaves.into_iter().map(|leaf| Import {
                    leaf,
                    public,
                    picked,
                });
                found.uses.extend(leaves);
                continue;
            }
            syn::Item::Const(item) => {
                found.others.insert(plain(&item.ident));
                continue;
            }
            syn::Item::Static(item) => {
                found.others.insert(plain(&item.ident));
                continue;
            }
            syn::Item::Mod(item) => {
                if block {
                    found.others.insert(plain(&item.ident));
                }
                found.modules.insert(plain(&item.ident));
                continue;
            }
            syn::Item::Struct(item) => {
                kept.params = params(&item.generics);
                kept.order = ordered(&item.generics);
                for (at, field) in item.fields.iter().enumerate() {
                    let name = (field.ident.as_ref()).map_or_else(|| at.to_string(), plain);
                    put_field(&mut kept.fields, name, field.ty.clone());
                }
                &item.ident
            }
            syn::Item::Type(item) => {
                kept.alias = Some((*item.ty).clone());
                kept.first = (item.generics.type_params().next()).map(|first| plain(&first.ident));
                kept.params = params(&item.generics);
                kept.order = ordered(&item.generics);
                &item.ident
            }
            syn::Item::Enum(item) => {
                kept.order = ordered(&item.generics);
                &item.ident
            }
            syn::Item::Union(item) => &item.ident,
            syn::Item::Trait(item) => &item.ident,
            _ => continue,
        };
        put_type(&mut found.types, plain(name), kept);
    }
    found
}

/// Whether the glob may bring in a function: not the variants of an enum, nor the traits
/// a `prelude` is for.
fn has_functions(path: &[String]) -> bool {
    path.last()
        .is_some_and(|last| last != "prelude" && !last.starts_with(char::is_uppercase))
}

/// Whether the glob of a prelude is known to bring in the type `name`.
fn in_prelude(path: &[String], name: &str) -> bool {
    let [head, last] = path else { return false };
    let names: &[&str] = match head.as_str() {
        "chrono" => &[
            "Date",
            "DateTime",
            "FixedOffset",
            "Local",
            "NaiveDate",
            "NaiveDateTime",
            "NaiveTime",
            "Utc",
        ],
        "rust_decimal" => &["Decimal"],
        _ => return false,
    };
    last == "prelude" && names.contains(&name)
}

fn joined(mut path: Vec<String>, name: &str) -> Vec<String> {
    path.push(name.to_string());
    path
}

/// Whether `ty` is a reference or a pointer to another.
fn points(ty: &Type) -> bool {
    match ty {
        Type::Reference(_) => true,
        Type::Paren(ty) => points(&ty.elem),
        Type::Group(ty) => points(&ty.elem),
        Type::Path(path) => {
            let last = path.path.segments.last();
            last.is_some_and(|last| is_pointer(last) && first_type(last).is_some())
        }
        _ => false,
    }
}

fn is_pointer(part: &syn::PathSegment) -> bool {
    ["Arc", "Rc", "Box"].iter().any(|name| part.ident == name)
}

/// Whether `ty`, or what it points to, is one of `params`.
fn is_any(ty: &Type, params: &BTreeSet<String>) -> bool {
    match ty {
        Type::Reference(ty) => is_any(&ty.elem, params),
        Type::Path(path) => match path.path.segments.last() {
            Some(last) if is_pointer(last) => first_type(last).is_some_and(|ty| is_any(ty, params)),
            _ => (path.path.get_ident()).is_some_and(|name| params.contains(&plain(name))),
        },
        _ => false,
    }
}

/// The one thing in `all`; `Missing` for none.
fn only(mut all: Vec<Full>) -> Full {
    all.retain(|found| *found != Full::Missing);
    match all.split_first() {
        None => Full::Missing,
        Some((first, rest)) if rest.iter().all(|other| other == first) => first.clone(),
        Some(_) => Full::Unknown,
    }
}

impl fmt::Debug for Calls {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Calls").finish_non_exhaustive()
    }
}

impl Calls {
    pub fn add(&mut self, items: &[syn::Item], at: &Place) {
        // The same module twice, for two systems: `cfg` picks.
        let mut module = gather(items.iter(), at, false);
        if let Some(mut old) = self.modules.remove(at) {
            // Each may have a name that the other gets by a glob.
            for one in [&mut module, &mut old] {
                let names = one.functions.keys().map(|name| (Want::Value, name));
                let types = one.types.keys().chain(&one.modules);
                let names = names.chain(types.map(|name| (Want::Type, name)));
                let names: Vec<_> = names.map(|(want, name)| (want, name.clone())).collect();
                one.picked.extend(names);
                one.uses.iter_mut().for_each(|import| import.picked = true);
            }
            for (name, function) in old.functions {
                put(&mut module.functions, name, (*function).clone());
            }
            for (name, kept) in old.types {
                put_type(&mut module.types, name, kept);
            }
            module.others.extend(old.others);
            module.modules.extend(old.modules);
            module.uses.extend(old.uses);
            module.private.extend(old.private);
            module.picked.extend(old.picked);
        }
        self.modules.insert(at.clone(), module);
        for item in items {
            if !matches!(item, syn::Item::Mod(_)) {
                Loose {
                    loose: &mut self.loose,
                    inner: &mut self.inner,
                    blocks: Vec::new(),
                }
                .visit_item(item);
            }
            match item {
                syn::Item::Mod(syn::ItemMod {
                    ident,
                    content: Some((_, items)),
                    ..
                }) => {
                    let inner = (at.0, joined(at.1.clone(), &plain(ident)));
                    self.add(items, &inner);
                }
                syn::Item::Impl(item) => {
                    let outer = params(&item.generics);
                    let methods = (item.items.iter())
                        .filter_map(|inner| match inner {
                            syn::ImplItem::Fn(inner) => Some((
                                plain(&inner.sig.ident),
                                Function {
                                    picked: picked(&item.attrs) || picked(&inner.attrs),
                                    ..function(&inner.sig, at, &outer)
                                },
                            )),
                            _ => None,
                        })
                        .collect();
                    self.impls.push(Impl {
                        at: at.clone(),
                        ty: (*item.self_ty).clone(),
                        params: outer,
                        of: item.trait_.as_ref().map(|(path, _)| parts(path)),
                        methods,
                    });
                }
                syn::Item::Trait(item) => {
                    let outer = params(&item.generics);
                    let methods = (item.items.iter())
                        .filter_map(|inner| match inner {
                            syn::TraitItem::Fn(inner) => Some((
                                plain(&inner.sig.ident),
                                Function {
                                    picked: picked(&item.attrs) || picked(&inner.attrs),
                                    ..function(&inner.sig, at, &outer)
                                },
                            )),
                            _ => None,
                        })
                        .collect();
                    let name = &item.ident;
                    self.impls.push(Impl {
                        at: at.clone(),
                        ty: syn::parse_quote!(#name),
                        params: BTreeSet::new(),
                        of: None,
                        methods,
                    });
                }
                _ => {}
            }
        }
    }

    /// Say that `cfg` may take the module `at` away: its own file says so.
    pub fn leave_out(&mut self, at: &Place) {
        self.away.insert(at.clone());
    }

    /// Whether `cfg` may take the module `at` away, or one around it.
    fn is_picked(&self, at: &Place) -> bool {
        (0..at.1.len()).any(|end| {
            let outer = (at.0, at.1[..end].to_vec());
            let name = (Want::Type, at.1[end].clone());
            let inner = (at.0, at.1[..=end].to_vec());
            self.away.contains(&inner)
                || (self.modules.get(&outer)).is_some_and(|outer| outer.picked.contains(&name))
        })
    }

    pub fn link(&mut self, root: usize, name: &str, to: usize) {
        let names = self.externs.entry(root).or_default();
        // Two systems' crates of one name: no root has this number, so neither is found.
        let known = names.entry(name.to_string()).or_insert(to);
        if *known != to {
            *known = usize::MAX;
        }
    }

    pub fn outer(&mut self, names: impl Iterator<Item = String>) {
        self.heads.extend(names);
    }

    fn asks(&self, at: &Place, name: &str) -> bool {
        let key = (at.clone(), name.to_string(), Want::Type);
        self.busy.borrow().contains(&key)
    }

    /// What `name` stands for in the module `at`. `first`: a path starts with it. `from`:
    /// the module whose `use at::*` asks, which does not see every private name.
    fn look(
        &self,
        at: &Place,
        name: &str,
        want: Want,
        first: bool,
        from: Option<&Place>,
        depth: usize,
    ) -> Full {
        let key = (at.clone(), name.to_string(), want);
        if self.busy.borrow().contains(&key) {
            return Full::Missing;
        }
        let all = from.is_none_or(|from| from.0 == at.0 && from.1.starts_with(&at.1));
        // What is found inside a circle of globs is not the whole of it.
        let whole = self.busy.borrow().is_empty();
        let asked = (at.clone(), name.to_string(), want, first, all);
        if let Some(known) = self.known.borrow().get(&asked) {
            return known.clone();
        }
        self.steps.set(self.steps.get() + 1);
        if depth > 32 || self.steps.get() > 20_000 {
            return Full::Unknown;
        }
        self.busy.borrow_mut().push(key);
        let found = self.search(at, name, want, (first, all), depth);
        self.busy.borrow_mut().pop();
        if whole {
            self.known.borrow_mut().insert(asked, found.clone());
        }
        found
    }

    fn search(
        &self,
        at: &Place,
        name: &str,
        want: Want,
        (first, all): (bool, bool),
        depth: usize,
    ) -> Full {
        let Some(module) = self.modules.get(at) else {
            return Full::Unknown;
        };
        let mut found = Vec::new();
        let shown = all || !module.private.contains(&(want, name.to_string()));
        let uses = |glob: bool| {
            (module.uses.iter())
                .filter(move |import| (all || import.public) && import.leaf.glob == glob)
        };
        let mut sure = !module.picked.contains(&(want, name.to_string()));
        let item = || Full::Item((at.clone(), name.to_string()));
        match want {
            _ if !shown => {}
            Want::Value => {
                if module.functions.contains_key(name) || module.others.contains(name) {
                    found.push(item());
                }
            }
            Want::Type => {
                let inner = (at.0, joined(at.1.clone(), name));
                sure &= !self.away.contains(&inner);
                if self.modules.contains_key(&inner) {
                    found.push(Full::Module(inner));
                }
                if module.types.contains_key(name) {
                    found.push(item());
                }
            }
            Want::Macro => {}
        }
        for Import { leaf, picked, .. } in uses(false) {
            if leaf.local() == name {
                sure &= !picked;
                found.push(match leaf.path.as_slice() {
                    // `use tokio;`
                    [only] if only == name => self.root(at, name),
                    path => self.full(at, path, want, depth + 1),
                });
            }
        }
        let near = only(found);
        if sure && near != Full::Missing {
            return near;
        }
        let mut found = vec![near];
        if first && want == Want::Type {
            found.push(self.root(at, name));
        }
        let known = found.iter().any(|found| *found != Full::Missing);
        let mut outside = Vec::new();
        for Import { leaf, .. } in uses(true) {
            match self.full(at, &leaf.path, Want::Type, depth + 1) {
                Full::Outside(path) if want == Want::Type && in_prelude(&path, name) => {
                    found.push(Full::Outside(vec![path[0].clone(), name.to_string()]));
                }
                Full::Module(inner) if inner != *at => {
                    found.push(self.look(&inner, name, want, false, Some(at), depth + 1));
                }
                Full::Outside(path) if has_functions(&path) => {
                    outside.push(Full::Outside(joined(path, name)));
                }
                Full::Unknown => outside.push(Full::Unknown),
                _ => {}
            }
        }
        match only(found) {
            Full::Missing => only(outside),
            // The glob of a crate may have it too, if `cfg` takes the near one away.
            _ if known && !sure && !outside.is_empty() => Full::Unknown,
            found => found,
        }
    }

    /// The crate `name`.
    fn root(&self, at: &Place, name: &str) -> Full {
        if let Some(root) = self.externs.get(&at.0).and_then(|names| names.get(name)) {
            return Full::Module((*root, Vec::new()));
        }
        if self.heads.contains(name) || matches!(name, "std" | "core" | "alloc") {
            return Full::Outside(vec![name.to_string()]);
        }
        Full::Missing
    }

    fn full(&self, at: &Place, path: &[String], want: Want, depth: usize) -> Full {
        let Some((head, rest)) = path.split_first() else {
            // `use ::*` has none.
            return Full::Unknown;
        };
        let up = |place: &Place| {
            let mut place = place.clone();
            match place.1.pop() {
                Some(_) => Full::Module(place),
                None => Full::Unknown,
            }
        };
        let found = match head.as_str() {
            "crate" => Full::Module((at.0, Vec::new())),
            "self" => Full::Module(at.clone()),
            "super" => up(at),
            _ if rest.is_empty() => self.look(at, head, want, true, None, depth),
            _ => match self.look(at, head, Want::Type, true, None, depth) {
                // `use a::a;` asks for `a` to find `a`: this is not it.
                Full::Missing if self.asks(at, head) => Full::Missing,
                // Only a crate can be left.
                Full::Missing if !head.starts_with(char::is_uppercase) => {
                    Full::Outside(vec![head.clone()])
                }
                found => found,
            },
        };
        self.follow(found, rest, want, depth)
    }

    fn follow(&self, mut found: Full, rest: &[String], want: Want, depth: usize) -> Full {
        for (index, name) in rest.iter().enumerate() {
            let last = index + 1 == rest.len();
            found = match found {
                Full::Module(place) if name == "super" => {
                    let mut place = place;
                    match place.1.pop() {
                        Some(_) => Full::Module(place),
                        None => Full::Unknown,
                    }
                }
                Full::Module(place) => {
                    let want = if last { want } else { Want::Type };
                    match self.look(&place, name, want, false, None, depth + 1) {
                        Full::Missing if last => Full::Missing,
                        Full::Missing => Full::Unknown,
                        found => found,
                    }
                }
                Full::Item(key) if last => match self.alias(&key, depth) {
                    Ty::Own(key) => Full::Member(key, name.clone()),
                    Ty::Outside(path) => Full::Outside(joined(path, name)),
                    Ty::Unknown => Full::Unknown,
                },
                Full::Outside(path) => Full::Outside(joined(path, name)),
                Full::Missing if index > 0 => Full::Unknown,
                Full::Missing => Full::Missing,
                _ => Full::Unknown,
            };
        }
        found
    }

    /// The type `key` is, behind its aliases.
    fn alias(&self, key: &Key, depth: usize) -> Ty {
        let kept = (self.modules.get(&key.0)).and_then(|module| module.types.get(&key.1));
        match kept {
            Some(Kept {
                alias: Some(ty),
                params,
                ..
            }) if depth < 32 => self.ty(ty, None, depth + 1, &|path| {
                if is_param(path, params) {
                    return Full::Unknown;
                }
                self.full(&key.0, path, Want::Type, depth + 1)
            }),
            Some(Kept { alias: None, .. }) => Ty::Own(key.clone()),
            _ => Ty::Unknown,
        }
    }

    /// `T` of an `Option<T>` or a `Result<T, _>`, and whether it is behind a reference.
    fn inside<'t>(
        &self,
        ty: &'t Type,
        depth: usize,
        find: &dyn Fn(&[String]) -> Full,
    ) -> Option<(&'t Type, bool)> {
        let of = match ty {
            Type::Reference(of) => return Some((self.inside(&of.elem, depth, find)?.0, true)),
            Type::Path(of) if of.qself.is_none() => &of.path,
            _ => return None,
        };
        let names = parts(of);
        let std = |path: &[String]| {
            (path.last()).is_some_and(|last| last == "Option" || last == "Result")
        };
        let known = match find(&names) {
            Full::Outside(path) => std(&path),
            Full::Missing => names.len() == 1 && std(&names),
            Full::Item(key) => self.holds_first(&key, depth),
            _ => false,
        };
        let of = first_type(of.segments.last()?).filter(|_| known)?;
        Some((of, matches!(of, Type::Reference(_))))
    }

    /// Whether the alias `key` is an `Option` or a `Result` of its first parameter.
    fn holds_first(&self, key: &Key, depth: usize) -> bool {
        let kept = (self.modules.get(&key.0)).and_then(|module| module.types.get(&key.1));
        let Some(Kept {
            alias: Some(ty),
            params,
            first: Some(first),
            ..
        }) = kept.filter(|_| depth < 32)
        else {
            return false;
        };
        let find = |path: &[String]| {
            if is_param(path, params) {
                return Full::Unknown;
            }
            self.full(&key.0, path, Want::Type, depth + 1)
        };
        let Some((Type::Path(of), false)) = self.inside(ty, depth + 1, &find) else {
            return false;
        };
        // `ty` looks through a pointer too.
        let pointed = (of.path.segments.last())
            .filter(|last| is_pointer(last))
            .filter(|_| matches!(find(&parts(&of.path)), Full::Outside(_) | Full::Missing))
            .and_then(first_type);
        match pointed {
            Some(Type::Path(of)) => of.path.is_ident(first),
            Some(_) => false,
            None => of.path.is_ident(first),
        }
    }

    fn ty(
        &self,
        ty: &Type,
        owner: Option<&Key>,
        depth: usize,
        find: &dyn Fn(&[String]) -> Full,
    ) -> Ty {
        let path = match ty {
            Type::Reference(ty) => return self.ty(&ty.elem, owner, depth, find),
            Type::Paren(ty) => return self.ty(&ty.elem, owner, depth, find),
            Type::Group(ty) => return self.ty(&ty.elem, owner, depth, find),
            Type::Path(path) if path.qself.is_none() => &path.path,
            Type::ImplTrait(syn::TypeImplTrait { bounds, .. })
            | Type::TraitObject(syn::TypeTraitObject { bounds, .. }) => {
                match bounds.iter().find_map(|bound| match bound {
                    syn::TypeParamBound::Trait(bound) => Some(&bound.path),
                    _ => None,
                }) {
                    Some(path) => path,
                    None => return Ty::Unknown,
                }
            }
            _ => return Ty::Unknown,
        };
        let names = parts(path);
        if names == ["Self"] {
            return owner.map_or(Ty::Unknown, |key| Ty::Own(key.clone()));
        }
        let Some(last) = path.segments.last() else {
            return Ty::Unknown;
        };
        let inner = first_type(last).filter(|_| is_pointer(last) || last.ident == "Pin");
        match (find(&names), inner) {
            (Full::Outside(_) | Full::Missing, Some(inner)) => self.ty(inner, owner, depth, find),
            (Full::Item(key), _) => self.alias(&key, depth),
            (Full::Outside(path), _) => Ty::Outside(path),
            (Full::Missing, _)
                if ["Option", "Result", "Vec", "String"].contains(&names[0].as_str()) =>
            {
                Ty::Outside(names)
            }
            _ => Ty::Unknown,
        }
    }

    fn members(&self) -> Rc<AllMembers> {
        if let Some(known) = &*self.members.borrow() {
            return known.clone();
        }
        let mut all: HashMap<Key, Members> = HashMap::new();
        let mut any = self.loose.clone();
        for item in &self.impls {
            self.steps.set(0);
            let names = || item.methods.iter().map(|(name, _)| name.clone());
            let find = |path: &[String]| {
                if is_param(path, &item.params) {
                    return Full::Unknown;
                }
                self.full(&item.at, path, Want::Type, 0)
            };
            let Ty::Own(key) = self.ty(&item.ty, None, 0, &find) else {
                // `Arc<Semaphore>` has these before the type inside.
                if is_any(&item.ty, &item.params) || points(&item.ty) {
                    any.extend(names());
                }
                continue;
            };
            let members = all.entry(key.clone()).or_default();
            if points(&item.ty) {
                members.pointer.extend(names());
                continue;
            }
            if let Some(Full::Item(of)) = item.of.as_deref().map(find) {
                members.traits.push(of);
            }
            let to = if item.of.is_some() {
                &mut members.given
            } else {
                &mut members.own
            };
            let away = self.is_picked(&item.at);
            for (name, function) in &item.methods {
                let owner = Some(key.clone());
                let function = Function {
                    owner,
                    picked: function.picked || away,
                    ..function.clone()
                };
                put(to, name.clone(), function);
            }
        }
        let all = Rc::new((all, any));
        *self.members.borrow_mut() = Some(all.clone());
        all
    }

    /// Whether some type may have a method `name` that the table does not show.
    pub fn is_loose(&self, name: &str) -> bool {
        self.inner.contains(name) || self.members().1.contains(name)
    }

    /// The method `name` of a type or a trait of the project. `Unknown` when two differ:
    /// which one is called depends on more than the name.
    pub fn method(&self, key: &Key, name: &str) -> Called {
        let known = self.members();
        let (all, any) = &*known;
        let Some(members) = all.get(key) else {
            return Called::Unknown;
        };
        if any.contains(name) || members.pointer.contains(name) {
            return Called::Unknown;
        }
        let mut found: Vec<Rc<Function>> = members.own.get(name).cloned().into_iter().collect();
        let given = members.given.get(name);
        found.extend(given.cloned());
        if given.is_none_or(|given| given.picked) {
            let provided = (members.traits.iter()).filter_map(|key| all.get(key)?.own.get(name));
            // `Self` is the type here.
            found.extend(provided.map(|found| {
                Rc::new(Function {
                    owner: Some(key.clone()),
                    ..(**found).clone()
                })
            }));
        }
        // Without these, it is a method of what is inside.
        if found.iter().all(|one| one.picked) && members.given.contains_key("deref") {
            return Called::Unknown;
        }
        match found.split_first() {
            Some((first, rest))
                if rest.is_empty() || found.iter().all(|one| one.waits == Some(true)) =>
            {
                Called::Own(Rc::new(Function {
                    output: first.output.clone().filter(|_| rest.is_empty()),
                    own: first
                        .own
                        .filter(|own| rest.iter().all(|one| one.own == Some(*own))),
                    ..(**first).clone()
                }))
            }
            _ => Called::Unknown,
        }
    }

    fn derefs(&self, key: &Key) -> bool {
        let known = self.members();
        (known.0.get(key)).is_some_and(|members| members.given.contains_key("deref"))
    }

    fn field(&self, key: &Key, name: &str) -> Option<(&Type, &BTreeSet<String>)> {
        let kept = self.modules.get(&key.0)?.types.get(&key.1)?;
        Some((kept.fields.get(name)?, &kept.params))
    }
}

fn is_param(path: &[String], params: &BTreeSet<String>) -> bool {
    path.first().is_some_and(|head| params.contains(head))
}

/// The type of a local name, if there is one.
pub type Locals<'l> = &'l dyn Fn(&str) -> Option<Ty>;

/// `name.name(..)`
pub fn is_method(call: &syn::ExprMethodCall, name: &str) -> bool {
    call.method == name
}

/// `T` of `Name<T, ..>`.
fn first_type(part: &syn::PathSegment) -> Option<&Type> {
    let syn::PathArguments::AngleBracketed(given) = &part.arguments else {
        return None;
    };
    given.args.iter().find_map(|given| match given {
        syn::GenericArgument::Type(ty) => Some(ty),
        _ => None,
    })
}

/// The place in the code from which names are looked up.
pub struct Here<'a> {
    pub calls: &'a Calls,
    pub at: Place,
    /// The blocks around, outermost first.
    pub blocks: Vec<Module>,
    /// What `Self` is, if the project defines it.
    pub owner: Option<Key>,
    /// The type parameters in scope.
    pub params: BTreeSet<String>,
    /// In an integration test, its module's name and the library's crate root: its text says
    /// `crate::name` for itself and `crate` for the library.
    pub test: Option<(String, usize)>,
    /// Whether the file is a crate root that is neither a library's nor a test's.
    pub program: bool,
    /// Whether the file is there for tests only.
    pub trial: bool,
    /// Whether it is of an integration test.
    pub apart: bool,
    /// The new file's path.
    pub file: String,
    /// The Rust file's.
    pub rust: String,
    /// The Rust file's line of each line of the text; none if they are the same.
    pub lines: Vec<usize>,
}

impl<'a> Here<'a> {
    pub fn new(calls: &'a Calls, at: Place) -> Self {
        Self {
            calls,
            program: at.1.is_empty(),
            trial: false,
            file: "src/lib.shiba".to_string(),
            rust: "src/lib.rs".to_string(),
            lines: Vec::new(),
            apart: false,
            at,
            blocks: Vec::new(),
            owner: None,
            params: BTreeSet::new(),
            test: None,
        }
    }

    /// Go into the module `name`; `leave` undoes it.
    pub fn enter(&mut self, name: &syn::Ident) -> (Vec<Module>, Option<Key>) {
        self.at.1.push(plain(name));
        (std::mem::take(&mut self.blocks), self.owner.take())
    }

    pub fn leave(&mut self, (blocks, owner): (Vec<Module>, Option<Key>)) {
        self.at.1.pop();
        (self.blocks, self.owner) = (blocks, owner);
    }

    pub fn block(&mut self, block: &syn::Block) {
        let items = block.stmts.iter().filter_map(|stmt| match stmt {
            syn::Stmt::Item(item) => Some(item),
            _ => None,
        });
        self.blocks.push(gather(items, &self.at, true));
    }

    /// Bring in type parameters; the caller puts the old set back.
    pub fn generics(&mut self, generics: &syn::Generics) -> BTreeSet<String> {
        let all = &self.params | &params(generics);
        std::mem::replace(&mut self.params, all)
    }

    /// Whether a block has `name`, other than by `leaf` itself.
    fn in_block(&self, name: &str, leaf: &Leaf) -> bool {
        self.blocks.iter().any(|block| {
            block.functions.contains_key(name)
                || block.types.contains_key(name)
                || block.others.contains(name)
                || (block.uses.iter()).any(|Import { leaf: other, .. }| {
                    other != leaf && !other.glob && other.local() == name
                })
        })
    }

    /// What the path of a block's `use` leads to, and `rest` from there.
    fn used(&self, leaf: &Leaf, rest: &[String], want: Want) -> Full {
        // The variants of an enum are no functions.
        if leaf.glob && !has_functions(&leaf.path) {
            return Full::Missing;
        }
        // `use inner::f;` of a block's own `mod inner`.
        if leaf
            .path
            .first()
            .is_some_and(|head| self.in_block(head, leaf))
        {
            return Full::Unknown;
        }
        self.from(&[&leaf.path, rest].concat(), want)
    }

    /// The type an `impl` is for.
    pub fn own_type(&self, ty: &Type) -> Option<Key> {
        match self.ty(ty, None) {
            Ty::Own(key) => Some(key),
            _ => None,
        }
    }

    pub fn own_trait(&self, name: &syn::Ident) -> Option<Key> {
        let inside = self
            .blocks
            .iter()
            .any(|block| block.types.contains_key(&plain(name)));
        (!inside).then(|| (self.at.clone(), plain(name)))
    }

    /// What `path` leads to from the module.
    fn from(&self, path: &[String], want: Want) -> Full {
        let (root, rest) = match (&self.test, path) {
            (Some((test, _)), [head, name, rest @ ..]) if head == "crate" && name == test => {
                (self.at.0, rest)
            }
            (Some((_, library)), [head, rest @ ..]) if head == "crate" => (*library, rest),
            _ => return self.calls.full(&self.at, path, want, 0),
        };
        let root = Full::Module((root, Vec::new()));
        self.calls.follow(root, rest, want, 0)
    }

    fn full(&self, path: &[String], want: Want) -> Full {
        self.calls.steps.set(0);
        let Some((head, rest)) = path.split_first() else {
            return Full::Unknown;
        };
        let first = if rest.is_empty() { want } else { Want::Type };
        if first == Want::Type && self.params.contains(head) {
            return Full::Unknown;
        }
        let mut maybe = Vec::new();
        for block in self.blocks.iter().rev() {
            let own = match first {
                Want::Value => block.functions.contains_key(head) || block.others.contains(head),
                Want::Type => block.types.contains_key(head) || block.others.contains(head),
                Want::Macro => false,
            };
            if own {
                return Full::Unknown;
            }
            let uses =
                |glob: bool| (block.uses.iter()).filter(move |import| import.leaf.glob == glob);
            let mut sure = true;
            let found = uses(false)
                .filter(|import| import.leaf.local() == head)
                .map(|import| {
                    sure &= !import.picked;
                    self.used(&import.leaf, rest, want)
                })
                .collect();
            match only(found) {
                Full::Missing => {}
                _ if !sure => return Full::Unknown,
                found => return found,
            }
            let mut found = Vec::new();
            for Import { leaf, .. } in uses(true) {
                if rest.is_empty() && want == Want::Type && in_prelude(&leaf.path, head) {
                    found.push(Full::Outside(vec![leaf.path[0].clone(), head.clone()]));
                    continue;
                }
                match self.used(leaf, &[], Want::Type) {
                    Full::Module(place) => {
                        found.push(
                            self.calls
                                .look(&place, head, first, false, Some(&self.at), 0),
                        );
                    }
                    Full::Outside(path) if rest.is_empty() && has_functions(&path) => {
                        maybe.push(Full::Outside(joined(path, head)));
                    }
                    Full::Unknown => maybe.push(Full::Unknown),
                    _ => {}
                }
            }
            match only(found) {
                Full::Missing => {}
                found => return self.calls.follow(found, rest, want, 0),
            }
        }
        match self.from(path, want) {
            Full::Missing => only(maybe),
            // The block's glob may have the name too.
            _ if !maybe.is_empty() && want == Want::Value => Full::Unknown,
            found => found,
        }
    }

    /// What the path of a type leads to, written in the module `at` or else here.
    pub fn names(&self, path: &[String], at: Option<&Place>) -> Names<'a> {
        let calls = self.calls;
        let found = match at {
            Some(at) => {
                calls.steps.set(0);
                calls.full(at, path, Want::Type, 0)
            }
            None => self.full(path, Want::Type),
        };
        match found {
            Full::Outside(path) => Names::Outside(path),
            Full::Missing => Names::Missing,
            Full::Item(key) => {
                let kept = (calls.modules.get(&key.0)).and_then(|all| all.types.get(&key.1));
                match kept {
                    Some(Kept {
                        alias: Some(ty),
                        order,
                        ..
                    }) => Names::Alias(key, order, ty),
                    Some(Kept { order, .. }) => Names::Own(key, order),
                    None => Names::Unknown,
                }
            }
            _ => Names::Unknown,
        }
    }

    /// The item of another crate that the path of a macro, a derive or an attribute leads to.
    pub fn outside(&self, path: &[String]) -> Option<Vec<String>> {
        [Want::Macro, Want::Type]
            .into_iter()
            .find_map(|want| match self.full(path, want) {
                Full::Outside(path) => Some(path),
                _ => None,
            })
    }

    /// The path of an item of the project from here.
    pub fn way(&self, (place, name): &Key) -> Option<String> {
        let head = if place.0 == self.at.0 && self.test.is_none() {
            "crate"
        } else {
            let mut all = self.calls.externs.get(&self.at.0)?.iter();
            all.find(|(_, root)| **root == place.0)?.0
        };
        Some(format!(
            "{head}::{}",
            joined(place.1.clone(), name).join("::")
        ))
    }

    /// The type `ty` names here.
    pub fn ty(&self, ty: &Type, owner: Option<&Key>) -> Ty {
        self.calls
            .ty(ty, owner.or(self.owner.as_ref()), 0, &|path| {
                self.full(path, Want::Type)
            })
    }

    /// The type whose methods a value of type `ty` has: tauri's `State` points to it.
    pub fn held(&self, ty: &Type) -> Ty {
        let found = self.ty(ty, None);
        let state = matches!(&found, Ty::Outside(path) if *path == ["tauri", "State"]);
        match ty {
            Type::Reference(ty) if state => self.held(&ty.elem),
            Type::Path(path) if state => (path.path.segments.last())
                .and_then(first_type)
                .map_or(found, |ty| self.ty(ty, None)),
            _ => found,
        }
    }

    /// What the `Option` or `Result` `ty`, written here, holds.
    pub fn inside(&self, ty: &Type) -> Option<(Ty, bool)> {
        let find = |path: &[String]| self.full(path, Want::Type);
        let (ty, refers) = self.calls.inside(ty, 0, &find)?;
        Some((self.held(ty), refers))
    }

    /// What a loop over `ty`, written here, takes from it.
    pub fn each(&self, ty: &Type) -> Option<Ty> {
        match ty {
            Type::Reference(ty) => self.each(&ty.elem),
            Type::Paren(ty) => self.each(&ty.elem),
            Type::Slice(list) => Some(self.held(&list.elem)),
            Type::Array(list) => Some(self.held(&list.elem)),
            Type::Path(path) => {
                let last = path.path.segments.last()?;
                let vec =
                    last.ident == "Vec" && self.ty(ty, None) == Ty::Outside(vec!["Vec".into()]);
                vec.then(|| first_type(last).map(|ty| self.held(ty)))?
            }
            _ => None,
        }
    }

    /// As `inside`, for a type that `function` gives.
    fn inside_output<'t>(&self, function: &Function, ty: &'t Type) -> Option<(&'t Type, bool)> {
        self.calls.steps.set(0);
        self.calls.inside(ty, 0, &|path| {
            if is_param(path, &function.params) {
                return Full::Unknown;
            }
            self.calls.full(&function.at, path, Want::Type, 0)
        })
    }

    /// The type a function of the project gives.
    pub fn output(&self, function: &Function, ty: &Type) -> Ty {
        self.calls.steps.set(0);
        self.calls.ty(ty, function.owner.as_ref(), 0, &|path| {
            if is_param(path, &function.params) {
                return Full::Unknown;
            }
            self.calls.full(&function.at, path, Want::Type, 0)
        })
    }

    /// What the closure given as argument `at` after `self` takes, each type named so that
    /// any module of this crate can: `None` where that is not known.
    pub fn asked(&self, function: &Function, at: usize) -> Option<Vec<String>> {
        let types = function.asks.get(at).filter(|types| !types.is_empty())?;
        let one = |ty: &Type| match (ty, self.output(function, ty)) {
            (Type::Path(path), Ty::Own(((root, modules), name)))
                if root == self.at.0
                    && (path.path.segments.last()).is_some_and(|last| last.arguments.is_none()) =>
            {
                let modules: String = modules.iter().map(|name| format!("{name}::")).collect();
                Some(format!("crate::{modules}{name}"))
            }
            _ => None,
        };
        types.iter().map(one).collect()
    }

    /// The type of each thing that the closure given as argument `at` after `self` takes.
    pub fn takes(&self, function: &Function, at: usize) -> Vec<Ty> {
        let types = function.asks.get(at).into_iter().flatten();
        types.map(|ty| self.output(function, ty)).collect()
    }

    pub fn field(&self, key: &Key, name: &str) -> Ty {
        (self.calls.field(key, name))
            .map_or(Ty::Unknown, |(ty, params)| self.of_field(key, ty, params))
    }

    /// What `ty`, written in the type `key` with these parameters, is.
    fn of_field(&self, key: &Key, ty: &Type, params: &BTreeSet<String>) -> Ty {
        self.calls.steps.set(0);
        self.calls.ty(ty, Some(key), 0, &|path| {
            if is_param(path, params) {
                return Full::Unknown;
            }
            self.calls.full(&key.0, path, Want::Type, 0)
        })
    }

    /// The type of what the `Some` or `Ok` that `expr` gives holds, and whether that is a
    /// reference. `insides` says it of a local.
    pub fn inside_of(
        &self,
        expr: &Expr,
        insides: &dyn Fn(&str) -> Option<(Ty, bool)>,
        locals: Locals<'_>,
    ) -> Option<(Ty, bool)> {
        let (mut expr, mut refers) = (bare(expr), false);
        loop {
            expr = match expr {
                Expr::Reference(of) => {
                    refers = true;
                    bare(&of.expr)
                }
                Expr::MethodCall(call)
                    if is_method(call, "as_ref") || is_method(call, "as_mut") =>
                {
                    refers = true;
                    bare(&call.receiver)
                }
                Expr::MethodCall(call) if is_method(call, "clone") || is_method(call, "take") => {
                    bare(&call.receiver)
                }
                _ => break,
            };
        }
        let (ty, behind) = match expr {
            Expr::Path(path) => insides(&path.path.get_ident()?.to_string())?,
            Expr::Field(field) => {
                let (Ty::Own(key), syn::Member::Named(name)) =
                    (self.type_of(&field.base, locals), &field.member)
                else {
                    return None;
                };
                let (ty, params) = self.calls.field(&key, &plain(name))?;
                self.calls.steps.set(0);
                let (ty, behind) = self.calls.inside(ty, 0, &|path| {
                    if is_param(path, params) {
                        return Full::Unknown;
                    }
                    self.calls.full(&key.0, path, Want::Type, 0)
                })?;
                (self.of_field(&key, ty, params), behind)
            }
            _ => {
                let (function, whole) = self.result(expr, false, locals)?;
                let (ty, behind) = self.inside_output(&function, &whole)?;
                (self.output(&function, ty), behind)
            }
        };
        Some((ty, refers || behind))
    }

    pub fn method(&self, of: &Ty, name: &str) -> Called {
        match of {
            Ty::Own(key) => self.calls.method(key, name),
            Ty::Outside(path) => Called::Outside(joined(path.clone(), name)),
            Ty::Unknown => Called::Unknown,
        }
    }

    /// The function `path` names. No local has the name.
    pub fn called(&self, qself: Option<&syn::QSelf>, path: &syn::Path) -> Called {
        let names = parts(path);
        if let (Some(of), Some(name)) = (qself, names.last()) {
            return self.method(&self.ty(&of.ty, None), name);
        }
        if let [head, name] = names.as_slice() {
            if head == "Self" {
                let of = self.owner.clone().map_or(Ty::Unknown, Ty::Own);
                return self.method(&of, name);
            }
        }
        if let [name] = names.as_slice() {
            // A block's own function is nearest, unless a nearer block has the name too.
            for block in self.blocks.iter().rev() {
                if let Some(found) = block.functions.get(name) {
                    if block.picked.contains(&(Want::Value, name.clone())) {
                        return self.or_outer(found, name);
                    }
                    return Called::Own(found.clone());
                }
                if (block.uses.iter()).any(|Import { leaf, .. }| leaf.glob || leaf.local() == name)
                {
                    break;
                }
            }
        }
        match self.full(&names, Want::Value) {
            Full::Item((place, name)) => (self.calls.modules.get(&place))
                .and_then(|module| module.functions.get(&name))
                .map_or(Called::Unknown, |found| Called::Own(found.clone())),
            Full::Member(key, name) => self.calls.method(&key, &name),
            Full::Outside(path) => Called::Outside(path),
            _ => Called::Unknown,
        }
    }

    /// The function `found` of a block, which `cfg` may take away, or the one outside.
    fn or_outer(&self, found: &Rc<Function>, name: &str) -> Called {
        let own = |block: &&Module| {
            block.functions.contains_key(name)
                || (block.uses.iter()).any(|Import { leaf, .. }| leaf.glob || leaf.local() == name)
        };
        let one = self.blocks.iter().filter(own).count() == 1;
        let outer = self.from(&[name.to_string()], Want::Value);
        if one && outer == Full::Missing {
            Called::Own(found.clone())
        } else {
            Called::Unknown
        }
    }

    /// What `call` calls. A local is `Unknown`.
    pub fn call(&self, call: &Expr, locals: Locals<'_>) -> Called {
        match call {
            Expr::Call(call) => match bare(&call.func) {
                Expr::Path(path) => {
                    let local = path.path.get_ident().filter(|_| path.qself.is_none());
                    if local.is_some_and(|name| locals(&name.to_string()).is_some()) {
                        return Called::Unknown;
                    }
                    self.called(path.qself.as_ref(), &path.path)
                }
                _ => Called::Unknown,
            },
            Expr::MethodCall(call) => {
                let of = self.type_of(&call.receiver, locals);
                self.method(&of, &plain(&call.method))
            }
            _ => Called::Unknown,
        }
    }

    /// The function of the project whose result `expr` is, and the type of that.
    fn result(
        &self,
        expr: &Expr,
        waited: bool,
        locals: Locals<'_>,
    ) -> Option<(Rc<Function>, Type)> {
        let unwrapped = match bare(expr) {
            Expr::Try(inner) => &inner.expr,
            Expr::MethodCall(call) if is_method(call, "unwrap") || is_method(call, "expect") => {
                &call.receiver
            }
            // What the `Some` or `Ok` holds stays what it is.
            Expr::MethodCall(call)
                if [
                    "ok",
                    "ok_or",
                    "ok_or_else",
                    "map_err",
                    "with_context",
                    "context",
                ]
                .iter()
                .any(|name| is_method(call, name))
                    && !matches!(self.call(bare(expr), locals), Called::Own(_)) =>
            {
                return self.result(&call.receiver, waited, locals);
            }
            Expr::Await(wait) => return self.result(&wait.base, true, locals),
            call => {
                let Called::Own(function) = self.call(call, locals) else {
                    return None;
                };
                let output = function.output.clone()?;
                return (function.waits == Some(waited)).then_some((function, output));
            }
        };
        let (function, whole) = self.result(unwrapped, false, locals)?;
        let ty = match &whole {
            Type::Path(_) => self.inside_output(&function, &whole)?.0.clone(),
            _ => return None,
        };
        Some((function, ty))
    }

    /// The names that `pattern` gives to parts of the tuple `expr`, with the type of each and
    /// whether that is a reference.
    pub fn parts_of<'p>(
        &self,
        pattern: &'p syn::PatTuple,
        expr: &Expr,
        locals: Locals<'_>,
    ) -> Vec<(&'p syn::PatIdent, Ty, bool)> {
        fn pairs<T>(
            pattern: &syn::PatTuple,
            parts: impl ExactSizeIterator<Item = T>,
        ) -> Vec<(&syn::Pat, T)> {
            if pattern.elems.len() == parts.len()
                && !(pattern.elems.iter()).any(|part| matches!(part, syn::Pat::Rest(_)))
            {
                pattern.elems.iter().zip(parts).collect()
            } else {
                Vec::new()
            }
        }
        let mut found = Vec::new();
        if let Expr::Tuple(made) = bare(expr) {
            for (part, made) in pairs(pattern, made.elems.iter()) {
                match part {
                    syn::Pat::Ident(name) => {
                        let refers = matches!(made, Expr::Reference(_));
                        found.push((name, self.type_of(made, locals), refers));
                    }
                    syn::Pat::Tuple(inner) => found.extend(self.parts_of(inner, made, locals)),
                    _ => {}
                }
            }
            return found;
        }
        let Some((function, whole)) = self.result(expr, false, locals) else {
            return found;
        };
        let mut pending = vec![(pattern, whole)];
        while let Some((pattern, ty)) = pending.pop() {
            let Type::Tuple(ty) = ty else {
                continue;
            };
            for (part, ty) in pairs(pattern, ty.elems.into_iter()) {
                match part {
                    syn::Pat::Ident(name) => {
                        let refers = matches!(ty, Type::Reference(_));
                        found.push((name, self.output(&function, &ty), refers));
                    }
                    syn::Pat::Tuple(inner) => pending.push((inner, ty)),
                    _ => {}
                }
            }
        }
        found
    }

    pub fn type_of(&self, expr: &Expr, locals: Locals<'_>) -> Ty {
        match bare(expr) {
            Expr::Path(path) if path.path.is_ident("self") => {
                self.owner.clone().map_or(Ty::Unknown, Ty::Own)
            }
            Expr::Path(path) => {
                let local = path
                    .path
                    .get_ident()
                    .and_then(|name| locals(&name.to_string()));
                local.unwrap_or_else(|| self.unit(&path.path))
            }
            Expr::Struct(made) => self.unit(&made.path),
            Expr::Reference(inner) => self.type_of(&inner.expr, locals),
            Expr::Field(field) => match (self.type_of(&field.base, locals), &field.member) {
                (Ty::Own(key), syn::Member::Named(name)) => self.field(&key, &plain(name)),
                (Ty::Own(key), syn::Member::Unnamed(at)) => self.field(&key, &at.index.to_string()),
                // `made().1`
                (Ty::Unknown, syn::Member::Unnamed(at)) => {
                    match self.result(&field.base, false, locals) {
                        Some((function, Type::Tuple(of))) => (of.elems.iter())
                            .nth(at.index as usize)
                            .map_or(Ty::Unknown, |ty| self.output(&function, ty)),
                        _ => Ty::Unknown,
                    }
                }
                _ => Ty::Unknown,
            },
            Expr::MethodCall(call) if is_method(call, "clone") => {
                match self.type_of(&call.receiver, locals) {
                    // It may be the clone of what is inside.
                    Ty::Own(key) if self.calls.derefs(&key) => Ty::Unknown,
                    ty => ty,
                }
            }
            Expr::Call(call) if points_to(&call.func) && call.args.len() == 1 => {
                self.type_of(&call.args[0], locals)
            }
            made => (self.result(expr, false, locals)).map_or_else(
                || match self.crates_own(expr, locals) {
                    Some((path, false)) => Ty::Outside(path),
                    _ => self.default_of(made),
                },
                |(function, ty)| self.output(&function, &ty),
            ),
        }
    }

    /// The type of `tokio` or `tokio-util` that `expr` makes, and whether it is still in a
    /// `Result`.
    fn crates_own(&self, expr: &Expr, locals: Locals<'_>) -> Option<(Vec<String>, bool)> {
        match bare(expr) {
            Expr::Try(inner) => Some((self.crates_own(&inner.expr, locals)?.0, false)),
            Expr::Await(wait) => {
                let (of, tried) = self.crates_own(&wait.base, locals)?;
                Some((tokios::awaited(of), tried))
            }
            Expr::MethodCall(call) if is_method(call, "unwrap") || is_method(call, "expect") => {
                Some((self.crates_own(&call.receiver, locals)?.0, false))
            }
            Expr::MethodCall(call) if is_method(call, "ok") => {
                self.crates_own(&call.receiver, locals)
            }
            Expr::MethodCall(call) => match self.crates_own(&call.receiver, locals)? {
                (of, false) => tokios::method(of, &plain(&call.method)),
                _ => None,
            },
            Expr::Call(call) => {
                let Expr::Path(path) = bare(&call.func) else {
                    return None;
                };
                let local = path.path.get_ident().filter(|_| path.qself.is_none());
                if local.is_some_and(|name| locals(&name.to_string()).is_some()) {
                    return None;
                }
                match self.called(path.qself.as_ref(), &path.path) {
                    Called::Outside(path) => tokios::function(path),
                    _ => None,
                }
            }
            place @ (Expr::Path(_) | Expr::Field(_)) => match self.type_of(place, locals) {
                Ty::Outside(path) if tokios::is(&path) => Some((path, false)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The type of `Guard::default()`, which a derive may give.
    fn default_of(&self, made: &Expr) -> Ty {
        let Expr::Call(call) = made else {
            return Ty::Unknown;
        };
        match (&*call.func, call.args.is_empty()) {
            (Expr::Path(path), true) if path.qself.is_none() => {
                let mut path = path.path.clone();
                let last = path.segments.pop();
                path.segments.pop_punct();
                if last.is_some_and(|last| last.ident == "default") && !path.segments.is_empty() {
                    self.unit(&path)
                } else {
                    Ty::Unknown
                }
            }
            _ => Ty::Unknown,
        }
    }

    /// The type or trait `path` names, for a value that is written as one: `Unit`.
    pub fn unit(&self, path: &syn::Path) -> Ty {
        let names = parts(path);
        if names == ["Self"] {
            return self.owner.clone().map_or(Ty::Unknown, Ty::Own);
        }
        match self.full(&names, Want::Type) {
            Full::Item(key) => self.calls.alias(&key, 0),
            _ => Ty::Unknown,
        }
    }
}

/// `Arc::new` and its like.
fn points_to(func: &Expr) -> bool {
    let Expr::Path(path) = func else {
        return false;
    };
    let parts: Vec<_> = path.path.segments.iter().collect();
    matches!(parts.as_slice(), [.., head, name] if is_pointer(head) && (name.ident == "new" || name.ident == "clone"))
}
