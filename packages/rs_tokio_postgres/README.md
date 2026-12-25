# rs_tokio_postgres

The API of the Rust crate `tokio-postgres` 0.7 on [`rs_tokio`](../rs_tokio/README.md),
for programs made by `shibac import`.

```shiba
use rs_tokio::spawn
use rs_tokio_postgres::Config
use rs_tokio_postgres::Error
use rs_tokio_postgres::NoTls

fn names(password: &str) -> Result<Vec<String>, Error> {
    let mut config = Config::new()
    config.host("localhost").user("me").password(password).dbname("shop")
    let (client, connection) = config.connect(NoTls)?
    let _ = spawn(move fn() { connection.wait_task() })
    let rows = client.query("SELECT name FROM customers WHERE id > $1", &[&10i32])?
    Ok(rows.iter().map(fn(row) { row.get("name") }).collect())
}
```

The client is answered only while a task waits for the `Connection`, as in Rust.

- `Config` with the host, port, user, password, database, options, application name and
  connect timeout. Logins by SCRAM-SHA-256, MD5, plain password and trust.
- `Client` with `prepare`, `query`, `query_one`, `query_opt`, `query_raw`, `execute`,
  `simple_query`, `simple_query_raw`, `batch_execute`, `copy_out`, `transaction`,
  `cancel_token` and `is_closed`.
- `Error` with `as_db_error` and `code`, `error::SqlState` with every code, `types::Type`
  with every built-in type.
- Values: `bool`, `i8`, `i16`, `i32`, `i64`, `u32`, `f32`, `f64`, `String`, `&str`, `Vec<u8>`,
  `&[u8]` (read only) and an `Option` of them. Others can implement `ToSql` and `FromSql`,
  whose methods differ a little from Rust's: `to_sql` appends to a `Vec<u8>`, `refuses`
  stands for `to_sql_checked`, `accepts` of a parameter is in a trait of its own (`SqlParam`),
  and each type has its `rust_name`.

**There is no encryption.** `NoTls` is the only choice, so the data crosses the network in
the clear, and with a plain password login the password too. Use it on the same machine, or
through a tunnel.

Differences from Rust: `Connection::parameter` gives a `String`, and the setting as it was
at the login. Notices and notifications are dropped. `SimpleQueryMessage::RowDescription`
holds an `Arc<Vec<SimpleColumn>>`. A password that is not ASCII is sent as it is, without
Unicode's NFKC form: one with compatibility characters such as `ﬁ`, or with accents written
as marks of their own, is refused. Without `user`, the name
is that of `USER` or `USERNAME`.

Left out: TLS, Unix sockets, connection strings, `hostaddr`, keepalives and the other
settings of `Config`; `copy_in`, the `_typed` and `_scalar` forms of the queries,
`execute_raw`, `build_transaction`, `clear_type_cache`, `check_connection` and
`Client::cancel_query`; `Connection::poll_message`; savepoints, portals, and `query_raw`,
`copy_out` and `cancel_token` of a `Transaction` (its `client()` has them); `Row::raw_size_bytes`
and a clone of a `Row`; the kind of a `Type`; and arrays, dates, numbers and JSON as values.

The modules `wire`, `scram`, `statement` and `login` are public for [`rs_sqlx`](../rs_sqlx/README.md);
the Rust crate has none of them.

The tests start a PostgreSQL server of their own where one is installed, or from the folder
in `SHIBA_POSTGRES_BIN`.
