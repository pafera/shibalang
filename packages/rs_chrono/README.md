# rs_chrono

Dates, times and time zones with the API of the Rust crate `chrono` 0.4, for
programs made by `shibac import`. In a new program, use `std::time`. The source is
that crate's own, converted by `shibac import` and then changed.

```shiba
use rs_chrono::{DateTime, Datelike, Duration, NaiveDate, Utc}

fn main() {
    let start = DateTime::parse_from_rfc3339("2024-02-28T23:30:00+01:00").unwrap()
    let end = start.with_timezone(&Utc) + Duration::hours(26)
    println("{}", end.format("%A %e %B %Y, %H:%M"))
    println("{}", NaiveDate::from_ymd_opt(2024, 12, 30).unwrap().iso_week().week())
}
```

- `DateTime`, `Utc`, `Local`, `FixedOffset`, `TimeZone`, `Offset`, `LocalResult`
- `NaiveDate`, `NaiveTime`, `NaiveDateTime`, `IsoWeek`, `NaiveWeek`, `Days`, `Months`
- `TimeDelta` (`Duration`), `Datelike`, `Timelike`, `Weekday`, `WeekdaySet`, `Month`
- `format` and `parse_from_str` with every pattern of the crate, RFC 2822 and 3339
- `DurationRound` and `SubsecRound`
- JSON in the form of the crate's feature `serde`, and `serde::ts_seconds`,
  `ts_milliseconds`, `ts_microseconds`, `ts_nanoseconds` and their `_option` forms for
  `#[json(with = "..")]`

`rs_chrono_tz` has the zones of the tz database.

## Differences from Rust

- Writing a `format` with an invalid pattern panics in `write!` too, not only in
  `to_string`.
- `Local` asks the system for its offsets, and a few differ: a `TZ` that is a rule, as
  `EST5EDT,M3.2.0,M11.1.0`, may have no daylight saving time before 1970; one that is
  not valid is UTC; and the first second skipped in spring can exist in zones of the
  southern hemisphere.
- `TimeDelta::from_std` and the `days` and `checked_days` of `NaiveWeek` are not `const`,
  and `const D: NaiveDate = ...unwrap()` is no constant in shiba: use a `match`.
- `a.signed_duration_since(&b)` does not compile: leave the `&` out.
- Dates, times and weekdays are not keys of a map in JSON.
- `ts_nanoseconds` panics when it writes a time that does not fit in an `i64`.
- Iterators over days and weeks have no `nth_back`.
- Error texts of JSON have no line and column.

Left out: the deprecated `Date` and methods such as `ymd`, `format::format` and
`format_item`, locales, conversions of `num-traits`, `rkyv`, `arbitrary` and `defmt`.
