# rs_plist

Property lists with the API of the Rust crate `plist`, for programs made by
`shibac import`.

```shiba
use rs_plist::Dictionary
use rs_plist::Value

fn main() {
    let mut settings = Dictionary::new()
    settings.insert("Name".into(), "ada".into())
    let mut out: Vec<u8> = Vec::new()
    Value::Dictionary(settings).to_writer_xml(&mut out).unwrap()
    let read = Value::from_reader(out.as_slice()).unwrap()
    println("{:?}", read.as_dictionary().unwrap()["Name"].as_string())
}
```

- `Value`: `from_file` and `from_reader` read XML or binary; `to_file_xml` and
  `to_writer_xml` write XML; `as_...` and `into_...` give what it holds.
- `Dictionary` keeps its keys in the order they were added.
- `Date`, `Integer` and `Uid`.

Differences from Rust:

- `Date` keeps whole seconds in XML, and one before 1970 is not read from a binary
  file. `to_system_time` gives its `SystemTime`.
- `Error` has `is_io` and `as_io`, and its text; it does not say where in a binary file.

Left out: reading into and writing from a program's own types, writing binary, the text
form of old systems, and XML that is not UTF-8.
