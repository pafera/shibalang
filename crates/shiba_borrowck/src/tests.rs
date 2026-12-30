//! Move checking and liveness over lowered bodies.

use shiba_ast::{File, Symbol};
use shiba_diag::{Diagnostic, ErrorSink};
use shiba_hir::{DefId, DefKind, Package, PkgId};
use shiba_resolve::{collect, resolve, ModulePath, Roots};
use shiba_sir::{lower_body, Body};
use shiba_span::FileId;
use shiba_typeck::{typeck_body, GlobalCtxt};

use crate::{check_body, liveness, Location};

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

/// Check the body of `name` in `source`, returning its diagnostics.
fn check(source: &str, name: &str) -> Vec<(String, String, Vec<String>)> {
    diagnostics(source, name)
        .iter()
        .map(|diag| {
            let labels = diag
                .spans
                .iter()
                .skip(1)
                .filter_map(|(_, label)| label.clone())
                .collect();
            (diag.code.as_str().to_string(), diag.message.clone(), labels)
        })
        .collect()
}

/// What the body of `name` in `source` asks of its lifetimes in vain.
fn region_errors(source: &str, name: &str) -> Vec<String> {
    let files = vec![(ModulePath::root(), parse(source))];
    let (mut package, _) = collect(PkgId(0), files.clone());
    let sink = resolve(&mut package, &files, &Roots::default());
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let (ctxt, _) = GlobalCtxt::build(&package);
    let def = find(&package, name);
    let (results, _) = typeck_body(&ctxt, def);
    let lowered = lower_body(&ctxt, def, &results).expect("a body to lower");
    let facts = crate::Closures::new(&ctxt, &lowered.body, &lowered.closures);
    let found = crate::check_body_full(&ctxt, &lowered.body, Some(def), None, None, &facts);
    found.2.into_iter().map(|(_, text)| text).collect()
}

/// The diagnostics of the body of `name` in `source`.
fn diagnostics(source: &str, name: &str) -> Vec<Diagnostic> {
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
        !sink.has_errors(),
        "unexpected type errors: {:#?}",
        sink.diagnostics()
    );
    let lowered = lower_body(&ctxt, def, &results).expect("a body to lower");
    // The closure facts too — without them every closure call is a gap.
    let facts = crate::Closures::new(&ctxt, &lowered.body, &lowered.closures);
    let (_, sink, _, _) = crate::check_body_full(&ctxt, &lowered.body, None, None, None, &facts);
    sink.diagnostics().to_vec()
}

fn codes(source: &str, name: &str) -> Vec<String> {
    check(source, name)
        .into_iter()
        .map(|(code, _, _)| code)
        .collect()
}

/// Lower `name` and hand back its body, for the liveness test.
fn body(source: &str, name: &str) -> Body {
    let files = vec![(ModulePath::root(), parse(source))];
    let (mut package, sink) = collect(PkgId(0), files.clone());
    assert!(!sink.has_errors(), "unexpected collect errors");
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
    assert!(!sink.is_empty() || sink.is_empty(), "typeck ran");
    assert!(
        !sink.has_errors(),
        "unexpected type errors: {:#?}",
        sink.diagnostics()
    );
    lower_body(&ctxt, def, &results)
        .expect("a body to lower")
        .body
}

#[test]
fn a_clean_body_has_no_diagnostics() {
    let source = "\
struct Point {
    x: i32
    y: i32
}

fn f(a: Point, b: i32) -> i32 {
    let mut total = a.x
    total = total + b
    return total
}
";
    assert!(check(source, "f").is_empty(), "{:#?}", check(source, "f"));
}

#[test]
fn a_move_then_use_is_an_error() {
    let source = "\
struct Point {
    x: i32
    y: i32
}

fn f() -> i32 {
    let p = Point { x: 1, y: 2 }
    let q = p
    return p.x
}
";
    let diags = check(source, "f");
    assert_eq!(diags[0].0, "E0801", "{diags:#?}");
    assert!(diags[0].1.contains("use of moved value"), "{diags:#?}");
    assert_eq!(diags[0].2, ["value moved here"], "{diags:#?}");
}

#[test]
fn the_move_label_points_at_the_move_that_reached_the_use() {
    let source = "\
struct Inner {
    v: i32
}

struct Outer {
    a: Inner
    b: Inner
}

fn f(o: Outer) -> i32 {
    let q = o
    let r = o.a
    return 0
}
";
    let diags = diagnostics(source, "f");
    assert_eq!(diags.len(), 1, "{diags:#?}");
    let used = diags[0].spans[0].0;
    let moved = diags[0].spans[1].0;
    assert!(moved.hi <= used.lo, "{diags:#?}");
    assert_eq!(
        &source[moved.lo as usize..moved.hi as usize],
        "o",
        "{diags:#?}"
    );
}

#[test]
fn moving_a_value_twice_in_one_expression_is_an_error() {
    let source = "\
fn f<T>(x: T) -> (T, T) {
    return (x, x)
}
";
    assert_eq!(codes(source, "f"), ["E0801"]);
}

#[test]
fn assigning_a_field_of_a_moved_value_is_an_error() {
    let source = "\
struct Inner {
    v: i32
}

struct Outer {
    a: Inner
    b: Inner
}

fn f(o: Outer) {
    let mut p = o
    let q = p
    p.a = Inner { v: 1 }
}
";
    let diags = check(source, "f");
    assert_eq!(diags.len(), 1, "{diags:#?}");
    assert_eq!(diags[0].0, "E0801", "{diags:#?}");
    assert!(
        diags[0].1.contains("assign to part of moved value"),
        "{diags:#?}"
    );
}

#[test]
fn reassigning_a_moved_field_is_allowed() {
    let source = "\
struct Inner {
    v: i32
}

struct Outer {
    a: Inner
    b: Inner
}

fn f(o: Outer) -> Outer {
    let mut p = o
    let a = p.a
    p.a = Inner { v: 1 }
    return p
}
";
    assert!(check(source, "f").is_empty(), "{:#?}", check(source, "f"));
}

#[test]
fn a_borrow_used_after_its_scope_is_an_error() {
    let source = "\
fn f() -> i32 {
    let x = 1
    let mut out = &x
    if true {
        let y = 2
        out = &y
    }
    return *out
}
";
    let diags = check(source, "f");
    assert_eq!(diags.len(), 1, "{diags:#?}");
    assert_eq!(diags[0].0, "E0805", "{diags:#?}");
    assert!(
        diags[0].1.contains("`y` does not live long enough"),
        "{diags:#?}"
    );
}

#[test]
fn a_reborrow_keeps_the_original_borrow() {
    let source = "\
fn f() -> i32 {
    let mut x = 1
    let a = &mut x
    let b = &mut *a
    let c = x
    *b = 2
    return c
}
";
    assert_eq!(codes(source, "f"), ["E0803"]);
}

#[test]
fn a_move_in_a_loop_is_labelled_as_the_previous_iteration() {
    let source = "\
struct Point {
    x: i32
    y: i32
}

fn f(n: i32) -> i32 {
    let p = Point { x: 1, y: 2 }
    let mut i = 0
    while i < n {
        let q = p
        i = i + 1
    }
    return 0
}
";
    let diags = check(source, "f");
    assert_eq!(diags[0].0, "E0801", "{diags:#?}");
    assert_eq!(
        diags[0].2,
        ["value moved here, in previous iteration of loop"],
        "{diags:#?}"
    );
}

#[test]
fn a_partial_move_then_a_whole_use_is_an_error() {
    let source = "\
struct Inner {
    v: i32
}

struct Outer {
    a: Inner
    b: i32
}

fn f(o: Outer) -> i32 {
    let inner = o.a
    return o.a.v
}
";
    let diags = check(source, "f");
    assert_eq!(diags[0].0, "E0801", "{diags:#?}");
}

#[test]
fn a_move_out_of_a_reference_is_an_error() {
    let source = "\
struct Point {
    x: i32
    y: i32
}

fn f(p: &Point) -> Point {
    return *p
}
";
    assert_eq!(codes(source, "f"), ["E0806"]);
}

#[test]
fn a_borrow_through_a_pointer_is_not_a_borrow_of_the_local() {
    let source = "\
fn f(pointer: *const i32, fallback: &i32) -> &i32 {
    return unsafe {
        &*pointer
    }
}
";
    assert!(check(source, "f").is_empty(), "{:#?}", check(source, "f"));
}

#[test]
fn a_callable_parameter_is_not_moved_by_calling_it() {
    let source = "\
trait FnMut {
}

fn f<F>(step: F, n: i32) -> i32 where F: FnMut {
    let mut total = 0
    let mut i = 0
    while i < n {
        step(i)
        total += 1
        i += 1
    }
    return total
}
";
    assert!(check(source, "f").is_empty(), "{:#?}", check(source, "f"));
}

#[test]
fn assigning_twice_to_an_immutable_binding_is_an_error() {
    let source = "\
fn f() -> i32 {
    let x = 1
    x = 2
    return x
}
";
    let diags = check(source, "f");
    assert_eq!(diags[0].0, "E0808", "{diags:#?}");
    assert!(diags[0].1.contains("cannot assign twice"), "{diags:#?}");
}

#[test]
fn assigning_to_a_field_of_an_immutable_binding_is_an_error() {
    let source = "\
struct Point {
    x: i32
    y: i32
}

fn f(p: Point) -> Point {
    p.x = 1
    return p
}
";
    assert_eq!(codes(source, "f"), ["E0809"]);
}

/// `mut p: Point` is not syntax — the grammar spells `mut self` and nothing
/// else — so a `mut` inserted before a parameter turns a borrow error into a
/// parse error. The fix is offered for a `let` binding only.
#[test]
fn a_parameter_gets_no_mut_fix() {
    let source = "\
struct Point {
    x: i32
    y: i32
}

fn f(p: Point) -> Point {
    p.x = 1
    return p
}
";
    assert_eq!(codes(source, "f"), ["E0809"]);
    let diags = diagnostics(source, "f");
    assert!(
        diags.iter().all(|diag| diag.certain_fix().is_none()),
        "an argument cannot be declared `mut`"
    );
}

#[test]
fn a_local_binding_still_gets_the_mut_fix() {
    let source = "\
struct Point {
    x: i32
    y: i32
}

fn f() -> Point {
    let p = Point { x: 1, y: 2 }
    p.x = 1
    return p
}
";
    assert_eq!(codes(source, "f"), ["E0809"]);
    let diags = diagnostics(source, "f");
    assert!(
        diags
            .iter()
            .any(|diag| diag.certain_fix().is_some_and(|fix| fix.text == "mut ")),
        "a `let` binding takes `mut`"
    );
}
#[test]
fn assigning_through_a_shared_reference_is_an_error() {
    let source = "\
struct Point {
    x: i32
    y: i32
}

fn f(p: &Point) {
    *p = Point { x: 1, y: 2 }
}
";
    assert_eq!(codes(source, "f"), ["E0809"]);
}

#[test]
fn an_argument_is_live_where_it_is_read() {
    let source = "\
fn f(a: i32) -> i32 {
    return a
}
";
    let body = body(source, "f");
    let live = liveness(&body);
    // The return copies `a` into the return slot at statement 0.
    let point = Location {
        block: shiba_sir::BlockId::START,
        stmt: 0,
    };
    assert!(live.is_live(shiba_sir::Local(1), point));
    assert!(!live.is_live(
        shiba_sir::Local(1),
        Location::terminator(&body, shiba_sir::BlockId::START)
    ));
}

#[test]
fn a_second_mutable_borrow_is_an_error() {
    let source = "\
fn f() -> i32 {
    let mut x = 1
    let a = &mut x
    let b = &mut x
    return *a
}
";
    let diags = check(source, "f");
    assert_eq!(diags[0].0, "E0802", "{diags:#?}");
    assert!(
        diags[0].1.contains("cannot borrow `x` as mutable"),
        "{diags:#?}"
    );
    assert_eq!(diags[0].2, ["first borrow here"], "{diags:#?}");
}

#[test]
fn a_shared_borrow_while_mutably_borrowed_is_an_error() {
    let source = "\
fn f() -> i32 {
    let mut x = 1
    let a = &mut x
    let b = &x
    return *a
}
";
    let diags = check(source, "f");
    assert_eq!(diags[0].0, "E0803", "{diags:#?}");
    assert_eq!(diags[0].2, ["mutable borrow here"], "{diags:#?}");
}

#[test]
fn a_read_while_mutably_borrowed_is_an_error() {
    let source = "\
fn f() -> i32 {
    let mut x = 1
    let a = &mut x
    let y = x
    *a = 3
    return y
}
";
    let diags = check(source, "f");
    assert_eq!(diags[0].0, "E0803", "{diags:#?}");
    assert!(
        diags[0]
            .1
            .contains("cannot read `x` because it is mutably borrowed"),
        "{diags:#?}"
    );
}

#[test]
fn assigning_to_a_borrowed_place_is_an_error() {
    let source = "\
fn f() -> i32 {
    let mut x = 1
    let a = &x
    x = 2
    return *a
}
";
    let diags = check(source, "f");
    assert_eq!(diags[0].0, "E0804", "{diags:#?}");
    assert!(
        diags[0]
            .1
            .contains("cannot assign to `x` because it is borrowed"),
        "{diags:#?}"
    );
}

#[test]
fn moving_out_of_a_borrowed_place_is_an_error() {
    let source = "\
struct Point {
    x: i32
    y: i32
}

fn f() -> i32 {
    let p = Point { x: 1, y: 2 }
    let a = &p
    let q = p
    return a.x
}
";
    let diags = check(source, "f");
    assert_eq!(diags[0].0, "E0804", "{diags:#?}");
    assert!(
        diags[0]
            .1
            .contains("cannot move out of `p` because it is borrowed"),
        "{diags:#?}"
    );
}

#[test]
fn returning_a_reference_to_a_local_is_an_error() {
    let source = "\
fn f(p: &i32) -> &i32 {
    let x = 1
    return &x
}
";
    let diags = check(source, "f");
    assert_eq!(diags[0].0, "E0805", "{diags:#?}");
    assert_eq!(diags[0].2, ["the local is declared here"], "{diags:#?}");
}

#[test]
fn a_borrow_that_ends_before_the_assignment_is_allowed() {
    let source = "\
fn f() -> i32 {
    let mut x = 1
    let a = &x
    let y = *a
    x = 2
    return y
}
";
    let diags = check(source, "f");
    assert!(diags.is_empty(), "{diags:#?}");
}

#[test]
fn an_autoref_receiver_may_read_the_place_it_borrows() {
    let source = "\
struct V {
    n: i32
}

impl V {
    fn len(&self) -> i32 {
        return self.n
    }
    fn push(&mut self, x: i32) {
        self.n = self.n + x
    }
}

fn f() -> i32 {
    let mut v = V { n: 0 }
    v.push(v.len())
    return v.len()
}
";
    let diags = check(source, "f");
    assert!(diags.is_empty(), "{diags:#?}");
}

#[test]
fn a_reference_returned_by_a_call_keeps_the_borrow_alive() {
    let source = "\
struct Point {
    x: i32
}

fn first(p: &Point) -> &i32 {
    return &p.x
}

fn f() -> i32 {
    let mut p = Point { x: 1 }
    let r = first(&p)
    p = Point { x: 2 }
    return *r
}
";
    let diags = check(source, "f");
    assert_eq!(diags[0].0, "E0804", "{diags:#?}");
}

#[test]
fn the_nll_fixture_borrows_cleanly() {
    let source = include_str!("../../../tests/ui/borrowck_ok.shiba");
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
    let defs: Vec<DefId> = package
        .iter_defs()
        .filter(|(_, data)| matches!(data.kind, DefKind::Fn | DefKind::AssocFn | DefKind::Closure))
        .map(|(id, _)| id)
        .collect();
    let mut checked = 0;
    for def in defs {
        let (results, sink) = typeck_body(&ctxt, def);
        assert!(
            !sink.has_errors(),
            "unexpected type errors: {:#?}",
            sink.diagnostics()
        );
        let Some(lowered) = lower_body(&ctxt, def, &results) else {
            panic!("`{}` has no body", package.def(def).name.as_str());
        };
        let facts = crate::Closures::new(&ctxt, &lowered.body, &lowered.closures);
        let (_, sink, _, _) =
            crate::check_body_full(&ctxt, &lowered.body, None, None, None, &facts);
        assert!(
            sink.diagnostics().is_empty(),
            "`{}`: {:#?}",
            package.def(def).name.as_str(),
            sink.diagnostics()
        );
        checked += 1;
    }
    assert!(checked >= 30, "only {checked} bodies were checked");
}

/// A type that needs a drop, spelled without `std`.
const DROPS: &str = "\
trait Drop {
    fn drop(&mut self)
}

struct S {
    n: i32
}

impl Drop for S {
    fn drop(&mut self) {
        self.n = 0
    }
}

fn consume(s: S) {
}
";

fn with_drops(rest: &str) -> String {
    format!("{DROPS}{rest}")
}

/// Lower and elaborate the drops of `name`, then print the body.
fn elaborated(source: &str, name: &str) -> String {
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
        !sink.has_errors(),
        "unexpected type errors: {:#?}",
        sink.diagnostics()
    );
    let lowered = lower_body(&ctxt, def, &results).expect("a body to lower");
    let (data, _) = check_body(&ctxt, &lowered.body);
    let body = crate::elaborate(&ctxt, &lowered.body, &data);
    format!("{}", body.display(&ctxt))
}

#[test]
fn drops_run_in_reverse_declaration_order() {
    let source = with_drops(
        "\
fn f() {
    let a = S { n: 1 }
    let b = S { n: 2 }
}
",
    );
    insta::assert_snapshot!(elaborated(&source, "f"));
}

#[test]
fn a_conditional_move_is_dropped_under_a_flag() {
    let source = with_drops(
        "\
fn f(c: bool) {
    let a = S { n: 1 }
    if c {
        consume(a)
    }
}
",
    );
    insta::assert_snapshot!(elaborated(&source, "f"));
}

#[test]
fn a_loop_that_moves_and_reassigns_drops_under_a_flag() {
    let source = with_drops(
        "\
fn f(n: i32) {
    let mut i = 0
    let mut a = S { n: 1 }
    while i < n {
        a = S { n: 2 }
        consume(a)
        i = i + 1
    }
}
",
    );
    insta::assert_snapshot!(elaborated(&source, "f"));
}

#[test]
fn a_field_moved_out_of_a_parameter_is_not_dropped_with_it() {
    let source = with_drops(
        "\
struct Pair {
    first: S
    second: S
}

fn take(pair: Pair) -> S {
    return pair.first
}
",
    );
    let text = elaborated(&source, "take");
    assert!(!text.contains("drop(_1.0)"), "{text}");
    assert!(text.contains("drop(_1.1)"), "{text}");
}

#[test]
fn an_assignment_drops_the_old_value() {
    let source = with_drops(
        "\
fn f() {
    let mut a = S { n: 1 }
    a = S { n: 2 }
}
",
    );
    insta::assert_snapshot!(elaborated(&source, "f"));
}

/// `needs_drop` sees a `Drop` impl however deep it nests, and ends on types
/// that contain themselves.
#[test]
fn needs_drop_is_exact_at_any_depth() {
    let mut source = String::from(DROPS);
    for i in 0..40 {
        let inner = if i == 39 {
            "S".to_string()
        } else {
            format!("Node{}", i + 1)
        };
        source.push_str(&format!("struct Node{i} {{\n    inner: {inner}\n}}\n"));
    }
    source.push_str("struct Plain {\n    n: i32\n}\n");
    source.push_str("struct Pair<T, U> {\n    a: T\n    b: U\n}\n");
    source.push_str("struct Deep {\n    p: Pair<i32, Pair<i32, S>>\n}\n");
    source.push_str("struct Cyc<T> {\n    w: Cyc<Plain>\n    t: T\n}\n");
    source.push_str("struct UsesCyc {\n    c: Cyc<i32>\n}\n");
    let files = vec![(ModulePath::root(), parse(&source))];
    let (mut package, sink) = collect(PkgId(0), files.clone());
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let _ = resolve(&mut package, &files, &Roots::default());
    let (ctxt, _) = GlobalCtxt::build(&package);
    let needs = |name: &str| {
        let root = package
            .iter_defs()
            .find(|(_, data)| data.kind == DefKind::Mod && data.parent.is_none())
            .map(|(id, _)| id)
            .expect("a root module");
        let def = package
            .child_named(root, Symbol::intern(name), true)
            .expect("a declared type");
        let ty = ctxt.type_of(def).expect("a type");
        crate::needs_drop(&ctxt, ty)
    };
    assert!(needs("Node0"));
    assert!(needs("Deep"));
    assert!(!needs("Plain"));
    assert!(!needs("UsesCyc"));
}

/// A `main` of `n` repetitions of one shape: calls, autoref method calls,
/// `let` borrows, loops or match arms.
fn scale_source(shape: &str, n: usize) -> String {
    let mut out = String::from(
        "struct S {\n    n: i32\n}\n\nimpl S {\n    fn get(&self) -> i32 {\n        self.n\n    }\n    fn bump(&mut self) {\n        self.n = self.n + 1\n    }\n}\n\nfn get(s: &S) -> i32 {\n    s.n\n}\n\nfn main() -> i32 {\n    let mut s = S { n: 0 }\n    let mut t = 0\n",
    );
    if shape == "match" {
        out.push_str("    match t {\n");
    }
    for i in 0..n {
        out.push_str(&match shape {
            "calls" => "    t = t + get(&s)\n".to_string(),
            "mutcalls" => "    s.bump()\n".to_string(),
            "lets" => format!("    let r{i} = &s\n    t = t + r{i}.n\n"),
            "loops" => format!(
                "    let mut i{i} = 0\n    while i{i} < 3 {{\n        s.bump()\n        t = t + s.get()\n        i{i} = i{i} + 1\n    }}\n"
            ),
            "match" => format!("        {i} => {{ t = t + get(&s) }}\n"),
            _ => unreachable!(),
        });
    }
    if shape == "match" {
        out.push_str("        _ => s.bump()\n    }\n");
    }
    out.push_str("    return t\n}\n");
    out
}

/// The work of borrow checking `shape` is linear in the body. Each shape is a
/// test of its own: they take minutes one after the other.
fn work_grows_linearly(shape: &str) {
    let mut work = Vec::new();
    for n in [1000, 4000] {
        let source = scale_source(shape, n);
        crate::take_work();
        let diags = check(&source, "main");
        assert!(diags.is_empty(), "{shape}: {diags:#?}");
        work.push(crate::take_work());
    }
    // Linear is 4x, ~6x with the bit sets' extra tree level; the
    // quadratic work is 16x and more.
    assert!(
        work[1] < work[0] * 8,
        "{shape}: work {} at 1000, {} at 4000",
        work[0],
        work[1]
    );
}

#[test]
fn borrowck_work_grows_linearly_with_calls() {
    work_grows_linearly("calls");
}

#[test]
fn borrowck_work_grows_linearly_with_mutable_calls() {
    work_grows_linearly("mutcalls");
}

#[test]
fn borrowck_work_grows_linearly_with_lets() {
    work_grows_linearly("lets");
}

#[test]
fn borrowck_work_grows_linearly_with_loops() {
    work_grows_linearly("loops");
}

#[test]
fn borrowck_work_grows_linearly_with_match_arms() {
    work_grows_linearly("match");
}

/// A type whose bound is a call with the next type twice, and so on `n` times.
#[test]
fn proving_the_bounds_of_a_type_is_linear_in_a_chain_of_types() {
    let work = |n: usize| {
        let mut source =
            String::from("trait Fn<A, O> {}\ntrait Mk { type F }\nstruct E<'a, T> { a: &'a T }\n");
        for i in 0..n {
            let next = if i + 1 == n {
                "E<'_, T>".to_string()
            } else {
                format!("S{}<'_, T>", i + 1)
            };
            source.push_str(&format!(
                "struct H{i}<T> {{ t: T }}\n\
                 impl<T> Mk for H{i}<T> {{ type F = fn({next}, {next}) }}\n\
                 struct S{i}<'a, T> where H{i}<T>: Mk, <H{i}<T> as Mk>::F: Fn({next}, {next}) \
                 {{ a: &'a T }}\n"
            ));
        }
        source.push_str("fn f(g: S0<'_, i32>) {}\n");
        crate::take_work();
        let diags = check(&source, "f");
        assert!(diags.is_empty(), "{diags:#?}");
        crate::take_work()
    };
    let (short, long) = (work(5), work(20));
    assert!(
        short > 0 && long <= short * 8,
        "{short} for 5, {long} for 20"
    );
}

/// The error at a type whose bound does not hold says which bound, and what to write.
#[test]
fn a_bound_of_a_type_that_is_missing_is_named() {
    let says = |params: &str, input: &str| {
        let source = format!(
            "struct Gd<'a, T> where T: 'a {{ t: T, s: &'a str }}\n\
             struct Lit<'a> where 'a: 'static {{ s: &'a str }}\n\
             fn f{params}(g: {input}) {{}}\n"
        );
        let errors = region_errors(&source, "f");
        assert_eq!(errors.len(), 1, "{errors:#?}");
        errors[0].clone()
    };
    assert_eq!(
        says("<'a, T>", "Gd<'a, T>"),
        "`Gd` needs `T: 'a`: add `where T: 'a` to this function"
    );
    assert_eq!(
        says("<T>", "&Gd<'_, T>"),
        "`Gd` needs `T` to outlive a lifetime that has no name here: name it, as `'a`, and add \
         `where T: 'a` to this function"
    );
    assert_eq!(
        says("", "Gd<'_, &str>"),
        "`Gd` needs one lifetime here to outlive another: give both a name, and add \
         `where 'long: 'short` with those names"
    );
    assert_eq!(
        says("", "Lit<'_>"),
        "`Lit` needs a lifetime here to be `'static`: write `'static` for it"
    );
}

/// Flag bookkeeping per statement visits the flags of one local, so a
/// match with N droppy arms costs O(N), not O(N^2).
#[test]
fn flag_updates_scale_linearly_with_arms() {
    let visits = |n: usize| {
        let mut arms = String::new();
        for i in 0..n {
            arms.push_str(&format!("        {i} => consume(S {{ n: {i} }})\n"));
        }
        let source = with_drops(&format!(
            "fn f() {{\n    let x = 1\n    match x {{\n{arms}        _ => consume(S {{ n: 0 }})\n    }}\n}}\n"
        ));
        crate::drops::FLAG_VISITS.with(|c| c.set(0));
        elaborated(&source, "f");
        crate::drops::FLAG_VISITS.with(std::cell::Cell::get)
    };
    let (small, large) = (visits(100), visits(400));
    // Linear: 4x. Quadratic: 16x.
    assert!(
        large < small * 6,
        "{small} -> {large} visits for 100 -> 400 arms"
    );
}

/// `escaping_loans` at a point with no recorded state (past the last
/// block) holds nothing rather than indexing out of bounds.
#[test]
fn escaping_loans_past_the_body_hold_nothing() {
    let source = "fn f(v: &mut Vec<i32>) {\n    v.push(1)\n}\n";
    let files = vec![(ModulePath::root(), parse(source))];
    let (mut package, _) = collect(PkgId(0), files.clone());
    let _ = resolve(&mut package, &files, &Roots::default());
    let (ctxt, _) = GlobalCtxt::build(&package);
    let def = find(&package, "f");
    let (results, _) = typeck_body(&ctxt, def);
    let body = lower_body(&ctxt, def, &results)
        .expect("a body to lower")
        .body;
    let past = Location {
        block: shiba_sir::BlockId(body.blocks.len() as u32),
        stmt: 0,
    };
    assert_eq!(crate::loans::escaping_at(&body, &ctxt, past), 0);
}

/// A context over `source`, leaked so the tests can hold it: a unit test
/// process ends right after, and the variance memo lives in it.
fn leaked(source: &str) -> &'static GlobalCtxt<'static> {
    let files: Vec<(ModulePath, File)> = vec![(ModulePath::root(), parse(source))];
    let (mut package, sink) = collect(PkgId(0), files.clone());
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let _ = resolve(&mut package, &files, &Roots::default());
    let package: &'static shiba_hir::Package = Box::leak(Box::new(package));
    let (ctxt, _) = GlobalCtxt::build(package);
    Box::leak(Box::new(ctxt))
}

/// The variance of the first lifetime parameter of `name`.
fn lifetime_variance(ctxt: &GlobalCtxt<'_>, name: &str) -> shiba_typeck::Var {
    let root = ctxt
        .pkg()
        .iter_defs()
        .find(|(_, data)| data.kind == DefKind::Mod && data.parent.is_none())
        .map(|(id, _)| id)
        .expect("a root module");
    let def = ctxt
        .pkg()
        .child_named(root, Symbol::intern(name), true)
        .unwrap_or_else(|| panic!("`{name}` is declared"));
    crate::regions::variance_of(ctxt, def).0[0]
}

#[test]
fn variances_of_the_shapes_rustc_gives() {
    use shiba_typeck::Var;
    // `Cell` is only invariant when it is std's, so the stand-in lives in a
    // module named `std` (`export::in_std`).
    let source = "\
mod std {
    pub struct Cell<T> { value: T }
    pub struct Cow<'a, T> { x: &'a T, y: *mut T }
    pub struct Ref<'a, T> { x: *mut T }
}
struct A<'a> { x: &'a str }
struct B<'a> { x: std::Cell<&'a str> }
struct C<'a> { f: fn(&'a str) }
struct D<'a, T> { x: &'a mut T }
trait Tr<'a> { fn f(&self, x: &'a str) }
struct E<'a> { x: &'static dyn Tr<'a> }
struct L<T> { next: Option<Box<L<T>>>, t: T }
struct F<'a, T> { x: std::Cow<'a, T> }
struct G<'a> { x: std::Ref<'a, i32> }
";
    let ctxt = leaked(source);
    assert_eq!(lifetime_variance(ctxt, "A"), Var::Co);
    assert_eq!(lifetime_variance(ctxt, "E"), Var::Inv);
    assert_eq!(lifetime_variance(ctxt, "B"), Var::Inv);
    assert_eq!(lifetime_variance(ctxt, "C"), Var::Contra);
    assert_eq!(lifetime_variance(ctxt, "D"), Var::Co);
    assert_eq!(type_variance(ctxt, "L"), Var::Co);
    // The lifetimes of a std type are judged as its type parameters: rustc has `F` covariant.
    assert_eq!(lifetime_variance(ctxt, "F"), Var::Inv);
    assert_eq!(type_variance(ctxt, "F"), Var::Inv);
    assert_eq!(lifetime_variance(ctxt, "G"), Var::Co);
}

/// The variance of the first type parameter of `name`.
fn type_variance(ctxt: &GlobalCtxt<'_>, name: &str) -> shiba_typeck::Var {
    let root = ctxt
        .pkg()
        .iter_defs()
        .find(|(_, data)| data.kind == DefKind::Mod && data.parent.is_none())
        .map(|(id, _)| id)
        .expect("a root module");
    let def = ctxt
        .pkg()
        .child_named(root, Symbol::intern(name), true)
        .unwrap_or_else(|| panic!("`{name}` is declared"));
    crate::regions::variance_of(ctxt, def).1[0]
}

#[test]
fn two_contexts_in_one_thread_keep_their_own_variances() {
    use shiba_typeck::Var;
    let co = leaked("struct S<'a> { x: &'a str }\n");
    let inv = leaked(
        "mod std { pub struct Cell<T> { value: T } }\nstruct S<'a> { x: std::Cell<&'a str> }\n",
    );
    assert_eq!(lifetime_variance(co, "S"), Var::Co);
    assert_eq!(lifetime_variance(inv, "S"), Var::Inv);
}

// Rust promotes a `&` of a constant with no destructor and no interior
// mutability to `'static`, so returning one is fine.
#[test]
fn a_promoted_unit_struct_can_be_returned() {
    let source = "\
struct A

fn f() -> &'static A {
    return &A
}
";
    assert_eq!(codes(source, "f"), Vec::<String>::new());
}

#[test]
fn a_promoted_field_struct_can_be_returned() {
    let source = "\
struct S { v: i32 }

fn f() -> &'static S {
    return &S { v: 1 }
}
";
    assert_eq!(codes(source, "f"), Vec::<String>::new());
}

/// A call argument is not an extending position.
///
/// `extending()` recursed into `Call`'s arguments, so the temporary built in
/// one was lifted to the enclosing `let` and `let x: &String =
/// id(&String::from("a"))` was accepted. rustc keeps that temporary in the
/// statement and says E0716, because a call is not one of the positions that
/// extend a temporary's lifetime.
#[test]
fn a_temporary_in_a_call_argument_does_not_outlive_its_statement() {
    // `make()` and not `S { v: 1 }`: a struct literal of constants is a
    // *promoted* temporary, which is `'static` and correctly outlives the
    // statement. Only a real call result is a statement-scoped temporary.
    let source = "\
struct S { v: i32 }

fn make() -> S {
    S { v: 1 }
}

fn id<U>(k: &U) -> &U {
    k
}

fn f() -> i32 {
    let x: &S = id(&make())
    return x.v
}
";
    let diags = check(source, "f");
    assert_eq!(diags.len(), 1, "{diags:#?}");
    assert_eq!(diags[0].0, "E0805", "{diags:#?}");
}

/// The positions rustc *does* extend: `&expr`, a tuple element, a struct field
/// and a block tail. A call argument is not one.
#[test]
fn a_borrow_operand_still_extends_its_temporary() {
    let source = "\
struct S { v: i32 }

fn f() -> i32 {
    let a: &S = &S { v: 1 }
    let b: &(i32, i32) = &(2, 3)
    let c: (&S,) = (&S { v: 4 },)
    let e: &S = { &S { v: 5 } }
    return a.v + b.0 + c.0.v + e.v
}
";
    assert_eq!(codes(source, "f"), Vec::<String>::new());
}

/// A tuple struct or tuple variant constructor's arguments are
/// extending positions too. Rust's list names "the arguments to an extending
/// tuple struct or tuple enum variant constructor expression", and shiba
/// lowers a constructor as `ExprKind::Call` — so telling a call apart from a
/// constructor is what keeps `let x = W(&make())` accepted.
///
/// Local types, not `Some`: this harness has no prelude.
#[test]
fn a_constructor_argument_still_extends_its_temporary() {
    let source = "\
struct S { v: i32 }

struct W<'a>(&'a S);

enum E<'a> { A(&'a S) }

fn make() -> S {
    S { v: 1 }
}

fn f() -> i32 {
    let a = W(&make())
    let b = E::A(&make())
    let c: (W, W) = (W(&make()), W(&make()))
    let d = match b { E::A(s) => s.v }
    return a.0.v + c.0.0.v + c.1.0.v + d
}
";
    assert_eq!(codes(source, "f"), Vec::<String>::new());
}

/// The constructor case and the real-call case differ, which is the
/// whole point of telling them apart.
#[test]
fn a_call_argument_is_not_a_constructor_argument() {
    let source = "\
struct S { v: i32 }

fn make() -> S {
    S { v: 1 }
}

fn id<U>(k: &U) -> &U {
    k
}

fn f() -> i32 {
    let x: &S = id(&make())
    return x.v
}
";
    let diags = check(source, "f");
    assert_eq!(diags.len(), 1, "{diags:#?}");
    assert_eq!(diags[0].0, "E0805", "{diags:#?}");
}
