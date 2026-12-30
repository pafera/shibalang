## 5. Expressions and Statements

### 5.1 Variables

```
let x: i32 = 5
let mut y: i32 = 0
let z = compute()        // type inferred from initializer only
```

A `let` may leave out its initializer. `let x: i32`, or `let x` whose type a later assignment decides, is initialized by that assignment, and so is a destructuring `let` (`let (c, d): (A, B)`). A read on a path that never assigned it is `E0807` (`is used before it is initialized`, or `may be used before it is initialized on some paths`). A binding that is not `mut` takes one assignment (`E0808`).

An assignment's left side is a place or, as in Rust, a destructuring pattern of places: a tuple, array, struct or tuple struct, where `_` assigns nothing and `..` stands for the rest (`(a, b) = (b, a)`, `[x, .., y] = v`, `S { f: x, .. } = s`). It means `{ let P = e; a = t0; b = t1 }`, with a fresh binding in `P` for each place, so moves, drops and borrows are those of the `let` and the assignments. `P` has no default binding modes. A leaf that is not a place is `E0712`, and `_` or a bare `..` anywhere else is `E0010`.

A second `let` of a name in one scope shadows the first from that point on, as in Rust.

Inside a function body, `_` leaves a part of a type to inference: `let v: Vec<_> = it.collect()`, `it.collect::<Vec<_>>()`, `x as _`. A `_` in a signature, field or other item is an error.

```
const XS: [i64; 3] = [1, 2, 3]
const SECOND: i64 = XS[1] * 10
static mut COUNTS: [u32; 4] = [0; 4]
```

A `const`/`static` initializer is built from literals, other constants and:

- `-`, `!`, `+ - * / %`, `&&` and `||`;
- array (`[a, b]`, `[x; N]`), tuple, struct and enum-variant literals, and `..BASE`;
- `&[..]` as a `&'static [T]`, and `&V` as a `&'static dyn Trait` (`V` is a literal, a non-generic struct or enum value or a `const`);
- non-generic functions, and closures that capture nothing, as `fn` pointers (`LazyLock::new(|| ..)`);
- fields of constants (`A.x`, `P.0`), and a constant array indexed by a constant;
- `include_bytes`/`include_str` and `const fn` calls (§5.9).

Anything else is `E0729`, and so are overflow, division by zero, an index out of bounds and a panic.

- A `const` that is an aggregate, `&[T]` or `&dyn Trait` is one read-only object, read in place. Others are copied at each use.
- A `const` with interior mutability is copied at each use, even when borrowed (`W0010`: share a `static`).
- A `static` holds any `Sync` type (else `E0747`). One with interior mutability is writable; others are read-only.
- A constant array is not a pattern. A constant tuple, struct or enum of scalars and `&str` is.

### 5.2 Operators

Operators bind in the order of this table, tightest first. Three mixtures require parentheses: `&&` with `||`, one bitwise operator with a different one, and a bitwise operator with a comparison. Without them the chain is `E0310`, and the fix adds them. Other mixtures, such as `a > 4 && b`, need none.

| Level | Operators | Associativity |
|---|---|---|
| 1 unary | `-` `!` `&` `&mut` `*` | prefix |
| 2 arithmetic | `* / %` then `+ -` | left, standard |
| 3 bitwise | `&` `^` `\|` then `<<` `>>` | left |
| 4 comparison | `== != < > <= >=` | non-associative |
| 5 logical | `&&` then `\|\|` | left |

So `a & b == c` is `E0310` (write `(a & b) == c`), and so is `a & b | c`.

- `& | ^` apply to integers and `bool`. `<< >>` apply to integers. A shift count may have any integer type, and is converted to the operand's.
- A shift count at or past the operand's width panics in the `shl`/`shr` methods. Through the operator it gives an unspecified value.
- Compound assignment: `+= -= *= /= %= &= |= ^= <<= >>=`. `x = x op y` is `W0008` `assign_op` (`x op= y`) where both mean the same.

On other types an operator or compound assignment calls its `std::ops` trait, as in Rust (`Add` … `Shr`, `Neg`, `Not`, `AddAssign` … `ShrAssign`). Primitives meet these bounds too (`T: Add<Output = T>`), with the same panics. The method call `1.add(2)` does not exist.

The impl decides the right operand's type, so a type may have several (`Mul<f64>` and `Mul<V>` for `V`). A literal that fits several impls takes its default type. With `T: Add` alone, `a + b` is a `T::Output`, not a `T`.

The methods `bit_and`, `bit_or`, `bit_xor`, `bit_not`, `shl` and `shr` are deprecated spellings of the operators: each is `W0006`, and `shibac fix` rewrites it.

Integer overflow panics in debug and release. Use `wrapping_add`, `checked_add` or `saturating_add` for another result. `[profile.<name>] overflow-checks = false` (§12.2) makes `+ - *` and unary `-` wrap in a whole profile. Division and remainder are always checked.
### 5.3 Control flow

```
if cond { } else if cond { } else { }
while cond { }
loop { }
for item in iterable { }
for i in 0..n { }           // a range of any integer type iterates
for i in 0..=n { }          // RangeInclusive: includes n
for i in (0..=n).rev() { }  // n down to 0
for i in 1.. { }            // RangeFrom: unbounded, overflow panics
break  continue  return expr
```

Range ends infer like literals: `let r = 1..3; &v[r]` gives `usize`. Ends that nothing fixes are `i64`.

`W0008` rewrites some loops. `for i in 0..v.len()` that only reads `v[i]` is `for x in &v`, or `v.iter().enumerate()` if `i` is used otherwise; both compile to the same counted loop. An index `while` loop that removes where a test holds is `v.retain(…)` (`retain`). One that `break`s at the first hit is `v.iter().position(…)` or `.any(…)` (`position`).

`if`, `match` and blocks are expressions. A block's value is its final expression, on its own line without `return`. A function or closure body is a block, so its final expression is the function's value, as in Rust. `return` leaves early; one that ends the body is a `W0006` spelling (§2.1). A function with no return type that ends with a value other than a call is `E0320`.

`if let P = e { A } else { B }`, `while let P = e { A }` and `let P = e else { D }` are as in Rust. Each means its `match`, so §5.4's rules for exhaustiveness, binding by reference and drop order apply, except that a `let … else` keeps what `e` borrows (§4.4).

- `else if let` chains. A condition may join `let`s and `bool`s with `&&`, as in Rust 2024. A binding is in scope in the later parts and the body, not in the `else`. Temporaries drop before the `else`, and at the end of each `&&` or `||` operand and `format`.
- A `let` under `||`, `!` or parentheses is `E0331`.
- `D` must have type `!` (`return`, `break`, `continue`, `panic`, …); one that completes is `E0710`.
- `let … else` is canonical for any `match` whose other arm leaves (§5.4).

A block's value is unused when its expected type is `()`: a loop body, an `if` with no `else`, or the body of a function that returns `()`. Such a block may end in a call of any type, and the value is dropped at the end of the block.

- A call that ends a *function* body whose return type is `()` is `W0007`, except a std method's `Option` or `bool` (`map.insert(k, v)`). With `#[must_use]` it is `W0004` instead. Write `let _ =` when you mean to drop the value.
- An unused `if`/`match` (a statement, or the end of a loop body) is `()`, and its branches need not agree. The branches of a used one must (`E0710`).

Labels: `'outer: loop { break 'outer }`.

### 5.4 Match

```
fn area(shape: &Shape) -> f64 {
    match shape {
        Shape::Circle(r) => 3.14159 * *r * *r
        Shape::Rect { w: w, h: h } => *w * *h
        Shape::Empty => 0.0
    }
}
```

- A `match` must be exhaustive; otherwise it is `E0330`, whose fix lists the missing arms.
- An arm's body is a block `{ … }` or an expression. `P => e` and `P => { e }` are both canonical, and `shibac fmt` keeps the one that was written.
- Patterns:
  - literals (numbers may be negative: `-1`, `-2.5`), and ranges `0..=9` (`-5..=-1`; a bound may name a constant: `i32::MIN..=-1`, `0..LIMIT`). One bound may be left out: `1..`, `..=9`, `..LIMIT`;
  - tuples, structs and enums, with one `..` in a tuple or tuple-struct pattern for the fields between (`(a, .., z)`, `P(x, ..)`; `(..)` is `_`);
  - slices `[first, .., last]`. `rest @ ..` binds the skipped elements: `[T; N-k]` from a `[T; N]`, `&[T; N-k]` from a `&[T; N]`, `&[T]` from a `&[T]`. `..` needs an array of known length. Elements move out of an array by value;
  - bindings `x @ pat`, and `ref x`/`ref mut x`, which borrow and never move;
  - wildcards `_`;
  - or-patterns `A | B`. An alternative may continue on the next line, before or after its `|`, and an arm may begin with `|`; the formatter joins them;
  - guards `if cond`.
- The alternatives of an or-pattern bind the same names, modes and types (`E0335`). An arm binds from the one that matched, and a guard that fails tries the next alternative, as in Rust (`if let P = e && cond` does not).
- A guard sees the bindings as shared, and borrows what its patterns test. Assigning or `&mut`-borrowing the scrutinee in it, or changing a binding (`ref mut` too), is an error.
- A `match` with one pattern and a fallback is written `if let`, `let … else` or `while let` (§5.3); the longer `match` is `W0008` with the rewrite. When the fallback leaves, `let … else` comes first and the arm follows: `let x = match e { Some(v) => v.len(), None => return }` is `let Some(v) = e else { return }` then `let x = v.len()`, and nested ones become one each. This applies if what the arm binds shadows nothing used later and no drop visibly moves. A body's last `return e` is `e` (§2.1), not a leave.
- A guard's `if` and `=>` may start a line.
- A `match` on a `bool` without guards is `if`/`else` (`W0008` `bool_match`).
- A string literal pattern matches a `String` by its text without moving it, unlike in Rust. This also works behind references and nested (`Some("a")`). `_` is needed, as for `&str`. `match s.as_str()` with only literal or `_` arms is `match s` (`W0008` `match_as_str`).
- `&p` matches a `&T` and `&mut p` a `&mut T`. Any other pattern matches what a reference holds and binds by reference: above, `r` is `&f64`. Arithmetic on it is written `*r` (§2.1 accepts it without the `*`).

### 5.5 Functions

```
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}
```

Parameter and return types are always written; `-> ()` may be left out.

- A method's first parameter is `self`, `&self` or `&mut self`, or a smart pointer: `self: Arc<Self>`, `self: &Arc<Self>`, `self: Box<Self>`, `self: Rc<Self>`. An associated function has no self and is called `Type::name()`.
- The body may assign to a parameter written `mut name: T`, not to a plain one. An unused parameter may be named `_` or `_name`.
- The constructor of a tuple struct or tuple variant is a value of type `fn(F..) -> Self`, so `E::Parse` goes where a `fn` pointer does (`r.map_err(E::Parse)`, `let g: fn(i32) -> W = W`). A unit variant is the value, not a function.
- A `dyn Fn` behind `Arc`, `Rc` or `Box` is called through the pointer (`f(1)` with `f: Arc<dyn Fn(i32) -> i32>`), which stays usable.

There are no default arguments, variadics, overloading or named arguments. Use a struct for optional parameters.

### 5.6 Closures

```
let f = fn(x: i32) -> i32 { x * 2 }
let g = move fn(x: i32) -> i32 { x + captured }
```

Closures use `fn` syntax: `fn(x: i32) -> i32 { x + 1 }`. A parameter is a name or `_`, not a pattern.

- **Types** may be left out (`fn(x) { x + 1 }`). A parameter then takes the type the expected signature gives: an `fn` pointer, a `dyn Fn`, or the `Fn*` bound of the parameter the closure is passed as. It is `E0722` when nothing gives one. An annotation that repeats a type the expected signature fixes is `W0008` `closure_annotation`.
- **Passing.** A value whose type is a parameter bounded by an `Fn*` trait, or an `impl Fn*`, goes wherever a closure does (`it.map(f)`, `v.sort_by(f)`). As in Rust, `Box<dyn Fn*>` meets the bounds its `dyn` does, `&F` every `Fn*` bound when `F: Fn`, and `&mut F` `FnMut`/`FnOnce` when `F: FnMut`.
- **Kind.** A closure that moves a captured value out is `FnOnce`, one that assigns to one is `FnMut`, and any other is `Fn`. As in Rust, an assigning one is `FnOnce` where only that is asked for.
- **Captures.** As in Rust 2021, a closure captures the places it uses (`d.0`, `a.b.c`), not whole variables, each by value, `&mut` or `&`, the least its uses need. `move` captures all by value. So `move fn() { d.0 }` takes only `d.0`, and `d` drops at its own scope end. A captured place that is destructured is taken whole; by value, with a left-out part that has a user `Drop`, that is `E0753`.
- **As a parameter type** a closure is `impl Fn(i32) -> i32` (an unnamed type parameter, the same as `F` with `where F: Fn(i32) -> i32`) or `Box<dyn Fn(i32) -> i32>`.
- **As a return type.** A function with a body, outside a trait, may return `impl Trait` (`fn adder(n: i32) -> impl Fn(i32) -> i32`, `fn evens(v: &Vec<i32>) -> impl Iterator<Item = &i32>`), also as parts of its return type (`Option<(Guard, impl Fn() -> bool)>`), but not inside a `fn` type, `dyn`, `<T as Trait>::Item` or another `impl Trait` (`E0701`). The body gives each one type, lifetimes included (a second is `E0710`), which must meet the bounds (`E0744`), and a caller sees only the bounds: two are never the same type. The value may hold any borrow an argument lends, and results of calls that lent different lifetimes do not mix where types must be equal (`E0805`). A closure returned this way captures with `move fn`, since a borrow of a local or of a by-value parameter cannot leave the function (`E0805`).

### 5.7 Error handling

```
fn read(path: &str) -> Result<String, Error> {
    let bytes = fs::read(path)?
    let s = String::from_utf8(bytes)?
    Ok(s)
}
```

- `?` propagates `Result` and `Option`. Errors convert through `impl From<E1> for E2`. An error that already has the function's type is returned as it is, also when a closure leaves it unannotated (`r.map_err(fn(why) { refuse(c, &why.message) })?`).
- When the function returns neither, `?` uses `std::ops::FromResidual<E>`: `R::from_residual(error)` builds the function's value. So a framework's response type can end a chain of fallible calls.
- `r.or_code("invalid-request")?` (`Result::or_code`) moves the error into a `std::ops::Coded<E> { code, error }`, so a framework type implements `FromResidual<Coded<E>>`.
- A `match` that returns `Err(f(e))` for the error `e` it got is `.map_err(fn(e) { f(e) })?`. A default arm is `.unwrap_or(…)` or `.unwrap_or_else(fn() { … })` (`W0008`).
- `Error` in the prelude is `Box<dyn std::error::Error + Send + Sync>`.
- `?` boxes an error into `Error`, and `main` may return `Result<T, E>`, as in Rust.
- A panic prints a JSON record to stderr, or runs the `std::panic::set_hook` hook, and unwinds its thread.
  - A spawned thread unwinds under either profile. Its frames' values drop once, in Rust's order. Its locks are released and poisoned, and its `Sender`s disconnect. `join` returns `Err(Panic)` (code and message), and the process runs on. A `net::Server` worker closes the connection whose handler panicked.
  - `std::panic::catch_unwind` catches only under `[profile.<name>] panic = "unwind"`. Under the default `abort` it just calls the closure.
  - A panic that leaves `main` ends the program with exit code 101, and drops first only under `unwind`. It aborts (exit 134) if the profile says `panic = "abort"`, in a library loaded by another language, and on `wasm32-wasip1`. A failed allocation is a panic too.
  - A panic in a drop that the unwind runs, `set_hook` in a panicking thread, or a panic that leaves a user `extern "c"` function aborts. Without `unwind`, the last ends the main thread like any panic.
  - A partly moved value drops what it still holds, an enum's remaining payload included, on the normal path and on a panic's.
  - Unwinding costs nothing until a panic.

### 5.8 Method and field access

`a.b` is a field, `a.b()` a method call, `a.0` a tuple field and `a[i]` an element.

- An index is checked: one out of bounds panics `P0001` with `index 5 out of range for length 3`. A slice range reports `range 1..9 out of range for length 3`, or `slice index starts at 4 but ends at 2`.
- A range slices. `&v[a..b]` (or `a..`, `..b`, `a..=b`, `..=b`, `..`) on `[T]`, an array, `Vec`, `str` or `String` is a place of the unsized type `[T]` or `str`, to borrow or call on (`&mut v[1..]`, `s[1..].len()`). `a > b` or an end past the length panics `P0001`. A `str` end off a character boundary panics `P0006`.
- These are the only implicit references: auto-ref on a method call (`x.len()` where `len` takes `&self`), comparison operands (`a == b` is `a.eq(&b)`, so neither moves), binding by reference in `match` (§5.4) and the `&mut` reborrow below.
- An auto-ref `&mut` receiver is two-phase, as in Rust. Until the call it only reserves the place, so the arguments may read it (`v.push(v.len())`, `v.push(*first)` with `first = &v[0]`). At the call it conflicts with a borrow passed to the call or used after it (`s.add(&s.v[0])` is `E0802`).

A method call or named-field access looks through references, `Box` and user `Deref` impls in any chain (autoderef, §3.6), and stops at the first type that has it, with auto-ref at each step. `arc.lock()` is `Mutex::lock(Deref::deref(&arc))`. There is one exception: `Box`'s own `get`, which Rust's `Box` lacks, gives way to a `get` of the boxed value that takes the call's arguments (`b.get(k)` on `Box<dyn Store>`).

A method of a trait needs no `use`. A call looks in two rounds, each over all steps:

1. What Rust would find: inherent methods, those that the bounds of a type parameter or a `dyn` give, and those of the traits in scope. A trait is in scope if the module or a block around declares or imports it, or if it is in Rust's prelude. As in Rust, an inherent method, or one of a type parameter's bounds or a `dyn`, wins at the same step. Other bounds (`where Vec<T>: A`, `T::Item: A`, `impl A`) give their methods only with `A` in scope.
2. Only if that finds nothing: the other traits that the package can name. These are its own, `std`'s, and the public ones of the dependencies in its manifest, with those that they re-export. A trait of a dependency's dependency is not among them. Some of `std`'s, as `Borrow`, always need a `use`.

So a trait that is not in scope never takes a call from what Rust would call, and a dependency's trait never changes a call inside `std` or inside a package that does not depend on it. A generic body is looked up where it is written, not where it is used. `T::f()` and `T::N` through a type see the same traits.

Two traits' methods at one step are `E0714` (rustc's `E0034`), whatever the arguments are. Write `Trait::f(&x)`; the message has the call, if it is sure to be right.

- A `&mut self` method or a written field goes through `DerefMut::deref_mut` at every user step. A step with only `Deref` is `E0809`.
- `*x` on a `Deref` type is `*Deref::deref(&x)`, or `*DerefMut::deref_mut(&mut x)` where the place is written or `&mut`-borrowed.
- A reference coerces through derefs where a `&U` or `&mut U` is expected: `&String`, `&Box<String>` and `&Rc<String>` are passed as `&str`, and `&Vec<i32>` as `&[i32]`. The walk is builtin derefs (a reference, `Box`) and user `Deref` impls, up to eight steps. A `&mut T` needs `DerefMut` at every user step. A `&mut T` may be used where `&U` is expected, but never a `&T` where `&mut U` is.
- These coercions, and `Box<T>` to `Box<dyn Trait>`, apply wherever a type is expected: an argument, a typed `let`, an assignment, a `return` or block tail, a struct field, an array element. The value may take any form (`let r = &s` then `takes(r)`).
- A std lock guard is used as `*g`, `g.f` and `g.m()`, not `g.value()` (`W0008` `guard_deref`).
- A copy of a `String` that a call returned is redundant: `f().to_string()`, `.into_owned()`, `.to_owned()` and `.clone()` are `f()` (`W0008` `owned_copy`).

Implicit reborrow: a place (variable, field, index, `*x`) of type `&mut T`, at one of these sites whose expected type is already known to be `&mut U`, is reborrowed as `&mut *place`, not moved. The place is unusable until the reborrow's last use, then usable again. So with `s: &mut String`, `push_a(s)` twice compiles. Where the expected type is a generic `T` (`id(s)` with `fn id<T>(x: T) -> T`) or unknown (`let t = s`), the `&mut` moves, as in Rust; write `&mut *s` to keep `s`. The expected type flows into the fields of a variant or struct constructor, a tuple's items, an array literal's elements and a generic call's result, so `return Some(Box::new(Circle { r: 2 }))` coerces in a function that returns `Option<Box<dyn Shape>>`.

A string literal where a `String` is expected (an argument, a typed `let`, a field, a `return`, a body's final expression) is that `String`. Writing `String::from("…")` there is `W0008`. Only a literal coerces: any other `&str` needs `.to_string()` or `String::from(s)`, both canonical (`W0008` rewrites `String::from(s.as_str())` to `s.clone()`). `String + &str` and `String + &String` take the left `String` and give it back longer. `+=` with a `&str` or `&String` on a `String` appends (`push_str`).

### 5.9 `const fn`

`const fn` (also in `impl`) is an ordinary function that a constant may call. The compiler interprets its body, up to 10⁷ steps. The body uses parameters, `let`, assignment, arithmetic, comparison, `if`, `match`, `loop`, `while`, `for` over `a..b`, `return`, literals, fields, indexing, `&mut` of a local and `const fn` calls. Anything else (allocation, trait or `dyn` calls, overloaded operators, raw pointers, FFI, statics, closures, `?`) is `E0752`. In std, the integer bit, shift, wrapping, `pow`, `min`/`max`, `count_ones`, `*_zeros`, rotate and byte-order methods and `Duration`'s constructors are `const fn`.

