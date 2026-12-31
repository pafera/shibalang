# shibalang

shibalang is a compiled systems language that looks like Rust and is made for AI
models to write. It has ownership and borrowing, no garbage collector, and one
standard way to write each construct. The compiler and package manager is
`shibac`; source files end in `.shiba`.

This is v0.2.8 and pre-1.0: the language and the tools can change between
versions. macOS and Linux are the main platforms. Windows works with some
[limits](docs/windows.md).

## Compared with Rust

Five programs were ported from Rust to shiba:
[shibacode](https://github.com/pafera/shibacode), a coding agent;
[shibaterm](https://github.com/pafera/shibaterm), a terminal session manager;
[shibafileserver](https://github.com/pafera/shibafileserver), a file server; and the
search tools [shibafd](https://github.com/pafera/shibafd) and
[shibaripgrep](https://github.com/pafera/shibaripgrep). After an edit, the three large
ports rebuild with 30 to 70 times less CPU time and the two search tools with 5 to 7
times less. Every port is about half the size of its original or less. The file server
uses about a fifth of the memory under load.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/benchmarks-dark.svg">
  <img src="docs/img/benchmarks-light.svg" alt="Bar charts of shiba against Rust: rebuild time, clean build time, program size, file server memory, and the CPU time of fd and ripgrep searches. The numbers are in docs/benchmarks.md." width="880">
</picture>

Rust still wins in places. The Rust file server lists files about 13% faster, and `rustc`
needs less memory for a clean build of the two larger programs. ripgrep is about
2.4 times as fast as its port when it ignores case, and 4 to 5 times as fast on
matches in one large file. Speed in small programs is mixed: each language wins
some. The ports leave out or change some features, so read this as program
against program. [All results and the
method](docs/benchmarks.md) (Apple M3 Max, macOS, December 2026).

## How it differs from Rust

- **One form.** `shibac fmt` gives each program one layout and one spelling. Many
  Rust spellings also compile, and `shibac fix` rewrites them.
- **Smaller syntax.** No semicolons, no user macros, no `async`. Closures are
  `fn(x) { x + 1 }`. Bounds go in `where` clauses.
- **Simpler lifetimes.** A type has at most one lifetime parameter, and there is
  no `for<'a>`.
- **Different defaults.** An integer literal with no other type is `i64`.
  Overflow panics in release builds too. `Map` keeps insertion order.
- **More in `std`.** JSON, signals, random numbers, file watching and a TCP server
  are built in.
- **C headers import directly.** `import c "mylib.h" as mylib` binds a header in your
  package. It does not search the system include directories.
- **Output for tools.** Every command takes `--json`, and diagnostics carry fixes
  that `shibac fix` can apply.

shibalang does not accept every Rust program. `shibac import` converts a Cargo
project and writes `PORT.md`, which lists what is left to do by hand.

## Install

On macOS (Apple silicon) or Linux (x86-64 and ARM64), run:

```sh
curl -fsSL https://raw.githubusercontent.com/pafera/shibalang/main/scripts/get.sh | sh
```

It installs the newest release into `~/.shiba/bin` and adds that to your `PATH`. The
comment at the top of the script lists its options.

The [releases page](https://github.com/pafera/shibalang/releases) also has:

- **macOS:** an installer, `shibalang-<version>-aarch64-apple-darwin.pkg`.
- **Windows 10 and 11 (x64):** an installer,
  `shibalang-<version>-x86_64-pc-windows-msvc-setup.exe`. To install from PowerShell
  instead, run
  `irm https://raw.githubusercontent.com/pafera/shibalang/main/scripts/get.ps1 | iex`.
- An archive for each system, with a checksum. Unpack it anywhere, keep its files
  together, and add the folder to your `PATH`.

`shibac` links programs with a C compiler, and on Linux it runs packages' build scripts in a
`bubblewrap` sandbox. You may need to install these:

- **macOS:** `xcode-select --install`
- **Debian and Ubuntu:** `sudo apt install build-essential bubblewrap`
- **Windows:** clang and the Visual Studio Build Tools, which the installer offers to
  install.

For an Intel Mac or another system, [build from source](#build-from-source).

## Hello, world

```sh
shibac new hello
cd hello
shibac run
```

`src/main.shiba` is the program:

```rust
fn main() {
    println("hello, world")
}
```

`shibac test` runs every `#[test]` function:

```rust
#[test]
fn two_plus_two() {
    assert_eq(2 + 2, 4)
}
```

`shibac run hello.shiba` runs a single file with no package.

## Commands

| Command | What it does |
|---|---|
| `shibac new <name> [--lib]` | create a package in a new directory |
| `shibac init` | create a package in the current directory |
| `shibac import <rust> <new>` | convert a Cargo project into a new shiba one |
| `shibac build` | compile and link |
| `shibac bundle` | make an app and a disk image for macOS, or an installer for Windows |
| `shibac run [-- args]` | compile and run |
| `shibac check` | check types and borrows without building |
| `shibac test [filter…]` | build and run the tests |
| `shibac bench [filter]` | build and run the benchmarks, optimized |
| `shibac fmt [--check] [path…]` | format the source files |
| `shibac fix` | apply every fix the compiler is certain of |
| `shibac explain <code>` | explain a diagnostic code |
| `shibac primer` | print the short language guide for AI models |
| `shibac api [package]` | print a package's public API as signatures |
| `shibac map` | print a short index of the package |
| `shibac add <name> [--path <dir>]` | add a dependency |
| `shibac remove <name>` | remove a dependency |
| `shibac update [name]` | choose dependency versions again |
| `shibac tree` | print the dependency tree |
| `shibac search <word>` | search the package registry |
| `shibac login` | save a registry token |
| `shibac publish` | submit the package to the public registry, or write it to a `file://` one |
| `shibac yank <name> <version>` | withdraw a published version |
| `shibac target add <triple>` | set up a cross-compilation target |
| `shibac doc` | write the package's documentation as Markdown |
| `shibac clean` | remove compiled output (`target/shiba`) |
| `shibac lsp` | run the language server |
| `shibac daemon start\|stop\|status` | manage the background compiler |
| `shibac version` | print the compiler's version |

Add `--release` for an optimized build. [docs/cli.md](docs/cli.md) covers the
shared options, exit codes, caches and environment variables. Packages
come from the [public registry](https://github.com/pafera/shiba-packages), where you
can [submit your own](docs/publishing.md). The packages in `packages/` also come with
each release, so they need no network.

## Use with AI agents

- `shibac primer` prints what a model needs to know before it writes shiba.
  `shibac new` writes a `CLAUDE.md` and an `AGENTS.md` that point to it.
- `shibac check` reports parse, name and type errors together, in a few words each
  when a program reads them (`--json` gives one JSON object).
  `shibac fix` applies the certain fixes, and `shibac explain <code>` explains
  the rest.
- `shibac api` and `shibac map` describe a package without its source.
- `editors/claude-plugin/shiba/` is a Claude Code plugin with the language server
  and the primer. Load it with `claude --plugin-dir editors/claude-plugin/shiba`.

## Build from source

You need Rust (through [rustup](https://rustup.rs)), a C compiler and LLVM 23.1.

```sh
cargo build --release -p shibac    # writes target/release/shibac
sh scripts/install.sh              # builds, then installs into ~/bin
cargo test --workspace             # runs the compiler's tests
```

Set `LLVM_SYS_231_PREFIX` to the LLVM directory if the build does not find it. To
build without LLVM, add `--no-default-features`; `--release` builds of shiba
programs then need `backend = "cranelift"` under `[profile.release]`.

`install.sh` does not install the packages. Run `sh scripts/package.sh` and set
`SHIBA_REGISTRY=file://<this directory>/dist/registry`, or name a package by path:
`regex = { path = "<this directory>/packages/regex" }`.

## Documentation

- [Command line](docs/cli.md)
- [Applications and installers](docs/bundle.md)
- [Language specification](SPEC.md)
- [How the compiler works](docs/architecture.md)
- [Contributing](CONTRIBUTING.md)
- [Benchmarks](docs/benchmarks.md)
- [First-party packages](packages/README.md)
- [Windows](docs/windows.md)

## Licence

Copyright (C) 2026 Jim Yu. GPL-3.0-or-later; see [LICENSE](LICENSE).

Programs that you compile with `shibac` may use any licence. The standard library,
the runtime and the packages in `packages/`, which are linked into them, have an
[exception](RUNTIME-EXCEPTION.md) for this.

Some packages port or include other projects' work. Each one's
`packages/*/NOTICE` file lists it, with the notices to include when you
distribute a program that uses the package.
