# rs_ammonia

An HTML filter against cross-site scripting, with the API of the Rust crate `ammonia` 4, for
programs made by `shibac import`. It keeps the tags, attributes and URLs that are allowed, and
gives HTML that a browser reads as this parser did.

```shiba
use rs_ammonia::{Builder, clean}

fn main() {
    let html = "<b onclick=evil()>Hi</b><script>evil()</script> <a href=javascript:evil()>x</a>"
    assert_eq(clean(html), "<b>Hi</b> <a rel=\"noopener noreferrer\">x</a>")
    let mut builder = Builder::default()
    builder.add_tags(["section"]).rm_tags(["b"]).link_rel(None)
    println("{}", builder.clean("<section><b>Hi</b></section>"))
}
```

The parser is [`html`](../html/README.md), with the rules of html5ever 0.40 that ammonia 4.2.7
uses, and URLs are read by [`rs_url`](../rs_url/README.md). On two million inputs made of known
attacks, html5lib's tests and random tags, under random settings, the results are those of the
crate, except for the first two points below.

Differences from Rust:

- A link to a host with letters outside ASCII, such as `https://bücher.example/`, loses its
  `href`. Its `xn--` form is kept, except for the rare ones that
  [`rs_url`](../rs_url/README.md) refuses.
- `clean_from_reader` keeps a U+FEFF that is not at the start of the text. Rust drops one at the
  start of each read.
- There is no `filter_style_properties`. Without it, do not allow `style`, as in Rust.
- The two names that an `AttributeFilter` of your own type gets have the lifetime of the value.
