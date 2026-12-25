# rs_memchr

Byte and substring search with the API of the Rust crate `memchr` 2, for programs
made by `shibac import`.

```shiba
use rs_memchr::{memchr_iter, memmem}

fn main() {
    let text = b"foo bar foo"
    println("{:?}", memchr_iter(b'o', text).collect::<Vec<usize>>())
    let finder = memmem::Finder::new("foo")
    println("{:?} {:?}", finder.find(text), memmem::rfind(text, b"foo"))
}
```

- `memchr`, `memchr2`, `memchr3`, `memrchr`, `memrchr2`, `memrchr3` and their iterators.
- `memmem`: `find`, `rfind`, `find_iter`, `rfind_iter`, `Finder`, `FinderRev` and
  `FinderBuilder`. As in Rust, a search takes at most linear time.

## Differences from Rust

- Only `memchr` and `memmem::find` look at many bytes at once; the others look at one
  at a time and are slower.
- `memmem::FindIter` and `FindRevIter` have one lifetime, for the haystack and the needle.
  So `into_owned` does not let one outlive the needle it was made with.
- A needle is anything that is a `memmem::Needle`: text, bytes, arrays, `Vec<u8>`,
  `String`, `Cow<[u8]>`, `Box<[u8]>`.
- `FinderBuilder` takes a `Prefilter` and does nothing with it. It has no rankers.
- A search that compares too much takes 8 bytes of memory for each byte of the needle.
- The module `arch` is left out.
