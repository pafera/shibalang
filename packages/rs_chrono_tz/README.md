# rs_chrono_tz

The time zones of the tz database with the API of the Rust crate `chrono-tz` 0.10, for
programs made by `shibac import`. The zones are in the package, version 2025b: the
system's files are not read.

```shiba
use rs_chrono::{TimeZone, Utc}
use rs_chrono_tz::Tz
use rs_chrono_tz::europe::BERLIN

fn main() {
    let start = BERLIN.with_ymd_and_hms(2024, 7, 1, 9, 0, 0).unwrap()
    let tokyo: Tz = "Asia/Tokyo".parse().unwrap()
    println("{} {}", start.with_timezone(&Utc), start.with_timezone(&tokyo))
}
```

- `Tz` with `FromStr`, `Display`, `name` and JSON as its name; `TZ_VARIANTS`
- `OffsetComponents`, `OffsetName` and `GapInfo`

A local time that does not exist is `LocalResult::None`, and one that comes twice is
`LocalResult::Ambiguous`, as in the crate.

## Differences from Rust

The names follow shiba's rules:

| Rust | here |
|---|---|
| `chrono_tz::Europe::Berlin` | `rs_chrono_tz::europe::BERLIN` |
| `chrono_tz::America::Argentina::Buenos_Aires` | `rs_chrono_tz::america::argentina::BUENOS_AIRES` |
| `chrono_tz::Etc::GMTPlus5` | `rs_chrono_tz::etc::GMT_PLUS5` |
| `Tz::America__New_York` | `Tz::AmericaNewYork` |

A `Tz` is not a key of a map in JSON.

Left out: `from_str_insensitive` and the filter of zones when building.

## Another version of the database

`tools/generate.py` makes `src/zones.txt`, `src/tz.shiba` and the modules of the areas
from the source of a later `chrono-tz`:

```sh
python3 tools/generate.py path/to/chrono-tz-0.10.4
shibac fmt
```
