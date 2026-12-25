# rs_tokio_stream

The API of the Rust crate `tokio-stream` 0.1 on [`rs_tokio`](../rs_tokio/README.md), for
programs made by `shibac import`. The `Stream` trait is that of
[`rs_futures`](../rs_futures/README.md).

```shiba
use rs_tokio::spawn
use rs_tokio::sync::mpsc
use rs_tokio_stream::StreamExt
use rs_tokio_stream::wrappers::ReceiverStream

fn main() {
    let (tx, rx) = mpsc::channel(4)
    let _ = spawn(
        move fn() {
            for n in 0..3 {
                let _ = tx.send(n)
            }
        },
    )
    let mut doubled = ReceiverStream::new(rx).map(fn(n: i64) { n * 2 })
    while let Some(n) = doubled.next() {
        println("{n}")
    }
}
```

- `StreamExt`: `next`, `try_next`, `map`, `map_while`, `then`, `filter`, `filter_map`, `fuse`,
  `take`, `take_while`, `skip`, `skip_while`, `chain`, `merge`, `all`, `any`, `fold`, `collect`,
  `peekable`, `timeout`, `timeout_repeating`, `throttle`, `chunks_timeout`.
- `iter`, `once`, `empty`, `pending`.
- `wrappers`: `ReceiverStream`, `UnboundedReceiverStream`, `BroadcastStream`, `WatchStream`,
  `IntervalStream`, `LinesStream`, `SplitStream`, `ReadDirStream`, `TcpListenerStream`,
  `SignalStream` (Unix).

Differences from Rust:

- The closure of `then` waits when the item is asked for. If a `select!` or `timeout`, also that
  of `StreamExt::timeout`, stops that wait, the item is lost; Rust keeps the future.
- What is given to `merge` and `timeout_repeating` has to be `Send`: each wait for both takes a
  thread for each.
- `collect` takes any collection of `std`.

Left out: `StreamMap`, `StreamNotifyClose`, `size_hint`, `FromStream` and the wrappers of Unix
sockets and Windows signals. A use of one does not compile.
