# rs_percent_encoding

Percent-encoding of text and bytes, with the API of the Rust crate
`percent-encoding` 2, for programs made by `shibac import`. A new program can use
`std::encoding::percent`.

```shiba
use rs_percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, CONTROLS}

const FRAGMENT: AsciiSet = CONTROLS.add(b' ').add(b'"').add(b'<').add(b'>').add(b'`')

fn main() {
    println("{}", utf8_percent_encode("foo <bar>", FRAGMENT))
    println("{}", percent_decode_str("foo%20%3Cbar%3E").decode_utf8().unwrap())
}
```

- `AsciiSet` with `add`, `remove`, `union` and `complement`; `CONTROLS` and
  `NON_ALPHANUMERIC`.
- `percent_encode` and `utf8_percent_encode`: an iterator that is also `Display`.
- `percent_decode` and `percent_decode_str`: an iterator of bytes, with
  `decode_utf8` and `decode_utf8_lossy`.

## Differences from Rust

- A set is a value, not a reference: write `const X: AsciiSet = CONTROLS.add(b' ')`,
  without `&`. The functions take either.
- Sets have no `+`: use `union`.
- An encoded or decoded value becomes a `Cow` with `into()`; `Cow::from` does not take it.
- The `Debug` text of `PercentDecode` is another.
