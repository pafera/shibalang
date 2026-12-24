# rs_tauri_plugin_dialog

The API of the Rust crate [tauri-plugin-dialog](https://crates.io/crates/tauri-plugin-dialog) 2:
file dialogs and messages. It is for programs made by `shibac import`, with [rs_tauri](../rs_tauri).

```shiba
Builder::default().plugin(rs_tauri_plugin_dialog::init())
```

```shiba
use rs_tauri_plugin_dialog::DialogExt

app.dialog().file().add_filter("Pictures", &["png", "jpg"]).pick_file(fn(path) {
    println("{path:?}")
})
```

The `blocking_` functions wait for the answer. Use them in a command made with
`Command::new_async`, not on the main thread. The page's `alert` and `confirm` show the
program's messages; `confirm` then returns a promise.

- All filters are shown as one, without their names. A dialog that saves has none.
- `MessageDialogKind` has no effect.
- A message that is closed without a button answers with its last custom label, or `Cancel`.
- `FilePath` has only the variant `Path`.
- There are no `parent`, `set_parent`, `set_can_create_directories`, `set_picker_mode` and
  `set_file_access_mode`.
- On Linux, `AppHandle::exit` closes an open dialog and ends the program. This is not tested on
  macOS yet.
- Dialogs work on macOS and Linux. On Windows a dialog counts as cancelled.
