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

Differences from Rust: `HeaderMap::iter` goes in the order of insertion,
`get_all` gives a `Vec`, and `Uri` has no `Authority` or `Scheme` types.
Left out: extensions, and the constants for header names and methods.
