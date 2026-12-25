# rs_stripe_shared

The objects, ids and enums of the Rust crate `async-stripe-shared` 1.0.0-rc.8 that
Checkout Sessions, charges, refunds, errors and webhook events use. They take and refuse
the JSON the crate does (see `rs_stripe_types` for the exceptions).

An enum variant with `_` in its name has it camel-cased, and `Self_` is `SelfKind`.

`src/` except the tests is written by `generate.py`, which also writes parts of
`rs_stripe_types`, `rs_stripe_checkout` and `rs_stripe_webhook`. Run it from `packages/`
on the output of `cargo vendor`, then `shibac fmt` in each of the four packages:

```sh
python3 -I rs_stripe_shared/generate.py <vendor dir> .
```

A program that uses these types takes some time and memory to compile.
