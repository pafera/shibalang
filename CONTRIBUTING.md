# Contributing

Bug reports, fixes, tests and documentation are welcome.

## Set up

You need:

- Rust, through [rustup](https://rustup.rs). `rust-toolchain.toml` picks the version.
- A C compiler.
- LLVM 23.1 for release builds: `brew install llvm@23`, or `llvm-23-dev` and `libpolly-23-dev` from [apt.llvm.org](https://apt.llvm.org). Add `--no-default-features` to build without it.
- OpenSSL 3 and SQLite, for the packages that bind them.
- `cargo install cargo-nextest`, for the faster test runner.

Set `LLVM_SYS_231_PREFIX` to the LLVM directory. `sh scripts/llvmprefix.sh` prints it. On Windows, follow [docs/windows.md](docs/windows.md).

```sh
cargo build --release -p shibac
target/release/shibac run hello.shiba    # one file needs no package
```

`shibac` reads `std/` when it runs, so a change there needs no rebuild. A change under `crates/` does.

## Find your way

[docs/architecture.md](docs/architecture.md) follows a program through the compiler and lists the crates.

| Directory | Contents |
|---|---|
| `crates/` | the compiler, in Rust |
| `std/` | the standard library, in shiba |
| `runtime/` | the small C runtime every program links |
| `packages/` | libraries that ship with the compiler |
| `tests/` | programs that the test suite compiles and runs |
| `bench/`, `eval/` | speed benchmarks, and how well models write shiba |
| `scripts/` | CI, install and release scripts |
| `docs/spec/` | the language, indexed by `SPEC.md` |

## Test

```sh
sh scripts/ci.sh affected     # format, lint and the tests your change can reach
sh scripts/ci.sh quick        # everything but the slowest tests
cargo test --workspace        # every test, with std's and the packages' own
```

Run `affected` while you work and `quick` before you open a pull request. CI runs the rest.

Most compiler tests are fixtures:

- `tests/run/*.shiba` is compiled and run. A `//! stdout:` block at the top holds the expected output.
- `tests/ui/*.shiba` must fail or warn. `//~ E0805 12:5` marks the code and position of each diagnostic. The top of `crates/shiba_driver/tests/ui.rs` lists the other marks, such as `//~ note:` and `//~ fix:`; write those by hand.

```sh
SHIBA_FIXTURE=my_case cargo test -p shiba_driver --test main                 # run one fixture
SHIBA_BLESS=1 SHIBA_FIXTURE=my_case cargo test -p shiba_driver --test main   # write its expected output
```

Read what `SHIBA_BLESS` wrote before you commit it. CI fails when a `//~` mark is lost or moves to another line; if that is right, list it in `tests/ui/markers-allowed.txt`.

`std` and the packages hold their own tests. Run one from the folder it is in:

```sh
cd std && ../target/release/shibac test chunk     # tests with `chunk` in the name
```

Some tests need a line from you when you add something:

- A new package goes in the `every_package!` list in `crates/shibac/tests/packages.rs`.
- A new code block in `docs/spec/` goes in the `EXAMPLES` table in `crates/shiba_driver/tests/sc_spec_examples.rs`.
- A new public method in `std` makes the primer longer. Raise the budget that the failing test names.

To see what the compiler made of a program, use `shibac build --emit sir`. Section 11.7 of [the spec](docs/spec/06-compiler.md) covers timings.

`tests/probes/` holds large sets of small programs with `rustc`'s verdict on each. `sh scripts/ci.sh probes` runs them after a change to type or borrow checking.

`python3 scripts/verdicts.py BASE_SHIBAC NEW_SHIBAC` runs the programs in [tests/verdicts](tests/verdicts/README.md) with two compilers and lists each changed verdict.

## Make a change

- Write a test that fails first, then the fix. Beside a program that must be rejected, add the closest one that must be accepted.
- If the language changes, update `docs/spec/` in the same pull request.
- When shiba rejects valid Rust, prefer a rewrite in `shibac import` to a change in the language. [docs/design/importer.md](docs/design/importer.md) gives the order of preference. Programs that are accepted and then break memory safety are always compiler bugs.
- [docs/design/language-decisions.md](docs/design/language-decisions.md) lists choices that look like mistakes but are not. Check it before you change one.
- For a speed claim, compare CPU time (user plus system) over several runs and give the machine.
- Keep comments short. Say why, not what.
- Write plain English, in comments, messages and docs.

Ask questions and report bugs in [issues](https://github.com/pafera/shibalang/issues). A good bug report has the shortest program that shows the problem, what you expected, what happened, and the output of `shibac version`. Report a security problem as [SECURITY.md](SECURITY.md) says. The maintainer, Jim Yu, reviews pull requests.

Put one topic in each pull request, and say in the description what changes for users.

## Licence

shibalang is under the GPL, version 3 or later. Your contribution is under the same licence, and changes to `std/`, `runtime/` and `packages/` also carry the [runtime exception](RUNTIME-EXCEPTION.md). If you port code from another project, its licence must be compatible; add its notice to the package's `NOTICE` file.
