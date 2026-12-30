# rs_sha2

`Sha224`, `Sha256`, `Sha384`, `Sha512` and `Sha512256` with the API of the Rust crate `sha2`, for
programs made by `shibac import`. In a new program, use [`digest`](../digest/README.md).

```shiba
use rs_sha2::Digest
use rs_sha2::Sha256

fn main() {
    let mut hasher = Sha256::new()
    hasher.update("hello")
    println("{:?}", hasher.finalize())
}
```

`Digest` has `new`, `new_with_prefix`, `update`, `chain_update`, `finalize`,
`finalize_reset`, `reset`, `digest` and `output_size`. [`rs_sha1`](../rs_sha1/README.md) and
[`rs_hmac`](../rs_hmac/README.md) use the same trait.

A hasher is also an `std::io::Write`, so `std::io::copy` hashes a file.

## Differences from Rust

- A hash is a plain array, `[u8; 32]` for `Sha256`: `{:x}` does not write it, and code for
  any `D: Digest` reads `D::Output` with `as_ref()`.
- `Sha512_256` is `Sha512256`, for shiba's casing rule.
- There is no module `digest` to import `KeyInit`, `InvalidLength` and the like from.
- `update` takes `&*bytes` for a `Box<[u8]>`.
- Left out: `finalize_into` and SHA-512/224.
