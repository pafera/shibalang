# unicode_width

How many terminal columns a character or a string takes. The results are the
same as those of the Rust crate `unicode-width` 0.2.0 (Unicode 15.1).

```toml
[dependencies]
unicode_width = "0.1"
```

```shiba
use unicode_width::str_width

fn main() {
    println("{}", str_width("hello"))   // 5
    println("{}", str_width("中文"))     // 4
}
```

| item | what it does |
|---|---|
| `str_width(&str) -> usize` | the width of a string |
| `char_width(char) -> Option<usize>` | the width of a character; `None` for control characters |
| `str_width_cjk`, `char_width_cjk` | the same, but characters of ambiguous width count as 2 |
| `UNICODE_VERSION` | the Unicode version of the tables |

Use `str_width` for text. An emoji made of several characters counts once, so
the width of a string can be less than the sum of its characters. The package
does not split text into user-visible characters.

`tools/gen_tables.py` writes `src/tables.shiba`. `tools/gen_width.rs` writes
the test data.

This package is a port. See [NOTICE](NOTICE).
