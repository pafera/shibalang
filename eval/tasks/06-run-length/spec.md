# Run-length encoding

Read standard input line by line until end of input. Each line is a command word, one space, and a non-empty payload of ASCII characters that contains no spaces.

- `encode PAYLOAD`: the payload holds no decimal digits. Replace every maximal run of one repeated character `c` of length `n` by the decimal number `n` followed by `c` (the count is always written, even when it is 1). Print the result.
- `decode PAYLOAD`: the payload is a sequence of pairs, each a decimal count of one or more digits (at least 1) followed by one non-digit character `c`. Print each `c` repeated count times, in order.

Print one output line per input line and nothing else.
