# The `shibac` command line

`shibac --help` lists the commands and `shibac <command> --help` lists a command's
options. This page covers what the commands share. SPEC §11.3 describes each
command in full.

## Shared options

| Option | Effect |
|---|---|
| `--release` | build with optimizations |
| `--target <triple>` | build for another platform ([Cross-compiling](#cross-compiling)) |
| `--features <a,b>` | turn on package features; repeatable |
| `--no-default-features` | leave the package's `default` features off |
| `--emit <kind>` | `check`, `object`, `exe`, `cdylib`, `staticlib`, `python`, `rust`, `ast` or `sir` |
| `--sanitize` | link with AddressSanitizer and UBSan; needs a `clang` or `gcc` that has their runtimes |
| `--strict` | reject source that is not in the standard form |
| `--canonical` | report the Rust spellings and idioms that are normally accepted silently |
| `--error-limit <n>` | stop after `n` errors; the default is 20, and 0 means no limit |
| `--errors-only` | print errors only; the counts still include warnings |
| `--all-warnings` | print every warning, including those already shown for an unchanged file |
| `--update-lint` | write this run's warnings to `shiba.lint`, which accepts them |
| `--json` | print one JSON result on stdout |
| `--diag human\|json\|short` | choose how diagnostics are printed |
| `--progress auto\|always\|never` | show the progress of a build or an import on stderr |
| `--locked` | fail if `shiba.lock` would change |
| `--offline` | use only the lockfile and the package cache |
| `--target-dir <dir>` | choose where build output goes |
| `--std-path <dir>` | read the standard library from `dir` |
| `--daemon`, `--no-daemon` | start or avoid the background compiler |
| `--allow-unsandboxed-build` | run `build.shiba` on a machine with no sandbox |

## Output

Diagnostics are readable text when stdout is a terminal. When it is not, each is
`path:line:col: error[CODE]: message` with its fix below it, and the same one is printed
once. `--diag` or the variable `SHIBA_DIAG` overrides this; `json` gives one JSON object
per line. `run` and `test` print diagnostics on stderr, because
stdout belongs to the program.

With `--json`, stdout holds exactly one object, even when the command line itself is
wrong:

| Field | Contents |
|---|---|
| `ok` | whether the command succeeded |
| `command` | the command's name |
| `diagnostics` | the errors and warnings; `docs/json.schema.json` is the schema |
| `artifacts` | the files the command wrote |
| `data` | the command's own results |

Under `--json`, `run` sends the program's stdout to stderr. `test` puts its records in
`data.events` and also streams them on stderr, one JSON object per line.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | success |
| 1 | the package has errors, or a test failed |
| 2 | the command line is wrong, or there is no package here |
| 3 | the compiler could not do its work, for example because there is no C compiler |
| 101 | the compiler crashed; this is a bug in `shibac`, so please report it |

`shibac run` returns the program's own exit code, which is 101 after a panic. If a
signal ends the program, the code is 128 plus the signal number: a stack overflow
gives 134 (SIGABRT). `shibac test`
returns 128 plus the signal number when a test crashes with a signal other than
SIGABRT.

## Where output goes

Build output goes to `target/` in the package root:

| Path | Contents |
|---|---|
| `target/shiba/debug/`, `target/shiba/release/` | programs and libraries |
| `target/shiba/<triple>/<profile>/` | output for another platform |
| `target/shiba/<profile>/.incremental/` | the incremental cache |
| `target/shiba/<profile>.lock` | held by the command that builds there; another one waits |
| `target/doc/` | `shibac doc` output |

`--target-dir <dir>` replaces `target`, and so does `SHIBA_TARGET_DIR`; the option
wins. A relative path starts at the working directory. Builds into different
directories share only the per-user caches below. The language server also reads
`initializationOptions.targetDir`, which comes after the option and before the
variable.

## Caches

| Cache | Where | Turn off | Size limit |
|---|---|---|---|
| Incremental build | in the target directory | `SHIBA_INCREMENTAL=0` | none; `shibac clean` removes it |
| Unchanged build | in the target directory | `SHIBA_REPLAY=0` | none |
| Shared objects | `~/.shiba/cache/units` | `SHIBA_SHARED_CACHE=` (empty) | 4096 MiB, or `SHIBA_SHARED_CACHE_MB` |
| C objects | `~/.shiba/cache/c` | `SHIBA_C_CACHE=0` | 2 GiB |

The unchanged-build cache repeats the last result when no input has changed. The
shared caches let several checkouts reuse the same compiled code.
`shibac clean --cache` empties the C object cache.

`SHIBA_HOME` moves `~/.shiba`, which also holds downloaded packages, cross targets,
`config.toml` and the registry token. It does not move the daemon's socket.

## The background compiler

A daemon keeps parsed files and build state in memory, so later runs are faster. The
result is the same as without it.

- `shibac check` starts a daemon when none is running.
- `build` and `test` use a running daemon but do not start one. `--daemon` or
  `SHIBA_DAEMON=1` makes them start one.
- `--no-daemon` or `SHIBA_DAEMON=0` turns it off. This wins over `--daemon`.
- Other commands never use it.

`shibac daemon start`, `stop` and `status` control it, and `shibac daemon run` runs it
in the foreground. One daemon serves all of a user's packages. It exits after
10 minutes without work, or when the `shibac` binary changes. After `stop` it
finishes the running request first.

A command compiles by itself, without the daemon, when:

- it uses `--sanitize`, `--target` or a relative `--std-path`;
- `SHIBA_TIMINGS` is set;
- its `SHIBA_*`, `PATH`, `HOME` or toolchain variables differ from the daemon's;
- the daemon cannot be reached.

The daemon listens on a Unix socket in `$XDG_RUNTIME_DIR/shiba`, or in `~/.shiba/run`.
Only the user can open that directory. There is no daemon on Windows.

## Cross-compiling

Set up a target once, then name it in each build:

```sh
export SHIBA_CC_X86_64_APPLE_DARWIN="cc -arch x86_64"
shibac target add x86_64-apple-darwin
shibac build --target x86_64-apple-darwin
```

The target needs a C cross compiler that is already installed: `<triple>-cc` on
`PATH`, or the one that `SHIBA_CC_<TRIPLE>` names. The variable's name is the triple in
capitals, with `_` for every other character. `target add` builds the runtime for the
target into `~/.shiba/targets/<triple>/`. Keep the variable set for builds that compile
C sources.

`shibac check --target <triple>` needs none of this, and also takes
`x86_64-pc-windows-msvc` on macOS and Linux. See [cross.md](cross.md#check-only).

`--target wasm32-wasip1` builds `<package>.wasm`. It needs a `shibac` with LLVM, and
wasi-sdk, which `sh scripts/fetch-wasi-sdk.sh` installs. `shibac run --target
wasm32-wasip1` runs the module with `node`.

## Environment variables

A variable that is "on when set" is on for any value, even `0`.

### Tools and paths

| Variable | Effect |
|---|---|
| `SHIBA_HOME` | the per-user directory; default `~/.shiba` |
| `SHIBA_TARGET_DIR` | the build directory, like `--target-dir`; empty means unset |
| `SHIBA_CC` | the C compiler, with its arguments; default `cc`, or `clang` on Windows |
| `SHIBA_CC_<TRIPLE>` | the C compiler for one target |
| `SHIBA_LINK_DRIVER` | `cc` links through the C compiler on macOS instead of running `ld` directly |
| `SHIBA_STRIP` | the `strip` program; default `strip` |
| `SHIBA_STATIC_C` | `pkg-config` names of C libraries to link statically, comma-separated; `*` means all |
| `SHIBA_RT_ARCHIVE` | the runtime archive to link instead of `libshiba_rt.a` beside `shibac` |
| `SHIBA_RT_SAN_ARCHIVE` | the same for `--sanitize` |
| `SHIBA_NODE` | the `node` program that runs wasm; default `node` |
| `WASI_SDK_PATH` | the wasi-sdk directory; default `wasi-sdk` in `SHIBA_HOME` |
| `SHIBA_REGISTRY` | the default registry's URL; `file://<dir>` works |

### Builds

| Variable | Effect |
|---|---|
| `SHIBA_OFFLINE` | like `--offline`; `0` means off |
| `SHIBA_SANITIZE` | like `--sanitize`; `0` or empty means off |
| `SHIBA_PROGRESS` | `auto`, `always` or `never`, like `--progress` |
| `SHIBA_IGNORE_PIN` | `1` ignores the root package's `shibac = "…"` version requirement |
| `SHIBA_THREADS` | the number of compiler threads; the default depends on cores and memory |
| `SHIBA_INCREMENTAL` | `0` turns off incremental builds |
| `SHIBA_REPLAY` | `0` compiles even when nothing changed |
| `SHIBA_LLVM_PARTIAL` | `0` makes a release rebuild process the whole program |
| `SHIBA_SHARED_CACHE` | the shared object cache's directory; empty turns it off |
| `SHIBA_SHARED_CACHE_MB` | its size limit in MiB; default 4096; 0 still keeps up to one object for each directory |
| `SHIBA_C_CACHE` | `0` turns off the C object cache |

### Daemon

| Variable | Effect |
|---|---|
| `SHIBA_DAEMON` | `0` never uses a daemon; `1` or `auto` starts one when needed |
| `SHIBA_DAEMON_IDLE` | seconds without work before it exits; default 600 |
| `SHIBA_DAEMON_MAX_MB` | memory in MiB above which it drops the packages used least recently; default 4096 |
| `SHIBA_DAEMON_DRAIN_S` | seconds a stopping daemon waits for its running request; default 1800 |
| `SHIBA_DAEMON_STALL_S` | seconds a client waits for a first answer before it compiles by itself; default 60 |

Set `SHIBA_DAEMON_IDLE`, `SHIBA_DAEMON_MAX_MB` and `SHIBA_DAEMON_DRAIN_S` where the
daemon starts.

### Tests

| Variable | Effect |
|---|---|
| `SHIBA_TEST_TIMEOUT_SECS` | seconds before a test is stopped and fails; default 600, and 0 means no limit; `shibac import --run-tests` uses it on both sides, with 120 as the default and for 0 |
| `SHIBA_TEST_WATCHDOG_SECS` | seconds before a slow test is named on stderr; default 60, and 0 means never |
| `SHIBA_TEST_FORK` | `0` starts a new process for each test instead of forking a prepared one; `1` forks for every test. Unset, macOS starts a new process only for a test that can start programs |

### Compiled programs

| Variable | Effect |
|---|---|
| `SHIBA_HASH_SEED` | fixes the seed that `Map` and `Set` hash with |
| `SHIBA_MALLOC` | `system` turns off the runtime's own allocation of large blocks |

### Timings and debugging

| Variable | Effect |
|---|---|
| `SHIBA_TIMINGS` | on when set: prints each compiler pass's time; `2` also prints the time since the start |
| `SHIBA_TIME_PASSES` | the same as `SHIBA_TIMINGS=1` |
| `SHIBA_CLIENT_TIMINGS` | on when set: prints the time spent talking to the daemon |
| `SHIBA_BACKTRACE` | on when set: adds a backtrace when the compiler crashes |
| `SHIBA_INVALIDATED` | on when set: lists the function bodies a rebuild checks again |
| `SHIBA_CHECK_STD` | on when set: checks all of `std`, not only what the program reaches |
| `SHIBA_MONO_FULL` | on when set: a rebuild collects the whole program's functions again |
| `SHIBA_MONO_VERIFY` | on when set: compares each partial rebuild with a full one, and checks that what each function reads is in its key |
| `SHIBA_LLVM_TIME` | on when set: prints the LLVM backend's steps |

SPEC §11.7 lists more of these for work on the compiler.
