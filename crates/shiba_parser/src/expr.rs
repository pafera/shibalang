//! Expressions: precedence per SPEC §5.2, postfix chains and primaries.

use shiba_ast::{
    Arm, AssignOp, Attr, AttrArg, BinOp, Block, ByRef, CondPart, Expr, ExprKind, Ident, Label, Lit,
    Mutability, NamedParam, Param, PatKind, Path, Pattern, Stmt, StmtKind, Sugar, Symbol, TailLead,
    Type, TypeKind, UnOp,
};
use shiba_diag::{codes, Diagnostic, Fix};
use shiba_lexer::{token_text, Keyword, Punct, Token, TokenKind};
use shiba_span::Span;

use crate::Parser;

/// The `name!` spellings accepted (`E0013` lists them); all warn `W0006`
/// but the canonical `vec![a, b]` and `vec![x; n]`.
pub const MACRO_SPELLINGS: [&str; 28] = [
    "write",
    "writeln",
    "dbg",
    "unimplemented",
    "matches",
    "cfg",
    "println",
    "print",
    "eprintln",
    "eprint",
    "format",
    "assert",
    "assert_eq",
    "assert_ne",
    "panic",
    "todo",
    "unreachable",
    "vec",
    "json",
    "include_bytes",
    "include_str",
    "env",
    "option_env",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "concat",
    "stringify",
];

impl Parser<'_> {
    /// A literal, if the current token is one. Does not consume on failure.
    pub(crate) fn parse_lit(&mut self) -> Option<Lit> {
        match self.peek() {
            TokenKind::Int { .. }
            | TokenKind::Float { .. }
            | TokenKind::Str
            | TokenKind::RawStr
            | TokenKind::ByteStr
            | TokenKind::Char
            | TokenKind::Kw(Keyword::True | Keyword::False) => {
                let token = self.bump();
                self.lit_from_token(&token)
            }
            _ => None,
        }
    }

    pub(crate) fn lit_from_token(&self, token: &Token) -> Option<Lit> {
        let text = token_text(self.source, token);
        Some(match token.kind {
            TokenKind::Int { .. } => {
                let (value, suffix) = shiba_lexer::literal::parse_int(text).unwrap_or((0, None));
                Lit::Int {
                    value,
                    suffix: suffix.map(|suffix| Symbol::intern(suffix.as_str())),
                }
            }
            TokenKind::Float { .. } => {
                let (value, suffix) =
                    shiba_lexer::literal::parse_float(text).unwrap_or((0.0, None));
                Lit::Float {
                    value,
                    suffix: suffix.map(|suffix| Symbol::intern(suffix.as_str())),
                }
            }
            TokenKind::Str => {
                Lit::Str(shiba_lexer::literal::decode_string(text).unwrap_or_default())
            }
            TokenKind::RawStr => {
                Lit::RawStr(shiba_lexer::literal::decode_string(text).unwrap_or_default())
            }
            TokenKind::ByteStr => Lit::ByteStr(
                shiba_lexer::literal::decode_bytes(text)
                    .unwrap_or_default()
                    .into(),
            ),
            TokenKind::Char => Lit::Char(shiba_lexer::literal::decode_char(text).unwrap_or('\0')),
            TokenKind::Kw(Keyword::True) => Lit::Bool(true),
            TokenKind::Kw(Keyword::False) => Lit::Bool(false),
            _ => return None,
        })
    }

    pub(crate) fn expr(&mut self, lo: u32, kind: ExprKind) -> Expr {
        Expr {
            id: self.ids.next_id(),
            span: self.span_from(lo),
            kind,
        }
    }

    pub(crate) fn at_expr_start(&self) -> bool {
        match self.peek() {
            TokenKind::Int { .. }
            | TokenKind::Float { .. }
            | TokenKind::Str
            | TokenKind::RawStr
            | TokenKind::ByteStr
            | TokenKind::Char
            | TokenKind::Ident
            | TokenKind::TypeIdent
            | TokenKind::ConstIdent
            | TokenKind::Lifetime => true,
            TokenKind::Punct(punct) => matches!(
                punct,
                Punct::LParen
                    | Punct::LBracket
                    | Punct::LBrace
                    | Punct::Minus
                    | Punct::Not
                    | Punct::Star
                    | Punct::Amp
                    | Punct::AndAnd
                    | Punct::DotDot
                    | Punct::DotDotEq
                    // `<T as Tr>::f()`
                    | Punct::Lt
                    | Punct::Shl
            ),
            TokenKind::Kw(keyword) => matches!(
                keyword,
                Keyword::True
                    | Keyword::False
                    | Keyword::If
                    | Keyword::Match
                    | Keyword::Loop
                    | Keyword::While
                    | Keyword::For
                    | Keyword::Return
                    | Keyword::Break
                    | Keyword::Continue
                    | Keyword::Unsafe
                    | Keyword::Fn
                    | Keyword::SelfValue
                    | Keyword::SelfTy
            ),
            _ => false,
        }
    }

    pub(crate) fn parse_expr(&mut self) -> Option<Expr> {
        if !self.enter() {
            return None;
        }
        let expr = self.parse_range();
        self.leave();
        expr
    }

    /// `a..b`, `a..=b`, `..b`, `a..`.
    fn parse_range(&mut self) -> Option<Expr> {
        let lo = self.lo();
        if self.at_punct(Punct::DotDot) || self.at_punct(Punct::DotDotEq) {
            let inclusive = self.at_punct(Punct::DotDotEq);
            self.bump();
            let end = self.parse_range_end();
            return Some(self.expr(lo, ExprKind::Range(None, end, inclusive)));
        }
        let start = self.parse_assign()?;
        if !self.at_punct(Punct::DotDot) && !self.at_punct(Punct::DotDotEq) {
            return Some(start);
        }
        let inclusive = self.at_punct(Punct::DotDotEq);
        self.bump();
        let end = self.parse_range_end();
        Some(self.expr(lo, ExprKind::Range(Some(Box::new(start)), end, inclusive)))
    }

    fn parse_range_end(&mut self) -> Option<Box<Expr>> {
        // `for i in 1.. {`: the `{` opens the body.
        let body = self.no_struct_lit && self.at_punct(Punct::LBrace);
        if self.at_expr_start() && !body {
            self.parse_assign().map(Box::new)
        } else {
            None
        }
    }

    fn parse_assign(&mut self) -> Option<Expr> {
        let lo = self.lo();
        let left = self.parse_logical()?;
        let op = match self.peek() {
            TokenKind::Punct(Punct::Eq) => AssignOp::Assign,
            TokenKind::Punct(Punct::PlusEq) => AssignOp::AddAssign,
            TokenKind::Punct(Punct::MinusEq) => AssignOp::SubAssign,
            TokenKind::Punct(Punct::StarEq) => AssignOp::MulAssign,
            TokenKind::Punct(Punct::SlashEq) => AssignOp::DivAssign,
            TokenKind::Punct(Punct::PercentEq) => AssignOp::RemAssign,
            TokenKind::Punct(Punct::AmpEq) => AssignOp::BitAndAssign,
            TokenKind::Punct(Punct::PipeEq) => AssignOp::BitOrAssign,
            TokenKind::Punct(Punct::CaretEq) => AssignOp::BitXorAssign,
            TokenKind::Punct(Punct::ShlEq) => AssignOp::ShlAssign,
            TokenKind::Punct(Punct::ShrEq) => AssignOp::ShrAssign,
            _ => return Some(left),
        };
        self.bump();
        if !self.enter() {
            return None;
        }
        let right = self.parse_assign();
        self.leave();
        let right = right?;
        Some(self.expr(lo, ExprKind::Assign(op, Box::new(left), Box::new(right))))
    }

    /// Level 4: `&&` and `||` are left-associative, but mixing them in one
    /// chain without parentheses is `E0310` (SPEC §5.2).
    fn parse_logical(&mut self) -> Option<Expr> {
        let lo = self.lo();
        let statement = self.stmt_at == self.pos;
        let mut operands = vec![self.parse_compare()?];
        // As in Rust, a block-like statement ends at its `}`.
        if statement && self.at_line_after_block(&operands[0]) {
            self.sink.retract_spelling(self.lo());
            self.ended_at = Some(self.pos);
            return operands.pop();
        }
        let mut ops = Vec::new();
        while self.at_punct(Punct::AndAnd) || self.at_punct(Punct::OrOr) {
            if !self.chain_ok(ops.len()) {
                return None;
            }
            ops.push(self.at_punct(Punct::AndAnd));
            self.bump();
            match self.parse_compare() {
                Some(operand) => operands.push(operand),
                None => break,
            }
        }
        if ops.is_empty() {
            return operands.pop();
        }
        if ops.iter().all(|and| *and) || ops.iter().all(|and| !*and) {
            let outer = if ops[0] { BinOp::And } else { BinOp::Or };
            for operand in &operands {
                self.check_bitwise_operand(operand, outer);
            }
        }
        self.check_logical_mixing(&operands, &ops);
        let mut operands = operands.into_iter();
        let mut acc = operands.next()?;
        for and in &ops {
            let Some(right) = operands.next() else { break };
            let op = if *and { BinOp::And } else { BinOp::Or };
            acc = self.expr(lo, ExprKind::Binary(op, Box::new(acc), Box::new(right)));
        }
        Some(acc)
    }

    /// Level 3: `& | ^ << >>` share one level (SPEC §5.2). They do not mix
    /// with each other, nor with a comparison or logical operator, without
    /// parentheses: each such chain is `E0310` with a certain fix.
    fn parse_bitwise(&mut self) -> Option<Expr> {
        let lo = self.lo();
        let mut operands = vec![self.parse_additive()?];
        let mut ops: Vec<BinOp> = Vec::new();
        while let Some(op) = self.bit_op() {
            if !self.chain_ok(ops.len()) {
                return None;
            }
            ops.push(op);
            self.bump();
            match self.parse_additive() {
                Some(operand) => operands.push(operand),
                None => break,
            }
        }
        if ops.is_empty() {
            return operands.pop();
        }
        self.check_bit_mixing(&operands, &ops);
        let mut operands = operands.into_iter();
        let mut acc = operands.next()?;
        for op in &ops {
            let Some(right) = operands.next() else { break };
            acc = self.expr(lo, ExprKind::Binary(*op, Box::new(acc), Box::new(right)));
        }
        Some(acc)
    }

    fn bit_op(&self) -> Option<BinOp> {
        Some(match self.peek() {
            TokenKind::Punct(Punct::Amp) => BinOp::BitAnd,
            TokenKind::Punct(Punct::Pipe) => BinOp::BitOr,
            TokenKind::Punct(Punct::Caret) => BinOp::BitXor,
            TokenKind::Punct(Punct::Shl) => BinOp::Shl,
            TokenKind::Punct(Punct::Shr) => BinOp::Shr,
            _ => return None,
        })
    }

    /// Whether `expr` is written inside parentheses, which is what makes a
    /// mixed-level chain unambiguous.
    fn parenthesised(&self, expr: &Expr) -> bool {
        self.slice(expr.span).starts_with('(')
    }

    /// The bitwise operator of an unparenthesised bitwise chain.
    fn bitwise_chain(&self, expr: &Expr) -> Option<BinOp> {
        let ExprKind::Binary(op, ..) = &expr.kind else {
            return None;
        };
        if !is_bit_op(*op) || self.parenthesised(expr) {
            return None;
        }
        Some(*op)
    }

    /// `E0310` for a bitwise chain that meets a comparison or a logical
    /// operator without parentheses.
    fn check_bitwise_operand(&mut self, operand: &Expr, outer: BinOp) {
        let Some(inner) = self.bitwise_chain(operand) else {
            return;
        };
        let message = format!(
            "`{}` and `{}` mixed without parentheses",
            op_text(inner),
            op_text(outer)
        );
        let text = self.slice(operand.span).to_string();
        let mut diagnostic = Diagnostic::error(codes::E0310, operand.span, message)
            .with_label("ambiguous chain")
            .with_extra("note", PRECEDENCE_NOTE);
        if !text.is_empty() {
            diagnostic = diagnostic.with_fix(Fix::replace(operand.span, format!("({text})")));
        }
        self.sink.emit(diagnostic);
    }

    /// `E0310` for one chain that mixes two of `& | ^ << >>`.
    fn check_bit_mixing(&mut self, operands: &[Expr], ops: &[BinOp]) {
        if ops.iter().all(|op| *op == ops[0]) {
            return;
        }
        // The run Rust and C bind tightest: `a | b << c` is `a | (b << c)`.
        let tightness = |op: &BinOp| match op {
            BinOp::Shl | BinOp::Shr => 3,
            BinOp::BitAnd => 2,
            BinOp::BitXor => 1,
            _ => 0,
        };
        let tightest = ops.iter().map(tightness).max();
        let Some(start) = ops.iter().position(|op| Some(tightness(op)) == tightest) else {
            return;
        };
        let mut end = start;
        while end < ops.len() && ops[end] == ops[start] {
            end += 1;
        }
        // The last operand is missing after a syntax error.
        let Some(last) = operands.get(end) else {
            return;
        };
        let span = Span::new(self.file, operands[start].span.lo, last.span.hi);
        let text = self
            .source
            .get(span.lo as usize..span.hi as usize)
            .unwrap_or_default();
        let mut diagnostic = Diagnostic::error(
            codes::E0310,
            span,
            "bitwise operators mixed without parentheses",
        )
        .with_label("ambiguous chain")
        .with_extra("note", PRECEDENCE_NOTE);
        if !text.is_empty() {
            diagnostic = diagnostic.with_fix(Fix::replace(span, format!("({text})")));
        }
        self.sink.emit(diagnostic);
    }

    fn check_logical_mixing(&mut self, operands: &[Expr], ops: &[bool]) {
        if ops.iter().all(|and| *and) || ops.iter().all(|and| !*and) {
            return;
        }
        let Some(start) = ops.iter().position(|and| *and) else {
            return;
        };
        let mut end = start;
        while end < ops.len() && ops[end] {
            end += 1;
        }
        let span = Span::new(self.file, operands[start].span.lo, operands[end].span.hi);
        let text = self
            .source
            .get(span.lo as usize..span.hi as usize)
            .unwrap_or_default();
        let mut diagnostic = Diagnostic::error(
            codes::E0310,
            span,
            "`&&` and `||` mixed without parentheses",
        )
        .with_label("ambiguous chain")
        .with_extra("note", PRECEDENCE_NOTE);
        if !text.is_empty() {
            diagnostic = diagnostic.with_fix(Fix::replace(span, format!("({text})")));
        }
        self.sink.emit(diagnostic);
    }

    /// Level 3: comparison does not associate (`E0311`).
    fn parse_compare(&mut self) -> Option<Expr> {
        let lo = self.lo();
        let left = self.parse_bitwise()?;
        let Some(op) = self.compare_op() else {
            return Some(left);
        };
        self.bump();
        let right = self.parse_bitwise()?;
        for operand in [&left, &right] {
            self.check_bitwise_operand(operand, op);
        }
        let expr = self.expr(lo, ExprKind::Binary(op, Box::new(left), Box::new(right)));
        if self.compare_op().is_some() {
            let span = self.peek_token().span;
            self.sink.emit(
                Diagnostic::error(
                    codes::E0311,
                    span,
                    "comparison operators do not chain; compare twice",
                )
                .with_label("second comparison")
                .with_extra("suggestion", "a < b && b < c"),
            );
            while let Some(_op) = self.compare_op() {
                self.bump();
                if self.parse_additive().is_none() {
                    break;
                }
            }
        }
        Some(expr)
    }

    fn compare_op(&self) -> Option<BinOp> {
        Some(match self.peek() {
            TokenKind::Punct(Punct::EqEq) => BinOp::Eq,
            TokenKind::Punct(Punct::Ne) => BinOp::Ne,
            TokenKind::Punct(Punct::Lt) => BinOp::Lt,
            TokenKind::Punct(Punct::Le) => BinOp::Le,
            TokenKind::Punct(Punct::Gt) => BinOp::Gt,
            TokenKind::Punct(Punct::Ge) => BinOp::Ge,
            _ => return None,
        })
    }

    /// Level 2b: `+` and `-`.
    fn parse_additive(&mut self) -> Option<Expr> {
        let lo = self.lo();
        let mut acc = self.parse_multiplicative()?;
        let mut links = 0;
        loop {
            let op = match self.peek() {
                TokenKind::Punct(Punct::Plus) => BinOp::Add,
                TokenKind::Punct(Punct::Minus) => BinOp::Sub,
                _ => break,
            };
            links += 1;
            if !self.chain_ok(links) {
                return None;
            }
            // `a +% b`: the wrapping form other languages spell `&+`.
            let wrapping = self.peek_n(1) == TokenKind::Punct(Punct::Percent);
            self.bump();
            if wrapping {
                self.bump();
            }
            let Some(right) = self.parse_multiplicative() else {
                break;
            };
            if wrapping {
                let name = if op == BinOp::Add {
                    "wrapping_add"
                } else {
                    "wrapping_sub"
                };
                let sign = if op == BinOp::Add { "+" } else { "-" };
                acc = self.wrapping_call(lo, acc, right, sign, name);
                continue;
            }
            acc = self.expr(lo, ExprKind::Binary(op, Box::new(acc), Box::new(right)));
        }
        Some(acc)
    }

    /// Level 2a: `*`, `/` and `%`.
    fn parse_multiplicative(&mut self) -> Option<Expr> {
        let lo = self.lo();
        let mut acc = self.parse_cast()?;
        let mut links = 0;
        loop {
            let op = match self.peek() {
                TokenKind::Punct(Punct::Star) => BinOp::Mul,
                TokenKind::Punct(Punct::Slash) => BinOp::Div,
                TokenKind::Punct(Punct::Percent) => BinOp::Rem,
                _ => break,
            };
            links += 1;
            if !self.chain_ok(links) {
                return None;
            }
            let wrapping = op == BinOp::Mul && self.peek_n(1) == TokenKind::Punct(Punct::Percent);
            self.bump();
            if wrapping {
                self.bump();
            }
            let Some(right) = self.parse_cast() else {
                break;
            };
            if wrapping {
                acc = self.wrapping_call(lo, acc, right, "*", "wrapping_mul");
                continue;
            }
            acc = self.expr(lo, ExprKind::Binary(op, Box::new(acc), Box::new(right)));
        }
        Some(acc)
    }

    /// `a +% b`: the wrapping form other languages spell `&+`. Shiba writes
    /// `a.wrapping_add(b)`, so the parse rewrites it and says so.
    fn wrapping_call(
        &mut self,
        lo: u32,
        acc: Expr,
        right: Expr,
        op: &'static str,
        name: &'static str,
    ) -> Expr {
        let span = Span::new(self.file, acc.span.lo, right.span.hi);
        let text = format!(
            "{}.{}({})",
            self.slice(acc.span),
            name,
            self.slice(right.span)
        );
        self.rust_spelling(
            "wrapping",
            span,
            &format!("`{op}%` is not an operator; `a.{name}(b)` wraps"),
            vec![Fix::replace(span, text)],
        );
        let ident = Ident::new(name, span);
        self.expr(
            lo,
            ExprKind::MethodCall(Box::new(acc), ident, None, vec![right]),
        )
    }

    /// Level 2: `as`, above prefix operators.
    fn parse_cast(&mut self) -> Option<Expr> {
        let lo = self.lo();
        let mut acc = self.parse_unary()?;
        let mut links = 0;
        while self.eat_kw(Keyword::As) {
            links += 1;
            if !self.chain_ok(links) {
                return None;
            }
            // `x as (usize) << 3` is unambiguous — the
            // parentheses close the type — so rustc accepts it.
            let parenthesised = self.at_punct(Punct::LParen);
            let Some(ty) = self.parse_type() else { break };
            // rustc reads the `<<` of `x as usize << 3` as the start of
            // `usize`'s generic arguments and refuses. shibac has no generic
            // arguments on a cast type here, so it would silently shift.
            if !parenthesised && self.at_punct(Punct::Shl) {
                let message = "`<<` here starts a type's generic arguments, not a shift";
                // The note names the receiver and the type the user
                // wrote — including every cast of a chain — not `x as usize`.
                let expr_text = self.text_of(acc.span);
                let ty_text = self.text_of(ty.span);
                let note = format!("parenthesise the cast: `({expr_text} as {ty_text}) << ...`");
                let diag = Diagnostic::error(codes::E0010, self.peek_token().span, message)
                    .with_extra("note", note.as_str());
                self.sink.emit(diag);
                return None;
            }
            acc = self.expr(lo, ExprKind::Cast(Box::new(acc), ty));
        }
        Some(acc)
    }

    /// Level 1: prefix `- ! * & &mut`.
    fn parse_unary(&mut self) -> Option<Expr> {
        // Only prefix operators recurse here; `(`-nesting is counted in `parse_expr`.
        if !matches!(
            self.peek(),
            TokenKind::Punct(Punct::Minus | Punct::Not | Punct::Star | Punct::Amp | Punct::AndAnd)
        ) {
            return self.parse_postfix();
        }
        if !self.enter() {
            return None;
        }
        let expr = self.parse_unary_inner();
        self.leave();
        expr
    }

    fn parse_unary_inner(&mut self) -> Option<Expr> {
        let lo = self.lo();
        match self.peek() {
            TokenKind::Punct(Punct::Minus) => {
                self.bump();
                let inner = self.parse_unary()?;
                Some(self.expr(lo, ExprKind::Unary(UnOp::Neg, Box::new(inner))))
            }
            TokenKind::Punct(Punct::Not) => {
                self.bump();
                let inner = self.parse_unary()?;
                Some(self.expr(lo, ExprKind::Unary(UnOp::Not, Box::new(inner))))
            }
            TokenKind::Punct(Punct::Star) => {
                self.bump();
                let inner = self.parse_unary()?;
                Some(self.expr(lo, ExprKind::Deref(Box::new(inner))))
            }
            TokenKind::Punct(Punct::Amp) => {
                self.bump();
                let mutability = self.parse_mutability();
                let inner = self.parse_unary()?;
                Some(self.expr(lo, ExprKind::Ref(mutability, Box::new(inner))))
            }
            TokenKind::Punct(Punct::AndAnd) => {
                // `&&x` is a reference to a reference.
                self.bump();
                let mutability = self.parse_mutability();
                let inner = self.parse_unary()?;
                let inner = self.expr(lo + 1, ExprKind::Ref(mutability, Box::new(inner)));
                Some(self.expr(lo, ExprKind::Ref(Mutability::Not, Box::new(inner))))
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Option<Expr> {
        let lo = self.lo();
        let mut acc = self.parse_primary()?;
        let mut links = 0;
        loop {
            links += 1;
            if !self.chain_ok(links) {
                return None;
            }
            if self.eat_punct(Punct::Dot) {
                if matches!(self.peek(), TokenKind::Int { .. }) {
                    let token = self.bump();
                    let text = token_text(self.source, &token).replace('_', "");
                    let index = text.parse().unwrap_or_else(|_| {
                        self.sink.error(
                            codes::E0007,
                            token.span,
                            format!("invalid tuple index `{text}`"),
                        );
                        0
                    });
                    acc = self.expr(lo, ExprKind::TupleField(Box::new(acc), index));
                    continue;
                }
                let Some(name) = self.expect_any_ident() else {
                    break;
                };
                // `.await` is nothing — the call already ran. Drop it, so
                // the rest of the expression type-checks.
                if name.name.as_str() == "await" {
                    let whole =
                        Span::new(name.span.file, name.span.lo.saturating_sub(1), name.span.hi);
                    self.sink.emit(
                        Diagnostic::error(
                            codes::E0755,
                            whole,
                            "shibalang has no async: a call is not awaited, it simply returns",
                        )
                        .with_fix(Fix::delete(whole)),
                    );
                    continue;
                }
                let mut turbofish = None;
                if self.at_punct(Punct::ColonColon) && self.peek_n(1) == TokenKind::Punct(Punct::Lt)
                {
                    self.bump();
                    turbofish = Some(self.parse_type_args());
                }
                if self.at_punct(Punct::LParen) {
                    let args = self.parse_call_args();
                    acc = self.expr(
                        lo,
                        ExprKind::MethodCall(Box::new(acc), name, turbofish, args),
                    );
                } else {
                    acc = self.expr(lo, ExprKind::Field(Box::new(acc), name));
                }
                continue;
            }
            if self.eat_punct(Punct::LBracket) {
                let index = self.parse_expr()?;
                self.expect(TokenKind::Punct(Punct::RBracket));
                acc = self.expr(lo, ExprKind::Index(Box::new(acc), Box::new(index)));
                continue;
            }
            if self.at_punct(Punct::LParen) {
                let args = self.parse_call_args();
                self.format_hole_spelling(&acc, &args, lo);
                let args = self.inline_format_args(&acc, args);
                acc = match self.message_call(&acc, args, lo, false) {
                    Ok(call) => call,
                    Err(args) => self.expr(lo, ExprKind::Call(Box::new(acc), args)),
                };
                self.vec_long_spelling(&acc);
                continue;
            }
            if self.at_punct(Punct::Question) {
                let mark = self.bump().span;
                if self.fmt_result {
                    self.fmt_fixes.push(Fix::delete(mark));
                    continue;
                }
                acc = self.expr(lo, ExprKind::Try(Box::new(acc)));
                continue;
            }
            break;
        }
        Some(acc)
    }

    pub(crate) fn parse_call_args(&mut self) -> Vec<Expr> {
        let saved = std::mem::replace(&mut self.no_struct_lit, false);
        let args = self.parse_call_args_inner();
        self.no_struct_lit = saved;
        args
    }

    fn parse_call_args_inner(&mut self) -> Vec<Expr> {
        let mut args = Vec::new();
        if self.expect(TokenKind::Punct(Punct::LParen)).is_none() {
            return args;
        }
        loop {
            if self.at_punct(Punct::RParen) || self.at_eof() {
                break;
            }
            match self.parse_expr() {
                Some(arg) => args.push(arg),
                None => break,
            }
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        self.expect(TokenKind::Punct(Punct::RParen));
        args
    }

    /// `name!(…)` / `name![…]` — a Rust macro spelling of a std function.
    fn parse_macro_spelling(&mut self, path: Path, lo: u32) -> Option<Expr> {
        let bang = self.bump();
        let name = match path.segments.as_slice() {
            [one] => one.name.to_string(),
            _ => String::new(),
        };
        match name.as_str() {
            "todo" | "unreachable" | "unimplemented"
                if name == "unimplemented" || !self.empty_group() =>
            {
                self.parse_abort_spelling(&name, lo, bang.span)
            }
            "write" | "writeln" => self.parse_write_spelling(&name, lo, bang.span),
            "println" | "eprintln" if self.empty_group() => {
                Some(self.parse_blank_line_spelling(path, lo, bang.span))
            }
            "println" | "print" | "eprintln" | "eprint" | "format" | "assert_eq" | "assert_ne"
            | "todo" | "unreachable" | "dbg" | "include_bytes" | "include_str" | "env"
            | "option_env" => {
                if matches!(name.as_str(), "assert_eq" | "assert_ne") {
                    let args = self.parse_call_args();
                    let callee = self.expr(lo, ExprKind::Path(path, None));
                    return match self.message_call(&callee, args, lo, true) {
                        Ok(call) => Some(call),
                        Err(args) => {
                            self.rust_spelling(
                                "macro",
                                bang.span,
                                "shiba has no macros; this is a function",
                                vec![Fix::delete(bang.span)],
                            );
                            Some(self.expr(lo, ExprKind::Call(Box::new(callee), args)))
                        }
                    };
                }
                self.rust_spelling(
                    "macro",
                    bang.span,
                    "shiba has no macros; this is a function",
                    vec![Fix::delete(bang.span)],
                );
                let args = self.parse_call_args();
                let callee = self.expr(lo, ExprKind::Path(path, None));
                self.format_hole_spelling(&callee, &args, lo);
                let args = self.inline_format_args(&callee, args);
                Some(self.expr(lo, ExprKind::Call(Box::new(callee), args)))
            }
            "debug_assert" | "debug_assert_eq" | "debug_assert_ne" => {
                self.parse_debug_assert(path, lo)
            }
            "concat" => self.parse_concat_spelling(lo, bang.span),
            "stringify" => self.parse_stringify_spelling(lo, bang.span),
            "panic" => self.parse_panic_spelling(path, lo, bang.span),
            "assert" => self.parse_assert_spelling(path, lo, bang.span),
            "vec" => self.parse_vec_spelling(lo, bang.span),
            "json" => self.parse_json_spelling(lo, bang.span),
            "matches" => self.parse_matches_spelling(lo, bang.span),
            "cfg" => self.parse_cfg_spelling(path, lo, bang.span),
            _ => {
                self.sink.emit(
                    Diagnostic::error(codes::E0013, bang.span, "shiba has no macros")
                        .with_extra("accepted", serde_json::json!(MACRO_SPELLINGS)),
                );
                self.skip_group();
                None
            }
        }
    }

    /// `println!()` is `println("")`, and `eprintln!()` likewise.
    fn parse_blank_line_spelling(&mut self, path: Path, lo: u32, bang: Span) -> Expr {
        let open = self.bump().span;
        self.expect(TokenKind::Punct(Punct::RParen));
        self.rust_spelling(
            "macro",
            bang,
            "shiba has no macros; a blank line is an empty template",
            vec![Fix::replace(bang.merge(open), "(\"\"")],
        );
        let callee = self.expr(lo, ExprKind::Path(path, None));
        let empty = Expr {
            id: self.ids.next_id(),
            span: open,
            kind: ExprKind::Lit(Lit::Str(String::new())),
        };
        self.expr(lo, ExprKind::Call(Box::new(callee), vec![empty]))
    }

    /// `debug_assert!(…)` and its `_eq`/`_ne` kin: the `assert!` they name, as
    /// a statement under `#[cfg(debug_assertions)]`, so `--release` drops it
    /// (its arguments still check). Accepted as written: no spelling.
    fn parse_debug_assert(&mut self, path: Path, lo: u32) -> Option<Expr> {
        let name = path.segments[0]
            .name
            .as_str()
            .trim_start_matches("debug_")
            .to_string();
        let span = path.segments[0].span;
        let inner = Path::new(vec![Ident::new(&name, span)], span);
        // Re-enter at the `!` with the plain name: `assert!` parses it.
        self.pos -= 1;
        let quiet = std::mem::replace(&mut self.quiet_spelling, true);
        let parsed = self.parse_macro_spelling(inner, lo);
        self.quiet_spelling = quiet;
        let assertion = parsed?;
        let whole = self.span_from(lo);
        let cfg = Attr {
            name: Ident::new("cfg", whole),
            args: vec![AttrArg {
                name: Ident::new("debug_assertions", whole),
                value: None,
                nested: Vec::new(),
                span: whole,
            }],
            span: whole,
        };
        let stmt = Stmt {
            id: self.ids.next_id(),
            span: whole,
            attrs: vec![cfg],
            kind: StmtKind::Expr(assertion),
        };
        let block = Block {
            id: self.ids.next_id(),
            span: whole,
            stmts: vec![stmt],
            tail: None,
            lead: TailLead::Free,
        };
        Some(self.expr(lo, ExprKind::Block(block)))
    }

    /// `concat!("a", 1, true)`: the literals' text as one string literal.
    fn parse_concat_spelling(&mut self, lo: u32, bang: Span) -> Option<Expr> {
        let args = self.parse_call_args();
        let whole = self.span_from(lo);
        let mut text = String::new();
        for arg in &args {
            match &arg.kind {
                ExprKind::Lit(Lit::Str(part)) => text.push_str(part),
                ExprKind::Lit(Lit::Char(c)) => text.push(*c),
                ExprKind::Lit(Lit::Bool(b)) => text.push_str(if *b { "true" } else { "false" }),
                ExprKind::Lit(Lit::Int { value, .. }) => text.push_str(&value.to_string()),
                ExprKind::Lit(Lit::Float { .. }) => {
                    let written = self.text_of(arg.span);
                    text.push_str(written.trim_end_matches("f32").trim_end_matches("f64"));
                }
                _ => {
                    self.sink.emit(Diagnostic::error(
                        codes::E0013,
                        arg.span,
                        "`concat!` takes literals only; build the string with `format(..)`",
                    ));
                    return None;
                }
            }
        }
        let quoted = format!("{text:?}");
        self.rust_spelling(
            "macro",
            bang,
            "shiba has no macros; `concat!` of literals is one string literal",
            vec![Fix::replace(whole, quoted)],
        );
        Some(self.expr(lo, ExprKind::Lit(Lit::Str(text))))
    }

    /// `stringify!(x + y)`: the source text between the parentheses, as a
    /// string literal.
    fn parse_stringify_spelling(&mut self, lo: u32, bang: Span) -> Option<Expr> {
        let open = self.lo();
        self.skip_group();
        let whole = self.span_from(lo);
        let inner = Span::new(
            whole.file,
            open + 1,
            whole.hi.saturating_sub(1).max(open + 1),
        );
        let text = self.text_of(inner).trim().to_string();
        let quoted = format!("{text:?}");
        self.rust_spelling(
            "macro",
            bang,
            "shiba has no macros; `stringify!` is a string literal",
            vec![Fix::replace(whole, quoted)],
        );
        Some(self.expr(lo, ExprKind::Lit(Lit::Str(text))))
    }

    /// `cfg!(pred)` is `cfg(pred)`: a function whose argument is a `#[cfg]`
    /// predicate, answered by the `cfg` filter — so `test`,
    /// `debug_assertions`, `feature = ".."` and the target predicates all have
    /// a value, and both branches of an `if` are still type-checked.
    ///
    /// The call is recorded in `File::cfg_bang`, so the filter and the
    /// formatter keep it the builtin even where a user item named `cfg`
    /// shadows it.
    fn parse_cfg_spelling(&mut self, path: Path, lo: u32, bang: Span) -> Option<Expr> {
        let args = self.parse_call_args();
        let callee = self.expr(lo, ExprKind::Path(path, None));
        let call = self.expr(lo, ExprKind::Call(Box::new(callee), args));
        self.cfg_bang.push(call.id);
        self.cfg_spellings.push((bang, call.id));
        Some(call)
    }

    /// `matches!(e, P)` and `matches!(e, P if g)` are
    /// `match e { P => { true } _ => { false } }`.
    fn parse_matches_spelling(&mut self, lo: u32, bang: Span) -> Option<Expr> {
        self.expect(TokenKind::Punct(Punct::LParen))?;
        let scrutinee = self.parse_expr()?;
        self.expect(TokenKind::Punct(Punct::Comma))?;
        let pat = self.parse_pattern()?;
        let guard = if self.eat_kw(Keyword::If) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        self.eat_punct(Punct::Comma);
        self.expect(TokenKind::Punct(Punct::RParen));
        let whole = self.span_from(lo);
        let guard_text = guard
            .as_ref()
            .map(|guard| format!(" if {}", self.slice(guard.span)))
            .unwrap_or_default();
        let text = format!(
            "(match {} {{ {}{guard_text} => {{ true }} _ => {{ false }} }})",
            self.slice(scrutinee.span),
            self.slice(pat.span),
        );
        self.rust_spelling(
            "macro",
            bang,
            "shiba has no macros; `matches!(e, P)` is a `match` with `true` and `false` arms",
            vec![Fix::replace(whole, text)],
        );
        let answer = |parser: &mut Self, value: bool| {
            let tail = parser.expr(lo, ExprKind::Lit(Lit::Bool(value)));
            Block {
                id: parser.ids.next_id(),
                span: whole,
                stmts: Vec::new(),
                tail: Some(Box::new(tail)),
                lead: TailLead::Free,
            }
        };
        let (yes, no) = (answer(self, true), answer(self, false));
        let wild = self.pattern(lo, PatKind::Wild);
        let arms = vec![
            Arm {
                attrs: Vec::new(),
                pat,
                guard: guard.map(Box::new),
                body: yes,
                span: whole,
                diverges: false,
                sugar: Sugar::None,
            },
            Arm {
                attrs: Vec::new(),
                pat: wild,
                guard: None,
                body: no,
                span: whole,
                diverges: false,
                sugar: Sugar::None,
            },
        ];
        Some(self.expr(lo, ExprKind::Match(Box::new(scrutinee), arms)))
    }

    /// Whether the macro's group is `()`.
    fn empty_group(&self) -> bool {
        self.peek_n(1) == TokenKind::Punct(Punct::RParen)
    }

    /// `unimplemented!()` is `todo()`; `todo!("text")`, `unreachable!("text")`
    /// and `unimplemented!("text")` are a `panic` with that message.
    fn parse_abort_spelling(&mut self, name: &str, lo: u32, bang: Span) -> Option<Expr> {
        let args = self.parse_call_args();
        let whole = self.span_from(lo);
        if args.is_empty() {
            self.rust_spelling(
                "macro",
                bang,
                "shiba has no macros; `unimplemented!()` is `todo()`",
                vec![Fix::replace(whole, "todo()")],
            );
            return Some(self.named_call(lo, whole, &["todo"], args));
        }
        let plain = args.len() == 1
            && matches!(&args[0].kind, ExprKind::Lit(Lit::Str(text)) if !named_holes(text));
        let text = if plain {
            format!("panic({})", self.args_text(&args))
        } else {
            format!("panic(&format({}))", self.format_args_text(&args))
        };
        self.rust_spelling(
            "macro",
            bang,
            &format!("shiba has no macros; `{name}` with a message is `panic`"),
            vec![Fix::replace(whole, text)],
        );
        let message = if plain {
            args
        } else {
            vec![self.as_str_of(lo, whole, args)]
        };
        Some(self.named_call(lo, whole, &["panic"], message))
    }

    /// `write!(w, "fmt {}", x)` is `w.write_fmt(&format("fmt {}", x))`, which
    /// `io::Write` and `fmt::Write` both provide; onto the function's
    /// `&mut Formatter` it is `f.write_str(&format("fmt {}", x))`. `writeln!`
    /// ends the template with `\n`.
    fn parse_write_spelling(&mut self, name: &str, lo: u32, bang: Span) -> Option<Expr> {
        let mut args = self.parse_call_args();
        let whole = self.span_from(lo);
        let newline = name == "writeln";
        let template = args.get(1).and_then(|arg| match &arg.kind {
            ExprKind::Lit(Lit::Str(text) | Lit::RawStr(text)) => Some(text.clone()),
            _ => None,
        });
        if args.is_empty()
            || (args.len() > 1 && template.is_none())
            || (args.len() == 1 && !newline)
        {
            self.sink.emit(
                Diagnostic::error(
                    codes::E0013,
                    bang,
                    format!("shiba has no macros; `{name}!` takes a writer and a template literal"),
                )
                .with_extra("accepted", serde_json::json!(MACRO_SPELLINGS)),
            );
            return None;
        }
        let mut target = args.remove(0);
        // `write!(&mut out, …)`: the method call borrows by itself.
        if let ExprKind::Ref(Mutability::Mut, inner) = target.kind {
            target = *inner;
        }
        // A captured hole (`writeln!(w, "hi {name}")`) inlines as it does for
        // `println!`: route the template through the same pass over a dummy
        // `format` callee, so `{name}` becomes an argument instead of a
        // malformed template (E0730).
        let callee = self.expr(
            lo,
            ExprKind::Path(Path::new(vec![Ident::new("format", bang)], bang), None),
        );
        let mut args = self.inline_format_args(&callee, args);
        let template = args.first().and_then(|arg| match &arg.kind {
            ExprKind::Lit(Lit::Str(text) | Lit::RawStr(text)) => Some(text.clone()),
            _ => None,
        });
        let mut texts = self
            .format_hole_texts(&args)
            .unwrap_or_else(|| args.iter().map(|arg| self.text_of(arg.span)).collect());
        if newline {
            if let (Some(first), Some(template)) = (args.first_mut(), template) {
                first.kind = ExprKind::Lit(Lit::Str(format!("{template}\n")));
                let written = &texts[0];
                texts[0] = format!("{}\\n\"", &written[..written.len().saturating_sub(1)]);
            } else {
                args.push(self.expr(lo, ExprKind::Lit(Lit::Str("\n".to_string()))));
                texts.push("\"\\n\"".to_string());
            }
        }
        let formatter = match (&target.kind, self.fmt_param) {
            (ExprKind::Path(path, None), Some(name)) => {
                matches!(path.segments.as_slice(), [one] if one.name == name)
            }
            _ => false,
        };
        let method = if formatter { "write_str" } else { "write_fmt" };
        let simple = matches!(
            target.kind,
            ExprKind::Path(..)
                | ExprKind::Field(..)
                | ExprKind::Call(..)
                | ExprKind::MethodCall(..)
                | ExprKind::Index(..)
                | ExprKind::TupleField(..)
        );
        let target_text = if simple {
            self.text_of(target.span)
        } else {
            format!("({})", self.text_of(target.span))
        };
        // A template with no hole is its own text.
        let literal = match args.as_slice() {
            [one] => {
                matches!(&one.kind, ExprKind::Lit(Lit::Str(text)) if !text.contains(['{', '}']))
            }
            _ => false,
        };
        let text = if literal {
            format!("{target_text}.{method}({})", texts[0])
        } else {
            // A `String` passes as `&str` by borrowing it.
            format!("{target_text}.{method}(&format({}))", texts.join(", "))
        };
        self.rust_spelling(
            "macro",
            bang,
            &format!("shiba has no macros; `{name}!` is `{method}` of a `format`"),
            vec![Fix::replace(whole, text)],
        );
        let viewed = if literal {
            args.remove(0)
        } else {
            let text = self.named_call(lo, whole, &["format"], args);
            self.expr(lo, ExprKind::Ref(Mutability::Not, Box::new(text)))
        };
        Some(self.expr(
            lo,
            ExprKind::MethodCall(
                Box::new(target),
                Ident::new(method, whole),
                None,
                vec![viewed],
            ),
        ))
    }

    /// `panic!("text")` is `panic("text")`; a template with arguments becomes
    /// `panic(&format(…))`.
    fn parse_panic_spelling(&mut self, path: Path, lo: u32, bang: Span) -> Option<Expr> {
        let args = self.parse_call_args();
        let whole = self.span_from(lo);
        let plain = args.len() == 1
            && matches!(&args[0].kind, ExprKind::Lit(Lit::Str(text)) if !text.contains(['{', '}']));
        if args.is_empty() {
            const SAYS: &str = "explicit panic";
            self.rust_spelling(
                "macro",
                bang,
                "shiba has no macros; `panic` takes a `&str`",
                vec![Fix::replace(whole, format!("panic(\"{SAYS}\")"))],
            );
            let says = self.expr(lo, ExprKind::Lit(Lit::Str(SAYS.to_string())));
            return Some(self.call_path(lo, path, vec![says]));
        }
        // A brace is a template's: `panic!("{{")` prints `{`.
        if plain {
            self.rust_spelling(
                "macro",
                bang,
                "shiba has no macros; this is a function",
                vec![Fix::delete(bang)],
            );
            return Some(self.call_path(lo, path, args));
        }
        let text = format!("panic(&format({}))", self.format_args_text(&args));
        self.rust_spelling(
            "macro",
            bang,
            "shiba has no macros; `panic` takes a `&str`",
            vec![Fix::replace(whole, text)],
        );
        let message = self.as_str_of(lo, whole, args);
        Some(self.call_path(lo, path, vec![message]))
    }

    /// `assert!(c)` is `assert(c)`; `assert!(c, …)` formats its message.
    fn parse_assert_spelling(&mut self, path: Path, lo: u32, bang: Span) -> Option<Expr> {
        let before = self.spellings;
        let mut args = self.parse_call_args();
        let whole = self.span_from(lo);
        if args.is_empty() {
            self.rust_spelling(
                "macro",
                bang,
                "shiba has no macros; this is a function",
                vec![Fix::delete(bang)],
            );
            return Some(self.call_path(lo, path, args));
        }
        if let [condition] = args.as_slice() {
            let mut fixes = vec![Fix::delete(bang)];
            // A condition `fmt` rewrites keeps its text as the message.
            let message = if self.spellings == before {
                self.condition_message(condition)
            } else {
                let end = Span::new(self.file, condition.span.hi, condition.span.hi);
                let (written, message) = self.written_message(condition.span, lo, whole);
                fixes.push(Fix::insert(end, format!(", {written}")));
                message
            };
            args.push(message);
            self.rust_spelling(
                "macro",
                bang,
                "shiba has no macros; this is a function",
                fixes,
            );
            return Some(self.call_path(lo, path, args));
        }
        let rest = args[1..].to_vec();
        let text = format!(
            "assert({}, &format({}))",
            self.text_of(args[0].span),
            self.format_args_text(&rest)
        );
        let message = self.as_str_of(lo, whole, rest);
        self.rust_spelling(
            "macro",
            bang,
            "shiba has no macros; `assert` takes a message",
            vec![Fix::replace(whole, text)],
        );
        let condition = args[0].clone();
        Some(self.call_path(lo, path, vec![condition, message]))
    }

    /// `vec![]` is `Vec::new()` (`W0006`); `vec![a, b]` builds
    /// `Vec::from([a, b])` and `vec![x; n]` `Vec::from_elem(x, n)`, canonical.
    fn parse_vec_spelling(&mut self, lo: u32, bang: Span) -> Option<Expr> {
        self.expect(TokenKind::Punct(Punct::LBracket))?;
        if self.eat_punct(Punct::RBracket) {
            let whole = self.span_from(lo);
            self.rust_spelling(
                "macro",
                bang,
                "shiba has no macros; `vec![]` is `Vec::new()`",
                vec![Fix::replace(whole, "Vec::new()")],
            );
            return Some(self.named_call(lo, whole, &["Vec", "new"], Vec::new()));
        }
        let first = self.parse_element()?;
        if self.eat_punct(Punct::Semi) {
            let count = self.parse_expr()?;
            self.expect(TokenKind::Punct(Punct::RBracket));
            let whole = self.span_from(lo);
            return Some(self.named_call(lo, whole, &["Vec", "from_elem"], vec![first, count]));
        }
        let mut items = vec![first];
        while self.eat_punct(Punct::Comma) {
            if self.at_punct(Punct::RBracket) {
                break;
            }
            match self.parse_expr() {
                Some(item) => items.push(item),
                None => break,
            }
        }
        self.expect(TokenKind::Punct(Punct::RBracket));
        let whole = self.span_from(lo);
        // By value, so the elements move in (no `Clone`) and each coerces to
        // the expected element type (`Box<dyn T>`).
        let array = self.expr(lo, ExprKind::Array(items));
        Some(self.named_call(lo, whole, &["Vec", "from"], vec![array]))
    }

    /// `W0006` `vec`: a written `Vec::from([a, b])`, all-literal
    /// `Vec::from(&[a, b])` or `Vec::from_elem(x, n)` is `vec![..]`.
    fn vec_long_spelling(&mut self, call: &Expr) {
        let ExprKind::Call(callee, args) = &call.kind else {
            return;
        };
        let text = match shiba_ast::vec_spelling(callee, args) {
            Some(shiba_ast::VecSpelling::List(_, items)) => {
                let items: Vec<String> = items.iter().map(|item| self.text_of(item.span)).collect();
                format!("vec![{}]", items.join(", "))
            }
            Some(shiba_ast::VecSpelling::Elem(value, count)) => {
                format!(
                    "vec![{}; {}]",
                    self.text_of(value.span),
                    self.text_of(count.span)
                )
            }
            None => return,
        };
        self.rust_spelling(
            "vec",
            call.span,
            "a vector literal is written `vec![..]`",
            vec![Fix::replace(call.span, text)],
        );
    }

    /// `W0006` `format-hole`: a plain identifier a `std::fmt` call passes to
    /// a positional hole is written in it (`println("{}", x)` is
    /// `println("{x}")`); other arguments stay, in order.
    fn format_hole_spelling(&mut self, callee: &Expr, args: &[Expr], lo: u32) {
        if !shiba_ast::is_format_callee(callee) {
            return;
        }
        let Some(texts) = self.format_hole_texts(args) else {
            return;
        };
        // The arguments alone, so a `println!`'s own fix does not overlap.
        let last = args.last().map_or(callee.span, |arg| arg.span);
        self.rust_spelling(
            "format-hole",
            self.span_from(lo),
            "a plain name goes in its format hole: `\"{x}\"`, not `\"{}\", x`",
            vec![Fix::replace(args[0].span.merge(last), texts.join(", "))],
        );
    }

    /// The source text of a template and its arguments with each plain
    /// identifier moved into its hole; `None` when none moves.
    fn format_hole_texts(&self, args: &[Expr]) -> Option<Vec<String>> {
        let (template, rest) = args.split_first()?;
        let ExprKind::Lit(Lit::Str(value)) = &template.kind else {
            return None;
        };
        let names: Vec<Option<&str>> = rest.iter().map(shiba_ast::format_hole_name).collect();
        if names.iter().all(Option::is_none) {
            return None;
        }
        let text = shiba_ast::fill_format_holes(self.slice(template.span), true, &names)?;
        let filled = shiba_ast::fill_format_holes(value, false, &names)?;
        if shiba_lexer::literal::decode_string(&text).as_ref() != Some(&filled) {
            return None;
        }
        let mut texts = vec![text];
        for (arg, name) in rest.iter().zip(&names) {
            if name.is_none() {
                texts.push(self.text_of(arg.span));
            }
        }
        Some(texts)
    }

    /// [`Self::args_text`] of a `format` call's arguments, in canonical form.
    fn format_args_text(&self, args: &[Expr]) -> String {
        match self.format_hole_texts(args) {
            Some(texts) => texts.join(", "),
            None => self.args_text(args),
        }
    }

    /// `json!(v)`, canonical, is `std::json::Value` built from `v`: `{"k": e}`
    /// an `Object::from` of pairs, `[a, b]` a `Value::Array`, `null`
    /// `Value::Null`, anything else `e.to_json()`. Keys are string literals.
    /// `json!{..}` is `W0006` for `json!({..})`.
    fn parse_json_spelling(&mut self, lo: u32, bang: Span) -> Option<Expr> {
        let brace = self.at_punct(Punct::LBrace);
        if !brace {
            self.expect(TokenKind::Punct(Punct::LParen))?;
        }
        let mut ok = true;
        let mut value = self.json_value(&mut ok)?;
        if !brace {
            self.expect(TokenKind::Punct(Punct::RParen));
        }
        let whole = self.span_from(lo);
        if brace && ok {
            let text = format!("json!({})", self.text_of(value.span));
            self.rust_spelling(
                "macro",
                bang,
                "a JSON literal is written `json!({..})`",
                vec![Fix::replace(whole, text)],
            );
        }
        value.span = whole;
        self.json.push(value.id);
        Some(value)
    }

    /// One `json!` value.
    fn json_value(&mut self, ok: &mut bool) -> Option<Expr> {
        const VALUE: [&str; 3] = ["std", "json", "Value"];
        let lo = self.lo();
        let at = self.peek_token().span;
        let span = |me: &Self| me.span_from(lo);
        let close = |kind: TokenKind| {
            matches!(
                kind,
                TokenKind::Punct(Punct::Comma | Punct::RBracket | Punct::RBrace | Punct::RParen)
            )
        };
        if self.at_punct(Punct::LBrace) {
            self.bump();
            let mut pairs = Vec::new();
            loop {
                self.skip_newlines();
                if self.at_punct(Punct::RBrace) || self.at_eof() {
                    break;
                }
                let key_lo = self.lo();
                let Some(key) = (if self.at(TokenKind::Str) {
                    self.parse_lit()
                } else {
                    None
                }) else {
                    *ok = false;
                    let key_span = self.peek_token().span;
                    self.sink.emit(
                        Diagnostic::error(
                            codes::E0013,
                            key_span,
                            "`json!` keys must be string literals",
                        )
                        .with_extra("accepted", serde_json::json!(MACRO_SPELLINGS)),
                    );
                    self.skip_json_entry();
                    self.eat_punct(Punct::Comma);
                    continue;
                };
                let key = self.expr(key_lo, ExprKind::Lit(key));
                self.expect(TokenKind::Punct(Punct::Colon));
                self.skip_newlines();
                let value = self.json_value(ok)?;
                self.skip_newlines();
                pairs.push(self.expr(key_lo, ExprKind::Tuple(vec![key, value])));
                if !self.eat_punct(Punct::Comma) {
                    break;
                }
            }
            self.skip_newlines();
            self.expect(TokenKind::Punct(Punct::RBrace));
            let whole = span(self);
            let call = if pairs.is_empty() {
                self.named_call(lo, whole, &["std", "json", "Object", "new"], Vec::new())
            } else {
                let array = self.expr(lo, ExprKind::Array(pairs));
                self.named_call(lo, whole, &["std", "json", "Object", "from"], vec![array])
            };
            let mut path = VALUE.to_vec();
            path.push("Object");
            return Some(self.named_call(lo, whole, &path, vec![call]));
        }
        if self.at_punct(Punct::LBracket) {
            self.bump();
            let mut items = Vec::new();
            loop {
                self.skip_newlines();
                if self.at_punct(Punct::RBracket) || self.at_eof() {
                    break;
                }
                let item = self.json_value(ok)?;
                self.skip_newlines();
                items.push(item);
                if !self.eat_punct(Punct::Comma) {
                    break;
                }
            }
            self.skip_newlines();
            self.expect(TokenKind::Punct(Punct::RBracket));
            let whole = span(self);
            let call = if items.is_empty() {
                self.named_call(lo, whole, &["Vec", "new"], Vec::new())
            } else {
                let array = self.expr(lo, ExprKind::Array(items));
                self.named_call(lo, whole, &["Vec", "from"], vec![array])
            };
            let mut path = VALUE.to_vec();
            path.push("Array");
            return Some(self.named_call(lo, whole, &path, vec![call]));
        }
        let mut ahead = 1;
        while self.peek_n(ahead) == TokenKind::Newline {
            ahead += 1;
        }
        if self.text_of(at) == "null" && close(self.peek_n(ahead)) {
            self.bump();
            let whole = span(self);
            let mut idents: Vec<Ident> = VALUE.iter().map(|n| Ident::new(n, whole)).collect();
            idents.push(Ident::new("Null", whole));
            return Some(self.expr(lo, ExprKind::Path(Path::new(idents, whole), None)));
        }
        let inner = self.parse_expr()?;
        let whole = span(self);
        let call = ExprKind::MethodCall(
            Box::new(inner),
            Ident::new("to_json", whole),
            None,
            Vec::new(),
        );
        Some(self.expr(lo, call))
    }

    /// Skip to the `,` or `}` that ends a `json!` entry.
    fn skip_json_entry(&mut self) {
        let mut depth = 0usize;
        while !self.at_eof() {
            match self.peek() {
                TokenKind::Punct(Punct::Comma | Punct::RBrace) if depth == 0 => return,
                TokenKind::Punct(Punct::LParen | Punct::LBracket | Punct::LBrace) => depth += 1,
                TokenKind::Punct(Punct::RParen | Punct::RBracket | Punct::RBrace) => {
                    depth = depth.saturating_sub(1);
                }
                _ => {}
            }
            self.bump();
        }
    }

    /// The source text of `span`, for a fix that keeps the user's arguments.
    fn text_of(&self, span: Span) -> String {
        let (lo, hi) = (span.lo as usize, span.hi as usize);
        self.source.get(lo..hi).unwrap_or_default().to_string()
    }

    /// The message naming the condition at `span`, as source and as built.
    fn written_message(&mut self, span: Span, lo: u32, whole: Span) -> (String, Expr) {
        let mut text = format!("assertion failed: {}", self.text_of(span));
        let braces = text.contains(['{', '}']);
        if braces {
            text = text.replace('{', "{{").replace('}', "}}");
        }
        let mut quoted = String::from("\"");
        for ch in text.chars() {
            match ch {
                '\\' => quoted.push_str("\\\\"),
                '"' => quoted.push_str("\\\""),
                '\n' => quoted.push_str("\\n"),
                '\r' => quoted.push_str("\\r"),
                '\t' => quoted.push_str("\\t"),
                _ => quoted.push(ch),
            }
        }
        quoted.push('"');
        let literal = self.expr(lo, ExprKind::Lit(Lit::Str(text)));
        if braces {
            let message = self.as_str_of(lo, whole, vec![literal]);
            (format!("&format({quoted})"), message)
        } else {
            (quoted, literal)
        }
    }

    /// `assert(cond)` names its own condition, as Rust's `assert!`
    /// does; the message is the condition's source text, so it takes the
    /// span `fmt` reads as "not written".
    fn condition_message(&mut self, condition: &Expr) -> Expr {
        let message = format!("assertion failed: {}", self.text_of(condition.span));
        let at = condition.span.hi;
        Expr {
            id: self.ids.next_id(),
            span: Span::new(condition.span.file, at, at),
            kind: ExprKind::Lit(Lit::Str(message)),
        }
    }

    fn args_text(&self, args: &[Expr]) -> String {
        args.iter()
            .map(|arg| self.text_of(arg.span))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// `panic("{} {x}", a)`, `assert(c, "{}", a)`, `assert_eq(a, b, "{}", c)`
    /// and `assert_ne(..)`: a message with Rust's format shapes is the
    /// `W0006` `message-format` spelling of `&format(..)`. The
    /// assertions bind both sides once, as Rust's macros do, and report them.
    fn message_call(
        &mut self,
        callee: &Expr,
        mut args: Vec<Expr>,
        lo: u32,
        bang: bool,
    ) -> Result<Expr, Vec<Expr>> {
        let ExprKind::Path(path, None) = &callee.kind else {
            return Err(args);
        };
        let [one] = path.segments.as_slice() else {
            return Err(args);
        };
        let at = match one.name.as_str() {
            "panic" => 0,
            "assert" => 1,
            "assert_eq" | "assert_ne" => 2,
            _ => return Err(args),
        };
        if at == 1 && args.len() == 1 {
            let literal = self.condition_message(&args[0]);
            args.push(literal);
            return Ok(self.expr(lo, ExprKind::Call(Box::new(callee.clone()), args)));
        }
        // `assert_eq(a, b, "message")` takes its message as Rust's does.
        // A third argument that is no template is the message itself.
        let msg_expr = at == 2 && args.len() == 3;
        let formats = match args.get(at).map(|arg| &arg.kind) {
            Some(ExprKind::Lit(Lit::Str(text) | Lit::RawStr(text))) => {
                args.len() > at + 1 || named_holes(text) || at == 2
            }
            Some(_) => msg_expr,
            None => false,
        };
        let msg_expr =
            msg_expr && !matches!(args[2].kind, ExprKind::Lit(Lit::Str(_) | Lit::RawStr(_)));
        if !formats {
            return Err(args);
        }
        let whole = self.span_from(lo);
        let rest = args.split_off(at);
        let rest_text = self.format_args_text(&rest);
        let span = rest[0]
            .span
            .merge(rest.last().map_or(rest[0].span, |last| last.span));
        if at < 2 {
            self.rust_spelling(
                "message-format",
                span,
                "a message is a `&str`; a template with arguments is `&format(..)`",
                vec![Fix::replace(span, format!("&format({rest_text})"))],
            );
            let message = self.as_str_of(lo, span, rest);
            args.push(message);
            return Ok(self.expr(lo, ExprKind::Call(Box::new(callee.clone()), args)));
        }
        let eq = one.name.as_str() == "assert_eq";
        let op = if eq { "==" } else { "!=" };
        let template =
            format!("assertion `left {op} right` failed: {{}}\n  left: {{:?}}\n right: {{:?}}");
        // `assert_eq(a, b, m)` is canonical; only the macro spelling is a fix.
        if bang {
            let (text, message) = if msg_expr {
                (
                    format!(
                        "{}({}, {}, {rest_text})",
                        one.name,
                        self.text_of(args[0].span),
                        self.text_of(args[1].span)
                    ),
                    "shiba has no macros; this is a function",
                )
            } else {
                let text = format!(
                    "match (&{}, &{}) {{ (left, right) => {{ assert(*left {op} *right, &format(\"{}\", format({rest_text}), left, right)) }} }}",
                    self.text_of(args[0].span),
                    self.text_of(args[1].span),
                    template.replace('\n', "\\n"),
                );
                (
                    text,
                    "shiba has no macros; `assert_eq` with a message is a `match` and `assert`",
                )
            };
            self.rust_spelling(
                "message-format",
                whole,
                message,
                vec![Fix::replace(whole, text)],
            );
        }
        let name = |parser: &mut Self, name: &str| {
            let path = Path::new(vec![Ident::new(name, whole)], whole);
            parser.expr(lo, ExprKind::Path(path, None))
        };
        let bind = |parser: &mut Self, name: &str| {
            parser.pattern(
                lo,
                PatKind::Bind(ByRef::No, Mutability::Not, Ident::new(name, whole), None),
            )
        };
        let mut sides = args.into_iter();
        let (left, right) = (
            sides.next().expect("two sides"),
            sides.next().expect("two sides"),
        );
        let left = self.expr(lo, ExprKind::Ref(Mutability::Not, Box::new(left)));
        let right = self.expr(lo, ExprKind::Ref(Mutability::Not, Box::new(right)));
        let format = name(self, "format");
        let user = if msg_expr {
            rest.into_iter().next().expect("one message")
        } else {
            let rest = self.inline_format_args(&format, rest);
            self.expr(lo, ExprKind::Call(Box::new(format), rest))
        };
        let scrutinee = self.expr(lo, ExprKind::Tuple(vec![left, right]));
        let pats = vec![bind(self, "left"), bind(self, "right")];
        let pat = self.pattern(lo, PatKind::Tuple(pats));
        // Rust's macro compares `*left == *right`.
        let (l, r) = (name(self, "left"), name(self, "right"));
        let l = self.expr(lo, ExprKind::Deref(Box::new(l)));
        let r = self.expr(lo, ExprKind::Deref(Box::new(r)));
        let binop = if eq { BinOp::Eq } else { BinOp::Ne };
        let cond = self.expr(lo, ExprKind::Binary(binop, Box::new(l), Box::new(r)));
        let lit = self.expr(lo, ExprKind::Lit(Lit::Str(template)));
        let report = vec![lit, user, name(self, "left"), name(self, "right")];
        let report = self.as_str_of(lo, whole, report);
        let assert = self.named_call(lo, whole, &["assert"], vec![cond, report]);
        let body = Block {
            id: self.ids.next_id(),
            span: whole,
            stmts: Vec::new(),
            tail: Some(Box::new(assert)),
            lead: TailLead::Free,
        };
        let arm = Arm {
            attrs: Vec::new(),
            pat,
            guard: None,
            body,
            span: whole,
            diverges: false,
            sugar: Sugar::Assert { eq, expr: msg_expr },
        };
        Ok(self.expr(lo, ExprKind::Match(Box::new(scrutinee), vec![arm])))
    }

    /// `&format(args)`, as the fix writes it.
    fn as_str_of(&mut self, lo: u32, span: Span, args: Vec<Expr>) -> Expr {
        let path = Path::new(vec![Ident::new("format", span)], span);
        let callee = self.expr(lo, ExprKind::Path(path, None));
        // `assert!(c, "{x}")`: the template's names are arguments.
        let args = self.inline_format_args(&callee, args);
        let call = self.expr(lo, ExprKind::Call(Box::new(callee), args));
        self.expr(lo, ExprKind::Ref(Mutability::Not, Box::new(call)))
    }

    /// `println("{name} {total:.2}")`, Rust's inline format argument, builds
    /// `println("{} {:.2}", name, total)`; canonical unless a `{0}` or
    /// `width$` index makes it `W0006`. Only a `std::fmt` function's name
    /// with a literal template is rewritten.
    /// Rust's named format arguments, `format("{x}-{y}", x = 1, y = 2)`.
    ///
    /// The named arguments are folded into positional ones and the template's
    /// `{name}` holes into the indices they land on, so everything after the
    /// parser sees a plain indexed template (`{0}`, `{1}`). A named argument
    /// takes the index after the positional ones, in the order written, as in
    /// Rust; a named argument can therefore also be used positionally by
    /// index. `None` when the call writes no named argument.
    fn named_format_args(&mut self, args: &[Expr], is_fmt: bool) -> Option<Vec<Expr>> {
        if !is_fmt || args.len() < 2 {
            return None;
        }
        let raw = matches!(args[0].kind, ExprKind::Lit(Lit::RawStr(_)));
        let template = match &args[0].kind {
            ExprKind::Lit(Lit::Str(text) | Lit::RawStr(text)) => text.clone(),
            _ => return None,
        };
        let span = args[0].span;
        let mut named: Vec<(String, Expr)> = Vec::new();
        let mut positional: Vec<Expr> = Vec::new();
        let mut seen_named = false;
        for arg in args.iter().skip(1).cloned() {
            let is_named = match &arg.kind {
                ExprKind::Assign(AssignOp::Assign, lhs, _) => match &lhs.kind {
                    ExprKind::Path(path, None) => matches!(path.segments.as_slice(), [one]
                        if shiba_ast::format_hole_ident(one.name.as_str())),
                    _ => false,
                },
                _ => false,
            };
            if !is_named {
                if seen_named {
                    // Rust: no positional argument after a named one.
                    self.sink.emit(Diagnostic::error(
                        codes::E0754,
                        arg.span,
                        "a positional format argument cannot follow a named one; \
                         write `name = value` for every argument after the first named one",
                    ));
                    return None;
                }
                positional.push(arg);
                continue;
            }
            seen_named = true;
            let ExprKind::Assign(_, lhs, _) = &arg.kind else {
                unreachable!("checked above")
            };
            let ExprKind::Path(path, None) = &lhs.kind else {
                unreachable!("checked above")
            };
            let name = path.segments[0].name.to_string();
            if named.iter().any(|(known, _)| *known == name) {
                self.sink.emit(Diagnostic::error(
                    codes::E0754,
                    arg.span,
                    format!("the format argument `{name}` is named twice"),
                ));
                return None;
            }
            named.push((name, arg));
        }
        if named.is_empty() {
            return None;
        }
        let base = positional.len();
        let map: Vec<(String, usize)> = named
            .iter()
            .enumerate()
            .map(|(at, (name, _))| (name.clone(), base + at))
            .collect();
        // Holes the map does not name are locals, exactly as in the plain
        // inline pass; they take the indices after the named arguments.
        let (value, used, locals) = substitute_named_holes(&template, &map, base + named.len());
        // Every named argument must reach a hole. A `{N}` / `{:N$}` index that
        // lands on a named argument uses it positionally, as Rust allows.
        let indexed = indexed_holes(&template);
        let mut reported = false;
        for (at, (name, arg)) in named.iter().enumerate() {
            let by_index = indexed.contains(&(base + at));
            if !used.contains(name) && !by_index && !reported {
                reported = true;
                self.sink.emit(Diagnostic::error(
                    codes::E0754,
                    arg.span,
                    format!("the named format argument `{name}` is never used by the template"),
                ));
            }
        }
        let mut out = vec![Expr {
            id: self.ids.next_id(),
            span,
            kind: ExprKind::Lit(if raw {
                Lit::RawStr(value)
            } else {
                Lit::Str(value)
            }),
        }];
        out.extend(positional);
        for (_, arg) in named {
            let ExprKind::Assign(_, _, value) = arg.kind else {
                unreachable!("a named argument is an assignment")
            };
            out.push(*value);
        }
        for name in &locals {
            let path = Path::new(vec![Ident::new(name, span)], span);
            out.push(Expr {
                id: self.ids.next_id(),
                span,
                kind: ExprKind::Path(path, None),
            });
        }
        Some(out)
    }

    fn inline_format_args(&mut self, callee: &Expr, args: Vec<Expr>) -> Vec<Expr> {
        let ExprKind::Path(path, None) = &callee.kind else {
            return args;
        };
        let is_fmt = matches!(
            path.segments.as_slice(),
            [one] if matches!(
                one.name.as_str(),
                "format" | "print" | "println" | "eprint" | "eprintln"
            )
        );
        // Rust's named format arguments, `format("{x}", x = 1)`. The
        // template comes back with each named hole as its index and the values
        // folded into positional arguments, so the inline-hole pass below still
        // resolves any `{local}` the template also mentions.
        if let Some(rewritten) = self.named_format_args(&args, is_fmt) {
            return rewritten;
        }
        let Some(first) = args.first() else {
            return args;
        };
        let (ExprKind::Lit(Lit::Str(template) | Lit::RawStr(template)), true) =
            (&first.kind, is_fmt)
        else {
            return args;
        };
        // A raw template interpolates as a plain one does.
        let raw = matches!(first.kind, ExprKind::Lit(Lit::RawStr(_)));
        let lit = |value: String| {
            if raw {
                Lit::RawStr(value)
            } else {
                Lit::Str(value)
            }
        };
        let written = self.slice(first.span);
        if explicit_index(template) {
            // `{0}` or `{:1$}` counts the arguments as written, so a named
            // one goes after them and its hole names the index.
            let base = args.len() - 1;
            let (value, names) = dollar_names(template, base, true);
            let (source, source_names) = dollar_names(written, base, true);
            if names.is_empty() || names != source_names {
                return args;
            }
            let span = first.span;
            let whole = span.merge(args.last().map_or(span, |last| last.span));
            let mut out = vec![Expr {
                id: self.ids.next_id(),
                span,
                kind: ExprKind::Lit(lit(value)),
            }];
            let mut texts = vec![source];
            for arg in args.into_iter().skip(1) {
                texts.push(self.slice(arg.span).to_string());
                out.push(arg);
            }
            for name in &names {
                let path = Path::new(vec![Ident::new(name, span)], span);
                out.push(Expr {
                    id: self.ids.next_id(),
                    span,
                    kind: ExprKind::Path(path, None),
                });
                texts.push(name.clone());
            }
            self.rust_spelling(
                "inline-format-arg",
                span,
                "a format hole's value is an argument, not a name in the template",
                vec![Fix::replace(whole, texts.join(", "))],
            );
            return out;
        }
        let Some(value) = inline_holes(template, false) else {
            return args;
        };
        // When the written text hides a brace (`\u{7d}`), the fix
        // spells the value out instead.
        let source = match inline_holes(written, !raw) {
            Some(source) if source.1 == value.1 => source,
            _ => (format!("{:?}", value.0), value.1.clone()),
        };
        // `{:width$}` names a variable too: it becomes an argument after the
        // others, and the hole names its index.
        let base = args.len() - 1 + value.1.iter().flatten().count();
        let (value_text, widths) = dollar_names(&value.0, base, false);
        let (source_text, _) = dollar_names(&source.0, base, false);
        if value.1.iter().all(Option::is_none) && widths.is_empty() {
            return args;
        }
        let (value, source) = ((value_text, value.1), (source_text, source.1));
        let span = first.span;
        let whole = span.merge(args.last().map_or(span, |last| last.span));
        let mut rest = args.into_iter().skip(1);
        let mut out = vec![Expr {
            id: self.ids.next_id(),
            span,
            kind: ExprKind::Lit(lit(value.0)),
        }];
        let mut texts = vec![source.0];
        for name in &value.1 {
            match name {
                Some(name) => {
                    let path = Path::new(vec![Ident::new(name, span)], span);
                    out.push(Expr {
                        id: self.ids.next_id(),
                        span,
                        kind: ExprKind::Path(path, None),
                    });
                    texts.push(name.clone());
                }
                None => {
                    if let Some(arg) = rest.next() {
                        texts.push(self.slice(arg.span).to_string());
                        out.push(arg);
                    }
                }
            }
        }
        for arg in rest {
            texts.push(self.slice(arg.span).to_string());
            out.push(arg);
        }
        for name in &widths {
            let path = Path::new(vec![Ident::new(name, span)], span);
            out.push(Expr {
                id: self.ids.next_id(),
                span,
                kind: ExprKind::Path(path, None),
            });
            texts.push(name.clone());
        }
        // A named hole is canonical; a `width$` name is an index.
        if !widths.is_empty() {
            self.rust_spelling(
                "inline-format-arg",
                span,
                "a `width$` name is an argument's index, not a name in the template",
                vec![Fix::replace(whole, texts.join(", "))],
            );
        }
        out
    }

    /// `Ok(())`: what Rust's `fmt` returns.
    pub(crate) fn at_ok_unit(&self) -> bool {
        self.at(TokenKind::TypeIdent)
            && token_text(self.source, self.peek_token()) == "Ok"
            && self.peek_n(1) == TokenKind::Punct(Punct::LParen)
            && self.peek_n(2) == TokenKind::Punct(Punct::LParen)
            && self.peek_n(3) == TokenKind::Punct(Punct::RParen)
            && self.peek_n(4) == TokenKind::Punct(Punct::RParen)
    }

    fn call_path(&mut self, lo: u32, path: Path, args: Vec<Expr>) -> Expr {
        let callee = self.expr(lo, ExprKind::Path(path, None));
        self.expr(lo, ExprKind::Call(Box::new(callee), args))
    }

    fn named_call(&mut self, lo: u32, span: Span, segments: &[&str], args: Vec<Expr>) -> Expr {
        let idents: Vec<Ident> = segments.iter().map(|name| Ident::new(name, span)).collect();
        self.call_path(lo, Path::new(idents, span), args)
    }

    /// Consume a `(…)` or `[…]` group after a macro name, for recovery.
    fn skip_group(&mut self) {
        let close = match self.peek() {
            TokenKind::Punct(Punct::LParen) => Punct::RParen,
            TokenKind::Punct(Punct::LBracket) => Punct::RBracket,
            _ => return,
        };
        self.bump();
        let mut depth = 0usize;
        loop {
            match self.peek() {
                TokenKind::Eof => return,
                TokenKind::Punct(Punct::LParen | Punct::LBracket) => {
                    depth += 1;
                    self.bump();
                }
                TokenKind::Punct(Punct::RParen | Punct::RBracket) => {
                    let closes = depth == 0 && self.at_punct(close);
                    depth = depth.saturating_sub(1);
                    self.bump();
                    if closes {
                        return;
                    }
                }
                _ => {
                    self.bump();
                }
            }
        }
    }

    fn parse_primary(&mut self) -> Option<Expr> {
        let lo = self.lo();
        match self.peek() {
            TokenKind::Int { .. }
            | TokenKind::Float { .. }
            | TokenKind::Str
            | TokenKind::RawStr
            | TokenKind::ByteStr
            | TokenKind::Char
            | TokenKind::Kw(Keyword::True | Keyword::False) => {
                let token = self.bump();
                Some(self.expr(lo, ExprKind::Lit(self.lit_from_token(&token)?)))
            }
            TokenKind::Punct(Punct::LParen) => self.parse_paren_expr(lo),
            TokenKind::Punct(Punct::LBracket) => self.parse_array_expr(lo),
            // A destructuring assignee; resolve rejects it elsewhere.
            TokenKind::Punct(Punct::Underscore) => {
                self.bump();
                Some(self.expr(lo, ExprKind::Underscore))
            }
            TokenKind::Punct(Punct::LBrace) => {
                let block = self.parse_block()?;
                Some(self.expr(lo, ExprKind::Block(block)))
            }
            TokenKind::Kw(Keyword::If) => self.parse_if(),
            TokenKind::Kw(Keyword::Let) if self.let_head => {
                let span = self.peek_token().span;
                self.let_under_or(span);
                None
            }
            TokenKind::Kw(Keyword::Match) => self.parse_match(),
            TokenKind::Kw(Keyword::Loop | Keyword::While | Keyword::For) => {
                self.parse_loop_expr(None, lo)
            }
            TokenKind::Lifetime => {
                let label = self.parse_label()?;
                self.expect(TokenKind::Punct(Punct::Colon));
                self.parse_loop_expr(Some(label), lo)
            }
            TokenKind::Kw(Keyword::Return) => {
                let keyword = self.bump().span;
                if self.fmt_result && self.at_ok_unit() {
                    for _ in 0..5 {
                        self.bump();
                    }
                    let value = Span::new(keyword.file, keyword.hi, self.prev_hi());
                    self.fmt_fixes.push(Fix::delete(value));
                    return Some(self.expr(lo, ExprKind::Return(None)));
                }
                let value = if self.at_expr_start() {
                    self.parse_expr().map(Box::new)
                } else {
                    None
                };
                Some(self.expr(lo, ExprKind::Return(value)))
            }
            TokenKind::Kw(Keyword::Break) => {
                self.bump();
                let label = if self.at(TokenKind::Lifetime) {
                    self.parse_label()
                } else {
                    None
                };
                let value = if self.at_expr_start() {
                    self.parse_expr().map(Box::new)
                } else {
                    None
                };
                Some(self.expr(lo, ExprKind::Break(label, value)))
            }
            TokenKind::Kw(Keyword::Continue) => {
                self.bump();
                let label = if self.at(TokenKind::Lifetime) {
                    self.parse_label()
                } else {
                    None
                };
                Some(self.expr(lo, ExprKind::Continue(label)))
            }
            TokenKind::Kw(Keyword::Unsafe) => {
                self.bump();
                let block = self.parse_block()?;
                Some(self.expr(lo, ExprKind::Unsafe(block)))
            }
            TokenKind::Kw(Keyword::Fn) => self.parse_closure(false, lo),
            // `async { … }` / `async move { … }` — reported, not
            // rewritten: a block is not an expression the fix can drop.
            TokenKind::Ident if self.at_contextual("async") => {
                let span = self.bump().span;
                if self.at_contextual("move") {
                    self.bump();
                }
                self.sink.emit(
                    Diagnostic::error(
                        codes::E0755,
                        span,
                        "shibalang has no async: an `async` block is a plain block; use `std::thread::spawn` when the work must run beside the caller, or a closure when it must run later",
                    ),
                );
                let block = self.parse_block()?;
                Some(self.expr(lo, ExprKind::Block(block)))
            }
            TokenKind::Ident
                if self.at_contextual("move")
                    && matches!(self.peek_n(1), TokenKind::Punct(Punct::Pipe | Punct::OrOr)) =>
            {
                self.bump();
                self.parse_closure_spelling(true, lo)
            }
            TokenKind::Ident
                if self.at_contextual("move") && self.peek_n(1) == TokenKind::Kw(Keyword::Fn) =>
            {
                self.bump();
                self.parse_closure(true, lo)
            }
            TokenKind::TypeIdent if self.fmt_result && self.at_ok_unit() => {
                for _ in 0..5 {
                    self.bump();
                }
                let whole = self.span_from(lo);
                self.fmt_fixes.push(Fix::replace(whole, "()"));
                Some(self.expr(lo, ExprKind::Tuple(Vec::new())))
            }
            TokenKind::Kw(Keyword::SelfValue)
                if self.peek_n(1) == TokenKind::Punct(Punct::ColonColon) =>
            {
                // `self::name`: a relative path, for the resolver to rewrite.
                let token = self.bump();
                self.bump();
                let mut path = self.parse_path()?;
                path.segments.insert(0, Ident::new("self", token.span));
                path.span = self.span_from(lo);
                let mut turbofish = None;
                if self.at_punct(Punct::ColonColon) && self.peek_n(1) == TokenKind::Punct(Punct::Lt)
                {
                    self.bump();
                    turbofish = Some(self.parse_type_args());
                }
                if self.at_punct(Punct::LBrace) && !self.no_struct_lit {
                    return self.parse_struct_lit(path, turbofish, lo);
                }
                Some(self.expr(lo, ExprKind::Path(path, turbofish)))
            }
            TokenKind::Punct(Punct::Lt | Punct::Shl) => self.parse_qualified_expr(lo),
            TokenKind::Ident
            | TokenKind::TypeIdent
            | TokenKind::ConstIdent
            | TokenKind::Kw(Keyword::SelfTy) => {
                let path = self.parse_path()?;
                let json_brace = self.peek_n(1) == TokenKind::Punct(Punct::LBrace)
                    && matches!(path.segments.as_slice(), [one] if one.name.as_str() == "json");
                if self.at_punct(Punct::Not)
                    && (json_brace
                        || matches!(
                            self.peek_n(1),
                            TokenKind::Punct(Punct::LParen | Punct::LBracket)
                        ))
                {
                    return self.parse_macro_spelling(path, lo);
                }
                let mut path = path;
                let mut turbofish = None;
                if self.at_punct(Punct::ColonColon) && self.peek_n(1) == TokenKind::Punct(Punct::Lt)
                {
                    self.bump();
                    let fish_lo = self.lo();
                    let mut args = self.parse_type_args();
                    // `Buf::<16>::new`: the path goes on after a type's arguments.
                    if self.at_punct(Punct::ColonColon) {
                        self.bump();
                        let rest = self.parse_path()?;
                        path.segments.extend(rest.segments);
                        path.span = self.span_from(lo);
                        let qualifier = Type {
                            id: self.ids.next_id(),
                            span: Span::new(self.file, fish_lo, fish_lo),
                            kind: TypeKind::Qualifier(args),
                        };
                        args = vec![qualifier];
                        if self.at_punct(Punct::ColonColon)
                            && self.peek_n(1) == TokenKind::Punct(Punct::Lt)
                        {
                            self.bump();
                            args.extend(self.parse_type_args());
                        }
                    }
                    turbofish = Some(args);
                }
                if self.at_punct(Punct::LBrace) && !self.no_struct_lit {
                    return self.parse_struct_lit(path, turbofish, lo);
                }
                Some(self.expr(lo, ExprKind::Path(path, turbofish)))
            }
            TokenKind::Kw(Keyword::SelfValue) => {
                let token = self.bump();
                let path = Path::new(vec![Ident::new("self", token.span)], token.span);
                Some(self.expr(lo, ExprKind::Path(path, None)))
            }
            TokenKind::Punct(Punct::Pipe | Punct::OrOr) => self.parse_closure_spelling(false, lo),
            _ => {
                self.error_expected_expr();
                None
            }
        }
    }

    fn parse_paren_expr(&mut self, lo: u32) -> Option<Expr> {
        // Inside parentheses `Path {` is a struct literal, even in a head.
        let saved = std::mem::replace(&mut self.no_struct_lit, false);
        let expr = self.parse_paren_inner(lo);
        self.no_struct_lit = saved;
        expr
    }

    fn parse_paren_inner(&mut self, lo: u32) -> Option<Expr> {
        self.bump();
        if self.eat_punct(Punct::RParen) {
            return Some(self.expr(lo, ExprKind::Tuple(Vec::new())));
        }
        let first = self.parse_expr()?;
        if !self.at_punct(Punct::Comma) {
            self.expect(TokenKind::Punct(Punct::RParen));
            let mut inner = first;
            inner.span = self.span_from(lo);
            return Some(inner);
        }
        let mut items = vec![first];
        while self.eat_punct(Punct::Comma) {
            if self.at_punct(Punct::RParen) {
                break;
            }
            match self.parse_expr() {
                Some(item) => items.push(item),
                None => break,
            }
        }
        self.expect(TokenKind::Punct(Punct::RParen));
        Some(self.expr(lo, ExprKind::Tuple(items)))
    }

    fn parse_array_expr(&mut self, lo: u32) -> Option<Expr> {
        let saved = std::mem::replace(&mut self.no_struct_lit, false);
        let expr = self.parse_array_inner(lo);
        self.no_struct_lit = saved;
        expr
    }

    fn parse_array_inner(&mut self, lo: u32) -> Option<Expr> {
        self.bump();
        if self.eat_punct(Punct::RBracket) {
            return Some(self.expr(lo, ExprKind::Array(Vec::new())));
        }
        let first = self.parse_element()?;
        if self.eat_punct(Punct::Semi) {
            let len = self.parse_expr()?;
            self.expect(TokenKind::Punct(Punct::RBracket));
            return Some(self.expr(lo, ExprKind::ArrayRepeat(Box::new(first), Box::new(len))));
        }
        let mut items = vec![first];
        while self.eat_punct(Punct::Comma) {
            if self.at_punct(Punct::RBracket) {
                break;
            }
            match self.parse_element() {
                Some(item) => items.push(item),
                None => break,
            }
        }
        self.expect(TokenKind::Punct(Punct::RBracket));
        Some(self.expr(lo, ExprKind::Array(items)))
    }

    /// An array element; a lone number skips the precedence levels (tables).
    fn parse_element(&mut self) -> Option<Expr> {
        let lone = matches!(self.peek(), TokenKind::Int { .. } | TokenKind::Float { .. })
            && matches!(
                self.peek_n(1),
                TokenKind::Punct(Punct::Comma | Punct::RBracket)
            );
        if !lone {
            return self.parse_expr();
        }
        if !self.enter() {
            return None;
        }
        let expr = self.parse_primary();
        self.leave();
        expr
    }

    fn parse_struct_lit(
        &mut self,
        path: Path,
        turbofish: Option<Vec<Type>>,
        lo: u32,
    ) -> Option<Expr> {
        self.bump();
        let mut fields = Vec::new();
        let mut base = None;
        loop {
            self.skip_newlines();
            if self.at_punct(Punct::RBrace) || self.at_eof() {
                break;
            }
            if self.at_punct(Punct::DotDot) {
                let rest = self.bump().span;
                self.skip_newlines();
                // A bare `..` is an assignee's rest.
                base = if self.at_punct(Punct::RBrace) {
                    let id = self.ids.next_id();
                    Some(Box::new(Expr {
                        id,
                        span: rest,
                        kind: ExprKind::Underscore,
                    }))
                } else {
                    self.parse_expr().map(Box::new)
                };
                self.skip_newlines();
                break;
            }
            let Some(name) = self.expect_any_ident() else {
                break;
            };
            let value = if self.eat_punct(Punct::Colon) {
                match self.parse_expr() {
                    Some(value) => value,
                    None => break,
                }
            } else {
                // `P { x }` is canonical (field-init shorthand).
                Expr {
                    id: self.ids.next_id(),
                    span: name.span,
                    kind: ExprKind::Path(Path::new(vec![name.clone()], name.span), None),
                }
            };
            fields.push((name, value));
            self.eat_punct(Punct::Comma);
        }
        self.expect(TokenKind::Punct(Punct::RBrace));
        Some(self.expr(lo, ExprKind::StructLit(path, turbofish, fields, base)))
    }

    pub(crate) fn parse_label(&mut self) -> Option<Label> {
        if !self.at(TokenKind::Lifetime) {
            self.error_expected(TokenKind::Lifetime);
            return None;
        }
        let token = self.bump();
        Some(Label {
            name: Symbol::intern(token_text(self.source, &token).trim_start_matches('\'')),
            span: token.span,
        })
    }

    /// The initializer of `if let`/`while let`: everything up to a `&&`, which
    /// the canonical form carries as a match guard instead.
    fn parse_let_scrutinee(&mut self) -> Option<Expr> {
        let saved = self.no_struct_lit;
        self.no_struct_lit = true;
        let expr = self.parse_compare();
        self.no_struct_lit = saved;
        expr
    }

    /// An expression in a control-flow head, where `Path {` starts a block.
    fn parse_cond_expr(&mut self) -> Option<Expr> {
        let saved = self.no_struct_lit;
        self.no_struct_lit = true;
        let expr = self.parse_expr();
        self.no_struct_lit = saved;
        expr
    }

    fn parse_if(&mut self) -> Option<Expr> {
        let lo = self.lo();
        self.bump();
        let saved = std::mem::replace(&mut self.let_head, true);
        let expr = self.parse_if_head(lo);
        self.let_head = saved;
        expr
    }

    fn parse_if_head(&mut self, lo: u32) -> Option<Expr> {
        if self.at_kw(Keyword::Let) {
            return self.parse_if_let(lo);
        }
        if self.head_has_let() {
            let parts = self.parse_cond_parts(Vec::new())?;
            return self.finish_if_chain(lo, parts);
        }
        let cond = self.parse_cond_expr()?;
        self.let_head = false;
        self.header_brace();
        let then = self.parse_block()?;
        let otherwise = self.parse_if_else()?;
        Some(self.expr(lo, ExprKind::If(Box::new(cond), then, otherwise)))
    }

    /// The `else` of an `if`: a block or a chained `if`, as an expression.
    fn parse_if_else(&mut self) -> Option<Option<Box<Expr>>> {
        self.else_brace();
        if !self.eat_kw(Keyword::Else) {
            return Some(None);
        }
        if self.at_kw(Keyword::If) {
            if !self.enter() {
                return None;
            }
            let chained = self.parse_if();
            self.leave();
            return Some(Some(Box::new(chained?)));
        }
        self.header_brace();
        let block = self.parse_block()?;
        let lo = block.span.lo;
        Some(Some(Box::new(self.expr(lo, ExprKind::Block(block)))))
    }

    /// A `let` outside brackets before the head's `{` makes a let-chain.
    fn head_has_let(&self) -> bool {
        let mut depth = 0usize;
        for token in &self.tokens[self.pos.min(self.tokens.len())..] {
            match token.kind {
                TokenKind::Kw(Keyword::Let) if depth == 0 => return true,
                TokenKind::Punct(Punct::LBrace) if depth == 0 => return false,
                TokenKind::Punct(Punct::LParen | Punct::LBracket | Punct::LBrace) => depth += 1,
                TokenKind::Punct(Punct::RParen | Punct::RBracket | Punct::RBrace) => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                TokenKind::Punct(Punct::Semi) if depth == 0 => return false,
                TokenKind::Eof => return false,
                _ => {}
            }
        }
        false
    }

    /// The `&&` operands of a let-chain head; `parts` is non-empty
    /// when the head's first `let` is parsed and a `&&` is next.
    fn parse_cond_parts(&mut self, mut parts: Vec<CondPart>) -> Option<Vec<CondPart>> {
        if !parts.is_empty() {
            self.bump();
        }
        loop {
            if self.eat_kw(Keyword::Let) {
                let pat = self.parse_pattern()?;
                if !self.eat_punct(Punct::Eq) {
                    self.error_expected(TokenKind::Punct(Punct::Eq));
                    return None;
                }
                let value = self.parse_let_scrutinee()?;
                parts.push(CondPart::Let(pat, value));
            } else {
                let value = self.parse_let_scrutinee()?;
                self.check_bitwise_operand(&value, BinOp::And);
                parts.push(CondPart::Expr(value));
            }
            if !self.eat_punct(Punct::AndAnd) {
                break;
            }
        }
        if self.at_punct(Punct::OrOr) {
            let span = self.peek_token().span;
            self.let_under_or(span);
            return None;
        }
        self.let_head = false;
        Some(parts)
    }

    /// `E0331`: a `let` in a condition under `||`, `!` or parentheses.
    fn let_under_or(&mut self, span: Span) {
        self.sink.emit(
            Diagnostic::error(
                codes::E0331,
                span,
                "a `let` in a condition is a top-level `&&` operand only",
            )
            .with_label("here")
            .with_extra("suggestion", "match e { P | Q => { ... } _ => { ... } }"),
        );
    }

    fn finish_if_chain(&mut self, lo: u32, parts: Vec<CondPart>) -> Option<Expr> {
        self.header_brace();
        let then = self.parse_block()?;
        let otherwise = self.parse_if_else()?;
        Some(self.expr(lo, ExprKind::IfChain(parts, then, otherwise)))
    }

    /// `if let P = e { A } else { B }`: built as
    /// `match e { P => { A } _ => { B } }`, marked as written this way.
    fn parse_if_let(&mut self, lo: u32) -> Option<Expr> {
        self.bump();
        let pat = self.parse_pattern()?;
        if !self.eat_punct(Punct::Eq) {
            self.error_expected(TokenKind::Punct(Punct::Eq));
            return None;
        }
        let scrutinee = self.parse_let_scrutinee()?;
        if self.at_punct(Punct::AndAnd) && self.head_has_let() {
            let parts = self.parse_cond_parts(vec![CondPart::Let(pat, scrutinee)])?;
            return self.finish_if_chain(lo, parts);
        }
        let guard = self.let_chain_guard()?;
        self.let_head = false;
        self.header_brace();
        let then = self.parse_block()?;
        let then_span = then.span;
        let mut otherwise = Block {
            id: self.ids.next_id(),
            span: then_span,
            stmts: Vec::new(),
            tail: None,
            lead: TailLead::Free,
        };
        self.else_brace();
        if self.eat_kw(Keyword::Else) {
            otherwise = self.parse_else_branch()?;
        }
        let wild = self.pattern(lo, PatKind::Wild);
        let otherwise_span = otherwise.span;
        let arms = vec![
            Arm {
                attrs: Vec::new(),
                pat,
                guard: guard.map(Box::new),
                body: then,
                span: then_span,
                diverges: false,
                sugar: Sugar::IfLet,
            },
            Arm {
                attrs: Vec::new(),
                pat: wild,
                guard: None,
                body: otherwise,
                span: otherwise_span,
                diverges: false,
                sugar: Sugar::None,
            },
        ];
        Some(self.expr(lo, ExprKind::Match(Box::new(scrutinee), arms)))
    }

    /// The `else` branch of an `if let`, as a block: `{ B }`, or the chained
    /// `if` wrapped in one.
    fn parse_else_branch(&mut self) -> Option<Block> {
        if !self.at_kw(Keyword::If) {
            self.header_brace();
            return self.parse_block();
        }
        let expr = self.parse_if()?;
        let span = expr.span;
        Some(Block {
            id: self.ids.next_id(),
            span,
            stmts: Vec::new(),
            tail: Some(Box::new(expr)),
            lead: TailLead::Free,
        })
    }

    /// The `cond` of `if let P = e && cond`, which becomes the arm's guard.
    /// A later `let` makes a let-chain instead.
    fn let_chain_guard(&mut self) -> Option<Option<Expr>> {
        if self.at_punct(Punct::OrOr) {
            let span = self.peek_token().span;
            self.let_under_or(span);
            return None;
        }
        if !self.eat_punct(Punct::AndAnd) {
            return Some(None);
        }
        self.parse_cond_expr().map(Some)
    }

    /// `while let P = e { A }`: built as
    /// `loop { match e { P => { A } _ => { break } } }`, marked as written this way.
    fn parse_while_let(&mut self, label: Option<Label>, lo: u32) -> Option<Expr> {
        self.bump();
        let pat = self.parse_pattern()?;
        if !self.eat_punct(Punct::Eq) {
            self.error_expected(TokenKind::Punct(Punct::Eq));
            return None;
        }
        let scrutinee = self.parse_let_scrutinee()?;
        if self.at_punct(Punct::AndAnd) && self.head_has_let() {
            let parts = self.parse_cond_parts(vec![CondPart::Let(pat, scrutinee)])?;
            return self.finish_while_chain(label, lo, parts);
        }
        let guard = self.let_chain_guard()?;
        self.let_head = false;
        self.header_brace();
        let body = self.parse_block()?;
        let body_span = body.span;
        let wild = self.pattern(lo, PatKind::Wild);
        let stop = self.expr(body_span.lo, ExprKind::Break(None, None));
        let otherwise = Block {
            id: self.ids.next_id(),
            span: body_span,
            stmts: Vec::new(),
            tail: Some(Box::new(stop)),
            lead: TailLead::Free,
        };
        let arms = vec![
            Arm {
                attrs: Vec::new(),
                pat,
                guard: guard.map(Box::new),
                body,
                span: body_span,
                diverges: false,
                sugar: Sugar::WhileLet,
            },
            Arm {
                attrs: Vec::new(),
                pat: wild,
                guard: None,
                body: otherwise,
                span: body_span,
                diverges: false,
                sugar: Sugar::None,
            },
        ];
        let span = self.span_from(lo);
        let matched = self.expr(lo, ExprKind::Match(Box::new(scrutinee), arms));
        let stmt = Stmt {
            id: self.ids.next_id(),
            span,
            attrs: Vec::new(),
            kind: StmtKind::Expr(matched),
        };
        let block = Block {
            id: self.ids.next_id(),
            span,
            stmts: vec![stmt],
            tail: None,
            lead: TailLead::Free,
        };
        Some(self.expr(lo, ExprKind::Loop(label, block)))
    }

    /// The statement `let P = e else { D }` is built as: a `match` that reads
    /// the bindings of `P`, or runs `D`, marked as written this way.
    pub(crate) fn let_else(
        &mut self,
        stmt_lo: u32,
        attrs: Vec<Attr>,
        pat: Pattern,
        value: Expr,
        fallback: Block,
    ) -> Vec<Stmt> {
        let names = self.pattern_bindings(&pat);
        let pat_span = pat.span;
        let fallback_span = fallback.span;
        let produced = self.binding_block(&names, pat_span);
        let wild = self.pattern(stmt_lo, PatKind::Wild);
        let arms = vec![
            Arm {
                attrs: Vec::new(),
                pat,
                guard: None,
                body: produced,
                span: pat_span,
                diverges: false,
                sugar: Sugar::LetElse,
            },
            Arm {
                attrs: Vec::new(),
                pat: wild,
                guard: None,
                body: fallback,
                span: fallback_span,
                diverges: true,
                sugar: Sugar::None,
            },
        ];
        let span = self.span_from(stmt_lo);
        let matched = self.expr(stmt_lo, ExprKind::Match(Box::new(value), arms));
        let id = self.ids.next_id();
        if names.is_empty() {
            return vec![Stmt {
                id,
                span,
                attrs,
                kind: StmtKind::Expr(matched),
            }];
        }
        let bound = if names.len() == 1 {
            let (mutability, name) = names[0].clone();
            let at = name.span.lo;
            self.pattern(at, PatKind::Bind(ByRef::No, mutability, name, None))
        } else {
            let items: Vec<Pattern> = names
                .iter()
                .map(|(mutability, name)| {
                    let at = name.span.lo;
                    self.pattern(
                        at,
                        PatKind::Bind(ByRef::No, *mutability, name.clone(), None),
                    )
                })
                .collect();
            self.pattern(stmt_lo, PatKind::Tuple(items))
        };
        vec![Stmt {
            id,
            span,
            attrs,
            kind: StmtKind::Let(bound, None, Some(matched)),
        }]
    }

    /// The block the `P` arm produces: the bindings themselves, as a tuple
    /// when there are several and nothing when there are none.
    fn binding_block(&mut self, names: &[(Mutability, Ident)], span: Span) -> Block {
        let mut tail = None;
        if !names.is_empty() {
            let mut items: Vec<Expr> = Vec::new();
            for (_, name) in names {
                let at = name.span.lo;
                let path = Path::new(vec![name.clone()], name.span);
                items.push(self.expr(at, ExprKind::Path(path, None)));
            }
            let expr = if items.len() == 1 {
                items.pop().expect("one binding")
            } else {
                self.expr(span.lo, ExprKind::Tuple(items))
            };
            tail = Some(Box::new(expr));
        }
        Block {
            id: self.ids.next_id(),
            span,
            stmts: Vec::new(),
            tail,
            lead: TailLead::Free,
        }
    }

    fn parse_match(&mut self) -> Option<Expr> {
        let lo = self.lo();
        self.bump();
        let scrutinee = self.parse_cond_expr()?;
        self.header_brace();
        self.expect(TokenKind::Punct(Punct::LBrace));
        let mut arms = Vec::new();
        loop {
            self.skip_newlines();
            if self.at_punct(Punct::RBrace) || self.at_eof() {
                break;
            }
            let start = self.pos;
            let arm_lo = self.lo();
            if self.at_punct(Punct::AndAnd) {
                self.sink.retract_spelling(arm_lo);
            }
            let arm_attrs = self.parse_attrs();
            // Rust's leading `|` before an arm's first alternative.
            self.eat_punct(Punct::Pipe);
            let Some(pat) = self.parse_pattern() else {
                self.recover_to(&[]);
                if self.pos == start {
                    self.bump();
                }
                continue;
            };
            // A guard may start on the next line, and so may `=>`.
            if self.at(TokenKind::Newline) && self.at_kw_after_newlines(Keyword::If) {
                self.skip_newlines();
            }
            let guard = if self.eat_kw(Keyword::If) {
                self.parse_cond_expr().map(Box::new)
            } else {
                None
            };
            if self.at(TokenKind::Newline) && self.at_punct_after_newlines(Punct::FatArrow) {
                self.skip_newlines();
            }
            if self.expect(TokenKind::Punct(Punct::FatArrow)).is_none() {
                self.recover_to(&[]);
                if self.pos == start {
                    self.bump();
                }
                continue;
            }
            let braced = self.at_punct(Punct::LBrace);
            let body = if braced {
                self.parse_block()
            } else {
                self.arm_expr()
            };
            let Some(body) = body else {
                self.recover_to(&[]);
                if self.pos == start {
                    self.bump();
                }
                continue;
            };
            arms.push(Arm {
                attrs: arm_attrs,
                pat,
                guard,
                body,
                span: self.span_from(arm_lo),
                diverges: false,
                sugar: Sugar::None,
            });
            while self.at_punct(Punct::Comma) {
                self.arm_comma(braced);
            }
        }
        self.expect(TokenKind::Punct(Punct::RBrace));
        Some(self.expr(lo, ExprKind::Match(Box::new(scrutinee), arms)))
    }

    /// The `,` after an arm. Before a `&&` pattern it stays: without it that
    /// line would continue an unbraced body.
    fn arm_comma(&mut self, braced: bool) {
        let mut next = 1;
        while self.peek_n(next) == TokenKind::Newline {
            next += 1;
        }
        if braced || self.peek_n(next) != TokenKind::Punct(Punct::AndAnd) {
            self.comma_separator("arm_comma", "match arms");
            return;
        }
        let comma = self.bump().span;
        let gap = Span::new(comma.file, comma.hi, self.lo());
        if !self.slice(gap).contains('\n') {
            self.rust_spelling(
                "arm_comma",
                comma,
                "canonical source separates match arms with newlines",
                vec![Fix::replace(comma, ",\n")],
            );
        }
    }

    /// Rust's `P => expr` arm, built as `P => { expr }`. Both spellings are
    /// canonical: the formatter prints an unbraced body back unbraced, so a
    /// model that writes Rust keeps it.
    fn arm_expr(&mut self) -> Option<Block> {
        if !self.at_expr_start() {
            self.error_expected(TokenKind::Punct(Punct::LBrace));
            return None;
        }
        let saved = self.no_struct_lit;
        self.no_struct_lit = false;
        self.stmt_at = self.pos;
        let expr = self.parse_expr();
        self.no_struct_lit = saved;
        let expr = expr?;
        if self.ended_at != Some(self.pos)
            && !self.at_punct(Punct::Comma)
            && !self.at_punct(Punct::RBrace)
            && !self.at(TokenKind::Newline)
            && !self.at_eof()
        {
            self.error_expected(TokenKind::Punct(Punct::Comma));
            return None;
        }
        let span = expr.span;
        Some(Block {
            id: self.ids.next_id(),
            span,
            stmts: Vec::new(),
            tail: Some(Box::new(expr)),
            lead: TailLead::Free,
        })
    }

    fn parse_while_head(&mut self, label: Option<Label>, lo: u32) -> Option<Expr> {
        if self.at_kw(Keyword::Let) {
            return self.parse_while_let(label, lo);
        }
        if self.head_has_let() {
            let parts = self.parse_cond_parts(Vec::new())?;
            return self.finish_while_chain(label, lo, parts);
        }
        let cond = self.parse_cond_expr()?;
        self.let_head = false;
        self.header_brace();
        let body = self.parse_block()?;
        Some(self.expr(lo, ExprKind::While(label, Box::new(cond), body)))
    }

    fn finish_while_chain(
        &mut self,
        label: Option<Label>,
        lo: u32,
        parts: Vec<CondPart>,
    ) -> Option<Expr> {
        self.header_brace();
        let body = self.parse_block()?;
        Some(self.expr(lo, ExprKind::WhileChain(label, parts, body)))
    }

    fn parse_loop_expr(&mut self, label: Option<Label>, lo: u32) -> Option<Expr> {
        match self.peek() {
            TokenKind::Kw(Keyword::Loop) => {
                self.bump();
                self.header_brace();
                let body = self.parse_block()?;
                Some(self.expr(lo, ExprKind::Loop(label, body)))
            }
            TokenKind::Kw(Keyword::While) => {
                self.bump();
                let saved = std::mem::replace(&mut self.let_head, true);
                let expr = self.parse_while_head(label, lo);
                self.let_head = saved;
                expr
            }
            TokenKind::Kw(Keyword::For) => {
                self.bump();
                let pat = self.parse_pattern()?;
                if !self.eat_kw(Keyword::In) {
                    self.error_expected(TokenKind::Kw(Keyword::In));
                }
                let iterable = self.parse_cond_expr()?;
                self.header_brace();
                let body = self.parse_block()?;
                Some(self.expr(lo, ExprKind::For(label, pat, Box::new(iterable), body)))
            }
            _ => {
                self.error_expected(TokenKind::Kw(Keyword::Loop));
                None
            }
        }
    }

    /// `<T as Trait>::f`, `<T as Trait>::N`, `<T>::f`: the trait's
    /// path with the name appended, the type first among its arguments.
    fn parse_qualified_expr(&mut self, lo: u32) -> Option<Expr> {
        let at = self.lo();
        let (ty, trait_) = self.parse_qself()?;
        let name = self.expect_any_ident()?;
        let at = Span::new(self.file, at, at);
        let (mut path, first) = match (trait_, ty.kind) {
            (Some(trait_), kind) => {
                let ty = Type { kind, ..ty };
                let path = trait_.path.clone();
                let first = TypeKind::QSelf(Box::new(ty), Box::new(trait_));
                (path, first)
            }
            // `<Vec<i32>>::new` is `Vec::<i32>::new`.
            (None, TypeKind::Path(path, args)) => (path, TypeKind::Qualifier(args)),
            (None, _) => {
                let message = "name the trait: `<T as Trait>::name`".to_string();
                self.sink.error(codes::E0010, self.span_from(lo), message);
                return None;
            }
        };
        path.segments.push(name);
        path.span = self.span_from(lo);
        let mut args = vec![Type {
            id: self.ids.next_id(),
            span: at,
            kind: first,
        }];
        if self.at_punct(Punct::ColonColon) && self.peek_n(1) == TokenKind::Punct(Punct::Lt) {
            self.bump();
            args.extend(self.parse_type_args());
        }
        Some(self.expr(lo, ExprKind::Path(path, Some(args))))
    }

    fn parse_closure(&mut self, is_move: bool, lo: u32) -> Option<Expr> {
        self.bump();
        let (mut params, patterns) = self.parse_closure_params();
        let ret = if self.eat_punct(Punct::Arrow) {
            self.parse_type()
        } else {
            None
        };
        self.closure_body = ret.is_none();
        let mut body = self.parse_block()?;
        self.trailing_returns(&body);
        if !patterns.is_empty() {
            let first = patterns[0].1.span;
            let bound = self.bind_pattern_params(&mut params, patterns, &mut body);
            let mut fixes = Vec::new();
            let mut lets = String::new();
            for (span, name) in &bound {
                fixes.push(Fix::replace(*span, name.clone()));
                let name = name.trim_start_matches("mut ");
                lets.push_str(&format!("\nlet {} = {name}", self.slice(*span)));
            }
            lets.push('\n');
            let open = body.span.lo + 1;
            fixes.push(Fix::insert(Span::new(body.span.file, open, open), lets));
            self.rust_spelling(
                "closure_pattern",
                first,
                "a closure parameter is a name: the body takes it apart with `let` (SPEC §5.6)",
                fixes,
            );
        }
        Some(self.expr(lo, ExprKind::Closure(is_move, params, ret, body)))
    }

    /// Give each pattern parameter a name the body does not use, and start
    /// the body with the `let` that takes it apart. Returns each pattern's
    /// span with its name (`mut name` for a `ref mut` binding).
    fn bind_pattern_params(
        &mut self,
        params: &mut [Param],
        patterns: Vec<(usize, Pattern)>,
        body: &mut Block,
    ) -> Vec<(Span, String)> {
        let text = self.slice(body.span).to_string();
        let word = |name: &str| {
            text.match_indices(name).any(|(at, _)| {
                let before = text[..at].chars().next_back();
                let after = text[at + name.len()..].chars().next();
                let inside =
                    |ch: Option<char>| ch.is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_');
                !inside(before) && !inside(after)
            })
        };
        let mut taken: Vec<String> = params
            .iter()
            .filter_map(|param| match param {
                Param::Named(named) => Some(named.name.name.as_str().to_string()),
                Param::Receiver(_) => None,
            })
            .collect();
        let mut bound = Vec::new();
        let mut lets = Vec::new();
        for (index, pattern) in patterns {
            let mut candidates = ["item", "pair", "entry", "each"]
                .into_iter()
                .map(str::to_string)
                .chain((2..).map(|n| format!("item{n}")));
            let name = candidates
                .find(|name| !word(name) && !taken.contains(name))
                .expect("an unused name");
            taken.push(name.clone());
            let span = pattern.span;
            let ident = Ident::new(&name, span);
            // `let ref mut x = item` borrows `item` mutably.
            let mutable = binds_ref_mut(&pattern);
            if let Param::Named(named) = &mut params[index] {
                named.name = ident.clone();
                named.mutable |= mutable;
            }
            let value = Expr {
                id: self.ids.next_id(),
                span,
                kind: ExprKind::Path(Path::new(vec![ident], span), None),
            };
            lets.push(Stmt {
                id: self.ids.next_id(),
                span,
                attrs: Vec::new(),
                kind: StmtKind::Let(pattern, None, Some(value)),
            });
            bound.push((span, if mutable { format!("mut {name}") } else { name }));
        }
        body.stmts.splice(0..0, lets);
        bound
    }

    /// `(a, mut b: T)`: a closure parameter's type may be left to inference
    /// (SPEC §5.6), which is `TypeKind::Infer` with an empty span.
    ///
    /// A parameter written as a pattern (`fn((a, b))`, Rust's `|(a, b)|`) is
    /// returned beside the list, by index, for [`Self::bind_pattern_params`].
    fn parse_closure_params(&mut self) -> (Vec<Param>, Vec<(usize, Pattern)>) {
        let mut params = Vec::new();
        let mut patterns = Vec::new();
        if self.expect(TokenKind::Punct(Punct::LParen)).is_none() {
            return (params, patterns);
        }
        while !self.at_punct(Punct::RParen) && !self.at_eof() {
            let Some((param, pattern)) = self.parse_closure_param() else {
                break;
            };
            if let Some(pattern) = pattern {
                patterns.push((params.len(), pattern));
            }
            params.push(param);
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        self.expect(TokenKind::Punct(Punct::RParen));
        (params, patterns)
    }

    fn parse_closure_param(&mut self) -> Option<(Param, Option<Pattern>)> {
        let lo = self.lo();
        let mutable = self.eat_kw(Keyword::Mut);
        let (name, pattern) = if self.at_punct(Punct::Underscore) {
            (self.expect_param_name()?, None)
        } else if mutable || (self.at(TokenKind::Ident) && !self.at_ref_binding()) {
            (self.expect_ident()?, None)
        } else {
            let pattern = self.parse_pattern_no_or()?;
            (Ident::new("_", pattern.span), Some(pattern))
        };
        let ty = if self.eat_punct(Punct::Colon) {
            self.parse_type()?
        } else {
            Type {
                id: self.ids.next_id(),
                span: Span::new(name.span.file, name.span.hi, name.span.hi),
                kind: TypeKind::Infer,
            }
        };
        let param = Param::Named(NamedParam {
            name,
            ty,
            mutable,
            span: self.span_from(lo),
        });
        Some((param, pattern))
    }

    /// `|x| e` is Rust's closure: the same closure as `fn(x) { e }`, accepted
    /// as a `W0006` spelling. A pattern parameter becomes a name the body
    /// takes apart with `let`.
    fn parse_closure_spelling(&mut self, is_move: bool, lo: u32) -> Option<Expr> {
        let open = self.peek_token().span;
        let mut params: Vec<Param> = Vec::new();
        let mut texts: Vec<String> = Vec::new();
        let mut patterns: Vec<(usize, Pattern)> = Vec::new();
        let mut plain = true;
        if self.at_punct(Punct::OrOr) {
            self.bump();
        } else {
            self.bump();
            while !self.at_punct(Punct::Pipe) && !self.at_eof() {
                let at = self.peek_token().span;
                let start = self.pos;
                let mutable = self.eat_kw(Keyword::Mut);
                let (name, pattern) = if self.at_punct(Punct::Underscore) {
                    (self.expect_param_name()?, None)
                } else if mutable || (self.at(TokenKind::Ident) && !self.at_ref_binding()) {
                    let token = self.expect_ident()?;
                    (token, None)
                } else if let Some(pattern) = self.parse_pattern_no_or() {
                    (Ident::new("_", pattern.span), Some(pattern))
                } else {
                    // Not a pattern either: skip to its `,` or the closing `|`.
                    plain = false;
                    self.pos = start;
                    let mut depth = 0u32;
                    while !self.at_eof() {
                        match self.peek() {
                            TokenKind::Punct(Punct::LParen | Punct::LBracket | Punct::LBrace) => {
                                depth += 1;
                            }
                            TokenKind::Newline
                            | TokenKind::Punct(
                                Punct::Pipe
                                | Punct::Comma
                                | Punct::RParen
                                | Punct::RBracket
                                | Punct::RBrace,
                            ) if depth == 0 => break,
                            TokenKind::Punct(Punct::RParen | Punct::RBracket | Punct::RBrace) => {
                                depth -= 1;
                            }
                            _ => {}
                        }
                        self.bump();
                    }
                    if !self.eat_punct(Punct::Comma) {
                        break;
                    }
                    continue;
                };
                let written = self.eat_punct(Punct::Colon);
                let ty = if written {
                    self.parse_type()?
                } else {
                    Type {
                        id: self.ids.next_id(),
                        span: Span::new(at.file, name.span.hi, name.span.hi),
                        kind: TypeKind::Infer,
                    }
                };
                // A pattern's text is the name it is given, known later.
                texts.push(match (&pattern, written) {
                    (None, _) => self
                        .slice(Span::new(at.file, at.lo, ty.span.hi))
                        .to_string(),
                    (Some(_), true) => format!(": {}", self.slice(ty.span)),
                    (Some(_), false) => String::new(),
                });
                let span = at.merge(ty.span);
                if let Some(pattern) = pattern {
                    patterns.push((params.len(), pattern));
                }
                params.push(Param::Named(NamedParam {
                    name,
                    ty,
                    mutable,
                    span,
                }));
                if !self.eat_punct(Punct::Comma) {
                    break;
                }
            }
            self.expect(TokenKind::Punct(Punct::Pipe));
        }
        let ret = if self.eat_punct(Punct::Arrow) {
            self.parse_type()
        } else {
            None
        };
        let mut body = if self.at_punct(Punct::LBrace) {
            self.closure_body = ret.is_none();
            self.parse_block()?
        } else {
            let tail = self.parse_expr()?;
            Block {
                id: self.ids.next_id(),
                span: tail.span,
                stmts: Vec::new(),
                tail: Some(Box::new(tail)),
                lead: TailLead::Free,
            }
        };
        let braced = self.slice(body.span).starts_with('{');
        let one_tail = body.stmts.is_empty();
        // Each pattern parameter becomes a name and a `let` in the body.
        let mut lets = String::new();
        if plain && !patterns.is_empty() {
            let indices: Vec<usize> = patterns.iter().map(|(index, _)| *index).collect();
            let bound = self.bind_pattern_params(&mut params, patterns, &mut body);
            for (index, (span, name)) in indices.into_iter().zip(bound) {
                texts[index] = format!("{name}{}", texts[index]);
                let name = name.trim_start_matches("mut ");
                lets.push_str(&format!("let {} = {name}\n", self.slice(span)));
            }
        }
        if plain {
            let ret_text = match &ret {
                Some(ty) => format!(" -> {}", self.slice(ty.span)),
                None => String::new(),
            };
            let body_text = match (&body.tail, one_tail) {
                (Some(tail), true) if !braced && lets.is_empty() => {
                    format!("{{ {} }}", self.slice(tail.span))
                }
                (Some(tail), true) if !braced => {
                    format!("{{\n{lets}{}\n}}", self.slice(tail.span))
                }
                _ if lets.is_empty() => self.slice(body.span).to_string(),
                _ => format!("{{\n{lets}{}", &self.slice(body.span)[1..]),
            };
            let keyword = if is_move { "move fn" } else { "fn" };
            let text = format!("{keyword}({}){ret_text} {body_text}", texts.join(", "));
            let whole = self.span_from(lo);
            self.rust_spelling(
                "closure",
                open,
                "closures are written `fn(x) { … }`, not `|x| …` (SPEC §5.6)",
                vec![Fix::replace(whole, text)],
            );
        } else {
            self.sink.emit(Diagnostic::error(
                codes::E0010,
                open,
                "closures are written `fn(x) { … }`, not `|…|` (SPEC §5.6)",
            ));
        }
        Some(self.expr(lo, ExprKind::Closure(is_move, params, ret, body)))
    }
}

/// Whether `pat` has a `ref mut` binding of the matched place.
fn binds_ref_mut(pat: &Pattern) -> bool {
    match &pat.kind {
        PatKind::Bind(by_ref, _, _, sub) => {
            *by_ref == ByRef::Yes(Mutability::Mut) || sub.as_deref().is_some_and(binds_ref_mut)
        }
        PatKind::TupleStruct(_, pats)
        | PatKind::Tuple(pats)
        | PatKind::Slice(pats)
        | PatKind::Or(pats) => pats.iter().any(binds_ref_mut),
        PatKind::Struct(_, fields, _) => fields.iter().any(|(_, pat)| binds_ref_mut(pat)),
        _ => false,
    }
}

/// The argument indices a template names explicitly: `{N}`, `{:N$}`, `{:.*}`
/// counts the next one. Used to tell whether a named argument is reached by
/// position rather than by name.
fn indexed_holes(text: &str) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    let mut rest = text;
    let mut next = 0usize;
    while let Some(open) = rest.find('{') {
        rest = &rest[open + 1..];
        if rest.starts_with('{') {
            rest = &rest[1..];
            continue;
        }
        let Some(close) = rest.find('}') else {
            break;
        };
        let body = &rest[..close];
        let (position, spec) = match body.find(':') {
            Some(colon) => (&body[..colon], &body[colon + 1..]),
            None => (body, ""),
        };
        let digits: String = position.chars().take_while(char::is_ascii_digit).collect();
        let index = if digits.is_empty() {
            let at = next;
            next += 1;
            at
        } else {
            digits.parse::<usize>().unwrap_or(0)
        };
        out.push(index);
        // `{:N$}` and `{:.N$}` read a width or precision from that argument.
        let mut scan = spec;
        while let Some(dollar) = scan.find('$') {
            let head = &scan[..dollar];
            let start = head
                .rfind(|c: char| !c.is_ascii_digit())
                .map_or(0, |at| at + 1);
            if let Ok(found) = head[start..].parse::<usize>() {
                out.push(found);
            }
            scan = &scan[dollar + 1..];
        }
        if spec.starts_with(".*") {
            out.push(next);
            next += 1;
        }
        rest = &rest[close + 1..];
    }
    out
}

/// `text` with each `{name}` or `{name:spec}` hole whose name is in `map`
/// replaced by `{N}` / `{N:spec}`, and the names that reached a hole. A name
/// that is not in `map` is left alone, so a local of that name still wins.
fn substitute_named_holes(
    text: &str,
    map: &[(String, usize)],
    base: usize,
) -> (String, Vec<String>, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut used: Vec<String> = Vec::new();
    let mut locals: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        rest = &rest[open + 1..];
        if rest.starts_with('{') {
            out.push_str("{{");
            rest = &rest[1..];
            continue;
        }
        let Some(close) = rest.find('}') else {
            break;
        };
        let body = &rest[..close];
        let len = body
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(body.len());
        let name = &body[..len];
        let (spec, counts) = named_counts(&body[len..], map, base, &mut locals);
        for count in counts {
            if !used.contains(&count) {
                used.push(count);
            }
        }
        let spec = spec.as_str();
        let hole = spec.is_empty() || spec.starts_with(':');
        let index = match map.iter().find(|(known, _)| known == name) {
            Some((_, index)) => Some(*index),
            // A hole the map does not name is a local of that name, exactly as
            // the plain inline pass treats it.
            None if hole && shiba_ast::format_hole_ident(name) => {
                Some(base + local_at(&mut locals, name))
            }
            None => None,
        };
        match index {
            Some(index) if hole => {
                out.push('{');
                out.push_str(&index.to_string());
                out.push_str(spec);
                out.push('}');
                if !used.iter().any(|seen| seen == name) {
                    used.push(name.to_string());
                }
            }
            _ => {
                out.push('{');
                out.push_str(name);
                out.push_str(spec);
                out.push('}');
            }
        }
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    (out, used, locals)
}

/// `spec` with each `name$` written as its argument's index, and the names
/// `map` gave one; another name is a local, as a hole's is.
fn named_counts(
    spec: &str,
    map: &[(String, usize)],
    base: usize,
    locals: &mut Vec<String>,
) -> (String, Vec<String>) {
    let mut out = String::with_capacity(spec.len());
    let mut used = Vec::new();
    let mut rest = spec;
    while let Some(dollar) = rest.find('$') {
        let head = &rest[..dollar];
        let start = count_name(head);
        let name = &head[start..];
        if let Some((name, index)) = map.iter().find(|(known, _)| known == name) {
            out.push_str(&head[..start]);
            out.push_str(&index.to_string());
            used.push(name.clone());
        } else if name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            out.push_str(&head[..start]);
            out.push_str(&(base + local_at(locals, name)).to_string());
        } else {
            out.push_str(head);
        }
        out.push('$');
        rest = &rest[dollar + 1..];
    }
    out.push_str(rest);
    (out, used)
}

/// Where `name` is in `locals`, added when new.
fn local_at(locals: &mut Vec<String>, name: &str) -> usize {
    locals
        .iter()
        .position(|known| known == name)
        .unwrap_or_else(|| {
            locals.push(name.to_string());
            locals.len() - 1
        })
}

/// Where the argument of the `$` that follows `head` starts: in `0width$` the
/// `0` is the flag.
fn count_name(head: &str) -> usize {
    let start = head
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .map_or(0, |at| at + 1);
    let flagged = head[start..]
        .strip_prefix('0')
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'));
    start + usize::from(flagged)
}

/// `text` with each `{name}` or `{name:spec}` hole emptied of its name, and
/// per hole the name it had. `source` text still has its escapes, so `\\u{…}`
/// is skipped. `None` for a template that is not well formed.
fn inline_holes(text: &str, source: bool) -> Option<(String, Vec<Option<String>>)> {
    let mut out = String::with_capacity(text.len());
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(ch) = rest.chars().next() {
        if source && ch == '\\' {
            let end = if rest[1..].starts_with("u{") {
                rest.find('}')? + 1
            } else {
                1 + rest[1..].chars().next().map_or(0, char::len_utf8)
            };
            out.push_str(&rest[..end]);
            rest = &rest[end..];
        } else if rest.starts_with("{{") || rest.starts_with("}}") {
            out.push_str(&rest[..2]);
            rest = &rest[2..];
        } else if ch == '{' {
            let end = rest.find('}')?;
            let body = rest[1..end].trim_end();
            let name_len = body
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(body.len());
            let (name, spec) = body.split_at(name_len);
            // A brace that opens no hole leaves the template alone.
            if body.contains('{') || !(spec.is_empty() || spec.starts_with(':')) {
                return None;
            }
            let named = name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
                || shiba_ast::format_hole_ident(name);
            if !named && !name.is_empty() {
                return None;
            }
            // `{x:.*}`: the precision is the next argument, before `x`.
            if named && spec.contains(".*") {
                names.push(None);
            }
            names.push(named.then(|| name.to_string()));
            out.push('{');
            out.push_str(spec);
            out.push('}');
            rest = &rest[end + 1..];
        } else if ch == '}' {
            return None;
        } else {
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    Some((out, names))
}

/// Whether a template has a hole that names a variable: `{x}`.
fn named_holes(text: &str) -> bool {
    inline_holes(text, false).is_some_and(|(_, names)| names.iter().any(Option::is_some))
}

/// Whether a template has a hole that names an argument by index: `{0}` or
/// `{:1$}`.
fn explicit_index(text: &str) -> bool {
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        rest = &rest[open + 1..];
        if let Some(after) = rest.strip_prefix('{') {
            rest = after;
            continue;
        }
        let Some(close) = rest.find('}') else {
            return false;
        };
        let body = &rest[..close];
        let indexed = body.match_indices('$').any(|(at, _)| {
            let head = &body[..at];
            let start = head
                .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .map_or(0, |start| start + 1);
            let token = &head[start..];
            !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_digit())
        });
        if body.starts_with(|c: char| c.is_ascii_digit()) || indexed {
            return true;
        }
        rest = &rest[close..];
    }
    false
}

/// `text` with each `name$` of a hole's width or precision replaced by the
/// index its argument gets, counting from `base`, and the names in that
/// order. With `holes`, a hole's own name (`{name:>8}`) is one of them.
fn dollar_names(text: &str, base: usize, holes: bool) -> (String, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut names: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..=open]);
        rest = &rest[open + 1..];
        if rest.starts_with('{') {
            out.push('{');
            rest = &rest[1..];
            continue;
        }
        let Some(close) = rest.find('}') else {
            break;
        };
        let mut body = &rest[..close];
        if holes {
            let len = body
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(body.len());
            let name = &body[..len];
            if name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
                || shiba_ast::format_hole_ident(name)
            {
                let at = names
                    .iter()
                    .position(|known| known == name)
                    .unwrap_or_else(|| {
                        names.push(name.to_string());
                        names.len() - 1
                    });
                out.push_str(&(base + at).to_string());
                body = &body[len..];
            }
        }
        while let Some(dollar) = body.find('$') {
            let head = &body[..dollar];
            let start = count_name(head);
            let name = &head[start..];
            if name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
                let at = names
                    .iter()
                    .position(|known| known == name)
                    .unwrap_or_else(|| {
                        names.push(name.to_string());
                        names.len() - 1
                    });
                out.push_str(&head[..start]);
                out.push_str(&(base + at).to_string());
            } else {
                out.push_str(head);
            }
            out.push('$');
            body = &body[dollar + 1..];
        }
        out.push_str(body);
        rest = &rest[close..];
    }
    out.push_str(rest);
    (out, names)
}

/// Whether `op` is one of `& | ^ << >>`, which share a precedence level.
fn is_bit_op(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr
    )
}

/// How an operator is written, for a diagnostic.
fn op_text(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Rem => "%",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::BitAnd => "&",
        BinOp::BitOr => "|",
        BinOp::BitXor => "^",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
    }
}

/// The rule `E0310` enforces.
const PRECEDENCE_NOTE: &str = "`&&` and `||` do not mix without parentheses, nor do \
     `& | ^ << >>` with each other or with a comparison: `(a && b) || c`, `(a & b) == c`";
