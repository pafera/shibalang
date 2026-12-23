# usernotify

macOS notifications with buttons, text replies and a callback for the answer.

```toml
[dependencies]
usernotify = "0.1"
```

```shiba
use usernotify::ActionSpec
use usernotify::CategorySpec
use usernotify::RequestSpec

fn show() -> usernotify::Result<()> {
    usernotify::on_response(fn(r) { println("{}", r.action_identifier) })
    usernotify::request_authorization()?
    usernotify::set_categories(&[CategorySpec {
        identifier: "question".to_string(),
        actions: vec![ActionSpec::new("yes", "Yes")],
    }])?
    usernotify::add(&RequestSpec {
        identifier: "q1".to_string(),
        title: "Question".to_string(),
        body: "Go on?".to_string(),
        category: Some("question".to_string()),
        sound: true,
    })
}

fn main() {
    if let Err(why) = show() {
        println("{why:?}")
    }
}
```

| item | what it does |
|---|---|
| `request_authorization() -> Result<bool>` | asks the user for permission |
| `authorization_status() -> Result<AuthStatus>` | `NotDetermined`, `Denied`, `Authorized` or `Provisional` |
| `set_categories(&[CategorySpec])` | sets the groups of buttons; replaces earlier ones |
| `add(&RequestSpec)` | shows a notification |
| `remove_pending(id)`, `remove_delivered(id)` | takes one back |
| `on_response(callback) -> bool` | sets the callback; only the first one is kept |
| `has_response_handler()` | whether a callback is set |
| `ActionSpec::new(id, title)` | a button |
| `ActionSpec::text_input(id, title, button, placeholder)` | a button that opens a text field |

`Response` has the `identifier` of the notification, the `action_identifier` of
the button, and `user_text` if the user typed a reply. The action is
`DEFAULT_ACTION` if the user clicked the notification itself and
`DISMISS_ACTION` if the user closed it.

`NotifyError` is `Unavailable`, `NotAuthorized` or `Other`.

## What your program needs

- It must run from an `.app` bundle with a bundle identifier. Without one,
  every call returns `Unavailable`.
- It must run a macOS event loop, or no answers arrive. Call `on_response`
  before the loop starts.
- Calls wait for the system: `add` up to 20 seconds, and the two authorization
  calls up to 10. Do not make them on the main thread.
- The callback usually runs on the main thread.

## Native libraries

The package links UserNotifications and Foundation, which are part of macOS. On
other systems it compiles, and every call returns an error.
