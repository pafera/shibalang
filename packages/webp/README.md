# webp

Encodes RGBA pixels as a lossy WebP image, with a vendored copy of libwebp
1.3.1. There is no library to install.

```toml
[dependencies]
webp = "0.1"
```

```shiba
fn main() {
    let rgba = vec![128u8; 64 * 64 * 4]
    let bytes = webp::encode_rgba(&rgba, 64, 64, 80.0).unwrap()
    std::fs::write("grey.webp", &bytes).unwrap()
}
```

`encode_rgba(&[u8], width, height, quality) -> Result<Vec<u8>, EncodeError>`
gives the same bytes as the Rust crate `webp` 0.3.1.

| error | meaning |
|---|---|
| `InvalidInput` | `width` or `height` is not 1 to 16383, or the buffer is not `width * height * 4` bytes |
| `InvalidConfig` | `quality` is not 0 to 100 |
| `Libwebp(code)` | an error from libwebp |

There is no lossless mode and no decoder. The [`image`](../image/README.md)
package decodes WebP. The first build takes a few seconds, because it compiles
libwebp.

`tools/gen_webp_enc.rs` writes the test data. libwebp has its own licence. See
[NOTICE](NOTICE).
