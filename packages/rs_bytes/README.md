# rs_bytes

Buffers of bytes with the API of the Rust crate `bytes` 1, for programs made by
`shibac import`.

```shiba
use rs_bytes::Buf
use rs_bytes::BufMut
use rs_bytes::BytesMut

fn main() {
    let mut out = BytesMut::new()
    out.put_u32(5)
    out.put_slice(b"hello")
    let mut message = out.freeze()
    let length = message.get_u32()
    println("{length} {message:?}")
}
```

- `Bytes`: a clone, `slice`, `split_to` and `split_off` share the bytes.
- `BytesMut`: append at the end, take from the front, `freeze` to a `Bytes`.
- `Buf` and `BufMut`: numbers of 1 to 8 bytes, the highest byte first, and
  `get_uint_le` and `put_uint_le`.

Differences from Rust: `BytesMut::split_to` and `split_off` copy the smaller piece
unless they take everything. Left out: the other `_le` and `_ne` methods, `Chain`,
`Take`, `UninitSlice`, `chunk_mut` and custom vtables.
