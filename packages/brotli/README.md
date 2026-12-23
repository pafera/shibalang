# brotli

A brotli (RFC 7932) encoder in pure shiba. There is no decoder.

```toml
[dependencies]
brotli = "0.1"
```

```shiba
use brotli::Encoder
use std::io::Write

fn main() {
    let small = brotli::compress(b"hello hello hello", 5)
    println("{} bytes", small.len())

    let mut encoder = Encoder::new(Vec::new(), 5)
    encoder.write_all(b"hello").unwrap()
    let bytes = encoder.finish().unwrap()
    println("{} bytes", bytes.len())
}
```

| item | what it does |
|---|---|
| `compress(&[u8], quality) -> Vec<u8>` | compresses in one call |
| `Encoder::new(writer, quality)` | a streaming encoder that implements `io::Write` |
| `flush()` | makes everything written so far readable by a decoder |
| `finish(self) -> Result<W, io::Error>` | ends the stream and returns the writer |
| `get_ref() -> &W` | the writer |

## Limits

- Quality is 0 to 6. A higher number is treated as 6. Quality 0 does not
  compress.
- The window is 4 MiB. The encoder holds the window and up to 1 MiB of waiting
  input.
- It does not use brotli's static dictionary, block splitting or literal
  context modelling, so its output is a little larger than that of the
  reference encoder.

Some tests decode the output with the `brotli` program. They are skipped if it
is not installed.

Parts of the encoder come from other projects. See [NOTICE](NOTICE).
