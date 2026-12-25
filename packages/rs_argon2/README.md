# rs_argon2

The Rust crate `argon2` 0.5, with `password-hash` 0.5 as its module `password_hash`, for
programs made by `shibac import`.
In a new program, use [`argon2`](../argon2/README.md), which does the hashing here.

```shiba
use rs_argon2::password_hash::rand_core::OsRng
use rs_argon2::password_hash::SaltString
use rs_argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier}

fn main() {
    let salt = SaltString::generate(&mut OsRng)
    let text = Argon2::default().hash_password(b"secret", &salt).unwrap().to_string()
    println("{text}")
    let hash = PasswordHash::new(&text).unwrap()
    println("{}", Argon2::default().verify_password(b"secret", &hash).is_ok())
}
```

Hashes are compared, and Base64 is read and written, in a time that does not depend on
their bytes. Argon2d, and Argon2id after its first half pass, read memory in an order that
depends on the password, as RFC 9106 has it.

## Differences from Rust

- There is no `Block`, `hash_password_into_with_memory` or `fill_memory`.
- There is no feature `zeroize`: passwords and memory are not wiped after use.
- `rand_core` has only `RngCore`, `CryptoRng`, `CryptoRngCore` and `OsRng`, without the
  calls that return an error.
- The `Params` of your own `PasswordHasher` implement `FromHash` in place of
  `TryFrom<&PasswordHash>`.
- `u32::try_from(value)` of a `Value` is `value.decimal()`.
- `Output` has no `ConstantTimeEq`; `==` takes constant time.
- `Encoding::decode` and the passwords of `PasswordHash::generate` and `verify_password` are
  `std::convert::AsBytes`: text, a slice, an array or a `Vec<u8>`.
- `Ident::new` and `Ident::new_unwrap` are not `const fn`.
