# rs_ndarray

Vectors of numbers, with a part of the API of the Rust crate `ndarray` 0.17, for programs made
by `shibac import`.

```shiba
use rs_ndarray::{Array1, ArrayView1}

fn main() {
    let a = ArrayView1::from(&[1.0f32, 2.0, 3.0])
    let b = Array1::from(vec![4.0f32, 5.0, 6.0])
    println("{} {}", a.dot(&b), b.sum())
}
```

It has `Array1` and `ArrayView1` with `from`, `len`, `is_empty`, `iter`, `get`, `as_slice`,
`to_vec`, `view`, `dot`, `sum` and `a[i]`, `Array1::from_vec`, `Array1::zeros` and
`ArrayView1::to_owned`. `dot` and `sum` add in the order that `ndarray` does, so a sum of floats
has the same bits.

## Differences from Rust

- There is one dimension only, always in one piece: no `Array2`, slices with a step, `mapv` or
  arithmetic on whole arrays. A program that uses more does not compile.
- `{:?}` and `{}` of an array do not compile: use `{:?}` of `to_vec()`.
- `dot` and `sum` of integers panic on overflow in a release build too, where Rust wraps.
- Panic messages are worded differently.
- `dot` never uses BLAS.
