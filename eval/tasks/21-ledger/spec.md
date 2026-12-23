# Ledger totals

Read all of standard input. Each line holds a category and an amount, separated by spaces: the category is a word, the amount an integer that may be negative. Blank lines and lines that do not hold exactly two fields are ignored.

Print one line per category, `category total` (the category, one space, the sum of its amounts), sorted by category in increasing byte order. Then print `grand N`, where `N` is the sum of every amount, and `entries K`, where `K` is the number of lines counted.

The package already has a `ledger` module in `src/ledger.shiba` (Rust: `ledger.rs`) that holds `Entry`, `totals` and `total`. Use it; do not repeat its logic.

Output nothing else.
