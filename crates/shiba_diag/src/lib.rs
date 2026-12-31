//! Diagnostics: codes, fixes, sinks and renderers.

use std::collections::hash_map::{Entry, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use shiba_span::{FileId, SourceMap, Span};

/// Defines one `pub const` per code together with the explain table, so a code
/// and its documentation cannot drift apart.
macro_rules! define_codes {
    ($($name:ident, $code:literal, $text:literal ;)*) => {
        $(
            #[doc = concat!("The code `", $code, "`; see `shibac explain`.")]
            pub const $name: Code = Code($code);
        )*
        /// Every known code with its explain text, in code order.
        pub(crate) static TABLE: &[(&str, &str)] = &[$(($code, $text),)*];
    };
}

pub mod codes;
pub mod progress;

#[cfg(test)]
mod schema;

/// Every known code with its explain text, in code order.
#[must_use]
pub fn all_codes() -> &'static [(&'static str, &'static str)] {
    codes::TABLE
}

/// A stable diagnostic code such as `E0330`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Code(pub &'static str);

impl Code {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.0
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// The explain page of a code, or `None` when the code does not exist.
#[must_use]
pub fn explain(code: &str) -> Option<&'static str> {
    all_codes()
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, text)| *text)
}

/// Rust's error codes mapped to the shiba code that reports the same thing.
/// A Rust code that is also a shiba code is not here: the shiba page wins.
const RUST_ALIASES: &[(&str, &str)] = &[
    ("E0015", "E0752"),
    ("E0023", "E0334"),
    ("E0038", "E0743"),
    ("E0046", "E0740"),
    ("E0053", "E0742"),
    ("E0061", "E0713"),
    ("E0063", "E0720"),
    ("E0072", "E0727"),
    ("E0106", "E0706"),
    ("E0133", "E0719"),
    ("E0040", "E0813"),
    ("E0252", "E0404"),
    ("E0255", "E0404"),
    ("E0267", "E0411"),
    ("E0268", "E0411"),
    ("E0277", "E0744"),
    ("E0282", "E0722"),
    ("E0308", "E0710"),
    ("E0326", "E0742"),
    ("E0369", "E0715"),
    ("E0373", "E0748"),
    ("E0381", "E0807"),
    ("E0382", "E0801"),
    ("E0384", "E0808"),
    ("E0401", "E0812"),
    ("E0415", "E0404"),
    ("E0416", "E0404"),
    ("E0425", "E0409"),
    ("E0426", "E0410"),
    ("E0432", "E0405"),
    ("E0433", "E0409"),
    ("E0499", "E0802"),
    ("E0509", "E0811"),
    ("E0560", "E0721"),
    ("E0594", "E0809"),
    ("E0596", "E0809"),
    ("E0597", "E0805"),
    ("E0593", "E0814"),
    ("E0271", "E0815"),
    ("E0220", "E0816"),
    ("E0599", "E0715"),
    ("E0603", "E0407"),
    ("E0081", "E0738"),
    ("E0370", "E0738"),
    ("E0084", "E0738"),
    ("E0392", "E0760"),
    ("E0605", "E0718"),
    ("E0606", "E0718"),
    ("E0609", "E0716"),
];

/// The shiba code for a Rust error code, if there is one.
#[must_use]
pub fn rust_alias(code: &str) -> Option<&'static str> {
    RUST_ALIASES
        .iter()
        .find(|(rust, _)| *rust == code)
        .map(|(_, shiba)| *shiba)
}

/// The longest title `explain --list` shows, in characters.
const TITLE_MAX: usize = 80;

/// A code's one-line title: the first sentence of its page, cut at the first
/// `: `, ` (` or `; ` outside backticks, and at a word within [`TITLE_MAX`].
#[must_use]
pub fn title(page: &str) -> String {
    let line = page.split("\n\n").next().unwrap_or(page);
    let end = line.find(". ").map_or(line.len(), |at| at + 1);
    let line = &line[..end];
    let (mut cut, mut ticks) = (line.len(), false);
    for (at, c) in line.char_indices() {
        ticks ^= c == '`';
        let rest = &line[at..];
        if !ticks && (rest.starts_with(": ") || rest.starts_with(" (") || rest.starts_with("; ")) {
            cut = at;
            break;
        }
    }
    let line = if cut < line.len() {
        line[..cut].trim().trim_end_matches(',')
    } else {
        line.trim()
    };
    if line.chars().count() <= TITLE_MAX {
        return line.to_string();
    }
    let hard: String = line.chars().take(TITLE_MAX).collect();
    let word = hard.rfind(' ').unwrap_or(hard.len());
    format!("{}...", hard[..word].trim_end_matches([',', ';', ':']))
}

/// A shiba code that is also a Rust code of another meaning: what Rust means
/// by it, and the shiba code(s) that report that instead (empty: none).
#[must_use]
pub fn rust_collision(code: &str) -> Option<(&'static str, &'static str)> {
    RUST_COLLISIONS
        .iter()
        .find(|(rust, ..)| *rust == code)
        .map(|(_, meaning, shiba)| (*meaning, *shiba))
}

/// Every shiba code that Rust (rustc 1.97.1) also uses, with what Rust means
/// by it and the shiba code that reports that (empty: none does).
const RUST_COLLISIONS: &[(&str, &str, &str)] = &[
    ("E0001", "the expression arm corresponding to the noted pattern will never be reached as for all possible... (no longer emitted by rustc)", ""),
    ("E0002", "an empty match expression is invalid because the type it is matching on is non-empty (there exist... (no longer emitted by rustc)", ""),
    ("E0004", "the compiler cannot guarantee a matching pattern for one or more possible inputs to a match...", "E0330"),
    ("E0005", "patterns used to bind names must be irrefutable, that is, they must guarantee that a name will be...", "E0336"),
    ("E0007", "the bindings in a match arm would require a value to be moved into more than one location, thus... (no longer emitted by rustc)", ""),
    ("E0009", "in a pattern, all values that don't implement the `Copy` trait have to be bound the same way (no longer emitted by rustc)", ""),
    ("E0010", "the value of statics and constants must be known at compile time, and they live for the entire... (no longer emitted by rustc)", ""),
    ("E0013", "static and const variables can refer to other const variables (no longer emitted by rustc)", ""),
    ("E0117", "only traits defined in the current crate can be implemented for arbitrary types (the orphan rule)", ""),
    ("E0119", "there are conflicting trait implementations for the same type", ""),
    ("E0201", "two associated items (like methods, associated types, associated functions, etc.) were defined with...", ""),
    ("E0310", "A parameter type is missing a lifetime constraint or has a lifetime that does not live long enough", ""),
    ("E0311", "there is an unsatisfied outlives bound involving an elided region and a generic type parameter or...", ""),
    ("E0320", "recursion limit reached while creating drop-check rules", ""),
    ("E0403", "some type parameters have the same name", ""),
    ("E0404", "A type that is not a trait was used in a trait position, such as a bound or `impl`", ""),
    ("E0405", "the code refers to a trait that is not in scope", ""),
    ("E0407", "A definition of a method not in the implemented trait was given in a trait implementation", ""),
    ("E0408", "an \"or\" pattern was used where the variable bindings are not consistently bound across patterns", "E0335"),
    ("E0409", "an \"or\" pattern was used where the variable bindings are not consistently bound across patterns", "E0335"),
    ("E0411", "the `Self` keyword was used outside an impl, trait, or type definition", ""),
    ("E0412", "// or: (no longer emitted by rustc)", ""),
    ("E0501", "A mutable variable is used but it is already captured by a closure", "E0802"),
    ("E0502", "cannot borrow a value as mutable because it is also borrowed as immutable (or the reverse)", "E0802 or E0803"),
    ("E0503", "A value was used after it was mutably borrowed", "E0802"),
    ("E0504", "an attempt is made to move a borrowed variable into a closure (no longer emitted by rustc)", ""),
    ("E0505", "cannot move out of a value because it is borrowed", "E0804"),
    ("E0506", "cannot assign to a value because it is borrowed", "E0804"),
    ("E0507", "cannot move out of a value behind a reference", "E0806"),
    ("E0601", "no `main` function was found in a binary crate", "E1020"),
    ("E0701", "a `#[non_exhaustive]` attribute was incorrectly placed on something other than a struct or enum (no longer emitted by rustc)", ""),
    ("E0703", "invalid ABI (Application Binary Interface) used in the code", ""),
    ("E0704", "an incorrect visibility restriction was specified", ""),
    ("E0705", "A `#![feature]` attribute was used for a feature that is stable in the current edition, but not in... (no longer emitted by rustc)", ""),
    ("E0706", "`async fn`s are not yet supported in traits in Rust (no longer emitted by rustc)", ""),
    ("E0710", "an unknown tool name was found in a scoped lint", ""),
    ("E0712", "A borrow of a thread-local variable was made inside a function which outlived the lifetime of the...", "E0805"),
    ("E0713", "an attempt is made to borrow state past the end of the lifetime of a type that implements the...", "E0805"),
    ("E0714", "A `#[marker]` trait contained an associated item", ""),
    ("E0715", "an `impl` for a `#[marker]` trait tried to override an associated item", ""),
    ("E0716", "A temporary value is being dropped while a borrow is still in active use", "E0805"),
    ("E0717", "an internal code", ""),
    ("E0718", "A `#[lang = \"..\"]` attribute was placed on the wrong item type", ""),
    ("E0719", "an associated item was specified more than once in a trait object", ""),
    ("E0720", "an `impl Trait` type expands to a recursive type", ""),
    ("E0722", "this is because it was too specific to the `optimize` attribute (no longer emitted by rustc)", ""),
    ("E0724", "`#[ffi_returns_twice]` was used on something other than a foreign function declaration (no longer emitted by rustc)", ""),
    ("E0725", "A feature attribute named a feature that was disallowed in the compiler command line flags", ""),
    ("E0726", "an argument lifetime was elided in an async function", ""),
    ("E0727", "A `yield` clause was used in an `async` context", ""),
    ("E0729", "support for Non-Lexical Lifetimes (NLL) has been included in the Rust compiler since 1.31, and has... (no longer emitted by rustc)", ""),
    ("E0730", "an array without a fixed length was pattern-matched", ""),
    ("E0731", "an enum with the representation hint `repr(transparent)` had zero or more than one variants", ""),
    ("E0732", "an `enum` with a discriminant must specify a `#[repr(inttype)]`", "E0738"),
    ("E0740", "A `union` was declared with fields with destructors", ""),
    ("E0741", "A non-structural-match type was used as the type of a const generic parameter", ""),
    ("E0742", "visibility is restricted to a module which isn't an ancestor of the current item", ""),
    ("E0743", "the C-variadic type `...` has been nested inside another type", ""),
    ("E0744", "an unsupported expression was used inside a const context (no longer emitted by rustc)", ""),
    ("E0745", "the address of temporary value was taken", ""),
    ("E0746", "an unboxed trait object was used as a return value", ""),
    ("E0747", "generic arguments were not provided in the same order as the corresponding generic parameters are...", ""),
    ("E0748", "A raw string isn't correctly terminated because the trailing `#` count doesn't match its leading...", ""),
    ("E0749", "an item was added on a negative impl", ""),
    ("E0750", "A negative impl was made default impl", ""),
    ("E0751", "there are both a positive and negative trait implementation for the same type", ""),
    ("E0752", "the entry point of the program was marked as `async`", "E0755"),
    ("E0753", "an inner doc comment was used in an invalid context", "E0011"),
    ("E0754", "A non-ASCII identifier was used in an invalid context", ""),
    ("E0755", "the `ffi_pure` attribute was used on a non-foreign function (no longer emitted by rustc)", ""),
    ("E0756", "the `ffi_const` attribute was used on something other than a foreign function declaration (no longer emitted by rustc)", ""),
    ("E0757", "A function was given both the `ffi_const` and `ffi_pure` attributes", ""),
    ("E0758", "A multi-line (doc-)comment is unterminated", "E0004"),
    ("E0759", "return type involving a trait did not require `'static` lifetime (no longer emitted by rustc)", ""),
    ("E0760", "an `async fn` or `impl Trait` return type held a projection or `Self` that names a parent's lifetime (no longer emitted by rustc)", ""),
    ("E0801", "the `self` parameter in a method has an invalid generic \"receiver type\"", ""),
    ("E0802", "the target of `derive(CoercePointee)` macro has inadmissible specification for a meaningful use", ""),
    ("E0803", "A trait implementation returns a reference without an explicit lifetime linking it to `self`", ""),
    ("E0804", "an auto trait cannot be added to the bounds of a `dyn Trait` type via a pointer cast", ""),
    ("E0805", "an attribute was given an invalid number of arguments", ""),
    ("E0806", "an externally implementable item is not compatible with its declaration", ""),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
    Note,
}

impl Severity {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confidence {
    /// Safe to apply mechanically; `shibac fix` applies these.
    Certain,
    /// A suggestion a human or model should confirm.
    Likely,
}

impl Confidence {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Confidence::Certain => "certain",
            Confidence::Likely => "likely",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixKind {
    Insert,
    Replace,
    Delete,
    /// Write a new file: [`Fix::path`] names it, relative to the package root.
    Create,
}

impl FixKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            FixKind::Insert => "insert",
            FixKind::Replace => "replace",
            FixKind::Delete => "delete",
            FixKind::Create => "create",
        }
    }
}

/// In a fix's text: the source at `span`, for a pass that cannot read it.
/// [`relative_source_marks`] then ties it to the fix, and
/// [`fill_source_marks`] puts the text in.
#[must_use]
pub fn source_mark(span: Span) -> String {
    format!("\u{1}{}:{}\u{1}", span.lo, span.hi)
}

/// In a fix's text: the comments in the source at `span`, each on its own
/// line, so a rewrite that deletes that range keeps them.
#[must_use]
pub fn comments_mark(span: Span) -> String {
    format!("\u{1}#{}:{}\u{1}", span.lo, span.hi)
}

/// In a fix's text: the comments in the source at `span`, each followed by
/// a line break and the indentation `span` ends in (a field's leading
/// comments, moved with it).
#[must_use]
pub fn lead_mark(span: Span) -> String {
    format!("\u{1}^{}:{}\u{1}", span.lo, span.hi)
}

/// In a fix's text: the source at `span` without its comments, dropping
/// the inner lines left blank.
#[must_use]
pub fn bare_mark(span: Span) -> String {
    format!("\u{1}!{}:{}\u{1}", span.lo, span.hi)
}

/// [`source_mark`] for a receiver: the source is parenthesized unless it is
/// one postfix chain, so a method call appended to it binds to all of it.
#[must_use]
pub fn receiver_mark(span: Span) -> String {
    format!("\u{1}~{}:{}\u{1}", span.lo, span.hi)
}

/// Whether `text` is a primary or postfix chain: no operator, prefix,
/// `as`, range or space outside brackets and literals.
fn is_postfix_chain(text: &str) -> bool {
    let first = text.chars().next();
    if first.is_none_or(|c| matches!(c, '-' | '!' | '*' | '&' | '|' | '.')) {
        return false;
    }
    let (mut depth, mut quote, mut escaped, mut turbofish) = (0u32, None, false, 0u32);
    let mut prev = ' ';
    for c in text.chars() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            prev = c;
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '<' if depth == 0 && prev == ':' => turbofish += 1,
            '<' if turbofish > 0 => turbofish += 1,
            '>' if turbofish > 0 => turbofish -= 1,
            _ if depth > 0 || turbofish > 0 => {}
            '.' if prev == '.' => return false,
            ' ' | '\t' | '\n' | '\r' | '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^' | '='
            | '<' | '>' | '!' => return false,
            _ => {}
        }
        prev = c;
    }
    true
}

/// `text` with each mark's offsets counted from `base`, so they move with
/// the fix when its body does.
#[must_use]
pub fn relative_source_marks(text: &str, base: u32) -> String {
    let mut out = String::new();
    for (index, part) in text.split('\u{1}').enumerate() {
        if index % 2 == 0 {
            out.push_str(part);
            continue;
        }
        let (hash, part) = match part.strip_prefix(['#', '~', '^', '!']) {
            Some(rest) => (&part[..1], rest),
            None => ("", part),
        };
        let ends = part
            .split_once(':')
            .and_then(|(lo, hi)| Some((lo.parse::<i64>().ok()?, hi.parse::<i64>().ok()?)));
        if let Some((lo, hi)) = ends {
            let base = i64::from(base);
            out.push_str(&format!("\u{1}{hash}{}:{}\u{1}", lo - base, hi - base));
        }
    }
    out
}

/// `text` with every relative mark replaced by that range of `source`,
/// counted from `base`.
#[must_use]
pub fn fill_source_marks(text: &str, source: &str, base: u32) -> String {
    fill_source_marks_with(text, source, base, &|_| Vec::new())
}

/// [`fill_source_marks`], a comments mark taking the comments `comments`
/// finds in its range: each after a line break, then one more.
#[must_use]
pub fn fill_source_marks_with(
    text: &str,
    source: &str,
    base: u32,
    comments: &dyn Fn(&str) -> Vec<String>,
) -> String {
    let mut out = String::new();
    for (index, part) in text.split('\u{1}').enumerate() {
        if index % 2 == 0 {
            out.push_str(part);
            continue;
        }
        let (kind, part) = match part.strip_prefix(['#', '~', '^', '!']) {
            Some(rest) => (part.chars().next(), rest),
            None => (None, part),
        };
        let (hash, wrap) = (kind == Some('#'), kind == Some('~'));
        let range = part.split_once(':').and_then(|(lo, hi)| {
            let base = i64::from(base);
            let lo = usize::try_from(lo.parse::<i64>().ok()? + base).ok()?;
            let hi = usize::try_from(hi.parse::<i64>().ok()? + base).ok()?;
            source.get(lo..hi)
        });
        if kind == Some('^') {
            let text = range.unwrap_or("");
            let indent = text.rsplit('\n').next().unwrap_or("");
            let indent = if indent.trim().is_empty() { indent } else { "" };
            for comment in comments(text) {
                out.push_str(&comment);
                out.push('\n');
                out.push_str(indent);
            }
            continue;
        }
        if kind == Some('!') {
            out.push_str(&without_comments(range.unwrap_or(""), &comments));
            continue;
        }
        if !hash {
            let text = range.unwrap_or("");
            if wrap && !is_postfix_chain(text) {
                out.push_str(&format!("({text})"));
            } else {
                out.push_str(text);
            }
            continue;
        }
        let found = comments(range.unwrap_or(""));
        for comment in &found {
            out.push('\n');
            out.push_str(comment);
        }
        if !found.is_empty() {
            out.push('\n');
        }
    }
    out
}

/// `text` without the comments `comments` finds, its inner lines left blank
/// dropped: `" {\n    // a\n    "` is `" {\n    "`.
fn without_comments(text: &str, comments: &dyn Fn(&str) -> Vec<String>) -> String {
    let mut rest = text.to_string();
    let mut at = 0;
    for comment in comments(text) {
        if let Some(found) = rest[at..].find(&comment) {
            rest.replace_range(at + found..at + found + comment.len(), "");
            at += found;
        }
    }
    let lines: Vec<&str> = rest.split('\n').collect();
    let last = lines.len() - 1;
    let kept: Vec<&str> = lines
        .iter()
        .enumerate()
        .filter(|(index, line)| *index == 0 || *index == last || !line.trim().is_empty())
        .map(|(index, line)| if index < last { line.trim_end() } else { line })
        .collect();
    kept.join("\n")
}

/// A mechanical edit. `span` is the byte range the edit applies to; for
/// `Insert` it is the range the text goes before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fix {
    pub kind: FixKind,
    pub span: Span,
    pub text: String,
    pub confidence: Confidence,
    /// The file a [`FixKind::Create`] fix writes, relative to the package
    /// root; `None` for an edit of an existing file.
    pub path: Option<String>,
}

impl Fix {
    pub fn insert(at: Span, text: impl Into<String>) -> Fix {
        Fix {
            kind: FixKind::Insert,
            span: at,
            text: text.into(),
            confidence: Confidence::Certain,
            path: None,
        }
    }

    pub fn replace(span: Span, text: impl Into<String>) -> Fix {
        Fix {
            kind: FixKind::Replace,
            span,
            text: text.into(),
            confidence: Confidence::Certain,
            path: None,
        }
    }

    #[must_use]
    pub fn delete(span: Span) -> Fix {
        Fix {
            kind: FixKind::Delete,
            span,
            text: String::new(),
            confidence: Confidence::Certain,
            path: None,
        }
    }

    /// A fix that writes `path` with `text`. The span is dummy: the file does
    /// not exist yet, so there is nothing in it to point at.
    #[must_use]
    pub fn create(path: impl Into<String>, text: impl Into<String>) -> Fix {
        Fix {
            kind: FixKind::Create,
            span: Span::DUMMY,
            text: text.into(),
            confidence: Confidence::Certain,
            path: Some(path.into()),
        }
    }

    /// Downgrade to a suggestion the user should confirm.
    #[must_use]
    pub fn likely(mut self) -> Fix {
        self.confidence = Confidence::Likely;
        self
    }
}

#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub code: Code,
    pub severity: Severity,
    pub message: String,
    /// The message in the compiler's own words, if `message` may hold what a tool or a
    /// `build.shiba` printed. No form shows it: it is for a report that may not repeat that.
    pub own_words: Option<String>,
    /// Primary span first, each with an optional label.
    pub spans: Vec<(Span, Option<String>)>,
    /// Code-specific fields, flattened at the top level of the JSON form.
    pub extra: Map<String, Value>,
    pub fixes: Vec<Fix>,
    /// Index of the diagnostic that caused this one, if any.
    pub caused_by: Option<usize>,
}

impl Diagnostic {
    pub fn new(
        code: Code,
        severity: Severity,
        span: Span,
        message: impl Into<String>,
    ) -> Diagnostic {
        Diagnostic {
            code,
            severity,
            message: message.into(),
            own_words: None,
            spans: vec![(span, None)],
            extra: Map::new(),
            fixes: Vec::new(),
            caused_by: None,
        }
    }

    pub fn error(code: Code, span: Span, message: impl Into<String>) -> Diagnostic {
        Diagnostic::new(code, Severity::Error, span, message)
    }

    pub fn warning(code: Code, span: Span, message: impl Into<String>) -> Diagnostic {
        Diagnostic::new(code, Severity::Warning, span, message)
    }

    pub fn note(code: Code, span: Span, message: impl Into<String>) -> Diagnostic {
        Diagnostic::new(code, Severity::Note, span, message)
    }

    /// Label the primary span.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Diagnostic {
        if let Some(first) = self.spans.first_mut() {
            first.1 = Some(label.into());
        }
        self
    }

    /// Add a secondary span with a label.
    #[must_use]
    pub fn with_span(mut self, span: Span, label: impl Into<String>) -> Diagnostic {
        self.spans.push((span, Some(label.into())));
        self
    }

    #[must_use]
    pub fn with_fix(mut self, fix: Fix) -> Diagnostic {
        self.fixes.push(fix);
        self
    }

    #[must_use]
    pub fn with_own_words(mut self, text: impl Into<String>) -> Diagnostic {
        self.own_words = Some(text.into());
        self
    }

    #[must_use]
    pub fn with_extra(mut self, key: impl Into<String>, value: impl Into<Value>) -> Diagnostic {
        self.extra.insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn caused_by(mut self, index: usize) -> Diagnostic {
        self.caused_by = Some(index);
        self
    }

    #[must_use]
    pub fn primary_span(&self) -> Span {
        self.spans.first().map_or(Span::dummy(), |(span, _)| *span)
    }

    /// The first fix that may be applied without judgement.
    #[must_use]
    pub fn certain_fix(&self) -> Option<&Fix> {
        self.fixes
            .iter()
            .find(|fix| fix.confidence == Confidence::Certain)
    }
}

/// The `W0008` idioms whose rewrite keeps behaviour; with every
/// `W0006`, builds accept them without a word (`--canonical` shows them).
pub const ACCEPTED_IDIOMS: &[&str] = &[
    "question_mark",
    "map_err",
    "ok_or",
    "ok_or_else",
    "unwrap_or",
    "unwrap_or_else",
    "unwrap_or_default",
    "if_let",
    "let_else",
    "while_let",
    "bool_match",
    "string_literal",
    "clone",
    "match_as_str",
    "as_str_arg",
    "owned_copy",
    "for_range",
    "for_iter",
    "retain",
    "position",
    "assign_op",
    "guard_deref",
    "byte_literal",
    "forward_fn",
    "json_value",
    "json_literal",
    "closure_annotation",
];

/// Whether `diag` is a spelling or idiom builds accept silently: any `W0006`,
/// or an [`ACCEPTED_IDIOMS`] `W0008` with no likely fix.
#[must_use]
pub fn is_accepted(diag: &Diagnostic) -> bool {
    if diag.code == codes::W0006 {
        return true;
    }
    diag.code == codes::W0008
        && diag
            .extra
            .get("idiom")
            .and_then(Value::as_str)
            .is_some_and(|idiom| ACCEPTED_IDIOMS.contains(&idiom))
        && diag
            .fixes
            .iter()
            .all(|fix| fix.confidence == Confidence::Certain)
}

fn usable(sm: &SourceMap, span: Span) -> bool {
    !span.is_dummy() && (span.file.0 as usize) < sm.files().len()
}

/// The SPEC §11.2 JSON object for one diagnostic.
#[must_use]
pub fn render_json(diag: &Diagnostic, sm: &SourceMap) -> Value {
    let mut obj = Map::new();
    obj.insert("code".into(), Value::String(diag.code.0.into()));
    obj.insert(
        "severity".into(),
        Value::String(diag.severity.as_str().into()),
    );
    obj.insert("message".into(), Value::String(diag.message.clone()));

    let spans: Vec<Value> = diag
        .spans
        .iter()
        .map(|(span, _)| {
            let mut s = Map::new();
            if usable(sm, *span) {
                let loc = sm.lookup(*span);
                s.insert("file".into(), Value::String(sm.path_str(span.file)));
                s.insert("start".into(), Value::from(span.lo));
                s.insert("end".into(), Value::from(span.hi));
                s.insert("line".into(), Value::from(loc.line));
                s.insert("col".into(), Value::from(loc.col));
            } else {
                s.insert("file".into(), Value::String("<unknown>".into()));
                s.insert("start".into(), Value::from(0));
                s.insert("end".into(), Value::from(0));
                s.insert("line".into(), Value::from(0));
                s.insert("col".into(), Value::from(0));
            }
            Value::Object(s)
        })
        .collect();
    obj.insert("spans".into(), Value::Array(spans));

    for (key, value) in &diag.extra {
        obj.insert(key.clone(), value.clone());
    }

    // A likely fix is shown only when there is no certain one.
    if let Some(fix) = diag.certain_fix().or_else(|| diag.fixes.first()) {
        let edit = |fix: &Fix| {
            let mut f = Map::new();
            f.insert("kind".into(), Value::String(fix.kind.as_str().into()));
            f.insert("at".into(), Value::from(fix.span.lo));
            f.insert("text".into(), Value::String(fix.text.clone()));
            if let Some(path) = &fix.path {
                f.insert("path".into(), Value::String(path.clone()));
            } else if fix.span.file != diag.primary_span().file && usable(sm, fix.span) {
                // `at` is in another file than `spans[0]`.
                f.insert("file".into(), Value::String(sm.path_str(fix.span.file)));
            }
            f
        };
        let mut f = edit(fix);
        f.insert(
            "confidence".into(),
            Value::String(fix.confidence.as_str().into()),
        );
        obj.insert("fix".into(), Value::Object(f));
        // A fix made of several edits lists them all, `fix` being the first.
        let certain: Vec<Value> = diag
            .fixes
            .iter()
            .filter(|fix| fix.confidence == Confidence::Certain)
            .map(|fix| Value::Object(edit(fix)))
            .collect();
        if certain.len() > 1 {
            obj.insert("fixes".into(), Value::Array(certain));
        }
    }

    obj.insert(
        "explain".into(),
        Value::String(format!("shibac explain {}", diag.code.0)),
    );
    Value::Object(obj)
}

/// rustc-style rendering: header, location, source line, carets, labels, notes
/// and the certain fix as `help:`.
pub fn render_human(diag: &Diagnostic, sm: &SourceMap) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{}[{}]: {}\n",
        diag.severity.as_str(),
        diag.code.0,
        clean(&diag.message)
    ));

    if let Some((primary, label)) = diag.spans.first() {
        if usable(sm, *primary) {
            let loc = sm.lookup(*primary);
            let path = sm.path_str(primary.file);
            let path = clean(&path);
            let width = loc.line.to_string().len();
            let pad = " ".repeat(width);
            out.push_str(&format!(
                "{}--> {}:{}:{}\n",
                " ".repeat(width + 1),
                path,
                loc.line,
                loc.col
            ));
            out.push_str(&format!("{pad} |\n"));
            let line_text = sm.line_text(primary.file, loc.line);
            out.push_str(&format!("{:>width$} | {}\n", loc.line, clean(line_text)));
            let before: String = line_text
                .chars()
                .take((loc.col as usize).saturating_sub(1))
                .collect();
            // Tabs are copied so the caret lines up under any tab stop.
            let indent: String = before
                .chars()
                .flat_map(|c| match c {
                    '\t' => "\t".chars().collect::<Vec<_>>(),
                    c => vec![' '; shown_width(c)],
                })
                .collect();
            let rest: usize = line_text
                .chars()
                .skip(before.chars().count())
                .map(shown_width)
                .sum();
            let span_cols: usize = sm
                .snippet(*primary)
                .chars()
                .take_while(|c| *c != '\n')
                .map(shown_width)
                .sum();
            let caret_len = span_cols.min(rest).max(1);
            out.push_str(&format!("{pad} | {}{}\n", indent, "^".repeat(caret_len)));
            if let Some(label) = label {
                out.push_str(&format!("{pad} | {indent}{}\n", clean(label)));
            }
            for (span, label) in diag.spans.iter().skip(1) {
                if let (Some(label), true) = (label, usable(sm, *span)) {
                    let l = sm.lookup(*span);
                    out.push_str(&format!(
                        "{pad} = note: {} ({}:{}:{})\n",
                        clean(label),
                        clean(&sm.path_str(span.file)),
                        l.line,
                        l.col
                    ));
                }
            }
            out.push_str(&format!("{pad} |\n"));
        }
    }

    for (key, value) in &diag.extra {
        let text = match value {
            Value::String(s) => s.clone(),
            Value::Array(items) => items
                .iter()
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect::<Vec<_>>()
                .join(", "),
            other => other.to_string(),
        };
        // `note` is the key for a plain note; any other key names the field.
        if key == "note" {
            out.push_str(&format!("  = note: {}\n", clean(&text)));
        } else {
            out.push_str(&format!("  = note: {}: {}\n", clean(key), clean(&text)));
        }
    }

    // The fix the tools apply; failing that, the first suggestion.
    let certain: Vec<&Fix> = diag
        .fixes
        .iter()
        .filter(|fix| fix.confidence == Confidence::Certain)
        .collect();
    let shown = if certain.is_empty() {
        diag.fixes.iter().take(1).collect()
    } else {
        certain
    };
    for fix in shown {
        out.push_str(&render_help(fix));
    }
    out.push_str(&format!("  = explain: shibac explain {}\n", diag.code.0));
    out
}

/// For a reader that pays by the word: `path:line:col: severity[code]: message`, then the notes
/// and the fix. Diagnostics that differ only in their place are one, with the others' places.
/// Paths are relative to the first of `bases` that holds them.
#[must_use]
pub fn render_short(diags: &[&Diagnostic], sm: &SourceMap, bases: &[PathBuf]) -> String {
    const MOST: usize = 10;
    let place = |span: Span, from: Option<Span>| {
        if !usable(sm, span) {
            return "<unknown>".to_string();
        }
        let loc = sm.lookup(span);
        if from.is_some_and(|from| from.file == span.file) {
            return format!("{}:{}", loc.line, loc.col);
        }
        let path = sm.path(span.file);
        let path = relative(path, bases);
        format!(
            "{}:{}:{}",
            clean_line(&path.to_string_lossy()),
            loc.line,
            loc.col
        )
    };
    let mut all: Vec<(String, Vec<Span>)> = Vec::new();
    let mut known: HashMap<(String, Option<FileId>), usize> = HashMap::new();
    for diag in diags {
        let first = diag.primary_span();
        // Whether the text has places of its file: then it is not another file's.
        let mut placed = false;
        let mut text = format!(
            ": {}[{}]: {}\n",
            diag.severity.as_str(),
            diag.code.0,
            indented(&diag.message)
        );
        let own = diag.spans.first().and_then(|(_, label)| label.as_ref());
        if let Some(label) = own.filter(|label| !diag.message.contains(label.as_str())) {
            // `E0409` says it in the message.
            if diag.code != codes::E0409 {
                text.push_str(&format!("  {}\n", indented(label)));
            }
        }
        for (span, label) in diag.spans.iter().skip(1) {
            if let Some(label) = label {
                placed = true;
                let at = place(*span, Some(first));
                text.push_str(&format!("  {at}: {}\n", indented(label)));
            }
        }
        for (key, value) in &diag.extra {
            // Only what a machine sorts by.
            if key == "idiom" || key == "spelling" {
                continue;
            }
            let value = match value {
                Value::String(text) => text.clone(),
                Value::Array(items) => (items.iter())
                    .map(|item| item.as_str().map_or_else(|| item.to_string(), String::from))
                    .collect::<Vec<_>>()
                    .join(", "),
                other => other.to_string(),
            };
            text.push_str(&format!("  {}: {}\n", clean_line(key), indented(&value)));
        }
        let certain = |fix: &&Fix| fix.confidence == Confidence::Certain;
        let mut fixes: Vec<&Fix> = diag.fixes.iter().filter(certain).collect();
        if fixes.is_empty() {
            fixes.extend(diag.fixes.first());
        }
        for fix in fixes {
            let head = match fix.confidence {
                Confidence::Certain => "fix",
                Confidence::Likely => "maybe",
            };
            let old = if usable(sm, fix.span) {
                sm.snippet(fix.span)
            } else {
                ""
            };
            let mut long = false;
            let old = if old.contains('\n') || old.chars().count() > 60 {
                long = true;
                String::new()
            } else {
                format!(" `{}`", clean(old))
            };
            let what = match fix.kind {
                FixKind::Delete => format!("delete{old}"),
                FixKind::Insert => format!("insert `{}`", indented(fix.text.trim_end())),
                FixKind::Create => format!("create it with `{}`", indented(fix.text.trim_end())),
                FixKind::Replace => {
                    format!("replace{old} with `{}`", indented(fix.text.trim_end()))
                }
            };
            let at = match &fix.path {
                Some(path) => format!(" in {}", clean_line(path)),
                None if long => {
                    placed = true;
                    let end = Span {
                        lo: fix.span.hi,
                        ..fix.span
                    };
                    format!(
                        " from {} to {}",
                        place(fix.span, Some(first)),
                        place(end, Some(fix.span))
                    )
                }
                None if fix.span.file == first.file && fix.span.lo == first.lo => String::new(),
                None => {
                    placed = true;
                    format!(" at {}", place(fix.span, Some(first)))
                }
            };
            text.push_str(&format!("  {head}: {what}{at}\n"));
        }
        let next = all.len();
        match known.entry((text, placed.then_some(first.file))) {
            Entry::Occupied(found) => all[*found.get()].1.push(first),
            Entry::Vacant(new) => {
                all.push((new.key().0.clone(), vec![first]));
                new.insert(next);
            }
        }
    }
    let mut out = String::new();
    for (text, spans) in all {
        out.push_str(&format!("{}{text}", place(spans[0], None)));
        if spans.len() > 1 {
            let mut last = spans[0];
            let mut places = Vec::new();
            for span in spans.iter().skip(1).take(MOST) {
                places.push(place(*span, Some(last)));
                last = *span;
            }
            let more = spans.len().saturating_sub(MOST + 1);
            let more = if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            };
            out.push_str(&format!("  also at {}{more}\n", places.join(", ")));
        }
    }
    out
}

/// `path` from the first of `bases` that holds it.
#[must_use]
pub fn relative<'p>(path: &'p Path, bases: &[PathBuf]) -> &'p Path {
    let mut inside = bases.iter().filter_map(|base| path.strip_prefix(base).ok());
    inside.next().unwrap_or(path)
}

/// [`clean`], with the lines after the first set in.
fn indented(text: &str) -> String {
    clean(text).replace('\n', "\n    ")
}

/// [`clean`] on one line.
fn clean_line(text: &str) -> String {
    clean(text).replace('\n', "\\n")
}

/// `text` with control characters other than newline and tab spelled `\xNN`,
/// so an untrusted string cannot drive the terminal.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.replace("\r\n", "\n").chars() {
        if c.is_control() && c != '\n' && c != '\t' {
            out.push_str(&format!("\\x{:02x}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

/// The `help:` lines of one fix.
fn render_help(fix: &Fix) -> String {
    let head = match fix.confidence {
        Confidence::Certain => "help",
        Confidence::Likely => "help (suggestion)",
    };
    let text = clean(fix.text.trim_end());
    if fix.kind == FixKind::Delete {
        return format!("{head}: delete this\n");
    }
    let verb = if fix.kind == FixKind::Insert {
        "insert"
    } else {
        "replace with"
    };
    if text.contains('\n') {
        let body: String = text.lines().map(|line| format!("    {line}\n")).collect();
        format!("{head}: {verb}:\n{body}")
    } else {
        format!("{head}: {verb} `{}`\n", text.trim())
    }
}

/// Columns `c` takes in a printed source line, where [`clean`] spells a
/// control character `\\xNN`.
fn shown_width(c: char) -> usize {
    if c.is_control() && c != '\t' {
        4
    } else {
        char_width(c)
    }
}

/// Terminal columns of one char: 0 for combining marks, 2 for wide ones.
fn char_width(c: char) -> usize {
    let u = c as u32;
    match u {
        0x300..=0x36f | 0x200b..=0x200f | 0xfe00..=0xfe0f => 0,
        0x1100..=0x115f
        | 0x2e80..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe6f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1f64f
        | 0x1f900..=0x1f9ff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

/// `E0313` at `span`, which Rust reads as the rest of the line above.
#[must_use]
pub fn continued_line(span: Span, message: &str) -> Diagnostic {
    Diagnostic::error(codes::E0313, span, message).with_extra(
        "note",
        "to continue the line above, move the operator or `[` to its end; for a new \
         expression, write this one in parentheses",
    )
}

/// Collects diagnostics for one compilation.
#[derive(Debug, Default, Clone)]
pub struct ErrorSink {
    diags: Vec<Diagnostic>,
    error_count: usize,
}

impl ErrorSink {
    #[must_use]
    pub fn new() -> ErrorSink {
        ErrorSink::default()
    }

    pub fn emit(&mut self, diag: Diagnostic) {
        if diag.severity == Severity::Error {
            self.error_count += 1;
        }
        self.diags.push(diag);
    }

    pub fn error(&mut self, code: Code, span: Span, message: impl Into<String>) {
        self.emit(Diagnostic::error(code, span, message));
    }

    pub fn warning(&mut self, code: Code, span: Span, message: impl Into<String>) {
        self.emit(Diagnostic::warning(code, span, message));
    }

    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.error_count > 0
    }

    #[must_use]
    pub fn error_count(&self) -> usize {
        self.error_count
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.diags.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.diags.is_empty()
    }

    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diags
    }

    pub fn extend(&mut self, other: impl IntoIterator<Item = Diagnostic>) {
        for diag in other {
            self.emit(diag);
        }
    }

    /// Drop the lexer's `leading-operator` at `lo`: a statement starts there.
    pub fn retract_spelling(&mut self, lo: u32) {
        let found = (self.diags.iter()).position(|diag| {
            diag.code == codes::W0006
                && diag.primary_span().lo == lo
                && (diag.extra.get("spelling")).is_some_and(|name| name == "leading-operator")
        });
        if let Some(at) = found {
            self.diags.remove(at);
        }
    }

    /// Drop each error from `from` on that an earlier one says of the same place.
    pub fn drop_repeats(&mut self, from: usize) {
        for diag in self.diags.split_off(from) {
            let error = diag.severity == Severity::Error;
            self.error_count -= usize::from(error);
            let repeat = error
                && self.diags.iter().any(|old| {
                    old.code == diag.code
                        && old.message == diag.message
                        && old.primary_span() == diag.primary_span()
                });
            if !repeat {
                self.emit(diag);
            }
        }
    }

    /// Remove and return every diagnostic, resetting the error count.
    pub fn take(&mut self) -> Vec<Diagnostic> {
        self.error_count = 0;
        std::mem::take(&mut self.diags)
    }

    /// Order by pass, then by dependency (causes before dependents), then by span.
    pub fn sort(&mut self) {
        let depths: Vec<usize> = (0..self.diags.len())
            .map(|i| dependency_depth(&self.diags, i))
            .collect();
        let mut keyed: Vec<(u8, usize, u32, u32, Diagnostic)> = self
            .diags
            .drain(..)
            .enumerate()
            .map(|(i, diag)| {
                let span = diag.primary_span();
                (pass_rank(diag.code), depths[i], span.file.0, span.lo, diag)
            })
            .collect();
        keyed.sort_by_key(|(rank, depth, file, lo, _)| (*rank, *depth, *file, *lo));
        self.diags = keyed.into_iter().map(|(.., diag)| diag).collect();
    }
}

/// Diagnostics are ordered by the pass that produced them.
fn pass_rank(code: Code) -> u8 {
    let s = code.0.as_bytes();
    if s.len() < 3 {
        return 6;
    }
    match s[0] {
        b'E' => match &s[1..3] {
            b"00" | b"01" | b"09" | b"10" => 0,
            b"02" | b"03" | b"04" => 1,
            b"05" | b"06" | b"07" => 2,
            b"08" => 3,
            _ => 6,
        },
        b'W' => 4,
        b'P' => 5,
        _ => 6,
    }
}

fn dependency_depth(diags: &[Diagnostic], index: usize) -> usize {
    let mut depth = 0;
    let mut cursor = diags[index].caused_by;
    while let Some(parent) = cursor {
        depth += 1;
        if depth > 32 || parent >= diags.len() || parent == index {
            break;
        }
        cursor = diags[parent].caused_by;
    }
    depth
}

/// The Levenshtein distance between two names, in characters: how "did you
/// mean" suggestions rank candidates.
#[must_use]
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0; b.len() + 1];
    for (i, from) in a.iter().enumerate() {
        current[0] = i + 1;
        for (j, to) in b.iter().enumerate() {
            let cost = usize::from(from != to);
            current[j + 1] = (previous[j] + cost)
                .min(previous[j + 1] + 1)
                .min(current[j] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()]
}

/// How far `candidate` is from `lookup`, as rustc ranks method typos: edit
/// distance where an exact substring (`len` in `lenght`) is nearly a match.
/// `None` beyond `max(len, 3) / 3` edits.
#[must_use]
pub fn similar_name(lookup: &str, candidate: &str) -> Option<usize> {
    let limit = (lookup.chars().count().max(3)) / 3;
    if lookup.eq_ignore_ascii_case(candidate) {
        return Some(0);
    }
    let n = lookup.chars().count();
    let m = candidate.chars().count();
    let len_diff = n.abs_diff(m);
    let big = n * 2 < m || m * 2 < n;
    let score = edit_distance(lookup, candidate).saturating_sub(len_diff);
    let score = if score == 0 && len_diff > 0 && !big {
        1
    } else if big {
        score + len_diff
    } else {
        score + len_diff.div_ceil(2)
    };
    (score <= limit).then_some(score)
}

/// How far the name `candidate` is from `written`, if near enough to propose it: one edit, or
/// two if the longer one has six characters. Two letters in the wrong order are one.
#[must_use]
pub fn near_name(written: &str, candidate: &str) -> Option<usize> {
    let distance = edit_distance(written, candidate);
    let count = written.chars().count();
    let longer = count.max(candidate.chars().count());
    let sorted = |text: &str| {
        let mut chars: Vec<char> = text.chars().collect();
        chars.sort_unstable();
        chars
    };
    let turned = distance == 2 && count > 2 && sorted(written) == sorted(candidate);
    let distance = if turned { 1 } else { distance };
    (distance <= if longer < 6 { 1 } else { 2 } && distance < count).then_some(distance)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_proposed_only_if_near() {
        assert_eq!(near_name("foo", "todo"), None);
        assert_eq!(near_name("prnt", "print"), Some(1));
        assert_eq!(near_name("flie", "file"), Some(1));
        assert_eq!(near_name("lenght", "length"), Some(1));
        assert_eq!(near_name("a", "b"), None);
        assert_eq!(near_name("cuont_all", "count_al"), None);
        assert_eq!(near_name("conut", "count"), Some(1));
        assert_eq!(near_name("leth", "length"), Some(2));
    }

    #[test]
    fn a_short_report_says_the_same_thing_once() {
        let mut sm = SourceMap::new();
        let file = sm.add_file("/p/src/main.shiba", "let a = b\nlet c = b\nlet d = e\n");
        let at = |lo| Span {
            file,
            lo,
            hi: lo + 1,
        };
        let name = |lo, name: &str| {
            Diagnostic::error(codes::E0409, at(lo), format!("cannot find `{name}`"))
        };
        let last = name(28, "e").with_fix(Fix::replace(at(28), "f").likely());
        let all = [name(8, "b"), name(18, "b"), last];
        let all: Vec<&Diagnostic> = all.iter().collect();
        assert_eq!(
            render_short(&all, &sm, &[PathBuf::from("/p")]),
            "src/main.shiba:1:9: error[E0409]: cannot find `b`\n  also at 2:9\n\
             src/main.shiba:3:9: error[E0409]: cannot find `e`\n  maybe: replace `e` with `f`\n"
        );
    }

    #[test]
    fn a_short_report_keeps_the_places_of_each_file() {
        let mut sm = SourceMap::new();
        let text = "let v = 1\nuse(v)\nuse(v)\n";
        let files = [
            sm.add_file("/p/a.shiba", text),
            sm.add_file("/p/b.shiba", text),
        ];
        let all = files.map(|file| {
            let at = |lo, hi| Span { file, lo, hi };
            Diagnostic::error(codes::E0801, at(21, 22), "use of moved value: `v`")
                .with_span(at(14, 15), "value moved here")
                .with_fix(Fix::replace(at(10, 23), "use(&v)"))
        });
        let all: Vec<&Diagnostic> = all.iter().collect();
        let of = |name: &str| {
            format!(
                "{name}:3:5: error[E0801]: use of moved value: `v`\n  2:5: value moved here\n  \
                 fix: replace with `use(&v)` from 2:1 to 3:7\n"
            )
        };
        assert_eq!(
            render_short(&all, &sm, &[PathBuf::from("/p")]),
            of("a.shiba") + &of("b.shiba")
        );
    }

    #[test]
    fn every_rust_alias_names_a_shiba_code_and_shadows_none() {
        for (rust, shiba) in RUST_ALIASES {
            assert!(explain(shiba).is_some(), "{rust} -> {shiba}");
            assert!(explain(rust).is_none(), "{rust} is a shiba code");
        }
    }

    #[test]
    fn a_title_is_the_first_sentence() {
        assert_eq!(title("One thing. More.\n\nWrong:"), "One thing.");
        assert_eq!(title("No stop\n\nx"), "No stop");
    }

    fn fixture() -> (SourceMap, Diagnostic) {
        let mut sm = SourceMap::new();
        let file = sm.add_file("src/main.shiba", "fn main() {\n    match x {\n    }\n}\n");
        let span = Span::new(file, 16, 25);
        let diag = Diagnostic::error(codes::E0330, span, "non-exhaustive match")
            .with_label("patterns not covered")
            .with_extra("missing", serde_json::json!(["Shape::Empty"]))
            .with_fix(Fix::insert(
                Span::new(file, 25, 25),
                "    Shape::Empty => { todo() }\n",
            ));
        (sm, diag)
    }

    #[test]
    fn a_source_mark_moves_with_its_fix() {
        let file = SourceMap::new().add_file("a.shiba", "");
        let text = format!("let {} = ", source_mark(Span::new(file, 14, 21)));
        let relative = relative_source_marks(&text, 4);
        assert_eq!(
            fill_source_marks(&relative, "let x = match Some(a) {", 4),
            "let Some(a) = "
        );
        // Two bytes further down, as after an edit above the body.
        assert_eq!(
            fill_source_marks(&relative, "  let x = match Some(a) {", 6),
            "let Some(a) = "
        );
    }

    #[test]
    fn a_comments_mark_keeps_the_comments_of_its_range() {
        let file = SourceMap::new().add_file("a.shiba", "");
        let text = format!(" else {{ {}", comments_mark(Span::new(file, 10, 20)));
        let relative = relative_source_marks(&text, 4);
        let found = |range: &str| vec![format!("// {}", range.trim())];
        assert_eq!(
            fill_source_marks_with(&relative, "0123456789  keep me  ", 4, &found),
            " else { \n// keep me\n"
        );
        assert_eq!(
            fill_source_marks(&relative, "0123456789  keep me  ", 4),
            " else { "
        );
    }

    #[test]
    fn explain_has_text_for_every_code() {
        assert!(explain("E0330").unwrap().contains("match"));
        assert!(explain("E0000").is_none());
        for (code, text) in all_codes() {
            assert!(!text.is_empty(), "{code} has no explain text");
            assert_eq!(explain(code), Some(*text));
        }
    }

    #[test]
    fn table_is_sorted_and_well_formed() {
        let mut previous = "";
        for &(code, _) in all_codes() {
            assert!(code > previous, "codes out of order at {code}");
            previous = code;
            assert!(code.len() == 5, "{code} is not five characters");
            assert!(
                code.starts_with('E') || code.starts_with('P') || code.starts_with('W'),
                "{code} has an unknown prefix"
            );
        }
    }

    #[test]
    fn every_planned_code_exists() {
        // Every code named in SPEC.md, kept as a literal list so the test does
        // not read the file at run time.
        const PLANNED: &[&str] = &[
            "E0001", "E0002", "E0003", "E0004", "E0005", "E0006", "E0010", "E0011", "E0101",
            "E0201", "E0310", "E0311", "E0320", "E0330", "E0331", "E0332", "E0333", "E0334",
            "E0335", "E0336", "E0402", "E0403", "E0404", "E0405", "E0406", "E0407", "E0408",
            "E0409", "E0410", "E0411", "E0501", "E0502", "E0503", "E0601", "E0701", "E0702",
            "E0703", "E0704", "E0705", "E0706", "E0710", "E0712", "E0713", "E0714", "E0715",
            "E0716", "E0717", "E0718", "E0719", "E0720", "E0721", "E0722", "E0723", "E0724",
            "E0725", "E0726", "E0730", "E0731", "E0732", "E0752", "E0801", "E0802", "E0803",
            "E0804", "E0805", "E0806", "E0807", "E0808", "E0809", "E0901", "E1001", "E1002",
            "E1003", "E1004", "E1005", "E1006", "E1007", "E1008", "E1010", "P0001", "P0002",
            "P0003", "P0004", "P0005", "P0006", "P0007", "W0001",
        ];
        for code in PLANNED {
            assert!(explain(code).is_some(), "{code} is missing from codes");
        }
    }

    #[test]
    fn json_render_matches_spec_shape() {
        let (sm, diag) = fixture();
        let value = render_json(&diag, &sm);
        insta::assert_snapshot!("json", serde_json::to_string_pretty(&value).unwrap());
        assert_eq!(value["code"], "E0330");
        assert_eq!(value["severity"], "error");
        assert_eq!(value["spans"][0]["file"], "src/main.shiba");
        assert_eq!(value["spans"][0]["line"], 2);
        assert_eq!(value["spans"][0]["col"], 5);
        assert_eq!(value["missing"][0], "Shape::Empty");
        assert_eq!(value["fix"]["kind"], "insert");
        assert_eq!(value["explain"], "shibac explain E0330");
    }

    #[test]
    fn human_render_has_carets_and_help() {
        let (sm, diag) = fixture();
        insta::assert_snapshot!("human", render_human(&diag, &sm));
    }

    #[test]
    fn sink_counts_and_sorts() {
        let mut sink = ErrorSink::new();
        let file = FileId(0);
        sink.emit(Diagnostic::error(
            codes::E0710,
            Span::new(file, 20, 21),
            "mismatched types",
        ));
        sink.emit(Diagnostic::error(
            codes::E0409,
            Span::new(file, 10, 12),
            "cannot find value",
        ));
        sink.warning(codes::W0001, Span::new(file, 30, 31), "unreachable");
        sink.emit(
            Diagnostic::error(codes::E0713, Span::new(file, 5, 6), "wrong arity").caused_by(0),
        );
        assert!(sink.has_errors());
        assert_eq!(sink.error_count(), 3);
        sink.sort();
        let codes: Vec<&str> = sink.diagnostics().iter().map(|d| d.code.0).collect();
        // resolve (E04) before typeck (E07); the dependent E0713 sorts after its cause.
        assert_eq!(codes, ["E0409", "E0710", "E0713", "W0001"]);
        let taken = sink.take();
        assert_eq!(taken.len(), 4);
        assert!(!sink.has_errors());
    }

    #[test]
    fn fix_confidence_selects_first_certain() {
        let file = FileId(0);
        let diag = Diagnostic::error(codes::E0801, Span::new(file, 0, 1), "use after move")
            .with_fix(Fix::replace(Span::new(file, 0, 1), "x.clone()").likely())
            .with_fix(Fix::replace(Span::new(file, 2, 3), "y"));
        assert_eq!(diag.certain_fix().unwrap().text, "y");
        assert!(Fix::delete(Span::new(file, 0, 0)).text.is_empty());
    }

    #[test]
    fn fe_carets_follow_tabs_and_wide_chars() {
        let mut sm = SourceMap::new();
        let text = "\tlet s = \"\u{65e5}\u{672c}\" + @\n";
        let file = sm.add_file("a.shiba", text);
        let at = text.find('@').unwrap() as u32;
        let diag = Diagnostic::error(codes::E0005, Span::new(file, at, at + 1), "x");
        let out = render_human(&diag, &sm);
        let caret = out.lines().find(|l| l.contains('^')).unwrap();
        // One tab, then 17 columns before `@`: the wide chars take two each.
        let before = &caret[caret.find("| ").unwrap() + 2..caret.find('^').unwrap()];
        assert_eq!(before, "\t".to_string() + &" ".repeat(17));
    }

    #[test]
    fn human_render_escapes_control_characters() {
        let mut sm = SourceMap::new();
        let file = sm.add_file("a\u{1b}.shiba", "x\n");
        let span = Span::new(file, 0, 1);
        let diag = Diagnostic::error(codes::E1002, span, "name `\u{1b}[31m`\r\u{9b}\n\tok")
            .with_label("l\u{7}")
            .with_span(span, "n\u{1b}")
            .with_extra("missing", serde_json::json!("v\u{1b}"))
            .with_fix(Fix::replace(span, "a\u{1b}\r\nb"));
        let out = render_human(&diag, &sm);
        assert!(
            !out.chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t'),
            "{out:?}"
        );
        assert!(out.contains("name `\\x1b[31m`\\x0d\\x9b\n\tok"), "{out:?}");
        assert!(out.contains("a\\x1b.shiba"), "{out:?}");
        assert!(out.contains("    a\\x1b\n    b\n"), "{out:?}");
    }

    #[test]
    fn human_render_escapes_the_source_line_and_keeps_carets_aligned() {
        let mut sm = SourceMap::new();
        let text = "\ta\u{1b}b\r c\u{9b}@\u{7}\n";
        let file = sm.add_file("a.shiba", text);
        let at = text.find('@').unwrap() as u32;
        let diag = Diagnostic::error(codes::E0005, Span::new(file, at, at + 2), "x");
        let out = render_human(&diag, &sm);
        assert!(out.contains("| \ta\\x1bb\\x0d c\\x9b@\\x07\n"), "{out:?}");
        // One tab, then the 16 columns before `@`; `@` and `\x07` are five.
        let caret = format!("| \t{}^^^^^\n", " ".repeat(16));
        assert!(out.contains(&caret), "{out:?}");
    }
}
