## 3. Types

### 3.1 Primitives

```
i8 i16 i32 i64 i128 isize
u8 u16 u32 u64 u128 usize
f32 f64
bool char
()            // unit
!             // never
```

No implicit numeric conversion. Use `T::from(x)` or `x.into()` for a conversion that cannot lose value, and `as` for one that can.

- `usize` and `isize` are 32 or 64 bits (§1.1). So `From` also holds, where Rust withholds it, for `usize` → `u64`/`u128`/`i128`, `u32`/`u16`/`u8` → `usize`, `isize` → `i64`/`i128` and `i32`/`i16`/`i8` → `isize`.
- `E0710`'s fix between integers is `.into()` where `From` exists, else `T::try_from(x)?` or `.unwrap()`.
- `T::try_from(x)` (or `x.try_into()`) between integers is `Err(TryFromIntError)` when `x` does not fit.
- An `as` that can lose value (narrower on some target, or of the other sign) is `W0008` `as_truncating`, unless the operand provably fits. These fit:
  - a literal or constant (`i64::MAX` too), `x & M`, `x % N`, `x >> K`, a std `len()`, std `min`/`max`, and `+ - * / << | ^` and casts of bounded values;
  - a local that is never assigned and is bounded by its `let` value, by `for i in a..b`, or by a dominating `local <op> constant`: `if` comparisons joined by `&&` in the then-branch, their negation in the `else`, the negated `||` after an `if` whose block is `!`, a `while` condition in its body.
- `shibac fix --likely as_truncating` rewrites such an `as`: in a `Result` fn to `T::try_from(x)?`, with an `impl From<TryFromIntError>` added to a local error that lacks it, else to `T::saturating_from(x)`. Plain `shibac fix` leaves it, since the code may mean the value `as` gives.

`T::saturating_from(x)` (shiba only; `x` is an integer or `f64`) clamps instead of failing: `T::MIN` below the range, `T::MAX` above. `f64::from_int(n)` takes any integer.

### 3.2 Compound

```
[T; N]        // fixed array
[T]           // slice (unsized, used behind & or Box)
&T  &mut T    // shared / exclusive reference
*const T  *mut T   // raw pointer (unsafe to deref)
(A, B, C)     // tuple
fn(A, B) -> R // function pointer
str           // UTF-8 string slice (unsized)
```

### 3.3 Standard library core types (always in scope)

```
String  Vec<T>  Map<K, V>  Set<T>  Box<T>  Rc<T>  Arc<T>
Option<T>  Result<T, E>  Error
```

`Error` is `Box<dyn std::error::Error + Send + Sync>` (§5.7). The variants `Some`, `None`, `Ok` and `Err` are in scope unqualified. Every other variant is written through its enum (§3.5).

`Box::leak(b)` returns the boxed value as `&'static mut T` and never frees it.

`Map` and `Set` are hash tables that iterate in insertion order. `BTreeMap` is in `std::collections`, not in the prelude.

### 3.4 Structs

```
struct Point {
    x: f64
    y: f64
}

struct Pair<T> {
    first: T
    second: T
}

struct Meters(f64)        // newtype; more fields are allowed
struct Unit               // zero-size
```

Fields are private to the module unless marked `pub` (a tuple field too: `struct Reverse<T>(pub T)`). Field-init shorthand is canonical, in expressions and patterns: `Point { x, y }`; `shibac fmt` writes `x: x` as `x`. Fields have no default values; use `impl Default`.

### 3.5 Enums

```
enum Shape {
    Circle(f64)
    Rect {
        w: f64
        h: f64
    }
    Empty
}
```

Enums are tagged unions. `#[repr(c)]` or `#[repr(u8)]` controls layout. Variants are accessed as `Shape::Circle(1.0)` or, after `use Shape::*`, as `Circle(1.0)`.

A variant may write its discriminant, a constant expression; else it is one more than the last, from 0:

```
enum E {
    A = 1
    B
    C = -4
}
```

Its type is `isize`, or the `repr` integer. The enum stores it, and `derive(PartialOrd, Ord, Hash)` read it. `E::B as i64` (or `self as u8`) reads it, and moves an enum that is not `Copy`. An enum with data or a `Drop` impl has no such cast (`E0718`). Discriminants that are equal or overflow are `E0738`, and so is a written one beside a non-unit variant without an integer `repr`.

### 3.6 Traits

```
trait Area {
    fn area(&self) -> f64
    fn describe(&self) -> String {
        format("area={}", self.area())
    }
}

impl Area for Shape {
    fn area(&self) -> f64 { ... }
}
```

- Trait objects: `&dyn Area`, `Box<dyn Area>`, `Box<dyn Iterator<Item = u32>>`. A `dyn` binds the associated types its methods name. Where `trait Table` says `type Key: Copy`, `dyn Table<Key = String>` is not a `Table`. No impl gives a `dyn` a trait it has by itself (`E0119`). A trait with a supertrait that has an associated type at two arguments (`Index<usize> + Index<Range>`) cannot be a `dyn` (`E0743`). A provided method that is generic or takes `self` by value is not in the vtable.
- Associated types, generic ones included, and constants are allowed.
  - A bound on one (`type Item: Display`) is checked at each impl (`E0744`), and holds for `T::Item` in a body bounded by `T: Trait`. A bound's bindings hold too (`Iterator<Item = u32>`).
  - A trait's const read through a type (`T::N`, `Self::N`, `A::N`) is the impl's value, or the trait's default when the impl leaves it out. It must have the trait's type (`E0742`). Read through a type parameter or `Self`, it must be a number, `bool`, `char` or `&str` (else `E0710`).
- Qualified paths name the trait, as in Rust. `<T as Trait>::Name` is a type (in a signature, a body or a `where` clause's left side). `<T as Trait>::f(x)` and `<T as Trait>::N` are the trait's item with `Self = T`, `<T as Tr<A>>` gives its arguments, and `<Vec<i32>>::new()` is `Vec::<i32>::new()`.
- A trait method may return `impl Trait`, as in Rust, with or without type parameters or a default body. Each impl's return type must meet its bounds (`E0744`), and a generic caller sees only the bounds. No vtable holds the method: one without a body makes a `dyn` of the trait `E0743`, and one with a default body can be called on sized types only.
- Coherence: Rust's orphan rule. An `impl` is in the package of the trait or of the type.
- No trait specialization. No negative impls.
- Autoderef: `a.b()`, `a.b` and `a.0` try the receiver's type, then each type it derefs to through any chain of `&`, `&mut`, `Box` and user `Deref` (at most eight steps). The first that has the method or field is used (§5.8): `n.value` with `n: &Box<Node>` is `(**n).value`.

Derivable traits: `Debug Clone Copy PartialEq Eq PartialOrd Ord Hash Default`. They derive, and std implements them, as in Rust (std's tuples: up to 12 items). `Default` on an enum needs a `#[default]` variant (§7). `#[derive(...)]` is the language's only attribute-driven code generation.

`#[derive(SoA)]` on `struct P` makes `PVec`, with a `Vec` for each field: a loop over `all.x` reads only that field. It has `Vec`'s
`push pop insert remove swap_remove truncate clear get get_mut iter iter_mut sort_by_key`; rows are `PRef` and `PRefMut`, with a reference for each field.
What moves whole rows panics when code gave the columns different lengths (§7).

### 3.7 Generics

```
fn max<T>(a: T, b: T) -> T where T: Ord {
    if a > b { a } else { b }
}
```

Bounds go only in `where` clauses, never inline in canonical source (`<T: Ord>` is accepted and moved, §2.1; an item with no `where` clause rejects it with `E0201`). A bound may name a parameter's associated type: `where I: Iterator, I::Item: Debug`. Generics are monomorphized. A turbofish (`max::<i32>(1, 2)`) is required when inference would need more than the call itself.

Const generics: `<const N: usize>` declares a const parameter on a function, struct, enum, trait or impl (`impl<T, const N: usize> Tr for [T; N]`), after or among the type parameters.

- Its type is an integer type, `bool` or `char` (`<const ON: bool>`, `<const D: i32>`).
- Inside the item `N` is a value of that type (`[0u8; N]`, `for i in 0..N`), and a length or argument in a type (`[T; N]`, `Buf<N>`).
- A const argument is a literal of the parameter's type (`7`, `-3`, `true`, `'*'`), a const parameter or a `const` item. It is written bare (`Buf<16>`, `Buf<N>`, `Buf<SIZE>`) or in braces (`Buf<{ SIZE }>`); a path such as `{ limits::SIZE }` needs the braces. `shibac fmt` prints the bare form.
- A length or a braced argument may also be a constant expression: operators, `as`, `ITEMS.len()`, a `const fn` call (`[u8; N * 2]`, `Buf<{ up(9) }>`), but no block.
- `E0202` is a const parameter in a computed argument (`{ N + 1 }`; in a computed length it is `E0703`), a const argument of another type, or a type where a const is declared, or the reverse.
- Lengths are inferred like types (`sum([1, 2, 3])`) or given by turbofish (`sum::<3>(a)`, `Buf::<16>::new()`). Two lengths that differ are `E0710`, naming both types.
- `[T; _]` leaves the length to the initializer in a `let`, `const` or `static` (`static NAMES: [&str; _] = ["a", "b"]`, `[[u8; _]; 2]`); in a signature it is `E0701`.

Default type parameters: `struct S<T, U = i32>` (also `enum`, `type`). A path may omit trailing parameters that have defaults (`ControlFlow<i32>`).

### 3.8 Type aliases

```
type Id = u64
```

An alias is the same type as what it names.

## 4. Ownership and Borrowing

Shibalang has ownership and borrowing with fewer rules than Rust.

### 4.1 Rules

1. Every value has exactly one owner. Assignment and pass-by-value move unless the type is `Copy`, except that a `&mut` place is reborrowed where a `&mut` is expected (§5.8).
2. At any time a value has either any number of `&T` or exactly one `&mut T`.
3. A reference may not outlive its referent. Dropping a value reads the borrows held by each part of it that has a `Drop` impl, is a trait object or is of an unknown type (a type parameter, or an `impl Trait` or associated type that is not `Copy`). Those referents must then outlive the value's scope, not only its last use, as in rustc's dropck; the other borrows in the value may end before (`&text` in `(&text, guard)`). std's containers and smart pointers (`Vec`, `VecDeque`, `Map`, `Box`, `Rc`, `Arc`, `Mutex`, `RwLock`, ...) only drop their contents, as with Rust's `#[may_dangle]`. Unlike in rustc, that also holds for contents of an `impl Copy` type: an unused `Box` of one holds no borrow to the end of its scope.
4. A borrow ends at its last use, or when the reference it used is reassigned.

### 4.2 Lifetimes

Lifetime annotations are rarely needed:

- Functions: a lifetime is left out when there is exactly one reference parameter, or a `&self`/`&mut self` parameter (the output borrows from self). Otherwise it must be written, and the compiler's fix suggests it.
- A struct that holds references declares one lifetime parameter, and at most one: `struct View<'a> { data: &'a [u8] }`. A type that needs more uses owned data or `Rc`.
- A returned value, or one stored through a `&mut` argument, may hold only regions that outlive the declared one (`&'a &'b T` implies `'b: 'a`), else `E0805`. An impl method takes what the trait's takes and gives what it gives, for any lifetimes: the lifetimes are exactly the same behind `&mut`, in a cell and in the arguments and items of a `dyn`. Its elided result does not borrow a `self` passed by value when another parameter has a lifetime. `&'a self` names the receiver's lifetime.
- A lifetime left out in an impl's header is one the impl declares: `impl T for S<'_>` is `impl<'x> T for S<'x>`, and `Self` has it in every item.
- A `let` or parameter written `&'static T` refuses a borrow of a local (`E0805`); a `const`, literal or `static` is fine.
- A type with interior mutability is a `std::cell` or `std::sync` type other than `Arc` itself, or a type that holds one. It keeps what a `&self` method is given as its type parameter (`tx.send(&s)`, `cell.set(Some(&s))`). Values of such a type made from one another (a channel's two halves, a `clone`, a lock's guard) share their regions. The borrow must outlive all of them (rustc's `E0597`, here `E0805`).
- A lifetime bound `'b: 'a` (`'b: 'a + 'c`) is written on the lifetime in `<..>` or in a `where` clause; the formatter moves it into `<..>` when the item declares `'b`. The function may then return or store a `'b` borrow as `'a`, and its callers tie the result or the stored-into place to that argument.
  - An undeclared lifetime in a bound is `E0701`. A trait impl method that declares a bound its trait method lacks (lifetimes matched by position), or that is under an impl with its own bounds, is `E0805`. So is a type bound with other lifetimes than the trait's; one that the trait's do not give (`Vec<T>: Tr`, `T: 'a`) is `E0756`. `T::Out: 'a` is not compared yet.
  - Type bounds (`T: 'a`) are inferred; one written is repeated (§4.4).
  - A `dyn` may name a lifetime (`dyn Fn() + 'a` or `'_`); §9 gives the default. An `impl Trait` names none (`+ '_` is a §2.1 spelling), but may be bounded by `+ 'static`, which is `+ Static`.
- There is no `for<'a>` (higher-ranked trait bounds). A closure that takes references has the type `fn(&T) -> R`, with its lifetimes left out.

### 4.3 Copy and Clone

Primitives, references `&T`, raw pointers, tuples and arrays of `Copy` types, and `Option<T>`/`Result<T, E>` of `Copy` arguments are `Copy`. Structs and enums are `Copy` only with `#[derive(Copy, Clone)]`. `.clone()` is always explicit. `Copy` is a subtrait of `Clone`, as in Rust: a `T: Copy` value has `.clone()`, and a type that is `Copy` without a `Clone` impl is `E0504` (for `#[derive(Copy)]`, a certain fix adds `Clone`).

### 4.4 Drop

`impl Drop for T { fn drop(&mut self) }`. The impl is for every `T`, with no bound that `T` itself does not declare (`E0756`), and what a type declares is proved for each value of it, not assumed: a function or impl that names `S<'a, T>` repeats its `T: 'a` (`E0805`). Values drop in reverse order of declaration within a scope, and fields in the order of declaration within a struct. Dropping a value runs its `Drop::drop`, if it has one, and then drops its fields in order (for an enum, the fields of its active variant), as in Rust. A type that releases its own storage keeps it behind raw pointers, which have no drop. A panic drops a frame's values in the same order, so if anything can panic while a value whose drop may read a borrow holds one, it must be declared after what it borrows, unless that has no drop (`E0805`).

An assignment drops the value its place held, after the new value is computed and before it is written. This holds for a local or its field, for a place behind a reference or a `Box` (`*slot = v`, `self.field = v`) and for an element (`items[0] = v`). The one exception is a place reached through a raw pointer: `*p = v` writes without dropping, because the memory may be uninitialized.

A temporary is dropped at the end of the statement that created it, in reverse order of creation. Exceptions:

- The temporaries of a block's tail expression are dropped when the block ends, before its locals and after the value is moved out of them, as in Rust 2024. So `{ let m = Mutex::new(1); *m.lock() }` releases the guard before the mutex. A tail value that borrows such a temporary is `E0805`.
- A temporary borrowed by a `let` initializer (`let r = &f()`, also through a tuple, array, struct literal, constructor argument, cast, or the tail of a block, `if` branch or `match` arm) lives to the end of the enclosing block. In a `let … else` it drops before the `else` runs.

A temporary's field is a place in it: `make().name.len()` borrows it, and moving it out of a `Drop` type is `E0811`. `break` and `continue` drop the locals of every scope they leave.

A `&` of a constant temporary is promoted to `'static`: the value goes in a read-only object. So `&[1, 2, 3]`, `&["a", "b"]`, `&5` and `&(1, "a")` outlive the frame, and a function whose result is `'static` may return them (`fn names() -> &'static [&'static str] { &["a", "b"] }`).

- Every element must be a constant of a type with no interior mutability and no destructor. `&[String::new()]` is not promoted, because a call builds it, so returning it is `E0805`.
- `&CONST` reads the constant's own read-only copy and `&STATIC` the static itself, never a promoted copy. An empty array has no bytes and is promoted.

### 4.5 Interior mutability

`Cell<T>`, `RefCell<T>`, `Mutex<T>` and `Atomic*` come from std. A `RefCell` borrow that fails panics with `P0003`; `try_borrow` and `try_borrow_mut` return a `BorrowError` or `BorrowMutError` instead. It is undefined behaviour to write, through a pointer derived from a `&T`, to bytes of the `T` that are not inside one of these types: the compiler assumes such memory does not change while the reference is live.

### 4.6 Unsafe

`unsafe { }` blocks and `unsafe fn` permit exactly this: dereferencing a raw pointer (also through `p.field` or `p[i]`), calling an `unsafe fn` (a method too) or an `extern` function, using a `static mut` or any `extern` static, and implementing an `unsafe trait`.

