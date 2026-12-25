# rs_zeroize

Wiping secrets from memory, with the API of the Rust crate `zeroize` 1, for programs made by
`shibac import`.

```shiba
use rs_zeroize::{Zeroize, Zeroizing}

fn main() {
    let mut key = [7u8; 32]
    key.zeroize()
    assert_eq(key, [0; 32])
    let secret = Zeroizing::new("wiped when dropped".to_string())
    println("{}", secret.len())
}
```

As in Rust, a wiped value is wiped where it is now. A copy that a move, or the growth of a
vector, left behind stays.

## Differences from Rust

- There are no derives. `shibac import` writes the impls that
  `#[derive(Zeroize, ZeroizeOnDrop)]` stand for.
- `ZeroizeOnDrop` is only a mark on `Zeroizing`, `Vec`, `Option`, arrays and `PhantomData`.
- `Zeroizing` has no `as_ref`: borrow it, or use `byte_slice`.
- `CString`, `NonZero`, `Wrapping` and `MaybeUninit` have no `Zeroize`, and there
  is no `zeroize_flat_type`, `zeroize_stack` or `optimization_barrier`.
- Nothing is wiped by a panic with `panic = "abort"`, the default.
