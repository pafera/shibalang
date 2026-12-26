//! R17: calls of `serde_json` that `std::json` answers without a `Result` or an
//! `Option`, and `json!` keys that are not literals.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::Expr;

use crate::comments;
use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{arguments, count, range, Rewritten};

const RULE: &str = "R17 JSON calls";

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if !crates
        .crates
        .values()
        .any(|package| package == "serde_json")
    {
        return;
    }
    let mut functions = Functions(BTreeSet::new());
    functions.visit_file(file);
    let mut local: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    for leaf in (names::uses(file).into_iter())
        .flat_map(|item| item.leaves)
        .filter(|leaf| !leaf.glob)
    {
        let name = leaf.local().to_string();
        let path = (!functions.0.contains(&name)).then_some(leaf.path);
        local
            .entry(name)
            .and_modify(|known| {
                if *known != path {
                    *known = None;
                }
            })
            .or_insert(path);
    }
    Json {
        text,
        crates,
        local,
        holders: comments::holders(file),
        numbers: Vec::new(),
        edits,
        out,
    }
    .visit_file(file);
}

struct Functions(BTreeSet<String>);

impl<'ast> Visit<'ast> for Functions {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.0.insert(item.sig.ident.to_string());
        visit::visit_item_fn(self, item);
    }
}

struct Json<'a> {
    text: &'a str,
    crates: &'a Crate,
    /// What each name a `use` brings in stands for, if that is one thing.
    local: BTreeMap<String, Option<Vec<String>>>,
    holders: Vec<Range<usize>>,
    /// The names a `Value::Number(name)` around this place binds.
    numbers: Vec<String>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

/// A path of `serde_json`: the crate's name here, and the rest.
struct Item {
    head: String,
    rest: String,
}

impl Json<'_> {
    fn item(&self, path: &syn::Path) -> Option<Item> {
        let mut parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        if let Some(known) = self.local.get(&parts[0]) {
            let rest = parts.split_off(1);
            parts.clone_from(known.as_ref()?);
            parts.extend(rest);
        }
        if self.crates.package(&parts[0])? != "serde_json" {
            return None;
        }
        let rest = parts[1..].join("::");
        Some(Item {
            rest: rest.strip_prefix("value::").unwrap_or(&rest).to_string(),
            head: parts.swap_remove(0),
        })
    }

    /// Rewrite a call, except for the `Ok(..)` around it; `None` when it stays.
    /// Else whether shiba's never fails, and the crate's name.
    fn call(&mut self, call: &syn::ExprCall) -> Option<(bool, String)> {
        let Expr::Path(path) = &*call.func else {
            return None;
        };
        let item = self.item(&path.path)?;
        let [argument] = call.args.iter().collect::<Vec<_>>()[..] else {
            return None;
        };
        match item.rest.as_str() {
            "to_string" | "to_string_pretty" => {}
            "to_vec" | "to_vec_pretty" if path.path.segments.len() > 1 => {
                let name = range(&path.path.segments.last()?.ident);
                self.edits.replace(name, item.rest.replace("vec", "string"));
                self.edits.after(range(call).end, ".into_bytes()");
            }
            "to_value" => self.borrow(argument),
            "from_value" => {
                self.borrow(argument);
                count(&mut self.out.counts, RULE, 1);
                return Some((false, item.head));
            }
            _ => return None,
        }
        count(&mut self.out.counts, RULE, 1);
        Some((true, item.head))
    }

    /// `Number::from_f64` has no number for a NaN or an infinity.
    fn finite(&mut self, call: &syn::ExprCall) {
        let Expr::Path(path) = &*call.func else {
            return;
        };
        let item = self.item(&path.path);
        if call.args.len() != 1 || item.is_none_or(|item| item.rest != "Number::from_f64") {
            return;
        }
        let name = range(path);
        let rest = format!(
            ".filter(|n| n.is_finite()).map({})",
            &self.text[name.clone()]
        );
        self.edits.replace(name, "Some::<f64>");
        self.edits.after(range(call).end, rest);
        count(&mut self.out.counts, RULE, 1);
    }

    fn borrow(&mut self, argument: &Expr) {
        let place = range(argument);
        match argument {
            Expr::Reference(_) => {}
            Expr::Binary(_) | Expr::Cast(_) | Expr::Range(_) | Expr::Closure(_) => {
                self.edits.before(place.start, "&(");
                self.edits.after(place.end, ")");
            }
            _ => self.edits.before(place.start, "&"),
        }
    }

    /// The names `pattern` binds to a number, unless `body` has another of
    /// that name.
    fn bound(&self, pattern: &syn::Pat, body: impl Fn(&mut Bindings)) -> Vec<String> {
        let mut found = Numbers(self, Vec::new());
        found.visit_pat(pattern);
        let mut other = Bindings(BTreeSet::new());
        body(&mut other);
        (found.1.into_iter())
            .filter(|name| !other.0.contains(name))
            .collect()
    }

    /// Make an object in a block for each `{..}` of a `json!` value that has a key
    /// which is no literal. Whether there is one.
    fn value(&mut self, group: &Group, item: &Item, call: &str) -> bool {
        let place = group.span().byte_range();
        let entries = (group.delimiter() == Delimiter::Brace).then(|| entries(group.stream()));
        if let Some(Some(entries)) = &entries {
            if entries.iter().any(|entry| !entry.literal) {
                let head = &item.head;
                let mut before = format!("({{ let mut json_object = {head}::Map::new(); ");
                let mut at = place.start;
                for entry in entries {
                    let new = format!("{before}json_object.insert((");
                    self.edits.replace(at..entry.key.start, new);
                    let gap = entry.key.end..entry.value.start;
                    self.edits.replace(gap, format!(").into(), {call}!("));
                    if let Some(group) = &entry.group {
                        self.value(group, item, call);
                    }
                    at = entry.value.end;
                    before = ")); ".to_string();
                }
                let end = format!("{before}{head}::Value::Object(json_object) }})");
                self.edits.replace(at..place.end, end);
                return true;
            }
        }
        let mut found = false;
        for token in group.stream() {
            // `f({..})` is a call, not a value: its braces are a block.
            if let TokenTree::Group(inner) = token {
                if inner.delimiter() != Delimiter::Parenthesis {
                    found |= self.value(&inner, item, call);
                }
            }
        }
        found
    }
}

/// `key: value` of a `json!` object.
struct Entry {
    key: Range<usize>,
    literal: bool,
    value: Range<usize>,
    /// The value, when it is `{..}` or `[..]`.
    group: Option<Group>,
}

/// `None` when it is no object.
fn entries(tokens: TokenStream) -> Option<Vec<Entry>> {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    let is =
        |token: &TokenTree, ch| matches!(token, TokenTree::Punct(mark) if mark.as_char() == ch);
    let place = |tokens: &[TokenTree]| {
        Some(tokens.first()?.span().byte_range().start..tokens.last()?.span().byte_range().end)
    };
    (tokens.split(|token| is(token, ',')))
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            // Not a colon of `a::b`.
            let colon = (0..entry.len()).find(|at| {
                is(&entry[*at], ':')
                    && !entry.get(at + 1).is_some_and(|next| is(next, ':'))
                    && !(*at > 0 && is(&entry[at - 1], ':'))
            })?;
            let (key, value) = (&entry[..colon], &entry[colon + 1..]);
            Some(Entry {
                key: place(key)?,
                literal: matches!(key, [TokenTree::Literal(_)]),
                value: place(value)?,
                group: match value {
                    [TokenTree::Group(group)] if group.delimiter() != Delimiter::Parenthesis => {
                        Some(group.clone())
                    }
                    _ => None,
                },
            })
        })
        .collect()
}

struct Numbers<'a, 'b>(&'a Json<'b>, Vec<String>);

impl<'ast> Visit<'ast> for Numbers<'_, '_> {
    fn visit_pat_tuple_struct(&mut self, pattern: &'ast syn::PatTupleStruct) {
        let item = self.0.item(&pattern.path);
        if item.is_some_and(|item| item.rest == "Value::Number") {
            if let Some(syn::Pat::Ident(name)) = pattern.elems.first() {
                self.1.push(name.ident.to_string());
            }
        }
        visit::visit_pat_tuple_struct(self, pattern);
    }
}

struct Bindings(BTreeSet<String>);

impl<'ast> Visit<'ast> for Bindings {
    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        self.0.insert(name.ident.to_string());
    }
}

impl<'ast> Visit<'ast> for Json<'_> {
    /// `serde_json::Result<T>`
    fn visit_type_path(&mut self, ty: &'ast syn::TypePath) {
        let item = self.item(&ty.path).filter(|_| ty.path.segments.len() > 1);
        if let Some(item) = item.filter(|item| item.rest == "Result") {
            if let Some(syn::PathArguments::AngleBracketed(given)) =
                (ty.path.segments.last()).map(|last| &last.arguments)
            {
                let start = range(ty).start;
                self.edits
                    .replace(start..range(&given.lt_token).end, "std::result::Result<");
                let end = range(&given.gt_token).start;
                self.edits.before(end, format!(", {}::Error", item.head));
                count(&mut self.out.counts, RULE, 1);
            }
        }
        visit::visit_type_path(self, ty);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Some((true, head)) = self.call(call) {
            let place = range(call);
            let open = format!("Ok::<_, {head}::Error>(");
            self.edits.before(place.start, open);
            self.edits.after(place.end, ")");
        }
        self.finite(call);
        if !matches!(&*call.func, Expr::Path(_)) {
            self.visit_expr(&call.func);
        }
        for argument in &call.args {
            self.visit_expr(argument);
        }
    }

    /// `map(Value::to_string)`: `Display` gives the method here.
    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        let item = self.item(&path.path).filter(|_| path.qself.is_none());
        let names: Vec<String> = (path.path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        // `use super::*;` brings it in.
        let globbed = path.qself.is_none()
            && matches!(names.as_slice(), [ty, method] if ty == "Value" && method == "to_string")
            && !self.local.contains_key("Value")
            && !self.crates.defined.contains("Value")
            && self.crates.imported.get("Value").is_some_and(|all| {
                all.iter().all(|path| {
                    (path.first()).and_then(|head| self.crates.package(head)) == Some("serde_json")
                })
            });
        if globbed || item.is_some_and(|item| item.rest == "Value::to_string") {
            let place = range(path);
            let ty = self.text[place.clone()].trim_end();
            let ty = ty.strip_suffix("to_string").unwrap_or(ty).trim_end();
            let ty = ty.strip_suffix("::").unwrap_or(ty).trim_end();
            self.edits
                .replace(place, format!("|value: &{ty}| value.to_string()"));
            count(&mut self.out.counts, RULE, 1);
        }
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let name = call.method.to_string();
        if name == "as_f64" && call.args.is_empty() {
            if let Expr::Path(path) = &*call.receiver {
                if (self.numbers.iter()).any(|number| path.path.is_ident(number)) {
                    self.edits.before(range(call).start, "Some(");
                    self.edits.after(range(call).end, ")");
                    count(&mut self.out.counts, RULE, 1);
                }
            }
        }
        if let Expr::Call(inner) = &*call.receiver {
            let taken = matches!(
                name.as_str(),
                "unwrap" | "expect" | "unwrap_or_default" | "unwrap_or" | "unwrap_or_else"
            );
            let wrapped = taken && {
                let Expr::Path(path) = &*inner.func else {
                    return visit::visit_expr_method_call(self, call);
                };
                let item = self.item(&path.path).map(|item| item.rest);
                item.is_some_and(|item| item != "from_value")
            };
            if wrapped && self.call(inner).is_some() {
                let gap = range(inner).end..range(call).end;
                comments::erase(self.text, gap, &self.holders, self.edits);
                for argument in &inner.args {
                    self.visit_expr(argument);
                }
                return;
            }
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        let own = self.bound(&arm.pat, |other| other.visit_expr(&arm.body));
        let before = self.numbers.len();
        self.numbers.extend(own);
        visit::visit_arm(self, arm);
        self.numbers.truncate(before);
    }

    fn visit_expr_if(&mut self, test: &'ast syn::ExprIf) {
        self.visit_expr(&test.cond);
        let mut own = Vec::new();
        if let Expr::Let(check) = &*test.cond {
            own = self.bound(&check.pat, |other| other.visit_block(&test.then_branch));
        }
        let before = self.numbers.len();
        self.numbers.extend(own);
        self.visit_block(&test.then_branch);
        self.numbers.truncate(before);
        if let Some((_, other)) = &test.else_branch {
            self.visit_expr(other);
        }
    }

    /// `&RawValue` borrows the text that was read; shiba's owns its own.
    fn visit_generic_argument(&mut self, argument: &'ast syn::GenericArgument) {
        if let syn::GenericArgument::Type(syn::Type::Reference(ty)) = argument {
            if let syn::Type::Path(inner) = &*ty.elem {
                if self
                    .item(&inner.path)
                    .is_some_and(|item| item.rest == "RawValue")
                {
                    (self.edits).replace(range(ty).start..range(inner).start, "");
                    count(&mut self.out.counts, RULE, 1);
                }
            }
        }
        visit::visit_generic_argument(self, argument);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &arguments(call) {
            self.visit_expr(argument);
        }
        let Some(item) = self.item(&call.path).filter(|item| item.rest == "json") else {
            return;
        };
        let name = &self.text[range(&call.path)];
        let mut tokens = call.tokens.clone().into_iter();
        if let (Some(TokenTree::Group(group)), None) = (tokens.next(), tokens.next()) {
            // A binding of that name would be hidden.
            let mut words = BTreeSet::new();
            names::words(group.stream(), &mut words);
            if !words.contains("json_object") && self.value(&group, &item, name) {
                count(&mut self.out.counts, RULE, 1);
            }
        }
    }
}
