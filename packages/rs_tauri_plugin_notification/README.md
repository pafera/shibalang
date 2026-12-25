# rs_tauri_plugin_notification

The API of the Rust crate [tauri-plugin-notification](https://crates.io/crates/tauri-plugin-notification) 2:
messages in the notification area. It is for programs made by `shibac import`, with [rs_tauri](../rs_tauri).

```shiba
Builder::default().plugin(rs_tauri_plugin_notification::init())
```

```shiba
use rs_tauri_plugin_notification::NotificationExt

app.notification().builder().title("Done").body("All files are saved.").show()?
```

The page's `Notification` works as well. Only a title and a body are shown; icons, sounds,
actions and schedules are not supported.

- Linux needs `notify-send`, from libnotify.
- macOS shows the message through `osascript`, so it is listed under Script Editor and not
  under the program's name.
- On Windows `show` returns an error.
