# rs_tauri_plugin_process

The API of the Rust crate [tauri-plugin-process](https://crates.io/crates/tauri-plugin-process) 2:
the page ends or restarts its program. It is for programs made by `shibac import`, with [rs_tauri](../rs_tauri).

```shiba
Builder::default().plugin(rs_tauri_plugin_process::init())
```

A page may call `exit` and `restart` once a capability has `process:default`. The program
itself uses `AppHandle::exit` and `AppHandle::request_restart` of `rs_tauri`.
