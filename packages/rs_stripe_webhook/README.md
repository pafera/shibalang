# rs_stripe_webhook

`Webhook::construct_event`, `construct_event_with_timestamp`, `generate_test_header`,
`Event`, `EventObject` and `WebhookError` of the Rust crate `async-stripe-webhook`
1.0.0-rc.8. The signature is compared in constant time, and a delivery more than five
minutes off is refused.

`EventObject` has the events the crate has with no feature turned on; others are
`Unknown`. `Webhook::insecure` is left out.
