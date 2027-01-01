# Lifetimes of an impl compared with its trait's

Programs, hand-written cases and generators that compare shibac with rustc on one question: may the lifetimes in an impl's methods, constants and associated types differ from the trait's in this way? They come from two reviews of a change for 0.2.9 that is not merged yet. No test runs them.

## Check a compiler

```sh
python3 check.py NEW_SHIBAC OLD_SHIBAC
```

It needs Linux or macOS with a C compiler, and takes a minute or two. It checks the 304 programs of `programs/` with up to four processes and prints only what is wrong:

- `HOLE?`: rustc refuses the program and NEW accepts it. It is then run with the address sanitizer; `READS FREED MEMORY` is a soundness bug.
- `REFUSED`: rustc accepts the program and NEW refuses it. `OLD accepts` means that this is new.
- Accepted programs whose run shows nothing are only counted. `-v` names them. Most break a rule of Rust about spelling.

The first line of each program is the verdict of rustc 1.97.1. A line `at 16a44b976` is what the first version of the change and its base said.

## What the last version of the change still does wrong

Version 029d5f23e, against 0.2.8. It refuses these valid programs, which 0.2.8 accepts:

| Program `r2_refused_...` | What it needs |
|---|---|
| `fn_unwrap`, `fn_from_call`, `lexer_rule` | a call's result holds a `fn` type with an elided parameter and a named lifetime in its result |
| `into_iter`, `binding_of_item` | the impl adds a clause on an item that the trait binds through another item |
| `mut_through_trait_method` | a trait's method is called on a value that holds a `&mut`, in a function that declares a lifetime |
| `qualified_item_elided_header` | an elided result beside a parameter `&<Self as Sup>::Y` |
| `fn_result_outlives` | a call passes on a `fn` type with the result `&'static B<'_>` |

- The first and the third are ordinary code. The third also makes the test `import_maud::templates_print_the_same` fail.
- It accepts `r2_plain_builtin_send`, `r2_plain_builtin_copy` and `r2_overflow_clause`, which rustc refuses. 0.2.8 does too. No run read freed memory.
- It refuses every program here that reads freed memory. 0.2.8 accepts several of them.
- One known hole is not among the programs, in 0.2.8 too: the search for what a signature implies stops after 512 types, and then a demand can be lost.

Other results for 029d5f23e: the suite passes but for two tests (the one above, and the limit for the size of the specification's text for models); std and all packages check without an error; 340 edits gave the errors of a clean check; `check` of std costs 0.7 % more instructions, and 1.2 % after an edit.

## The rest

The tools take the two compilers from the environment: `NEWB` is the new one, `OLDB` the old one. They call `rustc +1.97.1` and write to `work/`, which git ignores.

- `cases/`: cases `//# name` after a common start. `first` and `second` are the two reviews, `author` is the change's author. In `second`, `e1.py`, `e2.py` and `e4.py` print such a file.
- `tools/run.py FILE [-v] [-x]`: each case as a program of its own. `-x` runs what the new compiler accepts.
- `tools/pack.py FILE [-v] [-1]`: all cases in one program, which is faster. Errors of an early phase can hide later ones, so check an `ACCEPTS` with `-1`. Linux only.
- `tools/rgen.py SEED COUNT [sig|call|body|clause]`: random traits, impls and callers.
- `tools/fgen.py SEED COUNT`: random `fn` types in the result of a call; prints a file for `pack.py`.
- `tools/gen.py`, `gen2.py`, `gen3.py SEED COUNT`: random signatures and constants.
- `tools/edits.py SEED STEPS [daemon]`: edits a project of two packages and compares each `check` with that of a clean copy.

Seeds of the last review: `rgen.py` 401 (1600 of each kind), `fgen.py` 11 to 22 (200 each), `gen*.py` 711 to 716 (400 each), `edits.py` 31 and 32 (120 steps), 33 (100, daemon).
