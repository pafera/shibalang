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
        match value {
            Expr::Path(_) => self
                .kinds
                .declared(value)
                .is_some_and(|ty| matches!(ty.rsplit("::").next(), Some("Path" | "OsStr"))),
            Expr::MethodCall(call) => {
                call.args.is_empty() && (call.method == "as_path" || call.method == "as_os_str")
            }
            _ => path_of(value).is_some(),
        }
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

impl<'ast> Visit<'ast> for Views<'_> {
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
                    if range(&*call.func).len() > 0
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
