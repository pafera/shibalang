//! The shibalang parser: a token stream plus its source become an AST.

mod expr;
pub use expr::MACRO_SPELLINGS;
mod pat;

#[cfg(test)]
mod tests;

use std::collections::HashMap;

use shiba_ast::{
    Attr, AttrArg, Block, Bound, ByRef, Comment, ConstDecl, EnumDecl, Expr, ExprKind, ExternBlock,
    FailedItem, Field, File, FnDecl, GenericParam, Generics, Ident, ImplDecl, ImportDecl,
    ImportLang, ImportOption, Item, ItemKind, Lifetime, Lit, ModDecl, Mutability, NamedParam,
    NodeIdGen, Param, PatKind, Path, Pattern, SelfParam, StaticDecl, Stmt, StmtKind, StructDecl,
    StructKind, Symbol, TailLead, TraitBinding, TraitDecl, TraitRef, Type, TypeAlias, TypeKind,
    UseDecl, Variant, VariantKind, Vis,
};
use shiba_diag::{codes, Diagnostic, ErrorSink, Fix};
use shiba_lexer::{token_text, Keyword, Punct, Token, TokenKind};
use shiba_span::{FileId, Span};

/// Keywords that can begin an item, used for error recovery.
const ITEM_START: &[Keyword] = &[
    Keyword::Fn,
    Keyword::Struct,
    Keyword::Enum,
    Keyword::Trait,
    Keyword::Impl,
    Keyword::Const,
    Keyword::Static,
    Keyword::Type,
    Keyword::Use,
    Keyword::Import,
    Keyword::Extern,
    Keyword::Unsafe,
    Keyword::Pub,
];

/// Longest operator or `.` chain; each link is one level of later passes.
const MAX_CHAIN: usize = 20_000;

/// Deepest nesting of expressions, types, patterns and blocks (`E0012`).
const MAX_DEPTH: u32 = 256;

const EOF_TOKEN: Token = Token {
    kind: TokenKind::Eof,
    span: Span::DUMMY,
};

const COLON: TokenKind = TokenKind::Punct(Punct::Colon);
const EQ: TokenKind = TokenKind::Punct(Punct::Eq);
const LBRACE: TokenKind = TokenKind::Punct(Punct::LBrace);
const LPAREN: TokenKind = TokenKind::Punct(Punct::LParen);
const RBRACE: TokenKind = TokenKind::Punct(Punct::RBrace);
const RPAREN: TokenKind = TokenKind::Punct(Punct::RParen);

/// Parse one file. Errors go to `sink`; the AST is best-effort.
pub fn parse_file(file: FileId, source: &str, tokens: &[Token], sink: &mut ErrorSink) -> File {
    Parser::new(file, source, tokens, sink).parse_file()
}

pub struct Parser<'a> {
    file: FileId,
    source: &'a str,
    /// The token stream without comments; always ends with `Eof`.
    tokens: Vec<Token>,
    comments: Vec<Comment>,
    /// Doc comment text keyed by the index of the token it precedes.
    docs: HashMap<usize, (String, Span)>,
    pos: usize,
    /// Current nesting depth, bounded by `MAX_DEPTH`.
    depth: u32,
    /// Set once the depth limit fired; later errors are cascades and are muted.
    too_deep: bool,
    /// Token index of the last `expected` error; a second one there is a cascade.
    last_error: Option<usize>,
    ids: NodeIdGen,
    /// Set inside an `if`/`while`/`match`/`for` head, where `Path {` opens a
    /// block rather than a struct literal (SPEC §15's `struct_lit` ambiguity).
    no_struct_lit: bool,
    /// Set while the type of a cast is parsed, up to its first arguments.
    cast: bool,
    /// Inside an `if`/`while` head, where a stray `let` is `E0331`.
    let_head: bool,
    /// Inline bounds parsed in `<…>`, flushed once the item's `where`
    /// clause is known: the rendered `T: Ord`, the bound, and its delete span.
    pending_bounds: Vec<(String, Bound, Span)>,
    /// The `'b: 'a` of the `where` clause being parsed.
    where_outlives: Vec<(Lifetime, Lifetime)>,
    /// The further `use` items a tree stands for, held until
    /// the item that wrote it has been pushed.
    pending_use: Vec<UseDecl>,
    /// Inside `debug_assert!`, whose inner `assert!` has no spelling.
    quiet_spelling: bool,
    /// The next block is the body of a closure with no written result type.
    closure_body: bool,
    /// The Rust spellings met so far, reported or not.
    spellings: usize,
    /// The `json!` values parsed, for `File::json`.
    json: Vec<shiba_ast::NodeId>,
    /// The `cfg!(..)` calls parsed, for `File::cfg_bang`.
    cfg_bang: Vec<shiba_ast::NodeId>,
    /// Each `cfg!(..)`'s `!` and call, held until the file is complete:
    /// where a user `cfg` shadows it, dropping the `!` would call that.
    cfg_spellings: Vec<(Span, shiba_ast::NodeId)>,
    /// For `File::failed_items`.
    failed_items: Vec<FailedItem>,
    /// The inline modules being parsed.
    mod_stack: Vec<Symbol>,
    /// The `&mut Formatter` parameter of the function being parsed, which
    /// `write!` onto it writes with `write_str`; onto anything else, `write_fmt`.
    fmt_param: Option<Symbol>,
    /// Inside a `fmt` written `-> fmt::Result`: `?` and `Ok(())` are spellings.
    fmt_result: bool,
    /// The fixes of that spelling, which only hold together: one diagnostic.
    fmt_fixes: Vec<Fix>,
    /// `ref`/`ref mut` fn parameters of the signature being parsed.
    ref_params: Vec<(Span, Ident, Mutability)>,
    /// An `expected` error was reported in this statement or item; the rest
    /// of it reports no more.
    muted: bool,
    /// `mod name;` was read: an item that declares nothing.
    skipped: bool,
    /// The token the statement or arm being parsed starts at.
    stmt_at: usize,
    /// The `&&` or `||` line that starts a statement of its own.
    ended_at: Option<usize>,
    sink: &'a mut ErrorSink,
}

impl<'a> Parser<'a> {
    pub fn new(
        file: FileId,
        source: &'a str,
        tokens: &[Token],
        sink: &'a mut ErrorSink,
    ) -> Parser<'a> {
        let mut plain = Vec::with_capacity(tokens.len());
        let mut comments = Vec::new();
        let mut docs = HashMap::new();
        let mut pending: Option<(String, Span)> = None;
        for token in tokens {
            match token.kind {
                TokenKind::Comment => comments.push(Comment {
                    span: token.span,
                    text: comment_text(source, token),
                    doc: false,
                }),
                TokenKind::DocComment => {
                    let text = comment_text(source, token);
                    comments.push(Comment {
                        span: token.span,
                        text: text.clone(),
                        doc: true,
                    });
                    pending = Some(match pending.take() {
                        Some((mut previous, span)) => {
                            previous.push('\n');
                            previous.push_str(&text);
                            (previous, span)
                        }
                        None => (text, token.span),
                    });
                }
                TokenKind::Newline => plain.push(*token),
                _ => {
                    if let Some(doc) = pending.take() {
                        docs.insert(plain.len(), doc);
                    }
                    plain.push(*token);
                }
            }
        }
        Parser {
            file,
            source,
            tokens: plain,
            comments,
            docs,
            pos: 0,
            depth: 0,
            too_deep: false,
            last_error: None,
            ids: NodeIdGen::new(),
            no_struct_lit: false,
            cast: false,
            let_head: false,
            pending_bounds: Vec::new(),
            where_outlives: Vec::new(),
            pending_use: Vec::new(),
            quiet_spelling: false,
            closure_body: false,
            spellings: 0,
            json: Vec::new(),
            cfg_bang: Vec::new(),
            cfg_spellings: Vec::new(),
            failed_items: Vec::new(),
            mod_stack: Vec::new(),
            fmt_param: None,
            fmt_result: false,
            fmt_fixes: Vec::new(),
            ref_params: Vec::new(),
            muted: false,
            skipped: false,
            stmt_at: usize::MAX,
            ended_at: None,
            sink,
        }
    }

    #[must_use]
    pub fn parse_file(mut self) -> File {
        let mut items = Vec::new();
        let mut attrs = Vec::new();
        loop {
            self.skip_newlines();
            if self.at_eof() {
                break;
            }
            if self.at_punct(Punct::Hash) && self.peek_n(1) == TokenKind::Punct(Punct::Not) {
                let top = items.is_empty();
                attrs.extend(self.inner_attrs(top));
                continue;
            }
            self.parse_item_into(&mut items);
        }
        let mut orphans: Vec<(String, Span)> = self.docs.drain().map(|(_, doc)| doc).collect();
        orphans.sort_by_key(|(_, span)| span.lo);
        for (text, span) in orphans {
            self.sink.emit(
                Diagnostic::error(codes::E0011, span, "doc comment has no item to attach to")
                    .with_label(format!("`{text}`"))
                    .with_fix(Fix::delete(span).likely()),
            );
        }
        let file = File {
            attrs,
            items,
            comments: std::mem::take(&mut self.comments),
            json: std::mem::take(&mut self.json),
            cfg_bang: std::mem::take(&mut self.cfg_bang),
            failed_items: std::mem::take(&mut self.failed_items),
            test_items: Vec::new(),
        };
        self.cfg_spellings(&file);
        file
    }

    /// `W0006` for each `cfg!(..)`. Its `!` is dropped only where no
    /// `cfg` item, `use` or local is in scope: elsewhere the call is the
    /// user's, so the fix would change what it calls.
    fn cfg_spellings(&mut self, file: &File) {
        let shadowed = shiba_ast::cfgscope::shadowed_calls(file);
        for (bang, call) in std::mem::take(&mut self.cfg_spellings) {
            let fix = if shadowed.contains(&call) {
                Fix::delete(bang).likely()
            } else {
                Fix::delete(bang)
            };
            self.rust_spelling(
                "macro",
                bang,
                "shiba has no macros; `cfg` is a function whose argument is a `#[cfg]` predicate",
                vec![fix],
            );
        }
    }

    /// One item of a file or an inline module, with recovery.
    fn parse_item_into(&mut self, items: &mut Vec<Item>) {
        let start = self.pos;
        self.muted = false;
        if let Some(item) = self.parse_item() {
            let also = self.also_use(&item);
            items.push(item);
            items.extend(also);
        } else if !std::mem::take(&mut self.skipped) {
            self.recover_to_item();
            if self.pos == start {
                self.bump();
            }
        }
    }

    // ---- token navigation -------------------------------------------------

    fn peek_token(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .or_else(|| self.tokens.last())
            .unwrap_or(&EOF_TOKEN)
    }

    fn peek(&self) -> TokenKind {
        self.peek_token().kind
    }

    fn peek_n(&self, n: usize) -> TokenKind {
        self.tokens
            .get(self.pos + n)
            .map_or(TokenKind::Eof, |token| token.kind)
    }

    fn bump(&mut self) -> Token {
        let token = *self.peek_token();
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
        token
    }

    fn at(&self, kind: TokenKind) -> bool {
        self.peek() == kind
    }

    fn at_punct(&self, punct: Punct) -> bool {
        self.peek().is_punct(punct)
    }

    /// Whether the next token begins a `>` that closes generic arguments. A
    /// `>>` is one token now that `>>` is a shift operator, so it closes two.
    fn at_gt(&self) -> bool {
        matches!(self.peek(), TokenKind::Punct(Punct::Gt | Punct::Shr))
    }

    /// Consume one closing `>`, splitting a `>>` into the two it lexes as one.
    fn eat_gt(&mut self) -> bool {
        match self.peek() {
            TokenKind::Punct(Punct::Gt) => {
                self.bump();
                true
            }
            TokenKind::Punct(Punct::Shr) => {
                let token = *self.peek_token();
                let mid = token.span.lo + 1;
                self.tokens[self.pos] = Token {
                    kind: TokenKind::Punct(Punct::Gt),
                    span: Span::new(token.span.file, mid, token.span.hi),
                };
                true
            }
            _ => false,
        }
    }

    /// `<`, or the first `<` of a `<<` (`Option<<T as Tr>::X>`).
    fn at_lt(&self) -> bool {
        matches!(self.peek(), TokenKind::Punct(Punct::Lt | Punct::Shl))
    }

    /// Whether a type's name has arguments: `<`, or a `<<` (`Vec<<T as Tr>::X>`). After the
    /// type of a cast it may be a shift.
    fn at_args_lt(&self) -> bool {
        match self.peek() {
            TokenKind::Punct(Punct::Lt) => true,
            TokenKind::Punct(Punct::Shl) => !self.cast || self.at_qualified_arg(),
            _ => false,
        }
    }

    /// `::<` of arguments in an expression, or `::<<T as Tr>::X>`.
    fn at_turbofish(&self) -> bool {
        self.at_punct(Punct::ColonColon) && self.args_follow()
    }

    fn args_follow(&self) -> bool {
        matches!(self.peek_n(1), TokenKind::Punct(Punct::Lt | Punct::Shl))
    }

    /// Whether the second `<` of a `<<` opens a `<T as Tr>::`: no shift is written so.
    fn at_qualified_arg(&self) -> bool {
        let (mut angles, mut others, mut seen) = (1usize, 0usize, false);
        for at in 1.. {
            let closed = match self.peek_n(at) {
                TokenKind::Eof | TokenKind::Punct(Punct::Semi) => return false,
                TokenKind::Newline if angles == 1 && others == 0 => return false,
                TokenKind::Kw(Keyword::As) if angles == 1 && others == 0 => {
                    seen = true;
                    0
                }
                TokenKind::Punct(Punct::LParen | Punct::LBracket | Punct::LBrace) => {
                    others += 1;
                    0
                }
                TokenKind::Punct(Punct::RParen | Punct::RBracket | Punct::RBrace) => {
                    if others == 0 {
                        return false;
                    }
                    others -= 1;
                    0
                }
                TokenKind::Punct(Punct::Lt) if others == 0 => {
                    angles += 1;
                    0
                }
                TokenKind::Punct(Punct::Shl) if others == 0 => {
                    angles += 2;
                    0
                }
                TokenKind::Punct(Punct::Gt) if others == 0 => 1,
                TokenKind::Punct(Punct::Shr) if others == 0 => 2,
                _ => 0,
            };
            if closed > angles {
                return false;
            }
            angles -= closed;
            if angles == 0 {
                return seen && self.peek_n(at + 1) == TokenKind::Punct(Punct::ColonColon);
            }
        }
        false
    }

    fn eat_lt(&mut self) -> bool {
        // What is inside is no longer next to an operator.
        self.cast = false;
        match self.peek() {
            TokenKind::Punct(Punct::Lt) => {
                self.bump();
                true
            }
            TokenKind::Punct(Punct::Shl) => {
                let token = *self.peek_token();
                self.tokens[self.pos] = Token {
                    kind: TokenKind::Punct(Punct::Lt),
                    span: Span::new(token.span.file, token.span.lo + 1, token.span.hi),
                };
                true
            }
            _ => false,
        }
    }

    /// `<T as Trait>` of a qualified path, up to its `::`.
    pub(crate) fn parse_qself(&mut self) -> Option<(Type, Option<TraitRef>)> {
        self.eat_lt();
        let ty = self.parse_type()?;
        let trait_ = if self.eat_kw(Keyword::As) {
            Some(self.parse_trait_ref()?)
        } else {
            None
        };
        if !self.eat_gt() {
            self.error_expected(TokenKind::Punct(Punct::Gt));
            return None;
        }
        self.expect(TokenKind::Punct(Punct::ColonColon))?;
        Some((ty, trait_))
    }

    fn at_kw(&self, keyword: Keyword) -> bool {
        self.peek().is_kw(keyword)
    }

    /// Whether the next token that is not a newline is `keyword`, so a
    /// `where` clause may start on the line after the signature.
    fn at_kw_after_newlines(&self, keyword: Keyword) -> bool {
        let mut at = self.pos;
        while self
            .tokens
            .get(at)
            .is_some_and(|token| token.kind == TokenKind::Newline)
        {
            at += 1;
        }
        self.tokens
            .get(at)
            .is_some_and(|token| token.kind.is_kw(keyword))
    }

    /// Whether the next token that is not a newline is `punct`.
    fn at_punct_after_newlines(&self, punct: Punct) -> bool {
        self.tokens[self.pos.min(self.tokens.len())..]
            .iter()
            .find(|token| token.kind != TokenKind::Newline)
            .is_some_and(|token| token.kind.is_punct(punct))
    }

    /// `dyn` and `move` are contextual keywords: SPEC §2's reserved list omits
    /// them, so they are lexed as identifiers and recognised by position.
    fn at_contextual(&self, name: &str) -> bool {
        self.at(TokenKind::Ident) && token_text(self.source, self.peek_token()) == name
    }

    fn at_eof(&self) -> bool {
        self.at(TokenKind::Eof)
    }

    fn eat(&mut self, kind: TokenKind) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn eat_punct(&mut self, punct: Punct) -> bool {
        if self.at_punct(punct) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn eat_kw(&mut self, keyword: Keyword) -> bool {
        if self.at_kw(keyword) {
            self.bump();
            true
        } else {
            false
        }
    }

    /// A `{` on the line after a block header: `W0006` `brace_next_line`.
    fn header_brace(&mut self) {
        self.next_line(
            LBRACE,
            "brace_next_line",
            "a block's `{` goes on the header's line",
        );
    }

    /// An `else` on the line after an `if` block's `}`: `W0006` `else_next_line`.
    pub(crate) fn else_brace(&mut self) {
        let message = "`else` goes on the line of the closing `}`";
        self.next_line(TokenKind::Kw(Keyword::Else), "else_next_line", message);
    }

    /// `kind` after newlines: report `spelling`, fix it onto this line, go to it.
    fn next_line(&mut self, kind: TokenKind, spelling: &'static str, message: &str) {
        let mut at = self.pos;
        while self
            .tokens
            .get(at)
            .is_some_and(|t| t.kind == TokenKind::Newline)
        {
            at += 1;
        }
        let Some(token) = self.tokens.get(at).filter(|t| t.kind == kind) else {
            return;
        };
        if at == self.pos {
            return;
        }
        let gap = Span::new(self.file, self.prev_hi(), token.span.lo);
        let blank = self.source[gap.lo as usize..gap.hi as usize]
            .bytes()
            .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'));
        let fixes = if blank {
            vec![Fix::replace(gap, " ")]
        } else {
            Vec::new()
        };
        let span = token.span;
        self.rust_spelling(spelling, span, message, fixes);
        self.pos = at;
    }

    /// At `ref x` / `ref mut x`: a binding mode, not a name.
    pub(crate) fn at_ref_binding(&self) -> bool {
        self.at(TokenKind::Ident)
            && matches!(
                self.peek_n(1),
                TokenKind::Ident | TokenKind::Kw(Keyword::Mut)
            )
            && token_text(self.source, self.peek_token()) == "ref"
    }

    /// `fn f(ref x: T)`: the parameter is `x: T` and the body starts with
    /// `let ref x = x` (`W0006` `param_ref`).
    fn bind_ref_params(&mut self, found: &[(Span, Ident, Mutability)], body: Option<&mut Block>) {
        if found.is_empty() {
            return;
        }
        let mut fixes = Vec::new();
        let mut lets = String::new();
        let mut stmts = Vec::new();
        for (span, name, m) in found {
            let plain = if *m == Mutability::Mut { "mut " } else { "" };
            fixes.push(Fix::replace(*span, format!("{plain}{}", name.name)));
            let written = if *m == Mutability::Mut {
                "ref mut"
            } else {
                "ref"
            };
            lets.push_str(&format!("\nlet {written} {0} = {0}", name.name));
            let at = name.span;
            let pat = Pattern {
                id: self.ids.next_id(),
                span: at,
                kind: PatKind::Bind(ByRef::Yes(*m), Mutability::Not, name.clone(), None),
            };
            let value = Expr {
                id: self.ids.next_id(),
                span: at,
                kind: ExprKind::Path(Path::new(vec![name.clone()], at), None),
            };
            stmts.push(Stmt {
                id: self.ids.next_id(),
                span: at,
                attrs: Vec::new(),
                kind: StmtKind::Let(pat, None, Some(value)),
            });
        }
        lets.push('\n');
        // A bodiless trait `fn` only drops the `ref`.
        if let Some(body) = &body {
            let open = body.span.lo + 1;
            fixes.push(Fix::insert(Span::new(body.span.file, open, open), lets));
        }
        let first = found[0].0;
        self.rust_spelling(
            "param_ref",
            first,
            "a parameter is a name: the body borrows it with `let ref` (SPEC §5.6)",
            fixes,
        );
        if let Some(body) = body {
            body.stmts.splice(0..0, stmts);
        }
    }

    fn skip_newlines(&mut self) {
        while self.at(TokenKind::Newline) {
            self.bump();
        }
    }

    fn lo(&self) -> u32 {
        self.peek_token().span.lo
    }

    fn prev_hi(&self) -> u32 {
        match self.pos.checked_sub(1).and_then(|i| self.tokens.get(i)) {
            Some(token) => token.span.hi,
            None => 0,
        }
    }

    fn span_from(&self, lo: u32) -> Span {
        Span::new(self.file, lo, self.prev_hi().max(lo))
    }

    // ---- diagnostics ------------------------------------------------------

    /// Enter one nesting level; false (after one `E0012`) when too deep.
    pub(crate) fn enter(&mut self) -> bool {
        if self.too_deep {
            return false;
        }
        if self.depth >= MAX_DEPTH {
            self.sink.error(
                codes::E0012,
                self.peek_token().span,
                format!("nesting is deeper than {MAX_DEPTH} levels"),
            );
            self.too_deep = true;
            // Unwind quietly: everything after this reads as end of file.
            self.pos = self.tokens.len();
            return false;
        }
        self.depth += 1;
        true
    }

    /// True while a chain of `n` links is within bounds; else one `E0012`.
    pub(crate) fn chain_ok(&mut self, n: usize) -> bool {
        if n <= MAX_CHAIN {
            return true;
        }
        if !self.too_deep {
            self.sink.error(
                codes::E0012,
                self.peek_token().span,
                format!("expression chain is longer than {MAX_CHAIN} operators"),
            );
            self.too_deep = true;
            self.pos = self.tokens.len();
        }
        false
    }

    pub(crate) fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    /// True when an `expected` error here would only repeat the last one.
    fn is_cascade(&mut self) -> bool {
        // An unterminated literal swallowed the rest of the file.
        let swallowed = self.peek() == TokenKind::Eof
            && (self.sink.diagnostics().iter()).any(|diag| diag.code == codes::E0006);
        let repeat = self.too_deep || self.muted || swallowed || self.last_error == Some(self.pos);
        self.last_error = Some(self.pos);
        self.muted = true;
        repeat
    }

    fn error_expected(&mut self, expected: TokenKind) {
        if self.is_cascade() {
            return;
        }
        let found = self.peek();
        let span = self.peek_token().span;
        let message = format!(
            "expected `{}`, found `{}`",
            expected.describe(),
            found.describe()
        );
        let mut diag = Diagnostic::error(codes::E0010, span, message);
        // The case of a name is its kind.
        let name = |kind: TokenKind| {
            matches!(
                kind,
                TokenKind::Ident | TokenKind::TypeIdent | TokenKind::ConstIdent
            )
        };
        if name(expected) && name(found) {
            diag = diag.with_extra("note", CASE_NOTE);
        }
        self.sink.emit(diag);
    }

    pub(crate) fn error_expected_expr(&mut self) {
        if self.is_cascade() {
            return;
        }
        let found = self.peek();
        let span = self.peek_token().span;
        let message = format!("expected an expression, found `{}`", found.describe());
        let mut diag = Diagnostic::error(codes::E0010, span, message);
        // A binary operator that starts a line.
        let line = &self.source[..span.lo as usize];
        let first = line[line.rfind('\n').map_or(0, |at| at + 1)..]
            .trim()
            .is_empty();
        let binary = matches!(
            found,
            TokenKind::Punct(
                Punct::Plus
                    | Punct::Slash
                    | Punct::Percent
                    | Punct::EqEq
                    | Punct::Ne
                    | Punct::Lt
                    | Punct::Gt
                    | Punct::Le
                    | Punct::Ge
                    | Punct::Caret
                    | Punct::Shl
                    | Punct::Shr
            )
        );
        if first && binary {
            diag = diag.with_extra(
                "note",
                "a line ending in an operator continues; one starting with one does not \
                 (only `.`, `&&` and `||` may lead): end the previous line with it",
            );
        }
        self.sink.emit(diag);
    }

    fn error_expected_item(&mut self) {
        if self.is_cascade() {
            return;
        }
        let found = self.peek();
        let span = self.peek_token().span;
        self.sink.error(
            codes::E0010,
            span,
            format!("expected an item, found `{}`", found.describe()),
        );
    }

    /// `W0006`: a Rust spelling accepted and rewritten (SPEC §2.1).
    pub(crate) fn rust_spelling(
        &mut self,
        spelling: &'static str,
        span: Span,
        message: &str,
        fixes: Vec<Fix>,
    ) {
        self.spellings += 1;
        if self.quiet_spelling {
            return;
        }
        let mut diag =
            Diagnostic::warning(codes::W0006, span, message).with_extra("spelling", spelling);
        for fix in fixes {
            diag = diag.with_fix(fix);
        }
        self.sink.emit(diag);
    }

    /// `W0006` `impl_lifetime`: `impl Tr + '_` is `impl Tr`; `cut` is what goes.
    fn impl_lifetime(&mut self, lifetime: Span, cut: Span) {
        self.rust_spelling(
            "impl_lifetime",
            lifetime,
            "an `impl Trait` captures the lifetimes it needs; the bound is not written",
            vec![Fix::delete(cut)],
        );
    }

    /// `W0006` `trailing_return`: a `return e` that ends a body is `e`.
    pub(crate) fn trailing_returns(&mut self, body: &Block) {
        for found in shiba_ast::trailing_returns(body) {
            let lo = found.span.lo as usize;
            let Some(len) = shiba_ast::return_prefix(self.source.get(lo..).unwrap_or("")) else {
                continue;
            };
            let keyword = Span::new(self.file, found.span.lo, found.span.lo + 6);
            let prefix = Span::new(self.file, found.span.lo, found.span.lo + len);
            // A bare operator would continue the line before.
            let first = self.source[..lo].trim_end().ends_with('{');
            let rest = &self.source[lo + len as usize..];
            let operator = rest.starts_with(['-', '*', '&', '[']);
            let fixes = if !first && operator {
                let end = Span::new(self.file, found.span.hi, found.span.hi);
                vec![Fix::replace(prefix, "("), Fix::insert(end, ")")]
            } else {
                vec![Fix::delete(prefix)]
            };
            self.rust_spelling(
                "trailing_return",
                keyword,
                "a body's last value is written without `return`",
                fixes,
            );
        }
    }

    /// The source text `span` covers.
    pub(crate) fn slice(&self, span: Span) -> &'a str {
        let lo = span.lo as usize;
        let hi = span.hi as usize;
        self.source.get(lo..hi).unwrap_or("")
    }

    /// The spaces before the line `lo` sits on.
    pub(crate) fn indent_at(&self, lo: u32) -> String {
        let before = self.source.get(..lo as usize).unwrap_or("");
        let start = before.rfind('\n').map_or(0, |at| at + 1);
        before
            .get(start..)
            .unwrap_or("")
            .chars()
            .take_while(|c| *c == ' ')
            .collect()
    }

    /// `stmt;` — the Rust statement terminator. Eats it and asks for none.
    /// Eats `;` (or a run of them) at a statement's end. True when it
    /// separates two statements on one line, so no newline is expected.
    fn statement_semi(&mut self) -> bool {
        let (separated, semi) = self.eat_semi();
        if let Some(semi) = semi {
            self.semi_spelling(semi, None);
        }
        separated
    }

    /// The `;` as its `W0006`; `tail` is what then needs parentheses.
    fn semi_spelling(&mut self, semi: Semi, tail: Option<Span>) {
        let mut fixes = vec![semi.fix];
        if let Some(tail) = tail {
            let at = |at| Span::new(tail.file, at, at);
            if semi.span.hi == tail.lo {
                fixes[0].text.push('(');
            } else {
                fixes.push(Fix::insert(at(tail.lo), "("));
            }
            fixes.push(Fix::insert(at(tail.hi), ")"));
        }
        self.rust_spelling("semicolon", semi.span, semi.message, fixes);
    }

    /// [`Self::statement_semi`] without its report.
    fn eat_semi(&mut self) -> (bool, Option<Semi>) {
        if !self.at_punct(Punct::Semi) {
            return (false, None);
        }
        let mut span = self.bump().span;
        while self.at_punct(Punct::Semi) {
            span.hi = self.bump().span.hi;
        }
        if self.at(TokenKind::Newline) || self.at_punct(Punct::RBrace) || self.at_eof() {
            let semi = Semi {
                span,
                message: "canonical source has no semicolon",
                fix: Fix::delete(span),
            };
            return (false, Some(semi));
        }
        // `a(); b()`: the `;` becomes a line break at this line's indent.
        let line = self.source[..span.lo as usize]
            .rfind('\n')
            .map_or(0, |i| i + 1);
        let indent: String = self.source[line..]
            .chars()
            .take_while(|c| *c == ' ')
            .collect();
        let whole = Span::new(self.file, span.lo, self.lo());
        let semi = Semi {
            span: whole,
            message: "canonical source has one statement per line",
            fix: Fix::replace(whole, format!("\n{indent}")),
        };
        (true, Some(semi))
    }

    /// Whether Rust would read an operator after `expr`, a statement, as its
    /// continuation: not after a block-like one, nor an assignment.
    fn continuable(&self, expr: &Expr) -> bool {
        let text = self.slice(expr.span);
        match expr.kind {
            ExprKind::Assign(..) => false,
            // A `()` that `fmt` prints as a block.
            ExprKind::Block(_) if text.starts_with("debug_assert") => false,
            _ => !expr.ends_statement(text),
        }
    }

    /// How the tail that starts at token `start` follows `stmts`.
    fn tail_lead(&self, stmts: &[Stmt], tail: &Expr, start: usize) -> TailLead {
        let continuable = match stmts.last().map(|stmt| &stmt.kind) {
            Some(StmtKind::Expr(prev)) => self.continuable(prev),
            Some(StmtKind::Let(pat, _, Some(value))) => {
                !is_let_else(value) && self.unused_by(pat, start)
            }
            _ => false,
        };
        if matches!(tail.kind, ExprKind::Assign(..)) || !continuable {
            return TailLead::Free;
        }
        let operator = (start..self.tokens.len()).find(|&at| {
            !matches!(
                self.tokens[at].kind,
                TokenKind::Punct(Punct::LParen) | TokenKind::Kw(Keyword::Return)
            )
        });
        match operator {
            Some(at) if !self.leads_at(at) => TailLead::Free,
            Some(at) if at == start && !self.after_semi(start) => TailLead::Continues,
            _ => TailLead::Apart,
        }
    }

    /// Whether the token at `at` starts what Rust reads as the line above's rest.
    fn leads_at(&self, at: usize) -> bool {
        let kind = self.tokens[at].kind;
        leads(kind) || (kind == TokenKind::Punct(Punct::LBracket) && self.is_index(at))
    }

    /// Whether the `[` at `at` holds one element, as an index does.
    fn is_index(&self, at: usize) -> bool {
        let mut depth = 0;
        for (i, token) in self.tokens.iter().enumerate().skip(at) {
            match token.kind {
                TokenKind::Punct(Punct::LBracket | Punct::LParen | Punct::LBrace) => depth += 1,
                TokenKind::Punct(Punct::RBracket | Punct::RParen | Punct::RBrace) => {
                    depth -= 1;
                    if depth == 0 {
                        return i > at + 1;
                    }
                }
                TokenKind::Punct(Punct::Semi) if depth == 1 => return false,
                // `fmt` drops the comma of `[e,]`.
                TokenKind::Punct(Punct::Comma) if depth == 1 => {
                    let last = (self.tokens[i + 1..].iter())
                        .find(|token| token.kind != TokenKind::Newline)
                        .is_some_and(|token| token.kind == TokenKind::Punct(Punct::RBracket));
                    if !last {
                        return false;
                    }
                }
                TokenKind::Eof => return false,
                _ => {}
            }
        }
        false
    }

    fn after_semi(&self, start: usize) -> bool {
        (self.tokens[..start].iter().rev())
            .find(|token| token.kind != TokenKind::Newline)
            .is_some_and(|token| token.kind == TokenKind::Punct(Punct::Semi))
    }

    /// `pat` binds a name, and the tokens from `start` to here use none.
    fn unused_by(&self, pat: &Pattern, start: usize) -> bool {
        let names = self.pattern_bindings(pat);
        let named = |text: &str, name: &str| {
            text.split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|word| word == name)
        };
        let mut names = names.iter().map(|(_, name)| name.name.as_str()).peekable();
        names.peek().is_some()
            && names.all(|name| {
                let mut used = (self.tokens[start..self.pos].iter())
                    .map(|token| self.slice(token.span))
                    .filter(|text| named(text, name));
                !name.starts_with('_') && used.next().is_none()
            })
    }

    /// `E0313` where the line above is lost whatever its type: a tail
    /// after a jump or a `let`, and a lone `[e]`, which nothing can use.
    fn lost_line(&self, stmts: &[Stmt], expr: &Expr, start: usize, last: bool) -> bool {
        let Some(prev) = stmts.last() else {
            return false;
        };
        if self.after_semi(start) || !self.leads_at(start) {
            return false;
        }
        let jump = matches!(&prev.kind, StmtKind::Expr(prev) if self.ends_in_jump(prev));
        let bound = matches!(prev.kind, StmtKind::Let(..));
        let lone = !last
            && matches!(expr.kind, ExprKind::Array(_))
            && match &prev.kind {
                StmtKind::Expr(prev) => {
                    matches!(prev.kind, ExprKind::Assign(..)) || self.continuable(prev)
                }
                StmtKind::Let(_, _, Some(value)) => !is_let_else(value),
                _ => false,
            };
        let tail = last && self.tail_lead(stmts, expr, start) == TailLead::Continues;
        lone || (tail && (jump || bound))
    }

    /// Whether `expr` ends in a `return` or `break`, whose value Rust reads on.
    fn ends_in_jump(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Return(_) | ExprKind::Break(..) => true,
            ExprKind::Binary(_, _, right) => {
                !self.slice(expr.span).ends_with(')') && self.ends_in_jump(right)
            }
            _ => false,
        }
    }

    /// Whether the next token is a `&&` or `||` that starts the line after
    /// the block-like `expr`.
    pub(crate) fn at_line_after_block(&self, expr: &Expr) -> bool {
        (self.at_punct(Punct::AndAnd) || self.at_punct(Punct::OrOr))
            && expr.ends_statement(self.slice(expr.span))
            && self
                .slice(Span::new(self.file, expr.span.hi, self.lo()))
                .contains('\n')
    }

    fn expect(&mut self, kind: TokenKind) -> Option<Token> {
        if self.at(kind) {
            Some(self.bump())
        } else {
            self.error_expected(kind);
            None
        }
    }

    /// Skip to the next token that can start an item, or to an unmatched
    /// closing brace, which the caller's block loop consumes.
    fn recover_to(&mut self, starts: &[Keyword]) {
        let mut depth = 0u32;
        loop {
            match self.peek() {
                TokenKind::Eof => return,
                TokenKind::Punct(Punct::LBrace | Punct::LParen | Punct::LBracket) => {
                    depth += 1;
                    self.bump();
                }
                TokenKind::Punct(Punct::RBrace | Punct::RParen | Punct::RBracket) => {
                    if depth == 0 {
                        return;
                    }
                    depth -= 1;
                    self.bump();
                }
                TokenKind::Kw(keyword) if depth == 0 && starts.contains(&keyword) => return,
                _ => {
                    self.bump();
                }
            }
        }
    }

    /// [`Self::recover_to`] an item, which `mod` (no keyword) also starts.
    fn recover_to_item(&mut self) {
        loop {
            self.recover_to(ITEM_START);
            if !self.at(TokenKind::Ident) || self.at_mod() {
                return;
            }
            self.bump();
        }
    }

    /// Skip the rest of a statement that failed to parse: to the end of its
    /// last line, or to the brace that closes its block.
    fn recover_stmt(&mut self) {
        let mut depth = 0u32;
        loop {
            match self.peek() {
                TokenKind::Eof => return,
                TokenKind::Punct(Punct::LBrace | Punct::LParen | Punct::LBracket) => depth += 1,
                TokenKind::Punct(Punct::RBrace) if depth == 0 => return,
                TokenKind::Punct(Punct::RBrace | Punct::RParen | Punct::RBracket) => {
                    depth = depth.saturating_sub(1);
                }
                TokenKind::Newline if depth == 0 => {
                    self.bump();
                    return;
                }
                _ => {}
            }
            self.bump();
        }
    }

    /// `mod name`: `mod` is contextual, so a value may be called `mod`.
    fn at_mod(&self) -> bool {
        self.at_contextual("mod") && self.peek_n(1) == TokenKind::Ident
    }

    // ---- names ------------------------------------------------------------

    fn expect_ident_kind(&mut self, kind: TokenKind) -> Option<Ident> {
        if self.at(kind) {
            let token = self.bump();
            Some(Ident::new(token_text(self.source, &token), token.span))
        } else {
            self.error_expected(kind);
            None
        }
    }

    fn expect_ident(&mut self) -> Option<Ident> {
        self.expect_ident_kind(TokenKind::Ident)
    }

    /// A parameter's name: an identifier, or `_` for one never used.
    pub(crate) fn expect_param_name(&mut self) -> Option<Ident> {
        if self.at_punct(Punct::Underscore) {
            let token = self.bump();
            return Some(Ident::new("_", token.span));
        }
        // A parameter is a name, not a pattern.
        if (self.at_punct(Punct::LParen) || self.at_punct(Punct::LBracket)) && !self.is_cascade() {
            let message = format!("expected `identifier`, found `{}`", self.peek().describe());
            let diag = Diagnostic::error(codes::E0010, self.peek_token().span, message).with_extra(
                "note",
                "a parameter is a name, not a pattern: take `p: (A, B)` and write \
                 `let (a, b) = p` in the body",
            );
            self.sink.emit(diag);
            return None;
        }
        self.expect_ident()
    }

    /// An all-caps name (`RGB`) declares a type too.
    fn expect_type_ident(&mut self) -> Option<Ident> {
        if self.at(TokenKind::ConstIdent) {
            let token = self.bump();
            return Some(Ident::new(token_text(self.source, &token), token.span));
        }
        self.expect_ident_kind(TokenKind::TypeIdent)
    }

    /// An item's type name; a lowercase one is recorded as failed.
    fn expect_item_type_ident(&mut self) -> Option<Ident> {
        if self.at(TokenKind::Ident) {
            let token = self.peek_token();
            let ident = Ident::new(token_text(self.source, token), token.span);
            let inline = self.mod_stack.clone();
            self.failed_items.push(FailedItem {
                name: ident,
                inline,
            });
        }
        self.expect_type_ident()
    }

    /// A single capital (`N`) lexes as a `TypeIdent`; where a constant is
    /// declared it is a constant name.
    fn expect_const_ident(&mut self) -> Option<Ident> {
        let span = self.peek_token().span;
        if self.at(TokenKind::TypeIdent) && span.hi - span.lo == 1 {
            let token = self.bump();
            return Some(Ident::new(token_text(self.source, &token), token.span));
        }
        self.expect_ident_kind(TokenKind::ConstIdent)
    }

    /// The grammar's `ident_or_type`: any identifier namespace, plus `Self`.
    fn expect_any_ident(&mut self) -> Option<Ident> {
        match self.peek() {
            TokenKind::Ident | TokenKind::TypeIdent | TokenKind::ConstIdent => {
                let token = self.bump();
                Some(Ident::new(token_text(self.source, &token), token.span))
            }
            TokenKind::Kw(Keyword::SelfTy) => {
                let token = self.bump();
                Some(Ident::new("Self", token.span))
            }
            _ => {
                self.error_expected(TokenKind::Ident);
                None
            }
        }
    }

    fn take_doc(&mut self) -> Option<String> {
        self.docs.remove(&self.pos).map(|(text, _)| text)
    }

    /// Rust's `,` between fields, variants or match arms. Eats it.
    pub(crate) fn comma_separator(&mut self, spelling: &'static str, what: &str) {
        let span = self.bump().span;
        let message = format!("canonical source separates {what} with newlines");
        if self.at(TokenKind::Newline) || self.at_punct(Punct::RBrace) || self.at_eof() {
            self.rust_spelling(spelling, span, &message, vec![Fix::delete(span)]);
            return;
        }
        // `a: i64, b: i64`: the `,` becomes a line break; fmt reindents.
        // Only the comma: a span to the next token would delete every comment
        // between two match arms.
        self.rust_spelling(spelling, span, &message, vec![Fix::replace(span, "\n")]);
    }

    fn at_item_start(&self) -> bool {
        match self.peek() {
            TokenKind::Kw(Keyword::Unsafe) => matches!(
                self.peek_n(1),
                TokenKind::Kw(Keyword::Fn | Keyword::Trait | Keyword::Impl)
            ),
            // `fn(` starts a closure: an item `fn` has a name.
            TokenKind::Kw(Keyword::Fn) => self.peek_n(1) != TokenKind::Punct(Punct::LParen),
            TokenKind::Kw(keyword) => matches!(
                keyword,
                Keyword::Struct
                    | Keyword::Enum
                    | Keyword::Trait
                    | Keyword::Impl
                    | Keyword::Const
                    | Keyword::Static
                    | Keyword::Type
                    | Keyword::Use
                    | Keyword::Import
                    | Keyword::Extern
                    | Keyword::Pub
            ),
            TokenKind::Ident => self.at_mod(),
            _ => false,
        }
    }

    // ---- items ------------------------------------------------------------

    fn parse_item(&mut self) -> Option<Item> {
        let lo = self.lo();
        let doc = self.take_doc();
        let attrs = self.parse_attrs();
        let mut vis = self.parse_vis();
        let head = self.lo();

        let mut is_unsafe = false;
        if self.at_kw(Keyword::Unsafe) {
            self.bump();
            is_unsafe = true;
        }

        // `async fn f()` is `fn f()`. The language has no async, so the
        // keyword is dropped and the body parses as an ordinary one.
        if self.at_contextual("async") && self.peek_n(1) == TokenKind::Kw(Keyword::Fn) {
            let span = self.bump().span;
            self.sink.emit(
                Diagnostic::error(
                    codes::E0755,
                    span,
                    "shibalang has no async: an `async fn` is a blocking fn of the same name",
                )
                .with_fix(Fix::delete(span)),
            );
        }

        let mut abi = None;
        if self.at_kw(Keyword::Extern) {
            self.bump();
            if self.at(TokenKind::Str) {
                let token = self.bump();
                abi = Some(decode_str(self.source, &token));
            } else {
                self.error_expected(TokenKind::Str);
            }
            if self.at_punct(Punct::LBrace) {
                let abi = abi.as_deref().unwrap_or_default();
                let items = self.parse_extern_items(abi, head, &mut vis)?;
                return Some(Item {
                    id: self.ids.next_id(),
                    span: self.span_from(lo),
                    doc,
                    attrs,
                    vis,
                    kind: ItemKind::Extern(ExternBlock {
                        abi: abi.to_string(),
                        items,
                        span: self.span_from(lo),
                    }),
                });
            }
        }

        let kind = match self.peek() {
            TokenKind::Kw(Keyword::Fn) => ItemKind::Fn(self.parse_fn_body(is_unsafe, abi)?),
            TokenKind::Kw(Keyword::Const) if self.peek_n(1) == TokenKind::Kw(Keyword::Fn) => {
                ItemKind::Fn(self.parse_const_fn(is_unsafe)?)
            }
            TokenKind::Kw(Keyword::Struct) => ItemKind::Struct(self.parse_struct()?),
            TokenKind::Kw(Keyword::Enum) => ItemKind::Enum(self.parse_enum()?),
            TokenKind::Kw(Keyword::Trait) => ItemKind::Trait(self.parse_trait(is_unsafe)?),
            TokenKind::Kw(Keyword::Impl) => ItemKind::Impl(self.parse_impl(is_unsafe)?),
            TokenKind::Kw(Keyword::Const) => ItemKind::Const(self.parse_const()?),
            TokenKind::Kw(Keyword::Static) => ItemKind::Static(self.parse_static(true)?),
            TokenKind::Kw(Keyword::Type) => ItemKind::TypeAlias(self.parse_type_alias()?),
            TokenKind::Kw(Keyword::Use) => {
                let prefix = self.slice(self.span_from(lo)).to_string();
                ItemKind::Use(self.parse_use(&prefix)?)
            }
            TokenKind::Kw(Keyword::Import) => ItemKind::Import(self.parse_import()?),
            TokenKind::Ident if self.at_mod() => {
                let Some(decl) = self.parse_mod(lo)? else {
                    self.skipped = true;
                    return None;
                };
                ItemKind::Mod(decl)
            }
            _ => {
                self.error_expected_item();
                return None;
            }
        };
        let item = Item {
            id: self.ids.next_id(),
            span: self.span_from(lo),
            doc,
            attrs,
            vis,
            kind,
        };
        // `use a::b;`, `struct S;`, `const X: i32 = 1;`.
        self.statement_semi();
        Some(item)
    }

    /// `mod name { … }`. Rust's `mod name;` declares a file that is a module
    /// already, so it is a spelling of nothing: `Some(None)`.
    fn parse_mod(&mut self, item_lo: u32) -> Option<Option<ModDecl>> {
        let lo = self.lo();
        self.bump();
        let name = self.expect_ident()?;
        if self.at_punct(Punct::Semi) || self.at(TokenKind::Newline) || self.at_eof() {
            self.eat_punct(Punct::Semi);
            let whole = self.span_from(item_lo);
            self.rust_spelling(
                "mod_declaration",
                whole,
                "a file is a module already; nothing declares it",
                vec![Fix::delete(whole)],
            );
            return Some(None);
        }
        self.expect(LBRACE)?;
        self.mod_stack.push(name.name);
        let mut items = Vec::new();
        loop {
            self.skip_newlines();
            if self.at_punct(Punct::RBrace) || self.at_eof() {
                break;
            }
            self.parse_item_into(&mut items);
        }
        self.mod_stack.pop();
        self.expect(RBRACE);
        Some(Some(ModDecl {
            name,
            items,
            span: self.span_from(lo),
        }))
    }

    fn parse_attrs(&mut self) -> Vec<Attr> {
        self.attrs_of(false)
    }

    /// `#![…]` at the top of a file: Rust's lint levels are read and
    /// ignored, as `#[allow(…)]` is; `windows_subsystem` is returned, with
    /// the `cfg_attr` around it; anything else is `E0501`.
    fn inner_attrs(&mut self, top: bool) -> Vec<Attr> {
        let lint = |name: &str| matches!(name, "allow" | "warn" | "deny" | "forbid" | "expect");
        let mut kept = Vec::new();
        for attr in self.attrs_of(true) {
            let name = attr.name.name.as_str();
            let subsystem = |arg: &&AttrArg| arg.name.name.as_str() == "windows_subsystem";
            // What a `cfg_attr` sets follows its predicate.
            let set = attr.args.get(1..).unwrap_or_default();
            let message = if !top {
                format!("`#![{name}]` applies to the whole file: write it above the first item")
            } else if lint(name) {
                continue;
            } else if name == "windows_subsystem"
                || name == "cfg_attr"
                    && !set.is_empty()
                    && (set.iter()).all(|arg| subsystem(&arg) || lint(arg.name.name.as_str()))
            {
                let found: Vec<&AttrArg> = attr.args.iter().filter(subsystem).collect();
                let known = found.iter().all(|arg| {
                    matches!(&arg.value, Some(Lit::Str(value) | Lit::RawStr(value)) if value == "windows" || value == "console")
                });
                if known && (name == "cfg_attr" || !found.is_empty()) {
                    if !found.is_empty() {
                        kept.push(attr);
                    }
                    continue;
                }
                String::from("`windows_subsystem` is `\"windows\"` or `\"console\"`")
            } else {
                format!(
                    "`#![{name}]` is not an attribute the compiler knows; a file-level \
                     attribute may only set a lint level (`#![allow(…)]`) or `windows_subsystem`"
                )
            };
            self.sink
                .emit(Diagnostic::error(codes::E0501, attr.span, message));
        }
        kept
    }

    /// The outer (`#[…]`) or inner (`#![…]`) attributes here.
    fn attrs_of(&mut self, inner: bool) -> Vec<Attr> {
        let mut attrs = Vec::new();
        while self.at_punct(Punct::Hash)
            && (self.peek_n(1) == TokenKind::Punct(Punct::Not)) == inner
        {
            let lo = self.lo();
            self.bump();
            if inner {
                self.bump();
            }
            if self.expect(TokenKind::Punct(Punct::LBracket)).is_none() {
                break;
            }
            let Some(name) = self.expect_any_ident() else {
                self.recover_to(&[]);
                self.eat_punct(Punct::RBracket);
                continue;
            };
            // `#[tokio::main]` / `#[tokio::test]` — an async runtime's
            // attributes; the language has no async and no runtime.
            let mut attr_path = name.name.to_string();
            while self.at_punct(Punct::ColonColon) {
                self.bump();
                if let Some(next) = self.expect_any_ident() {
                    attr_path = format!("{}::{}", attr_path, next.name.as_str());
                }
            }
            let args = if self.at_punct(Punct::LParen) {
                self.bump();
                let args = self.parse_attr_args();
                self.expect(RPAREN);
                args
            } else if self.eat_punct(Punct::Eq) {
                // `#[ignore = "why"]`: the value as an argument of the same name.
                let value = self.parse_lit();
                vec![AttrArg {
                    name: name.clone(),
                    value,
                    nested: Vec::new(),
                    span: self.span_from(lo),
                }]
            } else {
                Vec::new()
            };
            self.expect(TokenKind::Punct(Punct::RBracket));
            let whole = self.span_from(lo);
            if attr_path == "tokio::main" || attr_path == "tokio::test" {
                // `#[tokio::test]` is `#[test]`; `#[tokio::main]` goes: `main`
                // is already the entry point.
                let (message, fixes) = if attr_path == "tokio::test" {
                    (
                        "shibalang has no async: a `#[tokio::test]` is `#[test]`",
                        vec![Fix::replace(whole, "#[test]")],
                    )
                } else {
                    (
                        "shibalang has no async: a `#[tokio::main]` is deleted, since `main` is the entry point",
                        vec![Fix::delete(whole)],
                    )
                };
                self.sink.emit(
                    Diagnostic::error(codes::E0755, whole, message).with_fix(fixes[0].clone()),
                );
            }
            attrs.push(Attr {
                name,
                args,
                span: whole,
            });
            // Attributes sit on their own lines, above the item.
            self.skip_newlines();
        }
        attrs
    }

    /// The arguments of an attribute, which may nest: `all(unix, not(test))`.
    fn parse_attr_args(&mut self) -> Vec<AttrArg> {
        let mut args = Vec::new();
        loop {
            if self.at_punct(Punct::RParen) || self.at_eof() {
                break;
            }
            let arg_lo = self.lo();
            let Some(mut arg_name) = self.expect_any_ident() else {
                break;
            };
            // A tool lint: `clippy::needless_return`.
            while self.at_punct(Punct::ColonColon) {
                self.bump();
                let Some(next) = self.expect_any_ident() else {
                    break;
                };
                let text = format!("{}::{}", arg_name.name.as_str(), next.name.as_str());
                arg_name = Ident::new(&text, self.span_from(arg_lo));
            }
            let mut value = None;
            let mut nested = Vec::new();
            if self.eat_punct(Punct::Eq) {
                value = self.parse_lit();
            } else if self.at_punct(Punct::LParen) {
                self.bump();
                nested = self.parse_attr_args();
                self.expect(RPAREN);
            }
            args.push(AttrArg {
                name: arg_name,
                value,
                nested,
                span: self.span_from(arg_lo),
            });
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        args
    }

    fn parse_vis(&mut self) -> Vis {
        if !self.at_kw(Keyword::Pub) {
            return Vis::Private;
        }
        self.bump();
        if self.eat_punct(Punct::LParen) {
            if self.at_contextual("package") {
                self.bump();
            } else if self.at_contextual("crate") || self.at_contextual("super") {
                // Rust's `pub(crate)`; `pub(super)` has no narrower form here.
                let span = self.bump().span;
                self.rust_spelling(
                    "pub_crate",
                    span,
                    "visibility within the package is `pub(package)`",
                    vec![Fix::replace(span, "package")],
                );
            } else {
                self.error_expected(TokenKind::Ident);
            }
            self.expect(RPAREN);
            Vis::Package
        } else {
            Vis::Public
        }
    }

    /// Take the `unsafe` of a method, which only a `fn` may follow.
    fn eat_unsafe_fn(&mut self) -> bool {
        let next = self.peek_n(1);
        let method = next == TokenKind::Kw(Keyword::Fn)
            || (next == TokenKind::Kw(Keyword::Const)
                && self.peek_n(2) == TokenKind::Kw(Keyword::Fn));
        if method && self.at_kw(Keyword::Unsafe) {
            self.bump();
            return true;
        }
        false
    }

    /// A function outside a trait or `extern` block, which needs a body.
    fn parse_fn_body(&mut self, is_unsafe: bool, abi: Option<String>) -> Option<FnDecl> {
        let decl = self.parse_fn(is_unsafe, abi)?;
        if decl.body.is_none() {
            self.error_expected(TokenKind::Punct(Punct::LBrace));
        }
        Some(decl)
    }

    /// `const fn ...`, with a body.
    fn parse_const_fn(&mut self, is_unsafe: bool) -> Option<FnDecl> {
        self.bump();
        let mut decl = self.parse_fn_body(is_unsafe, None)?;
        decl.is_const = true;
        Some(decl)
    }

    fn parse_fn(&mut self, is_unsafe: bool, abi: Option<String>) -> Option<FnDecl> {
        let lo = self.lo();
        self.bump();
        let name = self.expect_ident()?;
        let mut generics = self.parse_generics();
        let params = self.parse_params();
        let ref_params = std::mem::take(&mut self.ref_params);
        let params_end = self.prev_hi();
        let mut ret = if self.eat_punct(Punct::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        // Rust's `fn fmt(&self, f: &mut Formatter) -> fmt::Result`.
        // A helper that `fmt` hands its formatter to is written the same way.
        let formatter = formatter_param(&params);
        let mut fmt_result = None;
        if let (Some(ty), Some(_)) = (&ret, formatter) {
            if is_fmt_result(ty)
                && (name.name.as_str() == "fmt" || names_fmt(ty) && !self.body_names_err())
            {
                fmt_result = Some(Span::new(self.file, params_end, ty.span.hi));
                ret = None;
            }
        }
        let had_where = self.at_kw_after_newlines(Keyword::Where);
        let sig_end = self.prev_hi();
        let mut where_ = self.parse_where();
        generics.outlives.append(&mut self.where_outlives);
        self.flush_inline_bounds(&mut where_, had_where, sig_end);
        self.header_brace();
        let body = if self.at_punct(Punct::LBrace) {
            let saved = (
                std::mem::replace(&mut self.fmt_param, formatter),
                std::mem::replace(&mut self.fmt_result, fmt_result.is_some()),
                std::mem::take(&mut self.fmt_fixes),
            );
            let body = self.parse_block();
            let mut fixes = std::mem::replace(&mut self.fmt_fixes, saved.2);
            (self.fmt_param, self.fmt_result) = (saved.0, saved.1);
            if let Some(span) = fmt_result {
                // The return type, each `?` and each `Ok(())` go together.
                fixes.insert(0, Fix::delete(span));
                self.rust_spelling(
                    "fmt_result",
                    span,
                    "a `fmt` function returns nothing: writing to a `Formatter` cannot fail, so its `?` and `Ok(())` go too",
                    fixes,
                );
            }
            let mut body = body?;
            self.trailing_returns(&body);
            self.bind_ref_params(&ref_params, Some(&mut body));
            Some(body)
        } else {
            self.bind_ref_params(&ref_params, None);
            None
        };
        Some(FnDecl {
            name,
            generics,
            params,
            ret,
            where_,
            body,
            is_unsafe,
            is_const: false,
            abi,
            span: self.span_from(lo),
        })
    }

    /// Whether the body ahead makes or looks at an error itself, by `Err`: such
    /// a function has a result to give.
    fn body_names_err(&self) -> bool {
        let mut depth = 0usize;
        for token in &self.tokens[self.pos..] {
            match token.kind {
                TokenKind::Punct(Punct::LBrace) => depth += 1,
                TokenKind::Punct(Punct::RBrace) if depth <= 1 => return false,
                TokenKind::Punct(Punct::RBrace) => depth -= 1,
                TokenKind::TypeIdent if token_text(self.source, token) == "Err" => return true,
                _ => {}
            }
        }
        false
    }

    fn parse_struct(&mut self) -> Option<StructDecl> {
        let lo = self.lo();
        self.bump();
        let name = self.expect_item_type_ident()?;
        let mut generics = self.parse_generics();
        // A tuple struct's `where` follows its fields.
        let tuple = self.at_punct(Punct::LParen);
        let mut where_ = if tuple {
            Vec::new()
        } else {
            self.item_where(&mut generics)
        };
        self.header_brace();
        let kind = if self.at_punct(Punct::LBrace) {
            self.bump();
            let mut fields = Vec::new();
            loop {
                self.skip_newlines();
                if self.at_punct(Punct::RBrace) || self.at_eof() {
                    break;
                }
                if self.at_punct(Punct::Comma) {
                    self.comma_separator("field_comma", "fields");
                    continue;
                }
                let start = self.pos;
                if let Some(field) = self.parse_field() {
                    fields.push(field);
                } else {
                    self.recover_to(&[]);
                    if self.pos == start {
                        self.bump();
                    }
                }
            }
            self.expect(RBRACE);
            StructKind::Named(fields)
        } else if self.at_punct(Punct::LParen) {
            self.bump();
            let mut fields = Vec::new();
            loop {
                if self.at_punct(Punct::RParen) || self.at_eof() {
                    break;
                }
                let vis = self.parse_vis();
                let Some(ty) = self.parse_type() else { break };
                let name = Ident::new(&fields.len().to_string(), ty.span);
                fields.push(Field {
                    doc: None,
                    attrs: Vec::new(),
                    vis,
                    name,
                    ty,
                    span: self.span_from(lo),
                });
                if !self.eat_punct(Punct::Comma) {
                    break;
                }
            }
            self.expect(RPAREN);
            where_ = self.item_where(&mut generics);
            StructKind::Tuple(fields)
        } else {
            StructKind::Unit
        };
        Some(StructDecl {
            name,
            generics,
            kind,
            where_,
            span: self.span_from(lo),
        })
    }

    fn parse_field(&mut self) -> Option<Field> {
        let lo = self.lo();
        let doc = self.take_doc();
        let attrs = self.parse_attrs();
        let vis = self.parse_vis();
        let name = self.expect_ident()?;
        self.expect(COLON)?;
        let ty = self.parse_type()?;
        Some(Field {
            doc,
            attrs,
            vis,
            name,
            ty,
            span: self.span_from(lo),
        })
    }

    fn parse_enum(&mut self) -> Option<EnumDecl> {
        let lo = self.lo();
        self.bump();
        let name = self.expect_item_type_ident()?;
        let mut generics = self.parse_generics();
        let where_ = self.item_where(&mut generics);
        self.header_brace();
        self.expect(LBRACE)?;
        let mut variants = Vec::new();
        loop {
            self.skip_newlines();
            if self.at_punct(Punct::RBrace) || self.at_eof() {
                break;
            }
            let start = self.pos;
            let variant_lo = self.lo();
            let variant_doc = self.take_doc();
            let variant_attrs = self.parse_attrs();
            if self.at_punct(Punct::Comma) {
                self.comma_separator("variant_comma", "variants");
                continue;
            }
            let Some(variant_name) = self.expect_type_ident() else {
                self.recover_to(&[]);
                if self.pos == start {
                    self.bump();
                }
                continue;
            };
            let kind = if self.at_punct(Punct::LParen) {
                self.bump();
                let mut types = Vec::new();
                loop {
                    if self.at_punct(Punct::RParen) || self.at_eof() {
                        break;
                    }
                    let Some(ty) = self.parse_type() else { break };
                    types.push(ty);
                    if !self.eat_punct(Punct::Comma) {
                        break;
                    }
                }
                self.expect(RPAREN);
                VariantKind::Tuple(types)
            } else if self.at_punct(Punct::LBrace) {
                self.bump();
                let mut fields = Vec::new();
                loop {
                    self.skip_newlines();
                    if self.at_punct(Punct::RBrace) || self.at_eof() {
                        break;
                    }
                    if self.at_punct(Punct::Comma) {
                        self.comma_separator("field_comma", "fields");
                        continue;
                    }
                    let field_start = self.pos;
                    if let Some(field) = self.parse_field() {
                        fields.push(field);
                    } else {
                        self.recover_to(&[]);
                        if self.pos == field_start {
                            self.bump();
                        }
                    }
                }
                self.expect(RBRACE);
                VariantKind::Struct(fields)
            } else {
                VariantKind::Unit
            };
            let discr = if self.eat_punct(Punct::Eq) {
                self.parse_expr()
            } else {
                None
            };
            variants.push(Variant {
                doc: variant_doc,
                attrs: variant_attrs,
                name: variant_name,
                kind,
                discr,
                span: self.span_from(variant_lo),
            });
        }
        self.expect(RBRACE);
        Some(EnumDecl {
            name,
            generics,
            variants,
            where_,
            span: self.span_from(lo),
        })
    }

    fn parse_trait(&mut self, is_unsafe: bool) -> Option<TraitDecl> {
        let lo = self.lo();
        self.bump();
        let name = self.expect_item_type_ident()?;
        let mut generics = self.parse_generics();
        self.flush_inline_errors();
        let (supertraits, supertrait_lifetimes) = if self.eat_punct(Punct::Colon) {
            let bound_lo = self.lo();
            let (traits, lifetimes, unsized_) = self.parse_bound_list_unsized();
            if unsized_ {
                // Traits are not implicitly `Sized`, so a
                // relaxed bound in supertrait position relaxes nothing
                // (rustc: "relaxed bounds are not permitted in supertrait
                // bounds").
                self.sink.error(
                    codes::E0007,
                    self.span_from(bound_lo),
                    "relaxed bounds are not permitted in supertrait bounds: traits are not implicitly bounded by `Sized`, so there is nothing to relax",
                );
            }
            (traits, lifetimes)
        } else {
            (Vec::new(), Vec::new())
        };
        let where_ = self.parse_where();
        for bound in &where_ {
            if bound.self_ty && bound.unsized_ {
                // `trait Tr where Self: ?Sized` is
                // rejected — relaxed bounds are only allowed on type
                // parameters defined on the closest item, and a trait's
                // `Self` is not one.
                self.sink.error(
                    codes::E0007,
                    bound.span,
                    "this relaxed bound is not permitted here: in this context, relaxed bounds are only allowed on type parameters defined on the closest item",
                );
            }
        }
        generics.outlives.append(&mut self.where_outlives);
        self.header_brace();
        self.expect(LBRACE)?;
        let mut members = Vec::new();
        loop {
            self.skip_newlines();
            if self.at_punct(Punct::RBrace) || self.at_eof() {
                break;
            }
            let start = self.pos;
            let member_lo = self.lo();
            let doc = self.take_doc();
            let attrs = self.parse_attrs();
            let vis = self.parse_vis();
            let is_unsafe = self.eat_unsafe_fn();
            let kind = match self.peek() {
                TokenKind::Kw(Keyword::Fn) => self.parse_fn(is_unsafe, None).map(ItemKind::Fn),
                TokenKind::Kw(Keyword::Type) => self.parse_type_alias().map(ItemKind::TypeAlias),
                TokenKind::Kw(Keyword::Const) => self.parse_const().map(ItemKind::Const),
                _ => {
                    self.error_expected(TokenKind::Kw(Keyword::Fn));
                    None
                }
            };
            if let Some(kind) = kind {
                members.push(Item {
                    id: self.ids.next_id(),
                    span: self.span_from(member_lo),
                    doc,
                    attrs,
                    vis,
                    kind,
                });
                // `fn area(&self) -> f64;`.
                self.statement_semi();
            } else {
                self.recover_to(&[Keyword::Fn, Keyword::Type, Keyword::Const]);
                if self.pos == start {
                    self.bump();
                }
            }
        }
        self.expect(RBRACE);
        Some(TraitDecl {
            name,
            generics,
            supertraits,
            supertrait_lifetimes,
            where_,
            members,
            is_unsafe,
            span: self.span_from(lo),
        })
    }

    fn parse_impl(&mut self, is_unsafe: bool) -> Option<ImplDecl> {
        let lo = self.lo();
        self.bump();
        let mut generics = self.parse_generics();
        let first = self.parse_type()?;
        let (trait_, self_ty) = if self.eat_kw(Keyword::For) {
            let tr = self.type_to_trait_ref(first)?;
            let ty = self.parse_type()?;
            (Some(tr), ty)
        } else {
            (None, first)
        };
        let had_where = self.at_kw_after_newlines(Keyword::Where);
        let sig_end = self.prev_hi();
        let mut where_ = self.parse_where();
        generics.outlives.append(&mut self.where_outlives);
        self.flush_inline_bounds(&mut where_, had_where, sig_end);
        self.header_brace();
        self.expect(LBRACE)?;
        let mut members = Vec::new();
        loop {
            self.skip_newlines();
            if self.at_punct(Punct::RBrace) || self.at_eof() {
                break;
            }
            let start = self.pos;
            let member_lo = self.lo();
            let doc = self.take_doc();
            let attrs = self.parse_attrs();
            let vis = self.parse_vis();
            let is_unsafe = self.eat_unsafe_fn();
            let kind = match self.peek() {
                TokenKind::Kw(Keyword::Fn) => self.parse_fn_body(is_unsafe, None).map(ItemKind::Fn),
                TokenKind::Kw(Keyword::Const) if self.peek_n(1) == TokenKind::Kw(Keyword::Fn) => {
                    self.parse_const_fn(is_unsafe).map(ItemKind::Fn)
                }
                TokenKind::Kw(Keyword::Type) => self.parse_type_alias().map(ItemKind::TypeAlias),
                TokenKind::Kw(Keyword::Const) => self.parse_const().map(ItemKind::Const),
                _ => {
                    self.error_expected(TokenKind::Kw(Keyword::Fn));
                    None
                }
            };
            if let Some(kind) = kind {
                members.push(Item {
                    id: self.ids.next_id(),
                    span: self.span_from(member_lo),
                    doc,
                    attrs,
                    vis,
                    kind,
                });
                // `fn area(&self) -> f64;`.
                self.statement_semi();
            } else {
                self.recover_to(&[Keyword::Fn, Keyword::Type, Keyword::Const]);
                if self.pos == start {
                    self.bump();
                }
            }
        }
        self.expect(RBRACE);
        Some(ImplDecl {
            generics,
            trait_,
            self_ty,
            where_,
            members,
            is_unsafe,
            span: self.span_from(lo),
        })
    }

    fn type_to_trait_ref(&mut self, ty: Type) -> Option<TraitRef> {
        let Type { span, kind, .. } = ty;
        if let TypeKind::Path(path, args) = kind {
            Some(TraitRef {
                path,
                args,
                bindings: Vec::new(),
                span,
                paren: false,
            })
        } else {
            self.sink
                .error(codes::E0010, span, "expected a trait name before `for`");
            None
        }
    }

    fn parse_const(&mut self) -> Option<ConstDecl> {
        let lo = self.lo();
        self.bump();
        let name = self.expect_const_ident()?;
        self.expect(COLON)?;
        let ty = self.parse_type()?;
        let value = if self.eat_punct(Punct::Eq) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Some(ConstDecl {
            name,
            ty,
            value,
            span: self.span_from(lo),
        })
    }

    fn parse_static(&mut self, require_value: bool) -> Option<StaticDecl> {
        let lo = self.lo();
        self.bump();
        let is_mut = self.eat_kw(Keyword::Mut);
        let name = self.expect_any_ident()?;
        self.expect(COLON)?;
        let ty = self.parse_type()?;
        let value = if self.eat_punct(Punct::Eq) {
            Some(self.parse_expr()?)
        } else {
            if require_value {
                self.expect(EQ);
            }
            None
        };
        Some(StaticDecl {
            name,
            ty,
            value,
            is_mut,
            span: self.span_from(lo),
        })
    }

    fn parse_type_alias(&mut self) -> Option<TypeAlias> {
        let lo = self.lo();
        self.bump();
        let name = self.expect_item_type_ident()?;
        let generics = self.parse_generics();
        self.flush_inline_errors();
        let (bounds, lifetimes, unsized_) = if self.eat_punct(Punct::Colon) {
            self.parse_bound_list_unsized()
        } else {
            (Vec::new(), Vec::new(), false)
        };
        let ty = if self.eat_punct(Punct::Eq) {
            Some(self.parse_type()?)
        } else {
            None
        };
        Some(TypeAlias {
            name,
            generics,
            bounds,
            lifetimes,
            unsized_,
            ty,
            span: self.span_from(lo),
        })
    }

    /// `import c "header.h" [as name] [{ link = "zlib" }]`.
    fn parse_import(&mut self) -> Option<ImportDecl> {
        let lo = self.lo();
        self.bump();
        let lang_ident = self.expect_any_ident()?;
        let lang = match lang_ident.name.as_str() {
            "c" => ImportLang::C,
            "cpp" => ImportLang::Cpp,
            "python" => ImportLang::Python,
            other => {
                self.sink.error(
                    codes::E0412,
                    lang_ident.span,
                    format!(
                        "unknown import language `{other}`; the languages are `c`, `cpp` and `python`"
                    ),
                );
                return None;
            }
        };
        let path = if self.at(TokenKind::Str) {
            let token = self.bump();
            decode_str(self.source, &token)
        } else {
            self.error_expected(TokenKind::Str);
            String::new()
        };
        let alias = if self.eat_kw(Keyword::As) {
            self.expect_any_ident()
        } else {
            None
        };
        let mut options = Vec::new();
        if self.eat_punct(Punct::LBrace) {
            loop {
                if self.at_punct(Punct::RBrace) || self.at_eof() {
                    break;
                }
                let Some(name) = self.expect_any_ident() else {
                    break;
                };
                if !lang.options().contains(&name.name.as_str()) {
                    let allowed = if lang.options().is_empty() {
                        "no options".to_string()
                    } else {
                        format!("`{}`", lang.options().join("`, `"))
                    };
                    self.sink.error(
                        codes::E0412,
                        name.span,
                        format!("`import {}` takes {allowed}", lang.keyword()),
                    );
                }
                self.expect(TokenKind::Punct(Punct::Eq));
                let value = if self.at(TokenKind::Str) {
                    let token = self.bump();
                    decode_str(self.source, &token)
                } else {
                    self.error_expected(TokenKind::Str);
                    String::new()
                };
                options.push(ImportOption { name, value });
                if !self.eat_punct(Punct::Comma) {
                    break;
                }
            }
            self.expect(RBRACE);
        }
        Some(ImportDecl {
            lang,
            path,
            alias,
            options,
            span: self.span_from(lo),
        })
    }

    /// The further items a `use` tree stands for, with the visibility and
    /// attributes of the one written.
    fn also_use(&mut self, item: &Item) -> Vec<Item> {
        let decls = std::mem::take(&mut self.pending_use);
        decls
            .into_iter()
            .map(|decl| Item {
                id: self.ids.next_id(),
                span: item.span,
                doc: None,
                attrs: item.attrs.clone(),
                vis: item.vis,
                kind: ItemKind::Use(decl),
            })
            .collect()
    }

    /// `prefix` is what the item wrote before `use` (`pub `), which the
    /// later lines of a flattened tree repeat. A tree beyond one plain list
    /// (`{self, ..}`, `{B as C}`, nested lists) is several `use` items.
    fn parse_use(&mut self, prefix: &str) -> Option<UseDecl> {
        let lo = self.lo();
        self.bump();
        let mut tree = self.use_tree()?;
        if tree.segments.is_empty() {
            self.error_expected(TokenKind::Ident);
            return None;
        }
        let whole = self.span_from(lo);
        // `use a::b::{c, d}`, `use a::b as c`, `use a::*`: one item as written.
        let plain = |t: &UseTree| t.list.is_none() && t.alias.is_none() && !t.glob;
        let simple = match &tree.list {
            None => true,
            Some(items) => items.iter().all(|t| {
                plain(t) && t.segments.len() == 1 && t.segments[0].name.as_str() != "self"
            }),
        };
        if simple {
            let list = tree
                .list
                .take()
                .map(|items| items.into_iter().flat_map(|t| t.segments).collect());
            let path = use_path(tree.segments);
            return Some(UseDecl {
                path,
                list,
                alias: tree.alias,
                glob: tree.glob,
                span: whole,
            });
        }
        // `use a::{self, B}` alone keeps its own spelling.
        let own = tree.list.as_ref().and_then(|items| {
            let flat = items.iter().all(|t| plain(t) && t.segments.len() == 1);
            let own = items.iter().find(|t| t.segments[0].name.as_str() == "self");
            own.filter(|_| flat).map(|t| t.segments[0].span)
        });
        let mut decls = Vec::new();
        flatten_use(Vec::new(), tree, &mut decls);
        for decl in &mut decls {
            decl.span = whole;
        }
        let indent = self.indent_at(lo);
        let gap = if prefix.is_empty() { "" } else { " " };
        let lines: Vec<String> = decls.iter().map(use_text).collect();
        let text =
            self.attach_use_comments(whole, &decls, &lines, &indent, &format!("{prefix}{gap}"));
        match own {
            Some(own) => self.rust_spelling(
                "use-self",
                own,
                "`self` in a `use` list is the module itself: a `use` of its own",
                vec![Fix::replace(whole, text)],
            ),
            None => self.rust_spelling(
                "use-tree",
                whole,
                "canonical source has one `use` per path; a `{…}` list holds plain names only",
                vec![Fix::replace(whole, text)],
            ),
        }
        // The written item is the list, whatever trees follow it.
        if let Some(at) = decls.iter().position(|decl| decl.list.is_some()) {
            let list = decls.remove(at);
            decls.insert(0, list);
        }
        let mut decls = decls.into_iter();
        let first = decls.next()?;
        self.pending_use.extend(decls);
        Some(first)
    }

    /// The comments inside a split `use` tree go to the nearest
    /// resulting line (above it, or after it when they trailed a name).
    fn attach_use_comments(
        &self,
        whole: Span,
        decls: &[UseDecl],
        lines: &[String],
        indent: &str,
        lead: &str,
    ) -> String {
        let source = self.source;
        let ident = |c: char| c.is_alphanumeric() || c == '_';
        let mut above: Vec<Vec<String>> = vec![Vec::new(); lines.len()];
        let mut after: Vec<Vec<String>> = vec![Vec::new(); lines.len()];
        for comment in &self.comments {
            if comment.doc || comment.span.lo < whole.lo || comment.span.hi > whole.hi {
                continue;
            }
            let text = source[comment.span.lo as usize..comment.span.hi as usize].to_string();
            let before = &source[whole.lo as usize..comment.span.lo as usize];
            let line_start = before.rfind('\n').map_or(0, |at| at + 1);
            let trailing = !before[line_start..].trim().is_empty();
            let name = if trailing {
                let head = before.trim_end_matches(|c: char| !ident(c));
                head.rsplit(|c: char| !ident(c)).next().unwrap_or("")
            } else {
                let tail = source[comment.span.hi as usize..whole.hi as usize]
                    .trim_start_matches(|c: char| !ident(c));
                tail.split(|c: char| !ident(c)).next().unwrap_or("")
            };
            let at = decls
                .iter()
                .position(|decl| {
                    let last = |names: &[Ident]| names.iter().any(|n| n.name.as_str() == name);
                    decl.alias.as_ref().is_some_and(|a| a.name.as_str() == name)
                        || decl.list.as_ref().is_some_and(|l| last(l))
                        || decl.path.segments.iter().any(|s| s.name.as_str() == name)
                })
                .unwrap_or(0);
            if trailing || (at == 0 && !lead.is_empty()) {
                after[at].push(text);
            } else {
                above[at].push(text);
            }
        }
        let mut text = String::new();
        for (at, line) in lines.iter().enumerate() {
            if at > 0 {
                text.push_str(&format!("\n{indent}"));
            }
            for comment in &above[at] {
                text.push_str(&format!("{comment}\n{indent}"));
            }
            if at > 0 {
                text.push_str(lead);
            }
            text.push_str(line);
            if !after[at].is_empty() {
                text.push_str(&format!("  {}", after[at].join(" ")));
            }
        }
        text
    }

    /// A `use` tree: `a::b`, `a::b as c`, `a::*`, `a::{…}` (whose items are
    /// trees relative to it); `self` in a list is the list's own path.
    fn use_tree(&mut self) -> Option<UseTree> {
        let mut segments = vec![self.use_segment()?];
        loop {
            if !self.at_punct(Punct::ColonColon) {
                break;
            }
            match self.peek_n(1) {
                TokenKind::Punct(Punct::Star) => {
                    self.bump();
                    self.bump();
                    return Some(UseTree::new(segments, None, true, None));
                }
                TokenKind::Punct(Punct::LBrace) => {
                    self.bump();
                    self.bump();
                    let mut items = Vec::new();
                    loop {
                        self.skip_newlines();
                        if self.at_punct(Punct::RBrace) || self.at_eof() {
                            break;
                        }
                        items.push(self.use_tree()?);
                        self.skip_newlines();
                        if !self.eat_punct(Punct::Comma) {
                            break;
                        }
                    }
                    self.skip_newlines();
                    self.expect(RBRACE);
                    return Some(UseTree::new(segments, None, false, Some(items)));
                }
                _ => {
                    self.bump();
                    segments.push(self.use_segment()?);
                }
            }
        }
        let alias = if self.eat_kw(Keyword::As) {
            if self.at_punct(Punct::Underscore) {
                // `use x::Trait as _`: methods need no import, so it binds nothing.
                Some(Ident::new("_", self.bump().span))
            } else {
                Some(self.expect_any_ident()?)
            }
        } else {
            None
        };
        Some(UseTree::new(segments, alias, false, None))
    }

    /// One segment of a `use` path, which may be `self` so that a relative
    /// path reaches the resolver and is reported as `E0408`.
    fn use_segment(&mut self) -> Option<Ident> {
        if self.at(TokenKind::Kw(Keyword::SelfValue)) {
            let token = self.bump();
            return Some(Ident::new("self", token.span));
        }
        self.expect_any_ident()
    }

    /// `extern_item_pub`: a foreign block has the visibility for its items,
    /// where Rust writes it on each: the widest of `found` goes to `head`.
    fn extern_item_vis(&mut self, head: u32, vis: &mut Vis, found: &[(Span, Vis)]) {
        let message = "a foreign block has the visibility of its items: `pub extern`";
        let public = found.iter().any(|(_, own)| *own == Vis::Public);
        if *vis == Vis::Private && !found.is_empty() {
            let at = Span::new(self.file, head, head);
            let (own, word) = if public {
                (Vis::Public, "pub ")
            } else {
                (Vis::Package, "pub(package) ")
            };
            let fix = Fix::insert(at, word);
            self.rust_spelling("extern_item_pub", at, message, vec![fix]);
            *vis = own;
        }
        for (word, _) in found {
            self.rust_spelling("extern_item_pub", *word, message, vec![Fix::delete(*word)]);
        }
    }

    fn parse_extern_items(&mut self, abi: &str, head: u32, vis: &mut Vis) -> Option<Vec<Item>> {
        self.expect(LBRACE)?;
        let mut items = Vec::new();
        let mut found = Vec::new();
        loop {
            self.skip_newlines();
            if self.at_punct(Punct::RBrace) || self.at_eof() {
                break;
            }
            let start = self.pos;
            let item_lo = self.lo();
            let doc = self.take_doc();
            let attrs = self.parse_attrs();
            let vis_lo = self.lo();
            let own = self.parse_vis();
            if own != Vis::Private {
                found.push((Span::new(self.file, vis_lo, self.lo()), own));
            }
            let kind = match self.peek() {
                TokenKind::Kw(Keyword::Fn) => self
                    .parse_fn(false, Some(abi.to_string()))
                    .map(ItemKind::Fn),
                TokenKind::Kw(Keyword::Static) => self.parse_static(false).map(ItemKind::Static),
                _ => {
                    self.error_expected(TokenKind::Kw(Keyword::Fn));
                    None
                }
            };
            if let Some(kind) = kind {
                items.push(Item {
                    id: self.ids.next_id(),
                    span: self.span_from(item_lo),
                    doc,
                    attrs,
                    vis: Vis::Private,
                    kind,
                });
                // `fn abs(x: i32) -> i32;`.
                self.statement_semi();
            } else {
                self.recover_to(&[Keyword::Fn, Keyword::Static]);
                if self.pos == start {
                    self.bump();
                }
            }
        }
        self.extern_item_vis(head, vis, &found);
        self.expect(RBRACE);
        Some(items)
    }

    // ---- generics ---------------------------------------------------------

    fn parse_generics(&mut self) -> Generics {
        let lo = self.lo();
        if !self.at_punct(Punct::Lt) {
            return Generics::empty(Span::new(self.file, lo, lo));
        }
        self.bump();
        let mut params = Vec::new();
        let mut defaults = Vec::new();
        let mut outlives = Vec::new();
        loop {
            if self.at_gt() || self.at_eof() {
                break;
            }
            match self.peek() {
                TokenKind::Lifetime => {
                    let token = self.bump();
                    let long = Lifetime {
                        name: Symbol::intern(lifetime_name(token_text(self.source, &token))),
                        span: token.span,
                    };
                    // `'b: 'a + 'c`.
                    if self.eat_punct(Punct::Colon) {
                        self.lifetime_bounds(&long, &mut outlives);
                    }
                    params.push(GenericParam::Lifetime(long));
                }
                TokenKind::TypeIdent | TokenKind::ConstIdent => {
                    let Some(ident) = self.expect_type_ident() else {
                        break;
                    };
                    if self.at_punct(Punct::Colon) {
                        self.inline_bound(&ident);
                    }
                    // `T = Default`: the argument a path may leave out.
                    if self.eat_punct(Punct::Eq) {
                        let Some(default) = self.parse_type() else {
                            break;
                        };
                        let at = params
                            .iter()
                            .filter(|param| !matches!(param, GenericParam::Lifetime(_)))
                            .count();
                        defaults.push((at, default));
                    }
                    params.push(GenericParam::Type(ident));
                }
                TokenKind::Kw(Keyword::Const) => {
                    self.bump();
                    if !matches!(self.peek(), TokenKind::TypeIdent | TokenKind::ConstIdent) {
                        self.error_expected(TokenKind::ConstIdent);
                        break;
                    }
                    let token = self.bump();
                    let ident = Ident::new(token_text(self.source, &token), token.span);
                    if self.expect(COLON).is_none() {
                        break;
                    }
                    let Some(ty) = self.parse_type() else {
                        break;
                    };
                    let scalar = matches!(&ty.kind, TypeKind::Path(path, args)
                        if args.is_empty()
                            && matches!(path.segments.as_slice(), [only] if CONST_PARAM_TYPES.contains(&only.name.as_str())));
                    if !scalar {
                        self.sink.emit(Diagnostic::error(
                            codes::E0202,
                            ty.span,
                            "a const parameter's type is an integer type, `bool` or `char`",
                        ));
                    }
                    params.push(GenericParam::Const(ident, ty));
                }
                _ => {
                    self.error_expected(TokenKind::TypeIdent);
                    break;
                }
            }
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        self.eat_gt();
        Generics {
            params,
            defaults,
            outlives,
            span: self.span_from(lo),
        }
    }

    /// The `'a + 'c` after `'b:`, each an outlives pair.
    fn lifetime_bounds(&mut self, long: &Lifetime, out: &mut Vec<(Lifetime, Lifetime)>) {
        loop {
            if !self.at(TokenKind::Lifetime) {
                self.error_expected(TokenKind::Lifetime);
                return;
            }
            let token = self.bump();
            let short = Lifetime {
                name: Symbol::intern(lifetime_name(token_text(self.source, &token))),
                span: token.span,
            };
            out.push((long.clone(), short));
            if !self.eat_punct(Punct::Plus) {
                return;
            }
        }
    }

    /// `T: Ord` in `<…>` is accepted; it is reported once the item's
    /// `where` clause is known, so the fix can move the bound into it.
    fn inline_bound(&mut self, ident: &Ident) {
        let lo = self.lo();
        self.bump();
        let colon_hi = self.prev_hi();
        let (traits, lifetimes, unsized_) = self.parse_bound_list_unsized();
        // A bound that ended inside `>>` stops at the first `>`.
        let next = self.peek_token().span;
        let split = next.lo > 0
            && self.at_punct(Punct::Gt)
            && self.source.as_bytes().get(next.lo as usize - 1) == Some(&b'>');
        let hi = if split { next.lo } else { self.prev_hi() };
        let span = Span::new(self.file, lo, hi.max(lo));
        let text = if traits.is_empty() && lifetimes.is_empty() {
            format!("{}: <bound>", ident.name)
        } else {
            let written = self.source.get(colon_hi as usize..hi as usize);
            format!("{}: {}", ident.name, written.unwrap_or("").trim())
        };
        let bound = Bound {
            ty: ident.clone(),
            proj: None,
            self_ty: false,
            traits,
            lifetimes,
            unsized_,
            span,
        };
        self.pending_bounds.push((text, bound, span));
    }

    /// Move every inline bound of one item into its `where` clause. The
    /// first warning carries both edits, so `shibac fix` moves the bound;
    /// later ones carry only their own delete.
    fn flush_inline_bounds(&mut self, bounds: &mut Vec<Bound>, had_where: bool, sig_end: u32) {
        let pending = std::mem::take(&mut self.pending_bounds);
        if pending.is_empty() {
            return;
        }
        let (insert_at, prefix) = if had_where {
            let hi = self.prev_hi();
            let comma = self.source.as_bytes().get(hi as usize - 1) == Some(&b',');
            (hi, if comma { " " } else { ", " })
        } else {
            (sig_end, " where ")
        };
        let joined = pending
            .iter()
            .map(|(text, _, _)| text.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let at = Span::new(self.file, insert_at, insert_at);
        let insert = format!("{prefix}{joined}");
        for (index, (_, bound, delete)) in pending.into_iter().enumerate() {
            let fixes = if index == 0 {
                vec![Fix::delete(delete), Fix::insert(at, insert.clone())]
            } else {
                vec![Fix::delete(delete)]
            };
            self.rust_spelling(
                "inline_bound",
                delete,
                "generic bounds go in a `where` clause",
                fixes,
            );
            bounds.push(bound);
        }
    }

    /// A struct's or enum's `where` clause, its inline bounds moved in.
    fn item_where(&mut self, generics: &mut Generics) -> Vec<Bound> {
        let had_where = self.at_kw_after_newlines(Keyword::Where);
        let sig_end = self.prev_hi();
        let mut where_ = self.parse_where();
        generics.outlives.append(&mut self.where_outlives);
        self.flush_inline_bounds(&mut where_, had_where, sig_end);
        where_
    }

    /// An item whose grammar has no `where` clause keeps rejecting one.
    fn flush_inline_errors(&mut self) {
        for (text, _, span) in std::mem::take(&mut self.pending_bounds) {
            self.sink.emit(
                Diagnostic::error(
                    codes::E0201,
                    span,
                    "generic bounds go only in a `where` clause, and this item has none",
                )
                .with_label("inline bound")
                .with_fix(Fix::delete(span).likely())
                // No `where` to move it to, so the fix deletes it.
                .with_extra("suggestion", format!("delete `{text}`")),
            );
        }
    }

    fn parse_where(&mut self) -> Vec<Bound> {
        let mut bounds = Vec::new();
        // A `where` may start on the line after the signature, and its bounds
        // may each sit on a line of their own.
        if !self.at_kw_after_newlines(Keyword::Where) {
            return bounds;
        }
        self.skip_newlines();
        self.bump();
        loop {
            self.skip_newlines();
            // `where Self: Trait` bounds the receiver's own type.
            if self.at(TokenKind::Kw(Keyword::SelfTy)) && self.peek_n(1) == COLON {
                let lo = self.lo();
                let token = self.bump();
                let ty = Ident::new("Self", token.span);
                self.bump();
                let (traits, lifetimes, unsized_) = self.parse_bound_list_unsized();
                bounds.push(Bound {
                    ty,
                    proj: None,
                    self_ty: true,
                    traits,
                    lifetimes,
                    unsized_,
                    span: self.span_from(lo),
                });
                if !self.eat_punct(Punct::Comma) {
                    break;
                }
                continue;
            }
            // `where 'b: 'a`.
            if self.at(TokenKind::Lifetime) && self.peek_n(1) == COLON {
                let token = self.bump();
                let long = Lifetime {
                    name: Symbol::intern(lifetime_name(token_text(self.source, &token))),
                    span: token.span,
                };
                self.bump();
                let mut found = Vec::new();
                self.lifetime_bounds(&long, &mut found);
                self.where_outlives.extend(found);
                if !self.eat_punct(Punct::Comma) {
                    break;
                }
                continue;
            }
            if !self.at(TokenKind::TypeIdent) && !self.at(TokenKind::ConstIdent) && !self.at_lt() {
                break;
            }
            let lo = self.lo();
            // `I::Item: Trait` bounds a projection, as does `<I as Tr>::Item: Trait`.
            let (ty, proj) = if self.at_lt() {
                let Some(proj) = self.parse_type() else {
                    break;
                };
                let TypeKind::QPath(inner, _, _) = &proj.kind else {
                    break;
                };
                let TypeKind::Path(path, _) = &inner.kind else {
                    break;
                };
                (path.segments[0].clone(), Some(proj))
            } else if self.peek_n(1) == TokenKind::Punct(Punct::ColonColon) {
                let Some(proj) = self.parse_type() else {
                    break;
                };
                let TypeKind::Path(path, _) = &proj.kind else {
                    break;
                };
                (path.segments[0].clone(), Some(proj))
            } else if self.args_follow() {
                // `Wr<T>: Trait`, a bound on a type that is no parameter.
                let Some(ty) = self.parse_type() else {
                    break;
                };
                let TypeKind::Path(path, _) = &ty.kind else {
                    break;
                };
                (path.segments[0].clone(), Some(ty))
            } else {
                let Some(ty) = self.expect_type_ident() else {
                    break;
                };
                (ty, None)
            };
            if self.expect(COLON).is_none() {
                break;
            }
            let (traits, lifetimes, unsized_) = self.parse_bound_list_unsized();
            bounds.push(Bound {
                ty,
                proj,
                self_ty: false,
                traits,
                lifetimes,
                unsized_,
                span: self.span_from(lo),
            });
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        // The clause may end on the line before the body's `{`, or a `;`; without
        // either, the line's end is no part of the item.
        if self.at_punct_after_newlines(Punct::LBrace) || self.at_punct_after_newlines(Punct::Semi)
        {
            self.skip_newlines();
        } else {
            while (self.pos.checked_sub(1))
                .is_some_and(|at| self.tokens[at].kind == TokenKind::Newline)
            {
                self.pos -= 1;
            }
        }
        bounds
    }

    /// A bound list, `Trait + 'a + Trait`. A named lifetime is a bound
    /// of its own (Rust's `T: 'a`); `'static` is the `Static` trait instead.
    /// Also saying whether `?Sized` was
    /// among the bounds.
    fn parse_bound_list_unsized(&mut self) -> (Vec<TraitRef>, Vec<Lifetime>, bool) {
        let mut traits = Vec::new();
        let mut lifetimes = Vec::new();
        let mut unsized_ = false;
        loop {
            // `T: ?Sized` drops the implicit `Sized` bound.
            if self.at_punct(Punct::Question) && self.peek_n(1) == TokenKind::TypeIdent {
                self.bump();
                let token = self.bump();
                if token_text(self.source, &token) == "Sized" {
                    unsized_ = true;
                } else {
                    let text = token_text(self.source, &token).to_string();
                    self.sink.error(
                        codes::E0007,
                        token.span,
                        format!("`?{text}` is not a bound; only `?Sized` may be relaxed"),
                    );
                }
                if !self.eat_punct(Punct::Plus) {
                    break;
                }
                continue;
            }
            if self.at(TokenKind::Lifetime)
                && token_text(self.source, self.peek_token()) != "'static"
            {
                let token = self.bump();
                lifetimes.push(Lifetime {
                    name: Symbol::intern(lifetime_name(token_text(self.source, &token))),
                    span: token.span,
                });
            } else {
                let Some(tr) = self.parse_bound_ref() else {
                    break;
                };
                traits.push(tr);
            }
            if !self.eat_punct(Punct::Plus) {
                break;
            }
        }
        (traits, lifetimes, unsized_)
    }

    /// A trait, or `'static`, kept as a path spelled with its quote
    /// ([`TraitRef::is_static`]).
    fn parse_bound_ref(&mut self) -> Option<TraitRef> {
        let token = self.peek_token();
        if self.at(TokenKind::Lifetime) && token_text(self.source, token) == "'static" {
            let token = self.bump();
            let name = Ident::new("'static", token.span);
            return Some(TraitRef {
                path: Path::new(vec![name], token.span),
                args: Vec::new(),
                span: token.span,
                paren: false,
                bindings: Vec::new(),
            });
        }
        self.parse_trait_ref()
    }

    fn parse_trait_ref(&mut self) -> Option<TraitRef> {
        let lo = self.lo();
        let path = self.parse_path()?;
        let mut paren = false;
        let mut bindings = Vec::new();
        let args = if self.at_args_lt() {
            self.parse_trait_args(&mut bindings)
        } else if self.at_punct(Punct::LParen) {
            // `Fn(A, B) -> R` is `Fn<(A, B), R>`.
            paren = true;
            let inputs_lo = self.lo();
            self.bump();
            let inputs = self.parse_type_list();
            self.expect(RPAREN);
            let inputs = Type {
                id: self.ids.next_id(),
                span: self.span_from(inputs_lo),
                kind: TypeKind::Tuple(inputs),
            };
            let output = if self.eat_punct(Punct::Arrow) {
                self.parse_type()?
            } else {
                Type {
                    id: self.ids.next_id(),
                    span: self.span_from(lo),
                    kind: TypeKind::Tuple(Vec::new()),
                }
            };
            vec![inputs, output]
        } else {
            Vec::new()
        };
        Some(TraitRef {
            path,
            args,
            span: self.span_from(lo),
            paren,
            bindings,
        })
    }

    /// The arguments of a trait reference: type arguments, and the `Name = Type`
    /// bindings of its associated types (`Iterator<Item = i32>`).
    fn parse_trait_args(&mut self, bindings: &mut Vec<TraitBinding>) -> Vec<Type> {
        let mut args = Vec::new();
        if !self.eat_lt() {
            self.error_expected(TokenKind::Punct(Punct::Lt));
            return args;
        }
        loop {
            if self.at_gt() || self.at_eof() {
                break;
            }
            if matches!(
                self.peek(),
                TokenKind::Ident | TokenKind::TypeIdent | TokenKind::ConstIdent
            ) && self.peek_n(1) == EQ
            {
                let lo = self.lo();
                let token = self.bump();
                let name = Ident::new(token_text(self.source, &token), token.span);
                self.bump();
                let Some(ty) = self.parse_type() else {
                    break;
                };
                bindings.push(TraitBinding {
                    name,
                    ty,
                    span: self.span_from(lo),
                });
            } else if self.at(TokenKind::Lifetime) {
                let token = self.bump();
                let name = Ident::new(token_text(self.source, &token), token.span);
                args.push(Type {
                    id: self.ids.next_id(),
                    span: token.span,
                    kind: TypeKind::Path(Path::new(vec![name], token.span), Vec::new()),
                });
            } else {
                match self.parse_type_arg() {
                    Some(ty) => args.push(ty),
                    None => break,
                }
            }
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        self.eat_gt();
        args
    }

    fn parse_params(&mut self) -> Vec<Param> {
        let mut params = Vec::new();
        if self.expect(LPAREN).is_none() {
            return params;
        }
        loop {
            if self.at_punct(Punct::RParen) || self.at_eof() {
                break;
            }
            match self.parse_param() {
                Some(param) => params.push(param),
                None => break,
            }
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        self.expect(RPAREN);
        params
    }

    fn parse_param(&mut self) -> Option<Param> {
        let lo = self.lo();
        if self.at_punct(Punct::Amp) {
            self.bump();
            let lifetime = self.parse_opt_lifetime();
            let mutability = self.parse_mutability();
            self.expect(TokenKind::Kw(Keyword::SelfValue))?;
            return Some(Param::Receiver(SelfParam {
                is_ref: true,
                lifetime,
                mutability,
                ty: None,
                span: self.span_from(lo),
            }));
        }
        if self.at_kw(Keyword::Mut) && self.peek_n(1) == TokenKind::Kw(Keyword::SelfValue) {
            self.bump();
            self.expect(TokenKind::Kw(Keyword::SelfValue))?;
            return Some(Param::Receiver(SelfParam {
                is_ref: false,
                lifetime: None,
                mutability: Mutability::Mut,
                ty: None,
                span: self.span_from(lo),
            }));
        }
        if self.eat_kw(Keyword::SelfValue) {
            // `self: Arc<Self>`, `self: &Arc<Self>`, `self: Box<Self>`.
            let ty = if self.eat_punct(Punct::Colon) {
                Some(self.parse_type()?)
            } else {
                None
            };
            return Some(Param::Receiver(SelfParam {
                is_ref: false,
                lifetime: None,
                mutability: Mutability::Not,
                ty,
                span: self.span_from(lo),
            }));
        }
        let mut mutable = self.eat_kw(Keyword::Mut);
        let mut by_ref = None;
        if !mutable && self.at_ref_binding() {
            self.bump();
            let m = self.parse_mutability();
            by_ref = Some((self.span_from(lo), m));
            mutable = m == Mutability::Mut;
        }
        let name = self.expect_param_name()?;
        if let Some((span, m)) = by_ref {
            self.ref_params
                .push((span.merge(name.span), name.clone(), m));
        }
        self.expect(COLON)?;
        let ty = self.parse_type()?;
        Some(Param::Named(NamedParam {
            name,
            ty,
            mutable,
            span: self.span_from(lo),
        }))
    }

    // ---- types ------------------------------------------------------------

    fn parse_mutability(&mut self) -> Mutability {
        if self.eat_kw(Keyword::Mut) {
            Mutability::Mut
        } else {
            Mutability::Not
        }
    }

    fn parse_opt_lifetime(&mut self) -> Option<Lifetime> {
        if self.at(TokenKind::Lifetime) {
            let token = self.bump();
            Some(Lifetime {
                name: Symbol::intern(lifetime_name(token_text(self.source, &token))),
                span: token.span,
            })
        } else {
            None
        }
    }

    fn parse_path(&mut self) -> Option<Path> {
        let lo = self.lo();
        // `Self` heads a path too (a pattern's).
        let first = if self.at_kw(Keyword::SelfTy) {
            let token = self.bump();
            Ident::new("Self", token.span)
        } else {
            self.expect_any_ident()?
        };
        let mut segments = vec![first];
        while self.at_punct(Punct::ColonColon) && !self.args_follow() {
            self.bump();
            segments.push(self.expect_any_ident()?);
        }
        Some(Path::new(segments, self.span_from(lo)))
    }

    fn parse_type_args(&mut self) -> Vec<Type> {
        let mut args = Vec::new();
        if !self.eat_lt() {
            self.error_expected(TokenKind::Punct(Punct::Lt));
            return args;
        }
        loop {
            if self.at_gt() || self.at_eof() {
                break;
            }
            // A lifetime argument (`It<'a>`) is kept as a one-segment path
            // spelled with its quote, so it prints back; resolve drops it.
            if self.at(TokenKind::Lifetime) {
                let token = self.bump();
                let name = Ident::new(token_text(self.source, &token), token.span);
                args.push(Type {
                    id: self.ids.next_id(),
                    span: token.span,
                    kind: TypeKind::Path(Path::new(vec![name], token.span), Vec::new()),
                });
            } else {
                match self.parse_type_arg() {
                    Some(ty) => args.push(ty),
                    None => break,
                }
            }
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        self.eat_gt();
        args
    }

    /// A type, or a const argument: a literal or `{ expr }`. A bare name is
    /// a path either way; the resolver tells them apart.
    fn parse_type_arg(&mut self) -> Option<Type> {
        let lo = self.lo();
        let value = match self.peek() {
            TokenKind::Int { .. }
            | TokenKind::Char
            | TokenKind::Kw(Keyword::True | Keyword::False) => {
                let lit = self.parse_lit()?;
                self.expr(lo, shiba_ast::ExprKind::Lit(lit))
            }
            // `B::<-3>`.
            TokenKind::Punct(Punct::Minus) if matches!(self.peek_n(1), TokenKind::Int { .. }) => {
                self.bump();
                let lit = match self.parse_lit()? {
                    Lit::Int { value, suffix } => Lit::NegInt { value, suffix },
                    other => other,
                };
                self.expr(lo, shiba_ast::ExprKind::Lit(lit))
            }
            TokenKind::Punct(Punct::LBrace) => {
                self.bump();
                self.skip_newlines();
                let value = self.parse_expr()?;
                self.skip_newlines();
                self.expect(TokenKind::Punct(Punct::RBrace));
                value
            }
            _ => return self.parse_type(),
        };
        Some(Type {
            id: self.ids.next_id(),
            span: self.span_from(lo),
            kind: TypeKind::Const(Box::new(value)),
        })
    }

    fn parse_type_list(&mut self) -> Vec<Type> {
        let mut types = Vec::new();
        loop {
            if self.at_punct(Punct::RParen) || self.at_eof() {
                break;
            }
            match self.parse_type() {
                Some(ty) => types.push(ty),
                None => break,
            }
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        types
    }

    fn parse_type(&mut self) -> Option<Type> {
        if !self.enter() {
            return None;
        }
        let ty = self.parse_type_inner();
        self.leave();
        ty
    }

    fn parse_type_inner(&mut self) -> Option<Type> {
        let lo = self.lo();
        if self.at_kw(Keyword::Impl) || self.at_contextual("dyn") {
            let is_dyn = !self.at_kw(Keyword::Impl);
            self.bump();
            let kind = if is_dyn {
                // A lifetime bound may stand among the traits.
                let mut traits = Vec::new();
                let mut lifetime = None;
                loop {
                    if self.at(TokenKind::Lifetime) {
                        lifetime = self.parse_opt_lifetime();
                    } else if let Some(tr) = self.parse_trait_ref() {
                        traits.push(tr);
                    } else {
                        break;
                    }
                    if !self.eat_punct(Punct::Plus) {
                        break;
                    }
                }
                TypeKind::Dyn(traits, lifetime)
            } else {
                // `impl Tr + 'a`: a lifetime bound is inferred (`impl_lifetime`).
                // `'static` is the `Static` trait, as in a bound list.
                let mut traits = Vec::new();
                let mut sep = None;
                loop {
                    if self.at(TokenKind::Lifetime)
                        && token_text(self.source, self.peek_token()) != "'static"
                    {
                        let at = self.lo();
                        self.bump();
                        let lifetime = self.span_from(at);
                        let cut = match sep {
                            Some(plus) => Span::new(self.file, plus, lifetime.hi),
                            None if self.at_punct(Punct::Plus) => {
                                self.bump();
                                let next = self.lo();
                                sep = None;
                                self.impl_lifetime(lifetime, Span::new(self.file, at, next));
                                continue;
                            }
                            None => lifetime,
                        };
                        self.impl_lifetime(lifetime, cut);
                    } else if let Some(tr) = self.parse_bound_ref() {
                        traits.push(tr);
                    } else {
                        break;
                    }
                    sep = Some(self.prev_hi());
                    if !self.eat_punct(Punct::Plus) {
                        break;
                    }
                }
                // `impl 'a` or `impl 'static` alone names no trait.
                if traits.iter().all(TraitRef::is_static) {
                    self.error_expected(TokenKind::TypeIdent);
                }
                TypeKind::Impl(traits)
            };
            return Some(Type {
                id: self.ids.next_id(),
                span: self.span_from(lo),
                kind,
            });
        }
        let kind = match self.peek() {
            TokenKind::Punct(Punct::Amp) => {
                self.bump();
                let lifetime = self.parse_opt_lifetime();
                let mutability = self.parse_mutability();
                let inner = self.parse_type()?;
                TypeKind::Ref(lifetime, mutability, Box::new(inner))
            }
            TokenKind::Punct(Punct::AndAnd) => {
                // `&&T` is a reference to a reference.
                self.bump();
                let lifetime = self.parse_opt_lifetime();
                let mutability = self.parse_mutability();
                let inner = self.parse_type()?;
                let inner = Type {
                    id: self.ids.next_id(),
                    span: self.span_from(lo + 1),
                    kind: TypeKind::Ref(lifetime, mutability, Box::new(inner)),
                };
                TypeKind::Ref(None, Mutability::Not, Box::new(inner))
            }
            TokenKind::Punct(Punct::Star) => {
                self.bump();
                let mutability = if self.eat_kw(Keyword::Const) {
                    Mutability::Not
                } else if self.eat_kw(Keyword::Mut) {
                    Mutability::Mut
                } else {
                    self.error_expected(TokenKind::Kw(Keyword::Mut));
                    Mutability::Not
                };
                let inner = self.parse_type()?;
                TypeKind::Ptr(mutability, Box::new(inner))
            }
            TokenKind::Punct(Punct::LBracket) => {
                self.bump();
                let inner = self.parse_type()?;
                if self.eat_punct(Punct::Semi) {
                    if self.at(TokenKind::Punct(Punct::Underscore))
                        && self.peek_n(1) == TokenKind::Punct(Punct::RBracket)
                    {
                        self.bump();
                        self.bump();
                        TypeKind::ArrayInfer(Box::new(inner))
                    } else {
                        let len = self.parse_expr()?;
                        self.expect(TokenKind::Punct(Punct::RBracket));
                        TypeKind::Array(Box::new(inner), Box::new(len))
                    }
                } else {
                    self.expect(TokenKind::Punct(Punct::RBracket));
                    TypeKind::Slice(Box::new(inner))
                }
            }
            TokenKind::Punct(Punct::LParen) => {
                self.bump();
                let mut types = self.parse_type_list();
                // `(T)` is `T`; `(T,)` is the tuple.
                let comma = self.pos > 0
                    && self.tokens[self.pos - 1].kind == TokenKind::Punct(Punct::Comma);
                self.expect(RPAREN);
                match types.pop() {
                    Some(only) if types.is_empty() && !comma => only.kind,
                    Some(last) => {
                        types.push(last);
                        TypeKind::Tuple(types)
                    }
                    None => TypeKind::Tuple(types),
                }
            }
            TokenKind::Kw(Keyword::Fn) => {
                self.bump();
                self.expect(LPAREN);
                let types = self.parse_type_list();
                self.expect(RPAREN);
                let ret = if self.eat_punct(Punct::Arrow) {
                    Some(Box::new(self.parse_type()?))
                } else {
                    None
                };
                TypeKind::FnPtr(types, ret)
            }
            TokenKind::Punct(Punct::Not) => {
                self.bump();
                TypeKind::Never
            }
            TokenKind::Punct(Punct::Underscore) => {
                self.bump();
                TypeKind::Infer
            }
            TokenKind::Kw(Keyword::SelfValue)
                if self.peek_n(1) == TokenKind::Punct(Punct::ColonColon) =>
            {
                // `self::Name`: a relative path, for the resolver to rewrite.
                let token = self.bump();
                self.bump();
                let mut path = self.parse_path()?;
                path.segments.insert(0, Ident::new("self", token.span));
                path.span = self.span_from(lo);
                let args = if self.at_args_lt() {
                    self.parse_type_args()
                } else {
                    Vec::new()
                };
                TypeKind::Path(path, args)
            }
            TokenKind::Ident
            | TokenKind::TypeIdent
            | TokenKind::ConstIdent
            | TokenKind::Kw(Keyword::SelfTy) => {
                let path = self.parse_path()?;
                let args = if self.at_args_lt() {
                    self.parse_type_args()
                } else {
                    Vec::new()
                };
                TypeKind::Path(path, args)
            }
            TokenKind::Punct(Punct::Lt | Punct::Shl) => {
                let (ty, trait_) = self.parse_qself()?;
                let name = self.expect_any_ident()?;
                let Some(trait_) = trait_ else {
                    let span = self.span_from(lo);
                    let message = "an associated type names its trait: `<T as Trait>::Name`";
                    self.sink.error(codes::E0010, span, message.to_string());
                    return None;
                };
                if self.at_args_lt() {
                    let message = format!(
                        "a type named through its trait takes no lifetimes of its own yet: \
                         write `T::{0}<..>`, not `<T as Trait>::{0}<..>`",
                        name.name
                    );
                    self.sink
                        .error(codes::E0010, self.peek_token().span, message);
                    self.parse_type_args();
                }
                TypeKind::QPath(Box::new(ty), Box::new(trait_), name)
            }
            _ => {
                self.error_expected(TokenKind::TypeIdent);
                return None;
            }
        };
        Some(Type {
            id: self.ids.next_id(),
            span: self.span_from(lo),
            kind,
        })
    }

    // ---- blocks and statements -------------------------------------------

    fn parse_block(&mut self) -> Option<Block> {
        if !self.enter() {
            return None;
        }
        let block = self.parse_block_inner();
        self.leave();
        block
    }

    fn parse_block_inner(&mut self) -> Option<Block> {
        // Braces end a control-flow head: `Path {` is a struct literal again.
        let saved = std::mem::replace(&mut self.no_struct_lit, false);
        let block = self.parse_block_stmts();
        self.no_struct_lit = saved;
        block
    }

    /// `Ok(())`, then the brace that closes the block.
    fn at_last_ok_unit(&self) -> bool {
        if !self.at_ok_unit() {
            return false;
        }
        let mut at = 5;
        while matches!(
            self.peek_n(at),
            TokenKind::Newline | TokenKind::Punct(Punct::Semi)
        ) {
            at += 1;
        }
        self.peek_n(at) == TokenKind::Punct(Punct::RBrace)
    }

    /// After a statement that reported an error: skip what is left of it.
    fn recover_failed_stmt(&mut self, start: usize) {
        self.recover_stmt();
        if self.pos == start {
            self.bump();
        }
    }

    fn parse_block_stmts(&mut self) -> Option<Block> {
        let closure = std::mem::take(&mut self.closure_body);
        let lo = self.lo();
        self.expect(LBRACE)?;
        let mut stmts = Vec::new();
        let mut tail = None;
        let mut lead = TailLead::Free;
        let mut held = None;
        loop {
            self.skip_newlines();
            if self.at_punct(Punct::RBrace) || self.at_eof() {
                break;
            }
            let start = self.pos;
            let stmt_lo = self.lo();
            self.muted = false;
            if self.fmt_result && self.at_last_ok_unit() {
                // Rust's `Ok(())` ending a `fmt`: the body just ends.
                for _ in 0..5 {
                    self.bump();
                }
                self.eat_punct(Punct::Semi);
                let whole = self.span_from(stmt_lo);
                self.fmt_fixes.push(Fix::delete(whole));
                continue;
            }
            self.take_doc();
            let stmt_attrs = self.parse_attrs();
            if self.at_item_start() {
                let item = self.parse_item();
                if std::mem::take(&mut self.skipped) {
                    continue;
                }
                if let Some(item) = item {
                    if matches!(item.kind, ItemKind::Import(_)) {
                        self.sink.error(
                            codes::E0412,
                            item.span,
                            "an `import` must be at the top level of a file",
                        );
                    }
                    let also = self.also_use(&item);
                    stmts.push(Stmt {
                        id: self.ids.next_id(),
                        span: self.span_from(stmt_lo),
                        attrs: stmt_attrs,
                        kind: StmtKind::Item(item),
                    });
                    for item in also {
                        stmts.push(Stmt {
                            id: self.ids.next_id(),
                            span: item.span,
                            attrs: Vec::new(),
                            kind: StmtKind::Item(item),
                        });
                    }
                    continue;
                }
            }
            if self.at_kw(Keyword::Let) {
                self.bump();
                let Some(pat) = self.parse_pattern() else {
                    self.recover_failed_stmt(start);
                    continue;
                };
                let ty = if self.eat_punct(Punct::Colon) {
                    let Some(ty) = self.parse_type() else {
                        self.recover_failed_stmt(start);
                        continue;
                    };
                    Some(ty)
                } else {
                    None
                };
                if !self.eat_punct(Punct::Eq) {
                    // `let x: T` declares a binding a later assignment
                    // initializes; `let x` infers its type from that too.
                    // So does a pattern, by a destructuring assignment.
                    let separated = self.end_statement(&mut held, false);
                    if !separated && !self.eat(TokenKind::Newline) && !self.at_punct(Punct::RBrace)
                    {
                        self.error_expected(TokenKind::Newline);
                        self.recover_stmt();
                    }
                    stmts.push(Stmt {
                        id: self.ids.next_id(),
                        span: self.span_from(stmt_lo),
                        attrs: stmt_attrs,
                        kind: StmtKind::Let(pat, ty, None),
                    });
                    continue;
                }
                let Some(value) = self.parse_expr() else {
                    self.recover_failed_stmt(start);
                    continue;
                };
                if self.at_kw(Keyword::Else) {
                    self.bump();
                    self.header_brace();
                    let Some(fallback) = self.parse_block() else {
                        self.recover_failed_stmt(start);
                        continue;
                    };
                    let built = self.let_else(stmt_lo, stmt_attrs, pat, value, fallback);
                    let separated = self.end_statement(&mut held, false);
                    if !separated && !self.eat(TokenKind::Newline) && !self.at_punct(Punct::RBrace)
                    {
                        self.error_expected(TokenKind::Newline);
                        self.recover_stmt();
                    }
                    stmts.extend(built);
                    continue;
                }
                let separated = self.end_statement(&mut held, true);
                if !separated && !self.eat(TokenKind::Newline) && !self.at_punct(Punct::RBrace) {
                    self.error_expected(TokenKind::Newline);
                    self.recover_stmt();
                }
                stmts.push(Stmt {
                    id: self.ids.next_id(),
                    span: self.span_from(stmt_lo),
                    attrs: stmt_attrs,
                    kind: StmtKind::Let(pat, ty, Some(value)),
                });
                continue;
            }
            let first = self.pos;
            self.stmt_at = first;
            let expr = self.parse_expr();
            let after = held.take();
            let Some(expr) = expr else {
                if let Some(semi) = after {
                    self.semi_spelling(semi, None);
                }
                self.recover_failed_stmt(start);
                continue;
            };
            if closure && stmt_attrs.is_empty() && self.drops_last(&expr) {
                if let Some(semi) = after {
                    self.semi_spelling(semi, None);
                }
                tail = Some(Box::new(self.unit_after(&expr)));
                stmts.push(Stmt {
                    id: self.ids.next_id(),
                    span: self.span_from(stmt_lo),
                    attrs: stmt_attrs,
                    kind: StmtKind::Expr(expr),
                });
                self.skip_newlines();
                break;
            }
            let continuable = self.continuable(&expr);
            let separated = self.end_statement(&mut held, continuable);
            let newline =
                separated || self.eat(TokenKind::Newline) || self.ended_at == Some(self.pos);
            let last = self.at_block_end() && stmt_attrs.is_empty();
            if last {
                lead = self.tail_lead(&stmts, &expr, first);
            }
            if let Some(before) = after {
                // The parser joins a `&&` line to any line; the rest matter in a tail.
                let joins = self.tokens[first].kind == TokenKind::Punct(Punct::AndAnd);
                let lone = matches!(expr.kind, ExprKind::Array(_)) && self.is_index(first);
                let apart = joins || lone || (last && lead == TailLead::Apart);
                self.semi_spelling(before, apart.then_some(expr.span));
            }
            if stmt_attrs.is_empty() && self.lost_line(&stmts, &expr, first, last) {
                self.sink.emit(shiba_diag::continued_line(
                    expr.span,
                    "this line starts a new expression, which Rust reads as the rest of the line above",
                ));
                lead = TailLead::Free;
            }
            // A blank or comment line before `}` leaves the tail a tail.
            if newline && self.at(TokenKind::Newline) {
                let mut ahead = 1;
                while self.peek_n(ahead) == TokenKind::Newline {
                    ahead += 1;
                }
                if self.peek_n(ahead) == TokenKind::Punct(Punct::RBrace) && stmt_attrs.is_empty() {
                    tail = Some(Box::new(expr));
                    self.skip_newlines();
                    break;
                }
            }
            // `block = "{" NL { stmt } [ expr NL ] "}"`: an expression
            // followed by `}` is the block's tail, not a statement. A `;`
            // before it is only a spelling of the tail: it must not change
            // the AST, or fmt could not round-trip it.
            // One under an attribute stays a statement, which carries it.
            if (self.at_punct(Punct::RBrace) || self.at_eof()) && stmt_attrs.is_empty() {
                tail = Some(Box::new(expr));
                break;
            }
            if !newline && !self.at_punct(Punct::RBrace) && !self.at_eof() {
                self.error_expected(TokenKind::Newline);
                self.recover_stmt();
            }
            stmts.push(Stmt {
                id: self.ids.next_id(),
                span: self.span_from(stmt_lo),
                attrs: stmt_attrs,
                kind: StmtKind::Expr(expr),
            });
        }
        self.expect(RBRACE);
        Some(Block {
            id: self.ids.next_id(),
            span: self.span_from(lo),
            stmts,
            tail,
            lead,
        })
    }

    /// [`Self::statement_semi`], its report held when the next line needs
    /// parentheses once the `;` is gone.
    fn end_statement(&mut self, held: &mut Option<Semi>, continuable: bool) -> bool {
        let (separated, semi) = self.eat_semi();
        let next = self.next_kind();
        let joins = next == TokenKind::Punct(Punct::AndAnd);
        let bracket = next == TokenKind::Punct(Punct::LBracket);
        if joins || (continuable && (leads(next) || bracket)) {
            *held = semi;
        } else if let Some(semi) = semi {
            self.semi_spelling(semi, None);
        }
        separated
    }

    /// Whether `expr`, a closure's last, may have a value that the `;` after it drops.
    fn drops_last(&self, expr: &Expr) -> bool {
        let mut ahead = 0;
        while matches!(
            self.peek_n(ahead),
            TokenKind::Newline | TokenKind::Punct(Punct::Semi)
        ) {
            ahead += 1;
        }
        if !self.at_punct(Punct::Semi) || self.peek_n(ahead) != TokenKind::Punct(Punct::RBrace) {
            return false;
        }
        match &expr.kind {
            ExprKind::Assign(..)
            | ExprKind::While(..)
            | ExprKind::WhileChain(..)
            | ExprKind::For(..)
            | ExprKind::Loop(..)
            | ExprKind::Return(..)
            | ExprKind::Break(..)
            | ExprKind::Continue(..) => false,
            ExprKind::Tuple(items) => !items.is_empty(),
            ExprKind::If(_, _, other) => other.is_some(),
            ExprKind::IfChain(_, _, other) => other.is_some(),
            _ => !is_quiet_call(self.slice(expr.span)),
        }
    }

    /// The `()` that the `;` after `expr` stands for.
    fn unit_after(&mut self, expr: &Expr) -> Expr {
        let lo = self.lo();
        self.eat_semi();
        let span = self.span_from(lo);
        let indent = self.indent_at(expr.span.lo);
        self.semi_spelling(
            Semi {
                span,
                message: "a closure that drops its last value ends in `()`",
                fix: Fix::replace(span, format!("\n{indent}()")),
            },
            None,
        );
        self.expr(lo, ExprKind::Tuple(Vec::new()))
    }

    /// The next token that is no newline.
    fn next_kind(&self) -> TokenKind {
        let mut ahead = 0;
        while self.peek_n(ahead) == TokenKind::Newline {
            ahead += 1;
        }
        self.peek_n(ahead)
    }

    fn at_block_end(&self) -> bool {
        matches!(
            self.next_kind(),
            TokenKind::Eof | TokenKind::Punct(Punct::RBrace)
        )
    }
}

/// A statement's `;`, its `W0006` not yet reported.
struct Semi {
    span: Span,
    message: &'static str,
    fix: Fix,
}

/// Whether `text` calls what always gives `()` or never ends.
fn is_quiet_call(text: &str) -> bool {
    let name = text.find(['(', '[', '{', '!']).map_or("", |at| &text[..at]);
    matches!(
        name.rsplit("::").next(),
        Some(
            "print"
                | "println"
                | "eprint"
                | "eprintln"
                | "assert"
                | "assert_eq"
                | "assert_ne"
                | "debug_assert"
                | "debug_assert_eq"
                | "debug_assert_ne"
                | "panic"
                | "unreachable"
                | "todo"
                | "unimplemented"
        )
    )
}

/// Whether `value` is the `match` of a `let P = e else { .. }`.
fn is_let_else(value: &Expr) -> bool {
    let ExprKind::Match(_, arms) = &value.kind else {
        return false;
    };
    (arms.first()).is_some_and(|arm| arm.sugar == shiba_ast::Sugar::LetElse)
}

/// `-`, `*`, `&` or `&&`: Rust continues the line before with it.
fn leads(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Punct(Punct::Minus | Punct::Star | Punct::Amp | Punct::AndAnd)
    )
}

/// The types a const parameter may have.
const CONST_PARAM_TYPES: &[&str] = &[
    "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize", "bool",
    "char",
];

/// The name of a parameter typed `&mut Formatter`.
/// A `use` tree as written: `segments` then an alias, a `*` or a `{…}` list.
struct UseTree {
    segments: Vec<Ident>,
    alias: Option<Ident>,
    glob: bool,
    list: Option<Vec<UseTree>>,
}

impl UseTree {
    fn new(
        segments: Vec<Ident>,
        alias: Option<Ident>,
        glob: bool,
        list: Option<Vec<UseTree>>,
    ) -> Self {
        UseTree {
            segments,
            alias,
            glob,
            list,
        }
    }
}

fn use_path(segments: Vec<Ident>) -> Path {
    let lo = segments.first().map_or(0, |s| s.span.lo);
    let hi = segments.last().map_or(lo, |s| s.span.hi);
    let file = segments.first().map(|s| s.span.file);
    let span = file.map_or(Span::DUMMY, |file| Span::new(file, lo, hi));
    Path::new(segments, span)
}

/// `tree` under `prefix` as `use` items of one path each; the plain names
/// of a list share one item, where the first of them stood.
fn flatten_use(prefix: Vec<Ident>, tree: UseTree, out: &mut Vec<UseDecl>) {
    let mut path = prefix;
    let is_self = tree.segments.len() == 1 && tree.segments[0].name.as_str() == "self";
    if !is_self || path.is_empty() {
        path.extend(tree.segments);
    }
    let decl = |path: Vec<Ident>, list, alias, glob| {
        let path = use_path(path);
        UseDecl {
            span: path.span,
            path,
            list,
            alias,
            glob,
        }
    };
    let Some(items) = tree.list else {
        out.push(decl(path, None, tree.alias, tree.glob));
        return;
    };
    let mut names_at = None;
    let mut names = Vec::new();
    for item in items {
        let plain = item.list.is_none() && item.alias.is_none() && !item.glob;
        if plain && item.segments.len() == 1 && item.segments[0].name.as_str() != "self" {
            names_at.get_or_insert(out.len());
            names.extend(item.segments);
        } else {
            flatten_use(path.clone(), item, out);
        }
    }
    if let Some(at) = names_at {
        out.insert(at, decl(path, Some(names), None, false));
    }
}

/// One flattened `use` as source, without its visibility.
fn use_text(decl: &UseDecl) -> String {
    // A name a keyword spells is written `r#name`, or the fix does not parse.
    let path: Vec<std::borrow::Cow<'_, str>> = decl
        .path
        .segments
        .iter()
        .map(|s| shiba_lexer::source_name(s.name.as_str()))
        .collect();
    let mut text = format!("use {}", path.join("::"));
    if let Some(names) = &decl.list {
        let names: Vec<std::borrow::Cow<'_, str>> = names
            .iter()
            .map(|n| shiba_lexer::source_name(n.name.as_str()))
            .collect();
        if names.len() == 1 {
            text.push_str(&format!("::{}", names[0]));
        } else {
            text.push_str(&format!("::{{{}}}", names.join(", ")));
        }
    }
    if decl.glob {
        text.push_str("::*");
    }
    if let Some(alias) = &decl.alias {
        text.push_str(&format!(
            " as {}",
            shiba_lexer::source_name(alias.name.as_str())
        ));
    }
    text
}

fn formatter_param(params: &[Param]) -> Option<Symbol> {
    params.iter().find_map(|param| match param {
        Param::Named(named) => match &named.ty.kind {
            TypeKind::Ref(_, Mutability::Mut, inner) => match &inner.kind {
                TypeKind::Path(path, _) if path.segments.last()?.name.as_str() == "Formatter" => {
                    Some(named.name.name)
                }
                _ => None,
            },
            _ => None,
        },
        Param::Receiver(_) => None,
    })
}

/// Whether the path of `ty` is written through `fmt`: `fmt::Result`.
fn names_fmt(ty: &Type) -> bool {
    matches!(&ty.kind, TypeKind::Path(path, _)
        if path.segments.iter().rev().nth(1).is_some_and(|module| module.name.as_str() == "fmt"))
}

/// `fmt::Result` or a bare `Result`: Rust's return type of `fmt`.
fn is_fmt_result(ty: &Type) -> bool {
    match &ty.kind {
        TypeKind::Path(path, args) => {
            args.is_empty()
                && path
                    .segments
                    .last()
                    .is_some_and(|last| last.name.as_str() == "Result")
        }
        _ => false,
    }
}

fn comment_text(source: &str, token: &Token) -> String {
    let raw = token_text(source, token);
    let body = raw
        .strip_prefix("///")
        .or_else(|| raw.strip_prefix("//"))
        .unwrap_or(raw);
    body.strip_prefix(' ').unwrap_or(body).to_string()
}

fn lifetime_name(text: &str) -> &str {
    text.strip_prefix('\'').unwrap_or(text)
}

fn decode_str(source: &str, token: &Token) -> String {
    shiba_lexer::literal::decode_string(token_text(source, token)).unwrap_or_default()
}

/// What `E0010` says when one kind of name stands for another.
const CASE_NOTE: &str = "case is part of the grammar: a type or trait is `TypeIdent` \
     or `CONST_ID`, a value, function or field `ident`, a constant `CONST_ID`";
