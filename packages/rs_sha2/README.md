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

`Digest` has `new`, `update`, `finalize` and `digest`.

Differences from Rust: a hash is a plain array, `[u8; 32]` or `[u8; 64]`.

Left out: `chain_update`, `finalize_reset`, SHA-224, SHA-384 and SHA-512/256.
