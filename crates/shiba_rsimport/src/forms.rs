//! R19: Rust syntax that shiba's grammar does not have, written another way.

use std::collections::BTreeSet;
use std::ops::Range;

use crate::rules::is_ok_of;
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use quote::ToTokens;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, Pat, Token, Type};

use crate::edits::Edits;
use crate::kinds::Kinds;
use crate::names::{self, Crate};
use crate::rules::{count, range, whole_line, Rewritten};

const RULE: &str = "R19 syntax forms";

/// Whether `value` makes nothing in passing that is dropped later.
fn is_simple(value: &Expr) -> bool {
    fn is_place(value: &Expr) -> bool {
        match value {
            Expr::Path(_) | Expr::Lit(_) => true,
            Expr::Field(field) => is_place(&field.base),
            Expr::Paren(inner) => is_place(&inner.expr),
            _ => false,
        }
    }
    match value {
        Expr::Path(_) | Expr::Lit(_) | Expr::Closure(_) => true,
        Expr::Macro(call) => crate::rules::arguments(&call.mac).iter().all(is_simple),
        Expr::Field(_) => is_place(value),
        Expr::Reference(inner) => is_place(&inner.expr),
        Expr::Paren(inner) => is_simple(&inner.expr),
        Expr::Unary(inner) => is_simple(&inner.expr),
        Expr::Cast(inner) => is_simple(&inner.expr),
        Expr::Try(inner) => is_simple(&inner.expr),
        Expr::Binary(both) => is_simple(&both.left) && is_simple(&both.right),
        Expr::Tuple(all) => all.elems.iter().all(is_simple),
        Expr::Array(all) => all.elems.iter().all(is_simple),
        Expr::Struct(all) => all.fields.iter().all(|field| is_simple(&field.expr)),
        Expr::Call(call) => call.args.iter().all(is_simple),
        Expr::MethodCall(call) => is_place(&call.receiver) && call.args.iter().all(is_simple),
        _ => false,
    }
}

/// Parameters, types and `concat!`. The patterns come next, since one may be
/// in a parameter.
pub fn items(text: &str, file: &syn::File, edits: &mut Edits, out: &mut Rewritten) {
    docs(text, file.to_token_stream(), edits, out);
    Items { text, edits, out }.visit_file(file);
}

/// `x: Vec<i32>=v`: shiba reads `>=` as one token.
fn closed(items: &mut Items, mark: &syn::Token![>]) {
    let end = range(mark).end;
    if items.text[end..].starts_with('=') {
        items.edits.before(end, " ".to_string());
        items.count();
    }
}

/// Doc comments go above the attributes they come after.
fn docs(text: &str, tokens: TokenStream, edits: &mut Edits, out: &mut Rewritten) {
    let mut run: Vec<Range<usize>> = Vec::new();
    let mut tokens = tokens.into_iter().peekable();
    loop {
        let token = tokens.next();
        if let (Some(TokenTree::Punct(mark)), Some(TokenTree::Group(list))) =
            (&token, tokens.peek())
        {
            if mark.as_char() == '#' && list.delimiter() == Delimiter::Bracket {
                run.push(range(mark).start..range(list).end);
                tokens.next();
                continue;
            }
        }
        let is_doc = |place: &Range<usize>| {
            let own = &text[place.clone()];
            own.starts_with("///") || own.starts_with("/**")
        };
        if let Some(first) = run.iter().position(|place| !is_doc(place)) {
            let mut moved = String::new();
            for place in run[first..].iter().filter(|place| is_doc(place)) {
                moved.push_str(text[place.clone()].trim_end());
                moved.push('\n');
                edits.replace(whole_line(text, place.clone()), "");
            }
            if !moved.is_empty() {
                edits.before(run[first].start, moved);
                count(&mut out.counts, RULE, 1);
            }
        }
        run.clear();
        match token {
            Some(TokenTree::Group(group)) => docs(text, group.stream(), edits, out),
            Some(_) => {}
            None => return,
        }
    }
}

pub fn patterns(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let ids = (names::uses(file).iter().flat_map(|item| &item.leaves))
        .filter_map(|leaf| match leaf.path.join("::").as_str() {
            "std::process" => Some(format!("{}::id", leaf.local())),
            "std::process::id" => Some(leaf.local().to_string()),
            _ => None,
        })
        .chain([String::from("std::process::id")])
        .collect();
    let failures = (names::uses(file).iter().flat_map(|item| &item.leaves))
        .filter_map(|leaf| match leaf.path.join("::").as_str() {
            "std::io" => Some(format!("{}::Error", leaf.local())),
            "std::io::Error" => Some(leaf.local().to_string()),
            _ => None,
        })
        .chain([String::from("std::io::Error")])
        .collect();
    Patterns {
        text,
        crates,
        ids,
        failures,
        again: BTreeSet::new(),
        kinds: Kinds::of(file, crates),
        edits,
        out,
    }
    .visit_file(file);
}

struct Items<'a> {
    text: &'a str,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

impl Items<'_> {
    fn count(&mut self) {
        count(&mut self.out.counts, RULE, 1);
    }

    fn function(&mut self, signature: &syn::Signature, body: Option<&syn::Block>) {
        let mut words = BTreeSet::new();
        names::words(signature.to_token_stream(), &mut words);
        if let Some(body) = body {
            names::words(body.to_token_stream(), &mut words);
        }
        let mut fresh = |name: &str| {
            let mut found = name.to_string();
            let mut number = 1;
            while !words.insert(found.clone()) {
                number += 1;
                found = format!("{name}{number}");
            }
            found
        };
        let mut lets = String::new();
        let mut generics = Vec::new();
        for input in &signature.inputs {
            let syn::FnArg::Typed(input) = input else {
                continue;
            };
            if body.is_some() && !matches!(&*input.pat, Pat::Ident(_) | Pat::Wild(_)) {
                let name = fresh("arg");
                let place = range(&input.pat);
                lets.push_str(&format!(
                    "\n    let {} = {name};",
                    &self.text[place.clone()]
                ));
                self.edits.replace(place, name);
                self.count();
            }
            let mut unsized_ = Unsized(Vec::new());
            unsized_.visit_type(&input.ty);
            for (place, bounds) in unsized_.0 {
                let name = fresh("Impl");
                generics.push(format!("{name}: {}", &self.text[bounds]));
                self.edits.replace(place, name);
                self.count();
            }
        }
        if let Some(body) = body.filter(|_| !lets.is_empty()) {
            self.edits
                .after(range(&body.brace_token.span.open()).end, lets);
        }
        if generics.is_empty() {
            return;
        }
        let new = generics.join(", ");
        match (
            &signature.generics.gt_token,
            signature.generics.params.last(),
        ) {
            (Some(_), Some(last)) => self.edits.after(range(last).end, format!(", {new}")),
            (Some(close), None) => self.edits.before(range(close).start, new),
            _ => {
                let at = range(&signature.ident).end;
                self.edits.after(at, format!("<{new}>"));
            }
        }
    }

    /// `Self` in the types of a struct's or an enum's fields.
    fn fields(&mut self, name: &syn::Ident, generics: &syn::Generics, fields: &syn::Fields) {
        let (_, arguments, _) = generics.split_for_impl();
        let arguments = arguments.to_token_stream().to_string().replace(' ', "");
        let whole = format!("{name}{arguments}");
        for field in fields {
            let mut found = Selves(Vec::new());
            found.visit_type(&field.ty);
            for place in found.0 {
                self.edits.replace(place, whole.clone());
                self.count();
            }
        }
    }
}

/// Each `impl A + ?Sized`, with its parentheses, and its bounds; and each `impl A` inside
/// another (`impl Iterator<Item = impl A>`).
struct Unsized(Vec<(Range<usize>, Range<usize>)>);

impl Unsized {
    fn add(&mut self, whole: &Type, inner: &Type) -> bool {
        let Type::ImplTrait(bounds) = inner else {
            return false;
        };
        let maybe = bounds.bounds.iter().any(
            |bound| matches!(bound, syn::TypeParamBound::Trait(bound) if bound.maybe.is_some()),
        );
        if maybe {
            self.0.push((range(whole), range(&bounds.bounds)));
        }
        maybe
    }
}

impl<'ast> Visit<'ast> for Unsized {
    fn visit_type(&mut self, ty: &'ast Type) {
        let inner = match ty {
            Type::Paren(paren) => &paren.elem,
            _ => ty,
        };
        if self.add(ty, inner) {
            return;
        }
        if let Type::ImplTrait(outer) = inner {
            let mut nested = Nested(Vec::new());
            visit::visit_type_impl_trait(&mut nested, outer);
            self.0.append(&mut nested.0);
            return;
        }
        visit::visit_type(self, ty);
    }
}

struct Nested(Vec<(Range<usize>, Range<usize>)>);

impl<'ast> Visit<'ast> for Nested {
    fn visit_type_impl_trait(&mut self, ty: &'ast syn::TypeImplTrait) {
        self.0.push((range(ty), range(&ty.bounds)));
    }
}

struct Selves(Vec<Range<usize>>);

impl<'ast> Visit<'ast> for Selves {
    fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
        if path.qself.is_none() && path.path.is_ident("Self") {
            self.0.push(range(path));
        }
        visit::visit_type_path(self, path);
    }
}

/// The text a `concat!` of literals makes, if one of them is a raw string:
/// shiba takes the others.
fn concat(call: &syn::Macro) -> Option<String> {
    if !call.path.is_ident("concat") {
        return None;
    }
    let parts = call
        .parse_body_with(Punctuated::<syn::Lit, Token![,]>::parse_terminated)
        .ok()?;
    let mut out = String::new();
    let mut raw = false;
    for part in &parts {
        match part {
            syn::Lit::Str(text) => {
                raw |= text.token().to_string().starts_with('r');
                out.push_str(&text.value());
            }
            syn::Lit::Char(ch) => out.push(ch.value()),
            syn::Lit::Bool(value) => out.push_str(&value.value.to_string()),
            syn::Lit::Int(number) => out.push_str(number.base10_digits()),
            _ => return None,
        }
    }
    raw.then(|| format!("{out:?}"))
}

impl<'ast> Visit<'ast> for Items<'_> {
    fn visit_generics(&mut self, generics: &'ast syn::Generics) {
        if let Some(mark) = &generics.gt_token {
            closed(self, mark);
        }
        visit::visit_generics(self, generics);
    }

    fn visit_angle_bracketed_generic_arguments(
        &mut self,
        list: &'ast syn::AngleBracketedGenericArguments,
    ) {
        closed(self, &list.gt_token);
        visit::visit_angle_bracketed_generic_arguments(self, list);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.function(&item.sig, Some(&item.block));
        visit::visit_item_fn(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.function(&item.sig, Some(&item.block));
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        self.function(&item.sig, item.default.as_ref());
        visit::visit_trait_item_fn(self, item);
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.fields(&item.ident, &item.generics, &item.fields);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        for variant in &item.variants {
            self.fields(&item.ident, &item.generics, &variant.fields);
        }
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        if let Some(text) = concat(call) {
            self.edits.replace(range(call), text);
            self.count();
            return;
        }
        for argument in &crate::rules::arguments(call) {
            self.visit_expr(argument);
        }
    }
}

/// The `p.strip_prefix(a)` that `value` unwraps.
fn part(value: &Expr) -> Option<&Expr> {
    let Expr::MethodCall(unwrap) = value else {
        return None;
    };
    let Expr::MethodCall(call) = &*unwrap.receiver else {
        return None;
    };
    (matches!(
        unwrap.method.to_string().as_str(),
        "unwrap" | "expect" | "unwrap_or"
    ) && call.method == "strip_prefix"
        && call.args.len() == 1)
        .then_some(&*unwrap.receiver)
}

/// Whether a `Path` has the method and a `str` does not.
fn of_paths(name: &str) -> bool {
    matches!(
        name,
        "display"
            | "to_path_buf"
            | "to_string_lossy"
            | "to_str"
            | "components"
            | "join"
            | "file_name"
            | "file_stem"
            | "extension"
            | "parent"
            | "as_os_str"
            | "with_extension"
    )
}

/// Looks for a call on `name` of a method that only a `Path` has.
struct PathOf<'a> {
    name: &'a syn::Ident,
    found: bool,
}

impl PathOf<'_> {
    /// Whether `pat` gives the name to something else.
    fn hidden_by(&self, pat: &Pat) -> bool {
        struct Binds<'a>(&'a syn::Ident, bool);
        impl<'ast> Visit<'ast> for Binds<'_> {
            fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
                self.1 |= pat.ident == *self.0;
                visit::visit_pat_ident(self, pat);
            }
        }
        let mut binds = Binds(self.name, false);
        binds.visit_pat(pat);
        binds.1
    }

    fn hidden_in(&self, test: &Expr) -> bool {
        match test {
            Expr::Let(test) => self.hidden_by(&test.pat),
            Expr::Binary(both) => self.hidden_in(&both.left) || self.hidden_in(&both.right),
            _ => false,
        }
    }

    /// Visit the parts of a condition before the name is hidden.
    fn tested(&mut self, test: &Expr) {
        match test {
            Expr::Let(test) => self.visit_expr(&test.expr),
            Expr::Binary(both) if self.hidden_in(&both.left) => self.tested(&both.left),
            Expr::Binary(both) => {
                self.visit_expr(&both.left);
                self.tested(&both.right);
            }
            _ => self.visit_expr(test),
        }
    }

    fn statements(&mut self, stmts: &[syn::Stmt]) {
        for stmt in stmts {
            self.visit_stmt(stmt);
            if matches!(stmt, syn::Stmt::Local(local) if self.hidden_by(&local.pat)) {
                return;
            }
        }
    }
}

impl<'ast> Visit<'ast> for PathOf<'_> {
    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.statements(&block.stmts);
    }

    fn visit_item(&mut self, _: &'ast syn::Item) {}

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        if !closure.inputs.iter().any(|pat| self.hidden_by(pat)) {
            visit::visit_expr_closure(self, closure);
        }
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        if !self.hidden_by(&arm.pat) {
            visit::visit_arm(self, arm);
        }
    }

    fn visit_expr_if(&mut self, choice: &'ast syn::ExprIf) {
        if !self.hidden_in(&choice.cond) {
            return visit::visit_expr_if(self, choice);
        }
        self.tested(&choice.cond);
        if let Some((_, other)) = &choice.else_branch {
            self.visit_expr(other);
        }
    }

    fn visit_expr_while(&mut self, each: &'ast syn::ExprWhile) {
        if self.hidden_in(&each.cond) {
            self.tested(&each.cond);
        } else {
            visit::visit_expr_while(self, each);
        }
    }

    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        self.visit_expr(&each.expr);
        if !self.hidden_by(&each.pat) {
            self.visit_block(&each.body);
        }
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let own = matches!(&*call.receiver, Expr::Path(path) if path.path.is_ident(self.name));
        self.found |= own && of_paths(&call.method.to_string());
        visit::visit_expr_method_call(self, call);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &crate::rules::arguments(call) {
            self.visit_expr(argument);
        }
    }
}

struct Patterns<'a> {
    text: &'a str,
    crates: &'a Crate,
    /// What the file calls `std::process::id`.
    ids: BTreeSet<String>,
    /// What the file calls `std::io::Error`.
    failures: BTreeSet<String>,
    /// The ends of the `strip_prefix` calls whose text is a path again.
    again: BTreeSet<usize>,
    kinds: Kinds<'a>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

impl Patterns<'_> {
    /// A call used as a `Result`, so a path's `strip_prefix` or a
    /// `SystemTime`'s method: here each gives an `Option`, or is not there.
    fn result(&mut self, value: &Expr) {
        let Expr::MethodCall(call) = value else {
            return;
        };
        let name = call.method.to_string();
        let end = range(value).end;
        match (name.as_str(), call.args.len()) {
            ("strip_prefix", 1) => self
                .edits
                .after(end, ".map(std::path::Path::new).ok_or(())"),
            ("duration_since", 1) if self.outside(&name) => {
                self.edits
                    .replace(range(&call.method), "try_duration_since");
            }
            _ => return,
        }
        count(&mut self.out.counts, RULE, 1);
    }

    /// Makes a path of what `value`, a path's `strip_prefix`, gives.
    fn again(&mut self, value: &Expr) {
        let end = range(value).end;
        if self.again.insert(end) {
            self.edits.after(end, ".map(std::path::Path::new)");
            count(&mut self.out.counts, RULE, 1);
        }
    }

    /// Whether `value` is a name declared as a path.
    fn is_path(&self, value: &Expr) -> bool {
        (self.kinds.declared(value))
            .is_some_and(|ty| matches!(ty.rsplit("::").next(), Some("Path" | "PathBuf")))
    }

    /// Whether `path` is `std::io::Error::<name>`.
    fn fails(&self, path: &syn::Path, name: &str) -> bool {
        let path = path.to_token_stream().to_string().replace(' ', "");
        (path
            .strip_suffix(name)
            .and_then(|head| head.strip_suffix("::")))
        .is_some_and(|head| self.failures.contains(head))
    }

    /// Whether `value` is surely of a type of the project, or what its function gives.
    fn is_own(&self, value: &Expr) -> bool {
        let path = match value {
            Expr::Struct(value) => &value.path,
            Expr::Call(call) => match &*call.func {
                Expr::Path(path) if path.qself.is_none() => &path.path,
                _ => return false,
            },
            _ => return false,
        };
        let parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        (parts.iter().rev().take(2)).any(|part| {
            part.starts_with(char::is_uppercase)
                && self.crates.defined.contains(part)
                && !self.crates.imported.contains_key(part)
        })
    }

    /// What an `io::Error` is made from: here it is a `&str`.
    fn failure(&mut self, value: &Expr) {
        let place = range(value);
        match value {
            Expr::Lit(_) | Expr::Reference(_) => return,
            Expr::Macro(text) if text.mac.path.is_ident("format") => {
                self.edits.before(place.start, "&");
            }
            Expr::MethodCall(call) if call.method == "to_string" => {
                self.edits.before(place.start, "&");
            }
            _ => {
                let bare = matches!(
                    value,
                    Expr::Path(_) | Expr::Field(_) | Expr::Call(_) | Expr::MethodCall(_)
                );
                let (open, close) = if bare { ("&", "") } else { ("&(", ")") };
                self.edits.before(place.start, open);
                self.edits.after(place.end, format!("{close}.to_string()"));
                self.text_only(value);
            }
        }
        count(&mut self.out.counts, RULE, 1);
    }

    fn text_only(&mut self, place: &impl syn::spanned::Spanned) {
        let text = "an `io::Error` made from another error keeps its text only: `source` and \
                    `get_ref` do not give it back";
        let line = place.span().start().line;
        self.out.findings.push((line, text.to_string()));
    }

    /// Whether no method of the crate has that name.
    fn outside(&self, name: &str) -> bool {
        !self.crates.methods.contains(name)
    }

    /// Whether `value` is declared a `serde_json::Value`.
    fn is_json(&self, value: &Expr) -> bool {
        match value {
            Expr::Paren(inner) => return self.is_json(&inner.expr),
            // `value["key"]`, `value.get("key")?`
            Expr::Index(part) => return self.is_json(&part.expr),
            Expr::Try(inner) => {
                return matches!(&*inner.expr, Expr::MethodCall(call)
                    if call.method == "get" && call.args.len() == 1 && self.is_json(&call.receiver));
            }
            _ => {}
        }
        let Some(ty) = self.kinds.declared(value) else {
            return false;
        };
        let parts: Vec<String> = ty.split("::").map(String::from).collect();
        let json = |path: &[String]| match path {
            [head, last] => last == "Value" && self.crates.package(head) == Some("serde_json"),
            _ => false,
        };
        json(&parts)
            || (parts.len() == 1 && !self.crates.defined.contains(&ty))
                && (self.crates.imported.get(&ty))
                    .is_some_and(|all| all.iter().all(|path| json(path)))
    }

    /// The times of a file's `Metadata`, which cannot fail here.
    fn time(&mut self, call: &syn::ExprMethodCall) {
        let name = call.method.to_string();
        if !call.args.is_empty() || !self.outside(&name) {
            return;
        }
        let place = range(call);
        match name.as_str() {
            "modified" | "accessed" => {
                self.edits.before(place.start, "Ok::<_, std::io::Error>(");
                self.edits.after(place.end, ")");
            }
            "created" => self.edits.after(
                place.end,
                ".ok_or(std::io::Error::from(std::io::ErrorKind::Unsupported))",
            ),
            _ => return,
        }
        count(&mut self.out.counts, RULE, 1);
    }

    /// A struct with fields under a `cfg`: the whole of it for each way they can be, since
    /// shiba takes no attribute there.
    fn conditional(&mut self, value: &syn::ExprStruct) -> Option<()> {
        // `not(a)` is `a`, turned off.
        let cfg = |field: &syn::FieldValue| -> Option<(String, bool)> {
            let [only] = field.attrs.as_slice() else {
                return None;
            };
            let syn::Meta::List(list) = &only.meta else {
                return None;
            };
            if !only.path().is_ident("cfg") {
                return None;
            }
            if let Ok(syn::Meta::List(not)) = syn::parse2(list.tokens.clone()) {
                if not.path.is_ident("not") {
                    return Some((self.text[range(&not.tokens)].to_string(), false));
                }
            }
            Some((self.text[range(&list.tokens)].to_string(), true))
        };
        let whole = range(value);
        let mut conditions: Vec<String> = Vec::new();
        // Where the attribute starts, the field, and where it ends; with its condition.
        let mut marked = Vec::new();
        for pair in value.fields.pairs() {
            let field = *pair.value();
            let Some(attribute) = field.attrs.first() else {
                continue;
            };
            let (condition, on) = cfg(field)?;
            let at = conditions.iter().position(|other| *other == condition);
            let at = at.unwrap_or_else(|| {
                conditions.push(condition);
                conditions.len() - 1
            });
            let end = pair
                .punct()
                .map_or(range(field).end, |comma| range(*comma).end);
            let from = range(attribute).start;
            marked.push((from, range(&field.member).start, end, at, on));
        }
        if conditions.is_empty() || conditions.len() > 4 {
            return None;
        }
        // What else there is to change in it.
        let outer = std::mem::take(&mut *self.edits);
        visit::visit_expr_struct(self, value);
        let inner = std::mem::replace(&mut *self.edits, outer);
        let mut out = "{\n".to_string();
        for way in 0..1_usize << conditions.len() {
            let is_on = |at: usize| way >> at & 1 == 0;
            let gone: Vec<Range<usize>> = (marked.iter())
                .map(|&(from, start, end, at, on)| from..if is_on(at) == on { start } else { end })
                .collect();
            let mut edits = inner.outside(&gone);
            for gone in gone {
                edits.replace(gone, "");
            }
            let all: Vec<String> = (conditions.iter().enumerate())
                .map(|(at, condition)| {
                    if is_on(at) {
                        condition.clone()
                    } else {
                        format!("not({condition})")
                    }
                })
                .collect();
            let all = match all.as_slice() {
                [one] => one.clone(),
                _ => format!("all({})", all.join(", ")),
            };
            out += &format!(
                "#[cfg({all})]\nlet value = {};\n",
                edits.apply_in(self.text, &whole)?
            );
        }
        // Rust drops them at the end of the statement.
        if !value.fields.iter().all(|field| is_simple(&field.expr)) {
            self.out.differ.push((
                value.span().start().line,
                "values made in passing inside this struct may be dropped before it is used"
                    .to_string(),
            ));
        }
        self.edits.replace(whole, out + "value\n}");
        count(&mut self.out.counts, RULE, 1);
        Some(())
    }
}

impl<'ast> Visit<'ast> for Patterns<'_> {
    fn visit_field_pat(&mut self, field: &'ast syn::FieldPat) {
        if let (None, Pat::Ident(name)) = (&field.colon_token, &*field.pat) {
            if name.mutability.is_some() || name.by_ref.is_some() {
                let start = range(&*field.pat).start;
                self.edits.before(start, format!("{}: ", name.ident));
                count(&mut self.out.counts, RULE, 1);
            }
        }
        visit::visit_field_pat(self, field);
    }

    fn visit_expr_struct(&mut self, value: &'ast syn::ExprStruct) {
        if self.conditional(value).is_none() {
            visit::visit_expr_struct(self, value);
        }
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let (Expr::Path(path), true) = (&*call.func, call.args.is_empty()) {
            let path = path.path.to_token_stream().to_string().replace(' ', "");
            if self.ids.contains(&path) {
                self.edits.before(range(call).start, "(");
                self.edits.after(range(call).end, " as u32)");
                count(&mut self.out.counts, RULE, 1);
            }
        }
        let Expr::Path(path) = &*call.func else {
            return visit::visit_expr_call(self, call);
        };
        let made = match call.args.len() {
            1 => self.fails(&path.path, "other"),
            2 => self.fails(&path.path, "new"),
            _ => false,
        };
        if let Some(value) = call.args.last().filter(|_| made) {
            if !self.is_own(value) {
                self.failure(value);
            } else if let (2, Some(new)) = (call.args.len(), path.path.segments.last()) {
                self.edits.replace(range(&new.ident), "from_cause");
                count(&mut self.out.counts, RULE, 1);
            }
        }
        for argument in &call.args {
            self.visit_expr(argument);
        }
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        // Not a call: `visit_expr_call` keeps those from here.
        if path.qself.is_none() && self.fails(&path.path, "other") {
            let place = range(path);
            self.edits.before(place.start, "|e| ");
            self.edits.after(place.end, "(&e.to_string())");
            self.text_only(path);
            count(&mut self.out.counts, RULE, 1);
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        for (at, stmt) in block.stmts.iter().enumerate() {
            let syn::Stmt::Local(local) = stmt else {
                continue;
            };
            let (Pat::Ident(name), Some(init)) = (&local.pat, &local.init) else {
                continue;
            };
            // `let r = p.strip_prefix(a).unwrap_or(p);` of which a path's method is called.
            if let Some(value) = part(&init.expr) {
                let mut path = PathOf {
                    name: &name.ident,
                    found: false,
                };
                path.statements(&block.stmts[at + 1..]);
                if path.found {
                    self.again(value);
                }
            }
        }
        visit::visit_block(self, block);
    }

    fn visit_expr_let(&mut self, test: &'ast syn::ExprLet) {
        if is_ok_of(&test.pat) {
            self.result(&test.expr);
        }
        visit::visit_expr_let(self, test);
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let Some(init) = local.init.as_ref().filter(|_| is_ok_of(&local.pat)) {
            self.result(&init.expr);
        }
        visit::visit_local(self, local);
    }

    fn visit_expr_try(&mut self, tried: &'ast syn::ExprTry) {
        // An `Instant`'s gives no `Result`.
        if matches!(&*tried.expr, Expr::MethodCall(call) if call.method == "duration_since") {
            self.result(&tried.expr);
        }
        visit::visit_expr_try(self, tried);
    }

    fn visit_expr_match(&mut self, choice: &'ast syn::ExprMatch) {
        if choice.arms.iter().any(|arm| is_ok_of(&arm.pat)) {
            self.result(&choice.expr);
        }
        if let Expr::Tuple(values) = &*choice.expr {
            for (at, value) in values.elems.iter().enumerate() {
                if (choice.arms.iter()).any(
                    |arm| matches!(&arm.pat, Pat::Tuple(pat) if pat.elems.get(at).is_some_and(is_ok_of)),
                ) {
                    self.result(value);
                }
            }
        }
        visit::visit_expr_match(self, choice);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if matches!(
            call.method.to_string().as_str(),
            "ok" | "map_err" | "is_ok" | "is_err" | "unwrap_err"
        ) {
            self.result(&call.receiver);
        }
        // A closure that takes the error.
        if let ("or_else" | "unwrap_or_else", Some(Expr::Closure(work))) =
            (call.method.to_string().as_str(), call.args.first())
        {
            if work.inputs.len() == 1 {
                let mut of = &*call.receiver;
                while let Expr::MethodCall(map) = of {
                    if map.method != "map" {
                        break;
                    }
                    of = &map.receiver;
                }
                self.result(of);
                if call.method == "or_else" {
                    self.result(&work.body);
                }
            }
        }
        // `p.strip_prefix(a).unwrap().display()`: here that is text.
        if let (Some(value), true) = (part(&call.receiver), of_paths(&call.method.to_string())) {
            self.again(value);
        }
        if let (Expr::MethodCall(cut), Some(given)) = (&*call.receiver, call.args.first()) {
            if cut.method == "strip_prefix" && cut.args.len() == 1 {
                // `p.strip_prefix(a).unwrap_or(p)`, `p.strip_prefix(a).map(Path::to_path_buf)`.
                let same = call.method == "unwrap_or"
                    && self.is_path(&cut.receiver)
                    && self.is_path(given);
                let owned = call.method == "map"
                    && matches!(given, Expr::Path(path) if path.path.segments.len() > 1
                        && path.path.segments.last().is_some_and(|name| name.ident == "to_path_buf"));
                if same || owned {
                    self.again(&call.receiver);
                }
            }
        }
        self.time(call);
        if call.method == "is_relative" && !self.crates.methods.contains("is_relative") {
            self.edits.before(range(call).start, "(!");
            self.edits.replace(range(&call.method), "is_absolute");
            self.edits.after(range(call).end, ")");
            count(&mut self.out.counts, RULE, 1);
        }
        // Of an `Option<PathBuf>`: here a `Path` is a value.
        let old = crate::rules::owner(&call.receiver).is_some_and(|name| {
            self.crates.all_have(&name, "PathBuf") && !self.crates.all_have(&name, "Vec")
        });
        let is = |word| self.kinds.is(&call.receiver, word);
        if call.method == "as_deref" && (old || is("PathBuf") && !is("Vec")) {
            let place = range(&call.method).start..range(call).end;
            self.edits.replace(place, "as_ref().map(|p| p.as_path())");
            count(&mut self.out.counts, RULE, 1);
        }
        if let (Some(only), 1) = (call.args.first(), call.args.len()) {
            // `Command::args` takes a slice here.
            if call.method == "args"
                && matches!(only, Expr::Array(_))
                && !self.crates.methods.contains("args")
            {
                self.edits.before(range(only).start, "&");
                count(&mut self.out.counts, RULE, 1);
            }
            let number = matches!(only, Expr::Lit(lit) if matches!(lit.lit, syn::Lit::Int(_)));
            if call.method == "get" && number && self.is_json(&call.receiver) {
                self.edits.replace(range(&call.method), "at");
                count(&mut self.out.counts, RULE, 1);
            }
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &crate::rules::arguments(call) {
            self.visit_expr(argument);
        }
    }
}
