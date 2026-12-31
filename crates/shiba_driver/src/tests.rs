//! End-to-end tests of the session.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use shiba_ast as ast;
use shiba_hir::PkgId;
use shiba_resolve::{collect, resolve, ModulePath, Roots};

use crate::{
    parallel_map, Aborted, DiagFormat, Emit, IncrementalStats, Options, PackageSource, Session,
};

/// Write a package whose root module is `root`, and load it.
fn package(dir: &Path, name: &str, root: &str) -> PackageSource {
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(src.join("main.shiba"), root).expect("write the root file");
    PackageSource::load(name, dir).expect("load the package")
}

fn options(dir: &Path) -> Options {
    Options {
        root: dir.to_path_buf(),
        out_dir: dir.join("out"),
        ..Options::default()
    }
}

#[test]
fn pkg_config_keeps_the_search_paths() {
    // The output of `pkg-config --cflags/--libs openssl` on Homebrew, where
    // OpenSSL is keg-only: without `-L` the linker cannot find `-lssl`.
    let (include, libs) = crate::parse_pkg_config(
        "-I/opt/homebrew/Cellar/openssl@4/4.1.0/include",
        "-L/opt/homebrew/Cellar/openssl@4/4.1.0/lib -lssl -lcrypto",
    );
    assert_eq!(include, ["-I/opt/homebrew/Cellar/openssl@4/4.1.0/include"]);
    assert_eq!(
        libs,
        [
            "-L/opt/homebrew/Cellar/openssl@4/4.1.0/lib",
            "-lssl",
            "-lcrypto"
        ]
    );
}

#[test]
fn pkg_config_keeps_an_escaped_space_in_a_path() {
    // pkgconf on Windows, for an OpenSSL under `C:/Program Files`.
    let (include, libs) = crate::parse_pkg_config(
        r"-IC:/Program\ Files/OpenSSL-Win64/include",
        r#"-L"C:/Program Files/OpenSSL-Win64/lib" -llibssl_static -llibcrypto_static"#,
    );
    assert_eq!(include, ["-IC:/Program Files/OpenSSL-Win64/include"]);
    assert_eq!(
        libs,
        [
            "-LC:/Program Files/OpenSSL-Win64/lib",
            "-llibssl_static",
            "-llibcrypto_static"
        ]
    );
}

#[test]
fn static_c_names_the_packages_to_link_statically() {
    assert!(crate::static_wanted("openssl", Some("openssl")));
    assert!(crate::static_wanted("openssl", Some("zlib, openssl")));
    assert!(crate::static_wanted("openssl", Some("*")));
    assert!(!crate::static_wanted("openssl", Some("openssl3,zlib")));
    assert!(!crate::static_wanted("openssl", Some("")));
    assert!(!crate::static_wanted("openssl", None));
}

#[test]
fn a_static_link_names_the_archives_found_in_a_search_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let lib = dir.path().join("lib");
    fs::create_dir_all(&lib).expect("lib dir");
    for file in [
        "libssl.a",
        "libssl.dylib",
        "libcrypto.a",
        "libdl.a",
        "libm.a",
        "libz.a",
    ] {
        fs::write(lib.join(file), "").expect("fake library");
    }
    let flags = |list: &[&str]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
    let search = format!("-L{}", lib.display());
    let primary = flags(&[&search, "-lssl", "-lcrypto"]);
    // `--static` adds `Libs.private`: `-lz` and glibc's `-ldl`/`-lm` stay `-l`.
    let every = flags(&[&search, "-lssl", "-lcrypto", "-lz", "-ldl", "-lm"]);
    let (libs, archives, missing) = crate::static_archives(every, &primary, None);
    assert_eq!(libs, flags(&[&search, "-lz", "-ldl", "-lm"]));
    assert_eq!(archives, [lib.join("libssl.a"), lib.join("libcrypto.a")]);
    assert!(missing.is_empty());
    // A runtime library is never swapped, even when the package names it.
    let primary = flags(&[&search, "-lssl", "-ldl", "-lm"]);
    let (libs, archives, missing) = crate::static_archives(primary.clone(), &primary, None);
    assert_eq!(libs, flags(&[&search, "-ldl", "-lm"]));
    assert_eq!(archives, [lib.join("libssl.a")]);
    assert!(missing.is_empty());
    // Debian's pkg-config prints no `-L` for a system libdir.
    let primary = flags(&["-lssl", "-lfoo"]);
    let (libs, archives, missing) = crate::static_archives(primary.clone(), &primary, Some(&lib));
    assert_eq!(libs, flags(&["-lfoo"]));
    assert_eq!(archives, [lib.join("libssl.a")]);
    assert_eq!(missing, ["foo"]);
}

#[test]
fn pkg_config_static_reads_a_fixture_pc() {
    if Command::new("pkg-config")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let lib = dir.path().join("lib");
    fs::create_dir_all(&lib).expect("lib dir");
    fs::write(lib.join("libfix.a"), "").expect("libfix.a");
    fs::write(lib.join("libfixdep.a"), "").expect("libfixdep.a");
    // A `.pc` file reads `\\` as an escape, so it names the directory with `/`,
    // as pkg-config prints it (`-LC:/x/lib`) on Windows.
    let lib_text = lib.display().to_string().replace('\\', "/");
    let pc = format!(
        "libdir={lib_text}\nincludedir=/fix/include\n\nName: fix\nDescription: fixture\nVersion: 1.0\n\
         Libs: -L${{libdir}} -lfix\nLibs.private: -lfixdep -ldl\nCflags: -I${{includedir}}\n"
    );
    let pc_file = dir.path().join("fix.pc");
    fs::write(&pc_file, &pc).expect("fix.pc");
    let search = || Some(dir.path().as_os_str().to_os_string());
    let (include, libs, archives) = crate::pkg_config_in("fix", search(), false).expect("dynamic");
    assert_eq!(include, ["-I/fix/include"]);
    assert_eq!(libs, [format!("-L{lib_text}"), "-lfix".to_string()]);
    assert!(archives.is_empty());
    // `Libs.private` stays `-l`, though `libfixdep.a` exists.
    let (_, libs, archives) = crate::pkg_config_in("fix", search(), true).expect("static");
    let expected = [format!("-L{lib_text}"), "-lfixdep".into(), "-ldl".into()];
    assert_eq!(libs, expected);
    assert_eq!(archives, [lib.join("libfix.a")]);
    // A `.pc` whose `Libs` has no `-L`: the archive is found in `libdir`.
    fs::write(&pc_file, pc.replace("-L${libdir} ", "")).expect("fix.pc");
    let (_, libs, archives) = crate::pkg_config_in("fix", search(), true).expect("no -L");
    assert_eq!(libs, ["-lfixdep".to_string(), "-ldl".to_string()]);
    assert_eq!(archives, [lib.join("libfix.a")]);
    // No archive at all: an error, not a silent dynamic link.
    fs::remove_file(lib.join("libfix.a")).expect("remove libfix.a");
    let why = crate::pkg_config_in("fix", search(), true).expect_err("no archive");
    assert!(why.contains("-lfix"), "{why}");
}

#[test]
fn a_program_builds_and_runs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let package = package(dir.path(), "app", "fn main() {}\n");
    let mut session = Session::new(options(dir.path()));
    let artifacts = session.compile_package(&package).expect("compile");
    assert!(
        session.diagnostics().is_empty(),
        "{:#?}",
        session.diagnostics()
    );
    assert!(artifacts.object.is_some(), "an object was written");
    let output = artifacts.output.expect("an executable was linked");
    let status = Command::new(&output).status().expect("run the program");
    assert!(status.success(), "the program exits 0");
}

#[test]
fn parallel_map_keeps_the_input_order() {
    let items: Vec<u32> = (0..1000).collect();
    let squares: Vec<u32> = items.iter().map(|n| n * n).collect();
    for threads in [1, 3, 8] {
        assert_eq!(parallel_map(threads, &items, |n| n * n), squares);
    }
}

#[test]
fn bodies_report_the_same_on_one_thread_and_many() {
    let mut root = String::new();
    // Type errors and borrow errors, interleaved, past the error limit.
    for index in 0..40 {
        let wrong = if index % 2 == 0 { "true" } else { "1" };
        root.push_str(&format!(
            "fn f{index}(v: S) -> i32 {{\n    let w = v\n    let n: i32 = {wrong}\n    v.x\n}}\n\n"
        ));
    }
    root.push_str("struct S {\n    x: i32\n}\n\n");
    root.push_str("fn main() {}\n");
    let mut reports = Vec::new();
    for threads in [1, 8] {
        let dir = tempfile::tempdir().expect("tempdir");
        let package = package(dir.path(), "app", &root);
        let mut session = Session::new(Options {
            emit: Emit::Check,
            ..options(dir.path())
        });
        session.threads = threads;
        let error = session.compile_package(&package).expect_err("must fail");
        let text = session.render_diagnostics();
        reports.push((
            error,
            session.suppressed(),
            text.replace(dir.path().to_str().unwrap_or(""), ""),
        ));
    }
    assert!(reports[0].1 > 0, "the error limit was reached");
    assert!(reports[0].2.contains("E0710") && reports[0].2.contains("E0801"));
    assert_eq!(reports[0], reports[1]);
}

#[test]
fn a_parse_error_aborts_the_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let package = package(dir.path(), "app", "fn main( {\n");
    let mut session = Session::new(options(dir.path()));
    let error = session.compile_package(&package).expect_err("must fail");
    assert!(matches!(error, Aborted::Diagnostics(_)), "{error:?}");
    assert!(
        !session.diagnostics().is_empty(),
        "a diagnostic is reported"
    );
}

#[test]
fn strict_reports_source_that_is_not_canonical() {
    let dir = tempfile::tempdir().expect("tempdir");
    let package = package(dir.path(), "app", "fn main(){}");
    let mut session = Session::new(Options {
        strict: true,
        emit: Emit::Check,
        ..options(dir.path())
    });
    let error = session.compile_package(&package).expect_err("must fail");
    assert!(matches!(error, Aborted::Diagnostics(1)), "{error:?}");
    let diag = &session.diagnostics()[0];
    assert_eq!(diag.code.as_str(), "E0901");
    let fix = diag
        .certain_fix()
        .expect("the fix carries the canonical text");
    assert_eq!(fix.text, "fn main() {}\n");
}

#[test]
fn a_windows_target_is_e1017() {
    let dir = tempfile::tempdir().expect("tempdir");
    let package = package(dir.path(), "app", "fn main() {}\n");
    let mut options = options(dir.path());
    // The host's own Windows target builds (docs/windows.md); any other does not.
    options.target = "aarch64-pc-windows-msvc".parse().expect("a triple");
    let mut session = Session::new(options);
    session.compile_package(&package).expect_err("must fail");
    let diag = &session.diagnostics()[0];
    assert_eq!(diag.code.as_str(), "E1017");
    assert!(
        diag.message.contains("not supported yet"),
        "{}",
        diag.message
    );
}

/// A check needs no runtime, so any host does it for Windows; a build needs a Windows host.
#[test]
fn any_host_checks_for_windows() {
    let dir = tempfile::tempdir().expect("tempdir");
    let main = "#[cfg(unix)]\nfn main() {\n    nothing()\n}\n\n#[cfg(windows)]\nfn main() {}\n";
    let package = package(dir.path(), "app", main);
    let codes = |emit, target: &str| {
        let mut options = options(dir.path());
        options.emit = emit;
        options.target = target.parse().expect("a triple");
        options.config.target_os = String::from("windows");
        let mut session = Session::new(options);
        let _ = session.compile_package(&package);
        let codes = session.diagnostics().iter().map(|diag| diag.code.as_str());
        codes.map(str::to_string).collect::<Vec<_>>()
    };
    let none: [&str; 0] = [];
    assert_eq!(codes(Emit::Check, "x86_64-pc-windows-msvc"), none);
    for other in [
        "aarch64-pc-windows-msvc",
        "x86_64-pc-windows-gnu",
        "x86_64-uwp-windows-msvc",
    ] {
        assert_eq!(codes(Emit::Check, other), ["E1017"], "{other}");
    }
    if !cfg!(windows) {
        assert_eq!(codes(Emit::Exe, "x86_64-pc-windows-msvc"), ["E1017"]);
    }
}

#[test]
fn the_error_limit_drops_the_rest() {
    let dir = tempfile::tempdir().expect("tempdir");
    let package = package(
        dir.path(),
        "app",
        "fn main() {\n    let a: i32 = missing_one\n    let b: i32 = missing_two\n}\n",
    );
    let mut session = Session::new(Options {
        error_limit: 1,
        emit: Emit::Check,
        ..options(dir.path())
    });
    let _ = session.compile_package(&package).expect_err("must fail");
    assert_eq!(
        session.diagnostics().len(),
        1,
        "{:#?}",
        session.diagnostics()
    );
    assert_eq!(session.suppressed(), 1);
}

#[test]
fn checking_emits_no_artifacts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let package = package(dir.path(), "app", "fn main() {}\n");
    let mut session = Session::new(Options {
        emit: Emit::Check,
        ..options(dir.path())
    });
    let artifacts = session.compile_package(&package).expect("check");
    assert!(artifacts.object.is_none() && artifacts.output.is_none());
    assert!(!dir.path().join("out").exists(), "nothing was written");
}

/// A check-only build drops each `Body` after its `E1021`;
/// `Sir` keeps the bodies and reads them afterwards. Same diagnostics, same order.
#[test]
fn a_check_only_build_reports_e1021_as_a_build_that_keeps_bodies_does() {
    let src = "fn a() -> u8 {\n    let x = [0u8; 9223372036854775808]\n    x[0]\n}\n\
        fn ok() -> u8 {\n    let y = [0u8; 4]\n    y[0]\n}\n\
        fn b() -> u8 {\n    let z = [1u8; 9223372036854775809]\n    z[0]\n}\n\
        fn main() {\n    let _ = a() + ok() + b()\n}\n";
    let run = |emit| {
        let dir = tempfile::tempdir().expect("tempdir");
        let package = package(dir.path(), "app", src);
        let mut session = Session::new(Options {
            emit,
            ..options(dir.path())
        });
        let _ = session.compile_package(&package);
        let diags: Vec<String> = session
            .diagnostics()
            .iter()
            .map(|d| format!("{d:?}"))
            .collect();
        diags
    };
    let checked = run(Emit::Check);
    assert_eq!(
        checked.iter().filter(|d| d.contains("E1021")).count(),
        2,
        "{checked:#?}"
    );
    // A build that keeps bodies reports in hash-map order; check-only, in source order.
    let mut kept = run(Emit::Sir);
    kept.sort();
    let mut sorted = checked.clone();
    sorted.sort();
    assert_eq!(sorted, kept);
    assert!(
        checked[0].contains("lo: 23,") && checked[1].contains("lo: 136,"),
        "{checked:#?}"
    );
}

#[test]
fn json_diagnostics_are_one_object_per_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    let package = package(dir.path(), "app", "fn main() {}\n");
    let mut session = Session::new(Options {
        emit: Emit::Check,
        diag_format: DiagFormat::Json,
        ..options(dir.path())
    });
    session.compile_package(&package).expect("check");
    assert!(session.render_diagnostics().is_empty(), "no diagnostics");
}

#[test]
fn a_missing_source_file_is_internal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut package = package(dir.path(), "app", "fn main() {}\n");
    package.files[0].path = dir.path().join("gone.shiba");
    let mut session = Session::new(options(dir.path()));
    let error = session.compile_package(&package).expect_err("must fail");
    assert!(matches!(error, Aborted::Internal(_)), "{error:?}");
}

/// The `json_derive` reorder fix moves each field with its leading comments
/// and indentation, the first field's too.
#[test]
fn a_reordered_field_keeps_its_comments() {
    let source = "use std::json

struct Pair {
    // the size
    size: i64
    // the name
    // two lines
    name: String
}

fn pair(pair: &Pair) -> json::Value {
    json!({\"name\": pair.name, \"size\": pair.size})
}

fn main() {
    println(\"{}\", json::to_string(&pair(&Pair { size: 1, name: \"p\".to_string() })))
}
";
    let dir = tempfile::tempdir().expect("tempdir");
    let mut package = package(dir.path(), "app", source);
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let mut session = Session::new(Options {
        emit: Emit::Check,
        ..options(dir.path())
    });
    let _ = session.compile_package(&package);
    let diag = session
        .diagnostics()
        .iter()
        .find(|diag| diag.message.contains("reorders"))
        .expect("a json_derive hint that reorders");
    let mut fixes: Vec<_> = diag.fixes.iter().collect();
    fixes.sort_by_key(|fix| std::cmp::Reverse(fix.span.lo));
    let mut out = source.to_string();
    for fix in fixes {
        out.replace_range(fix.span.lo as usize..fix.span.hi as usize, &fix.text);
    }
    let want = "#[derive(Serialize)]
struct Pair {
    // the name
    // two lines
    name: String
    // the size
    size: i64
}";
    assert!(out.contains(want), "{out}");
}

#[test]
fn std_resolves_without_diagnostics() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut package = package(dir.path(), "app", "fn main() {}\n");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let mut session = Session::new(Options {
        emit: Emit::Check,
        ..options(dir.path())
    });
    let mut loaded = session.load(&package).expect("read the sources");
    // std splits items by `#[cfg(target_pointer_width)]`; filter as the driver does.
    let mut config = session.options.config.clone();
    config.in_std = true;
    for item in &mut loaded {
        shiba_resolve::cfg::filter(&mut item.file, &config, &mut session.sink);
    }
    let files: Vec<(ModulePath, ast::File)> = loaded
        .iter()
        .map(|item| (item.module.clone(), item.file.clone()))
        .collect();
    let (mut pkg, sink) = collect(PkgId(0), files.clone());
    session.extend(sink);
    let roots = Roots {
        deps: Vec::new(),
        uses: Vec::new(),
        off: Vec::new(),
        prelude: crate::prelude_roots(&pkg, &files),
        layout: None,
    };
    let sink = resolve(&mut pkg, &files, &roots);
    session.extend(sink);
    assert!(!session.has_errors(), "{}", session.render_diagnostics());
}

/// The HIR of `package`, every definition in order with its item and body.
pub(crate) fn digest(package: &shiba_hir::Package) -> String {
    crate::hir_digest(package)
}

/// Std's variance cannot drift. Every std ADT with a parameter that holds
/// mutability — a `*mut`, a `&mut`, a `fn` pointer, a `dyn`, or a `Cell`-family
/// field — must be invariant in `shiba_typeck::invariant_std` or listed in
/// `shiba_typeck::OWNS_POINTEE` with why its covariance is sound. A new std
/// type that holds mutability fails this test until it is either invariant or
/// listed.
#[test]
fn std_variance_cannot_drift() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut package = package(dir.path(), "app", "fn main() {}\n");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let mut session = Session::new(Options {
        emit: Emit::Check,
        ..options(dir.path())
    });
    let mut loaded = session.load(&package).expect("read the sources");
    let mut config = session.options.config.clone();
    config.in_std = true;
    for item in &mut loaded {
        shiba_resolve::cfg::filter(&mut item.file, &config, &mut session.sink);
    }
    let files: Vec<(ModulePath, ast::File)> = loaded
        .iter()
        .map(|item| (item.module.clone(), item.file.clone()))
        .collect();
    let (mut pkg, sink) = collect(PkgId(0), files.clone());
    session.extend(sink);
    let roots = Roots {
        deps: Vec::new(),
        uses: Vec::new(),
        off: Vec::new(),
        prelude: crate::prelude_roots(&pkg, &files),
        layout: None,
    };
    let sink = resolve(&mut pkg, &files, &roots);
    session.extend(sink);
    assert!(!session.has_errors(), "{}", session.render_diagnostics());

    let (ctxt, mut typeck) = shiba_typeck::GlobalCtxt::build(&pkg);
    // Not asserted: `GlobalCtxt::build` reports trait-bound diagnostics on std
    // that the driver reaches later, and the audit reads only `adt_def` and
    // `invariant`, which do not depend on them.
    let _ = typeck.take();
    let tcx = ctxt.tcx();

    // (name, holds_mut, invariant)
    let mut rows: Vec<(String, bool, bool)> = Vec::new();
    for (id, data) in pkg.iter_defs() {
        if !matches!(
            data.kind,
            shiba_hir::DefKind::Struct | shiba_hir::DefKind::Enum
        ) {
            continue;
        }
        if !shiba_typeck::in_std(&ctxt, id) {
            continue;
        }
        let Some(adt) = ctxt.adt_def(id) else {
            continue;
        };
        let mut holds = false;
        let mut stack: Vec<shiba_types::Ty> = adt
            .variants
            .iter()
            .flat_map(|variant| variant.fields.iter().map(|field| field.ty))
            .collect();
        while let Some(ty) = stack.pop() {
            match tcx.kind(ty) {
                shiba_types::TyKind::Ptr(shiba_ast::Mutability::Mut, _)
                | shiba_types::TyKind::Ref(_, shiba_ast::Mutability::Mut, _)
                | shiba_types::TyKind::FnPtr(..)
                | shiba_types::TyKind::Dyn(..) => holds = true,
                shiba_types::TyKind::Adt(inner, _) => {
                    let name = tcx.def_name(inner);
                    if shiba_typeck::INVARIANT_BY_NAME
                        .iter()
                        .any(|part| name.as_str().contains(part))
                    {
                        holds = true;
                    }
                }
                _ => {}
            }
            stack.extend(ty.walk(tcx));
        }
        // Only a type with a parameter can vary at all: with none, there is
        // nothing for a caller to pass a shorter lifetime as.
        if ctxt.generics_of(id).params.is_empty() {
            continue;
        }
        rows.push((
            tcx.def_name(id).as_str().to_string(),
            holds,
            shiba_typeck::invariant_std(&ctxt, id),
        ));
    }
    rows.sort();
    assert!(
        rows.len() > 50,
        "only {} std ADTs found; the std did not load",
        rows.len()
    );

    // Report every type that holds mutability, with
    // Rust's variance and, when covariant, why that is sound.
    for (name, holds, invariant) in &rows {
        if *holds {
            let why = shiba_typeck::OWNS_POINTEE
                .iter()
                .find(|(listed, _)| listed == name)
                .map_or("", |(_, why)| *why);
            println!("{name}: holds_mut invariant={invariant} {why}");
        }
    }

    let unlisted: Vec<&str> = rows
        .iter()
        .filter(|(name, holds, invariant)| {
            *holds
                && !*invariant
                && !shiba_typeck::OWNS_POINTEE
                    .iter()
                    .any(|(listed, _)| listed == name)
        })
        .map(|(name, _, _)| name.as_str())
        .collect();
    assert!(
        unlisted.is_empty(),
        "std types that hold mutability and are covariant with no allow-list entry: {unlisted:?}"
    );

    // An entry is stale when the type it names is gone from std. Whether it is
    // still covariant cannot be checked here: being listed is what makes
    // `invariant` answer `false` for it, so asking would be circular. The
    // entries' variances were checked against rustc by hand; `JoinHandle` and
    // `Peekable` were removed for exactly that reason.
    let stale: Vec<&str> = shiba_typeck::OWNS_POINTEE
        .iter()
        .filter(|(listed, _)| !rows.iter().any(|(name, _, _)| name == listed))
        .map(|(listed, _)| *listed)
        .collect();
    assert!(
        stale.is_empty(),
        "allow-list entries whose std type is gone: {stale:?}"
    );
}

const FRONT_A: &str = "\
pub struct Point {
    x: i32
    y: i32
}

impl Point {
    pub fn new(x: i32, y: i32) -> Point {
        return Point { x: x, y: y }
    }

    pub fn sum(self) -> i32 {
        SUM
    }
}

pub fn apply<F>(f: F, v: i32) -> i32 where F: Fn(i32) -> i32 {
    f(v)
}

pub fn first(v: i32) -> i32 {
    FIRST
}

const BASE: i32 = 40

pub fn later(v: i32) -> i32 {
    let add = fn(y: i32) -> i32 { return y + v }
    apply(add, BASE)
}
";

const FRONT_B: &str = "\
pub fn run(n: i32) -> i32 {
    RUN
}
EXTRA
const STEP: i32 = 2

pub fn tail(n: i32) -> i32 {
    let twice = fn(y: i32) -> i32 { return y * STEP }
    a::apply(twice, n)
}
";

const FRONT_MAIN: &str = "\
fn main() {
    let p = a::Point::new(1, 2)
    println(\"{} {} {}\", p.sum(), a::first(3), a::later(4))
    println(\"{} {}\", b::run(5), b::tail(6))
}
";

/// Diagnostics, the program's stdout, the HIR and context digests, and the
/// resident state.
type S6Build = (
    String,
    Option<String>,
    Option<(String, String)>,
    Option<crate::Resident>,
);

/// One build of the resident-front-end package in `dir`: its rendered diagnostics, what the
/// program printed, the HIR and global context digests, and what the
/// resident state reused.
fn front_build(
    dir: &Path,
    [sum, first, run, extra]: [&str; 4],
    resident: Option<crate::Resident>,
) -> S6Build {
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("create src");
    let a = FRONT_A.replace("SUM", sum).replace("FIRST", first);
    let b = FRONT_B.replace("RUN", run).replace("EXTRA", extra);
    for (name, text) in [("a", a.as_str()), ("b", &b), ("main", FRONT_MAIN)] {
        let path = src.join(format!("{name}.shiba"));
        if fs::read_to_string(&path).ok().as_deref() != Some(text) {
            fs::write(&path, text).expect("write a source");
        }
    }
    let mut package = PackageSource::load("app", dir).expect("load the package");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let options = Options {
        emit: Emit::Exe,
        incremental: true,
        std_path: Some(std_path),
        ..options(dir)
    };
    let mut session = Session::with_resident(options, resident);
    let result = session.compile_package(&package);
    let diagnostics = session
        .render_diagnostics()
        .replace(&dir.display().to_string(), "<dir>");
    let run = result
        .ok()
        .and_then(|artifacts| artifacts.output)
        .map(|exe| {
            let output = Command::new(exe).output().expect("run the program");
            String::from_utf8_lossy(&output.stdout).to_string()
        });
    let digest = session.front_digest.take();
    // The resident's graph and body keys are a fresh computation's.
    if let Some((kept, fresh)) = session.front_keys.take() {
        let differ = kept.lines().zip(fresh.lines()).find(|(a, b)| a != b);
        assert!(kept == fresh, "the resident's keys differ: {differ:?}");
    }
    let resident = session.take_resident();
    drop(session);
    if let Some(resident) = &resident {
        drop(resident.take_graves());
    }
    (diagnostics, run, digest, resident)
}

/// One `check` of `files` in `dir`: the rendered diagnostics, the
/// incremental stats and the resident state.
fn verdict_check(
    dir: &Path,
    files: &[(&str, &str)],
    resident: Option<crate::Resident>,
) -> (String, IncrementalStats, Option<crate::Resident>) {
    verdict_check_strict(dir, files, resident, false)
}

/// [`verdict_check`], `--strict` when `strict`.
fn verdict_check_strict(
    dir: &Path,
    files: &[(&str, &str)],
    resident: Option<crate::Resident>,
    strict: bool,
) -> (String, IncrementalStats, Option<crate::Resident>) {
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("create src");
    for (name, text) in files {
        let path = src.join(format!("{name}.shiba"));
        if fs::read_to_string(&path).ok().as_deref() != Some(*text) {
            fs::write(&path, text).expect("write a source");
        }
    }
    let mut package = PackageSource::load("app", dir).expect("load the package");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let options = Options {
        emit: Emit::Check,
        incremental: resident.is_some(),
        replay: true,
        std_path: Some(std_path),
        strict,
        ..options(dir)
    };
    let mut session = Session::with_resident(options, resident);
    let _ = session.compile_package(&package);
    let diagnostics = session
        .render_diagnostics()
        .replace(&dir.display().to_string(), "<dir>");
    let stats = session.incremental_stats();
    let resident = session.take_resident();
    drop(session);
    if let Some(resident) = &resident {
        drop(resident.take_graves());
    }
    (diagnostics, stats, resident)
}

/// A file deleted between builds leaves every resident table.
#[test]
fn a_resident_drops_a_deleted_file_from_every_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    let main = "fn main() {}\n";
    let gone = "pub fn gone() -> i32 {\n    1\n}\n";
    let files = [("main", main), ("gone", gone)];
    let (_, _, resident) = verdict_check(dir.path(), &files, Some(crate::Resident::new()));
    let resident = resident.expect("a resident");
    let path = dir.path().join("src/gone.shiba");
    assert!(resident.tracks(&path), "the first build kept no entry");
    assert!(resident.keys.has_file("gone.shiba"), "no keys for it");
    fs::remove_file(&path).expect("delete the module");
    let (_, _, resident) = verdict_check(dir.path(), &files[..1], Some(resident));
    let resident = resident.expect("a resident");
    assert!(!resident.tracks(&path), "a deleted file is still resident");
    assert!(!resident.keys.has_file("gone.shiba"), "its keys remain");
    assert!(resident.tracks(&dir.path().join("src/main.shiba")));
}

/// Between builds a settled resident holds one AST per unchanged file,
/// its expansion, and a body edit after that still reuses the front end and
/// reports what a clean build does.
#[test]
fn a_settled_resident_holds_one_ast_per_file_and_still_reuses_its_front() {
    let dir = tempfile::tempdir().expect("tempdir");
    let util = |body: &str| format!("pub fn f(x: i32) -> i32 {{\n    {body}\n}}\n");
    let main = "fn main() {\n    let _ = util::f(1)\n}\n";
    let first = util("return x + 1");
    let files = [("main", main), ("util", first.as_str())];
    let (_, _, resident) = verdict_check(dir.path(), &files, Some(crate::Resident::new()));
    let mut resident = resident.expect("a resident");
    let before = resident.held();
    resident.settle();
    let held = resident.held();
    assert!(held.expanded_bytes > 0, "nothing absorbed: {held:?}");
    assert!(
        held.parsed_bytes * 10 < before.parsed_bytes,
        "the raw parses are still held beside their expansions: {before:?} -> {held:?}"
    );
    let edited = util("let s: i32 = \"x\"\n    return x + 2");
    let files = [("main", main), ("util", edited.as_str())];
    let (diagnostics, _, resident) = verdict_check(dir.path(), &files, Some(resident));
    let stats = resident.expect("a resident").stats();
    assert!(
        stats.resolve_reused,
        "a body edit lost the front: {stats:?}"
    );
    let clean = tempfile::tempdir().expect("tempdir");
    let (fresh, _, _) = verdict_check(clean.path(), &files, None);
    assert_eq!(diagnostics, fresh);
    assert!(
        diagnostics.contains("E0"),
        "the edit's type error: {diagnostics}"
    );
}

/// A `--strict` build reads every file's raw parse, so a
/// resident keeps them rather than parse every file again next time.
#[test]
fn a_settled_strict_resident_keeps_its_raw_parses() {
    let dir = tempfile::tempdir().expect("tempdir");
    let files = [("main", "fn main() {\n    let _ = 1\n}\n")];
    let (_, _, resident) =
        verdict_check_strict(dir.path(), &files, Some(crate::Resident::new()), true);
    let mut resident = resident.expect("a resident");
    let before = resident.held();
    resident.settle();
    let held = resident.held();
    assert!(held.expanded_bytes > 0, "nothing absorbed: {held:?}");
    assert_eq!(
        held.parsed_bytes, before.parsed_bytes,
        "a strict parse was shed"
    );
}

/// Live RSS after N cycles that add and delete modules.
/// `cargo test -p shiba_driver --lib -- --ignored --nocapture rss_over`.
#[test]
#[ignore = "measurement"]
fn rss_over_rebuild_cycles_that_delete_modules() {
    let rss = || {
        let out = Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .expect("ps");
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u64>()
            .unwrap_or(0)
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let body: String = (0..400)
        .map(|k| format!("pub fn f{k}(x: i32) -> i32 {{\n    return x + {k}\n}}\n"))
        .collect();
    let mut resident = Some(crate::Resident::new());
    let start = rss();
    for cycle in 0..40 {
        let names: Vec<String> = (0..10).map(|k| format!("m{cycle}_{k}")).collect();
        let mut files: Vec<(&str, &str)> = vec![("main", "fn main() {}\n")];
        files.extend(names.iter().map(|n| (n.as_str(), body.as_str())));
        let (_, _, kept) = verdict_check(dir.path(), &files, resident.take());
        resident = kept;
        for name in &names {
            fs::remove_file(dir.path().join(format!("src/{name}.shiba"))).expect("delete");
        }
        if cycle % 10 == 9 {
            let held = resident.as_ref().expect("resident").held();
            let stale = (0..=cycle)
                .flat_map(|c| (0..10).map(move |k| format!("src/m{c}_{k}.shiba")))
                .filter(|n| {
                    resident
                        .as_ref()
                        .expect("resident")
                        .tracks(&dir.path().join(n))
                })
                .count();
            println!(
                "cycle {} rss_kb {} files {} text_bytes {} stale_paths {stale}",
                cycle + 1,
                rss(),
                held.files,
                held.text_bytes
            );
        }
    }
    println!("start_kb {start}");
}

/// A resident check takes the verdict of each body whose key the last
/// build held from that build, and still reports what a fresh check does: an
/// edited body's new warning or error, a warning in an unchanged file, and a
/// caller's warning after its callee's signature changed.
#[test]
fn a_resident_reuses_body_verdicts_and_reports_new_diagnostics() {
    let a = "\
ATTR
pub fn helper() -> i32 {
    1
}

pub fn warned(x: bool) {
    match x {
        _ => { return }
        true => { return }
    }
}

pub fn quiet() -> i32 {
    2
}
";
    let b = "\
pub fn caller() -> i32 {
    a::helper()
    3
}

pub fn edited() -> i32 {
    EDIT
}
";
    let main = "fn main() {\n    a::warned(b::edited() == b::caller() + a::quiet())\n}\n";
    let unreachable = "let x = true\n    match x {\n        _ => { return 1 }\n        true => { return 2 }\n    }";
    let other = unreachable.replace("return 2", "return 3");
    let other = other.as_str();
    // Each version: `helper`'s attribute, `edited`'s body, and a code the
    // report must hold, if any.
    let versions = [
        ("", "4", None),
        ("", unreachable, Some("W0001")),
        ("", "let x: i32 = true\n    x", Some("error")),
        ("#[must_use]", "4", Some("W0004")),
        ("", "5", None),
        // Unchanged: a replay, after which the next edit still reuses.
        ("", "5", None),
        ("", "6", None),
        ("", unreachable, Some("W0001")),
        // An error before the bodies leaves the edited body's check
        // untrusted, so the next build checks it again.
        (
            "pub fn broken() -> Missing {\n    1\n}\n",
            other,
            Some("W0001"),
        ),
        ("", other, Some("W0001")),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let mut resident = Some(crate::Resident::new());
    let mut base = 0;
    for (index, (attr, edit, code)) in versions.into_iter().enumerate() {
        let files = [
            ("a", a.replace("ATTR", attr)),
            ("b", b.replace("EDIT", edit)),
            ("main", main.to_string()),
        ];
        let files: Vec<(&str, &str)> = files.iter().map(|(n, t)| (*n, t.as_str())).collect();
        let (report, stats, kept) = verdict_check(dir.path(), &files, resident.take());
        resident = kept;
        let fresh = tempfile::tempdir().expect("tempdir");
        let (clean, _, _) = verdict_check(fresh.path(), &files, None);
        assert_eq!(report, clean, "version {index}");
        assert!(report.contains("W0001"), "version {index}: {report}");
        // The unchanged file's warning, and the edit's on top of it.
        let count = |code: &str| report.matches(code).count();
        if index == 0 {
            base = count("W0001");
        }
        if let Some(code) = code {
            let floor = if code == "W0001" { base } else { 0 };
            assert!(
                count(code) > floor,
                "version {index}: no new {code}: {report}"
            );
        }
        if stats.replayed {
            assert_eq!(index, 5, "{stats:?}");
        } else if index > 0 {
            assert!(stats.verdicts_reused > 0, "version {index}: {stats:?}");
        }
    }
}

/// A replay of an unchanged warning takes its restored diagnostics
/// from the resident's cache, and an edited file's new warning is still
/// reported.
#[test]
fn a_resident_takes_restored_warnings_and_reports_a_new_one() {
    let a = "\
pub fn warned(x: bool) {
    match x {
        _ => { return }
        true => { return }
    }
}

pub fn quiet() -> i32 {
    2
}
";
    let b = "pub fn edited() -> i32 {\n    EDIT\n}\n";
    let main = "fn main() {\n    a::warned(b::edited() + a::quiet() == 0)\n}\n";
    let first = b.replace("EDIT", "3");
    let files = [("a", a), ("b", first.as_str()), ("main", main)];
    let dir = tempfile::tempdir().expect("tempdir");
    let (report, _, kept) = verdict_check(dir.path(), &files, Some(crate::Resident::new()));
    let mut resident = Some(kept.expect("a resident"));
    assert!(
        report.contains("W0001"),
        "the first build reports the warning: {report}"
    );
    // A body edit elsewhere: the unchanged body's warning is replayed, and
    // its restored diagnostics fill the cache.
    let edited = b.replace("EDIT", "4");
    let files2 = [("a", a), ("b", edited.as_str()), ("main", main)];
    let (report, stats, kept) = verdict_check(dir.path(), &files2, resident.take());
    resident = kept;
    assert!(
        report.contains("W0001"),
        "the replayed warning is reported: {report}"
    );
    assert_eq!(
        stats.restored_made, 1,
        "the first restore fills the cache: {stats:?}"
    );
    assert_eq!(
        stats.restored_reused, 0,
        "the first restore has no cache to hit: {stats:?}"
    );
    // A second edit elsewhere: the restored diagnostics come from the cache.
    let edited2 = b.replace("EDIT", "5");
    let files2b = [("a", a), ("b", edited2.as_str()), ("main", main)];
    let (report, stats, kept) = verdict_check(dir.path(), &files2b, resident.take());
    resident = kept;
    assert!(
        report.contains("W0001"),
        "the replayed warning is reported: {report}"
    );
    assert_eq!(
        stats.restored_reused, 1,
        "the restored warning is taken from the cache: {stats:?}"
    );
    assert_eq!(stats.restored_made, 0, "the cache missed: {stats:?}");
    // An edit that moves the warned body's start changes the key: the cache
    // is not taken, and the warning is restored again.
    let moved = format!("// a comment line\n{a}");
    let edited3 = b.replace("EDIT", "6");
    let files2c = [
        ("a", moved.as_str()),
        ("b", edited3.as_str()),
        ("main", main),
    ];
    let (report, stats, kept) = verdict_check(dir.path(), &files2c, resident.take());
    resident = kept;
    assert!(
        report.contains("W0001"),
        "the moved body's warning is reported: {report}"
    );
    assert_eq!(
        stats.restored_reused, 0,
        "a moved body's start is a new key: {stats:?}"
    );
    assert_eq!(
        stats.restored_made, 1,
        "the moved body's warning is restored again: {stats:?}"
    );
    // An edit that adds a NEW warning to the edited file reports it.
    let with_new = "pub fn edited() -> i32 {\n    let x = true\n    match x {\n        _ => { return 1 }\n        true => { return 2 }\n    }\n}\n";
    let files3 = [("a", a), ("b", with_new), ("main", main)];
    let (report, _, _) = verdict_check(dir.path(), &files3, resident);
    assert!(
        report.contains("W0001"),
        "the new warning is reported: {report}"
    );
    assert!(
        report.matches("W0001").count() > 1,
        "both warnings are reported: {report}"
    );
}

/// A first build whose bodies intern many types (a test build's) must
/// not make the next body edit rebuild the global context.
#[test]
fn a_resident_reuses_global_after_a_build_that_interned_many_types() {
    let heavy: String = (1..=3000)
        .map(|k| format!("let a{k} = [0; {k}]\n    "))
        .collect::<String>()
        + "return n";
    let versions = [
        (
            ["return self.x + self.y", "return v + 1", heavy.as_str(), ""],
            false,
        ),
        (
            ["return self.x + self.y", "return v + 2", heavy.as_str(), ""],
            true,
        ),
        (
            ["return self.x + self.y", "return v + 3", heavy.as_str(), ""],
            true,
        ),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let mut resident = Some(crate::Resident::new());
    for (index, (version, global)) in versions.into_iter().enumerate() {
        let (diagnostics, run, _, kept) = front_build(dir.path(), version, resident.take());
        let stats = kept.as_ref().expect("the resident state").stats();
        resident = kept;
        let fresh = tempfile::tempdir().expect("tempdir");
        let (clean_diagnostics, clean_run, _, _) = front_build(fresh.path(), version, None);
        assert_eq!(diagnostics, clean_diagnostics, "version {index}");
        assert_eq!(run, clean_run, "version {index}");
        assert_eq!(stats.global_reused, global, "version {index}: {stats:?}");
    }
}

/// A resident computes the body keys of the owners an edit changed or
/// whose names' items did, takes the rest, and equals a fresh computation
/// (asserted in `front_build`).
#[test]
fn a_resident_takes_the_body_keys_of_unchanged_owners() {
    let sum = "return self.x + self.y";
    let local = "fn local(x: i32) -> i32 {\n        return x * 3\n    }\n    return local(n)";
    let call = "return helper(n)";
    let helper = "pub fn helper(n: i32) -> i32 {\n    return n\n}\n";
    let renamed = "pub fn helper(m: i32) -> i32 {\n    return m\n}\n";
    // Each version and how many owners' keys it computes.
    let versions: [([&str; 4], Option<usize>); 6] = [
        ([sum, "return v + 1", "return n", ""], None),
        // A body edit.
        ([sum, "return v + 2", "return n", ""], Some(1)),
        // A local item, moving every later body.
        ([sum, "return v + 2", local, ""], Some(1)),
        // An added item and its caller.
        ([sum, "return v + 2", call, helper], Some(2)),
        // A signature edit: its caller's key changes too.
        ([sum, "return v + 2", call, renamed], Some(2)),
        ([sum, "return v + 1", call, renamed], Some(1)),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let mut resident = Some(crate::Resident::new());
    for (index, (version, computed)) in versions.into_iter().enumerate() {
        let (diagnostics, run, _, kept) = front_build(dir.path(), version, resident.take());
        assert!(run.is_some(), "version {index}: {diagnostics}");
        let stats = kept.as_ref().expect("the resident state").stats();
        resident = kept;
        match computed {
            Some(computed) => assert_eq!(stats.keys_computed, computed, "version {index}"),
            None => assert!(stats.keys_computed > 100, "version {index}: {stats:?}"),
        }
    }
}

/// A body edit that adds or drops a local `fn` or `const` keeps the
/// global context and lowers only the edited file's signatures.
#[test]
fn a_resident_keeps_global_when_bodies_add_local_items() {
    let sum = "return self.x + self.y";
    let first = "return v + 1";
    let run = "return n";
    let local = "fn local(x: i32) -> i32 {\n        return x * 3\n    }\n    return local(n)";
    let generic = "fn pick<T>(x: T) -> T {\n        return x\n    }\n    \
                   const K: i32 = 5\n    \
                   let inc = fn(y: i32) -> i32 { return y + K }\n    \
                   return pick(inc(v))";
    // Named as `a::first`: the first `fn first` stays that one.
    let shadow = "fn first(x: i32) -> i32 {\n        return x - 1\n    }\n    return first(n)";
    let adt = "struct W {\n        v: i32\n    }\n    \
               impl W {\n        fn get(&self) -> i32 {\n            return self.v\n        }\n    }\n    \
               return W { v: n }.get()";
    let wide = adt
        .replace("v: i32", "v: i64")
        .replace("self.v\n", "self.v as i32\n");
    let wide = wide.replace("v: n }", "v: n as i64 }");
    let body = wide.replace("self.v as i32", "self.v as i32 + 1");
    // Each version, whether the global context is reused, and how many
    // files' signatures are lowered, if the package is reused.
    let versions: [([&str; 4], bool, Option<usize>); 10] = [
        ([sum, first, run, ""], false, None),
        ([sum, first, local, ""], true, Some(1)),
        // Every later body moves.
        ([sum, generic, local, ""], true, Some(1)),
        ([sum, first, shadow, ""], true, Some(2)),
        ([sum, "return v + 2", run, ""], true, Some(2)),
        // A block's types are the package's items, bodies and all.
        ([sum, first, adt, ""], false, None),
        ([sum, first, &wide, ""], false, None),
        ([sum, first, &body, ""], false, None),
        ([sum, first, run, ""], false, None),
        ([sum, generic, run, ""], true, Some(1)),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let mut resident = Some(crate::Resident::new());
    for (index, (version, global, signatures)) in versions.into_iter().enumerate() {
        let (diagnostics, run, digest, kept) = front_build(dir.path(), version, resident.take());
        let stats = kept.as_ref().expect("the resident state").stats();
        resident = kept;
        let fresh = tempfile::tempdir().expect("tempdir");
        let (clean_diagnostics, clean_run, clean_digest, _) =
            front_build(fresh.path(), version, None);
        assert_eq!(diagnostics, clean_diagnostics, "version {index}");
        assert_eq!(run, clean_run, "version {index}");
        assert!(run.is_some(), "version {index}: {diagnostics}");
        let (hir, ctxt) = digest.expect("a front end");
        let (clean_hir, clean_ctxt) = clean_digest.expect("a front end");
        assert!(hir == clean_hir, "version {index}: the HIR differs");
        assert!(
            ctxt == clean_ctxt,
            "version {index}: the global context differs"
        );
        assert_eq!(
            stats.resolve_reused,
            signatures.is_some(),
            "version {index}: {stats:?}"
        );
        assert_eq!(stats.global_reused, global, "version {index}: {stats:?}");
        assert_eq!(
            stats.signatures_lowered,
            signatures.unwrap_or(0),
            "version {index}: {stats:?}"
        );
    }
}

/// One such build beside a clean one: whether the global context was reused,
/// and whether the diagnostics, output, HIR and context all matched.
fn front_against_clean(
    dir: &Path,
    version: [&str; 4],
    resident: Option<crate::Resident>,
) -> (bool, bool, String, Option<crate::Resident>) {
    let (diagnostics, run, digest, kept) = front_build(dir, version, resident);
    let global = kept
        .as_ref()
        .expect("the resident state")
        .stats()
        .global_reused;
    let fresh = tempfile::tempdir().expect("tempdir");
    let clean = front_build(fresh.path(), version, None);
    let same = (&diagnostics, &run, &digest) == (&clean.0, &clean.1, &clean.2);
    (global, same, diagnostics, kept)
}

const HELPER_SOURCE: &str = "pub fn helper(n: i32) -> i32 {\n    return n\n}\n";

/// A body edit, a body's `static` among its locals, keeps the global
/// context; an edit to any file's interface rebuilds it; each matches a
/// clean build.
#[test]
fn a_resident_keeps_global_across_body_statics_and_rebuilds_on_interface_edits() {
    let (sum, first) = ("return self.x + self.y", "return v + 1");
    let call = "return helper(n)";
    let statics = "static K: i32 = 3\n    return n + K";
    let unsync = "static P: *const i32 = 0 as *const i32\n    return n";
    let wide = HELPER_SOURCE.replace("-> i32", "-> i64");
    let added = format!("{HELPER_SOURCE}\npub fn extra() -> i32 {{\n    return 1\n}}\n");
    let import = format!("use a::Point\n\n{HELPER_SOURCE}");
    let test_item =
        format!("{HELPER_SOURCE}\n#[cfg(test)]\nfn probe() -> i32 {{\n    return 1\n}}\n");
    // Each version and whether the global context is reused.
    let versions: [([&str; 4], bool); 11] = [
        ([sum, first, call, HELPER_SOURCE], false),
        // 1: a body edit in a leaf; a body `static` came.
        ([sum, first, statics, HELPER_SOURCE], true),
        ([sum, "return v + 2", statics, HELPER_SOURCE], true),
        // One that is not `Sync`: E0747, as a clean build reports it.
        ([sum, first, unsync, HELPER_SOURCE], false),
        ([sum, first, statics, HELPER_SOURCE], false),
        ([sum, first, call, HELPER_SOURCE], true),
        // 2: a signature edit in a leaf: its caller mismatches now.
        ([sum, first, call, &wide], false),
        ([sum, first, call, HELPER_SOURCE], false),
        // 3: an added item; 4: an added `use`; 5: a `#[cfg(test)]` item.
        ([sum, first, call, &added], false),
        ([sum, first, call, &import], false),
        ([sum, first, call, &test_item], false),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let mut resident = Some(crate::Resident::new());
    for (index, (version, want)) in versions.into_iter().enumerate() {
        let (global, same, diagnostics, kept) = front_against_clean(dir.path(), version, resident);
        resident = kept;
        assert!(
            same,
            "version {index}: differs from a clean build: {diagnostics}"
        );
        assert_eq!(global, want, "version {index}: {diagnostics}");
    }
}

/// The negative: with interfaces compared by length only, a signature
/// edit reuses the global context and the build differs from a clean one.
#[test]
fn a_wrong_global_key_differs_from_a_clean_build() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            crate::incremental::WRONG_KEY.set(false);
        }
    }
    let _reset = Reset;
    let (sum, first, call) = ("return self.x + self.y", "return v + 1", "return helper(n)");
    let wide = HELPER_SOURCE.replace("-> i32", "-> i64");
    let dir = tempfile::tempdir().expect("tempdir");
    let resident = Some(crate::Resident::new());
    let (_, same, _, resident) =
        front_against_clean(dir.path(), [sum, first, call, HELPER_SOURCE], resident);
    assert!(same);
    crate::incremental::WRONG_KEY.set(true);
    let (global, same, diagnostics, _) =
        front_against_clean(dir.path(), [sum, first, call, &wide], resident);
    assert!(
        global && !same,
        "the wrong key went unnoticed: {diagnostics}"
    );
}

#[test]
fn a_resident_front_end_matches_a_clean_one_after_body_edits() {
    let sum = "return self.x + self.y";
    let first = "return v + 1";
    let run = "return n";
    let closures = "let f = fn(z: i32) -> i32 { return z + 1 }\n        \
                    let g = fn(z: i32) -> i32 { return z * 3 }\n        \
                    return apply(g, apply(f, self.x + self.y))";
    let local = "fn local(x: i32) -> i32 {\n        return x * 3\n    }\n    return local(n)";
    let extra = "\npub fn extra() -> i32 {\n    1\n}\n";
    // Each version, and whether its package and global context are reused.
    let versions: [([&str; 4], bool, Option<bool>); 10] = [
        ([sum, first, run, ""], false, Some(false)),
        // Longer and shorter bodies: later items in both files move.
        (
            [
                "let total = self.x + self.y\n        return total * 1",
                first,
                "return n + 100",
                "",
            ],
            true,
            Some(true),
        ),
        // A closure added: every later body is lowered again.
        (
            [
                sum,
                "let inc = fn(y: i32) -> i32 { return y + 1 }\n    return apply(inc, v)",
                run,
                "",
            ],
            true,
            None,
        ),
        // The closure removed, and a local item added (kept).
        ([sum, "return v + 2", local, ""], true, Some(true)),
        // A type error inside a body.
        (
            [sum, first, "let s: i32 = \"x\"\n    return n", ""],
            true,
            Some(true),
        ),
        // A name that does not resolve inside a body.
        ([sum, "return missing(v)", run, ""], true, None),
        ([closures, "return v + 3", run, ""], true, None),
        // Two closures in one body traded for one elsewhere.
        (
            [
                sum,
                "return v + 3",
                "return a::apply(fn(y: i32) -> i32 { return y - 1 }, n)",
                "",
            ],
            true,
            None,
        ),
        // A new item: nothing is reused.
        ([sum, first, run, extra], false, Some(false)),
        ([sum, "return v * 7", run, extra], true, Some(true)),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let mut resident = Some(crate::Resident::new());
    for (index, (version, reused, global)) in versions.into_iter().enumerate() {
        let (diagnostics, run, digest, kept) = front_build(dir.path(), version, resident.take());
        let stats = kept.as_ref().expect("the resident state").stats();
        resident = kept;
        let fresh = tempfile::tempdir().expect("tempdir");
        let (clean_diagnostics, clean_run, clean_digest, _) =
            front_build(fresh.path(), version, None);
        assert_eq!(diagnostics, clean_diagnostics, "version {index}");
        assert_eq!(run, clean_run, "version {index}");
        let (hir, ctxt) = digest.expect("a front end");
        let (clean_hir, clean_ctxt) = clean_digest.expect("a front end");
        assert!(hir == clean_hir, "version {index}: the HIR differs");
        assert!(
            ctxt == clean_ctxt,
            "version {index}: the global context differs"
        );
        assert_eq!(stats.resolve_reused, reused, "version {index}: {stats:?}");
        if let Some(global) = global {
            assert_eq!(stats.global_reused, global, "version {index}: {stats:?}");
        }
    }
}

/// What one build of the `import c` package found, and whether it
/// replayed the last build's report.
type CImportBuild = (String, Option<String>, bool, Option<crate::Resident>);

/// One build of a package with `import c`: the rendered diagnostics, what the
/// program printed, and the resident state. The header, its C source and the
/// root module are `header`, `source` and `root`.
fn c_import_build(
    dir: &Path,
    header: &str,
    source: &str,
    root: &str,
    resident: Option<crate::Resident>,
) -> CImportBuild {
    let src = dir.join("src");
    fs::create_dir_all(src.join("c")).expect("create src/c");
    fs::create_dir_all(dir.join("include")).expect("create include");
    for (path, text) in [
        (dir.join("include/clib.h"), header),
        (src.join("c/clib.c"), source),
        (src.join("main.shiba"), root),
    ] {
        if fs::read_to_string(&path).ok().as_deref() != Some(text) {
            fs::write(&path, text).expect("write a source");
        }
    }
    let mut package = PackageSource::load("app", dir).expect("load the package");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let options = Options {
        emit: Emit::Exe,
        incremental: true,
        replay: true,
        std_path: Some(std_path),
        c_deps: vec![shiba_pkg::CDep {
            name: String::from("clib"),
            header: String::from("clib.h"),
            sources: vec![PathBuf::from("src/c/clib.c")],
            include: vec![PathBuf::from("include")],
            link: Vec::new(),
            static_libs: Vec::new(),
            pkg_config: None,
            feature: None,
        }],
        ..options(dir)
    };
    let mut session = Session::with_resident(options, resident);
    let result = session.compile_package(&package);
    let diagnostics = session
        .render_diagnostics()
        .replace(&dir.display().to_string(), "<dir>");
    let run = result
        .ok()
        .and_then(|artifacts| artifacts.output)
        .map(|exe| {
            let output = Command::new(exe).output().expect("run the program");
            String::from_utf8_lossy(&output.stdout).to_string()
        });
    let replayed = session.incremental_stats().replayed;
    let resident = session.take_resident();
    drop(session);
    if let Some(resident) = &resident {
        drop(resident.take_graves());
    }
    (diagnostics, run, replayed, resident)
}

/// A package with `import c` reuses its front end when only bodies
/// changed, and never when a header changed what the bindings hold.
#[test]
fn a_resident_front_end_is_reused_across_an_import_c_package() {
    let header = |base: i32, extra: bool| {
        format!(
            "#ifndef CLIB_H\n#define CLIB_H\n#define BASE {base}\n\
             int clib_add(int a, int b);\n{}\n#endif\n",
            if extra { "int clib_extra(int a);" } else { "" }
        )
    };
    let source = |extra: bool| {
        format!(
            "#include \"clib.h\"\n\nint clib_add(int a, int b) {{ return a + b + BASE; }}\n{}",
            if extra {
                "int clib_extra(int a) { return a * BASE; }\n"
            } else {
                ""
            }
        )
    };
    // The first two versions are the same program with a different body.
    let plain = "\
import c \"clib.h\" as clib

pub fn add(a: i32, b: i32) -> i32 {
    unsafe { clib::clib_add(a, b) }
}

fn main() {
    println(\"{} {}\", clib::BASE, add(1, 2))
}
";
    let edited = "\
import c \"clib.h\" as clib

pub fn add(a: i32, b: i32) -> i32 {
    let total = unsafe { clib::clib_add(a, b) }
    total
}

fn main() {
    println(\"{} {}\", clib::BASE, add(1, 2))
}
";
    let calls_extra = "\
import c \"clib.h\" as clib

pub fn add(a: i32, b: i32) -> i32 {
    let total = unsafe { clib::clib_add(a, b) }
    total
}

fn main() {
    let extra = unsafe { clib::clib_extra(3) }
    println(\"{} {} {}\", clib::BASE, add(1, 2), extra)
}
";
    let calls_extra_edited = calls_extra.replace(
        "    let total = unsafe { clib::clib_add(a, b) }\n    total",
        "    let total = unsafe { clib::clib_add(a, b) }\n    total + 1",
    );
    // Each version: its header, its C source, its root module, and whether the
    // package and the global context are reused.
    let versions: [(String, String, String, bool, bool); 5] = [
        (
            header(10, false),
            source(false),
            plain.to_string(),
            false,
            false,
        ),
        // A body edit: the generated bindings are unchanged.
        (
            header(10, false),
            source(false),
            edited.to_string(),
            true,
            true,
        ),
        // A function added to the header: a new definition, so no reuse.
        (
            header(10, true),
            source(true),
            calls_extra.to_string(),
            false,
            false,
        ),
        // A `#define` with a new value: the same definitions, other text, so
        // reuse would serve the old bindings. The program prints `BASE`.
        (
            header(20, true),
            source(true),
            calls_extra.to_string(),
            false,
            false,
        ),
        // A body edit again, on top of the new bindings.
        (
            header(20, true),
            source(true),
            calls_extra_edited,
            true,
            true,
        ),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let mut resident = Some(crate::Resident::new());
    for (index, (header, source, root, reused, global)) in versions.into_iter().enumerate() {
        let (diagnostics, run, _, kept) =
            c_import_build(dir.path(), &header, &source, &root, resident.take());
        let stats = kept.as_ref().expect("the resident state").stats();
        resident = kept;
        let fresh = tempfile::tempdir().expect("tempdir");
        let (clean_diagnostics, clean_run, _, _) =
            c_import_build(fresh.path(), &header, &source, &root, None);
        assert_eq!(diagnostics, clean_diagnostics, "version {index}");
        assert_eq!(run, clean_run, "version {index}");
        assert_eq!(stats.resolve_reused, reused, "version {index}: {stats:?}");
        assert_eq!(stats.global_reused, global, "version {index}: {stats:?}");
    }
}

/// A resident session answers an unchanged package with the replay
/// path, and with the report a fresh build gives.
#[test]
fn a_resident_build_replays_an_unchanged_package() {
    let header = "#ifndef CLIB_H\n#define CLIB_H\n#define BASE 10\n\
                  int clib_add(int a, int b);\n#endif\n";
    let source = "#include \"clib.h\"\n\nint clib_add(int a, int b) { return a + b + BASE; }\n";
    let root = "\
import c \"clib.h\" as clib

pub fn add(a: i32, b: i32) -> i32 {
    unsafe { clib::clib_add(a, b) }
}

fn main() {
    println!(\"{} {}\", clib::BASE, add(1, 2))
}
";
    let dir = tempfile::tempdir().expect("tempdir");
    // The first build has nothing to replay, and leaves the record.
    let (diagnostics, run, replayed, kept) = c_import_build(
        dir.path(),
        header,
        source,
        root,
        Some(crate::Resident::new()),
    );
    assert!(!replayed, "nothing to replay yet");
    // Nothing changed: the second build replays rather than run the front end.
    let (again, again_run, replayed, _) = c_import_build(dir.path(), header, source, root, kept);
    assert!(replayed, "the unchanged package did not replay");
    assert_eq!(again, diagnostics);
    assert_eq!(again_run, run);
    // A fresh build gives the same report, so a replay loses no diagnostic.
    let fresh = tempfile::tempdir().expect("tempdir");
    let (clean, clean_run, _, _) = c_import_build(fresh.path(), header, source, root, None);
    assert_eq!(again, clean);
    assert_eq!(again_run, clean_run);
}

/// A resident build's `SourceMap` shares the resident's texts and line
/// indexes rather than copying them.
#[test]
fn a_resident_build_shares_its_texts_with_the_source_map() {
    let version = ["return self.x + self.y", "return v + 1", "return n", ""];
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, _, _, kept) = front_build(dir.path(), version, Some(crate::Resident::new()));
    let package_dir = dir.path();
    let mut package = PackageSource::load("app", package_dir).expect("load the package");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let options = Options {
        emit: Emit::Exe,
        incremental: true,
        std_path: Some(std_path),
        ..options(package_dir)
    };
    let mut session = Session::with_resident(options, kept);
    session.compile_package(&package).expect("compile");
    let resident = session.take_resident().expect("the resident state");
    let (mut shared, mut copied) = (0, 0);
    for file in session.sources().files() {
        match resident.files.get(&file.path) {
            Some(entry)
                if std::sync::Arc::ptr_eq(&entry.text, &file.text)
                    && std::sync::Arc::ptr_eq(&entry.lines, &file.line_starts) =>
            {
                shared += 1;
            }
            Some(_) => copied += 1,
            None => {}
        }
    }
    assert!(
        shared > 3 && copied == 0,
        "shared {shared}, copied {copied}"
    );
    drop(session);
    drop(resident.take_graves());
}

/// A deferred build leaves its manifest, graph and replay record to
/// `flush_tail`; they then equal an undeferred build's, and are not lost.
#[test]
fn a_deferred_tail_writes_after_the_flush_what_an_inline_build_writes() {
    let header = "#ifndef CLIB_H\n#define CLIB_H\n#define BASE 10\n\
                  int clib_add(int a, int b);\n#endif\n";
    let source = "#include \"clib.h\"\n\nint clib_add(int a, int b) { return a + b + BASE; }\n";
    let root = "\
import c \"clib.h\" as clib

fn main() {
    println!(\"{}\", unsafe { clib::clib_add(1, 2) })
}
";
    // The files beside the objects in the incremental dir with their bytes,
    // except the replay record (the output's mtime) and the manifest's link
    // hash and what follows (stamps: they differ between two inline builds too).
    fn records(dir: &Path) -> Vec<(PathBuf, String)> {
        let mut found = Vec::new();
        for entry in fs::read_dir(dir.join("out/.incremental"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            // The objects and std layout are written while the build runs.
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() || name.contains("replay") || name.starts_with("std-layout-") {
                continue;
            }
            let text =
                String::from_utf8_lossy(&fs::read(&path).expect("read a record")).into_owned();
            let text = text
                .split("\"link\":")
                .next()
                .unwrap_or_default()
                .to_string();
            found.push((path, text));
        }
        found.sort();
        found
    }
    let replay_exists = |dir: &Path| {
        fs::read_dir(dir.join("out/.incremental"))
            .expect("the incremental dir")
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().contains("replay"))
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let mut resident = crate::Resident::new();
    resident.defer_tail(true);
    let (_, run, _, kept) = c_import_build(dir.path(), header, source, root, Some(resident));
    let mut kept = kept.expect("the resident state");
    // The reply could go now: nothing is written yet.
    assert!(records(dir.path()).is_empty(), "a record was written early");
    assert!(!dir.path().join("out/.incremental").is_dir() || !replay_exists(dir.path()));
    kept.flush_tail();
    let deferred = records(dir.path());
    assert!(!deferred.is_empty() && replay_exists(dir.path()));
    // The same bytes as an inline build of the same package.
    fs::remove_dir_all(dir.path().join("out")).expect("clear out");
    let (_, inline_run, _, _) = c_import_build(
        dir.path(),
        header,
        source,
        root,
        Some(crate::Resident::new()),
    );
    assert_eq!(run, inline_run);
    let inline = records(dir.path());
    assert_eq!(deferred, inline, "the records differ");
    // Not lost: the next build, resident or fresh, replays.
    fs::remove_dir_all(dir.path().join("out")).expect("clear out");
    let mut resident = crate::Resident::new();
    resident.defer_tail(true);
    let (_, _, _, kept) = c_import_build(dir.path(), header, source, root, Some(resident));
    let (_, _, replayed, _) = c_import_build(dir.path(), header, source, root, kept);
    assert!(replayed, "the next resident build did not replay");
    let (_, _, replayed, _) = c_import_build(dir.path(), header, source, root, None);
    assert!(replayed, "a fresh build did not replay");
}

/// What one build of a two-file package found, and whether it replayed.
type BufferBuild = (String, bool, Option<crate::Resident>);

/// One `check` build of a package whose `src/x.shiba` holds `x` and whose
/// `src/main.shiba` holds `main`; `buffer` is an editor buffer compiled in
/// place of `x.shiba`'s text on disk.
fn buffer_build(
    dir: &Path,
    main: &str,
    x: &str,
    buffer: Option<&str>,
    resident: Option<crate::Resident>,
) -> BufferBuild {
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("create src");
    for (path, text) in [(src.join("main.shiba"), main), (src.join("x.shiba"), x)] {
        if fs::read_to_string(&path).ok().as_deref() != Some(text) {
            fs::write(&path, text).expect("write a source");
        }
    }
    let mut package = PackageSource::load("app", dir).expect("load the package");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    if let Some(text) = buffer {
        let file = package
            .files
            .iter_mut()
            .find(|file| file.path == src.join("x.shiba"))
            .expect("x.shiba is one of the package's files");
        file.text = Some(text.to_string());
    }
    let options = Options {
        emit: Emit::Check,
        incremental: true,
        replay: true,
        std_path: Some(std_path),
        ..options(dir)
    };
    let mut session = Session::with_resident(options, resident);
    let result = session.compile_package(&package);
    assert!(result.is_ok(), "{:?}", result.err());
    let diagnostics = session
        .render_diagnostics()
        .replace(&dir.display().to_string(), "<dir>");
    let replayed = session.incremental_stats().replayed;
    let resident = session.take_resident();
    drop(session);
    if let Some(resident) = &resident {
        drop(resident.take_graves());
    }
    (diagnostics, replayed, resident)
}

const BUFFER_MAIN: &str = "use x\n\nfn main() {\n    println!(\"{}\", x::twice(3))\n}\n";

const BUFFER_X: &str = "pub fn twice(n: i32) -> i32 {\n    n * 2\n}\n";

/// A different version of `x`, so a resident can be reused from files that
/// are no longer on disk.
const BUFFER_X_BEFORE: &str = "pub fn twice(n: i32) -> i32 {\n    n * 3\n}\n";

/// The buffer's body differs from disk and adds a `W0008`.
const BUFFER_X_EDIT: &str =
    "pub fn twice(n: i32) -> i32 {\n    let k: i64 = 300\n    let small = k as u8\n    n * 2 + small as i32\n}\n";

/// `main` edited on disk, with a `W0008` of its own.
const BUFFER_MAIN_EDITED: &str = "use x\n\nfn main() {\n    let n = x::twice(3)\n    let w: i64 = 300\n    let small = w as i8\n    println!(\"{n} {small}\")\n}\n";

/// A resident that saw an editor buffer still replays, and the report it
/// gives once the buffer is gone is a fresh build's — the buffer's warning does
/// not come back.
#[test]
fn a_resident_replays_after_an_editor_buffer() {
    let dir = tempfile::tempdir().expect("tempdir");
    // 1. The disk build writes the record.
    let (first, replayed, resident) = buffer_build(
        dir.path(),
        BUFFER_MAIN,
        BUFFER_X,
        None,
        Some(crate::Resident::new()),
    );
    assert!(!replayed, "nothing to replay yet");
    assert!(!first.contains("W0008"), "{first}");
    // 2. A buffer with a warning of its own: it is reported, and no record is
    // written or read.
    let (buffered, replayed, resident) = buffer_build(
        dir.path(),
        BUFFER_MAIN,
        BUFFER_X,
        Some(BUFFER_X_EDIT),
        resident,
    );
    assert!(!replayed, "a build with a buffer does not replay");
    assert!(
        buffered.contains("W0008") && buffered.contains("x.shiba"),
        "{buffered}"
    );
    // 3. Nothing changed on disk: the record from step 1 is replayed.
    let (again, replayed, resident) =
        buffer_build(dir.path(), BUFFER_MAIN, BUFFER_X, None, resident);
    assert!(replayed, "the unchanged package did not replay");
    assert_eq!(again, first);
    // 4. `main` edited on disk: a fresh build's report, without the buffer's
    // warning.
    let (edited, _, _) = buffer_build(dir.path(), BUFFER_MAIN_EDITED, BUFFER_X, None, resident);
    let fresh = tempfile::tempdir().expect("tempdir");
    let (clean, _, _) = buffer_build(fresh.path(), BUFFER_MAIN_EDITED, BUFFER_X, None, None);
    assert!(clean.contains("`as i8`"), "{clean}");
    assert_eq!(edited, clean);
    assert!(
        !edited.contains("x.shiba"),
        "the buffer's warning came back: {edited}"
    );
}

/// A body edit that reaches a std module no earlier build did is
/// checked with that module: lazy std selection reads the edited text, not
/// the resident's copy from the last build.
#[test]
fn a_resident_body_edit_that_reaches_a_new_std_module_matches_a_clean_build() {
    let main =
        "use x\n\nfn main() {\n    println!(\"{:?}\", std::json::parse(\"1\").unwrap())\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, _, resident) = buffer_build(
        dir.path(),
        BUFFER_MAIN,
        BUFFER_X,
        None,
        Some(crate::Resident::new()),
    );
    assert!(!first.contains("error"), "{first}");
    let (edited, _, _) = buffer_build(dir.path(), main, BUFFER_X, None, resident);
    let fresh = tempfile::tempdir().expect("tempdir");
    let (clean, _, _) = buffer_build(fresh.path(), main, BUFFER_X, None, None);
    assert!(!clean.contains("E0409"), "{clean}");
    assert_eq!(edited, clean);
}

/// The record a session with no resident wrote is what a resident
/// replays, even when the resident's own state is from an earlier version of
/// the files.
#[test]
fn a_resident_replays_a_record_another_session_wrote() {
    let dir = tempfile::tempdir().expect("tempdir");
    // The resident's state is from an earlier version of the files.
    let (_, _, resident) = buffer_build(
        dir.path(),
        BUFFER_MAIN,
        BUFFER_X_BEFORE,
        None,
        Some(crate::Resident::new()),
    );
    // 1. A session with no resident writes the record for what is on disk now.
    let (first, replayed, _) = buffer_build(dir.path(), BUFFER_MAIN, BUFFER_X, None, None);
    assert!(!replayed, "no resident, and no record for these files");
    assert!(!first.contains("W0008"), "{first}");
    // 2. A buffer with a warning of its own: it is reported, and no record is
    // written or read.
    let (buffered, replayed, resident) = buffer_build(
        dir.path(),
        BUFFER_MAIN,
        BUFFER_X,
        Some(BUFFER_X_EDIT),
        resident,
    );
    assert!(!replayed, "a build with a buffer does not replay");
    assert!(
        buffered.contains("W0008") && buffered.contains("x.shiba"),
        "{buffered}"
    );
    // 3. Nothing changed on disk: the other session's record is replayed.
    let (again, replayed, resident) =
        buffer_build(dir.path(), BUFFER_MAIN, BUFFER_X, None, resident);
    assert!(
        replayed,
        "the record another session wrote was not replayed"
    );
    assert_eq!(again, first);
    // 4. `main` edited on disk: a fresh build's report, without the buffer's
    // warning.
    let (edited, _, _) = buffer_build(dir.path(), BUFFER_MAIN_EDITED, BUFFER_X, None, resident);
    let fresh = tempfile::tempdir().expect("tempdir");
    let (clean, _, _) = buffer_build(fresh.path(), BUFFER_MAIN_EDITED, BUFFER_X, None, None);
    assert!(clean.contains("`as i8`"), "{clean}");
    assert_eq!(edited, clean);
    assert!(
        !edited.contains("x.shiba"),
        "the buffer's warning came back: {edited}"
    );
}

/// A replay's diagnostics live in a file of their own, read only once
/// the record is known to replay. A record whose diagnostics are gone is no
/// record: the build runs fresh rather than report nothing.
#[test]
fn a_replay_reads_its_diagnostics_only_once_the_record_holds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, replayed, _) = buffer_build(dir.path(), BUFFER_MAIN_EDITED, BUFFER_X, None, None);
    assert!(!replayed, "nothing to replay yet");
    assert!(first.contains("`as i8`"), "{first}");
    let cache = crate::incremental::Manifest::dir(&dir.path().join("out"));
    let record = cache.join("replay-check.json");
    let diagnostics = cache.join("replay-diagnostics-check.json");
    assert!(record.is_file(), "no record at {}", record.display());
    assert!(
        diagnostics.is_file(),
        "no diagnostics at {}",
        diagnostics.display()
    );
    // The record no longer carries what it replays, which is what makes a
    // rejected record cheap to read.
    let text = fs::read_to_string(&record).expect("read the record");
    assert!(!text.contains("as i8"), "the record still holds them");
    // Unchanged: the record replays, and its diagnostics with it.
    let (again, replayed, _) = buffer_build(dir.path(), BUFFER_MAIN_EDITED, BUFFER_X, None, None);
    assert!(replayed, "the unchanged package did not replay");
    assert_eq!(again, first);
    // A record whose diagnostics are gone replays nothing: the build runs
    // fresh rather than report an empty set.
    fs::remove_file(&diagnostics).expect("remove the diagnostics");
    let (fresh, replayed, _) = buffer_build(dir.path(), BUFFER_MAIN_EDITED, BUFFER_X, None, None);
    assert!(!replayed, "a record with no diagnostics replayed");
    assert_eq!(fresh, first);
}

/// A record and its diagnostics are renamed separately, so a build that
/// stored between a reader's two reads would otherwise have it replay another
/// build's diagnostics. The nonce the record carries rejects the pair.
#[test]
fn a_record_rejects_another_builds_diagnostics() {
    // A build with a warning, whose diagnostics file is the one swapped in.
    let warned = tempfile::tempdir().expect("tempdir");
    let (first, _, _) = buffer_build(warned.path(), BUFFER_MAIN_EDITED, BUFFER_X, None, None);
    assert!(first.contains("`as i8`"), "{first}");
    let warned_cache = crate::incremental::Manifest::dir(&warned.path().join("out"));
    // A clean build, whose record must not replay the warning.
    let clean = tempfile::tempdir().expect("tempdir");
    let (quiet, replayed, _) = buffer_build(clean.path(), BUFFER_MAIN, BUFFER_X, None, None);
    assert!(!replayed, "nothing to replay yet");
    assert!(!quiet.contains("W0008"), "{quiet}");
    let cache = crate::incremental::Manifest::dir(&clean.path().join("out"));
    fs::copy(
        warned_cache.join("replay-diagnostics-check.json"),
        cache.join("replay-diagnostics-check.json"),
    )
    .expect("swap in the other build's diagnostics");
    // The record still holds, but its diagnostics file is not the one it was
    // written with: the build runs fresh rather than replay the warning.
    let (again, replayed, _) = buffer_build(clean.path(), BUFFER_MAIN, BUFFER_X, None, None);
    assert!(!replayed, "a record replayed another build's diagnostics");
    assert_eq!(again, quiet);
}

/// A depfile's inputs, with a continued line and a space, `#` and `$` in a name.
#[test]
fn a_depfile_lists_what_the_compile_read() {
    let text = "out/a.o: \\\n  src/a.c \\\n  inc/my\\ dir/a.h c\\#/$$a.h /usr/include/x.h\n";
    let inputs: Vec<String> = crate::depfile_inputs(text)
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    assert_eq!(
        inputs,
        ["src/a.c", "inc/my dir/a.h", "c#/$a.h", "/usr/include/x.h"]
    );
    assert!(crate::depfile_inputs("no target here").is_empty());
}

/// A C object is kept only while its command and its inputs are.
#[test]
fn a_c_object_is_fresh_until_its_command_or_an_input_changes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let at = |name: &str| dir.path().join(name);
    std::fs::write(at("a.c"), "int a;").expect("source");
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(at("a.o"), "object").expect("object");
    let deps = format!("{}: {}\n", at("a.o").display(), at("a.c").display());
    std::fs::write(at("a.d"), deps).expect("deps");
    std::fs::write(at("a.stamp"), crate::c_stamp(&at("a.d"), "cc\n-c")).expect("stamp");
    let fresh =
        |command: &str| crate::c_object_is_fresh(&at("a.o"), &at("a.d"), &at("a.stamp"), command);
    assert!(fresh("cc\n-c"));
    assert!(!fresh("cc\n-c\n-DX"), "another command");
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(at("a.c"), "int b;").expect("edit");
    assert!(!fresh("cc\n-c"), "a newer source");
    std::fs::remove_file(at("a.d")).expect("remove");
    assert!(!fresh("cc\n-c"), "no depfile");
}

/// One build of a package whose root includes `src/data.txt`, with
/// `util`'s body returning `n`: what the program printed, and the resident.
#[cfg(unix)] // its only caller is unix-only (stamps need inodes)
fn include_build(
    dir: &Path,
    n: &str,
    resident: Option<crate::Resident>,
) -> (Option<String>, Option<crate::Resident>) {
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("create src");
    let main =
        "fn main() {\n    println(\"{} {}\", include_str(\"data.txt\").trim(), util::n())\n}\n";
    let util = format!("pub fn n() -> i32 {{\n    return {n}\n}}\n");
    for (name, text) in [("main.shiba", main), ("util.shiba", util.as_str())] {
        if fs::read_to_string(src.join(name)).ok().as_deref() != Some(text) {
            fs::write(src.join(name), text).expect("write a source");
        }
    }
    let mut package = PackageSource::load("app", dir).expect("load the package");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let options = Options {
        emit: Emit::Exe,
        incremental: true,
        std_path: Some(std_path),
        ..options(dir)
    };
    let mut session = Session::with_resident(options, resident);
    let run = session
        .compile_package(&package)
        .ok()
        .and_then(|artifacts| {
            let output = Command::new(artifacts.output?).output().ok()?;
            Some(String::from_utf8_lossy(&output.stdout).to_string())
        });
    let resident = session.take_resident();
    drop(session);
    if let Some(resident) = &resident {
        drop(resident.take_graves());
    }
    (run, resident)
}

/// Write `text` to `path`, its mtime an hour back: a settled stamp.
fn write_settled(path: &Path, text: &str) {
    fs::write(path, text).expect("write");
    let past = std::time::SystemTime::now() - std::time::Duration::from_hours(1);
    let file = fs::File::options().write(true).open(path).expect("open");
    file.set_modified(past).expect("set the mtime");
    // The change time ages only by itself.
    std::thread::sleep(std::time::Duration::from_millis(2100));
}

/// A resident build trusts an included file's settled stamp instead of
/// reading and hashing it, and an edit to it — even one that keeps its length
/// and mtime — still gives a clean build's program.
#[test]
// A stamp needs an inode and a change time (`resident::Stamp`), which std
// gives on Unix only: on Windows every file is hashed, so nothing is vouched for.
#[cfg(unix)]
fn a_resident_trusts_an_unchanged_includes_stamp_and_sees_an_edit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data = dir.path().join("src/data.txt");
    fs::create_dir_all(dir.path().join("src")).expect("create src");
    write_settled(&data, "one\n");
    let clean = |n: &str, text: &str| {
        let fresh = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(fresh.path().join("src")).expect("create src");
        write_settled(&fresh.path().join("src/data.txt"), text);
        include_build(fresh.path(), n, None).0
    };
    let (run, resident) = include_build(dir.path(), "1", Some(crate::Resident::new()));
    assert_eq!(run.as_deref(), Some("one 1\n"));
    // A body edit elsewhere: the include's expansion is reused unread.
    let (run, resident) = include_build(dir.path(), "2", resident);
    let stats = resident.as_ref().expect("the resident").stats();
    assert_eq!(run.as_deref(), Some("one 2\n"));
    assert_eq!(stats.includes_hashed, 0, "{stats:?}");
    // The include edited, its length and mtime kept: hashed, and seen.
    let mtime = fs::metadata(&data)
        .and_then(|meta| meta.modified())
        .expect("mtime");
    fs::write(&data, "two\n").expect("write");
    let file = fs::File::options().write(true).open(&data).expect("open");
    file.set_modified(mtime).expect("set the mtime");
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let (run, resident) = include_build(dir.path(), "3", resident);
    let stats = resident.as_ref().expect("the resident").stats();
    assert_eq!(run, clean("3", "two\n"));
    assert_eq!(run.as_deref(), Some("two 3\n"));
    assert_eq!(stats.includes_hashed, 1, "{stats:?}");
    // Untouched again: the stamp the hash confirmed is trusted.
    let (run, resident) = include_build(dir.path(), "4", resident);
    let stats = resident.as_ref().expect("the resident").stats();
    assert_eq!(run.as_deref(), Some("two 4\n"));
    assert_eq!(stats.includes_hashed, 0, "{stats:?}");
}

/// One resident `check` of the package on disk in `dir`: its report
/// and the resident.
fn stamp_build(dir: &Path, resident: Option<crate::Resident>) -> (String, Option<crate::Resident>) {
    let mut package = PackageSource::load("app", dir).expect("load the package");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let options = Options {
        emit: Emit::Check,
        incremental: true,
        replay: true,
        std_path: Some(std_path),
        ..options(dir)
    };
    let mut session = Session::with_resident(options, resident);
    let _ = session.compile_package(&package);
    let diagnostics = session
        .render_diagnostics()
        .replace(&dir.display().to_string(), "<dir>");
    let resident = session.take_resident();
    drop(session);
    if let Some(resident) = &resident {
        drop(resident.take_graves());
    }
    (diagnostics, resident)
}

const STAMP_MAIN: &str = "use x\n\nfn main() {\n    println!(\"{}\", x::f())\n}\n";

/// `x.shiba` with `body` (four bytes, so every version has one length).
fn stamp_x(body: &str) -> String {
    format!("pub fn f() -> i32 {{\n    {body}\n}}\n")
}

/// A resident reads a file only when its stamp cannot vouch for the
/// text it holds, and an edit that keeps the length and puts the mtime back,
/// one inside the racy window, and a rename onto the path are all seen.
#[test]
// A stamp needs an inode and a change time (`resident::Stamp`), which std
// gives on Unix only: on Windows every file is hashed, so nothing is vouched for.
#[cfg(unix)]
fn a_resident_reads_only_files_its_stamps_cannot_vouch_for() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    let x = src.join("x.shiba");
    write_settled(&src.join("main.shiba"), STAMP_MAIN);
    write_settled(&x, &stamp_x("1234"));
    let clean = |body: &str| {
        let fresh = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(fresh.path().join("src")).expect("create src");
        fs::write(fresh.path().join("src/main.shiba"), STAMP_MAIN).expect("write");
        fs::write(fresh.path().join("src/x.shiba"), stamp_x(body)).expect("write");
        stamp_build(fresh.path(), None).0
    };
    let mtime = |path: &Path| {
        fs::metadata(path)
            .and_then(|m| m.modified())
            .expect("mtime")
    };
    let set_mtime = |path: &Path, at| {
        let file = fs::File::options().write(true).open(path).expect("open");
        file.set_modified(at).expect("set the mtime");
    };
    let read = |resident: &Option<crate::Resident>| {
        let stats = resident.as_ref().expect("the resident").stats();
        (stats.files_read, stats.files_stamped)
    };
    let (_, resident) = stamp_build(dir.path(), Some(crate::Resident::new()));
    // Nothing changed: nothing read, every file vouched for by its stamp.
    let (report, resident) = stamp_build(dir.path(), resident);
    let (files_read, stamped) = read(&resident);
    assert_eq!(report, clean("1234"));
    assert_eq!(files_read, 0, "a second build read files");
    assert!(stamped > 0, "nothing stamped");
    // One file edited: only it is read, std's unloaded files included.
    write_settled(&x, &stamp_x("true"));
    let (report, resident) = stamp_build(dir.path(), resident);
    assert!(report.contains("error"), "{report}");
    assert_eq!(report, clean("true"));
    assert_eq!(
        read(&resident).0,
        1,
        "an edit read more than the edited file"
    );
    let (_, resident) = stamp_build(dir.path(), resident);
    assert_eq!(read(&resident).0, 0);
    // Same length, mtime put back (`touch -r`): the ctime moved.
    let before = mtime(&x);
    fs::write(&x, stamp_x("\"ab\"")).expect("write");
    set_mtime(&x, before);
    let (report, resident) = stamp_build(dir.path(), resident);
    assert_eq!(report, clean("\"ab\""));
    assert_eq!(read(&resident).0, 1);
    // Inside the racy window: a fresh mtime is never trusted, so a same-length
    // rewrite that keeps it is still read.
    fs::write(&x, stamp_x("5678")).expect("write");
    let (report, resident) = stamp_build(dir.path(), resident);
    assert_eq!(report, clean("5678"));
    let (report, resident) = stamp_build(dir.path(), resident);
    assert_eq!(report, clean("5678"));
    assert_eq!(read(&resident).0, 1, "a racy stamp was trusted");
    let recent = mtime(&x);
    fs::write(&x, stamp_x("true")).expect("write");
    set_mtime(&x, recent);
    let (report, resident) = stamp_build(dir.path(), resident);
    assert_eq!(report, clean("true"));
    // A rename onto the path, same length and mtime: another inode.
    let (_, resident) = stamp_build(dir.path(), resident);
    let tmp = src.join("x.tmp");
    fs::write(&tmp, stamp_x("4321")).expect("write");
    set_mtime(&tmp, mtime(&x));
    fs::rename(&tmp, &x).expect("rename");
    let (report, resident) = stamp_build(dir.path(), resident);
    assert_eq!(report, clean("4321"));
    assert_eq!(read(&resident).0, 1);
}

/// A resident rescans only the file whose text changed, and an edit
/// that changes what the scan finds (a std module named) gives a clean
/// build's report.
#[test]
fn a_resident_rescans_only_changed_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    let x = src.join("x.shiba");
    write_settled(&src.join("main.shiba"), STAMP_MAIN);
    write_settled(&x, &stamp_x("1234"));
    let clean = |text: &str| {
        let fresh = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(fresh.path().join("src")).expect("create src");
        fs::write(fresh.path().join("src/main.shiba"), STAMP_MAIN).expect("write");
        fs::write(fresh.path().join("src/x.shiba"), text).expect("write");
        stamp_build(fresh.path(), None).0
    };
    let scans = |resident: &Option<crate::Resident>| {
        let stats = resident.as_ref().expect("the resident").stats();
        (stats.scans_reused, stats.scans_made)
    };
    let (_, resident) = stamp_build(dir.path(), Some(crate::Resident::new()));
    let (reused, made) = scans(&resident);
    assert_eq!(reused, 0, "a cold build reused scans");
    let files = made;
    assert!(files > 2, "{files} scanned");
    write_settled(&x, &stamp_x("5678"));
    let (report, mut resident) = stamp_build(dir.path(), resident);
    assert_eq!(report, clean(&stamp_x("5678")));
    assert_eq!(scans(&resident), (files - 1, 1), "not one rescan");
    for text in [
        "use std::rc::Rc\n\npub fn f() -> i32 {\n    *Rc::new(7)\n}\n",
        "pub fn f() -> i32 {\n    *Rc::new(7)\n}\n",
        "pub fn f() -> i32 {\n    *std::rc::Rc::new(7)\n}\n",
    ] {
        write_settled(&x, text);
        let (report, next) = stamp_build(dir.path(), resident);
        assert_eq!(report, clean(text), "{text}");
        assert_eq!(scans(&next), (files - 1, 1), "{text}");
        resident = next;
    }
}

/// One build of `root` against the std at `std_path`, with `cache` shared or
/// not: its diagnostics, the front digest, what the program printed and
/// whether std's front came from the cache.
fn shared_build(
    root: &str,
    std_path: &Path,
    debug_assertions: bool,
    cache: Option<&std::sync::Arc<crate::StdCache>>,
) -> (String, Option<(String, String)>, Option<String>, bool) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut package = package(dir.path(), "app", root);
    package.add_dependency("std", std_path).expect("load std");
    let mut options = Options {
        emit: Emit::Exe,
        std_path: Some(std_path.to_path_buf()),
        ..options(dir.path())
    };
    options.config.debug_assertions = debug_assertions;
    let mut session = Session::new(options);
    if let Some(cache) = cache {
        session.share_std(cache.clone());
    }
    let result = session.compile_package(&package);
    let diagnostics = session
        .render_diagnostics()
        .replace(&dir.path().display().to_string(), "<dir>");
    let run = result
        .ok()
        .and_then(|artifacts| artifacts.output)
        .map(|exe| {
            let output = Command::new(exe).output().expect("run the program");
            String::from_utf8_lossy(&output.stdout).to_string()
        });
    let reused = session.incremental_stats().std_front_reused;
    (diagnostics, session.front_digest.take(), run, reused)
}

/// Two [`shared_build`]s agree but for where std's front came from.
fn same_build(
    a: &(String, Option<(String, String)>, Option<String>, bool),
    b: &(String, Option<(String, String)>, Option<String>, bool),
) -> bool {
    (&a.0, &a.1, &a.2) == (&b.0, &b.1, &b.2)
}

/// Copy `std` to `into` for a test that edits it, skipping its `target/`.
///
/// `cp -R` of the live `std/` races the gate's `std` lane, which writes
/// `std/target` while the `cargo` lane's nextest runs these tests: `cp` then
/// exits non-zero on "file changed as we read it". Nothing under `target/` is
/// wanted here anyway.
fn copy_std(std_path: &Path, into: &Path) {
    fs::create_dir_all(into).expect("create the std copy");
    let status = Command::new("cp")
        .arg("-R")
        .arg(std_path.join("src"))
        .arg(into.join("src"))
        .status()
        .expect("copy std/src");
    assert!(status.success(), "copy std/src");
    let manifest = std_path.join("shiba.toml");
    if manifest.exists() {
        fs::copy(&manifest, into.join("shiba.toml"))
            .unwrap_or_else(|why| panic!("copy {}: {why}", manifest.display()));
    }
}

#[test]
fn a_shared_std_front_end_matches_a_clean_one() {
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let copy = tempfile::tempdir().expect("tempdir");
    let edited = copy.path().join("std");
    copy_std(&std_path, &edited);
    let plain = "fn main() {\n    println!(\"{}\", 1 + 2)\n}\n";
    let json = "fn main() {\n    let v = std::json::parse(\"[1, 2]\")\n    println!(\"{}\", v.is_ok())\n}\n";
    let warned = "fn main() {\n    let k: i64 = 300\n    let small = k as u8\n    println!(\"{small}\")\n}\n";
    let marked = "fn main() {\n    println!(\"{}\", std::std_edit_marker())\n}\n";
    // Different std subsets (and so different file ids), a cfg difference,
    // a warning, a std that is a copy and then an edited copy.
    let builds: [(&str, &Path, bool); 6] = [
        (plain, &std_path, true),
        (json, &std_path, true),
        (warned, &std_path, true),
        (plain, &std_path, false),
        (json, &edited, true),
        (marked, &edited, true),
    ];
    let cache = crate::StdCache::new();
    for (at, (root, std, debug)) in builds.into_iter().enumerate() {
        if at == 5 {
            let lib = edited.join("src/lib.shiba");
            let mut text = fs::read_to_string(&lib).expect("read lib");
            text.push_str("\npub fn std_edit_marker() -> i32 {\n    642\n}\n");
            fs::write(&lib, text).expect("edit lib");
        }
        let clean = shared_build(root, std, debug, None);
        assert!(
            clean.1.is_some() && clean.2.is_some() && !clean.3,
            "build {at}: {}",
            clean.0
        );
        // The first shared build fills the cache; the second only reads it.
        for round in 0..2 {
            let shared = shared_build(root, std, debug, Some(&cache));
            assert_eq!(clean.0, shared.0, "build {at}.{round}: diagnostics");
            assert!(clean.1 == shared.1, "build {at}.{round}: front digest");
            assert_eq!(clean.2, shared.2, "build {at}.{round}: output");
            // std's front end came from the snapshot.
            assert!(shared.3, "build {at}.{round}: std front not reused");
        }
    }
    assert!(cache.files() > 0);
    // std and two versions of its copy.
    assert_eq!(cache.std_graphs(), 3);
    // Sessions on several threads share one cache.
    let outputs: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = [plain, json, warned, plain]
            .into_iter()
            .map(|root| scope.spawn(|| shared_build(root, &std_path, true, Some(&cache))))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("a build"))
            .collect()
    });
    for (root, shared) in [plain, json, warned, plain].into_iter().zip(outputs) {
        let clean = shared_build(root, &std_path, true, None);
        assert_eq!(clean.0, shared.0, "diagnostics");
        assert!(clean.1 == shared.1, "front digest");
        assert_eq!(clean.2, shared.2, "output");
        assert!(!clean.3 && shared.3, "std front not reused");
    }
}

/// Each definition's site (file, span, kind, name), id and path hash.
pub(crate) fn def_paths(
    package: &shiba_hir::Package,
    sources: &shiba_span::SourceMap,
) -> Vec<(String, shiba_hir::DefId, u128)> {
    let hashes = shiba_hir::def_path_hashes(package);
    package
        .iter_defs()
        .map(|(id, data)| {
            let file = sources.files().get(data.span.file.0 as usize);
            let path = file.map(|file| file.path.display().to_string());
            let (lo, hi) = (data.span.lo, data.span.hi);
            let site = format!(
                "{}:{lo}:{hi}:{:?}:{}",
                path.unwrap_or_default(),
                data.kind,
                data.name
            );
            (site, id, hashes[id.index as usize].0)
        })
        .collect()
}

type PathsBuild = (
    String,
    Vec<(String, shiba_hir::DefId, u128)>,
    Option<crate::Resident>,
);

/// One `check` of `files` in `dir`, resident or not: its diagnostics
/// and [`def_paths`], `dir` spelled `<dir>`.
fn paths_build(
    dir: &Path,
    files: &[(&str, &str)],
    resident: Option<crate::Resident>,
) -> PathsBuild {
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("create src");
    for (name, text) in files {
        let path = src.join(format!("{name}.shiba"));
        if fs::read_to_string(&path).ok().as_deref() != Some(*text) {
            fs::write(&path, text).expect("write a source");
        }
    }
    let mut package = PackageSource::load("app", dir).expect("load the package");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let options = Options {
        emit: Emit::Check,
        incremental: true,
        std_path: Some(std_path),
        ..options(dir)
    };
    let mut session = Session::with_resident(options, resident);
    let _ = session.compile_package(&package);
    let shown = dir.display().to_string();
    let diagnostics = session.render_diagnostics().replace(&shown, "<dir>");
    let paths = (session.front_paths.take().expect("a front end").into_iter())
        .map(|(site, id, hash)| (site.replace(&shown, "<dir>"), id, hash))
        .collect();
    let resident = session.take_resident();
    drop(session);
    if let Some(resident) = &resident {
        drop(resident.take_graves());
    }
    (diagnostics, paths, resident)
}

/// Site -> (id, hash), for the sites one definition alone has.
fn by_site(
    paths: &[(String, shiba_hir::DefId, u128)],
) -> std::collections::HashMap<&str, (shiba_hir::DefId, u128)> {
    let mut count = std::collections::HashMap::<&str, usize>::new();
    for (site, _, _) in paths {
        *count.entry(site.as_str()).or_default() += 1;
    }
    (paths.iter())
        .filter(|(site, _, _)| count[site.as_str()] == 1)
        .map(|(site, id, hash)| (site.as_str(), (*id, *hash)))
        .collect()
}

/// Within one build every hash is distinct; between two, a site both have
/// has one hash. Returns how many sites they share and how many moved ids.
fn same_hashes(
    a: &[(String, shiba_hir::DefId, u128)],
    b: &[(String, shiba_hir::DefId, u128)],
) -> (usize, usize) {
    for paths in [a, b] {
        let mut hashes: Vec<u128> = paths.iter().map(|&(_, _, hash)| hash).collect();
        hashes.sort_unstable();
        hashes.dedup();
        assert_eq!(hashes.len(), paths.len(), "a DefPathHash collides");
    }
    let (a, b) = (by_site(a), by_site(b));
    let (mut shared, mut moved) = (0, 0);
    for (site, (id, hash)) in &a {
        if let Some((other_id, other_hash)) = b.get(site) {
            assert_eq!(hash, other_hash, "{site}");
            shared += 1;
            moved += usize::from(id != other_id);
        }
    }
    (shared, moved)
}

#[test]
fn std_keeps_its_ids_whatever_the_users_modules_are_called() {
    // `collect` and `resolve` allocate std's definitions before any
    // other file's, so a user module that sorts before `std` (`aa`) takes no
    // id std would have had; one that sorts after it (`zz`) neither.
    let module = |name: &str| {
        format!(
            "pub struct P {{\n    x: i32\n}}\n\nimpl P {{\n    pub fn get(self) -> i32 {{\n        \
             self.x\n    }}\n}}\n\npub fn twice(n: i32) -> i32 {{\n    let f = fn(z: i32) -> i32 {{ z * 2 }}\n    f(n)\n}}\n\n\
             pub fn {name}() -> i32 {{\n    1\n}}\n"
        )
    };
    let main = |name: &str| {
        format!("fn main() {{\n    println(\"{{}} {{}}\", {name}::twice(2), {name}::mark())\n}}\n")
    };
    let build = |user: &str, call: &str| {
        let dir = tempfile::tempdir().expect("tempdir");
        let (report, paths, _) = paths_build(
            dir.path(),
            &[("main", &main(call)), (user, &module("mark"))],
            None,
        );
        assert_eq!(report, "", "{report}");
        paths
    };
    // `aa` sorts before `std`, `zz` after it.
    let before = build("aa", "aa");
    let after = build("zz", "zz");
    let std_of = |paths: &[(String, shiba_hir::DefId, u128)]| {
        let mut ids: Vec<(String, shiba_hir::DefId)> = (paths.iter())
            .filter(|(site, _, _)| site.replace('\\', "/").contains("/std/src/"))
            .map(|(site, id, _)| (site.clone(), *id))
            .collect();
        ids.sort();
        ids
    };
    let (a, b) = (std_of(&before), std_of(&after));
    assert!(a.len() > 1000, "{} std definitions", a.len());
    assert_eq!(a, b, "std's ids depend on the user's module names");
}

#[test]
fn def_path_hashes_hold_across_std_selections_and_resident_builds() {
    let plain = "fn main() {\n    println(\"{}\", 1 + 2)\n}\n";
    let json = "fn main() {\n    let v = std::json::parse(\"[1, 2]\")\n    \
                println(\"{} {}\", v.is_ok(), aa::twice(2))\n}\n";
    let closure = "fn main() {\n    let f = fn(z: i32) -> i32 { z + 1 }\n    \
                   let v = std::json::parse(\"[1, 2]\")\n    \
                   println(\"{} {}\", v.is_ok(), aa::twice(f(2)))\n}\n";
    // `aa` sorts before `std`, so its definitions come first.
    let aa = "pub struct P {\n    x: i32\n}\n\nimpl P {\n    pub fn get(self) -> i32 {\n        \
              self.x\n    }\n}\n\npub fn twice(n: i32) -> i32 {\n    \
              let f = fn(z: i32) -> i32 { z * 2 }\n    f(n)\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    let (report, small, _) = paths_build(dir.path(), &[("main", plain)], None);
    assert_eq!(report, "", "{report}");
    // Another std selection, and a user module among std's.
    let dir = tempfile::tempdir().expect("tempdir");
    let (report, big, resident) = paths_build(
        dir.path(),
        &[("main", json), ("aa", aa)],
        Some(crate::Resident::new()),
    );
    assert_eq!(report, "", "{report}");
    assert!(small.len() < big.len());
    // std keeps its ids across selections.
    let (shared, moved) = same_hashes(&small, &big);
    assert!(
        shared > 1000 && moved == 0,
        "{shared} shared, {moved} moved"
    );
    // A closure added above every other body: the resident build matches a
    // clean one, ids after it move, and hashes stay.
    let (report, edited, _) = paths_build(dir.path(), &[("main", closure), ("aa", aa)], resident);
    assert_eq!(report, "", "{report}");
    let fresh = tempfile::tempdir().expect("tempdir");
    let (_, clean, _) = paths_build(fresh.path(), &[("main", closure), ("aa", aa)], None);
    assert!(edited == clean, "the resident build's ids or hashes differ");
    let (shared, moved) = same_hashes(&big, &edited);
    assert!(shared > 1000 && moved > 0, "{shared} shared, {moved} moved");
}

/// std sites -> ids, for sites one definition alone has.
fn std_ids(
    paths: &[(String, shiba_hir::DefId, u128)],
) -> std::collections::HashMap<&str, shiba_hir::DefId> {
    (by_site(paths).into_iter())
        .filter(|(site, _)| site.replace('\\', "/").contains("/std/src/"))
        .map(|(site, (id, _))| (site, id))
        .collect()
}

#[test]
fn std_keeps_its_ids_across_std_selections() {
    let plain = "fn main() {\n    println(\"{}\", 1 + 2)\n}\n";
    let json = "fn main() {\n    let v = std::json::parse(\"[1, 2]\")\n    \
                println(\"{}\", v.is_ok())\n}\n";
    let build = |root: &str| {
        let dir = tempfile::tempdir().expect("tempdir");
        let (report, paths, _) = paths_build(dir.path(), &[("main", root)], None);
        assert_eq!(report, "", "{report}");
        paths
    };
    let (small, big) = (build(plain), build(json));
    let (small, big) = (std_ids(&small), std_ids(&big));
    assert!(small.len() < big.len());
    let mut moved: Vec<_> = (small.iter())
        .filter_map(|(site, id)| Some((*site, *id, *big.get(site)?)))
        .filter(|(_, a, b)| a != b)
        .collect();
    moved.sort_unstable_by_key(|(site, ..)| *site);
    let shared = small.keys().filter(|site| big.contains_key(*site)).count();
    assert!(shared > 1000, "{shared} shared");
    assert!(
        moved.is_empty(),
        "{} of {shared} std ids moved, e.g. {:?}",
        moved.len(),
        &moved[..moved.len().min(5)]
    );
}

#[test]
fn std_layout_reserves_what_every_std_file_allocates() {
    use shiba_hir::DefId;
    let dir = tempfile::tempdir().expect("tempdir");
    let mut package = package(dir.path(), "app", "fn main() {}\n");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let mut session = Session::new(options(dir.path()));
    let loaded = session.load(&package).expect("read the sources");
    let std_count = loaded.iter().filter(|item| item.module.is_std()).count();
    assert_eq!(std_count, 107);
    let host = shiba_resolve::cfg::Config::default();
    let targets = [
        (
            "host",
            host.target_os.clone(),
            host.target_arch.clone(),
            "64",
        ),
        ("linux", "linux".into(), "x86_64".into(), "64"),
        ("wasm32-wasip1", "wasi".into(), "wasm32".into(), "32"),
    ];
    for debug in [true, false] {
        for test in [false, true] {
            for (target, os, arch, width) in &targets {
                let config = shiba_resolve::cfg::Config {
                    test,
                    debug_assertions: debug,
                    target_os: os.clone(),
                    target_arch: arch.clone(),
                    target_pointer_width: (*width).to_string(),
                    ..host.clone()
                };
                let at = format!("debug {debug}, test {test}, {target}");
                // As `compile_package`: test-only files only under `cfg(test)`.
                let files: Vec<(ModulePath, ast::File)> = (loaded.iter())
                    .filter(|item| {
                        test || !item.module.0.iter().any(|n| n.as_str().ends_with("_tests"))
                    })
                    .map(|item| {
                        let mut file = item.file.clone();
                        let mut sink = shiba_diag::ErrorSink::new();
                        let config = shiba_resolve::cfg::Config {
                            in_std: item.module.is_std(),
                            ..config.clone()
                        };
                        shiba_resolve::cfg::filter(&mut file, &config, &mut sink);
                        shiba_resolve::expand(&mut file, item.id, &mut sink);
                        (item.module.clone(), file)
                    })
                    .collect();
                let std: Vec<_> = (files.iter())
                    .filter(|(path, _)| path.is_std())
                    .cloned()
                    .collect();
                // `any_tests` and `bench_tests`.
                assert_eq!(std.len(), std_count - if test { 0 } else { 2 }, "{at}");
                let layout = std::sync::Arc::new(shiba_resolve::StdLayout::measure(&std));
                let (mut pkg, _) = shiba_resolve::collect_laid_out(PkgId(0), &files, Some(&layout))
                    .unwrap_or_else(|| panic!("{at}: collect_laid_out"));
                let roots = Roots {
                    deps: Vec::new(),
                    uses: Vec::new(),
                    off: Vec::new(),
                    prelude: crate::prelude_roots(&pkg, &files),
                    layout: Some(layout.clone()),
                };
                let (_, resolved) = shiba_resolve::resolve_recorded(&mut pkg, &files, &roots);
                assert!(!resolved.overflowed(), "{at}: overflowed");
                // Under: holes left; over: overflow.
                for (path, _) in &std {
                    let bodies = layout.bodies(path).expect("laid out");
                    let filled = (bodies.clone())
                        .filter(|&index| {
                            pkg.contains(DefId {
                                pkg: PkgId(0),
                                index,
                            })
                        })
                        .count();
                    assert_eq!(filled, bodies.len(), "{at}: {path:?}");
                }
            }
        }
    }
}

/// A `share_std` session leaves one std front over every std file,
/// each homed at its slot's id, built cleanly once per layout key.
#[test]
fn the_std_front_covers_every_std_file_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut package = package(dir.path(), "app", "fn main() {}\n");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let cache = crate::StdCache::new();
    let build = || {
        let mut session = Session::new(Options {
            std_path: Some(std_path.clone()),
            ..options(dir.path())
        });
        session.share_std(cache.clone());
        let result = session.compile_package(&package);
        assert_eq!(session.render_diagnostics(), "");
        assert!(result.is_ok());
        session.std_layout.clone().expect("a std layout")
    };
    let layout = build();
    let fronts = cache.std_fronts();
    let [front] = fronts.as_slice() else {
        panic!("{} std fronts", fronts.len());
    };
    assert!(std::sync::Arc::ptr_eq(front.layout(), &layout));
    // Every std file but the test-only one, plus the empty root.
    let std: Vec<_> = (package.files.iter())
        .filter(|item| item.module.is_std() && !item.is_test_only())
        .map(|item| item.module.clone())
        .collect();
    assert_eq!(std.len(), 105);
    let files = front.files();
    assert_eq!(files.len(), std.len() + 1);
    assert_eq!(front.resolved().file_count(), files.len());
    let mut homes = rustc_hash::FxHashSet::default();
    for (path, id) in &files[..std.len()] {
        assert!(std.contains(path), "{path:?}");
        let slot = layout.module_slot(path).expect("laid out");
        assert_eq!(*id, crate::std_front::home(slot));
        assert!(id.0 < u32::MAX - 2, "{path:?}");
        homes.insert(*id);
    }
    assert_eq!(homes.len(), std.len());
    assert_eq!(files[std.len()].0, ModulePath::root());
    let pkg = front.package();
    for (_, data) in pkg.iter_defs() {
        assert!(data.parent.is_none() || homes.contains(&data.span.file));
    }
    assert!(pkg.len() >= layout.end());
    assert!(front.global().defs() > 5000);
    assert!(front.global().types().count() > 1000);
    // A second session waits on, or reuses, the first's.
    build();
    let again = cache.std_fronts();
    assert_eq!(again.len(), 1);
    assert!(std::sync::Arc::ptr_eq(&again[0], front));
}

/// An impl overlapping a std impl that overlaps nothing in std
/// (rustc E0119) is reported with std's front shared and without it.
#[test]
fn an_overlap_with_std_is_reported_with_and_without_std_front() {
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let root = "struct S {}\nimpl From<S> for Box<S> {\n    fn from(s: S) -> Box<S> {\n        Box::new(s)\n    }\n}\nfn main() {}\n";
    let cache = crate::StdCache::new();
    let clean = shared_build(root, &std_path, true, None);
    assert!(!clean.3);
    assert_eq!(clean.0.matches("error[E0119]").count(), 1, "{}", clean.0);
    for round in 0..2 {
        let shared = shared_build(root, &std_path, true, Some(&cache));
        assert!(shared.3, "round {round}: std front not reused");
        assert_eq!(clean.0, shared.0, "round {round}");
    }
}

/// A resident session sharing std never takes std's front, so it
/// does not build one.
#[test]
fn a_resident_session_builds_no_std_front() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut package = package(dir.path(), "app", "fn main() {}\n");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let cache = crate::StdCache::new();
    let options = Options {
        incremental: true,
        std_path: Some(std_path.clone()),
        ..options(dir.path())
    };
    let mut session = Session::with_resident(options, Some(crate::Resident::new()));
    session.share_std(cache.clone());
    let result = session.compile_package(&package);
    assert_eq!(session.render_diagnostics(), "");
    assert!(result.is_ok());
    assert!(!session.incremental_stats().std_front_reused);
    assert_eq!(cache.std_fronts().len(), 0);
}

/// What `build_package` resolves: files, their ids, the collected
/// package and the roots.
pub(crate) type ResolveInputs = (
    Vec<(ModulePath, ast::File)>,
    Vec<shiba_span::FileId>,
    shiba_hir::Package,
    Roots,
);

/// Resolving, and building the global context, from the std front
/// gives a clean resolve's HIR, a clean context and the same diagnostics,
/// for different std selections and user impls of std traits.
#[test]
fn resolving_from_the_std_front_matches_a_clean_resolve() {
    let plain = "fn main() {\n    println(\"{}\", 1 + 2)\n}\n";
    let json = "fn main() {\n    let v = std::json::parse(\"[1, 2]\")\n    \
                println(\"{}\", v.is_ok())\n}\n";
    // A user impl on a std type, and a name resolve reports.
    let reported = "trait Twice {\n    fn twice(self) -> i32\n}\n\n\
                    impl Twice for i32 {\n    fn twice(self) -> i32 {\n        self * 2\n    }\n}\n\n\
                    fn main() {\n    let v = std::json::parse(\"[1, 2]\")\n    \
                    println(\"{} {}\", v.is_ok(), nope)\n}\n";
    // std traits implemented by the user, one a blanket std impl covers,
    // and a signature global reports (E0706).
    let user_impls = "use std::fmt::Display\nuse std::fmt::Formatter\n\n\
                      #[derive(Clone, Copy, Debug, PartialEq)]\nstruct P {\n    n: u32,\n}\n\n\
                      impl Display for P {\n    fn fmt(&self, f: &mut Formatter) {}\n}\n\n\
                      impl Iterator for P {\n    type Item = u32\n    \
                      fn next(&mut self) -> Option<u32> {\n        None\n    }\n}\n\n\
                      fn pick(a: &str, b: &str) -> &str {\n    a\n}\n\n\
                      fn main() {\n    let v = std::json::parse(\"[1]\")\n    \
                      for x in (P { n: 1 }) {\n        println(\"{} {}\", x, v.is_ok())\n    }\n}\n";
    // A user impl that makes two std impls overlap (E0724). With the
    // where clause honoured, `&str: Error` failing makes std's blanket
    // `From<E> for Box<dyn Error>` and `From<&str> for Box<dyn Error>`
    // disjoint, so this root checks clean (rustc rejects the impl itself
    // as an orphan, E0117).
    let overlap = "use std::error::Error\n\nimpl Error for &str {}\n\nfn main() {}\n";
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let cache = crate::StdCache::new();
    let mut selections = Vec::new();
    for root in [plain, json, reported, user_impls, overlap] {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut package = package(dir.path(), "app", root);
        package.add_dependency("std", &std_path).expect("load std");
        let mut session = Session::new(Options {
            emit: Emit::Check,
            std_path: Some(std_path.clone()),
            ..options(dir.path())
        });
        session.share_std(cache.clone());
        session.resolve_inputs = Some(None);
        let _ = session.compile_package(&package);
        let (files, ids, collected, roots) = (session.resolve_inputs.take())
            .flatten()
            .expect("resolve's inputs");
        let layout = roots.layout.clone().expect("a std layout");
        let fronts = cache.std_fronts();
        let front = (fronts.iter())
            .find(|front| std::sync::Arc::ptr_eq(front.layout(), &layout))
            .expect("a std front");
        let mut clean = collected.clone();
        let (clean_sink, _) = shiba_resolve::resolve_recorded(&mut clean, &files, &roots);
        let (clean_global, clean_global_sink) = shiba_typeck::GlobalCtxt::build(&clean);
        let std = shiba_resolve::StdSnapshot {
            package: front.package(),
            resolved: front.resolved(),
            files: front.files(),
            layout: front.layout(),
        };
        let mut shared = collected;
        let (sink, _, relowered) =
            shiba_resolve::resolve_from_std(&mut shared, &files, &ids, &roots, &std);
        assert_eq!(
            format!("{:?}", clean_sink.diagnostics()),
            format!("{:?}", sink.diagnostics())
        );
        assert_eq!(clean_sink.is_empty(), root != reported);
        assert!(digest(&clean) == digest(&shared), "the HIR differs");
        let std_files = files.iter().filter(|(path, _)| path.is_std()).count();
        // Only the user's files are lowered.
        assert_eq!(relowered.ranges.len(), files.len() - std_files);
        let fixed = &relowered.from_std;
        assert!(fixed.iter().map(ExactSizeIterator::len).sum::<usize>() > 1000);
        let (global, global_sink) =
            shiba_typeck::GlobalCtxt::build_on(front.global(), &shared, fixed, 8);
        assert_eq!(
            format!("{:?}", clean_global_sink.diagnostics()),
            format!("{:?}", global_sink.diagnostics())
        );
        assert_eq!(clean_global_sink.is_empty(), ![user_impls].contains(&root));
        assert!(
            clean_global.fingerprint() == global.fingerprint(),
            "the context differs"
        );
        assert!(
            clean_global.fingerprint_rest() == global.fingerprint_rest(),
            "the tables differ"
        );
        selections.push(std_files);
    }
    assert!(selections[0] < selections[1], "{selections:?}");
}

/// The empty root stops only `std`'s E0403; a real report drops it.
#[test]
fn a_std_front_that_reports_is_not_kept() {
    let front = |source: &str| {
        let id = shiba_span::FileId(0);
        let mut sink = shiba_diag::ErrorSink::new();
        let tokens = shiba_lexer::tokenize(id, source, &mut sink);
        let file = shiba_parser::parse_file(id, source, &tokens, &mut sink);
        assert!(sink.is_empty());
        let files = vec![(ModulePath::new(&["std"]), file)];
        let layout = std::sync::Arc::new(shiba_resolve::StdLayout::measure(&files));
        crate::std_front::build(files, layout).is_some()
    };
    assert!(front("pub fn f() -> i32 {\n    1\n}\n"));
    assert!(!front("pub fn f() -> Nope {\n    1\n}\n"));
}

type FallbackBuild = (
    String,
    Option<(String, String)>,
    Vec<(String, shiba_hir::DefId, u128)>,
    Option<std::sync::Arc<shiba_resolve::StdLayout>>,
    Option<String>,
);

/// One `Exe` build of `root` with `feature` (a fresh layout memo key),
/// `plant`ed on disk first: diagnostics, front digest, def paths, std layout
/// and output.
fn fallback_build(
    root: &str,
    feature: &str,
    plant: Option<&shiba_resolve::StdLayout>,
) -> FallbackBuild {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut package = package(dir.path(), "app", root);
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let mut options = Options {
        emit: Emit::Exe,
        incremental: true,
        std_path: Some(std_path),
        ..options(dir.path())
    };
    let features = vec![feature.to_string()];
    (options.config.dep_features).insert("std".to_string(), features.clone());
    if let Some(bad) = plant {
        // `measure_std`'s key, for the package without test-only files.
        let mut pkg = package.clone();
        pkg.files.retain(|item| !item.is_test_only());
        let texts: Vec<String> = (pkg.files.iter())
            .map(|item| {
                if crate::in_std(&item.module) {
                    fs::read_to_string(&item.path).expect("read std")
                } else {
                    String::new()
                }
            })
            .collect();
        let config = shiba_resolve::cfg::Config {
            features,
            dep_features: std::collections::BTreeMap::new(),
            in_std: true,
            ..options.config.clone()
        };
        let key = (crate::lazy::std_key(&pkg, &texts), format!("{config:?}"));
        let disk = crate::incremental::Manifest::dir(&options.out_dir);
        crate::layout::store(&disk, &key, bad);
        assert_eq!(crate::layout::load(&disk, &key).as_ref(), Some(bad));
    }
    let mut session = Session::new(options);
    let result = session.compile_package(&package);
    let shown = dir.path().display().to_string();
    let diagnostics = session.render_diagnostics().replace(&shown, "<dir>");
    let run = result
        .ok()
        .and_then(|artifacts| artifacts.output)
        .map(|exe| {
            let output = Command::new(exe).output().expect("run the program");
            String::from_utf8_lossy(&output.stdout).to_string()
        });
    let paths = (session.front_paths.take().expect("a front end").into_iter())
        .map(|(site, id, hash)| (site.replace(&shown, "<dir>"), id, hash))
        .collect();
    let layout = session.std_layout.clone();
    (diagnostics, session.front_digest.take(), paths, layout, run)
}

#[test]
fn a_std_layout_that_does_not_fit_falls_back_to_dense_ids() {
    let root = "fn main() {\n    let f = fn(z: i32) -> i32 { z + 1 }\n    \
                println(\"{}\", f(2))\n}\n";
    // Dense ids are 0..n; laid-out ones skip unselected std's holes.
    let dense = |paths: &[(String, shiba_hir::DefId, u128)]| {
        let mut ids: Vec<u32> = paths.iter().map(|(_, id, _)| id.index).collect();
        ids.sort_unstable();
        ids.iter().copied().eq(0..ids.len() as u32)
    };
    let (report, _, laid, layout, out) = fallback_build(root, "laid_whole", None);
    assert_eq!(report, "", "{report}");
    assert_eq!(out.as_deref(), Some("3\n"));
    assert!(!dense(&laid), "the layout was not used");
    // `std`'s item range one short: collect fails. Every body range one
    // short: resolve overflows.
    let counts = layout.expect("a std layout").counts();
    let shrunk = |items: bool| {
        let counts = counts.iter().map(|(segments, n, bodies)| {
            let (mut n, mut bodies) = (*n, *bodies);
            if items && *segments == ["std"] {
                n -= 1;
            }
            if !items {
                bodies = bodies.saturating_sub(1);
            }
            (ModulePath::new(segments), n, bodies)
        });
        shiba_resolve::StdLayout::from_counts(counts).expect("laid out")
    };
    let items = fallback_build(root, "laid_items", Some(&shrunk(true)));
    let bodies = fallback_build(root, "laid_bodies", Some(&shrunk(false)));
    for (name, (report, _, paths, _, out)) in [("items", &items), ("bodies", &bodies)] {
        assert_eq!(report, "", "{name}: {report}");
        assert_eq!(out.as_deref(), Some("3\n"), "{name}");
        assert!(dense(paths), "{name}: not dense");
    }
    // The overflow redo equals a build that never had a layout.
    assert!(
        items.1.is_some() && items.1 == bodies.1,
        "front digests differ"
    );
    assert!(items.2 == bodies.2, "def paths differ");
}

#[test]
fn the_shared_std_cache_keeps_one_version_and_its_cap() {
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let copy = tempfile::tempdir().expect("tempdir");
    let edited = copy.path().join("std");
    copy_std(&std_path, &edited);
    let marked = |edit: usize| {
        format!("fn main() {{\n    println!(\"{{}}\", std::edit_marker_{edit}())\n}}\n")
    };
    let cache = crate::StdCache::new();
    let mut held = None;
    // Each edit changes lib.shiba; the old version leaves the cache.
    for edit in 0..3 {
        let lib = edited.join("src/lib.shiba");
        let mut text = fs::read_to_string(&lib).expect("read lib");
        text.push_str(&format!(
            "\npub fn edit_marker_{edit}() -> i32 {{\n    {edit}\n}}\n"
        ));
        fs::write(&lib, text).expect("edit lib");
        let root = marked(edit);
        let clean = shared_build(&root, &edited, true, None);
        assert_eq!(
            clean.2,
            Some(format!("{edit}\n")),
            "edit {edit}: {}",
            clean.0
        );
        assert!(
            same_build(&clean, &shared_build(&root, &edited, true, Some(&cache))),
            "edit {edit}"
        );
        let files = cache.stats().files;
        assert_eq!(*held.get_or_insert(files), files, "edit {edit}");
    }
    // More configs than fit: the cap holds and results stay clean.
    let cap = held.expect("held");
    let capped = crate::StdCache::with_capacity(cap);
    let root = marked(2);
    for debug in [true, false, true] {
        let clean = shared_build(&root, &edited, debug, None);
        assert!(
            same_build(&clean, &shared_build(&root, &edited, debug, Some(&capped))),
            "debug {debug}"
        );
        assert!(capped.stats().files <= cap, "{:?}", capped.stats());
    }
    // A tiny cap evicts under sessions on several threads.
    let tiny = crate::StdCache::with_capacity(8);
    let outputs: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = [true, false, true, false]
            .into_iter()
            .map(|debug| {
                let (root, edited, tiny) = (&root, &edited, &tiny);
                scope.spawn(move || shared_build(root, edited, debug, Some(tiny)))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("a build"))
            .collect()
    });
    for (debug, shared) in [true, false, true, false].into_iter().zip(outputs) {
        assert!(
            same_build(&shared_build(&root, &edited, debug, None), &shared),
            "debug {debug}"
        );
    }
    assert!(tiny.stats().files <= 8, "{:?}", tiny.stats());
}

/// All but two cores, 1..=12.
#[test]
fn default_threads_cap_at_twelve() {
    let got: Vec<usize> = [0, 1, 2, 4, 5, 16, 64].map(crate::default_threads).into();
    assert_eq!(got, [1, 1, 1, 2, 3, 12, 12]);
}

/// `check` rejects what a build does, and looks again when nothing
/// changed; what neither rejects keeps its incremental verdicts.
#[test]
fn a_type_too_big_is_rejected_by_check_and_build_each_time() {
    let program = |len: &str| {
        format!(
            "use std::mem::size_of\n\nfn size<T>() -> usize {{\n    size_of::<[T; {len}]>()\n}}\n\n\
             fn main() {{\n    println(\"{{}}\", size::<u16>())\n}}\n"
        )
    };
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    for (len, errors) in [("1 << 60", 1), ("(1 << 60) - 1", 0)] {
        for emit in [Emit::Check, Emit::Exe] {
            let dir = tempfile::tempdir().expect("tempdir");
            for round in 0..3 {
                let mut package = package(dir.path(), "app", &program(len));
                package.add_dependency("std", &std_path).expect("load std");
                let mut session = Session::new(Options {
                    emit,
                    incremental: true,
                    ..options(dir.path())
                });
                let built = session.compile_package(&package);
                let codes: Vec<_> = session.diagnostics().iter().map(|d| d.code).collect();
                assert_eq!(
                    codes,
                    vec![shiba_diag::codes::E1021; errors],
                    "{len} {emit:?} round {round}"
                );
                assert_eq!(built.is_err(), errors > 0, "{len} {emit:?} round {round}");
            }
        }
    }
}

/// The drop of a value goes into what it holds: here into larger and larger types. The error
/// names each type once, not the `Box` or `Vec` it is in. `Count` is larger only every 2^n
/// times, as its argument counts in binary digits. `Cow` holds what an associated type says.
#[test]
fn a_drop_without_an_end_is_rejected() {
    let program = "\
use std::borrow::{Borrow, Cow, ToOwned}

struct List<T> { next: Option<Box<List<Vec<T>>>>, value: T }

impl<T> Drop for List<T> {
    fn drop(&mut self) {}
}

struct Tree<T> { left: Option<Box<Tree<Vec<T>>>>, right: Option<Box<Tree<Option<T>>>>, value: T }

struct Twice<T> { next: Vec<Twice<(T, T)>>, value: T }

struct Zero

struct Even<N> { half: std::marker::PhantomData<N> }

struct Odd<N> { half: std::marker::PhantomData<N> }

trait Number { type Next: Number }

impl Number for Zero { type Next = Odd<Zero> }

impl<N: Number> Number for Even<N> { type Next = Odd<N> }

impl<N: Number> Number for Odd<N> { type Next = Even<N::Next> }

struct Count<N: Number> { next: Option<Box<Count<N::Next>>>, value: N }

struct Key<'a, T> { of: std::marker::PhantomData<&'a T> }

impl<'a, T: 'a> Borrow<Key<'a, T>> for Vec<Cow<'a, Key<'a, Vec<T>>>> {
    fn borrow(&self) -> &Key<'a, T> { panic(\"none\") }
}

impl<'a, T: 'a> ToOwned for Key<'a, T> {
    type Owned = Vec<Cow<'a, Key<'a, Vec<T>>>>
    fn to_owned(&self) -> Vec<Cow<'a, Key<'a, Vec<T>>>> { Vec::new() }
}

fn count<'a>(keys: Vec<Cow<'a, Key<'a, u8>>>) -> usize { keys.len() }

fn main() {
    println(\"{}\", count(Vec::new()))
    let list = List { next: None, value: 1 }
    let tree = Tree { left: None, right: None, value: 1 }
    let twice = Twice { next: Vec::new(), value: 1 }
    let count = Count { next: None, value: Zero }
    println(\"{} {} {} {}\", list.value, tree.value, twice.value, count.next.is_none())
}
";
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let dir = tempfile::tempdir().expect("tempdir");
    for round in 0..2 {
        let mut package = package(dir.path(), "app", program);
        package.add_dependency("std", &std_path).expect("load std");
        let mut session = Session::new(Options {
            incremental: true,
            ..options(dir.path())
        });
        assert!(session.compile_package(&package).is_err(), "round {round}");
        let mut errors: Vec<_> = (session.diagnostics().iter())
            .filter(|d| d.severity == shiba_diag::Severity::Error)
            .map(|d| {
                assert_eq!(d.code, shiba_diag::codes::E0758, "{d:?}");
                d.message.split(" cannot").next().expect("text").to_string()
            })
            .collect();
        errors.sort();
        let named = ["`Count`", "`Cow`", "`List`", "`Tree`", "`Twice`"]
            .map(|name| format!("a value of {name}"));
        assert_eq!(errors, named, "round {round}");
    }
}

/// Types that have an end, though large: a line of 129 structs, where the last holds more than
/// the others, one whose argument doubles 16 times, a line of 2,850 structs that hold larger
/// and larger tuples, one of 4,200 in a wrapper, looked at from its middle first or last, and
/// ones that grow in a struct that holds an associated type or that names itself at a larger
/// type but holds none. `Run` grows 600 times, each by the impl of another mark. In `Turn` 720
/// types lead to each other. One without an end is no error where nothing drops it.
#[test]
fn a_large_type_with_an_end_is_built() {
    let mut line = String::new();
    for at in 0..128 {
        line += &format!("struct S{at} {{ next: Vec<S{}> }}\n\n", at + 1);
    }
    line += "struct S128 { items: Vec<Vec<i64>> }\n\n\
        struct Hub { first: Vec<S0>, middle: Vec<S64>, last: Vec<S128> }\n\n\
        fn main() {\n    let hubs: Vec<Hub> = Vec::new()\n    println(\"{}\", hubs.len())\n}\n";
    let mut doubles = String::new();
    for at in 0..16 {
        doubles += &format!(
            "struct G{at}<'a, T> {{ items: Vec<T>, next: Option<Box<G{}<'a, (T, T)>>>, name: &'a str }}\n\n",
            at + 1
        );
    }
    doubles += "struct G16<'a, T> { items: Vec<T>, last: Option<T>, name: &'a str }\n\n\
        fn main() {\n    let name = \"abc\".to_string()\n    \
        let first: G0<i64> = G0 { items: Vec::new(), next: None, name: &name }\n    \
        let size = fn(text: &str) -> usize {\n        let first = &first\n        \
        first.name.len() + text.len()\n    }\n    {\n        \
        let short = \"zz\".to_string()\n        println(\"{}\", size(short.as_str()))\n    }\n    \
        println(\"{}\", size(\"a\"))\n}\n";
    let wrapped = |first: usize, last: usize| {
        let mut text = "struct Link<T> { next: T }\n\n".to_string();
        for at in 0..4200 {
            text += &format!("struct S{at} {{ next: Link<S{}> }}\n\n", at + 1);
        }
        text += &format!(
            "struct S4200 {{ items: Vec<i64> }}\n\nfn main() {{\n    \
             let first: Vec<S{first}> = Vec::new()\n    let last: Vec<S{last}> = Vec::new()\n    \
             println(\"{{}}\", first.len() + last.len())\n}}\n"
        );
        text
    };
    let growing = |held: &str| {
        let mut text = format!("use std::marker::PhantomData\n\n{held}\n\n");
        for at in 0..2850 {
            let next = at + 1;
            let held = if at % 5 == 0 {
                let tens = format!("({}), ", "u8, ".repeat(10)).repeat(at / 50);
                format!("(S{next}, {tens}{})", "u8, ".repeat(at / 5 % 10 + 1))
            } else {
                format!("S{next}")
            };
            text += &format!("struct S{at} {{ next: Option<Box<Held<{held}>>> }}\n\n");
        }
        text += "struct S2850 { items: Vec<i64> }\n\nstruct Hub { ";
        for at in (0..2850).step_by(40) {
            text += &format!("f{at}: Vec<S{at}>, ");
        }
        text += "}\n\nfn main() {\n    let hubs: Vec<Hub> = Vec::new()\n    \
            println(\"{}\", hubs.len())\n}\n";
        text
    };
    let associated = "trait Same { type Out }\n\nimpl<T> Same for T { type Out = T }\n\n\
        struct Held<T: Same> { value: T::Out }";
    let never = "struct Mark<T> { of: PhantomData<T> }\n\n\
        struct Held<T> { mark: Mark<Held<Vec<T>>>, value: T }";
    let mut starts = String::new();
    let mut steps = "trait Step { type Next }\n\n\
        struct Run<K: Step> { next: Option<Box<K::Next>> }\n\n\
        trait Same { type Out }\n\nimpl<T> Same for T { type Out = T }\n\n\
        struct Marks<T: Same> { all: Option<T::Out> }\n\n"
        .to_string();
    for at in 0..600 {
        let mark = |at: usize| {
            let tens = format!("({}), ", "u8, ".repeat(10)).repeat(at / 10);
            format!("(M{at}, {tens}{})", "u8, ".repeat(at % 10 + 1))
        };
        let next = match at {
            599 => "String".to_string(),
            _ => format!("Run<{}>", mark(at + 1)),
        };
        steps += &format!(
            "struct M{at}\n\nimpl Step for {} {{ type Next = {next} }}\n\n",
            mark(at)
        );
        if at % 40 == 0 {
            starts += &format!("f{at}: Vec<Run<{}>>, ", mark(at));
        }
    }
    steps += &format!(
        "struct Hub {{ marks: Vec<Marks<({})>>, {starts} }}\n\nfn main() {{\n    let hubs: Vec<Hub> = Vec::new()\n    \
         println(\"{{}}\", hubs.len())\n}}\n",
        (0..600).map(|at| format!("M{at}, ")).collect::<String>()
    );
    let turns = "\
trait Same { type Out }

impl<T> Same for T { type Out = T }

struct Turn<A: Same, B, C, D, E, F> {
    swap: Option<Box<Turn<B, A, C, D, E, F>>>
    turn: Option<Box<Turn<B, C, D, E, F, A>>>
    last: Option<A::Out>
}

fn main() {
    let turn: Turn<u8, i8, u16, i16, u32, String> = Turn { swap: None, turn: None, last: Some(3) }
    println(\"{}\", turn.last.is_some())
}
";
    let endless = "struct Loan<'a, T> { next: Option<Box<Loan<'a, &'a T>>>, value: T }\n\n\
        fn pass<'a>(loan: Loan<'a, u8>) -> Loan<'a, u8> {\n    loan\n}\n\n\
        fn main() {\n    println(\"x\")\n}\n";
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let build = move || {
        for (program, emit) in [
            (line, Emit::Object),
            (doubles, Emit::Check),
            (growing("struct Held<T> { value: T }"), Emit::Object),
            (wrapped(0, 2100), Emit::Object),
            (wrapped(2100, 0), Emit::Object),
            (growing(associated), Emit::Object),
            (growing(never), Emit::Object),
            (steps, Emit::Object),
            (turns.to_string(), Emit::Object),
            (endless.to_string(), Emit::Object),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut package = package(dir.path(), "app", &program);
            package.add_dependency("std", &std_path).expect("load std");
            let mut session = Session::new(Options {
                emit,
                ..options(dir.path())
            });
            let built = session.compile_package(&package);
            assert!(built.is_ok(), "{}", session.render_diagnostics());
        }
    };
    // As the compiler has: these are deeper than the stack of a test.
    let thread = std::thread::Builder::new().stack_size(256 << 20);
    thread.spawn(build).expect("spawn").join().expect("built");
}

/// A destructor the last build cut, as nothing ran it, is not reused by
/// a build that runs it.
#[test]
fn a_destructor_a_rebuild_runs_is_checked_again() {
    let program = |last: &str| {
        format!(
            "struct D<T> {{ x: T }}\nimpl<T> Drop for D<T> {{\n    fn drop(&mut self) {{\n        \
             let _x: [u8; 1 << 61] = todo()\n    }}\n}}\n\nfn held() {{\n    \
             let d = D {{ x: 1u8 }}\n    {last}\n}}\n\nfn main() {{\n    held()\n}}\n"
        )
    };
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let dir = tempfile::tempdir().expect("tempdir");
    for (last, errors) in [
        ("std::mem::forget(d)", 0),
        ("std::mem::drop(d)", 1),
        ("std::mem::forget(d)", 0),
        ("print(\"\")", 1),
    ] {
        let mut package = package(dir.path(), "app", &program(last));
        package.add_dependency("std", &std_path).expect("load std");
        let mut session = Session::new(Options {
            incremental: true,
            ..options(dir.path())
        });
        let built = session.compile_package(&package);
        let codes: Vec<_> = (session.diagnostics().iter())
            .filter(|d| d.severity == shiba_diag::Severity::Error)
            .map(|d| d.code)
            .collect();
        assert_eq!(codes, vec![shiba_diag::codes::E1021; errors], "{last}");
        assert_eq!(built.is_err(), errors > 0, "{last}");
        if let Ok(built) = built {
            let output = built.output.expect("an executable");
            let run = std::process::Command::new(output).status().expect("run");
            assert!(run.success(), "{last}: {run:?}");
        }
    }
}

/// The directive forms that build scripts in use print stay.
#[test]
fn the_link_directives_in_use_are_accepted() {
    for lib in [
        "m",
        "sqlite3",
        "WebView2LoaderStatic",
        "-lobjc",
        "-framework Cocoa",
    ] {
        assert!(super::is_link_lib(lib), "{lib}");
    }
    assert!(super::is_link_search("csrc/win/x64"));
    assert!(super::is_link_search("my libs -x"));
    assert!(!super::is_link_search(" -Wl,-x"));
}

/// A file saved while a build runs is not stamped with what the build made of
/// its old text, however long the build runs on.
#[cfg(unix)]
#[test]
fn a_file_saved_during_a_build_leaves_no_tree_stamp() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("main.shiba");
    let started = std::time::SystemTime::now();
    std::fs::write(&path, "fn main() {}\n").expect("save");
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let stamp = |started| {
        crate::incremental::tree_stamp(
            &Options::default(),
            Emit::Check,
            &[path.as_path()],
            crate::incremental::Key::default(),
            started,
        )
    };
    assert!(stamp(started).is_none());
    assert!(stamp(std::time::SystemTime::now()).is_some());
}

/// A file saved since a build began may not hold what the build read of it.
#[test]
fn a_file_saved_since_a_build_began_counts_as_changed() {
    use crate::resident::{changed_since, pass_tick};

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("data.txt");
    for _ in 0..100 {
        std::fs::write(&path, "one").expect("save");
        let started = std::time::SystemTime::now();
        assert!(!changed_since(&path, started), "saved before the build");
        pass_tick(started);
        std::fs::write(&path, "two").expect("save");
        assert!(changed_since(&path, started), "saved after its first tick");
    }
    assert!(changed_since(
        &dir.path().join("absent"),
        std::time::SystemTime::now()
    ));
}

/// `LIB` lists the system's folders as well.
#[test]
fn a_folder_of_the_package_is_found_in_a_list() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (root, system) = (dir.path().join("app"), dir.path().join("system"));
    let ours = |path: &std::path::Path| path.starts_with(&root);
    let found = |dirs: &[std::path::PathBuf]| {
        let dirs = std::env::join_paths(dirs).expect("a list");
        crate::native::names_one_of_ours(&dirs, &ours)
    };
    assert!(!found(&[]));
    assert!(!found(&[
        system.clone(),
        "".into(),
        dir.path().join("application")
    ]));
    assert!(found(&[system.clone(), root.join("vendor")]));
    assert!(found(&[system, "vendor".into()]));
}
