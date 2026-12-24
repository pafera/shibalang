//! R24: `params!` of `rusqlite`, as calls of its stand-in.

use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::{Expr, Token};

use crate::calls;
use crate::edits::Edits;
use crate::names::Crate;
use crate::rules::{count, range, Rewritten};

/// `params![a]` becomes `rusqlite::params(&[rusqlite::param(&a)])`.
pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if !crates.standing.contains("rusqlite") {
        return;
    }
    for found in calls::of(text, file, crates, "rusqlite") {
        let Some(group) = found.given.filter(|_| found.name == "params") else {
            continue;
        };
        let parse = Punctuated::<Expr, Token![,]>::parse_terminated;
        let Ok(list) = parse.parse2(group.stream()) else {
            continue;
        };
        let (open, close) = (
            group.span_open().byte_range(),
            group.span_close().byte_range(),
        );
        count(&mut out.counts, "R24 rusqlite", 1);
        if list.is_empty() {
            edits.replace(found.start..close.end, "()");
            continue;
        }
        let head = &found.head;
        edits.replace(found.start..open.end, format!("{head}::params(&["));
        edits.replace(close, "])");
        for value in &list {
            let plain = matches!(
                value,
                Expr::Path(_)
                    | Expr::Field(_)
                    | Expr::Lit(_)
                    | Expr::Call(_)
                    | Expr::MethodCall(_)
                    | Expr::Index(_)
                    | Expr::Macro(_)
                    | Expr::Paren(_)
                    | Expr::Reference(_)
            );
            let (before, after) = if plain { ("&", ")") } else { ("&(", "))") };
            let place = range(value);
            edits.before(place.start, format!("{head}::param({before}"));
            edits.after(place.end, after);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    fn after(text: &str) -> String {
        let mut crates = Crate::default();
        crates.standing.insert("rusqlite".into());
        crates.crates.insert("rusqlite".into(), "rusqlite".into());
        crate::rules::rewrite(text, &crates).unwrap().unwrap().text
    }

    #[test]
    fn params_are_calls() {
        let new = after(
            "use rusqlite::{params, Connection};\nfn f() {\n    c.execute(S, params![e.id, &n, a as i64,])?;\n    \
             c.query(S, rusqlite::params![], |r| r.get(0));\n}\n",
        );
        assert_eq!(
            new,
            "use rusqlite::Connection;\nfn f() {\n    c.execute(S, rusqlite::params(&[rusqlite::param(&e.id), \
             rusqlite::param(&&n), rusqlite::param(&(a as i64)),]))?;\n    \
             c.query(S, (), |r| r.get(0));\n}\n"
        );
    }

    #[test]
    fn other_macros_stay() {
        for text in [
            "use rusqlite::named_params;\nfn f() { g(named_params! { \":a\": 1 }); }\n",
            "use mysql::params;\nfn f() { g(params![1]); }\n",
        ] {
            assert_eq!(after(text), text);
        }
    }
}
