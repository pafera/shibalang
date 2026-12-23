# rs_rand

The commonly used API of the Rust crate `rand` 0.9, for programs made by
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
| `random`, `random_range`, `random_bool`, `rng` | the same |
| `Rng`: `random`, `random_range`, `random_bool`, `random_ratio` | the same |
| `RngCore`, `rngs::ThreadRng` | the same; every draw asks the operating system |
| `seq::SliceRandom::shuffle`, `seq::IndexedRandom::choose` | the same |

Left out: seeded generators (`StdRng`, `SmallRng`), whose sequences would differ
from Rust's, and the distributions.
