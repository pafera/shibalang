# rs_ring

The common part of the Rust crate `ring` 0.17, for programs made by `shibac import`. It
links the crypto library of OpenSSL 3 or newer, found with `pkg-config`, as
[`tls`](../tls/README.md) does.

```shiba
use rs_ring::rand::SystemRandom
use rs_ring::signature
use rs_ring::signature::{EcdsaKeyPair, KeyPair}

fn main() {
    let rng = SystemRandom::new()
    let algorithm = &signature::ECDSA_P256_SHA256_FIXED_SIGNING
    let stored = EcdsaKeyPair::generate_pkcs8(algorithm, &rng).unwrap()
    let key = EcdsaKeyPair::from_pkcs8(algorithm, stored.as_ref(), &rng).unwrap()
    let signed = key.sign(&rng, b"message").unwrap()

    let public = signature::UnparsedPublicKey::new(
        &signature::ECDSA_P256_SHA256_FIXED,
        key.public_key().as_ref(),
    )
    println("{}", public.verify(b"message", signed.as_ref()).is_ok())
}
```

| module | what it has |
|---|---|
| `rand` | `SystemRandom` |
| `signature` | ECDSA on P-256 with SHA-256 and signatures of 64 bytes |
| `agreement` | ECDH on P-256 |
| `hkdf` | HKDF with SHA-1, SHA-256, SHA-384 and SHA-512 |
| `aead` | AES-128-GCM, AES-256-GCM and ChaCha20-Poly1305 |
| `error` | `Unspecified`, `KeyRejected` |

The work on private keys, encryption and the comparison of tags is OpenSSL's, in constant
time on common processors, but for the check that a private key is below the curve's
order: it stops at the first 8 bytes that differ. HKDF is from [`digest`](../digest/README.md): its time depends on
lengths only.

## Differences from Rust

- Left out: P-384, Ed25519, X25519, RSA, ASN.1 signatures, `digest`, `hmac`, `pbkdf2`,
  `constant_time`, `rand::generate`, `aead::quic` and `aead::chacha20_poly1305_openssh`.
- `EcdsaKeyPair::sign` does not ask `rng`: OpenSSL makes the nonce from its own random
  numbers, the key and the message. So `rng` cannot make a signature repeatable.
- What takes bytes, such as `Aad::from` and `UnparsedPublicKey::new`, wants
  `std::convert::AsBytes` in place of `AsRef<[u8]>`: a `Vec<u8>`, slice, array or text.
- `seal_in_place_append_tag` wants `Extend<u8>`: a `Vec<u8>` is one.
- `hkdf::Okm` has no `Debug`, and `hkdf::Algorithm` no `hmac_algorithm`.
- `SystemRandom` panics when the system has no random numbers.
- Keys stay in memory after use.
