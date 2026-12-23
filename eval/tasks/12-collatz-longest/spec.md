# Longest Collatz chain

The program receives one command-line argument, an integer `N` of at least 1.

The Collatz chain of a start value `s` repeatedly applies `n -> n / 2` when `n` is even and `n -> 3n + 1` when `n` is odd, stopping when `n` reaches 1. Its length is the number of values in the chain including `s` and the final 1 (the chain of 1 has length 1; the chain of 6 is 6 3 10 5 16 8 4 2 1, length 9). Intermediate values exceed 32 bits for some starts, so use 64-bit arithmetic.

Among all start values `1 <= s <= N`, find the one with the longest chain; on a tie, the smallest such `s`. Print three lines:

1. `start S` — that start value;
2. `length L` — its chain length;
3. `peak P` — the largest value in its chain.

Output nothing else.
