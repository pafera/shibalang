# Test data for `image`

These Rust programs write the files in `../fixtures` with the real `image`
crate 0.25.10. You need them only to change the test data.

Each set needs a scratch crate. Copy the named manifest to `Cargo.toml`, the
common file to `src/` and the other files to `src/bin/`. `<dir>` is a folder
for the input images.

## PNG, GIF and BMP

Manifest `gen.Cargo.toml`, common file `common.rs`.

    cargo build --release
    ./target/release/mkinputs <dir>
    sh mkinterlaced.sh <dir>
    ./target/release/mkgb <dir>
    ./target/release/golden <dir> > ../fixtures/image.json

`bench` and `bench2` time the Rust decoder.

## JPEG

Manifest `jpeg_gen.Cargo.toml`, common file `jpeg_common.rs`. Needs `cjpeg` and
ImageMagick.

    cargo run --release --bin mkjpeg -- <dir>
    cargo run --release --bin gen_jpeg -- <dir> ../fixtures/jpeg.json neon.json

- `jpeg_scalar.Cargo.toml` and `gen_jpeg_scalar.rs` build the decoder without
  NEON, to check that both give the same output. Set the `#[path]` in the file
  first.
- `jpeg_unitref.rs` prints the values used in the unit tests. It needs
  zune-jpeg's `upsampler/scalar.rs` beside it and
  `RUSTFLAGS="--cfg fuzzing"`.
- `bench_jpeg` times the Rust decoder.

## WebP

Manifest `webp_gen.Cargo.toml`. Copy `webp_common.rs` to `src/common.rs`. Needs
`cwebp`, `img2webp` and `webpmux`.

    cargo run --release --bin mkwebp -- <dir>
    cargo run --release --bin golden_webp -- <dir> > ../fixtures/webp.json

For lossless and extended files use a second folder:

    cargo run --release --bin mkwebp_ll -- <dir>
    cargo run --release --bin golden_webp_ll -- <dir> > ../fixtures/webp_ll.json

`bench_webp` and `bench_webp_ll` time the Rust decoder.
