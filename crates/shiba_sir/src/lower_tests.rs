//! Snapshots of the SIR each construct turns into.

use shiba_ast::{File, Symbol};
use shiba_diag::ErrorSink;
use shiba_hir::{DefId, DefKind, Package, PkgId};
use shiba_resolve::{collect, resolve, ModulePath, Roots};
use shiba_span::FileId;
use shiba_typeck::{typeck_body, GlobalCtxt};

use crate::lower_body;

fn parse(source: &str) -> File {
    let mut sink = ErrorSink::new();
    let tokens = shiba_lexer::tokenize(FileId(0), source, &mut sink);
    let file = shiba_parser::parse_file(FileId(0), source, &tokens, &mut sink);
    assert!(
        !sink.has_errors(),
        "unexpected parse errors: {:#?}",
        sink.diagnostics()
    );
    file
}

fn find(package: &Package, name: &str) -> DefId {
    let root = package
        .iter_defs()
        .find(|(_, data)| data.kind == DefKind::Mod && data.parent.is_none())
        .map(|(id, _)| id)
        .expect("a root module");
    package
        .child_named(root, Symbol::intern(name), false)
        .unwrap_or_else(|| panic!("`{name}` is declared"))
}

/// Lower the function `name` of `source`, followed by its closure bodies.
fn lower(source: &str, name: &str) -> String {
    let files = vec![(ModulePath::root(), parse(source))];
    let (mut package, sink) = collect(PkgId(0), files.clone());
    assert!(
        !sink.has_errors(),
        "unexpected collect errors: {:#?}",
        sink.diagnostics()
    );
    let mut sink = resolve(&mut package, &files, &Roots::default());
    let (ctxt, mut global) = GlobalCtxt::build(&package);
    sink.extend(global.take());
    assert!(
        sink.is_empty(),
        "unexpected errors: {:#?}",
        sink.diagnostics()
    );
    let def = find(&package, name);
    let (results, sink) = typeck_body(&ctxt, def);
    assert!(
        sink.is_empty(),
        "unexpected type errors: {:#?}",
        sink.diagnostics()
    );
    let lowered = lower_body(&ctxt, def, &results).expect("a body to lower");
    let mut out = lowered.body.display(&ctxt).to_string();
    for (index, (_, body)) in lowered.closures.iter().enumerate() {
        out.push_str(&format!("\n// closure {index}\n{}", body.display(&ctxt)));
    }
    out
}

#[test]
fn a_trait_object_receiver_is_copied_not_moved() {
    let source = "\
trait Show {
    fn show(&self, out: &mut Out)
}
struct Out {
    n: usize
}
fn f(values: &[&dyn Show], out: &mut Out) {
    let mut used = 0
    values[used].show(out)
}
";
    let sir = lower(source, "f");
    assert!(sir.contains("= copy (*_1)[_6]"), "{sir}");
    assert!(!sir.contains("move (*_1)"), "{sir}");
}

#[test]
fn a_borrow_through_a_pointer_does_not_read_the_value() {
    let source = "\
fn g(pointer: *const i32, fallback: &i32) -> &i32 {
    return unsafe {
        &*pointer
    }
}
";
    let sir = lower(source, "g");
    assert!(!sir.contains("move (*_"), "{sir}");
}

#[test]
fn arithmetic_checks_overflow_and_division() {
    let source = "\
fn arith(a: i32, b: i32) -> i32 {
    return a + b * a - b / a
}
";
    insta::assert_snapshot!(lower(source, "arith"));
}

#[test]
fn if_else_is_a_switch_on_the_condition() {
    let source = "\
fn pick(a: i32) -> i32 {
    let v = if a > 0 {
        1
    } else {
        2
    }
    return v
}
";
    insta::assert_snapshot!(lower(source, "pick"));
}

#[test]
fn a_loop_takes_its_value_from_a_break() {
    let source = "\
fn count(n: i32) -> i32 {
    let mut i = 0
    let x = loop {
        i += 1
        if i > n {
            break i
        }
    }
    return x
}
";
    insta::assert_snapshot!(lower(source, "count"));
}

#[test]
fn a_match_tests_each_arm_in_turn() {
    let source = "\
enum Shape {
    Circle(i32)
    Empty
}

fn area(s: Shape) -> i32 {
    let v = match s {
        Shape::Circle(r) if r > 0 => { r }
        Shape::Circle(r) => { 0 - r }
        Shape::Empty => { 0 }
    }
    return v
}
";
    insta::assert_snapshot!(lower(source, "area"));
}

#[test]
fn a_question_mark_returns_the_error_variant() {
    let source = "\
enum Result<T, E> {
    Ok(T)
    Err(E)
}

fn g(ok: bool) -> Result<i32, i32> {
    if ok {
        return Result::Ok(1)
    }
    return Result::Err(2)
}

fn f(ok: bool) -> Result<i32, i32> {
    let x = g(ok)?
    return Result::Ok(x)
}
";
    insta::assert_snapshot!(lower(source, "f"));
}

#[test]
fn a_closure_captures_by_reference_or_by_move() {
    let source = "\
fn f(a: i32) -> i32 {
    let by_ref = fn(x: i32) -> i32 { x + a }
    let by_move = move fn(x: i32) -> i32 { x + a }
    return a
}
";
    insta::assert_snapshot!(lower(source, "f"));
}

#[test]
fn struct_tuple_and_array_values_are_aggregates() {
    let source = "\
struct Point {
    x: i32
    y: i32
}

fn make() -> (Point, (i32, i32), [i32; 3]) {
    return (Point { x: 1, y: 2 }, (3, 4), [5, 6, 7])
}
";
    insta::assert_snapshot!(lower(source, "make"));
}

#[test]
fn a_method_call_borrows_its_receiver() {
    let source = "\
struct Counter {
    n: i32
}

impl Counter {
    fn value(&self) -> i32 {
        return self.n
    }
}

fn f() -> i32 {
    let c = Counter { n: 7 }
    return c.value()
}
";
    insta::assert_snapshot!(lower(source, "f"));
}

#[test]
fn an_index_checks_its_bounds() {
    let source = "\
fn get(a: [i32; 3], i: usize) -> i32 {
    return a[i]
}
";
    insta::assert_snapshot!(lower(source, "get"));
}

#[test]
fn a_const_array_is_indexed_in_place() {
    let source = "\
const TABLE: [u32; 4] = [1, 2, 3, 4]
fn f(i: usize) -> u32 {
    return TABLE[i]
}
";
    let sir = lower(source, "f");
    assert!(sir.contains("&raw const TABLE"), "{sir}");
    assert!(!sir.contains("= ["), "{sir}");
}

#[test]
fn a_const_struct_is_read_in_place() {
    let source = "\
struct P {
    x: i64
    y: i64
}
const ORIGIN: P = P { x: 1, y: 2 }
fn f() -> i64 {
    return ORIGIN.y
}
";
    let sir = lower(source, "f");
    assert!(sir.contains("&raw const ORIGIN"), "{sir}");
    assert!(!sir.contains("zeroed"), "{sir}");
}
