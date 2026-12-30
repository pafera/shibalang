# Packages

Libraries that are useful to many programs but too large for `std`. Each one is
a normal shiba package with its own README and tests.

To use one, add it to your `shiba.toml`:

```toml
[dependencies]
regex = "0.1"
```

A release of shiba includes all of them, so this works without a network. If you
built shiba from source, use a path: `regex = { path = "<shibalang>/packages/regex" }`.

## Text and data

| package | what it does |
|---|---|
| [`cli`](cli/README.md) | command-line arguments, help and shell completions |
| [`csv`](csv/README.md) | reads and writes CSV |
| [`diff`](diff/README.md) | line and character diffs |
| [`html`](html/README.md) | HTML5 parser |
| [`html2text`](html2text/README.md) | HTML to plain text |
| [`log`](log/README.md) | logging with levels |
| [`mime`](mime/README.md) | MIME types by file extension |
| [`natsort`](natsort/README.md) | sorts `z9` before `z10` |
| [`pdf`](pdf/README.md) | reads PDF files and their text |
| [`regex`](regex/README.md) | regular expressions |
| [`toml`](toml/README.md) | reads, writes and edits TOML |
| [`unicode_width`](unicode_width/README.md) | width of text in terminal columns |
| [`url`](url/README.md) | parses and joins URLs |
| [`uuid`](uuid/README.md) | makes and parses UUIDs |
| [`yaml`](yaml/README.md) | reads and writes a common part of YAML |

## Compression and security

| package | what it does |
|---|---|
| [`aead`](aead/README.md) | AES-256-GCM and encrypted cookies |
| [`argon2`](argon2/README.md) | password hashing |
| [`brotli`](brotli/README.md) | brotli compression |
| [`digest`](digest/README.md) | SHA-1, SHA-2, HMAC and SipHash |
| [`flate`](flate/README.md) | DEFLATE, zlib, gzip, zip and tar |
| [`keyring`](keyring/README.md) | the system keychain; Linux needs libsecret |
| [`tls`](tls/README.md) | TLS connections; needs OpenSSL 3 |

## Network and storage

| package | what it does |
|---|---|
| [`http`](http/README.md) | HTTP client and server, server-sent events and WebSockets; needs OpenSSL 3 |
| [`sqlite`](sqlite/README.md) | SQLite databases; needs libsqlite3 |

## Images and sound

| package | what it does |
|---|---|
| [`audio`](audio/README.md) | MP3 decoding, playback and microphone capture |
| [`exif`](exif/README.md) | EXIF data from photos |
| [`image`](image/README.md) | decodes PNG, JPEG, GIF, BMP and WebP; resizes |
| [`sherpa`](sherpa/README.md) | speech recognition; needs sherpa-onnx 2.0.4 |
| [`webp`](webp/README.md) | encodes WebP |

## Terminal and desktop

| package | what it does |
|---|---|
| [`fonts`](fonts/README.md) | lists installed fonts; macOS only |
| [`term`](term/README.md) | text user interfaces |
| [`usernotify`](usernotify/README.md) | notifications; macOS only |
| [`vt`](vt/README.md) | turns terminal output into a screen |
| [`webview`](webview/README.md) | a window with a web page; macOS, Windows and Linux |

## For imported Rust programs

`shibac import` uses these. Each has the API of the Rust crate it is named after.

| package | what it does |
|---|---|
| [`rs_aho_corasick`](rs_aho_corasick/README.md) | many strings found at once, as `aho-corasick` 1 |
| [`rs_ammonia`](rs_ammonia/README.md) | an HTML filter against cross-site scripting, as `ammonia` 4 |
| [`rs_anyhow`](rs_anyhow/README.md) | one error type with context, as `anyhow` 1 |
| [`rs_apple_native_keyring_store`](rs_apple_native_keyring_store/README.md) | the macOS keychain, as `apple-native-keyring-store` 1 |
| [`rs_argon2`](rs_argon2/README.md) | password hashing, as `argon2` 0.5 |
| [`rs_axum`](rs_axum/README.md) | a web server, as `axum` 0.8 |
| [`rs_axum_test`](rs_axum_test/README.md) | requests to a web app in a test, as `axum-test` 20 |
| [`rs_base64`](rs_base64/README.md) | base64 engines, as `base64` |
| [`rs_bytes`](rs_bytes/README.md) | buffers that are cheap to share and cut, as `bytes` 1 |
| [`rs_calamine`](rs_calamine/README.md) | reading xlsx files, as `calamine` 0.40 |
| [`rs_chacha20poly1305`](rs_chacha20poly1305/README.md) | ChaCha20-Poly1305, as `chacha20poly1305` |
| [`rs_chrono`](rs_chrono/README.md) | dates, times and time zones, as `chrono` 0.4 |
| [`rs_chrono_tz`](rs_chrono_tz/README.md) | the zones of the tz database, as `chrono-tz` 0.10 |
| [`rs_config`](rs_config/README.md) | layered configuration, as `config` 0.14 |
| [`rs_cookie`](rs_cookie/README.md) | cookies, as `cookie` 0.18 |
| [`rs_deadpool_redis`](rs_deadpool_redis/README.md) | a pool of Redis connections, as `deadpool-redis` 0.18 |
| [`rs_directories`](rs_directories/README.md) | the user's directories, as `directories` 5 |
| [`rs_dirs`](rs_dirs/README.md) | the user's directories, as `dirs` 6 |
| [`rs_fancy_regex`](rs_fancy_regex/README.md) | regular expressions with look-around, as `fancy-regex` |
| [`rs_fastembed`](rs_fastembed/README.md) | text embeddings, as `fastembed` 5; it cannot run a model yet |
| [`rs_form_urlencoded`](rs_form_urlencoded/README.md) | form and query text, as `form_urlencoded` 1 |
| [`rs_futures`](rs_futures/README.md) | streams, sinks and `join_all` on threads, as `futures` 0.3 |
| [`rs_getrandom`](rs_getrandom/README.md) | random bytes, as `getrandom` |
| [`rs_hex`](rs_hex/README.md) | hexadecimal text, as `hex` 0.4 |
| [`rs_hmac`](rs_hmac/README.md) | HMAC over SHA-1 and SHA-2, as `hmac` |
| [`rs_http`](rs_http/README.md) | the types of `http` 1 |
| [`rs_ipnetwork`](rs_ipnetwork/README.md) | IP networks, as `ipnetwork` 0.21 |
| [`rs_keyring_core`](rs_keyring_core/README.md) | passwords, as `keyring-core` 1 |
| [`rs_libc`](rs_libc/README.md) | process, user and clock calls of `libc` |
| [`rs_maud`](rs_maud/README.md) | HTML templates, as `maud` 0.27 |
| [`rs_maxminddb`](rs_maxminddb/README.md) | MaxMind DB files (GeoIP2), as `maxminddb` 0.30 |
| [`rs_md_5`](rs_md_5/README.md) | MD5, as `md-5` 0.10 |
| [`rs_memchr`](rs_memchr/README.md) | byte and substring search, as `memchr` 2 |
| [`rs_miniserde`](rs_miniserde/README.md) | JSON, as `miniserde` 0.1 |
| [`rs_mockito`](rs_mockito/README.md) | an HTTP server for tests, as `mockito` 1.7 |
| [`rs_moka`](rs_moka/README.md) | caches that evict and expire, as `moka` 0.12 |
| [`rs_ndarray`](rs_ndarray/README.md) | vectors of numbers, as `ndarray` 0.17 |
| [`rs_opentelemetry`](rs_opentelemetry/README.md) | traces and contexts, as `opentelemetry` 0.31 |
| [`rs_opentelemetry_otlp`](rs_opentelemetry_otlp/README.md) | spans sent over HTTP, as `opentelemetry-otlp` 0.31 |
| [`rs_opentelemetry_sdk`](rs_opentelemetry_sdk/README.md) | recording and exporting spans, as `opentelemetry_sdk` 0.31 |
| [`rs_percent_encoding`](rs_percent_encoding/README.md) | percent-encoding, as `percent-encoding` 2 |
| [`rs_plist`](rs_plist/README.md) | property lists, as `plist` |
| [`rs_portable_pty`](rs_portable_pty/README.md) | programs in a terminal, as `portable-pty` |
| [`rs_pulldown_cmark`](rs_pulldown_cmark/README.md) | Markdown to events and HTML, as `pulldown-cmark` 0.12 |
| [`rs_qrcode`](rs_qrcode/README.md) | QR codes as SVG or text, as `qrcode` 0.14 |
| [`rs_rand`](rs_rand/README.md) | the common part of `rand` 0.9 |
| [`rs_redis`](rs_redis/README.md) | Redis client, as `redis` 0.27 |
| [`rs_regex`](rs_regex/README.md) | regular expressions, as `regex` |
| [`rs_reqwest`](rs_reqwest/README.md) | an HTTP client, as `reqwest` 0.12 |
| [`rs_ring`](rs_ring/README.md) | ECDSA, ECDH, HKDF and AEAD through OpenSSL, as `ring` 0.17 |
| [`rs_rusqlite`](rs_rusqlite/README.md) | SQLite, as `rusqlite` |
| [`rs_rust_decimal`](rs_rust_decimal/README.md) | decimal numbers, as `rust_decimal` 1.43 |
| [`rs_rustls`](rs_rustls/README.md) | the choice of a crypto provider, as `rustls` 0.23 |
| [`rs_scopeguard`](rs_scopeguard/README.md) | code at the end of a scope, as `scopeguard` 1 |
| [`rs_serde`](rs_serde/README.md) | hand-written `serde` impls over `std::json`, as `serde` 1 |
| [`rs_sha1`](rs_sha1/README.md) | SHA-1, as `sha1` |
| [`rs_sha2`](rs_sha2/README.md) | SHA-2 of 224, 256, 384 and 512 bits, as `sha2` |
| [`rs_specta`](rs_specta/README.md) | types described at run time, as `specta` 2.0.0-rc.22 |
| [`rs_specta_typescript`](rs_specta_typescript/README.md) | TypeScript for those types, as `specta-typescript` 0.0.9 |
| [`rs_sqlparser`](rs_sqlparser/README.md) | SQL to a syntax tree, as `sqlparser` 0.63 |
| [`rs_sqlx`](rs_sqlx/README.md) | PostgreSQL client and pool, as `sqlx` 0.9 |
| [`rs_stripe`](rs_stripe/README.md) | Stripe's API, as `async-stripe` 1.0.0-rc.8 |
| [`rs_stripe_checkout`](rs_stripe_checkout/README.md) | Checkout Sessions, as `async-stripe-checkout` |
| [`rs_stripe_client_core`](rs_stripe_client_core/README.md) | requests, retries and pages, as `async-stripe-client-core` |
| [`rs_stripe_shared`](rs_stripe_shared/README.md) | Stripe's objects, as `async-stripe-shared` |
| [`rs_stripe_types`](rs_stripe_types/README.md) | currencies, lists and ids, as `async-stripe-types` |
| [`rs_stripe_webhook`](rs_stripe_webhook/README.md) | signed webhook events, as `async-stripe-webhook` |
| [`rs_sysinfo`](rs_sysinfo/README.md) | processes and the system, as `sysinfo` |
| [`rs_tauri`](rs_tauri/README.md) | desktop programs with a web page, as `tauri` 2 |
| [`rs_tauri_plugin_dialog`](rs_tauri_plugin_dialog/README.md) | file dialogs and messages, as `tauri-plugin-dialog` 2 |
| [`rs_tauri_plugin_notification`](rs_tauri_plugin_notification/README.md) | messages in the notification area, as `tauri-plugin-notification` 2 |
| [`rs_tauri_plugin_opener`](rs_tauri_plugin_opener/README.md) | open links and files in the system's programs, as `tauri-plugin-opener` 2 |
| [`rs_tauri_plugin_process`](rs_tauri_plugin_process/README.md) | the page ends or restarts its program, as `tauri-plugin-process` 2 |
| [`rs_tauri_plugin_single_instance`](rs_tauri_plugin_single_instance/README.md) | one running copy of a program, as `tauri-plugin-single-instance` 2 |
| [`rs_tauri_specta`](rs_tauri_specta/README.md) | the commands and events of a program and their TypeScript, as `tauri-specta` 2.0.0-rc.21 |
| [`rs_tempfile`](rs_tempfile/README.md) | temporary files and directories, as `tempfile` 3 |
| [`rs_tokio`](rs_tokio/README.md) | tasks, time, sync, files, processes and TCP on threads, as `tokio` 1 |
| [`rs_tokio_postgres`](rs_tokio_postgres/README.md) | PostgreSQL client, as `tokio-postgres` 0.7 |
| [`rs_tokio_stream`](rs_tokio_stream/README.md) | streams of channels and time, as `tokio-stream` 0.1 |
| [`rs_tokio_util`](rs_tokio_util/README.md) | codecs and cancellation tokens, as `tokio-util` 0.7 |
| [`rs_toml`](rs_toml/README.md) | TOML, as `toml` |
| [`rs_totp_rs`](rs_totp_rs/README.md) | the codes of authenticator apps, as `totp-rs` |
| [`rs_tower`](rs_tower/README.md) | services and layers, as `tower` 0.5 |
| [`rs_tower_http`](rs_tower_http/README.md) | layers for HTTP and files served, as `tower-http` 0.6 |
| [`rs_tracing`](rs_tracing/README.md) | events and levels, as `tracing` 0.1 |
| [`rs_tracing_log`](rs_tracing_log/README.md) | log records as events, as `tracing-log` 0.2 |
| [`rs_tracing_opentelemetry`](rs_tracing_opentelemetry/README.md) | spans for OpenTelemetry, as `tracing-opentelemetry` 0.32 |
| [`rs_tracing_subscriber`](rs_tracing_subscriber/README.md) | events as text, as `tracing-subscriber` 0.3 |
| [`rs_tungstenite`](rs_tungstenite/README.md) | WebSockets, as `tungstenite` 0.27 |
| [`rs_unicode_width`](rs_unicode_width/README.md) | width of text in terminal columns, as `unicode-width` |
| [`rs_url`](rs_url/README.md) | URLs, as `url` 2 |
| [`rs_uuid`](rs_uuid/README.md) | UUIDs, as `uuid` 1 |
| [`rs_webauthn_rs`](rs_webauthn_rs/README.md) | passkeys for a server, as `webauthn-rs` 0.5 |
| [`rs_webauthn_rs_core`](rs_webauthn_rs_core/README.md) | the part of `webauthn-rs-core` 0.5 that passkeys need |
| [`rs_webauthn_rs_proto`](rs_webauthn_rs_proto/README.md) | the types of `webauthn-rs-proto` 0.5 |
| [`rs_windows_native_keyring_store`](rs_windows_native_keyring_store/README.md) | the Windows Credential Manager, as `windows-native-keyring-store` 1 |
| [`rs_zeroize`](rs_zeroize/README.md) | wiping secrets from memory, as `zeroize` 1 |
| [`rs_zip`](rs_zip/README.md) | ZIP archives, as `zip` |

## Working on a package

Run these in the package's folder:

```sh
shibac fmt --check
shibac test
```

`cargo test --workspace` does this for every package.

`scripts/package.sh` puts the packages in `dist/registry/` and in the release. They are
also in the [public registry](https://github.com/pafera/shiba-packages), where a version
never changes: raise the `version` of a package when you change it.
To use another registry, set `SHIBA_REGISTRY`, or `[registries.default]` in
`~/.shiba/config.toml`.

## Licences

The packages are under GPL-3.0-or-later with the
[runtime exception](../RUNTIME-EXCEPTION.md): a program that uses one may have any
licence. Some contain code or data from other projects. Those have a `NOTICE` file that names the project, its licence and
the files it applies to. If you add such code, add or update the `NOTICE`.
