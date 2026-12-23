# Read byte ranges from a file

Make a directory named `shiba_eval_range_PID` inside the system temporary directory (`PID` is this process's id) and create `data.txt` in it, holding exactly 100 bytes: byte number `i` (counting from 0) is the lowercase letter `a` advanced by `i mod 26`, so the file is `abcdefghijklmnopqrstuvwxyzabcd...`.

Read all of standard input. Each line holds an offset and a length (at most 64), separated by a space. For each line, read up to `length` bytes starting at byte `offset` with a positioned read, without moving a shared file position, and print

`OFFSET LENGTH -> N bytes: "TEXT"`

where `N` is the number of bytes actually read (fewer than `length` near the end of the file, and 0 at or past the end) and `TEXT` is those bytes as text.

At the end remove the directory with everything in it. Output nothing else.
