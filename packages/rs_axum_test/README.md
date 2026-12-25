# rs_axum_test

Send requests to an [`rs_axum`](../rs_axum/README.md) app in a test and check the answers, with
the API of the Rust crate `axum-test` 20, for programs made by `shibac import`.

```shiba
use rs_axum::Router
use rs_axum::routing::get
use rs_axum_test::TestServer

#[test]
fn it_says_hello() {
    let app = Router::new().route("/hello", get(fn() { "Hello!" }))
    let server = TestServer::new(app)
    let response = server.get("/hello").wait_task()
    response.assert_status_ok()
    response.assert_text("Hello!")
}
```

There is no async: a `TestRequest` is sent by `wait_task`, which the importer writes for its
`.await`. The methods of a `TestWebSocket` wait when called.

- `TestServer`, `TestServerBuilder` and `TestServerConfig`: the mock transport, which needs no
  port, and HTTP on a random or a given one. Saved cookies, the default content type, and headers,
  cookies and query parameters for all requests.
- `TestRequest` with JSON, forms, text, bytes, files and `multipart`, and `expect_success` and
  `expect_failure`.
- `TestResponse` with its `assert_…` methods. A failed one says the same as in the crate.
- Feature `ws`: `get_websocket`, `into_websocket` and `TestWebSocket`, which need the HTTP
  transport, as in the crate.

A program that uses it needs `panic = "unwind"` in its profiles, as
[`rs_tokio`](../rs_tokio/README.md) does.

Differences from Rust:

- The lines that differ in a failed comparison have no colors.
- The texts of JSON errors are those of `std::json`, where `1` and `1.0` are the same number:
  `assert_json` of values that differ only so does not fail.
- A failed JSON check of a `TestWebSocket` says what differs, where the crate shows the `Debug`
  text of its error.
- `HttpIpPort` and `new_random_port` do not reserve the port for other tests.
- `WsMessage` holds a `String` or a `Vec<u8>`.
- `into_future` gives a boxed closure.

As in the crate, a name or file name in a `MultipartForm` goes into the body as it is: do not
take one from input that is not trusted.

Left out, so a use of one does not compile: YAML, MessagePack, `axum-extra`'s typed routes, apps
of `actix-web`, the `reqwest` transport, and the checks of `expect_json`.
