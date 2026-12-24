# rs_regex

Regular expressions with the API of the Rust crate `regex`, over the package
[`regex`](../regex/README.md), for programs made by `shibac import`.

```shiba
use rs_regex::Regex

fn main() {
    let pair = Regex::new(r"(?<key>\w+)=(\w+)").unwrap()
    println("{}", pair.replace_all("a=1 b=2", "$2:${key}"))
}
```

Differences from Rust:

- `find_iter`, `captures_iter` and `split` search the whole text before they give the
  first match.
- `Error` is one type with a message.

Left out: `regex::bytes`, `RegexSet`, `CaptureLocations`, `NoExpand`, and word ends
`\<` and `\>`.
