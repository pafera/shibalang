//! Code that may compile and then behave differently (docs/design/importer.md §7).

use std::collections::{BTreeMap, BTreeSet};

use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use crate::names::Crate;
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
    /// Both, by the name of the type, trait or module they are in.
    owned: BTreeMap<(String, String), bool>,
    /// How many types, traits, modules and aliases have each name.
    owners: BTreeMap<String, usize>,
    /// The methods with `&mut self`.
    mutable: BTreeSet<String>,
}

impl Asyncs {
    /// Add the file of the module `name`.
    pub fn add(&mut self, file: &syn::File, name: &str) {
        let owner = name.to_string();
        Adding { all: self, owner }.visit_file(file);
    }

    /// Whether every function `name` is `async`, if there is one.
    pub fn free(&self, name: &str) -> Option<bool> {
        self.free.get(name).copied()
    }

    /// Whether every method `name` is `async`, if there is one.
    pub fn methods(&self, name: &str) -> Option<bool> {
        self.methods.get(name).copied()
    }

    /// Whether `owner::name` is `async`, if the project has one and only one `owner`.
    pub fn owned(&self, owner: &str, name: &str) -> Option<bool> {
        if self.owners.get(owner) != Some(&1) {
            return None;
        }
        let key = (owner.to_string(), name.to_string());
        self.owned.get(&key).copied()
    }

    /// Whether every method `name` is `async`.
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

/// Whether `first` is where a path into the standard library starts.
pub fn is_std(first: &str, crates: &Crate) -> bool {
    matches!(first, "std" | "core" | "alloc") && !crates.defined.contains(first)
}

/// Whether `path` names an `async fn` of the project.
fn named_async(
    path: &syn::Path,
    crates: &Crate,
    asyncs: &Asyncs,
    local: impl Fn(&str) -> bool,
) -> bool {
    let names: Vec<String> = path
        .segments
        .iter()
        .map(|step| step.ident.to_string())
        .collect();
    match names.as_slice() {
        [first, _, ..] if is_std(first, crates) => false,
        [name] => !local(name) && asyncs.free.get(name) == Some(&true),
        // Not `TcpListener::bind`.
        [.., owner, name] => {
            if let Some(known) = asyncs.owned(owner, name) {
                return known;
            }
            let own = matches!(owner.as_str(), "Self" | "self" | "crate" | "super");
            (own || crates.defined.contains(owner)) && asyncs.any(name)
        }
        [] => false,
    }
}

/// The name of the type an `impl` is for.
pub fn type_name(ty: &syn::Type) -> String {
    match ty {
        syn::Type::Path(path) => (path.path.segments.last())
            .map(|last| last.ident.to_string())
            .unwrap_or_default(),
        syn::Type::Reference(ty) => type_name(&ty.elem),
        _ => String::new(),
    }
}

struct Adding<'a> {
    all: &'a mut Asyncs,
    owner: String,
}

impl Adding<'_> {
    fn note(&mut self, signature: &syn::Signature, method: bool) {
        let name = signature.ident.to_string();
        let waits = signature.asyncness.is_some();
        if !self.owner.is_empty() {
            let key = (self.owner.clone(), name.clone());
            *self.all.owned.entry(key).or_insert(true) &= waits;
        }
        let names = if method {
            &mut self.all.methods
        } else {
            &mut self.all.free
        };
        *names.entry(name).or_insert(true) &= waits;
    }

    fn within(&mut self, owner: String, inside: impl FnOnce(&mut Self)) {
        let outer = std::mem::replace(&mut self.owner, owner);
        inside(self);
        self.owner = outer;
    }
}

impl<'ast> Visit<'ast> for Adding<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let name = match item {
            syn::Item::Struct(item) => Some(&item.ident),
            syn::Item::Enum(item) => Some(&item.ident),
            syn::Item::Union(item) => Some(&item.ident),
            syn::Item::Trait(item) => Some(&item.ident),
            syn::Item::Type(item) => Some(&item.ident),
            syn::Item::Mod(item) => Some(&item.ident),
            _ => None,
        };
        if let Some(name) = name {
            *self.all.owners.entry(name.to_string()).or_default() += 1;
        }
        visit::visit_item(self, item);
    }

    // `use a as b;` gives `b` two meanings.
    fn visit_use_rename(&mut self, item: &'ast syn::UseRename) {
        *self.all.owners.entry(item.rename.to_string()).or_default() += 2;
    }

    fn visit_type_param(&mut self, param: &'ast syn::TypeParam) {
        *self.all.owners.entry(param.ident.to_string()).or_default() += 2;
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.within(item.ident.to_string(), |all| {
            visit::visit_item_mod(all, item);
        });
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        self.within(type_name(&item.self_ty), |all| {
            visit::visit_item_impl(all, item);
        });
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.within(item.ident.to_string(), |all| {
            visit::visit_item_trait(all, item);
        });
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.note(&item.sig, false);
        visit::visit_item_fn(self, item);
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.within(String::new(), |all| visit::visit_block(all, block));
    }

    fn visit_signature(&mut self, signature: &'ast syn::Signature) {
        if let Some(syn::FnArg::Receiver(own)) = signature.inputs.first() {
            if matches!(own.kind, syn::ReceiverKind::Reference(_, _, Some(_))) {
                self.all.mutable.insert(signature.ident.to_string());
            }
        }
        visit::visit_signature(self, signature);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.note(&item.sig, true);
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        self.note(&item.sig, true);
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
    "if this is the project's `async` method, it runs here, to its end, not when it \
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
pub fn find(text: &str, crates: &Crate, asyncs: &Asyncs, edition: u16) -> (Found, Extensions) {
    let Ok(file) = tree::parse(text, syn::parse_file) else {
        return (Vec::new(), Vec::new());
    };
    let mut finder = Finder {
        asyncs,
        crates,
        edition,
        awaited: BTreeSet::new(),
        discarded: BTreeSet::new(),
        locals: BTreeSet::new(),
        found: Vec::new(),
        extensions: Vec::new(),
    };
    Locals(&mut finder.locals).visit_file(&file);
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

/// The names patterns bind.
struct Locals<'a>(&'a mut BTreeSet<String>);

impl<'ast> Visit<'ast> for Locals<'_> {
    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        self.0.insert(name.ident.to_string());
        visit::visit_pat_ident(self, name);
    }
}

struct Finder<'a> {
    asyncs: &'a Asyncs,
    crates: &'a Crate,
    edition: u16,
    /// Where the calls that are awaited start and end.
    awaited: BTreeSet<(usize, usize)>,
    /// The calls that are statements.
    discarded: BTreeSet<(usize, usize)>,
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

    /// Whether `path` names an `async fn` of the project.
    fn is_async(&self, path: &syn::Path) -> bool {
        named_async(path, self.crates, self.asyncs, |name| {
            self.locals.contains(name)
        })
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
                if self.is_async(&path.path) && self.early(call, true) {
                    self.say(&last.ident, EARLY);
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
        // `tx.send(..)` may be another type's.
        let own = matches!(&*call.receiver, syn::Expr::Path(path) if path.path.is_ident("self"));
        if self.asyncs.methods.get(&name) == Some(&true) && self.early(call, own) {
            let sure = own || name.contains('_');
            self.say(&call.method, if sure { EARLY } else { MAYBE });
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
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
        visit::visit_block(self, block);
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
        visit::visit_expr_if(self, branch);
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
        visit::visit_item_impl(self, item);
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
    use super::{find, Asyncs, EARLY, LATER};
    use crate::names::Crate;

    #[test]
    fn with_a_package_for_tokio_only_a_discarded_call_runs_early() {
        let text = "async fn f() {}\nasync fn g() {\n    let a = f();\n    a.await;\n    f();\n}\n";
        let file = syn::parse_file(text).expect("Rust");
        let mut asyncs = Asyncs::default();
        asyncs.add(&file, "");
        let mut crates = Crate::default();
        let found = |crates: &Crate| find(text, crates, &asyncs, 2021).0;
        let line = |line: usize, what: &str| (line, what.to_string());
        assert_eq!(
            found(&crates),
            [line(3, EARLY), line(4, LATER), line(5, EARLY)]
        );
        crates.standing.insert("tokio".into());
        assert_eq!(found(&crates), [line(5, EARLY)]);
    }
}
