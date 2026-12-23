# html2text

Turns HTML into wrapped plain text, with tables, lists, links and quotes. It is
a port of the Rust crate html2text 0.16.7 without its `css` features, and gives
the same text.

```toml
[dependencies]
html2text = "0.1"
```

```shiba
fn main() {
    let page = "<h1>Title</h1><p>Some <b>bold</b> text.</p>"
    print("{}", html2text::from_read(page.as_bytes(), 80).unwrap())
}
```

| item | what it does |
|---|---|
| `from_read(&[u8], width) -> Result<String, Error>` | HTML to text at most `width` columns wide |
| `from_read_with_decorator(&[u8], width, decorator)` | the same, with your own markers |
| `parse(&[u8]) -> Result<RenderTree, Error>` | the tree that is laid out; it prints with `{}` |
| `plain()`, `plain_no_decorate()`, `with_decorator(d)` | start a `Config` |
| `Config::string_from_read(&[u8], width)`, `lines_from_read` | text or lines with that config |
| `Config::do_parse`, `render_to_string`, `render_to_lines` | the same in two steps |
| `TextDecorator`, `PlainDecorator`, `TrivialDecorator` | the markers for links, bold text, headers and lists |

`Config` options: `do_decorate`, `link_footnotes`, `raw_mode`,
`max_wrap_width`, `min_wrap_width`, `allow_width_overflow`, `pad_block_width`,
`no_table_borders`, `no_link_wrapping`, `unicode_strikeout` and
`empty_img_mode`.

`Error::TooNarrow` means the text cannot fit in `width`. Input that is not
UTF-8 is repaired, not refused.

## Limits

- No CSS and no annotated (rich) output.
- `rowspan="0"` returns `Error::Panic`. The crate panics there.

## Development

The files in `fixtures/` come from the real crate. The programs in `tools/`
write them; each one says how to run it. `tools/port_tests.py` writes
`src/ported_tests.shiba` from the crate's own tests. The variables
`SHIBA_HTML_CORPUS`, `SHIBA_H2T_CORPUS`, `SHIBA_H2T_FRESH` and
`SHIBA_H2T_FRESH_TEXT` name extra test data made by those programs.

This package is a port. See [NOTICE](NOTICE).
