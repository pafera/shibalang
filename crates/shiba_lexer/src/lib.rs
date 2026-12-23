//! Tokens and the lexer for `.shiba` source.

use shiba_diag::{codes, Diagnostic, ErrorSink, Fix};
use shiba_span::{FileId, Span};

pub mod literal;

/// An integer literal suffix, one per primitive integer type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntSuffix {
    I8,
    I16,
    I32,
    I64,
    I128,
    Isize,
    U8,
    U16,
    U32,
    U64,
    U128,
    Usize,
}

impl IntSuffix {
    #[must_use]
    pub fn from_name(name: &str) -> Option<IntSuffix> {
        Some(match name {
            "i8" => IntSuffix::I8,
            "i16" => IntSuffix::I16,
            "i32" => IntSuffix::I32,
            "i64" => IntSuffix::I64,
            "i128" => IntSuffix::I128,
            "isize" => IntSuffix::Isize,
            "u8" => IntSuffix::U8,
            "u16" => IntSuffix::U16,
            "u32" => IntSuffix::U32,
            "u64" => IntSuffix::U64,
            "u128" => IntSuffix::U128,
            "usize" => IntSuffix::Usize,
            _ => return None,
        })
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            IntSuffix::I8 => "i8",
            IntSuffix::I16 => "i16",
            IntSuffix::I32 => "i32",
            IntSuffix::I64 => "i64",
            IntSuffix::I128 => "i128",
            IntSuffix::Isize => "isize",
            IntSuffix::U8 => "u8",
            IntSuffix::U16 => "u16",
            IntSuffix::U32 => "u32",
            IntSuffix::U64 => "u64",
            IntSuffix::U128 => "u128",
            IntSuffix::Usize => "usize",
        }
    }
}

/// A float literal suffix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatSuffix {
    F32,
    F64,
}

impl FloatSuffix {
    #[must_use]
    pub fn from_name(name: &str) -> Option<FloatSuffix> {
        match name {
            "f32" => Some(FloatSuffix::F32),
            "f64" => Some(FloatSuffix::F64),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            FloatSuffix::F32 => "f32",
            FloatSuffix::F64 => "f64",
        }
    }
}

/// The closed keyword set of SPEC §2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keyword {
    As,
    Break,
    Const,
    Continue,
    Else,
    Enum,
    Extern,
    False,
    Fn,
    For,
    If,
    Impl,
    Import,
    In,
    Let,
    Loop,
    Match,
    Mut,
    Pub,
    Return,
    /// `self` as a value.
    SelfValue,
    /// `Self` as a type.
    SelfTy,
    Static,
    Struct,
    Trait,
    True,
    Type,
    Unsafe,
    Use,
    Where,
    While,
}

impl Keyword {
    #[must_use]
    pub fn from_name(name: &str) -> Option<Keyword> {
        Some(match name {
            "as" => Keyword::As,
            "break" => Keyword::Break,
            "const" => Keyword::Const,
            "continue" => Keyword::Continue,
            "else" => Keyword::Else,
            "enum" => Keyword::Enum,
            "extern" => Keyword::Extern,
            "false" => Keyword::False,
            "fn" => Keyword::Fn,
            "for" => Keyword::For,
            "if" => Keyword::If,
            "impl" => Keyword::Impl,
            "import" => Keyword::Import,
            "in" => Keyword::In,
            "let" => Keyword::Let,
            "loop" => Keyword::Loop,
            "match" => Keyword::Match,
            "mut" => Keyword::Mut,
            "pub" => Keyword::Pub,
            "return" => Keyword::Return,
            "self" => Keyword::SelfValue,
            "Self" => Keyword::SelfTy,
            "static" => Keyword::Static,
            "struct" => Keyword::Struct,
            "trait" => Keyword::Trait,
            "true" => Keyword::True,
            "type" => Keyword::Type,
            "unsafe" => Keyword::Unsafe,
            "use" => Keyword::Use,
            "where" => Keyword::Where,
            "while" => Keyword::While,
            _ => return None,
        })
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Keyword::As => "as",
            Keyword::Break => "break",
            Keyword::Const => "const",
            Keyword::Continue => "continue",
            Keyword::Else => "else",
            Keyword::Enum => "enum",
            Keyword::Extern => "extern",
            Keyword::False => "false",
            Keyword::Fn => "fn",
            Keyword::For => "for",
            Keyword::If => "if",
            Keyword::Impl => "impl",
            Keyword::Import => "import",
            Keyword::In => "in",
            Keyword::Let => "let",
            Keyword::Loop => "loop",
            Keyword::Match => "match",
            Keyword::Mut => "mut",
            Keyword::Pub => "pub",
            Keyword::Return => "return",
            Keyword::SelfValue => "self",
            Keyword::SelfTy => "Self",
            Keyword::Static => "static",
            Keyword::Struct => "struct",
            Keyword::Trait => "trait",
            Keyword::True => "true",
            Keyword::Type => "type",
            Keyword::Unsafe => "unsafe",
            Keyword::Use => "use",
            Keyword::Where => "where",
            Keyword::While => "while",
        }
    }
}

/// `name` as source spells it — `r#` in front of the one kind of name
/// that needs it, a keyword. `self` and `Self` take no `r#` (Rust's rule: they
/// are not names a raw identifier may spell).
#[must_use]
pub fn source_name(name: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    if matches!(name, "self" | "Self") || Keyword::from_name(name).is_none() {
        Cow::Borrowed(name)
    } else {
        Cow::Owned(format!("r#{name}"))
    }
}

/// Every punctuation token. `>>` and `<<` are deliberately absent: there is no
/// shift operator, so the lexer always emits two `Gt`/two `Lt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Punct {
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    EqEq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    AndAnd,
    OrOr,
    Not,
    Amp,
    Pipe,
    Arrow,
    FatArrow,
    Dot,
    DotDot,
    DotDotEq,
    Comma,
    Colon,
    ColonColon,
    /// Appears in `[T; N]` and at a statement's end, where it is `W0006`.
    Semi,
    Question,
    At,
    Hash,
    Underscore,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    /// `<<` (SPEC §5.2).
    Shl,
    /// `>>` (SPEC §5.2).
    Shr,
    /// `^` (SPEC §5.2).
    Caret,
    AmpEq,
    PipeEq,
    CaretEq,
    ShlEq,
    ShrEq,
}

impl Punct {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Punct::Plus => "+",
            Punct::Minus => "-",
            Punct::Star => "*",
            Punct::Slash => "/",
            Punct::Percent => "%",
            Punct::Eq => "=",
            Punct::EqEq => "==",
            Punct::Ne => "!=",
            Punct::Lt => "<",
            Punct::Gt => ">",
            Punct::Le => "<=",
            Punct::Ge => ">=",
            Punct::AndAnd => "&&",
            Punct::OrOr => "||",
            Punct::Not => "!",
            Punct::Amp => "&",
            Punct::Pipe => "|",
            Punct::Arrow => "->",
            Punct::FatArrow => "=>",
            Punct::Dot => ".",
            Punct::DotDot => "..",
            Punct::DotDotEq => "..=",
            Punct::Comma => ",",
            Punct::Colon => ":",
            Punct::ColonColon => "::",
            Punct::Semi => ";",
            Punct::Question => "?",
            Punct::At => "@",
            Punct::Hash => "#",
            Punct::Underscore => "_",
            Punct::LParen => "(",
            Punct::RParen => ")",
            Punct::LBrace => "{",
            Punct::RBrace => "}",
            Punct::LBracket => "[",
            Punct::RBracket => "]",
            Punct::PlusEq => "+=",
            Punct::MinusEq => "-=",
            Punct::StarEq => "*=",
            Punct::SlashEq => "/=",
            Punct::PercentEq => "%=",
            Punct::Shl => "<<",
            Punct::Shr => ">>",
            Punct::Caret => "^",
            Punct::AmpEq => "&=",
            Punct::PipeEq => "|=",
            Punct::CaretEq => "^=",
            Punct::ShlEq => "<<=",
            Punct::ShrEq => ">>=",
        }
    }

    /// A line ending in one of these continues on the next line.
    #[must_use]
    pub fn continues_line(self) -> bool {
        matches!(
            self,
            Punct::Comma
                | Punct::LParen
                | Punct::LBracket
                | Punct::LBrace
                | Punct::Plus
                | Punct::Minus
                | Punct::Star
                | Punct::Slash
                | Punct::Percent
                | Punct::Eq
                | Punct::EqEq
                | Punct::Ne
                | Punct::Lt
                | Punct::Gt
                | Punct::Le
                | Punct::Ge
                | Punct::AndAnd
                | Punct::OrOr
                | Punct::Arrow
                | Punct::FatArrow
                | Punct::Colon
                | Punct::ColonColon
                | Punct::Dot
                | Punct::Pipe
                | Punct::Amp
                | Punct::Shl
                | Punct::Shr
                | Punct::Caret
                | Punct::AmpEq
                | Punct::PipeEq
                | Punct::CaretEq
                | Punct::ShlEq
                | Punct::ShrEq
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Ident,
    TypeIdent,
    ConstIdent,
    Lifetime,
    Int { suffix: Option<IntSuffix> },
    Float { suffix: Option<FloatSuffix> },
    Str,
    RawStr,
    ByteStr,
    Char,
    Kw(Keyword),
    Punct(Punct),
    Newline,
    DocComment,
    Comment,
    Eof,
}

impl TokenKind {
    #[must_use]
    pub fn is_comment(self) -> bool {
        matches!(self, TokenKind::Comment | TokenKind::DocComment)
    }

    #[must_use]
    pub fn is_literal(self) -> bool {
        matches!(
            self,
            TokenKind::Int { .. }
                | TokenKind::Float { .. }
                | TokenKind::Str
                | TokenKind::RawStr
                | TokenKind::ByteStr
                | TokenKind::Char
                | TokenKind::Kw(Keyword::True | Keyword::False)
        )
    }

    #[must_use]
    pub fn is_punct(self, punct: Punct) -> bool {
        self == TokenKind::Punct(punct)
    }

    #[must_use]
    pub fn is_kw(self, keyword: Keyword) -> bool {
        self == TokenKind::Kw(keyword)
    }

    /// Suppresses a line break that immediately follows this token.
    #[must_use]
    pub fn continues_line(self) -> bool {
        match self {
            TokenKind::Punct(punct) => punct.continues_line(),
            _ => false,
        }
    }

    /// How the token is named in an `expected X, found Y` message.
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            TokenKind::Ident => "identifier",
            TokenKind::TypeIdent => "type name",
            TokenKind::ConstIdent => "constant name",
            TokenKind::Lifetime => "lifetime",
            TokenKind::Int { .. } => "integer literal",
            TokenKind::Float { .. } => "float literal",
            TokenKind::Str => "string literal",
            TokenKind::RawStr => "raw string literal",
            TokenKind::ByteStr => "byte string literal",
            TokenKind::Char => "char literal",
            TokenKind::Kw(keyword) => keyword.as_str(),
            TokenKind::Punct(punct) => punct.as_str(),
            TokenKind::Newline => "newline",
            TokenKind::DocComment => "doc comment",
            TokenKind::Comment => "comment",
            TokenKind::Eof => "end of file",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    #[must_use]
    pub fn new(kind: TokenKind, span: Span) -> Token {
        Token { kind, span }
    }
}

/// The source text of a token, useful for identifiers and literals.
#[must_use]
pub fn token_text<'a>(source: &'a str, token: &Token) -> &'a str {
    let lo = token.span.lo as usize;
    let hi = token.span.hi as usize;
    source.get(lo..hi).unwrap_or("")
}

/// Tokenize a whole file. Errors go to `sink`; the token stream always ends
/// with `Eof`.
pub fn tokenize(file: FileId, text: &str, sink: &mut ErrorSink) -> Vec<Token> {
    Lexer::new(file, text).run(sink)
}

pub struct Lexer<'a> {
    file: FileId,
    text: &'a str,
    pos: usize,
    tokens: Vec<Token>,
    prev_significant: Option<TokenKind>,
    /// Where the last significant token ended, for the leading-operator fix.
    prev_end: usize,
    /// The last [`Lexer::scan_gap`].
    gap: Option<(usize, Option<(Punct, usize)>)>,
    /// Nesting depth of `(` and `[`, which suppress line breaks.
    paren_depth: u32,
    /// The block comments so far.
    blocks: Vec<std::ops::Range<usize>>,
    /// The `paren_depth` and `angle_depth` outside each open `{`: a block (a closure body in a
    /// call's arguments) has line breaks again.
    brace_saved: Vec<(u32, u32)>,
    /// Open `<` of a turbofish (`::<`); 0 outside one.
    angle_depth: u32,
    /// The last token is the `>` that closes a turbofish.
    turbofish_end: bool,
    /// After `as`: 1 in its prefix (`&`, `*const`), 2 in the type's path, else 0.
    as_ty: u8,
    /// `as fn(..)` seen: the `paren_depth` its `(` opens at, then 0.
    fn_ptr: u32,
    /// `fn` seen in a type, waiting for its `(`; or, after the `)`, for `->`.
    fn_ret: u8,
    /// In a `let` pattern, before its `:`.
    let_pat: bool,
}

impl<'a> Lexer<'a> {
    #[must_use]
    pub fn new(file: FileId, text: &'a str) -> Lexer<'a> {
        Lexer {
            file,
            text,
            pos: 0,
            tokens: Vec::new(),
            prev_significant: None,
            prev_end: 0,
            gap: None,
            paren_depth: 0,
            blocks: Vec::new(),
            brace_saved: Vec::new(),
            angle_depth: 0,
            turbofish_end: false,
            as_ty: 0,
            fn_ptr: 0,
            fn_ret: 0,
            let_pat: false,
        }
    }

    pub fn run(&mut self, sink: &mut ErrorSink) -> Vec<Token> {
        if self.pos == 0 && self.text.starts_with('\u{feff}') {
            self.pos = '\u{feff}'.len_utf8();
        }
        self.lone_crs(sink);
        while let Some(ch) = self.peek() {
            match ch {
                ' ' | '\t' => {
                    // A run of indentation in one step.
                    let bytes = self.text.as_bytes();
                    self.pos += 1;
                    while matches!(bytes.get(self.pos), Some(b' ' | b'\t')) {
                        self.pos += 1;
                    }
                }
                '\r' if self.rest().starts_with("\r\n") => self.line_break(sink),
                '\r' => {
                    self.bump();
                }
                '\n' => self.line_break(sink),
                '/' if self.rest().starts_with("//") => self.comment(),
                '/' if self.rest().starts_with("/*") => self.block_comment(sink),
                'r' if raw_string_hashes(self.rest()).is_some() => self.raw_string(sink),
                // `r#name` is `name` written to escape a keyword.
                'r' if self.rest().starts_with("r#") => self.raw_ident(sink),
                'b' if self.rest().starts_with("b\"") => self.quoted(sink, 1, TokenKind::ByteStr),
                'b' if self.at_byte_literal() => self.byte_literal(sink),
                '"' => self.quoted(sink, 0, TokenKind::Str),
                '\'' => self.quote(sink),
                c if c.is_ascii_digit() => self.number(sink),
                c if c.is_ascii_alphabetic() || c == '_' => {
                    if c == '_' && !self.peek_at(1).is_some_and(is_ident_continue) {
                        let start = self.pos;
                        self.bump();
                        self.push(TokenKind::Punct(Punct::Underscore), self.span_from(start));
                    } else {
                        self.word(sink);
                    }
                }
                _ => self.punct_or_error(sink),
            }
        }
        let end = Span::new(self.file, self.text.len() as u32, self.text.len() as u32);
        self.tokens.push(Token::new(TokenKind::Eof, end));
        std::mem::take(&mut self.tokens)
    }

    /// `E0008` for every `\r` not followed by `\n`, wherever it sits: only `\n`
    /// and `\r\n` end a line (SPEC §2), and editors that break at a lone `\r`
    /// would disagree with the reported line numbers.
    fn lone_crs(&self, sink: &mut ErrorSink) {
        let bytes = self.text.as_bytes();
        for (at, _) in self
            .text
            .match_indices('\r')
            .filter(|&(at, _)| bytes.get(at + 1) != Some(&b'\n'))
        {
            if at >= self.pos {
                sink.error(
                    codes::E0008,
                    Span::new(self.file, at as u32, at as u32 + 1),
                    "a lone carriage return is not a line break; use `\\n` or `\\r\\n`",
                );
            }
        }
    }

    fn span_from(&self, start: usize) -> Span {
        Span::new(self.file, start as u32, self.pos as u32)
    }

    fn push(&mut self, kind: TokenKind, span: Span) {
        self.turbofish_end = false;
        if let TokenKind::Punct(punct) = kind {
            self.turbofish(punct);
        }
        self.track_as_type(kind);
        self.prev_significant = Some(kind);
        self.prev_end = span.hi as usize;
        self.tokens.push(Token::new(kind, span));
    }

    /// Follow the type after `as`, whose `<` opens angle brackets like a
    /// turbofish's: `x as Box<dyn Tr>` ends at its line break.
    fn track_as_type(&mut self, kind: TokenKind) {
        if self.angle_depth > 0 {
            return;
        }
        // `as fn(..) -> T`: `fn_ret` is 1 after `fn`, 2 after the `)` closing its parameters.
        if self.fn_ret == 2 {
            self.fn_ret = 0;
            if kind == TokenKind::Punct(Punct::Arrow) {
                self.as_ty = 1;
                return;
            }
        }
        if self.fn_ret == 1 && kind == TokenKind::Punct(Punct::LParen) {
            self.fn_ret = 0;
            self.fn_ptr = self.paren_depth;
            return;
        }
        if self.fn_ptr > 0 {
            if kind == TokenKind::Punct(Punct::RParen) && self.paren_depth < self.fn_ptr {
                self.fn_ptr = 0;
                self.fn_ret = 2;
            }
            return;
        }
        // `let pat: T` types like `as T`.
        match kind {
            TokenKind::Kw(Keyword::Let) => self.let_pat = true,
            TokenKind::Punct(Punct::Colon) if self.let_pat => {
                self.let_pat = false;
                self.as_ty = 1;
                return;
            }
            TokenKind::Punct(Punct::Eq) => self.let_pat = false,
            _ => {}
        }
        if self.as_ty == 1 && kind == TokenKind::Kw(Keyword::Fn) {
            self.as_ty = 0;
            self.fn_ret = 1;
            return;
        }
        let is_name = matches!(
            kind,
            TokenKind::Ident | TokenKind::TypeIdent | TokenKind::ConstIdent
        ) || kind == TokenKind::Kw(Keyword::SelfTy);
        self.as_ty = match (self.as_ty, kind) {
            (_, TokenKind::Kw(Keyword::As)) => 1,
            (1, TokenKind::Punct(Punct::Amp | Punct::Star) | TokenKind::Lifetime) => 1,
            (1, TokenKind::Kw(Keyword::Mut | Keyword::Const)) => 1,
            (1 | 2, TokenKind::Punct(Punct::ColonColon)) => 2,
            (1 | 2, _) if is_name => 2,
            (2, TokenKind::Punct(Punct::Lt)) => 2,
            _ => 0,
        };
    }

    /// Track the angle brackets of a turbofish; called before `punct` is
    /// `prev_significant`.
    fn turbofish(&mut self, punct: Punct) {
        let opens = match punct {
            Punct::Lt => 1,
            Punct::Shl => 2,
            _ => 0,
        };
        let closes = match punct {
            Punct::Gt => 1,
            Punct::Shr => 2,
            _ => 0,
        };
        let after_path = self.prev_significant == Some(TokenKind::Punct(Punct::ColonColon))
            || (self.as_ty == 2 && punct == Punct::Lt);
        if self.angle_depth > 0 || after_path {
            self.angle_depth += opens;
        }
        if closes > 0 && self.angle_depth > 0 {
            self.turbofish_end = self.angle_depth == closes;
            self.angle_depth = self.angle_depth.saturating_sub(closes);
        }
    }

    fn peek(&self) -> Option<char> {
        self.text[self.pos..].chars().next()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.text[self.pos..].chars().nth(n)
    }

    fn rest(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn eat(&mut self, ch: char) -> bool {
        if self.peek() == Some(ch) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn line_break(&mut self, sink: &mut ErrorSink) {
        let start = self.pos;
        self.eat('\r');
        self.eat('\n');
        let continues = self.prev_significant.is_some_and(TokenKind::continues_line);
        if self.paren_depth > 0 || (continues && !self.turbofish_end) {
            return;
        }
        // SPEC §2.1: a line that starts with `.`, `&&` or `||` continues the
        // previous one, and the canonical form puts the operator at its end.
        if self.prev_significant.is_some() {
            if let Some((punct, at)) = self.leading_operator() {
                self.leading_operator_spelling(sink, punct, at);
                return;
            }
        }
        let span = self.span_from(start);
        self.push(TokenKind::Newline, span);
    }

    /// The operator a line starts with, and where it starts: `.` (but not
    /// `..`/`..=`), `&&` or `||`. The gap may hold spaces, line breaks and
    /// plain `//` comments.
    fn leading_operator(&mut self) -> Option<(Punct, usize)> {
        // Every line break of one gap has the same answer: scanning on from each
        // was quadratic in a long comment block.
        if let Some((_, found)) = self.gap.filter(|(end, _)| self.pos <= *end) {
            return found;
        }
        let gap = self.scan_gap();
        self.gap = Some(gap);
        gap.1
    }

    /// Where the gap from `pos` ends, and the operator there.
    fn scan_gap(&self) -> (usize, Option<(Punct, usize)>) {
        let bytes = self.text.as_bytes();
        let mut at = self.pos;
        loop {
            let Some(byte) = bytes.get(at) else {
                return (at, None);
            };
            match byte {
                b' ' | b'\t' | b'\r' | b'\n' => at += 1,
                b'/' if bytes.get(at + 1) == Some(&b'/') => {
                    // A doc comment is content, not a gap (`////` is not one).
                    if bytes.get(at + 2) == Some(&b'/') && bytes.get(at + 3) != Some(&b'/') {
                        return (at, None);
                    }
                    while at < bytes.len() && bytes[at] != b'\n' {
                        at += 1;
                    }
                }
                _ => break,
            }
        }
        let rest = &self.text[at..];
        if rest.starts_with("..") {
            return (at, None);
        }
        for (text, punct) in [
            (".", Punct::Dot),
            ("&&", Punct::AndAnd),
            ("||", Punct::OrOr),
        ] {
            if rest.starts_with(text) {
                return (at, Some((punct, at)));
            }
        }
        (at, None)
    }

    /// `W0006` for a leading operator, with the fix that moves it up.
    fn leading_operator_spelling(&mut self, sink: &mut ErrorSink, punct: Punct, at: usize) {
        let op = punct.as_str();
        let span = Span::new(self.file, at as u32, (at + op.len()) as u32);
        let mut diag = Diagnostic::warning(
            codes::W0006,
            span,
            format!("a line may not start with `{op}`; write it at the end of the previous line"),
        )
        .with_extra("spelling", "leading-operator");
        let gap = &self.text[self.prev_end..at];
        if gap
            .bytes()
            .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            && gap.bytes().filter(|b| *b == b'\n').count() == 1
        {
            let edit = Span::new(self.file, self.prev_end as u32, span.hi);
            diag = diag.with_fix(Fix::replace(edit, format!("{op}{gap}")));
        }
        sink.emit(diag);
    }

    fn comment(&mut self) {
        let start = self.pos;
        let doc = self.rest().starts_with("///") && !self.rest().starts_with("////");
        self.pos += if doc { 3 } else { 2 };
        // The comment ends before `\n` or `\r\n`; a lone `\r` is inside it.
        let rest = self.rest().as_bytes();
        let end = match rest.iter().position(|&b| b == b'\n') {
            Some(at) if at > 0 && rest[at - 1] == b'\r' => at - 1,
            Some(at) => at,
            None => rest.len(),
        };
        self.pos += end;
        let kind = if doc {
            TokenKind::DocComment
        } else {
            TokenKind::Comment
        };
        // Comments are not significant: they neither end a line nor suppress one.
        self.tokens.push(Token::new(kind, self.span_from(start)));
    }

    fn block_comment(&mut self, sink: &mut ErrorSink) {
        let start = self.pos;
        self.pos += 2;
        // They nest, as in Rust.
        let mut depth = 1;
        while depth > 0 && self.peek().is_some() {
            let rest = self.rest();
            if rest.starts_with("*/") {
                depth -= 1;
                self.pos += 2;
            } else if rest.starts_with("/*") {
                depth += 1;
                self.pos += 2;
            } else {
                self.bump();
            }
        }
        let mut diag = Diagnostic::error(
            codes::E0004,
            self.span_from(start),
            "block comments are not part of shibalang",
        );
        if depth == 0 {
            diag.fixes = self.line_comments(start);
            self.blocks.push(start..self.pos);
        }
        sink.emit(diag);
    }

    /// The block comment at `start..pos` as `//` lines: in place when it is one
    /// line that ends its own, else above the line it starts on.
    fn line_comments(&self, start: usize) -> Vec<Fix> {
        let text = &self.text[start..self.pos];
        let line_at = |at: usize| self.text[..at].rfind('\n').map_or(0, |at| at + 1);
        let mut line = line_at(start);
        // Not inside a string or a comment that spans lines.
        while let Some(lo) = (self.tokens.iter().rev())
            .take_while(|token| token.span.hi as usize > line)
            .filter(|token| token.kind != TokenKind::Newline)
            .map(|token| token.span.lo as usize)
            .chain(
                (self.blocks.iter().rev())
                    .take_while(|b| b.end > line)
                    .map(|b| b.start),
            )
            .find(|lo| *lo < line)
        {
            line = line_at(lo);
        }
        let before = &self.text[line..start];
        let own = before.trim().is_empty();
        let (mark, body) = match text.as_bytes()[2] {
            b'*' if own && text.len() > 4 && !text.starts_with("/***") && self.at_item() => {
                ("///", &text[3..])
            }
            b'*' if text.len() > 4 && !text.starts_with("/***") => ("//", &text[3..]),
            b'!' => ("//!", &text[3..]),
            _ => ("//", &text[2..]),
        };
        let body = body.strip_suffix("*/").unwrap_or("");
        let mut lines: Vec<&str> = body.lines().map(str::trim).collect();
        // The `*` that starts each line of a boxed comment is layout.
        if lines.len() > 1
            && lines[1..]
                .iter()
                .all(|l| l.is_empty() || l.starts_with('*'))
        {
            for line in &mut lines[1..] {
                *line = line.strip_prefix('*').unwrap_or(line).trim();
            }
        }
        while lines.len() > 1 && lines.last().is_some_and(|line| line.is_empty()) {
            lines.pop();
        }
        if lines.len() > 1 && lines[0].is_empty() {
            lines.remove(0);
        }
        if lines.is_empty() {
            lines.push("");
        }
        let comment = |line: &str| format!("{mark} {line}").trim_end().to_string();
        let lines: Vec<String> = lines.into_iter().map(comment).collect();
        let ends = (self.rest().lines().next()).is_none_or(|rest| rest.trim().is_empty());
        let indent = &before[..before.len() - before.trim_start().len()];
        if ends && (own || lines.len() == 1) {
            let text = lines.join(&format!("\n{indent}"));
            return vec![Fix::replace(self.span_from(start), text)];
        }
        let above: String = (lines.iter())
            .map(|line| format!("{indent}{line}\n"))
            .collect();
        let at = Span::new(self.file, line as u32, line as u32);
        vec![Fix::insert(at, above), Fix::delete(self.span_from(start))]
    }

    /// Whether an item, which takes `///`, comes next.
    fn at_item(&self) -> bool {
        let mut rest = self.rest().trim_start();
        loop {
            let skipped = if rest.starts_with("//") {
                rest.find('\n')
            } else if rest.starts_with("/*") {
                rest.find("*/").map(|at| at + 2)
            } else if rest.starts_with("#[") {
                rest.find(']').map(|at| at + 1)
            } else {
                break;
            };
            let Some(at) = skipped else { return false };
            rest = rest[at..].trim_start();
        }
        let mut words = rest.split_whitespace();
        let next = words.next().unwrap_or("");
        let item = |word: &str| {
            let word = word.split('(').next().unwrap_or("");
            matches!(
                word,
                "pub" | "fn" | "struct" | "enum" | "trait" | "impl" | "const" | "static" | "type"
            )
        };
        let mut before = (self.tokens.iter().rev())
            .map(|token| token.kind)
            .filter(|kind| *kind != TokenKind::Newline)
            .peekable();
        // No doc comment goes on a `<const N: usize>`, or below an attribute.
        let last = before.peek().copied();
        let generic =
            next == "const" && matches!(last, Some(TokenKind::Punct(Punct::Lt | Punct::Comma)));
        let attr = last == Some(TokenKind::Punct(Punct::RBracket)) && {
            let mut depth = 0;
            let open = before.by_ref().find(|kind| {
                match kind {
                    TokenKind::Punct(Punct::RBracket) => depth += 1,
                    TokenKind::Punct(Punct::LBracket) => depth -= 1,
                    _ => {}
                }
                depth == 0
            });
            open.is_some() && before.next() == Some(TokenKind::Punct(Punct::Hash))
        };
        self.paren_depth == 0
            && !generic
            && !attr
            && !next.starts_with("fn(")
            && (item(next) || (next == "unsafe" && words.next().is_some_and(item)))
    }

    fn word(&mut self, sink: &mut ErrorSink) {
        let start = self.pos;
        self.eat_ascii(|b| is_ident_continue(char::from(b)));
        let text = &self.text[start..self.pos];
        let span = self.span_from(start);
        let kind = classify_ident(text);
        if violates_case(text) {
            let fixed = recase(text);
            let diag = Diagnostic::error(
                codes::E0001,
                span,
                format!("`{text}` violates the casing rule of SPEC §2; write `{fixed}`"),
            )
            .with_fix(Fix::replace(span, fixed).likely());
            sink.emit(diag);
        }
        self.push(kind, span);
    }

    /// `r#name` — the name without its `r#`, as one `Ident` token. The
    /// span is the name alone, so every `Ident::new(token_text(..))` reads the
    /// bare name and `mod r#import` looks up `import.shiba`; the formatter
    /// prints the `r#` back from the name alone (it is there exactly when the
    /// name is a keyword), which is the one canonical form. `r#` before a name
    /// that is no keyword is `W0006` `raw_ident`, fixed by deleting it.
    fn raw_ident(&mut self, sink: &mut ErrorSink) {
        let start = self.pos;
        self.pos += 2;
        let name_start = self.pos;
        self.eat_ascii(|b| is_ident_continue(char::from(b)));
        let prefix = Span::new(self.file, start as u32, name_start as u32);
        let span = self.span_from(name_start);
        if self.pos == name_start {
            sink.error(
                codes::E0007,
                self.span_from(start),
                "`r#` must be followed by a name",
            );
            return;
        }
        let name = &self.text[name_start..self.pos];
        // A name starts with a letter or `_`: `r#1` is no identifier.
        if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            sink.error(
                codes::E0007,
                self.span_from(start),
                "`r#` must be followed by a name",
            );
            return;
        }
        // A keyword keeps the `Ident` kind — that is what lets it stand where
        // a name goes. Any other name keeps the case its spelling asks for, so
        // `r#Foo` is still a type name.
        let kind = if Keyword::from_name(name).is_some() {
            TokenKind::Ident
        } else {
            sink.emit(
                Diagnostic::warning(
                    codes::W0006,
                    prefix,
                    format!("`{name}` is no keyword, so `r#` says nothing; write `{name}`"),
                )
                .with_extra("spelling", "raw_ident")
                .with_fix(Fix::delete(prefix)),
            );
            classify_ident(name)
        };
        self.push(kind, span);
    }

    fn number(&mut self, sink: &mut ErrorSink) {
        let start = self.pos;
        let mut is_float = false;
        let tuple_index = self
            .prev_significant
            .is_some_and(|kind| kind.is_punct(Punct::Dot));
        if tuple_index {
            // After `.` only digits form a tuple index, so `t.0.1` is two indices.
            self.eat_digits(|c| c.is_ascii_digit());
        } else if self.rest().starts_with("0x") || self.rest().starts_with("0X") {
            self.pos += 2;
            self.eat_digits(|c| c.is_ascii_hexdigit());
        } else if self.rest().starts_with("0b") || self.rest().starts_with("0B") {
            self.pos += 2;
            self.eat_digits(|c| c == '0' || c == '1');
        } else if self.rest().starts_with("0o") || self.rest().starts_with("0O") {
            self.pos += 2;
            self.eat_digits(|c| ('0'..='7').contains(&c));
        } else {
            self.eat_digits(|c| c.is_ascii_digit());
            if self.peek() == Some('.') && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
                is_float = true;
                self.bump();
                self.eat_digits(|c| c.is_ascii_digit());
            }
            if matches!(self.peek(), Some('e' | 'E')) {
                let exponent = match self.peek_at(1) {
                    Some(c) if c.is_ascii_digit() => true,
                    Some('+' | '-') => self.peek_at(2).is_some_and(|c| c.is_ascii_digit()),
                    _ => false,
                };
                if exponent {
                    is_float = true;
                    self.bump();
                    if matches!(self.peek(), Some('+' | '-')) {
                        self.bump();
                    }
                    self.eat_digits(|c| c.is_ascii_digit());
                }
            }
        }

        let suffix_start = self.pos;
        self.eat_ascii(|b| is_ident_continue(char::from(b)));
        let suffix = &self.text[suffix_start..self.pos];
        let suffix_span = self.span_from(suffix_start);
        let span = self.span_from(start);

        let int_suffix = if suffix.is_empty() {
            None
        } else {
            IntSuffix::from_name(suffix)
        };
        let float_suffix = if suffix.is_empty() {
            None
        } else {
            FloatSuffix::from_name(suffix)
        };

        let kind = match (is_float, int_suffix, float_suffix) {
            (false, Some(i), None) => TokenKind::Int { suffix: Some(i) },
            (false, None, Some(f)) => TokenKind::Float { suffix: Some(f) },
            (true, None, Some(f)) => TokenKind::Float { suffix: Some(f) },
            (false, None, None) => {
                if !suffix.is_empty() {
                    self.bad_suffix(sink, suffix, suffix_span);
                }
                TokenKind::Int { suffix: None }
            }
            (true, None, None) => {
                if !suffix.is_empty() {
                    self.bad_suffix(sink, suffix, suffix_span);
                }
                TokenKind::Float { suffix: None }
            }
            // `1.5u8`: an integer suffix on a float, or no suffix at all.
            (_, _, _) => {
                self.bad_suffix(sink, suffix, suffix_span);
                if is_float {
                    TokenKind::Float { suffix: None }
                } else {
                    TokenKind::Int { suffix: None }
                }
            }
        };
        self.check_number(sink, kind, span);
        self.push(kind, span);
    }

    /// Reports a literal whose value cannot be represented.
    fn check_number(&self, sink: &mut ErrorSink, kind: TokenKind, span: Span) {
        let text = &self.text[span.lo as usize..span.hi as usize];
        let (what, ok) = match kind {
            TokenKind::Int { .. } => ("integer", literal::parse_int(text).is_some()),
            TokenKind::Float { .. } => (
                "float",
                literal::parse_float(text).is_some_and(|(v, _)| v.is_finite()),
            ),
            _ => return,
        };
        if !ok && !sink_has_error_at(sink, span) {
            sink.error(
                codes::E0007,
                span,
                format!("invalid or out-of-range {what} literal `{text}`"),
            );
        }
    }

    fn bad_suffix(&self, sink: &mut ErrorSink, suffix: &str, span: Span) {
        sink.error(
            codes::E0002,
            span,
            format!("`{suffix}` is not a primitive type name, so it cannot be a literal suffix"),
        );
    }

    fn eat_digits(&mut self, is_digit: impl Fn(char) -> bool) {
        self.eat_ascii(|b| is_digit(char::from(b)) || b == b'_');
    }

    /// Skip ASCII bytes that `keep` accepts; every caller's set is ASCII.
    fn eat_ascii(&mut self, keep: impl Fn(u8) -> bool) {
        let bytes = self.text.as_bytes();
        while bytes
            .get(self.pos)
            .is_some_and(|&b| b.is_ascii() && keep(b))
        {
            self.pos += 1;
        }
    }

    /// A string, raw string or byte string; `skip` skips a leading `b`/`r`.
    fn quoted(&mut self, sink: &mut ErrorSink, skip: usize, kind: TokenKind) {
        let start = self.pos;
        self.pos += skip;
        self.bump();
        loop {
            match self.peek() {
                None => {
                    // A string may span lines, so a missing `"` runs to the
                    // end of the file: point at the line that opened it.
                    let line = self.text[start..]
                        .find('\n')
                        .map_or(self.pos, |end| start + end);
                    sink.error(
                        codes::E0006,
                        Span::new(self.file, start as u32, line as u32),
                        "unterminated string literal: no closing `\"` before the end of the file",
                    );
                    break;
                }
                Some('"') => {
                    self.bump();
                    break;
                }
                Some('\\') => {
                    self.bump();
                    self.escape(sink, true, kind == TokenKind::ByteStr);
                }
                Some(_) => {
                    self.bump();
                }
            }
        }
        let span = self.span_from(start);
        let text = &self.text[start..self.pos];
        let valid = if kind == TokenKind::ByteStr {
            literal::decode_bytes(text).is_some()
        } else {
            literal::decode_string(text).is_some()
        };
        if !valid && !sink_has_error_at(sink, span) {
            sink.error(codes::E0007, span, "invalid string literal");
        }
        self.push(kind, span);
    }

    fn raw_string(&mut self, sink: &mut ErrorSink) {
        let start = self.pos;
        let hashes = raw_string_hashes(self.rest()).unwrap_or(0);
        self.pos += 1 + hashes + 1;
        let close = format!("\"{}", "#".repeat(hashes));
        loop {
            if self.peek().is_none() {
                sink.error(
                    codes::E0006,
                    self.span_from(start),
                    "unterminated raw string literal",
                );
                break;
            }
            if self.rest().starts_with(&close) {
                self.pos += close.len();
                break;
            }
            self.bump();
        }
        let span = self.span_from(start);
        self.push(TokenKind::RawStr, span);
    }

    /// Consume one escape sequence; `self.pos` is just past the backslash.
    /// Only a string body takes `continuation`: `'\<newline>'` stays `E0003`.
    /// `byte` is a `b"…"` or `b'…'` body, where `\xNN` may exceed 7F.
    fn escape(&mut self, sink: &mut ErrorSink, continuation: bool, byte: bool) {
        let start = self.pos - 1;
        match self.peek() {
            Some('\n') if continuation => self.string_continuation(sink, start),
            Some('\r') if continuation && self.peek_at(1) == Some('\n') => {
                self.string_continuation(sink, start);
            }
            Some('n' | 'r' | 't' | '\\' | '"' | '\'' | '0') => {
                self.bump();
            }
            Some('x') => {
                self.bump();
                let mut digits = 0;
                while digits < 2 && self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                    self.bump();
                    digits += 1;
                }
                if digits != 2 {
                    self.bad_escape(sink, start);
                } else if !byte && !self.text[self.pos - 2..self.pos].starts_with(|c| c < '8') {
                    sink.error(
                        codes::E0003,
                        self.span_from(start),
                        "`\\xNN` above `\\x7F` is not a character; write `\\u{NN}`, or use a byte string `b\"…\"`",
                    );
                }
            }
            Some('u') => {
                self.bump();
                let ok = self.eat('{');
                let mut digits = 0;
                if ok {
                    while digits < 6 && self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                        self.bump();
                        digits += 1;
                    }
                }
                if !ok || digits == 0 || !self.eat('}') {
                    self.bad_escape(sink, start);
                }
            }
            Some(_) => {
                self.bump();
                self.bad_escape(sink, start);
            }
            None => {}
        }
    }

    /// A `\` at the end of a line joins the next one, as Rust's does; the
    /// canonical form is one line, so this is a `W0006` spelling.
    fn string_continuation(&mut self, sink: &mut ErrorSink, start: usize) {
        if self.peek() == Some('\r') {
            self.bump();
        }
        while matches!(self.peek(), Some(' ' | '\t' | '\r' | '\n')) {
            self.bump();
        }
        let span = Span::new(self.file, start as u32, self.pos as u32);
        let diag = Diagnostic::warning(
            codes::W0006,
            span,
            "a string may not continue onto the next line with `\\`; write it on one line",
        )
        .with_extra("spelling", "string-continuation")
        .with_fix(Fix::replace(span, String::new()));
        sink.emit(diag);
    }

    fn bad_escape(&self, sink: &mut ErrorSink, start: usize) {
        sink.error(
            codes::E0003,
            self.span_from(start),
            "unknown escape sequence",
        );
    }

    /// `'a'` and `'\n'` are char literals; `'a` is a lifetime.
    fn quote(&mut self, sink: &mut ErrorSink) {
        let start = self.pos;
        match self.peek_at(1) {
            Some('\\') => {
                self.bump();
                self.bump();
                self.escape(sink, false, false);
                if !self.eat('\'') {
                    sink.error(
                        codes::E0006,
                        self.span_from(start),
                        "unterminated char literal",
                    );
                }
                self.push_char(sink, start);
            }
            Some(_) if self.peek_at(2) == Some('\'') => {
                self.bump();
                self.bump();
                self.bump();
                self.push_char(sink, start);
            }
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                self.bump();
                while self.peek().is_some_and(is_ident_continue) {
                    self.bump();
                }
                let span = self.span_from(start);
                self.push(TokenKind::Lifetime, span);
            }
            _ => {
                self.bump();
                sink.error(
                    codes::E0005,
                    self.span_from(start),
                    "`'` does not begin a char literal or a lifetime",
                );
            }
        }
    }

    /// `b'` then one character or escape and a closing `'`.
    fn at_byte_literal(&self) -> bool {
        self.peek_at(1) == Some('\'')
            && (self.peek_at(2) == Some('\\')
                || (self.peek_at(2).is_some() && self.peek_at(3) == Some('\'')))
    }

    /// `b'a'`: a `u8` literal.
    fn byte_literal(&mut self, sink: &mut ErrorSink) {
        let start = self.pos;
        self.bump();
        self.bump();
        if self.eat('\\') {
            self.escape(sink, false, true);
        } else {
            self.bump();
        }
        let closed = self.eat('\'');
        let span = self.span_from(start);
        if !sink_has_error_at(sink, span) {
            if !closed {
                sink.error(codes::E0006, span, "unterminated byte literal");
            } else if literal::decode_byte(&self.text[start..self.pos]).is_none() {
                sink.error(
                    codes::E0007,
                    span,
                    "a byte literal is one ASCII character or one escape",
                );
            }
        }
        self.push(
            TokenKind::Int {
                suffix: Some(IntSuffix::U8),
            },
            span,
        );
    }

    fn push_char(&mut self, sink: &mut ErrorSink, start: usize) {
        let span = self.span_from(start);
        let text = &self.text[start..self.pos];
        if text.ends_with('\'')
            && literal::decode_char(text).is_none()
            && !sink_has_error_at(sink, span)
        {
            sink.error(codes::E0007, span, "invalid char literal");
        }
        self.push(TokenKind::Char, span);
    }

    fn punct_or_error(&mut self, sink: &mut ErrorSink) {
        let start = self.pos;
        const THREE: &[(&str, Punct)] = &[
            ("..=", Punct::DotDotEq),
            ("<<=", Punct::ShlEq),
            (">>=", Punct::ShrEq),
        ];
        const TWO: &[(&str, Punct)] = &[
            ("==", Punct::EqEq),
            ("!=", Punct::Ne),
            ("<=", Punct::Le),
            (">=", Punct::Ge),
            ("&&", Punct::AndAnd),
            ("||", Punct::OrOr),
            ("->", Punct::Arrow),
            ("=>", Punct::FatArrow),
            ("..", Punct::DotDot),
            ("::", Punct::ColonColon),
            ("+=", Punct::PlusEq),
            ("-=", Punct::MinusEq),
            ("*=", Punct::StarEq),
            ("/=", Punct::SlashEq),
            ("%=", Punct::PercentEq),
            ("<<", Punct::Shl),
            (">>", Punct::Shr),
            ("&=", Punct::AmpEq),
            ("|=", Punct::PipeEq),
            ("^=", Punct::CaretEq),
        ];
        let first = self.text.as_bytes().get(self.pos).copied();
        for (text, punct) in THREE.iter().chain(TWO) {
            // The first byte rules out most entries without a compare.
            if Some(text.as_bytes()[0]) == first && self.rest().starts_with(text) {
                self.pos += text.len();
                let span = self.span_from(start);
                self.push(TokenKind::Punct(*punct), span);
                return;
            }
        }
        let single = match self.peek() {
            Some('+') => Punct::Plus,
            Some('-') => Punct::Minus,
            Some('*') => Punct::Star,
            Some('/') => Punct::Slash,
            Some('%') => Punct::Percent,
            Some('=') => Punct::Eq,
            Some('<') => Punct::Lt,
            Some('>') => Punct::Gt,
            Some('!') => Punct::Not,
            Some('&') => Punct::Amp,
            Some('|') => Punct::Pipe,
            Some('^') => Punct::Caret,
            Some('.') => Punct::Dot,
            Some(',') => Punct::Comma,
            Some(':') => Punct::Colon,
            Some('?') => Punct::Question,
            Some('@') => Punct::At,
            Some(';') => Punct::Semi,
            Some('#') => Punct::Hash,
            Some('(') => Punct::LParen,
            Some(')') => Punct::RParen,
            Some('{') => Punct::LBrace,
            Some('}') => Punct::RBrace,
            Some('[') => Punct::LBracket,
            Some(']') => Punct::RBracket,
            Some(other) => {
                self.bump();
                let span = self.span_from(start);
                sink.error(
                    codes::E0005,
                    span,
                    format!("`{other}` cannot begin a token"),
                );
                return;
            }
            None => return,
        };
        self.bump();
        match single {
            Punct::LParen | Punct::LBracket => self.paren_depth += 1,
            Punct::RParen | Punct::RBracket => {
                self.paren_depth = self.paren_depth.saturating_sub(1);
            }
            Punct::LBrace => {
                (self.brace_saved).push((self.paren_depth, self.angle_depth));
                self.paren_depth = 0;
                self.angle_depth = 0;
            }
            Punct::RBrace => {
                if let Some((paren, angle)) = self.brace_saved.pop() {
                    self.paren_depth = paren;
                    self.angle_depth = angle;
                }
            }
            _ => {}
        }
        let span = self.span_from(start);
        self.push(TokenKind::Punct(single), span);
    }
}

/// True when an error already covers `span` (e.g. a bad suffix).
fn sink_has_error_at(sink: &ErrorSink, span: Span) -> bool {
    sink.diagnostics().iter().any(|d| {
        let s = d.primary_span();
        s.file == span.file && s.lo >= span.lo && s.hi <= span.hi
    })
}

fn is_ident_continue(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

/// The number of `#` in a raw-string opener, if one starts here.
fn raw_string_hashes(rest: &str) -> Option<usize> {
    let mut chars = rest.chars();
    if chars.next() != Some('r') {
        return None;
    }
    let mut hashes = 0;
    loop {
        match chars.next() {
            Some('#') => {
                hashes += 1;
                if hashes > 4 {
                    return None;
                }
            }
            Some('"') => return Some(hashes),
            _ => return None,
        }
    }
}

/// The token kind of a bare word: keyword first, then SPEC §2 casing.
#[must_use]
pub fn classify_ident(text: &str) -> TokenKind {
    if let Some(keyword) = Keyword::from_name(text) {
        return TokenKind::Kw(keyword);
    }
    let Some(first) = text.chars().next() else {
        return TokenKind::Ident;
    };
    if !first.is_ascii_uppercase() {
        return TokenKind::Ident;
    }
    let screaming = text.len() > 1
        && text
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if screaming {
        TokenKind::ConstIdent
    } else {
        TokenKind::TypeIdent
    }
}

/// `fooBar` and `Foo_bar` are not valid names in either namespace.
fn violates_case(text: &str) -> bool {
    let Some(first) = text.chars().next() else {
        return false;
    };
    if first.is_ascii_uppercase() {
        matches!(classify_ident(text), TokenKind::TypeIdent) && text.contains('_')
    } else {
        text.chars().any(|c| c.is_ascii_uppercase())
    }
}

/// `text` in the case its first letter asks for: `foo_bar` for `fooBar`,
/// `FooBar` for `Foo_bar`.
fn recase(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 4);
    if text.starts_with(|c: char| c.is_ascii_uppercase()) {
        let mut upper = true;
        for c in text.chars() {
            if c == '_' {
                upper = true;
            } else if upper {
                out.push(c.to_ascii_uppercase());
                upper = false;
            } else {
                out.push(c);
            }
        }
    } else {
        let chars: Vec<char> = text.chars().collect();
        for (index, &c) in chars.iter().enumerate() {
            if c.is_ascii_uppercase() && index > 0 && !out.ends_with('_') {
                // A word starts after a lowercase letter, or at the last
                // capital of a run (`parseHTTPBody` is `parse_http_body`).
                let prev = chars[index - 1];
                let next_lower = chars.get(index + 1).is_some_and(char::is_ascii_lowercase);
                if !prev.is_ascii_uppercase() || next_lower {
                    out.push('_');
                }
            }
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

#[cfg(test)]
mod tests;
