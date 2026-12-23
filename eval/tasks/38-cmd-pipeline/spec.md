# Run a pipeline of programs

Read all of standard input. Each non-empty line is one stage: a program name followed by its arguments, split on whitespace (there is no quoting). The programs are found on `PATH`.

Run the stages in order. The first stage gets an empty standard input; every later stage gets the full standard output of the stage before it as its standard input. Capture each stage's standard output; its standard error is discarded.

After each stage print `stage N: PROGRAM exit CODE`, where `N` counts from 1 and `CODE` is the stage's exit code. After the last stage print `output:` followed by each line of that stage's captured output, each on its own line prefixed with `> `.

Output nothing else.
