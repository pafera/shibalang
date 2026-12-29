# rs_tauri_specta

The API of the Rust crate [tauri-specta](https://crates.io/crates/tauri-specta) 2.0.0-rc.21, on
[rs_tauri](../rs_tauri/README.md), for programs made by `shibac import`: `Builder` with the
commands, events, types and constants of a program, and the file with their TypeScript, which is
the same as in Rust.

```shiba
use rs_tauri_specta::Builder

fn main() {
    let builder: Builder = Builder::new().constant("answer", 42)
    let text = builder.export_str(rs_specta_typescript::Typescript::default()).unwrap()
    assert(text.contains("export const answer = 42 as const;"))
}
```

The importer writes what the macros stand for:

- `collect_commands![a, b]` becomes the list of commands, with a function that describes them.
- `collect_events![A, B]` becomes `Events::default().event::<A>().event::<B>()`.
- `#[derive(Event)]` becomes an impl of `Event`.

These descriptions are only in builds that export: where only tests do, only tests have them.

These rare forms are not converted, and the program does not compile:

- `collect_commands!` or `collect_events!` by a path of the project, as
  `crate::prelude::collect_commands![a]`. Import the macro with `use`, by its own name.
- A type with a default parameter that is a type of another crate, as `DateTime<Utc>`, in an
  expression. Write its arguments, as in `export::<Page<String>>(&ts)`. That does not help where
  the argument itself is a type of another crate.
- `Type` imported by name through a package that does not depend on `specta` itself, through a
  module whose name is a raw identifier, or from a `pub use` under a `#[cfg]`. Write
  `use specta::Type`.
- `Type` as a trait bound, by a path of the project or through `use super::*`. Write
  `use specta::Type` in that file.
- A module that has its own type `Type` beside specta's. Rename the type.

## Differences from Rust

- An event can be sent, with `emit` and `emit_to`, but not listened for: there is no `listen`,
  `once` or `TypedEvent`.
- Constants are in the order of their names. In Rust the order is random.
- The keys of a constant are sorted, as `serde_json` does it. The importer turns the feature
  `preserve_order` on where the project itself does so for `serde_json`; if only another crate
  does, turn it on in `shiba.toml`.
- A type that a `macro_rules!` call makes has the column of its place in the expanded code, not
  that of the call. An error about it names that column, and types of one name that such calls
  make can be in another order, also when the calls are in different modules.
- There are no channels, as `rs_tauri` has none, and no export to JSDoc.
