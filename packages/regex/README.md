# regex

Regular expressions in pure shiba. The time to match grows in step with the
length of the text, so no pattern can make it hang.

```toml
[dependencies]
regex = "0.1"
```

```shiba
use regex::Regex

fn main() {
    let regex = Regex::new("(?P<word>\\w+)@(?P<host>\\w+)").unwrap()
    let text = "a@b c@d"
    for m in regex.find_iter(text) {
        println("{}..{}", m.start, m.end)
    }
    let first = regex.captures(text).unwrap()
    println("{}", first.group(1, text).unwrap())                // a
    println("{}", regex.replace_all(text, "${word} at ${host}")) // a at b c at d
}
```

## API

| item | what it does |
|---|---|
| `Regex::new(pattern) -> Result<Regex, Error>` | compiles a pattern |
| `RegexBuilder::new(pattern).size_limit(n).nest_limit(n).build()` | the same, with your own limits |
| `is_match(text)` | whether the pattern is found |
| `find(text)`, `find_from(text, start)` | the first `Match { start, end }` |
| `find_iter(text) -> Vec<Match>` | all matches |
| `captures(text)`, `captures_from(text, start)`, `captures_iter(text)` | matches with their groups |
| `Captures::group(index, text)`, `start(index)`, `end(index)` | one group; `None` if it took no part |
| `group_index(name)`, `group_names()`, `captures_len()` | the groups of the pattern |
| `replace(text, template)`, `replace_all(text, template)` | `$1`, `${1}`, `$name` and `${name}` are groups; `$$` is a dollar sign |
| `split(text) -> Vec<String>` | the parts between matches |
| `is_match_bytes`, `find_bytes`, `find_from_bytes` | the same for bytes |
| `cache()`, `captures_cache()` and the `_with` methods | reuse memory between searches |
| `searcher()` | many searches in turn, from any place, without memory for each |
| `regex::regex::escape(text)` | a pattern that matches exactly `text` |

Positions are byte offsets.

## Syntax

| pattern | meaning |
|---|---|
| `abc`, `\.`, `\n`, `\t`, `\x41`, `\x{1f600}`, `\u0041` | characters |
| `.` | any character but a newline |
| `[abc]`, `[^abc]`, `[a-z]`, `[[:alpha:]_]` | one of a set |
| `[\w&&[^a-c]]`, `[\w--a]`, `[a-c~~b-d]` | in both sets, in the first only, in just one |
| `\d \w \s`, `\D \W \S` | digit, word character, space (Unicode), and the opposites |
| `\p{Greek}`, `\pL`, `\p{sc=Greek}`, `\P{...}` | Unicode properties |
| `^ $`, `\A \z`, `\b \B` | start and end, and word boundaries |
| `(...)`, `(?:...)`, `(?P<name>...)`, `(?<name>...)` | groups |
| `a\|b` | either |
| `* + ? {m} {m,} {m,n}` | repeat; add `?` for the shortest match |
| `(?i)`, `(?m)`, `(?s)`, `(?x)`, `(?i:...)` | flags: ignore case, lines, dot matches newline, free spacing |

## Speed

A pattern keeps what it learned about texts for the next search: mostly a few KiB,
and at most about 14 MiB for each of up to 8 threads that search at the same time. `searcher()` is the fastest way
to walk through matches one at a time:

```shiba
let mut searcher = regex.searcher()
let mut at = 0
while let Some(m) = searcher.find(text.as_bytes(), at) {
    at = m.end // for a pattern that matches no empty text
}
```

## Changes

- 0.1.2: `searcher()` is new. The module `regex::literal`, which was not described
  here, is gone. A group that is repeated 0 times, as in `(a){0}`, is no longer
  counted, as in Rust.

## Limits

- No look-around and no backreferences.
- A pattern may compile to at most 10 MiB, nest 250 groups deep and repeat 1000
  times in `{m,n}`. `RegexBuilder` changes the first two.
- A repeated group, as in `(a)+`, keeps its last match.

## Development

`src/unicode.shiba` is generated. `python3 tools/gen_unicode.py` writes the
tables for `\d`, `\w`, `\s` and `(?i)`. `tools/gen_properties.rs`, with
`tools/gen_properties.Cargo.toml` as its manifest, writes the `\p{...}` tables
for the end of the file, and `fixtures/properties.txt`. Run `shibac fmt`
afterwards.

The Unicode tables come from other projects. See [NOTICE](NOTICE).
