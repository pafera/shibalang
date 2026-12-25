# rs_url

The API of the Rust crate `url` 2, for programs made by `shibac import`. It reads
URLs as browsers do, by the rules of the [URL Standard](https://url.spec.whatwg.org/).

```shiba
use rs_url::Url

fn main() {
    let base = Url::parse("https://example.com/docs/intro").unwrap()
    let mut url = base.join("../search").unwrap()
    url.query_pairs_mut().append_pair("q", "a b")
    // https://example.com/search?q=a+b
    println("{url}")
}
```

The package has `Url`, `Host`, `Origin`, `ParseError` and `form_urlencoded`. Results
and messages are the same as in Rust, except:

- A domain with letters outside ASCII is an `IdnaError`: write its `xn--` form.
  That form is not checked.
- After `set_path("//a")` a URL without a host is `foo:/.//a`, which parses to the same
  URL again. Rust writes `foo://a`, where `a` is a host.
- `set_path("?a/b")` on such a URL is `foo:///%3Fa/b`, where Rust leaves the path empty.

Left out: `Position` and slices by it, `make_relative`, `options`, `socket_addrs`,
and file paths of Windows. For new programs shiba's own [`url`](../url/README.md) is
smaller.
