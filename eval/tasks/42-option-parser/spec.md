# Parse schedule entries

Read all of standard input. Each line is a schedule entry of the form

`START[-END] [LABEL]`

`START` and `END` are times written `H:MM` or `HH:MM` (24-hour clock; hours 0 to 23, minutes exactly two digits, 00 to 59). `END` is optional and, when present, must be strictly later than `START`. `LABEL` is optional: it is everything after the first run of spaces that follows the time part, with surrounding spaces removed. Skip empty lines.

For a valid entry print `START END LABEL`, where `START` and `END` are minutes since midnight as decimal integers, `END` is `-` when the entry has no end, and `LABEL` is `-` when it has no label. When the entry has an end, also append ` (M min)` with its length in minutes.

An invalid entry prints `invalid: ` followed by the line as it was read. Entries are invalid when a time does not follow the form above, when `END` is not later than `START`, or when `-` is not followed by a time.

Output nothing else.
