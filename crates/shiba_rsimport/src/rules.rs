//! The rewrites the syntax alone proves right (docs/design/importer.md §5.4). Each pass
//! parses the last one's text, so no rule sees another's half-made edits.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use quote::ToTokens;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{BinOp, Expr, Stmt, Token};

use crate::edits::Edits;
use crate::locks::{self, Locals, Scope, Sort};
use crate::names::Crate;
use crate::scopes::{Called, Here};
use crate::{
    absent, anyhow, aspaths, axum, bindings, blocks, bounds, comments, deps, elses, errors,
    foreign, forms, futures, guards, hashes, heaps, json, locals, maxmind, pins, rusqlite, selects,
    serdes, specta, spells, sqlx, stds, tauri, threads, tracing, tree, turns, views,
};

/// How often each rule was used.
pub type Counts = BTreeMap<&'static str, usize>;

/// A rewritten text.
#[derive(Debug, Default)]
pub struct Rewritten {
    pub text: String,
    pub counts: Counts,
    /// What was left out, by line of the text given.
    pub findings: Vec<(usize, String)>,
    /// What may behave differently.
    pub differ: Vec<(usize, String)>,
    /// Attributes and derives dropped with their crate: the crate, the name.
    pub dropped: BTreeMap<(String, String), usize>,
    /// What it now needs of a crate: the Cargo package, the item.
    pub needs: BTreeSet<(&'static str, &'static str)>,
}

pub fn range(node: &impl Spanned) -> Range<usize> {
    node.span().byte_range()
}

pub const APART: &str =
    "if this is of a lock, write `into_inner_result()`: `into_inner()` gives what the lock held";

const UNKNOWN: &str = "`.await` was dropped: if a shiba package gave work here, or a handle of \
                       it, wait for that by a call of its own";

type Pass<'a> = dyn Fn(&str, &syn::File, &mut Edits, &mut Rewritten) + 'a;

#[cfg(test)]
pub fn rewrite(text: &str, crates: &Crate) -> Option<Result<Rewritten, &'static str>> {
    let at = (0, Vec::new());
    let mut calls = crate::scopes::Calls::default();
    if let Ok(file) = tree::parse(text, syn::parse_file) {
        calls.add(&file.items, &at);
    }
    calls.outer(crates.crates.keys().cloned());
    rewrite_in(text, crates, &Here::new(&calls, at), "app")
}

/// Rewrite `text`, of that module. `None` when it is not Rust; an error names the rule whose
/// output is not.
pub fn rewrite_in(
    text: &str,
    crates: &Crate,
    here: &Here<'_>,
    module: &str,
) -> Option<Result<Rewritten, &'static str>> {
    let mut out = Rewritten::default();
    let mut text = text.to_string();
    let passes: [&Pass<'_>; 39] = [
        // It reads what the derives of Rust read, and where they are.
        &|text, file, edits, out| specta::rewrite(text, file, crates, here, module, edits, out),
        &|text, file, edits, out| spells::rewrite(text, file, crates, here, edits, out),
        // Before what writes or copies items.
        &wholes,
        &blocks::rewrite,
        &|text, file, edits, out| bounds::rewrite(text, file, crates, edits, out),
        &|_, file, edits, out| aspaths::rewrite(file, crates, edits, out),
        &|text, file, edits, out| serdes::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| absent::rewrite(text, file, crates, edits, out),
        // Before `thread_local!` changes.
        &heaps::rewrite,
        // What it makes is for the others to see.
        &|text, file, edits, out| locals::rewrite(text, file, crates, edits, out),
        &threads::rewrite,
        &|text, file, edits, out| pins::rewrite(text, file, crates, edits, out),
        // A second time for one inside another.
        &|text, file, edits, out| selects::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| selects::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| sqlx::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| futures::rewrite(text, file, crates, here, edits, out),
        &|text, file, edits, out| tauri::rewrite(text, file, crates, here, edits, out),
        &|text, file, edits, out| rusqlite::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| axum::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| hashes::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| tracing::rewrite(text, file, crates, module, edits, out),
        &|text, file, edits, out| anyhow::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| errors::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| guards::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| maxmind::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| bindings::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| foreign::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| views::rewrite(text, file, crates, edits, out),
        &forms::items,
        &|text, file, edits, out| forms::patterns(text, file, crates, edits, out),
        &|text, file, edits, out| names(text, file, crates, here, edits, out),
        // Before the paths change.
        &|text, file, edits, out| json::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| deps::rewrite(text, file, crates, edits, out),
        // Where no rule looks for a `let` any more.
        &|text, file, edits, out| elses::rewrite(text, file, crates, edits, out),
        &|text, file, edits, out| stds::rewrite(text, file, crates, edits, out),
        &block_comments,
        &breaks,
        &values,
        // The rules before it know what a lock is.
        &|text, file, edits, out| turns::rewrite(text, file, crates, here, module, edits, out),
    ];
    let mut file = tree::parse(&text, syn::parse_file).ok()?;
    let mut parsed = tree::parsed();
    for pass in passes {
        let mut edits = Edits::default();
        pass(&text, &file, &mut edits, &mut out);
        let edited = !edits.is_empty();
        if edited {
            match edits.apply(&text) {
                Some(new) => text = new,
                None => return Some(Err("two edits overlap")),
            }
        }
        // A pass that parses something ends the spans of `file`.
        if edited || tree::parsed() != parsed {
            match tree::parse(&text, syn::parse_file) {
                Ok(new) => file = new,
                Err(_) => return Some(Err("the rewritten text is not Rust")),
            }
            parsed = tree::parsed();
        }
    }
    out.text = text;
    Some(Ok(out))
}

fn block_comments(text: &str, file: &syn::File, edits: &mut Edits, out: &mut Rewritten) {
    count(
        &mut out.counts,
        "R2 block comments",
        comments::rewrite(text, file, edits),
    );
}

pub fn count(counts: &mut Counts, rule: &'static str, times: usize) {
    if times > 0 {
        *counts.entry(rule).or_default() += times;
    }
}

/// The expressions a macro's arguments are, when they are that.
pub fn arguments(call: &syn::Macro) -> Vec<Expr> {
    let name = last_name(&call.path);
    if matches!(
        name.as_str(),
        "stringify" | "concat" | "quote" | "macro_rules"
    ) {
        return Vec::new();
    }
    if let Ok(list) = call.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated) {
        return list.into_iter().collect();
    }
    if let Ok(list) = call.parse_body_with(Punctuated::<Expr, Token![;]>::parse_terminated) {
        return list.into_iter().collect();
    }
    if name == "json" {
        let mut found = Vec::new();
        json_values(call.tokens.clone(), &mut found);
        return found;
    }
    if name != "matches" && name != "assert_matches" {
        return Vec::new();
    }
    // `matches!(value, pattern if guard)`.
    call.parse_body_with(|input: syn::parse::ParseStream| {
        let mut found = vec![input.parse::<Expr>()?];
        input.parse::<Option<Token![,]>>()?;
        // Its guard, if it has one.
        if input.call(syn::Pat::parse_multi_with_leading_vert).is_ok()
            && input.parse::<Option<Token![if]>>()?.is_some()
        {
            found.push(input.parse()?);
        }
        input.parse::<TokenStream>()?;
        Ok(found)
    })
    .unwrap_or_default()
}

/// The expressions in the objects and lists of a `json!`.
fn json_values(tokens: TokenStream, found: &mut Vec<Expr>) {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    let is = |at: usize, mark: char| matches!(tokens.get(at), Some(TokenTree::Punct(it)) if it.as_char() == mark);
    // Not a colon of `a::b`.
    let colon = |at: usize| is(at, ':') && !is(at + 1, ':') && !(at > 0 && is(at - 1, ':'));
    let mut start = 0;
    for at in 0..=tokens.len() {
        if at < tokens.len() && !is(at, ',') && !colon(at) {
            continue;
        }
        let part = &tokens[start..at];
        start = at + 1;
        match part {
            [TokenTree::Group(group)] if group.delimiter() != Delimiter::Parenthesis => {
                json_values(group.stream(), found);
            }
            _ => found.extend(syn::parse2::<Expr>(part.iter().cloned().collect())),
        }
    }
}

/// `text` with the braces doubled in a message that is all of the arguments:
/// before the 2021 edition that is no format string.
pub fn plain_messages(text: &str) -> Option<String> {
    let mut edits = Edits::default();
    double(text, text.parse().ok()?, &mut edits);
    if edits.is_empty() {
        return None;
    }
    edits.apply(text)
}

fn double(text: &str, tokens: TokenStream, edits: &mut Edits) {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    for (at, token) in tokens.iter().enumerate() {
        let TokenTree::Group(group) = token else {
            continue;
        };
        double(text, group.stream(), edits);
        let name = match tokens.get(at.wrapping_sub(2)..at) {
            Some([TokenTree::Ident(name), TokenTree::Punct(mark)]) if mark.as_char() == '!' => {
                name.to_string()
            }
            _ => continue,
        };
        let inner: Vec<TokenTree> = group.stream().into_iter().collect();
        let mut arguments = crate::consts::arguments(&inner);
        if arguments.last().is_some_and(|last| last.is_empty()) {
            arguments.pop();
        }
        let message = match (name.as_str(), arguments.as_slice()) {
            ("panic" | "unreachable", [[TokenTree::Literal(message)]])
            | ("assert" | "debug_assert", [_, [TokenTree::Literal(message)]]) => message,
            _ => continue,
        };
        let place = message.span().byte_range();
        let source = &text[place.clone()];
        let raw = source.starts_with('r');
        if !raw && !source.starts_with('"') {
            continue;
        }
        let mut new = String::new();
        // Inside `\u{..}`.
        let mut escape = false;
        for ch in source.chars() {
            escape |= ch == '{' && !raw && new.ends_with("\\u") && !new.ends_with("\\\\u");
            new.push(ch);
            if matches!(ch, '{' | '}') && !escape {
                new.push(ch);
            }
            escape &= ch != '}';
        }
        // Escaped braces are braces too.
        if !raw && !new.contains("\\\\") {
            for (escaped, brace) in [("7b", "{{"), ("7B", "{{"), ("7d", "}}"), ("7D", "}}")] {
                for zeros in ["", "0", "00", "000", "0000"] {
                    new = new.replace(&format!("\\u{{{zeros}{escaped}}}"), brace);
                }
                new = new.replace(&format!("\\x{escaped}"), brace);
            }
        }
        if new != source {
            // shiba's `unreachable` has no such form: say what Rust's says.
            if name == "unreachable" {
                edits.replace(tokens[at - 2].span().byte_range(), "panic");
                let quote = new.find('"').map_or(0, |at| at + 1);
                new.insert_str(quote, "internal error: entered unreachable code: ");
            }
            edits.replace(place, new);
        }
    }
}

/// Whether a macro's string is a format string.
pub fn is_format(name: &str) -> bool {
    matches!(
        name,
        "format"
            | "print"
            | "println"
            | "eprint"
            | "eprintln"
            | "write"
            | "writeln"
            | "format_args"
            | "panic"
            | "todo"
            | "unimplemented"
            | "unreachable"
            | "assert"
            | "assert_eq"
            | "assert_ne"
            | "debug_assert"
            | "debug_assert_eq"
            | "debug_assert_ne"
            | "trace"
            | "debug"
            | "info"
            | "warn"
            | "error"
            | "anyhow"
            | "bail"
            | "ensure"
    )
}

/// Types whose own `to_string` is no path in shiba.
pub const PLAIN: &[&str] = &[
    "str", "bool", "char", "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64",
    "u128", "usize", "f32", "f64",
];

fn last_name(path: &syn::Path) -> String {
    path.segments
        .last()
        .map(|part| part.ident.to_string())
        .unwrap_or_default()
}

// ---- R3, R8, R13 and `assert!` ---------------------------------------------

fn names(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    here: &Here<'_>,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    Names {
        text,
        given: BTreeMap::new(),
        made: BTreeMap::new(),
        near: BTreeMap::new(),
        sorts: Locals::default(),
        scope: Scope::of(file),
        poison: BTreeSet::new(),
        errs: false,
        head: file
            .attrs
            .iter()
            .map(|attribute| range(attribute).end)
            .max()
            .unwrap_or(0),
        program: here.program
            && (file.items.iter())
                .any(|item| matches!(item, syn::Item::Fn(item) if item.sig.ident == "main")),
        of: None,
        crates,
        here,
        holders: comments::holders(file),
        bare: comments::bare(file),
        edits,
        out,
    }
    .visit_file(file);
}

struct Names<'a> {
    text: &'a str,
    /// Locals by the function that gives them.
    given: BTreeMap<String, String>,
    /// The words of the first value of each local of the function that is being read.
    made: BTreeMap<String, BTreeSet<String>>,
    /// The words of the types of this function's parameters.
    near: BTreeMap<String, BTreeSet<String>>,
    /// What the names of this function are, for `into_inner`.
    sorts: Locals,
    scope: Scope,
    /// Where the closures start that are given an error.
    poison: BTreeSet<usize>,
    /// Whether an `Err(..)` pattern here is of what a lock gave.
    errs: bool,
    /// Where the attributes of the whole file end.
    head: usize,
    /// Whether it is a program's main file, with a `main`.
    program: bool,
    /// The type whose `impl` this is.
    of: Option<String>,
    crates: &'a Crate,
    here: &'a Here<'a>,
    holders: Vec<Range<usize>>,
    /// Where the attributes start that cannot be a doc comment.
    bare: Vec<usize>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

impl Names<'_> {
    fn count(&mut self, rule: &'static str) {
        count(&mut self.out.counts, rule, 1);
    }

    /// Forget the names that `visit` finds.
    fn scoped(&mut self, visit: impl FnOnce(&mut Self)) {
        let given = self.given.clone();
        let made = self.made.clone();
        let near = self.near.clone();
        let sorts = self.sorts.clone();
        visit(self);
        (self.given, self.made, self.near, self.sorts) = (given, made, near, sorts);
    }

    /// Delete an attribute, and its line when it has one of its own.
    fn drop(&mut self, attribute: Range<usize>) {
        self.edits.replace(whole_line(self.text, attribute), "");
    }
}

/// The `#[cfg(..)]`s in `attributes`, each on its line, for what is written beside the item.
pub fn conditions(attributes: &[syn::Attribute], text: &str) -> String {
    (attributes.iter())
        .filter(|one| one.path().is_ident("cfg"))
        .map(|one| format!("{}\n", &text[range(one)]))
        .collect()
}

/// `attribute` with the space after it, or its line when it has one of its own.
pub fn whole_line(text: &str, attribute: Range<usize>) -> Range<usize> {
    let line = text[..attribute.start].rfind('\n').map_or(0, |at| at + 1);
    let rest = &text[attribute.end..];
    let blank = rest.len() - rest.trim_start_matches([' ', '\t', '\r']).len();
    let own = text[line..attribute.start].trim().is_empty();
    if own && rest[blank..].starts_with('\n') {
        line..attribute.end + blank + 1
    } else {
        attribute.start..attribute.end + blank
    }
}

/// Attributes that change nothing a program does and that shiba refuses.
fn is_idle(path: &syn::Path) -> bool {
    let first = path
        .segments
        .first()
        .map(|part| part.ident.to_string())
        .unwrap_or_default();
    matches!(
        first.as_str(),
        "non_exhaustive"
            | "automatically_derived"
            | "doc"
            | "rustfmt"
            | "clippy"
            | "no_std"
            | "recursion_limit"
            | "type_length_limit"
            | "macro_use"
            // The walk followed it.
            | "path"
    )
}

fn is_lint(path: &syn::Path) -> bool {
    ["allow", "warn", "deny", "expect", "forbid"]
        .iter()
        .any(|name| path.is_ident(name))
}

/// Attributes shiba takes, but not inside a `cfg_attr`, and that change nothing.
fn is_hint(path: &syn::Path) -> bool {
    ["must_use", "inline", "cold", "track_caller", "deprecated"]
        .iter()
        .any(|name| path.is_ident(name))
}

/// Whether a `cfg_attr` only ever adds idle attributes, lints and hints.
fn is_idle_condition(attribute: &syn::Attribute) -> bool {
    let metas = attribute
        .parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated)
        .unwrap_or_default();
    metas.len() > 1
        && metas
            .iter()
            .skip(1)
            .map(syn::Meta::path)
            .all(|path| is_idle(path) || is_lint(path) || is_hint(path))
}

/// Whether shiba knows every predicate of `meta`, or a later rule rewrites it.
pub fn is_known(meta: &syn::Meta) -> bool {
    const KNOWN: [&str; 19] = [
        "debug_assertions",
        "doc",
        "docsrs",
        "doctest",
        "feature",
        "miri",
        "panic",
        "target_arch",
        "target_endian",
        "target_env",
        "target_family",
        "target_feature",
        "target_has_atomic",
        "target_os",
        "target_pointer_width",
        "target_vendor",
        "test",
        "unix",
        "windows",
    ];
    match meta {
        syn::Meta::List(list) => {
            ["all", "any", "not"]
                .iter()
                .any(|name| list.path.is_ident(name))
                && list
                    .parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated)
                    .is_ok_and(|metas| metas.iter().all(is_known))
        }
        _ => KNOWN.iter().any(|name| meta.path().is_ident(name)),
    }
}

/// What to write for a `windows_subsystem`, or for a `cfg_attr` that sets it: only that and the
/// lints, which are all that shiba takes there.
fn subsystem(attribute: &syn::Attribute, text: &str) -> Option<String> {
    let sets = |meta: &syn::Meta| meta.path().is_ident("windows_subsystem");
    if sets(&attribute.meta) {
        return Some(text[range(attribute)].to_string());
    }
    if !attribute.path().is_ident("cfg_attr") {
        return None;
    }
    let metas = attribute
        .parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated)
        .ok()?;
    let mut metas = metas.iter();
    let mut parts = vec![metas.next().filter(|when| is_known(when))?];
    parts.extend(metas.filter(|meta| sets(meta) || is_lint(meta.path())));
    let found = parts[1..].iter().any(|meta| sets(meta));
    let parts: Vec<&str> = parts.into_iter().map(|meta| &text[range(meta)]).collect();
    found.then(|| format!("#![cfg_attr({})]", parts.join(", ")))
}

/// Whether it is `#[tokio::test(start_paused = true)]`.
fn starts_paused(attribute: &syn::Attribute) -> bool {
    let metas = attribute
        .parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated)
        .unwrap_or_default();
    metas.iter().any(|meta| {
        matches!(meta, syn::Meta::NameValue(pair) if pair.path.is_ident("start_paused")
            && !matches!(&pair.value, Expr::Lit(value)
                if matches!(&value.lit, syn::Lit::Bool(on) if !on.value)))
    })
}

pub fn is_idle_attribute(attribute: &syn::Attribute) -> bool {
    let path = attribute.path();
    is_idle(path) || (path.is_ident("cfg_attr") && is_idle_condition(attribute))
}

/// shiba has no `#![cfg(..)]`: that of a file goes to each item, and an item's own before it.
/// Every line stays where it is, for what later rules report.
fn wholes(text: &str, file: &syn::File, edits: &mut Edits, out: &mut Rewritten) {
    let mut wholes = Wholes {
        text,
        edits,
        done: 0,
    };
    let whole = wholes.inner(&file.attrs);
    for item in &file.items {
        wholes.give(item, &whole);
    }
    wholes.visit_file(file);
    let done = wholes.done;
    count(&mut out.counts, "R3 attributes", done);
}

struct Wholes<'a> {
    text: &'a str,
    edits: &'a mut Edits,
    done: usize,
}

impl Wholes<'_> {
    /// Take the `#![cfg(..)]` out of `attributes`, as `#[cfg(..)]`.
    fn inner(&mut self, attributes: &[syn::Attribute]) -> Vec<String> {
        let mut found = Vec::new();
        for attribute in attributes {
            if matches!(attribute.style, syn::AttrStyle::Inner(_))
                && attribute.path().is_ident("cfg")
            {
                let place = range(attribute);
                let text = &self.text[place.clone()];
                found.push(if text.contains('\n') {
                    format!("#[{}]", attribute.meta.to_token_stream())
                } else {
                    text.replacen('!', "", 1)
                });
                self.edits
                    .replace(place, "\n".repeat(text.matches('\n').count()));
                self.done += 1;
            }
        }
        found
    }

    /// Write `cfgs` before `item`, after its doc comment.
    fn give(&mut self, item: &syn::Item, cfgs: &[String]) {
        if cfgs.is_empty() {
            return;
        }
        let docs = (attributes(item).iter())
            .filter(|attribute| matches!(attribute.style, syn::AttrStyle::Outer))
            .map(range)
            .filter(|place| !self.text[place.clone()].starts_with('#'));
        let at = docs
            .map(|place| place.end)
            .max()
            .map_or(range(item).start, |end| {
                let rest = &self.text[end..];
                end + rest.len() - rest.trim_start().len()
            });
        self.edits.before(at, format!("{} ", cfgs.join(" ")));
    }
}

impl<'ast> Visit<'ast> for Wholes<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let own = self.inner(attributes(item));
        self.give(item, &own);
        visit::visit_item(self, item);
    }
}

/// Whether it turns on what only a nightly compiler has.
fn is_unstable(attribute: &syn::Attribute) -> bool {
    let path = attribute.path();
    path.is_ident("feature")
        || path.is_ident("cfg_attr")
            && attribute
                .parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated)
                .is_ok_and(|metas| {
                    metas.len() > 1
                        && metas
                            .iter()
                            .skip(1)
                            .all(|meta| meta.path().is_ident("feature"))
                })
}

/// Whether it is `#[cfg(doctest)]`.
fn is_doctest(attribute: &syn::Attribute) -> bool {
    attribute.path().is_ident("cfg")
        && attribute
            .parse_args::<syn::Path>()
            .is_ok_and(|path| path.is_ident("doctest"))
}

/// What `shiba_link` gives every Windows program.
const LINKED: [&str; 7] = [
    "advapi32", "bcrypt", "kernel32", "ntdll", "shell32", "userenv", "ws2_32",
];

/// Whether it links a library that shiba gives every Windows program.
fn is_linked(attribute: &syn::Attribute) -> bool {
    attribute.path().is_ident("link")
        && attribute
            .parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated)
            .is_ok_and(|metas| {
                metas.iter().any(|meta| {
                    let syn::Meta::NameValue(pair) = meta else {
                        return false;
                    };
                    let Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(name),
                        ..
                    }) = &pair.value
                    else {
                        return false;
                    };
                    let name = name.value().to_ascii_lowercase();
                    pair.path.is_ident("name")
                        && LINKED.contains(&name.strip_suffix(".dll").unwrap_or(&name))
                })
            })
}

pub fn attributes(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(item) => &item.attrs,
        syn::Item::Enum(item) => &item.attrs,
        syn::Item::ExternCrate(item) => &item.attrs,
        syn::Item::Fn(item) => &item.attrs,
        syn::Item::ForeignMod(item) => &item.attrs,
        syn::Item::Impl(item) => &item.attrs,
        syn::Item::Macro(item) => &item.attrs,
        syn::Item::Mod(item) => &item.attrs,
        syn::Item::Static(item) => &item.attrs,
        syn::Item::Struct(item) => &item.attrs,
        syn::Item::Trait(item) => &item.attrs,
        syn::Item::TraitAlias(item) => &item.attrs,
        syn::Item::Type(item) => &item.attrs,
        syn::Item::Union(item) => &item.attrs,
        syn::Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

impl<'ast> Visit<'ast> for Names<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        // Only `rustdoc` ever has it, or does something with the macro.
        let is_docs = matches!(item, syn::Item::Macro(item)
            if last_name(&item.mac.path) == "doctest"
                && (item.mac.path.segments[0].ident == "doc_comment"
                    || self.crates.crates.values().any(|name| name == "doc-comment")));
        if is_docs || attributes(item).iter().any(is_doctest) {
            self.drop(range(item));
            self.count("R3 attributes");
            let line = item.span().start().line;
            let text = "documentation tests were dropped: shiba runs none of these";
            self.out.findings.push((line, text.to_string()));
            return;
        }
        visit::visit_item(self, item);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.ignored_there(item);
        self.paused(item);
        self.scoped(|names| visit::visit_item_fn(names, item));
    }

    fn visit_attribute(&mut self, attribute: &'ast syn::Attribute) {
        let place = range(attribute);
        let source = &self.text[place.clone()];
        // A doc comment is an attribute to `syn`.
        if !source.starts_with('#') {
            return;
        }
        let inner = matches!(attribute.style, syn::AttrStyle::Inner(_));
        let path = attribute.path();
        let line = attribute.span().start().line;
        if path.is_ident("doc") {
            if let syn::Meta::NameValue(pair) = &attribute.meta {
                if let Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(value),
                    ..
                }) = &pair.value
                {
                    let mark = if self.bare.contains(&place.start) {
                        "//"
                    } else if inner {
                        "//!"
                    } else {
                        "///"
                    };
                    let start = self.text[..place.start].rfind('\n').map_or(0, |at| at + 1);
                    let before = &self.text[start..place.start];
                    let rest = &self.text[place.end..];
                    if before.trim().is_empty() {
                        let blank = rest.len() - rest.trim_start_matches([' ', '\r']).len();
                        // What follows on the line gets one of its own.
                        let (place, end) = if rest[blank..].starts_with('\n') {
                            (place, String::new())
                        } else {
                            (place.start..place.end + blank, format!("\n{before}"))
                        };
                        let value = value.value();
                        let lines: Vec<String> = value
                            .split('\n')
                            .map(|line| format!("{mark} {}", line.trim()).trim_end().to_string())
                            .collect();
                        self.edits
                            .replace(place, lines.join(&format!("\n{before}")) + &end);
                        self.count("R3 attributes");
                        return;
                    }
                }
                self.out
                    .findings
                    .push((line, "a `doc` attribute was dropped".to_string()));
            }
        }
        let kept = subsystem(attribute, self.text).filter(|_| inner);
        if let Some(kept) = kept {
            if !self.program {
                let text = "`windows_subsystem` was dropped: this is no program's main file";
                self.out.findings.push((line, text.to_string()));
                self.drop(place);
                self.count("R3 attributes");
            } else if source != kept {
                self.edits.replace(place, kept);
                self.count("R3 attributes");
            }
            return;
        }
        if path.is_ident("windows_subsystem") || source.contains("windows_subsystem") {
            self.out.findings.push((
                line,
                "`windows_subsystem` was dropped: the program opens a console on Windows"
                    .to_string(),
            ));
        } else if inner && path.is_ident("cfg") {
            // `wholes` moved it where shiba has a place for it.
            return;
        } else if inner && (is_lint(path) && place.start >= self.head || is_unstable(attribute)) {
            // shiba has no `#![..]` inside a `mod` or a function.
        } else if !is_idle_attribute(attribute) && !is_linked(attribute) {
            let last = last_name(path);
            if path.segments.len() == 2 && last == "test" {
                if starts_paused(attribute) && !self.stands("tokio") {
                    let text = "`start_paused` was dropped: the test waits for real time";
                    self.out.findings.push((line, text.to_string()));
                }
                self.edits.replace(place, "#[test]");
                self.count("R13 async");
            } else if path.segments.len() == 2 && last == "main" {
                self.drop(place);
                self.count("R13 async");
            }
            return;
        }
        self.drop(place);
        self.count("R3 attributes");
    }

    fn visit_fields_unnamed(&mut self, fields: &'ast syn::FieldsUnnamed) {
        // shiba has neither lints nor doc comments on them.
        for attribute in fields.unnamed.iter().flat_map(|field| &field.attrs) {
            let place = range(attribute);
            if self.text[place.clone()].starts_with("///") {
                self.edits.replace(place.start..place.start + 3, "//");
            } else if is_lint(attribute.path()) {
                self.drop(place);
            } else {
                continue;
            }
            self.count("R3 attributes");
        }
        visit::visit_fields_unnamed(self, fields);
    }

    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if module.content.is_none() {
            // shiba has no `mod name;`: its doc comment would go to the next item.
            for attribute in &module.attrs {
                let place = range(attribute);
                if self.text[place.clone()].starts_with("///") {
                    self.edits.replace(place.start..place.start + 3, "//");
                    self.count("R3 attributes");
                }
            }
        }
        visit::visit_item_mod(self, module);
    }

    fn visit_signature(&mut self, signature: &'ast syn::Signature) {
        self.given.clear();
        self.made.clear();
        self.sorts.clear();
        if let Some(word) = &signature.asyncness {
            self.keyword(range(word));
        }
        visit::visit_signature(self, signature);
        self.near.clear();
        for input in &signature.inputs {
            if let syn::FnArg::Typed(input) = input {
                if let Some(name) = single(&input.pat) {
                    let mut found = BTreeSet::new();
                    crate::names::words(input.ty.to_token_stream(), &mut found);
                    self.near.insert(name.to_string(), found);
                }
            }
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let of = match &*item.self_ty {
            syn::Type::Path(ty) => Some(last_name(&ty.path)),
            _ => None,
        };
        let outer = std::mem::replace(&mut self.of, of);
        self.also(item);
        visit::visit_item_impl(self, item);
        self.of = outer;
    }

    /// `fn lock(&self) -> LockResult<..> { self.0.lock() }`
    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        visit::visit_impl_item_fn(self, item);
        let mut found = BTreeSet::new();
        crate::names::words(item.sig.output.to_token_stream(), &mut found);
        if self.crates.in_words(&found, "LockResult") {
            if let Some(syn::Stmt::Expr(last, None)) = item.block.stmts.last() {
                self.guard(last);
            }
        }
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        if let Some(word) = &closure.asyncness {
            self.keyword(range(word));
        }
        self.scoped(|names| {
            for input in &closure.inputs {
                names.visit_pat(input);
                // `|e| e.into_inner()`
                if let (syn::Pat::Ident(name), true) =
                    (input, names.poison.contains(&range(closure).start))
                {
                    names.sorts.put(&name.ident, Sort::Other, None);
                }
            }
            names.visit_return_type(&closure.output);
            names.visit_expr(&closure.body);
        });
    }

    fn visit_pat_type(&mut self, typed: &'ast syn::PatType) {
        visit::visit_pat_type(self, typed);
        if let syn::Pat::Ident(name) = &*typed.pat {
            let path = self.scope.full(locks::held(&typed.ty));
            let sort = self.crates.sort_of_type(&path, &self.scope);
            self.sorts.put(&name.ident, sort, path.last().cloned());
        }
    }

    fn visit_field_pat(&mut self, field: &'ast syn::FieldPat) {
        visit::visit_field_pat(self, field);
        if let (syn::Pat::Ident(name), syn::Member::Named(of)) = (&*field.pat, &field.member) {
            let sort = self.crates.sort_of_field(&format!(".{of}"));
            self.sorts.put(&name.ident, sort, None);
        }
    }

    fn visit_pat_tuple_struct(&mut self, pattern: &'ast syn::PatTupleStruct) {
        visit::visit_pat_tuple_struct(self, pattern);
        let on = last_name(&pattern.path);
        for (at, part) in pattern.elems.iter().enumerate() {
            if let syn::Pat::Ident(name) = part {
                let sort = match on.as_str() {
                    "Poisoned" => Sort::Other,
                    "Err" if self.errs => Sort::Other,
                    "Err" => Sort::Unknown,
                    _ if pattern.path.segments.len() > 1 || self.crates.variants.contains(&on) => {
                        Sort::Unknown
                    }
                    _ => self.crates.sort_of_field(&format!("{on}.{at}")),
                };
                self.sorts.put(&name.ident, sort, None);
            }
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.scoped(|names| visit::visit_block(names, block));
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.scoped(|names| {
            for attribute in &arm.attrs {
                names.visit_attribute(attribute);
            }
            names.visit_pat(&arm.pat);
            // Not for the patterns inside.
            names.errs = false;
            names.visit_expr(&arm.body);
        });
    }

    fn visit_expr_await(&mut self, wait: &'ast syn::ExprAwait) {
        visit::visit_expr_await(self, wait);
        let base = range(&*wait.base).end;
        let gap = base..range(&wait.await_token).end;
        if !self.stands("tokio") && !self.crates.there.is_empty() {
            match self.here.call(&wait.base, &|_| None) {
                // Not known here to be done: the check decides.
                Called::Outside(path)
                    if (path.first()).is_some_and(|head| self.crates.there.contains(head)) =>
                {
                    self.edits.replace(range(&wait.await_token), "wait_task()");
                    self.count("R13 async");
                    return;
                }
                Called::Unknown => (self.out.differ)
                    .push((wait.await_token.span.start().line, UNKNOWN.to_string())),
                _ => {}
            }
        }
        comments::erase(self.text, gap, &self.holders, self.edits);
        self.count("R13 async");
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        // Not a call: `visit_expr_call` keeps those from here.
        let names: Vec<String> = (path.path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        let own = match names.as_slice() {
            [ty, method] if path.qself.is_none() && method == "to_string" => Some(ty.as_str()),
            _ => None,
        };
        if let Some(ty) = own.filter(|ty| PLAIN.contains(ty)) {
            self.edits
                .replace(range(path), format!("|s: &{ty}| s.to_string()"));
            self.count("R18 `std` forms");
        }
        visit::visit_expr_path(self, path);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        // Here it is a number.
        if matches!(&*call.func, Expr::Path(path) if last_name(&path.path) == "available_parallelism")
            && call.args.is_empty()
            && !self.crates.functions.contains("available_parallelism")
        {
            let place = range(call);
            self.edits
                .before(place.start, "std::num::NonZeroUsize::new(");
            self.edits.after(
                place.end,
                ").ok_or(std::io::Error::from(std::io::ErrorKind::Unsupported))",
            );
            self.count("R18 `std` forms");
        }
        if !matches!(&*call.func, Expr::Path(_)) {
            self.visit_expr(&call.func);
        }
        for argument in &call.args {
            self.visit_expr(argument);
        }
    }

    fn visit_expr_unary(&mut self, unary: &'ast syn::ExprUnary) {
        // `*b"GB"` is the array; here `b"GB"` is a slice.
        if let (syn::UnOp::Deref(_), Expr::Lit(value)) = (&unary.op, &*unary.expr) {
            if let syn::Lit::ByteStr(bytes) = &value.lit {
                let bytes: Vec<String> = bytes.value().iter().map(byte).collect();
                let array = match bytes.len() {
                    0 => "[0u8; 0]".to_string(),
                    _ => format!("[{}]", bytes.join(", ")),
                };
                self.edits.replace(range(unary), array);
                self.count("R18 `std` forms");
                return;
            }
        }
        if let (syn::UnOp::Deref(_), Expr::MethodCall(call)) = (&unary.op, &*unary.expr) {
            let known = owner(&call.receiver)
                .is_some_and(|name| self.crates.all_have(&name, "RangeInclusive"));
            if known && call.args.is_empty() && (call.method == "start" || call.method == "end") {
                self.edits.replace(range(&unary.op), "");
                let gap = range(&call.method).end..range(call).end;
                self.edits.replace(gap, "");
                self.count("R18 `std` forms");
            }
        }
        visit::visit_expr_unary(self, unary);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        // `tls` has one provider, always there.
        if call.method == "install_default" && is_rustls_provider(&call.receiver) {
            let place = range(call);
            self.edits.replace(place, "Ok::<(), ()>(())");
            self.count("R18 `std` forms");
            self.out.differ.push((
                call.span().start().line,
                "a second `install_default` gives `Ok` here, and an error in Rust".to_string(),
            ));
            return;
        }
        let handles = ["unwrap_or_else", "map_err", "or_else", "map_or_else"]
            .iter()
            .any(|name| call.method == name);
        if handles && locks::fails(&call.receiver) {
            self.poison
                .extend(call.args.first().map(|given| range(given).start));
        }
        visit::visit_expr_method_call(self, call);
        if matches!(
            call.method.to_string().as_str(),
            "ok" | "map" | "map_err" | "map_or" | "and_then" | "is_ok" | "is_err"
        ) {
            self.guard(&call.receiver);
        }
        if call.method == "try_lock" && call.args.is_empty() && self.is_std_mutex(&call.receiver) {
            self.edits.after(range(&call.method).end, "_result");
            self.count("R16 locks as a `Result`");
        }
        // `v.get(1..3)`: here `get` of a slice takes a number only.
        if (call.method == "get" || call.method == "get_mut")
            && call.args.len() == 1
            && matches!(call.args.first(), Some(Expr::Range(_)))
            && !self.is_own_lock(call)
        {
            self.edits.after(range(&call.method).end, "_range");
            self.count("R18 `std` forms");
        }
        self.inner_of_guard(call);
        self.apart(call);
        // `b".."` is a slice.
        if call.method == "as_slice"
            && matches!(&*call.receiver, Expr::Lit(value) if matches!(value.lit, syn::Lit::ByteStr(_)))
        {
            let gap = range(&*call.receiver).end..range(call).end;
            comments::erase(self.text, gap, &self.holders, self.edits);
            self.count("R18 `std` forms");
        }
        if self.waits_on_std(call) {
            self.edits.after(range(&call.method).end, "_result");
            self.count("R16 locks as a `Result`");
        }
        if call.method == "fetch_update" && call.args.len() == 3 {
            let last = range(&call.args[2]).start;
            if call.args.iter().take(2).all(is_ordering) {
                let gap = range(&call.args[0]).start..last;
                comments::erase(self.text, gap, &self.holders, self.edits);
                self.count("R18 `std` forms");
            }
        }
        let Expr::MethodCall(lock) = &*call.receiver else {
            return;
        };
        let new = match lock.method.to_string().as_str() {
            "lock" => "lock_ignore_poison",
            "read" => "read_ignore_poison",
            "write" => "write_ignore_poison",
            _ => return,
        };
        if call.method == "unwrap_or_else"
            && lock.args.is_empty()
            && call.args.len() == 1
            && call.args.first().is_some_and(is_into_inner)
            && !self.is_own_lock(lock)
        {
            // It may be on a type that derefs to a lock and has a `lock` of its own.
            let owns = self.crates.having.get(&lock.method.to_string());
            if owns.is_some_and(|on| on.iter().any(|on| self.crates.derefs.contains(on))) {
                self.edits.after(range(&lock.method).end, "_result");
                self.count("R16 locks as a `Result`");
                return;
            }
            self.edits.replace(range(&lock.method), new);
            let gap = range(lock).end..range(call).end;
            comments::erase(self.text, gap, &self.holders, self.edits);
            self.count("R8 poisoned locks");
        }
    }

    fn visit_expr_try(&mut self, exit: &'ast syn::ExprTry) {
        visit::visit_expr_try(self, exit);
        self.guard(&exit.expr);
    }

    fn visit_expr_let(&mut self, test: &'ast syn::ExprLet) {
        // The value is read before the names are new.
        self.visit_expr(&test.expr);
        let outer = std::mem::replace(&mut self.errs, locks::fails(&test.expr));
        self.visit_pat(&test.pat);
        self.errs = outer;
        if is_ok_of(&test.pat) {
            self.guard(&test.expr);
        }
    }

    fn visit_expr_if(&mut self, choice: &'ast syn::ExprIf) {
        self.scoped(|names| visit::visit_expr_if(names, choice));
    }

    fn visit_expr_while(&mut self, again: &'ast syn::ExprWhile) {
        self.scoped(|names| visit::visit_expr_while(names, again));
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        // `let seen = seen.into_inner()`: the value is read before the name is new.
        for attribute in &local.attrs {
            self.visit_attribute(attribute);
        }
        if let Some(init) = &local.init {
            self.visit_local_init(init);
        }
        let known = local.init.as_ref().map(|init| {
            let value = match &local.pat {
                // `let Ok(m) = Arc::try_unwrap(m) else ..`
                syn::Pat::TupleStruct(_) => locks::taken(&init.expr),
                syn::Pat::Ident(_) => Some(&*init.expr),
                _ => None,
            };
            let of = value.and_then(|value| self.sorts.made_with(value));
            (value.map_or(Sort::Unknown, |value| self.sort(value)), of)
        });
        let outer = self.errs;
        self.errs = (local.init.as_ref()).is_some_and(|init| locks::fails(&init.expr));
        self.visit_pat(&local.pat);
        self.errs = outer;
        if let (Some((sort, of)), syn::Pat::Ident(_) | syn::Pat::TupleStruct(_)) =
            (known, &local.pat)
        {
            if let Some(name) = single(&local.pat).filter(|_| sort != Sort::Unknown || of.is_some())
            {
                self.sorts.put(name, sort, of);
            }
        }
        if let Some(init) = local.init.as_ref().filter(|_| is_ok_of(&local.pat)) {
            self.guard(&init.expr);
        }
        if let (Some(name), Some(init)) = (single(&local.pat), &local.init) {
            if let Some(from) = maker(&init.expr) {
                self.given.insert(name.to_string(), from);
            }
            let mut found = BTreeSet::new();
            crate::names::words(init.expr.to_token_stream(), &mut found);
            self.made.insert(name.to_string(), found);
        }
    }

    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        self.given.remove(&name.ident.to_string());
        self.near.remove(&name.ident.to_string());
        self.made.remove(&name.ident.to_string());
        self.sorts.put(&name.ident, Sort::Unknown, None);
        visit::visit_pat_ident(self, name);
    }

    fn visit_expr_match(&mut self, choice: &'ast syn::ExprMatch) {
        self.visit_expr(&choice.expr);
        let outer = self.errs;
        for arm in &choice.arms {
            self.errs = locks::fails(&choice.expr);
            self.visit_arm(arm);
        }
        self.errs = outer;
        if choice.arms.iter().any(|arm| is_ok_of(&arm.pat)) {
            self.guard(&choice.expr);
        }
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let arguments = arguments(call);
        // `fmt` would write its text into the message, `{}` and all.
        if call.path.is_ident("assert")
            && arguments.len() == 1
            && matches!(call.delimiter, syn::MacroDelimiter::Paren(_))
        {
            self.edits.replace(range(&call.bang_token), "");
        }
        for argument in &arguments {
            self.visit_expr(argument);
        }
    }
}

impl Names<'_> {
    fn stands(&self, package: &str) -> bool {
        self.crates.standing.contains(package)
    }

    /// The body of a `#[tokio::test(start_paused = true)]` runs with a clock that stands still.
    fn paused(&mut self, item: &syn::ItemFn) {
        let found = (item.attrs.iter()).find(|one| {
            let path = one.path();
            path.segments.len() == 2 && last_name(path) == "test" && starts_paused(one)
        });
        let Some(head) = found.and_then(|one| one.path().segments.first()) else {
            return;
        };
        if self.stands("tokio") {
            let braces = item.block.brace_token.span;
            let start = format!(" {}::time::paused(|| {{", head.ident);
            self.edits.after(range(&braces.open()).end, start);
            self.edits.before(range(&braces.close()).start, "})\n");
            self.count("R13 async");
        }
    }

    /// `m.into_inner()`: here a lock gives what it held, not a `Result`.
    fn apart(&mut self, call: &syn::ExprMethodCall) {
        if call.method != "into_inner" || !call.args.is_empty() {
            return;
        }
        match self.sort(&call.receiver) {
            Sort::Lock => {
                self.edits.after(range(&call.method).end, "_result");
                self.count("R16 locks as a `Result`");
            }
            Sort::Unknown if self.crates.locks => self
                .out
                .differ
                .push((call.method.span().start().line, APART.to_string())),
            _ => {}
        }
    }

    fn sort(&self, value: &Expr) -> Sort {
        (self.sorts).sort(value, self.of.as_deref(), self.crates, &self.scope)
    }

    /// A type that derefs to a lock or a list has its own `lock` or `get` under the name that
    /// the calls get too.
    fn also(&mut self, item: &syn::ItemImpl) {
        let on = match &*item.self_ty {
            syn::Type::Path(ty) => last_name(&ty.path),
            _ => return,
        };
        if !self.crates.derefs.contains(&on) {
            return;
        }
        for method in &item.items {
            let syn::ImplItem::Fn(method) = method else {
                continue;
            };
            let sig = &method.sig;
            let name = sig.ident.to_string();
            let given: Vec<_> = sig.inputs.iter().skip(1).collect();
            let mut words = BTreeSet::new();
            crate::names::words(sig.output.to_token_stream(), &mut words);
            let fails = ["Result", "LockResult"]
                .iter()
                .any(|name| self.crates.in_words(&words, name));
            // It may be given a range.
            let ranged = given.first().is_some_and(|given| {
                let text = given.to_token_stream().to_string();
                let generic = sig.generics.type_params().next().is_some();
                text.contains("Range") || text.contains("impl ") || generic
            });
            let (end, passed) = match (name.as_str(), given.as_slice()) {
                ("lock" | "read" | "write" | "into_inner", []) if fails => {
                    ("_result", String::new())
                }
                ("get" | "get_mut", [syn::FnArg::Typed(at)]) if ranged => match &*at.pat {
                    syn::Pat::Ident(at) => ("_range", at.ident.to_string()),
                    _ => continue,
                },
                _ => continue,
            };
            if sig.receiver().is_none() || sig.asyncness.is_some() {
                continue;
            }
            let other = format!("{name}{end}");
            let taken = [&self.crates.having, &self.crates.through]
                .iter()
                .any(|all| all.get(&other).is_some_and(|all| all.contains(&on)));
            if taken || item.trait_.is_some() {
                self.out.differ.push((
                    sig.ident.span().start().line,
                    format!(
                        "a call written as `{other}` goes past this `{name}`, to what `{on}` \
                         derefs to"
                    ),
                ));
                continue;
            }
            let conditions: String = (method.attrs.iter())
                .filter(|attribute| attribute.path().is_ident("cfg"))
                .map(|attribute| format!("{}\n    ", &self.text[range(attribute)]))
                .collect();
            let place = range(sig);
            let named = range(&sig.ident);
            let vis = &self.text[range(&method.vis)];
            let text = format!(
                "\n\n    {conditions}{vis} {}{other}{} {{\n        self.{name}({passed})\n    }}",
                &self.text[place.start..named.start],
                &self.text[named.end..place.end]
            );
            self.edits.after(range(method).end, text);
            self.count("R16 locks as a `Result`");
        }
    }

    /// `m.lock().unwrap().unwrap()`: the second one is of what is inside, but here a guard has
    /// an `unwrap` of its own.
    fn inner_of_guard(&mut self, call: &syn::ExprMethodCall) {
        let unwraps = |call: &syn::ExprMethodCall| {
            matches!(call.method.to_string().as_str(), "unwrap" | "expect")
        };
        let Expr::MethodCall(first) = &*call.receiver else {
            return;
        };
        let Expr::MethodCall(lock) = &*first.receiver else {
            return;
        };
        let name = lock.method.to_string();
        let locks = matches!(name.as_str(), "lock" | "read" | "write");
        if !(locks && unwraps(call) && unwraps(first) && lock.args.is_empty()) {
            return;
        }
        // One of the project's own that gives a `Result<Option<_>, _>`.
        let own = (self.crates.returns.get(&name).into_iter().flatten())
            .any(|words| words.contains("Option") || words.contains("Result"));
        if own {
            return;
        }
        self.edits.before(range(lock).start, "(*");
        let gap = range(lock).end..range(first).end;
        comments::erase(self.text, gap, &self.holders, self.edits);
        self.edits.after(range(lock).end, ")");
        self.count("R8 poisoned locks");
    }

    /// `#[cfg_attr(windows, ignore)]` on a test: the test is there where it is not
    /// ignored, and an empty one that is ignored where it is.
    fn ignored_there(&mut self, item: &syn::ItemFn) {
        if !(item.attrs.iter()).any(|one| last_name(one.path()) == "test") {
            return;
        }
        for attribute in &item.attrs {
            if !attribute.path().is_ident("cfg_attr") {
                continue;
            }
            let metas = attribute
                .parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated)
                .unwrap_or_default();
            let metas: Vec<&syn::Meta> = metas.iter().collect();
            let [there, ignore] = metas[..] else {
                continue;
            };
            if !ignore.path().is_ident("ignore") {
                continue;
            }
            let (there, ignore) = (&self.text[range(there)], &self.text[range(ignore)]);
            let name = &item.sig.ident;
            let place = range(attribute);
            // The conditions it has besides hold for both.
            let also: String = (item.attrs.iter())
                .filter(|one| one.path().is_ident("cfg"))
                .map(|one| format!("{}\n", &self.text[range(one)]))
                .collect();
            self.edits
                .replace(place.clone(), format!("#[cfg(not({there}))]"));
            self.edits.before(
                range(item).start,
                format!("{also}#[cfg({there})]\n#[test]\n#[{ignore}]\nfn {name}() {{}}\n\n"),
            );
            self.count("R3 attributes");
            self.out.differ.push((
                attribute.span().start().line,
                format!("the test `{name}` is empty where it is ignored (`{there}`)"),
            ));
        }
    }

    /// `lock` used as a `Result`: in shiba it is the guard. Only on a name whose
    /// every declaration is a lock, since a socket and a file have these too.
    fn guard(&mut self, lock: &Expr) {
        let Expr::MethodCall(call) = lock else {
            return;
        };
        let kind = match call.method.to_string().as_str() {
            "lock" => "Mutex",
            "read" | "write" => "RwLock",
            _ => return,
        };
        if !call.args.is_empty() || !self.holds(&call.receiver, kind) {
            return;
        }
        self.edits.after(range(&call.method).end, "_result");
        self.count("R16 locks as a `Result`");
    }

    /// Whether `value` is known to be a `kind`, by its declaration or by what a local is made of.
    fn holds(&self, value: &Expr, kind: &str) -> bool {
        if let Expr::Field(field) = value {
            if let syn::Member::Unnamed(at) = &field.member {
                let has =
                    |name: &String| self.crates.all_have(&format!("{name}.{}", at.index), kind);
                return match &*field.base {
                    Expr::Path(path) if path.path.is_ident("self") => {
                        self.of.as_ref().is_some_and(has)
                    }
                    base => owner(base).is_some_and(|name| {
                        match (self.near.get(&name)).or_else(|| self.made.get(&name)) {
                            Some(words) => words.iter().any(has),
                            None => (self.crates.typed.get(&name))
                                .is_some_and(|all| all.iter().all(|words| words.iter().any(has))),
                        }
                    }),
                };
            }
        }
        let Some(name) = owner(value) else {
            return false;
        };
        if self.crates.all_have(&name, kind) {
            return true;
        }
        if !matches!(value, Expr::Path(_)) {
            return false;
        }
        if let Some(words) = self.near.get(&name) {
            return self.crates.in_words(words, kind);
        }
        if let Some(from) = self.given.get(&name) {
            if self.crates.all_return(from, kind) {
                return true;
            }
        }
        // `let a = Arc::clone(&state.a);`
        let made = |words: &BTreeSet<String>| {
            self.crates.in_words(words, kind)
                || words
                    .iter()
                    .any(|word| self.crates.all_have(&format!(".{word}"), kind))
        };
        // `let a = state.a().or_err()?;`
        if let Some(words) = self.made.get(&name) {
            return made(words) || words.iter().any(|word| self.crates.all_return(word, kind));
        }
        (self.crates.typed.get(&name)).is_some_and(|all| all.iter().all(made))
    }

    /// Whether `lock` is on a type of the project's own that has a method of that name.
    fn is_own_lock(&self, lock: &syn::ExprMethodCall) -> bool {
        let name = lock.method.to_string();
        let own = |words: &BTreeSet<String>| {
            !["Mutex", "RwLock"]
                .iter()
                .any(|kind| self.crates.in_words(words, kind))
                && words.iter().any(|word| self.crates.defined.contains(word))
        };
        self.crates.methods.contains(&name)
            && owner(&lock.receiver).is_some_and(|on| match self.near.get(&on) {
                Some(words) => own(words),
                None => (self.crates.typed.get(&on)).is_some_and(|all| all.iter().all(own)),
            })
    }

    /// Whether `call` waits on a `Condvar` of `std`. A receiver of unknown type counts if
    /// the project has no such method: the arguments tell it from other waits.
    fn waits_on_std(&self, call: &syn::ExprMethodCall) -> bool {
        let name = call.method.to_string();
        let given = match name.as_str() {
            "wait" => 1,
            "wait_while" | "wait_timeout" => 2,
            "wait_timeout_while" => 3,
            _ => return false,
        };
        let mut on = &call.receiver;
        while let Expr::Field(field) = &**on {
            if matches!(field.member, syn::Member::Named(_)) {
                break;
            }
            on = &field.base;
        }
        call.args.len() == given
            && match owner(on).filter(|name| self.crates.typed.contains_key(name)) {
                Some(owner) => {
                    self.crates.all_have(&owner, "Condvar")
                        && (self.is_from_std("Condvar") || self.crates.all_have(&owner, "std"))
                }
                None => self.is_from_std("Condvar") && !self.crates.methods.contains(&name),
            }
    }

    /// Whether every `use` of a `name` is of the one in `std::sync`.
    fn is_from_std(&self, name: &str) -> bool {
        (self.crates.imported.get(name))
            .is_some_and(|all| all.iter().all(|path| *path == ["std", "sync", name]))
    }

    /// Whether `lock`, or what it is an element of, is a `std` `Mutex`: a file and
    /// tokio's have a `try_lock` too.
    fn is_std_mutex(&self, lock: &Expr) -> bool {
        let lock = match lock {
            Expr::Index(at) => &*at.expr,
            lock => lock,
        };
        let name = match (lock, &self.of) {
            (Expr::Field(field), Some(of)) if is_self(&field.base) => match &field.member {
                syn::Member::Unnamed(at) => Some(format!("{of}.{}", at.index)),
                syn::Member::Named(_) => owner(lock),
            },
            _ => owner(lock),
        };
        let Some(name) = name else {
            return false;
        };
        let has = |word: &str| match self.given.get(&name) {
            Some(from) if matches!(lock, Expr::Path(_)) => self.crates.all_return(from, word),
            _ => self.crates.all_have(&name, word),
        };
        has("Mutex") && !has("tokio") && (self.is_from_std("Mutex") || has("std"))
    }

    /// Delete `async` and the space after it.
    fn keyword(&mut self, word: Range<usize>) {
        let rest = &self.text[word.end..];
        let end = word.end + (rest.len() - rest.trim_start().len());
        self.edits.replace(word.start..end, "");
        self.count("R13 async");
    }
}

fn is_self(value: &Expr) -> bool {
    matches!(value, Expr::Path(path) if path.path.is_ident("self"))
}

/// The last name of `b`, `a::b` or `b()`; of `a.b` it is `.b`.
pub fn owner(value: &Expr) -> Option<String> {
    match value {
        Expr::Field(field) => match &field.member {
            syn::Member::Named(name) => Some(format!(".{name}")),
            syn::Member::Unnamed(_) => None,
        },
        Expr::Path(path) => path.path.segments.last().map(|part| part.ident.to_string()),
        Expr::Call(call) => owner(&call.func),
        Expr::MethodCall(call) => Some(call.method.to_string()),
        Expr::Paren(inner) => owner(&inner.expr),
        Expr::Reference(inner) => owner(&inner.expr),
        _ => None,
    }
}

/// The name that `a`, `Ok(a)` or `Some(a)` binds.
fn single(pattern: &syn::Pat) -> Option<&syn::Ident> {
    match pattern {
        syn::Pat::Ident(name) => Some(&name.ident),
        syn::Pat::TupleStruct(pattern) if pattern.elems.len() == 1 => single(&pattern.elems[0]),
        _ => None,
    }
}

/// The function whose value `value` is, maybe out of a `Result` or an `Option`.
fn maker(value: &Expr) -> Option<String> {
    match value {
        Expr::Try(value) => maker(&value.expr),
        Expr::MethodCall(call)
            if matches!(
                call.method.to_string().as_str(),
                "unwrap" | "expect" | "clone"
            ) =>
        {
            maker(&call.receiver)
        }
        Expr::MethodCall(_) | Expr::Call(_) => owner(value),
        _ => None,
    }
}

/// `Ordering::SeqCst`, of an atomic.
fn is_ordering(value: &Expr) -> bool {
    matches!(value, Expr::Path(path) if matches!(
        last_name(&path.path).as_str(),
        "Relaxed" | "Release" | "Acquire" | "AcqRel" | "SeqCst"
    ))
}

/// `Ok(..)`, `Ok(..) if ..` or `Ok(..) | ..`.
pub fn is_ok_of(pattern: &syn::Pat) -> bool {
    match pattern {
        syn::Pat::TupleStruct(pattern) => pattern.path.is_ident("Ok"),
        syn::Pat::Guard(pattern) => is_ok_of(&pattern.pat),
        syn::Pat::Paren(pattern) => is_ok_of(&pattern.pat),
        syn::Pat::Or(all) => all.cases.iter().any(is_ok_of),
        _ => false,
    }
}

/// A byte as a literal.
fn byte(value: &u8) -> String {
    match value {
        b'\'' | b'\\' => format!("b'\\{}'", char::from(*value)),
        b' '..=b'~' => format!("b'{}'", char::from(*value)),
        _ => format!("{value}u8"),
    }
}

/// `|e| e.into_inner()` or `PoisonError::into_inner`.
fn is_into_inner(argument: &Expr) -> bool {
    match argument {
        Expr::Path(path) => {
            let names: Vec<String> = path
                .path
                .segments
                .iter()
                .rev()
                .take(2)
                .map(|part| part.ident.to_string())
                .collect();
            names == ["into_inner", "PoisonError"]
        }
        Expr::Closure(closure) => {
            let Some(syn::Pat::Ident(name)) = closure.inputs.first() else {
                return false;
            };
            let mut body = &*closure.body;
            if let Expr::Block(block) = body {
                match block.block.stmts.as_slice() {
                    [Stmt::Expr(value, None)] => body = value,
                    _ => return false,
                }
            }
            let Expr::MethodCall(call) = body else {
                return false;
            };
            call.method == "into_inner"
                && call.args.is_empty()
                && matches!(&*call.receiver, Expr::Path(path) if path.path.is_ident(&name.ident))
        }
        _ => false,
    }
}

// ---- R1 and R15 -------------------------------------------------------------

fn breaks(text: &str, file: &syn::File, edits: &mut Edits, out: &mut Rewritten) {
    let mut delimiters = vec![(0, Delimiter::Brace)];
    if let Ok(tokens) = text.parse::<TokenStream>() {
        nesting(tokens, Delimiter::Brace, &mut delimiters);
    }
    // The tokens above have spans of their own, so the tree's still hold.
    Breaks {
        text,
        delimiters,
        edits,
        out,
    }
    .visit_file(file);
}

/// The innermost delimiter from each offset on.
fn nesting(tokens: TokenStream, outer: Delimiter, found: &mut Vec<(usize, Delimiter)>) {
    for token in tokens {
        if let TokenTree::Group(group) = token {
            let place = group.span().byte_range();
            found.push((place.start + 1, group.delimiter()));
            nesting(group.stream(), group.delimiter(), found);
            found.push((place.end, outer));
        }
    }
}

struct Breaks<'a> {
    text: &'a str,
    delimiters: Vec<(usize, Delimiter)>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

impl Breaks<'_> {
    /// Whether `gap` breaks a line where a line break ends a statement.
    fn breaks(&self, gap: &Range<usize>) -> bool {
        if gap.start >= gap.end || !self.text[gap.clone()].contains('\n') {
            return false;
        }
        let at = self
            .delimiters
            .partition_point(|(start, _)| *start <= gap.start);
        self.delimiters[at - 1].1 == Delimiter::Brace
    }

    fn count(&mut self, rule: &'static str) {
        count(&mut self.out.counts, rule, 1);
    }

    /// Put an operator that leads a line at the end of the one before.
    fn lead(&mut self, left: usize, operator: Range<usize>) {
        if !self.breaks(&(left..operator.start)) {
            return;
        }
        self.edits
            .after(left, format!(" {}", &self.text[operator.clone()]));
        self.erase(operator);
        self.count("R1 line breaks");
    }

    /// Delete an operator and the spaces after it on its line.
    fn erase(&mut self, operator: Range<usize>) {
        let rest = &self.text[operator.end..];
        let blank = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        self.edits.replace(operator.start..operator.end + blank, "");
    }

    fn parens(&mut self, whole: Range<usize>) {
        self.edits.before(whole.start, "(");
        self.edits.after(whole.end, ")");
    }

    /// Take the line break out of `gap`; with a comment in it, put `whole` in
    /// parentheses, where a line break means nothing.
    fn join(&mut self, gap: Range<usize>, whole: Range<usize>, between: &str) {
        if !self.breaks(&gap) {
            return;
        }
        if self.text[gap.clone()].trim().is_empty() {
            self.edits.replace(gap, between);
        } else {
            self.parens(whole);
        }
        self.count("R1 line breaks");
    }

    /// Put `word` and what is around it on one line; whether it could.
    fn word(&mut self, start: usize, word: Range<usize>, end: usize) -> bool {
        let blank = |gap: Range<usize>| self.text[gap].trim().is_empty();
        if !self.breaks(&(start..end)) || !blank(start..word.start) || !blank(word.end..end) {
            return false;
        }
        let word = format!(" {} ", &self.text[word]);
        self.edits.replace(start..end, word);
        self.count("R1 line breaks");
        true
    }

    /// `keyword value`, whose value is on the next line.
    fn value(&mut self, keyword: usize, value: &Expr) {
        let value = range(value);
        let gap = keyword..value.start;
        if !self.breaks(&gap) {
            return;
        }
        if self.text[gap.clone()].trim().is_empty() {
            self.edits.replace(gap, " ");
        } else {
            self.edits.after(keyword, " (");
            self.edits.after(value.end, ")");
        }
        self.count("R1 line breaks");
    }

    /// The `+` after a bound; with a comment in `gap`, it goes before that.
    fn bound(&mut self, gap: Range<usize>, plus: &Range<usize>) {
        if !self.breaks(&gap) {
            return;
        }
        if self.text[gap.clone()].trim().is_empty() {
            self.edits.replace(gap, " ");
        } else {
            self.edits.after(gap.start, " +");
            self.edits.replace(plus.clone(), "");
        }
        self.count("R1 line breaks");
    }

    fn bounds(&mut self, bounds: &Punctuated<syn::TypeParamBound, Token![+]>) {
        let mut left = None;
        for pair in bounds.pairs() {
            let place = range(*pair.value());
            // `+ use<>`: what it borrows is read from the body here.
            if matches!(pair.value(), syn::TypeParamBound::PreciseCapture(_)) {
                let after = pair.punct().map(|plus| range(*plus).end);
                match (left.take(), after) {
                    (Some((bound, _)), None) => self.edits.replace(bound..place.end, ""),
                    (before, Some(after)) => {
                        let blank =
                            self.text[after..].len() - self.text[after..].trim_start().len();
                        self.edits.replace(place.start..after + blank, "");
                        left = before;
                    }
                    (None, None) => {}
                }
                self.count("R19 syntax forms");
                continue;
            }
            if let Some((bound, plus)) = left.take() {
                let plus: Range<usize> = plus;
                self.bound(bound..plus.start, &plus);
                let gap = plus.end..place.start;
                if self.breaks(&gap) && self.text[gap.clone()].trim().is_empty() {
                    self.edits.replace(gap, " ");
                }
            }
            left = pair.punct().map(|plus| (place.end, range(*plus)));
        }
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Class {
    Arithmetic,
    Shift,
    Bit,
    Comparison,
    And,
    Or,
    Assign,
}

fn class(operator: &BinOp) -> Class {
    match operator {
        BinOp::Add(_) | BinOp::Sub(_) | BinOp::Mul(_) | BinOp::Div(_) | BinOp::Rem(_) => {
            Class::Arithmetic
        }
        BinOp::Shl(_) | BinOp::Shr(_) => Class::Shift,
        BinOp::BitAnd(_) | BinOp::BitOr(_) | BinOp::BitXor(_) => Class::Bit,
        BinOp::And(_) => Class::And,
        BinOp::Or(_) => Class::Or,
        BinOp::Eq(_) | BinOp::Lt(_) | BinOp::Le(_) | BinOp::Ne(_) | BinOp::Ge(_) | BinOp::Gt(_) => {
            Class::Comparison
        }
        _ => Class::Assign,
    }
}

/// Whether shiba asks for parentheses where Rust has a rule: `inner` directly
/// under `outer`.
fn is_mixed(outer: &BinOp, inner: &BinOp) -> bool {
    match (class(outer), class(inner)) {
        (Class::Bit, Class::Bit) | (Class::Shift, Class::Shift) => {
            std::mem::discriminant(outer) != std::mem::discriminant(inner)
        }
        (Class::Bit | Class::Comparison, Class::Shift)
        | (Class::Comparison | Class::And | Class::Or, Class::Bit)
        | (Class::Or, Class::And) => true,
        _ => false,
    }
}

impl<'ast> Visit<'ast> for Breaks<'_> {
    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &arguments(call) {
            self.visit_expr(argument);
        }
    }

    fn visit_expr_binary(&mut self, binary: &'ast syn::ExprBinary) {
        visit::visit_expr_binary(self, binary);
        for side in [&*binary.left, &*binary.right] {
            if let Expr::Binary(inner) = side {
                if is_mixed(&binary.op, &inner.op) {
                    self.parens(range(inner));
                    self.count("R15 mixed operators");
                }
            }
        }
        let left = range(&*binary.left).end;
        let operator = range(&binary.op);
        match class(&binary.op) {
            // These may lead a line.
            Class::And | Class::Or => {}
            Class::Assign => {
                if self.breaks(&(left..operator.start)) {
                    self.edits.replace(left..operator.start, " ");
                    self.count("R1 line breaks");
                }
                self.value(operator.end, &binary.right);
            }
            _ => self.lead(left, operator),
        }
    }

    fn visit_expr_assign(&mut self, assign: &'ast syn::ExprAssign) {
        visit::visit_expr_assign(self, assign);
        self.lead(range(&*assign.left).end, range(&assign.eq_token));
    }

    fn visit_expr_unary(&mut self, unary: &'ast syn::ExprUnary) {
        visit::visit_expr_unary(self, unary);
        self.value(range(&unary.op).end, &unary.expr);
    }

    fn visit_expr_if(&mut self, choice: &'ast syn::ExprIf) {
        visit::visit_expr_if(self, choice);
        self.value(range(&choice.if_token).end, &choice.cond);
    }

    fn visit_expr_while(&mut self, again: &'ast syn::ExprWhile) {
        visit::visit_expr_while(self, again);
        self.value(range(&again.while_token).end, &again.cond);
    }

    fn visit_expr_match(&mut self, of: &'ast syn::ExprMatch) {
        visit::visit_expr_match(self, of);
        self.value(range(&of.match_token).end, &of.expr);
    }

    fn visit_expr_return(&mut self, exit: &'ast syn::ExprReturn) {
        visit::visit_expr_return(self, exit);
        if let Some(value) = &exit.expr {
            self.value(range(&exit.return_token).end, value);
        }
    }

    fn visit_expr_break(&mut self, exit: &'ast syn::ExprBreak) {
        visit::visit_expr_break(self, exit);
        if let Some(value) = &exit.expr {
            let word = exit.label.as_ref().map_or(range(&exit.break_token), range);
            self.value(word.end, value);
        }
    }

    fn visit_expr_cast(&mut self, cast: &'ast syn::ExprCast) {
        visit::visit_expr_cast(self, cast);
        let word = range(&cast.as_token);
        let before = range(&*cast.expr).end..word.start;
        let after = word.end..range(&*cast.ty).start;
        if self.breaks(&before) || self.breaks(&after) {
            self.parens(range(cast));
            self.count("R1 line breaks");
        }
    }

    fn visit_expr_range(&mut self, span: &'ast syn::ExprRange) {
        visit::visit_expr_range(self, span);
        let dots = range(&span.limits);
        let before = span
            .start
            .as_ref()
            .map(|start| range(&**start).end..dots.start);
        let after = span.end.as_ref().map(|end| dots.end..range(&**end).start);
        if before.into_iter().chain(after).any(|gap| self.breaks(&gap)) {
            self.parens(range(span));
            self.count("R1 line breaks");
        }
    }

    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        visit::visit_expr_for_loop(self, each);
        let (pattern, word) = (range(&*each.pat).end, range(&each.in_token));
        if !self.word(pattern, word.clone(), range(&*each.expr).start) {
            self.value(word.end, &each.expr);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        visit::visit_item_impl(self, item);
        if let Some((path, word)) = &item.trait_ {
            self.word(range(path).end, range(word), range(&*item.self_ty).start);
        }
    }

    fn visit_expr_index(&mut self, index: &'ast syn::ExprIndex) {
        visit::visit_expr_index(self, index);
        let open = index.bracket_token.span.open().byte_range().start;
        self.join(range(&*index.expr).end..open, range(index), "");
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        visit::visit_expr_call(self, call);
        let open = call.paren_token.span.open().byte_range().start;
        self.join(range(&*call.func).end..open, range(call), "");
    }

    fn visit_expr_try(&mut self, attempt: &'ast syn::ExprTry) {
        visit::visit_expr_try(self, attempt);
        let mark = range(&attempt.question_token).start;
        self.join(range(&*attempt.expr).end..mark, range(attempt), "");
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        visit::visit_local(self, local);
        let Some(init) = &local.init else {
            return;
        };
        self.lead(range(&local.pat).end, range(&init.eq_token));
        if let Some((word, other)) = &init.diverge {
            let end = range(&*init.expr).end;
            let word = range(word);
            let open = range(&**other).start;
            let gap = end..word.start;
            if self.breaks(&gap) || self.breaks(&(word.end..open)) {
                if self.text[gap].trim().is_empty() && self.text[word.end..open].trim().is_empty() {
                    self.edits.replace(end..open, " else ");
                } else {
                    // `else {` goes up, and the comments into the block.
                    self.edits.after(end, " else {");
                    self.edits.replace(word, "");
                    self.edits.replace(open..open + 1, "");
                }
                self.count("R1 line breaks");
            }
        }
    }

    fn visit_signature(&mut self, signature: &'ast syn::Signature) {
        visit::visit_signature(self, signature);
        if let syn::ReturnType::Type(arrow, _) = &signature.output {
            let close = signature.paren_token.span.close().byte_range().end;
            self.lead(close, range(arrow));
        }
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        visit::visit_item_const(self, item);
        self.lead(range(&*item.ty).end, range(&item.eq_token));
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        visit::visit_item_static(self, item);
        self.lead(range(&*item.ty).end, range(&item.eq_token));
    }

    fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
        visit::visit_impl_item_const(self, item);
        self.lead(range(&item.ty).end, range(&item.eq_token));
    }

    fn visit_type_param(&mut self, param: &'ast syn::TypeParam) {
        visit::visit_type_param(self, param);
        self.bounds(&param.bounds);
    }

    fn visit_predicate_type(&mut self, predicate: &'ast syn::PredicateType) {
        visit::visit_predicate_type(self, predicate);
        self.bounds(&predicate.bounds);
    }

    fn visit_type_impl_trait(&mut self, ty: &'ast syn::TypeImplTrait) {
        visit::visit_type_impl_trait(self, ty);
        self.bounds(&ty.bounds);
    }

    fn visit_type_trait_object(&mut self, ty: &'ast syn::TypeTraitObject) {
        visit::visit_type_trait_object(self, ty);
        self.bounds(&ty.bounds);
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        visit::visit_item_trait(self, item);
        self.bounds(&item.supertraits);
    }
}

// ---- R12 --------------------------------------------------------------------

fn values(_: &str, file: &syn::File, edits: &mut Edits, out: &mut Rewritten) {
    Values { edits, out }.visit_file(file);
}

struct Values<'a> {
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

impl Values<'_> {
    /// `value` is used, so a block it ends in must not give what its last
    /// `expr;` gives: in Rust that is `()`.
    fn used(&mut self, value: &Expr) {
        match value {
            Expr::Block(block) => self.block(&block.block),
            Expr::Unsafe(block) => self.block(&block.block),
            Expr::If(choice) => {
                // Without an `else` it is `()` in both.
                if let Some((_, other)) = &choice.else_branch {
                    self.block(&choice.then_branch);
                    self.used(other);
                }
            }
            Expr::Match(choice) => {
                for arm in &choice.arms {
                    self.used(&arm.body);
                }
            }
            Expr::Paren(inner) => self.used(&inner.expr),
            _ => {}
        }
    }

    fn block(&mut self, block: &syn::Block) {
        let end = match block.stmts.last() {
            Some(Stmt::Expr(value, None)) => return self.used(value),
            Some(Stmt::Expr(value, Some(end))) if !is_quiet(value) => range(end).end,
            Some(Stmt::Macro(call)) => match &call.semi_token {
                Some(end) if !is_quiet_macro(&call.mac) => range(end).end,
                _ => return,
            },
            _ => return,
        };
        self.edits.after(end, " ()");
        count(&mut self.out.counts, "R12 discarded values", 1);
    }

    /// A function's own `()` drops its last value; `impl Trait` would take it.
    fn function(&mut self, signature: &syn::Signature, block: &syn::Block) {
        if matches!(&signature.output, syn::ReturnType::Type(_, ty) if matches!(**ty, syn::Type::ImplTrait(_)))
        {
            if let Some(Stmt::Local(last)) = block.stmts.last() {
                // shiba cannot tell the type of a block that ends in a `let`.
                self.edits.after(range(last).end, " ()");
                count(&mut self.out.counts, "R12 discarded values", 1);
            }
            self.block(block);
        }
    }
}

/// Whether `value;` is `()` anyway, or never ends.
fn is_quiet(value: &Expr) -> bool {
    match value {
        Expr::Assign(_)
        | Expr::Return(_)
        | Expr::Break(_)
        | Expr::Continue(_)
        | Expr::While(_)
        | Expr::ForLoop(_)
        | Expr::Loop(_) => true,
        Expr::Binary(binary) => class(&binary.op) == Class::Assign,
        Expr::If(choice) => choice.else_branch.is_none(),
        Expr::Macro(call) => is_quiet_macro(&call.mac),
        _ => false,
    }
}

fn is_quiet_macro(call: &syn::Macro) -> bool {
    matches!(
        last_name(&call.path).as_str(),
        "print"
            | "println"
            | "eprint"
            | "eprintln"
            | "assert"
            | "assert_eq"
            | "assert_ne"
            | "debug_assert"
            | "debug_assert_eq"
            | "debug_assert_ne"
            | "panic"
            | "unreachable"
            | "todo"
            | "unimplemented"
            | "bail"
    )
}

impl<'ast> Visit<'ast> for Values<'_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.function(&item.sig, &item.block);
        visit::visit_item_fn(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.function(&item.sig, &item.block);
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        if let Some(block) = &item.default {
            self.function(&item.sig, block);
        }
        visit::visit_trait_item_fn(self, item);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &arguments(call) {
            self.used(argument);
            self.visit_expr(argument);
        }
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let Some(init) = &local.init {
            self.used(&init.expr);
        }
        visit::visit_local(self, local);
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        self.used(&item.expr);
        visit::visit_item_const(self, item);
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        self.used(&item.expr);
        visit::visit_item_static(self, item);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            Expr::Closure(closure) => self.used(&closure.body),
            Expr::Call(call) => call.args.iter().for_each(|value| self.used(value)),
            Expr::MethodCall(call) => {
                self.used(&call.receiver);
                call.args.iter().for_each(|value| self.used(value));
            }
            Expr::Struct(new) => new.fields.iter().for_each(|field| self.used(&field.expr)),
            Expr::Array(list) => list.elems.iter().for_each(|value| self.used(value)),
            Expr::Tuple(list) => list.elems.iter().for_each(|value| self.used(value)),
            Expr::Repeat(repeat) => self.used(&repeat.expr),
            Expr::Assign(assign) => self.used(&assign.right),
            Expr::Binary(binary) => {
                self.used(&binary.left);
                self.used(&binary.right);
            }
            Expr::Unary(unary) => self.used(&unary.expr),
            Expr::Reference(reference) => self.used(&reference.expr),
            Expr::Let(choice) => self.used(&choice.expr),
            Expr::Match(choice) => self.used(&choice.expr),
            Expr::Return(exit) => exit.expr.iter().for_each(|value| self.used(value)),
            Expr::Break(exit) => exit.expr.iter().for_each(|value| self.used(value)),
            _ => {}
        }
        visit::visit_expr(self, expr);
    }
}

/// `rustls::crypto::ring::default_provider()`.
fn is_rustls_provider(expr: &Expr) -> bool {
    let Expr::Call(call) = expr else { return false };
    let Expr::Path(path) = &*call.func else {
        return false;
    };
    let names: Vec<String> = (path.path.segments.iter())
        .map(|segment| segment.ident.to_string())
        .collect();
    names.len() == 4 && names[..2] == ["rustls", "crypto"] && names[3] == "default_provider"
}

#[cfg(test)]
mod tests {
    use super::breaks;
    use crate::edits::Edits;
    use crate::oracle::{compare, parse};
    use crate::tree;

    fn rewrite(text: &str) -> Option<Result<super::Rewritten, &'static str>> {
        super::rewrite(text, &crate::names::Crate::default())
    }

    /// The crate of `text`, which uses the packages `names`.
    fn using(names: &[&str], text: &str) -> crate::names::Crate {
        let mut crates = crate::names::Crate::default();
        for name in names {
            crates.beside.insert((*name).into());
            crates.standing.insert((*name).into());
            crates.crates.insert((*name).into(), (*name).into());
        }
        let file = syn::parse_file(text).expect("Rust");
        crates.wires = crate::serdes::wires(&file).into();
        crates.add(&file, text.parse().expect("tokens"));
        crates
    }

    /// What is written beside an item is there only when the item is.
    #[test]
    fn what_is_made_has_the_condition_of_its_item() {
        let of = |names: &[&str], items: &[&str]| {
            let on = "#[cfg(feature = \"on\")]\n";
            let text: String = items.iter().map(|item| format!("{on}{item}\n")).collect();
            let crates = using(names, &text);
            let new = (super::rewrite(&text, &crates).expect("Rust")).expect("still Rust");
            let file = syn::parse_file(&new.text).expect("still Rust");
            assert!(
                file.items.len() > items.len(),
                "nothing is made: {}",
                new.text
            );
            for item in &file.items {
                let on = super::conditions(super::attributes(item), &new.text);
                assert_eq!(on, "#[cfg(feature = \"on\")]\n", "{names:?}: {}", new.text);
            }
        };
        of(
            &[],
            &[
                "#[derive(Copy)]\nstruct A(u8);",
                "impl Clone for A { fn clone(&self) -> A { *self } }",
            ],
        );
        of(
            &[],
            &[
                "#[derive(Eq)]\nenum A { B }",
                "impl PartialEq for A { fn eq(&self, _: &A) -> bool { true } }",
            ],
        );
        of(
            &[],
            &["fn main() -> std::process::ExitCode { std::process::ExitCode::SUCCESS }"],
        );
        of(
            &["thiserror"],
            &["#[derive(Debug, thiserror::Error)]\nenum A {\n    #[error(\"b\")]\n    B(#[from] std::io::Error),\n}"],
        );
        of(
            &["zeroize"],
            &["#[derive(zeroize::Zeroize, zeroize::ZeroizeOnDrop)]\nstruct A { b: u8 }"],
        );
        of(
            &["axum"],
            &["#[derive(Clone, axum::extract::FromRef)]\nstruct A { b: B, c: C }"],
        );
        of(&["tauri"], &["#[tauri::command]\nfn go(a: u8) -> u8 { a }"]);
        for item in [
            "#[derive(sqlx::FromRow)]\nstruct A { b: i32 }",
            "#[derive(sqlx::Type)]\nstruct A(i32);",
            "#[derive(sqlx::Type)]\nenum A { B, C }",
            "impl<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> for A { }",
            "impl<'r> sqlx::Decode<'r, sqlx::Postgres> for A { }",
        ] {
            of(&["sqlx"], &[item]);
        }
        let reads = "fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u8, D::Error> { todo!() }";
        of(&["serde"], &[reads]);
        of(
            &["serde"],
            &["#[derive(Serialize, Deserialize)]\nstruct A {\n    \
               #[serde(serialize_with = \"put\", deserialize_with = \"get\")]\n    b: u8,\n}"],
        );
    }

    /// Two types with other conditions do not share the module for their functions.
    #[test]
    fn a_module_for_two_functions_is_there_for_each_condition() {
        let one = |name: &str| {
            format!(
                "#[cfg({name})]\n#[derive(Serialize, Deserialize)]\nstruct {name} {{\n    \
                 #[serde(serialize_with = \"put\", deserialize_with = \"get\")]\n    b: u8,\n}}\n"
            )
        };
        let text = one("unix") + &one("windows");
        let crates = using(&["serde"], &text);
        let new = super::rewrite(&text, &crates)
            .expect("Rust")
            .expect("still Rust")
            .text;
        for wanted in [
            "#[cfg(unix)]\nmod put__get__json {",
            "with = \"put__get__json\"",
            "#[cfg(windows)]\nmod put__get__json_2 {",
            "with = \"put__get__json_2\"",
        ] {
            assert!(new.contains(wanted), "no {wanted} in {new}");
        }
    }

    /// `body` of a function, rewritten.
    #[track_caller]
    fn body(body: &str) -> String {
        let text = whole(&format!("fn f() {{\n{body}\n}}\n"));
        let text = text.strip_prefix("fn f() {\n").expect("the function");
        text.strip_suffix("\n}\n").expect("its end").to_string()
    }

    #[track_caller]
    fn whole(text: &str) -> String {
        let new = rewrite(text).expect("Rust").expect("still Rust").text;
        let file = tree::parse(&new, syn::parse_file).expect("still Rust");
        let verdict = compare(&file, &parse(&new));
        assert!(verdict.differ.is_empty(), "read differently: {new}");
        new
    }

    #[test]
    fn a_test_ignored_on_one_system_is_two() {
        let text = "#[test]\n#[cfg_attr(windows, ignore = \"no sh\")]\nfn a() {\n    b();\n}\n";
        let new = rewrite(text).expect("Rust").expect("still Rust");
        let wanted = "#[cfg(windows)]\n#[test]\n#[ignore = \"no sh\"]\nfn a() {}\n\n\
                      #[test]\n#[cfg(not(windows))]\nfn a() {\n    b();\n}\n";
        assert_eq!(new.text, wanted);
        assert_eq!(new.differ.len(), 1);
    }

    #[test]
    fn a_paused_test_has_a_clock_that_stands_still() {
        let mut crates = crate::names::Crate::default();
        crates.standing.insert("tokio".into());
        crates.crates.insert("tokio".into(), "tokio".into());
        let text = "#[tokio::test(start_paused = true)]\nasync fn a() {\n    b();\n}\n";
        let new = super::rewrite(text, &crates)
            .expect("Rust")
            .expect("still Rust");
        assert_eq!(
            new.text,
            "#[test]\nfn a() { tokio::time::paused(|| {\n    b(); ()\n})\n}\n"
        );
        assert!(new.findings.is_empty());
    }

    #[test]
    fn a_program_keeps_its_windows_subsystem() {
        let when = "not(debug_assertions)";
        let kept = format!("#![cfg_attr({when}, windows_subsystem = \"windows\")]");
        let mixed = format!("#![cfg_attr({when}, windows_subsystem = \"windows\", no_std)]");
        let plain = "#![windows_subsystem = \"windows\"]";
        for (rust, wanted) in [
            (
                format!("{plain}\nfn main() {{}}\n"),
                format!("{plain}\nfn main() {{}}\n"),
            ),
            (
                format!("{kept}\nfn main() {{}}\n"),
                format!("{kept}\nfn main() {{}}\n"),
            ),
            (
                format!("{mixed}\nfn main() {{}}\n"),
                format!("{kept}\nfn main() {{}}\n"),
            ),
            (format!("{plain}\nfn a() {{}}\n"), "fn a() {}\n".to_string()),
        ] {
            let new = rewrite(&rust).expect("Rust").expect("still Rust");
            assert_eq!(new.text, wanted, "from {rust}");
            assert_eq!(
                new.findings.is_empty(),
                rust.contains("main"),
                "from {rust}"
            );
        }
        // A condition of the build's own stays unknown.
        let when = |when: &str| {
            format!("#![cfg_attr({when}, windows_subsystem = \"windows\")]\nfn main() {{}}\n")
        };
        for env in [
            "all(target_env = \"msvc\", not(test))",
            "target_env = \"gnu\"",
            "target_env = r#\"msvc\"#",
        ] {
            let new = rewrite(&when(env)).expect("Rust").expect("still Rust");
            assert_eq!((new.text, new.findings.len()), (when(env), 0));
        }
        let new = rewrite(&when("not(my_console)")).expect("Rust");
        let new = new.expect("still Rust");
        assert_eq!(
            (new.text.as_str(), new.findings.len()),
            ("fn main() {}\n", 1)
        );
        // A module is no program, whatever it defines.
        let calls = crate::scopes::Calls::default();
        let crates = crate::names::Crate::default();
        let here = crate::scopes::Here::new(&calls, (0, vec!["a".into()]));
        let new = super::rewrite_in(&when("test"), &crates, &here, "app::a");
        let new = new.expect("Rust").expect("still Rust");
        assert_eq!(
            (new.text.as_str(), new.findings.len()),
            ("fn main() {}\n", 1)
        );
    }

    #[test]
    fn attributes_of_a_whole_file() {
        let cases = [
            // `rustdoc` alone has it.
            (
                "#[cfg(doctest)]\ndoc_comment::doctest!(\"README.md\");\nfn a() {}\n",
                "fn a() {}\n",
            ),
            (
                "#![cfg(windows)]\n\nuse b::c;\n/// D.\n#[test]\nfn a() {}\n#[cfg(doctest)]\nmod d {}\n",
                "\n\n#[cfg(windows)] use b::c;\n/// D.\n#[cfg(windows)] #[test]\nfn a() {}\n",
            ),
            (
                "#![allow(dead_code)]\n#![feature(x)]\n#![cfg_attr(y, feature(x))]\nfn a() {\n    #![allow(unused)]\n    b();\n}\n",
                "#![allow(dead_code)]\nfn a() {\n    b();\n}\n",
            ),
            (
                "mod a {\n    #![allow(unused)]\n    fn b() {}\n}\n",
                "mod a {\n    fn b() {}\n}\n",
            ),
            (
                "/// D.\nmod a {\n    //! E.\n    #![cfg(unix)]\n    fn b() {\n        #![cfg(test)]\n    }\n}\n",
                "/// D.\n#[cfg(unix)] mod a {\n    //! E.\n    \n    #[cfg(test)] fn b() {\n        \n    }\n}\n",
            ),
            (
                "#![cfg(unix)]\n#[test]\n#[cfg_attr(windows, ignore)]\nfn a() {}\n",
                "\n#[cfg(unix)]\n#[cfg(windows)]\n#[test]\n#[ignore]\nfn a() {}\n\n#[cfg(unix)] #[test]\n#[cfg(not(windows))]\nfn a() {}\n",
            ),
            (
                "fn a() {\n    for b\n        in [1]\n    {}\n}\n",
                "fn a() {\n    for b in [1]\n    {}\n}\n",
            ),
            // Every Windows program has the first, and not the second.
            (
                "#[link(name = \"kernel32.dll\", kind = \"raw-dylib\")]\nextern \"C\" {}\n#[link(name = \"z\")]\nextern \"C\" {}\n",
                "extern \"C\" {}\n#[link(name = \"z\")]\nextern \"C\" {}\n",
            ),
            (
                "impl<T: Clone> Iterator\n    for A<T>\n{\n    type Item = T;\n}\n",
                "impl<T: Clone> Iterator for A<T>\n{\n    type Item = T;\n}\n",
            ),
            (
                "fn a() {\n    for b in\n        [1, 2]\n    {}\n}\n",
                "fn a() {\n    for b in [1, 2]\n    {}\n}\n",
            ),
            (
                "#[cfg(test)]\ndoc_comment::doctest!(\"a.md\");\n#[cfg(any(doc, target_env = \"sgx\"))]\nuse b::c;\n",
                "#[cfg(any(any(), target_env = \"sgx\"))]\nuse b::c;\n",
            ),
        ];
        for (rust, wanted) in cases {
            let new = rewrite(rust).expect("Rust").expect("still Rust");
            assert_eq!(new.text, wanted, "from {rust}");
            let told = new
                .findings
                .iter()
                .any(|(_, text)| text.contains("documentation tests"));
            assert_eq!(told, rust.contains("doctest"), "from {rust}");
        }
    }

    #[test]
    fn std_spellings() {
        let cases = [
            (
                "#[cfg(all(unix, target_endian = \"big\"))]\nfn a() {}\n",
                "#[cfg(all(unix, any()))]\nfn a() {}\n",
            ),
            (
                "use std::io::{self, Result};\nfn a() -> Result<u8> { b() }\n",
                "use std::io::{self};\nfn a() -> std::io::Result<u8> { b() }\n",
            ),
            (
                "use std::alloc::{alloc, Layout};\nfn a(l: Layout) { alloc(l); }\n",
                "use std::alloc::{alloc_layout, Layout};\nfn a(l: Layout) { alloc_layout(l); }\n",
            ),
            (
                "#[derive(Debug, Eq)]\nstruct A<T>(T);\n",
                "#[derive(Debug)]\nstruct A<T>(T);\n\nimpl< T : Eq > Eq for A< T >  {}\n",
            ),
            (
                "use std::process::ExitCode;\nfn main() -> ExitCode { b() }\n",
                "use std::process::ExitCode;\nfn main_code() -> ExitCode { b() }\n\n\
                 fn main() {\n    main_code().exit_process();\n}\n",
            ),
        ];
        for (rust, wanted) in cases {
            assert_eq!(whole(rust), wanted, "from {rust}");
        }
        check(&[
            (
                "let a = NonZero::<u32>::new(1);",
                "let a = std::num::NonZeroU32::new(1);",
            ),
            ("let a = NonZero::new(b);", "let a = std::num::nonzero(b);"),
            ("size_of_val(&a);", "std::mem::size_of_val(&a);"),
            (
                "a.write_fmt(format_args!(\"b\"));",
                "a.write_fmt(&format!(\"b\"));",
            ),
            (
                "a.field(\"b\", &format_args!(\"c\"));",
                "a.field(\"b\", &{ let text = format!(\"c\"); \
                 std::fmt::from_fn(move |f| f.write_str(&text)) });",
            ),
            ("SocketAddr::V4(a);", "SocketAddr::from_v4(a);"),
            ("a.map(<[u8]>::len);", "a.map(|it| it.len());"),
            (
                "let a = <[u8; 2]>::try_from(b);",
                "let a = <[u8; 2] as TryFrom<_>>::try_from(b);",
            ),
        ]);
    }

    #[test]
    fn a_byte_string_is_a_slice() {
        check(&[("f(&b\"ab\".as_slice());", "f(&b\"ab\");")]);
    }

    #[test]
    fn a_second_unwrap_is_of_what_the_lock_holds() {
        check(&[
            ("m.lock().unwrap().unwrap();", "(*m.lock()).unwrap();"),
            (
                "m.lock().unwrap().take().unwrap();",
                "m.lock().unwrap().take().unwrap();",
            ),
        ]);
    }

    #[track_caller]
    fn check(cases: &[(&str, &str)]) {
        for (rust, wanted) in cases {
            assert_eq!(&body(rust), wanted, "from {rust}");
        }
    }

    #[test]
    fn try_lock_gives_a_result() {
        let new = |mutex: &str, lock: &str| {
            let text = format!(
                "use {mutex};\nstruct A {{\n    m: Mutex<u8>,\n    all: Vec<Mutex<u8>>,\n    \
                 t: tokio::sync::Mutex<u8>,\n    f: File,\n}}\n\
                 fn writer(a: &A) -> Result<Arc<Mutex<u8>>, u8> {{ x() }}\n\
                 fn open(a: &A) -> Result<File, u8> {{ x() }}\n\
                 fn f(a: &A) {{\n    {lock}.try_lock().is_ok();\n}}\n"
            );
            let file = syn::parse_file(&text).unwrap();
            let mut crates = crate::names::Crate::default();
            crates.add(&file, text.parse().unwrap());
            let new = super::rewrite(&text, &crates);
            new.is_some_and(|new| new.unwrap().text.contains("try_lock_result()"))
        };
        for lock in ["a.m", "a.all[0]"] {
            assert!(new("std::sync::Mutex", lock), "{lock}");
            assert!(!new("tokio::sync::Mutex", lock), "{lock}");
        }
        let local = "let Ok(w) = writer(a) else { return };\n    w";
        assert!(new("std::sync::Mutex", local));
        assert!(!new("tokio::sync::Mutex", local));
        assert!(!new("std::sync::Mutex", "let w = open(a)?;\n    w"));
        for lock in ["a.t", "a.f"] {
            assert!(!new("std::sync::Mutex", lock), "{lock}");
        }
    }

    #[test]
    fn a_wait_on_a_condvar_gives_a_result() {
        let new = |from: &str, wait: &str| {
            let text = format!(
                "use {from}::Condvar;\nstruct A {{\n    c: Condvar,\n    p: (Mutex<u8>, Condvar),\n    \
                 b: Barrier,\n    s: std::sync::Condvar,\n}}\nfn f(a: &A, child: Child) {{\n    let (m, v) = &*pair;\n    {wait};\n}}\n"
            );
            let file = syn::parse_file(&text).unwrap();
            let mut crates = crate::names::Crate::default();
            crates.add(&file, text.parse().unwrap());
            let new = super::rewrite(&text, &crates);
            new.is_some_and(|new| new.unwrap().text.contains("_result("))
        };
        for wait in [
            "g = a.c.wait(g).unwrap()",
            "a.p.1.wait_timeout_while(g, d, |b| *b)",
            "g = v.wait_timeout(g, d).unwrap().0",
        ] {
            assert!(new("std::sync", wait), "{wait}");
            assert!(!new("parking_lot", wait), "{wait}");
        }
        assert!(new("parking_lot", "a.s.wait(g)"));
        for wait in ["a.b.wait()", "child.wait_timeout(d)", "a.b.wait(g)"] {
            assert!(!new("std::sync", wait), "{wait}");
        }
    }

    #[test]
    fn a_paused_test_is_said() {
        for (given, told) in [
            ("start_paused = true", 1),
            ("start_paused = false", 0),
            ("flavor = \"x\"", 0),
        ] {
            let text = format!("#[tokio::test({given})]\nasync fn t() {{}}\n");
            let out = rewrite(&text).unwrap().unwrap();
            assert_eq!(out.findings.len(), told, "{given}");
        }
    }

    #[test]
    fn r1_puts_a_leading_operator_on_the_line_before() {
        check(&[
            ("a\n    - b", "a -\n    b"),
            ("let r = a // why\n    - b;", "let r = a - // why\n    b;"),
            (
                "let r = a\n    * b\n    - c;",
                "let r = a *\n    b -\n    c;",
            ),
            ("let r\n    = a;", "let r =\n    a;"),
            ("x\n    += 1;", "x += 1;"),
            ("x +=\n    1;", "x += 1;"),
            ("x += // why\n    1;", "x += ( // why\n    1);"),
            ("let r = a\n    ..3;", "let r = (a\n    ..3);"),
            ("let r = a\n    as u8;", "let r = (a\n    as u8);"),
            ("let r = v\n    [1];", "let r = v[1];"),
            ("return\n    a;", "return a;"),
            (
                "let Some(x) = a\nelse {\n    return;\n};",
                "let Some(x) = a else {\n    return;\n};",
            ),
            (
                "let Some(x) = a // why\nelse {\n    return;\n};",
                "let Some(x) = a else { // why\n \n    return;\n};",
            ),
            (
                "v.map(|x| {\n    x\n    - 3\n})",
                "v.map(|x| {\n    x -\n    3\n})",
            ),
        ]);
        assert_eq!(
            whole("fn f<T>(a: T)\n    -> T\nwhere\n    T: A\n        + B,\n{\n}\n"),
            "fn f<T>(a: T) ->\n    T\nwhere\n    T: A + B,\n{\n}\n"
        );
        assert_eq!(
            whole("fn f<T>()\nwhere\n    T: A\n        // why\n        + B,\n{\n}\n"),
            "fn f<T>()\nwhere\n    T: A +\n        // why\n         B,\n{\n}\n"
        );
    }

    #[test]
    fn r1_leaves_what_shiba_reads_as_rust_does() {
        for same in [
            "let r = a -\n    b;",
            "let r = a\n    && b\n    && c;",
            "let r = a\n    .b()\n    .c();",
            "g(a\n    - b);",
            "let r = (a\n    - b);",
            "let r = [a\n    - b];",
            "let r = \"\n    a\n    - b\";",
            "let r = r#\"a\n    - b\"#;",
            "// a\n// - b\ng();",
            "assert_eq!(a\n    - b, 1);",
            "other! { a.b() }",
            "assert!(a ~ b);",
            "a;\n-b",
        ] {
            assert_eq!(body(same), same);
        }
    }

    #[test]
    fn r2_makes_line_comments() {
        check(&[
            (
                "    /* one\n     * two\n     */\n    g();",
                "    // one\n    // two\n    g();",
            ),
            ("    g(); /* one */", "    g(); // one"),
            ("    g(1, /* one */ 2);", "    // one\n    g(1,  2);"),
            ("    g(1/*one*/+2);", "    // one\n    g(1 +2);"),
            (
                "    let s = \"\n  x\"; h(/* a */ 1);",
                "    let s = \"\n  x\"; // a\n  h( 1);",
            ),
            (
                "    /* a /* b */ c */\n    g();",
                "    // a /* b */ c\n    g();",
            ),
        ]);
        for same in [
            "let s = \"/* no */\";",
            "let s = r#\"\"/* no */\"#;",
            "let s = b\"\\\"/* no */\";",
            "let c = ['\"', '\\'', '/', '*'];",
            "// no /* no",
        ] {
            assert_eq!(body(same), same);
        }
        assert_eq!(
            whole("/*! no */\n/** One.\n * Two.\n */\nfn f<'a>(x: &'a str) {}\n"),
            "//! no\n/// One.\n/// Two.\nfn f<'a>(x: &'a str) {}\n"
        );
    }

    #[test]
    fn r3_drops_only_idle_attributes() {
        assert_eq!(
            whole(
                "#![no_std]\n#[doc(hidden)]\n#[inline]\n#[non_exhaustive]\npub struct A;\n\
                 #[doc = \" Hi.\"]\n#[cfg_attr(test, allow(dead_code))]\n\
                 #[cfg_attr(test, allow(dead_code), must_use)]\n\
                 #[cfg_attr(test, derive(Debug))]\n#[must_use] #[rustfmt::skip] fn f() {}\nmod m {\n    #![allow(dead_code)]\n    fn g() {}\n}\n"
            ),
            "#[inline]\npub struct A;\n/// Hi.\n#[cfg_attr(test, derive(Debug))]\n\
             #[must_use] fn f() {}\nmod m {\n    fn g() {}\n}\n"
        );
    }

    #[test]
    fn r8_takes_only_the_poison_idiom() {
        check(&[
            (
                "m.lock().unwrap_or_else(|e| e.into_inner());",
                "m.lock_ignore_poison();",
            ),
            (
                "m\n    .read()\n    .unwrap_or_else(PoisonError::into_inner);",
                "m\n    .read_ignore_poison();",
            ),
            (
                "m.lock()\n    // why\n    .unwrap_or_else(|e| e.into_inner());",
                "// why\nm.lock_ignore_poison();",
            ),
        ]);
        for same in [
            "m.lock().unwrap_or_else(|e| g(e));",
            "m.lock().unwrap_or_else(|e| d.into_inner());",
            "m.read(&mut b).unwrap_or_else(|e| e.into_inner());",
            "m.wait().unwrap_or_else(|e| e.into_inner());",
        ] {
            assert_eq!(body(same), same);
        }
    }

    #[test]
    fn r16_wraps_only_what_is_a_lock() {
        let types = "type Shared = Arc<Mutex<i32>>;\nstatic S: RwLock<i32> = RwLock::new(1);\n\
                     struct A { m: Mutex<i32>, s: Shared, ws: Socket, two: Mutex<i32> }\n\
                     struct B { two: File }\nstruct Cell(Arc<Mutex<i32>>);\nfn reg() -> &'static Mutex<i32> { &R }\n";
        let new = |body: &str| {
            let text = format!("{types}fn f(a: &A) {{\n{body}\n}}\n");
            let file = tree::parse(&text, syn::parse_file).expect("Rust");
            let mut crates = crate::names::Crate::default();
            crates.add(&file, text.parse().expect("tokens"));
            let out = super::rewrite(&text, &crates)
                .expect("Rust")
                .expect("still Rust");
            let start = out.text.find("fn f(a: &A) {\n").expect("f") + 14;
            (
                out.text[start..].trim_end_matches("\n}\n").to_string(),
                out.differ.len(),
            )
        };
        for (rust, wanted) in [
            (
                "let m = 1; a.m.lock().is_ok();",
                "let m = 1; a.m.lock_result().is_ok();",
            ),
            (
                "if let Ok(mut g) = a.m.lock() { *g = 3; }",
                "if let Ok(mut g) = a.m.lock_result() { *g = 3; }",
            ),
            (
                "a.s.lock().ok().map(|g| *g);",
                "a.s.lock_result().ok().map(|g| *g);",
            ),
            ("reg().lock().is_ok();", "reg().lock_result().is_ok();"),
            (
                "let Ok(g) = S.read() else { return; };",
                "let Ok(g) = S.read_result() else { return; };",
            ),
            (
                "let s = Arc::clone(&a.m); let g = s.lock().map_err(|_| 1)?;",
                "let s = Arc::clone(&a.m); let g = s.lock_result().map_err(|_| 1)?;",
            ),
            (
                "let c = Cell::new(); c.0.lock().ok();",
                "let c = Cell::new(); c.0.lock_result().ok();",
            ),
            (
                "let m = Mutex::new(1); m.lock()?;",
                "let m = Mutex::new(1); m.lock_result()?;",
            ),
            (
                "let m = Mutex::new(1); m.into_inner().unwrap();",
                "let m = Mutex::new(1); m.into_inner_result().unwrap();",
            ),
        ] {
            assert_eq!(new(rust), (wanted.to_string(), 0), "from {rust}");
        }
        for same in [
            "a.m.lock().unwrap();",
            "a.ws.read().ok();",
            "a.ws.lock().ok();",
            "a.m.read().ok();",
            "let m = File::open(p); m.lock().ok();",
            "a.two.lock().ok();",
            "io::stdin().lock().ok();",
            "let m = Cell::new(Some(1)); m.into_inner().unwrap();",
            "let m = BufWriter::new(Shared(Mutex::new(1))); m.into_inner().unwrap();",
            "let m = tokio::sync::Mutex::new(1); m.into_inner();",
            "let m = Cell::new(total(&Mutex::new(1))); m.into_inner().unwrap();",
            "if let Some(g) = a.m.lock() { g(); }",
        ] {
            assert_eq!(new(same), (same.to_string(), 0));
        }
        assert_eq!(
            new("a.m.lock().await.ok();"),
            ("a.m.lock().ok();".to_string(), 0)
        );
    }

    #[test]
    fn r16_keeps_a_lock_of_the_projects_own() {
        let text = "type Held<'a> = LockResult<MutexGuard<'a, i32>>;\nstruct Own(Mutex<i32>);\n\
                    impl Own {\n    fn lock(&self) -> Held<'_> {\n        self.0.lock()\n    }\n}\n\
                    static O: Own = Own::new();\n\
                    fn f(m: &Mutex<i32>) {\n    O.lock().unwrap_or_else(|e| e.into_inner());\n    \
                    m.lock().unwrap_or_else(|e| e.into_inner());\n    m.lock().ok();\n}\n";
        let file = tree::parse(text, syn::parse_file).expect("Rust");
        let mut crates = crate::names::Crate::default();
        crates.add(&file, text.parse().expect("tokens"));
        let out = super::rewrite(text, &crates)
            .expect("Rust")
            .expect("still Rust");
        let wanted = (text.replace("self.0.lock()", "self.0.lock_result()"))
            .replace(
                "m.lock().unwrap_or_else(|e| e.into_inner())",
                "m.lock_ignore_poison()",
            )
            .replace("m.lock().ok()", "m.lock_result().ok()");
        assert_eq!(out.text, wanted);
    }

    #[test]
    fn r19_writes_syntax_shiba_has() {
        for (rust, wanted) in [
            (
                "fn f(a: i32, (b, c): (i32, i32)) -> i32 { a + b + c }\n",
                "fn f(a: i32, arg: (i32, i32)) -> i32 {\n    let (b, c) = arg; a + b + c }\n",
            ),
            (
                "fn f(arg: i32, S { mut a }: S) { g(arg, a) }\n",
                "fn f(arg: i32, arg2: S) {\n    let S { a: mut a } = arg2; g(arg, a) }\n",
            ),
            (
                "fn f<T>(o: &mut (impl Write + ?Sized), t: T) {}\n",
                "fn f<T, Impl: Write + ?Sized>(o: &mut Impl, t: T) {}\n",
            ),
            (
                "fn f(a: impl IntoIterator<Item = impl AsRef<str>>, b: impl Read) {}\n",
                "fn f<Impl: AsRef<str>>(a: impl IntoIterator<Item = Impl>, b: impl Read) {}\n",
            ),
            (
                "struct S<T> { me: Weak<Self>, t: T }\n",
                "struct S<T> { me: Weak<S<T>>, t: T }\n",
            ),
            (
                "const A: &str = concat!(r\"\\d\", \"b\", 1);\n",
                "const A: &str = \"\\\\db1\";\n",
            ),
            (
                "fn f(p: &Path) { if let Ok(r) = p.strip_prefix(\"a\") { g(r) } }\n",
                "fn f(p: &Path) { if let Ok(r) = p.strip_prefix(\"a\").map(std::path::Path::new).ok_or(()) { g(r) } }\n",
            ),
            (
                "fn f(p: &PathBuf) { let r = p.strip_prefix(a).unwrap_or(p); println!(\"{}\", r.display()); }\n",
                "fn f(p: &PathBuf) { let r = p.strip_prefix(a).map(std::path::Path::new).unwrap_or(p); println!(\"{}\", r.display()); }\n",
            ),
            (
                "fn f(p: &Path) { let r = p.strip_prefix(a).unwrap_or(p); g(r) }\n",
                "fn f(p: &Path) { let r = p.strip_prefix(a).map(std::path::Path::new).unwrap_or(p); g(r) }\n",
            ),
            (
                "fn f() { g(h().strip_prefix(a).map(Path::to_path_buf)) }\n",
                "fn f() { g(h().strip_prefix(a).map(std::path::Path::new).map(Path::to_path_buf)) }\n",
            ),
            (
                "fn f() { match (p.strip_prefix(a), b) { (Ok(r), Some(b)) => g(r, b), _ => {} } }\n",
                "fn f() { match (p.strip_prefix(a).map(std::path::Path::new).ok_or(()), b) { (Ok(r), Some(b)) => g(r, b), _ => {} } }\n",
            ),
            (
                "fn f(p: &Path) -> bool { p.is_relative() && g() }\n",
                "fn f(p: &Path) -> bool { (!p.is_absolute()) && g() }\n",
            ),
            (
                "fn f(p: &Path) { g(p.strip_prefix(a).unwrap().display()) }\n",
                "fn f(p: &Path) { g(p.strip_prefix(a).map(std::path::Path::new).unwrap().display()) }\n",
            ),
        ] {
            assert_eq!(whole(rust), wanted, "from {rust}");
        }
        for same in [
            "fn f(a: i32, _: i32) {}\n",
            "fn f(o: &mut impl Write) {}\n",
            "impl S { fn f(self: &Arc<Self>) {} }\n",
            "const A: &str = concat!(\"a\", 1);\n",
            "fn f(p: &str) { if let Some(r) = p.strip_prefix(\"a\") { g(r) } }\n",
            "fn f() { let S { a: mut b, c } = s; }\n",
        ] {
            assert_eq!(whole(same), same);
        }
    }

    #[test]
    fn r18_names_what_std_has() {
        let new = |body: &str| {
            let text = format!("fn f(r: &RangeInclusive<i32>, m: Match) {{\n{body}\n}}\n");
            let file = tree::parse(&text, syn::parse_file).expect("Rust");
            let mut crates = crate::names::Crate::default();
            crates.add(&file, text.parse().expect("tokens"));
            let out = super::rewrite(&text, &crates)
                .expect("Rust")
                .expect("still Rust");
            let start = out.text.find("{\n").expect("f") + 2;
            out.text[start..].trim_end_matches("\n}\n").to_string()
        };
        for (rust, wanted) in [
            (
                "let c = Some(*b\"G'\\n\");",
                "let c = Some([b'G', b'\\'', 10u8]);",
            ),
            ("let c = b\"GB\";", "let c = b\"GB\";"),
            ("a.map(str::to_string);", "a.map(|s: &str| s.to_string());"),
            ("g(*r.start(), *r.end() + 1);", "g(r.start, r.end + 1);"),
            ("str::to_string(a);", "str::to_string(a);"),
            ("a.map(str::trim);", "a.map(str::trim);"),
            ("a.map(u16::to_string);", "a.map(|s: &u16| s.to_string());"),
            ("a.map(T::to_string);", "a.map(T::to_string);"),
            ("g(*m.start());", "g(*m.start());"),
        ] {
            assert_eq!(new(rust), wanted);
        }
    }

    #[test]
    fn r5_keeps_an_adjacent_tag() {
        let new = |options: &str| {
            let text = format!(
                "use serde::Serialize;\n#[derive(Serialize)]\n#[serde({options})]\nenum E {{ A }}\n"
            );
            let file = tree::parse(&text, syn::parse_file).expect("Rust");
            let mut crates = crate::names::Crate::default();
            crates.crates.insert("serde".into(), "serde".into());
            crates.add(&file, text.parse().expect("tokens"));
            let out = super::rewrite(&text, &crates)
                .expect("Rust")
                .expect("still Rust");
            (out.text, out.findings.len())
        };
        let (text, said) = new("tag = \"t\", content = \"c\"");
        assert!(
            text.contains("#[json(tag = \"t\", content = \"c\")]"),
            "{text}"
        );
        assert_eq!(said, 0);
        let (text, said) = new("tag = \"t\", bound = \"\"");
        assert!(text.contains("#[serde(bound = \"\")]"), "{text}");
        assert_eq!(said, 1);
    }

    #[test]
    fn r19_makes_an_io_error_from_text() {
        let new = |body: &str| {
            let text = format!("use std::io;\nfn f() {{\n{body}\n}}\n");
            let out = super::rewrite(&text, &crate::names::Crate::default())
                .expect("Rust")
                .expect("still Rust");
            let start = out.text.find("{\n").expect("f") + 2;
            let body = out.text[start..].trim_end_matches("\n}\n").to_string();
            (body, out.findings.len())
        };
        for (rust, wanted, said) in [
            (
                "io::Error::other(e);",
                "io::Error::other(&e.to_string());",
                1,
            ),
            (
                "std::io::Error::new(k, *e);",
                "std::io::Error::new(k, &(*e).to_string());",
                1,
            ),
            (
                "io::Error::other(e.to_string());",
                "io::Error::other(&e.to_string());",
                0,
            ),
            (
                "a.map_err(io::Error::other);",
                "a.map_err(|e| io::Error::other(&e.to_string()));",
                1,
            ),
            ("io::Error::other(\"a\");", "io::Error::other(\"a\");", 0),
            ("own::Error::other(e);", "own::Error::other(e);", 0),
            ("a.map_err(own::other);", "a.map_err(own::other);", 0),
        ] {
            assert_eq!(new(rust), (wanted.to_string(), said));
        }
    }

    #[test]
    fn r17_gives_back_what_serde_json_would() {
        let uses = "use serde_json::{json, Map, Value};\nuse serde_json as sj;\n";
        let new = |body: &str| {
            let text = format!("{uses}fn f() {{\n{body}\n}}\n");
            let file = tree::parse(&text, syn::parse_file).expect("Rust");
            let mut crates = crate::names::Crate::default();
            let json = "serde_json".to_string();
            crates.crates.insert(json.clone(), json);
            crates.add(&file, text.parse().expect("tokens"));
            let out = super::rewrite(&text, &crates)
                .expect("Rust")
                .expect("still Rust");
            let start = out.text.find("fn f() {\n").expect("f") + 9;
            out.text[start..].trim_end_matches("\n}\n").to_string()
        };
        let ok = "Ok::<_, std::json::JsonError>";
        for (rust, wanted) in [
            ("let s = serde_json::to_string(&v).unwrap();", "let s = std::json::to_string(&v);".to_string()),
            ("let s = sj::to_string(&v)\n    .unwrap_or_default();", "let s = std::json::to_string(&v);".to_string()),
            ("let s = serde_json::to_string_pretty(&v)?;", format!("let s = {ok}(std::json::to_string_pretty(&v))?;")),
            ("let s = serde_json::to_vec(&v).map_err(g)?;", format!("let s = {ok}(std::json::to_string(&v).into_bytes()).map_err(g)?;")),
            ("let s = serde_json::to_value(a.b()).ok();", format!("let s = {ok}(std::json::to_value(&a.b())).ok();")),
            ("let s = serde_json::to_value(&a).unwrap();", "let s = std::json::to_value(&a);".to_string()),
            ("let s = serde_json::to_value(a + 1).unwrap();", "let s = std::json::to_value(&(a + 1));".to_string()),
            ("let s: T = serde_json::from_value(v).unwrap();", "let s: T = std::json::from_value(&v).unwrap();".to_string()),
            ("let s = match v { Value::Number(n) => n.as_f64(), _ => None };", "let s = match v { Value::Number(n) => Some(n.as_f64()), _ => None };".to_string()),
            ("let s = if let Some(Value::Number(n)) = v { n.as_f64() } else { n.as_f64() };", "let s = if let Some(Value::Number(n)) = v { Some(n.as_f64()) } else { n.as_f64() };".to_string()),
            ("let s = a.map(Value::to_string);", "let s = a.map(|value: &Value| value.to_string());".to_string()),
            ("let s = a.map(sj::Value::to_string);", "let s = a.map(|value: &std::json::Value| value.to_string());".to_string()),
            ("let s = json!({\"a\": {k: [1, 2], \"b\": T::c}});", "let s = json!({\"a\": ({ let mut json_object = std::json::Object::new(); json_object.insert((k).into(), json!([1, 2])); json_object.insert((\"b\").into(), json!(T::c)); std::json::Value::Object(json_object) })});".to_string()),
        ] {
            assert_eq!(new(rust), wanted, "from {rust}");
        }
        for same in [
            "let s = v.as_f64();",
            "let s = Value::to_string(&v);",
            "let s = other::to_string(&v).unwrap();",
            "let s = match v { Value::Number(n) => { let n = h(n); n.as_f64() } _ => None };",
            "let s = match v { Value::String(n) => n.as_f64(), _ => None };",
            "let s = json!({\"a\": {\"b\": f(T { c: 1 })}});",
        ] {
            assert_eq!(new(same), same);
        }
    }

    #[test]
    fn r12_ends_a_used_block_in_a_unit() {
        check(&[
            ("v.map(|x| { g(x); });", "v.map(|x| { g(x); () });"),
            ("let r = { g(1); };", "let r = { g(1); () };"),
            // A `()` after what never ends takes any type.
            ("v.map(|x| { exit(1); });", "v.map(|x| { exit(1); () });"),
            (
                "h(if a { g(1); } else { g(2); });",
                "h(if a { g(1); () } else { g(2); () });",
            ),
            (
                "let r = match a { 1 => { g(1); } _ => { n += 1; } };",
                "let r = match a { 1 => { g(1); () } _ => { n += 1; } };",
            ),
            ("p!(\"{:?}\", { g(1); });", "p!(\"{:?}\", { g(1); () });"),
            (
                "v.map(|x| unsafe { g(x); });",
                "v.map(|x| unsafe { g(x); () });",
            ),
        ]);
        for same in [
            "v.map(|x| { println!(\"{x}\"); });",
            "v.map(|x| { n = x; });",
            "v.map(|x| { return x; });",
            "v.map(|x| { panic!(\"no\"); });",
            "v.map(|x| { g(x) });",
            "v.map(|x| { let y = g(x); });",
            "if a { g(1); } else { g(2); }",
            "match a { _ => { g(1); } }",
        ] {
            assert_eq!(body(same), same);
        }
    }

    /// Only `impl Trait` takes a function's last value for its own.
    #[test]
    fn r12_ends_a_function_that_returns_an_impl() {
        assert_eq!(
            whole("fn f() -> impl Debug { g(); }\nfn h() -> () { g(); }\nfn i() -> impl A { x }\nfn j() -> impl A { let _ = g(); }\n"),
            "fn f() -> impl Debug { g(); () }\nfn h() -> () { g(); }\nfn i() -> impl A { x }\nfn j() -> impl A { let _ = g(); () }\n"
        );
    }

    #[test]
    fn r13_takes_async_out() {
        assert_eq!(
            whole(
                "#[tokio::main]\nasync fn main() {\n    let a = f()\n        .await?;\n    g().await;\n}\n\
                 #[tokio::test(flavor = \"x\")]\npub async fn t() {}\n"
            ),
            "fn main() {\n    let a = f()?;\n    g();\n}\n#[test]\npub fn t() {}\n"
        );
        assert_eq!(
            whole("async fn f() {\n    let a = g()\n        // why\n        .await;\n    let s = r\"a.await\"; // .await\n}\n"),
            "fn f() {\n    // why\n    let a = g();\n    let s = r\"a.await\"; // .await\n}\n"
        );
    }

    #[test]
    fn r15_writes_out_the_grouping() {
        check(&[
            ("let r = a & 1 != 0;", "let r = (a & 1) != 0;"),
            ("let r = a && b || c && d;", "let r = (a && b) || (c && d);"),
            ("let r = a >> 1 << b;", "let r = (a >> 1) << b;"),
            ("let r = a | b & c;", "let r = a | (b & c);"),
            ("let r = a << 2 | a >> 1;", "let r = (a << 2) | (a >> 1);"),
            ("let r = a & 1\n    != 0;", "let r = (a & 1) !=\n    0;"),
            (
                "let r = a\n    & 1\n    != 0;",
                "let r = (a &\n    1) !=\n    0;",
            ),
        ]);
        for same in [
            "let r = a + b << 1;",
            "let r = a << 1 << 2;",
            "let r = a | b | c;",
            "let r = a == 1 && b < 2;",
            "let r = a - b * c;",
        ] {
            assert_eq!(body(same), same);
        }
    }

    #[test]
    fn a_text_that_is_not_rust_is_left_alone() {
        assert!(rewrite("fn f( {").is_none());
    }

    /// The oracle must see what R1 is for: without it these read differently.
    #[test]
    fn the_oracle_catches_a_split_statement() {
        // The last is E0313, and a function with an error is skipped.
        for (text, differ, skipped) in [
            ("fn f() -> i32 {\n    a\n        - b\n}\n", 1, 0),
            (
                "fn f() -> i32 {\n    v.map(|x| {\n        x\n            - 3\n    });\n    1\n}\n",
                1,
                0,
            ),
            ("fn f() {\n    let r = v\n        [1];\n}\n", 0, 1),
        ] {
            let file = tree::parse(text, syn::parse_file).expect("Rust");
            let found = compare(&file, &parse(text));
            assert_eq!(
                (found.differ.len(), found.skipped),
                (differ, skipped),
                "{text}"
            );
            let mut edits = Edits::default();
            breaks(text, &file, &mut edits, &mut super::Rewritten::default());
            let new = edits.apply(text).expect("edits");
            let file = tree::parse(&new, syn::parse_file).expect("Rust");
            let found = compare(&file, &parse(&new));
            assert_eq!((found.differ.len(), found.skipped), (0, 0), "{new}");
        }
    }
}
