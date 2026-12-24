# rs_tauri_plugin_opener

The API of the Rust crate [tauri-plugin-opener](https://crates.io/crates/tauri-plugin-opener) 2:
open links and files in the system's programs. It is for programs made by `shibac import`, with [rs_tauri](../rs_tauri).

```shiba
Builder::default().plugin(rs_tauri_plugin_opener::init())
```

`open_url`, `open_path`, `reveal_item_in_dir` and `reveal_items_in_dir` are also functions of
the package. A link of the page that leads out of the program opens in the browser. With
`opener:default` a page can open `http`, `https`, `mailto` and `tel` addresses and show files
in the file manager. `opener:allow-open-url` alone opens nothing: it also needs
`opener:allow-default-urls`.

Linux needs `xdg-open`. Windows is not supported yet.
