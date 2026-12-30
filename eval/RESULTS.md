# Eval results

These figures say how often a model's answer worked. [README.md](README.md) explains the method and the terms.

## Claude Sonnet 5.6, five seeds, 48 tasks, 2026-12-30

| | shiba 0.2.6 | shiba, short diagnostics | Rust |
|---|---:|---:|---:|
| first-try compile | 230/240 (95.8%) | 235/240 (97.9%) | 239 and 240 of 240 |
| first-try pass | 220/240 (91.7%) | 225/240 (93.8%) | 229 and 230 of 240 |
| final pass | 230/240 | 230/240 | 230/240 both times |
| tokens in, per task | 11,186 | 10,892 | 3,870 and 3,850 |
| tokens out, per task | 831 | 805 | 819 and 853 |
| cost | $3.41 | $3.36 | $3.08 and $3.16 |

The two tasks that never pass need `--allow-task-grants`, which these runs did not use. Every other answer passed after at most one fix. The differences between the two shiba columns are within the noise; a model sees diagnostics only after a wrong answer. The prompt with the errors of `43-file-range`, which failed in every run, is 17 % shorter with short diagnostics.

The other results are from earlier compilers.

## Claude Sonnet 5.5, one seed, 48 tasks

| | shiba | Rust |
|---|---:|---:|
| first-try compile | 47/48 (97.9%) | 47/48 (97.9%) |
| first-try pass | 45/48 (93.8%) | 45/48 (93.8%) |
| final pass | 46/48 | 46/48 |

The two tasks that never pass need `--allow-task-grants`, which this run did not use. Shiba answers used 1.23 times as many output tokens as Rust answers. One seed is too few to show a difference of a few points.

## Claude Sonnet, five seeds, 43 tasks

| | shiba | Rust |
|---|---:|---:|
| first-try compile | 206/215 (95.8%) | 215/215 (100%) |
| first-try pass | 205/215 (95.3%) | 215/215 (100%) |
| final pass | 215/215 (100%) | 215/215 (100%) |
| tokens in, per task | 36,200 | 2,900 |
| tokens out, per task | 1,567 | 1,041 |
| cost | $5.30 | $3.11 |

Nine of the ten shiba misses came from functions that `std` did not have. `std` has them now. The tenth was an integer overflow in the model's own code. Shiba prompts are longer because they explain the language.
