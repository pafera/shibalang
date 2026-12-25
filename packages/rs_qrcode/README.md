# rs_qrcode

QR codes and Micro QR codes with the API of the Rust crate `qrcode` 0.14, for programs made by
`shibac import`.

```shiba
use rs_qrcode::render::svg
use rs_qrcode::{EcLevel, QrCode}

fn main() {
    let code = QrCode::with_error_correction_level("https://example.com", EcLevel::H).unwrap()
    let picture = code.render().min_dimensions(200, 200).dark_color(svg::Color("#800000")).build()
    assert(picture.starts_with("<?xml"), "an SVG file")
    println("{}", code.render::<char>().module_dimensions(2, 1).build())
}
```

`render` makes SVG (`svg::Color`), text (`char` or `&str`) and half blocks
(`unicode::Dense1x2`). For the same data the codes and the pictures are those of the crate, dot
for dot.

Differences from Rust:

- There are no `image` and `pic` renderers, and no features to choose: SVG is always there.
- Data is text, bytes, a `Vec<u8>` or an array of bytes. Write `&data[..]` for another type.
- Numbers far out of range, such as `module_dimensions(u32::MAX, 1)` or `Version::Micro(0)`, panic,
  as in a debug build of the crate.

The SVG renderer puts a color in the file as it is, as the crate does, so do not take one from a
stranger.
