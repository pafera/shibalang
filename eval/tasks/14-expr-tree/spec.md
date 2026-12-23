# Expression tree

Define an expression tree as a recursive enum (a sum type): a node is either an integer literal or a binary operation (`+`, `-`, `*`, `/`) owning its two sub-expressions.

Read standard input line by line until end of input. Each line is an expression in Reverse Polish Notation: tokens separated by single spaces, each token either an operator `+ - * /` or a signed decimal integer (such as `7` or `-4`). Build the tree from the tokens with a stack, then print one line:

- if the tokens do not form exactly one expression (a token that is neither an operator nor an integer, an operator without two operands, more than one value left at the end, or an empty line), print `malformed`;
- otherwise print `INFIX = VALUE`. `INFIX` writes every binary operation as `(LEFT OP RIGHT)` with single spaces around the operator and literals in decimal, so the outermost operation is parenthesized too and a lone literal has no parentheses. `VALUE` is the result in signed 64-bit integer arithmetic, with `/` truncating toward zero; if any division by zero is evaluated, `VALUE` is `error: division by zero` instead. Intermediate results fit in 64 bits.

Output one line per input line and nothing else.
