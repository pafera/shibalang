# sqlite

SQLite databases, through the SQLite library of the system.

```toml
[dependencies]
sqlite = "0.1"
```

```shiba
use sqlite::Connection

fn main() {
    let db = Connection::open_in_memory().unwrap()
    db.exec("CREATE TABLE person(id INTEGER PRIMARY KEY, name TEXT)").unwrap()
    db.execute("INSERT INTO person(name) VALUES (?)", &["ada".into()]).unwrap()
    for row in db.query_map_rows("SELECT name FROM person", &[], fn(r) { r.text(0) }) {
        println("{}", row.unwrap())
    }
}
```

## Connection

| method | what it does |
|---|---|
| `open(path, flags)`, `open_in_memory()` | opens a database; `Flags::create()` is the default, and `read_only()`, `read_write()`, `uri()` and `no_mutex()` combine with `.or(..)` |
| `exec(sql)` | runs one or more statements without parameters |
| `execute(sql, params) -> Result<i64>` | runs one statement; returns the number of changed rows |
| `query_row(sql, params, f)` | the first row; an error if there is none |
| `query_map_rows(sql, params, f) -> Vec<Result<T>>` | all rows; one bad row does not stop the rest |
| `query_map(sql, params, f) -> Result<Vec<T>>` | all rows; stops at the first bad one (deprecated) |
| `prepare(sql) -> Result<Statement>` | a statement to run many times |
| `prepare_single(sql)` | the same, but more SQL after the statement is an error |
| `transaction(f)`, `transaction_immediate(f)` | commits if `f` returns `Ok`, and rolls back if not |
| `busy_timeout(duration)`, `set_journal_mode("WAL")` | settings |
| `pragma_query(name)`, `pragma_update(name, value)` | read or set a pragma |
| `user_version()`, `set_user_version(n)` | the version number of your schema |
| `last_insert_rowid()`, `changes()`, `is_autocommit()` | state after a statement |
| `path()`, `is_readonly()` | how the database was opened |
| `version()`, `compile_options()`, `has_fts5()` | about the SQLite library |

`params` is a slice of `Value`: `Null`, `Integer`, `Real`, `Text` or `Blob`.
Numbers, `bool`, strings, `Vec<u8>` and `Option` convert with `.into()`. The
number of parameters must match the SQL.

## Statement and Row

- Bind: `bind_i64`, `bind_text`, `bind_blob`, `bind_f64`, `bind_bool`,
  `bind_null`, `bind_value`, `bind_all` and `bind_named`. Parameter numbers
  start at 1.
- Run: `step()` returns `true` while there is a row. `reset()` starts again.
  `execute`, `query_row` and `query_map_rows` do both. `cursor()` steps through
  the rows and resets when it drops.
- Read a `Statement`: `column_i64`, `column_f64`, `column_text`, `column_blob`,
  `column_value`, `column_is_null`. Column numbers start at 0.
- Read a `Row`: `i64`, `f64`, `text`, `blob`, `value`, `is_null`.
- Both can read by name, for example `get_text_by_name("name")`.

## Statement cache

`prepare_cached`, `execute_cached`, `query_row_cached` and
`query_map_rows_cached` keep prepared statements in the connection. The cache
holds 16 statements. `set_statement_cache_capacity(n)` changes that, and
`flush_statement_cache()` empties it. `query_map_cached` is deprecated.

## Errors

`Error` has `code`, `extended_code` and `message`, and `is_busy()`,
`is_locked()` and `is_constraint()`.

## Limits

- A `Connection` can move to another thread, but not be shared. A `Statement`
  must stay on its thread.
- Text must be UTF-8. `text_lossy` and `column_text_lossy` replace bad bytes.
- No user-defined functions, backup or incremental blob access.
- A database in WAL mode cannot be opened `read_only` when no other connection
  has it open.

## Native libraries

SQLite 3.7.15 or later.

- macOS: part of the system.
- Linux: `apt install libsqlite3-dev`.
- Windows 10 and later: `winsqlite3`, part of the system and its SDK.
