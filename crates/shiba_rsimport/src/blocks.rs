//! R33: forms shiba has no spelling for, whose value is known without them:
//! `const _: () = ..`, `const { .. }`, `pub(in path)`, raw byte strings and
//! `LazyLock::new(Default::default)`.

use std::collections::HashSet;

use syn::visit::{self, Visit};
use syn::{Expr, Stmt};

use crate::edits::Edits;
use crate::rules::{count, range, Rewritten};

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
}

impl<'ast> Visit<'ast> for Blocks<'_> {
    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.function(|this| visit::visit_block(this, block));
    }

    /// A check the compiler made is a test, or a statement in a function.
    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        visit::visit_item_const(self, item);
        let unit = matches!(&*item.ty, syn::Type::Tuple(tuple) if tuple.elems.is_empty());
        if item.ident != "_" || !unit {
            return;
        }
        let head = range(&item.const_token).start..range(&*item.expr).start;
        if self.depth > 0 {
            self.edits.replace(head, "");
        } else {
            let line = item.const_token.span.start().line;
            let mut name = format!("const_check_{line}");
            while !self.names.insert(name.clone()) || self.text.contains(&name) {
                name.push('b');
            }
            self.edits
                .replace(head, format!("#[test]\nfn {name}() {{ "));
            self.edits.replace(range(&item.semi_token), "; }");
        }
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
            self.edits.replace(keyword.start..open.end, "");
            self.edits.replace(close, "");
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
            self.visit_lit_byte_str(literal);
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

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    #[test]
    fn each_form_and_its_other_spelling() {
        for (rust, wanted) in [
            (
                "const _: () = assert!(A < 4);\n",
                "#[test]\nfn const_check_1() { assert(A < 4); }\n",
            ),
            (
                "fn f() { const _: () = assert!(A < 4); }\n",
                "fn f() { assert(A < 4); }\n",
            ),
            (
                "fn f() { const { assert!(A < 4) }; }\n",
                "fn f() {  assert(A < 4) ; }\n",
            ),
            (
                "fn f() -> i32 { const { A + 1 } * 2 }\n",
                "fn f() -> i32 { { A + 1 } * 2 }\n",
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
