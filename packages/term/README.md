# term

Building blocks for terminal programs: styled text, layout, widgets, keyboard
and mouse input, and drawing that writes only what changed.

```toml
[dependencies]
term = "0.1"
```

```shiba
use term::Block
use term::Buffer
use term::Color
use term::Paragraph
use term::Rect
use term::Style
use term::Terminal
use term::TestBackend

fn main() {
    // Use `StdoutBackend::new(1)` for a real terminal.
    let mut terminal = Terminal::new(TestBackend::new(20, 3))
    terminal.draw(fn(frame) {
        let text = Paragraph::new("hello").block(Block::bordered().title("demo"))
        frame.render_widget(text.style(Style::new().fg(Color::Red)), frame.area())
    }).unwrap()
}
```

The package does not switch the terminal to raw mode or read from it. Use
`std::io::tty` for that and pass the bytes to `Input`.

## Terminal

| item | what it does |
|---|---|
| `Terminal::new(backend)` | uses the whole screen |
| `Terminal::with_options(backend, TerminalOptions::new(viewport))` | `Viewport::Fullscreen`, `Inline(rows)` or `Fixed(rect)` |
| `draw(f)` | calls `f` with a `Frame`, then writes the changes |
| `insert_before(height, f)` | inline only: draws lines above the viewport, into the scroll history |
| `clear`, `resize`, `autoresize`, `show_cursor`, `hide_cursor`, `set_cursor_position` | control the terminal |
| `Frame` | `area`, `render_widget`, `render_stateful_widget`, `set_cursor_position` |
| `StdoutBackend::new(fd)`, `TestBackend` | write to a terminal, or to memory for tests |
| `Backend` | the trait to implement for another output |

## Text, style and widgets

| item | what it does |
|---|---|
| `Style` | `fg`, `bg`, `add_modifier`, `remove_modifier`, `patch` |
| `Modifier` | `BOLD`, `DIM`, `ITALIC`, `UNDERLINED`, `REVERSED` and more |
| `Span`, `Line`, `Text` | styled text: a piece, a line, many lines |
| `Block`, `Borders` | borders and titles |
| `Paragraph` | text with alignment and scrolling; it does not wrap |
| `List`, `ListState`, `Table`, `TableState` | lists and tables with a selected row |
| `Clear` | blanks an area |
| `Widget`, `StatefulWidget` | the traits to implement for your own |
| `FilteredList` | the state of a list with a search box |

## Layout

| item | what it does |
|---|---|
| `Rect::new(x, y, width, height)` | an area; `inner`, `union`, `intersection`, `contains` |
| `Layout::vertical(constraints)`, `horizontal(constraints)` | splits an area; `.margin(n)`, `.split(area) -> Vec<Rect>` |
| `Constraint` | `Length`, `Min`, `Max`, `Percentage`, `Ratio` or `Fill` |

The sizes are the same as in ratatui. In rare cases with no exact answer,
ratatui itself can vary from run to run, and this package always picks the same
one.

## Input

| item | what it does |
|---|---|
| `Input::new()` | a decoder |
| `feed(bytes) -> Vec<Event>` | the events that are complete |
| `is_pending()`, `feed_timeout()` | an unfinished sequence is waiting; call `feed_timeout` after a short wait to get a lone Esc key |
| `Event` | `Key`, `Mouse`, `Paste`, `FocusGained` or `FocusLost` |
| `KeyEvent { code, modifiers }` | the modifiers are `SHIFT`, `CONTROL`, `ALT` and `SUPER` |
| `MouseEvent { kind, column, row, modifiers }` | positions start at 0 |
| `KeyChord::parse("ctrl+s")`, `matches(&key)`, `label()` | key bindings as text |

It knows the xterm and kitty key codes, SGR mouse reports and bracketed paste.
Sequences it does not know are dropped.

## Lower level

| item | what it does |
|---|---|
| `Grid`, `Cell` | a screen of characters |
| `GridFrame::diff(&prev, &next) -> Vec<u8>` | the bytes that change one grid into the other |
| `diff_with(&prev, &next, depth)` | the same for a terminal with fewer colours |
| `sync_wrap(bytes, supported)` | wraps a frame so the terminal shows it at once |
| `Inline` | an area at the bottom of the screen with scroll history above it |
| `measure`, `word_wrap`, `truncate`, `pad`, `clip` | text by display width |
| `wrap_styled_lines`, `wrap_plain_lines`, `wrap_log_lines`, `truncate_line_to_width` | the same for styled lines |
| `ENABLE_MOUSE_CAPTURE`, `clear`, `set_cursor_style`, `osc52_copy`, `osc9_notify` and others | escape sequences |
| `edit_in_external_editor(text, &launcher)` | opens `$VISUAL`, `$EDITOR` or `vi` on a temporary file |

## Colours

`Color` is a named colour, `Indexed(n)` or `Rgb(r, g, b)`. Colours that the
terminal cannot show become the nearest one it can. `StdoutBackend::new` looks
at these variables:

| variable | effect |
|---|---|
| `NO_COLOR` | any value turns colours off |
| `SHIBACODE_COLOR` | sets the number of colours, before the two below |
| `COLORTERM`, `TERM` | what the terminal says it can do; if they say nothing, 16 colours, or 24-bit colour on Windows |
| `SHIBACODE_GLYPHS` | `basic` replaces symbols that old Windows consoles lack; `unicode` never does |

## Development

`tests/layout_parity.txt` holds layout sizes from ratatui 0.30.2. To make it
again, write a Rust program that depends on `ratatui = "0.30"`, calls
`Layout::split` for each list of constraints and each size, and prints
`<constraints>|<size>|<feasible>|<sizes>`. `feasible` is 1 if the size is at
least the sum of the fixed and minimum lengths. Rows with 0 are only checked for
not running past the area.

Parts of this package are ports. See [NOTICE](NOTICE).
