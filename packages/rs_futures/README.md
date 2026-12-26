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
- `buffered` and `buffer_unordered` on what `stream::iter` gives, also after `map` or
  `enumerate`. They run rounds of that many futures: the next round starts when all of one
  are done, not when one is. When a `select!` or `timeout` stops the wait, the round that
  runs is lost: Rust goes on with it at the next `next`. `shibac import` reports both.
- `TryStreamExt` with `try_next`, `try_collect`, `try_for_each`, `map_ok` and `map_err`.
- `stream::iter`, `once`, `empty`, `pending`, `unfold` and `try_unfold`.
- `Sink` and `SinkExt` with `send`, `feed`, `flush` and `close`.
- `future::join_all`, `future::try_join_all`, `future::BoxFuture` and `future::LocalBoxFuture`.

In Rust a stream made by `then`, `filter`, `filter_map`, `take_while` or `unfold` keeps the
future of its closure when a `select!` or `timeout` stops the wait, and goes on with it at the
next `next`. Here that work is over: the item is lost, and an `unfold` has ended.
`shibac import` reports such a closure. Let the closure not wait, or give the stream a task of
its own and a channel.

Left out: `poll_` methods, the combinators that make one future or sink of another, channels, executors and `select!`. A `Framed` of
[`rs_tokio_util`](../rs_tokio_util/README.md) has a `split` of its own.
