# rs_totp_rs

The Rust crate `totp-rs` 5.7, for programs made by `shibac import`: the codes of
authenticator apps (TOTP, RFC 6238).

```shiba
use rs_totp_rs::{Algorithm, Secret, TOTP}

fn main() {
    let secret = Secret::Encoded("OBWGC2LOFVZXI4TJNZTS243FMNZGK5BNGEZDG".to_string())
    let totp = TOTP::new(Algorithm::SHA1, 6, 1, 30, secret.to_bytes().unwrap()).unwrap()
    let code = totp.generate_current().unwrap()
    println("{code} {}", totp.check_current(&code).unwrap())
}
```

It has the crate's features `otpauth` (`from_url`, `get_url`, and an issuer and account name,
which `TOTP::new` then also takes), `gen_secret` and `steam`:

```toml
[dependencies]
rs_totp_rs = { path = "../rs_totp_rs", features = ["otpauth"] }
```

Codes and keys are compared in a time that does not depend on where they differ. As in the
crate, reading and writing a key as base32 does not take constant time, and `check` stops
at the step that fits.

## Differences from Rust

- There are no features `qr`, `serde_support` and `zeroize`: a key stays in memory after use.
- `SystemTimeError` and `ParseError` are this package's own. `ParseError` has only the
  variants an `otpauth:` URL can cause.
- `from_url` returns `TotpUrlError::Host("")` for a URL without a host, where the crate
  panics, and `TotpUrlError::Scheme` for any scheme but `otpauth`, also if more is wrong.
- `check` near 1970, `next_step` at the end of `u64` and `generate` with 10 digits or more wrap around, as in Rust's release
  build; its debug build panics.
