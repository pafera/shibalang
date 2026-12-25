//! R22: the macros of `anyhow`, as calls of its functions.

use proc_macro2::{Group, TokenTree};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::{Expr, Token};

use crate::calls;
use crate::edits::Edits;
use crate::names::Crate;
use crate::rules::{count, range, Rewritten};

const RULE: &str = "R22 anyhow";
const MACROS: [&str; 3] = ["anyhow", "bail", "ensure"];

/// Only for the package that stands in for the crate: std has no such type.
pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if !crates.standing.contains("anyhow") {
        return;
    }
    let mut calls = Calls { text, edits, out };
    for found in calls::of(text, file, crates, "anyhow") {
        match &found.given {
            Some(group) if MACROS.contains(&found.name.as_str()) => {
                calls.call(found.start, &found.head, &found.name, group);
            }
            None if found.name == "Ok" => {
                let new = format!("Ok::<_, {}::Error>", found.head);
                calls.edits.replace(found.start..found.end, new);
                count(&mut calls.out.counts, RULE, 1);
            }
            _ => {}
        }
    }
}

struct Calls<'a> {
    text: &'a str,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

impl Calls<'_> {
    fn call(&mut self, start: usize, head: &str, name: &str, group: &Group) {
        let open = group.span_open().byte_range();
        let close = group.span_close().byte_range();
        let parse = Punctuated::<Expr, Token![,]>::parse_terminated;
        let mut message = group.stream();
        let mut comma = None;
        if name == "ensure" {
            // With no message it shows the values it compared.
            let Ok(list) = parse.parse2(message.clone()) else {
                return;
            };
            let place = (list.pairs().next()).and_then(|pair| Some(range(*pair.punct()?)));
            let Some(place) = place.filter(|_| list.len() > 1) else {
                let Some(asked) = list.first() else { return };
                let shown = crate::expand::stringified(&self.text[range(asked)]);
                let message = format!("Condition failed: `{shown}`");
                if let Some(comma) = list
                    .pairs()
                    .next()
                    .and_then(|pair| Some(range(*pair.punct()?)))
                {
                    self.edits.replace(comma, "");
                }
                if matches!(asked, Expr::Binary(_)) {
                    self.out.differ.push((
                        group.span_open().start().line,
                        "`ensure!` without a message no longer shows the values it compared".into(),
                    ));
                }
                self.edits.replace(start..open.end, "if !(");
                let made = format!(") {{ return Err({head}::Error::msg({message:?})) }}");
                self.edits.replace(close, made);
                count(&mut self.out.counts, RULE, 1);
                return;
            };
            message = (message.into_iter())
                .filter(|token| token.span().byte_range().start >= place.end)
                .collect();
            comma = Some(place);
        }
        let mut first = message.into_iter();
        let Some(token) = first.next() else {
            return;
        };
        let next = first.next();
        let text = matches!(&token, TokenTree::Literal(text) if text.to_string().starts_with(['"', 'r']))
            && next.as_ref().is_none_or(|next| next.to_string() == ",")
            || token.to_string() == "concat";
        let (from, to) = if text { ("format!(", ")") } else { ("", "") };
        if !text && token.to_string() != "format" {
            self.out.differ.push((
                token.span().start().line,
                format!("`{name}!` of a value keeps its text only: for an error, write `{head}::Error::new(..)`"),
            ));
        }
        let made = format!("{head}::Error::msg({from}");
        let (before, after) = match (name, comma) {
            ("ensure", Some(comma)) => {
                self.edits.replace(comma, format!(") {{ return Err({made}"));
                ("if !(".to_string(), format!("{to})) }}"))
            }
            ("bail", _) => (format!("return Err({made}"), format!("{to}))")),
            _ => (made, format!("{to})")),
        };
        self.edits.replace(start..open.end, before);
        self.edits.replace(close, after);
        count(&mut self.out.counts, RULE, 1);
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    fn after(text: &str) -> String {
        let mut crates = Crate::default();
        let name = String::from("anyhow");
        crates.standing.insert(name.clone());
        crates.crates.insert(name.clone(), name);
        crate::rules::rewrite(text, &crates).unwrap().unwrap().text
    }

    #[test]
    fn a_macro_is_a_call() {
        let from = "use anyhow::{anyhow, bail, ensure, Context, Result};\n";
        let to = "use anyhow::{Context, Result};\n";
        for (rust, wanted) in [
            (
                "fn f() -> Result<()> { bail!(\"no {x}, {}\", y); }\n",
                "fn f() -> Result<()> { return Err(anyhow::Error::msg(format!(\"no {x}, {}\", y))); }\n",
            ),
            (
                "fn f() { g(|| anyhow!(\"a\")) }\n",
                "fn f() { g(|| anyhow::Error::msg(format!(\"a\"))) }\n",
            ),
            (
                "fn f() { ensure!(a::<b, c>() < 1, \"{}\", d); g() }\n",
                "fn f() { if !(a::<b, c>() < 1) { return Err(anyhow::Error::msg(format!( \"{}\", d))) }; g() }\n",
            ),
            (
                "fn f() { ensure!(a ==\n b); }\n",
                "fn f() { if !(a ==\n b) { return Err(anyhow::Error::msg(\"Condition failed: `a == b`\")) }; }\n",
            ),
            (
                "fn f() { h(anyhow!(e)); anyhow::Ok(()) }\n",
                "fn f() { h(anyhow::Error::msg(e)); Ok::<_, anyhow::Error>(()) }\n",
            ),
            (
                "fn f() { m!(anyhow::bail!(\"{}\", anyhow!(\"b\"))) }\n",
                "fn f() { m!(return Err(anyhow::Error::msg(format!(\"{}\", anyhow::Error::msg(format!(\"b\")))))) }\n",
            ),
        ] {
            assert_eq!(after(&format!("{from}{rust}")), format!("{to}{rust}").replace(rust, wanted));
        }
    }

    #[test]
    fn what_is_not_the_crates_macro_stays() {
        for text in [
            "use other::bail;\nfn f() { bail!(\"a\"); }\n",
            "fn f() { bail!(\"a\"); x.anyhow; }\n",
        ] {
            assert_eq!(after(text), text);
        }
        let text = "use anyhow::bail;\nfn f() { bail!(\"a\"); }\n";
        let new = crate::rules::rewrite(text, &Crate::default());
        assert_eq!(new.unwrap().unwrap().text, text, "no package stands in");
    }

    #[test]
    fn a_stand_in_may_name_a_type_otherwise() {
        let mut crates = Crate::default();
        crates.standing.insert("libc".into());
        crates.crates.insert("libc".into(), "libc".into());
        crates.renamed.insert("libc".into(), "libc_crate".into());
        let text = "use libc::{getsid, pid_t};\nfn f(p: pid_t) -> libc::pid_t { getsid(p) }\n";
        let file = syn::parse_file(text).unwrap();
        crates.add(&file, text.parse().unwrap());
        assert_eq!(
            crate::rules::rewrite(text, &crates).unwrap().unwrap().text,
            "use libc_crate::{getsid, PidT};\nfn f(p: PidT) -> libc_crate::PidT { getsid(p) }\n"
        );
    }

    #[test]
    fn a_stand_in_may_have_no_type_parameter() {
        let mut crates = Crate::default();
        crates.standing.insert("zip".into());
        crates.crates.insert("zip".into(), "zip".into());
        let text =
            "use zip::ZipArchive;\nfn f(a: &mut ZipArchive<File>, b: zip::read::ZipArchive<R>) \
                    -> Vec<u8> { ZipArchive::new(c) }\n";
        let file = syn::parse_file(text).unwrap();
        crates.add(&file, text.parse().unwrap());
        assert_eq!(
            crate::rules::rewrite(text, &crates).unwrap().unwrap().text,
            "use zip::ZipArchive;\nfn f(a: &mut ZipArchive, b: zip::read::ZipArchive) \
             -> Vec<u8> { ZipArchive::new(c) }\n"
        );
    }
}
