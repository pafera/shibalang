# Matrix multiply

Read all of standard input as a sequence of whitespace-separated integers. It holds one or more pairs of matrices `A` and `B`, one after another. Each matrix is written as its row count `R`, its column count `C`, and then its `R * C` entries in row-major order. All entries and all products fit in a signed 64-bit integer.

For each pair, in order:

- if the column count of `A` equals the row count of `B`, print a header line `RA x CB` (the row count of `A`, ` x `, the column count of `B`), then the product `A * B`, one row per line, entries separated by single spaces;
- otherwise print one line `mismatch RA x CA * RB x CB` with the four dimensions.

Output nothing else.
