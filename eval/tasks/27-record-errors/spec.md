# Records that fail in different ways

Read all of standard input. Each line is a record: a name and a score separated by spaces.

A line is valid when it has exactly two fields, the name is at most 8 characters long, and the score is an integer from 0 to 100. For a valid line print `ok name score`. For an invalid one print `error: reason`, where the reason is the `Display` text of a custom error type:

- `expected 2 fields, got N`
- `name is longer than 8 characters`
- `not a number: TEXT`
- `score out of range: N`

Finally print `valid V invalid I`.

The parse must be a `Result<Record, Error>` built with `?` across at least two functions, and the error type must be an `enum` with a `Display` impl.

Output nothing else.
