# rs_fancy_regex

Regular expressions with look-around and back-references, with the API of the Rust
crate `fancy-regex`, for programs made by `shibac import`.

```shiba
use rs_fancy_regex::Regex

fn main() {
    let price = Regex::new(r"(?<=\$)\d+(?!\d|%)").unwrap()
    println("{}", price.find("cost: $42").unwrap().unwrap().as_str())
}
```

A pattern without look-around, back-references, atomic groups or possessive repeats
goes to the package [`regex`](../regex/README.md), and takes time in step with the
text. The others go back and try other ways, at most `backtrack_limit` times
(1,000,000 unless set); after that a search is an error.

Differences from Rust:

- A look-behind may have any length.
- `find_iter` and `captures_iter` search the whole text before they give the first match.
- Messages of errors are worded differently, and `Error` has three kinds.

Left out: conditionals `(?(1)..)`, calls of groups `\g<1>`, `\G`, `split`, `Expr`,
`Expander` and word ends `\<` `\>`.
