# mime

Finds the MIME type for a file name, and answers a few questions a file server
has about `Content-Type`. Pure shiba.

```toml
[dependencies]
mime = "0.1"
```

```shiba
fn main() {
    println("{}", mime::first_or_octet_stream("/x/photo.JPG"))   // image/jpeg
}
```

| function | what it does |
|---|---|
| `from_path(&str) -> Option<&'static str>` | uses the last extension of the path |
| `from_ext(&str) -> Option<&'static str>` | any case, with or without the dot |
| `first_or_octet_stream(&str) -> &'static str` | `from_path`, or `application/octet-stream` |
| `extension_of(&str) -> Option<&str>` | the extension of a file name |
| `essence_of(&str) -> String` | a `Content-Type` in lowercase without its parameters |
| `with_charset(&str) -> String` | adds `; charset=utf-8` to text types |
| `is_inline_type(&str) -> bool` | whether a browser shows this type itself |
| `is_active(&str) -> bool` | whether a browser could run code in this type; also `true` for unknown types |

The answers match the Rust crate `mime_guess`. The table has 432 common
extensions, fewer than the crate. `tools/gen-mime.py` writes `src/table.shiba`.

The table comes from `mime_guess`. See [NOTICE](NOTICE).
