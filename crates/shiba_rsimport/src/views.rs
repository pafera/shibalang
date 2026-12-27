//! R50: `Path` and `OsStr` are views passed by value here, so what takes a reference to a
//! key, `Path::new` of an `OsStr`, `&*path` and `.as_ref()` to them are written another way.

use syn::visit::{self, Visit};
use syn::{Expr, Pat, Type, UnOp};

use crate::edits::Edits;
use crate::kinds::Kinds;
use crate::names::Crate;
use crate::rules::{arguments, count, range, Rewritten};

const RULE: &str = "R50 paths and names as views";

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    Views {
        text,
        kinds: Kinds::of(file, crates),
        names: ["OsStr", "OsString", "var_os"]
            .iter()
            .any(|word| text.contains(word)),
        edits,
        out,
    }
    .visit_file(file);
}

struct Views<'a> {
    text: &'a str,
    kinds: Kinds<'a>,
    /// Whether the file has to do with `OsStr`.
    names: bool,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

/// What an `.as_ref()` is to give.
#[derive(Clone, Copy, PartialEq)]
enum View {
    Path,
    OsStr,
}

fn bare(mut value: &Expr) -> &Expr {
    loop {
        value = match value {
            Expr::Paren(inner) => &inner.expr,
            Expr::Reference(inner) if inner.mutability.is_none() => &inner.expr,
            _ => return value,
        };
    }
}

/// `Path::new(x)`: its path and `x`.
fn path_of(value: &Expr) -> Option<(&syn::ExprPath, &Expr)> {
    let Expr::Call(call) = value else {
        return None;
    };
    let Expr::Path(callee) = &*call.func else {
        return None;
    };
    let mut parts = callee.path.segments.iter().rev();
    let is = parts.next()?.ident == "new" && parts.next()?.ident == "Path";
    (is && call.args.len() == 1).then(|| (callee, &call.args[0]))
}

/// The view in `Vec<&Path>` or `[&OsStr; 3]`.
fn of_views(ty: &Type) -> Option<View> {
    let inner = match ty {
        Type::Array(list) => &*list.elem,
        Type::Slice(list) => &*list.elem,
        Type::Reference(inner) => return of_views(&inner.elem),
        Type::Path(path) => {
            let last = path
                .path
                .segments
                .last()
                .filter(|last| last.ident == "Vec")?;
            let syn::PathArguments::AngleBracketed(list) = &last.arguments else {
                return None;
            };
            match list.args.first()? {
                syn::GenericArgument::Type(ty) => ty,
                _ => return None,
            }
        }
        _ => return None,
    };
    let Type::Reference(inner) = inner else {
        return None;
    };
    let Type::Path(path) = &*inner.elem else {
        return None;
    };
    match path.path.segments.last()?.ident.to_string().as_str() {
        "Path" => Some(View::Path),
        "OsStr" => Some(View::OsStr),
        _ => None,
    }
}

impl Views<'_> {
    fn count(&mut self) {
        count(&mut self.out.counts, RULE, 1);
    }

    /// Whether `value` is a `&Path` or `&OsStr`.
    fn is_view(&self, value: &Expr) -> bool {
        self.kinds.view(value, "Path") || self.kinds.view(value, "OsStr")
    }

    /// Whether `value` is an `OsStr` or `OsString`; `None` when nothing tells.
    fn is_name(&self, value: &Expr) -> Option<bool> {
        let value = bare(value);
        if let Expr::MethodCall(call) = value {
            match call.method.to_string().as_str() {
                "as_os_str" | "to_os_string" => return Some(true),
                "as_str" | "to_string" | "to_owned" | "trim" | "to_string_lossy" => {
                    return Some(false)
                }
                _ => {}
            }
        }
        if self.kinds.is(value, "OsString") || self.kinds.is(value, "OsStr") {
            return Some(true);
        }
        let text = matches!(value, Expr::Lit(_) | Expr::Macro(_) | Expr::Index(_))
            || self.kinds.is(value, "String")
            || self.kinds.is(value, "str");
        (text || !self.names).then_some(false)
    }

    /// `Path::new(name)` keeps a name that is not UTF-8 only as a `PathBuf`.
    fn owned(&mut self, value: &Expr, sure: bool, before: &str) {
        let Some((callee, given)) = path_of(value) else {
            return;
        };
        let is = self.is_name(given);
        if is == Some(true) || is.is_none() && !sure {
            self.edits
                .replace(range(callee), format!("{before}std::path::PathBuf::from"));
            self.count();
        }
    }

    /// Each `x.as_ref()` that `value` gives as an element.
    fn elements(&mut self, value: &Expr, view: View) {
        match value {
            Expr::Reference(inner) => self.elements(&inner.expr, view),
            Expr::Array(list) => {
                for element in &list.elems {
                    self.element(element, view);
                }
            }
            Expr::Macro(call) if call.mac.path.is_ident("vec") => {
                for element in &arguments(&call.mac) {
                    self.element(element, view);
                }
            }
            Expr::MethodCall(call) if call.method == "collect" => {
                if let Expr::MethodCall(map) = &*call.receiver {
                    if let (true, Some(Expr::Closure(work))) =
                        (map.method == "map", map.args.first())
                    {
                        self.element(&work.body, view);
                    }
                }
            }
            _ => {}
        }
    }

    fn element(&mut self, value: &Expr, view: View) {
        let Expr::MethodCall(call) = value else {
            return;
        };
        if call.method != "as_ref" || !call.args.is_empty() {
            return;
        }
        let end = range(&*call.receiver).end;
        if let Expr::Lit(_) = &*call.receiver {
            let made = match view {
                View::Path => "std::path::Path::new(",
                View::OsStr => "std::ffi::OsStr::new(",
            };
            self.edits.before(range(value).start, made);
            self.edits.replace(end..range(value).end, ")");
        } else {
            let name = match view {
                View::Path => "as_path",
                View::OsStr => "as_os_str",
            };
            self.edits.replace(range(&call.method), name);
        }
        self.count();
    }

    /// What `f` takes by reference.
    fn given(&mut self, value: &Expr) {
        self.owned(value, true, "&");
        let Expr::Reference(inner) = value else {
            return;
        };
        if inner.mutability.is_none()
            && matches!(&*inner.expr, Expr::Path(_) | Expr::Field(_))
            && self.kinds.is(&inner.expr, "TempPath")
        {
            let place = range(value);
            self.edits
                .replace(place.start..range(&*inner.expr).start, "");
            self.edits.after(place.end, ".as_path()");
            self.count();
        }
    }
}

/// The `s` of `Component::Normal(s)`.
fn normal(pattern: &Pat) -> Option<&syn::Ident> {
    let pattern = match pattern {
        Pat::Guard(guarded) => &*guarded.pat,
        _ => pattern,
    };
    let Pat::TupleStruct(of) = pattern else {
        return None;
    };
    let mut parts = of.path.segments.iter().rev();
    let is = parts.next()?.ident == "Normal" && parts.next()?.ident == "Component";
    match of.elems.first() {
        Some(Pat::Ident(name)) if is && name.subpat.is_none() => Some(&name.ident),
        _ => None,
    }
}

/// Each `name` that a call is given in `body`: a path's part is a `&str` here.
fn parts(name: &syn::Ident, body: &Expr, found: &mut Vec<std::ops::Range<usize>>) {
    struct Given<'a>(&'a syn::Ident, &'a mut Vec<std::ops::Range<usize>>);
    impl Given<'_> {
        fn add<'e>(&mut self, all: impl Iterator<Item = &'e Expr>) {
            for one in all {
                if matches!(one, Expr::Path(path) if path.path.is_ident(self.0)) {
                    self.1.push(range(one));
                }
            }
        }
    }
    impl<'ast> Visit<'ast> for Given<'_> {
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            self.add(call.args.iter());
            visit::visit_expr_call(self, call);
        }
        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            self.add(call.args.iter());
            visit::visit_expr_method_call(self, call);
        }
    }
    Given(name, found).visit_expr(body);
}

fn is_os_str(bound: &syn::TypeParamBound) -> bool {
    let syn::TypeParamBound::Trait(bound) = bound else {
        return false;
    };
    let Some(last) = bound.path.segments.last() else {
        return false;
    };
    let syn::PathArguments::AngleBracketed(of) = &last.arguments else {
        return false;
    };
    last.ident == "AsRef"
        && matches!(of.args.first(), Some(syn::GenericArgument::Type(Type::Path(ty)))
            if ty.path.segments.last().is_some_and(|last| last.ident == "OsStr"))
}

impl Views<'_> {
    /// `name: impl AsRef<OsStr>`: the trait is `AsOsStr` here.
    fn names_of(&mut self, signature: &syn::Signature, block: &syn::Block) {
        let mut names = Vec::new();
        let mut params = Vec::new();
        for param in signature.generics.type_params() {
            let rules = signature.generics.where_clause.iter();
            let rules = rules
                .flat_map(|rules| &rules.predicates)
                .filter_map(|rule| match rule {
                    syn::WherePredicate::Type(rule) => Some(rule),
                    _ => None,
                })
                .filter(|rule| matches!(&rule.bounded_ty, Type::Path(ty) if ty.path.is_ident(&param.ident)));
            let bounds = param
                .bounds
                .iter()
                .chain(rules.flat_map(|rule| &rule.bounds));
            for bound in bounds.filter(|bound| is_os_str(bound)) {
                self.edits.replace(range(bound), "std::ffi::AsOsStr");
                self.count();
                params.push(param.ident.to_string());
            }
        }
        for input in &signature.inputs {
            let syn::FnArg::Typed(input) = input else {
                continue;
            };
            let Pat::Ident(name) = &*input.pat else {
                continue;
            };
            let mut ty = &*input.ty;
            while let Type::Reference(inner) = ty {
                ty = &inner.elem;
            }
            let is = match ty {
                Type::ImplTrait(ty) => {
                    let found: Vec<_> = ty.bounds.iter().filter(|bound| is_os_str(bound)).collect();
                    for bound in &found {
                        self.edits.replace(range(*bound), "std::ffi::AsOsStr");
                        self.count();
                    }
                    !found.is_empty()
                }
                Type::Path(ty) => {
                    (ty.path.get_ident()).is_some_and(|name| params.contains(&name.to_string()))
                }
                _ => false,
            };
            if is {
                names.push(name.ident.clone());
            }
        }
        struct AsRefs<'a, 'b>(&'a [syn::Ident], &'a mut Views<'b>);
        impl<'ast> Visit<'ast> for AsRefs<'_, '_> {
            fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
                let own = matches!(&*call.receiver, Expr::Path(path)
                    if self.0.iter().any(|name| path.path.is_ident(name)));
                if own && call.method == "as_ref" {
                    self.1.edits.replace(range(&call.method), "as_os_str");
                }
                visit::visit_expr_method_call(self, call);
            }
        }
        if !names.is_empty() {
            AsRefs(&names, self).visit_block(block);
        }
    }

    fn normal(&mut self, pattern: &Pat, body: &Expr) {
        let Some(name) = normal(pattern) else {
            return;
        };
        let mut found = Vec::new();
        parts(name, body, &mut found);
        for place in found {
            self.edits
                .replace(place, format!("std::ffi::OsStr::new({name})"));
            self.count();
        }
    }
}

impl<'ast> Visit<'ast> for Views<'_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.names_of(&item.sig, &item.block);
        visit::visit_item_fn(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.names_of(&item.sig, &item.block);
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.normal(&arm.pat, &arm.body);
        visit::visit_arm(self, arm);
    }

    fn visit_expr_binary(&mut self, both: &'ast syn::ExprBinary) {
        // `path.file_name() == Some(OsStr::new("x"))`: here it gives text.
        if matches!(both.op, syn::BinOp::Eq(_) | syn::BinOp::Ne(_)) {
            for (one, other) in [(&both.left, &both.right), (&both.right, &both.left)] {
                let part = matches!(bare(one), Expr::MethodCall(call)
                    if call.args.is_empty()
                        && ["file_name", "extension", "file_stem"].iter().any(|name| call.method == name));
                let (true, Expr::Call(some)) = (part, bare(other)) else {
                    continue;
                };
                let (Expr::Path(path), Some(Expr::Call(made))) = (&*some.func, some.args.first())
                else {
                    continue;
                };
                let name = self.text[range(&*made.func)].replace(' ', "");
                let new = name == "OsStr::new" || name.ends_with("::OsStr::new");
                if let (true, true, Some(given)) =
                    (path.path.is_ident("Some"), new, made.args.first())
                {
                    let (whole, given) = (range(made), range(given));
                    self.edits.replace(whole.start..given.start, "");
                    self.edits.replace(given.end..whole.end, "");
                    self.count();
                    return self.visit_expr(one);
                }
            }
        }
        visit::visit_expr_binary(self, both);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &arguments(call) {
            self.visit_expr(argument);
        }
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let Some(init) = &local.init {
            if let Pat::Type(typed) = &local.pat {
                if let Some(view) = of_views(&typed.ty) {
                    self.elements(&init.expr, view);
                }
            }
            self.owned(&init.expr, true, "&");
        }
        visit::visit_local(self, local);
    }

    fn visit_expr_array(&mut self, list: &'ast syn::ExprArray) {
        // One element says what the others are.
        let name = |value: &Expr| {
            matches!(value, Expr::MethodCall(call) if call.method == "as_os_str")
                || matches!(value, Expr::Call(call)
                    if !range(&*call.func).is_empty()
                        && self.text[range(&*call.func)].ends_with("OsStr::new"))
        };
        if list.elems.iter().any(name) {
            for element in &list.elems {
                self.element(element, View::OsStr);
            }
        }
        visit::visit_expr_array(self, list);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let name = call.method.to_string();
        if let (
            "get" | "get_mut" | "get_key_value" | "remove" | "remove_entry" | "contains"
            | "contains_key" | "take",
            1,
        ) = (name.as_str(), call.args.len())
        {
            if self.is_view(&call.args[0]) {
                self.edits.before(range(&call.args[0]).start, "&");
                self.count();
            }
        }
        self.owned(&call.receiver, false, "");
        for given in &call.args {
            self.given(given);
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        let splits = matches!(&*call.func, Expr::Path(path)
            if path.path.segments.last().is_some_and(|last| last.ident == "split_paths"));
        for given in &call.args {
            if splits && self.is_view(given) {
                self.edits.before(range(given).start, "&");
                self.count();
            } else {
                self.given(given);
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_reference(&mut self, value: &'ast syn::ExprReference) {
        if let (None, Expr::Unary(inner)) = (&value.mutability, &*value.expr) {
            let view = |kinds: &Kinds, name| kinds.is(&inner.expr, name);
            if matches!(inner.op, UnOp::Deref(_)) && matches!(&*inner.expr, Expr::Path(_)) {
                let new = if view(&self.kinds, "PathBuf") {
                    Some("as_path")
                } else if view(&self.kinds, "OsString") {
                    Some("as_os_str")
                } else {
                    None
                };
                if let Some(new) = new {
                    let name = &self.text[range(&*inner.expr)];
                    self.edits.replace(range(value), format!("{name}.{new}()"));
                    self.count();
                    return;
                }
            }
        }
        visit::visit_expr_reference(self, value);
    }
}
