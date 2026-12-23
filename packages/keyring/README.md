# keyring

Stores passwords and other secrets in the system keychain: Keychain on macOS,
Secret Service on Linux and Credential Manager on Windows.

```toml
[dependencies]
keyring = "0.1"
```

```shiba
use keyring::Backend
use keyring::Entry
use keyring::MemoryStore

fn main() {
    // `Entry::new("myapp", "api-key")` uses the system keychain.
    let store = Backend::Memory(MemoryStore::new())
    let entry = Entry::with_backend(store, "myapp", "api-key").unwrap()
    entry.set_password("sk-123").unwrap()
    println("{:?}", entry.get_password().unwrap())   // Some("sk-123")
    entry.delete().unwrap()
}
```

| item | what it does |
|---|---|
| `Entry::new(service, account) -> Result<Entry>` | an entry in the system keychain |
| `Entry::with_backend(backend, service, account)` | `Backend::System`, `Memory(MemoryStore)` or `Unavailable` |
| `get_password() -> Result<Option<String>>` | `None` if there is no such entry |
| `get_secret() -> Result<Option<Vec<u8>>>` | the same, as bytes |
| `set_password(&str)`, `set_secret(&[u8])` | creates or updates the entry |
| `delete() -> Result<bool>` | `false` if there was no such entry |
| `set_interaction_allowed(false)` | macOS: return `Denied` instead of asking the user |
| `platform()` | `"macos"`, `"libsecret"` or `"wincred"` |

| `KeyringError` | meaning |
|---|---|
| `Denied` | the keychain is locked, or the user said no |
| `Unavailable` | there is no keychain or its library is missing |
| `Invalid` | the service or account is empty or holds a NUL |
| `Other` | anything else |

The entries have the same form as those of the Rust `keyring` crate 3.6, so
each can read what the other wrote. macOS may ask for the login password when a
program reads an entry that another program made.

## Native libraries

The system library is loaded on first use. Linux needs `libsecret-1.so.0` and a
running Secret Service. macOS and Windows need nothing extra. The Linux code
has had little testing.

## Development

On macOS one test adds and removes an entry of its own in the real keychain. It
is skipped if the keychain is locked.
