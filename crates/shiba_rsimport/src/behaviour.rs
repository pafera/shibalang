//! Code that may compile and then behave differently (docs/design/importer.md §7).

use std::collections::{BTreeMap, BTreeSet};

use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use crate::names::Crate;
use crate::scopes::{Called, Here, Ty};
use crate::{deps, futures, tree};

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
    /// The methods with `&mut self`.
    mutable: BTreeSet<String>,
}

impl Asyncs {
    pub fn add(&mut self, file: &syn::File) {
        self.visit_file(file);
    }

    /// Whether every method `name` is `async`, and there is one.
    pub fn method(&self, name: &str) -> bool {
        self.methods.get(name) == Some(&true)
    }

    /// Whether every function or every method `name` is `async`.
    pub fn any(&self, name: &str) -> bool {
        self.method(name) || self.free.get(name) == Some(&true)
    }

    pub fn mutable(&self, name: &str) -> bool {
        self.mutable.contains(name)
    }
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
        if let Some(syn::FnArg::Receiver(own)) = signature.inputs.first() {
            if matches!(own.kind, syn::ReceiverKind::Reference(_, _, Some(_))) {
                self.mutable.insert(signature.ident.to_string());
            }
        }
        visit::visit_signature(self, signature);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        note(&mut self.methods, &item.sig);
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        note(&mut self.methods, &item.sig);
        visit::visit_trait_item_fn(self, item);
    }
}

pub const HASHED: &str =
    "`HashMap` and `HashSet` iterate in the order of insertion, not a random one";
const CATCH: &str = "`catch_unwind` catches only with `panic = \"unwind\"` in the profile";
const LATER: &str = "`.await` on a value, not a call: the work ran where the value was made, and \
                     nothing waits here";
pub const EARLY: &str =
    "an `async fn` called without `.await` runs here, to its end, not when it is \
                     awaited";
const MAYBE: &str =
    "if this is the project's `async` function, it runs here, to its end, not when it \
                     is awaited";
const TAIL: &str = "the value a block ends with holds a lock or a borrow, which is let go before \
                    the block's locals, not after";
const KEPT: &str =
    "a `thread_local!` value of the main thread is not dropped when the program ends";
const SCRUTINEE: &str = "the lock or borrow in this `if let` is held through the `else`";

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
        locals: BTreeSet::new(),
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
    /// The names that the function binds.
    locals: BTreeSet<String>,
    found: Found,
    extensions: Extensions,
}

impl Finder<'_> {
    fn say(&mut self, at: &impl Spanned, text: &str) {
        self.found.push((at.span().start().line, text.to_string()));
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

    /// Say that the work of `call` runs early, if it is `async` and does.
    fn check(&mut self, called: &Called, name: &syn::Ident, call: &impl Spanned, own: bool) {
        let text = match called {
            Called::Own(function) if function.waits == Some(true) => EARLY,
            Called::Unknown if self.crates.asyncs.any(&name.to_string()) => MAYBE,
            _ => return,
        };
        if self.early(call, own && text == EARLY) {
            self.say(name, text);
        }
    }

    fn function(&mut self, inside: impl FnOnce(&mut Self)) {
        let locals = std::mem::take(&mut self.locals);
        inside(self);
        self.locals = locals;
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

/// Whether `expr` makes a guard and lets it go at its own end.
fn guards(expr: &syn::Expr) -> bool {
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

/// Whether dropping a `ty` can do more than free memory, as far as names tell.
fn may_act(ty: &syn::Type) -> bool {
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
    let mut words = BTreeSet::new();
    crate::names::words(quote::ToTokens::to_token_stream(ty), &mut words);
    let number = |word: &str| {
        word.strip_prefix(['i', 'u'])
            .is_some_and(|bits| bits.parse::<u8>().is_ok())
    };
    (words.iter()).any(|word| !QUIET.contains(&word.as_str()) && !number(word))
}

impl<'ast> Visit<'ast> for Finder<'_> {
    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for local in crate::locals::of(call).unwrap_or_default() {
            if may_act(&local.ty) {
                self.say(&local.name, KEPT);
            }
        }
        visit::visit_macro(self, call);
    }

    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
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
                let local = path.path.get_ident().is_some_and(|name| {
                    path.qself.is_none() && self.locals.contains(&name.to_string())
                });
                if !local {
                    let called = self.here.called(path.qself.as_ref(), &path.path);
                    self.check(&called, &last.ident, call, true);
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
        let own = matches!(&*call.receiver, syn::Expr::Path(path) if path.path.is_ident("self"));
        let of = match &self.here.owner {
            Some(owner) if own => Ty::Own(owner.clone()),
            _ => Ty::Unknown,
        };
        match self.here.method(&of, &name) {
            // `tx.send(..)` may be another type's.
            Called::Unknown if self.crates.asyncs.method(&name) && self.early(call, false) => {
                let sure = !own && name.contains('_');
                self.say(&call.method, if sure { EARLY } else { MAYBE });
            }
            Called::Unknown => {}
            called => self.check(&called, &call.method, call, true),
        }
        visit::visit_expr_method_call(self, call);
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
        self.function(|finder| visit::visit_item_fn(finder, item));
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.function(|finder| visit::visit_impl_item_fn(finder, item));
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        self.function(|finder| visit::visit_trait_item_fn(finder, item));
    }

    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        self.locals.insert(name.ident.to_string());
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
            if locals && guards(tail) {
                self.say(tail, TAIL);
            }
        }
        self.within(|finder| visit::visit_block(finder, block));
        self.here.blocks.pop();
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        // The value does not see the name.
        if let Some(init) = &local.init {
            self.visit_local_init(init);
        }
        self.visit_pat(&local.pat);
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        self.within(|finder| visit::visit_expr_closure(finder, closure));
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.within(|finder| visit::visit_arm(finder, arm));
    }

    fn visit_expr_while(&mut self, each: &'ast syn::ExprWhile) {
        self.within(|finder| visit::visit_expr_while(finder, each));
    }

    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        self.within(|finder| visit::visit_expr_for_loop(finder, each));
    }

    fn visit_expr_if(&mut self, branch: &'ast syn::ExprIf) {
        if let (syn::Expr::Let(head), true, true) = (
            &*branch.cond,
            self.edition >= 2024,
            branch.else_branch.is_some(),
        ) {
            if guards(&head.expr) {
                self.say(branch, SCRUTINEE);
            }
        }
        self.within(|finder| visit::visit_expr_if(finder, branch));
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
        let own = self.here.own_type(&item.self_ty);
        let outer = std::mem::replace(&mut self.here.owner, own);
        visit::visit_item_impl(self, item);
        self.here.owner = outer;
    }

    fn visit_ident(&mut self, name: &'ast syn::Ident) {
        if (name == "HashMap" || name == "HashSet")
            && !self.found.iter().any(|(_, text)| text == HASHED)
        {
            self.say(name, HASHED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{find, EARLY, LATER};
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
