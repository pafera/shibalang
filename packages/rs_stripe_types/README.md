# rs_stripe_types

`Currency`, `Expandable`, `List`, `Object` and the range types of the Rust crate
`async-stripe-types` 1.0.0-rc.8, with the way it reads JSON (`Read`, `Mode`).

JSON is read by `std::json`, which refuses more than 128 nested values. Where the crate
panics on an incomplete boxed object, the document is refused. `miniserde` values are
`std::json::Value`, so their `Debug` text differs.
