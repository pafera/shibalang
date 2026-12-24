# rs_toml

TOML with the API of the Rust crate `toml` 1, over the package
[`toml`](../toml/README.md), for programs made by `shibac import`.

```shiba
use rs_toml::Table

fn main() {
    let table: Table = rs_toml::from_str("port = 80\nhosts = [\"a\"]").unwrap()
    println("{}", table["port"].as_integer().unwrap())
    println("{}", rs_toml::to_string_pretty(&table).unwrap())
}
```

- `from_str`, `from_slice`, `to_string` and `to_string_pretty` take any type that derives
  `Deserialize` or `Serialize`.
- `Table` is sorted by key, as in Rust without the feature `preserve_order`.
- `Value::try_from` and `Value::try_into` go between a value and a type.
- `de::Error` has `message` and `span`, and its text shows the line.

Differences from Rust: the message for a value of the wrong type may be worded differently.

Left out: `Spanned`, `Serializer`, `Deserializer`, the macro `toml!`, and `Table::try_into`
(use `Value::Table(table).try_into()`).
