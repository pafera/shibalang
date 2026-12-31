## 6. Modules and Visibility

- One file is one module. `foo/mod.shiba` is module `foo`, and `foo/bar.shiba` is `foo::bar`.
- `mod name { … }` is a module inside its parent's file (`pub mod` exports it). It nests, and `#[cfg(test)] mod tests { … }` holds a file's tests. `mod` is a contextual keyword.
- A package's root is `src/lib.shiba` (library) or `src/main.shiba` (program), not both (`E0402`). A program has one root module, and every other file of the package is a module of it, shared as `pkg::…` by `src/main.shiba` and each `[[bin]]` (`src/bin/*.shiba`). To convert a Cargo package with `lib.rs` and `main.rs`, move the library's items into a module.
- Items are private by default. `pub` exports from the module; `pub(package)` exports within the package only.
- `use path::to::item` imports an item. `use path::{a, b}` is allowed. Rust's other trees (`{self, B}`, `{B as C}`, nested `a::{b::{c, d}, e}`) are accepted spellings (`W0006`) of one `use` per path. `use path::Trait as _` checks the path and binds no name (methods need no import), but the trait counts as imported (§5.8).
- `use path::*` binds every visible item the module defines. An item of the module itself or an explicit `use` of the same name wins and hides the glob's, also a trait's for method calls (§5.8). Using a name that two globs give, or exporting it with `pub use`, is `E0404`; a module of a file that two globs export is one only where the name is used. A glob does not bring in the target's own imports, except to a module inside the target: `use pkg::*` in `mod tests` also sees what the file imports, by globs too.
- `pub use path::to::item` re-exports an item through its module. A private item is not re-exported, and a `pub(package)` one only within the package.
- Paths start at a root: `std::`, `pkg::` (the current package) or a dependency's name. A name in scope (an item, a `use` binding, a child module) also starts a path. Rust's relative `crate::`, `self::` and `super::` are accepted spellings (`W0006`, §2.1) whose fix writes the absolute path. A `super::` that climbs out of the package is `E0408`.

```
use pkg::geometry::Shape
use std::fs
use serde::Serialize
```

## 7. Attributes

Closed set:

```
#[derive(Trait, ...)]              // and `SoA`, see below
#[repr(c)] or #[repr(C)]  #[repr(u8)] #[repr(transparent)] #[repr(packed)]
#[inline] #[inline(never)] #[cold]
#[test] #[bench] #[ignore(reason = "...")]
#[cfg(test)]  #[cfg(debug_assertions)]  #[cfg(feature = "x")]
#[cfg(target_os = "linux")]  #[cfg(target_arch = "aarch64")]  #[cfg(target_pointer_width = "64")]
#[cfg(not(p))]  #[cfg(all(p, q))]  #[cfg(any(p, q))]
#[deprecated(note = "...")]
#[must_use]
#[json(rename = "...")]          // options for a derived std::json impl
#[default]                        // the variant a derived enum `Default` returns
#[export(name = "c_symbol")]      // see §8
#[unsafe_no_mangle]
#[track_caller]                   // the compiler's own; std's panic sites use it
#[may_dangle]                     // the compiler's own; on std's `Drop` impls that only drop their contents; `(Item)`: and an item of the iterator
#[stores_args]                    // on a method that keeps its arguments in `self`, by `unsafe` means, after the call
#[no_drop]                        // the compiler's own; a std struct whose fields are never dropped (`ManuallyDrop`)
#[not_prelude]                    // the compiler's own; a std trait whose methods need a `use` of it (`Borrow`)
```

An unknown attribute is `E0501`.

**`cfg`.** A `#[cfg(...)]` predicate is `test`, `debug_assertions`, `panic = "..."`, `target_os = "..."`, `target_arch = "..."`, `target_pointer_width = "64"` or `"32"`, `feature = "..."`, or a combination of them with `all(...)`, `any(...)` and `not(...)`. `unix`, `windows` and `target_family = "…"` (`unix`, `windows`, `wasm`) follow `target_os`. `target_env` is `"gnu"`, `"musl"`, `"msvc"`, `"p1"` (wasm32-wasip1) or `""` (macOS), as in Rust. An unknown predicate is `E0506`.

- `feature = "x"` is true when the package has its feature `x` on (§12.2).
- A false `#[cfg]` drops the item, impl member, field, enum variant, match arm or statement before name resolution, so the names it would define do not exist.
- `#[test]` implies `#[cfg(test)]`: a test function is not part of a normal build.
- `cfg(pred)` is the same predicate as a value: a `bool` known at compile time. It drops no code, so both branches of an `if` around it are type-checked. Rust's `cfg!(..)` is its `W0006` spelling, and the fix deletes the `!`.
- A `cfg` item, `use` or local in scope makes `cfg(..)` an ordinary call. `cfg!(..)` is always the builtin. Where a `cfg` is in scope, the fix that deletes the `!` is only `likely`, because it would change which function is called.

**Lint levels.** Rust's `allow`, `warn`, `deny`, `forbid` and `expect` (tool lints like `clippy::x` included) are read and ignored, on an item, member or statement, or as `#![…]` above a file's first item. shiba's own lints are set in `shiba.lint` (§11.3). Another `#![…]`, or one below an item, is `E0501`.

**`#![windows_subsystem = "windows"]`**, above the first item of a program's main file, makes a Windows program that opens no console window, as in Rust; `"console"` is the default. `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` does so in a release build only. What such a program prints is lost unless its output is redirected. A test program keeps its console, and other systems ignore the attribute. Of two that apply, the first counts. In another file, or with another value, it is `E0501`. A `#![cfg_attr(…)]` may set only this and lint levels.

**Tests.** A test may return a `Result` (an `Err` fails it) or an `ExitCode`. `#[should_panic]` makes a `#[test]` pass only if it panics; with `expected = "text"` the panic message must contain the text. `#[ignore = "why"]` is `#[ignore]` with a reason.

**`#[default]`** goes on an enum variant only (`E0501` elsewhere). `#[derive(Default)]` on an enum returns its one `#[default]` unit variant. No such variant, two, or one with fields is `E0503`.

### JSON attributes

`#[json(...)]` sets options for a derived `Serialize` or `Deserialize`. An unknown or misplaced option is `E0507`.

| Where | Options |
|---|---|
| a field | `rename`, `alias`, `default`, `skip`, `skip_if_none`, `skip_if`, `flatten`, `with`, `lenient`, `check`, `error` |
| a variant | `rename`, `other` |
| a struct or enum | `rename_all`, `deny_unknown_fields` with `allow`, `tag`, `content`, `untagged` |
| a struct | `view`, `lenient`, `default` |

- `default` on a struct is serde's container default: every absent field without its own `default` (and not flattened) is `Default::default()`.
- `lenient` reads a missing, `null` or mistyped member (one whose `from_json`, or `with` module's, fails) as the field's default: the fn of `default = "path"`, else `Default::default()` (`E0744` without one; `Option` gives `None`). On a struct it covers every field but flattened ones and those with `error`. Input that is not an object still fails, as does a field under two of its names, and `deny_unknown_fields` still applies.
- `skip` never writes or reads the member, as in serde. The field is the fn of `default = "path"`, else `Default::default()`. Its type need not implement `Serialize` or `Deserialize`, nor `Default` when `default = "path"` is given. The `Atomic*` integers and `AtomicBool` implement `Default` (zero, `false`).
- `skip_if = "path"` (serde's `skip_serializing_if`) leaves the member out when `path(&field)` is true, for a `fn(&T) -> bool` resolved like `with`. Reading is unchanged, so it usually goes with `default`. It applies in views and beside `with`.
- `error = "text"` makes a missing member (with no `default`, and not an `Option`) or a mistyped one fail with `JsonError::of("text")`, with no `field` prefix, so `message()` is exactly the text.
- `check = "path"` runs `path(&field)`, a `fn(&T) -> Result<(), String>`, right after the field is read, once `default`, `lenient` and `with` have applied and before later fields are read. `Err(text)` fails with `JsonError::of(text)`, with no `field` prefix. It is for `Deserialize` only. On a variant or struct it is `E0507`.
- `with = "m"` names a module, resolved like a path written beside the struct. Its `pub fn to_json(value: &T) -> json::Value` and `pub fn from_json(value: &json::Value) -> Result<T, json::JsonError>`, with `T` the field's type, replace the field's own impls. It combines with `rename`, `alias`, `default` and `skip_if_none`.
- `with = "std::json::via_i64"` reads an integer field through `Value::as_i64` and then `T::try_from`. A float, a non-number or a value past `i64::MAX` fails (with `lenient`: the default). It writes the value as its own number.
- `with = "std::json::write_only"` beside `default` writes the field and never reads it, and `skip_if = "std::json::always"` reads it and never writes it: serde's `skip_deserializing` and `skip_serializing`. The field takes its default as with `skip`, and `deny_unknown_fields` refuses the member. The module needs its whole path.
- `other` on one unit variant of an externally tagged enum, or of one with `tag`, reads any unknown variant name as that variant, as in serde.
- `flatten` reads as serde's. A flattened field sees only the members that no other field's name or `alias` reads (nor the `tag`). Flattened fields read in declaration order. A struct with no `flatten` of its own, or an externally tagged enum, sees and takes only its members or the first variant it finds. A map, and every other type, sees all that is left.
- `tag = "t"` writes an enum's variant name as the member `t` among its fields; a tuple variant is `E0505`. With `content = "c"` too, the variant is `{"t": "Name", "c": payload}`, for every shape of variant, and a unit variant has no `c`. Both read as serde's.
- `std::json::from_value_fitted(value, fit)` is `from_value` where `fit` is asked for another value when one is not what a `bool`, a number, a `String` or an externally tagged enum reads (a `std::json::Wanted` says which). So `"80"` can be read as a `u16`. `None` leaves the error.
- `untagged` reads as serde's: each variant in declaration order, and the first whose read succeeds wins. A unit variant reads `null`, a newtype the payload type, a tuple an array of exactly its length, and a named variant an object. If none does, the error is `data did not match any variant of untagged enum <Name>`.
- `view(name(a, b = "member", …))`, one per wire shape, makes `#[derive(Serialize)]` also emit `pub fn to_json_<name>(&self) -> json::Value`, which writes exactly the listed fields in the listed order. `b = "member"` renames for that view only; otherwise the field's `rename`/`rename_all` name is used. Field `with`, `skip_if_none`, `skip_if` and `flatten` apply, and `skip` does not. A view only serializes. `to_json` keeps declaration order.

As in serde, a struct, and a struct variant of an externally or internally tagged enum, also reads from an array of its fields in order, without the skipped ones: `[1, "x"]`, `{"V": [1, "x"]}`, `["V", 1, "x"]`. Only fields with a `default` or `lenient` may be missing at the end, and an `Option` is not one by itself. A type with a `flatten`, and a struct marked `lenient`, read from an object only.

A field that is there under both its name and an `alias`, or under two aliases, is the error ``duplicate field `name` ``, as in serde. So is a member that a struct has twice in the text. In a struct with a `flatten`, an enum with a `tag` or `untagged`, a map and a `Value`, and inside a field with `with`, `lenient` or `error`, the last one wins. A name that two fields have, as their own or as an `alias`, is the earlier field's, as in serde; an `alias` that is the `tag` does nothing.

A newtype struct or variant (one unnamed field) is its field's JSON, as in serde: `Id(7)` is `7`, the variant is `{"A": 1}`, and untagged it is `1`.

Options that do not go together:

| Error | Case |
|---|---|
| `E0505` | `lenient` beside `flatten` |
| `E0505` | `skip_if` beside `skip`, `skip_if_none` or `flatten` |
| `E0505` | `error` beside `lenient`, `skip` or `flatten` |
| `E0505` | `check` beside `skip` or `flatten` |
| `E0505` | `with` beside `flatten` or `skip` |
| `E0505` | `other` on a variant with fields, on two variants, or with `content`/`untagged` |
| `E0505` | `Deserialize` on a tuple struct that does not have exactly one field |
| `E0505` | a `view` without `Serialize` |
| `E0507` | in a `view`: an unknown field, a field listed twice, a repeated view name; or a view on an enum |

`json::from_value::<T>(&v)` reads a parsed `Value` as a derived `T`.

`Value::from(x)` and `x.into()` cover every integer, `f32`, `f64`, `bool`, `char`, `String`, `&str`, `Vec<Value>`, `Object` and `Option<T>` (`None` is `Null`). `Object::from([("k", v.into()), …])` and `collect::<Object>()` take `K: Into<String>` pairs. `Value::uint(v.len().into())` widens a `usize`. `Value::from(p)` of a `Serialize` struct is `E0744` with a likely fix, `p.to_json()`.

Two idioms (`W0008`) find hand-written JSON code:

- `json_value`: a hand-built scalar (`Value::uint(x as u64)`, `Value::Number(Number::from_i64(x))`, `Value::Bool(b)`, `Value::String(s.to_string())`). The fix is `x.to_json()` when it builds the same `Value`.
- `json_derive`: code that a derive would replace.
  - Reading: a struct literal filled from two or more literal-key reads (`v.get_str("k")`, `get`, `get_i64`, …) of one `Value`. The hint names the derive and the `rename`/`default`/`skip_if_none` options it needs.
  - Writing: an `Object` built by `Object::new()` and two or more `o.insert("k", …)` (or `Object::from([…])`) of one struct value's fields (`s.f`, `s.f.to_json()`, `Value::from(s.f)`, a `json_value` constructor). The hint names `#[derive(Serialize)]` and its options. Under `if let Some(x) = &s.f` a field is `skip_if_none`. Under another `if c` it is `skip_if`, with no likely fix.
  - The likely fixes for writing are the derive, and `s.to_json()` for the `Value::Object(o)` that follows. They come only when every field is inserted once and nothing else is. If the order differs from the declared one, they also reorder the struct's fields, because the derive writes declaration order. For a `repr(c)` struct, or one that derives `PartialOrd`/`Ord`, the hint names a `view` instead.
  - Each other obstacle is a clause of the hint. A build of a subset of the fields (or of a derived struct's fields in another order) names `view(<name>(…))` and `.to_json_<name>()`. A field written by a helper fn names `with`. A field written through a local enum's `as_str`-shaped fn (a `match self` of unit variants to distinct literals), or read through its inverse, names `#[derive(Serialize, Deserialize)]` on the enum with `rename_all` or per-variant `rename`, and `other` and `#[default]` (with `Default` in the derive) on the variant that the inverse's `_` arm reads.

### `#[derive(SoA)]`

`#[derive(SoA)]` on `struct P` makes the types `PVec`, `PRef`, `PRefMut` and the iterators of `PVec`, as visible as `P`.

- `P` has named fields, no generic parameters and no `Drop` (`E0505`).
- `PVec` has a `Vec` for each field, with its name and visibility. Its methods are `new with_capacity len is_empty reserve push pop insert remove swap_remove truncate clear get get_mut iter iter_mut sort_by_key`, and it has `Extend<P>`, `FromIterator<P>`, `From<Vec<P>>` and `Default`.
- `get` and `iter` give `PRef<'_>`, which is `Copy` and has `&T` for each field; `get_mut` and `iter_mut` give `PRefMut<'_>` with `&mut T`. Both have `to_owned() -> P` when `P` derives `Clone`.
- A `PVec` is only iterated by reference: `all.into_iter()` is `all.iter()`, and `for row in all` is `E0715`. To move everything out without a clone, take the columns (`for x in all.x`), or whole structs with `while let Some(p) = all.pop()`, the last one first.
- `PVec` also derives what `P` derives of `Clone`, `Debug` and `PartialEq`; `PRef` and `PRefMut` derive the last two.
- The columns have one length after every method, also when a clone, a drop, an allocation or the key of `sort_by_key` panics.
- Code may change the length of one column alone. Then `len` is the shortest one's, `get` and the iterators stop there, and `push`, `pop`, `insert`, `remove`, `swap_remove`, `sort_by_key` and `extend` panic before they change anything.

It pays for loops over few of many fields: with eight `f64` fields, a loop over `all.x` took a third of the time of one over a `Vec<P>`. It does not pay where code mostly handles whole rows: there `push` took two to five times as long and `sort_by_key` two to four times. In a dev build, loop over the columns themselves: `iter` is much slower there.

## 8. Foreign Function Interface

### 8.1 Calling C

```
extern "c" {
    fn strlen(s: *const u8) -> usize
    static errno: i32
}
```

Or import a header. `shibac` reads it with libclang when it builds, and caches the bindings:

```
import c "counter.h" as counter
import c "store.h" as store { link = "store" }

fn main() {
    let v = unsafe { counter::counter_version() }
}
```

A header is looked for in the package, in its `include` directories and beside the importing file. The system include directories are not searched, and some system headers do not import yet.

A parameter written as an array or a function is a pointer, as in C: `int p[4]` is `*mut i32`, `int p[3][2]` is `*mut [i32; 2]` and `int f(int)` is `fn(i32) -> i32`. An array in a struct stays one.

A C name takes shiba's casing: `zlibVersion` becomes `zlib_version`, `sqlite3_stmt` becomes `Sqlite3Stmt`, and an enum constant or a `#define` becomes `SCREAMING_SNAKE_CASE`. The C symbol is kept: `zlib_version` is declared as `#[export(name = "zlibVersion")] fn zlib_version(...)`. Two names that become the same are `E1016`.

Mapping rules:

| C | shiba |
|---|---|
| `int` | `i32` |
| `char`, `unsigned char` | `i8`, `u8` |
| `long` | `i64`, on Windows `i32` |
| `long long` | `i64` |
| `float`, `double` | `f32`, `f64` |
| `size_t` | `u64` |
| `const char*`, `void*` | `*const u8`, `*mut u8`, with the helper `CStr` |
| other pointers | raw pointers |
| a struct | a `#[repr(c)]` struct, passed by pointer |
| an enum | `pub type Name = i32`, with one `pub const` per constant |
| a typedef | `pub type` |
| a function pointer | `fn(...) -> R` |
| an object-like `#define` that holds an integer | `pub const Name: i64` |

Only the declarations in the named header itself are bound, so `import c "counter.h"` does not bring in the `<stdio.h>` it includes. What the language cannot express is left out: a variadic function, a union, a bitfield, a struct passed or returned by value, and any type with no shiba form. A struct with such a field is bound without its fields, for use behind a pointer. `W0005` names them, and the generated module lists each with its reason.

### 8.2 Calling C++

```
import cpp "mylib.hpp" as mylib { std = "c++17", link = "mylib" }
```

C++ names are mangled, so `shibac` writes a C shim for every function it binds, such as `extern "C" int shiba_cpp_0(int arg0) { return mylib::add(arg0); }`. The shim is inside the function's own namespace, so a type that the header names without its namespace still resolves. `shibac` compiles the shims with `c++` and links them. `std` picks the language standard (default `c++17`) and `link` adds a library.

A class becomes an opaque handle, `Counter { pointer: *mut u8 }`. `Counter::new(...)` calls the first public constructor, each public non-static method is a `pub fn` (`&self` for a `const` method, else `&mut self`), and a `Drop` deletes the object. Free functions, enums and namespaces are bound the same way.

Not bound: a template (the `instantiate` list is accepted but is `W0005`), a static or pure virtual method, and every overload after a function's first declaration (`W0005`). `std::string` and `std::vector` are bound only as their C counterparts. An exception that crosses into shibalang aborts.

### 8.3 Calling Rust

`shibac` uses a Rust crate through its C ABI. It builds the crate as a static library with `cargo rustc --release --lib --crate-type staticlib`, and binds the header that declares its `#[no_mangle] pub extern "C"` functions. In `shiba.toml`:

```toml
[dependencies.rust]
mycrate = { path = "../mycrate", header = "mycrate.h", features = ["std"] }
```

`path` is the crate's directory. `header` names the header the crate ships; without it `shibac` runs `cbindgen` to write one. The header is bound as in §8.1, so `import c "mycrate.h" as mycrate` gives its functions shiba names, and the archive is linked with the program.

A crate with no C ABI needs a shim crate that has one. `shibac` does not write such a shim, because it cannot read Rust signatures.

### 8.4 Calling Python

```
use std::python
import python "math" as math

fn main() -> Result<(), Error> {
    let interpreter = python::Interpreter::init()
    let gil = interpreter.gil()
    let root = math::sqrt(gil, &python::new_float(gil, 2.0))?
    println("root {}", root.as_f64(gil)?)
    Ok(())
}
```

`shibac` links the CPython C API that `python3-config` names. A program that never calls into `std::python` links nothing extra.

- `import python "module"` runs `python3` over the module and writes one shiba function per public function, with signatures from `inspect`. An annotated `int`, `float`, `bool` or `str` becomes `i64`, `f64`, `bool` or `&str`. Anything else, an unannotated parameter included, is a `PyObject`, which converts through `as_i64`/`as_f64`/`as_bool`/`as_string`.
- A `PyObject` holds one reference and releases it when dropped. Passing one shares it, and does not move it.
- A raised exception becomes the `Err` of the call's `Result`.
- The GIL is a `&Gil` token parameter. `Interpreter::init()` takes it for the program, and `Interpreter::gil()` hands it out.
- The program's working directory joins `sys.path`, so a module there can be imported.

### 8.5 Calling Go, Zig, other

Anything with a C ABI uses §8.1. Go works through `-buildmode=c-archive` and Zig through `export fn`. The `[dependencies.go]` and `[dependencies.zig]` sections run those toolchains and import the header they produce.

### 8.6 Being called from other languages

```
#[export(name = "shiba_add")]
pub extern "c" fn add(a: i32, b: i32) -> i32 { a + b }
```

`shibac build --lib-type cdylib` writes a shared library and a C header, `<name>.h`. A `cdylib` or `staticlib` keeps every non-generic `#[unsafe_no_mangle]` function, called or not, and every static with `#[unsafe_no_mangle]` or `#[export]`, read or not; an executable keeps only the ones it reaches. `--emit python` also writes a Python module based on `ctypes`, and `--emit rust` a `-sys` crate. A C program that links a `staticlib` names it before the runtime, `libshiba_rt.a`: in the other order a panic may abort without its drops.

Only `#[export]` and `#[unsafe_no_mangle]` give a plain name; `extern "c"` alone does not, nor does either on a generic function or a trait's own method (`W0012`, and `E0601` for `#[export]`). Two items with one plain name are `E0404`; `main` is the plain name of the root module's `fn main`, also in a library.

Only `#[repr(c)]` types, primitives, raw pointers, and `extern "c" fn` pointers may cross an `export` boundary (`E0601`).

### 8.7 ABI

The native shibalang ABI is not stable. The C ABI is. An `extern` declaration never uses the native ABI.

