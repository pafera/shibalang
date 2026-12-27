//! R49: a list with a `#[cfg]` before an element, an `if let` as the guard of a match arm,
//! `file!()`, `line!()` and `column!()`, a variable called `r#async`, the length of an array
//! that is another's, and what inference here needs told.

use std::collections::BTreeSet;

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, Item, Stmt, Type};

use crate::edits::Edits;
use crate::names::Crate;
use crate::rules::{arguments, count, range, Rewritten};
use crate::scopes::Here;

const RULE: &str = "R49 spellings";

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    here: &Here<'_>,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let mut raw = Vec::new();
    if raws(file.to_token_stream(), &mut raw) {
        let mut taken = BTreeSet::new();
        words(file.to_token_stream(), &mut taken);
        let name = (1..=u16::MAX)
            .map(|n| match n {
                1 => "async_".to_string(),
                n => format!("async_{n}"),
            })
            .find(|name| !taken.contains(name));
        texts(file.to_token_stream(), &mut raw);
        for place in raw {
            edits.replace(place, name.clone().unwrap_or_default());
            count(&mut out.counts, RULE, 1);
        }
    }
    Spells {
        text,
        file,
        crates,
        here,
        whole: Vec::new(),
        closures: BTreeSet::new(),
        readers: BTreeSet::new(),
        edits,
        out,
    }
    .visit_file(file);
}

/// Every name in `tokens`, and those a format string may take.
fn words(tokens: TokenStream, found: &mut BTreeSet<String>) {
    for token in tokens {
        match token {
            TokenTree::Ident(word) => {
                found.insert(word.to_string());
            }
            TokenTree::Group(group) => words(group.stream(), found),
            TokenTree::Literal(text) => {
                let text = text.to_string();
                let parts = text.split(|c: char| !c.is_alphanumeric() && c != '_');
                found.extend(
                    parts
                        .filter(|part| part.starts_with("async"))
                        .map(str::to_string),
                );
            }
            TokenTree::Punct(_) => {}
        }
    }
}

/// The places of `r#async`, if all may be those of variables.
fn raws(tokens: TokenStream, found: &mut Vec<std::ops::Range<usize>>) -> bool {
    let (mut dot, mut tokens) = (false, tokens.into_iter().peekable());
    while let Some(token) = tokens.next() {
        let ok = match &token {
            TokenTree::Ident(word) if word == "r#async" => {
                found.push(word.span().byte_range());
                let next = tokens.peek().map(ToString::to_string);
                !dot && !matches!(next.as_deref(), Some(":" | "(" | "!"))
            }
            TokenTree::Group(group) => raws(group.stream(), found),
            _ => true,
        };
        if !ok {
            return false;
        }
        dot = matches!(&token, TokenTree::Punct(mark) if mark.as_char() == '.')
            || matches!(&token, TokenTree::Ident(word) if word == "fn" || word == "mod");
    }
    true
}

/// The places of `async` in the `{async}` of format strings.
fn texts(tokens: TokenStream, found: &mut Vec<std::ops::Range<usize>>) {
    const AT: [(&str, usize); 14] = [
        ("assert", 1),
        ("assert_eq", 2),
        ("assert_ne", 2),
        ("debug_assert", 1),
        ("debug_assert_eq", 2),
        ("debug_assert_ne", 2),
        ("format", 0),
        ("print", 0),
        ("println", 0),
        ("eprint", 0),
        ("eprintln", 0),
        ("panic", 0),
        ("write", 1),
        ("writeln", 1),
    ];
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    for (at, token) in tokens.iter().enumerate() {
        let TokenTree::Group(group) = token else {
            continue;
        };
        texts(group.stream(), found);
        let [.., TokenTree::Ident(name), TokenTree::Punct(mark)] = &tokens[..at] else {
            continue;
        };
        let Some((_, comma)) = AT.iter().find(|(known, _)| name == known) else {
            continue;
        };
        let given: Vec<TokenTree> = group.stream().into_iter().collect();
        // `{async}` is this argument then.
        let named = given.windows(3).any(|three| {
            matches!(three, [TokenTree::Punct(comma), TokenTree::Ident(name), TokenTree::Punct(is)]
                if comma.as_char() == ',' && name == "async" && is.as_char() == '=')
        });
        if named {
            continue;
        }
        let mut parts =
            given.split(|token| matches!(token, TokenTree::Punct(mark) if mark.as_char() == ','));
        if let (true, Some([TokenTree::Literal(text), ..])) =
            (mark.as_char() == '!', parts.nth(*comma))
        {
            let start = text.span().byte_range().start;
            let text = text.to_string();
            for (at, _) in text.match_indices("{async") {
                let braces = text[..at].chars().rev().take_while(|c| *c == '{').count();
                if braces % 2 == 0 && text[at + 6..].starts_with(['}', ':']) {
                    found.push(start + at + 1..start + at + 6);
                }
            }
        }
    }
}

struct Spells<'a> {
    text: &'a str,
    file: &'a syn::File,
    crates: &'a Crate,
    here: &'a Here<'a>,
    /// The variables that are closures of one argument.
    closures: BTreeSet<String>,
    /// The variables that are a `serde_json::Deserializer`.
    readers: BTreeSet<String>,
    /// The `const`s and `static`s around, which are written twice as a whole.
    whole: Vec<std::ops::Range<usize>>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

fn attributes(expr: &Expr) -> &[syn::Attribute] {
    match expr {
        Expr::Array(it) => &it.attrs,
        Expr::Call(it) => &it.attrs,
        Expr::Lit(it) => &it.attrs,
        Expr::Macro(it) => &it.attrs,
        Expr::MethodCall(it) => &it.attrs,
        Expr::Path(it) => &it.attrs,
        Expr::Reference(it) => &it.attrs,
        Expr::Struct(it) => &it.attrs,
        Expr::Tuple(it) => &it.attrs,
        _ => &[],
    }
}

impl Spells<'_> {
    /// `[a, #[cfg(p)] b]`: once with `b`, once without.
    fn list<'e>(
        &mut self,
        elements: impl Iterator<Item = &'e Expr>,
        whole: std::ops::Range<usize>,
    ) {
        let mut asked: Option<String> = None;
        let mut with = Edits::default();
        let mut without = Edits::default();
        for element in elements {
            for attribute in attributes(element) {
                if !attribute.path().is_ident("cfg") {
                    continue;
                }
                let syn::Meta::List(list) = &attribute.meta else {
                    return;
                };
                let predicate = list.tokens.to_string();
                if asked.get_or_insert_with(|| predicate.clone()) != &predicate {
                    let line = attribute.span().start().line;
                    let why = "elements of one list have different `#[cfg]`s: write the list once \
                               for each case";
                    self.out.findings.push((line, why.to_string()));
                    return;
                }
                let place = range(attribute);
                let rest = &self.text[place.end..];
                let blank = rest.len() - rest.trim_start().len();
                with.replace(place.start..place.end + blank, "");
                let mut end = range(element).end;
                let rest = &self.text[end..];
                if rest.trim_start().starts_with(',') {
                    end += rest.len() - rest.trim_start().len() + 1;
                    let rest = &self.text[end..];
                    let blank = rest.len() - rest.trim_start_matches([' ', '\t']).len();
                    end += blank + usize::from(rest[blank..].starts_with('\n'));
                }
                let start = place.start;
                let before = self.text[..start].trim_end_matches([' ', '\t']).len();
                let start = if self.text[..end].ends_with('\n') {
                    before
                } else {
                    start
                };
                without.replace(start..end, "");
            }
        }
        let Some(asked) = asked else {
            return;
        };
        let place = self.whole.last().cloned().unwrap_or(whole);
        // Two lists of one item, or one in another.
        if self.edits.replaces(place.start) {
            return;
        }
        let made = (with.apply_in(self.text, &place)).zip(without.apply_in(self.text, &place));
        let Some((with, without)) = made else {
            return;
        };
        let text = if self.whole.is_empty() {
            format!("{{ #[cfg({asked})] {{ {with} }} #[cfg(not({asked}))] {{ {without} }} }}")
        } else {
            format!("#[cfg({asked})]\n{with}\n#[cfg(not({asked}))]\n{without}")
        };
        self.edits.replace(place, text);
        count(&mut self.out.counts, RULE, 1);
    }

    /// `P if let Q = e => b`: what `e` gives is kept in a variable, from which `b` takes it.
    fn guards(&mut self, of: &syn::ExprMatch, alone: bool) {
        let mut kept: Vec<(String, &syn::ExprLet, &Expr)> = Vec::new();
        for arm in &of.arms {
            let syn::Pat::Guard(guarded) = &arm.pat else {
                continue;
            };
            let Expr::Let(guard) = &*guarded.guard else {
                continue;
            };
            let name = (1..=u16::MAX)
                .map(|n| {
                    if n == 1 {
                        "kept".to_string()
                    } else {
                        format!("kept{n}")
                    }
                })
                .find(|name| {
                    !self.text.contains(name.as_str())
                        && !kept.iter().any(|(other, ..)| other == name)
                });
            let Some(name) = name else {
                return;
            };
            kept.push((name, guard, &*arm.body));
        }
        if kept.is_empty() {
            return;
        }
        let place = range(of);
        let mut open = String::from(if alone { "{" } else { "({" });
        for (name, guard, body) in &kept {
            open.push_str(&format!(" let mut {name} = None;"));
            let pattern = &self.text[range(&*guard.pat)];
            self.edits.replace(
                range(guard).start..range(&*guard.expr).start,
                format!("({{ {name} = Some("),
            );
            self.edits.after(
                range(&*guard.expr).end,
                format!(
                    "); let fits = matches!(&{name}, Some({pattern})); \
                     if !fits {{ {name} = None; }} fits }})"
                ),
            );
            self.edits.before(
                range(*body).start,
                format!("{{ let Some({pattern}) = {name} else {{ unreachable!() }}; "),
            );
            self.edits.after(range(*body).end, " }");
        }
        self.edits.before(place.start, format!("{open} "));
        self.edits
            .after(place.end, if alone { " }" } else { " })" });
        count(&mut self.out.counts, RULE, 1);
    }

    fn place(&mut self, call: &syn::Macro) {
        let Some(name) = call.path.get_ident().filter(|_| call.tokens.is_empty()) else {
            return;
        };
        let start = call.span().start();
        let new = match name.to_string().as_str() {
            "file" => format!("{:?}", self.here.file),
            "line" => {
                let line = self.here.lines.get(start.line - 1).unwrap_or(&start.line);
                line.to_string()
            }
            "column" => (start.column + 1).to_string(),
            _ => return,
        };
        self.edits.replace(range(call), new);
        count(&mut self.out.counts, RULE, 1);
        if name != "file" {
            let why = format!("`{name}!()` is the number that it was in Rust");
            self.out.differ.push((start.line, why));
        }
    }
}

/// Methods whose result is often thrown away.
const THROWN: &[&str] = &[
    "insert",
    "join",
    "pop",
    "pop_back",
    "pop_front",
    "remove",
    "remove_entry",
    "replace",
    "send",
    "swap_remove",
    "take",
    "try_send",
];

/// Whether `value` is surely a `String`.
fn is_string(value: &Expr) -> bool {
    match value {
        Expr::Macro(call) => call.mac.path.is_ident("format"),
        Expr::MethodCall(call) => {
            [
            "to_string",
            "to_lowercase",
            "to_uppercase",
            "to_ascii_lowercase",
            "to_ascii_uppercase",
        ]
        .iter()
        .any(|name| call.method == name)
            // `mem::replace` has another form.
            || call.method == "replace" && call.args.len() == 2
            || call.method == "join" && matches!(call.args.first(), Some(Expr::Lit(_)))
        }
        Expr::Call(call) => call.func.to_token_stream().to_string() == "String :: from",
        _ => false,
    }
}

/// `name_with_a_camelName` in small letters.
fn snake(name: &str) -> String {
    let mut new = String::new();
    for c in name.chars() {
        if c.is_uppercase() && !new.is_empty() && !new.ends_with('_') {
            new.push('_');
        }
        new.extend(c.to_lowercase());
    }
    new
}

impl Spells<'_> {
    /// `if a { b.remove(c); }` at the end of a closure or a block: here the last value of a
    /// block is what it gives, `;` or not.
    fn thrown(&mut self, block: &syn::Block, chosen: bool) {
        match block.stmts.last() {
            Some(Stmt::Expr(Expr::MethodCall(call), Some(_))) => {
                let name = call.method.to_string();
                if chosen && THROWN.contains(&name.as_str()) || !chosen && name == "drain" {
                    self.edits.before(range(call).start, "let _ = ");
                    count(&mut self.out.counts, RULE, 1);
                }
            }
            Some(Stmt::Expr(Expr::If(choice), _)) if choice.else_branch.is_none() => {
                self.thrown(&choice.then_branch, true);
            }
            _ => {}
        }
    }

    /// `[T; A::ALL.len()]`, where the length of `ALL` is written.
    fn length(&mut self, length: &Expr) {
        let Expr::MethodCall(call) = length else {
            return;
        };
        let Expr::Path(path) = &*call.receiver else {
            return;
        };
        let mut parts = path.path.segments.iter().rev();
        let (Some(name), Some(of), true) = (
            parts.next(),
            parts.next(),
            call.method == "len" && call.args.is_empty(),
        ) else {
            return;
        };
        let key = format!("{}::{}", of.ident, name.ident);
        if let Some(Some(length)) = self.crates.lengths.get(&key) {
            self.edits.replace(range(call), length.to_string());
            count(&mut self.out.counts, RULE, 1);
        }
    }

    /// `&[u8; 3]`, which `b"abc"` is a `&[u8]` for here.
    fn bytes(&mut self, ty: &Type, value: &Expr) {
        let (Type::Reference(ty), Expr::Lit(value)) = (ty, value) else {
            return;
        };
        if let (Type::Array(ty), syn::Lit::ByteStr(_)) = (&*ty.elem, &value.lit) {
            self.edits.replace(range(ty), "[u8]");
            count(&mut self.out.counts, RULE, 1);
        }
    }

    /// `value.map(work)`, where `work` is a closure in a variable.
    fn mapped(&mut self, value: &Expr) {
        match value {
            Expr::Tuple(all) => all.elems.iter().for_each(|one| self.mapped(one)),
            Expr::MethodCall(call) if call.method == "map" => {
                if let Some(Expr::Path(work)) = call.args.first() {
                    let name = work.path.get_ident().map(ToString::to_string);
                    if let Some(name) = name.filter(|name| self.closures.contains(name)) {
                        self.edits
                            .replace(range(work), format!("|given| {name}(given)"));
                        count(&mut self.out.counts, RULE, 1);
                    }
                }
            }
            _ => {}
        }
    }

    fn is_json(&self, value: &Expr) -> bool {
        let Expr::Call(call) = value else {
            return false;
        };
        let Expr::Path(path) = &*call.func else {
            return false;
        };
        let parts: Vec<String> = (path.path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        let ours = |head: &str| self.crates.package(head) == Some("serde_json");
        match parts.as_slice() {
            [head, name, _] => name == "Deserializer" && ours(head),
            [name, _] if name == "Deserializer" => (self.crates.imported.get(name))
                .is_some_and(|all| all.iter().all(|path| ours(&path[0]))),
            _ => false,
        }
    }

    /// `T::deserialize(&mut reader)` of `serde_json`'s reader.
    fn read(&mut self, call: &syn::ExprCall) {
        let (Expr::Path(path), Some(Expr::Reference(given)), 1) =
            (&*call.func, call.args.first(), call.args.len())
        else {
            return;
        };
        let Expr::Path(reader) = &*given.expr else {
            return;
        };
        let Some(reader) = reader.path.get_ident().map(ToString::to_string) else {
            return;
        };
        let last = path.path.segments.last();
        if !self.readers.contains(&reader) || last.is_none_or(|last| last.ident != "deserialize") {
            return;
        }
        // `Deserialize::deserialize(..)` leaves the type to inference.
        let of_trait = (path.path.segments.iter().rev().nth(1))
            .is_some_and(|of| of.ident == "Deserialize" || of.ident == "DeserializeOwned");
        let ty = if let Some(of) = &path.qself {
            self.text[range(&*of.ty)].to_string()
        } else if of_trait {
            "_".to_string()
        } else {
            let end = range(&last.expect("a last part").ident).start;
            let whole = self.text[range(path).start..end].trim_end();
            whole.trim_end_matches("::").to_string()
        };
        let head = (self.crates.crates.iter())
            .find(|(_, package)| *package == "serde_json")
            .map_or("serde_json", |(head, _)| head);
        let new =
            format!("{reader}.next_value().and_then(|value| {head}::from_value::<{ty}>(value))");
        self.edits.replace(range(call), new);
        count(&mut self.out.counts, RULE, 1);
    }
}

/// Whether `ty` is `dyn Any + Send`, in a `Box` or not.
fn is_any(ty: &Type) -> bool {
    match ty {
        Type::Paren(inner) => is_any(&inner.elem),
        Type::TraitObject(any) => any.bounds.iter().any(|bound| {
            matches!(bound, syn::TypeParamBound::Trait(bound)
                if bound.path.segments.last().is_some_and(|last| last.ident == "Any"))
        }),
        Type::Path(path) => {
            let last = path.path.segments.last();
            let of = last.filter(|last| last.ident == "Box");
            match of.map(|of| &of.arguments) {
                Some(syn::PathArguments::AngleBracketed(of)) => {
                    matches!(of.args.first(), Some(syn::GenericArgument::Type(ty)) if is_any(ty))
                }
                _ => false,
            }
        }
        _ => false,
    }
}

impl Spells<'_> {
    /// `payload: &Box<dyn Any + Send>` that is only read as text: a panic has its own type.
    fn payloads(&mut self, signature: &syn::Signature, block: &syn::Block) {
        for input in &signature.inputs {
            let syn::FnArg::Typed(input) = input else {
                continue;
            };
            let (syn::Pat::Ident(name), Type::Reference(ty)) = (&*input.pat, &*input.ty) else {
                continue;
            };
            let ty = &*ty.elem;
            if !is_any(ty) {
                continue;
            }
            struct Reads<'a>(&'a syn::Ident, bool, bool);
            impl<'ast> Visit<'ast> for Reads<'_> {
                fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
                    let own =
                        matches!(&*call.receiver, Expr::Path(path) if path.path.is_ident(self.0));
                    let read = ["downcast_ref", "downcast", "is"]
                        .iter()
                        .any(|name| call.method == name);
                    let of = (call.turbofish.as_ref())
                        .map(|of| of.args.to_token_stream().to_string().replace(' ', ""));
                    let text = matches!(of.as_deref(), Some("&str" | "&'staticstr" | "String"));
                    if own && read && text {
                        self.1 = true;
                    } else {
                        visit::visit_expr_method_call(self, call);
                    }
                }
                fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
                    self.2 |= path.path.is_ident(self.0);
                }
                fn visit_macro(&mut self, call: &'ast syn::Macro) {
                    for argument in &arguments(call) {
                        self.visit_expr(argument);
                    }
                }
            }
            let mut reads = Reads(&name.ident, false, false);
            reads.visit_block(block);
            if reads.1 && !reads.2 {
                self.edits.replace(range(ty), "std::panic::Panic");
                count(&mut self.out.counts, RULE, 1);
                self.given(&signature.ident);
            }
        }
    }

    /// `text_of(&*payload)`, which is `text_of(&payload)` here.
    fn given(&mut self, name: &syn::Ident) {
        struct Calls<'a>(
            &'a syn::Ident,
            Vec<(std::ops::Range<usize>, std::ops::Range<usize>)>,
        );
        impl<'ast> Visit<'ast> for Calls<'_> {
            fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
                if matches!(&*call.func, Expr::Path(path) if path.path.is_ident(self.0)) {
                    for given in &call.args {
                        match given {
                            Expr::Reference(lent) => {
                                if let Expr::Unary(of) = &*lent.expr {
                                    if matches!(of.op, syn::UnOp::Deref(_)) {
                                        self.1.push((range(given), range(&*of.expr)));
                                    }
                                }
                            }
                            Expr::MethodCall(of) if of.method == "as_ref" && of.args.is_empty() => {
                                self.1.push((range(given), range(&*of.receiver)));
                            }
                            _ => {}
                        }
                    }
                }
                visit::visit_expr_call(self, call);
            }
            fn visit_macro(&mut self, call: &'ast syn::Macro) {
                for argument in &arguments(call) {
                    self.visit_expr(argument);
                }
            }
        }
        let mut calls = Calls(name, Vec::new());
        calls.visit_file(self.file);
        for (whole, of) in calls.1 {
            let new = format!("&{}", &self.text[of]);
            self.edits.replace(whole, new);
        }
    }
}

impl<'ast> Visit<'ast> for Spells<'_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.payloads(&item.sig, &item.block);
        let name = item.sig.ident.to_string();
        let test = item.attrs.iter().any(|attribute| {
            (attribute.path().segments.last()).is_some_and(|last| last.ident == "test")
        });
        let new = snake(&name);
        // Nothing calls a test.
        if test && new != name && !self.text.contains(&new) {
            self.edits.replace(range(&item.sig.ident), new);
            count(&mut self.out.counts, RULE, 1);
        }
        self.closures.clear();
        self.readers.clear();
        visit::visit_item_fn(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.closures.clear();
        self.readers.clear();
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let Some(init) = &local.init {
            self.mapped(&init.expr);
            if let syn::Pat::Ident(name) = &local.pat {
                let text = name.ident.to_string();
                self.closures.remove(&text);
                self.readers.remove(&text);
                match &*init.expr {
                    Expr::Closure(work) if work.inputs.len() == 1 && name.mutability.is_none() => {
                        self.closures.insert(text);
                    }
                    made if self.is_json(made) => {
                        self.readers.insert(text);
                    }
                    _ => {}
                }
            }
        }
        visit::visit_local(self, local);
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        self.bytes(&item.ty, &item.expr);
        visit::visit_item_const(self, item);
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        self.bytes(&item.ty, &item.expr);
        visit::visit_item_static(self, item);
    }

    fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
        self.bytes(&item.ty, &item.expr);
        visit::visit_impl_item_const(self, item);
    }

    fn visit_type_array(&mut self, ty: &'ast syn::TypeArray) {
        self.length(&ty.len);
        visit::visit_type_array(self, ty);
    }

    fn visit_expr_repeat(&mut self, list: &'ast syn::ExprRepeat) {
        self.length(&list.len);
        visit::visit_expr_repeat(self, list);
    }

    /// `text.parse::<toml::Table>()`
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let given = call.turbofish.as_ref().and_then(|given| given.args.first());
        if let (true, Some(syn::GenericArgument::Type(Type::Path(ty)))) =
            (call.method == "parse", given)
        {
            let parts: Vec<_> = ty.path.segments.iter().collect();
            if let [head, name] = parts.as_slice() {
                if name.ident == "Table"
                    && self.crates.package(&head.ident.to_string()) == Some("toml")
                {
                    let whole = range(call);
                    let start = format!("{}::from_str::<{}>(&*", head.ident, &self.text[range(ty)]);
                    self.edits.before(whole.start, start);
                    self.edits
                        .replace(range(&*call.receiver).end..whole.end, ")");
                    count(&mut self.out.counts, RULE, 1);
                }
            }
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        if let Expr::Block(body) = &*closure.body {
            self.thrown(&body.block, false);
        }
        visit::visit_expr_closure(self, closure);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let (Expr::Path(path), Some(value)) = (&*call.func, call.args.first()) {
            let mut parts = path.path.segments.iter().rev();
            if let (Some(owned), Some(cow)) = (parts.next(), parts.next()) {
                if owned.ident == "Owned"
                    && cow.ident == "Cow"
                    && cow.arguments.is_none()
                    && is_string(value)
                {
                    self.edits.after(range(&cow.ident).end, "::<str>");
                    count(&mut self.out.counts, RULE, 1);
                }
            }
        }
        self.read(call);
        visit::visit_expr_call(self, call);
    }

    fn visit_item(&mut self, item: &'ast Item) {
        let own = matches!(item, Item::Const(_) | Item::Static(_));
        let outer = std::mem::take(&mut self.whole);
        if own {
            self.whole.push(range(item));
        }
        visit::visit_item(self, item);
        self.whole = outer;
    }

    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::Expr(Expr::Match(of), _) = stmt {
            self.guards(of, true);
            visit::visit_expr_match(self, of);
            return;
        }
        if let Stmt::Expr(Expr::Block(inner), _) = stmt {
            self.thrown(&inner.block, false);
        }
        visit::visit_stmt(self, stmt);
    }

    fn visit_expr_match(&mut self, of: &'ast syn::ExprMatch) {
        self.guards(of, false);
        visit::visit_expr_match(self, of);
    }

    fn visit_expr_array(&mut self, array: &'ast syn::ExprArray) {
        self.list(array.elems.iter(), range(array));
        visit::visit_expr_array(self, array);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        self.place(call);
        let elements = arguments(call);
        if call.path.is_ident("vec") && matches!(call.delimiter, syn::MacroDelimiter::Bracket(_)) {
            self.list(elements.iter(), range(call));
        }
        for argument in &elements {
            self.visit_expr(argument);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;
    use crate::rules::rewrite;

    fn new(old: &str) -> String {
        let out = rewrite(old, &Crate::default())
            .expect("Rust")
            .expect("Rust");
        out.text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn a_list_with_a_cfg_is_written_twice() {
        assert_eq!(
            new("fn f() -> Vec<i32> { vec![1, #[cfg(unix)] 2, 3] }"),
            "fn f() -> Vec<i32> { { #[cfg(unix)] { vec![1, 2, 3] } #[cfg(not(unix))] \
             { vec![1, 3] } } }"
        );
        assert_eq!(
            new("const A: &[i32] = &[1, #[cfg(unix)] 2];"),
            "#[cfg(unix)] const A: &[i32] = &[1, 2]; #[cfg(not(unix))] const A: &[i32] = &[1, ];"
        );
    }

    #[test]
    fn places_and_raw_names() {
        assert_eq!(
            new("fn f() { let r#async = 1; g(&r#async, line!(), file!()); }"),
            "fn f() { let async_ = 1; g(&async_, 1, \"src/lib.shiba\"); }"
        );
        assert_eq!(
            new("const A: &[u8; 2] = b\"ab\"; #[test] fn a_camelName() {}"),
            "const A: &[u8] = b\"ab\"; #[test] fn a_camel_name() {}"
        );
        assert_eq!(
            new("fn f() { let r#async = 1; println!(\"{async}\", async = 5); assert_eq!(1, 1, \"{async}\"); }"),
            "fn f() { let async_ = 1; println!(\"{async}\", async = 5); assert_eq!(1, 1, \"{async_}\"); }"
        );
        let field = "struct A { r#async: i32 }";
        assert_eq!(new(field), field);
    }
}
