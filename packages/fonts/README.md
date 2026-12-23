# fonts

Lists the font families installed on macOS.

```toml
[dependencies]
fonts = "0.1"
```

```shiba
fn main() {
    match fonts::monospace_families() {
        Ok(names) => println("{names:?}")
        Err(why) => println("no font list: {why:?}")
    }
}
```

| item | what it does |
|---|---|
| `families() -> Result<Vec<String>>` | all families, sorted, without duplicates |
| `monospace_families() -> Result<Vec<String>>` | families that have a fixed-width face |
| `FontsError::Unavailable(String)` | not macOS, or AppKit did not load |
| `FontsError::Other(String)` | any other failure |

Each call reads the list again, so new fonts show up.

## Native libraries

On macOS the package loads AppKit the first time you call it. Nothing needs to
be installed. On other systems it compiles, and both functions return
`Unavailable`.
