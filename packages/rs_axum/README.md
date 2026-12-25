# rs_axum

A web server with the API of the Rust crate `axum` 0.8, on threads, for programs made by
`shibac import`. In a new program, use the package [`http`](../http/README.md).

```shiba
use rs_axum::Json
use rs_axum::Router
use rs_axum::extract::Path
use rs_axum::extract::State
use rs_axum::routing::get

#[derive(Clone)]
struct App { greeting: String }

fn hello(app: State<App>, name: Path<String>) -> Json<String> {
    Json(format("{} {}", app.0.greeting, name.0))
}

fn main() {
    let app = Router::new().route("/hello/{name}", get(hello)).with_state(App { greeting: "hi" })
    let listener = rs_tokio::net::TcpListener::bind("127.0.0.1:8080").unwrap()
    let _ = rs_axum::serve(listener, app).wait_task()
}
```

A handler, middleware or extractor is a function that waits and returns: `async` and `.await`
are gone. A handler takes up to 16 arguments; each but the last implements
`FromRequestParts`, the last may take the body with `FromRequest`. They run in order, and the
first that refuses the request answers it, with the crate's status and text.

- `Router` with `route`, `nest`, `merge`, `layer`, `route_layer`, `with_state`, `fallback`
  and the rest, the method routers, and `Handler`.
- Extractors: `State` with `FromRef`, `Path`, `Query`, `RawQuery`, `Form`, `Json`,
  `Extension`, `HeaderMap`, `Method`, `Uri`, `Bytes`, `String`, `Request`, `Multipart`,
  `ConnectInfo`, `OriginalUri`, `MatchedPath`, `NestedPath`, `DefaultBodyLimit`,
  `WebSocketUpgrade`, `Option` and `Result` of one, and one's own.
- Responses: `IntoResponse` and `IntoResponseParts` with tuples, `Html`, `Json`, `Redirect`,
  the `Markup` of [`rs_maud`](../rs_maud/README.md),
  `AppendHeaders`, `NoContent`, `Sse` with `KeepAlive`, and bodies of a stream.
- `middleware`: `from_fn`, `from_extractor`, `map_request`, `map_response`, each with a state
  too, and `Next`; `error_handling::HandleErrorLayer`.
- `serve` with `with_graceful_shutdown`, and `into_make_service_with_connect_info`.

A program that uses it needs `panic = "unwind"` in its profiles, as
[`rs_tokio`](../rs_tokio/README.md) does.

Differences from Rust:

- HTTP/1 only, and only on a `TcpListener`. Each connection has a thread, which reads the
  requests in turn. The limits are hyper's: 100 headers, and heads of about 400 KB.
- When the client goes away, the handler stops at its next wait. One that has not read the
  request's body to its end may go on.
- `Json` and `Form` read as shiba's `std::json` does. A body that is not JSON is always
  400, also where serde would have found a wrong type first and answered 422. A struct is
  not read from an array (422). A key that comes twice is refused only in the outermost
  object. Some texts are worded differently.
- A stream that fails ends the connection; the parts before it have been sent.
- A WebSocket answers a close frame at once, not when the handler reads on. Its read and
  write buffer sizes are ignored.
- A `Multipart` field's `text` knows UTF-8, UTF-16 and windows-1252, and answers 415 for
  another charset.
- Why an extractor refused a request is not logged.

Left out, so a use of one does not compile: `#[derive(FromRequest)]` and
`#[derive(FromRequestParts)]`, `Path` of tuples of more than 4 parts, services with an error
in a `MethodRouter`, bodies and streams that are polled, and `accept_unmasked_frames` and
`max_write_buffer_size` of a WebSocket. `shibac import` writes the impls of
`#[derive(FromRef)]`, and drops `#[debug_handler]`.
