# A postfix calculator on a generic stack

Read all of standard input. Each line is an expression in postfix notation: integers and the operators `+`, `-` and `*`, separated by spaces. Print the value of each expression, or `malformed` when the tokens do not leave exactly one value on the stack.

The package already has a `stack` module in `src/stack.shiba` (Rust: `stack.rs`) that holds a generic `Stack<T>` with `new`, `push`, `pop` and `len`. Use it; do not write your own stack.

Output nothing else.
