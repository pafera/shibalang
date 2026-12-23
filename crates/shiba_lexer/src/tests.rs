use super::*;
use crate::literal::*;

fn lex(text: &str) -> (Vec<TokenKind>, Vec<String>) {
    let mut sink = ErrorSink::new();
    let tokens = tokenize(FileId(0), text, &mut sink);
    let codes = sink
        .diagnostics()
        .iter()
        .map(|d| d.code.to_string())
        .collect();
    (tokens.iter().map(|t| t.kind).collect(), codes)
}

fn kinds(text: &str) -> Vec<TokenKind> {
    lex(text).0
}

fn codes(text: &str) -> Vec<String> {
    lex(text).1
}

fn kw(keyword: Keyword) -> TokenKind {
    TokenKind::Kw(keyword)
}

fn p(punct: Punct) -> TokenKind {
    TokenKind::Punct(punct)
}

const EOF: TokenKind = TokenKind::Eof;

#[test]
fn keywords_and_words() {
    assert_eq!(
        kinds("fn struct if else Self self true"),
        vec![
            kw(Keyword::Fn),
            kw(Keyword::Struct),
            kw(Keyword::If),
            kw(Keyword::Else),
            kw(Keyword::SelfTy),
            kw(Keyword::SelfValue),
            kw(Keyword::True),
            EOF
        ]
    );
}

#[test]
fn identifier_casing() {
    assert_eq!(
        kinds("foo Foo FOO T"),
        vec![
            TokenKind::Ident,
            TokenKind::TypeIdent,
            TokenKind::ConstIdent,
            TokenKind::TypeIdent,
            EOF
        ]
    );
    assert!(codes("foo Foo FOO T").is_empty());
    assert_eq!(kinds("fooBar"), vec![TokenKind::Ident, EOF]);
    assert_eq!(codes("fooBar"), vec!["E0001"]);
    assert_eq!(kinds("Foo_bar"), vec![TokenKind::TypeIdent, EOF]);
    assert_eq!(codes("Foo_bar"), vec!["E0001"]);
}

#[test]
fn underscore_is_not_an_identifier() {
    assert_eq!(
        kinds("_ _x"),
        vec![p(Punct::Underscore), TokenKind::Ident, EOF]
    );
}

#[test]
fn lifetimes() {
    assert_eq!(
        kinds("'a 'static '_"),
        vec![
            TokenKind::Lifetime,
            TokenKind::Lifetime,
            TokenKind::Lifetime,
            EOF
        ]
    );
}

#[test]
fn integer_literals() {
    assert_eq!(
        kinds("1 0xff 0b1010 0o77 1_000"),
        vec![
            TokenKind::Int { suffix: None },
            TokenKind::Int { suffix: None },
            TokenKind::Int { suffix: None },
            TokenKind::Int { suffix: None },
            TokenKind::Int { suffix: None },
            EOF
        ]
    );
    assert_eq!(
        kinds("1u8 0xffusize"),
        vec![
            TokenKind::Int {
                suffix: Some(IntSuffix::U8)
            },
            TokenKind::Int {
                suffix: Some(IntSuffix::Usize)
            },
            EOF
        ]
    );
    assert!(codes("1u8 0xffusize").is_empty());
}

#[test]
fn float_literals() {
    assert_eq!(
        kinds("1.5 1e10 1.5e-3 1.5f32 1f64"),
        vec![
            TokenKind::Float { suffix: None },
            TokenKind::Float { suffix: None },
            TokenKind::Float { suffix: None },
            TokenKind::Float {
                suffix: Some(FloatSuffix::F32)
            },
            TokenKind::Float {
                suffix: Some(FloatSuffix::F64)
            },
            EOF
        ]
    );
}

#[test]
fn a_dot_after_digits_is_a_range_not_a_float() {
    assert_eq!(
        kinds("1..2"),
        vec![
            TokenKind::Int { suffix: None },
            p(Punct::DotDot),
            TokenKind::Int { suffix: None },
            EOF
        ]
    );
}

#[test]
fn invalid_suffix() {
    assert_eq!(kinds("1zz"), vec![TokenKind::Int { suffix: None }, EOF]);
    assert_eq!(codes("1zz"), vec!["E0002"]);
    assert_eq!(codes("1.5u8"), vec!["E0002"]);
}

#[test]
fn string_like_literals() {
    assert_eq!(
        kinds("\"hi\" r#\"a\"b\"# b\"x\" 'a' '\\n' '\\u{41}'"),
        vec![
            TokenKind::Str,
            TokenKind::RawStr,
            TokenKind::ByteStr,
            TokenKind::Char,
            TokenKind::Char,
            TokenKind::Char,
            EOF
        ]
    );
    assert!(codes("\"hi\" r#\"a\"b\"# b\"x\" 'a' '\\n'").is_empty());
}

#[test]
fn literal_values() {
    let text = "\"a\\nb\"";
    let mut sink = ErrorSink::new();
    let tokens = tokenize(FileId(0), text, &mut sink);
    assert_eq!(token_text(text, &tokens[0]), text);
    assert_eq!(
        decode_string(token_text(text, &tokens[0])).as_deref(),
        Some("a\nb")
    );
}

#[test]
fn cr_escape() {
    assert!(codes("\"\\r\" '\\r' b\"\\r\"").is_empty());
}

#[test]
fn bad_escape() {
    assert_eq!(codes("\"\\q\""), vec!["E0003"]);
    assert_eq!(codes("'\\q'"), vec!["E0003"]);
}

#[test]
fn a_string_continuation_joins_the_next_line() {
    assert_eq!(codes("\"a \\\n    b\""), vec!["W0006"]);
    assert_eq!(codes("\"a \\\r\n    b\""), vec!["W0006"]);
    // Only a string body takes it: a char literal still rejects the newline.
    assert_eq!(codes("'\\\n'"), vec!["E0003"]);
}

#[test]
fn block_comment_is_rejected() {
    assert_eq!(codes("/* x */"), vec!["E0004"]);
    assert_eq!(
        kinds("a /* x */ b"),
        vec![TokenKind::Ident, TokenKind::Ident, EOF]
    );
}

#[test]
fn a_block_comment_is_fixed_to_line_comments() {
    for (source, want) in [
        ("a /* x */\n", "a // x\n"),
        ("  a /* x */ b\n", "  // x\n  a  b\n"),
        ("  /* x */ b\n", "  // x\n   b\n"),
        (
            "  /*\n   * x\n   *\n   * y\n   */\n",
            "  // x\n  //\n  // y\n",
        ),
        ("a /* x\n y */\n", "// x\n// y\na \n"),
        ("/** x */\nfn", "/// x\nfn"),
        (
            "/** x */ // c\n#[a] pub(crate) fn",
            "/// x\n // c\n#[a] pub(crate) fn",
        ),
        ("/** x */\nunsafe { a }", "// x\nunsafe { a }"),
        ("/** x */\n1 => 2", "// x\n1 => 2"),
        ("f<\n/** x */\nconst N: u8>", "f<\n// x\nconst N: u8>"),
        ("f<'a,\n/** x */ const N: u8>", "f<'a,\n// x\n const N: u8>"),
        ("{\n/** x */\nconst N: u8 = 1", "{\n/// x\nconst N: u8 = 1"),
        ("#[a[1]]\n/** x */\nfn", "#[a[1]]\n// x\nfn"),
        ("[a]\n/** x */\nfn", "[a]\n/// x\nfn"),
        ("(\n/** x */\npub a)", "(\n// x\npub a)"),
        ("a /** x */\n", "a // x\n"),
        ("/*! x */\n", "//! x\n"),
        ("/**/\n", "//\n"),
        ("/***/\n", "// *\n"),
        ("/* a /* b */ c */\n", "// a /* b */ c\n"),
        ("r\"p\nq\" /* x */ b\n", "// x\nr\"p\nq\"  b\n"),
        ("/* x\r\n y */\r\n", "// x\n// y\r\n"),
        ("é /* ✓ */ é", "// ✓\né  é"),
    ] {
        let mut sink = ErrorSink::new();
        tokenize(FileId(0), source, &mut sink);
        let mut text = source.to_string();
        for fix in sink.diagnostics().iter().flat_map(|d| &d.fixes).rev() {
            text.replace_range(fix.span.lo as usize..fix.span.hi as usize, &fix.text);
        }
        assert_eq!(text, want, "{source:?}");
    }
    let mut sink = ErrorSink::new();
    tokenize(FileId(0), "a /* x /* y */", &mut sink);
    assert!(sink.diagnostics()[0].fixes.is_empty());
}

#[test]
fn unknown_character() {
    assert_eq!(codes("`"), vec!["E0005"]);
    assert_eq!(codes("~"), vec!["E0005"]);
}

#[test]
fn unterminated_literals() {
    assert_eq!(codes("\"abc"), vec!["E0006"]);
    // A string may span lines, as in Rust.
    assert_eq!(kinds("\"abc\ndef\""), vec![TokenKind::Str, EOF]);
    assert_eq!(codes("\"abc\ndef"), vec!["E0006"]);
    assert_eq!(kinds("'a"), vec![TokenKind::Lifetime, EOF]);
    assert_eq!(codes("'\\n"), vec!["E0006"]);
}

#[test]
fn longest_match_punctuation() {
    assert_eq!(
        kinds(".. ..= . :: :"),
        vec![
            p(Punct::DotDot),
            p(Punct::DotDotEq),
            p(Punct::Dot),
            p(Punct::ColonColon),
            p(Punct::Colon),
            EOF
        ]
    );
    assert_eq!(
        kinds("a >> b"),
        vec![TokenKind::Ident, p(Punct::Shr), TokenKind::Ident, EOF]
    );
    assert_eq!(
        kinds("a << b"),
        vec![TokenKind::Ident, p(Punct::Shl), TokenKind::Ident, EOF]
    );
    assert_eq!(
        kinds("a >>= b"),
        vec![TokenKind::Ident, p(Punct::ShrEq), TokenKind::Ident, EOF]
    );
}

#[test]
fn comments_are_tokens() {
    assert_eq!(
        kinds("// hi\nx"),
        vec![
            TokenKind::Comment,
            TokenKind::Newline,
            TokenKind::Ident,
            EOF
        ]
    );
    assert_eq!(
        kinds("/// doc\nfn f()"),
        vec![
            TokenKind::DocComment,
            TokenKind::Newline,
            kw(Keyword::Fn),
            TokenKind::Ident,
            p(Punct::LParen),
            p(Punct::RParen),
            EOF
        ]
    );
    assert_eq!(
        kinds("x // trailing\ny"),
        vec![
            TokenKind::Ident,
            TokenKind::Comment,
            TokenKind::Newline,
            TokenKind::Ident,
            EOF
        ]
    );
}

#[test]
fn the_closing_angle_of_a_cast_type_ends_the_line() {
    let newlines = |text: &str| {
        kinds(text)
            .iter()
            .filter(|k| **k == TokenKind::Newline)
            .count()
    };
    // A `>` that closes the type after `as` is not a comparison.
    assert_eq!(newlines("a as Box<dyn Tr>\nb"), 1);
    assert_eq!(newlines("a as Vec<Vec<u8>>\nb"), 1);
    assert_eq!(newlines("a as *const p::T<U>\nb"), 1);
    assert_eq!(newlines("a as Box<dyn Fn() -> u8>\nb"), 1);
    // A comparison after a plain cast still continues.
    assert_eq!(newlines("a as u8 >\nb"), 0);
    assert_eq!(newlines("a as u8 & b >\nc"), 0);
}

#[test]
fn a_type_ending_in_an_angle_ends_the_line() {
    let newlines = |text: &str| {
        kinds(text)
            .iter()
            .filter(|k| **k == TokenKind::Newline)
            .count()
    };
    // `as fn(..) -> T<U>` and `let x: T<U>` end at the line break.
    assert_eq!(newlines("g = m as fn(u8) -> Vec<u8>\nb"), 1);
    assert_eq!(newlines("g = m as fn(Vec<u8>) -> Vec<Vec<u8>>\nb"), 1);
    assert_eq!(newlines("let v: Vec<i32>\nb"), 1);
    assert_eq!(newlines("let v: Vec<Vec<i32>>\nb"), 1);
    assert_eq!(newlines("let f: fn(u8) -> Vec<u8>\nb"), 1);
    // Comparisons and shifts keep continuing.
    assert_eq!(newlines("let v = a >\nb"), 0);
    assert_eq!(newlines("let v: u8 = a >>\nb"), 0);
    assert_eq!(newlines("let v: Vec<u8> = a >\nb"), 0);
    assert_eq!(newlines("m as fn(u8) -> u8 >\nb"), 0);
}

#[test]
fn newline_after_a_continuation_punct_is_dropped() {
    for punct in [
        Punct::Comma,
        Punct::LParen,
        Punct::LBracket,
        Punct::LBrace,
        Punct::Plus,
        Punct::Minus,
        Punct::Star,
        Punct::Slash,
        Punct::Percent,
        Punct::Eq,
        Punct::EqEq,
        Punct::Ne,
        Punct::Lt,
        Punct::Gt,
        Punct::Le,
        Punct::Ge,
        Punct::AndAnd,
        Punct::OrOr,
        Punct::Arrow,
        Punct::FatArrow,
        Punct::Colon,
        Punct::ColonColon,
        Punct::Dot,
        Punct::Pipe,
        Punct::Amp,
        Punct::Shl,
        Punct::Shr,
        Punct::Caret,
        Punct::AmpEq,
        Punct::PipeEq,
        Punct::CaretEq,
        Punct::ShlEq,
        Punct::ShrEq,
    ] {
        let text = format!("a {}\nb", punct.as_str());
        assert_eq!(
            kinds(&text),
            vec![TokenKind::Ident, p(punct), TokenKind::Ident, EOF],
            "line break after `{}` should be dropped",
            punct.as_str()
        );
    }
}

#[test]
fn a_leading_operator_continues_the_previous_line() {
    assert_eq!(
        kinds("a\n.b"),
        vec![TokenKind::Ident, p(Punct::Dot), TokenKind::Ident, EOF]
    );
    assert_eq!(
        kinds("a\n&& b"),
        vec![TokenKind::Ident, p(Punct::AndAnd), TokenKind::Ident, EOF]
    );
    assert_eq!(
        kinds("a\n  || b"),
        vec![TokenKind::Ident, p(Punct::OrOr), TokenKind::Ident, EOF]
    );
    // A comment line between the two does not stop it.
    assert_eq!(
        kinds("a\n// c\n    .b"),
        vec![
            TokenKind::Ident,
            TokenKind::Comment,
            p(Punct::Dot),
            TokenKind::Ident,
            EOF
        ]
    );
    // `..` opens a range, so it starts a statement of its own.
    assert_eq!(
        kinds("a\n..b"),
        vec![
            TokenKind::Ident,
            TokenKind::Newline,
            p(Punct::DotDot),
            TokenKind::Ident,
            EOF
        ]
    );
    assert_eq!(codes("a\n.b"), vec!["W0006".to_string()]);
    assert!(codes("a\n..b").is_empty(), "`..` is not a spelling");
}

#[test]
fn newline_is_kept_elsewhere() {
    assert_eq!(
        kinds("a\nb"),
        vec![TokenKind::Ident, TokenKind::Newline, TokenKind::Ident, EOF]
    );
    assert_eq!(
        kinds("}\n"),
        vec![p(Punct::RBrace), TokenKind::Newline, EOF]
    );
    assert_eq!(kinds("a\n\n\nb").len(), 6);
}

#[test]
fn newlines_inside_braces_are_kept() {
    assert_eq!(
        kinds("fn f() {\nlet x = 1\n}"),
        vec![
            kw(Keyword::Fn),
            TokenKind::Ident,
            p(Punct::LParen),
            p(Punct::RParen),
            p(Punct::LBrace),
            kw(Keyword::Let),
            TokenKind::Ident,
            p(Punct::Eq),
            TokenKind::Int { suffix: None },
            TokenKind::Newline,
            p(Punct::RBrace),
            EOF
        ]
    );
}

#[test]
fn newlines_inside_parens_and_brackets_are_dropped() {
    assert_eq!(
        kinds("(\na\nb\n)"),
        vec![
            p(Punct::LParen),
            TokenKind::Ident,
            TokenKind::Ident,
            p(Punct::RParen),
            EOF
        ]
    );
    assert_eq!(
        kinds("[\n1\n]"),
        vec![
            p(Punct::LBracket),
            TokenKind::Int { suffix: None },
            p(Punct::RBracket),
            EOF
        ]
    );
}

#[test]
fn nested_brackets_reset_the_depth() {
    // A block inside parentheses (a closure argument) has line breaks again.
    assert_eq!(
        kinds("(\n{\na\nb\n}\n)\nc\nd"),
        vec![
            p(Punct::LParen),
            p(Punct::LBrace),
            TokenKind::Ident,
            TokenKind::Newline,
            TokenKind::Ident,
            TokenKind::Newline,
            p(Punct::RBrace),
            p(Punct::RParen),
            TokenKind::Newline,
            TokenKind::Ident,
            TokenKind::Newline,
            TokenKind::Ident,
            EOF
        ]
    );
}

#[test]
fn spans_point_at_the_token() {
    let text = "let x = 1";
    let mut sink = ErrorSink::new();
    let tokens = tokenize(FileId(0), text, &mut sink);
    assert_eq!(tokens[0].span.lo, 0);
    assert_eq!(tokens[0].span.hi, 3);
    assert_eq!(token_text(text, &tokens[1]), "x");
    assert_eq!(tokens[3].span.hi, 9);
    assert!(tokens[4].span.is_empty());
}

#[test]
fn fe_tuple_index_after_dot_is_two_ints() {
    let int = TokenKind::Int { suffix: None };
    assert_eq!(
        kinds("t.0.1"),
        vec![
            TokenKind::Ident,
            p(Punct::Dot),
            int,
            p(Punct::Dot),
            int,
            EOF
        ]
    );
    assert_eq!(kinds("0.1"), vec![TokenKind::Float { suffix: None }, EOF]);
}

#[test]
fn fe_bad_literals_are_diagnosed() {
    assert_eq!(codes("0x"), vec!["E0007"]);
    assert_eq!(codes("0b_"), vec!["E0007"]);
    assert_eq!(
        codes("340282366920938463463374607431768211456"),
        vec!["E0007"]
    );
    assert_eq!(codes("1e999"), vec!["E0007"]);
    assert_eq!(codes("\"\\u{110000}\""), vec!["E0007"]);
    assert_eq!(codes("'\\u{110000}'"), vec!["E0007"]);
    assert_eq!(codes("12zz"), vec!["E0002"]);
    assert!(codes("0xFF 1_000 1e300 'a' '\\n'").is_empty());
}

#[test]
fn fe_bom_is_skipped() {
    let (k, c) = lex("\u{feff}fn");
    assert_eq!(k, vec![kw(Keyword::Fn), EOF]);
    assert!(c.is_empty());
}

#[test]
fn fe_lone_cr_does_not_end_a_comment() {
    assert_eq!(
        kinds("// a\rb\nc"),
        vec![
            TokenKind::Comment,
            TokenKind::Newline,
            TokenKind::Ident,
            EOF
        ]
    );
}

#[test]
fn rv_lone_cr_is_e0008_everywhere() {
    for text in ["a\rb", "// a\rb\nc", "\"a\rb\"", "r\"a\rb\"", "a\r"] {
        assert_eq!(codes(text), vec!["E0008"], "{text:?}");
    }
    assert!(codes("a\r\nb\r\n// c\r\n").is_empty());
    let mut sink = ErrorSink::new();
    let _ = tokenize(FileId(0), "a\n// b\rc\nd", &mut sink);
    assert_eq!(sink.diagnostics()[0].primary_span().lo, 6);
}

#[test]
fn a_casing_error_suggests_the_rename() {
    let cases = [
        ("fooBar", "foo_bar"),
        ("Foo_bar", "FooBar"),
        ("parseHTTPBody", "parse_http_body"),
    ];
    for (text, fixed) in cases {
        let mut sink = ErrorSink::new();
        let _ = tokenize(FileId(0), text, &mut sink);
        let fix = &sink.diagnostics()[0].fixes[0];
        assert_eq!(fix.text, fixed);
    }
}

#[test]
fn source_name_spells_a_keyword_raw_and_others_plain() {
    // The one canonical source spelling, shared by `shibac fmt` and the
    // machine fixes that write a name.
    assert_eq!(source_name("import"), "r#import");
    assert_eq!(source_name("match"), "r#match");
    // Not names a raw identifier may spell (Rust's rule).
    assert_eq!(source_name("self"), "self");
    assert_eq!(source_name("Self"), "Self");
    assert_eq!(source_name("foo"), "foo");
}

#[test]
fn raw_identifiers_drop_the_prefix_and_keep_the_name() {
    // `r#name` is one `Ident` whose text is the bare name, so a keyword
    // stands where a name goes.
    assert_eq!(
        kinds("r#match r#import r#type"),
        vec![TokenKind::Ident, TokenKind::Ident, TokenKind::Ident, EOF]
    );
    // `r#"…"#` is still a raw string.
    assert_eq!(kinds("r#\"s\"#"), vec![TokenKind::RawStr, EOF]);
    // A raw name that is no keyword is still that name, and says so.
    assert_eq!(kinds("r#foo"), vec![TokenKind::Ident, EOF]);
    assert_eq!(codes("r#foo"), vec!["W0006".to_string()]);
    assert!(codes("r#match").is_empty(), "a keyword needs its `r#`");
    // A case-carrying name keeps its namespace.
    assert_eq!(kinds("r#Foo"), vec![TokenKind::TypeIdent, EOF]);
    // `r#` must be followed by a name.
    assert_eq!(codes("r#1"), vec!["E0007".to_string()]);
    assert_eq!(codes("r#"), vec!["E0007".to_string()]);
}

/// The gap's look-ahead is shared by its line breaks: the same tokens, in linear time.
#[test]
fn a_comment_gap_is_scanned_once() {
    let kinds = |text: &str| -> Vec<TokenKind> {
        let all = kinds(text).into_iter();
        all.filter(|kind| *kind != TokenKind::Comment).collect()
    };
    let gap = "\n// c\n\n  // d\n\n";
    // The operator past the gap continues the line; past a doc comment it does not.
    assert_eq!(kinds(&format!("a{gap}.b")), kinds("a\n.b"));
    assert_eq!(
        kinds(&format!("a{gap}b{gap}.c{gap}d")),
        kinds("a\n\n\n\n\nb\n.c\n\n\n\n\nd")
    );
    assert_eq!(kinds(&format!("a{gap}..b")), kinds("a\n\n\n\n\n..b"));
    let doc = kinds(&format!("a{gap}/// e\n.b"));
    assert!(doc.contains(&TokenKind::Newline), "{doc:?}");
    // Quadratic, this took minutes.
    let long = format!("a{}\n.b", "\n// a comment of some length".repeat(100_000));
    let start = std::time::Instant::now();
    assert_eq!(kinds(&long), kinds("a\n.b"));
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}
