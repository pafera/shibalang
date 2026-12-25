# rs_md_5

`Md5` with the API of the Rust crate `md-5` 0.10, for programs made by `shibac import`,
where it keeps the name `md5`. MD5 is for old formats and checksums only: two texts with the
same hash are made in seconds. For anything else, use [`digest`](../digest/README.md).

```shiba
use rs_md_5::{Digest, Md5}

fn main() {
    let hash = Md5::digest("hello")
    assert_eq(std::encoding::hex::encode(&hash), "5d41402abc4b2a76b9719d911017c592")
}
```

`Digest` is that of [`rs_sha2`](../rs_sha2/README.md).

Differences from Rust: a hash is a plain array, `[u8; 16]`, so there
is no `{:x}` of it: use `hex::encode`.
