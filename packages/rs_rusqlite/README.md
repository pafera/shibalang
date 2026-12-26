# rs_rusqlite

SQLite with the API of the Rust crate `rusqlite`, for programs
made by `shibac import`. In a new program, use [`sqlite`](../sqlite/README.md),
which this is built on and which says what native library it needs.

```shiba
use rs_rusqlite::Connection
use rs_rusqlite::param
use rs_rusqlite::params

fn main() {
    let db = Connection::open_in_memory().unwrap()
    db.execute_batch("CREATE TABLE person(id INTEGER PRIMARY KEY, name TEXT)").unwrap()
    db.execute("INSERT INTO person(name) VALUES (?1)", params(&[param(&"ada")])).unwrap()
    let name: String = db.query_row("SELECT name FROM person", (), fn(r) { r.get(0) }).unwrap()
    println("{name}")
}
```

- `Connection`: `open`, `open_with_flags`, `open_in_memory`, `prepare`, `execute`,
  `execute_batch`, `query_row`, `transaction`, `unchecked_transaction`,
  `pragma_update`, `pragma_query_value`, `busy_timeout`, `last_insert_rowid`,
  `changes`, `is_autocommit`, `path` and `close`. A `Transaction` is used as the
  connection it is on, and rolls back unless it is committed.
- `Statement`: `execute`, `query`, `query_map`, `query_row`, `exists`,
  `raw_bind_parameter`, `raw_query`, `raw_execute`, `column_names`,
  `column_count` and `parameter_count`.
- Parameters: `params`, `params_from_iter`, an array, a tuple of up to six, or
  `()`. `params![a, b]` is `params(&[param(&a), param(&b)])`.
- `Row::get` takes a column's number or name. `FromSql` and `ToSql` cover the
  numbers, `bool`, `String`, `&str`, bytes and `Option`.

## Differences from Rust

- `FromSql::column_result` takes a `Value`, not a `ValueRef`, and `ToSql` has
  `to_sql_value`, which cannot fail.
- `Error` has the variants a program is likely to match.
- `ToSql` covers `u64` and `usize`, as `rusqlite` does with `fallible_uint`, but a
  number above `i64::MAX` panics.
- `ffi::Error` has the texts of `libsqlite3-sys` 0.30, which `rusqlite` 0.32 uses. Newer
  ones, such as 0.38.2 with `rusqlite` 0.40, give those of `sqlite3_errstr`: for code 2067 `constraint failed`, not `A UNIQUE constraint failed`, and for code 1
  `SQL logic error`, not `SQL error or missing database`.

Left out: named parameters, the statement cache, savepoints, hooks, functions
written in the program, backup and blobs read in parts.
