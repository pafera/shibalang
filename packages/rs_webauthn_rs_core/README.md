# rs_webauthn_rs_core

The part of the Rust crate `webauthn-rs-core` 0.5 that passkeys need: what an authenticator
sends is read and checked here. Programs made by `shibac import` find the types of
`webauthn_rs_core::proto` and `webauthn_rs_core::error` in it. Use
[`rs_webauthn_rs`](../rs_webauthn_rs/README.md) for the ceremonies; its README lists the
differences from Rust.

It needs OpenSSL 3, which checks the signatures. Keys can be ES256, ES384, ES512, RS256 and
Ed25519 or Ed448; the ceremonies of `rs_webauthn_rs` ask for ES256 and RS256.

`WebauthnCore::register_credential` has no list of attestation authorities, and
`CredentialV3` is left out.
