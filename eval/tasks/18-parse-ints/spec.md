# Parse integers with Result

Write your own parser from text to a signed 32-bit integer (do not call a library integer parser). It returns a result type holding either the value or an error, with the error kinds defined as an enum: empty input, no digits, an invalid character (carrying the character and its index), and out of range.

Read standard input line by line until end of input; lines are numbered from 1. For each line, remove leading and trailing spaces and tabs, then parse the remaining text `T` by these rules, in this order:

1. `T` is empty: error `empty`.
2. An optional leading `+` or `-` is the sign. If any character after it is not an ASCII digit `0`-`9`, the error is `invalid character 'C' at index I`, where `C` is the first such character and `I` its 0-based index within `T` (the sign, if present, is index 0).
3. No digits follow the sign: error `no digits`.
4. The value lies outside -2147483648 ..= 2147483647: error `out of range` (the text may have arbitrarily many digits).

Print `line N: ok V` for a value `V` (in decimal, no `+`, `-0` prints as `0`) or `line N: error: MESSAGE`. After all input, print `sum S`, the sum of all parsed values (it may exceed 32 bits), and then `ok K errors E` with the two counts.

The input is ASCII. Output nothing else.
