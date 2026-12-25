//! Patterns: the SPEC §5.4 set, plus `E0331`'s neighbour `let else` is absent.

use shiba_ast::{ByRef, Ident, Lit, Mutability, PatKind, Pattern};
use shiba_diag::{codes, Diagnostic, Fix};
use shiba_lexer::{Keyword, Punct, TokenKind};
use shiba_span::Span;

use crate::Parser;

impl Parser<'_> {
    /// The names `pat` binds, in order, each with its mutability.
    pub(crate) fn pattern_bindings(&self, pat: &Pattern) -> Vec<(Mutability, Ident)> {
        let mut out: Vec<(Mutability, Ident)> = Vec::new();
        collect_bindings(pat, &mut out);
        out
    }
    pub(crate) fn pattern(&mut self, lo: u32, kind: PatKind) -> Pattern {
        Pattern {
            id: self.ids.next_id(),
            span: self.span_from(lo),
            kind,
        }
    }

    pub(crate) fn parse_pattern(&mut self) -> Option<Pattern> {
        let lo = self.lo();
        let first = self.parse_pattern_no_or()?;
        self.newlines_before_pipe();
        if !self.at_punct(Punct::Pipe) {
            return Some(first);
        }
        let mut alternatives = vec![first];
        while self.eat_punct(Punct::Pipe) {
            // `1 |` then the next alternative on the next line.
            self.skip_newlines();
            let alternative = self.parse_pattern_no_or();
            self.newlines_before_pipe();
            match alternative {
                Some(pattern) => alternatives.push(pattern),
                None => break,
            }
        }
        Some(self.pattern(lo, PatKind::Or(alternatives)))
    }

    /// An alternative continued on the next line with a leading `|`.
    fn newlines_before_pipe(&mut self) {
        let mut at = self.pos;
        while self
            .tokens
            .get(at)
            .is_some_and(|t| t.kind == TokenKind::Newline)
        {
            at += 1;
        }
        if at > self.pos
            && self
                .tokens
                .get(at)
                .is_some_and(|t| t.kind == TokenKind::Punct(Punct::Pipe))
        {
            self.skip_newlines();
        }
    }

    pub(crate) fn parse_pattern_no_or(&mut self) -> Option<Pattern> {
        if !self.enter() {
            return None;
        }
        let pattern = self.parse_pattern_atom();
        self.leave();
        pattern
    }

    /// `P` or `mut P` after `&`. A range is ambiguous there, as in Rust.
    fn ref_pattern(&mut self) -> Option<(Mutability, Box<Pattern>)> {
        let mutability = if self.eat_kw(Keyword::Mut) {
            Mutability::Mut
        } else {
            Mutability::Not
        };
        let grouped = self.at_punct(Punct::LParen);
        let inner = self.parse_pattern_no_or()?;
        if matches!(inner.kind, PatKind::Range(..)) && !grouped {
            let at = |at| Span::new(inner.span.file, at, at);
            let diag = Diagnostic::error(
                codes::E0010,
                inner.span,
                "a range pattern under `&` needs parentheses",
            )
            .with_fix(Fix::insert(at(inner.span.lo), "("))
            .with_fix(Fix::insert(at(inner.span.hi), ")"));
            self.sink.emit(diag);
        }
        Some((mutability, Box::new(inner)))
    }

    fn parse_pattern_atom(&mut self) -> Option<Pattern> {
        let lo = self.lo();
        match self.peek() {
            TokenKind::Punct(Punct::Underscore) => {
                self.bump();
                Some(self.pattern(lo, PatKind::Wild))
            }
            TokenKind::Punct(Punct::DotDotEq) => self.range_to(lo),
            TokenKind::Punct(Punct::DotDot) if self.at_bound(1) => self.range_to(lo),
            TokenKind::Punct(Punct::DotDot) => {
                self.bump();
                Some(self.pattern(lo, PatKind::Rest))
            }
            TokenKind::Punct(Punct::AndAnd) => {
                self.bump();
                let (mutability, inner) = self.ref_pattern()?;
                let inner = self.pattern(lo + 1, PatKind::Ref(mutability, inner));
                Some(self.pattern(lo, PatKind::Ref(Mutability::Not, Box::new(inner))))
            }
            TokenKind::Punct(Punct::Amp) => {
                self.bump();
                let (mutability, inner) = self.ref_pattern()?;
                Some(self.pattern(lo, PatKind::Ref(mutability, inner)))
            }
            TokenKind::Punct(Punct::LParen) => {
                self.bump();
                let mut items = Vec::new();
                let mut comma = false;
                loop {
                    if self.at_punct(Punct::RParen) || self.at_eof() {
                        break;
                    }
                    match self.parse_pattern() {
                        Some(pattern) => items.push(pattern),
                        None => break,
                    }
                    comma = self.eat_punct(Punct::Comma);
                    if !comma {
                        break;
                    }
                }
                self.expect(TokenKind::Punct(Punct::RParen));
                // `(p)` groups, as Rust (`n @ (1 | 2)`); `(p,)` is a tuple.
                // `(..)` is any tuple, not a rest: `_`.
                if items.len() == 1 && !comma {
                    let item = items.pop()?;
                    if matches!(item.kind, PatKind::Rest) {
                        return Some(self.pattern(lo, PatKind::Wild));
                    }
                    return Some(item);
                }
                Some(self.pattern(lo, PatKind::Tuple(items)))
            }
            TokenKind::Punct(Punct::LBracket) => {
                self.bump();
                let mut items = Vec::new();
                loop {
                    if self.at_punct(Punct::RBracket) || self.at_eof() {
                        break;
                    }
                    match self.parse_pattern() {
                        Some(pattern) => items.push(pattern),
                        None => break,
                    }
                    if !self.eat_punct(Punct::Comma) {
                        break;
                    }
                }
                self.expect(TokenKind::Punct(Punct::RBracket));
                Some(self.pattern(lo, PatKind::Slice(items)))
            }
            TokenKind::Kw(Keyword::Mut) => {
                self.bump();
                let name = self.expect_ident()?;
                let sub = if self.eat_punct(Punct::At) {
                    Some(Box::new(self.parse_pattern_no_or()?))
                } else {
                    None
                };
                Some(self.pattern(lo, PatKind::Bind(ByRef::No, Mutability::Mut, name, sub)))
            }
            TokenKind::Int { .. }
            | TokenKind::Float { .. }
            | TokenKind::Str
            | TokenKind::RawStr
            | TokenKind::ByteStr
            | TokenKind::Char
            | TokenKind::Punct(Punct::Minus)
            | TokenKind::Kw(Keyword::True | Keyword::False) => {
                let start = self.pattern_literal()?;
                let start = self.pattern(lo, PatKind::Lit(start));
                Some(self.range_rest(lo, start))
            }
            // `ref` is contextual: `ref x`, `ref mut x`.
            TokenKind::Ident if self.at_ref_binding() => {
                self.bump();
                let mutability = if self.eat_kw(Keyword::Mut) {
                    Mutability::Mut
                } else {
                    Mutability::Not
                };
                let name = self.expect_ident()?;
                let sub = if self.eat_punct(Punct::At) {
                    Some(Box::new(self.parse_pattern_no_or()?))
                } else {
                    None
                };
                let by_ref = ByRef::Yes(mutability);
                Some(self.pattern(lo, PatKind::Bind(by_ref, Mutability::Not, name, sub)))
            }
            TokenKind::Ident => {
                if let TokenKind::Punct(Punct::ColonColon | Punct::LParen | Punct::LBrace) =
                    self.peek_n(1)
                {
                    self.parse_path_pattern()
                } else {
                    let name = self.expect_ident()?;
                    let sub = if self.eat_punct(Punct::At) {
                        Some(Box::new(self.parse_pattern_no_or()?))
                    } else {
                        None
                    };
                    Some(self.pattern(lo, PatKind::Bind(ByRef::No, Mutability::Not, name, sub)))
                }
            }
            TokenKind::TypeIdent | TokenKind::ConstIdent | TokenKind::Kw(Keyword::SelfTy) => {
                self.parse_path_pattern()
            }
            _ => {
                self.error_expected(TokenKind::Ident);
                None
            }
        }
    }

    /// `start` followed by `..end` or `..=end` is a range; alone it is itself.
    fn range_rest(&mut self, lo: u32, start: Pattern) -> Pattern {
        if !self.at_punct(Punct::DotDot) && !self.at_punct(Punct::DotDotEq) {
            return start;
        }
        let inclusive = self.at_punct(Punct::DotDotEq);
        let open = !inclusive && !self.at_bound(1);
        self.bump();
        let end = if open {
            let lo = self.lo();
            self.pattern(lo, PatKind::Wild)
        } else {
            let Some(end) = self.range_bound() else {
                return start;
            };
            end
        };
        self.pattern(
            lo,
            PatKind::Range(Box::new(start), Box::new(end), inclusive),
        )
    }

    /// `..end` or `..=end`.
    fn range_to(&mut self, lo: u32) -> Option<Pattern> {
        let inclusive = self.at_punct(Punct::DotDotEq);
        let start = self.pattern(lo, PatKind::Wild);
        self.bump();
        let end = self.range_bound()?;
        Some(self.pattern(
            lo,
            PatKind::Range(Box::new(start), Box::new(end), inclusive),
        ))
    }

    /// Whether the token `ahead` starts a range's bound.
    fn at_bound(&self, ahead: usize) -> bool {
        matches!(
            self.peek_n(ahead),
            TokenKind::Int { .. }
                | TokenKind::Float { .. }
                | TokenKind::Str
                | TokenKind::RawStr
                | TokenKind::ByteStr
                | TokenKind::Char
                | TokenKind::Ident
                | TokenKind::TypeIdent
                | TokenKind::ConstIdent
                | TokenKind::Punct(Punct::Minus)
                | TokenKind::Kw(Keyword::SelfTy)
        )
    }

    /// A range's end: a literal or a path to a constant.
    fn range_bound(&mut self) -> Option<Pattern> {
        let lo = self.lo();
        let kind = match self.peek() {
            TokenKind::Ident
            | TokenKind::TypeIdent
            | TokenKind::ConstIdent
            | TokenKind::Kw(Keyword::SelfTy) => PatKind::Path(self.parse_path()?),
            _ => PatKind::Lit(self.pattern_literal()?),
        };
        Some(self.pattern(lo, kind))
    }

    /// A literal pattern; `-` before a number negates it.
    fn pattern_literal(&mut self) -> Option<Lit> {
        let neg = self.eat_punct(Punct::Minus);
        let Some(token) = self.literal_token() else {
            self.error_expected(TokenKind::Int { suffix: None });
            return None;
        };
        let lit = self.lit_from_token(&token)?;
        if !neg {
            return Some(lit);
        }
        match lit {
            Lit::Int { value, suffix } => Some(Lit::NegInt { value, suffix }),
            Lit::Float { value, suffix } => Some(Lit::Float {
                value: -value,
                suffix,
            }),
            _ => {
                self.error_expected(TokenKind::Int { suffix: None });
                None
            }
        }
    }

    fn literal_token(&mut self) -> Option<shiba_lexer::Token> {
        match self.peek() {
            TokenKind::Int { .. }
            | TokenKind::Float { .. }
            | TokenKind::Str
            | TokenKind::RawStr
            | TokenKind::ByteStr
            | TokenKind::Char
            | TokenKind::Kw(Keyword::True | Keyword::False) => Some(self.bump()),
            _ => None,
        }
    }

    fn parse_path_pattern(&mut self) -> Option<Pattern> {
        let lo = self.lo();
        let path = self.parse_path()?;
        if self.at_punct(Punct::LParen) {
            self.bump();
            let mut items = Vec::new();
            loop {
                if self.at_punct(Punct::RParen) || self.at_eof() {
                    break;
                }
                match self.parse_pattern() {
                    Some(pattern) => items.push(pattern),
                    None => break,
                }
                if !self.eat_punct(Punct::Comma) {
                    break;
                }
            }
            self.expect(TokenKind::Punct(Punct::RParen));
            return Some(self.pattern(lo, PatKind::TupleStruct(path, items)));
        }
        if self.at_punct(Punct::LBrace) {
            self.bump();
            let mut fields = Vec::new();
            let mut has_rest = false;
            loop {
                self.skip_newlines();
                if self.at_punct(Punct::RBrace) || self.at_eof() {
                    break;
                }
                if self.eat_punct(Punct::DotDot) {
                    has_rest = true;
                    self.eat_punct(Punct::Comma);
                    continue;
                }
                let Some(name) = self.expect_any_ident() else {
                    break;
                };
                let value = if self.eat_punct(Punct::Colon) {
                    match self.parse_pattern() {
                        Some(pattern) => pattern,
                        None => break,
                    }
                } else {
                    // The shorthand binds the field's name; canonical.
                    Pattern {
                        id: self.ids.next_id(),
                        span: name.span,
                        kind: PatKind::Bind(ByRef::No, Mutability::Not, name.clone(), None),
                    }
                };
                fields.push((name, value));
                self.eat_punct(Punct::Comma);
            }
            self.expect(TokenKind::Punct(Punct::RBrace));
            return Some(self.pattern(lo, PatKind::Struct(path, fields, has_rest)));
        }
        let start = self.pattern(lo, PatKind::Path(path));
        Some(self.range_rest(lo, start))
    }
}

/// Every name `pat` binds, in order, the first of a repeated name winning.
fn collect_bindings(pat: &Pattern, out: &mut Vec<(Mutability, Ident)>) {
    match &pat.kind {
        PatKind::Bind(_, mutability, name, sub) => {
            if !out.iter().any(|(_, seen)| seen.name == name.name) {
                out.push((*mutability, name.clone()));
            }
            if let Some(sub) = sub {
                collect_bindings(sub, out);
            }
        }
        PatKind::Tuple(items) | PatKind::Slice(items) | PatKind::Or(items) => {
            for item in items {
                collect_bindings(item, out);
            }
        }
        PatKind::TupleStruct(_, items) => {
            for item in items {
                collect_bindings(item, out);
            }
        }
        PatKind::Struct(_, fields, _) => {
            for (_, field) in fields {
                collect_bindings(field, out);
            }
        }
        PatKind::Ref(_, inner) => collect_bindings(inner, out),
        PatKind::Range(lo, hi, _) => {
            collect_bindings(lo, out);
            collect_bindings(hi, out);
        }
        PatKind::Wild | PatKind::Lit(_) | PatKind::Path(_) | PatKind::Rest => {}
    }
}
