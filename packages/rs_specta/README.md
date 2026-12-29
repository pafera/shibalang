# rs_specta

Types described at run time, as the Rust crate
[specta](https://crates.io/crates/specta) 2.0.0-rc.22 does it, for programs made by
`shibac import`. [rs_specta_typescript](../rs_specta_typescript/README.md) writes TypeScript
from it.

shiba has no derives of a package's own. The importer writes the impls of `Type` and `NamedType`
that `#[derive(Type)]` stands for, and a function `name__specta` that describes each function
with `#[specta::specta]`.

```shiba
use rs_specta::TypeCollection

fn main() {
    let mut types = TypeCollection::default()
    types.register::<std::time::Duration>()
    for (_, ty) in types.all() {
        println(ty.about.name)
    }
}
```

`Type` is there for numbers, texts, paths, addresses, lists, maps, sets, tuples, `Option`,
smart pointers, locks, ranges, times and `std::json::Value`.

## Differences from Rust

- The fields of the descriptions are public, and their names differ in part. Code that makes or
  reads them itself needs changes.
- `types.all()` stands for the iterator over a `TypeCollection`.
- A type of another crate, such as a UUID or a date, has no impl. The importer writes `String`
  for those that specta describes as a text.
- There is no trait `Flatten`: any type can be flattened.
- The crate's features `export`, `interop` and its impls for `toml`, `glam`, `uhlc`, `either`
  and `bevy` are left out.
