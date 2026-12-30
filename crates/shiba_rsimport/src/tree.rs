//! The files a crate root reaches through `mod name;`, and what their tokens
//! name: included files and the crate's own paths.

use std::cell::Cell;
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use proc_macro2::{TokenStream, TokenTree};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use crate::edits::Edits;
use crate::{paths, Finding, Kind};

/// One Rust file and where its shiba module goes, relative to the package.
#[derive(Debug, Clone)]
pub struct Module {
    /// Relative to the source root.
    pub rust: PathBuf,
    /// Relative to the package directory. An inlined module has its parent's.
    pub out: PathBuf,
    pub inline: Option<Inline>,
    /// The names that lead to it from the crate root.
    pub path: Vec<String>,
}

/// R6: shiba drops `mod name;`, and a `#[cfg]` on it, so such a module's text
/// goes into its parent.
#[derive(Debug, Clone, Copy)]
pub struct Inline {
    /// The parent, by its place in the walk.
    pub parent: usize,
    /// Which of the parent's `mod name;` it is.
    pub nth: usize,
}

/// A crate root and the two directories its child modules live in.
pub struct Root {
    pub rust: PathBuf,
    pub out: PathBuf,
    /// Where the output puts the root's child modules.
    pub children: PathBuf,
    /// Whether all its modules go into it.
    pub whole: bool,
}

/// Text as the importer reads it: no BOM, no shebang line, and `\r\n` as
/// `\n`, which is how Rust reads it even inside a string.
pub fn read(source: &Path, file: &Path) -> Result<String, String> {
    if let Some(expanded) = crate::expand::overlaid(&source.join(file)) {
        return Ok(expanded.text.clone());
    }
    let bytes = std::fs::read(source.join(file)).map_err(|why| why.to_string())?;
    let text = String::from_utf8(bytes).map_err(|_| "it is not UTF-8".to_string())?;
    let text = text.replace("\r\n", "\n");
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    // `#![` is an attribute, not a shebang.
    if text.starts_with("#!") && !text[2..].trim_start().starts_with('[') {
        let end = text.find('\n').unwrap_or(text.len());
        return Ok(text[end..].to_string());
    }
    Ok(text.to_string())
}

/// Parse `text`, first dropping the spans earlier files left in the thread.
/// No span of an earlier file may be used after this.
pub fn parse<T>(text: &str, parse: impl FnOnce(&str) -> T) -> T {
    PARSED.set(PARSED.get() + 1);
    proc_macro2::extra::invalidate_current_thread_spans();
    parse(text)
}

thread_local! {
    static PARSED: Cell<u64> = const { Cell::new(0) };
}

/// How many times this thread has called [`parse`]: the spans of a file last until the next.
pub fn parsed() -> u64 {
    PARSED.get()
}

/// Every module `root` reaches, itself first.
pub fn walk(source: &Path, root: &Root, findings: &mut Vec<Finding>) -> Vec<Module> {
    let mut walk = Walk {
        source,
        findings,
        modules: Vec::new(),
        taken: HashSet::new(),
        open: Vec::new(),
        whole: root.whole,
    };
    let dir = root.rust.parent().unwrap_or(Path::new("")).to_path_buf();
    walk.file(
        &root.rust,
        root.out.clone(),
        &dir,
        &root.children,
        None,
        Vec::new(),
    );
    walk.modules
}

struct Walk<'a> {
    source: &'a Path,
    findings: &'a mut Vec<Finding>,
    modules: Vec<Module>,
    taken: HashSet<PathBuf>,
    /// The files being walked, outermost first.
    open: Vec<PathBuf>,
    whole: bool,
}

/// A `mod name;`: its line, `#[path]` and enclosing inline modules.
struct Child {
    name: String,
    line: usize,
    path: Option<String>,
    /// Whether a `cfg_attr` holds another path.
    conditional: bool,
    /// Each one's directory in Rust, which `#[path]` can rename, and its name.
    inline: Vec<(String, String)>,
    /// Whether a `#[cfg]` is on it or on a module around it.
    cfg: bool,
}

impl Walk<'_> {
    /// Add `rust` as `out`; its children are in `dir` and go to `out_dir`.
    fn file(
        &mut self,
        rust: &Path,
        out: PathBuf,
        dir: &Path,
        out_dir: &Path,
        inline: Option<Inline>,
        path: Vec<String>,
    ) {
        let at = self.modules.len();
        self.taken.insert(out.clone());
        self.modules.push(Module {
            rust: rust.to_path_buf(),
            out,
            inline,
            path,
        });
        let text = match read(self.source, rust) {
            Ok(text) => text,
            Err(why) => {
                self.finding(rust, 0, format!("could not be read: {why}"));
                return;
            }
        };
        let mut children = Vec::new();
        match parse(&text, syn::parse_file) {
            Ok(file) => {
                let mut macros = Vec::new();
                // Its `#![cfg(..)]` is for them too.
                let cfg = is_cfg(&file.attrs);
                children_of(&file.items, &[], cfg, &mut children, &mut macros);
                let mut local = LocalModules(Vec::new());
                local.visit_file(&file);
                for (name, line) in local.0 {
                    self.finding(
                        rust,
                        line,
                        format!("`mod {name};` is inside a function; its file was not copied"),
                    );
                }
                for line in macros {
                    self.finding(
                        rust,
                        line,
                        "a macro call declares modules here; their files were not followed",
                    );
                }
            }
            Err(why) => {
                self.finding(
                    rust,
                    why.span().start().line,
                    format!(
                        "does not parse as Rust ({why}); copied as it is, its modules not followed"
                    ),
                );
            }
        }
        self.open.push(rust.to_path_buf());
        for (nth, child) in children.iter().enumerate() {
            let inline = Inline { parent: at, nth };
            self.child(rust, child, dir, out_dir, inline);
        }
        self.open.pop();
    }

    fn child(&mut self, parent: &Path, child: &Child, dir: &Path, out_dir: &Path, inline: Inline) {
        let mut dir = dir.to_path_buf();
        let mut out_dir = out_dir.to_path_buf();
        for (rust, name) in &child.inline {
            dir.push(rust);
            out_dir.push(name);
        }
        let name = &child.name;
        let mut path = self.modules[inline.parent].path.clone();
        path.extend(child.inline.iter().map(|(_, name)| name.clone()));
        path.push(name.clone());
        // The file, and the directory its own children are in.
        let candidates: Vec<(PathBuf, PathBuf)> = if let Some(path) = &child.path {
            // A `#[path]` outside an inline module starts at the file's directory.
            let base = if child.inline.is_empty() {
                parent.parent().unwrap_or(Path::new("")).to_path_buf()
            } else {
                dir
            };
            let file = base.join(path);
            let children = file.parent().unwrap_or(Path::new("")).to_path_buf();
            vec![(file, children)]
        } else {
            vec![
                (dir.join(format!("{name}.rs")), dir.join(name)),
                (dir.join(name).join("mod.rs"), dir.join(name)),
            ]
        };
        if child.conditional {
            self.finding(
                parent,
                child.line,
                format!("`mod {name};` has a `cfg_attr` path, which was not followed"),
            );
        }
        let found = candidates.into_iter().find_map(|(file, children)| {
            let file = paths::known(&file)?;
            let children = paths::known(&children)?;
            self.source
                .join(&file)
                .is_file()
                .then_some((file, children))
        });
        let Some((file, children)) = found else {
            self.finding(
                parent,
                child.line,
                format!("`mod {name};` names no file in the project"),
            );
            return;
        };
        if !paths::inside(self.source, &file) {
            self.finding(
                parent,
                child.line,
                format!("`mod {name};` leads outside the project; not copied"),
            );
            return;
        }
        if self.open.contains(&file) {
            self.finding(
                parent,
                child.line,
                format!("`mod {name};` leads back to a file that holds it"),
            );
            return;
        }
        let held = self.modules[inline.parent].inline.is_some();
        // shiba finds no parent for a file under `mod outer { mod name; }`.
        let nested = !child.inline.is_empty();
        if (self.whole || child.cfg || nested || held || self.has_cfg(&file)) && self.is_rust(&file)
        {
            let out = self.modules[inline.parent].out.clone();
            self.file(
                &file,
                out,
                &children,
                &out_dir.join(name),
                Some(inline),
                path,
            );
            return;
        }
        let is_mod = child.path.is_none() && file.file_name().is_some_and(|name| name == "mod.rs");
        let out = if is_mod {
            out_dir.join(name).join("mod.shiba")
        } else {
            out_dir.join(format!("{name}.shiba"))
        };
        if self.taken.contains(&out) {
            self.finding(
                parent,
                child.line,
                format!(
                    "`mod {name};` is declared twice; `{}` was not copied",
                    file.display()
                ),
            );
            return;
        }
        self.file(&file, out, &children, &out_dir.join(name), None, path);
    }

    fn is_rust(&self, file: &Path) -> bool {
        read(self.source, file).is_ok_and(|text| parse(&text, syn::parse_file).is_ok())
    }

    /// Whether the file has a `#![cfg(..)]` for all of itself.
    fn has_cfg(&self, file: &Path) -> bool {
        read(self.source, file)
            .is_ok_and(|text| parse(&text, syn::parse_file).is_ok_and(|file| is_cfg(&file.attrs)))
    }

    fn finding(&mut self, file: &Path, line: usize, text: impl Into<String>) {
        self.findings
            .push(Finding::new(Kind::NotConverted, file, line, text));
    }
}

/// The `mod name;` of `items`, and the lines of macro calls that hold one.
fn children_of(
    items: &[syn::Item],
    inline: &[(String, String)],
    cfg: bool,
    children: &mut Vec<Child>,
    macros: &mut Vec<usize>,
) {
    for item in items {
        match item {
            syn::Item::Mod(module) => {
                let name = plain(&module.ident.to_string());
                let path = path_attribute(&module.attrs);
                let cfg = cfg || is_cfg(&module.attrs);
                match &module.content {
                    Some((_, items)) => {
                        let mut inner = inline.to_vec();
                        inner.push((path.unwrap_or_else(|| name.clone()), name));
                        children_of(items, &inner, cfg, children, macros);
                    }
                    None => children.push(Child {
                        name,
                        line: module.ident.span().start().line,
                        path,
                        conditional: conditional_path(&module.attrs),
                        inline: inline.to_vec(),
                        cfg,
                    }),
                }
            }
            syn::Item::Macro(call) if call.ident.is_none() && holds_mod(&call.mac.tokens) => {
                macros.push(
                    call.mac
                        .path
                        .segments
                        .first()
                        .map_or(0, |name| name.ident.span().start().line),
                );
            }
            _ => {}
        }
    }
}

/// Every `mod name;` in a block, by line.
struct LocalModules(Vec<(String, usize)>);

impl<'ast> Visit<'ast> for LocalModules {
    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        if let syn::Stmt::Item(syn::Item::Mod(module)) = stmt {
            if module.content.is_none() {
                let line = module.ident.span().start().line;
                self.0.push((module.ident.to_string(), line));
            }
        }
        visit::visit_stmt(self, stmt);
    }
}

fn is_cfg(attributes: &[syn::Attribute]) -> bool {
    attributes
        .iter()
        .any(|attribute| attribute.path().is_ident("cfg"))
}

/// Put each text of `inlined` in the place of the `mod name;` it is for.
/// `None` if `text` or one of them is not Rust.
pub fn inline(text: &str, inlined: &[(usize, String)]) -> Option<String> {
    let mut edits = Edits::default();
    let mut bodies = Vec::new();
    for (nth, body) in inlined {
        let file = parse(body, syn::parse_file).ok()?;
        let mut own = Edits::default();
        let mut moved = String::new();
        for attribute in &file.attrs {
            let place = attribute.span().byte_range();
            // `//!` is allowed inside.
            if let Some(rest) = body[place.clone()].strip_prefix("#!") {
                moved.push('#');
                moved.push_str(rest);
                moved.push('\n');
                own.replace(place, "");
            }
        }
        bodies.push((*nth, moved, own.apply(body)?));
    }
    let file = parse(text, syn::parse_file).ok()?;
    let mut places = Vec::new();
    declarations(&file.items, &mut places);
    for (nth, moved, body) in bodies {
        let place = places.get(nth)?;
        edits.before(place.start, moved);
        edits.replace(
            place.end - 1..place.end,
            format!(" {{\n{}\n}}", body.trim_end()),
        );
    }
    edits.apply(text)
}

/// Every `mod name;`, in the order `children_of` finds them.
fn declarations(items: &[syn::Item], found: &mut Vec<Range<usize>>) {
    for item in items {
        if let syn::Item::Mod(module) = item {
            match &module.content {
                Some((_, items)) => declarations(items, found),
                None => found.push(module.span().byte_range()),
            }
        }
    }
}

/// `r#name` without the prefix.
fn plain(name: &str) -> String {
    name.strip_prefix("r#").unwrap_or(name).to_string()
}

pub fn path_attribute(attributes: &[syn::Attribute]) -> Option<String> {
    attributes.iter().find_map(|attribute| {
        let syn::Meta::NameValue(pair) = &attribute.meta else {
            return None;
        };
        let syn::Expr::Lit(value) = &pair.value else {
            return None;
        };
        match &value.lit {
            syn::Lit::Str(text) if pair.path.is_ident("path") => Some(text.value()),
            _ => None,
        }
    })
}

/// Whether a `#[cfg_attr(.., path = "..")]` is there.
pub fn conditional_path(attributes: &[syn::Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        let syn::Meta::List(list) = &attribute.meta else {
            return false;
        };
        let tokens: Vec<TokenTree> = list.tokens.clone().into_iter().collect();
        list.path.is_ident("cfg_attr")
            && tokens.windows(2).any(|two| {
                matches!(two, [TokenTree::Ident(word), TokenTree::Punct(is)]
                    if word == "path" && is.as_char() == '=')
            })
    })
}

/// Whether `mod name ;` is somewhere in `tokens`.
fn holds_mod(tokens: &TokenStream) -> bool {
    let tokens: Vec<TokenTree> = tokens.clone().into_iter().collect();
    tokens.windows(3).any(|three| {
        matches!(three, [TokenTree::Ident(word), TokenTree::Ident(_), TokenTree::Punct(end)]
            if word == "mod" && end.as_char() == ';')
    }) || tokens
        .iter()
        .any(|token| matches!(token, TokenTree::Group(group) if holds_mod(&group.stream())))
}

/// What a file's tokens name.
#[derive(Debug, Default)]
pub struct Names {
    pub includes: Vec<Include>,
    /// The first name of each path that has more than one, and its place.
    pub heads: Vec<(String, Range<usize>)>,
    /// `use name as other;`, `use name;` and `extern crate name;`, by line.
    pub whole: Vec<(String, usize)>,
    /// `#[test]` and `#[…::test]` attributes.
    pub tests: usize,
    /// The strings that may be paths, by line; not those of `includes`.
    pub paths: Vec<(String, usize)>,
}

/// An `include_str!`, `include_bytes!` or `include!`.
#[derive(Debug)]
pub struct Include {
    pub name: String,
    pub line: usize,
    /// The literal's value and place; `None` when it is not one literal.
    pub literal: Option<(String, Range<usize>)>,
    /// The value is below the package's directory; the place is that of the `concat!`.
    pub below_package: bool,
}

/// Look through every token of `text`, macro arguments too. `None` if it does not lex.
pub fn names(text: &str) -> Option<Names> {
    let tokens = parse(text, |text| text.parse::<TokenStream>().ok())?;
    let mut names = Names::default();
    scan(tokens, &mut names);
    Some(names)
}

fn scan(tokens: TokenStream, names: &mut Names) {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    let punct = |at: usize, ch: char| matches!(tokens.get(at), Some(TokenTree::Punct(punct)) if punct.as_char() == ch);
    for (at, token) in tokens.iter().enumerate() {
        match token {
            TokenTree::Group(group) => {
                if at > 0 && punct(at - 1, '#') && is_test(&group.stream()) {
                    names.tests += 1;
                }
                let includes = at >= 2
                    && punct(at - 1, '!')
                    && matches!(&tokens[at - 2], TokenTree::Ident(word)
                        if word.to_string().starts_with("include"));
                if !includes {
                    scan(group.stream(), names);
                }
            }
            TokenTree::Ident(word) => {
                let text = word.to_string();
                let leads = at >= 2 && punct(at - 1, ':') && punct(at - 2, ':');
                if punct(at + 1, ':') && punct(at + 2, ':') && !leads && text != "use" {
                    names.heads.push((text.clone(), word.span().byte_range()));
                }
                // `::name::..` starts a path, unless something is before it.
                let first = at == 2
                    || at > 2
                        && match &tokens[at - 3] {
                            TokenTree::Punct(punct) => punct.as_char() != '>',
                            TokenTree::Ident(word) => word == "use" || word == "return",
                            TokenTree::Group(_) | TokenTree::Literal(_) => false,
                        };
                if leads && first && punct(at + 1, ':') && punct(at + 2, ':') {
                    let start = tokens[at - 2].span().byte_range().start;
                    names
                        .heads
                        .push((text.clone(), start..word.span().byte_range().end));
                }
                let after = |name: &str| {
                    at > 0 && matches!(&tokens[at - 1], TokenTree::Ident(word) if word == name)
                };
                let ends = punct(at + 1, ';')
                    || matches!(tokens.get(at + 1), Some(TokenTree::Ident(word)) if word == "as");
                if ends && (after("use") || after("crate")) {
                    names.whole.push((text.clone(), word.span().start().line));
                }
                if !matches!(text.as_str(), "include_str" | "include_bytes" | "include")
                    || !punct(at + 1, '!')
                {
                    continue;
                }
                if let Some(TokenTree::Group(group)) = tokens.get(at + 2) {
                    let below = below_manifest(&group.stream());
                    names.includes.push(Include {
                        name: text,
                        line: word.span().start().line,
                        below_package: below.is_some(),
                        literal: below.or_else(|| one_literal(&group.stream())),
                    });
                }
            }
            TokenTree::Literal(literal) => {
                let text = syn::parse_str::<syn::LitStr>(&literal.to_string());
                let text = text.map(|text| text.value()).unwrap_or_default();
                if text.contains(['/', '.']) && text.len() < 300 && !text.contains('\n') {
                    names.paths.push((text, literal.span().start().line));
                }
            }
            TokenTree::Punct(_) => {}
        }
    }
}

fn is_test(attribute: &TokenStream) -> bool {
    let mut last = None;
    for token in attribute.clone() {
        match token {
            TokenTree::Ident(word) => last = Some(word.to_string()),
            TokenTree::Punct(punct) if punct.as_char() == ':' => {}
            _ => break,
        }
    }
    last.as_deref() == Some("test")
}

/// The file `concat!(env!("CARGO_MANIFEST_DIR"), "/a", "/b.txt")` names below that directory,
/// and the place of the `concat!`.
pub fn below_manifest(tokens: &TokenStream) -> Option<(String, Range<usize>)> {
    below("CARGO_MANIFEST_DIR", tokens)
}

/// [`below_manifest`] for the directory that `variable` names.
pub fn below(variable: &str, tokens: &TokenStream) -> Option<(String, Range<usize>)> {
    use syn::{parse::Parser, punctuated::Punctuated, Expr, Lit, Token};
    let list = Punctuated::<Expr, Token![,]>::parse_terminated;
    let call = |expr: &Expr, name: &str| match expr {
        Expr::Macro(call) if call.mac.path.segments.last()?.ident == name => {
            list.parse2(call.mac.tokens.clone()).ok()
        }
        _ => None,
    };
    let text = |expr: &Expr| match expr {
        Expr::Lit(of) => match &of.lit {
            Lit::Str(text) => Some(text.value()),
            _ => None,
        },
        _ => None,
    };
    let whole = list.parse2(tokens.clone()).ok()?;
    let parts = call(whole.first().filter(|_| whole.len() == 1)?, "concat")?;
    let mut parts = parts.iter();
    if text(call(parts.next()?, "env")?.first()?)? != variable {
        return None;
    }
    let value = parts.map(text).collect::<Option<String>>()?;
    let value = value.strip_prefix('/')?.to_string();
    let spans: Vec<_> = tokens.clone().into_iter().map(|one| one.span()).collect();
    let place = spans.first()?.byte_range().start..spans.last()?.byte_range().end;
    Some((value, place))
}

pub fn one_literal(tokens: &TokenStream) -> Option<(String, Range<usize>)> {
    let literal: syn::LitStr = syn::parse2(tokens.clone()).ok()?;
    Some((literal.value(), literal.span().byte_range()))
}

#[cfg(test)]
mod tests {
    use super::names;

    #[test]
    fn names_sees_into_macro_arguments_and_not_into_strings() {
        let text = "fn é() { check!(include_str!(\"a.txt\"), \"include_str!(\\\"b\\\")\"); \
                    include_str!(concat!(\"a\", \"b\")); }\n#[tokio::test]\nfn t() { a::b::c() }";
        let found = names(text).expect("tokens");
        assert_eq!(found.includes.len(), 2);
        let (value, range) = found.includes[0].literal.clone().expect("a literal");
        assert_eq!((value.as_str(), &text[range]), ("a.txt", "\"a.txt\""));
        assert!(found.includes[1].literal.is_none());
        assert_eq!(found.tests, 1);
        let heads: Vec<&str> = found.heads.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(heads, ["tokio", "a"]);

        let text = "use ::a::b; use c as d; extern crate e; fn f() { ::a::g(); <T>::h::i() }";
        let found = names(text).expect("tokens");
        let heads: Vec<&str> = found
            .heads
            .iter()
            .map(|(_, at)| &text[at.clone()])
            .collect();
        assert_eq!(heads, ["::a", "::a"]);
        let whole: Vec<&str> = found.whole.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(whole, ["c", "e"]);
    }
}
