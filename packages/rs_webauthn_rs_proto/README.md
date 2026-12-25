# rs_webauthn_rs_proto

The types that a server and a browser send each other to use passkeys, with the names and
the JSON of the Rust crate `webauthn-rs-proto` 0.5, for programs made by `shibac import`.
[`rs_webauthn_rs`](../rs_webauthn_rs/README.md) makes and checks them, and its README lists
the differences from Rust.

`Base64UrlSafeData` and `HumanBinaryData` of the crate `base64urlsafedata` are in the module
`base64urlsafedata`. What the crate has for programs in WebAssembly is left out.
