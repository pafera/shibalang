# A bit-set sieve

Read one line of standard input: a positive integer `N`.

Count the primes below `N` with a sieve over a `Vec<u64>`: bit `p % 64` of word `p / 64` is set when `p` is composite. Use the integer methods `bit_and`, `bit_or` and `shl`; do not use `&`, `|` or `<<`.

Print `primes P sum S`, where `P` is how many primes are below `N` and `S` their sum.

Output nothing else.
