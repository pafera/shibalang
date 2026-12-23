# GCD and LCM tables

The program receives two or more command-line arguments, each a positive integer below 10000. Call them `a[0]`, `a[1]`, ... in order.

Print two tables, each with one row and one column per argument, in argument order:

1. A line `gcd`, then one line per row `i` holding `gcd(a[i], a[j])` for every column `j`.
2. A line `lcm`, then one line per row `i` holding `lcm(a[i], a[j])` for every column `j`.

Every table cell is right-aligned in a field 9 characters wide, and the cells of a row are concatenated with no other separator (so each row line is `9 * count` characters long). Compute the gcd with Euclid's algorithm; `lcm(x, y) = x / gcd(x, y) * y`.

Output nothing else.
