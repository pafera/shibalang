# rs_apple_native_keyring_store

The `keychain` store of the Rust crate `apple-native-keyring-store` 1, for programs
made by `shibac import`. It uses the package `keyring`.

```shiba
use rs_apple_native_keyring_store::keychain::Store
use rs_keyring_core::Result
use rs_keyring_core::api::CredentialStoreApi

fn save(password: &str) -> Result<()> {
    let entry = Store::new()?.build("my-app", "me", None)?
    entry.set_password(password)
}
```

Differences from Rust:

- It searches all the keychains the user has open, not the login keychain alone, and
  saves new passwords in the default one.
- `keychain` may be `User` only; the others give `NotSupportedByStore`.
- A cancelled password dialog is `NoStorageAccess`, not `PlatformFailure`.
- `Store::new` gives an error on another system than macOS.

Left out: the `protected` store, `search`, and the type `Cred`.
