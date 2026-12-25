# aead

AES-256-GCM (NIST SP 800-38D), ChaCha20-Poly1305 (RFC 8439), XChaCha20-Poly1305
and encrypted cookies, in pure shiba.

```toml
[dependencies]
aead = "0.1"
```

```shiba
use aead::cookie

fn main() {
    let key = cookie::Key::generate()
    let sealed = cookie::encrypt(&key, "session", "user=ada")
    println("{}", cookie::decrypt(&key, "session", &sealed).unwrap())
}
```

## AES-256-GCM

Nonces are 12 bytes and tags are 16 bytes. Never use the same nonce twice with
one key. `seal_random` picks a random nonce for you.

| function | what it does |
|---|---|
| `seal(&key, &nonce, aad, plaintext) -> Vec<u8>` | returns the ciphertext followed by the tag |
| `open(&key, &nonce, aad, sealed) -> Result<Vec<u8>, Error>` | decrypts; `Error` if anything does not match |
| `Aes256Gcm::new(&key)` | expands the key once; has `seal` and `open` as above |
| `Aes256Gcm::seal_random(aad, plaintext) -> Vec<u8>` | returns nonce, ciphertext and tag |
| `Aes256Gcm::open_random(aad, data) -> Result<Vec<u8>, Error>` | reads what `seal_random` wrote |

The key is `[u8; 32]` and the nonce is `[u8; 12]`.

## ChaCha20-Poly1305

`ChaCha20Poly1305::new(&key)` has `seal` and `open` with the same arguments and the
same rule: never use a nonce twice with one key. `XChaCha20Poly1305` has them too, with a
nonce of 24 bytes, which can be random for every message.

## Cookies

The format is the private jar of the Rust `cookie` crate: base64 of nonce,
ciphertext and tag, with the cookie name as associated data.

| function | what it does |
|---|---|
| `cookie::Key::from(&[u8]) -> Option<Key>` | uses the first 64 bytes; `None` if there are fewer |
| `cookie::Key::generate() -> Key` | a random key |
| `Key::signing()`, `Key::encryption()` | the first and second 32 bytes |
| `cookie::encrypt(&key, name, value) -> String` | uses a new nonce for each call |
| `cookie::decrypt(&key, name, value) -> Option<String>` | `None` if the value was changed or is not UTF-8 |

## Security

No memory access or branch depends on the key or the data. The tag is compared
in constant time, and nothing is decrypted unless the tag matches.
