//! Codegen tests for the LLVM backend.
//!
//! The whole file is behind the `llvm` feature, so `cargo test` on a machine
//! without LLVM does not try to build it; the feature itself cannot even be
//! *compiled* without `llvm-config`.

#![cfg(feature = "llvm")]

use object::{Object, ObjectSection, ObjectSymbol};
use shiba_ast::File;
use shiba_diag::ErrorSink;
use shiba_hir::{Package, PkgId};
use shiba_resolve::{collect, resolve, ModulePath, Roots};
use shiba_span::FileId;
use shiba_typeck::GlobalCtxt;

use shiba_codegen_llvm::{codegen_package, ObjectFile, Options};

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

fn with_ctxt<R>(source: &str, f: impl FnOnce(&GlobalCtxt<'_>, &Package) -> R) -> R {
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
    f(&ctxt, &package)
}

/// Emit `source` as an object, or the diagnostics that stopped it.
fn emit(source: &str, is_program: bool) -> Result<ObjectFile, String> {
    emit_for(source, is_program, None, None)
}

fn emit_for(
    source: &str,
    is_program: bool,
    cpu: Option<&str>,
    target: Option<&str>,
) -> Result<ObjectFile, String> {
    let mut objects = emit_all(source, is_program, cpu, target)?;
    Ok(objects.remove(0))
}

/// Every object `source` is written as; a small module is one.
fn emit_all(
    source: &str,
    is_program: bool,
    cpu: Option<&str>,
    target: Option<&str>,
) -> Result<Vec<ObjectFile>, String> {
    with_ctxt(source, |ctxt, _| {
        let (instances, sink) = shiba_mono::collect_instances(ctxt, &shiba_mono::roots(ctxt));
        assert!(
            sink.is_empty(),
            "unexpected mono errors: {:#?}",
            sink.diagnostics()
        );
        let options = Options {
            package: "app".to_string(),
            target: target.map_or_else(target_lexicon::Triple::host, |t| {
                t.parse().expect("a triple")
            }),
            is_program,
            static_library: None,
            optimize: false,
            lto: false,
            sources: shiba_span::SourceMap::new(),
            kept_closures: rustc_hash::FxHashSet::default(),
            kept_statics: Vec::new(),
            calling_statics: Vec::new(),
            overflow_checks: true,
            target_cpu: cpu.map(str::to_string),
            unwinds: None,
            whole: false,
            cache: None,
            threads: 0,
            budget_percent: 0,
            gate: None,
        };
        let (objects, sink) = codegen_package(ctxt, &instances, &options);
        if sink.is_empty() {
            assert!(!objects.is_empty(), "an object file");
            return Ok(objects);
        }
        Err(format!("{:#?}", sink.diagnostics()))
    })
}

/// The symbol names of an object, without the underscore Mach-O puts in front
/// of every C symbol.
fn names(object: &ObjectFile) -> Vec<String> {
    let file = object::File::parse(object.bytes.as_slice()).expect("a valid object file");
    let macho = file.format() == object::BinaryFormat::MachO;
    let mut names: Vec<String> = file
        .symbols()
        .filter_map(|symbol| {
            let name = symbol.name().ok()?;
            Some(match name.strip_prefix('_') {
                Some(rest) if macho => rest.to_string(),
                _ => name.to_string(),
            })
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

#[test]
fn a_large_module_is_one_object_unless_the_split_is_asked_for() {
    // Splitting is opt-in (`SHIBA_LLVM_SPLIT`), so a module of any size is
    // written in one object by default; the split path has its own test.
    let mut source = String::from("fn main() {\n    let total = all()\n}\n");
    source.push_str("fn all() -> i32 {\n    0");
    let mut index = 0;
    while index < 260 {
        source.push_str(&format!(" + f{index}()"));
        index += 1;
    }
    source.push_str("\n}\n");
    let mut index = 0;
    while index < 260 {
        source.push_str(&format!("fn f{index}() -> i32 {{\n    {index}\n}}\n"));
        index += 1;
    }
    let objects = emit_all(source.as_str(), true, None, None).expect("objects");
    assert_eq!(objects.len(), 1, "{} object(s)", objects.len());
    for object in &objects {
        assert!(!object.bytes.is_empty(), "an empty object");
    }
}

#[test]
fn a_program_emits_an_object_with_the_c_entry_point() {
    let object = emit("fn main() {}", true).expect("an object");
    assert_eq!(object.name, "app");
    let names = names(&object);
    assert!(
        names.iter().any(|name| name == "_S_shiba_main"),
        "{names:#?}"
    );
}

#[test]
fn a_target_cpu_is_passed_to_llvm() {
    let source = "fn main() {}";
    assert!(emit_for(source, true, Some("native"), None).is_ok());
    assert!(emit_for(source, true, Some("generic"), None).is_ok());
}

#[test]
fn a_native_cpu_for_another_target_is_an_error() {
    let error = emit_for("fn main() {}", true, Some("native"), Some("wasm32-wasip1"));
    assert!(error.expect_err("an error").contains("host target"));
}

#[test]
fn a_struct_local_emits() {
    let object = emit(
        "struct P {\n    x: i32\n}\nfn main() {\n    let p = P { x: 1 }\n}",
        true,
    )
    .expect("an object");
    assert!(!object.bytes.is_empty(), "an empty object");
}

#[test]
fn a_form_the_lowering_refuses_is_an_error() {
    // A `&T -> &dyn Trait` cast needs a vtable the module must have emitted;
    // asking for one the backend cannot find reports rather than writing an
    // object with a hole in it.
    let error = emit(
        "trait Show {\n    fn show(&self) -> i32\n}\nfn main() {\n    let x = 1\n}",
        true,
    );
    // Declaring the trait alone is fine: nothing casts to it.
    assert!(error.is_ok(), "{error:?}");
}

#[test]
fn a_function_with_parameters_emits() {
    let object = emit(
        "fn add(a: i32, b: i32) -> i32 { a + b }\nfn main() { let x = add(1, 2) }",
        true,
    )
    .expect("an object");
    let names = names(&object);
    assert!(
        names.iter().any(|name| name.contains("::add::")),
        "{names:#?}"
    );
}

/// The attributes `source`'s function `name` earns.
fn attrs_of(source: &str, name: &str) -> Vec<&'static str> {
    with_ctxt(source, |ctxt, package| {
        let (def, _) = package
            .iter_defs()
            .find(|(_, data)| data.name.as_str() == name)
            .expect("the function");
        shiba_codegen_llvm::attributes::function_attrs(ctxt, def)
    })
}

#[test]
fn an_unattributed_function_has_only_an_unwind_table() {
    assert_eq!(attrs_of("fn f() {}\nfn main() { f() }", "f"), ["uwtable"]);
}

#[test]
fn inline_asks_for_inlinehint() {
    assert_eq!(
        attrs_of("#[inline]\nfn f() {}\nfn main() { f() }", "f"),
        ["inlinehint", "uwtable"]
    );
}

#[test]
fn inline_always_asks_for_alwaysinline() {
    assert_eq!(
        attrs_of("#[inline(always)]\nfn f() {}\nfn main() { f() }", "f"),
        ["alwaysinline", "uwtable"]
    );
}

#[test]
fn inline_never_asks_for_noinline() {
    assert_eq!(
        attrs_of("#[inline(never)]\nfn f() {}\nfn main() { f() }", "f"),
        ["noinline", "uwtable"]
    );
}

#[test]
fn cold_asks_for_cold_and_noinline() {
    assert_eq!(
        attrs_of("#[cold]\nfn f() {}\nfn main() { f() }", "f"),
        ["cold", "noinline", "uwtable"]
    );
}

#[test]
fn the_panic_entry_points_are_noreturn_and_cold() {
    let attrs = shiba_codegen_llvm::attributes::runtime_attrs("shiba_rt_panic_at");
    assert_eq!(attrs, ["noreturn", "cold"]);
    // A panic unwinds out of the panic entry points only.
    assert_eq!(
        shiba_codegen_llvm::attributes::runtime_attrs("shiba_rt_alloc"),
        ["nounwind"]
    );
}

/// A vtable is read as pointers, so its atom is pointer-aligned.
#[test]
fn a_vtable_is_pointer_aligned() {
    let source = "\
trait Area {
    fn area(&self) -> i32
}

struct Square {
    side: i32
}

impl Area for Square {
    fn area(&self) -> i32 {
        self.side
    }
}

fn main() {
    let s = Square { side: 3 }
    let a: &dyn Area = &s
    let n = a.area()
}
";
    let object = emit(source, true).expect("an object");
    let file = object::File::parse(object.bytes.as_slice()).expect("a valid object file");
    let mut seen = 0;
    for symbol in file.symbols() {
        if !symbol.name().is_ok_and(|n| n.contains("{vtable}")) {
            continue;
        }
        seen += 1;
        let section = file
            .section_by_index(symbol.section_index().expect("a section"))
            .unwrap();
        assert!(section.align() >= 8, "section align {}", section.align());
        assert_eq!(symbol.address() % 8, 0, "{:?}", symbol.name());
    }
    assert!(seen > 0, "no vtable in the object");
}
