# rs_opentelemetry_otlp

Sends the spans of [`rs_opentelemetry_sdk`](../rs_opentelemetry_sdk/README.md) to a collector
over HTTP as protobuf, with the API of the Rust crate `opentelemetry-otlp` 0.31, for programs
made by `shibac import`.

```shiba
use rs_opentelemetry_otlp::SpanExporter
use rs_opentelemetry_otlp::WithExportConfig
use rs_opentelemetry_sdk::trace::SdkTracerProvider

fn main() {
    let exporter = SpanExporter::builder().with_http().with_endpoint(
        "http://localhost:4318/v1/traces",
    ).build().unwrap()
    let provider = SdkTracerProvider::builder().with_batch_exporter(exporter).build()
    provider.shutdown().unwrap()
}
```

For the same spans the request has the same bytes as the crate's. The builder has
`with_endpoint`, `with_timeout`, `with_protocol`, `with_export_config`, `with_headers`,
`with_http_client` and `with_compression`, which needs the feature `gzip-http`. The variables
`OTEL_EXPORTER_OTLP_ENDPOINT`, `_HEADERS`, `_TIMEOUT` and `_COMPRESSION` are read, and those
that start with `OTEL_EXPORTER_OTLP_TRACES_`.

Differences from Rust:

- `HttpClient` and `HttpError` of the crate `opentelemetry-http` are in `client` here, and
  `send_bytes` returns its result, not a future.
- There is an HTTP client whichever `reqwest` feature is on: with neither, the crate has none
  and `build` fails.
- The feature `reqwest-client` works with a batch processor. In the crate its thread panics
  ("there is no reactor running") and nothing is sent.
- An error of the system in the text of an error is shown as shiba's `io::Error` is.
- `Debug` of an exporter does not show the values of its headers.
- The bytes of a compressed request differ; what they unpack to does not.

Left out: metrics, logs, gRPC (`with_tonic`), JSON (`http-json`), `zstd`, and the `hyper`
client.
