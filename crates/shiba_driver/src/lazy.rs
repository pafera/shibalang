//! Which std modules a build loads.
//!
//! A std module (a file or directory right under `std/src`) is parsed only
//! when something loaded names it: a `std::m` path, an identifier its traits
//! declare (a trait name or a trait method, since a method call needs no
//! `use`), or nothing at all for a "core" module, whose impls add to types
//! and traits it does not define (`impl char`, `impl Clone for (A, B)`).
//! The scan reads words the way the lexer does, so comments and strings
//! name nothing; `tests::lazy_*` hold it to the lexer and the parser.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use rustc_hash::{FxHashMap, FxHashSet};

use sha2::{Digest, Sha256};

use crate::source::{PackageFile, PackageSource};

/// A token, as far as the scan needs one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tok<'t> {
    /// An identifier or keyword.
    Word(&'t str),
    ColonColon,
    Open(u8),
    Close(u8),
    Amp,
    /// `&&T`: one token, so `head` must read it as two references.
    AndAnd,
    Star,
    Comma,
    Lifetime,
    Newline,
    Other,
}

/// The tokens of `text`, less comments and literals.
pub(crate) fn tokens(text: &str) -> Vec<Tok<'_>> {
    let bytes = text.as_bytes();
    let ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut out = Vec::with_capacity(text.len() / 8);
    let mut at = 0;
    // Where the last scanned gap ends and its answer, which every line break in it shares.
    let mut gap = (0, false);
    // Past a string body from `at`, just past the opening quote.
    let string = |mut at: usize| {
        while at < bytes.len() {
            match bytes[at] {
                b'"' => return at + 1,
                b'\\' if bytes.get(at + 1) == Some(&b'\r') && bytes.get(at + 2) == Some(&b'\n') => {
                    at += 3;
                }
                b'\\' => at += 2,
                _ => at += 1,
            }
        }
        bytes.len()
    };
    while at < bytes.len() {
        let byte = bytes[at];
        match byte {
            b'\n' => {
                at += 1;
                if at > gap.0 {
                    gap = continues_line(text, at);
                }
                if !gap.1 {
                    out.push(Tok::Newline);
                }
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                while at < bytes.len() && bytes[at] != b'\n' {
                    at += 1;
                }
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                at = text[at + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |end| at + 2 + end + 2);
            }
            b'"' => {
                at = string(at + 1);
                out.push(Tok::Other);
            }
            b'b' if bytes.get(at + 1) == Some(&b'"') => {
                at = string(at + 2);
                out.push(Tok::Other);
            }
            // `b'a'` and `b'\n'`, as the lexer's `at_byte_literal` reads them.
            b'b' if bytes.get(at + 1) == Some(&b'\'')
                && (bytes.get(at + 2) == Some(&b'\\')
                    || text[at + 2..]
                        .chars()
                        .next()
                        .is_some_and(|ch| bytes.get(at + 2 + ch.len_utf8()) == Some(&b'\''))) =>
            {
                at += 3;
                while at < bytes.len() && !matches!(bytes[at], b'\'' | b'\n') {
                    at += 1;
                }
                if bytes.get(at) == Some(&b'\'') {
                    at += 1;
                }
                out.push(Tok::Other);
            }
            b'r' if raw_hashes(&text[at..]).is_some() => {
                let hashes = raw_hashes(&text[at..]).unwrap_or(0);
                let close = format!("\"{}", "#".repeat(hashes));
                let body = at + hashes + 2;
                at = text[body..]
                    .find(&close)
                    .map_or(bytes.len(), |end| body + end + close.len());
                out.push(Tok::Other);
            }
            b'\'' => {
                match text[at + 1..].chars().next() {
                    Some('\\') => {
                        // The escape's first character, then up to the close.
                        at += 3;
                        while at < bytes.len() && !matches!(bytes[at], b'\'' | b'\n') {
                            at += 1;
                        }
                        if bytes.get(at) == Some(&b'\'') {
                            at += 1;
                        }
                        out.push(Tok::Other);
                    }
                    Some(ch) if bytes.get(at + 1 + ch.len_utf8()) == Some(&b'\'') => {
                        at += 2 + ch.len_utf8();
                        out.push(Tok::Other);
                    }
                    Some(ch) if ch.is_ascii_alphabetic() || ch == '_' => {
                        at += 1;
                        while at < bytes.len() && ident(bytes[at]) {
                            at += 1;
                        }
                        out.push(Tok::Lifetime);
                    }
                    _ => at += 1,
                }
            }
            b'0'..=b'9' => {
                at += 1;
                while at < bytes.len() {
                    let byte = bytes[at];
                    let exponent =
                        matches!(byte, b'+' | b'-') && matches!(bytes[at - 1], b'e' | b'E');
                    let fraction = byte == b'.'
                        && bytes[at - 1].is_ascii_digit()
                        && bytes.get(at + 1).is_some_and(u8::is_ascii_digit);
                    if !(ident(byte) || exponent || fraction) {
                        break;
                    }
                    at += 1;
                }
                out.push(Tok::Other);
            }
            b'_' if !bytes.get(at + 1).copied().is_some_and(ident) => {
                at += 1;
                out.push(Tok::Other);
            }
            // `r#name` is one word, the name alone — a raw string's `r#`
            // is followed by a quote, which this arm does not match.
            b'r' if bytes.get(at + 1) == Some(&b'#')
                && bytes
                    .get(at + 2)
                    .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_') =>
            {
                at += 2;
                let start = at;
                while at < bytes.len() && ident(bytes[at]) {
                    at += 1;
                }
                out.push(Tok::Word(&text[start..at]));
            }
            _ if byte.is_ascii_alphabetic() || byte == b'_' => {
                let start = at;
                while at < bytes.len() && ident(bytes[at]) {
                    at += 1;
                }
                out.push(Tok::Word(&text[start..at]));
            }
            b':' if bytes.get(at + 1) == Some(&b':') => {
                out.push(Tok::ColonColon);
                at += 2;
            }
            // Operators holding `<` or `>` that open or close nothing.
            b'-' | b'=' if bytes.get(at + 1) == Some(&b'>') => {
                out.push(Tok::Other);
                at += 2;
            }
            b'<' | b'>' if bytes.get(at + 1) == Some(&bytes[at]) => {
                // `<<` and `>>` stay two openers or two closers: the scan
                // counts generic depth, and `Vec<Vec<T>>` ends in one `>>`
                // token that closes two.
                if bytes.get(at + 2) == Some(&b'=') {
                    out.push(Tok::Other);
                    at += 3;
                } else {
                    let kind = if byte == b'<' {
                        Tok::Open(b'<')
                    } else {
                        Tok::Close(b'>')
                    };
                    out.push(kind);
                    out.push(kind);
                    at += 2;
                }
            }
            b'=' | b'<' | b'>' | b'!' if bytes.get(at + 1) == Some(&b'=') => {
                out.push(Tok::Other);
                at += 2;
            }
            b'{' | b'(' | b'[' | b'<' => {
                out.push(Tok::Open(byte));
                at += 1;
            }
            b'}' | b')' | b']' | b'>' => {
                out.push(Tok::Close(byte));
                at += 1;
            }
            b'&' if bytes.get(at + 1) == Some(&b'&') => {
                out.push(Tok::AndAnd);
                at += 2;
            }
            b'&' => {
                out.push(Tok::Amp);
                at += 1;
            }
            b'*' => {
                out.push(Tok::Star);
                at += 1;
            }
            b',' => {
                out.push(Tok::Comma);
                at += 1;
            }
            b' ' | b'\t' | b'\r' => at += 1,
            _ => {
                out.push(Tok::Other);
                at += text[at..].chars().next().map_or(1, char::len_utf8);
            }
        }
    }
    out
}

/// Where the gap from `at` ends, and whether an operator there continues the
/// previous line (SPEC §2.1), so the lexer emits no newline.
fn continues_line(text: &str, mut at: usize) -> (usize, bool) {
    let bytes = text.as_bytes();
    loop {
        match bytes.get(at) {
            Some(b' ' | b'\t' | b'\r' | b'\n') => at += 1,
            Some(b'/') if bytes.get(at + 1) == Some(&b'/') => {
                if bytes.get(at + 2) == Some(&b'/') && bytes.get(at + 3) != Some(&b'/') {
                    return (at, false);
                }
                while at < bytes.len() && bytes[at] != b'\n' {
                    at += 1;
                }
            }
            _ => break,
        }
    }
    let rest = &text[at..];
    let continues = !rest.starts_with("..")
        && (rest.starts_with('.') || rest.starts_with("&&") || rest.starts_with("||"));
    (at, continues)
}

/// The number of `#` in a raw-string opener at the start of `rest`.
fn raw_hashes(rest: &str) -> Option<usize> {
    let after = rest.strip_prefix('r')?;
    let hashes = after.bytes().take_while(|&byte| byte == b'#').count();
    (hashes <= 4 && after.as_bytes().get(hashes) == Some(&b'"')).then_some(hashes)
}

/// What one file says about std modules.
#[derive(Debug, Default)]
pub(crate) struct Scan<'t> {
    /// The modules named as `std::m`, or in `use std::{m, ...}`.
    pub refs: FxHashSet<&'t str>,
    /// `std` is aliased or globbed, so any module may be named.
    pub all: bool,
    /// The file has an `import`, whose generated bindings name std too.
    pub imports: bool,
    /// Every identifier and keyword.
    pub words: Vec<&'t str>,
    /// The traits the file declares and their methods.
    pub triggers: FxHashSet<&'t str>,
    /// Inherent `f32`/`f64` methods: named by a package's files only, since
    /// std's own words (`libc`'s `sin`, a field `exp`) are not calls. Also a
    /// `#[not_prelude]` trait's methods.
    pub float_methods: FxHashSet<&'t str>,
    /// A parenthesis with seven or more elements: a tuple needing `tuple_big`.
    pub big_tuple: bool,
    /// The structs and enums the file declares.
    pub types: FxHashSet<&'t str>,
    pub traits: FxHashSet<&'t str>,
    /// Each impl's trait and self type, by the last segment of their path;
    /// `None` for a self type that is no path (`[T]`, `(A, B)`).
    pub impls: Vec<(Option<&'t str>, Option<&'t str>)>,
    /// The places in `impls` of those whose trait takes a type the file
    /// declares (`impl From<Ipv4Addr> for u32`): only a program that has such
    /// a value, and so this module, can use one.
    pub own_args: Vec<usize>,
}

/// A [`Scan`] that owns its words, kept while the text is unchanged.
/// `words` is deduplicated: [`choose`] only asks whether a word is there.
#[derive(Debug, Default)]
pub(crate) struct Kept {
    refs: Vec<Box<str>>,
    all: bool,
    imports: bool,
    words: Vec<Box<str>>,
    triggers: Vec<Box<str>>,
    float_methods: Vec<Box<str>>,
    big_tuple: bool,
    types: Vec<Box<str>>,
    traits: Vec<Box<str>>,
    impls: Vec<Header>,
    own_args: Vec<usize>,
}

/// An owned impl header: trait and self type.
type Header = (Option<Box<str>>, Option<Box<str>>);

impl Kept {
    fn of(scan: &Scan<'_>) -> Kept {
        let own = |set: &FxHashSet<&str>| set.iter().map(|&word| word.into()).collect();
        let words: FxHashSet<&str> = scan.words.iter().copied().collect();
        Kept {
            refs: own(&scan.refs),
            all: scan.all,
            imports: scan.imports,
            words: own(&words),
            triggers: own(&scan.triggers),
            float_methods: own(&scan.float_methods),
            big_tuple: scan.big_tuple,
            types: own(&scan.types),
            traits: own(&scan.traits),
            own_args: scan.own_args.clone(),
            impls: (scan.impls.iter())
                .map(|&(trait_, ty)| (trait_.map(Into::into), ty.map(Into::into)))
                .collect(),
        }
    }

    fn view(&self) -> Scan<'_> {
        fn set(words: &[Box<str>]) -> FxHashSet<&str> {
            words.iter().map(|word| &**word).collect()
        }
        Scan {
            refs: set(&self.refs),
            all: self.all,
            imports: self.imports,
            words: self.words.iter().map(|word| &**word).collect(),
            triggers: set(&self.triggers),
            float_methods: set(&self.float_methods),
            big_tuple: self.big_tuple,
            types: set(&self.types),
            traits: set(&self.traits),
            own_args: self.own_args.clone(),
            impls: (self.impls.iter())
                .map(|(trait_, ty)| (trait_.as_deref(), ty.as_deref()))
                .collect(),
        }
    }
}

/// A resident's scans by path, each under the SHA-256 of the text it
/// read ([`scan`] reads nothing else), and the last select's counts.
#[derive(Default)]
pub(crate) struct ScanCache {
    files: FxHashMap<PathBuf, ([u8; 32], Arc<Kept>)>,
    /// The last select's paths: a build may select two file sets in turn.
    last: FxHashSet<PathBuf>,
    pub reused: usize,
    pub made: usize,
}

impl ScanCache {
    /// Drop the scans of paths outside `live`.
    pub(crate) fn retain(&mut self, live: &FxHashSet<&std::path::Path>) {
        self.files.retain(|path, _| live.contains(path.as_path()));
        self.last.retain(|path| live.contains(path.as_path()));
    }

    /// Whether a scan of `path` is held.
    #[cfg(test)]
    pub(crate) fn holds(&self, path: &std::path::Path) -> bool {
        self.files.contains_key(path)
    }

    /// The scans of `pkg`'s files at `indices`, reusing each whose text hashes
    /// as it did; a miss is scanned and kept.
    fn scans(
        &mut self,
        pkg: &PackageSource,
        texts: &[String],
        indices: &[usize],
        threads: usize,
    ) -> Vec<Arc<Kept>> {
        let files = &self.files;
        let found = crate::parallel_map(threads, indices, |&index| {
            let hash: [u8; 32] = Sha256::digest(texts[index].as_bytes()).into();
            let held = (files.get(&pkg.files[index].path))
                .filter(|(was, _)| *was == hash)
                .map(|(_, kept)| kept.clone());
            (hash, held)
        });
        let missing: Vec<usize> = (0..indices.len())
            .filter(|&at| found[at].1.is_none())
            .collect();
        let made = crate::parallel_map_largest_first(
            threads,
            &missing,
            |&at| texts[indices[at]].len(),
            |&at| Arc::new(Kept::of(&scan(&texts[indices[at]]))),
        );
        self.reused += indices.len() - missing.len();
        self.made += missing.len();
        let mut made = missing.into_iter().zip(made);
        let mut next = made.next();
        let mut out = Vec::with_capacity(indices.len());
        for (at, (hash, held)) in found.into_iter().enumerate() {
            let kept = if let Some(kept) = held {
                kept
            } else {
                let (_, kept) = next.take().filter(|(miss, _)| *miss == at).expect("a scan");
                next = made.next();
                let path = pkg.files[indices[at]].path.clone();
                self.files.insert(path, (hash, kept.clone()));
                kept
            };
            out.push(kept);
        }
        out
    }
}

/// Every name a `std` module exports, built once.
fn std_items() -> &'static FxHashSet<&'static str> {
    static ITEMS: OnceLock<FxHashSet<&'static str>> = OnceLock::new();
    ITEMS.get_or_init(|| shiba_resolve::std_item_names().collect())
}

/// Scans `text`.
pub(crate) fn scan(text: &str) -> Scan<'_> {
    let toks = tokens(text);
    let mut out = Scan::default();
    let mut args: Vec<(usize, &str)> = Vec::new();
    // `1u128` is one number token; any mention (a comment too) loads `int128`.
    if text.contains("128") {
        if text.contains("u128") {
            out.words.push("u128");
        }
        if text.contains("i128") {
            out.words.push("i128");
        }
    }
    let tok = |at: usize| toks.get(at).copied().unwrap_or(Tok::Other);
    let word = |at: usize| match tok(at) {
        Tok::Word(word) => Some(word),
        _ => None,
    };
    let mut not_prelude = false;
    for (at, &token) in toks.iter().enumerate() {
        let Tok::Word(name) = token else {
            continue;
        };
        out.words.push(name);
        // `#[not_prelude]` holds until the next item keyword.
        if name == "not_prelude" && at > 0 && tok(at - 1) == Tok::Open(b'[') {
            not_prelude = true;
        } else if matches!(
            name,
            "fn" | "struct" | "enum" | "impl" | "mod" | "const" | "static" | "type" | "use"
        ) {
            not_prelude = false;
        }
        match name {
            "std" if at == 0 || tok(at - 1) != Tok::ColonColon => {
                match (tok(at + 1), tok(at + 2)) {
                    (Tok::Word("as"), _) => out.all = true,
                    (Tok::ColonColon, Tok::Word(module)) => {
                        out.refs.insert(module);
                    }
                    (Tok::ColonColon, Tok::Open(b'{')) => {
                        let mut next = at + 3;
                        while next < toks.len() && tok(next) != Tok::Close(b'}') {
                            if let Some(module) = word(next) {
                                out.refs.insert(module);
                            }
                            next += 1;
                        }
                    }
                    (Tok::ColonColon, _) => out.all = true,
                    _ => {}
                }
            }
            // `cfg!(..)` expands to `std::env::consts` paths.
            "cfg" if tok(at + 1) == Tok::Other && tok(at + 2) == Tok::Open(b'(') => {
                out.refs.insert("env");
            }
            // `json!(..)` and `json!{..}` expand to `std::json` paths.
            "json"
                if tok(at + 1) == Tok::Other && matches!(tok(at + 2), Tok::Open(b'(' | b'{')) =>
            {
                out.refs.insert("json");
            }
            "import" => out.imports = true,
            "struct" | "enum" => {
                if let Some(name) = word(at + 1) {
                    out.types.insert(name);
                }
            }
            "trait" => {
                let Some(name) = word(at + 1) else {
                    continue;
                };
                out.traits.insert(name);
                out.triggers.insert(name);
                // A `#[not_prelude]` trait's methods load it only when a
                // package's file names them (std's `RefCell::borrow` calls do not).
                let gated = std::mem::take(&mut not_prelude);
                let mut next = at + 2;
                while next < toks.len() && tok(next) != Tok::Open(b'{') {
                    next += 1;
                }
                let mut depth = 0usize;
                while next < toks.len() {
                    match tok(next) {
                        Tok::Open(b'{') => depth += 1,
                        Tok::Close(b'}') => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        Tok::Word("fn") => {
                            if let Some(method) = word(next + 1) {
                                if gated {
                                    out.float_methods.insert(method);
                                } else {
                                    out.triggers.insert(method);
                                }
                            }
                        }
                        _ => {}
                    }
                    next += 1;
                }
            }
            // An item, not `impl Trait` in a type.
            "impl"
                if at == 0
                    || matches!(
                        tok(at - 1),
                        Tok::Newline | Tok::Open(b'{') | Tok::Close(b'}') | Tok::Word("unsafe")
                    ) =>
            {
                let header = impl_header(&toks, at + 1);
                if let Some(arg) = trait_arg(&toks, at + 1) {
                    args.push((out.impls.len(), arg));
                }
                out.impls.push(header);
                // Inherent float methods are loaded by name, like a trait's; the
                // 128-bit integers' by the type's name, the other integers' extras
                // (`int_ext`) by name too.
                if let (None, Some(ty @ ("u128" | "i128"))) = header {
                    out.float_methods.insert(ty);
                } else if is_float_impl(header) || is_int_impl(header) {
                    let mut next = at + 1;
                    while next < toks.len() && tok(next) != Tok::Open(b'{') {
                        next += 1;
                    }
                    let mut depth = 0usize;
                    while next < toks.len() {
                        match tok(next) {
                            Tok::Open(b'{') => depth += 1,
                            Tok::Close(b'}') => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            Tok::Word("fn") => {
                                if let Some(method) = word(next + 1) {
                                    out.float_methods.insert(method);
                                }
                            }
                            _ => {}
                        }
                        next += 1;
                    }
                }
            }
            _ => {}
        }
    }
    out.own_args = (args.iter())
        .filter(|(_, arg)| out.types.contains(arg))
        .map(|&(index, _)| index)
        .collect();
    let mut commas: Vec<Option<u32>> = Vec::new();
    for &token in &toks {
        match token {
            Tok::Open(bracket) => commas.push((bracket == b'(').then_some(0)),
            Tok::Close(b')' | b']' | b'}') => {
                commas.pop();
            }
            Tok::Comma => {
                if let Some(Some(count)) = commas.last_mut() {
                    *count += 1;
                    out.big_tuple |= *count >= 6;
                }
            }
            _ => {}
        }
    }
    out
}

/// The `std::ops` traits the primitives implement in `ops_prim`: a package's
/// file that names one may ask for `i64: Add`.
const OPERATORS: [&str; 22] = [
    "Add",
    "AddAssign",
    "BitAnd",
    "BitAndAssign",
    "BitOr",
    "BitOrAssign",
    "BitXor",
    "BitXorAssign",
    "Div",
    "DivAssign",
    "Mul",
    "MulAssign",
    "Neg",
    "Not",
    "Rem",
    "RemAssign",
    "Shl",
    "ShlAssign",
    "Shr",
    "ShrAssign",
    "Sub",
    "SubAssign",
];

/// Whether `scan`'s file names an operator trait.
fn names_operator(scan: &Scan<'_>) -> bool {
    scan.words.iter().any(|word| OPERATORS.contains(word))
}

/// `impl f32` or `impl f64`: loaded by its method names, not always.
fn is_float_impl(header: (Option<&str>, Option<&str>)) -> bool {
    matches!(header, (None, Some("f32" | "f64")))
}

/// `impl u8` .. `impl isize`: the methods `int_ext` adds are loaded by name.
fn is_int_impl(header: (Option<&str>, Option<&str>)) -> bool {
    matches!(
        header,
        (
            None,
            Some("u8" | "u16" | "u32" | "u64" | "usize" | "i8" | "i16" | "i32" | "i64" | "isize")
        )
    )
}

/// Past an impl's own parameters, `<'a, T>`, if it has them at `at`.
fn past_params(toks: &[Tok<'_>], mut at: usize) -> usize {
    let mut depth = 0usize;
    while let Some(token) = toks.get(at) {
        match token {
            Tok::Open(b'<') => depth += 1,
            Tok::Close(b'>') => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth == 0 {
            return if *token == Tok::Close(b'>') {
                at + 1
            } else {
                at
            };
        }
        at += 1;
    }
    at
}

/// The first type argument of the trait of the impl whose header starts at
/// `at` (`impl From<Ipv4Addr> for u32`).
fn trait_arg<'t>(toks: &[Tok<'t>], at: usize) -> Option<&'t str> {
    let header = toks.get(past_params(toks, at)..)?;
    let open = header
        .iter()
        .position(|token| !matches!(token, Tok::Word(_) | Tok::ColonColon))?;
    if open == 0 || header[open] != Tok::Open(b'<') {
        return None;
    }
    head(&header[open + 1..])
}

/// The trait and self type of the impl whose header starts at `at`.
fn impl_header<'t>(toks: &[Tok<'t>], mut at: usize) -> (Option<&'t str>, Option<&'t str>) {
    let tok = |at: usize| toks.get(at).copied();
    at = past_params(toks, at);
    let mut parts: Vec<Vec<Tok<'t>>> = vec![Vec::new()];
    let mut depth = 0usize;
    while let Some(token) = tok(at) {
        at += 1;
        match token {
            Tok::Open(b'{') | Tok::Word("where") if depth == 0 => break,
            Tok::Newline => continue,
            Tok::Word("for") if depth == 0 => {
                parts.push(Vec::new());
                continue;
            }
            Tok::Open(_) => depth += 1,
            Tok::Close(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
        if let Some(part) = parts.last_mut() {
            part.push(token);
        }
    }
    let self_ty = parts.pop().and_then(|part| head(&part));
    let trait_ = parts.pop().and_then(|part| head(&part));
    (trait_, self_ty)
}

/// The last segment of the path a type starts with, past `&`, `*`, `mut`,
/// `const`, `dyn` and lifetimes.
fn head<'t>(toks: &[Tok<'t>]) -> Option<&'t str> {
    let mut last = None;
    for &token in toks {
        match token {
            Tok::Amp
            | Tok::AndAnd
            | Tok::Star
            | Tok::Lifetime
            | Tok::Word("mut" | "const" | "dyn")
                if last.is_none() => {}
            Tok::Word(word) => last = Some(word),
            Tok::ColonColon if last.is_some() => {}
            _ => break,
        }
    }
    last
}

/// One std module and the files it spans.
#[derive(Default)]
struct Module<'t> {
    files: Vec<usize>,
    core: bool,
    triggers: FxHashSet<&'t str>,
    float_methods: FxHashSet<&'t str>,
}

/// The module right under `std` that `item` is in; `""` for `std` itself.
fn std_module(item: &PackageFile) -> &str {
    item.module.0.get(1).map_or("", |name| name.as_str())
}

/// Whether the std module of `scans` is core: `std` itself, the prelude,
/// or one with an impl of a trait it does not declare for a type it does
/// not declare.
pub(crate) fn is_core(name: &str, scans: &[&Scan<'_>]) -> bool {
    let types: FxHashSet<&str> = scans
        .iter()
        .flat_map(|scan| scan.types.iter().copied())
        .collect();
    let traits: FxHashSet<&str> = scans
        .iter()
        .flat_map(|scan| scan.traits.iter().copied())
        .collect();
    // `int_ext` and `int128` hold only inherent impls on primitives, loaded by use.
    if name == "int_ext" || name == "int128" {
        return false;
    }
    // Loaded where a package names an operator trait.
    if name == "ops_prim" {
        return false;
    }
    name.is_empty()
        || name == "prelude"
        // Its impls are for tuples of seven or more, which `big_tuple` finds.
        || name != "tuple_big"
            && scans
            .iter()
            .flat_map(|scan| {
                let own = |index: &usize| scan.own_args.contains(index);
                (scan.impls.iter().enumerate())
                    .filter(move |(index, _)| !own(index))
                    .map(|(_, header)| header)
            })
            .filter(|&&header| !is_float_impl(header))
            .any(|(trait_, self_ty)| {
                !self_ty.is_some_and(|name| types.contains(name))
                    && !trait_.is_some_and(|name| traits.contains(name))
            })
}

/// The files of `pkg` a build needs: every non-std file and the std modules
/// they reach. `None` when that is all of them. A text already in `read` is
/// not read from disk, and each one read goes into `read`, so `load` need
/// not read it again. `key` gets the [`std_key`] it hashed, if any. A
/// resident's `scans` are reused for unchanged texts.
pub(crate) fn select(
    pkg: &PackageSource,
    threads: usize,
    read: &mut FxHashMap<PathBuf, String>,
    shared: Option<&crate::StdCache>,
    key: &mut Option<u64>,
    mut scans: Option<&mut ScanCache>,
) -> Option<PackageSource> {
    let held: Vec<Option<String>> = pkg
        .files
        .iter()
        .map(|item| read.remove(&item.path).filter(|_| item.text.is_none()))
        .collect();
    read.clear();
    let jobs: Vec<(&crate::PackageFile, Option<String>)> = pkg.files.iter().zip(held).collect();
    let texts = crate::parallel_map(threads, &jobs, |(item, held)| match (&item.text, held) {
        (Some(text), _) => Some(text.clone()),
        (None, Some(text)) => Some(text.clone()),
        (None, None) => fs::read_to_string(&item.path).ok(),
    });
    // A file that cannot be read is reported by `load`.
    let texts: Vec<String> = texts.into_iter().collect::<Option<_>>()?;
    if let Some(scans) = scans.as_deref_mut() {
        scans.reused = 0;
        scans.made = 0;
        let paths: FxHashSet<PathBuf> = pkg.files.iter().map(|item| item.path.clone()).collect();
        let last = std::mem::take(&mut scans.last);
        scans
            .files
            .retain(|path, _| paths.contains(path) || last.contains(path));
        scans.last = paths;
    }
    let keep = match shared {
        Some(cache) => {
            let hashed = std_key(pkg, &texts);
            *key = Some(hashed);
            choose_shared(pkg, &texts, threads, cache, hashed, scans.as_deref_mut())
        }
        None => choose(pkg, &texts, threads, scans.as_deref_mut()),
    };
    if let Some(scans) = scans.filter(|_| crate::timing_on()) {
        eprintln!("scan: {} reused, {} scanned", scans.reused, scans.made);
    }
    for (item, text) in pkg.files.iter().zip(texts) {
        if item.text.is_none() {
            read.insert(item.path.clone(), text);
        }
    }
    let keep = keep?;
    let files = pkg
        .files
        .iter()
        .zip(keep)
        .filter(|(_, keep)| *keep)
        .map(|(item, _)| item.clone())
        .collect();
    Some(PackageSource {
        name: pkg.name.clone(),
        files,
        deps: pkg.deps.clone(),
        uses: pkg.uses.clone(),
        trees: pkg.trees.clone(),
    })
}

/// Which of `pkg`'s files, whose texts are `texts`, a build needs; `None`
/// when all of them.
fn choose(
    pkg: &PackageSource,
    texts: &[String],
    threads: usize,
    cache: Option<&mut ScanCache>,
) -> Option<Vec<bool>> {
    let kept;
    let scans: Vec<Scan<'_>> = if let Some(cache) = cache {
        let all: Vec<usize> = (0..texts.len()).collect();
        kept = cache.scans(pkg, texts, &all, threads);
        kept.iter().map(|kept| kept.view()).collect()
    } else {
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        crate::parallel_map_largest_first(threads, &texts, |text| text.len(), |&text| scan(text))
    };
    let mut modules: FxHashMap<&str, Module> = FxHashMap::default();
    for (index, item) in pkg.files.iter().enumerate() {
        if crate::in_std(&item.module) {
            modules
                .entry(std_module(item))
                .or_default()
                .files
                .push(index);
        }
    }
    for (&name, module) in &mut modules {
        let own: Vec<&Scan> = module.files.iter().map(|&index| &scans[index]).collect();
        module.core = is_core(name, &own);
        module.triggers = own
            .iter()
            .flat_map(|scan| scan.triggers.iter().copied())
            .collect();
        module.float_methods = own
            .iter()
            .flat_map(|scan| scan.float_methods.iter().copied())
            .collect();
    }
    // The modules each trigger word loads.
    let mut triggered: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
    // By first byte, the lengths of trigger words (63 for longer), which
    // rules most words out before hashing them.
    let mut lengths = [0u64; 256];
    let bit = |word: &str| 1u64 << word.len().min(63);
    let mut float_triggered: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
    for (&name, module) in &modules {
        if !module.core {
            for &word in &module.float_methods {
                float_triggered.entry(word).or_default().push(name);
                lengths[usize::from(word.as_bytes()[0])] |= bit(word);
            }
            for &word in &module.triggers {
                triggered.entry(word).or_default().push(name);
                lengths[usize::from(word.as_bytes()[0])] |= bit(word);
            }
        }
    }
    let mut loaded = FxHashSet::default();
    let mut queue: Vec<usize> = Vec::new();
    let load = |name: &str, loaded: &mut FxHashSet<_>, queue: &mut Vec<usize>| {
        if let Some((&key, module)) = modules.get_key_value(name) {
            if loaded.insert(key) {
                queue.extend(&module.files);
            }
        }
    };
    for (index, item) in pkg.files.iter().enumerate() {
        if !crate::in_std(&item.module) {
            queue.push(index);
        }
    }
    for (&name, module) in &modules {
        if module.core {
            load(name, &mut loaded, &mut queue);
        }
    }
    while let Some(index) = queue.pop() {
        let scan = &scans[index];
        // Only a package's own files: std writes no such tuple.
        if scan.big_tuple && !crate::in_std(&pkg.files[index].module) {
            load("tuple_big", &mut loaded, &mut queue);
        }
        if !crate::in_std(&pkg.files[index].module) && names_operator(scan) {
            load("ops_prim", &mut loaded, &mut queue);
        }
        if scan.all || (scan.imports && !crate::in_std(&pkg.files[index].module)) {
            return None;
        }
        for name in &scan.refs {
            load(name, &mut loaded, &mut queue);
        }
        for &word in &scan.words {
            if lengths[usize::from(word.as_bytes()[0])] & bit(word) == 0 {
                continue;
            }
            for name in triggered.get(word).into_iter().flatten() {
                load(name, &mut loaded, &mut queue);
            }
            if !crate::in_std(&pkg.files[index].module) {
                for name in float_triggered.get(word).into_iter().flatten() {
                    load(name, &mut loaded, &mut queue);
                }
            }
        }
        // A bare `Rc` or `stdin()` is reached through one std module, which the
        // resolver accepts as a `W0006` spelling — but only if that module was
        // loaded, and nothing in the file writes `std::rc`. Only a package's own
        // files are read this way: std's already carry their `use`s, and
        // scanning them would load most of std through their own item names.
        for &word in scan
            .words
            .iter()
            .filter(|_| !crate::in_std(&pkg.files[index].module))
        {
            if shiba_resolve::in_prelude(word) || !std_items().contains(word) {
                continue;
            }
            for name in shiba_resolve::std_modules(word) {
                load(name, &mut loaded, &mut queue);
            }
        }
    }
    if crate::timing_on() {
        let mut skipped: Vec<&str> = modules
            .keys()
            .copied()
            .filter(|name| !loaded.contains(name))
            .collect();
        skipped.sort_unstable();
        eprintln!("std skips  {}", skipped.join(" "));
    }
    if loaded.len() == modules.len() {
        return None;
    }
    let keep = pkg
        .files
        .iter()
        .map(|item| !crate::in_std(&item.module) || loaded.contains(std_module(item)))
        .collect();
    Some(keep)
}

/// What std's own files load, a function of std's texts alone, so a
/// process's sessions scan std once ([`crate::StdCache`]).
pub(crate) struct StdGraph {
    /// Hash of std's paths and texts, in package order.
    pub key: u64,
    by_name: FxHashMap<String, usize>,
    names: Vec<String>,
    core: Vec<bool>,
    /// A file of the module aliases or globs `std`.
    all: Vec<bool>,
    /// The modules loading each one loads.
    loads: Vec<Vec<usize>>,
    triggered: FxHashMap<String, Vec<usize>>,
    float_triggered: FxHashMap<String, Vec<usize>>,
}

/// [`StdGraph::key`] of `pkg`'s std files.
pub(crate) fn std_key(pkg: &PackageSource, texts: &[impl AsRef<str>]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = rustc_hash::FxHasher::default();
    for (item, text) in pkg.files.iter().zip(texts) {
        if crate::in_std(&item.module) {
            item.path.hash(&mut hasher);
            text.as_ref().hash(&mut hasher);
        }
    }
    hasher.finish()
}

impl StdGraph {
    fn build(pkg: &PackageSource, texts: &[String], threads: usize, key: u64) -> StdGraph {
        let std: Vec<usize> = (0..pkg.files.len())
            .filter(|&index| crate::in_std(&pkg.files[index].module))
            .collect();
        let scans = crate::parallel_map_largest_first(
            threads,
            &std,
            |&index| texts[index].len(),
            |&index| scan(&texts[index]),
        );
        let mut by_name: FxHashMap<String, usize> = FxHashMap::default();
        let mut names: Vec<String> = Vec::new();
        let mut files: Vec<Vec<usize>> = Vec::new();
        for (at, &index) in std.iter().enumerate() {
            let name = std_module(&pkg.files[index]);
            let module = *by_name.entry(name.to_string()).or_insert_with(|| {
                names.push(name.to_string());
                files.push(Vec::new());
                names.len() - 1
            });
            files[module].push(at);
        }
        let mut core = Vec::with_capacity(names.len());
        let mut triggered: FxHashMap<String, Vec<usize>> = FxHashMap::default();
        let mut float_triggered: FxHashMap<String, Vec<usize>> = FxHashMap::default();
        for (module, name) in names.iter().enumerate() {
            let own: Vec<&Scan> = files[module].iter().map(|&at| &scans[at]).collect();
            let is = is_core(name, &own);
            core.push(is);
            if is {
                continue;
            }
            let triggers: FxHashSet<&str> = own
                .iter()
                .flat_map(|scan| scan.triggers.iter().copied())
                .collect();
            for word in triggers {
                triggered.entry(word.to_string()).or_default().push(module);
            }
            let floats: FxHashSet<&str> = own
                .iter()
                .flat_map(|scan| scan.float_methods.iter().copied())
                .collect();
            for word in floats {
                float_triggered
                    .entry(word.to_string())
                    .or_default()
                    .push(module);
            }
        }
        let mut all = vec![false; names.len()];
        let mut loads = vec![Vec::new(); names.len()];
        for (module, own) in files.iter().enumerate() {
            let mut out: FxHashSet<usize> = FxHashSet::default();
            for &at in own {
                let scan = &scans[at];
                all[module] |= scan.all;
                out.extend(scan.refs.iter().filter_map(|name| by_name.get(*name)));
                for &word in &scan.words {
                    out.extend(triggered.get(word).into_iter().flatten());
                }
            }
            let mut out: Vec<usize> = out.into_iter().collect();
            out.sort_unstable();
            loads[module] = out;
        }
        StdGraph {
            key,
            by_name,
            names,
            core,
            all,
            loads,
            triggered,
            float_triggered,
        }
    }
}

/// [`choose`] with std's side from `cache`'s [`StdGraph`]: only the
/// package's own files are scanned. Same answer.
fn choose_shared(
    pkg: &PackageSource,
    texts: &[String],
    threads: usize,
    cache: &crate::StdCache,
    key: u64,
    kept: Option<&mut ScanCache>,
) -> Option<Vec<bool>> {
    let graph = cache.std_graph(key, || StdGraph::build(pkg, texts, threads, key));
    let own: Vec<usize> = (0..pkg.files.len())
        .filter(|&index| !crate::in_std(&pkg.files[index].module))
        .collect();
    let held;
    let scans: Vec<Scan<'_>> = match kept {
        Some(kept) => {
            held = kept.scans(pkg, texts, &own, threads);
            held.iter().map(|kept| kept.view()).collect()
        }
        None => crate::parallel_map(threads, &own, |&index| scan(&texts[index])),
    };
    let mut loaded = vec![false; graph.names.len()];
    let mut queue: Vec<usize> = Vec::new();
    let mut load = |module: usize, queue: &mut Vec<usize>| {
        if !std::mem::replace(&mut loaded[module], true) {
            queue.push(module);
        }
    };
    for module in (0..graph.names.len()).filter(|&module| graph.core[module]) {
        load(module, &mut queue);
    }
    let named = |name: &str| graph.by_name.get(name).copied();
    for scan in &scans {
        if scan.big_tuple {
            if let Some(module) = named("tuple_big") {
                load(module, &mut queue);
            }
        }
        if names_operator(scan) {
            if let Some(module) = named("ops_prim") {
                load(module, &mut queue);
            }
        }
        if scan.all || scan.imports {
            return None;
        }
        for name in &scan.refs {
            if let Some(module) = named(name) {
                load(module, &mut queue);
            }
        }
        for &word in &scan.words {
            let hits = graph
                .triggered
                .get(word)
                .into_iter()
                .chain(graph.float_triggered.get(word));
            for &module in hits.flatten() {
                load(module, &mut queue);
            }
            if shiba_resolve::in_prelude(word) || !std_items().contains(word) {
                continue;
            }
            for name in shiba_resolve::std_modules(word) {
                if let Some(module) = named(name) {
                    load(module, &mut queue);
                }
            }
        }
    }
    while let Some(module) = queue.pop() {
        if graph.all[module] {
            return None;
        }
        for &next in &graph.loads[module] {
            load(next, &mut queue);
        }
    }
    if crate::timing_on() {
        let mut skipped: Vec<&str> = (0..graph.names.len())
            .filter(|&module| !loaded[module])
            .map(|module| graph.names[module].as_str())
            .collect();
        skipped.sort_unstable();
        eprintln!("std skips  {}", skipped.join(" "));
    }
    if loaded.iter().all(|&on| on) {
        return None;
    }
    let keep = pkg
        .files
        .iter()
        .map(|item| {
            !crate::in_std(&item.module)
                || named(std_module(item)).is_some_and(|module| loaded[module])
        })
        .collect();
    Some(keep)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use rustc_hash::{FxHashMap, FxHashSet};
    use shiba_ast::visit::Visitor;
    use shiba_ast::{self as ast, TypeKind};
    use shiba_diag::ErrorSink;
    use shiba_lexer::{token_text, tokenize, Punct, TokenKind};
    use shiba_span::FileId;

    use super::{scan, select, std_module, tokens, Scan, Tok};
    use crate::source::PackageSource;

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// The `.shiba` files below `dir`.
    fn files(dir: &Path, out: &mut Vec<PathBuf>) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| entry.expect("entry").path())
            .collect();
        entries.sort();
        for path in entries {
            // Other tests build there meanwhile, and files come and go.
            if path.ends_with("target") {
                continue;
            }
            if path.is_dir() {
                files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "shiba") {
                out.push(path);
            }
        }
    }

    /// The tokens the lexer and the scan see the same way.
    fn shared(tok: Tok<'_>) -> Option<Tok<'_>> {
        match tok {
            Tok::Word(_) | Tok::ColonColon | Tok::Open(_) | Tok::Close(_) | Tok::Lifetime => {
                Some(tok)
            }
            _ => None,
        }
    }

    #[test]
    fn lazy_tokens_match_the_lexer() {
        let mut paths = Vec::new();
        files(&root().join("std/src"), &mut paths);
        files(&root().join("tests/run"), &mut paths);
        files(&root().join("packages"), &mut paths);
        let mut compared = 0;
        for path in paths {
            let text = std::fs::read_to_string(&path).expect("read");
            let mut sink = ErrorSink::new();
            let lexed = tokenize(FileId(0), &text, &mut sink);
            if sink.has_errors() {
                continue;
            }
            let mut expected: Vec<Tok<'_>> = Vec::new();
            // The span start of each token in `expected`, for the line number.
            let mut starts: Vec<usize> = Vec::new();
            for token in &lexed {
                let emitted: Vec<Tok<'_>> = match token.kind {
                    TokenKind::Ident
                    | TokenKind::TypeIdent
                    | TokenKind::ConstIdent
                    | TokenKind::Kw(_) => vec![Tok::Word(token_text(&text, token))],
                    TokenKind::Lifetime => vec![Tok::Lifetime],
                    TokenKind::Punct(punct) => match punct {
                        Punct::ColonColon => vec![Tok::ColonColon],
                        Punct::LBrace => vec![Tok::Open(b'{')],
                        Punct::LParen => vec![Tok::Open(b'(')],
                        Punct::LBracket => vec![Tok::Open(b'[')],
                        Punct::Lt => vec![Tok::Open(b'<')],
                        Punct::RBrace => vec![Tok::Close(b'}')],
                        Punct::RParen => vec![Tok::Close(b')')],
                        Punct::RBracket => vec![Tok::Close(b']')],
                        Punct::Gt => vec![Tok::Close(b'>')],
                        // The scan counts brackets, so one `>>` is two closers
                        // and one `<<` two openers there.
                        Punct::Shr => vec![Tok::Close(b'>'), Tok::Close(b'>')],
                        Punct::Shl => vec![Tok::Open(b'<'), Tok::Open(b'<')],
                        // Exhaustive on purpose: a new `Punct` must fail to
                        // compile here until `lazy.rs`'s `tokens` scanner is
                        // taught it.
                        Punct::Plus
                        | Punct::Minus
                        | Punct::Star
                        | Punct::Slash
                        | Punct::Percent
                        | Punct::Eq
                        | Punct::EqEq
                        | Punct::Ne
                        | Punct::Le
                        | Punct::Ge
                        | Punct::AndAnd
                        | Punct::OrOr
                        | Punct::Not
                        | Punct::Amp
                        | Punct::Pipe
                        | Punct::Arrow
                        | Punct::FatArrow
                        | Punct::Dot
                        | Punct::DotDot
                        | Punct::DotDotEq
                        | Punct::Comma
                        | Punct::Colon
                        | Punct::Semi
                        | Punct::Question
                        | Punct::At
                        | Punct::Hash
                        | Punct::Underscore
                        | Punct::PlusEq
                        | Punct::MinusEq
                        | Punct::StarEq
                        | Punct::SlashEq
                        | Punct::PercentEq
                        | Punct::Caret
                        | Punct::AmpEq
                        | Punct::PipeEq
                        | Punct::CaretEq
                        | Punct::ShlEq
                        | Punct::ShrEq => Vec::new(),
                    },
                    _ => Vec::new(),
                };
                for tok in emitted {
                    expected.push(tok);
                    starts.push(token.span.lo as usize);
                }
            }
            let found: Vec<Tok<'_>> = tokens(&text).into_iter().filter_map(shared).collect();
            let mut at = (0..found.len().min(expected.len())).find(|&i| found[i] != expected[i]);
            if at.is_none() && found.len() != expected.len() {
                at = Some(found.len().min(expected.len()));
            }
            if let Some(i) = at {
                let lo = starts.get(i).copied().unwrap_or(text.len()).min(text.len());
                let line = text[..lo].matches('\n').count() + 1;
                let window = |len: usize| (i.saturating_sub(3), (i + 3).min(len));
                let (lo_i, hi_i) = window(expected.len());
                let (lo_f, hi_f) = window(found.len());
                panic!(
                    "{}:{line}: token {i} differs\n  lexer: {:?}\n  scan:  {:?}\n\
                     the byte scanner `tokens` in crates/shiba_driver/src/lazy.rs disagrees \
                     with shiba_lexer here — teach the scanner the new token",
                    path.display(),
                    &expected[lo_i..hi_i],
                    &found[lo_f..hi_f],
                );
            }
            compared += 1;
        }
        assert!(compared > 100, "only {compared} files compared");
    }

    /// The std paths a file's AST names.
    #[derive(Default)]
    struct Named {
        refs: FxHashSet<String>,
        aliased: bool,
    }

    impl<'ast> Visitor<'ast> for Named {
        fn walk_path(&mut self, path: &'ast ast::Path) {
            if let [first, second, ..] = path.segments.as_slice() {
                if first.name.as_str() == "std" {
                    self.refs.insert(second.name.as_str().to_string());
                }
            }
        }

        fn walk_use(&mut self, decl: &'ast ast::UseDecl) {
            self.walk_path(&decl.path);
            if let [only] = decl.path.segments.as_slice() {
                if only.name.as_str() == "std" {
                    self.aliased |= decl.alias.is_some() || decl.glob;
                    for ident in decl.list.iter().flatten() {
                        self.refs.insert(ident.name.as_str().to_string());
                    }
                }
            }
        }
    }

    fn last(path: &ast::Path) -> Option<String> {
        path.segments
            .last()
            .map(|segment| segment.name.as_str().to_string())
    }

    /// The path `ty` starts with, as [`super::head`] reads it.
    fn ast_head(ty: &ast::Type) -> Option<String> {
        match &ty.kind {
            TypeKind::Path(path, _) => last(path),
            TypeKind::Ref(_, _, inner) | TypeKind::Ptr(_, inner) => ast_head(inner),
            TypeKind::Dyn(traits, _) => traits.first().and_then(|tr| last(&tr.path)),
            _ => None,
        }
    }

    /// `items` and, in source order, those of inline modules
    /// (`time::testing`), which the scan reads as well.
    fn nested(items: &[ast::Item]) -> Vec<&ast::Item> {
        let mut out = Vec::new();
        for item in items {
            out.push(item);
            if let ast::ItemKind::Mod(decl) = &item.kind {
                out.extend(nested(&decl.items));
            }
        }
        out
    }

    /// Each std file's scan agrees with its AST: the std paths it names, its
    /// impls, types and traits, and its traits' methods.
    #[test]
    fn lazy_scan_matches_the_ast() {
        let mut paths = Vec::new();
        files(&root().join("std/src"), &mut paths);
        for path in paths {
            let shown = path.display();
            let text = std::fs::read_to_string(&path).expect("read");
            let mut sink = ErrorSink::new();
            let lexed = tokenize(FileId(0), &text, &mut sink);
            let file = shiba_parser::parse_file(FileId(0), &text, &lexed, &mut sink);
            assert!(!sink.has_errors(), "{shown} does not parse");
            let found = scan(&text);
            let mut named = Named::default();
            named.walk_file(&file);
            let mut impls = Vec::new();
            let mut types = FxHashSet::default();
            let mut traits = FxHashSet::default();
            let mut methods = FxHashSet::default();
            for item in nested(&file.items) {
                match &item.kind {
                    ast::ItemKind::Impl(decl) => impls.push((
                        decl.trait_.as_ref().and_then(|tr| last(&tr.path)),
                        ast_head(&decl.self_ty),
                    )),
                    ast::ItemKind::Struct(decl) => {
                        types.insert(decl.name.name.as_str().to_string());
                    }
                    ast::ItemKind::Enum(decl) => {
                        types.insert(decl.name.name.as_str().to_string());
                    }
                    ast::ItemKind::Trait(decl) => {
                        traits.insert(decl.name.name.as_str().to_string());
                        let gated = item
                            .attrs
                            .iter()
                            .any(|a| a.name.name.as_str() == "not_prelude");
                        for member in decl.members.iter().filter(|_| !gated) {
                            if let ast::ItemKind::Fn(method) = &member.kind {
                                methods.insert(method.name.name.as_str().to_string());
                            }
                        }
                    }
                    _ => {}
                }
            }
            let owned = |set: &FxHashSet<&str>| -> FxHashSet<String> {
                set.iter().map(|name| (*name).to_string()).collect()
            };
            let missing: Vec<&String> = named
                .refs
                .iter()
                .filter(|name| !found.refs.contains(name.as_str()))
                .collect();
            assert!(missing.is_empty(), "{shown}: {missing:?}");
            assert_eq!(named.aliased, found.all, "{shown}");
            let scanned: Vec<(Option<String>, Option<String>)> = found
                .impls
                .iter()
                .map(|(tr, ty)| (tr.map(str::to_string), ty.map(str::to_string)))
                .collect();
            assert_eq!(scanned, impls, "{shown}");
            assert_eq!(owned(&found.types), types, "{shown}");
            assert_eq!(owned(&found.traits), traits, "{shown}");
            let missing: Vec<&String> = methods
                .iter()
                .filter(|name| !found.triggers.contains(name.as_str()))
                .collect();
            assert!(missing.is_empty(), "{shown}: {missing:?}");
        }
    }

    fn std_package(main: &str) -> (tempfile::TempDir, PackageSource) {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src")).expect("src");
        std::fs::write(dir.path().join("src/main.shiba"), main).expect("main");
        let mut pkg = PackageSource::load("app", dir.path()).expect("load");
        pkg.add_dependency("std", &root().join("std")).expect("std");
        (dir, pkg)
    }

    /// The std modules `select` leaves out of a package whose root is `main`.
    fn skipped(main: &str) -> Vec<String> {
        let (_dir, pkg) = std_package(main);
        let picked = select(&pkg, 2, &mut FxHashMap::default(), None, &mut None, None);
        let cache = crate::StdCache::new();
        let shared = select(
            &pkg,
            2,
            &mut FxHashMap::default(),
            Some(&cache),
            &mut None,
            None,
        );
        assert_eq!(paths(picked.as_ref()), paths(shared.as_ref()), "{main}");
        // Kept scans, cold then reused, select the same files.
        let mut scans = super::ScanCache::default();
        for round in 0..2 {
            let held = select(
                &pkg,
                2,
                &mut FxHashMap::default(),
                None,
                &mut None,
                Some(&mut scans),
            );
            assert_eq!(paths(picked.as_ref()), paths(held.as_ref()), "{main}");
            assert_eq!(scans.reused, round * pkg.files.len(), "{main}");
        }
        let held = select(
            &pkg,
            2,
            &mut FxHashMap::default(),
            Some(&cache),
            &mut None,
            Some(&mut scans),
        );
        assert_eq!(paths(picked.as_ref()), paths(held.as_ref()), "{main}");
        let Some(kept) = picked else {
            return Vec::new();
        };
        let kept: FxHashSet<PathBuf> = kept.files.into_iter().map(|file| file.path).collect();
        let mut out: Vec<String> = pkg
            .files
            .iter()
            .filter(|file| !kept.contains(&file.path))
            .map(|file| std_module(file).to_string())
            .collect();
        out.dedup();
        out
    }

    fn paths(pkg: Option<&PackageSource>) -> Option<Vec<PathBuf>> {
        pkg.map(|pkg| pkg.files.iter().map(|file| file.path.clone()).collect())
    }

    /// A session sharing std scans std once, and selects for every
    /// fixture what a fresh scan does.
    #[test]
    fn a_shared_std_graph_selects_as_a_fresh_scan() {
        let mut fixtures = Vec::new();
        for dir in ["tests/run", "tests/ui"] {
            files(&root().join(dir), &mut fixtures);
        }
        fixtures.retain(|path| path.extension().is_some_and(|ext| ext == "shiba"));
        assert!(fixtures.len() > 500, "{}", fixtures.len());
        let cache = crate::StdCache::new();
        std::thread::scope(|scope| {
            for chunk in fixtures.chunks(fixtures.len().div_ceil(8)) {
                let cache = &cache;
                scope.spawn(move || {
                    // std's per-file scans, which only its text decides; the graph is fresh.
                    let mut scans = crate::lazy::ScanCache::default();
                    // `select` hands back the texts it read: std is read once.
                    let mut read = FxHashMap::default();
                    for fixture in chunk {
                        let main = std::fs::read_to_string(fixture).expect("read");
                        let (_dir, pkg) = std_package(&main);
                        let fresh = select(&pkg, 1, &mut read, None, &mut None, Some(&mut scans));
                        let shared = select(&pkg, 1, &mut read, Some(cache), &mut None, None);
                        let shown = fixture.display();
                        assert_eq!(paths(fresh.as_ref()), paths(shared.as_ref()), "{shown}");
                    }
                });
            }
        });
        assert_eq!(cache.std_graphs(), 1);
    }

    /// A std file's trait-method word loads the std module declaring
    /// the trait, in the shared graph as in a fresh scan.
    #[test]
    fn a_shared_std_graph_follows_std_trait_method_words() {
        let std = tempfile::tempdir().expect("tempdir");
        let src = std.path().join("src");
        std::fs::create_dir_all(&src).expect("src");
        for (name, text) in [
            ("lib.shiba", "pub fn added() {}\n"),
            ("zap.shiba", "pub trait Zap {\n    fn zap(self)\n}\n"),
            ("go.shiba", "pub fn go(x: i32) {\n    x.zap()\n}\n"),
            ("idle.shiba", "pub fn idle() {}\n"),
        ] {
            std::fs::write(src.join(name), text).expect("write");
        }
        let app = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(app.path().join("src")).expect("src");
        let main = "fn main() {\n    std::go::go(1)\n}\n";
        std::fs::write(app.path().join("src/main.shiba"), main).expect("main");
        let mut pkg = PackageSource::load("app", app.path()).expect("load");
        pkg.add_dependency("std", std.path()).expect("std");
        let modules = |kept: Option<PackageSource>| -> Vec<String> {
            let kept = kept.expect("idle is left out");
            let mut out: Vec<String> = kept
                .files
                .iter()
                .filter(|file| crate::in_std(&file.module))
                .map(|file| std_module(file).to_string())
                .collect();
            out.sort();
            out
        };
        let want = ["", "go", "zap"].map(String::from).to_vec();
        assert_eq!(
            modules(select(
                &pkg,
                1,
                &mut FxHashMap::default(),
                None,
                &mut None,
                None
            )),
            want
        );
        let cache = crate::StdCache::new();
        let shared = select(
            &pkg,
            1,
            &mut FxHashMap::default(),
            Some(&cache),
            &mut None,
            None,
        );
        assert_eq!(modules(shared), want);
    }

    #[test]
    fn lazy_select_follows_paths_and_trait_methods() {
        let hello = skipped("fn main() {\n    println(\"std::json\")\n    return\n}\n");
        for module in ["json", "net", "fs", "process", "thread", "normalize"] {
            assert!(hello.iter().any(|name| name == module), "{hello:?}");
        }
        let used = |main: &str, module: &str| !skipped(main).iter().any(|name| name == module);
        assert!(used("use std::json::Value\n", "json"));
        assert!(used("use std::{json, net}\n", "net"));
        assert!(used("fn f() {\n    std::fs::remove_file(\"a\")\n}\n", "fs"));
        // A trait method needs no `use`, nor does a derive.
        assert!(used("fn f() {\n    let v = 5.to_json()\n}\n", "json"));
        assert!(used("fn f(s: &str) {\n    s.nfc()\n}\n", "normalize"));
        assert!(used("#[derive(Serialize)]\nstruct A {}\n", "json"));
        assert!(used("fn f(s: String) {\n    s.as_path()\n}\n", "path"));
        // What a loaded std module names is loaded too.
        assert!(used("use std::process\n", "env"));
        // `cfg!` reads `std::env::consts`; an attribute does not.
        assert!(used("fn f() -> bool {\n    cfg!(unix)\n}\n", "env"));
        assert!(used("fn f() {\n    json!({\"a\": 1})\n}\n", "json"));
        assert!(used("fn f() {\n    json!{\"a\": 1}\n}\n", "json"));
        assert!(!used("#[cfg(unix)]\nfn f() {}\n", "env"));
        // `net` converts its `Ipv4Addr` into a `u32`, which only a program
        // that has one can ask for.
        assert!(used(
            "use std::net::Ipv4Addr\nfn f(a: Ipv4Addr) -> u32 {\n    u32::from(a)\n}\n",
            "net"
        ));
        // An alias of `std` or an `import` loads everything.
        assert!(skipped("use std as s\n").is_empty());
        assert!(skipped("import c \"a.h\"\n").is_empty());
    }

    /// Codegen finds `shiba_rt_exit` by name for a `main` returning
    /// `Result`, so a module every program loads declares it.
    /// The float methods and the large tuples load when written.
    #[test]
    fn lazy_loads_float_methods_and_large_tuples_by_use() {
        let has = |main: &str, module: &str| !skipped(main).iter().any(|name| name == module);
        assert!(!has("fn main() {}\n", "f64"));
        assert!(!has("fn main() {}\n", "tuple_big"));
        assert!(has("fn main() { let x = 2.0; x.ln() }\n", "f64"));
        assert!(has("fn main() { let x = 2.0; x.sin() }\n", "f32"));
        assert!(has(
            "fn main() { let t = (1, 2, 3, 4, 5, 6, 7) }\n",
            "tuple_big"
        ));
        assert!(!has(
            "fn main() { let t = (1, 2, 3, 4, 5, 6) }\n",
            "tuple_big"
        ));
    }

    /// The primitives' operator impls load where a trait of theirs is named.
    #[test]
    fn lazy_loads_primitive_operators_by_trait() {
        let has = |main: &str| !skipped(main).iter().any(|name| name == "ops_prim");
        assert!(!has("fn main() { let x = 1 + 2 }\n"));
        assert!(!has("fn main() { let x = \"Add\" }\n"));
        for name in super::OPERATORS {
            assert!(
                has(&format!("fn f<T: std::ops::{name}>() {{}}\n")),
                "{name}"
            );
        }
    }

    /// The integer extras load by method name, the 128-bit API by type name.
    #[test]
    fn lazy_loads_integer_extras_by_use() {
        let has = |main: &str, module: &str| !skipped(main).iter().any(|name| name == module);
        assert!(!has("fn main() {}\n", "int_ext"));
        assert!(!has("fn main() {}\n", "int128"));
        assert!(!has("fn main() { let x = 2u32; x.pow(2) }\n", "int_ext"));
        assert!(has(
            "fn main() { let x = 2u32; x.checked_pow(2) }\n",
            "int_ext"
        ));
        assert!(has("fn main() { let x: u128 = 2; x.pow(2) }\n", "int128"));
        assert!(has("fn main() { let x = 2u128; x.pow(2) }\n", "int128"));
        assert!(!has("fn main() { let x = 2u64; x.pow(2) }\n", "int128"));
    }

    #[test]
    fn lazy_keeps_the_externs_codegen_names() {
        let (_dir, pkg) = std_package("");
        let left = skipped("");
        let declared = pkg.files.iter().any(|file| {
            crate::in_std(&file.module)
                && !left.iter().any(|name| name == std_module(file))
                && std::fs::read_to_string(&file.path)
                    .expect("read")
                    .contains("fn shiba_rt_exit(")
        });
        assert!(declared, "{left:?}");
    }

    /// A std type or trait is found by its name alone (`lang_item`), so one
    /// in a module that may be left out must not share its name.
    #[test]
    fn lazy_modules_declare_unique_names() {
        let (_dir, pkg) = std_package("");
        let texts: Vec<(&str, String)> = pkg
            .files
            .iter()
            .filter(|file| crate::in_std(&file.module))
            .map(|file| {
                let text = std::fs::read_to_string(&file.path).expect("read");
                (std_module(file), text)
            })
            .collect();
        let scans: Vec<(&str, Scan<'_>)> = texts
            .iter()
            .map(|(name, text)| (*name, scan(text)))
            .collect();
        let mut by_module: FxHashMap<&str, Vec<&Scan<'_>>> = FxHashMap::default();
        for (name, scan) in &scans {
            by_module.entry(name).or_default().push(scan);
        }
        let mut owners: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
        for (&name, scans) in &by_module {
            for scan in scans {
                for &declared in scan.types.iter().chain(&scan.traits) {
                    owners.entry(declared).or_default().push(name);
                }
            }
        }
        // Every module an empty program leaves out.
        let lazy = skipped("");
        assert!(!lazy.is_empty());
        for (&name, scans) in &by_module {
            if !lazy.iter().any(|left| left == name) {
                continue;
            }
            for scan in scans {
                for declared in scan.types.iter().chain(&scan.traits) {
                    // Rust's `rc::Weak` and `sync::Weak`, the `Iter`s of `path` and `sync`, and the
                    // traits that `os::unix` and `os::windows` share: no lang lookup names them
                    // or `Weak`, and that of `Iter` names its module too.
                    if matches!(
                        *declared,
                        "Weak" | "Iter" | "OsStrExt" | "OsStringExt" | "CommandExt"
                    ) {
                        continue;
                    }
                    let owners = &owners[declared];
                    assert_eq!(owners.len(), 1, "`{declared}` of std::{name}: {owners:?}");
                }
            }
        }
    }

    /// `select` is a byte scan taught by hand; what a program needs is
    /// decided later, by the resolver and typeck. So build every `tests/run`
    /// fixture with all of std loaded and require each std module mono
    /// reaches to be one `select` loads: a miss is either an error or a
    /// silently different resolution under lazy selection.
    mod lazy_select_loads_every_std_module_mono_reaches {
        #[test]
        fn shard_0() {
            super::select_loads_what_mono_reaches(0);
        }
        #[test]
        fn shard_1() {
            super::select_loads_what_mono_reaches(1);
        }
        #[test]
        fn shard_2() {
            super::select_loads_what_mono_reaches(2);
        }
        #[test]
        fn shard_3() {
            super::select_loads_what_mono_reaches(3);
        }
    }

    /// The tests that share the fixtures: shard `n` takes every fourth from `n`.
    const SHARDS: usize = 4;

    fn select_loads_what_mono_reaches(shard: usize) {
        let mut fixtures = Vec::new();
        files(&root().join("tests/run"), &mut fixtures);
        assert!(fixtures.len() > 500, "{}", fixtures.len());
        if let Ok(filter) = std::env::var("SHIBA_FIXTURE") {
            let stem = |path: &PathBuf| path.file_stem().map(|s| s.to_string_lossy().into_owned());
            let stems: Vec<String> = fixtures.iter().filter_map(stem).collect();
            let names: Vec<&str> = filter.split(',').map(str::trim).collect();
            let exact = |name: &str| stems.iter().any(|stem| stem == name);
            fixtures.retain(|path| {
                stem(path).is_some_and(|stem| {
                    (names.iter())
                        .any(|name| stem == *name || (!exact(name) && stem.contains(name)))
                })
            });
        }
        let fixtures: Vec<PathBuf> = (fixtures.into_iter().skip(shard).step_by(SHARDS)).collect();
        use std::sync::atomic::{AtomicUsize, Ordering};
        let found = std::sync::Mutex::new(Vec::new());
        let (checked, whole) = (AtomicUsize::new(0), AtomicUsize::new(0));
        // The shards run side by side.
        let cores = std::thread::available_parallelism().map_or(8, std::num::NonZero::get);
        let workers = (cores / SHARDS).clamp(2, 8);
        std::thread::scope(|scope| {
            for worker in 0..workers {
                let own = fixtures.iter().skip(worker).step_by(workers);
                let (found, checked, whole) = (&found, &checked, &whole);
                std::thread::Builder::new()
                    .stack_size(256 << 20)
                    .spawn_scoped(scope, move || {
                        for fixture in own {
                            let counter = match reach_miss(fixture) {
                                Reach::Whole => whole,
                                Reach::Within => checked,
                                Reach::Miss(why) => {
                                    found.lock().expect("found").push(why);
                                    checked
                                }
                            };
                            counter.fetch_add(1, Ordering::Relaxed);
                        }
                    })
                    .expect("spawn");
            }
        });
        let (checked, whole) = (checked.into_inner(), whole.into_inner());
        eprintln!("{checked} fixtures checked, {whole} loading all of std");
        let found = found.into_inner().expect("found");
        assert!(
            found.is_empty(),
            "lazy std selection left out a module the build needs; teach \
             crates/shiba_driver/src/lazy.rs (`scan`/`Scan`) to load it:\n{}",
            found.join("\n")
        );
        if std::env::var_os("SHIBA_FIXTURE").is_none() {
            assert!(
                checked > 400 / SHARDS,
                "{checked} checked, {whole} loading all of std"
            );
        }
    }

    enum Reach {
        /// `select` loads all of std, so there is nothing to miss.
        Whole,
        Within,
        Miss(String),
    }

    /// Whether `fixture`'s full-std mono stays within what `select` loads.
    fn reach_miss(fixture: &Path) -> Reach {
        let shown = fixture.display();
        let main = std::fs::read_to_string(fixture).expect("read");
        let (dir, pkg) = std_package(&main);
        // A fixture that includes a file finds it beside itself.
        let data = root().join("tests/run/include_data");
        if data.is_dir() {
            let into = dir.path().join("src/include_data");
            std::fs::create_dir_all(&into).expect("create include_data");
            for entry in std::fs::read_dir(&data).expect("read include_data") {
                let path = entry.expect("an entry").path();
                std::fs::copy(&path, into.join(path.file_name().expect("a name"))).expect("copy");
            }
        }
        // The shared graph picks what a fresh scan does (`a_shared_std_graph_selects_as_a_fresh_scan`).
        let cache = crate::StdCache::global();
        let Some(kept) = select(
            &pkg,
            1,
            &mut FxHashMap::default(),
            Some(&cache),
            &mut None,
            None,
        ) else {
            return Reach::Whole;
        };
        let loaded: FxHashSet<String> = kept
            .files
            .iter()
            .filter(|file| crate::in_std(&file.module))
            .map(|file| std_module(file).to_string())
            .collect();
        let mut options = crate::Options::default();
        if main.lines().any(|line| line.trim() == "//! panic: unwind") {
            options.config.panic = "unwind".to_string();
        }
        let options = crate::Options {
            root: dir.path().to_path_buf(),
            out_dir: dir.path().join("out"),
            emit: crate::Emit::Object,
            ..options
        };
        let mut session = crate::Session::new(options);
        session.share_std(crate::StdCache::global());
        session.record_std_reach();
        if let Err(why) = session.compile_package(&pkg) {
            return Reach::Miss(format!(
                "{shown}: does not build with all of std: {why}\n{}",
                session.render_diagnostics()
            ));
        }
        let mut missed: Vec<&String> = session
            .std_reach()
            .expect("recorded")
            .iter()
            .filter(|module| !loaded.contains(*module))
            .collect();
        if missed.is_empty() {
            return Reach::Within;
        }
        missed.sort();
        Reach::Miss(format!(
            "{shown}: mono reaches std::{missed:?}, which select left out"
        ))
    }
}
