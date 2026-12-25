# rs_tokio_util

`codec`, `io`, `sync` and `task` of the Rust crate `tokio-util` 0.7 on [`rs_tokio`](../rs_tokio/README.md),
for programs made by `shibac import`.

```shiba
use rs_bytes::Bytes
use rs_futures::SinkExt
use rs_futures::StreamExt
use rs_tokio::net::TcpStream
use rs_tokio_util::codec::Framed
use rs_tokio_util::codec::LengthDelimitedCodec

fn ask(address: &str) -> std::io::Result<()> {
    let mut framed = Framed::new(TcpStream::connect(address)?, LengthDelimitedCodec::new())
    framed.send(Bytes::from("ping"))?
    if let Some(answer) = framed.next() {
        println("{:?}", answer?)
    }
    Ok(())
}
```

- `codec::Framed`, `FramedRead` and `FramedWrite` over any `AsyncRead` and
  `AsyncWrite`, for your own `Decoder` and `Encoder` too.
- `LengthDelimitedCodec` with its builder, `LinesCodec`, `BytesCodec`.
- `sync::CancellationToken` with its children and guards. `run_until_cancelled` takes a
  closure.
- `task::TaskTracker`, whose `spawn` and `track_future` take closures.
- `io::ReaderStream` and `io::StreamReader`.
- `bytes` is [`rs_bytes`](../rs_bytes/README.md).

Differences from Rust: `Framed::split` is a method of its own, for a `TcpStream` and a
codec that can be cloned, and each half has a codec. Capacities are accepted and have
no effect. A message is an error when a length says it is longer than the limit, with
the text of `LengthDelimitedCodecError`.

What `run_until_cancelled` is given has to be `Send`. `{:?}` of a `TaskTracker` shows only its
type. `TaskTracker::track_future` gives a boxed closure.

Left out: `AnyDelimiterCodec`, `map_encoder` and `map_decoder`, `compat`, `time`, `net`,
`future`, `task::JoinMap`, `AbortOnDropHandle` and `LocalPoolHandle`, `sync::PollSender`,
`PollSemaphore` and `ReusableBoxFuture`, and the rest of `io`. A use of one does not compile.
