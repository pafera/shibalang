# natsort

Sorts names the way people expect: `z9` comes before `z10`. Pure shiba.

```toml
[dependencies]
natsort = "0.1"
```

```shiba
fn main() {
    let mut names = vec!["z10", "z9", "Éa", "eb"]
    names.sort_by(fn(a, b) { natsort::compare(a, b) })
    println("{names:?}")   // Éa, eb, z9, z10
}
```

| function | what it does |
|---|---|
| `compare(a, b) -> Ordering` | compares two names |
| `fold(text) -> Vec<char>` | the simplified form that `compare` uses |

Digits compare as numbers. Case and accents are ignored; if two names are then
the same, their bytes decide. The order matches `natural_lexical_cmp` of the
Rust crate `lexical-sort`.

Accents are known for Latin letters used in European languages. Other scripts
sort by code point.

Part of the table comes from another project. See [NOTICE](NOTICE).
