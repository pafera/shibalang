//! Code that may compile and then behave differently (docs/design/importer.md §7).

use std::collections::{BTreeMap, BTreeSet};

use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use crate::names::Crate;
use crate::rules::arguments;
use crate::scopes::{picked, Called, Here, Ty};
use crate::writes::{self, Writes};
use crate::{deps, elses, futures, scopes, tree};

/// A line and what may differ there.
pub type Found = Vec<(usize, String)>;

/// Methods of the project's traits on types of others: the type's last name,
/// the method, the trait, the line.
pub type Extensions = Vec<(String, String, String, usize)>;

/// The names of functions that are `async` wherever the project defines them.
#[derive(Debug, Default, Clone)]
pub struct Asyncs {
    free: BTreeMap<String, bool>,
    /// In an `impl` or a trait.
    methods: BTreeMap<String, bool>,
    /// The `async` ones, with how many arguments, and whether that is after a `.`.
    waiting: BTreeSet<(String, usize, bool)>,
    /// The methods with `&mut self`.
    mutable: BTreeSet<String>,
    /// The methods that take `self` by value, and those that borrow it.
    taking: BTreeSet<String>,
    lent: BTreeSet<String>,
    /// The functions and methods of which one is `async`, with how many arguments, and
    /// whether that is as a method.
    some: BTreeSet<(String, usize, bool)>,
    /// The others, with the names of the types they give, without `&`, `Box` and `Pin`.
    gives: BTreeMap<String, BTreeSet<String>>,
    /// The same of the `async` ones.
    waited: BTreeMap<String, BTreeSet<String>>,
    /// What each alias and each renamed import stands for.
    aliases: BTreeMap<String, BTreeSet<String>>,
    /// The type parameters of the `impl` or trait being read.
    params: BTreeSet<String>,
    /// The types with a `Drop` of their own.
    drops: BTreeSet<String>,
    /// The methods of traits.
    traits: BTreeSet<String>,
    /// The type of each constant, and the enum of each variant.
    consts: BTreeMap<String, BTreeSet<String>>,
    /// All types in the type of each constant.
    held: BTreeMap<String, BTreeSet<String>>,
    /// A type of the project is a future, so any function may give one.
    futures: bool,
    /// The types a function gives by value, and those of a type's fields or an alias.
    given: BTreeMap<String, BTreeSet<String>>,
    fields: BTreeMap<String, BTreeSet<String>>,
    /// The type of the `impl` being read.
    owner: Option<String>,
    writes: Writes,
}

impl Asyncs {
    fn method_of(&mut self, signature: &syn::Signature) {
        note(&mut self.methods, signature);
        if signature.asyncness.is_some() {
            let given = signature.inputs.len();
            let name = signature.ident.to_string();
            if matches!(signature.inputs.first(), Some(syn::FnArg::Receiver(_))) {
                self.waiting.insert((name.clone(), given - 1, true));
            }
            self.waiting.insert((name, given, false));
        }
    }

    pub fn add(&mut self, file: &syn::File) {
        self.visit_file(file);
        self.writes.visit_file(file);
    }

    /// Whether dropping a value that `serde` writes may do something, as far as the project's
    /// types tell. `counted`: it reads how many owners an `Arc` has.
    pub fn writes_acting(&self, counted: bool) -> bool {
        let writes = &self.writes;
        writes.hidden
            // `type A = B; impl Drop for A`.
            || (self.drops.iter()).any(|name| self.aliases.contains_key(name))
            || writes.parts.iter().any(|word| self.leads(word, counted, writes::Of::Any))
            || writes.types.iter().any(|word| self.leads(word, counted, writes::Of::Written))
            || writes.maybe.iter().any(|word| self.leads(word, false, writes::Of::Unknown))
    }

    /// Whether what an operator of the project gives may do something when it is dropped.
    pub fn operates_acting(&self) -> bool {
        self.writes.operates || self.writes.given.iter().any(|word| !self.is_plain(word))
    }

    /// Whether a value of `word`, one of `of`, may have something in it whose drop shows.
    fn leads(&self, word: &str, counted: bool, of: writes::Of) -> bool {
        let mut seen = BTreeSet::new();
        let mut left = vec![word];
        while let Some(word) = left.pop() {
            let is_known = self.fields.contains_key(word) || self.aliases.contains_key(word);
            let is_shared = word == "Arc" || word == "Rc";
            if self.drops.contains(word)
                || is_shared && counted
                || !is_known && !is_shared && of.acts(word, is_quiet(word))
            {
                return true;
            }
            if seen.insert(word) {
                let inside = [self.fields.get(word), self.aliases.get(word)];
                left.extend(inside.into_iter().flatten().flatten().map(String::as_str));
            }
        }
        false
    }

    /// Whether every method `name` is `async`, and there is one.
    pub fn method(&self, name: &str) -> bool {
        self.methods.get(name) == Some(&true)
    }

    /// Whether a method `name` with `given` arguments is `async`, and no other one can be
    /// awaited: an awaited call of it is that one, or of an outside type.
    pub fn waits(&self, name: &str, given: usize, dotted: bool) -> bool {
        self.waiting.contains(&(name.to_string(), given, dotted)) && !self.may_give(name)
    }

    /// Whether what a function `name` gives may be awaited, though it is not `async`.
    pub fn may_give(&self, name: &str) -> bool {
        self.futures || self.reaches(self.gives.get(name), is_awaited)
    }

    /// The same, of only the project's own functions.
    pub fn own_gives(&self, name: &str) -> bool {
        let words = self.gives.get(name);
        words.is_some() && self.futures || self.reaches(words, is_awaited)
    }

    /// Whether what an `async` function `name` gives has a `.wait_task()` too, as a
    /// boxed closure does.
    pub fn gives_more(&self, name: &str) -> bool {
        let gives = |name: &str| {
            let words = self.waited.get(name);
            words.is_some() && self.futures
                || self.reaches(words, |word| word == CLOSURE || is_awaited(word))
        };
        self.reaches(Some(&BTreeSet::from([name.to_string()])), gives)
    }

    /// Whether the project has a method `name`.
    pub fn has_method(&self, name: &str) -> bool {
        self.methods.contains_key(name)
    }

    /// Whether a trait has a method `name`.
    pub fn in_trait(&self, name: &str) -> bool {
        self.traits.contains(name)
    }

    /// Whether what the project's functions `name` give drops nothing but memory, if it has any.
    pub fn gives_plain(&self, name: &str) -> Option<bool> {
        let words = self.given.get(name)?;
        Some(words.iter().all(|word| self.is_plain(word)))
    }

    fn is_plain(&self, word: &str) -> bool {
        const PLAIN: [&str; 6] = ["Cow", "Error", "Map", "Path", "Result", "Value"];
        let mut seen = BTreeSet::new();
        let mut left = vec![word];
        while let Some(word) = left.pop() {
            if !seen.insert(word) {
                continue;
            }
            // Dropping an `Arc` changes a count that can be read.
            if self.drops.contains(word) || word == "Arc" || word == "Rc" {
                return false;
            }
            match self.fields.get(word).or_else(|| self.aliases.get(word)) {
                Some(fields) => left.extend(fields.iter().map(String::as_str)),
                None if is_quiet(word) || PLAIN.contains(&word) => {}
                None => return false,
            }
        }
        true
    }

    /// Whether a value that `path` makes, called, drops nothing but memory: one of a type of
    /// the project or of an enum. `None`: it is of another.
    pub fn makes_plain(&self, path: &syn::Path) -> Option<bool> {
        let mut names = path
            .segments
            .iter()
            .rev()
            .map(|part| part.ident.to_string());
        let name = names.next()?;
        // `Self(a)`: of a type that is not known here.
        if name == "Self" {
            return Some(false);
        }
        if let Some(of) = names.next().filter(|of| self.fields.contains_key(of)) {
            return Some(self.is_plain(&of));
        }
        // A struct and a variant may have one name.
        let own = self.fields.contains_key(&name).then_some(&name);
        let variants = self.consts.get(&name).into_iter().flatten();
        let mut of = own.into_iter().chain(variants).peekable();
        of.peek()?;
        Some(of.all(|of| self.is_plain(of)))
    }

    /// Whether the project has a type `name`.
    pub fn has_type(&self, name: &str) -> bool {
        self.fields.contains_key(name)
    }

    /// Whether `Value` is a type or a trait of the project, or a new name for another.
    pub fn has_value(&self) -> bool {
        self.writes.is_value || self.has_type("Value") || self.aliases.contains_key("Value")
    }

    /// Whether all types in `given` drop nothing but memory.
    pub fn are_plain(&self, given: &syn::AngleBracketedGenericArguments) -> bool {
        given.args.iter().all(|one| {
            let mut words = BTreeSet::new();
            if let syn::GenericArgument::Type(ty) = one {
                owned(ty, None, &mut words);
            }
            words.iter().all(|word| self.is_plain(word))
        })
    }

    /// Whether one of `given` is a type of the project.
    pub fn has_own(&self, given: &syn::AngleBracketedGenericArguments) -> bool {
        given.args.iter().any(|one| {
            let mut words = BTreeSet::new();
            if let syn::GenericArgument::Type(ty) = one {
                owned(ty, None, &mut words);
            }
            words.iter().any(|word| self.fields.contains_key(word))
        })
    }

    /// Whether `path` may be a constant or a variant, new wherever it is named, whose drop
    /// does something.
    pub fn is_acting(&self, path: &syn::Path) -> bool {
        let Some(last) = path.segments.last().map(|last| last.ident.to_string()) else {
            return false;
        };
        let types = self.consts.get(&last).into_iter().flatten();
        (types.chain(self.held.get(&last).into_iter().flatten())).any(|of| !self.is_plain(of))
    }

    /// Whether the path `name` is a value whose drop does something.
    pub fn drops(&self, path: &syn::Path) -> bool {
        let drops = |word: &str| self.drops.contains(word);
        let names = path.segments.iter().rev().take(2);
        names.map(|part| part.ident.to_string()).any(|name| {
            let own = BTreeSet::from([name]);
            self.reaches(Some(&own), drops)
                || (own.iter()).any(|name| self.reaches(self.consts.get(name), drops))
        })
    }

    /// Whether one of `words`, or what it is an alias of, is `wanted`.
    fn reaches(&self, words: Option<&BTreeSet<String>>, wanted: impl Fn(&str) -> bool) -> bool {
        let mut seen = BTreeSet::new();
        let mut left: Vec<&String> = words.into_iter().flatten().collect();
        while let Some(word) = left.pop() {
            if wanted(word) {
                return true;
            }
            if seen.insert(word) {
                left.extend(self.aliases.get(word).into_iter().flatten());
            }
        }
        false
    }

    /// Whether a function or a method `name` with `given` arguments is `async`.
    pub fn some(&self, name: &str, given: usize, method: bool) -> bool {
        let own = BTreeSet::from([name.to_string()]);
        self.reaches(Some(&own), |name| {
            self.some.contains(&(name.to_string(), given, method))
        })
    }

    /// Whether every function or every method `name` is `async`.
    pub fn any(&self, name: &str) -> bool {
        self.method(name) || self.free.get(name) == Some(&true)
    }

    /// Whether every method `name` takes `self` by value.
    pub fn takes(&self, name: &str) -> bool {
        self.taking.contains(name) && !self.lent.contains(name)
    }

    /// Whether a method `name` of the project borrows what it is called on.
    pub fn lends(&self, name: &str) -> bool {
        self.lent.contains(name) || self.mutable.contains(name)
    }

    pub fn mutable(&self, name: &str) -> bool {
        self.mutable.contains(name)
    }
}

/// The names of types that can be awaited.
const AWAITED: [&str; 4] = ["JoinHandle", "Receiver", "KeptTask", "impl"];

fn is_awaited(word: &str) -> bool {
    word.ends_with("Future") || AWAITED.contains(&word)
}

/// What `head` calls a closure.
const CLOSURE: &str = "fn";

/// The name of `ty` behind its pointers; `impl` where any type can be, `params` included.
fn head(ty: &syn::Type, params: &BTreeSet<String>) -> Option<String> {
    let open = Some("impl".to_string());
    let bounds = |bounds: &syn::punctuated::Punctuated<syn::TypeParamBound, syn::Token![+]>| {
        const OTHERS: [&str; 6] = ["Any", "Debug", "Display", "Error", "Iterator", "Write"];
        let has = |names: &[&str]| {
            bounds.iter().any(|bound| {
                matches!(bound, syn::TypeParamBound::Trait(bound) if bound.path.segments.last()
                    .is_some_and(|last| names.iter().any(|name| last.ident == name)))
            })
        };
        if has(&["Fn", "FnMut", "FnOnce"]) {
            return Some(CLOSURE.to_string());
        }
        (!has(&OTHERS)).then(|| "impl".to_string())
    };
    match ty {
        syn::Type::Reference(ty) => head(&ty.elem, params),
        syn::Type::Paren(ty) => head(&ty.elem, params),
        syn::Type::Group(ty) => head(&ty.elem, params),
        syn::Type::ImplTrait(ty) => bounds(&ty.bounds),
        syn::Type::TraitObject(ty) => bounds(&ty.bounds),
        syn::Type::Path(path) => {
            let last = path.path.segments.last()?;
            let first = path.path.segments.first()?;
            // `Self::Task`, which is given elsewhere.
            let given = path.path.segments.len() > 1
                && (first.ident == "Self" || params.contains(&first.ident.to_string()));
            if path.qself.is_some() || given || params.contains(&last.ident.to_string()) {
                return open;
            }
            if last.ident == "Box" || last.ident == "Pin" {
                let syn::PathArguments::AngleBracketed(inside) = &last.arguments else {
                    return open;
                };
                return inside.args.iter().find_map(|one| match one {
                    syn::GenericArgument::Type(ty) => head(ty, params),
                    _ => None,
                });
            }
            Some(last.ident.to_string())
        }
        syn::Type::Macro(_) => open,
        syn::Type::FnPtr(_) => Some(CLOSURE.to_string()),
        _ => None,
    }
}

/// The names in `ty`, but for what is behind a `&`. `owner` is `Self`.
pub fn owned(ty: &syn::Type, owner: Option<&str>, words: &mut BTreeSet<String>) {
    struct Owned<'a>(Option<&'a str>, &'a mut BTreeSet<String>);
    impl<'ast> Visit<'ast> for Owned<'_> {
        fn visit_type_reference(&mut self, _: &'ast syn::TypeReference) {}
        fn visit_type_fn_ptr(&mut self, _: &'ast syn::TypeFnPtr) {}
        fn visit_type_trait_object(&mut self, _: &'ast syn::TypeTraitObject) {
            self.1.insert("dyn".to_string());
        }
        fn visit_type_impl_trait(&mut self, _: &'ast syn::TypeImplTrait) {
            self.1.insert("impl".to_string());
        }
        fn visit_type_infer(&mut self, _: &'ast syn::TypeInfer) {
            self.1.insert("_".to_string());
        }
        fn visit_type_path(&mut self, ty: &'ast syn::TypePath) {
            if ty.qself.is_some() {
                self.1.insert("impl".to_string());
            }
            visit::visit_type_path(self, ty);
        }
        fn visit_type_macro(&mut self, _: &'ast syn::TypeMacro) {
            self.1.insert("macro".to_string());
        }
        fn visit_path(&mut self, path: &'ast syn::Path) {
            // `Self::Value`, which is given elsewhere.
            let is_type =
                |first: &syn::PathSegment| first.ident.to_string().starts_with(char::is_uppercase);
            if path.segments.len() > 1 && path.segments.first().is_some_and(is_type) {
                self.1.insert("impl".to_string());
            }
            if let Some(last) = path.segments.last() {
                let name = last.ident.to_string();
                let name = (self.0.filter(|_| name == "Self")).map_or(name, str::to_string);
                // It has none of what it names.
                let is_phantom = name == "PhantomData";
                self.1.insert(name);
                if is_phantom {
                    return;
                }
            }
            visit::visit_path(self, path);
        }
    }
    Owned(owner, words).visit_type(ty);
}

fn note(names: &mut BTreeMap<String, bool>, signature: &syn::Signature) {
    let all = names.entry(signature.ident.to_string()).or_insert(true);
    *all &= signature.asyncness.is_some();
}

impl<'ast> Visit<'ast> for Asyncs {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        note(&mut self.free, &item.sig);
        visit::visit_item_fn(self, item);
    }

    fn visit_signature(&mut self, signature: &'ast syn::Signature) {
        let own = matches!(signature.inputs.first(), Some(syn::FnArg::Receiver(_)));
        let name = signature.ident.to_string();
        if signature.asyncness.is_some() {
            // `A::f(&a)` too.
            let given = signature.inputs.len();
            if own {
                self.some.insert((name.clone(), given - 1, true));
            }
            self.some.insert((name.clone(), given, false));
        }
        let given = self.given.entry(name.clone()).or_default();
        if let syn::ReturnType::Type(_, ty) = &signature.output {
            owned(ty, self.owner.as_deref(), given);
        }
        if let syn::ReturnType::Type(_, ty) = &signature.output {
            let mut params = self.params.clone();
            params.extend((signature.generics.type_params()).map(|one| one.ident.to_string()));
            let gives = if signature.asyncness.is_some() {
                &mut self.waited
            } else {
                &mut self.gives
            };
            let given = gives.entry(name).or_default();
            given.extend(head(ty, &params));
        }
        if let Some(own) = scopes::own(signature) {
            let name = signature.ident.to_string();
            if own == scopes::Own::Changed {
                self.mutable.insert(name.clone());
            }
            if own == scopes::Own::Value {
                self.taking.insert(name);
            } else {
                self.lent.insert(name);
            }
        }
        visit::visit_signature(self, signature);
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        let words = self.consts.entry(item.ident.to_string()).or_default();
        words.extend(head(&item.ty, &BTreeSet::new()));
        let words = self.held.entry(item.ident.to_string()).or_default();
        owned(&item.ty, None, words);
        visit::visit_item_const(self, item);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        for one in &item.variants {
            let words = self.consts.entry(one.ident.to_string()).or_default();
            words.insert(item.ident.to_string());
        }
        let words = self.fields.entry(item.ident.to_string()).or_default();
        for field in item.variants.iter().flat_map(|one| &one.fields) {
            owned(&field.ty, None, words);
        }
        visit::visit_item_enum(self, item);
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        // The name of a unit struct is a value too.
        if matches!(item.fields, syn::Fields::Unit) {
            let words = self.consts.entry(item.ident.to_string()).or_default();
            words.insert(item.ident.to_string());
        }
        let words = self.fields.entry(item.ident.to_string()).or_default();
        for field in &item.fields {
            owned(&field.ty, None, words);
        }
    }

    fn visit_item_type(&mut self, item: &'ast syn::ItemType) {
        let words = self.aliases.entry(item.ident.to_string()).or_default();
        words.extend(head(&item.ty, &BTreeSet::new()));
        let words = self.fields.entry(item.ident.to_string()).or_default();
        owned(&item.ty, None, words);
    }

    fn visit_use_rename(&mut self, name: &'ast syn::UseRename) {
        let words = self.aliases.entry(name.rename.to_string()).or_default();
        words.insert(name.ident.to_string());
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.method_of(&item.sig);
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        self.futures |= item.trait_.as_ref().is_some_and(|(path, _)| {
            let last = path.segments.last();
            last.is_some_and(|last| last.ident == "Future" || last.ident == "IntoFuture")
        });
        if (item.trait_.as_ref()).is_some_and(|(path, _)| {
            path.segments
                .last()
                .is_some_and(|last| last.ident == "Drop")
        }) {
            self.drops.extend(head(&item.self_ty, &BTreeSet::new()));
        }
        for one in &item.items {
            if let syn::ImplItem::Const(one) = one {
                let own = matches!(&one.ty, syn::Type::Path(path) if path.path.is_ident("Self"));
                let ty = if own { &item.self_ty } else { &one.ty };
                let words = self.consts.entry(one.ident.to_string()).or_default();
                words.extend(head(ty, &BTreeSet::new()));
                let owner = head(&item.self_ty, &BTreeSet::new());
                let words = self.held.entry(one.ident.to_string()).or_default();
                owned(&one.ty, owner.as_deref(), words);
            }
        }
        if item.trait_.is_some() {
            self.traits
                .extend(item.items.iter().filter_map(|one| match one {
                    syn::ImplItem::Fn(one) => Some(one.sig.ident.to_string()),
                    _ => None,
                }));
        }
        self.params = (item.generics.type_params())
            .map(|one| one.ident.to_string())
            .collect();
        self.owner = head(&item.self_ty, &BTreeSet::new());
        visit::visit_item_impl(self, item);
        self.owner = None;
        self.params.clear();
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.params = (item.generics.type_params())
            .map(|one| one.ident.to_string())
            .collect();
        visit::visit_item_trait(self, item);
        self.params.clear();
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        self.traits.insert(item.sig.ident.to_string());
        self.method_of(&item.sig);
        visit::visit_trait_item_fn(self, item);
    }
}

pub const HASHED: &str =
    "`HashMap` and `HashSet` iterate in the order of insertion, not a random one";
const CATCH: &str = "`catch_unwind` catches only with `panic = \"unwind\"` in the profile";
const SPLICED: &str =
    "if this is `Vec::splice`, the items are replaced here, not when what it returns is dropped";
const LATER: &str = "`.await` on a value, not a call: the work ran where the value was made, and \
                     nothing waits here";
pub const EARLY: &str =
    "an `async fn` called without `.await` runs here, to its end, not when it is \
                     awaited";
pub const MAYBE: &str =
    "if this is the project's `async` function, it runs here, to its end, not when it \
                     is awaited";
pub const RESUMED: &str =
    "Rust goes on with a future it was given by `&mut`; a closure would start again: make a task of it in `tokio::task_scope`";
pub const TWICE: &str =
    "if this is the project's `async` function, this waits for the task or runs the closure it gives too";
pub const LOST: &str =
    "a `select!`, `timeout` or `abort` that stops the wait of this closure loses the item or state it was given, which a Rust stream keeps";
const VALUE: &str =
    "an `async fn` given as a value: a call of it runs to its end, not when it is awaited";
const TAIL: &str = "the value a block ends with holds a lock or a borrow, which is let go before \
                    the block's locals, not after";
const INNER: &str = "the value this block ends with holds a lock or a borrow, which is let go \
                     at the end of the block, not of the statement it is in";
const KEPT: &str =
    "a `thread_local!` value of the main thread is not dropped when the program ends";
pub const TEMPORARIES: &str =
    "A temporary value in the last expression of a block, or in an `if let` with an `else`, is \
     dropped before the block's locals or the `else`, not after: it matters where a `Drop` has an \
     effect, and there may be more places than the import finds";
pub const IN_JSON: &str =
    "A value in a `json!` object may be dropped after the whole object, not before the next \
     value: it matters where a `Drop` has an effect or the owners of an `Arc` are counted, and \
     the import does not find every such place";
const SCRUTINEE: &str =
    "what this `if let` looks at, such as a lock, is let go before the `else`, not after";

/// Crates whose functions run things beside each other.
const BESIDE: [&str; 8] = [
    "tokio",
    "futures",
    "futures-util",
    "async-std",
    "smol",
    "tauri",
    "tokio-stream",
    "tokio-util",
];

/// What may differ in one file. `edition` is the crate's.
pub fn find(text: &str, crates: &Crate, here: Here<'_>, edition: u16) -> (Found, Extensions) {
    let Ok(file) = tree::parse(text, syn::parse_file) else {
        return (Vec::new(), Vec::new());
    };
    let mut finder = Finder {
        here,
        crates,
        edition,
        awaited: BTreeSet::new(),
        discarded: BTreeSet::new(),
        ends: BTreeSet::new(),
        locals: BTreeMap::new(),
        callees: BTreeSet::new(),
        used: BTreeSet::new(),
        found: Vec::new(),
        extensions: Vec::new(),
    };
    finder.visit_file(&file);
    let Finder {
        mut found,
        extensions,
        ..
    } = finder;
    for (package, item, line) in deps::sites(text, crates) {
        let last = item.rsplit("::").next().unwrap_or(&item);
        let beside = matches!(
            last,
            "join!"
                | "try_join!"
                | "select!"
                | "spawn"
                | "spawn_blocking"
                | "spawn_local"
                | "timeout"
                | "join_all"
                | "try_join_all"
                | "FuturesUnordered"
                | "JoinSet"
        );
        if beside && BESIDE.contains(&package.as_str()) && !crates.standing.contains(&package) {
            let text = if last == "timeout" {
                "`timeout` cut its work short: here the work runs to its end first".to_string()
            } else {
                format!("`{last}` ran things beside each other: without threads they run one after the other")
            };
            found.push((line, text));
        }
    }
    // A `use` says little where the code names it too.
    let imports: BTreeSet<usize> = (file.items.iter())
        .filter(|item| matches!(item, syn::Item::Use(_)))
        .flat_map(|item| item.span().start().line..=item.span().end().line)
        .collect();
    let is_use = |found: &(usize, String)| found.1 == HASHED && imports.contains(&found.0);
    if (found.iter()).any(|one| one.1 == HASHED && !is_use(one)) {
        found.retain(|one| !is_use(one));
    }
    found.sort();
    found.dedup();
    (found, extensions)
}

struct Finder<'a> {
    here: Here<'a>,
    crates: &'a Crate,
    edition: u16,
    /// Where the calls that are awaited start and end.
    awaited: BTreeSet<(usize, usize)>,
    /// The calls that are statements.
    discarded: BTreeSet<(usize, usize)>,
    /// The values that end where the block in them does.
    ends: BTreeSet<(usize, usize)>,
    /// The names that the function binds.
    locals: BTreeMap<String, Ty>,
    /// The paths that are called.
    callees: BTreeSet<usize>,
    /// What is used as something no future is.
    used: BTreeSet<(usize, usize)>,
    found: Found,
    extensions: Extensions,
}

impl Finder<'_> {
    fn say(&mut self, at: &impl Spanned, text: &str) {
        self.found.push((at.span().start().line, text.to_string()));
    }

    /// A block ends with `value`, which is dropped earlier. `sure`: what to say of a lock.
    fn tail(&mut self, value: &syn::Expr, sure: &str) {
        if guards(value) {
            self.say(value, sure);
        } else if self.crates.drops && elses::keeps(value, self.crates) {
            self.say(value, TEMPORARIES);
        }
    }

    fn ends(&mut self, value: &syn::Expr) {
        let place = value.span().byte_range();
        self.ends.insert((place.start, place.end));
    }

    fn awaited(&self, whole: &impl Spanned) -> bool {
        let place = whole.span().byte_range();
        self.awaited.contains(&(place.start, place.end))
    }

    /// Whether the work of an `async` call that is not awaited runs early. `known`: the
    /// call is surely the project's own.
    fn early(&self, call: &impl Spanned, known: bool) -> bool {
        let place = call.span().byte_range();
        // R26 makes a closure of one it knows, unless it is a statement.
        !self.awaited(call)
            && (!futures::stands(self.crates)
                || !known
                || self.discarded.contains(&(place.start, place.end)))
    }

    /// Whether `call`, of something the table does not have, may be an `async` one.
    fn maybe(&self, name: &syn::Ident, call: &impl Spanned, given: usize, method: bool) -> bool {
        let place = call.span().byte_range();
        self.crates.asyncs.some(&name.to_string(), given, method)
            && !self.used.contains(&(place.start, place.end))
    }

    fn uses(&mut self, value: &syn::Expr) {
        let place = bare(value).span().byte_range();
        self.used.insert((place.start, place.end));
    }

    /// Say that the work of `call` runs early, if it is `async` and does.
    fn check(&mut self, called: &Called, name: &syn::Ident, call: &impl Spanned, given: usize) {
        let text = match called {
            Called::Own(function) if function.waits == Some(true) => EARLY,
            // `cfg` picks whether it is.
            Called::Own(function) if function.waits.is_none() => MAYBE,
            Called::Unknown if self.maybe(name, call, given, false) => MAYBE,
            _ => return,
        };
        if self.early(call, text == EARLY) {
            self.say(name, text);
        }
    }

    fn function(&mut self, signature: &syn::Signature, inside: impl FnOnce(&mut Self)) {
        let locals = std::mem::take(&mut self.locals);
        let params = self.here.generics(&signature.generics);
        inside(self);
        (self.locals, self.here.params) = (locals, params);
    }

    /// What `inside` binds is gone after it.
    fn within(&mut self, inside: impl FnOnce(&mut Self)) {
        let locals = self.locals.clone();
        inside(self);
        self.locals = locals;
    }
}

/// `expr` without parentheses.
pub fn bare(mut expr: &syn::Expr) -> &syn::Expr {
    while let syn::Expr::Paren(syn::ExprParen { expr: inner, .. })
    | syn::Expr::Group(syn::ExprGroup { expr: inner, .. }) = expr
    {
        expr = inner;
    }
    expr
}

/// Whether `pat` has a form no future has.
fn takes_apart(pat: &syn::Pat) -> bool {
    match pat {
        syn::Pat::Ident(name) => {
            // `None` is one too.
            name.ident.to_string().starts_with(char::is_uppercase)
        }
        syn::Pat::Wild(_) => false,
        syn::Pat::Paren(inner) => takes_apart(&inner.pat),
        syn::Pat::Type(typed) => {
            takes_apart(&typed.pat)
                || matches!(&*typed.ty, syn::Type::Reference(_) | syn::Type::Tuple(_))
        }
        _ => true,
    }
}

/// Whether `expr` makes a guard and lets it go at its own end.
pub fn guards(expr: &syn::Expr) -> bool {
    struct Guards(bool);
    impl<'ast> Visit<'ast> for Guards {
        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            self.0 |= call.args.is_empty()
                && matches!(
                    call.method.to_string().as_str(),
                    "lock" | "read" | "write" | "borrow" | "borrow_mut"
                );
            visit::visit_expr_method_call(self, call);
        }
        // These have ends of their own.
        fn visit_expr_closure(&mut self, _: &'ast syn::ExprClosure) {}
        fn visit_block(&mut self, _: &'ast syn::Block) {}
    }
    let mut found = Guards(false);
    found.visit_expr(expr);
    found.0
}

/// Whether there are braces with something in them in `tokens`.
fn has_block(tokens: &proc_macro2::TokenStream) -> bool {
    tokens.clone().into_iter().any(|token| match token {
        proc_macro2::TokenTree::Group(group) => {
            let is_block = group.delimiter() == proc_macro2::Delimiter::Brace;
            is_block && !group.stream().is_empty() || has_block(&group.stream())
        }
        _ => false,
    })
}

/// Whether dropping a `ty` can do more than free memory, as far as names tell.
fn may_act(ty: &syn::Type) -> bool {
    let mut words = BTreeSet::new();
    crate::names::words(quote::ToTokens::to_token_stream(ty), &mut words);
    !words.iter().all(|word| is_quiet(word))
}

/// Whether dropping a type of the name frees memory and no more.
fn is_quiet(word: &str) -> bool {
    const QUIET: [&str; 36] = [
        "std",
        "core",
        "alloc",
        "cell",
        "collections",
        "string",
        "vec",
        "option",
        "rc",
        "sync",
        "time",
        "Cell",
        "RefCell",
        "Option",
        "Vec",
        "String",
        "Box",
        "Rc",
        "Arc",
        "HashMap",
        "HashSet",
        "BTreeMap",
        "BTreeSet",
        "VecDeque",
        "Instant",
        "Duration",
        "PathBuf",
        "path",
        "bool",
        "char",
        "str",
        "static",
        "f32",
        "f64",
        "usize",
        "isize",
    ];
    QUIET.contains(&word)
        || (word.strip_prefix(['i', 'u'])).is_some_and(|bits| bits.parse::<u8>().is_ok())
}

impl<'ast> Visit<'ast> for Finder<'_> {
    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for local in crate::locals::of(call).unwrap_or_default() {
            if may_act(&local.ty) {
                self.say(&local.name, KEPT);
            }
        }
        let joins = (call.path.segments.last())
            .is_some_and(|last| last.ident == "join" || last.ident == "try_join");
        let given = arguments(call);
        // Nothing here sees the blocks in it.
        let old = self.edition < 2024 && self.crates.drops;
        if given.is_empty() && old && has_block(&call.tokens) {
            self.say(call, TEMPORARIES);
        }
        for given in &given {
            if joins {
                let place = given.span().byte_range();
                self.awaited.insert((place.start, place.end));
            }
            self.visit_expr(given);
        }
        visit::visit_macro(self, call);
    }

    fn visit_expr(&mut self, value: &'ast syn::Expr) {
        if let syn::Expr::Call(syn::ExprCall { args, .. })
        | syn::Expr::MethodCall(syn::ExprMethodCall { args, .. }) = value
        {
            let called = (self.here).call(value, &|name| self.locals.get(name).cloned());
            // A handler is awaited as soon as it is called.
            if futures::is_flat(&called, value, self.crates) {
                (self.callees).extend(args.iter().map(|given| given.span().byte_range().start));
            }
        }
        let block = match value {
            syn::Expr::Block(value) => Some(&value.block),
            syn::Expr::Unsafe(value) => Some(&value.block),
            _ => None,
        };
        // `visit_block` tells of one with locals.
        if let (Some([before @ .., syn::Stmt::Expr(tail, None)]), true) =
            (block.map(|block| &*block.stmts), self.edition < 2024)
        {
            let place = value.span().byte_range();
            let locals = (before.iter()).any(|stmt| matches!(stmt, syn::Stmt::Local(_)));
            if !locals && !self.ends.contains(&(place.start, place.end)) {
                self.tail(tail, INNER);
            }
        }
        visit::visit_expr(self, value);
    }

    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        if let syn::Stmt::Expr(value, _) = stmt {
            self.ends(value);
        }
        if let syn::Stmt::Expr(value, Some(_)) = stmt {
            let place = value.span().byte_range();
            self.discarded.insert((place.start, place.end));
        }
        visit::visit_stmt(self, stmt);
    }

    fn visit_expr_await(&mut self, wait: &'ast syn::ExprAwait) {
        match bare(&wait.base) {
            base @ (syn::Expr::Call(_) | syn::Expr::MethodCall(_)) => {
                let place = base.span().byte_range();
                self.awaited.insert((place.start, place.end));
            }
            syn::Expr::Macro(_) | syn::Expr::Async(_) => {}
            // R26 makes these calls.
            _ if futures::stands(self.crates) => {}
            _ => self.say(&wait.await_token, LATER),
        }
        visit::visit_expr_await(self, wait);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*call.func {
            if let Some(last) = path.path.segments.last() {
                // R26 makes closures of these, whatever they call.
                if futures::stands(self.crates)
                    && (last.ident == "spawn" || last.ident == "timeout")
                {
                    for given in &call.args {
                        let place = given.span().byte_range();
                        self.awaited.insert((place.start, place.end));
                    }
                }
                self.callees.insert(path.span().byte_range().start);
                let local = path.path.get_ident().is_some_and(|name| {
                    path.qself.is_none() && self.locals.contains_key(&name.to_string())
                });
                if !local {
                    let called = self.here.called(path.qself.as_ref(), &path.path);
                    self.check(&called, &last.ident, call, call.args.len());
                }
                if last.ident == "catch_unwind" {
                    self.say(&last.ident, CATCH);
                }
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let name = call.method.to_string();
        // The methods of a future.
        let of_future = [
            "await",
            "boxed",
            "boxed_local",
            "catch_unwind",
            "clone",
            "fuse",
            "inspect",
            "into",
            "into_future",
            "map",
            "now_or_never",
            "poll",
            "shared",
            "then",
        ];
        if !of_future.contains(&name.as_str()) {
            self.uses(&call.receiver);
        }
        let of = (self.here).type_of(&call.receiver, &|name| self.locals.get(name).cloned());
        if name == "splice"
            && call.args.len() == 2
            && !matches!(self.here.method(&of, &name), Called::Own(_))
        {
            self.say(&call.method, SPLICED);
        }
        match self.here.method(&of, &name) {
            // `tx.send(..)` may be another type's, and a guard has the methods of its value.
            Called::Unknown | Called::Outside(_)
                if self.maybe(&call.method, call, call.args.len(), true)
                    && self.early(call, false) =>
            {
                let own =
                    matches!(&*call.receiver, syn::Expr::Path(path) if path.path.is_ident("self"));
                let sure = !own && name.contains('_') && self.crates.asyncs.method(&name);
                self.say(&call.method, if sure { EARLY } else { MAYBE });
            }
            Called::Unknown => {}
            called => self.check(&called, &call.method, call, call.args.len()),
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        let local =
            (path.path.get_ident()).is_some_and(|name| self.locals.contains_key(&name.to_string()));
        if !local && !self.callees.contains(&path.span().byte_range().start) {
            let called = self.here.called(path.qself.as_ref(), &path.path);
            if matches!(called, Called::Own(function) if function.waits != Some(false)) {
                self.say(path, VALUE);
            }
        }
        visit::visit_expr_path(self, path);
    }

    fn visit_expr_try(&mut self, value: &'ast syn::ExprTry) {
        self.uses(&value.expr);
        visit::visit_expr_try(self, value);
    }

    fn visit_expr_unary(&mut self, value: &'ast syn::ExprUnary) {
        self.uses(&value.expr);
        visit::visit_expr_unary(self, value);
    }

    fn visit_expr_binary(&mut self, value: &'ast syn::ExprBinary) {
        self.uses(&value.left);
        self.uses(&value.right);
        visit::visit_expr_binary(self, value);
    }

    fn visit_expr_cast(&mut self, value: &'ast syn::ExprCast) {
        self.uses(&value.expr);
        visit::visit_expr_cast(self, value);
    }

    fn visit_expr_index(&mut self, value: &'ast syn::ExprIndex) {
        self.uses(&value.expr);
        self.uses(&value.index);
        visit::visit_expr_index(self, value);
    }

    fn visit_expr_field(&mut self, value: &'ast syn::ExprField) {
        self.uses(&value.base);
        visit::visit_expr_field(self, value);
    }

    fn visit_expr_match(&mut self, value: &'ast syn::ExprMatch) {
        if value.arms.iter().any(|arm| takes_apart(&arm.pat)) {
            self.uses(&value.expr);
        }
        visit::visit_expr_match(self, value);
    }

    fn visit_pat_type(&mut self, typed: &'ast syn::PatType) {
        visit::visit_pat_type(self, typed);
        if let syn::Pat::Ident(name) = &*typed.pat {
            let ty = self.here.held(&typed.ty);
            self.locals.insert(name.ident.to_string(), ty);
        }
    }

    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        let outer = self.here.enter(&module.ident);
        visit::visit_item_mod(self, module);
        self.here.leave(outer);
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        let own = self.here.own_trait(&item.ident);
        let outer = std::mem::replace(&mut self.here.owner, own);
        visit::visit_item_trait(self, item);
        self.here.owner = outer;
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.function(&item.sig, |finder| visit::visit_item_fn(finder, item));
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.function(&item.sig, |finder| visit::visit_impl_item_fn(finder, item));
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        self.function(&item.sig, |finder| visit::visit_trait_item_fn(finder, item));
    }

    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        self.locals.insert(name.ident.to_string(), Ty::Unknown);
        visit::visit_pat_ident(self, name);
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.here.block(block);
        if let ([before @ .., syn::Stmt::Expr(tail, None)], true) =
            (block.stmts.as_slice(), self.edition < 2024)
        {
            let locals = before
                .iter()
                .any(|stmt| matches!(stmt, syn::Stmt::Local(_)));
            if locals {
                self.tail(tail, TAIL);
            }
        }
        self.within(|finder| visit::visit_block(finder, block));
        self.here.blocks.pop();
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        // The value does not see the name.
        if let Some(init) = &local.init {
            if takes_apart(&local.pat) {
                self.uses(&init.expr);
            }
            self.ends(&init.expr);
            self.visit_local_init(init);
        }
        let ty = local
            .init
            .as_ref()
            .filter(|_| !picked(&local.attrs))
            .map(|init| (self.here).type_of(&init.expr, &|name| self.locals.get(name).cloned()));
        self.visit_pat(&local.pat);
        if let (syn::Pat::Ident(name), Some(ty)) = (&local.pat, ty) {
            self.locals.insert(name.ident.to_string(), ty);
        }
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        self.ends(&closure.body);
        self.within(|finder| visit::visit_expr_closure(finder, closure));
    }

    // A value does not see the names it is given.
    fn visit_expr_let(&mut self, head: &'ast syn::ExprLet) {
        if takes_apart(&head.pat) {
            self.uses(&head.expr);
        }
        self.visit_expr(&head.expr);
        self.visit_pat(&head.pat);
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.ends(&arm.body);
        self.within(|finder| visit::visit_arm(finder, arm));
    }

    fn visit_expr_while(&mut self, each: &'ast syn::ExprWhile) {
        self.uses(&each.cond);
        self.within(|finder| visit::visit_expr_while(finder, each));
    }

    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        self.uses(&each.expr);
        self.within(|finder| visit::visit_expr_for_loop(finder, each));
    }

    fn visit_expr_if(&mut self, branch: &'ast syn::ExprIf) {
        if let (syn::Expr::Let(head), true) = (
            bare(&branch.cond),
            branch.else_branch.is_some() && self.edition < 2024,
        ) {
            if guards(&head.expr) || elses::passes(head, self.crates) {
                self.say(branch, SCRUTINEE);
            }
        }
        self.uses(&branch.cond);
        self.within(|finder| {
            finder.visit_expr(&branch.cond);
            finder.visit_block(&branch.then_branch);
        });
        if let Some((_, other)) = &branch.else_branch {
            self.ends(other);
            self.visit_expr(other);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let own = item.trait_.as_ref().and_then(|(path, _)| {
            let name = path.segments.last()?.ident.to_string();
            self.crates.defined.contains(&name).then_some(name)
        });
        let mut ty = &*item.self_ty;
        while let syn::Type::Reference(inner) = ty {
            ty = &inner.elem;
        }
        let name = match ty {
            syn::Type::Path(path) => path.path.segments.last().map(|last| last.ident.to_string()),
            syn::Type::Slice(_) => Some("[T]".to_string()),
            _ => None,
        };
        if let (Some(own), Some(name)) = (own, name) {
            if !self.crates.defined.contains(&name) {
                for member in &item.items {
                    if let syn::ImplItem::Fn(member) = member {
                        let method = &member.sig.ident;
                        let line = method.span().start().line;
                        self.extensions
                            .push((name.clone(), method.to_string(), own.clone(), line));
                    }
                }
            }
        }
        let params = self.here.generics(&item.generics);
        let own = self.here.own_type(&item.self_ty);
        let outer = std::mem::replace(&mut self.here.owner, own);
        visit::visit_item_impl(self, item);
        (self.here.owner, self.here.params) = (outer, params);
    }

    fn visit_ident(&mut self, name: &'ast syn::Ident) {
        if name == "HashMap" || name == "HashSet" {
            self.say(name, HASHED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{find, EARLY, LATER, MAYBE, SPLICED, VALUE};
    use crate::names::Crate;
    use crate::scopes::{Calls, Here};

    #[test]
    fn with_a_package_for_tokio_only_a_discarded_call_runs_early() {
        let text = "async fn f() {}\nasync fn g() {\n    let a = f();\n    a.await;\n    f();\n}\n";
        let file = syn::parse_file(text).expect("Rust");
        let at = (0, Vec::new());
        let mut calls = Calls::default();
        calls.add(&file.items, &at);
        let mut crates = Crate::default();
        let found = |crates: &Crate| find(text, crates, Here::new(&calls, at.clone()), 2021).0;
        let line = |line: usize, what: &str| (line, what.to_string());
        assert_eq!(
            found(&crates),
            [line(3, EARLY), line(4, LATER), line(5, EARLY)]
        );
        crates.standing.insert("tokio".into());
        assert_eq!(found(&crates), [line(5, EARLY)]);
    }

    #[test]
    fn a_future_that_nothing_awaits_is_told() {
        let own = "struct A;\nimpl A {\n    async fn save(&self) {}\n}\nstruct B;\nimpl B {\n    fn save(&self) {}\n}\nasync fn run() {}\n";
        let found = |body: &str| {
            let text = format!("{own}fn f(a: &A, b: B) {{ {body} }}\n");
            let file = syn::parse_file(&text).expect("Rust");
            let at = (0, Vec::new());
            let mut calls = Calls::default();
            calls.add(&file.items, &at);
            let mut crates = Crate::default();
            crates.asyncs.add(&file);
            crates.standing.insert("tokio".into());
            find(&text, &crates, Here::new(&calls, at), 2021).0
        };
        let one = |what: &str| vec![(10, what.to_string())];
        assert_eq!(found("a.save();"), one(EARLY));
        assert_eq!(found("x.save();"), one(MAYBE));
        assert_eq!(found("let v = x.map(run);"), one(VALUE));
        assert_eq!(
            found("if let Some(run) = x { run(); } else { run(); }"),
            one(EARLY)
        );
        // R26 makes a closure of it.
        assert_eq!(found("let _ = a.save();"), []);
        // Not `async`, by its type or its use.
        for body in [
            "b.save();",
            "x.save()?;",
            "let Some(y) = x.save() else { return };",
            "x.save(1);",
        ] {
            assert_eq!(found(body), [], "{body}");
        }
    }

    #[test]
    fn a_block_in_a_statement_lets_go_earlier() {
        let found = |body: &str, edition: u16| {
            let text = format!("fn f() {{ {body} }}\n");
            let calls = Calls::default();
            let here = Here::new(&calls, (0, Vec::new()));
            !find(&text, &Crate::default(), here, edition).0.is_empty()
        };
        for body in [
            "match { m.lock().unwrap().pop() } { _ => g() }",
            "g(unsafe { m.lock().unwrap().len() }, 1);",
        ] {
            assert!(found(body, 2021) && !found(body, 2024), "{body}");
        }
        for body in [
            "let a = { m.lock().unwrap().len() };",
            "let a = || { m.lock().unwrap().len() };",
            "let a = if b { m.lock().unwrap().len() } else { m.lock().unwrap().len() };",
            "{ m.lock().unwrap().len() }",
        ] {
            assert!(!found(body, 2021), "{body}");
        }
    }

    #[test]
    fn a_splice_is_told_unless_it_is_the_projects() {
        let text = "struct S;\nimpl S {\n    fn splice(&self, a: u8, b: u8) {}\n}\n\
                    fn f(v: &mut Vec<u8>, s: S) {\n    v.splice(..1, [2]);\n    \
                    s.splice(1, 2);\n    v.splice();\n}\n";
        let file = syn::parse_file(text).expect("Rust");
        let mut calls = Calls::default();
        calls.add(&file.items, &(0, Vec::new()));
        let mut crates = Crate::default();
        crates.add(&file, text.parse().expect("tokens"));
        let found = find(text, &crates, Here::new(&calls, (0, Vec::new())), 2021).0;
        assert_eq!(found, [(6, SPLICED.to_string())]);
    }

    #[test]
    fn without_a_package_what_ran_beside_the_rest_is_told() {
        let text = "async fn f() {\n    tokio::join!(a, b);\n    tokio::spawn(c);\n    \
                    futures::future::join_all(v);\n    tokio::select! {}\n    tokio::time::timeout(d, e);\n}\n";
        let mut crates = Crate::default();
        for name in ["tokio", "futures"] {
            crates.crates.insert(name.into(), name.into());
        }
        let file = syn::parse_file(text).expect("Rust");
        crates.add(&file, text.parse().expect("tokens"));
        let calls = Calls::default();
        let found = |crates: &Crate| {
            let found = find(text, crates, Here::new(&calls, (0, Vec::new())), 2021).0;
            let one = |(line, text): (usize, String)| {
                let name = text.split('`').nth(1).expect("a name").to_string();
                (line, name)
            };
            found.into_iter().map(one).collect::<Vec<_>>()
        };
        let line = |line: usize, name: &str| (line, name.to_string());
        assert_eq!(
            found(&crates),
            [
                line(2, "join!"),
                line(3, "spawn"),
                line(4, "join_all"),
                line(5, "select!"),
                line(6, "timeout")
            ]
        );
        crates.standing.insert("tokio".into());
        assert_eq!(found(&crates), [line(4, "join_all")]);
    }
}
