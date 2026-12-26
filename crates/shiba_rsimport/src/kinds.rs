//! What type an expression has, as far as the declarations near it tell.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use quote::ToTokens;
use syn::visit::{self, Visit};
use syn::{Expr, Pat, Stmt, Type};

use crate::names::{self, Crate};
use crate::rules::range;

/// Where a name of a function gets its type.
enum Kind {
    Type(Type),
    From(Expr),
    Unknown,
}

/// The names a function binds.
type Names = BTreeMap<String, Vec<Kind>>;

pub struct Kinds<'a> {
    crates: &'a Crate,
    /// Each function's place and the names its patterns bind.
    bodies: Vec<(Range<usize>, Names)>,
    /// Each `impl`'s place and type.
    impls: Vec<(Range<usize>, String)>,
    /// The file's fields, by struct and name.
    fields: BTreeMap<(String, String), Type>,
}

impl<'a> Kinds<'a> {
    pub fn of(file: &syn::File, crates: &'a Crate) -> Kinds<'a> {
        let mut kinds = Kinds {
            crates,
            bodies: Vec::new(),
            impls: Vec::new(),
            fields: BTreeMap::new(),
        };
        kinds.visit_file(file);
        kinds
    }

    /// The names the function around `at` binds.
    fn around(&self, at: usize) -> Option<&Names> {
        (self.bodies.iter())
            .filter(|(place, _)| place.contains(&at))
            .min_by_key(|(place, _)| place.len())
            .map(|(_, names)| names)
    }

    fn bound(&self, path: &syn::ExprPath) -> Option<&Vec<Kind>> {
        let name = path.path.get_ident()?.to_string();
        self.around(range(path).start)?.get(&name)
    }

    /// Whether the type of `value` names `word`.
    pub fn is(&self, value: &Expr, word: &str) -> bool {
        self.names(value, word, 8)
    }

    fn names(&self, value: &Expr, word: &str, depth: usize) -> bool {
        let Some(depth) = depth.checked_sub(1) else {
            return false;
        };
        match value {
            Expr::Paren(inner) => self.names(&inner.expr, word, depth),
            Expr::Try(inner) => self.names(&inner.expr, word, depth),
            Expr::Reference(inner) => self.names(&inner.expr, word, depth),
            Expr::Path(path) => match self.bound(path) {
                Some(all) => all.iter().all(|kind| match kind {
                    Kind::Type(ty) => self.has(ty, word),
                    Kind::From(value) => self.names(value, word, depth),
                    Kind::Unknown => false,
                }),
                None => (path.path.segments.last())
                    .is_some_and(|part| self.crates.all_have(&part.ident.to_string(), word)),
            },
            Expr::Field(field) => {
                let syn::Member::Named(name) = &field.member else {
                    return false;
                };
                match self.own(field, name) {
                    Some(ty) => self.has(ty, word),
                    None => self.crates.all_have(&format!(".{name}"), word),
                }
            }
            Expr::Call(call) => match &*call.func {
                Expr::Path(path) => self.made(&path.path, word),
                _ => false,
            },
            Expr::MethodCall(call) => match (call.method.to_string().as_str(), call.args.first()) {
                ("then" | "map" | "and_then", Some(Expr::Closure(made))) => {
                    self.names(tail(&made.body), word, depth)
                }
                // `.map(str::to_string)`: not a `map` of the project.
                ("then" | "map" | "and_then", Some(Expr::Path(path))) => {
                    self.made(&path.path, word)
                }
                (
                    "clone" | "cloned" | "filter" | "or" | "or_else" | "take" | "unwrap" | "expect",
                    _,
                ) => self.names(&call.receiver, word, depth),
                (name, _) => self.crates.all_return(name, word),
            },
            _ => false,
        }
    }

    /// Whether the function `path` gives a `word`.
    fn made(&self, path: &syn::Path, word: &str) -> bool {
        let mut parts = path.segments.iter().rev();
        let made = parts.next().map(|part| part.ident.to_string());
        let of = parts.next().map(|part| part.ident.to_string());
        // `PathBuf::from(..)`
        let new = matches!(made.as_deref(), Some("from" | "new"));
        new && of.as_deref() == Some(word)
            || made.is_some_and(|name| self.crates.all_return(&name, word))
    }

    fn has(&self, ty: &Type, word: &str) -> bool {
        let mut words = BTreeSet::new();
        names::words(ty.to_token_stream(), &mut words);
        self.crates.in_words(&words, word)
    }

    /// The type of `self.name`.
    fn own(&self, field: &syn::ExprField, name: &syn::Ident) -> Option<&Type> {
        if !matches!(&*field.base, Expr::Path(path) if path.path.is_ident("self")) {
            return None;
        }
        let at = range(field).start;
        let (_, owner) = (self.impls.iter()).find(|(place, _)| place.contains(&at))?;
        self.fields.get(&(owner.clone(), name.to_string()))
    }

    /// The type a local is declared with, without `&`.
    pub fn declared(&self, value: &Expr) -> Option<String> {
        let Expr::Path(path) = value else {
            return None;
        };
        let mut found = BTreeSet::new();
        for kind in self.bound(path)? {
            let Kind::Type(ty) = kind else {
                return None;
            };
            let mut ty = ty;
            while let Type::Reference(inner) = ty {
                ty = &inner.elem;
            }
            found.insert(ty.to_token_stream().to_string().replace(' ', ""));
        }
        (found.len() == 1).then(|| found.pop_first())?
    }

    fn function(&mut self, place: Range<usize>, bind: impl FnOnce(&mut Bound)) {
        let mut bound = Bound(BTreeMap::new());
        bind(&mut bound);
        self.bodies.push((place, bound.0));
    }
}

/// What a closure's body gives.
fn tail(body: &Expr) -> &Expr {
    if let Expr::Block(block) = body {
        if let Some(Stmt::Expr(last, None)) = block.block.stmts.last() {
            return last;
        }
    }
    body
}

impl<'ast> Visit<'ast> for Kinds<'_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.function(range(item), |bound| {
            bound.visit_signature(&item.sig);
            bound.visit_block(&item.block);
        });
        visit::visit_item_fn(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.function(range(item), |bound| {
            bound.visit_signature(&item.sig);
            bound.visit_block(&item.block);
        });
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if let Type::Path(path) = &*item.self_ty {
            if let Some(name) = path.path.segments.last() {
                self.impls.push((range(item), name.ident.to_string()));
            }
        }
        visit::visit_item_impl(self, item);
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        for field in &item.fields {
            if let Some(name) = &field.ident {
                let key = (item.ident.to_string(), name.to_string());
                self.fields.insert(key, field.ty.clone());
            }
        }
    }
}

struct Bound(Names);

impl Bound {
    fn add(&mut self, name: &syn::PatIdent, kind: Kind) {
        self.0.entry(name.ident.to_string()).or_default().push(kind);
    }

    /// `Some(x)` of `value`: `x` is of what `value` names.
    fn matched(&mut self, pattern: &Pat, value: &Expr) {
        match (pattern, value) {
            (Pat::Tuple(all), Expr::Tuple(values)) if all.elems.len() == values.elems.len() => {
                for (pattern, value) in all.elems.iter().zip(&values.elems) {
                    self.matched(pattern, value);
                }
            }
            (Pat::TupleStruct(of), _) if of.path.is_ident("Some") || of.path.is_ident("Ok") => {
                match of.elems.first() {
                    Some(Pat::Ident(name)) if of.elems.len() == 1 && name.subpat.is_none() => {
                        self.add(name, Kind::From(value.clone()));
                    }
                    _ => self.visit_pat(pattern),
                }
            }
            _ => self.visit_pat(pattern),
        }
    }
}

impl<'ast> Visit<'ast> for Bound {
    fn visit_local(&mut self, local: &'ast syn::Local) {
        match (&local.pat, &local.init) {
            (Pat::Ident(name), Some(init)) if init.diverge.is_none() => {
                self.add(name, Kind::From((*init.expr).clone()));
            }
            (pattern, Some(init)) => self.matched(pattern, &init.expr),
            (pattern, None) => self.visit_pat(pattern),
        }
        if let Some(init) = &local.init {
            self.visit_local_init(init);
        }
    }

    fn visit_expr_let(&mut self, given: &'ast syn::ExprLet) {
        self.matched(&given.pat, &given.expr);
        self.visit_expr(&given.expr);
    }

    fn visit_pat_type(&mut self, typed: &'ast syn::PatType) {
        match &*typed.pat {
            Pat::Ident(name) => self.add(name, Kind::Type((*typed.ty).clone())),
            pattern => self.visit_pat(pattern),
        }
    }

    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        self.add(name, Kind::Unknown);
        visit::visit_pat_ident(self, name);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &crate::rules::arguments(call) {
            self.visit_expr(argument);
        }
    }

    // A function in a function has its own.
    fn visit_item(&mut self, _: &'ast syn::Item) {}
}
