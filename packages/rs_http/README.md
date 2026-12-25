# rs_http

The types of the Rust crate `http` 1, for programs made by `shibac import`:
`Request`, `Response`, `HeaderMap`, `HeaderName`, `HeaderValue`, `StatusCode`,
`Method` and `Uri`. They hold data and do no I/O; for that, use the package
[`http`](../http/README.md).

```shiba
use rs_http::Response

fn main() {
    let response = Response::builder().status(404).header("x-a", "1").body("none").unwrap()
    println("{}", response.status())    // 404 Not Found
}
```

Differences from Rust: a name in a `HeaderMap` is anything that is an `AsRef<str>`, and a
`HeaderValue` holds its own bytes.
