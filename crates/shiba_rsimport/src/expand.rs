//! R32: a `macro_rules!` of the project is expanded where it is called, since
//! shiba has no macros. This runs before every other rule, on the Rust text.
//!
//! A call that cannot be expanded faithfully stays, with a finding.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::parse::{ParseStream, Parser};
use syn::visit::{self, Visit};

use crate::cargo::CargoPackage;
use crate::edits::Edits;
use crate::{tree, Finding, Kind};

/// Passes over one file; a macro that calls itself without end stops here.
const PASSES: usize = 64;
/// The longest text a file may grow to.
const LONGEST: usize = if cfg!(test) { 1 << 14 } else { 16 << 20 };
const TOO_LONG: &str = "the file would be longer than 16 MiB";
/// Ends an identifier a macro's body wrote, until it is known to be a local.
const MARK: &str = "__shiba_mark";

/// A changed file: its text, and the old line of each new one.
pub struct Expanded {
    pub text: String,
    pub lines: Vec<usize>,
}

thread_local! {
    static OVERLAY: RefCell<HashMap<PathBuf, Rc<Expanded>>> = RefCell::default();
}

/// While this lives, `tree::read` gives the expanded text of the files.
pub struct Overlay(());

impl Overlay {
    pub fn new(files: HashMap<PathBuf, Rc<Expanded>>) -> Overlay {
        OVERLAY.with(|overlay| *overlay.borrow_mut() = files);
        Overlay(())
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        OVERLAY.with(|overlay| overlay.borrow_mut().clear());
    }
}

/// `file` as it was expanded, by its whole path.
pub fn overlaid(file: &Path) -> Option<Rc<Expanded>> {
    OVERLAY.with(|overlay| overlay.borrow().get(file).cloned())
}

/// Every file of `packages` that a macro changes.
pub fn expand(
    source: &Path,
    packages: &[CargoPackage],
    findings: &mut Vec<Finding>,
) -> HashMap<PathBuf, Rc<Expanded>> {
    let mut crates = Vec::new();
    for package in packages {
        let texts: Vec<(PathBuf, String)> = files_of(source, &package.dir)
            .into_iter()
            .filter_map(|file| tree::read(source, &file).ok().map(|text| (file, text)))
            .collect();
        crates.push((package, texts));
    }
    let mut macros = Macros::default();
    for (at, (package, texts)) in crates.iter().enumerate() {
        let name = package.name.replace('-', "_");
        for (file, text) in texts {
            macros.collect(at, &name, file, text);
        }
    }
    let mut changed = HashMap::new();
    if macros.all.is_empty() {
        return changed;
    }
    for (at, (_, texts)) in crates.iter().enumerate() {
        for (file, text) in texts {
            if let Some(expanded) = macros.file(at, file, text, findings) {
                changed.insert(source.join(file), Rc::new(expanded));
            }
        }
    }
    changed
}

/// The last part of the path of the module in `file`.
fn module(file: &Path) -> Option<&str> {
    let own = file.file_stem()?.to_str()?;
    match own {
        "mod" | "lib" | "main" => file.parent()?.file_name()?.to_str(),
        _ => Some(own),
    }
}

/// The Rust files of the package in `dir`, sorted.
pub fn files_of(source: &Path, dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    files_in(source, dir, true, &mut files);
    files.sort();
    files
}

/// The Rust files under `dir`, not those of a package inside it.
fn files_in(source: &Path, dir: &Path, top: bool, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(source.join(dir)) else {
        return;
    };
    let entries: Vec<_> = entries.flatten().collect();
    if !top
        && entries
            .iter()
            .any(|entry| entry.file_name() == "Cargo.toml")
    {
        return;
    }
    for entry in entries {
        let name = entry.file_name();
        let path = dir.join(&name);
        let hidden = name.to_string_lossy().starts_with('.');
        match entry.file_type() {
            Ok(kind) if kind.is_dir() && !hidden && name != "target" && name != "node_modules" => {
                files_in(source, &path, false, files);
            }
            Ok(kind) if kind.is_file() && path.extension().is_some_and(|end| end == "rs") => {
                files.push(path);
            }
            _ => {}
        }
    }
}

/// A token tree of some text.
#[derive(Debug, Clone)]
struct Tree {
    /// Where it is in that text.
    at: Range<usize>,
    kind: TreeKind,
}

#[derive(Debug, Clone)]
enum TreeKind {
    Ident(String),
    Punct(char),
    Literal(String),
    /// Its delimiters, and what they hold. `None` has no text of its own.
    Group(Delimiter, Vec<Tree>),
}

impl Tree {
    fn is(&self, punct: char) -> bool {
        matches!(self.kind, TreeKind::Punct(found) if found == punct)
    }

    fn word(&self) -> Option<&str> {
        match &self.kind {
            TreeKind::Ident(word) => Some(word),
            _ => None,
        }
    }

    /// Made of a doc comment, so its text is not where it says.
    fn is_doc(&self, text: &str) -> bool {
        matches!(&self.kind, TreeKind::Group(..)) && text[self.at.clone()].starts_with('/')
    }
}

fn trees(stream: TokenStream) -> Vec<Tree> {
    let tree = |token: TokenTree| {
        let at = token.span().byte_range();
        let kind = match token {
            TokenTree::Ident(word) => TreeKind::Ident(word.to_string()),
            TokenTree::Punct(punct) => TreeKind::Punct(punct.as_char()),
            TokenTree::Literal(literal) => TreeKind::Literal(literal.to_string()),
            TokenTree::Group(group) => TreeKind::Group(group.delimiter(), trees(group.stream())),
        };
        Tree { at, kind }
    };
    stream.into_iter().map(tree).collect()
}

fn delimiters(of: Delimiter) -> (&'static str, &'static str) {
    match of {
        Delimiter::Parenthesis => ("(", ")"),
        Delimiter::Brace => ("{", "}"),
        Delimiter::Bracket => ("[", "]"),
        Delimiter::None => ("", ""),
    }
}

/// `trees` as text: as written, unless a doc comment is among them.
fn written(text: &str, trees: &[Tree]) -> String {
    fn docs(text: &str, trees: &[Tree]) -> bool {
        trees.iter().any(|tree| {
            text[tree.at.clone()].starts_with("//")
                || text[tree.at.clone()].starts_with("/*")
                || matches!(&tree.kind, TreeKind::Group(_, inner) if docs(text, inner))
        })
    }
    fn joined(trees: &[Tree], out: &mut String) {
        for tree in trees {
            match &tree.kind {
                TreeKind::Ident(word) => out.push_str(word),
                TreeKind::Literal(word) => out.push_str(word),
                TreeKind::Punct(punct) => {
                    out.push(*punct);
                    // `::`, `->` and a lifetime stay one token.
                    continue;
                }
                TreeKind::Group(delimiter, inner) => {
                    let (open, close) = delimiters(*delimiter);
                    out.push_str(open);
                    joined(inner, out);
                    out.push_str(close);
                }
            }
            out.push(' ');
        }
    }
    let (Some(first), Some(last)) = (trees.first(), trees.last()) else {
        return String::new();
    };
    if docs(text, trees) {
        let mut out = String::new();
        joined(trees, &mut out);
        return out;
    }
    text[first.at.start..last.at.end].to_string()
}

/// One piece of a macro's pattern.
#[derive(Debug)]
enum Pattern {
    /// `$name:fragment`
    Fragment(String, String),
    /// `$( .. ) separator operator`
    Repeat(Vec<Pattern>, Vec<Tree>, char),
    Group(Delimiter, Vec<Pattern>),
    Token(Tree),
}

/// One piece of what a macro writes.
#[derive(Debug)]
enum Body {
    Name(String),
    Crate,
    Repeat(Vec<Part>, String),
    Group(Delimiter, Vec<Part>),
    Word(String),
    Other(String),
}

/// A piece, and whether white space is before it.
#[derive(Debug)]
struct Part {
    spaced: bool,
    body: Body,
}

#[derive(Debug)]
struct Rule {
    pattern: Vec<Pattern>,
    body: Vec<Part>,
}

#[derive(Debug)]
struct Macro {
    name: String,
    /// Its package, by its place, and that package's name in code.
    package: usize,
    krate: String,
    file: PathBuf,
    /// Where it is defined in the file as it was read.
    at: Range<usize>,
    /// Where it can be called, when it is inside a function.
    scope: Option<Range<usize>>,
    exported: bool,
    rules: Result<Vec<Rule>, String>,
}

#[derive(Default)]
struct Macros {
    all: Vec<Macro>,
}

impl Macros {
    fn collect(&mut self, package: usize, krate: &str, file: &Path, text: &str) {
        if !text.contains("macro_rules!") {
            return;
        }
        let Ok(parsed) = tree::parse(text, syn::parse_file) else {
            return;
        };
        let mut found = Definitions {
            blocks: Vec::new(),
            found: Vec::new(),
        };
        found.visit_file(&parsed);
        for (item, scope) in found.found {
            let Some(name) = &item.ident else { continue };
            self.all.push(Macro {
                name: name.to_string(),
                package,
                krate: krate.to_string(),
                file: file.to_path_buf(),
                at: whole(item),
                scope,
                exported: item
                    .attrs
                    .iter()
                    .any(|attribute| attribute.path().is_ident("macro_export")),
                rules: rules(text, trees(item.mac.tokens.clone())),
            });
        }
    }

    /// What `path::name!` at `offset` of `file` calls. The offset is of the
    /// text as it was read.
    fn find(
        &self,
        package: usize,
        file: &Path,
        path: &[String],
        name: &str,
        offset: usize,
    ) -> Option<Result<&Macro, String>> {
        let named: Vec<&Macro> = self.all.iter().filter(|m| m.name == name).collect();
        // The path was read backwards. Another crate's macro is not one of ours.
        if let Some(root) = path.last() {
            if !matches!(root.as_str(), "crate" | "self" | "super") {
                if let Some(found) = named.iter().find(|m| m.exported && m.krate == *root) {
                    return Some(Ok(found));
                }
                // One that is re-exported from the module it is written in.
                let mut there = named.iter().filter(|m| {
                    m.package == package
                        && m.scope.is_none()
                        && module(&m.file) == path.first().map(String::as_str)
                });
                return match (there.next(), there.next()) {
                    (Some(found), None) => Some(Ok(found)),
                    _ => None,
                };
            }
        }
        // The nearest one above it in the file, then the crate's only one.
        let own = (named.iter())
            .filter(|m| {
                m.file == file
                    && m.at.end <= offset
                    && m.scope.as_ref().is_none_or(|scope| scope.contains(&offset))
            })
            .max_by_key(|m| (m.scope.is_some(), m.at.start));
        if let Some(own) = own {
            return Some(Ok(own));
        }
        let crates: Vec<_> = (named.iter())
            .filter(|m| m.package == package && m.scope.is_none())
            .collect();
        match crates.as_slice() {
            [] => {}
            [only] => return Some(Ok(only)),
            _ => {
                return Some(Err(
                    "the crate has more than one macro of this name".to_string()
                ));
            }
        }
        let exported: Vec<_> = named.iter().filter(|m| m.exported).collect();
        match exported.as_slice() {
            [only] => Some(Ok(only)),
            _ => None,
        }
    }

    /// `text` with every call expanded and the definitions left out, when
    /// that changes it.
    fn file(
        &self,
        package: usize,
        file: &Path,
        read: &str,
        findings: &mut Vec<Finding>,
    ) -> Option<Expanded> {
        let mentions = self.all.iter().any(|m| read.contains(m.name.as_str()));
        if !mentions || tree::parse(read, syn::parse_file).is_err() {
            return None;
        }
        let mut text = read.to_string();
        // The offset in `read` of what is at each start of a kept stretch.
        let mut lines: Vec<usize> = (1..=read.matches('\n').count() + 1).collect();
        let mut origins = Origins(vec![(0..read.len(), 0)]);
        let mut refused: BTreeSet<(usize, String)> = BTreeSet::new();
        let mut grown = false;
        for _ in 0..PASSES {
            let calls = self.calls(&text, package, file, &origins);
            let mut edits = Edits::default();
            let mut spans: Spans = Vec::new();
            let mut room = LONGEST.saturating_sub(text.len());
            let mut full = false;
            for call in calls {
                let line = lines[text[..call.at.start].matches('\n').count()];
                let result = match call.found {
                    Ok(found) => expansion(found, package, &text, &call, room),
                    Err(why) => Err(why),
                };
                match result {
                    Ok(new) => {
                        room = room.saturating_sub(new.len());
                        // Items want no semicolon, and one is enough.
                        let own = new.is_empty()
                            || matches!(call.place, Place::Item | Place::ImplItem)
                            || new.ends_with(';');
                        let end = call.semi.filter(|_| own).unwrap_or(call.at.end);
                        spans.push((call.at.start..end, new));
                    }
                    Err(why) => {
                        full = why == TOO_LONG;
                        refused.insert((line, format!("`{}!` was not expanded: {why}", call.name)));
                        if full {
                            break;
                        }
                    }
                }
            }
            if full || spans.is_empty() {
                break;
            }
            grown = true;
            for (at, new) in &spans {
                edits.replace(at.clone(), new.clone());
            }
            let Some(new) = edits.apply(&text) else { break };
            if tree::parse(&new, syn::parse_file).is_err() {
                let (at, _) = &spans[0];
                let line = lines[text[..at.start].matches('\n').count()];
                refused.insert((
                    line,
                    "what the macros here write does not parse".to_string(),
                ));
                break;
            }
            lines = moved(&text, &lines, &spans);
            origins = origins.moved(&spans);
            text = new;
        }
        // Definitions go last: their offsets are of the text as it was read.
        let mut edits = Edits::default();
        let mut spans = Vec::new();
        for found in self.definitions(&text) {
            let used = refused
                .iter()
                .any(|(_, why)| why.contains(&format!("`{}!`", found.0)));
            if !used {
                spans.push((found.1, String::new()));
            }
        }
        let names = self.names();
        spans.extend(imports(&text, &|_, name| names.contains(name)));
        for (at, new) in &spans {
            edits.replace(at.clone(), new.clone());
        }
        if !spans.is_empty() {
            if let Some(new) = edits.apply(&text) {
                lines = moved(&text, &lines, &spans);
                text = new;
                grown = true;
            }
        }
        if !grown {
            for (line, why) in refused {
                findings.push(Finding::new(Kind::NotConverted, file, line, why));
            }
            return None;
        }
        // `concat!` and what else only a macro needs.
        for _ in 0..PASSES {
            let spans = folded(&text);
            if spans.is_empty() {
                break;
            }
            let mut edits = Edits::default();
            for (at, new) in &spans {
                edits.replace(at.clone(), new.clone());
            }
            let Some(new) = edits.apply(&text) else { break };
            lines = moved(&text, &lines, &spans);
            text = new;
        }
        // A finding's line is of the new text until the import ends.
        for (line, why) in refused {
            let line = lines
                .iter()
                .position(|&old| old >= line)
                .map_or(0, |at| at + 1);
            findings.push(Finding::new(Kind::NotConverted, file, line, why));
        }
        Some(Expanded { text, lines })
    }

    fn names(&self) -> HashSet<&str> {
        self.all.iter().map(|m| m.name.as_str()).collect()
    }

    fn definitions(&self, text: &str) -> Vec<(String, Range<usize>)> {
        let Ok(file) = tree::parse(text, syn::parse_file) else {
            return Vec::new();
        };
        let mut found = Definitions {
            blocks: Vec::new(),
            found: Vec::new(),
        };
        found.visit_file(&file);
        (found.found.into_iter())
            .filter_map(|(item, _)| Some((item.ident.as_ref()?.to_string(), whole(item))))
            .collect()
    }

    /// The calls in `text` of the project's macros, outermost first, none
    /// inside another.
    fn calls(&self, text: &str, package: usize, file: &Path, origins: &Origins) -> Vec<Call<'_>> {
        let Ok(parsed) = tree::parse(text, syn::parse_file) else {
            return Vec::new();
        };
        let mut places = Places::default();
        places.visit_file(&parsed);
        let mut calls = Vec::new();
        let Ok(stream) = text.parse::<TokenStream>() else {
            return calls;
        };
        self.scan(&trees(stream), package, file, origins, &places, &mut calls);
        calls
    }

    #[allow(clippy::too_many_arguments)]
    fn scan<'m>(
        &'m self,
        all: &[Tree],
        package: usize,
        file: &Path,
        origins: &Origins,
        places: &Places,
        calls: &mut Vec<Call<'m>>,
    ) {
        let mut at = 0;
        while at < all.len() {
            let named = all[at].word().filter(|_| {
                all.get(at + 1).is_some_and(|next| next.is('!'))
                    && matches!(
                        all.get(at + 2).map(|tree| &tree.kind),
                        Some(TreeKind::Group(..))
                    )
            });
            if all[at].word() == Some("macro_rules") && all.get(at + 1).is_some_and(|t| t.is('!')) {
                at += 4;
                continue;
            }
            let Some(name) = named else {
                if let TreeKind::Group(_, inner) = &all[at].kind {
                    self.scan(inner, package, file, origins, places, calls);
                }
                at += 1;
                continue;
            };
            // `crate::name!`, back to the start of the path.
            let mut first = at;
            let mut path = Vec::new();
            while first >= 2 && all[first - 1].is(':') && all[first - 2].is(':') {
                first -= 2;
                match first.checked_sub(1).and_then(|before| all[before].word()) {
                    Some(word) => {
                        path.push(word.to_string());
                        first -= 1;
                    }
                    None => break,
                }
            }
            let TreeKind::Group(_, args) = &all[at + 2].kind else {
                unreachable!("checked above");
            };
            let start = all[first].at.start;
            let origin = origins.of(start);
            match self.find(package, file, &path, name, origin) {
                Some(found) => {
                    let (place, semi) =
                        (places.0.get(&start).copied()).unwrap_or((Place::Expr, None));
                    calls.push(Call {
                        found,
                        name: name.to_string(),
                        at: start..all[at + 2].at.end,
                        semi,
                        args: args.clone(),
                        place,
                    });
                }
                None => self.scan(args, package, file, origins, places, calls),
            }
            at += 3;
        }
    }
}

struct Call<'m> {
    found: Result<&'m Macro, String>,
    name: String,
    at: Range<usize>,
    /// The end of the semicolon after it.
    semi: Option<usize>,
    args: Vec<Tree>,
    place: Place,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Item,
    ImplItem,
    Statement,
    Pattern,
    Type,
    Expr,
}

/// Where each macro call that is not an expression starts, and the end of the
/// semicolon after it.
#[derive(Default)]
struct Places(HashMap<usize, (Place, Option<usize>)>);

impl Places {
    fn put(&mut self, call: &syn::Macro, place: Place, semi: Option<&syn::Token![;]>) {
        let start = syn::spanned::Spanned::span(&call.path).byte_range().start;
        let end = semi.map(|semi| semi.span.byte_range().end);
        self.0.insert(start, (place, end));
    }
}

impl<'ast> Visit<'ast> for Places {
    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        self.put(&item.mac, Place::Item, item.semi_token.as_ref());
    }

    fn visit_impl_item_macro(&mut self, item: &'ast syn::ImplItemMacro) {
        self.put(&item.mac, Place::ImplItem, item.semi_token.as_ref());
    }

    fn visit_trait_item_macro(&mut self, item: &'ast syn::TraitItemMacro) {
        self.put(&item.mac, Place::ImplItem, item.semi_token.as_ref());
    }

    fn visit_stmt_macro(&mut self, item: &'ast syn::StmtMacro) {
        self.put(&item.mac, Place::Statement, item.semi_token.as_ref());
    }

    fn visit_pat(&mut self, pat: &'ast syn::Pat) {
        if let syn::Pat::Macro(call) = pat {
            self.put(&call.mac, Place::Pattern, None);
        }
        visit::visit_pat(self, pat);
    }

    fn visit_type_macro(&mut self, item: &'ast syn::TypeMacro) {
        self.put(&item.mac, Place::Type, None);
    }
}

/// Every `macro_rules!`, and the block it is in.
struct Definitions<'ast> {
    blocks: Vec<Range<usize>>,
    found: Vec<(&'ast syn::ItemMacro, Option<Range<usize>>)>,
}

impl<'ast> Visit<'ast> for Definitions<'ast> {
    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.blocks.push(block.brace_token.span.join().byte_range());
        visit::visit_block(self, block);
        self.blocks.pop();
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if item.mac.path.is_ident("macro_rules") {
            self.found.push((item, self.blocks.last().cloned()));
        }
    }
}

/// `item` with its attributes and semicolon.
fn whole(item: &syn::ItemMacro) -> Range<usize> {
    let start = (item.attrs.first())
        .map_or_else(
            || syn::spanned::Spanned::span(&item.mac.path),
            |first| first.pound_token.span,
        )
        .byte_range()
        .start;
    let end = match &item.mac.delimiter {
        syn::MacroDelimiter::Paren(d) => d.span.close(),
        syn::MacroDelimiter::Brace(d) => d.span.close(),
        syn::MacroDelimiter::Bracket(d) => d.span.close(),
    };
    let end = item.semi_token.map_or(end, |semi| semi.span);
    start..end.byte_range().end
}

/// Stretches of the text that came from the file as it was read, and where
/// from. What a macro wrote is where its call was.
struct Origins(Vec<(Range<usize>, usize)>);

impl Origins {
    fn of(&self, at: usize) -> usize {
        let mut last = 0;
        for (range, origin) in &self.0 {
            if range.contains(&at) {
                return origin + (at - range.start);
            }
            if range.start > at {
                break;
            }
            last = origin + range.len();
        }
        last
    }

    fn moved(&self, spans: &[(Range<usize>, String)]) -> Origins {
        let mut kept = Vec::new();
        for (range, origin) in &self.0 {
            let mut start = range.start;
            for (at, _) in spans {
                if at.start >= range.end || at.end <= start {
                    continue;
                }
                if at.start > start {
                    kept.push((start..at.start, origin + (start - range.start)));
                }
                start = at.end;
            }
            if start < range.end {
                kept.push((start..range.end, origin + (start - range.start)));
            }
        }
        let shift = |at: usize| {
            let mut to = at;
            for (span, new) in spans {
                if span.end <= at {
                    to = to + new.len() - span.len();
                }
            }
            to
        };
        Origins(
            kept.into_iter()
                .map(|(range, origin)| {
                    let start = shift(range.start);
                    (start..start + range.len(), origin)
                })
                .collect(),
        )
    }
}

/// Places in a text and what goes there.
pub type Spans = Vec<(Range<usize>, String)>;

/// The old line of each line, once `spans` are replaced.
pub fn moved(text: &str, lines: &[usize], spans: &[(Range<usize>, String)]) -> Vec<usize> {
    let mut spans: Vec<&(Range<usize>, String)> = spans.iter().collect();
    spans.sort_by_key(|(at, _)| at.start);
    let mut out = vec![lines[0]];
    let (mut at, mut line) = (0, 0);
    let keep = |out: &mut Vec<usize>, part: &str, line: &mut usize| {
        for _ in part.matches('\n') {
            *line += 1;
            out.push(lines[*line]);
        }
    };
    for (span, new) in spans {
        keep(&mut out, &text[at..span.start], &mut line);
        for _ in new.matches('\n') {
            out.push(lines[line]);
        }
        line += text[span.clone()].matches('\n').count();
        at = span.end;
    }
    keep(&mut out, &text[at..], &mut line);
    out
}

// ---- reading a definition --------------------------------------------------

fn rules(text: &str, all: Vec<Tree>) -> Result<Vec<Rule>, String> {
    let mut rules = Vec::new();
    for rule in all.split(|tree| tree.is(';')) {
        let (pattern, body) = match rule {
            [] => continue,
            [pattern, equals, arrow, body] if equals.is('=') && arrow.is('>') => (pattern, body),
            _ => return Err("its definition was not understood".to_string()),
        };
        let (TreeKind::Group(_, pattern), TreeKind::Group(_, inner)) = (&pattern.kind, &body.kind)
        else {
            return Err("its definition was not understood".to_string());
        };
        rules.push(Rule {
            pattern: pattern_of(pattern)?,
            body: body_of(text, inner)?,
        });
    }
    Ok(rules)
}

/// The separator and operator after a `$( .. )`, and how many trees they are.
fn repeat_end(rest: &[Tree]) -> Result<(Vec<Tree>, char, usize), String> {
    let operator = |tree: &Tree| match tree.kind {
        TreeKind::Punct(punct @ ('*' | '+' | '?')) => Some(punct),
        _ => None,
    };
    // A separator is one token: `=>` is two characters.
    for count in 0..=3 {
        if let Some(found) = rest.get(count).and_then(operator) {
            return Ok((rest[..count].to_vec(), found, count + 1));
        }
    }
    Err("a repetition in it was not understood".to_string())
}

fn pattern_of(all: &[Tree]) -> Result<Vec<Pattern>, String> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < all.len() {
        if all[at].is('$') {
            match all.get(at + 1).map(|tree| &tree.kind) {
                Some(TreeKind::Group(Delimiter::Parenthesis, inner)) => {
                    let (separator, operator, used) = repeat_end(&all[at + 2..])?;
                    out.push(Pattern::Repeat(pattern_of(inner)?, separator, operator));
                    at += 2 + used;
                    continue;
                }
                Some(TreeKind::Ident(name)) if all.get(at + 2).is_some_and(|t| t.is(':')) => {
                    let kind = all.get(at + 3).and_then(Tree::word);
                    let kind = kind.ok_or("a fragment in it has no kind")?;
                    out.push(Pattern::Fragment(name.clone(), kind.to_string()));
                    at += 4;
                    continue;
                }
                _ => return Err("its pattern was not understood".to_string()),
            }
        }
        out.push(match &all[at].kind {
            TreeKind::Group(delimiter, inner) => Pattern::Group(*delimiter, pattern_of(inner)?),
            _ => Pattern::Token(all[at].clone()),
        });
        at += 1;
    }
    Ok(out)
}

fn body_of(text: &str, all: &[Tree]) -> Result<Vec<Part>, String> {
    let mut out = Vec::new();
    let mut at = 0;
    let mut end = all.first().map_or(0, |first| first.at.start);
    while at < all.len() {
        let spaced = all[at].at.start > end;
        let mut push = |body| out.push(Part { spaced, body });
        if all[at].is('$') {
            match all.get(at + 1).map(|tree| &tree.kind) {
                Some(TreeKind::Group(Delimiter::Parenthesis, inner)) => {
                    let (separator, _, used) = repeat_end(&all[at + 2..])?;
                    let separator = written(text, &separator);
                    push(Body::Repeat(body_of(text, inner)?, separator));
                    at += 1 + used;
                }
                Some(TreeKind::Ident(name)) if name == "crate" => {
                    push(Body::Crate);
                    at += 1;
                }
                Some(TreeKind::Ident(name)) => {
                    push(Body::Name(name.clone()));
                    at += 1;
                }
                _ => return Err("its body was not understood".to_string()),
            }
        } else {
            push(match &all[at].kind {
                TreeKind::Group(..) if all[at].is_doc(text) => {
                    Body::Other(written(text, std::slice::from_ref(&all[at])))
                }
                TreeKind::Group(delimiter, inner) => Body::Group(*delimiter, body_of(text, inner)?),
                TreeKind::Ident(word) => Body::Word(word.clone()),
                TreeKind::Punct(punct) => Body::Other(punct.to_string()),
                TreeKind::Literal(word) => Body::Other(word.clone()),
            });
        }
        end = all[at].at.end;
        at += 1;
    }
    Ok(out)
}

// ---- matching a call -------------------------------------------------------

#[derive(Debug, Clone)]
enum Bound {
    One(Fragment),
    Many(Vec<Bound>),
}

#[derive(Debug, Clone)]
struct Fragment {
    text: String,
    /// An expression that needs parentheses beside an operator.
    loose: bool,
}

type Bindings = BTreeMap<String, Bound>;

/// Match all of `args`; what each name stands for.
fn matches(text: &str, pattern: &[Pattern], args: &[Tree]) -> Option<Bindings> {
    let mut bindings = Bindings::new();
    let rest = sequence(text, pattern, args, &mut bindings)?;
    rest.is_empty().then_some(bindings)
}

/// Match `pattern` at the start of `args`; the rest of them.
fn sequence<'t>(
    text: &str,
    pattern: &[Pattern],
    args: &'t [Tree],
    bindings: &mut Bindings,
) -> Option<&'t [Tree]> {
    let Some((first, after)) = pattern.split_first() else {
        return Some(args);
    };
    match first {
        Pattern::Token(want) => {
            let (have, rest) = args.split_first()?;
            let same = match (&want.kind, &have.kind) {
                (TreeKind::Ident(a), TreeKind::Ident(b)) => a == b,
                (TreeKind::Punct(a), TreeKind::Punct(b)) => a == b,
                (TreeKind::Literal(a), TreeKind::Literal(b)) => a == b,
                _ => false,
            };
            same.then(|| sequence(text, after, rest, bindings))?
        }
        Pattern::Group(delimiter, inner) => {
            let (have, rest) = args.split_first()?;
            let TreeKind::Group(found, held) = &have.kind else {
                return None;
            };
            if found != delimiter || !sequence(text, inner, held, bindings)?.is_empty() {
                return None;
            }
            sequence(text, after, rest, bindings)
        }
        Pattern::Fragment(name, kind) => {
            let (used, loose) = fragment(text, kind, args)?;
            let found = Fragment {
                text: written(text, &args[..used]),
                loose,
            };
            bindings.insert(name.clone(), Bound::One(found));
            sequence(text, after, &args[used..], bindings)
        }
        Pattern::Repeat(inner, separator, operator) => {
            let mut rounds: Vec<Bindings> = Vec::new();
            let mut rest = args;
            // Rust allows no pattern where stopping early could also match.
            loop {
                if *operator == '?' && rounds.len() == 1 {
                    break;
                }
                let mut next = rest;
                if !rounds.is_empty() && !separator.is_empty() {
                    let Some(found) = separated(next, separator) else {
                        break;
                    };
                    next = found;
                }
                let mut round = Bindings::new();
                match sequence(text, inner, next, &mut round) {
                    Some(left) if left.len() < next.len() => {
                        rounds.push(round);
                        rest = left;
                    }
                    _ => break,
                }
            }
            if *operator == '+' && rounds.is_empty() {
                return None;
            }
            // The last rounds go back when what follows does not match.
            let mut ends = vec![args];
            let mut left = args;
            for at in 0..rounds.len() {
                if at > 0 && !separator.is_empty() {
                    left = separated(left, separator)?;
                }
                left = sequence(text, inner, left, &mut Bindings::new())?;
                ends.push(left);
            }
            debug_assert_eq!(ends.last().map(|end| end.len()), Some(rest.len()));
            let least = usize::from(*operator == '+');
            for count in (least..ends.len()).rev() {
                let mut tried = bindings.clone();
                for name in names(inner) {
                    let all = (rounds[..count].iter())
                        .filter_map(|round| round.get(&name).cloned())
                        .collect();
                    tried.insert(name, Bound::Many(all));
                }
                if let Some(rest) = sequence(text, after, ends[count], &mut tried) {
                    *bindings = tried;
                    return Some(rest);
                }
            }
            None
        }
    }
}

fn separated<'t>(args: &'t [Tree], separator: &[Tree]) -> Option<&'t [Tree]> {
    let head = args.get(..separator.len())?;
    let same = head
        .iter()
        .zip(separator)
        .all(|(a, b)| match (&a.kind, &b.kind) {
            (TreeKind::Punct(a), TreeKind::Punct(b)) => a == b,
            (TreeKind::Ident(a), TreeKind::Ident(b)) => a == b,
            _ => false,
        });
    same.then(|| &args[separator.len()..])
}

/// The names a pattern binds.
fn names(pattern: &[Pattern]) -> Vec<String> {
    let mut out = Vec::new();
    for piece in pattern {
        match piece {
            Pattern::Fragment(name, _) => out.push(name.clone()),
            Pattern::Repeat(inner, ..) | Pattern::Group(_, inner) => out.extend(names(inner)),
            Pattern::Token(_) => {}
        }
    }
    out
}

/// How many trees a fragment of `kind` takes from the start of `args`, and
/// whether it is an expression that needs parentheses beside an operator.
fn fragment(text: &str, kind: &str, args: &[Tree]) -> Option<(usize, bool)> {
    if kind == "vis" && args.is_empty() {
        return Some((0, false));
    }
    let first = args.first()?;
    match kind {
        "ident" => {
            // `r#name` is one; `_` is not.
            return first.word().filter(|word| *word != "_").map(|_| (1, false));
        }
        "tt" => {
            let pair = |a: char, b: char| {
                first.is(a)
                    && args
                        .get(1)
                        .is_some_and(|next| next.is(b) && next.at.start == first.at.end)
            };
            let joined = [
                (':', ':'),
                ('-', '>'),
                ('=', '>'),
                ('=', '='),
                ('!', '='),
                ('<', '='),
                ('>', '='),
                ('&', '&'),
                ('|', '|'),
                ('.', '.'),
                ('+', '='),
                ('-', '='),
                ('*', '='),
                ('/', '='),
                ('<', '<'),
                ('>', '>'),
            ];
            let two = joined.iter().any(|&(a, b)| pair(a, b));
            if two && args.get(2).is_some_and(|t| t.is('=') || t.is('.')) {
                return None;
            }
            let lifetime = first.is('\'');
            return Some((1 + usize::from(two || lifetime), false));
        }
        "literal" => {
            let minus = usize::from(first.is('-'));
            let found = args.get(minus)?;
            let literal = match &found.kind {
                TreeKind::Literal(_) => true,
                TreeKind::Ident(word) => minus == 0 && (word == "true" || word == "false"),
                _ => false,
            };
            return literal.then_some((minus + 1, minus == 1));
        }
        "lifetime" => {
            return (first.is('\'') && args.get(1)?.word().is_some()).then_some((2, false));
        }
        "block" => {
            return matches!(first.kind, TreeKind::Group(Delimiter::Brace, _))
                .then_some((1, false));
        }
        _ => {}
    }
    let source = written(text, args);
    let left = |input: ParseStream<'_>| -> syn::Result<usize> {
        Ok(input.parse::<TokenStream>()?.into_iter().count())
    };
    let parsed = match kind {
        "expr" | "expr_2021" => {
            let parser = |input: ParseStream<'_>| {
                let expr: syn::Expr = input.parse()?;
                Ok((left(input)?, loose(&expr)))
            };
            parser.parse_str(&source)
        }
        "ty" => {
            let parser = |input: ParseStream<'_>| {
                input.parse::<syn::Type>()?;
                Ok((left(input)?, false))
            };
            parser.parse_str(&source)
        }
        "path" => {
            let parser = |input: ParseStream<'_>| {
                input.parse::<syn::Path>()?;
                Ok((left(input)?, false))
            };
            parser.parse_str(&source)
        }
        "pat" => {
            let parser = |input: ParseStream<'_>| {
                syn::Pat::parse_multi_with_leading_vert(input)?;
                Ok((left(input)?, false))
            };
            parser.parse_str(&source)
        }
        "pat_param" => {
            let parser = |input: ParseStream<'_>| {
                syn::Pat::parse_single(input)?;
                Ok((left(input)?, false))
            };
            parser.parse_str(&source)
        }
        "item" => {
            let parser = |input: ParseStream<'_>| {
                input.parse::<syn::Item>()?;
                Ok((left(input)?, false))
            };
            parser.parse_str(&source)
        }
        "meta" => {
            let parser = |input: ParseStream<'_>| {
                input.parse::<syn::Meta>()?;
                Ok((left(input)?, false))
            };
            parser.parse_str(&source)
        }
        "vis" => {
            let parser = |input: ParseStream<'_>| {
                input.parse::<syn::Visibility>()?;
                Ok((left(input)?, false))
            };
            parser.parse_str(&source)
        }
        // `stmt`, and what Rust adds later.
        _ => return None,
    };
    let (rest, loose) = parsed.ok()?;
    let used = args.len().checked_sub(rest)?;
    Some((used, loose))
}

fn loose(expr: &syn::Expr) -> bool {
    !matches!(
        expr,
        syn::Expr::Lit(_)
            | syn::Expr::Path(_)
            | syn::Expr::Call(_)
            | syn::Expr::MethodCall(_)
            | syn::Expr::Field(_)
            | syn::Expr::Index(_)
            | syn::Expr::Paren(_)
            | syn::Expr::Tuple(_)
            | syn::Expr::Array(_)
            | syn::Expr::Macro(_)
            | syn::Expr::Try(_)
            | syn::Expr::Await(_)
            | syn::Expr::Repeat(_)
    )
}

// ---- writing what a call stands for ----------------------------------------

/// The text that replaces `call`.
/// It is an error for that to be longer than `room`.
fn expansion(
    found: &Macro,
    package: usize,
    text: &str,
    call: &Call<'_>,
    room: usize,
) -> Result<String, String> {
    let rules = found.rules.as_ref().map_err(Clone::clone)?;
    let (rule, bindings) = rules
        .iter()
        .find_map(|rule| Some((rule, matches(text, &rule.pattern, &call.args)?)))
        .ok_or("no rule of it matches this call")?;
    let krate = if found.package == package {
        "crate".to_string()
    } else {
        found.krate.clone()
    };
    let mut writer = Writer {
        out: String::new(),
        room,
        krate,
        strings: Vec::new(),
    };
    writer.parts(&rule.body, &bindings)?;
    let strings = writer.strings;
    let outside = match call.place {
        // A `let` it writes can be seen after the call.
        Place::Statement => [&text[..call.at.start], &text[call.at.end..]].concat(),
        _ => String::new(),
    };
    let written = hygiene(&writer.out, call, text, &outside, &strings)?;
    let written = written.trim();
    let new = match call.place {
        Place::Item | Place::ImplItem | Place::Statement | Place::Type => written.to_string(),
        Place::Pattern => format!("({written})"),
        Place::Expr => {
            let expr = syn::parse_str::<syn::Expr>(written)
                .map_err(|why| format!("what it writes is not one expression ({why})"))?;
            if loose(&expr) && !alone(text, &call.at) {
                format!("({written})")
            } else {
                written.to_string()
            }
        }
    };
    Ok(new)
}

/// Whether nothing beside the call could take a part of what it writes.
fn alone(text: &str, at: &Range<usize>) -> bool {
    let before = text[..at.start].trim_end();
    let after = text[at.end..].trim_start();
    let opened = before.ends_with(['(', '[', ',', ';', '{'])
        || before.ends_with("=>")
        || (before.ends_with('=') && !before.ends_with("=="));
    opened && after.starts_with([')', ']', ',', ';', '}'])
}

struct Writer {
    out: String,
    /// How long `out` may get.
    room: usize,
    krate: String,
    /// The string literals of the body, which may name its locals.
    strings: Vec<String>,
}

impl Writer {
    fn put(&mut self, text: &str) -> Result<(), String> {
        if self.out.len() + text.len() > self.room {
            return Err(TOO_LONG.to_string());
        }
        self.out.push_str(text);
        Ok(())
    }

    fn parts(&mut self, parts: &[Part], bindings: &Bindings) -> Result<(), String> {
        for (at, part) in parts.iter().enumerate() {
            if part.spaced {
                self.put(" ")?;
            }
            match &part.body {
                Body::Crate => self.put(&self.krate.clone())?,
                Body::Name(name) => match bindings.get(name) {
                    Some(Bound::One(fragment)) => {
                        let next = parts.get(at + 1);
                        let ended = next.is_none_or(|next| {
                            matches!(&next.body, Body::Other(text) if text == "," || text == ";")
                        });
                        let first = at.checked_sub(1).map(|before| &parts[before].body);
                        let begun = match first {
                            None => true,
                            Some(Body::Other(text)) => matches!(text.as_str(), "," | ";" | "="),
                            _ => false,
                        };
                        let equals = at >= 2
                            && matches!(&parts[at - 2].body, Body::Other(text) if text == "=");
                        if fragment.loose && !(ended && begun && !equals) {
                            self.put(&format!("({})", fragment.text))?;
                        } else {
                            self.put(&fragment.text)?;
                        }
                        // The next token is one of its own.
                        self.put(" ")?;
                    }
                    Some(Bound::Many(_)) => {
                        return Err(format!("`${name}` repeats, and its body does not"));
                    }
                    None => return Err(format!("its body names `${name}`, which it lacks")),
                },
                Body::Repeat(inner, separator) => {
                    let mut used = BTreeSet::new();
                    names_in(inner, &mut used);
                    let mut count = None;
                    for name in &used {
                        if let Some(Bound::Many(all)) = bindings.get(name) {
                            if count.is_some_and(|count| count != all.len()) {
                                return Err("it repeats names of two lengths".to_string());
                            }
                            count = Some(all.len());
                        }
                    }
                    let count = count.ok_or("a repetition in its body has no name")?;
                    for round in 0..count {
                        if round > 0 {
                            self.put(separator)?;
                        }
                        self.put(" ")?;
                        let mut own = bindings.clone();
                        for name in &used {
                            if let Some(Bound::Many(all)) = bindings.get(name) {
                                own.insert(name.clone(), all[round].clone());
                            }
                        }
                        self.parts(inner, &own)?;
                    }
                }
                Body::Group(delimiter, inner) => {
                    let (open, close) = delimiters(*delimiter);
                    self.put(open)?;
                    self.parts(inner, bindings)?;
                    self.put(close)?;
                }
                Body::Word(word) => {
                    self.put(word)?;
                    let local = word.starts_with(|c: char| c.is_lowercase() || c == '_')
                        && word != "_"
                        && syn::parse_str::<syn::Ident>(word).is_ok();
                    if local {
                        self.put(MARK)?;
                    }
                }
                Body::Other(text) => {
                    if text.contains('"') {
                        self.strings.push(text.clone());
                    }
                    self.put(text)?;
                }
            }
        }
        Ok(())
    }
}

fn names_in(parts: &[Part], out: &mut BTreeSet<String>) {
    for part in parts {
        match &part.body {
            Body::Name(name) => {
                out.insert(name.clone());
            }
            Body::Repeat(inner, ..) | Body::Group(_, inner) => names_in(inner, out),
            _ => {}
        }
    }
}

/// The marked names a pattern binds.
#[derive(Default)]
struct Locals {
    bound: BTreeSet<String>,
    shorthand: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for Locals {
    fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
        if let Some(name) = pat.ident.to_string().strip_suffix(MARK) {
            self.bound.insert(name.to_string());
        }
        visit::visit_pat_ident(self, pat);
    }

    fn visit_field_pat(&mut self, field: &'ast syn::FieldPat) {
        if field.colon_token.is_none() {
            if let syn::Member::Named(name) = &field.member {
                let name = name.to_string();
                let name = name.strip_suffix(MARK).unwrap_or(&name);
                self.shorthand.insert(name.to_string());
            }
        }
        visit::visit_field_pat(self, field);
    }

    /// An item's own names are no locals of the macro.
    fn visit_item_fn(&mut self, _: &'ast syn::ItemFn) {}
}

/// Take the marks off. A local of the macro's that has the name of something
/// of the caller's gets a new one, as Rust keeps the two apart.
fn hygiene(
    marked: &str,
    call: &Call<'_>,
    text: &str,
    outside: &str,
    strings: &[String],
) -> Result<String, String> {
    let mut locals = Locals::default();
    match call.place {
        Place::Statement | Place::Expr => {
            let block = format!("{{ {marked} }}");
            if let Ok(block) = syn::parse_str::<syn::Block>(&block) {
                locals.visit_block(&block);
            } else if marked.contains("let ") {
                return Err("what it writes does not parse on its own".to_string());
            }
        }
        _ => {}
    }
    let given = &text[call.at.clone()];
    let mut out = marked.to_string();
    for name in &locals.bound {
        if !word_in(given, name) && !word_in(outside, name) {
            continue;
        }
        if locals.shorthand.contains(name) {
            return Err(format!(
                "its field pattern `{name}` hides a name of the caller"
            ));
        }
        if strings
            .iter()
            .any(|text| text.contains(&format!("{{{name}")))
        {
            return Err(format!(
                "its text names `{name}`, which the caller also has"
            ));
        }
        let mut new = format!("{name}_2");
        let mut count = 2;
        while word_in(given, &new) || word_in(outside, &new) || word_in(&out, &new) {
            count += 1;
            new = format!("{name}_{count}");
        }
        let old = format!("{name}{MARK}");
        let mut renamed = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(at) = rest.find(&old) {
            let (before, after) = rest.split_at(at);
            renamed.push_str(before);
            let whole = !renamed.ends_with(|c: char| c.is_alphanumeric() || c == '_');
            // A field or method of that name keeps it; `..` is a range.
            let member = renamed.ends_with('.') && !renamed.ends_with("..");
            renamed.push_str(if whole && !member { &new } else { &old });
            rest = &after[old.len()..];
        }
        renamed.push_str(rest);
        out = renamed;
    }
    Ok(out.replace(MARK, ""))
}

/// Whether `word` is in `text`, not as a part of a longer one.
fn word_in(text: &str, word: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(word)
        .any(|(at, _)| !text[..at].ends_with(part) && !text[at + word.len()..].starts_with(part))
}

// ---- after the calls -------------------------------------------------------

/// The `use` items of `text` without what `gone` says of the first and the last
/// part of a path; the last is `*` for a glob.
pub fn imports(text: &str, gone: &dyn Fn(&str, &str) -> bool) -> Spans {
    struct Uses<'a> {
        text: &'a str,
        gone: &'a dyn Fn(&str, &str) -> bool,
        spans: Spans,
    }
    impl Uses<'_> {
        /// What stays of `tree`, and whether that is all of it.
        fn kept(&self, root: Option<&str>, tree: &syn::UseTree) -> (Option<String>, bool) {
            let whole = self.text[crate::rules::range(tree)].to_string();
            match tree {
                syn::UseTree::Name(name)
                    if (self.gone)(root.unwrap_or_default(), &name.ident.to_string()) =>
                {
                    (None, false)
                }
                syn::UseTree::Glob(_) if (self.gone)(root.unwrap_or_default(), "*") => {
                    (None, false)
                }
                syn::UseTree::Path(path) => {
                    let first = path.ident.to_string();
                    let (kept, all) = self.kept(root.or(Some(&first)), &path.tree);
                    let start = crate::rules::range(tree).start;
                    let head = &self.text[start..crate::rules::range(&*path.tree).start];
                    (kept.map(|kept| format!("{head}{kept}")), all)
                }
                syn::UseTree::Group(group) => {
                    let parts: Vec<_> = group
                        .items
                        .iter()
                        .map(|item| self.kept(root, item))
                        .collect();
                    if parts.iter().all(|(_, all)| *all) {
                        return (Some(whole), true);
                    }
                    let parts: Vec<String> =
                        parts.into_iter().filter_map(|(kept, _)| kept).collect();
                    let kept = (!parts.is_empty()).then(|| format!("{{{}}}", parts.join(", ")));
                    (kept, false)
                }
                _ => (Some(whole), true),
            }
        }
    }
    impl<'ast> Visit<'ast> for Uses<'_> {
        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            match self.kept(None, &item.tree) {
                (_, true) => {}
                (Some(kept), false) => {
                    self.spans.push((crate::rules::range(&item.tree), kept));
                }
                (None, false) => {
                    self.spans.push((crate::rules::range(item), String::new()));
                }
            }
        }
    }
    let Ok(file) = tree::parse(text, syn::parse_file) else {
        return Vec::new();
    };
    let mut uses = Uses {
        text,
        gone,
        spans: Vec::new(),
    };
    uses.visit_file(&file);
    uses.spans
}

/// Rewrites of what only makes sense in a macro's body: `concat!` and
/// `stringify!`, `[..].len()` of literals, and `#[doc = ".."]`.
fn folded(text: &str) -> Vec<(Range<usize>, String)> {
    let Ok(stream) = text.parse::<TokenStream>() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    fold(&trees(stream), text, &mut out);
    out
}

fn fold(all: &[Tree], text: &str, out: &mut Vec<(Range<usize>, String)>) {
    let mut at = 0;
    while at < all.len() {
        let rest = &all[at..];
        if let [name, bang, group, ..] = rest {
            if let (Some(word), true, TreeKind::Group(_, inner)) =
                (name.word(), bang.is('!'), &group.kind)
            {
                let made = match word {
                    "concat" => literals(inner),
                    "stringify" => Some(written(text, inner)),
                    _ => None,
                };
                if let Some(made) = made {
                    let literal = proc_macro2::Literal::string(&made).to_string();
                    out.push((name.at.start..group.at.end, literal));
                    at += 3;
                    continue;
                }
            }
        }
        // `["a", "b"].len()` as an array's length.
        if let [list, dot, name, call, ..] = rest {
            if let (TreeKind::Group(Delimiter::Bracket, items), true, Some("len")) =
                (&list.kind, dot.is('.'), name.word())
            {
                let plain = items.iter().enumerate().all(|(at, item)| {
                    if at % 2 == 0 {
                        matches!(item.kind, TreeKind::Literal(_))
                    } else {
                        item.is(',')
                    }
                });
                let empty = matches!(&call.kind, TreeKind::Group(Delimiter::Parenthesis, inner)
                    if inner.is_empty());
                if plain && empty && !items.is_empty() {
                    let count = items.len().div_ceil(2);
                    out.push((list.at.start..call.at.end, count.to_string()));
                    at += 4;
                    continue;
                }
            }
        }
        if let [hash, attribute, ..] = rest {
            if let (true, TreeKind::Group(Delimiter::Bracket, inner), false) =
                (hash.is('#'), &attribute.kind, attribute.is_doc(text))
            {
                if let [doc, equals, value] = inner.as_slice() {
                    if let (Some("doc"), true, TreeKind::Literal(value)) =
                        (doc.word(), equals.is('='), &value.kind)
                    {
                        if let Ok(value) = syn::parse_str::<syn::LitStr>(value) {
                            let lines: String = (value.value().lines())
                                .map(|line| format!("\n///{line}"))
                                .collect();
                            let lines = if lines.is_empty() { "\n///" } else { &lines };
                            out.push((hash.at.start..attribute.at.end, format!("{lines}\n")));
                            at += 2;
                            continue;
                        }
                    }
                }
            }
        }
        if let TreeKind::Group(_, inner) = &all[at].kind {
            if !all[at].is_doc(text) {
                fold(inner, text, out);
            }
        }
        at += 1;
    }
}

/// The text `concat!` makes of `args`, when all are literals.
fn literals(args: &[Tree]) -> Option<String> {
    let mut out = String::new();
    for part in args.split(|tree| tree.is(',')) {
        let (minus, literal) = match part {
            [] => continue,
            [one] => (false, one),
            [minus, one] if minus.is('-') => (true, one),
            _ => return None,
        };
        let word = match &literal.kind {
            TreeKind::Literal(word) | TreeKind::Ident(word) => word,
            _ => return None,
        };
        if minus {
            out.push('-');
        }
        match syn::parse_str::<syn::Lit>(word).ok()? {
            syn::Lit::Str(text) => out.push_str(&text.value()),
            syn::Lit::Char(ch) => out.push(ch.value()),
            syn::Lit::Bool(value) => out.push_str(&value.value.to_string()),
            syn::Lit::Int(number) => out.push_str(number.base10_digits()),
            _ => return None,
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{Expanded, Macros};
    use std::path::Path;

    fn expand(text: &str) -> (Expanded, Vec<String>) {
        let mut macros = Macros::default();
        let file = Path::new("src/lib.rs");
        macros.collect(0, "app", file, text);
        let mut findings = Vec::new();
        let expanded = (macros.file(0, file, text, &mut findings)).unwrap_or_else(|| Expanded {
            text: text.to_string(),
            lines: (1..=text.lines().count()).collect(),
        });
        syn::parse_file(&expanded.text).expect("Rust");
        (
            expanded,
            findings.into_iter().map(|found| found.text).collect(),
        )
    }

    /// The expansion, spaces and lines aside.
    fn flat(text: &str) -> String {
        let (expanded, findings) = expand(text);
        assert!(findings.is_empty(), "{findings:?}");
        expanded.text.split_whitespace().collect()
    }

    fn same(text: &str, want: &str) {
        let want: String = want.split_whitespace().collect();
        assert_eq!(flat(text), want);
    }

    #[test]
    fn an_expression_keeps_its_order() {
        let double = "macro_rules! double { ($x:expr) => { $x * 2 }; }\n";
        same(
            &format!("{double}fn f() -> i32 {{ 10 - double!(1 + 2) }}"),
            "fn f() -> i32 { 10 - ((1 + 2) * 2) }",
        );
        same(
            &format!("{double}fn f() -> i32 {{ let y = double!(3); y }}"),
            "fn f() -> i32 { let y = 3 * 2; y }",
        );
    }

    #[test]
    fn a_local_of_the_macro_is_not_the_callers() {
        same(
            "macro_rules! or { ($e:expr) => { match $e { Ok(v) => v, Err(r) => return r } }; }
             fn f(r: R) -> i32 { let x = or!(g(r)); x }",
            "fn f(r: R) -> i32 { let x = match g(r) { Ok(v) => v, Err(r_2) => return r_2 }; x }",
        );
        same(
            "macro_rules! put { ($e:expr) => { let n = $e; show(n); }; }
             fn f(n: i32) { put!(1); show(n) }",
            "fn f(n: i32) { let n_2 = 1; show(n_2); show(n) }",
        );
        let (_, findings) = expand(
            "macro_rules! put { ($e:expr) => { let n = $e; println!(\"{n}\"); }; }
             fn f(n: i32) { put!(1); show(n) }",
        );
        assert_eq!(findings.len(), 1, "{findings:?}");
    }

    #[test]
    fn repetitions_separators_and_optional_ends() {
        same(
            "macro_rules! codes {
                 ($(#[$m:meta])* $vis:vis enum $name:ident { $($v:ident => $s:literal),+ $(,)? }) => {
                     $(#[$m])* $vis enum $name { $($v),+ }
                     impl $name {
                         const ALL: [&'static str; [$(stringify!($v)),+].len()] = [$($s),+];
                         const JOINED: &'static str = concat!($($s, ';'),+);
                     }
                 };
             }
             codes! { #[derive(Clone)] pub(crate) enum Code { A => \"a\", B => \"b\", } }",
            "#[derive(Clone)] pub(crate) enum Code { A, B }
             impl Code {
                 const ALL: [&'static str; 2] = [\"a\", \"b\"];
                 const JOINED: &'static str = \"a;b;\";
             }",
        );
    }

    #[test]
    fn rules_are_tried_in_order_and_macros_call_macros() {
        same(
            "macro_rules! max { ($x:expr) => { $x }; ($x:expr, $($r:expr),+) => { pick($x, max!($($r),+)) }; }
             fn f() -> i32 { max!(1, 2, a + b) }",
            "fn f() -> i32 { pick(1, pick(2, a + b)) }",
        );
        same(
            "macro_rules! part { ($p:literal) => { concat!(\"x = \", $p) }; }
             macro_rules! whole { () => { concat!(\"where \", part!(\"$1\"), \" and \", part!(\"$2\")) }; }
             const Q: &str = whole!();",
            "const Q: &str = \"where x = $1 and x = $2\";",
        );
    }

    #[test]
    fn calls_inside_other_macros_and_nearest_definition() {
        same(
            "fn f() { macro_rules! n { () => { 1 }; } println!(\"{}\", n!()); }
             fn g() { macro_rules! n { () => { 2 }; } println!(\"{}\", n!()); }",
            "fn f() { println!(\"{}\", 1); } fn g() { println!(\"{}\", 2); }",
        );
    }

    #[test]
    fn a_macro_that_doubles_stops_at_the_limit() {
        let (made, found) = expand(
            "macro_rules! d { ($($t:tt)*) => { d!($($t)* $($t)* $($t)* $($t)*); }; }
             fn f() { d!(1 2 3 4 5 6 7 8 9); }",
        );
        assert!(made.text.len() < super::LONGEST);
        assert!(
            found.iter().any(|why| why.contains(super::TOO_LONG)),
            "{found:?}"
        );
    }

    #[test]
    fn a_macro_without_end_stays() {
        let (_, findings) =
            expand("macro_rules! m { ($($t:tt)*) => { $($t)* ${count(t)} }; }\nfn f() { m!(1); }");
        assert_eq!(findings.len(), 1, "{findings:?}");
    }

    #[test]
    fn lines_are_those_of_the_file() {
        let (expanded, _) = expand(
            "macro_rules! two {\n    () => { fn a() {}\n\n };\n}\ntwo!();\n/// Doc.\nfn last() {}\n",
        );
        let at = expanded
            .text
            .lines()
            .position(|line| line.contains("last"))
            .unwrap();
        assert_eq!(expanded.lines[at], 8, "{}", expanded.text);
    }
}
