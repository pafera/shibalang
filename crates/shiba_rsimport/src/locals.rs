//! R25: `thread_local!` as statics of type `std::thread::LocalKey`, and tokio's
//! `task_local!` as ones of type `tokio::task::LocalKey`.

use quote::ToTokens;
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, Expr, Macro, Stmt, Token, Type};

use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{count, range, Rewritten};

const RULE: &str = "R25 thread_local";
const TASKS: &str = "R25 task_local";

/// One `static NAME: T = init;` of the macro.
pub struct Local {
    whole: proc_macro2::TokenStream,
    pub name: syn::Ident,
    pub ty: Type,
    /// None for a task's.
    init: Option<Expr>,
    ended: bool,
}

impl Local {
    pub fn is_private(&self) -> bool {
        let mut tokens = self.whole.clone().into_iter();
        !tokens.any(|token| token.to_string() == "pub")
    }

    /// Whether it is a `Cell` of 0 at first.
    pub fn starts_at_zero(&self) -> bool {
        let init = self.init.to_token_stream().to_string().replace(' ', "");
        let init = init
            .strip_prefix("const{")
            .and_then(|init| init.strip_suffix('}'))
            .unwrap_or(&init);
        matches!(init, "Cell::new(0)" | "std::cell::Cell::new(0)")
    }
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
            let init = match input.parse::<Option<Token![=]>>()? {
                Some(_) => Some(input.parse()?),
                None => None,
            };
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
    let all = call.parse_body::<All>().ok()?.0;
    all.iter().all(|local| local.init.is_some()).then_some(all)
}

/// The statics of `call`, a `task_local!`.
fn of_task(call: &Macro) -> Option<Vec<Local>> {
    let all = call.parse_body::<All>().ok()?.0;
    all.iter().all(|local| local.init.is_none()).then_some(all)
}

/// `thread_local! { static N: T = e; }` becomes
/// `static N: std::thread::LocalKey<T> = std::thread::LocalKey::new(|| e);`.
pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let uses = names::uses(file);
    let leaves: Vec<_> = uses.iter().flat_map(|item| &item.leaves).collect();
    let tokio = |head: Option<&String>| {
        head.and_then(|head| crates.package(head)) == Some("tokio")
            && crates.standing.contains("tokio")
    };
    let tasks = (leaves.iter())
        .filter(|leaf| {
            leaf.path.last().is_some_and(|name| name == "task_local") && tokio(leaf.path.first())
        })
        .map(|leaf| leaf.local().to_string())
        .collect();
    let mut calls = Calls {
        text,
        // Unless it is another crate's macro of that name.
        threads: !leaves.iter().any(|leaf| leaf.local() == "thread_local"),
        tasks,
        tokio: &tokio,
        edits,
        out,
    };
    calls.visit_file(file);
}

struct Calls<'a> {
    text: &'a str,
    threads: bool,
    /// What `tokio::task_local` is called here.
    tasks: Vec<String>,
    tokio: &'a dyn Fn(Option<&String>) -> bool,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

impl Calls<'_> {
    fn is_task(&self, call: &Macro) -> bool {
        let parts: Vec<String> = (call.path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        match parts.as_slice() {
            [only] => self.tasks.contains(only),
            [head, last] => last == "task_local" && (self.tokio)(Some(head)),
            _ => false,
        }
    }

    fn call(&mut self, attributes: &[Attribute], call: &Macro, semi: Option<Token![;]>) {
        let task = self.is_task(call);
        let locals = if task {
            of_task(call)
        } else {
            of(call).filter(|_| self.threads)
        };
        let Some(locals) = locals.filter(|all| !all.is_empty()) else {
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
            let Some(init) = &local.init else {
                self.edits.before(ty.start, "tokio::task::LocalKey<");
                let end = if local.ended { "" } else { ";" };
                self.edits
                    .after(ty.end, format!("> = tokio::task::LocalKey::new(){end}"));
                count(&mut self.out.counts, TASKS, 1);
                continue;
            };
            self.edits.before(ty.start, "std::thread::LocalKey<");
            self.edits.after(ty.end, ">");
            let value = init;
            let init = range(init);
            self.edits
                .before(init.start, "std::thread::LocalKey::new(|| ");
            self.edits
                .after(init.end, if local.ended { ")" } else { ");" });
            if let Expr::Const(value) = value {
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
    fn task_locals_become_keys() {
        let mut crates = Crate::default();
        crates.crates.insert("tokio".into(), "tokio".into());
        let old =
            "tokio::task_local! {\n    /// Doc.\n    pub static A: u32;\n    static B: X\n}\n";
        let same = rewrite(old, &crates).expect("Rust").expect("rewritten");
        assert_eq!(same.text, old);
        crates.standing.insert("tokio".into());
        for old in [
            old,
            &format!(
                "use tokio::{{task, task_local as t}};\n{}",
                old.replace("tokio::task_local", "t")
            ),
        ] {
            let out = rewrite(old, &crates).expect("Rust").expect("rewritten");
            let wanted = "/// Doc.\n    pub static A: tokio::task::LocalKey<u32> = tokio::task::LocalKey::new();\n    \
                          static B: tokio::task::LocalKey<X> = tokio::task::LocalKey::new();\n";
            assert!(out.text.contains(wanted), "{}", out.text);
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
