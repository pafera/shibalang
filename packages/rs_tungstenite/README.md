# rs_tungstenite

WebSockets over any stream that reads and writes, with the API of the Rust crate
`tungstenite` 0.27, for programs made by `shibac import`. In a new program, use
the `ws` module of [`http`](../http/README.md).

```shiba
use rs_tungstenite::Message
use std::net::TcpListener

fn main() {
    let listener = TcpListener::bind("127.0.0.1:9001").unwrap()
    let (stream, _) = listener.accept().unwrap()
    let mut ws = rs_tungstenite::accept(stream).unwrap()
    while let Ok(message) = ws.read() {
        if message.is_text() {
            ws.send(message).unwrap()
        }
    }
}
```

It has `accept`, `accept_hdr`, `client`, `WebSocket`, `Message`, `Error`, and the
modules `client`, `handshake`, `protocol`, `error` and `http`.

Differences from Rust:

- `Message` holds a `String` or a `Vec<u8>`, not `Utf8Bytes` or `Bytes`.
- A handshake on a non-blocking stream fails instead of giving
  `HandshakeError::Interrupted`.

Left out: `connect` and TLS (open the stream first), extensions, and raw frames.
