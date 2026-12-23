# Mutable references from a split

Read one line of whitespace-separated `i64` values into a `Vec<i64>` `v`. Let `k = v.len() / 2`.

Use `split_at_mut(k)` to split `v` into `left` and `right`, collect a `Vec<&mut i64>` from each half (`lrefs` from `left`, `rights` from `right`), and, through those reference vectors only:

1. swap the values of `lrefs[i]` and `rrefs[i]` for every `i < k` (the first `k` elements of `right` pair with `left`);
2. add 100 to every element reachable through `lrefs`;
3. double every element reachable through `rrefs`.

Afterwards print `v` on one line, `{:?}` format, then `sum=S` with the sum of its elements.

Output nothing else.
