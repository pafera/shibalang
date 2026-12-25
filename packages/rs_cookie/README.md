# rs_cookie

Cookies and jars of them, with the API of the Rust crate `cookie` 0.18, for programs made by
`shibac import`.

```shiba
use rs_cookie::Cookie
use rs_cookie::SameSite

let cookie = Cookie::build(("id", "7")).path("/").http_only(true).same_site(SameSite::Lax).build()
assert_eq(cookie.to_string(), "id=7; HttpOnly; SameSite=Lax; Path=/")
assert_eq(Cookie::parse("id=7; Secure").unwrap().secure(), Some(true))
```

- `Cookie` and `CookieBuilder`, `Cookie::parse` and `split_parse`, `Expiration`, `SameSite` and
  `CookieJar` with its `delta`.
- Feature `percent-encode`: `parse_encoded`, `split_parse_encoded` and `encoded`.

Differences from Rust:

- `max_age` is a `std::time::Duration`, and a date is a `std::time::SystemTime`. The crate has
  the types of `time`.
- `CookieJar::iter` and `delta` give cookies in the order they were added. In the crate that
  order is random.
- `ParseError::Utf8Error` has no cause.

Left out, so a use of one does not compile: signed, private and prefixed jars, and the methods
that give the parts of the text that was parsed (`name_raw` and the others).
