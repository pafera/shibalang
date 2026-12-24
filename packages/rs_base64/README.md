# rs_base64

The engines of the Rust crate `base64`, for programs made by `shibac import`. In a
new program, use `std::encoding::base64`.

```shiba
use rs_base64::Engine
use rs_base64::engine::general_purpose::STANDARD

fn main() {
    println("{}", STANDARD.encode("hello"))
}
```

`engine::general_purpose` has `STANDARD`, `STANDARD_NO_PAD`, `URL_SAFE` and
`URL_SAFE_NO_PAD`. Each has `encode` and `decode`, as methods of `Engine`.

Differences from Rust: `DecodeError` is a struct with an index and a message, not an
enum.

Left out: other alphabets, `encode_slice` and `decode_slice`, and the readers and
writers.
