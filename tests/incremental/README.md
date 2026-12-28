# Incremental build test

`findlite.sh` checks that a rebuild gives the same result as a clean build. It copies findlite, a port of `fd`, and `packages/regex`. After each edit it builds the copy twice: once reusing the cache, once from nothing. Both builds must have the same exit code, the same diagnostics and, if they succeed, a program that prints the same output.

It does this for three profiles: `debug` (Cranelift), `release` (LLVM) and `daemon` (debug, built by `shibac daemon`).

```sh
sh tests/incremental/findlite.sh
```

It takes about five minutes and needs a checkout of findlite, so `cargo test` does not run it. Run it after you change `crates/shiba_driver/src/incremental.rs`, the cache format or code generation.

| Variable | Meaning |
|---|---|
| `SHIBAFD=<dir>` | the findlite checkout (default `../shibafd`) |
| `SHIBA_INC_EDITS=N` | stop after N edits |
| `SHIBA_INC_DAEMON=0` | skip the daemon profile |
| `SHIBA_INC_KEEP=1` | keep the temporary directory and print its path |

Each line of output is `PASS|FAIL <edit> <profile> inc=<s> clean=<s> ratio=<inc/clean>`. The ratio is only for information.

## Edits

`edits.txt` holds one edit per line: `<file> <name> <sed expression>`. They are applied in order, each on top of the last. `#` separates the parts of the sed expression. `-` instead of an expression touches the file without changing it. An edit that changes nothing is an error.

## Random edits

`sh scripts/editgate.sh` runs two scripts with fixed seeds, and CI runs it. `random_edits.py` edits `edits/`, a small package shaped like a real program, and checks each partial collection against a whole one. `random_types.py` makes up a program of types that hold one another, edits the types (fields, containers, `Drop`, `Clone`), and compares what each build prints with a clean build. A failure prints the seed and the edit.
