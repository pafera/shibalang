# Emit one JSON object per record

Read all of standard input. Each line holds a name and a score, separated by spaces; a line without exactly two fields is skipped.

Print one compact JSON object per record, on one line, with its keys in this order:

`{"name":"NAME","score":"SCORE","grade":"GRADE"}`

`SCORE` is the score exactly as it was written, and `GRADE` is `A` for a score of 90 or more, `B` for 70 or more, and `C` otherwise. There is no whitespace anywhere in the object.

Output nothing else.
