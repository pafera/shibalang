//! Whether what has an `into_inner` is a lock of `std`: there it is a `Result` in Rust.

use std::collections::BTreeMap;

use quote::ToTokens;
use syn::{Expr, GenericArgument, PathArguments, Type};

use crate::names::{uses, Crate, Held};

/// What is known of a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    /// A `Mutex` or an `RwLock` of `std`, maybe in an `Arc`.
    Lock,
    /// Something else.
    Other,
    Unknown,
}

/// What `into_inner` of `std` and of well-known crates is on, besides locks.
const OTHERS: [&str; 24] = [
    "Cell",
    "RefCell",
    "UnsafeCell",
    "OnceCell",
    "OnceLock",
    "LazyCell",
    "LazyLock",
    "BufReader",
    "BufWriter",
    "LineWriter",
    "IntoInnerError",
    "Cursor",
    "Pin",
    "PoisonError",
    "TryLockError",
    "AtomicBool",
    "AtomicI32",
    "AtomicI64",
    "AtomicU32",
    "AtomicU64",
    "AtomicUsize",
    "AtomicPtr",
    "Request",
    "Response",
];

/// The crates with locks whose `into_inner` gives what they held.
const FOREIGN: [&str; 8] = [
    "tokio",
    "tokio_util",
    "parking_lot",
    "async_std",
    "async_lock",
    "futures",
    "futures_util",
    "spin",
];

/// Whether `path` is of one of those.
pub fn is_foreign(path: &[String]) -> bool {
    path.first()
        .is_some_and(|first| FOREIGN.contains(&first.as_str()))
}

/// What makes a value of the type before it.
const MAKERS: [&str; 4] = ["new", "default", "from", "const_new"];

/// The names one file brings in.
#[derive(Debug, Default, Clone)]
pub struct Scope {
    /// `None` where it brings in two of one name.
    names: BTreeMap<String, Option<Vec<String>>>,
    /// Whether a `use ..::*` may bring in a lock that is not of `std`.
    starred: bool,
}

impl Scope {
    pub fn of(file: &syn::File) -> Scope {
        let mut scope = Scope::default();
        for leaf in uses(file).into_iter().flat_map(|item| item.leaves) {
            if leaf.glob {
                scope.starred |= leaf.path.first().is_none_or(|first| first != "std")
                    && leaf.path.first().is_none_or(|first| first != "super");
                continue;
            }
            let name = leaf.local().to_string();
            let known = scope.names.entry(name).or_insert(Some(leaf.path.clone()));
            if known.as_ref() != Some(&leaf.path) {
                *known = None;
            }
        }
        scope
    }

    /// `path` from its root, as far as this file tells; empty if it is not clear.
    pub fn full(&self, mut path: Vec<String>) -> Vec<String> {
        // One `use` may start with the name of another.
        for _ in 0..8 {
            match path.first().and_then(|first| self.names.get(first)) {
                Some(Some(from)) if from.first() != path.first() => {
                    path = from.iter().chain(&path[1..]).cloned().collect();
                }
                Some(None) => return Vec::new(),
                _ => break,
            }
        }
        path
    }
}

fn parts(path: &syn::Path) -> Vec<String> {
    (path.segments.iter())
        .map(|part| part.ident.to_string())
        .collect()
}

/// The path of a type, of what an `Arc`, `Rc`, `Box` or reference holds.
pub fn held(ty: &Type) -> Vec<String> {
    match ty {
        Type::Reference(inner) => held(&inner.elem),
        Type::Paren(inner) => held(&inner.elem),
        Type::Group(inner) => held(&inner.elem),
        Type::Path(ty) => {
            if let Some(last) = ty.path.segments.last() {
                if ["Arc", "Rc", "Box"].iter().any(|name| last.ident == name) {
                    if let PathArguments::AngleBracketed(given) = &last.arguments {
                        if let Some(GenericArgument::Type(inner)) = given.args.first() {
                            return held(inner);
                        }
                    }
                }
            }
            parts(&ty.path)
        }
        _ => Vec::new(),
    }
}

/// The type the path of a type or of a function in it names, and that function.
fn split(path: &[String]) -> (&[String], Option<&str>) {
    let is_type = |name: &String| name.starts_with(char::is_uppercase);
    match path.iter().rposition(is_type) {
        Some(at) => (&path[..=at], path.get(at + 1).map(String::as_str)),
        None => (&[], path.last().map(String::as_str)),
    }
}

/// What all of them are, if they are the same.
fn same(all: impl IntoIterator<Item = Sort>) -> Sort {
    let mut all = all.into_iter();
    let first = all.next().unwrap_or(Sort::Unknown);
    if all.all(|one| one == first) {
        first
    } else {
        Sort::Unknown
    }
}

impl Crate {
    /// What a type is, by its full path.
    pub fn sort_of_type(&self, path: &[String], scope: &Scope) -> Sort {
        let (Some(first), Some(last)) = (path.first(), path.last()) else {
            return Sort::Unknown;
        };
        if last == "Mutex" || last == "RwLock" {
            return match first.as_str() {
                "std" => Sort::Lock,
                first if FOREIGN.contains(&first) => Sort::Other,
                _ if path.len() > 1 || self.defined.contains(last) || scope.starred => {
                    Sort::Unknown
                }
                // It may come through a `use super::*`.
                _ => match self.imported.get(last) {
                    Some(all)
                        if all
                            .iter()
                            .any(|path| path.first().is_none_or(|first| first != "std")) =>
                    {
                        Sort::Unknown
                    }
                    None if self.starred => Sort::Unknown,
                    _ => Sort::Lock,
                },
            };
        }
        if let Some(words) = self.aliases.get(last) {
            let locks = words.contains("Mutex") || words.contains("RwLock");
            return if locks { Sort::Lock } else { Sort::Unknown };
        }
        let own = self.having.get("into_inner");
        if OTHERS.contains(&last.as_str()) || own.is_some_and(|own| own.contains(last)) {
            return Sort::Other;
        }
        Sort::Unknown
    }

    /// What all the fields or statics of that name are: `.name`, `Type.0`, `NAME`.
    pub fn sort_of_field(&self, name: &str) -> Sort {
        let all = self.outers.get(name).into_iter().flatten();
        same(all.map(|Held(path, scope)| self.sort_of_type(path, scope)))
    }

    /// What all the functions of that name give.
    fn sort_of_function(&self, name: &str) -> Sort {
        let all = self.gives.get(name).into_iter().flatten();
        same(all.map(|Held(path, scope)| self.sort_of_type(path, scope)))
    }

    /// What a call of `path`, in full, gives.
    fn sort_of_call(&self, path: &[String], scope: &Scope) -> Sort {
        let known = |name: &str| self.gives.contains_key(name);
        match split(path) {
            // A function of the project's own.
            ([.., of], Some(function)) if known(&format!("{of}::{function}")) => {
                self.sort_of_function(&format!("{of}::{function}"))
            }
            (ty @ [_, ..], Some(function)) if MAKERS.contains(&function) => {
                self.sort_of_type(ty, scope)
            }
            (ty @ [_, ..], None) => self.sort_of_type(ty, scope),
            // `std::mem::take` is not the project's `take`.
            (_, Some(function)) => match self.sort_of_function(function) {
                Sort::Other if path.len() > 1 => Sort::Unknown,
                sort => sort,
            },
            _ => Sort::Unknown,
        }
    }
}

/// The names a function sees, as far as they are read.
#[derive(Debug, Default, Clone)]
pub struct Locals(BTreeMap<String, (Sort, Option<String>)>);

impl Locals {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    pub fn put(&mut self, name: &impl ToString, sort: Sort, ty: Option<String>) {
        self.0.insert(name.to_string(), (sort, ty));
    }

    /// The name of the type a value is made with: `P` of `P(..)` and `P { .. }`.
    pub fn made_with(&self, value: &Expr) -> Option<String> {
        let path = match value {
            Expr::Struct(value) => parts(&value.path),
            Expr::Call(call) => match &*call.func {
                Expr::Path(path) => parts(&path.path),
                _ => return None,
            },
            Expr::Path(path) => {
                return self.0.get(&path.path.get_ident()?.to_string())?.1.clone();
            }
            Expr::Reference(inner) => return self.made_with(&inner.expr),
            _ => return None,
        };
        // Of `P::pair()` only the function tells.
        let (ty, function) = split(&path);
        ty.last()
            .filter(|_| function.is_none_or(|name| MAKERS.contains(&name)))
            .cloned()
    }

    /// What `value` is, in a method of the type `of`.
    pub fn sort(&self, value: &Expr, of: Option<&str>, crates: &Crate, scope: &Scope) -> Sort {
        let sort = |value: &Expr| self.sort(value, of, crates, scope);
        let block = |block: &syn::Block| match block.stmts.last() {
            Some(syn::Stmt::Expr(last, None)) => sort(last),
            _ => Sort::Unknown,
        };
        match value {
            Expr::Paren(inner) => sort(&inner.expr),
            Expr::Group(inner) => sort(&inner.expr),
            Expr::Reference(inner) => sort(&inner.expr),
            Expr::Block(inner) => block(&inner.block),
            Expr::If(choice) => match &choice.else_branch {
                Some((_, other)) => same([block(&choice.then_branch), sort(other)]),
                None => Sort::Unknown,
            },
            Expr::Match(choice) => same(choice.arms.iter().map(|arm| sort(&arm.body))),
            Expr::Path(path) => {
                let Some(name) = path.path.get_ident().map(ToString::to_string) else {
                    let last = path.path.segments.last().map(|last| last.ident.to_string());
                    return last.map_or(Sort::Unknown, |last| crates.sort_of_field(&last));
                };
                match self.0.get(&name) {
                    Some((sort, _)) => *sort,
                    None if crates.defined.contains(&name) => crates.sort_of_type(&[name], scope),
                    None if name.chars().all(|c| !c.is_lowercase()) => crates.sort_of_field(&name),
                    None if name == "self" => of.map_or(Sort::Unknown, |of| {
                        crates.sort_of_type(&[of.to_string()], scope)
                    }),
                    None => Sort::Unknown,
                }
            }
            Expr::Field(field) => match &field.member {
                syn::Member::Named(name) => crates.sort_of_field(&format!(".{name}")),
                syn::Member::Unnamed(at) => {
                    let is_self = matches!(&*field.base, Expr::Path(path)
                        if path.path.is_ident("self"));
                    let on = if is_self {
                        of.map(ToString::to_string)
                    } else {
                        self.made_with(&field.base)
                    };
                    on.map_or(Sort::Unknown, |on| {
                        crates.sort_of_field(&format!("{on}.{}", at.index))
                    })
                }
            },
            Expr::Struct(value) => crates.sort_of_type(&scope.full(parts(&value.path)), scope),
            // `Arc::try_unwrap(m).unwrap()`
            Expr::Try(exit) => taken(&exit.expr).map_or(Sort::Unknown, sort),
            Expr::MethodCall(call) => match call.method.to_string().as_str() {
                "clone" => sort(&call.receiver),
                "unwrap" | "expect" => taken(&call.receiver).map_or(Sort::Unknown, sort),
                // One of `std` may have that name too.
                method => match crates.sort_of_function(method) {
                    Sort::Other => Sort::Unknown,
                    sort => sort,
                },
            },
            Expr::Call(call) => {
                let Expr::Path(path) = &*call.func else {
                    return Sort::Unknown;
                };
                let path = parts(&path.path);
                let is_shared = path
                    .iter()
                    .rev()
                    .nth(1)
                    .is_some_and(|of| ["Arc", "Rc", "Box"].contains(&of.as_str()));
                let last = path.last().map(String::as_str);
                let swaps = path.ends_with(&["mem".to_string(), "take".to_string()])
                    || path.ends_with(&["mem".to_string(), "replace".to_string()]);
                match call.args.first() {
                    Some(given) if swaps => sort(given),
                    Some(given) if is_shared && matches!(last, Some("new" | "clone")) => {
                        sort(given)
                    }
                    _ if is_shared => Sort::Unknown,
                    _ => crates.sort_of_call(&scope.full(path), scope),
                }
            }
            _ => Sort::Unknown,
        }
    }
}

/// Whether the error of `value` is one of a lock.
pub fn fails(value: &Expr) -> bool {
    match value {
        Expr::MethodCall(call) => {
            let name = call.method.to_string();
            let name = name.strip_prefix("try_").unwrap_or(&name);
            matches!(name, "lock" | "read" | "write" | "into_inner" | "get_mut")
                && call.args.is_empty()
                || name.starts_with("wait")
        }
        Expr::Paren(inner) => fails(&inner.expr),
        Expr::Reference(inner) => fails(&inner.expr),
        _ => false,
    }
}

/// `m` of `Arc::try_unwrap(m)`.
pub fn taken(value: &Expr) -> Option<&Expr> {
    let Expr::Call(call) = value else {
        return None;
    };
    let path = call.func.to_token_stream().to_string().replace(' ', "");
    let ways = [
        "Arc::try_unwrap",
        "Arc::into_inner",
        "Rc::try_unwrap",
        "Rc::into_inner",
    ];
    (ways.iter().any(|way| path.ends_with(way)))
        .then(|| call.args.first())
        .flatten()
}
