# rs_redis

The API of the Rust crate `redis` 0.27 on [`rs_tokio`](../rs_tokio/README.md), for programs
made by `shibac import`. A call that is `async` there waits here.

```shiba
use rs_redis::Client
use rs_redis::RedisResult
use rs_redis::cmd
use rs_redis::pipe

fn count_visit(page: &str) -> RedisResult<i64> {
    let client = Client::open("redis://127.0.0.1:6379/0")?
    let mut con = client.get_multiplexed_async_connection()?
    let _: () = cmd("SET").arg("last").arg(page).arg("EX").arg(60).query_async(&mut con)?
    let (visits, _): (i64, bool) = pipe()
        .atomic()
        .cmd("INCR").arg(page)
        .cmd("EXPIRE").arg(page).arg(3600)
        .query_async(&mut con)?
    Ok(visits)
}
```

- `cmd`, `Cmd`, `pipe` and `Pipeline` with `arg`, `query_async`, `exec_async`, `iter_async`,
  `atomic` and `ignore`; `Script` with `key`, `arg`, `prepare_invoke`, `invoke_async` and
  `load_async`.
- `AsyncCommands` with the commands by name, also on `Cmd` and `Pipeline`: strings, hashes,
  lists, sets, sorted sets, HyperLogLog, scans, `publish`, `object_..` and `client_..`.
- `Client` with `open`, `get_multiplexed_async_connection` (also with timeouts or a config),
  `get_connection_manager` and `get_async_pubsub`.
- `aio::MultiplexedConnection`, whose clones share one socket; `aio::ConnectionManager`, which
  connects anew; `aio::PubSub`, whose `on_message` is a stream of `rs_futures`; and
  `aio::ConnectionLike`, which a program can implement.
- `ToRedisArgs` and `FromRedisValue` for numbers, `bool`, strings, bytes, `Option`, lists, sets,
  maps, tuples of up to 12 and `Value`. A program can implement them for its own types.
- `RedisError` with `kind`, `code`, `detail` and the `is_..` questions, in the words of the crate.
- RESP2, and RESP3 with `?protocol=resp3`, whose messages go to a push sender.

**There is no encryption.** Commands, answers and the password cross the network in the clear;
a `rediss://` address is refused. Use it on the same machine, or through a tunnel.

A caller that stops waiting, by a `timeout` or a `select`, loses only its own answer: a command
that has begun is sent whole, and its late answer is dropped.

Differences from Rust: `query_async` and the like take `&mut dyn ConnectionLike`, which every
connection passes as. `ToRedisArgs` is also for `str`, `[T]` and `[T; N]` themselves. `on_message`
gives `&mut PubSubStream`. A push sender is an `UnboundedSender<PushInfo>`. A
`Value::BigNumber` holds its digits as a `String`. A list among pairs that has the wrong length is
an error, and so is a flat list with a value too many, where the crate panics. The server is told the name `rs_redis`, not `redis-rs`.

Left out: TLS, Unix sockets, clusters, sentinels, the calls that block without `_async`, monitors,
streams (`xadd` and so on), places (`geo_..`), access lists (`acl_..`), JSON, `Role`, `InfoDict`,
`CString`, `Bytes`, `Arc<[T]>`, `Box<[T]>` and a `Cow` other than of `str` as values, `set_multiple`
and `redirect_node`. A command that is missing can be sent with `cmd`. An address with an empty port
(`redis://host:/1`) is refused.
