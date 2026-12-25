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

- `Stream` with `wait_next`, `StreamExt` with `next` and `collect`, `TryStreamExt` with
  `try_next` and `try_collect`.
- `Sink` and `SinkExt` with `send`, `feed`, `flush` and `close`.
- `future::join_all`, `future::BoxFuture` and `future::LocalBoxFuture`.

Left out: `poll_` methods, the combinators that make one future, stream or sink of
another, channels, executors, `select!` and `StreamExt::split`. A `Framed` of
[`rs_tokio_util`](../rs_tokio_util/README.md) has a `split` of its own.
