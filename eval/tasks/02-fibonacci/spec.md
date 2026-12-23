# Fibonacci numbers

The program receives one command-line argument, an integer `N` between 1 and 94.

Print the first `N` Fibonacci numbers, `F(0)` through `F(N-1)`, where `F(0) = 0`, `F(1) = 1` and `F(k) = F(k-1) + F(k-2)`. Each line is `k F(k)`: the index, one space, the value in decimal. Use unsigned 64-bit arithmetic; `F(93)` is the largest Fibonacci number that fits, and the program must not overflow while computing the numbers it prints.

Output nothing else.
