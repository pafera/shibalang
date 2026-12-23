# Binary search

Read standard input. The first line holds a strictly increasing list of integers separated by single spaces. Every following line holds one integer query. All numbers fit in a signed 64-bit integer.

Implement binary search yourself (do not use a library search function). For each query, in order, print one line:

- `Q found at I` if the query `Q` is in the list, where `I` is its 0-based index;
- `Q not found, insert at I` otherwise, where `I` is the index at which `Q` would have to be inserted to keep the list sorted (0 if it is smaller than every element, the list length if it is larger than every element).

Then print a final line `probes P`, where `P` is the total number of list elements your searches compared against, summed over all queries, using this exact procedure: keep a half-open range `[lo, hi)` starting as `[0, len)`; while `lo < hi`, probe `mid = lo + (hi - lo) / 2` (integer division) and count one probe; if the element equals the query, stop (found at `mid`); if it is less than the query set `lo = mid + 1`, otherwise set `hi = mid`. When the loop ends without finding the query, the insertion index is `lo`.

Output nothing else.
