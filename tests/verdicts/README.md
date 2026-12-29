# Verdict programs

Small programs that say which code the checker must accept or refuse. Run them with both compilers before asking for a review of a type or borrow checker change. Build both first.

```sh
python3 scripts/verdicts.py BASE_SHIBAC NEW_SHIBAC          # every change of verdict
python3 scripts/verdicts.py BASE_SHIBAC NEW_SHIBAC --rustc  # also check the headers
```

It exits 1 for a new wrong verdict, a crash or a timeout; an older wrong one that stays is only listed.

To add a program, write one `.shiba` file with a `main`, valid as Rust too, named `theme_what.shiba` (`constants`, `callable`, `drop`, `assoc`, `dyn`, `variance`, `valid`). Give it one mistake at most, then set its `//! rust:` line with `--rustc --write`.

If shibac differs from Rust on purpose, or cannot parse the program yet, add a second line: `//! known: accepted: reason` or `//! known: refused: reason`.
