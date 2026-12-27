# rs_windows_native_keyring_store

The store of the Rust crate `windows-native-keyring-store` 1, for programs made by
`shibac import`: generic credentials of the Windows Credential Manager.

```shiba
use rs_keyring_core::Result
use rs_keyring_core::api::CredentialStoreApi
use rs_windows_native_keyring_store::Store

fn save(password: &str) -> Result<()> {
    let entry = Store::new()?.build("my-app", "me", None)?
    entry.set_password(password)
}
```

It reads what the crate saved, and the other way round. `Store::new_with_configuration`
takes `prefix`, `divider`, `suffix` and `service_no_divider`; an entry takes `target`
and `persistence`.

Differences from Rust:

- A user or a target with a NUL in it is an error; Rust uses the part before the NUL.
- `Store::new` gives an error on another system than Windows.

Left out: `search`, attributes and `get_credential`.
