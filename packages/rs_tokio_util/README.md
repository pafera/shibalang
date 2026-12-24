# rs_tokio_util

The codecs of the Rust crate `tokio-util` 0.7 on [`rs_tokio`](../rs_tokio/README.md),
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
- `bytes` is [`rs_bytes`](../rs_bytes/README.md).

Differences from Rust: `Framed::split` is a method of its own, for a `TcpStream` and a
codec that can be cloned, and each half has a codec. Capacities are accepted and have
no effect. A message is an error when a length says it is longer than the limit, with
the text of `LengthDelimitedCodecError`.

Left out: `AnyDelimiterCodec`, `map_encoder` and `map_decoder`, `CancellationToken`,
`compat`, `io`, `sync` and `time`.
