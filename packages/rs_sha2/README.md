# rs_sha2

`Sha256` and `Sha512` with the API of the Rust crate `sha2`, for programs made by
`shibac import`. In a new program, use [`digest`](../digest/README.md).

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

- A hash is a plain array, `[u8; 32]` or `[u8; 64]`: `{:x}` does not write it, and code for
  any `D: Digest` reads `D::Output` with `as_ref()`.
- There is no module `digest` to import `KeyInit`, `InvalidLength` and the like from.
- `update` takes `&*bytes` for a `Box<[u8]>`.
- Left out: `finalize_into`, SHA-224, SHA-384 and SHA-512/256.
