//! How `[dependencies.c]` objects are compiled and shared.

use std::fs;
use std::path::Path;
use std::process::Command;

/// A package whose C dependency `v` has `count` sources; `cval()` sums them.
fn package(dir: &Path, count: usize) {
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::create_dir_all(dir.join("c")).expect("c");
    let mut sources = Vec::new();
    let mut sum = String::from("long cval(void) { return 0");
    for at in 0..count {
        fs::write(
            dir.join(format!("c/v{at}.c")),
            format!(
                "#include \"v.h\"\nlong part{at}(void) {{ return {}; }}\n",
                at + 1
            ),
        )
        .expect("source");
        sources.push(format!("\"c/v{at}.c\""));
        sum.push_str(&format!(" + part{at}()"));
    }
    sum.push_str("; }\n");
    let decls: String = (0..count)
        .map(|at| format!("long part{at}(void);\n"))
        .collect();
    fs::write(dir.join("c/v.h"), format!("{decls}long cval(void);\n")).expect("header");
    fs::write(dir.join("c/sum.c"), format!("#include \"v.h\"\n{sum}")).expect("sum");
    sources.push("\"c/sum.c\"".to_string());
    fs::write(
        dir.join("shiba.toml"),
        format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies.c]\n\
             v = {{ header = \"c/v.h\", sources = [{}] }}\n",
            sources.join(", ")
        ),
    )
    .expect("manifest");
    fs::write(
        dir.join("src/main.shiba"),
        "import c \"v.h\" as v\n\nfn main() {\n    println(\"{}\", unsafe { v::cval() })\n}\n",
    )
    .expect("main");
}

/// The C compiler a wrapper script runs: `cc`, which Windows has as `clang`.
const REAL_CC: &str = if cfg!(windows) { "clang" } else { "cc" };

/// What a compiler wrapper does on Windows, which runs no `#!` script (and
/// whose `sh` eats the backslashes of the paths it is handed): it waits for a
/// second `c/` source to start when `CC_MARKS_DIR` names a directory, as the
/// script in `c_sources_compile_in_parallel` does, then runs the real compiler.
#[cfg(windows)]
const WRAPPER: &str = r#"
use std::process::Command;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let compiles_a_dependency = args.iter().any(|arg| arg == "-c")
        && args.iter().any(|arg| arg.replace('\\', "/").contains("/app/c/"));
    if let (Some(marks), true) = (std::env::var_os("CC_MARKS_DIR"), compiles_a_dependency) {
        let marks = std::path::PathBuf::from(marks);
        let me = std::process::id();
        std::fs::write(marks.join(format!("s.{me}")), "").unwrap();
        let started = |marks: &std::path::Path| {
            std::fs::read_dir(marks)
                .unwrap()
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with("s."))
                .count()
        };
        let mut waited = 0;
        while started(&marks) < 2 {
            waited += 1;
            if waited > 300 {
                std::fs::write(marks.join(format!("alone.{me}")), "").unwrap();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    let status = Command::new(env!("CC_REAL_PATH")).args(&args).status().unwrap();
    std::process::exit(status.code().unwrap_or(1));
}
"#;

/// A compiler for `SHIBA_CC` that waits for a second source of `c/` to start
/// (when `CC_MARKS_DIR` names a directory) and then runs the real one:
/// `unix_script` at `path` where a `#!` line starts it, and on Windows a
/// program `rustc` builds from [`WRAPPER`].
fn wrapper_cc(path: &Path, unix_script: &str) -> String {
    #[cfg(windows)]
    {
        let _ = unix_script;
        let source = path.with_extension("rs");
        fs::write(&source, WRAPPER).expect("wrapper source");
        let program = path.with_extension("exe");
        // `clang` as `shibac` finds it: beside `libclang`, else on `PATH`.
        let clang = std::env::var_os("LIBCLANG_PATH")
            .map(|dir| Path::new(&dir).join("clang.exe"))
            .filter(|path| path.is_file())
            .map_or_else(|| "clang".into(), |path| path.display().to_string());
        let built = Command::new("rustc")
            .env("CC_REAL_PATH", clang)
            .args(["--edition", "2021", "-o"])
            .arg(&program)
            .arg(&source)
            .output()
            .expect("run rustc");
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        program.display().to_string()
    }
    #[cfg(not(windows))]
    {
        fs::write(path, unix_script).expect("cc");
        let made = Command::new("chmod").arg("+x").arg(path).status();
        assert!(made.is_ok_and(|status| status.success()));
        path.display().to_string()
    }
}

/// C's `long` has the size it has in C: 32 bits on Windows.
#[test]
fn a_long_has_the_size_of_the_system() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("app");
    package(&dir, 1);
    let header = "typedef struct { long a; int b; unsigned long c; } V;\nint size(void);\n\
        long less(const V *v);\nlong cval(void);\n";
    fs::write(dir.join("c/v.h"), header).expect("header");
    let source = "#include \"v.h\"\nint size(void) { return (int)sizeof(V); }\n\
        long less(const V *v) { return v->a - v->b - (long)v->c; }\n";
    fs::write(dir.join("c/v0.c"), source).expect("source");
    fs::write(dir.join("c/sum.c"), "").expect("sum");
    let main =
        "import c \"v.h\" as v\n\nfn main() {\n    let one = v::V { a: -5, b: 2, c: 3 }\n    \
        println(\"{}\", unsafe { v::less(&one) })\n    \
        println(\"{}\", unsafe { v::size() } as usize == std::mem::size_of::<v::V>())\n}\n";
    fs::write(dir.join("src/main.shiba"), main).expect("main");
    let output = crate::shibac_cmd()
        .current_dir(&dir)
        .args(["run", "--no-daemon"])
        .output()
        .expect("run shibac");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(text.replace('\r', ""), "-10\ntrue\n", "{errors}");
}

/// It is that of the target, also where the bindings of another one were kept.
#[test]
fn a_long_has_the_size_of_the_target() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("app");
    package(&dir, 1);
    fs::write(
        dir.join("c/v.h"),
        "long cval(void);\nunsigned long more(void);\n",
    )
    .expect("header");
    let main = "import c \"v.h\" as v\n\nfn main() {\n    \
        let a: std::ffi::CLong = unsafe { v::cval() }\n    \
        let b: std::ffi::CULong = unsafe { v::more() }\n    println(\"{a} {b}\")\n}\n";
    fs::write(dir.join("src/main.shiba"), main).expect("main");
    let linux = ["--target", "x86_64-unknown-linux-gnu"];
    for target in [&[][..], &linux[..], &[][..]] {
        let output = crate::shibac_cmd()
            .current_dir(&dir)
            .args(["check", "--no-daemon"])
            .args(target)
            .output()
            .expect("run shibac");
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{target:?}: {errors}");
    }
}

/// Each system, and processors where `char` or `long` differs.
const TARGETS: [&str; 8] = [
    "x86_64-pc-windows-msvc",
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "riscv64-linux-gnu",
    "loongarch64-unknown-linux-gnu",
    "armv7-unknown-linux-gnueabihf",
    "aarch64-apple-darwin",
    "wasm32-wasip1",
];

/// The variable that names the C compiler for `target`.
fn target_variable(target: &str) -> String {
    let triple = target.parse().expect("a triple");
    shiba_link::target_cc_env(&triple)
}

/// Clang reads a header as the target's compiler would, whatever this machine is.
#[test]
fn a_header_is_read_for_the_target() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("app");
    package(&dir, 1);
    fs::write(
        dir.join("c/v.h"),
        "#include <stddef.h>\n#include <stdint.h>\n\
         #if defined(_WIN32)\nint on_windows(void);\n#elif defined(__APPLE__)\nint on_macos(void);\n\
         #elif defined(__wasm__)\nint on_wasi(void);\n#else\nint on_linux(void);\n#endif\n\
         enum Kind { KIND_A, KIND_B = 7 };\n\
         typedef struct { long l; unsigned long u; wchar_t w; char c; signed char s; size_t n; \
         int64_t i; enum Kind k; } T;\n\
         struct Bits { unsigned a : 3; int b; };\nstruct Wide { long double x; };\n\
         long double wide(long double x);\nchar one(void);\n",
    )
    .expect("header");
    let main = "import c \"v.h\" as v\n\n\
        #[cfg(windows)]\nfn here() -> i32 {\n    unsafe { v::on_windows() }\n}\n\n\
        #[cfg(target_os = \"macos\")]\nfn here() -> i32 {\n    unsafe { v::on_macos() }\n}\n\n\
        #[cfg(target_os = \"linux\")]\nfn here() -> i32 {\n    unsafe { v::on_linux() }\n}\n\n\
        #[cfg(target_os = \"wasi\")]\nfn here() -> i32 {\n    unsafe { v::on_wasi() }\n}\n\n\
        fn main() {\n    let one: std::ffi::CChar = unsafe { v::one() }\n    \
        let zero: v::T = unsafe { std::mem::zeroed() }\n    let long: std::ffi::CLong = zero.l\n    \
        let more: std::ffi::CULong = zero.u\n    println(\"{one} {long} {more} {}\", here())\n}\n";
    fs::write(dir.join("src/main.shiba"), main).expect("main");
    for target in TARGETS {
        let output = crate::shibac_cmd()
            .current_dir(&dir)
            .args(["check", "--no-daemon", "--target", target])
            .env("SHIBA_HOME", tmp.path().join("home"))
            .env_remove("WASI_SDK_PATH")
            .env_remove(target_variable(target))
            .output()
            .expect("run shibac");
        let errors = String::from_utf8_lossy(&output.stderr).into_owned()
            + &String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{target}: {errors}");
        let out = dir.join("target/shiba");
        let triple: target_lexicon::Triple = target.parse().expect("a triple");
        let made = if shiba_link::is_host(&triple) {
            out.join("debug/cimport")
        } else {
            out.join(triple.to_string()).join("debug/cimport")
        };
        let text: String = (fs::read_dir(made).expect("the bindings"))
            .map(|entry| entry.expect("an entry").path())
            .filter(|path| path.extension().is_some_and(|end| end == "shiba"))
            .map(|path| fs::read_to_string(path).expect("a module"))
            .collect();
        let (long, wide, char, size) = match target {
            "x86_64-pc-windows-msvc" => ("32", "u16", "i8", "u64"),
            "aarch64-unknown-linux-gnu" => ("64", "u32", "u8", "u64"),
            "riscv64-linux-gnu" => ("64", "i32", "u8", "u64"),
            "armv7-unknown-linux-gnueabihf" => ("32", "u32", "u8", "u32"),
            "wasm32-wasip1" => ("32", "i32", "i8", "u32"),
            _ => ("64", "i32", "i8", "u64"),
        };
        let fields = format!(
            "    pub l: i{long}\n    pub u: u{long}\n    pub w: {wide}\n    pub c: {char}\n    \
             pub s: i8\n    pub n: {size}\n    pub i: i64\n    pub k: Kind\n"
        );
        assert!(text.contains(&fields), "{target}: {text}");
        assert!(text.contains(&format!("fn one() -> {char}")), "{text}");
        // An enum of `int`'s range has its size everywhere.
        assert!(text.contains("pub type Kind = i32"), "{target}: {text}");
        for skipped in ["Bits", "Wide", "wide"] {
            assert!(
                text.contains(&format!("// Skipped `{skipped}`")),
                "{target}: {text}"
            );
        }
    }
}

/// This system's `<string.h>` is not the target's: where it is not named, the error says how.
#[test]
fn a_header_of_the_target_is_named_or_missing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("app");
    package(&dir, 1);
    fs::write(
        dir.join("c/v.h"),
        "#include <string.h>\nint only_there(void);\n",
    )
    .expect("header");
    let main = "import c \"v.h\" as v\n\nfn main() {\n    println(\"{}\", unsafe { v::only_there() })\n}\n";
    fs::write(dir.join("src/main.shiba"), main).expect("main");
    let target = if cfg!(windows) {
        "x86_64-unknown-linux-gnu"
    } else {
        "x86_64-pc-windows-msvc"
    };
    let var = &target_variable(target);
    let check = |cc: Option<String>| {
        let mut command = crate::shibac_cmd();
        command
            .current_dir(&dir)
            .args(["check", "--no-daemon", "--target", target]);
        match cc {
            Some(cc) => command.env(var, cc),
            None => command.env_remove(var),
        };
        let output = command.output().expect("run shibac");
        let text = String::from_utf8_lossy(&output.stderr).into_owned()
            + &String::from_utf8_lossy(&output.stdout);
        (output.status.success(), text)
    };
    let (ok, text) = check(None);
    let told = ["E1016", "'string.h' file not found", target, var];
    assert!(!ok && told.iter().all(|part| text.contains(part)), "{text}");
    // The compiler that it names is never run.
    let there = tmp.path().join("there");
    fs::create_dir_all(&there).expect("mkdir");
    fs::write(there.join("string.h"), "int there(void);\n").expect("string.h");
    let named = there.display().to_string().replace('\\', "/");
    if !named.contains(' ') {
        for cc in [
            format!("no-such-cc -isystem {named} -DX"),
            format!("no-such-cc -I{named}"),
        ] {
            let (ok, text) = check(Some(cc));
            assert!(ok, "{text}");
        }
    }
    let (ok, text) = check(None);
    assert!(!ok, "a check without it gave an old answer: {text}");
}

/// A build for another target asks its compiler for the headers, and asks again when another
/// compiler is named: an unchanged package kept what the first one said.
#[test]
fn a_build_reads_the_headers_of_the_targets_compiler() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("app");
    package(&dir, 1);
    fs::write(
        dir.join("c/v.h"),
        "#include <string.h>\n#include <limits.h>\nTT there(void);\nenum { MOST = PATH_MAX };\n",
    )
    .expect("header");
    let main = |int: &str| {
        format!(
            "import c \"v.h\" as v\n\nfn main() {{\n    let n: {int} = unsafe {{ v::there() }}\n    \
             println(\"{{n}} {{}}\", v::MOST)\n}}\n"
        )
    };
    // Not this machine's, whose compiler is not asked.
    let (target, its) = if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        ("x86_64-unknown-linux-gnu", "x86_64-linux-gnu")
    } else {
        ("aarch64-unknown-linux-gnu", "aarch64-linux-gnu")
    };
    let compiler = |name: &str, int: &str| {
        let root = tmp.path().join(name);
        let (own, libc) = (root.join("own"), root.join("libc"));
        fs::create_dir_all(&own).expect("mkdir");
        fs::create_dir_all(&libc).expect("mkdir");
        // As gcc's does: with clang's before it, the guard hides the library's.
        let limits = "#ifndef _GCC_LIMITS_H_\n#include_next <limits.h>\n#endif\n";
        fs::write(own.join("limits.h"), limits).expect("limits.h");
        fs::write(libc.join("limits.h"), "#define PATH_MAX 4096\n").expect("limits.h");
        fs::write(libc.join("stdio.h"), "").expect("stdio.h");
        fs::write(libc.join("string.h"), format!("typedef {int} TT;\n")).expect("string.h");
        let said = format!(
            "Target: {its}\n#include <...> search starts here:\n {}\n {}\n\
             End of search list.\n",
            own.display(),
            libc.display()
        );
        fs::write(root.join("said"), said).expect("said");
        let said = root.join("said").display().to_string();
        let (file, text) = if cfg!(windows) {
            ("cc.cmd", format!("@type \"{said}\" 1>&2\r\n"))
        } else {
            ("cc", format!("#!/bin/sh\ncat '{said}' >&2\n"))
        };
        let path = root.join(file);
        fs::write(&path, text).expect("cc");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        path.display().to_string()
    };
    let (one, two) = (compiler("one", "int"), compiler("two", "long long"));
    if one.contains(' ') {
        return;
    }
    let build = |cc: &str| {
        let output = crate::shibac_cmd()
            .current_dir(&dir)
            .args([
                "build",
                "--no-daemon",
                "--emit",
                "object",
                "--target",
                target,
            ])
            .env(target_variable(target), cc)
            .output()
            .expect("run shibac");
        let text = String::from_utf8_lossy(&output.stderr).into_owned()
            + &String::from_utf8_lossy(&output.stdout);
        (output.status.success(), text)
    };
    fs::write(dir.join("src/main.shiba"), main("i32")).expect("main");
    for _ in 0..2 {
        let (ok, text) = build(&one);
        assert!(ok, "{text}");
    }
    let (ok, text) = build(&two);
    assert!(
        !ok && text.contains("i64"),
        "the first one's headers: {text}"
    );
    fs::write(dir.join("src/main.shiba"), main("i64")).expect("main");
    let (ok, text) = build(&two);
    assert!(ok, "{text}");
}

/// The sources of a C dependency compile at once, not one by one.
#[test]
fn c_sources_compile_in_parallel() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("app");
    package(&dir, 3);
    // A compiler whose `v` objects each wait (up to 30 s) for a second one to
    // start: one by one, the first waits alone.
    let marks = tmp.path().join("marks");
    fs::create_dir_all(&marks).expect("marks");
    let cc = tmp.path().join("slow-cc");
    let cc = wrapper_cc(
        &cc,
        &format!(
            "#!/bin/sh\nm='{}'\ncase \" $* \" in *\" -c \"*/app/c/*|*/app/c/*\" -c \"*)\n\
             : > \"$m/s.$$\"; i=0\n\
             while [ \"$(ls \"$m\" | grep -c '^s\\.')\" -lt 2 ]; do\n\
             i=$((i+1)); if [ $i -gt 300 ]; then : > \"$m/alone.$$\"; break; fi; sleep 0.1\n\
             done;;\nesac\nexec cc \"$@\"\n",
            marks.display()
        ),
    );
    let output = crate::shibac_cmd()
        .current_dir(&dir)
        .args(["run", "--no-daemon"])
        .env("SHIBA_CC", &cc)
        .env("CC_MARKS_DIR", &marks)
        .env("SHIBA_C_CACHE", "0")
        .output()
        .expect("run shibac");
    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        text.trim(),
        "6",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let names: Vec<String> = fs::read_dir(&marks)
        .expect("marks")
        .map(|entry| {
            entry
                .expect("mark")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        names.iter().filter(|n| n.starts_with("s.")).count(),
        4,
        "{names:?}"
    );
    assert!(!names.iter().any(|n| n.starts_with("alone.")), "{names:?}");
}

/// A header replaced by an older one is compiled: a Windows copy keeps the dates of its source.
#[test]
fn an_older_header_is_a_change() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("app");
    package(&dir, 1);
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(30);
    let header = |n: i32| {
        let path = tmp.path().join(format!("{n}.h"));
        fs::write(&path, format!("#define N {n}\n")).expect("older");
        let file = fs::File::options().write(true).open(&path);
        file.and_then(|file| file.set_modified(old)).expect("age");
        // Two ticks of the clock that dates files.
        std::thread::sleep(std::time::Duration::from_millis(40));
        path
    };
    let (older, same_date) = (header(2), header(3));
    fs::write(dir.join("c/n.h"), "#define N 1\n").expect("header");
    let source = "#include \"n.h\"\nlong part0(void) { return N; }\n";
    fs::write(dir.join("c/v0.c"), source).expect("source");
    let run = || {
        let output = crate::shibac_cmd()
            .current_dir(&dir)
            .args(["run", "--no-daemon"])
            .env("SHIBA_C_CACHE", "0")
            .output()
            .expect("run shibac");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    assert_eq!(run(), "1");
    assert_eq!(run(), "1");
    fs::copy(&older, dir.join("c/n.h")).expect("replace");
    assert_eq!(run(), "2");
    fs::copy(&same_date, dir.join("c/n.h")).expect("replace");
    assert_eq!(run(), "3");
}

/// `shibac run` in `dir` with the C cache under `home`: stdout, and the
/// `c-objects hit N miss M` line.
fn run_cached(dir: &Path, home: &Path, env: &[(&str, &str)]) -> (String, String) {
    let _ = fs::remove_dir_all(dir.join("target"));
    let mut command = crate::shibac_cmd();
    command
        .current_dir(dir)
        .args(["run", "--no-daemon"])
        .env("SHIBA_HOME", home)
        .env("SHIBA_TIMINGS", "1")
        .env_remove("SHIBA_C_CACHE")
        .env_remove("SHIBA_CC");
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().expect("run shibac");
    let errors = String::from_utf8_lossy(&output.stderr);
    let line = errors
        .lines()
        .find(|line| line.starts_with("c-objects"))
        .unwrap_or_default()
        .to_string();
    (
        String::from_utf8_lossy(&output.stdout).trim().to_string(),
        line,
    )
}

/// A clean build takes its C objects from `$SHIBA_HOME/cache/c`, keyed
/// by content: a header, a flag or the compiler is a miss, so is a corrupt
/// entry, and `SHIBA_C_CACHE=0` and `shibac clean --cache` leave it out.
#[test]
fn c_objects_are_shared_between_clean_builds() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let dir = tmp.path().join("app");
    package(&dir, 3);
    let all = |hit: usize, miss: usize| format!("c-objects hit {hit} miss {miss}");
    assert_eq!(run_cached(&dir, &home, &[]), ("6".into(), all(0, 4)));
    // A second clean build compiles no C.
    assert_eq!(run_cached(&dir, &home, &[]), ("6".into(), all(4, 0)));
    assert_eq!(
        run_cached(&dir, &home, &[("SHIBA_C_CACHE", "0")]),
        ("6".into(), all(0, 4))
    );
    // A header every source includes.
    let header = dir.join("c/v.h");
    let text = fs::read_to_string(&header).expect("header");
    fs::write(&header, format!("/* edited */\n{text}")).expect("edit");
    assert_eq!(run_cached(&dir, &home, &[]), ("6".into(), all(0, 4)));
    assert_eq!(run_cached(&dir, &home, &[]), ("6".into(), all(4, 0)));
    // A flag, then another compiler.
    let flagged_cc = format!("{REAL_CC} -DSHIBA_FLAGGED=1");
    let flagged = [("SHIBA_CC", flagged_cc.as_str())];
    assert_eq!(run_cached(&dir, &home, &flagged), ("6".into(), all(0, 4)));
    let cc = tmp.path().join("other-cc");
    let cc = wrapper_cc(&cc, "#!/bin/sh\nexec cc \"$@\"\n");
    let other = [("SHIBA_CC", cc.as_str())];
    assert_eq!(run_cached(&dir, &home, &other), ("6".into(), all(0, 4)));
    // Truncated objects are misses that rebuild, not a link error.
    for entry in fs::read_dir(home.join("cache/c")).expect("cache").flatten() {
        if entry.path().extension().is_some_and(|ext| ext == "o") {
            let bytes = fs::read(entry.path()).expect("object");
            fs::write(entry.path(), &bytes[..bytes.len() / 2]).expect("truncate");
        }
    }
    assert_eq!(run_cached(&dir, &home, &[]), ("6".into(), all(0, 4)));
    assert_eq!(run_cached(&dir, &home, &[]), ("6".into(), all(4, 0)));
    let cleaned = crate::shibac_cmd()
        .args(["clean", "--cache"])
        .env("SHIBA_HOME", &home)
        .env_remove("SHIBA_C_CACHE")
        .output()
        .expect("clean --cache");
    assert!(cleaned.status.success(), "{cleaned:?}");
    assert!(!home.join("cache/c").exists());
    assert_eq!(run_cached(&dir, &home, &[]), ("6".into(), all(0, 4)));
}
