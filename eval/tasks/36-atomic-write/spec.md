# Replace a file atomically

Read all of standard input; each line is a payload. Make a directory named `shiba_eval_atomic_PID` inside the system temporary directory (`PID` is this process's id). In it, `config.txt` is the target file.

For each payload, in order, replace `config.txt` atomically: write the payload (without its line break) to `config.txt.tmp` in the same directory, flush it to disk, then rename it over `config.txt`. After each replacement, read `config.txt` back and print:

`wrote N bytes: CONTENT`
`temp file left: BOOL`

`N` is the length of the payload in bytes, `CONTENT` is what was read back, and `BOOL` is `true` if `config.txt.tmp` still exists and `false` otherwise.

At the end print `files: ` followed by the names in the directory, sorted and separated by a single space, then remove the directory with everything in it.

Output nothing else.
