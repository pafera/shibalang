# How `shibac import` works

```sh
shibac import <rust_project> <shiba_project>
```

`shibac import` reads a Cargo package or workspace and writes a shiba project. It rewrites what differs from Rust and writes `PORT.md`, which lists what is left to do.

## 1. Goal

shibalang does not accept every Rust program, and does not try to. The importer rewrites Rust into valid shiba instead. When shiba rejects a Rust form, fix it with the first of these that works:

1. a rewrite in the importer
2. a bundled package with the crate's API
3. an addition to `std`
4. a compiler change, only when no rewrite keeps the behaviour

Two rules always hold:

- A rewrite keeps the program's behaviour. Where it cannot, or cannot prove that it does, `PORT.md` names the file and line. Code that compiles and quietly behaves differently is worse than an error.
- Soundness is separate. A program that shiba accepts and miscompiles is a compiler bug.

The importer does not run procedural macros, port front ends (TypeScript, HTML), or keep the two projects in sync later.

## 2. Differences that shape the design

| Difference | What the importer does |
|---|---|
| A line break can end an expression, so an operator at the start of a line may begin a new statement | R1 moves the operator to the line above |
| Every file under `src/` is a module, even if no `mod` names it | copies only the files a crate root reaches |
| `lib.shiba` and `main.shiba` cannot share a package | splits them into two packages (§5.2) |
| Files under `tests/` are not run | moves integration tests into `src/` |
| Constants must be `UPPER_CASE` | R4 renames them |
| A block's last `expr;` is its value | R12 adds `()` |
| A panic aborts by default | writes `panic = "unwind"` where Cargo would unwind (§5.3) |
| A dependency that cannot be found stops the check | adds a bundled package with the crate's API (§6), or leaves it out and lists it in `PORT.md` |

## 3. The command

```
shibac import <SRC> <DST> [--member <name>]... [--with <dir>]... [--use <crate>=<dir>]... [--done <crate>]... [--copy-assets] [--no-fix | --no-check] [--run-macros] [--run-tests] [--json]
shibac import --notes <PATH> [--json]
```

- `SRC` holds a `Cargo.toml`. The importer only reads it. Without `--run-macros` or `--run-tests` it never runs `cargo`, `build.rs` or a procedural macro, and never uses the network.
- `DST` must be missing or empty. Neither directory may be inside the other.
- `--member` imports one workspace member and the path dependencies it needs.
- `--with` names a directory outside `SRC` that may be read too. A path dependency in it is converted, and so are its own. Without the flag nothing outside `SRC` is read, but for `windows-sys` (below). The importer then only looks whether a crate that was left out exists and whether a directory above it has a `Cargo.toml`, and `PORT.md` and the command's output give the `--with` to use. A directory whose name is not safe in a command, such as one with a backquote or a line break, is named without one.
- `--copy-assets` copies the directories that strings name (below) however large they are. It leaves out what is left out of smaller ones.
- If the project uses the crate `windows-sys`, its declarations are read where cargo keeps them: the directory in `SRC` that a `[source]` of the cargo configuration names, else `registry/src` in `CARGO_HOME`. Only the version in `Cargo.lock` counts. No code in it is run and no link followed. Without it, `PORT.md` says to run `cargo fetch`.
- Each package is then rewritten in shiba's idioms, in one pass of `shibac fix`. It applies only the idioms that keep behaviour (docs/spec/06-compiler.md §11.3), so a cast that may lose a value stays, and takes back a rewrite that changes what its function does. `--no-fix` skips this, which takes most of the time of an import.
- `--no-check` skips that and the check, so `PORT.md` lists no errors. If the check is stopped, `PORT.md` says so at its start. On Unix the import runs in a second process, which has a process group of its own. SIGINT, SIGTERM, SIGHUP and SIGQUIT end that group in every step, and then its folders are removed, so no half of the new project is left. No other process gets the signal. The second process has no terminal: a program that asks for a password there gets an error.
- Text of the project in `PORT.md`, such as a file name, cannot end its line or its backquotes: line breaks and all other characters of the Unicode classes for unseen ones (Cc, Cf, Co, Zl, Zp), and marks and letters that are drawn as nothing (but not U+FE0F after a symbol), are written as `\n` and the like, a backquote as `'`.
- `--run-macros` runs the project's own derive macros (R34), and the build scripts whose files the code includes (R48). This runs code of the project and of what its macro crate depends on, and cargo may download that. Use it only on a project you would also build. Files that a build script makes go into the new project and may hold values of this computer, from its environment, a `.env` file or the home folder: `PORT.md` names each, to be read before the project is shared. It also lets the check run each `build.shiba`: the converted ones, and that of a shiba package that was there before (see below). A machine without a sandbox runs none of them unless the user gives `--allow-unsandboxed-build`; the summary and `PORT.md` say which were not run, and why. Without it, a project whose own derives were not run has this option as the first step, on the screen and in `PORT.md`, with their names and about how many errors come from them. No option runs attribute or function macros; `PORT.md` names those the code uses. What only a macro crate uses, such as `syn`, is not listed as a crate to replace.
- `--run-tests` runs the project's tests in Rust and in shiba and compares them (§5.7). This runs code of the project, and cargo may download what that depends on. Use it only on a project you would also build. It does not go with `--no-check`.
- `--notes` imports nothing. It prints what the import noted of a file or a folder of the new project, by line, from `PORT-notes.json`, and checks nothing. A file that is not as the import left it is named as changed, as its lines may have moved.
- Exit codes: 0 when the import finished, even if errors remain in the new code or tests differ; 2 for wrong usage; 3 for an internal error.
- A Rust file that `syn` cannot parse is copied unchanged and listed in `PORT.md`.
- Output is written beside `DST` and renamed at the end, so an interrupted run leaves nothing half done.

The importer copies the files a crate root reaches and the assets named by a literal `include_str!` or `include_bytes!`. It also copies what another string names below or beside the package's directory, where its tests run, such as `"tests/fixtures/a.json"` or `"../public"`: a file, or a directory without its Rust files, up to 32 MB and 4000 files, or any number with `--copy-assets`. More than that is a line in `PORT.md`, with the number and size of the missing files, and the folders of which nothing is there, and on Unix a link to the directory in `SRC`, its hidden files too, if nothing in it leads out of `SRC` and the import puts nothing else there, also under a name that differs only in case; `--run-tests` runs the tests with links to a copy (§5.7). It copies nothing else, no file or directory whose name starts with a dot, also not where a link leads to one, and nothing outside `SRC` and the directories of `--with`, so `.env` files stay out of the result. A copied file that may hold a private key, such as `*.pem`, is a line in `PORT.md`.

A directory of `--with` becomes one directory in `DST`, which keeps its layout and its name. If `SRC` has something of that name, it gets a number: `libs-2`. These rules hold for each such directory by itself: a link from it into `SRC` or another one is not followed. A crate in it inherits from its own workspace, as in Cargo, so `--with` must name the workspace's directory; if it does not, the error says which one that is. If a crate and a member of the project have the same name, the crate's shiba package gets a suffix, and its dependents keep the name they use. One directory inside another, or inside `SRC`, adds nothing.

A path dependency whose directory has a `shiba.toml` is a shiba package already, even if it has a `Cargo.toml` too. It is neither converted nor copied: the new package depends on it where it is, by a relative path if both are below one directory other than the file system's root. One inside `SRC` needs no `--with`. `PORT.md` lists the features that the Cargo manifest asks for and the package lacks, and says so if it has no `src/lib.shiba`. The check after the import does not run the `build.shiba` of such a package or of what it depends on, except of bundled packages; `PORT.md` names those left out. A crate of the project with the name of a package that such a package needs is called `<name>_lib` in the new code, unless the code has something else of that name; the check then reports the clash.

`--use CRATE=DIR` does the same for any crate: the shiba package in `DIR` stands for the crate of that name, whether Cargo takes it from a path, a registry or git, and also instead of a bundled package. `CRATE` is the package's name in Cargo, not the name the code gives it. Shiba has no `async`: an `.await` after a call into such a package becomes `.wait_task()`, which is an error where the value cannot be waited for. `--done CRATE` says that all functions of the package are done when they return; then those waits are dropped, with a finding each, and a wait for a task, a closure or a type parameter stays. It is an error for a bundled package. With such a package, no `.await` is left out because of a name: each call that is not surely an `async` one gets `.wait_task()`, also at the ends of a closure given to a stream. A wait that the check refuses goes, without a finding, where the call is of `std`, of a bundled package or of an `async` function of the project, and the packages that changed are checked again until no more go; test code is only checked after that. `PORT.md` says so if the check did not read all code, as under a `cfg`, beside an error or without a check. It also names, by line, where a function of the package gives what may hold work and is not waited for at once, or is named as a value, by the types that the last check knows: a type with a `wait_task`, a closure, a `fn` pointer, an `impl`, a `dyn`, a type parameter, or a type with one of them in it. Rust may wait for it later, or not at all. The importer does not decide this from types, as a plain value or a type of the package may stand for work that still runs. It is an error if `DIR` has no `shiba.toml` or if no imported package depends on the crate. The names in `DIR` must be those the Rust code uses; the check reports the others.

## 4. Code layout

`crates/shiba_rsimport` is a library that reads a source tree and returns files, manifests and findings. It never writes. `shibac` writes the files, runs the check and renders the report.

| File | Purpose |
|---|---|
| `cargo.rs` | reads `Cargo.toml` files, including workspace inheritance |
| `tree.rs` | finds the files each crate root reaches |
| `layout.rs` | decides which shiba packages a Cargo package becomes |
| `paths.rs` | which paths may be read, and where they go |
| `manifest.rs` | writes `shiba.toml` |
| `names.rs` | resolves names to the paths they were imported from |
| `expand.rs` | expands the project's macros (R32) |
| `reach.rs` | where each of those macros is known, as Rust reads the crate |
| `builds.rs` | puts in the code that `include!` names, a build script's too (R48) |
| `values.rs` | puts in the code the variables that a build script has as text (R56) |
| `desktop.rs` | decides the `cfg`s of `tauri-build` (R57) |
| `scripts.rs` | makes `build.shiba` of a build script (R56) |
| `plain.rs` | whether a build script is plain enough for that (R56) |
| `bound.rs` | which names of a file are tokio's, for R27 |
| `pins.rs` | pinned futures and timers of a `select!` (R27) |
| `spells.rs` | lists with a `#[cfg]` inside, guards with a `let`, `file!()` and its like (R49) |
| `views.rs` | `Path` and `OsStr` as views passed by value (R50) |
| `benches.rs` | writes what `criterion` measures as `#[bench]` functions |
| `derives.rs` | puts in what the project's derives write (R34) |
| `maud.rs` | writes out the templates of `maud` (R37) |
| `rules.rs`, `blocks.rs`, `bounds.rs`, `comments.rs`, `consts.rs`, `json.rs`, `forms.rs`, `serdes.rs` | the rewrites of §5.4 |
| `deps.rs`, `deps.toml` | the crate table of §6 |
| `behaviour.rs` | finds the changes of §7 |
| `oracle.rs` | checks that Rust and shiba read the same statements |
| `sources.rs` | renames the source files the code itself reads (R46) |
| `shared.rs` | puts a module that several tests have into the package once (R6) |
| `bindings.rs` | writes what is used of `windows-sys` as a package (R53) |
| `soa.rs` | `soa_derive` (R60) |
| `specta.rs` | writes what `specta` and `tauri-specta` tell of types and commands (R54) |
| `apart.rs` | puts what R28 and R54 write into files of its own (R59) |
| `edits.rs` | applies edits by byte offset |

In `shibac`, `import.rs` runs the import, `import_macros.rs` runs derive macros, `import_tests.rs` compares the tests, `settle.rs` settles guesses with the check, `integers.rs` gives integers their type, `notes.rs` finds where a common difference can matter (§7), `record.rs` keeps the notes of each file for `--notes`, `stopped.rs` cleans up on a signal and `port.rs` writes `PORT.md`.

The importer parses Rust with `syn` and edits byte ranges of the original text, so comments and layout survive. `syn` sees macro arguments as plain tokens. For well-known macros the importer parses the arguments as expressions; other arguments are left alone.

## 5. Steps

### 5.1 Read

Read the manifests, find the targets by Cargo's rules, and follow `mod x;` from each crate root. A missing module file becomes a finding.

### 5.2 Layout

| Cargo package | shiba result |
|---|---|
| library only | one package |
| programs only | one package, with a `[[bin]]` for each extra program |
| library and programs | a library package, and a program package in `<member>-bin` that depends on it by path |
| `tests/*.rs` | `src/<name>_tests.shiba` in the library package |
| a module of several tests, such as `mod common;` | once, as `src/common_tests`, if it is the same for each, has nothing of the test it is in, no macro, no static and no test, and no test has a macro or an `impl` for more than its own types; else a copy for each, which `PORT.md` lists |
| examples | a package beside it, `<member>-examples`, with a `[[bin]]` for each; one that has modules or needs a feature that is off gets a package of its own, `<member>-example-<name>`. They depend on the library and on what the dev-dependencies are. A build of the package does not build them, as its manifest has no way to leave a `[[bin]]` out. An example that is a library is listed in `PORT.md` |
| `benches/*.rs` | `src/<name>_bench_tests.shiba` in the library package, for `shibac bench`, if the file has `#[bench]` functions or if all it does with `criterion` is `bench_function` with `iter`, in a group too. Each of these is a `#[bench]` function then, with the statements before it; settings are left out, which `PORT.md` says. Statements after the last bench, an attribute on a call, several benches with more before them than plain values (literals, ranges, lists and text of these; another call may have an effect or share a cell), and a call in a bench's name are not converted. Nor is a bench that has an error in shiba: the check takes it back. Each that stays behind is listed there with the reason |
| `build.rs` | `build.shiba` of the library's package, or of each program's if there is no library; left out if nothing is left to do, or with a line in `PORT.md` if it cannot be converted (R56) |

### 5.3 Manifest

- `-` becomes `_` in package names. Program names keep hyphens.
- Features carry over, also `dep/feature` and `default-features = false`. Optional dependencies stay optional, with `dep:name`, `name/feature` and `name?/feature`. One that is a dev-dependency too has both entries, and one that is optional for some systems only has one that is not; both are always on, which `PORT.md` says. One that has no entry in `shiba.toml`, because `std` or nothing replaces it, leaves its feature with an empty list. A default feature that needs an optional crate with no shiba package, itself or through another package of the project, is off, which `PORT.md` says; its code stays, behind the feature. A feature of a crate that a bundled package stands in for goes with it if that package has it. A program beside its package's library passes its features on to that.
- shiba has no `required-features`. The features that a program needs are on by default in its package, which `PORT.md` says, and such a program gets a package of its own if there are others. A test that needs an optional dependency gets `#[cfg(feature = "…")]`; for `dep/feature`, of the features that turn it on.
- The program that `default-run` names is `src/main.shiba` of its package, so `shibac run` starts it; if its name is none for a package, `PORT.md` gives the `--bin` to use.
- Profiles come from the workspace root. `opt-level` of `[profile.dev.package."*"]` is `opt` of `[profile.debug.deps]`; `overflow-checks` and `opt-level` of `[profile.test]` go into the debug profile of a library, which only its tests use. What has no counterpart and changes only the build, the program's speed or size, or debug information, such as `codegen-units`, is one line of `PORT.md` for all profiles; what a program can notice, such as `debug-assertions`, or `panic` in a profile of the project's own, is a line each. A program package gets `panic = "unwind"` unless Cargo says `abort`; a library always does, for its own tests.
- `[target.'cfg(..)'.dependencies]` merges into `[dependencies]`, and `PORT.md` lists the condition.
- Path dependencies on members and on crates in the directories of `--with` stay path dependencies. A crate with a bundled `rs_` package (§6) becomes a dependency on it, under the name the code uses. For other crates, `PORT.md` gives the `shibac add` command.

### 5.4 Rewrites

A rule changes code only when the syntax alone proves the result equal. Otherwise it records a finding. `PORT.md` counts the changes by rule.

| Rule | Rewrite |
|---|---|
| R1 | join expressions that are split over lines before an operator, `..`, `as`, `=`, `else`, `in` or the `for` of an `impl` |
| R2 | turn block comments into line comments |
| R3 | drop attributes that shiba refuses and that do not change behaviour, and `#[cfg(doctest)]` items and `doctest!`, which `PORT.md` tells; give the `#![cfg(..)]` of a file to each of its items, and that of a module or function to itself; write a test with `#[cfg_attr(P, ignore)]` as one for `not(P)` and an empty, ignored one for `P`; drop a lint on a field of a tuple struct, and make its doc comment a plain one |
| R4 | rename constants and statics to `UPPER_CASE` in the whole project |
| R5 | turn the derives and attributes of `serde` and `miniserde` into `std::json` ones, `tag` with `content` too; `transparent` goes from a newtype, `skip_serializing` is `skip_if = "std::json::always"`, `skip_deserializing` is `with = "std::json::write_only"` with the `default` that serde takes; on a variant or a tuple's field, beside a flattened field or `serialize_with`, in an enum with `deny_unknown_fields` that is not `untagged` and has no `content`, or where a `cfg_attr` may give a `default`, it is reported; so is `deny_unknown_fields` on such an enum with a variant in braces, and each field that is not read, as its default is made at another time |
| R6 | write a module with a `cfg` inline in its parent; one that several integration tests have is there once, and each test has a `use` for its `mod` |
| R7 | replace crate paths by the table of §6; drop a `#[global_allocator]` of mimalloc, jemalloc, snmalloc or `System`, with a finding |
| R8 | turn `lock().unwrap_or_else(\|e\| e.into_inner())` into `lock_ignore_poison()`, and the same for `read` and `write` |
| R9 | replace `env!("CARGO_PKG_NAME")` and `CARGO_PKG_VERSION` by their text, and `CARGO_MANIFEST_DIR` by the package's directory from where its tests run (`.`, or `../a` in a workspace), which `PORT.md` reports |
| R10 | comment out `macro_rules!` and list each use |
| R12 | add `()` to a closure or block whose last statement throws its value away |
| R13 | remove `async` and `.await`, and turn `#[tokio::test]` into `#[test]`; report `start_paused`; with a bundled `rs_tokio`, a test with `start_paused` runs in `tokio::time::paused` |
| R14 | write `r#import` for a name that only shiba reserves |
| R15 | add the parentheses Rust implies between mixed operators |
| R16 | write `lock_result()` for `lock()`, and the same for `read` and `write`, where the code uses a `Result`, if every declaration of the name is a `Mutex` or `RwLock`; write `try_lock_result()` for `try_lock()` of a `std` `Mutex`, and `wait_result(guard)` and the like for the waits of a `std` `Condvar` |
| R17 | make `serde_json` calls fit `std::json`, whose `to_string`, `to_value` and `Number::from_f64` cannot fail; build a `json!` object with a computed key by `insert`; `serde_json::Result<T>` becomes a `Result` with the error's name |
| R18 | write `std` forms that shiba names otherwise: `str::to_string` or `Value::to_string` as a value, `*r.start()` of a `RangeInclusive`, `fetch_update` without its orderings |
| R19 | write syntax that shiba lacks another way: a pattern as a parameter, `x: Vec<i32>=v`, `S { mut a }`, `Self` in a field's type, `impl T + ?Sized`, a `cfg` on a field of a struct value, `concat!` of raw strings; also a `Result` for `Metadata::modified`, `try_duration_since` for `SystemTime::duration_since` where its `Result` is used, a `u32` for `process::id`, `as_ref().map(..)` for `as_deref` of an `Option<PathBuf>`, `args(&[..])` for `args([..])`, and `at(0)` for `get(0)` of a JSON value; doc comments go above attributes; the text of what `io::Error::other` and `io::Error::new` are given, as `&e.to_string()`, unless it is surely a value of a type of the project, which `io::Error::from_cause` keeps |
| R20 | give a foreign function of the project shiba's casing, in every file that names it if it is not private and nothing has the new name, with its symbol in `#[export(name = "..")]`; `link_name` becomes the same attribute; the type `extern "C" fn(..)` becomes `fn(..)`, also for `f as *const () as usize`; so does `unsafe fn(..)`, and a private `unsafe fn` that its file passes on becomes a safe one with an `unsafe` body, with a line in `PORT.md`; a public one is left, with a finding; a field of a struct that the project does not define gets the casing too; an `extern` block whose items differ in visibility is cut in parts |
| R21 | write the `Display`, `Error` and `From` impls that `#[derive(thiserror::Error)]` stands for; a type with a type parameter, a `Backtrace` or `fmt = ..` keeps the derive |
| R22 | with a bundled `rs_anyhow`: write `anyhow!`, `bail!`, `ensure!` and `anyhow::Ok` as calls |
| R23 | with a bundled `rs_tracing`: write `warn!` and the other event macros as `tracing::event`, `enabled!` as `tracing::enabled`, and a span macro as `tracing::span` or `Span::child_of` |
| R24 | with a bundled `rs_rusqlite`: write `params!` as a call, and `[]` given as parameters as `()` |
| R25 | write each static of `thread_local!` as a `static` of type `std::thread::LocalKey`, and with a bundled `rs_tokio` each of `task_local!` as one of type `tokio::task::LocalKey` |
| R26 | with a bundled `rs_tokio`: write a future that is kept as a value as a closure, which does its work when called, and its type as `FnOnce() -> T`; `.await` calls it, or is `.wait_task()` on a task, a receiver and what the names do not tell; write `join!(a, b)` as `join2(a, b)`, and drop `pin_mut!`; `AssertUnwindSafe(fut).catch_unwind().await` is `std::panic::catch_unwind(AssertUnwindSafe(closure))`; a stream, known by its type or by what makes it, loses its `Pin`; a kept `sleep` or `timeout` gets its deadline where it is made, a kept `notified()` listens from there (`listen()`), and a kept `join_all` takes all from its iterator there; what a call borrows from a value made in the same statement, such as a guard, it gets through `tokio::on(&mut m.lock(), ..)`, so that value lives to the end of the statement; an `.await` on a closure that may own something, by its name or where it is made, is `tokio::once(f)()`, which drops that when it is done; `Box::pin(work())` is `Box::new(tokio::once(\|\| work()))`, whose `&mut` cannot be called, as a closure starts its work again where a future goes on; a call given to a parameter that takes a future, or returned by a function that gives one, becomes a closure; an `async` block that changes what is around it is kept in a `mut` variable; a closure given to a stream or a cell, whose `async move` block is its last, is no `move` one if it changes something outside before that block, or reads something there that is not surely a `&`, and the block is `(move \|\| { .. })()` where it owns what it takes or is not known to only read it; a stream or a cell that is given a function which gives a future gets one that calls that too, `then(\|one\| make(one)())`, and `PORT.md` lists by the types of the check each place left where nothing would, or says that there may be some in code that the check did not read, as with `--no-check` |
| R27 | with a bundled `rs_tokio`: write `select!` as a `match` on `tokio::select2` and its like, and a future pinned outside it as a task of `tokio::task_scope`; one with `biased`, `else`, or a `?` in a branch's future stays; a future given to `tokio::pin!` and used in one `select!` goes into it, a pinned `sleep` that is `reset` becomes the time it ends at, and a parameter that is a branch's future gets `+ Send`; a name that `use` brings from tokio and that something else in the file has too is left, with a line in `PORT.md` |
| R28 | with a bundled `rs_tauri`: give each `#[tauri::command] fn f` a second function `f__command`, which reads the arguments of a request; write `generate_handler!` and `collect_commands!` as a `vec!` of those, and `generate_context!` as the configuration, the front end's files and the capabilities, each included; drop `.plugin(..)` of a plugin that has no bundled package, which `PORT.md` tells |
| R29 | write `std::thread::Scope<'scope, 'env>` as `Scope<'env>`; a helper whose threads borrow data for `'scope` does not compile until that is `'env` |
| R30 | put a value in a block of its own: that of an object in a `json!`, where Rust drops what it leaves, such as a lock, at the end of the value, or where a type that `serde` writes may do something when it is dropped; and `e` in `let P: T = e else { D }`, as shiba does not read that type |
| R31 | make a function that only tests use, and that needs a crate with no form here, panic with the name of that crate, so that the other tests run |
| R32 | write out each call of the project's own `macro_rules!`, and drop the definitions; the macro's locals keep apart from the caller's names. This runs before every other rule. A call that cannot be written out stays, and `PORT.md` names it (R10), such as one in a file of several crates that do not have the same macro there |
| R33 | `const _: () = check` is a test, or a statement in a function; `const { x }` is `x`; `pub(in path)` is `pub(crate)`; a raw byte string gets escapes; `LazyLock::new(Default::default)` gets a closure; `use {a, b}` is two; `'a: { .. }` is a loop that ends in its first round; two statements on a line are two lines |
| R34 | with `--run-macros`, a derive of the project's own macro crate is run on each type that has it, and what it writes goes after the type; a derive that panics, writes `compile_error!` or is on a type with a `cfg` is reported. Without the flag a finding names the derives |
| R35 | `for<'a>` goes from bounds and function types, with its lifetimes; `Unpin` goes; `Deserialize<'a>` in a bound is `Deserialize`; `F::Output` of an `F: Future` becomes a parameter of its own; `MakeWriter<'a>` loses its lifetime |
| R36 | hand-written `serde` code, with a bundled `rs_serde`: an `impl Deserialize` or `Serialize` gets `from_json` or `to_json` with the body it had; `'de` goes; `T::deserialize(d)` names its trait; a module for `with` gets `to_json` and `from_json`, and a function for `serialize_with` or `deserialize_with` gets a module `f__json` beside it (`g__f__json` beside the type for both); an `Option` with one of these is written `std::option::Option`, so a missing member stays an error; `format_args!` for `custom` and `collect_str` is `format!`; `forward_to_deserialize_any!` goes. What has another form stays, with a finding |
| R37 | with a bundled `rs_maud`: write each `html!` as the code it stands for: text goes to a `String` by `push_str`, joined where nothing is between, and `(value)` is `maud::splice(&value).put(&mut out)`; the order is the macro's, with classes first, then the id, then the other attributes; `@if`, `@for`, `@while`, `@match` and `@let` are the statements; a name for the `String` is picked that the template does not use; `(format_args!(..))` is `format!`; the comments stay, and `html` goes from `use`. This runs after R32 and R34 and before every other rule, so those see the expressions. One that `maud` refuses too stays, with a finding |
| R38 | with a bundled `rs_sqlx`: write `#[derive(FromRow)]`, `sqlx::Type`, `Encode` and `Decode` as the impls they stand for, with what `#[sqlx(..)]` says; add `FromRowOwned` and `DecodeOwned`, which stand for `for<'r> FromRow<'r, PgRow>` and `for<'r> Decode<'r, Postgres>`, to each type that borrows nothing, also where its impl is written by hand; a type with type parameters, a `#[cfg]` on a field, an attribute this does not know, or a row type of several fields keeps its derive, which does not compile; give a whole number without a type in `.bind(..)` and `.push_bind(..)` the suffix `i32`; write `Box::pin(async move { .. })` in a pool's hook as its block |
| R39 | with a bundled `rs_axum`: write the impls of `#[derive(FromRef)]`, and drop `#[debug_handler]`; a closure given to a route, a middleware or `on_upgrade` does its work when called; what a panic handler looks for in its payload is a `String`, never a `&str` |
| R40 | `{:x}` and `{:X}` of a hash (`..::digest(..)`, `.finalize()`, or a variable that holds one) print `std::encoding::hex` of it: a bundled hash crate gives a plain array |
| R41 | with a bundled `rs_scopeguard`: write `defer!` and its like as a guard in a `let`; with a bundled `rs_zeroize`: write the impls that `#[derive(Zeroize, ZeroizeOnDrop)]` stand for; a type with a type or const parameter, a `bound` or a field with a `cfg` keeps the derive |
| R42 | with a bundled `rs_axum_test`: a request is a value that waits, so its `.await` is `.wait_task()`, and so is one after `json`, `text` or `bytes` with an argument; a server is known by its type, also in a tuple, a field of one or an argument of a closure, since `get` is also a command of `redis`; the methods of a web socket wait when called |
| R43 | with a bundled `rs_maxminddb`: write `path![..]` as the array it makes, and `decode::<&str>()` and `decode_path::<&str>(..)`, or a `let` of that type, as `decode_str` and `decode_path_str` |
| R44 | write `std` items as shiba spells them: `cfg(target_endian = ..)`, `target_has_atomic`, `target_vendor`, `target_feature`, `miri`, `doc`, `doctest` and `docsrs` become what they are on every target, `all()` or `any()`; `HashMap<K, V, S>` loses its hasher, which `PORT.md` tells unless it is `RandomState`; `NonZero::<u32>` is `NonZeroU32` and `NonZero::new(x)` is `std::num::nonzero(x)`; `alloc(layout)` and its like are `alloc_layout`; `SocketAddr::V4(a)` as a value is `SocketAddr::from_v4(a)`; `std::io::Result<T>` is written in full; `<[u8; 4]>::try_from` names its trait, and `<[T]>::len` as a value is a closure; `#[derive(Eq)]` with a hand-written `PartialEq`, and `Copy` with such a `Clone`, becomes an impl; `fn main() -> ExitCode` is called by a `main` that ends with the code; `fmt::Arguments` is `String` and `format_args!` is `format!`, or a `std::fmt::from_fn` where `{:?}` may print it |
| R45 | a `#[global_allocator]` of a type of the file that hands each call to `System` and keeps the live bytes, and maybe their peak, in atomics or in a thread's `Cell`s, becomes calls of `std::alloc::heap`, with a line in `PORT.md` as containers take other sizes; an `AtomicBool` the peak waits for becomes `heap::watch_peak` if the peak is set right before it is turned on, and read only after that in the same block; any other allocator, and one with a `cfg`, stays, with a finding |
| R46 | a string that names a converted file, followed from the package's directory to a call that reads it, gets the file's new name, and `Cargo.toml` becomes `shiba.toml`; a path that starts nowhere in particular counts only in test code, of a file that does not change the current directory, itself or by a function of another file, and one from `CARGO_MANIFEST_DIR` anywhere; each branch of an `if` or `match` counts, but no name is changed where the directory may be another than the project's, and such a name, or a string in an expression that is not followed, is left and listed if it would name a converted file there; in test code, a test for the extension `rs` accepts `shiba` too where every directory that its function walks, itself or through the file's functions, is the project's. Any other such test is left, as is every other string, and `PORT.md` lists them: in test code each string with a word that ends in `.rs`, elsewhere those that name a converted file from the package's directory, and, in a project whose programs use `CARGO_MANIFEST_DIR` or `file!` or have a string for a directory of converted files, those with a word that ends the path of one or has a hole before `.rs`, and those that are `rs` alone, both only if they are not just printed. A program that walks `.` alone is not seen. It also lists a walked directory that does not have the same files now, and code that then looks for Rust syntax in the text |
| R47 | a `static` `Mutex<()>` or `RwLock<()>` of `std` or `tokio` in test code becomes a `ProcessLock` on a file, `std::process_lock`'s or `rs_tokio`'s, as `shibac test` runs each test in a process of its own; the types of its guards and of `&'static` ones follow. Another `static` of a test with a lock, an atomic or a semaphore stays, with a line in `PORT.md`, and so does `current_exe` |
| R48 | `include!("x")` of code in the project becomes that code: each item gets the attributes of the `include!`, paths in it start from here, and `line!()` stays the line in that file. Left, with a finding: a file that this one is in, more than 1000 includes or 8 MiB in one file, and a `mod x;` whose own modules are in files. With `--run-macros`, so does `include!(concat!(env!("OUT_DIR"), "/x"))` and the same with `include_str!` and `include_bytes!`, whose file goes to `generated/`: cargo builds the package's `build.rs` elsewhere, and it runs in a copy of the project with the variables cargo gives it and the default features. A path of the copy in what it writes becomes that of the project; a text that names `OUT_DIR`, which is gone, is left. A project of more than 200,000 files or 4 GiB is not copied, and the script not run. A finding says that the text is that of the import, and what the copy was without; without the flag a finding names the script and the flag, also for an `env!("OUT_DIR")` elsewhere. Each file that a script made has a line in `PORT.md` with its place in the new project: it was made on this computer and may hold values of it, from the environment, a `.env` file or the home folder, so it must be read before the project is shared. Its content is quoted nowhere: in such a project every error in `PORT.md` and the JSON has only its code, what `shibac explain` calls it, and its place, a finding on that code says only that there is one, and a test is told by its place. The text that a derive macro of the project gives (R34) is not covered: one that reads the environment puts that into the code without a line here. Of a script, a derive, a cargo or a build step that fails, only that is said, with the exit status if it is known and a command that shows why: the compiler keeps its own words apart from what a tool or a `build.shiba` printed (`Diagnostic::own_words`), and an error of the build without them is "a build step failed". A script that reads cargo's variables with `env!` is not run |
| R49 | a list or a `const` array with `#[cfg]` before an element is written once for each case; `P if let Q = e` as the guard of a match arm tests `e` first and keeps what it gives; `file!()`, `line!()` and `column!()` become what they are in the Rust file's new place, and `PORT.md` says that `line!()` is the Rust line; a variable called `r#async` becomes `async_`, in format strings too; a value that Rust throws away at a block's end is bound to `_`; an array's length `T::ALL.len()` becomes the number; what inference needs is named: `Cow::<str>::Owned(s)`, `.map(|given| f(given))` for a closure `f`; the payload of a caught panic is a `Panic`; a test gets a snake_case name |
| R50 | `Path` and `OsStr` are views passed by value: a map's `get(p)` and its like take `&p`, `Path::new` of an `OsStr` becomes a `PathBuf`, which keeps a name that is not UTF-8, `&*path` becomes `.as_path()`, and `.as_ref()` in a list of `&OsStr` or `&Path` names the view; a path's `strip_prefix` gives text, which becomes a `Path` again where the code goes on with a path; `Component::Normal(name)` and `file_name()` hold text |
| R51 | the bound `AsRef<Path>` of a type parameter, of the `Path` of `std`, is `AsPath`, and `as_ref()` of such a parameter is `as_path()` |
| R52 | before the 2024 edition, an `if let` with an `else` whose value may hold a lock or a borrow becomes a `match`, which holds it through the `else` as Rust did; one with a comment in its head stays, and so do all in a project with a package of the 2024 edition, whose macros bring its rules along; `PORT.md` has a line |
| R53 | `windows-sys`: the package `windows_sys` is written with what the code uses of the crate, copied from the version in `Cargo.lock` with its licence, and paths, functions and fields get shiba's casing, and an item or a module whose new name is in the project already gets a number: `get_last_error_2`. An item keeps its symbol, calling convention, library, layout and `cfg`, for x86_64 and aarch64. `w!("a")` and `s!("a")` become the array they stand for. Refused by name: a union, `packed(2)` and `packed(4)`, a variadic function, and what holds one of them; a pointer to such a type is a `*mut u8` or `*const u8` |
| R54 | in a project that writes TypeScript with `specta-typescript`, or asks for a type's description by itself: `#[derive(Type)]` becomes the impls it stands for, with the serde attributes and doc comments, `#[specta::specta]` gives a function a second one, `name__specta`, that describes it, and `collect_commands!` lists those too; where only tests or builds with `debug_assertions` do so, all this has that `#[cfg]`; in every project `collect_events!` and `#[derive(Event)]` become plain code; an attribute that is not known is reported |
| R55 | `#[cfg_attr(..)]` on an item, a field, a variant or a method: the `serde` derives and options of a type whose parts all have them, or are plain types of `std`, are written without the condition, since `std::json` is always there and the names are sure to be those types; another item is written once for each case under `#[cfg(..)]`, four copies at most with those of what it is in; one that would have more stays, which is `E0501`. `PORT.md` counts the first two and names the last. This runs before the rules on items |
| R56 | a build script, which is read and not run, becomes `build.shiba` if it is plain; any other is left out, with a finding that has the line and the reason. Plain is a file of `use`s and one `fn main`, without a `cfg` attribute, whose statements are: a `let` of one new name, a macro `println!`, `eprintln!` or `panic!`, an `if` on `cfg!` or on the variables of cargo with statements of the same kinds, `fs::write`, `fs::copy` and `create_dir_all` to `OUT_DIR` joined with a text, `fs::read` and `read_to_string` of a file that a text names, from the package's directory or `CARGO_MANIFEST_DIR`, and calls of `tauri-build`. So no loop, `match`, `return`, arithmetic, function of its own, module or other crate; no variable but those of cargo that shiba has too, since a cargo configuration above the project or of the user may set any other; no `rustc-link-search`, and no `rustc-link-lib` but a plain name or a framework. C files are not converted, so a script that uses `cc` is left out. A file is copied only if it is in the package, not hidden, no link, no program and none that the new project has of its own, such as `PORT.md`; each is listed under "Read before you share the project". The import never starts git. A script outside the project is not read. `cargo:rustc-link-lib` and `rerun-if-changed` become `shiba:` lines; `rustc-check-cfg` goes; `cargo::error` is a panic, and `warning` goes to stderr, with a finding. `rerun-if-env-changed`, and a `rerun-if-changed` of a directory, a missing or a `.rs` file, one that is not copied or a path made at run time, make the script run in every build. `CARGO_MANIFEST_DIR`, `TARGET` and `PROFILE` get their shiba names, `CARGO_FEATURE_*` is `cfg!(feature = "..")`, `CARGO_PKG_NAME` and the version are texts, and `CARGO_CFG_TARGET_*`, `CARGO_CFG_UNIX` and `CARGO_CFG_WINDOWS` are read from `SHIBA_TARGET`. A finding says that `[env]` of a cargo configuration can set those of `CARGO_FEATURE_*`, `CARGO_CFG_UNIX` and `CARGO_CFG_WINDOWS` that cargo does not. A script that several packages have, or that is a module too, is converted for each package from its own text, and the findings name the package. A `[target.<triple>.<links>]` table of a cargo configuration, with which cargo does not run the script, is not read. A `rustc-env` whose name and value are text, outside any `if`, is written where the code has `env!` or `option_env!` of it, with a finding at each, unless another line may set it too or the file is in several packages; of any other, and where it is read, a finding has the name. Cargo also gives such a variable to a program that it starts: a finding says so if the project may read it when it runs, or does not with `env!`; a name that is put together at run time, or a child process that reads the variable, is not seen. No value that a script gives when it runs is written, since it may be a secret, and no finding quotes the value of a line for cargo, only the names of variables and `cfg`s. Any other directive has a finding with its name. The `#[link]` of a library that the script always links goes. What is for `tauri_build` goes, with a finding that says what stands in for it. If what is left does nothing, there is no `build.shiba`. The check reads the types of a `build.shiba` without running it |
| R57 | in a package whose build script uses `tauri-build` or `tauri-plugin`, `desktop` in a `cfg`, `cfg!` or `cfg_attr` is `all()` and `mobile` is `any()`, since shiba builds for no phone; a `cfg_attr` that they alone decide becomes its attributes or goes. `PORT.md` has one line about it for the project. Elsewhere the two stay, as cargo would not set them either |
| R58 | with a bundled `rs_rust_decimal`: write `dec!(-1.5)` as the constant it makes, `Decimal::from_parts(15, 0, 0, true, 1)` |
| R59 | what R28 and R54 write beside an item of a module, `name__command`, `name__specta` and the impls for `specta`, goes to a child module in a file of its own, `bindings.shiba`, or `generated_bindings.shiba` where the project has that word. Its first lines say what it was made from. The child sees the private items and the `use` lines of its parent, which gets `pub use pkg::name::bindings::*`, so every path stays; a private function is `pub(super)` there. What is written in a `mod name { .. }`, in a file with `#![cfg]` or in a program of `src/bin` stays there |
| R60 | turn `#[derive(StructOfArray)]` of `soa_derive` into `#[derive(SoA)]`, and drop `#[soa_derive(..)]` when the struct derives what it lists of `Clone`, `Debug` and `PartialEq`; another trait there, `#[soa_attr(..)]`, `#[nested_soa]`, a generic or tuple struct and `soa_zip!` stay and are reported. Findings say where `to_owned()` of a row (no derived `Clone`), the order of drops, the struct's `Drop`, an own `Clone`, `Debug` or `PartialEq` of a made type, or a trait whose method has the name of an inherent one that only the crate or only `SoA` makes (`as_ref`, `capacity`, `sort_by_key`) differ; what may be such a type or trait by any name in the project counts as one |

R22, R23, R24, R26, R27, R28, R37, R38, R39, R41, R42, R43, R54 and R58 need the package. Without it that code stays, and `PORT.md` explains the shiba form.

R26 and R27 follow each call to where it is defined, through the modules, `use` lines, types and crates of the whole project (`scopes.rs`). `.await` goes away only on a call that is surely an `async` function of the project, or one that waits in a crate such as `tokio`; a method there counts only if the project has none of its name that gives a task, or if it is one of tokio's own that `INHERENT` lists and no trait of the project has the name. `tokios.rs` says what tokio's `new`, `open`, `read_dir` and the like give. Where `cfg` picks between definitions that differ, neither is trusted, and the call is one of the others. Any other is `.wait_task()`, a compile error if the call gives no task, and a line in `PORT.md` if it may be an `async` function whose result is a task or a closure, which is then waited for or called too. A call that nothing awaits and that may be an `async` function of the project is a line in `PORT.md`; one of a crate such as `tokio` (`let _ = tx.send(1);`, which does nothing in Rust) is not, and it runs.

**The oracle.** After the rewrites the text is still valid Rust, so `syn` and shiba's parser can both read it. `oracle.rs` compares where each statement starts, block by block. A difference means that a line break changed the meaning, and the function goes to the top of `PORT.md`. The oracle checks statement boundaries only. It says nothing about names or library behaviour.

### 5.5 Format and check

Each file that parses is formatted. If formatting would change the syntax tree, the unformatted text is kept. Then each package is checked. Test code is checked once the other code of the package has no errors. The importer guesses by name whether a call is one of an `async` function when it does not know a type; `settle.rs` in `shibac` asks the check which function each call reaches, and drops or confirms these findings.

### 5.6 `PORT.md`

This file is the starting point for a person or a model, so its size is capped. Lines that do not fit go to `PORT-rest.md`. `PORT-notes.json` has all notes by file, with a hash of each file, for `--notes`. Its order:

1. the state of each package
2. with `--run-tests`, how the tests compare (§5.7)
3. places that may behave differently (§7)
4. crates with no replacement
5. modules in the order to work through them
6. errors grouped by cause
7. what the importer changed
8. what shiba itself lacks
9. what was not converted
10. code that looks for Rust in a file that is shiba now
11. the last step: tests

### 5.7 Compare the tests

`--run-tests` does this after the check:

1. Cargo builds the tests of each package of the project that became a shiba package without errors. It works on a copy in a temporary directory, without `.git` (a directory or a file), `node_modules` and build output, so `SRC` stays as it is even if a test writes files. It uses `--locked` if there is a `Cargo.lock`, and the default features that the conversion kept. A crate of `--with` that the project uses is copied too, and its tests are not run. What a link in the project leads to outside it is copied as well, up to 1 GB and 100,000 files together with those copied from `--with` beside a crate or a link; with more, the tests are not run, which `PORT.md` says. The other directories in one of `--with` are links in the copy, and an absolute path in a manifest leads to the original, so a test or a build script that writes there changes the user's files. A link in one of `--with` that leads to `SRC` leads to its copy, and the files beside it are copied. The temporary directory is open only to the user. Git finds no repository above the copy or above `DST`: `GIT_DIR` and the like are not passed on, and `GIT_CEILING_DIRECTORIES` is set. That takes no path with a `:`, which `PORT.md` then says. The directories in `SRC` that `DST` has links to are copied twice, once for the Rust tests and once for the shiba ones, so neither sees what the others write there; the links lead to the second copy until the tests end. All else in the copy is there once: what is beside such a directory, and what a link in it leads to. If the import is killed so that it cannot clean up (`kill -9`), they still lead into the temporary directory: import again. Cargo configurations and toolchain files above `SRC` hold for the copy. A `runner` of `[target.<host>]` is used; one of a `[target.'cfg(..)']` is not, which `PORT.md` says.
2. Cargo starts each test program through `shibac`, which notes its directory and variables and does not run it. Each Rust test then runs with those in a process of its own, as in `shibac test`, so tests that share a `static` may do something else than under `cargo test`. Doc tests are not run. A test program with `harness = false` is not run either, which `PORT.md` says.
3. `shibac test` runs in each of those shiba packages, where a user would run it. It also runs their `build.shiba` and that of the packages that they use; without a sandbox, only if the user gave `--allow-unsandboxed-build` to the import, and else a line says that the tests were not run and why. What a test writes in its package's directory stays there, and a path such as `../x` leads from it to the user's own files. These tests get the variables that cargo sets, such as `CARGO_PKG_VERSION`, `OUT_DIR` and those of `[env]`; `CARGO_MANIFEST_DIR` is the shiba package's directory, and `CARGO_BIN_EXE_*` is not set, as it names a Rust program.
4. A test is found by its module path. One of `tests/api.rs` is in the module `api_tests`. Tests that end up with one name are listed as not compared.
5. A test that failed runs once more, alone, on the side where it failed. If it then passes, that counts, and one that now passes on both sides is listed as passing alone. A pass is never taken back, as a second run finds what the first left. After 10 minutes no more are run again, which `PORT.md` says.
6. The shiba tests run once more without cargo's variables, as they do when a user runs `shibac test`. One that then fails is a difference of the kind `needs variables`, with the variables if they are known. A test that cannot run twice, or a run that gives no result, is a line in `PORT.md`.

A test may take 120 seconds, or what `SHIBA_TEST_TIMEOUT_SECS` says; then it is stopped with the processes it started (on Windows, only the test itself). What a test leaves running is ended 2 seconds after it. Of what a test prints, the first and the last megabyte are kept. A build may take an hour. On SIGINT, SIGTERM, SIGHUP or SIGQUIT the import first ends what runs and removes the temporary directory. If there is no cargo, or it cannot build a package, a line says so and the import goes on.

`PORT.md` has the counts and the tests that differ: those that pass in Rust and in shiba fail, crash, time out, are missing or are ignored, with their place and the first line of the failure, those that fail only in Rust, and those that fail in shiba and that Rust does not run, for example because of `required-features`. Tests that fail on both sides are listed by name: they may hide a difference. If the project is in a git repository and a Rust test fails, `PORT.md` says that the copy has no `.git`. Ignored tests are only counted. `--json` has the same in `data.tests`, which is null without the flag.

## 6. Crate table

`deps.toml` says what each Rust crate becomes. The comment at its top explains every key. A crate that the table does not rewrite can have a stand-in: a bundled package `packages/rs_<crate>`, with `_` for `-`, that offers the crate's own paths; `stands` names another, as `rs_futures` for `futures-util`. The importer finds it by its name and adds it to `shiba.toml`, so the code keeps its paths and the table needs no entry, except for `differs`. Where `std` has a part of the crate, `beside` names the package with the rest: `serde` is `std::json`, and `rs_serde` is added only to a package that uses more. A crate named like a module of `std`, such as `libc`, or like a bundled package of shiba's own, such as `regex`, is mounted as `libc_crate` or `regex_crate`, and its paths change. What the package leaves out must stay a compile error, never a stub.

Add an `items` entry only with a test that compares the output of the Rust and shiba programs. A compiler test checks that every target path exists in `std`.

## 7. Behaviour changes

`behaviour.rs` finds these, and `PORT.md` lists them:

- a future that is stored and awaited later now runs where it is created, unless R26 applies
- `join!`, `select!`, `spawn` and `timeout`
- integer overflow panics in release builds too, unless `Cargo.toml` says what `overflow-checks` is
- a shift by the type's width or more does not panic
- an integer literal with no other type is `i64`, not `i32`. The check says which ones are, and `integers.rs` follows each through its function. Where the type shows, by an overflow, a shift, the digits of a negative number, a method such as `count_ones` or a generic function of `std` or the project, it writes `i32` on one literal: `let mut n = 0i32`. `follow.rs` makes all edits that follow from a check together, already from the last check of `shibac fix`, and checks again only the packages that a changed file reaches; if a package has a new error, all types that were written in the files it reads are taken back, as an error may hide others. It says nothing only where a reason in `integers.rs` proves that the value alone counts, such as a comparison with a type of `std` that has no `i64` in it, or a decimal hole of a template; the types of the check say what is compared. `PORT.md` lists all others. `import_integers.rs` compares random forms with `rustc`
- `Vec::splice` replaces the items at once, not when its result is dropped
- before the 2024 edition, temporaries in a tail expression drop at a different time; this line stays wherever a drop may have an effect, as the places named are only those that the import finds
- a value in a `json!` object may be dropped after the whole object where R30 does not see that this shows, in every edition; the line stays wherever the project uses `json!` and a drop may have an effect
- before the 2024 edition, an `if let` that R52 cannot rewrite lets go of its lock before its `else`
- a trait method can lose to a shiba method of the same name
- hash maps keep insertion order, and `notes` in `deps.toml` says what differs in JSON

A line is written only when the code has something that it can apply to, with the places. Where that is not certain, such as for literals in code with errors, the line stays.

Some differences could be true of most of a project, so `notes.rs` names only where they can matter. A place is left out only if something proves that it cannot matter, and all that is not understood stays. Two things prove it: the types that the check gives the expressions, and the line that defines the called function, since a generic function of `std` can do no more to a value than its bounds say. A type parameter and a type with an error may be anything. Of code that the check does not read, such as that for another system, the places that the importer guessed stay, and so do all with `--no-check`.

| Difference | What proves that a place cannot matter |
|---|---|
| `from_value` reads a struct variant from an array | The type that is read has no enum with such a variant in it, however deep, and none whose reading is written by hand or uses `with`, but for types of `std` and bundled packages |
| NaN and infinity in JSON | What is given has no float, or the float is a literal or was an integer. No JSON value comes out. The value was read from a JSON text, from a column of a table, or from a query, which has texts only: TOML and YAML have a NaN |
| the order of the keys of an object | The keys of a `json!` are in order, or there is one. A value is made of numbers, texts, lists and maps by a text only. Items are collected into a list. A function of `std` neither converts, collects nor reads, so it gives what it was given; one that changes a JSON value only looks, or takes a key away |
| the texts of JSON errors | The result has no such error, or it goes nowhere, as with `.ok()`, `if let Ok(..)` and `Err(_)` |
| integer overflow | An operand is no integer, nor an `Option` or a `Result` of one. It is a sum of at most two lengths of texts, or of lists whose items take room, which fits a `usize` |
| the order of a `HashMap` | Nothing reaches the map as if it were it, through a pointer, a guard, `Deref` or an `Option`. Or the method neither goes through it nor shows it. A package is given none |

The functions of the project are looked at by themselves. The parameters of a function or closure that a package may call are named if they hold JSON, unless their type says itself how it is read from a request.

Of a package that is not bundled nothing is taken as known. For the NaN and the order of keys, a call of its function is named if it gives JSON or a type that may hide some, or is given JSON. So is each place where such a type gives JSON without a call: an operator, a static or a constant, `Default`, `Deref`, an index, a `for`, and a `?` that turns one error into another.

Three things are taken as known: a bundled package behaves as its crate with what it hides in private fields, where any other package may give out what it hides; `unwrap` shows a `HashMap` in an error only when it panics; and a short list of functions of bundled packages, such as `bind` and `route`, only gives on what it is given.

It sees inside a macro only if the arguments are expressions, as in `join!` or `assert!`. An `await` or a lock inside `select!` is not found.

## 8. Tests

| Test | What it covers |
|---|---|
| `crates/shiba_rsimport/src/rules.rs` | each rule: a case it rewrites, a case it must leave alone |
| `crates/shibac/tests/import_rules.rs` | the same program under `rustc` and after import must print the same |
| `crates/shibac/tests/import_serde.rs` | hand-written `serde` code must print what it printed in Rust, kept in `import_fixtures/serde` |
| `crates/shibac/tests/import_maud.rs` | templates must print what they printed with `maud`, kept in `import_fixtures/maud` |
| `crates/shibac/tests/import_behaviour.rs` | each row of §7 |
| `crates/shibac/tests/import_sources.rs` | tests that read the project's own files must pass after import, and strings that are only data must stay |
| `crates/shibac/tests/import_port.rs` | the content of `PORT.md` |
| `crates/shibac/tests/import.rs` | the command line, layout and refusals |
