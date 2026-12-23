# diff

Line and character diffs in pure shiba. The results are the same as those of
the Rust `similar` crate 2.7 with its Myers algorithm.

```toml
[dependencies]
diff = "0.1"
```

```shiba
fn main() {
    print("{}", diff::unified("a\nb\nc\n", "a\nB\nc\n", 3, "a/f", "b/f"))
    // --- a/f
    // +++ b/f
    // @@ -1,3 +1,3 @@
    //  a
    // -b
    // +B
    //  c
}
```

| function | what it does |
|---|---|
| `lines(a, b) -> Vec<Op>` | line diff |
| `chars(a, b) -> Vec<Op>` | character diff; positions count characters |
| `lines_with`, `chars_with` | the same, with a time limit |
| `changes(&ops) -> Vec<Change>` | one item per line or character; a replace becomes deletes, then inserts |
| `group_ops(&ops, context) -> Vec<Vec<Op>>` | groups of changes with `context` equal items around them |
| `hunks(&ops, context) -> Vec<Hunk>` | the same groups with their ranges and counts |
| `unified(a, b, context, header_a, header_b) -> String` | unified diff text |
| `unified_plain(a, b, context) -> String` | the same without the `---` and `+++` lines |
| `unified_with(a, b, context, headers, timeout) -> String` | optional headers and time limit |
| `counts(a, b) -> (usize, usize)` | lines added and removed |
| `counts_with(a, b, timeout)` | the same, with a time limit |
| `ratio(a, b) -> f32` | how alike two texts are by character, 0 to 1 |
| `lines_ratio(a, b)`, `ratio_of(&ops, old_len, new_len)` | the same by line, or for given ops |
| `split_lines(text)`, `line_starts(text)` | the lines as the diff sees them, and their offsets |

An `Op` has `tag`, `old_index`, `old_len`, `new_index` and `new_len`. The tag
is `Equal`, `Delete`, `Insert` or `Replace`. The indexes point into
`split_lines(a)` and `split_lines(b)`. A line ends after `\n`, `\r\n` or a
single `\r`, and keeps its line end.

## Time limit

A diff stops after one second (`default_timeout()`). The rest becomes one
replace: still correct, but not the shortest diff. The `_with` functions take
another limit, or `None` for no limit.

## Limits

There are no word diffs, byte diffs, inline changes, or Patience and LCS
algorithms.

This package is a port of `similar`. See [NOTICE](NOTICE). `tools/gen_extra.rs`
writes `fixtures/extra.json` from the real crate.
