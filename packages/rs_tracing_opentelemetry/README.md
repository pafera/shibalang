# rs_tracing_opentelemetry

Makes an OpenTelemetry span of each span of [`rs_tracing`](../rs_tracing/README.md), with the
API of the Rust crate `tracing-opentelemetry` 0.32, for programs made by `shibac import`.

```shiba
use rs_opentelemetry::trace::TracerProvider
use rs_opentelemetry_sdk::trace::SdkTracerProvider
use rs_tracing::Level
use rs_tracing::field
use rs_tracing_subscriber::layer::SubscriberExt
use rs_tracing_subscriber::util::SubscriberInitExt

fn main() {
    let provider = SdkTracerProvider::builder().build()
    let layer = rs_tracing_opentelemetry::layer().with_tracer(provider.tracer("app"))
    rs_tracing_subscriber::registry().with(layer).init()
    let span = rs_tracing::span(Level::INFO, "app", "query", &[("rows", field::of(3))])
    span.in_scope(fn() { rs_tracing::event(Level::INFO, "app", "ready", &[]) })
}
```

The layer has all of the crate's `with_` methods but one, and `OpenTelemetrySpanExt` gives a
`Span` `set_parent`, `context`, `add_link`, `set_attribute`, `set_status` and `add_event`. The
fields `otel.name`, `otel.kind`, `otel.status_code` and `otel.status_description` work as in
Rust.

Differences from Rust:

- `shibac import` writes each span macro (`info_span!`) as `Span::none()`, so an imported
  program exports no spans until they are written as `rs_tracing::span(..)`.
- An event does not know its place in the source: it has no `code.*` attributes, and one
  without a message is named `event`, not `event src/main.rs:12`. A span has them if it is
  made with `Span::new`.
- `thread.name` is there for the main thread only: a thread has no name here.

Left out: `MetricsLayer`, and `with_counting_event_filter`.
