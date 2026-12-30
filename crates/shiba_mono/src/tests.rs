//! Layout, instance collection and mangling tests.

use shiba_ast::{File, Mutability, Symbol};
use shiba_diag::ErrorSink;
use shiba_hir::{DefId, DefKind, Package, PkgId};
use shiba_resolve::{collect, resolve, ModulePath, Roots};
use shiba_span::FileId;
use shiba_typeck::GlobalCtxt;
use shiba_types::{GenericArg, IntTy, Region, Substs, TyKind, UintTy};

use crate::{collect_instances, layout_of, roots, symbol, Abi, Instance, Variants};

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
    with_ctxt_at(source, 8, f)
}

/// [`with_ctxt`] for a target whose pointers are `pointer_size` bytes.
fn with_ctxt_at<R>(
    source: &str,
    pointer_size: u64,
    f: impl FnOnce(&GlobalCtxt<'_>, &Package) -> R,
) -> R {
    let files = vec![(ModulePath::root(), parse(source))];
    let (mut package, sink) = collect(PkgId(0), files.clone());
    assert!(
        !sink.has_errors(),
        "unexpected collect errors: {:#?}",
        sink.diagnostics()
    );
    let mut sink = resolve(&mut package, &files, &Roots::default());
    let (ctxt, mut global) = GlobalCtxt::build_for(&package, pointer_size);
    sink.extend(global.take());
    assert!(
        sink.is_empty(),
        "unexpected errors: {:#?}",
        sink.diagnostics()
    );
    f(&ctxt, &package)
}

fn find(package: &Package, name: &str) -> DefId {
    let root = package
        .iter_defs()
        .find(|(_, data)| data.kind == DefKind::Mod && data.parent.is_none())
        .map(|(id, _)| id)
        .expect("a root module");
    package
        .child_named(root, Symbol::intern(name), true)
        .or_else(|| package.child_named(root, Symbol::intern(name), false))
        .unwrap_or_else(|| panic!("`{name}` is declared"))
}

#[test]
fn a_struct_sorts_its_fields_by_alignment() {
    let source = "\
struct S {
    a: u8
    b: u64
    c: u8
}
";
    with_ctxt(source, |ctxt, package| {
        let ty = ctxt.type_of(find(package, "S")).expect("a type");
        let layout = layout_of(ctxt, ty);
        assert_eq!(layout.size, 16, "{layout:#?}");
        assert_eq!(layout.align, 8);
        // `b` comes first, then the two bytes, so the three fields fit in 16.
        assert_eq!(layout.fields, [8, 0, 9], "{layout:#?}");
        assert_eq!(layout.abi, Abi::Aggregate);
    });
}

#[test]
fn a_wasm32_ctxt_has_four_byte_pointers() {
    with_ctxt_at("fn main() {}\n", 4, |ctxt, _| {
        let tcx = ctxt.tcx();
        let str_ref = tcx.intern(TyKind::Ref(Region::Erased, Mutability::Not, tcx.str()));
        let layout = layout_of(ctxt, str_ref);
        assert_eq!((layout.size, layout.align), (8, 4), "{layout:#?}");
        assert_eq!(layout.abi, Abi::ScalarPair);
        let usize_layout = layout_of(ctxt, tcx.uint(UintTy::Usize));
        assert_eq!((usize_layout.size, usize_layout.align), (4, 4));
    });
}

#[test]
fn an_option_of_a_reference_uses_the_null_niche() {
    let source = "\
enum Option<T> {
    None
    Some(T)
}
";
    with_ctxt(source, |ctxt, package| {
        let tcx = ctxt.tcx();
        let option = find(package, "Option");
        let int = tcx.int(IntTy::I32);
        let reference = tcx.intern(TyKind::Ref(Region::Erased, Mutability::Not, int));
        let ty = tcx.intern(TyKind::Adt(
            option,
            Substs::new(vec![GenericArg::Ty(reference)]),
        ));
        let layout = layout_of(ctxt, ty);
        assert_eq!(layout.size, 8, "{layout:#?}");
        assert_eq!(layout.align, 8);
        assert!(
            matches!(layout.variants, Variants::NullNiche { some_variant: 1 }),
            "{layout:#?}"
        );
    });
}

#[test]
fn a_c_enum_tags_with_an_int() {
    let source = "\
#[repr(c)]
enum E {
    A
    B
    C
}
";
    with_ctxt(source, |ctxt, package| {
        let ty = ctxt.type_of(find(package, "E")).expect("a type");
        let layout = layout_of(ctxt, ty);
        let Variants::Tagged { tag_ty, .. } = layout.variants else {
            panic!("{layout:#?}");
        };
        assert!(
            matches!(ctxt.tcx().kind(tag_ty), TyKind::Int(IntTy::I32)),
            "{layout:#?}"
        );
        assert_eq!(layout.size, 4, "{layout:#?}");
    });
}

#[test]
fn a_c_struct_keeps_its_order_in_either_spelling() {
    for name in ["c", "C"] {
        let source = format!("#[repr({name})]\nstruct S {{\n    a: i32\n    b: u64\n}}\n");
        with_ctxt(&source, |ctxt, package| {
            let ty = ctxt.type_of(find(package, "S")).expect("a type");
            let layout = layout_of(ctxt, ty);
            assert_eq!(layout.fields, [0, 8], "{name}: {layout:#?}");
        });
    }
}

#[test]
fn a_plain_enum_tags_with_the_smallest_int() {
    let source = "\
enum E {
    A
    B
}
";
    with_ctxt(source, |ctxt, package| {
        let ty = ctxt.type_of(find(package, "E")).expect("a type");
        let layout = layout_of(ctxt, ty);
        let Variants::Tagged { tag_ty, .. } = layout.variants else {
            panic!("{layout:#?}");
        };
        assert!(
            matches!(
                ctxt.tcx().kind(tag_ty),
                TyKind::Uint(shiba_types::UintTy::U8)
            ),
            "{layout:#?}"
        );
        assert_eq!(layout.size, 1, "{layout:#?}");
    });
}

#[test]
fn a_packed_struct_has_no_padding() {
    let source = "\
#[repr(packed)]
struct P {
    a: u8
    b: u32
}
";
    with_ctxt(source, |ctxt, package| {
        let ty = ctxt.type_of(find(package, "P")).expect("a type");
        let layout = layout_of(ctxt, ty);
        assert_eq!(layout.size, 5, "{layout:#?}");
        assert_eq!(layout.align, 1);
        assert_eq!(layout.fields, [0, 1], "{layout:#?}");
    });
}

#[test]
fn a_transparent_struct_takes_its_field_layout() {
    let source = "\
#[repr(transparent)]
struct Handle {
    raw: u64
}
";
    with_ctxt(source, |ctxt, package| {
        let ty = ctxt.type_of(find(package, "Handle")).expect("a type");
        let layout = layout_of(ctxt, ty);
        assert_eq!(layout.size, 8, "{layout:#?}");
        assert_eq!(layout.align, 8);
    });
}

#[test]
fn a_generic_function_has_one_instance_per_argument_set() {
    let source = "\
fn id<T>(x: T) -> T {
    x
}

fn main() {
    let a: i32 = id(1)
    let b: bool = id(true)
    let c: i32 = id(2)
}
";
    with_ctxt(source, |ctxt, _| {
        let (instances, sink) = collect_instances(ctxt, &roots(ctxt));
        assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
        let bodies: Vec<String> = instances
            .iter()
            .filter_map(|instance| match instance {
                Instance::Fn { def, substs, .. } => Some(format!(
                    "{}[{}]",
                    ctxt.pkg().def(*def).name.as_str(),
                    substs
                        .tys()
                        .map(|ty| ty.display(ctxt.tcx()).to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                )),
                _ => None,
            })
            .collect();
        assert_eq!(bodies.len(), 3, "{bodies:#?}");
        assert!(bodies.contains(&"main[]".to_string()), "{bodies:#?}");
        assert!(bodies.contains(&"id[i32]".to_string()), "{bodies:#?}");
        assert!(bodies.contains(&"id[bool]".to_string()), "{bodies:#?}");
    });
}

#[test]
fn a_dropped_type_gets_one_drop_glue_instance() {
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
    with_ctxt(source, |ctxt, _| {
        let (instances, sink) = collect_instances(ctxt, &roots(ctxt));
        assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
        let glue: Vec<String> = instances
            .iter()
            .filter_map(|instance| match instance {
                Instance::DropGlue(ty) => Some(ty.display(ctxt.tcx()).to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(glue, ["S"], "{glue:#?}");
    });
}

#[test]
fn a_mangled_name_is_stable_and_depends_on_the_arguments() {
    let source = "\
fn id<T>(x: T) -> T {
    x
}

fn other<T>(x: T) -> T {
    x
}
";
    with_ctxt(source, |ctxt, package| {
        let tcx = ctxt.tcx();
        let id = find(package, "id");
        let identity = ctxt.generics_of(id).identity(tcx);
        let first = symbol(ctxt, "pkg", id, &identity);
        let second = symbol(ctxt, "pkg", id, &identity);
        assert_eq!(first, second);
        assert!(first.starts_with("_Spkg::"), "{first}");
        assert!(first.contains("id"), "{first}");
        let int = tcx.int(IntTy::I32);
        let float = tcx.float(shiba_types::FloatTy::F64);
        let ints = symbol(ctxt, "pkg", id, &Substs::new(vec![GenericArg::Ty(int)]));
        let floats = symbol(ctxt, "pkg", id, &Substs::new(vec![GenericArg::Ty(float)]));
        assert_ne!(ints, floats);
        assert_ne!(ints, first);
        let other = find(package, "other");
        assert_ne!(symbol(ctxt, "pkg", other, &identity), first);
    });
}

#[test]
fn a_type_parameter_has_no_layout_of_its_own() {
    let source = "\
fn id<T>(x: T) -> T {
    x
}
";
    with_ctxt(source, |ctxt, package| {
        let tcx = ctxt.tcx();
        let id = find(package, "id");
        let param = ctxt
            .generics_of(id)
            .identity(tcx)
            .ty(0)
            .expect("one parameter");
        assert_eq!(layout_of(ctxt, param).abi, Abi::Zst);
    });
}

#[test]
fn an_unsized_local_is_an_error() {
    let source = r"
fn main(s: str) {}
";
    with_ctxt(source, |ctxt, _| {
        let (_, sink) = collect_instances(ctxt, &roots(ctxt));
        let codes: Vec<&str> = sink
            .diagnostics()
            .iter()
            .map(|diag| diag.code.as_str())
            .collect();
        assert!(codes.contains(&"E0726"), "{codes:#?}");
    });
}

#[test]
fn polymorphic_recursion_stops_at_the_instantiation_limit() {
    let source = r"
struct Wrap<T>(T)

fn f<T>(x: T) {
    f(Wrap(x))
}

fn g<T>(x: T) {
    g(x)
}

fn main() {
    g(1)
    f(1)
}
";
    with_ctxt(source, |ctxt, _| {
        let (instances, sink) = collect_instances(ctxt, &roots(ctxt));
        let errors: Vec<_> = sink
            .diagnostics()
            .iter()
            .filter(|diag| diag.code.as_str() == "E0758")
            .collect();
        assert_eq!(errors.len(), 1, "{:#?}", sink.diagnostics());
        assert!(errors[0].message.contains("`f`"), "{}", errors[0].message);
        // The call `f(Wrap(x))`, not the function or the program's end.
        let span = errors[0].primary_span();
        assert_eq!(&source[span.lo as usize..span.hi as usize], "f(Wrap(x))");
        // `g::<i32>` calls itself at its own type: one instance, no error.
        assert!(instances.len() < 300, "{}", instances.len());
    });
}

#[test]
fn a_type_that_doubles_each_call_stops_at_the_type_length_limit() {
    let source = r"
fn f<T>(x: T) {
    f((x, x))
}

fn main() {
    f(1)
}
";
    with_ctxt(source, |ctxt, _| {
        let (_, sink) = collect_instances(ctxt, &roots(ctxt));
        let errors: Vec<_> = sink
            .diagnostics()
            .iter()
            .filter(|diag| diag.code.as_str() == "E0758")
            .collect();
        assert_eq!(errors.len(), 1, "{:#?}", sink.diagnostics());
        assert!(
            errors[0].message.contains("type-length limit"),
            "{}",
            errors[0].message
        );
    });
}

#[test]
fn two_impls_of_one_method_have_different_symbols() {
    let source = "\
trait A {
    fn fmt(&self)
}

trait B {
    fn fmt(&self)
}

struct P {
    n: i32
}

impl A for P {
    fn fmt(&self) {
    }
}

impl B for P {
    fn fmt(&self) {
    }
}
";
    with_ctxt(source, |ctxt, _| {
        let mut symbols: Vec<String> = ctxt
            .pkg()
            .iter_defs()
            .filter(|(_, data)| data.kind == DefKind::AssocFn && data.name.as_str() == "fmt")
            .map(|(id, _)| symbol(ctxt, "pkg", id, &Substs::new(Vec::new())))
            .collect();
        let count = symbols.len();
        symbols.sort();
        symbols.dedup();
        assert_eq!(symbols.len(), count, "{symbols:#?}");
        assert!(count >= 2, "{symbols:#?}");
    });
}

#[test]
fn layouts_are_cached_per_type_across_threads() {
    let source = "\
struct S {
    a: u8
    b: u64
}

struct Big {
    a: [S; 4000000000]
}
";
    with_ctxt(source, |ctxt, package| {
        let ty = ctxt.type_of(find(package, "S")).expect("a type");
        let first = ctxt.memo(ty, || layout_of(ctxt, ty));
        let again = ctxt.memo(ty, || unreachable!("cached"));
        assert!(std::sync::Arc::ptr_eq(&first, &again));
        let sizes: Vec<u64> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| layout_of(ctxt, ty).size))
                .collect();
            workers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        assert_eq!(sizes, [16; 8]);
        // A huge array keeps no per-element table.
        let big = ctxt.type_of(find(package, "Big")).expect("a type");
        let layout = layout_of(ctxt, big);
        assert_eq!(layout.size, 64_000_000_000);
        assert!(layout.fields.len() < 2);
    });
}

/// Per function of `source` (by name), whether a panic may unwind
/// out of it, with `overflow_checks` as the profile says.
fn unwind_verdicts(source: &str, overflow_checks: bool) -> Vec<(String, bool)> {
    with_ctxt(source, |ctxt, _| {
        let (instances, sink) = collect_instances(ctxt, &roots(ctxt));
        assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
        let symbols: Vec<String> = instances.iter().map(|i| i.symbol(ctxt, "t")).collect();
        let unwinds = crate::may_unwind(ctxt, "t", &instances, &symbols, overflow_checks, None);
        let mut verdicts: Vec<(String, bool)> = instances
            .iter()
            .zip(&symbols)
            .filter_map(|(instance, symbol)| {
                let def = instance.def()?;
                Some((crate::path(ctxt, def), unwinds.may(symbol)))
            })
            .collect();
        verdicts.sort();
        verdicts
    })
}

fn may(verdicts: &[(String, bool)], name: &str) -> bool {
    verdicts
        .iter()
        .find(|(path, _)| path.ends_with(&format!("::{name}")) || path == name)
        .unwrap_or_else(|| panic!("`{name}` in {verdicts:?}"))
        .1
}

#[test]
fn unwind_a_leaf_cannot_unwind_and_a_bounds_check_can() {
    let source = "\
fn leaf(x: i32) -> i32 { x }
fn index(a: [i32; 3], i: usize) -> i32 { a[i] }
fn calls_leaf() -> i32 { leaf(1) }
fn calls_index() -> i32 { index([1, 2, 3], 1) }
fn main() { calls_leaf(); calls_index(); return }
";
    let v = unwind_verdicts(source, true);
    assert!(!may(&v, "leaf") && !may(&v, "calls_leaf"), "{v:?}");
    assert!(may(&v, "index") && may(&v, "calls_index"), "{v:?}");
}

#[test]
fn unwind_overflow_checks_make_the_panic_set_profile_dependent() {
    let source = "\
fn add(x: u8) -> u8 { x + 1 }
fn div(x: u8, y: u8) -> u8 { x / y }
fn main() { add(1); div(4, 2); return }
";
    let on = unwind_verdicts(source, true);
    let off = unwind_verdicts(source, false);
    assert!(may(&on, "add"), "{on:?}");
    assert!(!may(&off, "add"), "{off:?}");
    // Division by zero panics whatever the profile.
    assert!(may(&on, "div") && may(&off, "div"), "{off:?}");
}

#[test]
fn unwind_a_cycle_unwinds_only_when_something_in_it_panics() {
    let source = "\
fn even(n: u32) -> bool {
    if n == 0 { return true }
    odd(n - 1)
}
fn odd(n: u32) -> bool {
    if n == 0 { return false }
    even(n - 1)
}
fn ping(n: u32) -> u32 {
    if n == 0 { return 0 }
    pong(n)
}
fn pong(n: u32) -> u32 { ping(0) }
fn main() { even(3); ping(1); return }
";
    let v = unwind_verdicts(source, true);
    assert!(may(&v, "even") && may(&v, "odd"), "{v:?}");
    assert!(!may(&v, "ping") && !may(&v, "pong"), "{v:?}");
    let off = unwind_verdicts(source, false);
    assert!(!may(&off, "even") && !may(&off, "odd"), "{off:?}");
}

#[test]
fn unwind_a_call_through_a_pointer_or_a_generic_instance_is_followed() {
    let source = "\
trait Step { fn step(self) -> u8 }
struct Quiet {}
struct Loud {}
impl Step for Quiet { fn step(self) -> u8 { 0 } }
impl Step for Loud { fn step(self) -> u8 { let a = [1u8]; let i = 3usize; a[i] } }
fn run<T: Step>(t: T) -> u8 { t.step() }
fn quiet() -> u8 { 0 }
fn through(f: fn() -> u8) -> u8 { f() }
fn main() { run(Quiet {}); run(Loud {}); through(quiet); return }
";
    let v = unwind_verdicts(source, true);
    // One generic body, two verdicts: `run::<Quiet>` cannot, `run::<Loud>` can.
    let runs: Vec<bool> = v
        .iter()
        .filter(|(path, _)| path.ends_with("::run"))
        .map(|(_, may)| *may)
        .collect();
    assert_eq!(runs.len(), 2, "{v:?}");
    assert!(runs.contains(&true) && runs.contains(&false), "{v:?}");
    // A function pointer may point at anything.
    assert!(may(&v, "through"), "{v:?}");
    assert!(!may(&v, "quiet"), "{v:?}");
}

#[test]
fn unwind_a_user_extern_c_function_never_unwinds_out() {
    let source = "\
extern \"c\" fn callback(x: u8) -> u8 { let a = [1u8]; a[x as usize] }
fn caller() -> u8 { callback(2) }
fn main() { caller(); return }
";
    let v = unwind_verdicts(source, true);
    // A panic leaving it aborts in its own landing pad.
    assert!(!may(&v, "callback") && !may(&v, "caller"), "{v:?}");
}

/// An owned map moves a body with one instance into it; the instances
/// must be the shared map's, including a method of an impl generic only over
/// a lifetime, which is reached at no arguments and at `'_`.
#[test]
fn an_owned_map_collects_what_a_shared_one_does() {
    let source = "\
struct Words<'a> {
    s: &'a str
}

impl<'a> Words<'a> {
    fn get(&self) -> &'a str { self.s }
}

trait Shape {
    fn area(&self) -> i64
    fn twice(&self) -> i64 { self.area() * 2 }
}

struct Sq {
    a: i64
}

impl Shape for Sq {
    fn area(&self) -> i64 { self.a * self.a }
}

impl<'a> Shape for Words<'a> {
    fn area(&self) -> i64 { 1 }
}

fn via<T: Shape>(t: &T) -> i64 { t.area() }

fn id<T>(x: T) -> T { x }

fn plain(n: i64) -> i64 {
    let add = fn(a: i64) -> i64 { a + n }
    add(1)
}

fn main() {
    let w = Words { s: \"hi\" }
    let a = w.get()
    let c = id(1usize)
    let d = w.area() + via(&w) + w.twice()
    let b = Sq { a: 2 }.twice() + plain(3) + id(4)
}
";
    with_ctxt(source, |ctxt, package| {
        let mut map = rustc_hash::FxHashMap::default();
        for (def, data) in package.iter_defs() {
            if !matches!(data.kind, DefKind::Fn | DefKind::AssocFn)
                || !package.bodies.contains_key(&def)
            {
                continue;
            }
            let (results, sink) = shiba_typeck::typeck_body(ctxt, def);
            assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
            let lowered = shiba_sir::lower_body(ctxt, def, &results).expect("a body");
            map.insert(def, lowered.body);
            map.extend(lowered.closures);
        }
        let kept = rustc_hash::FxHashSet::default();
        let (shared, sink) = crate::collect_instances_keeping(ctxt, &roots(ctxt), &map, &kept);
        assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
        let (owned, sink) = crate::collect_instances_keeping(ctxt, &roots(ctxt), map, &kept);
        assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
        assert!(shared.len() > 5, "{shared:#?}");
        assert_eq!(format!("{shared:?}"), format!("{owned:?}"));
    });
}

/// A size at the target's bound, or past `u64`, is too big; the type
/// named is the innermost.
#[test]
fn a_size_at_the_bound_is_too_big() {
    let too_big = |source: &str, pointer_size, names: &[&'static str]| {
        with_ctxt_at(source, pointer_size, |ctxt, package| {
            let mut found = Vec::new();
            for &name in names {
                let ty = ctxt.type_of(find(package, name)).expect("a type");
                let part = crate::layout::too_big(ctxt, ty);
                assert_eq!(part.is_some(), layout_of(ctxt, ty).is_too_big(), "{name}");
                if let Some(part) = part {
                    assert_eq!(part == ty, name == "Sum", "{name}");
                    found.push(name);
                }
            }
            found
        })
    };
    let wide = "\
struct Under { a: [u8; 2305843009213693951] }
struct At { a: [u8; 2305843009213693952] }
struct Wraps { a: [u64; 2305843009213693952] }
struct Sum { a: [u8; 2305843009213693951], b: u8 }
struct None { a: [[u8; 2305843009213693952]; 0] }
struct Zst { a: [(); 18446744073709551615] }
struct Behind { a: &'static At }
";
    let names = ["Under", "At", "Wraps", "Sum", "None", "Zst", "Behind"];
    assert_eq!(too_big(wide, 8, &names), ["At", "Wraps", "Sum", "None"]);
    // The items' own lengths are the target's too: the cast wraps at 32 bits.
    let narrow = "\
struct Under { a: [u8; 2147483647] }
struct At { a: [u8; 2147483648] }
struct Wraps { a: [u64; 2147483648] }
struct Sum { a: [u8; 2147483647], b: u8 }
struct Cast { a: [u8; 4294967299u64 as usize] }
struct Zst { a: [(); 4294967295] }
";
    let names = ["Under", "At", "Wraps", "Sum", "Cast", "Zst"];
    assert_eq!(too_big(narrow, 4, &names), ["At", "Wraps", "Sum"]);
}

/// The groups of equal copies in `source`, each copy as `f<A>`, one whose address is taken
/// with a `*`.
fn equal(source: &str) -> Vec<Vec<String>> {
    with_ctxt(source, |ctxt, _| {
        // With the drops in the bodies, as the driver gives them.
        let mut bodies = rustc_hash::FxHashMap::default();
        for &def in ctxt.pkg().bodies.keys() {
            if ctxt.pkg().def(def).kind == DefKind::AssocConst {
                continue;
            }
            let (results, _) = shiba_typeck::typeck_body(ctxt, def);
            if let Some(lowered) = shiba_sir::lower_body(ctxt, def, &results) {
                let (moves, _) = shiba_borrowck::check_body(ctxt, &lowered.body);
                let body = shiba_borrowck::elaborate(ctxt, &lowered.body, &moves);
                bodies.insert(def, body);
            }
        }
        let (instances, sink) = crate::collect_instances_with(ctxt, &roots(ctxt), &bodies);
        assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
        let symbols: Vec<String> = (instances.iter())
            .map(|instance| instance.symbol(ctxt, "pkg"))
            .collect();
        let copies = crate::equal_copies(ctxt, "pkg", &instances, &symbols);
        let mut groups: Vec<Vec<String>> = (copies.groups.iter())
            .map(|group| {
                let name = |copy: &crate::EqualCopy| {
                    let star = if copy.addressed { "*" } else { "" };
                    format!(
                        "{}{star}",
                        copy.name.rsplit("::").next().unwrap_or_default()
                    )
                };
                let mut names: Vec<String> = group.iter().map(name).collect();
                names.sort();
                names
            })
            .collect();
        groups.sort();
        groups
    })
}

const TWINS: &str = "\
struct A { x: i64, y: i32 }
struct B { p: i64, q: i32 }
struct Float { x: f64, y: i32 }
fn a() -> A { A { x: 1, y: 2 } }
fn b() -> B { B { p: 1, q: 2 } }
fn float() -> Float { Float { x: 1.0, y: 2 } }
";

fn twins(rest: &str) -> Vec<Vec<String>> {
    equal(&format!("{TWINS}{rest}"))
}

#[test]
fn copies_for_types_of_one_layout_are_equal() {
    let found = twins(
        "fn keep<T>(x: T) -> T { x }
fn even<T>(x: T, n: i32) -> T { if n == 0 { x } else { odd(x, n - 1) } }
fn odd<T>(x: T, n: i32) -> T { if n == 0 { x } else { even(x, n - 1) } }
fn main() {
    let one = keep(a())
    let two = keep(b())
    let three = keep(float())
    let four: i32 = keep(1)
    let five: u32 = keep(1)
    let six: f32 = keep(1.0)
    let seven = even(a(), 3)
    let eight = even(b(), 3)
}
",
    );
    assert_eq!(
        found,
        [
            ["even<A>", "even<B>"],
            ["keep<A>", "keep<B>"],
            ["keep<i32>", "keep<u32>"],
            ["odd<A>", "odd<B>"],
        ]
    );
}

#[test]
fn copies_that_do_other_things_are_not_equal() {
    let found = twins(
        "trait Drop { fn drop(&mut self) }
struct First { x: i64, y: i32 }
struct Second { x: i64, y: i32 }
impl Drop for First { fn drop(&mut self) {} }
impl Drop for Second { fn drop(&mut self) {} }
trait Num { const N: i32
    fn num(&self) -> i32 }
impl Num for A { const N: i32 = 1
    fn num(&self) -> i32 { 1 } }
impl Num for B { const N: i32 = 2
    fn num(&self) -> i32 { 2 } }
enum Opt<T> { None, Some(T) }
fn eat<T>(x: T) {}
fn call<T>(x: &T) -> i32 where T: Num { x.num() }
fn constant<T>(x: &T) -> i32 where T: Num { T::N }
fn wrap<T>(x: T) -> Opt<T> { Opt::Some(x) }
fn main() {
    let n: usize = 1
    let whole: i64 = 1
    eat(First { x: 1, y: 1 })
    eat(Second { x: 1, y: 1 })
    eat(a())
    let (one, two) = (a(), b())
    let three = call(&one) + call(&two) + constant(&one) + constant(&two)
    let four = wrap(n)
    let five = wrap(&whole)
}
",
    );
    assert_eq!(found, Vec::<Vec<String>>::new());
}

#[test]
fn a_copy_whose_address_is_taken_is_marked() {
    let found = twins(
        "fn keep<T>(x: T) -> T { x }
fn main() {
    let f: fn(A) -> A = keep
    let one = f(a())
    let two = keep(b())
}
",
    );
    assert_eq!(found, [["keep<A>*", "keep<B>"]]);
}
