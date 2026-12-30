# flate

DEFLATE, zlib, gzip, zip and tar in pure shiba, with CRC-32 and Adler-32.

```toml
[dependencies]
flate = "0.1"
```

```shiba
use flate::gzip
use flate::zip::Method
use flate::zip::Writer

fn main() {
    let packed = gzip::compress(b"hello hello hello", 6)
    let back = gzip::decompress(&packed, 1024).unwrap()
    println("{}", back.len())

    let mut archive = Writer::new()
    archive.start_file("notes.txt", Method::Deflated, 0).unwrap()
    archive.write(b"some text").unwrap()
    archive.end_file().unwrap()
    let bytes = archive.finish().unwrap().into_vec()
    println("{} bytes", bytes.len())
}
```

`limit` is the most output bytes a call may produce. Always set it for input
you do not trust: a small file can unpack to a very large one. `level` is 0 (no
compression) to 9 (smallest).

## Compress and decompress

| function | what it does |
|---|---|
| `deflate::deflate(input, level)`, `inflate::inflate(input, limit)` | raw DEFLATE |
| `zlib::compress(input, level)`, `zlib::decompress(input, limit)` | zlib format; checks the Adler-32 |
| `gzip::compress(input, level)`, `gzip::decompress(input, limit)` | gzip format; reads all members and checks each CRC |
| `gzip::decompress_from(&reader, limit, &mut out)` | gzip from a `ReadAt` to a writer |
| `Deflater::new(level)` with `push`, `flush`, `finish` | compress in steps; after a `flush` all of it so far can be read |
| `Inflater::new(limit)` with `push`, `finish`, `consumed` | decompress in steps; `push` returns `Status::NeedInput` or `Done` |
| `crc32::crc32(&[u8])`, `crc32::adler32(&[u8])` | checksums; `crc32::Crc32` and `crc32::Adler32` work in steps |

## Zip

| item | what it does |
|---|---|
| `zip::Writer::new()` | writes to memory; `finish()?.into_vec()` is the archive |
| `zip::Writer::to(out)` | writes to any `io::Write` |
| `start_file(name, method, mtime)`, `write`, `end_file`, `finish` | write one entry at a time; a name ending in `/` is a directory |
| `start_file_sized(name, method, mtime, size)` | needed for an entry of 4 GiB or more; `force_zip64(true)` also works |
| `zip::Archive::new(&[u8])`, `from_reader(reader)` | opens an archive |
| `len`, `entry(index)`, `read(index, limit)`, `extract(index, limit, &mut out)` | list and read entries; the CRC is checked |

A `Deflated` entry is stored without compression when its file type is already
compressed or a test shows that it does not shrink. Encrypted entries and other
compression methods are errors.

## Tar

| item | what it does |
|---|---|
| `tar::Builder::new()` | `append_file`, `append_dir`, `append_symlink`, `finish` |
| `tar::Archive::new(&[u8])` | reads ustar, pax and GNU long names |
| `tar::Archive::from_reader(reader, budget)` | the same from a `ReadAt`; refuses an archive larger than `budget` |
| `len`, `entry(index)`, `read(index)`, `extract(index, &mut out)` | list and read entries |

To read an archive that is not in memory, implement `source::ReadAt` (`size`
and `read_at`) for your file type.

## Extracting safely

Archive names can point outside the target folder. Check them first:

- `zip::safe_relative_name(name)` returns a clean relative path, or `None` for
  an absolute path, `..`, a drive letter, a backslash or a NUL.
- `zip::safe_link_target(name, target)` does the same for a symbolic link.
- Also refuse to write through a link that came from the same archive. The
  functions above cannot see that.
- `zip::safe_archive_name(name)` makes a safe download name that ends in
  `.zip`.

The first two are also in `tar`.

Some tests use `python3`, `gzip`, `zip` and `unzip`, and are skipped if these
are missing. Parts of the compressor come from other projects. See
[NOTICE](NOTICE).
