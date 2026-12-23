# Anagram groups

Read all of standard input and split it into words on whitespace. Words are lowercase ASCII letters. Two words are anagrams when they consist of the same letters with the same multiplicities; the key of a word is its letters sorted in increasing order (the key of `listen` is `eilnst`).

Group the words by key using a hash map. A word that appears more than once counts once. Print one line per group that holds at least two distinct words: `KEY: W1 W2 ...`, the key, a colon, one space, and the group's distinct words in increasing alphabetical order separated by single spaces. Order the lines by group size from largest to smallest, and groups of equal size by key in increasing alphabetical order. Then print a final line `groups G singles S`, where `G` is the number of lines printed and `S` the number of keys that have exactly one distinct word.

Output nothing else.
