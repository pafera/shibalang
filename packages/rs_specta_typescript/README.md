# rs_specta_typescript

TypeScript for the types that [rs_specta](../rs_specta/README.md) describes, for programs made by
`shibac import`. The text is that of the Rust crate
[specta-typescript](https://crates.io/crates/specta-typescript) 0.0.9, byte for byte.

```shiba
use rs_specta::TypeCollection
use rs_specta_typescript::BigIntExportBehavior
use rs_specta_typescript::Typescript

fn main() {
    let mut types = TypeCollection::default()
    types.register::<std::time::Duration>()
    let ts = Typescript::default().bigint(BigIntExportBehavior::Number)
    // export type Duration = { secs: number; nanos: number }
    println(ts.export(&types).unwrap())
}
```

It has `Typescript`, `export`, `export_ref`, `inline`, `inline_ref`, `datatype`,
`export_named_datatype`, comments in `comments` and the programs that format a file in
`formatter`. Types that serde cannot write as JSON are errors, as in Rust.

## Differences from Rust

- A type that holds itself in an `Option` can be exported. In Rust the check overflows the stack.
- The functions `prettier`, `eslint` and `biome` are in `formatter`.
- `Typescript` has public fields. A function for comments gets the same text as in Rust.
