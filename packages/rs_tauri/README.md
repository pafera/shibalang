# rs_tauri

The API of the Rust crate [tauri](https://crates.io/crates/tauri) 2: a window with the
program's own page in it, whose scripts call the program's commands. It is for programs
made by `shibac import`. A new program can use [webview](../webview) itself.

```toml
[dependencies]
rs_tauri = "0.1"

[profile.dev]
panic = "unwind"

[profile.release]
panic = "unwind"
```

```shiba
use rs_tauri::Builder
use rs_tauri::Command
use rs_tauri::Context
use rs_tauri::Invoke
use std::json::Value

fn greet(call: &Invoke) -> Result<Value, Value> {
    let name: String = call.arg("name")?
    Ok(Value::String(format("Hello, {name}!")))
}

fn main() {
    let context = Context::new(
        include_str("../tauri.conf.json"),
        "0.1.0",
        vec![("index.html", include_bytes("../dist/index.html"))],
        vec![include_str("../capabilities/default.json")],
    )
    Builder::default().invoke_handler(vec![Command::new("greet", greet)]).run(context).unwrap()
}
```

The page uses `@tauri-apps/api` as it is: `invoke`, `listen`, `once`, `emit` and `emitTo`.

## Differences from Rust

- `#[tauri::command]` becomes a function that takes an `Invoke` and returns the JSON for the
  page. `Command::new` runs it on the main thread, as Tauri does a `fn`; `Command::new_async`
  runs it as a task, as Tauri does an `async fn`. A task is a thread, as in `rs_tokio`.
- `setup` runs in `App::run`, before the main loop starts.
- Only the program's own page may call commands. Tauri can also allow remote pages.
- `show` and `unminimize` do what `set_focus` does: they also bring the window to the front.
- Of a window's settings in `tauri.conf.json`, `label`, `title`, `url`, `width`, `height`,
  `maximized` and `create` count. The others are ignored.
- Of `app.security`, `csp` and `capabilities` count. The others, such as `headers` and
  `freezePrototype`, are ignored, and so is `app.withGlobalTauri`: there is no
  `window.__TAURI__`, so a page has to import `@tauri-apps/api`.
- A content security policy is sent with `ipc://localhost` added to its `connect-src`, for the
  page's commands. Tauri also adds the hashes of the page's inline scripts, so a page with one
  needs them in its policy. A policy in a `<meta>` tag of the page is left as it is, and has
  to allow `ipc://localhost` itself.
- A permission that is narrowed (`{"identifier": "opener:default", "allow": [..]}`) gives
  nothing, and permissions of a plugin's own other than `default`, `allow-..` and `deny-..`
  are not known.
- `path()` has `resource_dir`, `resolve` with `BaseDirectory::Resource` and
  `resolve_external_bin`. The resources are beside the program, where `[resources]` of
  `shiba.toml` puts them; in a macOS `.app` they are in `Contents/Resources`. The other
  folders are left out: `std::env` and `rs_dirs` have them.
- The text of an error in an argument is `std::json`'s, not serde's.

Left out: Windows (`webview` cannot answer its own schemes there yet), `devUrl`, windows made
by the program, menus, trays, icons, assets of the `asset` scheme, channels, `Listener`,
`RunEvent::WindowEvent`, and the page's API for windows, menus and paths.
