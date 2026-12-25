# rs_deadpool_redis

The API of the Rust crate `deadpool-redis` 0.18 on [`rs_redis`](../rs_redis/README.md), for
programs made by `shibac import`: connections that are given out, given back and used again.

```shiba
use rs_deadpool_redis::Config
use rs_deadpool_redis::Pool
use rs_deadpool_redis::PoolError
use rs_deadpool_redis::Runtime
use rs_deadpool_redis::redis::cmd

fn name(pool: &Pool, id: i64) -> Result<Option<String>, PoolError> {
    let mut con = pool.get()?
    Ok(cmd("HGET").arg("names").arg(id).query_async(&mut con)?)
}

fn main() {
    let config = Config::from_url("redis://127.0.0.1:6379/0")
    let pool = config.create_pool(Some(Runtime::Tokio1)).unwrap()
    println("{:?}", name(&pool, 1))
}
```

- `Config`, `PoolConfig`, `Timeouts`, `QueueMode` and `PoolBuilder`. Without a `max_size` there
  are two connections for each processor.
- `Pool` with `get`, `timeout_get`, `status`, `resize`, `retain`, `close` and `is_closed`. `get`
  asks a connection that was used before whether it still works, and makes a new one if not.
- `Connection` works wherever `rs_redis` takes a connection. Dropping it gives it back;
  `Connection::take` keeps it.
- `redis` is the package `rs_redis`, so its types are the same.

`rs_redis` says what is not encrypted.

Left out: hooks, `Object`, `WeakPool`, clusters, sentinels, and reading a `Config` from a file.
After `resize`, no more than the new number are given out; those in use beyond it are closed when they
come back. In the crate a pool can be left with too many or too few. A `retain` whose closure panics leaves the
pool usable.
