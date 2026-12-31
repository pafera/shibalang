//! Every fenced block of `SPEC.md`, so the spec and the compiler cannot drift
//! apart. Each block is listed below, in order, by its first line; a block
//! that is shibalang either compiles (and runs, when it has `main`) as it is
//! or after a minimal wrap, or says why it cannot.

use std::fs;
use std::path::Path;
use std::process::Command;

use shiba_driver::{Emit, Options, PackageSource, Session, StdCache};

/// What the test does with one block.
enum Kind {
    /// Not shibalang: a grammar, a listing, JSON, TOML, a command list.
    Text,
    /// A whole file: built, and run when it has `main`, which must exit 0.
    Program,
    /// Compiled as `before` + the block with `replace` applied + `after`,
    /// then run when it has `main`, which must exit with `exit`.
    Wrapped {
        before: &'static str,
        after: &'static str,
        replace: &'static [(&'static str, &'static str)],
        exit: i32,
    },
    /// Shibalang that v0.1 cannot compile, and why.
    Fragment(&'static str),
}

struct Example {
    /// The block's first line, so an edit to `SPEC.md` that moves blocks
    /// fails here rather than testing the wrong one.
    first: &'static str,
    kind: Kind,
}

const SHAPE: &str = "enum Shape {\n    Circle(f64)\n    Rect {\n        w: f64\n        h: f64\n    }\n    Empty\n}\n\n";

const fn wrap(before: &'static str, after: &'static str) -> Kind {
    Kind::Wrapped {
        before,
        after,
        replace: &[],
        exit: 0,
    }
}

const EXAMPLES: &[Example] = &[
    // §2
    Example { first: "ident      = [a-z_][a-z0-9_]*          // values, functions, modules, fields", kind: Kind::Text },
    Example { first: "integer   = decimal | 0x hex | 0b binary | 0o octal, with optional _ separators and mandatory-if-ambiguous type suffix (i32, u8, f64 ...)", kind: Kind::Text },
    Example { first: "as      break   const   continue  else    enum    extern  false", kind: Kind::Text },
    // §3.1-3.3: type listings
    Example { first: "i8 i16 i32 i64 i128 isize", kind: Kind::Text },
    Example { first: "[T; N]        // fixed array", kind: Kind::Text },
    Example { first: "String  Vec<T>  Map<K, V>  Set<T>  Box<T>  Rc<T>  Arc<T>", kind: Kind::Text },
    // §3.4
    Example { first: "struct Point {", kind: Kind::Program },
    // §3.5
    Example { first: "enum Shape {", kind: Kind::Program },
    Example {
        first: "enum E {",
        kind: wrap("", "\nfn main() {\n    assert_eq(E::B as i64, 2)\n    assert_eq(E::C as i64, -4)\n}\n"),
    },
    // §3.6: `impl Area for Shape` elides its body as `{ ... }`.
    Example {
        first: "trait Area {",
        kind: Kind::Wrapped {
            before: SHAPE,
            after: "\nfn main() {\n    let shape = Shape::Empty\n    println(shape.describe())\n}\n",
            replace: &[("{ ... }", "{\n        return 0.0\n    }")],
            exit: 0,
        },
    },
    // §3.7
    Example {
        first: "fn max<T>(a: T, b: T) -> T where T: Ord {",
        kind: wrap("", "\nfn main() {\n    assert_eq(max(3, 9), 9)\n    assert_eq(max('b', 'a'), 'b')\n}\n"),
    },
    // §3.8
    Example { first: "type Id = u64", kind: Kind::Program },
    // §5.1: statements, and `compute` is the reader's.
    Example {
        first: "let x: i32 = 5",
        kind: wrap("fn compute() -> i64 {\n    return 7\n}\n\nfn main() {\n", "    y += x\n    assert_eq(z, 7)\n}\n"),
    },
    // §5.1: constants
    Example {
        first: "const XS: [i64; 3] = [1, 2, 3]",
        kind: wrap("", "\nfn main() {\n    assert_eq(SECOND, 20)\n    unsafe {\n        COUNTS[3] += XS[2] as u32\n        assert_eq(COUNTS[3], 3)\n    }\n}\n"),
    },
    // §5.3
    Example {
        first: "if cond { } else if cond { } else { }",
        kind: Kind::Fragment("a syntax summary: `cond`, `iterable`, `n` and `expr` are placeholders"),
    },
    // §5.4
    Example {
        first: "fn area(shape: &Shape) -> f64 {",
        kind: wrap(SHAPE, "\nfn main() {\n    let rect = Shape::Rect { w: 2.0, h: 3.0 }\n    assert(area(&rect) == 6.0, \"rect\")\n    assert(area(&Shape::Circle(1.0)) > 3.0, \"circle\")\n}\n"),
    },
    // §5.5
    Example { first: "pub fn add(a: i32, b: i32) -> i32 {", kind: Kind::Program },
    // §5.6: statements, and `captured` is the reader's.
    Example {
        first: "let f = fn(x: i32) -> i32 { x * 2 }",
        kind: wrap("fn main() {\n    let captured: i32 = 1\n", "    assert_eq(f(2) + g(2), 7)\n}\n"),
    },
    // §5.7: run against a file that does not exist and against this one.
    Example {
        first: "fn read(path: &str) -> Result<String, Error> {",
        kind: wrap("use std::fs\n\n", "\nfn main() {\n    assert(read(\"/no/such/file\").is_err(), \"missing\")\n    assert(read(\"src/main.shiba\").is_ok(), \"present\")\n}\n"),
    },
    // §6
    Example {
        first: "use pkg::geometry::Shape",
        kind: Kind::Fragment("imports from a `geometry` module and a `serde` dependency the example does not define"),
    },
    // §7: the attribute list
    Example { first: "#[derive(Trait, ...)]              // and `SoA`, see below", kind: Kind::Text },
    // §8.1
    Example { first: "extern \"c\" {", kind: Kind::Program },
    Example {
        first: "import c \"counter.h\" as counter",
        kind: Kind::Fragment("needs the C header `counter.h`"),
    },
    // §8.2
    Example {
        first: "import cpp \"mylib.hpp\" as mylib { std = \"c++17\", link = \"mylib\" }",
        kind: Kind::Fragment("needs a C++ header and the library `mylib`, which no test machine has"),
    },
    // §8.3: shiba.toml
    Example { first: "[dependencies.rust]", kind: Kind::Text },
    // §8.4
    Example {
        first: "use std::python",
        kind: Kind::Fragment("needs `python3` and its shared library, which the test machine may lack"),
    },
    // §8.6
    Example { first: "#[export(name = \"shiba_add\")]", kind: Kind::Program },
    // §10: the module list
    Example { first: "std::io        Read, Write, Seek, Cursor, Error, ErrorKind, SeekFrom, copy, sink, empty, BufReader, BufWriter, stdin, stdout, stderr, stdout_fd, stderr_fd", kind: Kind::Text },
    // §11
    Example { first: "source ──▶ lexer ──▶ parser ──▶ AST", kind: Kind::Text },
    Example { first: "{", kind: Kind::Text },
    Example { first: "shibac new <name> [--lib]           create package", kind: Kind::Text },
    Example { first: "pub struct Regex", kind: Kind::Text },
    Example { first: "$ shibac api std::json::Object", kind: Kind::Text },
    // §12
    Example { first: "mypkg/", kind: Kind::Text },
    Example { first: "[package]", kind: Kind::Text },
    Example { first: "[dependencies]", kind: Kind::Text },
    // §12.4
    Example { first: "shiba:link-lib=m", kind: Kind::Text },
    // §12.5
    Example { first: "[bundle]", kind: Kind::Text },
    // §13: `add` and `parse` are the reader's; `main` runs both tests.
    Example {
        first: "#[test]",
        kind: wrap(
            "fn add(a: i64, b: i64) -> i64 {\n    return a + b\n}\n\nfn parse(text: &str) -> Result<i64, String> {\n    if text.is_empty() {\n        return Err(String::from(\"empty\"))\n    }\n    return Ok(text.len() as i64)\n}\n\n",
            "\nfn main() {\n    adds()\n    fails_on_empty()\n}\n",
        ),
    },
    Example { first: "{\"name\": \"mypkg::math::adds\", \"status\": \"pass\", \"duration_ms\": 0.02}", kind: Kind::Text },
    Example { first: "{\"name\": \"mypkg::math::fib\", \"status\": \"pass\", \"ns_per_iter\": 12.5, \"deviation\": 0.75, \"instructions_per_iter\": 96.0, \"allocations_per_iter\": 1.0}", kind: Kind::Text },
    // §15
    Example { first: "file        = { item } ;", kind: Kind::Text },
    // §16: without `config.json`, `main` returns the `Err` and exits 1.
    Example {
        first: "use std::fs",
        kind: Kind::Wrapped { before: "", after: "", replace: &[], exit: 1 },
    },
];

/// The fenced blocks of `SPEC.md`, in order.
fn blocks() -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../SPEC.md");
    let text = shiba_eval::read_doc(&path).expect("read SPEC.md");
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            match current.take() {
                Some(block) => blocks.push(block),
                None => current = Some(String::new()),
            }
            continue;
        }
        if let Some(block) = &mut current {
            block.push_str(line);
            block.push('\n');
        }
    }
    assert!(current.is_none(), "SPEC.md has an unclosed fence");
    blocks
}

#[test]
fn every_spec_example_is_listed_and_compiles() {
    if crate::pool::filtered() {
        return;
    }
    let blocks = blocks();
    let firsts: Vec<&str> = blocks
        .iter()
        .map(|block| {
            block
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("")
        })
        .collect();
    let listed: Vec<&str> = EXAMPLES.iter().map(|example| example.first).collect();
    assert_eq!(firsts, listed, "SPEC.md's blocks and EXAMPLES differ");
    let mut failures = Vec::new();
    for (index, (block, example)) in blocks.iter().zip(EXAMPLES).enumerate() {
        let (source, exit) = match &example.kind {
            Kind::Text => continue,
            Kind::Fragment(reason) => {
                assert!(!reason.is_empty(), "block {index} needs a reason");
                continue;
            }
            Kind::Program => (block.clone(), 0),
            Kind::Wrapped {
                before,
                after,
                replace,
                exit,
            } => {
                let mut body = block.clone();
                for (from, to) in *replace {
                    assert!(body.contains(from), "block {index} has no `{from}`");
                    body = body.replace(from, to);
                }
                (format!("{before}{body}{after}"), *exit)
            }
        };
        if let Err(why) = build_and_run(&source, exit) {
            failures.push(format!(
                "block {index} (`{}`): {why}\n{source}",
                example.first
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// Build `source` as a package's `main.shiba`; run it when it has `main`.
fn build_and_run(source: &str, exit: i32) -> Result<(), String> {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(src.join("main.shiba"), source).expect("write the example");
    let mut package = PackageSource::load("example", dir.path()).expect("load the example");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let has_main = source.contains("fn main(");
    let mut options = Options {
        root: dir.path().to_path_buf(),
        out_dir: dir.path().join("out"),
        emit: if has_main { Emit::Exe } else { Emit::Object },
        ..Options::default()
    };
    // A block that declares `#[test]` functions is compiled the way `shibac
    // test` compiles one, or `#[cfg(test)]` would drop them.
    if source.contains("#[test]") {
        options.config.test = true;
    }
    let mut session = Session::new(options);
    session.share_std(StdCache::global());
    let artifacts = session
        .compile_package(&package)
        .map_err(|why| format!("{why}\n{}", session.render_diagnostics()))?;
    if !has_main {
        return Ok(());
    }
    let output = artifacts.output.ok_or("nothing was linked")?;
    let child = Command::new(&output)
        .current_dir(dir.path())
        .output()
        .map_err(|why| why.to_string())?;
    match child.status.code() {
        Some(code) if code == exit => Ok(()),
        code => Err(format!(
            "exited with {code:?}, not {exit}\nstderr: {}",
            String::from_utf8_lossy(&child.stderr)
        )),
    }
}
