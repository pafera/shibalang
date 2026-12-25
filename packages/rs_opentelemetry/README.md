# rs_opentelemetry

Traces, contexts and baggage, with the API of the Rust crate `opentelemetry` 0.31, for
programs made by `shibac import`. Spans go nowhere until
[`rs_opentelemetry_sdk`](../rs_opentelemetry_sdk/README.md) gives a provider.

```shiba
use rs_opentelemetry::KeyValue
use rs_opentelemetry::global
use rs_opentelemetry::trace::TraceContextExt
use rs_opentelemetry::trace::Tracer

fn main() {
    let tracer = global::tracer("app")
    tracer.in_span(
        "request",
        fn(cx) {
            cx.span().set_attribute(KeyValue::new("rows", 3))
            tracer.start("query").end()
        },
    )
}
```

It has `trace` (`Tracer`, `TracerProvider`, `Span`, `SpanBuilder`, `SpanContext`,
`TraceContextExt`, `Status`, `SpanKind`, `TraceState`, `noop`), `Context` with its guards,
`KeyValue`, `Value`, `InstrumentationScope`, `baggage`, `propagation`, and `global` with the
tracer provider and the propagator.

Differences from Rust:

- Baggage is sent in the order it was added, not a random one.
- `Id`s have `Display` and `Debug`, which are the hexadecimal text, but not `{:x}`.
- The package's own log events have no `file` and no `line`.

Left out: metrics, logs, `FutureExt` and `WithContext` (a future here is a closure: attach the
context in it), and the macros `otel_info!` and the like.
