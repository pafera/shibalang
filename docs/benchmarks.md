# Benchmarks

Five programs were ported from Rust to shiba. Each port is compared with its
Rust original. A set of small programs compares shiba with Rust and C. The
ports are not published yet, so only the small programs can be rerun from this
repository alone.

All figures are from one machine, on 23 December 2026:

- `shibac` 0.2.2 with the LLVM 23.1 backend;
- Apple M3 Max with 16 cores, macOS;
- release builds with each project's own settings.

Times are CPU seconds, user plus system, unless a column says otherwise. CPU
time changes less than wall time when the machine is busy.

The ports are not exact copies of the originals: some features differ. A clean
build includes all dependencies. Read the build and size figures as "this
program against that program", not as "this compiler against that one".

## Building the ports

| Port | Rust original | Port commit | Rust commit | `rustc` |
|---|---|---|---|---|
| [shibafileserver](https://github.com/pafera/shibafileserver), a file server | PaferaFileServer | `d203c4c` | `878608a` | 1.97.1 |
| [shibaterm](https://github.com/pafera/shibaterm), a terminal manager's command line | shibatermrust | `d4031e9` | `e4343ff4` | 1.97.1 |
| [shibacode](https://github.com/pafera/shibacode), a coding agent | shibacoderust | `aa60c808` | `86fbd903` | 1.95.0 |
| [shibafd](https://github.com/pafera/shibafd), a file finder | [fd](https://github.com/sharkdp/fd) 10.5.1 | `3d25e86` + fixes | `193d0df` | 1.97.1 |
| [shibaripgrep](https://github.com/pafera/shibaripgrep), a text search | [ripgrep](https://github.com/BurntSushi/ripgrep) 15.2.0 | `2005495` + fixes | `e89fff8` | 1.97.1 |

The port commits are from before the ports were public. "+ fixes" means a few lines
were changed for this compiler version. ripgrep is
built with the profile its own releases use, and without PCRE2. shibafd and
shibaripgrep do less than fd and ripgrep, so part of the difference in build time
and size is missing features.

The shiba builds of shibaterm and shibafileserver also build one more program each
(the `shibaterm` app and `pfs`), which the Rust builds leave out.

"Edit" is a rebuild after one new line in one function. Caches shared between
projects are off. Two numbers are two runs.

| Program | Build | shiba CPU s | Rust CPU s | shiba peak MiB | Rust peak MiB |
|---|---|---:|---:|---:|---:|
| shibafileserver | clean | 46.1 / 45.9 | 338.3 / 331.2 | 2,805 | 3,478 |
| | first edit | 3.9 | 163.6 | 971 | 3,478 |
| | later edit | 2.3 / 2.1 | 163.6 / 161.8 | 818 | 3,479 |
| shibaterm | clean | 115.1 / 115.2 | 381.7 / 383.8 | 4,912 | 3,274 |
| | first edit | 6.3 | 139.7 | 1,611 | 2,954 |
| | later edit | 4.4 / 4.3 | 139.1 / 138.8 | 1,392 | 2,903 |
| shibacode | clean | 246.0 / 246.1 | 665.1 / 667.8 | 10,860 | 2,937 |
| | first edit | 21.8 | 398.7 | 3,316 | 2,942 |
| | later edit | 5.6 / 5.6 | 399.2 / 406.1 | 1,400 | 2,939 |
| shibafd | clean | 3.7 / 3.7 | 48.1 / 48.4 | 392 | 755 |
| | first edit | 3.4 | 17.2 | 394 | 745 |
| | later edit | 3.5 / 3.5 | 17.1 / 17.1 | 397 | 754 |
| shibaripgrep | clean | 3.1 / 3.0 | 42.6 / 42.7 | 366 | 761 |
| | first edit | 2.9 | 21.9 | 362 | 759 |
| | later edit | 2.8 / 3.0 | 21.8 / 21.7 | 364 | 760 |

Peak memory is that of the largest single process. `shibac` compiles a whole
program in one process, so a clean build of a large program needs much more
memory than `rustc` does: 10.6 GiB for shibacode.

Size of the stripped programs:

| Program | shiba MB | Rust MB |
|---|---:|---:|
| shibafileserver | 6.0 | 19.5 |
| shibaterm-cli | 1.8 | 5.0 |
| shibaterm-mcp | 1.4 | 4.4 |
| shibacode | 17.2 | 31.8 |
| shibafd | 0.9 | 3.0 |
| shibaripgrep | 0.8 | 3.1 |

## Running the ports

The median of 30 runs of each command:

| Command | shiba CPU ms | Rust CPU ms | shiba peak MiB | Rust peak MiB |
|---|---:|---:|---:|---:|
| `shibaterm-cli --help` | 8.8 | 6.6 | 6.3 | 6.2 |
| `shibaterm-cli ls --json` | 10.5 | 15.4 | 7.8 | 9.6 |
| `shibaterm-cli search needle --json` | 12.7 | 20.9 | 10.3 | 14.1 |
| `shibaterm-cli doctor --json` | 15.6 | 21.8 | 9.7 | 11.3 |
| `shibaterm-cli cost --since 400d --json` | 10.5 | 15.7 | 7.9 | 9.8 |
| `shibacode --version` | 7.7 | 9.6 | 2.5 | 10.5 |
| `shibacode --help` | 7.7 | 10.2 | 3.7 | 10.9 |
| `shibafileserver --version` | 6.6 | 7.1 | 2.4 | 7.0 |
| `shibafileserver --help` | 7.0 | 7.0 | 2.5 | 7.0 |

The file servers under load, without TLS, on the same machine as the client.
Each load runs for 10 seconds, except the download, which is 8 requests. Two
numbers are two runs. Throughput and p99 are wall time.

| Load | Server | Throughput | p99 ms | CPU ms per request | Peak MiB |
|---|---|---:|---:|---:|---:|
| List 2,000 files, 32 connections | shiba | 18,123 / 18,086 req/s | 3.5 / 3.4 | 0.63 / 0.63 | 44 / 43 |
| | Rust | 20,662 / 20,428 req/s | 4.8 / 4.8 | 0.54 / 0.54 | 320 / 303 |
| Download 1 GiB, 4 connections | shiba | 2,216 / 2,192 MiB/s | 1,887 / 1,912 | 549 / 554 | 44 / 44 |
| | Rust | 2,113 / 2,040 MiB/s | 1,961 / 2,028 | 1,086 / 1,096 | 320 / 303 |
| Search 6,001 names, 8 connections | shiba | 1,214 / 1,225 req/s | 7.4 / 7.6 | 6.6 / 6.5 | 59 / 59 |
| | Rust | 798 / 795 req/s | 11.6 / 12.0 | 9.9 / 9.9 | 321 / 304 |

Idle, the shiba server uses 34 MiB and the Rust server 61 to 62 MiB.

## Finding files: shibafd and fd

A made tree of 200,000 files in 20,000 folders, where every tenth folder has a
`.gitignore`. Both programs print the same lines for each command. The numbers
are medians of 9 runs, and the two programs take turns.

| Command | Lines | shiba CPU ms | fd CPU ms | shiba wall ms | fd wall ms | shiba peak MiB | fd peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| `fd .` | 201,212 | 2,489 | 2,561 | 637 | 732 | 11 | 12 |
| `fd -H -I .` | 222,000 | 1,939 | 2,249 | 547 | 658 | 11 | 10 |
| `fd 'f[0-4]\.txt$'` | 88,000 | 2,518 | 2,385 | 637 | 727 | 11 | 12 |
| `fd -e txt f7` | 20,000 | 2,512 | 2,348 | 641 | 725 | 11 | 12 |
| `fd -j1 .` | 201,212 | 1,409 | 1,839 | 2,764 | 2,791 | 3 | 10 |

## Searching text: shibaripgrep and ripgrep

`tree` is two copies of this repository's files. `big.txt` is one file of
200 MB. Both programs print the same lines for each command. The numbers are
medians of 9 runs. An antivirus program checks each file that is opened on this
machine, which adds to the wall time of both programs on `tree`.

| Command | Lines | shiba CPU ms | ripgrep CPU ms | shiba wall ms | ripgrep wall ms | shiba peak MiB | ripgrep peak MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| `rg 'fn main' tree` | 9,218 | 627 | 899 | 386 | 347 | 13 | 18 |
| `rg zzzznotpresent tree` | 4 | 595 | 627 | 380 | 335 | 12 | 18 |
| `rg 'fn [a-z_]+' tree` | 73,268 | 668 | 1,019 | 394 | 351 | 19 | 19 |
| `rg '[a-z]+::[A-Za-z_]+' tree` | 133,452 | 753 | 929 | 391 | 348 | 20 | 18 |
| `rg -i ERROR tree` | 24,130 | 1,781 | 730 | 722 | 340 | 25 | 22 |
| `rg -c 'fn ' tree` | 5,554 | 638 | 1,009 | 386 | 352 | 14 | 17 |
| `rg -l unsafe tree` | 446 | 613 | 652 | 384 | 334 | 12 | 18 |
| `rg -j1 'fn ' tree` | 75,194 | 550 | 677 | 1,167 | 1,290 | 10 | 7 |
| `rg zzzznotpresent big.txt` | 0 | 31 | 23 | 34 | 25 | 197 | 4 |
| `rg 'fn main' big.txt` | 18,055 | 149 | 28 | 152 | 30 | 201 | 5 |
| `rg '[0-9]+' big.txt` | 469,660 | 292 | 74 | 295 | 78 | 232 | 5 |

shibaripgrep uses less CPU time on most tree searches but takes about 10% longer.
ripgrep is about 2.4 times as fast when it ignores case, and 4 to 5 times as
fast on matches in one large file. shibaripgrep also loads that whole file into
memory; ripgrep reads it in parts.

## Small programs

`bench/runtime/` holds the same algorithm in shiba, Rust (`rustc -O`, 1.97.1)
and C (`cc -O2 -ffp-contract=off`). Each time is the median of 11 runs. The last two columns are
relative to C: below 1.00 is faster than C.

| Program | shiba s | Rust s | C s | shiba / C | Rust / C |
|---|---:|---:|---:|---:|---:|
| dijkstra | 0.193 | 0.175 | 0.275 | 0.70 | 0.64 |
| fannkuch | 0.234 | 0.235 | 0.216 | 1.08 | 1.09 |
| hashjoin | 0.192 | 0.323 | 0.259 | 0.74 | 1.24 |
| jsonrec | 0.151 | 0.149 | 0.240 | 0.63 | 0.62 |
| jsontree | 0.180 | 0.244 | 0.295 | 0.61 | 0.83 |
| knucleotide | 0.344 | 0.505 | 0.240 | 1.44 | 2.11 |
| life | 0.561 | 0.398 | 0.259 | 2.17 | 1.54 |
| lz77 | 0.278 | 0.266 | 0.255 | 1.09 | 1.04 |
| mandel | 0.411 | 0.412 | 0.414 | 0.99 | 0.99 |
| nbody | 0.259 | 0.227 | 0.230 | 1.13 | 0.99 |
| pipe | 2.206 | 1.315 | 1.067 | 2.07 | 1.23 |
| sortrec | 0.309 | 0.533 | 0.324 | 0.96 | 1.65 |
| spectral | 0.240 | 0.239 | 0.239 | 1.00 | 1.00 |
| statloop | 0.148 | 0.147 | 0.146 | 1.01 | 1.00 |
| tokenize | 0.436 | 0.285 | 0.215 | 2.03 | 1.33 |
| trees | 0.311 | 0.598 | 0.506 | 0.61 | 1.18 |
| utf8lines | 0.320 | 0.722 | 0.399 | 0.80 | 1.81 |
| utf8lossy | 0.043 | 0.040 | 0.045 | 0.96 | 0.89 |
| vm | 0.235 | 0.210 | 0.292 | 0.81 | 0.72 |

shiba is slowest against C in `life`, `pipe` and `tokenize`, where it takes
about twice as long. Rust is also faster than shiba in those three.

Most of that is not the generated code:

- shiba checks integer overflow in release builds, and `rustc -O` does not. With
  the checks on in both, or off in both, `pipe` takes the same time in shiba
  and Rust, and `life` takes 15 to 18% longer in shiba.
- The shiba source of `tokenize` chose each letter with a chain of `if`s, and the
  other two computed it. The source is the same now, and shiba takes about 10%
  longer than Rust. The table still has the old figures.

`overflow-checks = false` under `[profile.release]` turns the checks off.

## Run them yourself

The port benchmarks need checkouts of the ports and their originals beside this
repository. The file server test needs [`oha`](https://github.com/hatoo/oha).

```sh
cargo build --release -p shibac
sh bench/runtime/run.sh                          # the small programs
sh bench/runtime/compare.sh <old shibac>          # the small programs, old compiler against new
python3 bench/chart.py                           # the chart in the README
python3 -I bench/ports.py build shibacode        # or shibaterm, shibafileserver, shibafd, shibaripgrep
python3 -I bench/ports.py run shibacode --runs 30
python3 -I bench/search.py fd <shibafd> <fd>
python3 -I bench/search.py rg <shibaripgrep> <rg>
python3 -I bench/server-load.py --ref <Rust server> --new <shiba server>
```
