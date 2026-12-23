# image

Decodes PNG, JPEG, GIF, BMP and WebP images and resizes them, in pure shiba. It
is a port of the decoding part of the Rust `image` crate 0.25.10 and gives the
same pixels.

```toml
[dependencies]
image = "0.1"
```

```shiba
use image::FilterType

fn main() {
    let bytes = std::fs::read("photo.jpg").unwrap()
    let picture = image::load_from_memory(&bytes).unwrap()
    let small = picture.resize(800, 800, FilterType::Triangle)
    let rgba = small.to_rgba8()
    println("{}x{}", rgba.width, rgba.height)
}
```

| item | what it does |
|---|---|
| `load_from_memory(&[u8]) -> Result<DynamicImage, ImageError>` | finds the format and decodes |
| `load_from_memory_with_limits(&[u8], Limits)` | the same, with your own limits |
| `guess_format(&[u8]) -> Option<ImageFormat>` | the format, from the first bytes |
| `Limits { max_image_width, max_image_height, max_alloc }` | each is an `Option`; use them for images you do not trust |
| `DynamicImage` | `L8`, `La8`, `Rgb8`, `Rgba8`, `L16`, `La16`, `Rgb16` or `Rgba16` |
| `width()`, `height()`, `color_type()`, `sample_bytes()` | what was decoded |
| `to_rgba8() -> RgbaImage` | converts to 8-bit RGBA |
| `resize(w, h, filter)` | fits into `w` by `h` and keeps the shape |
| `resize_exact(w, h, filter)` | stretches to exactly `w` by `h` |

## Limits

- No encoding.
- Animated GIF and WebP files give the first frame only.
- `guess_format` knows more formats than the package can decode.
- The only resize filter is `Triangle`.
- Colour profiles and other metadata are ignored.

## Differences

The error text for a damaged PNG can name a different part of the compressed
data than the Rust crate does.

This package is a port. See [NOTICE](NOTICE). [tools](tools/README.md) says how
to make the test data again.
