//! R47: a `static` lock of `()` that tests take turns with, as a lock on a file: `shibac test`
//! runs each test in a process of its own, where Rust runs them on threads of one.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use quote::ToTokens;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, GenericArgument, Meta, PathArguments, Token, Type};

use crate::edits::Edits;
use crate::locks::Scope;
use crate::names::Crate;
use crate::rules::{count, range, Rewritten};
use crate::scopes::Here;

const RULE: &str = "R47 turns of tests";

pub fn rewrite(
    _text: &str,
    file: &syn::File,
    crates: &Crate,
    here: &Here<'_>,
    module: &str,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let mut path: Vec<String> = module.split("::").map(str::to_string).collect();
    // Cargo runs one test file after the other, so those with a module in common share its lock.
    if here.apart {
        path[0].clone_from(&crates.name);
    }
    let mut turns = Turns {
        scope: Scope::of(file),
        crates,
        path,
        inside: here.trial || tested(&file.attrs),
        found: BTreeSet::new(),
        names: BTreeMap::new(),
        later: Vec::new(),
        gets: Vec::new(),
        edits,
        out,
    };
    turns.visit_file(file);
    turns.settle();
    let mut found = std::mem::take(&mut turns.found);
    found.extend(crates.turns.iter().cloned());
    if !found.is_empty() {
        Types { turns, found }.visit_file(file);
    }
}

/// Where the locks are that stand in for those of this file's tests.
pub fn homes(file: &syn::File, crates: &Crate, trial: bool) -> BTreeSet<String> {
    let mut turns = Turns {
        scope: Scope::of(file),
        crates,
        path: Vec::new(),
        inside: trial || tested(&file.attrs),
        found: BTreeSet::new(),
        names: BTreeMap::new(),
        later: Vec::new(),
        gets: Vec::new(),
        edits: &mut Edits::default(),
        out: &mut Rewritten::default(),
    };
    turns.visit_file(file);
    turns.settle();
    turns.found
}

/// Whether the module at `path` of a crate root is declared for tests only.
pub fn trial(walk: usize, path: &[String], crates: &Crate) -> bool {
    (1..=path.len()).any(|end| crates.trials.contains(&(walk, path[..end].to_vec())))
}

/// Whether what has these attributes is there for tests only.
pub fn tested(attributes: &[syn::Attribute]) -> bool {
    fn asks(meta: &Meta) -> bool {
        match meta {
            Meta::Path(path) => path.is_ident("test"),
            Meta::List(list) if list.path.is_ident("all") => list
                .parse_args_with(syn::punctuated::Punctuated::<Meta, Token![,]>::parse_terminated)
                .is_ok_and(|all| all.iter().any(asks)),
            _ => false,
        }
    }
    attributes.iter().any(|one| {
        let path = one.path();
        path.segments
            .last()
            .is_some_and(|last| last.ident == "test")
            || path.is_ident("cfg") && one.parse_args::<Meta>().is_ok_and(|meta| asks(&meta))
    })
}

struct Turns<'a> {
    scope: Scope,
    crates: &'a Crate,
    /// The names of the modules, types and functions around.
    path: Vec<String>,
    /// Whether the item is there for tests only.
    inside: bool,
    /// The homes of the locks that changed.
    found: BTreeSet<String>,
    /// How often each name was given to a lock.
    names: BTreeMap<String, usize>,
    /// The locks that a `get_or_init` makes.
    later: Vec<Later>,
    gets: Vec<Get>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

/// A `static` whose lock is made where it is first used.
struct Later {
    path: Vec<String>,
    name: String,
    line: usize,
    lock: Lock,
}

/// A `NAME.get_or_init(..)`.
struct Get {
    path: Vec<String>,
    name: String,
    made: Vec<Range<usize>>,
}

/// The type of a lock of `()`.
struct Lock {
    home: String,
    place: Range<usize>,
}

/// Whether the arguments of a type are `()`, maybe after a lifetime.
fn of_unit(path: &syn::Path) -> bool {
    let Some(PathArguments::AngleBracketed(given)) =
        path.segments.last().map(|last| &last.arguments)
    else {
        return false;
    };
    let mut types = (given.args.iter()).filter(|one| !matches!(one, GenericArgument::Lifetime(_)));
    matches!(
        (types.next(), types.next()),
        (Some(GenericArgument::Type(Type::Tuple(unit))), None) if unit.elems.is_empty()
    )
}

impl Turns<'_> {
    /// Where the lock that stands in for this type of `std` or `tokio` is, and the type's name.
    fn home(&self, path: &syn::Path) -> Option<(String, String)> {
        let parts = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        let full = self.scope.full(parts);
        let [head, sync, name] = full.as_slice() else {
            return None;
        };
        let tokio = self.crates.package(head).is_some_and(|it| it == "tokio")
            && self.crates.standing.contains("tokio");
        match sync.as_str() {
            "sync" if tokio => Some((format!("{head}::sync"), name.clone())),
            "sync" if head == "std" => Some(("std::process_lock".to_string(), name.clone())),
            _ => None,
        }
    }

    /// The locks of `()` in a type.
    fn locks(&self, ty: &Type) -> Vec<Lock> {
        struct Paths<'a, 'b>(&'a Turns<'b>, Vec<Lock>);
        impl<'ast> Visit<'ast> for Paths<'_, '_> {
            fn visit_type_path(&mut self, ty: &'ast syn::TypePath) {
                match self.0.home(&ty.path) {
                    Some((home, name)) if is_lock(&name) && of_unit(&ty.path) => {
                        let place = range(&ty.path);
                        self.1.push(Lock { home, place });
                    }
                    _ => visit::visit_type_path(self, ty),
                }
            }
        }
        let mut paths = Paths(self, Vec::new());
        paths.visit_type(ty);
        paths.1
    }

    /// Each `Mutex::new(())`.
    fn made<'ast>(&self, within: impl IntoIterator<Item = &'ast Expr>) -> Vec<Range<usize>> {
        struct Calls<'a, 'b>(&'a Turns<'b>, Vec<Range<usize>>);
        impl<'ast> Visit<'ast> for Calls<'_, '_> {
            fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
                let unit =
                    matches!(call.args.first(), Some(Expr::Tuple(unit)) if unit.elems.is_empty());
                if let (Expr::Path(path), true, 1) = (&*call.func, unit, call.args.len()) {
                    let mut of = path.path.clone();
                    of.segments.pop();
                    of.segments.pop_punct();
                    if self.0.home(&of).is_some_and(|(_, name)| is_lock(&name)) {
                        self.1.push(range(call));
                    }
                }
                visit::visit_expr_call(self, call);
            }
        }
        let mut calls = Calls(self, Vec::new());
        for one in within {
            calls.visit_expr(one);
        }
        calls.1
    }

    /// Whether the static is a lock that tests take turns with, alone or in a `LazyLock`,
    /// `OnceLock` or `Arc`.
    fn lock(&mut self, item: &syn::ItemStatic) -> bool {
        let mut locks = self.locks(&item.ty);
        let (Some(lock), true) = (locks.pop(), locks.is_empty()) else {
            return false;
        };
        let made = self.made([&*item.expr]);
        if made.len() == 1 {
            self.change(&item.ident.to_string(), &self.path.clone(), lock, made);
            return true;
        }
        let once = matches!(&*item.ty, Type::Path(ty) if ty.path.segments.last()
            .is_some_and(|last| last.ident == "OnceLock" || last.ident == "OnceCell"));
        if once && made.is_empty() {
            self.later.push(Later {
                path: self.path.clone(),
                name: item.ident.to_string(),
                line: item.ident.span().start().line,
                lock,
            });
        }
        once && made.is_empty()
    }

    fn change(&mut self, name: &str, path: &[String], lock: Lock, made: Vec<Range<usize>>) {
        let mut name = format!("{}::{name}", path.join("::"));
        let count = self.names.entry(name.clone()).or_default();
        *count += 1;
        if *count > 1 {
            name = format!("{name}#{count}");
        }
        let home = lock.home;
        self.edits
            .replace(lock.place, format!("{home}::ProcessLock"));
        for place in made {
            self.edits
                .replace(place, format!("{home}::ProcessLock::new({name:?})"));
        }
        self.found.insert(home);
        count_rule(self.out);
    }

    /// Change the locks that a `get_or_init` of this file makes, and report the others.
    fn settle(&mut self) {
        let gets = std::mem::take(&mut self.gets);
        let later = std::mem::take(&mut self.later);
        let mut made: Vec<Vec<Range<usize>>> = later.iter().map(|_| Vec::new()).collect();
        let mut unsure = vec![false; later.len()];
        for get in gets {
            let of = (later.iter().enumerate())
                .filter(|(_, one)| one.name == get.name && get.path.starts_with(&one.path))
                .max_by_key(|(_, one)| one.path.len());
            if let Some((at, _)) = of {
                unsure[at] |= get.made.len() != 1;
                made[at].extend(get.made);
            }
        }
        for ((one, made), unsure) in later.into_iter().zip(made).zip(unsure) {
            if unsure || made.is_empty() {
                self.out.differ.push((one.line, ANEW.to_string()));
            } else {
                self.change(&one.name, &one.path, one.lock, made);
            }
        }
    }

    fn within(
        &mut self,
        attributes: &[syn::Attribute],
        name: String,
        walk: impl FnOnce(&mut Self),
    ) {
        let outer = self.inside;
        self.inside |= tested(attributes);
        self.path.push(name);
        walk(self);
        self.path.pop();
        self.inside = outer;
    }
}

const ANEW: &str = "each test has a process of its own, so this `static` starts anew in each: it does not count, limit or name things across tests";

fn count_rule(out: &mut Rewritten) {
    count(&mut out.counts, RULE, 1);
}

fn is_lock(name: &str) -> bool {
    matches!(name, "Mutex" | "RwLock")
}

/// Whether a `cfg` keeps it for tests and for something else.
fn also_tested(attributes: &[syn::Attribute]) -> bool {
    fn asks(meta: &Meta) -> bool {
        match meta {
            Meta::Path(path) => path.is_ident("test"),
            Meta::List(list) if !list.path.is_ident("not") => list
                .parse_args_with(syn::punctuated::Punctuated::<Meta, Token![,]>::parse_terminated)
                .is_ok_and(|all| all.iter().any(asks)),
            _ => false,
        }
    }
    attributes.iter().any(|one| {
        one.path().is_ident("cfg") && one.parse_args::<Meta>().is_ok_and(|meta| asks(&meta))
    })
}

/// Whether tests that share one of these see what the others do.
fn shared(ty: &Type) -> bool {
    struct Names(bool);
    impl<'ast> Visit<'ast> for Names {
        fn visit_path_segment(&mut self, part: &'ast syn::PathSegment) {
            let name = part.ident.to_string();
            self.0 |= name.starts_with("Atomic") || is_lock(&name) || name == "Semaphore";
            visit::visit_path_segment(self, part);
        }
    }
    let mut names = Names(false);
    names.visit_type(ty);
    names.0
}

impl<'ast> Visit<'ast> for Turns<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.within(&item.attrs, item.ident.to_string(), |on| {
            visit::visit_item_mod(on, item);
        });
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.within(&item.attrs, item.sig.ident.to_string(), |on| {
            visit::visit_item_fn(on, item);
        });
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let mut name = item.self_ty.to_token_stream().to_string();
        if let Some((path, _)) = &item.trait_ {
            name = format!("{} for {name}", path.to_token_stream());
        }
        self.within(&item.attrs, name.replace(' ', ""), |on| {
            visit::visit_item_impl(on, item);
        });
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.within(&item.attrs, item.ident.to_string(), |on| {
            visit::visit_item_trait(on, item);
        });
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.within(&item.attrs, item.sig.ident.to_string(), |on| {
            visit::visit_impl_item_fn(on, item);
        });
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        self.within(&item.attrs, item.sig.ident.to_string(), |on| {
            visit::visit_trait_item_fn(on, item);
        });
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if let (Expr::Path(of), true) = (&*call.receiver, call.method == "get_or_init") {
            if let Some(last) = of.path.segments.last() {
                self.gets.push(Get {
                    path: self.path.clone(),
                    name: last.ident.to_string(),
                    made: self.made(&call.args),
                });
            }
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        let last = path.path.segments.last();
        if self.inside && last.is_some_and(|last| last.ident == "current_exe") {
            self.out.differ.push((
                path.span().start().line,
                "the tests of the whole package are one program here, with the package's name: `current_exe` does not tell the test file".to_string(),
            ));
        }
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        let left = if self.inside || tested(&item.attrs) {
            !self.lock(item)
        } else {
            also_tested(&item.attrs)
        };
        if left && shared(&item.ty) {
            let line = item.ident.span().start().line;
            self.out.differ.push((line, ANEW.to_string()));
        }
    }
}

/// The types of what a changed lock gives, and of `&'static` ones.
struct Types<'a> {
    turns: Turns<'a>,
    found: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for Types<'_> {
    fn visit_item_static(&mut self, _: &'ast syn::ItemStatic) {}

    fn visit_item(&mut self, item: &'ast syn::Item) {
        let outer = self.turns.inside;
        self.turns.inside |= match item {
            syn::Item::Fn(item) => tested(&item.attrs),
            syn::Item::Impl(item) => tested(&item.attrs),
            syn::Item::Mod(item) => tested(&item.attrs),
            syn::Item::Struct(item) => tested(&item.attrs),
            syn::Item::Type(item) => tested(&item.attrs),
            _ => false,
        };
        visit::visit_item(self, item);
        self.turns.inside = outer;
    }

    fn visit_type_reference(&mut self, ty: &'ast syn::TypeReference) {
        if let (Some(lifetime), Type::Path(to)) = (&ty.lifetime, &*ty.elem) {
            if let Some((home, name)) = self.turns.home(&to.path) {
                if self.turns.inside
                    && lifetime.ident == "static"
                    && is_lock(&name)
                    && of_unit(&to.path)
                    && self.found.contains(&home)
                {
                    let new = format!("{home}::ProcessLock");
                    self.turns.edits.replace(range(&to.path), new);
                    return;
                }
            }
        }
        visit::visit_type_reference(self, ty);
    }

    fn visit_type_path(&mut self, ty: &'ast syn::TypePath) {
        if let Some((home, name)) = self.turns.home(&ty.path) {
            let kind = match name.as_str() {
                "MutexGuard" | "RwLockWriteGuard" => "Write",
                "RwLockReadGuard" => "Read",
                _ => "",
            };
            if self.turns.inside
                && !kind.is_empty()
                && of_unit(&ty.path)
                && self.found.contains(&home)
            {
                let new = if home == "std::process_lock" {
                    format!("{home}::ProcessGuard")
                } else {
                    format!("{home}::Process{kind}Guard<'static>")
                };
                self.turns.edits.replace(range(&ty.path), new);
                return;
            }
        }
        visit::visit_type_path(self, ty);
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;
    use crate::rules::{rewrite, Rewritten};

    fn new(text: &str) -> Rewritten {
        let mut crates = Crate::default();
        crates.crates.insert("tokio".into(), "tokio".into());
        crates.standing.insert("tokio".into());
        rewrite(text, &crates).expect("Rust").expect("rewritten")
    }

    #[test]
    fn a_lock_between_tests_is_on_a_file() {
        for (old, wanted) in [
            (
                "#[cfg(test)]\nmod tests {\n    static T: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());\n}\n",
                "#[cfg(test)]\nmod tests {\n    static T: tokio::sync::ProcessLock = tokio::sync::ProcessLock::new(\"app::tests::T\");\n}\n",
            ),
            (
                "#[cfg(test)]\nmod t {\n    use std::sync::{Mutex, MutexGuard};\n    pub static T: Mutex<()> = Mutex::new(());\n    \
                 fn turn() -> MutexGuard<'static, ()> {\n        T.lock().unwrap()\n    }\n}\n",
                "#[cfg(test)]\nmod t {\n    use std::sync::{Mutex, MutexGuard};\n    pub static T: std::process_lock::ProcessLock = std::process_lock::ProcessLock::new(\"app::t::T\");\n    \
                 fn turn() -> std::process_lock::ProcessGuard {\n        T.lock().unwrap()\n    }\n}\n",
            ),
            (
                "#[cfg(test)]\nfn all() -> &'static tokio::sync::RwLock<()> {\n    static T: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());\n    &T\n}\n",
                "#[cfg(test)]\nfn all() -> &'static tokio::sync::ProcessLock {\n    static T: tokio::sync::ProcessLock = tokio::sync::ProcessLock::new(\"app::all::T\");\n    &T\n}\n",
            ),
        ] {
            let out = new(old);
            assert_eq!(out.text, wanted);
            assert_eq!(out.differ, []);
        }
    }

    #[test]
    fn one_in_another_type_is_on_a_file() {
        let head = "#[cfg(all(test, unix))]\nmod t {\n    use std::sync::{Arc, LazyLock, Mutex, OnceLock};\n";
        let lock = "std::process_lock::ProcessLock";
        for (old, wanted) in [
            (
                "static T: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));".to_string(),
                format!("static T: LazyLock<{lock}> = LazyLock::new(|| {lock}::new(\"app::t::T\"));"),
            ),
            (
                "static T: LazyLock<Arc<Mutex<()>>> = LazyLock::new(|| Arc::new(Mutex::new(())));"
                    .to_string(),
                format!("static T: LazyLock<Arc<{lock}>> = LazyLock::new(|| Arc::new({lock}::new(\"app::t::T\")));"),
            ),
            (
                "fn a() -> &'static Mutex<()> { static T: OnceLock<Mutex<()>> = OnceLock::new(); T.get_or_init(|| Mutex::new(())) }"
                    .to_string(),
                format!("fn a() -> &'static {lock} {{ static T: OnceLock<{lock}> = OnceLock::new(); T.get_or_init(|| {lock}::new(\"app::t::a::T\")) }}"),
            ),
            (
                "struct A;\nimpl A { fn t() { static T: Mutex<()> = Mutex::new(()); } }\nimpl Drop for A { fn t() { static T: Mutex<()> = Mutex::new(()); } }"
                    .to_string(),
                format!("struct A;\nimpl A {{ fn t() {{ static T: {lock} = {lock}::new(\"app::t::A::t::T\"); }} }}\nimpl Drop for A {{ fn t() {{ static T: {lock} = {lock}::new(\"app::t::DropforA::t::T\"); }} }}"),
            ),
            (
                "fn a() { { static T: Mutex<()> = Mutex::new(()); }\nstatic T: Mutex<()> = Mutex::new(()); }"
                    .to_string(),
                format!("fn a() {{ {{ static T: {lock} = {lock}::new(\"app::t::a::T\"); }}\nstatic T: {lock} = {lock}::new(\"app::t::a::T#2\"); }}"),
            ),
        ] {
            let out = new(&format!("{head}{old}\n}}\n"));
            assert_eq!(out.text, format!("{head}{wanted}\n}}\n"));
            assert_eq!(out.differ, []);
        }
    }

    #[test]
    fn the_program_keeps_its_own() {
        let own = "use std::sync::{Mutex, MutexGuard};\nstatic G: Mutex<()> = Mutex::new(());\n\
                   pub fn gate() -> MutexGuard<'static, ()> {\n    G.lock().unwrap()\n}\nmod tests {\n    \
                   static L: std::sync::Mutex<()> = std::sync::Mutex::new(());\n}\n";
        assert_eq!(new(own).text, own);
        let both =
            format!("{own}#[test]\nfn t() {{\n    static T: Mutex<()> = Mutex::new(());\n}}\n");
        assert!(new(&both).text.starts_with(own));
        let old = "#[cfg(any(test, feature = \"x\"))]\npub static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());\n";
        let out = new(old);
        assert_eq!(out.text, old);
        assert!(out.differ[0].1.contains("starts anew"), "{:?}", out.differ);
        // Another file may make it.
        let old = "#[cfg(test)]\nmod t {\n    static T: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();\n}\n";
        let out = new(old);
        assert_eq!(out.text, old);
        assert!(out.differ[0].1.contains("starts anew"), "{:?}", out.differ);
    }

    #[test]
    fn others_stay() {
        // The program's own, one with a value, and a type of the project.
        for old in [
            "static T: std::sync::Mutex<()> = std::sync::Mutex::new(());\n",
            "#[cfg(test)]\nstatic T: Mutex<()> = Mutex::new(());\n#[cfg(test)]\nstruct Mutex<T>(T);\n",
        ] {
            assert_eq!(new(old).text, old);
        }
        let old = "#[test]\nfn t() {\n    static N: std::sync::Mutex<u8> = std::sync::Mutex::new(1);\n}\n";
        let out = new(old);
        assert_eq!(out.text, old);
        assert!(out.differ[0].1.contains("starts anew"), "{:?}", out.differ);
        let old = "#[test]\nfn t() {\n    std::env::current_exe().unwrap();\n}\n";
        let out = new(old);
        assert!(out.differ[0].1.contains("one program"), "{:?}", out.differ);
    }
}
