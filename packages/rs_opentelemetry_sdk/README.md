# rs_opentelemetry_sdk

Records the spans of [`rs_opentelemetry`](../rs_opentelemetry/README.md) and gives them to
exporters, with the API of the trace part of the Rust crate `opentelemetry_sdk` 0.31, for
programs made by `shibac import`.

```shiba
use rs_opentelemetry::trace::Tracer
use rs_opentelemetry::trace::TracerProvider
use rs_opentelemetry_sdk::trace::InMemorySpanExporterBuilder
use rs_opentelemetry_sdk::trace::SdkTracerProvider

fn main() {
    let memory = InMemorySpanExporterBuilder::new().build()
    let provider = SdkTracerProvider::builder().with_simple_exporter(memory.clone()).build()
    provider.tracer("app").start("query").end()
    println("{}", memory.get_finished_spans().unwrap()[0].name)
}
```

It has `SdkTracerProvider` with its limits, samplers, id generators and processors
(`SimpleSpanProcessor`, `BatchSpanProcessor`, your own `SpanProcessor`), `Resource` with its
detectors, `InMemorySpanExporter`, `TraceContextPropagator` and `BaggagePropagator`.

It reads `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES`, `OTEL_TRACES_SAMPLER`,
`OTEL_TRACES_SAMPLER_ARG`, `OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT`, `OTEL_SPAN_EVENT_COUNT_LIMIT`,
`OTEL_SPAN_LINK_COUNT_LIMIT` and `OTEL_BSP_*` as the crate does.

Differences from Rust:

- `SpanExporter::export` returns its result, not a future of it.
- `telemetry.sdk.language` is `rust` and `telemetry.sdk.version` is `0.31.0`, so what
  receives the spans sees no change.
- A resource's attributes are in the order they were added, not a random one.
- No lock is ever poisoned, so the errors that say so do not occur.

Left out: metrics, logs, the processors for an async runtime
(`span_processor_with_async_runtime`), the Jaeger remote sampler, and of `testing` all but the
exporter in memory.
