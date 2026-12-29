use shiba_ast::*;
use shiba_diag::{codes, ErrorSink, FixKind};
use shiba_span::FileId;

use crate::parse_file;

fn parse(source: &str) -> (File, ErrorSink) {
    let mut sink = ErrorSink::new();
    let tokens = shiba_lexer::tokenize(FileId(0), source, &mut sink);
    let file = parse_file(FileId(0), source, &tokens, &mut sink);
    (file, sink)
}

fn json(source: &str) -> String {
    let (file, sink) = parse(source);
    assert!(
        !sink.has_errors(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
    serde_json::to_string_pretty(&file).expect("file serializes")
}

fn codes_of(source: &str) -> Vec<&'static str> {
    let (_, sink) = parse(source);
    sink.diagnostics()
        .iter()
        .map(|diagnostic| diagnostic.code.as_str())
        .collect()
}

#[test]
fn fn_item() {
    insta::assert_snapshot!(json(
        "/// Adds two numbers.\nfn add(a: i32, b: i32) -> i32 {\n    a\n}\n"
    ));
}

#[test]
fn struct_item() {
    insta::assert_snapshot!(json("pub struct Point<T> {\n    x: T\n    y: T\n}\n"));
}

#[test]
fn struct_item_tuple_and_unit() {
    insta::assert_snapshot!(json("struct Meters(f64)\nstruct Nothing\n"));
}

#[test]
fn enum_item() {
    insta::assert_snapshot!(json(
        "enum Shape {\n    Empty\n    Circle(f64)\n    Rect {\n        w: f64\n        h: f64\n    }\n}\n"
    ));
}

#[test]
fn trait_item() {
    insta::assert_snapshot!(json(
        "trait Area {\n    fn area(&self) -> f64\n    fn name(&self) -> Str {\n        \"area\"\n    }\n}\n"
    ));
}

#[test]
fn impl_item() {
    insta::assert_snapshot!(json(
        "impl Area for Point {\n    fn area(&self) -> f64 {\n        0.0\n    }\n}\n"
    ));
}

#[test]
fn const_and_static_items() {
    insta::assert_snapshot!(json(
        "const LIMIT: usize = 10\nstatic COUNT: i32 = 0\nstatic mut FLAG: bool = false\n"
    ));
}

#[test]
fn type_and_use_items() {
    insta::assert_snapshot!(json(
        "type Pair = (i32, i32)\nuse std::collections::HashMap\nuse pkg::a::{b, c}\n"
    ));
}

#[test]
fn extern_item() {
    insta::assert_snapshot!(json(
        "extern \"C\" {\n    fn puts(s: *const u8) -> i32\n    static mut ERRNO: i32\n}\n"
    ));
}

#[test]
fn every_type_form() {
    insta::assert_snapshot!(json(
        "fn types(\n    a: &'a mut T,\n    b: *const u8,\n    c: [u8; 4],\n    d: [u8],\n    e: (i32, bool),\n    f: fn(i32) -> i32,\n    g: dyn Area + Send,\n    h: impl Area,\n    i: !,\n) {}\n"
    ));
}

#[test]
fn import_item() {
    let (file, sink) = parse("import c \"zlib.h\" as zlib { link = \"zlib\" }\n");
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let ItemKind::Import(decl) = &file.items[0].kind else {
        panic!("expected an import");
    };
    assert_eq!(decl.lang, ImportLang::C);
    assert_eq!(decl.path, "zlib.h");
    assert_eq!(
        decl.alias.as_ref().map(|alias| alias.name.as_str()),
        Some("zlib")
    );
    assert_eq!(decl.options.len(), 1);
    assert_eq!(decl.options[0].name.name.as_str(), "link");
    assert_eq!(decl.options[0].value, "zlib");
}

#[test]
fn a_foreign_item_gives_its_pub_to_the_block() {
    let rust = "#[cfg(windows)]\nunsafe extern \"c\" {\n    pub(crate) fn a();\n    pub static B: i32\n}\n";
    let (file, sink) = parse(rust);
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let item = &file.items[0];
    let ItemKind::Extern(block) = &item.kind else {
        panic!("expected a block");
    };
    // The widest, so that nothing loses what it had.
    assert_eq!((item.vis, block.items.len()), (Vis::Public, 2));
    assert_eq!(block.items[0].vis, Vis::Private);
}

#[test]
fn an_import_language_and_option_are_checked() {
    assert_eq!(codes_of("import java \"x\" as j\n"), vec!["E0412"]);
    assert_eq!(
        codes_of("import python \"numpy\" as np { link = \"x\" }\n"),
        vec!["E0412"]
    );
}

#[test]
fn a_nested_import_is_e0412() {
    assert_eq!(
        codes_of("fn f() {\n    import c \"x.h\"\n}\n"),
        vec!["E0412"]
    );
}

#[test]
fn attributes_and_visibility() {
    let (file, sink) = parse("#[test]\n#[size(n = 4)]\npub(package) fn f() {}\n");
    assert!(!sink.has_errors());
    let item = &file.items[0];
    assert_eq!(item.attrs.len(), 2);
    assert_eq!(item.attrs[0].name.name.as_str(), "test");
    assert_eq!(item.attrs[1].name.name.as_str(), "size");
    assert_eq!(item.attrs[1].args[0].name.name.as_str(), "n");
    assert!(matches!(
        item.attrs[1].args[0].value,
        Some(Lit::Int { value: 4, .. })
    ));
    assert_eq!(item.vis, Vis::Package);
}

#[test]
fn where_clause_and_generics() {
    let (file, sink) = parse("fn f<'a, T>(x: &'a T) where T: Ord + Clone {}\n");
    assert!(!sink.has_errors());
    let ItemKind::Fn(decl) = &file.items[0].kind else {
        panic!("expected a fn");
    };
    assert_eq!(decl.generics.params.len(), 2);
    assert_eq!(decl.where_.len(), 1);
    assert_eq!(decl.where_[0].traits.len(), 2);
}

#[test]
fn a_where_clause_bounds_a_projection() {
    let (file, sink) = parse("fn f<I>(it: I) where I::Item: Eq + Clone, I: Iterator {}\n");
    assert!(!sink.has_errors());
    let ItemKind::Fn(decl) = &file.items[0].kind else {
        panic!("expected a fn");
    };
    assert_eq!(decl.where_.len(), 2);
    assert_eq!(decl.where_[0].ty.name.as_str(), "I");
    assert!(decl.where_[0].proj.is_some());
    assert_eq!(decl.where_[0].traits.len(), 2);
    assert!(decl.where_[1].proj.is_none());
}

#[test]
fn a_where_clause_bounds_a_type_with_arguments_and_a_trait_has_one() {
    let src = "trait K<'a>: Debug where Self: 'a, T: Debug {}\nfn f<T>() where Wr<T>: O {}\n";
    let (file, sink) = parse(src);
    assert!(!sink.has_errors());
    let ItemKind::Trait(decl) = &file.items[0].kind else {
        panic!("expected a trait");
    };
    assert_eq!(decl.where_.len(), 2);
    assert!(decl.where_[0].self_ty);
    let ItemKind::Fn(decl) = &file.items[1].kind else {
        panic!("expected a fn");
    };
    assert_eq!(decl.where_[0].ty.name.as_str(), "Wr");
    assert!(decl.where_[0].proj.is_some());
}

#[test]
fn doc_comment_attaches_to_next_item() {
    let (file, sink) = parse("/// First line.\n/// Second line.\nfn f() {}\n");
    assert!(!sink.has_errors());
    assert_eq!(
        file.items[0].doc.as_deref(),
        Some("First line.\nSecond line.")
    );
    assert_eq!(file.comments.len(), 2);
    assert!(file.comments[0].doc);
}

#[test]
fn doc_comment_without_item_is_e0011() {
    assert_eq!(codes_of("/// dangling\n"), vec!["E0011"]);
}

#[test]
fn a_use_tree_fix_spells_a_keyword_name_raw() {
    // Flattening the tree prints each name as source, and `import` is a
    // keyword — bare, the fix does not parse (E0010), so `shibac fix` reverts it.
    let source = "use pkg::{slash::{r#import, user}}\n";
    let (_, sink) = parse(source);
    let diagnostic = sink
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic.code == codes::W0006)
        .expect("W0006");
    assert_eq!(diagnostic.extra["spelling"], "use-tree");
    assert_eq!(diagnostic.fixes[0].text, "use pkg::slash::{r#import, user}");
}

#[test]
fn a_use_tree_fix_spells_a_keyword_alias_raw() {
    // The alias is a name too, so a keyword alias keeps its `r#`.
    let source = "use pkg::{slash::{r#import as r#match, user}}\n";
    let (_, sink) = parse(source);
    let diagnostic = sink
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic.code == codes::W0006)
        .expect("W0006");
    // An alias cannot live in a list, so the fix splits the list into one `use`
    // per name — and each name keeps its `r#`.
    assert_eq!(
        diagnostic.fixes[0].text,
        "use pkg::slash::r#import as r#match\nuse pkg::slash::user"
    );
}

#[test]
fn inline_bound_is_w0006_with_a_move_fix() {
    let (_, sink) = parse("fn f<T: Ord>(x: T) {}\n");
    let diagnostic = sink
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic.code == codes::W0006)
        .expect("W0006");
    assert_eq!(diagnostic.fixes.len(), 2);
    assert_eq!(diagnostic.fixes[0].kind, FixKind::Delete);
    assert_eq!(diagnostic.fixes[1].kind, FixKind::Insert);
    assert_eq!(diagnostic.fixes[1].text, " where T: Ord");
    assert_eq!(diagnostic.extra["spelling"], "inline_bound");
    assert!(diagnostic.certain_fix().is_some());
    assert!(sink
        .diagnostics()
        .iter()
        .all(|diagnostic| diagnostic.code != codes::E0201));
}

#[test]
fn an_inline_bound_follows_a_last_comma() {
    let (_, sink) = parse("fn f<T: Ord, U>(x: T, y: U) where U: Copy, {}\n");
    let diagnostic = (sink.diagnostics().iter())
        .find(|diagnostic| diagnostic.code == codes::W0006)
        .expect("W0006");
    assert_eq!(diagnostic.fixes[1].text, " T: Ord");
}

#[test]
fn an_inline_bound_ending_in_two_closers_moves_whole() {
    let source = "fn f<T: Add<Output = T>>(x: T) {}\n";
    let (_, sink) = parse(source);
    let diagnostic = sink
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic.code == codes::W0006)
        .expect("W0006");
    let delete = diagnostic.fixes[0].span;
    assert_eq!(
        &source[delete.lo as usize..delete.hi as usize],
        ": Add<Output = T>"
    );
    assert_eq!(diagnostic.fixes[1].text, " where T: Add<Output = T>");
}

#[test]
fn a_self_bound_and_a_parenthesized_type_parse() {
    let source = concat!(
        "trait B {\n    fn build(self) -> i32 where Self: Sized\n}\n",
        "fn run(h: &(dyn B + Send)) {}\n",
        "fn one(x: (i32)) -> (i32,) {\n    (x,)\n}\n",
    );
    assert_eq!(codes_of(source), Vec::<&str>::new());
}

#[test]
fn a_self_use_list_is_two_use_items() {
    let (file, sink) = parse("pub use a::b::{self, C, D}\nuse x::{self}\n");
    let uses: Vec<(String, Option<Vec<String>>)> = file
        .items
        .iter()
        .map(|item| match &item.kind {
            ItemKind::Use(decl) => (
                decl.path
                    .segments
                    .iter()
                    .map(|segment| segment.name.as_str().to_string())
                    .collect::<Vec<_>>()
                    .join("::"),
                decl.list.as_ref().map(|names| {
                    names
                        .iter()
                        .map(|name| name.name.as_str().to_string())
                        .collect()
                }),
            ),
            other => panic!("not a use: {other:?}"),
        })
        .collect();
    let list = |names: &[&str]| Some(names.iter().map(ToString::to_string).collect());
    assert_eq!(
        uses,
        vec![
            ("a::b".to_string(), list(&["C", "D"])),
            ("a::b".to_string(), None),
            ("x".to_string(), None),
        ]
    );
    assert_eq!(file.items[0].vis, file.items[1].vis);
    let fixes: Vec<&str> = sink
        .diagnostics()
        .iter()
        .filter(|diagnostic| diagnostic.code == codes::W0006)
        .map(|diagnostic| {
            assert!(diagnostic.certain_fix().is_some());
            diagnostic.fixes[0].text.as_str()
        })
        .collect();
    assert_eq!(fixes, vec!["use a::b\npub use a::b::{C, D}", "use x"]);
}

#[test]
fn an_inline_bound_on_a_type_alias_is_still_e0201() {
    assert_eq!(codes_of("type S<T: Ord> = Vec<T>\n"), vec!["E0201"]);
}

// A struct or enum has a `where` clause, so its inline bound moves in.
#[test]
fn an_inline_bound_on_a_struct_or_enum_moves_into_its_where() {
    for (source, insert) in [
        ("struct S<T: Ord> { x: T }\n", " where T: Ord"),
        ("struct S<T: Ord>(T)\n", " where T: Ord"),
        ("enum E<T: Ord> { A(T) }\n", " where T: Ord"),
        (
            "struct S<T: Ord, U> where U: Copy { x: T, y: U }\n",
            ", T: Ord",
        ),
    ] {
        let (file, sink) = parse(source);
        let diagnostic = sink
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic.code == codes::W0006)
            .expect("W0006");
        assert_eq!(diagnostic.fixes[1].text, insert, "{source}");
        let at = diagnostic.fixes[1].span.lo as usize;
        let after = &source[at..];
        assert!(
            after.starts_with(" {") || after.starts_with('\n'),
            "{source}"
        );
        let where_ = match &file.items[0].kind {
            ItemKind::Struct(decl) => &decl.where_,
            ItemKind::Enum(decl) => &decl.where_,
            _ => panic!("{source}"),
        };
        assert!(
            where_.iter().any(|bound| bound.ty.name.as_str() == "T"),
            "{source}"
        );
    }
}

#[test]
fn an_error_in_one_item_does_not_stop_the_next() {
    let (file, sink) = parse("fn broken( {\n    \n}\nfn ok() {}\n");
    assert!(sink.has_errors());
    assert!(file.items.iter().any(|item| {
        matches!(&item.kind, ItemKind::Fn(decl) if decl.name.name.as_str() == "ok")
    }));
}

#[test]
fn missing_item_keyword_is_e0010() {
    assert_eq!(codes_of("42\n"), vec!["E0010"]);
}

#[test]
fn statements_are_newline_separated() {
    let (file, sink) = parse("fn f() {\n    let x = 1\n    let y = 2\n    y\n}\n");
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let ItemKind::Fn(decl) = &file.items[0].kind else {
        panic!("expected a fn");
    };
    let body = decl.body.as_ref().expect("body");
    assert_eq!(body.stmts.len(), 2);
    assert!(body.tail.is_some());
}

fn value_of(source_expr: &str) -> Expr {
    let source = format!("fn f() {{\n    let v = {source_expr}\n}}\n");
    let (file, sink) = parse(&source);
    assert!(
        !sink.has_errors(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
    let ItemKind::Fn(decl) = &file.items[0].kind else {
        panic!("expected a fn");
    };
    let body = decl.body.as_ref().expect("body");
    let StmtKind::Let(_, _, Some(value)) = &body.stmts[0].kind else {
        panic!("expected a let");
    };
    value.clone()
}

fn match_arms(source: &str) -> Vec<Arm> {
    let (file, sink) = parse(source);
    assert!(
        !sink.has_errors(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
    let ItemKind::Fn(decl) = &file.items[0].kind else {
        panic!("expected a fn");
    };
    let body = decl.body.as_ref().expect("body");
    let Some(expr) = body.tail.as_deref() else {
        panic!("expected a match tail");
    };
    let ExprKind::Match(_, arms) = &expr.kind else {
        panic!("expected a match");
    };
    arms.clone()
}

#[test]
fn arithmetic_precedence() {
    let value = value_of("1 + 2 * 3");
    let ExprKind::Binary(BinOp::Add, _, right) = &value.kind else {
        panic!("expected `+` at the top");
    };
    assert!(matches!(right.kind, ExprKind::Binary(BinOp::Mul, _, _)));
}

#[test]
fn comparison_binds_looser_than_arithmetic() {
    let value = value_of("a + 1 < b");
    let ExprKind::Binary(BinOp::Lt, left, _) = &value.kind else {
        panic!("expected `<` at the top");
    };
    assert!(matches!(left.kind, ExprKind::Binary(BinOp::Add, _, _)));
}

#[test]
fn unary_applies_after_postfix() {
    let value = value_of("-x.abs()");
    let ExprKind::Unary(UnOp::Neg, inner) = &value.kind else {
        panic!("expected a negation");
    };
    assert!(matches!(inner.kind, ExprKind::MethodCall(..)));
    let value = value_of("!*p");
    let ExprKind::Unary(UnOp::Not, inner) = &value.kind else {
        panic!("expected a `!`");
    };
    assert!(matches!(inner.kind, ExprKind::Deref(_)));
}

#[test]
fn bitwise_operators_parse() {
    for (text, op) in [
        ("a & b", BinOp::BitAnd),
        ("a | b", BinOp::BitOr),
        ("a ^ b", BinOp::BitXor),
        ("a << b", BinOp::Shl),
        ("a >> b", BinOp::Shr),
    ] {
        let value = value_of(text);
        let ExprKind::Binary(got, _, _) = &value.kind else {
            panic!("expected a binary expression for `{text}`");
        };
        assert_eq!(*got, op, "`{text}`");
    }
}

/// `<<` is two `<` where arguments begin, and a shift elsewhere.
#[test]
fn a_qualified_type_may_be_the_first_argument() {
    for text in [
        "f::<<u8 as Tr>::X>()",
        "a.f::<<(u8, B) as Tr>::X>()",
        "V::<<&T as Tr>::X>::f()",
        "self::f::<<[u8; 2] as Tr>::X>()",
        "f::<<<T as A>::B as Tr<C>>::X>()",
        "f::<Vec<<m::A as Tr>::X>>()",
        "a as Of<<m::A as Tr>::X>",
        "<A as Tr<<B as Tr>::X>>::f()",
    ] {
        let (_, sink) = parse(&format!("fn f() {{\n    let v = {text}\n}}\n"));
        assert!(!sink.has_errors(), "{text}: {:?}", sink.diagnostics());
    }
    for text in ["a << b", "(a as u64) << b", "f(a) << <A as Tr>::X"] {
        let value = value_of(text);
        assert!(
            matches!(value.kind, ExprKind::Binary(BinOp::Shl, ..)),
            "{text}"
        );
    }
    for text in ["a as u64 << b", "a as u64 << B as u32", "a as Of << 3"] {
        let (_, sink) = parse(&format!(
            "fn f() {{\n    let v = {text}\n    let w = x > ::y\n}}\n"
        ));
        let mut all = sink.diagnostics().iter();
        assert!(all.any(|one| one.message.contains("not a shift")), "{text}");
    }
}

#[test]
fn bitwise_compound_assignment_parses() {
    for (text, op) in [
        ("x &= 1", AssignOp::BitAndAssign),
        ("x |= 1", AssignOp::BitOrAssign),
        ("x ^= 1", AssignOp::BitXorAssign),
        ("x <<= 1", AssignOp::ShlAssign),
        ("x >>= 1", AssignOp::ShrAssign),
    ] {
        let value = value_of(text);
        let ExprKind::Assign(got, _, _) = &value.kind else {
            panic!("expected an assignment for `{text}`");
        };
        assert_eq!(*got, op, "`{text}`");
    }
}

#[test]
fn a_shift_may_not_mix_with_a_comparison() {
    let (_, sink) = parse("fn f() {\n    let v = a >> 1 < b\n}\n");
    let diagnostic = sink
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic.code == codes::E0310)
        .expect("E0310");
    assert_eq!(
        diagnostic.certain_fix().expect("certain fix").text,
        "(a >> 1)"
    );
    // Parenthesised, the same chain is unambiguous and the shift is the operand.
    let value = value_of("(a >> 1) < b");
    let ExprKind::Binary(BinOp::Lt, left, _) = &value.kind else {
        panic!("expected `<` at the top");
    };
    assert!(matches!(left.kind, ExprKind::Binary(BinOp::Shr, _, _)));
}

#[test]
fn a_bitwise_chain_is_left_associative() {
    let value = value_of("a & b & c");
    let ExprKind::Binary(BinOp::BitAnd, left, _) = &value.kind else {
        panic!("expected `&` at the top");
    };
    assert!(matches!(left.kind, ExprKind::Binary(BinOp::BitAnd, _, _)));
}

#[test]
fn mixing_a_bitwise_operator_with_a_comparison_is_e0310() {
    let (_, sink) = parse("fn f() {\n    let v = a & b == c\n}\n");
    let diagnostic = sink
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic.code == codes::E0310)
        .expect("E0310");
    let fix = diagnostic.certain_fix().expect("certain fix");
    assert_eq!(fix.text, "(a & b)");
}

#[test]
fn mixing_two_bitwise_operators_is_e0310() {
    let (_, sink) = parse("fn f() {\n    let v = a & b | c\n}\n");
    let diagnostic = sink
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic.code == codes::E0310)
        .expect("E0310");
    let fix = diagnostic.certain_fix().expect("certain fix");
    assert_eq!(fix.text, "(a & b)");
}

#[test]
fn a_parenthesised_bitwise_operand_is_not_mixed() {
    assert!(codes_of("fn f() {\n    let v = (a & b) == c\n}\n").is_empty());
    assert!(codes_of("fn f() {\n    let v = (a & b) | c\n}\n").is_empty());
    assert!(codes_of("fn f() {\n    let v = a & (b | c)\n}\n").is_empty());
}

#[test]
fn postfix_operators() {
    assert!(matches!(value_of("v.len()").kind, ExprKind::MethodCall(..)));
    assert!(matches!(value_of("v.0").kind, ExprKind::TupleField(_, 0)));
    assert!(matches!(value_of("v[0]").kind, ExprKind::Index(..)));
    assert!(matches!(value_of("v?").kind, ExprKind::Try(_)));
    assert!(matches!(value_of("v as u8").kind, ExprKind::Cast(..)));
    assert!(matches!(value_of("f(1, 2)").kind, ExprKind::Call(..)));
    assert!(matches!(
        value_of("x += 1").kind,
        ExprKind::Assign(AssignOp::AddAssign, _, _)
    ));
}

#[test]
fn range_expressions() {
    assert!(matches!(
        value_of("0..n").kind,
        ExprKind::Range(Some(_), Some(_), false)
    ));
    assert!(matches!(
        value_of("0..=n").kind,
        ExprKind::Range(Some(_), Some(_), true)
    ));
    assert!(matches!(
        value_of("..n").kind,
        ExprKind::Range(None, Some(_), false)
    ));
    assert!(matches!(
        value_of("n..").kind,
        ExprKind::Range(Some(_), None, false)
    ));
}

#[test]
fn struct_literal_and_base() {
    let ExprKind::StructLit(path, _, fields, base) = value_of("Point { x: 1, y: 2 }").kind else {
        panic!("expected a struct literal");
    };
    assert_eq!(path.segments[0].name.as_str(), "Point");
    assert_eq!(fields.len(), 2);
    assert!(base.is_none());

    let ExprKind::StructLit(_, _, fields, base) = value_of("Point { x: 1, ..default }").kind else {
        panic!("expected a struct literal");
    };
    assert_eq!(fields.len(), 1);
    assert!(base.is_some());
}

#[test]
fn an_if_condition_is_not_a_struct_literal() {
    let (file, sink) = parse("fn f() {\n    if x {\n    }\n}\n");
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let ItemKind::Fn(decl) = &file.items[0].kind else {
        panic!("expected a fn");
    };
    let body = decl.body.as_ref().expect("body");
    let Some(expr) = body.tail.as_deref() else {
        panic!("expected an if tail");
    };
    assert!(matches!(expr.kind, ExprKind::If(..)));
}

#[test]
fn array_literals() {
    let ExprKind::Array(values) = value_of("[1, 2, 3]").kind else {
        panic!("expected an array");
    };
    assert_eq!(values.len(), 3);
    assert!(matches!(value_of("[0; 4]").kind, ExprKind::ArrayRepeat(..)));
}

#[test]
fn closures() {
    let ExprKind::Closure(is_move, params, ret, _) =
        value_of("fn(x: i32) -> i32 { return x }").kind
    else {
        panic!("expected a closure");
    };
    assert!(!is_move);
    assert_eq!(params.len(), 1);
    assert!(ret.is_some());

    let ExprKind::Closure(is_move, ..) = value_of("move fn() { }").kind else {
        panic!("expected a closure");
    };
    assert!(is_move);

    // A parameter's type may be left out, and `|x| e` is the same closure.
    for text in ["fn(x, mut y) { x }", "|x, mut y| x", "move |x, y| { x }"] {
        let ExprKind::Closure(is_move, params, ret, body) = value_of(text).kind else {
            panic!("expected a closure: {text}");
        };
        assert_eq!(is_move, text.starts_with("move"), "{text}");
        assert!(ret.is_none() && body.tail.is_some(), "{text}");
        let untyped = params.iter().all(
            |param| matches!(param, Param::Named(named) if matches!(named.ty.kind, TypeKind::Infer)),
        );
        assert!(params.len() == 2 && untyped, "{text}");
    }
}

#[test]
fn if_else_chains() {
    let ExprKind::If(_, then, otherwise) = value_of("if a { 1 } else if b { 2 } else { 3 }").kind
    else {
        panic!("expected an if");
    };
    assert!(then.tail.is_some());
    assert!(matches!(
        otherwise.as_deref().map(|expr| &expr.kind),
        Some(ExprKind::If(..))
    ));
}

#[test]
fn loops_and_labels() {
    let ExprKind::Loop(Some(label), _) = value_of("'outer: loop { break 'outer }").kind else {
        panic!("expected a labelled loop");
    };
    assert_eq!(label.name.as_str(), "outer");
    assert!(matches!(value_of("while a { }").kind, ExprKind::While(..)));
    assert!(matches!(
        value_of("for i in 0..n { }").kind,
        ExprKind::For(..)
    ));
}

#[test]
fn match_patterns() {
    let arms = match_arms(
        "fn f(s: Shape) {\n    match s {\n        Shape::Empty => { }\n        Shape::Circle(r) => { }\n        Shape::Rect { w: w, h: h } => { }\n        0..=9 => { }\n        x @ 1 => { }\n        [first, .., last] => { }\n        A | B => { }\n        _ => { }\n    }\n}\n",
    );
    assert_eq!(arms.len(), 8);
    assert!(matches!(arms[0].pat.kind, PatKind::Path(_)));
    assert!(matches!(arms[1].pat.kind, PatKind::TupleStruct(..)));
    assert!(matches!(arms[2].pat.kind, PatKind::Struct(..)));
    assert!(matches!(arms[3].pat.kind, PatKind::Range(..)));
    assert!(matches!(arms[4].pat.kind, PatKind::Bind(..)));
    assert!(matches!(arms[5].pat.kind, PatKind::Slice(_)));
    assert!(matches!(arms[6].pat.kind, PatKind::Or(_)));
    assert!(matches!(arms[7].pat.kind, PatKind::Wild));
}

/// Applied one after another, the fixes group a chain as Rust does.
#[test]
fn mixed_bitwise_operators_are_grouped_by_precedence() {
    for (chain, want) in [
        ("a | b << 8 | c << 16", "a | (b << 8) | (c << 16)"),
        ("a ^ b & c", "a ^ (b & c)"),
        ("a & b | c", "(a & b) | c"),
        ("a | b ^ c & d << e", "a | (b ^ (c & (d << e)))"),
        ("a << b >> c", "(a << b) >> c"),
    ] {
        let mut text = format!("fn f() {{\n    let v = {chain}\n}}\n");
        for _ in 0..8 {
            let (_, sink) = parse(&text);
            let Some(fix) = (sink.diagnostics().iter())
                .find(|diagnostic| diagnostic.code == codes::E0310)
                .and_then(|diagnostic| diagnostic.certain_fix())
            else {
                break;
            };
            text.replace_range(fix.span.lo as usize..fix.span.hi as usize, &fix.text);
        }
        assert_eq!(text, format!("fn f() {{\n    let v = {want}\n}}\n"));
    }
}

#[test]
fn match_guard() {
    let arms = match_arms(
        "fn f(x: i32) {\n    match x {\n        n if n > 0 => { }\n        _ => { }\n    }\n}\n",
    );
    assert!(arms[0].guard.is_some());
    assert!(arms[1].guard.is_none());
}

#[test]
fn mixing_and_or_is_e0310_with_a_certain_fix() {
    let (_, sink) = parse("fn f() {\n    let v = a && b || c\n}\n");
    let diagnostic = sink
        .diagnostics()
        .iter()
        .find(|diagnostic| diagnostic.code == codes::E0310)
        .expect("E0310");
    let fix = diagnostic.certain_fix().expect("certain fix");
    assert_eq!(fix.text, "(a && b)");
}

#[test]
fn repeated_and_needs_no_parentheses() {
    assert!(codes_of("fn f() {\n    let v = a && b && c\n}\n").is_empty());
    assert_eq!(
        codes_of("fn f() {\n    let v = a || b && c\n}\n"),
        vec!["E0310"]
    );
}

#[test]
fn chained_comparison_is_e0311() {
    assert_eq!(
        codes_of("fn f() {\n    let v = a < b < c\n}\n"),
        vec!["E0311"]
    );
}

#[test]
fn if_let_is_canonical() {
    let (_, sink) = parse("fn f(o: Option<i64>) {\n    if let Some(x) = o {\n    }\n}\n");
    let codes: Vec<&str> = sink
        .diagnostics()
        .iter()
        .map(|diagnostic| diagnostic.code.as_str())
        .collect();
    assert_eq!(codes, Vec::<&str>::new());
}

#[test]
fn if_let_with_a_condition_is_a_guard_and_let_under_or_is_e0331() {
    let codes = codes_of("fn f(o: Option<i64>) {\n    if let Some(x) = o && x > 0 {\n    }\n}\n");
    assert_eq!(codes, Vec::<&str>::new());
    // A second `let` makes a let-chain; under `||`, `!` or `(…)` it is `E0331`.
    let codes =
        codes_of("fn f(o: Option<i64>) {\n    if let Some(x) = o && let Some(y) = o {\n    }\n}\n");
    assert_eq!(codes, Vec::<&str>::new());
    for head in [
        "x > 0 || let Some(y) = o",
        "!let Some(y) = o",
        "(let Some(y) = o)",
    ] {
        let codes = codes_of(&format!(
            "fn f(o: Option<i64>, x: i64) {{\n    if {head} {{\n    }}\n}}\n"
        ));
        assert!(codes.contains(&"E0331"), "{head}: {codes:?}");
    }
}

#[test]
fn let_chains_are_their_own_form() {
    let ExprKind::IfChain(parts, _, Some(_)) =
        value_of("if a > 2 && let Some(x) = b && let Some(y) = x { } else { }").kind
    else {
        panic!("not a chain");
    };
    assert!(matches!(
        parts.as_slice(),
        [CondPart::Expr(_), CondPart::Let(..), CondPart::Let(..)]
    ));
    let ExprKind::WhileChain(Some(_), parts, _) =
        value_of("'l: while let Some(x) = a && let Some(y) = x { }").kind
    else {
        panic!("not a chain");
    };
    assert_eq!(parts.len(), 2);
    // A `;` inside a closure in the head does not end it.
    let ExprKind::IfChain(parts, _, None) =
        value_of("if a.any(fn(v) { let w = v; w > 1 }) && let Some(z) = b { }").kind
    else {
        panic!("not a chain");
    };
    assert_eq!(parts.len(), 2);
}

#[test]
fn a_destructuring_let_may_defer_its_initializer() {
    // A destructuring assignment initializes it.
    let none: Vec<&str> = Vec::new();
    assert_eq!(codes_of("fn f() {\n    let (a, b): (i32, i32)\n}\n"), none);
}

#[test]
fn a_single_binding_may_defer_its_initializer() {
    // A later assignment initializes it.
    assert_eq!(
        codes_of("fn f() {\n    let x: i32\n    x = 1\n}\n"),
        Vec::<&str>::new()
    );
}
#[test]
fn cast_binds_tighter_than_arithmetic() {
    let value = value_of("x as i64 + 1");
    let ExprKind::Binary(BinOp::Add, left, _) = &value.kind else {
        panic!("expected `+` at the top");
    };
    assert!(matches!(left.kind, ExprKind::Cast(..)));
}

#[test]
fn prefix_operators_bind_tighter_than_cast() {
    for src in ["&x as *const T", "-x as i64", "*p as u8"] {
        let value = value_of(src);
        let ExprKind::Cast(inner, _) = &value.kind else {
            panic!("expected a cast at the top of `{src}`");
        };
        assert!(!matches!(inner.kind, ExprKind::Cast(..)));
    }
}

#[test]
fn deref_applies_to_the_whole_postfix_chain() {
    let value = value_of("*p.f");
    let ExprKind::Deref(inner) = &value.kind else {
        panic!("expected a deref");
    };
    assert!(matches!(inner.kind, ExprKind::Field(..)));
}

#[test]
fn comparison_binds_tighter_than_and() {
    let value = value_of("a == b && c");
    let ExprKind::Binary(BinOp::And, left, _) = &value.kind else {
        panic!("expected `&&` at the top");
    };
    assert!(matches!(left.kind, ExprKind::Binary(BinOp::Eq, _, _)));
}

#[test]
fn the_fmt_torture_files_parse_cleanly() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fmt");
    let mut parsed = 0;
    for entry in std::fs::read_dir(&dir).expect("tests/fmt") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("shiba") {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("read");
        let (_, sink) = parse(&source);
        assert!(
            !sink.has_errors(),
            "{}: {:#?}",
            path.display(),
            sink.diagnostics()
        );
        parsed += 1;
    }
    assert!(parsed > 0, "no .shiba files in {}", dir.display());
}

#[test]
fn every_expr_kind() {
    insta::assert_snapshot!(json(
        "fn every_expression(x: i32, p: *const i32) {\n    let lit = 42\n    let path = LIMIT\n    let unary = -x\n    let binary = x + 1\n    let assign = 0\n    assign += 1\n    let call = f(x)\n    let method = x.abs()\n    let field = s.x\n    let tuple_field = pair.0\n    let index = list[0]\n    let tried = result?\n    let cast = x as i64\n    let reference = &x\n    let mutable_reference = &mut x\n    let deref = *p\n    let tuple = (1, 2)\n    let array = [1, 2]\n    let repeat = [0; 4]\n    let record = Point { x: 1 }\n    let block = { 1 }\n    let condition = if x { 1 } else { 0 }\n    let matched = match x { _ => { } }\n    let looping = loop { break }\n    let whiling = while x { }\n    let foring = for i in 0..x { }\n    let closure = fn() { }\n    let unsafe_block = unsafe { }\n    let ranged = 0..x\n    loop {\n        continue\n    }\n    return x\n}\n"
    ));
}

#[test]
fn every_pat_kind() {
    insta::assert_snapshot!(json(
        "fn every_pattern(s: Shape) {\n    match s {\n        _ => { }\n        0 => { }\n        0..=9 => { }\n        mut binding @ 1 => { }\n        Shape::Empty => { }\n        Shape::Circle(r) => { }\n        Shape::Rect { w: w, .. } => { }\n        (a, b) => { }\n        [first, .., last] => { }\n        &reference => { }\n        1 | 2 => { }\n    }\n}\n"
    ));
}

#[test]
fn every_stmt_kind() {
    insta::assert_snapshot!(json(
        "fn f() {\n    fn nested() {}\n    let x = 1\n    x\n    x\n}\n"
    ));
}

#[test]
fn std_parses_without_diagnostics() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    if !dir.exists() {
        return;
    }
    let mut stack = vec![dir];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("shiba") {
                let source = std::fs::read_to_string(&path).expect("read");
                let (_, sink) = parse(&source);
                assert!(
                    !sink.has_errors(),
                    "{}: unexpected diagnostics: {:#?}",
                    path.display(),
                    sink.diagnostics()
                );
            }
        }
    }
}

/// Run `f` on a thread with a stack big enough for deep trees.
fn big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(f)
        .expect("spawn")
        .join()
        .expect("join")
}

#[test]
fn fe_nesting_deeper_than_the_limit_is_e0012() {
    let parens = format!(
        "fn f() {{\n    let x = {}1{}\n}}\n",
        "(".repeat(300),
        ")".repeat(300)
    );
    let arrays = format!(
        "fn f() {{\n    let x = {}1{}\n}}\n",
        "[".repeat(300),
        "]".repeat(300)
    );
    let ifs = format!("fn f() {{\n{}\n}}\n", "if a {\n".repeat(300));
    let types = format!("fn f(x: {}i32) {{}}\n", "&".repeat(600));
    let negs = format!("fn f() {{\n    let x = {}1\n}}\n", "-".repeat(1000));
    for (i, source) in [parens, arrays, ifs, types, negs].into_iter().enumerate() {
        let codes = big_stack(move || codes_of(&source));
        assert_eq!(codes, vec!["E0012"], "case {i}");
    }
}

#[test]
fn fe_moderate_nesting_and_long_chains_parse() {
    let source = format!(
        "fn f() {{\n    let x = {}1{}\n    let y = {}\n}}\n",
        "(".repeat(100),
        ")".repeat(100),
        vec!["1"; 10_000].join(" + ")
    );
    assert!(big_stack(move || codes_of(&source)).is_empty());
}

#[test]
fn fe_nested_tuple_index() {
    let (file, sink) = parse("fn f(t: T) {\n    let x = t.0.1\n}\n");
    assert!(!sink.has_errors(), "{:?}", sink.diagnostics());
    let ItemKind::Fn(decl) = &file.items[0].kind else {
        panic!("fn")
    };
    let body = decl.body.as_ref().expect("body");
    let StmtKind::Let(_, _, Some(value)) = &body.stmts[0].kind else {
        panic!("let")
    };
    let ExprKind::TupleField(inner, 1) = &value.kind else {
        panic!("outer index")
    };
    assert!(matches!(inner.kind, ExprKind::TupleField(_, 0)));
}

#[test]
fn fe_double_reference_in_expression_type_and_pattern() {
    let (file, sink) = parse(
        "fn f(a: &&i32) {\n    let x = &&a\n    let y = &&mut a\n    match a {\n        &&z => {}\n    }\n}\n",
    );
    assert!(!sink.has_errors(), "{:?}", sink.diagnostics());
    let ItemKind::Fn(decl) = &file.items[0].kind else {
        panic!("fn")
    };
    let Param::Named(param) = &decl.params[0] else {
        panic!("param")
    };
    let TypeKind::Ref(_, Mutability::Not, inner) = &param.ty.kind else {
        panic!("outer ref")
    };
    assert!(matches!(inner.kind, TypeKind::Ref(..)));
    let body = decl.body.as_ref().expect("body");
    let StmtKind::Let(_, _, Some(value)) = &body.stmts[0].kind else {
        panic!("let")
    };
    let ExprKind::Ref(_, inner) = &value.kind else {
        panic!("outer")
    };
    assert!(matches!(inner.kind, ExprKind::Ref(Mutability::Not, _)));
    let StmtKind::Let(_, _, Some(value)) = &body.stmts[1].kind else {
        panic!("let")
    };
    let ExprKind::Ref(_, inner) = &value.kind else {
        panic!("outer")
    };
    assert!(matches!(inner.kind, ExprKind::Ref(Mutability::Mut, _)));
}

#[test]
fn fe_invalid_literals_are_errors() {
    assert_eq!(codes_of("fn f() {\n    let a = 0x\n}\n"), vec!["E0007"]);
    assert_eq!(
        codes_of("fn f() {\n    let a = 999999999999999999999999999999999999999999\n}\n"),
        vec!["E0007"]
    );
    assert_eq!(
        codes_of("fn f() {\n    let a = t.99999999999999999999999\n}\n"),
        vec!["E0007"]
    );
}

#[test]
fn fe_expected_an_expression() {
    let (_, sink) = parse("fn f() {\n    let a = @\n}\n");
    assert_eq!(
        sink.diagnostics()[0].message,
        "expected an expression, found `@`"
    );
}

#[test]
fn fe_an_unclosed_paren_reports_once() {
    assert_eq!(
        codes_of("fn f() {\n    let x = g(1, 2\n    h()\n}\n"),
        vec!["E0010"]
    );
}

#[test]
fn fe_doc_comments_on_fields_and_variants() {
    let (file, sink) = parse(
        "struct S {\n    /// a\n    a: i32\n}\nenum E {\n    /// u\n    U\n    V {\n        /// f\n        f: i32\n    }\n}\n",
    );
    assert!(!sink.has_errors(), "{:?}", sink.diagnostics());
    let ItemKind::Struct(decl) = &file.items[0].kind else {
        panic!("struct")
    };
    let StructKind::Named(fields) = &decl.kind else {
        panic!("named")
    };
    assert_eq!(fields[0].doc.as_deref(), Some("a"));
    let ItemKind::Enum(decl) = &file.items[1].kind else {
        panic!("enum")
    };
    assert_eq!(decl.variants[0].doc.as_deref(), Some("u"));
    let VariantKind::Struct(fields) = &decl.variants[1].kind else {
        panic!("struct variant")
    };
    assert_eq!(fields[0].doc.as_deref(), Some("f"));
}

#[test]
fn fe_an_endless_chain_is_e0012() {
    let source = format!(
        "fn f() {{\n    let x = {}\n}}\n",
        vec!["1"; 20_100].join(" + ")
    );
    assert_eq!(big_stack(move || codes_of(&source)), vec!["E0012"]);
}

/// The first statement of the first function in `source`.
fn first_stmt(source: &str) -> Stmt {
    let (file, sink) = parse(source);
    assert!(
        !sink.has_errors(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
    let ItemKind::Fn(decl) = &file.items[0].kind else {
        panic!("expected a function");
    };
    let body = decl.body.as_ref().expect("a body");
    body.stmts[0].clone()
}

#[test]
fn let_else_with_one_binding_names_it() {
    let stmt = first_stmt(
        "fn f(o: Option<i32>) {\n    let Some(x) = o else {\n        return\n    }\n}\n",
    );
    let StmtKind::Let(pat, _, Some(value)) = &stmt.kind else {
        panic!("expected a let");
    };
    assert!(
        matches!(
            &pat.kind,
            PatKind::Bind(ByRef::No, Mutability::Not, _, None)
        ),
        "{:?}",
        pat.kind
    );
    assert!(
        matches!(&value.kind, ExprKind::Match(..)),
        "{:?}",
        value.kind
    );
}

#[test]
fn let_else_with_two_bindings_destructures_a_tuple() {
    let stmt = first_stmt(
        "fn f(o: Option<(i32, i32)>) {\n    let Some((a, b)) = o else {\n        return\n    }\n}\n",
    );
    let StmtKind::Let(pat, _, Some(value)) = &stmt.kind else {
        panic!("expected a let");
    };
    match &pat.kind {
        PatKind::Tuple(items) => assert_eq!(items.len(), 2),
        other => panic!("expected a tuple pattern, found {other:?}"),
    }
    assert!(
        matches!(&value.kind, ExprKind::Match(..)),
        "{:?}",
        value.kind
    );
}

#[test]
fn let_else_with_no_binding_is_a_match_statement() {
    let stmt =
        first_stmt("fn f(o: Option<i32>) {\n    let None = o else {\n        return\n    }\n}\n");
    assert!(
        matches!(
            &stmt.kind,
            StmtKind::Expr(Expr {
                kind: ExprKind::Match(..),
                ..
            })
        ),
        "{:?}",
        stmt.kind
    );
}

#[test]
fn the_let_forms_are_canonical_and_marked() {
    let (file, sink) = parse(
        "fn f(o: Option<i32>) {\n    if let Some(x) = o {\n        g()\n    }\n    while let Some(x) = o {\n        g()\n    }\n    let Some(x) = o else {\n        return\n    }\n    g()\n}\n",
    );
    assert!(sink.diagnostics().is_empty(), "{:#?}", sink.diagnostics());
    let json = serde_json::to_string(&file).expect("serialize");
    for sugar in ["IfLet", "WhileLet", "LetElse"] {
        assert!(json.contains(sugar), "{sugar} is not marked");
    }
}

#[test]
fn a_return_that_ends_a_body_is_the_trailing_return_spelling() {
    let source = "fn f(a: bool) -> i32 {\n    if a {\n        return 1\n    }\n    match a {\n        true => return 2\n        false => {\n            return 3\n        }\n    }\n}\n";
    let (_, sink) = parse(source);
    let fixed: Vec<&str> = sink
        .diagnostics()
        .iter()
        .filter(|diagnostic| diagnostic.extra["spelling"] == "trailing_return")
        .map(|diagnostic| {
            let span = diagnostic.fixes[0].span;
            &source[span.lo as usize..span.hi as usize]
        })
        .collect();
    // The early `return 1` stays.
    assert_eq!(fixed, vec!["return ", "return "]);
    let codes = codes_of("fn f() -> i32 {\n    return (1)\n}\nfn g() {\n    return\n}\n");
    assert_eq!(codes, vec!["W0006"]);
}

#[test]
fn a_where_clause_may_start_on_the_next_line() {
    let (file, sink) = parse(
        "fn twice<F>(f: F) -> i32\nwhere\n    F: FnMut() -> i32,\n    F: Clone\n{\n    0\n}\n",
    );
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let ItemKind::Fn(decl) = &file.items[0].kind else {
        panic!("expected a fn");
    };
    assert_eq!(decl.where_.len(), 2, "both bounds");
}

#[test]
fn a_mut_parameter_is_accepted() {
    let (file, sink) = parse("fn bump(mut n: i32) -> i32 {\n    n\n}\n");
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let ItemKind::Fn(decl) = &file.items[0].kind else {
        panic!("expected a fn");
    };
    let Param::Named(named) = &decl.params[0] else {
        panic!("expected a named parameter");
    };
    assert!(named.mutable, "the binding is mutable");
}

#[test]
fn a_wrapping_operator_is_rewritten() {
    let (_, sink) = parse("fn f(x: i64) {\n    x +% 2\n}\n");
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let fixes: Vec<&str> = sink
        .diagnostics()
        .iter()
        .filter(|diagnostic| diagnostic.code == codes::W0006)
        .flat_map(|diagnostic| diagnostic.fixes.iter())
        .filter(|fix| fix.kind == FixKind::Replace)
        .map(|fix| fix.text.as_str())
        .collect();
    assert_eq!(fixes, vec!["x.wrapping_add(2)"]);
}

#[test]
fn const_generics_parse() {
    let source = "struct Buf<const N: usize> {\n    data: [u8; N]\n}\n\n\
                  fn f<T, const N: usize>(a: [T; N]) -> Buf<{ N }> {\n    \
                  let b: Buf<4> = Buf::<4>::new()\n    return g::<T, 3>(a)\n}\n";
    let (file, sink) = parse(source);
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let ItemKind::Struct(decl) = &file.items[0].kind else {
        panic!("expected a struct");
    };
    assert!(
        matches!(&decl.generics.params[0], GenericParam::Const(name, _) if name.name.as_str() == "N")
    );
    // A const parameter is an integer, `bool` or `char`.
    let (_, sink) = parse("fn f<const B: bool>() {\n    return\n}\n");
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let (_, sink) = parse("fn f<const B: f64>() {\n    return\n}\n");
    let codes: Vec<_> = sink.diagnostics().iter().map(|d| d.code).collect();
    assert_eq!(codes, vec![codes::E0202]);
}

#[test]
fn ref_and_ref_mut_bind_by_reference_and_ref_alone_is_a_name() {
    let stmt = first_stmt("fn f(t: (i32, i32)) {\n    let (ref a, ref mut b) = t\n}\n");
    let StmtKind::Let(pat, _, _) = &stmt.kind else {
        panic!("expected a let");
    };
    let PatKind::Tuple(items) = &pat.kind else {
        panic!("expected a tuple: {:?}", pat.kind);
    };
    assert!(matches!(
        &items[0].kind,
        PatKind::Bind(ByRef::Yes(Mutability::Not), Mutability::Not, _, None)
    ));
    assert!(matches!(
        &items[1].kind,
        PatKind::Bind(ByRef::Yes(Mutability::Mut), Mutability::Not, _, None)
    ));
    let stmt = first_stmt("fn f() {\n    let ref = 1\n}\n");
    let StmtKind::Let(pat, _, _) = &stmt.kind else {
        panic!("expected a let");
    };
    assert!(
        matches!(&pat.kind, PatKind::Bind(ByRef::No, _, name, None) if name.name.as_str() == "ref")
    );
}

#[test]
fn a_brace_on_the_next_line_is_the_headers_block_with_a_spelling() {
    let src = "fn f(x: i32) -> i32\n{\n    if x > 0\n    {\n        1\n    } else\n    {\n        2\n    }\n}\n";
    let (_, sink) = parse(src);
    let spellings = sink
        .diagnostics()
        .iter()
        .filter(|d| d.extra["spelling"] == "brace_next_line")
        .count();
    assert_eq!(spellings, 3);
    assert!(sink.diagnostics().iter().all(|d| d.code == codes::W0006));
    // A bodiless trait fn is not followed into the next line.
    let (_, sink) = parse("trait T {\n    fn f(&self)\n}\n");
    assert!(sink.diagnostics().is_empty());
}

#[test]
fn a_parenthesized_pattern_groups_and_a_trailing_comma_makes_a_tuple() {
    let kind = |source: &str| {
        let stmt = first_stmt(&format!("fn f() {{\n    let {source} = x\n}}\n"));
        let StmtKind::Let(pat, _, _) = &stmt.kind else {
            panic!("expected a let");
        };
        pat.kind.clone()
    };
    assert!(matches!(kind("(a)"), PatKind::Bind(..)));
    assert!(matches!(kind("(a,)"), PatKind::Tuple(items) if items.len() == 1));
    assert!(matches!(kind("(..)"), PatKind::Wild));
}

#[test]
fn a_bad_closure_parameter_over_lines_ends() {
    let (_, sink) = parse("fn f() {\n    g(|5 + {\n        a\n    }| a)\n}\n");
    assert!(sink.has_errors());
    let (_, sink) = parse("fn f() {\n    g(|5 +\n    )\n}\n");
    assert!(sink.has_errors());
    let (_, sink) = parse("fn f() {\n    |+ }\n}\nfn g() {}\n");
    assert!(sink.has_errors());
}

#[test]
fn ref_mut_takes_a_pattern_and_a_name_keeps_its_mut() {
    let kind = |source: &str| {
        let stmt = first_stmt(&format!("fn f() {{\n    let {source} = x\n}}\n"));
        let StmtKind::Let(pat, _, _) = &stmt.kind else {
            panic!("expected a let");
        };
        pat.kind.clone()
    };
    for source in [
        "&mut B { a }",
        "&mut (a, b)",
        "&mut Some(a)",
        "&mut _",
        "&mut &a",
        "&mut m::B { a }",
    ] {
        assert!(
            matches!(kind(source), PatKind::Ref(Mutability::Mut, _)),
            "{source}"
        );
    }
    for (source, outer, own) in [
        ("&mut a", Mutability::Mut, Mutability::Not),
        ("&(mut a)", Mutability::Not, Mutability::Mut),
        ("&mut mut a", Mutability::Mut, Mutability::Mut),
        ("&mut ref mut a", Mutability::Mut, Mutability::Not),
    ] {
        let PatKind::Ref(mutability, inner) = kind(source) else {
            panic!("{source}");
        };
        assert_eq!(mutability, outer, "{source}");
        assert!(
            matches!(inner.kind, PatKind::Bind(_, mutability, _, _) if mutability == own),
            "{source}"
        );
    }
}

#[test]
fn a_range_under_a_reference_needs_parentheses() {
    let errors = |pat: &str| {
        let (_, sink) = parse(&format!("fn f() {{\n    let {pat} = a\n}}\n"));
        sink.error_count()
    };
    for bad in ["&0..=2", "&mut 0..2", "&&-1..=2", "Some(&A..=B)"] {
        assert_eq!(errors(bad), 1, "{bad}");
    }
    for good in [
        "&(0..=2)",
        "&mut (0..2)",
        "&&(-1..=2)",
        "&x @ 0..=2",
        "0..=2",
    ] {
        assert_eq!(errors(good), 0, "{good}");
    }
}

#[test]
fn a_tail_led_by_an_operator_is_marked() {
    let lead = |body: &str| {
        let (file, _) = parse(&format!("fn f() {{\n{body}\n}}\n"));
        let ItemKind::Fn(decl) = &file.items[0].kind else {
            panic!("expected a fn");
        };
        decl.body.as_ref().expect("a body").lead
    };
    for body in [
        "a\n-b",
        "a // c\n*b",
        "a()\n&b + 1",
        "(if a { b } else { c })\n-b",
        "a\n\n-b",
        "a\n// c\n-b",
        "a\n[b]",
    ] {
        assert_eq!(lead(body), TailLead::Continues, "{body}");
    }
    for body in [
        "a;\n-b",
        "a; -b",
        "a\n(-b)",
        "return a;\n-b",
        "let c = a;\n-b",
        "a;\n[b]",
        "a\nreturn -b",
        "a;\n&&b",
    ] {
        assert_eq!(lead(body), TailLead::Apart, "{body}");
    }
    for body in [
        "let c = a\n-c",
        "let c = a\n-g(\"{c}\")",
        "let _c = a\n-b",
        "let Some(c) = a else { b }\n-b",
        "a\n[b, c]",
        "a\n[]",
        "c = a\n-b",
        "if a { b }\n-b",
        "a\n*b += 1",
        "-b",
        "a\nb",
        "a\n(b)",
        "debug_assert!(a);\n-b",
    ] {
        assert_eq!(lead(body), TailLead::Free, "{body}");
    }
}
