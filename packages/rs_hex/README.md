# rs_hex

Hexadecimal text with the API of the Rust crate `hex` 0.4, for programs made by
`shibac import`. In a new program, use `std::encoding::hex`.

```shiba
fn main() {
    assert_eq(rs_hex::encode("kiwi"), "6b697769")
    assert_eq(rs_hex::decode("6B697769"), Ok(b"kiwi".to_vec()))
}
```

`#[json(with = "rs_hex")]` on a field is `#[serde(with = "hex")]`.

## Differences from Rust

- Data is `std::convert::AsBytes`: text, a slice, an array or a `Vec<u8>`.
- `FromHex` is there for arrays of every length.
- `serialize` and `deserialize` are `to_json` and `from_json`, and there is no
  `serialize_upper`: `serialize_with` and `deserialize_with` have no shiba form.
