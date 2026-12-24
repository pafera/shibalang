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

Differences from Rust: a filter's directives name targets only, so one for a span
or a field (`[span]=info`) is an error.

Left out: layers, the registry, the JSON, compact and pretty formats, and timers.
