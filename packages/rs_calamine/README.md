# rs_calamine

Reads `.xlsx` and `.xlsm` workbooks with the API of the Rust crate `calamine`
0.40, for programs made by `shibac import`.

```shiba
use rs_calamine::Reader
use rs_calamine::open_workbook_auto

fn main() {
    let mut book = open_workbook_auto("table.xlsx").unwrap()
    let range = book.worksheet_range("Sheet1").unwrap()
    for row in range.rows() {
        println("{}", row[0])
    }
}
```

It has `open_workbook_auto`, `Reader` (`sheet_names`, `worksheet_range`,
`worksheet_range_at`, `worksheets`), `Range`, `Data`, `DataType`,
`ExcelDateTime` and `CellErrorType`. As in calamine, a number is a `Float`, or a
`DateTime` when its cell shows a date.

Differences from Rust:

- `open_workbook_auto` gives an error for `.xls`, `.xlsb` and `.ods` files.
- `Error` has the variants `Io`, `Msg` and `WorksheetNotFound` only.

Left out: `open_workbook` and the types `Xlsx`, `Xls`, `Xlsb` and `Ods`,
formulas, tables, pictures, `serde` rows, and dates as `chrono` values.
