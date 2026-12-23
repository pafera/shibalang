# exif

Reads EXIF data from JPEG and TIFF files: orientation, date, GPS position,
camera make and model. Pure shiba.

```toml
[dependencies]
exif = "0.1"
```

```shiba
fn main() {
    if let Some(meta) = exif::read("photo.jpg") {
        println("{} {}", meta.make, meta.model)
        if let Some(gps) = &meta.gps {
            println("{}, {}", gps.lat, gps.lon)
        }
    }
}
```

| item | what it does |
|---|---|
| `read(path) -> Option<Exif>` | reads the first 1 MiB of the file |
| `parse(bytes, base) -> Option<Exif>` | reads the TIFF block at offset `base`, for example from a PNG `eXIf` chunk |
| `tiff_start(bytes) -> Option<usize>` | finds the TIFF block in a JPEG or TIFF |
| `Exif { orientation, taken_at, gps, make, model }` | what was found |
| `Exif::swaps_axes()` | `true` if width and height swap when the image is shown |
| `Exif::is_empty()` | nothing was found |
| `Gps { lat, lon }` | signed degrees |
| `parse_datetime(&str) -> Option<i64>` | reads `YYYY:MM:DD HH:MM:SS` |
| `dms_to_degrees(&[f64], reference) -> Option<f64>` | degrees, minutes, seconds and `N`, `S`, `E` or `W` to signed degrees |

`orientation` is 0 when the file has none. `taken_at` is in Unix seconds. EXIF
dates have no time zone, so they are read as UTC. Dates before 1900 are
ignored. A damaged file gives `None` or fewer fields, never a panic.
