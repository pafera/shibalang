//! R2: block comments become line comments, which are all shiba has.

use std::ops::Range;

use syn::visit::{self, Visit};

use crate::edits::Edits;
use crate::rules::range;

/// Rewrite the block comments of `text`, whose tree is `file`. The number
/// rewritten comes back.
pub fn rewrite(text: &str, file: &syn::File, edits: &mut Edits) -> usize {
    let comments: Vec<_> = comments(text)
        .into_iter()
        .filter(|comment| text[comment.clone()].starts_with("/*"))
        .collect();
    if comments.is_empty() {
        return 0;
    }
    let holders = holders(file);
    let bare = bare(file);
    let count = comments.len();
    for comment in comments {
        let bare = bare.contains(&comment.start);
        one(text, &comment, bare, &holders, edits);
    }
    count
}

/// Where the attributes of fields without names and of `mod name;` start: shiba has no doc
/// comments there.
pub fn bare(file: &syn::File) -> Vec<usize> {
    let mut bare = Bare(Vec::new());
    bare.visit_file(file);
    bare.0
}

struct Bare(Vec<usize>);

impl<'ast> Visit<'ast> for Bare {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if module.content.is_none() {
            let attributes = module.attrs.iter();
            self.0
                .extend(attributes.map(|attribute| range(attribute).start));
        }
        visit::visit_item_mod(self, module);
    }

    fn visit_fields_unnamed(&mut self, fields: &'ast syn::FieldsUnnamed) {
        let attributes = fields.unnamed.iter().flat_map(|field| &field.attrs);
        self.0
            .extend(attributes.map(|attribute| range(attribute).start));
        visit::visit_fields_unnamed(self, fields);
    }
}

fn one(
    text: &str,
    comment: &Range<usize>,
    bare: bool,
    holders: &[Range<usize>],
    edits: &mut Edits,
) {
    let line = text[..comment.start].rfind('\n').map_or(0, |at| at + 1);
    let end = text[comment.end..]
        .find('\n')
        .map_or(text.len(), |at| comment.end + at);
    let before = &text[line..comment.start];
    let after = &text[comment.end..end];
    let mut source = text[comment.clone()].to_string();
    if bare {
        source.remove(2);
    }
    let source = &source[..];
    let doc = match source.as_bytes() {
        _ if bare => "//",
        [_, _, b'*', b'*' | b'/', ..] => "//",
        [_, _, b'*', ..] => "///",
        [_, _, b'!', ..] => "//!",
        _ => "//",
    };
    let indent = &before[..before.len() - before.trim_start().len()];
    let lines = |indent: &str| lines(source, doc).join(&format!("\n{indent}"));
    // Another comment on the line would end up inside this one.
    let last = after.trim().is_empty();
    if last || before.trim().is_empty() || doc != "//" {
        let mut new = lines(indent);
        let mut range = comment.clone();
        if !last {
            new.push('\n');
            new.push_str(indent);
            range.end += after.len() - after.trim_start().len();
        }
        edits.replace(range, new);
        return;
    }
    // Code on both sides: above the statement or item it is in.
    above(text, comment, holders, |indent| lines(indent), edits);
    let spaced = text[..comment.start].ends_with([' ', '\t']) || after.starts_with([' ', '\t']);
    edits.replace(comment.clone(), if spaced { "" } else { " " });
}

/// Put comments above the statement or item that holds `place`.
fn above(
    text: &str,
    place: &Range<usize>,
    holders: &[Range<usize>],
    new: impl Fn(&str) -> String,
    edits: &mut Edits,
) {
    let line = text[..place.start].rfind('\n').map_or(0, |at| at + 1);
    let holder = holders
        .iter()
        .filter(|holder| holder.start < place.start && place.end <= holder.end)
        .max_by_key(|holder| holder.start)
        .map_or(line, |holder| holder.start);
    let line = text[..holder].rfind('\n').map_or(0, |at| at + 1);
    let before = &text[line..holder];
    let indent = &before[..before.len() - before.trim_start().len()];
    edits.before(holder, format!("{}\n{indent}", new(indent)));
}

/// Delete `gap`, moving its comments above the statement it is in.
pub fn erase(text: &str, gap: Range<usize>, holders: &[Range<usize>], edits: &mut Edits) {
    let found = comments(&text[gap.clone()]);
    if !found.is_empty() {
        let new = |indent: &str| {
            let each: Vec<&str> = found
                .iter()
                .map(|comment| text[gap.clone()][comment.clone()].trim_end())
                .collect();
            each.join(&format!("\n{indent}"))
        };
        above(text, &gap, holders, new, edits);
    }
    edits.replace(gap, "");
}

/// Whether a line ends in `gap`, which is space and comments: not in a `/* .. */`.
pub fn ends_line(gap: &str) -> bool {
    let mut lines = gap.matches('\n').count();
    for comment in comments(gap) {
        lines -= gap[comment].matches('\n').count();
    }
    lines > 0
}

/// The comments of `text`, each as it is written.
pub fn kept(text: &str) -> Vec<String> {
    comments(text)
        .into_iter()
        .map(|comment| text[comment].trim_end().to_string())
        .collect()
}

/// Where the statements and items of `file` are.
pub fn holders(file: &syn::File) -> Vec<Range<usize>> {
    let mut starts = Starts(Vec::new());
    starts.visit_file(file);
    starts.0
}

/// The comment's lines, each with `mark`.
fn lines(source: &str, mark: &str) -> Vec<String> {
    let body = source[mark.len().min(source.len() - 2)..].trim_end_matches("*/");
    let body = if mark == "//" {
        &source[2..source.len() - 2]
    } else {
        body
    };
    let mut lines: Vec<String> = body
        .lines()
        .enumerate()
        .map(|(at, line)| {
            let line = if at == 0 { line } else { line.trim_start() };
            let line = match line.strip_prefix('*') {
                Some(rest) if at > 0 => rest,
                _ => line,
            };
            let line = line.strip_prefix(' ').unwrap_or(line).trim_end();
            if line.is_empty() {
                mark.to_string()
            } else {
                format!("{mark} {line}")
            }
        })
        .collect();
    while lines.len() > 1 && lines.last().is_some_and(|line| line == mark) {
        lines.pop();
    }
    while lines.len() > 1 && lines[0] == mark {
        lines.remove(0);
    }
    if lines.is_empty() {
        lines.push(mark.to_string());
    }
    lines
}

/// The statements and items a comment can be lifted out of.
struct Starts(Vec<Range<usize>>);

impl<'ast> Visit<'ast> for Starts {
    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        self.0.push(range(stmt));
        visit::visit_stmt(self, stmt);
    }

    fn visit_item(&mut self, item: &'ast syn::Item) {
        self.0.push(range(item));
        visit::visit_item(self, item);
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        self.0.push(range(item));
        visit::visit_impl_item(self, item);
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        self.0.push(range(item));
        visit::visit_trait_item(self, item);
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        self.0.push(range(field));
        visit::visit_field(self, field);
    }

    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        self.0.push(range(variant));
        visit::visit_variant(self, variant);
    }
}

/// The comments of a text that is valid Rust.
fn comments(text: &str) -> Vec<Range<usize>> {
    scan(text).0
}

/// `text`, of Rust or shiba, with a space for each character of a comment or a literal.
#[must_use]
pub fn code_only(text: &str) -> String {
    let (mut hidden, literals) = scan(text);
    hidden.extend(literals);
    hidden.sort_by_key(|range| range.start);
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for range in hidden {
        out.push_str(&text[done..range.start]);
        let blank = |ch| if ch == '\n' { ch } else { ' ' };
        out.extend(text[range.clone()].chars().map(blank));
        done = range.end;
    }
    out + &text[done..]
}

/// The comments, and the literals of characters and strings.
fn scan(text: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut literals = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                let start = at;
                at = text[at..].find('\n').map_or(bytes.len(), |len| at + len);
                found.push(start..at);
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                let start = at;
                let mut depth = 0;
                while at < bytes.len() {
                    if bytes[at..].starts_with(b"/*") {
                        depth += 1;
                        at += 2;
                    } else if bytes[at..].starts_with(b"*/") {
                        depth -= 1;
                        at += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        at += 1;
                    }
                }
                found.push(start..at);
            }
            b'"' => {
                let start = at;
                at = string_end(bytes, at + 1).min(bytes.len());
                literals.push(start..at);
            }
            b'\'' => {
                let start = at;
                at = char_end(text, at);
                // Else a lifetime.
                if at > start + 1 && bytes[at - 1] == b'\'' {
                    literals.push(start..at);
                }
            }
            byte if byte == b'_' || byte.is_ascii_alphanumeric() || byte >= 0x80 => {
                let start = at;
                while bytes
                    .get(at)
                    .is_some_and(|b| *b == b'_' || b.is_ascii_alphanumeric() || *b >= 0x80)
                {
                    at += 1;
                }
                if matches!(&text[start..at], "r" | "br" | "cr") {
                    let hashes = bytes[at..].iter().take_while(|b| **b == b'#').count();
                    if bytes.get(at + hashes) == Some(&b'"') {
                        let close = format!("\"{}", "#".repeat(hashes));
                        let body = at + hashes + 1;
                        at = text[body..]
                            .find(&close)
                            .map_or(bytes.len(), |len| body + len + close.len());
                        literals.push(start..at);
                    }
                }
            }
            _ => at += 1,
        }
    }
    (found, literals)
}

fn string_end(bytes: &[u8], mut at: usize) -> usize {
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => return at + 1,
            _ => at += 1,
        }
    }
    bytes.len()
}

/// Past the character literal at `at`, or past the quote of a lifetime.
fn char_end(text: &str, at: usize) -> usize {
    let mut chars = text[at + 1..].char_indices();
    match chars.next() {
        Some((_, '\\')) => {
            // The escaped character may itself be a quote.
            chars.next();
            chars
                .find(|(_, ch)| *ch == '\'')
                .map_or(text.len(), |(len, _)| at + 1 + len + 1)
        }
        Some(_) => match chars.next() {
            Some((len, '\'')) => at + 1 + len + 1,
            _ => at + 1,
        },
        None => text.len(),
    }
}
