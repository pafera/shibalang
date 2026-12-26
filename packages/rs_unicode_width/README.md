# rs_unicode_width

How many columns text takes in a terminal, with the API of the Rust crate
`unicode-width` 0.2, for programs made by `shibac import`. In a new program, use
[`unicode_width`](../unicode_width/README.md), which this is built on.

```shiba
use rs_unicode_width::UnicodeWidthChar
use rs_unicode_width::UnicodeWidthStr

fn main() {
    println("{} {:?}", "柴犬 dog".width(), '\n'.width())    // 8 None
}
```

It has `width` and `width_cjk` of a `char` and of a `str`, whose results are those of
version 0.2.0 with Unicode 15.1.0. Versions before 0.2 give 0 for a control character in a
`str`, and this gives 1.
