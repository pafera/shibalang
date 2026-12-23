# Records that borrow their input

Read all of standard input into one string. Each line has the form `name:dept:score`, where `score` is a non-negative integer. A line that does not have exactly three `:`-separated fields, or whose score is not an integer, is bad.

The program must define `struct Record<'a> { name: &'a str, dept: &'a str, score: u32 }` whose `name` and `dept` are slices of the input (no copies), and a function that parses one line into `Option<Record>`.

Print the good records sorted by `dept`, then by `name` (both ascending, byte order), one per line as `dept name score`. Then print `bad: N` with the number of bad lines. Blank lines are bad.

Output nothing else.
