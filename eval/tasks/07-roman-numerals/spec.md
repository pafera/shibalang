# Roman numerals

The program receives one or more command-line arguments, each an integer from 1 to 3999.

For each argument, in order, convert it to a Roman numeral in standard subtractive form (`I V X L C D M`, with `IV`, `IX`, `XL`, `XC`, `CD`, `CM`; for example 1994 is `MCMXCIV`). Then convert that numeral back to an integer by parsing it (do not reuse the original number), and print one line `N ROMAN BACK`: the argument, the numeral and the parsed value, separated by single spaces.

Output nothing else.
