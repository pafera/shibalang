# csv

Reads and writes CSV (RFC 4180) in pure shiba.

```toml
[dependencies]
csv = "0.1"
```

```shiba
fn main() {
    let records = csv::parse("name,note\nada,\"says \"\"hi\"\"\"\n").unwrap()
    let note = csv::header_index(&records[0], "note").unwrap()
    println("{}", records[1][note])               // says "hi"
    println("{}", csv::write_record(&records[1])) // ada,"says ""hi"""
}
```

| function | what it does |
|---|---|
| `parse(&str) -> Result<Vec<Vec<String>>, String>` | reads all records and skips blank lines |
| `parse_line(&str) -> Result<Vec<String>, String>` | reads one record; an error if there are two |
| `write(&[Vec<String>]) -> String` | writes records, each ending in `\n` |
| `write_record(&[String]) -> String` | writes one record without a line end |
| `write_field(&str) -> String` | writes one field, quoted if needed |
| `header_index(&[String], name) -> Option<usize>` | the column with that exact name |
| `header_map(&[String]) -> Map<String, usize>` | all names and their first column; empty names are skipped |

A record ends at `\n`, `\r\n` or `\r`. A quoted field may hold commas, newlines
and doubled quotes. A `"` is special only at the start of a field. After a
closing quote only spaces and tabs may follow. A field is quoted on output when
it holds a comma, a quote or a line end, or starts or ends with a space or tab.
