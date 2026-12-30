# Language decisions

These choices can look like mistakes or gaps. They are deliberate. Each entry gives the rule, then the reason. The full language is in [SPEC.md](../../SPEC.md), and [importer.md](importer.md) covers `shibac import`.

## Shiba and Rust

- **Shiba does not accept all of Rust.** `shibac import` rewrites Rust into shiba, so a form with a safe rewrite does not need to compile. See [importer.md](importer.md#1-goal) for the order of preference.
- **A program that compiles must be memory safe.** This does not depend on Rust compatibility. Accepting unsafe code in safe shiba is always a compiler bug.
- **Each construct has one standard spelling.** This keeps diffs small and leaves nothing to choose when writing code.
- **Common Rust spellings are also accepted.** People and AI models write them from habit. They are a closed list in [SPEC §2.1](../spec/01-overview-lexical.md). A new one needs a row there, a certain fix and a test in `tests/ui/`.
- **Accepted spellings are not shown as warnings.** They are harmless, and showing them hides real problems. `--canonical` lists them.
- **There are no macros.** `println!(…)` is another spelling of the function call `println(…)`. Tools can then read a file without expanding it.
- **Attributes are a closed list.** An unknown one is `E0501`, so a typing mistake is never ignored. `#[may_dangle]` is for `std` only, because it turns off a safety check. `#[stores_args]` is for any package with `unsafe` code that keeps what a method was given (`thread::scope`): it only adds a check at the calls.

## Numbers

- **An integer literal with no other type is `i64`.** Rust uses `i32`. The wider type overflows less often. Do not change it to match Rust.
- **Overflow panics in release builds too.** A wrong number should not depend on the profile. A program can set `overflow-checks = false`.
- **Division by zero always panics,** whatever the profile says.
- **`u32` converts to `usize`, and `usize` to `u64`, `u128` and `i128`, with `From`.** Rust does not allow this, because it supports other pointer sizes. Shiba targets have 32-bit or 64-bit pointers, so nothing is lost.
- **Each integer type has one generic `TryFrom` impl,** through the trait `IntConvert`. One impl for each pair of types would be slower to load and check.

## Types and traits

- **References compare and hash through generic impls,** such as `PartialEq<&B> for &A`. Do not add the same impl for one type. The two would overlap.
- **Method lookup tries the value behind a reference before it borrows again.** With `p: &T`, `p.f()` finds `T`'s `&self` method before an impl for `&T`, as in Rust.
- **`Copy` requires `Clone`, and a `Copy` type cannot have `Drop`.** Each copy would run the destructor again.
- **`?` on a matching `Result` is built in.** `FromResidual` is only for functions that return some other type. A general impl of it in `std` would conflict with those.
- **`Path` and `OsStr` are small `Copy` structs, not unsized types.** Write `Path`, not `&Path`. The `&` form is accepted.
- **A `String` can be matched against string literals.** Rust needs `.as_str()`. The meaning is clear, and nothing is moved.
- **`assert_eq` borrows both values.** They can be used again after the check.

## Ownership and drops

- **A lock guard lives to the end of its block, as in Rust.** Ending it at its last use would change what the lock protects. `W0011` warns when a guard is held across something that waits.
- **Temporaries in a block's last expression drop before the block's variables.** This is the Rust 2024 rule. It lets `{ let m = Mutex::new(1); *m.lock() }` compile.
- **A closure captures the fields it uses, not the whole variable.** This is the Rust 2021 rule. Other fields stay free to use.
- **Dropping a value counts as using what it borrows,** if its type has a destructor. `std` containers that only drop their contents are marked `#[may_dangle]`.
- **A `const` with interior mutability is copied at each use.** A change made through one use is lost, so `W0010` warns. Use a `static` to share a value.
- **`std` code must leave a container valid before it calls user code.** User code includes `Drop`, `Ord`, `Hash` and closures. It can panic, and the container's own drop then runs.

## Panics

- **`panic = "abort"` is the default, but a panicking thread always unwinds.** A server can then lose one worker and continue. On the main thread nobody is left to use the values. The exit code is 101, as for a Rust program; only a profile that names `abort` gets a real abort, as in Rust.
- **`catch_unwind` catches only with `panic = "unwind"`.** With `abort` there is nothing to clean up the skipped functions.
- **A call moves its arguments once all of them are computed,** and so do a struct literal, a tuple and an array. Rust moves each one as it is reached; only one that is converted on the way, as to a `Box<dyn Trait>`, moves then here too. So `f(v, v.len())` compiles here, and if a later argument panics, the values named before it are dropped with their variables, not first.
- **`catch_unwind` returns a `Panic`, not `Box<dyn Any>`.** A panic always carries text, so there is nothing to downcast.

## Modules and packages

- **Every file under `src/` is a module.** There is no `mod name;` line to forget.
- **A package is a program or a library, not both.** `main.shiba` beside `lib.shiba` is `E0402`, because a program has one root module.
- **`cfg(test)` is true only for the package being tested.** Dependencies and `std` are compiled as they are in a normal build.
- **A package can pin its compiler with `shibac = "<range>"`.** A compiler outside the range stops with `E1019`, rather than failing later with a confusing error.
- **`build.shiba` runs in a sandbox.** If the machine has no sandbox tool, the build stops. Building a dependency should not be able to change the machine.

## Standard library

- **`std` needs only the C library and the shiba runtime.** Anything that needs another library, such as TLS, is a package in `packages/`. The HTTP client is a package too, because it needs TLS.
- **`Map` and `Set` keep insertion order.** Output is then the same on each run. Hashes use a random seed for each process, so that input cannot be built to make a map slow. `SHIBA_HASH_SEED` fixes the seed.
- **Atomic operations take no `Ordering`.** All of them are sequentially consistent, the strongest order. The weaker ones are easy to get wrong. An `Ordering` argument is accepted and ignored.
- **`lock()` returns the guard, not a `Result`.** A lock whose thread panicked is poisoned, and using it panics with `P0008`. Locking twice on one thread panics with `P0009` instead of waiting forever.
- **`mpsc` has one `Sender` type,** for channels with and without a limit. Code that sends does not need to know which it has.
- **`json::Value` keeps object keys in the order they were added.** Reading and writing a file does not reorder it.
- **Uppercase and lowercase conversion can return more than one character.** `ß` becomes `SS`. `char::to_uppercase` therefore returns an iterator.
- **A local time that happens twice, when clocks go back, means the later one.**
- **`fs::write_atomic` syncs the file and its directory.** Without that, a crash can lose the new file. `AtomicOptions` turns it off.
- **File watching on macOS uses `kqueue`, not FSEvents.** It uses one open file for each watched path.
- **New file descriptors are closed in child processes.** On macOS some need two steps, so the runtime holds a lock that `fork` also takes. Use that lock when you add another.

## Bundled packages

- **`aead` computes the AES S-box instead of using a table.** The time of a table lookup can leak the key.
- **`tls` needs TLS 1.2 or later, and `http` checks certificates.** A client can instead name the one certificate it accepts, for servers with a self-signed one.
- **`brotli` only compresses.** It exists so that servers can send compressed responses.
- **`regex` character tables are generated.** Edit the generator in `packages/regex/tools/`, not the output.
- **A package that copies a Rust crate copies its results, and often its error text.** Imported programs depend on both. Its README names the version it follows.

## Foreign code

- **Rust, Go and Zig dependencies are called through the C ABI.** It is the only calling convention they all keep stable.
- **The native calling convention can change at any time.** Only `#[repr(c)]` types, primitives, raw pointers and `extern "c"` functions may cross an `export`.
- **C benchmarks are built with `-ffp-contract=off`.** Otherwise C may join a multiply and an add into one step, and its results differ from shiba's and Rust's.
