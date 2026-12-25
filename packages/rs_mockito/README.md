# rs_mockito

An HTTP server for tests with the API of the Rust crate `mockito` 1.7, for programs made by
`shibac import`.

```shiba
use rs_mockito::Matcher
use rs_mockito::Server

#[test]
fn it_asks_for_the_user() {
    let mut server = Server::new()
    let mock = server.mock("GET", "/users").match_query(Matcher::UrlEncoded("id", "7"))
        .with_header("content-type", "application/json").with_body("{\"name\":\"Ann\"}").create()
    // .. a request to server.url() ..
    mock.assert()
}
```

There is no async: `Server::new_async`, `create_async`, `assert_async` and the others are the
calls without `_async`.

- `Server` with `new`, `new_with_opts`, `mock`, `url`, `host_with_port`, `socket_address` and
  `reset`, and the pool of them that `ServerGuard` gives them back to.
- `Mock` with all its `match_…`, `with_…` and `expect…` methods, `create`, `assert`,
  `matched` and `remove`. Dropping one leaves it on the server, as in the crate.
- `Matcher` with all its kinds, `BinaryBody`, and `Request` for the functions a mock is given.
- The same mock is chosen among several, a request without one gets a 501, and a failed
  `assert` says the same, colors on a terminal included (feature `color`).

A program that uses it needs `panic = "unwind"` in its profiles, as
[`rs_tokio`](../rs_tokio/README.md) does.

Differences from Rust:

- HTTP/1 only.
- Regular expressions are those of [`rs_regex`](../rs_regex/README.md).
- A JSON value in a message has its keys in the order they were given.
- A panic in a function of a mock, or a request whose body is not JSON where the matcher wants
  it, ends the connection, as in the crate. The mocks go on; there every later call panics.
- A mock without `create` is not logged.
- The `Debug` text of `Mock` and `Server` is short.

Left out, so a use of one does not compile: `with_body` of `Bytes`.
