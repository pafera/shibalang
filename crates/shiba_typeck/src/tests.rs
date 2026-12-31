//! Type-level facts and lifetime errors, over resolved fixtures.

use shiba_ast::{File, Mutability, Symbol};
use shiba_diag::{codes, ErrorSink};
use shiba_hir::{DefId, DefKind, LocalId, Package, PkgId, StructKind, VariantKind};
use shiba_resolve::{collect, resolve, ModulePath, Roots};
use shiba_span::{FileId, Span};
use shiba_types::{FloatTy, GenericArg, IntTy, Region, Substs, TraitRef, Ty, TyKind, UintTy};

use crate::format::{parse_template, Piece, Spec};
use crate::{
    AdtKind, BuiltinImpl, CaptureProj, GlobalCtxt, ImplSource, MethodKind, SelectionError,
    TypeckResults,
};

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

/// Resolve one module, then compute every type-level fact about it.
fn compile(source: &str) -> (Package, ErrorSink) {
    let files = vec![(ModulePath::root(), parse(source))];
    let (mut package, sink) = collect(PkgId(0), files.clone());
    assert!(
        !sink.has_errors(),
        "unexpected collect errors: {:#?}",
        sink.diagnostics()
    );
    let mut sink = resolve(&mut package, &files, &Roots::default());
    let (_, mut typeck) = GlobalCtxt::build(&package);
    sink.extend(typeck.take());
    (package, sink)
}

fn fixture() -> (Package, ErrorSink) {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/pkg/typeck_basic/lib.shiba"
    );
    let source = std::fs::read_to_string(path).expect("the fixture is readable");
    compile(&source)
}

fn has_code(sink: &ErrorSink, code: &str) -> bool {
    sink.diagnostics()
        .iter()
        .any(|diag| diag.code.as_str() == code)
}

fn root_of(package: &Package) -> DefId {
    package
        .iter_defs()
        .find(|(_, data)| data.kind == DefKind::Mod && data.parent.is_none())
        .map(|(id, _)| id)
        .expect("a root module")
}

fn child(package: &Package, parent: DefId, name: &str) -> DefId {
    package
        .child_named(parent, Symbol::intern(name), false)
        .or_else(|| package.child_named(parent, Symbol::intern(name), true))
        .unwrap_or_else(|| panic!("`{name}` is declared"))
}

fn types(package: &Package) -> GlobalCtxt<'_> {
    GlobalCtxt::build(package).0
}

#[test]
fn fixture_lowers_without_errors() {
    let (package, sink) = fixture();
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
    let ctxt = types(&package);
    let tcx = ctxt.tcx();
    let root = root_of(&package);

    let point = child(&package, root, "Point");
    let point_ty = tcx.intern(TyKind::Adt(point, Substs::empty()));
    assert_eq!(ctxt.type_of(point), Some(point_ty));
    let adt = ctxt.adt_def(point).expect("Point is an ADT");
    assert_eq!(adt.kind, AdtKind::Struct(StructKind::Named));
    let fields = &adt.variants[0].fields;
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0].name.as_str(), "x");
    assert_eq!(tcx.kind(fields[0].ty), TyKind::Float(FloatTy::F64));

    let pair = child(&package, root, "Pair");
    let adt = ctxt.adt_def(pair).expect("Pair is an ADT");
    let first = adt.variants[0].fields[0].ty;
    assert_eq!(tcx.kind(first), TyKind::Param(0, Symbol::intern("T")));
    assert_eq!(ctxt.generics_of(pair).params.len(), 1);

    let meters = child(&package, root, "Meters");
    assert_eq!(
        ctxt.adt_def(meters).expect("Meters is an ADT").kind,
        AdtKind::Struct(StructKind::Tuple)
    );

    let unit = child(&package, root, "Unit");
    assert_eq!(
        ctxt.adt_def(unit).expect("Unit is an ADT").kind,
        AdtKind::Struct(StructKind::Unit)
    );

    let shape = child(&package, root, "Shape");
    let adt = ctxt.adt_def(shape).expect("Shape is an ADT");
    assert_eq!(adt.kind, AdtKind::Enum);
    assert_eq!(adt.variants.len(), 3);
    assert_eq!(adt.variants[0].kind, VariantKind::Tuple);
    assert_eq!(adt.variants[1].kind, VariantKind::Struct);
    assert_eq!(adt.variants[1].fields.len(), 2);
    assert_eq!(adt.variants[2].kind, VariantKind::Unit);
    assert_eq!(
        adt.variant(Symbol::intern("Rect")).unwrap().fields[1]
            .name
            .as_str(),
        "h"
    );
}

#[test]
fn fixture_signatures_and_bounds() {
    let (package, sink) = fixture();
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let ctxt = types(&package);
    let tcx = ctxt.tcx();
    let root = root_of(&package);

    let max = child(&package, root, "max");
    let sig = ctxt.fn_sig(max).expect("max has a signature");
    assert_eq!(
        tcx.kind(sig.inputs[0]),
        TyKind::Param(0, Symbol::intern("T"))
    );
    assert_eq!(sig.inputs.len(), 2);
    assert_eq!(sig.output, sig.inputs[0]);
    let predicates = ctxt.predicates_of(max);
    assert_eq!(predicates.len(), 1);
    assert_eq!(predicates[0].self_ty, sig.inputs[0]);
    assert_eq!(predicates[0].trait_, child(&package, root, "Ord"));

    let area = child(&package, root, "area");
    let sig = ctxt.fn_sig(area).expect("area has a signature");
    assert_eq!(
        tcx.kind(sig.inputs[0]),
        TyKind::Ref(
            Region::Erased,
            shiba_ast::Mutability::Not,
            tcx.intern(TyKind::Adt(child(&package, root, "Shape"), Substs::empty()))
        )
    );
    assert_eq!(tcx.kind(sig.output), TyKind::Float(FloatTy::F64));

    let view = child(&package, root, "View");
    let data = ctxt.adt_def(view).unwrap().variants[0].fields[0].ty;
    assert_eq!(
        tcx.kind(data),
        TyKind::Ref(
            Region::Param(0),
            shiba_ast::Mutability::Not,
            tcx.intern(TyKind::Slice(tcx.uint(UintTy::U8)))
        )
    );
}

#[test]
fn fixture_impls_are_indexed() {
    let (package, sink) = fixture();
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let ctxt = types(&package);
    let tcx = ctxt.tcx();
    let root = root_of(&package);
    let point = child(&package, root, "Point");
    let point_ty = tcx.intern(TyKind::Adt(point, Substs::empty()));
    let ord = child(&package, root, "Ord");

    let impls = ctxt.impls_of_trait(ord);
    assert_eq!(impls.len(), 1);
    let reference = ctxt.impl_trait_ref(impls[0]).expect("Ord for Point");
    assert_eq!(reference.trait_, ord);
    assert_eq!(reference.self_ty, point_ty);

    let inherent = ctxt.inherent_impls_of(point);
    assert_eq!(inherent.len(), 1);
    let origin = child(&package, inherent[0], "origin");
    let sig = ctxt.fn_sig(origin).expect("origin has a signature");
    assert_eq!(sig.output, point_ty);
}

#[test]
fn aliases_are_transparent() {
    let (package, sink) = compile("type Id = u64\n\nfn id(x: Id) -> Id {\n    return x\n}\n");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let ctxt = types(&package);
    let id = child(&package, root_of(&package), "id");
    let sig = ctxt.fn_sig(id).expect("id has a signature");
    assert_eq!(ctxt.tcx().kind(sig.inputs[0]), TyKind::Uint(UintTy::U64));
}

#[test]
fn array_lengths_are_literals_or_consts() {
    let source = "\
const LEN: usize = 4

fn f(a: [u8; 3], b: [u8; LEN]) {
    return
}
";
    let (package, sink) = compile(source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let ctxt = types(&package);
    let tcx = ctxt.tcx();
    let sig = ctxt
        .fn_sig(child(&package, root_of(&package), "f"))
        .expect("f has a signature");
    assert_eq!(
        tcx.kind(sig.inputs[0]),
        TyKind::Array(tcx.uint(UintTy::U8), tcx.const_usize(3))
    );
    assert_eq!(
        tcx.kind(sig.inputs[1]),
        TyKind::Array(tcx.uint(UintTy::U8), tcx.const_usize(4))
    );
}

#[test]
fn a_computed_array_length_is_evaluated() {
    let (_, sink) = compile("fn f(a: [u8; 1 + 2]) {\n    return\n}\n");
    assert!(!has_code(&sink, "E0703"), "{:#?}", sink.diagnostics());
    for length in ["2 - 3", "1 / 0", "1 << 64"] {
        let (_, sink) = compile(&format!("fn f(a: [u8; {length}]) {{\n    return\n}}\n"));
        assert!(has_code(&sink, "E0703"), "{:#?}", sink.diagnostics());
    }
    // A chain of constants that doubles: refused in bounded time.
    let mut source = String::from("const C0: usize = 0\n");
    for at in 1..16 {
        let x = format!("C{}", at - 1);
        source += &format!("const C{at}: usize = {x} + {x} + {x} + {x}\n");
    }
    let (_, sink) = compile(&format!("{source}fn f(a: [u8; C15]) {{\n    return\n}}\n"));
    assert!(has_code(&sink, "E0703"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_generic_argument_count_mismatch_is_rejected() {
    let source = "\
struct Pair<T> {
    first: T
}

fn f(a: Pair<i32, u8>) {
    return
}
";
    let (_, sink) = compile(source);
    assert!(has_code(&sink, "E0702"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_default_through_a_lifetime_parameter_is_lowered_in_the_owner() {
    // The default `&'a T` names the struct's own lifetime, so it must
    // be lowered with `S` as the owner, not with the use site's.
    let source = "\
struct S<'a, T, U = &'a T> {
    t: T
    u: U
    r: &'a i32
}

fn f(s: S<i32>) -> i32 {
    return *s.u
}
";
    let (_, sink) = compile(source);
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
}

#[test]
fn a_trait_is_not_a_type() {
    let source = "trait Area {\n    fn area(&self) -> f64\n}\n\nfn f(a: Area) {\n    return\n}\n";
    let (_, sink) = compile(source);
    assert!(has_code(&sink, "E0701"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_dyn_trait_and_a_fn_pointer_lower() {
    let source = "\
trait Area {
    fn area(&self) -> f64
}

fn f(a: &dyn Area, g: fn(i32) -> bool) {
    return
}
";
    let (package, sink) = compile(source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let ctxt = types(&package);
    let tcx = ctxt.tcx();
    let root = root_of(&package);
    let area = child(&package, root, "Area");
    let sig = ctxt
        .fn_sig(child(&package, root, "f"))
        .expect("f has a signature");
    let TyKind::Ref(_, _, dyn_ty) = tcx.kind(sig.inputs[0]) else {
        panic!("expected a reference, got {:?}", tcx.kind(sig.inputs[0]));
    };
    let TyKind::Dyn(bounds, ..) = tcx.kind(dyn_ty) else {
        panic!("expected `dyn Area`");
    };
    assert_eq!(bounds.len(), 1);
    assert_eq!(bounds[0].trait_, area);
    assert_eq!(
        tcx.kind(bounds[0].self_ty),
        TyKind::Param(0, Symbol::intern("Self"))
    );
    assert_eq!(
        tcx.kind(sig.inputs[1]),
        TyKind::FnPtr(vec![tcx.int(IntTy::I32)], tcx.bool())
    );
}

#[test]
fn repr_is_read_from_the_attribute() {
    let source = "#[repr(c)]\nstruct S {\n    x: u8\n}\n";
    let (package, sink) = compile(source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let ctxt = types(&package);
    let adt = ctxt
        .adt_def(child(&package, root_of(&package), "S"))
        .expect("S is an ADT");
    assert!(adt.repr.c);
    assert!(!adt.repr.packed);
}

#[test]
fn a_struct_holding_a_reference_needs_a_lifetime() {
    let (_, sink) = compile("struct View {\n    data: &[u8]\n}\n");
    let diag = sink
        .diagnostics()
        .iter()
        .find(|diag| diag.code.as_str() == "E0704")
        .unwrap_or_else(|| panic!("expected E0704, got {:#?}", sink.diagnostics()));
    assert_eq!(diag.fixes.len(), 2, "one for the declaration, one per `&`");
}

#[test]
fn a_struct_may_declare_at_most_one_lifetime() {
    let source = "\
struct Two<'a, 'b> {
    x: &'a u8
    y: &'b u8
}
";
    let (_, sink) = compile(source);
    assert!(has_code(&sink, "E0705"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_returned_reference_needs_one_input_to_borrow_from() {
    let source = "\
fn pick(a: &u8, b: &u8) -> &u8 {
    return a
}
";
    let (_, sink) = compile(source);
    assert!(has_code(&sink, "E0706"), "{:#?}", sink.diagnostics());
}

/// With no input reference the fix is an owned return, never `<'a>`.
#[test]
fn a_reference_return_with_no_input_offers_an_owned_value() {
    let source = "\
struct Name {}

fn longest() -> &Name {
    return todo()
}
";
    let (_, sink) = compile(source);
    let diag = sink
        .diagnostics()
        .iter()
        .find(|diag| diag.code.as_str() == "E0706")
        .expect("E0706");
    assert!(diag.certain_fix().is_none(), "{:?}", diag.fixes);
    assert!(
        diag.fixes.iter().all(|fix| !fix.text.contains("'a")),
        "{:?}",
        diag.fixes
    );
    assert_eq!(diag.fixes.len(), 1, "{:?}", diag.fixes);
}

/// `*` is offered only when the pointee is the expected type.
#[test]
fn a_mismatch_offers_a_deref_only_when_the_pointee_fits() {
    let source = "\
fn f(s: &str) -> i32 {
    let x: i32 = s
    return x
}

fn g(n: &i32) -> i32 {
    let x: i32 = n
    return x
}
";
    for (name, deref) in [("f", false), ("g", true)] {
        let (_, sink, _) = typeck(source, name);
        let diag = sink
            .diagnostics()
            .iter()
            .find(|diag| diag.code.as_str() == codes::E0710.as_str())
            .expect("E0710");
        assert_eq!(
            diag.fixes.iter().any(|fix| fix.text == "*"),
            deref,
            "{name}: {:?}",
            diag.fixes
        );
    }
}

#[test]
fn elided_lifetimes_are_accepted() {
    let source = "\
struct Holder<'a> {
    data: &'a [u8]
}

impl Holder {
    fn get(&self) -> &[u8] {
        return self.data
    }
}

fn first(data: &[u8]) -> &[u8] {
    return data
}
";
    let (package, sink) = compile(source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let ctxt = types(&package);
    let holder = child(&package, root_of(&package), "Holder");
    let get = child(&package, ctxt.inherent_impls_of(holder)[0], "get");
    let sig = ctxt.fn_sig(get).expect("get has a signature");
    assert_eq!(
        ctxt.tcx().kind(sig.inputs[0]),
        TyKind::Ref(
            Region::Erased,
            shiba_ast::Mutability::Not,
            ctxt.tcx().intern(TyKind::Adt(
                holder,
                Substs::new(vec![GenericArg::Region(Region::Param(0))])
            ))
        )
    );
}

// ---- inference and expressions -------------------------------------

/// Type-check one body of a resolved source.
fn typeck(source: &str, name: &str) -> (TypeckResults, ErrorSink, Package) {
    let (package, sink) = compile(source);
    assert!(
        !sink.has_errors(),
        "unexpected pre-typeck errors: {:#?}",
        sink.diagnostics()
    );
    let (ctxt, _) = GlobalCtxt::build(&package);
    let def = child(&package, root_of(&package), name);
    let (results, sink) = crate::typeck_body(&ctxt, def);
    (results, sink, package)
}

fn check(source: &str, name: &str) -> ErrorSink {
    let (_, sink, _) = typeck(source, name);
    sink
}

/// Type-check every body of a fixture file.
fn typeck_fixture(path: &str) -> ErrorSink {
    let source = std::fs::read_to_string(path).expect("the fixture is readable");
    let (package, sink) = compile(&source);
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let (ctxt, _) = GlobalCtxt::build(&package);
    let mut out = ErrorSink::new();
    let mut defs: Vec<DefId> = package.iter_defs().map(|(id, _)| id).collect();
    defs.sort();
    for id in defs {
        if !package.bodies.contains_key(&id) {
            continue;
        }
        let (_, mut sink) = crate::typeck_body(&ctxt, id);
        out.extend(sink.take());
    }
    out
}

#[test]
fn every_expression_kind_checks_without_errors() {
    let sink = typeck_fixture(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/pkg/typeck_exprs/lib.shiba"
    ));
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
}

#[test]
fn parameters_and_locals_take_their_types() {
    let source = "fn f(a: i32) -> bool {\n    let b = a > 0\n    return b\n}\n";
    let (results, sink, package) = typeck(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let (ctxt, _) = GlobalCtxt::build(&package);
    let tcx = ctxt.tcx();
    assert_eq!(results.local(LocalId(0)), tcx.int(IntTy::I32));
    assert_eq!(results.local(LocalId(1)), tcx.bool());
}

#[test]
fn a_method_call_is_resolved_and_recorded() {
    let source = "\
struct S {
    x: i32
}

impl S {
    fn value(&self) -> i32 {
        return self.x
    }
}

fn f(s: S) -> i32 {
    return s.value()
}
";
    let (results, sink, _) = typeck(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    assert_eq!(results.method_resolutions.len(), 1);
    let resolution = results
        .method_resolutions
        .values()
        .next()
        .expect("one method call");
    assert_eq!(resolution.kind, MethodKind::Inherent);
}

#[test]
fn an_unconstrained_integer_defaults_to_i64() {
    let source = "fn f() -> i64 {\n    let x = 1\n    return x\n}\n";
    let sink = check(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn a_loop_takes_the_type_of_its_breaks() {
    let source = "fn f() -> i32 {\n    let x = loop {\n        break 1\n    }\n    return x\n}\n";
    let sink = check(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn an_argument_of_the_wrong_type_is_e0710() {
    let source = "\
fn g(a: bool) -> i32 {
    return 0
}

fn f() -> i32 {
    return g(1)
}
";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0710"), "{:#?}", sink.diagnostics());
}

#[test]
fn the_left_of_an_assignment_must_be_a_place() {
    let source = "fn f() -> i32 {\n    1 = 2\n    return 0\n}\n";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0712"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_wrong_argument_count_is_e0713() {
    let source = "\
fn g(a: i32) -> i32 {
    return a
}

fn f() -> i32 {
    return g(1, 2)
}
";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0713"), "{:#?}", sink.diagnostics());
}

#[test]
fn an_unknown_method_is_e0715_with_a_suggestion() {
    let source = "\
struct S {
    x: i32
}

impl S {
    fn value(&self) -> i32 {
        return self.x
    }
}

fn f(s: S) -> i32 {
    return s.valu()
}
";
    let sink = check(source, "f");
    let diag = sink
        .diagnostics()
        .iter()
        .find(|diag| diag.code.as_str() == "E0715")
        .unwrap_or_else(|| panic!("expected E0715, got {:#?}", sink.diagnostics()));
    assert!(!diag.fixes.is_empty(), "the nearest name is suggested");
}

#[test]
fn an_unknown_field_is_e0716() {
    let source = "struct S {\n    x: i32\n}\n\nfn f(s: S) -> i32 {\n    return s.y\n}\n";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0716"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_question_mark_outside_a_result_is_e0717() {
    let source = "fn f() -> i32 {\n    let x = 1?\n    return x\n}\n";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0717"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_question_mark_on_an_unconstrained_type_is_e0717() {
    let source = "enum Option<T> {\n    Some(T)\n    None\n}\n\nfn any<T>() -> T {\n    loop {\n    }\n}\n\nfn f() -> Option<i32> {\n    let x = any()\n    x?\n    return Option::None\n}\n";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0717"), "{:#?}", sink.diagnostics());
}

#[test]
fn an_impossible_cast_is_e0718() {
    let source = "fn f(x: i32) -> bool {\n    return x as bool\n}\n";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0718"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_raw_pointer_deref_outside_unsafe_is_e0719() {
    let source = "fn f(x: &i32) -> i32 {\n    let p = x as *const i32\n    return *p\n}\n";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0719"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_missing_field_is_e0720_with_a_fix() {
    let source = "\
struct S {
    x: i32
    y: i32
}

fn f() -> S {
    return S { x: 1 }
}
";
    let sink = check(source, "f");
    let diag = sink
        .diagnostics()
        .iter()
        .find(|diag| diag.code.as_str() == "E0720")
        .unwrap_or_else(|| panic!("expected E0720, got {:#?}", sink.diagnostics()));
    assert!(!diag.fixes.is_empty(), "the missing field is inserted");
}

#[test]
fn an_unknown_field_in_a_literal_is_e0721() {
    let source = "\
struct S {
    x: i32
}

fn f() -> S {
    return S { x: 1, z: 2 }
}
";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0721"), "{:#?}", sink.diagnostics());
}

#[test]
fn an_unconstrained_parameter_is_e0722() {
    let source = concat!(
        "enum Result<T, E> {\n    Ok(T)\n    Err(E)\n}\n",
        "fn f() -> i32 {\n    let r = Result::Ok(1)\n    return 0\n}\n"
    );
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0722"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_tail_value_in_a_function_body_is_canonical() {
    let source = "fn f() -> i32 {\n    1\n}\n";
    let sink = check(source, "f");
    assert!(sink.diagnostics().is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn a_tail_that_does_not_match_the_return_type_is_e0710_or_e0320() {
    let source = "fn f() -> i32 {\n    true\n}\n";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0710"), "{:#?}", sink.diagnostics());
    // A value that ends a function with no return type.
    let sink = check("fn f() {\n    1\n}\n", "f");
    assert!(has_code(&sink, "E0320"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_binding_of_an_unsized_type_is_e0726() {
    let source = "fn f(s: str) -> i32 {\n    return 0\n}\n";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0726"), "{:#?}", sink.diagnostics());
}

#[test]
fn an_integer_literal_that_does_not_fit_is_e0101() {
    let source = "fn f() -> u8 {\n    let x: u8 = 300\n    return x\n}\n";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0101"), "{:#?}", sink.diagnostics());
}

// ---- trait solving --------------------------------------------------

/// Run `f` with a solver over a package that records no closure kinds.
fn with_solver<T>(
    package: &Package,
    f: impl FnOnce(&GlobalCtxt<'_>, &crate::Solver<'_, '_>) -> T,
) -> T {
    let ctxt = GlobalCtxt::build(package).0;
    let infcx = crate::infer::InferCtxt::new(ctxt.tcx());
    let closures = rustc_hash::FxHashMap::default();
    let solver = crate::Solver::new(&ctxt, &infcx, &closures);
    f(&ctxt, &solver)
}

fn trait_ref(trait_: DefId, self_ty: Ty, args: &[Ty]) -> TraitRef {
    let substs: Vec<GenericArg> = args.iter().map(|&arg| GenericArg::Ty(arg)).collect();
    TraitRef {
        trait_,
        self_ty,
        substs: Substs::new(substs),
    }
}

#[test]
fn an_impl_with_a_where_clause_checks_its_bound() {
    let source = "\
trait Clone {}

struct Meters {
    n: i32
}

impl Clone for Meters {}

struct Vec2<T> {
    item: T
}

impl<T> Clone for Vec2<T> where T: Clone {}

struct Plain {
    n: i32
}

fn f() -> i32 {
    return 0
}
";
    let (package, sink) = compile(source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    with_solver(&package, |ctxt, solver| {
        let tcx = ctxt.tcx();
        let root = root_of(&package);
        let clone = child(&package, root, "Clone");
        let vec2 = child(&package, root, "Vec2");
        let meters = child(&package, root, "Meters");
        let plain = child(&package, root, "Plain");
        let wrapper =
            |inner| tcx.intern(TyKind::Adt(vec2, Substs::new(vec![GenericArg::Ty(inner)])));
        let meters_ty = tcx.intern(TyKind::Adt(meters, Substs::empty()));

        let holds = trait_ref(clone, wrapper(meters_ty), &[]);
        match solver.select(&holds, &[]) {
            Ok(ImplSource::Impl(id, substs)) => {
                assert_eq!(substs.ty(0), Some(meters_ty));
                let reference = ctxt.impl_trait_ref(id).expect("a trait ref");
                assert!(matches!(tcx.kind(reference.self_ty), TyKind::Adt(adt, _) if adt == vec2));
            }
            other => panic!("expected the generic impl, got {other:?}"),
        }

        let plain_ty = tcx.intern(TyKind::Adt(plain, Substs::empty()));
        let fails = trait_ref(clone, wrapper(plain_ty), &[]);
        assert_eq!(
            solver.select(&fails, &[]).unwrap_err(),
            SelectionError::NotImplemented
        );
    });
}

#[test]
fn a_where_clause_bound_satisfies_an_obligation() {
    let source = "\
trait Clone {}

fn f<T>(x: T) -> T where T: Clone {
    return x
}
";
    let (package, sink) = compile(source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    with_solver(&package, |ctxt, solver| {
        let tcx = ctxt.tcx();
        let root = root_of(&package);
        let clone = child(&package, root, "Clone");
        let f = child(&package, root, "f");
        let param = tcx.intern(TyKind::Param(0, Symbol::intern("T")));
        let obligation = trait_ref(clone, param, &[]);
        let env = ctxt.predicates_of(f);
        assert!(
            matches!(solver.select(&obligation, env), Ok(ImplSource::Param(0))),
            "the bound of the owner satisfies it"
        );
        assert_eq!(
            solver.select(&obligation, &[]).unwrap_err(),
            SelectionError::NotImplemented
        );
    });
}

#[test]
fn builtin_impls_cover_primitives_tuples_and_traits() {
    let source = "\
trait Copy {}
trait Sized {}
trait Send {}

fn f() -> i32 {
    return 0
}
";
    let (package, sink) = compile(source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    with_solver(&package, |ctxt, solver| {
        let tcx = ctxt.tcx();
        let root = root_of(&package);
        let copy = child(&package, root, "Copy");
        let sized = child(&package, root, "Sized");
        let send = child(&package, root, "Send");
        let int = tcx.int(IntTy::I32);

        let primitive = trait_ref(copy, int, &[]);
        assert!(matches!(
            solver.select(&primitive, &[]),
            Ok(ImplSource::Builtin(BuiltinImpl::Copy))
        ));
        let pair = tcx.intern(TyKind::Tuple(vec![int, tcx.bool()]));
        let tuple = trait_ref(copy, pair, &[]);
        assert!(matches!(
            solver.select(&tuple, &[]),
            Ok(ImplSource::Builtin(BuiltinImpl::Copy))
        ));
        let pointer = tcx.intern(TyKind::Ptr(Mutability::Not, int));
        let unsend = trait_ref(send, pointer, &[]);
        assert_eq!(
            solver.select(&unsend, &[]).unwrap_err(),
            SelectionError::NotImplemented
        );
        let slice = tcx.intern(TyKind::Slice(int));
        let not_sized = trait_ref(sized, slice, &[]);
        assert_eq!(
            solver.select(&not_sized, &[]).unwrap_err(),
            SelectionError::NotImplemented
        );
        let sized_int = trait_ref(sized, int, &[]);
        assert!(matches!(
            solver.select(&sized_int, &[]),
            Ok(ImplSource::Builtin(BuiltinImpl::Sized))
        ));
    });
}

#[test]
fn a_closure_implements_the_fn_traits_by_its_capture_kind() {
    let source = "\
trait Fn {}
trait FnMut {}

fn g(x: i32) -> i32 {
    return x
}

fn f() -> i32 {
    let h = fn(x: i32) -> i32 { x }
    return 0
}
";
    let (package, sink) = compile(source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let ctxt = GlobalCtxt::build(&package).0;
    let root = root_of(&package);
    let f = child(&package, root, "f");
    let (results, sink) = crate::typeck_body(&ctxt, f);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let infcx = crate::infer::InferCtxt::new(ctxt.tcx());
    let solver = crate::Solver::new(&ctxt, &infcx, &results.closure_kinds);
    let tcx = ctxt.tcx();

    let closure = package
        .iter_defs()
        .find(|(_, data)| data.kind == DefKind::Closure)
        .map(|(id, _)| id)
        .expect("a closure is collected");
    let closure_ty = tcx.intern(TyKind::Closure(closure, Substs::empty()));
    let fn_trait = child(&package, root, "Fn");
    let fn_mut = child(&package, root, "FnMut");
    assert!(
        matches!(
            solver.select(&trait_ref(fn_trait, closure_ty, &[]), &[]),
            Ok(ImplSource::Closure(id)) if id == closure
        ),
        "a closure that captures nothing is `Fn`"
    );
    assert!(matches!(
        solver.select(&trait_ref(fn_mut, closure_ty, &[]), &[]),
        Ok(ImplSource::Closure(_))
    ));

    let g = child(&package, root, "g");
    let item = tcx.intern(TyKind::FnDef(g, Substs::empty()));
    assert!(matches!(
        solver.select(&trait_ref(fn_trait, item, &[]), &[]),
        Ok(ImplSource::FnPointer)
    ));
}

#[test]
fn a_closure_captures_the_places_it_uses() {
    let source = "\
struct D(i32, i32)

struct B {
    y: i32
    c: i32
}

struct A {
    x: i32
    b: B
}

fn f(d: D, a: A, v: [i32; 3], i: usize, r: &B) -> i32 {
    let m = move fn() -> i32 { d.1 }
    let p = fn() -> i32 { a.b.c }
    let q = fn() -> i32 { v[i] }
    let s = fn() -> i32 { (*r).c }
    return 0
}
";
    let (package, sink) = compile(source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let ctxt = GlobalCtxt::build(&package).0;
    let f = child(&package, root_of(&package), "f");
    let (results, sink) = crate::typeck_body(&ctxt, f);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let mut closures: Vec<_> = package
        .iter_defs()
        .filter(|(_, data)| data.kind == DefKind::Closure)
        .map(|(id, data)| (data.span.lo, id))
        .collect();
    closures.sort();
    let places = |index: usize| {
        results.closure_captures[&closures[index].1]
            .iter()
            .map(|(place, mode)| (place.local.index(), place.projs.clone(), *mode))
            .collect::<Vec<_>>()
    };
    let not = Some(Mutability::Not);
    // `move || d.1` takes only the field, by value.
    assert_eq!(places(0), vec![(0, vec![CaptureProj::Field(1)], None)]);
    assert_eq!(
        places(1),
        vec![(1, vec![CaptureProj::Field(1), CaptureProj::Field(1)], not)]
    );
    // An index captures the whole array, and the index.
    assert_eq!(places(2), vec![(2, vec![], not), (3, vec![], not)]);
    // Past a shared reference, the referent serves.
    assert_eq!(places(3), vec![(4, vec![CaptureProj::Deref], not)]);
}

#[test]
fn an_associated_type_normalizes_through_its_impl() {
    let source = "\
trait Iterator {
    type Item
    fn next(&self) -> bool
}

struct Counter {
    n: i32
}

impl Iterator for Counter {
    type Item = i32

    fn next(&self) -> bool {
        return true
    }
}

fn f() -> i32 {
    return 0
}
";
    let (package, sink) = compile(source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    with_solver(&package, |ctxt, solver| {
        let tcx = ctxt.tcx();
        let root = root_of(&package);
        let iterator = child(&package, root, "Iterator");
        let counter = child(&package, root, "Counter");
        let counter_ty = tcx.intern(TyKind::Adt(counter, Substs::empty()));
        let obligation = trait_ref(iterator, counter_ty, &[]);
        assert_eq!(
            solver.assoc_type_of(&obligation, "Item", &[]),
            Some(tcx.int(IntTy::I32))
        );
    });
}

#[test]
fn an_associated_type_binding_decides_a_parameter() {
    let source = "\
enum Option<T> {
    Some(T)
    None
}

trait Iterator {
    type Item
    fn next(&mut self) -> Option<Self::Item>
}

struct IntoIter {
    n: i32
}

impl Iterator for IntoIter {
    type Item = i32

    fn next(&mut self) -> Option<i32> {
        return Option::Some(self.n)
    }
}

fn first_of<I, T>(iter: I) -> Option<T> where I: Iterator<Item = T> {
    let mut iter = iter
    return iter.next()
}

fn use_it() -> i32 {
    let it = IntoIter { n: 7 }
    match first_of(it) {
        Option::Some(value) => {
            return value
        }
        Option::None => {
            return 0
        }
    }
}
";
    let sink = check(source, "use_it");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn an_impl_parameter_named_only_by_a_binding_is_inferred() {
    let source = "\
enum Option<T> {
    Some(T)
    None
}

trait Iterator {
    type Item
    fn next(&mut self) -> Option<Self::Item>
}

struct IntoIter {
    n: i32
}

impl Iterator for IntoIter {
    type Item = i32

    fn next(&mut self) -> Option<i32> {
        return Option::Some(self.n)
    }
}

trait Ext<T> {
    fn nx(&mut self) -> Option<T>
}

impl<I, T> Ext<T> for I where I: Iterator<Item = T> {
    fn nx(&mut self) -> Option<T> {
        return self.next()
    }
}

trait Wrap<A> {
    fn first(self) -> Option<A>
}

impl<A, I> Wrap<A> for I where I: Ext<A> {
    fn first(self) -> Option<A> {
        let mut iter = self
        return iter.nx()
    }
}

fn use_it() {
    let it = IntoIter { n: 7 }
    let first = it.first()
}
";
    let sink = check(source, "use_it");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn a_generic_fn_may_return_a_projection_of_its_parameter() {
    let source = "\
enum Option<T> {
    Some(T)
    None
}

trait Iterator {
    type Item
    fn next(&mut self) -> Option<Self::Item>
}

struct IntoIter {
    n: i32
}

impl Iterator for IntoIter {
    type Item = i32

    fn next(&mut self) -> Option<i32> {
        return Option::Some(self.n)
    }
}

fn first<I>(iter: I) -> Option<I::Item> where I: Iterator {
    let mut iter = iter
    return iter.next()
}

fn use_it() -> i32 {
    let it = IntoIter { n: 7 }
    match first(it) {
        Option::Some(value) => {
            return value
        }
        Option::None => {
            return 0
        }
    }
}
";
    let sink = check(source, "use_it");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn a_comparison_normalizes_a_projection_in_its_operands() {
    let source = "\
enum Option<T> {
    Some(T)
    None
}

trait PartialEq<Rhs> {
    fn eq(&self, other: &Rhs) -> bool
}

impl<T> PartialEq<Option<T>> for Option<T> {
    fn eq(&self, other: &Option<T>) -> bool {
        return true
    }
}

trait Iterator {
    type Item
    fn next(&mut self) -> Option<Self::Item>
}

fn first_is_seven<I>(it: I) -> bool where I: Iterator<Item = i32> {
    let mut it = it
    return it.next() == Option::Some(7)
}
";
    let sink = check(source, "first_is_seven");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn a_bound_that_needs_itself_is_e0723() {
    let source = "\
trait Loop {}

impl<T> Loop for T where T: Loop {}

fn f() -> i32 {
    return 0
}
";
    let (package, sink) = compile(source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    with_solver(&package, |ctxt, solver| {
        let tcx = ctxt.tcx();
        let root = root_of(&package);
        let loop_ = child(&package, root, "Loop");
        let obligation = trait_ref(loop_, tcx.int(IntTy::I32), &[]);
        assert_eq!(
            solver.select(&obligation, &[]).unwrap_err(),
            SelectionError::Overflow
        );
    });
}

#[test]
fn two_impls_of_one_trait_overlap_is_e0119() {
    let source = "\
struct S {
    x: i32
}

trait Show {}

impl Show for S {}

impl Show for S {}
";
    let (_, sink) = compile(source);
    assert!(has_code(&sink, "E0119"), "{:#?}", sink.diagnostics());
    assert!(!has_code(&sink, "E0724"), "{:#?}", sink.diagnostics());
}

// The bound on `T` names parameters after the overlap binds it, and holds for
// some choice of them.
#[test]
fn a_bound_that_may_hold_does_not_part_two_impls() {
    let traits = "\
struct V<T>(T)
struct W<T>(T)

trait P<A> {}

impl<X> P<X> for V<X> {}

impl<A, B> P<(A, B)> for W<(B, A)> {}

trait Q {}

";
    for pair in [
        "impl<T, U> Q for (T, U) where T: P<U> {}\n\nimpl<U> Q for (V<U>, U) {}\n",
        "impl<U, T> Q for (T, U) where T: P<U> {}\n\nimpl<U> Q for (V<U>, U) {}\n",
        "impl<T> Q for T where T: P<(i32, i32)> {}\n\nimpl<B> Q for W<(B, B)> {}\n",
        "impl<T, U> Q for (T, U) where T: P<U> {}\n\nimpl<A, B> Q for (W<(B, A)>, (A, B)) {}\n",
        "impl<T, U> Q for (T, U) where T: P<U> {}\n\nimpl<A, B> Q for (V<A>, B) {}\n",
    ] {
        let (_, sink) = compile(&format!("{traits}{pair}"));
        assert!(has_code(&sink, "E0119"), "{pair}{:#?}", sink.diagnostics());
    }
    let apart = "impl<T> Q for T where T: P<i32> {}\n\nimpl<B> Q for W<(B, B)> {}\n";
    let (_, sink) = compile(&format!("{traits}{apart}"));
    assert!(!has_code(&sink, "E0119"), "{:#?}", sink.diagnostics());
}

// An orphan overlap (`Default for Option<S>`, `From<Vec<S>> for
// Vec<S>`) is E0117, not E0119; those need std's impls, so they live in
// `tests/ui/coherence_codes.shiba`, which the driver harness checks.

#[test]
fn an_impl_of_a_builtin_trait_for_a_foreign_type_is_e0725() {
    let source = "trait Clone {}\n\nimpl Clone for i32 {}\n";
    let (_, sink) = compile(source);
    assert!(has_code(&sink, "E0725"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_method_of_a_where_clause_bound_is_found() {
    let source = "\
trait Doubler {
    fn double(&self) -> i32
}

fn f<T>(x: T) -> i32 where T: Doubler {
    return x.double()
}
";
    let (results, sink, package) = typeck(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let resolution = results
        .method_resolutions
        .values()
        .next()
        .expect("one method call");
    assert_eq!(resolution.kind, MethodKind::Trait);
    let ctxt = GlobalCtxt::build(&package).0;
    let tcx = ctxt.tcx();
    assert_eq!(
        resolution.substs.ty(0),
        Some(tcx.intern(TyKind::Param(0, Symbol::intern("T"))))
    );
}

/// `p.same(p)` on `p: &(i32, i32)` is the tuple's `&self` method (the
/// receiver by value), not the `&T` blanket's (which needs an autoref).
#[test]
fn a_reference_receiver_takes_the_referents_method_before_autoref() {
    let source = "\
trait Same {
    fn same(&self, other: &Self) -> bool
}

impl Same for (i32, i32) {
    fn same(&self, other: &(i32, i32)) -> bool {
        return true
    }
}

impl<T> Same for &T where T: Same {
    fn same(&self, other: &&T) -> bool {
        return false
    }
}

fn f(p: &(i32, i32)) -> bool {
    return p.same(p)
}
";
    let (results, sink, _) = typeck(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let resolution = results
        .method_resolutions
        .values()
        .next()
        .expect("one method call");
    assert_eq!(resolution.kind, MethodKind::Trait);
    assert_eq!(resolution.substs.ty(0), None, "the blanket impl was picked");
}

// ---- patterns and exhaustiveness -----------------------------------

/// The `missing` field of the first `E0330` in `sink`.
fn missing_of(sink: &ErrorSink) -> Option<serde_json::Value> {
    let diag = sink
        .diagnostics()
        .iter()
        .find(|diag| diag.code.as_str() == codes::E0330.as_str())?;
    diag.extra.get("missing").cloned()
}

#[test]
fn a_bool_match_with_both_arms_is_exhaustive() {
    let source = "\
fn f(b: bool) -> i32 {
    let v = match b {
        true => { 1 }
        false => { 0 }
    }
    return v
}
";
    let sink = check(source, "f");
    // Only `bool_match`.
    let others = sink
        .diagnostics()
        .iter()
        .any(|d| d.code.as_str() != "W0008");
    assert!(!others, "{:#?}", sink.diagnostics());
}

#[test]
fn a_missing_bool_arm_is_e0330_with_a_fix() {
    let source = "\
fn f(b: bool) -> i32 {
    match b {
        true => { 1 }
    }
}
";
    let (_, sink, _) = typeck(source, "f");
    assert_eq!(
        missing_of(&sink),
        Some(serde_json::json!(["false"])),
        "{:#?}",
        sink.diagnostics()
    );
    let diag = sink
        .diagnostics()
        .iter()
        .find(|diag| diag.code.as_str() == codes::E0330.as_str())
        .expect("E0330");
    let fix = diag.certain_fix().expect("a certain fix");
    assert!(fix.text.contains("false => { todo() }"), "{}", fix.text);
}

#[test]
fn an_arm_after_a_wildcard_is_unreachable() {
    let source = "\
fn f(b: bool) -> i32 {
    match b {
        _ => { 1 }
        true => { 2 }
    }
}
";
    let sink = check(source, "f");
    assert!(has_code(&sink, "W0001"), "{:#?}", sink.diagnostics());
    assert!(!has_code(&sink, "E0330"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_missing_enum_variant_is_e0330() {
    let source = "\
enum Shape {
    Circle(f64)
    Empty
}

fn f(shape: Shape) -> i32 {
    match shape {
        Shape::Circle(radius) => { 1 }
    }
}
";
    let (_, sink, _) = typeck(source, "f");
    assert_eq!(
        missing_of(&sink),
        Some(serde_json::json!(["Shape::Empty"])),
        "{:#?}",
        sink.diagnostics()
    );
}

#[test]
fn a_nested_witness_reassembles_its_constructor() {
    let source = "\
enum Option {
    Some(i32)
    None
}

enum Wrapper {
    Wrap(Option)
}

fn f(w: Wrapper) -> i32 {
    let v = match w {
        Wrapper::Wrap(Option::Some(x)) => { x }
    }
    return v
}
";
    let (_, sink, _) = typeck(source, "f");
    assert_eq!(
        missing_of(&sink),
        Some(serde_json::json!(["Wrapper::Wrap(Option::None)"])),
        "{:#?}",
        sink.diagnostics()
    );
}

#[test]
fn integer_ranges_are_split_into_intervals() {
    let source = "\
fn f(n: u8) -> i32 {
    let v = match n {
        0..=254 => { 1 }
    }
    return v
}
";
    let (_, sink, _) = typeck(source, "f");
    assert_eq!(
        missing_of(&sink),
        Some(serde_json::json!(["255"])),
        "{:#?}",
        sink.diagnostics()
    );
}

#[test]
fn a_range_covering_the_domain_is_exhaustive() {
    let source = "\
fn f(n: u8) -> i32 {
    let v = match n {
        0..=255 => { 1 }
    }
    return v
}
";
    let sink = check(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn an_array_pattern_of_full_length_is_exhaustive() {
    let source = "\
fn f(a: [i32; 2]) -> i32 {
    let v = match a {
        [x, y] => { x + y }
    }
    return v
}
";
    let sink = check(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn an_array_pattern_of_the_wrong_length_is_e0334() {
    let source = "\
fn f(a: [i32; 2]) -> i32 {
    match a {
        [x] => { x }
        _ => { 0 }
    }
}
";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0334"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_tuple_pattern_of_the_wrong_length_is_e0334() {
    let source = "\
fn f() -> i32 {
    let (a, b, c) = (1, 2)
    return 0
}
";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0334"), "{:#?}", sink.diagnostics());
    assert!(!has_code(&sink, "E0336"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_pattern_of_the_wrong_type_is_e0333() {
    let source = "\
fn f(n: i32) -> i32 {
    match n {
        true => { 1 }
        _ => { 0 }
    }
}
";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0333"), "{:#?}", sink.diagnostics());
}

#[test]
fn or_pattern_alternatives_must_bind_the_same_names() {
    let source = "\
enum Option {
    Some(i32)
    None
}

fn f(o: Option) -> i32 {
    match o {
        Option::Some(x) | Option::None => { 0 }
    }
}
";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0335"), "{:#?}", sink.diagnostics());
    assert!(!has_code(&sink, "E0330"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_refutable_let_pattern_is_e0336() {
    let source = "\
fn f(n: i32) -> i32 {
    let 0 = n
    return n
}
";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0336"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_refutable_for_pattern_is_e0336() {
    let source = "\
fn f() -> i32 {
    for 0 in [1, 2] {
    }
    return 0
}
";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0336"), "{:#?}", sink.diagnostics());
}

#[test]
fn match_ergonomics_bind_through_one_reference() {
    let source = "\
struct Point {
    x: i32
}

fn f(p: &Point) -> i32 {
    let Point { x: x } = p
    return *x
}
";
    let sink = check(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn a_struct_pattern_may_omit_a_field_with_a_rest() {
    let source = "\
struct Point {
    x: i32
    y: i32
}

fn f(p: Point) -> i32 {
    let Point { x: x, .. } = p
    return x
}
";
    let sink = check(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn a_struct_pattern_missing_a_field_is_e0720() {
    let source = "\
struct Point {
    x: i32
    y: i32
}

fn f(p: Point) -> i32 {
    let Point { x: x } = p
    return x
}
";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0720"), "{:#?}", sink.diagnostics());
    assert!(!has_code(&sink, "E0336"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_struct_pattern_with_an_unknown_field_is_e0721() {
    let source = "\
struct Point {
    x: i32
    y: i32
}

fn f(p: Point) -> i32 {
    let Point { x: x, z: z, .. } = p
    return x
}
";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0721"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_guarded_arm_never_counts_toward_exhaustiveness() {
    let source = "\
fn f(n: i32) -> i32 {
    let v = match n {
        x if x > 0 => { 1 }
    }
    return v
}
";
    let sink = check(source, "f");
    assert!(has_code(&sink, "E0330"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_guard_with_a_wildcard_arm_is_exhaustive() {
    let source = "\
fn f(n: i32) -> i32 {
    let v = match n {
        x if x > 0 => { 1 }
        _ => { 0 }
    }
    return v
}
";
    let sink = check(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn a_self_associated_type_lowers_to_its_impl_value() {
    let source = "\
pub trait Add {
    type Output
    fn add(self, other: Self) -> Self::Output
}
pub struct Meters
impl Add for Meters {
    type Output = Meters
    fn add(self, other: Meters) -> Self::Output {
        return self
    }
}
";
    let (package, sink) = compile(source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let ctxt = types(&package);
    let meters = package
        .iter_defs()
        .find(|(_, data)| data.kind == DefKind::Struct && data.name == Symbol::intern("Meters"))
        .map(|(id, _)| id)
        .expect("Meters is declared");
    let expected = ctxt.tcx().intern(TyKind::Adt(meters, Substs::empty()));
    let add = package
        .iter_defs()
        .find(|(_, data)| {
            data.name == Symbol::intern("add")
                && data
                    .parent
                    .is_some_and(|parent| package.def(parent).kind == DefKind::Impl)
        })
        .map(|(id, _)| id)
        .expect("add is declared");
    assert_eq!(ctxt.fn_sig(add).map(|sig| sig.output), Some(expected));
}

#[test]
fn a_template_splits_into_text_and_holes() {
    let (pieces, diag) = parse_template("{} and {:?}", Span::new(FileId(0), 0, 10));
    assert!(diag.is_none(), "{diag:#?}");
    assert_eq!(
        pieces,
        vec![
            Piece::Hole {
                spec: Spec::Display,
                index: 0,
            },
            Piece::Text(Symbol::intern(" and ")),
            Piece::Hole {
                spec: Spec::Debug,
                index: 1,
            },
        ]
    );
}

#[test]
fn a_template_reads_escapes_and_padding() {
    let span = Span::new(FileId(0), 0, 20);
    let (pieces, diag) = parse_template("{{}} {:.2}|{:>5}|{:<3}", span);
    assert!(diag.is_none(), "{diag:#?}");
    assert_eq!(
        pieces,
        vec![
            Piece::Text(Symbol::intern("{} ")),
            Piece::Hole {
                spec: Spec::Precision(2),
                index: 0,
            },
            Piece::Text(Symbol::intern("|")),
            Piece::Hole {
                spec: Spec::Right(5),
                index: 1,
            },
            Piece::Text(Symbol::intern("|")),
            Piece::Hole {
                spec: Spec::Left(3),
                index: 2,
            },
        ]
    );
}

#[test]
fn a_template_reads_a_radix_and_a_zero_fill() {
    let span = Span::new(FileId(0), 0, 20);
    let (pieces, diag) = parse_template("{:08b}|{:x}|{:4o}|{:X}|{:08}", span);
    assert!(diag.is_none(), "{diag:#?}");
    assert_eq!(
        pieces,
        vec![
            Piece::Hole {
                spec: Spec::Radix {
                    base: 2,
                    upper: false,
                    width: Some(8),
                    zero: true,
                },
                index: 0,
            },
            Piece::Text(Symbol::intern("|")),
            Piece::Hole {
                spec: Spec::Radix {
                    base: 16,
                    upper: false,
                    width: None,
                    zero: false,
                },
                index: 1,
            },
            Piece::Text(Symbol::intern("|")),
            Piece::Hole {
                spec: Spec::Radix {
                    base: 8,
                    upper: false,
                    width: Some(4),
                    zero: false,
                },
                index: 2,
            },
            Piece::Text(Symbol::intern("|")),
            Piece::Hole {
                spec: Spec::Radix {
                    base: 16,
                    upper: true,
                    width: None,
                    zero: false,
                },
                index: 3,
            },
            Piece::Text(Symbol::intern("|")),
            Piece::Hole {
                spec: Spec::Zero(8),
                index: 4,
            },
        ]
    );
}

#[test]
fn a_malformed_template_reports_e0730() {
    for template in ["{", "a} b", "{:z}", "{:.}", "{:8q}", "{x}"] {
        let (_, diag) = parse_template(template, Span::new(FileId(0), 0, 5));
        let diag = diag.unwrap_or_else(|| panic!("`{template}` is malformed"));
        assert_eq!(diag.code.as_str(), "E0730", "`{template}`");
    }
}

// ---- recognizing a format call -------------------------------------

/// A stand-in `std::fmt`: the signatures a recognized call replaces.
const STD_FMT: &str = concat!(
    "pub trait Display { fn fmt(&self) }\n",
    "pub trait Debug { fn fmt(&self) }\n",
    "pub struct Arguments { count: usize }\n",
    "pub fn format(arguments: Arguments) -> usize { return arguments.count }\n",
    "pub fn print(arguments: Arguments) { }\n",
    "pub fn println(arguments: Arguments) { }\n",
    "pub fn eprintln(arguments: Arguments) { }\n",
);

/// A caller that has a `Display` type of its own in scope.
const SHOWN: &str = concat!(
    "use std::fmt::Display\n",
    "use std::fmt::println\n",
    "struct Shown { value: i32 }\n",
    "impl Display for Shown { fn fmt(&self) { } }\n",
);

/// Type-check `main` of `source`, resolved against [`STD_FMT`].
fn format_check(source: &str) -> (TypeckResults, ErrorSink) {
    let files = vec![
        (ModulePath::root(), parse(source)),
        (ModulePath::new(&["std"]), parse("")),
        (ModulePath::new(&["std", "fmt"]), parse(STD_FMT)),
    ];
    let (mut package, sink) = collect(PkgId(0), files.clone());
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let mut sink = resolve(&mut package, &files, &Roots::default());
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let (ctxt, mut typeck) = GlobalCtxt::build(&package);
    sink.extend(typeck.take());
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let def = child(&package, root_of(&package), "main");
    let (results, sink) = crate::typeck_body(&ctxt, def);
    (results, sink)
}

#[test]
fn a_format_call_records_its_template() {
    let source = format!(
        "{SHOWN}fn main() {{\n    println(\"hi {{}}, {{}}!\", Shown {{ value: 1 }}, Shown {{ value: 2 }})\n}}\n"
    );
    let (results, sink) = format_check(&source);
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    assert_eq!(results.format_args.len(), 1);
    let pieces = results.format_args.values().next().expect("one call");
    assert_eq!(
        pieces,
        &vec![
            Piece::Text(Symbol::intern("hi ")),
            Piece::Hole {
                spec: Spec::Display,
                index: 0,
            },
            Piece::Text(Symbol::intern(", ")),
            Piece::Hole {
                spec: Spec::Display,
                index: 1,
            },
            Piece::Text(Symbol::intern("!")),
        ]
    );
}

#[test]
fn a_hole_needs_the_trait_it_prints_with() {
    let plain = "struct Plain { value: i32 }\n";
    for template in ["{}", "{:?}"] {
        let source = format!(
            "use std::fmt::println\n{plain}fn main() {{\n    println(\"{template}\", Plain {{ value: 1 }})\n}}\n"
        );
        let (_, sink) = format_check(&source);
        assert!(
            has_code(&sink, "E0732"),
            "`{template}`: {:#?}",
            sink.diagnostics()
        );
    }
}

#[test]
fn a_placeholder_count_mismatch_is_rejected() {
    let source = format!(
        "{SHOWN}fn main() {{\n    println(\"{{}}\", Shown {{ value: 1 }}, Shown {{ value: 2 }})\n}}\n"
    );
    let (_, sink) = format_check(&source);
    assert!(has_code(&sink, "E0731"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_malformed_template_is_reported_at_the_call() {
    let source =
        format!("{SHOWN}fn main() {{\n    println(\"{{:q}}\", Shown {{ value: 1 }})\n}}\n");
    let (_, sink) = format_check(&source);
    assert!(has_code(&sink, "E0730"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_lone_non_literal_argument_prints_as_display() {
    let source = format!("{SHOWN}fn main() {{\n    println(Shown {{ value: 1 }})\n}}\n");
    let (results, sink) = format_check(&source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let pieces: Vec<_> = results.format_args.values().collect();
    assert_eq!(
        pieces,
        [&vec![Piece::Hole {
            spec: Spec::Display,
            index: 0
        }]]
    );
}

#[test]
fn a_non_literal_first_argument_with_more_is_an_ordinary_call() {
    let source = format!("{SHOWN}fn main() {{\n    println(1, 2)\n}}\n");
    let (_, sink) = format_check(&source);
    assert!(has_code(&sink, "E0713"), "{:#?}", sink.diagnostics());
    assert!(!has_code(&sink, "E0731"), "{:#?}", sink.diagnostics());
}

// ---- exhaustiveness: usefulness with range splitting and slices ---------

#[test]
fn tc_exhaust_char_witnesses_render_as_char_literals() {
    let source = "\
fn f(c: char) -> i32 {
    let v = match c {
        'a'..='z' => { 1 }
        '\\u{1}' => { 2 }
    }
    return v
}
";
    let (_, sink, _) = typeck(source, "f");
    assert_eq!(
        missing_of(&sink),
        Some(serde_json::json!([
            "'\\0'",
            "'\\u{2}'..='`'",
            "'{'..='\\u{d7ff}'",
            "'\\u{e000}'..='\\u{10ffff}'"
        ])),
        "{:#?}",
        sink.diagnostics()
    );
}

#[test]
fn tc_exhaust_a_char_domain_skips_the_surrogates() {
    let source = "\
fn f(c: char) -> i32 {
    let v = match c {
        '\\0'..='\\u{d7ff}' => { 1 }
        '\\u{e000}'..='\\u{10ffff}' => { 2 }
    }
    return v
}
";
    let sink = check(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn tc_exhaust_every_constructor_of_a_complete_column_is_tried() {
    let source = "\
enum Option {
    Some(bool)
    None
}

fn f(x: Option, b: bool) -> i32 {
    let v = match (x, b) {
        (_, true) => { 1 }
        (Option::None, _) => { 2 }
        (Option::Some(false), _) => { 3 }
    }
    return v
}
";
    let (_, sink, _) = typeck(source, "f");
    assert_eq!(
        missing_of(&sink),
        Some(serde_json::json!(["(Option::Some(true), false)"])),
        "{:#?}",
        sink.diagnostics()
    );
}

#[test]
fn tc_exhaust_split_ranges_are_checked_per_column() {
    let source = "\
fn f(x: (u8, bool)) -> i32 {
    let v = match x {
        (0..=100, true) => { 1 }
        (101..=255, _) => { 2 }
    }
    return v
}
";
    let (_, sink, _) = typeck(source, "f");
    assert_eq!(
        missing_of(&sink),
        Some(serde_json::json!(["(0..=100, false)"])),
        "{:#?}",
        sink.diagnostics()
    );
}

#[test]
fn tc_exhaust_an_exclusive_range_stops_before_its_end() {
    let source = "\
fn f(x: u8) -> i32 {
    let v = match x {
        0..10 => { 1 }
        11..=255 => { 2 }
    }
    return v
}
";
    let (_, sink, _) = typeck(source, "f");
    assert_eq!(
        missing_of(&sink),
        Some(serde_json::json!(["10"])),
        "{:#?}",
        sink.diagnostics()
    );
}

#[test]
fn tc_exhaust_a_wildcard_under_a_reference_is_padded() {
    let source = "\
enum Option {
    Some(i32)
    None
}

fn f(x: &Option) -> i32 {
    let v = match x {
        Option::Some(n) => { 1 }
        _ => { 0 }
    }
    return v
}
";
    let sink = check(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn tc_exhaust_a_slice_by_length_is_exhaustive() {
    let source = "\
fn f(x: &[i32]) -> i32 {
    let v = match x {
        [] => { 0 }
        [a] => { 1 }
        [a, b, ..] => { 2 }
    }
    return v
}
";
    let sink = check(source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn tc_exhaust_a_float_needs_a_wildcard() {
    let source = "\
fn f(x: f64) -> i32 {
    let v = match x {
        1.0 => { 1 }
        2.0 => { 2 }
    }
    return v
}
";
    let (_, sink, _) = typeck(source, "f");
    assert_eq!(
        missing_of(&sink),
        Some(serde_json::json!(["_"])),
        "{:#?}",
        sink.diagnostics()
    );
}

#[test]
fn tc_exhaust_string_literals_are_distinct_opaque_values() {
    let source = "\
fn f(s: &str) -> i32 {
    let v = match s {
        \"one\" => { 1 }
        \"two\" => { 2 }
        \"one\" => { 3 }
    }
    return v
}
";
    let (_, sink, _) = typeck(source, "f");
    assert_eq!(
        missing_of(&sink),
        Some(serde_json::json!(["_"])),
        "{:#?}",
        sink.diagnostics()
    );
    let dead: Vec<u32> = sink
        .diagnostics()
        .iter()
        .filter(|diag| diag.code.as_str() == "W0001")
        .map(|diag| diag.spans[0].0.lo)
        .collect();
    assert_eq!(dead.len(), 1, "{:#?}", sink.diagnostics());
    assert_eq!(dead[0] as usize, source.rfind("\"one\"").unwrap());
}

#[test]
fn tc_exhaust_many_literal_arms_are_exhaustive() {
    let mut source = String::from("fn f(x: u16) -> i32 {\n    let v = match x {\n");
    for value in 0..2_000 {
        source.push_str(&format!("        {value} => {{ 1 }}\n"));
    }
    source.push_str("        2000..=65535 => { 2 }\n    }\n    return v\n}\n");
    let sink = check(&source, "f");
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
}

#[test]
fn an_impl_parameter_left_open_by_the_header_comes_from_its_bounds() {
    let source = "\
trait FnOnce<Args, Output> {}
trait FnMut<Args, Output>: FnOnce<Args, Output> {}
trait Next<T> {}

struct Counter {}

struct Apply<I, F> {
    iter: I
    f: F
}

impl Next<i32> for Counter {}

impl<T, B, I, F> Next<B> for Apply<I, F> where I: Next<T>, F: FnMut(T) -> B {}

fn widen(x: i32) -> i64 {
    return x as i64
}

fn f() -> i32 {
    let h = fn(x: i32) -> bool { return x > 0 }
    return 0
}
";
    let (package, sink) = compile(source);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let ctxt = GlobalCtxt::build(&package).0;
    let root = root_of(&package);
    let tcx = ctxt.tcx();
    let next = child(&package, root, "Next");
    let counter = tcx.intern(TyKind::Adt(
        child(&package, root, "Counter"),
        Substs::empty(),
    ));
    let apply = child(&package, root, "Apply");
    let apply_ty = |f: Ty| {
        tcx.intern(TyKind::Adt(
            apply,
            Substs::new(vec![GenericArg::Ty(counter), GenericArg::Ty(f)]),
        ))
    };
    let (_, sink) = crate::typeck_body(&ctxt, child(&package, root, "f"));
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    // No closure records of its own, as in mono: the package's answer.
    let infcx = crate::infer::InferCtxt::new(ctxt.tcx());
    let kinds = rustc_hash::FxHashMap::default();
    let solver = crate::Solver::new(&ctxt, &infcx, &kinds);
    let widen = tcx.intern(TyKind::FnDef(
        child(&package, root, "widen"),
        Substs::empty(),
    ));
    let closure = package
        .iter_defs()
        .find(|(_, data)| data.kind == DefKind::Closure)
        .map(|(id, _)| id)
        .expect("a closure is collected");
    let closure = tcx.intern(TyKind::Closure(
        closure,
        Substs::new(vec![GenericArg::Ty(tcx.unit())]),
    ));
    for (f, output) in [(widen, tcx.int(IntTy::I64)), (closure, tcx.bool())] {
        let obligation = trait_ref(next, apply_ty(f), &[tcx.error()]);
        let Ok(ImplSource::Impl(_, substs)) = solver.select(&obligation, &[]) else {
            panic!("`Apply` implements `Next`");
        };
        let tys: Vec<Ty> = substs.tys().collect();
        assert_eq!(tys, vec![tcx.int(IntTy::I32), output, counter, f]);
    }
}

/// The `as T` remedy is offered only for a cast the writer can spell and the
/// language allows: an unresolved literal shows as `{integer}`, which does not
/// parse, and `1 as bool` does not compile.
#[test]
fn a_mismatch_offers_a_cast_only_between_concrete_primitives() {
    let source = "\
fn f(c: bool) -> i64 {
    let x = if c { 1 } else { true }
    return x
}
";
    let (_, sink, _) = typeck(source, "f");
    let diag = sink
        .diagnostics()
        .iter()
        .find(|diag| diag.code.as_str() == codes::E0710.as_str())
        .expect("E0710");
    assert!(
        !diag.fixes.iter().any(|fix| fix.text.contains(" as ")),
        "{:?}",
        diag.fixes
    );

    let source = "\
fn float() -> f64 {
    return 1.5
}

fn f() -> i64 {
    let x: i64 = float()
    return x
}
";
    let (_, sink, _) = typeck(source, "f");
    let diag = sink
        .diagnostics()
        .iter()
        .find(|diag| diag.code.as_str() == codes::E0710.as_str())
        .expect("E0710");
    assert!(
        diag.fixes.iter().any(|fix| fix.text == " as i64"),
        "{:?}",
        diag.fixes
    );

    let source = "\
fn number() -> i64 {
    return 1
}

fn f() -> char {
    let c: char = number()
    return c
}
";
    let (_, sink, _) = typeck(source, "f");
    let diag = sink
        .diagnostics()
        .iter()
        .find(|diag| diag.code.as_str() == codes::E0710.as_str())
        .expect("E0710");
    assert!(
        !diag.fixes.iter().any(|fix| fix.text.contains(" as ")),
        "{:?}",
        diag.fixes
    );
}

/// A narrowing integer mismatch offers `try_from`, never a truncating `as`.
/// (`.into()` needs std's `From` impls; `rv_likely_fixes` covers it.)
#[test]
fn a_narrowing_integer_mismatch_offers_try_from() {
    let source = "\
fn wide() -> i64 {
    return 1
}

fn g() -> i32 {
    let x: i32 = wide()
    return x
}
";
    let (_, sink, _) = typeck(source, "g");
    let diag = sink
        .diagnostics()
        .iter()
        .find(|diag| diag.code.as_str() == codes::E0710.as_str())
        .expect("E0710");
    assert!(
        diag.fixes
            .iter()
            .any(|fix| fix.text.starts_with("i32::try_from(") && fix.text.ends_with(".unwrap()")),
        "{:?}",
        diag.fixes
    );
    assert!(
        !diag.fixes.iter().any(|fix| fix.text.contains(" as ")),
        "{:?}",
        diag.fixes
    );
}

/// Each constant-evaluation message is written once. `consts.rs` and
/// `interp.rs` carried the same text twice, so a wording change had to be made
/// in both and drifted when it was not.
#[test]
fn each_const_eval_message_is_written_once() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for message in [
        "this constant divides by zero",
        "this constant overflows",
        "an array length must be an integer literal",
    ] {
        let mut found = 0;
        for entry in std::fs::read_dir(&dir).expect("read src") {
            let path = entry.expect("entry").path();
            if path.extension().is_none_or(|ext| ext != "rs")
                || path.file_name().is_some_and(|name| name == "tests.rs")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("read");
            found += text.matches(message).count();
        }
        assert_eq!(found, 1, "`{message}` is written {found} times");
    }
}

#[test]
fn const_generic_lengths_infer_and_a_mismatch_names_both() {
    let source = "fn sum<const N: usize>(a: [i32; N]) -> i32 {\n    return a[0]\n}\n\n\
                  fn take(a: [i32; 3]) -> i32 {\n    return a[0]\n}\n\n\
                  fn f() -> i32 {\n    let a: [i32; 4] = [1, 2, 3, 4]\n    \
                  return sum(a) + sum::<2>([1, 2]) + take(a)\n}\n";
    let sink = check(source, "f");
    let messages: Vec<&str> = (sink.diagnostics().iter())
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    assert_eq!(messages, vec!["expected `[i32; 3]`, found `[i32; 4]`"]);
}

#[test]
fn an_exhaustive_or_pattern_over_literal_payloads_is_irrefutable() {
    let source = "\
enum R<T> {
    A(T)
    B(T)
}

fn f() -> i32 {
    let mut t = 0
    for R::A(x) | R::B(x) in [R::A(1), R::B(2)] {
        t += x
    }
    return t
}
";
    let sink = check(source, "f");
    assert!(!has_code(&sink, "E0336"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_guarded_arm_with_too_many_or_combinations_is_e0335() {
    let arm = |n: usize| {
        let alts = |x: &str| format!("R::A({x}) | R::B({x})");
        let names: Vec<String> = (0..n).map(|i| format!("a{i}")).collect();
        let pats: Vec<String> = names.iter().map(|x| alts(x)).collect();
        let tys = vec!["R"; n].join(", ");
        format!(
            "enum R {{\n    A(i32)\n    B(i32)\n}}\n\nfn f(t: ({tys})) -> i32 {{\n    match t {{\n        ({}) if {} > 0 => 1\n        _ => 0\n    }}\n}}\n",
            pats.join(", "),
            names.join(" + ")
        )
    };
    let sink = check(&arm(8), "f");
    assert!(!has_code(&sink, "E0335"), "{:#?}", sink.diagnostics());
    let sink = check(&arm(9), "f");
    assert!(has_code(&sink, "E0335"), "{:#?}", sink.diagnostics());
}

/// Lowering under one file id, then rehoming, equals lowering under
/// the other.
#[test]
fn a_rehomed_package_equals_one_lowered_in_its_new_file() {
    use shiba_ast::rehome::{Move, Rehome};
    let source = r#"
use inner::Shape
use Option::None
use Option::Some

pub enum Option<T> {
    None
    Some(T)
}

mod inner {
    pub enum Shape {
        Dot
        Line(i32)
        Box {
            w: i32
            h: i32
        }
    }
}

pub trait Area {
    type Out
    fn area(&self) -> i32
}

pub struct Pair<'a, T, const N: usize> {
    first: &'a T
    rest: [T; N]
}

fn longer<'a, 'b, T>(x: &'a u8, y: &'b u8) -> &'a u8 where 'b: 'a, T: Copy {
    y
}

pub trait Copy {}

impl Area for Shape {
    type Out = i32
    fn area(&self) -> i32 {
        match self {
            Shape::Dot | Shape::Line(_) => 0
            Shape::Box { w, h } if *w > 0 => *w * *h
            Shape::Box { .. } => -1
        }
    }
}

fn pick<T>(items: &[T], f: fn(&T) -> bool) -> Option<&T> {
    for item in items {
        if f(item) {
            return Some(item)
        }
    }
    None
}

const LIMIT: i32 = 3 + 4

static mut COUNT: u32 = 0

extern "c" {
    fn abs(x: i32) -> i32
}

fn run(s: Shape) -> i32 {
    let add = fn(a: i32, b: i32) -> i32 { a + b }
    let mut total = 0
    'outer: while total < LIMIT {
        total = add(total, 1)
        if total > 5 {
            break 'outer
        }
    }
    if let Shape::Line(n) = s && n > 0 {
        total += n
    }
    let Some(_) = pick(&[1, 2, 3], fn(x: &i32) -> bool { *x > 1 }) else {
        return 0
    }
    let t = (total, [0u8; 4], 1..3)
    unsafe {
        COUNT += 1
        abs(t.0)
    }
}
"#;
    let lower = |file: FileId| {
        let mut sink = ErrorSink::new();
        let tokens = shiba_lexer::tokenize(file, source, &mut sink);
        let parsed = shiba_parser::parse_file(file, source, &tokens, &mut sink);
        let files = vec![(ModulePath::root(), parsed)];
        let (mut package, collected) = collect(PkgId(0), files.clone());
        sink.extend(collected.diagnostics().to_vec());
        sink.extend(
            resolve(&mut package, &files, &Roots::default())
                .diagnostics()
                .to_vec(),
        );
        assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
        package
    };
    let by = Move {
        from: FileId(0),
        to: FileId(7),
    };
    let mut moved = lower(by.from);
    let target = lower(by.to);
    assert_ne!(format!("{moved:?}"), format!("{target:?}"));
    let ids: Vec<DefId> = moved.iter_defs().map(|(id, _)| id).collect();
    for id in ids {
        moved.def_mut(id).rehome(by);
    }
    moved.items.values_mut().for_each(|item| item.rehome(by));
    moved.bodies.values_mut().for_each(|body| body.rehome(by));
    moved.imports.values_mut().for_each(|list| list.rehome(by));
    assert_eq!(format!("{moved:?}"), format!("{target:?}"));

    let (old, new) = (lower(by.from), target);
    let (old, new) = (types(&old), types(&new));
    for (id, _) in new.pkg().iter_defs() {
        let mut generics = old.generics_of(id).clone();
        generics.rehome(by);
        assert_eq!(
            format!("{generics:?}"),
            format!("{:?}", new.generics_of(id))
        );
    }
}

/// The error names both traits, by their modules if they have one name, and the call.
#[test]
fn an_ambiguous_method_call_names_its_traits() {
    let own = "trait T {\n    fn f(&self) -> i64\n}\n\nimpl T for i32 {\n    fn f(&self) -> i64 {\n        1\n    }\n}\n";
    let call = "fn main() {\n    let n = 1i32\n    n.f()\n}\n";
    let nested = own.replace("trait T", "pub trait T");
    let two = own.replace("T ", "U ").replace("&self", "&mut self");
    let sources = [
        (
            format!("mod m {{\n{nested}}}\n\nuse pkg::m::T as G\n\n{own}\n{call}"),
            "`f` is a method of both `pkg::m::T` and `pkg::T` for `i32`; name the trait, as in `G::f(&n)`",
        ),
        (
            format!("{}\n{two}\n{call}", own.replace("&self", "&mut self")),
            "`f` is a method of both `T` and `U` for `i32`; name the trait, as in `T::f(&mut n)`",
        ),
    ];
    for (source, wanted) in sources {
        let sink = check(&source, "main");
        let said = |one: &shiba_diag::Diagnostic| {
            shiba_diag::fill_source_marks(&one.message, &source, 0) == wanted
        };
        assert!(has_code(&sink, "E0714"), "{:#?}", sink.diagnostics());
        assert!(
            sink.diagnostics().iter().any(said),
            "{:#?}",
            sink.diagnostics()
        );
    }
}
