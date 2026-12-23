# An adapter that skips repeats

Read all of standard input and split it into whitespace-separated words.

Define a generic iterator adapter `SkipRepeats` that wraps any iterator of `&'a str` and yields the same borrowed `&'a str` items, skipping an item equal to the one it yielded just before (only consecutive repeats are skipped). Implement `Iterator` for it.

Run the words through it and print `kept: W1 W2 ...` (the yielded words, single-space separated; just `kept:` when there are none), then `dropped: N` with the number of words skipped.

Output nothing else.
