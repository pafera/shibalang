# shiba-eval

`shiba-eval` measures how well an AI model writes shiba. It gives the model the same small tasks in shiba and in Rust, compiles each answer, sends failures back for a fix, runs the program and compares its output. The Rust results show what the model can do in a language it already knows. [RESULTS.md](RESULTS.md) has the latest figures.

## Run it

```sh
cargo build --release -p shibac
cargo run --release -p shiba_eval -- run --tasks eval/tasks --out eval/out \
    --shibac target/release/shibac --jobs 4
```

The default model command is `claude -p`, with your own login. **A run costs money.** To try the harness with no model:

```sh
cargo run -p shiba_eval -- run --only 01-fizzbuzz,02-fibonacci --shibac target/release/shibac \
    --model-cmd "sh $PWD/eval/fake-model.sh $PWD/eval/fake"
```

Each run writes `eval/out/<run-id>/` with `report.json`, `report.md` and every prompt, answer and error. Git ignores this directory.

| Flag | Default | Meaning |
|---|---|---|
| `--model-cmd STR` | `claude -p …` | the model command |
| `--shibac PATH`, `--rustc PATH` | `shibac`, `rustc` | the compilers |
| `--langs` | `shiba,rust` | the languages to run |
| `--only id,…` | all | task ids, which are directory names |
| `--seeds N` | 5 | how often each task runs in each language |
| `--max-fixes N` | 3 | fixes allowed after the first attempt |
| `--timeout-secs S` | 10 | limit for each compile and each program |
| `--model-timeout-secs S` | 600 | limit for each model call |
| `--jobs N` | 1 | tasks to run at once |
| `--context lean\|spec\|full` | `lean` | what the shiba prompt explains |

`--help` lists the rest.

The `lean` context is the text of `shibac primer`. `spec` adds parts of the specification, and `full` adds the whole `std` API. `shiba-eval context` prints the lean context.

## Compare two runs

```sh
shiba-eval compare eval/out/<new>/report.json eval/out/<old>/report.json
```

Answers vary from run to run, even with the same prompt. The report shows the mean of all seeds and the lowest and highest. Treat a difference smaller than that range as no result. `compare` refuses runs with different numbers of seeds.

## Metrics

| Metric | Meaning |
|---|---|
| first-try compile | the first answer compiles |
| first-try pass | the first answer compiles, exits 0 and prints the expected output |
| final pass | some answer passes within the allowed fixes |
| mean fixes | attempts after the first |
| model errors | tasks that ended because the model command failed |
| tokens in | includes tokens read from and written to the prompt cache |

The table for each task has one letter per attempt: `C` compile error, `R` runtime error, `W` wrong output, `P` pass, `M` model error.

## Use another model

The harness runs `sh -c <model-cmd>` in an empty directory. A prompt has two parts: shared text (instructions and language context) and task text (the task, or the last answer and its errors).

- If the command contains `{context_file}`, that becomes the path of a file with the shared text, and only the task text arrives on stdin. This lets the model cache the shared part.
- Otherwise both parts arrive on stdin.

The command prints its answer as plain text, or as a JSON object with a `result` field, like `claude -p --output-format json`. The program is the last code block marked `shiba` or `rust`.

The first line of each task is `[eval task=<id> lang=<shiba|rust> attempt=<n>]`, so that a script can choose an answer.

To report tokens and cost, append JSON lines to the file named by `SHIBA_EVAL_USAGE_FILE`, or print them to stderr after `shiba-eval-usage:`. All fields are optional:

```json
{"input_tokens":1200,"output_tokens":340,"cache_creation_input_tokens":0,"cache_read_input_tokens":800,"cost_usd":0.0021}
```

`eval/deepseek-model.sh` is an example for a hosted model. `SHIBA_EVAL_MODEL` and `SHIBA_EVAL_SERVER` choose the model and the server.

## Isolation

The model gets no tools and none of your settings. The programs it writes are not trusted:

- They run under `sandbox-exec` on macOS or `bwrap` on Linux, with no network, and can write only to their own directory. If neither tool exists, the harness stops unless you pass `--allow-unsandboxed`.
- They get a clean environment and limits on CPU time, file size and output.
- A task that needs more has a `sandbox.txt`, which names the programs it may start or allows local network connections. These tasks run only with `--allow-task-grants`, because the extra access makes the sandbox weaker.

## Add a task

1. Create `eval/tasks/<NN-name>/`.
2. Write `spec.md`, which the model sees as it is. Give the exact output format and say how input arrives.
3. Add `stdin.txt` and `args.txt` (one argument per line) if the program needs them.
4. Write `reference.rs` and `reference.shiba`. Write `expected.txt` from the output of the Rust one.
5. Run `cargo test -p shibac --test main eval_tasks::`, which checks both.

Two kinds of task need more files:

- **A change to a program.** Put `edit` in `kind.txt` and add `starting.shiba` and `starting.rs`.
- **More than one file.** Put the extra modules in `files/`, one `.shiba` and one `.rs` for each.

Use only `std`. If the shiba answer needs a workaround, keep the task: that is what the eval measures.

## Other tools

- `cargo run -p shiba_eval -- failures <file or directory>…` reads saved Claude Code or shibacode sessions. It counts how often `shibac` failed and which errors came up most.
- `python3 -I eval/spellscan.py` compiles saved answers again and lists the parse errors that remain. Each is a Rust spelling that models write and shiba rejects.
