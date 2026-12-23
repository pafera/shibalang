## 1. Overview

Shibalang is a statically typed, ahead-of-time compiled systems language. It is designed for AI models to write and read:

- **One canonical form.** Each construct has one canonical spelling, and there are no implicit conversions. Where Rust's spelling is the shorter one, it is canonical (a tail expression, `if let`, `while let`, `let … else`, `vec![a, b]`, `println("{x}")`, `json!({..})`). The compiler also accepts the spellings in §2.1 (`W0006`). `shibac fix` rewrites them, `shibac fmt` rewrites most of them, and `--strict` rejects them.
- **One layout.** `shibac fmt` gives each program exactly one formatting. `--strict` accepts no other.
- **Familiar syntax.** The syntax comes from Rust. The differences are mostly things left out.
- **Output for tools.** Every command can print JSON. Diagnostics have stable codes, byte offsets and mechanical fixes.
- **Memory safety without a garbage collector.** Ownership and borrowing follow simplified Rust rules. Programs link like C programs.

The language is `shibalang`. Source files end in `.shiba`. The compiler and package manager is `shibac`. The manifest is `shiba.toml` and the lockfile is `shiba.lock`.

### 1.1 Goals

| Goal | Target |
|---|---|
| Platforms | Linux and macOS on x86_64 and aarch64; Windows on x86_64; wasm32-wasip1 (§11.5) |
| Output | native static or dynamic binary, static library, C-ABI shared library, wasm module |
| Debug build of 100k-line project, incremental, one function edited | < 200 ms (§11.6) |
| Release build, incremental, one function edited | never slower than a clean release build (§11.6.3) |
| Debug build, clean, 100k lines | < 5 s on 8 cores |
| Release performance | within 10% of equivalent C/Rust |
| Interop | call and be called by C, C++, Rust, Python, Zig, Go without hand-written glue in the common case |

### 1.2 Non-goals

- Short code for its own sake, or type inference beyond local scope. Operators are overloaded only through the `std::ops` traits (§5.2).
- Accepting every Rust program. `shibac import` rewrites Rust code into valid shiba, so the compiler need not accept a Rust form that has a mechanical rewrite. Memory safety is not relaxed.
- Macros or user-defined syntax. The grammar is closed.
- Backwards compatibility before 1.0.

## 2. Lexical Structure

Source is UTF-8. Identifiers are ASCII only.

```
ident      = [a-z_][a-z0-9_]*          // values, functions, modules, fields
TypeIdent  = [A-Z][A-Za-z0-9]*         // types, traits, enum variants
CONST_ID   = [A-Z][A-Z0-9_]*           // constants and statics
lifetime   = ' ident
```

A single capital letter (`A`) matches both `TypeIdent` and `CONST_ID`, and any `CONST_ID` (`RGB`) may name a type. It is a constant name after `const`/`static` and in a `const` generic, and a type name in every other declaration (`struct`, `enum`, variant, `trait`, `type`, generic parameter, `where`). In an expression or pattern, a name that resolves to a constant is that constant.

Case is enforced by the compiler, not by convention. `fooBar` as a value name is error `E0001`.

A comment is `//` to the end of the line. There are no block comments. A doc comment is `///` before an item, in Markdown.

Literals:

```
integer   = decimal | 0x hex | 0b binary | 0o octal, with optional _ separators and mandatory-if-ambiguous type suffix (i32, u8, f64 ...)
float     = digits . digits [e exponent] [suffix]
string    = "..." with escapes \n \r \t \\ \" \0 \x7f \u{1F600}; \xNN stops at \x7f (E0003 above); may span lines, as in Rust
raw       = r"..." | r#"..."# (no escapes)
byte str  = b"..." where \xNN is the one byte NN, \x00 to \xff
byte      = b'a' | b'\n' | b'\xff': a u8, one ASCII character or one escape
char      = 'a' | '\n' | '\u{41}'
bool      = true | false
```

Two idioms (`W0008`):

- `byte_literal`: a `u8` compared (`==`, `<`, …) or matched (`match` arms and ranges) with a plain decimal integer in printable ASCII (`32..=126`). `b == 46` is `b == b'.'`. A `0x2e`, a `u32`, a number outside that set and a range with such a bound stay.
- `forward_fn`: a closure that captures nothing and only calls a non-generic `fn` with its own parameters, in order and of the callee's types. `fn(c: &Ctx) -> R { handle(c) }` is `handle`.

An untyped integer literal defaults to `i64`; an untyped float literal to `f64`. A literal is never narrowed implicitly: `let x: u8 = 300` is error `E0101`.

Keywords (reserved, complete list):

```
as      break   const   continue  else    enum    extern  false
fn      for     if      impl      import  in      let     loop
match   mut     pub     return    self    Self    static  struct
trait   true    type    unsafe    use     where   while
```

A line ends at `\n` or `\r\n`; a lone `\r` anywhere, comments and literals included, is error `E0008`.

A statement ends at the end of its line. Canonical source has no semicolon (§2.1).

- A line that ends with an operator, comma or opening bracket continues on the next.
- Only `.`, `&&` and `||` may lead a continuation line. A line led by another binary operator is `E0010`. After a block-like statement (`if`, `match`, a loop, `{ … }`) a line led by `&&` or `||` is a new expression.
- A line led by `-`, `*`, `&` or `!` is a new prefix expression. As a statement whose value is unused (`let x = a` newline `- 2`) it is `W0009`.
- `E0313` marks a line that Rust would read as a continuation. End the line above with the operator, or parenthesise the new line. Blank and comment lines between the two do not count. The cases:
  - a block's last expression, led by `-`, `*`, `&` or a one-element `[e]`, below a value (not `()` or `!`), a `return` or `break`, or a `let p = v` (no `else`) whose names it does not use (`_x` is exempt);
  - an earlier line of only `[e]`, below an expression, an assignment or a `let p = v` that is not block-like.
- An assignment (`*p += 1`) and a last line below a block-like statement are fine. Below a `;` each line is a new expression, and `fmt` writes `(-b)`.

### 2.1 Accepted Rust spellings

The compiler also accepts the spellings below, most of them Rust's. Each means its canonical form and records `W0006`, whose `spelling` names the rule.

- `build`, `check`, `run`, `test`, the daemon and the LSP accept them silently and never change the source. `--canonical` reports them.
- A run without `--json` ends with one `note:` line: the total, the file count and the first location (`--json`: `data.spelling_files`).
- `shibac fix` rewrites them all. `shibac fmt` rewrites all but `bit_operator` and a bare `return`. `--strict` rejects them (`E0901`).

The `W0008` idioms whose rewrite keeps behaviour are treated the same way (§11.3).

| Accepted spelling | Canonical form |
|---|---|
| `stmt;` | `stmt` |
| `println!(…)` `print!(…)` `eprintln!(…)` `eprint!(…)` `format!(…)` `assert_eq!(…)` `assert_ne!(…)` `todo!()` `unreachable!()` `dbg!(e)` `include_bytes!(…)` `include_str!(…)` `env!("N")` `option_env!("N")` | the same call without `!` |
| `println!()`, `eprintln!()` | `println("")`, `eprintln("")`; `print!()` is an error, as in Rust |
| `fn f(ref x: T)`, `\|ref x\| e` | `fn f(x: T)` with `let ref x = x` first in the body |
| `}` newline `else` | `} else` |
| `unimplemented!()` | `todo()` |
| `write!(w, "fmt {}", x)`, `writeln!(w, …)` | `w.write_fmt(&format("fmt {x}"))` (an `io::Write` or a `fmt::Write`; `writeln!` ends the template with `\n`); onto the function's own `&mut Formatter` parameter, `f.write_str(&format("fmt {x}"))` |
| `fn fmt(&self, f: &mut Formatter) -> fmt::Result`, with `?` and `Ok(())` in its body | `fn fmt(&self, f: &mut Formatter)`: the `?` dropped, `Ok(())` dropped (`return Ok(())` is `return`) |
| `panic!("text")`, `panic!("fmt {}", x)`; `todo!`, `unreachable!`, `unimplemented!` with a message | `panic("text")`, `panic(&format("fmt {x}"))` |
| `assert!(c)`, `assert!(c, "fmt {}", x)` | `assert(c)`, `assert(c, &format("fmt {x}"))`; one argument names its own condition, and the panic text is `assertion failed: <text of c>` |
| `vec![]` | `Vec::new()` |
| `Vec::from([a, b, c])`, `Vec::from(&[1, 2, 3])` (every element a literal) | `vec![a, b, c]` |
| `Vec::from_elem(x, n)` | `vec![x; n]` |
| `json!{"k": e}` | `json!({"k": e})`, a `json::Value`: string-literal keys (else `E0013`), members in written order |
| `cfg!(target_os = "macos")` (also `target_arch`, `target_family`, `unix`, `windows`, and `any`/`all`/`not` of them) | `(std::env::consts::OS == "macos")` |
| `matches!(e, P)`, `matches!(e, P if c)` | `(match e { P => { true } _ => { false } })` |
| `env!("N")`, `option_env!("N")` (also `env("N")`) | the variable's value when compiling, as a literal (`option_env`: `Some(..)`/`None`, which needs a type where `unwrap_or` does not give one); unset is `E0750`; the value is a build input, so a changed one rebuilds (and rules out the no-change fast path and replay) |
| `println("{} {:.2}", name, x)` (a plain name passed to a hole) | `println("{name} {x:.2}")`; other arguments stay |
| `println(r"{x}")`, `assert_eq(a, b, &why)` | canonical (a raw template interpolates) |
| `f(s.as_str())` where `f` takes `&str` and `s` is a `String` | canonical: no run-time cost |
| `debug_assert!(…)`, `debug_assert_eq!(…)`, `debug_assert_ne!(…)`, `concat!(…)`, `stringify!(…)` | `shibac explain W0006` gives each rewrite |
| any other `name!(…)` | error `E0013` |
| `fn f<T: Ord>(…)` | `fn f<T>(…) where T: Ord` |
| `return x` ending a function or closure body, or a branch of the `if`/`match` that ends it; a bare `return` ending a body that returns `()` | `x`; the bare `return` is dropped |
| `,` between fields, variants or match arms | a newline (kept before `&&`) |
| `Rc::new(…)` or `stdin()` with no `use` | the name, plus its `use std::<module>::<name>` |
| `\|x\| e`, `\|x: T\| -> R { … }`, `move \|x\| e` | `fn(x) { e }`, `fn(x: T) -> R { … }`, `move fn(x) { e }` |
| `use a::b::{self, C}` | `use a::b` and `use a::b::C`, one per line |
| `fn((a, b)) { … }`, `\|(a, b)\| e` | `fn(item) {`, then `let (a, b) = item` on the body's first line |
| `a + b`, `a < b` on a `&` to a primitive | `*a + *b`: the operator reads through the reference |
| `t.f(6)` where `f` is a field of `fn` type and no method `f` applies (Rust rejects it) | `(t.f)(6)` |
| `-x`, `!x` on a `&` to a primitive | `-*x`, `!*x` |
| `m.lock().unwrap()`, `.lock().expect(..)`, and the same after `RwLock::read`/`write` | `m.lock()`: a lock gives its guard, not a `Result` |
| `n.fetch_add(1, Ordering::SeqCst)`: a trailing `std::sync::atomic::Ordering` argument of an atomic's method | `n.fetch_add(1)`: every operation is `SeqCst` |
| `io::Result<T>` | `Result<T, io::Error>` |
| `v.skip(1)`: an iterator method on a `Vec` by value (`env::args().skip(1)`) | `v.into_iter().skip(1)` |
| `Option::Some(x)` `Option::None` `Result::Ok(x)` `Result::Err(e)` | `Some(x)` `None` `Ok(x)` `Err(e)`, when the bare name is the prelude's |
| a block's `{` on the line after its `fn`/`if`/`else`/`while`/`for`/`loop`/`match`/`impl`/`trait`/`struct`/`enum` header | `{` at the end of the header's line |
| a line starting with `.`, `&&` or `||` | the operator at the end of the previous line |
| `"a \` newline `   b"` | `"a b"` (the line break and the next line's leading whitespace dropped) |
| `impl Trait + '_`, `impl Trait + 'a` (also `impl 'a + Trait`) | `impl Trait`: it captures the lifetimes its value borrows. `+ 'static` stays: it is the bound `Static` |
| `pub(crate)`, `pub(super)` | `pub(package)` |
| `crate::a::b`, `self::b`, `super::b` in a `use`, a type or an expression | the absolute path: `pkg::a::b` |
| `mod name;` | nothing: a file is a module already |
| `&Path`, `&OsStr` as a type | `Path`, `OsStr`: the borrowed views are `Copy` structs; a `&PathBuf` or `&OsString` argument coerces to one |

