# rs_anyhow

One error type that holds any other, with the API of the Rust crate `anyhow` 1,
for programs made by `shibac import`. In a new program, use the prelude's `Error`.

```shiba
use rs_anyhow::Context
use rs_anyhow::Result

fn port(text: &str) -> Result<u16> {
    Ok(text.parse::<u16>().context("reading the port")?)
}

fn main() {
    println("{:#}", port("x").unwrap_err())    // reading the port: ...
}
```

It has `Error` (`new`, `msg`, `context`, `chain`), `Result` and `Context`
(`context`, `with_context`). `?` converts any error into an `Error`. `{}` prints
the latest context, `{:#}` the whole chain on one line, and `{:?}` the chain on
lines of its own.

A macro is a call: `anyhow!("..")` is `Error::msg(format(".."))`, `bail!("..")` is
`return Err(Error::msg(format("..")))`, and `anyhow::Ok(x)` is
`Ok::<_, rs_anyhow::Error>(x)`.

Differences from Rust: a context is kept as its text, so `downcast_ref` finds only the
error under the contexts, and there is no backtrace.

Left out: `downcast` by value, `downcast_mut`, and a `downcast_ref` to a type that is no
error, such as the text of `anyhow!`.
