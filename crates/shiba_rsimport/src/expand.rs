//! R32: a `macro_rules!` of the project is expanded where it is called, since
//! shiba has no macros. This runs before every other rule, on the Rust text.
//!
//! A call that cannot be expanded faithfully stays, with a finding.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::parse::{ParseStream, Parser};
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};

use crate::cargo::CargoPackage;
use crate::edits::Edits;
use crate::reach::{Scopes, Texts};
use crate::rules::range;
use crate::{maud, tree, Finding, Kind};

/// Passes over one file; a macro that calls itself without end stops here.
const PASSES: usize = 130;
/// The longest text a file may grow to.
const LONGEST: usize = if cfg!(test) { 1 << 14 } else { 16 << 20 };
const TOO_LONG: &str = "the file would be longer than 16 MiB";
/// Ends an identifier a macro's body wrote, until it is known to be a local.
const MARK: &str = "__shiba_mark";
/// Starts the name of a macro around a fragment that is given on to another
/// macro, which sees it as one piece. Its kind ends the name.
const PIECE: &str = "__shiba_piece_";
const DIFFERS: &str = "the crates that share this file do not all have the same macro";

/// Macros that every Rust file knows.
const RUSTS: [&str; 32] = [
    "assert",
    "assert_eq",
    "assert_ne",
    "cfg",
    "column",
    "compile_error",
    "concat",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "env",
    "eprint",
    "eprintln",
    "file",
    "format",
    "format_args",
    "include",
    "include_bytes",
    "include_str",
    "line",
    "matches",
    "module_path",
    "option_env",
    "panic",
    "print",
    "println",
    "stringify",
    "todo",
    "unimplemented",
    "unreachable",
    "vec",
];

/// A changed file: its text, and the old line of each new one.
pub struct Expanded {
    pub text: String,
    pub lines: Vec<usize>,
    /// How many `html!` were written out (R37).
    pub html: usize,
}

thread_local! {
    static OVERLAY: RefCell<HashMap<PathBuf, Arc<Expanded>>> = RefCell::default();
}

/// While this lives, `tree::read` gives the expanded text of the files.
pub struct Overlay(());

impl Overlay {
    pub fn new(files: HashMap<PathBuf, Arc<Expanded>>) -> Overlay {
        OVERLAY.with(|overlay| *overlay.borrow_mut() = files);
        Overlay(())
    }
}

/// The files of this thread's overlay, for another's.
pub fn overlay() -> HashMap<PathBuf, Arc<Expanded>> {
    OVERLAY.with(|overlay| overlay.borrow().clone())
}

/// Gives this thread such files for as long as it lives.
pub fn overlay_thread(files: HashMap<PathBuf, Arc<Expanded>>) {
    OVERLAY.with(|overlay| *overlay.borrow_mut() = files);
}

impl Drop for Overlay {
    fn drop(&mut self) {
        OVERLAY.with(|overlay| overlay.borrow_mut().clear());
    }
}

/// `file` as it was expanded, by its whole path.
pub fn overlaid(file: &Path) -> Option<Arc<Expanded>> {
    OVERLAY.with(|overlay| overlay.borrow().get(file).cloned())
}

/// Every file of `packages` that a macro changes.
pub fn expand(
    source: &Path,
    packages: &[CargoPackage],
    findings: &mut Vec<Finding>,
) -> HashMap<PathBuf, Arc<Expanded>> {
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
        let name = package.lib.as_ref().map_or(&package.name, |lib| &lib.name);
        let name = name.replace('-', "_");
        for (file, text) in texts {
            macros.collect(at, &name, file, text);
        }
    }
    let mut changed = HashMap::new();
    if macros.all.is_empty() {
        return changed;
    }
    let texts: Texts<'_> = (crates.iter().flat_map(|(_, texts)| texts))
        .map(|(file, text)| (file.as_path(), text.as_str()))
        .collect();
    for (package, _) in &crates {
        if let Some(root) = &package.lib {
            let number = macros.scopes.walk(&root.path, &texts);
            macros.libs.insert(number);
        }
        for root in (package.bins.iter())
            .chain(&package.tests)
            .chain(&package.examples)
            .chain(&package.benches)
        {
            macros.scopes.walk(&root.path, &texts);
        }
    }
    for (at, (_, texts)) in crates.iter().enumerate() {
        for (file, text) in texts {
            if let Some(expanded) = macros.file(at, file, text, findings) {
                changed.insert(source.join(file), Arc::new(expanded));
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
    /// A whole operator.
    Punct(String),
    Literal(String),
    /// Its delimiters, and what they hold. `None` has no text of its own.
    Group(Delimiter, Vec<Tree>),
    /// A fragment that another macro gave: its kind, and what it holds.
    Piece(String, Vec<Tree>),
}

impl Tree {
    fn is(&self, punct: &str) -> bool {
        matches!(&self.kind, TreeKind::Punct(found) if found == punct)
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

/// The operators of more than one character, the longer ones first.
const OPERATORS: [&str; 25] = [
    "<<=", ">>=", "...", "..=", "::", "->", "<-", "=>", "==", "!=", "<=", ">=", "&&", "||", "..",
    "+=", "-=", "*=", "/=", "%=", "^=", "&=", "|=", "<<", ">>",
];

fn trees(stream: TokenStream) -> Vec<Tree> {
    let mut out: Vec<Tree> = Vec::new();
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    let mut next = 0;
    while let Some(token) = tokens.get(next) {
        next += 1;
        let mut at = token.span().byte_range();
        let kind = match token {
            TokenTree::Ident(word) => TreeKind::Ident(word.to_string()),
            TokenTree::Literal(literal) => TreeKind::Literal(literal.to_string()),
            TokenTree::Group(group) => {
                let inner = trees(group.stream());
                let piece = match out.as_slice() {
                    [.., name, bang] if bang.is("!") => {
                        name.word().and_then(|name| name.strip_prefix(PIECE))
                    }
                    _ => None,
                };
                if let Some(kind) = piece.map(str::to_string) {
                    out.pop();
                    at.start = out.pop().map_or(at.start, |name| name.at.start);
                    TreeKind::Piece(kind, inner)
                } else {
                    TreeKind::Group(group.delimiter(), inner)
                }
            }
            TokenTree::Punct(first) => {
                let mut whole = first.as_char().to_string();
                for more in &tokens[next..tokens.len().min(next + 2)] {
                    let place = more.span().byte_range();
                    match more {
                        TokenTree::Punct(more) if place.start == at.start + whole.len() => {
                            whole.push(more.as_char());
                        }
                        _ => break,
                    }
                }
                let found = OPERATORS.iter().find(|known| whole.starts_with(**known));
                whole.truncate(found.map_or(first.as_char().len_utf8(), |known| known.len()));
                next += whole.chars().count() - 1;
                at.end = at.start + whole.len();
                TreeKind::Punct(whole)
            }
        };
        out.push(Tree { at, kind });
    }
    out
}

fn all_trees(text: &str) -> Vec<Tree> {
    text.parse::<TokenStream>()
        .map_or_else(|_| Vec::new(), trees)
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
                || matches!(&tree.kind, TreeKind::Group(_, inner) | TreeKind::Piece(_, inner)
                    if docs(text, inner))
        })
    }
    fn joined(trees: &[Tree], out: &mut String) {
        for tree in trees {
            match &tree.kind {
                TreeKind::Ident(word) => out.push_str(word),
                TreeKind::Literal(word) => out.push_str(word),
                TreeKind::Punct(punct) => {
                    out.push_str(punct);
                    // A lifetime stays one token.
                    if punct == "'" {
                        continue;
                    }
                }
                TreeKind::Piece(kind, inner) => {
                    let _ = write!(out, "{PIECE}{kind}!(");
                    joined(inner, out);
                    out.push(')');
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
    /// Its rules as text, to compare.
    text: String,
    rules: Result<Vec<Rule>, String>,
}

#[derive(Default)]
struct Macros {
    all: Vec<Macro>,
    scopes: Scopes,
    /// The numbers of the library crates.
    libs: HashSet<usize>,
}

impl Macros {
    fn collect(&mut self, package: usize, krate: &str, file: &Path, text: &str) {
        if !text.contains("macro_rules!") {
            return;
        }
        let Ok(parsed) = tree::parse(text, syn::parse_file) else {
            return;
        };
        let mut found = Definitions::default();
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
                text: item.mac.tokens.to_string(),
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
        if named.is_empty() {
            return None;
        }
        let several = || Err("the crate has more than one macro of this name".to_string());
        // The path was read backwards. Another crate's macro is not one of ours.
        if let Some(root) = path.last() {
            let own = matches!(root.as_str(), "crate" | "self" | "super");
            if !own {
                let mut there = (named.iter()).filter(|m| m.exported && m.krate == *root);
                match (there.next(), there.next()) {
                    (Some(found), None) => return Some(Ok(found)),
                    (Some(_), Some(_)) => return Some(several()),
                    _ => {}
                }
            }
            // One that is re-exported from the module it is written in.
            let within: Vec<&&Macro> = (named.iter())
                .filter(|m| {
                    m.package == package
                        && (m.scope.is_none() || m.exported)
                        && self.scopes.together(&m.file, file)
                })
                .collect();
            if own && !within.is_empty() && self.crates(file).len() > 1 {
                let picks = self.crates(file).iter().map(|&number| {
                    let mut there = (within.iter()).filter(|m| self.is_in(m, number));
                    let first = there.next().map(|m| **m);
                    if there.next().is_some() {
                        return Err(several());
                    }
                    Ok((
                        number,
                        first.or_else(|| self.imported(&named, number, true)),
                    ))
                });
                return Some(match picks.collect() {
                    Ok(picks) => self.agreed(picks),
                    Err(why) => why,
                });
            }
            let there: Vec<&&&Macro> = (within.iter())
                .filter(|m| module(&m.file) == path.first().map(String::as_str))
                .collect();
            if !own && !there.is_empty() && self.crates(file).len() > 1 {
                let picks = self.crates(file).iter().map(|&number| {
                    let mut there = there.iter().filter(|m| self.is_in(m, number));
                    let first = there.next().map(|m| ***m);
                    (number, first.filter(|_| there.next().is_none()))
                });
                return Some(self.agreed(picks.collect()));
            }
            return match (within.as_slice(), there.as_slice()) {
                ([only], _) if own => Some(Ok(only)),
                (_, [only]) => Some(Ok(only)),
                ([], _) => None,
                _ if own => Some(several()),
                _ => None,
            };
        }
        let uses = (self.scopes.uses.get(file)).map_or(&[][..], Vec::as_slice);
        let ours = |root: &str| self.ours(root);
        let own = uses
            .iter()
            .any(|used| used.name == name && ours(&used.root));
        let glob = (uses.iter()).any(|used| used.last == "*" && ours(&used.root));
        let reached: Vec<&Macro> = (named.iter().copied())
            .filter(|m| m.exported || self.passed_on(m))
            .collect();
        // What a crate has here by a `use` or `#[macro_use]`.
        let taken = |number: usize| {
            let mut there = (reached.iter().copied())
                .filter(|m| m.package == package && self.is_in(m, number))
                .filter(|_| own || glob && !RUSTS.contains(&name));
            match (there.next(), there.next()) {
                (Some(only), None) => Some(only),
                (Some(_), Some(_)) => None,
                _ => self.imported(&named, number, own),
            }
        };
        // The last one that Rust read before this place, each time it reads the file.
        let mut picks = Vec::new();
        for (number, seen) in self.scopes.seen.get(file).into_iter().flatten() {
            let known: Vec<_> = (seen.iter())
                .filter(|seen| {
                    seen.name == name && seen.from <= offset && seen.within.contains(&offset)
                })
                .collect();
            let last = known.iter().enumerate().max_by_key(|(at, m)| (m.from, *at));
            let Some((_, last)) = last else {
                picks.push((*number, None));
                continue;
            };
            if last.cfg && (known.len() > 1 || RUSTS.contains(&name)) {
                return Some(Err("a `cfg` chooses which macro this is".to_string()));
            }
            let found = (named.iter())
                .find(|m| m.file == last.defined.0 && m.at.start == last.defined.1)?;
            picks.push((*number, Some(*found)));
        }
        if picks.iter().any(|(_, found)| found.is_some()) {
            for (number, found) in &mut picks {
                *found = found.or_else(|| taken(*number));
            }
            return Some(self.agreed(picks));
        }
        // Then what the file imports.
        if uses
            .iter()
            .any(|used| used.name == name && !ours(&used.root))
        {
            let why = "the file imports two macros of this name";
            return own.then(|| Err(why.to_string()));
        }
        if RUSTS.contains(&name) && !own {
            let why = "this may be Rust's own or the project's";
            return (glob && !reached.is_empty()).then(|| Err(why.to_string()));
        }
        let crates: Vec<&Macro> = (reached.iter().copied())
            .filter(|m| m.package == package && self.scopes.together(&m.file, file))
            .collect();
        let numbers = self.crates(file);
        if numbers.len() > 1 {
            if !crates.is_empty() {
                let picks = numbers.iter().map(|&number| (number, taken(number)));
                return Some(self.agreed(picks.collect()));
            }
            // `use crate::name;` is what each root imports.
            let mut roots = numbers.iter().map(|&number| self.root_uses(number, name));
            let first = roots.next();
            if own && roots.any(|one| Some(one) != first) {
                return Some(Err(DIFFERS.to_string()));
            }
        }
        match crates.as_slice() {
            [] => {}
            [only] => return Some(Ok(only)),
            _ => return Some(several()),
        }
        if own || glob || !self.scopes.crates.contains_key(file) {
            match reached.as_slice() {
                [] => {}
                [only] => return Some(Ok(only)),
                _ => return Some(several()),
            }
        }
        if named.iter().any(|m| m.package == package) {
            return Some(Err("where it is defined was not found".to_string()));
        }
        None
    }

    /// The numbers of the crates that have `file`.
    fn crates(&self, file: &Path) -> &[usize] {
        self.scopes.crates.get(file).map_or(&[], Vec::as_slice)
    }

    fn is_in(&self, of: &Macro, number: usize) -> bool {
        self.crates(&of.file).contains(&number)
    }

    /// The roots of what crate `number` imports as `name` at its own root.
    fn root_uses(&self, number: usize, name: &str) -> BTreeSet<(&str, &str)> {
        let uses = self.scopes.uses.get(&self.scopes.roots[number].0);
        (uses.into_iter().flatten())
            .filter(|used| used.name == name)
            .map(|used| (used.root.as_str(), used.last.as_str()))
            .collect()
    }

    /// The macro of these that crate `number` has from another crate of the project, by
    /// `#[macro_use]` or, `by_root`, by a `use` in its root.
    fn imported<'m>(&self, named: &[&'m Macro], number: usize, by_root: bool) -> Option<&'m Macro> {
        let from = |krate: &str| -> Vec<&'m Macro> {
            (named.iter().copied())
                .filter(|m| m.exported && m.krate == krate)
                .filter(|m| {
                    self.crates(&m.file)
                        .iter()
                        .any(|one| self.libs.contains(one))
                })
                .collect()
        };
        let uses = self.root_uses(number, &named.first()?.name);
        let mut found = Vec::new();
        if by_root && !uses.is_empty() {
            for (root, last) in uses {
                if last != named[0].name {
                    return None;
                }
                found.extend(from(root));
            }
        } else {
            for krate in &self.scopes.roots[number].1 {
                if !self.all.iter().any(|m| m.krate == *krate) {
                    // What it has is not known.
                    return None;
                }
                found.extend(from(krate));
            }
        }
        match found.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }

    /// The one macro that all these crates have in a file, if it is one.
    fn agreed<'m>(&self, picks: Vec<(usize, Option<&'m Macro>)>) -> Result<&'m Macro, String> {
        let differs = || Err(DIFFERS.to_string());
        let mut all = Vec::new();
        for (number, found) in picks {
            let Some(found) = found else { return differs() };
            // What `$crate` is.
            let krate = (!self.is_in(found, number)).then_some(found.krate.as_str());
            all.push((found, krate));
        }
        let (first, krate) = all[0];
        let named: String = first.text.split_whitespace().collect();
        let same = |(m, k): &(&Macro, Option<&str>)| {
            m.text == first.text && (*k == krate || !named.contains("$crate"))
        };
        if !all.iter().all(same) {
            return differs();
        }
        Ok(first)
    }

    /// Whether the first part of a path is the project's.
    fn ours(&self, root: &str) -> bool {
        matches!(root, "" | "crate" | "self" | "super")
            || self.scopes.modules.contains(root)
            || self.all.iter().any(|m| m.krate == root)
    }

    /// Whether a `use name;` beside it makes it an item of its module.
    fn passed_on(&self, of: &Macro) -> bool {
        (self.scopes.uses.get(&of.file).into_iter().flatten())
            .any(|used| used.root.is_empty() && used.last == of.name)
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
                    Ok(found) => {
                        let krate = self.krate(found, file);
                        expansion(found, krate, file, &origins, &text, &call, room)
                    }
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
            let known = self.names().contains(found.0.as_str());
            if !known {
                let line = lines[text[..found.1.start].matches('\n').count()];
                let why = format!("`{}!`, which a macro writes, was not expanded", found.0);
                refused.insert((line, why));
            }
            if !used && known {
                spans.push((found.1, String::new()));
            }
        }
        let names = self.names();
        spans.extend(imports(&text, &|root, name| {
            names.contains(name) && self.ours(root) && !self.scopes.items.contains(name)
        }));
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
        // Fragments that were given on, `concat!` and what else only a macro
        // needs.
        for _ in 0..PASSES {
            let mut spans = Vec::new();
            pieces(&all_trees(&text), &text, &mut spans);
            if spans.is_empty() {
                spans = folded(&text);
            }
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
        Some(Expanded {
            text,
            lines,
            html: 0,
        })
    }

    /// How `file` names the crate of `found`.
    fn krate(&self, found: &Macro, file: &Path) -> String {
        if self.scopes.together(&found.file, file) {
            return "crate".to_string();
        }
        found.krate.clone()
    }

    fn names(&self) -> HashSet<&str> {
        self.all.iter().map(|m| m.name.as_str()).collect()
    }

    fn definitions(&self, text: &str) -> Vec<(String, Range<usize>)> {
        let Ok(file) = tree::parse(text, syn::parse_file) else {
            return Vec::new();
        };
        let mut found = Definitions::default();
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
        let trees = all_trees(text);
        self.scan(&trees, package, file, origins, &places, &mut calls);
        for call in &mut calls {
            call.hidden = places.hidden(call.at.start);
        }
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
                all.get(at + 1).is_some_and(|next| next.is("!"))
                    && matches!(
                        all.get(at + 2).map(|tree| &tree.kind),
                        Some(TreeKind::Group(..))
                    )
            });
            if all[at].word() == Some("macro_rules") && all.get(at + 1).is_some_and(|t| t.is("!")) {
                at += 4;
                continue;
            }
            let Some(name) = named else {
                if let TreeKind::Group(_, inner) | TreeKind::Piece(_, inner) = &all[at].kind {
                    self.scan(inner, package, file, origins, places, calls);
                }
                at += 1;
                continue;
            };
            // `crate::name!`, back to the start of the path.
            let mut first = at;
            let mut path = Vec::new();
            while first >= 1 && all[first - 1].is("::") {
                first -= 1;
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
                        (places.calls.get(&start).copied()).unwrap_or((Place::Expr, None));
                    calls.push(Call {
                        found,
                        name: name.to_string(),
                        at: start..all[at + 2].at.end,
                        semi,
                        args: args.clone(),
                        place,
                        hidden: Vec::new(),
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
    /// The caller's locals that can be seen here, and where they are bound.
    hidden: Vec<(String, usize)>,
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
struct Places {
    calls: HashMap<usize, (Place, Option<usize>)>,
    scopes: Vec<Range<usize>>,
    /// Each name that a pattern binds, where, and where it is known.
    bound: Vec<(String, usize, Range<usize>)>,
}

impl Places {
    fn put(&mut self, call: &syn::Macro, place: Place, semi: Option<&syn::Token![;]>) {
        let start = syn::spanned::Spanned::span(&call.path).byte_range().start;
        let end = semi.map(|semi| semi.span.byte_range().end);
        self.calls.insert(start, (place, end));
    }

    fn inside(&mut self, at: Range<usize>, visit: impl FnOnce(&mut Self)) {
        self.scopes.push(at);
        visit(self);
        self.scopes.pop();
    }

    fn hidden(&self, at: usize) -> Vec<(String, usize)> {
        (self.bound.iter())
            .filter(|(_, bound, scope)| *bound < at && scope.contains(&at))
            .map(|(name, bound, _)| (name.clone(), *bound))
            .collect()
    }
}

macro_rules! scopes {
    ($($name:ident($node:ty)),+ $(,)?) => {
        $(fn $name(&mut self, node: &'ast $node) {
            self.inside(range(node), |own| visit::$name(own, node));
        })+
    };
}

impl<'ast> Visit<'ast> for Places {
    scopes! {
        visit_item_fn(syn::ItemFn),
        visit_impl_item_fn(syn::ImplItemFn),
        visit_trait_item_fn(syn::TraitItemFn),
        visit_block(syn::Block),
        visit_expr_closure(syn::ExprClosure),
        visit_arm(syn::Arm),
        visit_expr_for_loop(syn::ExprForLoop),
        visit_expr_if(syn::ExprIf),
        visit_expr_while(syn::ExprWhile),
    }

    fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
        if let Some(scope) = self.scopes.last() {
            let at = range(&pat.ident).start;
            self.bound.push((pat.ident.to_string(), at, scope.clone()));
        }
        visit::visit_pat_ident(self, pat);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        in_macro(call, self);
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        self.put(&item.mac, Place::Item, item.semi_token.as_ref());
        in_macro(&item.mac, self);
    }

    fn visit_impl_item_macro(&mut self, item: &'ast syn::ImplItemMacro) {
        self.put(&item.mac, Place::ImplItem, item.semi_token.as_ref());
        in_macro(&item.mac, self);
    }

    fn visit_trait_item_macro(&mut self, item: &'ast syn::TraitItemMacro) {
        self.put(&item.mac, Place::ImplItem, item.semi_token.as_ref());
        in_macro(&item.mac, self);
    }

    fn visit_stmt_macro(&mut self, item: &'ast syn::StmtMacro) {
        self.put(&item.mac, Place::Statement, item.semi_token.as_ref());
        in_macro(&item.mac, self);
    }

    fn visit_pat(&mut self, pat: &'ast syn::Pat) {
        if let syn::Pat::Macro(call) = pat {
            self.put(&call.mac, Place::Pattern, None);
        }
        visit::visit_pat(self, pat);
    }

    fn visit_type_macro(&mut self, item: &'ast syn::TypeMacro) {
        self.put(&item.mac, Place::Type, None);
        in_macro(&item.mac, self);
    }
}

/// Every `macro_rules!`, and the block it is in.
#[derive(Default)]
pub struct Definitions<'ast> {
    blocks: Vec<Range<usize>>,
    pub found: Vec<(&'ast syn::ItemMacro, Option<Range<usize>>)>,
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
pub fn whole(item: &syn::ItemMacro) -> Range<usize> {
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
    for rule in all.split(|tree| tree.is(";")) {
        let (pattern, body) = match rule {
            [] => continue,
            [pattern, arrow, body] if arrow.is("=>") => (pattern, body),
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
    let operator = |tree: &Tree| match &tree.kind {
        TreeKind::Punct(punct) if matches!(punct.as_str(), "*" | "+" | "?") => punct.chars().next(),
        _ => None,
    };
    for count in 0..=1 {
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
        if all[at].is("$") {
            match all.get(at + 1).map(|tree| &tree.kind) {
                Some(TreeKind::Group(Delimiter::Parenthesis, inner)) => {
                    let (separator, operator, used) = repeat_end(&all[at + 2..])?;
                    out.push(Pattern::Repeat(pattern_of(inner)?, separator, operator));
                    at += 2 + used;
                    continue;
                }
                Some(TreeKind::Ident(name)) if all.get(at + 2).is_some_and(|t| t.is(":")) => {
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
        if all[at].is("$") {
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
                TreeKind::Punct(word) | TreeKind::Literal(word) => Body::Other(word.clone()),
                TreeKind::Piece(..) => return Err("its body was not understood".to_string()),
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
    Many(Rc<Vec<Bound>>),
}

#[derive(Debug, Clone)]
struct Fragment {
    text: Rc<str>,
    kind: Rc<str>,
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
            let taken = &args[..used];
            let found = match taken {
                // The same piece again; a `tt` stays what it was.
                [Tree {
                    kind: TreeKind::Piece(own, inner),
                    ..
                }] if kind != "tt" => Fragment {
                    text: written(text, inner).into(),
                    kind: own.as_str().into(),
                    loose: loose_text(own, &written(text, inner)),
                },
                _ => Fragment {
                    text: written(text, taken).into(),
                    kind: kind.as_str().into(),
                    loose,
                },
            };
            bindings.insert(name.clone(), Bound::One(found));
            sequence(text, after, &args[used..], bindings)
        }
        Pattern::Repeat(inner, separator, operator) => {
            let mut rounds: Vec<Bindings> = Vec::new();
            let mut rest = args;
            // Where each count of rounds ends.
            let mut ends = vec![args];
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
                        ends.push(left);
                        rest = left;
                    }
                    _ => break,
                }
            }
            if *operator == '+' && rounds.is_empty() {
                return None;
            }
            // The last rounds go back when what follows does not match.
            let least = usize::from(*operator == '+');
            for count in (least..ends.len()).rev() {
                let mut tried = bindings.clone();
                for name in names(inner) {
                    let all = (rounds[..count].iter())
                        .filter_map(|round| round.get(&name).cloned())
                        .collect();
                    tried.insert(name, Bound::Many(Rc::new(all)));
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
    if let TreeKind::Piece(given, _) = &first.kind {
        let fits = match kind {
            "tt" => return Some((1, false)),
            "expr" | "expr_2021" => {
                matches!(
                    given.as_str(),
                    "expr" | "expr_2021" | "literal" | "path" | "block"
                )
            }
            "ty" => matches!(given.as_str(), "ty" | "path"),
            "pat" | "pat_param" => matches!(given.as_str(), "pat" | "pat_param" | "literal"),
            _ if given == kind => return Some((1, false)),
            _ => false,
        };
        if !fits {
            return None;
        }
    }
    match kind {
        "ident" => {
            // `r#name` is one; `_` is not.
            return first.word().filter(|word| *word != "_").map(|_| (1, false));
        }
        "tt" => {
            return Some((1 + usize::from(first.is("'")), false));
        }
        "literal" => {
            let minus = usize::from(first.is("-"));
            let found = args.get(minus)?;
            let literal = match &found.kind {
                TreeKind::Literal(_) => true,
                TreeKind::Ident(word) => minus == 0 && (word == "true" || word == "false"),
                _ => false,
            };
            return literal.then_some((minus + 1, minus == 1));
        }
        "lifetime" => {
            return (first.is("'") && args.get(1)?.word().is_some()).then_some((2, false));
        }
        "block" => {
            return matches!(first.kind, TreeKind::Group(Delimiter::Brace, _))
                .then_some((1, false));
        }
        _ => {}
    }
    // A fragment ends before one of these, or later when they are in it.
    let item = kind == "item";
    let ends = (args.iter().enumerate()).filter_map(|(at, tree)| match &tree.kind {
        TreeKind::Group(Delimiter::Brace, _) if item => Some(at + 1),
        TreeKind::Punct(end) if item && end == ";" => Some(at + 1),
        TreeKind::Punct(end) if !item && matches!(end.as_str(), "," | ";" | "=>") => Some(at),
        _ => None,
    });
    let mut skip = 0;
    for (count, end) in ends.chain([args.len()]).enumerate() {
        // Twice as far each time, so that a long list is not read too often.
        if end == 0 || count < skip && end < args.len() {
            continue;
        }
        skip = (count + 1) * 2 - 1;
        if let Some((rest, loose)) = parsed(kind, &written(text, &args[..end])) {
            return Some((end.checked_sub(rest)?, loose));
        }
    }
    None
}

/// How many trees are left after a fragment at the start of `source`, and
/// whether it needs parentheses beside an operator.
fn parsed(kind: &str, source: &str) -> Option<(usize, bool)> {
    let parser = |input: ParseStream<'_>| -> syn::Result<(usize, bool)> {
        let loose = match kind {
            "expr" | "expr_2021" => loose(&input.parse()?),
            "ty" => input.parse::<syn::Type>().map(|_| false)?,
            "path" => input.parse::<syn::Path>().map(|_| false)?,
            "pat" => {
                let pat = syn::Pat::parse_multi_with_leading_vert(input)?;
                matches!(pat, syn::Pat::Or(_))
            }
            "pat_param" => syn::Pat::parse_single(input).map(|_| false)?,
            "item" => input.parse::<syn::Item>().map(|_| false)?,
            "meta" => input.parse::<syn::Meta>().map(|_| false)?,
            "vis" => input.parse::<syn::Visibility>().map(|_| false)?,
            // `stmt`, and what Rust adds later.
            _ => return Err(input.error("no such kind")),
        };
        Ok((trees(input.parse::<TokenStream>()?).len(), loose))
    };
    parser.parse_str(source).ok()
}

/// The same of a whole fragment.
fn loose_text(kind: &str, text: &str) -> bool {
    kind == "literal" && text.starts_with('-') || parsed(kind, text).is_some_and(|(_, loose)| loose)
}

pub fn loose(expr: &syn::Expr) -> bool {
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
#[allow(clippy::too_many_arguments)]
fn expansion(
    found: &Macro,
    krate: String,
    file: &Path,
    origins: &Origins,
    text: &str,
    call: &Call<'_>,
    room: usize,
) -> Result<String, String> {
    let rules = found.rules.as_ref().map_err(Clone::clone)?;
    let (rule, bindings) = rules
        .iter()
        .find_map(|rule| Some((rule, matches(text, &rule.pattern, &call.args)?)))
        .ok_or("no rule of it matches this call")?;
    let mut writer = Writer {
        out: String::new(),
        room,
        krate,
        strings: Vec::new(),
        loose: Vec::new(),
        inside: false,
    };
    writer.parts(&rule.body, &bindings)?;
    let out = writer.whole();
    let strings = writer.strings;
    // A name that the body takes from around the macro.
    let others = |name: &str| {
        call.hidden.iter().any(|(own, at)| {
            // One bound before a macro in the same function is the macro's too.
            let known =
                found.scope.is_some() && found.file == file && origins.of(*at) < found.at.start;
            own == name && !known
        })
    };
    let outside = match call.place {
        // A `let` it writes can be seen after the call.
        Place::Statement => [&text[..call.at.start], &text[call.at.end..]].concat(),
        _ => String::new(),
    };
    let written = hygiene(&out, call, text, &outside, &strings, &others)?;
    let written = written.trim();
    let new = match call.place {
        Place::Item | Place::ImplItem | Place::Statement | Place::Type => written.to_string(),
        Place::Pattern => format!("({written})"),
        Place::Expr => {
            let expr = syn::parse_str::<syn::Expr>(written)
                .map_err(|why| format!("what it writes is not one expression ({why})"))?;
            let (before, after) = (&text[..call.at.start], &text[call.at.end..]);
            if loose(&expr) && !alone(before, written, after) {
                format!("({written})")
            } else {
                written.to_string()
            }
        }
    };
    Ok(new)
}

/// Whether nothing beside an expression could take a part of it.
fn alone(before: &str, text: &str, after: &str) -> bool {
    let (before, after) = (before.trim_end(), after.trim_start());
    let start = before.is_empty() || before.ends_with(['{', ';']);
    if start {
        // `{ a } - b` would be a statement and another.
        let block = syn::parse_str::<syn::Block>(&format!("{{ {text} }}"));
        if !block.is_ok_and(|block| block.stmts.len() == 1) {
            return false;
        }
    }
    let assigned = before.ends_with('=')
        && !["==", "!=", "<=", ">=", "..="]
            .iter()
            .any(|end| before.ends_with(end));
    let opened = start || before.ends_with(['(', '[', ',']) || before.ends_with("=>") || assigned;
    opened && (after.is_empty() || after.starts_with([')', ']', ',', ';', '}']))
}

struct Writer {
    out: String,
    /// How long `out` may get.
    room: usize,
    krate: String,
    /// The string literals of the body, which may name its locals.
    strings: Vec<String>,
    /// Where in `out` the expressions are that may need parentheses.
    loose: Vec<Range<usize>>,
    /// Whether this is in the arguments of a macro.
    inside: bool,
}

impl Writer {
    /// All that was written, with the parentheses that it needs.
    fn whole(&mut self) -> String {
        let mut out = String::with_capacity(self.out.len());
        let mut done = 0;
        for at in &self.loose {
            let (before, text) = (&self.out[..at.start], &self.out[at.clone()]);
            out.push_str(&self.out[done..at.start]);
            if alone(before, text, &self.out[at.end..]) {
                out.push_str(text);
            } else {
                let _ = write!(out, "({text})");
            }
            done = at.end;
        }
        out.push_str(&self.out[done..]);
        out
    }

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
                        let plain = ["ident", "tt", "lifetime", "vis"];
                        if self.inside && !plain.contains(&&*fragment.kind) {
                            self.put(&format!("{PIECE}{}!({})", fragment.kind, fragment.text))?;
                        } else {
                            let start = self.out.len();
                            self.put(&fragment.text)?;
                            if fragment.loose {
                                self.loose.push(start..self.out.len());
                            }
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
                        let own = (used.iter())
                            .filter_map(|name| {
                                let bound = match bindings.get(name)? {
                                    Bound::Many(all) => &all[round],
                                    one @ Bound::One(_) => one,
                                };
                                Some((name.clone(), bound.clone()))
                            })
                            .collect();
                        self.parts(inner, &own)?;
                    }
                }
                Body::Group(delimiter, inner) => {
                    let (open, close) = delimiters(*delimiter);
                    self.put(open)?;
                    let bang = matches!(at.checked_sub(1).map(|at| &parts[at].body),
                        Some(Body::Other(text)) if text == "!");
                    let named = matches!(
                        at.checked_sub(2).map(|at| &parts[at].body),
                        Some(Body::Word(_) | Body::Name(_))
                    );
                    let outer = self.inside;
                    self.inside |= bang && named;
                    self.parts(inner, bindings)?;
                    self.inside = outer;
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
                        self.put(&captures(text))?;
                    } else {
                        self.put(text)?;
                    }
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

/// What the marked names of a macro's text are.
#[derive(Default)]
struct Locals {
    /// Those that a pattern or a label binds.
    bound: BTreeSet<String>,
    labels: BTreeSet<String>,
    /// Names of values that something else binds.
    free: BTreeSet<String>,
    /// Where a name is a member or an item, so it stays.
    keep: HashSet<usize>,
    /// Where a name is a field and a value in one.
    short: HashSet<usize>,
    /// Such fields with a `ref` or `mut`.
    fixed: BTreeSet<String>,
    /// Whether it has an `html!` whose names were not understood.
    unread: bool,
}

fn unmarked(name: &syn::Ident) -> Option<String> {
    name.to_string().strip_suffix(MARK).map(str::to_string)
}

impl Locals {
    fn keep(&mut self, name: &syn::Ident) {
        self.keep.insert(range(name).start);
    }
}

impl<'ast> Visit<'ast> for Locals {
    fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
        self.bound.extend(unmarked(&pat.ident));
        visit::visit_pat_ident(self, pat);
    }

    fn visit_label(&mut self, label: &'ast syn::Label) {
        self.labels.extend(unmarked(&label.name.ident));
    }

    fn visit_field_pat(&mut self, field: &'ast syn::FieldPat) {
        if let syn::Member::Named(name) = &field.member {
            match &*field.pat {
                _ if field.colon_token.is_some() => self.keep(name),
                syn::Pat::Ident(pat) if pat.by_ref.is_some() || pat.mutability.is_some() => {
                    self.fixed.extend(unmarked(name));
                }
                _ => {
                    self.short.insert(range(name).start);
                }
            }
        }
        visit::visit_field_pat(self, field);
    }

    fn visit_field_value(&mut self, field: &'ast syn::FieldValue) {
        if let syn::Member::Named(name) = &field.member {
            if field.colon_token.is_some() {
                self.keep(name);
            } else {
                self.short.insert(range(name).start);
            }
        }
        visit::visit_field_value(self, field);
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        if let Some(name) = &field.ident {
            self.keep(name);
        }
        visit::visit_field(self, field);
    }

    fn visit_expr_field(&mut self, field: &'ast syn::ExprField) {
        if let syn::Member::Named(name) = &field.member {
            self.keep(name);
        }
        visit::visit_expr_field(self, field);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.keep(&call.method);
        visit::visit_expr_method_call(self, call);
    }

    fn visit_signature(&mut self, of: &'ast syn::Signature) {
        self.keep(&of.ident);
        visit::visit_signature(self, of);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        if let (Some(name), None) = (path.path.get_ident(), &path.qself) {
            self.free.extend(unmarked(name));
        } else {
            self.visit_path(&path.path);
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        for part in &path.segments {
            self.keep(&part.ident);
        }
        visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        self.visit_path(&call.path);
        if !is_html(call) {
            return in_macro(call, self);
        }
        match maud::visit_html(call, self) {
            Some(words) => words.iter().for_each(|word| self.keep(word)),
            None => self.unread = true,
        }
    }
}

fn is_html(call: &syn::Macro) -> bool {
    (call.path.segments.last())
        .is_some_and(|last| last.ident.to_string().trim_end_matches(MARK) == maud::HTML)
}

/// Visit what is in the call of a macro, as far as it is expressions,
/// a pattern or statements.
fn in_macro(call: &syn::Macro, visitor: &mut impl for<'a> Visit<'a>) {
    if is_html(call) && maud::visit_html(call, visitor).is_some() {
        return;
    }
    let parse = |input: ParseStream<'_>| {
        let list = Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated(input)?;
        Ok(list.into_iter().collect::<Vec<_>>())
    };
    if let Ok(list) = call.parse_body_with(parse) {
        for one in &list {
            visitor.visit_expr(one);
        }
        return;
    }
    if let Ok(list) = call.parse_body_with(syn::Block::parse_within) {
        for one in &list {
            visitor.visit_stmt(one);
        }
        return;
    }
    let parse = |input: ParseStream<'_>| {
        let value: syn::Expr = input.parse()?;
        input.parse::<syn::Token![,]>()?;
        let pat = syn::Pat::parse_multi_with_leading_vert(input)?;
        let guard = match input.parse::<Option<syn::Token![if]>>()? {
            Some(_) => Some(input.parse::<syn::Expr>()?),
            None => None,
        };
        input.parse::<Option<syn::Token![,]>>()?;
        Ok((value, pat, guard))
    };
    if let Ok((value, pat, guard)) = call.parse_body_with(parse) {
        visitor.visit_expr(&value);
        visitor.visit_pat(&pat);
        if let Some(guard) = &guard {
            visitor.visit_expr(guard);
        }
    }
}

/// A string literal with a mark after each name that `{name}` shows.
fn captures(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('{') {
        let (before, after) = rest.split_at(at + 1);
        out.push_str(before);
        rest = after;
        if let Some(after) = rest.strip_prefix('{') {
            out.push('{');
            rest = after;
            continue;
        }
        let part = |c: char| c.is_alphanumeric() || c == '_';
        let end = rest.find(|c| !part(c)).unwrap_or(rest.len());
        let (name, after) = rest.split_at(end);
        out.push_str(name);
        let local = name.starts_with(|c: char| c.is_lowercase() || c == '_');
        if local && after.starts_with([':', '}']) {
            out.push_str(MARK);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Whether a string literal has `{name}` in it.
fn shown(text: &str, name: &str) -> bool {
    let text = text.replace("{{", "");
    (text.match_indices(&format!("{{{name}")))
        .any(|(at, found)| text[at + found.len()..].starts_with([':', '}']))
}

/// Take the marks off. A local of the macro's that has the name of something
/// of the caller's gets a new one, as Rust keeps the two apart.
/// `others` says which names are locals of the caller that the macro cannot see.
fn hygiene(
    marked: &str,
    call: &Call<'_>,
    text: &str,
    outside: &str,
    strings: &[String],
    others: &dyn Fn(&str) -> bool,
) -> Result<String, String> {
    let mut locals = Locals::default();
    let (head, tail) = match call.place {
        Place::Statement | Place::Expr => ("{ ", " }"),
        Place::ImplItem => ("impl X { ", " }"),
        _ => ("", ""),
    };
    let source = format!("{head}{marked}{tail}");
    let read = match call.place {
        Place::Statement | Place::Expr => syn::parse_str::<syn::Block>(&source)
            .map(|block| locals.visit_block(&block))
            .is_ok(),
        Place::Item | Place::ImplItem => syn::parse_str::<syn::File>(&source)
            .map(|file| locals.visit_file(&file))
            .is_ok(),
        _ => true,
    };
    if !read && (marked.contains("let ") || marked.contains('|')) {
        return Err("what it writes does not parse on its own".to_string());
    }
    let free = locals
        .free
        .iter()
        .filter(|name| !locals.bound.contains(*name));
    let hidden = call.hidden.iter().map(|(name, _)| name);
    let told = hidden.filter(|name| {
        !locals.bound.contains(*name) && strings.iter().any(|text| shown(text, name))
    });
    if let Some(name) = free.chain(told).find(|name| others(name)) {
        return Err(format!(
            "its `{name}` is not the caller's local of that name"
        ));
    }
    let given = &text[call.at.clone()];
    let taken = |name: &str| word_in(given, name) || word_in(outside, name);
    let fresh = |name: &str| {
        let mut count = 2;
        loop {
            let new = format!("{name}_{count}");
            if !taken(&new) && !word_in(marked, &new) && !marked.contains(&format!("{new}{MARK}")) {
                return new;
            }
            count += 1;
        }
    };
    let mut new = HashMap::new();
    for name in locals.bound.iter().filter(|name| taken(name)) {
        if locals.fixed.contains(name) {
            return Err(format!(
                "its field pattern `{name}` hides a name of the caller"
            ));
        }
        if (strings.iter()).any(|text| text.contains(&format!("{name}$"))) {
            return Err(format!(
                "its text names `{name}`, which the caller also has"
            ));
        }
        new.insert(name.as_str(), fresh(name));
    }
    if locals.unread && !new.is_empty() {
        return Err("a name in its `html!` is text or a local".to_string());
    }
    let labels: HashMap<&str, String> = (locals.labels.iter())
        .filter(|name| given.contains(&format!("'{name}")))
        .map(|name| (name.as_str(), fresh(name)))
        .collect();
    let mut out = String::with_capacity(marked.len());
    let mut done = 0;
    for (at, _) in marked.match_indices(MARK) {
        let before = &marked[done..at];
        let start = before
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map_or(done, |last| {
                done + last + before[last..].chars().next().map_or(1, char::len_utf8)
            });
        let name = &marked[start..at];
        let place = start + head.len();
        out.push_str(&marked[done..start]);
        done = at + MARK.len();
        // A field or method of that name keeps it; `..` is a range.
        let member = marked[..start].ends_with('.') && !marked[..start].ends_with("..");
        if marked[..start].ends_with('\'') {
            out.push_str(labels.get(name).map_or(name, String::as_str));
        } else if let Some(new) = new
            .get(name)
            .filter(|_| !member && !locals.keep.contains(&place))
        {
            if locals.short.contains(&place) {
                let _ = write!(out, "{name}: ");
            }
            out.push_str(new);
        } else {
            out.push_str(name);
        }
    }
    out.push_str(&marked[done..]);
    Ok(out)
}

/// Whether `word` is in `text`, not as a part of a longer one.
pub fn word_in(text: &str, word: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(word)
        .any(|(at, _)| !text[..at].ends_with(part) && !text[at + word.len()..].starts_with(part))
}

// ---- after the calls -------------------------------------------------------

/// The `use` items of `text` without what `gone` says of the first and the last
/// part of a path; the last is `*` for a glob, and `a as b` for a new name.
pub fn imports(text: &str, gone: &dyn Fn(&str, &str) -> bool) -> Spans {
    imports_at(text, &|path, name| {
        gone(path.first().map_or("", String::as_str), name)
    })
}

/// [`imports`] with the whole path before the name.
pub fn imports_at(text: &str, gone: &dyn Fn(&[String], &str) -> bool) -> Spans {
    struct Uses<'a> {
        text: &'a str,
        gone: &'a dyn Fn(&[String], &str) -> bool,
        spans: Spans,
    }
    impl Uses<'_> {
        /// What stays of `tree`, and whether that is all of it.
        fn kept(&self, at: &[String], tree: &syn::UseTree) -> (Option<String>, bool) {
            let whole = self.text[crate::rules::range(tree)].to_string();
            match tree {
                syn::UseTree::Name(name) if (self.gone)(at, &name.ident.to_string()) => {
                    (None, false)
                }
                syn::UseTree::Rename(name)
                    if (self.gone)(at, &format!("{} as {}", name.ident, name.rename)) =>
                {
                    (None, false)
                }
                syn::UseTree::Glob(_) if (self.gone)(at, "*") => (None, false),
                syn::UseTree::Path(path) => {
                    let at = [at, &[path.ident.to_string()]].concat();
                    let (kept, all) = self.kept(&at, &path.tree);
                    let start = crate::rules::range(tree).start;
                    let head = &self.text[start..crate::rules::range(&*path.tree).start];
                    (kept.map(|kept| format!("{head}{kept}")), all)
                }
                syn::UseTree::Group(group) => {
                    let parts: Vec<_> =
                        group.items.iter().map(|item| self.kept(at, item)).collect();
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
            match self.kept(&[], &item.tree) {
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

/// The fragments that were given on, as plain text again.
fn pieces(all: &[Tree], text: &str, out: &mut Spans) {
    for (at, tree) in all.iter().enumerate() {
        match &tree.kind {
            TreeKind::Piece(kind, inner) => {
                let source = written(text, inner);
                let (before, after) = (&text[..tree.at.start], &text[tree.at.end..]);
                let bare = !loose_text(kind, &source) || alone(before, &source, after);
                let source = if bare { source } else { format!("({source})") };
                out.push((tree.at.clone(), source));
            }
            TreeKind::Group(_, inner) if !tree.is_doc(text) => {
                let own = match inner.as_slice() {
                    [Tree {
                        kind: TreeKind::Piece(_, inner),
                        ..
                    }] => Some(inner),
                    _ => None,
                };
                if let ([.., name, bang], Some(inner)) = (&all[..at], own) {
                    if bang.is("!") && name.word() == Some("stringify") {
                        let source = tokens(text, inner);
                        let literal = proc_macro2::Literal::string(&source).to_string();
                        out.push((name.at.start..tree.at.end, literal));
                        continue;
                    }
                }
                pieces(inner, text, out);
            }
            _ => {}
        }
    }
}

/// `text` as `stringify!` gives it.
pub fn stringified(text: &str) -> String {
    tokens(text, &all_trees(text))
}

/// `trees` as Rust shows tokens: at most one space, and no comments.
fn tokens(text: &str, trees: &[Tree]) -> String {
    let mut out = String::new();
    let mut last: Option<&Tree> = None;
    for tree in trees {
        if last.is_some_and(|last| tree.at.start > last.at.end && apart(last, tree)) {
            out.push(' ');
        }
        last = Some(tree);
        match &tree.kind {
            TreeKind::Group(delimiter, inner) if !tree.is_doc(text) => {
                let (open, close) = delimiters(*delimiter);
                let braces = *delimiter == Delimiter::Brace && !inner.is_empty();
                let space = if braces { " " } else { "" };
                let inner = tokens(text, inner);
                let _ = write!(out, "{open}{space}{inner}{space}{close}");
            }
            _ => out.push_str(&text[tree.at.clone()]),
        }
    }
    out
}

/// Whether Rust shows a space that is between two tokens.
fn apart(a: &Tree, b: &Tree) -> bool {
    let punct = |tree: &Tree| matches!(tree.kind, TreeKind::Punct(_));
    let called = matches!(b.kind, TreeKind::Group(Delimiter::Parenthesis, _));
    let name = |word: &str| {
        matches!(word, "fn" | "Self" | "pub") || syn::parse_str::<syn::Ident>(word).is_ok()
    };
    !(a.is(".") && !punct(b)
        || !punct(a) && (b.is(",") || b.is(";") || b.is("."))
        || called && a.word().is_some_and(name)
        || a.is("#") && matches!(b.kind, TreeKind::Group(Delimiter::Bracket, _)))
}

/// Rewrites of what only makes sense in a macro's body: `concat!` and
/// `stringify!`, `[..].len()` of literals, and `#[doc = ".."]`.
fn folded(text: &str) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    fold(&all_trees(text), text, &mut out);
    out
}

fn fold(all: &[Tree], text: &str, out: &mut Vec<(Range<usize>, String)>) {
    let mut at = 0;
    while at < all.len() {
        let rest = &all[at..];
        if let [name, bang, group, ..] = rest {
            if let (Some(word), true, TreeKind::Group(_, inner)) =
                (name.word(), bang.is("!"), &group.kind)
            {
                let made = match word {
                    "concat" => literals(inner),
                    "stringify" => Some(tokens(text, inner)),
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
        // `<[()]>::len(&[(), ()])`, the count of a repetition.
        if let [open, unit, close, colons, name, call, ..] = rest {
            let units = match (&unit.kind, &call.kind) {
                (
                    TreeKind::Group(Delimiter::Bracket, unit),
                    TreeKind::Group(Delimiter::Parenthesis, given),
                ) if unit.len() == 1 && is_unit(&unit[0]) => match given.as_slice() {
                    [and, Tree {
                        kind: TreeKind::Group(Delimiter::Bracket, list),
                        ..
                    }] if and.is("&") => units(list),
                    _ => None,
                },
                _ => None,
            };
            let shaped = open.is("<") && close.is(">") && colons.is("::");
            if let (true, Some("len"), Some(count)) = (shaped, name.word(), units) {
                out.push((open.at.start..call.at.end, count.to_string()));
                at += 6;
                continue;
            }
        }
        // `["a", "b"].len()` as an array's length.
        if let [list, dot, name, call, ..] = rest {
            if let (TreeKind::Group(Delimiter::Bracket, items), true, Some("len")) =
                (&list.kind, dot.is("."), name.word())
            {
                let plain = items.iter().enumerate().all(|(at, item)| {
                    if at % 2 == 0 {
                        matches!(item.kind, TreeKind::Literal(_))
                    } else {
                        item.is(",")
                    }
                });
                let empty = matches!(&call.kind, TreeKind::Group(Delimiter::Parenthesis, inner)
                    if inner.is_empty());
                // `names[0].len()` is of an element.
                let index = match at.checked_sub(1).map(|at| &all[at].kind) {
                    None => false,
                    Some(TreeKind::Punct(before)) => before == "?",
                    Some(TreeKind::Ident(word)) => !matches!(
                        word.as_str(),
                        "return" | "in" | "else" | "break" | "match" | "if"
                    ),
                    Some(_) => true,
                };
                if plain && empty && !index && !items.is_empty() {
                    let count = items.len().div_ceil(2);
                    out.push((list.at.start..call.at.end, count.to_string()));
                    at += 4;
                    continue;
                }
            }
        }
        if let [hash, attribute, ..] = rest {
            if let (true, TreeKind::Group(Delimiter::Bracket, inner), false) =
                (hash.is("#"), &attribute.kind, attribute.is_doc(text))
            {
                if let [doc, equals, value] = inner.as_slice() {
                    if let (Some("doc"), true, TreeKind::Literal(value)) =
                        (doc.word(), equals.is("="), &value.kind)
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

fn is_unit(tree: &Tree) -> bool {
    matches!(&tree.kind, TreeKind::Group(Delimiter::Parenthesis, inner) if inner.is_empty())
}

/// How many `()` are in a list of them.
fn units(list: &[Tree]) -> Option<usize> {
    let whole = (list.iter().enumerate()).all(|(at, tree)| {
        if at % 2 == 0 {
            is_unit(tree)
        } else {
            tree.is(",")
        }
    });
    whole.then_some(list.len().div_ceil(2))
}

/// The text `concat!` makes of `args`, when all are literals.
fn literals(args: &[Tree]) -> Option<String> {
    let mut out = String::new();
    for part in args.split(|tree| tree.is(",")) {
        let (minus, literal) = match part {
            [] => continue,
            [one] => (false, one),
            [minus, one] if minus.is("-") => (true, one),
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
        macros
            .scopes
            .walk(file, &[(file, text)].into_iter().collect());
        let mut findings = Vec::new();
        let expanded = (macros.file(0, file, text, &mut findings)).unwrap_or_else(|| Expanded {
            text: text.to_string(),
            lines: (1..=text.lines().count()).collect(),
            html: 0,
        });
        syn::parse_file(&expanded.text).expect("Rust");
        (
            expanded,
            findings.into_iter().map(|found| found.text).collect(),
        )
    }

    /// `shared` as `roots` have it, the first of them the library `app`.
    fn shared(shared: (&str, &str), roots: &[(&str, &str)]) -> Option<String> {
        let texts = roots.iter().chain([&shared]);
        let texts: Vec<_> = texts
            .map(|(file, text)| (Path::new(*file), *text))
            .collect();
        let mut macros = Macros::default();
        for (file, text) in &texts {
            macros.collect(0, "app", file, text);
        }
        let known = texts.iter().copied().collect();
        for (at, (root, _)) in roots.iter().enumerate() {
            let number = macros.scopes.walk(Path::new(root), &known);
            if at == 0 {
                macros.libs.insert(number);
            }
        }
        let mut findings = Vec::new();
        let new = macros.file(0, Path::new(shared.0), shared.1, &mut findings);
        if let [one] = findings.as_slice() {
            assert!(one.text.ends_with(super::DIFFERS), "{}", one.text);
            return None;
        }
        assert!(findings.is_empty(), "{findings:?}");
        Some(new.expect("a call").text.trim().to_string())
    }

    #[test]
    fn a_file_of_several_crates_has_the_macro_of_each() {
        const CALL: &str = "fn c() -> i32 { m!() }";
        let two = |text: &str, lib: &str, a: &str, b: &str| {
            let roots = [("src/lib.rs", lib), ("tests/a.rs", a), ("tests/b.rs", b)];
            shared(("tests/common/mod.rs", text), &roots)
        };
        let one = "macro_rules! m { () => { 1 }; }\nmod common;\n";
        let again = "// Same.\nmacro_rules! m { () => { 1 }; }\nmod common;\n";
        let other = "macro_rules! m { () => { 2 }; }\nmod common;\n";
        let none = "#[macro_use]\nextern crate log;\nmod common;\n";
        let wanted = Some("fn c() -> i32 { 1 }".to_string());
        assert_eq!(two(CALL, "", one, one), wanted);
        assert_eq!(two(CALL, "", one, again), wanted);
        assert_eq!(two(CALL, "", one, other), None);
        assert_eq!(two(CALL, "", one, none), None);
        assert_eq!(two(CALL, "", none, one), None);
        // An exported one is not the other crate's either, unless it takes it.
        let exported = format!("#[macro_export]\n{one}");
        assert_eq!(two(CALL, "", &exported, none), None);
        let taken = "#[macro_use]\nextern crate app;\nmod common;\n";
        let lib = "#[macro_export]\nmacro_rules! m { () => { 1 }; }\n";
        assert_eq!(two(CALL, lib, one, taken), wanted);
        assert_eq!(two(CALL, lib, other, taken), None);
        // Rust's own, in one of them.
        let own = exported.replace(" m ", " line ");
        assert_eq!(
            two("fn c() -> i32 { line!() }", "", &own, "mod common;\n"),
            None
        );
        // By the root of each.
        let late = "mod common;\n#[macro_export]\nmacro_rules! m { () => { 1 }; }\n";
        let (import, path) = (
            "use crate::m;\nfn c() -> i32 { m!() }",
            "fn c() -> i32 { crate::m!() }",
        );
        for text in [import, path] {
            let used = "mod common;\npub(crate) use log::m;\n";
            assert_eq!(two(text, "", late, used), None, "{text}");
            assert_eq!(two(text, "", used, late), None, "{text}");
            assert_eq!(two(text, "", late, &late.replace('1', "2")), None, "{text}");
            assert!(two(text, "", late, late).is_some(), "{text}");
        }
    }

    #[test]
    fn a_file_is_found_wherever_a_path_leads() {
        const CALL: &str = "pub fn c() -> i32 { m!() }";
        let wanted = Some("pub fn c() -> i32 { 1 }".to_string());
        let one = "macro_rules! m { () => { 1 }; }\nmod shared;\n";
        for (place, tool) in [
            ("src/bin/tool.rs", "#[path = \"../shared.rs\"]\nmod shared;"),
            (
                "src/tool.rs",
                "mod x { #[path = \"../shared.rs\"] mod shared; }",
            ),
            ("src/tool.rs", "#[path = \".\"] mod x { mod shared; }"),
            (
                "src/tool.rs",
                "#[cfg_attr(unix, path = \"./shared.rs\")] mod x;",
            ),
        ] {
            let with = |value: u8| format!("macro_rules! m {{ () => {{ {value} }}; }}\n{tool}\n");
            let get = |tool: &str| {
                shared(
                    ("src/shared.rs", CALL),
                    &[("src/main.rs", one), (place, tool)],
                )
            };
            assert_eq!(get(&with(1)), wanted, "{tool}");
            assert_eq!(get(&with(2)), None, "{tool}");
        }
        // Twice in one crate.
        let twice = |value: u8| {
            let again = "#[path = \"shared.rs\"] mod two;";
            let text = format!("{one}macro_rules! m {{ () => {{ {value} }}; }}\n{again}\n");
            shared(("src/shared.rs", CALL), &[("src/lib.rs", &text)])
        };
        assert_eq!(twice(1), wanted);
        assert_eq!(twice(2), None);
    }

    #[test]
    fn a_module_of_that_name_may_be_another_in_each_crate() {
        let call = "use crate::inner;\nfn c() -> i32 { inner::m!() }";
        let inner = "macro_rules! m { () => { 1 }; }\npub(crate) use m;\n";
        let a = "mod common;\n#[path = \"x/inner.rs\"]\nmod inner;\n";
        let get = |b: &str| {
            let roots = [
                ("tests/a.rs", a),
                ("tests/b.rs", b),
                ("tests/x/inner.rs", inner),
            ];
            shared(("tests/common/mod.rs", call), &roots)
        };
        let own = "mod common;\nmod inner {\n    macro_rules! m { () => { 2 }; }\n    pub(crate) use m;\n}\n";
        assert_eq!(get(own), None);
        assert!(get(a).is_some_and(|text| text.ends_with("fn c() -> i32 { 1 }")));
    }

    #[test]
    fn many_crates_may_share_a_file() {
        let names: Vec<String> = (0..200).map(|at| format!("tests/t{at}.rs")).collect();
        let root = "macro_rules! m { () => { 1 }; }\nmod common;\n";
        let mut roots: Vec<_> = names.iter().map(|name| (name.as_str(), root)).collect();
        let call = ("tests/common/mod.rs", "fn c() -> i32 { m!() }");
        assert_eq!(
            shared(call, &roots),
            Some("fn c() -> i32 { 1 }".to_string())
        );
        let last = root.replace('1', "2");
        roots[199].1 = &last;
        assert_eq!(shared(call, &roots), None);
    }

    #[test]
    fn dollar_crate_is_one_crate_in_a_shared_file() {
        let lib = |body: &str| {
            format!("#[macro_export]\nmacro_rules! m {{ () => {{ {body} }}; }}\nmod shared;\n")
        };
        let main = "#[macro_use]\nextern crate app;\nmod shared;\n";
        let get = |body: &str| {
            let roots = [("src/lib.rs", lib(body)), ("src/main.rs", main.to_string())];
            let roots = roots.each_ref().map(|(file, text)| (*file, text.as_str()));
            shared(("src/shared.rs", "fn c() -> i32 { m!() }"), &roots)
        };
        assert_eq!(get("1"), Some("fn c() -> i32 { 1 }".to_string()));
        assert_eq!(get("$crate::f()"), None);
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
        same(
            "macro_rules! put { ($e:expr) => { let n = $e; println!(\"{n} {{n}} {n:?}\"); }; }
             fn f(n: i32) { put!(1); show(n) }",
            "fn f(n: i32) { let n_2 = 1; println!(\"{n_2} {{n}} {n_2:?}\"); show(n) }",
        );
        let (_, findings) = expand(
            "macro_rules! put { ($e:expr) => { let n = $e; println!(\"{:n$}\", 1); }; }
             fn f(n: i32) { put!(1); show(n) }",
        );
        assert_eq!(findings.len(), 1, "{findings:?}");
    }

    #[test]
    fn a_fragment_stays_one_operand() {
        same(
            "macro_rules! ne { ($a:expr, $b:expr) => {{ let d = $a != $b; d }}; }
             fn f(p: bool, q: bool) -> bool { ne!(true, p || q) }",
            "fn f(p: bool, q: bool) -> bool { { let d = true != (p || q); d } }",
        );
        same(
            "macro_rules! or { ($a:expr, $b:expr) => { $a || $b }; }
             fn f(a: bool, p: bool, q: bool) { let r = a != or!(p, q); }",
            "fn f(a: bool, p: bool, q: bool) { let r = a != (p || q); }",
        );
        same(
            "macro_rules! less { ($($x:expr),*) => { $($x)-* }; }
             fn f() -> i32 { less!(10, 5 - 3, 2) }",
            "fn f() -> i32 { 10 - (5 - 3) - 2 }",
        );
    }

    #[test]
    fn a_fragment_that_is_given_on_is_one_piece() {
        same(
            "macro_rules! inner { (1) => { \"one\" }; ($x:expr) => { \"other\" }; }
             macro_rules! outer { ($e:expr) => { inner!($e) }; }
             fn f() -> (&'static str, &'static str) { (outer!(1), inner!(1)) }",
            "fn f() -> (&'static str, &'static str) { (\"other\", \"one\") }",
        );
        same(
            "macro_rules! kind { ($a:tt $o:tt $b:tt) => { 3 }; ($($t:tt)*) => { 0 }; }
             fn f() -> i32 { kind!(a ^= b) + kind!(a ..= b) + kind!(a <<= b) }",
            "fn f() -> i32 { 3 + 3 + 3 }",
        );
    }

    #[test]
    fn a_macro_is_known_where_rust_knows_it() {
        same(
            "macro_rules! x { () => { 1 }; }
             mod a { macro_rules! x { () => { 2 }; } fn f() -> i32 { x!() } }
             fn g() -> i32 { x!() }",
            "mod a { fn f() -> i32 { 2 } } fn g() -> i32 { 1 }",
        );
        // Rust's own, above the one of the file.
        let (made, _) = expand(
            "fn f(x: u8) -> bool { matches!(x, 1) }
             macro_rules! matches { ($($t:tt)*) => { false }; }",
        );
        assert!(made.text.contains("matches!(x, 1)"), "{}", made.text);
        for text in [
            "#[cfg(a)] macro_rules! m { () => { 1 }; }
             #[cfg(not(a))] macro_rules! m { () => { 2 }; }
             fn f() -> i32 { m!() }",
            // `helper` is the function here, and a local of the caller.
            "macro_rules! m { () => { helper() }; }
             fn helper() -> i32 { 1 }
             fn f() -> i32 { let helper = || 2; m!() }",
        ] {
            let (_, findings) = expand(text);
            assert_eq!(findings.len(), 1, "{findings:?}");
        }
    }

    #[test]
    fn names_of_the_macro_and_its_caller_stay_apart() {
        same(
            "macro_rules! m { ($e:expr) => { println!(\"{}\", { let t = 10; t + $e }) }; }
             fn f(t: i32) { m!(t); }",
            "fn f(t: i32) { println!(\"{}\", { let t_2 = 10; t_2 + t }); }",
        );
        same(
            "macro_rules! m { ($e:expr) => { 'a: loop { $e; break 'a; } }; }
             fn f() { 'a: loop { m!(break 'a); } }",
            "fn f() { 'a: loop { 'a_2: loop { break 'a; break 'a_2; }; } }",
        );
        same(
            "macro_rules! m { ($n:ident, $e:expr) => { fn $n() -> i32 { let rate = || 2; $e + rate() } }; }
             fn rate() -> i32 { 100 }
             m!(go, rate());",
            "fn rate() -> i32 { 100 } fn go() -> i32 { let rate_2 = || 2; rate() + rate_2() }",
        );
        same(
            "macro_rules! m { ($e:expr) => {{ let x = 1; P { x, y: $e }.x }}; }
             fn f(x: i32) -> i32 { m!(x) }",
            "fn f(x: i32) -> i32 { { let x_2 = 1; P { x: x_2, y: x }.x } }",
        );
    }

    #[test]
    fn the_length_of_an_element_is_not_known() {
        same(
            "macro_rules! one { () => { 1 }; }
             fn f(v: &[&str]) -> usize { v[0].len() + one!() }",
            "fn f(v: &[&str]) -> usize { v[0].len() + 1 }",
        );
    }

    #[test]
    fn tokens_are_shown_as_rust_shows_them() {
        for (text, wanted) in [
            ("a   +  b /* c */ - d", "a + b - d"),
            ("f( 1,2 )", "f(1,2)"),
            ("x\n   .y() // twice\n   .z::<A>()", "x.y().z::<A>()"),
            ("S {a: 1}", "S { a: 1 }"),
        ] {
            assert_eq!(super::stringified(text), wanted);
        }
    }

    #[test]
    fn a_long_list_is_read_once() {
        let list: String = (0..300).map(|n| format!("\"k{n}\" => {n}, ")).collect();
        let (made, found) = expand(&format!(
            "macro_rules! l {{ ($($k:expr => $v:expr),* $(,)?) => {{ [$(($k, $v)),*] }}; }}
             fn f() {{ l!({list}); }}"
        ));
        assert!(found.is_empty(), "{found:?}");
        assert!(made.text.contains("(\"k299\" , 299"), "{}", made.text);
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
