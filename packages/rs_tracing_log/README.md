# rs_tracing_log

Sends log records to the subscribers of [`rs_tracing`](../rs_tracing/README.md), with the API
of the Rust crate `tracing-log` 0.2, for programs made by `shibac import`.

```shiba
use rs_tracing_log::LogTracer
use rs_tracing_log::log

fn main() {
    LogTracer::init().unwrap()
    rs_tracing_subscriber::fmt().init()
    log::log(log::Level::Info, "app", "ready")
}
```

`LogTracer` has its builder, `format_trace` sends one record, and `AsLog`, `AsTrace` and
`NormalizeEvent` turn levels and metadata into each other's.

`log` is what this package needs of the Rust crate `log` 0.4: `Level`, `LevelFilter`,
`Metadata`, `Record`, `Log`, `set_boxed_logger` and `set_max_level`. The macros are functions:
`warn!(target: "db", "slow {n}")` is `log::log(log::Level::Warn, "db", &format("slow {n}"))`,
and `log_enabled!(target: "db", Level::Warn)` is `log::log_enabled(log::Level::Warn, "db")`.

Differences from Rust:

- Only records given to this `log` arrive. The package [`log`](../log/README.md) is another
  one, and `shibac import` does not rewrite the macros of the crate `log`.
- The event of a record has the record's own target, file and line in its metadata; in the
  crate they are `log` and nothing until `normalized_metadata` is asked.
- `Record::args` is a `String`, not `fmt::Arguments`.

Left out: `InterestCacheConfig`, and of `log` `set_logger`, `increment_severity`,
`decrement_severity` and the key-values of a record.
