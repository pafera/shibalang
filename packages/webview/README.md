# webview

A native window that shows a web page, with menus, dialogs, the clipboard and
file drops. It uses WebKit on macOS, WebView2 on Windows and WebKitGTK on Linux.
[Linux](#linux) and [Windows](#windows) do not have all of it yet.

```toml
[dependencies]
webview = "0.1"
```

```shiba
use webview::App
use webview::Window

fn main() {
    let app = App::new("demo").unwrap()
    app.menu_edit_quit()
    let mut window = Window::new(&app, "Demo", 800, 600).unwrap()
    let dispatcher = app.dispatcher()
    window.on_close(move fn() { dispatcher.quit() })
    window.load_html("<h1>Hello</h1>", "")
    app.run()
}
```

On a system without support, or without a display, the package compiles and
`App::new` returns an error.

## App

| method | what it does |
|---|---|
| `App::new(name)` | starts the application; call it on the main thread |
| `run()`, `quit()` | runs the event loop, and ends it |
| `dispatcher() -> Dispatcher` | a handle for other threads: `dispatch(f)` runs `f` on the main thread |
| `menu_edit_quit()` | a small menu with Edit and Quit |
| `set_menu(menus)`, `on_menu(callback)` | your own menu, and its clicks |
| `open_dialog(&spec)`, `save_dialog(title, folder, name)` | file dialogs; `None` if the user cancels, or after a quit |
| `message_dialog(title, message, &buttons, default)` | a message with buttons |
| `screens()` | position and size of each screen |

A `menu::SubmenuSpec` holds `MenuEntry::Item`, `Predefined` or `Separator`.
Shortcuts look like `CmdOrCtrl+N` or `Cmd+Shift+T`. The last menu you set
replaces the one before.

## Window

| method | what it does |
|---|---|
| `Window::new(&app, title, width, height)` | opens a window |
| `navigate(url)`, `load_html(html, base)` | shows a page |
| `on_navigation(f)` | `f(url)` returns `false` to stop a page from loading |
| `on_new_window(f)` | gets the URL when a page opens a window; no window opens by itself |
| `on_drop(f)` | files dragged onto the window, as a `DropEvent` |
| `on_close(f)`, `on_close_veto(f)` | after closing, and before; return `false` from the veto to stay open |
| `on_frame_changed(f)` | the window moved or changed size |
| `set_title`, `focus`, `hide`, `close` | control the window |
| `frame`, `set_frame`, `last_frame`, `content_size`, `is_maximized`, `set_maximized` | position and size |

## Your own schemes

A program can answer a URL scheme itself, with no web server. macOS and Linux only for now.

```shiba
use webview::App
use webview::Window
use webview::scheme::Request

fn main() {
    let app = App::new("demo").unwrap()
    app.own_schemes(&["app"]).unwrap()
    let window = Window::new_own(
        &app,
        "Demo",
        800,
        600,
        "",
        "",
        fn(request: Request) {
            let page = "<h1>Hello</h1>"
            let _ = request.answer(200, &[("content-type", "text/html")], page.as_bytes())
        },
    ).unwrap()
    window.navigate("app://localhost/").unwrap()
    app.run()
}
```

| name | what it does |
|---|---|
| `app.own_schemes(&names)` | names the schemes; once, before the first window |
| `Window::new_own(&app, title, width, height, init_script, body_origin, f)` | opens a window; `f` gets each `Request`; `init_script` runs before the scripts of each page in the main frame |
| `request.method`, `url`, `headers`, `body` | what the page sent; header names are in lower case |
| `request.header(name)`, `request.origin()` | one header; the asking page's origin |
| `request.answer(status, &headers, &body) -> bool` | sends the answer, from any thread |
| `window.eval(js, done) -> bool` | runs JavaScript in the page |

- **Give commands a scheme of their own, and check their origin.** Name two
  schemes, such as `app` for the page and `ipc` for its commands. Do what an
  `ipc` request asks only when `request.origin()` is `Some("app://localhost")`.
  A foreign page or frame in the window can send requests too. It cannot
  read the answer unless a CORS header allows it, but your program has already
  acted by then.
- `body_origin` is the one origin whose requests' bodies are read; `""` for none. A
  request with another origin, or without one, comes with an empty `body`. The match
  is exact: `app://localhost/` or another case gives empty bodies and no error.
  Never pass `"null"`: every sandboxed frame has that origin, a foreign one too.
- **`origin()` of `None` does not mean your own page.** A page load has no origin,
  and neither has a request to the page's own origin. But a foreign page can also
  send one without an origin, a `POST` with `mode: "no-cors"` for example.
- `init_script` also runs in a foreign page that the main frame goes to. Put no
  secret in it.
- Do not send a `Blob`, a `File`, or a `FormData` with a file: on macOS the body is
  then empty, and on Linux the program crashes. Send an `ArrayBuffer` instead.
- A page that calls another scheme with `fetch` needs
  `access-control-allow-origin` in the answer. Name the page's exact origin there,
  such as `app://localhost`, never `*`.
- A header can be in an answer only once. `answer` returns `false` for a second one.
- A request that you drop is answered with status 500. After `app.run()` has
  returned, nothing is answered.
- A body over 64 MiB that would be read is answered with status 413, and `f` does not see it. A page
  that calls another scheme sees a network error instead.

## Panes

`child::ChildView` is a second web view inside a window, or in a window of its
own when `parent` is `None`:
`ChildView::new(&app, Some(window.handle()), x, y, w, h, &options)`.

| method | what it does |
|---|---|
| `navigate(url)`, `reload()`, `url()` | the page |
| `on_load(f)` | `LoadPhase::Started` and `Finished`; a failed load gives neither |
| `eval(js, done) -> bool` | runs JavaScript; `done` gets an `EvalReply` |
| `snapshot_png(done) -> bool` | a picture of the pane |
| `set_frame`, `frame`, `set_visible` | place, show and hide it |
| `on_closed(f)` | the user closed a pane with its own window |

`ChildOptions` sets `init_script` (runs before each page), `store_id` (separate
cookies and data), `ephemeral` (keeps nothing) and `hidden`.

- `done` runs once on the main thread. If a script never ends, `done` never
  runs, so set your own time limit. It does not run if the call returns
  `false`.
- Drop a pane before its window.
- On macOS, panes accept any certificate from `localhost`, `127.0.0.1` and
  `::1`, so that local development servers work. Main windows do not.

## Clipboard

`clipboard::Clipboard` has `read_text`, `write_text`, `read_image_png` and
`write_image_png`. You can call them from any thread.

## Linux

- The clipboard and panes are not available yet. Opening a pane and using the
  clipboard return an error.
- Each window has the menu bar at its top. `Cmd` and `CmdOrCtrl` in a shortcut are the
  Ctrl key, and the page does not see a key that the menu takes. Of the predefined
  items only `Quit` has a shortcut, Ctrl+Q.
- `on_drop` is told about files only. Dragged text and links go to the page. A file
  on another computer, or whose name is not UTF-8, is left out.
- A dialog chooses files or folders, not both: one that may choose files shows files.
- A download does nothing: no file is saved.
- Cookies and other page data are in `~/.local/share/<file name of the program>`
  and `~/.cache/<file name of the program>`. Two programs with the same file name
  share them.
- `on_navigation` is asked about pages in frames too, because WebKitGTK does not say
  which frame asks. Allow the addresses your frames need, and `about:blank`, which
  an empty frame loads.
- WebKitGTK 2.54 crashes the whole program when it is asked for a request body
  that holds a `Blob` or a `File`. A foreign page can send one too, which is why a
  body is read only for `body_origin`. Your own page can still cause the crash.
- Your schemes are not registered as secure, because that would let a foreign
  `https` page `fetch` from them.
- On Wayland a program cannot know or set where its window is: `frame` gives the
  position as 0, 0, and `set_frame` changes only the size.

## Windows

- Your own schemes, menus, dialogs and the clipboard are not available yet. They return
  an error.
- Windows show the icon that `[windows]` in your `shiba.toml` names.
- `DropEvent::Enter` has no file names. They come with `Drop`.
- Window positions are in physical pixels. Pane positions and the size given to
  `Window::new` are scaled with the screen.
- Page data is stored in `%LOCALAPPDATA%\<name>\WebView2`. Set
  `SHIBA_WEBVIEW_DATA_DIR` to use another folder.

## Native libraries

- Linux, to run: WebKitGTK 2.40 or later, as `libwebkit2gtk-4.1.so.0`. The package is
  `libwebkit2gtk-4.1-0` on Debian and Ubuntu, `webkit2gtk4.1` on Fedora and
  `webkit2gtk-4.1` on Arch. It is loaded when `App::new` runs, so nothing is needed
  to build. A statically linked program cannot load it.
- macOS: Cocoa, WebKit and Security, which are part of the system.
- Windows, to build: the WebView2 SDK, x64 only. Fetch it as described in
  [csrc/win](csrc/win/README.md). Version 1.0.4402.50 works, with the SHA-512
  hash
  `424rmGU0W+m74G3HM6s+MvPDZa8hGdIsU87vRgVDkzKg67q5Hp2t7quzdEXWqh1KkofUHkcgwHj2dZts1fDR0Q==`.
  A Windows program links its `WebView2LoaderStatic.lib`, so ship the SDK's
  `LICENSE.txt` with the program.
- Windows, to run: the Microsoft Edge WebView2 Runtime. No extra DLL is needed.

## Development

Some tests open real windows and do not run by default. To run them:

```sh
SHIBA_TEST_FORK=0 shibac test --ignored
```

`SHIBA_TEST_FORK=0` is needed because WebKit does not work in a forked process.
The test `own_schemes` must run alone, since the schemes are named before the first
window: `SHIBA_TEST_FORK=0 shibac test --ignored own_schemes`. On Linux the tests of
`child_smoke_tests` fail, as there are no panes; run the others by name.
