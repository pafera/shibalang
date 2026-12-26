# rs_reqwest

An HTTP client with the API of the Rust crate `reqwest` 0.12, for programs made by
`shibac import`. In a new program, use the package [`http`](../http/README.md).

```shiba
use std::time::Duration

use rs_reqwest::Client

fn main() -> Result<(), rs_reqwest::Error> {
    let client = Client::builder().timeout(Duration::from_secs(10)).build()?
    let response = client.get("https://example.com/").query(&[("q", "shiba")]).send()?
        .error_for_status()?
    println("{} {}", response.status(), response.text()?)
    Ok(())
}
```

There is no async: `send`, `text`, `json`, `bytes` and `chunk` wait. A `timeout`, `select` or
`abort` of [`rs_tokio`](../rs_tokio/README.md) ends the wait and closes the connection, and
so does dropping a response that is not read to its end.

- `Client` and `ClientBuilder`: `timeout`, `connect_timeout`, `read_timeout`, `redirect`,
  `gzip`, `deflate`, `user_agent`, `default_headers`, `proxy`, `no_proxy`, `referer`,
  `https_only`, `resolve`, `dns_resolver` with `dns::Resolve`, `tcp_keepalive` (not on
  Windows), the size and the timeout of the pool; `get` and the other methods,
  `request`, `execute`.
- `RequestBuilder` and `Request`: `header`, `headers`, `basic_auth`, `bearer_auth`, `query`,
  `form`, `json`, `multipart`, `body`, `timeout`, `version`, `build`, `try_clone`.
- `Response`: `status`, `headers`, `url`, `remote_addr`, `content_length`, `text`,
  `text_with_charset`, `json`, `bytes`, `chunk`, `bytes_stream`, `error_for_status` and
  `error_for_status_ref`.
- `Error` with all its `is_…` methods, the texts of the crate, and the errors of the layers
  below as its sources.
- `redirect::Policy`, `Proxy` and `NoProxy`, `multipart::{Form, Part}`, `Body` with
  `wrap_stream`, `blocking`, `Url` of [`rs_url`](../rs_url/README.md), and the types of [`rs_http`](../rs_http/README.md).
- The features `blocking`, `deflate`, `gzip`, `json`, `multipart` and `stream`, as in the
  crate. The proxies of the environment and of macOS are used unless `no_proxy` is called.

A program that uses it needs `panic = "unwind"` in its profiles, as `rs_tokio` does.

Differences from Rust:

- HTTP/1.1 only, also with a server that knows HTTP/2.
- Certificates are checked by the package [`tls`](../tls/README.md), with the roots of the
  system, whatever TLS feature the program names, and always: `danger_accept_invalid_certs(true)`
  makes `build` fail. The texts of TLS errors differ.
- A header that a redirect to another host drops (`authorization`, `cookie`,
  `proxy-authorization`) stays dropped. In the crate it comes back at the next redirect that
  stays on that other host. They are also dropped from https to http on the same port, where
  the crate keeps them.
- A connection with bytes nobody asked for is closed, not used again.
- In the names and file names of a form, `"`, CR and LF are `%22`, `%0D` and `%0A`. The crate
  puts a backslash before them in a file name, and leaves them in a name with
  `percent_encode_noop`.
- While a body is being sent, only an answer with a status from 300 ends the sending. Another
  answer is returned when the body is out.
- `connect_timeout` covers the TLS handshake and all addresses of the host, as in the crate,
  but the addresses are tried in turn, not side by side.
- `Url` is that of [`rs_url`](../rs_url/README.md): a host with letters outside ASCII is an
  error.
- `text` knows UTF-8, UTF-16, windows-1252 and latin1; another charset is a decoding error,
  not text with the wrong letters.
- `json` and `form` go through `std::json`: the keys of a map may come in another order,
  the errors of a wrong document may name another place, and a map's keys are `String`s.
- The `Debug` text of an `io::Error` or `http::Error` inside an error is shiba's.
- `blocking` has the same `Request`, `Response` and `Body` as the rest, and may also be used
  in a task.
- `use_rustls_tls` and `http1_only` have no effect.

Left out, so a use of one does not compile: HTTP/2 and HTTP/3 settings, the features
`brotli`, `cookies`, `hickory-dns`, `socks` and `zstd`, certificates and identities of the
program's own, anything that turns off the check of certificates, `Response::upgrade`, `Body::wrap`,
`connector_layer`, `dns_resolver`, `local_address`, `interface` and `tcp_keepalive`. A
SOCKS proxy in the environment is an error of the request, never a direct connection.
