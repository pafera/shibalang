//! Codegen tests.

use object::{Object, ObjectSection, ObjectSymbol};
use shiba_ast::File;
use shiba_diag::ErrorSink;
use shiba_hir::{Package, PkgId};
use shiba_resolve::{collect, resolve, ModulePath, Roots};
use shiba_span::FileId;
use shiba_typeck::GlobalCtxt;

use crate::{codegen_package, ObjectFile, Options};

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

/// Build the type context of `source` and hand it to `f`.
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

/// Codegen `source` as a package called `app`.
fn codegen(source: &str, is_program: bool) -> ObjectFile {
    with_ctxt(source, |ctxt, _| {
        let (instances, sink) = shiba_mono::collect_instances(ctxt, &shiba_mono::roots(ctxt));
        assert!(
            sink.is_empty(),
            "unexpected mono errors: {:#?}",
            sink.diagnostics()
        );
        let mut options = Options::host("app");
        options.is_program = is_program;
        let (object, sink) = codegen_package(ctxt, &instances, &options);
        assert!(
            sink.is_empty(),
            "unexpected codegen errors: {:#?}",
            sink.diagnostics()
        );
        object.expect("an object file")
    })
}

/// The names of the symbols in an object file, without the underscore a
/// Mach-O file puts in front of every C symbol.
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

fn has(names: &[String], name: &str) -> bool {
    names.iter().any(|candidate| candidate == name)
}

fn has_prefix(names: &[String], prefix: &str) -> bool {
    names.iter().any(|candidate| candidate.starts_with(prefix))
}

#[test]
fn the_program_main_is_the_exported_entry_point() {
    let object = codegen("fn main() {}", true);
    assert_eq!(object.name, "app");
    let names = names(&object);
    assert!(has(&names, crate::ENTRY), "{names:#?}");
    assert!(!has(&names, "main"), "{names:#?}");
}

#[test]
fn a_library_keeps_the_mangled_main() {
    let names = names(&codegen("fn main() {}", false));
    assert!(!has(&names, "main"), "{names:#?}");
    assert!(
        names
            .iter()
            .any(|name| name.starts_with("_Sapp::") && name.contains("::main::")),
        "{names:#?}"
    );
}

#[test]
fn a_checked_binop_calls_the_panic_runtime() {
    let names = names(&codegen("fn main() { let x = 1 + 2 }", true));
    assert!(has(&names, "shiba_rt_panic_at"), "{names:#?}");
}

#[test]
fn a_string_literal_is_read_only_data() {
    let names = names(&codegen("fn main() { let s = \"hello\" }", true));
    assert!(has_prefix(&names, "_Sapp::{str}"), "{names:#?}");
}

#[test]
fn an_export_keeps_its_raw_name() {
    let source = "\
#[export(name = \"shiba_hello\")]
fn hello() {}

fn main() {
    hello()
}
";
    let names = names(&codegen(source, true));
    assert!(has(&names, "shiba_hello"), "{names:#?}");
}

#[test]
fn an_unsafe_no_mangle_fn_keeps_its_plain_name() {
    let source = "\
#[unsafe_no_mangle]
fn hello() {}

fn main() {
    hello()
}
";
    let names = names(&codegen(source, true));
    assert!(has(&names, "hello"), "{names:#?}");
}

#[test]
fn a_drop_impl_gets_glue() {
    let source = "\
trait Drop {
    fn drop(&mut self)
}

struct S {
    x: i32
}

impl Drop for S {
    fn drop(&mut self) {}
}

fn main() {
    let s = S { x: 1 }
}
";
    let names = names(&codegen(source, true));
    assert!(has_prefix(&names, "_Sapp::{drop glue}"), "{names:#?}");
}

#[test]
fn a_128_bit_signature_is_emitted() {
    let source = "fn main() {\n    let x = wide(1, 2)\n}\n\nfn wide(a: i128, b: u128) -> u128 {\n    (a & 7) as u128 / b\n}\n";
    with_ctxt(source, |ctxt, _| {
        let (instances, sink) = shiba_mono::collect_instances(ctxt, &shiba_mono::roots(ctxt));
        assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
        let (object, sink) = codegen_package(ctxt, &instances, &Options::host("app"));
        assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
        assert!(object.is_some());
    });
}

#[test]
fn a_resized_block_call_leaves_no_stale_detached_branch() {
    use cranelift_codegen::ir::types::I64;
    use cranelift_codegen::ir::{BlockArg, BlockCall, Function, InstructionData, Opcode};

    let mut func = Function::new();
    let (entry, next) = (func.dfg.make_block(), func.dfg.make_block());
    func.layout.append_block(entry);
    func.layout.append_block(next);
    let value = func.dfg.append_block_param(entry, I64);
    let call = BlockCall::new(next, [BlockArg::Value(value)], &mut func.dfg.value_lists);
    let jump = InstructionData::Jump {
        opcode: Opcode::Jump,
        destination: call,
    };
    // What the e-graph leaves: a detached branch sharing a live one's list.
    let _detached = func.dfg.make_inst(jump);
    let live = func.dfg.make_inst(jump);
    func.layout.append_inst(live, entry);

    crate::forward::blank_detached_branches(&mut func);
    let dfg = &mut func.dfg;
    for destination in
        dfg.insts[live].branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables)
    {
        destination.extend(
            std::iter::repeat_n(BlockArg::Value(value), 16),
            &mut dfg.value_lists,
        );
    }
    func.dfg.resolve_all_aliases();
}

/// A vtable is read as pointers, so its atom is pointer-aligned
/// (`ld` warned of 1-byte atoms).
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
    let object = codegen(source, true);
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
