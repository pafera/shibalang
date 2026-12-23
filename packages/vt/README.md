# vt

Reads the output of a terminal program and keeps the screen it would show. It
is a port of the Rust crate `vt100` 0.15.2 and gives the same screen.

```toml
[dependencies]
vt = "0.1"
```

```shiba
use vt::Parser

fn main() {
    let mut parser = Parser::new(24, 80, 0)
    parser.process(b"one\r\n\x1b[31mtwo\x1b[m")
    println("{}", parser.screen().contents())
    println("{:?}", parser.screen().cursor_position())   // (1, 3)
}
```

## Parser

| method | what it does |
|---|---|
| `Parser::new(rows, cols, scrollback_len)` | a blank screen that keeps `scrollback_len` lines of history |
| `Parser::default()` | 24 rows, 80 columns, no history |
| `process(&[u8])` | reads output; you can split it anywhere |
| `set_size(rows, cols)` | changes the size; long lines are cut, not wrapped again |
| `set_scrollback(rows)` | shows the screen as it was `rows` lines earlier |
| `screen() -> &Screen` | the screen now; clone it to keep a copy |

## Screen

| method | what it returns |
|---|---|
| `size()`, `cursor_position()` | rows and columns, from 0 |
| `contents() -> String` | the text, without spaces at line ends or blank lines at the end |
| `rows(start, width) -> Vec<String>` | each row, cut to `width` columns from `start` |
| `contents_between(row, col, end_row, end_col) -> String` | the text between two positions |
| `cell(row, col) -> Option<&Cell>` | one cell |
| `row_wrapped(row)` | whether the row continues on the next one |
| `state_formatted() -> Vec<u8>` | output that draws this screen again, with modes and title |
| `contents_formatted() -> Vec<u8>` | the same, without most modes and without the title |
| `alternate_screen`, `application_keypad`, `application_cursor`, `hide_cursor`, `bracketed_paste` | modes |
| `mouse_protocol_mode`, `mouse_protocol_encoding` | mouse modes |
| `title`, `icon_name` | names set by the program |
| `audible_bell_count`, `visual_bell_count`, `errors` | counters |
| `fgcolor`, `bgcolor`, `bold`, `italic`, `underline`, `inverse` | the style for the next text |
| `scrollback` | how far back the view is |

## Cell

| method | what it returns |
|---|---|
| `contents() -> String`, `has_contents()` | the character with its accents; empty for a blank cell |
| `is_wide()`, `is_wide_continuation()` | the first and second half of a wide character |
| `fgcolor`, `bgcolor` | `Color::Default`, `Idx(n)` or `Rgb(r, g, b)` |
| `bold`, `italic`, `underline`, `inverse` | the style |

## Limits

- `state_formatted` does not switch to the alternate screen. It draws the
  screen that is showing.
- The functions of `vt100` that return the difference between two screens are
  missing.
- No images (sixel), and no other character sets.
- Character widths come from `unicode_width`, which is newer than the table in
  `vt100`. A few rare characters can have another width.

This package is a port. See [NOTICE](NOTICE).
