//! R40: `{:x}` of a hash. A bundled hash crate gives a plain array, so its hexadecimal
//! text comes from `std::encoding::hex`.

use std::collections::BTreeSet;

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::Expr;

use crate::behaviour::bare;
use crate::edits::Edits;
use crate::names::Crate;
use crate::rules::{arguments, count, range, Rewritten};

const RULE: &str = "R40 hashes";

/// The crates whose hashes `{:x}` prints.
const CRATES: [&str; 5] = ["sha2", "sha1", "md-5", "sha3", "blake2"];

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    let mut packages = crates.crates.values();
    if packages.any(|package| CRATES.contains(&package.as_str())) {
        Hashes {
            text,
            names: BTreeSet::new(),
            edits,
            out,
        }
        .visit_file(file);
    }
}

struct Hashes<'a> {
    text: &'a str,
    /// The variables that hold a hash.
    names: BTreeSet<String>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

/// One `{..}` of a format string: its name and what follows the `:`.
struct Hole<'a> {
    start: usize,
    name: &'a str,
    spec: &'a str,
}

/// The holes of `source`, a literal as written; `None` where it is no plain one.
fn holes(source: &str) -> Option<Vec<Hole<'_>>> {
    let mut found = Vec::new();
    let mut at = source.find('"')? + 1;
    while let Some(next) = source[at..].find(['{', '}']) {
        at += next;
        if source[at..].starts_with("{{") || source[at..].starts_with("}}") {
            at += 2;
            continue;
        }
        let end = at + 1 + shiba_ast::hole_end(source[at..].strip_prefix('{')?)?;
        let inside = &source[at + 1..end];
        let (name, spec) = inside.split_once(':').unwrap_or((inside, ""));
        found.push(Hole {
            start: at + 1,
            name,
            spec,
        });
        at = end + 1;
    }
    Some(found)
}

impl Hashes<'_> {
    fn is_hash(&self, expr: &Expr) -> bool {
        match bare(expr) {
            Expr::Reference(inner) => self.is_hash(&inner.expr),
            Expr::MethodCall(call) => call.method == "finalize" && call.args.is_empty(),
            Expr::Call(call) => matches!(&*call.func, Expr::Path(path)
                if path.path.segments.len() > 1
                    && path.path.segments.last().is_some_and(|last| last.ident == "digest")),
            Expr::Path(path) => {
                (path.path.get_ident()).is_some_and(|name| self.names.contains(&name.to_string()))
            }
            _ => false,
        }
    }

    fn within(&mut self, inside: impl FnOnce(&mut Self)) {
        let names = self.names.clone();
        inside(self);
        self.names = names;
    }

    /// The format string of `call`, and the arguments after it.
    fn message(&mut self, call: &syn::Macro) -> Option<()> {
        let given = arguments(call);
        let at = given.iter().position(
            |one| matches!(one, Expr::Lit(text) if matches!(text.lit, syn::Lit::Str(_))),
        )?;
        let Expr::Lit(literal) = &given[at] else {
            return None;
        };
        let place = range(literal);
        let source = &self.text[place.clone()];
        let holes = holes(source)?;
        let given = &given[at + 1..];
        // A width of `*` or a numbered hole may use an argument twice.
        let plain = holes.iter().all(|hole| {
            !hole.spec.contains(['*', '$']) && !hole.name.starts_with(|ch: char| ch.is_numeric())
        });
        let mut position = 0;
        let mut more = BTreeSet::new();
        for hole in &holes {
            let index = position;
            position += usize::from(hole.name.is_empty());
            let encode = match hole.spec {
                "x" => "std::encoding::hex::encode",
                "X" => "std::encoding::hex::encode_upper",
                _ => continue,
            };
            if hole.name.is_empty() {
                let Some(argument) = given.get(index).filter(|one| plain && self.is_hash(one))
                else {
                    continue;
                };
                let argument = range(argument);
                self.edits.before(argument.start, format!("{encode}(&("));
                self.edits.after(argument.end, "))");
            } else {
                let label = |one: &Expr| {
                    matches!(one, Expr::Assign(one)
                    if self.text[range(&*one.left)] == *hole.name)
                };
                let twice = holes.iter().filter(|other| other.name == hole.name).count() > 1;
                if !self.names.contains(hole.name) || given.iter().any(label) || twice {
                    continue;
                }
                more.insert(format!(", {0} = {encode}(&{0})", hole.name));
            }
            let end = place.start + hole.start + hole.name.len();
            self.edits.replace(end..end + ":x".len(), "");
            count(&mut self.out.counts, RULE, 1);
        }
        let last = given.last().map_or(place.end, |last| range(last).end);
        for one in more {
            self.edits.after(last, one);
        }
        Some(())
    }
}

/// Whether `tokens` end in a format string and its arguments: not `stringify!`.
fn formats(tokens: &TokenStream) -> bool {
    (tokens.clone().into_iter()).any(|token| {
        matches!(token, TokenTree::Literal(text) if text.to_string().contains(":x")
            || text.to_string().contains(":X"))
    })
}

impl<'ast> Visit<'ast> for Hashes<'_> {
    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.within(|hashes| visit::visit_block(hashes, block));
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        let names = std::mem::take(&mut self.names);
        visit::visit_item_fn(self, item);
        self.names = names;
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        self.within(|hashes| visit::visit_expr_closure(hashes, closure));
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.within(|hashes| visit::visit_arm(hashes, arm));
    }

    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        self.within(|hashes| visit::visit_expr_for_loop(hashes, each));
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        visit::visit_local(self, local);
        if let (syn::Pat::Ident(name), Some(init)) = (&local.pat, &local.init) {
            if self.is_hash(&init.expr) {
                self.names.insert(name.ident.to_string());
            }
        }
    }

    // Anything else of that name is no hash.
    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        self.names.remove(&name.ident.to_string());
        visit::visit_pat_ident(self, name);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        for argument in &arguments(call) {
            self.visit_expr(argument);
        }
        if formats(&call.tokens) {
            self.message(call);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    fn new(body: &str) -> String {
        let mut crates = Crate::default();
        crates.crates.insert("sha2".into(), "sha2".into());
        crates.standing.insert("sha2".into());
        let text = format!("fn f(t: &str, n: u32) -> String {{ {body} }}\n");
        let new = crate::rules::rewrite(&text, &crates).expect("Rust");
        new.map_or(text, |new| new.text)
    }

    #[test]
    fn a_hash_is_printed_in_hexadecimal() {
        let text = new("format!(\"a:{n:x}:{:x}:{:x}\", sha2::Sha256::digest(t), n)");
        assert!(
            text.contains(
                "\"a:{n:x}:{}:{:x}\", std::encoding::hex::encode(&(sha2::Sha256::digest(t))), n"
            ),
            "{text}"
        );
        let text = new("let d = h.finalize(); format!(\"{d:X} {n}\")");
        assert!(
            text.contains("\"{d} {n}\", d = std::encoding::hex::encode_upper(&d)"),
            "{text}"
        );
        let text = new("let d = h.finalize(); let d = 5; format!(\"{d:x}\")");
        assert!(text.contains("{d:x}"), "{text}");
    }
}
