# rs_tauri_plugin_single_instance

The API of the Rust crate [tauri-plugin-single-instance](https://crates.io/crates/tauri-plugin-single-instance) 2:
one running copy of a program. It is for programs made by `shibac import`, with [rs_tauri](../rs_tauri).

```shiba
Builder::default().plugin(rs_tauri_plugin_single_instance::init(on_second_start))
```

```shiba
Builder::default().plugin(
    rs_tauri_plugin_single_instance::init(fn(app, args, folder) {
        println("started again with {args:?} in {folder}")
    }),
)
```

A second start gives its arguments and its folder to the first and ends, before a window
opens. If the first does not answer within a few seconds, the second runs as usual.

The two find each other by the program's `identifier`, through two files in a folder of the
user's own: `$XDG_RUNTIME_DIR` or `~/.cache` on Linux, the temporary folder elsewhere. They talk
over a port that only this computer can reach, and a secret in one of the files keeps other
users out.
