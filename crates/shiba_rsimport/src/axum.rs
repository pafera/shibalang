//! R39: what the macros of `axum` make: `#[derive(FromRef)]` as its impls. `#[debug_handler]`
//! and `#[debug_middleware]` only check, and go. What a panic handler looks into is always a
//! `String`.

use quote::ToTokens;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{count, range, whole_line, Rewritten};

const RULE: &str = "R39 axum";
const CHECKS: [&str; 2] = ["debug_handler", "debug_middleware"];

type Paths = syn::punctuated::Punctuated<syn::Path, syn::Token![,]>;

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if !["axum", "tower-http"]
        .iter()
        .any(|name| crates.standing.contains(*name))
    {
        return;
    }
    let uses = names::uses(file);
    let mut named = Vec::new();
    for item in &uses {
        for leaf in &item.leaves {
            if (leaf.path.first()).is_some_and(|head| crates.package(head) == Some("axum")) {
                named.push((leaf.local().to_string(), leaf.path.clone()));
            }
        }
        if let [leaf] = item.leaves.as_slice() {
            if checks(&leaf.path, crates) {
                edits.replace(whole_line(text, item.place.clone()), "");
            }
        }
    }
    Macros {
        text,
        crates,
        named,
        payloads: Vec::new(),
        edits,
        out,
    }
    .visit_file(file);
}

fn checks(path: &[String], crates: &Crate) -> bool {
    matches!(path, [head, name]
        if crates.package(head) == Some("axum") && CHECKS.contains(&name.as_str()))
}

/// `Box<dyn Any ..>`.
fn is_payload(ty: &syn::Type) -> bool {
    let syn::Type::Path(path) = ty else {
        return false;
    };
    let Some(syn::PathSegment {
        ident,
        arguments: syn::PathArguments::AngleBracketed(given),
    }) = path.path.segments.last()
    else {
        return false;
    };
    let Some(syn::GenericArgument::Type(syn::Type::TraitObject(object))) = given.args.first()
    else {
        return false;
    };
    ident == "Box"
        && object.bounds.iter().any(|bound| {
            matches!(bound, syn::TypeParamBound::Trait(bound)
                if bound.path.segments.last().is_some_and(|last| last.ident == "Any"))
        })
}

fn typed(input: &syn::FnArg) -> Option<&syn::PatType> {
    match input {
        syn::FnArg::Typed(typed) => Some(typed),
        syn::FnArg::Receiver(_) => None,
    }
}

struct Macros<'a> {
    text: &'a str,
    crates: &'a Crate,
    /// What `use` brings in from the crate, and from where.
    named: Vec<(String, Vec<String>)>,
    /// The `Box<dyn Any ..>` arguments of the functions around.
    payloads: Vec<String>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

impl Macros<'_> {
    /// `path` from the crate's name on, if it is of the crate.
    fn full(&self, path: &syn::Path) -> Option<Vec<String>> {
        let mut parts: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        let local = self.named.iter().find(|(local, _)| *local == parts[0]);
        if let Some((_, from)) = local {
            parts.splice(..1, from.iter().cloned());
        }
        (self.crates.package(&parts[0]) == Some("axum")).then_some(parts)
    }

    /// Visit a function with `inputs` by `visit`.
    fn within<'b>(
        &mut self,
        inputs: impl Iterator<Item = &'b syn::PatType>,
        visit: impl FnOnce(&mut Self),
    ) {
        let before = self.payloads.len();
        for input in inputs {
            if let (syn::Pat::Ident(name), true) = (&*input.pat, is_payload(&input.ty)) {
                self.payloads.push(name.ident.to_string());
            }
        }
        visit(self);
        self.payloads.truncate(before);
    }

    fn attributes(&mut self, attributes: &[syn::Attribute]) {
        for one in attributes {
            if self
                .full(one.path())
                .is_some_and(|path| checks(&path, self.crates))
            {
                self.edits.replace(whole_line(self.text, range(one)), "");
                count(&mut self.out.counts, RULE, 1);
            }
        }
    }

    /// `#[derive(FromRef)]`: `item` gives a clone of each field.
    fn derive_from_ref(&mut self, item: &syn::ItemStruct) {
        let found = (item.attrs.iter())
            .filter(|one| one.path().is_ident("derive"))
            .find_map(|one| {
                let list = one.parse_args_with(Paths::parse_terminated).ok()?;
                let at = (list.iter()).position(|path| {
                    path.segments.last().is_some_and(|it| it.ident == "FromRef")
                })?;
                let path = self.full(&list[at])?;
                Some((one, list, at, path))
            });
        let Some((attribute, list, at, path)) = found else {
            return;
        };
        if !item.generics.params.is_empty() {
            return self.out.findings.push((
                attribute.span().start().line,
                "`FromRef` of a generic type is not derived: write its impls".to_string(),
            ));
        }
        let rest: Vec<String> = (list.iter().enumerate())
            .filter(|(other, _)| *other != at)
            .map(|(_, path)| self.text[range(path)].to_string())
            .collect();
        if rest.is_empty() {
            self.edits
                .replace(whole_line(self.text, range(attribute)), "");
        } else {
            self.edits
                .replace(range(attribute), format!("#[derive({})]", rest.join(", ")));
        }
        let (head, of) = (&path[0], &item.ident);
        let mut impls = String::new();
        for (index, field) in item.fields.iter().enumerate() {
            let own = |one: &&syn::Attribute| one.path().is_ident("from_ref");
            let skips = field.attrs.iter().filter(own).any(|one| {
                (one.meta.require_list()).is_ok_and(|given| given.tokens.to_string() == "skip")
            });
            for one in field.attrs.iter().filter(own) {
                self.edits.replace(whole_line(self.text, range(one)), "");
            }
            if skips {
                continue;
            }
            let name = field
                .ident
                .as_ref()
                .map_or(index.to_string(), ToString::to_string);
            let ty = &self.text[range(&field.ty)];
            let cfg: String = (field.attrs.iter())
                .filter(|one| one.path().is_ident("cfg"))
                .map(|one| format!("{}\n", one.to_token_stream()))
                .collect();
            impls.push_str(&format!(
                "\n\n{cfg}impl {head}::extract::FromRef<{of}> for {ty} {{\n    fn from_ref(input: &{of}) -> Self {{\n        input.{name}.clone()\n    }}\n}}"
            ));
        }
        self.edits.after(range(item).end, impls);
        count(&mut self.out.counts, RULE, 1);
    }
}

impl<'ast> Visit<'ast> for Macros<'_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.attributes(&item.attrs);
        self.within(item.sig.inputs.iter().filter_map(typed), |this| {
            visit::visit_item_fn(this, item);
        });
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.attributes(&item.attrs);
        self.within(item.sig.inputs.iter().filter_map(typed), |this| {
            visit::visit_impl_item_fn(this, item);
        });
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        let inputs = closure.inputs.iter().filter_map(|input| match input {
            syn::Pat::Type(typed) => Some(typed),
            _ => None,
        });
        self.within(inputs, |this| visit::visit_expr_closure(this, closure));
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let known = matches!(&*call.receiver, syn::Expr::Path(path)
            if path.path.get_ident().is_some_and(|name| self.payloads.contains(&name.to_string())));
        if known && ["downcast_ref", "is"].contains(&call.method.to_string().as_str()) {
            let given = call.turbofish.as_ref().and_then(|given| given.args.first());
            if let Some(syn::GenericArgument::Type(syn::Type::Reference(text))) = given {
                self.edits.replace(range(text), "String");
                count(&mut self.out.counts, RULE, 1);
            }
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.derive_from_ref(item);
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    fn after(text: &str) -> String {
        let mut crates = Crate::default();
        for name in ["axum", "tokio", "futures", "tower"] {
            crates.standing.insert(name.into());
            crates.crates.insert(name.into(), name.into());
        }
        crate::rules::rewrite(text, &crates).unwrap().unwrap().text
    }

    #[test]
    fn a_state_gives_its_fields() {
        let new = after(
            "use axum::extract::FromRef;\n#[derive(Clone, FromRef)]\nstruct S {\n    db: Db,\n    \
             #[from_ref(skip)]\n    b: u8,\n}\n",
        );
        assert_eq!(
            new,
            "use axum::extract::FromRef;\n#[derive(Clone)]\nstruct S {\n    db: Db,\n    b: u8,\n}\n\n\
             impl axum::extract::FromRef<S> for Db {\n    fn from_ref(input: &S) -> Self {\n        \
             input.db.clone()\n    }\n}\n"
        );
    }

    #[test]
    fn a_check_goes() {
        let new = after(
            "use axum::debug_handler;\n#[debug_handler]\nasync fn f() {}\n#[axum::debug_handler(state = S)]\n\
             async fn g() {}\n#[own::debug_handler]\nfn h() {}\n",
        );
        assert_eq!(
            new,
            "fn f() {}\nfn g() {}\n#[own::debug_handler]\nfn h() {}\n"
        );
    }

    #[test]
    fn a_panic_is_a_string() {
        let new = after(
            "fn f(err: Box<dyn Any + Send>, e: Error) {\n    err.downcast_ref::<&str>();\n    \
             e.downcast_ref::<&str>();\n    g(|e: Box<dyn Any>| e.is::<&'static str>());\n}\n",
        );
        assert_eq!(
            new,
            "fn f(err: Box<dyn Any + Send>, e: Error) {\n    err.downcast_ref::<String>();\n    \
             e.downcast_ref::<&str>();\n    g(|e: Box<dyn Any>| e.is::<String>());\n}\n"
        );
    }

    #[test]
    fn a_handler_does_its_work_when_called() {
        let of = |old: &str| {
            let head = "use axum::{middleware, routing::get, Router};\nasync fn run(a: u8) {}\n";
            let new = after(&format!("{head}fn f(r: Router) {{\n    {old};\n}}\n"));
            let start = new.find("fn f(").unwrap();
            new[start..]
                .lines()
                .nth(1)
                .unwrap()
                .trim()
                .trim_end_matches(';')
                .to_string()
        };
        for (old, new) in [
            (
                "r.route(P, get(|| async { 1 }))",
                "r.route(P, get(|| { 1 }))",
            ),
            (
                "get(run).post(|a: u8| async move { a })",
                "get(run).post(move |a: u8| { a })",
            ),
            (
                "middleware::from_fn(|a| run(a))",
                "middleware::from_fn(|a| run(a))",
            ),
            (
                "ws.on_upgrade(move |s| run(s))",
                "ws.on_upgrade(move |s| run(s))",
            ),
            (
                "futures::stream::unfold(0, |n| async move { None })",
                "futures::stream::unfold(0, move |n| { None })",
            ),
            (
                "tower::service_fn(|r| async move { r })",
                "tower::service_fn(move |r| { r })",
            ),
            ("own(|| async { 1 })", "own(|| || { 1 })"),
            ("axum::serve(l, r).await", "axum::serve(l, r).wait_task()"),
            (
                "axum::body::to_bytes(b, 1).await",
                "axum::body::to_bytes(b, 1)",
            ),
        ] {
            assert_eq!(of(old), new, "{old}");
        }
    }
}
