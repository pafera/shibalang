//! R4: constants get the `UPPER_CASE` names shiba's grammar asks for, across
//! every crate of the project. R14 and R10, which also need all of it.
//!
//! A `const` in scope is what every bare name in a pattern stands for in Rust,
//! and a local cannot share its name, so scopes alone decide.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};

use crate::behaviour::Asyncs;
use crate::edits::Edits;
use crate::names::{self, Crate, Leaf};
use crate::rules::{is_format, range, Counts};
use crate::tree;

/// A module: which crate root it is under, and its path there.
pub type Place = (usize, Vec<String>);

/// The names of one module, or of one block.
#[derive(Debug, Default)]
struct Scope {
    /// Constants to rename, with their new names.
    consts: BTreeMap<String, String>,
    /// Everything else defined here.
    others: BTreeSet<String>,
    uses: Vec<Leaf>,
}

/// Every module of the project.
#[derive(Debug, Default)]
pub struct Items {
    scopes: HashMap<Place, Scope>,
    pub asyncs: Asyncs,
    /// By crate root, the root each outside name leads to.
    externs: HashMap<usize, BTreeMap<String, usize>>,
    /// Every word of the project: no new name may be one.
    words: BTreeSet<String>,
    /// Where each macro is called.
    calls: BTreeMap<String, BTreeSet<(PathBuf, usize)>>,
    /// The names that can stand for a renamed constant, aliases too.
    renamed: BTreeSet<String>,
    /// The shiba file of each module.
    outs: HashMap<Place, PathBuf>,
    /// Lookups under way or done, so that globs in a circle end.
    modules: RefCell<HashMap<(Place, String, bool), Option<Place>>>,
    constants: RefCell<HashMap<(Place, String), Found>>,
}

impl Items {
    /// Add the file whose module is at `place`.
    pub fn add(&mut self, rust: &Path, text: &str, place: &Place) {
        let Ok(file) = tree::parse(text, syn::parse_file) else {
            return;
        };
        let tokens: TokenStream = text.parse().unwrap_or_default();
        self.asyncs.add(&file);
        names::words(tokens.clone(), &mut self.words);
        let foreign: BTreeSet<String> = (names::uses(&file).into_iter())
            .flat_map(|item| item.leaves)
            .filter(|leaf| {
                !leaf.glob
                    && leaf.path.len() > 1
                    && !matches!(leaf.path[0].as_str(), "crate" | "self" | "super")
            })
            .map(|leaf| leaf.local().to_string())
            .collect();
        for path in names::paths(tokens, &[]) {
            if path.call {
                // `log::info!` and an imported `info!` are another's.
                let own = match path.parts.as_slice() {
                    [(name, _)] => !foreign.contains(name),
                    [(head, _), ..] => matches!(head.as_str(), "crate" | "self" | "super"),
                    [] => false,
                };
                if let Some((name, _)) = path.parts.last().filter(|_| own) {
                    let calls = self.calls.entry(name.clone()).or_default();
                    calls.insert((rust.to_path_buf(), path.line));
                }
            }
        }
        self.module(&file.items, place);
    }

    pub fn put(&mut self, place: Place, out: PathBuf) {
        self.outs.insert(place, out);
    }

    /// What a file's names lead to: the crate each imported one is from, and
    /// the shiba files of the modules it names.
    pub fn links(
        &self,
        text: &str,
        place: &Place,
        crates: &Crate,
    ) -> (BTreeMap<String, String>, BTreeSet<PathBuf>) {
        let mut imported = BTreeMap::new();
        let mut files = BTreeSet::new();
        let Ok(file) = tree::parse(text, syn::parse_file) else {
            return (imported, files);
        };
        let uses = names::uses(&file);
        let skip: Vec<_> = uses.iter().map(|item| item.place.clone()).collect();
        let mut paths: BTreeSet<Vec<String>> = BTreeSet::new();
        for leaf in uses.into_iter().flat_map(|item| item.leaves) {
            let from = leaf.path.first().and_then(|head| crates.package(head));
            if let (Some(from), false) = (from, leaf.glob) {
                imported.insert(leaf.local().to_string(), from.to_string());
            }
            paths.insert(leaf.path);
        }
        for path in names::paths(text.parse().unwrap_or_default(), &skip) {
            if path.parts.len() > 1 {
                paths.insert(path.parts.into_iter().map(|(name, _)| name).collect());
            }
        }
        for path in paths {
            let found = (1..=path.len())
                .rev()
                .find_map(|len| self.find(place, &path[..len], 0));
            let Some(mut found) = found else {
                continue;
            };
            loop {
                if let Some(out) = self.outs.get(&found) {
                    files.insert(out.clone());
                    break;
                }
                if found.1.pop().is_none() {
                    break;
                }
            }
        }
        (imported, files)
    }

    pub fn link(&mut self, root: usize, name: &str, to: usize) {
        let names = self.externs.entry(root).or_default();
        names.entry(name.to_string()).or_insert(to);
    }

    fn module(&mut self, items: &[syn::Item], place: &Place) {
        let scope = scope(items.iter());
        self.scopes.insert(place.clone(), scope);
        for item in items {
            if let syn::Item::Mod(syn::ItemMod {
                ident,
                content: Some((_, items)),
                ..
            }) = item
            {
                let mut path = place.1.clone();
                path.push(plain(ident));
                self.module(items, &(place.0, path));
            }
        }
    }

    /// Choose the new names, once every file is in.
    pub fn choose(&mut self) {
        let words = &self.words;
        for scope in self.scopes.values_mut() {
            choose(scope, words);
            self.renamed.extend(scope.consts.keys().cloned());
        }
        // An alias of an alias is two steps away, and so on.
        loop {
            let mut more = BTreeSet::new();
            for leaf in self.scopes.values().flat_map(|scope| &scope.uses) {
                let known = leaf
                    .path
                    .last()
                    .is_some_and(|name| self.renamed.contains(name));
                if known && !self.renamed.contains(leaf.local()) {
                    more.insert(leaf.local().to_string());
                }
            }
            if more.is_empty() {
                break;
            }
            self.renamed.extend(more);
        }
    }

    /// Whether `path` from the module `at` leads, by way of the project's imports, to a path
    /// that is `wanted`, and whether it also names an item of the project.
    pub fn leads(
        &self,
        at: &Place,
        path: &[String],
        wanted: &dyn Fn(&[String]) -> bool,
    ) -> (bool, bool) {
        let (mut leads, mut own) = (false, false);
        let mut seen = BTreeSet::new();
        // The shortest ways first: the walk ends after a number of steps.
        let mut open = VecDeque::from([(at.clone(), path.to_vec())]);
        while let Some((at, path)) = open.pop_front().filter(|_| seen.len() < 256) {
            if wanted(&path) {
                leads = true;
                continue;
            }
            // The modules it goes through; the name after them may be of a crate.
            let known = (0..path.len()).rev().find_map(|len| match len {
                0 => Some((at.clone(), 0)),
                _ => Some((self.find(&at, &path[..len], 0)?, len)),
            });
            let Some((module, len)) = known else {
                continue;
            };
            let (name, rest) = (&path[len], &path[len + 1..]);
            let Some(scope) = self.scopes.get(&module) else {
                continue;
            };
            if !seen.insert((module.clone(), path[len..].to_vec())) {
                continue;
            }
            let inner = (
                module.0,
                [&module.1[..], std::slice::from_ref(name)].concat(),
            );
            own |= rest.is_empty()
                && (scope.others.contains(name) || self.scopes.contains_key(&inner));
            let mut found: Vec<_> = (scope.uses.iter())
                .filter(|leaf| !leaf.glob && leaf.local() == name)
                .map(|leaf| [&leaf.path[..], rest].concat())
                .collect();
            // A name of its own hides those of the globs. A crate is not looked for there:
            // the path would grow for ever.
            if found.is_empty() && rest.is_empty() {
                let globs = scope.uses.iter().filter(|leaf| leaf.glob);
                found.extend(globs.map(|leaf| [&leaf.path[..], &path[len..]].concat()));
            }
            // `use a::b as a` of a name that is no module grows for ever too, and
            // more than one of it (under `cfg`) branches at each step.
            found.retain(|path| path.len() <= 16);
            open.extend(found.into_iter().map(|path| (module.clone(), path)));
        }
        (leads, own)
    }

    /// The module `path` names from `from`.
    fn find(&self, from: &Place, path: &[String], depth: usize) -> Option<Place> {
        let (head, rest) = path.split_first()?;
        if depth > 16 {
            return None;
        }
        let mut at = match head.as_str() {
            "crate" => (from.0, Vec::new()),
            "self" => from.clone(),
            "super" => {
                let mut up = from.clone();
                up.1.pop()?;
                up
            }
            _ => self.child(from, head, depth, true)?,
        };
        for (index, name) in rest.iter().enumerate() {
            at = if name == "super"
                && path[..=index]
                    .iter()
                    .enumerate()
                    .all(|(at, step)| step == "super" || at == 0 && step == "self")
            {
                at.1.pop()?;
                at
            } else {
                self.child(&at, name, depth, false)?
            };
        }
        Some(at)
    }

    /// The module `name` is in `at`: its own, one it imports, or a crate.
    fn child(&self, at: &Place, name: &str, depth: usize, outside: bool) -> Option<Place> {
        let key = (at.clone(), name.to_string(), outside);
        if let Some(known) = self.modules.borrow().get(&key) {
            return known.clone();
        }
        self.modules.borrow_mut().insert(key.clone(), None);
        let found = self.look(at, name, depth, outside);
        self.modules.borrow_mut().insert(key, found.clone());
        found
    }

    fn look(&self, at: &Place, name: &str, depth: usize, outside: bool) -> Option<Place> {
        let mut own = at.clone();
        own.1.push(name.to_string());
        if self.scopes.contains_key(&own) {
            return Some(own);
        }
        let scope = self.scopes.get(at)?;
        for leaf in &scope.uses {
            let found = if leaf.glob {
                self.find(at, &leaf.path, depth + 1)
                    .filter(|module| module != at)
                    .and_then(|module| self.child(&module, name, depth + 1, false))
            } else if leaf.local() == name && leaf.path.as_slice() != [name] {
                self.find(at, &leaf.path, depth + 1)
            } else {
                None
            };
            if found.is_some() {
                return found;
            }
        }
        let root = self.externs.get(&at.0)?.get(name)?;
        outside.then(|| (*root, Vec::new()))
    }

    /// What `name` stands for in `scope`, which is in the module `at`.
    fn constant(&self, scope: &Scope, at: &Place, name: &str, depth: usize) -> Found {
        if let Some(new) = scope.consts.get(name) {
            return Found::Const(new.clone());
        }
        if scope.others.contains(name) {
            return Found::Other;
        }
        if depth > 16 {
            return Found::Unknown;
        }
        let mut explicit = scope.uses.iter().filter(|leaf| !leaf.glob);
        if let Some(leaf) = explicit.find(|leaf| leaf.local() == name) {
            return match (self.path(at, &leaf.path, depth + 1), &leaf.alias) {
                // The alias is a constant's name too.
                (Found::Const(_), Some(alias)) if !is_upper(alias) => {
                    Found::Const(fresh(alias, &self.words))
                }
                (Found::Const(_), Some(_)) => Found::Other,
                // An item from outside the project hides what is further out.
                (Found::Unknown, _) => Found::Other,
                (found, _) => found,
            };
        }
        for leaf in scope.uses.iter().filter(|leaf| leaf.glob) {
            let Some(module) = self.find(at, &leaf.path, depth + 1) else {
                continue;
            };
            if &module == at {
                continue;
            }
            let found = self.member(&module, name, depth + 1);
            if !matches!(found, Found::Unknown) {
                return found;
            }
        }
        Found::Unknown
    }

    /// What `name` stands for in the module `at`.
    fn member(&self, at: &Place, name: &str, depth: usize) -> Found {
        let key = (at.clone(), name.to_string());
        if let Some(known) = self.constants.borrow().get(&key) {
            return known.clone();
        }
        self.constants
            .borrow_mut()
            .insert(key.clone(), Found::Unknown);
        let found = match self.scopes.get(at) {
            Some(scope) => self.constant(scope, at, name, depth),
            None => Found::Unknown,
        };
        self.constants.borrow_mut().insert(key, found.clone());
        found
    }

    /// The constant a path of several names stands for.
    fn path(&self, at: &Place, path: &[String], depth: usize) -> Found {
        let Some((name, module)) = path.split_last() else {
            return Found::Unknown;
        };
        if module.is_empty() {
            return Found::Unknown;
        }
        match self.find(at, module, depth) {
            Some(module) => self.member(&module, name, depth + 1),
            None => Found::Unknown,
        }
    }

    pub fn rewrite(&self, text: &str, place: &Place, out: &mut Outcome) -> Option<String> {
        let file = tree::parse(text, syn::parse_file).ok()?;
        let mut edits = Edits::default();
        let mut rule = Rule {
            items: self,
            text,
            at: place.clone(),
            blocks: Vec::new(),
            edits: &mut edits,
            out,
        };
        rule.visit_file(&file);
        let gone = std::mem::take(&mut rule.out.commented);
        rule.reserved(text.parse().unwrap_or_default(), &gone);
        let new = edits.apply(text);
        if new.is_none() {
            let text = "importer bug: its constants were not renamed".to_string();
            out.findings.push((0, text));
        }
        new
    }
}

#[derive(Debug, Clone)]
enum Found {
    Const(String),
    /// Another item of that name.
    Other,
    Unknown,
}

/// What `rewrite` did.
#[derive(Debug, Default)]
pub struct Outcome {
    pub counts: Counts,
    pub findings: Vec<(usize, String)>,
    commented: Vec<Range<usize>>,
}

/// An identifier without `r#`.
fn plain(name: &syn::Ident) -> String {
    let name = name.to_string();
    name.strip_prefix("r#").unwrap_or(&name).to_string()
}

/// Whether shiba takes `name` for a constant's; `_` has none.
fn is_upper(name: &str) -> bool {
    let rest = |ch: char| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_';
    name == "_" || name.starts_with(|ch: char| ch.is_ascii_uppercase()) && name.chars().all(rest)
}

fn scope<'a>(items: impl Iterator<Item = &'a syn::Item>) -> Scope {
    let mut scope = Scope::default();
    for item in items {
        let name = match item {
            syn::Item::Const(item) => &item.ident,
            syn::Item::Static(item) => &item.ident,
            syn::Item::Fn(item) => {
                scope.others.insert(plain(&item.sig.ident));
                continue;
            }
            syn::Item::Struct(item) => {
                scope.others.insert(plain(&item.ident));
                continue;
            }
            syn::Item::Use(_) => {
                let file = syn::File {
                    shebang: None,
                    frontmatter: None,
                    attrs: Vec::new(),
                    items: vec![item.clone()],
                };
                let found = names::uses(&file).into_iter().flat_map(|item| item.leaves);
                scope.uses.extend(found);
                continue;
            }
            _ => continue,
        };
        let name = plain(name);
        if is_upper(&name) {
            scope.others.insert(name);
        } else {
            scope.consts.insert(name, String::new());
        }
    }
    scope
}

/// Name the constants of `scope` so that no other word is one of them.
fn choose(scope: &mut Scope, words: &BTreeSet<String>) {
    let mut taken = BTreeSet::new();
    for (name, new) in &mut scope.consts {
        *new = fresh(name, words);
        while !taken.insert(new.clone()) {
            new.push('_');
        }
    }
}

/// A constant's name for `name` that is no word of the project.
fn fresh(name: &str, words: &BTreeSet<String>) -> String {
    let mut new = upper(name);
    while words.contains(&new) {
        new.push('_');
    }
    new
}

/// `actp_name` and `NominalKey` as `ACTP_NAME` and `NOMINAL_KEY`.
pub fn upper(name: &str) -> String {
    let mut out = String::new();
    let bare = name.trim_start_matches('_');
    let chars: Vec<char> = bare.chars().collect();
    for (at, ch) in chars.iter().enumerate() {
        let after_lower = at > 0 && (chars[at - 1].is_lowercase() || chars[at - 1].is_numeric());
        let before_lower = at > 0
            && chars[at - 1].is_uppercase()
            && chars.get(at + 1).is_some_and(|ch| ch.is_lowercase());
        if ch.is_uppercase() && (after_lower || before_lower) {
            out.push('_');
        }
        out.extend(ch.to_uppercase());
    }
    // `_0_1i` and `__` have no letter to start with.
    if !out.starts_with(|ch: char| ch.is_ascii_uppercase()) {
        out.insert_str(0, "C_");
    }
    out
}

struct Rule<'a> {
    items: &'a Items,
    text: &'a str,
    at: Place,
    /// The blocks around, outermost first.
    blocks: Vec<Scope>,
    edits: &'a mut Edits,
    out: &'a mut Outcome,
}

const R4: &str = "R4 constant names";

impl Rule<'_> {
    fn count(&mut self, rule: &'static str) {
        *self.out.counts.entry(rule).or_default() += 1;
    }

    /// Whether `name` can stand for a constant that is renamed.
    fn can_be(&self, name: &str) -> bool {
        self.items.renamed.contains(name)
            || self.blocks.iter().any(|scope| {
                let aliased = |leaf: &Leaf| {
                    leaf.local() == name
                        && (leaf.path.last()).is_some_and(|last| self.items.renamed.contains(last))
                };
                scope.consts.contains_key(name) || scope.uses.iter().any(aliased)
            })
    }

    fn named(&self, name: &str) -> Option<String> {
        if !self.can_be(name) {
            return None;
        }
        // `use std::cmp::*;` in a block may bring in a `name` of its own.
        let covered = |scope: &Scope| {
            scope.uses.iter().any(|leaf| {
                let lower = |name: &String| name.starts_with(|ch: char| ch.is_lowercase());
                leaf.glob
                    && leaf.path.last().is_some_and(lower)
                    && self.items.find(&self.at, &leaf.path, 0).is_none()
            })
        };
        let blocks = self.blocks.iter().rev();
        let found = blocks
            .map(
                |scope| match self.items.constant(scope, &self.at, name, 0) {
                    Found::Unknown if covered(scope) => Found::Other,
                    found => found,
                },
            )
            .chain([self.items.member(&self.at, name, 0)]);
        for found in found {
            match found {
                Found::Const(new) => return Some(new),
                Found::Other => return None,
                Found::Unknown => {}
            }
        }
        None
    }

    fn written(&self, parts: &[String]) -> Option<String> {
        if !self.can_be(parts.last()?) {
            return None;
        }
        if let [name] = parts {
            return self.named(name);
        }
        // A block may import the module.
        for scope in self.blocks.iter().rev() {
            for leaf in scope
                .uses
                .iter()
                .filter(|leaf| !leaf.glob && leaf.local() == parts[0])
            {
                let mut whole = leaf.path.clone();
                whole.extend_from_slice(&parts[1..]);
                if let Found::Const(new) = self.items.path(&self.at, &whole, 0) {
                    return Some(new);
                }
            }
        }
        match self.items.path(&self.at, parts, 0) {
            Found::Const(new) => Some(new),
            _ => None,
        }
    }

    fn rename(&mut self, name: &syn::Ident, new: String) {
        self.edits.replace(range(name), new);
        self.count(R4);
    }

    fn use_path(&mut self, path: &syn::Path) {
        let parts: Vec<String> = path
            .segments
            .iter()
            .map(|part| plain(&part.ident))
            .collect();
        if path.segments.iter().any(|part| !part.arguments.is_empty()) {
            return;
        }
        if let (Some(new), Some(last)) = (self.written(&parts), path.segments.last()) {
            self.rename(&last.ident, new);
        }
    }

    /// `P { low }` as `P { low: LOW }`.
    fn shorthand(&mut self, member: &syn::Member) -> bool {
        if let syn::Member::Named(name) = member {
            if let Some(new) = self.named(&plain(name)) {
                self.edits.after(range(name).end, format!(": {new}"));
                self.count(R4);
                return true;
            }
        }
        false
    }

    fn definition(&mut self, name: &syn::Ident) {
        let own = plain(name);
        let scope = self.blocks.last().or(self.items.scopes.get(&self.at));
        if let Some(new) = scope.and_then(|scope| scope.consts.get(&own)).cloned() {
            self.rename(name, new);
        }
    }

    fn associated(&mut self, name: &syn::Ident) {
        if !is_upper(&plain(name)) {
            let line = name.span().start().line;
            let text = format!("the associated constant `{name}` needs an `UPPER_CASE` name");
            self.out.findings.push((line, text));
        }
    }

    fn import(&mut self, tree: &syn::UseTree, path: &mut Vec<String>) {
        match tree {
            syn::UseTree::Path(step) => {
                path.push(plain(&step.ident));
                self.import(&step.tree, path);
                path.pop();
            }
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    self.import(tree, path);
                }
            }
            syn::UseTree::Name(syn::UseName { ident })
            | syn::UseTree::Rename(syn::UseRename { ident, .. }) => {
                path.push(plain(ident));
                if let Found::Const(new) = self.items.path(&self.at, path, 0) {
                    self.rename(ident, new);
                }
                path.pop();
            }
            syn::UseTree::Glob(_) => {}
        }
        if let syn::UseTree::Rename(name) = tree {
            let alias = plain(&name.rename);
            path.push(plain(&name.ident));
            let constant = matches!(self.items.path(&self.at, path, 0), Found::Const(_));
            path.pop();
            if constant && !is_upper(&alias) {
                self.rename(&name.rename, fresh(&alias, &self.items.words));
            }
        }
    }

    /// The constants named in a macro's arguments.
    fn tokens(&mut self, call: &syn::Macro) {
        if (call.path.segments.last()).is_some_and(|name| name.ident == "stringify") {
            return;
        }
        for path in names::paths(call.tokens.clone(), &[]) {
            if path.label || path.call || path.generics.is_some() {
                continue;
            }
            let parts: Vec<String> = path.parts.iter().map(|(name, _)| name.clone()).collect();
            if let (Some(new), Some((_, place))) = (self.written(&parts), path.parts.last()) {
                self.edits.replace(place.clone(), new);
                self.count(R4);
            }
        }
        let name = call.path.segments.last();
        self.formats(name.map(|part| part.ident.to_string()), call.tokens.clone());
    }

    /// The holes of the format string of the macro `name`, if it has one, and
    /// of the macros in its arguments.
    fn formats(&mut self, name: Option<String>, tokens: TokenStream) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let punct = |at: usize, ch: char| matches!(tokens.get(at), Some(TokenTree::Punct(mark)) if mark.as_char() == ch);
        for (at, token) in tokens.iter().enumerate() {
            if let TokenTree::Group(group) = token {
                let inner = match at.checked_sub(2).and_then(|at| tokens.get(at)) {
                    Some(TokenTree::Ident(name)) if punct(at - 1, '!') => Some(name.to_string()),
                    _ => None,
                };
                self.formats(inner, group.stream());
            }
        }
        let Some(name) = name.filter(|name| is_format(name)) else {
            return;
        };
        let mut arguments = arguments(&tokens);
        // `name = value`, and `target: "x"` of a log macro.
        let label = |argument: &&[TokenTree]| match argument {
            [TokenTree::Ident(name), TokenTree::Punct(mark), rest @ ..]
                if matches!(mark.as_char(), '=' | ':')
                    && !matches!(rest.first(), Some(TokenTree::Punct(next)) if matches!(next.as_char(), '=' | ':')) =>
            {
                Some(name.to_string())
            }
            _ => None,
        };
        let named: BTreeSet<String> = arguments.iter().filter_map(label).collect();
        arguments.retain(|argument| label(argument).is_none());
        let at = match name.as_str() {
            "write" | "writeln" | "assert" | "debug_assert" | "ensure" => 1,
            "assert_eq" | "assert_ne" | "debug_assert_eq" | "debug_assert_ne" => 2,
            _ => 0,
        };
        if let Some([TokenTree::Literal(literal)]) = arguments.get(at) {
            self.holes(literal.span().byte_range(), &named);
        }
    }

    /// `{low}` in a format string at `place`.
    fn holes(&mut self, place: Range<usize>, named: &BTreeSet<String>) {
        let source = &self.text[place.clone()];
        if !source.contains('"') {
            return;
        }
        let bytes = source.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            if bytes[at] != b'{' {
                at += 1;
                continue;
            }
            if bytes.get(at + 1) == Some(&b'{') {
                at += 2;
                continue;
            }
            let start = at + 1;
            let len = source[start..]
                .find(|ch: char| ch != '_' && !ch.is_alphanumeric())
                .unwrap_or(0);
            let name = &source[start..start + len];
            at = start + len;
            if !matches!(bytes.get(at), Some(b'}' | b':')) {
                continue;
            }
            let name = if named.contains(name) { "" } else { name };
            self.hole(place.start + start, name);
            // `{:>width$.precision$}`.
            let end = source[at..].find('}').map_or(source.len(), |len| at + len);
            let spec = &source[at..end];
            for (dollar, _) in spec.match_indices('$') {
                let before = &spec[..dollar];
                let word = before.trim_end_matches(|ch: char| ch == '_' || ch.is_alphanumeric());
                let name = &before[word.len()..];
                if !named.contains(name) {
                    self.hole(place.start + at + word.len(), name);
                }
            }
            at = end;
        }
    }

    fn hole(&mut self, start: usize, name: &str) {
        if let Some(new) = self.named(name) {
            self.edits.replace(start..start + name.len(), new);
            self.count(R4);
        }
    }

    /// R14: `import` is a word of shiba's; `r#import` is the same name.
    fn reserved(&mut self, tokens: TokenStream, gone: &[Range<usize>]) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        for (at, token) in tokens.iter().enumerate() {
            match token {
                TokenTree::Group(_) if names::is_quoted(&tokens, at) => {}
                TokenTree::Group(group) => self.reserved(group.stream(), gone),
                TokenTree::Ident(word) if word == "import" => {
                    let place = word.span().byte_range();
                    // A constant of that name has another one now.
                    if !gone.iter().any(|item| item.contains(&place.start))
                        && !self.edits.replaces(place.start)
                    {
                        self.edits.replace(place, "r#import");
                        self.count("R14 reserved words");
                    }
                }
                _ => {}
            }
        }
    }
}

/// A macro's arguments. A comma in `f::<A, B>()` or `|a, b|` ends none: what
/// stands before the end of one is an expression.
pub fn arguments(tokens: &[TokenTree]) -> Vec<&[TokenTree]> {
    let mut found = Vec::new();
    let mut start = 0;
    for (at, token) in tokens.iter().enumerate() {
        let comma = matches!(token, TokenTree::Punct(mark) if mark.as_char() == ',');
        if !comma {
            continue;
        }
        let whole = |tokens: &[TokenTree]| {
            let tokens: TokenStream = tokens.iter().cloned().collect();
            syn::parse2::<syn::Expr>(tokens).is_ok()
        };
        // Where no later comma makes one either, it is no Rust expression
        // (`?error`, `target: \"x\"`), and this comma is the end.
        let later = || {
            tokens[at + 1..].iter().enumerate().any(|(more, token)| {
                matches!(token, TokenTree::Punct(mark) if mark.as_char() == ',')
                    && whole(&tokens[start..at + 1 + more])
            }) || whole(&tokens[start..])
        };
        if whole(&tokens[start..at]) || !later() {
            found.push(&tokens[start..at]);
            start = at + 1;
        }
    }
    found.push(&tokens[start..]);
    found
}

impl<'ast> Visit<'ast> for Rule<'_> {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if module.content.is_some() {
            self.at.1.push(plain(&module.ident));
            let blocks = std::mem::take(&mut self.blocks);
            visit::visit_item_mod(self, module);
            self.blocks = blocks;
            self.at.1.pop();
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        let items = block.stmts.iter().filter_map(|stmt| match stmt {
            syn::Stmt::Item(item) => Some(item),
            _ => None,
        });
        let mut own = scope(items);
        choose(&mut own, &self.items.words);
        self.blocks.push(own);
        visit::visit_block(self, block);
        self.blocks.pop();
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        self.definition(&item.ident);
        visit::visit_item_const(self, item);
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        self.definition(&item.ident);
        visit::visit_item_static(self, item);
    }

    fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
        self.associated(&item.ident);
        visit::visit_impl_item_const(self, item);
    }

    fn visit_trait_item_const(&mut self, item: &'ast syn::TraitItemConst) {
        self.associated(&item.ident);
        visit::visit_trait_item_const(self, item);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.import(&item.tree, &mut Vec::new());
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        if path.qself.is_none() {
            self.use_path(&path.path);
        }
        visit::visit_expr_path(self, path);
    }

    fn visit_generic_argument(&mut self, argument: &'ast syn::GenericArgument) {
        // `A<low>` parses as a type.
        if let syn::GenericArgument::Type(syn::Type::Path(path)) = argument {
            if path.qself.is_none() {
                self.use_path(&path.path);
            }
        }
        visit::visit_generic_argument(self, argument);
    }

    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        if name.by_ref.is_none() && name.mutability.is_none() && name.subpat.is_none() {
            if let Some(new) = self.named(&plain(&name.ident)) {
                self.rename(&name.ident, new);
            }
        }
        visit::visit_pat_ident(self, name);
    }

    fn visit_field_value(&mut self, field: &'ast syn::FieldValue) {
        if field.colon_token.is_none() && self.shorthand(&field.member) {
            return;
        }
        visit::visit_field_value(self, field);
    }

    fn visit_field_pat(&mut self, field: &'ast syn::FieldPat) {
        if field.colon_token.is_none() && self.shorthand(&field.member) {
            return;
        }
        visit::visit_field_pat(self, field);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        self.tokens(call);
    }

    /// R10: shiba has no macros of one's own.
    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        let Some(name) = item
            .ident
            .as_ref()
            .filter(|_| item.mac.path.is_ident("macro_rules"))
        else {
            visit::visit_item_macro(self, item);
            return;
        };
        let place = range(item);
        let new = self.text[place.clone()].replace('\n', "\n// ");
        self.out.commented.push(place.clone());
        let rest = &self.text[place.end..];
        let rest = &rest[..rest.find('\n').unwrap_or(rest.len())];
        let end = if rest.trim().is_empty() { "" } else { "\n" };
        self.edits.replace(place, format!("// {new}{end}"));
        self.count("R10 macros");
        // `a.rs:2, 9; b.rs:4`.
        let mut used = String::new();
        let mut last = None;
        for (file, line) in (self.items.calls.get(&name.to_string()).into_iter()).flatten() {
            if last == Some(file) {
                used.push_str(&format!(", {line}"));
            } else {
                let lead = if last.is_some() {
                    ";"
                } else {
                    "used in the Rust at"
                };
                let file = file.display().to_string().replace('\\', "/");
                used.push_str(&format!("{lead} {file}:{line}"));
            }
            last = Some(file);
        }
        if used.is_empty() {
            used.push_str("used nowhere");
        }
        self.out.findings.push((
            name.span().start().line,
            format!(
                "the macro `{name}!` is commented out: write each use out, or a function; {used}"
            ),
        ));
    }
}
