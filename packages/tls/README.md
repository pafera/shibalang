# tls

TLS client and server connections, through OpenSSL 3.

```toml
[dependencies]
tls = "0.1"
```

```shiba
use std::io::Read
use std::io::Write
use std::net::TcpStream
use tls::TlsStream

fn main() {
    let socket = TcpStream::connect("example.com:443").unwrap()
    let mut stream = TlsStream::connect(socket, "example.com").unwrap()
    stream.write_all(b"GET / HTTP/1.0\r\nHost: example.com\r\n\r\n").unwrap()
    let mut reply = Vec::new()
    stream.read_to_end(&mut reply).unwrap()
    println("{} bytes", reply.len())
}
```

## Client

| function | what it checks |
|---|---|
| `TlsStream::connect(socket, host)` | the certificate chain, and that it is for `host` |
| `TlsStream::connect_verified(socket, host)` | the same |
| `TlsStream::connect_pinned(socket, host, &pin)` | only that the certificate has the SHA-256 `pin` |
| `TlsOverStream::connect_unverified(stream, host)` | nothing: whoever is between can read it all |
| `TlsStream::peer_fingerprint(socket, host)` | nothing; returns the SHA-256 of the certificate and sends no data |

## Server

`TlsContext::new(&cert_pem, &key_pem)` loads a certificate and its key.
`context.accept(socket)` returns a `TlsStream`. One context can serve many
threads.

## Streams

`TlsStream` implements `io::Read` and `io::Write`.

| method | what it does |
|---|---|
| `set_read_timeout`, `set_write_timeout` | a call that takes longer fails with `TimedOut` |
| `shutdown()` | closes the socket and wakes a waiting thread |
| `fingerprint()`, `socket()` | the certificate's SHA-256, and the socket |
| `allow_unclean_eof(true)` | accept a connection that ends without a TLS close; otherwise that is `UnexpectedEof` |

`TlsOverStream<S>` runs TLS over any `Read + Write` instead of a socket. It has
the same `connect` functions, and `TlsContext::accept_over` is the server side.

## Certificates

| function | what it does |
|---|---|
| `generate(&names)` | makes a self-signed certificate and key, as PEM |
| `pair_matches(cert, key)` | whether they belong together |
| `pem_fingerprint(pem)` | the SHA-256 of the first certificate |
| `fingerprint_text(&fingerprint)` | the same as `AB:CD:...` |
| `version()` | the OpenSSL version in use |
| `system_roots()` | how many system certificates are trusted |
| `warm()` | loads the trusted certificates now, not at the first connection |

## Trusted certificates

A verified connection trusts OpenSSL's default certificates and those of the
system:

- macOS: the certificates that the keychain trusts for TLS. A certificate
  marked "Never Trust" is left out.
- Linux: the usual bundle files, such as
  `/etc/ssl/certs/ca-certificates.crt`, if OpenSSL has none of its own.
- Windows: the `ROOT` store of the user.

If `SSL_CERT_FILE` or `SSL_CERT_DIR` is set, only those certificates are used.
They are read once, at the first verified connection.

## Limits

TLS 1.2 is the lowest version. Client certificates are not supported.

## Native libraries

You need OpenSSL 3 or later with its headers, and `pkg-config`:

- Debian and Ubuntu: `apt install libssl-dev pkg-config`
- macOS: `brew install openssl@3 pkg-config`, then
  `export PKG_CONFIG_PATH=$(brew --prefix openssl@3)/lib/pkgconfig`

Set `SHIBA_STATIC_C=openssl` when you build to link OpenSSL into the program.
Users then do not need to install it. This needs the static libraries
(`libssl.a` and `libcrypto.a`).
