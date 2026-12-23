# url

Parses, builds and joins URLs (RFC 3986) in pure shiba.

```toml
[dependencies]
url = "0.1"
```

```shiba
fn main() {
    let base = url::parse("https://example.com/a/b/c?x=1").unwrap()
    let page = url::join(&base, "../d#top").unwrap()
    println("{page}")                             // https://example.com/a/d#top
    println("{}", url::percent_encode("a b/c"))   // a%20b%2Fc
}
```

| item | what it does |
|---|---|
| `parse(&str) -> Result<Url, String>` | splits a URL into its parts |
| `Url` | `scheme`, `userinfo`, `host`, `port`, `path`, `query`, `fragment`; prints as the URL |
| `Url::port_or_default() -> Option<u16>` | the port, or the usual one for `http`, `https`, `ws`, `wss` and `ftp` |
| `Url::query_pairs() -> Vec<(String, String)>` | the decoded query, in order |
| `join(&base, reference) -> Result<Url, String>` | resolves a link found on the page `base` |
| `percent_encode(&str) -> String` | encodes everything but letters, digits and `-._~` |
| `percent_decode(&str) -> Result<String, String>` | decodes `%XX` |
| `parse_query(&str) -> Vec<(String, String)>` | decodes `a=1&b=two+words` |

An IPv6 host is stored without its brackets.

## Limits

International host names are kept as written, not converted. The user name and
password are not checked.
