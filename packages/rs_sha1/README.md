# rs_sha1

`Sha1` with the API of the Rust crate `sha1` 0.10, for programs made by
`shibac import`. In a new program, use [`digest`](../digest/README.md), and SHA-1 only for
a format that asks for it: its collisions are cheap to make.

```shiba
use rs_sha1::{Digest, Sha1}

fn main() {
    let hash = Sha1::digest("hello")
    println("{hash:?}")
}
```

`Digest` is that of [`rs_sha2`](../rs_sha2/README.md).

Differences from Rust: a hash is a plain array, `[u8; 20]`.
