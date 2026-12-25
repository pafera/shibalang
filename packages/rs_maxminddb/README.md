# rs_maxminddb

Reads MaxMind DB files (GeoIP2, GeoLite2) with the API of the Rust crate `maxminddb`
0.30, for programs made by `shibac import`.

```shiba
use rs_maxminddb::geoip2
use rs_maxminddb::PathElement
use rs_maxminddb::Reader

fn main() {
    let reader = Reader::open_readfile("GeoLite2-City.mmdb").unwrap()
    let found = reader.lookup("81.2.69.160".parse().unwrap()).unwrap()
    let record: geoip2::City = found.decode().unwrap().unwrap()
    println("{:?} in {}", record.city.names.english, found.network().unwrap())
    let path = [PathElement::Key("country"), PathElement::Key("iso_code")]
    println("{:?}", found.decode_path_str(&path))
}
```

- `Reader::open_readfile`, `Reader::from_source`, `lookup`, `networks`, `within`,
  `metadata` and `verify`.
- `decode` and `decode_path` read a record, or a part of it, as a type of `geoip2` or one
  that derives `Deserialize`.

## Differences from Rust

- `decode::<&str>()` is `decode_str()` and `decode_path::<&str>(path)` is
  `decode_path_str(path)`. Only the types of `geoip2` borrow text: an own type holds a
  `String`.
- `path!["a", 0]` is `[PathElement::from("a"), PathElement::from(0)]`.
- An own type or a plain number is read as from JSON. A number of another width or type is
  accepted when its value fits, an `f32` is rounded, a tuple takes the first values of a longer
  array, and of two members with one name the last counts. Error messages may be worded
  differently.
- `decode::<u128>()` does not compile: read a `u64` or a `String`.
- Bytes are read as a `Vec<u8>`, and a `u128` over `u64::MAX` as its decimal text.
- A record that is damaged anywhere is an error. Rust skips damage in the parts that the type
  does not have.
- A record that takes more than about 256 MiB in an own type is an error.
- `S` of a `Reader<S>` is `std::convert::AsBytes`: a `Vec<u8>` or a `&[u8]`.
- `MaxMindDbError` has no `Mmap`.

Left out: `open_mmap`, `deserialize_any_with_raw_strings` and the crate's features.
