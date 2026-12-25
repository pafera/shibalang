//! R43: `maxminddb`'s `path!` as the array it makes, and a record read as `&str` as the
//! method that borrows, for shiba's `Deserialize` makes no borrowed values.

use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, ExprMethodCall, GenericArgument, PathArguments, Token, Type};

use crate::calls;
use crate::edits::Edits;
use crate::names::Crate;
use crate::rules::{arguments, count, range, Rewritten};

const RULE: &str = "R43 maxminddb";

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if !crates.standing.contains("maxminddb") {
        return;
    }
    let mut own = Methods(Vec::new());
    own.visit_file(file);
    let mut calls = Borrowed {
        edits,
        out,
        done: Vec::new(),
        own: own.0,
    };
    calls.visit_file(file);
    for found in calls::of_these(text, file, crates, "maxminddb", &["path"]) {
        let (Some(group), "path") = (found.given, found.name.as_str()) else {
            continue;
        };
        let elements = Punctuated::<Expr, Token![,]>::parse_terminated;
        let Ok(elements) = syn::parse::Parser::parse2(elements, group.stream()) else {
            continue;
        };
        edits.replace(found.start..group.span_open().byte_range().end, "[");
        for one in &elements {
            let place = one.span().byte_range();
            edits.before(place.start, format!("{}::PathElement::from(", found.head));
            edits.after(place.end, ")");
        }
        edits.replace(group.span_close().byte_range(), "]");
        count(&mut out.counts, RULE, 1);
    }
}

struct Borrowed<'e, 'o> {
    edits: &'e mut Edits,
    out: &'o mut Rewritten,
    /// The method names already changed.
    done: Vec<usize>,
    /// The methods the file defines: a call may be to one of these.
    own: Vec<String>,
}

struct Methods(Vec<String>);

impl<'ast> Visit<'ast> for Methods {
    fn visit_impl_item_fn(&mut self, method: &'ast syn::ImplItemFn) {
        self.0.push(method.sig.ident.to_string());
    }
}

impl Borrowed<'_, '_> {
    fn change(&mut self, call: &ExprMethodCall) {
        let name = range(&call.method);
        let new = match (call.method.to_string().as_str(), call.args.len()) {
            ("decode", 0) => "decode_str",
            ("decode_path", 1) => "decode_path_str",
            _ => return,
        };
        if self.done.contains(&name.start) || self.own.iter().any(|own| call.method == own) {
            return;
        }
        self.done.push(name.start);
        let end = (call.turbofish.as_ref()).map_or(name.end, |types| range(types).end);
        self.edits.replace(name.start..end, new);
        count(&mut self.out.counts, RULE, 1);
    }
}

impl<'ast> Visit<'ast> for Borrowed<'_, '_> {
    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &arguments(call) {
            Borrowed::visit_expr(self, argument);
        }
    }

    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        let types = call.turbofish.as_ref().map(|types| &types.args);
        if let Some(GenericArgument::Type(one)) = types.and_then(|types| types.first()) {
            if is_str(one) {
                self.change(call);
            }
        }
        visit::visit_expr_method_call(self, call);
    }

    /// `let name: Option<&str> = found.decode_path(..)?`.
    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let (syn::Pat::Type(typed), Some(init)) = (&local.pat, &local.init) {
            if holds_str(&typed.ty) {
                if let Some(call) = decoded(&init.expr) {
                    self.change(call);
                }
            }
        }
        visit::visit_local(self, local);
    }

    /// `fn name(..) -> Result<Option<&str>, E> { found.decode_path(..) }`.
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if let (syn::ReturnType::Type(_, ty), Some(syn::Stmt::Expr(last, None))) =
            (&item.sig.output, item.block.stmts.last())
        {
            if holds_str(ty) {
                if let Some(call) = decoded(last) {
                    self.change(call);
                }
            }
        }
        visit::visit_item_fn(self, item);
    }
}

fn is_str(ty: &Type) -> bool {
    matches!(ty, Type::Reference(of) if matches!(&*of.elem, Type::Path(path) if path.path.is_ident("str")))
}

/// Whether the type is `&str` in an `Option` or a `Result` of one.
fn holds_str(ty: &Type) -> bool {
    let Type::Path(path) = ty else {
        return is_str(ty);
    };
    let Some(last) = path.path.segments.last() else {
        return false;
    };
    match &last.arguments {
        PathArguments::AngleBracketed(given)
            if last.ident == "Option" || last.ident == "Result" =>
        {
            matches!(given.args.first(), Some(GenericArgument::Type(one)) if holds_str(one))
        }
        _ => false,
    }
}

/// The call whose value `expr` is, through `?` and the likes of `unwrap`.
fn decoded(expr: &Expr) -> Option<&ExprMethodCall> {
    match expr {
        Expr::Try(inner) => decoded(&inner.expr),
        Expr::MethodCall(call) if call.turbofish.is_none() => {
            match call.method.to_string().as_str() {
                "decode" | "decode_path" => Some(call),
                "unwrap" | "expect" | "unwrap_or" | "unwrap_or_default" | "ok" | "map_err"
                | "flatten" => decoded(&call.receiver),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(text: &str) -> String {
        let mut crates = Crate::default();
        crates.crates.insert("maxminddb".into(), "maxminddb".into());
        crates.standing.insert("maxminddb".into());
        let new = crate::rules::rewrite(text, &crates).unwrap();
        new.unwrap().text
    }

    #[test]
    fn a_path_is_an_array() {
        assert_eq!(
            after("fn f() { g(&maxminddb::path![\"a\", -1, n + 1]); }\n"),
            "fn f() { g(&[maxminddb::PathElement::from(\"a\"), \
             maxminddb::PathElement::from(-1), maxminddb::PathElement::from(n + 1)]); }\n"
        );
        assert_eq!(
            after("use maxminddb::{path, Reader};\nfn f() { g(&path!(\"a\")); }\n"),
            "use maxminddb::Reader;\nfn f() { g(&[maxminddb::PathElement::from(\"a\")]); }\n"
        );
        assert_eq!(
            after("use maxminddb::{path, Reader};\nfn f(path: u8) { g(path); }\n"),
            "use maxminddb::Reader;\nfn f(path: u8) { g(path); }\n"
        );
        let own = "macro_rules! path { ($a:expr) => { $a }; }\nfn f() { path!(1); }\n";
        assert!(after(own).contains("path!(1)"));
        assert!(after(&format!("use maxminddb::*;\n{own}")).contains("path!(1)"));
    }

    #[test]
    fn text_is_borrowed() {
        for (old, new) in [
            ("r.decode_path::<&str>(&p)?", "r.decode_path_str(&p)?"),
            ("r.decode::<&'a str>()?", "r.decode_str()?"),
            ("r.decode::<String>()?", "r.decode::<String>()?"),
            (
                "f!(\"{}\", g(r.decode::<&str>()))",
                "f!(\"{}\", g(r.decode_str()))",
            ),
        ] {
            assert_eq!(
                after(&format!(
                    "use maxminddb::Reader;\nfn f() {{ let a = {old}; }}\n"
                )),
                format!("use maxminddb::Reader;\nfn f() {{ let a = {new}; }}\n")
            );
        }
        for (ty, new) in [("Option<&str>", "_str"), ("Option<String>", "")] {
            let of = |end: &str| {
                format!(
                    "use maxminddb::Reader;\nfn f() {{ let a: {ty} = \
                     r.decode_path{end}(&p).unwrap(); }}\n"
                )
            };
            assert_eq!(after(&of("")), of(new));
        }
        let of = |end: &str| {
            format!(
                "use maxminddb::LookupResult;\nfn f(r: &R) -> Result<Option<&str>, E> {{\n    \
                 r.decode_path{end}(&p)\n}}\n"
            )
        };
        assert_eq!(after(&of("")), of("_str"));
        let own = "use maxminddb::Reader;\nimpl T { fn decode(&self) -> u8 { 1 } }\n\
                   fn f() { let a: &str = t.decode().unwrap(); }\n";
        assert!(after(own).contains("t.decode()"));
    }
}
