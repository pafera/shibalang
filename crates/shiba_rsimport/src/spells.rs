//! R49: a list with a `#[cfg]` before an element, an `if let` as the guard of a match arm,
//! `file!()`, `line!()` and `column!()`, and a variable called `r#async`.

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, Item, Stmt};

use crate::edits::Edits;
use crate::rules::{arguments, count, range, Rewritten};

const RULE: &str = "R49 spellings";

/// `path` is the new file's.
pub fn rewrite(text: &str, file: &syn::File, path: &str, edits: &mut Edits, out: &mut Rewritten) {
    let mut raw = Vec::new();
    if raws(file.to_token_stream(), &mut raw) {
        for place in raw {
            edits.replace(place, "async_");
            count(&mut out.counts, RULE, 1);
        }
    }
    Spells {
        text,
        path,
        whole: Vec::new(),
        edits,
        out,
    }
    .visit_file(file);
}

/// The places of `r#async`, if all may be those of variables.
fn raws(tokens: TokenStream, found: &mut Vec<std::ops::Range<usize>>) -> bool {
    let (mut dot, mut tokens) = (false, tokens.into_iter().peekable());
    while let Some(token) = tokens.next() {
        let ok = match &token {
            TokenTree::Ident(word) if word == "r#async" => {
                found.push(word.span().byte_range());
                let next = tokens.peek().map(ToString::to_string);
                !dot && !matches!(next.as_deref(), Some(":" | "(" | "!"))
            }
            TokenTree::Group(group) => raws(group.stream(), found),
            _ => true,
        };
        if !ok {
            return false;
        }
        dot = matches!(&token, TokenTree::Punct(mark) if mark.as_char() == '.')
            || matches!(&token, TokenTree::Ident(word) if word == "fn" || word == "mod");
    }
    true
}

struct Spells<'a> {
    text: &'a str,
    path: &'a str,
    /// The `const`s and `static`s around, which are written twice as a whole.
    whole: Vec<std::ops::Range<usize>>,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

fn attributes(expr: &Expr) -> &[syn::Attribute] {
    match expr {
        Expr::Array(it) => &it.attrs,
        Expr::Call(it) => &it.attrs,
        Expr::Lit(it) => &it.attrs,
        Expr::Macro(it) => &it.attrs,
        Expr::MethodCall(it) => &it.attrs,
        Expr::Path(it) => &it.attrs,
        Expr::Reference(it) => &it.attrs,
        Expr::Struct(it) => &it.attrs,
        Expr::Tuple(it) => &it.attrs,
        _ => &[],
    }
}

impl Spells<'_> {
    /// `[a, #[cfg(p)] b]`: once with `b`, once without.
    fn list<'e>(
        &mut self,
        elements: impl Iterator<Item = &'e Expr>,
        whole: std::ops::Range<usize>,
    ) {
        let mut asked: Option<String> = None;
        let mut with = Edits::default();
        let mut without = Edits::default();
        for element in elements {
            for attribute in attributes(element) {
                if !attribute.path().is_ident("cfg") {
                    continue;
                }
                let syn::Meta::List(list) = &attribute.meta else {
                    return;
                };
                let predicate = list.tokens.to_string();
                if asked.get_or_insert_with(|| predicate.clone()) != &predicate {
                    let line = attribute.span().start().line;
                    let why = "elements of one list have different `#[cfg]`s: write the list once \
                               for each case";
                    self.out.findings.push((line, why.to_string()));
                    return;
                }
                let place = range(attribute);
                let rest = &self.text[place.end..];
                let blank = rest.len() - rest.trim_start().len();
                with.replace(place.start..place.end + blank, "");
                let mut end = range(element).end;
                let rest = &self.text[end..];
                if rest.trim_start().starts_with(',') {
                    end += rest.len() - rest.trim_start().len() + 1;
                    let rest = &self.text[end..];
                    let blank = rest.len() - rest.trim_start_matches([' ', '\t']).len();
                    end += blank + usize::from(rest[blank..].starts_with('\n'));
                }
                let start = place.start;
                let before = self.text[..start].trim_end_matches([' ', '\t']).len();
                let start = if self.text[..end].ends_with('\n') {
                    before
                } else {
                    start
                };
                without.replace(start..end, "");
            }
        }
        let Some(asked) = asked else {
            return;
        };
        let place = self.whole.last().cloned().unwrap_or(whole);
        // Two lists of one item, or one in another.
        if self.edits.replaces(place.start) {
            return;
        }
        let made = (with.apply_in(self.text, &place)).zip(without.apply_in(self.text, &place));
        let Some((with, without)) = made else {
            return;
        };
        let text = if self.whole.is_empty() {
            format!("{{ #[cfg({asked})] {{ {with} }} #[cfg(not({asked}))] {{ {without} }} }}")
        } else {
            format!("#[cfg({asked})]\n{with}\n#[cfg(not({asked}))]\n{without}")
        };
        self.edits.replace(place, text);
        count(&mut self.out.counts, RULE, 1);
    }

    /// `P if let Q = e => b`: what `e` gives is kept in a variable, from which `b` takes it.
    fn guards(&mut self, of: &syn::ExprMatch, alone: bool) {
        let mut kept = Vec::new();
        for arm in &of.arms {
            let syn::Pat::Guard(guarded) = &arm.pat else {
                continue;
            };
            let Expr::Let(guard) = &*guarded.guard else {
                continue;
            };
            let name = match kept.len() {
                0 => "kept".to_string(),
                n => format!("kept{}", n + 1),
            };
            if self.text.contains(&name) {
                return;
            }
            kept.push((name, guard, &*arm.body));
        }
        if kept.is_empty() {
            return;
        }
        let place = range(of);
        let mut open = String::from(if alone { "{" } else { "({" });
        for (name, guard, body) in &kept {
            open.push_str(&format!(" let mut {name} = None;"));
            let pattern = &self.text[range(&*guard.pat)];
            self.edits.replace(
                range(guard).start..range(&*guard.expr).start,
                format!("({{ {name} = Some("),
            );
            self.edits.after(
                range(&*guard.expr).end,
                format!(
                    "); let fits = matches!(&{name}, Some({pattern})); \
                     if !fits {{ {name} = None; }} fits }})"
                ),
            );
            self.edits.before(
                range(*body).start,
                format!("{{ let Some({pattern}) = {name} else {{ unreachable!() }}; "),
            );
            self.edits.after(range(*body).end, " }");
        }
        self.edits.before(place.start, format!("{open} "));
        self.edits
            .after(place.end, if alone { " }" } else { " })" });
        count(&mut self.out.counts, RULE, 1);
    }

    fn place(&mut self, call: &syn::Macro) {
        let Some(name) = call.path.get_ident().filter(|_| call.tokens.is_empty()) else {
            return;
        };
        let start = call.span().start();
        let new = match name.to_string().as_str() {
            "file" => format!("{:?}", self.path),
            "line" => start.line.to_string(),
            "column" => (start.column + 1).to_string(),
            _ => return,
        };
        self.edits.replace(range(call), new);
        count(&mut self.out.counts, RULE, 1);
        if name != "file" {
            let why = format!("`{name}!()` is the number that it was in Rust");
            self.out.differ.push((start.line, why));
        }
    }
}

impl<'ast> Visit<'ast> for Spells<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        let own = matches!(item, Item::Const(_) | Item::Static(_));
        let outer = std::mem::take(&mut self.whole);
        if own {
            self.whole.push(range(item));
        }
        visit::visit_item(self, item);
        self.whole = outer;
    }

    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::Expr(Expr::Match(of), _) = stmt {
            self.guards(of, true);
            visit::visit_expr_match(self, of);
            return;
        }
        visit::visit_stmt(self, stmt);
    }

    fn visit_expr_match(&mut self, of: &'ast syn::ExprMatch) {
        self.guards(of, false);
        visit::visit_expr_match(self, of);
    }

    fn visit_expr_array(&mut self, array: &'ast syn::ExprArray) {
        self.list(array.elems.iter(), range(array));
        visit::visit_expr_array(self, array);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        self.place(call);
        let elements = arguments(call);
        if call.path.is_ident("vec") && matches!(call.delimiter, syn::MacroDelimiter::Bracket(_)) {
            self.list(elements.iter(), range(call));
        }
        for argument in &elements {
            self.visit_expr(argument);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;
    use crate::rules::rewrite;

    fn new(old: &str) -> String {
        let out = rewrite(old, &Crate::default())
            .expect("Rust")
            .expect("Rust");
        out.text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn a_list_with_a_cfg_is_written_twice() {
        assert_eq!(
            new("fn f() -> Vec<i32> { vec![1, #[cfg(unix)] 2, 3] }"),
            "fn f() -> Vec<i32> { { #[cfg(unix)] { vec![1, 2, 3] } #[cfg(not(unix))] \
             { vec![1, 3] } } }"
        );
        assert_eq!(
            new("const A: &[i32] = &[1, #[cfg(unix)] 2];"),
            "#[cfg(unix)] const A: &[i32] = &[1, 2]; #[cfg(not(unix))] const A: &[i32] = &[1, ];"
        );
    }

    #[test]
    fn places_and_raw_names() {
        assert_eq!(
            new("fn f() { let r#async = 1; g(&r#async, line!(), file!()); }"),
            "fn f() { let async_ = 1; g(&async_, 1, \"src/lib.shiba\"); }"
        );
        let field = "struct A { r#async: i32 }";
        assert_eq!(new(field), field);
    }
}
