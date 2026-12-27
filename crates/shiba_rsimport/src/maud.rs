//! R37: each `html!` of `maud` as the code that the macro stands for: text goes to a
//! `String`, and a value in parentheses to `maud::splice`. This runs before every other
//! rule but R32 and R34, so those rules see the expressions in it.
//!
//! The syntax and the order of the output are those of `maud_macros` 0.27.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use proc_macro2::{TokenStream, TokenTree};
use syn::ext::IdentExt;
use syn::parse::{ParseStream, Parser};
use syn::visit::{self, Visit};
use syn::{braced, bracketed, parenthesized, token, Expr, Lit, Token};

use crate::cargo::CargoPackage;
use crate::edits::Edits;
use crate::expand::{files_of, imports_at, loose, moved, word_in, Expanded, Spans};
use crate::rules::{is_format, range};
use crate::{layout, names, tree, Finding, Kind};

pub const RULE: &str = "R37 maud";
const CRATE: &str = "maud";
/// The macro's name.
pub const HTML: &str = "html";
/// How deep one can be in another.
const PASSES: usize = 100;

// ---- reading ---------------------------------------------------------------

struct Block {
    nodes: Vec<Node>,
    end: usize,
}

struct Node {
    at: usize,
    kind: Box<NodeKind>,
}

enum NodeKind {
    Block(Block),
    Text(String),
    Splice(Splice),
    Element(Element),
    Let(syn::Local),
    If(If),
    For(syn::Pat, Expr, Block),
    While(Expr, Block),
    Match(Expr, Vec<Arm>),
    /// A lone `;`.
    Nothing,
}

/// An expression, and all that is between its parentheses.
struct Splice {
    expr: Box<Expr>,
    at: Range<usize>,
}

struct Element {
    name: Option<String>,
    attributes: Vec<Attribute>,
    body: Option<Block>,
}

struct If {
    cond: Expr,
    then: Block,
    other: Option<Other>,
}

enum Other {
    If(Box<If>),
    Block(Block),
}

struct Arm {
    pat: syn::Pat,
    guard: Option<Expr>,
    body: Node,
}

enum Attribute {
    Class(Name, Option<Splice>),
    Id(Name),
    Named(String, Value),
}

/// The name of a class or id, or what makes one.
enum Name {
    Text(String),
    Node(Node),
}

enum Value {
    Empty,
    Toggled(Splice),
    Optional(Splice),
    Node(Node),
}

struct Reader {
    /// The identifiers that are text.
    words: Vec<syn::Ident>,
}

/// What `html!` was given.
fn read(tokens: TokenStream) -> syn::Result<(Block, Vec<syn::Ident>)> {
    let mut reader = Reader { words: Vec::new() };
    let block = (|input: ParseStream<'_>| reader.block(input, usize::MAX)).parse2(tokens)?;
    Ok((block, reader.words))
}

fn at(input: ParseStream<'_>) -> usize {
    input.span().byte_range().start
}

impl Reader {
    fn block(&mut self, input: ParseStream<'_>, end: usize) -> syn::Result<Block> {
        let mut nodes = Vec::new();
        while !input.is_empty() {
            nodes.push(self.node(input, true, true)?);
        }
        Ok(Block { nodes, end })
    }

    fn braces(&mut self, input: ParseStream<'_>, elements: bool) -> syn::Result<Block> {
        let content;
        let braces = braced!(content in input);
        let end = braces.span.close().byte_range().start;
        let mut nodes = Vec::new();
        while !content.is_empty() {
            nodes.push(self.node(&content, elements, true)?);
        }
        Ok(Block { nodes, end })
    }

    /// `lets`: whether a `@let` can be here.
    fn node(&mut self, input: ParseStream<'_>, elements: bool, lets: bool) -> syn::Result<Node> {
        let at = at(input);
        let keyword = input.peek(Token![let])
            || input.peek(Token![if])
            || input.peek(Token![else])
            || input.peek(Token![for])
            || input.peek(Token![while])
            || input.peek(Token![match]);
        let kind = if keyword {
            return Err(input.error("this keyword needs an `@`"));
        } else if input.peek(token::Brace) {
            NodeKind::Block(self.braces(input, elements)?)
        } else if input.peek(Lit) {
            match input.parse()? {
                Lit::Str(text) => NodeKind::Text(text.value()),
                // The macro writes nothing for it.
                Lit::Bool(_) => NodeKind::Text(String::new()),
                other => return Err(syn::Error::new(other.span(), "this is not a string")),
            }
        } else if input.peek(token::Paren) {
            let content;
            parenthesized!(content in input);
            NodeKind::Splice(splice(&content)?)
        } else if elements
            && (input.peek(syn::Ident::peek_any) || input.peek(Token![.]) || input.peek(Token![#]))
        {
            NodeKind::Element(self.element(input)?)
        } else if input.peek(Token![@]) {
            input.parse::<Token![@]>()?;
            if input.peek(Token![let]) {
                if !lets {
                    return Err(input.error("`@let` is only for blocks"));
                }
                match input.parse()? {
                    syn::Stmt::Local(local) => NodeKind::Let(local),
                    _ => return Err(input.error("this is no `@let`")),
                }
            } else {
                self.control(input, elements)?
            }
        } else if input.peek(Token![;]) {
            input.parse::<Token![;]>()?;
            NodeKind::Nothing
        } else {
            return Err(input.error("no markup starts with this"));
        };
        let kind = Box::new(kind);
        Ok(Node { at, kind })
    }

    fn control(&mut self, input: ParseStream<'_>, elements: bool) -> syn::Result<NodeKind> {
        if input.peek(Token![if]) {
            return Ok(NodeKind::If(self.condition(input, elements)?));
        }
        if input.parse::<Option<Token![for]>>()?.is_some() {
            let pat = syn::Pat::parse_multi_with_leading_vert(input)?;
            input.parse::<Token![in]>()?;
            let expr = Expr::parse_without_eager_brace(input)?;
            return Ok(NodeKind::For(pat, expr, self.braces(input, elements)?));
        }
        if input.parse::<Option<Token![while]>>()?.is_some() {
            let cond = Expr::parse_without_eager_brace(input)?;
            return Ok(NodeKind::While(cond, self.braces(input, elements)?));
        }
        input.parse::<Token![match]>()?;
        let expr = Expr::parse_without_eager_brace(input)?;
        let content;
        braced!(content in input);
        let mut arms = Vec::new();
        while !content.is_empty() {
            let pat = syn::Pat::parse_multi_with_leading_vert(&content)?;
            let guard = match content.parse::<Option<Token![if]>>()? {
                Some(_) => Some(content.parse()?),
                None => None,
            };
            content.parse::<Token![=>]>()?;
            let body = self.node(&content, elements, true)?;
            content.parse::<Option<Token![,]>>()?;
            arms.push(Arm { pat, guard, body });
        }
        Ok(NodeKind::Match(expr, arms))
    }

    fn condition(&mut self, input: ParseStream<'_>, elements: bool) -> syn::Result<If> {
        input.parse::<Token![if]>()?;
        let cond = Expr::parse_without_eager_brace(input)?;
        let then = self.braces(input, elements)?;
        let mut other = None;
        if input.peek(Token![@]) && input.peek2(Token![else]) {
            input.parse::<Token![@]>()?;
            input.parse::<Token![else]>()?;
            other = Some(if input.peek(Token![if]) {
                Other::If(Box::new(self.condition(input, elements)?))
            } else {
                Other::Block(self.braces(input, elements)?)
            });
        }
        Ok(If { cond, then, other })
    }

    fn element(&mut self, input: ParseStream<'_>) -> syn::Result<Element> {
        let name = if input.peek(syn::Ident::peek_any) {
            Some(self.name(input)?)
        } else {
            None
        };
        let mut attributes = Vec::new();
        while input.peek(syn::Ident::peek_any)
            || input.peek(Lit)
            || input.peek(Token![.])
            || input.peek(Token![#])
        {
            let start = input.span();
            let new = self.attribute(input)?;
            let twice = matches!(new, Attribute::Id(_))
                && (attributes.iter()).any(|known| matches!(known, Attribute::Id(_)));
            if twice {
                return Err(syn::Error::new(start, "a second id"));
            }
            attributes.push(new);
        }
        let body = if input.peek(token::Brace) {
            Some(self.braces(input, true)?)
        } else {
            input.parse::<Token![;]>()?;
            None
        };
        Ok(Element {
            name,
            attributes,
            body,
        })
    }

    fn attribute(&mut self, input: ParseStream<'_>) -> syn::Result<Attribute> {
        if input.parse::<Option<Token![.]>>()?.is_some() {
            let name = self.name_or_node(input)?;
            let toggle = if input.peek(token::Bracket) {
                Some(brackets(input)?)
            } else {
                None
            };
            return Ok(Attribute::Class(name, toggle));
        }
        if input.parse::<Option<Token![#]>>()?.is_some() {
            return Ok(Attribute::Id(self.name_or_node(input)?));
        }
        let name = self.name(input)?;
        input.parse::<Option<Token![?]>>()?;
        let value = if input.parse::<Option<Token![=]>>()?.is_some() {
            if input.peek(syn::LitBool) {
                return Err(input.error("the value of an attribute is a string"));
            }
            if input.peek(token::Bracket) {
                Value::Optional(brackets(input)?)
            } else {
                Value::Node(self.node(input, false, false)?)
            }
        } else if input.peek(token::Bracket) {
            Value::Toggled(brackets(input)?)
        } else {
            Value::Empty
        };
        Ok(Attribute::Named(name, value))
    }

    fn name_or_node(&mut self, input: ParseStream<'_>) -> syn::Result<Name> {
        if input.peek(syn::Ident::peek_any) || input.peek(Lit) {
            return Ok(Name::Text(self.name(input)?));
        }
        Ok(Name::Node(self.node(input, false, false)?))
    }

    /// Words, numbers and strings with `-` and `:` between them.
    fn name(&mut self, input: ParseStream<'_>) -> syn::Result<String> {
        let mut name = String::new();
        loop {
            if input.peek(syn::Ident::peek_any) {
                let word = input.call(syn::Ident::parse_any)?;
                name.push_str(&word.to_string());
                self.words.push(word);
            } else if input.peek(syn::LitInt) {
                name.push_str(&input.parse::<syn::LitInt>()?.to_string());
            } else if input.peek(syn::LitStr) {
                name.push_str(&input.parse::<syn::LitStr>()?.value());
            } else if !(input.peek(Token![-]) || input.peek(Token![:])) {
                return Err(input.error("this is no name"));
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
}

/// All of `input`, which is one expression.
fn splice(input: ParseStream<'_>) -> syn::Result<Splice> {
    let tokens: TokenStream = input.fork().parse()?;
    let mut tokens = tokens.into_iter().map(|token| token.span().byte_range());
    let start = tokens.next().unwrap_or_default();
    let end = tokens.last().unwrap_or_else(|| start.clone()).end;
    let expr = Box::new(input.parse()?);
    if !input.is_empty() {
        return Err(input.error("one expression ends here"));
    }
    Ok(Splice {
        expr,
        at: start.start..end,
    })
}

fn brackets(input: ParseStream<'_>) -> syn::Result<Splice> {
    let content;
    bracketed!(content in input);
    splice(&content)
}

/// What is Rust in the arguments of an `html!`, given to `visitor`, and the words in them
/// that are text. `None` if they do not parse.
pub fn visit_html(call: &syn::Macro, visitor: &mut impl for<'a> Visit<'a>) -> Option<Words> {
    fn block(of: &Block, visitor: &mut impl for<'a> Visit<'a>) {
        of.nodes.iter().for_each(|one| node(one, visitor));
    }
    fn condition(of: &If, visitor: &mut impl for<'a> Visit<'a>) {
        visitor.visit_expr(&of.cond);
        block(&of.then, visitor);
        match &of.other {
            Some(Other::If(other)) => condition(other, visitor),
            Some(Other::Block(other)) => block(other, visitor),
            None => {}
        }
    }
    fn element(of: &Element, visitor: &mut impl for<'a> Visit<'a>) {
        for one in &of.attributes {
            match one {
                Attribute::Class(name, toggle) => {
                    if let Name::Node(name) = name {
                        node(name, visitor);
                    }
                    if let Some(toggle) = toggle {
                        visitor.visit_expr(&toggle.expr);
                    }
                }
                Attribute::Id(Name::Node(value)) | Attribute::Named(_, Value::Node(value)) => {
                    node(value, visitor);
                }
                Attribute::Named(_, Value::Toggled(value) | Value::Optional(value)) => {
                    visitor.visit_expr(&value.expr);
                }
                Attribute::Id(Name::Text(_)) | Attribute::Named(_, Value::Empty) => {}
            }
        }
        if let Some(body) = &of.body {
            block(body, visitor);
        }
    }
    fn node(of: &Node, visitor: &mut impl for<'a> Visit<'a>) {
        match &*of.kind {
            NodeKind::Block(inner) => block(inner, visitor),
            NodeKind::Splice(value) => visitor.visit_expr(&value.expr),
            NodeKind::Element(inner) => element(inner, visitor),
            NodeKind::Let(local) => visitor.visit_local(local),
            NodeKind::If(inner) => condition(inner, visitor),
            NodeKind::For(pat, expr, body) => {
                visitor.visit_pat(pat);
                visitor.visit_expr(expr);
                block(body, visitor);
            }
            NodeKind::While(cond, body) => {
                visitor.visit_expr(cond);
                block(body, visitor);
            }
            NodeKind::Match(expr, arms) => {
                visitor.visit_expr(expr);
                for arm in arms {
                    visitor.visit_pat(&arm.pat);
                    if let Some(guard) = &arm.guard {
                        visitor.visit_expr(guard);
                    }
                    node(&arm.body, visitor);
                }
            }
            NodeKind::Text(_) | NodeKind::Nothing => {}
        }
    }
    let (all, words) = read(call.tokens.clone()).ok()?;
    block(&all, visitor);
    Some(words)
}

pub type Words = Vec<syn::Ident>;

// ---- writing ---------------------------------------------------------------

/// Rust code: new text, and places of the old.
enum Piece {
    New(String),
    Old(Range<usize>),
}

struct Writer<'a> {
    text: &'a str,
    known: &'a Known,
    /// The `String`'s name.
    out: &'a str,
    pieces: Vec<Piece>,
    /// Text that is not written yet.
    tail: String,
    /// The length of the text written.
    length: usize,
    /// The comments of the macro that are still to come.
    comments: Vec<Range<usize>>,
    /// Those that go before the next statement.
    noted: Vec<Range<usize>>,
}

/// The comments between the tokens of `tokens`, and in `within`.
fn comments(text: &str, within: Range<usize>, tokens: TokenStream) -> Vec<Range<usize>> {
    fn leaves(tokens: TokenStream, out: &mut Vec<Range<usize>>) {
        for token in tokens {
            if let TokenTree::Group(group) = token {
                out.push(group.span_open().byte_range());
                leaves(group.stream(), out);
                out.push(group.span_close().byte_range());
            } else {
                out.push(token.span().byte_range());
            }
        }
    }
    let mut taken = Vec::new();
    leaves(tokens, &mut taken);
    taken.push(within.end..within.end);
    let mut found = Vec::new();
    let mut start = within.start;
    for next in taken {
        let gap = text.get(start..next.start).unwrap_or_default();
        let mut done = 0;
        while let Some(at) = gap[done..].find('/').map(|at| done + at) {
            let rest = &gap[at..];
            let length = if rest.starts_with("//") {
                rest.find('\n').unwrap_or(rest.len())
            } else {
                block_comment(rest)
            };
            found.push(start + at..start + at + length);
            done = at + length;
        }
        start = start.max(next.end);
    }
    found
}

/// The length of the block comment at the start of `text`.
fn block_comment(text: &str) -> usize {
    let mut depth = 0;
    let mut at = 0;
    while at < text.len() {
        let rest = &text.as_bytes()[at..];
        if rest.starts_with(b"/*") {
            depth += 1;
            at += 2;
        } else if rest.starts_with(b"*/") {
            depth -= 1;
            at += 2;
            if depth == 0 {
                return at;
            }
        } else {
            at += 1;
        }
    }
    text.len()
}

/// `text` as a string literal.
fn literal(text: &str) -> String {
    let quotes = text.contains(['"', '\\']);
    if !quotes || text.contains("\"#") || text.contains(char::is_control) {
        return format!("{text:?}");
    }
    format!("r#\"{text}\"#")
}

impl Writer<'_> {
    fn escaped(&mut self, text: &str) {
        for ch in text.chars() {
            match ch {
                '&' => self.tail.push_str("&amp;"),
                '<' => self.tail.push_str("&lt;"),
                '>' => self.tail.push_str("&gt;"),
                '"' => self.tail.push_str("&quot;"),
                _ => self.tail.push(ch),
            }
        }
    }

    fn code(&mut self, text: impl Into<String>) {
        self.pieces.push(Piece::New(text.into()));
    }

    fn old(&mut self, at: Range<usize>) {
        self.comments.retain(|comment| !at.contains(&comment.start));
        self.pieces.push(Piece::Old(at));
    }

    /// The comments before `at` go to the next statement.
    fn reach(&mut self, at: usize) {
        let later = self.comments.partition_point(|comment| comment.start < at);
        self.noted.extend(self.comments.drain(..later));
    }

    /// Write what is due, before a statement or the end of a block.
    fn cut(&mut self) {
        for comment in std::mem::take(&mut self.noted) {
            self.pieces.push(Piece::Old(comment));
            self.code("\n");
        }
        if !self.tail.is_empty() {
            let tail = std::mem::take(&mut self.tail);
            self.length += tail.len();
            self.code(format!("{}.push_str({});\n", self.out, literal(&tail)));
        }
    }

    fn block(&mut self, block: &Block) -> syn::Result<()> {
        for node in &block.nodes {
            self.node(node)?;
        }
        self.reach(block.end);
        Ok(())
    }

    /// ` { .. }`
    fn braces(&mut self, block: &Block) -> syn::Result<()> {
        self.code(" {\n");
        self.block(block)?;
        self.cut();
        self.code("}");
        Ok(())
    }

    fn node(&mut self, node: &Node) -> syn::Result<()> {
        self.reach(node.at);
        match &*node.kind {
            NodeKind::Block(block) => self.inner(block)?,
            NodeKind::Text(text) => self.escaped(text),
            NodeKind::Splice(value) => self.splice(value)?,
            NodeKind::Element(element) => self.element(element)?,
            NodeKind::Let(local) => {
                self.cut();
                self.old(range(local));
                self.code("\n");
            }
            NodeKind::If(condition) => {
                self.cut();
                self.condition(condition)?;
                self.code("\n");
            }
            NodeKind::For(pat, expr, body) => {
                self.cut();
                self.code("for ");
                self.old(range(pat));
                self.code(" in ");
                self.head("for _ in", expr, range(expr));
                self.braces(body)?;
                self.code("\n");
            }
            NodeKind::While(cond, body) => {
                self.cut();
                self.code("while ");
                self.old(range(cond));
                self.braces(body)?;
                self.code("\n");
            }
            NodeKind::Match(expr, arms) => {
                self.cut();
                self.code("match ");
                self.old(range(expr));
                self.code(" {\n");
                for arm in arms {
                    self.old(range(&arm.pat));
                    if let Some(guard) = &arm.guard {
                        self.code(" if ");
                        self.old(range(guard));
                    }
                    self.code(" => {\n");
                    match &*arm.body.kind {
                        NodeKind::Block(block) => self.block(block)?,
                        _ => self.node(&arm.body)?,
                    }
                    self.cut();
                    self.code("}\n");
                }
                self.code("}\n");
            }
            NodeKind::Nothing => {}
        }
        Ok(())
    }

    /// A block has braces only for a `@let`, whose name ends with it.
    fn inner(&mut self, block: &Block) -> syn::Result<()> {
        let lets = |node: &Node| matches!(*node.kind, NodeKind::Let(_));
        if !block.nodes.iter().any(lets) {
            return self.block(block);
        }
        self.cut();
        self.code("{\n");
        self.block(block)?;
        self.cut();
        self.code("}\n");
        Ok(())
    }

    fn condition(&mut self, of: &If) -> syn::Result<()> {
        self.code("if ");
        self.old(range(&of.cond));
        self.braces(&of.then)?;
        match &of.other {
            Some(Other::If(other)) => {
                self.code(" else ");
                self.condition(other)
            }
            Some(Other::Block(other)) => {
                self.code(" else");
                self.braces(other)
            }
            None => Ok(()),
        }
    }

    /// `expr` after `before`, in parentheses if it would read otherwise without them.
    fn head(&mut self, before: &str, expr: &Expr, at: Range<usize>) {
        let source = &self.text[at.clone()];
        let read = match syn::parse_str(&format!("{before} {source}\n{{}}")) {
            Ok(Expr::If(syn::ExprIf { cond, .. })) => match *cond {
                Expr::Let(cond) => Some(*cond.expr),
                cond => Some(cond),
            },
            Ok(Expr::ForLoop(found)) => Some(*found.expr),
            _ => None,
        };
        let same = |found: &Expr| {
            use quote::ToTokens;
            found.to_token_stream().to_string() == expr.to_token_stream().to_string()
        };
        if read.is_some_and(|found| same(&found)) {
            self.old(at);
        } else {
            self.code("(");
            self.old(at);
            self.code(")");
        }
    }

    fn splice(&mut self, value: &Splice) -> syn::Result<()> {
        match &*value.expr {
            Expr::Lit(syn::ExprLit {
                lit: Lit::Str(text),
                ..
            }) => {
                self.reach(value.at.end);
                self.escaped(&text.value());
                return Ok(());
            }
            Expr::Macro(call) if self.known.is_html(&call.mac.path) => {
                let (inner, _) = read(call.mac.tokens.clone())?;
                self.inner(&inner)?;
                self.reach(value.at.end);
                return Ok(());
            }
            _ => {}
        }
        self.cut();
        self.code("maud::splice(&");
        let mut at = value.at.clone();
        match &*value.expr {
            // shiba has no value of this type; the text is the same.
            Expr::Macro(call) if call.mac.path.is_ident("format_args") => {
                self.code("format");
                at.start = range(&call.mac.path).end;
                self.old(at);
            }
            expr if loose(expr) => {
                self.code("(");
                self.old(at);
                self.code(")");
            }
            _ => self.old(at),
        }
        self.code(format!(").put(&mut {});\n", self.out));
        Ok(())
    }

    fn name(&mut self, name: &Name) -> syn::Result<()> {
        match name {
            Name::Text(text) => {
                self.escaped(text);
                Ok(())
            }
            Name::Node(node) => self.node(node),
        }
    }

    fn toggled(
        &mut self,
        cond: &Splice,
        then: impl FnOnce(&mut Self) -> syn::Result<()>,
    ) -> syn::Result<()> {
        self.cut();
        self.code("if ");
        self.head("if", &cond.expr, cond.at.clone());
        self.code(" {\n");
        then(self)?;
        self.cut();
        self.code("}\n");
        Ok(())
    }

    fn element(&mut self, element: &Element) -> syn::Result<()> {
        let name = element.name.as_deref().unwrap_or("div");
        self.tail.push('<');
        self.escaped(name);
        // Classes come first, those with a condition last, then the id.
        let mut classes = Vec::new();
        for attribute in &element.attributes {
            if let Attribute::Class(name, toggle) = attribute {
                classes.push((classes.len(), name, toggle.as_ref()));
            }
        }
        if !classes.is_empty() {
            self.tail.push_str(" class=\"");
            for (place, name, _) in classes.iter().filter(|(.., toggle)| toggle.is_none()) {
                if *place > 0 {
                    self.tail.push(' ');
                }
                self.name(name)?;
            }
            for (place, name, toggle) in &classes {
                let Some(toggle) = toggle else { continue };
                self.toggled(toggle, |own| {
                    if *place > 0 {
                        own.tail.push(' ');
                    }
                    own.name(name)
                })?;
            }
            self.tail.push('"');
        }
        for attribute in &element.attributes {
            if let Attribute::Id(name) = attribute {
                self.tail.push_str(" id=\"");
                self.name(name)?;
                self.tail.push('"');
            }
        }
        for attribute in &element.attributes {
            let Attribute::Named(name, value) = attribute else {
                continue;
            };
            match value {
                Value::Empty => {
                    self.tail.push(' ');
                    self.escaped(name);
                }
                Value::Toggled(cond) => self.toggled(cond, |own| {
                    own.tail.push(' ');
                    own.escaped(name);
                    Ok(())
                })?,
                Value::Optional(option) => {
                    self.cut();
                    self.code("if let Some(value) = ");
                    self.head("if let _ =", &option.expr, option.at.clone());
                    self.code(" {\n");
                    self.tail.push(' ');
                    self.escaped(name);
                    self.tail.push_str("=\"");
                    self.cut();
                    self.code(format!("maud::splice(&value).put(&mut {});\n", self.out));
                    self.tail.push('"');
                    self.cut();
                    self.code("}\n");
                }
                Value::Node(node) => {
                    self.tail.push(' ');
                    self.escaped(name);
                    self.tail.push_str("=\"");
                    self.node(node)?;
                    self.tail.push('"');
                }
            }
        }
        self.tail.push('>');
        if let Some(body) = &element.body {
            // Without braces: the macro has none, so a `@let` goes on after the element.
            self.block(body)?;
            self.tail.push_str("</");
            self.escaped(name);
            self.tail.push('>');
        }
        Ok(())
    }
}

/// One `html!`.
struct Call {
    /// With the path, and `.into_string()` if that is after it.
    at: Range<usize>,
    /// The place of the arguments.
    inner: Range<usize>,
    tokens: TokenStream,
    /// It is the value of a block, so it needs no braces.
    tail: bool,
    /// It is in a macro that may read `{` its own way.
    inside: bool,
    /// `.into_string()` is after it.
    string: bool,
}

impl Call {
    /// What to put in place of it.
    fn written(&self, text: &str, known: &Known) -> syn::Result<Spans> {
        let (block, _) = read(self.tokens.clone())?;
        let source = &text[self.at.clone()];
        let out = ["out", "buffer", "markup"]
            .map(String::from)
            .into_iter()
            .chain((2..=source.len()).map(|count| format!("out_{count}")))
            .find(|name| !word_in(source, name))
            .unwrap_or_default();
        let mut writer = Writer {
            text,
            known,
            out: &out,
            pieces: Vec::new(),
            tail: String::new(),
            length: 0,
            comments: comments(text, self.inner.clone(), self.tokens.clone()),
            noted: Vec::new(),
        };
        writer.block(&block)?;
        writer.reach(usize::MAX);
        let ty = known.string;
        let whole = |value: String| {
            if self.string {
                value
            } else {
                format!("maud::PreEscaped({value})")
            }
        };
        if writer.pieces.is_empty() && writer.noted.is_empty() {
            let value = match writer.tail.as_str() {
                "" => format!("{ty}::new()"),
                text => format!("{}.to_string()", literal(text)),
            };
            return Ok(vec![(self.at.clone(), whole(value))]);
        }
        writer.cut();
        let made = match writer.length {
            0 => format!("{ty}::new()"),
            length => format!("{ty}::with_capacity({length})"),
        };
        let more = text[self.at.end..].trim_start();
        let ends = more.is_empty() || more.starts_with([',', ';', ')', ']', '}']);
        let apart = self.inside || !(ends || more.starts_with("//"));
        let (open, close) = match (self.tail, apart) {
            (true, _) => ("", ""),
            (_, true) => ("({\n", "\n})"),
            _ => ("{\n", "\n}"),
        };
        let mut new = format!("{open}let mut {out} = {made};\n");
        let mut spans = Vec::new();
        let mut done = self.at.start;
        for piece in writer.pieces {
            match piece {
                Piece::New(more) => new.push_str(&more),
                // What stays in its place keeps its line.
                Piece::Old(at) if at.start >= done => {
                    let new = std::mem::take(&mut new);
                    // The last new line is the one before it in the old text.
                    let old = text[done..at.start].rfind('\n').map(|end| done + end);
                    match (old, new.rsplit_once('\n')) {
                        (Some(old), Some((before, after))) => {
                            spans.push((done..old, before.to_string()));
                            spans.push((old + 1..at.start, after.to_string()));
                        }
                        _ => spans.push((done..at.start, new)),
                    }
                    done = at.end;
                }
                Piece::Old(at) => new.push_str(&text[at]),
            }
        }
        new.push_str(&whole(out.clone()));
        new.push_str(close);
        spans.push((done..self.at.end, new));
        Ok(spans)
    }
}

// ---- finding ---------------------------------------------------------------

/// What a file's names mean.
struct Known {
    /// The first parts of the project's own paths.
    own: Rc<BTreeSet<String>>,
    /// The names of the macro; `None` for one that is another's.
    names: BTreeMap<String, bool>,
    /// `String`, or its path where that is another type.
    string: &'static str,
}

impl Known {
    fn of(text: &str, file: &syn::File, own: &Rc<BTreeSet<String>>) -> Known {
        // It may come from a `*`.
        let free = !text.contains("macro_rules! html");
        let mut names = BTreeMap::from([(HTML.to_string(), free)]);
        for leaf in names::uses(file).into_iter().flat_map(|item| item.leaves) {
            let local = leaf.local().to_string();
            let ours = leaf.path.last().is_some_and(|last| last == HTML)
                && (leaf.path.first()).is_some_and(|root| root == CRATE || own.contains(root));
            if !leaf.glob && (ours || local == HTML) {
                // An item may have the same name as the macro.
                let known = names.entry(local).or_insert(false);
                *known = ours || *known && own.contains(&leaf.path[0]);
            }
        }
        let other = ["struct String", "enum String", "type String", "as String"]
            .iter()
            .any(|name| word_in(text, name));
        Known {
            own: own.clone(),
            names,
            string: if other {
                "std::string::String"
            } else {
                "String"
            },
        }
    }

    fn names(&self, path: &[String]) -> bool {
        match path {
            [name] => self.names.get(name).copied().unwrap_or(false),
            [root, .., name] => name == HTML && (root == CRATE || self.own.contains(root)),
            [] => false,
        }
    }

    fn is_html(&self, path: &syn::Path) -> bool {
        let path: Vec<String> = (path.segments.iter())
            .map(|part| part.ident.to_string())
            .collect();
        self.names(&path)
    }
}

struct Calls<'a> {
    text: &'a str,
    known: &'a Known,
    /// Where a call starts that is the value of its block.
    tails: BTreeSet<usize>,
    found: Vec<Call>,
}

impl Calls<'_> {
    fn add(&mut self, start: usize, group: &proc_macro2::Group, inside: bool) {
        let end = group.span_close().byte_range().end;
        let after = self.text[end..].trim_start();
        let string = (after.strip_prefix('.'))
            .and_then(|rest| rest.trim_start().strip_prefix("into_string()"));
        let end = string.map_or(end, |rest| self.text.len() - rest.len());
        self.found.push(Call {
            at: start..end,
            inner: group.span_open().byte_range().end..group.span_close().byte_range().start,
            tokens: group.stream(),
            tail: self.tails.contains(&start),
            inside,
            string: string.is_some(),
        });
    }

    /// Those in the arguments of a macro.
    fn scan(&mut self, tokens: TokenStream, inside: bool) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let punct = |at: usize, ch: char| matches!(tokens.get(at), Some(TokenTree::Punct(punct)) if punct.as_char() == ch);
        for (at, token) in tokens.iter().enumerate() {
            let TokenTree::Group(group) = token else {
                continue;
            };
            let name = match at.checked_sub(2).map(|before| &tokens[before]) {
                Some(TokenTree::Ident(name)) if punct(at - 1, '!') => name.to_string(),
                _ => {
                    self.scan(group.stream(), inside);
                    continue;
                }
            };
            let mut path = vec![name.clone()];
            let mut first = at - 2;
            while first >= 2 && punct(first - 1, ':') && punct(first - 2, ':') {
                first -= 2;
                match first.checked_sub(1).map(|before| &tokens[before]) {
                    Some(TokenTree::Ident(part)) => {
                        path.insert(0, part.to_string());
                        first -= 1;
                    }
                    _ => break,
                }
            }
            if self.known.names(&path) {
                self.add(tokens[first].span().byte_range().start, group, inside);
            } else if !is_code(&name) {
                self.scan(group.stream(), !plain(&name));
            }
        }
    }
}

/// Macros that take code as text.
fn is_code(name: &str) -> bool {
    ["macro_rules", "stringify", "quote", "quote_spanned"].contains(&name)
}

/// Macros that take expressions.
fn plain(name: &str) -> bool {
    is_format(name) || ["vec", "matches", "dbg"].contains(&name)
}

impl<'ast> Visit<'ast> for Calls<'_> {
    fn visit_block(&mut self, block: &'ast syn::Block) {
        let value = match block.stmts.last() {
            Some(syn::Stmt::Macro(last)) if last.semi_token.is_none() && last.attrs.is_empty() => {
                Some(&last.mac)
            }
            Some(syn::Stmt::Expr(Expr::Macro(last), None)) if last.attrs.is_empty() => {
                Some(&last.mac)
            }
            Some(syn::Stmt::Expr(Expr::MethodCall(last), None)) if last.args.is_empty() => {
                match &*last.receiver {
                    Expr::Macro(on) if last.method == "into_string" => Some(&on.mac),
                    _ => None,
                }
            }
            _ => None,
        };
        self.tails.extend(value.map(|call| range(&call.path).start));
        visit::visit_block(self, block);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let name = (call.path.segments.last())
            .map(|part| part.ident.to_string())
            .unwrap_or_default();
        if !self.known.is_html(&call.path) {
            if !is_code(&name) {
                self.scan(call.tokens.clone(), !plain(&name));
            }
            return;
        }
        let (delimiter, span) = match &call.delimiter {
            syn::MacroDelimiter::Paren(it) => (proc_macro2::Delimiter::Parenthesis, it.span),
            syn::MacroDelimiter::Brace(it) => (proc_macro2::Delimiter::Brace, it.span),
            syn::MacroDelimiter::Bracket(it) => (proc_macro2::Delimiter::Bracket, it.span),
        };
        let mut group = proc_macro2::Group::new(delimiter, call.tokens.clone());
        group.set_span(span.join());
        self.add(range(&call.path).start, &group, false);
    }
}

// ---- the project -----------------------------------------------------------

struct File {
    path: PathBuf,
    text: String,
    lines: Vec<usize>,
    /// How many were written out.
    count: usize,
    /// Why others were not, by the old line.
    refused: Vec<(usize, String)>,
}

impl File {
    /// Write out what can be.
    fn expand(&mut self, own: &Rc<BTreeSet<String>>) {
        for _ in 0..PASSES {
            let Ok(file) = tree::parse(&self.text, syn::parse_file) else {
                return;
            };
            let known = Known::of(&self.text, &file, own);
            let mut calls = Calls {
                text: &self.text,
                known: &known,
                tails: BTreeSet::new(),
                found: Vec::new(),
            };
            calls.visit_file(&file);
            let mut refused = Vec::new();
            let mut made = Vec::new();
            for call in calls.found {
                let line = self.lines[self.text[..call.at.start].matches('\n').count()];
                match call.written(&self.text, &known) {
                    Ok(spans) => made.push((line, spans)),
                    Err(why) => refused.push((line, format!("`html!` was not written out: {why}"))),
                }
            }
            if made.is_empty() {
                self.refused = refused;
                return;
            }
            let all: Spans = made.iter().flat_map(|(_, spans)| spans.clone()).collect();
            if self.put(&all) {
                self.count += made.len();
                continue;
            }
            // One of them is at fault.
            let good = made.iter().any(|(_, spans)| self.put(spans));
            if good {
                self.count += 1;
                continue;
            }
            let why = "`html!` was not written out: the result is not Rust";
            refused.extend(made.into_iter().map(|(line, _)| (line, why.to_string())));
            self.refused = refused;
            return;
        }
    }

    /// Make the changes, unless the result does not parse.
    fn put(&mut self, spans: &Spans) -> bool {
        let mut edits = Edits::default();
        for (at, new) in spans {
            edits.replace(at.clone(), new.clone());
        }
        let Some(new) = edits.apply(&self.text) else {
            return false;
        };
        if tree::parse(&new, syn::parse_file).is_err() {
            return false;
        }
        self.lines = moved(&self.text, &self.lines, spans);
        self.text = new;
        true
    }
}

/// Write out every `html!` of the packages that use `maud`.
pub fn run(
    source: &Path,
    packages: &[CargoPackage],
    bundled: &[PathBuf],
    files: &mut HashMap<PathBuf, Arc<Expanded>>,
    findings: &mut Vec<Finding>,
) {
    if layout::stand_in(CRATE, bundled).is_none() {
        return;
    }
    let own: BTreeSet<String> = (packages.iter())
        .filter_map(|package| Some(package.lib.as_ref()?.name.replace('-', "_")))
        .chain(["crate", "self", "super"].map(String::from))
        .collect();
    let own = Rc::new(own);
    let uses = |package: &&CargoPackage| {
        (package.deps.iter()).any(|dep| dep.is_crate() && dep.package == CRATE)
    };
    let mut all: Vec<File> = Vec::new();
    for package in packages.iter().filter(uses) {
        for path in files_of(source, &package.dir) {
            let known = files.get(&source.join(&path));
            let (text, lines) = match known {
                Some(known) => (known.text.clone(), known.lines.clone()),
                None => match tree::read(source, &path) {
                    Ok(text) => {
                        let lines = (1..=text.matches('\n').count() + 1).collect();
                        (text, lines)
                    }
                    Err(_) => continue,
                },
            };
            if text.contains(HTML) {
                all.push(File {
                    path,
                    text,
                    lines,
                    count: 0,
                    refused: Vec::new(),
                });
            }
        }
    }
    // With a macro of its own by the name, what the project's paths lead to is not known.
    let ours = format!("macro_rules! {HTML}");
    let named = if all.iter().any(|file| word_in(&file.text, &ours)) {
        Rc::default()
    } else {
        own.clone()
    };
    for file in &mut all {
        file.expand(&named);
    }
    // The macro is no name of the package, so no `use` can bring it in.
    let whole = all.iter().all(|file| file.refused.is_empty());
    let item = all.iter().any(|file| has_item(&file.path, &file.text));
    for mut file in all {
        let mut changed = file.count > 0;
        if whole || file.count > 0 && file.refused.is_empty() {
            let spans = imports_at(&file.text, &|path, name| {
                let macros = name == HTML || name.starts_with("html as ");
                let of = |path: &String| path == CRATE;
                let ours = path.first().is_some_and(|root| own.contains(root));
                macros && (path.last().is_some_and(of) || ours && !item)
            });
            changed |= !spans.is_empty() && file.put(&spans);
        }
        let place = source.join(&file.path);
        let new = |old: usize| {
            (file.lines.iter())
                .position(|&line| line >= old)
                .map_or(0, |at| at + 1)
        };
        if changed {
            // Their lines are those of the text before.
            let before = files.get(&place);
            for known in findings.iter_mut() {
                if known.file == file.path && known.line > 0 {
                    let old = before.and_then(|before| before.lines.get(known.line - 1));
                    known.line = new(old.copied().unwrap_or(known.line));
                }
            }
        }
        for (line, why) in &file.refused {
            findings.push(Finding::new(
                Kind::NotConverted,
                &file.path,
                new(*line),
                why.clone(),
            ));
        }
        if changed {
            let (text, lines, html) = (file.text, file.lines, file.count);
            files.insert(place, Arc::new(Expanded { text, lines, html }));
        }
    }
}

/// Whether something in the file but the macro is named `html`.
fn has_item(path: &Path, text: &str) -> bool {
    path.file_stem().is_some_and(|name| name == HTML)
        || path.parent().is_some_and(|dir| dir.ends_with(HTML))
        || ["mod", "fn", "static", "struct", "macro_rules!"]
            .iter()
            .any(|kind| word_in(text, &format!("{kind} {HTML}")))
}

#[cfg(test)]
mod tests {
    use super::{File, HTML};
    use std::collections::BTreeSet;
    use std::path::PathBuf;
    use std::rc::Rc;

    fn file(text: &str) -> File {
        let own: BTreeSet<String> = ["crate", "self", "super"].map(String::from).into();
        let mut file = File {
            path: PathBuf::from("src/lib.rs"),
            text: text.to_string(),
            lines: (1..=text.matches('\n').count() + 1).collect(),
            count: 0,
            refused: Vec::new(),
        };
        file.expand(&Rc::new(own));
        file
    }

    /// What a function with the value `html! { given }` becomes, a line for each statement.
    fn made(given: &str) -> String {
        let file = file(&format!("fn f() -> Markup {{\nhtml! {{ {given} }}\n}}\n"));
        assert!(file.refused.is_empty(), "{given}: {:?}", file.refused);
        let text = (file.text.strip_prefix("fn f() -> Markup {\n"))
            .and_then(|text| text.strip_suffix("\n}\n"));
        text.unwrap().to_string()
    }

    #[track_caller]
    fn same(given: &str, wanted: &str) {
        assert_eq!(made(given), wanted, "{given}");
    }

    #[test]
    fn text_alone_is_one_string() {
        for (given, wanted) in [
            ("", "String::new()"),
            ("p { \"a\" } br;", "\"<p>a</p><br>\".to_string()"),
            (
                "#i.a .b x=\"1\" { \"\\\"<\" }",
                "r#\"<div class=\"a b\" id=\"i\" x=\"1\">&quot;&lt;</div>\"#.to_string()",
            ),
            ("a href=\"#\" { }", "r#\"<a href=\"#\"></a>\"#.to_string()"),
            ("a-b:c d?;", "\"<a-b:c d>\".to_string()"),
            ("(\"<\") (html! { \"b\" })", "\"&lt;b\".to_string()"),
        ] {
            let wanted = wanted.replace("r#\"<a href=\"#\"></a>\"#", "\"<a href=\\\"#\\\"></a>\"");
            same(given, &format!("maud::PreEscaped({wanted})"));
        }
    }

    #[test]
    fn values_and_statements() {
        same(
            "p { \"n\" (n) (a + 1) }",
            "let mut out = String::with_capacity(8);\nout.push_str(\"<p>n\");\n\
             maud::splice(&n).put(&mut out);\nmaud::splice(&(a + 1)).put(&mut out);\n\
             out.push_str(\"</p>\");\nmaud::PreEscaped(out)",
        );
        same(
            "@if a { (b) } @else if let Some(c) = d { } @else { \"e\" }",
            "let mut out = String::with_capacity(1);\nif a {\nmaud::splice(&b).put(&mut out);\n}\
             \u{20}else if let Some(c) = d {\n} else {\nout.push_str(\"e\");\n}\nmaud::PreEscaped(out)",
        );
        same(
            "@match a { Some(b) if b => { @let c = b; (c) }, _ => br; }",
            "let mut out = String::with_capacity(4);\nmatch a {\nSome(b) if b => {\nlet c = b;\n\
             maud::splice(&c).put(&mut out);\n}\n_ => {\nout.push_str(\"<br>\");\n}\n}\n\
             maud::PreEscaped(out)",
        );
        same(
            "br.a[b] c=[d] e[f];",
            "let mut out = String::with_capacity(21);\nout.push_str(\"<br class=\\\"\");\nif b {\n\
             out.push_str(\"a\");\n}\nout.push_str(\"\\\"\");\nif let Some(value) = d {\n\
             out.push_str(\" c=\\\"\");\nmaud::splice(&value).put(&mut out);\nout.push_str(\"\\\"\");\n}\n\
             if f {\nout.push_str(\" e\");\n}\nout.push_str(\">\");\nmaud::PreEscaped(out)"
                .replace("\"<br class=\\\"\"", "r#\"<br class=\"\"#")
                .replace("\" c=\\\"\"", "r#\" c=\"\"#")
                .replace("push_str(\"\\\"\")", "push_str(r#\"\"\"#)")
                .as_str(),
        );
    }

    #[test]
    fn the_string_has_a_name_of_its_own() {
        assert!(made("(out)").contains("let mut buffer ="));
        assert!(made("(format!(\"{out} {buffer}\"))").contains("let mut markup ="));
        assert!(made("(out) (buffer) (markup)").contains("let mut out_2 ="));
    }

    #[test]
    fn a_let_ends_with_its_block_and_not_with_its_element() {
        let text = made("{ @let a = 1; (a) } p { @let a = 2; } (a)");
        let wanted = "{\nlet a = 1;\nmaud::splice(&a).put(&mut out);\n}\nout.push_str(\"<p>\");\n\
                      let a = 2;\nout.push_str(\"</p>\");\nmaud::splice(&a)";
        assert!(text.contains(wanted), "{text}");
    }

    #[test]
    fn comments_stay_and_lines_are_known() {
        let file = file(
            "fn f() -> Markup {\n    html! {\n        // one\n        p { \"a\" } /* two */\n        \
             b {\n            (x)\n        }\n    }\n}\n",
        );
        let at = file
            .text
            .lines()
            .position(|line| line.contains("splice(&x)"));
        assert_eq!(file.lines[at.unwrap()], 6);
        assert!(file
            .text
            .contains("// one\n/* two */\nout.push_str(\"<p>a</p><b>\");"));
    }

    #[test]
    fn a_call_stands_where_an_expression_can() {
        for (given, wanted) in [
            ("let a = html! { (b) };", "let a = {\nlet mut out"),
            ("let a = html! { (b) }.into_string();", "\nout\n};"),
            (
                "let a = html! { (b) }.0.len();",
                "\nmaud::PreEscaped(out)\n}).0.len();",
            ),
            ("html! { (b) }.0.len();", "({\nlet mut out"),
            ("json!({ \"a\": html! { (b) } });", "\"a\": ({\nlet mut out"),
            ("vec![html! { (b) }];", "vec![{\nlet mut out"),
            ("vec![maud::html!((b))];", "vec![{\nlet mut out"),
            (
                "html! { (c(html! { (b) })) }",
                "maud::splice(&c({\nlet mut out",
            ),
        ] {
            let file = file(&format!("fn f() {{\n{given}\n}}\n"));
            assert!(file.text.contains(wanted), "{}", file.text);
            assert!(!file.text.contains("html!"), "{}", file.text);
        }
    }

    #[test]
    fn what_the_macro_refuses_stays() {
        for given in [
            "p { 5 }",
            "if a { }",
            "p",
            "br /",
            "p title=@let a = 1; { }",
            "p title=true { }",
            "#a #b { }",
            "(a b)",
            "p title={ b { } } { }",
            "@else { }",
        ] {
            let text = format!("fn f() {{ {HTML}! {{ {given} }} }}\n");
            let file = file(&text);
            assert_eq!(file.text, text);
            assert_eq!(file.refused.len(), 1, "{given}");
        }
    }

    #[test]
    fn only_the_crates_macro_is_written_out() {
        for (head, own) in [
            ("use maud::html;", true),
            ("use maud::*;", true),
            ("use crate::prelude::{html, x};", true),
            ("use yew::html;", false),
            ("macro_rules! html { () => {} }", false),
        ] {
            let file = file(&format!("{head}\nfn f() {{ html! {{ (a) }} }}\n"));
            assert_eq!(file.count, usize::from(own), "{head}");
        }
        let file = file("use maud::html as h;\nfn f() { h! { (a) } }\nfn g() { a::html! { } }\n");
        assert_eq!(file.count, 1);
    }

    #[test]
    fn imports_that_lead_nowhere_end() {
        file("use a::b as a;\nuse a::html;\nuse c::*;\nfn f() { html! { p; } }\n");
    }

    #[test]
    fn a_macro_of_the_project_stays() {
        let maud = "mod a { use maud::html; fn f() { html! { p; } } }\n";
        let own = "mod b { macro_rules! html { () => {} } fn f() { html!(1) } }";
        assert_eq!(file(&format!("{maud}{own}\n")).count, 1);
    }
}
