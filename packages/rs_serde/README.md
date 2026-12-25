# rs_serde

The traits of the Rust crate `serde` 1 over `std::json`, for programs made by `shibac import`:
`Serializer`, `Deserializer`, `Visitor`, `SeqAccess`, `MapAccess`, `EnumAccess`, `VariantAccess`,
`DeserializeSeed`, `IntoDeserializer`, `IgnoredAny`, `Unexpected`, `Expected` and the `Error`
traits. `Serialize` and `Deserialize` are the traits of `std::json`. New code should use those
and `#[derive(..)]` alone.

```shiba
use rs_serde::de::{Deserializer, IgnoredAny, SeqAccess, Visitor}
use std::fmt::Formatter
use std::json::{self, JsonError, Value}

/// How many items an array has.
struct Count(usize)

struct Items

impl Visitor for Items {
    type Value = Count
    fn expecting(&self, formatter: &mut Formatter) {
        formatter.write_str("an array")
    }
    fn visit_seq<A>(self, mut seq: A) -> Result<Count, A::Error> where A: SeqAccess {
        let mut count = 0
        while seq.next_element::<IgnoredAny>()?.is_some() {
            count += 1
        }
        Ok(Count(count))
    }
}

impl json::Deserialize for Count {
    fn from_json(value: &Value) -> Result<Count, JsonError> {
        rs_serde::json::reader(value).deserialize_seq(Items)
    }
}
```

What the importer adds to the names of `serde`:

- `json::reader(&value)` is the deserializer of a value, `json::Serializer` makes one, and
  `json::written(result)` takes it out of the `Result`.
- `de::DeserializeFrom` has `T::deserialize(d)`, and `ser::SerializeInto` has `x.serialize(s)`,
  for every type that `std::json` reads and writes.

Differences from `serde` with `serde_json`:

- No trait has the lifetime `'de`, so nothing borrows from the input.
- `to_json` cannot fail. An error of a `Serialize` impl stops the program with a panic.
- The input is always a whole `Value`: of a member given twice only the last is seen, and an error
  has no line and column. Errors that a visitor makes have the texts of `serde_json`.
- A visitor gets every string by `visit_str`, never by `visit_string` or `visit_borrowed_str`.
- `deserialize_option` gives `null` to `visit_none`. In a flattened, tagged or untagged type
  serde gives it to `visit_unit`.
- An `Option` read from a plain value, as from `"x".into_deserializer()`, is `Some`. serde refuses.
- `into_deserializer` of an `i64` that is not negative visits a `u64`.
- A method that a `Deserializer` does not write is `deserialize_any`, so there is no
  `forward_to_deserialize_any!`.

Left out: `Impossible`, `serde::de::value` except `Error`, `MapAccessDeserializer` and
`SeqAccessDeserializer`, `deserialize_in_place`, and formats other than JSON.
