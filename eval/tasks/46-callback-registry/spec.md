# A callback registry that borrows locals

Define a `Registry<'a>` that stores callbacks as `Box<dyn FnMut(i32) + 'a>` (any lifetime-bounded boxed closure type that lets callbacks borrow locals of `main`), with `add(&mut self, f: Box<dyn FnMut(i32) + 'a>)` and `fire(&mut self, x: i32)`, which calls every callback in registration order with `x`.

In `main`, declare three local variables and register three callbacks that borrow them (not `move`, not `Rc`/`RefCell`):

- one adds `x` to a running `sum: i32`;
- one pushes `x` onto a `Vec<i32>` only when `x` is even;
- one keeps the maximum seen in `best: Option<i32>`.

Read standard input, parse every whitespace-separated word as an `i32` and `fire` each in order. Once the registry is no longer used, print `sum=S`, `evens=[E1, E2, ...]` (as `{:?}` prints a `Vec<i32>`) and `max=M` (`none` when there was no input).

Output nothing else.
