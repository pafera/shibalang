# rs_miniserde

The API of the Rust crate `miniserde` 0.1, for programs made by `shibac import`: JSON to and
from types, with one error that says nothing more.

```shiba
use rs_miniserde::json
use rs_miniserde::{Deserialize, Serialize}

#[derive(Serialize, Deserialize, Debug)]
struct Point { x: i32, y: Option<f64> }

fn main() {
    let point: Point = json::from_str("{\"x\": 1}").unwrap()
    // {"x":1,"y":null}
    println("{}", json::to_string(&point))
}
```

It has `json::from_str`, `json::to_string`, `Value`, `Number`, `Array`, `Object` and `Error`.

Differences from Rust:

- `Value`, `Object` and `Number` are those of `std::json`, and `Array` is a `Vec<Value>`. So
  write `Number::from_i64(1)`, not `Number::I64(1)`, and `{:?}` has std's form.
- An `Object` that is read is sorted by name, as in Rust, but a member that is added comes last. It is
  not a `BTreeMap`: `values_mut`, `retain`, `range` and `first_key_value` are missing.
- The traits are those of `std::json`, so `de`, `ser` and `make_place!` are missing. Write
  `to_json` and `from_json` for a type of your own.
- Some texts that are an error in Rust are read: `-0` as a `u32`, `[1, 2, 3]` as a pair, and
  an object that has a name twice, the first time with a value of the wrong type.
- A text with about 128 arrays and objects in each other is an error, so a long linked list can
  be written but not read back. Rust reads any depth. Writing or dropping a value that is
  100,000 deep overflows the stack.
- A map's key can be a text or a number: `BTreeMap<bool, _>` does not compile. `01` and `+1` are
  no numbers as a key.
- There is no `Deserialize` for arrays such as `[u8; 4]`: use a `Vec`.

For new programs, [`std::json`](../../docs/spec/04-modules-attributes-ffi.md) has errors that
say what is wrong and where.
