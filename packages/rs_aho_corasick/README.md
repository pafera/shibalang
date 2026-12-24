# rs_aho_corasick

Finds many strings in one pass, with the API of the Rust crate `aho-corasick` 1, for
programs made by `shibac import`.

```shiba
use rs_aho_corasick::AhoCorasick

fn main() {
    let finder = AhoCorasick::new(["fox", "dog"]).unwrap()
    for found in finder.find_iter("the fox and the dog") {
        println("{} at {}", found.pattern().as_usize(), found.start())
    }
}
```

- `AhoCorasick`: `new`, `builder`, `find`, `find_iter`, `is_match`, `replace_all`
  and `patterns_len`.
- The builder has `match_kind` (`Standard`, `LeftmostFirst`, `LeftmostLongest`) and
  `ascii_case_insensitive`.
- `Input` has `new`, `span` and `range`.

Differences from Rust: it walks a tree of the patterns from each place in the text, so
a search takes at most the length of the text times that of the longest pattern.

Left out: overlapping and anchored searches, and streams.
