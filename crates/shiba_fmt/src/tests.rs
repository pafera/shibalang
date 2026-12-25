use std::path::{Path, PathBuf};

use shiba_ast::File;
use shiba_span::SourceMap;

use crate::{format_file, is_canonical};

fn parse(source: &str) -> (File, SourceMap) {
    let mut sm = SourceMap::new();
    let id = sm.add_file("<test>", source);
    let mut sink = shiba_diag::ErrorSink::new();
    let tokens = shiba_lexer::tokenize(id, source, &mut sink);
    let file = shiba_parser::parse_file(id, source, &tokens, &mut sink);
    assert!(
        !sink.has_errors(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
    (file, sm)
}

fn format(source: &str) -> String {
    let (file, sm) = parse(source);
    format_file(&file, &sm)
}

fn fmt_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fmt")
}

fn fixtures(extension: &str) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(fmt_dir())
        .expect("tests/fmt")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some(extension))
        .collect();
    paths.sort();
    paths
}

#[test]
fn every_fixture_matches_its_expected_file() {
    let paths = fixtures("shiba");
    assert!(!paths.is_empty(), "no fixtures in {}", fmt_dir().display());
    for path in paths {
        let source = std::fs::read_to_string(&path).expect("read");
        let expected_path = path.with_extension("expected");
        let expected = std::fs::read_to_string(&expected_path)
            .unwrap_or_else(|_| panic!("missing {}", expected_path.display()));
        assert_eq!(format(&source), expected, "{}", path.display());
    }
}

#[test]
fn every_expected_file_is_a_fixed_point() {
    let paths = fixtures("expected");
    assert!(!paths.is_empty(), "no expected files");
    for path in paths {
        let expected = std::fs::read_to_string(&path).expect("read");
        assert_eq!(format(&expected), expected, "{}", path.display());
    }
}

#[test]
fn formatting_is_idempotent() {
    let source = "fn f( )  ->  i32{let x=1\nx+1}";
    let once = format(source);
    assert_eq!(format(&once), once);
}

#[test]
fn a_canonical_file_is_recognised() {
    let source = format("fn f() {\n    let x = 1\n}\n");
    let (file, sm) = parse(&source);
    assert!(is_canonical(&file, &sm, &source));
    assert!(!is_canonical(&file, &sm, "fn f() {}\n"));
}

#[test]
fn std_is_a_fixed_point_when_present() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    if !dir.exists() {
        return;
    }
    let mut stack = vec![dir];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                // `std/target` holds generated sources, not the library's own.
                if path.file_name().and_then(|name| name.to_str()) != Some("target") {
                    stack.push(path);
                }
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("shiba") {
                let source = std::fs::read_to_string(&path).expect("read");
                let (file, sm) = parse(&source);
                let formatted = format_file(&file, &sm);
                if std::env::var("SHIBA_FMT_BLESS").is_ok() && formatted != source {
                    std::fs::write(&path, &formatted).expect("write");
                    continue;
                }
                assert_eq!(formatted, source, "{}", path.display());
            }
        }
    }
}

// ---- layout rules --------------------------------------------------------

#[test]
fn four_space_indent_and_one_statement_per_line() {
    assert_eq!(
        format("fn f() {\nlet x = 1\nlet y = 2\nx + y\n}\n"),
        "fn f() {\n    let x = 1\n    let y = 2\n    x + y\n}\n"
    );
}

#[test]
fn a_single_field_struct_stays_on_one_line() {
    assert_eq!(
        format("struct Point {\n    x: f64\n}\n"),
        "struct Point { x: f64 }\n"
    );
    assert_eq!(
        format("struct Point {\n    x: f64\n    y: f64\n}\n"),
        "struct Point {\n    x: f64\n    y: f64\n}\n"
    );
}

#[test]
fn struct_literal_fields_get_trailing_commas_when_broken() {
    // Written on one line and fitting, it stays there.
    assert_eq!(
        format("fn f() {\n    let p = Point { x: 1,  y: 2 }\n}\n"),
        "fn f() {\n    let p = Point { x: 1, y: 2 }\n}\n"
    );
    assert_eq!(
        format("fn f() {\n    let p = Point { x: 1,\n y: 2 }\n}\n"),
        "fn f() {\n    let p = Point {\n        x: 1,\n        y: 2,\n    }\n}\n"
    );
    assert_eq!(
        format("fn f() {\n    let p = Point { x: 1 }\n}\n"),
        "fn f() {\n    let p = Point { x: 1 }\n}\n"
    );
}

#[test]
fn a_long_list_breaks_after_commas() {
    let long = "a".repeat(80);
    let source = format!("fn f() {{\n    g({long}, {long})\n}}\n");
    let expected = format!("fn f() {{\n    g(\n        {long},\n        {long},\n    )\n}}\n");
    assert_eq!(format(&source), expected);
}

#[test]
fn use_items_are_sorted_into_groups() {
    let source = "use pkg::a\nuse std::b\nuse ext::c\nuse std::a\n";
    assert_eq!(
        format(source),
        "use std::a\nuse std::b\n\nuse ext::c\n\nuse pkg::a\n"
    );
}

#[test]
fn there_is_exactly_one_blank_line_between_items() {
    assert_eq!(
        format("fn a() {}\n\n\n\nfn b() {}\n"),
        "fn a() {}\n\nfn b() {}\n"
    );
}

#[test]
fn parentheses_follow_precedence() {
    assert_eq!(
        format("fn f() {\n    let x = (1 + 2) * 3\n}\n"),
        "fn f() {\n    let x = (1 + 2) * 3\n}\n"
    );
    assert_eq!(
        format("fn f() {\n    let x = 1 + 2 * 3\n}\n"),
        "fn f() {\n    let x = 1 + 2 * 3\n}\n"
    );
    assert_eq!(
        format("fn f() {\n    let x = -x.abs()\n}\n"),
        "fn f() {\n    let x = -x.abs()\n}\n"
    );
}

#[test]
fn mixed_logical_operators_keep_their_parentheses() {
    assert_eq!(
        format("fn f() {\n    let x = (a && b) || c\n}\n"),
        "fn f() {\n    let x = (a && b) || c\n}\n"
    );
}

#[test]
fn a_comparison_in_a_bitwise_chain_keeps_its_parentheses() {
    let text = "fn f() {\n    let x = a ^ ((f & 4) != 0)\n    let y = (a < b) | c\n}\n";
    assert_eq!(format(text), text);
}

#[test]
fn comments_keep_their_place() {
    assert_eq!(
        format("// Header.\nfn f() {\n    // Body.\n    let x = 1  // Trailing.\n}\n"),
        "// Header.\nfn f() {\n    // Body.\n    let x = 1  // Trailing.\n}\n"
    );
}

#[test]
fn doc_comments_stay_doc_comments() {
    assert_eq!(
        format("/// Adds.\nfn add() {}\n"),
        "/// Adds.\nfn add() {}\n"
    );
}

#[test]
fn literals_are_re_escaped() {
    assert_eq!(
        format("fn f() {\n    let s = \"a\\\"b\\n\"\n}\n"),
        "fn f() {\n    let s = \"a\\\"b\\n\"\n}\n"
    );
    assert_eq!(
        format("fn f() {\n    let x = 0xff\n}\n"),
        "fn f() {\n    let x = 0xff\n}\n"
    );
    assert_eq!(
        format("fn f() {\n    let x = 1.0\n}\n"),
        "fn f() {\n    let x = 1.0\n}\n"
    );
}

/// `SHIBA_FMT_BLESS=1 cargo test -p shiba_fmt` rewrites the `.expected` files.
#[test]
fn bless_fixture_expected_files() {
    if std::env::var("SHIBA_FMT_BLESS").is_err() {
        return;
    }
    for path in fixtures("shiba") {
        let source = std::fs::read_to_string(&path).expect("read");
        let formatted = format(&source);
        std::fs::write(path.with_extension("expected"), formatted).expect("write");
    }
}

// ---- audit fixes -----------------------------------------------------------

fn big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(f)
        .expect("spawn")
        .join()
        .expect("join")
}

/// Formats `source` and asserts the result is a fixed point.
fn stable(source: &str) -> String {
    let once = format(source);
    assert_eq!(format(&once), once, "not idempotent:\n{once}");
    once
}

#[test]
fn fe_a_comment_only_file_keeps_its_comments() {
    assert_eq!(stable("// one\n// two\n"), "// one\n// two\n");
}

#[test]
fn fe_trailing_and_dangling_comments_stay_in_scope() {
    let source = "fn f() {\n    // empty\n}\n\nfn g() {\n    let x = 1\n    // end\n}\n\nstruct S {\n    a: i32\n    // end\n}\n\n// eof\n";
    assert_eq!(stable(source), source);
}

#[test]
fn fe_attribute_comment_stays_on_the_attribute() {
    let source = "#[derive(Debug)]  // note\nstruct S {\n    a: i32\n    b: i32\n}\n";
    assert_eq!(stable(source), source);
}

#[test]
fn fe_argument_comments_stay_in_the_call() {
    let source = "fn f() {\n    g(\n        1,  // one\n        // before two\n        2,\n        // last\n    )\n    h()\n}\n";
    assert_eq!(stable(source), source);
}

#[test]
fn fe_use_comments_travel_with_their_import() {
    let source = "use std::b  // b\n// for a\nuse std::a\n";
    assert_eq!(stable(source), "// for a\nuse std::a\nuse std::b  // b\n");
}

#[test]
fn fe_comment_text_is_kept() {
    assert_eq!(stable("//\n//   \n//x\n////y\n"), "//\n//\n// x\n////y\n");
}

#[test]
fn a_bang_comment_stays_as_written() {
    let source = "//! stdout:\n//! 1\nfn main() {\n    return\n}\n";
    assert_eq!(stable(source), source);
    assert_eq!(
        stable("//!x\nfn main() {\n    return\n}\n"),
        "//!x\nfn main() {\n    return\n}\n"
    );
}

#[test]
fn fe_literals_keep_their_source_text() {
    let source = "fn f() {\n    let a = 0xFF\n    let b = 1_000u32\n    let c = 1e300\n    let d = 0b1010\n    let e = '\\u{41}'\n    let g = \"\\x41\"\n}\n";
    assert_eq!(stable(source), source);
}

#[test]
fn fe_operands_keep_the_parentheses_that_matter() {
    let source = "fn f() {\n    let a = (1 == 1) != (2 == 2)\n    let b = (x < y) == (y < x)\n    let c = (x as usize) < y\n    let d = x - (y - 1)\n    let e = (x + y) * z\n}\n";
    assert_eq!(stable(source), source);
    assert_eq!(
        stable("fn f() {\n    let a = (t.0).1\n}\n"),
        "fn f() {\n    let a = t.0.1\n}\n"
    );
}

#[test]
fn fe_the_parameter_list_breaks_before_the_generic_list() {
    let source = "fn long_name<TypeNumberOne, TypeNumberTwo>(first_argument: TypeNumberOne, second_argument: TypeNumberTwo) -> i32 {}\n";
    assert_eq!(
        stable(source),
        "fn long_name<TypeNumberOne, TypeNumberTwo>(\n    first_argument: TypeNumberOne,\n    second_argument: TypeNumberTwo,\n) -> i32 {}\n"
    );
}

#[test]
fn fe_long_arithmetic_chains_wrap() {
    let terms = ["some_long_name"; 10].join(" + ");
    let out = stable(&format!("fn f() {{\n    let x = {terms}\n}}\n"));
    assert!(out.lines().all(|line| line.len() <= 100), "{out}");
    assert!(out.lines().count() > 3);
}

#[test]
fn fe_a_ten_thousand_term_chain_formats_and_parses() {
    let source = format!(
        "fn f() {{\n    let x = {}\n}}\n",
        vec!["1"; 10_000].join(" + ")
    );
    let ok = big_stack(move || {
        let once = format(&source);
        let twice = format(&once);
        once == twice && once.lines().all(|line| line.len() <= 100)
    });
    assert!(ok);
}

#[test]
fn a_call_of_a_field_keeps_its_parentheses() {
    let source = "fn f(h: &H) -> i32 {\n    (h.f)(1)\n}\n";
    assert_eq!(format(source), source);
}

#[test]
fn const_generics_print_bare_names_and_literals() {
    let source = "struct Buf<const N: usize> {\n    data: [u8; N]\n}\n\n\
                  fn f<T, const N: usize>(a: [T; N]) -> Buf<{ N }> {\n    \
                  let b: Buf<{ 4 }> = Buf::<4>::new()\n    return g::<T, { N + 1 }>(a)\n}\n";
    let want = "struct Buf<const N: usize> { data: [u8; N] }\n\n\
                fn f<T, const N: usize>(a: [T; N]) -> Buf<N> {\n    \
                let b: Buf<4> = Buf::<4>::new()\n    g::<T, { N + 1 }>(a)\n}\n";
    assert_eq!(format(source), want);
    assert_eq!(format(want), want);
}

/// An empty file is canonical as it is.
#[test]
fn an_empty_file_stays_empty() {
    assert_eq!(format(""), "");
    assert_eq!(format("\n\n"), "");
}

/// The template and argument texts `println` gets after the parser's hole
/// rewrite, which is what runs.
fn format_call(source: &str) -> (String, Vec<String>) {
    use shiba_ast::{ExprKind, ItemKind, Lit, StmtKind};
    let (file, sm) = parse(source);
    let ItemKind::Fn(decl) = &file.items[0].kind else {
        panic!("fn main");
    };
    let body = decl.body.as_ref().expect("body");
    let call = body
        .stmts
        .iter()
        .find_map(|stmt| match &stmt.kind {
            StmtKind::Expr(expr) => Some(expr),
            _ => None,
        })
        .or(body.tail.as_deref())
        .expect("the call");
    let ExprKind::Call(_, args) = &call.kind else {
        panic!("a call: {source}");
    };
    let ExprKind::Lit(Lit::Str(template)) = &args[0].kind else {
        panic!("a template");
    };
    let rest = args[1..]
        .iter()
        .map(|arg| match &arg.kind {
            ExprKind::Path(path, None) => path.segments[0].name.as_str().to_string(),
            _ => sm.snippet(arg.span).to_string(),
        })
        .collect();
    (template.clone(), rest)
}

/// An escape other than a brace's stays as written.
#[test]
fn a_template_keeps_its_unicode_escapes() {
    let source = "fn f(bucket: i32, cap: i32) -> String {\n    format(\"{bucket}\\u{0}{cap}\\u{0}{}\", 1)\n}\n";
    assert_eq!(format(source), source);
}

/// Over generated templates, `fmt` keeps what runs, and is idempotent.
#[test]
fn fmt_never_changes_a_format_template() {
    const PIECES: [&str; 18] = [
        "a", " ", "\\\"", ":", "{{", "}}", "{}", "{:?}", "{a}", "{b:>3}", "{", "}", "\\n", ",",
        "{a:?}", "\\u{7b}", "\\u{7d}", "{:>5}",
    ];
    let mut seed: u64 = 0x5eed;
    let mut next = |bound: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as usize % bound
    };
    for _ in 0..20000 {
        let mut template = String::new();
        let mut args = Vec::new();
        for _ in 0..next(9) {
            let piece = PIECES[next(PIECES.len())];
            template.push_str(piece);
            if piece == "{}" || piece == "{:?}" {
                args.push(["a", "b", "a + 1"][next(3)]);
            }
        }
        let mut call = format!("    println(\"{template}\"");
        for arg in &args {
            call.push_str(", ");
            call.push_str(arg);
        }
        let source = format!("fn main() {{\n    let a = 1\n    let b = 2\n{call})\n}}\n");
        let once = format(&source);
        assert_eq!(format(&once), once, "not idempotent: {source}");
        assert_eq!(
            format_call(&once),
            format_call(&source),
            "{source}\n→\n{once}"
        );
    }
}

#[test]
fn a_raw_identifier_is_written_only_where_the_name_is_a_keyword() {
    // One canonical form — `r#` exactly when the name is a keyword.
    assert_eq!(
        format("fn f() {\n    let r#match = 1\n    let r#plain = 2\n}\n"),
        "fn f() {\n    let r#match = 1\n    let plain = 2\n}\n"
    );
    // `mod r#import` keeps its prefix, and a field too.
    let source = "mod r#import {\n    pub fn go() -> i32 {\n        1\n    }\n}\n";
    assert_eq!(format(source), source);
    assert_eq!(
        format("struct S {\nr#type: i32\n}\n"),
        "struct S { r#type: i32 }\n"
    );
}

#[test]
fn a_relaxed_sized_bound_prints_first() {
    // `?Sized` is a bound of its own, written before the traits.
    let source = "impl<T> Box<T> where T: ?Sized + Display {\n    fn fmt(&self) {}\n}\n";
    assert_eq!(format(source), source);
    // Written last, it moves first: one canonical spelling.
    assert_eq!(
        format("impl<T> Box<T> where T: Display + ?Sized {\n}\n"),
        "impl<T> Box<T> where T: ?Sized + Display {}\n"
    );
    // A clause with no trait at all keeps its `?Sized`.
    assert_eq!(
        format("impl<T> Box<T> where T: ?Sized {\n}\n"),
        "impl<T> Box<T> where T: ?Sized {}\n"
    );
}

#[test]
fn an_extern_fn_where_clause_keeps_the_next_doc_comment() {
    // The clause's last bound is not the item's last token, so the
    // next item's doc must not be read as a trailing comment of it.
    let source = "extern \"shiba-intrinsic\" {\n    /// A.\n    fn a<T>(pointer: *mut T) where T: ?Sized\n    /// B.\n    fn b<T>(pointer: *const T) -> T\n}\n";
    assert_eq!(format(source), source);
    // A plain bound on an extern fn must keep it too.
    let plain = "extern \"shiba-intrinsic\" {\n    /// A.\n    fn a<T>(pointer: *mut T) where T: Hash\n    /// B.\n    fn b<T>(pointer: *const T) -> T\n}\n";
    assert_eq!(format(plain), plain);
}

#[test]
fn a_comment_after_a_where_clause_without_a_body_stays_there() {
    let source = "// A.\nstruct A<T> where T: Copy\n\n// B.\nstruct B<T>(T) where T: Copy  // Of B.\n\n// C.\ntrait C {\n    fn a<T>(t: T) where T: Copy\n    // F.\n    fn b()\n}\n";
    assert_eq!(format(source), source);
    // As does one after a last comma.
    let comma = "struct A<T>\nwhere\n    T: Copy,\n\n// B.\nstruct B\n";
    let once = "struct A<T> where T: Copy\n\n// B.\nstruct B\n";
    assert_eq!(format(comma), once);
    // A `;` on its own line still ends the item.
    let semi = "struct A<T>\nwhere\n    T: Copy\n;\n\n// B.\nstruct B\n";
    assert_eq!(format(semi), once);
}

#[test]
fn a_trait_where_clause_and_a_bound_on_a_type_with_arguments_are_kept() {
    let source = "trait K<'a>: Debug where Self: 'a, T: Debug {}\n\nfn f<T>() where Wr<T>: O {}\n";
    let once = format(source);
    assert!(
        once.contains("where") && once.contains("Wr<T>: O"),
        "{once}"
    );
    assert_eq!(format(&once), once);
}

#[test]
fn a_lone_type_argument_stays_on_its_line() {
    // The parameters break, `Into<String>` does not.
    let source = "fn a_rather_long_function_name_to_fill_the_line_up_to_the_limit_of_it_all(name: impl Into<String>) {}\n";
    let out = format(source);
    assert!(out.contains("name: impl Into<String>,\n"), "{out}");
    let long = "struct S {\n    a_field_name_long_enough_to_push_the_type_past_the_line: Vec<AVeryLongTypeNameThatGoesOverTheWidthOfOneLine>\n}\n";
    assert_eq!(format(long), long);
}

#[test]
fn width_is_measured_in_columns() {
    // A wide character is two columns, a combining mark none.
    let wide = "\u{4e16}".repeat(40);
    let source = format!("fn main() {{\n    call(\"{wide}\", \"{wide}\")\n}}\n");
    assert!(format(&source).contains("call(\n"), "{}", format(&source));
    let marks = "e\u{301}".repeat(30);
    let source = format!("fn main() {{\n    call(\"{marks}\", \"{marks}\")\n}}\n");
    assert_eq!(format(&source), source);
}

#[test]
fn a_lone_path_type_argument_stays_on_its_line() {
    // `FnMut(T)` is not split to absorb a long where clause.
    let source = "fn flat_map<U, J, F>(self, f: F) -> FlatMap<Self, F, J> where F: FnMut(T) -> U, U: IntoIterator<IntoIter = J> {}\n";
    let out = format(source);
    assert!(out.contains("FnMut(T) -> U,"), "{out}");
}

#[test]
fn a_long_where_clause_breaks_after_a_comma_or_a_plus() {
    let source = "fn eq<J, K>(\n    self,\n    other: J,\n) -> bool where J: IntoIterator<IntoIter = K>, K: DoubleEndedIterator + ExactSizeIterator + Iterator<Item = T>, T: PartialEq<T> {}\n";
    let out = format(source);
    assert!(out.lines().all(|line| line.len() <= 100), "{out}");
    assert!(
        out.starts_with("fn eq<J, K>(\n    self,\n    other: J,\n) -> bool where"),
        "{out}"
    );
    for line in out.lines().skip(3).filter(|line| !line.ends_with("{}")) {
        assert!(line.ends_with(',') || line.ends_with(" +"), "{out}");
    }
    assert_eq!(format(&out), out);
    // One bound list too long for any line breaks after its `+`.
    let source = "impl<I, T> DoubleEndedIterator for Enumerate<I> where I: DoubleEndedIterator + ExactSizeIterator + Iterator<Item = T> {}\n";
    let out = format(source);
    assert!(out.lines().all(|line| line.len() <= 100), "{out}");
    assert_eq!(format(&out), out);
}

#[test]
fn a_where_clause_breaks_instead_of_the_return_type() {
    // The return or `Self` type stays whole when the clause can wrap.
    for source in [
        "fn flat_map<U, J, F>(self, f: F) -> FlatMap<Self, F, J> where F: FnMut(T) -> U, U: IntoIterator<IntoIter = J> {}\n",
        "impl<A, B, C> PartialEq<(A, B, C)> for (A, B, C) where A: PartialEq<A>, B: PartialEq<B>, C: PartialEq<C> {}\n",
        "fn partition<C, P>(self, predicate: P) -> (C, C) where C: Default + Extend<T>, P: FnMut(&T) -> bool {}\n",
    ] {
        let out = format(source);
        let first = out.lines().next().unwrap_or_default();
        assert!(first.contains(" where ") && first.ends_with(','), "{out}");
        assert_eq!(out.lines().count(), 2, "{out}");
        assert_eq!(format(&out), out);
    }
}
