# rs_zip

ZIP archives with the API of version 9 of the Rust crate `zip`, for programs made by
`shibac import`. In a new program, use [`flate`](../flate/README.md).

```shiba
use rs_zip::ZipWriter
use rs_zip::write::SimpleFileOptions
use std::io::Cursor
use std::io::Write

fn main() {
    let mut zip = ZipWriter::new(Cursor::new(Vec::<u8>::new()))
    zip.start_file("hello.txt", SimpleFileOptions::default()).unwrap()
    zip.write_all(b"hello").unwrap()
    println("{} bytes", zip.finish().unwrap().into_inner().len())
}
```

- `ZipWriter`: `new`, `start_file`, `finish` and `Write`.
- `ZipArchive`: `new`, `len`, `file_names`, `extract`, and `by_name`, `by_index` and
  `by_index_raw`, which give a `ZipFile` to read.
- `SimpleFileOptions`: `compression_method`, `Stored` or `Deflated`.

Differences from Rust:

- `finish` must be called: dropping a `ZipWriter` leaves the archive incomplete.
- `Deflated` stores an entry as it is when deflating would not make it smaller.
- `ZipArchive` reads the whole archive into memory, and an entry is unpacked and
  checked when it is asked for. The type has no parameter.
- `extract` refuses an archive with a symbolic link in it, and a name or a directory
  that leads out of the target. It writes through a hard link that is in the target
  already.
- An entry of 4 GiB or more is an error.

Left out: directories, links, times, permissions, encryption and other methods.
