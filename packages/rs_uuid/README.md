# rs_uuid

UUIDs with the API of the Rust crate `uuid` 1, for programs made by `shibac import`. In a
new program, use [`uuid`](../uuid/README.md).

```shiba
use rs_uuid::Uuid

fn main() {
    let id = Uuid::new_v5(&Uuid::NAMESPACE_DNS, b"example.com")
    assert_eq(id.to_string(), "cfbff0d1-9375-5685-968c-48ce8b15ae17")
    assert_eq(Uuid::parse_str("CFBFF0D193755685968C48CE8B15AE17"), Ok(id))
    println("{}", Uuid::new_v4())
}
```

It has versions 3, 4, 5, 7 and 8, `Builder`, `NonNilUuid` and the forms of `uuid::fmt`,
without features to turn on. In JSON a UUID is its text; the modules of `rs_uuid::serde` are
for `#[json(with = "rs_uuid::serde::simple")]`.

## Differences from Rust

- There is no `Timestamp`, and so no version 1 or 6, `new_v7`, `get_timestamp` or `Context`.
  `now_v7` gives UUIDs in order, as in Rust.
- `{id:x}` and `{id:X}` do not exist: `id.hyphenated().encode_upper(..)` gives capitals.
- `encode_lower` and `encode_upper` return `&str`, not `&mut str`.
- `as_fields` and `to_fields_le` return the last field as an array, not a reference.
- `as_hyphenated`, `as_simple`, `as_urn` and `as_braced` return a copy.
- `as_ref()` gives only a `&Uuid`: use `as_bytes()` for the bytes.
- `try_parse` and `Builder::from_unix_timestamp_millis` are not `const`.
- There is no `uuid!`, no `from_bytes_ref` and no `serde::bytes`.
