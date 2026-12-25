//! R37: `html!` of `maud`, as the calls it stands for. What a template fixes is known
//! here, so it goes in as text, already escaped, and the rest is given to `maud::splice`.
//! The grammar and the output are those of `maud_macros` 0.27.

use std::collections::BTreeSet;
use std::ops::Range;

use proc_macro2::{Ident, TokenStream};
use syn::ext::IdentExt;
use syn::parse::{ParseStream, Parser};
use syn::token::{Brace, Bracket, Paren};
use syn::visit::{self, Visit};
use syn::{braced, bracketed, parenthesized, Expr, Lit, LitInt, LitStr, Pat, Stmt, Token};

use crate::calls::{self, Found};
use crate::comments;
use crate::consts::{Items, Place};
use crate::deps;
use crate::edits::{Edits, Lines};
use crate::names::{self, Crate, Leaf};
use crate::rules::{count, range, Counts};
use crate::tree;

pub const RULE: &str = "R37 html";

/// `text`, the module at `place`, with its templates written, and the line each line comes
/// from. This comes before every other rule: the names in a template are not those of the
/// program.
pub fn expand(
    text: &str,
    crates: &Crate,
    items: &Items,
    place: &Place,
    counts: &mut Counts,
) -> Option<(String, Lines)> {
    if !crates.standing.contains("maud") {
        return None;
    }
    let file = tree::parse(text, syn::parse_file).ok()?;
    let uses = names::uses(&file);
    let named = |head: &String| crates.crates.get(head).is_some_and(|of| of == "maud");
    // In another package of the project it has its own name.
    let theirs = |path: &[String]| matches!(path, [head, name] if name == "html" && (head == "maud" || named(head)));
    // A glob the importer cannot follow or `#[macro_use]` may bring it in.
    let from = crates.imported.get("html");
    let other = |path: &Vec<String>| (crates.package(&path[0])).is_some_and(|name| name != "maud");
    let any = !crates.macros.contains("html") && !from.is_some_and(|from| from.iter().any(other));
    let mut modules = Modules::default();
    modules.visit_file(&file);
    let leads = |path: &[String], within: &[String]| {
        let at = (place.0, [&place.1[..], within].concat());
        let is = |path: &[String]| items.leads(&at, path, &theirs).0;
        // The imports of `name` in the module, and in its blocks.
        let brought = |name: &String, holds: &dyn Fn(&Leaf) -> bool| {
            let here = |item: &&names::Use| modules.around(item.place.start) == within;
            let mut leaves = uses.iter().filter(here).flat_map(|item| &item.leaves);
            leaves.any(|leaf| !leaf.glob && leaf.local() == name && holds(leaf))
        };
        let local = |name: &String| brought(name, &|leaf| is(&leaf.path));
        // A macro of the project's own.
        let own = |name: &String| {
            let inside = |leaf: &Leaf| matches!(leaf.path[0].as_str(), "crate" | "self" | "super");
            let mut defines = modules.defines.iter();
            brought(name, &inside)
                || defines.any(|place| within.starts_with(&modules.around(place.start)))
        };
        let guess = |name: &String| name == "html" && any && !own(name);
        let single = matches!(path, [name] if local(name) || guess(name));
        (single || is(path)).then(|| "html".to_string())
    };
    let mut templates = calls::led(text, &file, crates, "maud", Some(&leads));
    templates.retain(|found| found.name == "html" && found.given.is_some());
    let mut taken = BTreeSet::new();
    if let Ok(tokens) = text.parse::<TokenStream>() {
        names::words(tokens, &mut taken);
    }
    let writer = Writer {
        text,
        templates,
        buffer: free("markup", &taken),
        value: free("value", &taken),
    };
    let mut edits = Edits::default();
    let mut end = 0;
    let mut left = false;
    for found in &writer.templates {
        // One inside another is written with it.
        if found.start < end {
            continue;
        }
        let Some((place, new)) = writer.template(found) else {
            left = true;
            continue;
        };
        end = place.end;
        let within = |other: &&Found| place.contains(&other.start);
        let times = writer.templates.iter().filter(within).count();
        count(counts, RULE, times);
        edits.replace(place, new);
    }
    // Nothing is left for the imports of the macro to bring in.
    for item in uses.iter().filter(|_| !left) {
        let within = modules.around(item.place.start);
        let at = (place.0, [&place.1[..], &within].concat());
        let mut leaves = item.leaves.clone();
        // A function or a module of that name stays.
        let only = |path: &[String]| items.leads(&at, path, &theirs) == (true, false);
        leaves.retain(|leaf| leaf.glob || !only(&leaf.path));
        if leaves.len() < item.leaves.len() {
            let (place, new) = deps::import_of(text, item, &leaves);
            count(counts, "R7 paths", 1);
            edits.replace(place, new);
        }
    }
    if edits.is_empty() {
        return None;
    }
    edits.apply_lines(text)
}

#[derive(Default)]
struct Modules {
    /// Each `mod name { .. }` of a file, outer ones first.
    named: Vec<(String, Range<usize>)>,
    /// Each `macro_rules! html`.
    defines: Vec<Range<usize>>,
}

impl Modules {
    /// The names of those around `at`.
    fn around(&self, at: usize) -> Vec<String> {
        let around = self.named.iter().filter(|(_, place)| place.contains(&at));
        around.map(|(name, _)| name.clone()).collect()
    }
}

impl<'ast> Visit<'ast> for Modules {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        self.named.push((module.ident.to_string(), range(module)));
        visit::visit_item_mod(self, module);
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if item.ident.as_ref().is_some_and(|name| name == "html") {
            self.defines.push(range(item));
        }
    }
}

/// `name`, or the first of `name_2`, `name_3` and so on that the file does not have.
fn free(name: &str, taken: &BTreeSet<String>) -> String {
    let mut new = name.to_string();
    let mut nth = 2;
    while taken.contains(&new) {
        new = format!("{name}_{nth}");
        nth += 1;
    }
    new
}

/// What a template does, in order.
enum Piece {
    /// HTML, already escaped.
    Text(String),
    /// A statement.
    Code(String),
    Comment(String),
}

struct Writer<'a> {
    text: &'a str,
    /// Every `html!` of the file, by where it starts.
    templates: Vec<Found>,
    /// The name for the `String` a template makes.
    buffer: String,
    /// The name for what is in the `Some` of an attribute.
    value: String,
}

/// One template.
struct Template<'a> {
    writer: &'a Writer<'a>,
    /// The name of the crate.
    head: &'a str,
    /// The comments not yet written, and where they are.
    comments: Vec<Range<usize>>,
}

/// As `maud` escapes.
fn escaped(text: &str) -> Piece {
    let mut new = String::new();
    for ch in text.chars() {
        match ch {
            '&' => new.push_str("&amp;"),
            '<' => new.push_str("&lt;"),
            '>' => new.push_str("&gt;"),
            '"' => new.push_str("&quot;"),
            _ => new.push(ch),
        }
    }
    Piece::Text(new)
}

fn fixed(text: &str) -> Piece {
    Piece::Text(text.to_string())
}

/// `text` as a literal: a raw one if only its `"` need an escape.
fn literal(text: &str) -> String {
    let plain = format!("{text:?}");
    let bare = plain[1..plain.len() - 1].replace("\\\"", "\"");
    if text.contains('"') && bare == text && !text.contains("\"#") {
        format!("r#\"{text}\"#")
    } else {
        plain
    }
}

/// Whether a prefix, or an `if` around it, takes all of `value`.
fn plain(value: &Expr) -> bool {
    matches!(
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
    )
}

impl Writer<'_> {
    /// Where the call `found` is, and the block it becomes. `None` if it is not a
    /// template that `maud` takes.
    fn template(&self, found: &Found) -> Option<(Range<usize>, String)> {
        let group = found.given.as_ref()?;
        let inside = group.span_open().byte_range().end..group.span_close().byte_range().start;
        let mut template = Template {
            writer: self,
            head: &found.head,
            comments: (comments::comments(self.text.get(inside.clone())?).into_iter())
                .map(|comment| inside.start + comment.start..inside.start + comment.end)
                .collect(),
        };
        let parse = |input: ParseStream<'_>| template.markups(input, true);
        let mut pieces = parse.parse2(group.stream()).ok()?.pieces;
        template.comments_before(inside.end, &mut pieces);
        let block = format!(
            "{{\nlet mut {0} = String::new();\n{1}{2}::PreEscaped({0})\n}}",
            self.buffer,
            self.statements(pieces),
            found.head,
        );
        let place = found.start..group.span_close().byte_range().end;
        // At the start of a statement a block ends before a `.`.
        let goes_on = self.text[place.end..].trim_start().starts_with(['.', '?']);
        let block = if goes_on { format!("({block})") } else { block };
        Some((place, block))
    }

    /// The code at `place`, with the templates in it written too.
    fn code(&self, place: Range<usize>) -> String {
        let mut new = String::new();
        let mut from = place.start;
        for found in &self.templates {
            if found.start < from || found.start >= place.end {
                continue;
            }
            if let Some((inner, block)) = self.template(found) {
                new.push_str(&self.text[from..inner.start]);
                new.push_str(&block);
                from = inner.end;
            }
        }
        new.push_str(&self.text[from..place.end]);
        new
    }

    fn statements(&self, pieces: Vec<Piece>) -> String {
        let mut new = String::new();
        let mut text = String::new();
        let flush = |text: &mut String, new: &mut String| {
            if !text.is_empty() {
                let line = format!("{}.push_str({});\n", self.buffer, literal(text));
                new.push_str(&line);
                text.clear();
            }
        };
        for piece in pieces {
            match piece {
                Piece::Text(more) => text.push_str(&more),
                // Above the text it is in.
                Piece::Comment(comment) => {
                    new.push_str(&comment);
                    new.push('\n');
                }
                Piece::Code(code) => {
                    flush(&mut text, &mut new);
                    new.push_str(&code);
                    new.push('\n');
                }
            }
        }
        flush(&mut text, &mut new);
        new
    }
}

#[derive(Default)]
struct Markups {
    pieces: Vec<Piece>,
    /// Whether one of them is a `@let`.
    binds: bool,
}

/// A class, with the condition in `[..]` after it.
type Class = (Vec<Piece>, Option<String>);

impl Template<'_> {
    fn comments_before(&mut self, place: usize, pieces: &mut Vec<Piece>) {
        let text = self.writer.text;
        self.comments.retain(|comment| {
            let here = comment.start < place;
            if here {
                pieces.push(Piece::Comment(text[comment.clone()].trim_end().to_string()));
            }
            !here
        });
    }

    fn code(&mut self, place: Range<usize>) -> String {
        self.comments
            .retain(|comment| !place.contains(&comment.start));
        self.writer.code(place)
    }

    /// `value` after `if`, or after `=` if that is not `alone`.
    fn before_brace(&mut self, value: &Expr, alone: bool) -> String {
        let code = self.code(range(value));
        if code.contains('{') || !alone && !plain(value) {
            format!("({code})")
        } else {
            code
        }
    }

    fn splice(&self, value: &str) -> Piece {
        let (head, buffer) = (self.head, &self.writer.buffer);
        Piece::Code(format!("(&&{head}::splice(&{value})).put(&mut {buffer});"))
    }

    /// `start { .. }`
    fn braced(&self, start: &str, pieces: Vec<Piece>) -> Piece {
        Piece::Code(format!("{start} {{\n{}}}", self.writer.statements(pieces)))
    }

    /// All of `input`. In an attribute there are no `elements`.
    fn markups(&mut self, input: ParseStream<'_>, elements: bool) -> syn::Result<Markups> {
        let mut all = Markups::default();
        while !input.is_empty() {
            self.comments_before(range(&input.cursor().token_stream()).start, &mut all.pieces);
            if input.peek(Token![@]) && input.peek2(Token![let]) {
                input.parse::<Token![@]>()?;
                let local = input.parse::<Stmt>()?;
                all.pieces.push(Piece::Code(self.code(range(&local))));
                all.binds = true;
            } else {
                all.pieces.extend(self.markup(input, elements)?);
            }
        }
        Ok(all)
    }

    fn block(&mut self, input: ParseStream<'_>, elements: bool) -> syn::Result<Markups> {
        let content;
        let braces = braced!(content in input);
        let mut all = self.markups(&content, elements)?;
        self.comments_before(braces.span.close().byte_range().start, &mut all.pieces);
        Ok(all)
    }

    fn markup(&mut self, input: ParseStream<'_>, elements: bool) -> syn::Result<Vec<Piece>> {
        let lookahead = input.lookahead1();
        if lookahead.peek(Brace) {
            let all = self.block(input, elements)?;
            Ok(if all.binds {
                vec![self.braced("", all.pieces)]
            } else {
                all.pieces
            })
        } else if lookahead.peek(Lit) {
            match input.parse()? {
                Lit::Str(text) => Ok(vec![escaped(&text.value())]),
                // `maud` takes it and writes nothing.
                Lit::Bool(_) => Ok(Vec::new()),
                other => Err(syn::Error::new_spanned(other, "not a string")),
            }
        } else if lookahead.peek(Paren) {
            let content;
            parenthesized!(content in input);
            let value: Expr = content.parse()?;
            if matches!(value, Expr::Break(_) | Expr::Continue(_) | Expr::Return(_)) {
                // There is no value to write.
                return Ok(vec![Piece::Code(self.code(range(&value)) + ";")]);
            }
            let mut code = self.code(range(&value));
            // The same text, escaped the same.
            if matches!(&value, Expr::Macro(call) if call.mac.path.is_ident("format_args")) {
                code = code.replacen("format_args", "format", 1);
            }
            if !plain(&value) {
                code = format!("({code})");
            }
            Ok(vec![self.splice(&code)])
        } else if elements
            && (lookahead.peek(Ident::peek_any)
                || lookahead.peek(Token![.])
                || lookahead.peek(Token![#]))
        {
            self.element(input)
        } else if lookahead.peek(Token![@]) {
            input.parse::<Token![@]>()?;
            Ok(vec![self.control(input, elements)?])
        } else if lookahead.peek(Token![;]) {
            input.parse::<Token![;]>()?;
            Ok(Vec::new())
        } else {
            Err(lookahead.error())
        }
    }

    fn control(&mut self, input: ParseStream<'_>, elements: bool) -> syn::Result<Piece> {
        let lookahead = input.lookahead1();
        if lookahead.peek(Token![if]) {
            let mut code = String::new();
            loop {
                input.parse::<Token![if]>()?;
                let when = input.call(Expr::parse_without_eager_brace)?;
                code.push_str(&format!("if {} ", self.code(range(&when))));
                let body = self.block(input, elements)?.pieces;
                code.push_str(&self.body(body));
                if !(input.peek(Token![@]) && input.peek2(Token![else])) {
                    break;
                }
                input.parse::<Token![@]>()?;
                input.parse::<Token![else]>()?;
                code.push_str(" else ");
                if !input.peek(Token![if]) {
                    let body = self.block(input, elements)?.pieces;
                    code.push_str(&self.body(body));
                    break;
                }
            }
            Ok(Piece::Code(code))
        } else if lookahead.peek(Token![for]) {
            input.parse::<Token![for]>()?;
            let pattern = input.call(Pat::parse_multi_with_leading_vert)?;
            input.parse::<Token![in]>()?;
            let over = input.call(Expr::parse_without_eager_brace)?;
            let start = format!(
                "for {} in {}",
                self.code(range(&pattern)),
                self.code(range(&over))
            );
            let body = self.block(input, elements)?.pieces;
            Ok(self.braced(&start, body))
        } else if lookahead.peek(Token![while]) {
            input.parse::<Token![while]>()?;
            let when = input.call(Expr::parse_without_eager_brace)?;
            let start = format!("while {}", self.code(range(&when)));
            let body = self.block(input, elements)?.pieces;
            Ok(self.braced(&start, body))
        } else if lookahead.peek(Token![match]) {
            input.parse::<Token![match]>()?;
            let value = input.call(Expr::parse_without_eager_brace)?;
            let mut code = format!("match {} {{\n", self.code(range(&value)));
            let content;
            let braces = braced!(content in input);
            while !content.is_empty() {
                code.push_str(&self.arm(&content, elements)?);
            }
            let mut rest = Vec::new();
            self.comments_before(braces.span.close().byte_range().start, &mut rest);
            code.push_str(&self.writer.statements(rest));
            code.push('}');
            Ok(Piece::Code(code))
        } else {
            Err(lookahead.error())
        }
    }

    fn body(&self, pieces: Vec<Piece>) -> String {
        format!("{{\n{}}}", self.writer.statements(pieces))
    }

    fn arm(&mut self, input: ParseStream<'_>, elements: bool) -> syn::Result<String> {
        let pattern = input.call(Pat::parse_multi_with_leading_vert)?;
        let mut above = Vec::new();
        self.comments_before(range(&pattern).start, &mut above);
        let mut code = self.writer.statements(above);
        code.push_str(&self.code(range(&pattern)));
        if input.parse::<Option<Token![if]>>()?.is_some() {
            let when: Expr = input.parse()?;
            code.push_str(&format!(" if {}", self.code(range(&when))));
        }
        input.parse::<Token![=>]>()?;
        let body = if input.peek(Brace) {
            self.block(input, elements)?.pieces
        } else {
            self.markup(input, elements)?
        };
        input.parse::<Option<Token![,]>>()?;
        code.push_str(&format!(" => {}\n", self.body(body)));
        Ok(code)
    }

    fn element(&mut self, input: ParseStream<'_>) -> syn::Result<Vec<Piece>> {
        let name = if input.peek(Ident::peek_any) {
            name(input)?
        } else {
            "div".to_string()
        };
        let mut classes: Vec<Class> = Vec::new();
        let mut id = None;
        let mut others = Vec::new();
        loop {
            if input.parse::<Option<Token![.]>>()?.is_some() {
                let class = self.name_or_markup(input)?;
                classes.push((class, self.condition(input, true)?));
            } else if input.parse::<Option<Token![#]>>()?.is_some() {
                if id.is_some() {
                    return Err(input.error("a second id"));
                }
                id = Some(self.name_or_markup(input)?);
            } else if input.peek(Ident::peek_any) || input.peek(Lit) {
                self.attribute(input, &mut others)?;
            } else {
                break;
            }
        }

        // The order of `maud`: classes, the ones with a condition last, then the id.
        let mut all = vec![fixed("<"), escaped(&name)];
        if !classes.is_empty() {
            all.push(fixed(" class=\""));
            let mut toggled = Vec::new();
            for (at, (mut class, when)) in classes.into_iter().enumerate() {
                if at > 0 {
                    class.insert(0, fixed(" "));
                }
                match when {
                    Some(when) => toggled.push((class, when)),
                    None => all.extend(class),
                }
            }
            for (class, when) in toggled {
                let start = format!("if {when}");
                all.push(self.braced(&start, class));
            }
            all.push(fixed("\""));
        }
        if let Some(id) = id {
            all.push(fixed(" id=\""));
            all.extend(id);
            all.push(fixed("\""));
        }
        all.extend(others);
        all.push(fixed(">"));
        if input.parse::<Option<Token![;]>>()?.is_none() {
            all.extend(self.block(input, true)?.pieces);
            all.extend([fixed("</"), escaped(&name), fixed(">")]);
        }
        Ok(all)
    }

    /// `name`, `name=value`, `name=[option]` or `name[condition]`
    fn attribute(&mut self, input: ParseStream<'_>, all: &mut Vec<Piece>) -> syn::Result<()> {
        let name = name(input)?;
        input.parse::<Option<Token![?]>>()?;
        let mut start = vec![fixed(" "), escaped(&name)];
        if input.parse::<Option<Token![=]>>()?.is_none() {
            match self.condition(input, true)? {
                Some(when) => {
                    all.push(self.braced(&format!("if {when}"), start));
                }
                None => all.append(&mut start),
            }
            return Ok(());
        }
        start.push(fixed("=\""));
        if let Some(option) = self.condition(input, false)? {
            let value = self.writer.value.clone();
            let when = format!("if let Some({value}) = {option}");
            start.extend([self.splice(&value), fixed("\"")]);
            all.push(self.braced(&when, start));
            return Ok(());
        }
        if input.peek(syn::LitBool) {
            return Err(input.error("not a string"));
        }
        all.append(&mut start);
        all.extend(self.markup(input, false)?);
        all.push(fixed("\""));
        Ok(())
    }

    /// `[condition]` as `before_brace` writes it, if that comes next.
    fn condition(&mut self, input: ParseStream<'_>, alone: bool) -> syn::Result<Option<String>> {
        if !input.peek(Bracket) {
            return Ok(None);
        }
        let content;
        bracketed!(content in input);
        let value: Expr = content.parse()?;
        Ok(Some(self.before_brace(&value, alone)))
    }

    fn name_or_markup(&mut self, input: ParseStream<'_>) -> syn::Result<Vec<Piece>> {
        if input.peek(Ident::peek_any) || input.peek(Lit) {
            Ok(vec![escaped(&name(input)?)])
        } else {
            self.markup(input, false)
        }
    }
}

/// `a-b:c`, whose parts may be numbers, strings or nothing.
fn name(input: ParseStream<'_>) -> syn::Result<String> {
    let mut name = String::new();
    loop {
        if input.peek(Ident::peek_any) {
            name.push_str(&input.call(Ident::parse_any)?.to_string());
        } else if input.peek(LitInt) {
            name.push_str(&input.parse::<LitInt>()?.to_string());
        } else if input.peek(LitStr) {
            name.push_str(&input.parse::<LitStr>()?.value());
        } else if !(input.peek(Token![-]) || input.peek(Token![:])) {
            return Err(input.error("not a name"));
        }
        if input.parse::<Option<Token![-]>>()?.is_some() {
            name.push('-');
        } else if input.parse::<Option<Token![:]>>()?.is_some() {
            name.push(':');
        } else {
            return Ok(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;

    fn after(text: &str) -> String {
        let mut crates = Crate::default();
        crates.standing.insert("maud".into());
        crates.crates.insert("maud".into(), "maud".into());
        let file = syn::parse_file(text).unwrap();
        crates.add(&file, text.parse().unwrap());
        crate::rules::rewrite(text, &crates).unwrap().unwrap().text
    }

    fn lines(template: &str) -> Vec<String> {
        let new = after(&format!(
            "use maud::html;\nfn f() {{ html! {{{template}}} }}\n"
        ));
        let mut lines: Vec<_> = new.lines().skip(1).map(ToString::to_string).collect();
        assert_eq!(lines.remove(0), "let mut markup = String::new();", "{new}");
        assert_eq!(lines.pop().as_deref(), Some("} }"), "{new}");
        assert_eq!(lines.pop().as_deref(), Some("maud::PreEscaped(markup)"));
        lines
    }

    #[test]
    fn what_is_fixed_is_one_text() {
        let all =
            "p.a #b .\"c d\" title=\"<\\n\" data-x:y-1 hidden { \"&\" br; { \"\u{e9}\" } } #x {}";
        let html = r#"<p class="a c d" id="b" title="&lt;\n" data-x:y-1 hidden>&amp;<br>é</p><div id="x"></div>"#;
        let html = html.replace('"', "\\\"");
        assert_eq!(lines(all), [format!("markup.push_str(\"{html}\");")]);
        assert_eq!(
            lines("p a=\"b\";"),
            [r##"markup.push_str(r#"<p a="b">"#);"##]
        );
    }

    #[test]
    fn a_class_with_a_condition_comes_last() {
        assert_eq!(
            lines("p.a[x].b[y == S { z }] c=[d || e] f[g];"),
            [
                "markup.push_str(r#\"<p class=\"\"#);",
                "if x {",
                "markup.push_str(\"a\");",
                "}",
                "if (y == S { z }) {",
                "markup.push_str(\" b\");",
                "}",
                "markup.push_str(r#\"\"\"#);",
                "if let Some(value) = (d || e) {",
                "markup.push_str(r#\" c=\"\"#);",
                "(&&maud::splice(&value)).put(&mut markup);",
                "markup.push_str(r#\"\"\"#);",
                "}",
                "if g {",
                "markup.push_str(\" f\");",
                "}",
                "markup.push_str(\">\");",
            ]
        );
    }

    #[test]
    fn comments_stay_above_what_follows() {
        assert_eq!(
            lines("\n// one\np { // two\n(a /* three */ + 1) } // four\n@match b { /* five */ _ => \"c\", // six\n}"),
            [
                "// one",
                "// two",
                "markup.push_str(\"<p>\");",
                "// three",
                "(&&maud::splice(&(a  + 1))).put(&mut markup);",
                "// four",
                "markup.push_str(\"</p>\");",
                "match b {",
                "// five",
                "_ => {",
                "markup.push_str(\"c\");",
                "}",
                "// six",
                "}",
            ]
        );
    }

    #[test]
    fn html_is_found_by_its_other_names() {
        let is = |text: &str| !after(text).contains("html!") && !after(text).contains(" h!");
        assert!(is("fn f() { maud::html! { p; } }"));
        assert!(is("use maud::html as h;\nfn f() { h! { p; } }"));
        assert!(is("use crate::prelude::*;\nfn f() { vec![html! { p; }] }"));
        assert!(is(
            "use maud::html;\nfn f() -> P { P { a: html! { p; }, b: ::maud::html! {} } }"
        ));
        assert!(is(
            "mod a { pub use maud::html; }\nuse a::html as h;\nfn f() { h! { p; } }"
        ));
        assert!(!is(
            "macro_rules! html { () => {} }\nfn f() { html! { p; } }"
        ));
        assert!(
            !is("use maud::html;\nfn f() { html! { p } }"),
            "`maud` refuses it"
        );
        assert!(after("use maud::html;\nfn f() { html! { p; }.0 }").contains("({\n"));
    }

    #[test]
    fn the_import_goes_with_the_macro() {
        let has = |text: &str| after(text).contains("::html");
        assert!(!has(
            "use maud::html;\nstruct A { html: B }\nfn f(html: A) { html! { (html.html) } }"
        ));
        assert!(!has(
            "mod a { pub use maud::html; }\nuse a::html;\nfn f() { html! {} }"
        ));
        assert!(!has(
            "mod a { pub use maud::html; pub fn html() {} }\nuse a::*;\nfn f() { html! {} }"
        ));
        assert!(!after(
            "mod a { pub use maud::html as h; pub mod b { pub use super::h; } }\nfn f() { a::b::h! {} }"
        )
        .contains(['!', 'h']));
        assert!(has(
            "use crate::prelude::html;\nmod html {}\nfn f() { html::g() }"
        ));
    }

    #[test]
    fn a_value_that_leaves_writes_nothing() {
        assert_eq!(lines("(return a)"), ["return a;"]);
    }

    #[test]
    fn the_crate_may_be_brought_in_whole() {
        let own =
            "pub use maud;\nmod v { use crate::maud::{html, Markup}; fn f() { html! { p; } } }";
        let new = after(own);
        assert!(!new.contains("html"), "{new}");
        assert!(new.contains("Markup"), "{new}");
        let new = after("pub use maud;\nfn f() { crate::maud::html! { p; } }");
        assert!(!new.contains("html"), "{new}");
    }

    #[test]
    fn imports_that_lead_nowhere_end() {
        let new = after("use a::b as a;\nuse a::html;\nuse c::*;\nfn f() { html! { p; } }");
        assert!(new.contains("a::b as a"), "{new}");
        let many: String = (0..4)
            .map(|n| format!("#[cfg(feature = \"f{n}\")] use p::q{n} as p;\n"))
            .collect();
        after(&format!("{many}fn f() {{ p::html! {{ p; }} }}"));
    }

    #[test]
    fn a_macro_of_the_project_stays() {
        let maud = "mod a { use maud::html; fn f() { html! { p; } } }\n";
        let new = after(&format!(
            "{maud}mod b {{ use crate::x::html; fn f() {{ html!(1) }} }}"
        ));
        assert_eq!(new.matches("PreEscaped").count(), 1, "{new}");
        let new = after(&format!(
            "{maud}mod b {{ macro_rules! html {{ () => {{}} }} fn f() {{ html!(1) }} }}"
        ));
        assert_eq!(new.matches("PreEscaped").count(), 1, "{new}");
    }

    #[test]
    fn what_has_the_name_too_stays_imported() {
        let new = after(
            "mod p { pub use maud::html; pub fn html() {} }\nmod v { use crate::p::html; fn f() { html! { (html()) } } }",
        );
        assert!(new.contains("p::html"), "{new}");
        assert!(!new.contains("maud::html"), "{new}");
    }
}
