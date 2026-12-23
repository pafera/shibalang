# A view over a line

Read all of standard input. For each line print `vowels V longest W letters L`, where

- `V` is the number of lowercase vowels (`a`, `e`, `i`, `o`, `u`) in the line,
- `W` is the longest run of non-space characters (the first one when several are equally long, and `-` when the line has none),
- `L` is the line's length in bytes.

The program must define `struct View<'a> { data: &'a str }` with three methods that take `&self`: `vowels() -> usize`, `longest() -> &str` and `letters() -> usize`, and it must read each line through one.

Output nothing else.
