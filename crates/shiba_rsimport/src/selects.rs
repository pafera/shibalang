//! R27: `tokio::select!` as a `match` on `tokio::select2` and its like, and a future that
//! is pinned across it as a task of `tokio::task_scope`. What this writes has `async`
//! blocks and `.await` for R26 to go on from.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ops::Range;

use quote::ToTokens;
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, Pat, Stmt, Token};

use crate::behaviour::bare;
use crate::bound::{self, Bound, Whose};
use crate::edits::Edits;
use crate::names::Crate;
use crate::rules::{arguments, count, range, whole_line, Rewritten};

const RULE: &str = "R27 select";
const SELECT: &str =
    "`select!` makes what a branch is given when that branch first runs, and not at \
                      all where its `if` is false; a lock taken there is held while the branch runs";
/// The scope's name.
const TASKS: &str = "kept_tasks";

/// `pattern = work, if when => body`
pub struct Branch {
    pattern: Pat,
    pub work: Expr,
    when: Option<Expr>,
    arrow: Token![=>],
    /// Where a comma is missing, for another arm to follow.
    open: Option<usize>,
}

pub struct Branches {
    /// The `biased;` before them.
    biased: Option<Range<usize>>,
    pub all: Vec<Branch>,
}

mod word {
    syn::custom_keyword!(biased);
}

impl Parse for Branches {
    fn parse(input: ParseStream<'_>) -> syn::Result<Branches> {
        let mut all = Vec::new();
        let biased = if input.peek(word::biased) && input.peek2(Token![;]) {
            let word = input.parse::<word::biased>()?;
            let mark = input.parse::<Token![;]>()?;
            Some(range(&word).start..range(&mark).end)
        } else {
            None
        };
        while !input.is_empty() {
            let pattern = input.call(Pat::parse_multi_with_leading_vert)?;
            input.parse::<Token![=]>()?;
            let work = input.parse()?;
            let mut when = None;
            if input.parse::<Option<Token![,]>>()?.is_some() {
                input.parse::<Token![if]>()?;
                when = Some(input.parse()?);
            }
            let arrow = input.parse()?;
            let mut open = None;
            if input.peek(syn::token::Brace) {
                input.parse::<syn::Block>()?;
            } else {
                open = Some(range(&input.parse::<Expr>()?).end);
            }
            if input.parse::<Option<Token![,]>>()?.is_some() {
                open = None;
            }
            all.push(Branch {
                pattern,
                work,
                when,
                arrow,
                open,
            });
        }
        Ok(Branches { biased, all })
    }
}

/// Whether `call` is one this rule wrote.
pub fn is_task(call: &syn::ExprMethodCall) -> bool {
    call.method == "task"
        && matches!(&*call.receiver, Expr::Path(path) if path.path.is_ident(TASKS))
}

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if !crate::futures::stands(crates) {
        return;
    }
    let mut selects = Selects::new(text, file, crates, edits, out);
    selects.visit_file(file);
    let unsure = selects.unsure.take();
    out.differ
        .extend(unsure.into_iter().map(|(at, _, text)| (at, text)));
}

pub struct Selects<'a> {
    text: &'a str,
    crates: &'a Crate,
    /// What the names of the file are.
    bound: Bound<'a>,
    /// The names that were left since the file has two of them: line, name and what to say.
    pub unsure: RefCell<BTreeSet<(usize, String, String)>>,
    /// The futures of this function that are tasks of a scope.
    kept: BTreeSet<String>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

pub fn ident(expr: &Expr) -> Option<String> {
    match bare(expr) {
        Expr::Path(path) => path.path.get_ident().map(ToString::to_string),
        _ => None,
    }
}

/// The name in `&mut name`.
pub fn lent(expr: &Expr) -> Option<String> {
    match bare(expr) {
        Expr::Reference(lent) if lent.mutability.is_some() => ident(&lent.expr),
        _ => None,
    }
}

/// Whether `pattern` takes every value, as far as it shows.
fn takes_all(pattern: &Pat) -> bool {
    match pattern {
        Pat::Wild(_) | Pat::Rest(_) => true,
        Pat::Ident(name) => name.subpat.is_none() && !is_constant(name),
        Pat::Tuple(tuple) => tuple.elems.iter().all(takes_all),
        Pat::Paren(inner) => takes_all(&inner.pat),
        Pat::Reference(inner) => takes_all(&inner.pat),
        _ => false,
    }
}

/// `None` and `MAX` look like names.
fn is_constant(name: &syn::PatIdent) -> bool {
    name.ident.to_string().starts_with(char::is_uppercase)
}

/// `pattern` with `_` for each name. `None` if that is not simple.
fn nameless(text: &str, pattern: &Pat) -> Option<String> {
    struct Names {
        places: Vec<Range<usize>>,
        hard: bool,
    }
    impl<'ast> Visit<'ast> for Names {
        fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
            if name.subpat.is_some() {
                self.hard = true;
            } else if !is_constant(name) {
                self.places.push(range(name));
            }
        }
        fn visit_field_pat(&mut self, field: &'ast syn::FieldPat) {
            self.hard |= field.colon_token.is_none();
            visit::visit_field_pat(self, field);
        }
    }
    let mut names = Names {
        places: Vec::new(),
        hard: false,
    };
    names.visit_pat(pattern);
    let whole = range(pattern);
    let mut edits = Edits::default();
    for place in names.places {
        edits.replace(place.start - whole.start..place.end - whole.start, "_");
    }
    edits.apply(&text[whole]).filter(|_| !names.hard)
}

/// The same of a macro's tokens.
fn exits(tokens: proc_macro2::TokenStream) -> bool {
    use proc_macro2::TokenTree;
    tokens.into_iter().any(|token| match token {
        TokenTree::Group(group) => exits(group.stream()),
        TokenTree::Punct(mark) => mark.as_char() == '?',
        TokenTree::Ident(word) => ["await", "return", "break", "continue"]
            .iter()
            .any(|exit| word == exit),
        TokenTree::Literal(_) => false,
    })
}

/// Whether `expr` may leave the function around it, or waits itself.
fn leaves(expr: &Expr) -> bool {
    struct Leaves(bool);
    impl<'ast> Visit<'ast> for Leaves {
        fn visit_expr_try(&mut self, _: &'ast syn::ExprTry) {
            self.0 = true;
        }
        fn visit_expr_await(&mut self, _: &'ast syn::ExprAwait) {
            self.0 = true;
        }
        fn visit_expr_return(&mut self, _: &'ast syn::ExprReturn) {
            self.0 = true;
        }
        fn visit_expr_break(&mut self, _: &'ast syn::ExprBreak) {
            self.0 = true;
        }
        fn visit_expr_continue(&mut self, _: &'ast syn::ExprContinue) {
            self.0 = true;
        }
        fn visit_expr_async(&mut self, _: &'ast syn::ExprAsync) {}
        fn visit_expr_closure(&mut self, _: &'ast syn::ExprClosure) {}
        fn visit_macro(&mut self, call: &'ast syn::Macro) {
            self.0 |= exits(call.tokens.clone());
        }
    }
    let mut found = Leaves(false);
    found.visit_expr(expr);
    found.0
}

impl<'a> Selects<'a> {
    pub fn new(
        text: &'a str,
        file: &syn::File,
        crates: &'a Crate,
        edits: &'a mut Edits,
        out: &'a mut Rewritten,
    ) -> Selects<'a> {
        Selects {
            text,
            crates,
            bound: Bound::new(file, crates),
            unsure: RefCell::default(),
            kept: BTreeSet::new(),
            edits,
            out,
        }
    }
}

impl Selects<'_> {
    /// Whether `call` is tokio's macro of that name.
    pub fn is(&self, call: &syn::Macro, name: &str) -> bool {
        call.path.segments.len() < 3 && self.known(&call.path, name, bound::MACRO)
    }

    /// Whether `path` is that function or type of tokio's.
    pub fn names(&self, path: &syn::Path, name: &str) -> bool {
        self.known(path, name, bound::VALUE | bound::TYPE)
    }

    /// Only where nothing else in the file has the name; else it is left, and told.
    fn known(&self, path: &syn::Path, name: &str, space: u8) -> bool {
        let parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        let at = path.span();
        let whose = |local: &str, space| self.bound.whose(local, space, at.byte_range().start);
        let whose = match parts.as_slice() {
            [only] => match whose(only, space) {
                Whose::Tokio(there) if there != name => Whose::Other,
                Whose::Unsure if only != name => Whose::Other,
                whose => whose,
            },
            [head, .., last] if last == name => match whose(head, bound::TYPE) {
                Whose::Other if self.crates.package(head) != Some("tokio") => Whose::Other,
                Whose::Other if self.bound.is_other(head, bound::TYPE) => Whose::Unsure,
                Whose::Other => Whose::Tokio(name),
                whose => whose,
            },
            _ => Whose::Other,
        };
        if whose == Whose::Unsure {
            let first = &parts[0];
            let text = format!(
                "the file has more than one `{first}`, so this one was not taken for tokio's: \
                 if it is, write its whole path"
            );
            let one = (at.start().line, name.to_string(), text);
            self.unsure.borrow_mut().insert(one);
        }
        matches!(whose, Whose::Tokio(_))
    }

    /// The branches of a `select!` that this rule can write.
    pub fn branches(&self, call: &syn::Macro) -> Option<Branches> {
        if !self.is(call, "select") || !matches!(call.delimiter, syn::MacroDelimiter::Brace(_)) {
            return None;
        }
        // An `else` does not parse.
        let found: Branches = call.parse_body().ok()?;
        let simple = |branch: &Branch| {
            !leaves(&branch.work)
                && !branch.when.as_ref().is_some_and(leaves)
                && (takes_all(&branch.pattern) || nameless(self.text, &branch.pattern).is_some())
        };
        let some = (2..=6).contains(&found.all.len());
        (some && found.all.iter().all(simple)).then_some(found)
    }

    fn select(&mut self, call: &syn::Macro) {
        let Some(Branches { biased, all }) = self.branches(call) else {
            return;
        };
        let text = self.text;
        let of = all.len();
        let mut works = Vec::new();
        let mut partial = false;
        for (branch, letter) in all.iter().zip('A'..) {
            let work = &text[range(&branch.work)];
            let work = match &branch.work {
                Expr::Path(_) | Expr::Call(_) | Expr::MethodCall(_) | Expr::Field(_) => {
                    format!("{work}.await")
                }
                Expr::Paren(_) | Expr::Async(_) | Expr::Macro(_) => format!("{work}.await"),
                _ => format!("({work}).await"),
            };
            let mut made = if takes_all(&branch.pattern) {
                format!("Some({work})")
            } else {
                partial = true;
                let pattern = nameless(text, &branch.pattern).unwrap_or_default();
                format!("match {work} {{ value @ ({pattern}) => Some(value), _ => None }}")
            };
            if let Some(when) = &branch.when {
                made = format!("if {} {{ {made} }} else {{ None }}", &text[range(when)]);
            }
            works.push(format!("async {{ {made} }}"));
            let pattern = range(&branch.pattern);
            self.edits
                .before(pattern.start, format!("tokio::Select{of}::{letter}("));
            let arrow = range(&branch.arrow).start;
            self.edits.replace(pattern.end..arrow, ") ");
        }
        let braces = call.delimiter.span();
        let start = range(&call.path).start;
        self.edits.replace(
            start..braces.open().byte_range().start,
            match biased {
                None => format!("match tokio::select{of}({}) ", works.join(", ")),
                Some(_) => format!(
                    "match tokio::biased(|| tokio::select{of}({})) ",
                    works.join(", ")
                ),
            },
        );
        if let Some(place) = biased {
            self.edits.replace(whole_line(text, place), "");
        }
        if partial {
            // A branch whose pattern does not fit is out.
            if let Some(end) = all.last().and_then(|last| last.open) {
                self.edits.after(end, ",");
            }
            self.edits
                .before(braces.close().byte_range().start, "_ => unreachable!(),\n");
        }
        self.out
            .differ
            .push((call.path.span().start().line, SELECT.to_string()));
        count(&mut self.out.counts, RULE, 1);
    }

    /// Put the futures of `block` that a `select!` borrows into a scope.
    fn scope(&mut self, signature: &syn::Signature, block: &syn::Block) {
        let mut lends = Lends {
            selects: self,
            names: BTreeSet::new(),
        };
        lends.visit_block(block);
        let names = lends.names;
        let mut first = None;
        for stmt in &block.stmts {
            let Stmt::Local(local) = stmt else {
                continue;
            };
            let (pattern, whole) = match &local.pat {
                Pat::Type(typed) => (&*typed.pat, range(typed)),
                other => (other, range(other)),
            };
            let (Pat::Ident(name), Some(init)) = (pattern, &local.init) else {
                continue;
            };
            let text = name.ident.to_string();
            if !names.contains(&text) || !is_future(&init.expr) {
                continue;
            }
            first.get_or_insert(range(stmt).start);
            self.edits.replace(whole, format!("mut {text}"));
            self.task(&init.expr);
            self.kept.insert(text);
        }
        let (Some(first), Some(last)) = (first, block.stmts.last()) else {
            return;
        };
        let output = match &signature.output {
            syn::ReturnType::Default => String::new(),
            syn::ReturnType::Type(_, ty) => format!(" -> {}", &self.text[range(ty)]),
        };
        self.edits
            .before(first, format!("tokio::task_scope(|{TASKS}|{output} {{\n"));
        self.edits.after(range(last).end, "\n})");
        count(&mut self.out.counts, RULE, 1);
    }

    /// `Box::pin(work)` or `work` as a task.
    fn task(&mut self, made: &Expr) {
        let whole = range(made);
        let start = format!("{TASKS}.task(");
        if let Some(work) = boxed(made) {
            self.edits.replace(whole.start..range(work).start, start);
        } else {
            self.edits.before(whole.start, start);
            self.edits.after(whole.end, ")");
        }
    }

    fn function(&mut self, signature: &syn::Signature, block: &syn::Block) {
        let kept = std::mem::take(&mut self.kept);
        let opaque = signature
            .output
            .to_token_stream()
            .to_string()
            .contains("impl ");
        if !opaque {
            self.scope(signature, block);
        }
        self.visit_block(block);
        self.kept = kept;
    }
}

/// `work` of `Box::pin(work)`.
fn boxed(made: &Expr) -> Option<&Expr> {
    let Expr::Call(call) = bare(made) else {
        return None;
    };
    let pins = call.func.to_token_stream().to_string() == "Box :: pin";
    call.args.first().filter(|_| pins && call.args.len() == 1)
}

fn is_future(made: &Expr) -> bool {
    boxed(made).is_some() || matches!(bare(made), Expr::Async(_))
}

/// The names lent to a branch of a `select!`, unless something else is done with one.
struct Lends<'a, 'b> {
    selects: &'a Selects<'b>,
    names: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for Lends<'_, '_> {
    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for branch in (self.selects.branches(call)).map_or_else(Vec::new, |found| found.all) {
            self.names.extend(lent(&branch.work));
        }
    }

    fn visit_item(&mut self, _: &'ast syn::Item) {}
    fn visit_expr_closure(&mut self, _: &'ast syn::ExprClosure) {}
    fn visit_expr_async(&mut self, _: &'ast syn::ExprAsync) {}
}

/// The assignments in the arms of a `select!`.
pub struct Arms(pub Vec<syn::Block>);

impl Parse for Arms {
    fn parse(input: ParseStream<'_>) -> syn::Result<Arms> {
        let mut all = Vec::new();
        while !input.is_empty() {
            while input.parse::<Option<Token![=>]>>()?.is_none() {
                input.parse::<proc_macro2::TokenTree>()?;
            }
            if input.peek(syn::token::Brace) {
                all.push(input.parse()?);
            } else {
                let expr: Expr = input.parse()?;
                all.push(syn::parse_quote!({ #expr }));
            }
            input.parse::<Option<Token![,]>>()?;
        }
        Ok(Arms(all))
    }
}

impl<'ast> Visit<'ast> for Selects<'_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.function(&item.sig, &item.block);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.function(&item.sig, &item.block);
    }

    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        let call = match stmt {
            Stmt::Macro(stmt) => Some(&stmt.mac),
            Stmt::Expr(Expr::Macro(expr), _) => Some(&expr.mac),
            _ => None,
        };
        if let Some(call) = call.filter(|call| self.is(call, "pin")) {
            if let [value] = arguments(call).as_slice() {
                if ident(value).is_some_and(|name| self.kept.contains(&name)) {
                    self.edits.replace(whole_line(self.text, range(stmt)), "");
                    return;
                }
            }
        }
        visit::visit_stmt(self, stmt);
    }

    fn visit_expr_assign(&mut self, set: &'ast syn::ExprAssign) {
        if ident(&set.left).is_some_and(|name| self.kept.contains(&name)) && is_future(&set.right) {
            self.task(&set.right);
        }
        visit::visit_expr_assign(self, set);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        if self.branches(call).is_some() {
            self.select(call);
            // The futures move, so only the arms can have edits.
            let arms = call.parse_body::<Arms>().map(|arms| arms.0);
            for block in &arms.unwrap_or_default() {
                for stmt in &block.stmts {
                    self.assigned(stmt);
                }
            }
        }
    }
}

impl Selects<'_> {
    /// The tasks an arm starts. A `select!` there is for the second pass.
    fn assigned(&mut self, stmt: &Stmt) {
        struct Sets<'a, 'b>(&'a mut Selects<'b>);
        impl<'ast> Visit<'ast> for Sets<'_, '_> {
            fn visit_expr_assign(&mut self, set: &'ast syn::ExprAssign) {
                let kept = ident(&set.left).is_some_and(|name| self.0.kept.contains(&name));
                if kept && is_future(&set.right) {
                    self.0.task(&set.right);
                }
                visit::visit_expr_assign(self, set);
            }
        }
        Sets(self).visit_stmt(stmt);
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;
    use crate::rules::rewrite_in;
    use crate::scopes::{Calls, Here};

    fn new(text: &str) -> String {
        let mut crates = Crate::default();
        crates.crates.insert("tokio".into(), "tokio".into());
        crates.standing.insert("tokio".into());
        let file = syn::parse_file(text).expect("Rust");
        crates.add(&file, text.parse().expect("tokens"));
        crates.asyncs.add(&file);
        // What the texts call.
        let own =
            syn::parse_file("async fn c() {}\nasync fn g() {}\nasync fn h() {}\nasync fn k() {}")
                .expect("Rust");
        let at = (0, Vec::new());
        let mut calls = Calls::default();
        calls.add(&own.items, &at);
        calls.add(&file.items, &at);
        calls.outer(["tokio".to_string()].into_iter());
        rewrite_in(text, &crates, &Here::new(&calls, at), "app")
            .expect("Rust")
            .expect("rewritten")
            .text
    }

    #[test]
    fn a_select_becomes_a_match() {
        for (old, wanted) in [
            (
                "async fn f(a: A) {\n    tokio::select! {\n        // why\n        _ = a.b(1) => {}\n        x = c() => g(x).await,\n    }\n}\n",
                "use tokio::WaitTask;\nfn f(a: A) {\n    match tokio::select2(|| { Some(a.b(1).wait_task()) }, || { Some(c()) }) {\n        // why\n        tokio::Select2::A(_) => {}\n        tokio::Select2::B(x) => g(x),\n    }\n}\n",
            ),
            (
                "use tokio::select;\nasync fn f(rx: &mut R) {\n    let v = select! {\n        Some((a, B)) = rx.recv(), if a > 1 => a,\n        _ = &mut t => 2,\n    };\n}\n",
                "use tokio::select;\nfn f(rx: &mut R) {\n    let v = match tokio::select2(|| { if a > 1 { match rx.recv() { value @ (Some((_, B))) => Some(value), _ => None } } else { None } }, || { Some((&mut t).wait_task()) }) {\n        tokio::Select2::A(Some((a, B))) => a,\n        tokio::Select2::B(_) => 2,\n    _ => unreachable!(),\n};\n}\n",
            ),
            (
                "async fn f() {\n    tokio::select! {\n        biased;\n        _ = c() => {}\n        _ = g() => {}\n    }\n}\n",
                "fn f() {\n    match tokio::biased(|| tokio::select2(|| { Some(c()) }, || { Some(g()) })) {\n        tokio::Select2::A(_) => {}\n        tokio::Select2::B(_) => {}\n    }\n}\n",
            ),
        ] {
            assert_eq!(new(old), wanted);
        }
    }

    #[test]
    fn a_future_pinned_outside_is_a_task_of_a_scope() {
        let old = "async fn f(&self) -> String {\n    let a = g();\n    let w = async {\n        h().await\n    };\n    tokio::pin!(w);\n    let mut c: T = Box::pin(std::future::pending());\n    loop {\n        tokio::select! {\n            x = &mut w => return x,\n            y = &mut c, if a => {\n                c = Box::pin(k(y, n()));\n            }\n        }\n    }\n}\n";
        let wanted = "fn f(&self) -> String {\n    let a = || g();\n    tokio::task_scope(|kept_tasks| -> String {\nlet mut w = kept_tasks.task(|| {\n        h()\n    });\n    let mut c = kept_tasks.task(move || tokio::pending());\n    loop {\n        match tokio::select2(|| { Some((&mut w).wait_task()) }, || { if a { Some((&mut c).wait_task()) } else { None } }) {\n            tokio::Select2::A(x) => return x,\n            tokio::Select2::B(y) => {\n                c = kept_tasks.task({ let (a0, a1) = (y, n()); move || k(a0, a1) });\n            }\n        }\n    }\n})\n}\n";
        assert_eq!(
            new(&format!("impl S {{\n{old}}}\n")),
            format!("impl S {{\n{wanted}}}\n")
        );
    }

    #[test]
    fn a_last_arm_without_a_comma_gets_one() {
        let out =
            new("fn f() {\n    let v = tokio::select! { Some(x) = b() => x, x = a() => x };\n}\n");
        assert!(out.contains("B(x) => x, _ => unreachable!(),"), "{out}");
    }

    #[test]
    fn what_the_package_does_not_do_stays() {
        for body in [
            "tokio::select! { Some(x) = a() => {} else => {} }",
            "tokio::select! { x = a(b()?) => {} _ = c() => {} }",
            "futures::select! { x = a() => {} _ = c() => {} }",
            "tokio::select! { P { x } = a() => {} _ = c() => {} }",
            "tokio::select! { x = a(m!(\"{}\", b()?)) => {} _ = c() => {} }",
        ] {
            let out = new(&format!("fn f() {{\n    {body}\n}}\n"));
            assert!(out.contains(body), "{out}");
        }
    }
}
