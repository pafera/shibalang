# Architecture

`shibac` compiles shiba source to a native program or a WebAssembly module. This page follows a program through the compiler, lists the crates, and explains the parts that are hard to see from one file. The language itself is described in [SPEC.md](../SPEC.md).

## From source to binary

`Session::compile_package` in `crates/shiba_driver/src/lib.rs` runs a build. The steps are:

1. **Reuse.** If nothing changed since the last build, stop here (see [Incremental builds](#incremental-builds)).
2. **Load.** Run any `build.shiba` script in a sandbox. Choose the `std` files the program needs. Read, lex and parse all files in parallel. `import c`, `import cpp` and `import python` lines become generated modules.
3. **Expand.** Remove items whose `#[cfg]` is false, write out derives, and read `include_str` files.
4. **Resolve.** Give each definition an id and link each name to its definition. The result is HIR, the syntax tree with names resolved.
5. **Collect types.** Build `GlobalCtxt`, which holds every signature, type, trait and impl in the package.
6. **Check bodies.** For each function body, in parallel: infer types, lower it to SIR, check moves and borrows, then insert drops. SIR is a graph of basic blocks, like Rust's MIR.
7. **Monomorphize.** Start at `main` (or the exported functions) and list each function with the concrete types it is used with. One such pair is an instance.
8. **Generate code.** Cranelift compiles debug builds. LLVM compiles release and WebAssembly builds.
9. **Link.** The C compiler links the objects, the C runtime and any C libraries.

`shibac check` stops after step 6. An error in one body does not stop the others from being checked.

## Crates

In pipeline order. Paths are inside `crates/<name>/src/`.

| Crate | What it does | Start reading in |
|---|---|---|
| `shiba_span` | source positions and the table of files | `lib.rs` |
| `shiba_diag` | diagnostics, error codes, fixes, text and JSON output | `lib.rs`, `codes.rs` |
| `shiba_lexer` | text to tokens; decides which newlines end a statement | `lib.rs` |
| `shiba_ast` | the syntax tree and interned names | `lib.rs` |
| `shiba_parser` | tokens to syntax tree | `lib.rs`, `expr.rs` |
| `shiba_fmt` | the formatter, and the signatures `shibac api` prints | `lib.rs` |
| `shiba_hir` | the resolved tree and definition ids | `lib.rs`, `item.rs`, `node.rs` |
| `shiba_resolve` | `#[cfg]`, derives, attributes, name resolution | `collect.rs`, then `resolve.rs` |
| `shiba_types` | types and the interner that stores them | `ty.rs`, `ctxt.rs` |
| `shiba_typeck` | type inference, traits, patterns, constant evaluation | `check.rs`, `solve.rs` |
| `shiba_sir` | SIR and the lowering from typed HIR | `body.rs`, `lower.rs` |
| `shiba_borrowck` | move and borrow checks; inserts drops | `lib.rs`, `movecheck.rs`, `drops.rs` |
| `shiba_mono` | instances, type layout, symbol names | `instance.rs`, `layout.rs` |
| `shiba_codegen` | the Cranelift backend | `lib.rs`, `func.rs` |
| `shiba_codegen_llvm` | the LLVM backend | `emit.rs`, `lower.rs` |
| `shiba_link` | runs the linker; finds the runtime and cross compilers | `lib.rs` |
| `shiba_cimport` | reads C and C++ headers through libclang | `lib.rs` |
| `shiba_pkg` | `shiba.toml`, versions, the lock file, registries | `manifest.rs`, `resolve.rs` |
| `shiba_driver` | runs the passes and caches their results | `lib.rs` |
| `shiba_rsimport` | `shibac import`: rewrites Rust into shiba ([design](design/importer.md)) | `lib.rs`, `rules.rs` |
| `shibac` | the command line, test runner, language server and daemon | `cli.rs`, `commands.rs` |
| `shiba_eval` | measures how well AI models write shiba | `lib.rs` |

Outside `crates/`, `runtime/shiba_rt/` is the C runtime that every program links, and `std/src/` is the standard library, written in shiba.

## Core data structures

- **`Span`**: a file id and a start and end byte offset.
- **`Symbol`**: an interned name. Two equal names have the same number.
- **`DefId`**: a definition, such as a function, struct or impl. **`HirId`** is a node inside a definition's body.
- **`DefPathHash`**: a hash of a definition's path. Use it when an id must be the same in two builds.
- **`Ty`**: a type, stored as an index into the interner in `TyCtxt`. Two equal types have the same index. Threads share the interner, so the indexes differ from run to run. Never let their order affect output.
- **`GlobalCtxt`**: everything known about items outside their bodies.
- **`TypeckResults`**: what type checking learned about one body: the type of each node, the coercions, and which method each call means.
- **SIR `Body`**: locals, basic blocks and terminators. A `Place` is a local plus a path of fields, derefs and indexes. Local 0 is the return value.
- **`Instance`**: a function with concrete types, a type's drop glue (the code that drops its value), or a vtable.

`shiba_mono::layout` decides how a type sits in memory, and both backends must follow it. Fields are sorted by alignment unless the struct is `#[repr(c)]`. An enum with one pointer variant and one empty variant uses null for the empty one. The native calling convention is not stable.

## Diagnostics and fixes

Every code is declared once in `crates/shiba_diag/src/codes.rs`, with the text that `shibac explain <code>` prints. `E` codes are errors, `W` codes are warnings and `P` codes are panics at run time. The test `crates/shiba_driver/tests/coverage.rs` requires a test for each code.

A diagnostic holds a code, a message, spans and any fixes. A fix is a list of text edits with a confidence:

- `certain`: the edit is right. `shibac fix` applies it.
- `likely`: a person or a model should read it first.

`shibac fix` checks the program again after it edits, and undoes its edits if they made things worse.

One mistake should give one error. After an error, the compiler uses an error type (`TyKind::Error`) or error name (`Res::Err`), and later passes stay quiet about anything that touches it. Bad input must give a diagnostic, never a compiler panic.

`W0006` (an accepted Rust spelling) and most `W0008` (a longer way to say something) are recorded but not shown. `--canonical` shows them. The driver always reports them; `shibac` decides what to hide.

## Incremental builds

**The rule: a build that reuses work gives the same result as a clean build.** This covers warnings and output files. `crates/shiba_driver/tests/incremental.rs` tests it. [Release builds](#release-builds) have one exception for function placement.

The cache is in `.incremental/` in the build's output directory. `manifest.json` lists what the last build made. `cgu/` holds object files and `mono.bin` the instances. The code is in `shiba_driver/src/incremental.rs` and `partial.rs`.

One process at a time builds in an output directory: it holds `target/shiba/<profile>.lock`, and others wait. The lock ends before a program or a test runs. `check` takes it only if the package or a dependency has a `build.shiba`. `test` runs its programs under names of their own (`<name>.run-<process>-<n>`), so that a build in the meantime does not replace them. The code is in `shibac/src/target_lock.rs`.

A build tries these in order:

1. **Same files.** Every file has the same size and time, and the last build reported nothing. No work.
2. **Same content.** The contents match. Print the last report again.
3. **Some bodies changed.** Check only those bodies and the ones that depend on them.

Work is reused by key. A key is a hash of everything the work read:

- The *global* key covers the compiler, target, profile and options. If it changes, nothing is reused.
- An *item* key covers a signature and, through the names it mentions, the signatures it depends on. A function's body is not part of its signature, except for `const fn`, functions that return `impl Trait`, and bodies that declare types.
- A *body* key covers the body's text and the items it names. It does not cover its line number, so an edit above a function does not cause a new check. Line numbers for panic messages are in a separate small object.

A key that covers too much costs time. A key that covers too little gives wrong output. When a pass starts to read something new, add it to the key. When the format or meaning of the cache changes, raise `CACHE_FORMAT`.

Debug builds write one object per *codegen unit*, a group of modules. An unchanged unit keeps its object, and the link is skipped if none of its inputs changed. Warnings are stored and shown again. Bodies with errors are always checked again.

Objects can also be shared between projects, in `~/.shiba/cache/units`. `SHIBA_SHARED_CACHE` moves the directory, or turns it off when empty.

Cache files are written under a temporary name and then renamed. A cache directory that is a symlink is not used.

To see what happened, set `SHIBA_TIMINGS=1` for the time of each pass, or `SHIBA_INVALIDATED=1` for the reason a body was checked again.

## Resident compiler

A daemon is a background `shibac` that keeps parsed files and types in memory. `shibac check` starts one. `build` and `test` use one that is already running. `--daemon` and `--no-daemon`, or `SHIBA_DAEMON=1` and `SHIBA_DAEMON=0`, override this. Windows has no daemon.

The code is in `crates/shibac/src/daemon.rs` (the server) and `crates/shiba_driver/src/resident.rs` (what is kept). The language server uses the same `Resident` type.

- One daemon serves all of a user's packages, for one `shibac` binary. A rebuilt `shibac` starts its own.
- It serves one request at a time.
- It refuses a client whose environment differs in a way that could change the build. That client compiles by itself. So does any client that cannot reach a daemon, so a daemon failure never fails a build.
- It exits after 10 idle minutes (`SHIBA_DAEMON_IDLE`, in seconds). Above 4096 MiB (`SHIBA_DAEMON_MAX_MB`) it drops the packages used least recently.
- Its socket is in a directory only the user can open, and it checks the user id of each client.

It trusts a file's size, modification time and change time only if both times were at least two seconds old when the build began. A newer file is read again, because a second edit might not change its times.

If only function bodies changed, it also keeps the resolved package and `GlobalCtxt`, and resolves the changed bodies again. Definition ids must then stay the same.

## Release builds

`--release` uses LLVM. A `shibac` built without the `llvm` feature refuses it, unless the profile sets `backend = "cranelift"`.

LLVM is slow on one large module, so the compiler splits a large program into *partitions* and compiles them in parallel. The code is in `crates/shiba_codegen_llvm/src/emit.rs`:

- A program below `SPLIT_FLOOR` instructions is one module. So is any library, and any program with `lto = "fat"`.
- Otherwise there are 4 to 32 partitions, always a power of two. The number depends on the program and never on the machine, because the output must not depend on the machine.
- Each function belongs to one partition, picked by a hash of its module. Large modules are split by function.
- A partition also gets copies of small functions from other partitions, so LLVM can inline them. `IMPORT_LIMIT`, `IMPORT_SMALL` and `IMPORT_FAN` decide which. More copies make faster programs and slower rebuilds.
- Each constant is defined in exactly one partition.

**Reuse.** Partition objects are stored under `.incremental/llvm/` by a hash of their input. After an edit, only the partitions that hold the changed code, or a copy of it, are compiled again. Changed functions may move to a small extra partition to save time. The binary can then differ from a clean build in where functions sit, but not in what it does. Undoing the edit gives the clean binary again.

Useful settings: `SHIBA_LLVM_TIME=1` prints times and sizes, `SHIBA_LLVM_SPLIT=<n>` sets the number of partitions, and `SHIBA_LLVM_PARTIAL=0` turns off reuse after an edit.

## WebAssembly

The target is `wasm32-wasip1`. It always uses LLVM and always builds a program, not a library.

It needs wasi-sdk, a C compiler and C library for WebAssembly. `sh scripts/fetch-wasi-sdk.sh` installs it in `~/.shiba/wasi-sdk`; `WASI_SDK_PATH` names another copy. The runtime for this target is built on the first link.

```sh
shibac run --target wasm32-wasip1    # runs under node
```

- Pointers and `usize` are 32 bits. Take the size from the target, never from the host.
- Threads, networking and child processes do not exist there. Calling them panics with `P0007`.
- A panic ends the program with exit code 134 and drops nothing, even with `panic = "unwind"`. `catch_unwind` does not catch it.
- The linker treats warnings as errors. A call whose signature does not match is only a warning, but would stop the program when it runs.
- C functions that take or return a struct by value do not follow the WebAssembly C calling convention.

A test in `tests/run/` that cannot run there starts with `//! wasm: skip <reason>`.

## Standard library loading

`std` is shiba source that is compiled with each program. Three things keep that fast.

**Only the modules in use are loaded.** `shiba_driver/src/lazy.rs` scans the program's words before parsing. It loads a `std` module when the program writes its path or uses a name that one of its traits declares, then does the same for the modules it loaded. Some core modules always load. If you add syntax that reaches `std` without naming it, teach `lazy.rs` about it. The `lazy_select_*` tests compare its choice with the modules a program really uses.

**`std` bodies are checked only when used.** A body that no instance reaches is not type checked. `SHIBA_CHECK_STD=1` checks all of them. Use it after a change to `std`.

**Ids do not move.** Each `std` file has a fixed range of `DefId`s (`shiba_resolve/src/layout.rs`), whether or not other files are loaded. The ranges have gaps where a file is not loaded, so code that walks all definitions must expect holes. The sizes are cached on disk. If the files do not fit the ranges, ids are given out in order instead.

Because ranges are fixed, one process can also resolve `std` once and share it between sessions (`std_front.rs`). The test suite does this.

Put large tables in a module of their own, so that programs that do not need them do not load them. `std/src/normalize/` and `std/src/tuple_big.shiba` are examples.

## Panics and drops

`shiba_borrowck/src/drops.rs` adds a `Drop` step to SIR wherever a value goes out of scope. If a value may already have been moved, a hidden boolean, the *drop flag*, records whether it is still there. The same pass lists what each point must drop if a panic starts there.

What a panic does depends on where it happens:

| | `panic = "abort"` (default) | `panic = "unwind"` |
|---|---|---|
| main thread | ends the program, drops nothing | drops its values, then ends the program |
| spawned thread | drops its values; `join` returns an error | the same |
| inside `catch_unwind` on the main thread | ends the program | drops, then `catch_unwind` returns an error |

A panic that ends the program gives exit code 101, as in Rust. With `panic = "abort"` written in the profile it aborts instead (134), so that a program imported from Rust ends as before.

A panicking thread also releases its locks and marks them poisoned. A panic inside a drop that is already part of a panic aborts the program. So does a panic that would leave an `extern "c"` function, because C code cannot unwind.

The two backends find the values to drop in different ways:

- LLVM uses landing pads and the platform's unwinder. On Windows the runtime reads the landing pad tables itself ([windows.md](windows.md)).
- Cranelift writes a table of stack offsets, drop flags and drop functions to the `shiba_unw` section. The runtime follows frame pointers and reads the table (`runtime/shiba_rt/thread.c`).

Neither adds steps to code that does not panic. `shiba_mono/src/unwind.rs` finds functions that cannot panic, so they need no cleanup code.

A local of 1 MiB or more is stored on the heap (`HEAP_SLOT`), so that it does not overflow the stack.

## Primitive operators

`a + b` on two `i32` values is not a call to `Add::add`. `shiba_sir/src/lower.rs` turns operators on primitive types into `BinOp`, or into `CheckedBinOp` followed by an `Assert` that panics on overflow.

In generic code the type is not known yet, so `a == b` with `T: PartialEq` is a trait call. When monomorphization finds that `T` is a primitive, `builtin_op` in `shiba_mono/src/instance.rs` turns the call back into the built-in operator. The type checker also accepts a primitive where an operator trait is required, even if `std` has no impl for it.

Division by zero is always checked. `overflow-checks = false` in a profile turns off only the overflow checks on `+`, `-` and `*`.
