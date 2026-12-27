//! R44: what `std` spells its own way, and what a derive or a `main` needs
//! written out. This runs after the rules that know a crate.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, GenericArgument, PathArguments, Token, Type, UseTree};

use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{arguments, count, range, Rewritten, PLAIN};

const RULE: &str = "R44 `std` spellings";

/// Rust's functions that take a `Layout`, and shiba's.
const LAYOUTS: [(&str, &str); 4] = [
    ("alloc", "alloc_layout"),
    ("alloc_zeroed", "alloc_zeroed_layout"),
    ("realloc", "realloc_layout"),
    ("dealloc", "dealloc_layout"),
];

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let uses = names::uses(file);
    let mut stds = Stds {
        text,
        crates,
        panics: false,
        layouts: BTreeMap::new(),
        allocs: BTreeSet::from(["std::alloc".to_string()]),
        result: None,
        edits,
        out,
        done: 0,
        called: false,
        shown: BTreeSet::new(),
    };
    let mut results = 0;
    for leaf in uses.iter().flat_map(|item| &item.leaves) {
        let path = leaf.path.join("::");
        let local = leaf.local();
        match path.as_str() {
            "std::panic" => stds.panics |= local == "panic",
            "std::alloc" => {
                stds.allocs.insert(local.to_string());
            }
            "std::io::Result" => stds.result = Some(local.to_string()),
            _ => {}
        }
        // An alias keeps its name.
        let named = path.strip_prefix("std::alloc::");
        if let Some(name) = named.filter(|_| leaf.alias.is_none()) {
            if let Some((_, new)) = LAYOUTS.iter().find(|(old, _)| *old == name) {
                stds.layouts.insert(local.to_string(), new);
            }
        }
    }
    for leaf in uses.iter().flat_map(|item| &item.leaves) {
        results += usize::from(stds.result.as_deref() == Some(leaf.local()));
    }
    // Which one a name means is not looked up.
    let first = stds.result.clone();
    if results > uses_of(&uses, "std::io::Result")
        || first.is_some_and(|name| crates.defined.contains(&name))
    {
        stds.result = None;
    }
    stds.tokens(file.to_token_stream());
    stds.visit_file(file);
    stds.main(file);
    let done = stds.done;
    count(&mut out.counts, RULE, done);
}

fn uses_of(uses: &[names::Use], path: &str) -> usize {
    (uses.iter().flat_map(|item| &item.leaves))
        .filter(|leaf| leaf.path.join("::") == path)
        .count()
}

struct Stds<'a> {
    text: &'a str,
    crates: &'a Crate,
    /// Whether `panic` names the module.
    panics: bool,
    /// What the file imports from `std::alloc`, and its new name.
    layouts: BTreeMap<String, &'static str>,
    /// What it calls `std::alloc`.
    allocs: BTreeSet<String>,
    /// What it calls an imported `std::io::Result`.
    result: Option<String>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
    done: usize,
    /// Whether the path at hand is what a call calls.
    called: bool,
    /// Where a `format_args!` starts that `{:?}` may print.
    shown: BTreeSet<usize>,
}

fn cfgs(tokens: &[TokenTree], at: usize) -> Option<(Range<usize>, &'static str)> {
    let TokenTree::Ident(name) = tokens.get(at)? else {
        return None;
    };
    let value = match (tokens.get(at + 1), tokens.get(at + 2)) {
        (Some(TokenTree::Punct(mark)), Some(TokenTree::Literal(value)))
            if mark.as_char() == '=' =>
        {
            Some(value)
        }
        _ => None,
    };
    let is = |wanted: &str| {
        value.is_some_and(|value| {
            let text = value.to_string();
            text.trim_start_matches('r').trim_matches(['#', '"']) == wanted
        })
    };
    let on = match name.to_string().as_str() {
        // Every target of shiba is little-endian and has 64-bit atomics.
        "target_endian" => is("little"),
        "target_has_atomic" => !is("128"),
        "target_vendor" if is("apple") => {
            let place = range(name).start..range(value?).end;
            return Some((place, "target_os = \"macos\""));
        }
        // No other Windows target.
        "target_env" if is("msvc") => {
            let place = range(name).start..range(value?).end;
            return Some((place, "target_os = \"windows\""));
        }
        "target_env" if is("p1") => {
            let place = range(name).start..range(value?).end;
            return Some((place, "target_os = \"wasi\""));
        }
        // None of shiba's; which Linux it is stays open.
        "target_env" if !is("") && !is("gnu") && !is("musl") => false,
        "target_vendor" | "target_feature" | "miri" | "doc" | "docsrs" | "doctest" => false,
        _ => return None,
    };
    let end = value.map_or(range(name).end, |value| range(value).end);
    Some((range(name).start..end, if on { "all()" } else { "any()" }))
}

/// Whether a macro prints values.
fn is_print(path: &syn::Path) -> bool {
    let names = [
        "eprint", "eprintln", "format", "print", "println", "write", "writeln",
    ];
    names.iter().any(|name| path.is_ident(name))
}

impl Stds<'_> {
    /// `format_args!(..)` where `{:?}` may print it: a `String` would get quotes.
    fn show(&mut self, mut value: &Expr) {
        while let Expr::Reference(of) = value {
            value = &of.expr;
        }
        if let Expr::Macro(call) = value {
            if call.mac.path.is_ident("format_args") {
                self.shown.insert(range(&call.mac).start);
            }
        }
    }

    fn replace(&mut self, place: Range<usize>, new: impl Into<String>) {
        self.edits.replace(place, new);
        self.done += 1;
    }

    fn cfg(&mut self, tokens: TokenStream) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        for at in 0..tokens.len() {
            if let Some((place, new)) = cfgs(&tokens, at) {
                self.replace(place, new);
            }
            if let TokenTree::Group(group) = &tokens[at] {
                self.cfg(group.stream());
            }
        }
    }

    /// `1.` is `1.0`, in macros too.
    fn tokens(&mut self, tokens: TokenStream) {
        for token in tokens {
            match token {
                TokenTree::Group(group) => self.tokens(group.stream()),
                TokenTree::Literal(value) => {
                    let text = value.to_string();
                    if text.ends_with('.') && text.starts_with(|ch: char| ch.is_ascii_digit()) {
                        self.edits.after(range(&value).end, "0");
                        self.done += 1;
                    }
                }
                _ => {}
            }
        }
    }

    /// Whether `name` is the one of `std`, whatever imports it.
    fn is_std(&self, name: &str) -> bool {
        !self.crates.defined.contains(name)
            && (self.crates.imported.get(name)).is_none_or(|all| {
                all.iter()
                    .all(|path| path.first().is_some_and(|x| x == "std"))
            })
    }

    /// `HashMap<K, V, S>`: here a map hashes in one way.
    fn hashers(&mut self, path: &syn::Path) {
        for part in &path.segments {
            let most = match part.ident.to_string().as_str() {
                "HashMap" => 2,
                "HashSet" => 1,
                _ => continue,
            };
            let PathArguments::AngleBracketed(given) = &part.arguments else {
                continue;
            };
            if given.args.len() != most + 1 || !self.is_std(&part.ident.to_string()) {
                continue;
            }
            let (kept, hasher) = (&given.args[most - 1], &given.args[most]);
            self.replace(range(kept).end..range(hasher).end, "");
            let is_random = matches!(hasher, GenericArgument::Type(Type::Path(path))
                if path.path.segments.last().is_some_and(|last| last.ident == "RandomState"));
            if !is_random {
                self.out.findings.push((
                    part.span().start().line,
                    "a map or set here has a hasher of its own, which `HashMap` does not use in \
                     shiba: the order it is walked in is another"
                        .to_string(),
                ));
            }
        }
    }

    /// Paths of values: `NonZero::<u32>::new`, `size_of_val`, `std::alloc::alloc`.
    fn value(&mut self, path: &syn::Path) {
        let parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        let start = range(path).start;
        if let [head @ .., kind, _] = parts.as_slice() {
            let is = kind == "NonZero" && (head.is_empty() || head == ["std", "num"]);
            if is && self.is_std("NonZero") {
                let part = &path.segments[parts.len() - 2];
                match &part.arguments {
                    PathArguments::None if parts.last().is_some_and(|name| name == "new") => {
                        self.replace(range(path), "std::num::nonzero");
                    }
                    PathArguments::None
                        if !self.called && parts.last().is_some_and(|name| name == "get") =>
                    {
                        self.replace(range(path), "|n| n.get()");
                    }
                    PathArguments::AngleBracketed(given) => {
                        let of = given.args.to_token_stream().to_string();
                        if PLAIN.contains(&of.as_str()) {
                            let (first, rest) = of.split_at(1);
                            let new = format!("std::num::NonZero{}{rest}", first.to_uppercase());
                            self.replace(start..range(part).end, new);
                        }
                    }
                    _ => {}
                }
            }
        }
        // Here a `SocketAddr` is no enum.
        if let [.., ty, kind @ ("V4" | "V6")] =
            (parts.iter().map(String::as_str).collect::<Vec<_>>()).as_slice()
        {
            if *ty == "SocketAddr" && self.is_std("SocketAddr") {
                let new = if *kind == "V4" { "from_v4" } else { "from_v6" };
                self.replace(range(&path.segments[parts.len() - 1].ident), new);
            }
        }
        // `OsStr::to_str` as a value: what gives an `OsStr` in Rust may give text here.
        if let [.., ty, method @ ("to_str" | "to_string_lossy" | "to_os_string")] =
            (parts.iter().map(String::as_str).collect::<Vec<_>>()).as_slice()
        {
            if *ty == "OsStr" && !self.called && self.is_std("OsStr") {
                self.replace(range(path), format!("|s| s.{method}()"));
            }
        }
        if let [name] = parts.as_slice() {
            let bare = matches!(
                name.as_str(),
                "size_of_val" | "align_of_val" | "size_of" | "align_of"
            );
            if bare
                && !self.crates.functions.contains(name)
                && !self.crates.imported.contains_key(name)
            {
                self.edits.before(start, "std::mem::");
                self.done += 1;
            }
            if let Some(new) = self.layouts.get(name).copied() {
                self.replace(range(&path.segments[0].ident), new);
            }
        } else if let Some((name, head)) = parts.split_last() {
            let new = LAYOUTS.iter().find(|(old, _)| old == name);
            if let Some((_, new)) = new.filter(|_| self.allocs.contains(&head.join("::"))) {
                self.replace(range(&path.segments[parts.len() - 1].ident), *new);
            }
        }
    }

    /// `#[derive(Eq)]` with a hand-written `PartialEq`, and `Copy` with such a `Clone`:
    /// the derive of the one needs that of the other here.
    fn derives(&mut self, item: &syn::DeriveInput, end: usize) {
        for attribute in item
            .attrs
            .iter()
            .filter(|one| one.path().is_ident("derive"))
        {
            let Ok(list) =
                attribute.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated)
            else {
                continue;
            };
            let has = |name: &str| {
                (item
                    .attrs
                    .iter()
                    .filter(|one| one.path().is_ident("derive")))
                .any(|one| {
                    let list =
                        one.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated);
                    list.is_ok_and(|list| {
                        (list.iter())
                            .any(|path| path.segments.last().is_some_and(|last| last.ident == name))
                    })
                })
            };
            let mut kept = Vec::new();
            let mut gone = Vec::new();
            for path in &list {
                match path.get_ident().map(ToString::to_string).as_deref() {
                    Some("Eq") if !has("PartialEq") => gone.push("Eq"),
                    Some("Copy") if !has("Clone") => gone.push("Copy"),
                    _ => kept.push(self.text[range(path)].to_string()),
                }
            }
            if gone.is_empty() {
                continue;
            }
            let new = if kept.is_empty() {
                String::new()
            } else {
                format!("#[derive({})]", kept.join(", "))
            };
            self.replace(range(attribute), new);
            for name in gone {
                let Ok(bound) = syn::parse_str::<syn::TypeParamBound>(name) else {
                    continue;
                };
                let mut generics = item.generics.clone();
                for parameter in generics.type_params_mut() {
                    parameter.bounds.push(bound.clone());
                }
                let (whole, given, wheres) = generics.split_for_impl();
                let made = format!(
                    "\n\nimpl{} {name} for {}{} {} {{}}",
                    whole.to_token_stream(),
                    item.ident,
                    given.to_token_stream(),
                    wheres.to_token_stream(),
                );
                self.edits.after(end, made);
            }
        }
    }

    /// `fn main() -> ExitCode`: here `main` gives nothing or a `Result`.
    fn main(&mut self, file: &syn::File) {
        let found = file.items.iter().find_map(|item| match item {
            syn::Item::Fn(item) if item.sig.ident == "main" => Some(item),
            _ => None,
        });
        let Some(main) = found.filter(|main| main.sig.asyncness.is_none()) else {
            return;
        };
        let syn::ReturnType::Type(_, ty) = &main.sig.output else {
            return;
        };
        let Type::Path(ty) = &**ty else { return };
        if (ty.path.segments.last()).is_none_or(|last| last.ident != "ExitCode")
            || !self.is_std("ExitCode")
        {
            return;
        }
        let mut words = BTreeSet::new();
        names::words(file.to_token_stream(), &mut words);
        let mut name = String::from("main_code");
        while words.contains(&name) {
            name.push('_');
        }
        self.replace(range(&main.sig.ident), name.clone());
        let end = range(main).end;
        self.edits.after(
            end,
            format!("\n\nfn main() {{\n    {name}().exit_process();\n}}"),
        );
    }

    /// Take `std::io::Result` out of a `use`.
    fn unuse(&mut self, tree: &UseTree, path: &mut Vec<String>) {
        match tree {
            UseTree::Path(step) => {
                path.push(step.ident.to_string());
                self.unuse(&step.tree, path);
                path.pop();
            }
            UseTree::Group(group) => {
                let here = path.join("::") == "std::io";
                let mut last: Option<usize> = None;
                for pair in group.items.pairs() {
                    let item = *pair.value();
                    let is = match item {
                        UseTree::Name(name) => name.ident == "Result",
                        UseTree::Rename(name) => name.ident == "Result",
                        _ => false,
                    };
                    let place = range(item);
                    let end = pair.punct().map_or(place.end, |comma| range(*comma).end);
                    if here && is {
                        // The comma before the last one goes with it.
                        let start = match (pair.punct(), last) {
                            (None, Some(end)) => end,
                            _ => place.start,
                        };
                        self.replace(start..end, "");
                    } else {
                        self.unuse(item, path);
                    }
                    last = Some(place.end);
                }
            }
            _ => {}
        }
    }
}

impl<'ast> Visit<'ast> for Stds<'_> {
    fn visit_attribute(&mut self, attribute: &'ast syn::Attribute) {
        if let syn::Meta::List(list) = &attribute.meta {
            if list.path.is_ident("cfg") || list.path.is_ident("cfg_attr") {
                self.cfg(list.tokens.clone());
            }
        }
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.derives(&item.clone().into(), range(item).end);
        visit::visit_item_struct(self, item);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        self.derives(&item.clone().into(), range(item).end);
        visit::visit_item_enum(self, item);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if self.result.is_some() {
            let mut leaves = Vec::new();
            names::flatten(&item.tree, &mut Vec::new(), &mut leaves);
            if let [only] = leaves.as_slice() {
                if only.path == ["std", "io", "Result"] {
                    return self.replace(range(item), "");
                }
            }
            self.unuse(&item.tree, &mut Vec::new());
        }
        for attribute in &item.attrs {
            self.visit_attribute(attribute);
        }
        for (old, new) in LAYOUTS {
            Renamed {
                old,
                new,
                stds: self,
            }
            .tree(&item.tree, &mut Vec::new());
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        self.hashers(path);
        visit::visit_path(self, path);
    }

    fn visit_type_path(&mut self, ty: &'ast syn::TypePath) {
        if let (None, Some(only), 1) = (&ty.qself, ty.path.segments.first(), ty.path.segments.len())
        {
            let one = matches!(&only.arguments, PathArguments::AngleBracketed(given) if given.args.len() == 1);
            if only.ident == "Arguments"
                && self.is_std("Arguments")
                && self.crates.imported.contains_key("Arguments")
            {
                self.replace(range(only), "String");
            }
            if one && self.result.as_deref() == Some(only.ident.to_string().as_str()) {
                self.replace(range(&only.ident), "std::io::Result");
            }
        }
        let parts: Vec<_> = ty
            .path
            .segments
            .iter()
            .map(|part| part.ident.to_string())
            .collect();
        if let (None, [.., "fmt", "Arguments"]) = (
            &ty.qself,
            parts
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
        ) {
            return self.replace(range(&ty.path), "String");
        }
        visit::visit_type_path(self, ty);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        match &path.qself {
            None => {
                self.value(&path.path);
                self.called = false;
            }
            // `<[u8; 4]>::try_from(x)`: shiba wants the trait.
            Some(of) if of.position == 0 && !matches!(&*of.ty, Type::Path(_)) => {
                let name = path.path.segments.last().map(|last| last.ident.to_string());
                let of_trait = match name.as_deref() {
                    Some("try_from") => Some("TryFrom<_>"),
                    Some("from") => Some("From<_>"),
                    Some("default") => Some("Default"),
                    _ => None,
                };
                if let Some(of_trait) = of_trait.filter(|_| path.path.segments.len() == 1) {
                    self.edits
                        .before(range(&of.gt_token).start, format!(" as {of_trait}"));
                    self.done += 1;
                }
                // `<[T]>::len` as a value, also in a macro.
                let of_self = [
                    "concat", "first", "is_empty", "iter", "last", "len", "to_vec",
                ];
                let of_self = name.filter(|name| of_self.contains(&name.as_str()));
                if let Some(name) = of_self.filter(|_| !self.called) {
                    self.replace(range(path), format!("|it| it.{name}()"));
                }
            }
            Some(_) => {}
        }
        visit::visit_expr_path(self, path);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        // Its eight numbers are one array here.
        if let (Expr::Path(path), Some(first), Some(last), 8) = (
            &*call.func,
            call.args.first(),
            call.args.last(),
            call.args.len(),
        ) {
            let parts: Vec<_> = path.path.segments.iter().map(|part| &part.ident).collect();
            if matches!(parts.as_slice(), [.., ty, new] if *ty == "Ipv6Addr" && *new == "new") {
                self.edits.before(range(first).start, "[");
                self.edits.after(range(last).end, "]");
                self.done += 1;
            }
        }
        self.called = matches!(&*call.func, Expr::Path(_));
        self.visit_expr(&call.func);
        self.called = false;
        for argument in &call.args {
            self.visit_expr(argument);
        }
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        match call.method.to_string().as_str() {
            "field" | "entry" | "key" | "value" => {
                for argument in &call.args {
                    self.show(argument);
                }
            }
            "write_fmt" if call.args.len() == 1 && !self.crates.functions.contains("write_fmt") => {
                let text = &call.args[0];
                if !matches!(text, Expr::Reference(_)) {
                    self.edits.before(range(text).start, "&");
                    self.done += 1;
                }
            }
            _ => {}
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let given = arguments(call);
        let name = range(&call.path).start..range(&call.bang_token).end;
        if call.path.is_ident("cfg") {
            self.cfg(call.tokens.clone());
        }
        if call.path.is_ident("format_args") {
            let place = range(call);
            if self.shown.contains(&place.start) {
                self.replace(range(&call.path), "{ let text = format");
                let print = "; std::fmt::from_fn(move |f| f.write_str(&text)) }";
                self.edits.after(place.end, print);
            } else {
                self.replace(range(&call.path), "format");
            }
        }
        for argument in given.iter().filter(|_| is_print(&call.path)) {
            self.show(argument);
        }
        let parens = matches!(call.delimiter, syn::MacroDelimiter::Paren(_));
        if call.path.is_ident("panic") && self.panics && parens {
            self.replace(name.clone(), "std::panic::panic");
            if call.tokens.is_empty() {
                self.edits.after(name.end + 1, "\"explicit panic\"");
            }
        }
        for argument in &given {
            self.visit_expr(argument);
        }
    }
}

/// A name of `std::alloc` in a `use`, renamed.
struct Renamed<'a, 'b> {
    old: &'static str,
    new: &'static str,
    stds: &'a mut Stds<'b>,
}

impl Renamed<'_, '_> {
    fn tree(&mut self, tree: &UseTree, path: &mut Vec<String>) {
        let here = path.join("::") == "std::alloc";
        match tree {
            UseTree::Path(step) => {
                path.push(step.ident.to_string());
                self.tree(&step.tree, path);
                path.pop();
            }
            UseTree::Group(group) => {
                for item in &group.items {
                    self.tree(item, path);
                }
            }
            UseTree::Name(name) if here && name.ident == self.old => {
                self.stds.replace(range(&name.ident), self.new);
            }
            UseTree::Rename(name) if here && name.ident == self.old => {
                self.stds.replace(range(&name.ident), self.new);
            }
            _ => {}
        }
    }
}
