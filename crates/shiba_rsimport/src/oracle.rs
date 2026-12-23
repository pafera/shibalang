//! The same text read by `syn` and by shiba's parser: do both see the same
//! statements (docs/design/importer.md §5.4)? And formatting, which must not change them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc;
use std::time::Duration;

use proc_macro2::TokenTree;
use quote::ToTokens;
use serde_json::Value;
use shiba_ast::visit::Visitor;
use shiba_diag::{ErrorSink, Severity};
use shiba_span::SourceMap;
use syn::visit::{self, Visit};

use crate::rules::range;

/// A text as shiba's parser sees it.
pub struct Parsed {
    pub file: shiba_ast::File,
    pub sources: SourceMap,
    /// Where each error is, and whether it is only about `async`.
    errors: Vec<(usize, bool)>,
}

/// How long shiba's parser may take over one file. It loops on some input
/// (a closure parameter `|&mut S { .. }|` over several lines).
const LIMIT: Duration = Duration::from_secs(10);

/// `parse`, or `None` when it does not end. Its thread cannot be stopped, so
/// the caller must not parse again after a `None`.
pub fn parse_within_limit(text: &str) -> Option<Parsed> {
    let (send, receive) = mpsc::channel();
    let text = text.to_string();
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            // Nobody listens once the limit has passed.
            let _ = send.send(parse(&text));
        })
        .ok()?;
    receive.recv_timeout(LIMIT).ok()
}

/// As `shibac` gives its own compiler thread.
const STACK: usize = 256 << 20;

pub fn parse(text: &str) -> Parsed {
    let mut sources = SourceMap::new();
    let id = sources.add_file("import.shiba", text.to_string());
    let mut sink = ErrorSink::new();
    let tokens = shiba_lexer::tokenize(id, text, &mut sink);
    let file = shiba_parser::parse_file(id, text, &tokens, &mut sink);
    let errors = sink
        .take()
        .iter()
        .filter(|diag| diag.severity == Severity::Error)
        .map(|diag| {
            let at = diag.spans.first().map_or(0, |span| span.0.lo as usize);
            (at, diag.code == shiba_diag::codes::E0755)
        })
        .collect();
    Parsed {
        file,
        sources,
        errors,
    }
}

/// What a comparison found.
#[derive(Debug, Default, Clone)]
pub struct Verdict {
    pub compared: usize,
    pub skipped: usize,
    /// The functions read differently.
    pub differ: Vec<String>,
}

/// Compare the statements of every function both parsers read.
pub fn compare(rust: &syn::File, shiba: &Parsed) -> Verdict {
    let mut functions = Functions::default();
    functions.visit_file(rust);
    let mut blocks = Blocks::default();
    blocks.walk_file(&shiba.file);
    let mut verdict = Verdict::default();
    for function in functions.found {
        let whole = function.start..=function.end;
        // After an error the parser may pass over whole items.
        let unread = |(open, starts): (&usize, &Vec<Vec<usize>>)| {
            !starts.is_empty() && !blocks.0.contains_key(open)
        };
        let failed = |within: &std::ops::RangeInclusive<usize>| {
            shiba
                .errors
                .iter()
                .any(|(at, asynchronous)| !asynchronous && within.contains(at))
        };
        if failed(&whole) || (failed(&(0..=usize::MAX)) && function.blocks.iter().any(unread)) {
            verdict.skipped += 1;
            continue;
        }
        verdict.compared += 1;
        let same = function.blocks.iter().all(|(open, rust)| {
            let Some(shiba) = blocks.0.get(open) else {
                return rust.is_empty();
            };
            // A closure's pattern parameters become a `let` before its body, and
            // a last `Ok(())` in `fmt` is dropped.
            let extra = shiba
                .iter()
                .any(|at| at > open && !rust.iter().flatten().any(|start| start == at));
            let missing = rust.iter().any(|starts| {
                !starts
                    .iter()
                    .any(|at| shiba.contains(at) || function.ends_ok.contains(at))
            });
            !extra && !missing
        });
        if !same {
            verdict.differ.push(function.name);
        }
    }
    verdict
}

/// Statement starts, tail included, by the offset of the block's `{`.
#[derive(Default)]
struct Blocks(BTreeMap<usize, BTreeSet<usize>>);

impl<'ast> Visitor<'ast> for Blocks {
    fn walk_block(&mut self, block: &'ast shiba_ast::Block) {
        let starts = self.0.entry(block.span.lo as usize).or_default();
        // `if let` and `while let` build more blocks at the same offset.
        starts.extend(block.stmts.iter().map(|stmt| stmt.span.lo as usize));
        starts.extend(block.tail.iter().map(|tail| tail.span.lo as usize));
        for stmt in &block.stmts {
            self.walk_stmt(stmt);
        }
        if let Some(tail) = &block.tail {
            self.walk_expr(tail);
        }
    }
}

struct Function {
    name: String,
    start: usize,
    end: usize,
    /// By the offset of its `{`, each block's statements: the places one may
    /// be said to start, since shiba leaves out doc comments and attributes.
    blocks: BTreeMap<usize, Vec<Vec<usize>>>,
    /// Tails written `Ok(())`.
    ends_ok: BTreeSet<usize>,
}

#[derive(Default)]
struct Functions {
    found: Vec<Function>,
    open: Vec<Function>,
}

impl Functions {
    fn function(&mut self, name: &syn::Ident, block: &syn::Block, visit: impl FnOnce(&mut Self)) {
        let whole = range(block);
        self.open.push(Function {
            name: name.to_string(),
            start: range(name).start,
            end: whole.end,
            blocks: BTreeMap::new(),
            ends_ok: BTreeSet::new(),
        });
        visit(self);
        self.found.extend(self.open.pop());
    }
}

impl<'ast> Visit<'ast> for Functions {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.function(&item.sig.ident, &item.block, |to| {
            visit::visit_item_fn(to, item);
        });
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.function(&item.sig.ident, &item.block, |to| {
            visit::visit_impl_item_fn(to, item);
        });
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        match &item.default {
            Some(block) => self.function(&item.sig.ident, block, |to| {
                visit::visit_trait_item_fn(to, item);
            }),
            None => visit::visit_trait_item_fn(self, item),
        }
    }

    /// shiba keeps no block for a const argument.
    fn visit_generic_argument(&mut self, _: &'ast syn::GenericArgument) {}

    fn visit_block(&mut self, block: &'ast syn::Block) {
        if let Some(function) = self.open.last_mut() {
            let starts = block
                .stmts
                .iter()
                .filter(|stmt| !matches!(stmt, syn::Stmt::Expr(syn::Expr::Verbatim(_), _)))
                .map(starts)
                .collect();
            function.blocks.insert(range(block).start, starts);
            if let Some(syn::Stmt::Expr(syn::Expr::Call(call), None)) = block.stmts.last() {
                if range(call).len() == "Ok(())".len() {
                    function.ends_ok.insert(range(call).start);
                }
            }
        }
        visit::visit_block(self, block);
    }
}

/// Where a statement starts, from its first attribute to its first token after.
fn starts(stmt: &syn::Stmt) -> Vec<usize> {
    let mut found = Vec::new();
    let mut tokens = stmt.to_token_stream().into_iter();
    while let Some(token) = tokens.next() {
        let start = token.span().byte_range().start;
        found.push(start);
        // shiba's `r#name` starts at `name`.
        if matches!(&token, TokenTree::Ident(word) if word.to_string().starts_with("r#")) {
            found.push(start + 2);
        }
        match token {
            TokenTree::Punct(mark) if mark.as_char() == '#' => tokens.next(),
            _ => break,
        };
    }
    found
}

/// Why a file was left unformatted.
pub enum Unformatted {
    /// It has errors to fix first.
    Errors,
    /// Formatting would change what it says.
    Changed,
    /// The parser did not end on the formatted text.
    Endless,
}

/// `shibac fmt`'s output for `parsed`, if it means the same.
pub fn format(parsed: &Parsed) -> Result<String, Unformatted> {
    if !parsed.errors.is_empty() {
        return Err(Unformatted::Errors);
    }
    let text = shiba_fmt::format_file(&parsed.file, &parsed.sources);
    let again = parse_within_limit(&text).ok_or(Unformatted::Endless)?;
    if again.errors.is_empty() && shape(&parsed.file) == shape(&again.file) {
        Ok(text)
    } else {
        Err(Unformatted::Changed)
    }
}

/// The tree without what formatting may change: places and the order of `use`.
fn shape(file: &shiba_ast::File) -> Value {
    let mut value = serde_json::to_value(&file.items).unwrap_or_default();
    let mut returns = Returns(BTreeSet::new());
    returns.walk_file(file);
    strip(&mut value, &returns.0);
    value
}

/// The `return e` that end a body, which formatting writes as `e`.
struct Returns(BTreeSet<String>);

impl Returns {
    fn body(&mut self, body: &shiba_ast::Block) {
        let found = shiba_ast::trailing_returns(body).into_iter();
        self.0.extend(found.map(|value| value.id.0.to_string()));
    }
}

impl<'ast> Visitor<'ast> for Returns {
    fn walk_fn(&mut self, decl: &'ast shiba_ast::FnDecl) {
        if let Some(body) = &decl.body {
            self.body(body);
            self.walk_block(body);
        }
    }

    fn walk_expr(&mut self, expr: &'ast shiba_ast::Expr) {
        if let shiba_ast::ExprKind::Closure(_, _, _, body) = &expr.kind {
            self.body(body);
        }
        shiba_ast::visit::walk::expr(self, expr);
    }
}

fn strip(value: &mut Value, returns: &BTreeSet<String>) {
    if value
        .get("id")
        .is_some_and(|id| returns.contains(&id.to_string()))
    {
        if let Some(inner) = value.pointer_mut("/kind/Return") {
            *value = inner.take();
        }
    }
    match value {
        Value::Object(map) => {
            for key in ["id", "span", "sugar", "docs", "doc"] {
                map.remove(key);
            }
            for value in map.values_mut() {
                strip(value, returns);
            }
        }
        Value::Array(items) => {
            items.retain(|item| {
                item.get("kind")
                    .is_none_or(|kind| kind.get("Use").is_none())
            });
            for item in items {
                strip(item, returns);
            }
        }
        // A span outside a `span` field: `0:12..14`.
        Value::String(text) => {
            // The message `assert` is given: its condition as written.
            if text.starts_with("assertion failed: ") {
                text.clear();
            }
            let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            let is_span = text.split_once(':').is_some_and(|(file, places)| {
                digits(file)
                    && places
                        .split_once("..")
                        .is_some_and(|(lo, hi)| digits(lo) && digits(hi))
            });
            if is_span {
                text.clear();
            }
        }
        _ => {}
    }
}
