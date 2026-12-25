# rs_form_urlencoded

`application/x-www-form-urlencoded` text, as in the query of a URL, with the API of
the Rust crate `form_urlencoded` 1, for programs made by `shibac import`.

```shiba
use rs_form_urlencoded::{parse, Serializer}

fn main() {
    let query = Serializer::new(String::new()).append_pair("name", "Hachi & co").finish()
    println("{query}")
    for (name, value) in parse(query.as_bytes()) {
        println("{name}: {value}")
    }
}
```

- `parse`, `byte_serialize`, `Serializer`, `Target` and `EncodingOverride`.

## Differences from Rust

- `extend_pairs` has one type parameter: its items are a `Pair`, which is any tuple of
  two texts, a reference to one, not a `Box`. So a call that names the types,
  `extend_pairs::<_, &str, &str>(..)`, or a generic function with Rust's bounds needs a change.
- A function given to `encoding_override` by reference needs a name first:
  `let encoder = encode`, then `Some(&encoder)`.
