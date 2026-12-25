# rs_webauthn_rs

Passkeys for a server, with the API of the Rust crate `webauthn-rs` 0.5, for programs
made by `shibac import`. It needs OpenSSL 3.

```shiba
use rs_webauthn_rs::prelude::*

/// What the browser gets, and what the server keeps until the answer comes.
fn start(user: Uuid, name: &str) -> WebauthnResult<(String, String)> {
    let origin = Url::parse("https://login.example.com").unwrap()
    let webauthn = WebauthnBuilder::new("example.com", &origin)?.rp_name("Example").build()?
    let (challenge, state) = webauthn.start_passkey_registration(user, name, name, None)?
    Ok((std::json::to_string(&challenge), std::json::to_string(&state)))
}
```

`finish_passkey_registration` checks the answer and gives a `Passkey` to store.
`start_passkey_authentication` and `finish_passkey_authentication` sign a user in with
stored passkeys; the three functions with `discoverable` in the name do it without a user
name. Give each result to `Passkey::update_credential` and store the key again if it
changed.

The checks, their order, the errors and the JSON of states and passkeys are those of Rust
0.5.5, so rows that a Rust program stored can be read, and the reverse. The features
`danger-allow-state-serialisation`, `resident-key-support` and `conditional-ui` are always
on: keep a state on the server and never send it to the browser.

## Differences

These refuse something that Rust takes:

- An answer whose attestation certificate is not strict DER, or has a date that is not in
  the form of RFC 5280. An answer without attestation has no certificate.
- JSON with an array in the place of an object, or an object in the place of a name.
- An origin or answer with a host in letters outside ASCII: write its `xn--` form. Of that
  form only the characters are checked, not all rules of IDNA.
- Binary data in JSON that mixes `-_` with `+/`.

In an answer's JSON outside `clientDataJSON`, the last of two members with the same name
counts; Rust refuses it. `clientDataJSON` itself is refused if it has a name twice.

`UserVerificationPolicy::Discouraged_DO_NOT_USE` is `DiscouragedDONOTUSE`, and
`ParsedAttestationData::Self_` is `SelfSigned`; their JSON is the same. The payloads of
`WebauthnError::ParseCBORFailure`, `ParseJSONFailure` and `OpenSSLError` have types and
texts of their own.

As in Rust, an attestation certificate is not traced to a maker, attestation of a TPM
always fails and `android-safetynet` is not supported.

Left out, so that a use of them does not compile: `SecurityKey`, `AttestedPasskey`,
`AttestedResidentKey`, lists of attestation authorities, and the features
`danger-credential-internals`, `workaround-google-passkey-specific-issues` and
`danger-user-presence-only-security-keys`.
