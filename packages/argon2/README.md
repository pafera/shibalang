# argon2

Argon2 password hashing (RFC 9106, versions 0x13 and 0x10) in pure shiba. It supports
Argon2d, Argon2i and Argon2id.

```toml
[dependencies]
argon2 = "0.1"
```

```shiba
use argon2::Params

fn main() {
    let params = Params::defaults()
    let encoded = argon2::hash_encoded(b"secret", b"a unique salt", &params)
    // $argon2id$v=19$m=19456,t=2,p=1$<salt>$<tag>
    println("{}", argon2::verify_encoded(&encoded, b"secret").unwrap())
}
```

| function | what it does |
|---|---|
| `hash_encoded(password, salt, &params) -> String` | an Argon2id hash as a PHC string |
| `hash_raw(variant, password, salt, &params) -> Vec<u8>` | the raw tag; `variant` is `Variant::D`, `I` or `Id` |
| `hash_raw_with_version(variant, version, ..) -> Vec<u8>` | the same for version 0x10 or 0x13 |
| `verify_encoded(encoded, password) -> Result<bool, Error>` | `Err` if the string is not valid |
| `verify_encoded_limited(encoded, password, max_memory_kib)` | the same, with your own memory limit |
| `verify_encoded_with(encoded, password, &Limits)` | the same, with your own limits for memory, passes and lanes |
| `Params::new(m_cost, t_cost, p_cost, output_len)` | sets the costs; `m_cost` is in KiB |
| `Params::defaults()` | 19 MiB, two passes, one lane, 32-byte tag |

`Params::secret` and `Params::ad` hold the optional secret key and associated
data. Both are empty by default.

## Limits

- The salt must be at least 8 bytes and different for each password. The
  package does not make one for you.
- `hash_raw` and `hash_encoded` panic if the parameters break RFC 9106.
- `verify_encoded` refuses a string that asks for more than `MAX_MEMORY_KIB`
  (4 GiB), `MAX_PASSES` (16) or `MAX_LANES` (64).
- Lanes run one after another, not in parallel.
