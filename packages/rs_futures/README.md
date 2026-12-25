# rs_futures

The API of the Rust crate `futures` 0.3 on threads, for programs made by
`shibac import`. What waits there is a call that waits here; a future is a closure.

```shiba
use rs_futures::future::join_all

fn main() {
    let lengths = join_all(["a", "bcd"].iter().map(fn(text) { move fn() { text.len() } }))
    println("{lengths:?}")
}
```

- `Stream` with `wait_next`, and `StreamExt` with `next`, `collect`, `map`, `then`, `filter`,
  `filter_map`, `take`, `take_while`, `skip`, `chain`, `fuse`, `enumerate`, `inspect`, `fold`,
  `for_each`, `count`, `boxed` and `split`; a type can be `split` if it is `stream::Halves`.
- `TryStreamExt` with `try_next`, `try_collect`, `try_for_each`, `map_ok` and `map_err`.
- `stream::iter`, `once`, `empty`, `pending`, `unfold` and `try_unfold`.
- `Sink` and `SinkExt` with `send`, `feed`, `flush` and `close`.
- `future::join_all`, `future::BoxFuture` and `future::LocalBoxFuture`.

Left out: `poll_` methods, the combinators that make one future or sink of another or
run several futures of a stream at once, channels, executors and `select!`. A `Framed` of
[`rs_tokio_util`](../rs_tokio_util/README.md) has a `split` of its own.
