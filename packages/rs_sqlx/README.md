# rs_sqlx

The API of the Rust crate `sqlx` 0.9 for PostgreSQL on [`rs_tokio`](../rs_tokio/README.md),
for programs made by `shibac import`.

```shiba
use rs_sqlx::PgPool
use rs_sqlx::postgres::PgPoolOptions

fn names(url: &str) -> Result<Vec<String>, rs_sqlx::Error> {
    let pool: PgPool = PgPoolOptions::new().max_connections(5).connect(url)?
    let mut tx = pool.begin()?
    rs_sqlx::query("UPDATE customers SET seen = true WHERE id = $1").bind(7i64).execute(&mut *tx)?
    let names = rs_sqlx::query_scalar("SELECT name FROM customers WHERE id > $1")
        .bind(10i64)
        .fetch_all(&mut *tx)?
    tx.commit()?
    Ok(names)
}
```

What Rust awaits, a call waits for. Values go to the server apart from the SQL. As in `sqlx`, SQL
is a `&'static str`, or a `String` in `AssertSqlSafe`.

- `query`, `query_as`, `query_scalar`, their `_with` forms, `raw_sql` and `QueryBuilder`;
  `execute`, `fetch`, `fetch_one`, `fetch_optional`, `fetch_all`, `map`, `try_map` and `persistent`.
- `Executor` and `PgExecutor` for `&PgPool` and `&mut PgConnection`; `Acquire`.
- `PgPool` and `PgPoolOptions`: the number of connections, the timeouts, lifetimes and hooks. A
  connection is checked before it is used again, goes back when it is dropped, and is closed after
  a fault. `Error::PoolTimedOut` when none is free in time.
- `Transaction`, with savepoints inside one; dropped, it is rolled back.
- A cache of prepared statements for each connection.
- `PgConnectOptions` and `postgres://` URLs with their parameters, `PG*` variables and `.pgpass`.
  Logins by SCRAM-SHA-256, MD5, plain password and trust. TLS by the package `tls`.
- `Error` with every variant that can occur here, `DatabaseError`, `PgDatabaseError`, `ErrorKind`.
- Values: `bool`, `i8` to `i64`, `f32`, `f64`, `String`, `&str`, `Vec<u8>`, `&[u8]`,
  `uuid::Uuid`, `types::Json`, `std::json::Value`, `types::Oid`, `types::Text`, vectors, arrays and
  slices of them, and an `Option` of each.
- `FromRow` for tuples of up to 16 columns.

Shiba has no derive macros of packages. The importer writes the impls that `#[derive(FromRow)]` and
`#[derive(sqlx::Type)]` stand for; in a new program write them by hand:

```shiba
impl<'r> rs_sqlx::FromRow<'r, rs_sqlx::postgres::PgRow> for Customer {
    fn from_row(row: &'r rs_sqlx::postgres::PgRow) -> Result<Customer, rs_sqlx::Error> {
        Ok(Customer { id: row.try_get("id")?, name: row.try_get("name")? })
    }
}

impl rs_sqlx::FromRowOwned for Customer {
    fn from_row(row: &rs_sqlx::postgres::PgRow) -> Result<Customer, rs_sqlx::Error> {
        <Customer as rs_sqlx::FromRow<rs_sqlx::postgres::PgRow>>::from_row(row)
    }
}
```

`query_as` and `query_scalar` drop each row, so they ask for `FromRowOwned` and `DecodeOwned`, which
a type that borrows cannot have. They stand for Rust's `for<'r> FromRow<'r, PgRow>` and
`for<'r> Decode<'r, Postgres>`, which shiba cannot write. The importer adds them, to an impl of
`FromRow` or `Decode` written by hand too. Elements of an array need `DecodeOwned` as well.

## Dates and decimals

`chrono` and `rust_decimal` have no packages here yet, so a program that uses their types with
`sqlx` does not compile. Once `rs_chrono` and `rs_rust_decimal` exist:

1. Move `later/chrono.shiba` and `later/decimal.shiba` to `src/types/`.
2. Take the marks off their two lines in `shiba.toml`.
3. Add `pub use decimal::Decimal` to `src/types/mod.shiba`.

## Differences from Rust

- A hook of a pool, such as `after_connect`, is a closure that gives a `Result`, not a boxed future.
- `prefer` and `require` encrypt without a check of the certificate, as in `sqlx`; `verify-full`
  checks it with the system's roots. `verify-ca`, a root of one's own and a client's certificate
  are an `Error::Tls`.
- A `PGSSLMODE` that is not a mode is an error when a URL is read or a connection is made, unless the
  URL or `ssl_mode` gives one. `sqlx` ignores it and uses `prefer`, which may not encrypt.
- A name given to `options` that is empty or has a space or a `=` in it is an error, and every kind
  of white space in a value is escaped. `sqlx` escapes only spaces and backslashes.
- The error of a URL that cannot be read does not say why, since its text may hold the password.
- No Unix sockets: a `socket` gives an `Error::Io`, and without a host it is `localhost`.
- A whole number without a type is an `i64`, which PostgreSQL knows as `INT8`; write `5i32`.
- A `try_from` whose error is a text shows that text.

Left out: the macros `query!` and `migrate!`, `PgListener`, `COPY`, advisory locks, `fetch_many`,
`describe`, `Any`, the levels of the statement log, and the types for intervals, ranges, money,
bits, addresses, `hstore`, trees and shapes. A program that uses one does not compile.

The tests start a PostgreSQL server of their own where one is installed, or from the folder
in `SHIBA_POSTGRES_BIN`.
