# rs_pulldown_cmark

Markdown to events and HTML, with the API of the Rust crate `pulldown-cmark`
0.12 and its `html` feature, for programs made by `shibac import`. The source is
that crate's own, converted by `shibac import`; `tools/prepare.py` is what was
changed before.

```shiba
use rs_pulldown_cmark::{html, Event, Options, Parser, Tag}

fn main() {
    let text = "# Dogs\n\n- a *shiba*\n- [another](/akita)\n"
    for (event, range) in Parser::new_ext(text, Options::ENABLE_TABLES).into_offset_iter() {
        if let Event::Start(Tag::Link { dest_url, .. }) = event {
            println("{dest_url} at {}", range.start)
        }
    }
    let mut out = String::new()
    html::push_html(&mut out, Parser::new(text))
    print("{out}")
}
```

- `Parser` with every option of the crate, `into_offset_iter`, a callback for
  broken links, and `reference_definitions`.
- `Event`, `Tag`, `TagEnd`, `CowStr`, `TextMergeStream` and `TextMergeWithOffset`.
- `html::push_html`, `write_html_fmt` and `write_html_io`.

HTML in the Markdown is kept as it is, as in Rust: clean the result of a text
you do not trust. A few malformed texts make 0.12.2 panic, and this package too.

## Differences from Rust

- `write_html_fmt` and `write_html_io` take the writer as `&mut W`.
- A `CowStr` becomes a `String` with `into_string()`, not `into()`, and does not
  convert to or from `Cow<char>`, or to `Cow<str>`.
- A map with `CowStr` keys is asked with `get(&CowStr::from("a"))`, not `get("a")`.
- `CowStr::Boxed` holds a `String`, not a `Box<str>`.
- `Options` cannot be iterated, collected or extended, and has no `{:x}`, `{:X}`,
  `{:o}` or `{:b}`.
- A `Box<dyn BrokenLinkCallback>` is no callback; a `Box<dyn FnMut(..)>` is.
- The iterators are not `FusedIterator`, which shiba does not have.
- What a closure returns for a broken link is copied.
- `TextMergeStream` and `TextMergeWithOffset` have no `Debug`.
- The features `serde` and `simd` are left out.
