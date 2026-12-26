//! R27, before `select!` changes: a future that `tokio::pin!` pins goes into the one
//! `select!` that borrows it, a timer is the time at which it ends, and a parameter that a
//! loop borrows is boxed, for `selects.rs` to go on from.

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, Pat, Stmt, Type, TypeParamBound};

use crate::behaviour::bare;
use crate::edits::Edits;
use crate::names::Crate;
use crate::rules::{arguments, count, range, whole_line, Rewritten};
use crate::selects::{ident, lent, Arms, Selects};

const RULE: &str = "R27 select";
const EARLY: &str = "a pinned future is dropped when its `select!` is over, and not at the end of \
                     the block";

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if !crate::futures::stands(crates) || !(text.contains("pin") || text.contains("select")) {
        return;
    }
    let mut unused = Edits::default();
    let mut ignored = Rewritten::default();
    let timers = text.contains("Sleep") && {
        let mut kept = Timers(false);
        kept.visit_file(file);
        kept.0
    };
    let mut pins = Pins {
        text,
        selects: Selects::new(text, file, crates, &mut unused, &mut ignored),
        params: Vec::new(),
        timers,
        edits,
        out,
    };
    pins.visit_file(file);
}

struct Pins<'a, 'b> {
    text: &'a str,
    selects: Selects<'b>,
    /// The parameters of the function whose own block is next.
    params: Vec<String>,
    /// Whether the file keeps a `Pin<Box<Sleep>>`.
    timers: bool,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

/// Whether a type is `Pin<Box<Sleep>>`.
fn is_timer(ty: &Type) -> bool {
    let text = ty.to_token_stream().to_string().replace(' ', "");
    let inner = |text: &str, name: &str| {
        let (head, rest) = text.split_once('<')?;
        let inner = rest.strip_suffix('>')?.to_string();
        (head.rsplit("::").next() == Some(name)).then_some(inner)
    };
    (inner(&text, "Pin").and_then(|text| inner(&text, "Box")))
        .is_some_and(|text| text == "Sleep" || text.ends_with("time::Sleep"))
}

struct Timers(bool);
impl<'ast> Visit<'ast> for Timers {
    fn visit_type(&mut self, ty: &'ast Type) {
        self.0 |= is_timer(ty);
        visit::visit_type(self, ty);
    }
}

/// The time at which `sleep(d)` or `sleep_until(t)` ends.
fn end_of(text: &str, value: &Expr) -> Option<String> {
    let Expr::Call(call) = bare(value) else {
        return None;
    };
    let Expr::Path(callee) = &*call.func else {
        return None;
    };
    let given = &text[range(call.args.first().filter(|_| call.args.len() == 1)?)];
    match callee.path.segments.last()?.ident.to_string().as_str() {
        "sleep" => Some(format!("tokio::time::after({given})")),
        "sleep_until" => Some(given.to_string()),
        _ => None,
    }
}

/// How often `name` stands in `tokens`, but for a field or a method.
fn times(tokens: TokenStream, name: &str) -> usize {
    let (mut dot, mut found) = (false, 0);
    for token in tokens {
        match &token {
            TokenTree::Ident(word) if !dot && word == name => found += 1,
            TokenTree::Group(group) => found += times(group.stream(), name),
            // `"{name}"`
            TokenTree::Literal(text) if text.to_string().contains(&format!("{{{name}")) => {
                found += 1;
            }
            _ => {}
        }
        dot = matches!(&token, TokenTree::Punct(mark) if mark.as_char() == '.');
    }
    found
}

/// What is done with a pinned name.
struct Uses<'a, 'b> {
    selects: &'a Selects<'b>,
    name: &'a str,
    /// `&mut name` as the work of a branch, and whether what follows may see it dropped.
    lent: Vec<(std::ops::Range<usize>, bool)>,
    /// The places of `name.as_mut().reset(t)` and of its `t`.
    resets: Vec<(std::ops::Range<usize>, std::ops::Range<usize>)>,
    /// Whether one is where it may run more than once.
    again: bool,
    inside: bool,
}

impl Uses<'_, '_> {
    fn repeated(&mut self, inside: impl FnOnce(&mut Self)) {
        let outer = std::mem::replace(&mut self.inside, true);
        inside(self);
        self.inside = outer;
    }
}

impl<'ast> Visit<'ast> for Uses<'_, '_> {
    fn visit_expr_loop(&mut self, each: &'ast syn::ExprLoop) {
        self.repeated(|uses| visit::visit_expr_loop(uses, each));
    }
    fn visit_expr_while(&mut self, each: &'ast syn::ExprWhile) {
        self.repeated(|uses| visit::visit_expr_while(uses, each));
    }
    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        self.repeated(|uses| visit::visit_expr_for_loop(uses, each));
    }
    // What is in these runs at another time.
    fn visit_expr_closure(&mut self, _: &'ast syn::ExprClosure) {}
    fn visit_expr_async(&mut self, _: &'ast syn::ExprAsync) {}
    fn visit_item(&mut self, _: &'ast syn::Item) {}

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if let (true, Expr::MethodCall(inner), [until]) = (
            call.method == "reset",
            &*call.receiver,
            call.args.iter().collect::<Vec<_>>().as_slice(),
        ) {
            if inner.method == "as_mut" && ident(&inner.receiver).as_deref() == Some(self.name) {
                self.resets.push((range(call), range(*until)));
            }
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let Some(found) = self.selects.branches(call) else {
            return;
        };
        let arms = call.parse_body::<Arms>().map(|arms| arms.0);
        let arms = arms.unwrap_or_default();
        let waits = arms
            .iter()
            .any(|arm| arm.to_token_stream().to_string().contains(". await"));
        for branch in &found.all {
            if lent(&branch.work).as_deref() == Some(self.name) {
                self.lent.push((range(&branch.work), waits));
                self.again |= self.inside;
            }
        }
        for arm in &arms {
            self.visit_block(arm);
        }
    }
}

impl Pins<'_, '_> {
    fn count(&mut self) {
        count(&mut self.out.counts, RULE, 1);
    }

    /// The name in `pin!(name);`, if `stmt` is that.
    fn pinned(&self, stmt: &Stmt) -> Option<String> {
        let call = match stmt {
            Stmt::Macro(stmt) => &stmt.mac,
            Stmt::Expr(Expr::Macro(expr), _) => &expr.mac,
            _ => return None,
        };
        let [value] = arguments(call).try_into().ok()?;
        ident(&value).filter(|_| self.selects.is(call, "pin"))
    }

    fn pin(&mut self, block: &syn::Block, at: usize, name: &str, params: &[String]) {
        let stmt = &block.stmts[at];
        let rest = &block.stmts[at + 1..];
        let mut uses = Uses {
            selects: &self.selects,
            name,
            lent: Vec::new(),
            resets: Vec::new(),
            again: false,
            inside: false,
        };
        for stmt in rest {
            uses.visit_stmt(stmt);
        }
        let all: usize = (rest.iter())
            .map(|stmt| times(stmt.to_token_stream(), name))
            .sum();
        let Uses {
            lent,
            resets,
            again,
            ..
        } = uses;
        if lent.is_empty() || lent.len() + resets.len() != all {
            return;
        }
        let made = block.stmts[..at].iter().rev().find_map(|stmt| match stmt {
            Stmt::Local(local) => match (&local.pat, &local.init) {
                (Pat::Ident(kept), Some(init)) if kept.ident == name => Some((kept, &*init.expr)),
                _ => None,
            },
            _ => None,
        });
        // These can be waited for again and again.
        let listens = made.is_some_and(|(_, made)| {
            matches!(made, Expr::MethodCall(call)
                if call.method == "cancelled" || call.method == "notified")
        });
        let line = whole_line(self.text, range(stmt));
        if let Some((kept, end)) =
            made.and_then(|(kept, made)| Some((kept, (made, end_of(self.text, made)?))))
        {
            let (made, end) = end;
            if kept.mutability.is_none() && !resets.is_empty() {
                self.edits.before(range(&kept.ident).start, "mut ");
            }
            self.edits.replace(range(made), end);
            self.edits.replace(line, "");
            for (place, _) in lent {
                self.edits
                    .replace(place, format!("tokio::time::sleep_until({name})"));
            }
            for (place, until) in resets {
                self.edits
                    .replace(place.start..until.start, format!("{name} = "));
                self.edits.replace(until.end..place.end, "");
            }
            self.count();
        } else if listens || !resets.is_empty() {
        } else if let ([(place, waits)], false) = (lent.as_slice(), again) {
            if *waits || rest.len() > 1 {
                let at = stmt.span().start().line;
                self.out.differ.push((at, EARLY.to_string()));
            }
            self.edits.replace(line, "");
            self.edits.replace(place.clone(), name);
            self.count();
        } else if let Some((_, made @ (Expr::Call(_) | Expr::MethodCall(_)))) = made {
            self.edits.before(range(made).start, "Box::pin(");
            self.edits.after(range(made).end, ")");
            self.edits.replace(line, "");
            self.count();
        } else if made.is_none() && params.iter().any(|param| param == name) {
            self.edits
                .replace(range(stmt), format!("let mut {name} = Box::pin({name});"));
            self.count();
        }
    }

    fn within(&mut self, signature: &syn::Signature, inside: impl FnOnce(&mut Self)) {
        self.params = (signature.inputs.iter())
            .filter_map(|input| match input {
                syn::FnArg::Typed(input) => match &*input.pat {
                    Pat::Ident(name) => Some(name.ident.to_string()),
                    _ => None,
                },
                syn::FnArg::Receiver(_) => None,
            })
            .collect();
        inside(self);
    }

    /// The branches of a `select!` run beside each other, so a future of the caller's that one
    /// waits for, and what it gives, are `Send`.
    fn sent(&mut self, signature: &syn::Signature, block: &syn::Block) {
        let mut works = Works(&self.selects, String::new());
        works.visit_block(block);
        let used: Vec<&str> = works.1.split_whitespace().collect();
        let mut wanted = Vec::new();
        for input in &signature.inputs {
            let syn::FnArg::Typed(input) = input else {
                continue;
            };
            let Pat::Ident(name) = &*input.pat else {
                continue;
            };
            if !used.contains(&name.ident.to_string().as_str()) {
                continue;
            }
            match &*input.ty {
                Type::ImplTrait(ty) => {
                    if let Some(output) = future(ty.bounds.iter()) {
                        wanted.extend(output);
                        if !is_sent(ty.bounds.iter()) {
                            self.edits.after(range(&ty.bounds).end, " + Send");
                            self.count();
                        }
                    }
                }
                Type::Path(ty) => {
                    let name = ty.path.get_ident().map(ToString::to_string);
                    let bounds = name.as_ref().map(|name| bounds(signature, name));
                    if let Some(output) = bounds.and_then(|bounds| future(bounds.into_iter())) {
                        wanted.extend(output);
                        wanted.extend(name);
                    }
                }
                _ => {}
            }
        }
        for param in signature.generics.type_params() {
            let name = param.ident.to_string();
            if !wanted.contains(&name) || is_sent(bounds(signature, &name).into_iter()) {
                continue;
            }
            if param.bounds.is_empty() {
                let sign = if param.colon_token.is_some() {
                    " "
                } else {
                    ": "
                };
                let end = param
                    .colon_token
                    .map_or(range(&param.ident).end, |it| range(&it).end);
                self.edits.after(end, format!("{sign}Send"));
            } else {
                self.edits.after(range(&param.bounds).end, " + Send");
            }
            self.count();
        }
    }
}

/// What the branches of each `select!` wait for.
struct Works<'a, 'b>(&'a Selects<'b>, String);

impl<'ast> Visit<'ast> for Works<'_, '_> {
    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for branch in (self.0.branches(call)).map_or_else(Vec::new, |found| found.all) {
            self.1.push(' ');
            self.1.push_str(&branch.work.to_token_stream().to_string());
        }
        for arm in call
            .parse_body::<Arms>()
            .map_or_else(|_| Vec::new(), |arms| arms.0)
        {
            self.visit_block(&arm);
        }
    }

    fn visit_item(&mut self, _: &'ast syn::Item) {}
}

/// The bounds of the type parameter `name`.
fn bounds<'s>(signature: &'s syn::Signature, name: &str) -> Vec<&'s TypeParamBound> {
    let own = signature
        .generics
        .type_params()
        .filter(|param| param.ident == name);
    let rules = signature.generics.where_clause.iter();
    let rules = rules
        .flat_map(|rules| &rules.predicates)
        .filter_map(|rule| match rule {
            syn::WherePredicate::Type(rule) => Some(rule),
            _ => None,
        })
        .filter(|rule| matches!(&rule.bounded_ty, Type::Path(ty) if ty.path.is_ident(name)));
    (own.flat_map(|param| &param.bounds))
        .chain(rules.flat_map(|rule| &rule.bounds))
        .collect()
}

fn is_sent<'s>(mut bounds: impl Iterator<Item = &'s TypeParamBound>) -> bool {
    bounds.any(|bound| {
        matches!(bound, TypeParamBound::Trait(bound)
            if bound.path.segments.last().is_some_and(|last| last.ident == "Send"))
    })
}

/// The name in `Future<Output = T>`, if one of `bounds` is a future.
fn future<'s>(mut bounds: impl Iterator<Item = &'s TypeParamBound>) -> Option<Option<String>> {
    bounds.find_map(|bound| {
        let TypeParamBound::Trait(bound) = bound else {
            return None;
        };
        let last = bound
            .path
            .segments
            .last()
            .filter(|last| last.ident == "Future")?;
        let syn::PathArguments::AngleBracketed(given) = &last.arguments else {
            return Some(None);
        };
        Some(given.args.iter().find_map(|given| match given {
            syn::GenericArgument::AssocType(given) => match &given.ty {
                Type::Path(ty) => ty.path.get_ident().map(ToString::to_string),
                _ => None,
            },
            _ => None,
        }))
    })
}

impl<'ast> Visit<'ast> for Pins<'_, '_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.sent(&item.sig, &item.block);
        self.within(&item.sig, |pins| visit::visit_item_fn(pins, item));
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.sent(&item.sig, &item.block);
        self.within(&item.sig, |pins| visit::visit_impl_item_fn(pins, item));
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        let params = std::mem::take(&mut self.params);
        for (at, stmt) in block.stmts.iter().enumerate() {
            if let Some(name) = self.pinned(stmt) {
                self.pin(block, at, &name, &params);
            }
        }
        visit::visit_block(self, block);
    }

    fn visit_type(&mut self, ty: &'ast Type) {
        if self.timers && is_timer(ty) {
            self.edits.replace(range(ty), "tokio::time::Instant");
            self.count();
        } else {
            visit::visit_type(self, ty);
        }
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        let made = call.func.to_token_stream().to_string() == "Box :: pin";
        let end = (call.args.first()).and_then(|made| end_of(self.text, made));
        match end.filter(|_| made && self.timers) {
            Some(end) => {
                self.edits.replace(range(call), end);
                self.count();
            }
            None => visit::visit_expr_call(self, call),
        }
    }

    fn visit_expr_await(&mut self, wait: &'ast syn::ExprAwait) {
        // `timer.as_mut().await`
        if let (true, Expr::MethodCall(call)) = (self.timers, &*wait.base) {
            if let (true, Some(name)) = (call.method == "as_mut", ident(&call.receiver)) {
                self.edits
                    .replace(range(call), format!("tokio::time::sleep_until(*{name})"));
                self.count();
                return;
            }
        }
        visit::visit_expr_await(self, wait);
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    fn new(body: &str) -> String {
        let mut crates = Crate::default();
        crates.standing.insert("tokio".into());
        crates.crates.insert("tokio".into(), "tokio".into());
        let file = syn::parse_file(body).expect("Rust");
        let mut edits = crate::edits::Edits::default();
        let mut out = crate::rules::Rewritten::default();
        super::rewrite(body, &file, &crates, &mut edits, &mut out);
        edits.apply(body).expect("edits")
    }

    #[test]
    fn a_future_goes_into_its_one_select() {
        let made = new("async fn f<F: Future>(work: F) {\n    tokio::pin!(work);\n    tokio::select! {\n        _ = &mut work => {}\n        _ = g() => {}\n    }\n}\n");
        assert_eq!(made, "async fn f<F: Future + Send>(work: F) {\n    tokio::select! {\n        _ = work => {}\n        _ = g() => {}\n    }\n}\n");
        let twice = "async fn f<F: Future>(work: F) {\n    tokio::pin!(work);\n    loop {\n    tokio::select! {\n        _ = &mut work => {}\n        _ = g() => {}\n    }\n    }\n}\n";
        assert!(new(twice).contains("let mut work = Box::pin(work);"));
        let other =
            "async fn f<F: Future>(work: F) {\n    tokio::pin!(work);\n    h(work.as_mut());\n}\n";
        assert_eq!(new(other), other);
    }

    #[test]
    fn a_timer_is_the_time_at_which_it_ends() {
        let made = new("async fn f(d: Duration) {\n    let nap = tokio::time::sleep(d);\n    tokio::pin!(nap);\n    loop {\n        tokio::select! {\n            _ = &mut nap => nap.as_mut().reset(Instant::now() + d),\n            _ = g() => {}\n        }\n    }\n}\n");
        assert_eq!(made, "async fn f(d: Duration) {\n    let mut nap = tokio::time::after(d);\n    loop {\n        tokio::select! {\n            _ = tokio::time::sleep_until(nap) => nap = Instant::now() + d,\n            _ = g() => {}\n        }\n    }\n}\n");
        let made = new("async fn f(end: &mut Option<Pin<Box<tokio::time::Sleep>>>) {\n    match end {\n        Some(end) => end.as_mut().await,\n        None => {}\n    }\n}\nfn g(d: Duration) -> Option<Pin<Box<Sleep>>> {\n    Some(Box::pin(tokio::time::sleep(d)))\n}\n");
        assert_eq!(made, "async fn f(end: &mut Option<tokio::time::Instant>) {\n    match end {\n        Some(end) => tokio::time::sleep_until(*end).await,\n        None => {}\n    }\n}\nfn g(d: Duration) -> Option<tokio::time::Instant> {\n    Some(tokio::time::after(d))\n}\n");
    }
}
