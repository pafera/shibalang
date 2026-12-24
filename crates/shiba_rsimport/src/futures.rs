//! R26: with a package for `tokio`, a future kept as a value is a closure that does its
//! work when called. A future is as lazy, so nothing starts early.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

use quote::ToTokens;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, Pat, Stmt, Type};

use crate::behaviour::{bare, is_std, type_name, EARLY};
use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{arguments, count, range, whole_line, Rewritten};
use crate::{comments, selects};

const RULE: &str = "R26 futures as closures";

/// Whether the rule is on.
pub fn stands(crates: &Crate) -> bool {
    crates.standing.contains("tokio")
}

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if !stands(crates) {
        return;
    }
    let uses = names::uses(file);
    for item in &uses {
        if let [leaf] = item.leaves.as_slice() {
            let path = leaf.path.join("::");
            if matches!(path.as_str(), "std::future::Future" | "std::pin::Pin") {
                edits.replace(whole_line(text, item.place.clone()), "");
            }
        }
    }
    let mut futures = Futures {
        text,
        crates,
        names: Names::default(),
        owner: String::new(),
        holders: comments::holders(file),
        scopes: Vec::new(),
        generics: Generics::default(),
        waited: BTreeSet::new(),
        settled: BTreeSet::new(),
        boxed: false,
        edits,
        out,
    };
    futures.module(&file.items, |futures| visit::visit_file(futures, file));
}

/// What a name or a value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A future, which is a closure now.
    Future,
    /// What gives one when called.
    Maker,
    /// What waits by itself when called.
    Work,
    /// An iterator of tasks.
    Tasks,
    Other,
}

#[derive(Debug, Clone)]
struct Name {
    kind: Kind,
    /// Where `mut` goes, if it is not there.
    fixed: Option<usize>,
}

/// The type parameters of a function that are futures, and that give one.
#[derive(Debug, Default, Clone)]
struct Generics {
    futures: BTreeSet<String>,
    makers: BTreeSet<String>,
}

/// The names of a module, and of the function that is read.
#[derive(Debug, Default, Clone)]
struct Names {
    /// Where each comes from.
    imported: BTreeMap<String, Vec<String>>,
    /// Whether each function of its own is `async`.
    functions: BTreeMap<String, bool>,
    /// The names that mean one thing here and another there.
    doubtful: BTreeSet<String>,
    /// A `use a::*;` in the function may have any name.
    any: bool,
}

impl Names {
    /// The names of a module in the one that has these.
    fn module(&self, items: &[syn::Item]) -> Self {
        let mut leaves = Vec::new();
        let mut functions: BTreeMap<String, bool> = BTreeMap::new();
        for item in items {
            match item {
                syn::Item::Use(item) => names::flatten(&item.tree, &mut Vec::new(), &mut leaves),
                syn::Item::Fn(item) => {
                    let all = functions.entry(item.sig.ident.to_string()).or_insert(true);
                    *all &= item.sig.asyncness.is_some();
                }
                _ => {}
            }
        }
        let outer = leaves
            .iter()
            .any(|leaf| leaf.glob && leaf.path == ["super"]);
        let mut names = if outer { self.clone() } else { Self::default() };
        let mut own: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut twice = BTreeSet::new();
        for leaf in leaves.into_iter().filter(|leaf| !leaf.glob) {
            let name = leaf.local().to_string();
            if (own.get(&name)).is_some_and(|path| *path != leaf.path)
                || functions.contains_key(&name)
            {
                twice.insert(name.clone());
            }
            own.insert(name, leaf.path);
        }
        // Its own names hide those of `use super::*;`.
        for name in own.keys().chain(functions.keys()) {
            names.imported.remove(name);
            names.functions.remove(name);
            names.doubtful.remove(name);
        }
        names.imported.extend(own);
        names.functions.extend(functions);
        names.doubtful.extend(twice);
        names
    }

    /// Add what the blocks of a function define: it may hold in a part of it only.
    fn block(&mut self, block: &syn::Block) {
        struct Inside<'a>(&'a mut Names);
        impl<'ast> Visit<'ast> for Inside<'_> {
            fn visit_item(&mut self, item: &'ast syn::Item) {
                match item {
                    syn::Item::Use(item) => {
                        let mut leaves = Vec::new();
                        names::flatten(&item.tree, &mut Vec::new(), &mut leaves);
                        for leaf in leaves {
                            self.0.any |= leaf.glob;
                            if !leaf.glob {
                                let name = leaf.local().to_string();
                                self.0.doubtful.insert(name.clone());
                                self.0.imported.insert(name, leaf.path);
                            }
                        }
                    }
                    syn::Item::Fn(item) => {
                        self.0.doubtful.insert(item.sig.ident.to_string());
                    }
                    syn::Item::Mod(item) => {
                        self.0.doubtful.insert(item.ident.to_string());
                    }
                    _ => {}
                }
            }
        }
        Inside(self).visit_block(block);
    }

    fn is_doubtful(&self, name: &str) -> bool {
        self.any || self.doubtful.contains(name)
    }
}

/// Where a call becomes a closure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// It is used up, or kept, in this function.
    Here,
    /// It may leave the function.
    Away,
}

struct Futures<'a> {
    text: &'a str,
    crates: &'a Crate,
    /// What names mean in this module.
    names: Names,
    /// The type or trait whose methods these are.
    owner: String,
    holders: Vec<Range<usize>>,
    scopes: Vec<HashMap<String, Name>>,
    generics: Generics,
    /// Where each `let` starts whose name is used as a future.
    waited: BTreeSet<usize>,
    /// The calls that need nothing more.
    settled: BTreeSet<(usize, usize)>,
    /// Whether this module waits for what may be a boxed closure.
    boxed: bool,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

fn key(expr: &Expr) -> (usize, usize) {
    let place = range(expr);
    (place.start, place.end)
}

/// The value a block or closure body ends with.
fn tail(body: &Expr) -> &Expr {
    if let Expr::Block(block) = body {
        if let Some(Stmt::Expr(last, None)) = block.block.stmts.last() {
            return tail(last);
        }
    }
    bare(body)
}

fn ident(expr: &Expr) -> Option<String> {
    match bare(expr) {
        Expr::Path(path) => path.path.get_ident().map(ToString::to_string),
        _ => None,
    }
}

/// Whether making `expr` now or later is the same, as far as it can move or borrow.
fn is_pure(expr: &Expr) -> bool {
    match expr {
        Expr::Path(_) | Expr::Lit(_) | Expr::Closure(_) | Expr::Async(_) => true,
        Expr::Field(field) => is_pure(&field.base),
        Expr::Paren(inner) => is_pure(&inner.expr),
        Expr::Reference(inner) => is_pure(&inner.expr),
        Expr::Unary(inner) => is_pure(&inner.expr),
        Expr::Tuple(tuple) => tuple.elems.iter().all(is_pure),
        Expr::Array(array) => array.elems.iter().all(is_pure),
        // `Some(x)`
        Expr::Call(call) => {
            matches!(&*call.func, Expr::Path(path) if path.path.segments.last().is_some_and(
                |last| ["Some", "Ok", "Err"].iter().any(|name| last.ident == name)))
                && call.args.iter().all(is_pure)
        }
        _ => false,
    }
}

fn is_plain(expr: &Expr) -> bool {
    matches!(expr, Expr::Path(_) | Expr::Lit(_))
}

/// Methods that may start a task, whatever else the project calls so.
const SPAWNS: [&str; 3] = ["spawn", "spawn_blocking", "spawn_local"];

/// Methods that hand out what was stored.
const TAKES: [&str; 12] = [
    "unwrap",
    "unwrap_or",
    "unwrap_or_else",
    "expect",
    "into_inner",
    "take",
    "remove",
    "swap_remove",
    "pop",
    "pop_front",
    "pop_back",
    "replace",
];

/// Whether the future `call` makes counts or listens from then on.
fn starts_early(call: &Expr) -> bool {
    let name = match call {
        Expr::Call(call) => match &*call.func {
            Expr::Path(path) => (path.path.segments.last()).map(|last| last.ident.to_string()),
            _ => None,
        },
        Expr::MethodCall(call) => Some(call.method.to_string()),
        _ => None,
    };
    name.is_some_and(|name| {
        ["sleep", "timeout", "notified", "signal", "ctrl_c"]
            .iter()
            .any(|early| name.starts_with(early))
    })
}

/// A name, or a field of one.
fn is_place(expr: &Expr) -> bool {
    match expr {
        Expr::Path(_) => true,
        Expr::Field(field) => is_place(&field.base),
        _ => false,
    }
}

/// The `Output` of a bound that is `Future<Output = R>`.
fn output(bound: &syn::TypeParamBound) -> Option<(&syn::Path, &Type)> {
    let syn::TypeParamBound::Trait(bound) = bound else {
        return None;
    };
    let last = bound.path.segments.last()?;
    let syn::PathArguments::AngleBracketed(given) = &last.arguments else {
        return None;
    };
    match (last.ident == "Future", given.args.first(), given.args.len()) {
        (true, Some(syn::GenericArgument::AssocType(found)), 1) if found.ident == "Output" => {
            Some((&bound.path, &found.ty))
        }
        _ => None,
    }
}

impl Generics {
    fn add(&mut self, signature: &syn::Signature) {
        let mut all: Vec<(String, &syn::TypeParamBound)> = Vec::new();
        for param in signature.generics.type_params() {
            all.extend((param.bounds.iter()).map(|bound| (param.ident.to_string(), bound)));
        }
        for rule in (signature.generics.where_clause.iter()).flat_map(|clause| &clause.predicates) {
            if let syn::WherePredicate::Type(rule) = rule {
                let name = rule.bounded_ty.to_token_stream().to_string();
                all.extend(rule.bounds.iter().map(|bound| (name.clone(), bound)));
            }
        }
        for (name, bound) in &all {
            if output(bound).is_some() {
                self.futures.insert(name.clone());
            }
        }
        for (name, bound) in &all {
            if self.gives(bound) {
                self.makers.insert(name.clone());
            }
        }
    }

    /// Whether `bound` is `Fn(..) -> F` for a future `F`.
    fn gives(&self, bound: &syn::TypeParamBound) -> bool {
        let syn::TypeParamBound::Trait(bound) = bound else {
            return false;
        };
        let given = bound.path.segments.last().map(|last| &last.arguments);
        let Some(syn::PathArguments::Parenthesized(given)) = given else {
            return false;
        };
        matches!(&given.output, syn::ReturnType::Type(_, ty) if self.is_future(ty))
    }

    /// Whether `ty` is a pointer to, or an `impl` of, such a function.
    fn makes(&self, ty: &Type) -> bool {
        match ty {
            Type::Reference(ty) => self.makes(&ty.elem),
            Type::Paren(ty) => self.makes(&ty.elem),
            Type::ImplTrait(ty) => ty.bounds.iter().any(|bound| self.gives(bound)),
            Type::TraitObject(ty) => ty.bounds.iter().any(|bound| self.gives(bound)),
            Type::Path(path) => {
                if let Some(name) = path.path.get_ident() {
                    return self.makers.contains(&name.to_string());
                }
                let last = path.path.segments.last();
                last.filter(|last| ["Arc", "Rc", "Box"].iter().any(|name| last.ident == name))
                    .and_then(inner)
                    .is_some_and(|ty| self.makes(ty))
            }
            _ => false,
        }
    }

    fn is_future(&self, ty: &Type) -> bool {
        match ty {
            Type::Paren(inner) => self.is_future(&inner.elem),
            Type::ImplTrait(ty) => ty.bounds.iter().any(|bound| output(bound).is_some()),
            Type::TraitObject(ty) => ty.bounds.iter().any(|bound| output(bound).is_some()),
            Type::Path(path) => {
                let Some(last) = path.path.segments.last() else {
                    return false;
                };
                if last.ident == "BoxFuture" || last.ident == "LocalBoxFuture" {
                    return true;
                }
                if last.ident == "Box" || last.ident == "Pin" {
                    return inner(last).is_some_and(|ty| self.is_future(ty));
                }
                path.path
                    .get_ident()
                    .is_some_and(|name| self.futures.contains(&name.to_string()))
            }
            _ => false,
        }
    }
}

/// `T` of `Name<T>`.
fn inner(part: &syn::PathSegment) -> Option<&Type> {
    let syn::PathArguments::AngleBracketed(given) = &part.arguments else {
        return None;
    };
    match (given.args.first(), given.args.len()) {
        (Some(syn::GenericArgument::Type(ty)), 1) => Some(ty),
        _ => None,
    }
}

impl Futures<'_> {
    fn count(&mut self) {
        count(&mut self.out.counts, RULE, 1);
    }

    /// Bring in the trait that waits for a boxed closure, if `inside` finds a need.
    fn module(&mut self, items: &[syn::Item], inside: impl FnOnce(&mut Self)) {
        let outer = std::mem::take(&mut self.boxed);
        let names = self.names.module(items);
        let names = std::mem::replace(&mut self.names, names);
        inside(self);
        self.names = names;
        let needed = std::mem::replace(&mut self.boxed, outer);
        let first = (items.iter().find(|item| matches!(item, syn::Item::Use(_)))).or(items.first());
        if let (true, Some(first)) = (needed, first) {
            let start = range(first).start;
            let line = self.text[..start].rfind('\n').map_or(0, |at| at + 1);
            let indent = &self.text[line..start];
            self.edits
                .before(start, format!("use tokio::WaitTask;\n{indent}"));
        }
    }

    fn find(&self, name: &str) -> Option<&Name> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name))
    }

    fn bind(&mut self, name: &syn::PatIdent, kind: Kind) {
        let fixed =
            (name.mutability.is_none() && name.by_ref.is_none()).then(|| range(&name.ident).start);
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.ident.to_string(), Name { kind, fixed });
        }
    }

    fn pattern(&mut self, pattern: &Pat) {
        match pattern {
            Pat::Type(typed) => match &*typed.pat {
                Pat::Ident(name) => {
                    let kind = self.of_type(&typed.ty);
                    self.bind(name, kind);
                }
                other => self.pattern(other),
            },
            Pat::Ident(name) => {
                self.bind(name, Kind::Other);
                if let Some((_, inner)) = &name.subpat {
                    self.pattern(inner);
                }
            }
            other => {
                struct All(Vec<syn::PatIdent>);
                impl<'ast> Visit<'ast> for All {
                    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
                        self.0.push(name.clone());
                        visit::visit_pat_ident(self, name);
                    }
                }
                let mut all = All(Vec::new());
                all.visit_pat(other);
                for name in &all.0 {
                    self.bind(name, Kind::Other);
                }
            }
        }
    }

    fn of_type(&self, ty: &Type) -> Kind {
        if self.generics.is_future(ty) {
            return Kind::Future;
        }
        if self.generics.makes(ty) {
            return Kind::Maker;
        }
        match ty {
            Type::Reference(ty) => self.of_type(&ty.elem),
            Type::Path(path) => (path.path.segments.last())
                .map_or(Kind::Other, |last| self.alias(&last.ident.to_string())),
            _ => Kind::Other,
        }
    }

    /// What the crate's alias `name` stands for.
    fn alias(&self, name: &str) -> Kind {
        let words = self.crates.aliases.get(name);
        let has = |word: &str| words.is_some_and(|words| words.contains(word));
        match (
            has("Future") || has("BoxFuture"),
            has("Fn") || has("FnMut") || has("FnOnce"),
        ) {
            (true, true) => Kind::Maker,
            (true, false) => Kind::Future,
            _ => Kind::Other,
        }
    }

    /// The outside crate `path` leads to, and its last name.
    fn outside(&self, path: &syn::Path) -> Option<(&str, String)> {
        let mut parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        let first = parts.first()?;
        if parts.len() == 1 && self.find(first).is_some() {
            return None;
        }
        if let Some(from) = self.names.imported.get(first) {
            parts.splice(..1, from.iter().cloned());
        }
        if self.is_own(&parts[0]) {
            self.passed(&mut parts);
        }
        let package = self.crates.package(parts.first()?)?;
        Some((package, parts.pop()?))
    }

    fn is_own(&self, name: &str) -> bool {
        matches!(name, "Self" | "self" | "crate" | "super") || self.crates.defined.contains(name)
    }

    /// `rt::sleep` as `tokio::time::sleep`, where `rt` only passes it on.
    fn passed(&self, parts: &mut Vec<String>) {
        for at in (1..parts.len()).rev() {
            let name = &parts[at];
            if self.crates.functions.contains(name) || self.crates.defined.contains(name) {
                continue;
            }
            let from = self.crates.imported.get(name);
            if let Some(from) = from
                .filter(|from| from.len() == 1)
                .and_then(|from| from.first())
            {
                parts.splice(..=at, from.iter().cloned());
                return;
            }
        }
    }

    /// Whether the function of the project that `call` names is `async`, if it names one.
    fn waits(&self, call: &Expr) -> Option<bool> {
        let asyncs = &self.crates.asyncs;
        match call {
            Expr::Call(call) => {
                let Expr::Path(path) = bare(&call.func) else {
                    return None;
                };
                let mut parts: Vec<String> = (path.path.segments.iter())
                    .map(|part| part.ident.to_string())
                    .collect();
                let mut sure = true;
                if let Some(of) = &path.qself {
                    // `<A as B>::f`
                    let name = parts.pop()?;
                    parts = vec![type_name(&of.ty), name];
                } else {
                    let first = &parts[0];
                    sure = !self.names.is_doubtful(first);
                    if let [name] = parts.as_slice() {
                        if let Some(known) = self.find(name) {
                            return (known.kind == Kind::Work).then_some(true);
                        }
                        if !sure && asyncs.free(name).is_some() {
                            return asyncs.free(name);
                        }
                        if let Some(waits) = self.names.functions.get(name) {
                            return Some(*waits);
                        }
                    }
                    if self.outside(&path.path).is_some() {
                        return None;
                    }
                    if let Some(from) = self.names.imported.get(first) {
                        parts.splice(..1, from.iter().cloned());
                    }
                    if is_std(&parts[0], self.crates) {
                        return None;
                    }
                }
                match parts.as_slice() {
                    [name] => asyncs.free(name),
                    [.., owner, name] => {
                        let ty = if owner == "Self" { &self.owner } else { owner };
                        if let Some(known) = asyncs.owned(ty, name).filter(|_| sure) {
                            return Some(known);
                        }
                        // Not `TcpListener::bind`.
                        if path.qself.is_none() && !self.is_own(owner) {
                            None
                        } else if path.qself.is_some() || owner.starts_with(char::is_uppercase) {
                            asyncs.methods(name)
                        } else {
                            asyncs.free(name)
                        }
                    }
                    [] => None,
                }
            }
            // Another type may have a method of that name.
            Expr::MethodCall(call) if is_self(&call.receiver) => {
                let name = call.method.to_string();
                (asyncs.owned(&self.owner, &name)).or_else(|| asyncs.methods(&name))
            }
            _ => None,
        }
    }

    /// Whether `call` starts a task.
    fn starts(&self, call: &Expr) -> bool {
        match call {
            Expr::Call(call) => match &*call.func {
                Expr::Path(path) => (self.outside(&path.path)).is_some_and(|(from, name)| {
                    matches!(from, "tokio" | "tauri")
                        && matches!(name.as_str(), "spawn" | "spawn_blocking" | "spawn_local")
                }),
                _ => false,
            },
            Expr::MethodCall(call) => {
                let name = call.method.to_string();
                matches!(name.as_str(), "spawn" | "spawn_blocking")
                    && !self.crates.functions.contains(&name)
            }
            _ => false,
        }
    }

    /// Whether `call` is one of the project's `async fn`s, as far as names tell.
    fn is_work(&self, call: &Expr) -> bool {
        self.waits(call) == Some(true)
    }

    /// Whether every function the call may mean returns a type that names `word`.
    fn returns(&self, call: &Expr, words: &[&str]) -> bool {
        let name = match call {
            Expr::Call(call) => match &*call.func {
                Expr::Path(path) => match path.path.segments.last() {
                    Some(last) if self.find(&last.ident.to_string()).is_none() => {
                        last.ident.to_string()
                    }
                    _ => return false,
                },
                _ => return false,
            },
            Expr::MethodCall(call) => call.method.to_string(),
            _ => return false,
        };
        words.iter().any(|word| self.crates.all_return(&name, word))
            && !self.crates.asyncs.any(&name)
    }

    /// Whether `call` gives a closure without a change of its own.
    fn gives(&self, call: &Expr) -> bool {
        if let Expr::Call(call) = call {
            match bare(&call.func) {
                Expr::Path(path) => {
                    if path.path.to_token_stream().to_string() == "Box :: pin" {
                        return (call.args.first())
                            .is_some_and(|made| self.kind(made) == Kind::Future);
                    }
                    let name = path.path.get_ident().map(ToString::to_string);
                    let known = name.and_then(|name| self.find(&name));
                    if let Some(known) = known {
                        return known.kind == Kind::Maker;
                    }
                }
                // `(h.handle)(call)`
                Expr::Field(field) => {
                    if let syn::Member::Named(name) = &field.member {
                        let name = format!(".{name}");
                        return ["Future", "BoxFuture"]
                            .iter()
                            .any(|word| self.crates.all_have(&name, word));
                    }
                }
                _ => {}
            }
        }
        self.returns(call, &["Future", "BoxFuture"])
    }

    /// Whether what `call` gives may be a task or a closure, for all the names tell.
    /// Waiting for it is a compile error if it is neither; to call it only would lose it.
    fn unsure(&self, call: &Expr) -> bool {
        if let Some(waits) = self.waits(call) {
            return !waits;
        }
        match call {
            Expr::Call(call) => {
                let Expr::Path(path) = bare(&call.func) else {
                    return true;
                };
                let Some(last) = path.path.segments.last() else {
                    return false;
                };
                let name = last.ident.to_string();
                if path.path.get_ident().is_some() && self.find(&name).is_some() {
                    return true;
                }
                if self.outside(&path.path).is_some() {
                    return false;
                }
                let first = path.path.segments[0].ident.to_string();
                let head = self
                    .names
                    .imported
                    .get(&first)
                    .and_then(|from| from.first());
                if ["std", "core", "alloc"].contains(&head.unwrap_or(&first).as_str()) {
                    // `std::mem::replace`
                    return TAKES.contains(&name.as_str());
                }
                // A function of the project, or one it passes on.
                self.crates.functions.contains(&name) || path.path.segments.len() > 1
            }
            Expr::MethodCall(call) => {
                let name = call.method.to_string();
                !is_self(&call.receiver) && SPAWNS.contains(&name.as_str())
                    || !self.crates.asyncs.method(&name)
                        && (is_self(&call.receiver)
                            || TAKES.contains(&name.as_str())
                            || self.may_give(&name))
            }
            _ => false,
        }
    }

    /// Whether some function `name` of the project returns a task or a future.
    fn may_give(&self, name: &str) -> bool {
        (self.crates.returns.get(name).into_iter().flatten()).any(|words| {
            ["JoinHandle", "Receiver", "Future", "BoxFuture"]
                .iter()
                .any(|word| self.crates.in_words(words, word))
        })
    }

    /// Whether the body of a closure is only a call of another value's `async` method.
    fn is_late(&self, body: &Expr) -> bool {
        matches!(bare(body), Expr::MethodCall(call)
            if !is_self(&call.receiver)
                && !SPAWNS.iter().any(|name| call.method == name)
                && self.crates.asyncs.method(&call.method.to_string())
                && is_pure(&call.receiver)
                && call.args.iter().all(is_pure))
    }

    fn kind(&self, expr: &Expr) -> Kind {
        match tail(expr) {
            Expr::Async(_) => Kind::Future,
            Expr::Closure(made) if made.asyncness.is_some() || self.is_late(&made.body) => {
                Kind::Work
            }
            Expr::Closure(made) if self.kind(&made.body) == Kind::Future => Kind::Maker,
            Expr::Path(path) => (path.path.get_ident())
                .and_then(|name| self.find(&name.to_string()))
                .map_or(Kind::Other, |name| name.kind),
            call @ (Expr::Call(_) | Expr::MethodCall(_)) => {
                if self.gives(call) || self.is_work(call) {
                    return Kind::Future;
                }
                if let Expr::MethodCall(map) = call {
                    if let Some(Expr::Closure(each)) = map.args.first() {
                        if method(map, "map") && self.starts(tail(&each.body)) {
                            return Kind::Tasks;
                        }
                    }
                }
                Kind::Other
            }
            _ => Kind::Other,
        }
    }

    /// Make a closure of `expr`, which is where a future is wanted.
    fn future(&mut self, expr: &Expr, place: Place) {
        let wait = |futures: &mut Self| {
            let whole = range(expr);
            let start = if place == Place::Away {
                "move || "
            } else {
                "|| "
            };
            futures.edits.before(whole.start, start);
            if matches!(expr, Expr::Reference(_)) {
                futures.edits.before(whole.start, "(");
                futures.edits.after(whole.end, ")");
            }
            futures.boxed |= matches!(bare(expr), Expr::Path(_) | Expr::Field(_));
            futures.edits.after(whole.end, ".wait_task()");
            futures.count();
        };
        match bare(expr) {
            Expr::Path(_) if self.kind(expr) == Kind::Other && place == Place::Here => wait(self),
            Expr::Field(_) | Expr::Reference(_) if place == Place::Here => {
                self.visit_expr(expr);
                wait(self);
            }
            call @ (Expr::Call(_) | Expr::MethodCall(_)) => {
                if self.gives(call) {
                    self.visit_expr(expr);
                } else if self.starts(call) || !self.is_work(call) && self.unsure(call) {
                    // The call is made here; only the wait is for later.
                    self.boxed = true;
                    self.visit_expr(expr);
                    let whole = range(expr);
                    self.edits.before(whole.start, "{ let a0 = ");
                    self.edits.after(whole.end, "; move || a0.wait_task() }");
                    self.count();
                } else {
                    self.call(call, place);
                }
            }
            _ => self.visit_expr(expr),
        }
    }

    /// Whether `call` changes what it is called on, a name or a field.
    fn changes(&self, call: &Expr) -> bool {
        let Expr::MethodCall(call) = call else {
            return false;
        };
        let name = call.method.to_string();
        is_place(&call.receiver)
            && (self.crates.asyncs.mutable(&name)
                || ["recv", "recv_many", "next", "changed", "tick"].contains(&name.as_str()))
    }

    /// `f(a, b())` as `move || f(a, b)`, with what it is given made first.
    fn call(&mut self, call: &Expr, place: Place) {
        self.settled.insert(key(call));
        let (receiver, given) = match call {
            Expr::Call(call) => (None, &call.args),
            Expr::MethodCall(call) => (Some(&*call.receiver), &call.args),
            _ => return,
        };
        self.count();
        let all: Vec<&Expr> = receiver.into_iter().chain(given).collect();
        let whole = range(call);
        let free = match place {
            Place::Here => all.iter().all(|given| is_pure(given)),
            Place::Away => all.iter().all(|given| is_plain(given)),
        };
        if free {
            let start = match place {
                Place::Here => "|| ",
                Place::Away => "move || ",
            };
            self.edits.before(whole.start, start);
            return self.visit_expr(call);
        }
        // What is called, without its arguments.
        let (callee, mutable) = match call {
            Expr::Call(call) => (self.text[range(&*call.func)].to_string(), false),
            Expr::MethodCall(call) => {
                let open = range(&call.paren_token.span.open()).start;
                let name = &self.text[range(&call.method).start..open];
                let mutable = self.crates.asyncs.mutable(&call.method.to_string());
                (format!("a0.{name}"), mutable)
            }
            _ => return,
        };
        let names: Vec<String> = (0..all.len()).map(|at| format!("a{at}")).collect();
        let borrowed = receiver.is_some_and(|value| {
            is_place(value)
                && !matches!(value, Expr::Path(path) if path.path.is_ident("self"))
                && (place == Place::Here || matches!(value, Expr::Field(_)))
        });
        let mut bound = names.clone();
        if mutable
            && !borrowed
            && receiver.is_some_and(|value| ident(value).as_deref() != Some("self"))
        {
            bound[0] = "mut a0".to_string();
        }
        let (open, close) = if all.len() > 1 { ("(", ")") } else { ("", "") };
        let mut start = format!("{{ let {open}{}{close} = {open}", bound.join(", "));
        if borrowed {
            start.push_str(if mutable { "&mut " } else { "&" });
        }
        let first = range(all[0]);
        self.edits.replace(whole.start..first.start, "");
        self.edits.before(whole.start, start);
        if let (Some(receiver), Some(given)) = (receiver, given.first()) {
            self.edits
                .replace(range(receiver).end..range(given).start, ", ");
        }
        let last = range(all[all.len() - 1]);
        let passed = names[usize::from(receiver.is_some())..].join(", ");
        self.edits.replace(
            last.end..whole.end,
            format!("{close}; move || {callee}({passed}) }}"),
        );
        for given in all {
            self.visit_expr(given);
        }
    }

    /// `join!(a, b)` as `join2(a, b)`.
    fn join(&mut self, call: &syn::Macro) -> bool {
        let given = arguments(call);
        let known = (self.outside(&call.path)).is_some_and(|(from, name)| {
            name == "join" && matches!(from, "tokio" | "futures" | "futures-util")
        });
        let paren = matches!(call.delimiter, syn::MacroDelimiter::Paren(_));
        if !known || !paren || !(2..=6).contains(&given.len()) {
            return false;
        }
        let name = range(&call.path).start..range(&call.bang_token).end;
        self.edits
            .replace(name, format!("tokio::join{}", given.len()));
        for value in &given {
            self.future(value, Place::Here);
        }
        self.count();
        true
    }

    /// Drop `pin_mut!(name);`: only a poll needs it.
    fn pin(&mut self, call: &syn::Macro, whole: Range<usize>) -> bool {
        let known = (self.outside(&call.path)).is_some_and(|(from, name)| {
            matches!(
                (from, name.as_str()),
                ("tokio", "pin") | ("futures" | "futures-util" | "pin-utils", "pin_mut")
            )
        });
        let given = arguments(call);
        let ([value], true) = (given.as_slice(), known) else {
            return false;
        };
        let Some(name) = ident(value) else {
            return false;
        };
        let Some(found) = self.find(&name).filter(|name| name.kind == Kind::Other) else {
            return false;
        };
        if let Some(at) = found.fixed {
            self.edits.before(at, "mut ");
        }
        self.edits.replace(whole_line(self.text, whole), "");
        self.count();
        true
    }

    fn scoped(&mut self, inside: impl FnOnce(&mut Self)) {
        self.scopes.push(HashMap::new());
        inside(self);
        self.scopes.pop();
    }

    fn function(&mut self, signature: &syn::Signature, block: &syn::Block) {
        let scopes = std::mem::take(&mut self.scopes);
        let generics = std::mem::take(&mut self.generics);
        let names = self.names.clone();
        self.names.block(block);
        self.generics.add(signature);
        self.visit_signature(signature);
        self.scoped(|futures| {
            for given in &signature.inputs {
                if let syn::FnArg::Typed(typed) = given {
                    futures.pattern(&Pat::Type(typed.clone()));
                }
            }
            futures.visit_block(block);
        });
        (self.scopes, self.generics, self.names) = (scopes, generics, names);
    }
}

fn is_self(expr: &Expr) -> bool {
    matches!(expr, Expr::Path(path) if path.path.is_ident("self"))
}

fn method(call: &syn::ExprMethodCall, name: &str) -> bool {
    call.method == name
}

/// The names that are awaited, or given to `join!` or `timeout`.
struct Waited<'a, 'b> {
    futures: &'a Futures<'b>,
    names: BTreeSet<String>,
    /// The names that something nearer has.
    hidden: BTreeSet<String>,
}

impl Waited<'_, '_> {
    fn add(&mut self, value: &Expr) {
        self.names
            .extend(ident(value).filter(|name| !self.hidden.contains(name)));
    }

    fn within(&mut self, inside: impl FnOnce(&mut Self)) {
        let hidden = self.hidden.clone();
        inside(self);
        self.hidden = hidden;
    }
}

impl<'ast> Visit<'ast> for Waited<'_, '_> {
    fn visit_expr_await(&mut self, wait: &'ast syn::ExprAwait) {
        self.add(&wait.base);
        visit::visit_expr_await(self, wait);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Expr::Path(path) = &*call.func {
            let known = self.futures.outside(&path.path);
            if known.is_some_and(|(from, name)| from == "tokio" && name == "timeout") {
                if let Some(last) = call.args.last() {
                    self.add(last);
                }
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let joins = (self.futures.outside(&call.path)).is_some_and(|(_, name)| name == "join");
        for given in &arguments(call) {
            if joins {
                self.add(given);
            }
            self.visit_expr(given);
        }
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let Some(init) = &local.init {
            self.visit_local_init(init);
        }
        self.visit_pat(&local.pat);
    }

    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        self.hidden.insert(name.ident.to_string());
        visit::visit_pat_ident(self, name);
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.within(|found| visit::visit_block(found, block));
    }

    // A value comes before the names it is given.
    fn visit_expr_let(&mut self, head: &'ast syn::ExprLet) {
        self.visit_expr(&head.expr);
        self.visit_pat(&head.pat);
    }

    fn visit_expr_if(&mut self, branch: &'ast syn::ExprIf) {
        self.within(|found| visit::visit_expr_if(found, branch));
    }

    fn visit_expr_while(&mut self, each: &'ast syn::ExprWhile) {
        self.within(|found| visit::visit_expr_while(found, each));
    }

    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        self.visit_expr(&each.expr);
        self.within(|found| {
            found.visit_pat(&each.pat);
            found.visit_block(&each.body);
        });
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        self.within(|found| visit::visit_expr_closure(found, closure));
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.within(|found| visit::visit_arm(found, arm));
    }

    fn visit_item(&mut self, _: &'ast syn::Item) {}
}

impl<'ast> Visit<'ast> for Futures<'_> {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if let Some((_, items)) = &module.content {
            self.module(items, |futures| visit::visit_item_mod(futures, module));
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let outer = std::mem::replace(&mut self.owner, type_name(&item.self_ty));
        visit::visit_item_impl(self, item);
        self.owner = outer;
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        let outer = std::mem::replace(&mut self.owner, item.ident.to_string());
        visit::visit_item_trait(self, item);
        self.owner = outer;
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.function(&item.sig, &item.block);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.function(&item.sig, &item.block);
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        match &item.default {
            Some(block) => self.function(&item.sig, block),
            None => self.visit_signature(&item.sig),
        }
    }

    // ---- types ----

    fn visit_type_param_bound(&mut self, bound: &'ast syn::TypeParamBound) {
        if let Some((path, ty)) = output(bound) {
            let (path, ty) = (range(path), range(ty));
            self.edits.replace(path.start..ty.start, "FnOnce() -> ");
            self.edits.replace(ty.end..path.end, "");
            self.count();
        }
        visit::visit_type_param_bound(self, bound);
    }

    fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
        if let Some(last) = path.path.segments.last().filter(|last| last.ident == "Pin") {
            if let Some(boxed) = inner(last).filter(|ty| self.generics.is_future(ty)) {
                let (whole, boxed) = (range(path), range(boxed));
                self.edits.replace(whole.start..boxed.start, "");
                self.edits.replace(boxed.end..whole.end, "");
            }
        }
        visit::visit_type_path(self, path);
    }

    // ---- names ----

    fn visit_block(&mut self, block: &'ast syn::Block) {
        for (at, stmt) in block.stmts.iter().enumerate() {
            let Stmt::Local(local) = stmt else {
                continue;
            };
            let Pat::Ident(name) = &local.pat else {
                continue;
            };
            let mut found = Waited {
                futures: self,
                names: BTreeSet::new(),
                hidden: BTreeSet::new(),
            };
            block.stmts[at + 1..]
                .iter()
                .for_each(|stmt| found.visit_stmt(stmt));
            if found.names.contains(&name.ident.to_string()) {
                self.waited.insert(range(local).start);
            }
        }
        self.scoped(|futures| visit::visit_block(futures, block));
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        let mut kind = Kind::Other;
        if let Some(init) = &local.init {
            let made = bare(&init.expr);
            kind = self.kind(made);
            let work = if self.is_work(made) {
                true
            } else {
                // Only a future is awaited by name, unless it is a task.
                let other = match made {
                    Expr::Call(_) => true,
                    Expr::MethodCall(call) => {
                        let name = call.method.to_string();
                        self.crates.asyncs.method(&name)
                            || !self.crates.functions.contains(&name) && name != "clone"
                    }
                    _ => false,
                };
                other
                    && !starts_early(made)
                    && kind == Kind::Other
                    && !self.starts(made)
                    && !self.unsure(made)
                    && self.waited.contains(&range(local).start)
            };
            if work && init.diverge.is_none() {
                kind = Kind::Future;
                self.call(made, Place::Here);
                // A closure that changes what it holds is called through `mut`.
                if let (Pat::Ident(name), true) = (&local.pat, self.changes(made)) {
                    if name.mutability.is_none() {
                        self.edits.before(range(&name.ident).start, "mut ");
                    }
                }
            } else {
                self.visit_local_init(init);
            }
        }
        match &local.pat {
            Pat::Ident(name) => self.bind(name, kind),
            other => {
                self.pattern(other);
                // `let name: _ = ..`
                if let (Pat::Type(typed), true) = (other, kind != Kind::Other) {
                    if let Pat::Ident(name) = &*typed.pat {
                        self.bind(name, kind);
                    }
                }
            }
        }
        self.visit_pat(&local.pat);
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.scoped(|futures| {
            futures.pattern(&arm.pat);
            visit::visit_arm(futures, arm);
        });
    }

    fn visit_expr_let(&mut self, head: &'ast syn::ExprLet) {
        visit::visit_expr_let(self, head);
        self.pattern(&head.pat);
    }

    fn visit_expr_if(&mut self, branch: &'ast syn::ExprIf) {
        self.scoped(|futures| visit::visit_expr_if(futures, branch));
    }

    fn visit_expr_while(&mut self, each: &'ast syn::ExprWhile) {
        self.scoped(|futures| visit::visit_expr_while(futures, each));
    }

    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        self.visit_expr(&each.expr);
        self.scoped(|futures| {
            futures.pattern(&each.pat);
            futures.visit_block(&each.body);
        });
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        self.scoped(|futures| {
            for given in &closure.inputs {
                futures.pattern(given);
            }
            // shiba does not see through an `Arc` what the closure is to give.
            if let Expr::Call(call) = tail(&closure.body) {
                let boxed = call.func.to_token_stream().to_string() == "Box :: pin";
                if boxed && futures.kind(tail(&closure.body)) == Kind::Future {
                    futures
                        .edits
                        .after(range(call).end, " as Box<dyn FnOnce() -> _ + Send>");
                }
            }
            visit::visit_expr_closure(futures, closure);
        });
    }

    // ---- values ----

    fn visit_expr_async(&mut self, block: &'ast syn::ExprAsync) {
        let body = range(&block.block).start;
        let word = range(&block.async_token);
        let next = block
            .capture
            .as_ref()
            .map_or(body, |word| range(word).start);
        self.edits.replace(word.start..next, "");
        self.edits.before(body, "|| ");
        self.count();
        visit::visit_expr_async(self, block);
    }

    fn visit_expr_await(&mut self, wait: &'ast syn::ExprAwait) {
        let base = bare(&wait.base);
        let end = range(&*wait.base).end;
        let word = range(&wait.await_token);
        // `true` calls the closure; `false` waits for a task.
        let runs = match base {
            Expr::Async(_) => {
                self.edits.before(range(&*wait.base).start, "(");
                self.edits.after(end, ")");
                true
            }
            Expr::Call(_) | Expr::MethodCall(_) => {
                self.settled.insert(key(base));
                let known = self.starts(base) || self.returns(base, &["JoinHandle", "Receiver"]);
                let unsure = !known && !self.gives(base) && self.unsure(base);
                self.boxed |= unsure;
                let task = known || unsure;
                if !task && !self.gives(base) {
                    // A call that waits by itself: R13 drops the `.await`.
                    return visit::visit_expr_await(self, wait);
                }
                !task
            }
            Expr::Macro(_) => return visit::visit_expr_await(self, wait),
            other => self.kind(other) == Kind::Future,
        };
        if runs {
            self.edits.after(end, "()");
            comments::erase(self.text, end..word.end, &self.holders, self.edits);
        } else {
            self.boxed |= !matches!(base, Expr::Call(_) | Expr::Reference(_));
            self.edits.replace(word, "wait_task()");
        }
        self.count();
        visit::visit_expr_await(self, wait);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Expr::Path(path) = &*call.func {
            if path.path.to_token_stream().to_string() == "Box :: pin" {
                if let Some(made) = call.args.first() {
                    if self.kind(made) == Kind::Future {
                        self.edits.replace(range(path), "Box::new");
                    }
                }
            }
            let known = self.outside(&path.path);
            let known = known.map(|(from, name)| (from.to_string(), name));
            let known = known
                .as_ref()
                .map(|(from, name)| (from.as_str(), name.as_str()));
            match (known, call.args.first(), call.args.get(1)) {
                (Some(("tokio" | "tauri", "spawn" | "spawn_local")), Some(work), None) => {
                    return self.future(work, Place::Away);
                }
                (Some(("tokio", "timeout")), Some(limit), Some(work)) => {
                    self.visit_expr(limit);
                    return self.future(work, Place::Here);
                }
                (Some(("futures" | "futures-util", "join_all")), Some(all), None) => {
                    if self.kind(all) == Kind::Tasks {
                        let end = range(all).end;
                        self.edits
                            .after(end, ".map(|task| move || task.wait_task())");
                        self.count();
                    } else if let Expr::MethodCall(map) = all {
                        if let (true, Some(Expr::Closure(each))) =
                            (method(map, "map"), map.args.first())
                        {
                            self.visit_expr(&map.receiver);
                            return self.scoped(|futures| {
                                each.inputs.iter().for_each(|given| futures.pattern(given));
                                match &*each.body {
                                    body @ Expr::Block(_) => futures.visit_expr(body),
                                    body => futures.future(body, Place::Away),
                                }
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if let (true, Some(work)) = (selects::is_task(call), call.args.first()) {
            return self.future(work, Place::Away);
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        if path.path.to_token_stream().to_string() == "std :: future :: pending" {
            self.edits.replace(range(path), "tokio::pending");
        }
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        let call = matches!(expr, Expr::Call(_) | Expr::MethodCall(_));
        if call && !self.settled.contains(&key(expr)) && self.is_work(expr) {
            return self.call(expr, Place::Away);
        }
        visit::visit_expr(self, expr);
    }

    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        match stmt {
            // Never run in Rust: `behaviour` says so.
            Stmt::Expr(call, Some(_)) if self.is_work(call) => {
                if let Expr::Call(made) = call {
                    if ident(&made.func).is_some_and(|name| self.find(&name).is_some()) {
                        let line = call.span().start().line;
                        self.out.differ.push((line, EARLY.to_string()));
                    }
                }
                self.settled.insert(key(call));
            }
            Stmt::Expr(Expr::Macro(call), _) if self.pin(&call.mac, range(stmt)) => return,
            Stmt::Macro(call) if self.pin(&call.mac, range(stmt)) => return,
            _ => {}
        }
        visit::visit_stmt(self, stmt);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        if !self.join(call) {
            for given in &arguments(call) {
                self.visit_expr(given);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;
    use crate::rules::{rewrite, Rewritten};

    fn run(text: &str, standing: bool) -> Rewritten {
        let mut crates = Crate::default();
        for name in ["tokio", "futures", "tauri"] {
            crates.crates.insert(name.into(), name.into());
            if standing {
                crates.standing.insert(name.into());
            }
        }
        let file = syn::parse_file(text).expect("Rust");
        crates.add(&file, text.parse().expect("tokens"));
        crates.asyncs.add(&file, "");
        rewrite(text, &crates).expect("Rust").expect("rewritten")
    }

    fn new(text: &str) -> String {
        run(text, true).text
    }

    /// `body` in a function, beside the project's own `async` functions.
    fn body(body: &str) -> String {
        let own = "async fn work(a: S, b: u8) -> u8 {\n    b\n}\n\
                   impl S {\n    async fn run_all(&self, a: u8) {}\n    async fn edit_all(&mut self) {}\n    async fn stop(&self, a: u8) {}\n}\n\
                   fn made() -> BoxFuture<'static, u8> {\n    x()\n}\n";
        let text = format!("{own}async fn f(s: S, t: &S) {{\n    {body}\n}}\n");
        let out = new(&text);
        let start = out.find("fn f(s: S, t: &S) {\n    ").expect("f") + 24;
        out[start..out.len() - 3].to_string()
    }

    #[test]
    fn blocks_become_closures() {
        for (old, wanted) in [
            ("let a = async move { 1 };\n    a.await;", "let a = move || { 1 };\n    a();"),
            ("let a = async { g().await? }.await;", "let a = (|| { g()? })();"),
            ("let row = |q| {\n        let q = q.a();\n        async move { q }\n    };\n    row(1).await;",
             "let row = |q| {\n        let q = q.a();\n        move || { q }\n    };\n    row(1)();"),
            ("made().await;", "made()();"),
            ("g().await;", "g();"),
            ("work(s, 1).await;", "work(s, 1);"),
        ] {
            assert_eq!(body(old), wanted, "{old}");
        }
    }

    #[test]
    fn tasks_are_waited_for() {
        for (old, wanted) in [
            (
                "let a = tokio::spawn(async move { 1 });\n    a.await.unwrap();",
                "let a = tokio::spawn(move || { 1 });\n    a.wait_task().unwrap();",
            ),
            (
                "tokio::task::spawn_blocking(move || 1).await;",
                "tokio::task::spawn_blocking(move || 1).wait_task();",
            ),
            (
                "s.task.take().unwrap().await;",
                "s.task.take().unwrap().wait_task();",
            ),
            ("(&mut s.task).await;", "(&mut s.task).wait_task();"),
            (
                "assert!(s.await.is_ok());",
                "assert(s.wait_task().is_ok());",
            ),
            (
                "if let Some(f) = x { f.await }",
                "if let Some(f) = x { f.wait_task() }",
            ),
        ] {
            assert_eq!(body(old), wanted, "{old}");
        }
    }

    #[test]
    fn calls_kept_as_futures_become_closures() {
        for (old, wanted) in [
            ("tokio::spawn(work(s, 1));", "tokio::spawn(move || work(s, 1));"),
            ("tokio::spawn(work(s.clone(), n()));",
             "tokio::spawn({ let (a0, a1) = (s.clone(), n()); move || work(a0, a1) });"),
            ("tauri::async_runtime::spawn(s.clone().run_all(1));",
             "tauri::async_runtime::spawn({ let (a0, a1) = (s.clone(), 1); move || a0.run_all(a1) });"),
            ("tokio::spawn(s.clone().edit_all());",
             "tokio::spawn({ let mut a0 = s.clone(); move || a0.edit_all() });"),
            ("let a = t.run_all(1);\n    a.await;", "let a = || t.run_all(1);\n    a();"),
            ("let a = t.run_all(n());\n    a.await;",
             "let a = { let (a0, a1) = (&t, n()); move || a0.run_all(a1) };\n    a();"),
            ("let a = t.db.query(\"q\");\n    tokio::join!(a, g());",
             "let a = || t.db.query(\"q\");\n    tokio::join2(a, || g());"),
            ("let a = tokio::join!(s.stop(1), work(s, n())).0;",
             "let a = tokio::join2(|| s.stop(1), { let (a0, a1) = (s, n()); move || work(a0, a1) }).0;"),
            ("tokio::time::timeout(d, s.stop(1)).await;", "tokio::time::timeout(d, || s.stop(1));"),
            ("tokio::time::timeout(d, rx).await;", "tokio::time::timeout(d, || rx.wait_task());"),
            ("tokio::time::timeout(d, async { 1 }).await;", "tokio::time::timeout(d, || { 1 });"),
            ("futures::future::join_all(v.iter().map(|d| t.stop(d))).await;",
             "futures::future::join_all(v.iter().map(|d| move || t.stop(d)));"),
            ("let v = v.map(|d| {\n        tokio::spawn(async move { d })\n    });\n    futures::future::join_all(v).await;",
             "let v = v.map(|d| {\n        tokio::spawn(move || { d })\n    });\n    futures::future::join_all(v.map(|task| move || task.wait_task()));"),
        ] {
            assert_eq!(body(old), wanted, "{old}");
        }
    }

    #[test]
    fn the_trait_for_boxed_closures_comes_in_where_it_is_used() {
        let old = "//! Doc.\nuse a::B;\nmod m {\n    fn f() {}\n    async fn g(x: B) {\n        x.f.await;\n    }\n}\n";
        let wanted = "//! Doc.\nuse a::B;\nmod m {\n    use tokio::WaitTask;\n    fn f() {}\n    fn g(x: B) {\n        x.f.wait_task();\n    }\n}\n";
        assert_eq!(new(old), wanted);
    }

    #[test]
    fn what_may_be_a_task_or_a_closure_is_waited_for() {
        for (old, wanted) in [
            ("for h in hooks {\n        h(2).await;\n    }", "for h in hooks {\n        h(2).wait_task();\n    }"),
            ("(s.run)(1).await;", "(s.run)(1).wait_task();"),
            ("let _ = all.remove(0).await;", "let _ = all.remove(0).wait_task();"),
            ("let h = all.remove(0);\n    h.await;", "let h = all.remove(0);\n    h.wait_task();"),
            ("let _ = rt::spawn(x).await;", "let _ = rt::spawn(x).wait_task();"),
            ("for h in hooks {\n        tokio::time::timeout(d, h(2)).await;\n    }",
             "for h in hooks {\n        tokio::time::timeout(d, { let a0 = h(2); move || a0.wait_task() });\n    }"),
            ("tokio::spawn(all.remove(0));",
             "tokio::spawn({ let a0 = all.remove(0); move || a0.wait_task() });"),
            ("let _ = std::mem::replace(&mut a, b).await;", "let _ = std::mem::replace(&mut a, b).wait_task();"),
            ("let _ = a.unwrap_or_else(|| b).await;", "let _ = a.unwrap_or_else(|| b).wait_task();"),
            ("let r = q();\n    if let Some(r) = r.await {}", "let r = || q();\n    if let Some(r) = r() {}"),
            ("let r = rx.recv();\n    r.await;", "let mut r = || rx.recv();\n    r();"),
            ("let r = q();\n    for r in r.await {}", "let r = || q();\n    for r in r() {}"),
            ("let a = work(Guard { n: 1 }, 1);\n    a.await;",
             "let a = { let (a0, a1) = (Guard { n: 1 }, 1); move || work(a0, a1) };\n    a();"),
            // Only the second `h` is awaited.
            ("{\n        let h = std::thread::spawn(g);\n        let _ = &h;\n    }\n    let h = q();\n    h.await;",
             "{\n        let h = std::thread::spawn(g);\n        let _ = &h;\n    }\n    let h = || q();\n    h();"),
            ("let h = q(1);\n    let h = q(h);\n    h.await;", "let h = q(1);\n    let h = || q(h);\n    h();"),
            // Made here, since dropping it may do something.
            ("let a = work(Guard(1), 1);\n    a.await;",
             "let a = { let (a0, a1) = (Guard(1), 1); move || work(a0, a1) };\n    a();"),
        ] {
            assert_eq!(body(old), wanted, "{old}");
        }
        let start = "mod server {\n    pub fn start(a: u8) -> JoinHandle<()> {\n        x(a)\n    }\n}\nasync fn f() {\n    let h = server::start(1);\n    h.await;\n}\n";
        let out = new(start);
        assert!(
            out.contains("let h = server::start(1);\n    h.wait_task();"),
            "{out}"
        );
    }

    #[test]
    fn a_name_is_told_by_what_it_belongs_to() {
        let own = "struct A;\nstruct B;\nimpl A {\n    async fn run(&self) {}\n    async fn start(&self) {}\n    async fn go(&self) {\n        AT\n    }\n}\n\
                   impl B {\n    fn run(&self) {}\n    fn give(&self) -> Task {\n        x()\n    }\n}\n\
                   type Task = JoinHandle<()>;\nfn start(a: u8) -> Task {\n    x(a)\n}\n\
                   mod a {\n    pub async fn load() {}\n}\nmod b {\n    pub fn load() -> Task {\n        x()\n    }\n}\n\
                   mod rt {\n    pub use tokio::task::spawn;\n    pub use tokio::time;\n    pub use tokio::time::sleep;\n}\n";
        for (old, wanted) in [
            ("self.run().await;", "self.run();"),
            ("Self::run(self).await;", "Self::run(self);"),
            ("B::run(b).await;", "B::run(b).wait_task();"),
            ("a::load().await;", "a::load();"),
            ("b::load().await;", "b::load().wait_task();"),
            ("start(1).await;", "start(1).wait_task();"),
            (
                "let h = start(1);\n        h.await;",
                "let h = start(1);\n        h.wait_task();",
            ),
            ("b.give().await;", "b.give().wait_task();"),
            ("rt::sleep(d).await;", "rt::sleep(d);"),
            (
                "crate::rt::time::sleep(d).await;",
                "crate::rt::time::sleep(d);",
            ),
            (
                "rt::spawn(async { 1 }).await;",
                "rt::spawn(|| { 1 }).wait_task();",
            ),
            (
                "let two = async |n: i32| n * 2;\n        two(2).await;",
                "let two = |n: i32| n * 2;\n        two(2);",
            ),
            (
                "let one = |n| c.start(n);\n        one(1).await;",
                "let one = |n| c.start(n);\n        one(1);",
            ),
            (
                "let one = |n| c.start(n);\n        let f = one(1);\n        f.await;",
                "let one = |n| c.start(n);\n        let f = || one(1);\n        f();",
            ),
        ] {
            let out = new(&own.replace("AT", old));
            assert!(
                out.contains(&format!("fn go(&self) {{\n        {wanted}\n    }}")),
                "{old}\n{out}"
            );
        }
    }

    #[test]
    fn a_name_is_looked_up_where_it_is_used() {
        let task = "-> JoinHandle<()> {\n    x()\n}";
        let client = "mod client {\n    pub async fn start() {}\n}\n";
        let main = "async fn main() {\n    start().await;\n}\n";
        for text in [
            format!("{client}fn start() {task}\nmod two {{\n    use crate::client::start;\n    async fn go() {{\n        start().await;\n    }}\n}}\n{main}"),
            format!("{client}use client::start;\nasync fn main() {{\n    fn start() {task}\n    start().await;\n}}\n"),
            format!("{client}use crate::server::*;\nfn other() {{\n    fn start() {task}\n}}\n{main}"),
            format!("mod a {{\n    pub mod server {{\n        pub use crate::worker::start;\n    }}\n}}\nmod b {{\n    pub mod server {{\n        pub async fn start() {{}}\n    }}\n}}\nmod worker {{\n    pub fn start() {task}\n}}\nasync fn main() {{\n    a::server::start().await;\n}}\n"),
            format!("trait W {{\n    fn start(&self) {task}\n}}\nmod b {{\n    impl Conn {{\n        async fn start(&self) {{}}\n    }}\n    struct Conn;\n}}\nstruct Conn;\nimpl Conn {{\n    async fn main(&self) {{\n        self.start().await;\n    }}\n}}\n"),
            format!("struct A;\nimpl A {{\n    fn start() {task}\n}}\nasync fn start() {{}}\nasync fn main() {{\n    <A>::start().await;\n}}\n"),
        ] {
            let out = new(&text);
            let main = &out[out.find("fn main").expect("main")..];
            assert!(main.contains("start().wait_task()"), "{out}");
        }
        let two = "fn start() {}\nmod two {\n    use crate::client::start;\n    async fn go() {\n        start().await;\n    }\n}\n";
        let out = new(&format!("{client}{two}"));
        assert!(out.contains("        start();"), "{out}");
        let super_star = "async fn start() {}\nmod tests {\n    use super::*;\n    async fn go() {\n        start().await;\n    }\n}\nmod other {\n    fn start() {}\n}\n";
        let out = new(super_star);
        assert!(out.contains("        start();"), "{out}");
    }

    #[test]
    fn the_standard_library_is_not_the_project() {
        let own = "mod fs {\n    pub async fn remove_file() {}\n}\n";
        for (head, call) in [
            ("", "std::fs::remove_file(p)"),
            ("use std::fs as sf;\n", "sf::remove_file(p)"),
        ] {
            let out = new(&format!(
                "{own}{head}fn main() {{\n    let _ = {call};\n}}\n"
            ));
            assert!(out.contains(&format!("let _ = {call};")), "{out}");
        }
    }

    #[test]
    fn a_closure_that_waits_and_is_not_awaited_is_reported() {
        let out = run(
            "fn f() {\n    let two = async |n: u8| n;\n    two(8);\n}\n",
            true,
        );
        assert_eq!(out.differ.len(), 1, "{:?}", out.differ);
        assert_eq!(out.differ[0].0, 3);
        let out = body("let go = |f| rt.spawn(f);\n    go(1).await;");
        assert_eq!(out, "let go = |f| rt.spawn(f);\n    go(1).wait_task();");
    }

    #[test]
    fn what_may_not_wait_does_not() {
        for (old, wanted) in [
            // Another type's method of that name.
            ("let _ = out.run_all(1);", "let _ = out.run_all(1);"),
            // These count and listen from here on: a compile error, not a late start.
            ("let a = tokio::time::sleep(d);\n    a.await;", "let a = tokio::time::sleep(d);\n    a.wait_task();"),
            ("let a = n.notified();\n    a.await;", "let a = n.notified();\n    a.wait_task();"),
            // An argument is made here, not when the work starts.
            ("let a = work(c.clone(), 1);\n    c.set(2);\n    a.await;",
             "let a = { let (a0, a1) = (c.clone(), 1); move || work(a0, a1) };\n    c.set(2);\n    a();"),
            ("let _ = self.run_all(1);", "let _ = || self.run_all(1);"),
        ] {
            assert_eq!(body(old), wanted, "{old}");
        }
    }

    #[test]
    fn a_pinned_stream_only_needs_mut() {
        assert_eq!(
            body("let s = g();\n    futures::pin_mut!(s);\n    s.next().await;"),
            "let mut s = g();\n    s.next();"
        );
        // A pinned future is still to be waited for.
        let kept = body("let w = async { 1 };\n    tokio::pin!(w);");
        assert!(kept.contains("tokio::pin!(w)"), "{kept}");
    }

    #[test]
    fn types_of_futures_become_types_of_closures() {
        for (old, wanted) in [
            (
                "use std::future::Future;\ntype A<'a> = Pin<Box<dyn Future<Output = u8> + Send + 'a>>;\n",
                "type A<'a> = Box<dyn FnOnce() -> u8 + Send + 'a>;\n",
            ),
            (
                "async fn f<F, G>(run: F) -> u8\nwhere\n    F: Fn(u8) -> G,\n    G: std::future::Future<Output = u8>,\n{\n    run(1).await\n}\n",
                "fn f<F, G>(run: F) -> u8\nwhere\n    F: Fn(u8) -> G,\n    G: FnOnce() -> u8,\n{\n    run(1)()\n}\n",
            ),
            (
                "async fn f(a: impl Future<Output = Vec<u8>> + Send) {\n    a.await;\n}\n",
                "fn f(a: impl FnOnce() -> Vec<u8> + Send) {\n    a();\n}\n",
            ),
            (
                "fn f() {\n    g(|_| Box::pin(async { 1 }));\n}\n",
                "fn f() {\n    g(|_| Box::new(|| { 1 }) as Box<dyn FnOnce() -> _ + Send>);\n}\n",
            ),
            (
                "type H = Arc<dyn Fn(u8) -> BoxFuture<'static, u8> + Send>;\nasync fn f(h: &H, g: Arc<dyn Fn() -> BoxFuture<'static, u8>>) {\n    h(1).await;\n    g().await;\n    let k: H = m();\n    k(1).await;\n}\n",
                "type H = Arc<dyn Fn(u8) -> BoxFuture<'static, u8> + Send>;\nfn f(h: &H, g: Arc<dyn Fn() -> BoxFuture<'static, u8>>) {\n    h(1)();\n    g()();\n    let k: H = m();\n    k(1)();\n}\n",
            ),
        ] {
            assert_eq!(new(old), wanted);
        }
    }

    #[test]
    fn nothing_changes_without_the_package_or_for_other_things() {
        let text = "fn f() {\n    let a = async { 1 };\n    tokio::spawn(a);\n}\n";
        assert_eq!(run(text, false).text, text);
        for same in [
            "fn f() {\n    std::thread::spawn(g(1));\n    timeout(a, g());\n    Box::pin(1);\n}\n",
            "struct A {\n    a: Pin<Box<u8>>,\n    b: Box<dyn Fn() -> u8>,\n}\n",
        ] {
            assert_eq!(new(same), same);
        }
    }

    #[test]
    fn a_local_hides_a_function_only_after_it() {
        let text = "async fn run(a: u8) {}\nfn f() {\n    let run = |op| async move { run(op).await };\n    run(1).await;\n}\n";
        let wanted = "fn run(a: u8) {}\nfn f() {\n    let run = |op| move || { run(op) };\n    run(1)();\n}\n";
        assert_eq!(new(text), wanted);
    }
}
