# encoding

Hex, base64, base32 and percent encodings in pure shiba.

```toml
[dependencies]
encoding = "0.1"
```

```shiba
use encoding::Engine
use encoding::hex
use encoding::percent

fn main() {
    let bytes = hex::decode("6869").unwrap()
    println("{}", Engine::UrlSafeNoPad.encode(&bytes))
    let pairs = percent::form_parse("q=two+words&page=2")
    println("{}", pairs[0].1)   // two words
}
```

Every `decode` returns `Result<_, DecodeError>`. The error has `index()`, the
byte where decoding stopped, and `message()`. It prints both.

| function | what it does |
|---|---|
| `hex::encode(&[u8])`, `hex::encode_upper(&[u8])` | lowercase or uppercase hex |
| `hex::decode(&str)` | accepts both cases; refuses spaces |
| `Engine::encode(&[u8])`, `Engine::decode(&str)` | base64; see the engines below |
| `base32::encode(&[u8])`, `base32::decode(&str)` | RFC 4648 base32; decoding accepts both cases and missing padding |
| `percent::encode_component(&str)` | keeps the same characters as JavaScript's `encodeURIComponent` |
| `percent::encode_path(&str)` | the same, and also keeps `/` |
| `percent::decode(&str)` | decodes `%XX`; `+` stays `+` |
| `percent::decode_bytes(&str)` | the same, as bytes |
| `percent::form_decode(&str)` | the same, but `+` is a space |
| `percent::form_parse(&str) -> Vec<(String, String)>` | decoded pairs of `a=1&b=2`, in order |

| engine | last two characters | padding |
|---|---|---|
| `Engine::Standard` | `+ /` | yes |
| `Engine::UrlSafe` | `- _` | yes |
| `Engine::StandardNoPad` | `+ /` | no |
| `Engine::UrlSafeNoPad` | `- _` | no |

Every engine accepts input with or without padding. Base64 and base32 decoding
refuse input with extra non-zero bits after the last byte.
