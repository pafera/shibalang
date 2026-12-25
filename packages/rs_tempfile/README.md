# rs_tempfile

Temporary files and directories, with the API of the Rust crate `tempfile` 3, for
programs made by `shibac import`. In a new program, use `std::fs::TempDir` and
`std::fs::NamedTempFile`.

```shiba
fn main() {
    let dir = rs_tempfile::tempdir().unwrap()
    std::fs::write(dir.path().join("a.txt"), "hello").unwrap()
    println("{}", std::fs::read_to_string(dir.path().join("a.txt")).unwrap())
}
```

It has `tempdir`, `tempdir_in`, `tempfile`, `tempfile_in`, `TempDir`,
`NamedTempFile`, `TempPath` and `Builder`.

Differences from Rust:

- `NamedTempFile` always holds a `File`, so it has no type argument, and there is
  no `Builder::make`.
- `Builder::prefix` and `Builder::suffix` copy their text.
- An error does not name the path it is about.

Left out: `SpooledTempFile`, the `env` module, and on Windows `tempfile` and
`tempfile_in`.
