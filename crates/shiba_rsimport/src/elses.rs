//! R30: Rust drops what the value of a `let .. else` leaves before the `else` runs. In shiba the
//! statement is a `match`, which keeps it until the end.

use syn::visit::{self, Visit};
use syn::{Expr, Stmt};

use crate::behaviour::bare;
use crate::edits::Edits;
use crate::futures::{is_made, is_pure, root};
use crate::rules::{count, range, Rewritten};

const RULE: &str = "R30 let else";

/// Methods whose value drops nothing but memory, and borrows what it is called on.
const QUIET: [&str; 38] = [
    "as_bytes",
    "as_deref",
    "as_mut",
    "as_path",
    "as_ref",
    "as_slice",
    "as_str",
    "bytes",
    "char_indices",
    "chars",
    "chunks",
    "enumerate",
    "file_name",
    "into_iter",
    "iter",
    "iter_mut",
    "keys",
    "len",
    "lines",
    "peekable",
    "rev",
    "rsplit",
    "skip",
    "split",
    "split_ascii_whitespace",
    "split_whitespace",
    "splitn",
    "to_lowercase",
    "to_str",
    "to_string",
    "to_string_lossy",
    "to_uppercase",
    "trim",
    "trim_end",
    "trim_matches",
    "trim_start",
    "values",
    "windows",
];

/// How the value of a `let .. else` is held through the `else`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Held {
    /// The value can be taken out first.
    Value,
    /// It is a part of what is held.
    Part,
}

/// Whether the `else` of `local` could see that something is held.
pub fn held(local: &syn::Local) -> Option<Held> {
    let init = local.init.as_ref()?;
    let (_, other) = init.diverge.as_ref()?;
    if only_leaves(other) || !keeps(&init.expr) {
        return None;
    }
    Some(match bare(&init.expr) {
        Expr::Reference(_) | Expr::Field(_) | Expr::Index(_) | Expr::Unary(_) => Held::Part,
        _ => Held::Value,
    })
}

/// Whether the `else` runs nothing: `{ return None }`.
fn only_leaves(other: &Expr) -> bool {
    let Expr::Block(other) = other else {
        return false;
    };
    let [Stmt::Expr(leave, _)] = other.block.stmts.as_slice() else {
        return false;
    };
    match leave {
        Expr::Continue(_) => true,
        Expr::Break(leave) => leave.expr.as_deref().is_none_or(is_pure),
        Expr::Return(leave) => leave.expr.as_deref().is_none_or(is_pure),
        _ => false,
    }
}

/// Whether making `value` leaves a temporary whose drop may do something.
fn keeps(value: &Expr) -> bool {
    struct Keeps(bool);
    impl<'ast> Visit<'ast> for Keeps {
        fn visit_expr(&mut self, value: &'ast Expr) {
            let on = match value {
                Expr::MethodCall(call) => Some(&*call.receiver),
                Expr::Reference(value) => Some(&*value.expr),
                Expr::Field(_) | Expr::Index(_) | Expr::Unary(_) => Some(value),
                Expr::Closure(_) | Expr::Async(_) => return,
                _ => None,
            };
            self.0 |= on.map(root).is_some_and(|on| is_made(on) && !is_quiet(on));
            visit::visit_expr(self, value);
        }
    }
    let mut found = Keeps(false);
    found.visit_expr(value);
    found.0
}

fn is_quiet(value: &Expr) -> bool {
    match value {
        Expr::MethodCall(call) => QUIET.iter().any(|name| call.method == name),
        Expr::Macro(call) => ["format", "vec"]
            .iter()
            .any(|name| call.mac.path.is_ident(name)),
        Expr::Array(_) | Expr::Binary(_) | Expr::Cast(_) | Expr::Range(_) | Expr::Unary(_) => true,
        _ => false,
    }
}

pub fn rewrite(_: &str, file: &syn::File, edits: &mut Edits, out: &mut Rewritten) {
    struct Elses<'a>(&'a mut Edits, usize);
    impl<'ast> Visit<'ast> for Elses<'_> {
        fn visit_local(&mut self, local: &'ast syn::Local) {
            if let (Some(Held::Value), Some(init)) = (held(local), &local.init) {
                let place = range(&init.expr);
                self.0.before(place.start, "({ let made = ");
                self.0.after(place.end, "; made })");
                self.1 += 1;
            }
            visit::visit_local(self, local);
        }
    }
    let mut elses = Elses(edits, 0);
    elses.visit_file(file);
    let times = elses.1;
    count(&mut out.counts, RULE, times);
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;
    use crate::rules::rewrite;

    fn new(value: &str, other: &str) -> String {
        let text = format!(
            "fn f() -> R {{\n    let P(x) = {value} else {{\n        {other}\n    }};\n    x\n}}\n"
        );
        let new = rewrite(&text, &Crate::default())
            .expect("Rust")
            .expect("Rust still");
        let line = new.text.lines().nth(1).expect("a line").trim();
        let line = line.strip_prefix("let P(x) = ").expect("the start");
        line.strip_suffix(" else {").expect("the end").to_string()
    }

    #[test]
    fn what_an_else_could_see_held_is_dropped_first() {
        for value in [
            "m.lock().unwrap().get(k).copied()",
            "(m.lock().unwrap().pop(), 1)",
            "read(&state(), k)",
            "a?.b(1)",
        ] {
            let wanted = format!("({{ let made = {value}; made }})");
            assert_eq!(new(value, "return g();"), wanted);
            assert_eq!(new(value, "return None"), value);
            assert_eq!(new(value, "continue"), value);
        }
        for value in [
            "map.get(k)",
            "s.trim().split(':').next()",
            "format!(\"{a}\").parse::<u8>()",
            "(0..9).find(is)",
            "*m.lock().unwrap()",
            "&m.lock().unwrap().x",
            "go(|| m.lock().unwrap().x())",
        ] {
            assert_eq!(new(value, "return g();"), value);
        }
    }
}
