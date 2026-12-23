# Word frequency

Read all of standard input. A word is a maximal run of ASCII letters (`a`-`z`, `A`-`Z`); every other character separates words. Compare words case-insensitively by converting them to lowercase.

Count how many times each lowercase word occurs. Print one line per distinct word, `word count` (the word, one space, the count), sorted by count from highest to lowest, and words with equal counts in increasing alphabetical (byte) order. Then print a final line `total T distinct D`, where `T` is the number of words read and `D` the number of distinct words.

Output nothing else.
