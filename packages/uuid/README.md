# uuid

Makes, reads and prints UUIDs (RFC 9562) in pure shiba.

```toml
[dependencies]
uuid = "0.1"
```

```shiba
use uuid::Uuid

fn main() {
    let id = Uuid::new_v4()
    println("{id}")   // for example f47ac10b-58cc-4372-a567-0e02b2c3d479
    assert(uuid::parse(&id.to_string()).unwrap() == id)
}
```

| item | what it does |
|---|---|
| `Uuid::new_v4() -> Uuid` | a random UUID from the system's secure random source |
| `Uuid::nil()`, `is_nil()` | the UUID with all zeros |
| `Uuid::from_bytes([u8; 16])`, `as_bytes()` | from and to bytes |
| `version()`, `variant()` | the version (4 for `new_v4`) and variant (2 for RFC 9562) |
| `uuid::parse(&str) -> Result<Uuid, String>` | reads 36 characters with hyphens, 32 digits, or either in `{}` |

It prints in lowercase with hyphens. UUIDs can be compared, sorted and used as
map keys. Only version 4 can be created.
