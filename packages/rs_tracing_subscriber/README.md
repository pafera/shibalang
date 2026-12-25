# rs_tracing_subscriber

Writes the events of [`rs_tracing`](../rs_tracing/README.md) as lines of text,
with the API of the Rust crate `tracing-subscriber` 0.3, for programs made by
`shibac import`.

```shiba
use rs_tracing::Level
use rs_tracing_subscriber::EnvFilter

fn main() {
    rs_tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("info,app::db=debug"))
        .with_writer(std::io::stderr)
        .init()
    rs_tracing::event(Level::INFO, "app", "ready", &[])
}
```

`fmt()` has `with_env_filter`, `with_max_level`, `with_ansi`, `with_target`,
`without_time`, `with_writer`, `init` and `try_init`. A writer is a function that
gives an `io::Write`; `fmt::writer::MakeWriterExt` joins two with `and`.
`EnvFilter` has `new`, `try_new`, `from_default_env` and `try_from_default_env`,
and reads `RUST_LOG`.

The same as layers, which work on a function that returns
`impl Subscriber + LookupSpan`:

```shiba
use rs_tracing_subscriber::layer::SubscriberExt
use rs_tracing_subscriber::util::SubscriberInitExt

fn main() {
    let filter = rs_tracing_subscriber::EnvFilter::new("info")
    let lines = rs_tracing_subscriber::fmt::layer().with_writer(std::io::stderr)
    rs_tracing_subscriber::registry().with(filter).with(lines).init()
}
```

A layer of your own is an `impl Layer<S>`, with Rust's methods. `ctx.span(id)` gives the
span with its `extensions_mut()`, where `S: LookupSpan`:

```shiba
use rs_tracing::span::Attributes
use rs_tracing::span::Id
use rs_tracing_subscriber::layer::Context
use rs_tracing_subscriber::layer::Layer
use rs_tracing_subscriber::registry::LookupSpan

struct Names

impl<S> Layer<S> for Names where S: LookupSpan {
    fn on_new_span(&self, attrs: &Attributes, id: &Id, ctx: Context<S>) {
        println("{}", ctx.span(id).unwrap().name())
    }
}
```

Differences from Rust:

- `MakeWriter` has no lifetime, so an `impl` of it is `impl MakeWriter for W`.
- A filter's directives name targets only, so one for a span or a field (`[span]=info`) is
  an error.
- `LookupSpan` cannot be implemented: a stack must start at `registry()` or `fmt()`.
- A layer's `register_callsite` is never called.

Left out: a filter for one layer (`with_filter`), `and_then`, `reload`, the JSON, compact
and pretty formats, timers, and lines for a span's start and end (`with_span_events`).
