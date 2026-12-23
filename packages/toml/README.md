# toml

Reads, writes and edits TOML 1.1 in pure shiba.

```toml
[dependencies]
toml = "0.2"
```

```shiba
use std::json::Deserialize
use std::json::Serialize

#[derive(Deserialize, Serialize)]
struct Server {
    host: String
    #[json(default)]
    port: i64
}

fn main() {
    let server: Server = toml::from_str("host = \"a\"\nport = 80\n").unwrap()
    print("{}", toml::to_string_pretty(&server).unwrap())

    let mut doc = toml::Document::parse("# config\n[a]\nx = 1\n").unwrap()
    doc.set(&["a", "x"], toml::Value::Integer(2)).unwrap()
    print("{}", doc.to_string())   // the comment is still there
}
```

| function | what it does |
|---|---|
| `parse(&str) -> Result<Value, TomlError>` | reads a document; tables keep their order |
| `from_str::<T>(&str)`, `from_value::<T>(&Value)` | reads into a type that derives `json::Deserialize` |
| `to_string(&T)`, `to_string_pretty(&T)` | writes a type that derives `json::Serialize`; pretty puts long arrays on several lines |

`Value` is `String`, `Integer`, `Float`, `Boolean`, `Datetime`, `Array` or
`Table`. It has `as_str`, `as_i64` and so on, `get(key)`, `at(index)`,
`path(&[..])` and `to_json()`. The `#[json(..)]` attributes `rename`,
`default`, `flatten`, `tag` and `untagged` work here too.

`TomlError` has `line`, `col`, `message`, `span` and `keys`. Printed, it shows
the line and marks the place, with the same text as the Rust `toml` crate.

## Editing

`Document` changes a file and keeps its comments, spacing and order.

| method | what it does |
|---|---|
| `Document::parse(text)`, `Document::new()`, `to_string()` | read, start and write a document |
| `get(&path)`, `contains(&path)`, `keys(&path)`, `to_value()` | look up values |
| `set(&path, value)` | sets a value and creates missing tables; drops the comment after the old value |
| `set_keeping_comment(&path, value)` | the same, but keeps that comment |
| `set_table(&path, value)` | writes a table with its own `[header]` |
| `remove(&path)` | removes a value |
| `set_top(key, value)`, `remove_top(key)` | the same for a top-level key |
| `merge_top_from(&other)` | copies each top-level item from another document |

Windows line ends become `\n`, and the file always ends with a newline.

## Limits

- Arrays and inline tables nest at most 80 deep. A key has at most 80 parts.
- `null` values are left out. Whole numbers above `i64::MAX` cannot be written.

## Development

The data in `tests/data/` comes from the Rust crates and the toml-test project.
`tools/gen-toml-test.py` and `tools/gen-toml-errors.sh` write two of the files.

This package is a port. See [NOTICE](NOTICE).
