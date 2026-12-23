# Word statistics through the iterator methods

Read all of standard input. Each line holds words separated by spaces. For each line print
`words W letters L long G all A any D longest S`, where

- `W` is the number of words,
- `L` is the number of characters in the words,
- `G` is how many words are longer than 4 characters,
- `A` is `true` when every word starts with an ASCII letter and `false` otherwise (an empty line counts as `true`),
- `D` is `true` when any word holds an ASCII digit and `false` otherwise,
- `S` is the longest word (the first one when several are equally long, `-` when there is none).

Compute `W`, `L`, `G`, `A`, `D` and `S` with the `Iterator` methods `count`, `fold`, `all` and `any`; do not loop over the words by hand.

Output nothing else.
