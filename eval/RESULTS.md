# Eval results

These figures say how often a model's answer worked. [README.md](README.md) explains the method and the terms.

They were measured with earlier compilers, not v0.2.2.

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
