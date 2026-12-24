# rs_chacha20poly1305

ChaCha20-Poly1305 with the API of the Rust crate `chacha20poly1305`, for programs made
by `shibac import`. In a new program, use [`aead`](../aead/README.md), which this is
built on.

```shiba
use rs_chacha20poly1305::ChaCha20Poly1305
use rs_chacha20poly1305::aead::Aead
use rs_chacha20poly1305::aead::KeyInit

fn main() {
    let cipher = ChaCha20Poly1305::new(&[7; 32])
    let sealed = cipher.encrypt(&[1; 12], b"hello".as_slice()).unwrap()
    println("{} bytes", sealed.len())
}
```

`encrypt` and `decrypt` take bytes, or an `aead::Payload` with associated data. Never
use a nonce twice with one key.

Differences from Rust: `Key` and `Nonce` are plain arrays, and `Error` is a struct
without fields.

Left out: `XChaCha20Poly1305`, `AeadInPlace`, and `generate_key` and
`generate_nonce`.
