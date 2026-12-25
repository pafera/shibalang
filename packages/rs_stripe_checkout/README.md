# rs_stripe_checkout

Checkout Sessions of the Rust crate `async-stripe-checkout` 1.0.0-rc.8, with its feature
`checkout_session`.

It has `CreateCheckoutSession` (`cancel_url`, `client_reference_id`, `currency`,
`customer`, `customer_email`, `expand`, `expires_at`, `line_items`, `metadata`, `mode`,
`success_url`) with its line items and price data, `RetrieveCheckoutSession`,
`ExpireCheckoutSession` and `ListLineItemsCheckoutSession`. Other requests and builder
methods are not there.
