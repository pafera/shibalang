# rs_tower

Services and layers with the API of the Rust crate `tower` 0.5, on threads, for programs
made by `shibac import`: what goes around the handlers of [`rs_axum`](../rs_axum/README.md).

```shiba
use rs_tower::ServiceBuilder
use rs_tower::ServiceExt
use rs_tower::service_fn
use std::time::Duration

fn main() {
    let service = ServiceBuilder::new().timeout(Duration::from_secs(1)).service(
        service_fn(fn(name: String) { Ok::<_, std::convert::Infallible>(format("hello {name}")) }),
    )
    println(service.oneshot("you").unwrap())    // hello you
}
```

- `Service` with `call`, which waits for the response and returns it, and `wait_ready`.
- `ServiceExt` with `ready`, `oneshot`, `map_request`, `map_response`, `map_err`, `boxed` and
  `boxed_clone`; `service_fn`.
- `Layer`, `layer_fn`, `Identity`, `Stack` and `ServiceBuilder`.
- `timeout`, and the concurrency limit.

A program that uses it needs `panic = "unwind"` in its profiles, as
[`rs_tokio`](../rs_tokio/README.md) does.

Left out, so a use of one does not compile: `poll_ready` and futures of one's own as the
response (an own `impl Service` has to be written again by hand), `buffer`, `load_shed`,
`rate_limit`, `retry`, `filter`, `balance` and `discover`.
