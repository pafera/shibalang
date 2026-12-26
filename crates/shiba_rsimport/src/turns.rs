//! R47: a `static` lock of `()` that tests take turns with, as a lock on a file: `shibac test`
//! runs each test in a process of its own, where Rust runs them on threads of one.

use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, GenericArgument, PathArguments, Type};

use crate::absent::tested;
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
    // A test file's own name for itself.
    if let Some((test, _)) = &here.test {
        path.insert(1, test.clone());
    }
    let inside = here.test.is_some()
        || (path.iter().skip(1)).any(|part| part == "tests" || part.ends_with("_tests"));
    let mut turns = Turns {
        scope: Scope::of(file),
        crates,
        path,
        inside,
        found: Vec::new(),
        edits,
        out,
    };
    turns.visit_file(file);
    if !turns.found.is_empty() {
        let found = std::mem::take(&mut turns.found);
        Types { turns, found }.visit_file(file);
    }
}

struct Turns<'a> {
    scope: Scope,
    crates: &'a Crate,
    /// The names of the modules and functions around.
    path: Vec<String>,
    /// Whether the item is there for tests only.
    inside: bool,
    /// The homes of the locks that changed.
    found: Vec<String>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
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

    fn lock(&mut self, item: &syn::ItemStatic) -> Option<()> {
        let Type::Path(ty) = &*item.ty else {
            return None;
        };
        let (home, name) = self.home(&ty.path)?;
        if !matches!(name.as_str(), "Mutex" | "RwLock") || !of_unit(&ty.path) {
            return None;
        }
        let Expr::Call(call) = &*item.expr else {
            return None;
        };
        let unit = matches!(call.args.first(), Some(Expr::Tuple(unit)) if unit.elems.is_empty());
        if !unit || call.args.len() != 1 {
            return None;
        }
        let name = format!("{}::{}", self.path.join("::"), item.ident);
        self.edits
            .replace(range(&item.ty), format!("{home}::ProcessLock"));
        self.edits.replace(
            range(&item.expr),
            format!("{home}::ProcessLock::new({name:?})"),
        );
        self.found.push(home);
        count(&mut self.out.counts, RULE, 1);
        Some(())
    }

    fn within(
        &mut self,
        attributes: &[syn::Attribute],
        name: &syn::Ident,
        walk: impl FnOnce(&mut Self),
    ) {
        let outer = self.inside;
        self.inside |= tested(attributes);
        self.path.push(name.to_string());
        walk(self);
        self.path.pop();
        self.inside = outer;
    }
}

/// Whether tests that share one of these see what the others do.
fn shared(name: &str) -> bool {
    name.starts_with("Atomic") || matches!(name, "Mutex" | "RwLock" | "Semaphore")
}

impl<'ast> Visit<'ast> for Turns<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.within(&item.attrs, &item.ident, |on| {
            visit::visit_item_mod(on, item);
        });
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.within(&item.attrs, &item.sig.ident, |on| {
            visit::visit_item_fn(on, item);
        });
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
        if !(self.inside || tested(&item.attrs)) || self.lock(item).is_some() {
            return;
        }
        let Type::Path(ty) = &*item.ty else {
            return;
        };
        if (ty.path.segments.last()).is_some_and(|last| shared(&last.ident.to_string())) {
            self.out.differ.push((
                item.ident.span().start().line,
                "each test has a process of its own, so this `static` starts anew in each: it does not count, limit or name things across tests".to_string(),
            ));
        }
    }
}

/// The types of what a changed lock gives, and of `&'static` ones.
struct Types<'a> {
    turns: Turns<'a>,
    found: Vec<String>,
}

impl<'ast> Visit<'ast> for Types<'_> {
    fn visit_item_static(&mut self, _: &'ast syn::ItemStatic) {}

    fn visit_type_reference(&mut self, ty: &'ast syn::TypeReference) {
        if let (Some(lifetime), Type::Path(to)) = (&ty.lifetime, &*ty.elem) {
            if let Some((home, name)) = self.turns.home(&to.path) {
                if lifetime.ident == "static"
                    && matches!(name.as_str(), "Mutex" | "RwLock")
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
            if !kind.is_empty() && of_unit(&ty.path) && self.found.contains(&home) {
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
