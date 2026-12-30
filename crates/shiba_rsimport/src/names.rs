//! What the names of a file and of a crate stand for (docs/design/importer.md §5.4 R7).

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use quote::ToTokens;
use syn::visit::{self, Visit};

use crate::behaviour::Asyncs;
use crate::consts::Place;
use crate::held::Shared;
use crate::locks::{self, Scope};
use crate::rules::range;

/// One name a `use` brings in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leaf {
    pub path: Vec<String>,
    pub alias: Option<String>,
    /// `use path::*;`
    pub glob: bool,
}

impl Leaf {
    /// The name the file uses.
    pub fn local(&self) -> &str {
        self.alias
            .as_deref()
            .or(self.path.last().map(String::as_str))
            .unwrap_or_default()
    }
}

/// A `use` item: its place with attributes, what is before `use`, its names.
#[derive(Debug, Clone)]
pub struct Use {
    pub place: Range<usize>,
    pub before: Range<usize>,
    pub leaves: Vec<Leaf>,
}

/// What a `use` brings in.
pub fn leaves(tree: &syn::UseTree) -> Vec<Leaf> {
    let mut leaves = Vec::new();
    flatten(tree, &mut Vec::new(), &mut leaves);
    leaves
}

/// Every `use` of a file, in blocks too.
pub fn uses(file: &syn::File) -> Vec<Use> {
    struct Uses(Vec<Use>);
    impl<'ast> Visit<'ast> for Uses {
        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            let place = range(item);
            let mut leaves = Vec::new();
            flatten(&item.tree, &mut Vec::new(), &mut leaves);
            self.0.push(Use {
                before: place.start..range(&item.use_token).start,
                place,
                leaves,
            });
        }
    }
    let mut found = Uses(Vec::new());
    found.visit_file(file);
    found.0
}

/// What every `use` of a file names, without their places: no span is read.
pub fn used(file: &syn::File) -> Vec<Leaf> {
    struct Used(Vec<Leaf>);
    impl<'ast> Visit<'ast> for Used {
        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            flatten(&item.tree, &mut Vec::new(), &mut self.0);
        }
    }
    let mut found = Used(Vec::new());
    found.visit_file(file);
    found.0
}

/// The names of the crate `package` whose items `use name::*` or `#[macro_use]` brings in.
pub fn starred(file: &syn::File, crates: &Crate, package: &str) -> Vec<String> {
    let globs = (uses(file).into_iter().flat_map(|item| item.leaves))
        .filter(|leaf| leaf.glob && leaf.path.len() == 1)
        .map(|leaf| leaf.path[0].clone());
    let externs = (crate::deps::extern_crates(file).into_iter())
        .filter(|(_, _, macros)| *macros)
        .map(|(name, alias, _)| alias.unwrap_or(name));
    (globs.chain(externs))
        .filter(|head| crates.package(head) == Some(package))
        .collect()
}

pub fn flatten(tree: &syn::UseTree, path: &mut Vec<String>, leaves: &mut Vec<Leaf>) {
    let mut leaf = |name: Option<&syn::Ident>, alias: Option<&syn::Ident>, path: &[String]| {
        let mut path = path.to_vec();
        // `a::{self}` is `a`.
        path.extend(
            name.map(ToString::to_string)
                .filter(|name| name != "self" || path.is_empty()),
        );
        leaves.push(Leaf {
            path,
            alias: alias.map(ToString::to_string),
            glob: name.is_none(),
        });
    };
    match tree {
        syn::UseTree::Path(step) => {
            path.push(step.ident.to_string());
            flatten(&step.tree, path, leaves);
            path.pop();
        }
        syn::UseTree::Name(name) => leaf(Some(&name.ident), None, path),
        syn::UseTree::Rename(name) => leaf(Some(&name.ident), Some(&name.rename), path),
        syn::UseTree::Glob(_) => leaf(None, None, path),
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                flatten(tree, path, leaves);
            }
        }
    }
}

/// A path as written outside `use`, macro arguments included.
#[derive(Debug)]
pub struct Written {
    pub parts: Vec<(String, Range<usize>)>,
    /// Led by `::`.
    pub global: bool,
    /// Followed by `!`.
    pub call: bool,
    /// The brackets of such a call.
    pub body: Option<Range<usize>>,
    /// Followed by `(..)`.
    pub applied: bool,
    /// `<..>` or `::<..>` after it.
    pub generics: Option<Range<usize>>,
    pub line: usize,
    /// In an attribute.
    pub attribute: bool,
    /// `name:` or `name =`: a field or an argument's name.
    pub label: bool,
}

/// Every path of `tokens` outside the ranges in `skip`.
pub fn paths(tokens: TokenStream, skip: &[Range<usize>]) -> Vec<Written> {
    let mut found = Vec::new();
    scan(tokens, skip, false, &mut found);
    found
}

fn is_punct(token: Option<&TokenTree>, ch: char) -> bool {
    matches!(token, Some(TokenTree::Punct(punct)) if punct.as_char() == ch)
}

fn scan(tokens: TokenStream, skip: &[Range<usize>], attribute: bool, found: &mut Vec<Written>) {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    let colons = |at: usize| is_punct(tokens.get(at), ':') && is_punct(tokens.get(at + 1), ':');
    let mut at = 0;
    while at < tokens.len() {
        let place = tokens[at].span().byte_range();
        match &tokens[at] {
            TokenTree::Group(_) if is_quoted(&tokens, at) => at += 1,
            TokenTree::Group(group) => {
                let marked = at > 0 && is_punct(tokens.get(at - 1), '#')
                    || at > 1
                        && is_punct(tokens.get(at - 1), '!')
                        && is_punct(tokens.get(at - 2), '#');
                let inside = attribute || marked && group.delimiter() == Delimiter::Bracket;
                scan(group.stream(), skip, inside, found);
                at += 1;
            }
            TokenTree::Ident(first) if !skip.iter().any(|item| item.contains(&place.start)) => {
                let line = first.span().start().line;
                let member = at > 0
                    && is_punct(tokens.get(at - 1), '.')
                    // `..name` is a range.
                    && !(at > 1 && is_punct(tokens.get(at - 2), '.'));
                let global = at > 1 && colons(at - 2);
                // `<T as A>::B` and `a::<T>::b` go on from what is before them.
                let continues = global && at > 2 && is_punct(tokens.get(at - 3), '>')
                    || at > 0 && is_punct(tokens.get(at - 1), '\'');
                let typed = !global && is_typed(&tokens[..at]);
                let mut parts = vec![(first.to_string(), place)];
                at += 1;
                while colons(at) {
                    let Some(TokenTree::Ident(next)) = tokens.get(at + 2) else {
                        break;
                    };
                    parts.push((next.to_string(), next.span().byte_range()));
                    at += 3;
                }
                if member || continues {
                    continue;
                }
                let open = if colons(at) { at + 2 } else { at };
                let next = tokens.get(at + 1);
                let label = parts.len() == 1
                    && (is_punct(tokens.get(at), ':') && !colons(at)
                        || is_punct(tokens.get(at), '=')
                            && !typed
                            && !is_punct(next, '=')
                            && !is_punct(next, '>'));
                found.push(Written {
                    parts,
                    global,
                    // `a != b` is not a macro.
                    call: is_punct(tokens.get(at), '!') && !is_punct(tokens.get(at + 1), '='),
                    body: (tokens.get(at + 1))
                        .filter(|next| {
                            is_punct(tokens.get(at), '!') && matches!(next, TokenTree::Group(_))
                        })
                        .map(|group| group.span().byte_range()),
                    applied: matches!(tokens.get(at), Some(TokenTree::Group(group))
                        if group.delimiter() == Delimiter::Parenthesis),
                    generics: generics(&tokens, open)
                        .map(|end| tokens[at].span().byte_range().start..end),
                    line,
                    attribute,
                    label,
                });
            }
            _ => at += 1,
        }
    }
}

/// Whether a type is next: `let a: B = c`, `static A: *mut B = c`, `let a: &'b mut C = d`.
fn is_typed(mut before: &[TokenTree]) -> bool {
    loop {
        before = match before {
            [rest @ .., TokenTree::Punct(tick), TokenTree::Ident(_)] if tick.as_char() == '\'' => {
                rest
            }
            [rest @ .., TokenTree::Ident(word)]
                if word == "mut" || word == "const" || word == "dyn" =>
            {
                rest
            }
            [rest @ .., TokenTree::Punct(mark)] if matches!(mark.as_char(), '&' | '*') => rest,
            _ => return is_punct(before.last(), ':'),
        };
    }
}

/// Where the `<..>` that opens at `at` ends.
fn generics(tokens: &[TokenTree], at: usize) -> Option<usize> {
    if !is_punct(tokens.get(at), '<') {
        return None;
    }
    let mut depth = 0;
    for (index, token) in tokens.iter().enumerate().skip(at) {
        if let TokenTree::Punct(punct) = token {
            match punct.as_char() {
                '<' => depth += 1,
                // Not the `>` of `->`.
                '>' if !is_punct(tokens.get(index - 1), '-') => depth -= 1,
                ';' => return None,
                _ => {}
            }
            if depth == 0 {
                return Some(token.span().byte_range().end);
            }
        }
    }
    None
}

/// Every word of `tokens`.
pub fn words(tokens: TokenStream, found: &mut BTreeSet<String>) {
    for token in tokens {
        match token {
            TokenTree::Group(group) => words(group.stream(), found),
            TokenTree::Ident(word) => {
                found.insert(word.to_string());
            }
            TokenTree::Literal(literal) => {
                // `{name:>width$}`.
                let text = literal.to_string();
                let parts = text.split(|ch: char| !(ch == '_' || ch.is_alphanumeric()));
                if text.contains('{') {
                    found.extend(parts.filter(|part| !part.is_empty()).map(str::to_string));
                }
            }
            TokenTree::Punct(_) => {}
        }
    }
}

/// Whether the group at `at` is what `stringify!` makes a string of.
pub fn is_quoted(tokens: &[TokenTree], at: usize) -> bool {
    at > 1
        && is_punct(tokens.get(at - 1), '!')
        && matches!(&tokens[at - 2], TokenTree::Ident(name) if name == "stringify")
}

/// What the rules must know of the whole crate.
#[derive(Debug, Default, Clone)]
pub struct Crate {
    /// Whether some value of the project may do more than free memory when it is dropped.
    pub drops: bool,
    /// Whether that may be one of any type, not only a lock or a file.
    pub owns: bool,
    /// Whether that may be one that `serde` writes.
    pub writes: bool,
    /// Whether an operator may give one.
    pub sums: bool,
    /// Whether an operator, and whether a comparison of two types, may be the project's own.
    pub operates: bool,
    pub compares: bool,
    /// Whether the `get` of a map may give a lock.
    pub lends: bool,
    /// The Cargo package's name and version.
    pub name: String,
    pub version: String,
    /// The package's directory as its program names it: one whose parents have names too.
    pub home: String,
    /// The name each outside crate has in the code, and its Cargo package.
    pub crates: Shared<BTreeMap<String, String>>,
    /// The outside crates that need another name: shiba keeps theirs.
    pub renamed: Shared<BTreeMap<String, String>>,
    /// The project's own crates that a used shiba package's needs leave no name: their new one.
    pub given: Shared<BTreeMap<String, String>>,
    /// The source of the crates that only declare things, by the name the code uses.
    pub bindings: Shared<BTreeMap<String, std::sync::Arc<crate::bindings::Library>>>,
    /// The packages of the project that have such crates, by the name the code uses.
    pub others: Shared<BTreeMap<String, std::sync::Arc<Crate>>>,
    /// The Cargo packages that a bundled package stands in for.
    pub standing: Shared<BTreeSet<String>>,
    /// The functions of a shiba package that was there before that leave nothing to wait
    /// for, by the package's name in the code.
    pub done: Shared<BTreeMap<String, BTreeSet<String>>>,
    /// Those that `std` stands in for, and a bundled package for the rest.
    pub beside: Shared<BTreeSet<String>>,
    /// The functions that a `serialize_with` or `deserialize_with` of the
    /// project names.
    pub wires: Shared<BTreeSet<String>>,
    /// Whether it has a `serialize` or `deserialize` that is not of `serde`.
    pub serdes: bool,
    /// The functions and methods of its own.
    pub functions: Shared<BTreeSet<String>>,
    /// Those that take `self`.
    pub methods: Shared<BTreeSet<String>>,
    /// The types with a `Deref`.
    pub derefs: Shared<BTreeSet<String>>,
    /// The types with each method in an `impl` of their own.
    pub having: Shared<BTreeMap<String, BTreeSet<String>>>,
    /// The types with each method of a trait.
    pub through: Shared<BTreeMap<String, BTreeSet<String>>>,
    /// Every name a path of the crate starts with, or a `use` brings in.
    pub heads: Shared<BTreeSet<String>>,
    /// The types, traits, modules and aliases it defines.
    pub defined: Shared<BTreeSet<String>>,
    /// The length of each constant array of a type, as `Type::NAME`; `None` if two differ.
    pub lengths: Shared<BTreeMap<String, Option<usize>>>,
    /// The variants of its enums.
    pub variants: Shared<BTreeSet<String>>,
    /// Where each name brought in by `use` comes from.
    pub imported: Shared<BTreeMap<String, BTreeSet<Vec<String>>>>,
    /// The paths of `use path::*`.
    pub globs: Shared<BTreeSet<Vec<String>>>,
    /// The words of the type or first value of each static, function, parameter
    /// and local, and of each field by `.name` (`Type.0`): one set for each declaration.
    pub typed: Shared<BTreeMap<String, Vec<BTreeSet<String>>>>,
    /// What each field, by `.name` or `Type.0`, and each static is.
    pub outers: Shared<BTreeMap<String, Vec<Held>>>,
    /// What each function gives.
    pub gives: Shared<BTreeMap<String, Vec<Held>>>,
    /// What each module holds, by its crate root and path.
    pub levels: Shared<BTreeMap<Place, Level>>,
    /// The modules that are there for tests only.
    pub trials: Shared<BTreeSet<Place>>,
    /// Where the locks are that its tests take turns with.
    pub turns: Shared<BTreeSet<String>>,
    /// Whether it names a lock.
    pub locks: bool,
    /// Whether a `use ..::*` is of a crate with locks of its own.
    pub starred: bool,
    /// The words of what each function returns.
    pub returns: Shared<BTreeMap<String, Vec<BTreeSet<String>>>>,
    /// The functions that are `async`, of the whole project.
    pub asyncs: Shared<Asyncs>,
    /// The words of what each `type` alias stands for.
    pub aliases: Shared<BTreeMap<String, BTreeSet<String>>>,
    /// The last name of each type with an `impl From<S>`, and `S` as written.
    pub froms: Shared<BTreeSet<(String, String)>>,
    /// The foreign functions with upper case that other files may name.
    pub foreign: Shared<BTreeSet<String>>,
    /// What else has a name with upper case: functions with a body, locals, constants.
    pub bodies: Shared<BTreeSet<String>>,
    /// Every word of the code.
    pub words: Shared<BTreeSet<String>>,
    /// When something writes TypeScript of its types.
    pub described: crate::specta::When,
    /// The Cargo package of each name that the packages of the project have for an outside
    /// crate, unless two differ.
    pub outside: Shared<BTreeMap<String, String>>,
    /// Whether the project has `serde_json` keep the keys of an object in order.
    pub ordered: bool,
}

struct Lengths<'a>(&'a mut BTreeMap<String, Option<usize>>);

impl<'ast> Visit<'ast> for Lengths<'_> {
    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let syn::Type::Path(of) = &*item.self_ty else {
            return;
        };
        for inner in &item.items {
            let syn::ImplItem::Const(inner) = inner else {
                continue;
            };
            let length = match (&inner.ty, &inner.expr) {
                (syn::Type::Array(ty), _) => match &ty.len {
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Int(length),
                        ..
                    }) => length.base10_parse().ok(),
                    _ => None,
                },
                (syn::Type::Reference(_), syn::Expr::Reference(list)) => match &*list.expr {
                    syn::Expr::Array(list) => (!list.to_token_stream().to_string().contains("cfg"))
                        .then_some(list.elems.len()),
                    _ => None,
                },
                _ => None,
            };
            if let Some(last) = of.path.segments.last() {
                (self.0.entry(format!("{}::{}", last.ident, inner.ident)))
                    .and_modify(|known| *known = known.filter(|known| length == Some(*known)))
                    .or_insert(length);
            }
        }
    }
}

impl Crate {
    /// Add one file of the crate.
    pub fn add(&mut self, file: &syn::File, tokens: TokenStream) {
        let text = tokens.to_string();
        words(tokens.clone(), &mut self.words);
        self.locks |= text.contains("Mutex") || text.contains("RwLock");
        let uses = uses(file);
        let skip: Vec<_> = uses.iter().map(|item| item.place.clone()).collect();
        for path in paths(tokens, &skip) {
            self.heads
                .extend(path.parts.into_iter().next().map(|(name, _)| name));
        }
        self.starred |= (uses.iter().flat_map(|item| &item.leaves))
            .any(|leaf| leaf.glob && locks::is_foreign(&leaf.path));
        for item in uses {
            for leaf in item.leaves {
                if leaf.glob {
                    self.globs.insert(leaf.path);
                    continue;
                }
                let local = leaf.local().to_string();
                self.heads.insert(local.clone());
                self.imported.entry(local).or_default().insert(leaf.path);
            }
        }
        Defined {
            names: &mut self.defined,
            parameters: true,
        }
        .visit_file(file);
        Variants(&mut self.variants).visit_file(file);
        crate::foreign::shared(file, self);
        Lengths(&mut self.lengths).visit_file(file);
        Typed(self).visit_file(file);
        let mut sorts = Sorts {
            scope: Scope::of(file),
            of: None,
            crates: self,
        };
        sorts.visit_file(file);
    }

    /// Whether every `name` of the crate has a type that names `word`.
    pub fn all_have(&self, name: &str, word: &str) -> bool {
        (self.typed.get(name)).is_some_and(|all| all.iter().all(|words| self.in_words(words, word)))
    }

    /// Whether every function `name` of the crate returns a type that names `word`.
    pub fn all_return(&self, name: &str, word: &str) -> bool {
        (self.returns.get(name))
            .is_some_and(|all| all.iter().all(|words| self.in_words(words, word)))
    }

    /// Whether `word` is in `words`, or in what an alias or a renamed import there stands for.
    pub fn in_words(&self, words: &BTreeSet<String>, word: &str) -> bool {
        let is_word = |path: &Vec<String>| path.last().is_some_and(|last| last == word);
        words.contains(word)
            || (words.iter().filter_map(|other| self.imported.get(other)))
                .any(|paths| paths.iter().any(is_word))
            || (words.iter().filter_map(|other| self.aliases.get(other)))
                .any(|words| words.contains(word))
    }

    /// Notes what the modules of `file`, which is `path` in the crate root `walk`, hold.
    pub fn note(&mut self, walk: usize, path: &[String], file: &syn::File) {
        self.level(&(walk, path.to_vec()), &file.items);
    }

    fn level(&mut self, place: &Place, items: &[syn::Item]) {
        let mut level = Level::default();
        for item in items {
            let sure = |attrs: &[syn::Attribute]| !attrs.iter().any(|a| a.path().is_ident("cfg"));
            if let Some((name, vis, attrs)) = defined(item) {
                let seen = Seen::new(vis, &place.1, sure(attrs));
                level.names.entry(name.to_string()).or_default().push(seen);
            }
            match item {
                syn::Item::Enum(item) => {
                    level.enums.insert(item.ident.to_string());
                }
                syn::Item::Use(item) => {
                    let seen = Seen::new(&item.vis, &place.1, sure(&item.attrs));
                    let mut leaves = Vec::new();
                    flatten(&item.tree, &mut Vec::new(), &mut leaves);
                    for leaf in leaves {
                        if leaf.glob {
                            level.globs.push((leaf.path, seen.clone()));
                        } else {
                            let names = level.names.entry(leaf.local().to_string());
                            names.or_default().push(seen.clone());
                        }
                    }
                }
                syn::Item::Mod(item) => {
                    if crate::turns::tested(&item.attrs) {
                        let mut module = place.clone();
                        module.1.push(item.ident.to_string());
                        self.trials.insert(module);
                    }
                    if let Some((_, items)) = &item.content {
                        let mut inner = place.clone();
                        inner.1.push(item.ident.to_string());
                        self.level(&inner, items);
                    }
                }
                _ => {}
            }
        }
        // Two of one path are under a `#[cfg]` each: only one of them is there.
        if let Some(other) = self.levels.remove(place) {
            level.enums.extend(other.enums);
            level.globs.extend(other.globs);
            for (name, seen) in other.names {
                level.names.entry(name).or_default().extend(seen);
            }
            let names = level.names.values_mut().flatten();
            for seen in names.chain(level.globs.iter_mut().map(|(_, seen)| seen)) {
                seen.sure = false;
            }
        }
        self.levels.insert(place.clone(), level);
    }

    /// Whether the module `at` has `name`, by its own items or a `use`; `None` when it cannot
    /// tell. `askers` are the modules that must all see it: the one that asks, and those whose
    /// globs lead here.
    fn holds(&self, at: &Place, askers: &Askers, name: &str, been: &mut Been) -> Option<bool> {
        if !been.insert((at.1.clone(), askers.clone())) {
            return Some(false);
        }
        let level = self.levels.get(at)?;
        let mut found = Some(false);
        for seen in level.names.get(name).into_iter().flatten() {
            if seen.by(askers) {
                if seen.sure {
                    return Some(true);
                }
                found = None;
            }
        }
        for (path, seen) in level.globs.iter().filter(|(_, seen)| seen.by(askers)) {
            match self.glob(at, askers, path, name, been) {
                Some(true) if seen.sure => return Some(true),
                Some(false) => {}
                _ => found = None,
            }
        }
        found
    }

    /// Whether `use path::*` in the module `at` brings in `name` for `askers`.
    fn glob(
        &self,
        at: &Place,
        askers: &Askers,
        path: &[String],
        name: &str,
        been: &mut Been,
    ) -> Option<bool> {
        let mut to = at.clone();
        for (index, part) in path.iter().enumerate() {
            match part.as_str() {
                "std" | "core" | "alloc" if index == 0 => return Some(false),
                "crate" => to.1.clear(),
                "self" => {}
                "super" => {
                    to.1.pop()?;
                }
                _ => {
                    // The variants of an enum are no modules.
                    if index + 1 == path.len() && self.is_enum(part) {
                        return Some(false);
                    }
                    to.1.push(part.clone());
                }
            }
        }
        let mut askers = askers.clone();
        askers.insert(at.1.clone());
        self.holds(&to, &askers, name, been)
    }

    /// Whether `name` is an enum wherever the crate names it.
    fn is_enum(&self, name: &str) -> bool {
        let mut levels = self.levels.iter();
        !self.crates.contains_key(name)
            && self.levels.values().any(|level| level.enums.contains(name))
            && !levels.any(|(place, _)| place.1.last().is_some_and(|last| last == name))
            && (self.imported.get(name)).is_none_or(|paths| {
                paths
                    .iter()
                    .all(|path| path.last().is_some_and(|p| p == name))
            })
    }

    /// The crate as `file`, the module `path` of the crate root `walk`, sees it, when that
    /// differs: `mod config` of the project hides the crate `config` only where it is
    /// declared or imported.
    ///
    /// With it are the crates that stay hidden though the file may mean them.
    pub fn seen_from(
        &self,
        walk: usize,
        path: &[String],
        file: &syn::File,
    ) -> (Option<Crate>, Vec<String>) {
        let hidden: Vec<&String> = (self.crates.keys())
            .filter(|head| self.defined.contains(*head) && self.package(head).is_none())
            .collect();
        if hidden.is_empty() {
            return (None, Vec::new());
        }
        let mut parts = Parts {
            place: (walk, path.to_vec()),
            ..Parts::default()
        };
        Defined {
            names: &mut parts.names,
            parameters: true,
        }
        .visit_file(file);
        parts.visit_file(file);
        let mut own = self.clone();
        let mut unsure = Vec::new();
        for head in hidden {
            let holds =
                |at: &Place| self.holds(at, &Askers::from([at.1.clone()]), head, &mut Been::new());
            let whole = holds(&(walk, path.to_vec()));
            if whole == Some(true) {
                continue;
            }
            let part = parts.names.contains(head)
                || parts.modules.iter().any(|at| holds(at) != Some(false))
                || (parts.globs.iter()).any(|(at, path)| {
                    self.glob(at, &Askers::new(), path, head, &mut Been::new()) != Some(false)
                });
            if whole.is_none() || part {
                unsure.push(head.clone());
                continue;
            }
            own.defined.remove(head);
            own.imported.remove(head);
        }
        (Some(own), unsure)
    }

    /// Whether `path` is a function of `done`.
    pub fn is_done(&self, path: &[String]) -> bool {
        let [head, .., name] = path else { return false };
        self.done
            .get(head)
            .is_some_and(|names| names.contains(name))
    }

    /// The Cargo package a path's first name stands for.
    pub fn package(&self, head: &str) -> Option<&str> {
        if self.defined.contains(head) {
            return None;
        }
        let package = self.crates.get(head)?;
        // `use crate::helpers as serde_json;` in any file: it may be that.
        let same = |path: &Vec<String>| match path.as_slice() {
            [name] => self.crates.get(name) == Some(package),
            // `use anyhow::anyhow;` brings in a macro.
            [first, .., last] => {
                (matches!(first.as_str(), "crate" | "self" | "super") || first == head)
                    && last == head
            }
            [] => false,
        };
        let own = self.imported.get(head);
        own.is_none_or(|paths| paths.iter().all(same))
            .then_some(package)
    }
}

/// Whether it has the name of a method of `serde`.
fn is_serde(signature: &syn::Signature) -> bool {
    signature.ident == "serialize" || signature.ident == "deserialize"
}

/// What a field, a static or a function has: the full path of a type, and the file's names.
#[derive(Debug, Clone)]
pub struct Held(pub Vec<String>, pub Scope);

/// Finds what each field and static is and what each function gives.
struct Sorts<'a> {
    crates: &'a mut Crate,
    scope: Scope,
    of: Option<String>,
}

impl Sorts<'_> {
    fn held(&self, ty: &syn::Type) -> Held {
        let mut path = locks::held(ty);
        if let ([only], Some(of)) = (path.as_slice(), &self.of) {
            if only == "Self" {
                path = vec![of.clone()];
            }
        }
        Held(self.scope.full(path), self.scope.clone())
    }

    fn field(&mut self, name: String, ty: &syn::Type) {
        let held = self.held(ty);
        self.crates.outers.entry(name).or_default().push(held);
    }
}

impl<'ast> Visit<'ast> for Sorts<'_> {
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        for (at, field) in item.fields.iter().enumerate() {
            match &field.ident {
                Some(name) => self.field(format!(".{name}"), &field.ty),
                None => self.field(format!("{}.{at}", item.ident), &field.ty),
            }
        }
    }

    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        for field in &variant.fields {
            if let Some(name) = &field.ident {
                self.field(format!(".{name}"), &field.ty);
            }
        }
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        self.field(item.ident.to_string(), &item.ty);
        visit::visit_item_static(self, item);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let of = locks::held(&item.self_ty).pop();
        let outer = std::mem::replace(&mut self.of, of);
        visit::visit_item_impl(self, item);
        self.of = outer;
    }

    fn visit_signature(&mut self, signature: &'ast syn::Signature) {
        let held = match &signature.output {
            syn::ReturnType::Type(_, ty) => self.held(ty),
            syn::ReturnType::Default => Held(Vec::new(), Scope::default()),
        };
        let gives = &mut self.crates.gives;
        if let Some(of) = &self.of {
            let name = format!("{of}::{}", signature.ident);
            gives.entry(name).or_default().push(held.clone());
        }
        let all = gives.entry(signature.ident.to_string());
        all.or_default().push(held);
    }
}

struct Typed<'a>(&'a mut Crate);

impl Typed<'_> {
    fn add(&mut self, name: &impl ToString, of: &impl ToTokens) {
        let mut found = BTreeSet::new();
        words(of.to_token_stream(), &mut found);
        let all = self.0.typed.entry(name.to_string()).or_default();
        if !all.contains(&found) {
            all.push(found);
        }
    }

    fn pattern(&mut self, pattern: &syn::Pat, of: &impl ToTokens) {
        if let syn::Pat::Ident(name) = pattern {
            self.add(&name.ident, of);
        }
    }
}

impl<'ast> Visit<'ast> for Typed<'_> {
    fn visit_field(&mut self, field: &'ast syn::Field) {
        if let Some(name) = &field.ident {
            self.add(&format!(".{name}"), &field.ty);
        }
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        if let syn::Fields::Unnamed(fields) = &item.fields {
            for (at, field) in fields.unnamed.iter().enumerate() {
                self.add(&format!("{}.{at}", item.ident), &field.ty);
            }
        }
        visit::visit_item_struct(self, item);
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.0.serdes |= (item.items.iter())
            .any(|item| matches!(item, syn::TraitItem::Fn(item) if is_serde(&item.sig)));
        visit::visit_item_trait(self, item);
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        self.add(&item.ident, &item.ty);
        visit::visit_item_static(self, item);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        self.0.serdes |= item.trait_.is_none()
            && (item.items.iter())
                .any(|item| matches!(item, syn::ImplItem::Fn(item) if is_serde(&item.sig)));
        if let (Some((of, _)), syn::Type::Path(ty)) = (&item.trait_, &*item.self_ty) {
            let source = of.segments.last().filter(|last| last.ident == "From");
            if of.segments.last().is_some_and(|last| last.ident == "Deref") {
                let on = ty.path.segments.last().map(|last| last.ident.to_string());
                self.0.derefs.extend(on);
            }
            if let (Some(last), Some(ty)) = (source, ty.path.segments.last()) {
                if let syn::PathArguments::AngleBracketed(given) = &last.arguments {
                    let source = given.args.to_token_stream().to_string();
                    self.0.froms.insert((ty.ident.to_string(), source));
                }
            }
        }
        if let syn::Type::Path(ty) = &*item.self_ty {
            let having = match item.trait_ {
                None => &mut self.0.having,
                Some(_) => &mut self.0.through,
            };
            let on = ty.path.segments.last().map(|last| last.ident.to_string());
            for item in &item.items {
                if let (syn::ImplItem::Fn(item), Some(on)) = (item, &on) {
                    let all = having.entry(item.sig.ident.to_string());
                    all.or_default().insert(on.clone());
                }
            }
        }
        visit::visit_item_impl(self, item);
    }

    fn visit_item_type(&mut self, item: &'ast syn::ItemType) {
        let all = self.0.aliases.entry(item.ident.to_string()).or_default();
        words(item.ty.to_token_stream(), all);
    }

    fn visit_signature(&mut self, signature: &'ast syn::Signature) {
        self.0.functions.insert(signature.ident.to_string());
        if signature.receiver().is_some() {
            self.0.methods.insert(signature.ident.to_string());
        }
        self.add(&signature.ident, &signature.output);
        let mut found = BTreeSet::new();
        words(signature.output.to_token_stream(), &mut found);
        let all = self
            .0
            .returns
            .entry(signature.ident.to_string())
            .or_default();
        all.push(found);
        visit::visit_signature(self, signature);
    }

    fn visit_pat_type(&mut self, typed: &'ast syn::PatType) {
        self.pattern(&typed.pat, &typed.ty);
        visit::visit_pat_type(self, typed);
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let Some(init) = &local.init {
            self.pattern(&local.pat, &init.expr);
        }
        visit::visit_local(self, local);
    }
}

struct Variants<'a>(&'a mut BTreeSet<String>);

impl<'ast> Visit<'ast> for Variants<'_> {
    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        self.0.insert(variant.ident.to_string());
        visit::visit_variant(self, variant);
    }
}

/// The types, traits, modules and aliases that one file defines.
pub fn defined_in(file: &syn::File) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    Defined {
        names: &mut names,
        parameters: false,
    }
    .visit_file(file);
    names
}

/// What a module holds.
#[derive(Debug, Clone, Default)]
pub struct Level {
    /// The types, modules and imports, and who sees each.
    names: BTreeMap<String, Vec<Seen>>,
    enums: BTreeSet<String>,
    /// The path of each `use ..::*`, and who sees what it brings in.
    globs: Vec<(Vec<String>, Seen)>,
}

type Askers = BTreeSet<Vec<String>>;
type Been = BTreeSet<(Vec<String>, Askers)>;

/// The module that, with those in it, sees a name.
#[derive(Debug, Clone)]
struct Seen {
    within: Vec<String>,
    /// Not under a `#[cfg]`.
    sure: bool,
}

impl Seen {
    fn new(vis: &syn::Visibility, at: &[String], sure: bool) -> Self {
        let within = match vis {
            syn::Visibility::Public(_) => Vec::new(),
            syn::Visibility::Inherited => at.to_vec(),
            syn::Visibility::Restricted(vis) => {
                let mut within = at.to_vec();
                for part in &vis.path.segments {
                    match part.ident.to_string().as_str() {
                        "crate" => within.clear(),
                        "self" => {}
                        "super" => {
                            within.pop();
                        }
                        name => within.push(name.to_string()),
                    }
                }
                within
            }
        };
        Self { within, sure }
    }

    fn by(&self, askers: &Askers) -> bool {
        askers.iter().all(|asker| asker.starts_with(&self.within))
    }
}

/// What only a part of a file sees: a `mod name { .. }` or a block.
#[derive(Default)]
struct Parts {
    /// The module that the walk is in.
    place: Place,
    names: BTreeSet<String>,
    modules: Vec<Place>,
    /// The path of each `use ..::*` in a block, and its module.
    globs: Vec<(Place, Vec<String>)>,
    blocks: usize,
}

impl<'ast> Visit<'ast> for Parts {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if self.blocks == 0 {
            return;
        }
        let mut leaves = Vec::new();
        flatten(&item.tree, &mut Vec::new(), &mut leaves);
        for leaf in leaves {
            if leaf.glob {
                self.globs.push((self.place.clone(), leaf.path));
            } else {
                self.names.insert(leaf.local().to_string());
            }
        }
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if item.content.is_some() {
            self.place.1.push(item.ident.to_string());
            self.modules.push(self.place.clone());
            visit::visit_item_mod(self, item);
            self.place.1.pop();
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.blocks += 1;
        visit::visit_block(self, block);
        self.blocks -= 1;
    }
}

/// The name of the type or module `item` defines, who sees it, and its attributes.
fn defined(item: &syn::Item) -> Option<(&syn::Ident, &syn::Visibility, &[syn::Attribute])> {
    Some(match item {
        syn::Item::Struct(item) => (&item.ident, &item.vis, &item.attrs),
        syn::Item::Enum(item) => (&item.ident, &item.vis, &item.attrs),
        syn::Item::Union(item) => (&item.ident, &item.vis, &item.attrs),
        syn::Item::Trait(item) => (&item.ident, &item.vis, &item.attrs),
        syn::Item::TraitAlias(item) => (&item.ident, &item.vis, &item.attrs),
        syn::Item::Type(item) => (&item.ident, &item.vis, &item.attrs),
        syn::Item::Mod(item) => (&item.ident, &item.vis, &item.attrs),
        _ => return None,
    })
}

struct Defined<'a> {
    names: &'a mut BTreeSet<String>,
    /// Whether the `T` of `fn f<T>` counts.
    parameters: bool,
}

impl<'ast> Visit<'ast> for Defined<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if let Some((name, ..)) = defined(item) {
            self.names.insert(name.to_string());
        }
        visit::visit_item(self, item);
    }

    fn visit_type_param(&mut self, param: &'ast syn::TypeParam) {
        if self.parameters {
            self.names.insert(param.ident.to_string());
        }
    }
}
