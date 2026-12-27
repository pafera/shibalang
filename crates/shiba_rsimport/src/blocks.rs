//! R33: forms shiba has no spelling for, whose value is known without them:
//! `const _: () = ..`, `const { .. }`, `pub(in path)`, raw byte strings,
//! `LazyLock::new(Default::default)`, `use {a, b}`, `'a: { .. }`, `<[_]>::to_vec` as
//! a value, and two statements on one line.

use std::collections::HashSet;

use syn::visit::{self, Visit};
use syn::{Expr, Stmt};

use crate::comments;
use crate::edits::Edits;
use crate::rules::{arguments, count, is_format, range, Rewritten};

const RULE: &str = "R33 const blocks";

pub fn rewrite(text: &str, file: &syn::File, edits: &mut Edits, out: &mut Rewritten) {
    let mut blocks = Blocks {
        text,
        edits,
        depth: 0,
        rust: 0,
        names: HashSet::new(),
    };
    blocks.visit_file(file);
    count(&mut out.counts, RULE, blocks.rust);
}

struct Blocks<'a> {
    text: &'a str,
    edits: &'a mut Edits,
    /// How many functions are around.
    depth: usize,
    rust: usize,
    /// The names given to checks.
    names: HashSet<String>,
}

impl Blocks<'_> {
    fn function(&mut self, visit: impl FnOnce(&mut Self)) {
        self.depth += 1;
        visit(self);
        self.depth -= 1;
    }

    /// `if a { .. } b` on one line: shiba ends a statement with its line.
    fn lines(&mut self, block: &syn::Block) {
        for pair in block.stmts.windows(2) {
            let end = range(&pair[0]).end;
            match &pair[0] {
                // Its braces go, and they were what ended it.
                Stmt::Expr(Expr::Const(_), None) => self.edits.after(end, ";"),
                Stmt::Macro(call) if call.semi_token.is_none() => {
                    if brackets(&call.mac).is_some() {
                        self.edits.after(end, ";");
                    }
                }
                Stmt::Expr(_, None) => {}
                _ => continue,
            }
            let next = range(&pair[1]).start;
            if !comments::ends_line(&self.text[end..next]) {
                self.edits.after(next, "\n");
                self.rust += 1;
            }
        }
    }

    /// `<[_]>::to_vec` given as a value.
    fn value(&mut self, given: &Expr) {
        let Expr::Path(path) = given else {
            return;
        };
        let Some(own) = &path.qself else {
            return;
        };
        if own.as_token.is_none() && matches!(&*own.ty, syn::Type::Slice(_)) {
            if let Some(name) = path.path.segments.last() {
                (self.edits).replace(range(given), format!("|it| it.{}()", name.ident));
                self.rust += 1;
            }
        }
    }
}

impl<'ast> Visit<'ast> for Blocks<'_> {
    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.lines(block);
        self.function(|this| visit::visit_block(this, block));
    }

    /// `1 => const { a() } 2 => ..`: without its braces it needs a comma.
    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        visit::visit_arm(self, arm);
        if arm.comma.is_none() && matches!(&*arm.body, Expr::Const(_)) {
            self.edits.after(range(&*arm.body).end, ",");
        }
    }

    /// `'a: { .. }` is a loop that ends in its first round.
    fn visit_expr_block(&mut self, of: &'ast syn::ExprBlock) {
        let Some(label) = &of.label else {
            return visit::visit_expr_block(self, of);
        };
        let name = &label.name.ident;
        let braces = &of.block.brace_token.span;
        self.edits.before(
            braces.open().byte_range().start,
            format!("loop {{ break '{name} "),
        );
        self.edits.after(braces.close().byte_range().end, " }");
        self.rust += 1;
        visit::visit_expr_block(self, of);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        call.args.iter().for_each(|given| self.value(given));
        visit::visit_expr_method_call(self, call);
    }

    /// `use {a::b, c};`
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        let syn::UseTree::Group(group) = &item.tree else {
            return visit::visit_item_use(self, item);
        };
        let mut head = self.text[range(item).start..range(&item.tree).start].to_string();
        if let syn::Visibility::Restricted(vis) = &item.vis {
            if vis.in_token.is_some() {
                head = head.replace(&self.text[range(vis)], "pub(crate)");
            }
        }
        let colons = if item.leading_colon.is_some() {
            "::"
        } else {
            ""
        };
        let head = head.trim_end().trim_end_matches("::").trim_end();
        let each: Vec<String> = (group.items.iter())
            .map(|tree| format!("{head} {colons}{};", &self.text[range(tree)]))
            .collect();
        self.edits.replace(range(item), each.join("\n"));
        self.rust += 1;
    }

    /// A check the compiler made is a test, or a statement in a function.
    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        visit::visit_item_const(self, item);
        // A constant holds no reference to a struct; `percent-encoding` takes
        // the set itself too.
        if let (syn::Type::Reference(of), Expr::Reference(set)) = (&*item.ty, &*item.expr) {
            let own =
                |path: &syn::Path| path.segments.last().is_some_and(|p| p.ident == "AsciiSet");
            if matches!(&*of.elem, syn::Type::Path(path) if own(&path.path)) {
                (self.edits).replace(range(of).start..range(&*of.elem).start, "");
                (self.edits).replace(range(set).start..range(&*set.expr).start, "");
                self.rust += 1;
            }
        }
        let unit = matches!(&*item.ty, syn::Type::Tuple(tuple) if tuple.elems.is_empty());
        if item.ident != "_" {
            return;
        }
        // One of another type is a `let _` of it.
        let kept = if unit {
            String::new()
        } else {
            format!("let _: {} = ", &self.text[range(&*item.ty)])
        };
        let head = range(&item.const_token).start..range(&*item.expr).start;
        if self.depth > 0 {
            self.edits.replace(head, kept);
        } else {
            let line = item.const_token.span.start().line;
            let mut name = format!("const_check_{line}");
            while !self.names.insert(name.clone()) || self.text.contains(&name) {
                name.push('b');
            }
            self.edits
                .replace(head, format!("#[test]\nfn {name}() {{ {kept}"));
            self.edits.replace(range(&item.semi_token), "; }");
        }
        self.rust += 1;
    }

    /// `[const { .. }; N]` needs no `Copy`.
    fn visit_expr_repeat(&mut self, array: &'ast syn::ExprRepeat) {
        if !matches!(&*array.expr, Expr::Const(_)) {
            return visit::visit_expr_repeat(self, array);
        }
        self.visit_expr(&array.expr);
        // The length moves, with what changes in it.
        let outer = std::mem::take(self.edits);
        self.visit_expr(&array.len);
        let inner = std::mem::replace(self.edits, outer);
        let place = range(&*array.len);
        let len = (inner.apply_in(self.text, &place))
            .unwrap_or_else(|| self.text[place.clone()].to_string());
        let (whole, one) = (range(array), range(&*array.expr));
        let len = match &*array.len {
            Expr::Lit(_) | Expr::Path(_) => len,
            _ => format!("{{ {len} }}"),
        };
        let head = format!("std::array::from_fn::<_, {len}, _>(|_| ");
        self.edits.before(whole.start, head);
        self.edits.replace(whole.start..whole.start + 1, "");
        self.edits.replace(one.end..whole.end, ")");
        self.rust += 1;
    }

    fn visit_expr_const(&mut self, block: &'ast syn::ExprConst) {
        visit::visit_expr_const(self, block);
        // A lone macro call or expression needs no block.
        let keyword = range(&block.const_token);
        let braces = &block.block.brace_token.span;
        let lone = match block.block.stmts.as_slice() {
            [Stmt::Macro(call)] => call.semi_token.is_none(),
            [Stmt::Expr(expr, None)] => matches!(
                expr,
                Expr::Lit(_) | Expr::Path(_) | Expr::Call(_) | Expr::MethodCall(_) | Expr::Macro(_)
            ),
            _ => false,
        };
        let (open, close) = (braces.open().byte_range(), braces.close().byte_range());
        if lone {
            let inside = range(&block.block.stmts[0]);
            self.edits.replace(keyword.start..inside.start, "");
            self.edits.replace(inside.end..close.end, "");
        } else {
            self.edits.replace(keyword.start..open.start, "");
        }
        self.rust += 1;
    }

    /// Wider than Rust's, which no code that compiles can tell.
    fn visit_vis_restricted(&mut self, vis: &'ast syn::VisRestricted) {
        if let Some(word) = &vis.in_token {
            self.edits
                .replace(range(word).start..range(&*vis.path).end, "crate");
            self.rust += 1;
        }
    }

    fn visit_lit_byte_str(&mut self, literal: &'ast syn::LitByteStr) {
        let place = literal.span().byte_range();
        if !self.text[place.clone()].starts_with("br") {
            return;
        }
        let bytes = literal.value();
        let made: String = bytes
            .iter()
            .map(|&byte| match byte {
                b'"' => "\\\"".to_string(),
                b'\\' => "\\\\".to_string(),
                b'\n' => "\\n".to_string(),
                b'\r' => "\\r".to_string(),
                b'\t' => "\\t".to_string(),
                b' '..=b'~' => char::from(byte).to_string(),
                _ => format!("\\x{byte:02x}"),
            })
            .collect();
        self.edits.replace(place, format!("b\"{made}\""));
        self.rust += 1;
    }

    /// The arguments of a macro are tokens; its literals are found there.
    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        visit::visit_macro(self, call);
        if let Some((open, close)) = brackets(call) {
            let span = call.delimiter.span();
            let mut head = span.open().byte_range();
            let name = range(&call.bang_token).end;
            if self.text[name..head.start].trim().is_empty() {
                head.start = name;
            }
            self.edits.replace(head, open);
            self.edits.replace(span.close().byte_range(), close);
            self.rust += 1;
        }
        for argument in &arguments(call) {
            self.visit_expr(argument);
        }
        fn literals(tokens: proc_macro2::TokenStream, found: &mut Vec<syn::LitByteStr>) {
            for token in tokens {
                match token {
                    proc_macro2::TokenTree::Group(group) => literals(group.stream(), found),
                    proc_macro2::TokenTree::Literal(literal) => {
                        if let syn::Lit::ByteStr(literal) = syn::Lit::new(literal) {
                            found.push(literal);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut found = Vec::new();
        literals(call.tokens.clone(), &mut found);
        for literal in &found {
            // One in an argument that is an expression is done.
            if !self.edits.replaces(literal.span().byte_range().start) {
                self.visit_lit_byte_str(literal);
            }
        }
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        visit::visit_expr_call(self, call);
        let Expr::Path(callee) = &*call.func else {
            return;
        };
        let names: Vec<String> = (callee.path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        if !names.ends_with(&["LazyLock".to_string(), "new".to_string()]) {
            return;
        }
        let Some(Expr::Path(given)) = call.args.first() else {
            return;
        };
        // A constant holds no pointer to a generic function; a closure it does.
        let last: Vec<String> = (given.path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        if last
            .last()
            .is_some_and(|name| name == "default" || name == "new")
        {
            let place = range(given);
            let path = &self.text[place.clone()];
            self.edits.replace(place, format!("|| {path}()"));
            self.rust += 1;
        }
    }
}

/// What shiba writes around the arguments of `println! { .. }` and the like, if that differs.
fn brackets(call: &syn::Macro) -> Option<(&'static str, &'static str)> {
    use syn::MacroDelimiter::{Bracket, Paren};
    let name = call.path.segments.last()?.ident.to_string();
    let list = name == "vec";
    if !list && !matches!(name.as_str(), "dbg" | "matches" | "json") && !is_format(&name) {
        return None;
    }
    match (&call.delimiter, list) {
        (Bracket(_), true) | (Paren(_), false) => None,
        (_, true) => Some(("[", "]")),
        (_, false) => Some(("(", ")")),
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    #[test]
    fn each_form_and_its_other_spelling() {
        for (rust, wanted) in [
            (
                "fn f() { let a: [V; 3] = [const { V::new() }; 3]; }\n",
                "fn f() { let a: [V; 3] = std::array::from_fn::<_, 3, _>(|_| V::new()); }\n",
            ),
            (
                "pub(in crate::x) use {a::b, c::{d, e}};\n",
                "pub(crate) use a::b;\npub(crate) use c::{d, e};\n",
            ),
            (
                "fn f(v: V) -> W { v.chunks(2).map(<[_]>::to_vec).collect() }\n",
                "fn f(v: V) -> W { v.chunks(2).map(|it| it.to_vec()).collect() }\n",
            ),
            (
                "fn f(a: bool) -> i32 { if a { g() } h() }\n",
                "fn f(a: bool) -> i32 { if a { g() } \nh() }\n",
            ),
            (
                "fn f() { 'a: { if g() { break 'a; } h() } }\n",
                "fn f() { 'a: loop { break 'a { if g() { break 'a; } \nh() } } }\n",
            ),
            (
                "fn f(a: bool) -> i32 { if a { g() } /* b\nc */ h() }\n",
                "fn f(a: bool) -> i32 { if a { g() } // b\n// c \nh() }\n",
            ),
            (
                "fn f() { let a: [V; 2] = [const { V::new() }; { if A { g() } 2 }]; }\n",
                "fn f() { let a: [V; 2] = std::array::from_fn::<_, { { if A { g() } \n2 } }, _>(|_| V::new()); }\n",
            ),
            (
                "fn f() { println! { \"a\" } println! { \"{}\", vec! { 1 }.len() }; }\n",
                "fn f() { println!( \"a\" ); \nprintln!( \"{}\", vec![ 1 ].len() ); }\n",
            ),
            (
                "fn f() { println![\"{}\", vec!(1).len()]; }\n",
                "fn f() { println!(\"{}\", vec![1].len()); }\n",
            ),
            (
                "fn f() -> i32 { const { assert!(A < 4) } let k = 1; k }\n",
                "fn f() -> i32 { assert(A < 4); \nlet k = 1; k }\n",
            ),
            (
                "fn f(a: i32) -> i32 { match a { 1 => const { g() } _ => const { A + 1 } } }\n",
                "fn f(a: i32) -> i32 { match a { 1 => g(), _ => { A + 1 }, } }\n",
            ),
            (
                "fn f() { g!(const { A + 1 }, br\"\\\"); }\n",
                "fn f() { g!({ A + 1 }, b\"\\\\\"); }\n",
            ),
            (
                "const _: () = assert!(A < 4);\n",
                "#[test]\nfn const_check_1() { assert(A < 4); }\n",
            ),
            (
                "fn f() { const _: () = assert!(A < 4); }\n",
                "fn f() { assert(A < 4); }\n",
            ),
            (
                "#[allow(dead_code)]\nconst _: &str = A;\n",
                "#[allow(dead_code)]\n#[test]\nfn const_check_2() { let _: &str = A; }\n",
            ),
            (
                "fn f() { const { assert!(A < 4) }; }\n",
                "fn f() { assert(A < 4); }\n",
            ),
            (
                "fn f() -> i32 { 2 * const { A + 1 } }\n",
                "fn f() -> i32 { 2 * { A + 1 } }\n",
            ),
            (
                "mod m { pub(in crate::a) fn f() {} }\n",
                "mod m { pub(crate) fn f() {} }\n",
            ),
            (
                "fn f() { g(br#\"{\"a\": \"\\u\"}\"#); h!(br\"\\\"); }\n",
                "fn f() { g(b\"{\\\"a\\\": \\\"\\\\u\\\"}\"); h!(b\"\\\\\"); }\n",
            ),
            (
                "static A: LazyLock<Vec<i32>> = LazyLock::new(Default::default);\n",
                "static A: LazyLock<Vec<i32>> = LazyLock::new(|| Default::default());\n",
            ),
        ] {
            let done = crate::rules::rewrite(rust, &Crate::default())
                .unwrap()
                .unwrap();
            assert_eq!(done.text, wanted, "{rust}");
        }
    }
}
