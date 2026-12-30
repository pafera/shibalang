# rs_tower_http

Layers and services for HTTP with the API of the Rust crate `tower-http` 0.6, on threads,
for programs made by `shibac import`. They go around the routes of
[`rs_axum`](../rs_axum/README.md).

```shiba
use rs_axum::Router
use rs_axum::routing::get
use rs_tower_http::compression::CompressionLayer
use rs_tower_http::services::ServeDir

fn main() {
    let app: Router = Router::new().route("/", get(fn() { "hello" })).nest_service(
        "/files",
        ServeDir::new("public"),
    ).layer(CompressionLayer::new())
    let listener = rs_tokio::net::TcpListener::bind("127.0.0.1:8080").unwrap()
    let _ = rs_axum::serve(listener, app).wait_task()
}
```

| module | what is there |
|---|---|
| `catch_panic` | `CatchPanicLayer` with `new` and `custom` |
| `compression` | `CompressionLayer` with gzip, deflate and brotli, and the predicates |
| `cors` | `CorsLayer` with every setting |
| `decompression` | `RequestDecompressionLayer` for gzip and deflate |
| `services` | `ServeDir` and `ServeFile`, with ranges, dates, compressed files and fallbacks |
| `set_status` | `SetStatusLayer` |
| `timeout` | `TimeoutLayer`, and the limits on each part of a body |
| `trace` | `TraceLayer`, for HTTP |

Differences from Rust:

- The bodies a layer makes are all of the type `rs_axum::body::Body`.
- A panic handler always gets a `String`, also for `panic!("text")`. `shibac import` writes
  its `downcast_ref::<&str>()` as `downcast_ref::<String>()`.
- A request that is over its time stops at its next wait: a handler that only computes is
  not stopped.
- The compressed bytes are others than the crate's, and so is what `CompressionLevel`
  means for brotli, which has levels 0 to 6 here. gzip, deflate and brotli are all on in
  `CompressionLayer::new()`, whichever features the crate was built with.
- Bytes after the end of a compressed request body are ignored.
- `accept-encoding` in a 415 answer names only `gzip` and `deflate`.
- `ServeDir` with compressed files on sends `vary: accept-encoding` with its own GET and HEAD
  answers; the crate sends none. A fallback's answers stay as they are.
- `ServeDir` never looks for `a` when `a.js` is missing: it sends `a.js.gz`, if the client
  takes that, or 404. With compressed files on, the crate looks for `a` and `a.gz` if the
  client names `identity` in `accept-encoding`.
- `TraceLayer` sends events, but makes no span: `make_span_with` is called, and nothing
  records what it gives.

Left out, so a use of one does not compile: zstd (a client that takes only that gets
the response as it is), brotli request bodies, `DecompressionLayer` for clients, gRPC,
classifiers of one's own, and the other modules of the crate, such as `limit`,
`set_header`, `request_id`, `auth` and `normalize_path`.

The media types are those of the crate `mime_guess` 2.0.5.
