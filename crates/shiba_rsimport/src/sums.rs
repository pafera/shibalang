//! Where integers may overflow and where a shift may be too wide: there Rust's release build
//! goes on, and shiba does something else (docs/design/importer.md §7).

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{BinOp, Expr, Lit, UnOp};

use crate::behaviour::{bare, Found};
use crate::names::Crate;
use crate::rules::arguments;

pub const OVERFLOW: &str =
    "Integer overflow panics in a release build too: where it was meant to wrap, write \
     `wrapping_add` and the like, or `overflow-checks = false` in `[profile.release]`";
pub const SHIFT: &str = "A shift by the type's width or more does not panic";

/// The places in `file`. `checked`: Rust's release build panics too.
pub fn find(file: &syn::File, crates: &Crate, checked: bool) -> Found {
    let mut words = std::collections::BTreeSet::new();
    crate::names::words(quote::ToTokens::to_token_stream(file), &mut words);
    let mut sums = Sums {
        crates,
        checked,
        ops: words.contains("ops"),
        generic: false,
        found: Vec::new(),
    };
    sums.visit_file(file);
    sums.found.sort();
    sums.found.dedup();
    sums.found
}

struct Sums<'a> {
    crates: &'a Crate,
    checked: bool,
    /// Whether the file names `std::ops`: `a.add(1)` may be a sum.
    ops: bool,
    /// Whether the code around is for more than one type.
    generic: bool,
    found: Found,
}

/// Whether `value` is surely no integer that is read when the program runs: a literal, or a
/// text or a float.
fn is_literal(value: &Expr) -> bool {
    match bare(value) {
        Expr::Lit(value) => !matches!(value.lit, Lit::Verbatim(_)),
        Expr::Unary(value) if matches!(value.op, UnOp::Neg(_)) => is_literal(&value.expr),
        _ => false,
    }
}

/// Whether `value` is a text or a float, so that a sum with it is no integer's.
fn is_other(value: &Expr) -> bool {
    match bare(value) {
        Expr::Lit(value) => match &value.lit {
            Lit::Str(_) | Lit::Float(_) => true,
            Lit::Int(value) => matches!(value.suffix(), "f32" | "f64"),
            _ => false,
        },
        Expr::Unary(value) => is_other(&value.expr),
        Expr::Reference(value) => is_other(&value.expr),
        Expr::Cast(value) => {
            matches!(&*value.ty, syn::Type::Path(ty) if ty.path.is_ident("f32") || ty.path.is_ident("f64"))
        }
        Expr::Binary(value)
            if matches!(value.op, BinOp::Add(_) | BinOp::Sub(_) | BinOp::Mul(_)) =>
        {
            is_other(&value.left) || is_other(&value.right)
        }
        _ => false,
    }
}

impl Sums<'_> {
    fn overflow(&mut self, line: usize) {
        if !self.checked {
            self.found.push((line, OVERFLOW.to_string()));
        }
    }

    fn shift(&mut self, line: usize) {
        self.found.push((line, SHIFT.to_string()));
    }

    /// A macro's own syntax: what looks like a sum may be one.
    fn tokens(&mut self, tokens: TokenStream) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let mark = |at: usize| match tokens.get(at) {
            Some(TokenTree::Punct(mark)) => Some(mark.as_char()),
            _ => None,
        };
        // The `<` that are open: `>>` ends two of a type.
        let mut open = 0usize;
        let mut at = 0;
        while let Some(token) = tokens.get(at) {
            let line = token.span().start().line;
            // After a value, so no `*a`, `-1`, `$(..)*` or `+` of a pattern's.
            let after = at > 0
                && match &tokens[at - 1] {
                    TokenTree::Punct(_) => false,
                    TokenTree::Group(_) => at < 2 || mark(at - 2) != Some('$'),
                    TokenTree::Ident(_) | TokenTree::Literal(_) => true,
                };
            let mut width = 1;
            match (token, mark(at), mark(at + 1)) {
                (TokenTree::Group(group), ..) => self.tokens(group.stream()),
                (_, Some('<'), Some('<')) => {
                    self.shift(line);
                    width = 2;
                }
                (_, Some('>'), Some('>')) => {
                    if open < 2 {
                        self.shift(line);
                    }
                    open = open.saturating_sub(2);
                    width = 2;
                }
                (_, Some('-' | '='), Some('>')) => width = 2,
                (_, Some('<'), _) => open += 1,
                (_, Some('>'), _) => open = open.saturating_sub(1),
                (_, Some('+' | '-' | '*'), _) if after => self.overflow(line),
                _ => {}
            }
            at += width;
        }
    }
}

/// Whether `value` is less than the width of any integer.
fn is_narrow(value: &Expr) -> bool {
    matches!(bare(value), Expr::Lit(value)
        if matches!(&value.lit, Lit::Int(value) if value.base10_parse::<u8>().is_ok_and(|by| by < 8)))
}

/// Whether `value` is a range without an end, which goes on after the last number.
fn is_open(value: &Expr) -> bool {
    matches!(bare(value), Expr::Range(range) if range.start.is_some() && range.end.is_none())
}

/// Methods that take a range of places.
const SLICING: [&str; 10] = [
    "copy_within",
    "drain",
    "extract_if",
    "get",
    "get_mut",
    "get_unchecked",
    "get_unchecked_mut",
    "range",
    "replace_range",
    "splice",
];

impl<'ast> Visit<'ast> for Sums<'_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        let has = is_generic(&item.sig);
        self.within(has, |sums| visit::visit_item_fn(sums, item));
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        let has = self.generic || is_generic(&item.sig);
        self.within(has, |sums| visit::visit_impl_item_fn(sums, item));
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let has = item.generics.type_params().next().is_some();
        self.within(has, |sums| visit::visit_item_impl(sums, item));
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.within(true, |sums| visit::visit_item_trait(sums, item));
    }

    fn visit_expr_range(&mut self, value: &'ast syn::ExprRange) {
        if value.start.is_some() && value.end.is_none() {
            self.overflow(value.limits.span().start().line);
        }
        visit::visit_expr_range(self, value);
    }

    // `1..` in a pattern counts nothing.
    fn visit_pat(&mut self, pat: &'ast syn::Pat) {
        if !matches!(pat, syn::Pat::Range(_)) {
            visit::visit_pat(self, pat);
        }
    }

    // One under another name is found where it gets that.
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if matches!(item, syn::Item::Use(_) | syn::Item::Type(_)) {
            let text = item.to_token_stream().to_string();
            if text.split(' ').any(|word| word == "RangeFrom") {
                self.overflow(item.span().start().line);
            }
        }
        visit::visit_item(self, item);
    }

    fn visit_expr_struct(&mut self, value: &'ast syn::ExprStruct) {
        if (value.path.segments.last()).is_some_and(|last| last.ident == "RangeFrom") {
            self.overflow(value.span().start().line);
        }
        visit::visit_expr_struct(self, value);
    }

    fn visit_expr_index(&mut self, value: &'ast syn::ExprIndex) {
        self.visit_expr(&value.expr);
        self.place(&value.index);
    }

    // The compiler works these out in both languages, but for a closure, which runs later.
    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        self.closures(&item.expr);
    }

    fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
        self.closures(&item.expr);
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        self.closures(&item.expr);
    }

    fn visit_type(&mut self, _: &'ast syn::Type) {}

    fn visit_expr_binary(&mut self, value: &'ast syn::ExprBinary) {
        let line = value.op.span().start().line;
        let known = is_literal(&value.left) && is_literal(&value.right);
        match value.op {
            BinOp::Add(_) | BinOp::Sub(_) | BinOp::Mul(_)
                if !known && !is_other(&value.left) && !is_other(&value.right) =>
            {
                self.overflow(line);
            }
            BinOp::AddAssign(_) | BinOp::SubAssign(_) | BinOp::MulAssign(_)
                if !is_other(&value.right) =>
            {
                self.overflow(line);
            }
            // One by a literal too wide is an error in both, unless the type is not known.
            BinOp::Shl(_) | BinOp::Shr(_) | BinOp::ShlAssign(_) | BinOp::ShrAssign(_)
                if !is_literal(&value.right) || self.generic && !is_narrow(&value.right) =>
            {
                self.shift(line);
            }
            _ => {}
        }
        visit::visit_expr_binary(self, value);
    }

    fn visit_expr_unary(&mut self, value: &'ast syn::ExprUnary) {
        if matches!(value.op, UnOp::Neg(_)) && !is_literal(&value.expr) && !is_other(&value.expr) {
            self.overflow(value.span().start().line);
        }
        visit::visit_expr_unary(self, value);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.named(&call.method);
        self.visit_expr(&call.receiver);
        for given in &call.args {
            let own = self.crates.asyncs.has_method(&call.method.to_string());
            if SLICING.iter().any(|name| call.method == name) && !own {
                self.place(given);
            } else {
                self.visit_expr(given);
            }
        }
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        // `Add::add` and `i32::pow`, called or given on.
        if let Some(last) = (path.path.segments.last()).filter(|_| path.path.segments.len() > 1) {
            self.named(&last.ident);
        }
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let given = arguments(call);
        if given.is_empty() {
            self.tokens(call.tokens.clone());
        }
        for one in &given {
            self.visit_expr(one);
        }
    }
}

/// Whether `signature` is of a function for more than one type.
fn is_generic(signature: &syn::Signature) -> bool {
    struct Any(bool);
    impl<'ast> Visit<'ast> for Any {
        fn visit_type_impl_trait(&mut self, _: &'ast syn::TypeImplTrait) {
            self.0 = true;
        }
    }
    let mut any = Any(signature.generics.type_params().next().is_some());
    any.visit_signature(signature);
    any.0
}

impl Sums<'_> {
    fn within(&mut self, generic: bool, visit: impl FnOnce(&mut Self)) {
        let before = std::mem::replace(&mut self.generic, generic);
        visit(self);
        self.generic = before;
    }

    /// Reads `value`, which tells a place: `a..` ends where the values do.
    fn place(&mut self, value: &Expr) {
        match bare(value) {
            Expr::Range(range) if is_open(value) => {
                if let Some(start) = &range.start {
                    self.visit_expr(start);
                }
            }
            value => self.visit_expr(value),
        }
    }

    /// Only what the closures in `value` do.
    fn closures(&mut self, value: &Expr) {
        struct Closures<'a, 'b>(&'a mut Sums<'b>);
        impl<'ast> Visit<'ast> for Closures<'_, '_> {
            fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
                self.0.visit_expr(&closure.body);
            }

            fn visit_macro(&mut self, call: &'ast syn::Macro) {
                self.0.visit_macro(call);
            }
        }
        Closures(self).visit_expr(value);
    }

    /// A function that works as an operator does.
    fn named(&mut self, name: &syn::Ident) {
        let line = name.span().start().line;
        match name.to_string().as_str() {
            "abs" | "next_multiple_of" | "next_power_of_two" | "pow" | "product" | "sum" => {
                self.overflow(line);
            }
            "add" | "add_assign" | "mul" | "mul_assign" | "neg" | "sub" | "sub_assign"
                if self.ops =>
            {
                self.overflow(line);
            }
            "shl" | "shl_assign" | "shr" | "shr_assign" if self.ops => self.shift(line),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{find, OVERFLOW};
    use crate::names::Crate;

    fn found(body: &str, checked: bool) -> String {
        let file = syn::parse_file(&format!("fn f() {{ {body} }}")).expect("Rust");
        (find(&file, &Crate::default(), checked).iter())
            .map(|(_, text)| if text == OVERFLOW { 'o' } else { 's' })
            .collect()
    }

    #[test]
    fn what_may_overflow_is_told() {
        for body in [
            "a + 1;",
            "a -= b;",
            "-a;",
            "v.iter().sum::<u8>();",
            "v.fold(1, std::ops::Mul::mul);",
            "i32::pow(a, 2);",
            "println!(\"{}\", a * b);",
            "own!(x => a * b);",
            "a as u8 + 1;",
            "for i in a.. {}",
            "v.iter().zip(1..);",
            "RangeFrom { start: a };",
            "const A: fn(u8) -> u8 = |a| a + 1;",
        ] {
            assert_eq!(found(body, false), "o", "{body}");
            assert_eq!(found(body, true), "", "{body}");
        }
        for body in [
            "a << b;",
            "a >>= n + 0.5;",
            "own!(a >> b;);",
            "own!(1 << b;);",
            "fn g<T: Shr>(a: T) { a >> 8 }",
        ] {
            assert_eq!(found(body, true), "s", "{body}");
        }
    }

    #[test]
    fn what_cannot_overflow_is_not() {
        for body in [
            "1 + 2;",
            "-1;",
            "s + \"a\";",
            "a * 0.5;",
            "a / b % c;",
            "a << 3;",
            "a << 8;",
            "fn g<T: Shr>(a: T) { a >> 7 }",
            "const A: u8 = 1 + B;",
            "static A: [u8; 2] = [B * 2, 1];",
            "let a: [u8; N + 1] = b;",
            "own!(Vec<Vec<u8>> => *a -> b);",
            "a.wrapping_add(b);",
            "a && b | c;",
            "p.add(1);",
            "&v[a..];",
            "match a { 1.. => {} _ => {} }",
            "v.drain(1..);",
            "own!($(a)* $(b)+);",
        ] {
            assert_eq!(found(body, false), "", "{body}");
        }
    }
}
