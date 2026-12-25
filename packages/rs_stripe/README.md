# rs_stripe

The API of the Rust crate `async-stripe` 1.0.0-rc.8 (`stripe`), for programs made by
`shibac import`. A request waits where the crate is awaited.

It has `Client`, `ClientBuilder` (`new`, `client_id`, `account_id`, `request_strategy`,
`url`, `timeout`, `app_info`, `build`), `StripeError` and what the crate re-exports from
`rs_stripe_client_core`. Requests, retries, idempotency keys and errors are as in the
crate. It differs as follows:

- HTTP is shiba's `http`: header order differs, a POST with no body sends
  `content-length: 0`, and `"`, `{`, `}`, `\` and non-ASCII text in a path are sent
  percent-encoded.
- Certificates are checked with the system's roots.
- A `timeout` or `select` of tokio does not end a request that waits. Use the
  client's `timeout`.
- `Debug` of a client prints no settings. There are no log lines.

As in the crate, an id goes into the path of a request as it is, so check an id that a
user gives you. The text of a `StripeError` holds the whole error Stripe sent, with its
payment objects: do not show it to users.

Left out: the blocking client and `into_paginator`. Other request crates are not there.
