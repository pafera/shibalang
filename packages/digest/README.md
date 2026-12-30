# digest

SHA-1, SHA-256, SHA-384, SHA-512, HMAC, SipHash and a constant-time compare, in
pure shiba.

```toml
[dependencies]
digest = "0.1"
```

```shiba
use digest::Sha256

fn main() {
    let mut hash = Sha256::new()
    hash.update(b"the quick brown ")
    hash.update(b"fox")
    println("{}", digest::to_hex(&hash.finish()))
}
```

## Hashes

| type | in one call | size |
|---|---|---|
| `Sha1` | `sha1::sha1(&[u8])` | 20 bytes |
| `Sha256` | `sha256::sha256(&[u8])` | 32 bytes |
| `Sha512` | `sha512::sha512(&[u8])` | 64 bytes |
| none | `sha512::sha384(&[u8])` | 48 bytes |

`Sha256::new_224()`, `Sha512::new_384()` and `Sha512::new_256()` start SHA-224, SHA-384 and
SHA-512/256: the hash is the first 28, 48 or 32 bytes of what `finish` gives.

Each type has `new()`, `update(&[u8])` and `finish()`. SHA-1 is not safe
against collisions. Use it only where a protocol needs it.

## HMAC

`hmac::hmac_sha1`, `hmac::hmac_sha256` and `hmac::hmac_sha512` take
`(key, message)`. `HmacSha1`, `HmacSha256` and `HmacSha512` do the same in
steps: `new(key)`, `update`, `finish`.

Compare tags with `ct_eq(a, b)`, not `==`. Its time depends only on the
lengths, so it does not show where two tags differ.

## SipHash

`SipHasher13` and `SipHasher24` have `new()`, `new_with_keys(k0, k1)`,
`write(&[u8])`, `write_u8` to `write_u64`, `write_str` and `finish() -> u64`.
The results match Rust's `Hasher` calls; `SipHasher13::new()` matches Rust's
`DefaultHasher`. `hash_path_like_rust(path)` returns what `DefaultHasher` gives
for a Unix `Path`.

The SipHash code is a port. See [NOTICE](NOTICE). `tools/sip_vectors.py` writes
its test vectors.
