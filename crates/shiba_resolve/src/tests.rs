use crate::resolve::{body_defs, resolve_on, THREADED};
use crate::{collect, resolve, ModulePath, Roots};
use shiba_ast::{File, Symbol};
use shiba_diag::{Confidence, ErrorSink};
use shiba_hir as hir;
use shiba_hir::{DefId, DefKind, Package, PkgId, Res, TypeKind};
use shiba_span::FileId;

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

fn sources(files: &[(&[&str], &str)]) -> Vec<(ModulePath, File)> {
    files
        .iter()
        .map(|(path, source)| (ModulePath::new(path), parse(source)))
        .collect()
}

fn collect_sources(files: &[(&[&str], &str)]) -> (Package, ErrorSink) {
    collect(PkgId(0), sources(files))
}

fn resolve_with(files: &[(&[&str], &str)], roots: &Roots) -> (Package, ErrorSink) {
    let files = sources(files);
    let (mut package, sink) = collect(PkgId(0), files.clone());
    assert!(
        !sink.has_errors(),
        "unexpected collect errors: {:#?}",
        sink.diagnostics()
    );
    let sink = resolve(&mut package, &files, roots);
    (package, sink)
}

fn resolve_sources(files: &[(&[&str], &str)]) -> (Package, ErrorSink) {
    resolve_with(files, &Roots::default())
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
    let name = Symbol::intern(name);
    package
        .children(parent)
        .iter()
        .copied()
        .find(|&id| package.def(id).name == name)
        .unwrap_or_else(|| panic!("no child named `{name}`"))
}

/// Every `.shiba` file of the fixture directory, keyed by the module it defines.
fn fixture() -> (Package, ErrorSink) {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/pkg/resolve_basic");
    let mut entries: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .expect("the fixture directory exists")
        .map(|entry| entry.expect("a readable entry").path())
        .collect();
    entries.sort();
    let files = entries
        .iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "shiba"))
        .map(|path| {
            let stem = path
                .file_stem()
                .expect("a file stem")
                .to_string_lossy()
                .into_owned();
            let source = std::fs::read_to_string(path).expect("a readable fixture");
            let module = match stem.as_str() {
                "lib" | "main" => ModulePath::root(),
                name => ModulePath::new(&[name]),
            };
            (module, parse(&source))
        })
        .collect();
    collect(PkgId(0), files)
}

#[test]
fn fixture_tree_builds_the_module_tree() {
    let (package, sink) = fixture();
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );

    let root = root_of(&package);
    assert_eq!(package.def(root).name.as_str(), "pkg");
    assert_eq!(
        package.def(child(&package, root, "build")).kind,
        DefKind::Fn
    );

    let point = child(&package, root, "Point");
    assert_eq!(package.def(point).kind, DefKind::Struct);
    assert_eq!(
        package
            .children(point)
            .iter()
            .map(|&id| package.def(id).name.as_str())
            .collect::<Vec<_>>(),
        ["x", "y"]
    );

    let color = child(&package, root, "Color");
    let variants: Vec<&str> = package
        .children(color)
        .iter()
        .map(|&id| package.def(id).name.as_str())
        .collect();
    assert_eq!(variants, ["Red", "Blue"]);
    let blue = child(&package, color, "Blue");
    assert_eq!(package.children(blue).len(), 1);
    assert_eq!(package.def(package.children(blue)[0]).kind, DefKind::Field);

    let geometry = child(&package, root, "geometry");
    assert_eq!(package.def(geometry).kind, DefKind::Mod);
    assert_eq!(
        package.def(child(&package, geometry, "area")).kind,
        DefKind::Fn
    );
    assert_eq!(
        package.def(child(&package, geometry, "Shape")).kind,
        DefKind::Struct
    );

    let imports = package.imports(root);
    assert_eq!(imports.len(), 1);
    let path: Vec<&str> = imports[0].path.iter().map(|name| name.as_str()).collect();
    assert_eq!(path, ["pkg", "geometry", "Shape"]);
    assert_eq!(imports[0].list, None);
}

#[test]
fn generic_parameters_get_definitions() {
    let (package, sink) = collect_sources(&[(&[], "struct Pair<T> {\n    first: T\n}\n")]);
    assert!(sink.is_empty());
    let root = root_of(&package);
    let pair = child(&package, root, "Pair");
    let param = child(&package, pair, "T");
    assert_eq!(package.def(param).kind, DefKind::TypeParam);
}

#[test]
fn duplicate_module_is_e0402() {
    let (package, sink) = collect_sources(&[
        (&[], "fn a() {}\n"),
        (&["geo"], "fn b() {}\n"),
        (&["geo"], "fn c() {}\n"),
    ]);
    assert!(has_code(&sink, "E0402"));
    let root = root_of(&package);
    // Only the first file of a duplicated module contributes definitions.
    let mut names: Vec<&str> = package
        .children(root)
        .iter()
        .map(|&id| package.def(id).name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["a", "geo"]);
    let geo = child(&package, root, "geo");
    assert_eq!(package.children(geo).len(), 1);
}

#[test]
fn orphan_module_is_e0403() {
    let (package, sink) =
        collect_sources(&[(&[], "fn a() {}\n"), (&["outer", "inner"], "fn b() {}\n")]);
    assert!(has_code(&sink, "E0403"));
    // Recovery hangs the orphan off the root so the rest still resolves.
    let root = root_of(&package);
    let inner = child(&package, root, "inner");
    assert_eq!(package.def(inner).kind, DefKind::Mod);
}

#[test]
fn a_module_fix_spells_a_keyword_name_raw() {
    // `import` is a keyword, so the `mod.shiba` the E0403 fix writes must
    // say `r#import` — the bare name does not parse (E0010).
    let (_, sink) = collect_sources(&[
        (&[], "fn a() {}\n"),
        (&["slash", "import"], "pub fn hello() -> i32 { 2 }\n"),
        (&["slash", "user"], "pub fn via() -> i32 { 1 }\n"),
    ]);
    let fix = sink
        .diagnostics()
        .iter()
        .find_map(|diag| diag.certain_fix())
        .expect("an E0403 create fix");
    assert_eq!(fix.path.as_deref(), Some("src/slash/mod.shiba"));
    assert_eq!(
        fix.text,
        "pub use pkg::slash::r#import\npub use pkg::slash::user\n"
    );
}

#[test]
fn a_module_fix_names_a_keyword_directory_bare_on_disk() {
    // Only the `pub use` text takes the `r#`; the path is a
    // file name, and `src/r#import/mod.shiba` does not exist.
    let (_, sink) = collect_sources(&[
        (&[], "fn a() {}\n"),
        (&["import", "thing"], "pub fn hello() -> i32 { 2 }\n"),
    ]);
    let fix = sink
        .diagnostics()
        .iter()
        .find_map(|diag| diag.certain_fix())
        .expect("an E0403 create fix");
    assert_eq!(fix.path.as_deref(), Some("src/import/mod.shiba"));
    assert_eq!(fix.text, "pub use pkg::r#import::thing\n");
}

#[test]
fn duplicate_name_is_e0404() {
    let (_, sink) = collect_sources(&[(
        &[],
        "struct Foo {\n    x: i32\n}\n\nstruct Foo {\n    y: i32\n}\n",
    )]);
    assert!(has_code(&sink, "E0404"));
}

#[test]
fn namespaces_do_not_collide() {
    let (_, sink) = collect_sources(&[(&[], "struct Foo {\n    x: i32\n}\n\nfn foo() {}\n")]);
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
}

#[test]
fn duplicate_const_is_e0404() {
    let (_, sink) = collect_sources(&[(&[], "const LIMIT: i32 = 1\n\nconst LIMIT: i32 = 2\n")]);
    assert!(has_code(&sink, "E0404"));
}

#[test]
fn associated_items_are_children_of_the_impl() {
    let (package, sink) = collect_sources(&[(
        &[],
        "struct Meters(f64)\n\nimpl Meters {\n    fn area(&self) -> f64 {\n        0.0\n    }\n}\n",
    )]);
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
    let root = root_of(&package);
    let block = package
        .children(root)
        .iter()
        .copied()
        .find(|&id| package.def(id).kind == DefKind::Impl)
        .expect("an impl block");
    assert!(package.def(block).is_anonymous());
    let area = child(&package, block, "area");
    assert_eq!(package.def(area).kind, DefKind::AssocFn);
}

#[test]
fn an_import_creates_a_module() {
    let (package, sink) = resolve_sources(&[(&[], "import c \"include/zlib.h\" as zlib\n")]);
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
    let root = root_of(&package);
    assert_eq!(
        package.def(child(&package, root, "zlib")).kind,
        DefKind::Mod
    );
}

#[test]
fn an_import_without_as_is_named_after_the_header() {
    let (package, sink) = resolve_sources(&[(&[], "import c \"include/libfoo-1.2.h\"\n")]);
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
    let root = root_of(&package);
    assert_eq!(
        package.def(child(&package, root, "libfoo_1")).kind,
        DefKind::Mod
    );
}

#[test]
fn extern_items_are_foreign_definitions() {
    let (package, sink) = collect_sources(&[(
        &[],
        "extern \"C\" {\n    fn puts(s: *const u8) -> i32\n    static mut ERRNO: i32\n}\n",
    )]);
    assert!(sink.is_empty());
    let root = root_of(&package);
    assert_eq!(
        package.def(child(&package, root, "puts")).kind,
        DefKind::ExternFn
    );
    assert_eq!(
        package.def(child(&package, root, "ERRNO")).kind,
        DefKind::ExternStatic
    );
}

// ---- imports, signatures and bodies ---------------------------------

#[test]
fn imported_name_resolves_in_a_signature_and_a_body() {
    let (package, sink) = resolve_sources(&[
        (
            &[],
            "use pkg::a::Foo\n\nfn make() -> Foo {\n    Foo {\n        x: 1,\n    }\n}\n",
        ),
        (&["a"], "pub struct Foo {\n    x: i32\n}\n"),
    ]);
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );

    let root = root_of(&package);
    let foo = child(&package, child(&package, root, "a"), "Foo");
    let make = child(&package, root, "make");
    let sig = package.fn_sig(make).expect("a signature");
    assert!(matches!(sig.output.kind, TypeKind::Res(Res::Def(id), _) if id == foo));

    let body = package.body(make);
    let hir::ExprKind::Block(block) = &body.value.kind else {
        panic!("a function body is a block");
    };
    let tail = block.tail.as_ref().expect("a tail expression");
    let hir::ExprKind::StructLit(res, _, fields, _) = &tail.kind else {
        panic!("a struct literal, found {:?}", tail.kind);
    };
    assert_eq!(*res, Res::Def(foo));
    assert_eq!(fields.len(), 1);
}

#[test]
fn prelude_names_need_no_import() {
    let files = sources(&[
        (&[], "struct Option2 {\n    some: bool\n}\n"),
        (
            &["a"],
            "fn get() -> Option2 {\n    Option2 {\n        some: true,\n    }\n}\n",
        ),
    ]);
    let (mut package, sink) = collect(PkgId(0), files.clone());
    assert!(sink.is_empty());
    let root = root_of(&package);
    let option = child(&package, root, "Option2");
    let roots = Roots {
        off: Vec::new(),
        deps: Vec::new(),
        uses: Vec::new(),
        prelude: vec![option],
        layout: None,
    };
    let sink = resolve(&mut package, &files, &roots);
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );

    let get = child(&package, child(&package, root, "a"), "get");
    let sig = package.fn_sig(get).expect("a signature");
    assert!(matches!(sig.output.kind, TypeKind::Res(Res::Def(id), _) if id == option));
}

#[test]
fn a_glob_import_brings_in_the_module_items() {
    let (_, sink) = resolve_sources(&[
        (&[], "use pkg::a::*\n\nfn f(x: Foo) {\n    return\n}\n"),
        (&["a"], "pub struct Foo {\n    x: i32\n}\n"),
    ]);
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
}

#[test]
fn an_explicit_import_wins_over_a_glob() {
    let (_, sink) = resolve_sources(&[
        (
            &[],
            "use pkg::a::*\nuse pkg::b::Foo\n\nfn f(x: Foo) {\n    let y: i32 = x.y\n    return\n}\n",
        ),
        (&["a"], "pub struct Foo {\n    x: i32\n}\n"),
        (&["b"], "pub struct Foo {\n    y: i32\n}\n"),
    ]);
    assert!(!has_code(&sink, "E0716"), "{:#?}", sink.diagnostics());
    assert!(!has_code(&sink, "E0404"), "{:#?}", sink.diagnostics());
}

#[test]
fn a_name_of_two_globs_is_e0404_where_it_is_used() {
    for (user, wrong) in [
        ("use pkg::a::*\nuse pkg::b::*\n", false),
        ("use pkg::a::*\nuse pkg::b::*\n\nfn f(x: Foo) {}\n", true),
        ("pub use pkg::a::*\npub use pkg::b::*\n", true),
    ] {
        let (_, sink) = resolve_sources(&[
            (&[], user),
            (&["a"], "pub struct Foo {\n    x: i32\n}\n"),
            (&["b"], "pub struct Foo {\n    y: i32\n}\n"),
        ]);
        let found = has_code(&sink, "E0404");
        assert_eq!(found, wrong, "{user}{:#?}", sink.diagnostics());
    }
}

#[test]
fn a_file_of_two_globs_is_an_error_where_it_is_used() {
    for (user, wrong) in [
        ("fn main() {\n    c::f()\n}\n", false),
        ("fn main() {\n    c::ed::x()\n}\n", true),
        ("use c::ed\n\nfn main() {\n    ed::x()\n}\n", true),
        ("use c::*\n\nfn main() {\n    f()\n}\n", false),
        ("use c::*\n\nfn main() {\n    ed::x()\n}\n", true),
    ] {
        let (_, sink) = resolve_sources(&[
            (&[], user),
            (&["c"], "pub use pkg::a::*\npub use pkg::b::*\n"),
            (&["a"], "pub fn f() {\n    ed::x()\n}\n"),
            (&["a", "ed"], "pub fn x() {}\n"),
            (&["b"], "pub fn g() {\n    ed::x()\n}\n"),
            (&["b", "ed"], "pub fn x() {}\n"),
        ]);
        assert_eq!(sink.has_errors(), wrong, "{user}{:#?}", sink.diagnostics());
    }
}

#[test]
fn unresolved_import_is_e0405() {
    let (_, sink) = resolve_sources(&[(&[], "use pkg::a::Missing\n")]);
    assert!(has_code(&sink, "E0405"));
}

#[test]
fn import_cycle_is_e0406() {
    let (_, sink) = resolve_sources(&[
        (&[], "fn main() {}\n"),
        (&["a"], "use pkg::a::Missing\nuse Missing::Other\n"),
    ]);
    assert!(has_code(&sink, "E0406"));
}

#[test]
fn importing_a_private_item_is_e0407() {
    let (_, sink) = resolve_sources(&[
        (&[], "use pkg::a::Foo\n"),
        (&["a"], "struct Foo {\n    x: i32\n}\n"),
    ]);
    assert!(has_code(&sink, "E0407"));
}

/// A private module on the path to a `#[test]` (or `#[bench]`) is
/// nameable, because the generated runner calls the test by its path from
/// the root; a private module holding no test stays `E0407`.
#[test]
fn a_private_module_holding_a_test_is_nameable() {
    let (_, sink) = resolve_sources(&[
        (&[], "fn main() {\n    pkg::sound::tests::t()\n}\n"),
        (
            &["sound"],
            "mod tests {\n    #[test]\n    fn t() {}\n}\n\n\
             mod nested {\n    mod deep {\n        #[bench]\n        fn b() {}\n    }\n}\n\n\
             mod quiet {\n    fn helper() {}\n}\n",
        ),
    ]);
    assert!(!has_code(&sink, "E0407"), "{:?}", sink.diagnostics());
    let (_, sink) = resolve_sources(&[
        (&[], "fn main() {\n    pkg::sound::quiet::helper()\n}\n"),
        (&["sound"], "mod quiet {\n    fn helper() {}\n}\n"),
    ]);
    assert!(has_code(&sink, "E0407"), "{:?}", sink.diagnostics());
}

/// A glob never imports a private test module or test
/// function — the harness calls them by path, a `use pkg::m::*` does not — so
/// two modules' private `mod tests` stay out of a glob's ambiguity check.
#[test]
fn a_glob_does_not_import_a_private_test_module() {
    let (_, sink) = resolve_sources(&[
        (&[], "use pkg::sound::*\nuse pkg::other::*\nfn main() {}\n"),
        (&["sound"], "mod tests {\n    #[test]\n    fn t() {}\n}\n"),
        (&["other"], "mod tests {\n    #[test]\n    fn u() {}\n}\n"),
    ]);
    assert!(!has_code(&sink, "E0404"), "{:?}", sink.diagnostics());
    assert!(sink.is_empty(), "{:?}", sink.diagnostics());
}

/// A block-level `use pkg::m::*` never imports a
/// private test module or test function either — only the generated runner
/// names them, by full path, so the glob leaves `inner` out of scope.
#[test]
fn a_block_glob_does_not_import_a_private_test_module() {
    let (_, sink) = resolve_sources(&[
        (
            &[],
            "fn main() {\n    use pkg::hidden::*\n    let _ = inner::t\n}\n",
        ),
        (&["hidden"], "mod inner {\n    #[test]\n    fn t() {}\n}\n"),
    ]);
    assert!(has_code(&sink, "E0409"), "{:?}", sink.diagnostics());
    assert!(!has_code(&sink, "E0407"), "{:?}", sink.diagnostics());
}

/// Only a free function's `#[test]`/`#[bench]` relaxes
/// privacy — a stray `#[test]` on a struct or a module (which rustc rejects)
/// must not make its private module nameable.
#[test]
fn a_test_attribute_on_a_non_function_does_not_relax_privacy() {
    let (_, sink) = resolve_sources(&[
        (&[], "fn main() {\n    pkg::sound::hidden::helper()\n}\n"),
        (
            &["sound"],
            "#[test]\nmod hidden {\n    pub fn helper() {}\n}\n\n\
             #[test]\nstruct Marker {\n    x: i32\n}\n",
        ),
    ]);
    assert!(has_code(&sink, "E0407"), "{:?}", sink.diagnostics());
}

/// A dependency's private test module is not nameable — its
/// `#[test]` item is dropped by `cfg::filter` (a dep compiles without
/// `cfg(test)`), so its module holds no test the harness calls.
#[test]
fn a_dependencys_private_test_module_is_not_nameable() {
    let mut files = sources(&[
        (&[], "fn main() {\n    pkg::dep::tests::t()\n}\n"),
        (&["dep"], "mod tests {\n    #[test]\n    fn t() {}\n}\n"),
    ]);
    let mut sink = ErrorSink::new();
    let test = crate::cfg::Config {
        test: true,
        ..crate::cfg::Config::default()
    };
    let plain = crate::cfg::Config::default();
    crate::cfg::filter(&mut files[0].1, &test, &mut sink);
    crate::cfg::filter(&mut files[1].1, &plain, &mut sink);
    assert!(sink.is_empty(), "{:?}", sink.diagnostics());
    let (mut package, sink) = collect(PkgId(0), files.clone());
    assert!(sink.is_empty(), "{:?}", sink.diagnostics());
    let root = root_of(&package);
    let dep = child(&package, root, "dep");
    let roots = Roots {
        deps: vec![(Symbol::intern("dep"), dep)],
        ..Roots::default()
    };
    let sink = resolve(&mut package, &files, &roots);
    assert!(has_code(&sink, "E0407"), "{:?}", sink.diagnostics());
}

/// `#[bench]` is `#[cfg(test)]` as `#[test]` is — a normal
/// build drops both, so the private-test-module relaxation cannot make a
/// benchmark's module nameable there.
#[test]
fn bench_and_test_items_are_dropped_outside_a_test_build() {
    let text = "mod hidden {\n    #[bench]\n    fn b() {}\n\n    #[test]\n    fn t() {}\n}\n";
    let kept = |test: bool| {
        let mut file = parse(text);
        let mut sink = ErrorSink::new();
        let config = crate::cfg::Config {
            test,
            ..crate::cfg::Config::default()
        };
        crate::cfg::filter(&mut file, &config, &mut sink);
        assert!(sink.is_empty(), "{:?}", sink.diagnostics());
        match &file.items[0].kind {
            shiba_ast::ItemKind::Mod(decl) => decl.items.len(),
            other => panic!("a module, found {other:?}"),
        }
    };
    assert_eq!(kept(false), 0, "a normal build drops both");
    assert_eq!(kept(true), 2, "a test build keeps both");
}

#[test]
fn relative_import_is_e0408() {
    let (_, sink) = resolve_sources(&[
        (&[], "use super::a::Foo\n"),
        (&["a"], "struct Foo {\n    x: i32\n}\n"),
    ]);
    assert!(has_code(&sink, "E0408"));
}

#[test]
fn relative_import_inside_the_package_is_a_spelling() {
    let (_, sink) = resolve_sources(&[
        (&[], "use self::a::Foo\n"),
        (
            &["a"],
            "pub struct Foo {\n    x: i32\n}\nuse super::a::Foo as Same\n",
        ),
    ]);
    assert!(has_code(&sink, "W0006"));
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
}

#[test]
fn unknown_name_suggests_a_close_one() {
    let (_, sink) = resolve_sources(&[(
        &[],
        "struct Point {\n    x: i32\n}\n\nfn make() -> Point {\n    Poin {\n        x: 1,\n    }\n}\n",
    )]);
    let diag = sink
        .diagnostics()
        .iter()
        .find(|diag| diag.code.as_str() == "E0409")
        .expect("E0409");
    assert!(
        diag.fixes
            .iter()
            .any(|fix| fix.text == "Point" && fix.confidence == Confidence::Likely),
        "no likely fix among {:#?}",
        diag.fixes
    );
}

#[test]
fn undefined_label_is_e0410() {
    let (_, sink) = resolve_sources(&[(
        &[],
        "fn f() {\n    loop {\n        break 'missing\n    }\n}\n",
    )]);
    assert!(has_code(&sink, "E0410"));
}

#[test]
fn break_outside_a_loop_is_e0411() {
    let (_, sink) = resolve_sources(&[(&[], "fn f() {\n    break\n}\n")]);
    assert!(has_code(&sink, "E0411"));
}

#[test]
fn a_second_let_in_one_scope_shadows_the_first() {
    let (_, sink) = resolve_sources(&[(&[], "fn f() {\n    let x = 1\n    let x = 2\n}\n")]);
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
}

#[test]
fn a_nested_block_may_shadow() {
    let (_, sink) = resolve_sources(&[(
        &[],
        "fn f() {\n    let x = 1\n    {\n        let x = 2\n    }\n}\n",
    )]);
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );
}

#[test]
fn a_body_numbers_its_locals() {
    let (package, sink) = resolve_sources(&[(&[], "fn f() -> i32 {\n    let x = 1\n    x\n}\n")]);
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );

    let f = child(&package, root_of(&package), "f");
    let body = package.body(f);
    let x = body.local_named(Symbol::intern("x")).expect("a local `x`");
    let hir::ExprKind::Block(block) = &body.value.kind else {
        panic!("a function body is a block");
    };
    let tail = block.tail.as_ref().expect("a tail expression");
    assert!(matches!(tail.kind, hir::ExprKind::Res(Res::Local(id), None) if id == x));
}

#[test]
fn bodies_lowered_on_threads_match_one_thread() {
    let files = sources(&[
        (
            &[],
            "use pkg::a::Foo\n\nfn main() {\n    let f = fn(x: i32) -> i32 {\n        let g = fn() -> i32 { x }\n        g()\n    }\n    struct P<T> {\n        x: T\n    }\n    enum E {\n        A(i32),\n        B { y: i32 }\n    }\n    let _ = Foo { x: f(1) }\n    missing()\n}\n",
        ),
        (
            &["a"],
            "pub struct Foo {\n    pub x: i32\n}\n\nconst N: i32 = 3\n\nfn h() -> i32 {\n    fn inner<U>(u: U) -> U { u }\n    let k = fn(v: i32) -> i32 { v + N }\n    k(inner(2))\n}\n",
        ),
        (&["b"], "fn none() {}\n"),
        (
            &["c"],
            "fn c() {\n    let v = [1, 2]\n    let s = v.iter().map(fn(x: &i32) -> i32 { *x }).sum::<i32>()\n    undefined_name\n}\n",
        ),
    ]);
    let lower = |threads| {
        let (mut package, _) = collect(PkgId(0), files.clone());
        let collected = package.len() as usize;
        let (sink, resolved) = resolve_on(&mut package, &files, &Roots::default(), threads);
        let added = package.len() as usize - collected;
        let dump = format!("{package:?}\n{:?}\n{resolved:?}", sink.diagnostics());
        (dump, added)
    };
    let (one, added) = lower(1);
    let (four, _) = lower(4);
    assert!(THREADED.get(), "the bodies were lowered on threads");
    assert_eq!(one, four);
    // What `body_defs` foresees is what lowering allocates.
    let foreseen: u32 = files.iter().map(|(_, file)| body_defs(file)).sum();
    assert_eq!(added, foreseen as usize);
    assert!(added > 0);
}

/// A name that a body's own item or type parameter does not have is an error on a thread too.
#[test]
fn threads_report_an_unknown_name_in_a_bodys_own_item() {
    let files = sources(&[
        (
            &["main"],
            "fn a() {\n    fn b<F>(f: F::Out) {}\n    struct S {}\n    S::none()\n}\n",
        ),
        (&["other"], "fn c() {\n    enum E { A }\n    E::B\n}\n"),
    ]);
    let lower = |threads| {
        let (mut package, _) = collect(PkgId(0), files.clone());
        let (sink, _) = resolve_on(&mut package, &files, &Roots::default(), threads);
        let found: Vec<String> = (sink.diagnostics().iter())
            .map(|found| format!("{} {}", found.code, found.message))
            .collect();
        found
    };
    let one = lower(1);
    assert!(one.len() >= 2, "{one:?}");
    assert_eq!(one, lower(4));
    assert!(THREADED.get(), "the bodies were lowered on threads");
}

/// std files whose bodies fill their layout ranges, one left out.
const LAID_OUT_BODIES: [(&[&str], &str); 3] = [
    (
        &["std"],
        "pub fn f() -> i32 {\n    let k = fn(v: i32) -> i32 { v }\n    k(1)\n}\n",
    ),
    (
        &["std", "b"],
        "pub fn g() -> i32 {\n    fn inner<U>(u: U) -> U { u }\n    let c = fn() -> i32 { inner(2) }\n    c()\n}\n",
    ),
    (
        &["std", "c"],
        "pub fn h() {\n    let c = fn() -> i32 { 1 }\n}\n",
    ),
];

/// Resolve `files` collected under `layout` on `threads` threads.
fn resolve_laid_out(
    files: &[(ModulePath, File)],
    layout: &crate::StdLayout,
    threads: usize,
) -> (Package, ErrorSink, crate::Resolved) {
    let (mut package, _) = crate::collect_laid_out(PkgId(0), files, Some(layout)).expect("fits");
    let roots = Roots {
        layout: Some(std::sync::Arc::new(layout.clone())),
        ..Roots::default()
    };
    let (sink, resolved) = resolve_on(&mut package, files, &roots, threads);
    (package, sink, resolved)
}

#[test]
fn laid_out_bodies_lowered_on_threads_match_one_thread() {
    let layout = crate::StdLayout::measure(&sources(&LAID_OUT_BODIES));
    let mut files = sources(&LAID_OUT_BODIES[..2]);
    files.extend(sources(&[
        (
            &[],
            "fn main() {\n    let f = fn(x: i32) -> i32 { x }\n    let _ = f(1)\n}\n",
        ),
        (
            &["a"],
            "fn h() -> i32 {\n    let k = fn() -> i32 { 2 }\n    k()\n}\n",
        ),
    ]));
    let lower = |threads| {
        let (package, sink, resolved) = resolve_laid_out(&files, &layout, threads);
        assert!(!resolved.overflowed());
        (
            format!("{package:?}\n{:?}\n{resolved:?}", sink.diagnostics()),
            package,
        )
    };
    let (one, package) = lower(1);
    let (four, _) = lower(4);
    assert!(THREADED.get(), "the bodies were lowered on threads");
    assert_eq!(one, four);
    // Each selected std file filled its body range; the left-out one's holes stay.
    for (path, _) in &LAID_OUT_BODIES[..2] {
        let range = layout.bodies(&ModulePath::new(path)).unwrap();
        assert!(!range.is_empty());
        assert!(range
            .clone()
            .all(|index| package.contains(DefId::new(PkgId(0), index))));
    }
    let left = layout
        .bodies(&ModulePath::new(LAID_OUT_BODIES[2].0))
        .unwrap();
    assert!(left
        .clone()
        .all(|index| package.is_hole(DefId::new(PkgId(0), index))));
    // Only the left-out file's slots are holes.
    let path = ModulePath::new(LAID_OUT_BODIES[2].0);
    let items = layout.items(&path).unwrap();
    let holes = 1 + (items.end - items.start) + (left.end - left.start);
    assert_eq!(package.len(), package.defs().count() as u32 + holes);
}

/// std bodies that outgrow their layout range flag the result.
#[test]
fn laid_out_bodies_that_overflow_are_flagged() {
    let layout = crate::StdLayout::measure(&sources(&LAID_OUT_BODIES));
    let mut files = sources(&[(
        &["std"],
        "pub fn f() -> i32 {\n    let k = fn(v: i32) -> i32 { v }\n    let j = fn() -> i32 { 3 }\n    k(j())\n}\n",
    )]);
    files.extend(sources(&LAID_OUT_BODIES[1..2]));
    files.extend(sources(&[(&[], "fn main() {}\n")]));
    for threads in [1, 4] {
        let (_, _, resolved) = resolve_laid_out(&files, &layout, threads);
        assert!(resolved.overflowed(), "{threads} threads");
    }
    let (mut package, _) = collect(PkgId(0), files.clone());
    let (_, dense) = resolve_on(&mut package, &files, &Roots::default(), 4);
    assert!(!dense.overflowed());
}

#[test]
fn a_closure_gets_its_own_definition_and_body() {
    let (package, sink) = resolve_sources(&[(
        &[],
        "fn outer() {\n    let add = fn(x: i32) -> i32 {\n        x + 1\n    }\n}\n",
    )]);
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );

    let closures: Vec<DefId> = package
        .iter_defs()
        .filter(|(_, data)| data.kind == DefKind::Closure)
        .map(|(id, _)| id)
        .collect();
    assert_eq!(closures.len(), 1);
    let body = package.body(closures[0]);
    assert_eq!(body.params.len(), 1);
    assert!(body.locals.is_empty());
    let outer = package.def(closures[0]).parent.unwrap();
    let x = body.params[0].0;
    assert_eq!(package.body(outer).local(x).name, Some(Symbol::intern("x")));
}

#[test]
fn an_array_length_is_lowered_without_a_body() {
    let (package, sink) = resolve_sources(&[(&[], "fn f(buf: [u8; 4]) {}\n")]);
    assert!(
        sink.is_empty(),
        "unexpected diagnostics: {:#?}",
        sink.diagnostics()
    );

    let f = child(&package, root_of(&package), "f");
    let sig = package.fn_sig(f).expect("a signature");
    let TypeKind::Array(_, len) = &sig.inputs[0].kind else {
        panic!("an array type, found {:?}", sig.inputs[0].kind);
    };
    assert!(matches!(len.kind, hir::ExprKind::Lit(_)));
}

#[test]
fn sc_a_bare_variant_suggests_its_enum() {
    let (_, sink) = resolve_sources(&[(
        &[],
        "enum Shape {\n    Circle(f64)\n    Empty\n}\n\nfn make() -> Shape {\n    return Circle(1.0)\n}\n",
    )]);
    let diag = sink
        .diagnostics()
        .iter()
        .find(|diag| diag.code.as_str() == "E0409")
        .expect("E0409");
    assert!(diag.message.contains("`Shape::Circle`"), "{}", diag.message);
    assert_eq!(diag.fixes[0].text, "Shape::Circle");
    assert_eq!(diag.fixes[0].confidence, Confidence::Likely);
}

#[test]
fn sc_impl_trait_parameters_are_anonymous_generics() {
    let (package, sink) = resolve_sources(&[(
        &[],
        "trait Show {}\n\nfn f(a: impl Show, b: &impl Show) {}\n",
    )]);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let f = child(&package, root_of(&package), "f");
    let sig = package.fn_sig(f).expect("a signature");
    assert_eq!(sig.generics.params.len(), 2);
    assert_eq!(sig.where_.len(), 2);
    assert_eq!(sig.where_[0].param, sig.generics.params[0].def_id);
    assert_eq!(sig.where_[1].param, sig.generics.params[1].def_id);
    assert!(matches!(
        &sig.inputs[0].kind,
        TypeKind::Res(Res::Def(id), _) if *id == sig.generics.params[0].def_id
    ));
}

#[test]
fn sc_lifetime_arguments_are_kept_by_name() {
    let (package, sink) = resolve_sources(&[(
        &[],
        "struct It<'a> {\n    data: &'a [u8]\n}\n\nimpl<'a> It<'a> {\n    fn get(&self) -> It<'a> {\n        return It { data: self.data }\n    }\n}\n",
    )]);
    assert!(sink.is_empty(), "{:#?}", sink.diagnostics());
    let get = package
        .iter_defs()
        .find(|(_, data)| data.name.as_str() == "get")
        .map(|(id, _)| id)
        .expect("get");
    let sig = package.fn_sig(get).expect("a signature");
    assert!(matches!(
        &sig.output.kind,
        TypeKind::Res(_, args) if matches!(args[0].kind, TypeKind::Lifetime(_))
    ));
}

/// The layout reserves what dense collect allocates per std file, with
/// module slots in text order rather than intern order.
#[test]
fn std_layout_measures_what_dense_collect_allocates() {
    // Intern `zeta` first, so `Symbol` order disagrees with text order.
    let (zeta, alpha) = (Symbol::intern("std_zeta"), Symbol::intern("std_alpha"));
    assert!(zeta < alpha);
    let texts: [(&[&str], &str); 4] = [
        (&["std"], "pub struct S { a: i32, b: i32 }\npub fn f() {}"),
        (
            &["std", "std_zeta"],
            "pub enum E<T> { A(T), B { x: i32 } }\npub fn g() { let h = |x: i32| x; fn inner<U>() {} }",
        ),
        (
            &["std", "std_alpha"],
            "pub trait T { fn m(&self); }\nimpl T for i32 { fn m(&self) { let c = || 1; } }",
        ),
        (&["std", "std_alpha", "mid"], "pub fn k<A, B>(a: A, b: B) {}"),
    ];
    let files: Vec<(ModulePath, File)> = texts
        .iter()
        .enumerate()
        .map(|(at, (path, source))| {
            let mut sink = ErrorSink::new();
            let file_id = FileId(at as u32);
            let tokens = shiba_lexer::tokenize(file_id, source, &mut sink);
            let file = shiba_parser::parse_file(file_id, source, &tokens, &mut sink);
            assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
            (ModulePath::new(path), file)
        })
        .collect();
    let layout = crate::StdLayout::measure(&files);
    // Without a root file, `std` is an orphan (E0403); allocation is unaffected.
    let (package, _) = crate::collect_borrowed(PkgId(0), &files);

    let path = |at: usize| ModulePath::new(texts[at].0);
    for (at, (_, file)) in files.iter().enumerate() {
        // Each file's definitions minus its module.
        let dense = package
            .defs()
            .filter(|def| def.span.file == FileId(at as u32))
            .count() as u32
            - 1;
        let items = layout.items(&path(at)).unwrap();
        assert_eq!(items.end - items.start, dense, "{}", path(at));
        let bodies = layout.bodies(&path(at)).unwrap();
        assert_eq!(bodies.end - bodies.start, body_defs(file));
    }
    assert_eq!(package.len(), layout.std_bodies().start);
    // Modules: (depth, text); items and bodies: text.
    let slot = |at: usize| layout.module_slot(&path(at)).unwrap();
    assert_eq!([slot(0), slot(2), slot(1), slot(3)], [1, 2, 3, 4]);
    let order = [0, 2, 3, 1];
    let mut next = 5;
    for at in order {
        let items = layout.items(&path(at)).unwrap();
        assert_eq!(items.start, next);
        next = items.end;
    }
    assert_eq!(next, layout.std_bodies().start);
    for at in order {
        let bodies = layout.bodies(&path(at)).unwrap();
        assert_eq!(bodies.start, next);
        next = bodies.end;
    }
    assert_eq!(next, layout.std_bodies().end);
    assert_eq!(next, layout.end());
    assert!(layout.std_bodies().len() >= 4);
    assert!(layout.items(&ModulePath::new(&["std", "absent"])).is_none());
}

/// A synthetic std, each file parsed under its index as `FileId`.
const LAID_OUT_STD: [(&[&str], &str); 4] = [
    (&["std"], "pub struct S { a: i32, b: i32 }\npub fn f() {}"),
    (
        &["std", "std_lz"],
        "pub enum E<T> { A(T), B { x: i32 } }\npub fn g() { let h = |x: i32| x; fn inner<U>() {} }",
    ),
    (
        &["std", "std_la"],
        "pub trait T { fn m(&self); }\nimpl T for i32 { fn m(&self) { let c = || 1; } }",
    ),
    (&["std", "std_la", "mid"], "pub fn k<A, B>(a: A, b: B) {}"),
];

fn parse_as(at: u32, path: &[&str], source: &str) -> (ModulePath, File) {
    let mut sink = ErrorSink::new();
    let tokens = shiba_lexer::tokenize(FileId(at), source, &mut sink);
    let file = shiba_parser::parse_file(FileId(at), source, &tokens, &mut sink);
    assert!(!sink.has_errors(), "{:#?}", sink.diagnostics());
    (ModulePath::new(path), file)
}

/// The std files `which` plus a root and one user module named `user`.
fn laid_out_files(which: &[usize], user: &str) -> Vec<(ModulePath, File)> {
    let mut files = vec![
        parse_as(10, &[], "fn main() {}"),
        parse_as(11, &[user], "pub fn u() {}"),
    ];
    for &at in which {
        let (path, source) = LAID_OUT_STD[at];
        files.push(parse_as(at as u32, path, source));
    }
    files
}

fn laid_out_layout() -> crate::StdLayout {
    let all: Vec<_> = (0..LAID_OUT_STD.len())
        .map(|at| parse_as(at as u32, LAID_OUT_STD[at].0, LAID_OUT_STD[at].1))
        .collect();
    crate::StdLayout::measure(&all)
}

/// `(id, data)` of every definition from the files `in_files`.
fn defs_from(package: &Package, in_files: &[u32]) -> Vec<(DefId, String)> {
    package
        .iter_defs()
        .filter(|(_, data)| in_files.contains(&data.span.file.0))
        .map(|(id, data)| (id, format!("{data:?}")))
        .collect()
}

/// Two std selections give every shared std definition the same id.
#[test]
fn a_laid_out_collect_keeps_std_ids_across_selections() {
    let layout = laid_out_layout();
    let one = laid_out_files(&[0, 1, 2], "aa");
    let two = laid_out_files(&[0, 2, 3], "zz_user");
    let (a, _) = crate::collect_laid_out(PkgId(0), &one, Some(&layout)).expect("fits");
    let (b, _) = crate::collect_laid_out(PkgId(0), &two, Some(&layout)).expect("fits");
    let shared = defs_from(&a, &[0, 2]);
    assert_eq!(shared.len(), 10);
    assert_eq!(shared, defs_from(&b, &[0, 2]));
    // std bodies stay holes; user definitions sit above the layout.
    assert!(a.is_hole(DefId::new(PkgId(0), layout.std_bodies().start)));
    for (id, _) in defs_from(&a, &[11]) {
        assert!(id.index >= layout.end());
    }
    for (id, _) in defs_from(&a, &[1]) {
        let path = ModulePath::new(LAID_OUT_STD[1].0);
        let items = layout.items(&path).unwrap();
        assert!(items.contains(&id.index) || Some(id.index) == layout.module_slot(&path));
    }
}

/// A std file the layout does not fit gives `None`.
#[test]
fn a_laid_out_collect_rejects_a_mismatch() {
    let layout = laid_out_layout();
    let with = |source: &str, path: &[&str]| {
        let mut files = laid_out_files(&[1], "aa");
        files.push(parse_as(0, path, source));
        crate::collect_laid_out(PkgId(0), &files, Some(&layout))
    };
    let std = LAID_OUT_STD[0].1;
    assert!(with(std, &["std"]).is_some());
    assert!(with(&format!("{std}\npub fn extra() {{}}"), &["std"]).is_none());
    assert!(with("pub fn f() {}", &["std"]).is_none());
    assert!(with(std, &["std", "absent"]).is_none());
}

/// Without a layout, it is `collect_borrowed`.
#[test]
fn collect_without_a_layout_is_dense() {
    let files = laid_out_files(&[0, 1, 2, 3], "aa");
    let (dense, dense_sink) = crate::collect_borrowed(PkgId(0), &files);
    let (laid, laid_sink) = crate::collect_laid_out(PkgId(0), &files, None).expect("dense");
    assert_eq!(dense.len(), laid.len());
    let all: Vec<u32> = vec![0, 1, 2, 3, 10, 11];
    assert_eq!(defs_from(&dense, &all), defs_from(&laid, &all));
    assert_eq!(
        format!("{:?}", dense_sink.diagnostics()),
        format!("{:?}", laid_sink.diagnostics())
    );
}

/// A std of four files; `n`'s `S::N` takes the trait's default, and
/// `extra` names `other`.
const SNAPSHOT_STD: [(&[&str], &str); 4] = [
    (
        &["std"],
        "pub trait T {\n    const N: i32 = 1\n}\n\npub struct S {\n    x: i32\n}\n\nimpl T for S {}\n\n\
         pub fn n() -> i32 {\n    S::N\n}\n\npub fn m() -> i32 {\n    2\n}\n",
    ),
    (
        &["std", "extra"],
        "pub fn e() -> i32 {\n    let k = fn() -> i32 { std::other::g() }\n    k()\n}\n",
    ),
    (
        &["std", "fine"],
        "pub fn f() -> i32 {\n    let k = fn() -> i32 { std::m() }\n    k()\n}\n",
    ),
    (&["std", "other"], "pub fn g() -> i32 {\n    3\n}\n"),
];

/// `files` parsed with file `at`'s spans in `FileId(base + at)`.
fn sources_at(files: &[(&[&str], &str)], base: u32) -> Vec<(ModulePath, File)> {
    (files.iter().zip(base..))
        .map(|((path, source), id)| {
            let mut sink = ErrorSink::new();
            let tokens = shiba_lexer::tokenize(FileId(id), source, &mut sink);
            let file = shiba_parser::parse_file(FileId(id), source, &tokens, &mut sink);
            assert!(sink.is_empty(), "{:?}", sink.diagnostics());
            (ModulePath::new(path), file)
        })
        .collect()
}

/// Every definition in order with its children, item and body.
fn hir_digest(package: &Package) -> String {
    (package.iter_defs())
        .map(|(id, data)| {
            format!(
                "{id:?} {data:?} {:?} {:?} {:?}\n",
                package.children(id),
                package.item(id),
                package.bodies.get(&id)
            )
        })
        .collect()
}

#[test]
fn resolving_from_std_lowers_what_could_resolve_otherwise() {
    let mut all = SNAPSHOT_STD.to_vec();
    all.push((&[], ""));
    let front_files = sources_at(&all, 100);
    let layout = std::sync::Arc::new(crate::StdLayout::measure(&front_files[..4]));
    let roots = Roots {
        layout: Some(layout.clone()),
        ..Roots::default()
    };
    let (mut front, _) = crate::collect_laid_out(PkgId(0), &front_files, Some(&layout)).unwrap();
    let (sink, mut resolved) = crate::resolve_recorded(&mut front, &front_files, &roots);
    assert!(sink.is_empty(), "{:?}", sink.diagnostics());
    resolved.note_std_deps(&front, &front_files, &layout);
    let homes: Vec<_> = (all.iter().zip(100..))
        .map(|((path, _), id)| (ModulePath::new(path), FileId(id)))
        .collect();
    let std = crate::StdSnapshot {
        package: &front,
        resolved: &resolved,
        files: &homes,
        layout: &layout,
    };
    // `other` left out; with and without an impl answering `S::N` first.
    let own = "trait U {\n    const N: i32\n}\n\nimpl U for std::S {\n    const N: i32 = 2\n}\n\nfn main() {}\n";
    for (root, lowered) in [("fn main() {}\n", 2), (own, 3)] {
        let mut chosen = SNAPSHOT_STD[..3].to_vec();
        chosen.push((&[], root));
        let files = sources_at(&chosen, 0);
        let ids: Vec<_> = (0..files.len() as u32).map(FileId).collect();
        let (collected, _) = crate::collect_laid_out(PkgId(0), &files, Some(&layout)).unwrap();
        let mut clean = collected.clone();
        let (clean_sink, _) = crate::resolve_recorded(&mut clean, &files, &roots);
        let mut shared = collected;
        let (sink, _, relowered) = crate::resolve_from_std(&mut shared, &files, &ids, &roots, &std);
        assert_eq!(
            format!("{:?}", clean_sink.diagnostics()),
            format!("{:?}", sink.diagnostics())
        );
        // `extra` names a file left out.
        assert!(!clean_sink.is_empty());
        assert_eq!(hir_digest(&clean), hir_digest(&shared));
        // `extra` and the root, and `std` when the user's impl answers first.
        assert_eq!(relowered.ranges.len(), lowered, "{root}");
        // Which it does in a clean resolve.
        let n = child(&clean, child(&clean, root_of(&clean), "std"), "n");
        let named = first_def(&clean.bodies[&n]).expect("`S::N`");
        assert_eq!(named.index >= layout.end(), root == own);
        // `fine` names `std`; `extra` a file left out.
        let fixed: &[&[&str]] = if root == own {
            &[]
        } else {
            &[&["std"], &["std", "fine"]]
        };
        assert_eq!(relowered.from_std, ranges_of(&layout, fixed), "{root}");
    }
}

/// Each file's module slot, item and body ranges, sorted.
fn ranges_of(layout: &crate::StdLayout, paths: &[&[&str]]) -> Vec<std::ops::Range<u32>> {
    let mut ranges: Vec<_> = (paths.iter())
        .flat_map(|path| {
            let path = ModulePath::new(path);
            let slot = layout.module_slot(&path).map(|slot| slot..slot + 1);
            [slot, layout.items(&path), layout.bodies(&path)]
        })
        .flatten()
        .filter(|range| !range.is_empty())
        .collect();
    ranges.sort_unstable_by_key(|range| range.start);
    ranges
}

/// A std file lowered in the session takes the later std files it
/// names along, as global lowers in id order: `a` names `z`, left out, and
/// `b`, whose entries would otherwise be copied though `a` sees them early.
#[test]
fn a_lowered_std_file_lowers_the_later_ones_it_names() {
    let std_files: [(&[&str], &str); 4] = [
        (&["std"], "pub fn m() -> i32 {\n    2\n}\n"),
        (
            &["std", "a"],
            "pub fn a() -> i32 {\n    std::z::q() + std::b::b()\n}\n",
        ),
        (&["std", "b"], "pub fn b() -> i32 {\n    std::m()\n}\n"),
        (&["std", "z"], "pub fn q() -> i32 {\n    3\n}\n"),
    ];
    let mut all = std_files.to_vec();
    all.push((&[], ""));
    let front_files = sources_at(&all, 100);
    let layout = std::sync::Arc::new(crate::StdLayout::measure(&front_files[..4]));
    let roots = Roots {
        layout: Some(layout.clone()),
        ..Roots::default()
    };
    let (mut front, _) = crate::collect_laid_out(PkgId(0), &front_files, Some(&layout)).unwrap();
    let (sink, mut resolved) = crate::resolve_recorded(&mut front, &front_files, &roots);
    assert!(sink.is_empty(), "{:?}", sink.diagnostics());
    resolved.note_std_deps(&front, &front_files, &layout);
    let homes: Vec<_> = (all.iter().zip(100..))
        .map(|((path, _), id)| (ModulePath::new(path), FileId(id)))
        .collect();
    let std = crate::StdSnapshot {
        package: &front,
        resolved: &resolved,
        files: &homes,
        layout: &layout,
    };
    let mut chosen = std_files[..3].to_vec();
    chosen.push((&[], "fn main() {}\n"));
    let files = sources_at(&chosen, 0);
    let ids: Vec<_> = (0..files.len() as u32).map(FileId).collect();
    let (mut shared, _) = crate::collect_laid_out(PkgId(0), &files, Some(&layout)).unwrap();
    let (_, _, relowered) = crate::resolve_from_std(&mut shared, &files, &ids, &roots, &std);
    assert_eq!(relowered.from_std, ranges_of(&layout, &[&["std"]]));
}

/// The first definition `body` names.
fn first_def(body: &hir::Body) -> Option<DefId> {
    use shiba_hir::visit::{walk, Visitor};
    struct First(Option<DefId>);
    impl<'hir> Visitor<'hir> for First {
        fn walk_expr(&mut self, expr: &'hir hir::HirExpr) {
            if let hir::ExprKind::Res(Res::Def(id), _) = expr.kind {
                self.0 = self.0.or(Some(id));
            }
            walk::expr(self, expr);
        }
    }
    let mut first = First(None);
    first.walk_body(body);
    first.0
}

/// `S::N` takes `T`'s default through `impl T for S` in `std::a`;
/// a session without `std::a` cannot, so `std::b` is lowered there, not
/// taken from the snapshot (whose `N` came through `std::a`).
#[test]
fn a_default_through_a_left_out_impl_is_lowered() {
    let std_files: [(&[&str], &str); 3] = [
        (
            &["std"],
            "pub trait T {\n    const N: usize = 1\n}\n\npub struct S {\n    x: i32\n}\n",
        ),
        (&["std", "a"], "impl std::T for std::S {}\n"),
        (
            &["std", "b"],
            "pub struct A {\n    a: [i32; std::S::N]\n}\n\npub fn n() -> usize {\n    std::S::N\n}\n",
        ),
    ];
    let mut all = std_files.to_vec();
    all.push((&[], ""));
    let front_files = sources_at(&all, 100);
    let layout = std::sync::Arc::new(crate::StdLayout::measure(&front_files[..3]));
    let roots = Roots {
        layout: Some(layout.clone()),
        ..Roots::default()
    };
    let (mut front, _) = crate::collect_laid_out(PkgId(0), &front_files, Some(&layout)).unwrap();
    let (sink, mut resolved) = crate::resolve_recorded(&mut front, &front_files, &roots);
    assert!(sink.is_empty(), "{:?}", sink.diagnostics());
    resolved.note_std_deps(&front, &front_files, &layout);
    let homes: Vec<_> = (all.iter().zip(100..))
        .map(|((path, _), id)| (ModulePath::new(path), FileId(id)))
        .collect();
    let std = crate::StdSnapshot {
        package: &front,
        resolved: &resolved,
        files: &homes,
        layout: &layout,
    };
    let chosen = vec![std_files[0], std_files[2], (&[][..], "fn main() {}\n")];
    let files = sources_at(&chosen, 0);
    let ids: Vec<_> = (0..files.len() as u32).map(FileId).collect();
    let (collected, _) = crate::collect_laid_out(PkgId(0), &files, Some(&layout)).unwrap();
    let mut clean = collected.clone();
    let (clean_sink, _) = crate::resolve_recorded(&mut clean, &files, &roots);
    let mut shared = collected;
    let (sink, _, _) = crate::resolve_from_std(&mut shared, &files, &ids, &roots, &std);
    assert_eq!(
        format!("{:?}", clean_sink.diagnostics()),
        format!("{:?}", sink.diagnostics())
    );
    assert_eq!(hir_digest(&clean), hir_digest(&shared));
}

/// All but two cores, 1..=12.
#[test]
fn default_threads_cap_at_twelve() {
    let got: Vec<usize> = [0, 1, 2, 4, 5, 16, 64]
        .map(crate::resolve::default_threads)
        .into();
    assert_eq!(got, [1, 1, 1, 2, 3, 12, 12]);
}

/// Threads, partition modules alive at once and the byte budget for
/// 4, 8, 16 and 64 GB with 4, 8 and 16 cores; `None` keeps every core.
#[test]
fn sizing_follows_cores_and_memory() {
    let gib = |n: u64| Some(n << 30);
    let at = |cores, memory| {
        let s = crate::resolve::sized(cores, memory);
        (s.threads, s.codegen, s.budget_percent, s.c_jobs)
    };
    // 4 GB: the 4.0 GiB floor already exceeds 60%: one module, a few threads.
    assert_eq!(
        [at(4, gib(4)), at(8, gib(4)), at(16, gib(4))],
        [(2, 1, 100, 3), (3, 1, 100, 3), (3, 1, 100, 3)]
    );
    // 8 GB: one partition module at a time.
    assert_eq!(
        [at(4, gib(8)), at(8, gib(8)), at(16, gib(8))],
        [(2, 1, 100, 4), (6, 1, 100, 8), (12, 1, 100, 16)]
    );
    // 16 GB.
    assert_eq!(
        [at(4, gib(16)), at(8, gib(16)), at(16, gib(16))],
        [(2, 2, 100, 4), (6, 6, 150, 8), (12, 7, 175, 16)]
    );
    // 64 GB: every core, the budget of 12 modules.
    assert_eq!(
        [at(4, gib(64)), at(8, gib(64)), at(16, gib(64))],
        [(2, 2, 100, 4), (6, 6, 150, 8), (12, 12, 300, 16)]
    );
    assert_eq!(at(16, None), (12, 12, 300, 16));
    assert_eq!(at(0, gib(1)).0, 1);
    assert!(crate::resolve::sized(16, gib(8)).tight && !crate::resolve::sized(16, gib(64)).tight);
}

/// A default type argument sees the parameters declared before it, so
/// `struct Q<T, F = fn() -> T>` resolves. Rust accepts it; naming a parameter
/// that comes *later* is still an error (rustc's E0128).
#[test]
fn a_default_sees_the_parameters_before_it() {
    let (package, sink) = resolve_sources(&[(
        &[],
        "struct Q<T, F = fn() -> T> {\n    x: T\n    f: F\n}\n\nfn main() {}\n",
    )]);
    assert!(
        !has_code(&sink, "E0409"),
        "the default names `T`, which is declared before it: {:#?}",
        sink.diagnostics()
    );
    let root = root_of(&package);
    let q = child(&package, root, "Q");
    let Some(hir::ItemKind::Struct(def)) = package.item(q) else {
        panic!("`Q` is a struct");
    };
    assert_eq!(def.generics.params.len(), 2);
    assert!(
        def.generics.params[1].default.is_some(),
        "`F` keeps its default"
    );
}

/// The other half: a default naming a parameter that comes *after* it is still
/// an error, as rustc's E0128 says.
#[test]
fn a_default_does_not_see_the_parameters_after_it() {
    let (_, sink) = resolve_sources(&[(
        &[],
        "struct Q<T = U, U = i32> {\n    a: T\n    b: U\n}\n\nfn main() {}\n",
    )]);
    assert!(
        has_code(&sink, "E0409"),
        "`U` is declared after `T`: {:#?}",
        sink.diagnostics()
    );
}

/// A default is a type: naming a const parameter (or a `const` item) is not
/// one, even when the item is never used. rustc: E0573.
#[test]
fn a_default_cannot_name_a_const() {
    for source in [
        "struct S<const N: usize, U = N> {\n    u: U\n}\n\nfn main() {}\n",
        "const SIZE: usize = 4;\n\nstruct S<U = SIZE> {\n    u: U\n}\n\nfn main() {}\n",
    ] {
        let (_, sink) = resolve_sources(&[(&[], source)]);
        assert!(
            has_code(&sink, "E0202"),
            "a const is not a type: {source}\n{:#?}",
            sink.diagnostics()
        );
    }
}
