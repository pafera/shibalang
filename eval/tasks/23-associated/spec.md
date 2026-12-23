# A trait with an associated type

Read all of standard input. The first line holds a number `N`; each later line holds a word.

Print three lines:

- `numbers C`, how many values a countdown from `N` yields (that is, `N`),
- `words W`, how many words were read,
- `total T`, the sum of the countdown's values.

The program must define `trait Source { type Item; fn next(&mut self) -> Option<Self::Item> }` with two implementors — a `Countdown` yielding `i64` values and a `Words` list yielding `String` values — and one generic `fn drain<S>(source: &mut S) -> usize where S: Source` that counts what a source yields. Both counts come from `drain`.

Output nothing else.
