//! `SHIBA_LLVM_SPLIT=<n>` asks for exactly `n` partitions of any module, 0
//! for none; unset, only a large optimized program is split, into a count
//! that follows its size and never the host. The tests that write that
//! variable are one test, because a second one would race with it.

#![cfg(feature = "llvm")]

use object::{Object, ObjectSymbol};
use shiba_ast::File;
use shiba_diag::ErrorSink;
use shiba_hir::PkgId;
use shiba_resolve::{collect, resolve, ModulePath, Roots};
use shiba_span::FileId;
use shiba_typeck::GlobalCtxt;

use shiba_codegen_llvm::{codegen_package, Options};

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

/// How many objects `source` is written as.
fn object_count(source: &str) -> usize {
    objects_of(source, false).len()
}

/// The objects `source` is written as; `lto` internalizes its globals, as a
/// release build of a program does.
fn objects_of(source: &str, lto: bool) -> Vec<shiba_codegen_llvm::ObjectFile> {
    let files = vec![(ModulePath::root(), parse(source))];
    let (mut package, sink) = collect(PkgId(0), files.clone());
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    let mut sink = resolve(&mut package, &files, &Roots::default());
    let (ctxt, mut global) = GlobalCtxt::build(&package);
    sink.extend(global.take());
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let (instances, sink) = shiba_mono::collect_instances(&ctxt, &shiba_mono::roots(&ctxt));
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let options = Options {
        package: "app".to_string(),
        target: target_lexicon::Triple::host(),
        is_program: true,
        static_library: None,
        optimize: false,
        lto,
        sources: shiba_span::SourceMap::new(),
        kept_closures: rustc_hash::FxHashSet::default(),
        kept_statics: Vec::new(),
        calling_statics: Vec::new(),
        overflow_checks: true,
        target_cpu: None,
        unwinds: None,
        whole: false,
        cache: None,
        threads: 0,
        budget_percent: 0,
        gate: None,
    };
    let (objects, sink) = codegen_package(&ctxt, &instances, &options);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    objects
}

/// A program with `count` leaf functions, so a split has something to cut.
fn program(count: usize) -> String {
    let mut source = String::from("fn main() {\n    let total = 0");
    let mut index = 0;
    while index < count {
        source.push_str(&format!(" + f{index}()"));
        index += 1;
    }
    source.push_str("\n    let _ = total\n}\n");
    let mut index = 0;
    while index < count {
        source.push_str(&format!("fn f{index}() -> i64 {{\n    {index}\n}}\n"));
        index += 1;
    }
    source
}

/// Not a `#[test]`: it must not run while the environment test below has
/// `SHIBA_LLVM_SPLIT` set.
fn a_constant_global_is_defined_once() {
    // A partition that reads a constant keeps its bytes, as a weak
    // definition the linker folds into one; no two strong ones may meet.
    let mut source = String::from("static TABLE: [i64; 3] = [10, 20, 30]\n");
    source.push_str("fn main() {\n    let total = 0");
    let mut index = 0;
    while index < 260 {
        source.push_str(&format!(" + f{index}()"));
        index += 1;
    }
    source.push_str("\n    let _ = total\n}\n");
    source.push_str("fn f0() -> i64 {\n    TABLE[0]\n}\n");
    source.push_str("fn f1() -> i64 {\n    TABLE[2]\n}\n");
    let mut index = 2;
    while index < 260 {
        source.push_str(&format!("fn f{index}() -> i64 {{\n    {index}\n}}\n"));
        index += 1;
    }
    let objects = objects_of(source.as_str(), true);
    assert!(objects.len() > 1, "{} object(s)", objects.len());
    let mut definitions = 0;
    let mut strong = 0;
    for object in &objects {
        let file = object::File::parse(object.bytes.as_slice()).expect("a valid object file");
        for symbol in file.symbols() {
            if !symbol.is_definition() {
                continue;
            }
            if let Ok(name) = symbol.name() {
                if name.contains("TABLE") {
                    definitions += 1;
                    strong += usize::from(!symbol.is_weak());
                }
            }
        }
    }
    assert!(definitions >= 1, "TABLE is defined nowhere");
    assert!(
        strong == 0 || definitions == 1,
        "{strong} strong of {definitions} definitions of TABLE"
    );
}

#[test]
fn split_count_is_asked_for_not_measured() {
    std::env::remove_var("SHIBA_LLVM_SPLIT");
    assert_eq!(
        object_count(&program(260)),
        1,
        "an unoptimized module is never split unasked"
    );
    let small = program(6);
    std::env::set_var("SHIBA_LLVM_SPLIT", "4");
    assert_eq!(
        object_count(&small),
        4,
        "a forced count splits a small module"
    );
    std::env::set_var("SHIBA_LLVM_SPLIT", "8");
    a_constant_global_is_defined_once();
    std::env::set_var("SHIBA_LLVM_SPLIT", "0");
    assert_eq!(object_count(&program(260)), 1, "0 never splits");
    std::env::remove_var("SHIBA_LLVM_SPLIT");
}
