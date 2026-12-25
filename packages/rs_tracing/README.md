# rs_tracing

Events and levels of the Rust crate `tracing` 0.1, for programs made by
`shibac import`. In a new program, use [`log`](../log/README.md).

```shiba
use rs_tracing::Level

fn main() {
    if rs_tracing::enabled(Level::WARN, "app") {
        rs_tracing::event(Level::WARN, "app", "slow query", &[("rows", rs_tracing::value(&3))])
    }
}
```

Nothing is written until a subscriber is set: see
[`rs_tracing_subscriber`](../rs_tracing_subscriber/README.md), or give your own
`Subscriber` to `set_global_default`.

A macro is a call of `event`, under `enabled` so its text is made only when it is
wanted. A field `%x` is `format("{x}")`, `?x` is `format("{x:?}")` and a bare one
is `value(&x)`. The target is the module's path unless the macro names one.

A `Span` is there for the signatures that name one, but nothing records it: `shibac import`
writes `info_span!(..)` as `Span::none()`.

Left out: `#[instrument]` and subscribers for one scope.
