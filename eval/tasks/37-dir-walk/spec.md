# Walk a directory tree

Make a directory named `shiba_eval_walk_PID` inside the system temporary directory (`PID` is this process's id). Read all of standard input; each line holds a relative path and a size, separated by a space. For each line create that file under the directory (creating its parent directories) with exactly SIZE bytes of content.

Then walk the whole tree recursively and print one line per regular file, `PATH SIZE`, where `PATH` is the path relative to the directory, with `/` separators, and `SIZE` is the file's size in bytes. The lines are sorted by `PATH` in plain byte order. Directories get no line.

Finally print `total: F files, B bytes` and remove the directory with everything in it.

Output nothing else.
