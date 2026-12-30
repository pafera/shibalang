# rs_rand

The commonly used API of the Rust crate `rand` 0.9 and 0.10, for programs made by
`shibac import`. In a new program, use `std::random`.

```toml
[dependencies]
rs_rand = "0.1"
```

```shiba
use rs_rand::Rng

fn main() {
    let roll: i32 = rs_rand::rng().random_range(1..=6)
    let part = rs_rand::random::<f64>()
    println("{roll} {part}")
}
```

| Rust | here |
|---|---|
| `random`, `random_iter`, `random_range`, `random_bool`, `random_ratio`, `fill`, `rng`, `make_rng` | the same |
| `Rng` of 0.9, which 0.10 calls `RngExt`: the same methods, `sample` and `sample_iter` | the same; one trait has both names |
| `RngCore` of 0.9, which 0.10 calls `Rng` | `RngCore`; `Rng` has its methods too |
| `rngs::StdRng`, `SeedableRng` | the same: a seed gives the numbers it gives in Rust |
| `rngs::ThreadRng` | the same: a generator for each thread, ChaCha with 12 rounds, which the system's random source seeds, again after 64 KiB and in a forked child |
| `seq`: `shuffle`, `partial_shuffle`, `choose`, `choose_mut` | the same |
| `distr`: `Distribution`, `StandardUniform`, `Alphanumeric`, `Alphabetic`, `SampleString` | the same |

Differences from Rust: a generator of your own implements `RngCore`, not `TryRng`, and the
methods of `Rng` cannot be called on a `dyn RngCore`.

`from_os_rng` and `make_rng` read the system's source. For the bytes of a key that must come from it
directly, use `std::random::fill`.

Left out: `SmallRng`, `OsRng` and `SysRng`, ranges of 128 bits, weighted picks, picks of several
elements, and the other distributions. The numbers of `rand` 0.8 differ from these.
