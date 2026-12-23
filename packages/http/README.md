# http

HTTP/1.1 in shiba: a blocking client for `http` and `https`, a server,
server-sent events and WebSockets.

```toml
[dependencies]
http = "0.3"
```

```shiba
use http::Request
use http::v2::Client
use std::sync::CancelToken

fn main() {
    let client = Client::new()
    let request = Request::get("https://example.com/")
    match client.send(&request, &CancelToken::new()) {
        Ok(mut response) => {
            let text = response.body.read_text(1 << 20).unwrap()
            println("{} {}", response.status, text.len())
        }
        Err(why) => println("failed: {why}")
    }
}
```

| module | what it holds |
|---|---|
| `http::v2` | the client to use: connection pool, typed errors, cancelling |
| `http::Client` | an older, simpler client: one connection per request, `String` errors |
| `http::sse` | reads server-sent events |
| `http::multipart` | builds form uploads |
| `http::connector` | proxies and control over which address is used |
| `http::server` | an HTTP server |
| `http::ws` | WebSocket client and server |

## Client

Clones of a `v2::Client` share one pool, and you can use them from any thread.
Set options with `Client::builder()`:

| option | default |
|---|---|
| `connect_timeout` | 10 s, including DNS, proxy and TLS |
| `first_byte_timeout` | 300 s from the request to the first byte of the response |
| `idle_timeout` | 60 s between two reads or writes |
| `total_timeout` | none |
| `max_idle_per_host`, `pool_idle_timeout` | 8 connections, 90 s |
| `max_redirects` | 10; with 0 you get the redirect response itself |
| `decode` | on: gzip and deflate bodies are unpacked |
| `max_head(bytes, fields)` | 64 KiB, 100 header fields |
| `header(name, value)` | a header for every request |
| `pinned(fingerprint)` | trust only the certificate with this SHA-256 |
| `connector`, `proxy_from_env` | direct connections |
| `strict_redirect_headers`, `allow_https_downgrade` | off |

`no_connect_timeout()`, `no_first_byte_timeout()`, `no_idle_timeout()` and
`no_total_timeout()` turn a timeout off.

Build a `Request` with `new(method, url)`, `get(url)` or `post(url)`, then
`header`, `sensitive_header`, `bearer`, `body(bytes)`,
`body_reader(reader, length)` or `multipart(&form)`. A request can also set its
own timeouts, `max_redirects` and `decode`. If `length` is `None`, the body is
sent in chunks.

`send` returns when the response headers are in. `Response` has `status`,
`version`, `headers`, `body`, `url` and `peer_fingerprint`. `body` implements
`io::Read` and has `read_all(cap)`, `read_text(cap)`, `set_limit`, `trailers`,
`error`, `discard` and `close`. Read a body to its end to reuse its connection.

### Cancelling

Call `cancel()` on the `CancelToken` from any thread. The request then stops at
once with `Cancelled`, even in the middle of connecting or reading.
`response.abort_handle()` returns a handle that stops only that body.

### Errors

`HttpError` has `kind`, `message`, `url`, `phase` and more. `kind` is `Dns`,
`Connect`, `Tls`, `Timeout`, `Reset`, `Proxy(status)`, `Protocol`, `TooLarge`,
`Cancelled` or `Invalid` (nothing was sent). `is_connect()`, `is_timeout()`,
`is_reset()`, `is_retryable()` and `is_cancelled()` group them.

The client itself repeats a request only if a reused connection failed before
any response and repeating is safe. It never repeats a `POST` that was written.

### Redirects

301, 302 and 303 turn a `POST` into a `GET`. 307 and 308 repeat the request.
When the scheme, host or port changes, credentials are dropped:
`Authorization`, `Cookie`, common API key headers and every
`sensitive_header`. A redirect from `https` to `http` is an error unless you
allow it. With `strict_redirect_headers(true)` none of your headers are
forwarded.

### Proxies and addresses

`proxy_from_env()` reads `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and
`NO_PROXY`. `ProxyConnector::new(url)` uses one proxy, and
`ProxyConnector::with_matcher(ProxyMatcher)` uses your own rules. Proxy URLs
start with `http://`, `https://`, `socks4://`, `socks4a://`, `socks5://` or
`socks5h://`. `sysproxy::system_proxies` reads the macOS proxy settings.

`Screened::new(check)` connects only to addresses that your function accepts.
Use it when users can choose the URL. `Fixed::new(addrs)` always connects to
the given addresses.

## Server-sent events

```shiba
use http::sse::EventReader
use http::sse::SseItem

fn main() {
    let stream = "event: tick\ndata: 1\n\n".as_bytes()
    let mut events = EventReader::new(stream)
    while let Some(item) = events.next().unwrap() {
        if let SseItem::Event(event) = item {
            println("{}: {}", event.event, event.data)
        }
    }
}
```

`EventReader::new(reader)` takes any `io::Read`, such as a response body. One
event may be up to 16 MiB; `with_limit` changes that. `advance()`, with
`event_type()` and `data()`, reads without allocating.

## Server

```shiba
use http::server::Request
use http::server::Response
use http::server::Server
use std::sync::Arc
use std::sync::CancelToken

fn main() {
    let server = Server::bind("127.0.0.1:8080").unwrap()
    let stop = CancelToken::new()
    let handler = Arc::new(fn(r: &Request) -> Response {
        Response::text(&format("{} {}", r.method, r.route()))
    })
    server.serve(handler, &stop).unwrap()
}
```

Port 0 picks a free port; `local_addr()` tells you which. Cancel the token to
stop the server. The handler runs on a worker thread, after the whole body has
been read.

`limits(Limits)` sets `workers` (8), `max_connections` (256), `idle` (60 s),
`head_bytes` (16 KiB) and `body_bytes` (8 MiB). `admit` can answer a request
before the handler runs. Bad requests get a 4xx or 505 response and the
connection is closed. The server has no TLS of its own.

## WebSocket

On the server, `ws::accept(request, on_open)` returns the response that starts
a WebSocket. On the client, `ws::connect("ws://host:port/path", &[])` returns
one. `WebSocket` has `recv() -> Result<Message, WsError>`, `send_text`,
`send_binary`, `close(code, reason)` and `writer()` for sending from another
thread. `Message` is `Text`, `Binary` or `Close`. Pings are answered for you.
An open WebSocket keeps its server worker busy. A message may be up to 64 MiB;
`limits` changes that.

## Limits

- HTTP/1.1 only. No HTTP/2, no cookies, no brotli.
- WebSocket clients connect to `ws://` only, not `wss://`.
- Host names must be ASCII. There is no IDNA conversion.
- A URL that contains a user name or password is refused.

## Native libraries

The package uses [`tls`](../tls/README.md), so it needs OpenSSL 3 to build.

Part of the proxy code comes from another project. See [NOTICE](NOTICE).
