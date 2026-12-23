# Summarize a JSON object

Read all of standard input. Each line is one JSON object holding `name` (a string), `items` (an array of integers) and `active` (a boolean).

For each line print `name count sum max active`, where `count` is the number of items, `sum` their sum, `max` the largest one (0 when the array is empty), and `active` is `yes` or `no`. A line that is not such an object prints `malformed`.

Output nothing else.
