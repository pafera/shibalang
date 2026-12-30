# Writing shiba

Rust's syntax with the choices removed; only what a diagnostic does not teach in one round is here.

- A statement ends at the newline: `let x = 1`. A line ending in an operator, comma or opening bracket continues, and so does one starting with `.`, `&&` or `||`
- `&&` with `||`, and a bitwise operator with another one or a comparison, need parentheses: `(a && b) || c`, `(a & b) == c`
- Closures are `fn(x) { x + 1 }`, `fn(x: i32) -> i32 { .. }`, `move fn`
- A literal is a `String` where one is expected: `names.push("b")`; any other `&str` is `String::from(..)`
- Formatting is a function with holes: `println("{a} {}", v.len())`; a plain name goes in its hole, anything else after the template
- `Map` and `Set` keep insertion order
- `#[derive(SoA)]` on `struct P` makes `PVec`, with a `Vec` for each field
- Only `String`, `Vec`, `Map`, `Set`, `Box`, `Rc`, `Arc`, `Option`, `Result`, `Error` need no `use`; the rest is Rust's paths: `use std::io`, then `for line in io::stdin().lines() { let line = line.unwrap(); println("{}", line.trim()) }`; each line is a `Result<String, Error>`
- Integer overflow panics in every profile: `checked_`/`wrapping_`/`saturating_` for numbers read from json or toml
- `Result<T, Error>` with `?`, which converts through `FromResidual`; `r.or_code("c")?` tags the error with a code (fn returns `Result<T, Coded<E>>`)
- `json::to_string(v)` is infallible here: it returns a bare `String`, not serde_json's `Result<String, Error>` — bind it directly, no `if let Ok(..)`
- Rust's spellings (`println!`, `;`, `Point { x }`, `crate::`, inline bounds, `return x`) compile as written; `shibac fmt` normalizes
- There is no `async`, `.await` or `#[tokio::main]`: write a blocking fn
- Randomness is `std::random`: `random::u64()`, `random::range(lo, hi)`, `random::fill(&mut buf)`; hex, base64 and percent coding are in `std::encoding`. Bundled packages, named in `[dependencies]` as `regex = "0.1"` (`shibac add <name>` writes the version): regex, toml, http, tls, cli, digest, flate, image, sqlite, diff, term; `packages/README.md` lists all

```shiba
fn main() {
    let total = 1 + 2
    let words = vec!["a", "b", "c"]
    let rest = &words[1..]
    println("{total} {} {}", rest.len(), &"hello"[..4])
}
```

## Workflow

1. `shibac check` prints each error once, its fix below it.
2. `shibac fix` applies every certain fix.
3. `shibac explain <CODE>` prints the page for a code that remains.

## The std surface
