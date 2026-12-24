//! R25: `thread_local!` as statics of type `std::thread::LocalKey`.

use quote::ToTokens;
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, Expr, Macro, Stmt, Token, Type};

use crate::edits::Edits;
use crate::names;
use crate::rules::{count, range, Rewritten};

const RULE: &str = "R25 thread_local";

/// One `static NAME: T = init;` of the macro.
pub struct Local {
    whole: proc_macro2::TokenStream,
    pub name: syn::Ident,
    pub ty: Type,
    init: Expr,
    ended: bool,
}

struct All(Vec<Local>);

impl Parse for All {
    fn parse(input: ParseStream<'_>) -> syn::Result<All> {
        let mut all = Vec::new();
        while !input.is_empty() {
            let mut whole = proc_macro2::TokenStream::new();
            for attribute in input.call(Attribute::parse_outer)? {
                attribute.to_tokens(&mut whole);
            }
            input.parse::<syn::Visibility>()?.to_tokens(&mut whole);
            input.parse::<Token![static]>()?.to_tokens(&mut whole);
            let name = input.parse()?;
            input.parse::<Token![:]>()?;
            let ty = input.parse()?;
            input.parse::<Token![=]>()?;
            let init = input.parse()?;
            let ended = input.parse::<Option<Token![;]>>()?.is_some();
            all.push(Local {
                whole,
                name,
                ty,
                init,
                ended,
            });
        }
        Ok(All(all))
    }
}

/// The statics of `call`, if it is std's `thread_local!`.
pub fn of(call: &Macro) -> Option<Vec<Local>> {
    let path = call.path.to_token_stream().to_string().replace(' ', "");
    if !matches!(
        path.as_str(),
        "thread_local" | "std::thread_local" | "::std::thread_local"
    ) {
        return None;
    }
    call.parse_body::<All>().ok().map(|all| all.0)
}

/// `thread_local! { static N: T = e; }` becomes
/// `static N: std::thread::LocalKey<T> = std::thread::LocalKey::new(|| e);`.
pub fn rewrite(text: &str, file: &syn::File, edits: &mut Edits, out: &mut Rewritten) {
    // Another crate's macro of that name.
    let other = (names::uses(file).iter())
        .flat_map(|item| &item.leaves)
        .any(|leaf| leaf.local() == "thread_local");
    if !other {
        Calls { text, edits, out }.visit_file(file);
    }
}

struct Calls<'a> {
    text: &'a str,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

impl Calls<'_> {
    fn call(&mut self, attributes: &[Attribute], call: &Macro, semi: Option<Token![;]>) {
        let Some(locals) = of(call).filter(|all| !all.is_empty()) else {
            return;
        };
        let text = self.text;
        let blank = |c: char| c.is_whitespace();
        let spans = call.delimiter.span();
        let open = spans.open().byte_range().end;
        let close = spans.close().byte_range();
        let body = &text[open..close.start];
        let first = open + body.len() - body.trim_start_matches(blank).len();
        let last = open + body.trim_end_matches(blank).len();
        self.edits.replace(range(call).start..first, "");
        let end = semi.map_or(close.end, |semi| range(&semi).end);
        // A comment may be last: the line must end.
        self.edits.replace(last..end, "\n");
        // The macro's own stay before the first static.
        let shared: String = (attributes.iter())
            .filter(|attribute| !attribute.path().is_ident("doc"))
            .map(|attribute| format!("{}\n", &text[range(attribute)]))
            .collect();
        for (at, local) in locals.iter().enumerate() {
            if at > 0 && !shared.is_empty() {
                let start = local.whole.span().byte_range().start;
                self.edits.before(start, shared.clone());
            }
            let ty = range(&local.ty);
            self.edits.before(ty.start, "std::thread::LocalKey<");
            self.edits.after(ty.end, ">");
            let init = range(&local.init);
            self.edits
                .before(init.start, "std::thread::LocalKey::new(|| ");
            self.edits
                .after(init.end, if local.ended { ")" } else { ");" });
            if let Expr::Const(value) = &local.init {
                self.constant(value);
            }
            count(&mut self.out.counts, RULE, 1);
        }
    }

    /// `const { e }` as `e`, or as a block if it holds more.
    fn constant(&mut self, value: &syn::ExprConst) {
        let whole = range(value);
        let block = range(&value.block);
        if let [Stmt::Expr(only, None)] = value.block.stmts.as_slice() {
            let only = range(only);
            let gaps = [block.start + 1..only.start, only.end..block.end - 1];
            if gaps
                .iter()
                .all(|gap| self.text[gap.clone()].trim().is_empty())
            {
                self.edits.replace(whole.start..only.start, "");
                self.edits.replace(only.end..whole.end, "");
                return;
            }
        }
        self.edits.replace(whole.start..block.start, "");
    }
}

impl<'ast> Visit<'ast> for Calls<'_> {
    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        self.call(&item.attrs, &item.mac, item.semi_token);
        visit::visit_item_macro(self, item);
    }

    fn visit_stmt_macro(&mut self, stmt: &'ast syn::StmtMacro) {
        self.call(&stmt.attrs, &stmt.mac, stmt.semi_token);
        visit::visit_stmt_macro(self, stmt);
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;
    use crate::rules::rewrite;

    fn new(text: &str) -> String {
        let out = rewrite(text, &Crate::default()).expect("Rust");
        out.expect("rewritten").text
    }

    #[test]
    fn thread_locals_become_keys() {
        for (old, wanted) in [
            (
                "thread_local! {\n    /// Doc.\n    pub static N: Cell<u32> = const { Cell::new(0) };\n}\n",
                "/// Doc.\n    pub static N: std::thread::LocalKey<Cell<u32>> = std::thread::LocalKey::new(|| Cell::new(0));\n\n",
            ),
            (
                "#[cfg(test)]\nstd::thread_local!(static A: X = X::new(); static B: Y = y());\n",
                "#[cfg(test)]\nstatic A: std::thread::LocalKey<X> = std::thread::LocalKey::new(|| X::new()); #[cfg(test)]\nstatic B: std::thread::LocalKey<Y> = std::thread::LocalKey::new(|| y());\n\n",
            ),
            (
                "fn f() {\n    thread_local! {\n        static A: X = const { let x = 1; X(x) }; // last\n    }\n}\n",
                "fn f() {\n    static A: std::thread::LocalKey<X> = std::thread::LocalKey::new(|| { let x = 1; X(x) }); // last\n\n}\n",
            ),
        ] {
            assert_eq!(new(old), wanted);
        }
    }

    #[test]
    fn other_macros_are_left_alone() {
        for same in [
            "thread_local! {}\n",
            "loom::thread_local! { static A: X = X; }\n",
            "use loom::thread_local;\nthread_local! { static A: X = X; }\n",
            "thread_local! { static ref A: X = X; }\n",
        ] {
            assert_eq!(new(same), same);
        }
    }
}
