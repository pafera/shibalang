# yaml

Reads and writes a small, common part of YAML in pure shiba.

```toml
[dependencies]
yaml = "0.1"
```

```shiba
fn main() {
    let text = "server:\n  host: localhost\n  ports:\n    - 80\n    - 443\n"
    let value = yaml::parse(text).unwrap()
    println("{}", value.at_path(&["server", "host"]).unwrap().as_str().unwrap())
    print("{}", yaml::to_yaml(&value))
}
```

| item | what it does |
|---|---|
| `parse(&str) -> Result<Value, String>` | reads a document; empty text is `Null` |
| `to_yaml(&Value) -> String` | writes a document |
| `Value` | `Null`, `Bool`, `Int`, `Float`, `Str`, `Seq` or `Map` |
| `as_str`, `as_bool`, `as_i64`, `as_f64`, `as_seq`, `as_map`, `is_null` | read a value |
| `get(key)`, `at_path(&[..])` | look up in maps |

## What it reads

- Maps and lists nested by spaces, and a map inside a list item.
- Plain, `'single'` and `"double"` quoted text.
- Lists such as `[a, b, c]`, and empty `[]` and `{}`.
- Comments with `#`.

If a key appears twice, both are kept and `get` returns the first.

## What it refuses

Anchors, aliases, tags, block text (`|` and `>`), tabs for indentation, maps in
`{}`, lists in `[]` over several lines, and more than one document in a file.
The error names the line.
