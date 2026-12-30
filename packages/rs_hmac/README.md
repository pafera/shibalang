# rs_hmac

`Hmac` with the API of the Rust crate `hmac` 0.12, for programs made by
`shibac import`. In a new program, use [`digest`](../digest/README.md).

```shiba
use rs_hmac::{Hmac, Mac}
use rs_sha2::Sha256

fn main() {
    let mut mac = Hmac::<Sha256>::new_from_slice(b"key").unwrap()
    mac.update(b"message")
    let code = mac.finalize().into_bytes()
    println("{code:?}")

    let mac = Hmac::<Sha256>::new_from_slice(b"key").unwrap().chain_update("message")
    println("{:?}", mac.verify_slice(&code))
}
```

- `Hmac<D>` for each hash with the `Digest` of [`rs_sha2`](../rs_sha2/README.md): SHA-1
  and each SHA-2 that is there.
- `Mac` has `new_from_slice`, `update`, `chain_update`, `finalize`, `finalize_reset`,
  `reset`, `verify`, `verify_slice`, `verify_truncated_left`, `verify_truncated_right`
  and the forms of `verify` that reset.

Time does not depend on the key's or the message's bytes, only on their lengths, nor on
where a wrong code differs.

## Differences from Rust

- A code is a plain array, such as `[u8; 32]`, and `CtOutput` names the array, not the `Mac`.
- There is no `Mac::new`, which takes a key as long as a block; `new_from_slice` takes any.
- There is no `KeyInit`, `write_alg_name` or `generate_key`.
- `InvalidLength`, `MacError` and `CtOutput` are in `rs_hmac` itself; it has no module `digest`.
