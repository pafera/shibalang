# rs_scopeguard

Code that runs at the end of a scope, with the API of the Rust crate `scopeguard` 1, for
programs made by `shibac import`.

```shiba
use rs_scopeguard::{ScopeGuard, guard}

fn main() {
    let _guard = guard((), fn(_) { println("last") })
    let mut list = guard(vec![1], fn(list) { println("{list:?}") })
    list.push(2)
    let kept = guard("kept", fn(_) { println("never") })
    println(ScopeGuard::into_inner(kept))
}
```

## Differences from Rust

- There are no macros. `shibac import` writes `defer! { .. }` as
  `let _guard = guard((), |_| { .. });`.
- With `panic = "abort"`, the default, no guard runs in a panic: set `panic = "unwind"` for
  that. In code that LLVM made on Windows, none does
  ([why](../../docs/windows.md)).
