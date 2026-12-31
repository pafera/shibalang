## 11. Compiler: `shibac`

### 11.1 Architecture

```
source ──▶ lexer ──▶ parser ──▶ AST
       ──▶ name resolution ──▶ type check ──▶ borrow check ──▶ SIR (mid-level IR)
       ──▶ monomorphization ──▶ optimization (SIR passes)
       ──▶ backend: Cranelift (debug) | LLVM (release) ──▶ object files ──▶ linker
```

- Builds are incremental (§11.6). The type and borrow result of each body, and the object of each codegen unit, are cached by content hash. An edit invalidates only what depends on it.
- Functions and packages are compiled in parallel.
- Debug builds use Cranelift, which generates code much faster than LLVM. Release builds use LLVM over the whole program: code that nothing uses is dropped first, and a large program is optimized in parallel partitions (§11.6.3).
- The system's linker links the program, through the C compiler (`cc`, or the one `SHIBA_CC` names). On macOS `shibac` runs `ld` directly.
- Build output and the incremental cache are in `target/`. Compiled objects are also shared between projects (§11.6.6).

### 11.2 Diagnostics

Every diagnostic has the shape:

```json
{
  "code": "E0330",
  "severity": "error",
  "message": "non-exhaustive match",
  "spans": [{"file": "src/main.shiba", "start": 412, "end": 430, "line": 18, "col": 5}],
  "missing": ["Shape::Empty"],
  "fix": {
    "kind": "insert",
    "at": 430,
    "text": "    Shape::Empty => { todo() }\n"
  },
  "explain": "shibac explain E0330"
}
```

- `--diag short` (the default when stdout is not a terminal) prints `path:line:col: error[CODE]: message`, then its notes and fix, set in by two spaces: `fix:` is one that `shibac fix` applies, `maybe:` a guess. Diagnostics that say the same are one, with `also at` and up to ten more places. Paths are relative to the package, or else to the current directory. `--diag json` prints one JSON object per line and `--diag human` text like rustc's. `SHIBA_DIAG` sets the format where the flag is absent. `run` and `test` print on stderr.
- A `fix` (or an edit of `fixes`) in another file than `spans[0]` names it in `file`; `at` is an offset there.
- Every error code is stable across versions and has an `explain` page.
- `docs/json.schema.json` is the schema for this object. A test in `crates/shiba_diag/src/schema.rs` checks that the schema declares every key the compiler adds.
- An unresolved name (`E0409`) that is the name of a public std item gets the fix `use std::<module>::<Name>`, inserted before the first `use`. The fix is `"certain"` when one std module has the name; otherwise there is one `"likely"` fix per module, at most three.
- At most 20 errors are reported per run (`--error-limit`). Errors are ordered by dependency, not position, so the first is the closest to the root cause.

`shibac fix` applies every fix whose `confidence` is `"certain"` and checks again, up to 10 times.

- A warning's fix is kept only if the rewritten text parses to the node its idiom intends, and the body still has the same typed meaning (bindings, callees, method and operator resolutions, coercions, captures, non-`Copy` locals) except for what the idiom may change. Otherwise that fix alone is taken back (`data.taken_back`, `path:line: idiom`). A fix whose body changed alongside others is tried again alone.
- It then formats every changed file that parses, as `shibac fmt` does. A file that cannot be formatted keeps the fixes, and the error is reported.
- `--likely <idiom>` (repeatable; an unknown name is a usage error) also applies that `W0008` idiom's likely fixes under the same checks. For example, `--likely as_truncating` rewrites a cast that may lose a value to `T::try_from(x)?`, or to `T::saturating_from(x)` where `?` cannot convert the error. `--idioms` applies every idiom's likely fixes.
- `--test <command>` runs the command afterwards. If it fails, every source file is restored and the pass is reported as reverted (`data.reverted`). This is the only check that the program still behaves the same.

### 11.3 Commands

```
shibac new <name> [--lib]           create package
shibac init                         create package in current dir
shibac import <src> <dst> [--member <name>] [--with <dir>] [--use <crate>=<dir>] [--done <crate>] [--copy-assets] [--no-fix] [--no-check] [--run-macros] [--run-tests]
                                    convert a Cargo project into a new directory
shibac import --notes <path>        print what the import noted of a file or folder
shibac build [--release] [--target <triple>] [--lib-type bin|lib|staticlib|cdylib] [--bin <name>]
shibac run [--release] [--bin <name>] [-- args]
                                    a `.shiba` path runs that one file as a script
shibac bundle [--targets app,dmg,nsis] [--run-before] [--no-sign] [--makensis <file>] [--script-only]
                                    an application and an installer from `[bundle]` (§12.5)
shibac check [<file.shiba>] [--no-tests]
                                    typecheck + borrowcheck, no codegen (fastest loop); `#[test]`/`#[cfg(test)]` code is checked too unless `--no-tests` (`--tests` is a no-op alias)
shibac test [filter] [--changed] [--reaches <function>] [--json]
                                    --changed: only the tests an edit can reach; --reaches: those that reach a function (§13)
shibac bench [filter] [--save NAME] [--compare NAME [--limit PERCENT] [--across-compilers]]
                                    --compare: exit code 1 when a benchmark costs more than the run saved as NAME, or cannot be compared (§11.3)
shibac fmt [--check|--stdout] [paths] canonical formatting; writes in place, nothing on stdout; --check lists stale files, the first hunk as a unified diff (≤40 lines) and the hunk count
shibac fix [--test <command>] [--likely <idiom>]
                                    apply certain fixes; --test runs the command in
                                    the package root and reverts every fix if it fails
shibac explain <code>
shibac map [--all] [pattern] [--json]  bounded index of the package: modules, public
                                    signatures, test counts; `--all` lifts the bound,
                                    a pattern filters before it
shibac primer [--format text|json] [--std <dir>] [--print-claude-md]
                                    the compact context a model reads first
shibac doc [--json]                 docs; JSON form is a compact signature dump
shibac api <pkg|path>[::item] [--item NAME] [--docs] [--search WORD]  print public API of a package, module or one item as signatures only
shibac add <pkg> [--path P] [--c|--rust] [--header H] [--link L] [--include D] [--sources S] [--features a,b] [--optional]
shibac remove <pkg>
shibac update [pkg]
shibac search <query>
shibac publish
shibac login
shibac tree                         dependency tree
shibac clean
shibac target add <triple>          install cross toolchain
shibac lsp [--stdio]                language server (stdio): hover, definition,
                                    references, documentHighlight, documentSymbol,
                                    workspace/symbol, implementation, call hierarchy,
                                    signatureHelp, completion, codeAction, formatting
shibac daemon start|stop|status|run resident compiler for `build`/`check` (used when one runs; --no-daemon, SHIBA_DAEMON=0 to opt out; --daemon, SHIBA_DAEMON=1|auto to start one)
shibac version
```

All commands accept `--json` and then print one JSON result object on stdout; progress goes to stderr. `run --json` holds the program's `{exit, message?}`. When the program printed a panic record, that is `panic` (`{code, message, file, line, col}`). Its `file` is relative to the package root, `std/...` for `std`, and absolute for any other file (a lone script, a dependency outside the root), in every profile. The program's stdout goes to stderr, and its stderr is passed through.

**The daemon.** `check`, `build` and `test` can be served by a resident compiler that keeps parsed files and build state in memory. There is one daemon per user and `shibac` binary, and it serves all of the user's packages. `check` starts it when none runs. It exits after 10 idle minutes, or when the binary changes. It is not available on Windows.

**Accepted spellings and idioms.** Every `W0006` and some `W0008` idioms are hidden from the report of every command but `fix` and `fmt`, and from the diagnostics the language server publishes (its `source.fixAll` still carries their fixes).

- The hidden idioms are those whose rewrite keeps behaviour: `question_mark`, `map_err`, `ok_or`, `ok_or_else`, `unwrap_or`, `unwrap_or_else`, `unwrap_or_default`, `if_let`, `let_else`, `while_let`, `bool_match`, `string_literal`, `clone`, `match_as_str`, `as_str_arg`, `owned_copy`, `for_range`, `for_iter`, `retain`, `position`, `assign_op`, `guard_deref`, `byte_literal`, `forward_fn`, `json_value`, `json_literal` and `closure_annotation`. One is hidden only when none of its fixes is `"likely"`.
- `as_truncating`, `try_from_impl`, `json_derive`, `json_arith`, `mutex_atomic`, `lazy_flag`, `sleep_poll`, `byte_step_slice` and `poll_select` are always reported.
- `--json` counts the hidden ones in `data.accepted`, `accepted_idioms` and `accepted_fixable`. A `check` or `build` without `--json` that hid idioms ends with one line, `N idiom note(s) hidden; ... `shibac fix` applies M`.
- `--canonical` reports them all, with the `W0006` as one line. `--strict` rejects every `W0006` (`E0901`).
- `[lints]` in `shiba.toml` sets `idioms` and `spellings` to `allow` (the default), `warn` (reported as warnings) or `deny` (reported as errors).

**`shiba.lint`** at the package root lists the warnings a package has accepted, one `code idiom path count` per line, with the reason in a `#` line above it.

- Every command that lints (`check`, `build` for each program it builds, `run`, `test`, `bench`, `fix`) drops the warnings it lists, so only new ones are shown. An entry that matches fewer places than it records is reported as stale, except one for an accepted spelling or idiom. Other commands ignore the file.
- `shibac check --update-lint` rewrites the file from the run, without accepted spellings and idioms. The `#` lines above an entry that stays are kept, those of a removed entry go with it, and those after the last entry stay at the end.

**Scripts.** `run`, `check` and `fmt` accept a `.shiba` file with no `shiba.toml` at or above it, and compile that file as a whole program. The package is implicit: it has the file's name and no dependencies. It is built under `$TMPDIR/shiba-script-<uid>/<hash>` (a `0700` directory of this user, refused otherwise; no `-<uid>` off Unix), so nothing is written beside the file. Diagnostics name the file itself. `shibac run x.shiba -- a b` passes `a b` to the program. Inside a package every argument goes to the package's program.

**`shibac import <src> <dst>`** reads the Cargo project in `<src>` and writes shiba packages to `<dst>`, a new or empty directory. Neither may be inside the other.

- It reads nothing outside `<src>` but the directories that `--with` (repeatable) names. Path dependencies in those are converted too, and one with a `shiba.toml` is used where it is. Without it they are left out, and the report gives the flag to use. `--use` (repeatable) names the shiba package that stands for a crate, by the crate's name in `Cargo.toml`, wherever Cargo takes it from. `--done` (repeatable) says of such a crate that all functions of its shiba package are done when they return.
- It runs no `cargo`, build script or macro, uses no network and never writes to `<src>`. With `--run-macros` it builds the project's own derive macros with `cargo` in a temporary directory and runs them, and the build scripts whose files the code includes, each in a copy of the project, so code of the project runs and `cargo` may use the network. What such a script writes goes into the new project and may hold values of this computer (its environment, a `.env` file, the home folder): `PORT.md` names each of those files, to be read before the project is shared. With `--run-tests` it builds a copy of the project with `cargo`, runs the tests on both sides and lists the differences; this too runs code of the project and may use the network.
- It converts only files reachable from a crate root, and copies only files that an `include_str!`/`include_bytes!` literal names, and what other strings name below the package, up to 32 MB and 4000 files for each (`--copy-assets`: all). `--member` (repeatable) takes one workspace member and its path dependencies. A Cargo package with a library and programs becomes two packages.
- The rewrites keep a program's meaning. Each function is read by Rust's parser and by shiba's, and the two statement lists are compared.
- One pass of `shibac fix` then rewrites the new packages, with only the idioms that keep behaviour (`--no-fix`: not), and they are checked (`--no-check`: neither). The exit code is 0 whatever errors remain and whichever tests differ.
- `<dst>/PORT.md`, at most 24 KiB, says what is left: the state of each package, code that may compile and behave differently, each outside crate with its uses and replacement, the files with errors in the order to work through them, the errors by cause, what shiba lacks, what was not converted, and the tests to run last. `PORT-rest.md` holds what did not fit, except errors, which `shibac check` shows. `shibac import --notes <path>` prints what the import noted of one file or folder of the new project, by line, and says so if the file has changed since; it reads `PORT-notes.json` and checks nothing.
- On a terminal a line on stderr shows the step, how much of it is done and what it works on (`--progress`). The report ends with a summary: files, lines, tests and errors by package, what was rewritten, replaced and left out, and what to do next.
- `--json` has `data.packages` (`name`, `path`, `errors` or `failed`, `programs`, `rules`), `data.findings`, `data.causes`, `data.errors` and `data.tests`; `errors` is null where nothing was checked, and `tests` without `--run-tests`.

#### 11.3.1 `shibac map`

`shibac map` prints a short index of the package: every module with its line count, its public signatures, members included (at most 40 per module), and its test count, up to 16 KiB. `--all` prints every module past the limit. A pattern (`shibac map provider`) keeps only the modules whose path or public items contain it, ignoring case, before the limit applies. `--json` gives the same as `{package, version, modules: [{module, lines, tests, item_count, items}], truncated}`. `shibac api <module>` prints one module without a limit.

### 11.4 `shibac api`

`shibac api` prints a package's public API as canonical signatures, one item per line, without bodies. `--docs` adds each item's whole doc comment as `///` lines above it (`shibac doc` writes the same comments as Markdown):

```
pub struct Regex
pub fn Regex::new(pattern: &str) -> Result<Regex, regex::Error>
pub fn Regex::is_match(&self, text: &str) -> bool
pub fn Regex::find(&self, text: &str) -> Option<Match>
```

- Members print as their own lines, with their owner's name: `pub variant Place::At(i32, String)`, `pub variant Place::Span { lo: u32, hi: u32 }`, and `pub field Point<T>::x: T` for a `pub` field. A trait's members are `pub fn Named::name(&self) -> String` (required), `pub fn Named::shout(&self) -> String { .. }` (default body), `pub type Named::Id` and `pub const Named::LIMIT: usize = ..` (default value).
- A method carries the `where` clause of its impl, so every parameter it names is declared.
- An `impl` of a type in the same file that is not `pub` prints nothing, and neither does a `pub(package)` item.
- `--search WORD` prints, as `module::path: signature`, every item of `std` and of each package in the graph whose path or doc comment contains `WORD`, ignoring case (at most 100 lines, then `… N more`). With no package above the working directory it searches `std`. It takes no other argument.

An item path prints only that item and its members:

```
$ shibac api std::json::Object
pub struct Object
pub fn Object::keys(&self) -> ObjectKeys
```

A package is named by its own name (`shibac api http::v2`). It is a dependency of the current package, or one that ships with the compiler in `packages/` beside `std`, which also works outside any package. `std::http::v2`, where `http` is such a package and not a module of `std`, exits 2 and names the path to ask for instead.

### 11.5 Targets

- Tested in CI: `x86_64-linux-gnu`, `aarch64-apple-darwin`, `x86_64-pc-windows-msvc`, `wasm32-wasip1`.
- Not tested in CI: `aarch64-linux-gnu`, `x86_64-apple-darwin`, `x86_64-linux-musl`, `aarch64-linux-musl`, `riscv64-linux-gnu`, `aarch64-android`, `aarch64-ios`.
- `x86_64-pc-windows-msvc` is built on an x86_64 Windows host. Any other Windows target, and building for Windows from another system, is `E1017`; `shibac check --target x86_64-pc-windows-msvc` works on every host. `docs/windows.md` lists what does not work there.
- On Unix a program that starts with a closed standard descriptor gets `/dev/null` there, as in Rust, so that no file it opens takes that number. A library does not do this: the descriptors are its host's.

**Cross-compiling** needs a C cross compiler for the target that is already installed, and one `shibac target add <triple>`. Nothing is downloaded.

- The compiler is `<triple>-cc` on `PATH`, or the one `SHIBA_CC_<TRIPLE>` names with its arguments. `SHIBA_CC_X86_64_APPLE_DARWIN="cc -arch x86_64"` cross-builds between macOS architectures.
- `target add` builds the runtime archive `libshiba_rt.a` into `~/.shiba/targets/<triple>/` (or `$SHIBA_HOME/targets`), and records the triple in `~/.shiba/targets.toml`.
- `--target <triple>` compiles for that triple and links with that archive and compiler. A triple with no installed runtime is a link error that names the command to run.
- `shibac check --target <triple>` needs no compiler and no runtime for the target. `import c` reads a header as the target's compiler would: its macros, and the sizes of `long`, `wchar_t` and `char`. clang has `<stdint.h>`, `<stddef.h>` and the like for every target. For others, `SHIBA_CC_<TRIPLE>` names where they are (`--sysroot`, `-isysroot`, `-isystem`, `-I`); the rest of it is not read and the compiler is not run. A build does run it, and also takes the directories that it says it searches. A header that is not found is `E1016`.
- The archive records a hash of the runtime sources in `runtime.hash`. An archive whose hash differs from the compiler's is ignored.
- The output goes to `target/shiba/<triple>/<profile>/`, so it never overwrites the host build in `target/shiba/<profile>/`.

**`wasm32-wasip1`** builds a command module, `<pkg>.wasm`. It always uses LLVM, so it needs a `shibac` built with `--features llvm` (else `E1009`). `--emit cdylib`, `python` and `rust` are `E1009`, and `shibac test` with this target is a usage error.

- It needs wasi-sdk, in `$WASI_SDK_PATH`, then `$SHIBA_HOME/wasi-sdk`, then `~/.shiba/wasi-sdk`. The first of these variables that is set decides, and the directory must hold `bin/clang`. `scripts/fetch-wasi-sdk.sh` installs wasi-sdk-34 and checks its SHA-256.
- Unless `SHIBA_CC_WASM32_WASIP1` is set, it compiles and links with the SDK's `clang --target=wasm32-wasip1 --sysroot=<sdk>/share/wasi-sysroot` and archives with its `llvm-ar`. A link with no current runtime archive builds one itself.
- `shibac run --target wasm32-wasip1 [-- args]` needs `node`. It writes `wasi_run.mjs` beside the module and runs `node --no-warnings wasi_run.mjs <pkg>.wasm args…`. `$SHIBA_NODE` names another node; a missing one is an internal error that names it.
- The module's `argv[0]` is its path. It sees the whole environment, has `.` and `/` open, and starts in the host's working directory, so relative paths work as in a native program. It shares stdio, and its exit code is the command's. A wasm trap prints `wasm trap: <message>` on stderr and exits 134.
- The runtime is a subset. Spawning a thread, every `std::net` call and `Command::status` panic with `P0007`. `process::id` is always 1. A panic exits with 134, as Rust's does there.
- `cfg(target_os)` is `"wasi"`, `cfg(target_env)` is `"p1"` and `cfg(target_pointer_width)` is `"32"`.

**Static C libraries.** `SHIBA_STATIC_C` lists the `[dependencies.c]` `pkg-config` names to link statically (comma-separated, `*` for all).

- For each, `shibac` runs `pkg-config --static --libs`. It replaces every `-l<name>` that plain `--libs` also names with the path of its `lib<name>.a`, from one of the `-L` directories or the package's `libdir`. A `Libs.private` extra stays, and so do `c m dl pthread rt util resolv gcc gcc_s`. A system `libdir` gets no `-L`. The archives come after every C and C++ object.
- A library with no archive is an error (`E1014`), not a dynamic link.
- Changing `SHIBA_STATIC_C` or `PKG_CONFIG_PATH` links again.

### 11.6 Incremental builds

`build`, `run`, `test` and `check` reuse the work of earlier builds of the same package, in both profiles. `SHIBA_INCREMENTAL=0` turns this off for one command.

#### 11.6.1 The guarantee

A rebuild behaves exactly as a clean build of the same sources, options and compiler in an empty `target/`:

- the same diagnostics, in the same order and with the same spans. A warning is reported on every build that compiles its code, not only on the first;
- a program with the same observable behaviour: output, exit code, panic messages and their locations (`file:line:col`). Byte-identical files are **not** promised;
- the same success or failure. An edit that introduces an error, and its revert, leave no state behind.

This holds for every profile, target and backend, with and without the daemon, and in any order of earlier builds. A cache that is missing, cut short, unreadable or from another compiler is a miss, never an error: the build proceeds as a clean one and rewrites it. A violation of this section is a compiler bug.

#### 11.6.2 What an edit invalidates

At least the following is invalidated:

- A change inside one function body invalidates that body and the codegen units that hold it or inline it.
- A change to an item's interface (a signature, a field, a variant, a trait member, a `const` value, an attribute) invalidates the items that name it, transitively, and the bodies that use them.
- A change of the compiler, target, profile, backend, `cfg`/features, the set of source files, `[dependencies]`, a build script's output or the linked C objects and libraries invalidates everything that reads them. The link runs again only when one of its inputs changed.
- A dependency is invalidated by its own sources under the same rules. An edit in it invalidates the dependents' bodies that use the edited items.

#### 11.6.3 Release builds

Release builds have the same guarantee. A rebuild never does more work than a clean build, and a rebuild that changes nothing generates no code and does not link.

A small program is one LLVM module. Inlining works across the whole program, so an edit that changes the module builds its one object again, at the cost of a clean build. An edit the program does not reach (one to code that only another `[[bin]]` calls) links again without optimizing again.

A large program with `lto = "thin"` (the default, §12.2) is cut into partitions once its module passes a fixed size.

- The number of partitions depends on the module's size, never on the machine. They are optimized in parallel.
- A function goes to the partition of its module, or of its only caller. A partition also holds a copy of each small function it calls from another partition, to inline, and of each constant it reads.
- A partition's object is reused when everything it was built from is unchanged. So an edit to one body rebuilds the partition that defines it and, if the body is small, the partitions that copy it.
- An edited body that is a small share of its partition moves to an edit partition of its own. The first edit rebuilds both, and a later edit of it only the edit partition. Putting the body back as it was moves it home.
- A program built after such an edit can differ in its bytes from a clean build of the same source, never in its behaviour.

`lto = "fat"` keeps one module at any size.

#### 11.6.4 Storage

The cache is in `target/shiba/<profile>/.incremental/` (per target triple for a cross build). Each file is written under a temporary name and renamed into place. It holds:

- a manifest, with the warnings of each body that will not be checked again;
- one object per codegen unit. For a release build that is one per partition, or one for a module that is not partitioned, named by a hash of what it was built from;
- for a debug build, the generic instances it emitted, with what each uses.

A debug rebuild instantiates again only what a changed body reaches and what the units it rebuilds hold. When the stored instances cannot name those (a changed generic body, new drop glue or a new vtable), it instantiates the whole program, as a clean build does. Objects that the manifest no longer names are deleted at the end of a build.

The bindings of each `import c` are kept beside the cache, in `.cimport/`, with the hash of every file clang read for them, and made again when one of those changes. `shibac clean` removes the cache. The format is private and versioned, and a compiler never reads another format.

#### 11.6.5 Measuring

`bench/run.sh --incremental` measures the §1.1 target for a debug build on a generated 100k-line package. `tests/incremental/` checks §11.6.1 by comparing incremental builds with clean ones.

#### 11.6.6 Shared cache

Two caches are shared by all of a user's packages, under `$SHIBA_HOME/cache` (else `~/.shiba/cache`). §11.6.1 applies to them unchanged.

- `units/` holds codegen unit objects. `SHIBA_SHARED_CACHE` names another directory, and an empty value turns it off. `SHIBA_SHARED_CACHE_MB` is its size limit (default 4096). Each of its 256 directories may hold 1/256 of that. A build that adds much to one deletes the least recently used objects there, and one build in eight looks at a few others. So the cache may be a little over the limit, or more if single objects are larger than a directory's part, as the last one used stays, and a lower limit takes effect over many builds.
- `c/` holds objects compiled from C sources, up to 2 GiB. `SHIBA_C_CACHE=0` turns it off, and `shibac clean --cache` empties it.

### 11.7 Timings

These variables print to stderr and do not change the build:

- `SHIBA_TIMINGS=1` (or `SHIBA_TIME_PASSES`): the wall time of each driver pass (parse, resolve, check, mono, unwind analysis, codegen, link…). `SHIBA_TIMINGS=2` also prints the time since the first mark at each mark, so time outside the passes shows as a gap.
- `SHIBA_LLVM_TIME=1`: the LLVM backend's steps (declare, bodies, verify, dce, …), the module's function count and weight, the partition loads, each partition's `o3` and emit time, and why a partial build was or was not taken.
- `SHIBA_LLVM_IR=1`: each module's LLVM IR before optimization, headed `=== <package> ===`. `SHIBA_LLVM_IR_OPT=1`: the same after `default<O3>`, headed `=== <package> (optimized) ===`.
- `SHIBA_LLVM_TOP=N`: the N functions whose O3 function simplification passes take longest, run one by one on a copy of the module, with their share of the total (without inlining).
- `SHIBA_UNWIND_STATS=1`: how many functions cannot unwind. `SHIBA_UNWIND_WHY=<text>`: for each function whose symbol contains the text and may unwind, the call chain to what may panic.
- `SHIBA_DUMP_REGIONS=1`: for each body the region checker solves, its locals' types with their region variables, each higher-ranked placeholder and the span that made it, and every outlives edge `'?a: '?b` with its span. `E0805`'s "must outlive" messages name the same variables.
