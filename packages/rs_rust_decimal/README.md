# rs_rust_decimal

Decimal numbers with the API of the Rust crate `rust_decimal` 1.43, for programs made
by `shibac import`. A number is 96 bits and a scale of 0 to 28 decimals. The source is
that crate's own, converted by `shibac import` and then changed.

```shiba
use rs_rust_decimal::{Decimal, RoundingStrategy}

fn main() {
    let price: Decimal = "19.99".parse().unwrap()
    let tax = price * Decimal::new(19, 2)
    println("{tax} {}", tax.round_dp(2))
    println("{}", tax.round_dp_with_strategy(1, RoundingStrategy::ToZero))
}
```

- arithmetic with the crate's scale rules, `checked_` and `saturating_` methods,
  comparison, hashing, rounding, `from_scientific`, `from_str_radix`
- conversions from and to the integers and floats
- `prelude` with `FromPrimitive`, `ToPrimitive`, `Zero`, `One` and `Signed`, which the
  integers and floats have too
- JSON as a string, and `serde::str` and `serde::str_option` for `#[json(with = "..")]`

## Differences from Rust

- `format("{:.20}", d)` works for every number. The crate panics when the text is longer
  than 32 bytes.
- `d += d` does not compile: write `d = d + d`.
- `to_f64()` of an integer is the one of `std`, an `f64` and not an `Option`: write
  `ToPrimitive::to_f64(&n)`.
- A `Decimal` is not a key of a map in JSON.
- `array_string` returns a `String`.
- There is no `dec!`: `shibac import` writes `dec!(1.5)` as
  `Decimal::from_parts(15, 0, 0, false, 1)`. One that comes by a path of the project, as
  `crate::money::dec`, stays and is an error.

Left out: `MathematicalOps` (`sqrt`, `powd`, ..), `{:e}`, the other traits of `num-traits`, such as `Num` and `CheckedAdd`, and the features for floats in JSON,
databases, `rand` and `borsh`.
