# rs_keyring_core

Entries of a credential store with the API of the Rust crate `keyring-core` 1, for
programs made by `shibac import`. The package `rs_apple_native_keyring_store` has a
store for macOS, and `rs_windows_native_keyring_store` one for Windows.

```shiba
use rs_keyring_core::Entry
use rs_keyring_core::Error

fn password() -> Option<String> {
    match Entry::new("my-app", "me").and_then(|entry| entry.get_password()) {
        Ok(password) => Some(password)
        Err(Error::NoEntry) => None
        Err(e) => {
            eprintln!("{e}")
            None
        }
    }
}
```

It has `Entry`, `Error`, `set_default_store`, `get_default_store`,
`unset_default_store`, and the traits `api::CredentialApi` and
`api::CredentialStoreApi`.

Differences from Rust:

- `{:?}` of an `Entry` shows its service and user only.
- `Error` has no `source()`.

Left out: `search`, attributes, `get_credential`, `as_any`, `persistence`, and the
`mock` and `sample` stores.
