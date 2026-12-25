# rs_chacha20poly1305

ChaCha20-Poly1305 and XChaCha20-Poly1305 with the API of the Rust crate `chacha20poly1305`, for programs made
by `shibac import`. In a new program, use [`aead`](../aead/README.md), which this is
built on.

```shiba
use rs_chacha20poly1305::XChaCha20Poly1305
use rs_chacha20poly1305::XNonce
use rs_chacha20poly1305::aead::Aead
use rs_chacha20poly1305::aead::KeyInit

fn main() {
    let cipher = XChaCha20Poly1305::new_from_slice(&[7; 32]).unwrap()
    let sealed = cipher.encrypt(XNonce::from_slice(&[1; 24]), b"hello".as_slice()).unwrap()
    println("{} bytes", sealed.len())
}
```

`encrypt` and `decrypt` take bytes, or an `aead::Payload` with associated data. Never
use a nonce twice with one key.

`Key`, `Nonce` and `XNonce` are 32, 12 and 24 bytes, made with `from_slice`,
`clone_from_slice`, `from` or `into`. `new_from_slice`, `generate_key(&mut OsRng)` and
`generate_nonce(&mut OsRng)` work too.

Differences from Rust: a cipher does not wipe its key from memory when it is dropped, and
`generate_key` and `generate_nonce` take only `aead::OsRng`.

Left out: `AeadInPlace`, the ciphers with fewer rounds, and `GenericArray` by its own name.
