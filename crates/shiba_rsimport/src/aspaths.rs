//! `P: AsRef<Path>`, which shiba spells `P: AsPath`, and the `as_ref()` of
//! such a parameter.

use std::collections::BTreeSet;

use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Expr, FnArg, GenericArgument, Generics, Pat, PathArguments, Token, Type};
use syn::{TypeParamBound, WherePredicate};

use crate::edits::Edits;
use crate::names::Crate;
use crate::rules::{arguments, count, range, Rewritten};

const RULE: &str = "R51 path parameters";

pub fn rewrite(file: &syn::File, crates: &Crate, edits: &mut Edits, out: &mut Rewritten) {
    let mut paths = AsPaths {
        crates,
        types: BTreeSet::new(),
        names: BTreeSet::new(),
        edits,
        done: 0,
    };
    paths.visit_file(file);
    count(&mut out.counts, RULE, paths.done);
}

struct AsPaths<'a> {
    crates: &'a Crate,
    /// The type parameters with the bound.
    types: BTreeSet<String>,
    /// The parameters of such a type.
    names: BTreeSet<String>,
    edits: &'a mut Edits,
    done: usize,
}

type Bounds = Punctuated<TypeParamBound, Token![+]>;

impl AsPaths<'_> {
    /// Whether `path` is the `Path` of `std`.
    fn is_path(&self, path: &syn::Path) -> bool {
        let parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        let of_std = |from: &BTreeSet<Vec<String>>| {
            from.iter().all(|from| from[..] == ["std", "path", "Path"])
        };
        match parts.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["Path"] => {
                !self.crates.defined.contains("Path")
                    && self.crates.imported.get("Path").is_some_and(of_std)
            }
            ["std", "path", "Path"] => true,
            _ => false,
        }
    }

    fn is_bound(&self, bound: &TypeParamBound) -> bool {
        let TypeParamBound::Trait(bound) = bound else {
            return false;
        };
        let Some(last) = bound.path.segments.last() else {
            return false;
        };
        let PathArguments::AngleBracketed(given) = &last.arguments else {
            return false;
        };
        last.ident == "AsRef"
            && matches!(given.args.first(), Some(GenericArgument::Type(Type::Path(ty)))
                if ty.qself.is_none() && self.is_path(&ty.path))
    }

    /// Whether it is `path.as_ref()` of such a parameter.
    fn is_ref(&self, call: &syn::ExprMethodCall) -> bool {
        call.method == "as_ref" && call.args.is_empty() && self.is_named(&call.receiver)
    }

    /// Whether that is the only `AsRef`, so `as_ref()` can be of no other.
    fn has(&self, bounds: &Bounds) -> bool {
        let refs = bounds.iter().filter(|bound| {
            matches!(bound, TypeParamBound::Trait(bound)
                if bound.path.segments.last().is_some_and(|last| last.ident == "AsRef"))
        });
        refs.count() == 1 && bounds.iter().any(|bound| self.is_bound(bound))
    }

    /// Whether `value` is such a parameter, or a reference to one.
    fn is_named(&self, value: &Expr) -> bool {
        match value {
            Expr::Reference(of) => self.is_named(&of.expr),
            Expr::Paren(of) => self.is_named(&of.expr),
            Expr::Path(of) => {
                (of.path.get_ident()).is_some_and(|name| self.names.contains(&name.to_string()))
            }
            _ => false,
        }
    }

    /// Whether `ty` is that of such a parameter.
    fn is_type(&self, ty: &Type) -> bool {
        match ty {
            Type::Reference(of) => self.is_type(&of.elem),
            Type::ImplTrait(ty) => self.has(&ty.bounds),
            ty => single(ty).is_some_and(|name| self.types.contains(&name)),
        }
    }

    fn generics(&mut self, generics: &Generics) {
        for param in generics.type_params() {
            // It may have the name of an outer one.
            self.types.remove(&param.ident.to_string());
            if self.has(&param.bounds) {
                self.types.insert(param.ident.to_string());
            }
        }
        for predicate in generics.where_clause.iter().flat_map(|all| &all.predicates) {
            if let WherePredicate::Type(predicate) = predicate {
                if self.has(&predicate.bounds) {
                    if let Some(name) = single(&predicate.bounded_ty) {
                        self.types.insert(name);
                    }
                }
            }
        }
    }

    fn signature(&mut self, signature: &syn::Signature) {
        self.generics(&signature.generics);
        for input in &signature.inputs {
            let FnArg::Typed(input) = input else { continue };
            let is = self.is_type(&input.ty);
            self.forget(&input.pat);
            if let (true, Pat::Ident(name)) = (is, &*input.pat) {
                self.names.insert(name.ident.to_string());
            }
        }
    }

    /// The names `pattern` gives to something else.
    fn forget(&mut self, pattern: &Pat) {
        struct Names<'a>(&'a mut BTreeSet<String>);
        impl<'ast> Visit<'ast> for Names<'_> {
            fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
                self.0.remove(&name.ident.to_string());
                visit::visit_pat_ident(self, name);
            }
        }
        Names(&mut self.names).visit_pat(pattern);
    }

    /// Forget what `visit` finds.
    fn scoped(&mut self, visit: impl FnOnce(&mut Self)) {
        let (types, names) = (self.types.clone(), self.names.clone());
        visit(self);
        (self.types, self.names) = (types, names);
    }
}

fn single(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(ty) if ty.qself.is_none() => ty.path.get_ident().map(ToString::to_string),
        _ => None,
    }
}

impl<'ast> Visit<'ast> for AsPaths<'_> {
    fn visit_type_param_bound(&mut self, bound: &'ast TypeParamBound) {
        if self.is_bound(bound) {
            self.edits.replace(range(bound), "std::path::AsPath");
            self.done += 1;
        } else {
            visit::visit_type_param_bound(self, bound);
        }
    }

    /// A `dyn AsRef<Path>` has no such parameter.
    fn visit_type_trait_object(&mut self, _: &'ast syn::TypeTraitObject) {}

    /// One inside a function sees nothing of that.
    fn visit_item(&mut self, item: &'ast syn::Item) {
        self.scoped(|paths| {
            paths.types.clear();
            paths.names.clear();
            visit::visit_item(paths, item);
        });
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.scoped(|paths| {
            paths.generics(&item.generics);
            // Not what the trait itself asks for: its impls say `AsRef`.
            paths.visit_generics(&item.generics);
            for item in &item.items {
                paths.visit_trait_item(item);
            }
        });
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        self.scoped(|paths| {
            paths.generics(&item.generics);
            visit::visit_item_impl(paths, item);
        });
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.scoped(|paths| {
            paths.signature(&item.sig);
            visit::visit_item_fn(paths, item);
        });
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.scoped(|paths| {
            paths.signature(&item.sig);
            visit::visit_impl_item_fn(paths, item);
        });
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        self.scoped(|paths| {
            paths.signature(&item.sig);
            visit::visit_trait_item_fn(paths, item);
        });
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.scoped(|paths| visit::visit_block(paths, block));
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        visit::visit_local(self, local);
        // `let path = path.as_ref();` is a `Path`, which has `as_path` too.
        let init = local.init.as_ref().map(|init| &*init.expr);
        let still = match init {
            Some(Expr::MethodCall(call)) => self.is_ref(call),
            Some(init) => self.is_named(init),
            None => false,
        };
        self.forget(&local.pat);
        if let (true, Pat::Ident(name)) = (still, &local.pat) {
            self.names.insert(name.ident.to_string());
        }
    }

    fn visit_expr_if(&mut self, tried: &'ast syn::ExprIf) {
        self.scoped(|paths| {
            paths.visit_expr(&tried.cond);
            paths.visit_block(&tried.then_branch);
        });
        if let Some((_, other)) = &tried.else_branch {
            self.visit_expr(other);
        }
    }

    fn visit_expr_while(&mut self, tried: &'ast syn::ExprWhile) {
        self.scoped(|paths| visit::visit_expr_while(paths, tried));
    }

    /// What a trait asks of itself stays, as its impls do.
    fn visit_predicate_type(&mut self, predicate: &'ast syn::PredicateType) {
        if single(&predicate.bounded_ty).is_none_or(|name| name != "Self") {
            visit::visit_predicate_type(self, predicate);
        }
    }

    fn visit_expr_let(&mut self, tried: &'ast syn::ExprLet) {
        visit::visit_expr_let(self, tried);
        self.forget(&tried.pat);
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.scoped(|paths| {
            paths.forget(&arm.pat);
            visit::visit_arm(paths, arm);
        });
    }

    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        self.visit_expr(&each.expr);
        self.scoped(|paths| {
            paths.forget(&each.pat);
            paths.visit_block(&each.body);
        });
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        self.scoped(|paths| {
            for input in &closure.inputs {
                paths.forget(input);
                if let Pat::Type(typed) = input {
                    if let (true, Pat::Ident(name)) = (paths.is_type(&typed.ty), &*typed.pat) {
                        paths.names.insert(name.ident.to_string());
                    }
                }
            }
            visit::visit_expr_closure(paths, closure);
        });
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &arguments(call) {
            AsPaths::visit_expr(self, argument);
        }
    }

    /// `P::as_ref`.
    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        if let (None, [ty, name]) = (
            &path.qself,
            &path.path.segments.iter().collect::<Vec<_>>()[..],
        ) {
            if name.ident == "as_ref" && self.types.contains(&ty.ident.to_string()) {
                self.edits.replace(range(&name.ident), "as_path");
                self.done += 1;
            }
        }
        visit::visit_expr_path(self, path);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if self.is_ref(call) {
            self.edits.replace(range(&call.method), "as_path");
            self.done += 1;
        }
        visit::visit_expr_method_call(self, call);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use crate::names::Crate;

    #[test]
    fn a_path_parameter() {
        let from = |parts: &[&str]| {
            let path = parts.iter().map(ToString::to_string).collect();
            Crate {
                imported: std::collections::BTreeMap::from([(
                    "Path".to_string(),
                    BTreeSet::from([path]),
                )])
                .into(),
                ..Crate::default()
            }
        };
        let std = from(&["std", "path", "Path"]);
        let made =
            |text: &str, crates: &Crate| crate::rules::rewrite(text, crates).unwrap().unwrap().text;
        for (rust, wanted) in [
            (
                "fn a<P: AsRef<Path> + Copy>(p: &P) { b(p.as_ref()) }\n",
                "fn a<P: std::path::AsPath + Copy>(p: &P) { b(p.as_path()) }\n",
            ),
            (
                "fn a<P>(p: P, q: Option<u8>) where P: AsRef<std::path::Path> { b(p.as_ref(), q.as_ref()) }\n",
                "fn a<P>(p: P, q: Option<u8>) where P: std::path::AsPath { b(p.as_path(), q.as_ref()) }\n",
            ),
            (
                "fn a(p: impl AsRef<Path>) { fn b(p: Box<u8>) { p.as_ref(); } c(p) }\n",
                "fn a(p: impl std::path::AsPath) { fn b(p: Box<u8>) { p.as_ref(); } c(p) }\n",
            ),
            (
                "impl<P: AsRef<Path>> A<P> { fn b(p: P) { p.as_ref(); } }\n",
                "impl<P: std::path::AsPath> A<P> { fn b(p: P) { p.as_path(); } }\n",
            ),
            (
                "struct S<P: AsRef<Path>>(P);\nfn a<P: AsRef<Path>>(p: P) { let _ = format!(\"{}\", p.as_ref().display()); P::as_ref(&p); }\n",
                "struct S<P: std::path::AsPath>(P);\nfn a<P: std::path::AsPath>(p: P) { let _ = format!(\"{}\", p.as_path().display()); P::as_path(&p); }\n",
            ),
            (
                "fn a<P: AsRef<Path>>(p: P) { if let Some(p) = b { p.as_ref(); } else { p.as_ref(); }\nlet p = p.as_ref();\np.as_ref(); }\n",
                "fn a<P: std::path::AsPath>(p: P) { if let Some(p) = b { p.as_ref(); } else { p.as_path(); }\nlet p = p.as_path();\np.as_path(); }\n",
            ),
            (
                "trait T where Self: AsRef<Path> { fn a(&self) { self.as_ref(); } }\n",
                "trait T where Self: AsRef<Path> { fn a(&self) { self.as_ref(); } }\n",
            ),
            // An inner item has parameters of its own.
            (
                "fn a<P: AsRef<Path>>(p: P) { struct Q; impl Q { fn g<P: AsRef<str>>(p: P) { p.as_ref(); } }\nlet q = &p; q.as_ref(); (&p).as_ref(); b(|k: &P| k.as_ref()); }\n",
                "fn a<P: std::path::AsPath>(p: P) { struct Q; impl Q { fn g<P: AsRef<str>>(p: P) { p.as_ref(); } }\nlet q = &p; q.as_path(); (&p).as_path(); b(|k: &P| k.as_path()); }\n",
            ),
            (
                "impl<P: AsRef<Path>> A<P> { fn b<P: AsRef<str>>(p: P) { p.as_ref(); } }\n",
                "impl<P: std::path::AsPath> A<P> { fn b<P: AsRef<str>>(p: P) { p.as_ref(); } }\n",
            ),
            (
                "fn a<P: AsRef<Path> + AsRef<str>>(p: P) { let s: &str = p.as_ref(); }\n",
                "fn a<P: std::path::AsPath + AsRef<str>>(p: P) { let s: &str = p.as_ref(); }\n",
            ),
            // What has the name later is something else.
            (
                "fn a<P: AsRef<Path>>(p: P) { { let p = Some(p.as_ref()); p.as_ref(); }\nb(|p: C| p.as_ref()); for p in q { p.as_ref(); }\nmatch q { Some(p) => p.as_ref(), _ => p.as_ref() } }\n",
                "fn a<P: std::path::AsPath>(p: P) { { let p = Some(p.as_path()); p.as_ref(); }\nb(|p: C| p.as_ref()); for p in q { p.as_ref(); }\nmatch q { Some(p) => p.as_ref(), _ => p.as_path() } }\n",
            ),
        ] {
            assert_eq!(made(rust, &std), wanted, "from {rust}");
        }
        // Of another crate.
        let rust = "fn a<P: AsRef<Path>>(p: P) { b(p.as_ref()) }\n";
        assert_eq!(made(rust, &from(&["other", "Path"])), rust);
    }
}
