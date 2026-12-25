# rs_stripe_client_core

`RequestBuilder`, `StripeRequest`, `CustomizableStripeRequest`, `StripeClient`,
`RequestStrategy`, `IdempotencyKey` and `ListPaginator` of the Rust crate
`async-stripe-client-core` 1.0.0-rc.8. Parameters are written as `serde_qs` writes them.

The output of a request of your own is read with `std::json::Deserialize`, where the
crate asks for `miniserde::Deserialize`. Of `ListPaginator`, only `new_list` and
`stream` are there.
