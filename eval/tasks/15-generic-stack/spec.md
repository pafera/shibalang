# Generic stack

Write a generic stack type `Stack<T>` (one definition, no per-type copies) with operations `push(T)`, `pop()` returning an optional `T`, `peek()` returning an optional reference to the top, `len()` and `is_empty()`. Use it twice in the program: a `Stack` of signed 64-bit integers (the value stack) and a `Stack` of strings (the history).

Read standard input line by line until end of input. Each line is one command:

- `push N` — push the integer `N` onto the value stack;
- `pop` — pop the top value and print it;
- `peek` — print the top value without removing it;
- `dup` — push a copy of the top value;
- `add`, `sub`, `mul` — pop `b`, then pop `a`, and push `a + b`, `a - b` or `a * b`;
- `size` — print the number of values on the stack.

If `pop`, `peek` or `dup` finds the value stack empty, print `error: empty`. If `add`, `sub` or `mul` finds fewer than two values, print `error: need two values` and leave the stack unchanged. A command that did not print an error is pushed, as its exact line text, onto the history stack.

After all input, print `history:` and then pop every entry off the history stack, printing each on its own line (so the most recent command comes first).

Output nothing else.
