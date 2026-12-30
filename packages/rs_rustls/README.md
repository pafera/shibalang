# rs_rustls

The part of the Rust crate `rustls` 0.23 that a program needs for its other crates: the choice
of a crypto provider. For programs made by `shibac import`.

```shiba
use rs_rustls::crypto::ring

fn main() {
    ring::default_provider().install_default().expect("the first one")
}
```

## Differences from Rust

- A provider does nothing: TLS here is that of the package [`tls`](../tls/README.md), through
  OpenSSL, with or without one. The program only keeps which one was installed, so that a second
  `install_default` fails as in Rust.
- `ClientConfig`, `ServerConfig` and all else are not here. Write them with `tls`.
