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

A subscriber is an `impl Subscriber` with Rust's methods; it reads fields with a
`field::Visit`. `subscriber::with_default` and `set_default` choose one for a thread.

A span is `span(level, target, name, &values)`, or `Span::new` with a `Metadata` that has
its place in the source:

```shiba
use rs_tracing::Level
use rs_tracing::field

fn main() {
    let fields = [("id", field::of(7)), ("rows", field::of(field::Empty))]
    let span = rs_tracing::span(Level::INFO, "app", "query", &fields)
    let _entered = span.enter()
    span.record("rows", 3)
}
```

`field::of(field::display(x))` is `%x`, `field::of(field::debug(x))` is `?x`, and
`field::error(&e)` is an error with its sources. `Span::child_of` and `Span::new_root`
choose the parent.

Differences from Rust:

- `shibac import` writes each span macro as `Span::none()`, so an imported program makes
  no spans until they are written as above.
- An event's name is `event`, not `event src/main.rs:12`, and its `file`, `line` and
  `module_path` are `None`.
- An event's bare field that is a `&dyn Error` is its `Debug` text, and `record_error` is not
  called for it: only a span's fields can hold errors.
- `register_callsite` is never called: `enabled` is asked each time. `max_level_hint` is
  read once, when the subscriber is set.
- `Metadata::new` takes no fields and no kind: a span's fields are those it is made with.
  `Attributes` and `Record` cannot be made by a program.

Left out: `#[instrument]`, `Instrument` and `WithSubscriber` for futures, events with a
parent of their own, and `Value` for other types than Rust's own.
