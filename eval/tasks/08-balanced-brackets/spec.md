# Balanced brackets

Read standard input line by line until end of input. The input is ASCII. In each line, the bracket characters are `(` `)` `[` `]` `{` `}`; every other character is ignored. Character positions are 0-based.

Scan the line from left to right, keeping the currently open brackets. For each line print exactly one of:

- `mismatch at I` if a closing bracket at position `I` does not close the most recently opened bracket still open (wrong kind, or nothing is open). Report the first such position and stop scanning the line.
- `unclosed at I` if the whole line was scanned without a mismatch but some brackets are still open; `I` is the position of the most recently opened one still open.
- `ok` otherwise (including a line with no brackets).

Output one line per input line and nothing else.
